//! The SPORT TDM link between the cores: the slave's SPORT0 (the clock owner, with the codec port)
//! and the master's SPORT1 on their own buses in one machine, each half programmed as `sport_init`
//! programs it (`// observed:`). The slave's secondary transmit words reach the master's receive
//! buffer and the master's reach the slave's, block interrupts fire on DMA1 (slave) and DMA2
//! (master) once per 64 frames, and two runs give the same trace. The slave's half A frame sync
//! comes in on PA12 (its GPIO tells the SPORT of the pin's `FER`), and the OS's link align, which
//! takes PA12 off the SPORT for about a frame once a block until the master's blocks and the
//! slave's start together, converges.

use bus::{CoreId, DeviceId, Machine, MemoryMap, SystemBus};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Bus, MmrEvent, Width};
use devices::dma::{self, Dma};
use devices::gpio::{self, Gpio};
use devices::sec::{self, Sec, SCTL_SEN_IEN};
use devices::sport::{
    self, CodecPort, CodecPortHandle, Sport, SportConfig, TdmLink, TdmLinkHandle,
};
use devices::stream::YCNT;
use std::cell::RefCell;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;

const SEC: DeviceId = DeviceId(0);
const DMA: DeviceId = DeviceId(1);
const SPORT: DeviceId = DeviceId(2);
const GPIO: DeviceId = DeviceId(3);
const M: CoreId = CoreId(0);
const S: CoreId = CoreId(1);
const OUT: u32 = 0x1190_0000;
const IN_A: u32 = 0x1190_2000;
const IN_B: u32 = 0x1190_2c00;
const D_TX: u32 = 0x11b0_07d0;
const D_RX1: u32 = 0x11b0_07d8;
const D_RX2: u32 = 0x11b0_07e0;

fn build_bus(core: CoreId, link: &TdmLinkHandle, codec: &CodecPortHandle, log: &Log) -> SystemBus {
    let master = core == M;
    let mut b = SystemBus::new(core, MemoryMap::bf703_with_ddr(0x10_0000));
    let l = log.clone();
    let c = core.0;
    b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
        if let MmrEvent::Line(s) = e {
            l.borrow_mut().push(format!("{c} {s}"));
        }
    })));
    assert_eq!(b.add_device(Box::new(Sec::new())).unwrap(), SEC);
    let (ch_a, ch_b, sid_a, sid_b) = if master {
        (2u8, 3u8, sport::DMA2_SID, sport::DMA3_SID)
    } else {
        (0, 1, sport::DMA0_SID, sport::DMA1_SID)
    };
    let mut d = Dma::with_default_clock(SEC);
    d.set_sid(ch_a, sid_a);
    d.set_sid(ch_b, sid_b);
    d.set_paced(ch_a, SPORT);
    d.set_paced(ch_b, SPORT);
    assert_eq!(b.add_device(Box::new(d)).unwrap(), DMA);
    let (cfg, port) = if master {
        (SportConfig::sport1_master(), None)
    } else {
        (
            SportConfig {
                fs_pins: [Some(sport::SPT0_AFS_PIN), None],
                ..SportConfig::sport0_slave(sport::DEFAULT_FRAME_HZ, Some((M, SPORT)))
            },
            Some(codec.clone()),
        )
    };
    assert_eq!(
        b.add_device(Box::new(Sport::new(cfg, link.clone(), port, DMA)))
            .unwrap(),
        SPORT
    );
    let mut g = Gpio::new([0; 3]);
    if !master {
        g.add_pin_listener(gpio::PORT_A, 1 << 12, SPORT);
    }
    assert_eq!(b.add_device(Box::new(g)).unwrap(), GPIO);
    b.write(sec::CCTL0, Width::B4, 1).unwrap();
    b.write(sec::GCTL, Width::B4, 1).unwrap();
    for sid in [sid_a, sid_b] {
        b.write(sec::SCTL0 + 8 * sid, Width::B4, u64::from(SCTL_SEN_IEN))
            .unwrap();
    }
    b
}

fn w(m: &mut Machine, core: CoreId, addr: u32, v: u32) {
    m.with_bus(core, |b| b.write(addr, Width::B4, u64::from(v)).unwrap());
}

fn r(m: &mut Machine, core: CoreId, addr: u32) -> u32 {
    m.with_bus(core, |b| b.read(addr, Width::B4).unwrap() as u32)
}

/// `sport_init` for one core: the descriptors, both halves, both channels, then the start.
fn sport_init(m: &mut Machine, core: CoreId) {
    let master = core == M;
    let base = if master {
        sport::SPORT1_BASE
    } else {
        sport::SPORT0_BASE
    };
    let (ch_a, ch_b) = if master { (2u8, 3u8) } else { (0, 1) };
    // slots and lines as the OS programs them
    let (slots_a, slots_b, lines) = if master {
        (8u32, 6u32, 1u32)
    } else {
        (6, 8, 2)
    };
    for (a, ws) in [
        (D_TX, [D_TX, OUT]),
        (D_RX1, [D_RX2, IN_A]),
        (D_RX2, [D_RX1, IN_B]),
    ] {
        w(m, core, a, ws[0]);
        w(m, core, a + 4, ws[1]);
    }
    if !master {
        // PA12 to its peripheral, SPT0_AFS
        w(m, core, gpio::reg(gpio::PORT_A, gpio::FER_SET), 1 << 12);
    }
    let a = base;
    w(m, core, a + sport::CTL, 0x0008_11f0);
    w(m, core, a + sport::MCTL, ((slots_a - 1) << 8) | 0x11);
    w(m, core, a + sport::CS0, 0xffff >> (16 - slots_a));
    w(m, core, dma::reg(ch_a, dma::DSCPTR_NXT), D_RX1);
    w(m, core, dma::reg(ch_a, dma::XCNT), 64 * lines * slots_a);
    w(m, core, dma::reg(ch_a, dma::XMOD), 4);
    w(m, core, dma::reg(ch_a, YCNT), 0);
    w(m, core, dma::reg(ch_a, dma::YMOD), 0);
    w(m, core, dma::reg(ch_a, dma::CFG), 0x0011_4226);
    let bb = base + sport::HALF_B;
    w(m, core, bb + sport::CTL, 0x0208_11f0);
    w(m, core, bb + sport::MCTL, ((slots_b - 1) << 8) | 0x11);
    w(m, core, bb + sport::CS0, 0xffff >> (16 - slots_b));
    w(m, core, dma::reg(ch_b, dma::DSCPTR_NXT), D_TX);
    w(m, core, dma::reg(ch_b, dma::XCNT), lines * slots_b);
    w(m, core, dma::reg(ch_b, dma::XMOD), 0x100);
    w(m, core, dma::reg(ch_b, YCNT), 64);
    w(
        m,
        core,
        dma::reg(ch_b, dma::YMOD),
        4u32.wrapping_sub(0x100 * (lines * slots_b - 1)),
    );
    w(m, core, dma::reg(ch_b, dma::CFG), 0x0421_4224);
    // start
    w(m, core, dma::reg(ch_a, dma::CFG), 0x0011_4227);
    w(m, core, dma::reg(ch_b, dma::CFG), 0x0421_4225);
    let en = if master {
        sport::CTL_SPENSEC
    } else {
        sport::CTL_SPENPRI | sport::CTL_SPENSEC
    };
    w(m, core, a + sport::CTL, 0x0008_11f0 | en);
    w(m, core, bb + sport::CTL, 0x0208_11f0 | en);
}

fn run() -> (Vec<String>, Vec<u32>, Vec<u32>) {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = TdmLink::new();
    let codec = CodecPort::new();
    let mut m = Machine::new(5_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &codec, &log);
        m.add_core(
            Box::new(NullCpu::new(vec![Op::Delay(100), Op::Jump(0)])),
            bus,
            400_000_000,
        );
    }
    m.reset_devices();
    // the master's transmit buffer: 6 channels (secondary slots), sample r of channel c
    for c in 0..6u32 {
        for rr in 0..64u32 {
            w(
                &mut m,
                M,
                OUT + 0x100 * c + 4 * rr,
                0x4d00_0000 | (c << 8) | rr,
            );
        }
    }
    // the slave's: 16 channels (8 slots × 2 lines), the odd ones the secondary line
    for c in 0..16u32 {
        for rr in 0..64u32 {
            w(
                &mut m,
                S,
                OUT + 0x100 * c + 4 * rr,
                0x5300_0000 | (c << 8) | rr,
            );
        }
    }
    sport_init(&mut m, S);
    sport_init(&mut m, M);
    let t0 = m.now_ns();
    let frame = |k: u64| t0 + k * 1_000_000_000 / u64::from(sport::DEFAULT_FRAME_HZ);
    m.run_until(frame(66));
    let trace = log.borrow().clone();
    // the master's receive buffer: 64 frames of 8 secondary words = the slave's odd channels
    let mut mrx = Vec::new();
    for i in 0..64 * 8 {
        mrx.push(r(&mut m, M, IN_A + 4 * i));
    }
    // the slave's: 64 frames × 6 slots × (primary, secondary)
    let mut srx = Vec::new();
    for i in 0..64 * 12 {
        srx.push(r(&mut m, S, IN_A + 4 * i));
    }
    assert_eq!(
        r(&mut m, S, dma::reg(0, dma::ADDR_CUR)),
        IN_B + 2 * 12 * 4,
        "two frames into the second buffer"
    );
    (trace, mrx, srx)
}

#[test]
fn slot_words_cross_between_the_cores_once_per_frame() {
    let (trace, mrx, srx) = run();
    for rr in 0..64u32 {
        for s in 0..8u32 {
            assert_eq!(
                mrx[(rr * 8 + s) as usize],
                0x5300_0000 | ((2 * s + 1) << 8) | rr,
                "master frame {rr} slot {s}: the slave's secondary word of the same frame"
            );
        }
        for s in 0..6u32 {
            let at = (rr * 12 + 2 * s) as usize;
            assert_eq!(srx[at], 0, "primary: the codec's ADC, nothing injected");
            let expect = if rr == 0 {
                0
            } else {
                0x4d00_0000 | (s << 8) | (rr - 1)
            };
            assert_eq!(
                srx[at + 1],
                expect,
                "slave frame {rr} slot {s}: the master's word of the previous frame"
            );
        }
    }
    let irqs: Vec<&String> = trace.iter().filter(|l| l.contains("sec raise")).collect();
    assert_eq!(
        irqs,
        [
            "1 sec raise 1d",
            "1 sec raise 1f",
            "0 sec raise 21",
            "0 sec raise 23"
        ],
        "one block interrupt per channel after 64 frames"
    );
}

#[test]
fn two_runs_give_identical_traces() {
    assert_eq!(run(), run());
}

/// The slave's view of the master's block: the ramp the master sends in slot 2 (its frame's
/// place in its block, 0..63) as the slave received it, word 5 of each 12-word frame. `Some(v)`
/// when the 64 values run on from `v` (mod 64), `None` when they do not.
fn ramp_start(m: &mut Machine, buf: u32) -> Option<u32> {
    let v0 = r(m, S, buf + 5 * 4);
    (0..64u32)
        .all(|k| r(m, S, buf + (12 * k + 5) * 4) == (v0 + k) & 63)
        .then_some(v0)
}

/// The OS's link align against the device model: the master transmits a 0..63 ramp in slot 2;
/// after each of its receive blocks the slave checks the ramp and, while it runs on from a value
/// other than 0, takes PA12 from SPORT0 for 22.7 us (one frame is 22.68 us), some 300 us into
/// the next block. Each such hold-off moves the slave's blocks one frame later against the
/// master's, so the ramp's first value climbs by one per hold-off until it wraps to 0 (the block
/// that holds a skipped frame does not run on and is passed over); from then on no hold-off.
/// The master starts `master_delay` frames after the slave. Returns the ramp's first value at
/// the slave, the hold-offs' times and each block's ramp start.
fn align(master_delay: u64) -> (u32, Vec<u64>, Vec<Option<u32>>) {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = TdmLink::new();
    let codec = CodecPort::new();
    let mut m = Machine::new(5_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &codec, &log);
        m.add_core(
            Box::new(NullCpu::new(vec![Op::Delay(100), Op::Jump(0)])),
            bus,
            400_000_000,
        );
    }
    m.reset_devices();
    for rr in 0..64u32 {
        w(&mut m, M, OUT + 0x100 * 2 + 4 * rr, rr);
    }
    let t0 = m.now_ns();
    let frame = |k: u64| t0 + k * 1_000_000_000 / u64::from(sport::DEFAULT_FRAME_HZ);
    sport_init(&mut m, S);
    m.run_until(frame(master_delay));
    sport_init(&mut m, M);
    let fer = |m: &mut Machine, reg: u32| w(m, S, gpio::reg(gpio::PORT_A, reg), 1 << 12);
    let mut pulses = Vec::new();
    let mut starts = Vec::new();
    let mut first = None;
    let mut k = master_delay;
    while starts.len() < 240 {
        k += 1;
        m.run_until(frame(k));
        if r(&mut m, S, dma::reg(0, dma::STAT)) & dma::STAT_IRQDONE == 0 {
            continue;
        }
        w(&mut m, S, dma::reg(0, dma::STAT), dma::STAT_IRQDONE);
        let cur = r(&mut m, S, dma::reg(0, dma::ADDR_CUR));
        let done = if (IN_B..IN_B + 64 * 12 * 4).contains(&cur) {
            IN_A
        } else {
            IN_B
        };
        let v = ramp_start(&mut m, done);
        if first.is_none() {
            first = v;
        }
        starts.push(v);
        if v.is_some_and(|v| v != 0) {
            let at = m.now_ns() + 300_000;
            m.run_until(at);
            fer(&mut m, gpio::FER_CLR);
            pulses.push(m.now_ns());
            m.run_until(at + 22_700);
            fer(&mut m, gpio::FER_SET);
            k = (m.now_ns() - t0) * u64::from(sport::DEFAULT_FRAME_HZ) / 1_000_000_000;
        }
    }
    (first.expect("a ramp that runs on"), pulses, starts)
}

#[test]
fn the_link_align_converges() {
    // the master 23, 62 and 63 frames behind the slave: its ramp first reaches the slave's
    // blocks at 40, 1 and 0
    for (delay, start) in [(23, 40), (62, 1), (63, 0)] {
        let (first, pulses, starts) = align(delay);
        assert_eq!(first, start, "master {delay} frames late");
        assert_eq!(
            pulses.len() as u32,
            (64 - first) % 64,
            "one frame per hold-off, from {first} round to 0"
        );
        let tail = &starts[starts.len() - 100..];
        assert!(
            tail.iter().all(|&v| v == Some(0)),
            "in step for good: {tail:?}"
        );
    }
    assert_eq!(align(23), align(23));
}
