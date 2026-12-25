//! The SPI bridge at the controller level, both ends on their own bus and core, one machine:
//! the master sends a request header and receives the reply through DMA with the PA6/PB15
//! handshake lines mirrored between the cores, as `spi_bridge_bfm.cpp` and
//! `spi_bridge_bfs.cpp` drive their registers (described in `docs/devices/bridge.md`). The
//! "firmware" here is the test, which performs each side's register writes between runs of
//! the machine, in the order the ISRs would. Run at a one-microsecond quantum and at a large
//! one; each gives the same handshake order, and two runs at the same quantum give identical
//! traces.

use bus::{CoreId, DeviceId, Machine, MemoryMap, SystemBus};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Bus, MmrEvent, Width};
use devices::bridge::{Mirror, MirrorKind, PinMirror, SpiLink, SpiLinkHandle, UNDRIVEN_RISE_NS};
use devices::dma::{self, Dma};
use devices::gpio::{self, Gpio};
use devices::sec::{self, Sec, SCTL_SEN_IEN};
use devices::spi::{self, Role, Spi, SpiConfig};
use std::cell::RefCell;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;

const SEC: DeviceId = DeviceId(0);
const DMA: DeviceId = DeviceId(1);
const GPIO: DeviceId = DeviceId(2);
const SPI: DeviceId = DeviceId(4);
const M: CoreId = CoreId(0);
const S: CoreId = CoreId(1);

fn hook(log: &Log, core: u8) -> cpu_api::MmrHook {
    let l = log.clone();
    Box::new(move |e: &MmrEvent<'_>| {
        let line = match *e {
            MmrEvent::Read { addr, width, value } => {
                format!("{core} r {addr:08x}/{}={value:x}", width.bytes())
            }
            MmrEvent::Write { addr, width, value } => {
                format!("{core} w {addr:08x}/{}={value:x}", width.bytes())
            }
            MmrEvent::Line(s) => format!("{core} {s}"),
        };
        l.borrow_mut().push(line);
    })
}

fn build_bus(core: CoreId, link: &SpiLinkHandle, log: &Log) -> SystemBus {
    build_bus_with(core, link, log, false)
}

/// [`build_bus`]; with `slave_rdy`, the slave's SPI2 drives its `SPI_RDY` output onto PA4 and the
/// mirror carries it to the master's PA6, as the OS board wires them.
fn build_bus_with(core: CoreId, link: &SpiLinkHandle, log: &Log, slave_rdy: bool) -> SystemBus {
    build_bus_rise(core, link, log, slave_rdy, UNDRIVEN_RISE_NS)
}

/// [`build_bus_with`] with the slave mirror's undriven ready line rising in `rise_ns`.
fn build_bus_rise(
    core: CoreId,
    link: &SpiLinkHandle,
    log: &Log,
    slave_rdy: bool,
    rise_ns: u64,
) -> SystemBus {
    let master = core == M;
    let mut b = SystemBus::new(core, MemoryMap::bf703_with_ddr(0x10_0000));
    b.set_mmr_hook(Some(hook(log, core.0)));
    let (status_sid, tx, rx, tx_sid, rx_sid) = if master {
        (spi::SPI0_STATUS_SID, 4u8, 5u8, 0x26, 0x27)
    } else {
        (spi::SPI2_STATUS_SID, 8, 9, 0x2e, 0x2f)
    };
    let mut s = Sec::new();
    s.add_retire_listener(status_sid, SPI);
    assert_eq!(b.add_device(Box::new(s)).unwrap(), SEC);
    let mut d = Dma::with_default_clock(SEC);
    // the reference's readings, which this test's values are: `STAT` without the bus widths
    // (and below, the ports' pins read whatever `INEN` holds)
    d.set_stat_hardware(false);
    d.set_sid(tx, tx_sid);
    d.set_sid(rx, rx_sid);
    d.set_paced(tx, SPI);
    d.set_paced(rx, SPI);
    assert_eq!(b.add_device(Box::new(d)).unwrap(), DMA);
    // initial inputs mirror the other side's initial outputs: PA6 high (slave busy), PC5
    // high (no attention), PB15 high (the master's chip select released)
    let mut g = if master {
        Gpio::new([0x40, 0, 0x20])
    } else {
        Gpio::new([0, 0x8000, 0])
    };
    g.set_rules(gpio::PortRules::REFERENCE_COMPATIBLE);
    let pa6 = g.add_label("bridge pa6");
    let attn = g.add_label("bridge attention");
    let pb15 = g.add_label("bridge pb15");
    g.add_listener(DeviceId(3));
    if master {
        // PA6's function 2 is SPI0_RDY (as `bootloader::install_with` wires it)
        g.add_pin_listener(gpio::PORT_A, spi::RDY_PIN_MASK, SPI);
    }
    assert_eq!(b.add_device(Box::new(g)).unwrap(), GPIO);
    let mirrors = if master {
        vec![Mirror {
            port: gpio::PORT_C,
            bit: 11,
            kind: MirrorKind::Level,
            target_core: S,
            target_gpio: GPIO,
            target_port: gpio::PORT_B,
            target_bit: 15,
            label: pb15,
            delay_ns: 0,
        }]
    } else {
        vec![
            Mirror {
                port: gpio::PORT_A,
                bit: 4,
                kind: MirrorKind::LowWhenFer,
                target_core: M,
                target_gpio: GPIO,
                target_port: gpio::PORT_A,
                target_bit: 6,
                label: pa6,
                delay_ns: 0,
            },
            Mirror {
                port: gpio::PORT_B,
                bit: 2,
                kind: MirrorKind::Level,
                target_core: M,
                target_gpio: GPIO,
                target_port: gpio::PORT_C,
                target_bit: 5,
                label: attn,
                delay_ns: 0,
            },
        ]
    };
    let mut mirror = PinMirror::new("mirror", mirrors).with_rise_ns(rise_ns);
    if slave_rdy && !master {
        mirror = mirror.with_spi_rdy(link.clone(), spi::SLAVE_RDY_PIN_MUX);
    }
    assert_eq!(b.add_device(Box::new(mirror)).unwrap(), DeviceId(3));
    let (cfg, role) = if master {
        (SpiConfig::spi0(), Role::Master { peer: (S, SPI) })
    } else {
        (SpiConfig::spi2_slave(), Role::Slave)
    };
    let mut spi = Spi::new(cfg, role, link.clone(), DMA, SEC);
    if slave_rdy && !master {
        spi = spi.with_rdy_gpio(GPIO, gpio::PORT_A);
    }
    assert_eq!(b.add_device(Box::new(spi)).unwrap(), SPI);
    // the SEC: core enabled, the status and DMA sources enabled
    b.write(sec::CCTL0, Width::B4, 1).unwrap();
    b.write(sec::GCTL, Width::B4, 1).unwrap();
    for sid in [status_sid, tx_sid, rx_sid] {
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

fn words(m: &mut Machine, core: CoreId, addr: u32, ws: &[u32]) {
    for (i, &x) in ws.iter().enumerate() {
        w(m, core, addr + 4 * i as u32, x);
    }
}

fn step(m: &mut Machine, log: &Log, what: &str) {
    log.borrow_mut().push(format!("-- {what}"));
    let t = m.now_ns() + 200_000;
    m.run_until(t);
}

const SPI0: u32 = spi::SPI0_BASE;
const SPI2: u32 = spi::SPI2_BASE;
const DESC: u32 = 0x11b0_00e0;
const HDR_RX: u32 = 0x11b0_0100;
const HDR_TX: u32 = 0x11b0_0180;
const PAD: u32 = 0x11b0_01c0;
const REQ: u32 = 0x11b0_0200;
const REPLY: u32 = 0x11b0_0300;

/// One echo request (`0x0a`, argument `0x12345678`) and its 8-byte reply.
fn exchange(quantum_ns: u64) -> Vec<String> {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(quantum_ns);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();

    // -- init, both sides (SpiBridgeBfs__init / SpiBridgeBfm::init)
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DIR_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DATA_SET), 0x4);
    w(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DIR_SET), 0x4);
    w(&mut m, S, SPI2 + spi::CTL, 0x510);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10010);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10018);
    w(&mut m, S, SPI2 + spi::CTL, 0x2510);
    w(&mut m, S, SPI2 + spi::TFIFO, 0);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10101);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DIR_SET), 0x800);
    w(&mut m, M, SPI0 + spi::CTL, 0x510 | 0x2082);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x10010 | 8);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x10018);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    step(&mut m, &log, "init");
    assert_eq!(
        r(&mut m, M, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x40,
        0x40,
        "slave busy"
    );

    // -- A: the slave arms the header receive (arm_header_rx / start_rx) and hands PA4 over
    words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 3, 4]);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    w(&mut m, S, SPI2 + spi::IMSK_CLR, 0x400);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    step(&mut m, &log, "A slave armed");
    assert_eq!(
        r(&mut m, M, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x40,
        0,
        "slave ready"
    );

    // -- B: the master asserts CS and sends the 12-byte header (send_header_args)
    words(&mut m, M, REQ, &[0x0a, 0x1234_5678, 0]);
    words(&mut m, M, DESC, &[REQ, 0x0013_0221, 3, 4]);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_CLR), 0x800);
    w(&mut m, M, SPI0 + spi::STAT, 0xffff_ffff);
    w(&mut m, M, dma::reg(4, dma::STAT), 1);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::TWC, 3);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    step(&mut m, &log, "B header sent");
    let got: Vec<u32> = m.with_bus(S, |b| {
        (0..3)
            .map(|i| b.read(HDR_RX + 4 * i, Width::B4).unwrap() as u32)
            .collect()
    });
    assert_eq!(
        got,
        [0x0a, 0x1234_5678, 0],
        "the header landed in the slave's RAM"
    );
    assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
    assert_eq!(r(&mut m, M, SPI0 + spi::ILAT) & spi::STAT_TF, spi::STAT_TF);
    assert_eq!(r(&mut m, M, dma::reg(4, dma::STAT)), dma::STAT_IRQDONE);

    // -- C: the master's TX DMA ISR unmasks TF; the TF ISR masks, clears, disables (the header
    // releases CS) and finds the slave still busy with the header: it waits for PA6 to rise
    w(&mut m, M, dma::reg(4, dma::STAT), 1);
    w(&mut m, M, SPI0 + spi::IMSK_SET, 0x800);
    w(&mut m, M, SPI0 + spi::IMSK_CLR, 0x800);
    w(&mut m, M, SPI0 + spi::STAT, 0x800);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x10018);
    w(&mut m, M, SPI0 + spi::CTL, 0x2592);
    step(&mut m, &log, "C master TF handled");

    // -- D: the slave's RX DMA ISR: the echo reply is built but the master is not ready
    // (PB15 low), so it is parked and SPI2 released (FER_CLR, EN and REN off)
    w(&mut m, S, dma::reg(9, dma::STAT), 1);
    words(&mut m, S, HDR_TX, &[0x0a, !0x1234_5678u32]);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10014);
    step(&mut m, &log, "D slave parked");
    assert_eq!(
        r(&mut m, M, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x40,
        0x40,
        "slave busy"
    );

    // -- E: the master's PA6 rise: CS released, the request's handler wants the 8-byte reply
    // but the slave is busy: the receive is parked until PA6 falls
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    step(&mut m, &log, "E cs released");
    assert_eq!(
        r(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DATA)) & 0x8000,
        0x8000
    );

    // -- F: the slave's PB15 interrupt starts the parked reply: TX mode, the descriptor list
    // (header, pad), TWC 2, TEN, EN, PA4 to SPI2
    words(
        &mut m,
        S,
        DESC,
        &[HDR_TX, 0x0003_5321, 1, 8, PAD, 0x0013_0321, 1, 8],
    );
    w(&mut m, S, SPI2 + spi::CTL, 0x6510);
    w(&mut m, S, SPI2 + spi::STAT, 0xffff_ffff);
    w(&mut m, S, dma::reg(8, dma::STAT), 1);
    w(&mut m, S, dma::reg(8, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(8, dma::CFG), 0x3_5021);
    w(&mut m, S, SPI2 + spi::TWC, 2);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10115);
    w(&mut m, S, SPI2 + spi::CTL, 0x6511);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    step(&mut m, &log, "F reply armed");

    assert_eq!(
        r(&mut m, S, dma::reg(8, dma::STAT)),
        dma::STAT_IRQDONE,
        "the list ran into the FIFO"
    );
    assert_eq!(link.borrow().s2m_len(), 2);

    // -- G: the master's PA6 fall: CS asserted, the receive started (start_rx_dma)
    words(&mut m, M, DESC, &[REPLY, 0x0013_0323, 1, 8]);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_CLR), 0x800);
    w(&mut m, M, dma::reg(5, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(5, dma::CFG), 0x3_5023);
    w(&mut m, M, SPI0 + spi::RWC, 2);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    step(&mut m, &log, "G reply clocked");
    let got: Vec<u32> = m.with_bus(M, |b| {
        (0..2)
            .map(|i| b.read(REPLY + 4 * i, Width::B4).unwrap() as u32)
            .collect()
    });
    assert_eq!(
        got,
        [0x0a, !0x1234_5678u32],
        "the reply landed in the master's RAM"
    );
    assert_eq!(r(&mut m, M, dma::reg(5, dma::STAT)), dma::STAT_IRQDONE);
    assert_eq!(
        r(&mut m, S, SPI2 + spi::ILAT) & spi::STAT_TF,
        spi::STAT_TF,
        "slave TF"
    );

    // -- H: the slave's TX DMA ISR unmasks TF; its TF ISR takes PA4 back, masks, disables
    // TEN (the pad is dropped), clears, stops DMA8
    w(&mut m, S, dma::reg(8, dma::STAT), 1);
    w(&mut m, S, SPI2 + spi::IMSK_SET, 0x800);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::IMSK_CLR, 0x800);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10114);
    w(&mut m, S, SPI2 + spi::STAT, 0x800);
    w(&mut m, S, dma::reg(8, dma::CFG), 0x3_5020);
    step(&mut m, &log, "H slave done");
    assert_eq!(link.borrow().s2m_len(), 0, "nothing left on the link");

    // -- I: the master's RX DMA ISR: REN off, EN off, the slave is busy: CS released
    w(&mut m, M, dma::reg(5, dma::STAT), 1);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x1001c);
    w(&mut m, M, SPI0 + spi::CTL, 0x2592);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    step(&mut m, &log, "I done");
    assert_eq!(
        r(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DATA)) & 0x8000,
        0x8000
    );

    let l = log.borrow().clone();
    l
}

fn handshake(trace: &[String]) -> Vec<String> {
    trace
        .iter()
        .filter(|l| l.contains("bridge ") || l.starts_with("--"))
        .cloned()
        .collect()
}

#[test]
fn request_and_reply_in_both_directions() {
    let fine = exchange(1_000);
    let coarse = exchange(100_000);
    let expected = [
        "-- init",
        "-- A slave armed",
        "0 bridge pa6 low",
        "-- B header sent",
        "1 bridge pb15 low",
        "-- C master TF handled",
        "-- D slave parked",
        "0 bridge pa6 high",
        "-- E cs released",
        "1 bridge pb15 high",
        "-- F reply armed",
        "0 bridge pa6 low",
        "-- G reply clocked",
        "1 bridge pb15 low",
        "-- H slave done",
        "0 bridge pa6 high",
        "-- I done",
        "1 bridge pb15 high",
    ];
    assert_eq!(handshake(&fine), expected);
    assert_eq!(handshake(&coarse), expected);
    // the data path's model lines, in order, the same at both quanta
    let data = |t: &[String]| -> Vec<String> {
        t.iter()
            .filter(|l| {
                l.contains("burst")
                    || l.contains("clocked")
                    || l.contains("dma")
                    || l.contains("sec raise")
            })
            .cloned()
            .collect()
    };
    assert_eq!(data(&fine), data(&coarse));
    assert!(data(&fine).iter().any(|l| l == "0 spi0 burst 3"));
    assert!(data(&fine).iter().any(|l| l == "1 spi2 clocked 3"));
    assert!(data(&fine).iter().any(|l| l == "1 sec raise 2f"));
    assert!(data(&fine).iter().any(|l| l == "0 sec raise 27"));
    assert!(data(&fine).iter().any(|l| l == "1 sec raise 2d"));
}

#[test]
fn two_runs_give_identical_traces() {
    assert_eq!(exchange(1_000), exchange(1_000));
    assert_eq!(exchange(100_000), exchange(100_000));
}

/// HRM Table A-55 / A-57: `IMSK` is at `0x30` (`0x2c` is not a register); `IMSK_SET`/`CLR`
/// set and clear the mask that `IMSK` reads.
#[test]
fn imsk_reads_at_0x30() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(1_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    for (core, base) in [(M, SPI0), (S, SPI2)] {
        w(&mut m, core, base + spi::IMSK_SET, 0xc00);
        w(&mut m, core, base + spi::IMSK_CLR, 0x400);
        assert_eq!(r(&mut m, core, base + 0x30), 0x800);
        assert_eq!(r(&mut m, core, base + 0x2c), 0, "0x2c is not IMSK");
    }
}

const PAYLOAD: u32 = 0x11b0_0400;

/// The master clocks `twc` words of `sent` (its TX DMA holds all of `sent`) in one burst into a slave whose RX DMA is armed for a 3-word
/// header; the slave then re-arms DMA9 from each of `rearm` (descriptor `[addr, cfg, xcnt,
/// xmod]`) in turn, as the OS's header-done ISR does for the payload, without disabling SPI2.
fn burst_then_rearm(sent: &[u32], twc: u32, rearm: &[[u32; 4]]) -> Machine {
    burst_with_program(sent, &[REQ, 0x0013_0221, sent.len() as u32, 4], twc, rearm)
}

/// [`burst_then_rearm`] with the master's DMA4 descriptor array `program` (descriptors of
/// `[addr, cfg, xcnt, xmod]`) over `sent` stored at `REQ`.
fn burst_with_program(sent: &[u32], program: &[u32], twc: u32, rearm: &[[u32; 4]]) -> Machine {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(1_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    w(&mut m, S, SPI2 + spi::CTL, 0x510);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10010);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10018);
    w(&mut m, S, SPI2 + spi::CTL, 0x2510);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10101);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DIR_SET), 0x800);
    w(&mut m, M, SPI0 + spi::CTL, 0x510 | 0x2082);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x10010 | 8);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x10018);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    step(&mut m, &log, "init");
    // the slave arms the 3-word header receive with RX flow control on (CTL 0x2_2511:
    // FCEN, FCCH = 0 (RX), FCWM = 50%)
    words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 3, 4]);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    step(&mut m, &log, "slave armed");
    words(&mut m, M, REQ, sent);
    words(&mut m, M, DESC, program);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_CLR), 0x800);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::TWC, twc);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    // the link shows the master's burst pending until it completes
    assert!(link.borrow().burst_pending(), "burst scheduled");
    step(&mut m, &log, "burst sent");
    assert!(!link.borrow().burst_pending(), "burst complete");
    for d in rearm {
        assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
        w(&mut m, S, dma::reg(9, dma::STAT), 1);
        w(&mut m, S, dma::reg(9, dma::CFG), 0);
        words(&mut m, S, DESC, d);
        w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
        w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
        step(&mut m, &log, "slave re-armed");
    }
    m
}

fn ram(m: &mut Machine, core: CoreId, addr: u32, n: u32) -> Vec<u32> {
    m.with_bus(core, |b| {
        (0..n)
            .map(|i| b.read(addr + 4 * i, Width::B4).unwrap() as u32)
            .collect()
    })
}

/// A request header and its payload in one burst (the OS's ClockSync request: 12-byte
/// header, 11-byte payload padded to 12). The words past the header DMA's end stay in the RX
/// FIFO while RX flow control holds the master (HRM p. 29-9, 29-61) and the re-armed DMA
/// drains them.
#[test]
fn words_past_the_header_reach_the_rearmed_dma() {
    let sent = [0x000b_b90b, 1, 2, 0x4433_2211, 0x8877_6655, 0xccbb_aa99];
    let mut m = burst_then_rearm(&sent, sent.len() as u32, &[[PAYLOAD, 0x0013_0223, 3, 4]]);
    assert_eq!(ram(&mut m, S, HDR_RX, 3), sent[..3]);
    assert_eq!(ram(&mut m, S, PAYLOAD, 3), sent[3..]);
    assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
}

/// An 11-byte payload DMA (MSIZE 1) takes the word that holds its last byte whole: the pad
/// byte is dropped, and the next header starts at its own first byte.
#[test]
fn a_byte_dma_finishing_mid_word_drops_the_rest_of_the_word() {
    let sent = [
        0x000b_b90b,
        1,
        2,
        0x4433_2211,
        0x8877_6655,
        0xccbb_aa99,
        0x0a,
        0x1234_5678,
        0,
    ];
    let mut m = burst_then_rearm(
        &sent,
        sent.len() as u32,
        &[[PAYLOAD, 0x0013_0023, 0xb, 1], [HDR_RX, 0x0013_0223, 3, 4]],
    );
    assert_eq!(
        ram(&mut m, S, PAYLOAD, 3),
        [0x4433_2211, 0x8877_6655, 0x00bb_aa99]
    );
    assert_eq!(ram(&mut m, S, HDR_RX, 3), [0x0a, 0x1234_5678, 0]);
}

/// A header and a payload read from an address that is not word-aligned, as the OS's
/// CPU-link stream request sends a slice of its transmit ring (`spi_bridge_bfm`
/// at `0x11a01478`, `// observed:` DMA4 programs `11b00440+c` then `80004eb2+94` at 3.489 s).
/// The DMA streams the descriptors' elements into 32-bit peripheral words without a gap
/// (HRM p. 19-22, work unit transitions: a descriptor chain does not pause the channel, and
/// PSIZE stays the same within it), so the slave receives the payload bytes in order. Before
/// the fix, a TX staging read that ended mid-word sent a zero-padded word and the payload
/// arrived with zero bytes inserted and its tail lost (the slave's sample-map commit was one
/// of the lost CPU-link messages).
#[test]
fn a_payload_from_an_unaligned_address_arrives_unshifted() {
    const BYTES: u32 = 0x94;
    let mut sent = vec![0x0094_b90b, 1, 2, 0, 0, 0, 0, 0];
    // REQ + 0x20.. holds bytes 0, 1, 2, ...; the payload starts at byte 2
    sent.extend((0..0x26u32).map(|i| u32::from_le_bytes([0, 1, 2, 3].map(|k| (4 * i + k) as u8))));
    let program = [
        REQ,
        0x0003_5221, // 3 words, MSIZE 4, descriptor array, no interrupt
        3,
        4,
        REQ + 0x22,
        0x0013_0121, // MSIZE 2 from a half-word-aligned address
        BYTES / 2,
        2,
    ];
    let words_out = 3 + BYTES / 4;
    let mut m = burst_with_program(
        &sent,
        &program,
        words_out,
        &[[PAYLOAD, 0x0013_0223, BYTES / 4, 4]],
    );
    let want: Vec<u32> = (0..BYTES / 4)
        .map(|i| u32::from_le_bytes([0, 1, 2, 3].map(|k| (2 + 4 * i + k) as u8)))
        .collect();
    assert_eq!(ram(&mut m, S, HDR_RX, 3), sent[..3]);
    assert_eq!(ram(&mut m, S, PAYLOAD, BYTES / 4), want);
}

/// ClockSync's second phase: the master's TX DMA holds a 12-byte header but `TWC` is 2. The
/// DMA fills the TX FIFO past the word count and completes (its done ISR is what unmasks TF);
/// the SPI clocks 2 words. Disabling SPI0 clears the TX FIFO (HRM p. 29-75), so the third word
/// does not lead the next transfer.
#[test]
fn master_tx_dma_completes_past_twc_and_disable_clears_the_fifo() {
    let mut m = burst_then_rearm(&[0x0b, 0x1111_1111, 0x2222_2222], 2, &[]);
    assert_eq!(r(&mut m, M, dma::reg(4, dma::STAT)), dma::STAT_IRQDONE);
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 2);
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    w(&mut m, M, SPI0 + spi::CTL, 0x2592);
    words(&mut m, M, REQ, &[0x77]);
    words(&mut m, M, DESC, &[REQ, 0x0013_0221, 1, 4]);
    w(&mut m, M, dma::reg(4, dma::STAT), 1);
    w(&mut m, M, dma::reg(4, dma::CFG), 0);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::TWC, 1);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    step(&mut m, &log, "one word");
    assert_eq!(ram(&mut m, S, HDR_RX, 3), [0x0b, 0x1111_1111, 0x77]);
}

/// Both ends driven by registers, as waffle-boot's bridge does it (described, not its code):
/// the slave arms a receive and polls `STAT` until RFE clears before each `RFIFO` read; the
/// master sends words, polling TFF clear before each `TFIFO` write, and waits for TF; the
/// slave then answers by filling its TX FIFO while TFF is clear, and the master receives with
/// RTI and a word count, polling RFE before each `RFIFO` read (HRM Table 29-31, p. 29-11).
/// Before RFE was modelled the slave read `RFIFO` before the master had sent anything and got
/// zeros. A receive-initiated master clocks only what its RX FIFO has room for (p. 29-12), so
/// a reply longer than the FIFO arrives whole, in order, as the reads free room.
#[test]
fn register_driven_ends_poll_rfe_and_tff() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(1_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    let stat = |m: &mut Machine, core: CoreId| {
        let base = if core == M { SPI0 } else { SPI2 };
        r(m, core, base + spi::STAT)
    };
    // the slave: 32-bit words, RX flow control, enabled; a receive armed (REN)
    w(&mut m, S, SPI2 + spi::CTL, 0x2400);
    w(&mut m, S, SPI2 + spi::CTL, 0x2401);
    w(&mut m, S, SPI2 + spi::STAT, 0xffff_ffff);
    w(&mut m, S, SPI2 + spi::RXCTL, 1);
    step(&mut m, &log, "slave armed");
    assert_eq!(
        stat(&mut m, S) & spi::STAT_RFE,
        spi::STAT_RFE,
        "nothing sent yet"
    );
    // the master: 32-bit words, master, enabled; send three words with TWC
    w(&mut m, M, SPI0 + spi::CTL, 0x403);
    assert_eq!(
        stat(&mut m, M) & (spi::STAT_RFE | spi::STAT_TFF),
        spi::STAT_RFE
    );
    w(&mut m, M, SPI0 + spi::STAT, 0xffff_ffff);
    w(&mut m, M, SPI0 + spi::TWC, 3);
    w(&mut m, M, SPI0 + spi::TXCTL, 0xd);
    for x in [0x01, 0x0a, 0xa5a5_5a5a] {
        assert_eq!(stat(&mut m, M) & spi::STAT_TFF, 0, "room to write");
        w(&mut m, M, SPI0 + spi::TFIFO, x);
    }
    assert_eq!(stat(&mut m, M) & spi::STAT_TF, spi::STAT_TF, "TWC reached");
    w(&mut m, M, SPI0 + spi::TXCTL, 0);
    w(&mut m, M, SPI0 + spi::STAT, spi::STAT_TF);
    assert_eq!(stat(&mut m, M) & spi::STAT_TF, 0, "TF is W1C");
    step(&mut m, &log, "request sent");
    let mut got = Vec::new();
    while stat(&mut m, S) & spi::STAT_RFE == 0 {
        got.push(r(&mut m, S, SPI2 + spi::RFIFO));
    }
    assert_eq!(got, [0x01, 0x0a, 0xa5a5_5a5a]);
    // the slave's reply, twelve words: at 32 bits the TX FIFO takes two and the shift register
    // one, then TFF (HRM p. 29-75; p. 29-34 step 4c)
    w(&mut m, S, SPI2 + spi::TXCTL, 1);
    let reply: Vec<u32> = (0..12).map(|k| 0x100 + k).collect();
    let mut out = 0;
    while out < reply.len() && stat(&mut m, S) & spi::STAT_TFF == 0 {
        w(&mut m, S, SPI2 + spi::TFIFO, reply[out]);
        out += 1;
    }
    assert_eq!(out, 3, "TFF at the FIFO's depth and the shift register");
    // the master receives with RTI and RWC = 12; it clocks two, as many as its RX FIFO holds
    w(&mut m, M, SPI0 + spi::RWC, 12);
    w(&mut m, M, SPI0 + spi::RXCTL, 0xd);
    assert_eq!(r(&mut m, M, SPI0 + spi::RWCR), 2, "stops at a full RX FIFO");
    step(&mut m, &log, "two clocked");
    // the slave drains what came in (the master's idle words) and tops up its TX FIFO; the
    // master reads a word while RFE is clear, which frees room for the next
    let mut got = Vec::new();
    while got.len() < reply.len() {
        while stat(&mut m, S) & spi::STAT_RFE == 0 {
            r(&mut m, S, SPI2 + spi::RFIFO);
        }
        while out < reply.len() && stat(&mut m, S) & spi::STAT_TFF == 0 {
            w(&mut m, S, SPI2 + spi::TFIFO, reply[out]);
            out += 1;
        }
        assert_eq!(stat(&mut m, M) & spi::STAT_RFE, 0, "a word waits");
        got.push(r(&mut m, M, SPI0 + spi::RFIFO));
        step(&mut m, &log, "a word read");
    }
    assert_eq!(got, reply);
    assert_eq!(stat(&mut m, M) & spi::STAT_RFE, spi::STAT_RFE);
    assert_eq!(stat(&mut m, M) & spi::STAT_RF, spi::STAT_RF, "RWC reached");
    assert!(
        !log.borrow().iter().any(|l| l.contains("overrun")),
        "no word lost"
    );
}

/// A reply session after the bridge has switched to quad I/O, both ends by registers, as
/// waffle-boot drives it (described, not its code). The slave's send has only its transmit
/// channel on: it fills its TX FIFO while TFF is clear, keeps writing as TFF clears, and ends
/// once every word is written, TFS reads empty and `STAT.SPIF` (bit 0) is set. The master
/// receives with RTI and `RWC`, polling RFE before each `RFIFO` read. Before SPIF was
/// modelled the slave's send never saw it and waited for its word timeout; it must also not
/// see it before the master has clocked the last word (HRM Table 29-31, p. 29-74).
#[test]
fn quad_io_slave_send_ends_on_spif() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(1_000);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    let stat = |m: &mut Machine, core: CoreId| {
        let base = if core == M { SPI0 } else { SPI2 };
        r(m, core, base + spi::STAT)
    };
    let sent = |s: u32| (s >> 16) & 7 == 4 && s & spi::STAT_SPIF != 0;
    for (core, base) in [(M, SPI0), (S, SPI2)] {
        assert_eq!(r(&mut m, core, base + spi::STAT), 0x0044_0001, "HRM reset");
    }
    // both ends: quad I/O (MIOM 2), 32-bit words; the master with MSTR
    w(&mut m, S, SPI2 + spi::CTL, 0x20_0400);
    w(&mut m, S, SPI2 + spi::CTL, 0x20_0401);
    w(&mut m, M, SPI0 + spi::CTL, 0x20_0402);
    w(&mut m, M, SPI0 + spi::CTL, 0x20_0403);
    // the slave's send: transmit only, the FIFO filled while TFF is clear
    w(&mut m, S, SPI2 + spi::TXCTL, 1);
    let reply: Vec<u32> = (0..12).map(|k| 0x5100 + k).collect();
    let mut out = 0;
    while out < reply.len() && stat(&mut m, S) & spi::STAT_TFF == 0 {
        w(&mut m, S, SPI2 + spi::TFIFO, reply[out]);
        out += 1;
    }
    // 32-bit words: the 2-word TX FIFO and the shift register (HRM p. 29-75, p. 29-34)
    assert_eq!(out, 3);
    assert_eq!(stat(&mut m, S) & spi::STAT_SPIF, 0, "words wait to go out");
    // the master's receive: RTI and RWC = 12; it clocks what its RX FIFO has room for
    w(&mut m, M, SPI0 + spi::RWC, 12);
    w(&mut m, M, SPI0 + spi::RXCTL, 5);
    step(&mut m, &log, "two clocked");
    // the slave's poll loop, one pass per step of the machine
    let mut got = Vec::new();
    let mut ended_at = None;
    for pass in 0..64 {
        if out < reply.len() && stat(&mut m, S) & spi::STAT_TFF == 0 {
            w(&mut m, S, SPI2 + spi::TFIFO, reply[out]);
            out += 1;
        }
        // a fresh read: one taken before the last write can show the FIFO drained with that word
        // still to go
        if out == reply.len() && sent(stat(&mut m, S)) {
            ended_at = Some(pass);
            break;
        }
        // the master reads one word while one waits
        if stat(&mut m, M) & spi::STAT_RFE == 0 {
            got.push(r(&mut m, M, SPI0 + spi::RFIFO));
        }
        step(&mut m, &log, "pass");
    }
    assert!(ended_at.is_some(), "the send saw SPIF");
    assert_eq!(
        r(&mut m, M, SPI0 + spi::RWCR),
        12,
        "ended after the last word"
    );
    assert_eq!(stat(&mut m, S) & 0x0044_0001, 0x0044_0001, "slave idle");
    while stat(&mut m, M) & spi::STAT_RFE == 0 {
        got.push(r(&mut m, M, SPI0 + spi::RFIFO));
    }
    assert_eq!(got, reply);
    assert_eq!(stat(&mut m, M) & spi::STAT_RF, spi::STAT_RF, "RWC reached");
    assert_eq!(
        stat(&mut m, M) & spi::STAT_SPIF,
        spi::STAT_SPIF,
        "master idle"
    );
    assert!(!log.borrow().iter().any(|l| l.contains("overrun")));
}

/// Two cores with the bridge's ready line as the master's flow control: the slave's PA4 an
/// output driven high, handed to SPI2 (FER) while a transfer is armed, mirrored to the master's
/// PA6, which the master routes to `SPI0_RDY` (function 2, FER) with `CTL.FCEN` (active low).
fn flow_controlled_pair() -> (Machine, Log, SpiLinkHandle) {
    pair_with(false)
}

fn pair_with(slave_rdy: bool) -> (Machine, Log, SpiLinkHandle) {
    pair_rise(slave_rdy, UNDRIVEN_RISE_NS)
}

fn pair_rise(slave_rdy: bool, rise_ns: u64) -> (Machine, Log, SpiLinkHandle) {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(1_000);
    for core in [M, S] {
        let bus = build_bus_rise(core, &link, &log, slave_rdy, rise_ns);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DIR_SET), 0x10);
    w(
        &mut m,
        M,
        gpio::reg(gpio::PORT_A, gpio::MUX),
        spi::RDY_PIN_MUX << 12,
    );
    w(
        &mut m,
        M,
        gpio::reg(gpio::PORT_A, gpio::FER_SET),
        spi::RDY_PIN_MASK,
    );
    (m, log, link)
}

/// The slave's ready line, PA4: handed to SPI2 (low at the master) or taken back (high).
fn slave_ready(m: &mut Machine, ready: bool) {
    let r = if ready { gpio::FER_SET } else { gpio::FER_CLR };
    w(m, S, gpio::reg(gpio::PORT_A, r), 0x10);
}

/// waffle-boot's `stat` request (described, not its code): one 9-word master send, by
/// registers, with flow control on PA6. The slave receives it in two parts: the 3-word header,
/// then, after taking its ready line back and re-arming, the 6-word payload. While the line is
/// high the master starts no word (HRM p. 29-9): the payload waits in its TX FIFO, `STAT.FCS`
/// reads the stall, TF waits for the count, and nothing reaches a slave whose receive is off.
/// Before the stall was modelled the master clocked the payload into the gap and the slave
/// lost it.
#[test]
fn master_stalls_while_the_slave_drops_ready_mid_send() {
    let (mut m, log, _link) = flow_controlled_pair();
    let stat = |m: &mut Machine, core: CoreId| {
        let base = if core == M { SPI0 } else { SPI2 };
        r(m, core, base + spi::STAT)
    };
    // 8-bit words, so the FIFOs hold eight (HRM p. 29-61, p. 29-75) and the payload fits the
    // master's TX FIFO while it waits
    let req: Vec<u32> = [0x22, 0x01, 0x17]
        .into_iter()
        .chain((0..6).map(|k| 0x60 + k))
        .collect();
    // the slave: 8-bit words, RX flow control (FCWM 50%), enabled, a receive armed, the
    // ready line handed over
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2000);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2001);
    w(&mut m, S, SPI2 + spi::RXCTL, 1);
    slave_ready(&mut m, true);
    // the master: 8-bit words, FCEN, master, enabled
    w(&mut m, M, SPI0 + spi::CTL, 0x2003);
    step(&mut m, &log, "slave armed");
    assert_eq!(stat(&mut m, M) & spi::STAT_FCS, 0, "PA6 low: ready");
    // the master's send: TWC = 9, the header first
    w(&mut m, M, SPI0 + spi::STAT, 0xffff_ffff);
    w(&mut m, M, SPI0 + spi::TWC, 9);
    w(&mut m, M, SPI0 + spi::TXCTL, 0xd);
    for &x in &req[..3] {
        assert_eq!(stat(&mut m, M) & spi::STAT_TFF, 0);
        w(&mut m, M, SPI0 + spi::TFIFO, x);
    }
    step(&mut m, &log, "header sent");
    // the slave takes the header, ends that part and takes its ready line back
    let mut got = Vec::new();
    while stat(&mut m, S) & spi::STAT_RFE == 0 {
        got.push(r(&mut m, S, SPI2 + spi::RFIFO));
    }
    assert_eq!(got, req[..3]);
    w(&mut m, S, SPI2 + spi::RXCTL, 0);
    slave_ready(&mut m, false);
    step(&mut m, &log, "slave between parts");
    assert_eq!(stat(&mut m, M) & spi::STAT_FCS, spi::STAT_FCS, "PA6 high");
    // the master writes the payload while TFF is clear: it waits in the TX FIFO
    for &x in &req[3..] {
        assert_eq!(stat(&mut m, M) & spi::STAT_TFF, 0);
        w(&mut m, M, SPI0 + spi::TFIFO, x);
    }
    step(&mut m, &log, "payload written");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 3, "no word started");
    let s = stat(&mut m, M);
    assert_eq!(s & (spi::STAT_TF | spi::STAT_SPIF), 0, "words wait");
    assert_eq!(
        (s >> 16) & 7,
        1,
        "TFS: 25% empty, six of eight (Table 29-31)"
    );
    // the slave re-arms for the payload and hands the line over again: the master resumes
    w(&mut m, S, SPI2 + spi::RXCTL, 1);
    slave_ready(&mut m, true);
    step(&mut m, &log, "slave re-armed");
    let s = stat(&mut m, M);
    assert_eq!(s & spi::STAT_FCS, 0);
    assert_eq!(s & spi::STAT_TF, spi::STAT_TF, "TWC reached");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 9);
    let mut got = Vec::new();
    while stat(&mut m, S) & spi::STAT_RFE == 0 {
        got.push(r(&mut m, S, SPI2 + spi::RFIFO));
    }
    assert_eq!(got, req[3..], "the payload whole, in order");
    let lines = log.borrow();
    assert!(!lines.iter().any(|l| l.contains("overrun")));
    let rdy: Vec<&str> = lines
        .iter()
        .filter(|l| l.contains("rdy") || l.contains("spi2 clocked"))
        .map(String::as_str)
        .collect();
    // the first resume: FCEN was set while PA6 was still high, a stall the `CTL` write began
    // (no line); the slave is told of the header (one word per write), then of the six payload
    // words in one burst, only after it re-armed
    assert_eq!(
        rdy,
        [
            "0 spi0 rdy resume",
            "1 spi2 clocked 1",
            "1 spi2 clocked 1",
            "1 spi2 clocked 1",
            "0 spi0 rdy stall",
            "0 spi0 rdy resume",
            "1 spi2 clocked 6",
        ]
    );
}

/// A DMA-fed burst when the slave drops ready part-way: the word in flight completes, no new
/// one starts (HRM p. 29-9, "the current transfer continues"), and the rest go when ready
/// returns. 32-bit words at `CLK` = 1 take 640 ns each; the line rises 1 µs into the burst (one
/// quantum), during the second word.
#[test]
fn dma_burst_stops_after_the_word_in_flight() {
    let (mut m, log, link) = flow_controlled_pair();
    let sent: Vec<u32> = (0..8).map(|k| 0xd000 + k).collect();
    // the slave: an 8-word receive by DMA9, RX flow control, the ready line handed over
    words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 8, 4]);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    slave_ready(&mut m, true);
    step(&mut m, &log, "slave armed");
    // the master: DMA4 with the 8 words, TWC = 8, one burst
    words(&mut m, M, REQ, &sent);
    words(&mut m, M, DESC, &[REQ, 0x0013_0221, 8, 4]);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    w(&mut m, M, SPI0 + spi::TWC, 8);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    let t0 = m.now_ns();
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    assert!(link.borrow().burst_pending(), "burst scheduled");
    assert_eq!(t0 % 1_000, 0, "on a quantum boundary");
    m.run_until(t0 + 1_000);
    slave_ready(&mut m, false);
    assert!(!link.borrow().master_waits(), "a word in flight");
    m.run_until(t0 + 20_000);
    assert!(!link.borrow().burst_pending(), "the cut burst ended");
    assert!(link.borrow().master_waits(), "the rest is held back");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 2, "one done, one in flight");
    assert_eq!(r(&mut m, S, SPI2 + spi::RWCR), 2);
    assert_eq!(ram(&mut m, S, HDR_RX, 2), sent[..2]);
    assert_eq!(
        r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_FCS,
        spi::STAT_FCS
    );
    slave_ready(&mut m, true);
    step(&mut m, &log, "ready again");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 8);
    assert_eq!(ram(&mut m, S, HDR_RX, 8), sent);
    assert!(!link.borrow().master_waits(), "all sent");
    assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
    let bursts: Vec<String> = log
        .borrow()
        .iter()
        .filter(|l| l.contains("spi0 burst") || l.contains("rdy"))
        .cloned()
        .collect();
    assert_eq!(
        bursts,
        [
            "0 spi0 rdy stall",
            "0 spi0 burst 2",
            "0 spi0 rdy resume",
            "0 spi0 burst 6",
        ]
    );
}

/// [`flow_controlled_pair`] with the slave's SPI2 driving PA4 while the pin is handed to it: PA4's
/// `PORT_MUX` function 2 (`SPI2_RDY`, data sheet Table 8), as waffle-boot's slave sets it.
fn slave_rdy_pair() -> (Machine, Log, SpiLinkHandle) {
    let (mut m, log, link) = pair_with(true);
    w(
        &mut m,
        S,
        gpio::reg(gpio::PORT_A, gpio::MUX),
        spi::SLAVE_RDY_PIN_MUX << 8,
    );
    (m, log, link)
}

/// The log lines that show the flow: the slave's output, the master's stall and its bursts,
/// the slave told of clocked words, and any error.
fn flow_lines(log: &Log) -> Vec<String> {
    log.borrow()
        .iter()
        .filter(|l| {
            [
                "ready",
                " rdy ",
                "spi0 burst",
                "spi2 clocked",
                "underrun",
                "overrun",
                "held",
            ]
            .iter()
            .any(|k| l.contains(k))
        })
        .cloned()
        .collect()
}

fn pa6_high(m: &mut Machine) -> bool {
    r(m, M, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x40 != 0
}

/// Transmit flow control, by registers (waffle-boot's reply, described, not its code): the slave
/// sets transmit flow control (`CTL` `0x6510`, then with EN; after the link the quad I/O
/// `0x00206510`), loads `TWC` with the reply's 4 words, enables TEN with TWCEN (and REN in single
/// I/O), writes the first 2 words and hands PA4 to SPI2. The master receives with `RWC` = 4 and RTI
/// by registers, with flow control on PA6. HRM p. 29-9: the slave deasserts `SPI_RDY` whenever its
/// TX FIFO is empty (FCWM 0), and the master starts no word while it is deasserted, so the master
/// stops after the second word and goes on one word per word the slave writes; no word is clocked
/// out of an empty TX FIFO (no TUR). The slave's `TWC` counts down and TF sets with the last word.
#[test]
fn master_stalls_on_an_empty_slave_tx_fifo() {
    for slave_ctl in [0x6510u32, 0x20_6510] {
        let quad = slave_ctl & 0x30_0000 != 0;
        let (mut m, log, link) = slave_rdy_pair();
        let reply = [0xe000_0001u32, 0xe000_0002, 0xe000_0003, 0xe000_0004];
        w(&mut m, S, SPI2 + spi::CTL, slave_ctl);
        w(&mut m, S, SPI2 + spi::CTL, slave_ctl | 1);
        w(&mut m, S, SPI2 + spi::STAT, 0xb000_0ff0);
        w(&mut m, S, SPI2 + spi::TWC, 4);
        if !quad {
            w(&mut m, S, SPI2 + spi::RXCTL, 1);
        }
        w(&mut m, S, SPI2 + spi::TXCTL, 9);
        for &x in &reply[..2] {
            w(&mut m, S, SPI2 + spi::TFIFO, x);
        }
        slave_ready(&mut m, true);
        step(&mut m, &log, "slave reply set up");
        assert!(!pa6_high(&mut m), "two words to go: ready");
        // the master's receive: 32-bit words, FCEN, master; RWC = 4, REN|RTI|RWCEN
        w(&mut m, M, SPI0 + spi::CTL, 0x2403);
        w(&mut m, M, SPI0 + spi::RWC, 4);
        w(&mut m, M, SPI0 + spi::RXCTL, 0xd);
        step(&mut m, &log, "master receiving");
        assert_eq!(
            r(&mut m, M, SPI0 + spi::RWCR),
            2,
            "stopped at the empty TX FIFO"
        );
        assert!(pa6_high(&mut m), "deasserted");
        assert_eq!(
            r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_FCS,
            spi::STAT_FCS
        );
        assert_eq!(r(&mut m, S, SPI2 + spi::TWC), 2, "two to go");
        assert_eq!(r(&mut m, S, SPI2 + spi::STAT) & spi::STAT_TF, 0);
        // the master's RX FIFO holds two 32-bit words (HRM p. 29-61): it reads them as they come
        let mut got: Vec<u32> = (0..2).map(|_| r(&mut m, M, SPI0 + spi::RFIFO)).collect();
        for (k, &x) in reply[2..].iter().enumerate() {
            // the slave's RX FIFO (two words) takes the master's idle words: it drains them
            while r(&mut m, S, SPI2 + spi::STAT) & spi::STAT_RFE == 0 {
                r(&mut m, S, SPI2 + spi::RFIFO);
            }
            w(&mut m, S, SPI2 + spi::TFIFO, x);
            step(&mut m, &log, "a word written");
            assert_eq!(r(&mut m, M, SPI0 + spi::RWCR), 3 + k as u32);
            got.push(r(&mut m, M, SPI0 + spi::RFIFO));
        }
        let s = r(&mut m, S, SPI2 + spi::STAT);
        assert_eq!(
            s & (spi::STAT_TF | spi::STAT_TUR | spi::STAT_TC),
            spi::STAT_TF
        );
        assert_eq!(r(&mut m, S, SPI2 + spi::TWC), 0);
        assert_eq!(r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_RF, spi::STAT_RF);
        assert_eq!(got, reply, "{slave_ctl:#x}");
        assert_eq!(link.borrow().words_s2m, 4);
        assert_eq!(
            flow_lines(&log),
            // PA6 fell before the master set FCEN: no stall to resume from
            [
                "1 spi2 ready deassert",
                "1 spi2 ready assert",
                "0 spi0 burst 2",
                "1 spi2 clocked 2",
                "1 spi2 ready deassert",
                "0 spi0 rdy stall",
                "1 spi2 ready assert",
                "0 spi0 rdy resume",
                "0 spi0 burst 1",
                "1 spi2 clocked 1",
                "1 spi2 ready deassert",
                "0 spi0 rdy stall",
                "1 spi2 ready assert",
                "0 spi0 rdy resume",
                "0 spi0 burst 1",
                "1 spi2 clocked 1",
                "1 spi2 ready deassert",
                "0 spi0 rdy stall",
            ],
            "{slave_ctl:#x}"
        );
    }
}

/// Transmit flow control, a DMA-fed burst: the master receives 6 words into DMA5 (one burst), the
/// slave has written 3. The burst ends after the third word, the master stalls while the slave's TX
/// FIFO is empty, and resumes with a second burst when the slave writes the rest; the words arrive
/// whole and in order, none from an empty FIFO.
#[test]
fn dma_burst_stalls_on_an_empty_slave_tx_fifo_and_resumes() {
    let (mut m, log, link) = slave_rdy_pair();
    let reply: Vec<u32> = (0..6).map(|k| 0xf000 + k).collect();
    w(&mut m, S, SPI2 + spi::CTL, 0x6510);
    w(&mut m, S, SPI2 + spi::CTL, 0x6511);
    w(&mut m, S, SPI2 + spi::TWC, 6);
    w(&mut m, S, SPI2 + spi::TXCTL, 9);
    for &x in &reply[..3] {
        w(&mut m, S, SPI2 + spi::TFIFO, x);
    }
    slave_ready(&mut m, true);
    step(&mut m, &log, "slave reply set up");
    words(&mut m, M, DESC, &[REPLY, 0x0013_0223, 6, 4]);
    w(&mut m, M, dma::reg(5, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(5, dma::CFG), 0x3_5023);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    w(&mut m, M, SPI0 + spi::CTL, 0x2403);
    w(&mut m, M, SPI0 + spi::RWC, 6);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x1001d);
    assert!(link.borrow().burst_pending(), "burst scheduled");
    step(&mut m, &log, "first burst");
    assert_eq!(r(&mut m, M, SPI0 + spi::RWCR), 3);
    assert!(pa6_high(&mut m));
    assert_eq!(
        r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_FCS,
        spi::STAT_FCS
    );
    for &x in &reply[3..] {
        w(&mut m, S, SPI2 + spi::TFIFO, x);
    }
    step(&mut m, &log, "rest written");
    assert_eq!(r(&mut m, M, SPI0 + spi::RWCR), 6);
    assert_eq!(ram(&mut m, M, REPLY, 6), reply);
    assert_eq!(r(&mut m, M, dma::reg(5, dma::STAT)), dma::STAT_IRQDONE);
    assert_eq!(
        r(&mut m, S, SPI2 + spi::STAT) & (spi::STAT_TF | spi::STAT_TUR),
        spi::STAT_TF
    );
    let bursts: Vec<String> = flow_lines(&log)
        .into_iter()
        .filter(|l| l.contains("burst") || l.contains("rdy"))
        .collect();
    assert_eq!(
        bursts,
        // the three late words are written before PA6's fall reaches the master: one burst
        [
            "0 spi0 burst 3",
            "0 spi0 rdy stall",
            "0 spi0 rdy resume",
            "0 spi0 burst 3",
            "0 spi0 rdy stall",
        ]
    );
}

/// Receive flow control (waffle-boot's request, described, not its code): the slave sets receive
/// flow control with the half-full watermark (`CTL` `0x00022510`, then with EN; after the link the
/// quad I/O `0x00222510`), enables REN, hands PA4 over and reads `RFIFO` while RFE is clear. The
/// master sends 5 words by registers (`TWC` = 5, TEN|TTI|TWCEN). With 32-bit words the RX FIFO
/// holds 2, so one waiting word is half full: the slave deasserts and the master stalls with the
/// rest in its TX FIFO until the slave reads (HRM p. 29-9). Nothing is lost or held, and the
/// master's TF sets with the fifth word.
#[test]
fn slave_rx_half_full_holds_the_master() {
    for slave_ctl in [0x2_2510u32, 0x22_2510] {
        let (mut m, log, _link) = slave_rdy_pair();
        let req: Vec<u32> = (0..5).map(|k| 0x1000_0000 + k).collect();
        w(&mut m, S, SPI2 + spi::CTL, slave_ctl);
        w(&mut m, S, SPI2 + spi::CTL, slave_ctl | 1);
        w(&mut m, S, SPI2 + spi::RXCTL, 1);
        slave_ready(&mut m, true);
        w(&mut m, M, SPI0 + spi::CTL, 0x2403);
        step(&mut m, &log, "slave armed");
        assert!(!pa6_high(&mut m));
        w(&mut m, M, SPI0 + spi::TWC, 5);
        w(&mut m, M, SPI0 + spi::TXCTL, 0xd);
        // the master writes while TFF is clear: one word goes, two wait in its TX FIFO (two
        // 32-bit words, HRM p. 29-75)
        let mut sent = 0;
        while sent < req.len() && r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_TFF == 0 {
            w(&mut m, M, SPI0 + spi::TFIFO, req[sent]);
            sent += 1;
        }
        assert_eq!(sent, 3);
        step(&mut m, &log, "request written");
        assert_eq!(
            r(&mut m, M, SPI0 + spi::TWCR),
            1,
            "one word, then the watermark"
        );
        assert_eq!(r(&mut m, M, SPI0 + spi::TWC), 4, "TWC counts down");
        assert!(pa6_high(&mut m));
        let s = r(&mut m, M, SPI0 + spi::STAT);
        assert_eq!(s & (spi::STAT_FCS | spi::STAT_TF), spi::STAT_FCS);
        let mut got = Vec::new();
        while got.len() < req.len() {
            assert_eq!(
                r(&mut m, S, SPI2 + spi::STAT) & spi::STAT_RFE,
                0,
                "{got:x?}"
            );
            got.push(r(&mut m, S, SPI2 + spi::RFIFO));
            step(&mut m, &log, "slave read a word");
            while sent < req.len() && r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_TFF == 0 {
                w(&mut m, M, SPI0 + spi::TFIFO, req[sent]);
                sent += 1;
            }
        }
        assert_eq!(got, req, "{slave_ctl:#x}");
        assert_eq!(r(&mut m, M, SPI0 + spi::STAT) & spi::STAT_TF, spi::STAT_TF);
        let lines = flow_lines(&log);
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("held") || l.contains("overrun")),
            "{lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("spi2 clocked 1"))
                .count(),
            5
        );
        assert_eq!(
            lines.iter().filter(|l| l.contains("rdy stall")).count(),
            5,
            "{lines:?}"
        );
    }
}

/// The assumption that keeps the factory path: a header and payload in one master burst (the master
/// does not obey ready, as the factory OS's master with PA6 a GPIO) into a slave with RX flow
/// control at the half-full watermark and DMA9 armed for the 3-word header. The payload words wait
/// in the RX FIFO past the program's end (`rx held`); they do not deassert the slave's output, so
/// the master's PA6 stays low, and the re-armed DMA drains them.
#[test]
fn words_held_past_the_rx_program_keep_ready_asserted() {
    let (mut m, log, _link) = pair_with(true);
    let sent = [0x000b_b90b, 1, 2, 0x4433_2211, 0x8877_6655, 0xccbb_aa99];
    w(
        &mut m,
        M,
        gpio::reg(gpio::PORT_A, gpio::FER_CLR),
        spi::RDY_PIN_MASK,
    );
    w(
        &mut m,
        S,
        gpio::reg(gpio::PORT_A, gpio::MUX),
        spi::SLAVE_RDY_PIN_MUX << 8,
    );
    words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 3, 4]);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    slave_ready(&mut m, true);
    step(&mut m, &log, "slave armed");
    assert!(!pa6_high(&mut m));
    words(&mut m, M, REQ, &sent);
    words(&mut m, M, DESC, &[REQ, 0x0013_0221, 6, 4]);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::TWC, 6);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x2593);
    step(&mut m, &log, "burst sent");
    assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
    assert!(!pa6_high(&mut m), "held words keep ready asserted");
    w(&mut m, S, dma::reg(9, dma::STAT), 1);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    words(&mut m, S, DESC, &[PAYLOAD, 0x0013_0223, 3, 4]);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    step(&mut m, &log, "slave re-armed");
    assert_eq!(ram(&mut m, S, HDR_RX, 3), sent[..3]);
    assert_eq!(ram(&mut m, S, PAYLOAD, 3), sent[3..]);
    let lines = log.borrow();
    assert!(
        !lines.iter().any(|l| l.contains("bridge pa6 high")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("ready deassert")));
}

/// One DMA-fed burst of eight 32-bit words at `CLK` = 1 (20 ns a clock) with the master's and the
/// slave's `CTL.MIOM` as given; `master_sends` picks the master's transmit DMA (DMA4 into the
/// slave's DMA9) or a receive-initiated master (DMA5, `RWC`, from the slave's `TFIFO`). Returns
/// the burst's length as the link shows it (pending from the enabling `CTL` write to its end,
/// read every 10 ns quantum), what the receiving end got, and the receiving end's word counter.
fn mio_burst(master_miom: u32, slave_miom: u32, master_sends: bool) -> (u64, Vec<u32>, u32) {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let link = SpiLink::new();
    let mut m = Machine::new(10);
    for core in [M, S] {
        let bus = build_bus(core, &link, &log);
        let cpu = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
        m.add_core(Box::new(cpu), bus, 400_000_000);
    }
    m.reset_devices();
    let data: Vec<u32> = (0..8).map(|k| 0x9000 + k).collect();
    // MIOM changes only while EN is clear (Table 29-17), so each CTL is written without EN first
    let s_ctl = 0x510 | (slave_miom << spi::CTL_MIOM_SHIFT);
    let m_ctl = 0x512 | (master_miom << spi::CTL_MIOM_SHIFT);
    w(&mut m, S, SPI2 + spi::CTL, s_ctl);
    w(&mut m, M, SPI0 + spi::CTL, m_ctl);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    if master_sends {
        // the slave receives into DMA9; only its receive channel on (one channel in MIO modes)
        words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 8, 4]);
        w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
        w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
        w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
        w(&mut m, S, SPI2 + spi::CTL, s_ctl | 1);
        words(&mut m, M, REQ, &data);
        words(&mut m, M, DESC + 0x10, &[REQ, 0x0013_0221, 8, 4]);
        w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC + 0x10);
        w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
        w(&mut m, M, SPI0 + spi::TWC, 8);
        w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    } else {
        // the slave's words come from DMA8, read ahead of the clocks; the master receives
        // into DMA5
        words(&mut m, S, HDR_TX, &data);
        words(&mut m, S, DESC, &[HDR_TX, 0x0013_0221, 8, 4]);
        w(&mut m, S, dma::reg(8, dma::DSCPTR_CUR), DESC);
        w(&mut m, S, dma::reg(8, dma::CFG), 0x3_5021);
        w(&mut m, S, SPI2 + spi::TWC, 8);
        w(&mut m, S, SPI2 + spi::TXCTL, 0x1001d);
        w(&mut m, S, SPI2 + spi::CTL, s_ctl | 1);
        words(&mut m, M, DESC + 0x10, &[REPLY, 0x0013_0223, 8, 4]);
        w(&mut m, M, dma::reg(5, dma::DSCPTR_CUR), DESC + 0x10);
        w(&mut m, M, dma::reg(5, dma::CFG), 0x3_5023);
        w(&mut m, M, SPI0 + spi::RWC, 8);
        w(&mut m, M, SPI0 + spi::RXCTL, 0x1001d);
    }
    let t0 = m.now_ns();
    w(&mut m, M, SPI0 + spi::CTL, m_ctl | 1);
    assert!(link.borrow().burst_pending(), "burst scheduled");
    let mut t = t0;
    while link.borrow().burst_pending() {
        t += 10;
        assert!(t < t0 + 20_000, "the burst ends");
        m.run_until(t);
    }
    let (got, count) = if master_sends {
        (ram(&mut m, S, HDR_RX, 8), r(&mut m, S, SPI2 + spi::RWCR))
    } else {
        (ram(&mut m, M, REPLY, 8), r(&mut m, M, SPI0 + spi::RWCR))
    };
    // the slave was told of the words in the same batch as the burst's end
    let told = log.borrow().iter().any(|l| l == "1 spi2 clocked 8");
    assert!(told, "the slave saw the clocks");
    assert_eq!(got, data);
    (t - t0, got, count)
}

/// Multi-I/O timing (HRM Table 29-17, p. 29-39, `CTL.MIOM`; pp. 29-12 and 29-13): a word in dual
/// I/O takes half the clocks, in quad I/O a quarter, so a burst of eight 32-bit words at 20 ns a
/// clock takes 5120 ns single, 2560 dual, 1280 quad, in either direction, the master transmitting
/// by DMA or receiving by DMA. The master drives the clock, so its mode decides; a slave in
/// another mode changes neither the time nor the data (assumed, the HRM is silent).
#[test]
fn mio_words_take_half_and_a_quarter_of_the_clocks() {
    for master_sends in [true, false] {
        for (miom, ns) in [(0, 5120), (1, 2560), (2, 1280)] {
            let (took, _, count) = mio_burst(miom, miom, master_sends);
            assert_eq!(took, ns, "MIOM {miom}, master sends {master_sends}");
            assert_eq!(count, 8);
        }
        // the ends disagree: the master's mode times the burst, the words arrive whole
        assert_eq!(mio_burst(2, 0, master_sends).0, 1280);
        assert_eq!(mio_burst(0, 2, master_sends).0, 5120);
        assert_eq!(mio_burst(1, 2, master_sends).0, 2560);
    }
}

/// [`dma_burst_stops_after_the_word_in_flight`] in quad I/O on both ends (MIOM 2, HRM Table
/// 29-17): a 32-bit word at `CLK` = 1 takes 8 clocks, 160 ns, so when the slave drops ready 1 µs
/// into the burst six words are done and the seventh is in flight; it completes and the eighth
/// goes when ready returns.
#[test]
fn quad_dma_burst_stops_after_the_word_in_flight() {
    let (mut m, log, link) = flow_controlled_pair();
    let sent: Vec<u32> = (0..8).map(|k| 0xe000 + k).collect();
    words(&mut m, S, DESC, &[HDR_RX, 0x0013_0223, 8, 4]);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    w(&mut m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(9, dma::CFG), 0x3_5023);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10015);
    w(&mut m, S, SPI2 + spi::CTL, 0x22_2510);
    w(&mut m, S, SPI2 + spi::CTL, 0x22_2511);
    slave_ready(&mut m, true);
    step(&mut m, &log, "slave armed");
    words(&mut m, M, REQ, &sent);
    words(&mut m, M, DESC, &[REQ, 0x0013_0221, 8, 4]);
    w(&mut m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
    w(&mut m, M, dma::reg(4, dma::CFG), 0x3_5021);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    w(&mut m, M, SPI0 + spi::TWC, 8);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x20_2592);
    let t0 = m.now_ns();
    w(&mut m, M, SPI0 + spi::CTL, 0x20_2593);
    assert!(link.borrow().burst_pending(), "burst scheduled");
    assert_eq!(t0 % 1_000, 0, "on a quantum boundary");
    m.run_until(t0 + 1_000);
    slave_ready(&mut m, false);
    m.run_until(t0 + 20_000);
    assert!(!link.borrow().burst_pending(), "the cut burst ended");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 7, "six done, one in flight");
    assert_eq!(ram(&mut m, S, HDR_RX, 7), sent[..7]);
    slave_ready(&mut m, true);
    step(&mut m, &log, "ready again");
    assert_eq!(r(&mut m, M, SPI0 + spi::TWCR), 8);
    assert_eq!(ram(&mut m, S, HDR_RX, 8), sent);
    let bursts: Vec<String> = log
        .borrow()
        .iter()
        .filter(|l| l.contains("spi0 burst") || l.contains("rdy"))
        .cloned()
        .collect();
    assert_eq!(
        bursts,
        [
            "0 spi0 rdy stall",
            "0 spi0 burst 7",
            "0 spi0 rdy resume",
            "0 spi0 burst 1",
        ]
    );
}

/// [`slave_rdy_pair`] as the OS board has it: the master's PA6 a plain GPIO input (the factory
/// OS does not route it to `SPI0_RDY`).
fn os_pair() -> (Machine, Log, SpiLinkHandle) {
    let (mut m, log, link) = slave_rdy_pair();
    w(
        &mut m,
        M,
        gpio::reg(gpio::PORT_A, gpio::FER_CLR),
        spi::RDY_PIN_MASK,
    );
    (m, log, link)
}

/// The master's PA6 in each state of the slave's PA4 (`bridge.md` assumption 1). As a GPIO the
/// pin's level. Handed to SPI2 (FER set, `PORT_MUX` function 2, `SPI2_RDY`): an enabled slave with
/// FCEN drives its flow-control output (low armed, high at the watermark); a disabled SPI2
/// drives nothing and the master reads high (measured on a unit: the master's PA6 read high
/// with PA4 handed to a disabled SPI2). The states neither the HRM nor a measurement settles
/// keep the observed low: enabled without FCEN, enabled in master mode, and the pin handed to
/// another function with SPI2 disabled. Each change of SPI2's enable alone moves the line.
#[test]
fn pa6_follows_pa4_in_each_state() {
    let (mut m, log, _link) = os_pair();
    let ctl = |m: &mut Machine, v: u32, what: &str| {
        w(m, S, SPI2 + spi::CTL, v);
        let t = m.now_ns() + 10_000;
        m.run_until(t);
        let _ = what;
    };
    let fer = |m: &mut Machine, on: bool| {
        let r = if on { gpio::FER_SET } else { gpio::FER_CLR };
        w(m, S, gpio::reg(gpio::PORT_A, r), 0x10);
        let t = m.now_ns() + 10_000;
        m.run_until(t);
    };
    // a GPIO: its output level (high from `pair_with`, then low, then high)
    step(&mut m, &log, "gpio");
    assert!(pa6_high(&mut m), "GPIO high");
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_CLR), 0x10);
    step(&mut m, &log, "gpio low");
    assert!(!pa6_high(&mut m), "GPIO low");
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_SET), 0x10);
    step(&mut m, &log, "gpio high");
    assert!(pa6_high(&mut m), "GPIO high");
    // handed to a disabled SPI2 (CTL 0): undriven, high (measured)
    ctl(&mut m, 0, "disabled");
    fer(&mut m, true);
    assert!(pa6_high(&mut m), "disabled SPI2: high");
    // the same with the GPIO's output low: the GPIO does not drive a pin handed over
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_CLR), 0x10);
    step(&mut m, &log, "gpio low under the FER");
    assert!(pa6_high(&mut m), "disabled SPI2, GPIO low: still high");
    // an enabled slave with RX flow control (the bridge's 0x2_2511), FIFO empty: asserted, low
    ctl(&mut m, 0x2_2510, "fcen, disabled");
    assert!(pa6_high(&mut m), "FCEN but disabled: high");
    ctl(&mut m, 0x2_2511, "fcen, enabled");
    assert!(!pa6_high(&mut m), "armed with FCEN: low");
    // its enable alone moves the line: off (high) and on (low) again
    ctl(&mut m, 0x2_2510, "fcen, disabled again");
    assert!(pa6_high(&mut m), "disabled again: high");
    ctl(&mut m, 0x2_2511, "fcen, enabled again");
    assert!(!pa6_high(&mut m), "enabled again: low");
    // TX flow control with an empty TX FIFO: deasserted, high (the FIFO's output)
    w(&mut m, S, SPI2 + spi::TXCTL, 1);
    ctl(&mut m, 0x6511, "tx fc, empty");
    assert!(pa6_high(&mut m), "TX FIFO empty: deasserted, high");
    w(&mut m, S, SPI2 + spi::TXCTL, 0);
    // enabled without FCEN: no output; the observed low, as before (not measured)
    ctl(&mut m, 0x511, "enabled, no fcen");
    assert!(!pa6_high(&mut m), "enabled without FCEN: low (kept)");
    // enabled in master mode (MSTR): no slave output; low, as before (not measured)
    ctl(&mut m, 0x2513, "enabled master");
    assert!(!pa6_high(&mut m), "enabled master: low (kept)");
    // disabled once more, then the pin multiplexed to another function: low, as before
    ctl(&mut m, 0, "disabled");
    assert!(pa6_high(&mut m), "disabled: high");
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::MUX), 0);
    fer(&mut m, false);
    fer(&mut m, true);
    assert!(
        !pa6_high(&mut m),
        "another function, SPI2 disabled: low (kept)"
    );
    w(
        &mut m,
        S,
        gpio::reg(gpio::PORT_A, gpio::MUX),
        spi::SLAVE_RDY_PIN_MUX << 8,
    );
    fer(&mut m, false);
    assert!(!pa6_high(&mut m), "a GPIO again, its output low");
    fer(&mut m, true);
    assert!(pa6_high(&mut m), "back to SPI2_RDY, disabled: high");
    let pa6: Vec<String> = log
        .borrow()
        .iter()
        .filter(|l| l.contains("bridge pa6"))
        .cloned()
        .collect();
    // one line per change, none for a write that leaves the level: GPIO low and high; FCEN
    // enabled low, disabled high, enabled low; the TX FIFO's deassert high; without FCEN low;
    // disabled high; a GPIO low; back to the disabled SPI2 high
    assert_eq!(
        pa6,
        [
            "0 bridge pa6 low",
            "0 bridge pa6 high",
            "0 bridge pa6 low",
            "0 bridge pa6 high",
            "0 bridge pa6 low",
            "0 bridge pa6 high",
            "0 bridge pa6 low",
            "0 bridge pa6 high",
            "0 bridge pa6 low",
            "0 bridge pa6 high",
        ]
    );
}

/// The RELEASE (0x07) exchange in the order the timed tier takes with quad I/O timing: the
/// master reads the slave's reply before the slave has shut its bridge down. The slave then
/// takes its ready line back, re-arms for a header when CS rises and hands PA4 to SPI2 again,
/// and its shutdown disables DMA8, DMA9 and SPI2 with PA4 still handed over (`bridge.md`, "The
/// quantum near the bridge"). PA6 rises at that disable (assumption 1, measured), so the master,
/// which sends a request only while PA6 is low, waits until the slave's OS takes the line and
/// arms its own bridge; the request then lands in the slave's RAM. Before, PA6 stayed low after
/// the disable and the master clocked its request into the disabled SPI2.
#[test]
fn release_read_first_then_the_master_waits_for_the_slave() {
    let (mut m, log, link) = os_pair();
    // init: PB2 high (no attention), CS high, both controllers in quad I/O with flow control on
    // the slave (the factory slave's 0x22_2510 and the master's 0x24_2592)
    w(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DATA_SET), 0x4);
    w(&mut m, S, gpio::reg(gpio::PORT_B, gpio::DIR_SET), 0x4);
    w(&mut m, S, SPI2 + spi::CTL, 0x22_2510);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10101);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DIR_SET), 0x800);
    w(&mut m, M, SPI0 + spi::CTL, 0x24_2592);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x10010 | 8);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x10018);
    w(&mut m, M, SPI0 + spi::CLK, 1);
    step(&mut m, &log, "init");
    let arm_header = |m: &mut Machine| {
        words(m, S, DESC, &[HDR_RX, 0x0013_0223, 3, 4]);
        w(m, S, dma::reg(9, dma::CFG), 0);
        w(m, S, dma::reg(9, dma::STAT), 1);
        w(m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
        w(m, S, dma::reg(9, dma::CFG), 0x3_5023);
        w(m, S, SPI2 + spi::RXCTL, 0x10015);
        w(m, S, SPI2 + spi::CTL, 0x22_2511);
        w(m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    };
    let send_header = |m: &mut Machine, req: &[u32; 3]| {
        words(m, M, REQ, req);
        words(m, M, DESC + 0x10, &[REQ, 0x0013_0221, 3, 4]);
        w(m, M, gpio::reg(gpio::PORT_C, gpio::DATA_CLR), 0x800);
        w(m, M, SPI0 + spi::STAT, 0xffff_ffff);
        w(m, M, dma::reg(4, dma::STAT), 1);
        w(m, M, dma::reg(4, dma::DSCPTR_CUR), DESC + 0x10);
        w(m, M, dma::reg(4, dma::CFG), 0x3_5021);
        w(m, M, SPI0 + spi::TWC, 3);
        w(m, M, SPI0 + spi::TXCTL, 0x1001d);
        w(m, M, SPI0 + spi::CTL, 0x24_2593);
    };
    // the slave arms; the master sends RELEASE
    arm_header(&mut m);
    step(&mut m, &log, "slave armed");
    assert!(!pa6_high(&mut m));
    send_header(&mut m, &[0x07, 0, 0]);
    step(&mut m, &log, "release sent");
    assert_eq!(ram(&mut m, S, HDR_RX, 3), [0x07, 0, 0]);
    // the master's TF handler; the slave's DMA9 ISR parks the reply and takes PA4 back
    w(&mut m, M, dma::reg(4, dma::STAT), 1);
    w(&mut m, M, SPI0 + spi::STAT, 0x800);
    w(&mut m, M, SPI0 + spi::TXCTL, 0x10018);
    w(&mut m, M, SPI0 + spi::CTL, 0x24_2592);
    w(&mut m, S, dma::reg(9, dma::STAT), 1);
    words(&mut m, S, HDR_TX, &[0x07, 1]);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::CTL, 0x22_2510);
    w(&mut m, S, SPI2 + spi::RXCTL, 0x10014);
    step(&mut m, &log, "slave parked");
    assert!(pa6_high(&mut m));
    // CS rises; the slave's PB15 ISR stages the reply (TWC 2 and a pad), sets `released` and
    // hands PA4 to SPI2
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    step(&mut m, &log, "cs released");
    words(
        &mut m,
        S,
        DESC,
        &[HDR_TX, 0x0003_5321, 1, 8, PAD, 0x0013_0321, 1, 8],
    );
    w(&mut m, S, SPI2 + spi::CTL, 0x20_6510);
    w(&mut m, S, SPI2 + spi::STAT, 0xffff_ffff);
    w(&mut m, S, dma::reg(8, dma::STAT), 1);
    w(&mut m, S, dma::reg(8, dma::DSCPTR_CUR), DESC);
    w(&mut m, S, dma::reg(8, dma::CFG), 0x3_5021);
    w(&mut m, S, SPI2 + spi::TWC, 2);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10115);
    w(&mut m, S, SPI2 + spi::CTL, 0x20_6511);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    step(&mut m, &log, "reply armed");
    assert!(!pa6_high(&mut m));
    // the master reads first: the 2-word reply, before the slave's shutdown
    words(&mut m, M, DESC + 0x10, &[REPLY, 0x0013_0323, 1, 8]);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_CLR), 0x800);
    w(&mut m, M, dma::reg(5, dma::DSCPTR_CUR), DESC + 0x10);
    w(&mut m, M, dma::reg(5, dma::CFG), 0x3_5023);
    w(&mut m, M, SPI0 + spi::RWC, 2);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x1001d);
    w(&mut m, M, SPI0 + spi::CTL, 0x24_2593);
    step(&mut m, &log, "reply read");
    assert_eq!(ram(&mut m, M, REPLY, 2), [0x07, 1]);
    assert_eq!(r(&mut m, S, SPI2 + spi::ILAT) & spi::STAT_TF, spi::STAT_TF);
    // the slave's TF handler takes PA4 back; the master's RX ISR raises CS
    w(&mut m, S, dma::reg(8, dma::STAT), 1);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10114);
    w(&mut m, S, SPI2 + spi::STAT, 0x800);
    w(&mut m, S, dma::reg(8, dma::CFG), 0x3_5020);
    w(&mut m, M, dma::reg(5, dma::STAT), 1);
    w(&mut m, M, SPI0 + spi::RXCTL, 0x1001c);
    w(&mut m, M, SPI0 + spi::CTL, 0x24_2592);
    w(&mut m, M, gpio::reg(gpio::PORT_C, gpio::DATA_SET), 0x800);
    step(&mut m, &log, "reply done");
    assert!(pa6_high(&mut m));
    // the slave re-arms for a header (CS is high) and hands PA4 over: the master's OS starts
    arm_header(&mut m);
    step(&mut m, &log, "slave re-armed");
    assert!(!pa6_high(&mut m));
    // the slave's shutdown: DMA8, DMA9 and SPI2 off, PA4 still handed over
    w(&mut m, S, dma::reg(8, dma::CFG), 0);
    w(&mut m, S, dma::reg(9, dma::CFG), 0);
    w(&mut m, S, SPI2 + spi::CTL, 0);
    step(&mut m, &log, "slave shut down");
    assert!(pa6_high(&mut m), "a disabled SPI2 leaves PA6 high");
    // the master's OS sends only while PA6 is low: it waits while the slave loads its OS
    let words_before = link.borrow().words_m2s;
    for _ in 0..10 {
        step(&mut m, &log, "master waits");
        assert!(pa6_high(&mut m));
    }
    assert_eq!(link.borrow().words_m2s, words_before, "nothing clocked");
    // the slave's OS takes PA4 as a GPIO (busy, high), sets up its bridge and arms
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DIR_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::CTL, 0x22_2510);
    w(&mut m, S, SPI2 + spi::TFIFO, 0);
    w(&mut m, S, SPI2 + spi::TXCTL, 0x10101);
    step(&mut m, &log, "slave os bridge up");
    assert!(pa6_high(&mut m));
    for x in ram(&mut m, S, HDR_RX, 3) {
        assert_eq!(x, if x == 0x07 { 0x07 } else { 0 }, "the old header");
    }
    arm_header(&mut m);
    step(&mut m, &log, "slave os armed");
    assert!(!pa6_high(&mut m), "ready");
    // now the master sends its first request, which lands
    send_header(&mut m, &[0x0a, 0x1234_5678, 0]);
    step(&mut m, &log, "first request");
    assert_eq!(ram(&mut m, S, HDR_RX, 3), [0x0a, 0x1234_5678, 0]);
    assert_eq!(r(&mut m, S, dma::reg(9, dma::STAT)), dma::STAT_IRQDONE);
    let hs: Vec<String> = handshake(&log.borrow())
        .into_iter()
        .filter(|l| l != "-- master waits")
        .collect();
    assert_eq!(
        hs,
        [
            "-- init",
            "-- slave armed",
            "0 bridge pa6 low",
            "-- release sent",
            "1 bridge pb15 low",
            "-- slave parked",
            "0 bridge pa6 high",
            "-- cs released",
            "1 bridge pb15 high",
            "-- reply armed",
            "0 bridge pa6 low",
            "-- reply read",
            "1 bridge pb15 low",
            "-- reply done",
            "0 bridge pa6 high",
            "1 bridge pb15 high",
            "-- slave re-armed",
            "0 bridge pa6 low",
            "-- slave shut down",
            "0 bridge pa6 high",
            "-- slave os bridge up",
            "-- slave os armed",
            "0 bridge pa6 low",
            "-- first request",
            "1 bridge pb15 low",
        ]
    );
}

/// [`os_pair`] with a 10 µs rise (the 1 µs quantum resolves it), SPI2 an enabled slave with RX
/// flow control and PA4 handed to it: PA6 low, driven.
fn rise_pair() -> (Machine, Log, SpiLinkHandle) {
    let (mut m, log, link) = pair_rise(true, 10_000);
    w(
        &mut m,
        S,
        gpio::reg(gpio::PORT_A, gpio::MUX),
        spi::SLAVE_RDY_PIN_MUX << 8,
    );
    w(
        &mut m,
        M,
        gpio::reg(gpio::PORT_A, gpio::FER_CLR),
        spi::RDY_PIN_MASK,
    );
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_CLR), 0x10);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    step(&mut m, &log, "driven low");
    assert!(!pa6_high(&mut m));
    log.borrow_mut().clear();
    (m, log, link)
}

fn run_to(m: &mut Machine, t: u64) {
    m.run_until(t);
}

fn pa6_lines(log: &Log) -> Vec<String> {
    log.borrow()
        .iter()
        .filter(|l| l.contains("bridge pa6"))
        .cloned()
        .collect()
}

/// The undriven line's rise ([`UNDRIVEN_RISE_NS`], here 10 µs): when SPI2 is disabled with PA4
/// handed to it, PA6 holds its level for the rise time and then reads high, once. The fall back
/// to a driven low is immediate.
#[test]
fn an_undriven_ready_line_rises_after_the_settle_time() {
    let (mut m, log, _link) = rise_pair();
    let t0 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t0 + 9_000);
    assert!(!pa6_high(&mut m), "still low inside the rise");
    run_to(&mut m, t0 + 11_000);
    assert!(pa6_high(&mut m), "high after it");
    let t1 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    run_to(&mut m, t1 + 1_000);
    assert!(!pa6_high(&mut m), "driven low at once");
    assert_eq!(pa6_lines(&log), ["0 bridge pa6 high", "0 bridge pa6 low"]);
}

/// A pending rise is cancelled when the pin is driven again or changes owner: SPI2 re-enabled
/// (driven low), PA4 taken back as a GPIO (its output level, at once), PA4 multiplexed to
/// another function (the kept low). A new undriven spell starts its own rise.
#[test]
fn a_pending_rise_is_cancelled_when_the_pin_is_driven_or_changes_owner() {
    // re-enabled 5 µs into the rise: low throughout, no line
    let (mut m, log, _link) = rise_pair();
    let t0 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t0 + 5_000);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    run_to(&mut m, t0 + 30_000);
    assert!(!pa6_high(&mut m));
    assert!(pa6_lines(&log).is_empty(), "{:?}", pa6_lines(&log));
    // disabled again 8 µs in: the rise counts from then (18 µs), not from the first disable
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    let t1 = m.now_ns();
    run_to(&mut m, t1 + 5_000);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2511);
    run_to(&mut m, t1 + 8_000);
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t1 + 17_000);
    assert!(!pa6_high(&mut m), "the second spell's rise is not over");
    run_to(&mut m, t1 + 19_000);
    assert!(pa6_high(&mut m));
    assert_eq!(pa6_lines(&log), ["0 bridge pa6 high"]);

    // taken back as a GPIO (output low) 5 µs in: low, no rise later
    let (mut m, log, _link) = rise_pair();
    let t0 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t0 + 5_000);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_CLR), 0x10);
    run_to(&mut m, t0 + 30_000);
    assert!(!pa6_high(&mut m));
    assert!(pa6_lines(&log).is_empty());
    // the same with the GPIO's output high: high at once, from the GPIO
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_SET), 0x10);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    let t1 = m.now_ns();
    run_to(&mut m, t1 + 1_000);
    assert!(pa6_high(&mut m), "undriven, holding the GPIO's high");
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::DATA_CLR), 0x10);
    run_to(&mut m, t1 + 2_000);
    assert!(
        pa6_high(&mut m),
        "the GPIO does not drive a pin handed over"
    );

    // multiplexed to another function 5 µs in: the kept low, no rise
    let (mut m, log, _link) = rise_pair();
    let t0 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t0 + 5_000);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::MUX), 0);
    w(&mut m, S, gpio::reg(gpio::PORT_A, gpio::FER_SET), 0x10);
    run_to(&mut m, t0 + 30_000);
    assert!(!pa6_high(&mut m));
    assert!(pa6_lines(&log).is_empty());
}

/// A machine snapshot taken inside a rise carries it: restored into a machine built the same
/// way, the line rises at the same time as in the run that went on. A mirror snapshot with no
/// rise pending has the format from before the rise (the levels only), and such an older
/// snapshot restores with nothing pending.
#[test]
fn a_rise_survives_a_snapshot_and_older_snapshots_restore() {
    let (mut m, _log, _link) = rise_pair();
    let quiet = m.with_bus(S, |b| {
        let mut v = Vec::new();
        b.device(DeviceId(3)).snapshot(&mut v).unwrap();
        v
    });
    assert_eq!(quiet.len(), 4 + 2, "MIRR and one level per wire, as before");
    let t0 = m.now_ns();
    w(&mut m, S, SPI2 + spi::CTL, 0x2_2510);
    run_to(&mut m, t0 + 4_000);
    let pending = m.with_bus(S, |b| {
        let mut v = Vec::new();
        b.device(DeviceId(3)).snapshot(&mut v).unwrap();
        v
    });
    assert!(pending.len() > quiet.len(), "the pending rise is saved");
    let mut snap = Vec::new();
    m.snapshot(&mut snap).unwrap();
    let (mut m2, log2, _l2) = pair_rise(true, 10_000);
    m2.restore(&mut snap.as_slice()).unwrap();
    let again = m2.with_bus(S, |b| {
        let mut v = Vec::new();
        b.device(DeviceId(3)).snapshot(&mut v).unwrap();
        v
    });
    assert_eq!(again, pending);
    for mm in [&mut m, &mut m2] {
        run_to(mm, t0 + 9_000);
        assert!(!pa6_high(mm));
        run_to(mm, t0 + 11_000);
        assert!(pa6_high(mm));
    }
    assert_eq!(pa6_lines(&log2), ["0 bridge pa6 high"]);
    // the older format (no rise state) restores into a mirror with a rise pending and clears it
    m2.with_bus(S, |b| {
        let d = b.device_mut(DeviceId(3));
        d.restore(&mut pending.as_slice()).unwrap();
        d.restore(&mut quiet.as_slice()).unwrap();
        let mut v = Vec::new();
        d.snapshot(&mut v).unwrap();
        assert_eq!(v, quiet);
    });
}

type Pair = (Machine, Log, SpiLinkHandle);
type Step = Box<dyn Fn(&mut Machine, &Log)>;

/// The machine as snapshot bytes.
fn machine_bytes(m: &Machine) -> Vec<u8> {
    let mut v = Vec::new();
    m.snapshot(&mut v).unwrap();
    v
}

/// What a master obeying ready reads from the link: the cap on its next burst. (At rest the
/// snapshot leaves out the slave's output and whether the wire carries it, so a restored link
/// holds neither; the cap is `None` either way, and the slave's first publish after the restore
/// has the mirror derive the wire again.)
fn link_view(l: &SpiLinkHandle) -> Option<u32> {
    l.borrow().fc_cap()
}

/// Run `steps` on a pair from `build`, and at every boundary between them save the machine,
/// restore it into a fresh pair from `build`, and run the remaining steps on both: after each,
/// the two must hold the same bytes, the same link view and the same new log lines.
fn restores_continue_identically(what: &str, build: fn() -> Pair, steps: &[Step]) {
    for k in 0..=steps.len() {
        let (mut a, la, link_a) = build();
        for s in &steps[..k] {
            s(&mut a, &la);
        }
        let saved = machine_bytes(&a);
        let (mut b, lb, link_b) = build();
        b.restore(&mut saved.as_slice()).unwrap();
        assert_eq!(machine_bytes(&b), saved, "{what}: restored at {k}");
        assert_eq!(
            link_view(&link_a),
            link_view(&link_b),
            "{what}: link at the restore at {k}"
        );
        la.borrow_mut().clear();
        lb.borrow_mut().clear();
        for (j, s) in steps.iter().enumerate().skip(k) {
            s(&mut a, &la);
            s(&mut b, &lb);
            assert_eq!(
                *la.borrow(),
                *lb.borrow(),
                "{what}: restored at {k}, step {j}"
            );
            assert_eq!(
                link_view(&link_a),
                link_view(&link_b),
                "{what}: restored at {k}, step {j}"
            );
            assert_eq!(
                machine_bytes(&a),
                machine_bytes(&b),
                "{what}: restored at {k}, step {j}"
            );
        }
    }
}

fn run_ns(m: &mut Machine, ns: u64) {
    let t = m.now_ns() + ns;
    m.run_until(t);
}

/// A restore at any point of a quad I/O DMA burst (both ends MIOM 2, 32-bit words, so 2-word
/// FIFOs), before it, mid-burst, after the slave drops ready with a word in flight, during the
/// stall and after the resume, continues as the saver does.
#[test]
fn a_quad_burst_restored_mid_flight_continues_identically() {
    let sent: Vec<u32> = (0..8).map(|k| 0xe000 + k).collect();
    let steps: Vec<Step> = vec![
        Box::new(|m, log| {
            words(m, S, DESC, &[HDR_RX, 0x0013_0223, 8, 4]);
            w(m, S, dma::reg(9, dma::CFG), 0);
            w(m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
            w(m, S, dma::reg(9, dma::CFG), 0x3_5023);
            w(m, S, SPI2 + spi::RXCTL, 0x10015);
            w(m, S, SPI2 + spi::CTL, 0x22_2510);
            w(m, S, SPI2 + spi::CTL, 0x22_2511);
            slave_ready(m, true);
            step(m, log, "slave armed");
        }),
        Box::new(move |m, _| {
            words(m, M, REQ, &sent);
            words(m, M, DESC, &[REQ, 0x0013_0221, 8, 4]);
            w(m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
            w(m, M, dma::reg(4, dma::CFG), 0x3_5021);
            w(m, M, SPI0 + spi::CLK, 1);
            w(m, M, SPI0 + spi::TWC, 8);
            w(m, M, SPI0 + spi::TXCTL, 0x1001d);
            w(m, M, SPI0 + spi::CTL, 0x20_2592);
            w(m, M, SPI0 + spi::CTL, 0x20_2593);
        }),
        Box::new(|m, _| run_ns(m, 500)),
        Box::new(|m, _| run_ns(m, 500)),
        Box::new(|m, _| slave_ready(m, false)),
        Box::new(|m, _| run_ns(m, 300)),
        Box::new(|m, _| run_ns(m, 19_000)),
        Box::new(|m, _| slave_ready(m, true)),
        Box::new(|m, _| run_ns(m, 600)),
        Box::new(|m, log| step(m, log, "ready again")),
    ];
    restores_continue_identically("quad burst", flow_controlled_pair, &steps);
}

/// A restore at any point of a slave sending in quad I/O by registers with transmit flow
/// control (`CTL` `0x00206510`: a 2-word TX FIFO and the shift register), the master
/// receive-initiated and obeying ready, continues as the saver does.
#[test]
fn a_quad_slave_send_restored_mid_exchange_continues_identically() {
    let reply = [0xe000_0001u32, 0xe000_0002, 0xe000_0003, 0xe000_0004];
    let mut steps: Vec<Step> = vec![
        Box::new(move |m, log| {
            w(m, S, SPI2 + spi::CTL, 0x20_6510);
            w(m, S, SPI2 + spi::CTL, 0x20_6511);
            w(m, S, SPI2 + spi::TWC, 4);
            w(m, S, SPI2 + spi::TXCTL, 9);
            for &x in &reply[..2] {
                w(m, S, SPI2 + spi::TFIFO, x);
            }
            slave_ready(m, true);
            step(m, log, "slave reply set up");
        }),
        Box::new(|m, _| {
            w(m, M, SPI0 + spi::CLK, 1);
            w(m, M, SPI0 + spi::CTL, 0x20_2402);
            w(m, M, SPI0 + spi::CTL, 0x20_2403);
            w(m, M, SPI0 + spi::RWC, 4);
            w(m, M, SPI0 + spi::RXCTL, 0xd);
        }),
        Box::new(|m, _| run_ns(m, 300)),
        Box::new(|m, log| step(m, log, "master receiving")),
        Box::new(|m, _| {
            for _ in 0..2 {
                r(m, M, SPI0 + spi::RFIFO);
            }
        }),
    ];
    for x in reply[2..].iter().copied() {
        steps.push(Box::new(move |m, _| {
            while r(m, S, SPI2 + spi::STAT) & spi::STAT_RFE == 0 {
                r(m, S, SPI2 + spi::RFIFO);
            }
            w(m, S, SPI2 + spi::TFIFO, x);
        }));
        steps.push(Box::new(|m, _| run_ns(m, 300)));
        steps.push(Box::new(|m, log| step(m, log, "a word written")));
        steps.push(Box::new(|m, _| {
            r(m, M, SPI0 + spi::RFIFO);
        }));
    }
    restores_continue_identically("quad slave send", slave_rdy_pair, &steps);
}

/// A restore at any point of a slave receiving with RX flow control in quad I/O: first a
/// 2-word header into a running RX DMA program (the output asserted with no budget, a state the
/// snapshot leaves out as at rest), then, once the program has ended and the slave reads by
/// registers, a 5-word payload the master sends by DMA, obeying ready, through the slave's 2-word
/// RX FIFO at the half-full watermark. The budget appears with the level unchanged, so the
/// master's cap rests on what the wire was last derived to carry. Continues as the saver does.
#[test]
fn a_flow_controlled_receive_restored_mid_exchange_continues_identically() {
    let req: Vec<u32> = (0..7).map(|k| 0x1000_0000 + k).collect();
    let mut steps: Vec<Step> = vec![
        Box::new(|m, log| {
            words(m, S, DESC, &[HDR_RX, 0x0013_0223, 2, 4]);
            w(m, S, dma::reg(9, dma::DSCPTR_CUR), DESC);
            w(m, S, dma::reg(9, dma::CFG), 0x3_5023);
            w(m, S, SPI2 + spi::RXCTL, 0x10015);
            w(m, S, SPI2 + spi::CTL, 0x22_2510);
            w(m, S, SPI2 + spi::CTL, 0x22_2511);
            slave_ready(m, true);
            step(m, log, "slave armed");
        }),
        Box::new(move |m, _| {
            words(m, M, REQ, &req);
            words(m, M, DESC, &[REQ, 0x0013_0221, 2, 4]);
            w(m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
            w(m, M, dma::reg(4, dma::CFG), 0x3_5021);
            w(m, M, SPI0 + spi::CLK, 1);
            w(m, M, SPI0 + spi::TWC, 2);
            w(m, M, SPI0 + spi::TXCTL, 0x1001d);
            w(m, M, SPI0 + spi::CTL, 0x20_2592);
            w(m, M, SPI0 + spi::CTL, 0x20_2593);
        }),
        Box::new(|m, log| step(m, log, "header sent")),
        Box::new(|m, _| {
            // the program is done: the slave reads by registers from here
            w(m, S, dma::reg(9, dma::STAT), 1);
            w(m, S, dma::reg(9, dma::CFG), 0);
            w(m, S, SPI2 + spi::RXCTL, 1);
        }),
        Box::new(|m, log| step(m, log, "slave reads by registers")),
        Box::new(|m, _| {
            w(m, M, SPI0 + spi::CTL, 0x20_2592);
            w(m, M, dma::reg(4, dma::STAT), 1);
            w(m, M, dma::reg(4, dma::CFG), 0);
            words(m, M, DESC, &[REQ + 8, 0x0013_0221, 5, 4]);
            w(m, M, dma::reg(4, dma::DSCPTR_CUR), DESC);
            w(m, M, dma::reg(4, dma::CFG), 0x3_5021);
            w(m, M, SPI0 + spi::TWC, 5);
            w(m, M, SPI0 + spi::TXCTL, 0x1001d);
            w(m, M, SPI0 + spi::CTL, 0x20_2593);
        }),
        Box::new(|m, _| run_ns(m, 300)),
    ];
    for _ in 0..6 {
        steps.push(Box::new(|m, log| step(m, log, "payload")));
        steps.push(Box::new(|m, _| {
            while r(m, S, SPI2 + spi::STAT) & spi::STAT_RFE == 0 {
                r(m, S, SPI2 + spi::RFIFO);
            }
        }));
    }
    restores_continue_identically("flow-controlled receive", slave_rdy_pair, &steps);
}
