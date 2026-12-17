//! The mass-storage bridge: SCSI commands over the Bulk-Only Transport.
//!
//! Sources: USB Mass Storage Class Bulk-Only Transport 1.0 (BOT): §3.1 Bulk-Only Mass Storage
//! Reset, §3.2 Get Max LUN (a device that does not support it may STALL: one LUN, §3.2),
//! §5.1 the Command Block Wrapper, §5.2 the Command Status Wrapper, §5.3 the data transfer
//! conditions, §5.3.3/§5.3.4 reset recovery, §6.3 valid and meaningful CSWs, §6.7 the thirteen
//! host/device cases (a STALLed data stage is cleared with CLEAR_FEATURE(ENDPOINT_HALT) and the
//! CSW is read after; a STALLed CSW is cleared and read once more). Commands from T10 SPC-4
//! (INQUIRY §6.6, REQUEST SENSE §6.39, TEST UNIT READY §6.47, MODE SENSE(6) §6.11, fixed-format
//! sense data §4.5.3, the mode parameter header §7.5.5) and SBC-3 (READ(10) §5.11, WRITE(10)
//! §5.32, READ CAPACITY(10) §5.15, the WP bit of the device-specific parameter §6.4.1), and
//! START STOP UNIT (SBC-3/SBC-4; section number not checked against the standard: operation
//! code `1Bh`, byte 4 POWER CONDITION 7:4, LOEJ bit 1, START bit 0).
//!
//! The bridge brings the unit up as a host does: GET_MAX_LUN, INQUIRY (standard data only:
//! // observed: the firmware's Device Identification VPD page 0x83 reports a wrong page length,
//! so EVPD is never set here), TEST UNIT READY until it passes
//! (REQUEST SENSE after each failure, three tries), READ CAPACITY(10) and MODE SENSE(6). Then
//! the front end's commands run one at a time, on LUN 0. A command that ends with CSW status 1
//! is followed by REQUEST SENSE and the sense goes into its [`Completion`].

use super::control::{ControlError, ControlRequest, ControlResult, SetupPacket};
use super::desc::{Configuration, TransferType};
use super::{get_vec, put_vec, BulkIo, ClassBridge, InXfer, OutXfer, XferStep};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// Mass storage class, SCSI transparent command set, Bulk-Only Transport (MSC Overview 1.4
/// Tables 1 and 2).
pub const CLASS_MSC: u8 = 0x08;
pub const SUBCLASS_SCSI: u8 = 0x06;
pub const PROTOCOL_BOT: u8 = 0x50;
/// Class requests (BOT §3.1, §3.2).
pub const BOT_RESET: u8 = 0xff;
pub const GET_MAX_LUN: u8 = 0xfe;

/// "USBC" and "USBS" little-endian (BOT §5.1, §5.2).
pub const CBW_SIGNATURE: u32 = 0x4342_5355;
pub const CSW_SIGNATURE: u32 = 0x5342_5355;
pub const CBW_LEN: usize = 31;
pub const CSW_LEN: usize = 13;
/// `bCSWStatus` (BOT Table 5.3).
pub const STATUS_PASSED: u8 = 0;
pub const STATUS_FAILED: u8 = 1;
pub const STATUS_PHASE_ERROR: u8 = 2;

/// A Command Block Wrapper (BOT §5.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cbw {
    pub tag: u32,
    pub data_len: u32,
    /// `bmCBWFlags` bit 7: data from the device.
    pub dir_in: bool,
    pub lun: u8,
    /// The command block, 1 to 16 bytes.
    pub cb: Vec<u8>,
}

impl Cbw {
    pub fn encode(&self) -> [u8; CBW_LEN] {
        let mut b = [0u8; CBW_LEN];
        b[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        b[4..8].copy_from_slice(&self.tag.to_le_bytes());
        b[8..12].copy_from_slice(&self.data_len.to_le_bytes());
        b[12] = if self.dir_in { 0x80 } else { 0 };
        b[13] = self.lun & 0x0f;
        let n = self.cb.len().min(16);
        b[14] = n as u8;
        b[15..15 + n].copy_from_slice(&self.cb[..n]);
        b
    }

    /// A valid and meaningful CBW (BOT §6.2.1, §6.2.2): 31 bytes, the signature, reserved bits
    /// zero, `bCBWCBLength` 1 to 16.
    pub fn decode(b: &[u8]) -> Option<Cbw> {
        if b.len() != CBW_LEN || u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != CBW_SIGNATURE {
            return None;
        }
        let n = usize::from(b[14]);
        if b[12] & 0x7f != 0 || b[13] & 0xf0 != 0 || b[14] & 0xe0 != 0 || !(1..=16).contains(&n) {
            return None;
        }
        Some(Cbw {
            tag: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            data_len: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            dir_in: b[12] & 0x80 != 0,
            lun: b[13],
            cb: b[15..15 + n].to_vec(),
        })
    }
}

/// A Command Status Wrapper (BOT §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Csw {
    pub tag: u32,
    pub residue: u32,
    pub status: u8,
}

impl Csw {
    pub fn encode(&self) -> [u8; CSW_LEN] {
        let mut b = [0u8; CSW_LEN];
        b[0..4].copy_from_slice(&CSW_SIGNATURE.to_le_bytes());
        b[4..8].copy_from_slice(&self.tag.to_le_bytes());
        b[8..12].copy_from_slice(&self.residue.to_le_bytes());
        b[12] = self.status;
        b
    }

    /// 13 bytes with the signature (BOT §6.3.1: the size and signature make it valid; the tag
    /// is checked by the caller).
    pub fn decode(b: &[u8]) -> Option<Csw> {
        if b.len() != CSW_LEN || u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != CSW_SIGNATURE {
            return None;
        }
        Some(Csw {
            tag: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            residue: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            status: b[12],
        })
    }
}

/// SCSI command blocks and the data they return (SPC-4, SBC-3).
pub mod scsi {
    pub const TEST_UNIT_READY: u8 = 0x00;
    pub const REQUEST_SENSE: u8 = 0x03;
    pub const INQUIRY: u8 = 0x12;
    pub const MODE_SENSE_6: u8 = 0x1a;
    pub const READ_CAPACITY_10: u8 = 0x25;
    pub const READ_10: u8 = 0x28;
    pub const WRITE_10: u8 = 0x2a;
    /// START STOP UNIT (SBC-3/SBC-4, section unverified).
    pub const START_STOP_UNIT: u8 = 0x1b;
    /// Sense keys (SPC-4 Table 48).
    pub const NOT_READY: u8 = 0x2;
    pub const ILLEGAL_REQUEST: u8 = 0x5;
    pub const UNIT_ATTENTION: u8 = 0x6;

    pub fn test_unit_ready() -> Vec<u8> {
        vec![TEST_UNIT_READY, 0, 0, 0, 0, 0]
    }
    pub fn request_sense(alloc: u8) -> Vec<u8> {
        vec![REQUEST_SENSE, 0, 0, 0, alloc, 0]
    }
    /// Standard inquiry data: EVPD 0, page 0 (SPC-4 §6.6.1).
    pub fn inquiry(alloc: u8) -> Vec<u8> {
        vec![INQUIRY, 0, 0, 0, alloc, 0]
    }
    /// DBD set (no block descriptors), page control 0 (current values).
    pub fn mode_sense6(page: u8, alloc: u8) -> Vec<u8> {
        vec![MODE_SENSE_6, 0x08, page & 0x3f, 0, alloc, 0]
    }
    pub fn read_capacity10() -> Vec<u8> {
        vec![READ_CAPACITY_10, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    }
    fn rw10(op: u8, lba: u32, blocks: u16) -> Vec<u8> {
        let l = lba.to_be_bytes();
        let n = blocks.to_be_bytes();
        vec![op, 0, l[0], l[1], l[2], l[3], 0, n[0], n[1], 0]
    }
    pub fn read10(lba: u32, blocks: u16) -> Vec<u8> {
        rw10(READ_10, lba, blocks)
    }
    pub fn write10(lba: u32, blocks: u16) -> Vec<u8> {
        rw10(WRITE_10, lba, blocks)
    }
    /// START STOP UNIT: IMMED 0, POWER CONDITION 0 (START_VALID: LOEJ and START apply), byte 4
    /// bit 1 LOEJ and bit 0 START. LOEJ 1 with START 0 ejects.
    pub fn start_stop_unit(loej: bool, start: bool) -> Vec<u8> {
        vec![
            START_STOP_UNIT,
            0,
            0,
            0,
            u8::from(loej) << 1 | u8::from(start),
            0,
        ]
    }

    /// The standard inquiry data fields (SPC-4 Table 140).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Inquiry {
        pub peripheral_type: u8,
        pub removable: bool,
        pub version: u8,
        pub vendor: String,
        pub product: String,
        pub revision: String,
    }

    impl Inquiry {
        pub fn parse(b: &[u8]) -> Option<Inquiry> {
            if b.len() < 36 {
                return None;
            }
            let s = |r: std::ops::Range<usize>| String::from_utf8_lossy(&b[r]).trim().to_string();
            Some(Inquiry {
                peripheral_type: b[0] & 0x1f,
                removable: b[1] & 0x80 != 0,
                version: b[2],
                vendor: s(8..16),
                product: s(16..32),
                revision: s(32..36),
            })
        }
    }

    /// READ CAPACITY(10) parameter data (SBC-3 Table 34).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Capacity {
        pub last_lba: u32,
        pub block_len: u32,
    }

    impl Capacity {
        pub fn parse(b: &[u8]) -> Option<Capacity> {
            (b.len() >= 8).then(|| Capacity {
                last_lba: u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                block_len: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            })
        }
        pub fn blocks(&self) -> u64 {
            u64::from(self.last_lba) + 1
        }
    }

    /// Fixed-format sense data (SPC-4 §4.5.3): key, ASC, ASCQ.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Sense {
        pub key: u8,
        pub asc: u8,
        pub ascq: u8,
    }

    impl Sense {
        pub fn parse(b: &[u8]) -> Option<Sense> {
            if b.len() < 14 || !matches!(b[0] & 0x7f, 0x70 | 0x71) {
                return None;
            }
            Some(Sense {
                key: b[2] & 0xf,
                asc: b[12],
                ascq: b[13],
            })
        }
    }

    /// The WP bit of a MODE SENSE(6) header's device-specific parameter (SPC-4 Table 360,
    /// SBC-3 Table 104).
    pub fn write_protected(header: &[u8]) -> Option<bool> {
        (header.len() >= 4).then(|| header[2] & 0x80 != 0)
    }
}

use scsi::{Capacity, Inquiry, Sense};

/// The data stage of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataDir {
    None,
    /// Up to this many bytes from the device.
    In(u32),
    /// These bytes to the device.
    Out(Vec<u8>),
}

/// A SCSI command for LUN 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub cdb: Vec<u8>,
    pub dir: DataDir,
}

/// How a command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    /// CSW status 1: see the completion's sense.
    Failed,
    /// CSW status 2, or a CBW the device stalled: reset recovery was done (BOT §5.3.4).
    PhaseError,
    /// No answer, or an invalid CSW (reset recovery was done for the latter).
    Transport(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub tag: u32,
    pub outcome: Outcome,
    /// What the data-in stage returned.
    pub data: Vec<u8>,
    /// `dCSWDataResidue`.
    pub residue: u32,
    pub sense: Option<Sense>,
}

/// What the bridge knows, shared with the front end through [`MscHandle`].
#[derive(Clone, Debug, Default)]
pub struct MscStatus {
    pub interface: Option<u8>,
    pub max_lun: u8,
    pub inquiry: Option<Inquiry>,
    pub capacity: Option<Capacity>,
    pub write_protected: Option<bool>,
    /// The bring-up commands are done and front-end commands run.
    pub ready: bool,
    pub errors: Vec<String>,
}

#[derive(Default)]
struct Shared {
    status: MscStatus,
    submitted: VecDeque<(u32, Command)>,
    done: Vec<Completion>,
    next_tag: u32,
}

/// The front end's handle on an [`MscBridge`]. Fire [`crate::usb::input_host_wake`] after
/// submitting.
#[derive(Clone)]
pub struct MscHandle(Rc<RefCell<Shared>>);

impl MscHandle {
    pub fn status(&self) -> MscStatus {
        self.0.borrow().status.clone()
    }
    /// Queue a command; returns its tag (the CBW's `dCBWTag`).
    pub fn submit(&self, cmd: Command) -> u32 {
        let mut s = self.0.borrow_mut();
        s.next_tag = s.next_tag.wrapping_add(1);
        let tag = s.next_tag | 0x8000_0000; // the bridge's own commands use the low half
        s.submitted.push_back((tag, cmd));
        tag
    }
    fn block_len(&self) -> u32 {
        self.0
            .borrow()
            .status
            .capacity
            .map_or(512, |c| c.block_len.max(1))
    }
    /// READ(10) of `blocks` blocks from `lba`.
    pub fn read10(&self, lba: u32, blocks: u16) -> u32 {
        let len = u32::from(blocks) * self.block_len();
        self.submit(Command {
            cdb: scsi::read10(lba, blocks),
            dir: DataDir::In(len),
        })
    }
    /// WRITE(10) of `data` (whole blocks) at `lba`.
    pub fn write10(&self, lba: u32, data: &[u8]) -> u32 {
        let blocks = (data.len() as u32 / self.block_len()) as u16;
        self.submit(Command {
            cdb: scsi::write10(lba, blocks),
            dir: DataDir::Out(data.to_vec()),
        })
    }
    /// START STOP UNIT with `loej` and `start`, no data stage.
    pub fn start_stop_unit(&self, loej: bool, start: bool) -> u32 {
        self.submit(Command {
            cdb: scsi::start_stop_unit(loej, start),
            dir: DataDir::None,
        })
    }
    /// The completion of `tag`, once.
    pub fn take_completion(&self, tag: u32) -> Option<Completion> {
        let mut s = self.0.borrow_mut();
        let i = s.done.iter().position(|c| c.tag == tag)?;
        Some(s.done.remove(i))
    }
}

/// Why the bridge is running a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    User,
    Inquiry,
    /// TEST UNIT READY, try n.
    Tur(u8),
    ReadCapacity,
    ModeSense,
    /// REQUEST SENSE for the failed command held in `sensing`.
    Sense,
}

impl Purpose {
    fn command(self) -> Command {
        let (cdb, dir) = match self {
            Purpose::Inquiry => (scsi::inquiry(36), DataDir::In(36)),
            Purpose::Tur(_) => (scsi::test_unit_ready(), DataDir::None),
            Purpose::ReadCapacity => (scsi::read_capacity10(), DataDir::In(8)),
            Purpose::ModeSense => (scsi::mode_sense6(0x3f, 192), DataDir::In(192)),
            Purpose::Sense | Purpose::User => (scsi::request_sense(18), DataDir::In(18)),
        };
        Command { cdb, dir }
    }
    fn code(self) -> (u8, u8) {
        match self {
            Purpose::User => (0, 0),
            Purpose::Inquiry => (1, 0),
            Purpose::Tur(n) => (2, n),
            Purpose::ReadCapacity => (3, 0),
            Purpose::ModeSense => (4, 0),
            Purpose::Sense => (5, 0),
        }
    }
    fn from_code(k: u8, n: u8) -> std::io::Result<Purpose> {
        Ok(match k {
            0 => Purpose::User,
            1 => Purpose::Inquiry,
            2 => Purpose::Tur(n),
            3 => Purpose::ReadCapacity,
            4 => Purpose::ModeSense,
            5 => Purpose::Sense,
            _ => return Err(invalid("msc: purpose")),
        })
    }
}

/// The [`Outcome::Transport`] of a command the device went away under (unplugged, reset or
/// detached before its CSW), or that was still queued then.
pub const DETACHED: &str = "detached";

/// TEST UNIT READY tries during bring-up.
const TUR_TRIES: u8 = 3;

/// Where the current command is (BOT §5: CBW, data, CSW).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Cbw,
    DataIn,
    DataOut,
    Csw { retried: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctl {
    GetMaxLun,
    ClearHalt(u8),
    Reset,
}

#[derive(Clone, Debug)]
struct Active {
    tag: u32,
    purpose: Purpose,
    cmd: Command,
    data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Eps {
    iface: u8,
    ep_in: u8,
    ep_out: u8,
    maxp_in: u16,
    maxp_out: u16,
}

/// The BOT/SCSI class bridge.
pub struct MscBridge {
    eps: Option<Eps>,
    shared: Rc<RefCell<Shared>>,
    phase: Phase,
    active: Option<Active>,
    xin: Option<InXfer>,
    xout: Option<OutXfer>,
    ctl: VecDeque<Ctl>,
    ctl_busy: bool,
    /// Where the command goes on when the control queue is empty.
    after_ctl: Phase,
    startup: VecDeque<Purpose>,
    /// A failed command waiting for its REQUEST SENSE.
    sensing: Option<(Purpose, Completion)>,
    tag: u32,
}

impl MscBridge {
    pub fn new() -> (MscBridge, MscHandle) {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let b = MscBridge {
            eps: None,
            shared: shared.clone(),
            phase: Phase::Idle,
            active: None,
            xin: None,
            xout: None,
            ctl: VecDeque::new(),
            ctl_busy: false,
            after_ctl: Phase::Idle,
            startup: VecDeque::new(),
            sensing: None,
            tag: 0,
        };
        (b, MscHandle(shared))
    }

    fn error(&self, e: String) {
        self.shared.borrow_mut().status.errors.push(e);
    }

    fn start(&mut self, e: Eps, tag: u32, purpose: Purpose, cmd: Command) {
        let (data_len, dir_in) = match &cmd.dir {
            DataDir::None => (0, false),
            DataDir::In(n) => (*n, true),
            DataDir::Out(d) => (d.len() as u32, false),
        };
        let cbw = Cbw {
            tag,
            data_len,
            dir_in,
            lun: 0,
            cb: cmd.cdb.clone(),
        };
        self.xout = Some(OutXfer::new(e.ep_out, e.maxp_out, cbw.encode().to_vec()));
        self.active = Some(Active {
            tag,
            purpose,
            cmd,
            data: Vec::new(),
        });
        self.phase = Phase::Cbw;
    }

    fn csw_stage(&mut self, e: Eps, retried: bool) -> Phase {
        self.xin = Some(InXfer::new(e.ep_in, e.maxp_in, CSW_LEN));
        Phase::Csw { retried }
    }

    /// Clear a halted endpoint, then go on to `then` (BOT §6.7.2, §6.7.3).
    fn clear_then(&mut self, ep: u8, then: Phase) {
        self.ctl.push_back(Ctl::ClearHalt(ep));
        self.after_ctl = then;
    }

    /// Reset recovery (BOT §5.3.4): the class reset, then CLEAR_FEATURE(ENDPOINT_HALT) on
    /// bulk IN and bulk OUT; the command ends with `outcome`.
    fn reset_recovery(&mut self, e: Eps, outcome: Outcome) {
        self.ctl.extend([
            Ctl::Reset,
            Ctl::ClearHalt(e.ep_in),
            Ctl::ClearHalt(e.ep_out),
        ]);
        self.after_ctl = Phase::Idle;
        self.phase = Phase::Idle;
        self.xin = None;
        self.xout = None;
        self.finish(outcome, 0, None);
    }

    /// The active command is over.
    fn finish(&mut self, outcome: Outcome, residue: u32, sense: Option<Sense>) {
        let Some(a) = self.active.take() else { return };
        self.phase = Phase::Idle;
        let c = Completion {
            tag: a.tag,
            outcome,
            data: a.data,
            residue,
            sense,
        };
        if a.purpose == Purpose::Sense {
            let Some((p, mut failed)) = self.sensing.take() else {
                return;
            };
            if c.outcome == Outcome::Passed {
                failed.sense = Sense::parse(&c.data);
            }
            self.deliver(p, failed);
            return;
        }
        if c.outcome == Outcome::Failed {
            // CSW status 1: ask why (SPC-4 §5.11, the host retrieves sense after CHECK CONDITION)
            self.sensing = Some((a.purpose, c));
            self.startup.push_front(Purpose::Sense);
            return;
        }
        self.deliver(a.purpose, c);
    }

    fn deliver(&mut self, purpose: Purpose, c: Completion) {
        let ok = c.outcome == Outcome::Passed;
        let mut s = self.shared.borrow_mut();
        match purpose {
            Purpose::User => s.done.push(c),
            Purpose::Inquiry if ok => s.status.inquiry = Inquiry::parse(&c.data),
            Purpose::ReadCapacity if ok => s.status.capacity = Capacity::parse(&c.data),
            Purpose::ModeSense if ok => s.status.write_protected = scsi::write_protected(&c.data),
            Purpose::Tur(_) if ok => {}
            Purpose::Tur(n) if n + 1 < TUR_TRIES => self.startup.push_front(Purpose::Tur(n + 1)),
            p => s
                .status
                .errors
                .push(format!("{p:?}: {:?} {:?}", c.outcome, c.sense)),
        }
    }

    /// Run the current command as far as the bus lets it. `Some(delay)` to come back.
    fn step(&mut self, e: Eps, io: &mut BulkIo<'_>) -> Option<u64> {
        let t = io.timing();
        for _ in 0..8 {
            if !self.ctl.is_empty() {
                return Some(t.retry_ns);
            }
            match self.phase {
                Phase::Idle => {
                    if let Some(p) = self.startup.pop_front() {
                        self.tag = self.tag.wrapping_add(1) & 0x7fff_ffff;
                        self.start(e, self.tag, p, p.command());
                        continue;
                    }
                    let next = {
                        let mut s = self.shared.borrow_mut();
                        s.status.ready = true;
                        s.submitted.pop_front()
                    };
                    let Some((tag, cmd)) = next else {
                        return Some(t.idle_ns);
                    };
                    self.start(e, tag, Purpose::User, cmd);
                }
                Phase::Cbw => match self.xout.as_mut().expect("cbw").step(io) {
                    XferStep::Done => {
                        let dir = self.active.as_ref().expect("active").cmd.dir.clone();
                        self.phase = match dir {
                            DataDir::None => self.csw_stage(e, false),
                            DataDir::In(n) => {
                                self.xin = Some(InXfer::new(e.ep_in, e.maxp_in, n as usize));
                                Phase::DataIn
                            }
                            DataDir::Out(d) => {
                                self.xout = Some(OutXfer::new(e.ep_out, e.maxp_out, d));
                                Phase::DataOut
                            }
                        };
                    }
                    XferStep::Pending => return Some(t.retry_ns),
                    // a device stalls a CBW it finds not valid or not meaningful (BOT §6.6.1)
                    XferStep::Stalled => self.reset_recovery(e, Outcome::PhaseError),
                    XferStep::Failed => self.finish(Outcome::Transport("CBW".into()), 0, None),
                },
                Phase::DataIn => {
                    let x = self.xin.as_mut().expect("data in");
                    let st = x.step(io);
                    let d = std::mem::take(&mut x.buf);
                    match st {
                        XferStep::Done => {
                            self.active.as_mut().expect("active").data = d;
                            self.phase = self.csw_stage(e, false);
                        }
                        XferStep::Pending => {
                            self.xin.as_mut().expect("data in").buf = d;
                            return Some(t.retry_ns);
                        }
                        XferStep::Stalled => {
                            self.active.as_mut().expect("active").data = d;
                            self.phase = Phase::Idle;
                            let csw = self.csw_stage(e, false);
                            self.clear_then(e.ep_in, csw);
                        }
                        XferStep::Failed => {
                            self.finish(Outcome::Transport("data in".into()), 0, None)
                        }
                    }
                }
                Phase::DataOut => match self.xout.as_mut().expect("data out").step(io) {
                    XferStep::Done => self.phase = self.csw_stage(e, false),
                    XferStep::Pending => return Some(t.retry_ns),
                    XferStep::Stalled => {
                        self.phase = Phase::Idle;
                        let csw = self.csw_stage(e, false);
                        self.clear_then(e.ep_out, csw);
                    }
                    XferStep::Failed => self.finish(Outcome::Transport("data out".into()), 0, None),
                },
                Phase::Csw { retried } => {
                    let x = self.xin.as_mut().expect("csw");
                    let st = x.step(io);
                    let b = x.buf.clone();
                    match st {
                        XferStep::Done => {
                            let tag = self.active.as_ref().expect("active").tag;
                            match Csw::decode(&b).filter(|c| c.tag == tag) {
                                Some(c) if c.status == STATUS_PASSED => {
                                    self.finish(Outcome::Passed, c.residue, None)
                                }
                                Some(c) if c.status == STATUS_FAILED => {
                                    self.finish(Outcome::Failed, c.residue, None)
                                }
                                // phase error, or a status BOT Table 5.3 reserves (§6.3.2: not
                                // meaningful): reset recovery
                                Some(_) => self.reset_recovery(e, Outcome::PhaseError),
                                None => self.reset_recovery(
                                    e,
                                    Outcome::Transport(format!("invalid CSW ({} bytes)", b.len())),
                                ),
                            }
                        }
                        XferStep::Pending => return Some(t.retry_ns),
                        // BOT §6.7.2: clear the halt and read the CSW once more, then give up
                        XferStep::Stalled if !retried => {
                            self.phase = Phase::Idle;
                            let csw = self.csw_stage(e, true);
                            self.clear_then(e.ep_in, csw);
                        }
                        XferStep::Stalled => self.reset_recovery(e, Outcome::PhaseError),
                        XferStep::Failed => self.finish(Outcome::Transport("CSW".into()), 0, None),
                    }
                }
            }
        }
        Some(t.retry_ns)
    }
}

impl ClassBridge for MscBridge {
    fn name(&self) -> &str {
        "msc-bot"
    }

    fn bind(&mut self, config: &Configuration) -> Vec<u8> {
        let i = config.interfaces.iter().find(|i| {
            i.alternate == 0
                && i.class == CLASS_MSC
                && i.subclass == SUBCLASS_SCSI
                && i.protocol == PROTOCOL_BOT
        });
        let Some(i) = i else { return Vec::new() };
        let (Some(bi), Some(bo)) = (
            i.endpoint(TransferType::Bulk, true),
            i.endpoint(TransferType::Bulk, false),
        ) else {
            return Vec::new();
        };
        self.eps = Some(Eps {
            iface: i.number,
            ep_in: bi.address,
            ep_out: bo.address,
            maxp_in: bi.max_packet,
            maxp_out: bo.max_packet,
        });
        self.ctl = VecDeque::from([Ctl::GetMaxLun]);
        self.startup = VecDeque::from([
            Purpose::Inquiry,
            Purpose::Tur(0),
            Purpose::ReadCapacity,
            Purpose::ModeSense,
        ]);
        self.shared.borrow_mut().status = MscStatus {
            interface: Some(i.number),
            ..MscStatus::default()
        };
        vec![i.number]
    }

    fn unbind(&mut self) {
        self.eps = None;
        self.phase = Phase::Idle;
        // the front end's commands in flight or queued end now: the device is gone
        let mut user: Vec<u32> = self
            .active
            .take()
            .filter(|a| a.purpose == Purpose::User)
            .map(|a| a.tag)
            .into_iter()
            .collect();
        if let Some((Purpose::User, c)) = self.sensing.take() {
            user.push(c.tag);
        }
        {
            let mut s = self.shared.borrow_mut();
            user.extend(s.submitted.drain(..).map(|(tag, _)| tag));
            for tag in user {
                s.done.push(Completion {
                    tag,
                    outcome: Outcome::Transport(DETACHED.into()),
                    data: Vec::new(),
                    residue: 0,
                    sense: None,
                });
            }
        }
        self.xin = None;
        self.xout = None;
        self.ctl.clear();
        self.ctl_busy = false;
        self.after_ctl = Phase::Idle;
        self.startup.clear();
        self.sensing = None;
        let mut s = self.shared.borrow_mut();
        s.status.interface = None;
        s.status.ready = false;
    }

    fn next_control(&mut self) -> Option<ControlRequest> {
        let e = self.eps?;
        if self.ctl_busy {
            return None;
        }
        let setup = match *self.ctl.front()? {
            Ctl::GetMaxLun => SetupPacket::class_interface(true, GET_MAX_LUN, 0, e.iface, 1),
            Ctl::Reset => SetupPacket::class_interface(false, BOT_RESET, 0, e.iface, 0),
            Ctl::ClearHalt(ep) => SetupPacket::clear_halt(ep),
        };
        self.ctl_busy = true;
        Some(ControlRequest::new(setup))
    }

    fn control_done(&mut self, result: ControlResult) {
        self.ctl_busy = false;
        let Some(c) = self.ctl.pop_front() else {
            return;
        };
        match (c, result) {
            (Ctl::GetMaxLun, Ok(d)) => {
                self.shared.borrow_mut().status.max_lun = d.first().copied().unwrap_or(0)
            }
            // BOT §3.2: a device without multiple LUNs may STALL it
            (Ctl::GetMaxLun, Err(ControlError::Stall)) => {}
            (_, Ok(_)) => {}
            (c, Err(x)) => self.error(format!("{c:?}: {x:?}")),
        }
        if self.ctl.is_empty() {
            self.phase = self.after_ctl;
            self.after_ctl = Phase::Idle;
        }
    }

    fn poll(&mut self, io: &mut BulkIo<'_>) -> Option<u64> {
        let e = self.eps?;
        self.step(e, io)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"MSC1")?;
        let phase = match self.phase {
            Phase::Idle => 0,
            Phase::Cbw => 1,
            Phase::DataIn => 2,
            Phase::DataOut => 3,
            Phase::Csw { retried: false } => 4,
            Phase::Csw { retried: true } => 5,
        };
        let after = match self.after_ctl {
            Phase::Csw { retried: false } => 4,
            Phase::Csw { retried: true } => 5,
            _ => 0,
        };
        w.put_u8(phase)?;
        w.put_u8(after)?;
        w.put_u32(self.tag)?;
        w.put_u8(u8::from(self.ctl_busy))?;
        w.put_u8(self.ctl.len() as u8)?;
        for c in &self.ctl {
            match c {
                Ctl::GetMaxLun => w.put_u8(0)?,
                Ctl::Reset => w.put_u8(1)?,
                Ctl::ClearHalt(ep) => {
                    w.put_u8(2)?;
                    w.put_u8(*ep)?;
                }
            }
        }
        w.put_u8(self.startup.len() as u8)?;
        for p in &self.startup {
            put_purpose(w, *p)?;
        }
        match &self.active {
            Some(a) => {
                w.put_u8(1)?;
                w.put_u32(a.tag)?;
                put_purpose(w, a.purpose)?;
                put_command(w, &a.cmd)?;
                put_vec(w, &a.data)?;
            }
            None => w.put_u8(0)?,
        }
        match &self.xin {
            Some(x) => {
                w.put_u8(1)?;
                x.snapshot(w)?;
            }
            None => w.put_u8(0)?,
        }
        match &self.xout {
            Some(x) => {
                w.put_u8(1)?;
                x.snapshot(w)?;
            }
            None => w.put_u8(0)?,
        }
        match &self.sensing {
            Some((p, c)) => {
                w.put_u8(1)?;
                put_purpose(w, *p)?;
                put_completion(w, c)?;
            }
            None => w.put_u8(0)?,
        }
        let s = self.shared.borrow();
        w.put_u8(s.status.max_lun)?;
        w.put_u8(u8::from(s.status.ready))?;
        w.put_u32(s.next_tag)?;
        w.put_u32(s.submitted.len() as u32)?;
        for (tag, c) in &s.submitted {
            w.put_u32(*tag)?;
            put_command(w, c)?;
        }
        w.put_u32(s.done.len() as u32)?;
        for c in &s.done {
            put_completion(w, c)?;
        }
        // inquiry, capacity and mode sense are read again from their raw forms
        put_vec(
            w,
            &s.status
                .inquiry
                .as_ref()
                .map(raw_inquiry)
                .unwrap_or_default(),
        )?;
        match s.status.capacity {
            Some(c) => {
                w.put_u8(1)?;
                w.put_u32(c.last_lba)?;
                w.put_u32(c.block_len)?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u8(match s.status.write_protected {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        })
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"MSC1", "msc bridge")?;
        let phase_of = |v: u8| -> std::io::Result<Phase> {
            Ok(match v {
                0 => Phase::Idle,
                1 => Phase::Cbw,
                2 => Phase::DataIn,
                3 => Phase::DataOut,
                4 => Phase::Csw { retried: false },
                5 => Phase::Csw { retried: true },
                _ => return Err(invalid("msc: phase")),
            })
        };
        self.phase = phase_of(r.get_u8()?)?;
        self.after_ctl = phase_of(r.get_u8()?)?;
        self.tag = r.get_u32()?;
        self.ctl_busy = r.get_u8()? != 0;
        let n = r.get_u8()?;
        self.ctl = (0..n)
            .map(|_| {
                Ok(match r.get_u8()? {
                    0 => Ctl::GetMaxLun,
                    1 => Ctl::Reset,
                    2 => Ctl::ClearHalt(r.get_u8()?),
                    _ => return Err(invalid("msc: control")),
                })
            })
            .collect::<std::io::Result<_>>()?;
        let n = r.get_u8()?;
        self.startup = (0..n)
            .map(|_| get_purpose(r))
            .collect::<std::io::Result<_>>()?;
        self.active = if r.get_u8()? != 0 {
            Some(Active {
                tag: r.get_u32()?,
                purpose: get_purpose(r)?,
                cmd: get_command(r)?,
                data: get_vec(r)?,
            })
        } else {
            None
        };
        self.xin = if r.get_u8()? != 0 {
            Some(InXfer::restore(r)?)
        } else {
            None
        };
        self.xout = if r.get_u8()? != 0 {
            Some(OutXfer::restore(r)?)
        } else {
            None
        };
        self.sensing = if r.get_u8()? != 0 {
            Some((get_purpose(r)?, get_completion(r)?))
        } else {
            None
        };
        let mut s = self.shared.borrow_mut();
        s.status.max_lun = r.get_u8()?;
        s.status.ready = r.get_u8()? != 0;
        s.next_tag = r.get_u32()?;
        let n = r.get_u32()? as usize;
        if n > 1 << 16 {
            return Err(invalid("msc: queue"));
        }
        s.submitted = (0..n)
            .map(|_| Ok((r.get_u32()?, get_command(r)?)))
            .collect::<std::io::Result<_>>()?;
        let n = r.get_u32()? as usize;
        if n > 1 << 16 {
            return Err(invalid("msc: completions"));
        }
        s.done = (0..n)
            .map(|_| get_completion(r))
            .collect::<std::io::Result<_>>()?;
        s.status.inquiry = Inquiry::parse(&get_vec(r)?);
        s.status.capacity = if r.get_u8()? != 0 {
            Some(Capacity {
                last_lba: r.get_u32()?,
                block_len: r.get_u32()?,
            })
        } else {
            None
        };
        s.status.write_protected = match r.get_u8()? {
            0 => None,
            v => Some(v == 2),
        };
        Ok(())
    }
}

fn raw_inquiry(i: &Inquiry) -> Vec<u8> {
    let mut b = vec![0u8; 36];
    b[0] = i.peripheral_type;
    b[1] = if i.removable { 0x80 } else { 0 };
    b[2] = i.version;
    for (range, s) in [
        (8..16, &i.vendor),
        (16..32, &i.product),
        (32..36, &i.revision),
    ] {
        let f = &mut b[range];
        f.fill(b' ');
        let n = s.len().min(f.len());
        f[..n].copy_from_slice(&s.as_bytes()[..n]);
    }
    b
}

fn put_purpose(w: &mut dyn Write, p: Purpose) -> std::io::Result<()> {
    let (k, n) = p.code();
    w.put_u8(k)?;
    w.put_u8(n)
}

fn get_purpose(r: &mut dyn Read) -> std::io::Result<Purpose> {
    let k = r.get_u8()?;
    let n = r.get_u8()?;
    Purpose::from_code(k, n)
}

fn put_command(w: &mut dyn Write, c: &Command) -> std::io::Result<()> {
    put_vec(w, &c.cdb)?;
    match &c.dir {
        DataDir::None => w.put_u8(0),
        DataDir::In(n) => {
            w.put_u8(1)?;
            w.put_u32(*n)
        }
        DataDir::Out(d) => {
            w.put_u8(2)?;
            put_vec(w, d)
        }
    }
}

fn get_command(r: &mut dyn Read) -> std::io::Result<Command> {
    let cdb = get_vec(r)?;
    let dir = match r.get_u8()? {
        0 => DataDir::None,
        1 => DataDir::In(r.get_u32()?),
        2 => DataDir::Out(get_vec(r)?),
        _ => return Err(invalid("msc: data direction")),
    };
    Ok(Command { cdb, dir })
}

fn put_completion(w: &mut dyn Write, c: &Completion) -> std::io::Result<()> {
    w.put_u32(c.tag)?;
    match &c.outcome {
        Outcome::Passed => w.put_u8(0)?,
        Outcome::Failed => w.put_u8(1)?,
        Outcome::PhaseError => w.put_u8(2)?,
        Outcome::Transport(s) => {
            w.put_u8(3)?;
            put_vec(w, s.as_bytes())?;
        }
    }
    put_vec(w, &c.data)?;
    w.put_u32(c.residue)?;
    match c.sense {
        Some(s) => {
            w.put_u8(1)?;
            w.write_all(&[s.key, s.asc, s.ascq])
        }
        None => w.put_u8(0),
    }
}

fn get_completion(r: &mut dyn Read) -> std::io::Result<Completion> {
    let tag = r.get_u32()?;
    let outcome = match r.get_u8()? {
        0 => Outcome::Passed,
        1 => Outcome::Failed,
        2 => Outcome::PhaseError,
        3 => Outcome::Transport(String::from_utf8_lossy(&get_vec(r)?).into_owned()),
        _ => return Err(invalid("msc: outcome")),
    };
    let data = get_vec(r)?;
    let residue = r.get_u32()?;
    let sense = if r.get_u8()? != 0 {
        Some(Sense {
            key: r.get_u8()?,
            asc: r.get_u8()?,
            ascq: r.get_u8()?,
        })
    } else {
        None
    };
    Ok(Completion {
        tag,
        outcome,
        data,
        residue,
        sense,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbw_codec() {
        let c = Cbw {
            tag: 0x1234_5678,
            data_len: 1024,
            dir_in: true,
            lun: 0,
            cb: scsi::read10(0x0102_0304, 2),
        };
        let b = c.encode();
        assert_eq!(&b[..4], b"USBC");
        assert_eq!(&b[4..15], [0x78, 0x56, 0x34, 0x12, 0, 4, 0, 0, 0x80, 0, 10]);
        assert_eq!(&b[15..25], [0x28, 0, 1, 2, 3, 4, 0, 0, 2, 0]);
        assert_eq!(&b[25..], [0; 6]);
        assert_eq!(Cbw::decode(&b), Some(c));
        let mut bad = b;
        bad[12] = 0x81; // a reserved flag bit
        assert_eq!(Cbw::decode(&bad), None, "not meaningful (BOT §6.2.2)");
        let mut bad = b;
        bad[14] = 0;
        assert_eq!(Cbw::decode(&bad), None, "no command block");
        assert_eq!(Cbw::decode(&b[..30]), None, "not 31 bytes (BOT §6.2.1)");
    }

    #[test]
    fn csw_codec() {
        let c = Csw {
            tag: 7,
            residue: 512,
            status: STATUS_FAILED,
        };
        let b = c.encode();
        assert_eq!(b, [b'U', b'S', b'B', b'S', 7, 0, 0, 0, 0, 2, 0, 0, 1]);
        assert_eq!(Csw::decode(&b), Some(c));
        let mut bad = b;
        bad[3] = b'C';
        assert_eq!(Csw::decode(&bad), None, "signature (BOT §6.3.1)");
        assert_eq!(Csw::decode(&b[..12]), None, "size");
    }

    #[test]
    fn scsi_blocks_and_data() {
        assert_eq!(scsi::inquiry(36), [0x12, 0, 0, 0, 36, 0], "EVPD 0");
        assert_eq!(scsi::write10(9, 0x0102), [0x2a, 0, 0, 0, 0, 9, 0, 1, 2, 0]);
        assert_eq!(scsi::mode_sense6(0x3f, 192), [0x1a, 0x08, 0x3f, 0, 192, 0]);
        assert_eq!(scsi::read_capacity10().len(), 10);
        let cap = Capacity::parse(&[0, 0, 0x0f, 0xff, 0, 0, 2, 0]).unwrap();
        assert_eq!((cap.blocks(), cap.block_len), (4096, 512));
        let mut sense = [0u8; 18];
        sense[0] = 0x70;
        sense[2] = scsi::ILLEGAL_REQUEST;
        sense[12] = 0x21;
        assert_eq!(
            Sense::parse(&sense),
            Some(Sense {
                key: 5,
                asc: 0x21,
                ascq: 0
            })
        );
        sense[0] = 0x72; // descriptor format: not parsed
        assert_eq!(Sense::parse(&sense), None);
        assert_eq!(scsi::write_protected(&[3, 0, 0x80, 0]), Some(true));
        let i = Inquiry {
            peripheral_type: 0,
            removable: true,
            version: 6,
            vendor: "EMU".into(),
            product: "DISK".into(),
            revision: "1".into(),
        };
        assert_eq!(Inquiry::parse(&raw_inquiry(&i)), Some(i));
    }
}
