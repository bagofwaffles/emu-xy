//! The data shared between translated code and the Rust side: the run context ([`Ctx`]), the
//! translation-cache entries the JIT code reads ([`TableEntry`], [`Cell`]) and the exit and
//! status codes. Everything here is `#[repr(C)]` so that the IR emitter can address fields by
//! `offset_of!`.

use std::sync::atomic::{AtomicI64, AtomicU32, AtomicUsize, Ordering};

use cpu_api::Bus;

use super::Translator;
use crate::decode::Insn;

/// Block function exit codes (the `i64` a translated block returns to the dispatcher).
pub const EXIT_OK: i64 = 0;
/// Not enough budget for the block at its entry: nothing executed, `regs.pc` is its start.
pub const EXIT_BUDGET: i64 = 1;
/// An instruction that may have changed the event or mode state completed; `regs.pc` is the
/// next instruction. The dispatcher re-runs its per-instruction checks.
pub const EXIT_EVENT: i64 = 2;
/// An exception is recorded in `Translator::exc`; `regs.pc` is as the interpreter leaves it.
pub const EXIT_EXC: i64 = 3;
/// `IDLE` executed; `regs.pc` is the next instruction.
pub const EXIT_IDLE: i64 = 4;
/// `EMUEXCPT` executed (the halt reason is `Translator::halt`); `regs.pc` is the next one.
pub const EXIT_HALT: i64 = 5;
/// The soft budget is used up (`ctx.budget <= ctx.over`) and the block's last instruction was a
/// stop point of the turn-end rule (`Budget::overrun`); `regs.pc` is the next instruction.
pub const EXIT_STOP: i64 = 6;
/// The pinned tier only ([`super::pin::p_rom`]): the `Rom` slot's service ran in the
/// run and the dispatcher's loop would have ended the run at the budget (`Served::End`).
pub const EXIT_ROM_END: i64 = 7;
/// The pinned tier only: the `Rom` slot's service ran in the run (or could not) and the run
/// ends with `Exit::Breakpoint` at `regs.pc` (`Served::No`).
pub const EXIT_ROM_BKPT: i64 = 8;

/// Helper status codes (the high word of a load result, or a store's/slow call's return).
pub const ST_OK: i64 = 0;
/// Complete the instruction, then leave the block with [`EXIT_EVENT`] (an MMR access polled
/// the interrupt lines, or a store hit translated code).
pub const ST_EXIT: i64 = 1;
/// The access raised an exception (recorded); leave the block with [`EXIT_EXC`].
pub const ST_EXC: i64 = 2;
/// Slow path only: the instruction branched; `regs.pc` holds the target.
pub const ST_BRANCH: i64 = 3;
/// Slow path only: `IDLE`.
pub const ST_IDLE: i64 = 4;
/// Slow path only: the core halts.
pub const ST_HALT: i64 = 5;
/// A bit, ORed with the others of the instruction: an MMR access completed and the machine
/// does not ask the quantum to end there (`Bus::yield_requested` false, the CPLB memo and RAM
/// windows unchanged). The helper has done what the dispatcher's visit after the access would
/// (`mmr_seen` taken, `turn_end` restored); translated code continues unless the soft budget is
/// used up or an event is pending (`Cec::pending`), and when it leaves it stores
/// [`STOP_MMR`] to `ctx.stop`.
pub const ST_MMR: i64 = 8;

/// `ctx.stop` after an exit following an [`ST_MMR`] access: the dispatcher sets `turn_end`
/// and `mmr_seen` again, as an exit straight after the access (`ST_EXIT`) leaves them.
pub const STOP_MMR: i64 = 2;

/// Direct-mapped lookup table entries: 2^14 of them, 16 bytes each.
pub const TABLE_BITS: u32 = 14;
pub const TABLE_MASK: u32 = (1 << TABLE_BITS) - 1;

/// The run context. Written by the dispatcher before entering translated code, read and
/// updated by the translated code and the helpers.
///
/// A chain of blocks carries the remaining budget, CCEN, the map and the arena in registers
/// (the block arguments, `jit.rs`): `budget` and `map` here are current only at an exit
/// and from just before a helper call to just after it (`docs/translator.md`, "Chain state").
#[repr(C)]
pub struct Ctx {
    /// Instructions the current `run` may still execute after the current point: the
    /// dispatcher's remaining budget at entry; stored by translated code at every exit and,
    /// before a helper call, as the budget before the calling instruction.
    pub budget: i64,
    /// The turn-end rule's cap: `budget <= over` means the soft budget is used up, so a stop
    /// point ends the chain (`EXIT_STOP`). 0 for an exact budget.
    pub over: i64,
    /// Set by translated code when it leaves through an event exit after a stop point (the
    /// dispatcher clears it before each entry); [`STOP_MMR`] after an MMR access.
    pub stop: i64,
    /// `budget` when the dispatcher entered translated code: the instructions executed since
    /// are `run_budget - budget` (at an exit; before a helper call, those before the calling
    /// instruction).
    pub run_budget: i64,
    /// The chaining cell whose target was not yet translated (0 when none): the dispatcher
    /// links it to the block it finds or compiles for `regs.pc`.
    pub miss_cell: usize,
    /// An exception translated code detected itself (a misaligned branch target): the EXCAUSE
    /// code (0 when none) and the instruction's address.
    pub exc_code: u32,
    pub exc_pc: u32,
    /// The translator (helpers reach the interpreter core, the cache and the bus through it).
    pub tr: *mut Translator,
    /// The bus of the current `run` call.
    pub bus: *mut dyn Bus,
    /// The page-flag map of the current mode (`map.rs`): the address of its byte for page 0.
    pub map: usize,
    /// The dispatcher's instruction count in the current `run` when it entered translated
    /// code: a helper reports `run_n + run_budget - budget` as the run's progress for device
    /// time (`Bus::elapse`; [`Ctx::progress`]).
    pub run_n: u64,
    /// The host address of guest address 0 (`bus::GuestArena`, `RamView::arena`) for this
    /// run: translated code accesses a page its map certifies at `arena + addr`.
    pub arena: usize,
    /// The dispatcher's soft budget for the current `run` (`n >= soft` at a stop point ends
    /// the turn): an MMR access whose instruction reaches it returns `ST_EXIT`.
    pub soft: u64,
    /// The register file translated code was entered with (reloaded after a helper call).
    pub regs: *mut cpu_api::Regs,
    /// `SYSCFG.CCEN` (0 or 1) at entry: constant through a chain, since a write of SYSCFG is
    /// event-sensitive and leaves it (reloaded after a helper call).
    pub ccen: i64,
    /// Translated code's spill slots: a memory helper's slow path stores here the values its
    /// instruction still needs after the call that live in no register (the status of the
    /// instruction's earlier accesses, UNLINK's new FP) and loads them back after it, so none
    /// is live across the call (`emit::Emitter::carry`). Meaningless between calls.
    pub spill: [i64; 2],
    /// The pinned tier's next entry after a ROM service in the run ([`super::pin::p_rom`]):
    /// written by the call-out just before it returns 0, read by the code right after.
    pub pin_next: u64,
    /// The budget's unit for one cycle: 1, or `timed::UNIT` with the timed translator, whose
    /// budget counts cycles and instructions together (`timed.rs`).
    pub unit: i64,
    /// SYSCFG.BPEN (0 or 1) at entry, constant through a chain as CCEN is: the timed
    /// translator's exit costs depend on it.
    pub bp: i64,
    /// 1 while the code entered keeps CYCLES in `Regs` current (Cranelift), 0 while it leaves
    /// CYCLES to the dispatcher (the pinned tier): where a helper's timed access costs go
    /// besides the budget (`Translator::drain_timed`).
    pub cyc_live: i64,
    /// The address of the timing model's instruction-cache set counts (`TimingModel::fetch_gens`)
    /// for the timed translator's fetch check (`timed::FetchCheck`), set at every entry.
    pub icgen: usize,
    /// The timing model's data caches for the timed translator's inline hit test
    /// (`TimingModel::data_view`, `map::T`): tags and dirty bits of blocks A and B, and the
    /// address of the line of the fill in flight; set at every entry.
    pub dtags: [usize; 2],
    pub ddirty: [usize; 2],
    pub dfill: usize,
    /// The pinned tier's value scratch (x0-x4, x30) across a timed access's pricing call
    /// (`pin::emit`'s `tag_test`).
    pub pin_save: [u64; 6],
    /// The timed translator: the static cost of the instruction calling a memory helper, so
    /// the model prices its accesses at the end of its issue (`Interp::timed_own`).
    pub own: u64,
    /// The timing model's recent-line table (`TimingModel::line_table`), set at every entry.
    pub ltab: usize,
    /// The map the pinned tier's code reads in the mode in force (`Map::pin_table`): the line map
    /// (`map::Lines`) under the timed translator's estimate, else the page map. Set with
    /// [`Self::map`].
    pub pin_map: usize,
    /// The line map (`Map::lines_base`), and EST-DATA-HIT and EST-DATA-MISS as budget units
    /// (`timed::TICK` a sixteenth): the pinned tier's cold path (`pin::PinTier::line_stub`).
    pub lines: usize,
    pub est: [i64; 2],
    /// The turns pinned code may begin itself where the running one ends (`Cpu::run_turns`; 0:
    /// it leaves there, as in a single run), and one turn's cycles ([`Self::turn_step`]). A
    /// helper whose access ends the run of turns clears it.
    pub turns: u64,
    /// The core runs ahead (`Cpu::run_ahead`): a turn that ends at the hard budget ends the run.
    pub ahead: u64,
    pub turn_step: u64,
    /// A turn ends [`Self::turn_step`] cycles after the place where the one before it stopped, and
    /// [`Self::turns`] and [`Self::turns_used`] count cycles (`Turns::from_stop`; also a run
    /// ahead's turns of one cycle).
    pub from_stop: u64,
    /// What it did with them since the entry: the turns gone by, those it began, and those that
    /// ran past their end: how many, by how many cycles in all, and the most (`pin::turn_stub`).
    pub turns_used: u64,
    pub turns_begun: u64,
    pub late: [u64; 3],
    /// Pinned code may call the `Rom` slot's routines that only compute itself
    /// (`Cpu::set_pure_services`): 0, or 1 and the calls it has made since the entry.
    pub pure: u64,
}

impl Ctx {
    /// The run's progress before the instruction calling a helper (`budget` as translated code
    /// stored it before the call).
    pub fn progress(&self) -> u64 {
        let (a, b) = (
            self.run_budget.div_euclid(self.unit),
            self.budget.div_euclid(self.unit),
        );
        self.run_n + (a - b).max(0) as u64
    }
}

/// A chaining cell: the entry address of a translated successor, 0 until linked.
#[repr(C)]
pub struct Cell {
    pub func: AtomicUsize,
    /// The successor's address.
    pub target: u32,
    /// The owning block's id and the cell's index in it.
    pub owner: u32,
    pub index: u32,
    pub _pad: u32,
}

impl Cell {
    pub fn new(target: u32, owner: u32, index: u32) -> Cell {
        Cell {
            func: AtomicUsize::new(0),
            target,
            owner,
            index,
            _pad: 0,
        }
    }
}

/// A direct-mapped table entry for dynamic targets: the block's start and its entry address.
#[repr(C)]
pub struct TableEntry {
    pub pc: AtomicU32,
    pub _pad: u32,
    pub func: AtomicUsize,
}

impl TableEntry {
    pub const fn empty() -> TableEntry {
        TableEntry {
            pc: AtomicU32::new(0),
            _pad: 0,
            func: AtomicUsize::new(0),
        }
    }

    pub fn clear(&self) {
        self.func.store(0, Ordering::Relaxed);
        self.pc.store(0, Ordering::Relaxed);
    }

    pub fn set(&self, pc: u32, func: usize) {
        self.pc.store(pc, Ordering::Relaxed);
        self.func.store(func, Ordering::Relaxed);
    }
}

/// One instruction of a block as discovery left it.
#[derive(Clone, Copy, Hash)]
pub struct Decoded {
    pub pc: u32,
    pub next: u32,
    pub insn: Insn,
    /// Executed by the interpreter's `exec_insn` through the slow-path helper.
    pub slow: bool,
    /// A multi-issue bundle compiled natively: the plans of slots 1 and 2 (slot 0's is the
    /// block's plan for the instruction); the emitter runs the three with the register snapshot.
    pub par: Option<[super::plan::Plan; 2]>,
    /// After it the dispatcher must re-run its event and mode checks (`EXIT_EVENT`).
    pub event: bool,
    /// A static stop point of the turn-end rule (`plan::terminates` on a slot).
    pub term: bool,
}

/// A translated block.
pub struct BlockData {
    pub id: u32,
    pub start: u32,
    /// One past the last byte of the last instruction.
    pub end: u32,
    /// The bottom of the loop its last instruction may skip (`plan::Skip`): the block was
    /// compiled for the length of the instruction there.
    pub skips: Option<u32>,
    /// The timed translator's costs (`timed.rs`), computed at discovery.
    pub charge: Option<Box<crate::timing::Timeline>>,
    /// The timed translator's fetch check (`timed::FetchCheck`), for code the instruction cache
    /// may hold.
    pub fetch: Option<Box<super::timed::FetchCheck>>,
    pub insns: Vec<Decoded>,
    /// Compiled in supervisor mode (the fetch permission check at translation time).
    pub sup: bool,
    /// A one-instruction block for budget tails: never in the table; its cells link only to
    /// other singles.
    pub single: bool,
    /// Ends at a known loop bottom: the loop logic is compiled at its end.
    pub bottom: bool,
    /// Starts strictly inside another full block of the same mode (diagnostics only: set
    /// when `EMU_XY_STATS` is on).
    pub mid: bool,
    /// The compiled code; 0 while the block is in the interpreted tier (not compiled yet: never
    /// in the table, never linked to, run by `Translator::run_tier0` from `insns`).
    pub func: usize,
    /// The plans, kept until the block is compiled.
    pub plans: Vec<super::plan::Plan>,
    /// Dispatches while in the interpreted tier.
    pub runs: u32,
    pub cells: Box<[Cell]>,
    /// Execution counter, decremented by the compiled code's prologue when stats are on (its
    /// own allocation, so the address in the code survives the block moving to the graveyard).
    pub heat: Box<AtomicI64>,
    /// The counter's start value (executions = `heat0 - heat`).
    pub heat0: i64,
    /// Host code bytes of the current compiled version (diagnostics).
    pub code_bytes: u32,
    /// Cells of other blocks linked to this one: (block id, cell index).
    pub incoming: Vec<(u32, u32)>,
    /// The wait-loop fast-forward at this block's start as an anchor (`translate/wait.rs`):
    /// a steady trip's proof that a later run may check again, and the back-off before the
    /// next witness (first dispatches of a run to let pass, failures in a row, the last trip
    /// length seen here). Not state.
    pub(crate) wl_proof: Option<Box<crate::waitloop::Proof>>,
    pub(crate) wl_wait: u32,
    pub(crate) wl_fails: u8,
    pub(crate) wl_hint: u16,
    /// The pinned tier was offered the block (it holds it, or its emitter refused it): it is not
    /// offered again.
    pub pin_tried: bool,
}

impl BlockData {
    /// The guest code the block was made from, as `[start, end)` ranges: its instructions, and
    /// the first parcel of the bottom of a loop it may skip. A write to any of it drops the
    /// block.
    pub fn extents(&self) -> impl Iterator<Item = (u32, u32)> {
        let bottom = self.skips.map(|b| (b, b.wrapping_add(2)));
        std::iter::once((self.start, self.end)).chain(bottom)
    }
}
