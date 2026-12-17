//! The debugger's commands, what the emulator shows of the cores, and its machine side
//! (`docs/frontend.md`, "The debugger").
//!
//! The window sends [`DebugCommand`]s through the command channel (`runner::Command::Debug`);
//! the emulation thread applies them between slices (`runner::Engine::handle`), so the guest
//! runs between two commands exactly as without them. With the debugger unused nothing here
//! runs: no trap is armed, nothing is read ([`DebugCommand::View`] `None`, the default).
//!
//! The machine side ([`Breakpoints`]) follows the GDB stub's target (`crates/gdb`,
//! `docs/gdb.md`, "Breakpoints and resuming"): breakpoints are exact addresses in each core's
//! `TrapSlot::Debug` (`Cpu::set_traps`; no memory is patched), a core stops before the
//! instruction at one (`Progress::Breakpoint`, the quantum suspended at its turn), and a step is
//! `Machine::run_quantum_stepping`: one instruction of the stepped core, the other core taking
//! only the turns the uninterrupted schedule gives it (it is held at the step's guest time, at
//! most a quantum ahead), events firing in a plain run's order. A core sitting on a breakpoint
//! has that address lifted for the one instruction that leaves it ([`Breakpoints::leave`]), as
//! the stub does. A step never ends inside the ROM window (`TrapSlot::Rom`, the boot ROM's
//! functional model) unless a breakpoint is there: the ROM model services the call and the step
//! ends after it (as `gdb::MachineTarget::step`).
//!
//! Watchpoints ([`set_watches`]) are each core's `Cpu::set_watches`: after an instruction
//! whose data load or store touched a watched range the core stops before the next one
//! (`Exit::Breakpoint` at its address, the quantum suspended as at a breakpoint) and keeps the
//! access for [`take_watch_stop`]. With none set nothing of it runs; while any is set a
//! translating core runs in its interpreter (`cpu_bf::translate`, its `run`).
//!
//! What the window sees ([`DebugView`]) is read at each publish while the debugger is open: each
//! core's registers (`cpu_api::Regs`), [`CODE_BEFORE`] + [`CODE_AFTER`] bytes of code around
//! its pc and a memory view, all from the buses' copies of RAM and ROM (`SystemBus::memory`:
//! no device register is read, nothing changes). The decoding and the symbols are the window's
//! (`crate::debugger`).

use bus::{CoreId, CoreState, Machine, Progress};
use cpu_api::{Exit, Regs, TrapSlot, Traps};

use crate::metrics::CoreRun;

/// Code read before the pc, bytes (room for the instructions shown above it).
pub const CODE_BEFORE: u32 = 64;
/// Code read from the pc on, bytes.
pub const CODE_AFTER: u32 = 96;
/// The largest memory view, bytes.
pub const MEM_MAX: u32 = 1024;
/// The most instructions one step command runs.
pub const STEP_MAX: u32 = 100_000;
/// Breakpoints a core holds at most.
pub const BREAK_MAX: usize = 64;

/// A debugger command (`runner::Command::Debug`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugCommand {
    /// A breakpoint on core `core` at `addr`.
    Break { core: u8, addr: u32 },
    /// Remove that breakpoint.
    Unbreak { core: u8, addr: u32 },
    /// Remove every breakpoint.
    ClearBreaks,
    /// A data watchpoint.
    Watch(WatchPoint),
    /// Remove core `core`'s watchpoints at `addr`.
    Unwatch { core: u8, addr: u32 },
    /// Remove every watchpoint.
    ClearWatches,
    /// Pause and run `count` instructions of core `core` (stopping early at a breakpoint).
    Step { core: u8, count: u32 },
    /// Resume from a pause or a breakpoint.
    Continue,
    /// What to read at each publish; `None` reads nothing (the debugger closed).
    View(Option<ViewRequest>),
    /// Publish the function names once (`runner::Published::names`).
    SendNames,
    /// A watch in the panel's Watches section (beside the board file's `[monitor] watch`):
    /// `width` bytes (1, 2 or 4) at `addr` of core `core`'s bus, named `name`; one of the same
    /// name is replaced.
    AddWatch {
        name: String,
        core: u8,
        addr: u32,
        width: u8,
    },
    /// Remove the watch named `name`.
    RemoveWatch { name: String },
    /// Go back `ms` of guest time (`crate::rewind`, `--rewind`), paused there.
    Rewind { ms: u64 },
    /// Go back to the last stop at a breakpoint or watchpoint before now (`crate::rewind`).
    ReverseContinue,
    /// Put core `core` back one instruction (`crate::rewind`).
    ReverseStep { core: u8 },
    /// Go back to guest time `ns` (the Timeline, `goto TIME`; `crate::rewind`), paused there;
    /// with `pos`, to the breakpoint or watchpoint stop recorded at that position.
    Goto { ns: u64, pos: Option<u64> },
}

/// What the window's debugger shows, read at each publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRequest {
    /// The core whose bus the memory view reads.
    pub mem_core: u8,
    /// Where the memory view starts.
    pub mem: MemAt,
    /// How many bytes (at most [`MEM_MAX`]).
    pub mem_len: u32,
}

/// Where a memory view starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemAt {
    /// At an address.
    Addr(u32),
    /// At a register's value as of the publish (following it), by `gdb::regs` number.
    Reg(u8),
}

/// What the emulator publishes for the debugger (`runner::Published::debug`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DebugView {
    pub cores: Vec<CoreView>,
    pub mem: Option<MemView>,
}

/// One core as the debugger sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreView {
    pub name: String,
    pub regs: Regs,
    pub run: CoreRun,
    /// The address of `code`'s first byte.
    pub code_at: u32,
    /// Code around the pc (empty where it is not RAM or ROM).
    pub code: Vec<u8>,
    /// The frame-pointer chain from FP ([`unwind`]), innermost first.
    pub frames: Vec<StackFrame>,
    /// Why the chain ended there.
    pub frames_end: Unwound,
    /// The last instructions it executed, oldest first, each with its length (0 where it does
    /// not decode), with `--history` (`crate::history`); empty without.
    pub history: Vec<(u32, u8)>,
}

/// The most frames [`unwind`] follows.
pub const FRAMES_MAX: usize = 16;

/// One frame of the frame-pointer chain: where its saved FP is, and the return address saved
/// above it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackFrame {
    pub fp: u32,
    pub ret: u32,
}

/// Why [`unwind`] stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unwound {
    /// A saved FP of 0: the outermost frame (or FP was 0 to begin with).
    #[default]
    Outermost,
    /// FP (or a saved one) is not word-aligned.
    Misaligned,
    /// The frame is not in RAM or ROM.
    NotMemory,
    /// A saved FP at or below the frame's own: the stack grows down, so a caller's frame is
    /// above; the chain is not one any more (a function that keeps FP for something else).
    NotUp,
    /// A saved return address of 0 or odd (instructions are halfword-aligned).
    BadReturn,
    /// [`FRAMES_MAX`] frames.
    Limit,
}

impl Unwound {
    pub fn text(self) -> &'static str {
        match self {
            Unwound::Outermost => "outermost frame",
            Unwound::Misaligned => "FP not word-aligned",
            Unwound::NotMemory => "FP not in RAM or ROM",
            Unwound::NotUp => "saved FP not above the frame",
            Unwound::BadReturn => "saved RETS not a code address",
            Unwound::Limit => "frame limit",
        }
    }
}

/// The frame-pointer chain of the Blackfin calling convention, best effort: `LINK` pushes RETS
/// then FP and points FP at the saved FP, so a frame holds `[FP]` the caller's FP and
/// `[FP + 4]` the return into the caller (PRM, Stack Operations, "Linkage (Linkage)", p. 8-145
/// and figure 8-10). From `fp` the chain is followed through `read` (a word of RAM or ROM, or
/// `None`), at most [`FRAMES_MAX`] frames, and stops at a saved FP of 0, at one that is not
/// word-aligned, not memory, or not above the frame, and at a return address of 0 or odd. A
/// function compiled without a frame (a leaf, or `-fomit-frame-pointer`) is not in the chain:
/// its caller's return address is only in RETS until it calls, so the chain is a hint, not a
/// backtrace.
pub fn unwind(fp: u32, read: impl Fn(u32) -> Option<u32>) -> (Vec<StackFrame>, Unwound) {
    let mut out = Vec::new();
    let mut fp = fp;
    loop {
        if fp == 0 {
            return (out, Unwound::Outermost);
        }
        if out.len() == FRAMES_MAX {
            return (out, Unwound::Limit);
        }
        if fp & 3 != 0 {
            return (out, Unwound::Misaligned);
        }
        let (Some(next), Some(ret)) = (read(fp), fp.checked_add(4).and_then(&read)) else {
            return (out, Unwound::NotMemory);
        };
        if ret == 0 || ret & 1 != 0 {
            return (out, Unwound::BadReturn);
        }
        out.push(StackFrame { fp, ret });
        if next != 0 && next <= fp {
            return (out, Unwound::NotUp);
        }
        fp = next;
    }
}

/// The memory view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemView {
    pub core: u8,
    pub addr: u32,
    /// As much of the range as is RAM or ROM from its start, in rows of 16 bytes; `None` when
    /// not even the first row is.
    pub bytes: Option<Vec<u8>>,
}

/// Register `n` (`gdb::regs` numbering) as a 32-bit value (an accumulator's low word).
pub fn reg_value(r: &Regs, n: usize) -> Option<u32> {
    let b = gdb::regs::get(r, n)?;
    Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
}

/// Register `n`'s number by name (`r0`, `sp`, `rets`, ...; any case).
pub fn reg_number(name: &str) -> Option<u8> {
    let l = name.to_ascii_lowercase();
    gdb::regs::NAMES
        .iter()
        .position(|n| *n == l)
        .map(|i| i as u8)
}

/// Fill `out` for `req` from the machine: each of `cores` (id, name), its registers and its
/// code around the pc; the memory view. Read-only.
pub fn fill_view(m: &Machine, cores: &[(CoreId, &str)], req: &ViewRequest, out: &mut DebugView) {
    let n = m.core_count().min(cores.len());
    out.cores.resize_with(n, CoreView::default);
    for (c, (id, name)) in out.cores.iter_mut().zip(cores) {
        let regs = m.cpu(*id).regs();
        let pc = regs.pc;
        c.name = name.to_string();
        c.regs = regs.clone();
        c.run = match m.core_state(*id) {
            CoreState::Running => CoreRun::Running,
            CoreState::Idle => CoreRun::Idle,
            CoreState::Halted(_) => CoreRun::Halted,
        };
        let bus = m.bus(*id);
        let around = pc.checked_sub(CODE_BEFORE).and_then(|a| {
            bus.memory(a, (CODE_BEFORE + CODE_AFTER) as usize)
                .map(|b| (a, b))
        });
        let (at, code) = around
            .or_else(|| bus.memory(pc, CODE_AFTER as usize).map(|b| (pc, b)))
            .unwrap_or((pc, &[]));
        c.code_at = at;
        c.code.clear();
        c.code.extend_from_slice(code);
        // the frame chain, from the buses' copies of RAM and ROM only
        let word = |a: u32| {
            bus.memory(a, 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        (c.frames, c.frames_end) = unwind(regs.fp, word);
    }
    let core = usize::from(req.mem_core);
    out.mem = (core < n).then(|| {
        let id = cores[core].0;
        let addr = match req.mem {
            MemAt::Addr(a) => a,
            MemAt::Reg(r) => reg_value(m.cpu(id).regs(), usize::from(r)).unwrap_or(0),
        };
        // as much as is RAM or ROM from `addr`, in whole rows of 16 (a view at the stack's top
        // ends where the RAM does)
        let len = req.mem_len.min(MEM_MAX) as usize;
        let bus = m.bus(id);
        let bytes = bus.memory(addr, len).or_else(|| {
            (1..len.div_ceil(16))
                .rev()
                .find_map(|rows| bus.memory(addr, rows * 16))
        });
        MemView {
            core: req.mem_core,
            addr,
            bytes: bytes.map(<[u8]>::to_vec),
        }
    });
}

/// Watchpoints a core holds at most.
pub const WATCH_MAX: usize = 16;

/// A data watchpoint: core `core` stops after an instruction that loads (`load`) or stores
/// (`store`) any byte of `[addr, addr + len)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WatchPoint {
    pub core: u8,
    pub addr: u32,
    pub len: u32,
    pub load: bool,
    pub store: bool,
}

impl WatchPoint {
    /// `r`, `w` or `rw`.
    pub fn kind(&self) -> &'static str {
        match (self.load, self.store) {
            (true, true) => "rw",
            (true, false) => "r",
            _ => "w",
        }
    }
}

/// Where a watchpoint stopped a core: the access (the instruction at `pc` made it) and where the
/// core stands, `at`, the instruction after it, not executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchStop {
    pub core: u8,
    pub at: u32,
    pub pc: u32,
    pub addr: u32,
    /// The access's width, bytes.
    pub bytes: u8,
    pub store: bool,
    /// A store's previous value, when the core could read it from RAM.
    pub old: Option<u64>,
    /// The value loaded or stored.
    pub value: u64,
}

/// Arm core `core`'s watchpoints (`Cpu::set_watches`; an empty list removes them). Refused for
/// a core the machine does not have, one that takes no watchpoints, or more than
/// [`WATCH_MAX`].
pub fn set_watches(m: &mut Machine, core: usize, list: &[WatchPoint]) -> Result<(), String> {
    if core >= m.core_count() {
        return Err(format!("no core {core}"));
    }
    if list.len() > WATCH_MAX {
        return Err(format!("at most {WATCH_MAX} watchpoints a core"));
    }
    let w = cpu_api::Watches::new(list.iter().map(|w| cpu_api::WatchRange {
        start: w.addr,
        len: w.len.max(1),
        load: w.load,
        store: w.store,
    }));
    let cpu = m.cpu_mut(CoreId(core as u8));
    if !cpu.set_watches(w) && !list.is_empty() {
        return Err(format!("core {core} takes no watchpoints"));
    }
    // a hit left from before is not this list's
    cpu.take_watch_hit();
    Ok(())
}

/// The first watched access any core made since the last call (the lower core first when
/// both did), with where the core stands.
pub fn take_watch_stop(m: &mut Machine) -> Option<WatchStop> {
    let mut first = None;
    for c in 0..m.core_count() {
        let cpu = m.cpu_mut(CoreId(c as u8));
        if let Some(h) = cpu.take_watch_hit() {
            let at = cpu.regs().pc;
            first.get_or_insert(WatchStop {
                core: c as u8,
                at,
                pc: h.pc,
                addr: h.addr,
                bytes: h.width.bytes(),
                store: h.kind == cpu_api::AccessKind::Store,
                old: h.old,
                value: h.value,
            });
        }
    }
    first
}

/// How a debugger run or step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The step ran (one instruction, or none on an idle core).
    Stepped,
    /// Core `core` stopped before the instruction at `pc`, one of its breakpoints.
    Hit { core: usize, pc: u32 },
    /// A core halted or faulted.
    Halted { core: usize, what: String },
    /// Nothing can run any more.
    Stuck,
}

fn exit_text(e: Exit) -> String {
    match e {
        Exit::Halt(r) => format!("halt {r:?}"),
        Exit::Fault(f) => format!("fault {f:?}"),
        other => format!("{other:?}"),
    }
}

/// The breakpoints of every core, armed in their `TrapSlot::Debug`.
#[derive(Clone, Debug, Default)]
pub struct Breakpoints {
    per_core: Vec<Vec<u32>>,
}

impl Breakpoints {
    /// None, for `cores` cores.
    pub fn new(cores: usize) -> Breakpoints {
        Breakpoints {
            per_core: vec![Vec::new(); cores],
        }
    }

    /// Core `core`'s breakpoints, sorted.
    pub fn of(&self, core: usize) -> &[u32] {
        self.per_core.get(core).map_or(&[], Vec::as_slice)
    }

    /// Whether any core has one.
    pub fn any(&self) -> bool {
        self.per_core.iter().any(|v| !v.is_empty())
    }

    /// Set core `core`'s breakpoints to `addrs` and arm them. Refused for a core the machine
    /// does not have, one whose debugger slot something else holds (the board's `[report] only`
    /// gate), one that takes no traps, or more than [`BREAK_MAX`].
    pub fn set(&mut self, m: &mut Machine, core: usize, addrs: &[u32]) -> Result<(), String> {
        if core >= m.core_count() || core >= self.per_core.len() {
            return Err(format!("no core {core}"));
        }
        let id = CoreId(core as u8);
        let mut v = addrs.to_vec();
        v.sort_unstable();
        v.dedup();
        if v.len() > BREAK_MAX {
            return Err(format!("at most {BREAK_MAX} breakpoints a core"));
        }
        let held = m.cpu(id).traps(TrapSlot::Debug);
        if self.per_core[core].is_empty() && !held.is_empty() {
            return Err(format!(
                "core {core}'s debugger traps are in use by the board ([report] only)"
            ));
        }
        if !m
            .cpu_mut(id)
            .set_traps(TrapSlot::Debug, Traps::addrs(v.clone()))
            && !v.is_empty()
        {
            return Err(format!("core {core} takes no breakpoints"));
        }
        self.per_core[core] = v;
        Ok(())
    }

    /// Arm every core's breakpoints but `lift[core]`.
    fn arm(&self, m: &mut Machine, lift: &[Option<u32>]) {
        for (c, list) in self.per_core.iter().enumerate().take(m.core_count()) {
            if list.is_empty() {
                continue;
            }
            let skip = lift.get(c).copied().flatten();
            let t = Traps::addrs(list.iter().copied().filter(|&a| Some(a) != skip));
            m.cpu_mut(CoreId(c as u8)).set_traps(TrapSlot::Debug, t);
        }
    }

    /// Per core, the breakpoint its pc is on.
    pub fn sitting(&self, m: &Machine) -> Vec<Option<u32>> {
        (0..self.per_core.len().min(m.core_count()))
            .map(|c| self.hit_at(m, c))
            .collect()
    }

    /// The breakpoint core `core`'s pc is on, if it is one of its own.
    pub fn hit_at(&self, m: &Machine, core: usize) -> Option<u32> {
        if core >= m.core_count() {
            return None;
        }
        let pc = m.cpu(CoreId(core as u8)).regs().pc;
        self.of(core).binary_search(&pc).ok().map(|_| pc)
    }

    /// One instruction of core `core` (`Machine::run_quantum_stepping`); a core sitting on a
    /// breakpoint has it lifted for the step. Another core may reach one of its breakpoints
    /// first ([`Stop::Hit`]).
    pub fn step(&self, m: &mut Machine, core: usize) -> Stop {
        let lift = self.sitting(m);
        self.arm(m, &lift);
        let r = step_machine(m, core);
        self.arm(m, &[]);
        r
    }

    /// Before a run from a stop: each core sitting on one of its breakpoints executes that
    /// instruction (a step with it lifted), so the run goes on rather than stopping there at
    /// once. `None` when every such step ran; else how one ended.
    pub fn leave(&self, m: &mut Machine) -> Option<Stop> {
        for c in 0..self.per_core.len().min(m.core_count()) {
            if self.hit_at(m, c).is_some() {
                match self.step(m, c) {
                    Stop::Stepped => {}
                    other => return Some(other),
                }
            }
        }
        None
    }
}

/// One instruction of core `core` through the machine's stepping quantum, as
/// `gdb::MachineTarget::step`: quanta in which it has no turn left complete (other cores, events)
/// and the step is asked again; a step that ends at a ROM-model entry (`TrapSlot::Rom`, no
/// breakpoint there) goes on, so the call is serviced and the step ends after it.
fn step_machine(m: &mut Machine, core: usize) -> Stop {
    let id = CoreId(core as u8);
    if let CoreState::Halted(e) = m.core_state(id) {
        return Stop::Halted {
            core,
            what: exit_text(e),
        };
    }
    // a core halted before the step is not news
    let was: Vec<bool> = (0..m.core_count())
        .map(|c| matches!(m.core_state(CoreId(c as u8)), CoreState::Halted(_)))
        .collect();
    loop {
        match m.run_quantum_stepping(id) {
            Progress::Stepped { .. } => {
                if let CoreState::Halted(e) = m.core_state(id) {
                    return Stop::Halted {
                        core,
                        what: exit_text(e),
                    };
                }
                let cpu = m.cpu(id);
                let pc = cpu.regs().pc;
                if cpu.traps(TrapSlot::Rom).contains(pc) && !cpu.traps(TrapSlot::Debug).contains(pc)
                {
                    continue;
                }
                return Stop::Stepped;
            }
            Progress::Breakpoint { core: c, pc } => {
                return Stop::Hit {
                    core: usize::from(c.0),
                    pc,
                }
            }
            Progress::Stuck => return Stop::Stuck,
            Progress::Ran | Progress::TimeSkipped { .. } => {
                for (c, &before) in was.iter().enumerate() {
                    if let (CoreState::Halted(e), false) = (m.core_state(CoreId(c as u8)), before) {
                        return Stop::Halted {
                            core: c,
                            what: exit_text(e),
                        };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn mem(words: &[(u32, u32)]) -> impl Fn(u32) -> Option<u32> {
        let m: HashMap<u32, u32> = words.iter().copied().collect();
        move |a| m.get(&a).copied()
    }

    #[test]
    fn the_chain_is_followed_up_the_stack_and_stops_cleanly() {
        // three frames: 0x1000 -> 0x1010 -> 0x1040 -> 0 (outermost)
        let m = [
            (0x1000, 0x1010),
            (0x1004, 0x8000_0010),
            (0x1010, 0x1040),
            (0x1014, 0x8000_0100),
            (0x1040, 0),
            (0x1044, 0x8000_0200),
        ];
        let (f, end) = unwind(0x1000, mem(&m));
        let rets: Vec<u32> = f.iter().map(|f| f.ret).collect();
        assert_eq!(rets, [0x8000_0010, 0x8000_0100, 0x8000_0200]);
        assert_eq!(f[1].fp, 0x1010);
        assert_eq!(end, Unwound::Outermost);
        assert_eq!(unwind(0, mem(&m)), (vec![], Unwound::Outermost));
        assert_eq!(unwind(0x1002, mem(&m)).1, Unwound::Misaligned);
        assert_eq!(unwind(0x2000, mem(&m)).1, Unwound::NotMemory);
        // a saved FP below the frame: one frame, then stop
        let down = [(0x1000, 0x0ff0), (0x1004, 0x8000_0010)];
        assert_eq!(unwind(0x1000, mem(&down)).0.len(), 1);
        assert_eq!(unwind(0x1000, mem(&down)).1, Unwound::NotUp);
        // a loop (a frame pointing at itself) is not followed
        let lp = [(0x1000, 0x1000), (0x1004, 0x8000_0010)];
        assert_eq!(unwind(0x1000, mem(&lp)).1, Unwound::NotUp);
        // an odd or zero return address
        let odd = [(0x1000, 0x1010), (0x1004, 0x8000_0011)];
        assert_eq!(unwind(0x1000, mem(&odd)), (vec![], Unwound::BadReturn));
        // a long chain stops at the limit
        let long: Vec<(u32, u32)> = (0..40u32)
            .flat_map(|i| [(0x1000 + 16 * i, 0x1010 + 16 * i), (0x1004 + 16 * i, 0x100)])
            .collect();
        let (f, end) = unwind(0x1000, mem(&long));
        assert_eq!((f.len(), end), (FRAMES_MAX, Unwound::Limit));
    }
}
