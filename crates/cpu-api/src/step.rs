//! Step control: the board's hook *before* each instruction with the right to stop the core
//! there, and the core's own RAM where it keeps one.
//!
//! [`Hooks`](crate::Hooks) observe and may not change state (`docs/interfaces.md`). A board that
//! reproduces the reference boot emulator's whole-image runs (`docs/board.md`) needs one thing
//! more: the reference's step loop acts *between* any two instructions (it fires a device event,
//! takes an interrupt, replaces a stubbed function, calls a ROM model, forces time on), and the
//! trace's line order depends on exactly where. A [`StepController`] is that loop's hook: the core
//! calls it before every instruction and, when asked, stops right there with
//! [`Exit::Breakpoint`](crate::Exit::Breakpoint) so the board can act and resume. It may also hand
//! the instruction the `CYCLES` value it is about to read, which is how the reference's event time
//! (not the core's instruction count) reaches the guest.
//!
//! These are provided methods with defaults; a core that does not implement them answers
//! `false`/`None`, and the board then cannot run the reference-faithful scenarios on it (it says so
//! instead of approximating).

use crate::BusFault;

/// How the core arrived at the instruction a [`StepController`] is called for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// The previous instruction executed to completion and this is its successor (fall-through
    /// or branch target). The only kind after which a "previous instruction" exists.
    Executed,
    /// The controller stopped the core before this instruction and the board resumed it: the
    /// same instruction, not executed yet. The controller continues its own step.
    Resumed,
    /// An interrupt or exception was just vectored; this is the handler's first instruction.
    Interrupt,
    /// Something else put the PC here without an instruction completing in the ordinary way:
    /// `RTI` (performed by the core as the reference performs it, outside the instruction stream),
    /// a reset, or the board changing the PC after a trap.
    Other,
}

/// What the core tells a [`StepController`] before an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepInfo {
    /// The instruction's address.
    pub pc: u32,
    /// How the core got here.
    pub kind: StepKind,
    /// `ILAT`, `IPEND`, `IMASK` as they stand (the CEC's view).
    pub ilat: u32,
    pub ipend: u32,
    pub imask: u32,
    /// The instruction reads `CYCLES` or `CYCLES2`.
    pub reads_cycles: bool,
    /// The instruction is an `RTI`, which the core performs itself after this call (the
    /// controller treats it as the reference does: no fetch, no time accounting).
    pub is_rti: bool,
    /// The previous instruction wrote `CYCLES2:CYCLES`, with this value.
    pub wrote_cycles: Option<u64>,
}

/// What the controller wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepAction {
    /// Stop before the instruction: `run` returns `Exit::Breakpoint(pc)` with nothing executed,
    /// and the next call for this instruction has [`StepKind::Resumed`].
    pub stop: bool,
    /// The value `CYCLES2:CYCLES` must hold when the instruction reads it.
    pub cycles: Option<u64>,
}

/// The board's hook before each instruction (see the module doc). Determinism: it is part of
/// the run; a controller must be a pure function of its inputs like everything else.
pub trait StepController {
    /// Called before each instruction; returns what the core should do.
    fn before(&mut self, step: &StepInfo) -> StepAction;
}

/// RAM a core serves from memory of its own instead of the bus (a core with a JIT might keep
/// RAM inside its own VM). The board loads images, writes DMA
/// results and takes dumps through it; a core without such memory (the bus's buffers are its
/// RAM) does not offer it.
pub trait OwnRam {
    /// Read guest bytes.
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), BusFault>;
    /// Write guest bytes; the core invalidates any translated code they overlap.
    fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), BusFault>;
}
