//! The input script: timestamped events from outside the chip (keys, knobs, encoders, power and
//! battery, BLE-MIDI, the USB cable and the USB host's mass-storage and serial traffic, resets and
//! power cycles), the record/replay format. The format is specified in
//! `docs/devices/input_script.md`; this module parses and writes it and turns each event into what
//! the PSoC or Nordic responder sends. USB events go to the host behind the master's USB0 cable
//! instead (`usb::host::script`), and the reset events to the board (the master's RCU, `rcu`).
//!
//! An event reaches its peer as a DMA injection (`dma::Inject` on the link's TX channel with the
//! route [`SCRIPT_ROUTE`], fired by a scheduled `dma::Token::Inject`), so the peer, which the
//! DMA model owns, runs at the event's time with the bus's context. The peer decodes the
//! injection with [`Input::from_inject`] and builds the frame from its own state (the key
//! bitmap of every key held, the battery reading).

use crate::psoc::Battery;
use std::fmt::Write as _;

/// The route an injection carries when it is a script event rather than a raw frame.
pub const SCRIPT_ROUTE: u8 = 0xff;

/// Which peer an event goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The PSoC (UART0 on the master).
    Psoc,
    /// The Nordic (UART1 on the master).
    Nordic,
    /// The USB host behind the master's USB0 cable (`usb::host::script`).
    Usb,
    /// The board itself: a reset or a power cycle (`rcu::script_token`, the OS board's reset).
    Board,
}

/// What a reset event does to the board (`docs/devices/input_script.md`, "Resets").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetKind {
    /// A system reset, as the guest's `RCU0_CTL.SYSRST` makes one (HRM Table 35-4).
    System,
    /// A hardware reset, the `SYS_HWRST` pin (HRM Table 35-4): every unit to its default, power
    /// kept.
    Hardware,
    /// Power off and on: everything volatile lost, the flash and eMMC contents kept.
    PowerCycle,
}

/// One input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// One of the 72 keys pressed or released (a `0x42` key bitmap).
    Key { index: u8, down: bool },
    /// A `0x45` entry `{index, value}` (encoders 1–4 carry signed deltas, 8–13 the knobs).
    Ctl { index: u8, value: u16 },
    /// A power-mode request (`0x31 {mode}`).
    Power { mode: u8 },
    /// A battery reading (`0x37`).
    Battery(Battery),
    /// The 8 bytes the PSoC answers a `0x41` key-status request with.
    KeyStatus([u8; 8]),
    /// Any frame from the PSoC.
    PsocRaw { id: u8, data: Vec<u8> },
    /// A BLE central connected on connection `port` (`0xa7`).
    BleConnect { port: u8 },
    /// It disconnected (`0xa8`).
    BleDisconnect { port: u8 },
    /// BLE-MIDI bytes from connection `port` (`0x22`, `0x23` for a SysEx).
    BleMidi { port: u8, bytes: Vec<u8> },
    /// The Nordic's greeting (`0x05 {flag, revision}`).
    BleGreet { flag: u8 },
    /// Any frame from the Nordic.
    NordicRaw { id: u8, data: Vec<u8> },
    /// The USB cable plugged into the host (`true`) or pulled.
    UsbCable { plugged: bool },
    /// WRITE(10) of the blocks of the host file `path` from `lba` on (all of it, or the first
    /// `blocks`).
    MscWrite {
        lba: u32,
        path: String,
        blocks: Option<u32>,
    },
    /// READ(10) of `blocks` blocks from `lba` into the output file `name`.
    MscRead { lba: u32, blocks: u32, name: String },
    /// Every block of the LUN (READ CAPACITY's count) into the output file `name`.
    MscDump { name: String },
    /// Bytes for the device's CDC ACM data interface.
    CdcSend { bytes: Vec<u8> },
    /// The bytes of the host file `path` for the CDC ACM data interface.
    CdcSendFile { path: String },
    /// START STOP UNIT with LoEj 1 and Start 0 (an eject, SBC-3 §5.20) to the mass-storage
    /// interface, the cable left in.
    MscEject,
    /// A bus reset on the cable (USB 2.0 §7.1.7.5); the host enumerates again.
    UsbReset,
    /// SET_CONFIGURATION with `bConfigurationValue` `value` (USB 2.0 §9.4.7; 0 unconfigures).
    UsbConfig { value: u8 },
    /// MIDI bytes for the device's USB-MIDI streaming interface, cable 0 (USB-MIDI 1.0 §4).
    UsbMidi { bytes: Vec<u8> },
    /// A reset of the board or a power cycle.
    Reset(ResetKind),
}

/// A timed input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// When, on the machine's timeline, ns.
    pub at_ns: u64,
    /// What.
    pub input: Input,
}

/// A parse error with its line (1-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError {
    /// The line.
    pub line: usize,
    /// What is wrong.
    pub msg: String,
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "input script line {}: {}", self.line, self.msg)
    }
}

impl std::error::Error for ScriptError {}

/// The power-mode names and codes (`// observed:` `psoc_poll` 8d5b0884's log lines).
pub const POWER_MODES: &[(&str, u8)] = &[
    ("active", 0x10),
    ("standby", 0x12),
    ("off", 0x14),
    ("charge", 0x16),
    ("lowbat", 0x18),
    ("grace", 0x20),
];

impl Input {
    /// The peer it goes to.
    pub fn target(&self) -> Target {
        match self {
            Input::BleConnect { .. }
            | Input::BleDisconnect { .. }
            | Input::BleMidi { .. }
            | Input::BleGreet { .. }
            | Input::NordicRaw { .. } => Target::Nordic,
            Input::UsbCable { .. }
            | Input::MscWrite { .. }
            | Input::MscRead { .. }
            | Input::MscDump { .. }
            | Input::CdcSend { .. }
            | Input::CdcSendFile { .. }
            | Input::MscEject
            | Input::UsbReset
            | Input::UsbConfig { .. }
            | Input::UsbMidi { .. } => Target::Usb,
            Input::Reset(_) => Target::Board,
            _ => Target::Psoc,
        }
    }

    /// The injection's id and payload.
    pub fn to_inject(&self) -> (u8, Vec<u8>) {
        match self {
            Input::Key { index, down } => (1, vec![*index, u8::from(*down)]),
            Input::Ctl { index, value } => (2, vec![*index, (value >> 8) as u8, *value as u8]),
            Input::Power { mode } => (3, vec![*mode]),
            Input::Battery(b) => (4, b.payload().to_vec()),
            Input::KeyStatus(s) => (5, s.to_vec()),
            Input::PsocRaw { id, data } | Input::NordicRaw { id, data } => {
                let mut v = vec![*id];
                v.extend_from_slice(data);
                (6, v)
            }
            Input::BleConnect { port } => (7, vec![*port]),
            Input::BleDisconnect { port } => (8, vec![*port]),
            Input::BleMidi { port, bytes } => {
                let mut v = vec![*port];
                v.extend_from_slice(bytes);
                (9, v)
            }
            Input::BleGreet { flag } => (10, vec![*flag]),
            Input::UsbCable { plugged } => (11, vec![u8::from(*plugged)]),
            Input::MscWrite { lba, path, blocks } => {
                let mut v = lba.to_le_bytes().to_vec();
                v.extend(blocks.unwrap_or(u32::MAX).to_le_bytes());
                v.extend_from_slice(path.as_bytes());
                (12, v)
            }
            Input::MscRead { lba, blocks, name } => {
                let mut v = lba.to_le_bytes().to_vec();
                v.extend(blocks.to_le_bytes());
                v.extend_from_slice(name.as_bytes());
                (13, v)
            }
            Input::MscDump { name } => (14, name.as_bytes().to_vec()),
            Input::CdcSend { bytes } => (15, bytes.clone()),
            Input::CdcSendFile { path } => (16, path.as_bytes().to_vec()),
            Input::MscEject => (18, Vec::new()),
            Input::UsbReset => (19, Vec::new()),
            Input::UsbConfig { value } => (20, vec![*value]),
            Input::UsbMidi { bytes } => (21, bytes.clone()),
            Input::Reset(k) => (
                17,
                vec![match k {
                    ResetKind::System => 0,
                    ResetKind::Hardware => 1,
                    ResetKind::PowerCycle => 2,
                }],
            ),
        }
    }

    /// The inverse of [`Input::to_inject`] for `target`'s peer.
    pub fn from_inject(target: Target, id: u8, d: &[u8]) -> Option<Input> {
        let at = |i: usize| d.get(i).copied();
        let word = |i: usize| Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?));
        let text = |i: usize| String::from_utf8(d.get(i..)?.to_vec()).ok();
        if target == Target::Board {
            return match (id, at(0)?) {
                (17, 0) => Some(Input::Reset(ResetKind::System)),
                (17, 1) => Some(Input::Reset(ResetKind::Hardware)),
                (17, 2) => Some(Input::Reset(ResetKind::PowerCycle)),
                _ => None,
            };
        }
        if target == Target::Usb {
            return Some(match id {
                11 => Input::UsbCable {
                    plugged: at(0)? != 0,
                },
                12 => Input::MscWrite {
                    lba: word(0)?,
                    blocks: Some(word(4)?).filter(|&b| b != u32::MAX),
                    path: text(8)?,
                },
                13 => Input::MscRead {
                    lba: word(0)?,
                    blocks: word(4)?,
                    name: text(8)?,
                },
                14 => Input::MscDump { name: text(0)? },
                15 => Input::CdcSend { bytes: d.to_vec() },
                16 => Input::CdcSendFile { path: text(0)? },
                18 => Input::MscEject,
                19 => Input::UsbReset,
                20 => Input::UsbConfig { value: at(0)? },
                21 => Input::UsbMidi { bytes: d.to_vec() },
                _ => return None,
            });
        }
        Some(match id {
            1 => Input::Key {
                index: at(0)?,
                down: at(1)? != 0,
            },
            2 => Input::Ctl {
                index: at(0)?,
                value: u16::from_be_bytes([at(1)?, at(2)?]),
            },
            3 => Input::Power { mode: at(0)? },
            4 => Input::Battery(Battery::from_payload(d)?),
            5 => Input::KeyStatus(d.get(..8)?.try_into().ok()?),
            6 => {
                let (id, data) = (at(0)?, d[1..].to_vec());
                match target {
                    Target::Psoc => Input::PsocRaw { id, data },
                    Target::Nordic | Target::Usb | Target::Board => Input::NordicRaw { id, data },
                }
            }
            7 => Input::BleConnect { port: at(0)? },
            8 => Input::BleDisconnect { port: at(0)? },
            9 => Input::BleMidi {
                port: at(0)?,
                bytes: d[1..].to_vec(),
            },
            10 => Input::BleGreet { flag: at(0)? },
            _ => return None,
        })
    }
}

fn num(s: &str) -> Result<i64, String> {
    let (neg, t) = match s.strip_prefix('-') {
        Some(t) => (true, t),
        None => (false, s),
    };
    let v = match t.strip_prefix("0x") {
        Some(h) => i64::from_str_radix(h, 16),
        None => t.parse::<i64>(),
    }
    .map_err(|_| format!("not a number: {s}"))?;
    Ok(if neg { -v } else { v })
}

fn unsigned(s: &str, max: i64) -> Result<i64, String> {
    let v = num(s)?;
    if !(0..=max).contains(&v) {
        return Err(format!("{s} out of range 0..={max}"));
    }
    Ok(v)
}

fn hex_bytes(s: &[&str]) -> Result<Vec<u8>, String> {
    let joined: String = s.concat();
    if !joined.len().is_multiple_of(2) {
        return Err(format!("odd hex length: {joined}"));
    }
    (0..joined.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&joined[i..i + 2], 16).map_err(|_| format!("bad hex: {joined}"))
        })
        .collect()
}

/// A time with its unit: `ns`, `us`, `ms` or `s` (no unit means ns).
pub fn parse_time(s: &str) -> Result<u64, String> {
    let (digits, mul) = if let Some(d) = s.strip_suffix("ns") {
        (d, 1)
    } else if let Some(d) = s.strip_suffix("us") {
        (d, 1_000)
    } else if let Some(d) = s.strip_suffix("ms") {
        (d, 1_000_000)
    } else if let Some(d) = s.strip_suffix('s') {
        (d, 1_000_000_000)
    } else {
        (s, 1)
    };
    let v: u64 = digits.parse().map_err(|_| format!("bad time: {s}"))?;
    v.checked_mul(mul)
        .ok_or_else(|| format!("time overflows: {s}"))
}

fn parse_line(w: &[&str]) -> Result<Input, String> {
    let need = |n: usize| {
        if w.len() < n {
            Err(format!("{} needs {} arguments", w[0], n - 1))
        } else {
            Ok(())
        }
    };
    Ok(match w[0] {
        "key" => {
            need(3)?;
            let down = match w[2] {
                "down" => true,
                "up" => false,
                o => return Err(format!("key state must be down or up, not {o}")),
            };
            Input::Key {
                index: unsigned(w[1], 71)? as u8,
                down,
            }
        }
        "enc" => {
            need(3)?;
            let d = num(w[2])?;
            if !(-32768..=32767).contains(&d) {
                return Err(format!("delta {d} out of range"));
            }
            Input::Ctl {
                index: unsigned(w[1], 3)? as u8 + 1,
                value: d as i16 as u16,
            }
        }
        "knob" => {
            need(3)?;
            Input::Ctl {
                index: unsigned(w[1], 5)? as u8 + 8,
                value: unsigned(w[2], 0xffff)? as u16,
            }
        }
        "ctl" => {
            need(3)?;
            let v = num(w[2])?;
            if !(-32768..=0xffff).contains(&v) {
                return Err(format!("value {v} out of range"));
            }
            Input::Ctl {
                index: unsigned(w[1], 0xff)? as u8,
                value: v as u16,
            }
        }
        "power" if w.get(1) == Some(&"cycle") => {
            if w.len() > 2 {
                return Err(format!("power cycle: {} unexpected", w[2]));
            }
            Input::Reset(ResetKind::PowerCycle)
        }
        "power" => {
            need(2)?;
            let mode = match POWER_MODES.iter().find(|(n, _)| *n == w[1]) {
                Some(&(_, c)) => c,
                None => unsigned(w[1], 0xff)? as u8,
            };
            Input::Power { mode }
        }
        "battery" => {
            need(6)?;
            let state = match w[1] {
                "removed" => 0,
                "discharging" => 1,
                "charging" => 2,
                o => unsigned(o, 0xff)? as u8,
            };
            let temp = num(w[3])?;
            let cur = num(w[4])?;
            if !(-128..=127).contains(&temp) || !(-32768..=32767).contains(&cur) {
                return Err("battery temperature or current out of range".into());
            }
            Input::Battery(Battery {
                state,
                charge: unsigned(w[2], 0xff)? as u8,
                temp_c: temp as i8,
                current_ma: cur as i16,
                mv: unsigned(w[5], 0xffff)? as u16,
            })
        }
        "keystatus" => {
            need(2)?;
            let b = hex_bytes(&w[1..])?;
            Input::KeyStatus(b.try_into().map_err(|_| "keystatus needs 8 bytes")?)
        }
        "psoc" | "nordic" => {
            need(2)?;
            let id = unsigned(w[1], 0xff)? as u8;
            let data = hex_bytes(&w[2..])?;
            if data.len() > 249 {
                return Err("payload longer than 249 bytes".into());
            }
            if w[0] == "psoc" {
                Input::PsocRaw { id, data }
            } else {
                Input::NordicRaw { id, data }
            }
        }
        "ble" => {
            need(2)?;
            match w[1] {
                "connect" | "disconnect" => {
                    need(3)?;
                    let port = unsigned(w[2], 15)? as u8;
                    if w[1] == "connect" {
                        Input::BleConnect { port }
                    } else {
                        Input::BleDisconnect { port }
                    }
                }
                "midi" => {
                    need(4)?;
                    let bytes = hex_bytes(&w[3..])?;
                    if bytes.len() > 240 {
                        return Err("BLE-MIDI message longer than 240 bytes".into());
                    }
                    Input::BleMidi {
                        port: unsigned(w[2], 15)? as u8,
                        bytes,
                    }
                }
                "greet" => Input::BleGreet {
                    flag: match w.get(2) {
                        None => 0xaa,
                        Some(f) => u8::from_str_radix(f.trim_start_matches("0x"), 16)
                            .map_err(|_| format!("bad flag {f}"))?,
                    },
                },
                o => return Err(format!("unknown ble event {o}")),
            }
        }
        "usb" => {
            need(2)?;
            parse_usb(w)?
        }
        "reset" => {
            need(2)?;
            if w.len() > 2 {
                return Err(format!("reset {}: {} unexpected", w[1], w[2]));
            }
            Input::Reset(match w[1] {
                "system" => ResetKind::System,
                "hardware" => ResetKind::Hardware,
                o => return Err(format!("unknown reset {o} (system or hardware)")),
            })
        }
        o => return Err(format!("unknown event {o}")),
    })
}

/// A file the run writes into its output directory: a plain name (no directory part).
fn output_name(s: &str) -> Result<String, String> {
    if s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\']) {
        return Err(format!(
            "{s}: an output file is a plain name, without a directory"
        ));
    }
    Ok(s.to_string())
}

/// `usb plug`, `usb unplug`, `usb reset`, `usb config <n>`, `usb msc ...`, `usb cdc ...`,
/// `usb midi ...` (`w[0]` is `usb`).
fn parse_usb(w: &[&str]) -> Result<Input, String> {
    let need = |n: usize| {
        if w.len() < n {
            Err(format!(
                "{} needs {} arguments",
                w[..n.min(3).min(w.len())].join(" "),
                n - 1
            ))
        } else {
            Ok(())
        }
    };
    let exactly = |n: usize| {
        if w.len() > n {
            Err(format!(
                "{}: {} unexpected",
                w[..3.min(w.len())].join(" "),
                w[n]
            ))
        } else {
            Ok(())
        }
    };
    let lba = |s: &str| unsigned(s, i64::from(u32::MAX)).map(|v| v as u32);
    let count = |s: &str| match unsigned(s, i64::from(u32::MAX))? {
        0 => Err("a block count of 0".to_string()),
        v => Ok(v as u32),
    };
    Ok(match w[1] {
        "plug" | "unplug" => {
            exactly(2)?;
            Input::UsbCable {
                plugged: w[1] == "plug",
            }
        }
        "msc" => {
            need(3)?;
            match w[2] {
                "write" => {
                    need(5)?;
                    exactly(6)?;
                    Input::MscWrite {
                        lba: lba(w[3])?,
                        path: w[4].to_string(),
                        blocks: w.get(5).map(|b| count(b)).transpose()?,
                    }
                }
                "read" => {
                    need(6)?;
                    exactly(6)?;
                    Input::MscRead {
                        lba: lba(w[3])?,
                        blocks: count(w[4])?,
                        name: output_name(w[5])?,
                    }
                }
                "dump" => {
                    need(4)?;
                    exactly(4)?;
                    Input::MscDump {
                        name: output_name(w[3])?,
                    }
                }
                "eject" => {
                    exactly(3)?;
                    Input::MscEject
                }
                o => return Err(format!("unknown usb msc event {o}")),
            }
        }
        "cdc" => {
            need(4)?;
            match w[2] {
                "send" => {
                    let bytes = hex_bytes(&w[3..])?;
                    Input::CdcSend { bytes }
                }
                "sendfile" => {
                    exactly(4)?;
                    Input::CdcSendFile {
                        path: w[3].to_string(),
                    }
                }
                o => return Err(format!("unknown usb cdc event {o}")),
            }
        }
        "reset" => {
            exactly(2)?;
            Input::UsbReset
        }
        "midi" => {
            need(3)?;
            Input::UsbMidi {
                bytes: hex_bytes(&w[2..])?,
            }
        }
        "config" => {
            need(3)?;
            exactly(3)?;
            Input::UsbConfig {
                value: unsigned(w[2], 255).map(|v| v as u8)?,
            }
        }
        o => return Err(format!("unknown usb event {o}")),
    })
}

/// Make the host paths of `events` (`usb msc write`, `usb cdc sendfile`) that are relative
/// absolute against `base` (the script's directory), so a recorded run replays from anywhere.
/// A path the script format cannot carry (whitespace or `#` in it) is an error.
///
/// Only a path with neither a root nor a prefix (`blocks.bin`, `sub/x.bin`, `../x.bin`) is
/// taken from `base`; one with a root or a drive (`/abs/x.bin`, and on Windows `C:\x.bin`,
/// `C:/x.bin`, `\x.bin`) is kept as written. `/` separates a script's path components on
/// every host. On Windows, where `\` does too, the relative part is joined with `\`, so the
/// resolved path (and the `inputs.txt` echo of it) has the host's separators throughout the
/// part the script wrote. On other hosts the result is `base.join(path)`.
pub fn resolve_paths(events: &mut [Event], base: &std::path::Path) -> Result<(), String> {
    for e in events {
        if let Input::MscWrite { path, .. } | Input::CdcSendFile { path } = &mut e.input {
            let p = std::path::Path::new(path.as_str());
            if !p.has_root()
                && !matches!(p.components().next(), Some(std::path::Component::Prefix(_)))
            {
                *path = if cfg!(windows) {
                    base.join(path.replace('/', "\\"))
                } else {
                    base.join(p)
                }
                .to_string_lossy()
                .into_owned();
            }
            if path.contains(|c: char| c.is_whitespace() || c == '#') {
                return Err(format!(
                    "{path}: a script's file path cannot hold whitespace or `#`"
                ));
            }
        }
    }
    Ok(())
}

/// Parse a script. Events come out in time order; events at the same time keep file order.
pub fn parse(text: &str) -> Result<Vec<Event>, ScriptError> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        let err = |msg: String| ScriptError { line: i + 1, msg };
        if w.len() < 2 {
            return Err(err("a line is <time> <event> [args]".into()));
        }
        let at_ns = parse_time(w[0]).map_err(err)?;
        let input = parse_line(&w[1..]).map_err(err)?;
        out.push(Event { at_ns, input });
    }
    out.sort_by_key(|e| e.at_ns);
    Ok(out)
}

/// Write events in the script format (times in ns), so a recorded session replays as it was.
pub fn format(events: &[Event]) -> String {
    let mut s = String::new();
    for e in events {
        let _ = write!(s, "{}ns ", e.at_ns);
        let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let _ = match &e.input {
            Input::Key { index, down } => {
                writeln!(s, "key {index} {}", if *down { "down" } else { "up" })
            }
            Input::Ctl { index, value } => writeln!(s, "ctl {index} {value}"),
            Input::Power { mode } => writeln!(s, "power 0x{mode:02x}"),
            Input::Battery(b) => writeln!(
                s,
                "battery {} {} {} {} {}",
                b.state, b.charge, b.temp_c, b.current_ma, b.mv
            ),
            Input::KeyStatus(k) => writeln!(s, "keystatus {}", hex(k)),
            Input::PsocRaw { id, data } => writeln!(s, "psoc 0x{id:02x} {}", hex(data)),
            Input::NordicRaw { id, data } => writeln!(s, "nordic 0x{id:02x} {}", hex(data)),
            Input::BleConnect { port } => writeln!(s, "ble connect {port}"),
            Input::BleDisconnect { port } => writeln!(s, "ble disconnect {port}"),
            Input::BleMidi { port, bytes } => writeln!(s, "ble midi {port} {}", hex(bytes)),
            Input::BleGreet { flag } => writeln!(s, "ble greet {flag:02x}"),
            Input::UsbCable { plugged } => {
                writeln!(s, "usb {}", if *plugged { "plug" } else { "unplug" })
            }
            Input::MscWrite { lba, path, blocks } => match blocks {
                Some(n) => writeln!(s, "usb msc write {lba} {path} {n}"),
                None => writeln!(s, "usb msc write {lba} {path}"),
            },
            Input::MscRead { lba, blocks, name } => {
                writeln!(s, "usb msc read {lba} {blocks} {name}")
            }
            Input::MscDump { name } => writeln!(s, "usb msc dump {name}"),
            Input::CdcSend { bytes } => writeln!(s, "usb cdc send {}", hex(bytes)),
            Input::CdcSendFile { path } => writeln!(s, "usb cdc sendfile {path}"),
            Input::MscEject => writeln!(s, "usb msc eject"),
            Input::UsbReset => writeln!(s, "usb reset"),
            Input::UsbConfig { value } => writeln!(s, "usb config {value}"),
            Input::UsbMidi { bytes } => writeln!(s, "usb midi {}", hex(bytes)),
            Input::Reset(ResetKind::System) => writeln!(s, "reset system"),
            Input::Reset(ResetKind::Hardware) => writeln!(s, "reset hardware"),
            Input::Reset(ResetKind::PowerCycle) => writeln!(s, "power cycle"),
        };
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_event_and_round_trips() {
        let text = "\
# a session
0 power active
1500ms key 0x37 down      # SHIFT
1500ms key 6 down
2s key 6 up
2s enc 0 -3
2100us knob 2 40000
3s ctl 5 -100
4s battery charging 87 31 -420 4012
5s keystatus 0000000100000000
5s psoc 0x99 0102
6s ble connect 2
6s ble midi 2 903c64
7s ble greet
7s nordic 0x0a
";
        let ev = parse(text).unwrap();
        assert_eq!(ev.len(), 14);
        assert_eq!(ev[0].input, Input::Power { mode: 0x10 });
        assert_eq!(
            ev[1],
            Event {
                at_ns: 2_100_000,
                input: Input::Ctl {
                    index: 10,
                    value: 40000
                }
            },
            "sorted by time"
        );
        assert_eq!(
            ev[2].input,
            Input::Key {
                index: 0x37,
                down: true
            }
        );
        assert_eq!(
            ev[5].input,
            Input::Ctl {
                index: 1,
                value: (-3i16) as u16
            }
        );
        assert_eq!(ev[13].input.target(), Target::Nordic);
        let again = parse(&format(&ev)).unwrap();
        assert_eq!(again, ev);
        for e in &ev {
            let (id, d) = e.input.to_inject();
            assert_eq!(
                Input::from_inject(e.input.target(), id, &d).as_ref(),
                Some(&e.input)
            );
        }
    }

    #[test]
    fn usb_events_parse_and_round_trip() {
        let text = "\
1s usb plug
2s usb msc write 0x800 blocks.bin
2s usb msc write 16 /abs/b.bin 4
3s usb msc read 0x800 16 back.bin
4s usb msc dump lun.bin
5s usb cdc send 02 41 0a
5s usb cdc sendfile cmd.bin
6s usb unplug
7s usb midi 90 3c 64
";
        let mut ev = parse(text).unwrap();
        assert_eq!(ev.len(), 9);
        assert_eq!(
            ev[8].input,
            Input::UsbMidi {
                bytes: vec![0x90, 0x3c, 0x64]
            }
        );
        assert!(parse("0 usb midi").is_err(), "usb midi needs bytes");
        assert_eq!(ev[0].input, Input::UsbCable { plugged: true });
        assert_eq!(
            ev[1].input,
            Input::MscWrite {
                lba: 0x800,
                path: "blocks.bin".into(),
                blocks: None
            }
        );
        assert_eq!(
            ev[3].input,
            Input::MscRead {
                lba: 0x800,
                blocks: 16,
                name: "back.bin".into()
            }
        );
        assert_eq!(
            ev[5].input,
            Input::CdcSend {
                bytes: vec![2, 0x41, 0x0a]
            }
        );
        assert!(ev.iter().all(|e| e.input.target() == Target::Usb));
        resolve_paths(&mut ev, std::path::Path::new("/s")).unwrap();
        // The relative path is joined to the base with the host's separator.
        let joined = if cfg!(windows) {
            "/s\\blocks.bin"
        } else {
            "/s/blocks.bin"
        };
        assert_eq!(
            ev[1].input,
            Input::MscWrite {
                lba: 0x800,
                path: joined.into(),
                blocks: None
            }
        );
        assert_eq!(
            ev[2].input,
            Input::MscWrite {
                lba: 16,
                path: "/abs/b.bin".into(),
                blocks: Some(4)
            },
            "an absolute path stays"
        );
        assert_eq!(parse(&format(&ev)).unwrap(), ev);
        for e in &ev {
            let (id, d) = e.input.to_inject();
            assert_eq!(
                Input::from_inject(Target::Usb, id, &d).as_ref(),
                Some(&e.input)
            );
        }
        // `/` separates a relative path's components on every host; on Windows they are
        // joined with `\`.
        let mut nested = parse("0 usb cdc sendfile sub/../c.bin").unwrap();
        resolve_paths(&mut nested, std::path::Path::new("/s")).unwrap();
        let nested_path = if cfg!(windows) {
            "/s\\sub\\..\\c.bin"
        } else {
            "/s/sub/../c.bin"
        };
        assert_eq!(
            nested[0].input,
            Input::CdcSendFile {
                path: nested_path.into()
            }
        );
        assert_eq!(parse(&format(&nested)).unwrap(), nested);
        let mut spaced = parse("0 usb cdc sendfile a.bin").unwrap();
        assert!(resolve_paths(&mut spaced, std::path::Path::new("/x y")).is_err());
    }

    /// `usb msc eject`, `usb reset`, `usb config <n>` parse, go to the USB host, and round-trip
    /// through the record/replay writer and the injection encoding.
    #[test]
    fn usb_eject_reset_and_config_parse_and_round_trip() {
        let text = "\
1s usb msc eject
2s usb reset
3s usb config 1
3500ms usb config 0
4s usb config 0xff
";
        let ev = parse(text).unwrap();
        let inputs: Vec<Input> = ev.iter().map(|e| e.input.clone()).collect();
        assert_eq!(
            inputs,
            [
                Input::MscEject,
                Input::UsbReset,
                Input::UsbConfig { value: 1 },
                Input::UsbConfig { value: 0 },
                Input::UsbConfig { value: 255 },
            ]
        );
        assert_eq!(ev[3].at_ns, 3_500_000_000);
        assert!(ev.iter().all(|e| e.input.target() == Target::Usb));
        let written = format(&ev);
        assert_eq!(
            written,
            "1000000000ns usb msc eject\n2000000000ns usb reset\n3000000000ns usb config 1\n\
             3500000000ns usb config 0\n4000000000ns usb config 255\n"
        );
        assert_eq!(parse(&written).unwrap(), ev);
        for e in &ev {
            let (id, d) = e.input.to_inject();
            assert_eq!(
                Input::from_inject(Target::Usb, id, &d).as_ref(),
                Some(&e.input)
            );
        }
        for bad in [
            "0 usb msc eject now",
            "0 usb reset 1",
            "0 usb config",
            "0 usb config 256",
            "0 usb config -1",
            "0 usb config 1 2",
            "0 usb config x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn usb_event_errors() {
        for bad in [
            "0 usb",
            "0 usb plug now",
            "0 usb msc read 0 16 ../x.bin",
            "0 usb msc read 0 16 dir/x.bin",
            "0 usb msc read 0 0 x.bin",
            "0 usb msc write 0",
            "0 usb msc dump",
            "0 usb msc format",
            "0 usb cdc send",
            "0 usb cdc send 0g",
            "0 usb hub",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    /// `reset system`, `reset hardware` and `power cycle` go to the board and round-trip through
    /// the script text and the injection form; `power <mode>` stays the PSoC's.
    #[test]
    fn reset_events_parse_and_round_trip() {
        let ev =
            parse("1s reset system\n2s power cycle\n3s reset hardware\n4s power off\n").unwrap();
        assert_eq!(ev[0].input, Input::Reset(ResetKind::System));
        assert_eq!(ev[1].input, Input::Reset(ResetKind::PowerCycle));
        assert_eq!(ev[2].input, Input::Reset(ResetKind::Hardware));
        assert_eq!(ev[3].input, Input::Power { mode: 0x14 });
        assert!(ev[..3].iter().all(|e| e.input.target() == Target::Board));
        assert_eq!(parse(&format(&ev)).unwrap(), ev);
        for e in &ev[..3] {
            let (id, d) = e.input.to_inject();
            assert_eq!(
                Input::from_inject(Target::Board, id, &d).as_ref(),
                Some(&e.input)
            );
        }
        for bad in [
            "0 reset",
            "0 reset core",
            "0 reset system now",
            "0 power cycle twice",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn errors_name_the_line() {
        let e = parse("0 key 72 down").unwrap_err();
        assert_eq!(e.line, 1);
        assert!(e.msg.contains("out of range"), "{e}");
        assert_eq!(parse("\n\n1x key 1 down").unwrap_err().line, 3);
        assert!(parse("0 frobnicate").is_err());
        assert!(parse("0 key 1 sideways").is_err());
    }
}
