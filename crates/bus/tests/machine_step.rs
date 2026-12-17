//! Breakpoints and single steps do not change the schedule (`docs/gdb.md`;
//! `docs/interfaces.md` determinism rules). Scripted cores, one periodic device per
//! core. A run split by traps, steps and resumes must leave the same log of executed
//! instructions and fired events, and the same machine snapshot, as the plain run of quanta to
//! the same time.

mod common;

use bus::{CoreId, FiredEvent, Machine, MemoryMap, Progress, SystemBus};
use common::{SplitMix64, Ticker};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{Budget, Bus, Cpu, Exit, Hooks, Ivg, Regs, TrapSlot, Traps, Width};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::rc::Rc;

/// The ticker on every core's bus: `CTL` (bit 0 starts it, bit 1 stops it), `CNT` at `+4`.
const TICK: u32 = 0x2004_3000;
const CTL: u32 = TICK;
const CNT: u32 = TICK + 4;

#[derive(Clone, Copy, Debug)]
enum Op {
    Nop,
    /// A stop point for the turn-end rule (as `plan::terminates`).
    Stop,
    /// An MMR read (a stop point); the value is logged.
    Rd(u32),
    /// An MMR write (a stop point).
    Wr(u32, u64),
    /// A taken jump to an op index (a stop point, as a taken loop-back).
    Jmp(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Insn { core: u8, pc: u32, val: u64 },
    Event { time: u64, core: u8, token: u64 },
}

type Log = Rc<RefCell<Vec<Entry>>>;

/// A scripted core with the cpu-bf turn-end rule (`interp::run_steps`): one cycle per
/// instruction, the end check before the yield check before the trap check.
struct Toy {
    id: u8,
    prog: Vec<Op>,
    regs: Regs,
    cycles: u64,
    traps: [Traps; 3],
    log: Log,
}

impl Toy {
    fn trapped(&self, pc: u32) -> bool {
        self.traps.iter().any(|t| t.contains(pc))
    }
}

impl Cpu for Toy {
    fn reset(&mut self, entry: u32) {
        self.regs = Regs::default();
        self.regs.pc = entry;
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        let over = if budget.cycles == 0 {
            0
        } else {
            budget.overrun
        };
        let hard = budget.cycles.saturating_add(over).min(budget.instructions);
        let (mut n, mut stop, mut mmr, mut reported) = (0u64, false, false, 0u64);
        let exit = loop {
            let soft = n >= budget.cycles;
            if (soft && (stop || over == 0 || n >= hard)) || n >= budget.instructions {
                break Exit::Budget;
            }
            if n > 0 && std::mem::take(&mut mmr) && bus.yield_requested() {
                break Exit::Budget;
            }
            let pc = self.regs.pc;
            if self.trapped(pc) {
                break Exit::Breakpoint(pc);
            }
            let mut next = pc + 2;
            let mut val = 0;
            stop = true;
            match self.prog[(pc / 2) as usize] {
                Op::Nop => stop = false,
                Op::Stop => {}
                Op::Rd(a) => {
                    bus.elapse(n - reported);
                    reported = n;
                    val = bus.read(a, Width::B4).unwrap();
                    mmr = true;
                }
                Op::Wr(a, v) => {
                    bus.elapse(n - reported);
                    reported = n;
                    bus.write(a, Width::B4, v).unwrap();
                    val = v;
                    mmr = true;
                }
                Op::Jmp(i) => next = i as u32 * 2,
            }
            self.log.borrow_mut().push(Entry::Insn {
                core: self.id,
                pc,
                val,
            });
            self.regs.pc = next;
            n += 1;
        };
        self.cycles += n;
        (n, exit)
    }

    fn raise(&mut self, _ivg: Ivg) {}
    fn lower(&mut self, _ivg: Ivg) {}
    fn regs(&self) -> &Regs {
        &self.regs
    }
    fn regs_mut(&mut self) -> &mut Regs {
        &mut self.regs
    }
    fn cycles(&self) -> u64 {
        self.cycles
    }
    fn advance_idle(&mut self, cycles: u64) {
        self.cycles += cycles;
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u32(self.regs.pc)?;
        w.put_u64(self.cycles)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.regs.pc = r.get_u32()?;
        self.cycles = r.get_u64()?;
        Ok(())
    }
    fn set_hooks(&mut self, _hooks: Hooks) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        self.traps[slot.index()] = traps;
        true
    }
    fn traps(&self, slot: TrapSlot) -> &Traps {
        &self.traps[slot.index()]
    }
}

/// The trap and step API under test, in one place.
mod api {
    use super::*;

    /// Arm `core`'s debugger traps at `set` (exact addresses).
    pub fn arm(m: &mut Machine, core: usize, set: &BTreeSet<u32>) {
        let traps = Traps::addrs(set.iter().copied());
        assert!(m
            .cpu_mut(CoreId(core as u8))
            .set_traps(TrapSlot::Debug, traps));
    }

    pub enum Stepped {
        /// The core executed its instruction (or its turn ended).
        Done,
        /// Another core stopped at a trap first.
        Trap(usize, u32),
        /// Nothing can run.
        Stuck,
        /// The core had no turn left in this quantum, which completed: ask again.
        Again,
    }

    /// One attempt to single-step `core`.
    pub fn step_once(m: &mut Machine, core: usize) -> Stepped {
        match m.run_quantum_stepping(CoreId(core as u8)) {
            Progress::Stepped { core: c } => {
                assert_eq!(c.0 as usize, core, "stepped the core asked for");
                Stepped::Done
            }
            Progress::Breakpoint { core, pc } => Stepped::Trap(core.0 as usize, pc),
            Progress::Stuck => Stepped::Stuck,
            Progress::Ran | Progress::TimeSkipped { .. } => Stepped::Again,
        }
    }
}

#[derive(Clone)]
struct CoreSpec {
    hz: u64,
    prog: Vec<Op>,
    period: u64,
}

#[derive(Clone)]
struct Spec {
    cores: Vec<CoreSpec>,
    quantum: u64,
    overrun: u64,
    solo: u64,
}

fn machine(spec: &Spec, log: &Log) -> Machine {
    let mut m = Machine::new(spec.quantum);
    m.set_overrun(spec.overrun);
    m.set_solo_ns(spec.solo);
    for (i, c) in spec.cores.iter().enumerate() {
        let mut bus = SystemBus::new(CoreId(i as u8), MemoryMap::bf703_with_ddr(0x1000));
        let t = Ticker::new(&format!("t{i}"), TICK, c.period, Ivg::SEC, None);
        bus.add_device(Box::new(t)).unwrap();
        let mut cpu = Toy {
            id: i as u8,
            prog: c.prog.clone(),
            regs: Regs::default(),
            cycles: 0,
            traps: [Traps::EMPTY, Traps::EMPTY, Traps::EMPTY],
            log: log.clone(),
        };
        cpu.reset(0);
        m.add_core(Box::new(cpu), bus, c.hz);
    }
    let l = log.clone();
    m.set_event_hook(Some(Box::new(move |e: &FiredEvent| {
        l.borrow_mut().push(Entry::Event {
            time: e.time,
            core: e.core.0,
            token: e.token,
        })
    })));
    m
}

fn snapshot(m: &Machine) -> Vec<u8> {
    let mut v = Vec::new();
    m.snapshot(&mut v).unwrap();
    v
}

/// The plain run: quanta to `until`.
fn plain(spec: &Spec, until: u64) -> (Vec<Entry>, Vec<u8>) {
    let log = Log::default();
    let mut m = machine(spec, &log);
    while m.now_ns() < until {
        assert_eq!(m.run_quantum(), Progress::Ran);
    }
    let l = log.borrow().clone();
    (l, snapshot(&m))
}

/// Drives a split run as a debugger does: breakpoints per core, leave a breakpoint by removing
/// it, stepping and re-adding it.
struct Driver {
    m: Machine,
    log: Log,
    bps: Vec<BTreeSet<u32>>,
    /// Calls into the machine, bounded so a run that cannot progress fails instead of hanging.
    calls: u64,
    hits: u64,
    steps: u64,
}

const CALL_LIMIT: u64 = 200_000;

impl Driver {
    fn new(spec: &Spec) -> Driver {
        let log = Log::default();
        let m = machine(spec, &log);
        Driver {
            m,
            log,
            bps: vec![BTreeSet::new(); spec.cores.len()],
            calls: 0,
            hits: 0,
            steps: 0,
        }
    }

    fn tick(&mut self) {
        self.calls += 1;
        assert!(
            self.calls < CALL_LIMIT,
            "no progress: {} calls, now {} ns",
            self.calls,
            self.m.now_ns()
        );
    }

    fn set_bps(&mut self, core: usize, set: BTreeSet<u32>) {
        self.bps[core] = set;
        api::arm(&mut self.m, core, &self.bps[core]);
    }

    /// The machine stopped `core` at `pc`.
    fn stopped(&mut self, core: usize, pc: u32) {
        if self.bps[core].contains(&pc) {
            self.hits += 1;
            let set = self.bps[core].clone();
            let mut without = set.clone();
            without.remove(&pc);
            self.set_bps(core, without);
            self.step(core);
            // a debugger may have changed the set meanwhile; here it has not
            self.set_bps(core, set);
        } else {
            // not a breakpoint of ours (a board step controller's stop): step on
            self.step(core);
        }
    }

    fn step(&mut self, core: usize) {
        self.steps += 1;
        loop {
            self.tick();
            match api::step_once(&mut self.m, core) {
                api::Stepped::Done => return,
                api::Stepped::Trap(c, pc) => self.stopped(c, pc),
                api::Stepped::Stuck => panic!("stuck while stepping core {core}"),
                api::Stepped::Again => {}
            }
        }
    }

    fn quantum(&mut self) {
        self.tick();
        match self.m.run_quantum() {
            Progress::Ran => {}
            Progress::Breakpoint { core, pc } => self.stopped(core.0 as usize, pc),
            p => panic!("unexpected {p:?}"),
        }
    }

    /// Quanta to `until`, and on to the end of a quantum a step left suspended (a step
    /// asked for at `until` may have begun the next one).
    fn finish(&mut self, until: u64) -> (Vec<Entry>, Vec<u8>) {
        while self.m.now_ns() < until || self.m.mid_quantum() {
            self.quantum();
        }
        let l = self.log.borrow().clone();
        (l, snapshot(&self.m))
    }
}

fn assert_same(a: &(Vec<Entry>, Vec<u8>), b: &(Vec<Entry>, Vec<u8>), what: &str) {
    if a.0 != b.0 {
        let i = a.0.iter().zip(&b.0).position(|(x, y)| x != y);
        let i = i.unwrap_or(a.0.len().min(b.0.len()));
        panic!(
            "{what}: logs differ at entry {i} of {}/{}: plain {:?}, split {:?}",
            a.0.len(),
            b.0.len(),
            a.0.get(i.saturating_sub(2)..(i + 3).min(a.0.len())),
            b.0.get(i.saturating_sub(2)..(i + 3).min(b.0.len())),
        );
    }
    common::assert_same_bytes(&a.1, &b.1, &format!("{what}: machine snapshot"));
}

fn random_prog(rng: &mut SplitMix64) -> Vec<Op> {
    let len = 12 + rng.below(30) as usize;
    let mut p = Vec::with_capacity(len);
    for i in 0..len - 1 {
        p.push(match rng.below(100) {
            0..=49 => Op::Nop,
            50..=59 => Op::Stop,
            60..=74 => Op::Rd(CNT),
            75..=84 => Op::Wr(CTL, 1),
            85..=89 => Op::Wr(CTL, 2),
            _ if i > 0 => Op::Jmp(rng.below(i as u64) as usize),
            _ => Op::Nop,
        });
    }
    p.push(Op::Jmp(0));
    p
}

fn random_spec(rng: &mut SplitMix64, cores: usize, solo: bool) -> Spec {
    let hz = [100_000_000, 70_000_000];
    Spec {
        cores: (0..cores)
            .map(|i| CoreSpec {
                hz: hz[i],
                prog: random_prog(rng),
                period: 150 + rng.below(550),
            })
            .collect(),
        quantum: 300,
        overrun: [0, 4, 20][rng.below(3) as usize],
        solo: if solo { 2_000 } else { 0 },
    }
}

/// (a) Seeded sequences of quanta, steps and breakpoints armed and removed by a scripted
/// schedule leave the plain run's log and snapshot, for two cores and for one core in solo
/// quanta.
#[test]
fn split_runs_equal_the_plain_run() {
    const UNTIL: u64 = 20_000;
    let (mut hits, mut steps) = (0, 0);
    for seed in 0..48u64 {
        let mut rng = SplitMix64(seed);
        let (cores, solo) = if seed % 3 == 2 { (1, true) } else { (2, false) };
        let spec = random_spec(&mut rng, cores, solo);
        let mut d = Driver::new(&spec);
        while d.m.now_ns() < UNTIL {
            let c = rng.below(cores as u64) as usize;
            match rng.below(100) {
                0..=7 if d.bps[c].len() < 3 => {
                    let pc = rng.below(spec.cores[c].prog.len() as u64) as u32 * 2;
                    let mut s = d.bps[c].clone();
                    s.insert(pc);
                    d.set_bps(c, s);
                }
                8..=13 if !d.bps[c].is_empty() => {
                    let mut s = d.bps[c].clone();
                    let pc = *s.iter().nth(rng.below(s.len() as u64) as usize).unwrap();
                    s.remove(&pc);
                    d.set_bps(c, s);
                }
                14..=29 => d.step(c),
                _ => d.quantum(),
            }
        }
        let b = d.finish(UNTIL);
        // The split run may have stepped into the quantum after UNTIL: the plain run to the
        // same time.
        let a = plain(&spec, d.m.now_ns());
        assert_same(&a, &b, &format!("seed {seed}"));
        hits += d.hits;
        steps += d.steps;
    }
    assert!(
        hits > 100 && steps > 1000,
        "too few hits ({hits}) or steps ({steps})"
    );
}

fn nops(n: usize) -> Vec<Op> {
    vec![Op::Nop; n]
}

/// (b) A trap at the second instruction past the cycle budget, `overrun` 6 and a stop point at
/// the fourth: the resumed turn ends at the fourth, before the event the turn scheduled fires.
#[test]
fn a_trap_inside_the_turn_end_window_resumes_the_window() {
    // 100 MHz, 100 ns quanta: a 10-cycle budget. Op 0 starts the ticker (period 100 ns, due at
    // the first quantum's end); ops 10..13 are the window, op 13 reads the count.
    let mut prog = vec![Op::Wr(CTL, 1)];
    prog.extend(nops(12));
    prog.push(Op::Rd(CNT));
    prog.extend(nops(5));
    prog.push(Op::Jmp(1));
    let spec = Spec {
        cores: vec![CoreSpec {
            hz: 100_000_000,
            prog,
            period: 100,
        }],
        quantum: 100,
        overrun: 6,
        solo: 0,
    };
    let a = plain(&spec, 1_000);
    // the precondition: unsplit, op 13 runs in the first quantum's window and reads 0
    let first_event = a.0.iter().position(|e| matches!(e, Entry::Event { .. }));
    let read =
        a.0.iter()
            .position(|e| matches!(e, Entry::Insn { pc: 26, val: 0, .. }));
    assert!(
        read.is_some() && read < first_event,
        "the window is not exercised"
    );
    let mut d = Driver::new(&spec);
    d.set_bps(0, BTreeSet::from([22]));
    let b = d.finish(1_000);
    assert!(d.hits > 0);
    assert_same(&a, &b, "trap in the window");
}

/// (c) A step requested when the core has finished its turn runs the other core and the due
/// event first, then the stepped core's instruction in the next quantum.
#[test]
fn a_step_after_the_turn_runs_the_other_core_and_the_event_first() {
    let mut p0 = vec![Op::Wr(CTL, 1)];
    p0.extend(nops(20));
    p0.push(Op::Jmp(1));
    let mut p1 = nops(5);
    p1.push(Op::Rd(CNT));
    p1.push(Op::Wr(CTL, 1));
    p1.push(Op::Jmp(0));
    let spec = Spec {
        cores: vec![
            CoreSpec {
                hz: 100_000_000,
                prog: p0,
                period: 100,
            },
            CoreSpec {
                hz: 70_000_000,
                prog: p1,
                period: 130,
            },
        ],
        quantum: 100,
        overrun: 4,
        solo: 0,
    };
    let a = plain(&spec, 2_000);
    let mut d = Driver::new(&spec);
    let mut crossed = 0;
    for _ in 0..40 {
        let before = d.log.borrow().len();
        d.step(0);
        let log = d.log.borrow();
        let new = &log[before..];
        let other = new.iter().any(|e| matches!(e, Entry::Insn { core: 1, .. }));
        let event = new.iter().any(|e| matches!(e, Entry::Event { .. }));
        // a step executes exactly one instruction of core 0
        let mine = new
            .iter()
            .filter(|e| matches!(e, Entry::Insn { core: 0, .. }))
            .count();
        assert_eq!(mine, 1, "a step ran {mine} instructions of core 0");
        if other && event {
            crossed += 1;
        }
    }
    assert!(crossed >= 2, "no step crossed a quantum ({crossed})");
    let b = d.finish(2_000);
    assert_same(&a, &b, "steps across turns");
}

/// (d) A core schedules an event earlier than the quantum's end, then stops at a trap: the
/// resumed quantum keeps its end, so the other core's turn and the event's place are as unsplit.
#[test]
fn a_resumed_quantum_keeps_its_end() {
    let mut p0 = vec![Op::Wr(CTL, 1)];
    p0.extend(nops(15));
    p0.push(Op::Wr(CTL, 2));
    p0.push(Op::Jmp(0));
    let mut p1 = nops(3);
    p1.push(Op::Rd(CNT));
    p1.push(Op::Wr(CTL, 1));
    p1.push(Op::Jmp(0));
    let spec = Spec {
        cores: vec![
            CoreSpec {
                hz: 100_000_000,
                prog: p0,
                period: 50,
            },
            CoreSpec {
                hz: 70_000_000,
                prog: p1,
                period: 170,
            },
        ],
        quantum: 100,
        overrun: 4,
        solo: 0,
    };
    let a = plain(&spec, 2_000);
    let mut d = Driver::new(&spec);
    d.set_bps(0, BTreeSet::from([10]));
    let b = d.finish(2_000);
    assert!(d.hits > 0);
    assert_same(&a, &b, "resumed quantum");
}
