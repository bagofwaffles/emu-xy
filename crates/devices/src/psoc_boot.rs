//! The PSoC's own bootloader behind the PSoC peer: the raw bootloader-host packet protocol on UART0
//! that reprograms the PSoC's application, its entry from the application, the return and the
//! greeting after it ([`crate::psoc::PsocPeer`] runs it; `[psoc]` in the board file,
//! `docs/board.md` "The PSoC's bootloader").
//!
//! **The protocol is Cypress's published bootloader-host protocol**, not the TE firmware's:
//!
//! - AN68272 ("PSoC 3, PSoC 4, and PSoC 5LP UART Bootloader", Cypress document 001-68272
//!   Rev. *O), §"Bootloading Packet Format" (Figure 36) and Tables 10 and 11 (pp. 34–35): a
//!   packet is `01 | code | n (2, LSB first) | n data bytes | check (2, LSB first) | 17` in
//!   both directions, a response carrying a status code where a command carries its code; the
//!   check is "a basic summation (2's complement) or CRC-16"; the commands `0x31` verify
//!   checksum (a non-zero byte for a valid application), `0x32` get flash size (first and last
//!   row of the array), `0x37` send data (buffered for the program row), `0x38` enter
//!   bootloader (silicon id 4, silicon revision 1, bootloader version 3), `0x39` program row
//!   (the last chunk of the row with it), `0x3A` verify row (the row's checksum, 1 byte),
//!   `0x3B` exit bootloader ("not acknowledged"); the status codes `0x00` success, `0x03`
//!   length, `0x04` data, `0x05` command not recognized, `0x08` checksum, `0x09` array, `0x0A`
//!   row, `0x0F` unknown. The `.cyacd` text format (header: silicon id 4, silicon revision 1,
//!   checksum type 1; rows: array 1, row 2, length 2, data, line checksum 1) is the same note's
//!   §"Bootloadable file format".
//! - Cypress's bootloader host sources (`cybtldr_utils.h`, `cybtldr_command.c`,
//!   `cybtldr_api2.c`, Copyright 2011–2012 Cypress Semiconductor; read, nothing copied): the
//!   status `0x01` is "the provided key does not match the expected value"; the sum check is
//!   the 16-bit two's complement of the byte sum; the CRC check is CRC-16 with the reflected
//!   polynomial `0x8408`, initial value `0xFFFF`, complemented, then its two bytes swapped
//!   (CRC-16/X-25 byte-swapped: `90 6E` on the wire for the bytes `123456789`); the enter reply's
//!   silicon id and bootloader version are little-endian; and the host expects verify row to
//!   return `(line checksum + array + row bytes + length bytes) mod 256`, which for a
//!   well-formed `.cyacd` line is the two's complement of the sum of the row's data bytes.
//!   That is the row check this model returns.
//!
//! What waffle-boot's interface fixes beyond the public documents (terms from its spec S-07 §11,
//! S-07.080–086): the entry by the framed message `0xEE {}` and its delay, the 6-byte key in the
//! enter packet (the Bootloader component's optional security key), the exit packet `01 3B 00 00 C4
//! FF 17` honoured whatever the check variant, the return delay and the greeting `0x05` after it,
//! and the behaviours ([`Behaviour`]). Where AN68272 says "all the commands are ignored until
//! [enter] is received" the request asks for an error status; `[psoc] before_enter`
//! ([`BeforeEnter`]) chooses, and the error is `0x0F` (unknown error: Table 11 has no status for
//! it).
//!
//! The bootloader speaks only when spoken to, and answers each packet a reply delay after its
//! last byte (the peers' 50 µs), all at once (the UART model's frames arrive at one guest
//! time, `devices::uart`). Its state ([`BootState`]) is in the peer's snapshot; the
//! observation ([`BootView`]: `psoc.log` and `psoc_rows.cyacd`) is an output and never read
//! back.

use cpu_api::snap::{SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// A packet's first byte.
pub const SOP: u8 = 0x01;
/// A packet's last byte.
pub const EOP: u8 = 0x17;
/// The exit packet with the sum check, as S-07.082 writes it.
pub const EXIT_PACKET: [u8; 7] = [0x01, 0x3b, 0x00, 0x00, 0xc4, 0xff, 0x17];
/// The framed message from the master that starts the bootloader (S-07.080).
pub const ID_ENTER_BOOTLOADER: u8 = 0xee;
/// The application's greeting id (sent after the return, S-07.085).
pub const ID_GREETING: u8 = 0x05;
/// The longest data a packet may announce; a longer one is answered [`status::ERR_LENGTH`]
/// at once (assumed: the master's packets are at most 62 bytes, S-07.082).
pub const MAX_DATA: usize = 512;
/// The longest row the send-data buffer collects before [`status::ERR_LENGTH`] (assumed).
pub const MAX_ROW: usize = 4096;
/// `[psoc] enter_ms`'s default (waffle-boot's interface: "default under 250 ms").
pub const DEFAULT_ENTER_MS: u64 = 200;
/// `[psoc] return_ms`'s default (S-07.085's `backplane_ok` greets 300 ms after the switch).
pub const DEFAULT_RETURN_MS: u64 = 300;
/// `[psoc] bl_version`'s default: major version 1 in the top byte (assumed; S-07.083 step 1
/// accepts a last byte `01`).
pub const DEFAULT_BL_VERSION: u32 = 0x01_0000;

/// Command codes (AN68272 Table 10).
pub mod cmd {
    /// Verify application checksum.
    pub const VERIFY_CHECKSUM: u8 = 0x31;
    /// Get flash size.
    pub const GET_FLASH_SIZE: u8 = 0x32;
    /// Send data.
    pub const SEND_DATA: u8 = 0x37;
    /// Enter bootloader.
    pub const ENTER: u8 = 0x38;
    /// Program row.
    pub const PROGRAM_ROW: u8 = 0x39;
    /// Verify row.
    pub const VERIFY_ROW: u8 = 0x3a;
    /// Exit bootloader.
    pub const EXIT: u8 = 0x3b;
}

/// Status codes (AN68272 Table 11; `ERR_KEY` from Cypress's host sources).
pub mod status {
    /// Success.
    pub const SUCCESS: u8 = 0x00;
    /// The key does not match.
    pub const ERR_KEY: u8 = 0x01;
    /// The data length is outside the expected range.
    pub const ERR_LENGTH: u8 = 0x03;
    /// The data is not in the proper form (here: the last byte is not `17`).
    pub const ERR_DATA: u8 = 0x04;
    /// The command is not recognized (and `fail-status`'s status).
    pub const ERR_CMD: u8 = 0x05;
    /// The packet's check does not match.
    pub const ERR_CHECKSUM: u8 = 0x08;
    /// The flash array id is not valid.
    pub const ERR_ARRAY: u8 = 0x09;
    /// The flash row number is not valid.
    pub const ERR_ROW: u8 = 0x0a;
    /// An unknown error (here: a command before enter, with `before_enter = "error"`).
    pub const ERR_UNK: u8 = 0x0f;
}

/// The packets' check (`[psoc] check`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Check {
    /// `(−Σ bytes) mod 2^16`.
    #[default]
    Sum,
    /// CRC-16/X-25 with its two bytes swapped.
    Crc,
}

impl Check {
    /// `sum` or `crc`.
    pub fn parse(s: &str) -> Result<Check, String> {
        match s {
            "sum" => Ok(Check::Sum),
            "crc" => Ok(Check::Crc),
            _ => Err(format!("check `{s}`: `sum` or `crc`")),
        }
    }

    /// The text [`Check::parse`] reads.
    pub fn name(self) -> &'static str {
        match self {
            Check::Sum => "sum",
            Check::Crc => "crc",
        }
    }

    /// The check of `bytes` (from `01` to the last data byte), sent least significant byte
    /// first.
    pub fn of(self, bytes: &[u8]) -> u16 {
        match self {
            Check::Sum => {
                let s = bytes
                    .iter()
                    .fold(0u16, |s, &b| s.wrapping_add(u16::from(b)));
                s.wrapping_neg()
            }
            Check::Crc => crc16_x25(bytes).swap_bytes(),
        }
    }
}

/// CRC-16/X-25: reflected polynomial `0x8408`, initial `0xFFFF`, complemented (check value
/// `0x906E` for `123456789`).
pub fn crc16_x25(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A packet: `01 code n data check 17`.
pub fn packet(code: u8, data: &[u8], check: Check) -> Vec<u8> {
    let n = data.len() as u16;
    let mut p = Vec::with_capacity(data.len() + 7);
    p.extend_from_slice(&[SOP, code, n as u8, (n >> 8) as u8]);
    p.extend_from_slice(data);
    let c = check.of(&p);
    p.extend_from_slice(&[c as u8, (c >> 8) as u8, EOP]);
    p
}

/// The row check verify row returns: the two's complement of the 8-bit sum of the row's bytes.
pub fn row_check(row: &[u8]) -> u8 {
    row.iter()
        .fold(0u8, |s, &b| s.wrapping_add(b))
        .wrapping_neg()
}

/// What the bootloader does (`[psoc] behaviour`; module doc).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Behaviour {
    /// No bootloader: the plain application peer, byte for byte.
    #[default]
    None,
    /// The bootloader as described.
    Answer,
    /// The first N enter packets get no reply.
    EnterLate(u32),
    /// The R-th verify row (from 1) gets a wrong row check.
    FailVerify(u32),
    /// The first command with this code gets status `05`.
    FailStatus(u8),
    /// Verify application checksum answers `00`.
    InvalidApp,
    /// No greeting after the return.
    NoGreet,
}

impl Behaviour {
    /// `none`, `answer`, `enter-late N`, `fail-verify R`, `fail-status C` (C a byte, hex with
    /// `0x` or decimal), `invalid-app`, `no-greet`.
    pub fn parse(s: &str) -> Result<Behaviour, String> {
        let w: Vec<&str> = s.split_whitespace().collect();
        let count = |what: &str, n: &str| -> Result<u32, String> {
            match n.parse::<u32>() {
                Ok(n) if n >= 1 => Ok(n),
                _ => Err(format!("{what} `{n}`: a count from 1")),
            }
        };
        Ok(match w.as_slice() {
            ["none"] => Behaviour::None,
            ["answer"] => Behaviour::Answer,
            ["invalid-app"] => Behaviour::InvalidApp,
            ["no-greet"] => Behaviour::NoGreet,
            ["enter-late", n] => Behaviour::EnterLate(count("enter-late", n)?),
            ["fail-verify", n] => Behaviour::FailVerify(count("fail-verify", n)?),
            ["fail-status", c] => Behaviour::FailStatus(
                parse_num(c)
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or_else(|| format!("fail-status `{c}`: a command code byte"))?,
            ),
            _ => {
                return Err(format!(
                    "unknown PSoC behaviour `{s}` (none, answer, enter-late N, fail-verify R, \
                     fail-status C, invalid-app, no-greet)"
                ))
            }
        })
    }

    /// The text [`Behaviour::parse`] reads.
    pub fn name(self) -> String {
        match self {
            Behaviour::None => "none".into(),
            Behaviour::Answer => "answer".into(),
            Behaviour::EnterLate(n) => format!("enter-late {n}"),
            Behaviour::FailVerify(n) => format!("fail-verify {n}"),
            Behaviour::FailStatus(c) => format!("fail-status 0x{c:02x}"),
            Behaviour::InvalidApp => "invalid-app".into(),
            Behaviour::NoGreet => "no-greet".into(),
        }
    }
}

/// What a command before a successful enter gets (`[psoc] before_enter`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BeforeEnter {
    /// Status [`status::ERR_UNK`] (waffle-boot's interface).
    #[default]
    Error,
    /// No reply (AN68272 Table 10: "all the commands are ignored until this command is
    /// received").
    None,
}

impl BeforeEnter {
    /// `error` or `none`.
    pub fn parse(s: &str) -> Result<BeforeEnter, String> {
        match s {
            "error" => Ok(BeforeEnter::Error),
            "none" => Ok(BeforeEnter::None),
            _ => Err(format!("before_enter `{s}`: `error` or `none`")),
        }
    }

    /// The text [`BeforeEnter::parse`] reads.
    pub fn name(self) -> &'static str {
        match self {
            BeforeEnter::Error => "error",
            BeforeEnter::None => "none",
        }
    }
}

/// A number written decimal or `0x` hex.
pub fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim().replace('_', "");
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// Bytes written as hex: either one run of hex digits (`"010203040506"`) or tokens separated
/// by commas, colons or spaces, each hex with or without `0x` (`"0x01,0x02,..."`, the form of
/// waffle-boot's `OPXY_PSOC_KEY`).
pub fn parse_hex_bytes(s: &str) -> Option<Vec<u8>> {
    let tokens: Vec<&str> = s
        .split(|c: char| c == ',' || c == ':' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    let hex = |t: &str| -> Option<Vec<u8>> {
        let t = t
            .strip_prefix("0x")
            .or_else(|| t.strip_prefix("0X"))
            .unwrap_or(t);
        if t.is_empty() || !t.is_ascii() {
            return None;
        }
        if tokens.len() > 1 {
            return u8::from_str_radix(t, 16).ok().map(|b| vec![b]);
        }
        if !t.len().is_multiple_of(2) {
            return None;
        }
        (0..t.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok())
            .collect()
    };
    let mut out = Vec::new();
    for t in &tokens {
        out.extend(hex(t)?);
    }
    Some(out)
}

/// A `.cyacd` file (text format version 0): the header and the rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cyacd {
    /// The silicon id (the header's first four bytes, big-endian in the text).
    pub silicon_id: u32,
    /// The silicon revision.
    pub silicon_rev: u8,
    /// The checksum type (0 sum, 1 CRC).
    pub check_type: u8,
    /// The rows by (array, row).
    pub rows: BTreeMap<(u8, u16), Vec<u8>>,
}

impl Cyacd {
    /// Parse the text: a header of 12 hex digits, then lines `:AARRRRLLLL<data>CC`; `\r` is
    /// ignored, and empty lines and lines starting with `#` are skipped. A row named twice keeps
    /// its last data. The line checks are not checked (a wrong one is the host's to find).
    pub fn parse(text: &str) -> Result<Cyacd, String> {
        let mut lines = text
            .split('\n')
            .map(|l| l.trim_end_matches('\r').trim())
            .enumerate()
            .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'));
        let (_, head) = lines.next().ok_or(".cyacd: empty")?;
        let h = parse_hex_bytes(head)
            .filter(|h| h.len() == 6 && head.len() == 12)
            .ok_or(".cyacd: the header is not 12 hex digits")?;
        let mut c = Cyacd {
            silicon_id: u32::from_be_bytes([h[0], h[1], h[2], h[3]]),
            silicon_rev: h[4],
            check_type: h[5],
            rows: BTreeMap::new(),
        };
        for (no, l) in lines {
            let bad = || format!(".cyacd line {}: not a row line", no + 1);
            let hex = l.strip_prefix(':').ok_or_else(bad)?;
            if hex.contains(|c: char| !c.is_ascii_hexdigit()) {
                return Err(bad());
            }
            let b = parse_hex_bytes(hex).ok_or_else(bad)?;
            if b.len() < 6 {
                return Err(bad());
            }
            let len = usize::from(u16::from_be_bytes([b[3], b[4]]));
            if b.len() != len + 6 {
                return Err(format!(
                    ".cyacd line {}: length {len} but {} data bytes",
                    no + 1,
                    b.len() - 6
                ));
            }
            c.rows.insert(
                (b[0], u16::from_be_bytes([b[1], b[2]])),
                b[5..5 + len].to_vec(),
            );
        }
        if c.rows.is_empty() {
            return Err(".cyacd: no row line".into());
        }
        Ok(c)
    }

    /// The text in the same format, rows in (array, row) order, each line ended by `\n`, the
    /// line check the two's complement of the sum of the line's bytes.
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "{:08X}{:02X}{:02X}\n",
            self.silicon_id, self.silicon_rev, self.check_type
        );
        for (&(a, r), d) in &self.rows {
            let mut b = vec![a, (r >> 8) as u8, r as u8];
            b.extend_from_slice(&(d.len() as u16).to_be_bytes());
            b.extend_from_slice(d);
            let cc = row_check(&b);
            s.push(':');
            for x in b.iter().chain(std::iter::once(&cc)) {
                s.push_str(&format!("{x:02X}"));
            }
            s.push('\n');
        }
        s
    }
}

/// The bootloader's configuration (`[psoc]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootConfig {
    /// `behaviour`.
    pub behaviour: Behaviour,
    /// `key`: the 6-byte key the enter packet must carry.
    pub key: [u8; 6],
    /// `silicon_id`, reported little-endian by enter.
    pub silicon_id: u32,
    /// `silicon_rev`.
    pub silicon_rev: u8,
    /// `bl_version`, 24 bits, reported little-endian (its top byte last).
    pub bl_version: u32,
    /// `arrays`: the first and last row get flash size reports, by array id. Program and
    /// verify row check a listed array's range; an unlisted array below `0x40` is
    /// [`status::ERR_ARRAY`], one at `0x40` or above (Cypress's EEPROM arrays) takes any row.
    pub arrays: BTreeMap<u8, (u16, u16)>,
    /// `check`.
    pub check: Check,
    /// `enter_ms`, ns: from `0xEE` to the bootloader answering.
    pub enter_ns: u64,
    /// `return_ms`, ns: from the exit to the application's greeting.
    pub return_ns: u64,
    /// `application`: what the application should be; verify application checksum is valid
    /// when every row of it is programmed with its bytes.
    pub application: Option<Cyacd>,
    /// `app_valid`: forces verify application checksum's answer.
    pub app_valid: Option<bool>,
    /// `version`: when given, the application answers `0x09` with `0x0a {sw_version:<v>}`.
    pub version: Option<String>,
    /// `before_enter`.
    pub before_enter: BeforeEnter,
}

impl Default for BootConfig {
    fn default() -> Self {
        BootConfig {
            behaviour: Behaviour::None,
            key: [0; 6],
            silicon_id: 0,
            silicon_rev: 0,
            bl_version: DEFAULT_BL_VERSION,
            arrays: BTreeMap::new(),
            check: Check::Sum,
            enter_ns: DEFAULT_ENTER_MS * 1_000_000,
            return_ns: DEFAULT_RETURN_MS * 1_000_000,
            application: None,
            app_valid: None,
            version: None,
            before_enter: BeforeEnter::Error,
        }
    }
}

impl BootConfig {
    /// Parse `arrays`: entries `ARRAY:FIRST-LAST` separated by commas or spaces, each number
    /// decimal or `0x` hex (`"0x00:0x0000-0x01ff, 0x01:0-255"`).
    pub fn parse_arrays(s: &str) -> Result<BTreeMap<u8, (u16, u16)>, String> {
        let mut m = BTreeMap::new();
        for e in s
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|e| !e.is_empty())
        {
            let bad = || format!("arrays entry `{e}`: ARRAY:FIRST-LAST");
            let (a, r) = e.split_once(':').ok_or_else(bad)?;
            let (f, l) = r.split_once('-').ok_or_else(bad)?;
            let a = parse_num(a).and_then(|v| u8::try_from(v).ok());
            let f = parse_num(f).and_then(|v| u16::try_from(v).ok());
            let l = parse_num(l).and_then(|v| u16::try_from(v).ok());
            match (a, f, l) {
                (Some(a), Some(f), Some(l)) if f <= l => {
                    if m.insert(a, (f, l)).is_some() {
                        return Err(format!("arrays: array {a:#04x} given twice"));
                    }
                }
                _ => return Err(bad()),
            }
        }
        Ok(m)
    }

    /// `arrays` as [`BootConfig::parse_arrays`] reads it.
    pub fn arrays_text(&self) -> String {
        self.arrays
            .iter()
            .map(|(a, (f, l))| format!("0x{a:02x}:0x{f:04x}-0x{l:04x}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The enter reply's data.
    fn enter_data(&self) -> Vec<u8> {
        let mut d = self.silicon_id.to_le_bytes().to_vec();
        d.push(self.silicon_rev);
        d.extend_from_slice(&self.bl_version.to_le_bytes()[..3]);
        d
    }
}

/// The observation: `psoc.log` lines and the rows as programmed. An output only, kept across
/// a Blackfin reset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootOut {
    /// `<ns> <text>` lines.
    pub log: Vec<String>,
    /// Every row programmed since power-on, as last programmed.
    pub rows: BTreeMap<(u8, u16), Vec<u8>>,
    /// The header of [`BootOut::rows_text`]: the configured silicon id, revision and check
    /// (0 sum, 1 CRC).
    pub header: (u32, u8, u8),
}

impl BootOut {
    /// The rows as a `.cyacd` text (`psoc_rows.cyacd`).
    pub fn rows_text(&self) -> String {
        Cyacd {
            silicon_id: self.header.0,
            silicon_rev: self.header.1,
            check_type: self.header.2,
            rows: self.rows.clone(),
        }
        .to_text()
    }
}

/// The front end's and the run's handle on [`BootOut`].
#[derive(Clone, Debug, Default)]
pub struct BootView(Rc<RefCell<BootOut>>);

impl BootView {
    /// A copy.
    pub fn get(&self) -> BootOut {
        self.0.borrow().clone()
    }

    /// Read without copying.
    pub fn with<T>(&self, f: impl FnOnce(&BootOut) -> T) -> T {
        f(&self.0.borrow())
    }

    pub(crate) fn note(&self, ns: u64, what: std::fmt::Arguments<'_>) {
        self.0.borrow_mut().log.push(format!("{ns} {what}"));
    }

    fn programmed(&self, key: (u8, u16), row: &[u8]) {
        self.0.borrow_mut().rows.insert(key, row.to_vec());
    }
}

/// The PSoC's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The application, on the framed link.
    Application,
    /// The bootloader, on raw bytes.
    Bootloader,
}

impl Mode {
    /// Its name in `psoc.log`.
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

/// The bootloader's state: what a snapshot keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootState {
    /// The mode in force.
    pub mode: Mode,
    /// A restart in progress: when it ends and the mode it ends in. The PSoC is off the link
    /// until then.
    pub change: Option<(u64, Mode)>,
    /// Bytes dropped during the restart in progress.
    dropped: u32,
    /// Bytes skipped before a packet's `01`, not yet logged.
    skipped: u32,
    /// The packet being received.
    acc: Vec<u8>,
    /// In the application: bytes that may be a raw exit packet between frames.
    exit_match: Vec<u8>,
    /// A successful enter since the bootloader started.
    entered: bool,
    /// The send-data bytes collected for the next program row.
    row_buf: Vec<u8>,
    /// Enter packets the running bootloader received since power-on.
    enters: u32,
    /// Verify-row commands answered since power-on.
    verifies: u32,
    /// `fail-status` has failed its command.
    fail_used: bool,
    /// The flash rows programmed since power-on.
    rows: BTreeMap<(u8, u16), Vec<u8>>,
}

impl Default for BootState {
    fn default() -> Self {
        BootState {
            mode: Mode::Application,
            change: None,
            dropped: 0,
            skipped: 0,
            acc: Vec::new(),
            exit_match: Vec::new(),
            entered: false,
            row_buf: Vec::new(),
            enters: 0,
            verifies: 0,
            fail_used: false,
            rows: BTreeMap::new(),
        }
    }
}

/// What one raw byte led to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RawOut {
    /// Reply packets, in order.
    pub replies: Vec<Vec<u8>>,
    /// An exit: the application restarts.
    pub exit: bool,
}

/// What a byte received in the application is, with the raw exit packet matcher.
#[derive(Debug, PartialEq, Eq)]
pub enum AppByte {
    /// Held: it may be part of an exit packet.
    Held,
    /// A whole raw exit packet: dropped.
    ExitIgnored,
    /// These bytes go to the frame splitter.
    Feed(Vec<u8>),
}

/// The bootloader: configuration, state and observation.
pub struct Bootloader {
    /// The configuration.
    pub cfg: BootConfig,
    /// The state.
    pub st: BootState,
    view: BootView,
}

impl Bootloader {
    /// At power-on: the application.
    pub fn new(cfg: BootConfig) -> Bootloader {
        let view = BootView::default();
        view.0.borrow_mut().header = (
            cfg.silicon_id,
            cfg.silicon_rev,
            u8::from(cfg.check == Check::Crc),
        );
        Bootloader {
            cfg,
            st: BootState::default(),
            view,
        }
    }

    /// The observation.
    pub fn view(&self) -> BootView {
        self.view.clone()
    }

    /// End a restart whose time has come.
    pub fn settle(&mut self, now: u64) {
        let Some((at, mode)) = self.st.change.filter(|&(at, _)| now >= at) else {
            return;
        };
        self.st.change = None;
        self.st.mode = mode;
        let n = std::mem::take(&mut self.st.dropped);
        if n == 0 {
            self.view.note(at, format_args!("mode {}", mode.name()));
        } else {
            self.view.note(
                at,
                format_args!("mode {}, {n} bytes dropped before it", mode.name()),
            );
        }
    }

    /// Restarting: off the link (call [`Bootloader::settle`] first).
    pub fn restarting(&self) -> bool {
        self.st.change.is_some()
    }

    /// A byte that arrived while restarting.
    pub fn drop_byte(&mut self) {
        self.st.dropped = self.st.dropped.saturating_add(1);
    }

    /// In the application: run the raw exit packet matcher on a byte. `between_frames` says
    /// whether the frame splitter holds no partial frame.
    pub fn app_byte(&mut self, now: u64, b: u8, between_frames: bool) -> AppByte {
        if self.st.exit_match.is_empty() && !(between_frames && b == SOP) {
            return AppByte::Feed(vec![b]);
        }
        self.st.exit_match.push(b);
        if !EXIT_PACKET.starts_with(&self.st.exit_match) {
            return AppByte::Feed(std::mem::take(&mut self.st.exit_match));
        }
        if self.st.exit_match.len() < EXIT_PACKET.len() {
            return AppByte::Held;
        }
        self.st.exit_match.clear();
        self.view
            .note(now, format_args!("raw exit packet ignored (application)"));
        AppByte::ExitIgnored
    }

    /// `0xEE {}` in the application: the bootloader starts `enter_ms` later.
    pub fn start(&mut self, now: u64) {
        let at = now + self.cfg.enter_ns;
        self.st.change = Some((at, Mode::Bootloader));
        self.st.exit_match.clear();
        self.view
            .note(now, format_args!("0xee, bootloader at {at}"));
    }

    /// The exit: the application restarts `return_ms` later.
    fn exit(&mut self, now: u64) {
        let at = now + self.cfg.return_ns;
        self.st.change = Some((at, Mode::Application));
        self.st.entered = false;
        self.st.row_buf.clear();
        self.st.acc.clear();
        if self.cfg.behaviour == Behaviour::NoGreet {
            self.view
                .note(now, format_args!("exit, application at {at}, no greeting"));
        } else {
            self.view.note(
                now,
                format_args!("exit, application at {at}, greeting at {at}"),
            );
        }
    }

    /// The greeting's time after the exit that [`Bootloader::raw_byte`] reported.
    pub fn greeting_at(&self) -> Option<u64> {
        match self.st.change {
            Some((at, Mode::Application)) if self.cfg.behaviour != Behaviour::NoGreet => Some(at),
            _ => None,
        }
    }

    /// A byte received by the running bootloader.
    pub fn raw_byte(&mut self, now: u64, b: u8) -> RawOut {
        let mut out = RawOut::default();
        let st = &mut self.st;
        if st.acc.is_empty() && b != SOP {
            st.skipped = st.skipped.saturating_add(1);
            return out;
        }
        if st.acc.is_empty() && st.skipped > 0 {
            let n = std::mem::take(&mut st.skipped);
            self.view
                .note(now, format_args!("{n} bytes before 01 skipped"));
        }
        let st = &mut self.st;
        st.acc.push(b);
        if st.acc.len() < 4 {
            return out;
        }
        let n = usize::from(u16::from_le_bytes([st.acc[2], st.acc[3]]));
        if n > MAX_DATA {
            let code = st.acc[1];
            st.acc.clear();
            let p = packet(status::ERR_LENGTH, &[], self.cfg.check);
            self.view.note(
                now,
                format_args!("packet {code:02x} len {n} status 03 (longer than {MAX_DATA})"),
            );
            out.replies.push(p);
            return out;
        }
        if st.acc.len() < n + 7 {
            return out;
        }
        let p = std::mem::take(&mut st.acc);
        self.packet(now, &p, &mut out);
        out
    }

    /// One whole packet.
    fn packet(&mut self, now: u64, p: &[u8], out: &mut RawOut) {
        let code = p[1];
        let n = p.len() - 7;
        let data = &p[4..4 + n];
        let got = u16::from_le_bytes([p[4 + n], p[5 + n]]);
        // the fields for psoc.log
        let what = {
            let mut s = format!("packet {code:02x}");
            if matches!(
                code,
                cmd::GET_FLASH_SIZE | cmd::PROGRAM_ROW | cmd::VERIFY_ROW
            ) && n >= 1
            {
                s += &format!(" array {:02x}", data[0]);
            }
            if matches!(code, cmd::PROGRAM_ROW | cmd::VERIFY_ROW) && n >= 3 {
                s += &format!(" row {:04x}", u16::from_le_bytes([data[1], data[2]]));
            }
            s + &format!(" len {n}")
        };
        let check = self.cfg.check;
        let mut reply = |st: u8, d: &[u8], view: &BootView, note: &str| {
            out.replies.push(packet(st, d, check));
            view.note(now, format_args!("{what} status {st:02x}{note}"));
        };
        let none = |view: &BootView, why: &str| {
            view.note(now, format_args!("{what} status none ({why})"));
        };
        if p[6 + n] != EOP {
            reply(status::ERR_DATA, &[], &self.view, " (last byte not 17)");
            return;
        }
        let exit_packet = p == EXIT_PACKET;
        if got != check.of(&p[..4 + n]) && !exit_packet {
            reply(status::ERR_CHECKSUM, &[], &self.view, " (check)");
            return;
        }
        if code == cmd::ENTER {
            self.st.enters += 1;
            if let Behaviour::EnterLate(k) = self.cfg.behaviour {
                if self.st.enters <= k {
                    let i = self.st.enters;
                    none(&self.view, &format!("enter-late, {i} of {k}"));
                    return;
                }
            }
        }
        if self.cfg.behaviour == Behaviour::FailStatus(code) && !self.st.fail_used {
            self.st.fail_used = true;
            reply(status::ERR_CMD, &[], &self.view, " (fail-status)");
            return;
        }
        if code == cmd::EXIT {
            self.view
                .note(now, format_args!("{what} status none (exit)"));
            self.exit(now);
            out.exit = true;
            return;
        }
        if code != cmd::ENTER && !self.st.entered {
            match self.cfg.before_enter {
                BeforeEnter::Error => reply(status::ERR_UNK, &[], &self.view, " (not entered)"),
                BeforeEnter::None => none(&self.view, "not entered"),
            }
            return;
        }
        let st = &mut self.st;
        match code {
            cmd::ENTER => {
                if n != 6 {
                    reply(status::ERR_LENGTH, &[], &self.view, "");
                } else if data != self.cfg.key {
                    reply(status::ERR_KEY, &[], &self.view, " (key)");
                } else {
                    st.entered = true;
                    st.row_buf.clear();
                    let d = self.cfg.enter_data();
                    reply(status::SUCCESS, &d, &self.view, "");
                }
            }
            cmd::GET_FLASH_SIZE => {
                if n != 1 {
                    reply(status::ERR_LENGTH, &[], &self.view, "");
                } else if let Some(&(f, l)) = self.cfg.arrays.get(&data[0]) {
                    let mut d = f.to_le_bytes().to_vec();
                    d.extend_from_slice(&l.to_le_bytes());
                    reply(status::SUCCESS, &d, &self.view, "");
                } else {
                    reply(status::ERR_ARRAY, &[], &self.view, "");
                }
            }
            cmd::SEND_DATA => {
                if st.row_buf.len() + n > MAX_ROW {
                    st.row_buf.clear();
                    reply(status::ERR_LENGTH, &[], &self.view, " (row buffer)");
                } else {
                    st.row_buf.extend_from_slice(data);
                    reply(status::SUCCESS, &[], &self.view, "");
                }
            }
            cmd::PROGRAM_ROW => {
                let buf = std::mem::take(&mut st.row_buf);
                if n < 3 {
                    reply(status::ERR_LENGTH, &[], &self.view, "");
                    return;
                }
                let key = (data[0], u16::from_le_bytes([data[1], data[2]]));
                match self.where_ok(key) {
                    Err(s) => reply(s, &[], &self.view, ""),
                    Ok(()) => {
                        let mut row = buf;
                        row.extend_from_slice(&data[3..]);
                        self.view.programmed(key, &row);
                        let len = row.len();
                        self.st.rows.insert(key, row);
                        reply(
                            status::SUCCESS,
                            &[],
                            &self.view,
                            &format!(" (row {len} bytes)"),
                        );
                    }
                }
            }
            cmd::VERIFY_ROW => {
                if n != 3 {
                    reply(status::ERR_LENGTH, &[], &self.view, "");
                    return;
                }
                let key = (data[0], u16::from_le_bytes([data[1], data[2]]));
                match self.where_ok(key) {
                    Err(s) => reply(s, &[], &self.view, ""),
                    Ok(()) => {
                        self.st.verifies += 1;
                        let k = self.st.verifies;
                        let c = row_check(self.st.rows.get(&key).map_or(&[][..], |r| r));
                        if self.cfg.behaviour == Behaviour::FailVerify(k) {
                            let w = c ^ 0xff;
                            reply(
                                status::SUCCESS,
                                &[w],
                                &self.view,
                                &format!(" check {w:02x} (fail-verify {k}, right {c:02x})"),
                            );
                        } else {
                            reply(
                                status::SUCCESS,
                                &[c],
                                &self.view,
                                &format!(" check {c:02x}"),
                            );
                        }
                    }
                }
            }
            cmd::VERIFY_CHECKSUM => {
                let v = u8::from(self.app_valid());
                reply(
                    status::SUCCESS,
                    &[v],
                    &self.view,
                    &format!(" valid {v:02x}"),
                );
            }
            _ => reply(status::ERR_CMD, &[], &self.view, " (unknown command)"),
        }
    }

    /// Whether an (array, row) may be programmed or verified.
    fn where_ok(&self, (a, r): (u8, u16)) -> Result<(), u8> {
        match self.cfg.arrays.get(&a) {
            Some(&(f, l)) if (f..=l).contains(&r) => Ok(()),
            Some(_) => Err(status::ERR_ROW),
            None if a >= 0x40 => Ok(()),
            None => Err(status::ERR_ARRAY),
        }
    }

    /// Verify application checksum's answer.
    fn app_valid(&self) -> bool {
        if self.cfg.behaviour == Behaviour::InvalidApp {
            return false;
        }
        if let Some(v) = self.cfg.app_valid {
            return v;
        }
        match &self.cfg.application {
            Some(app) => app
                .rows
                .iter()
                .all(|(k, want)| self.st.rows.get(k) == Some(want)),
            None => true,
        }
    }

    /// Serialize the state.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let s = &self.st;
        w.write_all(b"PBL1")?;
        w.put_u8(s.mode.code())?;
        match s.change {
            Some((at, m)) => {
                w.put_u8(1)?;
                w.put_u64(at)?;
                w.put_u8(m.code())?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u32(s.dropped)?;
        w.put_u32(s.skipped)?;
        w.put_bytes(&s.acc)?;
        w.put_bytes(&s.exit_match)?;
        w.put_u8(u8::from(s.entered))?;
        w.put_bytes(&s.row_buf)?;
        w.put_u32(s.enters)?;
        w.put_u32(s.verifies)?;
        w.put_u8(u8::from(s.fail_used))?;
        w.put_u32(s.rows.len() as u32)?;
        for (&(a, r), d) in &s.rows {
            w.put_u8(a)?;
            w.put_u16(r)?;
            w.put_bytes(d)?;
        }
        Ok(())
    }

    /// The inverse of [`Bootloader::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"PBL1", "psoc bootloader")?;
        let mode = Mode::from_code(r.get_u8()?);
        let change = if r.get_u8()? != 0 {
            let at = r.get_u64()?;
            Some((at, Mode::from_code(r.get_u8()?)))
        } else {
            None
        };
        let mut s = BootState {
            mode,
            change,
            dropped: r.get_u32()?,
            skipped: r.get_u32()?,
            acc: r.get_bytes(MAX_DATA + 7)?,
            exit_match: r.get_bytes(EXIT_PACKET.len())?,
            entered: r.get_u8()? != 0,
            row_buf: r.get_bytes(MAX_ROW)?,
            enters: r.get_u32()?,
            verifies: r.get_u32()?,
            fail_used: r.get_u8()? != 0,
            rows: BTreeMap::new(),
        };
        let n = r.get_u32()?;
        for _ in 0..n {
            let a = r.get_u8()?;
            let row = r.get_u16()?;
            s.rows.insert((a, row), r.get_bytes(MAX_ROW + MAX_DATA)?);
        }
        self.st = s;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check variants against their published values: CRC-16/X-25's check value `0x906E`
    /// for `123456789`, sent `90 6E` after the swap (S-07.082's example), and the sum variant
    /// of the exit packet, `C4 FF`.
    #[test]
    fn the_checks() {
        assert_eq!(crc16_x25(b"123456789"), 0x906e);
        let c = Check::Crc.of(b"123456789");
        assert_eq!([c as u8, (c >> 8) as u8], [0x90, 0x6e]);
        assert_eq!(packet(cmd::EXIT, &[], Check::Sum), EXIT_PACKET);
        assert_eq!(Check::Sum.of(&[0x01, 0x38, 0x06, 0x00]), 0xffc1);
        assert_eq!(row_check(&[1, 2, 3]), 0xfa);
        assert_eq!(row_check(&[]), 0);
    }

    #[test]
    fn behaviours_parse_and_name() {
        for s in [
            "none",
            "answer",
            "enter-late 2",
            "fail-verify 3",
            "fail-status 0x39",
            "invalid-app",
            "no-greet",
        ] {
            assert_eq!(Behaviour::parse(s).unwrap().name(), s);
        }
        assert_eq!(
            Behaviour::parse("fail-status 57").unwrap(),
            Behaviour::FailStatus(0x39)
        );
        for bad in ["loud", "enter-late 0", "fail-verify x", "fail-status 0x100"] {
            assert!(Behaviour::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hex_bytes_and_arrays() {
        let want = vec![1, 2, 3, 4, 5, 0xa6];
        for s in [
            "0102030405a6",
            "0x01,0x02,0x03,0x04,0x05,0xa6",
            "01 02 03 04 05 A6",
            "1:2:3:4:5:a6",
        ] {
            assert_eq!(parse_hex_bytes(s), Some(want.clone()), "{s}");
        }
        assert_eq!(parse_hex_bytes("012"), None);
        assert_eq!(parse_hex_bytes("0x100,1"), None);
        let a = BootConfig::parse_arrays("0x00:0x0010-0x00ff, 1:0-255").unwrap();
        assert_eq!(a.get(&0), Some(&(0x10, 0xff)));
        assert_eq!(a.get(&1), Some(&(0, 255)));
        let c = BootConfig {
            arrays: a,
            ..BootConfig::default()
        };
        assert_eq!(
            BootConfig::parse_arrays(&c.arrays_text()).unwrap(),
            c.arrays
        );
        for bad in ["0:5", "0:5-4", "0x100:0-1", "0:0-1,0:2-3"] {
            assert!(BootConfig::parse_arrays(bad).is_err(), "{bad}");
        }
    }

    /// A synthetic `.cyacd` (made up here) parses, writes back the same, and refuses a bad
    /// header, a bad line and a file without rows.
    #[test]
    fn cyacd_round_trip() {
        let mut c = Cyacd {
            silicon_id: 0x1122_3344,
            silicon_rev: 0x55,
            check_type: 0,
            rows: BTreeMap::new(),
        };
        c.rows.insert((0, 0x20), (0..16).collect());
        c.rows.insert((0x40, 1), vec![0xaa; 3]);
        let text = c.to_text();
        assert!(text.starts_with("112233445500\n:00002000100001"));
        assert_eq!(Cyacd::parse(&text).unwrap(), c);
        let crlf = format!("# comment\r\n{}", text.replace('\n', "\r\n"));
        assert_eq!(Cyacd::parse(&crlf).unwrap(), c);
        assert!(Cyacd::parse("1122334455\n:0000000001AAFF\n").is_err());
        assert!(Cyacd::parse("112233445500\n0000000001AAFF\n").is_err());
        assert!(Cyacd::parse("112233445500\n:0000000002AAFF\n").is_err());
        assert!(Cyacd::parse("112233445500\n").is_err());
    }
}
