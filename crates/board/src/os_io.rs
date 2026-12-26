//! The OS board's I/O for a front end or a headless run: the display, the PSoC's LEDs and
//! power state, input injection at guest times, and the audio the slave sends to the codec.
//!
//! [`OsIo`] is a set of shared handles ([`OsBoard::io`](crate::os::OsBoard::io)); it holds
//! `Rc`s, so it is `!Send` and lives on the thread that owns the board. Everything it reads is
//! an output of the models; nothing read here feeds back into behaviour, except the inputs sent
//! with [`OsBoard::send`](crate::os::OsBoard::send).
//!
//! **Input.** The PSoC (UART0) and the Nordic (UART1) endpoints are each wrapped in an
//! [`InputPort`] holding a time-ordered queue. One injection per port is registered with the
//! master's DMA at build time ([`QUEUE_ROUTE`]); sending an input queues it and puts that
//! injection on the master's timeline at the input's time. When it fires, the port pops the
//! earliest input and hands it to the peer exactly as a script event (`SCRIPT_ROUTE`), so a
//! script given up front and inputs sent while running take the same path. Inputs at the same
//! time keep their send order. The applied inputs are logged ([`OsIo::input_log`]) in the input
//! script's format, so a session can be replayed (`docs/devices/input_script.md`).
//!
//! **Audio.** [`OsIo::take_audio`] drains the DAC words the slave's SPORT0 sent to the codec
//! port since the last call: `slots` 32-bit words per frame at [`OsIo::sample_rate`] frames
//! per second. [`DEFAULT_AUDIO_SLOTS`] is the pair the slave's `audio_process` output lands in
//! (see there); every slot still stays zero, even with a note key held
//! (observed in OS runs). The `[io] audio_slots` key overrides it; the rate is the
//! SPORT0 model's frame rate, 44.1 kHz (`devices::sport::DEFAULT_FRAME_HZ`, observed from the OS).
//!
//! **Display.** [`OsIo::frame`] is the panel's GRAM; [`screen`] converts its visible area to
//! RGB888 (see there for orientation and colour).

use crate::toml::Toml;
use bus::{DeviceCtx, DeviceId, Machine};
use cpu_api::snap::{SnapRead, SnapWrite};
use devices::display::{DisplayView, Frame};
use devices::dma::{DmaEndpoint, Reply, Token};
use devices::psoc::{PsocOut, PsocView, LEDS};
use devices::script::{Event, Input, Target, SCRIPT_ROUTE};
use devices::sport::CodecPortHandle;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;

/// The route byte of the queue's injection (the script's is `0xff`; real routes are a node
/// pair such as `0x14`).
pub const QUEUE_ROUTE: u8 = 0xfe;

/// The stereo pair of DAC slots (left, right). observed: `audio_callback_bfs` (8c0c7b04, after
/// `audio_process(out, out + 0x100, in)`) splits the first interleaved stereo output into
/// `out[0..0x40]` and `out[0x80..0xc0]`, i.e. transmit channels 0 and 2 of the `0x100`-byte
/// channel layout (observed: the OS's SPORT set-up, `docs/devices/sport.md`); the half's one DMA alternates primary and
/// secondary words starting with the primary (HRM §SPORT DMA Transfers, p. 31–37), so those are
/// slots 0 and 1 of the primary line, the codec's. The second output lands in slots 2 and 3 and
/// `out + 0x300`/`0x380` in slots 6 and 7. Which pair the codec plays is not shown.
pub const DEFAULT_AUDIO_SLOTS: (usize, usize) = (0, 1);

/// Inputs waiting for their time, and those applied.
#[derive(Clone, Debug, Default)]
pub struct Queue {
    seq: u64,
    pending: BTreeMap<(u64, u64), Input>,
    log: Vec<Event>,
}

impl Queue {
    /// Queue `input` at `at_ns`.
    pub fn push(&mut self, at_ns: u64, input: Input) {
        self.pending.insert((at_ns, self.seq), input);
        self.seq += 1;
    }

    /// The earliest input, logged at `now_ns`.
    pub fn pop(&mut self, now_ns: u64) -> Option<Input> {
        let (_, input) = self.pending.pop_first()?;
        self.log.push(Event {
            at_ns: now_ns,
            input: input.clone(),
        });
        Some(input)
    }

    /// Inputs not yet applied.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
}

/// A queue shared by a port and [`OsIo`].
pub type QueueHandle = Rc<RefCell<Queue>>;

/// A serial peer with an input queue in front of it (see the module doc).
pub struct InputPort {
    inner: Box<dyn DmaEndpoint>,
    queue: QueueHandle,
}

impl InputPort {
    /// `inner` with an empty queue.
    pub fn new(inner: Box<dyn DmaEndpoint>) -> (InputPort, QueueHandle) {
        let queue = QueueHandle::default();
        (
            InputPort {
                inner,
                queue: queue.clone(),
            },
            queue,
        )
    }
}

impl DmaEndpoint for InputPort {
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        self.inner.tx(ctx, data)
    }

    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        if route != QUEUE_ROUTE {
            return self.inner.inject(ctx, route, id, data);
        }
        let now = ctx.now_ns();
        let Some(input) = self.queue.borrow_mut().pop(now) else {
            return Vec::new();
        };
        let (id, data) = input.to_inject();
        self.inner.inject(ctx, SCRIPT_ROUTE, id, &data)
    }

    fn rx(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, bytes: u32) {
        self.inner.rx(ctx, addr, bytes)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.inner.snapshot(w)?;
        let q = self.queue.borrow();
        w.put_u64(q.seq)?;
        w.put_u64(q.pending.len() as u64)?;
        for (&(at, seq), input) in &q.pending {
            let (id, data) = input.to_inject();
            w.put_u64(at)?;
            w.put_u64(seq)?;
            w.put_u8(id)?;
            w.put_bytes(&data)?;
        }
        // the applied inputs too, so a restored board's `input_log` is the whole run's
        w.put_u64(q.log.len() as u64)?;
        for e in &q.log {
            let (id, data) = e.input.to_inject();
            w.put_u64(e.at_ns)?;
            w.put_u8(id)?;
            w.put_bytes(&data)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.inner.restore(r)?;
        let mut q = self.queue.borrow_mut();
        q.seq = r.get_u64()?;
        q.pending.clear();
        for _ in 0..r.get_u64()? {
            let at = r.get_u64()?;
            let seq = r.get_u64()?;
            let id = r.get_u8()?;
            let data = r.get_bytes(1 << 16)?;
            let input = decode(id, &data)?;
            q.pending.insert((at, seq), input);
        }
        q.log.clear();
        for _ in 0..r.get_u64()? {
            let at_ns = r.get_u64()?;
            let id = r.get_u8()?;
            let data = r.get_bytes(1 << 16)?;
            let input = decode(id, &data)?;
            q.log.push(Event { at_ns, input });
        }
        Ok(())
    }
}

/// An input from its injection form: either target decodes its own ids, the PSoC's first.
fn decode(id: u8, data: &[u8]) -> std::io::Result<Input> {
    Input::from_inject(Target::Psoc, id, data)
        .or_else(|| Input::from_inject(Target::Nordic, id, data))
        .ok_or_else(|| std::io::Error::other("input queue: bad entry"))
}

/// One port's queue and the master DMA injection that drains it.
#[derive(Clone)]
pub struct PortQueue {
    /// The queue.
    pub queue: QueueHandle,
    /// The injection's index on the master's DMA.
    pub inject: u32,
}

/// The board's I/O handles (cheap to clone).
#[derive(Clone)]
pub struct OsIo {
    /// The master's panel.
    pub display: Option<DisplayView>,
    /// The PSoC's outputs.
    pub psoc: PsocView,
    /// The Nordic's outputs: BLE-MIDI out and the DFU summary (`devices::nordic`).
    pub nordic: devices::nordic::BleMidiSink,
    /// The PSoC bootloader's observation (`psoc.log`, `psoc_rows.cyacd`), with one.
    pub psoc_boot: Option<devices::psoc_boot::BootView>,
    /// The slave's codec port.
    pub codec: CodecPortHandle,
    /// The frame rate of the codec port, Hz.
    pub sample_hz: u32,
    /// The PSoC's queue.
    pub psoc_in: PortQueue,
    /// The Nordic's queue.
    pub nordic_in: PortQueue,
    /// The master's DMA.
    pub dma: DeviceId,
    /// The USB host's script queue and the controller's id on the master's bus (`[usb] host`).
    pub usb: Option<(devices::usb::host::script::ScriptHandle, DeviceId)>,
    /// The master's RCU, which takes the script's reset events (`os_reset`).
    pub rcu: DeviceId,
}

/// Audio drained from the codec port.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Audio {
    /// Words per frame.
    pub slots: usize,
    /// Frame-major, slot-minor.
    pub words: Vec<u32>,
}

/// One slot's level over a stretch of audio.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    /// Largest `|sample|` (the word as a signed 32-bit value).
    pub peak: u32,
    /// Root mean square.
    pub rms: f64,
}

impl Audio {
    /// Frames held.
    pub fn frames(&self) -> usize {
        self.words.len().checked_div(self.slots).unwrap_or(0)
    }

    /// The `(left, right)` slots as signed samples.
    pub fn stereo(&self, slots: (usize, usize)) -> Vec<[i32; 2]> {
        if self.slots == 0 || slots.0 >= self.slots || slots.1 >= self.slots {
            return Vec::new();
        }
        self.words
            .chunks_exact(self.slots)
            .map(|f| [f[slots.0] as i32, f[slots.1] as i32])
            .collect()
    }

    /// Each slot's level.
    pub fn levels(&self) -> Vec<Level> {
        let n = self.frames();
        (0..self.slots)
            .map(|s| {
                let mut peak = 0u32;
                let mut sum = 0f64;
                for f in 0..n {
                    let v = self.words[f * self.slots + s] as i32;
                    peak = peak.max(v.unsigned_abs());
                    sum += f64::from(v) * f64::from(v);
                }
                let rms = if n == 0 { 0.0 } else { (sum / n as f64).sqrt() };
                Level { peak, rms }
            })
            .collect()
    }
}

impl OsIo {
    /// The panel's GRAM (`None` without a display).
    pub fn frame(&self) -> Option<Frame> {
        self.display.as_ref().map(DisplayView::frame)
    }

    /// The visible screen as RGB888 ([`screen`]).
    pub fn screen(&self) -> Option<Screen> {
        self.frame().map(|f| screen(&f))
    }

    /// Everything the PSoC collected.
    pub fn psoc(&self) -> PsocOut {
        self.psoc.get()
    }

    /// The 72 LED values (`devices::psoc`: index → `(b2 >> 1) << 8 | b3`, bit 15 from `b2`).
    pub fn leds(&self) -> [u16; LEDS] {
        self.psoc.get().leds
    }

    /// Audio frames per second.
    pub fn sample_rate(&self) -> u32 {
        self.sample_hz
    }

    /// The DAC words since the last call.
    pub fn take_audio(&self) -> Audio {
        let mut c = self.codec.borrow_mut();
        Audio {
            slots: c.dac_slots,
            words: std::mem::take(&mut c.dac),
        }
    }

    /// Inputs applied so far, at the time they reached the peer.
    pub fn input_log(&self) -> Vec<Event> {
        let mut v: Vec<Event> = [&self.psoc_in, &self.nordic_in]
            .iter()
            .flat_map(|p| p.queue.borrow().log.clone())
            .chain(self.usb.iter().flat_map(|(h, _)| h.input_log()))
            .collect();
        v.sort_by_key(|e| e.at_ns);
        v
    }

    /// Inputs queued and not yet applied.
    pub fn pending_inputs(&self) -> usize {
        self.psoc_in.queue.borrow().pending()
            + self.nordic_in.queue.borrow().pending()
            + self.usb.as_ref().map_or(0, |(h, _)| h.pending())
    }

    /// Queue `input` for `at_ns` (the machine's present if earlier) on `m`'s master timeline;
    /// returns the time used.
    ///
    /// A USB event goes to the host's script queue (`devices::usb::host::script`) with its
    /// host file's bytes, read now; on a board without `[usb] host` it is dropped
    /// ([`crate::os_usb::check_events`] refuses such a script before a run).
    pub fn send(&self, m: &mut Machine, at_ns: u64, input: Input) -> u64 {
        let at = at_ns.max(m.now_ns());
        let port = match input.target() {
            Target::Psoc => &self.psoc_in,
            Target::Nordic => &self.nordic_in,
            Target::Board => {
                // a reset: an event on the master's RCU at its time (`os_reset`)
                if let devices::script::Input::Reset(kind) = input {
                    let (core, rcu) = (crate::os::MASTER, self.rcu);
                    let token = devices::rcu::script_token(kind);
                    m.with_bus(core, |b| b.timeline_mut().schedule_at(at, core, rcu, token));
                }
                return at;
            }
            Target::Usb => {
                if let Some((h, id)) = &self.usb {
                    let (core, id) = (crate::os::MASTER, *id);
                    let token = devices::usb::host::script::token(&input);
                    h.push(at, input.clone(), crate::os_usb::event_file(&input));
                    m.with_bus(core, |b| b.timeline_mut().schedule_at(at, core, id, token));
                }
                return at;
            }
        };
        port.queue.borrow_mut().push(at, input);
        // Outside a quantum the machine's timeline is lent to the bus only in `with_bus`.
        let (core, dma, token) = (crate::os::MASTER, self.dma, Token::Inject(port.inject));
        m.with_bus(core, |b| {
            b.timeline_mut().schedule_at(at, core, dma, token.encode());
        });
        at
    }
}

/// An RGB888 image, row-major, 3 bytes a pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// One RGB565 value as RGB888 (the low bits repeat the high ones).
pub fn rgb888(p: u16) -> [u8; 3] {
    let r = (p >> 11) as u8 & 0x1f;
    let g = (p >> 5) as u8 & 0x3f;
    let b = p as u8 & 0x1f;
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

/// `MADCTL`'s BGR bit (bit 3; ST7796S datasheet, `MADCTL` 36h).
pub const MADCTL_BGR: u8 = 0x08;

/// The panel state under which the glass shows the OS's RGB565 words as written: BGR set and
/// `INVON` in force. observed: the bootloader's `display_init` sets `MADCTL` with BGR and sends `INVON`, and so does the panel's command log of an
/// OS run to 3.75 s (`display.txt`); the firmware draws with colours packed red-high (`user_test_draw_key_box`, the key test's red, yellow and green
/// boxes), black backgrounds and white text (the OS's sample page at 3.75 s).
/// So the glass is taken to be BGR-ordered and
/// normally inverted (a typical IPS panel), and these two settings to compensate it.
pub const GLASS_BGR: bool = true;
/// See [`GLASS_BGR`].
pub const GLASS_INVERTED: bool = true;

/// The colour the glass shows for word `p` with the panel's `MADCTL` and inversion state:
/// identity in the OS's configured state, red and blue exchanged when the BGR bit differs from
/// [`GLASS_BGR`], every channel complemented when `INVON`/`INVOFF` differs from
/// [`GLASS_INVERTED`] (datasheet: `INVON` inverts the data driven to the glass; BGR exchanges
/// the red and blue sub-pixel order).
pub fn glass_rgb(p: u16, madctl: u8, inverted: bool) -> [u8; 3] {
    let [mut r, g, mut b] = rgb888(p);
    if (madctl & MADCTL_BGR != 0) != GLASS_BGR {
        std::mem::swap(&mut r, &mut b);
    }
    if inverted != GLASS_INVERTED {
        [!r, !g, !b]
    } else {
        [r, g, b]
    }
}

/// The visible area (`Frame::visible`, 222 × 480 in GRAM order) as the unit is held: GRAM row
/// `y` is screen column `y`, GRAM column `x` screen row `x − 49`, so the image is 480 × 222
/// (observed: the order in which the OS's splash text and main-screen labels read upright;
/// the OS's `CASET` windows start at column 49 and end at 270 or
/// 272). `MADCTL`'s row/column bits are already applied by the panel model's addressing and
/// `COLMOD` 18 bpp is converted there, so only colour is left: [`glass_rgb`]. A panel that is
/// off (or asleep) shows black.
pub fn screen(f: &Frame) -> Screen {
    let v = f.visible();
    let (gw, gh) = (devices::display::VISIBLE_W, f.height);
    let (w, h) = (gh, gw);
    let on = f.display_on && !f.sleeping;
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    if on {
        for gy in 0..gh {
            for gx in 0..gw {
                let (sx, sy) = (gy, gx);
                let o = ((sy * w + sx) * 3) as usize;
                rgb[o..o + 3].copy_from_slice(&glass_rgb(
                    v[(gy * gw + gx) as usize],
                    f.madctl,
                    f.inverted,
                ));
            }
        }
    }
    Screen {
        width: w,
        height: h,
        rgb,
    }
}

/// A 24-bit BMP of `s`.
pub fn bmp(s: &Screen) -> Vec<u8> {
    let row = (s.width * 3).div_ceil(4) * 4;
    let size = 54 + row * s.height;
    let mut b = Vec::with_capacity(size as usize);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&s.width.to_le_bytes());
    b.extend_from_slice(&s.height.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    b.extend_from_slice(&(row * s.height).to_le_bytes());
    b.extend_from_slice(&2835u32.to_le_bytes());
    b.extend_from_slice(&2835u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..s.height).rev() {
        let start = b.len();
        for x in 0..s.width {
            let o = ((y * s.width + x) * 3) as usize;
            b.extend_from_slice(&[s.rgb[o + 2], s.rgb[o + 1], s.rgb[o]]);
        }
        b.resize(start + row as usize, 0);
    }
    b
}

/// The codec's ADC signal from a PCM WAV (16, 24 or 32 bits, any channel count and rate; the
/// format tag 1, or 0xfffe with a PCM sub-format), first frame at guest `at_ns`: each sample
/// placed at the top of its 32-bit slot word, as the codec sends it.
pub fn read_adc_wav(bytes: &[u8], at_ns: u64) -> Result<devices::sport::AdcSignal, String> {
    let u16_at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF WAVE file".into());
    }
    let mut fmt: Option<(u16, u32, u16)> = None;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32_at(bytes, at + 4) as usize;
        let body = &bytes[at + 8..bytes.len().min(at + 8 + len)];
        if id == b"fmt " {
            if body.len() < 16 {
                return Err("fmt chunk too short".into());
            }
            let tag = u16_at(body, 0);
            let pcm = tag == 1 || (tag == 0xfffe && body.len() >= 26 && u16_at(body, 24) == 1);
            if !pcm {
                return Err(format!("format tag {tag:#x}: only PCM"));
            }
            let bits = u16_at(body, 14);
            if ![16, 24, 32].contains(&bits) {
                return Err(format!("{bits} bits: only 16, 24 or 32"));
            }
            let (channels, align) = (u16_at(body, 2), u16_at(body, 12));
            if u32::from(align) != u32::from(channels) * u32::from(bits / 8) {
                return Err(format!(
                    "{align} bytes a frame for {channels} channels of {bits} bits: only packed samples"
                ));
            }
            fmt = Some((channels, u32_at(body, 4), bits));
        } else if id == b"data" {
            let (channels, rate, bits) = fmt.ok_or("data before fmt")?;
            if channels == 0 || rate == 0 {
                return Err("no channels or no rate".into());
            }
            let n = usize::from(bits / 8);
            if body.len() < n * usize::from(channels) {
                return Err("no frames in the data chunk".into());
            }
            let words = body
                .chunks_exact(n)
                .map(|c| {
                    let mut w = [0u8; 4];
                    w[4 - n..].copy_from_slice(c);
                    u32::from_le_bytes(w)
                })
                .collect();
            return Ok(devices::sport::AdcSignal {
                at_ns,
                rate,
                channels: usize::from(channels),
                words,
            });
        }
        at += 8 + len + (len & 1);
    }
    Err("no data chunk".into())
}

/// The 44-byte header of a PCM WAV with `frames` frames.
pub fn wav_header(channels: u16, rate: u32, bits: u16, frames: u32) -> [u8; 44] {
    let align = channels * bits / 8;
    let data = frames * u32::from(align);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * u32::from(align)).to_le_bytes());
    h[32..34].copy_from_slice(&align.to_le_bytes());
    h[34..36].copy_from_slice(&bits.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// A stereo 32-bit WAV written as it goes; [`WavWriter::finish`] fills in the sizes.
pub struct WavWriter {
    file: std::io::BufWriter<std::fs::File>,
    rate: u32,
    frames: u32,
}

impl WavWriter {
    /// Create `path`.
    pub fn create(path: &Path, rate: u32) -> std::io::Result<WavWriter> {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        file.write_all(&wav_header(2, rate, 32, 0))?;
        Ok(WavWriter {
            file,
            rate,
            frames: 0,
        })
    }

    /// Append frames.
    pub fn write(&mut self, frames: &[[i32; 2]]) -> std::io::Result<()> {
        for f in frames {
            self.file.write_all(&f[0].to_le_bytes())?;
            self.file.write_all(&f[1].to_le_bytes())?;
        }
        self.frames += frames.len() as u32;
        Ok(())
    }

    /// Write the header's sizes and close.
    pub fn finish(mut self) -> std::io::Result<u32> {
        use std::io::Seek;
        self.file.flush()?;
        let mut f = self.file.into_inner().map_err(|e| e.into_error())?;
        f.seek(std::io::SeekFrom::Start(0))?;
        f.write_all(&wav_header(2, self.rate, 32, self.frames))?;
        Ok(self.frames)
    }
}

/// `[io]`: what a headless OS run writes besides `os_report.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoSection {
    /// `screenshots`: guest times (`script::parse_time` syntax, space-separated) to write
    /// `screen_<ms>.bmp` at.
    pub screenshots: Vec<u64>,
    /// `screenshot_every_ms`: also one every this many guest ms.
    pub screenshot_every_ms: Option<u64>,
    /// `wav`: write `audio.wav` (stereo, 32-bit, the audio slots).
    pub wav: bool,
    /// `levels`: write `levels.txt`, each slot's peak and RMS per `chunk_ms`.
    pub levels: bool,
    /// `leds`: write `leds.txt`, the 72 LEDs and power state whenever they change.
    pub leds: bool,
    /// `audio_slots`: "left right" DAC slots.
    pub audio_slots: (usize, usize),
    /// `chunk_ms`: how often the run stops to collect (guest ms).
    pub chunk_ms: u64,
    /// `profile`: write `profile.txt`, each core's samples by function (`profile_from_ms`,
    /// `profile_to_ms`, `profile_every_us`; `crate::os_profile`).
    pub profile: Option<crate::os_profile::ProfileConfig>,
    /// `midi_log`: write `midi.log`, the MIDI the device sent the USB host (`[usb] host`), per
    /// chunk.
    pub midi_log: bool,
    /// `perf` (with `perf_every_ms`, default 1000): write `perf.txt`, each core's load and
    /// instruction rate and the host's speed per that many guest ms ([`Perf`]).
    pub perf: Option<u64>,
    /// `adc_wav`: a PCM WAV the codec's ADC delivers, an input rather than an output
    /// ([`read_adc_wav`], `devices::sport::AdcSignal`); relative to the board file.
    pub adc_wav: Option<std::path::PathBuf>,
    /// `adc_at`: the guest time (`script::parse_time` syntax) of its first frame; 0 by default.
    pub adc_at_ns: u64,
    /// `mmr_audit`: write `mmr_master.tsv` and `mmr_slave.tsv`, every MMR each core touched
    /// and what served it ([`crate::os::OsBoard::mmr_audit`]).
    pub mmr_audit: bool,
}

impl Default for IoSection {
    fn default() -> IoSection {
        IoSection {
            screenshots: Vec::new(),
            screenshot_every_ms: None,
            wav: false,
            levels: false,
            leds: false,
            audio_slots: DEFAULT_AUDIO_SLOTS,
            chunk_ms: 10,
            profile: None,
            midi_log: false,
            perf: None,
            adc_wav: None,
            adc_at_ns: 0,
            mmr_audit: false,
        }
    }
}

/// The keys of `[io]`.
pub const IO_KEYS: &[&str] = &[
    "screenshots",
    "screenshot_every_ms",
    "wav",
    "levels",
    "leds",
    "audio_slots",
    "chunk_ms",
    "profile",
    "profile_from_ms",
    "profile_to_ms",
    "profile_every_us",
    "midi_log",
    "perf",
    "perf_every_ms",
    "adc_wav",
    "adc_at",
    "mmr_audit",
];

impl IoSection {
    /// Whether it asks for a file besides the report (screenshots, `audio.wav`, `levels.txt`,
    /// `leds.txt`, `profile.txt`, `midi.log`, `perf.txt`, `mmr_*.tsv`).
    pub fn writes_files(&self) -> bool {
        !self.screenshots.is_empty()
            || self.screenshot_every_ms.is_some()
            || self.wav
            || self.levels
            || self.leds
            || self.profile.is_some()
            || self.midi_log
            || self.perf.is_some()
            || self.mmr_audit
    }

    /// From the board file's `[io]` table.
    pub fn from_toml(t: &Toml) -> Result<IoSection, String> {
        let d = IoSection::default();
        let uint = |k: &str| -> Result<Option<u64>, String> {
            match t.int("io", k) {
                Some(v) if v <= 0 => Err(format!("[io] {k} must be positive")),
                v => Ok(v.map(|v| v as u64)),
            }
        };
        let screenshots = match t.str("io", "screenshots") {
            Some(s) => s
                .split_whitespace()
                .map(devices::script::parse_time)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("[io] screenshots: {e}"))?,
            None => Vec::new(),
        };
        let audio_slots = match t.str("io", "audio_slots") {
            Some(s) => {
                let v: Vec<usize> = s
                    .split_whitespace()
                    .map(|x| x.parse::<usize>())
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("[io] audio_slots: {e}"))?;
                match v[..] {
                    [l, r] => (l, r),
                    _ => return Err("[io] audio_slots: two slot numbers".into()),
                }
            }
            None => d.audio_slots,
        };
        let profile = if t.bool("io", "profile").unwrap_or(false) {
            let d = crate::os_profile::ProfileConfig::default();
            let from_ns = match t.int("io", "profile_from_ms") {
                Some(v) if v < 0 => return Err("[io] profile_from_ms must not be negative".into()),
                Some(v) => v as u64 * 1_000_000,
                None => d.from_ns,
            };
            let to_ns = uint("profile_to_ms")?.map(|v| v * 1_000_000);
            if to_ns.is_some_and(|to| to <= from_ns) {
                return Err("[io] profile_to_ms must be after profile_from_ms".into());
            }
            let every_ns = uint("profile_every_us")?.map_or(d.every_ns, |v| v * 1_000);
            Some(crate::os_profile::ProfileConfig {
                from_ns,
                to_ns,
                every_ns,
            })
        } else {
            for k in ["profile_from_ms", "profile_to_ms", "profile_every_us"] {
                if t.keys("io").contains(&k) {
                    return Err(format!("[io] {k} needs profile = true"));
                }
            }
            None
        };
        let perf = if t.bool("io", "perf").unwrap_or(false) {
            Some(uint("perf_every_ms")?.unwrap_or(1000))
        } else {
            if t.keys("io").contains(&"perf_every_ms") {
                return Err("[io] perf_every_ms needs perf = true".into());
            }
            None
        };
        for k in ["adc_wav", "adc_at"] {
            if t.keys("io").contains(&k) && t.str("io", k).is_none() {
                return Err(format!("[io] {k} is a string"));
            }
        }
        let adc_wav = t.str("io", "adc_wav").map(std::path::PathBuf::from);
        let adc_at_ns = match t.str("io", "adc_at") {
            Some(_) if adc_wav.is_none() => return Err("[io] adc_at needs adc_wav".into()),
            Some(s) => devices::script::parse_time(s).map_err(|e| format!("[io] adc_at: {e}"))?,
            None => 0,
        };
        Ok(IoSection {
            screenshots,
            screenshot_every_ms: uint("screenshot_every_ms")?,
            wav: t.bool("io", "wav").unwrap_or(false),
            levels: t.bool("io", "levels").unwrap_or(false),
            leds: t.bool("io", "leds").unwrap_or(false),
            audio_slots,
            chunk_ms: uint("chunk_ms")?.unwrap_or(d.chunk_ms),
            profile,
            midi_log: t.bool("io", "midi_log").unwrap_or(false),
            perf,
            adc_wav,
            adc_at_ns,
            mmr_audit: t.bool("io", "mmr_audit").unwrap_or(false),
        })
    }
}

/// What a headless run collected.
#[derive(Clone, Debug, Default)]
pub struct Collected {
    /// `(guest ns, FNV-1a hash of the visible area)` each time the screen changed.
    pub screen_changes: Vec<(u64, u64)>,
    /// Screenshots written.
    pub screenshots: Vec<std::path::PathBuf>,
    /// Audio frames seen.
    pub audio_frames: u64,
    /// `(guest ns, peak of either audio slot over the chunk)` for chunks with audio.
    pub peaks: Vec<(u64, u32)>,
    /// LED/power changes seen.
    pub led_changes: u64,
}

const FNV_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a over `px` from the state `h`: the hash of a concatenation is the fold of its parts.
fn fnv_extend(h: u64, px: &[u16]) -> u64 {
    px.iter()
        .fold(h, |h, &p| (h ^ u64::from(p)).wrapping_mul(0x0100_0000_01b3))
}

fn io_err(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// `perf.txt` (`[io] perf`): per `every` of guest time, each core's load (the cycles it executed,
/// idle excluded, over the cycles its clock had: the window's CPU load), its guest instructions
/// per guest second, and the host's wall time and speed (guest time over wall time) for the
/// window; then the same over the whole run and over the run after its first window. The
/// wall-clock columns are the only ones in a headless run's outputs that depend on the host;
/// the guest's columns are exact and the same in every run.
pub struct Perf {
    every_ns: u64,
    hz: [u64; 2],
    /// The run's start: guest ns, executed cycles, instructions, wall.
    first: Mark,
    /// After the first window.
    second: Option<Mark>,
    last: Mark,
    text: String,
}

#[derive(Clone, Copy)]
struct Mark {
    ns: u64,
    executed: [u64; 2],
    instructions: [u64; 2],
    wall: std::time::Instant,
}

impl Mark {
    fn of(b: &mut crate::os::OsBoard) -> Mark {
        let m = b.machine();
        let ex = &m.stats().executed;
        let e = |i: usize| ex.get(i).copied().unwrap_or(0);
        Mark {
            ns: m.now_ns(),
            executed: [e(0), e(1)],
            instructions: [
                m.cpu(crate::os::MASTER).instructions().unwrap_or(0),
                m.cpu(crate::os::SLAVE).instructions().unwrap_or(0),
            ],
            wall: std::time::Instant::now(),
        }
    }
}

impl Perf {
    /// Start at `b`'s present, one line per `every_ns` of guest time.
    pub fn new(b: &mut crate::os::OsBoard, every_ns: u64) -> Perf {
        let m = b.machine();
        let hz = [m.core_hz(crate::os::MASTER), m.core_hz(crate::os::SLAVE)];
        let first = Mark::of(b);
        Perf {
            every_ns,
            hz,
            first,
            second: None,
            last: first,
            text:
                "# guest_s\tmaster_load_%\tslave_load_%\tmaster_mips\tslave_mips\twall_s\tspeed_x\n"
                    .to_string(),
        }
    }

    /// The next guest time a line is due at.
    pub fn due_ns(&self) -> u64 {
        self.last.ns + self.every_ns
    }

    fn row(&self, a: &Mark, z: &Mark) -> String {
        let dt = z.ns.saturating_sub(a.ns).max(1) as f64;
        let wall = (z.wall - a.wall).as_secs_f64();
        let load = |i: usize| {
            100.0 * (z.executed[i] - a.executed[i]) as f64 / (dt * self.hz[i] as f64 / 1e9)
        };
        let mips = |i: usize| (z.instructions[i] - a.instructions[i]) as f64 / dt * 1e3;
        format!(
            "{:.3}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.3}\t{:.3}",
            z.ns as f64 / 1e9,
            load(0),
            load(1),
            mips(0),
            mips(1),
            wall,
            dt / 1e9 / wall.max(1e-9)
        )
    }

    /// After a step: a line when a window has ended.
    pub fn stop(&mut self, b: &mut crate::os::OsBoard) {
        if b.machine().now_ns() < self.due_ns() {
            return;
        }
        let z = Mark::of(b);
        let line = self.row(&self.last, &z);
        self.text.push_str(&line);
        self.text.push('\n');
        self.second.get_or_insert(z);
        self.last = z;
    }

    /// The file: the lines (the last one ends at the run's end, a shorter window when the
    /// end is not at a line's time), then `# all` (the whole run) and `# after first` (from the end of
    /// the first window, which holds a restore's or a boot's start-up), at `b`'s present.
    pub fn text(&self, b: &mut crate::os::OsBoard) -> String {
        let z = Mark::of(b);
        let mut t = self.text.clone();
        // the window the run ended in, when the end was not at a line's time
        if z.ns > self.last.ns {
            t.push_str(&self.row(&self.last, &z));
            t.push('\n');
        }
        t.push_str(&format!("# all\t{}\n", self.row(&self.first, &z)));
        if let Some(s) = self.second.filter(|s| s.ns < z.ns) {
            t.push_str(&format!("# after first\t{}\n", self.row(&s, &z)));
        }
        t
    }
}

/// Run `file`'s OS board headless with `events` as its input script, writing `os_report.txt`
/// and what `[io]` asks for to `out`: `screen_<ms>.bmp`, `screen.txt` (the screen's change
/// times), `audio.wav`, `levels.txt`, `leds.txt`, `inputs.txt` (the applied inputs), and the
/// images as the run left them (`flash.bin`, with `[os] emmc` `card.emmc`: `os_images`).
pub fn run_file(
    file: &crate::BoardFile,
    master: Box<dyn cpu_api::Cpu>,
    slave: Box<dyn cpu_api::Cpu>,
    events: &[Event],
    out: &Path,
) -> Result<(crate::os::End, String, Collected), String> {
    run_file_with(file, master, slave, events, Some(out), &mut SendAll)
}

/// What [`run_file_with`] lets a caller add to the run: how the inputs reach the board, extra
/// stops, and a closing line for the report (snapshots and record/replay, `os_snap::Session`).
pub trait RunHooks {
    /// Deliver `events` to the new (possibly restored) board.
    fn start(&mut self, b: &mut crate::os::OsBoard, events: &[Event]) -> Result<(), String>;
    /// The next guest time the loop must stop at, if any.
    fn due_ns(&self) -> Option<u64> {
        None
    }
    /// The DAC words drained after each step (a run that writes a report only).
    fn audio(&mut self, _words: &[u32]) {}
    /// Called after each step (after the audio is drained).
    fn stop(&mut self, _b: &mut crate::os::OsBoard) -> Result<(), String> {
        Ok(())
    }
    /// Called at the end of a run that writes a report; its text is appended to the report.
    fn end(&mut self, _b: &mut crate::os::OsBoard) -> Result<String, String> {
        Ok(String::new())
    }
}

/// The plain run: every event sent at the start, except those a restored snapshot already
/// holds (its first `inputs_sent()`, when the snapshot came from a run of the same scenario;
/// `os_snap::events_to_send`).
pub struct SendAll;

impl RunHooks for SendAll {
    fn start(&mut self, b: &mut crate::os::OsBoard, events: &[Event]) -> Result<(), String> {
        for e in crate::os_snap::events_to_send(b, events)? {
            b.send(e.at_ns, e.input.clone());
        }
        Ok(())
    }
}

/// [`run_file`] with `hooks`; with no `out`, the plain run.
///
/// The plain run writes nothing and watches nothing ([`crate::os::Observers::NONE`], so no
/// hashes, levels or marks), except a stall: when `[os] stall_ms` is set and the window can
/// close before the limit, the board tracks entries for it (`docs/board.md` §Observers). Its
/// report is one line, the guest time and each core's executed count; `hooks.audio` and
/// `hooks.end` are not called. The guest runs exactly as in a run with `out`.
pub fn run_file_with(
    file: &crate::BoardFile,
    master: Box<dyn cpu_api::Cpu>,
    slave: Box<dyn cpu_api::Cpu>,
    events: &[Event],
    out: Option<&Path>,
    hooks: &mut dyn RunHooks,
) -> Result<(crate::os::End, String, Collected), String> {
    use crate::os::{default_stall_ms, End, Observers, DEFAULT_LIMIT_NS};
    let cfg = &file.io;
    let os = file.os.clone().unwrap_or_default();
    let limit = file.run.limit_ns.unwrap_or(DEFAULT_LIMIT_NS);
    crate::os_usb::check_events(file.usb.as_ref(), events)?;
    let Some(out) = out else {
        let stall = os.stall_ms.map(|ms| ms * 1_000_000);
        let obs = Observers {
            stall: stall.is_some_and(|s| s <= limit),
            ..Observers::NONE
        };
        let mut b = crate::os::board_from_file(file, master, slave, obs)?;
        return run_plain(&mut b, events, limit, cfg.chunk_ms, stall, hooks);
    };
    std::fs::create_dir_all(out).map_err(io_err(out))?;
    let mut b = crate::os::board_from_file(file, master, slave, Observers::REPORT)?;
    let io = b.io();
    hooks.start(&mut b, events)?;
    let stall = os
        .stall_ms
        .unwrap_or_else(|| default_stall_ms(file.cpu.tier))
        * 1_000_000;
    let chunk = cfg.chunk_ms * 1_000_000;
    let mut shots: Vec<u64> = cfg.screenshots.clone();
    if let Some(every) = cfg.screenshot_every_ms {
        shots.extend((1..=limit / (every * 1_000_000)).map(|k| k * every * 1_000_000));
    }
    shots.sort_unstable();
    shots.dedup();
    let mut shots = std::collections::VecDeque::from(shots);
    let wav_path = out.join("audio.wav");
    let mut wav = if cfg.wav {
        Some(WavWriter::create(&wav_path, io.sample_rate()).map_err(io_err(&wav_path))?)
    } else {
        None
    };
    let mut levels = String::new();
    let mut leds = String::new();
    let mut screen_txt = String::new();
    let mut got = Collected::default();
    let mut last_hash = None;
    let mut last_leds: Option<(Vec<u16>, u8)> = None;
    let mut profiler = match cfg.profile {
        Some(p) => Some(crate::os_profile::Profiler::new(
            p,
            crate::os_profile::Table::from_file(file)?,
        )),
        None => None,
    };
    let mut perf = cfg.perf.map(|ms| Perf::new(&mut b, ms * 1_000_000));
    let mut midi_log = String::new();
    let end = loop {
        let t = b.machine().now_ns();
        let mut next = (t + chunk).min(limit);
        if let Some(&s) = shots.front() {
            next = next.min(s.max(t + 1));
        }
        if let Some(p) = &perf {
            next = next.min(p.due_ns().max(t + 1));
        }
        if let Some(d) = hooks.due_ns() {
            next = next.min(d.max(t + 1));
        }
        let end = match profiler.as_mut() {
            Some(p) => p.run(&mut b, next, stall),
            None => b.run(next, stall, |_| false),
        };
        let now = b.machine().now_ns();
        // Audio.
        let a = io.take_audio();
        hooks.audio(&a.words);
        if a.frames() > 0 {
            got.audio_frames += a.frames() as u64;
            let lv = a.levels();
            let (l, r) = cfg.audio_slots;
            let peak = [l, r]
                .iter()
                .filter_map(|&s| lv.get(s))
                .map(|x| x.peak)
                .max()
                .unwrap_or(0);
            got.peaks.push((now, peak));
            if cfg.levels {
                levels.push_str(&format!("{:.3}", now as f64 / 1e9));
                for x in &lv {
                    levels.push_str(&format!(" {:08x}/{:.0}", x.peak, x.rms));
                }
                levels.push('\n');
            }
            if let Some(w) = wav.as_mut() {
                w.write(&a.stereo(cfg.audio_slots))
                    .map_err(io_err(&wav_path))?;
            }
        }
        // The screen.
        // Hashed in place; the GRAM is copied only for a screenshot.
        if let Some(d) = io.display.as_ref() {
            let h = d.with(|p| {
                if p.showing() {
                    p.visible_rows().fold(FNV_BASIS, fnv_extend)
                } else {
                    0
                }
            });
            if last_hash != Some(h) {
                last_hash = Some(h);
                got.screen_changes.push((now, h));
                screen_txt.push_str(&format!("{:.3} {h:016x}\n", now as f64 / 1e9));
            }
            while shots.front().is_some_and(|&s| s <= now) {
                let s = shots.pop_front().unwrap_or_default();
                let p = out.join(format!("screen_{}.bmp", s / 1_000_000));
                std::fs::write(&p, bmp(&screen(&d.frame()))).map_err(io_err(&p))?;
                got.screenshots.push(p);
            }
        }
        // LEDs and power.
        let ps = io.psoc();
        let cur = (ps.leds.to_vec(), ps.power_mode);
        if last_leds.as_ref() != Some(&cur) {
            got.led_changes += 1;
            if cfg.leds {
                leds.push_str(&format!("{:.3} power {:02x}", now as f64 / 1e9, cur.1));
                for v in &cur.0 {
                    leds.push_str(&format!(" {v:04x}"));
                }
                leds.push('\n');
            }
            last_leds = Some(cur);
        }
        if cfg.midi_log {
            let got = crate::os_usb::midi_receive(&b);
            if !got.is_empty() {
                let bytes = devices::usb::host::midi::decode(0, &got);
                midi_log.push_str(&format!("{now} "));
                for x in bytes {
                    midi_log.push_str(&format!("{x:02x}"));
                }
                midi_log.push('\n');
            }
        }
        if let Some(p) = perf.as_mut() {
            p.stop(&mut b);
        }
        hooks.stop(&mut b)?;
        if end != End::Limit || now >= limit {
            break end;
        }
    };
    let mut files: Vec<(&str, String)> = vec![("screen.txt", screen_txt)];
    if cfg.midi_log {
        files.push(("midi.log", midi_log));
    }
    if let Some(p) = &perf {
        files.push(("perf.txt", p.text(&mut b)));
    }
    if cfg.levels {
        files.push(("levels.txt", levels));
    }
    if cfg.leds {
        files.push(("leds.txt", leds));
    }
    if let Some(p) = &profiler {
        files.push(("profile.txt", p.text()));
    }
    files.push(("inputs.txt", devices::script::format(&io.input_log())));
    if let Some((log, json)) = b.dcache_reports() {
        files.push(("dcache.log", log));
        files.push(("dcache.json", json));
    }
    for (name, text) in files {
        let p = out.join(name);
        std::fs::write(&p, text).map_err(io_err(&p))?;
    }
    if let Some(w) = wav {
        w.finish().map_err(io_err(&wav_path))?;
    }
    let top = got.peaks.iter().map(|p| p.1).max().unwrap_or(0);
    let last_change = got.screen_changes.last().map_or(0, |c| c.0);
    let display = io.display.as_ref().map_or("no display".to_string(), |d| {
        d.with(|p| {
            let f = p.frame();
            let n = p.commands().len();
            let tail: Vec<String> = p.commands()[n.saturating_sub(12)..]
                .iter()
                .map(|c| format!("{:02x}", c.cmd))
                .collect();
            format!(
                "on {} sleeping {} commands {} (last {}) ram bytes {} resets {} te {}",
                f.display_on,
                f.sleeping,
                p.command_count(),
                tail.join(" "),
                p.ram_bytes(),
                p.resets().len(),
                f.te_pulses
            )
        })
    });
    let closing = hooks.end(&mut b)?;
    let report = format!(
        "end {end:?}\n{}io: {} screen changes (last at {:.3} s), {} screenshots, {} audio frames \
         (peak {top:08x} on slots {:?}), {} LED/power changes, {} inputs applied, {} pending\ndisplay: {display}\n{closing}",
        b.report(),
        got.screen_changes.len(),
        last_change as f64 / 1e9,
        got.screenshots.len(),
        got.audio_frames,
        cfg.audio_slots,
        got.led_changes,
        io.input_log().len(),
        io.pending_inputs(),
    );
    let report = b.scrub_report(report);
    let p = out.join("os_report.txt");
    std::fs::write(&p, &report).map_err(io_err(&p))?;
    if cfg.mmr_audit {
        for (core, name) in [
            (crate::os::MASTER, "mmr_master.tsv"),
            (crate::os::SLAVE, "mmr_slave.tsv"),
        ] {
            let p = out.join(name);
            std::fs::write(&p, b.mmr_audit(core)).map_err(io_err(&p))?;
        }
    }
    // A core with a timing model (`[cpu] tier = "model"`): its cycles by rule.
    let mut timing = String::new();
    for (name, id) in [("master", crate::os::MASTER), ("slave", crate::os::SLAVE)] {
        if let Some(r) = b.machine_ref().cpu(id).timing_report() {
            timing.push_str(&format!("# {name}\n{r}\n"));
        }
    }
    if !timing.is_empty() {
        let p = out.join("timing.txt");
        std::fs::write(&p, b.scrub_report(timing)).map_err(io_err(&p))?;
    }
    if let Some(d) = &io.display {
        // Every panel command with its parameters, then the reset pulses: the panel's own log
        // carries no times, so the pulses are what places a re-initialisation.
        let text = d.with(|p| {
            let mut t = String::new();
            for c in p.commands() {
                let params: Vec<String> = c.params.iter().map(|b| format!("{b:02x}")).collect();
                t.push_str(&format!("cmd {:02x} {}\n", c.cmd, params.join(" ")));
            }
            for r in p.resets() {
                t.push_str(&format!("reset {} {}\n", r.low_ns, r.high_ns));
            }
            t
        });
        let p = out.join("display.txt");
        std::fs::write(&p, text).map_err(io_err(&p))?;
    }
    if os.log_from_ms.is_some() {
        for (core, name) in [
            (crate::os::MASTER, "master.log"),
            (crate::os::SLAVE, "slave.log"),
        ] {
            let mut text = b.marks(core).log.join("\n");
            text.push('\n');
            let p = out.join(name);
            std::fs::write(&p, text).map_err(io_err(&p))?;
        }
    }
    write_link_log(&b, out)?;
    write_nordic(&io, out)?;
    write_psoc(&io, out)?;
    if !b.resets().is_empty() {
        let p = out.join(crate::os_reset::RESET_LOG);
        std::fs::write(&p, b.reset_log()).map_err(io_err(&p))?;
    }
    crate::os_usb::write_outputs(&mut b, out)?;
    crate::os_images::write(&b, &os, out)?;
    crate::os_images::write_emmc_log(&b, out)?;
    Ok((end, report, got))
}

/// `link.log` (`docs/cli.md` "Outputs"): the master's UART0/1 bytes (`devices::link`).
fn write_link_log(b: &crate::os::OsBoard, out: &Path) -> Result<(), String> {
    if let Some(text) = b.link_log() {
        let p = out.join("link.log");
        std::fs::write(&p, text).map_err(io_err(&p))?;
    }
    Ok(())
}

/// `nordic.log` and `nordic_dfu_<k>.bin` (`docs/cli.md` "Outputs"): the Nordic peer's DFU
/// summary, one line per DFU command or request and per restart, and each transfer's chunk
/// data; nothing from a `silent` peer, which keeps neither.
fn write_nordic(io: &OsIo, out: &Path) -> Result<(), String> {
    io.nordic.with(|s| {
        if !s.dfu_log.is_empty() {
            let p = out.join(NORDIC_LOG);
            let mut text = s.dfu_log.join("\n");
            text.push('\n');
            std::fs::write(&p, text).map_err(io_err(&p))?;
        }
        for (k, img) in s.images.iter().enumerate().filter(|(_, i)| !i.is_empty()) {
            let p = out.join(format!("{NORDIC_IMAGE_PREFIX}{}.bin", k + 1));
            std::fs::write(&p, img).map_err(io_err(&p))?;
        }
        Ok(())
    })
}

/// `psoc.log` and `psoc_rows.cyacd` (`docs/cli.md` "Outputs"): the PSoC bootloader's
/// packets and mode changes, and every row programmed as last programmed, in `.cyacd` text
/// (the header from `[psoc]`'s silicon id and revision and its check); nothing from a peer
/// without a bootloader, or for a file with nothing to say.
fn write_psoc(io: &OsIo, out: &Path) -> Result<(), String> {
    let Some(v) = &io.psoc_boot else {
        return Ok(());
    };
    v.with(|s| {
        if !s.log.is_empty() {
            let p = out.join(PSOC_LOG);
            let mut text = s.log.join("\n");
            text.push('\n');
            std::fs::write(&p, text).map_err(io_err(&p))?;
        }
        if !s.rows.is_empty() {
            let p = out.join(PSOC_ROWS);
            std::fs::write(&p, s.rows_text()).map_err(io_err(&p))?;
        }
        Ok(())
    })
}

/// The PSoC bootloader's packet log.
pub const PSOC_LOG: &str = "psoc.log";
/// The PSoC rows as programmed.
pub const PSOC_ROWS: &str = "psoc_rows.cyacd";

/// The Nordic's DFU summary file.
pub const NORDIC_LOG: &str = "nordic.log";
/// The prefix of a transfer's chunk data file, `nordic_dfu_<k>.bin`.
pub const NORDIC_IMAGE_PREFIX: &str = "nordic_dfu_";

/// The loop of [`run_file_with`]'s plain run: the same stops (chunks and `hooks.due_ns`), the
/// audio drained so the codec port's buffer stays small, nothing collected.
fn run_plain(
    b: &mut crate::os::OsBoard,
    events: &[Event],
    limit: u64,
    chunk_ms: u64,
    stall: Option<u64>,
    hooks: &mut dyn RunHooks,
) -> Result<(crate::os::End, String, Collected), String> {
    use crate::os::End;
    let io = b.io();
    hooks.start(b, events)?;
    let tracked = b.observers().stall;
    let stall_ns = stall.filter(|_| tracked).unwrap_or(u64::MAX);
    let chunk = chunk_ms * 1_000_000;
    let end = loop {
        let t = b.machine().now_ns();
        let mut next = (t + chunk).min(limit);
        if let Some(d) = hooks.due_ns() {
            next = next.min(d.max(t + 1));
        }
        let end = b.run(next, stall_ns, |_| false);
        io.take_audio();
        hooks.stop(b)?;
        if end != End::Limit || b.machine().now_ns() >= limit {
            break end;
        }
    };
    let now = b.machine().now_ns();
    // Untracked, a stall needs `now - last_new >= stall` with `last_new >= 0`: below `stall`
    // none can have happened; at or past it the report run might have stalled.
    if let Some(s) = stall.filter(|&s| !tracked && now >= s) {
        return Err(format!(
            "the run reached guest time {now} ns, past its stall window ({s} ns), without the \
             entry tracking that decides a stall; run it with --out (docs/cli.md)"
        ));
    }
    let ex = b.machine().stats().executed.clone();
    Ok((
        end,
        format!("time {now} ns, executed {ex:?}\n"),
        Collected::default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_pops_in_time_then_send_order() {
        let mut q = Queue::default();
        let key = |index, down| Input::Key { index, down };
        q.push(300, key(1, true));
        q.push(100, key(2, true));
        q.push(300, key(3, true));
        q.push(100, key(4, true));
        let order: Vec<_> = std::iter::from_fn(|| q.pop(7)).collect();
        assert_eq!(
            order,
            vec![key(2, true), key(4, true), key(1, true), key(3, true)]
        );
        assert_eq!(q.log.len(), 4);
        assert!(q.log.iter().all(|e| e.at_ns == 7));
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn audio_levels_and_stereo() {
        let a = Audio {
            slots: 3,
            words: vec![3, (-4i32) as u32, 0, (-3i32) as u32, 4, 0],
        };
        assert_eq!(a.frames(), 2);
        assert_eq!(a.stereo((1, 0)), vec![[-4, 3], [4, -3]]);
        assert!(a.stereo((0, 3)).is_empty());
        let l = a.levels();
        assert_eq!(l[0].peak, 3);
        assert_eq!(l[1].peak, 4);
        assert!((l[0].rms - 3.0).abs() < 1e-9 && (l[1].rms - 4.0).abs() < 1e-9);
        assert_eq!(l[2], Level::default());
    }

    #[test]
    fn rgb565_expands_to_full_range() {
        assert_eq!(rgb888(0xffff), [255, 255, 255]);
        assert_eq!(rgb888(0xf800), [255, 0, 0]);
        assert_eq!(rgb888(0x07e0), [0, 255, 0]);
        assert_eq!(rgb888(0x001f), [0, 0, 255]);
    }

    #[test]
    fn bmp_header_and_padding() {
        let s = Screen {
            width: 3,
            height: 2,
            rgb: (0..18).collect(),
        };
        let b = bmp(&s);
        let row = 12; // 9 bytes padded to 12
        assert_eq!(&b[0..2], b"BM");
        assert_eq!(
            u32::from_le_bytes(b[2..6].try_into().unwrap()),
            54 + 2 * row
        );
        assert_eq!(b.len(), 54 + 2 * row as usize);
        assert_eq!(u16::from_le_bytes([b[28], b[29]]), 24);
        // Bottom-up: the first row stored is image row 1, pixels as BGR.
        assert_eq!(&b[54..57], &[11, 10, 9]);
        assert_eq!(&b[54 + row as usize..54 + row as usize + 3], &[2, 1, 0]);
    }

    #[test]
    fn wav_header_fields() {
        let h = wav_header(2, 48_000, 32, 10);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 36 + 80);
        assert_eq!(&h[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 384_000);
        assert_eq!(u16::from_le_bytes([h[32], h[33]]), 8);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 80);
    }

    #[test]
    fn screen_rotates_the_visible_area() {
        use devices::display::VISIBLE_W;
        let mut f = Frame {
            width: 320,
            height: 480,
            pixels: vec![0; 320 * 480],
            madctl: MADCTL_BGR,
            display_on: true,
            sleeping: false,
            inverted: true,
            te_pulses: 0,
        };
        // GRAM (49, 0), the visible area's first pixel, lands at screen (0, 0) and GRAM
        // (270, 0) at screen (0, 221). observed: with the other order the OS's own text (the
        // splash's "init file system", the main screen's track labels) reads upside down.
        f.pixels[49] = 0xf800;
        f.pixels[49 + VISIBLE_W as usize - 1] = 0x07e0;
        let s = screen(&f);
        assert_eq!((s.width, s.height), (480, VISIBLE_W));
        assert_eq!(&s.rgb[0..3], &[255, 0, 0]);
        let o = ((VISIBLE_W - 1) * 480 * 3) as usize;
        assert_eq!(&s.rgb[o..o + 3], &[0, 255, 0]);
        f.display_on = false;
        assert!(screen(&f).rgb.iter().all(|&b| b == 0));
    }

    #[test]
    fn screen_colour_follows_bgr_and_inversion() {
        // In the OS's configured state (BGR set, INVON) the words show as written.
        assert_eq!(glass_rgb(0xf800, MADCTL_BGR | 0x90, true), [255, 0, 0]);
        assert_eq!(glass_rgb(0x0000, MADCTL_BGR, true), [0, 0, 0]);
        // BGR cleared: red and blue exchange.
        assert_eq!(glass_rgb(0xf800, 0x90, true), [0, 0, 255]);
        assert_eq!(glass_rgb(0x07e0, 0, true), [0, 255, 0]);
        // INVOFF: every channel complemented.
        assert_eq!(glass_rgb(0x0000, MADCTL_BGR, false), [255, 255, 255]);
        assert_eq!(glass_rgb(0xf800, MADCTL_BGR, false), [0, 255, 255]);
        // Both.
        assert_eq!(glass_rgb(0xf800, 0, false), [255, 255, 0]);
        let mut f = Frame {
            width: 320,
            height: 480,
            pixels: vec![0x001f; 320 * 480],
            madctl: 0,
            display_on: true,
            sleeping: false,
            inverted: true,
            te_pulses: 0,
        };
        assert_eq!(&screen(&f).rgb[0..3], &[255, 0, 0]);
        f.madctl = MADCTL_BGR;
        assert_eq!(&screen(&f).rgb[0..3], &[0, 0, 255]);
        f.inverted = false;
        assert_eq!(&screen(&f).rgb[0..3], &[255, 255, 0]);
    }

    /// `adc_wav`/`adc_at`: an input WAV, its words at the top of the slot; `adc_at` alone is an
    /// error; 16- and 24-bit samples placed as the codec sends them.
    #[test]
    fn adc_wav_reads() {
        let t = Toml::parse("[io]\nadc_wav = \"in.wav\"\nadc_at = \"8s\"\n").unwrap();
        let io = IoSection::from_toml(&t).unwrap();
        assert_eq!(io.adc_wav.as_deref(), Some(Path::new("in.wav")));
        assert_eq!(io.adc_at_ns, 8_000_000_000);
        assert!(IoSection::from_toml(&Toml::parse("[io]\nadc_at = \"1s\"\n").unwrap()).is_err());
        let mut w = wav_header(2, 44_100, 16, 2).to_vec();
        for v in [1i16, -1, 0x7fff, -0x8000] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        let g = read_adc_wav(&w, 5).unwrap();
        assert_eq!((g.at_ns, g.rate, g.channels), (5, 44_100, 2));
        assert_eq!(g.words, [0x1_0000, 0xffff_0000, 0x7fff_0000, 0x8000_0000]);
        let mut w = wav_header(1, 48_000, 24, 1).to_vec();
        w.extend_from_slice(&[0x56, 0x34, 0x12]);
        assert_eq!(read_adc_wav(&w, 0).unwrap().words, [0x1234_5600]);
        assert!(read_adc_wav(b"RIFF\0\0\0\0WAVE", 0).is_err());
        // no frames; 24-bit samples in 4-byte containers; a time that is not a string
        assert!(read_adc_wav(&wav_header(2, 44_100, 16, 0), 0).is_err());
        w[32] = 4;
        assert!(read_adc_wav(&w, 0).is_err());
        let t = Toml::parse("[io]\nadc_wav = \"in.wav\"\nadc_at = 8\n").unwrap();
        assert!(IoSection::from_toml(&t).is_err());
    }

    #[test]
    fn io_section_parses() {
        let t = Toml::parse(
            "[io]\nscreenshots = \"4s 4500ms\"\nwav = true\naudio_slots = \"2 3\"\nchunk_ms = 5\n",
        )
        .unwrap();
        let io = IoSection::from_toml(&t).unwrap();
        assert_eq!(io.screenshots, vec![4_000_000_000, 4_500_000_000]);
        assert!(io.wav && !io.leds);
        assert_eq!(io.audio_slots, (2, 3));
        assert_eq!(io.chunk_ms, 5);
        let bad = Toml::parse("[io]\naudio_slots = \"1\"\n").unwrap();
        assert!(IoSection::from_toml(&bad).is_err());
        assert_eq!(io.profile, None);
    }

    #[test]
    fn io_profile_keys_parse() {
        use crate::os_profile::ProfileConfig;
        let p = |s: &str| IoSection::from_toml(&Toml::parse(s).unwrap());
        let io = p("[io]\nprofile = true\n").unwrap();
        assert_eq!(io.profile, Some(ProfileConfig::default()));
        assert!(io.writes_files());
        let io = p(
            "[io]\nprofile = true\nprofile_from_ms = 4000\nprofile_to_ms = 5000\n\
                    profile_every_us = 50\n",
        )
        .unwrap();
        assert_eq!(
            io.profile,
            Some(ProfileConfig {
                from_ns: 4_000_000_000,
                to_ns: Some(5_000_000_000),
                every_ns: 50_000,
            })
        );
        assert!(p("[io]\nprofile = true\nprofile_from_ms = 5\nprofile_to_ms = 5\n").is_err());
        assert!(p("[io]\nprofile = true\nprofile_every_us = 0\n").is_err());
        let io = p("[io]\nperf = true\nmidi_log = true\n").unwrap();
        assert_eq!((io.perf, io.midi_log), (Some(1000), true));
        assert!(io.writes_files());
        assert_eq!(
            p("[io]\nperf = true\nperf_every_ms = 250\n").unwrap().perf,
            Some(250)
        );
        assert!(
            p("[io]\nperf_every_ms = 250\n").is_err(),
            "needs perf = true"
        );
        assert!(p("[io]\nperf = true\nperf_every_ms = 0\n").is_err());
        let io = p("[io]\nmmr_audit = true\n").unwrap();
        assert!(io.mmr_audit && io.writes_files());
        assert!(!p("[io]\nchunk_ms = 10\n").unwrap().mmr_audit);
        assert!(
            p("[io]\nprofile_from_ms = 5\n").is_err(),
            "a window needs profile = true"
        );
    }

    /// A `perf.txt` row: load is executed cycles over the clock's cycles in the window, MIPS
    /// the instructions per guest second, speed guest time over wall time.
    #[test]
    fn perf_row_is_load_mips_and_speed() {
        let w0 = std::time::Instant::now();
        let a = Mark {
            ns: 1_000_000_000,
            executed: [0, 100],
            instructions: [5, 0],
            wall: w0,
        };
        let z = Mark {
            ns: 2_000_000_000,
            executed: [200_000_000, 100 + 400_000_000],
            instructions: [5 + 150_000_000, 300_000_000],
            wall: w0 + std::time::Duration::from_millis(500),
        };
        let p = Perf {
            every_ns: 1_000_000_000,
            hz: [400_000_000; 2],
            first: a,
            second: None,
            last: a,
            text: String::new(),
        };
        assert_eq!(
            p.row(&a, &z),
            "2.000\t50.00\t100.00\t150.00\t300.00\t0.500\t2.000"
        );
    }
}
