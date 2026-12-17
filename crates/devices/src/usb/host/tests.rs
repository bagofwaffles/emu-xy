//! Host-stack tests against the controller model. The device side is a scripted responder
//! written here against the controller's registers (Chapter 28 bit names, as the stage-1 tests
//! use them): it answers enumeration and the class requests and serves one function of each
//! class. Its descriptors are this test's own composite, laid out the way the firmware's is
//! observed to be (an IAD per multi-interface function), not a copy.

use super::*;
use crate::sec::{self, Sec, SCTL_SEN_IEN};
use crate::testutil::*;
use crate::usb::*;
use bus::SystemBus;
use cpu_api::{Bus, Width};
use std::collections::{BTreeMap, VecDeque};

fn w8(b: &mut SystemBus, off: u32, v: u8) {
    b.write(BASE + off, Width::B1, u64::from(v)).expect("write");
}
fn w16(b: &mut SystemBus, off: u32, v: u16) {
    b.write(BASE + off, Width::B2, u64::from(v)).expect("write");
}
fn r8(b: &mut SystemBus, off: u32) -> u8 {
    b.read(BASE + off, Width::B1).expect("read") as u8
}
fn r16(b: &mut SystemBus, off: u32) -> u16 {
    b.read(BASE + off, Width::B2).expect("read") as u16
}

/// Endpoint `n`'s registers in the non-indexed window (offset 0x100 + 0x10 n).
fn ep(n: u8, reg: u32) -> u32 {
    EP_BASE + 0x10 * u32::from(n) + reg
}
const E_TXMAXP: u32 = 0x0;
const E_CSR: u32 = 0x2;
const E_RXMAXP: u32 = 0x4;
const E_RXCSR: u32 = 0x6;
const E_CNT: u32 = 0x8;

fn fifo(n: u8) -> u32 {
    FIFO0 + 4 * u32::from(n)
}

fn read_fifo(b: &mut SystemBus, n: u8, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    while v.len() + 4 <= len {
        let w = b.read(BASE + fifo(n), Width::B4).expect("read") as u32;
        v.extend(w.to_le_bytes());
    }
    while v.len() < len {
        v.push(r8(b, fifo(n)));
    }
    v
}

fn write_fifo(b: &mut SystemBus, n: u8, data: &[u8]) {
    let (words, rest) = data.as_chunks::<4>();
    for w in words {
        let v = u32::from_le_bytes(*w);
        b.write(BASE + fifo(n), Width::B4, u64::from(v))
            .expect("write");
    }
    for &d in rest {
        w8(b, fifo(n), d);
    }
}

// ---- the test's composite device -----------------------------------------------------------

/// Endpoint numbers of the composite.
const EP_CDC_NOTIFY: u8 = 2;
const EP_CDC: u8 = 1;
const EP_MSC: u8 = 3;
const EP_MIDI: u8 = 4;
/// High-speed bulk `wMaxPacketSize` (USB 2.0 §5.8.3).
const BULK: u16 = 512;
const VID: u16 = 0x1209;
const PID: u16 = 0x0001;

fn device_descriptor() -> Vec<u8> {
    let [vl, vh] = VID.to_le_bytes();
    let [pl, ph] = PID.to_le_bytes();
    // class EF/02/01: a composite with IADs (the IAD ECN, Table 1-1)
    vec![
        18, 1, 0x00, 0x02, 0xef, 0x02, 0x01, 64, vl, vh, pl, ph, 0x00, 0x01, 0, 0, 0, 1,
    ]
}

fn bulk_ep(addr: u8, audio: bool) -> Vec<u8> {
    let [l, h] = BULK.to_le_bytes();
    if audio {
        vec![9, 5, addr, 2, l, h, 0, 0, 0]
    } else {
        vec![7, 5, addr, 2, l, h, 0]
    }
}

/// CDC ACM (interfaces 0 and 1), MSC (2), Audio Control and MIDIStreaming (3 and 4).
fn config_descriptor() -> Vec<u8> {
    let mut v = vec![9, 2, 0, 0, 5, 1, 0, 0x80, 250];
    // CDC: IAD, communication interface 02/02/01 with its functional descriptors (CDC 1.2
    // §5.2.3, PSTN 1.2 §5.3), the notification endpoint; the data interface 0A
    v.extend([8, 11, 0, 2, 2, 2, 1, 0]);
    v.extend([9, 4, 0, 0, 1, 2, 2, 1, 0]);
    v.extend([5, 0x24, 0x00, 0x20, 0x01]);
    v.extend([5, 0x24, 0x01, 0x00, 1]);
    v.extend([4, 0x24, 0x02, 0x02]);
    v.extend([5, 0x24, 0x06, 0, 1]);
    v.extend([7, 5, 0x80 | EP_CDC_NOTIFY, 3, 16, 0, 8]);
    v.extend([9, 4, 1, 0, 2, 0x0a, 0, 0, 0]);
    v.extend(bulk_ep(0x80 | EP_CDC, false));
    v.extend(bulk_ep(EP_CDC, false));
    // MSC: SCSI transparent, bulk-only (MSC overview §2, BOT §4.2)
    v.extend([9, 4, 2, 0, 2, 8, 6, 0x50, 0]);
    v.extend(bulk_ep(0x80 | EP_MSC, false));
    v.extend(bulk_ep(EP_MSC, false));
    // MIDI: IAD, Audio Control with its header (Audio 1.0 §4.3.2), MIDIStreaming with one
    // embedded IN and one embedded OUT jack (USB-MIDI 1.0 §6.1)
    v.extend([8, 11, 3, 2, 1, 1, 0, 0]);
    v.extend([9, 4, 3, 0, 0, 1, 1, 0, 0]);
    v.extend([9, 0x24, 1, 0x00, 0x01, 9, 0, 1, 4]);
    v.extend([9, 4, 4, 0, 2, 1, 3, 0, 0]);
    v.extend([7, 0x24, 1, 0x00, 0x01, 22, 0]);
    v.extend([6, 0x24, 2, 1, 1, 0]);
    v.extend([9, 0x24, 3, 1, 2, 1, 1, 1, 0]);
    v.extend(bulk_ep(EP_MIDI, true));
    v.extend([5, 0x25, 1, 1, 1]);
    v.extend(bulk_ep(0x80 | EP_MIDI, true));
    v.extend([5, 0x25, 1, 1, 2]);
    let n = v.len() as u16;
    v[2..4].copy_from_slice(&n.to_le_bytes());
    v
}

/// What the responder's functions received on their bulk OUT endpoints.
#[derive(Clone, Default)]
struct Functions {
    cdc_rx: Vec<u8>,
    midi_rx: Vec<u8>,
}

/// A bulk IN endpoint's queue: packets, and a STALL after them (BOT §6.7.2 ends a short
/// data-in stage that way).
#[derive(Clone, Debug)]
enum Tx {
    Packet(Vec<u8>),
    Stall,
}

/// The device side's SCSI disk: blocks, sense, a CBW whose data-out stage is arriving.
#[derive(Clone)]
struct Disk {
    data: Vec<u8>,
    /// (key, ASC, ASCQ) for the next REQUEST SENSE.
    sense: (u8, u8, u8),
    /// TEST UNIT READY fails this many times first (UNIT ATTENTION, power on).
    tur_fail: u32,
    out: Option<(msc::Cbw, Vec<u8>)>,
    /// Every operation code, in order.
    ops: Vec<u8>,
    /// The last START STOP UNIT's command block.
    start_stop: Vec<u8>,
}

const DISK_BLOCKS: usize = 64;
const BLOCK: usize = 512;

/// The device side, written from the CSR0/TXCSR/RXCSR bit names.
#[derive(Clone)]
struct Responder {
    pending_addr: Option<u8>,
    config: u8,
    /// IN data stage packets still to load.
    ep0_in: VecDeque<Vec<u8>>,
    /// A control OUT data stage being received: (request type, request, wLength, data).
    ep0_out: Option<(u8, u8, u16, Vec<u8>)>,
    line_coding: [u8; 7],
    line_state: u16,
    stall_max_lun: bool,
    stall_descriptors: bool,
    /// How many configurations the device descriptor offers; index 1 is a copy of the
    /// composite with `bConfigurationValue` 7 (a value that is not its ordinal).
    configs: u8,
    /// Every request seen, `rt req value index len` in hex.
    requests: Vec<String>,
    tx: [VecDeque<Tx>; 5],
    f: Functions,
    disk: Disk,
}

impl Default for Responder {
    fn default() -> Responder {
        Responder {
            pending_addr: None,
            config: 0,
            ep0_in: VecDeque::new(),
            ep0_out: None,
            // 9600 8N1
            line_coding: [0x80, 0x25, 0, 0, 0, 0, 8],
            line_state: 0,
            stall_max_lun: false,
            stall_descriptors: false,
            configs: 1,
            requests: Vec::new(),
            tx: Default::default(),
            f: Functions::default(),
            disk: Disk {
                data: (0..DISK_BLOCKS * BLOCK)
                    .map(|i| (i / BLOCK) as u8)
                    .collect(),
                sense: (0, 0, 0),
                tur_fail: 1,
                out: None,
                ops: Vec::new(),
                start_stop: Vec::new(),
            },
        }
    }
}

fn packets(data: &[u8], maxp: usize, want: usize) -> VecDeque<Vec<u8>> {
    let mut q: VecDeque<Vec<u8>> = data.chunks(maxp).map(<[u8]>::to_vec).collect();
    // a transfer shorter than asked that ends on a full packet ends with a zero-length one
    if data.len() < want && data.len().is_multiple_of(maxp) {
        q.push_back(Vec::new());
    }
    q
}

impl Responder {
    fn service(&mut self, b: &mut SystemBus) {
        if r16(b, INTRTX) & 1 != 0 {
            self.ep0(b);
        }
        if self.config == 0 {
            return;
        }
        for n in [EP_CDC, EP_MSC, EP_MIDI] {
            if r16(b, ep(n, E_RXCSR)) & RXCSR_RXPKTRDY != 0 {
                let len = usize::from(r16(b, ep(n, E_CNT)));
                let d = read_fifo(b, n, len);
                w16(b, ep(n, E_RXCSR), 0);
                self.bulk_out(b, n, &d);
            }
            let csr = r16(b, ep(n, E_CSR));
            if csr & TXCSR_SENTSTALL != 0 {
                w16(b, ep(n, E_CSR), csr & TXCSR_SENDSTALL);
            }
            if csr & TXCSR_TXPKTRDY == 0 && csr & TXCSR_SENDSTALL == 0 {
                match self.tx[usize::from(n)].pop_front() {
                    Some(Tx::Packet(p)) => {
                        write_fifo(b, n, &p);
                        w16(b, ep(n, E_CSR), TXCSR_TXPKTRDY);
                    }
                    Some(Tx::Stall) => w16(b, ep(n, E_CSR), TXCSR_SENDSTALL),
                    None => {}
                }
            }
        }
    }

    fn queue_in(&mut self, n: u8, data: &[u8]) {
        let q = &mut self.tx[usize::from(n)];
        // the class protocols here end their transfers by length: no zero-length packet
        q.extend(
            data.chunks(usize::from(BULK))
                .map(|p| Tx::Packet(p.to_vec())),
        );
    }

    fn bulk_out(&mut self, _b: &mut SystemBus, n: u8, d: &[u8]) {
        match n {
            EP_CDC => {
                self.f.cdc_rx.extend_from_slice(d);
                let echo: Vec<u8> = d.iter().map(u8::to_ascii_uppercase).collect();
                self.queue_in(EP_CDC, &echo);
            }
            EP_MIDI => {
                self.f.midi_rx.extend_from_slice(d);
                self.queue_in(EP_MIDI, d);
            }
            EP_MSC => self.msc_out(d),
            _ => {}
        }
    }

    /// The BOT device side (BOT §5, §6.7): a CBW, its data stage, the CSW.
    fn msc_out(&mut self, d: &[u8]) {
        if let Some((cbw, mut data)) = self.disk.out.take() {
            data.extend_from_slice(d);
            if data.len() < cbw.data_len as usize {
                self.disk.out = Some((cbw, data));
                return;
            }
            let status = self.scsi_write(&cbw, &data);
            self.csw(&cbw, 0, status);
            return;
        }
        let cbw = msc::Cbw::decode(d).expect("a valid CBW");
        self.disk.ops.push(cbw.cb[0]);
        if !cbw.dir_in && cbw.data_len > 0 {
            self.disk.out = Some((cbw, Vec::new()));
            return;
        }
        let (data, status) = self.scsi_in(&cbw.cb);
        let want = cbw.data_len as usize;
        let mut data = data;
        data.truncate(want);
        let n = data.len();
        self.queue_in(EP_MSC, &data);
        if n < want && n % BLOCK == 0 {
            // BOT §6.7.2 (Hi > Di): a data stage that ends early on a packet boundary ends with
            // a STALL
            self.tx[usize::from(EP_MSC)].push_back(Tx::Stall);
        }
        self.csw(&cbw, (want - n) as u32, status);
    }

    fn csw(&mut self, cbw: &msc::Cbw, residue: u32, status: u8) {
        let c = msc::Csw {
            tag: cbw.tag,
            residue,
            status,
        };
        self.queue_in(EP_MSC, &c.encode());
    }

    fn check(&mut self, key: u8, asc: u8) -> u8 {
        self.disk.sense = (key, asc, 0);
        msc::STATUS_FAILED
    }

    /// SPC-4 and SBC-3 as a 64-block RAM disk answers them.
    fn scsi_in(&mut self, cb: &[u8]) -> (Vec<u8>, u8) {
        use msc::scsi::*;
        let lba = || u32::from_be_bytes([cb[2], cb[3], cb[4], cb[5]]) as usize;
        let blocks = || usize::from(u16::from_be_bytes([cb[7], cb[8]]));
        match cb[0] {
            INQUIRY if cb[1] & 1 == 0 => {
                let mut v = vec![0, 0x80, 0x06, 0x02, 31, 0, 0, 0];
                v.extend(b"EMU-XY  TEST DISK       0001");
                (v, 0)
            }
            TEST_UNIT_READY if self.disk.tur_fail > 0 => {
                self.disk.tur_fail -= 1;
                (Vec::new(), self.check(UNIT_ATTENTION, 0x29))
            }
            TEST_UNIT_READY => (Vec::new(), 0),
            REQUEST_SENSE => {
                let (k, asc, ascq) = std::mem::take(&mut self.disk.sense);
                let mut v = vec![
                    0x70, 0, k, 0, 0, 0, 0, 10, 0, 0, 0, 0, asc, ascq, 0, 0, 0, 0,
                ];
                v.truncate(usize::from(cb[4]));
                (v, 0)
            }
            READ_CAPACITY_10 => {
                let mut v = ((DISK_BLOCKS - 1) as u32).to_be_bytes().to_vec();
                v.extend((BLOCK as u32).to_be_bytes());
                (v, 0)
            }
            MODE_SENSE_6 => (vec![3, 0, 0, 0], 0),
            START_STOP_UNIT => {
                self.disk.start_stop = cb.to_vec();
                (Vec::new(), 0)
            }
            READ_10 if lba() + blocks() <= DISK_BLOCKS => {
                let r = lba() * BLOCK..(lba() + blocks()) * BLOCK;
                (self.disk.data[r].to_vec(), 0)
            }
            // LOGICAL BLOCK ADDRESS OUT OF RANGE (SBC-3 §5.11)
            READ_10 => (Vec::new(), self.check(ILLEGAL_REQUEST, 0x21)),
            // INVALID COMMAND OPERATION CODE (SPC-4 §4.5.6)
            _ => (Vec::new(), self.check(ILLEGAL_REQUEST, 0x20)),
        }
    }

    fn scsi_write(&mut self, cbw: &msc::Cbw, data: &[u8]) -> u8 {
        let cb = &cbw.cb;
        let lba = u32::from_be_bytes([cb[2], cb[3], cb[4], cb[5]]) as usize;
        let blocks = usize::from(u16::from_be_bytes([cb[7], cb[8]]));
        if cb[0] != msc::scsi::WRITE_10 || lba + blocks > DISK_BLOCKS {
            return self.check(msc::scsi::ILLEGAL_REQUEST, 0x21);
        }
        self.disk.data[lba * BLOCK..(lba + blocks) * BLOCK]
            .copy_from_slice(&data[..blocks * BLOCK]);
        0
    }

    fn ep0(&mut self, b: &mut SystemBus) {
        let csr = r16(b, ep(0, E_CSR));
        if csr & CSR0_SENTSTALL != 0 {
            w16(b, ep(0, E_CSR), 0);
        }
        if csr & CSR0_SETUPEND != 0 {
            w16(b, ep(0, E_CSR), CSR0_SSETUPEND);
            self.ep0_in.clear();
            self.ep0_out = None;
        }
        if csr & CSR0_RXPKTRDY == 0 {
            if csr & CSR0_TXPKTRDY == 0 {
                if let Some(p) = self.ep0_in.pop_front() {
                    self.load_ep0(b, &p);
                } else if let Some(a) = self.pending_addr.take() {
                    // the end of SET_ADDRESS's status stage (USB 2.0 §9.4.6)
                    w8(b, FADDR, a);
                }
            }
            return;
        }
        let len = usize::from(r16(b, ep(0, E_CNT)));
        let d = read_fifo(b, 0, len);
        if let Some((rt, req, want, mut data)) = self.ep0_out.take() {
            data.extend_from_slice(&d);
            if data.len() < usize::from(want) {
                self.ep0_out = Some((rt, req, want, data));
                w16(b, ep(0, E_CSR), CSR0_SPKTRDY);
            } else {
                self.out_request(rt, req, &data);
                w16(b, ep(0, E_CSR), CSR0_SPKTRDY | CSR0_DATAEND);
            }
            return;
        }
        assert_eq!(len, 8, "a SETUP");
        let s = SetupPacket::decode(d.try_into().expect("8"));
        self.requests.push(format!(
            "{:02x} {:02x} {:04x} {:04x} {:04x}",
            s.request_type, s.request, s.value, s.index, s.length
        ));
        let want = usize::from(s.length);
        let reply: Option<Vec<u8>> = match (s.request_type, s.request) {
            (0x80, 6) if !self.stall_descriptors => match s.value >> 8 {
                1 => {
                    let mut d = device_descriptor();
                    d[17] = self.configs;
                    Some(d)
                }
                2 if (s.value & 0xff) < u16::from(self.configs) => {
                    let mut c = config_descriptor();
                    if s.value & 0xff == 1 {
                        c[5] = 7;
                    }
                    Some(c)
                }
                _ => None,
            },
            (0x00, 5) => {
                self.pending_addr = Some(s.value as u8);
                Some(Vec::new())
            }
            (0x00, 9) => {
                self.configure(b, s.value as u8);
                Some(Vec::new())
            }
            (0x02, 1) if s.value == 0 => {
                let a = s.index as u8;
                let n = a & 0x0f;
                if a & 0x80 != 0 {
                    w16(b, ep(n, E_CSR), TXCSR_CLRDATATGL);
                } else {
                    let keep = r16(b, ep(n, E_RXCSR)) & RXCSR_RXPKTRDY;
                    w16(b, ep(n, E_RXCSR), RXCSR_CLRDATATGL | keep);
                }
                Some(Vec::new())
            }
            (0xa1, 0x21) => Some(self.line_coding.to_vec()),
            (0x21, 0x22) => {
                self.line_state = s.value;
                Some(Vec::new())
            }
            (0xa1, 0xfe) if !self.stall_max_lun => Some(vec![0]),
            (0x21, 0xff) => {
                // BOT §3.1: ready for the next CBW
                self.disk.out = None;
                self.tx[usize::from(EP_MSC)].clear();
                Some(Vec::new())
            }
            (0x21, 0x20) if want > 0 => {
                self.ep0_out = Some((s.request_type, s.request, s.length, Vec::new()));
                w16(b, ep(0, E_CSR), CSR0_SPKTRDY);
                return;
            }
            _ => None,
        };
        match reply {
            None => w16(b, ep(0, E_CSR), CSR0_SPKTRDY | CSR0_SENDSTALL),
            Some(d) if s.is_in() => {
                let d = &d[..d.len().min(want)];
                w16(b, ep(0, E_CSR), CSR0_SPKTRDY);
                self.ep0_in = packets(d, 64, want);
                let p = self.ep0_in.pop_front().unwrap_or_default();
                self.load_ep0(b, &p);
            }
            Some(_) => w16(b, ep(0, E_CSR), CSR0_SPKTRDY | CSR0_DATAEND),
        }
    }

    fn load_ep0(&mut self, b: &mut SystemBus, p: &[u8]) {
        write_fifo(b, 0, p);
        let end = if self.ep0_in.is_empty() {
            CSR0_DATAEND
        } else {
            0
        };
        w16(b, ep(0, E_CSR), CSR0_TXPKTRDY | end);
    }

    fn out_request(&mut self, _rt: u8, req: u8, data: &[u8]) {
        if req == 0x20 && data.len() >= 7 {
            self.line_coding.copy_from_slice(&data[..7]);
        }
    }

    /// SET_CONFIGURATION: the bulk endpoints at 512, their Tx FIFOs sized for it (TXFIFOSZ 6
    /// is 8 << 6 = 512 bytes, Table 28-50).
    fn configure(&mut self, b: &mut SystemBus, value: u8) {
        self.config = value;
        for n in [EP_CDC, EP_MSC, EP_MIDI] {
            w16(b, ep(n, E_TXMAXP), BULK);
            w16(b, ep(n, E_RXMAXP), BULK);
            w8(b, INDEX, n);
            w8(b, TXFIFOSZ, 6);
        }
        w8(b, INDEX, 0);
    }
}

// ---- harness -------------------------------------------------------------------------------

/// A bus with the SEC and the controller (as in the stage-1 tests) and `host` as its peer, the
/// device brought up as the firmware does, EP0's interrupt enabled.
fn rig(host: Host) -> (SystemBus, DeviceId) {
    rig_peer(Box::new(host))
}

/// [`rig`] with any peer in front of the controller.
fn rig_peer(peer: Box<dyn crate::usb::peer::HostPeer>) -> (SystemBus, DeviceId) {
    let (mut b, _log) = bus();
    let mut s = Sec::new();
    s.add_retire_listener(SID_STAT, DeviceId(1));
    s.add_retire_listener(SID_DATA, DeviceId(1));
    let sec = add(&mut b, s);
    let usb = add(&mut b, Usb::new(sec).with_peer(peer));
    assert_eq!(usb, DeviceId(1));
    w32(&mut b, sec::CCTL0, 1);
    w32(&mut b, sec::GCTL, 1);
    w32(&mut b, sec::SCTL0 + 8 * SID_STAT, SCTL_SEN_IEN);
    w32(&mut b, sec::SCTL0 + 8 * SID_DATA, SCTL_SEN_IEN);
    // observed: the OS's device bring-up order (PHY, HSEN with the pull-up off, the common
    // interrupts, the pull-up last)
    w8(&mut b, PHY_CTL, PHY_CTL_EN);
    w8(&mut b, POWER, POWER_HSEN);
    w8(&mut b, IEN, IRQ_SUSPEND | IRQ_RESUME | IRQ_RSTBABBLE);
    w16(&mut b, INTRTXE, 1);
    w16(&mut b, INTRRXE, 0);
    w8(&mut b, POWER, POWER_HSEN | POWER_SOFTCONN);
    (b, usb)
}

/// The firmware loop: every 2 µs, run the due events and service the device.
fn run(b: &mut SystemBus, r: &mut Responder, for_ns: u64) {
    let end = b.timeline_mut().now() + for_ns;
    let mut t = b.timeline_mut().now();
    while t < end {
        t += 2_000;
        run_events(b, t);
        r.service(b);
    }
}

/// Run until `done` or `limit_ns`.
fn run_until(
    b: &mut SystemBus,
    r: &mut Responder,
    limit_ns: u64,
    mut done: impl FnMut(&Responder) -> bool,
) -> bool {
    let end = b.timeline_mut().now() + limit_ns;
    let mut t = b.timeline_mut().now();
    while t < end {
        t += 2_000;
        run_events(b, t);
        r.service(b);
        if done(r) {
            return true;
        }
    }
    false
}

fn attach(b: &mut SystemBus, usb: DeviceId) {
    b.fire(usb, input_cable(true));
}

// ---- enumeration ---------------------------------------------------------------------------

#[test]
fn enumerates_the_composite() {
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb) = rig(host);
    let mut r = Responder::default();
    run(&mut b, &mut r, 1_000_000);
    assert_eq!(h.state(), HostState::Detached, "no cable");
    assert!(r.requests.is_empty());
    attach(&mut b, usb);
    run(&mut b, &mut r, 99_000_000);
    assert!(r.requests.is_empty(), "the 100 ms attach debounce (TATTDB)");
    let ok = run_until(&mut b, &mut r, 30_000_000, |r| r.config != 0);
    assert!(ok, "{:?} {:?}", r.requests, h.events());
    let total = config_descriptor().len();
    assert_eq!(
        r.requests,
        [
            "80 06 0100 0000 0040".to_string(),
            "00 05 0001 0000 0000".to_string(),
            "80 06 0100 0000 0012".to_string(),
            "80 06 0200 0000 0009".to_string(),
            format!("80 06 0200 0000 {total:04x}"),
            "00 09 0001 0000 0000".to_string(),
        ]
    );
    run(&mut b, &mut r, 1_000_000);
    let i = h.info();
    assert_eq!(i.state, HostState::Configured);
    assert_eq!(i.address, DEVICE_ADDRESS);
    assert_eq!(r8(&mut b, FADDR), DEVICE_ADDRESS);
    let d = i.device.expect("device descriptor");
    assert_eq!((d.vendor, d.product, d.max_packet0), (VID, PID, 64));
    assert_eq!(i.config_raw, config_descriptor());
    assert!(i.bound.is_empty(), "no bridges");
    assert_eq!(i.unclaimed, [(0, 2), (1, 0x0a), (2, 8), (3, 1), (4, 1)]);
    assert_eq!(
        i.events,
        [
            "attach",
            "reset",
            "device descriptor 18 bytes",
            "address 1",
            "device descriptor 18 bytes",
            &format!("configuration index 0 {total} bytes"),
            &format!("chose configuration 1 (value 1), {total} bytes"),
            "configured 1",
        ]
    );
    // high speed was negotiated (the chirp was offered)
    assert_ne!(r8(&mut b, POWER) & POWER_HSMODE, 0);
}

#[test]
fn every_configuration_is_read_and_the_chosen_one_set() {
    // USB 2.0 §9.4.3: GET_DESCRIPTOR(CONFIGURATION) takes the descriptor index; §9.4.7:
    // SET_CONFIGURATION takes bConfigurationValue
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb) = rig(host.with_configuration(2));
    let mut r = Responder {
        configs: 2,
        ..Responder::default()
    };
    attach(&mut b, usb);
    let ok = run_until(&mut b, &mut r, 200_000_000, |r| r.config != 0);
    assert!(ok, "{:?} {:?}", r.requests, h.events());
    let total = config_descriptor().len();
    assert_eq!(
        r.requests[3..],
        [
            "80 06 0200 0000 0009".to_string(),
            format!("80 06 0200 0000 {total:04x}"),
            "80 06 0201 0000 0009".to_string(),
            format!("80 06 0201 0000 {total:04x}"),
            "00 09 0007 0000 0000".to_string(),
        ]
    );
    run(&mut b, &mut r, 1_000_000);
    let i = h.info();
    assert_eq!(i.state, HostState::Configured);
    assert_eq!(i.configs_raw.len(), 2);
    assert_eq!(i.config_raw, i.configs_raw[1]);
    assert_eq!(i.config_raw[5], 7);
}

#[test]
fn a_configuration_the_device_does_not_offer_fails() {
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb) = rig(host.with_configuration(3));
    let mut r = Responder {
        configs: 2,
        ..Responder::default()
    };
    attach(&mut b, usb);
    let failed = run_until(&mut b, &mut r, 200_000_000, |_| {
        h.state() == HostState::Failed
    });
    assert!(failed, "{:?}", h.events());
    assert_eq!(
        h.events().last().map(String::as_str),
        Some("failed: configuration 3 chosen, the device offers 2")
    );
    assert_eq!(r.config, 0, "nothing was set");
}

#[test]
fn a_stalled_descriptor_fails_and_detach_starts_again() {
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb) = rig(host);
    let mut r = Responder {
        stall_descriptors: true,
        ..Responder::default()
    };
    attach(&mut b, usb);
    run(&mut b, &mut r, 150_000_000);
    assert_eq!(h.state(), HostState::Failed);
    assert_eq!(
        h.events().last().map(String::as_str),
        Some("failed: GET_DESCRIPTOR(DEVICE): Stall")
    );
    assert_eq!(r.requests.len(), 1, "the host gives up");
    b.fire(usb, input_cable(false));
    run(&mut b, &mut r, 1_000_000);
    assert_eq!(h.state(), HostState::Detached);
    r.stall_descriptors = false;
    r.requests.clear();
    attach(&mut b, usb);
    let ok = run_until(&mut b, &mut r, 200_000_000, |r| r.config != 0);
    assert!(ok, "{:?} {:?}", r.requests, h.events());
    run(&mut b, &mut r, 1_000_000);
    assert_eq!(h.state(), HostState::Configured);
    assert_eq!(r.requests.len(), 6);
}

// ---- CDC ACM and USB-MIDI ------------------------------------------------------------------

fn configured(host: Host) -> (SystemBus, DeviceId, Responder) {
    let (mut b, usb) = rig(host);
    let mut r = Responder::default();
    attach(&mut b, usb);
    assert!(run_until(&mut b, &mut r, 200_000_000, |r| r.config != 0));
    run(&mut b, &mut r, 2_000_000);
    (b, usb, r)
}

#[test]
fn cdc_line_coding_and_echo() {
    let pipe = cdc::MemPipe::new();
    let want = cdc::LineCoding {
        rate: 31_250,
        stop_bits: 2,
        parity: 2,
        data_bits: 7,
    };
    let (cdc, ch) = cdc::CdcBridge::new(Box::new(pipe.clone()), want);
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb, mut r) = configured(host.with_bridge(Box::new(cdc)));
    assert_eq!(
        h.info().bound,
        [("cdc-acm".to_string(), vec![0, 1])],
        "the union descriptor names the data interface"
    );
    // PSTN 1.2 §6.3.10, §6.3.12, §6.3.11, to the communication interface (wIndex 0)
    assert_eq!(
        r.requests[6..],
        [
            "21 20 0000 0000 0007".to_string(),
            "21 22 0003 0000 0000".to_string(),
            "a1 21 0000 0000 0007".to_string(),
        ]
    );
    assert_eq!(r.line_coding, [0x12, 0x7a, 0, 0, 2, 2, 7]);
    assert_eq!(r.line_state, 3, "DTR and RTS");
    let s = ch.status();
    assert_eq!(s.interfaces, Some((0, 1)));
    assert_eq!(s.line_coding, Some(want), "read back from the device");
    assert!(s.errors.is_empty(), "{:?}", s.errors);

    // one transfer each way: bulk OUT, the device echoes it upper-cased on bulk IN
    let text: Vec<u8> = (0..700u32).map(|i| b'a' + (i % 26) as u8).collect();
    pipe.write(&text);
    b.fire(usb, input_host_wake());
    assert!(run_until(&mut b, &mut r, 20_000_000, |r| r.f.cdc_rx.len()
        == text.len()));
    assert_eq!(r.f.cdc_rx, text, "two packets, 512 and 188 bytes");
    run(&mut b, &mut r, 2_000_000);
    assert_eq!(pipe.read(), text.to_ascii_uppercase());
    assert_eq!(pipe.pending(), 0);

    ch.set_control_lines(false, false);
    b.fire(usb, input_host_wake());
    run(&mut b, &mut r, 2_000_000);
    assert_eq!(r.line_state, 0);
    assert_eq!(ch.status().control_lines, 0);
}

#[test]
fn midi_packets_both_ways() {
    let (midi, mh) = midi::MidiBridge::new();
    let (host, h) = Host::new(HostTiming::default());
    let (mut b, usb, mut r) = configured(host.with_bridge(Box::new(midi)));
    assert_eq!(h.info().bound, [("usb-midi".to_string(), vec![3, 4])]);
    assert_eq!(
        mh.interfaces(),
        [3, 4],
        "the AC interface the IAD groups with it"
    );
    assert_eq!(h.info().unclaimed, [(0, 2), (1, 0x0a), (2, 8)]);

    let msg = [0x90, 60, 100, 0xf0, 0x7e, 1, 2, 3, 0xf7, 0x80, 60, 0];
    mh.send_bytes(0, &msg);
    assert_eq!(mh.pending(), 4);
    b.fire(usb, input_host_wake());
    assert!(run_until(&mut b, &mut r, 20_000_000, |r| r.f.midi_rx.len() >= 16));
    // USB-MIDI 1.0 Table 4-1: note on (CIN 9), SysEx start (4) and end with three bytes (7),
    // note off (8), on cable 0
    assert_eq!(
        r.f.midi_rx,
        [0x09, 0x90, 60, 100, 0x04, 0xf0, 0x7e, 1, 0x07, 2, 3, 0xf7, 0x08, 0x80, 60, 0]
    );
    run(&mut b, &mut r, 2_000_000);
    let got = mh.receive();
    assert_eq!(midi::decode(0, &got), msg, "the device echoed every packet");
    assert!(mh.errors().is_empty());
}

// ---- mass storage --------------------------------------------------------------------------

fn msc_host() -> (Host, HostHandle, msc::MscHandle) {
    let (m, mh) = msc::MscBridge::new();
    let (host, h) = Host::new(HostTiming::default());
    (host.with_bridge(Box::new(m)), h, mh)
}

fn msc_ready(b: &mut SystemBus, r: &mut Responder, mh: &msc::MscHandle) {
    let ok = run_until(b, r, 50_000_000, |_| mh.status().ready);
    assert!(ok, "{:?} {:x?}", mh.status(), r.disk.ops);
}

fn complete(
    b: &mut SystemBus,
    usb: DeviceId,
    r: &mut Responder,
    mh: &msc::MscHandle,
    tag: u32,
) -> msc::Completion {
    b.fire(usb, input_host_wake());
    let mut got = None;
    run_until(b, r, 50_000_000, |_| {
        got = got.take().or_else(|| mh.take_completion(tag));
        got.is_some()
    });
    got.unwrap_or_else(|| panic!("tag {tag:x}: {:?}", mh.status()))
}

#[test]
fn msc_brings_the_unit_up_and_reads_and_writes_sectors() {
    let (host, h, mh) = msc_host();
    let (mut b, usb, mut r) = configured(host);
    msc_ready(&mut b, &mut r, &mh);
    assert_eq!(h.info().bound, [("msc-bot".to_string(), vec![2])]);
    // BOT §3.2 to interface 2, then the bring-up: the first TEST UNIT READY reports UNIT
    // ATTENTION, so REQUEST SENSE and a second TEST UNIT READY follow
    assert!(r.requests.contains(&"a1 fe 0000 0002 0001".to_string()));
    assert_eq!(r.disk.ops, [0x12, 0x00, 0x03, 0x00, 0x25, 0x1a]);
    let s = mh.status();
    assert_eq!(s.max_lun, 0);
    let i = s.inquiry.expect("inquiry");
    assert_eq!(
        (i.vendor.as_str(), i.product.as_str()),
        ("EMU-XY", "TEST DISK")
    );
    assert!(i.removable);
    let c = s.capacity.expect("capacity");
    assert_eq!(
        (c.blocks(), c.block_len),
        (DISK_BLOCKS as u64, BLOCK as u32)
    );
    assert_eq!(s.write_protected, Some(false));
    assert!(s.errors.is_empty(), "{:?}", s.errors);

    let data: Vec<u8> = (0..3 * BLOCK).map(|i| (i * 7 + 1) as u8).collect();
    let tag = mh.write10(5, &data);
    let w = complete(&mut b, usb, &mut r, &mh, tag);
    assert_eq!((w.outcome, w.residue), (msc::Outcome::Passed, 0));
    assert_eq!(r.disk.data[5 * BLOCK..8 * BLOCK], data[..]);
    assert_eq!(r.disk.data[4 * BLOCK], 4, "the block before is untouched");

    let tag = mh.read10(4, 4);
    let rd = complete(&mut b, usb, &mut r, &mh, tag);
    assert_eq!(rd.outcome, msc::Outcome::Passed);
    assert_eq!(rd.data.len(), 4 * BLOCK);
    assert_eq!(rd.data[..BLOCK], [4u8; BLOCK]);
    assert_eq!(rd.data[BLOCK..], data[..], "the sectors the device serves");
}

#[test]
fn msc_stalled_read_is_cleared_and_sensed() {
    let (host, _h, mh) = msc_host();
    let (mut b, usb, mut r) = configured(host);
    msc_ready(&mut b, &mut r, &mh);
    let before = r.requests.len();
    let tag = mh.read10(DISK_BLOCKS as u32, 1);
    let c = complete(&mut b, usb, &mut r, &mh, tag);
    assert_eq!(c.outcome, msc::Outcome::Failed);
    assert_eq!((c.residue, c.data.len()), (BLOCK as u32, 0));
    assert_eq!(
        c.sense,
        Some(msc::scsi::Sense {
            key: msc::scsi::ILLEGAL_REQUEST,
            asc: 0x21,
            ascq: 0
        })
    );
    // BOT §6.7.2: the halted bulk IN is cleared before the CSW is read
    assert_eq!(r.requests[before..], ["02 01 0000 0083 0000".to_string()]);
    assert_eq!(r.disk.ops[6..], [0x28, 0x03]);
    let tag = mh.read10(0, 1);
    let ok = complete(&mut b, usb, &mut r, &mh, tag);
    assert_eq!(ok.outcome, msc::Outcome::Passed, "the pipe works again");
    assert_eq!(ok.data, [0u8; BLOCK]);
}

/// A snapshot in the middle of a 32-block READ(10) restores into a fresh machine (and a fresh
/// bridge) that finishes the read exactly as the original does.
#[test]
fn msc_snapshot_mid_read() {
    let (host, _h, mh) = msc_host();
    let (mut b, usb, mut r) = configured(host);
    msc_ready(&mut b, &mut r, &mh);
    let tag = mh.read10(8, 32);
    b.fire(usb, input_host_wake());
    assert!(run_until(&mut b, &mut r, 10_000_000, |r| {
        r.tx[usize::from(EP_MSC)].len() < 20
    }));
    let left = r.tx[usize::from(EP_MSC)].len();
    assert!(left > 2, "in the data stage ({left} packets left)");
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();

    let (host2, _h2, mh2) = msc_host();
    let (mut b2, _) = rig(host2);
    b2.restore(&mut snap.as_slice()).unwrap();
    let mut r2 = r.clone();
    let a = complete(&mut b, usb, &mut r, &mh, tag);
    let c = complete(&mut b2, usb, &mut r2, &mh2, tag);
    assert_eq!(a.outcome, msc::Outcome::Passed);
    assert_eq!(a, c);
    assert_eq!(a.data, r.disk.data[8 * BLOCK..40 * BLOCK]);
    assert_eq!(b.timeline_mut().now(), b2.timeline_mut().now());
    assert!(mh2.status().ready);
}

// ---- the input script's USB events (`script`) ---------------------------------------------

use crate::script::Input;
use script::{ScriptHandle, ScriptHost};

/// The host with the CDC and MSC bridges, behind the script.
fn script_host() -> (ScriptHost, ScriptHandle, HostHandle) {
    let pipe = cdc::MemPipe::new();
    let (c, ch) = cdc::CdcBridge::new(Box::new(pipe.clone()), cdc::LineCoding::default());
    let (m, mh) = msc::MscBridge::new();
    let (host, h) = Host::new(HostTiming::default());
    let host = host.with_bridge(Box::new(c)).with_bridge(Box::new(m));
    let (sh, handle) = ScriptHost::new(host, h.clone(), mh, ch, pipe);
    (sh, handle, h)
}

/// Queue `input` now and fire its token, as the board does at the event's time.
fn now(b: &mut SystemBus, usb: DeviceId, h: &ScriptHandle, input: Input, data: Option<Vec<u8>>) {
    let at = b.timeline_mut().now();
    let token = script::token(&input);
    h.push(at, input, data);
    b.fire(usb, token);
}

fn log_has(h: &ScriptHandle, end: u64, what: &str) -> bool {
    h.usb_log(end).lines().any(|l| l.contains(what))
}

/// Before the device is configured the events wait; then a file's blocks go out with
/// WRITE(10) and come back with READ(10), a read past the end fails with the device's sense,
/// and the dump reads the whole LUN that READ CAPACITY reports.
#[test]
fn script_msc_waits_then_writes_reads_and_dumps() {
    let (sh, h, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    let data: Vec<u8> = (0..3 * BLOCK).map(|i| (i * 7 + 1) as u8).collect();
    // queued while detached: they wait for the unit
    let write = Input::MscWrite {
        lba: 5,
        path: "/blocks.bin".into(),
        blocks: None,
    };
    now(&mut b, usb, &h, write, Some(data.clone()));
    let read = |lba, blocks, name: &str| Input::MscRead {
        lba,
        blocks,
        name: name.into(),
    };
    now(&mut b, usb, &h, read(4, 5, "back.bin"), None);
    now(
        &mut b,
        usb,
        &h,
        read(DISK_BLOCKS as u32, 1, "past.bin"),
        None,
    );
    now(&mut b, usb, &h, read(0, 1, "after.bin"), None);
    now(
        &mut b,
        usb,
        &h,
        Input::MscDump {
            name: "lun.bin".into(),
        },
        None,
    );
    run(&mut b, &mut r, 10_000_000);
    assert!(r.disk.ops.is_empty(), "nothing before the cable");
    assert_eq!(h.pending(), 0, "applied, waiting");
    attach(&mut b, usb);
    let done = run_until(&mut b, &mut r, 300_000_000, |_| {
        log_has(&h, 0, "to lun.bin: done")
    });
    let end = b.timeline_mut().now();
    assert!(done, "{}", h.usb_log(end));
    let out: BTreeMap<String, Vec<u8>> = h.outputs().into_iter().collect();
    assert_eq!(r.disk.data[5 * BLOCK..8 * BLOCK], data[..]);
    assert_eq!(out["back.bin"][..BLOCK], [4u8; BLOCK]);
    assert_eq!(out["back.bin"][BLOCK..4 * BLOCK], data[..]);
    assert_eq!(out["back.bin"][4 * BLOCK..], [8u8; BLOCK]);
    assert!(out["past.bin"].is_empty());
    assert_eq!(
        out["after.bin"], [0u8; BLOCK],
        "the unit works after the failure"
    );
    assert_eq!(out["lun.bin"], r.disk.data, "the whole LUN");
    let log = h.usb_log(end);
    for want in [
        "msc ready: interface 2, max lun 0",
        "read capacity last lba 0x0000003f, block length 512 (64 blocks)",
        "msc write10 lba 5 blocks 3: passed, csw status 0, residue 0",
        "msc write lba 5 blocks 3 from /blocks.bin: done",
        "msc read lba 4 blocks 5 to back.bin: done",
        "msc read10 lba 64 blocks 1: failed, csw status 1, residue 512, sense key 05 asc 21 \
         ascq 00, 0 of 512 bytes",
        "msc read lba 64 blocks 1 to past.bin: failed at lba 64 (0 of 1 blocks done)",
        "msc dump lba 0 blocks 64 to lun.bin: done",
    ] {
        assert!(log.contains(want), "{want}\n{log}");
    }
    assert_eq!(h.capacity(), Some((63, BLOCK as u32)));
    assert!(
        h.summary().contains("msc: 4 commands passed, 1 failed"),
        "{}",
        h.summary()
    );
}

/// A write whose file is not whole blocks fails before any command; so does one longer than
/// its file.
#[test]
fn script_msc_write_checks_the_file_against_the_block_length() {
    let (sh, h, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    attach(&mut b, usb);
    run(&mut b, &mut r, 300_000_000);
    let w = |blocks| Input::MscWrite {
        lba: 0,
        path: "f".into(),
        blocks,
    };
    now(&mut b, usb, &h, w(None), Some(vec![1; 700]));
    now(&mut b, usb, &h, w(Some(2)), Some(vec![1; 700]));
    now(&mut b, usb, &h, w(Some(1)), None);
    run(&mut b, &mut r, 5_000_000);
    let end = b.timeline_mut().now();
    let log = h.usb_log(end);
    assert!(log.contains("the file is 700 bytes, not a whole number of 512-byte blocks"));
    assert!(log.contains("the file is 700 bytes, 2 blocks are 1024"));
    assert!(log.contains("failed: cannot read the file"));
    assert_eq!(
        r.disk.ops,
        [0x12, 0x00, 0x03, 0x00, 0x25, 0x1a],
        "no WRITE(10)"
    );
}

/// Two sends at the same time are two bulk OUT transfers; the device's answers are captured
/// one line per transfer (a 700-byte answer is 512 + 188 bytes in one transfer).
#[test]
fn script_cdc_send_and_capture() {
    let (sh, h, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    now(
        &mut b,
        usb,
        &h,
        Input::CdcSend {
            bytes: b"ping".to_vec(),
        },
        None,
    );
    attach(&mut b, usb);
    run(&mut b, &mut r, 300_000_000);
    assert_eq!(r.f.cdc_rx, b"ping", "sent once the port was open");
    let text: Vec<u8> = (0..700u32).map(|i| b'a' + (i % 26) as u8).collect();
    now(
        &mut b,
        usb,
        &h,
        Input::CdcSend {
            bytes: b"one".to_vec(),
        },
        None,
    );
    now(
        &mut b,
        usb,
        &h,
        Input::CdcSendFile { path: "t".into() },
        Some(text.clone()),
    );
    run(&mut b, &mut r, 20_000_000);
    let lines: Vec<String> = h.cdc_log().lines().map(String::from).collect();
    let hex = |d: &[u8]| d.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let f = |l: &String| l.split(' ').map(String::from).collect::<Vec<_>>();
    let dir = |d: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|l| f(l)[1] == d)
            .map(|l| f(l)[3].clone())
            .collect()
    };
    // the second send goes out as soon as the first is taken, before its echo is back
    assert_eq!(dir("tx"), [hex(b"ping"), hex(b"one"), hex(&text)]);
    assert_eq!(
        dir("rx"),
        [hex(b"PING"), hex(b"ONE"), hex(&text.to_ascii_uppercase())]
    );
    assert!(lines.iter().all(|l| f(l)[2] == "cdc"));
    let times: Vec<u64> = lines.iter().map(|l| f(l)[0].parse().unwrap()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{lines:?}");
    let end = b.timeline_mut().now();
    let log = h.usb_log(end);
    assert!(
        log.contains("cdc open: interfaces 0/1, control lines 0x3"),
        "{log}"
    );
    assert!(log.contains("cdc line coding: 115200 bit/s"), "{log}");
    assert!(h
        .summary()
        .contains("cdc: tx 707 bytes in 3 transfers, rx 707 bytes in 3 transfers"));
}

/// Unplug in the middle of a dump: the command fails `detached`, the host sees the device go;
/// re-plugged, it enumerates again and the next read works.
#[test]
fn script_unplug_and_replug_with_the_bridges() {
    let (sh, h, hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    now(&mut b, usb, &h, Input::UsbCable { plugged: true }, None);
    assert!(run_until(&mut b, &mut r, 300_000_000, |_| h
        .capacity()
        .is_some()));
    now(
        &mut b,
        usb,
        &h,
        Input::MscDump {
            name: "lun.bin".into(),
        },
        None,
    );
    assert!(run_until(&mut b, &mut r, 10_000_000, |r| {
        r.tx[usize::from(EP_MSC)].len() < 40
    }));
    now(&mut b, usb, &h, Input::UsbCable { plugged: false }, None);
    run(&mut b, &mut r, 2_000_000);
    assert_eq!(hh.state(), HostState::Detached);
    // the device side sees the session end and starts over
    r = Responder::default();
    now(&mut b, usb, &h, Input::UsbCable { plugged: true }, None);
    now(
        &mut b,
        usb,
        &h,
        Input::MscRead {
            lba: 2,
            blocks: 1,
            name: "again.bin".into(),
        },
        None,
    );
    assert!(run_until(&mut b, &mut r, 300_000_000, |_| {
        log_has(&h, 0, "to again.bin: done")
    }));
    let end = b.timeline_mut().now();
    let log = h.usb_log(end);
    let out: BTreeMap<String, Vec<u8>> = h.outputs().into_iter().collect();
    assert_eq!(out["again.bin"], [2u8; BLOCK]);
    assert!(log.contains("transport error: detached"), "{log}");
    assert!(
        log.contains("msc dump lba 0 blocks 64 to lun.bin: failed at lba 0"),
        "{log}"
    );
    let states: Vec<&str> = log
        .lines()
        .filter_map(|l| l.split_once(' ').map(|x| x.1))
        .filter(|l| l.starts_with("host: ") || l.starts_with("usb "))
        .map(|l| l.split(',').next().unwrap_or(l))
        .collect();
    assert_eq!(
        states,
        [
            "usb plug",
            "host: enumerating",
            "host: configured",
            "usb msc dump lun.bin",
            "usb unplug",
            "host: detached",
            "usb plug",
            "usb msc read 2 1 again.bin",
            "host: enumerating",
            "host: configured",
        ]
    );
    assert_eq!(
        h.input_log().len(),
        5,
        "plug, dump, unplug, plug, read: the events as applied"
    );
}

/// A snapshot in the middle of a dump restores into a fresh machine that ends with the same
/// files.
#[test]
fn script_snapshot_mid_dump_ends_the_same() {
    let (sh, h, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    attach(&mut b, usb);
    assert!(run_until(&mut b, &mut r, 300_000_000, |_| h
        .capacity()
        .is_some()));
    now(
        &mut b,
        usb,
        &h,
        Input::CdcSend {
            bytes: b"x".to_vec(),
        },
        None,
    );
    now(
        &mut b,
        usb,
        &h,
        Input::MscDump {
            name: "lun.bin".into(),
        },
        None,
    );
    assert!(run_until(&mut b, &mut r, 10_000_000, |r| {
        r.tx[usize::from(EP_MSC)].len() < 40
    }));
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();
    let (sh2, h2, _) = script_host();
    let (mut b2, _) = rig_peer(Box::new(sh2));
    b2.restore(&mut snap.as_slice()).unwrap();
    let mut r2 = r.clone();
    run(&mut b, &mut r, 20_000_000);
    run(&mut b2, &mut r2, 20_000_000);
    let end = b.timeline_mut().now();
    assert_eq!(end, b2.timeline_mut().now());
    assert!(h
        .outputs()
        .iter()
        .any(|(n, d)| n == "lun.bin" && *d == r.disk.data));
    assert_eq!(h.outputs(), h2.outputs());
    assert_eq!(h.usb_log(end), h2.usb_log(end));
    assert_eq!(h.cdc_log(), h2.cdc_log());
    assert_eq!(h.input_log(), h2.input_log());
}

/// `usb msc eject` sends START STOP UNIT with LoEj 1 and Start 0 through the BOT path once the unit
/// is up; the device answers GOOD, `usb.log` has the command and its CSW, and the cable stays in:
/// the host stays configured and the unit takes the next command.
#[test]
fn script_msc_eject_completes_good_with_the_cable_in() {
    let (sh, h, hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    // queued before the cable: it waits for the unit
    now(&mut b, usb, &h, Input::MscEject, None);
    attach(&mut b, usb);
    let done = run_until(&mut b, &mut r, 300_000_000, |_| {
        log_has(&h, 0, "msc eject (start stop unit, loej 1, start 0): done")
    });
    let end = b.timeline_mut().now();
    assert!(done, "{}", h.usb_log(end));
    assert_eq!(r.disk.start_stop, [0x1b, 0, 0, 0, 0x02, 0]);
    let log = h.usb_log(end);
    assert!(
        log.contains("msc start stop unit loej 1 start 0: passed, csw status 0, residue 0"),
        "{log}"
    );
    assert!(log.contains(" usb msc eject\n"), "{log}");
    assert_eq!(hh.state(), HostState::Configured, "the cable is still in");
    assert!(!hh.events().iter().any(|e| e == "detach"));
    now(
        &mut b,
        usb,
        &h,
        Input::MscRead {
            lba: 3,
            blocks: 1,
            name: "after.bin".into(),
        },
        None,
    );
    assert!(run_until(&mut b, &mut r, 20_000_000, |_| log_has(
        &h,
        0,
        "to after.bin: done"
    )));
    let out: BTreeMap<String, Vec<u8>> = h.outputs().into_iter().collect();
    assert_eq!(out["after.bin"], [3u8; BLOCK]);
    assert!(!out.contains_key(""), "an eject leaves no file");
    assert!(
        h.summary().contains("msc: 2 commands passed, 0 failed"),
        "{}",
        h.summary()
    );
}

/// `usb reset` resets the bus with the cable in and the host enumerates again; `usb config 0` sends
/// SET_CONFIGURATION(0) and the bridges let go; `usb config 1` binds them again; `usb reset` while
/// detached does nothing and says so.
#[test]
fn script_usb_reset_and_set_configuration() {
    let (sh, h, hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    now(&mut b, usb, &h, Input::UsbReset, None);
    attach(&mut b, usb);
    assert!(run_until(&mut b, &mut r, 300_000_000, |_| h
        .capacity()
        .is_some()));
    let set_address = |r: &Responder| {
        r.requests
            .iter()
            .filter(|q| q.starts_with("00 05 "))
            .count()
    };
    assert_eq!(set_address(&r), 1);
    now(&mut b, usb, &h, Input::UsbReset, None);
    assert!(run_until(&mut b, &mut r, 100_000_000, |r| set_address(r) == 2));
    assert!(run_until(&mut b, &mut r, 100_000_000, |_| {
        hh.state() == HostState::Configured && log_has(&h, 0, "msc ready") && h.capacity().is_some()
    }));
    run(&mut b, &mut r, 20_000_000);
    assert!(hh.events().iter().any(|e| e == "reset requested"));
    now(&mut b, usb, &h, Input::UsbConfig { value: 0 }, None);
    assert!(run_until(&mut b, &mut r, 20_000_000, |_| log_has(
        &h,
        0,
        "usb config 0 (set configuration): done, set configuration 0 passed"
    )));
    assert_eq!(r.config, 0);
    run(&mut b, &mut r, 2_000_000);
    now(&mut b, usb, &h, Input::UsbConfig { value: 1 }, None);
    assert!(run_until(&mut b, &mut r, 100_000_000, |_| {
        log_has(&h, 0, "usb config 1 (set configuration): done")
    }));
    assert_eq!(r.config, 1);
    now(
        &mut b,
        usb,
        &h,
        Input::MscRead {
            lba: 2,
            blocks: 1,
            name: "again.bin".into(),
        },
        None,
    );
    assert!(run_until(&mut b, &mut r, 100_000_000, |_| log_has(
        &h,
        0,
        "to again.bin: done"
    )));
    let end = b.timeline_mut().now();
    let log = h.usb_log(end);
    assert!(
        log.contains("usb reset: no device attached, nothing done"),
        "{log}"
    );
    let lines: Vec<&str> = log
        .lines()
        .filter_map(|l| l.split_once(' ').map(|x| x.1))
        .filter(|l| {
            l.starts_with("host: ")
                || l.starts_with("usb ")
                || l.starts_with("msc ready")
                || *l == "msc: gone"
        })
        .map(|l| l.split(',').next().unwrap_or(l))
        .collect();
    assert_eq!(
        lines,
        [
            "usb reset",
            "usb reset: no device attached",
            "host: enumerating",
            "host: configured",
            "msc ready: interface 2",
            "usb reset",
            "host: enumerating",
            "msc: gone",
            "host: configured",
            "msc ready: interface 2",
            "usb config 0",
            "msc: gone",
            "usb config 0 (set configuration): done",
            "usb config 1",
            "usb config 1 (set configuration): done",
            "usb msc read 2 1 again.bin",
            "msc ready: interface 2",
        ],
        "{log}"
    );
    let out: BTreeMap<String, Vec<u8>> = h.outputs().into_iter().collect();
    assert_eq!(out["again.bin"], [2u8; BLOCK]);
}

/// A snapshot with an eject and a SET_CONFIGURATION still queued restores into a fresh machine
/// that ends with the same log.
#[test]
fn script_snapshot_with_eject_and_config_queued_ends_the_same() {
    let (sh, h, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    let mut r = Responder::default();
    now(&mut b, usb, &h, Input::MscEject, None);
    now(&mut b, usb, &h, Input::UsbConfig { value: 1 }, None);
    run(&mut b, &mut r, 1_000_000);
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();
    let (sh2, h2, _) = script_host();
    let (mut b2, usb2) = rig_peer(Box::new(sh2));
    b2.restore(&mut snap.as_slice()).unwrap();
    let mut r2 = r.clone();
    attach(&mut b, usb);
    attach(&mut b2, usb2);
    run(&mut b, &mut r, 300_000_000);
    run(&mut b2, &mut r2, 300_000_000);
    let end = b.timeline_mut().now();
    let log = h.usb_log(end);
    assert!(
        log.contains("msc eject (start stop unit, loej 1, start 0): done"),
        "{log}"
    );
    assert!(
        log.contains("usb config 1 (set configuration): done"),
        "{log}"
    );
    assert_eq!(log, h2.usb_log(end));
}

/// `usb midi` hands its bytes to the MIDI bridge when it is due (cable 0, packed as USB-MIDI
/// event packets), and a host without the bridge says so in `usb.log`.
#[test]
fn script_usb_midi_queues_for_the_bridge() {
    let pipe = cdc::MemPipe::new();
    let (c, ch) = cdc::CdcBridge::new(Box::new(pipe.clone()), cdc::LineCoding::default());
    let (m, mh) = msc::MscBridge::new();
    let (mb, midi) = midi::MidiBridge::new();
    let (host, h) = Host::new(HostTiming::default());
    let host = host
        .with_bridge(Box::new(mb))
        .with_bridge(Box::new(c))
        .with_bridge(Box::new(m));
    let (sh, handle) = ScriptHost::new(host, h.clone(), mh, ch, pipe);
    let (mut b, usb) = rig_peer(Box::new(sh.with_midi(midi.clone())));
    // a note on and a short SysEx, packed as `midi::encode` packs them
    let bytes = vec![0x90, 0x3c, 0x64, 0xf0, 0x7e, 0x01, 0xf7];
    now(
        &mut b,
        usb,
        &handle,
        Input::UsbMidi {
            bytes: bytes.clone(),
        },
        None,
    );
    // no device attached: the bridge is not bound, so the packets wait in its queue
    run(&mut b, &mut Responder::default(), 1_000_000);
    assert_eq!(midi.pending(), midi::encode(0, &bytes).len());
    let end = b.timeline_mut().now();
    assert!(log_has(&handle, end, "usb midi 903c64f07e01f7"));

    let (sh, handle, _hh) = script_host();
    let (mut b, usb) = rig_peer(Box::new(sh));
    now(&mut b, usb, &handle, Input::UsbMidi { bytes }, None);
    run(&mut b, &mut Responder::default(), 1_000_000);
    let end = b.timeline_mut().now();
    assert!(log_has(
        &handle,
        end,
        "usb midi: the host has no MIDI bridge"
    ));
}
