//! Quanta run together (`Machine::set_turns`, `docs/interfaces.md`, "Turns run together") leave
//! what separate quanta leave. A scripted lead core beside a core that waits: every access after
//! which something is acted on between turns must end the run in its own quantum, and whatever
//! those accesses do (events, DMA, RAM written, lines, the other core woken, the board's mark)
//! must show at the same time in the same order.

mod common;

use bus::{CoreId, Device, DeviceCtx, EventHandle, FiredEvent, Machine, MemoryMap, MmrRead};
use bus::{MmrWrite, Progress, Range, SystemBus};
use common::{assert_same_bytes, SplitMix64};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{Budget, Bus, Cpu, Exit, Hooks, Ivg, Regs, TrapSlot, Traps, Turns, Width};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::rc::Rc;

const BASE: u32 = 0x2004_3000;
/// Schedule an event that many ns ahead.
const EVENT: u32 = BASE;
/// Cancel the last one.
const CANCEL: u32 = BASE + 4;
/// Give the waiting core that many instructions to run.
const DOOR: u32 = BASE + 8;
/// Move that many bytes from DDR by DMA.
const DMA: u32 = BASE + 0xc;
/// A device writes RAM.
const RAM: u32 = BASE + 0x10;
/// Raise the line and lower it again.
const PULSE: u32 = BASE + 0x14;
/// A paced DDR stream that ends that many ns ahead.
const STREAM: u32 = BASE + 0x18;
/// Something the board acts on between quanta.
const BOARD: u32 = BASE + 0x1c;
/// Reads the time.
const TIME: u32 = BASE + 0x20;
/// Cancel the last event and schedule one that many ns ahead.
const MOVE: u32 = BASE + 0x24;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// An instruction: its pc, what it read, the lines latched, the DDR streams' rate.
    Insn(u8, u32, u64, u16, u64),
    Event(u64, u64),
    Invalidate(u8, u64, u32, u32),
    Board(u64),
    /// An access, at the device's time.
    Access(u64, u32),
}

type Log = Rc<RefCell<Vec<Entry>>>;

/// What the lead's accesses reach outside its bus.
#[derive(Default)]
struct Outside {
    door: Cell<u64>,
    board: Cell<u64>,
}

struct Box1 {
    out: Rc<Outside>,
    log: Log,
    last: Option<EventHandle>,
}

impl Device for Box1 {
    fn name(&self) -> &str {
        "box"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(BASE, 0x28)]
    }
    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {}
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
        match addr {
            TIME => MmrRead::Value(ctx.now_ns()),
            _ => MmrRead::Backing,
        }
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, v: u64) -> MmrWrite {
        self.log
            .borrow_mut()
            .push(Entry::Access(ctx.now_ns(), addr));
        match addr {
            EVENT => self.last = Some(ctx.schedule(v, v)),
            MOVE => {
                if let Some(h) = self.last.take() {
                    ctx.cancel(h);
                }
                self.last = Some(ctx.schedule(v, v));
            }
            CANCEL => {
                if let Some(h) = self.last.take() {
                    ctx.cancel(h);
                }
            }
            DOOR => self.out.door.set(self.out.door.get() + v),
            DMA => ctx.ram_read(0x8000_0000, &mut vec![0; v as usize]).unwrap(),
            RAM => ctx.ram_write(0x1180_0000, &[v as u8]).unwrap(),
            PULSE => {
                ctx.set_irq(Ivg::SEC, true);
                ctx.set_irq(Ivg::SEC, false);
            }
            STREAM => {
                let end = ctx.now_ns() + v;
                ctx.ddr_stream(v * 7, end);
            }
            BOARD => self.out.board.set(self.out.board.get() + 1),
            _ => {}
        }
        MmrWrite::Handled
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token.is_multiple_of(3) {
            ctx.set_irq(Ivg::SEC, true);
            ctx.set_irq(Ivg::SEC, false);
        }
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Nop,
    /// A stop point for the turn-end rule.
    Stop,
    Rd(u32),
    Wr(u32, u64),
}

/// A scripted core with the turn-end rule. With `waits` it runs instructions only while it has
/// been given some, and is parked otherwise.
struct Toy {
    id: u8,
    prog: Vec<Op>,
    regs: Regs,
    cycles: u64,
    latched: u16,
    /// DDR bytes noted, decaying a little at each note; the last note's time; the notes.
    ddr: (u64, u64, u64),
    rate: u64,
    waits: Option<Rc<Outside>>,
    taken: u64,
    trap: Traps,
    log: Log,
}

impl Toy {
    fn go(&mut self, bus: &mut dyn Bus, budget: Budget, mut t: Option<&mut Turns>) -> (u64, Exit) {
        let (mut soft, over) = (budget.cycles, budget.overrun);
        let (mut n, mut stop, mut reported) = (0u64, false, 0u64);
        let mut poll = true;
        let exit = loop {
            if n >= soft && (stop || n >= soft + over) {
                let Some(t) = t.as_deref_mut().filter(|t| t.left > 0) else {
                    break Exit::Budget;
                };
                if bus.turns_over() || !t.next(n) {
                    break Exit::Budget;
                }
                soft = t.end;
                self.note_ddr_dma(0, t.start_ns);
                stop = false;
                poll = true;
                continue;
            }
            if std::mem::take(&mut poll) {
                if let Some(l) = bus.poll_irq() {
                    self.latched |= l.rose;
                }
            }
            if let Some(o) = &self.waits {
                if o.door.get() == self.taken {
                    n = soft.max(n);
                    break Exit::Budget;
                }
                self.taken += 1;
            }
            let pc = self.regs.pc;
            if self.trap.contains(pc) {
                break Exit::Breakpoint(pc);
            }
            let mut val = 0;
            stop = true;
            match self.prog[(pc / 2) as usize] {
                Op::Nop => stop = false,
                Op::Stop => {}
                Op::Rd(a) => {
                    bus.elapse(n - reported);
                    reported = n;
                    val = bus.read(a, Width::B4).unwrap();
                }
                Op::Wr(a, v) => {
                    bus.elapse(n - reported);
                    reported = n;
                    bus.write(a, Width::B4, v).unwrap();
                    // (a core may ask at any time: the answer stands to the run's end)
                    bus.turns_over();
                }
            }
            let l = std::mem::take(&mut self.latched);
            let e = Entry::Insn(self.id, pc, val, l, self.rate);
            self.log.borrow_mut().push(e);
            self.regs.pc = (pc + 2) % (2 * self.prog.len() as u32);
            n += 1;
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
        self.go(bus, budget, None)
    }
    fn joins_turns(&self) -> bool {
        true
    }

    fn run_turns(&mut self, bus: &mut dyn Bus, budget: Budget, turns: &mut Turns) -> (u64, Exit) {
        self.go(bus, budget, Some(turns))
    }
    fn parked(&self) -> bool {
        self.waits
            .as_ref()
            .is_some_and(|o| o.door.get() == self.taken)
    }
    fn skip_parked(&mut self, turns: u64, cycles: u64, start_ns: u64, step_ns: u64) {
        for k in 0..turns {
            self.note_ddr_dma(0, start_ns + k * step_ns);
        }
        self.cycles += cycles;
    }
    fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        let (sum, _, notes) = self.ddr;
        self.ddr = (sum - sum / 16 + bytes, now_ns, notes + 1);
    }
    fn note_ddr_streams(&mut self, rate: u64) {
        self.rate = rate;
    }
    fn invalidate(&mut self, start: u32, end: u32) {
        let e = Entry::Invalidate(self.id, self.cycles, start, end);
        self.log.borrow_mut().push(e);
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
        for v in [self.cycles, self.ddr.0, self.ddr.1, self.ddr.2, self.taken] {
            w.put_u64(v)?;
        }
        w.put_u64(u64::from(self.latched))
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
    prog: Vec<Op>,
    /// Quanta to run together (0: none), and a trap in the lead core.
    turns: u64,
    trap: Option<u32>,
    until: u64,
}

struct Done {
    log: Vec<Entry>,
    snap: Vec<u8>,
    stats: bus::MachineStats,
    joined: u64,
}

fn run(spec: &Spec) -> Done {
    let log = Log::default();
    let out = Rc::new(Outside::default());
    let mut m = Machine::new(spec.quantum);
    m.set_overrun(spec.overrun);
    for i in 0..2u8 {
        let mut bus = SystemBus::new(CoreId(i), MemoryMap::bf703_with_ddr(0x10000));
        if i == 0 {
            bus.add_device(Box::new(Box1 {
                out: out.clone(),
                log: log.clone(),
                last: None,
            }))
            .unwrap();
        }
        let traps = spec.trap.filter(|_| i == 0);
        let cpu = Toy {
            id: i,
            prog: if i == 0 {
                spec.prog.clone()
            } else {
                vec![Op::Nop, Op::Stop, Op::Nop]
            },
            regs: Regs::default(),
            cycles: 0,
            latched: 0,
            ddr: (0, 0, 0),
            rate: 0,
            waits: (i == 1).then(|| out.clone()),
            taken: 0,
            trap: traps.map_or(Traps::EMPTY, |t| Traps::addrs([t])),
            log: log.clone(),
        };
        m.add_core(Box::new(cpu), bus, spec.hz[i as usize]);
    }
    let l = log.clone();
    m.set_event_hook(Some(Box::new(move |e: &FiredEvent| {
        l.borrow_mut().push(Entry::Event(e.time, e.token));
    })));
    let o = out.clone();
    m.set_turn_mark(Some(Rc::new(move || o.door.get() << 32 | o.board.get())));
    let mut seen = 0;
    while m.now_ns() < spec.until {
        let left = (spec.until - m.now_ns() - 1) / spec.quantum;
        m.set_turns(spec.turns.min(left));
        match m.run_quantum() {
            Progress::Ran => {}
            Progress::Breakpoint { core, pc } => {
                assert_eq!((core.0, Some(pc)), (0, spec.trap));
                // step off it, as a debugger does
                m.cpu_mut(CoreId(0))
                    .set_traps(TrapSlot::Debug, Traps::EMPTY);
                m.run_quantum_stepping(CoreId(0));
                let t = Traps::addrs([pc]);
                m.cpu_mut(CoreId(0)).set_traps(TrapSlot::Debug, t);
            }
            p => panic!("{p:?}"),
        }
        if m.suspension().is_none() && out.board.get() != seen {
            seen = out.board.get();
            log.borrow_mut().push(Entry::Board(m.now_ns()));
        }
    }
    let mut snap = Vec::new();
    m.snapshot(&mut snap).unwrap();
    let l = log.borrow().clone();
    Done {
        log: l,
        snap,
        stats: m.stats().clone(),
        joined: m.join_stats().quanta,
    }
}

/// Together against one by one: how many quanta were joined.
fn compare(spec: &Spec) -> u64 {
    let one = run(&Spec {
        turns: 0,
        ..spec.clone()
    });
    let many = run(spec);
    if let Some(i) =
        (0..one.log.len().max(many.log.len())).find(|&i| one.log.get(i) != many.log.get(i))
    {
        let near = i.saturating_sub(3);
        panic!(
            "entry {i} differs:\n one by one {:?}\n together   {:?}\n{spec:?}",
            &one.log[near.min(one.log.len())..(i + 2).min(one.log.len())],
            &many.log[near.min(many.log.len())..(i + 2).min(many.log.len())]
        );
    }
    assert_same_bytes(&one.snap, &many.snap, "snapshot");
    assert_eq!(one.joined, 0);
    assert_eq!(one.stats, many.stats, "the counters");
    many.joined
}

fn spec(prog: Vec<Op>) -> Spec {
    Spec {
        hz: [400_000_000, 400_000_000],
        quantum: 50,
        overrun: 20,
        prog,
        turns: 1000,
        trap: None,
        until: 40_000,
    }
}

/// `n` plain instructions, a stop point every few, before and after `ops`.
fn around(ops: &[Op], n: usize) -> Vec<Op> {
    let mut p: Vec<Op> = (0..n)
        .map(|i| if i % 7 == 3 { Op::Stop } else { Op::Nop })
        .collect();
    p.extend(ops);
    p.push(Op::Rd(TIME));
    p.extend((0..n).map(|i| if i % 5 == 1 { Op::Stop } else { Op::Nop }));
    p
}

#[test]
fn plain_code_beside_a_waiting_core_runs_in_few_runs() {
    let s = spec(around(&[], 300));
    assert!(compare(&s) > 700, "of 800 quanta");
}

/// Each kind of access by itself, at every place in a quantum.
#[test]
fn each_access_that_is_acted_on_between_turns_ends_the_run() {
    let kinds: &[(&str, &[Op])] = &[
        ("event", &[Op::Wr(EVENT, 170)]),
        ("event soon", &[Op::Wr(EVENT, 3)]),
        (
            "event and cancel",
            &[Op::Wr(EVENT, 900), Op::Nop, Op::Wr(CANCEL, 0)],
        ),
        (
            "event moved",
            &[Op::Wr(EVENT, 9000), Op::Stop, Op::Nop, Op::Wr(MOVE, 90)],
        ),
        ("door", &[Op::Wr(DOOR, 33)]),
        ("dma", &[Op::Wr(DMA, 512)]),
        ("ram", &[Op::Wr(RAM, 5)]),
        ("line", &[Op::Wr(PULSE, 0)]),
        ("stream", &[Op::Wr(STREAM, 1234)]),
        ("board", &[Op::Wr(BOARD, 0)]),
        ("time", &[Op::Rd(TIME)]),
    ];
    for (name, ops) in kinds {
        for n in 200..240 {
            eprintln!("{name} {n}");
            assert!(compare(&spec(around(ops, n))) > 0);
        }
    }
}

/// Random programs, clocks, quanta and limits.
#[test]
fn random_programs_are_the_same_together_and_one_by_one() {
    let mut joined = 0;
    for seed in 0..400 {
        let mut r = SplitMix64(seed);
        let rare = 20 + r.below(200);
        let stops = [6, 200][r.below(2) as usize];
        let prog = (0..100 + r.below(900))
            .map(|_| {
                if r.below(rare) != 0 {
                    return if r.chance(stops) { Op::Stop } else { Op::Nop };
                }
                match r.below(10) {
                    0 | 1 => Op::Wr(EVENT, 1 + r.below(2000)),
                    2 if r.chance(2) => Op::Wr(CANCEL, 0),
                    2 => Op::Wr(MOVE, 1 + r.below(300)),
                    3 => Op::Wr(DOOR, 1 + r.below(200)),
                    4 => Op::Wr(DMA, 1 + r.below(4000)),
                    5 => Op::Wr(RAM, r.below(256)),
                    6 => Op::Wr(PULSE, 0),
                    7 => Op::Wr(STREAM, 1 + r.below(1000)),
                    8 => Op::Wr(BOARD, 0),
                    _ => Op::Rd(TIME),
                }
            })
            .collect();
        let hz = [400_000_000, 200_000_000, 100_000_000, 333_000_000];
        joined += compare(&Spec {
            hz: [hz[r.below(3) as usize], hz[r.below(4) as usize]],
            quantum: [50, 100, 1000][r.below(3) as usize],
            overrun: [0, 5, 20, 90][r.below(4) as usize],
            prog,
            turns: [1, 3, 50, 5000][r.below(4) as usize],
            trap: r.chance(4).then(|| 2 * r.below(100) as u32),
            until: 50_000 + r.below(1000),
        });
    }
    assert!(joined > 10_000, "{joined} quanta joined");
}

/// None are run together beside a core that is not parked, under a turn probe, or for a core
/// whose quantum is not a whole number of cycles.
#[test]
fn quanta_that_cannot_be_joined_run_one_by_one() {
    let mut busy = around(&[Op::Wr(DOOR, 1 << 20)], 2);
    busy.extend([Op::Nop; 400]);
    let mut s = spec(busy);
    let late = compare(&s);
    assert!(late < 5, "{late} joined beside a running core");
    s = spec(around(&[], 300));
    s.hz[1] = 333_000_000;
    assert_eq!(compare(&s), 0);
}
