//! Two runs of a scripted scenario produce identical traces and identical
//! snapshots, over many generated scenarios; and a run restored from a snapshot continues
//! identically to the run that was never interrupted.

mod common;

use bus::{CoreId, Machine, MemoryMap, Progress, SystemBus};
use common::{assert_same_bytes, Latch, SplitMix64, Ticker, Trace};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Cpu, Ivg, Width};

const MHZ: u64 = 1_000_000;
const TICK_BASE: u32 = 0x2004_3000;
const LATCH_BASE: u32 = 0x2005_5000;
const RAM: [(u32, u32); 3] = [
    (0x1180_0000, 0x8000),
    (0x0800_0000, 0x4_0000),
    (0x11b0_0000, 0x2000),
];

/// A generated scenario.
#[derive(Clone, Debug)]
struct Scenario {
    quantum_ns: u64,
    clocks: [u64; 2],
    periods: [Vec<u64>; 2],
    scripts: [Vec<Op>; 2],
    quanta: usize,
}

fn gen_script(g: &mut SplitMix64, n_tickers: usize) -> Vec<Op> {
    let len = 8 + g.below(40) as usize;
    let mut s = Vec::with_capacity(len);
    for i in 0..len {
        let op = match g.below(14) {
            0 | 1 => Op::Write {
                addr: TICK_BASE + 0x10 * g.below(n_tickers as u64) as u32,
                width: Width::B4,
                value: if g.chance(4) { 2 } else { 1 },
            },
            2 => Op::Read {
                addr: TICK_BASE + 0x10 * g.below(n_tickers as u64) as u32 + 4,
                width: Width::B4,
            },
            3 => Op::Write {
                addr: LATCH_BASE + if g.chance(2) { 4 } else { 0 },
                width: Width::B4,
                value: g.below(4),
            },
            4 => Op::Read {
                addr: LATCH_BASE,
                width: Width::B4,
            },
            5 | 6 => {
                let (base, size) = RAM[g.below(3) as usize];
                let w = [Width::B1, Width::B2, Width::B4][g.below(3) as usize];
                let addr = base + (g.below(u64::from(size) - 8) as u32 & !3);
                if g.chance(2) {
                    Op::Write {
                        addr,
                        width: w,
                        value: g.next_u64(),
                    }
                } else {
                    Op::Read { addr, width: w }
                }
            }
            7 => Op::Read {
                // an unmodelled MMR: the backing store
                addr: 0x2000_0000 + (g.below(0x100) as u32) * 4,
                width: Width::B4,
            },
            8 => Op::Delay(g.below(5000)),
            9 => Op::Idle,
            10 => Op::Rti,
            11 => Op::Imask(if g.chance(2) { 1 << 11 } else { 0 }),
            12 => Op::Jump(g.below(i as u64 + 1) as usize),
            _ => Op::Delay(1),
        };
        s.push(op);
    }
    s
}

fn gen_scenario(seed: u64) -> Scenario {
    let mut g = SplitMix64(seed);
    let n = 1 + g.below(5) as usize;
    let mut periods = [Vec::new(), Vec::new()];
    for p in &mut periods {
        for _ in 0..n {
            p.push(100 * (1 + g.below(50)));
        }
    }
    Scenario {
        quantum_ns: 1 + g.below(3000),
        clocks: [(50 + g.below(400)) * MHZ, (50 + g.below(400)) * MHZ],
        scripts: [gen_script(&mut g, n), gen_script(&mut g, n)],
        periods,
        quanta: 20 + g.below(200) as usize,
    }
}

fn build(sc: &Scenario, trace: &Trace) -> Machine {
    let mut m = Machine::new(sc.quantum_ns);
    {
        let t = trace.clone();
        m.set_event_hook(Some(Box::new(move |e: &bus::FiredEvent| {
            t.push(format!(
                "ev {} {} c{} d{} {}",
                e.time, e.seq, e.core.0, e.device.0, e.token
            ));
        })));
    }
    for core in 0..2u8 {
        let mut bus = SystemBus::new(CoreId(core), MemoryMap::bf703_with_ddr(0x1000));
        bus.set_mmr_hook(Some(trace.mmr_hook(core)));
        bus.read_or(0x2000_0004, 0x100);
        bus.mmr_init(0x2000_0008, 0x5);
        // a peer chain: ticker i notifies ticker i+1 (the last notifies the latch)
        let n = sc.periods[core as usize].len();
        for (i, &p) in sc.periods[core as usize].iter().enumerate() {
            let peer = Some(bus::DeviceId((i as u16 + 1) % (n as u16 + 1)));
            let d = Ticker::new(
                &format!("t{core}{i}"),
                TICK_BASE + 0x10 * i as u32,
                p,
                Ivg::SEC,
                peer,
            );
            bus.add_device(Box::new(d)).unwrap();
        }
        bus.add_device(Box::new(Latch::new("latch", LATCH_BASE, Ivg::general(12))))
            .unwrap();
        let mut cpu = NullCpu::new(sc.scripts[core as usize].clone());
        cpu.reset(0x11a0_0000);
        m.add_core(Box::new(cpu), bus, sc.clocks[core as usize]);
    }
    m.reset_devices();
    m
}

fn run(m: &mut Machine, quanta: usize) -> Vec<Progress> {
    (0..quanta)
        .map(|_| m.run_quantum())
        .take_while(|p| !matches!(p, Progress::Stuck))
        .collect()
}

fn snap(m: &Machine) -> Vec<u8> {
    let mut v = Vec::new();
    m.snapshot(&mut v).unwrap();
    v
}

#[test]
fn two_runs_are_identical() {
    let mut scenarios = 0;
    let mut nonempty = 0;
    for seed in 0..300u64 {
        let sc = gen_scenario(seed);
        let (ta, tb) = (Trace::new(), Trace::new());
        let mut a = build(&sc, &ta);
        let mut b = build(&sc, &tb);
        let pa = run(&mut a, sc.quanta);
        let pb = run(&mut b, sc.quanta);
        assert_eq!(pa, pb, "seed {seed}: progress differs");
        assert_eq!(ta.lines(), tb.lines(), "seed {seed}: traces differ");
        assert_same_bytes(&snap(&a), &snap(&b), &format!("seed {seed}: snapshots"));
        for c in 0..2u8 {
            assert_eq!(a.cpu(CoreId(c)).regs(), b.cpu(CoreId(c)).regs());
        }
        scenarios += 1;
        if ta.lines().len() > 20 {
            nonempty += 1;
        }
    }
    assert_eq!(scenarios, 300);
    assert!(nonempty > 150, "{nonempty} scenarios produced traces");
}

#[test]
fn restore_continues_identically() {
    let mut checked = 0;
    for seed in 1000..1150u64 {
        let sc = gen_scenario(seed);
        let (ta, tb) = (Trace::new(), Trace::new());
        let mut a = build(&sc, &ta);
        let split = sc.quanta / 3;
        run(&mut a, split);
        let s1 = snap(&a);
        let mut b = build(&sc, &tb);
        b.restore(&mut s1.as_slice()).unwrap();
        assert_same_bytes(&snap(&b), &s1, &format!("seed {seed}: restore identity"));
        // from here, the traces of a and b must agree line for line
        let before = ta.lines().len();
        let pa = run(&mut a, sc.quanta - split);
        let pb = run(&mut b, sc.quanta - split);
        assert_eq!(pa, pb, "seed {seed}");
        assert_eq!(
            ta.lines()[before..],
            tb.lines()[..],
            "seed {seed}: continuation differs"
        );
        assert_same_bytes(
            &snap(&a),
            &snap(&b),
            &format!("seed {seed}: final snapshots"),
        );
        checked += 1;
    }
    assert_eq!(checked, 150);
}

#[test]
fn a_changed_input_changes_the_trace() {
    // Negative control for the comparison above: a one-value difference in the script is seen.
    let sc = gen_scenario(7);
    let mut sc2 = sc.clone();
    sc2.scripts[0].insert(
        0,
        Op::Write {
            addr: 0x2000_0100,
            width: Width::B4,
            value: 0x77,
        },
    );
    let (ta, tb) = (Trace::new(), Trace::new());
    let mut a = build(&sc, &ta);
    let mut b = build(&sc2, &tb);
    run(&mut a, sc.quanta);
    run(&mut b, sc.quanta);
    assert_ne!(ta.lines(), tb.lines());
    assert_ne!(snap(&a), snap(&b));
}

#[test]
fn snapshot_rejects_a_different_rom() {
    let sc = gen_scenario(3);
    let t = Trace::new();
    let mut a = build(&sc, &t);
    a.bus_mut(CoreId(0)).load(0x0400_0000, &[1, 2, 3]).unwrap();
    let s = snap(&a);
    let mut b = build(&sc, &Trace::new());
    let err = b.restore(&mut s.as_slice()).unwrap_err();
    assert!(err.to_string().contains("ROM"), "{err}");
}
