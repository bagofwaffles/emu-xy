//! The panel's "where" counts idle time as idle (`docs/frontend.md`, "The panel").
//!
//! A synthetic machine, nothing from any firmware: the master (a `cpu-bf` interpreter at
//! 20 MHz, slow so the test is quick in debug) runs an unnamed loop `LINK 0; IDLE; UNLINK;
//! JUMP` a few hundred bytes above a named entry, and a device raises its IVG11 periodically;
//! the handler spins a while and returns. The slave (a scripted core) never idles, so the
//! machine never skips time: every tick fires at a quantum's end and wakes the master there,
//! before it has executed anything.
//!
//! The machine is stepped as `OsPlatform::step` steps the board, in 1 ms slices through
//! `sampling::Sampler::slice`. Over a second the `(idle)` share must agree with one less the
//! load (cycles executed over cycles elapsed, the panel's figure) within 5 points, the
//! handler's time must be seen under its own name (or as `(woken)` when each run of it is
//! shorter than a quantum), and the named entry below the idle loop must not take the idle time.
//! Two ticks: every 1 ms, at the slice boundaries (a quarter of each millisecond in the
//! handler), and every 25 µs (about 5 µs in the handler, under the 10 µs quantum).

use bus::{
    CoreId, CoreState, Device, DeviceCtx, Machine, MemoryMap, MmrRead, MmrWrite, Progress, Range,
    SystemBus,
};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Cpu, Ivg, Width};
use frontend::metrics::{self, Names, IDLE_KEY, WOKEN_KEY};
use frontend::sampling::{self, Runs, Sampler};
use std::io::{Read, Write};

const CODE: u32 = 0x11a0_0000;
const STACK: u32 = 0x1180_7ff0;
const TICKER: u32 = 0x2004_3000;
const MASTER_HZ: u64 = 20_000_000;
const SLICE_NS: u64 = 1_000_000;
const QUANTUM_NS: u64 = 10_000;
const IDLE_LOOP: u32 = CODE + 0x300;
const BELOW: u32 = CODE + 0x100;
const ISR: u32 = CODE + 0x400;

/// The master's program, (offset from `CODE`, 16-bit words), assembled with the Blackfin+ GNU
/// assembler from the source in the comments (our own code); the spin count is the handler's
/// sixth word.
fn program(spin: u16) -> [(u32, Vec<u16>); 4] {
    [
        (
            0x000,
            vec![
                0xe108, 0x2000, // P0.L = 0x2000;
                0xe148, 0x1fc0, // P0.H = 0x1fc0;      the EVT base
                0xe109, 0x0400, // P1.L = isr;
                0xe149, 0x11a0, // P1.H = isr;
                0xbec1, //         [P0 + 0x2c] = P1;   EVT11
                0xe180, 0x0800, // R0 = 0x800 (Z);
                0xe600, 0x0041, // [P0 + 0x104] = R0;  IMASK: IVG11
                0xe109, 0x0300, // P1.L = idle_loop;
                0xe149, 0x11a0, // P1.H = idle_loop;
                0x3e59, //         RETI = P1;
                0x0011, //         RTI;                leave the reset event
            ],
        ),
        // a named entry below the idle loop
        (0x100, vec![0x0010]), // below: RTS;
        (
            0x300,
            vec![
                0xe800, 0x0000, // idle_loop: LINK 0;
                0x0020, //         IDLE;
                0xe801, 0x0000, // UNLINK;
                0x2ffb, //         JUMP.S idle_loop;
            ],
        ),
        (
            0x400,
            vec![
                0xe10a, 0x3000, // isr: P2.L = 0x3000;
                0xe14a, 0x2004, // P2.H = 0x2004;      the ticker
                0x6009, //         R1 = 1;
                0x9311, //         [P2] = R1;          acknowledge
                0xe181, spin,   //   R1 = spin (Z);
                0x67f9, //         spin: R1 += -1;
                0x0c01, //         CC = R1 == 0;
                0x17fe, //         IF !CC JUMP spin (BP);
                0x0011, //         RTI;
            ],
        ),
    ]
}

/// Raises IVG11 every `period_ns` from `period_ns`; a write to its register lowers it.
struct Ticker {
    period_ns: u64,
}

impl Device for Ticker {
    fn name(&self) -> &str {
        "ticker"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(TICKER, 0x100)]
    }
    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        ctx.schedule(self.period_ns, 1);
    }
    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, _addr: u32, _width: Width) -> MmrRead {
        MmrRead::Backing
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, _v: u64) -> MmrWrite {
        if addr == TICKER {
            ctx.set_irq(Ivg::SEC, false);
            return MmrWrite::Handled;
        }
        MmrWrite::Backing
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, _token: u64) {
        ctx.set_irq(Ivg::SEC, true);
        ctx.schedule(self.period_ns, 1);
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

fn machine(period_ns: u64, spin: u16) -> (Machine, CoreId) {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
    for (off, words) in program(spin) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        bus.load(CODE + off, &bytes).expect("load");
    }
    bus.add_device(Box::new(Ticker { period_ns }))
        .expect("device");
    let mut cpu = cpu_bf::interp::Interp::new();
    cpu.reset(CODE);
    let r = cpu.regs_mut();
    (r.sp, r.usp, r.fp) = (STACK, STACK, STACK);
    let slave = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
    let mut m = Machine::new(QUANTUM_NS);
    let id = m.add_core(Box::new(cpu), bus, MASTER_HZ);
    let sbus = SystemBus::new(CoreId(1), MemoryMap::bf703_with_ddr(0x1000));
    m.add_core(Box::new(slave), sbus, MASTER_HZ);
    m.reset_devices();
    (m, id)
}

fn names() -> Names {
    Names::new([(BELOW, "below".to_string()), (ISR, "isr".to_string())])
}

struct Run<'a>(&'a mut Machine);

impl Runs for Run<'_> {
    fn run_to(&mut self, until_ns: u64) -> bool {
        !matches!(
            self.0.run_until(until_ns),
            Progress::Stuck | Progress::Breakpoint { .. }
        )
    }
    fn machine(&mut self) -> &Machine {
        self.0
    }
}

/// The shares of a second of slices: (load, idle, isr, woken, below), after a settling
/// stretch, sampled by a sampler that runs `approach_ns` short of each point in one piece.
fn shares(period_ns: u64, spin: u16, approach_ns: u64) -> [f64; 5] {
    let (mut m, id) = machine(period_ns, spin);
    let names = names();
    let mut s = Sampler::new(&[id], 1000, approach_ns);
    for _ in 0..20 {
        assert!(s.slice(&mut Run(&mut m), SLICE_NS, &names));
    }
    s.clear();
    let (t0, e0) = (m.now_ns(), m.stats().executed[0]);
    for _ in 0..1000 {
        assert!(s.slice(&mut Run(&mut m), SLICE_NS, &names));
    }
    let clock = (m.now_ns() - t0) as f64 * MASTER_HZ as f64 / 1e9;
    let load = (m.stats().executed[0] - e0) as f64 / clock;
    let p = s.profile(0).expect("profile");
    let share = |k| f64::from(p.count(k)) / p.len() as f64;
    let top: Vec<_> = p.top(4).iter().map(|h| metrics::place(&names, h)).collect();
    let v = [
        load,
        share(IDLE_KEY),
        share(ISR),
        share(WOKEN_KEY),
        share(BELOW),
    ];
    eprintln!("tick {period_ns} ns, approach {approach_ns} ns: [load, idle, isr, woken, below] {v:.3?}; {top:?}");
    v
}

#[test]
fn a_core_woken_at_a_slice_boundary_is_sampled_idle() {
    let (mut m, id) = machine(SLICE_NS, 1666);
    // to the first tick, which fires at the quantum's end and wakes the master there
    m.run_until(SLICE_NS);
    assert_eq!(m.now_ns(), SLICE_NS);
    assert_eq!(m.core_state(id), CoreState::Running, "woken");
    let pc = m.cpu(id).regs().pc;
    assert!(
        (IDLE_LOOP..IDLE_LOOP + 0xc).contains(&pc),
        "still in the idle loop: {pc:08x}"
    );
    let names = names();
    assert!(sampling::idle(&m, id), "woken, nothing executed since IDLE");
    let (key, _) = sampling::sample_now(&sampling::seen(&m, id), &names);
    assert_eq!(key, IDLE_KEY);
    // once it runs it takes the event and is in the handler
    m.run_until(SLICE_NS + QUANTUM_NS);
    assert!(!sampling::idle(&m, id));
    let (key, _) = sampling::sample_now(&sampling::seen(&m, id), &names);
    assert_eq!(key, ISR, "in the handler");
}

/// A tick at the slice boundaries, a quarter of each millisecond in the handler.
#[test]
fn the_idle_share_agrees_with_the_load() {
    let [load, idle, isr, woken, below] = shares(SLICE_NS, 1666, 2 * QUANTUM_NS);
    assert!((0.2..0.3).contains(&load), "the handler's load: {load}");
    assert!(
        (idle - (1.0 - load)).abs() < 0.05,
        "(idle) {idle:.3} against 1 - load {:.3}",
        1.0 - load
    );
    assert!((isr - load).abs() < 0.05, "isr {isr:.3}, load {load:.3}");
    assert!(woken < 0.01, "(woken) {woken:.3}");
    assert!(below < 0.01, "the entry below the idle loop: {below:.3}");
    // the handler's entry shows where in it the time is: the spin, 0x10 in
    let (mut m, id) = machine(SLICE_NS, 1666);
    let mut s = Sampler::new(&[id], 1000, 2 * QUANTUM_NS);
    for _ in 0..200 {
        s.slice(&mut Run(&mut m), SLICE_NS, &names());
    }
    let h = s.profile(0).expect("profile").top(4);
    let h = h.iter().find(|h| h.key == ISR).expect("isr");
    let at = metrics::place(&names(), h).at;
    assert!(["+0x10", "+0x12", "+0x14"].contains(&at.as_str()), "{at}");
}

/// A tick every 25 µs, about 5 µs in the handler: every run of it begins at a quantum's end
/// and is over before the next one.
#[test]
fn runs_shorter_than_a_quantum_are_not_counted_idle() {
    let [load, idle, isr, woken, below] = shares(25_000, 30, 2 * QUANTUM_NS);
    assert!((0.15..0.3).contains(&load), "the handler's load: {load}");
    assert!(
        (idle - (1.0 - load)).abs() < 0.05,
        "(idle) {idle:.3} against 1 - load {:.3}",
        1.0 - load
    );
    assert!(
        (woken + isr - load).abs() < 0.05,
        "(woken) {woken:.3} + isr {isr:.3}, load {load:.3}"
    );
    assert!(below < 0.01, "the entry below the idle loop: {below:.3}");
    // the negative control: a sample at the first quantum end at or after the point (no
    // approach) sees each short run over, and counts the handler's time idle
    let [load, idle, ..] = shares(25_000, 30, 0);
    assert!(
        idle - (1.0 - load) > 0.1,
        "(idle) {idle:.3}, 1 - load {:.3}",
        1.0 - load
    );
}
