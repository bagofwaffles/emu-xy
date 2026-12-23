//! Where the time a core loses to memory goes (`emu-xy memory-report`, `docs/cli.md`): which
//! code waited, and for which address. An observer of the timing model, off unless
//! [`super::TimingModel::record_waits`] switches it on; it changes no cost.
//!
//! The model does not stop the core for a cache miss: the line arrives later, and only an
//! instruction that needs the value before then waits. So a wait is charged here when the core
//! waits, to the code that waited, and to the address whose line it waited for, not to every
//! miss at its full latency. What counts as a wait for memory:
//! - instruction fetch: what [`super::TimingModel::pre`] adds before the instruction issues;
//! - a value still on its way from a missed line: the part of an operand stall that would not
//!   be there had the load come from L1 (the same stall computed twice, [`Recorder::operands`]);
//! - what an access adds itself: an uncached read, a wait for a free fill buffer or a full
//!   write buffer, a wait for a line in flight, L1 collisions, a cache flush.
//!
//! Waits for memory-mapped registers are no matter of placement and are left out. The sum of
//! every wait equals the model's cycles less its instructions and its other rules
//! ([`Recorder::model_total`], computed from [`Stats`] alone).
//!
//! The recorder knows no names: its caller gives it the address ranges to add up by ([`Span`]).
//!
//! [`Assume`] prices address ranges as if they were in another memory. The program and its
//! data stay where they are; only the model sees the other address.

// Without both features there is nothing to record: most of this is unused then.
#![cfg_attr(
    not(all(feature = "timing-fetch", feature = "timing-data")),
    allow(dead_code)
)]

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::mem::{self, Region, Tags};
use super::pipe::{producer, regs_of, sync_kind, PipeState, Producer, SyncKind};
use super::rules::RuleId;
use super::{Stats, RULES};
use crate::decode::{Insn, NREG};
use crate::interp::cplb::Mmu;

/// A multiplicative hasher for addresses and small ids. The maps are sorted before anything is
/// shown, so their order never reaches a report.
#[derive(Clone, Default)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b));
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(v)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

/// The id of an address no [`Span`] holds.
pub const OUTSIDE: u32 = u32::MAX;

/// An address range `[start, end)` whose accesses add up under `id` (several may share one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub id: u32,
}

/// Why the core waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Wait {
    /// Fetching instructions.
    Fetch = 0,
    /// For a loaded value whose cache line was still on its way.
    Load = 1,
    /// For a read that does not go through the cache.
    Uncached = 2,
    /// For a free fill buffer: too many cache lines on their way at once.
    Busy = 3,
    /// For room in the write buffer.
    Store = 4,
    /// Two accesses to one L1 sub-bank in one cycle.
    Bank = 5,
    /// An access across an 8-byte boundary in L1.
    Split = 6,
    /// For a DMA access to the same L1 sub-bank.
    Dma = 7,
    /// Flushing a cache line.
    Flush = 8,
}

impl Wait {
    pub const COUNT: usize = 9;
    pub const ALL: [Wait; Wait::COUNT] = [
        Wait::Fetch,
        Wait::Load,
        Wait::Uncached,
        Wait::Busy,
        Wait::Store,
        Wait::Bank,
        Wait::Split,
        Wait::Dma,
        Wait::Flush,
    ];
}

/// Why a cache line was not there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Miss {
    /// Never read before.
    First = 0,
    /// The cache is too small for what the program used since.
    Capacity = 1,
    /// A cache of the same size without sets would still have held it: other lines of the
    /// same set pushed it out.
    Conflict = 2,
    /// The program had flushed it out itself.
    Flushed = 3,
}

/// What was recorded of one id, as the thing accessed and as the code that ran.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObjectStat {
    /// As code: instructions issued and cycles spent.
    pub insns: u64,
    pub cycles: u64,
    /// As data: loads and stores (a copy by the boot ROM counts each of its accesses).
    pub reads: u64,
    pub writes: u64,
    /// 64-bit instruction groups fetched.
    pub fetches: u64,
    /// Cycles waited for it, by [`Wait`].
    pub waits: [u64; Wait::COUNT],
    /// Of those, what would be gone with it in L1. Less than the waits when another line was
    /// late too.
    pub saved_in_l1: u64,
    /// Of those, what would be gone with it in L2.
    pub saved_in_l2: u64,
    /// Cache misses, by [`Miss`].
    pub misses: [u64; 4],
    /// Cache lines of it pushed out, and the 4-byte words of them the program had used.
    pub lines_out: u64,
    pub words_used: u64,
    /// For what is in L1 or L2 now: the waits it would cost from DDR through the caches, from
    /// caches of the same size that hold only such lines.
    pub cost_in_ddr: u64,
}

impl ObjectStat {
    pub fn waited(&self) -> u64 {
        self.waits.iter().sum()
    }
    pub fn missed(&self) -> u64 {
        self.misses.iter().sum()
    }
}

/// The waits of one piece of code for one thing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PairStat {
    pub cycles: u64,
    pub misses: u64,
}

/// One load or store instruction, for the step it walks memory in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiteStat {
    pub id: u32,
    pub count: u64,
    pub cycles: u64,
    /// The distance between one access and the next that came up most (by a running vote), and
    /// how often it did.
    pub step: i32,
    pub same_step: u64,
    last: u32,
    votes: u32,
}

/// What the recorder counted.
#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub objects: Map<u32, ObjectStat>,
    /// `(who waited, for what)`.
    pub pairs: Map<(u32, u32), PairStat>,
    /// `(whose line was gone, who had pushed it out)`, of the [`Miss::Conflict`] misses: how
    /// many, and what they made the core wait.
    pub evictions: Map<(u32, u32), PairStat>,
    pub sites: Map<u32, SiteStat>,
    /// `(from, to)`: calls and jumps to a fixed address in other code. Such an instruction
    /// reaches 16 MB, so it does not get from one memory to another.
    pub direct_calls: Map<(u32, u32), u64>,
    /// Cycles of interrupt entries, which belong to no code.
    pub entries: u64,
    /// Cycles neither an instruction nor a rule stands for (the boot ROM's copy loops, an
    /// instruction that faulted).
    pub uncounted: u64,
    /// Operand stalls charged to memory: these are inside the hazard rules' cycles.
    pub in_hazards: u64,
}

/// A least-recently-used set of `cap` lines: a cache without sets.
#[derive(Clone, Debug, Default)]
struct Lru {
    cap: usize,
    at: Map<u32, u32>,
    /// (line, previous, next); node 0 is the ring's head.
    nodes: Vec<(u32, u32, u32)>,
}

impl Lru {
    fn resize(&mut self, cap: usize) {
        if self.cap != cap {
            *self = Lru {
                cap,
                at: Map::default(),
                nodes: vec![(u32::MAX, 0, 0)],
            };
        }
    }

    fn unlink(&mut self, k: u32) {
        let (_, p, n) = self.nodes[k as usize];
        self.nodes[p as usize].2 = n;
        self.nodes[n as usize].1 = p;
    }

    fn link_first(&mut self, k: u32) {
        let first = self.nodes[0].2;
        self.nodes[k as usize].1 = 0;
        self.nodes[k as usize].2 = first;
        self.nodes[first as usize].1 = k;
        self.nodes[0].2 = k;
    }

    /// Whether `line` was held; it is the most recent one after.
    fn touch(&mut self, line: u32) -> bool {
        if self.cap == 0 {
            return false;
        }
        if let Some(&k) = self.at.get(&line) {
            self.unlink(k);
            self.link_first(k);
            return true;
        }
        let k = if self.at.len() < self.cap {
            self.nodes.push((line, 0, 0));
            self.nodes.len() as u32 - 1
        } else {
            let k = self.nodes[0].1;
            self.unlink(k);
            let old = self.nodes[k as usize].0;
            self.at.remove(&old);
            self.nodes[k as usize].0 = line;
            k
        };
        self.at.insert(line, k);
        self.link_first(k);
        false
    }
}

/// What the recorder follows beside one real cache.
#[derive(Clone, Debug, Default)]
struct Beside {
    lru: Lru,
    /// Every line ever used.
    seen: Map<u32, ()>,
    /// Per line pushed out, who took its place.
    taken_by: Map<u32, u32>,
    /// Per line held: whose it is and the words used of it.
    held: Map<u32, (u32, u8)>,
    /// Lines the program flushed and has not used since.
    flushed: Map<u32, ()>,
}

/// A line fill the core may still wait for.
#[derive(Clone, Copy, Debug)]
struct Origin {
    /// The line as the model priced it.
    line: u32,
    id: u32,
    pc: u32,
    /// Who had pushed the line out, when that is why it missed.
    taken_by: Option<u32>,
    /// The cycle the model was asked for it, and what its critical word would have taken from
    /// L2 from then.
    asked: u64,
    crit: u8,
}

/// A register whose value came late from a line fill.
#[derive(Clone, Copy, Debug)]
struct Late {
    from: Origin,
    /// When it would have been ready from L1, and from L2.
    in_l1: Option<u64>,
    in_l2: Option<u64>,
}

/// The recorder of one core.
#[derive(Clone, Debug)]
pub struct Recorder {
    spans: Vec<Span>,
    memo: [(u32, u32, u32); 64],
    pub counts: Counts,
    /// The model's counters when counting (re)started.
    base: Stats,
    /// Bytes used, a bit per 32-byte line (every memory, by the program's own addresses).
    touched: Map<u32, u32>,
    data: Beside,
    code: Beside,
    ghost_data: [Tags; 2],
    ghost_code: Tags,
    ghost_next: u32,
    late: [Option<Late>; NREG],
    late_mask: u128,
    origins: Vec<Origin>,
    /// The code the boot ROM works for: its caller.
    caller: u32,
    flushed: u32,
}

/// The rule values the recorder compares with, read from the model's configuration.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Values {
    pub l2_fill: u64,
    pub l2_beat: u64,
    pub l2_read: u64,
    pub l2_drain: u64,
    pub l2_fetch: u64,
    pub ddr_fill: u64,
    pub ddr_read: u64,
    pub ddr_drain: u64,
    pub ddr_fetch: u64,
    pub ddr_fetch_jump: u64,
}

/// A wait to charge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Charge {
    pub kind: Wait,
    pub cycles: u64,
    pub in_l1: u64,
    pub in_l2: u64,
}

impl Charge {
    /// A wait that would be gone in L1 and last `l2` cycles from L2.
    pub fn new(kind: Wait, cycles: u64, l2: u64) -> Charge {
        Charge {
            kind,
            cycles,
            in_l1: cycles,
            in_l2: cycles.saturating_sub(l2),
        }
    }
    /// A wait no other memory would shorten.
    pub fn fixed(kind: Wait, cycles: u64) -> Charge {
        Charge {
            kind,
            cycles,
            in_l1: 0,
            in_l2: 0,
        }
    }
}

impl Recorder {
    /// `spans` in any order; where two overlap, the one that starts later wins its bytes.
    pub fn new(mut spans: Vec<Span>) -> Recorder {
        spans.retain(|s| s.end > s.start);
        spans.sort_by_key(|s| (s.start, s.end, s.id));
        for k in 1..spans.len() {
            let next = spans[k].start;
            if spans[k - 1].end > next {
                spans[k - 1].end = next;
            }
        }
        spans.retain(|s| s.end > s.start);
        Recorder {
            spans,
            memo: [(1, 0, 0); 64],
            counts: Counts::default(),
            base: Stats::default(),
            touched: Map::default(),
            data: Beside::default(),
            code: Beside::default(),
            ghost_data: [mem::new_dcache(), mem::new_dcache()],
            ghost_code: mem::new_icache(),
            ghost_next: u32::MAX,
            late: [None; NREG],
            late_mask: 0,
            origins: Vec::new(),
            caller: 0,
            flushed: 0,
        }
    }

    /// Forget the counts and count from here. What the caches held and why is kept, so a line
    /// first used before this point is no first use after it, and so is what was ever used
    /// ([`Self::touched`]).
    pub(crate) fn start(&mut self, stats: &Stats) {
        self.counts = Counts::default();
        self.base = stats.clone();
    }

    /// The core was reset: the model's counters, clock and caches start again.
    pub(crate) fn restarted(&mut self) {
        self.base = Stats::default();
        self.counts = Counts::default();
        self.touched.clear();
        self.data = Beside::default();
        self.code = Beside::default();
        self.origins.clear();
        self.late_mask = 0;
    }

    /// The id whose span holds `addr`.
    pub fn id_of(&mut self, addr: u32) -> u32 {
        let m = &mut self.memo[(addr >> 5) as usize % 64];
        if (m.0..m.1).contains(&addr) {
            return m.2;
        }
        let k = self.spans.partition_point(|s| s.start <= addr);
        match k.checked_sub(1).map(|k| self.spans[k]) {
            Some(s) if addr < s.end => {
                *m = (s.start, s.end, s.id);
                s.id
            }
            _ => OUTSIDE,
        }
    }

    /// The 32-byte lines the program used since the recorder was made, as (address, bit per
    /// byte).
    pub fn touched(&self) -> Vec<(u32, u32)> {
        let mut v: Vec<_> = self.touched.iter().map(|(&l, &m)| (l << 5, m)).collect();
        v.sort_unstable();
        v
    }

    /// Cycles waited for memory: the sum of every charge.
    pub fn total(&self) -> u64 {
        self.counts.objects.values().map(ObjectStat::waited).sum()
    }

    /// The model's cycles since counting started.
    pub fn cycles(&self, stats: &Stats) -> u64 {
        stats.cycles - self.base.cycles
    }

    pub fn insns(&self, stats: &Stats) -> u64 {
        stats.insns - self.base.insns
    }

    /// Cycles and occurrences of a rule since counting started.
    pub fn rule(&self, stats: &Stats, r: RuleId) -> (u64, u64) {
        let k = r as usize;
        (
            stats.rule_cycles[k] - self.base.rule_cycles[k],
            stats.rule_hits[k] - self.base.rule_hits[k],
        )
    }

    /// The same total from the model's own counters: its cycles, less one per instruction, less
    /// what every rule charged that is not about memory (`RuleItem` 1 to 3), plus the part of
    /// the hazard rules that is a wait for a line.
    pub fn model_total(&self, stats: &Stats) -> u64 {
        let other: u64 = RULES
            .iter()
            .filter(|r| r.item <= 3)
            .map(|r| self.rule(stats, r.id).0)
            .sum();
        (self.cycles(stats) + self.counts.in_hazards)
            .saturating_sub(self.insns(stats) + other + self.counts.uncounted)
    }

    pub(crate) fn set_caller(&mut self, pc: u32) {
        self.caller = pc;
    }

    pub(crate) fn caller(&self) -> u32 {
        self.caller
    }

    /// `cycles` of the code at `pc`, with `insns` instructions.
    pub(crate) fn ran(&mut self, pc: u32, insns: u64, cycles: u64) {
        let id = self.id_of(pc);
        let o = self.counts.objects.entry(id).or_default();
        o.insns += insns;
        o.cycles += cycles;
    }

    /// The code at `pc` called or jumped to `to`, an address in the instruction.
    pub(crate) fn called(&mut self, pc: u32, to: u32) {
        let (a, b) = (self.id_of(pc), self.id_of(to));
        if a != b {
            *self.counts.direct_calls.entry((a, b)).or_default() += 1;
        }
    }

    fn charge(&mut self, pc: u32, id: u32, taken_by: Option<u32>, c: Charge) {
        if c.cycles == 0 {
            return;
        }
        let who = self.id_of(pc);
        let o = self.counts.objects.entry(id).or_default();
        o.waits[c.kind as usize] += c.cycles;
        o.saved_in_l1 += c.in_l1;
        o.saved_in_l2 += c.in_l2;
        self.counts.pairs.entry((who, id)).or_default().cycles += c.cycles;
        if let Some(t) = taken_by {
            self.counts.evictions.entry((id, t)).or_default().cycles += c.cycles;
        }
    }

    /// Charge a wait of the code at `pc` for `addr`.
    pub(crate) fn wait(&mut self, pc: u32, addr: u32, c: Charge) {
        let id = self.id_of(addr);
        self.charge(pc, id, None, c);
        if c.cycles > 0 && c.kind != Wait::Fetch {
            if let Some(s) = self.counts.sites.get_mut(&pc) {
                s.cycles += c.cycles;
            }
        }
    }

    fn touch(&mut self, addr: u32, width: u32) {
        for a in [addr, addr.wrapping_add(width - 1)] {
            let m = self.touched.entry(a >> 5).or_default();
            let from = if a >> 5 == addr >> 5 { addr & 31 } else { 0 };
            let bits = (1u64 << ((a & 31) + 1)) - (1u64 << from);
            *m |= bits as u32;
        }
    }

    /// A load or store by the instruction at `pc` (before the model prices it).
    pub(crate) fn accessed(&mut self, pc: u32, addr: u32, width: u8, write: bool) -> u32 {
        let id = self.id_of(addr);
        let o = self.counts.objects.entry(id).or_default();
        if write {
            o.writes += 1;
        } else {
            o.reads += 1;
        }
        self.touch(addr, u32::from(width.max(1)));
        let s = self.counts.sites.entry(pc).or_default();
        s.id = id;
        s.count += 1;
        if s.count > 1 {
            let d = addr.wrapping_sub(s.last) as i32;
            if s.votes == 0 {
                (s.step, s.votes, s.same_step) = (d, 1, 1);
            } else if s.step == d {
                s.votes += 1;
                s.same_step += 1;
            } else {
                s.votes -= 1;
            }
        }
        s.last = addr;
        id
    }

    /// The data cache configuration in force: `lines` in all (0: no cache).
    pub(crate) fn data_cache(&mut self, lines: usize) {
        self.data.lru.resize(lines);
    }

    /// An access to the priced line `line` through the data (`code`: the instruction) cache,
    /// which `missed` or not and pushed `victim` out. For a [`Miss::Conflict`], who had pushed
    /// the line out.
    pub(crate) fn cached(
        &mut self,
        code: bool,
        line: u32,
        id: u32,
        words: u8,
        missed: bool,
        victim: Option<u32>,
    ) -> Option<u32> {
        let b = if code { &mut self.code } else { &mut self.data };
        if code {
            b.lru.resize(512);
        }
        let known = b.lru.touch(line);
        if !missed {
            b.held.entry(line).or_insert((id, 0)).1 |= words;
            return None;
        }
        let first = b.seen.insert(line, ()).is_none();
        let flushed = b.flushed.remove(&line).is_some();
        let kind = if first {
            Miss::First
        } else if flushed {
            Miss::Flushed
        } else if known {
            Miss::Conflict
        } else {
            Miss::Capacity
        };
        let mut out = None;
        if let Some(v) = victim {
            out = b.held.remove(&v);
            b.taken_by.insert(v, id);
        }
        b.held.insert(line, (id, words));
        let by = b.taken_by.remove(&line);
        if let Some((o, used)) = out {
            let o = self.counts.objects.entry(o).or_default();
            o.lines_out += 1;
            o.words_used += u64::from(used.count_ones());
        }
        self.counts.objects.entry(id).or_default().misses[kind as usize] += 1;
        let by = by.filter(|_| kind == Miss::Conflict);
        if let Some(t) = by {
            self.counts.evictions.entry((id, t)).or_default().misses += 1;
        }
        by
    }

    /// A miss of `pc` on something of `id`.
    pub(crate) fn missed(&mut self, pc: u32, id: u32) {
        let who = self.id_of(pc);
        self.counts.pairs.entry((who, id)).or_default().misses += 1;
    }

    /// Something in L1 or L2 used as data: what it would cost from DDR.
    pub(crate) fn demoted_data(
        &mut self,
        block: Option<usize>,
        addr: u32,
        id: u32,
        write: bool,
        v: &Values,
    ) {
        let cost = match block {
            Some(b) => match self.ghost_data[b].access(addr, true, write) {
                mem::Lookup::Miss { .. } if !write => v.ddr_fill,
                _ => 0,
            },
            None if write => 0,
            None => v.ddr_read,
        };
        self.counts.objects.entry(id).or_default().cost_in_ddr += cost;
    }

    /// A 64-bit group of instructions fetched at `addr`.
    pub(crate) fn fetched(&mut self, addr: u32, id: u32, near: bool, v: &Values) {
        self.touch(addr, 8);
        let o = self.counts.objects.entry(id).or_default();
        o.fetches += 1;
        if near {
            if let mem::Lookup::Miss { .. } = self.ghost_code.access(addr, true, false) {
                let next = std::mem::replace(&mut self.ghost_next, (addr >> 5) + 1);
                o.cost_in_ddr += if next == addr >> 5 {
                    v.ddr_fetch
                } else {
                    v.ddr_fetch_jump
                };
            }
        }
    }

    /// Charge a wait for instructions of `id`.
    pub(crate) fn fetch_wait(&mut self, pc: u32, id: u32, by: Option<u32>, c: Charge) {
        self.charge(pc, id, by, c);
    }

    /// A fill of the priced address `addr` for `id` was asked for at cycle `asked`.
    pub(crate) fn fill(&mut self, addr: u32, id: u32, pc: u32, taken_by: Option<u32>, asked: u64) {
        if self.origins.len() >= 16 {
            self.origins.remove(0);
        }
        self.origins.push(Origin {
            line: addr >> 5,
            id,
            pc,
            taken_by,
            asked,
            crit: ((addr >> 3) & 3) as u8,
        });
    }

    fn origin(&self, line: u32) -> Option<Origin> {
        self.origins.iter().rev().find(|o| o.line == line).copied()
    }

    /// How long a wait from cycle `now` for the 8 bytes at the priced address `addr`, whose
    /// line is on its way, would have lasted from L2.
    pub(crate) fn beat_in_l2(&self, addr: u32, now: u64, v: &Values) -> u64 {
        self.origin(addr >> 5).map_or(0, |o| {
            let k = ((addr >> 3) as u8).wrapping_sub(o.crit) & 3;
            (o.asked + v.l2_fill + u64::from(k) * v.l2_beat).saturating_sub(now)
        })
    }

    /// Charge the wait of the boot ROM's copy for the line of `addr` that reaches it at `data`.
    pub(crate) fn rom_load(&mut self, addr: u32, line: u32, now: u64, data: u64, v: &Values) {
        let Some(o) = self.origin(line) else {
            self.wait(self.caller, addr, Charge::new(Wait::Load, data - now, 0));
            return;
        };
        let l2 = (o.asked + v.l2_fill).saturating_sub(now);
        let c = Charge::new(Wait::Load, data - now, l2);
        self.charge(o.pc, o.id, o.taken_by, c);
    }

    /// The registers `insn` loads get their values at cycle `data`, held up by the fill of the
    /// priced line `line`; `pipe` is still as if they came from L1.
    pub(crate) fn arrives(
        &mut self,
        insn: &Insn,
        pipe: &PipeState,
        line: u32,
        data: u64,
        v: &Values,
    ) {
        let Some(from) = self.origin(line) else {
            return;
        };
        for slot in insn.slots() {
            for r in regs_of(slot.writes) {
                if producer(slot, r) != Producer::Load {
                    continue;
                }
                let at = pipe.ready[r as usize].at;
                if at.unwrap_or(0) >= data.saturating_sub(1) {
                    continue;
                }
                let l2 = data.min(from.asked + v.l2_fill).saturating_sub(1);
                self.late[r as usize] = Some(Late {
                    from,
                    in_l1: at,
                    in_l2: Some(at.unwrap_or(0).max(l2)),
                });
                self.late_mask |= 1 << r as u32;
            }
        }
    }

    /// Before `insn` issues: how much of its operand stall is a wait for lines, as the stall
    /// with the real arrival times less the stall with those values loaded from L1. It is
    /// charged to the line that arrives last. What moving that one thing to L1 or L2 would save
    /// is computed the same way with only its registers changed. Registers `insn` writes stop
    /// being late.
    pub(crate) fn operands(
        &mut self,
        pc: u32,
        insn: &Insn,
        pipe: &mut PipeState,
        value: &dyn Fn(RuleId) -> u64,
    ) {
        let sync = insn.slots().iter().any(|s| sync_kind(s) != SyncKind::Other);
        let mut reads = 0;
        for s in insn.slots() {
            reads |= s.reads.0;
        }
        let used = if sync {
            self.late_mask
        } else {
            self.late_mask & reads
        };
        if used != 0 {
            self.operand_wait(pc, insn, pipe, value, used);
        }
        let mut gone = 0;
        for s in insn.slots() {
            gone |= s.writes.0;
        }
        self.late_mask &= !gone;
    }

    fn operand_wait(
        &mut self,
        pc: u32,
        insn: &Insn,
        pipe: &mut PipeState,
        value: &dyn Fn(RuleId) -> u64,
        used: u128,
    ) {
        let regs: Vec<usize> = (0..NREG).filter(|r| used >> r & 1 != 0).collect();
        let last = regs
            .iter()
            .filter_map(|&r| self.late[r])
            .zip(regs.iter().map(|&r| pipe.ready[r].at))
            .max_by_key(|(l, at)| (*at, std::cmp::Reverse(l.from.asked)));
        let Some((blame, _)) = last else { return };
        let late = &self.late;
        let mut stall = |pick: &dyn Fn(&Late) -> Option<Option<u64>>| {
            let kept: Vec<_> = regs.iter().map(|&r| (r, pipe.ready[r].at)).collect();
            for &r in &regs {
                if let Some(at) = late[r].as_ref().and_then(pick) {
                    pipe.ready[r].at = at;
                }
            }
            let s = pipe.operand_stall(insn, value, &mut |_| {}).0;
            for (r, at) in kept {
                pipe.ready[r].at = at;
            }
            s
        };
        let real = stall(&|_| None);
        let none = stall(&|l| Some(l.in_l1));
        let cycles = real.saturating_sub(none);
        if cycles == 0 {
            return;
        }
        let id = blame.from.id;
        let l1 = stall(&|l| (l.from.id == id).then_some(l.in_l1));
        let l2 = stall(&|l| (l.from.id == id).then_some(l.in_l2));
        self.counts.in_hazards += cycles;
        self.charge(
            pc,
            id,
            blame.from.taken_by,
            Charge {
                kind: Wait::Load,
                cycles,
                in_l1: (real - l1.min(real)).min(cycles),
                in_l2: (real - l2.min(real)).min(cycles),
            },
        );
        if let Some(s) = self.counts.sites.get_mut(&blame.from.pc) {
            s.cycles += cycles;
        }
    }

    /// The program flushes the line of `addr`, priced at `priced`, out of the data or the
    /// instruction (`code`) cache.
    pub(crate) fn flushing(&mut self, code: bool, addr: u32, priced: u32) {
        self.flushed = addr;
        let b = if code { &mut self.code } else { &mut self.data };
        let line = priced >> 5;
        if b.held.remove(&line).is_some() {
            b.flushed.insert(line, ());
        }
    }

    pub(crate) fn flush_wait(&mut self, pc: u32, cycles: u64) {
        self.wait(pc, self.flushed, Charge::new(Wait::Flush, cycles, cycles));
    }
}

/// The memories a range can be priced in ([`Assume`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    L1Code,
    L1Data,
    L2,
    Ddr,
}

/// Address ranges priced as if they were in another memory.
///
/// Each gets addresses of its new memory that nothing real uses, in the order given, keeping
/// its offset within a cache line. Whether those are cacheable is taken from a real address of
/// that memory (`like_*`), as the program set it up.
#[derive(Clone, Debug, Default)]
pub struct Assume {
    /// (start, end, address priced for `start`), sorted.
    map: Vec<(u32, u32, u32)>,
    like_l2: u32,
    like_ddr_data: u32,
    like_ddr_code: u32,
}

/// Where each [`Place`]'s stand-in addresses are: in the memory's range for the model
/// ([`mem::region`]), past the memory the chip has.
const ARENAS: [(Place, u32, u32); 4] = [
    (Place::L1Code, 0x11a1_0000, 0x11b0_0000),
    (Place::L1Data, 0x1181_0000, 0x1190_0000),
    (Place::L2, 0x0804_0000, 0x0810_0000),
    (Place::Ddr, 0x9000_0000, 0xa000_0000),
];

impl Assume {
    /// `ranges`: `(start, end, place)`. `like_*`: addresses of L2, of DDR data and of DDR code
    /// the program uses.
    pub fn new(
        ranges: &[(u32, u32, Place)],
        like_l2: u32,
        like_ddr_data: u32,
        like_ddr_code: u32,
    ) -> Result<Assume, String> {
        let mut a = Assume {
            map: Vec::new(),
            like_l2,
            like_ddr_data,
            like_ddr_code,
        };
        let mut next = ARENAS.map(|(_, base, _)| base);
        for &(start, end, place) in ranges {
            if end <= start {
                return Err(format!("{start:#010x}-{end:#010x} is no address range"));
            }
            let k = ARENAS.iter().position(|x| x.0 == place).unwrap_or(0);
            let base = next[k] + (start.wrapping_sub(next[k]) & 31);
            let stop = u64::from(base) + u64::from(end - start);
            if stop > u64::from(ARENAS[k].2) {
                return Err(format!(
                    "{start:#010x}-{end:#010x} is too large to be priced there"
                ));
            }
            next[k] = stop as u32;
            a.map.push((start, end, base));
        }
        a.map.sort_unstable();
        if let Some(w) = a.map.windows(2).find(|w| w[0].1 > w[1].0) {
            return Err(format!("{:#010x} is assumed in two places", w[1].0));
        }
        Ok(a)
    }

    /// The address `addr` is priced at.
    pub fn priced(&self, addr: u32) -> u32 {
        let k = self.map.partition_point(|m| m.0 <= addr);
        match k.checked_sub(1).map(|k| self.map[k]) {
            Some((s, e, to)) if addr < e => to + (addr - s),
            _ => addr,
        }
    }

    /// The address whose cacheability the priced address `addr` has.
    pub(crate) fn like(&self, addr: u32, code: bool) -> u32 {
        if (ARENAS[2].1..ARENAS[2].2).contains(&addr) {
            self.like_l2
        } else if (ARENAS[3].1..ARENAS[3].2).contains(&addr) {
            if code {
                self.like_ddr_code
            } else {
                self.like_ddr_data
            }
        } else {
            addr
        }
    }
}

/// How a core's L1 and caches are set up, from its memory control registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheSetup {
    pub icache: bool,
    /// The upper 16 KB of L1 data bank A, B serve as cache.
    pub dcache_a: bool,
    pub dcache_b: bool,
}

impl CacheSetup {
    pub fn of(mmu: &Mmu) -> CacheSetup {
        let cfg = (mmu.dctl >> 2) & 3;
        CacheSetup {
            icache: mmu.ictl & (1 << 2) != 0,
            dcache_a: cfg == 1 || cfg == 3,
            dcache_b: cfg == 3,
        }
    }
}

/// Whether data at `addr` goes through the data cache, and code at `addr` through the
/// instruction cache.
pub fn cacheable(mmu: &Mmu, addr: u32) -> (bool, bool) {
    (
        matches!(
            mem::data_props(mmu, addr),
            mem::DataProps::WriteBack | mem::DataProps::WriteThrough
        ) && mem::dcache_block(mmu, addr).is_some(),
        mem::icache_on(mmu) && mem::inst_cacheable(mmu, addr),
    )
}

/// Whether `addr` is in L1 or L2, which the cost of a move to DDR is worked out for.
pub(crate) fn near(addr: u32) -> bool {
    matches!(
        mem::region(addr),
        Region::L1Data | Region::L1Inst | Region::L2
    )
}
