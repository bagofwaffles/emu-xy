//! Several cores against one timeline: quanta, `IDLE` ending a quantum early, time skipping,
//! event delivery, snapshot and restore (`docs/interfaces.md`).
//!
//! A quantum: every running core executes up to the quantum's end time (at its own clock),
//! then the clock moves to that time and every event due by then fires, in (time,
//! registration) order. A core that executes `IDLE` stops early and stays idle until a device
//! changes its interrupt lines. When no core is running, time skips to the next event; idle
//! cores' cycle counters follow the clock through [`cpu_api::Cpu::advance_idle`].

use crate::clock::{cycles_to_ns_ceil, ns_to_cycles_ceil, ns_to_cycles_floor};
use crate::device::DeviceId;
use crate::system::{SystemBus, TurnMark};
use crate::timeline::Timeline;
use crate::CoreId;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::{
    Budget, Cpu, ExcCause, Exception, Exit, HaltReason, TrapSlot, Traps, Turns, AHEAD_CUTS,
};
use std::cell::Cell;
use std::io::{Read, Write};
use std::rc::Rc;

/// What a core is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreState {
    /// Executes in every quantum.
    Running,
    /// Executed `IDLE`; waits for its interrupt lines to change.
    Idle,
    /// Stopped with this exit (halt or fault) until reset.
    Halted(Exit),
}

/// What a quantum did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Cores ran or events fired.
    Ran,
    /// Every core was idle or halted; time skipped to the next event, which the next quantum
    /// fires.
    TimeSkipped { to: u64 },
    /// A core hit a breakpoint: the quantum is suspended at that core's turn (events due were
    /// not fired yet) and the next `run_quantum` or `run_quantum_stepping` resumes it, so the
    /// schedule is the one an uninterrupted run makes (`docs/gdb.md`).
    Breakpoint { core: CoreId, pc: u32 },
    /// [`Machine::run_quantum_stepping`]: the core's step ran (at most one instruction; none
    /// if it was idle or waiting). The quantum is suspended right after it, as at a
    /// breakpoint.
    Stepped { core: CoreId },
    /// Nothing can happen: every core is idle or halted and no event is pending.
    Stuck,
}

/// The machine's event hook type.
pub type EventHook = Box<dyn FnMut(&FiredEvent)>;

/// The machine's turn probe type: (core index, whether the turn has ended).
pub type TurnProbe = Box<dyn FnMut(usize, bool)>;

/// An event as it fired, for the machine's event hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiredEvent {
    /// When.
    pub time: u64,
    /// The sequence number it was registered with.
    pub seq: u64,
    /// Which bus.
    pub core: CoreId,
    /// Which device.
    pub device: DeviceId,
    /// The device's token.
    pub token: u64,
}

struct Core {
    cpu: Box<dyn Cpu>,
    bus: SystemBus,
    hz: u64,
    /// Cycles elapsed on this core's clock since reset: executed plus idle. The machine's time
    /// base for the core, independent of the guest-visible `CYCLES`.
    cycles: u64,
    state: CoreState,
    /// It has run ahead of the machine's time ([`Machine::run_ahead`]).
    ahead: Option<Lead>,
    /// The quanta left before the next try, and how many the last vain one put off.
    wait: (u32, u32),
}

/// Where a core stands that ran ahead, on its clock ([`cpu_api::Ahead`]).
#[derive(Clone, Copy, Debug)]
struct Lead {
    /// Its last stop point: a turn that ends there or before is over.
    stop: u64,
    /// The places since ([`cpu_api::Ahead::cuts`]), those of a second run after the first's.
    cuts: [Option<u64>; 2 * AHEAD_CUTS],
    /// How the turn that comes to where it stands ends.
    exit: Exit,
    /// It stands before a read that it can make once it knows its turns.
    read: bool,
    /// It stands before another access that only its turn can make, or at a place where its turn may
    /// be over or not.
    held: bool,
}

impl Lead {
    /// Whether a turn to `target`, a cycle the core has reached, with the overrun `cap`, is over at
    /// a place it has passed; the turns before it are.
    fn passes(&mut self, target: u64, cap: u64) -> bool {
        if target <= self.stop {
            return true;
        }
        // The turn is the one that came to the first of the places: it ended there, or went on.
        for cut in &mut self.cuts {
            if let Some(at) = cut.take().filter(|at| target + cap <= *at) {
                self.stop = at;
                return true;
            }
        }
        false
    }
}

/// The last whole nanosecond by cycle `n`.
fn ns_floor(n: u64, hz: u64) -> u64 {
    (u128::from(n) * crate::clock::NS_PER_S / u128::from(hz)) as u64
}

impl Core {
    /// `state == Running`, without the derived comparison of the `Halted` payload.
    #[inline]
    fn running(&self) -> bool {
        matches!(self.state, CoreState::Running)
    }

    /// Whether devices have moved DDR bytes that a price follows and the core has not been told of
    /// ([`Cpu::note_ddr_dma`]).
    fn ddr_dma_untold(&self) -> bool {
        self.bus.ddr_dma_pending() && self.cpu.counts_ddr_dma()
    }
}

/// The machine.
pub struct Machine {
    cores: Vec<Core>,
    /// Boxed: lent to a core's bus for each turn by a pointer swap.
    timeline: Box<Timeline>,
    quantum_ns: u64,
    /// The longest solo run, ns (0: off); see [`Machine::set_solo_ns`].
    solo_ns: u64,
    /// The turn-end rule's cap, instructions (0: exact budgets); see [`Machine::set_overrun`].
    overrun: u64,
    event_hook: Option<EventHook>,
    /// The flag whose raising ends the first running core's turn early ([`Machine::set_edge_signal`]).
    edge_signal: Option<Rc<Cell<bool>>>,
    /// The quanta the next [`Machine::run_quantum`] may run together besides its own (0: none);
    /// see [`Machine::set_turns`].
    turns: u64,
    /// Whether the last turn ended exactly where it should, as every turn of a parked core does
    /// ([`Machine::follower_parked`] need not ask otherwise). Not state.
    on_end: bool,
    /// Called around each core's turn (diagnostics only; not state, not in a snapshot).
    turn_probe: Option<TurnProbe>,
    stats: MachineStats,
    join_stats: JoinStats,
    /// The quantum a breakpoint or a step suspended (not state: not in a snapshot).
    suspended: Option<Suspended>,
}

/// A turn's step, for [`Machine::stop_in_turn`]: whether the turn is a step, whether the `Step`
/// trap slot was armed for it, and the pc and instruction count before it (read only for a
/// step).
#[derive(Clone, Copy)]
struct Step {
    on: bool,
    armed: bool,
    pc: u32,
    before: Option<u64>,
}

/// A quantum a breakpoint or a step suspended, as [`Machine::suspension`] hands it out: opaque,
/// for an in-memory checkpoint taken at a debugger stop (the window's rewind ring), put back
/// with [`Machine::set_suspension`] after a restore of the snapshot taken with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suspension(Suspended);

/// A quantum suspended by a breakpoint or a step: where it resumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Suspended {
    /// The quantum's start and end (after any solo yield), and whether it is solo.
    now: u64,
    q_end: u64,
    solo: bool,
    /// The core whose turn comes next.
    core: usize,
    /// `Some(cap)`: that core is inside its turn (stopped at a trap), the turn-end rule's cap
    /// fixed when the turn began. `None`: its turn has not begun.
    cap: Option<u64>,
}

/// Scheduling counters for the benchmarks and the run summaries (not state: not in a
/// snapshot).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineStats {
    /// Quanta: `run_quantum` calls, and those run together with one ([`Machine::set_turns`]).
    pub quanta: u64,
    /// Cycles each core executed (its clock's advance by `Cpu::run`, idle excluded).
    pub executed: Vec<u64>,
    /// Quanta that ended with every core idle and skipped to the next event.
    pub skips: u64,
    /// Solo quanta ([`Machine::set_solo_ns`]), and those the core ended early by yielding.
    pub solo_quanta: u64,
    pub solo_yields: u64,
    /// Turns ended early by the edge signal ([`Machine::set_edge_signal`]).
    pub edge_yields: u64,
}

/// How the turns were run: how often quanta were run together ([`Machine::set_turns`]) and cores
/// ran ahead ([`Machine::run_ahead`]). Apart from [`MachineStats`]: the schedule is the same
/// however the quanta were run, and where a caller stops the machine changes how many could be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JoinStats {
    /// `run_quantum` calls that ran quanta together.
    pub runs: u64,
    /// How many they ran besides their own.
    pub quanta: u64,
    /// Runs ahead, those that came to nothing, and the cycles run in them.
    pub leads: u64,
    pub vain: u64,
    pub lead_cycles: u64,
    /// Turns, all cores: `Cpu::run` calls, and the turns run together with one (none of a core's
    /// that ran ahead).
    pub core_runs: u64,
    /// Those that ran past their budget under the turn-end rule ([`Machine::set_overrun`]), the
    /// cycles they ran past it in all, and the most in one turn.
    pub overruns: u64,
    pub overrun_cycles: u64,
    pub overrun_max: u64,
}

/// Events fired per quantum before the machine assumes a zero-delay loop and panics.
const EVENT_LIMIT: usize = 10_000_000;

impl Machine {
    /// A machine with no cores and a quantum of `quantum_ns` (a few microseconds by
    /// default; ordering-sensitive tests use less).
    pub fn new(quantum_ns: u64) -> Machine {
        assert!(quantum_ns > 0, "the quantum must be positive");
        Machine {
            cores: Vec::new(),
            timeline: Box::default(),
            quantum_ns,
            solo_ns: 0,
            overrun: 0,
            event_hook: None,
            edge_signal: None,
            turns: 0,
            on_end: false,
            turn_probe: None,
            stats: MachineStats::default(),
            join_stats: JoinStats::default(),
            suspended: None,
        }
    }

    /// Add a core with its bus and clock. Ids are assigned in order and must match the bus's
    /// `CoreId`. The CPU is expected to have been reset by the caller.
    pub fn add_core(&mut self, cpu: Box<dyn Cpu>, bus: SystemBus, hz: u64) -> CoreId {
        assert!(hz > 0, "the clock must be positive");
        let id = CoreId(self.cores.len() as u8);
        assert_eq!(bus.core(), id, "bus core id must match its index");
        let mut bus = bus;
        if let Some(f) = &self.edge_signal {
            bus.set_yield_edge(Some(f.clone()));
            bus.arm_yield_edge(false);
        }
        self.cores.push(Core {
            cpu,
            bus,
            hz,
            cycles: 0,
            state: CoreState::Running,
            ahead: None,
            wait: (0, 0),
        });
        self.stats.executed.push(0);
        id
    }

    /// The quantum, ns.
    pub fn quantum_ns(&self) -> u64 {
        self.quantum_ns
    }

    /// Change the quantum.
    pub fn set_quantum_ns(&mut self, quantum_ns: u64) {
        assert!(quantum_ns > 0);
        self.quantum_ns = quantum_ns;
    }

    /// Let each core's turn run past its quantum to the first stop point of its instruction
    /// stream, by at most `overrun` instructions ([`Budget::overrun`]), and never
    /// past the next event due on the timeline: an event already scheduled when a core's turn
    /// starts is never seen late. Not machine state: the board sets it (0, the default, keeps
    /// every budget exact).
    pub fn set_overrun(&mut self, overrun: u64) {
        self.overrun = overrun;
    }

    /// Solo runs: when exactly one core is running at a quantum's start and the
    /// quantum is shorter than `solo_ns`, that core runs for up to `solo_ns` instead (still
    /// ending at the next due event), and yields ([`cpu_api::Bus::yield_requested`]) after the
    /// first MMR access that leaves an event due before that end; the quantum then ends where
    /// the core stopped. No other core runs in such a quantum, and an idle or halted core changes
    /// only when an event fires, so every event fires no later than in a quantum of the short
    /// length, and one the running core schedules for another core fires within an instruction
    /// of its cause instead of up to a quantum later (`docs/devices/bridge.md`). Only for cores
    /// that honour the yield (the `cpu-bf` interpreter and translator). 0 turns it off.
    pub fn set_solo_ns(&mut self, solo_ns: u64) {
        self.solo_ns = solo_ns;
    }

    /// Observe events as they fire.
    pub fn set_event_hook(&mut self, hook: Option<EventHook>) {
        self.event_hook = hook;
    }

    /// A flag a device raises at an edge another core must see without a quantum's delay (the
    /// bridge's transfer start). In a turn where no earlier core is running, the core
    /// yields after the access that raised it ([`cpu_api::Bus::yield_requested`]) and the
    /// quantum ends there, so the later cores run only up to the edge and the board can choose
    /// the next quantum knowing of it. Raised while an earlier core already ran its turn, the
    /// flag only clears: that core cannot be wound back, so the edge waits for the quantum's
    /// end. Not state: the machine clears the flag around every turn.
    pub fn set_edge_signal(&mut self, flag: Option<Rc<Cell<bool>>>) {
        // Every bus holds the flag, disarmed; a turn that may end early arms its bus.
        for c in &mut self.cores {
            c.bus.set_yield_edge(flag.clone());
            c.bus.arm_yield_edge(false);
        }
        self.edge_signal = flag;
    }

    /// Let the next quantum run up to `turns` more with it when all but one of the running cores
    /// are parked ([`Cpu::parked`]): that core runs them in one [`Cpu::run_turns`], and the parked
    /// ones pass theirs at once. The machine ends the run in the quantum in which an access does
    /// something acted on between turns ([`cpu_api::Bus::turns_over`]) and short of the next due
    /// event, so every core, device and event is as after separate quanta
    /// (`docs/interfaces.md`, "Turns run together"). The caller answers for what it does itself
    /// between quanta: it allows none it would act on, and gives [`Machine::set_turn_mark`] what
    /// an access may change of it. Not state; 0 (the default) turns it off.
    pub fn set_turns(&mut self, turns: u64) {
        self.turns = turns;
    }

    /// A number that changes whenever the running core's accesses change something the caller
    /// of [`Machine::run_quantum`] acts on between quanta: quanta run together
    /// ([`Machine::set_turns`]) end with the one it changed in.
    pub fn set_turn_mark(&mut self, mark: Option<TurnMark>) {
        for c in &mut self.cores {
            c.bus.set_turn_mark(mark.clone());
        }
    }

    /// Observe each core's turn: the [`TurnProbe`] runs before and after `Cpu::run`.
    /// Diagnostics only (the board's `EMU_XY_SCHEDPROF` times the turns with it).
    pub fn set_turn_probe(&mut self, probe: Option<TurnProbe>) {
        self.turn_probe = probe;
    }

    /// The scheduling counters.
    pub fn stats(&self) -> &MachineStats {
        &self.stats
    }

    /// How often quanta were run together.
    pub fn join_stats(&self) -> JoinStats {
        self.join_stats
    }

    /// Global time, ns.
    pub fn now_ns(&self) -> u64 {
        self.timeline.now()
    }

    /// The timeline (events pending).
    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// Put `t` in place of the timeline, returning the old one; between quanta only. The clock
    /// must not go back (a board's reset puts a timeline at the same time, `docs/board.md`
    /// "Resets"); the cores' clocks are left alone.
    pub fn replace_timeline(&mut self, t: Timeline) -> Timeline {
        assert!(self.suspended.is_none(), "a quantum is suspended");
        assert!(t.now() >= self.timeline.now(), "time runs forward");
        std::mem::replace(&mut *self.timeline, t)
    }

    /// Mark a core running (a core reset out of a halt or idle).
    pub fn set_running(&mut self, id: CoreId) {
        let c = &mut self.cores[id.0 as usize];
        (c.state, c.ahead, c.wait) = (CoreState::Running, None, (0, 0));
    }

    /// Number of cores.
    pub fn core_count(&self) -> usize {
        self.cores.len()
    }

    /// A core's CPU.
    pub fn cpu(&self, id: CoreId) -> &dyn Cpu {
        &*self.cores[id.0 as usize].cpu
    }

    /// A core's CPU, mutably.
    pub fn cpu_mut(&mut self, id: CoreId) -> &mut dyn Cpu {
        &mut *self.cores[id.0 as usize].cpu
    }

    /// A core's bus.
    pub fn bus(&self, id: CoreId) -> &SystemBus {
        &self.cores[id.0 as usize].bus
    }

    /// A core's bus, mutably. Any event scheduled through it outside a quantum must go
    /// through [`Machine::with_bus`] so it lands on the machine's timeline.
    pub fn bus_mut(&mut self, id: CoreId) -> &mut SystemBus {
        &mut self.cores[id.0 as usize].bus
    }

    /// Run `f` on a bus with the machine's timeline lent to it (for resets and wiring that
    /// schedule events).
    pub fn with_bus<R>(&mut self, id: CoreId, f: impl FnOnce(&mut SystemBus) -> R) -> R {
        let core = &mut self.cores[id.0 as usize];
        debug_assert!(core.bus.timeline().is_empty());
        core.bus.swap_timeline(&mut self.timeline);
        let r = f(&mut core.bus);
        core.bus.swap_timeline(&mut self.timeline);
        r
    }

    /// Run `f` on a core's CPU and its bus together, the timeline lent as in
    /// [`Machine::with_bus`]; nothing runs and no time passes (the pre-translation pass,
    /// `cpu-bf`'s `Translator::precompile`, fetches code through the bus this way).
    pub fn with_core<R>(
        &mut self,
        id: CoreId,
        f: impl FnOnce(&mut dyn Cpu, &mut SystemBus) -> R,
    ) -> R {
        let core = &mut self.cores[id.0 as usize];
        debug_assert!(core.bus.timeline().is_empty());
        core.bus.swap_timeline(&mut self.timeline);
        let r = f(&mut *core.cpu, &mut core.bus);
        core.bus.swap_timeline(&mut self.timeline);
        r
    }

    /// A core's state.
    pub fn core_state(&self, id: CoreId) -> CoreState {
        self.cores[id.0 as usize].state
    }

    /// Cycles elapsed on a core's clock since reset (executed plus idle).
    pub fn core_cycles(&self, id: CoreId) -> u64 {
        self.cores[id.0 as usize].cycles
    }

    /// A core's clock, Hz.
    pub fn core_hz(&self, id: CoreId) -> u64 {
        self.cores[id.0 as usize].hz
    }

    /// Reset every device of every bus (lending the timeline) and mark every core running.
    /// Does not reset the CPUs or the clock.
    pub fn reset_devices(&mut self) {
        for i in 0..self.cores.len() {
            self.with_bus(CoreId(i as u8), |b| b.reset_devices());
            self.cores[i].state = CoreState::Running;
        }
    }

    /// Whether a breakpoint or a step left a quantum suspended (the next `run_quantum`
    /// finishes it).
    pub fn mid_quantum(&self) -> bool {
        self.suspended.is_some()
    }

    /// One quantum, or the rest of a suspended one.
    pub fn run_quantum(&mut self) -> Progress {
        self.quantum(None)
    }

    /// As [`Machine::run_quantum`], with `core`'s next instruction run as a single step: its
    /// turn runs with the `Step` trap slot armed on every address but its pc and returns
    /// [`Progress::Stepped`] after that one instruction (or after the turn, if the
    /// instruction ended it), the quantum suspended there. Cores before it may run their
    /// turns first and stop at breakpoints; if the core has no turn left in this quantum the
    /// quantum completes and the caller asks again (GDB's `scheduler-locking off`,
    /// `docs/gdb.md`). The schedule is the uninterrupted run's. A core without traps (`Cpu::set_traps` answers `false`) runs one instruction,
    /// and a turn-end window it is in may then run longer than unsplit.
    pub fn run_quantum_stepping(&mut self, core: CoreId) -> Progress {
        self.quantum(Some(core.0 as usize))
    }

    fn quantum(&mut self, step: Option<usize>) -> Progress {
        let s = match self.suspended.take() {
            Some(s) => s,
            None => {
                let now = self.timeline.now();
                self.stats.quanta += 1;
                let solo = self.solo_ns > self.quantum_ns
                    && self.cores.iter().filter(|c| c.running()).count() == 1;
                let len = if solo { self.solo_ns } else { self.quantum_ns };
                let mut q_end = now.saturating_add(len);
                if let Some(due) = self.timeline.peek_due() {
                    q_end = q_end.min(due.max(now));
                }
                if solo {
                    self.stats.solo_quanta += 1;
                }
                let s = Suspended {
                    now,
                    q_end,
                    solo,
                    core: 0,
                    cap: None,
                };
                if self.turns > 0 && step.is_none() && !solo {
                    match self.join_turns(s) {
                        Ok(s) => s,
                        Err(p) => return p,
                    }
                } else {
                    s
                }
            }
        };
        let (now, solo) = (s.now, s.solo);
        let mut q_end = s.q_end;
        for i in s.core..self.cores.len() {
            if !self.cores[i].running() {
                continue;
            }
            let hz = self.cores[i].hz;
            let target = ns_to_cycles_ceil(q_end, hz);
            let have = self.cores[i].cycles;
            let resumed = if i == s.core { s.cap } else { None };
            let (cap, budget) = match resumed {
                None if target <= have => {
                    if self.cores[i].ahead.is_none() {
                        continue;
                    }
                    match self.lead_turn(i, target) {
                        // The turn is over at a place the core has passed.
                        None => continue,
                        // It goes on from where the core stands, in the turn-end window.
                        Some((cap, Ok(left))) => {
                            let b = Budget {
                                cycles: left.min(1),
                                instructions: u64::MAX,
                                overrun: left.saturating_sub(1),
                            };
                            (cap, b)
                        }
                        Some((_, Err(exit))) => {
                            self.end_turn(i, target, exit, solo, false, now, &mut q_end);
                            continue;
                        }
                    }
                }
                None => {
                    if let Some(Lead { exit, .. }) = self.cores[i].ahead.take() {
                        if exit != Exit::Budget {
                            self.end_turn(i, target, exit, solo, false, now, &mut q_end);
                            continue;
                        }
                    }
                    // The overrun stops short of the next due event (as it is now: an event
                    // the core before this one scheduled counts), so only events scheduled
                    // during this turn can be seen late, by at most `overrun` instructions
                    // (`docs/devices/bridge.md`).
                    let over = match self.timeline.peek_due() {
                        Some(due) => ns_to_cycles_floor(due, hz).saturating_sub(target),
                        None => u64::MAX,
                    };
                    let cap = self.overrun.min(over);
                    (cap, Budget::cycles(target - have).with_overrun(cap))
                }
                // Resumed before the cycle budget was used: the rest of it, the same cap.
                Some(cap) if have < target => {
                    (cap, Budget::cycles(target - have).with_overrun(cap))
                }
                // Resumed inside the turn-end window: the core stopped at a trap before a
                // stop point and before the cap, so `left >= 1` instructions remain. One cycle
                // of budget runs the next instruction unconditionally (a zero cycle budget
                // turns the rule off), then the window goes on to the same stop point.
                Some(cap) => {
                    let left = cap.saturating_sub(have - target);
                    if left == 0 {
                        self.end_turn(i, target, Exit::Budget, solo, false, now, &mut q_end);
                        continue;
                    }
                    let b = Budget {
                        cycles: 1,
                        instructions: u64::MAX,
                        overrun: left - 1,
                    };
                    (cap, b)
                }
            };
            let stepping = step == Some(i);
            // The edge signal is armed only while no earlier core is running: one that ran its
            // turn to `q_end` cannot be wound back to an earlier quantum end.
            let edge = self.edge_signal.is_some() && self.cores[..i].iter().all(|c| !c.running());
            if let Some(f) = &self.edge_signal {
                f.set(false);
            }
            let core = &mut self.cores[i];
            // The pc and the instruction count before the turn serve a step only (three calls
            // through the core's `dyn Cpu` saved per turn otherwise).
            let (pc, before) = if stepping {
                (core.cpu.regs().pc, core.cpu.instructions())
            } else {
                (0, None)
            };
            let mut budget = budget;
            let armed = stepping && core.cpu.set_traps(TrapSlot::Step, step_traps(pc));
            if stepping && !armed {
                budget.instructions = 1;
            }
            debug_assert!(core.bus.timeline().is_empty());
            core.bus.swap_timeline(&mut self.timeline);
            let ddr = core.bus.take_ddr_dma_bytes();
            core.cpu.note_ddr_dma(ddr, now);
            let streams = core.bus.ddr_stream_rate(now);
            core.cpu.note_ddr_streams(streams);
            core.bus.begin_turn(now, hz, core.cycles);
            if solo {
                core.bus.set_yield_before(Some(q_end));
            }
            if edge {
                // The bus holds the flag (`set_edge_signal`), lowered just above.
                core.bus.arm_yield_edge(true);
            }
            if let Some(p) = self.turn_probe.as_mut() {
                p(i, false);
            }
            let (used, exit) = core.cpu.run(&mut core.bus, budget);
            if let Some(p) = self.turn_probe.as_mut() {
                p(i, true);
            }
            core.bus.end_turn();
            if solo {
                core.bus.set_yield_before(None);
            }
            let edged = edge && self.edge_signal.as_ref().is_some_and(|f| f.replace(false));
            if edge {
                core.bus.arm_yield_edge(false);
            }
            if armed {
                core.cpu.set_traps(TrapSlot::Step, Traps::EMPTY);
            }
            core.bus.swap_timeline(&mut self.timeline);
            core.cycles += used;
            self.stats.executed[i] += used;
            if stepping || matches!(exit, Exit::Breakpoint(_)) {
                let here = Suspended {
                    now,
                    q_end,
                    solo,
                    core: i,
                    cap: Some(cap),
                };
                let step = Step {
                    on: stepping,
                    armed,
                    pc,
                    before,
                };
                if let Some(p) = self.stop_in_turn(here, exit, step, target) {
                    return p;
                }
            }
            self.end_turn(i, target, exit, solo, edged, now, &mut q_end);
            if stepping {
                self.suspended = Some(Suspended {
                    now,
                    q_end,
                    solo,
                    core: i + 1,
                    cap: None,
                });
                return Progress::Stepped {
                    core: CoreId(i as u8),
                };
            }
        }
        self.timeline.set_now(q_end);
        // Idle cores idled to the quantum's end: catch them up before the events that may wake
        // them fire, or a woken core would run its idle time as instructions.
        self.catch_up_idle();
        self.fire_due();
        if self.cores.iter().any(Core::running) {
            return Progress::Ran;
        }
        if self.cores.iter().any(|c| c.state == CoreState::Idle) {
            if let Some(due) = self.timeline.peek_due() {
                self.timeline.set_now(due);
                self.catch_up_idle();
                self.stats.skips += 1;
                return Progress::TimeSkipped { to: due };
            }
        }
        Progress::Stuck
    }

    /// Core `i`'s turn to `target`, which the core has run past: `None` when it is over, else its
    /// cap and what is left of it from where the core stands: the cycles to its hard end (0: only
    /// what was begun), or how it ends there. The core is no longer ahead then.
    fn lead_turn(&mut self, i: usize, target: u64) -> Option<(u64, Result<u64, Exit>)> {
        let due = self.timeline.peek_due();
        let c = &mut self.cores[i];
        let lead = c.ahead.as_mut()?;
        let over = due.map_or(u64::MAX, |due| {
            ns_to_cycles_floor(due, c.hz).saturating_sub(target)
        });
        let cap = self.overrun.min(over);
        if lead.passes(target, cap) {
            return None;
        }
        let exit = lead.exit;
        c.ahead = None;
        Some((
            cap,
            match exit {
                Exit::Budget => Ok((target + cap).saturating_sub(c.cycles)),
                exit => Err(exit),
            },
        ))
    }

    /// Whether a core stands where [`Machine::run_ahead`] may do something.
    #[inline]
    pub fn may_run_ahead(&mut self) -> bool {
        // Beside parked cores a core's quanta run together, its device accesses too.
        if self.follower_parked() && !self.is_ahead() {
            return false;
        }
        let mut any = false;
        for c in self
            .cores
            .iter_mut()
            .filter(|c| c.running() && c.ahead.is_none())
        {
            if c.wait.0 > 0 {
                c.wait.0 -= 1;
            } else {
                any = true;
            }
        }
        any
    }

    /// Whether a core has run ahead of the machine's time.
    #[inline]
    pub fn is_ahead(&self) -> bool {
        self.cores.iter().any(|c| c.ahead.is_some())
    }

    /// Before a quantum: let the running cores run ahead of the machine's time
    /// ([`cpu_api::Cpu::run_ahead`]), short of `until_ns` and of the next due event, each only as far
    /// as nothing outside it can act on it. A core stops before it acts on anything but its own RAM,
    /// so the others see it where the schedule has it, and its turns up to there cost nothing: the
    /// schedule, and every state at the end of a quantum that no core is ahead of, are as without
    /// (`docs/interfaces.md`, "A core that runs ahead").
    ///
    /// A core runs ahead as far as every other running core has done nothing yet, steady reads
    /// included. `closed` tells of each core whether, besides, no other core can act on it before the
    /// next due event, whatever it does, until it accesses a device itself: such a core runs on
    /// alone, up to its next access.
    ///
    /// `same_ns`: up to when the caller keeps the quantum as it is while no core accesses a device.
    /// A core is given its turns only up to there.
    pub fn run_ahead(&mut self, until_ns: u64, same_ns: u64, closed: &[bool]) {
        if self.suspended.is_some()
            || self.turn_probe.is_some()
            || self.overrun == 0
            || self.cores.iter().any(|c| c.running() && !c.cpu.leads())
        {
            return;
        }
        let now = self.timeline.now();
        let end = self
            .timeline
            .peek_due()
            .map_or(until_ns, |d| d.min(until_ns));
        // Three quanta short, as in `turns_room`: the turn that meets the event is an ordinary one.
        let end = end.saturating_sub(3 * self.quantum_ns);
        let mut gained = 0;
        // (the bound: two cores that poll each other's pins go on in turns, here to the end)
        for _ in 0..1000 {
            let mut some = 0;
            for i in 0..self.cores.len() {
                some += self.lead(i, now, end, same_ns, closed.get(i) == Some(&true));
            }
            if some == 0 {
                break;
            }
            gained += some;
        }
        let step = ns_to_cycles_floor(self.quantum_ns, self.cores[0].hz);
        for c in self.cores.iter_mut().filter(|c| c.running()) {
            if gained < 4 * step {
                let n = (c.wait.1 * 2).clamp(4, 64);
                c.wait = (n, n);
            } else {
                c.wait = (0, 0);
            }
        }
    }

    /// Whether a quantum is a whole number of cycles: then every quantum's end is that many cycles
    /// after the last one's, wherever in a cycle the first one starts.
    fn whole_quanta(&self, hz: u64) -> bool {
        (u128::from(self.quantum_ns) * u128::from(hz)) % crate::clock::NS_PER_S == 0
    }

    /// Let core `i` run ahead up to `end` ([`Machine::run_ahead`]): the cycles it ran.
    fn lead(&mut self, i: usize, now: u64, end: u64, same: u64, closed: bool) -> u64 {
        let c = &self.cores[i];
        if !c.running() || c.ahead.is_some_and(|l| l.exit != Exit::Budget) || c.ddr_dma_untold() {
            return 0;
        }
        // How far the others have come without doing anything: what stands on the timeline is all
        // that can happen before.
        let mut quiet = end.min(same);
        for (k, o) in self.cores.iter().enumerate() {
            if k != i && o.running() {
                let far = o.ahead.is_some_and(|l| l.exit == Exit::Budget);
                quiet = quiet.min(if far { ns_floor(o.cycles, o.hz) } else { now });
            }
        }
        let mut end = end;
        if let Some(edge) = c.bus.ddr_stream_edge(now) {
            end = end.min(edge);
            quiet = quiet.min(edge);
        }
        let step = ns_to_cycles_floor(self.quantum_ns, c.hz).max(1);
        let room = |end: u64| ns_to_cycles_floor(end, c.hz).saturating_sub(c.cycles);
        let (alone, room) = match (room(quiet), room(end)) {
            (q, _) if q >= 2 * step => (false, q),
            // (where it stands it would stop again, but at a steady read)
            (_, e) if closed && e >= 4 * step => (true, e),
            _ => return 0,
        };
        if c.ahead.is_some_and(|l| l.held) {
            return 0;
        }
        // Nothing new can come before `quiet`, so the quanta up to there are the machine's own and
        // the core's turns can be given, unless it stands past the end of the one it is in.
        let turns = if alone || self.overrun > step || !self.whole_quanta(c.hz) {
            None
        } else {
            let first = ns_to_cycles_ceil(now + self.quantum_ns, c.hz);
            let after = |n: u64| first + (n + 1).saturating_sub(first).div_ceil(step) * step;
            // The first turn that is not over, if it begins where the core stands.
            let mut next = after(c.cycles);
            if let Some(mut l) = c.ahead {
                next = after(l.stop);
                while next <= c.cycles && l.passes(next, self.overrun) {
                    next = after(l.stop);
                }
            }
            let last = c.cycles + room - self.overrun;
            (next > c.cycles && next <= last).then(|| Turns {
                step,
                step_ns: self.quantum_ns,
                left: (last - next) / step,
                end: next - c.cycles,
                ..Turns::default()
            })
        };
        if turns.is_none() && c.ahead.is_some_and(|l| l.read) {
            return 0;
        }
        // Where the turns end is not known, the core notes each place where one at its cap could.
        let over = if turns.is_some() { self.overrun } else { 0 };
        let c = &mut self.cores[i];
        debug_assert!(c.bus.timeline().is_empty());
        c.bus.swap_timeline(&mut self.timeline);
        let streams = c.bus.ddr_stream_rate(now);
        c.cpu.note_ddr_streams(streams);
        c.bus.begin_turn(now, c.hz, c.cycles);
        c.bus.set_ahead(Some(turns.is_some()));
        let a = c.cpu.run_ahead(&mut c.bus, room - over, over, turns);
        let read = c.bus.set_ahead(None);
        c.bus.end_turn();
        c.bus.swap_timeline(&mut self.timeline);
        let Some(a) = a else {
            return 0;
        };
        let through = match turns {
            Some(t) => a.used >= t.end + t.left * step,
            None => {
                let last = a.cuts.iter().flatten().last().map_or(a.stop, |&at| at);
                a.used >= room && last == a.used
            }
        };
        let from = c.cycles;
        let mut lead = c.ahead.unwrap_or(Lead {
            stop: from,
            cuts: [None; 2 * AHEAD_CUTS],
            exit: a.exit,
            read,
            held: false,
        });
        if a.stop > 0 {
            lead.stop = from + a.stop;
            lead.cuts = [None; 2 * AHEAD_CUTS];
        }
        let mut n = 0;
        for k in 0..lead.cuts.len() {
            if let Some(at) = lead.cuts[k].take() {
                lead.cuts[n] = Some(at);
                n += 1;
            }
        }
        for at in a.cuts.into_iter().flatten() {
            lead.cuts[n] = Some(from + at);
            n += 1;
        }
        // (no room for what one more run may pass)
        lead.held = !read && !through || n > AHEAD_CUTS;
        (lead.exit, lead.read) = (a.exit, read);
        c.ahead = Some(lead);
        c.cycles += a.used;
        self.stats.executed[i] += a.used;
        self.join_stats.leads += 1;
        self.join_stats.lead_cycles += a.used;
        self.join_stats.vain += u64::from(a.used < 3 * step);
        a.used
    }

    /// Whether a core after the first running one is parked (`Cpu::parked`): without one no quanta
    /// are ever run together, so a caller need not work out how many it would allow
    /// ([`Machine::set_turns`]).
    #[inline]
    pub fn follower_parked(&self) -> bool {
        self.is_ahead()
            || self.on_end
                && self
                    .cores
                    .iter()
                    .find(|c| c.running())
                    .is_some_and(|c| c.cpu.joins_turns())
                && self
                    .cores
                    .iter()
                    .skip(1)
                    .any(|c| c.running() && c.cpu.parked())
    }

    /// The one running core that is not parked, when the others come after it in turn order, all
    /// cores run a whole number of cycles a quantum, and none has DMA traffic to be told of
    /// besides that one: (its index, its cycles a quantum, how many quanta may follow `s`). A core
    /// that has run ahead counts as parked for the turns it is through with; no index: every
    /// running core has.
    fn turns_room(&self, s: &Suspended) -> Option<(Option<usize>, u64, u64)> {
        let q = self.quantum_ns;
        if self.turn_probe.is_some() {
            return None;
        }
        let mut lead = None;
        let mut most = self.turns;
        let led = self.is_ahead();
        for (i, c) in self.cores.iter().enumerate() {
            let whole = self.whole_quanta(c.hz);
            match (c.running(), lead) {
                (false, _) => {}
                _ if !whole => return None,
                (true, _) if c.ahead.is_some() => {
                    // Its turns are over that end by its last stop point. (An interrupt may wait for
                    // it there: one that came inside its last instruction, as in a turn.)
                    let first = ns_to_cycles_ceil(s.q_end, c.hz);
                    let stop = c.ahead.map_or(0, |l| l.stop);
                    let step = ns_to_cycles_floor(q, c.hz).max(1);
                    if stop < first {
                        return None;
                    }
                    most = most.min((stop - first) / step);
                }
                (true, l) if (l.is_some() || led) && c.cpu.parked() && !c.ddr_dma_untold() => {}
                (true, None) => lead = Some(i),
                (true, Some(_)) => return None,
            }
        }
        // Each quantum run together ends at least one more (and the part of a cycle an event may
        // be due in) before the next due event: the turn-end rule's cap is then never cut short,
        // and the quantum that meets the event (this one, when it is cut short by it) is an
        // ordinary one.
        let mut room = most;
        if let Some(due) = self.timeline.peek_due() {
            room = room.min((due.saturating_sub(s.now) / q).saturating_sub(3));
        }
        let Some(lead) = lead else {
            return (room > 0).then_some((None, 0, room));
        };
        let c = &self.cores[lead];
        let step = ns_to_cycles_floor(q, c.hz);
        if step == 0 || self.overrun > step || !c.cpu.joins_turns() {
            return None;
        }
        if let Some(edge) = c.bus.ddr_stream_edge(s.now) {
            room = room.min((edge - s.now - 1) / q);
        }
        (room > 0).then_some((Some(lead), step, room))
    }

    /// Run quanta together ([`Machine::set_turns`]) from the start of the quantum `s`: the quantum
    /// the run ended in, for [`Machine::quantum`] to go on with after the lead core's turn; `s`
    /// itself when none can be joined.
    fn join_turns(&mut self, s: Suspended) -> Result<Suspended, Progress> {
        let Some((lead, step, room)) = self.turns_room(&s) else {
            return Ok(s);
        };
        let q = self.quantum_ns;
        let Some(lead) = lead else {
            // Nothing runs: time passes. (No event is due: `run_ahead` stops short of one.)
            let now = s.now + room * q;
            self.stats.quanta += room;
            self.join_stats.quanta += room;
            self.join_stats.runs += 1;
            self.timeline.set_now(now);
            self.pass_parked(None, s, room);
            return Ok(Suspended {
                now,
                q_end: now + q,
                ..s
            });
        };
        let hz = self.cores[lead].hz;
        let have = self.cores[lead].cycles;
        // The first quantum the core has a cycle to run in: it may stand past the ends of some.
        let first = ns_to_cycles_ceil(s.q_end, hz);
        let ahead = if have < first {
            0
        } else {
            (have - first) / step + 1
        };
        if ahead >= room {
            return Ok(s);
        }
        let mut turns = Turns {
            step,
            step_ns: q,
            left: room - ahead,
            end: first + ahead * step - have,
            start_ns: s.now + ahead * q,
            ..Turns::default()
        };
        let edge = self.edge_signal.is_some() && self.cores[..lead].iter().all(|c| !c.running());
        if let Some(f) = &self.edge_signal {
            f.set(false);
        }
        let cap = self.overrun;
        let core = &mut self.cores[lead];
        debug_assert!(core.bus.timeline().is_empty());
        core.bus.swap_timeline(&mut self.timeline);
        let ddr = core.bus.take_ddr_dma_bytes();
        core.cpu.note_ddr_dma(ddr, turns.start_ns);
        let streams = core.bus.ddr_stream_rate(turns.start_ns);
        core.cpu.note_ddr_streams(streams);
        core.bus.begin_turn(turns.start_ns, hz, have);
        core.bus.arm_yield_edge(edge);
        core.bus.begin_turns();
        let budget = Budget::cycles(turns.end).with_overrun(cap);
        let (used, exit) = core.cpu.run_turns(&mut core.bus, budget, &mut turns);
        core.bus.end_turns();
        core.bus.end_turn();
        let edged = edge && self.edge_signal.as_ref().is_some_and(|f| f.replace(false));
        core.bus.arm_yield_edge(false);
        core.bus.swap_timeline(&mut self.timeline);
        core.cycles += used;
        self.stats.executed[lead] += used;
        self.join_stats.core_runs += turns.begun;
        self.join_stats.overruns += turns.overruns;
        self.join_stats.overrun_cycles += turns.overrun_cycles;
        self.join_stats.overrun_max = self.join_stats.overrun_max.max(turns.overrun_max);
        // The quantum the run ended in; the ones before it are over.
        let done = (turns.start_ns - s.now) / q;
        let now = turns.start_ns;
        let mut q_end = now + q;
        self.stats.quanta += done;
        self.join_stats.quanta += done;
        self.join_stats.runs += 1;
        self.timeline.set_now(now);
        self.pass_parked(Some(lead), s, done);
        let here = Suspended {
            now,
            q_end,
            solo: false,
            core: lead,
            cap: Some(cap),
        };
        let target = first + done * step;
        if matches!(exit, Exit::Breakpoint(_)) {
            let step = Step {
                on: false,
                armed: false,
                pc: 0,
                before: None,
            };
            if let Some(p) = self.stop_in_turn(here, exit, step, target) {
                return Err(p);
            }
        }
        self.end_turn(lead, target, exit, false, edged, now, &mut q_end);
        Ok(Suspended {
            q_end,
            core: lead + 1,
            cap: None,
            ..here
        })
    }

    /// The parked cores' turns of the first `quanta` quanta from `s` on.
    fn pass_parked(&mut self, lead: Option<usize>, s: Suspended, quanta: u64) {
        if quanta == 0 {
            return;
        }
        let q = self.quantum_ns;
        for (i, c) in self.cores.iter_mut().enumerate() {
            if Some(i) == lead || !c.running() || c.ahead.is_some() {
                continue;
            }
            let step = ns_to_cycles_floor(q, c.hz);
            let first = ns_to_cycles_ceil(s.q_end, c.hz);
            let last = first + (quanta - 1) * step;
            if last <= c.cycles {
                continue;
            }
            let skipped = if c.cycles < first {
                0
            } else {
                (c.cycles - first) / step + 1
            };
            let (turns, cycles) = (quanta - skipped, last - c.cycles);
            c.cpu.skip_parked(turns, cycles, s.now + skipped * q, q);
            c.cycles = last;
            self.stats.executed[i] += cycles;
            self.join_stats.core_runs += turns;
        }
    }

    /// A turn that ended at a trap, or that ran a step: `Some` when the quantum is suspended
    /// inside it (`here`), at a breakpoint or after the step. Out of line: a plain turn never
    /// comes here.
    #[cold]
    #[inline(never)]
    fn stop_in_turn(
        &mut self,
        here: Suspended,
        exit: Exit,
        step: Step,
        target: u64,
    ) -> Option<Progress> {
        let core = CoreId(here.core as u8);
        let c = &self.cores[here.core];
        // Whether the stepped instruction ran.
        let ran = || match (step.before, c.cpu.instructions()) {
            (Some(a), Some(b)) => b != a,
            _ => c.cpu.regs().pc != step.pc,
        };
        let p = match exit {
            // A trap before the stepped instruction ran is a breakpoint at its pc.
            Exit::Breakpoint(bp) if !step.on || (bp == step.pc && !ran()) => {
                Progress::Breakpoint { core, pc: bp }
            }
            Exit::Breakpoint(_) => Progress::Stepped { core },
            // The fallback's one instruction, inside the turn.
            Exit::Budget if step.on && !step.armed && c.cycles < target => {
                Progress::Stepped { core }
            }
            _ => return None,
        };
        self.suspended = Some(here);
        Some(p)
    }

    /// Core `i`'s turn ended with `exit` (not a breakpoint): its state, the turn's counters,
    /// and a solo or edge yield's new quantum end (`edged`: the armed edge signal was raised).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn end_turn(
        &mut self,
        i: usize,
        target: u64,
        exit: Exit,
        solo: bool,
        edged: bool,
        now: u64,
        q_end: &mut u64,
    ) {
        let core = &mut self.cores[i];
        self.on_end = core.cycles == target;
        if core.cycles > target {
            let late = core.cycles - target;
            self.join_stats.overruns += 1;
            self.join_stats.overrun_cycles += late;
            self.join_stats.overrun_max = self.join_stats.overrun_max.max(late);
        }
        if (solo || edged) && matches!(exit, Exit::Budget) && core.cycles < target {
            // yielded: the quantum ends where the core stopped (the only running core, or the
            // first one, at the edge)
            *q_end = cycles_to_ns_ceil(core.cycles, core.hz).clamp(now, *q_end);
            if edged {
                self.stats.edge_yields += 1;
            } else {
                self.stats.solo_yields += 1;
            }
        }
        self.join_stats.core_runs += 1;
        match exit {
            Exit::Budget | Exit::Breakpoint(_) => {}
            Exit::Idle => core.state = CoreState::Idle,
            Exit::Halt(_) | Exit::Fault(_) => core.state = CoreState::Halted(exit),
        }
    }

    /// Run one core alone for `budget`, outside the quantum loop: the timeline is lent as
    /// [`Machine::run_quantum`] lends it, the cycles used are added to the core's clock and its
    /// state follows the exit as in a quantum (`Idle`, `Halted`; anything else leaves it
    /// running). Global time does not advance and no event fires; the next quantum catches up.
    /// For a debugger stepping one core with `Budget::ONE_INSTRUCTION` (`crates/gdb`).
    pub fn run_core(&mut self, id: CoreId, budget: Budget) -> (u64, Exit) {
        let core = &mut self.cores[id.0 as usize];
        debug_assert!(core.bus.timeline().is_empty());
        core.bus.swap_timeline(&mut self.timeline);
        let now = core.bus.timeline().now();
        core.bus.begin_turn(now, core.hz, core.cycles);
        let (used, exit) = core.cpu.run(&mut core.bus, budget);
        core.bus.end_turn();
        core.bus.swap_timeline(&mut self.timeline);
        core.cycles += used;
        core.state = match exit {
            Exit::Idle => CoreState::Idle,
            Exit::Halt(_) | Exit::Fault(_) => CoreState::Halted(exit),
            Exit::Budget | Exit::Breakpoint(_) => CoreState::Running,
        };
        (used, exit)
    }

    /// Run quanta until the clock reaches `until_ns`, or something stops the run.
    pub fn run_until(&mut self, until_ns: u64) -> Progress {
        let mut last = Progress::Ran;
        while self.timeline.now() < until_ns {
            last = self.run_quantum();
            if matches!(last, Progress::Stuck | Progress::Breakpoint { .. }) {
                break;
            }
        }
        last
    }

    fn fire_due(&mut self) {
        let now = self.timeline.now();
        let mut fired = 0usize;
        while let Some(ev) = self.timeline.pop_due(now) {
            fired += 1;
            assert!(fired <= EVENT_LIMIT, "event storm at {now} ns");
            if let Some(h) = self.event_hook.as_mut() {
                h(&FiredEvent {
                    time: now,
                    seq: ev.seq,
                    core: ev.core,
                    device: ev.device,
                    token: ev.token,
                });
            }
            self.with_bus(ev.core, |b| b.fire(ev.device, ev.token));
        }
        for c in &mut self.cores {
            if c.state == CoreState::Idle && c.bus.irq_dirty() {
                c.state = CoreState::Running;
            }
            // RAM written behind the core's back (DMA into code): a translating core drops the
            // translations it overlaps.
            c.bus.invalidate_ram_writes(c.cpu.as_mut());
        }
    }

    /// Idle cores' clocks follow global time.
    fn catch_up_idle(&mut self) {
        let now = self.timeline.now();
        for c in &mut self.cores {
            if c.state == CoreState::Idle {
                let elapsed = ns_to_cycles_floor(now, c.hz);
                if elapsed > c.cycles {
                    c.cpu.advance_idle(elapsed - c.cycles);
                    c.cycles = elapsed;
                }
            }
        }
    }

    /// The quantum a breakpoint or a step left suspended, if any (not in a snapshot).
    pub fn suspension(&self) -> Option<Suspension> {
        self.suspended.map(Suspension)
    }

    /// Put back a [`Machine::suspension`] taken with the snapshot just restored, so the next
    /// quantum resumes it as the machine it was taken from would have.
    pub fn set_suspension(&mut self, s: Option<Suspension>) {
        self.suspended = s.map(|s| s.0);
    }

    /// Serialize the timeline and every core (clock, cycles, state, bus, CPU).
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.snapshot_with(w, true)
    }

    /// [`Machine::snapshot`], with the buses' RAM regions left out when `ram` is false
    /// ([`SystemBus::snapshot_with`]): the rest of the machine, which an in-memory checkpoint
    /// keeps beside its own copy of the RAM ([`SystemBus::ram_regions`]). Read back only by
    /// [`Machine::restore_with`] with the same `ram`.
    pub fn snapshot_with(&self, w: &mut dyn Write, ram: bool) -> std::io::Result<()> {
        w.write_all(b"EMUXYMC1")?;
        w.put_u64(self.quantum_ns)?;
        self.timeline.write_to(w)?;
        w.put_u8(self.cores.len() as u8)?;
        for c in &self.cores {
            w.put_u64(c.hz)?;
            w.put_u64(c.cycles)?;
            write_state(w, c.state)?;
            let mut buf = Vec::new();
            c.bus.snapshot_with(&mut buf, ram)?;
            w.put_bytes(&buf)?;
            let mut buf = Vec::new();
            c.cpu.snapshot(&mut buf)?;
            w.put_bytes(&buf)?;
        }
        Ok(())
    }

    /// The inverse of `snapshot`, into a machine built the same way (same cores, buses,
    /// devices and ROM contents).
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.restore_with(r, true)
    }

    /// The inverse of [`Machine::snapshot_with`]: with `ram` false the RAM regions keep their
    /// bytes.
    pub fn restore_with(&mut self, r: &mut dyn Read, ram: bool) -> std::io::Result<()> {
        r.expect_tag(b"EMUXYMC1", "machine")?;
        self.suspended = None;
        self.quantum_ns = r.get_u64()?;
        *self.timeline = Timeline::read_from(r)?;
        let n = usize::from(r.get_u8()?);
        if n != self.cores.len() {
            return Err(invalid("machine: core count differs"));
        }
        for c in &mut self.cores {
            c.hz = r.get_u64()?;
            c.cycles = r.get_u64()?;
            c.state = read_state(r)?;
            (c.ahead, c.wait) = (None, (0, 0));
            let buf = r.get_bytes(1 << 40)?;
            let mut s = buf.as_slice();
            c.bus.restore_with(&mut s, ram)?;
            if !s.is_empty() {
                return Err(invalid("machine: bus left snapshot bytes"));
            }
            let buf = r.get_bytes(1 << 32)?;
            let mut s = buf.as_slice();
            c.cpu.restore(&mut s)?;
            if !s.is_empty() {
                return Err(invalid("machine: cpu left snapshot bytes"));
            }
        }
        Ok(())
    }
}

fn write_state(w: &mut dyn Write, s: CoreState) -> std::io::Result<()> {
    match s {
        CoreState::Running => w.put_u8(0),
        CoreState::Idle => w.put_u8(1),
        CoreState::Halted(exit) => {
            w.put_u8(2)?;
            write_exit(w, exit)
        }
    }
}

fn read_state(r: &mut dyn Read) -> std::io::Result<CoreState> {
    Ok(match r.get_u8()? {
        0 => CoreState::Running,
        1 => CoreState::Idle,
        2 => CoreState::Halted(read_exit(r)?),
        _ => return Err(invalid("machine: core state")),
    })
}

/// Serialize an [`Exit`].
pub fn write_exit(w: &mut dyn Write, e: Exit) -> std::io::Result<()> {
    match e {
        Exit::Budget => w.put_u8(0),
        Exit::Idle => w.put_u8(1),
        Exit::Halt(h) => {
            w.put_u8(2)?;
            w.put_u8(match h {
                HaltReason::ScriptEnd => 0,
                HaltReason::DoubleFault => 1,
                HaltReason::Emulation => 2,
            })
        }
        Exit::Breakpoint(pc) => {
            w.put_u8(3)?;
            w.put_u32(pc)
        }
        Exit::Fault(x) => {
            w.put_u8(4)?;
            w.put_u8(x.cause.code())?;
            w.put_u32(x.pc)?;
            w.put_u8(u8::from(x.addr.is_some()))?;
            w.put_u32(x.addr.unwrap_or(0))
        }
    }
}

/// The inverse of [`write_exit`].
pub fn read_exit(r: &mut dyn Read) -> std::io::Result<Exit> {
    Ok(match r.get_u8()? {
        0 => Exit::Budget,
        1 => Exit::Idle,
        2 => Exit::Halt(match r.get_u8()? {
            0 => HaltReason::ScriptEnd,
            1 => HaltReason::DoubleFault,
            2 => HaltReason::Emulation,
            _ => return Err(invalid("exit: halt reason")),
        }),
        3 => Exit::Breakpoint(r.get_u32()?),
        4 => {
            let cause = ExcCause::from_code(r.get_u8()?);
            let pc = r.get_u32()?;
            let has = r.get_u8()? != 0;
            let addr = r.get_u32()?;
            Exit::Fault(Exception {
                cause,
                pc,
                addr: has.then_some(addr),
            })
        }
        _ => return Err(invalid("exit: kind")),
    })
}

/// The `Step` slot for a core at `pc`: every address but `pc`.
fn step_traps(pc: u32) -> Traps {
    Traps {
        ranges: vec![(0, pc), (pc.saturating_add(1), u32::MAX)],
        addrs: Vec::new(),
    }
}
