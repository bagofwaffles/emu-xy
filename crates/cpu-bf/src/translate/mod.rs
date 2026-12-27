//! The translator tier (`docs/translator.md`): basic blocks of Blackfin+ code compiled to host code
//! with Cranelift, chained directly, with the interpreter tier as the slow path and the owner of
//! all architectural state. `docs/translator.md` is the design document.
//!
//! Structure:
//! - this module: [`Translator`] (the `Cpu`), the dispatcher loop, the translation cache, the
//!   invalidation protocol and the chaining links;
//! - [`block`]: block discovery; [`plan`]: instruction analysis; [`emit`]: IR emission;
//!   [`jit`]: the Cranelift module; [`helpers`]: what translated code calls; [`ctx`]: the
//!   shared `#[repr(C)]` types and codes.
//!
//! Architectural behaviour is the interpreter's: the translator reproduces its trace
//! instruction for instruction (the parity, corpus and boot tests check that) and only
//! `cycles()` may differ, by the amount the timing model documents (`docs/timing_model.md`). In
//! the default one-cycle-per-instruction mode it counts as the interpreter counts it.

mod ahead;
mod block;
pub mod codecache;
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(any(unix, windows), target_arch = "x86_64")
))]
mod codemem;
pub mod ctx;
mod emit;
#[cfg(feature = "oracle")]
pub mod fixture;
mod helpers;
mod irstats;
mod jit;
pub(crate) mod map;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod pin;
mod pinstats;
pub(crate) mod plan;
mod precompile;
pub(crate) mod timed;
mod wait;
mod walk;
mod warm;

pub use pinstats::PinStats;
pub use precompile::PrecompileReport;
pub use walk::WalkReport;

use std::any::Any;
use std::collections::{HashMap as StdHashMap, HashSet};
use std::hash::{BuildHasherDefault, Hash, Hasher};

/// A multiplicative hasher for the translator's integer-keyed maps (pcs, pages): SipHash was
/// ~4% of an OS run in the dispatcher's lookups. Not DoS-resistant;
/// the keys are guest addresses.
#[derive(Default)]
pub(crate) struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

type HashMap<K, V> = StdHashMap<K, V, BuildHasherDefault<AddrHasher>>;
/// A set of guest addresses under [`AddrHasher`] (only tested and grown, never iterated).
pub(crate) type AddrSet = HashSet<u32, BuildHasherDefault<AddrHasher>>;

/// The blocks overlapping one 4 KB code page, and the 64-byte granules of the page they cover.
#[derive(Default)]
struct PageBlocks {
    ids: Vec<u32>,
    /// Bit `k`: some block of `ids` covers (or covered: bits are cleared only with the entry)
    /// bytes of granule `k`. A superset, so a range that meets no marked granule overlaps no
    /// block, and `invalidate_range` skips the walk of `ids`.
    granules: u64,
}

impl PageBlocks {
    /// The granules of `page` that `[start, end)` touches (`start < end`).
    fn granules(page: u32, start: u32, end: u32) -> u64 {
        let base = page << PAGE_SHIFT;
        let last = base | ((1 << PAGE_SHIFT) - 1);
        if end <= base || start > last {
            return 0;
        }
        let lo = (start.max(base) - base) >> (PAGE_SHIFT - 6);
        let hi = (end.wrapping_sub(1).min(last) - base) >> (PAGE_SHIFT - 6);
        (u64::MAX >> (63 - hi)) & (u64::MAX << lo)
    }
}
use std::io::{Read, Write};
use std::sync::atomic::Ordering;

use cpu_api::{
    Budget, Bus, Cpu, ExcCause, Exception, Exit, HaltReason, Hooks, Ivg, MmrEvent, Regs,
    StepController, TrapSlot, Traps, WatchHit, Watches,
};

use crate::interp::{Ctl, Interp};
use ctx::{
    BlockData, Cell, Ctx, TableEntry, EXIT_BUDGET, EXIT_EVENT, EXIT_EXC, EXIT_HALT, EXIT_IDLE,
    EXIT_OK, EXIT_ROM_BKPT, EXIT_ROM_END, EXIT_STOP, STOP_MMR, ST_EXIT, ST_MMR, TABLE_BITS,
    TABLE_MASK,
};

/// Flush and recreate the JIT module once this much machine code has been emitted (the module
/// frees code only as a whole; the dispatcher checks between blocks). The OS's working set is
/// ~50K blocks of ~1.5-2 KB each per core: 64 MB flushed it every
/// ~0.7 s of guest time and recompiled it.
const CODE_LIMIT: usize = 1 << 30;
/// Budget-tail visits of a pc before its single-instruction block is compiled. Chosen by
/// measurement on a 6 s OS run: a single costs ~90 us of Cranelift, about as
/// much as a 4-instruction block; 64 compiled 6558 singles in 0.61 s, 512 compiles 1971 in
/// 0.19 s for 1.3 M more interpreter steps (-1.3% wall), 2048 was no better than 512.
const SINGLE_AFTER: u32 = 512;
/// Dispatches of a block before it is compiled; until then it runs on the interpreter from its
/// cached decode. Chosen by measurement on a 6 s OS run against compiling on the first
/// dispatch: 2 -8.5%, 8 -11.7%, 32 -14.3%, 128 -16.1%,
/// 512 -15.7% wall time; 128 compiles 30% of the blocks (Cranelift: 16.3 s -> 3.7 s).
const TIER_AFTER: u32 = 128;
/// Dispatches of a block before the pinned tier compiles it, while that tier runs: it compiles
/// without Cranelift in a few microseconds, so the interpreted tier's 127 dispatches are not worth
/// it there. Measured 1, 2, 4, 8 and 16 on the song from its snapshot and on boot to 8 s: warm-up
/// totals within 8 % of each other, 2 the lowest (it spares the compile of a block that runs once,
/// about a quarter of them, at the cost of one tier-0 dispatch of every other).
const PIN_AFTER: u32 = 2;
/// The pinned tier's code reads the line map under the timed translator (`map::Lines`): hosts
/// with the tier, without the data model.
const LINE_MAP: bool =
    cfg!(all(target_os = "macos", target_arch = "aarch64")) && !timed::EXACT_DATA;
const PAGE_SHIFT: u32 = 12;

/// The translator tier.
pub struct Translator {
    /// The interpreter: owner of the registers, CEC, CPLBs and core MMRs; the slow path.
    pub(crate) interp: Interp,
    /// The pinned-register tier (on by default; `EMU_XY_PIN=0` turns it off; `pin/mod.rs`).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pin: Option<Box<pin::PinTier>>,
    /// A pc whose next dispatch must not enter pinned code (it declined there).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pin_skip: Option<u32>,
    /// This run may serve the `Rom` slot itself, by what holds for all of it
    /// ([`Translator::serve_trap`]).
    serves: bool,
    jit: Jit,
    pub(crate) blocks: Vec<Option<Box<BlockData>>>,
    free: Vec<u32>,
    /// Blocks by start address and mode: supervisor-mode blocks, user-mode blocks, and the
    /// single-instruction blocks of budget tails (keyed with the mode).
    by_pc: HashMap<u32, u32>,
    by_pc_user: HashMap<u32, u32>,
    singles: HashMap<(u32, bool), u32>,
    /// Budget-tail visits of pcs with no single-instruction block yet (by pc and mode).
    tails: HashMap<(u32, bool), u32>,
    /// The direct-mapped table translated code uses for dynamic targets, and the block ids of
    /// its entries for the dispatcher's own lookups.
    table: Box<[TableEntry]>,
    table_ids: Vec<u32>,
    /// The dispatcher's block cache: `(key, id)` per `(pc >> 1) & TABLE_MASK`, the
    /// key `pc | user` (`pc` is even), for every block of `by_pc` and `by_pc_user`, compiled or
    /// not; `id == u32::MAX` empty. A cache of the maps, not state: a miss asks them.
    recent: Vec<(u32, u32)>,
    /// 4 KB page -> blocks overlapping it.
    pages: HashMap<u32, PageBlocks>,
    /// One bit per 4 KB page of the 32-bit space: set when `pages` has an entry (the store
    /// barrier's fast test).
    code_pages: Vec<u64>,
    /// Addresses that are (or were) hardware-loop bottoms: block boundaries.
    known_bottoms: AddrSet,
    /// Per loop bottom an `LSETUP` named, its loop top (`u32::MAX` when `LSETUP`s name it with
    /// different tops): the timed translator's loops of one block (`Timed::charge`).
    loop_tops: HashMap<u32, u32>,
    /// LB0/LB1 as last checked against `known_bottoms` (`u64::MAX`: none yet, so no register
    /// value equals it).
    last_lb: [u64; 2],
    ctx: Box<Ctx>,
    /// The page-flag map translated code reads (`map.rs`); `ctx.map` points into it.
    map: map::Map,
    /// Pinned code ran since the line map last forgot the table's lines (`lines_forget`).
    lines_used: bool,
    /// `EMU_XY_MAP_NEG=nodrop`: block registration skips the map's `W` clear (the negative
    /// control of `translate_smc`; never set in a real run).
    neg_nodrop: bool,
    /// Blocks invalidated while translated code may still reference their cells (which live in
    /// their own heap allocation, so moving the block here keeps the addresses); dropped at the
    /// next dispatcher iteration.
    graveyard: Vec<BlockData>,
    /// The exception a helper recorded, and the halt reason of the slow path.
    pub(crate) exc: Option<Exception>,
    pub(crate) halt: Option<HaltReason>,
    /// Statistics (not state).
    pub stats: Stats,
    /// Slow-path calls by operation, when `EMU_XY_STATS` is set (diagnostics, not state).
    pub(crate) slow_ops: Option<HashMap<SlowKey, u64>>,
    /// TLB-fill attribution, when `EMU_XY_STATS` is set (diagnostics, not state).
    fills: Option<Box<FillStats>>,
    /// Host time of each `run`'s entry and exit, when `EMU_XY_RUNPROF` is set (diagnostics,
    /// not state).
    runprof: Option<Box<RunProf>>,
    /// Dispatches before a block is compiled (`set_tier_after`).
    tier_after: u32,
    /// Dispatches before a block is compiled into the pinned tier, while that tier runs
    /// (`PIN_AFTER`; `EMU_XY_PIN_AFTER` overrides it, for measuring). Unread on a host without
    /// the tier.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pin_after: u32,
    /// Compile a budget-tail single on a pc's `single_after`th tail (`SINGLE_AFTER`).
    single_after: u32,
    /// `EMU_XY_DUMP`: block start addresses whose IR and host code go to stderr when compiled.
    dump: Vec<u32>,
    /// The persistent code cache (`set_code_cache`; not state: the code installed is the same
    /// either way).
    code_cache: Option<Box<codecache::Store>>,
    /// `EMU_XY_CODE_CACHE_VERIFY`: compile every cache hit afresh too and compare.
    cache_verify: bool,
    /// The exact wait-loop fast-forward (`wait.rs`, `docs/wait-loops.md`). Not state.
    pub(crate) wl: wait::WaitLoops,
    /// The timed translator (`timed.rs`): on while the interpreter holds a timing model.
    timed: Option<Box<timed::Timed>>,
    /// The cycles every `run` so far returned, and those the owner advanced the core by
    /// (`advance_idle`: served ROM routines, idle spins): the timed translator's clock for the
    /// model's access costs (`Interp::timed_base`).
    cycles_total: u64,
    /// The turns the run in progress may go on with (`Cpu::run_turns`; none in a `run`).
    turns: cpu_api::Turns,
    /// The state of a run ahead, and what it left for the next run (`ahead.rs`).
    ahead: ahead::State,
    /// The timed translator's sixteenths of a cycle not yet whole (`charge_ticks`).
    tick_carry: u64,
    /// The memory-protection epoch the fetch checks' counts last followed (`fetch_sync`).
    #[cfg_attr(not(feature = "timing-fetch"), allow(dead_code))]
    fetch_epoch: u64,
    /// SYSCFG.BPEN as `fetch_sync` last saw it (the BP table's checks hold for one value).
    #[cfg_attr(not(feature = "timing-fetch"), allow(dead_code))]
    fetch_bpen: bool,
    /// Put a block back in the dynamic-target table on a miss (`table_restore`; off with
    /// `EMU_XY_TABLE_RESTORE=off`, for measuring it). Not state.
    table_restore: bool,
    /// `EMU_XY_TURN_BLOCKS=1` (off by default, not exact): a run that has
    /// made progress ends at a block that does not fit the rest of its budget instead of
    /// finishing the budget in single steps. Where a turn ends then depends on the block
    /// extents, which depend on the translation history (the loop bottoms known, the code
    /// cache), not on the instruction stream alone: a changed schedule, and one the interpreter
    /// and a restored run need not reproduce (`docs/translator.md`, "Turns ending at a block").
    turn_blocks: bool,
    /// `EMU_XY_CACHE_LOG=PATH` (diagnostics, not state): a line per block the cache is consulted
    /// for, to `PATH.<role>` (`precompile::log_block`).
    cache_log: Option<Box<std::io::BufWriter<std::fs::File>>>,
    /// The `Rom` trap slot's owner's service (`Cpu::set_trap_service`):
    /// run at a breakpoint only that slot holds, where the owner would have served it and run
    /// the core on, so the run continues instead of returning.
    trap_service: Option<cpu_api::TrapService>,
    /// Those of its routines pinned code calls itself (`Cpu::set_pure_services`), and the calls it
    /// made since `take_pure_calls`.
    pure: HashMap<u32, cpu_api::PureService>,
    pure_calls: u64,
    /// The executed count at which the current run, or the part of it after the last trap
    /// service, began: a fresh run's 0 (the wait-loop fast-forward's "first dispatch").
    seg0: u64,
    /// `EMU_XY_WARMPROF` (diagnostics, not state): warm-up host time per guest ms (`warm.rs`).
    warm: Option<Box<warm::WarmProf>>,
    /// The load-time walk (`walk.rs`) is due at the next run: set by a restore. Not state.
    walk_due: bool,
    /// The walk is enabled (`EMU_XY_PIN_WALK=0` turns it off, for measuring). Not state.
    walk_on: bool,
}

/// The slow-path histogram's key: the slots' operations, and the template of a single
/// operation (diagnostics).
/// Hashed and compared by the template's address, which is cheap on the hot path.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SlowKey(
    pub [Option<crate::decode::Op>; 3],
    pub &'static str,
    /// The first two operands of a single operation (which registers a move names).
    pub [Option<crate::decode::Operand>; 2],
);

impl PartialEq for SlowKey {
    fn eq(&self, o: &SlowKey) -> bool {
        self.0 == o.0 && std::ptr::eq(self.1, o.1) && self.2 == o.2
    }
}

impl Eq for SlowKey {}

impl Hash for SlowKey {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.hash(h);
        (self.1.as_ptr() as usize).hash(h);
        for o in self.2.iter().flatten() {
            if let crate::decode::Operand::Reg(r) = o {
                r.hash(h);
            }
        }
    }
}

impl SlowKey {
    pub(crate) fn of(insn: &crate::decode::Insn) -> SlowKey {
        let mut ops = [None; 3];
        for (k, s) in insn.slots[..insn.nslots as usize].iter().enumerate() {
            ops[k] = Some(s.op);
        }
        let t = match (insn.nslots, insn.slots[0].syntax) {
            (1, crate::decode::Syntax::Template(t)) => t,
            _ => "",
        };
        let regs = if insn.nslots == 1 {
            [insn.slots[0].operands[0], insn.slots[0].operands[1]]
        } else {
            [None; 2]
        };
        SlowKey(ops, t, regs)
    }

    fn show(&self) -> String {
        let ops: Vec<String> = self.0.iter().flatten().map(|o| format!("{o:?}")).collect();
        let regs: Vec<String> = self
            .2
            .iter()
            .flatten()
            .filter_map(|o| match o {
                crate::decode::Operand::Reg(r) => Some(format!("{r:?}")),
                _ => None,
            })
            .collect();
        let regs = if regs.is_empty() {
            String::new()
        } else {
            format!("<{}>", regs.join(","))
        };
        if self.1.is_empty() {
            format!("{}{regs}", ops.join("+"))
        } else {
            format!("{}[{}]{regs}", ops.join("+"), self.1)
        }
    }
}

/// Counters for the report and the benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub blocks_compiled: u64,
    /// Single-instruction blocks compiled for budget tails.
    pub singles_compiled: u64,
    /// Wall time in the JIT compiler, us, when `EMU_XY_STATS` is set (diagnostics only).
    pub compile_us: u64,
    pub instructions_compiled: u64,
    pub instructions_slow: u64,
    pub dispatches: u64,
    /// Instructions run through the interpreter from translated code (`h_slow` calls).
    pub slow_calls: u64,
    /// Instructions the dispatcher stepped in the interpreter (no block at the pc).
    pub interp_steps: u64,
    /// `run` calls, and those that went to the interpreter's step loop (hooks, a step
    /// controller, a pending zero-trip skip).
    pub runs: u64,
    pub runs_interp: u64,
    pub invalidations: u64,
    pub flushes: u64,
    /// Dispatches of blocks in the interpreted tier (`run_tier0`).
    pub tier0_runs: u64,
    /// Page-flag map bits set (`map.rs`).
    pub map_fills: u64,
    /// Clears of a non-empty map: CPLB register writes, window-set changes.
    pub map_flushes: [u64; 2],
    /// Load and store helper calls (accesses the map did not serve).
    pub mem_calls: [u64; 2],
    /// Full blocks compiled that start inside another full block, and the compile time split
    /// (singles, mid-entry full blocks), us (diagnostics only, `EMU_XY_STATS`).
    pub mid_compiled: u64,
    pub compile_us_single: u64,
    pub compile_us_mid: u64,
    /// Runs that ended at the hard limit without a stop point (diagnostics only).
    pub hard_ends: u64,
    /// The persistent code cache (`docs/translator.md`): blocks installed from it, compiled
    /// and stored, entries rejected as corrupt, templates that could not be patched (compiled
    /// with the real values, not stored), and with `EMU_XY_CODE_CACHE_VERIFY` hits whose fresh
    /// template differed.
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_rejected: u64,
    pub cache_unpatchable: u64,
    pub cache_verify_mismatch: u64,
    /// Hits installed at a block's first sight (counted in `cache_hits` too), and
    /// first-sight keys that missed with an entry at the start pc, and their time, us
    /// (diagnostics only, `EMU_XY_STATS`).
    pub cache_hits_first: u64,
    pub cache_first_misses: u64,
    pub cache_first_miss_us: u64,
    /// Blocks discovered and planned (`get_block`), singles included.
    pub blocks_discovered: u64,
    /// Dispatches of compiled blocks by what came before them (diagnostics only): the start
    /// of a `run`, an interpreter step, a tier-0 run, then the previous block's exit: OK after
    /// a missing cell link, OK with a dynamic target, BUDGET, EVENT, STOP, EXC.
    pub after: [u64; 9],
    /// ROM-trap services run inside a run (`Cpu::set_trap_service`; diagnostics only).
    pub rom_inline: u64,
    /// Of those, the ones pinned code called by itself (`Cpu::set_pure_services`).
    pub rom_pure: u64,
}

/// Where the map fills come from (diagnostics, `EMU_XY_STATS`; not state). Each
/// fill is classified by the page's byte before it: empty, the other direction granted, or
/// a refill of a direction already granted (an access the probe did not serve). The kinds
/// keep the four columns of the data TLB the map replaced (a map has no conflicts: always 0)
/// and its `tlbfill` lines, so runs before and after the change compare.
struct FillStats {
    /// Fills by kind: empty page, conflict (0), other direction, refill; and misaligned.
    kinds: [u64; 5],
    /// Helper accesses that set no bit: stores to code pages, pages not certified
    /// (`RamView::certify`: no window at the arena offset holding the page and the next).
    refused: [u64; 2],
    /// By the pc of the access: fills by kind and misaligned (as `kinds`), and loads/stores.
    by_pc: StdHashMap<u32, [u64; 7]>,
    by_page: StdHashMap<u32, u64>,
    /// Fills of `R_IN`/`W_IN` (included in `kinds`).
    in_page: u64,
    /// Refused helper accesses by page and cause (as `refused`).
    refused_by_page: StdHashMap<u32, [u64; 2]>,
    /// Translated-code exits after an MMR access (`ST_EXIT` from a helper), by the pc of the
    /// accessing instruction (the blocks an MMR access cuts short).
    mmr_exits: StdHashMap<u32, u64>,
}

impl FillStats {
    fn new() -> FillStats {
        FillStats {
            kinds: [0; 5],
            refused: [0; 2],
            by_pc: StdHashMap::new(),
            by_page: StdHashMap::new(),
            refused_by_page: StdHashMap::new(),
            in_page: 0,
            mmr_exits: StdHashMap::new(),
        }
    }

    fn refuse(&mut self, page: u32, cause: usize) {
        self.refused[cause] += 1;
        self.refused_by_page.entry(page).or_default()[cause] += 1;
    }

    fn note(&mut self, before: u8, addr: u32, bit: u8, (pc, width): (u32, u8)) {
        let page = addr & !((1 << map::PAGE_SHIFT) - 1);
        let write = bit & (map::W | map::W_IN) != 0;
        if bit & (map::R_IN | map::W_IN) != 0 {
            self.in_page += 1;
        }
        let kind = if before == 0 {
            0
        } else if before & bit == 0 {
            2
        } else {
            3
        };
        let mis = width > 1 && addr & (u32::from(width) - 1) != 0;
        self.kinds[kind] += 1;
        let c = self.by_pc.entry(pc).or_default();
        c[kind] += 1;
        if mis {
            self.kinds[4] += 1;
            c[4] += 1;
        }
        c[5 + usize::from(write)] += 1;
        *self.by_page.entry(page).or_default() += 1;
    }

    fn print(&self) {
        eprintln!(
            "tlbfills: kinds empty/conflict/otherdir/refill {:?} misaligned {} refused codepage/nohost {:?}",
            &self.kinds[..4],
            self.kinds[4],
            self.refused
        );
        eprintln!("tlbfills in-page {}", self.in_page);
        let mut v: Vec<_> = self.by_pc.iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1[0] + e.1[1] + e.1[2] + e.1[3]));
        for (pc, c) in v.iter().take(25) {
            eprintln!(
                "tlbfill pc {pc:#010x} kinds {:?} mis {} ld/st {:?}",
                &c[..4],
                c[4],
                &c[5..]
            );
        }
        let mut v: Vec<_> = self.by_page.iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(*e.1));
        for (page, n) in v.iter().take(25) {
            eprintln!("tlbfill page {page:#010x} x{n}");
        }
        let mut v: Vec<_> = self.refused_by_page.iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1[0] + e.1[1]));
        for (page, n) in v.iter().take(10) {
            eprintln!("tlbrefused page {page:#010x} codepage/nohost {n:?}");
        }
        let mut v: Vec<_> = self.mmr_exits.iter().collect();
        v.sort_by_key(|e| (std::cmp::Reverse(*e.1), *e.0));
        let total: u64 = v.iter().map(|e| *e.1).sum();
        eprintln!("mmrexits: {total} at {} pcs", v.len());
        for (pc, n) in v.iter().take(400) {
            eprintln!("mmrexit {pc:#010x} x{n}");
        }
    }
}

/// The host time of `run`'s entry (to the first translated-code call) and exit (from the last
/// one), by how the run ended: budget, breakpoint (a ROM service), other (diagnostics,
/// `EMU_XY_RUNPROF`; not state).
#[derive(Default)]
struct RunProf {
    first: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
    /// Per exit kind: runs, runs that entered translated code, entry ns, exit ns, total ns.
    acc: [[u64; 5]; 3],
}

impl RunProf {
    fn note(&mut self, exit: &Exit, t0: std::time::Instant, t1: std::time::Instant) {
        let k = match exit {
            Exit::Budget => 0,
            Exit::Breakpoint(_) => 1,
            _ => 2,
        };
        let a = &mut self.acc[k];
        a[0] += 1;
        a[4] += (t1 - t0).as_nanos() as u64;
        if let (Some(f), Some(l)) = (self.first, self.last) {
            a[1] += 1;
            a[2] += (f - t0).as_nanos() as u64;
            a[3] += (t1 - l).as_nanos() as u64;
        }
    }
}

impl Drop for RunProf {
    fn drop(&mut self) {
        // The cost of one clock read, to subtract (each interval holds about one).
        let n = 1_000_000u32;
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(std::time::Instant::now());
        }
        let now_ns = t.elapsed().as_nanos() as f64 / f64::from(n);
        let mut s = format!("runprof: now {now_ns:.1} ns;");
        for (k, name) in ["budget", "breakpoint", "other"].iter().enumerate() {
            let a = &self.acc[k];
            s += &format!(
                " {name} runs {} jit {} entry_ns {} exit_ns {} total_ns {};",
                a[0], a[1], a[2], a[3], a[4]
            );
        }
        eprintln!("{s}");
    }
}

use jit::Jit;

/// With `EMU_XY_STATS` set, the counters go to stderr when the core is dropped (diagnostics).
/// The persistent code cache's new entries are written then too.
impl Drop for Translator {
    fn drop(&mut self) {
        if let Err(e) = self.save_code_cache() {
            eprintln!("translator: {e}");
        }
        // `EMU_XY_WARMPROF`: the live full blocks by their dispatches before promotion (tier 0
        // counts) and whether they start inside another block (`mid`, with `EMU_XY_STATS`).
        if self.warm.is_some() {
            let mut h = [[0u64; 10]; 2];
            for b in self.blocks.iter().flatten().filter(|b| !b.single) {
                let pinned = b.pin_tried || b.func != 0;
                let k = match b.runs {
                    _ if pinned => 9,
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3..=4 => 3,
                    5..=8 => 4,
                    9..=16 => 5,
                    17..=32 => 6,
                    33..=64 => 7,
                    _ => 8,
                };
                h[usize::from(b.mid)][k] += 1;
            }
            let line = format!(
                "blocks by tier-0 dispatches (0 1 2 3-4 5-8 9-16 17-32 33-64 65+ compiled): \
                 start {:?} mid {:?}",
                h[0], h[1]
            );
            if let Some(w) = self.warm.as_mut() {
                w.tail.push(line);
            }
        }
        // Only with `EMU_XY_STATS` (or `EMU_XY_PIN_HIST`): the line carries host times, which a
        // plain run's stderr must not (`os_report_only`'s scan read one as an address).
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self
            .pin
            .as_ref()
            .filter(|p| self.slow_ops.is_some() || p.hist.is_some())
        {
            eprintln!(
                "pin: {:?} code {} bytes; guest instructions {}",
                p.stats,
                p.code_bytes(),
                self.interp.insns
            );
            if let Some(h) = p.hist.as_ref() {
                let mut v: Vec<(&String, &u64)> = h.iter().collect();
                v.sort_by_key(|e| std::cmp::Reverse(*e.1));
                for (k, n) in v.iter().take(40) {
                    eprintln!("pin-hist {n:>10} {k}");
                }
            }
        }
        if let Some(c) = self.wl.census.as_deref() {
            c.print(self.interp.insns);
        }
        if let Some(l) = self.cache_log.as_mut() {
            let s = &self.stats;
            let _ = writeln!(
                l,
                "# blocks_compiled {} singles_compiled {} cache_hits {} cache_hits_first {} \
                 cache_misses {} cache_first_misses {} cache_unpatchable {} blocks_discovered {}",
                s.blocks_compiled,
                s.singles_compiled,
                s.cache_hits,
                s.cache_hits_first,
                s.cache_misses,
                s.cache_first_misses,
                s.cache_unpatchable,
                s.blocks_discovered
            );
            let _ = l.flush();
        }
        if let Some(h) = self.slow_ops.take() {
            let mut v: Vec<_> = h.into_iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            let top: Vec<String> = v
                .iter()
                .take(24)
                .map(|(k, n)| format!("{}={n}", k.show()))
                .collect();
            // Code placement: distinct 16 KB pages holding live block entries, and
            // entries at a page start.
            let funcs = || self.blocks.iter().flatten().filter(|b| b.func != 0);
            let pages: std::collections::HashSet<usize> = funcs().map(|b| b.func >> 14).collect();
            let at0 = funcs().filter(|b| b.func & 0x3fff == 0).count();
            eprintln!(
                "translator: {} instructions, {:?}, {} cached blocks, {} code bytes, {} entry pages, {at0} at a page start; slow ops {}",
                self.interp.insns,
                self.stats,
                self.cached_blocks(),
                self.jit.bytes,
                pages.len(),
                top.join(", ")
            );
            if let Some(st) = self.jit.irstats.as_ref() {
                eprintln!("{}", st.line());
            }
            eprintln!("waitloops: {:?} {:?}", self.wl.mode, self.wl.stats);
            if let Some(m) = self.wl.miss.as_ref() {
                let mut v: Vec<_> = m.iter().collect();
                v.sort_by_key(|e| std::cmp::Reverse(*e.1));
                let top: Vec<String> = v
                    .iter()
                    .take(12)
                    .map(|(a, n)| format!("{a:#010x}x{n}"))
                    .collect();
                eprintln!("waitloops: proof misses by memory run {}", top.join(" "));
            }
            if std::env::var_os("EMU_XY_TOP").is_some() {
                self.print_top();
            }
            if let Some(f) = self.fills.take() {
                f.print();
            }
        }
    }
}

impl Translator {
    /// `EMU_XY_TOP` (with `EMU_XY_STATS`): the most executed compiled blocks (`EMU_XY_TOP=N`,
    /// 20 when not a number), by the counters of their warm code, with their instructions
    /// (diagnostics).
    fn print_top(&self) {
        let n_top = std::env::var("EMU_XY_TOP")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(20);
        let mut v: Vec<(i64, &BlockData)> = self
            .blocks
            .iter()
            .flatten()
            .filter(|b| b.func != 0 && !b.single)
            .map(|b| (b.heat0 - b.heat.load(Ordering::Relaxed), &**b))
            .collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        let total: i64 = v.iter().map(|e| e.0).sum();
        let insns: i64 = v.iter().map(|e| e.0 * e.1.insns.len() as i64).sum();
        eprintln!("top: {total} block executions, {insns} instructions in them");
        for (n, b) in v.iter().take(n_top) {
            let slow = b.insns.iter().filter(|i| i.slow).count();
            let text: Vec<String> = b
                .insns
                .iter()
                .map(|i| crate::decode::format_insn(&i.insn, i.pc))
                .collect();
            eprintln!(
                "top {:#010x} x{n} len {} slow {slow} bytes {} term {}: {}",
                b.start,
                b.insns.len(),
                b.code_bytes,
                self.term_class(b),
                text.join(" ; ")
            );
            // `EMU_XY_TOP_BYTES`: the block's encoding, for a timing harness outside the
            // repository (derived from the image, so the file it goes to is not committed).
            if std::env::var_os("EMU_XY_TOP_BYTES").is_some() {
                let mut hex = String::new();
                for i in &b.insns {
                    for s in i.insn.slots() {
                        let parcels = u32::from(s.len) / 2;
                        for k in (0..parcels).rev() {
                            let p = (s.raw >> (16 * k)) as u16;
                            hex.push_str(&format!("{:02x}{:02x}", p as u8, p >> 8));
                        }
                    }
                }
                eprintln!("topb {:#010x} {n} {} {hex}", b.start, b.insns.len());
            }
        }
    }
}

impl Translator {
    /// Why block `b` ends, from its last instruction (diagnostics, `EMU_XY_TOP`): a loop
    /// bottom, the length cap, a trap at the next pc, an undecodable next instruction, else the
    /// terminating instruction: an event-sensitive one (`ev-*`), a static jump, call or
    /// branch, the same into a trapped (ROM) target (`rom-*`), a dynamic jump or call, `rts`,
    /// `lsetup`. `slow:` marks a terminator run by the slow path. An MMR access that ends a
    /// block early is a runtime exit, counted by pc in `mmrexit`.
    fn term_class(&self, b: &BlockData) -> String {
        use crate::decode::{Flow, Op, Reg, Target};
        let Some(last) = b.insns.last() else {
            return "empty".into();
        };
        if b.bottom {
            return "bottom".into();
        }
        if !last.term {
            return if b.insns.len() >= block::MAX_BLOCK {
                "cap"
            } else if self.interp.trapped(last.next) {
                "trap"
            } else {
                "nodecode"
            }
            .into();
        }
        let slow = if last.slow { "slow:" } else { "" };
        let slots = last.insn.slots();
        let class = if last.event {
            let text = crate::decode::format_insn(&last.insn, last.pc);
            if slots.iter().any(|s| matches!(s.op, Op::IMaskMv)) {
                if text.starts_with("cli") {
                    "ev-cli"
                } else if text.starts_with("sti") {
                    "ev-sti"
                } else {
                    "ev-imask"
                }
            } else if slots
                .iter()
                .any(|s| matches!(s.flow, Flow::Return(r) if r != Reg::Rets))
            {
                "ev-rtx"
            } else if slots.iter().any(|s| matches!(s.flow, Flow::Event)) {
                "ev-raise"
            } else if slots.iter().any(|s| matches!(s.op, Op::Sync)) {
                "ev-sync"
            } else if slots.iter().any(|s| matches!(s.op, Op::Mode)) {
                "ev-mode"
            } else {
                "ev-sysreg"
            }
        } else {
            let flow = slots
                .iter()
                .map(|s| s.flow)
                .find(|f| !matches!(f, Flow::Seq))
                .unwrap_or(Flow::Seq);
            let target = |t: Target| match t {
                Target::PcRel(o) => Some(last.pc.wrapping_add(o as u32)),
                Target::Abs(a) => Some(a),
                _ => None,
            };
            let kind =
                |t, s: &'static str, rom: &'static str, dynamic: &'static str| match target(t) {
                    Some(a) if self.interp.trapped(a) => rom,
                    Some(_) => s,
                    None => dynamic,
                };
            match flow {
                Flow::Jump(t) => kind(t, "jump", "rom-jump", "jump-dyn"),
                Flow::Call(t) => kind(t, "call", "rom-call", "call-dyn"),
                Flow::CondJump { target: t, .. } => kind(t, "branch", "rom-branch", "branch-dyn"),
                Flow::Return(_) => "rts",
                Flow::LoopSetup { .. } => "lsetup",
                Flow::Event | Flow::Seq => "other",
            }
        };
        format!("{slow}{class}")
    }

    /// An exit from translated code after an MMR access at `pc` (diagnostics, `EMU_XY_STATS`).
    pub(crate) fn note_mmr_exit(&mut self, pc: u32) {
        if let Some(f) = self.fills.as_deref_mut() {
            *f.mmr_exits.entry(pc).or_default() += 1;
        }
    }

    /// Whether something looks at each instruction or block, so that a run is the interpreter's.
    fn steps_only(&self) -> bool {
        self.interp.hooks.insn.is_some()
            || self.interp.hooks.step.is_some()
            || self.interp.hooks.block.is_some()
            || self.interp.has_step_controller()
            || self.interp.watching()
            || self.interp.zero_skip_pending()
    }

    /// One instruction (or an interrupt's entry and its handler's first one) in the interpreter,
    /// past a trap at the pc.
    pub fn step_past_trap(&mut self, bus: &mut dyn Bus) -> (u64, Exit) {
        self.interp.pass_trap(self.interp.regs.pc);
        let st = std::mem::take(&mut self.interp.static_timing);
        let r = self.interp.run(bus, Budget::instructions(1));
        self.interp.static_timing = st;
        r
    }

    /// What [`Self::mmr_status`] compares after an access: taken by a helper before it.
    pub(crate) fn mmr_mark(&self) -> MmrMark {
        MmrMark {
            epoch: self.interp.mmu.memo_epoch(),
            gen: self.interp.ram.gen(),
            turn_end: self.interp.turn_end,
        }
    }

    /// The status of a completed MMR access by translated code at `pc`. `ST_MMR` when
    /// the dispatcher's visit after the instruction would only have re-entered translated code
    /// at the next one: it would take `mmr_seen` and find `Bus::yield_requested` false (a pure
    /// query, asked here in the same state), the soft budget is not used up (`progress` is the
    /// instruction's `run_n + at`, so the visit's `n` is `progress + 1`; `n >= hard` implies
    /// `n >= soft`), and `Cec::pending` finds no event (ILAT, IMASK and IPEND are final: the
    /// rest of the instruction writes data and address registers only). `mmr_seen` and
    /// `turn_end` are then cleared as that visit and the next entry would. Otherwise `ST_EXIT`,
    /// the flags left set, as before: the visit acts, an earlier access of the same
    /// instruction already asked to leave, or the access changed the CPLBs or the RAM windows
    /// (the dispatcher re-reads both; kept as an exit so nothing chained relies on the old
    /// ones). `EMU_XY_EV_NEG` skips the pending test (negative control).
    pub(crate) fn mmr_status(&mut self, bus: &mut dyn Bus, pc: u32, mark: MmrMark) -> i64 {
        if !mark.turn_end
            && mark.epoch == self.interp.mmu.memo_epoch()
            && mark.gen == self.interp.ram.gen()
            && self.interp.progress + 1 < self.ctx.soft
            && (self.jit.ev_neg || self.interp.pending_event().is_none())
            && !bus.yield_requested()
        {
            self.interp.turn_end = false;
            self.interp.mmr_seen = false;
            ST_MMR
        } else {
            self.note_mmr_exit(pc);
            ST_EXIT
        }
    }
}

impl Default for Translator {
    fn default() -> Self {
        Translator::new()
    }
}

impl Translator {
    pub fn new() -> Translator {
        // Diagnostics: `EMU_XY_DUMP` (comma-separated hex block
        // addresses). Not state.
        let dump = std::env::var("EMU_XY_DUMP")
            .map(|v| {
                v.split(',')
                    .filter_map(|x| u32::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok())
                    .collect()
            })
            .unwrap_or_default();
        let table: Vec<TableEntry> = (0..1usize << TABLE_BITS)
            .map(|_| TableEntry::empty())
            .collect();
        Translator {
            interp: Interp::new(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            // On by default (owner's decision, 2026-11-30); `EMU_XY_PIN=0` runs Cranelift alone.
            pin: if std::env::var("EMU_XY_PIN").map_or(true, |v| v != "0") {
                pin::PinTier::new().map(Box::new)
            } else {
                None
            },
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            pin_skip: None,
            serves: false,
            jit: Jit::new(),
            blocks: Vec::new(),
            free: Vec::new(),
            by_pc: HashMap::default(),
            by_pc_user: HashMap::default(),
            singles: HashMap::default(),
            tails: HashMap::default(),
            table: table.into_boxed_slice(),
            table_ids: vec![u32::MAX; 1 << TABLE_BITS],
            recent: vec![(0, u32::MAX); 1 << TABLE_BITS],
            pages: HashMap::default(),
            code_pages: vec![0; 1 << (32 - PAGE_SHIFT - 6)],
            known_bottoms: AddrSet::default(),
            loop_tops: HashMap::default(),
            last_lb: [u64::MAX; 2],
            ctx: Box::new(Ctx {
                budget: 0,
                over: 0,
                stop: 0,
                run_budget: 0,
                miss_cell: 0,
                exc_code: 0,
                exc_pc: 0,
                tr: std::ptr::null_mut(),
                bus: std::ptr::null_mut::<NoBus>() as *mut dyn Bus,
                map: 0,
                run_n: 0,
                arena: 0,
                soft: 0,
                regs: std::ptr::null_mut(),
                ccen: 0,
                spill: [0; 2],
                pin_next: 0,
                unit: 1,
                bp: 0,
                cyc_live: 1,
                icgen: 0,
                dtags: [0; 2],
                ddirty: [0; 2],
                dfill: 0,
                pin_save: [0; 6],
                own: 0,
                ltab: 0,
                pin_map: 0,
                lines: 0,
                est: [0; 2],
                turns: 0,
                ahead: 0,
                turn_step: 0,
                from_stop: 0,
                turns_used: 0,
                turns_begun: 0,
                late: [0; 3],
                pure: 0,
            }),
            turns: cpu_api::Turns::default(),
            ahead: ahead::State::default(),
            map: map::Map::default(),
            lines_used: false,
            neg_nodrop: std::env::var("EMU_XY_MAP_NEG").is_ok_and(|v| v == "nodrop"),
            graveyard: Vec::new(),
            exc: None,
            halt: None,
            stats: Stats::default(),
            slow_ops: std::env::var_os("EMU_XY_STATS").map(|_| HashMap::default()),
            fills: std::env::var_os("EMU_XY_STATS").map(|_| Box::new(FillStats::new())),
            runprof: std::env::var_os("EMU_XY_RUNPROF").map(|_| Box::default()),
            tier_after: TIER_AFTER,
            pin_after: std::env::var("EMU_XY_PIN_AFTER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(PIN_AFTER)
                .max(1),
            single_after: SINGLE_AFTER,
            dump,
            code_cache: None,
            cache_verify: std::env::var_os("EMU_XY_CODE_CACHE_VERIFY").is_some(),
            wl: wait::WaitLoops::new(),
            timed: None,
            cycles_total: 0,
            tick_carry: 0,
            fetch_epoch: u64::MAX,
            fetch_bpen: false,
            table_restore: std::env::var("EMU_XY_TABLE_RESTORE").map_or(true, |v| v != "off"),
            turn_blocks: std::env::var("EMU_XY_TURN_BLOCKS").is_ok_and(|v| v != "0" && v != "off"),
            cache_log: None,
            trap_service: None,
            pure: HashMap::default(),
            pure_calls: 0,
            seg0: 0,
            warm: warm::WarmProf::from_env(),
            walk_due: false,
            walk_on: std::env::var("EMU_XY_PIN_WALK").map_or(true, |v| v != "0"),
        }
    }

    /// Run timed (`timed.rs`): install a timing model of `cfg` in the interpreter, now and
    /// after every restore of a snapshot taken without one (`Interp::keep_timing_model`).
    pub fn keep_timing_model(&mut self, cfg: crate::timing::TimingConfig) {
        self.interp.keep_timing_model(cfg);
    }

    /// Use the persistent code cache in directory `dir` for this core, `role` naming its file
    /// there (`master`, `slave`); `docs/translator.md`, "The persistent code cache". The file is
    /// read now and written back when the core is dropped. Not state: no guest-visible effect.
    /// Refused on a host without the template path (`codecache::HOST`).
    pub fn set_code_cache(&mut self, dir: &std::path::Path, role: &str) -> Result<(), String> {
        if !codecache::HOST {
            return Err(
                "the code cache needs an AArch64 or x86-64 host; compiling every block".into(),
            );
        }
        let store = codecache::Store::open(dir, role, self.jit.version())?;
        self.code_cache = Some(Box::new(store));
        if let Some(p) = std::env::var_os("EMU_XY_CACHE_LOG") {
            let mut p = std::path::PathBuf::from(p).into_os_string();
            p.push(format!(".{role}"));
            match std::fs::File::create(&p) {
                Ok(f) => self.cache_log = Some(Box::new(std::io::BufWriter::new(f))),
                Err(e) => eprintln!("translator: EMU_XY_CACHE_LOG {}: {e}", p.to_string_lossy()),
            }
        }
        Ok(())
    }

    /// `EMU_XY_CODE_CACHE_VERIFY` from code: compile every cache hit afresh too and count the
    /// hits whose installed bytes would differ (`Stats::cache_verify_mismatch`). Diagnostics.
    pub fn set_code_cache_verify(&mut self, on: bool) {
        self.cache_verify = on;
    }

    /// Entries in the persistent code cache (read and added), when one is set.
    pub fn code_cache_len(&self) -> Option<usize> {
        self.code_cache.as_ref().map(|c| c.len())
    }

    /// Write the persistent code cache's new entries now (also done on drop).
    pub fn save_code_cache(&mut self) -> Result<(), String> {
        match self.code_cache.as_mut() {
            Some(c) => c.save(),
            None => Ok(()),
        }
    }

    /// The interpreter core underneath (registers, CEC, CPLBs, diagnostics).
    pub fn interp(&self) -> &Interp {
        &self.interp
    }

    pub fn interp_mut(&mut self) -> &mut Interp {
        &mut self.interp
    }

    /// Compile a block on its `n`th dispatch and interpret it from its decode before that (the
    /// interpreted tier, `docs/translator.md`); 1 compiles on the first, as the tests of
    /// translated code want. Default `TIER_AFTER`. Not state: no guest-visible effect.
    /// Turn the pinned-register tier on or off (flushes the cache). False when
    /// the host has no such tier.
    pub fn set_pinned(&mut self, on: bool) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.flush();
            self.pin = if on {
                pin::PinTier::new().map(Box::new)
            } else {
                None
            };
            !on || self.pin.is_some()
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            !on
        }
    }

    /// Whether the pinned tier holds a block starting at `pc` (coverage measurements).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn pin_has(&self, pc: u32) -> bool {
        self.pin.as_ref().is_some_and(|p| p.has_pc(pc))
    }

    /// Benchmarks only: the pinned tier links the block at `start`, when it compiles it, to
    /// itself ([`Self::bench_self_link`]).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[doc(hidden)]
    pub fn bench_pin_self(&mut self, start: u32) {
        if let Some(p) = self.pin.as_mut() {
            p.self_link = Some(start);
        }
    }

    /// Tests only: the pinned tier, from an empty cache, compiles every instruction but a
    /// block's ending transfer as a call-out, to compare what an instruction costs either way.
    /// Nothing on a host without the tier.
    #[doc(hidden)]
    pub fn set_pin_callouts(&mut self, on: bool) {
        self.flush();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            p.callouts_only = on;
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = on;
    }

    /// The pinned tier's static count of the block at `pc`.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn pin_counts(&self, pc: u32) -> Option<([[usize; 8]; 2], bool)> {
        self.pin.as_ref().and_then(|p| p.counts(pc))
    }

    /// The pinned tier's counters, when it is on (always `None` on a host without the tier).
    pub fn pin_stats(&self) -> Option<PinStats> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return self.pin.as_ref().map(|p| p.stats);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        None
    }

    /// Benchmarks only: Cranelift code goes on in fresh memory, dense (`codemem.rs`, the
    /// default) or a mapping for each block; flushes the cache.
    #[doc(hidden)]
    pub fn bench_code_memory(&mut self, dense: bool) {
        self.flush();
        self.graveyard.clear();
        self.jit = Jit::with_memory("none", dense);
    }

    /// Benchmarks only (a block timing harness): link block `start`'s static
    /// successors to itself on both tiers, so a run repeats it. Both its cells point at its
    /// own Cranelift function and (with the pinned tier on) the tier links its sites to its
    /// own entry when it compiles it: call [`Self::bench_pin_self`] before the first run.
    #[doc(hidden)]
    pub fn bench_self_link(&mut self, start: u32) -> bool {
        let Some(&id) = self.by_pc.get(&start) else {
            return false;
        };
        let Some(b) = self.blocks[id as usize].as_ref() else {
            return false;
        };
        if b.func == 0 {
            return false;
        }
        for c in b.cells.iter() {
            c.func.store(b.func, Ordering::Relaxed);
        }
        true
    }

    pub fn set_tier_after(&mut self, n: u32) {
        self.tier_after = n.max(1);
    }

    /// Compile a budget tail's single-instruction block on the pc's `n`th tail and interpret
    /// the tail before that. Default `SINGLE_AFTER`. Not state: no guest-visible effect (the
    /// turn-end determinism tests vary it).
    pub fn set_single_after(&mut self, n: u32) {
        self.single_after = n.max(1);
    }

    /// Flat-memory mode for the oracle fixtures (`Interp::set_flat_memory`); flushes the cache.
    pub fn set_flat_memory(&mut self, flat: bool) {
        if self.interp.flat != flat {
            self.interp.set_flat_memory(flat);
            self.flush();
        }
    }

    pub fn strict(&self) -> crate::interp::Strict {
        self.interp.strict()
    }

    pub fn last_exception(&self) -> Option<Exception> {
        self.interp.last_exception()
    }

    /// Instructions executed since reset.
    pub fn instructions(&self) -> u64 {
        self.interp.insns
    }

    /// Number of live translated blocks.
    pub fn cached_blocks(&self) -> usize {
        self.blocks.iter().filter(|b| b.is_some()).count()
    }

    // ---- cache --------------------------------------------------------------------------

    /// Drop every translation.
    pub fn flush(&mut self) {
        self.stats.flushes += 1;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            p.reset();
        }
        self.wl.code_epoch += 1;
        self.wl.proofs = 0;
        for b in self.blocks.drain(..).flatten() {
            self.graveyard.push(*b);
        }
        self.free.clear();
        self.last_lb = [u64::MAX; 2];
        self.by_pc.clear();
        self.by_pc_user.clear();
        self.recent.iter_mut().for_each(|e| *e = (0, u32::MAX));
        self.singles.clear();
        self.pages.clear();
        self.code_pages.iter_mut().for_each(|w| *w = 0);
        self.map.flush();
        for e in self.table.iter() {
            e.clear();
        }
        self.table_ids.iter_mut().for_each(|x| *x = u32::MAX);
        if self.jit.bytes > CODE_LIMIT {
            self.graveyard.clear();
            let mut old = std::mem::replace(&mut self.jit, Jit::new());
            self.jit.irstats = old.irstats.take();
        }
    }

    fn page_of(addr: u32) -> u32 {
        addr >> PAGE_SHIFT
    }

    /// After a load (or store, `write`) of `addr` the helper path granted: let translated code
    /// access its page directly if every condition of `map.rs` holds.
    pub(crate) fn map_fill(&mut self, addr: u32, write: bool) {
        let i = &mut self.interp;
        if (i.timing.is_some() && !i.static_timing) || i.hooks.mem.is_some() || Interp::is_mmr(addr)
        {
            return;
        }
        // The data cache model sees every access outside L1 (`Interp::dc_access`).
        if i.dc_on && !timed::direct(addr) {
            return;
        }
        // The timed translator prices every access outside L1 data memory (`timed.rs`): only a
        // cacheable page may hit, through the inline tag test (`map::T`).
        let mut priced = 0;
        if i.static_timing && !timed::direct(addr) {
            match timed::priced_page(i, addr, write) {
                Some(bits) => priced = bits,
                None => return,
            }
        }
        let page = addr & !((1 << map::PAGE_SHIFT) - 1);
        if write && self.has_code(page) {
            if let Some(f) = self.fills.as_deref_mut() {
                f.refuse(page, 0);
            }
            return;
        }
        // `p + 1` too (any access starting in `p`), or `p` alone (accesses lying in it).
        let full = page
            .checked_add(1 << map::PAGE_SHIFT)
            .is_some_and(|next| !(write && self.has_code(next)))
            && self.interp.ram.certify(page, true, write);
        let bit = match (full, write) {
            (true, false) => map::R,
            (true, true) => map::W,
            (false, _) if !self.interp.ram.certify(page, false, write) => {
                if let Some(f) = self.fills.as_deref_mut() {
                    f.refuse(page, 1);
                }
                return;
            }
            // A priced page hits only as a whole (the tag test is on the full probe's path).
            (false, _) if priced != 0 => return,
            (false, false) => map::R_IN,
            (false, true) => map::W_IN,
        };
        let bit = bit | priced;
        self.map_sync();
        let sup = self.interp.supervisor();
        if let Some(f) = self.fills.as_deref_mut() {
            f.note(self.map.get(sup, addr), addr, bit, self.interp.last_mem);
        }
        self.map.insert(sup, addr, bit);
        self.stats.map_fills += 1;
    }

    /// The 4 KiB code pages of `[start, end)`.
    fn pages_of((start, end): (u32, u32)) -> std::ops::RangeInclusive<u32> {
        Self::page_of(start)..=Self::page_of(end - 1)
    }

    /// Whether the 4 KiB code page of `addr` holds a block (the barrier's fast test).
    fn has_code(&self, addr: u32) -> bool {
        let page = Self::page_of(addr);
        self.code_pages[(page >> 6) as usize] & (1u64 << (page & 63)) != 0
    }

    /// The page-flag map's clear counters as they stand (CPLB changes, window-set changes);
    /// `stats.map_flushes` takes them at the end of each run.
    pub fn map_clears(&self) -> [u64; 2] {
        [self.map.flushes_mmu, self.map.flushes_ram]
    }

    /// After a helper that may have changed the CPLBs (a core MMR store) or the mode (the slow
    /// path): forget stale bits; the maps for the mode now in force, for `Ctx::map` and
    /// `Ctx::pin_map`.
    pub(crate) fn map_resync(&mut self) -> (usize, usize) {
        self.map_sync();
        let sup = self.interp.supervisor();
        (self.map.table(sup), self.map.pin_table(sup))
    }

    /// Before an entry into translated code: the line map (`map::Lines`) is there while the
    /// timed translator's estimate prices the pinned tier's accesses, and the timing model
    /// tells it of the lines its table drops. A model without it has an empty table, so the
    /// map starts empty too.
    fn lines_sync(&mut self) {
        if !LINE_MAP {
            return;
        }
        let Some(t) = self.interp.timing.as_deref_mut() else {
            return;
        };
        if !self.map.attached(t.line_map()) {
            t.set_line_map(self.map.attach_lines());
            self.ctx.lines = self.map.lines_base();
            self.lines_used = false;
        }
    }

    /// Before Cranelift's code, which takes slots of the recent-line table itself
    /// (`emit::Emitter::est_charge`): the line map forgets the lines the table holds.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    fn lines_forget(&mut self) {
        if std::mem::take(&mut self.lines_used) {
            if let Some(t) = self.interp.timing.as_deref() {
                t.forget_lines();
            }
        }
    }

    /// Tests: whether the line map says only what the page map and the recent-line table do; the
    /// lines it has a bit for (`Map::check_lines`).
    #[doc(hidden)]
    pub fn check_line_map(&self, all: bool) -> Result<usize, String> {
        let t = self.interp.timing.as_deref();
        if t.is_none_or(|t| !self.map.attached(t.line_map())) {
            // Attached again, empty, at the next entry.
            return Ok(0);
        }
        self.map
            .check_lines(all, &|l| t.is_some_and(|t| t.line_at(l) == l))
    }

    /// The map's clear counters reach `stats.map_flushes` at the end of each run
    /// (`run_translated`), not at every dispatch.
    #[inline]
    fn map_sync(&mut self) {
        self.map
            .sync(self.interp.mmu.memo_epoch(), self.interp.ram.gen());
    }

    /// Whether `[addr, addr + width)` overlaps translated code; a store there drops the blocks.
    pub(crate) fn code_written(&mut self, addr: u32, width: u32) -> bool {
        let end = addr.wrapping_add(width);
        let mut hit = false;
        for page in Self::page_of(addr)..=Self::page_of(end.wrapping_sub(1)) {
            if self.code_pages[(page >> 6) as usize] & (1u64 << (page & 63)) != 0 {
                hit = true;
            }
        }
        if hit {
            self.invalidate_range(addr, end);
        }
        hit
    }

    /// Drop the blocks overlapping `[start, end)`.
    pub(crate) fn invalidate_range(&mut self, start: u32, end: u32) {
        if start >= end {
            return;
        }
        let mut victims = Vec::new();
        for page in Self::page_of(start)..=Self::page_of(end - 1) {
            // The bitmap first: most ranges (DMA into data buffers, every quantum) hold no code.
            if self.code_pages[(page >> 6) as usize] & (1u64 << (page & 63)) == 0 {
                continue;
            }
            if let Some(pb) = self.pages.get(&page) {
                // Stores into the data of a page that also holds code: no block's bytes there.
                if pb.granules & PageBlocks::granules(page, start, end) == 0 {
                    continue;
                }
                for &id in &pb.ids {
                    if let Some(b) = self.blocks[id as usize].as_ref() {
                        let hit = b.extents().any(|(lo, hi)| lo < end && hi > start);
                        if hit && !victims.contains(&id) {
                            victims.push(id);
                        }
                    }
                }
            }
        }
        for id in victims {
            self.remove_block(id);
        }
    }

    fn remove_block(&mut self, id: u32) {
        let Some(b) = self.blocks[id as usize].take() else {
            return;
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            p.remove(id);
        }
        self.stats.invalidations += 1;
        self.wl.code_epoch += 1;
        if b.wl_proof.is_some() {
            self.wl.proofs -= 1;
        }
        for (owner, k) in &b.incoming {
            if let Some(o) = self.blocks[*owner as usize].as_ref() {
                if let Some(c) = o.cells.get(*k as usize) {
                    if c.target == b.start {
                        c.func.store(0, Ordering::Relaxed);
                    }
                }
            }
        }
        if !b.single {
            let slot = Self::recent_slot(b.start);
            if self.recent[slot] == (Self::recent_key(b.start, b.sup), id) {
                self.recent[slot] = (0, u32::MAX);
            }
        }
        if b.single {
            self.singles.remove(&(b.start, b.sup));
        } else if b.sup {
            self.by_pc.remove(&b.start);
            let slot = ((b.start >> 1) & TABLE_MASK) as usize;
            let e = &self.table[slot];
            if e.pc.load(Ordering::Relaxed) == b.start {
                e.clear();
                self.table_ids[slot] = u32::MAX;
            }
        } else {
            self.by_pc_user.remove(&b.start);
        }
        for page in b.extents().flat_map(Self::pages_of) {
            if let Some(pb) = self.pages.get_mut(&page) {
                // The granules stay marked (a superset): cleared with the page's last block.
                pb.ids.retain(|x| *x != id);
                if pb.ids.is_empty() {
                    self.pages.remove(&page);
                    self.code_pages[(page >> 6) as usize] &= !(1u64 << (page & 63));
                }
            }
        }
        self.free.push(id);
        self.graveyard.push(*b);
    }

    /// An `LSETUP`'s loop, bottom `b` and top `t` (`loop_tops`).
    fn note_loop(&mut self, b: u32, t: u32) {
        let e = self.loop_tops.entry(b).or_insert(t);
        if *e != t {
            *e = u32::MAX;
        }
    }

    /// The timed translator's costs of a block of `insns` (`bottom`: it ends at a known loop
    /// bottom), with its loads' slack given to the timing model (`TimingModel::note_slack`).
    fn timed_charge(
        &mut self,
        insns: &[ctx::Decoded],
        bottom: bool,
    ) -> Option<crate::timing::Timeline> {
        let t = self.timed.as_ref()?;
        let (first, last) = (insns.first()?, insns.last()?);
        let wrap = timed::EXACT_DATA && bottom && self.loop_tops.get(&last.pc) == Some(&first.pc);
        let complete = bottom || last.term;
        let tl = t.charge(insns, wrap, complete);
        if let Some(m) = self
            .interp
            .timing
            .as_deref_mut()
            .filter(|_| timed::EXACT_DATA)
        {
            for &(k, s) in &tl.slack {
                m.note_slack(insns[k as usize].pc, s);
            }
        }
        Some(tl)
    }

    /// An address that is a hardware-loop bottom: no block may run across it.
    fn register_bottom(&mut self, addr: u32) {
        if !self.known_bottoms.insert(addr) {
            return;
        }
        // Blocks that contain the address other than as their last instruction.
        let mut victims = Vec::new();
        if let Some(pb) = self.pages.get(&Self::page_of(addr)) {
            for &id in &pb.ids {
                if let Some(b) = self.blocks[id as usize].as_ref() {
                    if b.start <= addr && addr < b.end {
                        let last = b.insns.last().map(|d| d.pc);
                        if last != Some(addr) || !b.bottom {
                            victims.push(id);
                        }
                    }
                }
            }
        }
        for id in victims {
            self.remove_block(id);
        }
    }

    #[inline]
    fn recent_slot(pc: u32) -> usize {
        ((pc >> 1) & TABLE_MASK) as usize
    }

    #[inline]
    fn recent_key(pc: u32, sup: bool) -> u32 {
        pc | u32::from(!sup)
    }

    fn lookup(&mut self, pc: u32, sup: bool, single: bool) -> Option<u32> {
        if single {
            return self.singles.get(&(pc, sup)).copied();
        }
        let slot = Self::recent_slot(pc);
        let key = Self::recent_key(pc, sup);
        let (k, id) = self.recent[slot];
        if k == key && id != u32::MAX {
            return Some(id);
        }
        let id = if sup {
            self.by_pc.get(&pc).copied()
        } else {
            self.by_pc_user.get(&pc).copied()
        }?;
        self.recent[slot] = (key, id);
        Some(id)
    }

    /// `EMU_XY_WARMPROF`: the clock for its notes (diagnostics).
    #[inline]
    fn warm_t0(&self) -> Option<std::time::Instant> {
        self.warm.as_ref().map(|_| std::time::Instant::now())
    }

    /// `EMU_XY_WARMPROF`: note `kind`'s host time since `t0` at the core's guest clock.
    #[inline]
    fn warm_note(&mut self, kind: warm::Kind, t0: Option<std::time::Instant>) {
        if let (Some(w), Some(t0)) = (self.warm.as_mut(), t0) {
            w.add(self.interp.regs.cycles64(), kind, t0);
        }
    }

    /// Find or translate the block at `pc`. `None` when its first instruction does not fetch
    /// or decode (the dispatcher runs that instruction on the interpreter).
    fn get_block(&mut self, bus: &mut dyn Bus, pc: u32, sup: bool, single: bool) -> Option<u32> {
        if let Some(id) = self.lookup(pc, sup, single) {
            return Some(id);
        }
        let max = if single { 1 } else { block::MAX_BLOCK };
        let tw = self.warm_t0();
        let d = block::discover(&mut self.interp, bus, pc, max, &self.known_bottoms, sup)?;
        for b in &d.new_bottoms {
            self.register_bottom(*b);
        }
        // Registering a bottom may have changed what the block should look like; rediscover
        // if the last instruction is now a bottom that was not known.
        let d = if d.new_bottoms.iter().any(|b| {
            d.insns
                .iter()
                .take(d.insns.len().saturating_sub(1))
                .any(|i| i.pc == *b)
        }) {
            block::discover(&mut self.interp, bus, pc, max, &self.known_bottoms, sup)?
        } else {
            d
        };
        self.warm_note(warm::Kind::Discover, tw);
        self.stats.blocks_discovered += 1;
        let id = match self.free.pop() {
            Some(id) => id,
            None => {
                self.blocks.push(None);
                (self.blocks.len() - 1) as u32
            }
        };
        let last = d.insns.last().expect("a block has an instruction");
        let end = last.next;
        let mid = !single
            && self.slow_ops.is_some()
            && self.pages.get(&Self::page_of(pc)).is_some_and(|pb| {
                pb.ids.iter().any(|&o| {
                    self.blocks[o as usize]
                        .as_ref()
                        .is_some_and(|b| !b.single && b.sup == sup && b.start < pc && pc < b.end)
                })
            });
        for &(b, t) in &d.loops {
            self.note_loop(b, t);
        }
        let charge = self.timed_charge(&d.insns, d.bottom).map(Box::new);
        let fetch = self
            .timed
            .as_ref()
            .and_then(|_| timed::fetch_check(pc, end, timed::bp_branch(&d.insns)));
        let skips = match d.plans.last() {
            Some(&plan::Plan::Lsetup {
                bottom,
                skip: Some(_),
                ..
            }) => Some(bottom),
            _ => None,
        };
        let data = Box::new(BlockData {
            id,
            start: pc,
            end,
            skips,
            charge,
            fetch,
            insns: d.insns,
            sup,
            single,
            bottom: d.bottom,
            mid,
            func: 0,
            plans: d.plans,
            runs: 0,
            cells: Box::new([]),
            heat: Box::new(std::sync::atomic::AtomicI64::new(0)),
            heat0: 0,
            code_bytes: 0,
            incoming: Vec::new(),
            wl_proof: None,
            // A block is witnessed from the second run it starts (`wait::FIRST_SEEN`).
            wl_wait: wait::FIRST_SEEN,
            wl_fails: 0,
            wl_hint: 0,
            pin_tried: false,
        });
        for (lo, hi) in data.extents() {
            for page in Self::pages_of((lo, hi)) {
                let pb = self.pages.entry(page).or_default();
                if pb.ids.last() != Some(&id) {
                    pb.ids.push(id);
                }
                pb.granules |= PageBlocks::granules(page, lo, hi);
                self.code_pages[(page >> 6) as usize] |= 1u64 << (page & 63);
            }
        }
        // Stores into these pages, or starting in the page before, must meet the barrier
        // again (`h_store`).
        if !self.neg_nodrop {
            for (lo, hi) in data.extents() {
                self.map
                    .drop_stores(Self::page_of(lo), Self::page_of(hi - 1));
            }
        }
        if single {
            self.singles.insert((pc, sup), id);
        } else if sup {
            self.by_pc.insert(pc, id);
        } else {
            self.by_pc_user.insert(pc, id);
        }
        self.blocks[id as usize] = Some(data);
        // Budget-tail singles have their own threshold (`SINGLE_AFTER`). A block the code cache
        // holds as promoted by a run is installed at first sight (`docs/translator.md`);
        // any other waits for its `TIER_AFTER`th dispatch in tier 0 (and is then installed from
        // the cache if a pre-translation pass put it there). With a timing model every block
        // waits: the tiers' CYCLES differ there, so a filled cache must not change when a block
        // leaves tier 0.
        if single || self.tier_after <= 1 {
            self.promote(id, false);
        } else if self.timed.is_none()
            && !self.pin_takes(single)
            && self
                .code_cache
                .as_ref()
                .is_some_and(|c| c.has_start(pc, true))
        {
            self.promote(id, true);
        }
        Some(id)
    }

    /// Compile block `id` (in the interpreted tier until now) and enter it in the table. With
    /// `only_cached`, install it only from the code cache: on a miss the block is left as it
    /// was, in tier 0. Whether it was installed.
    fn promote(&mut self, id: u32, only_cached: bool) -> bool {
        let Some((sup, single)) = self.blocks[id as usize].as_ref().map(|b| (b.sup, b.single))
        else {
            return false;
        };
        // The log's host time: the diagnostics clock of `EMU_XY_STATS` only.
        let t_log = self
            .slow_ops
            .as_ref()
            .and(self.cache_log.as_ref())
            .map(|_| std::time::Instant::now());
        // What the block's code takes from the translator's state (`precompile::Shape`, which
        // the pre-translation pass keys with): a single-instruction block chains through its
        // cells to other singles (`link_cell`), never through the table: a budget tail is one
        // dispatch, stopped exactly at the budget by each single's entry check. While the `Step`
        // slot is armed every address but the stepped pc is trapped, yet the table keeps the
        // blocks compiled before (`set_traps` drops only the hole's), so the block at the hole
        // must not chain through it: its successor is entered through the dispatcher's trap
        // check (`the_step_slot_runs_one_instruction_through_a_dynamic_chain`). Its cells are
        // empty and the dispatcher refuses to link them into a trapped address. With stats on,
        // the execution counter of `EMU_XY_TOP`.
        let precompile::Shape {
            chain,
            table,
            func_entry,
            count,
        } = self.shape(sup, single);
        let b = self.blocks[id as usize].as_mut().expect("checked above");
        let pc = b.start;
        let plans = std::mem::take(&mut b.plans);
        let heat = if count {
            &*b.heat as *const std::sync::atomic::AtomicI64 as usize
        } else {
            0
        };
        let last = b.insns.last().expect("a block has an instruction");
        let mut cells: Vec<Cell> = Vec::new();
        let mut cell_next = 0usize;
        let mut cell_target = 0usize;
        if chain {
            cells.push(Cell::new(last.next, id, 0));
            if let Some(t) = plan_static_target(&plans[plans.len() - 1]) {
                cells.push(Cell::new(t, id, 1));
            }
        }
        let cells = cells.into_boxed_slice();
        if chain {
            cell_next = &cells[0] as *const Cell as usize;
            if cells.len() > 1 {
                cell_target = &cells[1] as *const Cell as usize;
            }
        }
        let info = emit::BlockInfo {
            id: u64::from(id),
            start: pc,
            insns: &b.insns,
            plans: &plans,
            cell_next,
            cell_target,
            bottom: b.bottom,
            chain,
            table,
            func_entry,
            heat,
            charge: b.charge.as_deref(),
            fetch: b.fetch.as_ref().map_or(0, |f| f.seen.as_ptr() as usize),
            fetch_sets: b.fetch.as_ref().map_or(&[][..], |f| &f.sets),
        };
        let table_addr = self.table.as_ptr() as usize;
        // The boxed context never moves: translated code re-derives its chain state from it
        // after a helper call.
        let ctx_addr = &*self.ctx as *const Ctx as usize;
        let t0 = self.slow_ops.as_ref().map(|_| std::time::Instant::now());
        let tw = self.warm.as_ref().map(|_| std::time::Instant::now());
        let dump = self.dump.contains(&pc);
        let flat = self.interp.flat;
        // The persistent cache: a stored template is installed as `Jit::compile` installs a
        // fresh one; a fresh one is stored. The dump shows a compile.
        let key = match self.code_cache.as_ref() {
            Some(_) if !dump => Some(self.jit.key(&info, flat)),
            _ => None,
        };
        let mut hit = None;
        if let (Some(k), Some(cc)) = (key, self.code_cache.as_mut()) {
            let r = cc.rejected;
            // At first sight only an entry a run promoted; at promotion any, which is then
            // marked promoted (a pre-translated block is installed at first sight only once
            // a run has found it hot).
            if let Some(t) = cc.get(k, pc, only_cached) {
                if !only_cached {
                    cc.promote(k, pc);
                }
                if self.cache_verify {
                    // The bytes a fresh compile would install against the stored template's.
                    let fresh = self.jit.template(&info, flat, false);
                    let code =
                        |t: &codecache::Template| self.jit.patched(t, &info, table_addr, ctx_addr);
                    if fresh
                        .as_ref()
                        .and_then(code)
                        .is_none_or(|f| Some(f) != code(&t))
                    {
                        self.stats.cache_verify_mismatch += 1;
                    }
                }
                if let Some(func) = self.jit.install(&t, &info, table_addr, ctx_addr) {
                    hit = Some((func, t.code.len() as u32));
                }
            }
            self.stats.cache_rejected += cc.rejected - r;
        }
        let kind = match (hit.is_some(), only_cached) {
            (true, true) => "hit-first",
            (true, false) => "hit",
            (false, _) => "miss",
        };
        let (func, size) = match hit {
            Some(h) => {
                self.stats.cache_hits += 1;
                if only_cached {
                    self.stats.cache_hits_first += 1;
                }
                h
            }
            None if only_cached => {
                // Left in tier 0, untouched: `promote` keys it again at its `TIER_AFTER`th
                // dispatch.
                self.stats.cache_first_misses += 1;
                if let Some(t0) = t0 {
                    self.stats.cache_first_miss_us += t0.elapsed().as_micros() as u64;
                }
                b.plans = plans;
                self.warm_note(warm::Kind::CacheInstall, tw);
                if let Some(k) = key {
                    self.log_promote(id, "first-miss", k, t_log);
                }
                return false;
            }
            None => {
                let u = self.jit.unpatchable;
                let c = self.jit.compile(&info, table_addr, ctx_addr, flat, dump);
                self.stats.cache_unpatchable += self.jit.unpatchable - u;
                if let (Some(k), Some(cc), Some(t)) =
                    (key, self.code_cache.as_mut(), c.template.as_ref())
                {
                    cc.insert(k, pc, t, codecache::PROMOTED);
                    self.stats.cache_misses += 1;
                }
                (c.func, c.size)
            }
        };
        b.heat0 = i64::MAX;
        b.heat.store(b.heat0, Ordering::Relaxed);
        b.code_bytes = size;
        if let (Some(w), Some(tw)) = (self.warm.as_mut(), tw) {
            let k = if kind == "miss" {
                warm::Kind::Cranelift
            } else {
                warm::Kind::CacheInstall
            };
            w.add(self.interp.regs.cycles64(), k, tw);
        }
        if let Some(t0) = t0 {
            let us = t0.elapsed().as_micros() as u64;
            self.stats.compile_us += us;
            if single {
                self.stats.compile_us_single += us;
            } else if b.mid {
                self.stats.compile_us_mid += us;
                self.stats.mid_compiled += 1;
            }
        }
        if single {
            self.stats.singles_compiled += 1;
        }
        self.stats.blocks_compiled += 1;
        for i in &b.insns {
            if i.slow {
                self.stats.instructions_slow += 1;
            } else {
                self.stats.instructions_compiled += 1;
            }
        }
        b.func = func;
        b.cells = cells;
        // The pinned tier compiles every full block it is offered: unchained
        // user-mode ones too; budget-tail singles stay on Cranelift (its precise form runs tails).
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            if !single && (self.interp.timing.is_none() || self.timed.is_some()) {
                // A static successor the `Rom` slot holds (a call of a ROM routine): its service
                // runs in the run (`pin::p_rom`), which checks the slot again when it runs.
                let rom = plans
                    .last()
                    .and_then(plan_static_target)
                    .filter(|&t| self.interp.slot_traps(TrapSlot::Rom).contains(t));
                let bin = pin::BlockIn {
                    id,
                    start: pc,
                    insns: &b.insns,
                    plans: &plans,
                    bottom: b.bottom,
                    chain,
                    table,
                    func_entry,
                    flat: self.interp.flat,
                    self_nest: self.interp.strict.self_nest,
                    rom,
                    pure: rom.and_then(|t| self.pure.get(&t).copied()),
                    charge: b.charge.as_deref(),
                    fetch: b.fetch.as_deref(),
                };
                let tw = self.warm.as_ref().map(|_| std::time::Instant::now());
                p.compile(id, &bin);
                b.pin_tried = true;
                if let (Some(w), Some(tw)) = (self.warm.as_mut(), tw) {
                    w.add(self.interp.regs.cycles64(), warm::Kind::Pinned, tw);
                }
            }
        }
        if chain && !single {
            let slot = ((pc >> 1) & TABLE_MASK) as usize;
            self.table[slot].set(pc, func);
            self.table_ids[slot] = id;
        }
        if let Some(k) = key {
            self.log_promote(id, kind, k, t_log);
        }
        true
    }

    /// Whether a block (`single`: a budget-tail one) dispatched now would run in the pinned tier
    /// once compiled there: the tier is on, no timing model, no debugger breakpoint or step
    /// armed (the dispatcher's test for entering it). Such a block is compiled into the tier at
    /// its `pin_after`th dispatch and not into Cranelift.
    fn pin_takes(&self, single: bool) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            !single
                && self.pin.is_some()
                && (self.interp.timing.is_none() || self.timed.is_some())
                && self.interp.slot_free(TrapSlot::Debug)
                && self.interp.slot_free(TrapSlot::Step)
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = single;
            false
        }
    }

    /// The pinned tier's entry for a dispatch of block `id` (`precise`: a budget tail), with its
    /// mode; the precise form is compiled at the first tail that needs it.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn pin_entry(&mut self, id: u32, precise: bool) -> Option<(u64, u64)> {
        let (Some(p), Some(b)) = (self.pin.as_mut(), self.blocks[id as usize].as_ref()) else {
            return None;
        };
        let tw = if precise {
            self.warm.as_ref().map(|_| std::time::Instant::now())
        } else {
            None
        };
        let before = p.stats.precise_compiled;
        let e = p.entry(id, precise, &b.insns)?;
        if p.stats.precise_compiled != before {
            if let (Some(w), Some(tw)) = (self.warm.as_mut(), tw) {
                w.add(self.interp.regs.cycles64(), warm::Kind::Pinned, tw);
            }
        }
        let mode = if precise {
            pin::MODE_PRECISE
        } else {
            pin::MODE_FAST
        };
        Some((e, mode))
    }

    /// The pinned tier's code buffer is (nearly) full: the dispatcher flushes.
    fn pin_full(&self) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.pin.as_ref().is_some_and(|p| p.full())
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            false
        }
    }

    /// Compile block `id` into the pinned tier alone: its plans stay with it, for
    /// Cranelift should it ever need the block (a decline, a breakpoint armed later). Whether
    /// the tier holds it now.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn promote_pin(&mut self, id: u32) -> bool {
        let Some((sup, single)) = self.blocks[id as usize].as_ref().map(|b| (b.sup, b.single))
        else {
            return false;
        };
        if single || (self.interp.timing.is_some() && self.timed.is_none()) {
            return false;
        }
        let precompile::Shape {
            chain,
            table,
            func_entry,
            ..
        } = self.shape(sup, false);
        let tw = self.warm_t0();
        let (Some(p), Some(b)) = (self.pin.as_mut(), self.blocks[id as usize].as_mut()) else {
            return false;
        };
        b.pin_tried = true;
        let rom = b
            .plans
            .last()
            .and_then(plan_static_target)
            .filter(|&t| self.interp.slot_traps(TrapSlot::Rom).contains(t));
        let bin = pin::BlockIn {
            id,
            start: b.start,
            insns: &b.insns,
            plans: &b.plans,
            bottom: b.bottom,
            chain,
            table,
            func_entry,
            flat: self.interp.flat,
            self_nest: self.interp.strict.self_nest,
            rom,
            pure: rom.and_then(|t| self.pure.get(&t).copied()),
            charge: b.charge.as_deref(),
            fetch: b.fetch.as_deref(),
        };
        let ok = p.compile(id, &bin);
        self.warm_note(warm::Kind::Pinned, tw);
        ok
    }

    /// `EMU_XY_CACHE_LOG`'s line for block `id` (diagnostics).
    fn log_promote(&mut self, id: u32, kind: &str, key: u128, since: Option<std::time::Instant>) {
        if self.cache_log.is_none() {
            return;
        }
        if let Some(b) = self.blocks[id as usize].take() {
            let flags = (b.sup, b.bottom);
            if b.single {
                self.log_block(&format!("s-{kind}"), &b.insns, flags, key, since);
            } else {
                self.log_block(kind, &b.insns, flags, key, since);
            }
            self.blocks[id as usize] = Some(b);
        }
    }

    /// One dispatch of block `id` in the interpreted tier: its instructions on the interpreter
    /// from the cached decode, leaving where its compiled code would (`emit`): after the last
    /// instruction, after a control transfer or exception, and after a natively compiled
    /// instruction that accessed MMR space or stored into translated code (the helpers'
    /// `ST_EXIT`). A slow-path instruction does neither in compiled code, so not here either.
    /// `Some` ends the run.
    fn run_tier0(&mut self, bus: &mut dyn Bus, id: u32, n: &mut u64) -> Option<(u64, Exit)> {
        self.stats.tier0_runs += 1;
        self.enter_block(id, n);
        self.run_insns(bus, id, 0, false, n)
    }

    /// The charges at block `id`'s entry, for the interpreter's run of it.
    fn enter_block(&mut self, id: u32, n: &mut u64) {
        // The timed translator's fetch price, as translated code's entry check charges it.
        if self.timed.is_some() {
            self.fetch_sync();
            self.interp.progress = *n;
            self.price_fetch(id);
            self.take_priced(n);
            let t = self.blocks[id as usize]
                .as_ref()
                .and_then(|b| b.charge.as_deref())
                .map_or(0, |t| t.entry_ticks);
            if t != 0 {
                self.charge_ticks(t, n, true);
            }
        }
    }

    /// Block `id` from instruction `from` on, one by one on the interpreter, at the block's price:
    /// tier 0's body, and with `compiled` what translated code does from there (`ahead.rs`): after
    /// an MMR access it goes on in the block where `mmr_status` lets it.
    fn run_insns(
        &mut self,
        bus: &mut dyn Bus,
        id: u32,
        from: usize,
        compiled: bool,
        n: &mut u64,
    ) -> Option<(u64, Exit)> {
        let len = self.blocks[id as usize]
            .as_ref()
            .map_or(0, |b| b.insns.len());
        for k in from..len {
            if self.ahead.on && self.insn_leaves(id, k) {
                self.ahead.rest = Some(ahead::Rest {
                    block: id,
                    at: k,
                    compiled,
                    priced: 0,
                });
                return Some((*n, Exit::Budget));
            }
            let b = self.blocks[id as usize].as_ref()?;
            // The timed translator's price of instruction `k` (`timed.rs`), before it runs, as
            // translated code counts CYCLES; its exit cost after.
            let bp = self.interp.regs.syscfg & 0x100 != 0;
            // A taken exit through a branch the BP table does not hold (the entry's lookup,
            // `timed::FetchCheck`) costs as with BPEN clear.
            let held = b.fetch.as_deref().is_none_or(|f| {
                timed::bp_miss_offset(&f.sets).is_none_or(|o| {
                    f.seen[o as usize / 8].load(std::sync::atomic::Ordering::Relaxed) == 0
                })
            });
            let (cost, exits) = match b.charge.as_deref() {
                Some(t) => (
                    t.upto(k + 1) - t.upto(k),
                    Some((t.exit(bp, false), t.exit(bp && held, true))),
                ),
                None => (0, None),
            };
            let d = &b.insns[k];
            let (pc, next, native, event) = (d.pc, d.next, !d.slow, d.event);
            let start = *n;
            if cost != 0 {
                charge_to(&mut self.interp, cost, n);
            }
            // The model prices the instruction's accesses at the end of its issue: `n` is
            // already past its cost.
            self.interp.timed_own = 0;
            self.interp.probe_mmr = false;
            self.interp.probe_store = None;
            self.interp.checked_stores = native;
            self.interp.progress = *n;
            let mark = self.mmr_mark();
            if compiled {
                // As the helpers see it: the time before the instruction, and its cost.
                self.interp.progress = start;
                self.interp.timed_own = cost;
            }
            self.interp.tick();
            let r =
                self.interp
                    .step_insn(bus, pc, &self.blocks[id as usize].as_ref()?.insns[k].insn);
            self.interp.timed_priced = 0;
            // Taken: the instruction's change of flow branched (a conditional branch not taken
            // at a loop bottom that loops back fell through).
            let taken = matches!(r, Ok(Ctl::Branch(_)));
            self.interp.checked_stores = false;
            self.take_priced(n);
            if compiled {
                self.as_compiled(
                    bus,
                    (pc, start, cost),
                    (mark, event && k + 1 == len),
                    r.is_err(),
                    n,
                );
            }
            if let Some(exit) = self.finish_step(r, n) {
                return Some(exit);
            }
            // The store barrier first: the instruction that ends the block (a loop bottom, say)
            // can store into code too.
            // An MMR access (`turn_end`, slow or native) is a stop point of the turn-end rule;
            // the dispatcher must see it right after the instruction, as translated code does.
            let mut leave = self.interp.regs.pc != next || self.interp.turn_end;
            if compiled {
                leave |= self.flags_split();
            }
            if native {
                leave |= self.interp.probe_mmr && !self.interp.flat && !compiled;
                if let Some((lo, hi)) = self.interp.probe_store.take() {
                    leave |= self.code_written(lo, hi.wrapping_sub(lo));
                }
            }
            if let Some((x_fall, x_taken)) = exits.filter(|_| k + 1 == len) {
                let x = if taken { x_taken } else { x_fall };
                if x != 0 {
                    self.charge_cycles(x, n);
                }
            }
            if leave {
                break;
            }
        }
        None
    }

    /// Enter compiled block `id` (at `pc`, entry `func`) in the dynamic-target table again if it
    /// belongs there (`promote`'s rule: a supervisor block, not a single, the `Step` slot not
    /// armed) and its slot holds another block. A cache of the blocks: not state.
    #[cold]
    #[inline(never)]
    fn table_restore(&mut self, id: u32, pc: u32, func: usize) {
        let Some(b) = self.blocks[id as usize].as_ref() else {
            return;
        };
        if func == 0 || !b.sup || b.single || !self.interp.slot_free(TrapSlot::Step) {
            return;
        }
        let slot = ((pc >> 1) & TABLE_MASK) as usize;
        if self.table[slot].pc.load(Ordering::Relaxed) != pc {
            self.table[slot].set(pc, func);
            self.table_ids[slot] = id;
        }
    }

    /// Whether the cell that missed belongs to a single-instruction block.
    fn cell_owner_single(&self, cell_addr: usize) -> bool {
        // SAFETY: as in `link_cell`.
        #[allow(unsafe_code)]
        let owner = unsafe { (*(cell_addr as *const Cell)).owner };
        self.blocks
            .get(owner as usize)
            .and_then(|b| b.as_ref())
            .is_some_and(|b| b.single)
    }

    /// Link the cell that missed to the block now at `regs.pc`.
    fn link_cell(&mut self, cell_addr: usize, target_id: u32) {
        // SAFETY: `cell_addr` was stored by translated code of a block that is still alive or in
        // the graveyard (drained only at the next dispatcher iteration), from the address of one
        // of its cells, which live in a `Box<[Cell]>` that does not move.
        #[allow(unsafe_code)]
        let (owner, index, target) = unsafe {
            let c = &*(cell_addr as *const Cell);
            (c.owner, c.index, c.target)
        };
        let Some(t) = self.blocks[target_id as usize].as_ref() else {
            return;
        };
        if t.start != target || !t.sup || t.func == 0 {
            return;
        }
        let func = t.func;
        let Some(o) = self.blocks[owner as usize].as_ref() else {
            return;
        };
        // Singles link to singles only, full blocks to full blocks only (`promote`).
        if o.single != t.single {
            return;
        }
        let Some(c) = o.cells.get(index as usize) else {
            return;
        };
        if c.target != target {
            return;
        }
        c.func.store(func, Ordering::Relaxed);
        if let Some(t) = self.blocks[target_id as usize].as_mut() {
            t.incoming.push((owner, index));
        }
    }

    // ---- the dispatcher ------------------------------------------------------------------

    /// The dispatcher's handling of an interpreted instruction's outcome; `Some` ends the run.
    fn finish_step(&mut self, r: Result<Ctl, Exception>, n: &mut u64) -> Option<(u64, Exit)> {
        let u = self.step_unit();
        match r {
            Ok(Ctl::Fall | Ctl::Branch(_)) => {
                *n += u;
                None
            }
            Ok(Ctl::Idle) => {
                self.interp.idle = true;
                self.interp.mmr_hook(MmrEvent::Line("idle"));
                Some((*n + u, Exit::Idle))
            }
            Ok(Ctl::Halt(r)) => {
                let e = Exit::Halt(r);
                self.interp.stopped = Some(e);
                Some((*n + u, e))
            }
            // A delivered exception counts its instruction (the interpreter's `n += 1` runs
            // after `raise_exception` returns `None`); one that ends the run does not.
            Err(exc) => {
                self.charge_exception(exc.pc, n);
                match self.fault(exc, *n) {
                    Some(exit) => Some(exit),
                    None => {
                        *n += u;
                        None
                    }
                }
            }
        }
    }

    /// Register an exception as the interpreter does; `Some` ends the run.
    fn fault(&mut self, exc: Exception, n: u64) -> Option<(u64, Exit)> {
        if self.interp.flat {
            self.interp.last_exc = Some(exc);
            let e = Exit::Fault(exc);
            self.interp.stopped = Some(e);
            return Some((n, e));
        }
        // A delivered exception is a stop point of the turn-end rule.
        self.interp.turn_end = true;
        if let Some(e) = self.interp.raise_exception(exc) {
            self.interp.stopped = Some(e);
            return Some((n, e));
        }
        None
    }

    /// The timed translator on while the interpreter holds a timing model, its block costs
    /// computed under the model's rules and the current SYSCFG.BPEN; a change flushes the
    /// cache (`timed.rs`).
    fn timed_sync(&mut self) {
        if self.timed.is_some() == self.interp.timing.is_some() {
            return;
        }
        self.flush();
        self.timed = self.interp.timing.as_deref().map(|m| {
            Box::new(timed::Timed {
                cfg: m.config().clone(),
            })
        });
        self.interp.static_timing = self.timed.is_some();
        self.map.detach_lines();
        self.ctx.est = self
            .timed
            .as_deref()
            .map_or([0; 2], |t| t.data_ticks().map(|k| timed::TICK * k as i64));
    }

    /// The timed translator's charge of `c` cycles outside translated code (an interpreted
    /// instruction, an event's entry): to the run's count `n` and to CYCLES.
    fn charge_cycles(&mut self, c: u64, n: &mut u64) {
        charge_to(&mut self.interp, c, n);
    }

    /// The timed translator's charge of `t` sixteenths of a cycle (estimates, `timed.rs`): whole
    /// cycles to the run's count `n` and, with `cycles`, to CYCLES; the rest carried. The
    /// cycles added.
    fn charge_ticks(&mut self, t: u64, n: &mut u64, cycles: bool) -> u64 {
        let all = self.tick_carry + t;
        self.tick_carry = all % 16;
        let c = all / 16;
        *n += c;
        if cycles && self.interp.regs.cycle_counter_enabled() && !self.interp.flat {
            let r = &mut self.interp.regs;
            r.set_cycles64(r.cycles64().wrapping_add(c));
        }
        c
    }

    /// The interpreter's priced costs since the last call (`Interp::timed_extra`, whole
    /// cycles, and `timed_ticks`), to the run's count and CYCLES.
    fn take_priced(&mut self, n: &mut u64) {
        let x = std::mem::take(&mut self.interp.timed_extra);
        if x != 0 {
            charge_to(&mut self.interp, x, n);
        }
        let t = std::mem::take(&mut self.interp.timed_ticks);
        if t != 0 {
            self.charge_ticks(t, n, true);
        }
    }

    /// What an instruction the dispatcher completes adds to the run's count: 1, or 0 with the
    /// timed translator (which charges its cycles itself).
    fn step_unit(&self) -> u64 {
        u64::from(self.timed.is_none())
    }

    /// An exception's entry with the timed translator (EVT-ENTRY, `TimingModel::exception`).
    fn charge_exception(&mut self, pc: u32, n: &mut u64) {
        if self.timed.is_some() {
            if let Some(c) = self.interp.timing.as_deref_mut().map(|t| t.exception(pc)) {
                self.charge_cycles(c, n);
            }
        }
    }

    fn run_translated(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.timed_sync();
        // The windows serve `h_load`/`h_store` and the interpreted tier (`interp/ram.rs`).
        self.interp.ram.fill(bus);
        if (self.interp.timing.is_some() && !self.interp.static_timing)
            || self.interp.hooks.mem.is_some()
        {
            self.map.flush();
        }
        // With the data cache modelled every access outside L1 takes the helper (`map_fill`).
        // Cache instructions run on the interpreter then (`block::discover`), so a change
        // drops the blocks.
        let dc = bus.dcache_on();
        if dc != self.interp.dc_on {
            self.interp.dc_on = dc;
            self.flush();
        }
        self.interp.begin_progress();
        self.interp.timed_base = self.cycles_total;
        let r = self.run_blocks(bus, budget);
        self.cycles_total += r.0;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            p.stats.total += r.0;
        }
        if self.wl.on {
            // The part after the last trap service; the parts before were added at the service.
            self.wl.ran += r.0 - self.seg0;
            if self.wl.active() {
                self.wl_end_run(bus, &r);
            }
        }
        self.interp.end_progress(bus, r.0);
        self.interp.ram.clear();
        self.stats.map_flushes = [self.map.flushes_mmu, self.map.flushes_ram];
        r
    }

    // The dispatcher's rare paths, out of line so that the loop of `run_blocks` stays short
    // (the per-turn path is instruction-fetch bound).

    /// A budget tail at `pc` (block `b` is longer than the budget left): a cached
    /// single-instruction block, else the interpreter until the pc has been a tail
    /// `SINGLE_AFTER` times (a compile costs as much as a few hundred interpreted instructions,
    /// and most tail pcs recur rarely). The interpreter runs the cached block's decode of the
    /// instruction, not the RAM: the translation cache stays the one source of code, as for the
    /// slow path (`translate_smc`'s negative control). The block to run, and the block whose
    /// first decode the interpreter runs when there is none.
    #[cold]
    #[inline(never)]
    fn budget_tail(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        sup: bool,
        b: u32,
    ) -> (Option<u32>, Option<u32>) {
        let mut id = self.lookup(pc, sup, true);
        let mut tail_of = None;
        if id.is_none() {
            tail_of = Some(b);
            let k = self.tails.entry((pc, sup)).or_insert(0);
            *k += 1;
            if *k >= self.single_after {
                id = self.get_block(bus, pc, sup, true);
                tail_of = None;
            }
        }
        (id, tail_of)
    }

    /// One instruction on the interpreter (one that does not translate: it does not fetch or
    /// decode, and the interpreter raises the exception; or a budget tail), as `Interp::run`'s
    /// body: the cached decode of `tail_of` when there is one, borrowed in place, not copied (an
    /// `Insn` is 1 KiB, and the copy was most of a tail step's host cost; `blocks` and `interp`
    /// are disjoint fields), else fetched. `Some` ends the run.
    #[cold]
    #[inline(never)]
    fn step_one(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        tail_of: Option<u32>,
        n: &mut u64,
    ) -> Option<(u64, Exit)> {
        self.stats.interp_steps += 1;
        self.interp.tick();
        self.interp.progress = *n;
        let cached = tail_of
            .and_then(|b| self.blocks[b as usize].as_ref())
            .map(|b| &b.insns[0]);
        // The timed translator prices a step as a one-instruction block (`timed.rs`); an
        // instruction that does not fetch or decode as one cycle.
        // A loop of this one instruction as its block (`Timed::charge`).
        let wrap =
            timed::EXACT_DATA && cached.is_some_and(|d| self.loop_tops.get(&d.pc) == Some(&d.pc));
        let price = match (self.timed.as_deref(), cached) {
            (Some(t), Some(d)) => {
                let tl = t.charge(std::slice::from_ref(d), wrap, false);
                let bp = self.interp.regs.syscfg & 0x100 != 0;
                // The BP table's lookup of the branch (BR-BP-TABLE), as a block's entry makes.
                #[cfg(feature = "timing-fetch")]
                let held = !bp
                    || !crate::timing::block::bp_form(&d.insn)
                    || self
                        .interp
                        .timing
                        .as_deref_mut()
                        .is_none_or(|m| m.bp_lookup(d.pc).0);
                #[cfg(not(feature = "timing-fetch"))]
                let held = true;
                Some((
                    tl.upto(1),
                    tl.exit(bp, false),
                    tl.exit(bp && held, true),
                    d.next,
                ))
            }
            (Some(_), None) => Some((1, 0, 0, pc)),
            _ => None,
        };
        if let Some((c, ..)) = price {
            charge_to(&mut self.interp, c, n);
            // `progress` is before the step: the model's access time adds its cost.
            self.interp.timed_own = c;
        }
        let r = match cached {
            Some(d) => self.interp.step_insn(bus, pc, &d.insn),
            None => self.interp.step(bus, pc),
        };
        if let Some((_, fall, taken, _)) = price {
            let x = match r {
                Ok(Ctl::Branch(_)) => taken,
                Ok(_) => fall,
                Err(_) => 0,
            };
            if x != 0 {
                self.charge_cycles(x, n);
            }
            self.take_priced(n);
        }
        self.finish_step(r, n)
    }

    /// An exit through a chain cell with no target (`ctx.miss_cell`): link the cell to the
    /// block at the pc now, unless the pc is trapped. A single's cell links to the target's
    /// single once it is compiled (`SINGLE_AFTER`); until then the dispatcher runs the tail.
    #[cold]
    #[inline(never)]
    fn link_miss(&mut self, bus: &mut dyn Bus, sup: bool) {
        let cell = self.ctx.miss_cell;
        let target = self.interp.regs.pc;
        if self.interp.trapped(target) {
            return;
        }
        let tid = if self.cell_owner_single(cell) {
            self.lookup(target, sup, true)
        } else {
            self.get_block(bus, target, sup, false)
        };
        if let Some(tid) = tid {
            self.link_cell(cell, tid);
        }
    }

    /// The `Rom` slot's service at the breakpoint `pc` after `n` instructions of the run, where the
    /// slot's owner (`rom::RomCore`) would have served it and started a new run with the rest of
    /// the budget (`docs/rom.md`, "Services without an exit"). `On` when the run goes on here,
    /// `End` when it ends at the budget, `No` when it ends with `Exit::Breakpoint` at the pc now,
    /// as before (the service may have run and stopped, `ServiceOutcome::Stopped`, which the owner
    /// knows; or have left the pc in a trap again). Only where nothing of a fresh run's start would
    /// differ: only the `Rom` slot holds `pc` (a debugger's or a step's trap goes to its owner), some
    /// of the soft budget is left (the owner ends a used-up turn first; not where turns go on from
    /// the stop, `Turns::from_stop`), no wait-loop witness or resync is in progress (its end-of-run
    /// step), and by [`Translator::serves`], which the caller
    /// has checked, the instruction budget is unlimited (the owner's own instruction count), there is
    /// no `mem` hook (its per-run map flush), and the run is not one ahead (a service may reach
    /// anything).
    ///
    /// The timed translator's estimates keep nothing a run's start or end changes: the clock is the
    /// sum `timed_base + progress`, the tick carry goes from run to run, and a service costs
    /// nothing. The exact rules price the service (`Interp::service_cycles`), so there `serves` is
    /// false.
    ///
    /// The progress of the run so far is reported first (the owner's service runs after the run's
    /// `end_progress`). After the service, as the owner's loop: a requested yield ends the run, and
    /// a pc in the `Rom` slot again goes back to the owner, which serves it before any event. A service
    /// that took cycles (`ServiceOutcome::Took`) has them charged here, and nothing of that after
    /// it: the run goes on as the owner's new run does, with `n >= soft` perhaps, where the turn
    /// ends.
    #[cold]
    #[inline(never)]
    fn serve_trap(&mut self, bus: &mut dyn Bus, pc: u32, n: &mut u64, soft: u64) -> Served {
        if (*n >= soft && !self.turns.from_stop)
            || (self.wl.on && self.wl.active())
            || !self.interp.slot_traps(TrapSlot::Rom).contains(pc)
            || self.interp.slot_traps(TrapSlot::Debug).contains(pc)
            || self.interp.slot_traps(TrapSlot::Step).contains(pc)
        {
            return Served::No;
        }
        self.interp.progress = *n;
        self.interp.report_progress(bus);
        if self.wl.on {
            self.wl.ran += *n - self.seg0;
        }
        self.seg0 = *n;
        let Some(svc) = self.trap_service.as_mut() else {
            return Served::No;
        };
        // with the data cache modelled, the routine's accesses are the core's
        let modes = if self.interp.dc_on {
            cpu_api::Cpu::dcache_modes(&self.interp)
        } else {
            None
        };
        let outcome = match &modes {
            Some(m) => svc(
                &mut self.interp.regs,
                &mut cpu_api::CachedBus {
                    bus: &mut *bus,
                    modes: &**m,
                    pc,
                },
            ),
            None => svc(&mut self.interp.regs, bus),
        };
        match outcome {
            cpu_api::ServiceOutcome::Continue => {}
            cpu_api::ServiceOutcome::Took(c) => {
                self.stats.rom_inline += 1;
                self.charge_cycles(c, n);
                self.seg0 = *n;
                self.wl.retried = false;
                return Served::On;
            }
            cpu_api::ServiceOutcome::NotServed | cpu_api::ServiceOutcome::Stopped => {
                return Served::No
            }
        }
        self.stats.rom_inline += 1;
        // The owner's loop: a yield or the soft budget used up ends its run at the budget.
        if bus.yield_requested() || *n >= soft {
            return Served::End;
        }
        // A pc in the ROM again: the owner serves it at once, before any event (its loop runs
        // no core in between). Any other trap is met at the loop's top, after the events, as
        // a fresh run meets it.
        if self
            .interp
            .slot_traps(TrapSlot::Rom)
            .contains(self.interp.regs.pc)
        {
            Served::No
        } else {
            self.wl.retried = false;
            Served::On
        }
    }

    /// An exception exit of translated code (`EXIT_EXC`): its instruction is counted, and the
    /// exception registered as the interpreter does. `Some` ends the run.
    #[cold]
    #[inline(never)]
    fn exc_exit(&mut self, n: &mut u64) -> Option<(u64, Exit)> {
        self.interp.insns += 1;
        let exc = match self.exc.take() {
            Some(e) => e,
            None => Exception {
                cause: ExcCause::from_code(self.ctx.exc_code as u8),
                pc: self.ctx.exc_pc,
                addr: Some(self.ctx.exc_pc),
            },
        };
        self.charge_exception(exc.pc, n);
        match self.fault(exc, *n) {
            Some(exit) => Some(exit),
            None => {
                *n += self.step_unit();
                None
            }
        }
    }

    /// The running turn ended `n` cycles into the run: begin the next one (`Cpu::run_turns`),
    /// unless there is none or the bus wants the run to end here.
    fn next_turn(&mut self, bus: &mut dyn Bus, n: u64, stop: bool) -> bool {
        if self.ahead.on {
            return self.next_stop(n, stop);
        }
        if self.turns.left == 0 || bus.turns_over() || !self.turns.next(n) {
            return self.next_run(bus, n);
        }
        self.interp.note_ddr_dma(0, self.turns.start_ns);
        true
    }

    /// The turns are used up, or ended, `n` cycles into the run: the next run from the machine, if
    /// it has it at hand (`Bus::next_run`).
    fn next_run(&mut self, bus: &mut dyn Bus, n: u64) -> bool {
        if !self.turns.from_stop || self.ahead.on {
            return false;
        }
        self.interp.progress = n;
        self.interp.report_progress(bus);
        if !bus.next_run(self.interp.regs.pc, n, &mut self.turns) {
            return false;
        }
        debug_assert!(self.turns.end > n);
        self.interp.note_ddr_dma(0, self.turns.start_ns);
        true
    }

    /// Let the pinned code about to be entered with `remaining` cycles begin turns itself: as many
    /// as [`timed::CAP`] has cycles for, and none while the timing model has DMA traffic to decay
    /// at each turn's start (`TimingModel::note_ddr_dma`), or once an access before this entry has
    /// ended the run of turns (`Bus::turns_over`).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn lend_turns(&mut self, bus: &mut dyn Bus, remaining: u64) {
        let quiet = self
            .interp
            .timing
            .as_deref()
            .is_some_and(|t| t.ddr_dma_quiet());
        if self.ahead.on || (quiet && !bus.turns_over()) {
            let unit = if self.turns.from_stop {
                1
            } else {
                self.turns.step.max(1)
            };
            let room = timed::CAP.saturating_sub(remaining) / unit;
            self.ctx.turns = self.turns.left.min(room);
            self.ctx.turn_step = self.turns.step;
        }
    }

    /// Account the turns pinned code began itself.
    fn take_turns(&mut self) {
        let c = &mut *self.ctx;
        self.turns.advance(c.turns_used, c.turns_begun);
        self.turns.overran(c.late[0], c.late[1], c.late[2]);
        (c.turns_used, c.turns_begun, c.late) = (0, 0, [0; 3]);
        if !self.ahead.on {
            self.interp.note_ddr_dma(0, self.turns.start_ns);
        }
    }

    fn run_blocks(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        if self.walk_due {
            self.walk_if_due(bus);
        }
        self.interp.poll(bus);
        self.interp.mmr_seen = false;
        self.seg0 = 0;
        // The turn-end rule (`Budget::overrun`): past `soft`, run on to the first stop
        // point, never past `hard`. Every path below decides it from the executed instructions
        // only: translated code checks it at a block's end when the last instruction is a stop
        // point (`EXIT_STOP`), and `stop` says whether the last instruction run was one.
        // With the timed translator `n` counts cycles, and the turn-end rule's overrun is in
        // cycles too (`timed.rs`).
        let timed = self.timed.is_some();
        let over = if (self.interp.timing.is_some() && !timed) || budget.cycles == 0 {
            0
        } else {
            budget.overrun
        };
        let mut soft = budget.cycles.min(budget.instructions);
        let mut hard = budget.cycles.saturating_add(over).min(budget.instructions);
        // The context fields that hold for the whole run (the windows are the run's: `fill`).
        // `budget <= over` at a block's end: the soft budget is used up.
        self.ctx.over = if timed {
            timed::UNIT * (hard - soft).min(timed::CAP) as i64 + (timed::UNIT - 1)
        } else {
            (hard - soft).min(i64::MAX as u64 / 2) as i64
        };
        self.ctx.unit = if timed { timed::UNIT } else { 1 };
        self.ctx.soft = soft;
        self.ctx.arena = self.interp.ram.arena().unwrap_or(0);
        self.serves = self.trap_service.is_some()
            && budget.instructions == u64::MAX
            && !self.ahead.on
            && self.interp.hooks.mem.is_none()
            && !(timed && (timed::EXACT_DATA || timed::EXACT_FETCH));
        let mut stop = false;
        let mut n = 0u64;
        let mut prev = 0usize;
        // The wait-loop fast-forward (`wait.rs`): looked at on a run's first dispatch, at
        // a block holding a proof, and on every dispatch while a witness runs.
        self.wl.on = self.wl_enabled() && !self.ahead.on;
        self.wl.retried = false;
        if let Some(rest) = self.take_rest() {
            if let Some(exit) = self.run_rest(bus, rest, &mut n) {
                return exit;
            }
            stop = self.interp.turn_end;
            prev = 2;
        }
        loop {
            self.graveyard.clear();
            if self.jit.bytes > CODE_LIMIT || self.pin_full() {
                self.flush();
            }
            if n >= hard || (n >= soft && stop) {
                if !stop && self.slow_ops.is_some() {
                    self.stats.hard_ends += 1;
                }
                if !self.next_turn(bus, n, stop) {
                    return (n, Exit::Budget);
                }
                // The next turn, as a fresh run starts it.
                (soft, hard) = (self.turns.end, self.turns.end + over);
                self.ctx.soft = soft;
                self.interp.poll(bus);
                self.interp.mmr_seen = false;
                stop = false;
                prev = 0;
                self.wl.retried = false;
            }
            // An MMR access ends a translated block (`ST_EXIT`), so this follows the instruction
            // that made it: the machine wants the quantum to end here (`Bus::yield_requested`).
            if n > 0 && std::mem::take(&mut self.interp.mmr_seen) && bus.yield_requested() {
                if !self.next_run(bus, n) {
                    return (n, Exit::Budget);
                }
                (soft, hard) = (self.turns.end, self.turns.end + over);
                self.ctx.soft = soft;
                self.interp.poll(bus);
                stop = false;
                prev = 0;
                self.wl.retried = false;
            }
            self.interp.sync_mode();
            let pending = if self.interp.flat {
                None
            } else {
                self.interp.pending_event()
            };
            if self.interp.idle {
                if pending.is_none() {
                    return (n, Exit::Idle);
                }
                self.interp.idle = false;
            }
            if let Some(level) = pending {
                self.interp.take_event(level);
                self.interp.sync_mode();
                // EVT-IRQ-ENTRY; an exception's entry is charged with its instruction.
                if timed && level >= crate::interp::cec::LEVEL_IVHW {
                    if let Some(c) = self
                        .interp
                        .timing
                        .as_deref_mut()
                        .map(|t| t.interrupt_entry())
                    {
                        self.charge_cycles(c, &mut n);
                    }
                    // An entry that reaches the hard budget ends the run here, at the
                    // handler's first instruction: the entry is indivisible, so its cycles past
                    // the end are charged (as a block's past its last cycle are) and nothing
                    // more runs. The entry costs at least the cycle `n < hard` left, so the run
                    // made progress; the next one starts at the handler with the event taken.
                    if n >= hard {
                        if self.slow_ops.is_some() {
                            self.stats.hard_ends += 1;
                        }
                        if self.next_turn(bus, n, false) {
                            (soft, hard) = (self.turns.end, self.turns.end + over);
                            self.ctx.soft = soft;
                            self.interp.poll(bus);
                            self.interp.mmr_seen = false;
                            stop = false;
                            prev = 0;
                            self.wl.retried = false;
                            continue;
                        }
                        return (n, Exit::Budget);
                    }
                }
            }
            let pc = self.interp.regs.pc;
            if self.interp.trapped(pc) {
                if self.serves {
                    match self.serve_trap(bus, pc, &mut n, soft) {
                        Served::On => {
                            // The run goes on as a fresh run would start: its poll, no MMR
                            // access seen, the last instruction no stop point (the turn-end
                            // rule looks only past `soft`). Past `soft`, by the cycles that the
                            // service took, the turn ends here.
                            stop = n >= soft;
                            if !stop {
                                self.interp.poll(bus);
                            }
                            self.interp.mmr_seen = false;
                            prev = 0;
                            continue;
                        }
                        Served::End => return (n, Exit::Budget),
                        Served::No => {}
                    }
                }
                return (n, Exit::Breakpoint(self.interp.regs.pc));
            }
            if self.wl.on && self.wl.active() {
                match self.wl_probe_go(bus, pc, pending.is_some(), &mut n, soft) {
                    wait::Go::On => {}
                    wait::Go::Again { stepped } => {
                        if stepped {
                            stop = self.interp.turn_end;
                            prev = 1;
                        }
                        continue;
                    }
                    wait::Go::Return(exit) => return exit,
                }
            }
            // The loop bottoms as the registers say (set by the firmware's moves, the ROM
            // model or a restore): block boundaries.
            // Only a changed register is registered: an unchanged one is in the set already.
            let lb = self.interp.regs.lb;
            for (k, &bottom) in lb.iter().enumerate() {
                if u64::from(bottom) != self.last_lb[k] {
                    self.last_lb[k] = u64::from(bottom);
                    self.register_bottom(bottom);
                }
            }

            // `n < hard`: checked at the loop's top, and after an event's entry.
            debug_assert!(n < hard);
            let remaining = hard - n;
            let sup = self.interp.supervisor();
            let mut id = self.get_block(bus, pc, sup, false);
            // A witness starts only on a run's first dispatch, a proof is checked at every
            // dispatch of its block, both with room for a few trips (`wl_dispatch`).
            if self.wl.on
                && (n == self.seg0 || self.wl.proofs > 0)
                && soft.saturating_sub(n) >= wait::MIN_ROOM
            {
                if let Some(b) = id {
                    match self.wl_dispatch(bus, b, pc, sup, &mut n, soft) {
                        wait::Go::On => {}
                        wait::Go::Again { stepped } => {
                            if stepped {
                                stop = self.interp.turn_end;
                                prev = 1;
                            }
                            continue;
                        }
                        wait::Go::Return(exit) => return exit,
                    }
                }
            }
            let mut tail_of = None;
            // The pinned tier's entry for this dispatch: the fast form when the block fits the
            // budget, the precise form for a budget tail.
            #[allow(unused_mut)]
            let mut pin_entry: Option<(u64, u64)> = None;
            if let Some(b) = id {
                // What the block needs of the budget: its instructions, or with the timed
                // translator a cycle (`timed.rs`: a block runs whole on any cycle left).
                let len = self.blocks[b as usize]
                    .as_ref()
                    .map_or(0, |b| match &b.charge {
                        Some(_) => 1,
                        None => b.insns.len(),
                    });
                if len as u64 > remaining && self.turn_blocks && n > 0 {
                    return (n, Exit::Budget);
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                // Pinned code links its blocks to each other directly, past the dispatcher's
                // trap check, so it runs only while no debugger breakpoint and no step is armed
                // (the Rom slot's addresses are never translated); otherwise the Cranelift tier
                // runs, whose every entry and link goes through that check.
                if self.pin.is_some()
                    && self.interp.slot_free(TrapSlot::Debug)
                    && self.interp.slot_free(TrapSlot::Step)
                    && self.pin_skip.take() != Some(pc)
                {
                    let precise = len as u64 > remaining;
                    pin_entry = self.pin_entry(b, precise);
                }
                if len as u64 > remaining && pin_entry.is_none() {
                    (id, tail_of) = self.budget_tail(bus, pc, sup, b);
                }
            }
            let Some(id) = id else {
                if self.ahead.on && self.step_leaves(tail_of) {
                    return (n, Exit::Budget);
                }
                if let Some(exit) = self.step_one(bus, pc, tail_of, &mut n) {
                    return exit;
                }
                stop = self.interp.turn_end;
                prev = 1;
                continue;
            };
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if pin_entry.is_none() && self.pin_takes(false) {
                // A block the pinned tier has not been offered is compiled there at
                // its `pin_after`th dispatch (when it fits the budget: a tail before then runs as
                // the tier-0 block's tail does), without Cranelift.
                let ready = self.blocks[id as usize].as_ref().is_some_and(|b| {
                    !b.single && !b.pin_tried && b.func == 0 && b.runs + 1 >= self.pin_after
                });
                if ready && self.promote_pin(id) {
                    pin_entry = self.pin_entry(id, false);
                }
            }
            let pin_on = pin_entry.is_none() && self.pin_takes(false);
            if let Some(b) = self.blocks[id as usize]
                .as_mut()
                .filter(|_| pin_entry.is_none())
            {
                if b.func == 0 {
                    b.runs += 1;
                    // Not compiled into the pinned tier yet (below its `pin_after`): interpreted.
                    let pin_wait = pin_on && !b.pin_tried && !b.single;
                    if b.runs < self.tier_after || pin_wait {
                        let tw = self.warm_t0();
                        let r = self.run_tier0(bus, id, &mut n);
                        self.warm_note(warm::Kind::Tier0, tw);
                        if let Some(exit) = r {
                            return exit;
                        }
                        stop = self.interp.turn_end;
                        prev = 2;
                        continue;
                    }
                    self.promote(id, false);
                }
            }
            if self.ahead.on && pin_entry.is_none() {
                // Compiled, but not in the pinned tier: its code cannot stop before an access.
                if let Some(exit) = self.run_block_ahead(bus, id, &mut n) {
                    return exit;
                }
                stop = self.interp.turn_end;
                prev = 2;
                continue;
            }
            let func = self.blocks[id as usize].as_ref().map_or(0, |b| b.func);
            // Translated code left on a dynamic target its table did not hold: put this block
            // back in its slot (another block may have taken it since it was compiled), so the
            // next transfer here stays in translated code.
            if prev == 4 && self.table_restore {
                self.table_restore(id, pc, func);
            }
            self.stats.dispatches += 1;
            if self.slow_ops.is_some() {
                self.stats.after[prev] += 1;
            }
            self.ctx.budget = if timed {
                timed::encode(remaining, self.tick_carry)
            } else {
                remaining.min(i64::MAX as u64 / 2) as i64
            };
            self.ctx.run_budget = self.ctx.budget;
            self.ctx.turns = 0;
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if self.turns.left > 0 && timed && pin_entry.is_some() {
                self.lend_turns(bus, remaining);
            }
            self.ctx.stop = 0;
            // What `serve_trap` asks, as far as it can be so here.
            self.ctx.pure = u64::from(self.serves && !self.wl.active());
            self.interp.turn_end = false;
            self.ctx.miss_cell = 0;
            self.ctx.exc_code = 0;
            self.ctx.tr = self as *mut Translator;
            self.ctx.run_n = n;
            self.ctx.ccen = i64::from((self.interp.regs.syscfg >> 1) & 1);
            self.ctx.bp = i64::from((self.interp.regs.syscfg >> 8) & 1);
            self.ctx.cyc_live = 1;
            if timed {
                self.fetch_sync();
                self.lines_sync();
            }
            self.map_sync();
            self.map.select(&mut self.ctx, sup);
            // SAFETY: only the lifetime is erased. The pointer is dereferenced by the helpers
            // during the `jit.run` call below, while `bus` is still borrowed by this function,
            // and is never read after the call returns (the next entry overwrites it).
            #[allow(unsafe_code)]
            let bus_ptr: *mut (dyn Bus + 'static) = unsafe {
                std::mem::transmute::<*mut (dyn Bus + '_), *mut (dyn Bus + 'static)>(
                    bus as *mut dyn Bus,
                )
            };
            self.ctx.bus = bus_ptr;
            if let Some(p) = self.runprof.as_deref_mut() {
                if p.first.is_none() {
                    p.first = Some(std::time::Instant::now());
                }
            }
            let ctx_ptr: *mut Ctx = &mut *self.ctx;
            #[allow(unused_mut)]
            let mut pinned_cycles = false;
            // Derived from the raw translator pointer, not a fresh `&mut` reborrow, so it is a
            // child of the same tag the helpers re-derive from `ctx.tr` (under
            // Stacked Borrows a separate reborrow and the helpers' `&mut Translator` would
            // invalidate each other).
            #[allow(unsafe_code)]
            let regs_ptr: *mut Regs = unsafe { &raw mut (*self.ctx.tr).interp.regs };
            self.ctx.regs = regs_ptr;
            // SAFETY: `ctx_ptr`, `regs_ptr`, `self.ctx.tr` and `self.ctx.bus` point into live
            // objects borrowed mutably by this function, which uses none of them until the call
            // returns; `func` is the entry of a live block of `self.jit` (blocks are only
            // removed by the dispatcher, never during a call). The helpers re-derive `&mut`
            // references from `ctx` one at a time.
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let door = match (pin_entry, self.pin.as_mut()) {
                (Some((entry, mode)), Some(p)) => {
                    if mode == pin::MODE_FAST {
                        p.stats.entries_fast += 1;
                    } else {
                        p.stats.entries_precise += 1;
                    }
                    Some((p.door(), entry, mode))
                }
                _ => None,
            };
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let status = match door {
                Some((door, entry, mode)) => {
                    // SAFETY: as for `jit.run` below; `entry` is a live block of the tier and
                    // no reference into it is held across the call (`pin::enter`).
                    self.ctx.cyc_live = 0;
                    self.lines_used = true;
                    #[allow(unsafe_code)]
                    let s = unsafe { pin::enter(door, ctx_ptr, regs_ptr, entry, mode) };
                    self.ctx.cyc_live = 1;
                    // CYCLES as translated code leaves it: the executed count (with the timed
                    // translator, the cycles) at CCEN.
                    let done = timed::cycles_done(&self.ctx);
                    if let Some(p) = self.pin.as_mut() {
                        p.stats.executed += done;
                        p.stats.declines += u64::from(s == pin::EXIT_DECLINE);
                        p.note_exit(s, self.interp.regs.pc);
                    }
                    // The timed translator adds CYCLES below, with the ticks' carry.
                    if timed && s != pin::EXIT_DECLINE {
                        pinned_cycles = true;
                    } else if !self.interp.flat && self.ctx.ccen != 0 {
                        let r = &mut self.interp.regs;
                        r.set_cycles64(r.cycles64().wrapping_add(done));
                    }
                    if s == pin::EXIT_DECLINE {
                        // A block in the pinned tier alone has no Cranelift function:
                        // the next dispatch runs it in tier 0 (and promotes it there in time).
                        if self.interp.regs.pc == pc
                            && mode == pin::MODE_FAST
                            && func != 0
                            && !self.ahead.on
                        {
                            // Run the block's Cranelift function from here, as if dispatched;
                            // the budget continues from the pinned code's.
                            self.lines_forget();
                            #[allow(unsafe_code)]
                            let s2 = unsafe { self.jit.run(ctx_ptr, regs_ptr, func) };
                            s2
                        } else {
                            self.pin_skip = Some(self.interp.regs.pc);
                            EXIT_OK
                        }
                    } else {
                        s
                    }
                }
                None => {
                    self.lines_forget();
                    #[allow(unsafe_code)]
                    unsafe {
                        self.jit.run(ctx_ptr, regs_ptr, func)
                    }
                }
            };
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            #[allow(unsafe_code)]
            let status = unsafe { self.jit.run(ctx_ptr, regs_ptr, func) };
            if let Some(p) = self.runprof.as_deref_mut() {
                p.last = Some(std::time::Instant::now());
            }
            self.pure_calls += self.ctx.pure.saturating_sub(1);
            self.stats.rom_inline += self.ctx.pure.saturating_sub(1);
            self.stats.rom_pure += self.ctx.pure.saturating_sub(1);
            // The turns pinned code began itself (`pin::PinTier::turn_stub`).
            if self.ctx.turns_used != 0 {
                self.take_turns();
                (soft, hard) = (self.turns.end, self.turns.end + over);
                debug_assert_eq!(self.ctx.soft, soft);
            }
            if timed {
                let t = timed::ticks_run(self.ctx.run_budget, self.ctx.budget);
                let ccen = self.ctx.ccen != 0;
                self.charge_ticks(t, &mut n, pinned_cycles && ccen);
                self.interp.insns += timed::instructions_run(self.ctx.budget);
            } else {
                let executed = (self.ctx.run_budget - self.ctx.budget).max(0) as u64;
                n += executed;
                self.interp.insns += executed;
            }
            // An exit after an access `mmr_status` let continue: the flags as an exit straight
            // after it leaves them, for the checks at the loop's top.
            if self.ctx.stop & STOP_MMR != 0 {
                self.interp.turn_end = true;
                self.interp.mmr_seen = true;
            }
            // An MMR access (the helpers' `turn_end`) ends a block, so it was the last
            // instruction; a store into translated code (also `ST_EXIT`) is not a stop point.
            stop = matches!(status, EXIT_STOP | EXIT_EXC)
                || self.ctx.stop != 0
                || self.interp.turn_end;
            prev = match status {
                EXIT_OK if self.ctx.miss_cell != 0 => 3,
                EXIT_OK => 4,
                EXIT_BUDGET => 5,
                EXIT_EVENT => 6,
                EXIT_STOP => 7,
                _ => 8,
            };
            match status {
                EXIT_OK => {
                    if self.ctx.miss_cell != 0 {
                        self.link_miss(bus, sup);
                    }
                }
                EXIT_BUDGET | EXIT_EVENT | EXIT_STOP => {}
                EXIT_EXC if self.ahead.rest.is_some() => return (n, Exit::Budget),
                EXIT_EXC => {
                    if let Some(exit) = self.exc_exit(&mut n) {
                        return exit;
                    }
                }
                EXIT_IDLE => {
                    self.interp.idle = true;
                    self.interp.mmr_hook(MmrEvent::Line("idle"));
                    return (n, Exit::Idle);
                }
                EXIT_HALT => {
                    let e = Exit::Halt(self.halt.take().unwrap_or(HaltReason::Emulation));
                    self.interp.stopped = Some(e);
                    return (n, e);
                }
                // A ROM service the pinned tier ran in the run (`pin::p_rom`), and the outcome
                // `serve_trap` gave the dispatcher's loop: the run ends.
                EXIT_ROM_END => return (n, Exit::Budget),
                EXIT_ROM_BKPT => return (n, Exit::Breakpoint(self.interp.regs.pc)),
                other => panic!("translator: unknown exit code {other}"),
            }
        }
    }
}

/// [`Translator::charge_cycles`] on the interpreter alone (for callers holding a block).
fn charge_to(interp: &mut Interp, c: u64, n: &mut u64) {
    *n += c;
    if interp.regs.cycle_counter_enabled() && !interp.flat {
        let r = &mut interp.regs;
        r.set_cycles64(r.cycles64().wrapping_add(c));
    }
}

/// What [`Translator::serve_trap`] decided.
enum Served {
    /// Not served, or served with the pc in a trap again: the run ends at the breakpoint.
    No,
    /// Served: the run goes on.
    On,
    /// Served, and the run ends at the budget.
    End,
}

/// The state [`Translator::mmr_status`] compares across an MMR access.
#[derive(Clone, Copy)]
pub(crate) struct MmrMark {
    epoch: u64,
    gen: u64,
    turn_end: bool,
}

/// The bus the context points at before the first `run` (never dereferenced: the dispatcher
/// sets the real one before entering translated code).
struct NoBus;

impl Bus for NoBus {
    fn read(&mut self, addr: u32, _: cpu_api::Width) -> Result<u64, cpu_api::BusFault> {
        Err(cpu_api::BusFault::Unmapped { addr })
    }
    fn write(&mut self, addr: u32, _: cpu_api::Width, _: u64) -> Result<(), cpu_api::BusFault> {
        Err(cpu_api::BusFault::Unmapped { addr })
    }
    fn fetch(&mut self, addr: u32, _: cpu_api::Width) -> Result<u64, cpu_api::BusFault> {
        Err(cpu_api::BusFault::Unmapped { addr })
    }
    fn poll_irq(&mut self) -> Option<cpu_api::IrqLines> {
        None
    }
}

/// The static branch target of the last plan of a block, if it has one besides fall-through.
fn plan_static_target(p: &plan::Plan) -> Option<u32> {
    match p {
        plan::Plan::BrCc { target, .. } => Some(*target),
        plan::Plan::Lsetup { skip: Some(k), .. } => Some(k.to),
        plan::Plan::Jump {
            target: plan::Tgt::Static(t),
        }
        | plan::Plan::Call {
            target: plan::Tgt::Static(t),
        } => Some(*t),
        _ => None,
    }
}

impl Cpu for Translator {
    fn dcache_modes(&self) -> Option<cpu_api::DcacheModes> {
        self.interp.dcache_modes()
    }

    /// Compiled code is dropped when what it was compiled under changes.
    fn set_strict(&mut self, strict: crate::interp::Strict) -> bool {
        if self.interp.strict != strict {
            self.interp.set_strict(strict);
            self.jit.self_nest = strict.self_nest;
            self.flush();
        }
        true
    }

    fn reset(&mut self, entry: u32) {
        self.interp.reset(entry);
        self.ahead = ahead::State::default();
        self.exc = None;
        self.halt = None;
        self.flush();
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        if let Some(e) = self.interp.stopped {
            return (0, e);
        }
        self.stats.runs += 1;
        // Per-instruction and per-block observation, a step controller (which acts before every
        // instruction) and data watchpoints (which stop after the instruction that touched one)
        // need the interpreter's step loop.
        if self.steps_only() || (self.interp.timing.is_some() && budget.instructions != u64::MAX) {
            self.stats.runs_interp += 1;
            // The interpreter's own pricing (the timed translator's static costs are its
            // dispatcher's).
            let st = std::mem::take(&mut self.interp.static_timing);
            let r = self.interp.run(bus, budget);
            self.interp.static_timing = st;
            return r;
        }
        if self.runprof.is_none() {
            return self.run_translated(bus, budget);
        }
        let t0 = std::time::Instant::now();
        if let Some(p) = self.runprof.as_deref_mut() {
            (p.first, p.last) = (None, None);
        }
        let r = self.run_translated(bus, budget);
        let t1 = std::time::Instant::now();
        if let Some(p) = self.runprof.as_deref_mut() {
            p.note(&r.1, t0, t1);
        }
        r
    }

    /// The turns run in `run_blocks`, and in the pinned code where a turn ends in it. Only with
    /// the timed translator's estimates: the exact rules price an access by the DMA traffic of
    /// its turn, and without a timing model turns are not whole cycles.
    fn run_turns(
        &mut self,
        bus: &mut dyn Bus,
        budget: Budget,
        turns: &mut cpu_api::Turns,
    ) -> (u64, Exit) {
        self.timed_sync();
        if !self.joins_turns() {
            return self.run(bus, budget);
        }
        self.turns = *turns;
        self.ctx.from_stop = u64::from(turns.from_stop);
        let r = self.run(bus, budget);
        self.ctx.from_stop = 0;
        *turns = std::mem::take(&mut self.turns);
        r
    }

    fn run_ahead(
        &mut self,
        bus: &mut dyn Bus,
        cycles: u64,
        overrun: u64,
        turns: Option<cpu_api::Turns>,
    ) -> Option<cpu_api::Ahead> {
        self.lead(bus, cycles, overrun, turns)
    }

    fn leads(&self) -> bool {
        self.may_lead()
    }

    fn joins_turns(&self) -> bool {
        !timed::EXACT_DATA && !timed::EXACT_FETCH && self.timed.is_some()
    }

    fn raise(&mut self, ivg: Ivg) {
        self.interp.raise(ivg);
    }

    fn lower(&mut self, ivg: Ivg) {
        self.interp.lower(ivg);
    }

    fn regs(&self) -> &Regs {
        self.interp.regs()
    }

    fn regs_mut(&mut self) -> &mut Regs {
        self.interp.regs_mut()
    }

    fn cycles(&self) -> u64 {
        self.interp.cycles()
    }

    fn advance_idle(&mut self, cycles: u64) {
        self.interp.advance_idle(cycles);
        // The core's clock for the timed translator's pricing (`Interp::timed_base`).
        self.cycles_total += cycles;
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.interp.snapshot(w)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.interp.restore(r)?;
        self.exc = None;
        self.halt = None;
        self.flush();
        // The model may be a new one (`keep_timing_model`): `timed_sync` prices blocks again.
        self.timed = None;
        self.interp.static_timing = false;
        if timed::EXACT_DATA || timed::EXACT_FETCH {
            // The run's clock goes on from the restored model's, whose fills and buffered
            // stores are at its times (the estimates keep no such times).
            if let Some(t) = self.interp.timing.as_deref() {
                self.cycles_total = t.now();
            }
            // A one-block loop the state is inside of: its `LSETUP` may never be seen here.
            let r = &self.interp.regs;
            let (lc, lt, lb) = (r.lc, r.lt, r.lb);
            for u in 0..2 {
                if lc[u] != 0 {
                    // LT's LSB is the zero-count mark (`Interp::exec_lsetup`)
                    self.note_loop(lb[u], lt[u] & !1);
                }
            }
        }
        // The guest's code is in memory: translate what the restored state leads to before it
        // runs (`walk.rs`).
        self.walk_due = true;
        Ok(())
    }

    fn set_hooks(&mut self, hooks: Hooks) {
        self.interp.set_hooks(hooks);
        self.flush();
    }

    /// The interpreter's: while any is set the core runs in the interpreter's step loop (no
    /// translated block runs, so none needs dropping).
    fn set_watches(&mut self, watches: Watches) -> bool {
        self.interp.set_watches(watches)
    }

    fn take_watch_hit(&mut self) -> Option<WatchHit> {
        self.interp.take_watch_hit()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    /// Drops only the translations a newly trapped address or range lies in
    /// (`invalidate_range` per added range, `[a, a+2)` per added address); a removed trap
    /// drops nothing: a block cut before it is merely shorter.
    ///
    /// The `Step` slot (every address but the stepped pc, `bus::Machine::run_quantum_stepping`)
    /// is the exception: only the translations at the untrapped pc are dropped, when it is armed
    /// and again when it is cleared. Every other address is entered through the dispatcher's
    /// trap check, so a block entered at the pc is the only code that runs, and the one
    /// compiled while the slot is armed is cut to that instruction.
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        if slot == TrapSlot::Step {
            let old = step_hole(self.interp.slot_traps(slot));
            let new = step_hole(&traps);
            self.interp.replace_traps(slot, traps);
            for pc in old.into_iter().chain(new) {
                self.invalidate_range(pc, pc.saturating_add(2));
            }
            return true;
        }
        for (s, e) in self.interp.replace_traps(slot, traps) {
            self.invalidate_range(s, e);
        }
        true
    }

    fn traps(&self, slot: TrapSlot) -> &Traps {
        self.interp.slot_traps(slot)
    }

    fn instructions(&self) -> Option<u64> {
        Some(self.interp.insns)
    }

    fn invalidate(&mut self, start: u32, end: u32) {
        self.interp.note_written(start, end);
        self.invalidate_range(start, end);
    }

    fn counts_ddr_dma(&self) -> bool {
        self.interp.counts_ddr_dma()
    }

    fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        self.interp.note_ddr_dma(bytes, now_ns);
    }

    fn service_cycles(&mut self, pc: u32) -> u64 {
        self.interp.service_cycles(pc)
    }

    fn note_ddr_streams(&mut self, bytes_per_us: u64) {
        self.interp.note_ddr_streams(bytes_per_us);
    }

    fn exact_memory_timing(&self) -> bool {
        self.interp.exact_memory_timing()
    }

    fn timing_report(&self) -> Option<String> {
        self.interp.timing_report()
    }

    /// The interpreter's (`docs/translator.md`, "Hooks"): while a controller is installed `run`
    /// is `Interp::run`. The cache is flushed, as for `set_hooks`.
    fn set_step_controller(&mut self, controller: Option<Box<dyn StepController>>) -> bool {
        let ok = self.interp.set_step_controller(controller);
        self.flush();
        ok
    }

    /// Served in `run_blocks` (`Translator::serve_trap`); the interpreter's own loop (hooks, a
    /// step controller) leaves every breakpoint to the owner.
    fn set_trap_service(&mut self, service: Option<cpu_api::TrapService>) -> bool {
        self.trap_service = service;
        true
    }

    /// Called from pinned code (`pin::emit`, `pure_call`), which is dropped here.
    fn set_pure_services(&mut self, services: Vec<(u32, cpu_api::PureService)>) {
        if !(self.pure.is_empty() && services.is_empty()) {
            self.pure = services.into_iter().collect();
            self.flush();
        }
    }

    fn take_pure_calls(&mut self) -> u64 {
        std::mem::take(&mut self.pure_calls)
    }
}

/// Read-only figures for the window's translator monitor (`docs/frontend.md`, "Translator").
impl Translator {
    /// One bit for each 4 KiB page of the guest that holds translated code, the lowest page in
    /// bit 0 of the first word. The words stay where they are as long as the core lives.
    pub fn code_page_bits(&self) -> *const u64 {
        self.code_pages.as_ptr()
    }

    /// Where the running turn of the run in progress ends, in cycles from the run's start. The
    /// word stays where it is as long as the core lives.
    pub fn turn_end_word(&self) -> *const u64 {
        &raw const self.ctx.soft
    }

    /// Bytes of host machine code emitted since creation (blocks compiled or loaded from the
    /// code cache).
    pub fn code_bytes(&self) -> usize {
        self.jit.bytes
    }
}

/// The lowest address a non-empty `Step` slot leaves untrapped (the stepped pc).
fn step_hole(t: &Traps) -> Option<u32> {
    if t.is_empty() {
        return None;
    }
    let mut a = 0u32;
    for &(s, e) in &t.ranges {
        if s > a {
            break;
        }
        a = a.max(e);
    }
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::PageBlocks;

    /// The granule mask of a range clipped to its page, against a byte-by-byte count.
    #[test]
    fn page_granules() {
        let page = 0x8c0c1u32;
        let base = page << 12;
        let slow = |s: u32, e: u32| {
            (s..e)
                .filter(|a| a >> 12 == page)
                .fold(0u64, |m, a| m | 1 << ((a - base) >> 6))
        };
        let pts = [
            base - 70,
            base - 1,
            base,
            base + 1,
            base + 63,
            base + 64,
            base + 65,
            base + 2000,
            base + 4031,
            base + 4032,
            base + 4095,
            base + 4096,
            base + 5000,
        ];
        for &s in &pts {
            for &e in &pts {
                if s < e {
                    assert_eq!(
                        PageBlocks::granules(page, s, e),
                        slow(s, e),
                        "{s:#x}..{e:#x}"
                    );
                }
            }
        }
    }
}
