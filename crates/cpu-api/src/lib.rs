// unsafe only to declare `RamWindow::new`, whose caller vouches for the pointer.
#![deny(unsafe_code)]
//! `cpu-api`: the interface between a Blackfin+ core implementation and the rest of the emulator.
//!
//! Everything a core shares with the board, the bus, the devices and the trace writers is here, and
//! nothing else: the trait [`Cpu`], the bus the core performs every memory access through
//! ([`Bus`]), the architectural register file ([`Regs`]), exceptions ([`Exception`], [`ExcCause`]),
//! interrupt lines ([`Ivg`]), the cycle budget ([`Budget`]), the exit reasons ([`Exit`]) and the
//! hook types ([`Hooks`]).
//!
//! Rules:
//! - The core performs every load, store and fetch through [`Bus`]; the bus decides L1, L2, DDR,
//!   MMR, ROM, flash window or fault. Cache and CPLB state live in the core.
//! - The accurate and fast tiers implement the same trait and must produce identical
//!   architectural traces for identical inputs; only [`Cpu::cycles`] may differ, by the amount the
//!   timing model documents.
//! - Nothing here reads wall-clock time or depends on thread scheduling (`CONTRIBUTING.md`,
//!   Determinism).
//!
//! `docs/interfaces.md` explains the contracts for the other crates.

pub mod bus;
pub mod dcache;
pub mod exc;
pub mod hooks;
pub mod irq;
pub mod null;
pub mod regs;
pub mod snap;
pub mod step;
pub mod trap;
pub mod watch;

pub use bus::{Bus, BusFault, IrqLines, MmrWord, RamWindow, Width};
pub use dcache::{CachedBus, DcacheAnswer, DcacheMode, DcacheModes, DcacheOp};
pub use exc::{ExcCause, Exception};
pub use hooks::{
    AccessKind, Hooks, MemAccess, MemHook, MmrEvent, MmrHook, PcHook, RegsHook, RepeatHook,
};
pub use irq::Ivg;
pub use regs::Regs;
pub use step::{OwnRam, StepAction, StepController, StepInfo, StepKind};
pub use trap::{PureService, Quad, ServiceOutcome, TrapService, TrapSlot, Traps};
pub use watch::{WatchHit, WatchRange, Watches};

use std::io::{Read, Write};

/// How much a call to [`Cpu::run`] may execute. Both limits apply; the first one reached ends
/// the call with [`Exit::Budget`]. `u64::MAX` means "no limit" for that field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Core cycles, at the core's own clock. A core may overrun by at most one instruction,
    /// or by up to `overrun` instructions under the turn-end rule below.
    pub cycles: u64,
    /// Instructions. Tests that need exact inter-core ordering use a budget of one instruction
    /// exactly. Never overrun.
    pub instructions: u64,
    /// The turn-end rule's cap, in instructions (0, the default, is the exact
    /// budget). Once `cycles` is used up the core goes on until it has executed a *stop
    /// point* or `overrun` more instructions, whichever is first; `instructions` still bounds
    /// the run. A stop point is a property of the executed instruction stream only, never of
    /// how a tier happens to hold the code: an instruction that changes control flow or is
    /// event-sensitive (`cpu-bf` `plan::terminates`), a hardware loop-back taken, an MMR
    /// access, a delivered exception. A core with a timing model (cycles not instructions)
    /// ignores it.
    pub overrun: u64,
}

impl Budget {
    /// A cycle budget with no instruction limit.
    pub const fn cycles(cycles: u64) -> Self {
        Budget {
            cycles,
            instructions: u64::MAX,
            overrun: 0,
        }
    }

    /// An instruction budget with no cycle limit.
    pub const fn instructions(instructions: u64) -> Self {
        Budget {
            cycles: u64::MAX,
            instructions,
            overrun: 0,
        }
    }

    /// This budget with the turn-end rule's cap set to `overrun` instructions.
    pub const fn with_overrun(self, overrun: u64) -> Self {
        Budget { overrun, ..self }
    }

    /// Exactly one instruction.
    pub const ONE_INSTRUCTION: Budget = Budget::instructions(1);
}

/// The turns a core may run in one [`Cpu::run_turns`]: a first one with its own [`Budget`],
/// then up to `left` more, each ending `step` cycles after the one before it. The machine gives
/// them when nothing it does between two turns could have an effect (`docs/interfaces.md`,
/// "Turns run together"); the core keeps the count, so that the run ends where separate turns
/// would have left it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turns {
    /// From one turn's end to the next one's: the core's cycles, and ns.
    pub step: u64,
    pub step_ns: u64,
    /// Each turn ends `step` cycles after the place where the one before it has stopped, not after
    /// its end: a machine whose clock goes on from there.
    pub from_stop: bool,
    /// The turns that may still follow the running one; with [`Self::from_stop`] the cycles by
    /// which the last turn may end later than the running one.
    pub left: u64,
    /// Where the running turn ends (its cycle budget), in cycles from the start of the run.
    pub end: u64,
    /// The machine's time at the running turn's start.
    pub start_ns: u64,
    /// The turns begun after the first.
    pub begun: u64,
    /// The turns before the running one that ran past their end (the turn-end rule), the cycles
    /// they did in all, and the most in one.
    pub overruns: u64,
    pub overrun_cycles: u64,
    pub overrun_max: u64,
}

impl Turns {
    /// The running turn ended `n` cycles into the run (`n >= end`): go on with the next turn that
    /// has a cycle left at `n` (the turns before it, which the core overran whole, do not run).
    /// `false`, and nothing changed, when there is none: the run ends.
    pub fn next(&mut self, n: u64) -> bool {
        let late = n.saturating_sub(self.end);
        let used = if self.from_stop {
            late + self.step
        } else {
            late.checked_div(self.step).map_or(u64::MAX, |k| k + 1)
        };
        if used > self.left {
            return false;
        }
        self.advance(used, 1);
        if late > 0 {
            self.overran(1, late, late);
        }
        true
    }

    /// Go on by `used` turns (cycles with [`Self::from_stop`]), `begun` of which ran or run now.
    pub fn advance(&mut self, used: u64, begun: u64) {
        self.left -= used;
        self.end += if self.from_stop {
            used
        } else {
            used * self.step
        };
        self.start_ns += used * self.step_ns;
        self.begun += begun;
    }

    /// Count `turns` that ran past their end by `cycles` in all and `most` at the most.
    pub fn overran(&mut self, turns: u64, cycles: u64, most: u64) {
        self.overruns += turns;
        self.overrun_cycles += cycles;
        self.overrun_max = self.overrun_max.max(most);
    }
}

/// The entries of [`Ahead::cuts`].
pub const AHEAD_CUTS: usize = 8;

/// Where a core stopped that ran ahead of the others ([`Cpu::run_ahead`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ahead {
    /// The cycles it ran.
    pub used: u64,
    /// The cycles up to the last stop point of the turn-end rule it passed ([`Budget::overrun`]):
    /// a turn whose budget ends there or before is over.
    pub stop: u64,
    /// The ends of blocks of code after that, in order, that are no stop points: a turn ends there
    /// that has used up its overrun too. One that ended at none of them goes on from `used`.
    pub cuts: [Option<u64>; AHEAD_CUTS],
    /// [`Exit::Budget`] where it stopped by itself; otherwise how the turn that comes to `used`
    /// ends.
    pub exit: Exit,
}

/// Why the core stopped executing before its budget, or that it did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The budget was consumed; nothing else happened.
    Budget,
    /// The core executed `IDLE` and is waiting for an interrupt. The board skips time to the next
    /// scheduled event; the core's cycle counter follows through
    /// [`Cpu::advance_idle`].
    Idle,
    /// The core will not execute again until reset.
    Halt(HaltReason),
    /// A breakpoint at this address was reached (the instruction has not executed).
    Breakpoint(u32),
    /// The core raised an exception it could not deliver (no handler state, or the board asked
    /// faults to stop the run). The core state is as the PRM describes after the exception is
    /// registered: `SEQSTAT.EXCAUSE` set, `RETX` holding the return address.
    Fault(Exception),
}

/// Why a core halted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaltReason {
    /// A scripted core reached the end of its script.
    ScriptEnd,
    /// A double fault: an exception inside an exception, NMI or reset handler. The PRM (Hardware
    /// Errors and Exception Handling, "Exceptions While Executing an Exception Handler") sets
    /// `EXCAUSE` to 0x25 and has the core fetch the same instruction until reset.
    DoubleFault,
    /// The core entered emulation mode (`EMUEXCPT` or an emulation event) and no debugger is
    /// attached.
    Emulation,
}

/// Behaviours of the silicon a run turns on or off ([`Cpu::set_strict`]): `self_nest` off by
/// default so that a run without it is what it was before it existed, `imask_unmaskable` on, a
/// unit's reading. Configuration, not state: kept across `reset`, in no snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strict {
    /// SYSCFG.SNEN is obeyed: an interrupt at the level being serviced is taken once RETI is
    /// saved (PRM "Self-Nesting of Core Interrupts", p. 4-43). Off: SNEN is stored and ignored.
    pub self_nest: bool,
    /// `IMASK` read through its MMR (`0x1FC02104`) has bits 4:0 set: they are read-only and always
    /// set (PRM Table 4-30, p. 4-77, `UNMASKABLE`), as a unit reads them. The register itself,
    /// what `CLI` saves and what `STI` and an MMR write store, is unchanged. Off: the MMR reads the
    /// register as stored (the reference-compatible reading).
    pub imask_unmaskable: bool,
}

impl Default for Strict {
    /// `self_nest` off, `imask_unmaskable` on.
    fn default() -> Self {
        Strict {
            self_nest: false,
            imask_unmaskable: true,
        }
    }
}

/// A Blackfin+ core as the board sees it. Implemented by `cpu-bf` (both tiers) and the scripted
/// [`null::NullCpu`].
///
/// Determinism: an implementation must be a pure function of its initial state, the values the
/// bus returns and the `raise`/`lower` calls it receives, in that order. It may not read
/// wall-clock time or any other source outside those.
pub trait Cpu {
    /// Reset the core and start at `entry`. Architectural state is as the PRM gives it after
    /// reset: supervisor mode with `IPEND = 0x02` (Operating Modes and States, "Reset State"),
    /// `IMASK` clear, loop registers clear.
    fn reset(&mut self, entry: u32);

    /// Execute until the budget is consumed or something else ends the run. Returns the cycles
    /// consumed at the core's clock (including an overrun of at most one instruction) and why
    /// the call ended. The core samples [`Bus::poll_irq`] at entry and after every MMR access at
    /// least; a core may sample more often.
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit);

    /// [`Cpu::run`] for `budget`, then on through the `turns` as separate calls would, while
    /// [`Bus::turns_over`] stays false: the core asks it before it begins another turn. For each
    /// turn it begins the core does what the machine does before a turn ([`Cpu::note_ddr_dma`]
    /// with no bytes at `Turns::start_ns`) and what it does itself at the start of a
    /// [`Cpu::run`] (the interrupt lines sampled). On return `turns` says which turn the run ended in;
    /// any number of them is right, the machine runs the rest. The default runs the first alone.
    fn run_turns(&mut self, bus: &mut dyn Bus, budget: Budget, turns: &mut Turns) -> (u64, Exit) {
        let _ = turns;
        self.run(bus, budget)
    }

    /// Whether [`Cpu::run_turns`] may run more than its first turn as the core stands now: the
    /// machine does not work out what it could lend otherwise. The default is false.
    fn joins_turns(&self) -> bool {
        false
    }

    /// Whether [`Cpu::run_ahead`] may run anything: nothing outside the core looks at it between two
    /// instructions (a debugger's trap, a hook). No core of a machine runs ahead beside one that
    /// says no. The default is false.
    fn leads(&self) -> bool {
        false
    }

    /// Run up to `cycles` ahead of the machine's time, within the core and its RAM: the core stops
    /// before the first instruction that needs anything else (a device, a service of the boot
    /// ROM), or at the first stop point `cycles` or more on. Its next [`Cpu::run`] goes on from
    /// there. The stop points on the way are reported as `overrun` has them, so that the caller can
    /// tell which turn the core stands in, wherever the turns end (`docs/interfaces.md`, "A core
    /// that runs ahead"). With `turns` the caller knows where they end up to `cycles`: the first at
    /// `Turns::end`, and each `Turns::step` after the one before; `overrun` is their cap then.
    /// `None`, with nothing run: it cannot now. The default never can.
    fn run_ahead(
        &mut self,
        bus: &mut dyn Bus,
        cycles: u64,
        overrun: u64,
        turns: Option<Turns>,
    ) -> Option<Ahead> {
        let _ = (bus, cycles, overrun, turns);
        None
    }

    /// Whether every turn of this core only passes time until another core acts on what it waits
    /// for (the boot ROM's receive with nothing received): such a turn uses its budget up
    /// exactly, reaches no device and reads no interrupt line. The default is false.
    fn parked(&self) -> bool {
        false
    }

    /// Do at once what `turns` turns of a [`Cpu::parked`] core did, `cycles` in all, the first one
    /// starting at `start_ns` and each `step_ns` after the one before it. The core was parked
    /// through all of them; what it waits for may have come since, in the turn after them.
    fn skip_parked(&mut self, turns: u64, cycles: u64, start_ns: u64, step_ns: u64) {
        let _ = (turns, cycles, start_ns, step_ns);
        unreachable!("only a parked core skips turns");
    }

    /// Assert an interrupt line: the CEC latches it in `ILAT`. Levels 0–4 (`EMU`, `RST`, `NMI`,
    /// `EVX`, reserved) are not maskable by `IMASK`; the PRM's Events and Interrupts chapter
    /// describes the priority logic.
    fn raise(&mut self, ivg: Ivg);

    /// Deassert an interrupt line. A level already latched in `ILAT` stays latched; `lower`
    /// matters only for sources the core samples as levels.
    fn lower(&mut self, ivg: Ivg);

    /// The full architectural register file.
    fn regs(&self) -> &Regs;

    /// Mutable access to the register file. A write takes effect before the next instruction.
    fn regs_mut(&mut self) -> &mut Regs;

    /// `CYCLES2:CYCLES` as the guest sees them (a 64-bit count, counting only while
    /// `SYSCFG.CCEN` is set, writable by the guest). Not the board's time base.
    fn cycles(&self) -> u64;

    /// The board skipped `cycles` of this core's clock while the core was idle (time
    /// skipping). Advances `CYCLES2:CYCLES` as the hardware would while the clock keeps running;
    /// executes nothing.
    fn advance_idle(&mut self, cycles: u64);

    /// Serialize the whole core state (registers, pipeline and loop state, caches and CPLBs,
    /// pending interrupts) so that `restore` on a fresh instance continues identically.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;

    /// The inverse of `snapshot`. Hooks are not part of the state.
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;

    /// Install observation hooks; replaces the previous set. Hooks observe and may not change
    /// core state (see `docs/interfaces.md`).
    fn set_hooks(&mut self, hooks: Hooks);

    /// Downcast support for the board, the debugger and tests (`as_any().downcast_ref::<T>()`).
    /// Implement as `self`.
    fn as_any(&self) -> &dyn std::any::Any;

    /// Mutable downcast support.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;

    /// Replace `slot`'s traps ([`Traps::EMPTY`] disarms the slot). Before executing an
    /// instruction whose address is in any slot's set the core stops with
    /// [`Exit::Breakpoint`] at that address, the instruction not executed and no state changed
    /// (`docs/gdb.md`). The board runs the boot ROM's functional model through
    /// the `Rom` slot (`crates/rom`, `docs/rom.md`), the debugger arms `Debug`, the machine's
    /// stepping quantum `Step`. Returns whether the core supports traps; the default does not,
    /// and the caller single-steps and inspects the PC instead. A core that caches translated
    /// code drops the translations a newly trapped address (range) lies in, nothing more; a
    /// removed trap drops nothing.
    ///
    /// A core implements it as a check on the next PC: an interpreter before each instruction,
    /// a translator at block entry and as a cut in block discovery, since a block is entered
    /// only by a branch, call, return or vector.
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        let _ = (slot, traps);
        false
    }

    /// The traps `slot` has armed ([`Traps::EMPTY`] when none or unsupported).
    fn traps(&self, slot: TrapSlot) -> &Traps {
        let _ = slot;
        &trap::NO_TRAPS
    }

    /// Instructions executed since `reset`, including a ROM-model service (one each); `None`
    /// when the core does not count.
    fn instructions(&self) -> Option<u64> {
        None
    }

    /// Memory in `[start, end)` was written behind the core's back: by DMA, by the ROM model
    /// loading a boot stream, by the board (`docs/interfaces.md`, "RAM written behind the
    /// core's back"). A core that caches translated code drops every translation overlapping
    /// the range (`docs/translator.md`); the interpreter tiers, which re-decode from the bus,
    /// need nothing. The core's own stores are the core's business. The default does nothing.
    fn invalidate(&mut self, start: u32, end: u32) {
        let _ = (start, end);
    }

    /// A core with a timing model: its cost report (cycles by rule, memory counters), for a
    /// board's outputs. The default has none.
    fn timing_report(&self) -> Option<String> {
        None
    }

    /// Devices moved `bytes` in DDR (DMA) since the last call; `now_ns` is the machine's time.
    /// A core with a timing model charges DDR contention from it (`DMA-SYSTEM`,
    /// `docs/timing_model.md`). The machine calls it at each of the core's turns. The default
    /// does nothing.
    fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        let _ = (bytes, now_ns);
    }

    /// Whether [`Cpu::note_ddr_dma`] does anything. A core that says no is spared the calls where
    /// the machine passes many turns at once, and runs ahead of bytes not told yet. The default
    /// is true.
    fn counts_ddr_dma(&self) -> bool {
        true
    }

    /// Whether the core keeps exact time on its data accesses (a timing model with the data
    /// side's rules, `cpu-bf`'s `timing-data`): the board then paces the memory DMAs at the
    /// unit's rates (`devices::dma::DmaPacing`), whose traffic the core's DDR contention
    /// follows. The default is false.
    fn exact_memory_timing(&self) -> bool {
        false
    }

    /// The DDR traffic of the paced DMA streams running now, bytes a microsecond
    /// (`bus::SystemBus::ddr_stream_rate`): a core with a timing model charges DDR contention
    /// from it as from [`Cpu::note_ddr_dma`]'s bytes. The machine calls it at each of the
    /// core's turns. The default does nothing.
    fn note_ddr_streams(&mut self, bytes_per_us: u64) {
        let _ = bytes_per_us;
    }

    /// The cycles a core with a timing model gives the boot ROM routine at `pc`, which its
    /// owner serves without running it (`rom::RomCore`), asked before the service, while the
    /// core's registers hold the routine's arguments; the owner then counts them as run and
    /// advances the core's clock by them (`advance_idle`). The default, and a core without a
    /// timing model, gives 0.
    fn service_cycles(&mut self, pc: u32) -> u64 {
        let _ = pc;
        0
    }

    /// Install (or, with `None`, remove) a [`StepController`]: the board's hook before every
    /// instruction, which may stop the core there (`Exit::Breakpoint`) and supply the `CYCLES`
    /// value an instruction is about to read ([`step`]). Returns whether the core supports it;
    /// the default does not (`docs/board.md`).
    fn set_step_controller(&mut self, controller: Option<Box<dyn StepController>>) -> bool {
        let _ = controller;
        false
    }

    /// Install (or, with `None`, remove) the [`TrapService`] of the `Rom` trap slot. Returns
    /// whether the core uses it; the default does not (the owner then serves every breakpoint
    /// itself).
    fn set_trap_service(&mut self, service: Option<TrapService>) -> bool {
        let _ = service;
        false
    }

    /// The addresses of the `Rom` slot whose [`TrapService`] is a [`PureService`]: a core that has
    /// its trap service may call these instead, where it would have run that and gone on. It
    /// counts the calls ([`Cpu::take_pure_calls`]). The slot holds the addresses as long as the
    /// list is installed. An empty list removes it. The default ignores it.
    fn set_pure_services(&mut self, services: Vec<(u32, PureService)>) {
        let _ = services;
    }

    /// How many [`PureService`]s the core has called since this was last asked.
    fn take_pure_calls(&mut self) -> u64 {
        0
    }

    /// The core's own RAM, for a core that does not execute from the bus's buffers;
    /// `None` means the bus's RAM is the core's RAM.
    fn own_ram(&mut self) -> Option<&mut dyn OwnRam> {
        None
    }

    /// Replace the data watchpoints ([`Watches::EMPTY`] removes them; [`watch`]): after an
    /// instruction whose data load or store (not an instruction fetch, not an MMR access)
    /// touched a watched range the core stops with [`Exit::Breakpoint`] at the next
    /// instruction's address, that instruction not executed, and keeps the first such access
    /// for [`Cpu::take_watch_hit`]. Configuration, not state: no snapshot holds it, and with
    /// none set the core runs exactly as without the call. Returns whether the core supports
    /// it; the default does not. Added by U9 for the window's debugger.
    fn set_watches(&mut self, watches: Watches) -> bool {
        let _ = watches;
        false
    }

    /// The first watched access since the last call, if any.
    fn take_watch_hit(&mut self) -> Option<WatchHit> {
        None
    }

    /// Turn the [`Strict`] behaviours on or off. Returns whether the core models them; the
    /// default does not (and runs as its own, whatever is asked).
    fn set_strict(&mut self, strict: Strict) -> bool {
        let _ = strict;
        false
    }

    /// The data cache's mode of each address under the core's registers as they stand now, for
    /// a model that makes accesses in the core's place ([`dcache::CachedBus`]); `None` for a
    /// core that does not decode it.
    fn dcache_modes(&self) -> Option<dcache::DcacheModes> {
        None
    }
}
