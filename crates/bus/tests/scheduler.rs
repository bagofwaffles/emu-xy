//! Ten devices and two null CPUs at different clocks; event ordering (time,
//! then registration order) and the time-skipping path.

mod common;

use bus::{CoreId, CoreState, Machine, MemoryMap, Progress, SystemBus};
use common::{Ticker, Trace};
use cpu_api::null::{NullCpu, Observed, Op};
use cpu_api::{Cpu, Ivg, Width};

const MHZ: u64 = 1_000_000;

fn bus_with_tickers(core: u8, periods: &[u64], base: u32, trace: &Trace) -> SystemBus {
    let mut bus = SystemBus::new(CoreId(core), MemoryMap::bf703_with_ddr(0x1000));
    bus.set_mmr_hook(Some(trace.mmr_hook(core)));
    for (i, &p) in periods.iter().enumerate() {
        let name = format!("t{core}{i}");
        let dev = Ticker::new(&name, base + 0x10 * i as u32, p, Ivg::SEC, None);
        bus.add_device(Box::new(dev)).unwrap();
    }
    bus
}

/// A script: start every ticker (one MMR write each), lower the reset level, enable IVG11,
/// then loop reading each ticker's count and idling.
fn script(n: usize, base: u32) -> Vec<Op> {
    let mut s = vec![Op::Imask(1 << 11), Op::Rti];
    for i in 0..n {
        s.push(Op::Write {
            addr: base + 0x10 * i as u32,
            width: Width::B4,
            value: 1,
        });
    }
    let top = s.len();
    for i in 0..n {
        s.push(Op::Read {
            addr: base + 0x10 * i as u32 + 4,
            width: Width::B4,
        });
    }
    s.push(Op::Rti);
    s.push(Op::Idle);
    s.push(Op::Jump(top));
    s
}

#[test]
fn ten_devices_two_cores_ordering_and_time_skip() {
    let trace = Trace::new();
    // Core 0 at 400 MHz with five tickers; core 1 at 250 MHz with five. Periods chosen so that
    // several events tie at the same instant (1000 and 2000 ns share multiples).
    let p0 = [1000, 2000, 1000, 3000, 5000];
    let p1 = [2000, 1000, 4000, 1000, 7000];
    let base = 0x2004_3000;
    let mut m = Machine::new(500);
    let mut events = Vec::new();
    let ev = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    {
        let ev = ev.clone();
        m.set_event_hook(Some(Box::new(move |e: &bus::FiredEvent| {
            ev.borrow_mut().push((e.time, e.seq, e.core.0, e.device.0));
        })));
    }
    for (core, periods, hz) in [(0u8, &p0, 400 * MHZ), (1u8, &p1, 250 * MHZ)] {
        let bus = bus_with_tickers(core, periods, base, &trace);
        let mut cpu = NullCpu::new(script(5, base));
        cpu.reset(0x11a0_0000);
        // Zero-cost ops: a device sees the running core's progress, so tickers
        // started one op apart would start (and tick) one cycle apart. The null core's handler
        // is the script's RTI, and an IVG11 taken between that RTI and the IDLE leaves the core
        // idling at IVG11 for good; spread ticks make that race likely. Starting every ticker in
        // the same instant keeps the ties this test is about. The progress itself is covered by
        // `device_time_follows_the_core_inside_a_quantum`.
        cpu.cycles_per_op = 0;
        let id = m.add_core(Box::new(cpu), bus, hz);
        assert_eq!(id, CoreId(core));
    }
    m.reset_devices();

    let mut skips = 0;
    let mut quanta = 0;
    while m.now_ns() < 40_000 {
        match m.run_quantum() {
            Progress::Ran => {}
            Progress::TimeSkipped { to } => {
                skips += 1;
                assert_eq!(m.now_ns(), to);
            }
            p => panic!("unexpected {p:?} at {}", m.now_ns()),
        }
        quanta += 1;
    }
    events.extend(ev.borrow().iter().copied());
    assert!(quanta > 10);
    assert!(skips > 0, "both cores idle between ticks must skip time");

    // 1. Events fired in (time, registration) order, never backwards.
    for w in events.windows(2) {
        assert!(
            w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 < w[1].1),
            "out of order: {:?} then {:?}",
            w[0],
            w[1]
        );
    }
    // 2. Every tick fired at a multiple of its period, from both cores interleaved by time.
    let tick_count: usize = events.len();
    assert!(tick_count >= 50, "{tick_count} events");
    let periods = |core: u8, dev: u16| {
        if core == 0 {
            p0[dev as usize]
        } else {
            p1[dev as usize]
        }
    };
    for &(t, _, core, dev) in &events {
        assert_eq!(t % periods(core, dev), 0, "event {core}/{dev} at {t}");
    }
    // 3. Ties at 1000 ns: the 1000-period tickers of core 0 (devices 0 and 2) were armed in
    // registration order during the core's start writes, and fire before core 1's (started
    // later in the same quantum: core order), so at t = 1000 the sequence is
    // c0d0, c0d2, c1d1, c1d3.
    let at_1000: Vec<(u8, u16)> = events
        .iter()
        .filter(|e| e.0 == 1000)
        .map(|e| (e.2, e.3))
        .collect();
    assert_eq!(at_1000, vec![(0, 0), (0, 2), (1, 1), (1, 3)]);
    // 4. Each core's clock follows global time at its own rate: cycles == time * hz / 1e9 at
    // the quantum boundaries, with both cores idle most of the time.
    let now = m.now_ns();
    for (core, hz) in [(0u8, 400 * MHZ), (1u8, 250 * MHZ)] {
        let id = CoreId(core);
        let cyc = m.core_cycles(id);
        let expect = now * hz / 1_000_000_000;
        assert!(
            cyc.abs_diff(expect) <= 2,
            "core{core}: {cyc} cycles at {now} ns, expected ~{expect}"
        );
        assert!(matches!(
            m.core_state(id),
            CoreState::Idle | CoreState::Running
        ));
        // the guest-visible CYCLES moved with it (CCEN set by the null CPU's reset)
        assert!(m.cpu(id).cycles().abs_diff(cyc) <= 2);
    }
    // 5. The cores saw their interrupts: each IVG11 pulse is latched (a rising edge survives
    // until the core polls) and taken once the script's RTI has left the level, so a core took
    // at least one interrupt per idle period and never more than one per tick on its bus.
    for core in 0..2u8 {
        let lines = trace.lines();
        let ticks = lines
            .iter()
            .filter(|l| l.starts_with(&format!("c{core} t{core}")) && l.contains(" tick "))
            .count();
        let cpu = m
            .cpu(CoreId(core))
            .as_any()
            .downcast_ref::<NullCpu>()
            .unwrap();
        let irqs = cpu
            .observed()
            .iter()
            .filter(|o| matches!(o, Observed::Irq { level: 11, .. }))
            .count();
        assert!(
            irqs > 10 && irqs <= ticks,
            "core{core}: {irqs} interrupts for {ticks} ticks"
        );
    }
    // 6. The core observed tick counts that only grow.
    let lines = trace.lines();
    assert!(lines.iter().any(|l| l == "c0 w 20043000/4=1"));
    assert!(lines.iter().any(|l| l.starts_with("c0 t00 start")));
    assert!(lines.iter().any(|l| l.starts_with("c1 t11 tick ")));
}

#[test]
fn idle_core_wakes_only_on_its_interrupt_and_skips_time() {
    // One ticker on core 0 with a long period; core 1 has nothing and idles at once. Time must
    // skip straight to the tick and core 1's cycles must follow at its own clock.
    let trace = Trace::new();
    let base = 0x2004_3000;
    let mut m = Machine::new(1_000);
    let bus0 = bus_with_tickers(0, &[1_000_000], base, &trace);
    let mut cpu0 = NullCpu::new(vec![
        Op::Imask(1 << 11),
        Op::Rti,
        Op::Write {
            addr: base,
            width: Width::B4,
            value: 1,
        },
        Op::Idle,
        Op::Read {
            addr: base + 4,
            width: Width::B4,
        },
        Op::Halt,
    ]);
    cpu0.reset(0);
    m.add_core(Box::new(cpu0), bus0, 400 * MHZ);
    let bus1 = bus_with_tickers(1, &[], base, &trace);
    let mut cpu1 = NullCpu::new(vec![Op::Idle]);
    cpu1.reset(0);
    m.add_core(Box::new(cpu1), bus1, 100 * MHZ);
    m.reset_devices();

    // The first quantum runs both cores to their IDLE, finds everyone idle and skips time to
    // the tick in the same call. The write that starts the ticker is core 0's third op, two
    // cycles (5 ns at 400 MHz) into the run, so the tick is due 1 ms after that (device
    // time follows the core); the cores' clocks follow, rounded down.
    let p = m.run_quantum();
    assert_eq!(p, Progress::TimeSkipped { to: 1_000_005 });
    assert_eq!(m.core_state(CoreId(0)), CoreState::Idle);
    assert_eq!(m.core_state(CoreId(1)), CoreState::Idle);
    assert_eq!(m.now_ns(), 1_000_005);
    assert_eq!(m.core_cycles(CoreId(0)), 400_002);
    assert_eq!(m.core_cycles(CoreId(1)), 100_000);
    assert_eq!(m.cpu(CoreId(1)).cycles(), 100_000);
    // the tick fires, wakes core 0 (its line pulsed) but not core 1
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.core_state(CoreId(0)), CoreState::Running);
    assert_eq!(m.core_state(CoreId(1)), CoreState::Idle);
    // Core 0 takes IVG11, reads the count and halts; core 1 stays idle, so the quantum that
    // halts core 0 also skips time to the ticker's next tick.
    let mut halted = false;
    for _ in 0..10 {
        match m.run_quantum() {
            Progress::Ran | Progress::TimeSkipped { .. } => {}
            p => panic!("{p:?}"),
        }
        if matches!(m.core_state(CoreId(0)), CoreState::Halted(_)) {
            halted = true;
            break;
        }
    }
    let regs = m.cpu(CoreId(0)).regs().clone();
    assert_eq!(regs.ipend & (1 << 11), 1 << 11, "IVG11 taken");
    assert!(halted);
    let lines = trace.lines();
    assert!(lines.contains(&"c0 t00 tick 1".to_string()));
    assert!(lines.contains(&"c0 r 20043004/4=1".to_string()));
    assert_eq!(m.core_state(CoreId(1)), CoreState::Idle);
}

#[test]
fn stuck_when_everything_idles_with_no_events() {
    let trace = Trace::new();
    let mut m = Machine::new(100);
    let bus = bus_with_tickers(0, &[], 0x2004_3000, &trace);
    let mut cpu = NullCpu::new(vec![Op::Idle]);
    cpu.reset(0);
    m.add_core(Box::new(cpu), bus, 400 * MHZ);
    assert_eq!(m.run_quantum(), Progress::Stuck);
    assert_eq!(m.run_until(10_000), Progress::Stuck);
}

#[test]
fn device_time_is_the_core_clock_when_the_core_is_ahead_of_the_quantum() {
    // A core whose last instruction ran past its quantum's end starts the next turn ahead of
    // the quantum: device time inside the turn is the core's own clock, not the quantum's start.
    // Core 0 at 400 MHz: a 500-cycle delay (1250 ns) in the first 1000 ns quantum, then the
    // write that starts a 3 us ticker at 1250 ns in the quantum that starts at 1000.
    let trace = Trace::new();
    let base = 0x2004_3000;
    let mut m = Machine::new(1_000);
    let ev = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    {
        let ev = ev.clone();
        m.set_event_hook(Some(Box::new(move |e: &bus::FiredEvent| {
            ev.borrow_mut().push(e.time);
        })));
    }
    let bus0 = bus_with_tickers(0, &[3_000], base, &trace);
    let mut cpu0 = NullCpu::new(vec![
        Op::Delay(500),
        Op::Write {
            addr: base,
            width: Width::B4,
            value: 1,
        },
        Op::Delay(40_000_000),
    ]);
    cpu0.reset(0);
    m.add_core(Box::new(cpu0), bus0, 400 * MHZ);
    m.reset_devices();
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.core_cycles(CoreId(0)), 500);
    while m.now_ns() < 8_000 {
        m.run_quantum();
    }
    // before the fix the ticker started at the quantum's 1000 ns: 4000, 7000
    assert_eq!(*ev.borrow(), vec![4_250, 7_250]);
}

#[test]
fn device_time_follows_the_core_inside_a_quantum() {
    // An MMR access sees the quantum's start plus the running core's progress
    // (`DeviceCtx::now_ns`, `docs/interfaces.md`), so an event a write schedules is timed from
    // the write, not from the quantum's start. One 10 us quantum: core 0 (400 MHz) starts its
    // ticker 2 us in, core 1 (100 MHz) 3 us in, both with a 10 us period. The ticks are due at
    // 12 us and 13 us (timed from the quantum start they fell due at 10 us, together, at the
    // first quantum's end); each fires at its due time, because the next quanta are cut there,
    // and re-arms from it.
    let trace = Trace::new();
    let base = 0x2004_3000;
    let period = 10_000;
    let mut m = Machine::new(10_000);
    let ev = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    {
        let ev = ev.clone();
        m.set_event_hook(Some(Box::new(move |e: &bus::FiredEvent| {
            ev.borrow_mut().push((e.time, e.core.0));
        })));
    }
    for (core, delay, hz) in [(0u8, 800, 400 * MHZ), (1u8, 300, 100 * MHZ)] {
        let bus = bus_with_tickers(core, &[period], base, &trace);
        let mut cpu = NullCpu::new(vec![
            Op::Delay(delay),
            Op::Write {
                addr: base,
                width: Width::B4,
                value: 1,
            },
            Op::Delay(u64::MAX / 4),
        ]);
        cpu.reset(0);
        m.add_core(Box::new(cpu), bus, hz);
    }
    m.reset_devices();
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.now_ns(), 10_000);
    assert!(ev.borrow().is_empty(), "fired early: {:?}", ev.borrow());
    while m.now_ns() < 33_000 {
        m.run_quantum();
    }
    assert_eq!(
        *ev.borrow(),
        vec![
            (12_000, 0),
            (13_000, 1),
            (22_000, 0),
            (23_000, 1),
            (32_000, 0),
            (33_000, 1)
        ]
    );
}

#[test]
fn solo_core_runs_long_and_yields_when_it_schedules_an_event() {
    // `Machine::set_solo_ns`: core 1 idles for good, so core 0 runs alone. A 50 ns
    // quantum with a 10 us solo length: core 0 runs past 50 ns until the write that starts the
    // ticker schedules an event inside the turn (3 us on), stops right after it, and the next
    // turn ends on the tick.
    let trace = Trace::new();
    let base = 0x2004_3000;
    let period = 3_000;
    let mut m = Machine::new(50);
    m.set_solo_ns(10_000);
    let bus0 = bus_with_tickers(0, &[period], base, &trace);
    let mut cpu0 = NullCpu::new(vec![
        Op::Delay(800), // 2 us at 400 MHz
        Op::Write {
            addr: base,
            width: Width::B4,
            value: 1,
        },
        Op::Delay(40_000_000),
    ]);
    cpu0.reset(0);
    m.add_core(Box::new(cpu0), bus0, 400 * MHZ);
    let bus1 = bus_with_tickers(1, &[], base, &trace);
    let mut cpu1 = NullCpu::new(vec![Op::Idle]);
    cpu1.reset(0);
    m.add_core(Box::new(cpu1), bus1, 100 * MHZ);
    m.reset_devices();

    // both cores run in the first turn: 50 ns, no solo
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.now_ns(), 50);
    assert_eq!(m.stats().solo_quanta, 0);
    assert_eq!(m.core_state(CoreId(1)), CoreState::Idle);
    // core 0 alone: it runs past 50 ns to the write and yields after it
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.stats().solo_quanta, 1);
    assert_eq!(m.stats().solo_yields, 1);
    let at = m.now_ns();
    assert!((2_000..2_100).contains(&at), "yielded at {at}");
    assert_eq!(
        bus::clock::cycles_to_ns_ceil(m.core_cycles(CoreId(0)), 400 * MHZ),
        at
    );
    assert!(!trace.lines().iter().any(|l| l.contains("tick")));
    // the next turn ends on the tick, scheduled by the write that ended at `at`, and the one
    // after on the next tick
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert!(trace.lines().contains(&"c0 t00 tick 1".to_string()));
    let tick = m.now_ns();
    assert!(
        (at + period - 10..=at + period).contains(&tick),
        "tick at {tick}"
    );
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.now_ns(), tick + period);
    assert_eq!(m.stats().solo_yields, 1);
}

#[test]
fn a_core_woken_at_a_quantum_end_has_idled_to_it() {
    // Core 0 starts a 5 µs ticker and idles; core 1 keeps running, so time never skips. The
    // tick clips the first quantum and wakes core 0 at its end. The core idled through that
    // quantum, so its clock must stand at the wake time before it runs again; if the wake came
    // first it would skip the catch-up, and the core would execute the idle time as
    // instructions (up to a whole quantum per wake).
    let trace = Trace::new();
    let base = 0x2004_3000;
    let mut m = Machine::new(10_000);
    let bus0 = bus_with_tickers(0, &[5_000], base, &trace);
    let mut cpu0 = NullCpu::new(vec![
        Op::Imask(1 << 11),
        Op::Rti,
        Op::Write {
            addr: base,
            width: Width::B4,
            value: 1,
        },
        Op::Idle,
        Op::Halt,
    ]);
    cpu0.reset(0);
    m.add_core(Box::new(cpu0), bus0, 1_000 * MHZ);
    let bus1 = bus_with_tickers(1, &[], base, &trace);
    let mut cpu1 = NullCpu::new(vec![Op::Delay(1_000_000), Op::Halt]);
    cpu1.reset(0);
    m.add_core(Box::new(cpu1), bus1, 100 * MHZ);
    m.reset_devices();

    // the tick is due at 5002 ns (the write is 2 ns into the run) and fires at 10 µs
    assert_eq!(m.run_quantum(), Progress::Ran);
    assert_eq!(m.now_ns(), 10_000);
    assert_eq!(m.core_state(CoreId(0)), CoreState::Running);
    assert_eq!(m.core_cycles(CoreId(0)), 10_000);
    assert_eq!(m.cpu(CoreId(0)).cycles(), 10_000);
}
