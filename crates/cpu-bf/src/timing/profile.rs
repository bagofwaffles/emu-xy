//! Counters and the opt-in profile behind the cost report: cycles per rule, per block and per
//! function, cache and memory counters, and the values the guest's `CYCLES` reads saw. Ordered
//! containers only, so a report is a function of the run.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::rules::{RuleId, RULES};

/// Memory-side event counters (the flagged items fill them; they stay zero otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemCounters {
    pub icache_hits: u64,
    pub icache_misses: u64,
    pub fetch_uncached: u64,
    pub dcache_hits: u64,
    pub dcache_misses: u64,
    pub dcache_victims: u64,
    pub sys_loads: u64,
    pub sys_stores: u64,
    pub subbank_collisions: u64,
    pub crossed: u64,
    pub dma_collisions: u64,
    pub mmr_core_reads: u64,
    pub mmr_sys_reads: u64,
    pub mmr_sys_writes: u64,
}

impl MemCounters {
    fn fields(&self) -> [(&'static str, u64); 14] {
        [
            ("icache hits", self.icache_hits),
            ("icache misses", self.icache_misses),
            ("uncached fetches", self.fetch_uncached),
            ("dcache hits", self.dcache_hits),
            ("dcache misses", self.dcache_misses),
            ("dcache dirty victims", self.dcache_victims),
            ("uncached loads", self.sys_loads),
            ("uncached stores", self.sys_stores),
            ("L1 sub-bank collisions", self.subbank_collisions),
            ("crossed accesses", self.crossed),
            ("DMA collisions", self.dma_collisions),
            ("core MMR reads", self.mmr_core_reads),
            ("system MMR reads", self.mmr_sys_reads),
            ("system MMR writes", self.mmr_sys_writes),
        ]
    }
}

/// Always-on counters (part of the snapshot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    pub cycles: u64,
    pub insns: u64,
    /// Cycles charged under each rule (stalls, penalties, base cycles beyond one).
    pub rule_cycles: Vec<u64>,
    /// How often each rule applied (charged or not: an unknown rule still counts its
    /// occurrences, which is what tells a calibration where the unknowns matter).
    pub rule_hits: Vec<u64>,
    pub mem: MemCounters,
    /// Stall cycles from producers before the last block-mode leader: what block mode would
    /// not charge on this same instruction stream.
    pub cross_block: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            cycles: 0,
            insns: 0,
            rule_cycles: vec![0; RuleId::COUNT],
            rule_hits: vec![0; RuleId::COUNT],
            mem: MemCounters::default(),
            cross_block: 0,
        }
    }
}

impl Stats {
    #[inline]
    pub fn charge(&mut self, rule: RuleId, cycles: u64) {
        self.rule_hits[rule as usize] += 1;
        self.rule_cycles[rule as usize] += cycles;
    }
}

/// Per-block figures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockStat {
    pub entries: u64,
    pub insns: u64,
    pub cycles: u64,
}

/// Per-function figures (a function is a call target).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FnStat {
    pub calls: u64,
    /// Cycles of instructions executed while this function was innermost.
    pub exclusive: u64,
    /// Cycles from call to matching return, summed over completed calls.
    pub inclusive: u64,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    entry: u32,
    /// The address after the call: where a matching return lands.
    ret: u32,
    start: u64,
}

/// The opt-in profile. Not part of the snapshot (observation, like the hooks).
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub blocks: BTreeMap<u32, BlockStat>,
    pub functions: BTreeMap<u32, FnStat>,
    stack: Vec<Frame>,
    block: Option<u32>,
    /// The previous instruction was a return that popped a frame.
    just_returned: bool,
    /// `(pc, value)` of every instruction that read `CYCLES` or `CYCLES2`, up to
    /// [`Profile::CYCLES_READS_MAX`].
    pub cycles_reads: Vec<(u32, u64)>,
    pub cycles_reads_total: u64,
    /// Cycles outside any call observed (code entered by reset, an event or a jump).
    pub root_cycles: u64,
}

impl Profile {
    pub const CYCLES_READS_MAX: usize = 100_000;

    /// An instruction at `pc`, which started at model cycle `start`, cost `cycles`. It starts a
    /// new block when the previous one did not fall through. A new block at the return address
    /// of a stacked call that was not reached by a return (a call the functional ROM served
    /// through its trap, or a longjmp-like exit) closes that call and every call above it.
    pub fn instruction(&mut self, pc: u32, new_block: bool, cycles: u64, start: u64) {
        if new_block && !self.just_returned {
            if let Some(k) = self.stack.iter().rposition(|f| f.ret == pc) {
                while self.stack.len() > k {
                    let f = self.stack.pop().unwrap();
                    self.functions.entry(f.entry).or_default().inclusive += start - f.start;
                }
            }
        }
        self.just_returned = false;
        if new_block || self.block.is_none() {
            self.block = Some(pc);
            self.blocks.entry(pc).or_default().entries += 1;
        }
        let b = self.blocks.entry(self.block.unwrap_or(pc)).or_default();
        b.insns += 1;
        b.cycles += cycles;
        match self.stack.last() {
            Some(f) => self.functions.entry(f.entry).or_default().exclusive += cycles,
            None => self.root_cycles += cycles,
        }
    }

    pub fn call(&mut self, target: u32, ret: u32, now: u64) {
        self.functions.entry(target).or_default().calls += 1;
        self.stack.push(Frame {
            entry: target,
            ret,
            start: now,
        });
        if self.stack.len() > 4096 {
            self.stack.remove(0);
        }
    }

    pub fn ret(&mut self, now: u64) {
        if let Some(f) = self.stack.pop() {
            self.functions.entry(f.entry).or_default().inclusive += now - f.start;
            self.just_returned = true;
        }
    }

    /// Calls still open (entered, not returned from).
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub fn cycles_read(&mut self, pc: u32, value: u64) {
        self.cycles_reads_total += 1;
        if self.cycles_reads.len() < Self::CYCLES_READS_MAX {
            self.cycles_reads.push((pc, value));
        }
    }
}

/// Write the cost report: totals, the stall breakdown by rule, the memory counters, the top
/// functions and blocks. `name` maps an address to a symbol where one is known.
pub fn report(
    stats: &Stats,
    profile: Option<&Profile>,
    value: &dyn Fn(RuleId) -> u64,
    name: &dyn Fn(u32) -> Option<String>,
    top: usize,
) -> String {
    let mut s = String::new();
    let cpi = if stats.insns == 0 {
        0.0
    } else {
        stats.cycles as f64 / stats.insns as f64
    };
    let _ = writeln!(
        s,
        "cycles {}  instructions {}  cycles/instruction {:.3}",
        stats.cycles, stats.insns, cpi
    );
    let _ = writeln!(
        s,
        "cross-block stalls {} ({:.2}% of cycles): what block mode would not charge",
        stats.cross_block,
        100.0 * stats.cross_block as f64 / stats.cycles.max(1) as f64
    );
    let _ = writeln!(s, "\nrule breakdown (rules that applied):");
    let _ = writeln!(
        s,
        "  {:<22} {:>6} {:>12} {:>14} {:<16}",
        "rule", "value", "occurrences", "cycles", "status"
    );
    for r in RULES {
        let h = stats.rule_hits[r.id as usize];
        if h == 0 {
            continue;
        }
        let v = if r.value.is_none() && r.status == super::CalibrationStatus::Unknown {
            format!("{}?", value(r.id))
        } else {
            value(r.id).to_string()
        };
        let _ = writeln!(
            s,
            "  {:<22} {:>6} {:>12} {:>14} {:<16}",
            r.key,
            v,
            h,
            stats.rule_cycles[r.id as usize],
            r.status.name()
        );
    }
    let m = stats.mem;
    if m.fields().iter().any(|(_, v)| *v != 0) {
        let _ = writeln!(s, "\nmemory:");
        for (k, v) in m.fields() {
            if v != 0 {
                let _ = writeln!(s, "  {k:<24} {v}");
            }
        }
    }
    let Some(p) = profile else {
        return s;
    };
    let label = |a: u32| match name(a) {
        Some(n) => format!("{a:08x} {n}"),
        None => format!("{a:08x}"),
    };
    let mut fns: Vec<(&u32, &FnStat)> = p.functions.iter().collect();
    fns.sort_by(|a, b| b.1.exclusive.cmp(&a.1.exclusive).then(a.0.cmp(b.0)));
    let _ = writeln!(
        s,
        "\nfunctions by exclusive cycles (top {top}; {} functions, {} cycles outside any call):",
        fns.len(),
        p.root_cycles
    );
    let _ = writeln!(
        s,
        "  {:<40} {:>8} {:>14} {:>14}",
        "function", "calls", "exclusive", "inclusive"
    );
    for (a, f) in fns.iter().take(top) {
        let _ = writeln!(
            s,
            "  {:<40} {:>8} {:>14} {:>14}",
            label(**a),
            f.calls,
            f.exclusive,
            f.inclusive
        );
    }
    let mut bl: Vec<(&u32, &BlockStat)> = p.blocks.iter().collect();
    bl.sort_by(|a, b| b.1.cycles.cmp(&a.1.cycles).then(a.0.cmp(b.0)));
    let _ = writeln!(s, "\nblocks by cycles (top {top}; {} blocks):", bl.len());
    let _ = writeln!(
        s,
        "  {:<40} {:>10} {:>12} {:>14}",
        "block", "entries", "insns", "cycles"
    );
    for (a, b) in bl.iter().take(top) {
        let _ = writeln!(
            s,
            "  {:<40} {:>10} {:>12} {:>14}",
            label(**a),
            b.entries,
            b.insns,
            b.cycles
        );
    }
    let _ = writeln!(s, "\nCYCLES reads: {}", p.cycles_reads_total);
    for (pc, v) in p.cycles_reads.iter().take(top) {
        let _ = writeln!(s, "  {} -> {v}", label(*pc));
    }
    s
}
