//! SPORT0 on the slave and SPORT1 on the master: the multichannel (TDM) serial ports that
//! carry the audio between the codec and the slave, and between the two cores, with their
//! DMA channels paced at the frame rate, the inter-core TDM link, and the codec-side port
//! where samples are captured and injected.
//!
//! HRM: "Serial Port (SPORT)" chapter (ch. 31). Checked against the HRM: the addresses (Tables
//! A-59, A-60), `CTL` bits SPENPRI 0, SLEN 8:4, ICLK 10, IFS 14, SPENSEC 24, SPTRAN 25 and the
//! read-only status bits 31:26 (Table 31-23), `MCTL` MCE 0 and WSIZE 14:8 (Table 31-29), `CTL2`
//! FSMUXSEL 0 and CKMUXSEL 1 (Table 31-21), the DMA SIDs (SEC source list, ch. 8). The values are
//! as the OS's `sport_init` programs them (SPORT0, SPORT1 and their DMA; `// observed:`): half A at
//! the block's base and half B at `+0x80`, `CTL` `+0` (bit 0 SPENPRI, bit 24 SPENSEC, bit 25
//! SPTRAN, bits 4–8 SLEN; the clock and frame sync are external: ICLK/IFS clear), `DIV` `+4`,
//! `MCTL` `+8` (bit 0 MCE, bits 8–14 WSIZE = slots − 1), `CS0` `+0xc` (the enabled slots), `CTL2`
//! `+0x28` (CKMUX/FSMUX: the half takes its clocks from the other half). SPORT0 is at `0x2004d000`,
//! SPORT1 at `0x2004e000`.
//!
//! The OS's configuration (`// observed:`, the numbers this module is built to serve):
//!
//! | | BFS A (SPORT0, DMA0) | BFS B (SPORT0, DMA1) | BFM A (SPORT1, DMA2) | BFM B (SPORT1, DMA3) |
//! | --- | --- | --- | --- | --- |
//! | direction | receive | transmit | receive | transmit |
//! | slots | 6 | 8 | 8 | 6 |
//! | data lines | primary + secondary | primary + secondary | secondary | secondary |
//!
//! Behaviour:
//! - **Frames.** The codec supplies the clocks (nothing in software says on which pins), so
//!   one device is the **clock owner** ([`SportConfig::frame_hz`]) and ticks once per frame
//!   from reset; it then tells its peer on the other core ([`SportConfig::peer`]) to run the
//!   same frame (`DeviceCtx::schedule_for`, delay 0: the peer's frame fires right after, at the
//!   same time). Frame `k` is due at `t0 + k × 10^9 / frame_hz` exactly (integer arithmetic),
//!   so the frame rate is not rounded per frame.
//! - **A transmit half** with an enable set reads one frame's words from its paced DMA
//!   channel: `slots × lines` 32-bit words, a slot's primary word before its secondary one
//!   (the two data lines' words interleaved per slot, *HRM unverified*; the slave's 12-slot
//!   receive stream of 6 slots × 2 lines is what the OS's `core_input_select` consumes). The
//!   primary words go to the codec port (the DAC side), the secondary words to the TDM link;
//!   with the DMA not running the frame is zeros (underrun). The words are the stream's
//!   whatever the channel's `MSIZE`, and with `MCTL.MCPDE` only the slots that `CS0` enables
//!   have any, in both directions.
//! - **A receive half** builds its frame from the codec port (the ADC side, primary line) and
//!   the link's last frame from the other core (secondary line), and writes it to its paced
//!   DMA channel; with the DMA not running the frame is dropped.
//! - The DMA engine (`stream::PacedChannel`) does the rest: the receive half is a 1-D list
//!   with one interrupt per `64 × lines × slots` words, the transmit half a 2-D list reading
//!   `lines × slots` words per row with a `0x100`-byte stride between channels and one
//!   interrupt per 64 rows (the OS's `XCNT`/`XMOD`/`YCNT`/`YMOD` and `CFG` words). The
//!   interrupt reaches the SEC as the channel's source: DMA0 `0x1d`, DMA1 `0x1f`, DMA2 `0x21`,
//!   DMA3 `0x23` (SEC sources 29, 31, 33, 35: SPORT0_A_DMA .. SPORT1_B_DMA; the OS sets priorities on `0x1d`/`0x1f` (BFS) and `0x21`/`0x23`
//!   (BFM) and installs `sport_dma_isr` on `0x1f` (reading `DMA1_STAT`) and `0x21` (reading
//!   `DMA2_STAT`); the board assigns them with `Dma::set_sid`).
//! - **Latency across the link:** the owner's frame runs first, so the slave's secondary
//!   transmit words of frame `k` reach the master's receive of frame `k`, and the master's
//!   transmit words of frame `k` reach the slave's receive of frame `k + 1`.
//! - **Frame-sync pins** ([`SportConfig::fs_pins`]). A half with an external frame sync
//!   (`CTL.IFS` = 0) takes it from its own pin, or from the other half's when its `CTL2.FSMUXSEL`
//!   is set (HRM "Multiplexer Logic", Table 31-5: with `FSMUXSEL_B` set both halves take `SPA_FS`).
//!   The pin reaches the SPORT only while its `PORT_FER` bit gives it to its peripheral (HRM PORT
//!   "Port Multiplexing Control": with the bit clear the pin is a GPIO). The frame sync starts each
//!   multichannel frame and nothing moves without it (HRM SPORT "Multichannel (TDM) Mode", "Frame
//!   Sync Options"), so a frame whose sync falls while the pin is a GPIO is **held off** for that
//!   half: no DMA word moves, the half's place in its buffer stays where it was, and its block ends
//!   one frame later. The codec still clocks that frame: its DAC takes a frame of zeros (the data
//!   line is not driven) and its ADC frame goes by unread; the link carries nothing either way. A
//!   half whose sync is internal (`IFS` = 1), or whose pin the board did not wire, is never held
//!   off. The device learns the pin's `FER` bit from the GPIO's pin-listener notifications
//!   ([`crate::gpio::Gpio::add_pin_listener`]); the sync is taken at the frame's start, as an
//!   instant.
//!
//! Not modelled: the serial clock pins, the frame-sync pins' `PORT_MUX` selection (a set `FER`
//! bit is taken to select the SPORT's function), `DIV`, SLEN other than 32-bit words,
//! `CS1`–`CS3`, the secondary slot masks, the SPORT's own status and error sources, left/right
//! justification, companding, packing, the receive FIFO's depth.

use crate::stream::PacedChannel;
use bus::{CoreId, Device, DeviceCtx, DeviceId, EventHandle, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::rc::Rc;

/// SPORT0 (the slave's, the codec's port).
pub const SPORT0_BASE: u32 = 0x2004_d000;
/// SPORT1 (the master's, the inter-core port).
pub const SPORT1_BASE: u32 = 0x2004_e000;
/// Half B's offset.
pub const HALF_B: u32 = 0x80;
/// Register offsets within a half.
pub const CTL: u32 = 0x00;
pub const MCTL: u32 = 0x08;
pub const CS0: u32 = 0x0c;
/// `MCTL.MCPDE`: the DMA stream carries the enabled slots only (Table 31-29).
pub const MCTL_MCPDE: u32 = 1 << 2;
pub const CTL2: u32 = 0x28;
/// `CTL` bits.
pub const CTL_SPENPRI: u32 = 1;
pub const CTL_SPENSEC: u32 = 1 << 24;
pub const CTL_SPTRAN: u32 = 1 << 25;
/// `CTL.IFS`: the half makes its own frame sync (Table 31-23).
pub const CTL_IFS: u32 = 1 << 14;
/// `CTL2.FSMUXSEL`: the half takes the other half's frame sync (Table 31-21).
pub const CTL2_FSMUXSEL: u32 = 1;
/// `CTL` bits 31:26, DXSPRI, DERRPRI, DXSSEC and DERRSEC: read-only status (Table 31-23),
/// not modelled (they read 0: buffers empty, no error).
pub const CTL_STATUS: u32 = 0xfc00_0000;
/// The `CTL` bits a write keeps: the R/W fields of Table 31-23 (bits 25:24 and 21:0; 23:22 are
/// reserved), as a unit's master SPORT0 kept them (mask tier 2, `docs/devices/measured.md`).
pub const CTL_BITS: u32 = 0x033f_ffff;
/// The `MCTL` bits a write keeps: the R/W fields of Table 31-29 (bits 25:16, 14:4, 2, 0).
pub const MCTL_BITS: u32 = 0x03ff_7ff5;
/// The SEC sources of the audio DMA channels (inferred, see the module doc).
pub const DMA0_SID: u32 = 0x1d;
pub const DMA1_SID: u32 = 0x1f;
pub const DMA2_SID: u32 = 0x21;
pub const DMA3_SID: u32 = 0x23;
/// `SPT0_AFS`, SPORT0 half A's frame sync, on PA12 (data sheet, ADSP-BF70x signal muxing: PA_12
/// function 2; its other place, PC_05, is the slave's attention line): (port, bit).
pub const SPT0_AFS_PIN: (u8, u8) = (crate::gpio::PORT_A, 12);
/// The codec's frame rate, 44.1 kHz. SPORT0 is a slave: the codec supplies the clocks, so no
/// Blackfin register says it (HRM SPORT "Serial Clock": with `ICLK` = 0 the clock is an input
/// and `CLKDIV` is ignored). The codec (device id 0x6360 at I2C 0x1a, `twi::Codec`) may set
/// it in one of the ~120 registers `codec.cpp` writes, but those are not identified (no
/// datasheet in the reference), so the rate is a constant and not derived from them. The OS's
/// audio code assumes it throughout:
/// observed: `audio_callback_bfs` (0x8c0c7b04) budgets each 64-frame block as CCLK × 64 / 44100
/// cycles; `sampler_voice_render` (0x11a090d0) resamples a sample whose rate is not 44100 by
/// rate / 44100.0; `audio_biquad_coeffs` (0x8c0c72e4) takes w0 = 2π f / 44100; the sequencer
/// counts tempo in these blocks, so at 48 kHz the factory project's 120 BPM played at
/// 130.6 BPM (48000/44100 fast; `cli/tests/os_seq.rs`). The bootloader's USB audio function
/// also defaults to 44100 Hz.
pub const DEFAULT_FRAME_HZ: u32 = 44_100;
/// Frames per audio block.
pub const BLOCK_FRAMES: u32 = 64;

const TOKEN_TICK: u64 = 1;
const TOKEN_PEER_FRAME: u64 = 2;

/// The slot words crossing between the cores: the last frame each side transmitted on its
/// secondary line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TdmLink {
    m2s: Vec<u32>,
    s2m: Vec<u32>,
    /// Frames the master and the slave transmitted.
    pub frames_m2s: u64,
    pub frames_s2m: u64,
}

/// The link, shared by both SPORT devices.
pub type TdmLinkHandle = Rc<RefCell<TdmLink>>;

impl TdmLink {
    /// An empty link.
    pub fn new() -> TdmLinkHandle {
        Rc::new(RefCell::new(TdmLink::default()))
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in [&self.m2s, &self.s2m] {
            w.put_u32(v.len() as u32)?;
            for &x in v {
                w.put_u32(x)?;
            }
        }
        w.put_u64(self.frames_m2s)?;
        w.put_u64(self.frames_s2m)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        for v in [&mut self.m2s, &mut self.s2m] {
            let n = r.get_u32()?;
            v.clear();
            for _ in 0..n {
                v.push(r.get_u32()?);
            }
        }
        self.frames_m2s = r.get_u64()?;
        self.frames_s2m = r.get_u64()?;
        Ok(())
    }
}

/// The codec side of the slave's SPORT0: what its primary line carries. The DAC words are
/// captured frame by frame (an output, not state); the ADC words come from a queue the board
/// or a test fills, and when it is empty from the [`AdcSignal`] if one is set (else zeros). The codec's I2C register map lives here too
/// (`crate::twi::Codec` keeps it), so the audio side and the control side are one object.
#[derive(Clone, Debug, Default)]
pub struct CodecPort {
    /// Every DAC word, frame-major, slot-minor.
    pub dac: Vec<u32>,
    /// Slots per DAC frame as last seen.
    pub dac_slots: usize,
    /// Words to feed the ADC side, frame-major.
    pub adc: VecDeque<u32>,
    /// Frames seen on the DAC side and produced on the ADC side.
    pub dac_frames: u64,
    pub adc_frames: u64,
    /// The codec's registers (32-bit address, 16-bit value), as written over I2C.
    pub regs: BTreeMap<u32, u32>,
    /// Strict: the bus clocks run only while [`CodecPort::clocks_set`] holds.
    pub clocks_strict: bool,
    /// Strict: a software reset's boot time, ns (`crate::twi::Codec`); `None`: instant.
    pub boot_ns: Option<u64>,
    /// A signal for the ADC side, read by time when the queue is empty; `None`: zeros.
    pub adc_signal: Option<AdcSignal>,
}

/// A recorded signal the codec's ADC delivers from a guest time on: frame `i` of it is the one
/// whose time falls in `[at_ns + i / rate, at_ns + (i + 1) / rate)` (each end in whole ns), so it plays at its own rate
/// whatever the TDM frame rate, and a run restored from a snapshot hears it at the same guest
/// times. Slot `s` of an ADC frame takes channel `s % channels`; before `at_ns` and after the
/// last frame the slots read 0. Configuration, not state: not in snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdcSignal {
    /// Guest time of the first frame, ns.
    pub at_ns: u64,
    /// Frames per second.
    pub rate: u32,
    /// Channels per frame (at least 1).
    pub channels: usize,
    /// The words, frame-major: the sample's bits at the top of the 32-bit slot (a 16-bit
    /// sample `v` is `v << 16`).
    pub words: Vec<u32>,
}

impl AdcSignal {
    /// Slot `slot`'s word at guest time `now_ns`.
    pub fn word(&self, now_ns: u64, slot: usize) -> u32 {
        let ch = self.channels.max(1);
        if now_ns < self.at_ns {
            return 0;
        }
        // the last frame whose start, in whole ns as the TDM frames' own times are, is not after
        // now: rounding both down keeps a signal at the TDM rate one frame to a frame
        let t = u128::from(now_ns - self.at_ns) + 1;
        let i = (t * u128::from(self.rate.max(1)) - 1) / 1_000_000_000;
        let k = i.saturating_mul(ch as u128) + (slot % ch) as u128;
        usize::try_from(k)
            .ok()
            .and_then(|k| self.words.get(k))
            .copied()
            .unwrap_or(0)
    }
}

/// The port, shared by the SPORT and the TWI codec model.
pub type CodecPortHandle = Rc<RefCell<CodecPort>>;

impl CodecPort {
    /// An empty port.
    pub fn new() -> CodecPortHandle {
        Rc::new(RefCell::new(CodecPort::default()))
    }

    /// Whether the codec's clock set-up drives the TDM bus: FLL1 on (`0x171` bit 0), SYSCLK on
    /// (`0x101` bit 6), AIF1 the bit-clock master (`0x500` bit 5) and the frame master (`0x502`
    /// bit 1), as the CS47L35's register map names them.
    pub fn clocks_set(&self) -> bool {
        let r = |a: u32, bit: u32| self.regs.get(&a).is_some_and(|v| v & (1 << bit) != 0);
        r(0x171, 0) && r(0x101, 6) && r(0x500, 5) && r(0x502, 1)
    }

    /// Whether a frame is clocked now: always unless the strict model is on.
    pub fn clocks_run(&self) -> bool {
        !self.clocks_strict || self.clocks_set()
    }

    /// Queue ADC words (one frame = the receive half's slot count).
    pub fn inject(&mut self, words: &[u32]) {
        self.adc.extend(words);
    }

    fn dac_frame(&mut self, slots: &[u32]) {
        self.dac.extend_from_slice(slots);
        self.dac_slots = slots.len();
        self.dac_frames += 1;
    }

    fn adc_frame(&mut self, now_ns: u64, slots: &mut [u32]) {
        for (k, s) in slots.iter_mut().enumerate() {
            *s = match self.adc.pop_front() {
                Some(w) => w,
                None => self.adc_signal.as_ref().map_or(0, |g| g.word(now_ns, k)),
            };
        }
        self.adc_frames += 1;
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u32(self.adc.len() as u32)?;
        for &x in &self.adc {
            w.put_u32(x)?;
        }
        w.put_u64(self.dac_frames)?;
        w.put_u64(self.adc_frames)?;
        w.put_u32(self.regs.len() as u32)?;
        for (&k, &v) in &self.regs {
            w.put_u32(k)?;
            w.put_u32(v)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u32()?;
        self.adc.clear();
        for _ in 0..n {
            self.adc.push_back(r.get_u32()?);
        }
        self.dac_frames = r.get_u64()?;
        self.adc_frames = r.get_u64()?;
        let n = r.get_u32()?;
        self.regs.clear();
        for _ in 0..n {
            let k = r.get_u32()?;
            let v = r.get_u32()?;
            self.regs.insert(k, v);
        }
        Ok(())
    }
}

/// Construction parameters.
#[derive(Clone, Debug)]
pub struct SportConfig {
    /// `sport0` or `sport1`.
    pub name: String,
    /// The block's base.
    pub base: u32,
    /// The DMA channels of half A and half B.
    pub dma_a: u8,
    pub dma_b: u8,
    /// Whether this device is the master core's (its secondary line writes the link's
    /// master-to-slave frame).
    pub is_master: bool,
    /// The frame rate when this device owns the clock; `None` for the peer.
    pub frame_hz: Option<u32>,
    /// The other core's SPORT device, told of every frame by the clock owner.
    pub peer: Option<(CoreId, DeviceId)>,
    /// Whether this device snapshots the shared link (exactly one must).
    pub snapshot_link: bool,
    /// The GPIO pins (port, bit) of half A's and half B's frame syncs, as the board wires them
    /// (the board also makes this device a pin listener of each on its GPIO). `None`: not wired,
    /// the half's own sync always arrives. Both constructors leave them unwired.
    pub fs_pins: [Option<(u8, u8)>; 2],
}

impl SportConfig {
    /// SPORT0 on the slave, the clock owner at `frame_hz`.
    pub fn sport0_slave(frame_hz: u32, peer: Option<(CoreId, DeviceId)>) -> SportConfig {
        SportConfig {
            name: "sport0".into(),
            base: SPORT0_BASE,
            dma_a: 0,
            dma_b: 1,
            is_master: false,
            frame_hz: Some(frame_hz),
            peer,
            snapshot_link: true,
            fs_pins: [None, None],
        }
    }

    /// SPORT1 on the master, driven by the slave's frames.
    pub fn sport1_master() -> SportConfig {
        SportConfig {
            name: "sport1".into(),
            base: SPORT1_BASE,
            dma_a: 2,
            dma_b: 3,
            is_master: true,
            frame_hz: None,
            peer: None,
            snapshot_link: false,
            fs_pins: [None, None],
        }
    }
}

/// One SPORT block.
pub struct Sport {
    cfg: SportConfig,
    link: TdmLinkHandle,
    codec: Option<CodecPortHandle>,
    chans: [PacedChannel; 2],
    ctl: [u32; 2],
    mctl: [u32; 2],
    frame: u64,
    t0: u64,
    tick: Option<EventHandle>,
    /// Each wired frame-sync pin's `FER` bit as the GPIO last told it (reset: clear).
    fs_fer: [bool; 2],
    /// `process_frame`'s buffers, kept for their capacity (not state).
    buf: Vec<u8>,
    pri_w: Vec<u32>,
    sec_w: Vec<u32>,
}

impl Sport {
    /// A block over `link`, with its DMA channels on `dma`; `codec` is the primary line's
    /// far end (the slave's SPORT0).
    pub fn new(
        cfg: SportConfig,
        link: TdmLinkHandle,
        codec: Option<CodecPortHandle>,
        dma: DeviceId,
    ) -> Sport {
        Sport {
            chans: [
                PacedChannel::new(cfg.dma_a, dma),
                PacedChannel::new(cfg.dma_b, dma),
            ],
            cfg,
            link,
            codec,
            ctl: [0; 2],
            mctl: [0; 2],
            frame: 0,
            t0: 0,
            tick: None,
            fs_fer: [false; 2],
            buf: Vec::new(),
            pri_w: Vec::new(),
            sec_w: Vec::new(),
        }
    }

    /// Frames clocked (each half moved data in it unless held off).
    pub fn frames(&self) -> u64 {
        self.frame
    }

    /// Whether `half`'s frame sync reaches it this frame (Table 31-5): the sync of the half it
    /// takes it from (itself, or the other with `FSMUXSEL`) is internal, comes from an unwired
    /// pin, or comes from a wired pin whose `FER` bit is set.
    fn fs_arrives(&self, ctx: &DeviceCtx<'_>, half: usize) -> bool {
        if self.cfg.fs_pins == [None, None] {
            return true;
        }
        let ctl2 = ctx.backing_u32(self.cfg.base + HALF_B * half as u32 + CTL2);
        let src = if ctl2 & CTL2_FSMUXSEL != 0 {
            1 - half
        } else {
            half
        };
        self.ctl[src] & CTL_IFS != 0 || self.cfg.fs_pins[src].is_none() || self.fs_fer[src]
    }

    /// A half held off for a frame: no DMA word moves; the codec clocks the frame regardless
    /// (zeros into its DAC, its ADC frame unread) and the link carries nothing.
    fn hold_off(&mut self, now_ns: u64, half: usize, pri: bool, sec: bool, slots: usize) {
        let tx = self.ctl[half] & CTL_SPTRAN != 0;
        if pri {
            if let Some(c) = &self.codec {
                let mut pri_w = std::mem::take(&mut self.pri_w);
                pri_w.clear();
                pri_w.resize(slots, 0);
                if tx {
                    c.borrow_mut().dac_frame(&pri_w);
                } else {
                    c.borrow_mut().adc_frame(now_ns, &mut pri_w);
                }
                self.pri_w = pri_w;
            }
        }
        if sec {
            let mut l = self.link.borrow_mut();
            let v = if self.cfg.is_master == tx {
                &mut l.m2s
            } else {
                &mut l.s2m
            };
            v.clear();
        }
    }

    fn slots(&self, half: usize) -> usize {
        let m = self.mctl[half];
        if m & 1 != 0 {
            (((m >> 8) & 0x7f) + 1) as usize
        } else {
            1
        }
    }

    /// The slots of the window that the DMA stream carries: with `MCTL.MCPDE` (packing) only the
    /// ones `CS0` enables, else all of them (HRM "Multichannel (TDM) Mode", Table 31-29).
    fn carried(&self, ctx: &mut DeviceCtx<'_>, half: usize) -> u32 {
        let n = self.slots(half).min(32) as u32;
        let all = if n == 32 { u32::MAX } else { (1 << n) - 1 };
        if self.mctl[half] & 1 != 0 && self.mctl[half] & MCTL_MCPDE != 0 {
            ctx.backing_u32(self.cfg.base + HALF_B * half as u32 + CS0) & all
        } else {
            all
        }
    }

    fn schedule_tick(&mut self, ctx: &mut DeviceCtx<'_>) {
        if let Some(hz) = self.cfg.frame_hz {
            let due = self.t0
                + (u128::from(self.frame + 1) * 1_000_000_000 / u128::from(hz.max(1))) as u64;
            self.tick = Some(ctx.schedule_at(due, TOKEN_TICK));
        }
    }

    fn process_frame(&mut self, ctx: &mut DeviceCtx<'_>) {
        for half in 0..2 {
            let ctl = self.ctl[half];
            let pri = ctl & CTL_SPENPRI != 0;
            let sec = ctl & CTL_SPENSEC != 0;
            if !pri && !sec {
                continue;
            }
            let slots = self.slots(half);
            if !self.fs_arrives(ctx, half) {
                self.hold_off(ctx.now_ns(), half, pri, sec, slots);
                continue;
            }
            let lines = usize::from(pri) + usize::from(sec);
            let carried = self.carried(ctx, half);
            let on = |s: &usize| *s >= 32 || carried & (1 << s) != 0;
            let n = (0..slots).filter(on).count() * lines;
            let nth = |s: usize| (carried & ((1u64 << s.min(32)) - 1) as u32).count_ones() as usize;
            // The frame's buffers are kept from frame to frame: they hold nothing
            // between frames.
            let mut buf = std::mem::take(&mut self.buf);
            let mut pri_w = std::mem::take(&mut self.pri_w);
            buf.clear();
            if ctl & CTL_SPTRAN != 0 {
                self.chans[half].read_bytes(ctx, n * 4, &mut buf);
                buf.resize(n * 4, 0);
                let word = |k: usize| {
                    u32::from_le_bytes([buf[4 * k], buf[4 * k + 1], buf[4 * k + 2], buf[4 * k + 3]])
                };
                if pri {
                    if let Some(c) = &self.codec {
                        pri_w.clear();
                        pri_w.extend(
                            (0..slots).map(|s| if on(&s) { word(nth(s) * lines) } else { 0 }),
                        );
                        c.borrow_mut().dac_frame(&pri_w);
                    }
                }
                if sec {
                    let off = usize::from(pri);
                    let mut l = self.link.borrow_mut();
                    let l = &mut *l;
                    let v = if self.cfg.is_master {
                        l.frames_m2s += 1;
                        &mut l.m2s
                    } else {
                        l.frames_s2m += 1;
                        &mut l.s2m
                    };
                    v.clear();
                    v.extend((0..slots).map(|s| {
                        if on(&s) {
                            word(nth(s) * lines + off)
                        } else {
                            0
                        }
                    }));
                }
            } else {
                pri_w.clear();
                pri_w.resize(slots, 0);
                if pri {
                    if let Some(c) = &self.codec {
                        c.borrow_mut().adc_frame(ctx.now_ns(), &mut pri_w);
                    }
                }
                let mut sec_w = std::mem::take(&mut self.sec_w);
                sec_w.clear();
                if sec {
                    // the other side's last frame, consumed
                    let mut l = self.link.borrow_mut();
                    let v = if self.cfg.is_master {
                        &mut l.s2m
                    } else {
                        &mut l.m2s
                    };
                    sec_w.extend_from_slice(&v[..v.len().min(slots)]);
                    v.clear();
                    sec_w.resize(slots, 0);
                }
                for s in (0..slots).filter(on) {
                    if pri {
                        buf.extend_from_slice(&pri_w[s].to_le_bytes());
                    }
                    if sec {
                        buf.extend_from_slice(&sec_w[s].to_le_bytes());
                    }
                }
                self.chans[half].write(ctx, &buf);
                self.sec_w = sec_w;
            }
            self.buf = buf;
            self.pri_w = pri_w;
        }
        self.frame += 1;
    }
}

impl Device for Sport {
    fn name(&self) -> &str {
        &self.cfg.name
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(self.cfg.base, 0x100)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        if let Some(h) = self.tick.take() {
            ctx.cancel(h);
        }
        self.frame = 0;
        self.t0 = ctx.now_ns();
        self.schedule_tick(ctx);
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let off = addr - self.cfg.base;
        let half = usize::from(off >= HALF_B);
        match off & 0x7f {
            CTL => MmrRead::Value(u64::from(self.ctl[half])),
            MCTL => MmrRead::Value(u64::from(self.mctl[half])),
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let off = addr - self.cfg.base;
        let half = usize::from(off >= HALF_B);
        let v = value as u32;
        match off & 0x7f {
            CTL => {
                let was = self.ctl[half] & (CTL_SPENPRI | CTL_SPENSEC) != 0;
                self.ctl[half] = v & CTL_BITS;
                let now = v & (CTL_SPENPRI | CTL_SPENSEC) != 0;
                if was != now {
                    ctx.log_fmt(format_args!(
                        "{} {} {}",
                        self.cfg.name,
                        if half == 0 { "a" } else { "b" },
                        if now { "enabled" } else { "disabled" }
                    ));
                }
            }
            MCTL => self.mctl[half] = v & MCTL_BITS,
            _ => {}
        }
        MmrWrite::Backing
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        match token {
            TOKEN_TICK => {
                self.tick = None;
                // strict: no bit clock or frame sync from the codec, nothing moves on either core
                if self
                    .codec
                    .as_ref()
                    .is_some_and(|c| !c.borrow().clocks_run())
                {
                    self.frame += 1;
                    self.schedule_tick(ctx);
                    return;
                }
                self.process_frame(ctx);
                if let Some((core, dev)) = self.cfg.peer {
                    ctx.schedule_for(core, dev, 0, TOKEN_PEER_FRAME);
                }
                self.schedule_tick(ctx);
            }
            TOKEN_PEER_FRAME => self.process_frame(ctx),
            _ => {}
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        if let Some(p) = crate::gpio::decode_pin_token(token) {
            for (on, pin) in self.fs_fer.iter_mut().zip(self.cfg.fs_pins) {
                if let Some((port, bit)) = pin {
                    if port == p.port {
                        *on = p.fer & (1 << bit) != 0;
                    }
                }
            }
            return;
        }
        for c in self.chans.iter_mut() {
            if c.notify(ctx, token) {
                return;
            }
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"SPRT")?;
        for c in &self.chans {
            c.snapshot(w)?;
        }
        for v in self.ctl.iter().chain(self.mctl.iter()) {
            w.put_u32(*v)?;
        }
        w.put_u64(self.frame)?;
        w.put_u64(self.t0)?;
        w.put_u8(u8::from(self.tick.is_some()))?;
        if let Some(h) = &self.tick {
            h.write_to(w)?;
        }
        for &on in &self.fs_fer {
            w.put_u8(u8::from(on))?;
        }
        if self.cfg.snapshot_link {
            self.link.borrow().snapshot(w)?;
        }
        if let Some(c) = &self.codec {
            c.borrow().snapshot(w)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"SPRT", "sport")?;
        for c in self.chans.iter_mut() {
            c.restore(r)?;
        }
        for v in self.ctl.iter_mut().chain(self.mctl.iter_mut()) {
            *v = r.get_u32()?;
        }
        self.frame = r.get_u64()?;
        self.t0 = r.get_u64()?;
        self.tick = if r.get_u8()? != 0 {
            Some(EventHandle::read_from(r)?)
        } else {
            None
        };
        for on in self.fs_fer.iter_mut() {
            *on = r.get_u8()? != 0;
        }
        if self.cfg.snapshot_link {
            self.link.borrow_mut().restore(r)?;
        }
        if let Some(c) = &self.codec {
            c.borrow_mut().restore(r)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::{self, Dma, CFG, DSCPTR_NXT, STAT, STAT_IRQDONE, STAT_RUN, XCNT, XMOD, YMOD};
    use crate::gpio::{self, Gpio, PORT_A};
    use crate::sec::Sec;
    use crate::stream::YCNT;
    use crate::testutil::*;
    use cpu_api::Bus;

    const OUT: u32 = 0x1190_0000;
    const IN_A: u32 = 0x1190_2000;
    const IN_B: u32 = 0x1190_2c00;
    const D_TX: u32 = 0x11b0_07d0;
    const D_RX1: u32 = 0x11b0_07d8;
    const D_RX2: u32 = 0x11b0_07e0;

    /// The slave's `sport_init`: both halves of SPORT0 with the words it writes, the descriptors
    /// from the LDR's L1 scratch image, then the start of the routine at `0x8d4d30fc`.
    fn setup() -> (bus::SystemBus, Log, CodecPortHandle, TdmLinkHandle) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_sid(0, DMA0_SID);
        d.set_sid(1, DMA1_SID);
        d.set_paced(0, DeviceId(2));
        d.set_paced(1, DeviceId(2));
        let dma = add(&mut b, d);
        let codec = CodecPort::new();
        let link = TdmLink::new();
        let s = Sport::new(
            SportConfig::sport0_slave(DEFAULT_FRAME_HZ, None),
            link.clone(),
            Some(codec.clone()),
            dma,
        );
        add(&mut b, s);
        b.reset_devices();
        // descriptors {next, start}
        for (a, w) in [
            (D_TX, [D_TX, OUT]),
            (D_RX1, [D_RX2, IN_A]),
            (D_RX2, [D_RX1, IN_B]),
        ] {
            b.write(a, Width::B4, u64::from(w[0])).unwrap();
            b.write(a + 4, Width::B4, u64::from(w[1])).unwrap();
        }
        // half A: receive, 6 slots, both lines
        let a = SPORT0_BASE;
        w32(&mut b, a + CTL, 0x0008_11f0);
        w32(&mut b, a + CTL2, 0);
        w32(&mut b, a + 4, 0xff);
        w32(&mut b, a + MCTL, (5 << 8) | 0x11);
        w32(&mut b, a + CS0, 0x3f);
        w32(&mut b, dma::reg(0, DSCPTR_NXT), D_RX1);
        w32(&mut b, dma::reg(0, XCNT), 64 * 2 * 6);
        w32(&mut b, dma::reg(0, XMOD), 4);
        w32(&mut b, dma::reg(0, YCNT), 0);
        w32(&mut b, dma::reg(0, YMOD), 0);
        w32(&mut b, dma::reg(0, CFG), 0x0011_4226);
        // half B: transmit, 8 slots, both lines
        let bb = SPORT0_BASE + HALF_B;
        w32(&mut b, bb + CTL, 0x0208_11f0);
        w32(&mut b, bb + CTL2, 3);
        w32(&mut b, bb + 4, 0xff);
        w32(&mut b, bb + MCTL, (7 << 8) | 0x11);
        w32(&mut b, bb + CS0, 0xff);
        w32(&mut b, dma::reg(1, DSCPTR_NXT), D_TX);
        w32(&mut b, dma::reg(1, XCNT), 2 * 8);
        w32(&mut b, dma::reg(1, XMOD), 0x100);
        w32(&mut b, dma::reg(1, YCNT), 64);
        w32(
            &mut b,
            dma::reg(1, YMOD),
            4u32.wrapping_sub(0x100 * (2 * 8 - 1)),
        );
        w32(&mut b, dma::reg(1, CFG), 0x0421_4224);
        (b, log, codec, link)
    }

    fn start(b: &mut bus::SystemBus) {
        w32(b, dma::reg(0, CFG), 0x0011_4227);
        w32(b, dma::reg(1, CFG), 0x0421_4225);
        w32(
            b,
            SPORT0_BASE + CTL,
            0x0008_11f0 | CTL_SPENPRI | CTL_SPENSEC,
        );
        w32(
            b,
            SPORT0_BASE + HALF_B + CTL,
            0x0208_11f0 | CTL_SPENPRI | CTL_SPENSEC,
        );
    }

    /// One guest second is 44100 frames (the OS's rate, [`DEFAULT_FRAME_HZ`]): the codec's DAC
    /// has taken 44099 frames just before 1 s and 44100 at it.
    #[test]
    fn one_second_is_44100_frames() {
        let (mut b, _log, codec, _link) = setup();
        start(&mut b);
        run_events(&mut b, 999_999_999);
        assert_eq!(codec.borrow().dac_frames, 44_099);
        run_events(&mut b, 1_000_000_000);
        assert_eq!(codec.borrow().dac_frames, 44_100);
    }

    /// The OP-1 Field's shape: both halves 8 slots long with `MCPDE`, the receive one with 6 of
    /// them enabled, so its DMA stream has 6 words a frame; the transmit list in 8-byte
    /// elements, two slots each, 4 of them a frame. Both blocks are 64 frames, no sample is
    /// left out, and the slots that are not enabled reach memory in neither place.
    #[test]
    fn packed_slots_and_wide_elements_keep_the_frame_rate() {
        let (mut b, log, codec, _link) = setup();
        let (a, bb) = (SPORT0_BASE, SPORT0_BASE + HALF_B);
        for h in [a, bb] {
            w32(&mut b, h + MCTL, (7 << 8) | 0x15);
        }
        w32(&mut b, a + CS0, 0x3f);
        w32(&mut b, bb + CS0, 0xff);
        w32(&mut b, dma::reg(0, XCNT), 64 * 6);
        w32(&mut b, dma::reg(1, XCNT), 4);
        w32(&mut b, dma::reg(1, XMOD), 0x200);
        w32(&mut b, dma::reg(1, YCNT), 64);
        w32(&mut b, dma::reg(1, YMOD), 8u32.wrapping_sub(0x200 * 3));
        w32(&mut b, dma::reg(1, CFG), 0x04a1_4324);
        // slots 2p and 2p + 1 of frame r next to each other at 0x200 p + 8 r
        for (p, r, k) in (0..4).flat_map(|p| (0..64).flat_map(move |r| [(p, r, 0), (p, r, 1)])) {
            let v = ((2 * p + k) << 8) | r;
            b.write(OUT + 0x200 * p + 8 * r + 4 * k, Width::B4, u64::from(v))
                .unwrap();
        }
        let adc: Vec<u32> = (0..64 * 8).map(|i| 0xa000 + i).collect();
        codec.borrow_mut().inject(&adc);
        w32(&mut b, dma::reg(0, CFG), 0x0011_4227);
        w32(&mut b, dma::reg(1, CFG), 0x04a1_4325);
        w32(&mut b, a + CTL, 0x0008_11f0 | CTL_SPENPRI);
        w32(&mut b, bb + CTL, 0x0208_11f0 | CTL_SPENPRI);
        let _ = model_lines(&log);
        let frame_at = |k: u64| k * 1_000_000_000 / u64::from(DEFAULT_FRAME_HZ);
        run_events(&mut b, frame_at(63));
        assert_eq!(model_lines(&log), Vec::<String>::new(), "neither block yet");
        run_events(&mut b, frame_at(64));
        let done = model_lines(&log);
        for d in ["dma0 done", "dma1 done"] {
            assert!(done.iter().any(|l| l == d), "{d} at 64 frames: {done:?}");
        }
        let c = codec.borrow();
        for (r, s) in (0..64u32).flat_map(|r| (0..8u32).map(move |s| (r, s))) {
            assert_eq!(
                c.dac[(r * 8 + s) as usize],
                (s << 8) | r,
                "frame {r} slot {s}"
            );
        }
        drop(c);
        for (r, s) in (0..64u32).flat_map(|r| (0..6u32).map(move |s| (r, s))) {
            let got = b.read(IN_A + 4 * (r * 6 + s), Width::B4).unwrap() as u32;
            assert_eq!(got, 0xa000 + r * 8 + s, "frame {r} slot {s}");
        }
    }

    /// A block of 64 frames: the transmit buffer (channel c's 64 samples contiguous at
    /// `OUT + 0x100 c`) reaches the codec's DAC as 8-slot frames (the primary words) and the
    /// link as the secondary ones; the receive buffer gets the injected ADC words interleaved
    /// with the link's (empty) frames; one interrupt per block on each channel, at the block's
    /// time; the receive side ping-pongs between its two buffers.
    #[test]
    fn block_to_the_codec_and_back_at_the_frame_rate() {
        let (mut b, log, codec, link) = setup();
        for c in 0..16u32 {
            for r in 0..64u32 {
                b.write(OUT + 0x100 * c + 4 * r, Width::B4, u64::from((c << 8) | r))
                    .unwrap();
            }
        }
        codec
            .borrow_mut()
            .inject(&(0..64 * 6).map(|i| 0xa000 + i).collect::<Vec<u32>>());
        start(&mut b);
        assert_eq!(
            model_lines(&log),
            [
                "dma0 start 114227",
                "dma0 w11902000+c00",
                "dma1 start 4214225",
                "dma1 r11900000+1000",
                "sport0 a enabled",
                "sport0 b enabled"
            ]
        );
        // 63 frames: no interrupt yet
        let frame_at = |k: u64| k * 1_000_000_000 / u64::from(DEFAULT_FRAME_HZ);
        run_events(&mut b, frame_at(63));
        assert_eq!(codec.borrow().dac_frames, 63);
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // the 64th completes the block on both channels
        run_events(&mut b, frame_at(64));
        assert_eq!(
            model_lines(&log),
            [
                "dma0 w11902c00+c00",
                "dma1 r11900000+1000",
                "dma0 done",
                "sec raise 1d (masked)",
                "dma1 done",
                "sec raise 1f (masked)"
            ],
            "both halves' units end in the same frame; the DMA model is told after the frame; \
             notifications are delivered depth first (each completion's raise before the next \
             completion, the bus's call-nesting order)"
        );
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN | STAT_IRQDONE);
        w32(&mut b, dma::reg(1, STAT), 1);
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN);
        let c = codec.borrow();
        assert_eq!(c.dac.len(), 64 * 8);
        assert_eq!(c.dac_slots, 8);
        // frame r, slot s = channel 2s (the primary word of slot s), sample r
        for r in 0..64u32 {
            for s in 0..8u32 {
                assert_eq!(c.dac[(r * 8 + s) as usize], ((2 * s) << 8) | r);
            }
        }
        // the secondary words (channels 2s + 1) went to the link; the last frame is there
        let l = link.borrow();
        assert_eq!(l.frames_s2m, 64);
        assert_eq!(
            l.s2m,
            (0..8u32)
                .map(|s| ((2 * s + 1) << 8) | 63)
                .collect::<Vec<_>>()
        );
        // the receive buffer: frame r, slot s: primary = injected, secondary = 0
        for r in 0..64u32 {
            for s in 0..6u32 {
                let at = IN_A + (r * 12 + 2 * s) * 4;
                assert_eq!(
                    b.read(at, Width::B4).unwrap() as u32,
                    0xa000 + r * 6 + s,
                    "frame {r} slot {s}"
                );
                assert_eq!(b.read(at + 4, Width::B4).unwrap(), 0);
            }
        }
        assert_eq!(r32(&mut b, dma::reg(0, dma::ADDR_CUR)), IN_B);
        // the words of a frame arrive at its time, not before
        assert_eq!(c.adc_frames, 64);
        drop(c);
        drop(l);
        // stop: the halves disabled, the DMA stopped
        w32(&mut b, SPORT0_BASE + CTL, 0);
        w32(&mut b, SPORT0_BASE + HALF_B + CTL, 0);
        w32(&mut b, dma::reg(0, CFG), 0);
        w32(&mut b, dma::reg(1, CFG), 0);
        run_events(&mut b, frame_at(70));
        assert_eq!(
            model_lines(&log),
            ["sport0 a disabled", "sport0 b disabled"]
        );
        assert_eq!(codec.borrow().dac_frames, 64);
    }

    #[test]
    fn frame_times_are_exact() {
        let (mut b, _log, _codec, _link) = setup();
        let mut times = Vec::new();
        for _ in 0..5 {
            let due = b.timeline().peek_due().unwrap();
            times.push(due);
            run_events(&mut b, due);
        }
        // floor(k × 10^9 / 44100): 22675.7, 45351.5, 68027.2, 90702.9, 113378.7
        assert_eq!(times, [22675, 45351, 68027, 90702, 113378]);
    }

    /// [`setup`] with half A's frame sync wired to PA12 and a GPIO (device 3) telling the SPORT
    /// of the pin, PA12 given to its peripheral (`PORT_FER_SET`).
    fn setup_pinned(ctl2_b: u32) -> (bus::SystemBus, Log, CodecPortHandle) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        d.set_sid(0, DMA0_SID);
        d.set_sid(1, DMA1_SID);
        d.set_paced(0, DeviceId(2));
        d.set_paced(1, DeviceId(2));
        let dma = add(&mut b, d);
        let codec = CodecPort::new();
        let cfg = SportConfig {
            fs_pins: [Some(SPT0_AFS_PIN), None],
            ..SportConfig::sport0_slave(DEFAULT_FRAME_HZ, None)
        };
        add(
            &mut b,
            Sport::new(cfg, TdmLink::new(), Some(codec.clone()), dma),
        );
        let mut g = Gpio::new([0; 3]);
        g.add_pin_listener(PORT_A, 1 << 12, DeviceId(2));
        add(&mut b, g);
        b.reset_devices();
        for (a, w) in [
            (D_TX, [D_TX, OUT]),
            (D_RX1, [D_RX2, IN_A]),
            (D_RX2, [D_RX1, IN_B]),
        ] {
            b.write(a, Width::B4, u64::from(w[0])).unwrap();
            b.write(a + 4, Width::B4, u64::from(w[1])).unwrap();
        }
        let a = SPORT0_BASE;
        w32(&mut b, a + CTL, 0x0008_11f0);
        w32(&mut b, a + CTL2, 0);
        w32(&mut b, a + MCTL, (5 << 8) | 0x11);
        w32(&mut b, dma::reg(0, DSCPTR_NXT), D_RX1);
        w32(&mut b, dma::reg(0, XCNT), 64 * 2 * 6);
        w32(&mut b, dma::reg(0, XMOD), 4);
        w32(&mut b, dma::reg(0, CFG), 0x0011_4226);
        let bb = SPORT0_BASE + HALF_B;
        w32(&mut b, bb + CTL, 0x0208_11f0);
        w32(&mut b, bb + CTL2, ctl2_b);
        w32(&mut b, bb + MCTL, (7 << 8) | 0x11);
        w32(&mut b, dma::reg(1, DSCPTR_NXT), D_TX);
        w32(&mut b, dma::reg(1, XCNT), 2 * 8);
        w32(&mut b, dma::reg(1, XMOD), 0x100);
        w32(&mut b, dma::reg(1, YCNT), 64);
        w32(
            &mut b,
            dma::reg(1, YMOD),
            4u32.wrapping_sub(0x100 * (2 * 8 - 1)),
        );
        w32(&mut b, dma::reg(1, CFG), 0x0421_4224);
        // the transmit buffer: channel c, row r = (c << 8) | r
        for c in 0..16u32 {
            for r in 0..64u32 {
                w32(&mut b, OUT + 0x100 * c + 4 * r, (c << 8) | r);
            }
        }
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_SET), 1 << 12);
        (b, log, codec)
    }

    const FRAME: fn(u64) -> u64 = |k| k * 1_000_000_000 / u64::from(DEFAULT_FRAME_HZ);

    /// HRM SPORT "Multiplexer Logic" (Table 31-5, combination 7) and PORT "Port Multiplexing
    /// Control": with `CTL2_B.FSMUXSEL` set both halves take `SPT0_AFS`; while PA12's `FER` bit is
    /// clear the pin is a GPIO and no frame sync reaches the SPORT, so neither half moves a word
    /// in the frames whose start falls then. The codec clocks those frames regardless (zeros into
    /// its DAC); once PA12 is the SPORT's again each half goes on from where it stopped, its
    /// block ending as many frames later as were held off.
    #[test]
    fn frames_are_held_off_while_the_frame_sync_pin_is_a_gpio() {
        let (mut b, log, codec) = setup_pinned(3);
        start(&mut b);
        run_events(&mut b, FRAME(10));
        assert_eq!(r32(&mut b, dma::reg(0, dma::ADDR_CUR)), IN_A + 10 * 12 * 4);
        model_lines(&log);
        // the hold-off: PA12 a GPIO across the starts of frames 10, 11 and 12 (from 0)
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_CLR), 1 << 12);
        run_events(&mut b, FRAME(13) + 1);
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_SET), 1 << 12);
        assert_eq!(codec.borrow().dac_frames, 13, "the codec's clock runs on");
        assert_eq!(
            r32(&mut b, dma::reg(0, dma::ADDR_CUR)),
            IN_A + 10 * 12 * 4,
            "nothing received while held off"
        );
        // 64 frames moved end the block: three frames later than without the hold-off
        run_events(&mut b, FRAME(66));
        assert_eq!(model_lines(&log), Vec::<String>::new());
        run_events(&mut b, FRAME(67));
        assert_eq!(
            model_lines(&log),
            [
                "dma0 w11902c00+c00",
                "dma1 r11900000+1000",
                "dma0 done",
                "sec raise 1d (masked)",
                "dma1 done",
                "sec raise 1f (masked)"
            ]
        );
        let c = codec.borrow();
        let slot0 = |f: usize| c.dac[f * 8];
        assert_eq!(slot0(9), 9, "row 9 in frame 9");
        for f in 10..13 {
            assert_eq!(&c.dac[f * 8..f * 8 + 8], &[0; 8], "frame {f}: zeros");
        }
        assert_eq!(
            slot0(13),
            10,
            "row 10 goes out in frame 13, where it stopped"
        );
        assert_eq!(slot0(66), 63);
    }

    /// Table 31-5, combination 1 (no `FSMUXSEL`): half B takes its own frame sync, whose pin the
    /// board did not wire, so only half A is held off; a half that makes its own sync (`IFS`) is
    /// not held off by its pin.
    #[test]
    fn only_the_halves_on_the_pin_are_held_off() {
        let (mut b, _log, codec) = setup_pinned(0);
        start(&mut b);
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_CLR), 1 << 12);
        run_events(&mut b, FRAME(5));
        assert_eq!(r32(&mut b, dma::reg(0, dma::ADDR_CUR)), IN_A);
        assert_eq!(codec.borrow().dac[4 * 8], 4, "half B transmits");
        // half A's sync made inside: the pin does not matter
        w32(
            &mut b,
            SPORT0_BASE + CTL,
            0x0008_11f0 | CTL_IFS | CTL_SPENPRI | CTL_SPENSEC,
        );
        run_events(&mut b, FRAME(7));
        assert_eq!(r32(&mut b, dma::reg(0, dma::ADDR_CUR)), IN_A + 2 * 12 * 4);
    }

    /// HRM Table 31-23: `CTL` bits 31:26 (DXSPRI, DERRPRI, DXSSEC, DERRSEC) are read-only
    /// status, so a write does not set them; the control bits below read back as written.
    #[test]
    fn ctl_status_bits_are_read_only() {
        let (mut b, _log, _codec, _link) = setup();
        let ctl = SPORT0_BASE + CTL;
        b.write(ctl, Width::B4, 0xfc00_0110).unwrap();
        assert_eq!(b.read(ctl, Width::B4).unwrap(), 0x110);
    }

    /// What `CTL` and `MCTL` keep of a write of ones (the enables left clear), as a unit's
    /// SPORT0 kept them in mask tier 2: the R/W fields of Tables 31-23 and 31-29, in both halves.
    #[test]
    fn ctl_and_mctl_keep_what_a_unit_keeps() {
        let (mut b, _log, _codec, _link) = setup();
        for half in [0, HALF_B] {
            let base = SPORT0_BASE + half;
            w32(&mut b, base + CTL, 0xfcff_bbfe);
            assert_eq!(r32(&mut b, base + CTL), 0x003f_bbfe);
            w32(&mut b, base + MCTL, 0xffff_fffe);
            assert_eq!(r32(&mut b, base + MCTL), 0x03ff_7ff4);
            w32(&mut b, base + MCTL, 0);
            assert_eq!(r32(&mut b, base + MCTL), 0);
        }
    }

    /// A signal at the TDM rate gives each TDM frame, at its time in whole ns, the next of its
    /// frames: none twice, none left out, from any start that is a whole number of frames.
    #[test]
    fn an_adc_signal_at_the_frame_rate_keeps_every_frame() {
        let hz = u64::from(DEFAULT_FRAME_HZ);
        for start_s in [0, 8] {
            let g = AdcSignal {
                at_ns: start_s * 1_000_000_000,
                rate: DEFAULT_FRAME_HZ,
                channels: 1,
                words: (0..DEFAULT_FRAME_HZ).collect(),
            };
            for k in 0..hz {
                let now = (start_s * hz + k) * 1_000_000_000 / hz;
                assert_eq!(u64::from(g.word(now, 0)), k, "start {start_s} s");
            }
        }
    }

    /// An ADC signal: before its time the slots read 0; from it each frame takes the signal's
    /// frame for its time, slot `s` channel `s % channels`; injected words go first.
    #[test]
    fn adc_signal_by_time() {
        let (mut b, _log, codec, _link) = setup();
        let frame_at = |k: u64| k * 1_000_000_000 / u64::from(DEFAULT_FRAME_HZ);
        codec.borrow_mut().adc_signal = Some(AdcSignal {
            // a microsecond before the third frame's time, well inside the frame period
            at_ns: frame_at(3) - 1_000,
            rate: DEFAULT_FRAME_HZ,
            channels: 2,
            words: (0..20u32).map(|i| (i + 1) << 16).collect(),
        });
        codec.borrow_mut().inject(&[7; 6]);
        start(&mut b);
        run_events(&mut b, frame_at(64));
        // row r of the buffer is the frame at frame_at(r + 1): row 0 the injected words, row 1
        // before the signal, row r >= 2 its frame r - 2
        let word = |b: &mut bus::SystemBus, r: u32, s: u32| {
            b.read(IN_A + (r * 12 + 2 * s) * 4, Width::B4).unwrap() as u32
        };
        assert_eq!(word(&mut b, 0, 3), 7, "the queue first");
        assert_eq!(word(&mut b, 1, 0), 0, "before the signal's time");
        for r in 2..12u32 {
            for s in 0..6u32 {
                let i = (r - 2) * 2 + s % 2;
                assert_eq!(word(&mut b, r, s), (i + 1) << 16, "frame {r} slot {s}");
            }
        }
        assert_eq!(word(&mut b, 12, 0), 0, "after its last frame");
    }
}
