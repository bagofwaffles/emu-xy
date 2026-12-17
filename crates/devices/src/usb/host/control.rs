//! Control transfers on endpoint 0, as the host runs them (USB 2.0 §8.5.3, §9.3, §9.4).
//!
//! A transfer is a SETUP stage, an optional data stage of `wMaxPacketSize0` packets, and a status
//! stage in the opposite direction (a zero-length packet). The engine is a state machine the host
//! steps once per poll: every stage that the device does not answer yet (NAK) leaves it where it
//! is, to be retried on the next poll.

use super::{get_vec, put_vec};
use crate::usb::peer::{Handshake, HostPort, InResponse};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::io::{Read, Write};

/// `bmRequestType` direction bit: device to host (USB 2.0 Table 9-2).
pub const DIR_IN: u8 = 0x80;
/// `bmRequestType` type: class (USB 2.0 Table 9-2).
pub const TYPE_CLASS: u8 = 0x20;
/// `bmRequestType` recipient: interface.
pub const RECIP_INTERFACE: u8 = 0x01;
/// `bmRequestType` recipient: endpoint.
pub const RECIP_ENDPOINT: u8 = 0x02;

/// Standard request codes (USB 2.0 Table 9-4).
pub const CLEAR_FEATURE: u8 = 1;
pub const SET_ADDRESS: u8 = 5;
pub const GET_DESCRIPTOR: u8 = 6;
pub const SET_CONFIGURATION: u8 = 9;
pub const SET_INTERFACE: u8 = 11;
/// Feature selector `ENDPOINT_HALT` (USB 2.0 Table 9-6).
pub const ENDPOINT_HALT: u16 = 0;

/// Descriptor types (USB 2.0 Table 9-5).
pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIGURATION: u8 = 2;

/// A whole control transfer was not done this long after its SETUP (USB 2.0 §9.2.6.4 gives
/// 5 s as the upper limit for any request).
pub const CONTROL_TIMEOUT_NS: u64 = 5_000_000_000;

/// The eight bytes of a SETUP packet (USB 2.0 §9.3, Table 9-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetupPacket {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl SetupPacket {
    /// The wire bytes, little-endian fields.
    pub fn encode(&self) -> [u8; 8] {
        let v = self.value.to_le_bytes();
        let i = self.index.to_le_bytes();
        let l = self.length.to_le_bytes();
        [
            self.request_type,
            self.request,
            v[0],
            v[1],
            i[0],
            i[1],
            l[0],
            l[1],
        ]
    }

    pub fn decode(b: [u8; 8]) -> SetupPacket {
        SetupPacket {
            request_type: b[0],
            request: b[1],
            value: u16::from_le_bytes([b[2], b[3]]),
            index: u16::from_le_bytes([b[4], b[5]]),
            length: u16::from_le_bytes([b[6], b[7]]),
        }
    }

    /// The data stage runs device to host.
    pub fn is_in(&self) -> bool {
        self.request_type & DIR_IN != 0
    }

    /// GET_DESCRIPTOR (USB 2.0 §9.4.3): `wValue` is type in the high byte, index in the low.
    pub fn get_descriptor(ty: u8, index: u8, length: u16) -> SetupPacket {
        SetupPacket {
            request_type: DIR_IN,
            request: GET_DESCRIPTOR,
            value: u16::from(ty) << 8 | u16::from(index),
            index: 0,
            length,
        }
    }

    /// SET_ADDRESS (USB 2.0 §9.4.6).
    pub fn set_address(addr: u8) -> SetupPacket {
        SetupPacket {
            request_type: 0,
            request: SET_ADDRESS,
            value: u16::from(addr & 0x7f),
            index: 0,
            length: 0,
        }
    }

    /// SET_CONFIGURATION (USB 2.0 §9.4.7).
    pub fn set_configuration(value: u8) -> SetupPacket {
        SetupPacket {
            request_type: 0,
            request: SET_CONFIGURATION,
            value: u16::from(value),
            index: 0,
            length: 0,
        }
    }

    /// SET_INTERFACE: select alternate setting `alt` of interface `iface` (USB 2.0 §9.4.10).
    pub fn set_interface(iface: u8, alt: u8) -> SetupPacket {
        SetupPacket {
            request_type: RECIP_INTERFACE,
            request: SET_INTERFACE,
            value: u16::from(alt),
            index: u16::from(iface),
            length: 0,
        }
    }

    /// A class request to endpoint address `ep`.
    pub fn class_endpoint(dir_in: bool, request: u8, value: u16, ep: u8, length: u16) -> Self {
        SetupPacket {
            request_type: if dir_in { DIR_IN } else { 0 } | TYPE_CLASS | RECIP_ENDPOINT,
            request,
            value,
            index: u16::from(ep),
            length,
        }
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT) on endpoint address `ep` (USB 2.0 §9.4.1, §9.4.5).
    pub fn clear_halt(ep: u8) -> SetupPacket {
        SetupPacket {
            request_type: RECIP_ENDPOINT,
            request: CLEAR_FEATURE,
            value: ENDPOINT_HALT,
            index: u16::from(ep),
            length: 0,
        }
    }

    /// A class request to interface `iface`.
    pub fn class_interface(dir_in: bool, request: u8, value: u16, iface: u8, length: u16) -> Self {
        SetupPacket {
            request_type: if dir_in { DIR_IN } else { 0 } | TYPE_CLASS | RECIP_INTERFACE,
            request,
            value,
            index: u16::from(iface),
            length,
        }
    }
}

/// A control request: the SETUP packet and, for an OUT data stage, its data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlRequest {
    pub setup: SetupPacket,
    pub data: Vec<u8>,
}

impl ControlRequest {
    pub fn new(setup: SetupPacket) -> ControlRequest {
        ControlRequest {
            setup,
            data: Vec::new(),
        }
    }

    pub fn with_data(setup: SetupPacket, data: Vec<u8>) -> ControlRequest {
        ControlRequest { setup, data }
    }
}

/// Why a control transfer failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    /// The device answered a stage with STALL: the request is not supported (USB 2.0 §8.5.3.4).
    Stall,
    /// The device did not answer (detached, or not at that address).
    NoResponse,
    /// The transfer did not finish in [`CONTROL_TIMEOUT_NS`].
    Timeout,
}

/// The data an IN request returned (empty for OUT and no-data requests), or the failure.
pub type ControlResult = Result<Vec<u8>, ControlError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Setup,
    DataIn,
    DataOut,
    StatusIn,
    StatusOut,
}

/// One control transfer in progress.
#[derive(Clone, Debug)]
pub struct ControlXfer {
    req: ControlRequest,
    stage: Stage,
    /// IN: bytes received so far. OUT: bytes of `req.data` sent so far, as `buf.len()`.
    buf: Vec<u8>,
    sent: usize,
    started: u64,
}

/// What a step did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The device has not answered the current stage yet.
    Pending,
    /// The transfer ended.
    Done(ControlResult),
}

impl ControlXfer {
    pub fn new(req: ControlRequest, now: u64) -> ControlXfer {
        ControlXfer {
            req,
            stage: Stage::Setup,
            buf: Vec::new(),
            sent: 0,
            started: now,
        }
    }

    pub fn request(&self) -> &ControlRequest {
        &self.req
    }

    /// Run the transfer as far as the device lets it go now.
    pub fn step(&mut self, port: &mut dyn HostPort, addr: u8, maxp0: u16) -> Step {
        let maxp0 = usize::from(maxp0.max(8));
        if port.now_ns().saturating_sub(self.started) > CONTROL_TIMEOUT_NS {
            return Step::Done(Err(ControlError::Timeout));
        }
        // bounded: a stage either moves on or returns
        for _ in 0..1024 {
            match self.stage {
                Stage::Setup => match port.setup(addr, self.req.setup.encode()) {
                    Handshake::Ack => {
                        let len = usize::from(self.req.setup.length);
                        self.stage = match (self.req.setup.is_in(), len) {
                            (_, 0) => Stage::StatusIn,
                            (true, _) => Stage::DataIn,
                            (false, _) => Stage::DataOut,
                        };
                    }
                    // a device must accept SETUP (USB 2.0 §8.5.3); anything else is an error
                    Handshake::Nak | Handshake::Stall | Handshake::NoResponse => {
                        return Step::Done(Err(ControlError::NoResponse))
                    }
                },
                Stage::DataIn => match port.in_token(addr, 0) {
                    InResponse::Data(d) => {
                        let want = usize::from(self.req.setup.length);
                        let short = d.len() < maxp0;
                        self.buf.extend_from_slice(&d);
                        self.buf.truncate(want);
                        // the data stage ends with a short packet or wLength bytes (§8.5.3.2)
                        if short || self.buf.len() >= want {
                            self.stage = Stage::StatusOut;
                        }
                    }
                    InResponse::Nak => return Step::Pending,
                    InResponse::Stall => return Step::Done(Err(ControlError::Stall)),
                    InResponse::NoResponse => return Step::Done(Err(ControlError::NoResponse)),
                },
                Stage::DataOut => {
                    let want = usize::from(self.req.setup.length).min(self.req.data.len());
                    let end = (self.sent + maxp0).min(want);
                    match port.out_token(addr, 0, &self.req.data[self.sent..end]) {
                        Handshake::Ack => {
                            self.sent = end;
                            if self.sent >= want {
                                self.stage = Stage::StatusIn;
                            }
                        }
                        Handshake::Nak => return Step::Pending,
                        Handshake::Stall => return Step::Done(Err(ControlError::Stall)),
                        Handshake::NoResponse => return Step::Done(Err(ControlError::NoResponse)),
                    }
                }
                Stage::StatusIn => match port.in_token(addr, 0) {
                    InResponse::Data(_) => return Step::Done(Ok(Vec::new())),
                    InResponse::Nak => return Step::Pending,
                    InResponse::Stall => return Step::Done(Err(ControlError::Stall)),
                    InResponse::NoResponse => return Step::Done(Err(ControlError::NoResponse)),
                },
                Stage::StatusOut => match port.out_token(addr, 0, &[]) {
                    Handshake::Ack => return Step::Done(Ok(std::mem::take(&mut self.buf))),
                    Handshake::Nak => return Step::Pending,
                    Handshake::Stall => return Step::Done(Err(ControlError::Stall)),
                    Handshake::NoResponse => return Step::Done(Err(ControlError::NoResponse)),
                },
            }
        }
        Step::Pending
    }

    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(&self.req.setup.encode())?;
        put_vec(w, &self.req.data)?;
        w.put_u8(self.stage as u8)?;
        put_vec(w, &self.buf)?;
        w.put_u32(self.sent as u32)?;
        w.put_u64(self.started)
    }

    pub fn restore(r: &mut dyn Read) -> std::io::Result<ControlXfer> {
        let mut s = [0u8; 8];
        r.read_exact_into(&mut s)?;
        let data = get_vec(r)?;
        let stage = match r.get_u8()? {
            0 => Stage::Setup,
            1 => Stage::DataIn,
            2 => Stage::DataOut,
            3 => Stage::StatusIn,
            4 => Stage::StatusOut,
            _ => return Err(invalid("usb host: control stage")),
        };
        Ok(ControlXfer {
            req: ControlRequest::with_data(SetupPacket::decode(s), data),
            stage,
            buf: get_vec(r)?,
            sent: r.get_u32()? as usize,
            started: r.get_u64()?,
        })
    }
}
