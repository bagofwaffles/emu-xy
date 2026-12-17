//! The CDC ACM bridge: the device's virtual serial port as a byte pipe on the host side.
//!
//! Sources: CDC 1.2 §3.6.2 (the Abstract Control Model: a communication interface, class 02
//! subclass 02, and a data interface, class 0A, with one bulk IN and one bulk OUT endpoint),
//! §5.2.3.8 (the Union functional descriptor naming the data interface) and PSTN 1.2 for the
//! ACM requests: SET_LINE_CODING 0x20 (§6.3.10), GET_LINE_CODING 0x21 (§6.3.11, the 7-byte
//! structure of Table 17) and SET_CONTROL_LINE_STATE 0x22 (§6.3.12, Table 18: D0 DTR, D1 RTS).
//!
//! // observed: the firmware's composite registers a CDC ACM function among MIDI, MSC and MTP,
//! picked by a class mask, so the bridge binds to whichever ACM
//! function is present by its class codes rather than to an interface number.
//!
//! The bridge opens the port as a terminal program does: SET_LINE_CODING, then
//! SET_CONTROL_LINE_STATE with DTR and RTS, then GET_LINE_CODING to read back what the device
//! took. After that it moves bytes: the pipe's bytes go out on bulk OUT, and bulk IN is polled
//! for what the device sends. The notification endpoint (SERIAL_STATE, PSTN §6.5.4) is not
//! polled. A front end (a pty, a named pipe) implements [`BytePipe`]; [`MemPipe`] is the
//! in-memory one.
//!
//! Every bulk transfer is also kept, with its guest time, for [`CdcHandle::take_transfers`]
//! (the input script's `cdc.log`). USB 2.0 §5.8.3: a bulk transfer ends with a packet shorter
//! than `wMaxPacketSize` (a zero-length one included) or when the host has the length it asked
//! for. The host asks for [`OUT_CHUNK`] bytes at most each way: one OUT transfer carries at
//! most that much of the pipe, and an IN transfer ends at a short packet or at that many bytes.

use super::control::{ControlError, ControlRequest, ControlResult, SetupPacket};
use super::desc::{Configuration, TransferType, TYPE_CS_INTERFACE};
use super::{get_vec, put_vec, BulkIo, ClassBridge, OutXfer, XferStep};
use crate::usb::peer::InResponse;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// Class codes (CDC 1.2 Table 3, Table 4, Table 6).
pub const CLASS_COMM: u8 = 0x02;
pub const SUBCLASS_ACM: u8 = 0x02;
pub const CLASS_DATA: u8 = 0x0a;
/// Functional descriptor subtype: Union (CDC 1.2 Table 13).
const SUBTYPE_UNION: u8 = 0x06;

/// ACM request codes (PSTN 1.2 Table 13).
pub const SET_LINE_CODING: u8 = 0x20;
pub const GET_LINE_CODING: u8 = 0x21;
pub const SET_CONTROL_LINE_STATE: u8 = 0x22;
/// SET_CONTROL_LINE_STATE `wValue` bits (PSTN 1.2 Table 18).
pub const LINE_DTR: u16 = 1 << 0;
pub const LINE_RTS: u16 = 1 << 1;

/// The line coding structure (PSTN 1.2 §6.3.11, Table 17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCoding {
    /// `dwDTERate`, bits per second.
    pub rate: u32,
    /// `bCharFormat`: 0 one stop bit, 1 one and a half, 2 two.
    pub stop_bits: u8,
    /// `bParityType`: 0 none, 1 odd, 2 even, 3 mark, 4 space.
    pub parity: u8,
    /// `bDataBits`: 5, 6, 7, 8 or 16.
    pub data_bits: u8,
}

impl Default for LineCoding {
    /// 115200 8N1.
    fn default() -> LineCoding {
        LineCoding {
            rate: 115_200,
            stop_bits: 0,
            parity: 0,
            data_bits: 8,
        }
    }
}

impl LineCoding {
    pub const LEN: usize = 7;

    pub fn encode(&self) -> [u8; 7] {
        let r = self.rate.to_le_bytes();
        [
            r[0],
            r[1],
            r[2],
            r[3],
            self.stop_bits,
            self.parity,
            self.data_bits,
        ]
    }

    /// `None` when fewer than 7 bytes came back.
    pub fn decode(b: &[u8]) -> Option<LineCoding> {
        (b.len() >= Self::LEN).then(|| LineCoding {
            rate: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            stop_bits: b[4],
            parity: b[5],
            data_bits: b[6],
        })
    }
}

/// The host end of the serial port. `to_device` is what the front end typed, `from_device` what
/// the device sent.
pub trait BytePipe {
    /// Up to `max` bytes for the device, removed from the pipe.
    fn take_for_device(&mut self, max: usize) -> Vec<u8>;
    /// Bytes the device sent.
    fn put_from_device(&mut self, data: &[u8]);
    /// The pipe's own buffered state, for a machine snapshot (a front end that cannot hold its
    /// bytes still writes something its restore accepts).
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
}

#[derive(Default)]
struct MemPipeInner {
    to_device: VecDeque<u8>,
    from_device: Vec<u8>,
}

/// An in-memory [`BytePipe`]. Clones share the buffers: give one to the bridge, keep one.
#[derive(Clone, Default)]
pub struct MemPipe(Rc<RefCell<MemPipeInner>>);

impl MemPipe {
    pub fn new() -> MemPipe {
        MemPipe::default()
    }
    /// Queue bytes for the device. Fire [`crate::usb::input_host_wake`] after, so the host
    /// sends them at once rather than at its next idle poll.
    pub fn write(&self, data: &[u8]) {
        self.0.borrow_mut().to_device.extend(data);
    }
    /// Everything the device sent since the last read.
    pub fn read(&self) -> Vec<u8> {
        std::mem::take(&mut self.0.borrow_mut().from_device)
    }
    /// Bytes still waiting to go to the device.
    pub fn pending(&self) -> usize {
        self.0.borrow().to_device.len()
    }
}

impl BytePipe for MemPipe {
    fn take_for_device(&mut self, max: usize) -> Vec<u8> {
        let mut i = self.0.borrow_mut();
        let n = max.min(i.to_device.len());
        i.to_device.drain(..n).collect()
    }
    fn put_from_device(&mut self, data: &[u8]) {
        self.0.borrow_mut().from_device.extend_from_slice(data);
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let i = self.0.borrow();
        put_vec(w, &i.to_device.iter().copied().collect::<Vec<u8>>())?;
        put_vec(w, &i.from_device)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let to = get_vec(r)?;
        let from = get_vec(r)?;
        let mut i = self.0.borrow_mut();
        i.to_device = to.into();
        i.from_device = from;
        Ok(())
    }
}

/// A request the bridge has queued for EP0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Req {
    SetLine(LineCoding),
    SetLines(u16),
    GetLine,
    ClearHalt(u8),
}

impl Req {
    fn tag(&self) -> u8 {
        match self {
            Req::SetLine(_) => 0,
            Req::SetLines(_) => 1,
            Req::GetLine => 2,
            Req::ClearHalt(_) => 3,
        }
    }
    fn put(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(self.tag())?;
        match self {
            Req::SetLine(l) => w.write_all(&l.encode()),
            Req::SetLines(v) => w.put_u16(*v),
            Req::GetLine => Ok(()),
            Req::ClearHalt(e) => w.put_u8(*e),
        }
    }
    fn get(r: &mut dyn Read) -> std::io::Result<Req> {
        Ok(match r.get_u8()? {
            0 => {
                let mut b = [0u8; 7];
                r.read_exact_into(&mut b)?;
                Req::SetLine(LineCoding::decode(&b).expect("7 bytes"))
            }
            1 => Req::SetLines(r.get_u16()?),
            2 => Req::GetLine,
            3 => Req::ClearHalt(r.get_u8()?),
            _ => return Err(invalid("cdc: request")),
        })
    }
}

/// What the bridge knows, shared with the front end through [`CdcHandle`].
#[derive(Clone, Debug, Default)]
pub struct CdcStatus {
    /// Bound: (communication interface, data interface).
    pub interfaces: Option<(u8, u8)>,
    /// The line coding the device reported (GET_LINE_CODING).
    pub line_coding: Option<LineCoding>,
    /// The control lines last set.
    pub control_lines: u16,
    /// Requests the device refused, and other trouble, in order.
    pub errors: Vec<String>,
}

/// One bulk transfer on the data interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    /// The guest time of its first packet, ns.
    pub at_ns: u64,
    /// Host to device (bulk OUT), else device to host (bulk IN).
    pub to_device: bool,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    status: CdcStatus,
    queue: VecDeque<Req>,
    transfers: Vec<Transfer>,
}

/// The front end's handle on a [`CdcBridge`].
#[derive(Clone)]
pub struct CdcHandle(Rc<RefCell<Shared>>);

impl CdcHandle {
    pub fn status(&self) -> CdcStatus {
        self.0.borrow().status.clone()
    }
    /// SET_LINE_CODING then GET_LINE_CODING (the read-back updates the status).
    pub fn set_line_coding(&self, l: LineCoding) {
        let mut s = self.0.borrow_mut();
        s.queue.push_back(Req::SetLine(l));
        s.queue.push_back(Req::GetLine);
    }
    /// SET_CONTROL_LINE_STATE.
    pub fn set_control_lines(&self, dtr: bool, rts: bool) {
        let v = if dtr { LINE_DTR } else { 0 } | if rts { LINE_RTS } else { 0 };
        self.0.borrow_mut().queue.push_back(Req::SetLines(v));
    }
    /// The bulk transfers that ended since the last call, in order.
    pub fn take_transfers(&self) -> Vec<Transfer> {
        std::mem::take(&mut self.0.borrow_mut().transfers)
    }
}

/// The longest bulk transfer the host asks for, each way, in bytes.
pub const OUT_CHUNK: usize = 4096;
/// IN packets read in one poll at most.
const IN_PACKETS: usize = 64;

/// Endpoints of the bound function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Eps {
    comm: u8,
    data: u8,
    ep_in: u8,
    ep_out: u8,
    maxp_in: u16,
    maxp_out: u16,
}

/// The CDC ACM class bridge.
pub struct CdcBridge {
    pipe: Box<dyn BytePipe>,
    line: LineCoding,
    eps: Option<Eps>,
    shared: Rc<RefCell<Shared>>,
    in_flight: Option<Req>,
    out: Option<OutXfer>,
    /// The bulk endpoints are halted until a CLEAR_FEATURE ends.
    in_halted: bool,
    out_halted: bool,
    /// The start time and bytes of the OUT transfer in `out`.
    out_xfer: (u64, Vec<u8>),
    /// The IN transfer being received: its first packet's time and the bytes so far.
    rx: Option<(u64, Vec<u8>)>,
}

impl CdcBridge {
    /// A bridge that opens the port with `line` and moves bytes through `pipe`.
    pub fn new(pipe: Box<dyn BytePipe>, line: LineCoding) -> (CdcBridge, CdcHandle) {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let b = CdcBridge {
            pipe,
            line,
            eps: None,
            shared: shared.clone(),
            in_flight: None,
            out: None,
            in_halted: false,
            out_halted: false,
            out_xfer: (0, Vec::new()),
            rx: None,
        };
        (b, CdcHandle(shared))
    }

    fn error(&self, e: String) {
        self.shared.borrow_mut().status.errors.push(e);
    }

    fn transfer(&self, at_ns: u64, to_device: bool, data: Vec<u8>) {
        self.shared.borrow_mut().transfers.push(Transfer {
            at_ns,
            to_device,
            data,
        });
    }

    /// The IN transfer in `rx` is complete (or cut short).
    fn rx_end(&mut self) {
        if let Some((at, d)) = self.rx.take() {
            self.transfer(at, false, d);
        }
    }

    fn find(config: &Configuration) -> Option<Eps> {
        let comm = config
            .interfaces
            .iter()
            .find(|i| i.alternate == 0 && i.class == CLASS_COMM && i.subclass == SUBCLASS_ACM)?;
        // the Union descriptor names the data interface (CDC 1.2 §5.2.3.8); without one, the
        // next interface
        let union = comm
            .class_specific
            .iter()
            .find(|d| d.len() >= 5 && d[1] == TYPE_CS_INTERFACE && d[2] == SUBTYPE_UNION)
            .map(|d| d[4]);
        let data_no = union.unwrap_or(comm.number + 1);
        let data = config
            .interfaces
            .iter()
            .find(|i| i.number == data_no && i.alternate == 0 && i.class == CLASS_DATA)?;
        let i = data.endpoint(TransferType::Bulk, true)?;
        let o = data.endpoint(TransferType::Bulk, false)?;
        Some(Eps {
            comm: comm.number,
            data: data.number,
            ep_in: i.address,
            ep_out: o.address,
            maxp_in: i.max_packet,
            maxp_out: o.max_packet,
        })
    }

    fn setup_of(&self, r: Req) -> ControlRequest {
        let comm = self.eps.map_or(0, |e| e.comm);
        match r {
            Req::SetLine(l) => ControlRequest::with_data(
                SetupPacket::class_interface(false, SET_LINE_CODING, 0, comm, 7),
                l.encode().to_vec(),
            ),
            Req::SetLines(v) => ControlRequest::new(SetupPacket::class_interface(
                false,
                SET_CONTROL_LINE_STATE,
                v,
                comm,
                0,
            )),
            Req::GetLine => ControlRequest::new(SetupPacket::class_interface(
                true,
                GET_LINE_CODING,
                0,
                comm,
                7,
            )),
            Req::ClearHalt(ep) => ControlRequest::new(SetupPacket::clear_halt(ep)),
        }
    }
}

impl ClassBridge for CdcBridge {
    fn name(&self) -> &str {
        "cdc-acm"
    }

    fn bind(&mut self, config: &Configuration) -> Vec<u8> {
        self.eps = Self::find(config);
        let Some(e) = self.eps else { return Vec::new() };
        let mut s = self.shared.borrow_mut();
        s.status.interfaces = Some((e.comm, e.data));
        s.queue = [
            Req::SetLine(self.line),
            Req::SetLines(LINE_DTR | LINE_RTS),
            Req::GetLine,
        ]
        .into();
        vec![e.comm, e.data]
    }

    fn unbind(&mut self) {
        self.eps = None;
        self.in_flight = None;
        if self.out.take().is_some() {
            let n = self.out_xfer.1.len();
            self.error(format!("bulk OUT: a {n}-byte transfer dropped (detached)"));
        }
        // what did arrive of a transfer still is the device's
        self.rx_end();
        self.in_halted = false;
        self.out_halted = false;
        let mut s = self.shared.borrow_mut();
        s.queue.clear();
        s.status.interfaces = None;
        s.status.line_coding = None;
        s.status.control_lines = 0;
    }

    fn next_control(&mut self) -> Option<ControlRequest> {
        if self.in_flight.is_some() {
            return None;
        }
        let r = self.shared.borrow_mut().queue.pop_front()?;
        self.in_flight = Some(r);
        Some(self.setup_of(r))
    }

    fn control_done(&mut self, result: ControlResult) {
        let Some(r) = self.in_flight.take() else {
            return;
        };
        let Some(e) = self.eps else { return };
        match (r, result) {
            (Req::SetLines(v), Ok(_)) => self.shared.borrow_mut().status.control_lines = v,
            (Req::GetLine, Ok(d)) => match LineCoding::decode(&d) {
                Some(l) => self.shared.borrow_mut().status.line_coding = Some(l),
                None => self.error(format!("GET_LINE_CODING: {} bytes", d.len())),
            },
            (Req::ClearHalt(ep), Ok(_)) => {
                if ep == e.ep_in {
                    self.in_halted = false;
                } else {
                    self.out_halted = false;
                }
            }
            (_, Ok(_)) => {}
            (r, Err(ControlError::Stall)) => self.error(format!("{r:?}: STALL")),
            (r, Err(x)) => self.error(format!("{r:?}: {x:?}")),
        }
    }

    fn poll(&mut self, io: &mut BulkIo<'_>) -> Option<u64> {
        let e = self.eps?;
        let t = io.timing();
        let mut next = t.idle_ns;
        // OUT: what the front end typed
        if !self.out_halted {
            if self.out.is_none() {
                let d = self.pipe.take_for_device(OUT_CHUNK);
                if !d.is_empty() {
                    self.out_xfer = (io.now_ns(), d.clone());
                    self.out = Some(OutXfer::new(e.ep_out, e.maxp_out, d));
                }
            }
            if let Some(x) = self.out.as_mut() {
                match x.step(io) {
                    XferStep::Done => {
                        self.out = None;
                        let (at, d) = std::mem::take(&mut self.out_xfer);
                        self.transfer(at, true, d);
                    }
                    XferStep::Pending => next = t.retry_ns,
                    XferStep::Stalled => {
                        self.out_halted = true;
                        self.error(format!("bulk OUT {:02x}: STALL", e.ep_out));
                        self.shared
                            .borrow_mut()
                            .queue
                            .push_back(Req::ClearHalt(e.ep_out));
                    }
                    XferStep::Failed => {
                        self.out = None;
                        self.error(format!("bulk OUT {:02x}: no answer", e.ep_out));
                    }
                }
            }
        }
        // IN: what the device sends; a stream, so every packet is taken as it comes
        if !self.in_halted {
            for _ in 0..IN_PACKETS {
                match io.in_token(e.ep_in) {
                    InResponse::Data(d) => {
                        self.pipe.put_from_device(&d);
                        let now = io.now_ns();
                        let x = self.rx.get_or_insert_with(|| (now, Vec::new()));
                        x.1.extend_from_slice(&d);
                        if d.len() < usize::from(e.maxp_in) || x.1.len() >= OUT_CHUNK {
                            self.rx_end();
                        }
                        // the device is sending: look again in a microframe
                        next = next.min(t.retry_ns);
                    }
                    InResponse::Nak => break,
                    InResponse::Stall => {
                        self.in_halted = true;
                        self.error(format!("bulk IN {:02x}: STALL", e.ep_in));
                        self.shared
                            .borrow_mut()
                            .queue
                            .push_back(Req::ClearHalt(e.ep_in));
                        break;
                    }
                    InResponse::NoResponse => break,
                }
            }
        }
        Some(next)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"CDC2")?;
        self.pipe.snapshot(w)?;
        let s = self.shared.borrow();
        match s.status.line_coding {
            Some(l) => {
                w.put_u8(1)?;
                w.write_all(&l.encode())?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u16(s.status.control_lines)?;
        w.put_u32(s.queue.len() as u32)?;
        for r in &s.queue {
            r.put(w)?;
        }
        match &self.in_flight {
            Some(r) => {
                w.put_u8(1)?;
                r.put(w)?;
            }
            None => w.put_u8(0)?,
        }
        match &self.out {
            Some(x) => {
                w.put_u8(1)?;
                x.snapshot(w)?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u8(u8::from(self.in_halted) | u8::from(self.out_halted) << 1)?;
        w.put_u64(self.out_xfer.0)?;
        put_vec(w, &self.out_xfer.1)?;
        match &self.rx {
            Some((at, d)) => {
                w.put_u8(1)?;
                w.put_u64(*at)?;
                put_vec(w, d)?;
            }
            None => w.put_u8(0)?,
        }
        // ended transfers not taken yet
        w.put_u32(s.transfers.len() as u32)?;
        for t in &s.transfers {
            w.put_u64(t.at_ns)?;
            w.put_u8(u8::from(t.to_device))?;
            put_vec(w, &t.data)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"CDC2", "cdc bridge")?;
        self.pipe.restore(r)?;
        let line = if r.get_u8()? != 0 {
            let mut b = [0u8; 7];
            r.read_exact_into(&mut b)?;
            LineCoding::decode(&b)
        } else {
            None
        };
        let lines = r.get_u16()?;
        let n = r.get_u32()? as usize;
        if n > 1024 {
            return Err(invalid("cdc: queue"));
        }
        let queue = (0..n).map(|_| Req::get(r)).collect::<Result<_, _>>()?;
        self.in_flight = if r.get_u8()? != 0 {
            Some(Req::get(r)?)
        } else {
            None
        };
        self.out = if r.get_u8()? != 0 {
            Some(OutXfer::restore(r)?)
        } else {
            None
        };
        let h = r.get_u8()?;
        self.in_halted = h & 1 != 0;
        self.out_halted = h & 2 != 0;
        self.out_xfer = (r.get_u64()?, get_vec(r)?);
        self.rx = if r.get_u8()? != 0 {
            Some((r.get_u64()?, get_vec(r)?))
        } else {
            None
        };
        let n = r.get_u32()? as usize;
        if n > 1 << 16 {
            return Err(invalid("cdc: transfers"));
        }
        let mut transfers = Vec::with_capacity(n);
        for _ in 0..n {
            transfers.push(Transfer {
                at_ns: r.get_u64()?,
                to_device: r.get_u8()? != 0,
                data: get_vec(r)?,
            });
        }
        let mut s = self.shared.borrow_mut();
        s.status.line_coding = line;
        s.status.control_lines = lines;
        s.queue = queue;
        s.transfers = transfers;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_coding_codec() {
        let l = LineCoding {
            rate: 31_250,
            stop_bits: 2,
            parity: 2,
            data_bits: 7,
        };
        let b = l.encode();
        assert_eq!(b, [0x12, 0x7a, 0x00, 0x00, 2, 2, 7]);
        assert_eq!(LineCoding::decode(&b), Some(l));
        assert_eq!(LineCoding::decode(&b[..6]), None);
        assert_eq!(
            LineCoding::default().encode(),
            [0x00, 0xc2, 0x01, 0x00, 0, 0, 8],
            "115200 8N1"
        );
    }

    #[test]
    fn requests_are_class_interface_requests() {
        let (mut b, h) = CdcBridge::new(Box::new(MemPipe::new()), LineCoding::default());
        b.eps = Some(Eps {
            comm: 3,
            data: 4,
            ep_in: 0x81,
            ep_out: 1,
            maxp_in: 512,
            maxp_out: 512,
        });
        h.set_control_lines(true, false);
        let r = b.next_control().expect("queued");
        // bmRequestType 0x21: host to device, class, interface (PSTN 1.2 §6.3.12)
        assert_eq!(r.setup.encode(), [0x21, 0x22, 1, 0, 3, 0, 0, 0]);
        assert!(b.next_control().is_none(), "one at a time");
        b.control_done(Ok(Vec::new()));
        assert_eq!(h.status().control_lines, LINE_DTR);
        h.set_line_coding(LineCoding::default());
        let r = b.next_control().expect("set");
        assert_eq!(r.setup.encode(), [0x21, 0x20, 0, 0, 3, 0, 7, 0]);
        assert_eq!(r.data, LineCoding::default().encode());
        b.control_done(Ok(Vec::new()));
        let r = b.next_control().expect("get");
        assert_eq!(r.setup.encode(), [0xa1, 0x21, 0, 0, 3, 0, 7, 0]);
        b.control_done(Err(ControlError::Stall));
        assert_eq!(h.status().errors, ["GetLine: STALL"]);
    }
}
