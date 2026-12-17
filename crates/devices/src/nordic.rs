//! The Nordic BLE chip as a serial peer on the master's UART1: the greeting with the backplane
//! revision, BLE-MIDI in both directions, and (for waffle-boot) the info exchange, DFU entry and
//! exit and the DFU transfer, with a behaviour chosen in the board file.
//!
//! A [`DmaEndpoint`] on UART1's TX channel (DMA12), replies into UART1's RX ring (DMA13), like
//! [`crate::psoc::PsocPeer`] (HRM, the UART/DMA-facing part, reviewed: DMA12/DMA13 are
//! UART1_TXDMA/UART1_RXDMA, Table 19-7, p. 756; the UART's DMA bus is 8 bits wide, §UART,
//! p. 1038, or 32 by Table 19-3, pp. 753–754, and 1-byte `PSIZE` suits either; the peer reads and writes no UART register itself). Protocol, from the OS's
//! `command_handler_ble.cpp` (`// observed:` throughout, with the bootloader's host commands):
//!
//! - **Greeting.** The Nordic speaks first: `0x05 {flag, revision}` on route `0x31` (Nordic
//!   node 3 to the Blackfin). `ble_on_greeting` 8d5ae5c8 logs "got backplane revision" from
//!   payload byte 1 and stores it as the board revision; flag `0xaa` makes the OS reset its
//!   BLE state and answer `0x06 {0x40}`, flag `0xbb` makes it answer `0x0d {0x18}`. This peer
//!   sends it once, when the Blackfin first transmits on the link (the OS opens it with
//!   `0x09`, at `0x8d5adf48`), and again for a scripted `ble greet`. Sending it on every `0x09`
//!   would loop: the OS's reset path sends `0x09` again.
//! - `0x01` ping is answered `0x02`; a `0x05` from the Blackfin with the Nordic's greeting.
//! - **BLE-MIDI out**: `0x22 {connection, ts_hi | 0x80, ts_lo | 0x80, midi...}` and `0x23` for
//!   a SysEx (`ble_send_message` 8d5af1cc) go to the [`BleMidiSink`].
//! - **BLE-MIDI in** (the script): `0xa7 {connection, 1, address[7]}` connects a central
//!   (`ble_on_connected`; without it `ble_midi_receive` drops the data, "received ble midi
//!   without a connection"), then `0x22`/`0x23` with the 13-bit millisecond timestamp encoded as
//!   `ble_send_message` encodes it; `0xa8 {connection}` disconnects.
//!
//! **Info and DFU** ([`Behaviour`], `[nordic]` in the board file, `docs/board.md` "The Nordic").
//! The interface is waffle-boot's (its spec S-08, an interface description); where the TE firmware
//! speaks the same frames it is cited `// observed:` (the bootloader's host commands: `0x09`
//! info, a `key:value` text joined by `;` with a `mode` entry, reply `0x0a`; `0x0d` firmware: 2
//! begin, 3 chunk, 5 finish, `0x18` reboot to the OS, `0xee` reboot into a bootloader mode, reply
//! `0x0e`; `0x0e {0x92}` a progress/busy status). A request's reply goes back on the request's
//! route with its nibbles swapped ([`crate::teserial::swap`]): a request from reply slot `8 + n`
//! (route `0x83`, `0x93`, `0xa3`, `0xb3`) is answered on `0x38` … `0x3b`, which is what completes
//! it on the master.
//!
//! - [`Behaviour::Silent`], the default, is the peer without the info exchange and DFU, byte for
//!   byte: `0x09` gets no reply, a `0x0d` is recorded in [`SinkState::last_dfu`] and nothing else,
//!   and the snapshot is the same.
//! - The other behaviours keep a mode, `application` at power-on. `0x09` is answered `0x0a`
//!   with `mode:<mode>;sw_version:<v>;bl_version:<v>;boot_slot:<s>` (values from the board
//!   file). `0x0d {0xee}` (enter) restarts the peer into `bootloader` after
//!   [`DfuConfig::enter_ns`]; `0x0d {0x18}` (exit) restarts it into `application` after
//!   [`DfuConfig::exit_ns`]. While it restarts it answers neither `0x09` nor a DFU request (a
//!   restarting chip is off the link). After an enter, the first `0x09` that reports
//!   `bootloader` is followed [`GREET_AFTER_NS`] later by the greeting `0x05 {flag, revision}`
//!   on route `0x31`. An exit sends no greeting. An enter while already in (or entering) DFU,
//!   and an exit while not, change nothing.
//! - In `bootloader` mode each DFU request `0x0d {c, …}` (`c` = 2 prepare, 3 chunk, 5 perform)
//!   is answered `0x0e {0x54}` ("T") in its reply slot. Out of DFU, or while restarting, none
//!   is answered. `refuse-dfu` never enters DFU; `no-greeting` enters and never greets;
//!   `fail-transfer N` answers the N-th DFU request of the power-on (counting from 1, every
//!   prepare, chunk and perform received) with `0x0e {0x46, FAIL_TEXT}`; `busy` answers the
//!   first prepare `0x0e {0x92}` and sends `0x0e {0x54}` as a plain message (route `0x31`)
//!   [`BUSY_NS`] later.
//!
//! `[nordic] reply_ms` ([`DfuConfig::reply_ns`], default 0) delays every reply to a request by
//! that much more: a Nordic's answer latency, for a scenario that needs a late answer.
//!
//! Every time here is the request's guest time plus a delay, so it is on the board's timeline
//! and deterministic: the restart is a guest time compared at the next frame (no event of its
//! own), and the delayed frames are [`Reply`]s with a longer delay, which the DMA model
//! schedules and snapshots with its pending replies. The observation ([`SinkState::dfu_log`],
//! [`SinkState::images`]: `nordic.log` and `nordic_dfu_<k>.bin` of a headless run) is an output
//! and never read back.

use crate::dma::{DmaEndpoint, Reply};
use crate::script::{Input, Target, SCRIPT_ROUTE};
use crate::teserial::{from_node, swap, Frame, Framer};
use crate::uart::{rx_dma, DEFAULT_DELAY_CYCLES};
use crate::util::DEFAULT_CCLK_HZ;
use bus::clock::ns_to_cycles_ceil;
use bus::DeviceCtx;
use cpu_api::snap::{SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// The Nordic's node number (`// observed:` the bootloader routes destination 3 to the Nordic,
/// observed in the host-command routing).
pub const NODE: u8 = 3;
/// The greeting flag that makes the OS reset its BLE state and accept.
pub const GREET_RESET: u8 = 0xaa;
/// Messages the sink keeps before it drops the oldest.
pub const SINK_CAP: usize = 4096;
/// The info request's id and its reply's.
pub const ID_INFO: u8 = 0x09;
/// The info reply's id.
pub const ID_INFO_REPLY: u8 = 0x0a;
/// The DFU command/request id.
pub const ID_DFU: u8 = 0x0d;
/// The DFU reply's id.
pub const ID_DFU_REPLY: u8 = 0x0e;
/// DFU command byte: enter DFU (a message).
pub const DFU_ENTER: u8 = 0xee;
/// DFU command byte: leave DFU (a message).
pub const DFU_EXIT: u8 = 0x18;
/// DFU command byte: prepare (a request).
pub const DFU_PREPARE: u8 = 0x02;
/// DFU command byte: a chunk (a request).
pub const DFU_CHUNK: u8 = 0x03;
/// DFU command byte: perform (a request).
pub const DFU_PERFORM: u8 = 0x05;
/// A DFU reply's status byte: success ("T").
pub const DFU_OK: u8 = 0x54;
/// A DFU reply's status byte: failure ("F"), followed by text.
pub const DFU_FAIL: u8 = 0x46;
/// A DFU reply's status byte: busy.
pub const DFU_BUSY: u8 = 0x92;
/// The text after [`DFU_FAIL`] in a `fail-transfer` reply.
pub const FAIL_TEXT: &[u8] = b"emu-xy fail-transfer";
/// `[nordic] enter_ms`'s default: the restart into DFU.
pub const DEFAULT_ENTER_MS: u64 = 400;
/// `[nordic] exit_ms`'s default: the restart out of DFU.
pub const DEFAULT_EXIT_MS: u64 = 300;
/// The greeting after the first query that reported DFU follows that reply by this much.
pub const GREET_AFTER_NS: u64 = 20_000_000;
/// `busy`: the plain `0x0e {0x54}` follows the busy reply by this much.
pub const BUSY_NS: u64 = 1_000_000_000;
/// The largest frame payload (observed in the host-command wire format).
pub const MAX_PAYLOAD: usize = 249;

/// What the peer does with the info exchange and DFU (`[nordic] behaviour`; module doc).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Behaviour {
    /// No info reply and no DFU: the plain application peer.
    #[default]
    Silent,
    /// Info, DFU entry and exit, and the transfer.
    Answer,
    /// Info, but `0x0d {0xee}` leaves it in `application`.
    RefuseDfu,
    /// Enters DFU but never greets after it.
    NoGreeting,
    /// As `answer`, but the N-th DFU request (from 1) is answered `0x0e {0x46, text}`.
    FailTransfer(u32),
    /// As `answer`, but the first prepare is answered busy, and `T` follows as a message.
    Busy,
}

impl Behaviour {
    /// `silent`, `answer`, `refuse-dfu`, `no-greeting`, `fail-transfer N` (N ≥ 1), `busy`.
    pub fn parse(s: &str) -> Result<Behaviour, String> {
        let w: Vec<&str> = s.split_whitespace().collect();
        Ok(match w.as_slice() {
            ["silent"] => Behaviour::Silent,
            ["answer"] => Behaviour::Answer,
            ["refuse-dfu"] => Behaviour::RefuseDfu,
            ["no-greeting"] => Behaviour::NoGreeting,
            ["busy"] => Behaviour::Busy,
            ["fail-transfer", n] => match n.parse::<u32>() {
                Ok(n) if n >= 1 => Behaviour::FailTransfer(n),
                _ => return Err(format!("fail-transfer `{n}`: a request number from 1")),
            },
            _ => {
                return Err(format!(
                    "unknown Nordic behaviour `{s}` (silent, answer, refuse-dfu, no-greeting, \
                     fail-transfer N, busy)"
                ))
            }
        })
    }

    /// The text [`Behaviour::parse`] reads.
    pub fn name(self) -> String {
        match self {
            Behaviour::Silent => "silent".into(),
            Behaviour::Answer => "answer".into(),
            Behaviour::RefuseDfu => "refuse-dfu".into(),
            Behaviour::NoGreeting => "no-greeting".into(),
            Behaviour::FailTransfer(n) => format!("fail-transfer {n}"),
            Behaviour::Busy => "busy".into(),
        }
    }
}

/// The peer's mode, as its info reply reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The application.
    Application,
    /// DFU.
    Bootloader,
}

impl Mode {
    /// The `mode` entry's value.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Application => "application",
            Mode::Bootloader => "bootloader",
        }
    }

    fn code(self) -> u8 {
        match self {
            Mode::Application => 0,
            Mode::Bootloader => 1,
        }
    }

    fn from_code(c: u8) -> Mode {
        if c == 1 {
            Mode::Bootloader
        } else {
            Mode::Application
        }
    }
}

/// The info and DFU part of the configuration (`[nordic]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DfuConfig {
    /// `behaviour`.
    pub behaviour: Behaviour,
    /// `sw_version`: the info reply's `sw_version` value.
    pub sw_version: String,
    /// `bl_version`: its `bl_version` value.
    pub bl_version: String,
    /// `boot_slot`: its `boot_slot` value (text, so a scenario can give one that is not a slot).
    pub boot_slot: String,
    /// `enter_ms`, in ns: from `0x0d {0xee}` to `mode:bootloader`.
    pub enter_ns: u64,
    /// `exit_ms`, in ns: from `0x0d {0x18}` to `mode:application`.
    pub exit_ns: u64,
    /// `reply_ms`, in ns: added to every reply to a request (info and DFU), on top of the
    /// peers' reply delay; 0 by default. The greeting after DFU and `busy`'s `T` keep their
    /// spacing from the reply they follow.
    pub reply_ns: u64,
}

impl Default for DfuConfig {
    fn default() -> Self {
        DfuConfig {
            behaviour: Behaviour::Silent,
            sw_version: "0.0.0".into(),
            bl_version: "0.0.0".into(),
            boot_slot: "0".into(),
            enter_ns: DEFAULT_ENTER_MS * 1_000_000,
            exit_ns: DEFAULT_EXIT_MS * 1_000_000,
            reply_ns: 0,
        }
    }
}

impl DfuConfig {
    /// The info reply's payload in `mode`.
    pub fn info(&self, mode: Mode) -> Vec<u8> {
        format!(
            "mode:{};sw_version:{};bl_version:{};boot_slot:{}",
            mode.name(),
            self.sw_version,
            self.bl_version,
            self.boot_slot
        )
        .into_bytes()
    }

    /// Check that the info reply fits one frame in either mode, and that the values hold no
    /// `;` (which would end the entry).
    pub fn check(&self) -> Result<(), String> {
        for (k, v) in [
            ("sw_version", &self.sw_version),
            ("bl_version", &self.bl_version),
            ("boot_slot", &self.boot_slot),
        ] {
            if v.contains(';') || !v.is_ascii() {
                return Err(format!("[nordic] {k}: ASCII text without `;`"));
            }
        }
        let n = self.info(Mode::Application).len();
        if n > MAX_PAYLOAD {
            return Err(format!(
                "[nordic] the info reply would be {n} bytes, more than a frame's {MAX_PAYLOAD}"
            ));
        }
        Ok(())
    }
}

/// One BLE-MIDI message the Blackfin sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleMidiOut {
    /// When it was sent, ns.
    pub at_ns: u64,
    /// The connection index.
    pub port: u8,
    /// The 13-bit timestamp the OS put on it, ms.
    pub ts_ms: u16,
    /// The MIDI bytes (for a SysEx, the OS's layout as sent).
    pub bytes: Vec<u8>,
    /// It came as `0x23` (SysEx).
    pub sysex: bool,
}

/// The front end's handle on BLE-MIDI out and the link's state. An output only.
#[derive(Clone, Debug, Default)]
pub struct BleMidiSink(Rc<RefCell<SinkState>>);

/// What the sink holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SinkState {
    /// Messages not yet taken.
    pub midi: VecDeque<BleMidiOut>,
    /// The OS answered the greeting with `0x06 {0x40}`.
    pub accepted: bool,
    /// The last `0x0d` payload from the OS (`{0x18}` leaves DFU).
    pub last_dfu: Vec<u8>,
    /// The DFU summary (`nordic.log`): `<ns> <event>` lines, written by every behaviour but
    /// `silent` (`docs/cli.md` "Outputs").
    pub dfu_log: Vec<String>,
    /// The chunk data of each transfer, in order (one entry per prepare; the header chunk
    /// first): `nordic_dfu_<k>.bin` for entry `k - 1`.
    pub images: Vec<Vec<u8>>,
}

impl BleMidiSink {
    /// Take every message so far.
    pub fn take(&self) -> Vec<BleMidiOut> {
        self.0.borrow_mut().midi.drain(..).collect()
    }

    /// A copy of the state.
    pub fn get(&self) -> SinkState {
        self.0.borrow().clone()
    }

    /// Read the state without copying it.
    pub fn with<T>(&self, f: impl FnOnce(&SinkState) -> T) -> T {
        f(&self.0.borrow())
    }

    fn note(&self, ns: u64, what: std::fmt::Arguments<'_>) {
        self.0.borrow_mut().dfu_log.push(format!("{ns} {what}"));
    }
}

/// The Nordic's configuration.
#[derive(Clone, Debug)]
pub struct NordicConfig {
    /// The backplane revision the greeting reports.
    pub revision: u8,
    /// The greeting's flag.
    pub flag: u8,
    /// Greet when the Blackfin first transmits.
    pub greet_on_contact: bool,
    /// Info and DFU (`[nordic]`; the default is [`Behaviour::Silent`]).
    pub dfu: DfuConfig,
    /// Reply delay, core cycles.
    pub delay_cycles: u64,
    /// The core clock the reply delays count in (for the delays given in ns).
    pub cclk_hz: u64,
    /// The address bytes a scripted connection reports.
    pub central_addr: [u8; 7],
    /// Candidate CRC-8 table addresses.
    pub crc_table_addrs: Vec<u32>,
    /// The CRC's input whitening ([`crate::teserial::Framer::set_whiten`]; 0: none).
    pub crc_whiten: u8,
    /// Compute the check byte ([`crate::teserial::Framer::set_computed`], `[os] crc = "s06"`)
    /// instead of reading a table; the two keys above are then unused.
    pub crc_computed: bool,
    /// Drop a received frame whose check byte is wrong (`[strict] peer_crc`,
    /// [`crate::teserial::Framer::set_check`]).
    pub crc_check: bool,
}

impl Default for NordicConfig {
    fn default() -> Self {
        NordicConfig {
            revision: 0,
            flag: GREET_RESET,
            greet_on_contact: true,
            dfu: DfuConfig::default(),
            delay_cycles: DEFAULT_DELAY_CYCLES,
            cclk_hz: DEFAULT_CCLK_HZ,
            central_addr: [0; 7],
            crc_table_addrs: vec![
                crate::teserial::BOOTLOADER_CRC_TABLE,
                crate::teserial::OS_CRC_TABLE,
            ],
            crc_whiten: 0,
            crc_computed: false,
            crc_check: false,
        }
    }
}

/// The info/DFU state (not kept by [`Behaviour::Silent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
struct DfuState {
    /// The mode in force.
    mode: Mode,
    /// A restart in progress: the guest time it ends and the mode it ends in.
    change: Option<(u64, Mode)>,
    /// Greet after the next reply that reports `bootloader`.
    greet: bool,
    /// DFU requests received so far.
    requests: u32,
    /// `busy` has answered its prepare.
    busy_used: bool,
}

impl Default for DfuState {
    fn default() -> Self {
        DfuState {
            mode: Mode::Application,
            change: None,
            greet: false,
            requests: 0,
            busy_used: false,
        }
    }
}

/// The Nordic peer.
pub struct NordicPeer {
    cfg: NordicConfig,
    framer: Framer,
    greeted: bool,
    connected: u16,
    dfu: DfuState,
    sink: BleMidiSink,
}

impl NordicPeer {
    /// A Nordic on UART1.
    pub fn new(cfg: NordicConfig) -> NordicPeer {
        let mut framer = Framer::new(1, rx_dma(1), cfg.delay_cycles);
        framer.set_table_addrs(cfg.crc_table_addrs.clone());
        framer.set_whiten(cfg.crc_whiten);
        framer.set_computed(cfg.crc_computed);
        framer.set_check(cfg.crc_check);
        NordicPeer {
            cfg,
            framer,
            greeted: false,
            connected: 0,
            dfu: DfuState::default(),
            sink: BleMidiSink::default(),
        }
    }

    /// BLE-MIDI out.
    pub fn sink(&self) -> BleMidiSink {
        self.sink.clone()
    }

    fn greeting(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, flag: u8) -> Reply {
        self.greeted = true;
        let rev = self.cfg.revision;
        self.framer.reply(ctx, route, 0x05, &[flag, rev])
    }

    /// A frame `extra_ns` later than a plain reply.
    fn later(&self, mut r: Reply, extra_ns: u64) -> Reply {
        r.delay_cycles += ns_to_cycles_ceil(extra_ns, self.cfg.cclk_hz);
        r
    }

    /// `reply_ms`: the frames from `out[from..]` on, a request's, that much later.
    fn lag(&self, out: &mut [Reply], from: usize) {
        let c = ns_to_cycles_ceil(self.cfg.dfu.reply_ns, self.cfg.cclk_hz);
        for r in &mut out[from..] {
            r.delay_cycles += c;
        }
    }

    fn on_frame(&mut self, ctx: &mut DeviceCtx<'_>, f: &Frame, out: &mut Vec<Reply>) {
        let back = swap(f.route);
        match f.id {
            0x01 => out.push(self.framer.reply(ctx, back, 0x02, &f.data)),
            0x05 => {
                let flag = self.cfg.flag;
                out.push(self.greeting(ctx, back, flag));
            }
            0x06 => self.sink.0.borrow_mut().accepted = f.data.first() == Some(&0x40),
            ID_DFU => {
                self.sink.0.borrow_mut().last_dfu = f.data.clone();
                if self.cfg.dfu.behaviour != Behaviour::Silent {
                    self.on_dfu(ctx, f, out);
                }
            }
            ID_INFO if self.cfg.dfu.behaviour != Behaviour::Silent => {
                self.on_info(ctx, back, out);
            }
            id @ (0x22 | 0x23) if f.data.len() >= 3 => {
                let d = &f.data;
                let mut s = self.sink.0.borrow_mut();
                if s.midi.len() >= SINK_CAP {
                    s.midi.pop_front();
                }
                s.midi.push_back(BleMidiOut {
                    at_ns: ctx.now_ns(),
                    port: d[0] & 0xf,
                    ts_ms: (u16::from(d[1] & 0x3f) << 7) | u16::from(d[2] & 0x7f),
                    bytes: d[3..].to_vec(),
                    sysex: id == 0x23,
                });
            }
            _ => {}
        }
    }

    /// End a restart whose time has come. Every line before it in the summary is earlier than
    /// its time (each frame settles first), so the summary stays in time order.
    fn settle(&mut self, ctx: &mut DeviceCtx<'_>) {
        let now = ctx.now_ns();
        let Some((at, mode)) = self.dfu.change.filter(|&(at, _)| now >= at) else {
            return;
        };
        self.dfu.change = None;
        self.dfu.mode = mode;
        self.dfu.greet =
            mode == Mode::Bootloader && self.cfg.dfu.behaviour != Behaviour::NoGreeting;
        ctx.log_fmt(format_args!("nordic mode {}", mode.name()));
        self.sink.note(at, format_args!("mode {}", mode.name()));
    }

    /// The mode the peer is in or restarting into.
    fn target(&self) -> Mode {
        self.dfu.change.map_or(self.dfu.mode, |(_, m)| m)
    }

    fn on_info(&mut self, ctx: &mut DeviceCtx<'_>, back: u8, out: &mut Vec<Reply>) {
        self.settle(ctx);
        if self.dfu.change.is_some() {
            return; // restarting: off the link
        }
        let from = out.len();
        let mode = self.dfu.mode;
        let info = self.cfg.dfu.info(mode);
        out.push(self.framer.reply(
            ctx,
            back,
            ID_INFO_REPLY,
            &info[..info.len().min(MAX_PAYLOAD)],
        ));
        if mode == Mode::Bootloader && self.dfu.greet {
            self.dfu.greet = false;
            let flag = self.cfg.flag;
            let g = self.greeting(ctx, from_node(NODE), flag);
            out.push(self.later(g, GREET_AFTER_NS));
            let now = ctx.now_ns();
            let at = now + self.cfg.dfu.reply_ns + GREET_AFTER_NS;
            self.sink.note(now, format_args!("greeting at {at}"));
        }
        self.lag(out, from);
    }

    fn on_dfu(&mut self, ctx: &mut DeviceCtx<'_>, f: &Frame, out: &mut Vec<Reply>) {
        self.settle(ctx);
        let now = ctx.now_ns();
        let Some(&cmd) = f.data.first() else {
            return;
        };
        let dfu = &self.cfg.dfu;
        match cmd {
            DFU_ENTER => {
                if dfu.behaviour == Behaviour::RefuseDfu {
                    self.sink.note(now, format_args!("enter refused"));
                } else if self.target() == Mode::Bootloader {
                    self.sink.note(now, format_args!("enter ignored, in DFU"));
                } else {
                    let at = now + dfu.enter_ns;
                    self.dfu.change = Some((at, Mode::Bootloader));
                    self.dfu.greet = false;
                    self.sink
                        .note(now, format_args!("enter, bootloader at {at}"));
                }
            }
            DFU_EXIT => {
                if self.target() == Mode::Application {
                    self.sink
                        .note(now, format_args!("exit ignored, not in DFU"));
                } else {
                    let at = now + dfu.exit_ns;
                    self.dfu.change = Some((at, Mode::Application));
                    self.dfu.greet = false;
                    self.sink
                        .note(now, format_args!("exit, application at {at}"));
                }
            }
            DFU_PREPARE | DFU_CHUNK | DFU_PERFORM => self.on_request(ctx, f, cmd, out),
            _ => self
                .sink
                .note(now, format_args!("dfu command {cmd:02x} ignored")),
        }
    }

    fn on_request(&mut self, ctx: &mut DeviceCtx<'_>, f: &Frame, cmd: u8, out: &mut Vec<Reply>) {
        let now = ctx.now_ns();
        self.dfu.requests += 1;
        let n = self.dfu.requests;
        let body = &f.data[1..];
        let (k, total) = {
            let mut s = self.sink.0.borrow_mut();
            if cmd == DFU_PREPARE || s.images.is_empty() {
                s.images.push(Vec::new());
            }
            let k = s.images.len();
            let img = s.images.last_mut().expect("one transfer");
            if cmd == DFU_CHUNK {
                img.extend_from_slice(body);
            }
            (k, img.len())
        };
        let name = match cmd {
            DFU_PREPARE => "prepare",
            DFU_CHUNK => "chunk",
            _ => "perform",
        };
        let line = format!("transfer {k} {name} {} total {total}", body.len());
        let why = if self.dfu.change.is_some() {
            Some("restarting")
        } else if self.dfu.mode != Mode::Bootloader {
            Some("not in DFU")
        } else {
            None
        };
        if let Some(why) = why {
            self.sink
                .note(now, format_args!("{line} reply none ({why})"));
            return;
        }
        let back = swap(f.route);
        let from = out.len();
        match self.cfg.dfu.behaviour {
            Behaviour::FailTransfer(at) if at == n => {
                let mut d = vec![DFU_FAIL];
                d.extend_from_slice(FAIL_TEXT);
                out.push(self.framer.reply(ctx, back, ID_DFU_REPLY, &d));
                self.sink
                    .note(now, format_args!("{line} reply 46 (request {n})"));
            }
            Behaviour::Busy if cmd == DFU_PREPARE && !self.dfu.busy_used => {
                self.dfu.busy_used = true;
                out.push(self.framer.reply(ctx, back, ID_DFU_REPLY, &[DFU_BUSY]));
                let t = self
                    .framer
                    .reply(ctx, from_node(NODE), ID_DFU_REPLY, &[DFU_OK]);
                out.push(self.later(t, BUSY_NS));
                let at = now + self.cfg.dfu.reply_ns + BUSY_NS;
                self.sink
                    .note(now, format_args!("{line} reply 92, then 54 at {at}"));
            }
            _ => {
                out.push(self.framer.reply(ctx, back, ID_DFU_REPLY, &[DFU_OK]));
                self.sink.note(now, format_args!("{line} reply 54"));
            }
        }
        self.lag(out, from);
    }

    fn on_input(&mut self, ctx: &mut DeviceCtx<'_>, input: Input) -> Vec<Reply> {
        let to_bf = from_node(NODE);
        match input {
            Input::BleGreet { flag } => vec![self.greeting(ctx, to_bf, flag)],
            Input::BleConnect { port } => {
                self.connected |= 1 << (port & 0xf);
                let mut d = vec![port & 0xf, 1];
                d.extend_from_slice(&self.cfg.central_addr);
                vec![self.framer.reply(ctx, to_bf, 0xa7, &d)]
            }
            Input::BleDisconnect { port } => {
                self.connected &= !(1 << (port & 0xf));
                vec![self.framer.reply(ctx, to_bf, 0xa8, &[port & 0xf])]
            }
            Input::BleMidi { port, bytes } => {
                if self.connected & (1 << (port & 0xf)) == 0 {
                    ctx.log_fmt(format_args!("nordic midi on {port} without a connection"));
                }
                let ms = (ctx.now_ns() / 1_000_000) as u16 & 0x1fff;
                let id = if bytes.first() == Some(&0xf0) {
                    0x23
                } else {
                    0x22
                };
                let mut d = vec![
                    port & 0xf,
                    ((ms >> 7) as u8 & 0x3f) | 0x80,
                    (ms as u8) | 0x80,
                ];
                d.extend_from_slice(&bytes);
                vec![self.framer.reply(ctx, to_bf, id, &d)]
            }
            Input::NordicRaw { id, data } => vec![self.framer.reply(ctx, to_bf, id, &data)],
            _ => Vec::new(),
        }
    }
}

impl DmaEndpoint for NordicPeer {
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        let mut out = Vec::new();
        let frames = self.framer.split_checked(ctx, data);
        if !frames.is_empty() && !self.greeted && self.cfg.greet_on_contact {
            let flag = self.cfg.flag;
            out.push(self.greeting(ctx, from_node(NODE), flag));
        }
        for f in frames {
            self.on_frame(ctx, &f, &mut out);
        }
        out
    }

    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        if route == SCRIPT_ROUTE {
            match Input::from_inject(Target::Nordic, id, data) {
                Some(i) => self.on_input(ctx, i),
                None => Vec::new(),
            }
        } else {
            vec![self.framer.reply(ctx, swap(route), id, data)]
        }
    }

    /// `silent` writes the bytes of a peer without DFU; the other behaviours add the DFU state
    /// after them (which behaviour a restore reads is the board file's, which the config hash
    /// covers).
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"NRDC")?;
        self.framer.snapshot(w)?;
        w.put_u8(u8::from(self.greeted))?;
        w.put_u16(self.connected)?;
        if self.cfg.dfu.behaviour == Behaviour::Silent {
            return Ok(());
        }
        let d = &self.dfu;
        w.write_all(b"NDF1")?;
        w.put_u8(d.mode.code())?;
        match d.change {
            Some((at, m)) => {
                w.put_u8(1)?;
                w.put_u64(at)?;
                w.put_u8(m.code())?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u8(u8::from(d.greet))?;
        w.put_u32(d.requests)?;
        w.put_u8(u8::from(d.busy_used))
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"NRDC", "nordic")?;
        self.framer.restore(r)?;
        self.greeted = r.get_u8()? != 0;
        self.connected = r.get_u16()?;
        self.dfu = DfuState::default();
        if self.cfg.dfu.behaviour == Behaviour::Silent {
            return Ok(());
        }
        r.expect_tag(b"NDF1", "nordic dfu")?;
        self.dfu.mode = Mode::from_code(r.get_u8()?);
        self.dfu.change = if r.get_u8()? != 0 {
            let at = r.get_u64()?;
            Some((at, Mode::from_code(r.get_u8()?)))
        } else {
            None
        };
        self.dfu.greet = r.get_u8()? != 0;
        self.dfu.requests = r.get_u32()?;
        self.dfu.busy_used = r.get_u8()? != 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::{self, Dma, Inject};
    use crate::sec::Sec;
    use crate::teserial::testing::{decode, encode, table};
    use crate::testutil::*;
    use cpu_api::{Bus, Width};

    /// `[os] crc = "s06"`: the greeting carries S-06.003's check byte with nothing in the guest
    /// at the factory table addresses, and no warning is logged.
    #[test]
    fn a_computing_peer_frames_by_s06_with_no_table_in_the_guest() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        d.set_endpoint(
            12,
            Box::new(NordicPeer::new(NordicConfig {
                revision: 5,
                crc_computed: true,
                ..NordicConfig::default()
            })),
        );
        add(&mut b, d);
        let ring = 0x1180_0800;
        w32(&mut b, dma::reg(13, dma::ADDRSTART), ring);
        w32(&mut b, dma::reg(13, dma::XCNT), 0x400);
        w32(&mut b, dma::reg(13, dma::CFG), 0x1007);
        let wire = encode(0x13, 1, 0x09, &[]);
        for (i, x) in wire.iter().enumerate() {
            b.write(0x1180_0100 + i as u32, Width::B1, u64::from(*x))
                .unwrap();
        }
        w32(&mut b, dma::reg(12, dma::ADDRSTART), 0x1180_0100);
        w32(&mut b, dma::reg(12, dma::XCNT), wire.len() as u32);
        w32(&mut b, dma::reg(12, dma::CFG), 0x10_0005);
        run_events(&mut b, 1_000_000);
        let mem = b.memory(ring, 0x400).unwrap();
        let wire = mem.split(|&x| x == 0).find(|f| !f.is_empty()).unwrap();
        let raw = crate::uart::UartPeer::cobs_decode(wire);
        let (body, check) = raw.split_at(raw.len() - 1);
        assert_eq!(&body[..3], &[0x31, 0, 0x05]);
        assert_eq!(crate::teserial::s06_crc(body), check[0]);
        let lines = crate::testutil::all_lines(&log).join("\n");
        assert!(!lines.contains("no crc table"), "{lines}");
    }

    /// The OS opens the link with `0x09`; the Nordic greets with the revision; the OS's accept
    /// is recorded; a scripted connection and BLE-MIDI note reach the ring; the OS's BLE-MIDI
    /// out reaches the sink.
    #[test]
    fn greeting_and_ble_midi_both_ways() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        let peer = NordicPeer::new(NordicConfig {
            revision: 5,
            crc_table_addrs: vec![0x1180_1200],
            ..NordicConfig::default()
        });
        let sink = peer.sink();
        d.set_endpoint(12, Box::new(peer));
        for i in [
            Input::BleConnect { port: 2 },
            Input::BleMidi {
                port: 2,
                bytes: vec![0x90, 0x3c, 0x64],
            },
        ] {
            let (id, data) = i.to_inject();
            d.add_inject(Inject {
                tx_ch: 12,
                route: SCRIPT_ROUTE,
                id,
                data,
            });
        }
        let dma = add(&mut b, d);
        for (i, t) in table().iter().enumerate() {
            b.write(0x1180_1200 + i as u32, Width::B1, u64::from(*t))
                .unwrap();
        }
        let ring = 0x1180_0800;
        w32(&mut b, dma::reg(13, dma::ADDRSTART), ring);
        w32(&mut b, dma::reg(13, dma::XCNT), 0x400);
        w32(&mut b, dma::reg(13, dma::CFG), 0x1007);
        let send = |b: &mut bus::SystemBus, id: u8, data: &[u8]| {
            let wire = encode(0x13, 1, id, data);
            for (i, x) in wire.iter().enumerate() {
                b.write(0x1180_0100 + i as u32, Width::B1, u64::from(*x))
                    .unwrap();
            }
            w32(b, dma::reg(12, dma::ADDRSTART), 0x1180_0100);
            w32(b, dma::reg(12, dma::XCNT), wire.len() as u32);
            w32(b, dma::reg(12, dma::CFG), 0x10_0005);
            let t = b.timeline().now() + 1_000_000;
            run_events(b, t);
        };
        let frames = |b: &bus::SystemBus| -> Vec<Frame> {
            b.memory(ring, 0x400)
                .unwrap()
                .split(|&x| x == 0)
                .filter(|f| !f.is_empty())
                .map(decode)
                .collect()
        };
        send(&mut b, 0x09, &[]);
        let f = frames(&b);
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].route, f[0].id, f[0].data.clone()),
            (0x31, 0x05, vec![0xaa, 5])
        );
        send(&mut b, 0x06, &[0x40]);
        assert!(sink.get().accepted);
        send(&mut b, 0x09, &[]);
        assert_eq!(frames(&b).len(), 1, "greets once");
        b.fire(dma, dma::Token::Inject(0).encode());
        run_events(&mut b, 5_000_000);
        b.fire(dma, dma::Token::Inject(1).encode());
        let t = b.timeline().now() + 1_000_000;
        run_events(&mut b, t);
        let f = frames(&b);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].id, 0xa7);
        assert_eq!(&f[1].data[..2], &[2, 1]);
        assert_eq!(f[2].id, 0x22);
        assert_eq!(
            f[2].data,
            [2, 0x80, 0x80 | 5, 0x90, 0x3c, 0x64],
            "5 ms stamp"
        );
        // BLE-MIDI out as ble_send_message builds it (stamp 300 ms)
        send(&mut b, 0x22, &[1, 0x80 | 2, 0x80 | 44, 0x80, 0x40, 0]);
        let m = sink.take();
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].port, m[0].ts_ms, m[0].sysex), (1, 300, false));
        assert_eq!(m[0].bytes, [0x80, 0x40, 0]);
        assert!(!model_lines(&log)
            .iter()
            .any(|l| l.contains("without a connection")));
    }

    /// A UART1 rig. The Blackfin side is the test: [`Rig::send`] puts a frame on DMA12 at the
    /// present guest time, and [`Rig::rx`] reads what reached the core, with each frame's arrival
    /// time, from the link capture (`crate::link`).
    mod dfu {
        use super::*;
        use crate::link::{Dir, LinkCapture, LinkLog};

        const RING: u32 = 0x1180_0800;
        const MS: u64 = 1_000_000;

        struct Rig {
            b: bus::SystemBus,
            link: LinkCapture,
            sink: BleMidiSink,
            seen: usize,
        }

        fn cfg(behaviour: &str) -> NordicConfig {
            NordicConfig {
                revision: 7,
                crc_table_addrs: vec![0x1180_1200],
                dfu: DfuConfig {
                    behaviour: Behaviour::parse(behaviour).unwrap(),
                    sw_version: "1.2.3".into(),
                    bl_version: "4.5.6".into(),
                    boot_slot: "1".into(),
                    ..DfuConfig::default()
                },
                ..NordicConfig::default()
            }
        }

        fn rig(c: NordicConfig) -> Rig {
            let (mut b, _log) = bus();
            let sec = add(&mut b, Sec::new());
            let mut d = Dma::with_default_clock(sec);
            let peer = NordicPeer::new(c);
            let sink = peer.sink();
            d.set_endpoint(12, Box::new(peer));
            let link = LinkLog::shared();
            d.set_link(link.clone());
            add(&mut b, d);
            for (i, t) in table().iter().enumerate() {
                b.write(0x1180_1200 + i as u32, Width::B1, u64::from(*t))
                    .unwrap();
            }
            w32(&mut b, dma::reg(13, dma::ADDRSTART), RING);
            w32(&mut b, dma::reg(13, dma::XCNT), 0x4000);
            w32(&mut b, dma::reg(13, dma::CFG), 0x1007);
            Rig {
                b,
                link,
                sink,
                seen: 0,
            }
        }

        impl Rig {
            fn now(&self) -> u64 {
                self.b.timeline().now()
            }

            /// Run the board's events to guest time `t`.
            fn to(&mut self, t: u64) {
                run_events(&mut self.b, t);
            }

            fn wait(&mut self, ns: u64) {
                let t = self.now() + ns;
                self.to(t);
            }

            /// The Blackfin sends a frame now.
            fn send(&mut self, route: u8, id: u8, data: &[u8]) {
                let wire = encode(route, 1, id, data);
                for (i, x) in wire.iter().enumerate() {
                    self.b
                        .write(0x1180_0100 + i as u32, Width::B1, u64::from(*x))
                        .unwrap();
                }
                w32(&mut self.b, dma::reg(12, dma::ADDRSTART), 0x1180_0100);
                w32(&mut self.b, dma::reg(12, dma::XCNT), wire.len() as u32);
                w32(&mut self.b, dma::reg(12, dma::CFG), 0x10_0005);
            }

            /// Every frame that reached the core so far, with its arrival time.
            fn all_rx(&self) -> Vec<(u64, Frame)> {
                let l = self.link.borrow();
                l.lines()
                    .into_iter()
                    .filter(|l| l.dir == Dir::Rx && l.port == 1)
                    .flat_map(|l| {
                        l.bytes
                            .split(|&x| x == 0)
                            .filter(|f| !f.is_empty())
                            .map(|f| (l.ns, decode(f)))
                            .collect::<Vec<_>>()
                    })
                    .collect()
            }

            /// The frames that arrived since the last call.
            fn rx(&mut self) -> Vec<(u64, Frame)> {
                let all = self.all_rx();
                let new = all[self.seen..].to_vec();
                self.seen = all.len();
                new
            }

            /// A request from reply slot `8 + slot` to the Nordic and what arrived within
            /// `within` of it, each as (delay, frame).
            fn ask(&mut self, slot: u8, id: u8, data: &[u8], within: u64) -> Vec<(u64, Frame)> {
                let t0 = self.now();
                self.send(((8 + slot) << 4) | NODE, id, data);
                self.wait(within);
                self.rx().into_iter().map(|(t, f)| (t - t0, f)).collect()
            }

            /// One DFU-mode query: the `mode` it reported, if any reply came within 100 ms.
            fn mode(&mut self, slot: u8) -> Option<String> {
                let r = self.ask(slot, ID_INFO, &[], 100 * MS);
                let back = 0x30 | (8 + slot);
                let f = r.iter().find(|(_, f)| f.id == ID_INFO_REPLY)?;
                assert_eq!(f.1.route, back, "the request's reply slot");
                let text = String::from_utf8(f.1.data.clone()).unwrap();
                let m = text.split(';').find_map(|e| e.strip_prefix("mode:"))?;
                Some(m.to_string())
            }

            /// A DFU request; its reply (delay, route, payload), if any within 1500 ms.
            fn dfu(&mut self, slot: u8, data: &[u8]) -> Option<(u64, u8, Vec<u8>)> {
                let r = self.ask(slot, ID_DFU, data, 1500 * MS);
                r.into_iter()
                    .find(|(_, f)| f.id == ID_DFU_REPLY)
                    .map(|(t, f)| (t, f.route, f.data))
            }

            /// The message `0x0d {cmd}` on route `0x13`.
            fn command(&mut self, cmd: u8) {
                self.send(0x13, ID_DFU, &[cmd]);
            }

            /// The enter exchange as waffle-boot's issue #152 describes it: the command, 250 ms
            /// of silence, then up to 20 queries. The number of the query that reported DFU.
            fn enter(&mut self) -> Option<usize> {
                self.command(DFU_ENTER);
                self.wait(250 * MS);
                self.rx();
                (1..=20).find(|&i| self.mode((i % 4) as u8).as_deref() == Some("bootloader"))
            }
        }

        fn prepare() -> Vec<u8> {
            let mut p = vec![DFU_PREPARE, 0, 1, 0, 2, 0, 3, 0, 0, 0xb0];
            p.extend_from_slice(&0x0008_4003u32.to_be_bytes());
            assert_eq!(p.len(), 14);
            p
        }

        fn chunk(data: &[u8]) -> Vec<u8> {
            let mut c = vec![DFU_CHUNK];
            c.extend_from_slice(data);
            c
        }

        /// The board's contact: the Blackfin's first frame and the Nordic's greeting.
        fn contact(r: &mut Rig) {
            r.send(0x83, 0x05, &[0x01, 0x03]);
            r.wait(MS);
            let f = r.rx();
            assert_eq!(f.len(), 2, "greeting on contact and the reply: {f:?}");
            assert_eq!((f[0].1.route, f[0].1.id), (0x31, 0x05));
            assert_eq!(
                (f[1].1.route, f[1].1.data.clone()),
                (0x38, vec![GREET_RESET, 7])
            );
        }

        #[test]
        fn behaviours_parse_and_name() {
            for s in [
                "silent",
                "answer",
                "refuse-dfu",
                "no-greeting",
                "fail-transfer 3",
                "busy",
            ] {
                assert_eq!(Behaviour::parse(s).unwrap().name(), s);
            }
            assert_eq!(
                Behaviour::parse("fail-transfer  12").unwrap(),
                Behaviour::FailTransfer(12)
            );
            for bad in [
                "",
                "Answer",
                "fail-transfer",
                "fail-transfer 0",
                "fail-transfer x",
                "busy 2",
            ] {
                assert!(Behaviour::parse(bad).is_err(), "{bad}");
            }
            assert_eq!(Behaviour::default(), Behaviour::Silent);
            let mut d = DfuConfig {
                sw_version: "1;2".into(),
                ..DfuConfig::default()
            };
            assert!(d.check().is_err());
            d.sw_version = "1".repeat(250);
            assert!(d.check().unwrap_err().contains("more than a frame"));
            assert!(DfuConfig::default().check().is_ok());
        }

        /// `silent` (the default) is the peer without info or DFU: the greeting on contact and the
        /// reply to the Blackfin's `0x05`, nothing for `0x09`, nothing for DFU entry, requests or
        /// exit, no summary, and the snapshot bytes of a peer without DFU.
        #[test]
        fn silent_is_the_peer_without_info_or_dfu() {
            assert_eq!(NordicConfig::default().dfu.behaviour, Behaviour::Silent);
            let mut r = rig(NordicConfig {
                revision: 7,
                crc_table_addrs: vec![0x1180_1200],
                ..NordicConfig::default()
            });
            contact(&mut r);
            assert_eq!(r.mode(1), None);
            r.command(DFU_ENTER);
            r.wait(2_000 * MS);
            for slot in 0..4 {
                assert_eq!(r.mode(slot), None);
            }
            assert_eq!(r.dfu(2, &prepare()), None);
            r.command(DFU_EXIT);
            r.wait(1_000 * MS);
            assert_eq!(r.mode(3), None);
            assert!(r.rx().is_empty());
            let s = r.sink.get();
            assert_eq!(s.last_dfu, vec![DFU_EXIT]);
            assert!(s.dfu_log.is_empty() && s.images.is_empty());
            // the snapshot: tag, framer, greeted, connections, and nothing after
            let p = NordicPeer::new(NordicConfig::default());
            let mut got = Vec::new();
            p.snapshot(&mut got).unwrap();
            let mut want = b"NRDC".to_vec();
            p.framer.snapshot(&mut want).unwrap();
            want.extend([0, 0, 0]);
            assert_eq!(got, want);
        }

        /// Info: each `0x09` from slot `8 + n` is answered `0x0a` on `0x3(8+n)` within 100 ms,
        /// with the board file's values.
        #[test]
        fn info_goes_back_to_its_reply_slot() {
            let mut r = rig(cfg("answer"));
            contact(&mut r);
            for slot in 0..4u8 {
                let f = r.ask(slot, ID_INFO, &[], 100 * MS);
                assert_eq!(f.len(), 1, "{f:?}");
                let (dt, f) = &f[0];
                assert!(*dt < 100 * MS, "{dt}");
                assert_eq!((f.route, f.id), (0x38 + slot, ID_INFO_REPLY));
                assert_eq!(
                    f.data,
                    b"mode:application;sw_version:1.2.3;bl_version:4.5.6;boot_slot:1"
                );
            }
        }

        /// `answer`: enter, greeting, the transfer, exit, with the bounds of #152.
        #[test]
        fn answer_enters_transfers_and_exits() {
            let mut r = rig(cfg("answer"));
            contact(&mut r);
            let t_cmd = r.now();
            let q = r.enter().expect("DFU reported");
            // 400 ms: the queries at 250 and 350 ms go unanswered (restarting), the third
            assert_eq!(q, 3);
            // the greeting within 500 ms of the query that reported DFU
            let t_q = r.now() - 100 * MS;
            r.wait(500 * MS);
            r.rx();
            // (the greeting came during the query's 100 ms, which `mode` read past)
            let g: Vec<_> = r
                .all_rx()
                .into_iter()
                .filter(|(t, f)| *t > t_cmd && f.id != ID_INFO_REPLY)
                .collect();
            assert_eq!(g.len(), 1, "{g:?}");
            assert_eq!((g[0].1.route, g[0].1.id), (0x31, 0x05));
            assert_eq!(g[0].1.data, vec![GREET_RESET, 7]);
            assert!(g[0].0 - t_q < 500 * MS && g[0].0 > t_q);
            assert!(t_q - t_cmd < 2_000 * MS);
            // the waffle-boot answer to that greeting re-sends enter: no change
            r.command(DFU_ENTER);
            r.wait(MS);
            assert_eq!(r.mode(0).as_deref(), Some("bootloader"));
            // the transfer: prepare, a 64-byte header, 248 + 10 image bytes, perform
            let header: Vec<u8> = (0..64u8).collect();
            let image: Vec<u8> = (0..258u32).map(|i| (i * 7) as u8).collect();
            let (dt, route, d) = r.dfu(1, &prepare()).expect("prepare answered");
            assert!(dt < 1500 * MS);
            assert_eq!((route, d), (0x39, vec![DFU_OK]));
            for (slot, c) in [(2, &header[..]), (3, &image[..248]), (0, &image[248..])] {
                let (dt, route, d) = r.dfu(slot, &chunk(c)).expect("chunk answered");
                assert!(dt < 1000 * MS);
                assert_eq!((route, d), (0x38 + slot, vec![DFU_OK]));
            }
            let (dt, route, d) = r.dfu(1, &[DFU_PERFORM]).expect("perform answered");
            assert!(dt < 1000 * MS);
            assert_eq!((route, d), (0x39, vec![DFU_OK]));
            let s = r.sink.get();
            assert_eq!(s.images.len(), 1);
            assert_eq!(s.images[0], [&header[..], &image[..]].concat());
            let tail: Vec<&str> = s
                .dfu_log
                .iter()
                .map(|l| l.split_once(' ').unwrap().1)
                .collect();
            assert_eq!(
                tail,
                [
                    &format!("enter, bootloader at {}", t_cmd + 400 * MS)[..],
                    "mode bootloader",
                    &format!("greeting at {}", t_q + GREET_AFTER_NS)[..],
                    "enter ignored, in DFU",
                    "transfer 1 prepare 13 total 0 reply 54",
                    "transfer 1 chunk 64 total 64 reply 54",
                    "transfer 1 chunk 248 total 312 reply 54",
                    "transfer 1 chunk 10 total 322 reply 54",
                    "transfer 1 perform 0 total 322 reply 54",
                ]
            );
            let times: Vec<u64> = s
                .dfu_log
                .iter()
                .map(|l| l.split_once(' ').unwrap().0.parse().unwrap())
                .collect();
            assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
            assert_eq!(times[1], t_cmd + 400 * MS);
            // exit: unanswered for 300 ms, then application, and no greeting
            r.command(DFU_EXIT);
            r.wait(10 * MS);
            let mut answers = Vec::new();
            for i in 0..6 {
                answers.push(r.mode(i % 4));
            }
            assert_eq!(answers[..3], [None, None, None]);
            assert_eq!(answers[3].as_deref(), Some("application"));
            assert!(r.rx().is_empty(), "no greeting after exit");
            // out of DFU a DFU request has no reply
            assert_eq!(r.dfu(0, &prepare()), None);
        }

        /// `refuse-dfu`: 20 queries after the command all report `application`; no greeting,
        /// and no frame after the last query's reply.
        #[test]
        fn refuse_dfu_stays_in_the_application() {
            let mut r = rig(cfg("refuse-dfu"));
            contact(&mut r);
            r.command(DFU_ENTER);
            r.wait(250 * MS);
            for i in 0..20 {
                assert_eq!(r.mode(i % 4).as_deref(), Some("application"), "query {i}");
            }
            r.wait(3_000 * MS);
            assert!(r.rx().is_empty());
            assert_eq!(r.dfu(0, &prepare()), None);
        }

        /// `no-greeting`: DFU is reported, and no greeting follows.
        #[test]
        fn no_greeting_reports_dfu_and_never_greets() {
            let mut r = rig(cfg("no-greeting"));
            contact(&mut r);
            assert_eq!(r.enter(), Some(3));
            r.wait(2_000 * MS);
            // the two greetings of the contact, and none since
            assert_eq!(r.all_rx().iter().filter(|(_, f)| f.id == 0x05).count(), 2);
            assert_eq!(r.mode(0).as_deref(), Some("bootloader"));
            assert!(r.rx().is_empty());
        }

        /// `fail-transfer 3`: the third DFU request gets `F` and the text; the others `T`.
        #[test]
        fn fail_transfer_fails_the_nth_request() {
            let mut r = rig(cfg("fail-transfer 3"));
            contact(&mut r);
            r.enter().unwrap();
            r.wait(500 * MS);
            r.rx();
            let mut fail = vec![DFU_FAIL];
            fail.extend_from_slice(FAIL_TEXT);
            let got: Vec<Vec<u8>> = [prepare(), chunk(&[0; 64]), chunk(&[1; 248]), chunk(&[2; 5])]
                .iter()
                .map(|d| r.dfu(0, d).unwrap().2)
                .collect();
            assert_eq!(got, [vec![DFU_OK], vec![DFU_OK], fail, vec![DFU_OK]]);
            assert!(r
                .sink
                .get()
                .dfu_log
                .iter()
                .any(|l| l.ends_with("reply 46 (request 3)")));
        }

        /// `busy`: the first prepare gets `{0x92}` in its slot, then `0x0e {0x54}` arrives as a
        /// plain message 1 s later; a second prepare gets `T`.
        #[test]
        fn busy_answers_the_prepare_busy_then_t() {
            let mut r = rig(cfg("busy"));
            contact(&mut r);
            r.enter().unwrap();
            r.wait(500 * MS);
            r.rx();
            let t0 = r.now();
            r.send(0x93, ID_DFU, &prepare());
            r.wait(2_000 * MS);
            let f = r.rx();
            assert_eq!(f.len(), 2, "{f:?}");
            assert_eq!(
                (f[0].1.route, f[0].1.id, f[0].1.data.clone()),
                (0x39, 0x0e, vec![DFU_BUSY])
            );
            assert!(f[0].0 - t0 < 100 * MS);
            assert_eq!(
                (f[1].1.route, f[1].1.id, f[1].1.data.clone()),
                (0x31, 0x0e, vec![DFU_OK])
            );
            let dt = f[1].0 - f[0].0;
            assert!((BUSY_NS..BUSY_NS + MS).contains(&dt), "{dt}");
            assert_eq!(r.dfu(1, &prepare()).unwrap().2, vec![DFU_OK]);
        }

        /// `reply_ms`: every reply to a request (info and DFU) comes that much later, and the
        /// greeting after DFU and `busy`'s `T` keep their spacing from the reply they follow.
        #[test]
        fn reply_ms_delays_the_replies() {
            let mut c = cfg("busy");
            c.dfu.reply_ns = 95 * MS;
            let mut r = rig(c);
            contact(&mut r);
            let f = r.ask(1, ID_INFO, &[], 100 * MS);
            assert_eq!(f.len(), 1);
            let dt = f[0].0;
            assert!((95 * MS..95 * MS + MS).contains(&dt), "{dt}");
            r.command(DFU_ENTER);
            r.wait(250 * MS);
            r.rx();
            // 250 ms: restarting; 350 ms: restarting; 450 ms: bootloader, 95 ms later
            assert_eq!(r.mode(0), None);
            assert_eq!(r.mode(1), None);
            let t_q = r.now();
            assert_eq!(r.mode(2).as_deref(), Some("bootloader"));
            r.wait(500 * MS);
            let g: Vec<_> = r
                .all_rx()
                .into_iter()
                .filter(|(t, f)| *t > t_q && f.id == 0x05)
                .collect();
            assert_eq!(g.len(), 1, "{g:?}");
            let dt = g[0].0 - t_q;
            assert!((115 * MS..116 * MS).contains(&dt), "greeting {dt}");
            r.rx();
            let t0 = r.now();
            r.send(0x93, ID_DFU, &prepare());
            r.wait(2_000 * MS);
            let f = r.rx();
            assert_eq!(f.len(), 2, "{f:?}");
            assert!((95 * MS..96 * MS).contains(&(f[0].0 - t0)));
            assert_eq!(f[0].1.data, vec![DFU_BUSY]);
            assert!((BUSY_NS..BUSY_NS + MS).contains(&(f[1].0 - f[0].0)));
        }

        /// A snapshot taken mid-restart, with the greeting not yet sent, restores into a fresh
        /// rig and goes on as the original does (the restart time and the counters are state).
        #[test]
        fn snapshot_mid_restart_goes_on_the_same() {
            let mut a = rig(cfg("fail-transfer 2"));
            contact(&mut a);
            a.command(DFU_ENTER);
            a.wait(300 * MS);
            let mut snap = Vec::new();
            a.b.snapshot(&mut snap).unwrap();
            let mut b = rig(cfg("fail-transfer 2"));
            b.b.restore(&mut snap.as_slice()).unwrap();
            let run = |r: &mut Rig| {
                let modes: Vec<_> = (0..4).map(|i| r.mode(i)).collect();
                r.wait(600 * MS);
                let mut out: Vec<_> = r
                    .rx()
                    .into_iter()
                    .map(|(t, f)| (t, f.route, f.data))
                    .collect();
                for d in [prepare(), chunk(&[9; 64])] {
                    out.push(r.dfu(0, &d).unwrap_or((0, 0, vec![])));
                }
                (modes, out)
            };
            let (ma, oa) = run(&mut a);
            let (mb, ob) = run(&mut b);
            assert_eq!(ma, mb);
            assert_eq!(oa, ob);
            assert_eq!(ma[0], None);
            assert_eq!(ma[1].as_deref(), Some("bootloader"));
            assert_eq!(oa.last().unwrap().2[0], DFU_FAIL);
            // a silent peer's snapshot does not restore into an answering one (the config
            // hash keeps the two apart on a board)
            let s = rig(NordicConfig {
                crc_table_addrs: vec![0x1180_1200],
                ..NordicConfig::default()
            });
            let mut snap = Vec::new();
            s.b.snapshot(&mut snap).unwrap();
            assert!(rig(cfg("answer")).b.restore(&mut snap.as_slice()).is_err());
        }
    }
}
