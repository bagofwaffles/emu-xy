//! What the stub debugs: one or more cores, each a GDB thread, behind the [`Target`] trait.
//! [`CoreTarget`] is a single core on its own bus; [`MachineTarget`] is every core of a
//! `bus::Machine`, thread `n + 1` being `CoreId(n)`.
//!
//! The stub needs only the `cpu_api::Cpu` trait from a core: the register file, `run` (with
//! `Budget::ONE_INSTRUCTION` for a step on a lone core), `set_traps` with `TrapSlot::Debug`
//! for breakpoints (with a single-step fallback when a core does not offer it) and
//! `invalidate` after a memory write.

use bus::{CoreId, CoreState, Machine, Progress};
use cpu_api::{Budget, Bus, BusFault, Cpu, Exit, TrapSlot, Traps, WatchHit, Watches, Width};

/// Instructions a [`CoreTarget`] runs per [`Target::resume`] slice; the stub checks for the
/// interrupt byte between slices.
pub const CORE_SLICE: u64 = 100_000;

/// The outcome of one [`Target::resume`] slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resumed {
    /// Still running; call again.
    Running,
    /// Thread `thread` (0-based) stopped with `exit`.
    Stopped { thread: usize, exit: Exit },
    /// Nothing can run any more (every core idle with nothing scheduled, or halted).
    Stuck,
    /// The target's owner stopped it (the window's pause, or the window closing): reported as
    /// the interrupt byte is (`T02`).
    Interrupted,
}

/// How a reverse execution ([`Target::reverse_continue`], [`Target::reverse_step`]) ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reversed {
    /// Thread `thread` (0-based) stands where it went back to, stopped with `exit` (a
    /// breakpoint, a watched access, or `Budget` after a reverse step).
    Stopped { thread: usize, exit: Exit },
    /// The history goes back no further: the target stays where it was (the stop reply's
    /// `replaylog:begin`).
    Begin,
}

/// A debuggable system. Threads are 0-based here; the stub numbers them from 1 on the wire.
pub trait Target {
    /// Number of threads (cores).
    fn threads(&self) -> usize;
    /// A core.
    fn cpu(&self, t: usize) -> &dyn Cpu;
    /// A core, mutably.
    fn cpu_mut(&mut self, t: usize) -> &mut dyn Cpu;
    /// Read memory as core `t` sees it, without tracing.
    fn read(&mut self, t: usize, addr: u32, width: Width) -> Result<u64, BusFault>;
    /// Write memory as core `t` sees it, without tracing.
    fn write(&mut self, t: usize, addr: u32, width: Width, value: u64) -> Result<(), BusFault>;
    /// Step core `t` by one instruction. `Stopped { thread: t, .. }` when it has (the exit
    /// is `Budget` or `Idle` for an ordinary step); a target whose other cores run meanwhile
    /// may instead report another thread's stop, or `Stuck`.
    fn step(&mut self, t: usize) -> Resumed;
    /// Run every core for a slice.
    fn resume(&mut self) -> Resumed;

    /// Put the stub's breakpoints (`addrs`, sorted) in every core's `TrapSlot::Debug`; whether
    /// every core took them. The default sets each core's slot; a target that keeps its own
    /// breakpoint list (the window's, `frontend::gdb_server`) arms through it instead.
    fn set_breakpoints(&mut self, addrs: &[u32]) -> bool {
        let traps = Traps::addrs(addrs.iter().copied());
        let mut ok = true;
        for th in 0..self.threads() {
            ok &= self.cpu_mut(th).set_traps(TrapSlot::Debug, traps.clone());
        }
        ok
    }

    /// Put `traps`, the stub's breakpoints without the one core `t` stands on, in that core's
    /// `TrapSlot::Debug` for a step off it, or all of them back after it. A target that keeps
    /// a record of what is done to its cores need not count this as a change.
    fn lift_breakpoints(&mut self, t: usize, traps: Traps) {
        self.cpu_mut(t).set_traps(TrapSlot::Debug, traps);
    }

    /// Give every core the stub's data watchpoints (`Cpu::set_watches`; [`Watches::EMPTY`]
    /// removes them); whether every core took them.
    fn set_watches(&mut self, watches: &Watches) -> bool {
        let mut ok = true;
        for th in 0..self.threads() {
            let cpu = self.cpu_mut(th);
            ok &= cpu.set_watches(watches.clone()) || watches.is_empty();
            // a hit left from before is not this set's
            cpu.take_watch_hit();
        }
        ok
    }

    /// The first watched access thread `t` made since the last call (`Cpu::take_watch_hit`).
    fn take_watch_hit(&mut self, t: usize) -> Option<WatchHit> {
        self.cpu_mut(t).take_watch_hit()
    }

    /// How long the stub may wait for the client's next byte before calling
    /// [`Target::idle`]; `None` (the default): wait as long as it takes, nothing to do
    /// meanwhile.
    fn idle_every(&self) -> Option<std::time::Duration> {
        None
    }

    /// Called while the stub waits for the client, the target stopped, every
    /// [`Target::idle_every`]: the window's target publishes what it shows and takes the
    /// window's commands. False ends the session ([`crate::Session::Closed`]).
    fn idle(&mut self) -> bool {
        true
    }

    /// Whether the target runs backward ([`Target::reverse_continue`],
    /// [`Target::reverse_step`]); the stub then offers `ReverseContinue+` and `ReverseStep+`.
    /// Default: no.
    fn reverses(&self) -> bool {
        false
    }

    /// GDB's `bc`: back to the last time a core stood at one of the stub's breakpoints (set
    /// through [`Target::set_breakpoints`]) before now, or to before the last access to one of
    /// its watchpoints, one the core has just made included: GDB compares the watched value
    /// with the one it saw last, and expects to have gone back over the access. `None`: not offered
    /// (the stub answers with an empty reply).
    fn reverse_continue(&mut self) -> Option<Reversed> {
        None
    }

    /// GDB's `bs`: thread `t` back one instruction, to where it stood before it executed the
    /// last one. `None`: not offered.
    fn reverse_step(&mut self, t: usize) -> Option<Reversed> {
        let _ = t;
        None
    }
}

/// One core on its own bus.
#[derive(Debug)]
pub struct CoreTarget<C, B> {
    pub cpu: C,
    pub bus: B,
}

impl<C: Cpu, B: Bus> Target for CoreTarget<C, B> {
    fn threads(&self) -> usize {
        1
    }
    fn cpu(&self, _t: usize) -> &dyn Cpu {
        &self.cpu
    }
    fn cpu_mut(&mut self, _t: usize) -> &mut dyn Cpu {
        &mut self.cpu
    }
    fn read(&mut self, _t: usize, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.bus.read_untraced(addr, width)
    }
    fn write(&mut self, _t: usize, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.bus.write_untraced(addr, width, value)
    }
    fn step(&mut self, _t: usize) -> Resumed {
        let exit = self.cpu.run(&mut self.bus, Budget::ONE_INSTRUCTION).1;
        Resumed::Stopped { thread: 0, exit }
    }
    fn resume(&mut self) -> Resumed {
        match self
            .cpu
            .run(&mut self.bus, Budget::instructions(CORE_SLICE))
            .1
        {
            // An idle core keeps polling its interrupt lines; only the client can stop it.
            Exit::Budget | Exit::Idle => Resumed::Running,
            exit => Resumed::Stopped { thread: 0, exit },
        }
    }
}

/// Every core of a `bus::Machine`. A continue runs whole quanta (devices and events as in a
/// normal run); a step goes through `Machine::run_quantum_stepping`, so the other cores take
/// their turns and due events fire in the order a plain run has them (GDB's
/// `scheduler-locking off`).
pub struct MachineTarget {
    pub machine: Machine,
    reported: Vec<bool>,
}

impl MachineTarget {
    /// Wrap a machine whose cores are already added.
    pub fn new(machine: Machine) -> MachineTarget {
        let n = machine.core_count();
        MachineTarget {
            machine,
            reported: vec![false; n],
        }
    }

    fn id(t: usize) -> CoreId {
        CoreId(t as u8)
    }
}

impl Target for MachineTarget {
    fn threads(&self) -> usize {
        self.machine.core_count()
    }
    fn cpu(&self, t: usize) -> &dyn Cpu {
        self.machine.cpu(Self::id(t))
    }
    fn cpu_mut(&mut self, t: usize) -> &mut dyn Cpu {
        self.machine.cpu_mut(Self::id(t))
    }
    fn read(&mut self, t: usize, addr: u32, width: Width) -> Result<u64, BusFault> {
        // Through `with_bus`: an MMR read may schedule an event.
        self.machine
            .with_bus(Self::id(t), |b| b.read_untraced(addr, width))
    }
    fn write(&mut self, t: usize, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.machine
            .with_bus(Self::id(t), |b| b.write_untraced(addr, width, value))
    }
    fn step(&mut self, t: usize) -> Resumed {
        let id = Self::id(t);
        if let CoreState::Halted(exit) = self.machine.core_state(id) {
            self.reported[t] = true;
            return Resumed::Stopped { thread: t, exit };
        }
        loop {
            let p = self.machine.run_quantum_stepping(id);
            if let Progress::Stepped { .. } = p {
                if let CoreState::Halted(exit) = self.machine.core_state(id) {
                    self.reported[t] = true;
                    return Resumed::Stopped { thread: t, exit };
                }
                // A step never stops inside the ROM window (`TrapSlot::Rom`) unless a debugger
                // breakpoint is there: the ROM model services the call on the core's next
                // run, so step again and stop where the call returns.
                let cpu = self.machine.cpu(id);
                let pc = cpu.regs().pc;
                if cpu.traps(TrapSlot::Rom).contains(pc) && !cpu.traps(TrapSlot::Debug).contains(pc)
                {
                    continue;
                }
                return Resumed::Stopped {
                    thread: t,
                    exit: Exit::Budget,
                };
            }
            match self.settle(p) {
                Resumed::Running => {}
                r => return r,
            }
        }
    }
    fn resume(&mut self) -> Resumed {
        let p = self.machine.run_quantum();
        self.settle(p)
    }
}

impl MachineTarget {
    /// The stop a quantum's progress means: a trap, the first core that halted or faulted
    /// and was not reported yet (all-stop), nothing left to run, or keep going.
    fn settle(&mut self, p: Progress) -> Resumed {
        if let Progress::Breakpoint { core, pc } = p {
            return Resumed::Stopped {
                thread: core.0 as usize,
                exit: Exit::Breakpoint(pc),
            };
        }
        for t in 0..self.threads() {
            if let CoreState::Halted(exit) = self.machine.core_state(Self::id(t)) {
                if !self.reported[t] {
                    self.reported[t] = true;
                    return Resumed::Stopped { thread: t, exit };
                }
            }
        }
        match p {
            Progress::Stuck => Resumed::Stuck,
            _ => Resumed::Running,
        }
    }
}
