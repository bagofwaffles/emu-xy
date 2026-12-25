//! The timing model (`docs/timing_model.md`): cycle costs for the interpreter and, through
//! [`BlockCost`], for the translator tier.
//!
//! Written from the ADSP-BF7xx Blackfin+ Processor Programming Reference, revision 1.0 (the PRM):
//! chapter 4 for the pipeline (Table 4-2, pp. 4-4 to 4-6), branches and prediction (pp. 4-6 to
//! 4-26) and hardware loops (pp. 4-27 to 4-31); chapter 7 for memory (L1, caches, the
//! Read/Write and Fill/Victim buffers, system and MMR access, pp. 7-1 to 7-44); chapter 9 for
//! the performance monitor's stall events, which name the hazards the core has. The Hardware
//! Reference was not obtainable; everything resting on it is marked "HRM unverified".
//! `docs/timing_model.md` lists every rule with its reference, its number and its status.
//!
//! Structure:
//! - [`rules`]: the rule table ([`RULES`], [`RuleId`], [`CalibrationStatus`]);
//! - [`pipe`]: the per-instruction pipeline state (register scoreboard, loop state) and the
//!   operand/result classification the hazard rules key on;
//! - [`mem`]: regions, CPLB cacheability, L1 sub-banks, cache tag arrays;
//! - [`profile`]: counters, the opt-in profile and the cost report;
//! - [`waits`]: which code waited for memory, and for what address (`emu-xy memory-report`);
//! - [`block`]: [`BlockCost`], the static per-block summary for the translator tier.
//!
//! The interpreter calls [`TimingModel::pre`] after decoding an instruction and before
//! executing it, [`TimingModel::note_access`] for each data access it makes, and
//! [`TimingModel::post`] once its control-flow outcome is known (or
//! [`TimingModel::exception`] if it faulted). `pre` returns the cycles up to and including the
//! instruction's issue (fetch, operand stalls, base cost), which the interpreter adds to
//! `CYCLES` before executing, so a `CYCLES` read sees its own stalls; `post` returns the
//! cycles the outcome adds (branch and loop penalties, loop-register replays, memory and MMR
//! latencies), added after.
//!
//! Items 4 to 6 (fetch, data memory, DMA) are compiled only with the features `timing-fetch`,
//! `timing-data` and `timing-dma`; their rules are in the table either way.

pub mod block;
pub mod mem;
pub mod pipe;
pub mod profile;
pub mod rules;
#[cfg(test)]
mod tests;
pub mod waits;

use std::io::{Read, Write};

use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::Regs;

use crate::decode::{Flow, Insn, Op, Reg, Target};
use crate::interp::cplb::Mmu;

pub use block::{block_cost, timeline, timeline_loop, BlockCost, Timeline};
use mem::Region;
use pipe::PipeState;
pub use profile::{BlockStat, FnStat, MemCounters, Profile, Stats};
pub use rules::{CalibrationStatus, Rule, RuleId, RULES};

/// How the interpreter counts cycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimingMode {
    /// One cycle per instruction (the default; the oracle corpus and the interpreter tests use
    /// it).
    #[default]
    OnePerInstruction,
    /// The timing model.
    Model,
}

/// A rule's value replaced by configuration: how hardware measurements and test values arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Override {
    pub value: u32,
    pub status: CalibrationStatus,
}

/// The model's configuration: per-rule overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimingConfig {
    overrides: Vec<Option<Override>>,
    /// Block mode (`MODE block` in an overrides file): the hazard state is forgotten at every
    /// point a translated block could begin (after a change of flow, taken or not, a loop
    /// bottom, an MMR access, an event), so a block's static cost depends on its own
    /// instructions only: the reference a timed translator is held to (`docs/timing_model.md`,
    /// "Block mode").
    pub block_mode: bool,
    /// The core these rules price, for the timed translator's per-core estimates (item 7):
    /// the slave's (`EST-*-SLAVE`) when set. Configuration of the core, not a rule value.
    pub slave: bool,
}

impl Default for TimingConfig {
    fn default() -> Self {
        TimingConfig::new()
    }
}

impl TimingConfig {
    /// Every rule at its documented value; unknown rules at 0.
    pub fn new() -> TimingConfig {
        TimingConfig {
            overrides: vec![None; RuleId::COUNT],
            block_mode: false,
            slave: false,
        }
    }

    /// Replace a rule's value. `status` says where the value comes from (a measurement uses
    /// `MeasuredMatches` or `MeasuredCorrected`; a hypothesis under test stays `Unknown`).
    pub fn set_override(&mut self, rule: RuleId, value: u32, status: CalibrationStatus) {
        self.overrides[rule as usize] = Some(Override { value, status });
    }

    pub fn clear_override(&mut self, rule: RuleId) {
        self.overrides[rule as usize] = None;
    }

    pub fn override_of(&self, rule: RuleId) -> Option<Override> {
        self.overrides[rule as usize]
    }

    /// The value the model charges for `rule`: the override, else the documented number, else
    /// 0 (unknown).
    pub fn value(&self, rule: RuleId) -> u64 {
        match self.overrides[rule as usize] {
            Some(o) => u64::from(o.value),
            None => u64::from(rule.rule().value.unwrap_or(0)),
        }
    }

    pub fn status(&self, rule: RuleId) -> CalibrationStatus {
        match self.overrides[rule as usize] {
            Some(o) => o.status,
            None => rule.rule().status,
        }
    }

    /// Parse override lines `KEY VALUE [STATUS]` (`#` comments; status one of `documented`,
    /// `measured-matches`, `measured-corrected`, `unknown`; default `unknown`).
    /// The rule table with the overrides of `file` (lines as [`TimingConfig::parse_overrides`]
    /// reads them), or the rule table alone.
    pub fn load(file: Option<&std::path::Path>) -> Result<TimingConfig, String> {
        let mut c = TimingConfig::new();
        if let Some(p) = file {
            let t = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            c.parse_overrides(&t)
                .map_err(|e| format!("{}: {e}", p.display()))?;
        }
        Ok(c)
    }

    pub fn parse_overrides(&mut self, text: &str) -> Result<(), String> {
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut f = line.split_whitespace();
            let key = f.next().unwrap_or("");
            if key == "MODE" {
                self.block_mode = match f.next() {
                    Some("block") => true,
                    Some("full") => false,
                    m => return Err(format!("line {}: MODE block or full, not {m:?}", n + 1)),
                };
                continue;
            }
            let rule = RuleId::from_key(key).ok_or(format!("line {}: no rule {key}", n + 1))?;
            let value: u32 = f
                .next()
                .and_then(|v| v.parse().ok())
                .ok_or(format!("line {}: bad value", n + 1))?;
            let status = match f.next().unwrap_or("unknown") {
                "documented" => CalibrationStatus::Documented,
                "measured-matches" => CalibrationStatus::MeasuredMatches,
                "measured-corrected" => CalibrationStatus::MeasuredCorrected,
                "unknown" => CalibrationStatus::Unknown,
                "estimated" => CalibrationStatus::Estimated,
                s => return Err(format!("line {}: bad status {s}", n + 1)),
            };
            self.set_override(rule, value, status);
        }
        Ok(())
    }

    /// Every rule with its effective value and status, for reports.
    pub fn rules(&self) -> impl Iterator<Item = RuleView> + '_ {
        RULES.iter().map(move |r| RuleView {
            rule: r,
            value: self.value(r.id),
            status: self.status(r.id),
            overridden: self.overrides[r.id as usize].is_some(),
            active: r.feature.is_none_or(feature_enabled),
        })
    }

    fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for o in &self.overrides {
            match o {
                None => w.put_u8(0xff)?,
                Some(o) => {
                    w.put_u8(o.status as u8)?;
                    w.put_u32(o.value)?;
                }
            }
        }
        w.put_u8(u8::from(self.block_mode))?;
        Ok(())
    }

    fn read_from(r: &mut dyn Read) -> std::io::Result<TimingConfig> {
        let mut c = TimingConfig::new();
        for k in 0..RuleId::COUNT {
            let t = r.get_u8()?;
            if t != 0xff {
                let status = match t {
                    0 => CalibrationStatus::Documented,
                    1 => CalibrationStatus::MeasuredMatches,
                    2 => CalibrationStatus::MeasuredCorrected,
                    3 => CalibrationStatus::Unknown,
                    4 => CalibrationStatus::Estimated,
                    _ => return Err(invalid(format!("timing snapshot: bad status {t}"))),
                };
                c.overrides[k] = Some(Override {
                    value: r.get_u32()?,
                    status,
                });
            }
        }
        c.block_mode = r.get_u8()? != 0;
        Ok(c)
    }
}

/// A rule with the value and status the model uses.
#[derive(Clone, Copy, Debug)]
pub struct RuleView {
    pub rule: &'static Rule,
    pub value: u64,
    pub status: CalibrationStatus,
    pub overridden: bool,
    /// False for a flagged rule whose feature this build lacks (listed, not applied).
    pub active: bool,
}

/// Whether a timing feature is compiled in.
pub fn feature_enabled(name: &str) -> bool {
    (name == "timing-fetch" && cfg!(feature = "timing-fetch"))
        || (name == "timing-data" && cfg!(feature = "timing-data"))
        || (name == "timing-dma" && cfg!(feature = "timing-dma"))
}

fn features_mask() -> u8 {
    u8::from(cfg!(feature = "timing-fetch"))
        | u8::from(cfg!(feature = "timing-data")) << 1
        | u8::from(cfg!(feature = "timing-dma")) << 2
}

const MEMO: usize = 64;

/// The slots of the timed translator's recent-line table (`TimingModel::line_table`).
pub const LINES: usize = 1024;

/// [`TimingModel`]'s `page_memo`: (page + 1, epoch, answer) per slot, 0 for empty.
#[derive(Clone, Debug)]
struct PageMemo {
    data: [(u32, u64, mem::DataProps, Option<usize>); MEMO],
    inst: [(u32, u64, bool); MEMO],
}

impl Default for PageMemo {
    fn default() -> Self {
        PageMemo {
            data: [(0, 0, mem::DataProps::NonCacheable, None); MEMO],
            inst: [(0, 0, false); MEMO],
        }
    }
}

impl TimingModel {
    /// `mem::data_props` and `mem::dcache_block` of `addr`, through the page memo.
    #[cfg_attr(not(feature = "timing-data"), allow(dead_code))]
    fn data_page(&mut self, mmu: &Mmu, addr: u32) -> (mem::DataProps, Option<usize>) {
        let page = (addr >> 10) + 1;
        let e = mmu.memo_epoch();
        let slot = &mut self.page_memo.data[page as usize % MEMO];
        if slot.0 != page || slot.1 != e {
            *slot = (
                page,
                e,
                mem::data_props(
                    mmu,
                    self.assume.as_deref().map_or(addr, |a| a.like(addr, false)),
                ),
                mem::dcache_block(mmu, addr),
            );
        }
        (slot.2, slot.3)
    }

    /// `mem::icache_on` and `mem::inst_cacheable` of `addr`, through the page memo.
    #[cfg_attr(not(feature = "timing-fetch"), allow(dead_code))]
    fn inst_page(&mut self, mmu: &Mmu, addr: u32) -> bool {
        let page = (addr >> 10) + 1;
        let e = mmu.inst_epoch();
        let slot = &mut self.page_memo.inst[page as usize % MEMO];
        if slot.0 != page || slot.1 != e {
            *slot = (
                page,
                e,
                mem::icache_on(mmu)
                    && mem::inst_cacheable(
                        mmu,
                        self.assume.as_deref().map_or(addr, |a| a.like(addr, true)),
                    ),
            );
        }
        slot.2
    }
}

/// [`TimingModel::data_view`]'s addresses.
#[cfg(feature = "timing-data")]
#[derive(Clone, Copy, Debug)]
pub struct DataView {
    pub tags: [*const u32; 2],
    pub dirty: [*const bool; 2],
    pub fill: *const u32,
}

/// How an instruction left the sequencer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Fell through to the next instruction (a conditional branch not taken included).
    Fall,
    /// Fell through at a loop bottom and looped back (loop unit 0 or 1).
    LoopBack { unit: u8 },
    /// A taken change of flow to this address (jump, call, return, taken branch, loop skip).
    Taken(u32),
    /// `IDLE` or a halt.
    Stop,
}

#[derive(Clone, Copy, Debug)]
struct Access {
    addr: u32,
    #[cfg_attr(not(feature = "timing-data"), allow(dead_code))]
    width: u8,
    write: bool,
}

/// What `pre` leaves for `post`.
#[derive(Clone, Debug, Default)]
struct Pending {
    active: bool,
    pc: u32,
    start: u64,
    issue_at: u64,
    accesses: Vec<Access>,
    replay: Vec<RuleId>,
    /// Loop units whose bottom this is with LC == 1 (a loop exit if it falls through).
    exit_units: [bool; 2],
    new_block: bool,
    /// SYSCFG.MPWEN for the current instruction's system MMR writes.
    mpwen: bool,
    /// The current instruction accessed an MMR (a block-mode leader).
    mmr: bool,
    /// Of `exit_units`, those whose loop is one instruction (LOOP-EXIT-FIRST-ONE).
    exit_one: [bool; 2],
    /// The latest arrival of a line fill's critical word one of the current instruction's
    /// loads waits for (MEM-DDR-FILL).
    load_data: Option<u64>,
    /// Cycles a cache-control operation of the current instruction adds (D-FLUSHINV).
    extra: u64,
}

#[cfg(feature = "timing-fetch")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct FetchState {
    icache: mem::Tags,
    /// The 64-bit line last fetched, while fetch is sequential.
    line: Option<u32>,
    /// A loop body short enough for the loop buffer: (top, bottom) per unit.
    buffered: [Option<(u32, u32)>; 2],
    /// Instructions since the loop top was last reached, per unit.
    since_top: [u32; 2],
    /// The previous instruction changed the flow (for F-TRAILER).
    after_cof: bool,
    /// The 32-byte line after the last one the cache filled: a miss on it continues the fill
    /// stream (F-FETCH-DDR), a miss elsewhere starts one (F-FETCH-DDR-JUMP).
    stream: Option<u32>,
    /// Per instruction-cache slot (`set * ways + way`), a count that changes whenever the
    /// slot's line may have (a fill, an IFLUSH, a change of cacheability), and one more that
    /// changes at every fetch of uncached code: the timed translator's fetch check
    /// (`TimingModel::fetch_range`). Hits change nothing (round-robin replacement), so a block
    /// whose lines' slots have not moved since it last fetched hits again. After those, one
    /// count per row of the branch predictor's table, moved when the row changes (a block's
    /// branch that the table held still is). Not state.
    gens: Vec<u64>,
    /// The branch predictor's table (BR-BP-TABLE).
    bp: BpTable,
}

/// The rows of the branch predictor's table: a 2 KB RAM of 128 rows of two 64-bit entries,
/// a row selected by bits 9:3 of the branch's address (PRM pp. 4-15, 4-18).
#[cfg(feature = "timing-fetch")]
pub const BP_ROWS: usize = 128;
#[cfg(feature = "timing-fetch")]
const BP_EMPTY: u32 = u32::MAX;

/// The branch predictor's table (PRM pp. 4-15 to 4-19, BR-BP-TABLE): per row the addresses of
/// the branches its two sets hold and the set a learn replaces next. Only whether a branch is
/// held is kept: its target and prediction are the program's own.
#[cfg(feature = "timing-fetch")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct BpTable {
    pc: Vec<[u32; 2]>,
    /// Per set, the lookups the branch has had since it was learned, up to BR-BP-CONFIRM.
    seen: Vec<[u8; 2]>,
    lru: Vec<u8>,
    /// Per row, learns refused since one of its branches was last replaced (BR-BP-REPLACE).
    refused: Vec<u8>,
}

#[cfg(feature = "timing-fetch")]
impl BpTable {
    fn new() -> BpTable {
        BpTable {
            pc: vec![[BP_EMPTY; 2]; BP_ROWS],
            seen: vec![[0; 2]; BP_ROWS],
            lru: vec![0; BP_ROWS],
            refused: vec![0; BP_ROWS],
        }
    }
}

/// The first count of a new model's fetch generations: distinct per model, so a count read
/// from an earlier model never equals one of a later one.
#[cfg(feature = "timing-fetch")]
fn gen_base() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed) << 40
}

#[cfg(feature = "timing-dma")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DmaHold {
    bank: u32,
    start: u64,
    end: u64,
}

/// Whether a price follows the DMA's DDR traffic ([`TimingModel::note_ddr_dma`]): the data side's
/// and the fetch side's rules only.
pub(crate) const DDR_DMA: bool = cfg!(any(feature = "timing-data", feature = "timing-fetch"));

/// The timing model of one core.
#[derive(Clone, Debug)]
pub struct TimingModel {
    cfg: TimingConfig,
    pipe: PipeState,
    stats: Stats,
    profile: Option<Profile>,
    cur: Pending,
    /// The fall-through address after the last instruction (profile block detection).
    next_pc: Option<u32>,
    #[cfg(feature = "timing-fetch")]
    fetch: FetchState,
    #[cfg(feature = "timing-data")]
    dcache: [mem::Tags; 2],
    #[cfg(feature = "timing-dma")]
    dma: Vec<DmaHold>,
    /// DDR bytes moved by DMA, decayed with a 10 ms time constant (`note_ddr_dma`).
    ddr_dma_avg: u64,
    /// Per 1 KiB page, the CPLB answers the memory side asks for each access (data properties
    /// and cache block; instruction cacheability), kept while the `Mmu`'s epochs hold: a
    /// cache of `mem::data_props`, `mem::dcache_block` and `mem::inst_cacheable`.
    page_memo: Box<PageMemo>,
    /// [`TimingModel::access`]'s instruction in progress: its pc, the time its accesses are
    /// priced at, the cycles they added, and the `at` the next access of it would come with.
    acc: (u32, u64, u64, u64),
    /// The timed translator's recent-line table ([`TimingModel::line_table`]).
    lines: Box<[u32]>,
    /// The pinned tier's map of the lines the table holds (`translate::map::Lines`), told of a
    /// line the table drops. `None` in a new model, one with a table that starts empty: the
    /// translator attaches its map again, emptied (`Translator::lines_sync`).
    line_map: Option<std::sync::Arc<crate::translate::map::Lines>>,
    /// The line of the data-cache fill in flight (`PipeState::fill`), `u32::MAX` for none:
    /// the timed translator's inline hit test reads it here ([`TimingModel::data_view`]).
    fill_line: Box<u32>,
    /// The machine's time of the last `note_ddr_dma`. Neither is kept without [`DDR_DMA`].
    ddr_dma_at: Option<u64>,
    /// The paced DMA streams' DDR traffic now, bytes a microsecond (`note_ddr_streams`).
    ddr_stream: u64,
    /// The timed translator's slack of each load it has priced a block with, by pc
    /// ([`Self::note_slack`]). Derived from the code, not state: kept across a reset and a
    /// restore.
    slack: std::collections::HashMap<u32, u16>,
    /// Who waits for which memory, when asked for ([`Self::record_waits`]). An observation:
    /// not in a snapshot, kept across a reset and a restore, as `assume` is.
    waits: Option<Box<waits::Recorder>>,
    /// Address ranges priced as if in another memory ([`Self::assume`]).
    assume: Option<Box<waits::Assume>>,
}

impl Default for TimingModel {
    fn default() -> Self {
        TimingModel::new(TimingConfig::new())
    }
}

impl TimingModel {
    pub fn new(cfg: TimingConfig) -> TimingModel {
        TimingModel {
            cfg,
            pipe: PipeState::default(),
            stats: Stats::default(),
            profile: None,
            cur: Pending::default(),
            next_pc: None,
            #[cfg(feature = "timing-fetch")]
            fetch: FetchState {
                icache: mem::new_icache(),
                line: None,
                buffered: [None; 2],
                since_top: [0; 2],
                after_cof: true,
                stream: None,
                gens: {
                    let t = mem::new_icache();
                    vec![gen_base(); t.sets * t.ways + 1 + BP_ROWS]
                },
                bp: BpTable::new(),
            },
            #[cfg(feature = "timing-data")]
            dcache: [mem::new_dcache(), mem::new_dcache()],
            #[cfg(feature = "timing-dma")]
            dma: Vec::new(),
            ddr_dma_avg: 0,
            ddr_dma_at: None,
            ddr_stream: 0,
            fill_line: Box::new(u32::MAX),
            page_memo: Box::default(),
            acc: (u32::MAX, 0, 0, u64::MAX),
            lines: vec![u32::MAX; LINES].into_boxed_slice(),
            line_map: None,
            slack: std::collections::HashMap::new(),
            waits: None,
            assume: None,
        }
    }

    /// Record who waits for which memory from here on, by these address ranges. Only the
    /// interpreter's pricing is recorded (the `model` tier), and only what this build's
    /// features price.
    pub fn record_waits(&mut self, spans: Vec<waits::Span>) {
        let mut w = Box::new(waits::Recorder::new(spans));
        w.start(&self.stats);
        self.waits = Some(w);
    }

    /// Count from here, keeping what is known of the caches ([`Self::record_waits`]).
    pub fn restart_waits(&mut self) {
        if let Some(w) = self.waits.as_deref_mut() {
            w.start(&self.stats);
        }
    }

    pub fn waits(&self) -> Option<&waits::Recorder> {
        self.waits.as_deref()
    }

    /// Price these address ranges as if they were in another memory, in the interpreter's
    /// pricing (the `model` tier).
    pub fn assume(&mut self, a: Option<waits::Assume>) {
        self.assume = a.map(Box::new);
        *self.page_memo = PageMemo::default();
    }

    /// The address the model prices `addr` at ([`Self::assume`]).
    fn priced(&self, addr: u32) -> u32 {
        match self.assume.as_deref() {
            None => addr,
            Some(a) => a.priced(addr),
        }
    }

    /// The boot ROM's next routine works for the code at `pc` ([`Self::rom_routine`]).
    pub(crate) fn rom_caller(&mut self, pc: u32) {
        if let Some(w) = self.waits.as_deref_mut() {
            w.set_caller(pc);
        }
    }

    pub fn config(&self) -> &TimingConfig {
        &self.cfg
    }

    pub fn config_mut(&mut self) -> &mut TimingConfig {
        &mut self.cfg
    }

    /// Switch the profile (per block, per function, `CYCLES` reads) on or off.
    pub fn set_profiling(&mut self, on: bool) {
        self.profile = if on { Some(Profile::default()) } else { None };
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn pipe(&self) -> &PipeState {
        &self.pipe
    }

    /// Reset the pipeline state and counters (a core reset). Configuration and the profile
    /// switch are kept.
    pub fn reset(&mut self) {
        let cfg = self.cfg.clone();
        let prof = self.profile.is_some();
        let slack = std::mem::take(&mut self.slack);
        let (mut waits, assume) = (self.waits.take(), self.assume.take());
        *self = TimingModel::new(cfg);
        self.set_profiling(prof);
        self.slack = slack;
        if let Some(w) = waits.as_deref_mut() {
            w.restarted();
        }
        (self.waits, self.assume) = (waits, assume);
    }

    /// The cycles of the boot ROM routine at `pc` that the ROM model served without running
    /// it (`Cpu::service_cycles`): B-ROM-DIV for the integer divisions, else nothing.
    ///
    /// `args` are R0 to R2 as the routine receives them, `at` the core's cycle count when the
    /// call reached the ROM (the model's clock moves up to it). The arithmetic routines take
    /// their measured constants (B-ROM-*); memcpy, memmove and memset take B-ROM-MEM-CALL and
    /// then their loop, each load and store priced through the data side
    /// ([`Self::rom_copy`]).
    pub fn rom_routine(&mut self, pc: u32, args: [u32; 3], at: u64, mmu: &Mmu) -> u64 {
        let rule = match pc {
            0x0402_058c | 0x0402_0610 | 0x0402_279c | 0x0402_287c | 0x0402_0a70 | 0x0402_0b84 => {
                RuleId::BaseRomDiv
            }
            0x0402_1ac0 => RuleId::BaseRomF32Mul,
            0x0402_18e2 | 0x0402_18e0 => RuleId::BaseRomF32Add,
            0x0402_19e4 => RuleId::BaseRomF32Div,
            0x0402_17d0 | 0x0402_17fc => RuleId::BaseRomF32Cmp,
            0x0402_1854 | 0x0402_18a0 | 0x0402_173c | 0x0402_16d8 => RuleId::BaseRomToF32,
            0x0402_0fd8 | 0x0402_101c | 0x0402_12cc | 0x0402_1310 | 0x0402_0f84 => {
                RuleId::BaseRomFromF32
            }
            0x0402_0c02 | 0x0402_0b22 => RuleId::BaseRomDiv64,
            0x0402_01c4 | 0x0402_30c4 | 0x0402_0218 => {
                return self.rom_copy(args[0], Some(args[1]), args[2], at, mmu);
            }
            0x0402_2ea8 => return self.rom_copy(args[0], None, args[2], at, mmu),
            _ => return 0,
        };
        let c = self.charge(rule);
        self.pipe.now = self.pipe.now.max(at) + c;
        self.stats.cycles += c;
        if let Some(w) = self.waits.as_deref_mut() {
            w.ran(w.caller(), 0, c);
        }
        c
    }

    /// The cycles of a boot ROM memcpy (`src` given) or memset of `n` bytes at `dst`, the loop
    /// run through the data side from the core's cycle `at`: B-ROM-MEM-CALL, then a word at a
    /// time when source and destination share their offset within a word (the bytes before and
    /// after the words, and every byte of a copy that does not, B-ROM-MEM-BYTE each), each
    /// unit's load priced as the core's (its data needed by the store at once) and its store
    /// after it; a load and a store in one L1 sub-bank collide (D-SUBBANK).
    fn rom_copy(&mut self, dst: u32, src: Option<u32>, n: u32, at: u64, mmu: &Mmu) -> u64 {
        // A copy longer than this is priced from its first part, scaled.
        const MAX: u32 = 1 << 22;
        let start = self.pipe.now.max(at);
        self.pipe.now = start;
        let call = self.charge(RuleId::BaseRomMemCall);
        self.pipe.now += call;
        let waited = self.waits.as_deref().map(waits::Recorder::total);
        let len = n.min(MAX);
        let words_ok = src.is_none_or(|s| (s ^ dst) & 3 == 0);
        let head = if words_ok { (4 - (dst & 3)) & 3 } else { len }.min(len);
        let words = (len - head) / 4;
        let tail = len - head - 4 * words;
        let word = self.v(RuleId::BaseRomMemWord);
        let byte = self.v(RuleId::BaseRomMemByte);
        let mut off = 0u32;
        // The store issued with each load is the previous unit's.
        let mut prev: Option<u32> = None;
        for (count, width, issue) in [(head, 1u8, byte), (words, 4, word), (tail, 1, byte)] {
            for _ in 0..count {
                let d = dst.wrapping_add(off);
                self.pipe.now += issue;
                if let Some(s) = src {
                    let s = s.wrapping_add(off);
                    self.rom_access(s, width, false, mmu);
                    let bank = |a: u32| mem::sub_bank(self.priced(a));
                    if let (Some(a), Some(b)) = (bank(s), prev.and_then(bank)) {
                        if a == b {
                            let c = self.charge(RuleId::SubBank);
                            self.pipe.now += c;
                            if let Some(w) = self.waits.as_deref_mut() {
                                w.wait(w.caller(), s, waits::Charge::fixed(waits::Wait::Bank, c));
                            }
                        }
                    }
                }
                self.rom_access(d, width, true, mmu);
                prev = Some(d);
                off = off.wrapping_add(u32::from(width));
            }
        }
        let mut c = self.pipe.now - start;
        if n > len {
            c = c * u64::from(n) / u64::from(len);
            self.pipe.now = start + c;
        }
        self.stats.cycles += c;
        if let (Some(w), Some(before)) = (self.waits.as_deref_mut(), waited) {
            // The part of a long copy that was not walked is charged like the part that was.
            let here = w.total() - before;
            let rest = here * u64::from(n - len) / u64::from(len.max(1));
            w.wait(
                w.caller(),
                dst,
                waits::Charge::fixed(waits::Wait::Uncached, rest),
            );
            w.counts.uncounted += c - call - here - rest;
            w.ran(w.caller(), 0, c);
        }
        c
    }

    /// One access of a served ROM routine at the model's clock, which moves past its cost (a
    /// load also waits for its data).
    fn rom_access(&mut self, addr: u32, width: u8, write: bool, mmu: &Mmu) {
        #[cfg(feature = "timing-data")]
        {
            self.cur.issue_at = self.pipe.now;
            self.cur.load_data = None;
            if self.waits.is_some() {
                self.rom_access_recorded(Access { addr, width, write }, mmu);
                return;
            }
            let addr = self.priced(addr);
            let a = Access { addr, width, write };
            let e = self.data_access(a, mmu);
            self.pipe.now += e;
            if let Some(d) = self.cur.load_data.take() {
                self.pipe.now = self.pipe.now.max(d);
            }
        }
        #[cfg(not(feature = "timing-data"))]
        let _ = (addr, width, write, mmu);
    }

    /// The timed translator's slack of the load at `pc` (`timing::block::Timeline::slack`):
    /// cycles from its issue to the first instruction that needs its result, less that use's
    /// hazard latency, as the block's static timeline has it. A line fill's latency beyond
    /// it is the stall [`Self::access`] charges.
    pub fn note_slack(&mut self, pc: u32, slack: u16) {
        self.slack.insert(pc, slack);
    }

    /// The timed translator's run-time loop costs of an `LSETUP` that sets up a loop of
    /// `count` from `top` to `bottom` (`soff`: its top is not the next instruction): the
    /// costs the model charges later in the loop (LOOP-EXIT-FIRST and LOOP-EXIT-FIRST-ONE for
    /// a count of 1, LOOP-FIRST-SOFF for 2 or more), charged at once.
    pub fn lsetup_cost(&mut self, top: u32, bottom: u32, count: u32, soff: bool) -> u64 {
        match count {
            0 => 0,
            1 if top == bottom => self.charge(RuleId::LoopExitFirstOne),
            1 => self.charge(RuleId::LoopExitFirst),
            _ if soff => self.charge(RuleId::LoopFirstSoff),
            _ => 0,
        }
    }

    fn v(&self, rule: RuleId) -> u64 {
        self.cfg.value(rule)
    }

    fn charge(&mut self, rule: RuleId) -> u64 {
        let c = self.cfg.value(rule);
        self.stats.charge(rule, c);
        c
    }

    /// The cost report over what has run so far.
    pub fn report(&self, name: &dyn Fn(u32) -> Option<String>, top: usize) -> String {
        profile::report(
            &self.stats,
            self.profile.as_ref(),
            &|r| self.cfg.value(r),
            name,
            top,
        )
    }

    /// Before executing `insn` at `pc`: fetch, operand stalls and the base cost. Returns the
    /// cycles to add before the instruction executes. `regs` and `mmu` are the state before it.
    pub fn pre(&mut self, pc: u32, insn: &Insn, regs: &Regs, mmu: &Mmu) -> u64 {
        let start = self.pipe.now;
        self.cur.active = true;
        self.cur.pc = pc;
        self.cur.start = start;
        self.cur.accesses.clear();
        self.cur.replay.clear();
        self.cur.new_block = self.next_pc != Some(pc);
        #[cfg(feature = "timing-fetch")]
        {
            let f = if self.waits.is_some() {
                self.fetch_recorded(pc, insn, regs, mmu)
            } else {
                self.fetch_cost(pc, insn, regs, mmu)
            };
            self.pipe.delay(f);
        }
        #[cfg(not(feature = "timing-fetch"))]
        let _ = mmu;
        let cfg = &self.cfg;
        if let Some(w) = self.waits.as_deref_mut() {
            w.operands(pc, insn, &mut self.pipe, &|r| cfg.value(r));
        }
        // rules exposed by back-to-back pairs, once per instruction (a bit per rule)
        let mut exposed = 0u128;
        let issue = self.pipe.issue(insn, &|r| cfg.value(r), &mut |r| {
            exposed |= 1u128 << r as u8
        });
        let mut bits = exposed;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            self.stats.rule_hits[k] += 1;
        }
        if let Some(r) = issue.stall_rule {
            self.stats.rule_cycles[r as usize] += issue.stall;
            if exposed & (1u128 << r as u8) == 0 {
                self.stats.rule_hits[r as usize] += 1;
            }
        }
        if let Some(r) = issue.base_rule {
            self.stats.charge(r, issue.base - 1);
        }
        self.cur.issue_at = issue.at;
        self.stats.cross_block += issue.stall - issue.block_stall;
        // Loop-register writes (pp. 4-30, 4-31): LC always replays; LT/LB replay while the
        // matching LC is non-zero (the value before this instruction).
        let w = insn.writes;
        if insn.slots()[0].op != Op::LoopSetup {
            for unit in 0..2 {
                let (lc, lt, lb) = if unit == 0 {
                    (Reg::Lc0, Reg::Lt0, Reg::Lb0)
                } else {
                    (Reg::Lc1, Reg::Lt1, Reg::Lb1)
                };
                if w.contains(lc) {
                    self.cur.replay.push(RuleId::LoopRegLc);
                }
                for r in [lt, lb] {
                    if w.contains(r) {
                        self.cur.replay.push(if regs.lc[unit] != 0 {
                            RuleId::LoopRegActive
                        } else {
                            RuleId::LoopRegIdle
                        });
                    }
                }
            }
        }
        for unit in 0..2 {
            self.cur.exit_units[unit] = pc == regs.lb[unit] && regs.lc[unit] == 1;
            self.cur.exit_one[unit] = regs.lt[unit] == regs.lb[unit];
        }
        self.pipe.now - start
    }

    /// A cache-control instruction on the line holding `addr` (PRM ch. 8, FLUSHINV, IFLUSH):
    /// the tags drop the line, so the next access misses as it does on a unit (the timing suite
    /// flushes before its cold benchmarks). FLUSH and PREFETCH leave the tags as they are (the
    /// model keeps no data and does not time the write-back or the prefetch). FLUSHINV of a
    /// line the tags hold costs D-FLUSHINV: added after the instruction in the model's own
    /// pricing (`pre`/`post`), else returned (the timed translator's interpreted instruction).
    pub fn cache_op(&mut self, slot: &crate::decode::Slot, addr: u32) -> u64 {
        let crate::decode::Syntax::Template(t) = slot.syntax else {
            return 0;
        };
        #[cfg_attr(not(feature = "timing-data"), allow(unused_mut))]
        let mut cost = 0;
        let own = addr;
        let addr = self.priced(addr);
        if let Some(w) = self.waits.as_deref_mut() {
            if t.starts_with("flushinv") || t.starts_with("iflush") {
                w.flushing(t.starts_with("iflush"), own, addr);
            }
        }
        if t.starts_with("flushinv") {
            #[cfg(feature = "timing-data")]
            {
                let held = self.dcache[0].present(addr) || self.dcache[1].present(addr);
                self.dcache[0].invalidate_line(addr);
                self.dcache[1].invalidate_line(addr);
                self.pipe.fills.retain(|f| f.line != addr >> 5);
                *self.fill_line = self.pipe.fills.last().map_or(u32::MAX, |f| f.line);
                if held {
                    cost += self.charge(RuleId::DataFlushInv);
                }
            }
        } else if t.starts_with("iflush") {
            #[cfg(feature = "timing-fetch")]
            {
                if let Some(k) = self.fetch.icache.slot_of(addr) {
                    self.fetch.gens[k] += 1;
                }
                self.fetch.icache.invalidate_line(addr);
            }
        }
        let _ = addr;
        if self.cur.active {
            self.cur.extra += cost;
            0
        } else {
            cost
        }
    }

    /// A data access the current instruction makes (in slot order).
    pub fn note_access(&mut self, addr: u32, width: u8, write: bool) {
        if self.cur.active && self.cur.accesses.len() < 64 {
            self.cur.accesses.push(Access { addr, width, write });
        }
    }

    /// After the instruction at `pc` executed with `outcome`. `regs` is the state after it.
    /// Returns the cycles to add after the instruction.
    pub fn post(&mut self, pc: u32, insn: &Insn, outcome: Outcome, regs: &Regs, mmu: &Mmu) -> u64 {
        let before = self.pipe.now;
        let taken = matches!(outcome, Outcome::Taken(_));
        let mut extra = 0u64;
        // Branches (p. 4-14): latencies are cycles added to the branch's own issue cycle.
        // SYSCFG.BPEN (bit 8, Table 3-7): the forms the BP predicts (Table 4-6) take the
        // measured BR-BP-* costs; the rest keep their static latency.
        let bp_on = regs.syscfg & 0x100 != 0;
        // A form the BP predicts that its table does not hold (BR-BP-TABLE) takes its static
        // cost when taken; the lookup learns it.
        #[cfg(feature = "timing-fetch")]
        let bp_on = bp_on && (!block::bp_form(insn) || self.bp_lookup(pc).0 || !taken);
        match insn.flow() {
            Flow::CondJump { bp, .. } => {
                let rule = match (bp_on, bp, taken) {
                    (_, false, false) => RuleId::CondNtOk,
                    (false, true, false) => RuleId::CondNtMiss,
                    (false, true, true) => RuleId::CondTOk,
                    (false, false, true) => RuleId::CondTMiss,
                    (true, true, false) => RuleId::BpCondNtBp,
                    (true, true, true) => RuleId::BpCondTBp,
                    (true, false, true) => RuleId::BpCondT,
                };
                extra += self.charge(rule);
            }
            Flow::Jump(t) | Flow::Call(t) if taken => {
                let rule = if matches!(t, Target::Reg(_) | Target::PcPlusReg(_)) {
                    RuleId::Indirect
                } else if !bp_on {
                    RuleId::Uncond
                } else if insn.len == 2 && matches!(insn.flow(), Flow::Jump(_)) {
                    RuleId::BpJumpS
                } else {
                    RuleId::BpJump
                };
                extra += self.charge(rule);
            }
            Flow::Return(r) if taken => {
                extra += self.charge(if r != Reg::Rets {
                    RuleId::Rtx
                } else if bp_on {
                    RuleId::BpRts
                } else {
                    RuleId::Rts
                });
            }
            Flow::LoopSetup { lc, .. } => {
                let unit = usize::from(lc & 1);
                self.pipe.first_loop[unit] = pipe::loop_setup_soff(&insn.slots()[0]);
                self.pipe.first_pass[unit] = true;
                extra += self.charge(RuleId::LoopSetup);
                if taken {
                    extra += self.charge(RuleId::LoopSkip);
                }
                #[cfg(feature = "timing-fetch")]
                {
                    self.fetch.buffered[unit] = None;
                }
            }
            _ => {}
        }
        match outcome {
            Outcome::LoopBack { unit } => {
                let u = usize::from(unit & 1);
                self.pipe.first_pass[u] = false;
                extra += self.charge(RuleId::LoopBack);
                if self.pipe.first_loop[u] {
                    self.pipe.first_loop[u] = false;
                    extra += self.charge(RuleId::LoopFirstSoff);
                }
                #[cfg(feature = "timing-fetch")]
                {
                    if self.fetch.since_top[u] < 4 {
                        self.fetch.buffered[u] = Some((regs.lt[u], regs.lb[u]));
                    }
                }
            }
            Outcome::Fall if self.cur.exit_units[1] || self.cur.exit_units[0] => {
                // The inner unit (0) ends first when the bottoms coincide.
                let u = if self.cur.exit_units[0] { 0 } else { 1 };
                extra += self.charge(match (self.pipe.first_pass[u], self.cur.exit_one[u]) {
                    (true, true) => RuleId::LoopExitFirstOne,
                    (true, false) => RuleId::LoopExitFirst,
                    _ => RuleId::LoopExit,
                });
                self.pipe.first_pass[u] = false;
            }
            _ => {}
        }
        let leader = !matches!(insn.flow(), Flow::Seq)
            || !matches!(outcome, Outcome::Fall)
            || self.cur.exit_units[0]
            || self.cur.exit_units[1];
        let replay = std::mem::take(&mut self.cur.replay);
        for r in &replay {
            extra += self.charge(*r);
            #[cfg(feature = "timing-fetch")]
            {
                self.fetch.buffered = [None; 2];
            }
        }
        self.cur.replay = replay;
        // SYSCFG.MPWEN (bit 9, Table 3-7): posted system MMR writes.
        self.cur.mpwen = regs.syscfg & 0x200 != 0;
        self.cur.mmr = false;
        extra += self.memory_cost(insn, mmu);
        let flush = std::mem::take(&mut self.cur.extra);
        extra += flush;
        self.pipe.delay(extra);
        if leader || self.cur.mmr {
            if self.cfg.block_mode {
                self.pipe.forget_hazards();
            }
            self.pipe.leader_at = self.pipe.now;
        }
        let cost = self.pipe.now - self.cur.start;
        self.stats.cycles += cost;
        self.stats.insns += 1;
        if let Some(w) = self.waits.as_deref_mut() {
            w.flush_wait(pc, flush);
            w.ran(pc, 1, cost);
            if let (Flow::Call(t) | Flow::Jump(t), Outcome::Taken(to)) = (insn.flow(), outcome) {
                if !matches!(t, Target::Reg(_) | Target::PcPlusReg(_)) {
                    w.called(pc, to);
                }
            }
        }
        self.cur.active = false;
        #[cfg(feature = "timing-fetch")]
        {
            self.fetch.after_cof = !matches!(outcome, Outcome::Fall);
            if self.fetch.after_cof {
                self.fetch.line = None;
            }
        }
        let next = pc.wrapping_add(u32::from(insn.len));
        self.next_pc = match outcome {
            Outcome::Fall => Some(next),
            _ => None,
        };
        let now = self.pipe.now;
        if let Some(p) = self.profile.as_mut() {
            p.instruction(pc, self.cur.new_block, cost, self.cur.start);
            if insn.reads.contains(Reg::Cycles) || insn.reads.contains(Reg::Cycles2) {
                p.cycles_read(pc, regs.cycles64());
            }
            match (insn.flow(), outcome) {
                (Flow::Call(_), Outcome::Taken(t)) => p.call(t, next, now),
                (Flow::Return(Reg::Rets), Outcome::Taken(_)) => p.ret(now),
                _ => {}
            }
        }
        #[cfg(not(feature = "timing-fetch"))]
        let _ = regs;
        now - before
    }

    /// Devices moved `bytes` in DDR since the last call, at machine time `now_ns`
    /// (`Cpu::note_ddr_dma`). Kept as a decayed sum with a 10 ms time constant: the emulator's
    /// DMA engines deliver in bursts (a whole block at once), the hardware spreads them.
    pub fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        const TAU_NS: u64 = 10_000_000;
        if !DDR_DMA {
            return;
        }
        let dt = self.ddr_dma_at.map_or(0, |t| now_ns.saturating_sub(t));
        self.ddr_dma_at = Some(now_ns);
        // avg <- avg * tau / (tau + dt) + bytes. Called before every turn of the core, so the
        // cases that need no division (nothing to decay, no time passed) skip it, and the
        // division is in `u64` while the product fits: the same value every way.
        let avg = self.ddr_dma_avg;
        let decayed = if avg == 0 || dt == 0 {
            avg
        } else if let Some(p) = avg.checked_mul(TAU_NS) {
            p / (TAU_NS + dt)
        } else {
            (u128::from(avg) * u128::from(TAU_NS) / u128::from(TAU_NS + dt)) as u64
        };
        self.ddr_dma_avg = decayed + bytes;
    }

    /// Whether [`Self::note_ddr_dma`] with no bytes has nothing to decay, now and until bytes are
    /// noted: then only the time of the last call is left of any number of them.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pub(crate) fn ddr_dma_quiet(&self) -> bool {
        self.ddr_dma_avg == 0
    }

    /// The DDR traffic of the paced DMA streams running now, bytes a microsecond
    /// (`Cpu::note_ddr_streams`): it adds to [`Self::note_ddr_dma`]'s average while it lasts.
    /// Set before each of the core's turns; not state.
    pub fn note_ddr_streams(&mut self, bytes_per_us: u64) {
        self.ddr_stream = bytes_per_us;
    }

    /// `rule` scaled by the DMA's DDR traffic against the measured full rate (DMA-DDR-FULL,
    /// bytes a microsecond): `rule` x min(1, rate / full), the rate the unpaced engines'
    /// average over 10 ms plus the paced streams' now. Nothing while DMA-DDR-FULL is unknown
    /// (0).
    #[cfg(any(feature = "timing-data", feature = "timing-fetch"))]
    fn contention(&mut self, rule: RuleId) -> u64 {
        let full = self.v(RuleId::DmaDdrFull);
        // bytes a microsecond over the 10 ms time constant
        let rate = self.ddr_dma_avg / 10_000 + self.ddr_stream;
        if full == 0 || rate == 0 {
            return 0;
        }
        let c = (self.v(rule) * rate.min(full)) / full;
        if c > 0 {
            self.stats.charge(rule, c);
        }
        c
    }

    /// DMA-SYSTEM: what DMA adds to a DDR line fill's latency ([`Self::contention`]).
    #[cfg(any(feature = "timing-data", feature = "timing-fetch"))]
    pub(crate) fn ddr_contention(&mut self) -> u64 {
        self.contention(RuleId::DmaSystem)
    }

    /// DMA-SYSTEM-LINE: what DMA adds to the time a DDR line fill holds the interface.
    #[cfg(feature = "timing-data")]
    fn ddr_contention_line(&mut self) -> u64 {
        self.contention(RuleId::DmaSystemLine)
    }

    /// DMA-SYSTEM-STORE: what DMA adds to a store's drain to DDR.
    #[cfg(feature = "timing-data")]
    fn ddr_contention_store(&mut self) -> u64 {
        self.contention(RuleId::DmaSystemStore)
    }

    /// The core takes an interrupt (between instructions): EVT-IRQ-ENTRY. Returns the cycles.
    pub fn interrupt_entry(&mut self) -> u64 {
        if self.cfg.block_mode {
            self.pipe.forget_hazards();
        }
        self.pipe.leader_at = self.pipe.now;
        let c = self.charge(RuleId::EventIrq);
        self.pipe.delay(c);
        self.stats.cycles += c;
        if let Some(w) = self.waits.as_deref_mut() {
            w.counts.entries += c;
        }
        self.next_pc = None;
        #[cfg(feature = "timing-fetch")]
        {
            self.fetch.line = None;
            self.fetch.after_cof = true;
        }
        c
    }

    /// The instruction at `pc` faulted (an exception before or during execution). Returns the
    /// cycles still to charge: one issue cycle when it never issued (a fetch or decode fault),
    /// plus EVT-ENTRY; its pending accesses are dropped. The cycles `pre` already returned for
    /// it count toward the totals here, as `post` would have counted them.
    pub fn exception(&mut self, pc: u32) -> u64 {
        let start = self.pipe.now;
        let issued = self.cur.active;
        let began = if issued { self.cur.start } else { start };
        let new_block = if issued {
            self.cur.new_block
        } else {
            self.next_pc != Some(pc)
        };
        if !issued {
            self.pipe.delay(1);
        }
        self.cur.active = false;
        self.cur.accesses.clear();
        self.cur.replay.clear();
        if self.cfg.block_mode {
            self.pipe.forget_hazards();
        }
        self.pipe.leader_at = self.pipe.now;
        let e = self.charge(RuleId::EventEntry);
        self.pipe.delay(e);
        self.next_pc = None;
        #[cfg(feature = "timing-fetch")]
        {
            self.fetch.line = None;
            self.fetch.after_cof = true;
        }
        let c = self.pipe.now - start;
        let total = self.pipe.now - began;
        self.stats.cycles += total;
        if let Some(p) = self.profile.as_mut() {
            p.instruction(pc, new_block, total, began);
        }
        if let Some(w) = self.waits.as_deref_mut() {
            w.ran(pc, 0, total);
            w.counts.uncounted += 1;
        }
        c
    }

    /// Memory and MMR costs of the accesses the instruction made (H-MMR-*, and with
    /// `timing-data` the D-* and MEM-* rules, with `timing-dma` the DMA-* rules).
    /// The timed translator's price of one data access (`translate::timed`): the memory side of
    /// [`Self::post`] for an access of the instruction at `pc` starting at the core's cycle
    /// `at` (the model's clock moves up to it: fills in flight, DDR rows and the write buffer
    /// are kept between accesses as in block mode), with SYSCFG.MPWEN as `mpwen`. The cycles
    /// the access adds.
    ///
    /// As `post` does, every access of one instruction is priced at the instruction's time,
    /// not after the earlier ones' costs: a later access of the same instruction (the same pc,
    /// at the `at` the earlier one left) takes the earlier one's time. So a second access to a
    /// line the first one missed waits for the whole fill, as in the model.
    #[allow(clippy::too_many_arguments)]
    pub fn access(
        &mut self,
        pc: u32,
        at: u64,
        addr: u32,
        width: u8,
        write: bool,
        mpwen: bool,
        mmu: &Mmu,
    ) -> u64 {
        let (base, sum) = self.begin_access(pc, at, mpwen);
        let mut extra = self.access_cost(Access { addr, width, write }, false, mmu);
        if let Some(d) = self.cur.load_data.take() {
            // The load's result is first needed `slack` cycles after its issue (the block's
            // static timeline; 1, at once, for a load not priced with one): the fill's latency
            // beyond that is a stall.
            let slack = self.slack.get(&pc).map_or(1, |&s| u64::from(s));
            let need = (base + sum + extra - 1).saturating_add(slack);
            let w = d.saturating_sub(need);
            self.stats.charge(RuleId::DataCacheMiss, w);
            extra += w;
        }
        self.end_access(pc, at, base, sum, extra);
        extra
    }

    /// The issue time of the access at `pc`, and what the instruction's accesses before it cost.
    #[inline]
    fn begin_access(&mut self, pc: u32, at: u64, mpwen: bool) -> (u64, u64) {
        let (apc, base, sum, end) = self.acc;
        let (base, sum) = if apc == pc && at == end {
            (base, sum)
        } else {
            (self.pipe.now.max(at), 0)
        };
        self.pipe.now = base;
        self.cur.issue_at = base;
        self.cur.mpwen = mpwen;
        self.cur.load_data = None;
        (base, sum)
    }

    #[inline]
    fn end_access(&mut self, pc: u32, at: u64, base: u64, sum: u64, extra: u64) {
        self.pipe.now = self.pipe.now.max(base + sum + extra);
        self.acc = (pc, base, sum + extra, at + extra);
        self.stats.cycles += extra;
        // A fill that ended before this instruction's time is no wait for a hit
        // (`data_access`): forget it, so the inline hit test need not call for its line. One
        // that ends inside the instruction still makes each later access of it wait, as
        // `post` prices every access at the instruction's time.
        self.pipe.fills.retain(|f| f.end() > base);
        *self.fill_line = self.pipe.fills.last().map_or(u32::MAX, |f| f.line);
    }

    /// The timed translator's estimate of a data access (`translate::timed`, without the data
    /// model): nothing in L1 or for an MMR (whose rules [`Self::access`] applies); for a
    /// data-cacheable page, EST-DATA-HIT or EST-DATA-MISS by the recent-line table
    /// ([`Self::line_table`], updated on a miss); else the region's read latency. Whole cycles and
    /// sixteenths of a cycle.
    pub fn estimate(&mut self, addr: u32, mmu: &Mmu) -> (u64, u64) {
        let (c, t, _) = self.estimate_line(addr, mmu);
        (c, t)
    }

    /// [`Self::estimate`], and for an access priced by the recent-line table its slot and what
    /// the slot held before it (a hit leaves the slot as it was; a miss takes it). The wait-loop
    /// fast-forward's witness notes it (`docs/wait-loops.md`, "Under timing").
    pub fn estimate_line(&mut self, addr: u32, mmu: &Mmu) -> (u64, u64, Option<(u32, u32)>) {
        match mem::region(addr) {
            Region::L1Data | Region::L1Inst | Region::CoreMmr | Region::SysMmr => (0, 0, None),
            r => match self.data_page(mmu, addr).0 {
                mem::DataProps::WriteBack | mem::DataProps::WriteThrough => {
                    let line = addr >> 5;
                    let k = (line as usize) & (LINES - 1);
                    let before = self.lines[k];
                    self.lines[k] = line;
                    if before != line {
                        if let Some(m) = self.line_map.as_ref() {
                            m.forget(before);
                        }
                    }
                    let (h, m) = self.est_data();
                    (
                        0,
                        if before == line { h } else { m },
                        Some((k as u32, before)),
                    )
                }
                _ => (
                    match r {
                        Region::L2 => self.v(RuleId::MemL2),
                        Region::Ddr => self.v(RuleId::MemDdr),
                        Region::Window => self.v(RuleId::MemWindow),
                        _ => 0,
                    },
                    0,
                    None,
                ),
            },
        }
    }

    /// The line the recent-line table's slot `slot` holds now (`u32::MAX` for none).
    pub fn line_at(&self, slot: u32) -> u32 {
        self.lines[slot as usize & (LINES - 1)]
    }

    /// EST-DATA-HIT and EST-DATA-MISS for this core, sixteenths of a cycle.
    pub fn est_data(&self) -> (u64, u64) {
        if self.cfg.slave {
            (self.v(RuleId::EstHitSlave), self.v(RuleId::EstMissSlave))
        } else {
            (self.v(RuleId::EstHit), self.v(RuleId::EstMiss))
        }
    }

    /// The recent-line table of [`Self::estimate`]: per slot (`line % LINE_SLOTS`), the 32-byte
    /// line last accessed there (`u32::MAX` for none). Valid while this model lives; translated
    /// code tests and updates it inline. Not state (a restore empties it).
    pub fn line_table(&mut self) -> *mut u32 {
        self.lines.as_mut_ptr()
    }

    pub(crate) fn line_map(&self) -> Option<&std::sync::Arc<crate::translate::map::Lines>> {
        self.line_map.as_ref()
    }

    pub(crate) fn set_line_map(&mut self, m: std::sync::Arc<crate::translate::map::Lines>) {
        self.line_map = Some(m);
    }

    /// A model that comes from elsewhere (a clone of a core's, whose table has gone its own way)
    /// has no line map until the translator attaches one, emptied.
    pub(crate) fn drop_line_map(&mut self) {
        self.line_map = None;
    }

    /// Before code that takes the table's slots without telling the line map (Cranelift's): it
    /// forgets every line the table holds.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pub(crate) fn forget_lines(&self) {
        if let Some(m) = self.line_map.as_ref() {
            self.lines.iter().for_each(|&l| m.forget(l));
        }
    }

    /// What the timed translator's inline hit test reads (valid while this model lives): the
    /// data caches' tags and dirty bits (`Tags::line`, `Tags::dirty`, set-major, two ways) and
    /// the line of the fill in flight.
    #[cfg(feature = "timing-data")]
    pub fn data_view(&self) -> DataView {
        DataView {
            tags: [self.dcache[0].line.as_ptr(), self.dcache[1].line.as_ptr()],
            dirty: [self.dcache[0].dirty.as_ptr(), self.dcache[1].dirty.as_ptr()],
            fill: &*self.fill_line,
        }
    }

    /// An instruction cache line fill for a miss at `addr`: sequential fills stream (measured,
    /// F-FETCH-L2, F-FETCH-DDR); a DDR fill of a line other than the one after the last fill
    /// starts a new stream and waits for its critical word (F-FETCH-DDR-JUMP, and
    /// MEM-DDR-PAGE in a new DDR row with `timing-data`).
    #[cfg(feature = "timing-fetch")]
    fn fetch_fill(&mut self, addr: u32) -> u64 {
        let line = addr >> 5;
        let next = self.fetch.stream.replace(line.wrapping_add(1));
        match mem::region(addr) {
            Region::L2 => self.charge(RuleId::FetchMissL2),
            Region::Ddr => {
                #[cfg(feature = "timing-data")]
                let row = self.ddr_row(addr);
                #[cfg(not(feature = "timing-data"))]
                let row = 0;
                let c = if next == Some(line) {
                    self.charge(RuleId::FetchMissDdr)
                } else {
                    self.charge(RuleId::FetchMissDdrJump) + row
                };
                c + self.ddr_contention()
            }
            _ => self.mem_latency(addr),
        }
    }

    /// The timed translator's price of fetching the code in `[start, end)` (a block, entered
    /// at `start`): the fetch side of [`Self::pre`] for its 64-bit lines in order, without the
    /// loop buffer and F-TRAILER. Misses fill the instruction cache. `slots[k]` gets the
    /// `gens` index that says whether the `k`th 32-byte line would fetch the same again (its
    /// cache slot, or the uncached count). The cycles it adds.
    #[cfg(feature = "timing-fetch")]
    pub fn fetch_range(&mut self, start: u32, end: u32, mmu: &Mmu, slots: &mut [u32]) -> u64 {
        use mem::Lookup;
        let uncached = self.fetch.gens.len() - 1 - BP_ROWS;
        let mut extra = 0;
        let mut last = None;
        for line in (start >> 3)..=(end.wrapping_sub(1) >> 3) {
            let addr = line << 3;
            let k = ((addr >> 5) - (start >> 5)) as usize;
            if mem::region(addr) == Region::L1Inst {
                extra += self.charge(RuleId::FetchL1);
            } else if self.inst_page(mmu, addr) {
                // One tag lookup per 32-byte line: the 64-bit lines after the first hit it.
                if last == Some(addr >> 5) {
                    continue;
                }
                last = Some(addr >> 5);
                let (r, slot) = self.fetch.icache.access_slot(addr, true, false);
                if let Some(s) = slots.get_mut(k) {
                    *s = slot as u32;
                }
                match r {
                    Lookup::Hit => {
                        self.stats.mem.icache_hits += 1;
                        extra += self.charge(RuleId::FetchCacheHit);
                    }
                    Lookup::Miss { .. } => {
                        self.stats.mem.icache_misses += 1;
                        self.stats.charge(RuleId::FetchCacheMiss, 0);
                        self.fetch.gens[slot] += 1;
                        extra += self.fetch_fill(addr);
                    }
                }
            } else {
                self.stats.mem.fetch_uncached += 1;
                self.stats.charge(RuleId::FetchUncached, 0);
                extra += self.mem_latency(addr);
                if let Some(s) = slots.get_mut(k) {
                    *s = uncached as u32;
                }
                self.fetch.gens[uncached] += 1;
            }
        }
        self.pipe.delay(extra);
        self.stats.cycles += extra;
        extra
    }

    /// The instruction cache's per-slot counts ([`FetchState`]'s `gens`): valid until the
    /// model is reset or replaced (the timed translator reads the address again at every
    /// entry).
    #[cfg(feature = "timing-fetch")]
    pub fn fetch_gens(&self) -> &[u64] {
        &self.fetch.gens
    }

    /// The branch predictor looks up the branch at `pc` (BR-BP-TABLE): whether its table
    /// holds it and predicts it, and the `fetch_gens` index of its row's count. A branch it
    /// does not hold is learned into an empty set of its row; with both sets held, every
    /// BR-BP-REPLACE'th such learn into the row replaces the set its LRU bit points to, and the
    /// others are dropped. A learned branch is predicted after BR-BP-CONFIRM more lookups.
    #[cfg(feature = "timing-fetch")]
    pub fn bp_lookup(&mut self, pc: u32) -> (bool, usize) {
        let g = self.bp_row(pc);
        let row = g + BP_ROWS - self.fetch.gens.len();
        let every = self.v(RuleId::BpReplace).clamp(1, 255);
        let confirm = self.v(RuleId::BpConfirm).min(255) as u8;
        let t = &mut self.fetch.bp;
        if let Some(k) = t.pc[row].iter().position(|&p| p == pc) {
            if t.seen[row][k] >= confirm {
                return (true, g);
            }
            t.seen[row][k] += 1;
            return (false, g);
        }
        let k = match t.pc[row].iter().position(|&p| p == BP_EMPTY) {
            Some(k) => k,
            None => {
                t.refused[row] += 1;
                if u64::from(t.refused[row]) < every {
                    return (false, g);
                }
                t.refused[row] = 0;
                usize::from(t.lru[row])
            }
        };
        t.pc[row][k] = pc;
        t.seen[row][k] = 0;
        t.lru[row] = (1 - k) as u8;
        self.fetch.gens[g] += 1;
        (false, g)
    }

    /// The `fetch_gens` index of the count of the BP table's row for the branch at `pc`
    /// (address bits 9:3), which moves whenever the row changes.
    #[cfg(feature = "timing-fetch")]
    pub fn bp_row(&self, pc: u32) -> usize {
        self.fetch.gens.len() - BP_ROWS + ((pc >> 3) as usize) % BP_ROWS
    }

    /// Whatever translated code noted of the BP table no longer holds (BPEN changed, so its
    /// lookups start or stop): every row's count moves.
    #[cfg(feature = "timing-fetch")]
    pub fn bp_moved(&mut self) {
        let n = self.fetch.gens.len();
        self.fetch.gens[n - BP_ROWS..]
            .iter_mut()
            .for_each(|g| *g += 1);
    }

    /// The branch predictor's table cleared (`BP_CFG.CLRBP`, p. 4-17).
    #[cfg(feature = "timing-fetch")]
    pub fn bp_clear(&mut self) {
        self.fetch.bp = BpTable::new();
        self.bp_moved();
    }

    /// Whatever the instruction cache held may now fetch differently (its cacheability
    /// changed): every set's count moves.
    #[cfg(feature = "timing-fetch")]
    pub fn fetch_changed(&mut self) {
        self.fetch.gens.iter_mut().for_each(|g| *g += 1);
    }

    fn memory_cost(&mut self, insn: &Insn, mmu: &Mmu) -> u64 {
        let accesses = std::mem::take(&mut self.cur.accesses);
        let mut extra = 0u64;
        // TESTSET's bus-locked access is all in B-TESTSET: the unit charges it the same in L1,
        // L2 and DDR (testset_l1, _l2, _ddr).
        let testset = insn
            .slots()
            .iter()
            .any(|s| s.timing == crate::decode::TimingClass::TestSet);
        for a in &accesses {
            extra += self.access_priced(*a, testset, mmu);
        }
        #[cfg(feature = "timing-data")]
        {
            let c = self.bank_collisions(insn, &accesses);
            extra += c;
            if let (Some(w), Some(a)) = (self.waits.as_deref_mut(), accesses.last()) {
                w.wait(
                    self.cur.pc,
                    a.addr,
                    waits::Charge::fixed(waits::Wait::Bank, c),
                );
            }
        }
        let loads = accesses.iter().any(|a| !a.write);
        // Loads complete in order: a load's data, from L1 or a line, comes no sooner than that
        // of a load before it still filling (the fills in flight).
        let before = self
            .pipe
            .fills
            .iter()
            .map(|f| f.data)
            .filter(|&d| d > self.pipe.now)
            .max();
        let data = match (self.cur.load_data.take(), before) {
            (Some(d), b) => Some(b.map_or(d, |b| b.max(d))),
            (None, b) if loads => b,
            _ => None,
        };
        if let Some(d) = data {
            // After the instruction's own delay: the fill was started at its time.
            #[cfg(feature = "timing-data")]
            if self.waits.is_some() {
                self.arrival_recorded(insn, d);
            }
            self.pipe.load_arrives(insn, d);
        }
        self.cur.accesses = accesses;
        self.cur.accesses.clear();
        extra
    }

    /// [`Self::access_cost`] of an access the program makes, at the address it is priced at.
    fn access_priced(&mut self, a: Access, testset: bool, mmu: &Mmu) -> u64 {
        let p = Access {
            addr: self.priced(a.addr),
            ..a
        };
        #[cfg(feature = "timing-data")]
        if self.waits.is_some() && !matches!(mem::region(p.addr), Region::CoreMmr | Region::SysMmr)
        {
            return self.access_recorded(self.cur.pc, a, p, testset, mmu);
        }
        self.access_cost(p, testset, mmu)
    }

    /// One access of [`Self::memory_cost`] (`testset`: the instruction is a TESTSET).
    fn access_cost(&mut self, a: Access, testset: bool, mmu: &Mmu) -> u64 {
        let mut extra = 0u64;
        {
            match mem::region(a.addr) {
                Region::CoreMmr => {
                    self.cur.mmr = true;
                    if (0x1fc0_3000..0x1fc0_3100).contains(&a.addr) {
                        extra += self.charge(RuleId::MmrCoreTimer);
                    }
                    if a.write {
                        self.pipe.mmr_write = Some(self.cur.issue_at);
                    } else {
                        self.stats.mem.mmr_core_reads += 1;
                        extra += self.charge(RuleId::MmrCoreRead);
                        if let Some(w) = self.pipe.mmr_write {
                            let need = w + 1 + self.v(RuleId::MmrCoreOrder);
                            let s = need.saturating_sub(self.cur.issue_at);
                            if w + 1 == self.cur.issue_at || s > 0 {
                                self.stats.charge(RuleId::MmrCoreOrder, s);
                            }
                            extra += s;
                        }
                    }
                }
                Region::SysMmr => extra += self.sys_mmr_cost(a.addr, a.write),
                _ => {
                    #[cfg(feature = "timing-data")]
                    if !testset {
                        extra += self.data_access(a, mmu);
                    }
                    #[cfg(not(feature = "timing-data"))]
                    let _ = (testset, mmu);
                }
            }
        }
        extra
    }

    /// What an access to a system MMR adds ([`Self::access_cost`]).
    #[inline]
    fn sys_mmr_cost(&mut self, addr: u32, write: bool) -> u64 {
        self.cur.mmr = true;
        if !write {
            self.stats.mem.mmr_sys_reads += 1;
            return self.charge(if (0x2000_4000..0x2000_5000).contains(&addr) {
                RuleId::MmrSecRead
            } else {
                RuleId::MmrSysRead
            });
        }
        self.stats.mem.mmr_sys_writes += 1;
        self.pipe.mmr_write = Some(self.cur.issue_at);
        if !self.cur.mpwen {
            return self.charge(RuleId::MmrSysWriteWait);
        }
        let dma = (0x2007_c000..0x2008_e000).contains(&addr)
            || (0x200a_0000..0x200a_4000).contains(&addr);
        let extra = self.charge(if dma {
            RuleId::MmrDmaWrite
        } else {
            RuleId::MmrSysWrite
        });
        self.pipe.last_mmr_write = Some((self.pipe.now + extra).saturating_sub(1));
        extra
    }

    /// [`Self::access`] of a word of a system MMR (`mem::Region::SysMmr`).
    #[inline]
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pub(crate) fn access_sys_mmr(
        &mut self,
        pc: u32,
        at: u64,
        addr: u32,
        write: bool,
        mpwen: bool,
    ) -> u64 {
        let (base, sum) = self.begin_access(pc, at, mpwen);
        let extra = self.sys_mmr_cost(addr, write);
        self.end_access(pc, at, base, sum, extra);
        extra
    }

    /// The read latency of a memory region (MEM-* rules).
    #[cfg(any(feature = "timing-data", feature = "timing-fetch"))]
    fn mem_latency(&mut self, addr: u32) -> u64 {
        match mem::region(addr) {
            Region::L2 => self.charge(RuleId::MemL2),
            Region::Ddr => self.charge(RuleId::MemDdr) + self.ddr_contention(),
            Region::Window => self.charge(RuleId::MemWindow),
            _ => 0,
        }
    }

    #[cfg(feature = "timing-data")]
    fn data_access(&mut self, a: Access, mmu: &Mmu) -> u64 {
        use mem::{DataProps, Lookup};
        let mut extra = 0;
        if mem::region(a.addr) == Region::L1Data {
            extra += self.charge(RuleId::DataL1);
            if a.width > 1 && (a.addr & 7) + u32::from(a.width) > 8 {
                self.stats.mem.crossed += 1;
                extra += self.charge(RuleId::Crossed);
            }
            #[cfg(feature = "timing-dma")]
            {
                extra += self.dma_wait(a.addr);
            }
            return extra;
        }
        let (props, block) = self.data_page(mmu, a.addr);
        match (props, block) {
            (DataProps::WriteBack | DataProps::WriteThrough, Some(b)) => {
                let wb = props == DataProps::WriteBack;
                // A read miss always fills; a write miss fills only in write-back mode (p. 7-42).
                let allocate = !a.write || wb;
                let r = self.dcache[b].access(a.addr, allocate, a.write && wb);
                match r {
                    Lookup::Hit => {
                        self.stats.mem.dcache_hits += 1;
                        extra += self.charge(RuleId::DataCacheHit);
                        // A load from a line still filling waits for its beat (the burst wraps
                        // from the critical word); a store merges into the Fill buffer (p. 7-42).
                        if !a.write {
                            let line = a.addr >> 5;
                            if let Some(f) = self.pipe.fills.iter().find(|f| f.line == line) {
                                let w = f.arrival(a.addr).saturating_sub(self.pipe.now + extra);
                                self.stats.charge(RuleId::MemBeat, w);
                                extra += w;
                            }
                        }
                    }
                    Lookup::Miss { victim_dirty } => {
                        self.stats.mem.dcache_misses += 1;
                        // The dirty victim goes to the Victim buffer before the fill starts.
                        if victim_dirty {
                            self.stats.mem.dcache_victims += 1;
                            extra += self.charge(RuleId::Victim);
                        }
                        if allocate {
                            extra += self.line_fill(a, self.pipe.now + extra);
                        }
                    }
                }
                if a.write && !wb {
                    extra += self.store_cost(a.addr, self.pipe.now + extra);
                }
            }
            _ => {
                if a.write {
                    extra += self.store_cost(a.addr, self.pipe.now + extra);
                } else {
                    self.stats.mem.sys_loads += 1;
                    self.stats.charge(RuleId::SysLoad, 0);
                    extra += self.mem_latency(a.addr);
                }
            }
        }
        extra
    }

    /// A cache line fill for the miss `a` at cycle `t`: it takes a Fill buffer entry (waiting
    /// for the oldest fill to complete when all D-FILL-BUFFERS hold one), starts when the
    /// region's interface is free (MEM-L2-LINE, MEM-DDR-LINE) and delivers the critical word
    /// MEM-L2-FILL or MEM-DDR-FILL later (a new DDR row and DMA contention add to that), the
    /// other beats MEM-L2-BEAT or MEM-BURST-BEAT apart. The core goes on: a load's result
    /// waits for the critical word (`Pending::load_data`). Returns the wait for an entry.
    #[cfg(feature = "timing-data")]
    fn line_fill(&mut self, a: Access, t: u64) -> u64 {
        self.stats.charge(RuleId::DataCacheMiss, 0);
        self.pipe.fills.retain(|f| f.end() > t);
        let mut wait = 0;
        let n = self.v(RuleId::FillBuffers).max(1) as usize;
        while self.pipe.fills.len() >= n {
            let k = (0..self.pipe.fills.len())
                .min_by_key(|&k| self.pipe.fills[k].end())
                .unwrap_or(0);
            let done = self.pipe.fills.remove(k).end();
            wait = wait.max(done.saturating_sub(t));
        }
        if wait > 0 {
            self.stats.charge(RuleId::FillBuffers, wait);
        }
        let t = t + wait;
        let (bus, lat, line, beat) = match mem::region(a.addr) {
            Region::Ddr => {
                // A new row holds the interface longer too (load_ddr_page, MEM-DDR-PAGE).
                let row = self.ddr_row(a.addr);
                (
                    1,
                    self.charge(RuleId::MemDdrFill) + row + self.ddr_contention(),
                    self.v(RuleId::MemDdrLine) + row + self.ddr_contention_line(),
                    self.v(RuleId::MemBeat),
                )
            }
            Region::L2 => (
                0,
                self.charge(RuleId::MemL2Fill),
                self.v(RuleId::MemL2Line),
                self.v(RuleId::MemL2Beat),
            ),
            _ => (0, self.mem_latency(a.addr), 0, 0),
        };
        let start = t.max(self.pipe.bus_free[bus]);
        self.pipe.bus_free[bus] = start + line;
        let f = pipe::Fill {
            line: a.addr >> 5,
            data: start + lat,
            beat,
            crit: ((a.addr >> 3) & 3) as u8,
        };
        self.pipe.fills.push(f);
        *self.fill_line = f.line;
        if !a.write {
            let d = f.arrival(a.addr);
            self.cur.load_data = Some(self.cur.load_data.map_or(d, |x| x.max(d)));
        }
        wait
    }

    /// A store to system memory at cycle `t`, through the Read/Write buffer
    /// (D-WRITE-BUFFER): a store to a word the newest entry holds overwrites it there until
    /// the entry starts to drain (the PMU's "pending store buffer overwritten", p. 9-31); a store to the other word of its 8-byte block
    /// gathers into it when it was taken at most D-WRITE-WINDOW-DDR or -L2 cycles before (a
    /// further word into a DDR entry adds D-WRITE-GATHER to its drain); else the store takes a
    /// new entry, which drains after the one before it and when the region's interface is free
    /// (line fills and drains take turns on it), D-WRITE-L2 or D-WRITE-DDR long; with every
    /// entry taken it waits for the oldest. Returns the wait.
    #[cfg(feature = "timing-data")]
    fn store_cost(&mut self, addr: u32, t: u64) -> u64 {
        self.stats.mem.sys_stores += 1;
        let block = addr >> 3;
        let word = 1u8 << ((addr >> 2) & 1);
        let ddr = mem::region(addr) != Region::L2;
        let gather = if ddr { self.v(RuleId::WriteGather) } else { 0 };
        if let Some(e) = self.pipe.wbuf.last_mut() {
            if e.block == block {
                // A word the entry holds is overwritten in it until it drains; another word
                // gathers within the window and lengthens the drain.
                if e.words & word != 0 && t <= e.start {
                    return 0;
                }
                if t <= e.open {
                    if e.words & word == 0 {
                        e.words |= word;
                        e.end += gather;
                    }
                    return 0;
                }
            }
        }
        self.pipe.wbuf.retain(|e| e.end > t);
        let mut wait = 0;
        let n = self.v(RuleId::WriteBuffer).max(1) as usize;
        if self.pipe.wbuf.len() >= n {
            let k = self.pipe.wbuf.len() - n;
            wait = self.pipe.wbuf[k].end.saturating_sub(t);
            self.pipe.wbuf.drain(..=k);
            self.stats.charge(RuleId::WriteBuffer, wait);
        }
        let t = t + wait;
        let drain = if ddr {
            self.charge(RuleId::WriteDdr) + self.ddr_contention_store()
        } else {
            self.charge(RuleId::WriteL2)
        };
        // The entry drains after the one before it, through the interface line fills use.
        let bus = usize::from(mem::region(addr) == Region::Ddr);
        let start = self
            .pipe
            .wbuf
            .last()
            .map_or(t + 1, |e| e.end.max(t + 1))
            .max(self.pipe.bus_free[bus]);
        let window = self.v(if ddr {
            RuleId::WriteWindowDdr
        } else {
            RuleId::WriteWindowL2
        });
        self.pipe.wbuf.push(pipe::WriteEntry {
            block,
            words: word,
            open: t + window,
            start,
            end: start + drain,
        });
        self.pipe.bus_free[bus] = start + drain;
        wait
    }

    /// MEM-DDR-PAGE: a DDR line fill outside the 2 KB row of the last one.
    #[cfg(feature = "timing-data")]
    fn ddr_row(&mut self, addr: u32) -> u64 {
        if mem::region(addr) != Region::Ddr {
            return 0;
        }
        let row = addr >> 11;
        if self.pipe.ddr_row.replace(row) == Some(row) {
            0
        } else {
            self.charge(RuleId::DdrPage)
        }
    }

    /// D-SUBBANK: the two loads of a multi-issue instruction collide when they select the same
    /// L1 sub-bank (p. 7-33); the loser retries the next cycle. Stores reach L1 later through
    /// the store port (p. 7-35) and are not counted as simultaneous.
    #[cfg(feature = "timing-data")]
    fn bank_collisions(&mut self, insn: &Insn, accesses: &[Access]) -> u64 {
        if !insn.bundle {
            return 0;
        }
        let loads: Vec<u32> = accesses
            .iter()
            .filter(|a| !a.write)
            .filter_map(|a| mem::sub_bank(self.priced(a.addr)))
            .collect();
        let mut extra = 0;
        for i in 0..loads.len() {
            for j in i + 1..loads.len() {
                if loads[i] == loads[j] {
                    self.stats.mem.subbank_collisions += 1;
                    extra += self.charge(RuleId::SubBank);
                }
            }
        }
        extra
    }

    /// Instruction fetch cost of the instruction at `pc` (F-* rules): one 64-bit fetch per new
    /// line; L1 SRAM and cache hits are free; misses and uncached fetches pay the region's read
    /// latency; the loop buffer covers short loop bodies.
    #[cfg(feature = "timing-fetch")]
    fn fetch_cost(&mut self, pc: u32, insn: &Insn, regs: &Regs, mmu: &Mmu) -> u64 {
        use mem::Lookup;
        for u in 0..2 {
            if pc == regs.lt[u] {
                self.fetch.since_top[u] = 0;
            } else {
                self.fetch.since_top[u] = self.fetch.since_top[u].saturating_add(1);
            }
        }
        let first = pc >> 3;
        let last = pc.wrapping_add(u32::from(insn.len) - 1) >> 3;
        let mut extra = 0;
        if self.fetch.after_cof && last != first {
            extra += self.charge(RuleId::FetchTrailer);
        }
        let in_buffer = (0..2).any(|u| {
            regs.lc[u] != 0 && self.fetch.buffered[u].is_some_and(|(t, b)| pc >= t && pc <= b)
        });
        for line in first..=last {
            if self.fetch.line == Some(line) {
                continue;
            }
            self.fetch.line = Some(line);
            if in_buffer {
                self.stats.charge(RuleId::LoopBuffer, 0);
                continue;
            }
            let addr = self.priced(line << 3);
            if mem::region(addr) == Region::L1Inst {
                extra += self.charge(RuleId::FetchL1);
            } else if self.inst_page(mmu, addr) {
                match self.fetch.icache.access_slot(addr, true, false) {
                    (Lookup::Hit, _) => {
                        self.stats.mem.icache_hits += 1;
                        extra += self.charge(RuleId::FetchCacheHit);
                    }
                    (Lookup::Miss { .. }, k) => {
                        self.stats.mem.icache_misses += 1;
                        self.fetch.gens[k] += 1;
                        self.stats.charge(RuleId::FetchCacheMiss, 0);
                        extra += self.fetch_fill(addr);
                    }
                }
            } else {
                self.stats.mem.fetch_uncached += 1;
                self.stats.charge(RuleId::FetchUncached, 0);
                extra += self.mem_latency(addr);
            }
        }
        extra
    }

    /// The rule values [`waits::Recorder`] compares other memories by.
    #[cfg(any(feature = "timing-data", feature = "timing-fetch"))]
    fn wait_values(&self) -> waits::Values {
        waits::Values {
            l2_fill: self.v(RuleId::MemL2Fill),
            l2_beat: self.v(RuleId::MemL2Beat),
            l2_read: self.v(RuleId::MemL2),
            l2_drain: self.v(RuleId::WriteL2),
            l2_fetch: self.v(RuleId::FetchMissL2),
            ddr_fill: self.v(RuleId::MemDdrFill),
            ddr_read: self.v(RuleId::MemDdr),
            ddr_drain: self.v(RuleId::WriteDdr),
            ddr_fetch: self.v(RuleId::FetchMissDdr),
            ddr_fetch_jump: self.v(RuleId::FetchMissDdrJump),
        }
    }

    /// [`Self::fetch_cost`], telling the recorder what was fetched and what it waited for.
    #[cfg(feature = "timing-fetch")]
    fn fetch_recorded(&mut self, pc: u32, insn: &Insn, regs: &Regs, mmu: &Mmu) -> u64 {
        let Some(mut w) = self.waits.take() else {
            return 0;
        };
        let v = self.wait_values();
        let (first, last) = (pc >> 3, pc.wrapping_add(u32::from(insn.len) - 1) >> 3);
        // What each new 64-bit group finds, before the fetch changes it: its address, the one
        // it is priced at, and for a line the cache lacks what it will push out.
        let mut new = [None; 2];
        for (n, line) in new.iter_mut().zip(first..=last) {
            if self.fetch.line == Some(line) {
                continue;
            }
            let own = line << 3;
            let addr = self.priced(own);
            let cached = mem::region(addr) != Region::L1Inst && self.inst_page(mmu, addr);
            let missing = cached && !self.fetch.icache.present(addr);
            let victim = if missing {
                self.fetch.icache.victim(addr)
            } else {
                None
            };
            *n = Some((own, addr, cached, missing, victim));
        }
        let m = &self.stats.mem;
        let (misses, uncached, hits) = (m.icache_misses, m.fetch_uncached, m.icache_hits);
        let buffered = self.stats.rule_hits[RuleId::LoopBuffer as usize];
        let c = self.fetch_cost(pc, insn, regs, mmu);
        let m = &self.stats.mem;
        let misses = m.icache_misses - misses;
        let looked = misses + (m.icache_hits - hits);
        let uncached = m.fetch_uncached - uncached;
        let from_buffer = self.stats.rule_hits[RuleId::LoopBuffer as usize] > buffered;
        let mut blame = None;
        let mut before = None;
        for (own, addr, cached, missing, victim) in new.into_iter().flatten() {
            if from_buffer {
                continue;
            }
            let id = w.id_of(own);
            w.fetched(own, id, waits::near(own) && waits::near(addr), &v);
            let mut by = None;
            if cached && looked > 0 {
                // The second group of one line finds what the first brought.
                let missing = missing && before != Some(addr >> 5);
                before = Some(addr >> 5);
                let words = 3u8 << ((addr >> 2) & 7);
                by = w.cached(true, addr >> 5, id, words, missing, victim);
                if missing {
                    w.missed(pc, id);
                }
            }
            if (missing || !cached) && blame.is_none() {
                blame = Some((id, by));
            }
        }
        if c > 0 {
            let (id, by) = blame.unwrap_or_else(|| (w.id_of(pc), None));
            let l2 = misses * v.l2_fetch + uncached * v.l2_read;
            w.fetch_wait(pc, id, by, waits::Charge::new(waits::Wait::Fetch, c, l2));
        }
        self.waits = Some(w);
        c
    }

    /// [`Self::access_cost`] of the access `a` by the code at `pc`, priced as `p`, telling the
    /// recorder what it was and what it waited for. Not for memory-mapped registers.
    #[cfg(feature = "timing-data")]
    fn access_recorded(&mut self, pc: u32, a: Access, p: Access, testset: bool, mmu: &Mmu) -> u64 {
        use mem::DataProps;
        use waits::{Charge, Wait};
        let Some(mut w) = self.waits.take() else {
            return 0;
        };
        let v = self.wait_values();
        let id = w.accessed(pc, a.addr, a.width, a.write);
        let l1 = mem::region(p.addr) == Region::L1Data;
        if waits::near(a.addr) && waits::near(p.addr) {
            let block = mem::dcache_block(mmu, a.addr);
            w.demoted_data(block, a.addr, id, a.write, &v);
        }
        // What the access will find in the cache.
        let mut looked = None;
        if !l1 && !testset {
            if let (props @ (DataProps::WriteBack | DataProps::WriteThrough), Some(b)) =
                self.data_page(mmu, p.addr)
            {
                let missing = !self.dcache[b].present(p.addr);
                if !missing || !a.write || props == DataProps::WriteBack {
                    let victim = if missing {
                        self.dcache[b].victim(p.addr)
                    } else {
                        None
                    };
                    looked = Some((missing, victim));
                }
            }
        }
        const SPLIT: [(RuleId, Wait); 6] = [
            (RuleId::FillBuffers, Wait::Busy),
            (RuleId::MemBeat, Wait::Load),
            (RuleId::WriteBuffer, Wait::Store),
            (RuleId::Victim, Wait::Busy),
            (RuleId::Crossed, Wait::Split),
            (RuleId::DmaCollision, Wait::Dma),
        ];
        let before = SPLIT.map(|(r, _)| self.stats.rule_cycles[r as usize]);
        let now = self.pipe.now;
        let extra = self.access_cost(p, testset, mmu);
        let mut by = None;
        if let Some((missing, victim)) = looked {
            let lines = if (mmu.dctl >> 2) & 3 == 3 { 1024 } else { 512 };
            w.data_cache(lines);
            let from = (p.addr >> 2) & 7;
            let n = (((p.addr & 3) + u32::from(a.width.max(1)) - 1) / 4).min(7 - from);
            let words = (((1u16 << (n + 1)) - 1) << from) as u8;
            by = w.cached(false, p.addr >> 5, id, words, missing, victim);
            if missing {
                w.missed(pc, id);
            }
        }
        let mut rest = extra;
        for (k, (r, kind)) in SPLIT.into_iter().enumerate() {
            let c = self.stats.rule_cycles[r as usize] - before[k];
            rest -= c;
            let charge = match kind {
                Wait::Split | Wait::Dma => Charge::fixed(kind, c),
                Wait::Load => Charge::new(kind, c, w.beat_in_l2(p.addr, now, &v)),
                Wait::Store => Charge::new(kind, c, c * v.l2_drain / v.ddr_drain.max(1)),
                _ => Charge::new(kind, c, c * v.l2_fill / v.ddr_fill.max(1)),
            };
            w.wait(pc, a.addr, charge);
        }
        // What is left is the read latency of an uncached access.
        w.wait(pc, a.addr, Charge::new(Wait::Uncached, rest, v.l2_read));
        if looked.is_some_and(|l| l.0) {
            w.fill(p.addr, id, pc, by, now);
        }
        self.waits = Some(w);
        extra
    }

    /// [`Self::rom_access`] for the recorder.
    #[cfg(feature = "timing-data")]
    fn rom_access_recorded(&mut self, a: Access, mmu: &Mmu) {
        let pc = self.waits.as_deref().map_or(0, waits::Recorder::caller);
        let p = Access {
            addr: self.priced(a.addr),
            ..a
        };
        let e = if matches!(mem::region(p.addr), Region::CoreMmr | Region::SysMmr) {
            self.data_access(p, mmu)
        } else {
            self.access_recorded(pc, a, p, false, mmu)
        };
        self.pipe.now += e;
        if let Some(d) = self.cur.load_data.take() {
            let now = self.pipe.now;
            if d > now {
                let v = self.wait_values();
                if let Some(w) = self.waits.as_deref_mut() {
                    w.rom_load(a.addr, p.addr >> 5, now, d, &v);
                }
                self.pipe.now = d;
            }
        }
    }

    /// Tell the recorder that the values `insn` loads arrive at cycle `data`, and which line
    /// on its way holds them up (before [`PipeState::load_arrives`]).
    #[cfg(feature = "timing-data")]
    fn arrival_recorded(&mut self, insn: &Insn, data: u64) {
        let v = self.wait_values();
        // A line's critical word, or another beat of it the load asked for.
        let line = self
            .pipe
            .fills
            .iter()
            .rev()
            .find(|f| f.data == data)
            .or_else(|| {
                self.pipe
                    .fills
                    .iter()
                    .rev()
                    .find(|f| (f.data..=f.end()).contains(&data))
            })
            .map(|f| f.line);
        if let (Some(w), Some(line)) = (self.waits.as_deref_mut(), line) {
            w.arrives(insn, &self.pipe, line, data, &v);
        }
    }

    /// Report a DMA access to L1 (`timing-dma`): the sub-bank holding `addr` is busy for
    /// DMA-L1-READ or DMA-L1-WRITE cycles from model cycle `at`. The board supplies these from
    /// its DMA engines, converting its timeline to this core's cycles (not wired yet; see
    /// `docs/timing_model.md`).
    #[cfg(feature = "timing-dma")]
    pub fn dma_access(&mut self, addr: u32, write: bool, at: u64) {
        let Some(bank) = mem::sub_bank(addr) else {
            return;
        };
        let len = self.v(if write {
            RuleId::DmaWrite
        } else {
            RuleId::DmaRead
        });
        let now = self.pipe.now;
        self.dma.retain(|h| h.end > now);
        if self.dma.len() < 256 {
            self.dma.push(DmaHold {
                bank,
                start: at,
                end: at + len,
            });
        }
    }

    /// The model's clock (the cycle the next instruction may issue at), for the board's DMA
    /// reports.
    pub fn now(&self) -> u64 {
        self.pipe.now
    }

    #[cfg(feature = "timing-dma")]
    fn dma_wait(&mut self, addr: u32) -> u64 {
        let Some(bank) = mem::sub_bank(addr) else {
            return 0;
        };
        let t = self.cur.issue_at;
        let mut wait = 0u64;
        for h in &self.dma {
            if h.bank == bank && h.start <= t && h.end > t {
                // The core loses unless the DMA has waited past DMA-FAIRNESS (p. 7-8); with the
                // fairness delay unknown (0), the DMA always wins.
                wait = wait.max(h.end - t);
            }
        }
        if wait == 0 {
            return 0;
        }
        self.stats.mem.dma_collisions += 1;
        let per = self.v(RuleId::DmaCollision);
        self.stats.charge(RuleId::DmaCollision, wait * per);
        wait * per
    }

    /// Serialize the configuration, pipeline state, counters and (per compiled feature) the
    /// cache tags and DMA holds. The profile is observation and is not included.
    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"BFTM6")?;
        w.put_u8(features_mask())?;
        self.cfg.write_to(w)?;
        let p = &self.pipe;
        w.put_u64(p.now)?;
        for r in &p.ready {
            match r.at {
                None => w.put_u8(0xff)?,
                Some(at) => {
                    w.put_u8(r.kind)?;
                    w.put_u64(at)?;
                }
            }
        }
        w.put_u8(u8::from(p.first_loop[0]) | u8::from(p.first_loop[1]) << 1)?;
        put_opt(w, p.mmr_write)?;
        put_opt(w, p.last_store)?;
        put_opt(w, p.last_mmr_write)?;
        w.put_u8(u8::from(p.first_pass[0]) | u8::from(p.first_pass[1]) << 1)?;
        w.put_u8(p.fills.len() as u8)?;
        for f in &p.fills {
            w.put_u32(f.line)?;
            w.put_u64(f.data)?;
            w.put_u64(f.beat)?;
            w.put_u8(f.crit)?;
        }
        w.put_u64(p.bus_free[0])?;
        w.put_u64(p.bus_free[1])?;
        put_opt(w, p.ddr_row.map(u64::from))?;
        w.put_u8(p.wbuf.len() as u8)?;
        for e in &p.wbuf {
            // The words held ride in the block's top bits (a block is address bits 31:3).
            w.put_u32(e.block | u32::from(e.words) << 29)?;
            w.put_u64(e.open)?;
            w.put_u64(e.start)?;
            w.put_u64(e.end)?;
        }
        w.put_u64(self.ddr_dma_avg)?;
        put_opt(w, self.ddr_dma_at)?;
        w.put_u64(p.leader_at)?;
        w.put_u64(self.stats.cross_block)?;
        put_opt(w, self.next_pc.map(u64::from))?;
        let s = &self.stats;
        w.put_u64(s.cycles)?;
        w.put_u64(s.insns)?;
        for k in 0..RuleId::COUNT {
            w.put_u64(s.rule_cycles[k])?;
            w.put_u64(s.rule_hits[k])?;
        }
        let m = &s.mem;
        for v in [
            m.icache_hits,
            m.icache_misses,
            m.fetch_uncached,
            m.dcache_hits,
            m.dcache_misses,
            m.dcache_victims,
            m.sys_loads,
            m.sys_stores,
            m.subbank_collisions,
            m.crossed,
            m.dma_collisions,
            m.mmr_core_reads,
            m.mmr_sys_reads,
            m.mmr_sys_writes,
        ] {
            w.put_u64(v)?;
        }
        #[cfg(feature = "timing-fetch")]
        {
            let f = &self.fetch;
            f.icache.write_to(w)?;
            put_opt(w, f.line.map(u64::from))?;
            for b in f.buffered {
                put_opt(w, b.map(|(t, b)| u64::from(t) << 32 | u64::from(b)))?;
            }
            w.put_u32(f.since_top[0])?;
            w.put_u32(f.since_top[1])?;
            w.put_u8(u8::from(f.after_cof))?;
            put_opt(w, f.stream.map(u64::from))?;
            for k in 0..BP_ROWS {
                w.put_u32(f.bp.pc[k][0])?;
                w.put_u32(f.bp.pc[k][1])?;
                w.put_u8(f.bp.seen[k][0])?;
                w.put_u8(f.bp.seen[k][1])?;
                w.put_u8(f.bp.lru[k])?;
                w.put_u8(f.bp.refused[k])?;
            }
        }
        #[cfg(feature = "timing-data")]
        {
            self.dcache[0].write_to(w)?;
            self.dcache[1].write_to(w)?;
        }
        #[cfg(feature = "timing-dma")]
        {
            w.put_u32(self.dma.len() as u32)?;
            for h in &self.dma {
                w.put_u32(h.bank)?;
                w.put_u64(h.start)?;
                w.put_u64(h.end)?;
            }
        }
        Ok(())
    }

    /// The inverse of [`TimingModel::write_to`]; the profile switch and which core it
    /// prices are kept from `self`.
    pub fn read_from(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        // A cache of the CPLBs, which the restore changes; the line table starts empty.
        *self.page_memo = PageMemo::default();
        self.lines.iter_mut().for_each(|l| *l = u32::MAX);
        self.line_map = None;
        r.expect_tag(b"BFTM6", "cpu-bf timing")?;
        let mask = r.get_u8()?;
        if mask != features_mask() {
            return Err(invalid(format!(
                "timing snapshot written with features {mask:#x}, this build has {:#x}",
                features_mask()
            )));
        }
        let mut cfg = TimingConfig::read_from(r)?;
        // Which core this is belongs to the machine; the snapshot does not say it.
        cfg.slave = self.cfg.slave;
        let prof = self.profile.is_some();
        let slack = std::mem::take(&mut self.slack);
        let (waits, assume) = (self.waits.take(), self.assume.take());
        *self = TimingModel::new(cfg);
        self.set_profiling(prof);
        self.slack = slack;
        (self.waits, self.assume) = (waits, assume);
        let p = &mut self.pipe;
        p.now = r.get_u64()?;
        for k in 0..p.ready.len() {
            let t = r.get_u8()?;
            p.ready[k] = if t == 0xff {
                pipe::Ready::default()
            } else {
                pipe::Ready {
                    at: Some(r.get_u64()?),
                    kind: t,
                }
            };
        }
        let fl = r.get_u8()?;
        p.first_loop = [fl & 1 != 0, fl & 2 != 0];
        p.mmr_write = get_opt(r)?;
        p.last_store = get_opt(r)?;
        p.last_mmr_write = get_opt(r)?;
        let fp = r.get_u8()?;
        p.first_pass = [fp & 1 != 0, fp & 2 != 0];
        let n = r.get_u8()?;
        p.fills.clear();
        for _ in 0..n {
            p.fills.push(pipe::Fill {
                line: r.get_u32()?,
                data: r.get_u64()?,
                beat: r.get_u64()?,
                crit: r.get_u8()?,
            });
        }
        p.bus_free = [r.get_u64()?, r.get_u64()?];
        *self.fill_line = p.fills.last().map_or(u32::MAX, |f| f.line);
        p.ddr_row = get_opt(r)?.map(|v| v as u32);
        let n = r.get_u8()?;
        p.wbuf.clear();
        for _ in 0..n {
            let b = r.get_u32()?;
            p.wbuf.push(pipe::WriteEntry {
                block: b & 0x1fff_ffff,
                words: (b >> 29) as u8,
                open: r.get_u64()?,
                start: r.get_u64()?,
                end: r.get_u64()?,
            });
        }
        self.ddr_dma_avg = r.get_u64()?;
        self.ddr_dma_at = get_opt(r)?;
        if !DDR_DMA {
            (self.ddr_dma_avg, self.ddr_dma_at) = (0, None);
        }
        self.pipe.leader_at = r.get_u64()?;
        let cross = r.get_u64()?;
        self.next_pc = get_opt(r)?.map(|v| v as u32);
        let s = &mut self.stats;
        s.cycles = r.get_u64()?;
        s.insns = r.get_u64()?;
        for k in 0..RuleId::COUNT {
            s.rule_cycles[k] = r.get_u64()?;
            s.rule_hits[k] = r.get_u64()?;
        }
        let m = &mut s.mem;
        for v in [
            &mut m.icache_hits,
            &mut m.icache_misses,
            &mut m.fetch_uncached,
            &mut m.dcache_hits,
            &mut m.dcache_misses,
            &mut m.dcache_victims,
            &mut m.sys_loads,
            &mut m.sys_stores,
            &mut m.subbank_collisions,
            &mut m.crossed,
            &mut m.dma_collisions,
            &mut m.mmr_core_reads,
            &mut m.mmr_sys_reads,
            &mut m.mmr_sys_writes,
        ] {
            *v = r.get_u64()?;
        }
        self.stats.cross_block = cross;
        #[cfg(feature = "timing-fetch")]
        {
            let f = &mut self.fetch;
            f.icache.read_into(r)?;
            f.gens.iter_mut().for_each(|g| *g += 1);
            f.line = get_opt(r)?.map(|v| v as u32);
            for b in f.buffered.iter_mut() {
                *b = get_opt(r)?.map(|v| ((v >> 32) as u32, v as u32));
            }
            f.since_top = [r.get_u32()?, r.get_u32()?];
            f.after_cof = r.get_u8()? != 0;
            f.stream = get_opt(r)?.map(|v| v as u32);
            for k in 0..BP_ROWS {
                f.bp.pc[k] = [r.get_u32()?, r.get_u32()?];
                f.bp.seen[k] = [r.get_u8()?, r.get_u8()?];
                f.bp.lru[k] = r.get_u8()? & 1;
                f.bp.refused[k] = r.get_u8()?;
            }
        }
        #[cfg(feature = "timing-data")]
        {
            self.dcache[0].read_into(r)?;
            self.dcache[1].read_into(r)?;
        }
        #[cfg(feature = "timing-dma")]
        {
            let n = r.get_u32()? as usize;
            if n > 256 {
                return Err(invalid("timing snapshot: too many DMA holds"));
            }
            for _ in 0..n {
                self.dma.push(DmaHold {
                    bank: r.get_u32()?,
                    start: r.get_u64()?,
                    end: r.get_u64()?,
                });
            }
        }
        Ok(())
    }
}

fn put_opt(w: &mut dyn Write, v: Option<u64>) -> std::io::Result<()> {
    match v {
        None => w.put_u8(0),
        Some(v) => {
            w.put_u8(1)?;
            w.put_u64(v)
        }
    }
}

fn get_opt(r: &mut dyn Read) -> std::io::Result<Option<u64>> {
    Ok(if r.get_u8()? != 0 {
        Some(r.get_u64()?)
    } else {
        None
    })
}
