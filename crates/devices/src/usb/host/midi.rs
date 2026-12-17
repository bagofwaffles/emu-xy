//! The USB-MIDI bridge: MIDI event packets between in-memory queues and the device's
//! MIDIStreaming interface.
//!
//! Sources: USB-MIDI 1.0 (Universal Serial Bus Device Class Definition for MIDI Devices, release
//! 1.0): §3.2.2 and §6.1 (a MIDIStreaming interface, Audio class 01 subclass 03, beside an Audio
//! Control interface, subclass 01), §4 (the 32-bit USB-MIDI event packet: a Cable Number and a
//! Code Index Number in byte 0, then up to three MIDI bytes, Table 4-1 for the CINs and how many
//! MIDI bytes each carries), §6.2.1 (the bulk data endpoints).
//!
//! // observed: the firmware's class-descriptor builder gets the OUT jack's source pins wrong
//! beyond the first; this build has one pin, but the bridge does not
//! read the jack descriptors at all. It binds by class codes and uses the MIDIStreaming
//! interface's bulk endpoints, and cable numbers pass through as they are.
//!
//! Packets go out on bulk OUT as they are queued (up to a packet's worth per transfer); bulk IN
//! is polled and every 4-byte packet in a transfer is queued, except reserved CINs 0 and 1,
//! which carry nothing (USB-MIDI 1.0 Table 4-1). All-zero words, the padding some devices put
//! at the end of a transfer, are CIN 0 and are dropped with them.

use super::control::{ControlRequest, ControlResult, SetupPacket};
use super::desc::{Configuration, TransferType};
use super::{BulkIo, ClassBridge, OutXfer, XferStep};
use crate::usb::peer::InResponse;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// Audio class and its subclasses (Audio 1.0 Appendix A.1, A.2; USB-MIDI 1.0 §A.1).
pub const CLASS_AUDIO: u8 = 0x01;
pub const SUBCLASS_AUDIOCONTROL: u8 = 0x01;
pub const SUBCLASS_MIDISTREAMING: u8 = 0x03;

/// One USB-MIDI event packet (USB-MIDI 1.0 §4, Figure 4-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MidiPacket(pub [u8; 4]);

impl MidiPacket {
    pub fn new(cable: u8, cin: u8, midi: [u8; 3]) -> MidiPacket {
        MidiPacket([(cable & 0xf) << 4 | (cin & 0xf), midi[0], midi[1], midi[2]])
    }
    pub fn cable(&self) -> u8 {
        self.0[0] >> 4
    }
    /// The Code Index Number.
    pub fn cin(&self) -> u8 {
        self.0[0] & 0xf
    }
    /// The MIDI bytes the packet carries (Table 4-1's "MIDI_x Size"); empty for the reserved
    /// CINs 0 and 1.
    pub fn midi(&self) -> &[u8] {
        &self.0[1..1 + cin_len(self.cin())]
    }
}

/// How many MIDI bytes a CIN carries (USB-MIDI 1.0 Table 4-1). CINs 0 and 1 are reserved for
/// future extensions and carry none here.
pub fn cin_len(cin: u8) -> usize {
    match cin & 0xf {
        0 | 1 => 0,
        0x5 | 0xf => 1,
        0x2 | 0x6 | 0xc | 0xd => 2,
        _ => 3,
    }
}

/// Data bytes after a status byte, for a channel or system common message (MIDI 1.0 spec).
fn data_len(status: u8) -> usize {
    match status {
        0xc0..=0xdf => 1,
        0x80..=0xef => 2,
        0xf1 | 0xf3 => 1,
        0xf2 => 2,
        _ => 0,
    }
}

/// A byte stream of MIDI messages as event packets on one cable (USB-MIDI 1.0 §4, Table 4-1):
/// channel messages by their status nibble (CIN 8-E, running status honoured), system common
/// as CIN 2, 3 or 5, SysEx in three-byte CIN 4 packets ended by CIN 5, 6 or 7, real-time
/// bytes as CIN F (they may sit inside a SysEx and do not end it). Bytes that are not part of a
/// message (data bytes with no status to run on, a stray EOX) are dropped. An unfinished
/// message at the end is dropped too.
pub fn encode(cable: u8, bytes: &[u8]) -> Vec<MidiPacket> {
    let mut out = Vec::new();
    let mut running: Option<u8> = None;
    let mut msg: Vec<u8> = Vec::new();
    let mut sysex: Option<Vec<u8>> = None;
    for &b in bytes {
        if b >= 0xf8 {
            out.push(MidiPacket::new(cable, 0xf, [b, 0, 0]));
            continue;
        }
        if let Some(sx) = sysex.as_mut() {
            if b < 0x80 {
                sx.push(b);
                if sx.len() == 3 {
                    out.push(MidiPacket::new(cable, 0x4, [sx[0], sx[1], sx[2]]));
                    sx.clear();
                }
                continue;
            }
            // EOX, or any other status, ends it; only EOX ends it properly
            let mut sx = sysex.take().expect("sysex");
            if b == 0xf7 {
                sx.push(0xf7);
                let cin = 0x4 + sx.len() as u8; // 1, 2, 3 bytes: CIN 5, 6, 7
                sx.resize(3, 0);
                out.push(MidiPacket::new(cable, cin, [sx[0], sx[1], sx[2]]));
                continue;
            }
        }
        match b {
            0xf0 => {
                running = None;
                msg.clear();
                sysex = Some(vec![0xf0]);
            }
            0xf7 => msg.clear(),
            0x80..=0xf7 => {
                running = (b < 0xf0).then_some(b);
                msg.clear();
                msg.push(b);
            }
            _ => {
                if msg.is_empty() {
                    match running {
                        Some(s) => msg.push(s),
                        None => continue,
                    }
                }
                msg.push(b);
            }
        }
        if let Some(&s) = msg.first() {
            if msg.len() == 1 + data_len(s) {
                let cin = match s {
                    0x80..=0xef => s >> 4,
                    0xf1 | 0xf3 => 0x2,
                    0xf2 => 0x3,
                    // F6 tune request, and the undefined F4, F5: one byte
                    _ => 0x5,
                };
                msg.resize(3, 0);
                out.push(MidiPacket::new(cable, cin, [msg[0], msg[1], msg[2]]));
                msg.clear();
            }
        }
    }
    out
}

/// The MIDI bytes of `packets` on `cable`, in order.
pub fn decode(cable: u8, packets: &[MidiPacket]) -> Vec<u8> {
    packets
        .iter()
        .filter(|p| p.cable() == cable)
        .flat_map(|p| p.midi().iter().copied())
        .collect()
}

/// The packets in a bulk IN transfer: every whole 4-byte word but the reserved CINs.
pub fn unpack(data: &[u8]) -> Vec<MidiPacket> {
    let (words, _) = data.as_chunks::<4>();
    words
        .iter()
        .map(|w| MidiPacket(*w))
        .filter(|p| p.cin() > 1)
        .collect()
}

#[derive(Default)]
struct Queues {
    to_device: VecDeque<MidiPacket>,
    from_device: Vec<MidiPacket>,
    interfaces: Vec<u8>,
    errors: Vec<String>,
}

/// The front end's handle on a [`MidiBridge`].
#[derive(Clone)]
pub struct MidiHandle(Rc<RefCell<Queues>>);

impl MidiHandle {
    /// Queue packets for the device. Fire [`crate::usb::input_host_wake`] after.
    pub fn send(&self, packets: &[MidiPacket]) {
        self.0.borrow_mut().to_device.extend(packets);
    }
    /// Queue a MIDI byte stream on `cable` ([`encode`]).
    pub fn send_bytes(&self, cable: u8, bytes: &[u8]) {
        self.send(&encode(cable, bytes));
    }
    /// Every packet the device sent since the last call.
    pub fn receive(&self) -> Vec<MidiPacket> {
        std::mem::take(&mut self.0.borrow_mut().from_device)
    }
    /// Packets still waiting to go to the device.
    pub fn pending(&self) -> usize {
        self.0.borrow().to_device.len()
    }
    /// The interfaces bound (Audio Control, MIDIStreaming), empty when not bound.
    pub fn interfaces(&self) -> Vec<u8> {
        self.0.borrow().interfaces.clone()
    }
    pub fn errors(&self) -> Vec<String> {
        self.0.borrow().errors.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Eps {
    ep_in: u8,
    ep_out: u8,
    maxp_out: u16,
}

const IN_PACKETS: usize = 64;

/// The USB-MIDI class bridge.
pub struct MidiBridge {
    eps: Option<Eps>,
    q: Rc<RefCell<Queues>>,
    out: Option<OutXfer>,
    clear: VecDeque<u8>,
    clearing: bool,
    in_halted: bool,
    out_halted: bool,
}

impl MidiBridge {
    pub fn new() -> (MidiBridge, MidiHandle) {
        let q = Rc::new(RefCell::new(Queues::default()));
        let b = MidiBridge {
            eps: None,
            q: q.clone(),
            out: None,
            clear: VecDeque::new(),
            clearing: false,
            in_halted: false,
            out_halted: false,
        };
        (b, MidiHandle(q))
    }

    fn error(&self, e: String) {
        self.q.borrow_mut().errors.push(e);
    }

    fn halt(&mut self, ep: u8) {
        self.error(format!("bulk {ep:02x}: STALL"));
        self.clear.push_back(ep);
    }
}

impl ClassBridge for MidiBridge {
    fn name(&self) -> &str {
        "usb-midi"
    }

    fn bind(&mut self, config: &Configuration) -> Vec<u8> {
        let ms = config.interfaces.iter().find(|i| {
            i.class == CLASS_AUDIO
                && i.subclass == SUBCLASS_MIDISTREAMING
                && i.endpoint(TransferType::Bulk, true).is_some()
                && i.endpoint(TransferType::Bulk, false).is_some()
        });
        let Some(ms) = ms else { return Vec::new() };
        if ms.alternate != 0 {
            // SET_INTERFACE is not done (the module notes)
            return Vec::new();
        }
        let i = ms.endpoint(TransferType::Bulk, true).expect("in");
        let o = ms.endpoint(TransferType::Bulk, false).expect("out");
        self.eps = Some(Eps {
            ep_in: i.address,
            ep_out: o.address,
            maxp_out: o.max_packet,
        });
        // the Audio Control interface of the same function: the one the IAD groups it with,
        // else the AudioControl interface just before it
        let ac = config
            .associations
            .iter()
            .find(|a| (a.first_interface..a.first_interface + a.count).contains(&ms.number))
            .map(|a| a.first_interface)
            .filter(|&n| n != ms.number)
            .or_else(|| {
                config
                    .interfaces
                    .iter()
                    .find(|i| {
                        i.class == CLASS_AUDIO
                            && i.subclass == SUBCLASS_AUDIOCONTROL
                            && i.number + 1 == ms.number
                    })
                    .map(|i| i.number)
            });
        let mut got: Vec<u8> = ac.into_iter().collect();
        got.push(ms.number);
        self.q.borrow_mut().interfaces = got.clone();
        got
    }

    fn unbind(&mut self) {
        self.eps = None;
        self.out = None;
        self.clear.clear();
        self.clearing = false;
        self.in_halted = false;
        self.out_halted = false;
        self.q.borrow_mut().interfaces.clear();
    }

    fn next_control(&mut self) -> Option<ControlRequest> {
        if self.clearing {
            return None;
        }
        let ep = *self.clear.front()?;
        self.clearing = true;
        Some(ControlRequest::new(SetupPacket::clear_halt(ep)))
    }

    fn control_done(&mut self, result: ControlResult) {
        self.clearing = false;
        let Some(ep) = self.clear.pop_front() else {
            return;
        };
        if let Err(e) = result {
            self.error(format!("CLEAR_FEATURE({ep:02x}): {e:?}"));
        }
        if ep & 0x80 != 0 {
            self.in_halted = false;
        } else {
            self.out_halted = false;
        }
    }

    fn poll(&mut self, io: &mut BulkIo<'_>) -> Option<u64> {
        let e = self.eps?;
        let t = io.timing();
        let mut next = t.idle_ns;
        if !self.out_halted {
            if self.out.is_none() {
                let n = usize::from(e.maxp_out / 4).max(1);
                let mut q = self.q.borrow_mut();
                let k = n.min(q.to_device.len());
                if k > 0 {
                    let d: Vec<u8> = q.to_device.drain(..k).flat_map(|p| p.0).collect();
                    self.out = Some(OutXfer::new(e.ep_out, e.maxp_out, d));
                }
            }
            if let Some(x) = self.out.as_mut() {
                match x.step(io) {
                    XferStep::Done => {
                        self.out = None;
                        if !self.q.borrow().to_device.is_empty() {
                            next = t.retry_ns;
                        }
                    }
                    XferStep::Pending => next = t.retry_ns,
                    XferStep::Stalled => {
                        self.out_halted = true;
                        self.halt(e.ep_out);
                    }
                    XferStep::Failed => {
                        self.out = None;
                        self.error(format!("bulk OUT {:02x}: no answer", e.ep_out));
                    }
                }
            }
        }
        if !self.in_halted {
            for _ in 0..IN_PACKETS {
                match io.in_token(e.ep_in) {
                    InResponse::Data(d) => {
                        self.q.borrow_mut().from_device.extend(unpack(&d));
                        next = next.min(t.retry_ns);
                    }
                    InResponse::Nak | InResponse::NoResponse => break,
                    InResponse::Stall => {
                        self.in_halted = true;
                        self.halt(e.ep_in);
                        break;
                    }
                }
            }
        }
        Some(next)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"MID1")?;
        let q = self.q.borrow();
        w.put_u32(q.to_device.len() as u32)?;
        for p in &q.to_device {
            w.write_all(&p.0)?;
        }
        w.put_u32(q.from_device.len() as u32)?;
        for p in &q.from_device {
            w.write_all(&p.0)?;
        }
        match &self.out {
            Some(x) => {
                w.put_u8(1)?;
                x.snapshot(w)?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u32(self.clear.len() as u32)?;
        for &c in &self.clear {
            w.put_u8(c)?;
        }
        w.put_u8(
            u8::from(self.clearing)
                | u8::from(self.in_halted) << 1
                | u8::from(self.out_halted) << 2,
        )
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"MID1", "midi bridge")?;
        let packets = |r: &mut dyn Read| -> std::io::Result<Vec<MidiPacket>> {
            let n = r.get_u32()? as usize;
            if n > 1 << 20 {
                return Err(invalid("midi: queue"));
            }
            (0..n)
                .map(|_| {
                    let mut b = [0u8; 4];
                    r.read_exact_into(&mut b)?;
                    Ok(MidiPacket(b))
                })
                .collect()
        };
        let to = packets(r)?;
        let from = packets(r)?;
        self.out = if r.get_u8()? != 0 {
            Some(OutXfer::restore(r)?)
        } else {
            None
        };
        let n = r.get_u32()? as usize;
        if n > 16 {
            return Err(invalid("midi: clear queue"));
        }
        self.clear = (0..n).map(|_| r.get_u8()).collect::<Result<_, _>>()?;
        let f = r.get_u8()?;
        self.clearing = f & 1 != 0;
        self.in_halted = f & 2 != 0;
        self.out_halted = f & 4 != 0;
        let mut q = self.q.borrow_mut();
        q.to_device = to.into();
        q.from_device = from;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(b: [u8; 4]) -> MidiPacket {
        MidiPacket(b)
    }

    #[test]
    fn channel_messages_and_running_status() {
        // note on, running status note on, program change, pitch bend on cable 1
        let got = encode(1, &[0x90, 60, 100, 62, 90, 0xc3, 5, 0xe0, 0, 0x40]);
        assert_eq!(
            got,
            [
                p([0x19, 0x90, 60, 100]),
                p([0x19, 0x90, 62, 90]),
                p([0x1c, 0xc3, 5, 0]),
                p([0x1e, 0xe0, 0, 0x40]),
            ]
        );
        assert_eq!(
            decode(1, &got),
            [0x90, 60, 100, 0x90, 62, 90, 0xc3, 5, 0xe0, 0, 0x40]
        );
        assert!(decode(0, &got).is_empty(), "another cable");
    }

    #[test]
    fn sysex_in_three_byte_packets() {
        // Table 4-1: CIN 4 starts or continues, 5/6/7 end with one, two, three bytes
        for (body, last) in [
            (vec![1, 2], p([0x05, 0xf7, 0, 0])),
            (vec![1, 2, 3], p([0x06, 0x03, 0xf7, 0])),
            (vec![1, 2, 3, 4], p([0x07, 0x03, 0x04, 0xf7])),
            (vec![1, 2, 3, 4, 5], p([0x05, 0xf7, 0, 0])),
        ] {
            let mut s = vec![0xf0];
            s.extend(&body);
            s.push(0xf7);
            let got = encode(0, &s);
            assert_eq!(got[0], p([0x04, 0xf0, 1, 2]), "{body:?}");
            assert_eq!(*got.last().unwrap(), last, "{body:?}");
            assert_eq!(decode(0, &got), s, "round trip");
        }
        // the shortest: F0 F7 is one CIN 6 packet
        assert_eq!(encode(0, &[0xf0, 0xf7]), [p([0x06, 0xf0, 0xf7, 0])]);
    }

    #[test]
    fn real_time_and_system_common() {
        let got = encode(
            0,
            &[0xf0, 1, 0xf8, 2, 3, 0xf7, 0xf2, 1, 2, 0xf1, 7, 0xf6, 0xfe],
        );
        assert_eq!(
            got,
            [
                p([0x0f, 0xf8, 0, 0]),
                p([0x04, 0xf0, 1, 2]),
                p([0x06, 3, 0xf7, 0]),
                p([0x03, 0xf2, 1, 2]),
                p([0x02, 0xf1, 7, 0]),
                p([0x05, 0xf6, 0, 0]),
                p([0x0f, 0xfe, 0, 0]),
            ]
        );
        assert_eq!(cin_len(0x0), 0);
        assert_eq!(cin_len(0xb), 3);
        assert_eq!(cin_len(0xd), 2);
    }

    #[test]
    fn stray_bytes_and_padding_are_dropped() {
        assert!(encode(0, &[1, 2, 0xf7, 0x90, 60]).is_empty());
        let d = [
            0x09, 0x90, 60, 1, 0, 0, 0, 0, 0x08, 0x80, 60, 0, 0x01, 1, 2, 3, 0xff,
        ];
        assert_eq!(
            unpack(&d),
            [p([0x09, 0x90, 60, 1]), p([0x08, 0x80, 60, 0])],
            "CIN 0 padding, reserved CIN 1, a partial word"
        );
    }
}
