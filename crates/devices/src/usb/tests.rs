//! Controller tests. The firmware sides are written from the HRM's bit names and a description of
//! what the firmware was observed to do, not from its code.

use super::*;
use crate::sec::{self, Sec, SCTL_SEN_IEN};
use crate::testutil::*;
use bus::SystemBus;
use cpu_api::Bus;

fn w8(b: &mut SystemBus, off: u32, v: u8) {
    b.write(BASE + off, Width::B1, u64::from(v)).expect("write");
}
fn w16(b: &mut SystemBus, off: u32, v: u16) {
    b.write(BASE + off, Width::B2, u64::from(v)).expect("write");
}
fn uw32(b: &mut SystemBus, off: u32, v: u32) {
    w32(b, BASE + off, v);
}
fn r8(b: &mut SystemBus, off: u32) -> u8 {
    b.read(BASE + off, Width::B1).expect("read") as u8
}
fn r16(b: &mut SystemBus, off: u32) -> u16 {
    b.read(BASE + off, Width::B2).expect("read") as u16
}
fn ur32(b: &mut SystemBus, off: u32) -> u32 {
    r32(b, BASE + off)
}

/// A bus with the SEC (sources 77 and 78 enabled, the controller as their retire listener) and
/// the controller, optionally with a host peer.
fn setup(peer: Option<Box<dyn HostPeer>>) -> (SystemBus, Log, DeviceId) {
    let (mut b, log) = bus();
    let mut s = Sec::new();
    // ids are handed out in order: the SEC is 0, the controller 1
    s.add_retire_listener(SID_STAT, DeviceId(1));
    s.add_retire_listener(SID_DATA, DeviceId(1));
    let sec = add(&mut b, s);
    let mut u = Usb::new(sec);
    if let Some(p) = peer {
        u = u.with_peer(p);
    }
    let usb = add(&mut b, u);
    assert_eq!(usb, DeviceId(1));
    w32(&mut b, sec::CCTL0, 1);
    w32(&mut b, sec::GCTL, 1);
    w32(&mut b, sec::SCTL0 + 8 * SID_STAT, SCTL_SEN_IEN);
    w32(&mut b, sec::SCTL0 + 8 * SID_DATA, SCTL_SEN_IEN);
    log.borrow_mut().clear();
    (b, log, usb)
}

fn raised(log: &Log, sid: u32) -> bool {
    let want = format!("sec raise {sid:x}");
    model_lines(log).contains(&want)
}

/// The device-mode bring-up: PHY on, pull-up off, high speed allowed, common interrupts for
/// suspend, resume and reset only, endpoint interrupts masked, then the pull-up on.
fn firmware_init(b: &mut SystemBus) {
    // observed: the OS's USB device init (0x8c060244) and the bootloader's update path both
    // enable the PHY first, set HSEN with SOFTCONN clear, program IEN with SUSPEND|RESUME|RSTBABBLE
    // and zero INTRTXE/INTRRXE before the endpoints are set up, and set SOFTCONN last.
    w8(b, PHY_CTL, PHY_CTL_EN);
    let p = r8(b, POWER);
    w8(b, POWER, (p & !POWER_SOFTCONN) | POWER_HSEN);
    w8(b, IEN, IRQ_SUSPEND | IRQ_RESUME | IRQ_RSTBABBLE);
    w16(b, INTRTXE, 0);
    w16(b, INTRRXE, 0);
    let p = r8(b, POWER);
    w8(b, POWER, p | POWER_SOFTCONN);
}

/// Table A-77 reset values of what the firmware reads back.
#[test]
fn reset_values() {
    let (mut b, _log, _) = setup(None);
    assert_eq!(r8(&mut b, POWER), POWER_HSEN);
    assert_eq!(r16(&mut b, INTRTXE), 0x0fff);
    assert_eq!(r16(&mut b, INTRRXE), 0x0ffe);
    assert_eq!(r8(&mut b, IEN), 0);
    assert_eq!(r8(&mut b, DEV_CTL), 0);
    assert_eq!(r8(&mut b, 0x78), 0xcc, "EPINFO");
    assert_eq!(r8(&mut b, 0x79), 0x8c, "RAMINFO");
    assert_eq!(ur32(&mut b, 0x7c), 0x0072_7780, "HS/FS/LS_EOF1, SOFT_RST");
    assert_eq!(r8(&mut b, EP_BASE + 0xf), 0x1e, "EP0 CFGDATA");
    // multipoint registers and holes are not modelled: the backing store
    w8(&mut b, 0x80, 0x5a);
    assert_eq!(r8(&mut b, 0x80), 0x5a);
}

#[test]
fn init_sequence_reads_back_and_raises_nothing() {
    let (mut b, log, _) = setup(None);
    firmware_init(&mut b);
    assert_eq!(r8(&mut b, PHY_CTL), PHY_CTL_EN);
    assert_eq!(r8(&mut b, POWER), POWER_HSEN | POWER_SOFTCONN);
    assert_eq!(r8(&mut b, IEN), 0x07);
    assert_eq!(r16(&mut b, INTRTXE), 0);
    assert_eq!(r16(&mut b, INTRRXE), 0);
    assert_eq!(r8(&mut b, DEV_CTL) & 0x18, 0, "no VBUS, no cable");
    run_events(&mut b, 1_000_000);
    assert!(model_lines(&log).is_empty());
}

/// VBUS above session-valid starts a B-device session; dropping it ends the session with a
/// disconnect interrupt (HRM p. 1263).
#[test]
fn vbus_session_and_disconnect() {
    let (mut b, log, usb) = setup(None);
    firmware_init(&mut b);
    w8(&mut b, IEN, 0xff);
    b.fire(usb, input_vbus(3));
    let dc = r8(&mut b, DEV_CTL);
    assert_eq!(dc & 0x18, 0x18, "VBUS above VBUS-valid");
    assert_eq!(
        dc & (DEV_CTL_SESSION | 0x80),
        DEV_CTL_SESSION | 0x80,
        "B-device session"
    );
    assert_eq!(r8(&mut b, DEV_CTL) & 0x04, 0, "never host mode");
    assert!(model_lines(&log).is_empty());
    b.fire(usb, input_vbus(1));
    assert!(raised(&log, SID_STAT));
    assert_eq!(r8(&mut b, IRQ), IRQ_DISCON);
    assert_eq!(r8(&mut b, IRQ), 0, "read to clear");
    assert_eq!(r8(&mut b, DEV_CTL) & DEV_CTL_SESSION, 0);
    // writing SESSION = 1 sets SOFTCONN (Table 28-83)
    w8(&mut b, POWER, POWER_HSEN);
    w8(&mut b, DEV_CTL, DEV_CTL_SESSION);
    assert_ne!(r8(&mut b, POWER) & POWER_SOFTCONN, 0);
}

/// Scripted inputs also arrive as notifications from a test or board device.
#[test]
fn cable_input_by_notification() {
    struct Plug(DeviceId);
    impl Device for Plug {
        fn name(&self) -> &str {
            "plug"
        }
        fn claims(&self) -> Vec<Range> {
            Vec::new()
        }
        fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
            ctx.notify(self.0, input_cable(token != 0));
        }
        fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (mut b, _log, usb) = setup(None);
    let plug = add(&mut b, Plug(usb));
    b.fire(plug, 1);
    assert_eq!(r8(&mut b, DEV_CTL) & 0x19, 0x19);
    b.fire(plug, 0);
    assert_eq!(r8(&mut b, DEV_CTL) & 0x19, 0);
}

/// `INTRTX`, `INTRRX`, `IRQ` clear the bytes a read covers, and only those.
#[test]
fn read_to_clear_by_byte() {
    let (mut b, _log, usb) = setup(None);
    b.fire(usb, input_vbus(3));
    b.fire(usb, input_vbus(0));
    // a 32-bit read at 0x08 covers INTRRXE and IRQ/IEN
    let v = ur32(&mut b, 0x08);
    assert_eq!(v, 0x0000_0ffe | (u32::from(IRQ_DISCON) << 16));
    assert_eq!(r8(&mut b, IRQ), 0);
    // writes to the read-only status registers do nothing
    w8(&mut b, IRQ, 0xff);
    assert_eq!(r8(&mut b, IRQ), 0);
    w16(&mut b, INTRTX, 0xffff);
    assert_eq!(r16(&mut b, INTRTX), 0);
}

/// The interrupt is a level: while an enabled bit stays set, a retire raises it again.
#[test]
fn stat_is_a_level_reraised_after_retire() {
    let (mut b, log, usb) = setup(None);
    w8(&mut b, IEN, IRQ_DISCON);
    b.fire(usb, input_vbus(3));
    b.fire(usb, input_vbus(0));
    assert!(raised(&log, SID_STAT));
    // the ISR acknowledges at the SEC without reading IRQ: still high
    assert_eq!(r32(&mut b, sec::CEC_SID), SID_STAT);
    w32(&mut b, sec::END, SID_STAT);
    assert!(raised(&log, SID_STAT));
    // reading IRQ drops the level; the next retire raises nothing
    assert_eq!(r32(&mut b, sec::CEC_SID), SID_STAT);
    assert_eq!(r8(&mut b, IRQ), IRQ_DISCON);
    w32(&mut b, sec::END, SID_STAT);
    assert!(!raised(&log, SID_STAT));
}

/// `SOFT_RST` resets the controller registers and self-clears; `PHY_CTL`, `VBUS_CTL` and the
/// inputs stay. `Device::reset` resets everything but the inputs.
#[test]
fn soft_reset_and_device_reset() {
    let (mut b, _log, usb) = setup(None);
    firmware_init(&mut b);
    b.fire(usb, input_vbus(3));
    w8(&mut b, FADDR, 9);
    w8(&mut b, INDEX, 3);
    w8(&mut b, VBUS_CTL, 0x05);
    w8(&mut b, SOFT_RST, 0x03);
    assert_eq!(r8(&mut b, SOFT_RST), 0, "self-clearing");
    assert_eq!(r8(&mut b, FADDR), 0);
    assert_eq!(r8(&mut b, INDEX), 0);
    assert_eq!(r8(&mut b, POWER), POWER_HSEN);
    assert_eq!(r8(&mut b, IEN), 0);
    assert_eq!(
        r8(&mut b, PHY_CTL),
        PHY_CTL_EN,
        "assumed: the PHY is outside the reset"
    );
    assert_eq!(r8(&mut b, VBUS_CTL), 0x05);
    assert_eq!(r8(&mut b, DEV_CTL) & 0x19, 0x19, "the session follows VBUS");
    b.reset_devices();
    assert_eq!(r8(&mut b, PHY_CTL), 0);
    assert_eq!(r8(&mut b, VBUS_CTL), 0);
    assert_eq!(r8(&mut b, DEV_CTL) & 0x19, 0x19, "the cable is still in");
}

// ---- a scripted host, EP0 and the other endpoints ------------------------------------------

use std::cell::RefCell;
use std::rc::Rc;

type Transcript = Rc<RefCell<Vec<String>>>;

const GET_DESCRIPTOR_DEVICE: [u8; 8] = [0x80, 6, 0, 1, 0, 0, 64, 0];
const SET_ADDRESS_5: [u8; 8] = [0x00, 5, 5, 0, 0, 0, 0, 0];
const SET_CONFIGURATION_1: [u8; 8] = [0x00, 9, 1, 0, 0, 0, 0, 0];
/// A made-up device descriptor (this test's own values).
const DESCRIPTOR: [u8; 18] = [
    18, 1, 0x00, 0x02, 0, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0x01, 0x00, 1, 2, 3, 1,
];
const RETRY_NS: u64 = 5_000;

/// The host side of an enumeration: reset, GET_DESCRIPTOR (device) at address 0, SET_ADDRESS(5),
/// 2 ms of recovery (USB 2.0 §9.2.6.3), SET_CONFIGURATION(1) at address 5.
struct Enumerator {
    step: u8,
    addr: u8,
    /// End of the SET_ADDRESS recovery time; polls before it (kicks) are ignored.
    wake: u64,
    log: Transcript,
}

impl Enumerator {
    fn say(&self, s: String) {
        self.log.borrow_mut().push(s);
    }
    /// One control transfer stage; `true` when it is done.
    fn setup(&mut self, port: &mut dyn HostPort, pkt: [u8; 8]) -> bool {
        let h = port.setup(self.addr, pkt);
        self.say(format!("setup {:02x} @{}: {h:?}", pkt[1], self.addr));
        h == Handshake::Ack
    }
}

impl HostPeer for Enumerator {
    fn name(&self) -> &str {
        "enumerator"
    }
    fn poll(&mut self, port: &mut dyn HostPort) -> Option<u64> {
        loop {
            match self.step {
                0 => {
                    if !port.device_attached() {
                        return None;
                    }
                    port.bus_reset(true);
                    self.say("reset".into());
                    self.step = 1;
                    return Some(RETRY_NS);
                }
                1 | 4 | 7 => {
                    let pkt = match self.step {
                        1 => GET_DESCRIPTOR_DEVICE,
                        4 => SET_ADDRESS_5,
                        _ => SET_CONFIGURATION_1,
                    };
                    if !self.setup(port, pkt) {
                        return None;
                    }
                    self.step += 1;
                    return Some(RETRY_NS);
                }
                2 => match port.in_token(self.addr, 0) {
                    InResponse::Data(d) => {
                        self.say(format!("in {} bytes", d.len()));
                        assert_eq!(d, DESCRIPTOR);
                        self.step = 3;
                    }
                    InResponse::Nak => return Some(RETRY_NS),
                    r => panic!("data stage: {r:?}"),
                },
                3 => match port.out_token(self.addr, 0, &[]) {
                    Handshake::Ack => {
                        self.say("status out".into());
                        self.step = 4;
                    }
                    Handshake::Nak => return Some(RETRY_NS),
                    h => panic!("status stage: {h:?}"),
                },
                5 | 8 => match port.in_token(self.addr, 0) {
                    InResponse::Data(d) if d.is_empty() => {
                        self.say("status in".into());
                        self.step += 1;
                        if self.step == 6 {
                            self.wake = port.now_ns() + 2_000_000;
                        }
                    }
                    InResponse::Nak => return Some(RETRY_NS),
                    r => panic!("status stage: {r:?}"),
                },
                6 => {
                    if port.now_ns() < self.wake {
                        return Some(self.wake - port.now_ns());
                    }
                    self.addr = 5;
                    self.step = 7;
                }
                _ => return None,
            }
        }
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(self.step)?;
        w.put_u8(self.addr)?;
        w.put_u64(self.wake)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.step = r.get_u8()?;
        self.addr = r.get_u8()?;
        self.wake = r.get_u64()?;
        Ok(())
    }
}

/// The firmware side of EP0, written from the CSR0 bit names (Table 28-28): what a device stack
/// does on each EP0 interrupt.
#[derive(Clone, Default)]
struct Ep0Firmware {
    pending_addr: Option<u8>,
    config: u8,
    resets: u32,
}

impl Ep0Firmware {
    fn service(&mut self, b: &mut SystemBus) {
        if r8(b, IRQ) & IRQ_RSTBABBLE != 0 {
            self.resets += 1;
        }
        if r16(b, INTRTX) & 1 == 0 {
            return;
        }
        w8(b, INDEX, 0);
        let csr = r16(b, EPI_CSR);
        if csr & CSR0_SENTSTALL != 0 {
            w16(b, EPI_CSR, 0);
        }
        if csr & CSR0_SETUPEND != 0 {
            w16(b, EPI_CSR, CSR0_SSETUPEND);
        }
        if csr & CSR0_RXPKTRDY == 0 {
            // the end of a status stage
            if let Some(a) = self.pending_addr.take() {
                w8(b, FADDR, a);
            }
            return;
        }
        assert_eq!(r16(b, EPI_CNT), 8);
        let lo = r32(b, BASE + FIFO0);
        let hi = r32(b, BASE + FIFO0);
        let req = [lo.to_le_bytes(), hi.to_le_bytes()].concat();
        assert_eq!(r16(b, EPI_CNT), 0, "unloaded");
        match (req[0], req[1]) {
            (0x80, 6) => {
                w16(b, EPI_CSR, CSR0_SPKTRDY);
                for &d in &DESCRIPTOR {
                    w8(b, FIFO0, d);
                }
                w16(b, EPI_CSR, CSR0_TXPKTRDY | CSR0_DATAEND);
            }
            (0x00, 5) => {
                self.pending_addr = Some(req[2]);
                w16(b, EPI_CSR, CSR0_SPKTRDY | CSR0_DATAEND);
            }
            (0x00, 9) => {
                self.config = req[2];
                w16(b, EPI_CSR, CSR0_SPKTRDY | CSR0_DATAEND);
            }
            _ => w16(b, EPI_CSR, CSR0_SPKTRDY | CSR0_SENDSTALL),
        }
    }
}

fn run_firmware(b: &mut SystemBus, fw: &mut Ep0Firmware, until_ns: u64) {
    let mut t = b.timeline_mut().now();
    while t < until_ns {
        t += 1_000;
        run_events(b, t);
        fw.service(b);
    }
}

fn enumerating_bus() -> (SystemBus, Log, DeviceId, Transcript) {
    let tr: Transcript = Rc::default();
    let peer = Enumerator {
        step: 0,
        addr: 0,
        wake: 0,
        log: tr.clone(),
    };
    let (mut b, log, usb) = setup(Some(Box::new(peer)));
    firmware_init(&mut b);
    w16(&mut b, INTRTXE, 1);
    (b, log, usb, tr)
}

#[test]
fn scripted_enumeration() {
    let (mut b, log, usb, tr) = enumerating_bus();
    run_firmware(&mut b, &mut Ep0Firmware::default(), 100_000);
    assert!(tr.borrow().is_empty(), "no cable: the host sees nothing");
    b.fire(usb, input_cable(true));
    let mut fw = Ep0Firmware::default();
    run_firmware(&mut b, &mut fw, 5_000_000);
    assert_eq!(
        *tr.borrow(),
        [
            "reset",
            "setup 06 @0: Ack",
            "in 18 bytes",
            "status out",
            "setup 05 @0: Ack",
            "status in",
            "setup 09 @5: Ack",
            "status in",
        ]
    );
    assert_eq!(fw.resets, 1);
    assert_eq!(fw.config, 1);
    assert_eq!(r8(&mut b, FADDR), 5);
    assert_ne!(
        r8(&mut b, POWER) & POWER_HSMODE,
        0,
        "HSEN and a high-speed host"
    );
    assert!(raised(&log, SID_STAT));
}

/// A host made of one closure, polled on every kick; for the short bus-level tests.
struct FnPeer<F: FnMut(&mut dyn HostPort) -> Option<u64>>(F);

impl<F: FnMut(&mut dyn HostPort) -> Option<u64>> HostPeer for FnPeer<F> {
    fn name(&self) -> &str {
        "fn-peer"
    }
    fn poll(&mut self, port: &mut dyn HostPort) -> Option<u64> {
        (self.0)(port)
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// A peer that runs `f` once on the first poll that finds the device attached.
fn once(f: impl FnMut(&mut dyn HostPort) + 'static) -> Box<dyn HostPeer> {
    let mut f = Some(f);
    Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if port.device_attached() {
            if let Some(mut g) = f.take() {
                g(port);
            }
        }
        None
    }))
}

/// A bus reset clears the address, `INDEX`, the FIFOs and CSRs, re-enables the endpoint
/// interrupts and raises `RSTBABBLE`; `IEN` and `VBUS_CTL` stay (HRM pp. 1270-1271).
#[test]
fn bus_reset_in_peripheral_mode() {
    let go = Rc::new(RefCell::new(false));
    let g = go.clone();
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if *g.borrow() {
            *g.borrow_mut() = false;
            port.bus_reset(false);
        }
        None
    }));
    let (mut b, _log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    b.fire(usb, input_cable(true));
    w8(&mut b, FADDR, 7);
    w8(&mut b, INDEX, 2);
    w16(&mut b, EPI_TXMAXP, 64);
    w8(&mut b, FIFO0 + 8, 0xaa);
    w8(&mut b, VBUS_CTL, 0x04);
    assert_ne!(r16(&mut b, EP_BASE + 0x22) & TXCSR_NEFIFO, 0);
    *go.borrow_mut() = true;
    w8(&mut b, IEN, 0x07); // any write kicks the host
    run_events(&mut b, 10_000);
    assert_eq!(r8(&mut b, FADDR), 0);
    assert_eq!(r8(&mut b, INDEX), 0);
    assert_eq!(r16(&mut b, EP_BASE + 0x22), 0, "flushed");
    assert_eq!(r16(&mut b, EP_BASE + 0x20), 64, "MAXP is not a CSR");
    assert_eq!(r16(&mut b, INTRTXE), 0x0fff);
    assert_eq!(r16(&mut b, INTRRXE), 0x0ffe);
    assert_eq!(r8(&mut b, IEN), 0x07);
    assert_eq!(r8(&mut b, VBUS_CTL), 0x04);
    assert_eq!(r8(&mut b, IRQ), IRQ_RSTBABBLE);
    assert_eq!(r8(&mut b, POWER) & POWER_HSMODE, 0, "full speed");
}

/// The host sees nothing until cable, session, PHY and pull-up are all there; then only the
/// device's own address answers.
#[test]
fn tokens_need_attach_and_address() {
    let seen: Transcript = Rc::default();
    let s = seen.clone();
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        let h = port.setup(0, SET_ADDRESS_5);
        let other = port.setup(3, SET_ADDRESS_5);
        s.borrow_mut()
            .push(format!("{} {h:?} {other:?}", port.device_attached()));
        None
    }));
    let (mut b, _log, usb) = setup(Some(peer));
    b.fire(usb, input_cable(true)); // PHY off, no pull-up
    run_events(&mut b, 10_000);
    w8(&mut b, PHY_CTL, PHY_CTL_EN | 0x10); // DIS set
    run_events(&mut b, 20_000);
    w8(&mut b, PHY_CTL, PHY_CTL_EN);
    run_events(&mut b, 30_000);
    w8(&mut b, POWER, POWER_HSEN | POWER_SOFTCONN);
    run_events(&mut b, 40_000);
    assert_eq!(
        *seen.borrow(),
        [
            "false NoResponse NoResponse",
            "false NoResponse NoResponse",
            "false NoResponse NoResponse",
            "true Ack NoResponse",
        ]
    );
}

/// A SETUP before the last transfer ended sets `SETUPEND` and drops the loaded packet;
/// `SENDSTALL` answers the next data token with a STALL and sets `SENTSTALL` (Table 28-28).
#[test]
fn ep0_setupend_and_stall() {
    let tr: Transcript = Rc::default();
    let t = tr.clone();
    let mut step = 0;
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if !port.device_attached() {
            return None;
        }
        step += 1;
        let r = match step {
            1 => format!("{:?}", port.setup(0, GET_DESCRIPTOR_DEVICE)),
            2 => format!("{:?}", port.setup(0, SET_CONFIGURATION_1)),
            _ => format!("{:?}", port.in_token(0, 0)),
        };
        t.borrow_mut().push(r);
        None
    }));
    let (mut b, _log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    w8(&mut b, INDEX, 0);
    w16(&mut b, EPI_CSR, CSR0_SPKTRDY);
    w8(&mut b, FIFO0, 0x12);
    run_events(&mut b, 20_000);
    let csr = r16(&mut b, EPI_CSR);
    assert_eq!(
        csr & (CSR0_SETUPEND | CSR0_RXPKTRDY),
        CSR0_SETUPEND | CSR0_RXPKTRDY
    );
    w16(
        &mut b,
        EPI_CSR,
        CSR0_SSETUPEND | CSR0_SPKTRDY | CSR0_SENDSTALL,
    );
    assert_eq!(r16(&mut b, EPI_CSR), CSR0_SENDSTALL);
    run_events(&mut b, 30_000);
    assert_eq!(r16(&mut b, EPI_CSR), CSR0_SENTSTALL);
    w16(&mut b, EPI_CSR, 0);
    assert_eq!(r16(&mut b, EPI_CSR), 0, "SENTSTALL is write-0-to-clear");
    assert_eq!(*tr.borrow(), ["Ack", "Ack", "Stall"]);
}

/// A bulk IN endpoint (EP2) and a bulk OUT endpoint (EP1): `TXPKTRDY`/`NEFIFO`, the endpoint
/// interrupts, `RXCNT` counting down as the FIFO is unloaded, NAK while the packet is unread
/// (Tables 28-45, 28-50).
#[test]
fn bulk_in_and_out_endpoints() {
    let tr: Transcript = Rc::default();
    let t = tr.clone();
    let mut step = 0;
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if !port.device_attached() {
            return None;
        }
        step += 1;
        let r = match step {
            1 => format!("{:?}", port.out_token(0, 1, &[1, 2, 3, 4, 5])),
            2 => format!("{:?}", port.out_token(0, 1, &[6])),
            _ => format!("{:?}", port.in_token(0, 2)),
        };
        t.borrow_mut().push(r);
        None
    }));
    let (mut b, log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    w16(&mut b, INTRTXE, 1 << 2);
    w16(&mut b, INTRRXE, 1 << 1);
    w8(&mut b, INDEX, 1);
    w16(&mut b, EPI_RXMAXP, 64);
    w8(&mut b, INDEX, 2);
    w16(&mut b, EPI_TXMAXP, 64);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    assert!(raised(&log, SID_STAT));
    assert_eq!(r16(&mut b, INTRRX), 1 << 1);
    w16(&mut b, EPI_CSR, 0); // a write kicks the host: the second OUT finds the FIFO full
    run_events(&mut b, 20_000);
    w8(&mut b, INDEX, 1);
    assert_eq!(r16(&mut b, EPI_RXCSR) & 3, 3, "RXPKTRDY and FIFOFULL");
    assert_eq!(r16(&mut b, EPI_CNT), 5);
    assert_eq!(r16(&mut b, FIFO0 + 4), 0x0201);
    assert_eq!(r16(&mut b, EPI_CNT), 3);
    w16(&mut b, EPI_RXCSR, 0);
    assert_eq!(r16(&mut b, EPI_CNT), 0, "the packet is released");
    // EP2: load and send
    w8(&mut b, INDEX, 2);
    uw32(&mut b, FIFO0 + 8, 0x0403_0201);
    assert_eq!(r16(&mut b, EPI_CSR), TXCSR_NEFIFO);
    w16(&mut b, EPI_CSR, TXCSR_TXPKTRDY);
    run_events(&mut b, 30_000);
    assert_eq!(r16(&mut b, EPI_CSR), 0);
    assert_eq!(r16(&mut b, INTRTX), 1 << 2);
    assert_eq!(*tr.borrow(), ["Ack", "Nak", "Data([1, 2, 3, 4])"]);
}

/// Suspend and SOF from the host; reading `IRQ` clears `POWER.SUSPEND` (Table 28-83).
#[test]
fn suspend_and_sof() {
    let peer = once(|port: &mut dyn HostPort| {
        port.sof(0x7ff + 3);
        port.suspend();
    });
    let (mut b, _log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    assert_eq!(r16(&mut b, FRAME), 0x002, "11 bits");
    assert_ne!(r8(&mut b, POWER) & POWER_SUSPEND, 0);
    assert_eq!(r8(&mut b, IRQ), IRQ_SOF | IRQ_SUSPEND);
    assert_eq!(r8(&mut b, POWER) & POWER_SUSPEND, 0);
}

// ---- DMA, the firmware's poll loops, snapshots ---------------------------------------------

const RAM: u32 = 0x1180_0000;

fn dma_ctl(ch: u32) -> u32 {
    DMA0_CTL + 0x10 * ch
}

fn start_dma(b: &mut SystemBus, ch: u32, ctl: u16, addr: u32, cnt: u32) {
    uw32(b, dma_ctl(ch) + 4, addr);
    uw32(b, dma_ctl(ch) + 8, cnt);
    w16(b, dma_ctl(ch), ctl | DMA_CTL_EN);
}

/// A host that sends one OUT packet to EP1 when attached and then takes every IN packet EP3
/// offers, NAK-retrying.
fn bulk_host(mut out: Option<Vec<u8>>, tr: Transcript) -> Box<dyn HostPeer> {
    Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if !port.device_attached() {
            return None;
        }
        if let Some(d) = out.take() {
            tr.borrow_mut()
                .push(format!("out {:?}", port.out_token(0, 1, &d)));
        }
        match port.in_token(0, 3) {
            InResponse::Data(d) => tr.borrow_mut().push(format!("in {d:?}")),
            InResponse::Nak => {}
            r => panic!("{r:?}"),
        }
        Some(RETRY_NS)
    }))
}

/// After setting `CSR0.FLUSHFIFO` the firmware waits for `TXPKTRDY` to read 0. FLUSHFIFO clears it
/// at once (Table 28-28), so the loop ends on its first read.
#[test]
fn ep0_flush_poll_terminates() {
    let (mut b, _log, _) = setup(None);
    w8(&mut b, FIFO0, 1);
    w16(&mut b, EP_BASE + 2, CSR0_TXPKTRDY);
    assert_ne!(r16(&mut b, EP_BASE + 2) & CSR0_TXPKTRDY, 0);
    // observed: the OS's routine at 0x8c0603a0 sets bit 8 of USB0_EP0_CSR0 (16-bit, flat address)
    // and then polls bit 1 until it is clear.
    let c = r16(&mut b, EP_BASE + 2);
    w16(&mut b, EP_BASE + 2, c | CSR0_FLUSHFIFO);
    let mut reads = 0;
    while r16(&mut b, EP_BASE + 2) & CSR0_TXPKTRDY != 0 {
        reads += 1;
        assert!(reads < 100, "the EP0 flush poll does not terminate");
    }
    assert_eq!(reads, 0);
    assert_eq!(
        r16(&mut b, EP_BASE + 2) & CSR0_FLUSHFIFO,
        0,
        "self-clearing"
    );
}

/// The DMA service loops while its channel's `DMA_IRQ` bit is 0, then reads the channel's `CTL`. A
/// finished channel with `IE` sets its bit and raises SID 78 (Table 28-17, p. 1311); the read
/// clears it. The loop is run here with time moving between reads, as the core would, and must end
/// well inside its bound.
#[test]
fn dma_irq_wait_terminates() {
    let (mut b, log, _) = setup(None);
    b.load(RAM, &(0..16).collect::<Vec<u8>>()).unwrap();
    w8(&mut b, INDEX, 5);
    w16(&mut b, EPI_TXMAXP, 64);
    w8(&mut b, TXFIFOSZ, 3); // 64 bytes
    start_dma(&mut b, 2, DMA_CTL_DIR | DMA_CTL_IE | (5 << 4), RAM, 16);
    // observed: the OS's routines at 0x8c05ff4c and 0x8c07003c loop while the channel's
    // USB0_DMA_IRQ bit is 0, then read the channel's CTL.
    let mut reads = 0;
    let irq = loop {
        let v = ur32(&mut b, DMA_IRQ);
        reads += 1;
        if v & (1 << 2) != 0 {
            break v;
        }
        assert!(reads < 1000, "the DMA_IRQ poll did not terminate");
        let now = b.timeline_mut().now();
        run_events(&mut b, now + 100);
    };
    assert_eq!(irq, 1 << 2);
    assert!(reads > 1, "the bit is not set before the channel has run");
    assert!(raised(&log, SID_DATA));
    assert_ne!(r16(&mut b, dma_ctl(2)) & DMA_CTL_DIR, 0);
    assert_eq!(r16(&mut b, dma_ctl(2)) & DMA_CTL_EN, 0);
    assert_eq!(ur32(&mut b, dma_ctl(2) + 4), RAM + 16);
    assert_eq!(ur32(&mut b, dma_ctl(2) + 8), 0);
    assert_eq!(
        r16(&mut b, EPI_CSR),
        TXCSR_NEFIFO,
        "16 bytes in the EP5 FIFO"
    );
    assert_eq!(ur32(&mut b, DMA_IRQ), 0, "read to clear");
    // without IE the channel finishes silently
    start_dma(&mut b, 1, DMA_CTL_DIR | (5 << 4), RAM, 4);
    run_events(&mut b, 200_000);
    assert_eq!(r16(&mut b, dma_ctl(1)) & DMA_CTL_EN, 0);
    assert_eq!(ur32(&mut b, DMA_IRQ), 0);
}

/// The bootloader's receive path: an OUT packet arrives, a mode-0 Rx channel is started for
/// `RXCNT` bytes and `EN` is polled until it clears.
#[test]
fn rx_dma_mode0_en_poll_terminates() {
    let tr: Transcript = Rc::default();
    let pkt: Vec<u8> = (0x40..0x60).collect();
    let (mut b, _log, usb) = setup(Some(bulk_host(Some(pkt.clone()), tr.clone())));
    firmware_init(&mut b);
    w8(&mut b, INDEX, 1);
    w16(&mut b, EPI_RXMAXP, 64);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    assert_eq!(tr.borrow()[0], "out Ack");
    let n = u32::from(r16(&mut b, EPI_CNT));
    assert_eq!(n, 32);
    start_dma(&mut b, 0, 1 << 4, RAM + 0x100, n);
    // observed: the bootloader's USB receive polls USB0_DMA0_CTL bit 0 until it clears.
    let mut t = b.timeline_mut().now();
    let mut polls = 0;
    while r16(&mut b, dma_ctl(0)) & DMA_CTL_EN != 0 {
        polls += 1;
        assert!(polls < 1_000, "the EN poll does not terminate");
        t += 1_000;
        run_events(&mut b, t);
    }
    assert!(polls > 0, "the step takes time");
    assert_eq!(b.memory(RAM + 0x100, 32).unwrap(), &pkt[..]);
    assert_eq!(r16(&mut b, EPI_CNT), 0);
    assert_eq!(
        r16(&mut b, EPI_RXCSR) & RXCSR_RXPKTRDY,
        RXCSR_RXPKTRDY,
        "the firmware clears it"
    );
}

/// Tx mode 1 with `AUTOSET`: the channel loads one max-size packet at a time, each sets
/// `TXPKTRDY` by itself and the channel waits for it to go out; the short last packet is the
/// firmware's to send (Table 28-8, pp. 1294-1296).
#[test]
fn tx_dma_mode1_autoset() {
    let tr: Transcript = Rc::default();
    let (mut b, _log, usb) = setup(Some(bulk_host(None, tr.clone())));
    firmware_init(&mut b);
    b.load(RAM, &(1..=20).collect::<Vec<u8>>()).unwrap();
    w8(&mut b, INDEX, 3);
    w16(&mut b, EPI_TXMAXP, 8);
    w8(&mut b, TXFIFOSZ, 0); // 8 bytes
    w16(
        &mut b,
        EPI_CSR,
        TXCSR_AUTOSET | TXCSR_DMAREQEN | TXCSR_DMAREQMODE,
    );
    b.fire(usb, input_cable(true));
    start_dma(
        &mut b,
        4,
        DMA_CTL_DIR | DMA_CTL_MODE | DMA_CTL_IE | (3 << 4),
        RAM,
        20,
    );
    run_events(&mut b, 200_000);
    assert_eq!(r16(&mut b, dma_ctl(4)) & DMA_CTL_EN, 0);
    assert_eq!(ur32(&mut b, DMA_IRQ), 1 << 4);
    assert_eq!(
        r16(&mut b, INTRTX),
        0,
        "no endpoint interrupt with DMAREQEN|DMAREQMODE"
    );
    let c = r16(&mut b, EPI_CSR);
    w16(&mut b, EPI_CSR, c | TXCSR_TXPKTRDY);
    run_events(&mut b, 300_000);
    assert_eq!(
        *tr.borrow(),
        [
            "in [1, 2, 3, 4, 5, 6, 7, 8]",
            "in [9, 10, 11, 12, 13, 14, 15, 16]",
            "in [17, 18, 19, 20]",
        ]
    );
}

/// An address the bus cannot reach, or an endpoint past the last, ends the channel with `ERR`.
#[test]
fn dma_errors() {
    let (mut b, log, _) = setup(None);
    start_dma(
        &mut b,
        0,
        DMA_CTL_DIR | DMA_CTL_IE | (1 << 4),
        0x3000_0000,
        4,
    );
    start_dma(&mut b, 1, DMA_CTL_DIR | DMA_CTL_IE | (13 << 4), RAM, 4);
    run_events(&mut b, 100_000);
    for ch in 0..2 {
        assert_eq!(
            r16(&mut b, dma_ctl(ch)) & (DMA_CTL_ERR | DMA_CTL_EN),
            DMA_CTL_ERR
        );
    }
    assert_eq!(ur32(&mut b, DMA_IRQ), 3);
    let lines = model_lines(&log);
    assert!(
        lines.contains(&"usb dma0 bus error".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"usb dma1 bus error".to_string()),
        "{lines:?}"
    );
}

/// Resume after suspend: `SUSPEND` clears and `IRQ.RESUME` is set.
#[test]
fn resume_after_suspend() {
    let peer = once(|port: &mut dyn HostPort| {
        port.suspend();
        port.resume();
    });
    let (mut b, _log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    assert_eq!(r8(&mut b, POWER) & POWER_SUSPEND, 0);
    assert_eq!(r8(&mut b, IRQ), IRQ_SUSPEND | IRQ_RESUME);
}

/// A snapshot in the middle of an enumeration (inside the 2 ms after SET_ADDRESS) restores into
/// a fresh machine that finishes it exactly as the original does.
#[test]
fn snapshot_mid_enumeration() {
    let (mut b, _log, usb, tr) = enumerating_bus();
    b.fire(usb, input_cable(true));
    let mut fw = Ep0Firmware::default();
    run_firmware(&mut b, &mut fw, 1_000_000);
    assert_eq!(tr.borrow().last().unwrap(), "status in");
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();

    let (mut b2, _log2, _, tr2) = enumerating_bus();
    b2.restore(&mut snap.as_slice()).unwrap();
    let mut fw2 = fw.clone();
    let before = tr.borrow().len();
    run_firmware(&mut b, &mut fw, 5_000_000);
    run_firmware(&mut b2, &mut fw2, 5_000_000);
    assert_eq!(tr.borrow()[before..], tr2.borrow()[..]);
    assert_eq!(*tr2.borrow(), ["setup 09 @5: Ack", "status in"]);
    for off in [FADDR, POWER, DEV_CTL, IEN, INTRTXE] {
        assert_eq!(r8(&mut b, off), r8(&mut b2, off), "offset {off:#x}");
    }
    assert_eq!(fw2.config, 1);
}

/// The cable is in before the firmware brings the controller up, and the firmware's bring-up
/// includes a `SOFT_RST`: the host still sees the device once the pull-up goes on.
#[test]
fn plugged_before_bring_up_with_soft_reset_attaches() {
    let seen: Transcript = Rc::default();
    let s = seen.clone();
    let peer = once(move |_port: &mut dyn HostPort| s.borrow_mut().push("attached".into()));
    let (mut b, _log, usb) = setup(Some(peer));
    b.fire(usb, input_cable(true));
    run_events(&mut b, 10_000);
    // observed (content run, master, 3089-3094 ms): SOFT_RST, PHY on, POWER read back and
    // rewritten, then the pull-up
    w8(&mut b, SOFT_RST, 3);
    let _ = r8(&mut b, PHY_CTL);
    w8(&mut b, PHY_CTL, PHY_CTL_EN);
    let p = r8(&mut b, POWER);
    w8(&mut b, POWER, p);
    run_events(&mut b, 20_000);
    let p = r8(&mut b, POWER);
    w8(&mut b, POWER, p | POWER_SOFTCONN);
    run_events(&mut b, 30_000);
    assert_eq!(r8(&mut b, DEV_CTL) & DEV_CTL_SESSION, DEV_CTL_SESSION);
    assert_eq!(*seen.borrow(), vec!["attached".to_string()]);
}

/// Fire what is due by `until_ns` with the clock already at `until_ns`, as the machine does at
/// a quantum's end: an event can arrive after its due time.
fn run_events_late(b: &mut SystemBus, until_ns: u64) {
    b.timeline_mut().set_now(until_ns);
    while let Some(ev) = b.timeline_mut().pop_due(until_ns) {
        b.fire(ev.device, ev.token);
    }
}

/// A peer poll that fires late (the machine fires due events at the quantum's end) still runs,
/// and later kicks still reach the peer. Found on the OS board: the poll after the firmware's
/// first bring-up write fired 9 us late, was dropped, and every later kick was swallowed.
#[test]
fn late_peer_poll_runs_and_later_kicks_reach_the_peer() {
    let seen: Transcript = Rc::default();
    let s = seen.clone();
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        s.borrow_mut().push(format!("{}", port.device_attached()));
        None
    }));
    let (mut b, _log, usb) = setup(Some(peer));
    b.fire(usb, input_cable(true));
    run_events_late(&mut b, 10_000);
    assert_eq!(
        *seen.borrow(),
        vec!["false".to_string()],
        "the cable's poll, late"
    );
    w8(&mut b, PHY_CTL, PHY_CTL_EN);
    run_events_late(&mut b, 20_000);
    w8(&mut b, POWER, POWER_SOFTCONN);
    run_events_late(&mut b, 30_000);
    assert_eq!(seen.borrow().last().map(String::as_str), Some("true"));
}

/// `tx_dma_mode1_autoset` with every event fired late, in 3 us quanta: the DMA steps still run
/// to the end and the host still takes every packet.
#[test]
fn tx_dma_with_late_events_completes() {
    let tr: Transcript = Rc::default();
    let (mut b, _log, usb) = setup(Some(bulk_host(None, tr.clone())));
    firmware_init(&mut b);
    b.load(RAM, &(1..=20).collect::<Vec<u8>>()).unwrap();
    w8(&mut b, INDEX, 3);
    w16(&mut b, EPI_TXMAXP, 8);
    w8(&mut b, TXFIFOSZ, 0);
    w16(
        &mut b,
        EPI_CSR,
        TXCSR_AUTOSET | TXCSR_DMAREQEN | TXCSR_DMAREQMODE,
    );
    b.fire(usb, input_cable(true));
    start_dma(
        &mut b,
        4,
        DMA_CTL_DIR | DMA_CTL_MODE | DMA_CTL_IE | (3 << 4),
        RAM,
        20,
    );
    let late = |b: &mut SystemBus, from: u64, to: u64| {
        for t in (from..=to).step_by(3_000) {
            run_events_late(b, t);
        }
    };
    late(&mut b, 3_000, 201_000);
    assert_eq!(r16(&mut b, dma_ctl(4)) & DMA_CTL_EN, 0, "the DMA finished");
    let c = r16(&mut b, EPI_CSR);
    w16(&mut b, EPI_CSR, c | TXCSR_TXPKTRDY);
    late(&mut b, 204_000, 300_000);
    assert_eq!(tr.borrow().len(), 3, "{:?}", tr.borrow());
}

/// Isochronous endpoints in peripheral mode (HRM Figures 28-18 and 28-19, p. 1277): no
/// handshake and no retry. An IN token with `TXPKTRDY` clear gets a zero-length packet and sets
/// `URUNERR` (Table 28-50); an OUT packet that finds the FIFO full is dropped and sets `ORUNERR`
/// (Table 28-45). `SENDSTALL` has no effect on an isochronous endpoint (Table 28-34).
#[test]
fn isochronous_in_and_out_endpoints() {
    let tr: Transcript = Rc::default();
    let t = tr.clone();
    let mut step = 0;
    let peer = Box::new(FnPeer(move |port: &mut dyn HostPort| {
        if !port.device_attached() {
            return None;
        }
        step += 1;
        let r = match step {
            1 => format!("{:?}", port.out_token(0, 1, &[1, 2, 3, 4, 5])),
            2 => format!("{:?}", port.out_token(0, 1, &[6])),
            _ => format!("{:?}", port.in_token(0, 2)),
        };
        t.borrow_mut().push(r);
        // the first two back to back, then one per firmware kick
        (step == 1).then_some(1_000)
    }));
    let (mut b, _log, usb) = setup(Some(peer));
    firmware_init(&mut b);
    w16(&mut b, INTRTXE, 1 << 2);
    w16(&mut b, INTRRXE, 1 << 1);
    w8(&mut b, INDEX, 1);
    w16(&mut b, EPI_RXMAXP, 368);
    w16(&mut b, EPI_RXCSR, RXCSR_ISO | RXCSR_SENDSTALL);
    w8(&mut b, INDEX, 2);
    w16(&mut b, EPI_TXMAXP, 368);
    w16(&mut b, EPI_CSR, TXCSR_ISO | TXCSR_MODE | TXCSR_SENDSTALL);
    b.fire(usb, input_cable(true));
    run_events(&mut b, 2_500);
    // steps 1 and 2 ran: the first packet is in, the second was dropped
    w8(&mut b, INDEX, 1);
    let rx = r16(&mut b, EPI_RXCSR);
    assert_eq!(rx & 1, 1, "RXPKTRDY");
    assert_ne!(rx & RXCSR_ORUNERR, 0, "ORUNERR");
    assert_eq!(rx & RXCSR_SENTSTALL, 0, "no STALL on an iso endpoint");
    assert_eq!(r16(&mut b, EPI_CNT), 5, "the first packet kept");
    assert_eq!(r16(&mut b, INTRRX), 1 << 1);
    w16(&mut b, EPI_RXCSR, RXCSR_ISO); // release, clear ORUNERR (W0C)
    assert_eq!(r16(&mut b, EPI_RXCSR) & (RXCSR_ORUNERR | 1), 0);
    run_events(&mut b, 3_500);
    // step 3: an IN with nothing loaded
    w8(&mut b, INDEX, 2);
    let tx = r16(&mut b, EPI_CSR);
    assert_ne!(tx & TXCSR_URUNERR, 0, "URUNERR");
    assert_eq!(tx & TXCSR_SENTSTALL, 0);
    uw32(&mut b, FIFO0 + 8, 0x0403_0201);
    w16(&mut b, EPI_CSR, TXCSR_ISO | TXCSR_MODE | TXCSR_TXPKTRDY);
    run_events(&mut b, 4_500);
    assert_eq!(r16(&mut b, EPI_CSR) & (TXCSR_TXPKTRDY | TXCSR_URUNERR), 0);
    assert_eq!(r16(&mut b, INTRTX), 1 << 2);
    assert_eq!(
        *tr.borrow(),
        ["Ack", "Ack", "Data([])", "Data([1, 2, 3, 4])"]
    );
}
