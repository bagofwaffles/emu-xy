//! Observation hooks. A hook sees an event after it happened and may not change core or bus
//! state; it is the trace writers' and the debugger's window (see `docs/interfaces.md`).

use crate::bus::Width;

/// What kind of memory access a [`MemAccess`] was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccessKind {
    /// A data load.
    Load,
    /// A data store.
    Store,
    /// An instruction fetch.
    Fetch,
}

/// One memory access by the core, reported through [`Hooks::mem`]. MMR accesses are reported
/// through [`Hooks::mmr`] instead (the bus's view), not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemAccess {
    /// The address of the instruction performing the access.
    pub pc: u32,
    /// The accessed address.
    pub addr: u32,
    /// The width.
    pub width: Width,
    /// The value loaded, stored or fetched.
    pub value: u64,
    /// Load, store or fetch.
    pub kind: AccessKind,
}

/// One event on the MMR trace. The `trace` crate turns these into `mmr.log` lines in the reference
/// boot emulator's format: `r addr/size=value`, `w addr/size=value`, and the device model's own
/// lines (`Line`), in the order they happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmrEvent<'a> {
    /// An MMR read; `value` is what the access returned, after the device model.
    Read { addr: u32, width: Width, value: u64 },
    /// An MMR write; `value` is what was written.
    Write { addr: u32, width: Width, value: u64 },
    /// A line the model emits (`idle`, `interrupt 11 -> 11a01570`, `dma3 done`, ...).
    Line(&'a str),
}

/// The MMR hook type, shared by the core and the bus.
pub type MmrHook = Box<dyn FnMut(&MmrEvent<'_>)>;

/// A hook taking an address.
pub type PcHook = Box<dyn FnMut(u32)>;

/// A memory access hook.
pub type MemHook = Box<dyn FnMut(&MemAccess)>;

/// A hook taking a sequence of addresses and a repetition count ([`Hooks::func_entry_repeat`]).
pub type RepeatHook = Box<dyn FnMut(&[u32], u64)>;

/// A hook taking the registers and the cycles of the run that [`crate::Bus::elapse`] has not
/// been told of yet.
pub type RegsHook = Box<dyn FnMut(&crate::Regs, u64)>;

/// Hooks a core (or the bus, for `mmr`) calls. All optional; absent hooks cost nothing.
#[derive(Default)]
pub struct Hooks {
    /// Before each instruction, with its address.
    pub insn: Option<PcHook>,
    /// Before each instruction, with the registers as it finds them.
    pub step: Option<RegsHook>,
    /// At the start of each basic block, with its address. A core without a block notion (an
    /// interpreter) calls it at every branch target.
    pub block: Option<PcHook>,
    /// After each non-MMR memory access.
    pub mem: Option<MemHook>,
    /// After each MMR access and each model line. Normally installed on the bus (every MMR
    /// access goes through it); a core that short-circuits MMR state internally (core MMRs it
    /// serves from its registers) must call this hook for those accesses itself, so the trace
    /// stays complete.
    pub mmr: Option<MmrHook>,
    /// At a function entry: the address of a `CALL` target as it begins executing, and any
    /// address the board registered as an entry (so `JUMP`-reached entries and trampolines are
    /// seen too). The `trace` crate maps addresses to names.
    pub func_entry: Option<PcHook>,
    /// Optional, beside `func_entry`: the same as calling `func_entry` with each address of the
    /// slice in order, the count's times over. A core that accounts many identical trips of a
    /// loop at once (`docs/wait-loops.md`) calls it instead of that many `func_entry`
    /// calls; a consumer may then update itself in fewer steps, with the same result. Absent,
    /// the core makes the calls one by one.
    pub func_entry_repeat: Option<RepeatHook>,
}

impl Hooks {
    /// No hooks.
    pub fn none() -> Hooks {
        Hooks::default()
    }
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("insn", &self.insn.is_some())
            .field("step", &self.step.is_some())
            .field("block", &self.block.is_some())
            .field("mem", &self.mem.is_some())
            .field("mmr", &self.mmr.is_some())
            .field("func_entry", &self.func_entry.is_some())
            .field("func_entry_repeat", &self.func_entry_repeat.is_some())
            .finish()
    }
}
