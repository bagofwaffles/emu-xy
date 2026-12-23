//! From what one window of a run recorded to a ranking and suggestions. Everything here is
//! arithmetic on [`CoreRun`]s and a [`Map`]: no board, so the tests give it small programs.

use std::collections::{BTreeMap, BTreeSet};

use bus::memmap;
use cpu_bf::decode::{decode, Insn};
use cpu_bf::timing::waits::{CacheSetup, Counts, Miss, ObjectStat, Wait};
use cpu_bf::timing::{timeline, TimingConfig};

use super::map::{gaps, Kind, Map, Mem};

/// One core's window.
#[derive(Clone, Debug)]
pub struct CoreRun {
    pub name: &'static str,
    /// The program in its memory is not the ELF file's, so the names are not its own.
    pub other_program: bool,
    /// Cycles of the core's clock in the window.
    pub window: u64,
    /// Cycles it ran (the rest it was idle).
    pub busy: u64,
    pub insns: u64,
    /// Cycles waited for memory: the sum of every charge, and the timing model's own figure.
    pub waited: u64,
    pub model_waited: u64,
    pub counts: Counts,
    /// 32-byte lines used since the warm-up began: address, bit per byte.
    pub touched: Vec<(u32, u32)>,
    /// What devices read and wrote by DMA since then.
    pub dma: Vec<(u32, u32)>,
    pub cache: CacheSetup,
    /// Whether L2 is data-cacheable as the program set it up, and what a read of it costs when
    /// it is not.
    pub l2_cached: bool,
    pub l2_read: u64,
    /// What a call through a register, its address loaded just before, costs more than a call to
    /// a fixed address ([`far_call`]).
    pub far_call: u64,
    /// The memory rules that applied: key, status, times, cycles.
    pub rules: Vec<RuleUse>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleUse {
    pub key: &'static str,
    pub title: &'static str,
    pub status: &'static str,
    pub measured: bool,
    pub times: u64,
}

/// The cycles that `P1.L = lo; P1.H = hi; CALL (P1);` takes more than `CALL target;`, by the
/// model's rules.
pub fn far_call(cfg: &TimingConfig, predicted: bool) -> u64 {
    let cost = |code: &[&[u8]]| {
        let insns: Vec<Insn> = code.iter().filter_map(|b| decode(b).ok()).collect();
        let refs: Vec<&Insn> = insns.iter().collect();
        let t = timeline(cfg, &refs);
        t.cum.last().copied().unwrap_or(0) + t.exit_taken[usize::from(predicted)]
    };
    let far = cost(&[&[0x09, 0xe1, 0, 0], &[0x49, 0xe1, 0, 0], &[0x61, 0]]);
    far.saturating_sub(cost(&[&[0xff, 0xe3, 0xfb, 0xff]]))
}

impl CoreRun {
    pub fn object(&self, id: u32) -> ObjectStat {
        self.counts.objects.get(&id).cloned().unwrap_or_default()
    }

    /// Cycles waited for one reason.
    pub fn waited_by(&self, w: Wait) -> u64 {
        let k = w as usize;
        self.counts.objects.values().map(|o| o.waits[k]).sum()
    }

    /// What `id` in L2 would save: L2 that is not cached costs every read, not every miss.
    pub fn saved_in_l2(&self, o: &ObjectStat) -> u64 {
        if self.l2_cached {
            o.saved_in_l2
        } else {
            o.saved_in_l1.saturating_sub(o.reads * self.l2_read)
        }
    }

    /// Calls and jumps between `id` and other code that `id` in memory `to` puts out of their
    /// reach.
    pub fn far_calls(&self, map: &Map, id: u32, to: Mem) -> u64 {
        self.counts
            .direct_calls
            .iter()
            .filter(|((a, b), _)| *a == id || *b == id)
            .filter(|((a, b), _)| {
                let other = if *a == id { *b } else { *a };
                map.thing(other).is_none_or(|t| t.mem != to)
            })
            .map(|(_, n)| n)
            .sum()
    }

    /// Whether the core ran the map's program: some of its cycles are in functions it names.
    pub fn ran(&self, map: &Map) -> bool {
        self.counts
            .objects
            .iter()
            .any(|(&id, o)| o.cycles > 0 && map.thing(id).is_some_and(|t| t.kind == Kind::Code))
    }

    fn has_dma(&self, start: u32, end: u32) -> bool {
        let k = self.dma.partition_point(|r| r.1 <= start);
        self.dma.get(k).is_some_and(|r| r.0 < end)
    }
}

/// A stretch of L1 or L2 things are placed in, and what is left of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    pub name: &'static str,
    pub mem: Mem,
    pub size: u32,
    /// Of it, instruction or data cache.
    pub cache: u32,
    /// The ELF's sections in it.
    pub sections: Vec<(String, u32)>,
    /// Bytes in no section that the program or a DMA used all the same (a stack, say).
    pub unnamed: u32,
    /// Ranges in no section that nothing touched.
    pub free: Vec<(u32, u32)>,
}

impl Pool {
    pub fn free_bytes(&self) -> u32 {
        self.free.iter().map(|(a, b)| b - a).sum()
    }
    /// The largest single free range.
    pub fn largest(&self) -> u32 {
        self.free.iter().map(|(a, b)| b - a).max().unwrap_or(0)
    }
}

/// The pools as every core of `runs` leaves them: one image serves them all, so a byte is free
/// only where it is free on each.
pub fn pools(map: &Map, runs: &[CoreRun]) -> Vec<Pool> {
    let on = |f: fn(&CacheSetup) -> bool| runs.iter().any(|r| f(&r.cache));
    let kb16 = 16 * 1024;
    [
        ("L1 code", Mem::L1Code, memmap::L1_INSTR, on(|c| c.icache)),
        (
            "L1 data A",
            Mem::L1Data,
            memmap::L1_DATA_A,
            on(|c| c.dcache_a),
        ),
        (
            "L1 data B",
            Mem::L1Data,
            memmap::L1_DATA_B,
            on(|c| c.dcache_b),
        ),
        ("L1 scratch", Mem::L1Data, memmap::L1_SCRATCH, false),
        ("L2", Mem::L2, memmap::L2_SRAM, false),
    ]
    .into_iter()
    .map(|(name, mem, r, cache)| {
        // The caches take the upper 16 KB of their block.
        let cache = if cache { kb16 } else { 0 };
        let end = r.end() as u32 - cache;
        let inside: Vec<_> = map
            .sections
            .iter()
            .filter(|s| s.addr < end && s.addr + s.size > r.base)
            .collect();
        let mut free = Vec::new();
        let mut unnamed = 0;
        let taken = inside.iter().map(|s| (s.addr, s.addr + s.size));
        for (a, b) in gaps(r.base, end, taken) {
            let used = runs.iter().any(|run| {
                let k = run.touched.partition_point(|t| t.0 + 32 <= a);
                run.touched[k..]
                    .iter()
                    .take_while(|t| t.0 < b)
                    .any(|t| (0..32).any(|n| t.1 >> n & 1 != 0 && (a..b).contains(&(t.0 + n))))
                    || run.has_dma(a, b)
            });
            if used {
                unnamed += b - a;
            } else if b - a >= 4 {
                free.push((a, b));
            }
        }
        Pool {
            name,
            mem,
            size: r.size,
            cache,
            sections: inside.iter().map(|s| (s.name.clone(), s.size)).collect(),
            unnamed,
            free,
        }
    })
    .collect()
}

/// Something that would gain from another memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub id: u32,
    pub to: Mem,
    pub bytes: u32,
    /// Cycles saved in the window, per core, with `calls` taken off.
    pub saves: Vec<u64>,
    /// Cycles its calls to and from other memories would take more, per core.
    pub calls: Vec<u64>,
    /// What has to leave that memory first, each with its cost in cycles per core.
    pub out: Vec<(u32, Vec<u64>)>,
    /// A DMA moved data in it during the run.
    pub dma: bool,
}

impl Move {
    pub fn gain(&self) -> u64 {
        self.saves.iter().sum()
    }
    pub fn cost(&self) -> u64 {
        self.out.iter().flat_map(|o| &o.1).sum()
    }
}

/// Two things (or one with itself) whose lines push each other out of a cache that would have
/// room for both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    pub a: u32,
    pub b: u32,
    pub code: bool,
    pub misses: Vec<u64>,
    pub cycles: Vec<u64>,
}

/// Data read in steps wider than a cache line's worth of use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub id: u32,
    pub core: usize,
    /// The instruction with the step that waits most, and the step.
    pub pc: u32,
    pub step: i32,
    /// Lines fetched and 4-byte words used of them.
    pub lines: u64,
    pub words: u64,
    /// What the instructions with such steps waited for it.
    pub waited: u64,
    pub saves: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Advice {
    /// Moves that fit in what is free, best cycles per byte first.
    pub moves: Vec<Move>,
    /// Moves that need something rarely used to leave first.
    pub swaps: Vec<Move>,
    /// Moves that would pay but cannot be suggested, and why.
    pub held: Vec<(Move, &'static str)>,
    pub clashes: Vec<Clash>,
    pub orders: Vec<Order>,
    /// What is in L1 or L2 and hardly used: id, bytes, uses, cost of DDR per core.
    pub idle: Vec<(u32, u32, u64, Vec<u64>)>,
}

/// The least a suggestion must win: one in a thousand of a core's busy cycles.
pub const LEAST: u64 = 1000;

/// The smallest thing worth taking out of fast memory to make room.
pub const SMALLEST_OUT: u32 = 256;

fn round(bytes: u32) -> u32 {
    bytes.next_multiple_of(4)
}

/// Every id any core recorded, in order.
fn ids(runs: &[CoreRun]) -> BTreeSet<u32> {
    runs.iter()
        .flat_map(|r| r.counts.objects.keys().copied())
        .collect()
}

/// What to change. Empty for a map without sizes ([`Map::sized`]).
pub fn advise(map: &Map, runs: &[CoreRun], pools: &[Pool]) -> Advice {
    let mut a = Advice::default();
    if !map.sized {
        return a;
    }
    let worth = |per_core: &[u64]| {
        per_core
            .iter()
            .zip(runs)
            .any(|(&c, r)| c > 0 && c >= r.busy / LEAST)
    };
    a.clashes = clashes(runs, &worth);
    a.orders = orders(map, runs);

    // What is in fast memory now and hardly used (less than once a word), cheapest to give up
    // per byte first.
    let mut residents: Vec<(u32, Vec<u64>, u32)> = Vec::new();
    for (id, t) in map.things.iter().enumerate() {
        if t.kind == Kind::Unnamed || !matches!(t.mem, Mem::L1Code | Mem::L1Data | Mem::L2) {
            continue;
        }
        let id = id as u32;
        let cost: Vec<u64> = runs.iter().map(|r| r.object(id).cost_in_ddr).collect();
        let uses: u64 = runs
            .iter()
            .map(|r| r.object(id))
            .map(|o| o.reads + o.writes + o.fetches)
            .sum();
        let dma = runs.iter().any(|r| r.has_dma(t.addr, t.addr + t.size));
        if dma {
            continue;
        }
        if t.size >= SMALLEST_OUT && uses < u64::from(t.size / 4) && !worth(&cost) {
            a.idle.push((id, t.size, uses, cost.clone()));
            residents.push((id, cost, round(t.size)));
        }
    }
    a.idle.sort_by_key(|i| (std::cmp::Reverse(i.1), i.0));
    residents.sort_by(|x, y| {
        let per = |r: &(u32, Vec<u64>, u32)| r.1.iter().sum::<u64>();
        (per(x) * u64::from(y.2))
            .cmp(&(per(y) * u64::from(x.2)))
            .then(y.2.cmp(&x.2))
            .then(x.0.cmp(&y.0))
    });

    // What waits, with what each memory would save.
    let mut left: Vec<Pool> = pools.to_vec();
    let mut wanted: Vec<Move> = Vec::new();
    let far = |id: u32, to: Mem| -> Vec<u64> {
        runs.iter()
            .map(|r| r.far_calls(map, id, to) * r.far_call)
            .collect()
    };
    let less = |saves: &[u64], calls: &[u64]| -> Vec<u64> {
        let v = saves.iter().zip(calls);
        v.map(|(s, c)| s.saturating_sub(*c)).collect()
    };
    for id in ids(runs) {
        let Some(t) = map.thing(id) else { continue };
        if t.kind == Kind::Unnamed || !matches!(t.mem, Mem::Ddr | Mem::L2) {
            continue;
        }
        let stats: Vec<ObjectStat> = runs.iter().map(|r| r.object(id)).collect();
        let to = if t.kind == Kind::Code {
            Mem::L1Code
        } else {
            Mem::L1Data
        };
        let mut saves: Vec<u64> = stats.iter().map(|o| o.saved_in_l1).collect();
        if !worth(&saves) {
            continue;
        }
        let calls = far(id, to);
        if !worth(&less(&saves, &calls)) {
            let m = Move {
                id,
                to,
                bytes: round(t.size),
                saves,
                calls,
                out: Vec::new(),
                dma: false,
            };
            a.held.push((
                m,
                "too little is left of it once its calls to and from other memories are longer",
            ));
            continue;
        }
        saves = less(&saves, &calls);
        let m = Move {
            id,
            to,
            bytes: round(t.size),
            saves,
            calls,
            out: Vec::new(),
            dma: runs.iter().any(|r| r.has_dma(t.addr, t.addr + t.size)),
        };
        if t.kind == Kind::Code && stats.iter().any(|o| o.reads > 0) {
            a.held.push((
                m,
                "its own bytes are read as data, which L1 code memory does not allow",
            ));
            continue;
        }
        if m.dma {
            a.held
                .push((m, "a DMA moves data in it: only where the DMA may reach it"));
            continue;
        }
        wanted.push(m);
    }
    by_density(&mut wanted);

    // First what fits, L1 before L2; then what fits after a swap.
    let mut later = Vec::new();
    for m in wanted {
        if take(&mut left, m.to, m.bytes) {
            a.moves.push(m);
            continue;
        }
        later.push(m);
    }
    let mut gone = BTreeSet::new();
    for m in later {
        if let Some(out) = make_room(map, &mut left, &residents, &mut gone, &m) {
            a.swaps.push(Move { out, ..m });
            continue;
        }
        // Data that finds no room in L1 may still gain from L2.
        let t = &map.things[m.id as usize];
        let saves: Vec<u64> = runs
            .iter()
            .map(|r| r.saved_in_l2(&r.object(m.id)))
            .collect();
        let calls = far(m.id, Mem::L2);
        let m2 = Move {
            to: Mem::L2,
            saves: less(&saves, &calls),
            calls,
            ..m.clone()
        };
        if t.mem == Mem::Ddr && worth(&m2.saves) {
            if take(&mut left, Mem::L2, m2.bytes) {
                a.moves.push(m2);
                continue;
            }
            if let Some(out) = make_room(map, &mut left, &residents, &mut gone, &m2) {
                a.swaps.push(Move { out, ..m2 });
                continue;
            }
        }
        let most = pools
            .iter()
            .filter(|p| p.mem == m.to)
            .map(|p| p.size - p.cache)
            .max()
            .unwrap_or(0);
        let why = if m.bytes > most {
            "larger than that memory: only a part of it can move"
        } else {
            "no room, and nothing there is cheap enough to give up"
        };
        a.held.push((m, why));
    }
    by_density(&mut a.moves);
    a.swaps
        .sort_by_key(|m| (std::cmp::Reverse(m.gain() - m.cost()), m.id));
    a.held
        .sort_by_key(|(m, _)| (std::cmp::Reverse(m.gain()), m.id));
    a
}

/// Most cycles saved per byte first.
fn by_density(v: &mut [Move]) {
    v.sort_by(|x, y| {
        (y.gain() * u64::from(x.bytes))
            .cmp(&(x.gain() * u64::from(y.bytes)))
            .then(x.id.cmp(&y.id))
    });
}

/// Take `bytes` of a free range of `mem`, the smallest that fits.
fn take(pools: &mut [Pool], mem: Mem, bytes: u32) -> bool {
    let best = pools
        .iter_mut()
        .filter(|p| p.mem == mem)
        .flat_map(|p| p.free.iter_mut())
        .filter(|(a, b)| b - a >= bytes)
        .min_by_key(|(a, b)| (b - a, *a));
    match best {
        Some(f) => {
            f.0 += bytes;
            true
        }
        None => false,
    }
}

/// Give up residents of one pool until `m` fits, when they cost less than half of what `m`
/// saves. The linker packs a section, so what leaves it widens the pool's free range.
fn make_room(
    map: &Map,
    left: &mut [Pool],
    residents: &[(u32, Vec<u64>, u32)],
    gone: &mut BTreeSet<u32>,
    m: &Move,
) -> Option<Vec<(u32, Vec<u64>)>> {
    type Swap = (u64, usize, Vec<(u32, Vec<u64>)>, u32);
    let mut best: Option<Swap> = None;
    for (k, p) in left.iter().enumerate().filter(|(_, p)| p.mem == m.to) {
        let region = |addr: u32| {
            memmap_of(p.name).contains(addr) && addr < memmap_of(p.name).end() as u32 - p.cache
        };
        let mut room = p.largest();
        let mut cost = 0;
        let mut out = Vec::new();
        for (id, c, bytes) in residents {
            if room >= m.bytes {
                break;
            }
            let t = &map.things[*id as usize];
            if gone.contains(id) || !region(t.addr) || *id == m.id {
                continue;
            }
            cost += c.iter().sum::<u64>();
            if cost * 2 > m.gain() {
                break;
            }
            room += bytes;
            out.push((*id, c.clone()));
        }
        if room >= m.bytes && !out.is_empty() && cost * 2 <= m.gain() {
            // Leave in place what turned out not to be needed.
            let mut spare = room - m.bytes;
            out.retain(|(id, _)| {
                let b = round(map.things[*id as usize].size);
                let keep = b > spare;
                if !keep {
                    spare -= b;
                }
                keep
            });
            let cost = out.iter().flat_map(|o| &o.1).sum();
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, k, out, spare));
            }
        }
    }
    let (_, k, out, spare) = best?;
    gone.extend(out.iter().map(|o| o.0));
    // What stays free of the widened range.
    let p = &mut left[k];
    if let Some(f) = p.free.iter_mut().max_by_key(|(a, b)| b - a) {
        *f = (f.0, f.0 + spare);
    } else if spare > 0 {
        let base = memmap_of(p.name).base;
        p.free.push((base, base + spare));
    }
    Some(out)
}

fn memmap_of(pool: &str) -> memmap::Region {
    match pool {
        "L1 code" => memmap::L1_INSTR,
        "L1 data A" => memmap::L1_DATA_A,
        "L1 data B" => memmap::L1_DATA_B,
        "L1 scratch" => memmap::L1_SCRATCH,
        _ => memmap::L2_SRAM,
    }
}

fn clashes(runs: &[CoreRun], worth: &dyn Fn(&[u64]) -> bool) -> Vec<Clash> {
    let mut all: BTreeMap<(u32, u32), Clash> = BTreeMap::new();
    for (k, r) in runs.iter().enumerate() {
        for (&(loser, by), p) in &r.counts.evictions {
            let key = (loser.min(by), loser.max(by));
            let c = all.entry(key).or_insert_with(|| Clash {
                a: key.0,
                b: key.1,
                code: false,
                misses: vec![0; runs.len()],
                cycles: vec![0; runs.len()],
            });
            c.misses[k] += p.misses;
            c.cycles[k] += p.cycles;
            c.code |= r.object(loser).waits[Wait::Fetch as usize] > 0;
        }
    }
    let mut v: Vec<Clash> = all.into_values().filter(|c| worth(&c.cycles)).collect();
    v.sort_by_key(|c| (std::cmp::Reverse(c.cycles.iter().sum::<u64>()), c.a, c.b));
    v
}

fn orders(map: &Map, runs: &[CoreRun]) -> Vec<Order> {
    let mut v = Vec::new();
    for (core, r) in runs.iter().enumerate() {
        // Per thing, what the instructions with a steady wide step waited for it in all, and the
        // one of them that waited most.
        let mut by_id: BTreeMap<u32, (u64, u64, u32, i32)> = BTreeMap::new();
        for (&pc, s) in &r.counts.sites {
            let steady = s.count >= 32 && s.same_step * 2 >= s.count;
            // A step of a line or more leaves the rest of each line unused.
            if steady && s.step.unsigned_abs() >= 32 && s.cycles > 0 {
                let e = by_id.entry(s.id).or_insert((0, 0, u32::MAX, 0));
                e.0 += s.cycles;
                if (s.cycles, std::cmp::Reverse(pc)) > (e.1, std::cmp::Reverse(e.2)) {
                    (e.1, e.2, e.3) = (s.cycles, pc, s.step);
                }
            }
        }
        for (id, (waited, _, pc, step)) in by_id {
            let o = r.object(id);
            // Half of each line unused, at least.
            if o.lines_out < 32 || o.words_used > 4 * o.lines_out {
                continue;
            }
            // In order each line would bring eight words that are used, so as many times fewer
            // lines would be waited for.
            let saves = waited - waited * o.words_used / (8 * o.lines_out);
            if saves > 0 && saves >= r.busy / LEAST && map.thing(id).is_some() {
                v.push(Order {
                    id,
                    core,
                    pc,
                    step,
                    lines: o.lines_out,
                    words: o.words_used,
                    waited,
                    saves,
                });
            }
        }
    }
    v.sort_by_key(|o| (std::cmp::Reverse(o.saves), o.core, o.id));
    v
}

/// Why most of the misses of `o` happened.
pub fn why_missed(o: &ObjectStat) -> &'static str {
    const NAMES: [(Miss, &str); 4] = [
        (Miss::First, "first use"),
        (Miss::Capacity, "cache too small"),
        (Miss::Conflict, "pushed out"),
        (Miss::Flushed, "flushed"),
    ];
    if o.missed() == 0 {
        return "-";
    }
    let mut best = NAMES[0];
    for n in NAMES {
        if o.misses[n.0 as usize] > o.misses[best.0 as usize] {
            best = n;
        }
    }
    best.1
}
