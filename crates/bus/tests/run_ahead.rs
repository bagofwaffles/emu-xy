//! Cores that run ahead of the machine's time (`Machine::run_ahead`, `docs/interfaces.md`, "A core
//! that runs ahead") leave what cores that run quantum by quantum leave: every access at its time,
//! the events in their order, the RAM, the cycles. Two scripted cores with a link between them: a
//! write to it changes a pin of the other core's device after a while, and where that core has let
//! it, writes its RAM and interrupts it.

mod common;

use bus::{CoreId, Device, DeviceCtx, DeviceId, FiredEvent, Machine, MemoryMap, MmrRead, MmrWrite};
use bus::{Progress, Range, SystemBus};
use common::{assert_same_bytes, SplitMix64};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{
    Ahead, Budget, Bus, Cpu, Exit, Hooks, Ivg, Regs, TrapSlot, Traps, Turns, Width, AHEAD_CUTS,
};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::rc::Rc;

const BASE: u32 = 0x2004_3000;
/// Set the other core's pin that many ns from now.
const LINK: u32 = BASE;
/// 1: the link's events write this core's RAM and interrupt it.
const OPEN: u32 = BASE + 4;
/// How many of the link's events came: what a pin shows.
const PIN: u32 = BASE + 8;
/// An event of this device that many ns from now, which counts, writes RAM and interrupts.
const TIMER: u32 = BASE + 0xc;
/// How many of these came: steady.
const COUNT: u32 = BASE + 0x10;
/// The time.
const TIME: u32 = BASE + 0x14;
const RAM: u32 = 0x1180_0000;
const FROM_LINK: u64 = 1 << 40;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// An access of a core to its device, at the device's time.
    Access(u8, u64, u32, u64),
    Event(u64, u64),
}

type Log = Rc<RefCell<Vec<Entry>>>;

struct Port {
    log: Log,
    open: Rc<Cell<bool>>,
    pin: u64,
    count: u64,
}

impl Device for Port {
    fn name(&self) -> &str {
        "port"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(BASE, 0x20)]
    }
    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {}
    fn steady_read(&self, addr: u32, _w: Width) -> bool {
        matches!(addr, PIN | COUNT)
    }
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
        MmrRead::Value(match addr {
            PIN => self.pin,
            COUNT => self.count,
            TIME => ctx.now_ns(),
            _ => return MmrRead::Backing,
        })
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, v: u64) -> MmrWrite {
        let e = Entry::Access(ctx.core().0, ctx.now_ns(), addr, v);
        self.log.borrow_mut().push(e);
        match addr {
            LINK => {
                let to = CoreId(1 - ctx.core().0);
                ctx.schedule_for(to, DeviceId(0), v, FROM_LINK | v);
            }
            OPEN => self.open.set(v != 0),
            TIMER => {
                ctx.schedule(v, v);
            }
            _ => {}
        }
        MmrWrite::Backing
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token & FROM_LINK != 0 {
            self.pin += 1;
            if !self.open.get() {
                return;
            }
        } else {
            self.count += 1;
        }
        ctx.ram_write(RAM + 64, &(self.pin << 8 | self.count).to_le_bytes())
            .unwrap();
        ctx.set_irq(Ivg::SEC, true);
        ctx.set_irq(Ivg::SEC, false);
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.pin)?;
        w.put_u64(self.count)
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    /// So many cycles, then a stop point for the turn-end rule.
    Work(u64),
    /// So many, and no stop point: only a turn at its cap ends there.
    Cut(u64),
    /// Add a word of RAM to the sum.
    Load(u32),
    /// Store the sum.
    Store(u32),
    Rd(u32),
    /// A read that takes 60 cycles, in the middle of a block: a stop point only for a turn whose
    /// cycles are used up before it.
    Slow(u32),
    Wr(u32, u64),
    /// Idle until an interrupt.
    Idle,
    /// The core halts.
    Halt,
}

/// A scripted core with the turn-end rule, which can run ahead.
struct Toy {
    prog: Vec<Op>,
    regs: Regs,
    cycles: u64,
    sum: u64,
    /// The run before ended in the middle of a block.
    begun: bool,
    latched: bool,
    trap: Traps,
    /// The cycles at which it took an interrupt.
    taken: Vec<u64>,
}

/// How a run goes on at the end of a turn.
enum Go<'a> {
    Turn,
    Ahead(Option<Turns>, &'a mut Marks),
}

/// What a run ahead reports of the places it passed.
#[derive(Default)]
struct Marks {
    stop: u64,
    cuts: Vec<u64>,
}

impl Toy {
    fn go(&mut self, bus: &mut dyn Bus, budget: Budget, mut how: Go<'_>) -> (u64, Exit) {
        let (mut soft, over) = (budget.cycles, budget.overrun);
        if let Go::Ahead(None, _) = how {
            soft = 1;
        }
        let (mut n, mut stop, mut reported) = (0u64, false, 0u64);
        // In the middle of a block, where no turn ends.
        let mut inside = std::mem::take(&mut self.begun);
        // A run ahead stands after a read in the middle of a block.
        let mut begun = inside;
        let exit = loop {
            if !std::mem::take(&mut inside) && n >= soft && (stop || n >= soft + over) {
                match &mut how {
                    Go::Ahead(turns, marks) => {
                        // Turns of a cycle each where they are not known: on from any place where
                        // one could end, but for the last there is room for.
                        if !stop && turns.is_none() {
                            marks.cuts.push(n);
                        } else {
                            (marks.stop, marks.cuts) = (n, Vec::new());
                        }
                        let on = match turns {
                            Some(t) => t.next(n),
                            None => n < budget.cycles && marks.cuts.len() < AHEAD_CUTS,
                        };
                        if !on {
                            self.begun = begun;
                            break Exit::Budget;
                        }
                        soft = turns.map_or(n + 1, |t| t.end);
                    }
                    Go::Turn => break Exit::Budget,
                }
                stop = false;
                continue;
            }
            if bus.poll_irq().is_some_and(|l| l.rose != 0) {
                self.latched = true;
            }
            if std::mem::take(&mut self.latched) {
                self.taken.push(self.cycles + n);
                self.sum = self.sum.wrapping_mul(7) + 1;
            }
            let pc = self.regs.pc;
            if self.trap.contains(pc) {
                break Exit::Breakpoint(pc);
            }
            let op = self.prog[(pc / 2) as usize];
            if let Go::Ahead(..) = how {
                let leaves = match op {
                    Op::Wr(..) => true,
                    Op::Rd(a) | Op::Slow(a) => !bus.reads_ahead(a),
                    _ => false,
                };
                if leaves {
                    self.begun = begun;
                    break Exit::Budget;
                }
            }
            begun = false;
            stop = !matches!(op, Op::Cut(_));
            let mut took = 1;
            let mut end = None;
            match op {
                Op::Work(c) | Op::Cut(c) => took = c,
                Op::Load(a) => {
                    let v = bus.read(RAM + a, Width::B4).unwrap();
                    self.sum = self.sum.wrapping_mul(31).wrapping_add(v);
                }
                Op::Store(a) => bus
                    .write(RAM + a, Width::B4, self.sum & 0xffff_ffff)
                    .unwrap(),
                Op::Rd(a) | Op::Slow(a) => {
                    bus.elapse(n - reported);
                    reported = n;
                    let v = bus.read(a, Width::B4).unwrap();
                    self.sum = self.sum.wrapping_mul(31).wrapping_add(v);
                }
                Op::Wr(a, v) => {
                    bus.elapse(n - reported);
                    reported = n;
                    bus.write(a, Width::B4, v).unwrap();
                }
                Op::Idle => end = Some(Exit::Idle),
                Op::Halt => end = Some(Exit::Halt(cpu_api::HaltReason::DoubleFault)),
            }
            self.regs.pc = (pc + 2) % (2 * self.prog.len() as u32);
            if let Op::Slow(_) = op {
                took = 60;
                if n + 1 < soft {
                    // A turn with cycles left goes on in the block.
                    n += took;
                    (inside, begun) = (true, true);
                    continue;
                }
            }
            n += took;
            if let Some(end) = end {
                break end;
            }
        };
        self.cycles += n;
        (n, exit)
    }
}

impl Cpu for Toy {
    fn reset(&mut self, entry: u32) {
        self.regs = Regs::default();
        self.regs.pc = entry;
    }
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.go(bus, budget, Go::Turn)
    }
    fn leads(&self) -> bool {
        self.trap.is_empty()
    }
    fn run_ahead(
        &mut self,
        bus: &mut dyn Bus,
        cycles: u64,
        overrun: u64,
        turns: Option<Turns>,
    ) -> Option<Ahead> {
        let mut marks = Marks::default();
        let soft = turns.map_or(cycles, |t| t.end);
        let b = Budget::cycles(soft).with_overrun(overrun);
        let (used, exit) = self.go(bus, b, Go::Ahead(turns, &mut marks));
        let mut cuts = [None; AHEAD_CUTS];
        for (to, at) in cuts.iter_mut().zip(marks.cuts) {
            *to = Some(at);
        }
        Some(Ahead {
            used,
            stop: marks.stop,
            cuts,
            exit,
        })
    }
    fn counts_ddr_dma(&self) -> bool {
        false
    }
    fn invalidate(&mut self, _start: u32, _end: u32) {}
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
        w.put_u64(self.cycles)?;
        w.put_u64(self.sum)?;
        for &t in &self.taken {
            w.put_u64(t)?;
        }
        w.put_u8(u8::from(self.latched))
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.regs.pc = r.get_u32()?;
        Ok(())
    }
    fn set_hooks(&mut self, _hooks: Hooks) {}
    fn set_traps(&mut self, _slot: TrapSlot, traps: Traps) -> bool {
        self.trap = traps;
        true
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Clone, Debug)]
struct Spec {
    hz: [u64; 2],
    quantum: u64,
    overrun: u64,
    progs: [Vec<Op>; 2],
    /// Where the run's pieces end: nothing runs ahead past one.
    pieces: Vec<u64>,
    /// Quanta to run together where they can be.
    turns: u64,
    /// The quantum changes to this from this time on.
    later: Option<(u64, u64)>,
    trap: Option<u32>,
}

/// Whether the cores run ahead, and what is said of who is closed to the other.
#[derive(Clone, Copy, PartialEq)]
enum Lead {
    No,
    Yes,
}

struct Done {
    log: Vec<Entry>,
    /// At the end of each piece.
    snaps: Vec<Vec<u8>>,
    executed: Vec<u64>,
    joins: bus::JoinStats,
}

fn run(spec: &Spec, lead: Lead) -> Done {
    let log = Log::default();
    let mut m = Machine::new(spec.quantum);
    m.set_overrun(spec.overrun);
    let mut open = Vec::new();
    for i in 0..2u8 {
        let mut bus = SystemBus::new(CoreId(i), MemoryMap::bf703_with_ddr(0x10000));
        open.push(Rc::new(Cell::new(false)));
        bus.add_device(Box::new(Port {
            log: log.clone(),
            open: open[i as usize].clone(),
            pin: 0,
            count: 0,
        }))
        .unwrap();
        let cpu = Toy {
            prog: spec.progs[i as usize].clone(),
            regs: Regs::default(),
            cycles: 0,
            sum: 0,
            begun: false,
            latched: false,
            trap: Traps::EMPTY,
            taken: Vec::new(),
        };
        m.add_core(Box::new(cpu), bus, spec.hz[i as usize]);
    }
    if let Some(t) = spec.trap {
        m.cpu_mut(CoreId(0))
            .set_traps(TrapSlot::Debug, Traps::addrs([t]));
    }
    let l = log.clone();
    m.set_event_hook(Some(Box::new(move |e: &FiredEvent| {
        l.borrow_mut().push(Entry::Event(e.time, e.token));
    })));
    let mut snaps = Vec::new();
    for &until in &spec.pieces {
        while m.now_ns() < until {
            let q = match spec.later {
                Some((at, q)) if m.now_ns() >= at => q,
                _ => spec.quantum,
            };
            m.set_quantum_ns(q);
            if lead == Lead::Yes && m.may_run_ahead() {
                let closed = [!open[0].get(), !open[1].get()];
                let now = m.now_ns();
                let same = spec
                    .later
                    .map_or(u64::MAX, |(at, _)| if now < at { at } else { u64::MAX });
                m.run_ahead(until, same, &closed);
            }
            let same = spec.later.is_none_or(|(at, _)| m.now_ns() >= at);
            let turns = if lead == Lead::Yes && same && m.follower_parked() {
                spec.turns.min((until - m.now_ns() - 1) / q)
            } else {
                0
            };
            m.set_turns(turns);
            match m.run_quantum() {
                Progress::Ran | Progress::TimeSkipped { .. } | Progress::Stuck => {}
                Progress::Breakpoint { core, pc } => {
                    assert_eq!((core.0, Some(pc)), (0, spec.trap));
                    assert!(!m.is_ahead(), "a core ran ahead beside one with a trap");
                    m.cpu_mut(CoreId(0))
                        .set_traps(TrapSlot::Debug, Traps::EMPTY);
                }
                p => panic!("{p:?}"),
            }
            if (0..2).all(|i| matches!(m.core_state(CoreId(i)), bus::CoreState::Halted(_))) {
                break;
            }
        }
        if (0..2).any(|i| matches!(m.core_state(CoreId(i)), bus::CoreState::Halted(_))) {
            // (what the other core did at the end of a run that is over is not compared)
            break;
        }
        let mut snap = Vec::new();
        m.snapshot(&mut snap).unwrap();
        snaps.push(snap);
    }
    let l = log.borrow().clone();
    Done {
        log: l,
        snaps,
        executed: m.stats().executed.clone(),
        joins: m.join_stats(),
    }
}

/// Ahead against quantum by quantum: how often a core ran ahead, and for how many cycles.
fn compare(spec: &Spec) -> bus::JoinStats {
    let one = run(spec, Lead::No);
    let many = run(spec, Lead::Yes);
    if let Some(i) =
        (0..one.log.len().max(many.log.len())).find(|&i| one.log.get(i) != many.log.get(i))
    {
        let near = i.saturating_sub(3);
        panic!(
            "entry {i} differs:\n in turns {:?}\n ahead    {:?}\n{spec:?}",
            &one.log[near.min(one.log.len())..(i + 2).min(one.log.len())],
            &many.log[near.min(many.log.len())..(i + 2).min(many.log.len())]
        );
    }
    assert_eq!(one.snaps.len(), many.snaps.len());
    for (a, b) in one.snaps.iter().zip(&many.snaps) {
        assert_same_bytes(a, b, "snapshot");
    }
    assert_eq!(one.joins.leads, 0);
    if one.snaps.len() == spec.pieces.len() {
        assert_eq!(one.executed, many.executed, "the cycles run");
    }
    many.joins
}

fn spec(a: Vec<Op>, b: Vec<Op>) -> Spec {
    Spec {
        hz: [400_000_000; 2],
        quantum: 50,
        overrun: 20,
        progs: [a, b],
        pieces: vec![10_000, 10_050, 40_000],
        turns: 1000,
        later: None,
        trap: None,
    }
}

/// About `n` cycles of work that loads and stores.
fn work(n: u64) -> Vec<Op> {
    let mut p = Vec::new();
    for i in 0..n / 4 {
        p.push(Op::Work(1 + i % 5));
        p.push([Op::Load(64), Op::Store(4 * (i as u32 % 9))][i as usize % 2]);
    }
    p
}

fn with(mut p: Vec<Op>, ops: &[Op]) -> Vec<Op> {
    p.extend(ops);
    p
}

#[test]
fn cores_at_work_in_their_ram_run_ahead() {
    let j = compare(&spec(work(3000), work(5000)));
    assert!(j.lead_cycles > 30_000, "of 32000 cycles: {j:?}");
    assert!(j.core_runs < 40, "{j:?}");
}

/// Each kind of access beside a core at work, with the other core closed and open.
#[test]
fn each_access_is_made_where_the_turns_make_it() {
    let kinds: &[(&str, &[Op])] = &[
        ("link now", &[Op::Wr(LINK, 0)]),
        ("link soon", &[Op::Wr(LINK, 170)]),
        ("link later", &[Op::Wr(LINK, 2000)]),
        ("timer", &[Op::Wr(TIMER, 333), Op::Work(1), Op::Rd(COUNT)]),
        ("pin", &[Op::Rd(PIN), Op::Work(1), Op::Rd(PIN)]),
        ("steady", &[Op::Rd(COUNT), Op::Rd(OPEN)]),
        (
            "slow",
            &[
                Op::Slow(COUNT),
                Op::Slow(COUNT),
                Op::Cut(9),
                Op::Slow(COUNT),
            ],
        ),
        ("time", &[Op::Rd(TIME)]),
        ("idle", &[Op::Wr(TIMER, 900), Op::Idle]),
    ];
    for (name, ops) in kinds {
        for open in [0, 1] {
            for n in 0..12 {
                eprintln!("{name}, open {open}, {n}");
                let a = with(work(500 + 11 * n), ops);
                let b = with(
                    with(vec![Op::Wr(OPEN, open)], &work(900)),
                    &[Op::Rd(PIN), Op::Wr(LINK, 70)],
                );
                let j = compare(&spec(a, b));
                assert!(j.leads > 0);
            }
        }
    }
}

/// The quantum changes at a time of the caller's while both cores are at work: a turn that a core
/// ran ahead of has the length that it has then, with places that end only a turn at its cap.
#[test]
fn the_quantum_changes_at_a_time() {
    let cuts = |n: u64| -> Vec<Op> {
        (0..4 * n)
            .map(|i| match i % 7 {
                0 => Op::Work(1 + i % 5),
                k => Op::Cut(2 + (i + k) % 9),
            })
            .collect()
    };
    for (first, then) in [(50, 10_000), (50, 70), (100, 50), (1000, 50)] {
        for at in 0..60 {
            // (the second core reaches its access after the change)
            let mut s = spec(cuts(900), with(cuts(100 + at), &[Op::Wr(LINK, 40)]));
            (s.quantum, s.later) = (first, Some((3000 + 37 * at, then)));
            assert!(compare(&s).leads > 0);
        }
    }
}

/// Random programs, clocks, quanta, a quantum that changes, and limits.
#[test]
fn random_programs_are_the_same_ahead_and_in_turns() {
    let (mut leads, mut cycles) = (0, 0);
    for seed in 0..1500 {
        let mut r = SplitMix64(seed);
        let prog = |r: &mut SplitMix64| -> Vec<Op> {
            let rare = 5 + r.below(100);
            let cuts = [4, 60][r.below(2) as usize];
            (0..50 + r.below(500))
                .map(|_| {
                    if r.below(rare) != 0 {
                        return match r.below(cuts) {
                            0 => Op::Cut(1 + r.below(12)),
                            1 => Op::Load(4 * r.below(20) as u32),
                            2 => Op::Store(4 * r.below(20) as u32),
                            _ => Op::Work(1 + r.below(9)),
                        };
                    }
                    match r.below(10) {
                        0..=2 => Op::Wr(LINK, r.below(2000)),
                        3 => Op::Wr(OPEN, r.below(2)),
                        4 => Op::Wr(TIMER, 1 + r.below(3000)),
                        5 | 6 => Op::Rd(PIN),
                        7 => Op::Rd(COUNT),
                        8 => Op::Slow(COUNT),
                        _ => Op::Rd(TIME),
                    }
                })
                .collect()
        };
        let progs = [prog(&mut r), prog(&mut r)];
        let hz = [400_000_000, 200_000_000, 100_000_000, 333_000_000];
        let quantum = [50, 100, 1000][r.below(3) as usize];
        eprintln!("seed {seed}");
        let j = compare(&Spec {
            hz: [hz[r.below(3) as usize], hz[r.below(4) as usize]],
            quantum,
            overrun: [0, 5, 20, 90][r.below(4) as usize],
            progs,
            pieces: vec![5000 + r.below(100), 30_000 + r.below(9000), 50_000],
            turns: [0, 3, 5000][r.below(3) as usize],
            later: r
                .chance(4)
                .then(|| (r.below(40_000), [50, 700][r.below(2) as usize])),
            trap: None,
        });
        leads += j.leads;
        cycles += j.lead_cycles;
    }
    assert!(leads > 20_000 && cycles > 2_000_000, "{leads}, {cycles}");
}

/// A core that halts while the other is ahead: everything before is the same, up to the halt.
#[test]
fn a_halt_comes_at_its_time() {
    for n in 0..20 {
        let a = with(work(800 + 7 * n), &[Op::Wr(LINK, 40), Op::Halt]);
        compare(&spec(a, work(700)));
    }
}

/// No core runs ahead beside one with a debugger's trap, under a turn probe, or with no turn-end
/// rule.
#[test]
fn nothing_runs_ahead_where_something_looks_at_each_turn() {
    let mut s = spec(work(3000), work(5000));
    s.trap = Some(2 * 700);
    s.pieces = vec![700];
    assert_eq!(compare(&s).leads, 0, "a trap");
    let mut s = spec(work(3000), work(5000));
    s.overrun = 0;
    assert_eq!(compare(&s).leads, 0, "no turn-end rule");
}
