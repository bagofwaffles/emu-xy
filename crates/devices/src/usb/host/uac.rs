//! USB Audio 1.0 class bridge: the device's AudioStreaming interfaces as two sample streams.
//!
//! Sources: USB Audio Class 1.0 (§4.5 AudioStreaming descriptors, §5.2.3.2.3.1 the sampling
//! frequency control, §3.7.2.2 isochronous synchronisation), the Type I format specification
//! (§2.2.5 the format type descriptor), USB 2.0 §5.12.4.2 (the feedback endpoint) and §9.4.10
//! (SET_INTERFACE). Nothing here comes from teenage engineering's images.
//!
//! **Bind.** Every AudioStreaming interface (class 1, subclass 2) with an alternate setting that
//! has an isochronous endpoint: one with an isochronous OUT endpoint is the playback stream
//! (host to device; an isochronous IN endpoint in the same setting is its feedback endpoint),
//! one with only an isochronous IN endpoint is the capture stream (device to host). The format
//! comes from the setting's Type I format type descriptor (channels, subframe size, the first
//! discrete rate). The bridge claims the AudioStreaming interfaces only; the AudioControl
//! interface is the MIDI bridge's (it groups MIDIStreaming with it).
//!
//! **Start.** For each stream, SET_INTERFACE to the streaming setting, then SET_CUR of the
//! sampling frequency control on its endpoint (bmRequestType 0x22, wValue 0x0100, three bytes
//! of the rate). A stream runs once its SET_INTERFACE is done; a failed SET_CUR is recorded and
//! the stream runs at the descriptor's rate.
//!
//! **Streaming** (in [`ClassBridge::frame`], one transaction per endpoint per service interval,
//! `2^(bInterval-1)` microframes at high speed, no retry):
//! - capture: an IN token; the packet's frames (first two channels) are queued for the front
//!   end ([`UacHandle::take_captured`]), at most [`CAPTURE_MAX`] frames (the oldest are dropped);
//! - playback: an OUT packet of as many frames as the rate gives for the interval, from
//!   [`UacHandle::play`]'s queue, zeros when it runs dry. The rate is the feedback value once
//!   one inside ±25 % of nominal has come in, else the nominal rate;
//! - feedback: an IN token every feedback interval; at high speed four bytes, 16.16 frames per
//!   microframe; at full speed three bytes, 10.14 frames per frame (USB 2.0 §5.12.4.2).
//!
//! **Not modelled.** Several alternate settings per stream (the first with an endpoint is
//! used), rates other than the first discrete one, Type II/III formats, volume and mute
//! controls, the AudioControl interrupt endpoint.

use super::control::{ControlRequest, ControlResult, SetupPacket};
use super::desc::{Configuration, Interface, TransferType, TYPE_CS_INTERFACE};
use super::midi::CLASS_AUDIO;
use super::{get_vec, put_vec, BulkIo, ClassBridge};
use crate::usb::peer::InResponse;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

pub const SUBCLASS_AUDIOSTREAMING: u8 = 0x02;
/// Class-specific AS interface descriptor subtype FORMAT_TYPE (UAC1 Table A-6).
pub const AS_FORMAT_TYPE: u8 = 0x02;
pub const FORMAT_TYPE_I: u8 = 0x01;
/// SET_CUR (UAC1 Table A-9).
pub const SET_CUR: u8 = 0x01;
/// SAMPLING_FREQ_CONTROL in the high byte of wValue (UAC1 Table A-19).
pub const SAMPLING_FREQ_CONTROL: u16 = 0x0100;
/// Captured frames kept for the front end: ten seconds at 44.1 kHz.
pub const CAPTURE_MAX: usize = 441_000;

/// A Type I PCM format (Type I format specification §2.2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub channels: u8,
    /// Bytes per sample (bSubframeSize).
    pub subframe: u8,
    pub bits: u8,
    pub rate: u32,
}

impl Format {
    fn parse(iface: &Interface) -> Option<Format> {
        let d = iface.class_specific.iter().find(|d| {
            d.len() >= 11 && d[1] == TYPE_CS_INTERFACE && d[2] == AS_FORMAT_TYPE && d[3] == 1
        })?;
        let rate = u32::from_le_bytes([d[8], d[9], d[10], 0]);
        (d[4] > 0 && (1..=4).contains(&d[5])).then_some(Format {
            channels: d[4],
            subframe: d[5],
            bits: d[6],
            rate,
        })
    }
    fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * usize::from(self.subframe)
    }
    /// One sample, left-justified to 32 bits.
    fn decode(&self, b: &[u8]) -> i32 {
        let mut v = [0u8; 4];
        let n = usize::from(self.subframe);
        v[4 - n..].copy_from_slice(&b[..n]);
        i32::from_le_bytes(v)
    }
    fn encode(&self, s: i32, out: &mut Vec<u8>) {
        let n = usize::from(self.subframe);
        out.extend_from_slice(&s.to_le_bytes()[4 - n..]);
    }
}

/// Counters for tests and the front end's status line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UacStats {
    /// Capture IN tokens answered with data, and of those the zero-length ones.
    pub in_packets: u64,
    pub in_empty: u64,
    /// Capture IN tokens not answered with data (NAK, STALL, no device).
    pub in_missed: u64,
    pub in_bytes: u64,
    /// The smallest and largest non-empty capture packets.
    pub in_min: u32,
    pub in_max: u32,
    pub captured_dropped: u64,
    pub out_packets: u64,
    pub out_frames: u64,
    /// Playback frames sent as zeros because the queue was empty.
    pub out_silent: u64,
    pub feedback_packets: u64,
    /// The last feedback packet's raw value (little-endian, 3 or 4 bytes).
    pub feedback_raw: Option<u32>,
    /// The microframes in which a transaction was due and a poll came late (lost).
    pub late: u64,
}

#[derive(Default)]
struct Shared {
    captured: VecDeque<[i32; 2]>,
    to_device: VecDeque<[i32; 2]>,
    stats: UacStats,
    errors: Vec<String>,
    interfaces: Vec<u8>,
    capture_format: Option<Format>,
    playback_format: Option<Format>,
    running: (bool, bool),
}

/// The front end's handle on a [`UacBridge`].
#[derive(Clone)]
pub struct UacHandle(Rc<RefCell<Shared>>);

impl UacHandle {
    /// The frames the device sent since the last call (first two channels, left-justified).
    pub fn take_captured(&self) -> Vec<[i32; 2]> {
        self.0.borrow_mut().captured.drain(..).collect()
    }
    /// Queue frames for the device.
    pub fn play(&self, frames: &[[i32; 2]]) {
        self.0.borrow_mut().to_device.extend(frames);
    }
    /// Frames still waiting to go to the device.
    pub fn pending(&self) -> usize {
        self.0.borrow().to_device.len()
    }
    pub fn stats(&self) -> UacStats {
        self.0.borrow().stats.clone()
    }
    pub fn errors(&self) -> Vec<String> {
        self.0.borrow().errors.clone()
    }
    /// The AudioStreaming interfaces bound, empty when not bound.
    pub fn interfaces(&self) -> Vec<u8> {
        self.0.borrow().interfaces.clone()
    }
    /// (capture, playback) formats, when bound.
    pub fn formats(&self) -> (Option<Format>, Option<Format>) {
        let s = self.0.borrow();
        (s.capture_format, s.playback_format)
    }
    /// (capture, playback) streaming.
    pub fn running(&self) -> (bool, bool) {
        self.0.borrow().running
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stream {
    iface: u8,
    alt: u8,
    ep: u8,
    maxp: u16,
    interval: u8,
    format: Format,
    /// The feedback endpoint (playback only): address and bInterval.
    feedback: Option<(u8, u8)>,
}

/// Microframes between transactions of an endpoint with `interval` (USB 2.0 Table 9-13).
fn period(interval: u8, high_speed: bool) -> u64 {
    let p = 1u64 << interval.clamp(1, 16).saturating_sub(1);
    if high_speed {
        p
    } else {
        p * 8
    }
}

/// The USB Audio 1.0 class bridge.
pub struct UacBridge {
    capture: Option<Stream>,
    playback: Option<Stream>,
    /// The start-up requests, in order, built at bind; `done` of them have finished.
    setup: Vec<ControlRequest>,
    done: usize,
    in_flight: bool,
    /// The next microframe each endpoint is due in: capture, playback, feedback.
    next: [u64; 3],
    /// Playback frame accumulator, 16.16.
    acc: u64,
    /// The accepted feedback value, 16.16 frames per microframe.
    fb_q16: Option<u64>,
    s: Rc<RefCell<Shared>>,
}

impl UacBridge {
    pub fn new() -> (UacBridge, UacHandle) {
        let s = Rc::new(RefCell::new(Shared::default()));
        let b = UacBridge {
            capture: None,
            playback: None,
            setup: Vec::new(),
            done: 0,
            in_flight: false,
            next: [0; 3],
            acc: 0,
            fb_q16: None,
            s: s.clone(),
        };
        (b, UacHandle(s))
    }

    fn error(&self, e: String) {
        self.s.borrow_mut().errors.push(e);
    }

    /// Which stream `setup[i]` starts (its SET_INTERFACE), if it is one.
    fn starts(&self, i: usize) -> Option<bool> {
        let r = self.setup.get(i)?;
        if r.setup.request != super::control::SET_INTERFACE {
            return None;
        }
        let iface = r.setup.index as u8;
        Some(self.playback.is_some_and(|p| p.iface == iface))
    }

    fn capture_frame(&mut self, io: &mut BulkIo<'_>, c: Stream) {
        let r = io.in_token(c.ep);
        let mut s = self.s.borrow_mut();
        let InResponse::Data(d) = r else {
            s.stats.in_missed += 1;
            return;
        };
        s.stats.in_packets += 1;
        s.stats.in_bytes += d.len() as u64;
        if d.is_empty() {
            s.stats.in_empty += 1;
            return;
        }
        let n = d.len() as u32;
        s.stats.in_min = if s.stats.in_min == 0 {
            n
        } else {
            s.stats.in_min.min(n)
        };
        s.stats.in_max = s.stats.in_max.max(n);
        let f = c.format;
        let k = usize::from(f.subframe);
        for fr in d.chunks_exact(f.frame_bytes()) {
            let l = f.decode(fr);
            let r = if f.channels > 1 {
                f.decode(&fr[k..])
            } else {
                l
            };
            s.captured.push_back([l, r]);
        }
        let over = s.captured.len().saturating_sub(CAPTURE_MAX);
        if over > 0 {
            s.captured.drain(..over);
            s.stats.captured_dropped += over as u64;
        }
    }

    fn playback_frame(&mut self, io: &mut BulkIo<'_>, p: Stream) {
        let per = period(p.interval, io.timing().high_speed);
        let nominal = u64::from(p.format.rate) * 65_536 / 8_000;
        self.acc += self.fb_q16.unwrap_or(nominal) * per;
        let max = usize::from(p.maxp & 0x7ff) / p.format.frame_bytes().max(1);
        let n = ((self.acc >> 16) as usize).min(max);
        self.acc &= 0xffff;
        let mut data = Vec::with_capacity(n * p.format.frame_bytes());
        let mut s = self.s.borrow_mut();
        for _ in 0..n {
            let fr = s.to_device.pop_front().unwrap_or_else(|| {
                s.stats.out_silent += 1;
                [0, 0]
            });
            for ch in 0..p.format.channels {
                p.format.encode(fr[usize::from(ch.min(1))], &mut data);
            }
        }
        s.stats.out_packets += 1;
        s.stats.out_frames += n as u64;
        drop(s);
        // no handshake on an isochronous OUT: the answer is not looked at
        let _ = io.out_token(p.ep, &data);
    }

    fn feedback_frame(&mut self, io: &mut BulkIo<'_>, p: Stream, ep: u8) {
        let InResponse::Data(d) = io.in_token(ep) else {
            return;
        };
        if d.len() < 3 {
            return;
        }
        let raw = u32::from_le_bytes([d[0], d[1], d[2], d.get(3).copied().unwrap_or(0)]);
        // 10.14 frames per 1 ms frame, as 16.16 per microframe
        let ff = (u64::from(raw & 0xff_ffff) << 2) / 8;
        // USB 2.0 §5.12.4.2: 16.16 per microframe at high speed (4 bytes), 10.14 per frame at
        // full speed (3 bytes). observed: the OS sends 10.14 per frame at high speed too
        // (0xb0660); as hosts do (Linux snd-usb-audio's feedback-format check), the reading
        // within 25 % of the nominal rate is taken.
        let candidates = if io.timing().high_speed && d.len() >= 4 {
            [u64::from(raw), ff]
        } else {
            [ff, ff]
        };
        let nominal = u64::from(p.format.rate) * 65_536 / 8_000;
        let mut s = self.s.borrow_mut();
        s.stats.feedback_packets += 1;
        s.stats.feedback_raw = Some(raw);
        if let Some(&q16) = candidates
            .iter()
            .find(|&&q| q * 4 >= nominal * 3 && q * 4 <= nominal * 5)
        {
            self.fb_q16 = Some(q16);
        }
    }
}

impl ClassBridge for UacBridge {
    fn name(&self) -> &str {
        "usb-audio"
    }

    fn bind(&mut self, config: &Configuration) -> Vec<u8> {
        self.unbind();
        let mut got = Vec::new();
        for i in config.interfaces.iter().filter(|i| {
            i.class == CLASS_AUDIO && i.subclass == SUBCLASS_AUDIOSTREAMING && i.alternate != 0
        }) {
            if got.contains(&i.number) {
                continue; // the first streaming setting only
            }
            let Some(format) = Format::parse(i) else {
                continue;
            };
            let iso_out = i.endpoint(TransferType::Isochronous, false);
            let iso_in = i.endpoint(TransferType::Isochronous, true);
            let stream = |e: &super::desc::Endpoint, feedback| Stream {
                iface: i.number,
                alt: i.alternate,
                ep: e.address,
                maxp: e.max_packet,
                interval: e.interval,
                format,
                feedback,
            };
            match (iso_out, iso_in) {
                (Some(o), fb) if self.playback.is_none() => {
                    self.playback = Some(stream(o, fb.map(|f| (f.address, f.interval))));
                }
                (None, Some(c)) if self.capture.is_none() => self.capture = Some(stream(c, None)),
                _ => continue,
            }
            got.push(i.number);
        }
        for st in [self.capture, self.playback].into_iter().flatten() {
            self.setup
                .push(ControlRequest::new(SetupPacket::set_interface(
                    st.iface, st.alt,
                )));
            let r = st.format.rate.to_le_bytes();
            self.setup.push(ControlRequest::with_data(
                SetupPacket::class_endpoint(false, SET_CUR, SAMPLING_FREQ_CONTROL, st.ep, 3),
                r[..3].to_vec(),
            ));
        }
        let mut s = self.s.borrow_mut();
        s.interfaces = got.clone();
        s.capture_format = self.capture.map(|c| c.format);
        s.playback_format = self.playback.map(|p| p.format);
        got
    }

    fn unbind(&mut self) {
        self.capture = None;
        self.playback = None;
        self.setup.clear();
        self.done = 0;
        self.in_flight = false;
        self.next = [0; 3];
        self.acc = 0;
        self.fb_q16 = None;
        let mut s = self.s.borrow_mut();
        s.interfaces.clear();
        s.running = (false, false);
        s.capture_format = None;
        s.playback_format = None;
    }

    fn next_control(&mut self) -> Option<ControlRequest> {
        if self.in_flight {
            return None;
        }
        let r = self.setup.get(self.done)?.clone();
        self.in_flight = true;
        Some(r)
    }

    fn control_done(&mut self, result: ControlResult) {
        if !self.in_flight {
            return;
        }
        self.in_flight = false;
        let starts = self.starts(self.done);
        match result {
            Err(e) => {
                let r = &self.setup[self.done].setup;
                self.error(format!(
                    "request {:02x} {:02x} value {:04x} index {:04x}: {e:?}",
                    r.request_type, r.request, r.value, r.index
                ));
                if starts.is_some() {
                    // the stream does not start; skip its SET_CUR
                    self.done += 1;
                }
            }
            Ok(_) => {
                let mut s = self.s.borrow_mut();
                match starts {
                    Some(true) => s.running.1 = true,
                    Some(false) => s.running.0 = true,
                    None => {}
                }
            }
        }
        self.done += 1;
    }

    fn poll(&mut self, _io: &mut BulkIo<'_>) -> Option<u64> {
        None
    }

    fn periodic(&self) -> bool {
        let (c, p) = self.s.borrow().running;
        c || p
    }

    fn frame(&mut self, io: &mut BulkIo<'_>, uframe: u64) {
        let hs = io.timing().high_speed;
        let (run_c, run_p) = self.s.borrow().running;
        let streams = [
            self.capture.filter(|_| run_c).map(|c| c.interval),
            self.playback.filter(|_| run_p).map(|p| p.interval),
            self.playback
                .filter(|_| run_p)
                .and_then(|p| p.feedback)
                .map(|f| f.1),
        ];
        for (k, interval) in streams.into_iter().enumerate() {
            let Some(interval) = interval else { continue };
            if uframe < self.next[k] {
                continue;
            }
            let per = period(interval, hs);
            if self.next[k] != 0 && uframe >= self.next[k] + per {
                self.s.borrow_mut().stats.late += (uframe - self.next[k]) / per;
            }
            self.next[k] = (uframe / per + 1) * per;
            match k {
                0 => self.capture_frame(io, self.capture.expect("capture")),
                1 => self.playback_frame(io, self.playback.expect("playback")),
                _ => {
                    let p = self.playback.expect("playback");
                    self.feedback_frame(io, p, p.feedback.expect("feedback").0)
                }
            }
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"UAC1")?;
        w.put_u32(self.done as u32)?;
        let (c, p) = self.s.borrow().running;
        w.put_u8(u8::from(self.in_flight) | u8::from(c) << 1 | u8::from(p) << 2)?;
        for n in self.next {
            w.put_u64(n)?;
        }
        w.put_u64(self.acc)?;
        w.put_u64(self.fb_q16.unwrap_or(u64::MAX))?;
        let s = self.s.borrow();
        for q in [&s.captured, &s.to_device] {
            let b: Vec<u8> = q
                .iter()
                .flat_map(|f| f.iter().flat_map(|x| x.to_le_bytes()))
                .collect();
            put_vec(w, &b)?;
        }
        let t = &s.stats;
        for v in [
            t.in_packets,
            t.in_empty,
            t.in_missed,
            t.in_bytes,
            u64::from(t.in_min),
            u64::from(t.in_max),
            t.captured_dropped,
            t.out_packets,
            t.out_frames,
            t.out_silent,
            t.feedback_packets,
            t.feedback_raw.map_or(u64::MAX, u64::from),
            t.late,
        ] {
            w.put_u64(v)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"UAC1", "usb audio")?;
        self.done = r.get_u32()? as usize;
        if self.done > self.setup.len() {
            return Err(invalid("usb audio: requests done"));
        }
        let f = r.get_u8()?;
        self.in_flight = f & 1 != 0;
        let running = (f & 2 != 0, f & 4 != 0);
        for n in &mut self.next {
            *n = r.get_u64()?;
        }
        self.acc = r.get_u64()?;
        let fb = r.get_u64()?;
        self.fb_q16 = (fb != u64::MAX).then_some(fb);
        let frames = |b: Vec<u8>| -> VecDeque<[i32; 2]> {
            b.as_chunks::<8>()
                .0
                .iter()
                .map(|c| {
                    let g = |i: usize| i32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
                    [g(0), g(4)]
                })
                .collect()
        };
        let captured = frames(get_vec(r)?);
        let to_device = frames(get_vec(r)?);
        let mut v = [0u64; 13];
        for x in &mut v {
            *x = r.get_u64()?;
        }
        {
            let mut s = self.s.borrow_mut();
            s.captured = captured;
            s.to_device = to_device;
            s.running = running;
            s.stats = UacStats {
                in_packets: v[0],
                in_empty: v[1],
                in_missed: v[2],
                in_bytes: v[3],
                in_min: v[4] as u32,
                in_max: v[5] as u32,
                captured_dropped: v[6],
                out_packets: v[7],
                out_frames: v[8],
                out_silent: v[9],
                feedback_packets: v[10],
                feedback_raw: (v[11] != u64::MAX).then_some(v[11] as u32),
                late: v[12],
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The bridge and the host's frame clock against a scripted UAC1 device. The descriptors are
    //! written from UAC1 §4 and the layout `docs/devices/usb.md` lists for the OS (44.1 kHz,
    //! stereo, 4-byte subframes, iso IN 0x85, iso OUT 0x06 with feedback IN 0x83).
    use super::*;
    use crate::usb::host::{Host, HostPeer, HostState, HostTiming};
    use crate::usb::peer::{Handshake, HostPort};

    const FORMAT: [u8; 11] = [11, 0x24, 2, 1, 2, 4, 32, 1, 0x44, 0xac, 0x00];

    fn config() -> Vec<u8> {
        let mut d = vec![9, 2, 0, 0, 3, 1, 0, 0xc0, 50];
        d.extend([9, 4, 0, 0, 0, 1, 1, 0, 0]); // AudioControl
        d.extend([9, 10, 0x24, 1, 0, 1, 9, 0, 2, 1, 2].iter().skip(1)); // AC header (abridged)
        for (n, eps) in [
            (1u8, vec![vec![9, 5, 0x85, 0x25, 0x70, 0x01, 4, 0, 0]]),
            (
                2u8,
                vec![
                    vec![9, 5, 0x06, 0x05, 0x70, 0x01, 4, 0, 0x83],
                    vec![9, 5, 0x83, 0x11, 4, 0, 4, 2, 0],
                ],
            ),
        ] {
            d.extend([9, 4, n, 0, 0, 1, 2, 0, 0]);
            d.extend([9, 4, n, 1, eps.len() as u8, 1, 2, 0, 0]);
            d.extend([7, 0x24, 1, 1, 1, 1, 0]);
            d.extend(FORMAT);
            for (i, e) in eps.iter().enumerate() {
                d.extend(e);
                if i == 0 {
                    d.extend([7, 0x25, 1, 1, 0, 0, 0]);
                }
            }
        }
        let n = d.len() as u16;
        d[2..4].copy_from_slice(&n.to_le_bytes());
        d
    }

    #[derive(Default)]
    struct Dev {
        now: u64,
        addr: u8,
        ep0: VecDeque<Vec<u8>>,
        setups: Vec<[u8; 8]>,
        sofs: Vec<(u64, u16)>,
        tokens: Vec<(u64, String)>,
        out: Vec<Vec<u8>>,
        ramp: i32,
        /// The feedback value; 0 for 44.1 kHz in 16.16 per microframe.
        fb: u32,
    }

    impl HostPort for Dev {
        fn now_ns(&self) -> u64 {
            self.now
        }
        fn device_attached(&self) -> bool {
            true
        }
        fn device_address(&self) -> u8 {
            self.addr
        }
        fn bus_reset(&mut self, _hs: bool) {
            self.addr = 0;
        }
        fn suspend(&mut self) {}
        fn resume(&mut self) {}
        fn sof(&mut self, frame: u16) {
            self.sofs.push((self.now, frame));
        }
        fn setup(&mut self, _addr: u8, p: [u8; 8]) -> Handshake {
            self.setups.push(p);
            let s = SetupPacket::decode(p);
            self.ep0.clear();
            if s.request == 6 {
                let mut d = match s.value >> 8 {
                    1 => vec![18, 1, 0, 2, 0xef, 2, 1, 64, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1],
                    _ => config(),
                };
                d.truncate(usize::from(s.length));
                self.ep0.extend(d.chunks(64).map(<[u8]>::to_vec));
                if d.len() % 64 == 0 {
                    self.ep0.push_back(Vec::new());
                }
            } else if s.request == 5 {
                self.addr = s.value as u8;
            }
            Handshake::Ack
        }
        fn in_token(&mut self, _addr: u8, ep: u8) -> InResponse {
            match ep {
                0 => InResponse::Data(self.ep0.pop_front().unwrap_or_default()),
                5 => {
                    self.tokens.push((self.now, "in 85".into()));
                    // 44 frames, left = ramp, right = -ramp, 32-bit
                    let mut d = Vec::new();
                    for _ in 0..44 {
                        self.ramp = self.ramp.wrapping_add(1 << 16);
                        d.extend(self.ramp.to_le_bytes());
                        d.extend(self.ramp.wrapping_neg().to_le_bytes());
                    }
                    InResponse::Data(d)
                }
                3 => {
                    self.tokens.push((self.now, "in 83".into()));
                    // 44.1 kHz at high speed: 5.5125 frames per microframe, 16.16
                    let fb = if self.fb == 0 { 0x0005_8333 } else { self.fb };
                    InResponse::Data(fb.to_le_bytes().to_vec())
                }
                _ => InResponse::NoResponse,
            }
        }
        fn out_token(&mut self, _addr: u8, ep: u8, data: &[u8]) -> Handshake {
            if ep == 6 {
                self.tokens.push((self.now, "out 06".into()));
                self.out.push(data.to_vec());
            }
            Handshake::Ack
        }
    }

    fn run(h: &mut Host, d: &mut Dev, until: u64) {
        while d.now < until {
            let dt = h.poll(d).unwrap_or(1_000_000).max(1);
            d.now = (d.now + dt).min(until);
        }
    }

    #[test]
    fn binds_starts_and_streams_both_ways() {
        let (b, a) = UacBridge::new();
        let (host, hh) = Host::new(HostTiming::default());
        let mut host = host.with_bridge(Box::new(b));
        let mut d = Dev::default();
        run(&mut host, &mut d, 200_000_000);
        assert_eq!(hh.state(), HostState::Configured, "{:#?}", hh.events());
        assert_eq!(a.interfaces(), [1, 2]);
        let f = Format {
            channels: 2,
            subframe: 4,
            bits: 32,
            rate: 44_100,
        };
        assert_eq!(a.formats(), (Some(f), Some(f)));
        assert_eq!(a.running(), (true, true), "{:?}", a.errors());
        // the start-up requests after SET_CONFIGURATION, in order
        let tail: Vec<[u8; 8]> = d.setups.iter().rev().take(4).rev().copied().collect();
        assert_eq!(
            tail,
            [
                [0x01, 11, 1, 0, 1, 0, 0, 0],
                [0x22, 1, 0, 1, 0x85, 0, 3, 0],
                [0x01, 11, 1, 0, 2, 0, 0, 0],
                [0x22, 1, 0, 1, 0x06, 0, 3, 0],
            ]
        );
        // one second of streaming
        let t0 = d.now;
        let n0 = d.sofs.len();
        d.tokens.clear();
        d.out.clear();
        a.take_captured();
        let sine: Vec<[i32; 2]> = (0..44_100)
            .map(|i| {
                let v = ((i as f64 * 440.0 * std::f64::consts::TAU / 44_100.0).sin()
                    * f64::from(1 << 30)) as i32;
                [v, v]
            })
            .collect();
        a.play(&sine);
        run(&mut host, &mut d, t0 + 1_000_000_000);
        // a SOF every microframe, the frame number in eighths
        let sofs = &d.sofs[n0..];
        assert!((7_999..=8_001).contains(&sofs.len()), "{}", sofs.len());
        assert!(sofs
            .iter()
            .all(|&(t, f)| f == ((t / 1_000_000) & 0x7ff) as u16));
        let count = |s: &str| d.tokens.iter().filter(|t| t.1 == s).count();
        // bInterval 4: one packet per 8 microframes; the feedback's bInterval 4 too
        assert!((999..=1001).contains(&count("in 85")), "{}", count("in 85"));
        assert!((999..=1001).contains(&count("out 06")));
        assert!((999..=1001).contains(&count("in 83")));
        let cap = a.take_captured();
        assert_eq!(cap.len(), 44 * count("in 85"));
        assert_eq!(cap[1][0].wrapping_sub(cap[0][0]), 1 << 16);
        assert_eq!(cap[0][1], cap[0][0].wrapping_neg());
        // playback: 44 or 45 frames a packet at 44.1 per ms, the sine in order
        assert!(d.out.iter().all(|p| p.len() == 352 || p.len() == 360));
        let frames: usize = d.out.iter().map(|p| p.len() / 8).sum();
        assert!((44_050..=44_150).contains(&frames), "{frames}");
        let first = i32::from_le_bytes(d.out[1][8..12].try_into().unwrap());
        assert_eq!(first, sine[d.out[0].len() / 8 + 1][0]);
        let st = a.stats();
        assert_eq!(st.feedback_raw, Some(0x0005_8333));
        assert_eq!(st.late, 0);
        assert_eq!((st.in_min, st.in_max), (352, 352));
    }

    /// The playback frames sent in the second second of a run with feedback `fb`.
    fn frames_per_second(fb: u32) -> usize {
        let (b, a) = UacBridge::new();
        let (host, _) = Host::new(HostTiming::default());
        let mut host = host.with_bridge(Box::new(b));
        let mut d = Dev {
            fb,
            ..Dev::default()
        };
        a.play(&vec![[1, 1]; 100_000]);
        run(&mut host, &mut d, 1_000_000_000);
        let n0 = d.out.len();
        run(&mut host, &mut d, 2_000_000_000);
        d.out[n0..].iter().map(|p| p.len() / 8).sum()
    }

    #[test]
    fn feedback_sets_the_playback_rate_in_either_format() {
        // 16.16 frames per microframe (USB 2.0 §5.12.4.2, high speed): 44.0 kHz
        let hs = frames_per_second(44_000 * 65_536 / 8_000);
        assert!((43_990..=44_010).contains(&hs), "{hs}");
        // observed: the OS's feedback endpoint 0x83 reports 0xb0660 at high speed, 10.14
        // frames per 1 ms frame (44.0996 kHz), the full-speed format; read as 16.16 per
        // microframe it is twice the nominal rate. Here 44.0 kHz in that format.
        let fs = frames_per_second(44 << 14);
        assert!((43_990..=44_010).contains(&fs), "{fs}");
    }

    #[test]
    fn a_snapshot_mid_stream_continues_identically() {
        let start = || {
            let (b, a) = UacBridge::new();
            let (host, _) = Host::new(HostTiming::default());
            (host.with_bridge(Box::new(b)), a)
        };
        let (mut h1, a1) = start();
        let mut d1 = Dev::default();
        a1.play(&[[7, 8]; 1000]);
        run(&mut h1, &mut d1, 300_000_000);
        let mut snap = Vec::new();
        h1.snapshot(&mut snap).unwrap();
        let (mut h2, a2) = start();
        h2.restore(&mut snap.as_slice()).unwrap();
        let mut d2 = Dev {
            now: d1.now,
            addr: d1.addr,
            ramp: d1.ramp,
            ..Dev::default()
        };
        d1.out.clear();
        run(&mut h1, &mut d1, 400_000_000);
        run(&mut h2, &mut d2, 400_000_000);
        assert_eq!(d1.out, d2.out);
        assert_eq!(a1.stats(), a2.stats());
        assert_eq!(a1.take_captured(), a2.take_captured());
    }
}
