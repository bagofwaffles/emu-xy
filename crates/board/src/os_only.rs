//! `[report] only` (D13): limit what the OS run report shows to guest addresses inside given
//! ranges (`docs/cli.md` "Limiting the report").
//!
//! **The gate** (`[report] entry`, required beside `only`): ranges alone cannot separate an image
//! from another that used the same addresses before it, and an image has to load into L1. So until
//! a core arrives at the image's entry, everything `only` would print for that core is withheld, and
//! afterwards so is what was recorded before the arrival ([`Opened`]).
//!
//! Arrival is a PC trap at the entry address ([`crate::os::OsBoard`]'s gate), a check of the core's
//! next PC, so a jump, a call, a return, a vector and falling through all reach it; the machine
//! suspends the turn there and resumes it unchanged. It opens only if guest memory at the address
//! then holds the key's bytes, the requester's own image's. It fails closed: a core without traps
//! never stops there, and an arrival during the rest of a quantum after other code hit the address
//! (the trap is lifted until the quantum ends) leaves the gate shut for good.
//!
//! The filter below it is default deny, in three layers:
//!
//! 1. **Per line kind** ([`ReportOnly::core`]): every kind the report has is rebuilt here from
//!    the addresses behind it. An entry, a frame or a string prints when its address is inside
//!    the ranges; a register value prints when [`ReportOnly::shown`] says so. A kind nobody has
//!    read (a new model line, say) does not print: [`ReportOnly::line`] is an allowlist.
//! 2. **The whole report** ([`ReportOnly::scrub`]): a last pass over the finished text masks any
//!    number that reads as an address outside the ranges. This is what masks the end digest's `pc`
//!    line, and it means a field a later change adds to `io:` or the digest cannot carry an address
//!    out. Nothing else leans on it: its tests require it to change nothing in a core's lines, and
//!    on a factory boot with it turned off the `pc` line's two values were the only hits.
//! 3. **The other routes** ([`ReportOnly::end`], and `cli::run`'s refusal of the diagnostic
//!    variables and its panic hook): a halt reason, an error, a panic message.
//!
//! What counts as an address (ADSP-BF70x HRM Rev 1.0, Table 11-1 for L2 ROM and RAM; ADSP-BF70x
//! data sheet, Figure 3, for the map; `bus::memmap` for this board): guest memory starts at the
//! boot ROM. Every value from there up is treated as one unless it lies in the core or system
//! MMRs, the reserved gaps and all, because a gap is no evidence that a value is not an address.
//!
//! Past the gate the filter still goes by address. Memory an earlier image left inside the ranges
//! can still show through `str`, and a register that changed since the opening is judged by value.

use crate::os::{End, Marks};
use cpu_api::Regs;
use std::collections::BTreeMap;

/// What a masked value prints as: the width of a register value, and no hex digit in it.
pub const MASK: &str = "xxxxxxxx";

/// The lowest guest memory address, the boot ROM's (HRM Table 11-1): anything below is a plain
/// small number.
const GUEST_BOTTOM: u32 = 0x0400_0000;
/// The core MMRs' start (`bus::memmap::CORE_MMR`).
const MMR_BOTTOM: u32 = 0x1fc0_0000;
/// The end of the system MMRs' block (`bus::memmap::SYSTEM_MMR`).
const MMR_TOP: u32 = 0x3000_0000;

/// Variables whose diagnostics print guest addresses to stderr, outside the report: the
/// translator's per-PC and per-page counters (`EMU_XY_STATS`, `EMU_XY_TOP`, `EMU_XY_DUMP`), the ROM
/// model's per-PC counters (`EMU_XY_STATS`, `EMU_XY_RUNPROF`). `EMU_XY_SCHEDPROF` and
/// `EMU_XY_IRSTATS` print none that were found, and stay on the list: nothing needs them in a run
/// whose report is limited. `cli::run` refuses a limited run with any of them set.
pub const ADDRESS_ENV: &[&str] = &[
    "EMU_XY_STATS",
    "EMU_XY_TOP",
    "EMU_XY_DUMP",
    "EMU_XY_RUNPROF",
    "EMU_XY_SCHEDPROF",
    "EMU_XY_IRSTATS",
];

/// `[report] only`: the address ranges, sorted and merged, each `start..end` with `end` exclusive
/// (a `u64`, so a range can reach the top of the address space).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportOnly {
    ranges: Vec<(u32, u64)>,
    entry: Option<Entry>,
}

/// `[report] entry`: where the image starts and its first bytes there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The entry address.
    pub addr: u32,
    /// The image's bytes there, [`ENTRY_MIN`] to [`ENTRY_MAX`] of them.
    pub bytes: Vec<u8>,
}

/// The fewest bytes `entry` may name. Not always enough: images built with the same start-up code
/// can share far more than this at the same address, and the gate would open on the first of them.
/// The requester's image's own bytes decide; name as many as it takes to tell it from any other.
pub const ENTRY_MIN: usize = 16;
/// The most.
pub const ENTRY_MAX: usize = 4096;

/// A core's opening of the gate: where its records stood when it arrived at the entry. What was
/// recorded before it is another image's, and so may be a register value unchanged since it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opened {
    /// The guest time of the arrival.
    pub at_ns: u64,
    /// `Marks`' entries so far, new entries so far, steps, labels and model lines.
    pub tail: usize,
    pub distinct: u64,
    pub steps: usize,
    pub labels: usize,
    pub lines: u64,
    /// The registers at the arrival.
    pub regs: Regs,
}

/// What [`ReportOnly::core`] reads of one core.
pub(crate) struct CoreView<'a> {
    pub name: &'a str,
    pub regs: &'a Regs,
    pub marks: &'a Marks,
    pub handovers: usize,
    /// The board has OTP contents, whose buffers no string may show.
    pub otp: bool,
    /// The gate, `None` while shut.
    pub opened: Option<&'a Opened>,
    /// A guest byte from the backing store (no MMR is touched).
    pub mem: &'a dyn Fn(u32) -> Option<u8>,
}

/// One bound: `0x` and hex digits. A bare number is refused, since it could be read either way.
fn bound(s: &str, whole: &str) -> Result<u64, String> {
    let digits = s
        .strip_prefix("0x")
        .ok_or_else(|| format!("[report] only: `{whole}`: a bound is 0x and hex digits"))?;
    u64::from_str_radix(digits, 16)
        .map_err(|_| format!("[report] only: `{whole}`: a bound is 0x and hex digits"))
}

impl ReportOnly {
    /// From the key's value: ranges `0xSTART-0xEND`, space-separated, `END` exclusive. Refused: an
    /// empty value, a range that does not parse, `START >= END`, a bound past 32 bits.
    pub fn parse(text: &str) -> Result<ReportOnly, String> {
        let mut ranges = Vec::new();
        for r in text.split_whitespace() {
            let (a, b) = r.split_once('-').ok_or_else(|| {
                format!("[report] only: `{r}` is not a range (0xSTART-0xEND, END exclusive)")
            })?;
            let (a, b) = (bound(a, r)?, bound(b, r)?);
            if a >= b {
                return Err(format!("[report] only: `{r}`: start is not below end"));
            }
            if b > 1 << 32 {
                return Err(format!(
                    "[report] only: `{r}`: past the 32-bit address space"
                ));
            }
            ranges.push((a as u32, b));
        }
        if ranges.is_empty() {
            return Err("[report] only is empty: it names at least one range".into());
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u64)> = Vec::with_capacity(ranges.len());
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if u64::from(a) <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Ok(ReportOnly {
            ranges: merged,
            entry: None,
        })
    }

    /// The same with the gate, from `[report] entry`'s value, `0xADDR:HEXBYTES`.
    pub fn with_entry(mut self, text: &str) -> Result<ReportOnly, String> {
        let form = "[report] entry is `0xADDR:HEXBYTES`";
        let (a, b) = text
            .trim()
            .split_once(':')
            .ok_or_else(|| format!("{form}, the image's first bytes at its entry"))?;
        let addr = a
            .strip_prefix("0x")
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .ok_or_else(|| format!("{form}: `{a}` is not a 32-bit 0x address"))?;
        if !b.len().is_multiple_of(2) || !b.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("{form}: the bytes are pairs of hex digits"));
        }
        let bytes: Vec<u8> = (0..b.len() / 2)
            .map(|i| u8::from_str_radix(&b[2 * i..2 * i + 2], 16).unwrap_or(0))
            .collect();
        if !(ENTRY_MIN..=ENTRY_MAX).contains(&bytes.len()) {
            return Err(format!(
                "{form}: {} bytes, it takes {ENTRY_MIN} to {ENTRY_MAX}",
                bytes.len()
            ));
        }
        if !self.contains(addr) {
            return Err(format!("{form}: {addr:#x} is outside [report] only"));
        }
        self.entry = Some(Entry { addr, bytes });
        Ok(self)
    }

    /// The gate's key.
    pub fn entry(&self) -> Option<&Entry> {
        self.entry.as_ref()
    }

    /// The range holding `a`.
    fn span(&self, a: u32) -> Option<(u32, u64)> {
        self.ranges
            .iter()
            .copied()
            .find(|&(s, e)| s <= a && u64::from(a) < e)
    }

    /// Whether the address `a` is inside the ranges.
    pub fn contains(&self, a: u32) -> bool {
        self.span(a).is_some()
    }

    /// Whether the value `v` may print: inside the ranges, a plain small number below guest
    /// memory, or an MMR address. Anything else may be an address of another image, and a data
    /// register's value that merely looks like one cannot be told from one, so it is masked too.
    pub fn shown(&self, v: u32) -> bool {
        v < GUEST_BOTTOM || (MMR_BOTTOM..MMR_TOP).contains(&v) || self.contains(v)
    }

    /// A value as the report's registers print it, or the mask.
    fn word(&self, v: u32) -> String {
        if self.shown(v) {
            format!("{v:08x}")
        } else {
            MASK.to_string()
        }
    }

    /// A `name+off` for `pc`, itself inside the ranges: the nearest name at or below it when that
    /// function starts in the same range (a name below the range is another image's, however near),
    /// else the bare address.
    fn locate(&self, table: &BTreeMap<u32, String>, pc: u32) -> String {
        let at = self.span(pc).map(|(s, _)| s);
        match table.range(..=pc).next_back() {
            Some((a, n)) if at.is_some_and(|s| *a >= s) => format!("{n}+{:#x}", pc - a),
            _ => format!("{pc:08x}"),
        }
    }

    /// Mask the numbers in `text` that read as addresses outside the ranges: a `0x` number of up to
    /// 8 digits, a bare hex run of `bare` to 8 digits, and with `decimal` a decimal run. A longer hex
    /// run (a 64-bit state hash) is no address and stays.
    fn rewrite(&self, text: &str, bare: usize, decimal: bool) -> String {
        let hex = |b: u8| b.is_ascii_hexdigit();
        let b = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let (mut i, mut from) = (0, 0);
        while i < b.len() {
            if !hex(b[i]) {
                i += 1;
                continue;
            }
            let prefixed = b[i] == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X'));
            let at = if prefixed { i + 2 } else { i };
            let mut j = at;
            while j < b.len() && hex(b[j]) {
                j += 1;
            }
            let run = &text[at..j];
            let as_hex = u32::from_str_radix(run, 16).ok().filter(|_| run.len() <= 8);
            let hex_hit = (prefixed || run.len() >= bare) && as_hex.is_some_and(|v| !self.shown(v));
            let dec_hit = decimal
                && !prefixed
                && run.bytes().all(|c| c.is_ascii_digit())
                && run.parse::<u32>().is_ok_and(|v| !self.shown(v));
            if hex_hit || dec_hit {
                out.push_str(&text[from..i]);
                out.push_str(MASK);
                from = j;
            }
            // `0x` with no digits: step over the `0`, the `x` is no hex digit
            i = j.max(i + 1);
        }
        out.push_str(&text[from..]);
        out
    }

    /// The last pass over finished report text (module doc): `0x` numbers and 8-digit hex runs.
    /// Idempotent. A decimal count or time of 8 digits that reads as an address is masked too:
    /// the filtered report groups its own times (`1_234_567`) so that they never read as one.
    pub fn scrub(&self, text: &str) -> String {
        self.rewrite(text, 8, false)
    }

    /// Text formatted with `{:?}` or by a device, where a value can also be shorter hex (`{:x}` drops
    /// a leading zero: L2 reads as seven digits) or decimal: a halt reason, an error.
    pub fn scrub_debug(&self, text: &str) -> String {
        self.rewrite(text, 7, true)
    }

    /// A run's end with no address in it. A fault's and a ROM stop's `{:?}` hold decimal PCs and
    /// addresses; the reason's words stay. `opened`: whether that core's gate is open; while it is
    /// not, no address prints at all, in the ranges or not.
    pub fn end(&self, end: End, opened: impl Fn(u8) -> bool) -> End {
        match end {
            End::Halt(core, what) if opened(core) => End::Halt(core, self.scrub_debug(&what)),
            End::Halt(core, what) => End::Halt(core, strict().scrub_debug(&what)),
            other => other,
        }
    }

    /// Text that cannot be tied to a core or a time, an error: no address prints at all.
    pub fn scrub_strict(&self, text: &str) -> String {
        strict().scrub_debug(text)
    }

    /// Whether the load in `load` ([`Marks`]' lines of the stream last started) is the image's: it
    /// names the entry address, in a block or its `start`, and guest memory there still holds the
    /// key's bytes. Another image's stream can name the same address; it does not leave these bytes.
    fn load_is_the_images(&self, load: &[String], mem: &dyn Fn(u32) -> Option<u8>) -> bool {
        let Some(e) = &self.entry else {
            return false;
        };
        let held = e
            .bytes
            .iter()
            .enumerate()
            .all(|(k, b)| mem(e.addr.wrapping_add(k as u32)) == Some(*b));
        held && load.iter().any(|l| names_address(l, e.addr))
    }

    /// A device model's line as the filtered report may print it, or `None` to withhold it.
    ///
    /// An allowlist of the formats the devices and the ROM model emit, each read for what it holds.
    /// The `bootkernel` and `rsi` lines were asked for and print with their addresses masked; a
    /// `bootkernel block` outside the ranges prints no field at all, since its code word, count and
    /// argument describe another image's loader stream. Any other kind prints only when nothing in it
    /// needed masking: `dmaN r`/`w`, `mdma0` and `rom boot` hold a memory address and print only
    /// inside the ranges. Not on the list, so withheld: `interrupt N -> handler`, `flash ...` (flash
    /// offsets), `usb <note>` (free text) and anything new.
    pub fn line(&self, l: &str) -> Option<String> {
        const KEPT: &[&str] = &["bootkernel ", "rsi "];
        const LISTED: &[&str] = &[
            "sec raise ",
            "sec fault ",
            "sec forward ",
            "twi ",
            "psoc ",
            "nordic ",
            "rcu ",
            "wdog expired",
            "rom ",
            "bridge pa6 ",
            "bridge attention ",
            "bridge pb15 ",
        ];
        // `<dev><n> <rest>`, the numbered devices
        const NUMBERED: &[(&str, &[&str])] = &[
            ("uart", &["rx ", "peer frame ", "peer no crc table"]),
            (
                "spi",
                &[
                    "ready ",
                    "rdy ",
                    "rx ",
                    "tx ",
                    "burst ",
                    "clocked ",
                    "select",
                    "deselect ",
                ],
            ),
            ("sport", &["a ", "b "]),
            ("timer", &["tick", "pulse end", "delay"]),
            ("dma", &["done", "start ", "autobuffer "]),
            ("mdma", &["dma"]),
        ];
        let numbered = NUMBERED.iter().any(|(dev, rests)| {
            l.strip_prefix(dev)
                .and_then(|r| r.split_once(' '))
                .is_some_and(|(n, rest)| {
                    !n.is_empty()
                        && n.bytes().all(|c| c.is_ascii_digit())
                        && (rests.iter().any(|p| rest.starts_with(p))
                            // `dmaN r<addr>+<n>`, `dmaN w<addr>+<n>`
                            || (*dev == "dma" && transfer(rest)))
                })
        });
        let kept = KEPT.iter().any(|p| l.starts_with(p));
        if !kept && !numbered && !LISTED.iter().any(|p| l.starts_with(p)) {
            return None;
        }
        if let Some(fields) = l.strip_prefix("bootkernel block ") {
            let addr = fields.split(' ').nth(1).map(|a| u32::from_str_radix(a, 16));
            if !matches!(addr, Some(Ok(a)) if self.contains(a)) {
                return Some(format!("bootkernel block {MASK}"));
            }
        }
        let masked = self.rewrite(l, 7, false);
        (kept || masked == l).then_some(masked)
    }

    /// One core's part of the filtered report.
    pub(crate) fn core(&self, c: &CoreView<'_>) -> String {
        let mut w = Withheld::default();
        let (r, mk) = (c.regs, c.marks);
        let table = mk.table();
        let o = c.opened;
        let in_range = o.is_some() && self.contains(r.pc);
        let pc = match o {
            None => format!("{MASK} (entry not reached)"),
            Some(_) if in_range => format!("{:08x} in {}", r.pc, self.locate(table, r.pc)),
            Some(_) => format!("{MASK} (outside the ranges)"),
        };
        let reached = o.map_or(String::new(), |o| {
            format!("entry reached at {} ns, ", grouped(o.at_ns))
        });
        // Times and counts only; `boot_step_begin calls` is left out for the name it spells.
        let os_from = mk.os_ns.map_or("none".to_string(), grouped);
        let mut s = format!(
            "{}: pc {pc}, {reached}{} distinct entries, last new at {} ns, os from {os_from} ns, \
             {} handovers\n",
            c.name,
            mk.distinct,
            grouped(mk.last_new_ns),
            c.handovers,
        );
        // steps and labels: only those from the opening on whose address, and a label's text, are
        // inside
        let mut steps = Vec::new();
        for (i, ((t, n), &at)) in mk.steps.iter().zip(&mk.steps_at).enumerate() {
            if o.is_some_and(|o| i >= o.steps) && self.contains(at) {
                steps.push(format!("{n}@{}ms", t / 1_000_000));
            } else {
                w.steps += 1;
            }
        }
        s += &format!("  steps: {}\n", steps.join(" "));
        let mut labels = Vec::new();
        for (i, ((t, n), &at)) in mk.labels.iter().zip(&mk.labels_at).enumerate() {
            // the printed text is at least as long as the bytes it came from
            let inside = self
                .span(at)
                .is_some_and(|(_, e)| u64::from(at) + n.len() as u64 <= e);
            if inside && o.is_some_and(|o| i >= o.labels) {
                labels.push(format!("{n}@{}ms", t / 1_000_000));
            } else {
                w.labels += 1;
            }
        }
        s += &format!("  labels ({}): {}\n", labels.len(), labels.join(" "));
        // A DMA line sums the whole run over every image that ran; nothing ties it to the ranges.
        w.dma = mk.dma_done.len();
        // polled: the reads since the last new entry, so that entry has to be from the opening on
        // and inside as well, or a core just handed over shows the reads of the image before it
        let polled_ok = in_range
            && o.is_some_and(|o| mk.distinct > o.distinct)
            && mk.recent_at.back().is_some_and(|&a| self.contains(a));
        for (a, c, v) in mk.top_polled(4) {
            if polled_ok && self.shown(a) {
                let last = match u32::try_from(v) {
                    Ok(x) if self.shown(x) => format!("{v:#x}"),
                    _ => MASK.to_string(),
                };
                s += &format!("  polled {a:08x} x{c} last {last}\n");
            } else {
                w.polled += 1;
            }
        }
        let first_recent = mk.distinct.saturating_sub(mk.recent.len() as u64);
        for (i, ((t, n), &at)) in mk.recent.iter().zip(&mk.recent_at).enumerate() {
            let seq = first_recent + i as u64;
            if o.is_some_and(|o| seq >= o.distinct) && self.contains(at) {
                s += &format!("  new {} {n}\n", grouped(*t));
            } else {
                w.new += 1;
            }
        }
        // regs: the line needs the PC inside, and each value is judged on its own: a core just
        // handed over can hold another image's stack, so a value unchanged since the opening is
        // masked even when it lies inside the ranges, until the image's own code has changed it
        match o {
            Some(o) if in_range => {
                let was = &o.regs;
                let all = |v: &[u32], w: &[u32]| {
                    v.iter()
                        .zip(w)
                        .map(|(&x, &y)| self.since(x, y))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                s += &format!(
                    "  regs r {} | p {} | fp {} sp {} rets {} reti {} retx {} seqstat {}\n",
                    all(&r.r, &was.r),
                    all(&r.p, &was.p),
                    self.since(r.fp, was.fp),
                    self.since(r.sp, was.sp),
                    self.since(r.rets, was.rets),
                    self.since(r.reti, was.reti),
                    self.since(r.retx, was.retx),
                    self.since(r.seqstat, was.seqstat)
                );
            }
            _ => w.regs = 1,
        }
        s += &self.frames(r, table, c.mem, o, &mut w);
        s += &self.strings(r, c.otp, c.mem, o, &mut w);
        for (seq, t, pc, n) in mk.tail_at() {
            if o.is_some_and(|o| seq >= o.tail) && self.contains(pc) {
                s += &format!("  tail {} {n}\n", grouped(t));
            } else {
                w.tail += 1;
            }
        }
        s += &self.model_lines(c, &mut w);
        s += &format!(
            "  withheld: new {}, tail {}, frames {}, str {}, steps {}, labels {}, polled {}, \
             regs {}, dma {}, lines {}\n",
            w.new, w.tail, w.frames, w.strs, w.steps, w.labels, w.polled, w.regs, w.dma, w.lines
        );
        s
    }

    /// A register value: [`ReportOnly::word`], and masked when unchanged since the opening unless
    /// it is plainly no memory address.
    fn since(&self, v: u32, was: u32) -> String {
        if v == was && !strict().shown(v) {
            MASK.to_string()
        } else {
            self.word(v)
        }
    }

    /// The model lines. The `bootkernel` lines of the stream last started print when that load can
    /// be tied to the image ([`ReportOnly::load_is_the_images`]), from `Marks`' own record of them,
    /// so the ring's turnover does not lose them; any other `bootkernel` line is withheld. `rsi`
    /// goes by the ranges alone, as asked. Anything else recorded before the opening is judged as if
    /// no range existed, so an address inside the ranges from before it withholds the line.
    fn model_lines(&self, c: &CoreView<'_>, w: &mut Withheld) -> String {
        let mk = c.marks;
        let mut s = String::new();
        let tied = self.load_is_the_images(&mk.load, c.mem);
        if tied {
            for l in &mk.load {
                // cfg is the caller's pointer: another image's, whatever range it falls in
                let shown = if l.starts_with("bootkernel cfg ") {
                    strict().line(l)
                } else {
                    self.line(l)
                };
                match shown {
                    Some(l) => s += &format!("  line {l}\n"),
                    None => w.lines += 1,
                }
            }
        }
        // the ring's own copies: those of this load are printed above, older streams' are not
        let start = mk
            .lines
            .iter()
            .rposition(|l| is_stream_start(l))
            .unwrap_or(0);
        let first = mk.lines_n.saturating_sub(mk.lines.len() as u64);
        for (i, l) in mk.lines.iter().enumerate() {
            if l.starts_with("bootkernel ") {
                w.lines += usize::from(!tied || i < start);
                continue;
            }
            let after = c.opened.is_some_and(|o| first + i as u64 >= o.lines);
            let shown = if after || l.starts_with("rsi ") {
                self.line(l)
            } else {
                strict().line(l)
            };
            match shown {
                Some(l) => s += &format!("  line {l}\n"),
                None => w.lines += 1,
            }
        }
        s
    }

    /// The call chain's frames inside the ranges (`OsBoard::halt_context`'s walk, PRM `LINK`). From
    /// the frame pointer the core had at the opening on, the chain is another image's; so is a return
    /// address unchanged since then, which the image's first `LINK` saves.
    fn frames(
        &self,
        r: &Regs,
        table: &BTreeMap<u32, String>,
        mem: &dyn Fn(u32) -> Option<u8>,
        o: Option<&Opened>,
        w: &mut Withheld,
    ) -> String {
        let word = |a: u32| -> Option<u32> {
            let mut b = [0u8; 4];
            for (k, x) in b.iter_mut().enumerate() {
                *x = mem(a.wrapping_add(k as u32))?;
            }
            Some(u32::from_le_bytes(b))
        };
        let old_fp = |fp: u32| o.is_none_or(|o| fp == o.regs.fp);
        let old_ret = |ret: u32| o.is_none_or(|o| ret == o.regs.rets);
        let mut chain = vec![(r.rets, old_ret(r.rets))];
        let mut fp = r.fp;
        let mut old = old_fp(fp);
        for _ in 0..16 {
            let (Some(next), Some(ret)) = (word(fp), word(fp.wrapping_add(4))) else {
                break;
            };
            chain.push((ret, old || old_ret(ret)));
            if next <= fp {
                break;
            }
            fp = next;
            old = old || old_fp(fp);
        }
        let mut shown = Vec::new();
        for (ret, old) in chain {
            if !old && self.contains(ret) {
                shown.push(self.locate(table, ret));
            } else {
                w.frames += 1;
            }
        }
        if shown.is_empty() {
            String::new()
        } else {
            format!("  frames {}\n", shown.join(" < "))
        }
    }

    /// The strings the registers point at: an address inside the ranges, in a register changed since
    /// the opening, the text cut at the range's end so that all of it comes from inside.
    fn strings(
        &self,
        r: &Regs,
        otp: bool,
        mem: &dyn Fn(u32) -> Option<u8>,
        o: Option<&Opened>,
        w: &mut Withheld,
    ) -> String {
        if otp {
            return "  str: not shown, the board has OTP contents\n".to_string();
        }
        let text = |a: u32, limit: u64| {
            let mut t = String::new();
            for k in 0..(limit.saturating_sub(u64::from(a)).min(512) as u32) {
                match mem(a.wrapping_add(k)) {
                    Some(c @ 0x20..=0x7e) => t.push(c as char),
                    Some(b'\n') => t.push_str("\\n"),
                    _ => break,
                }
            }
            t
        };
        let was = |i: usize| o.map(|o| if i < 8 { o.regs.r[i] } else { o.regs.p[i - 8] });
        let mut s = String::new();
        for (i, &a) in r.r.iter().chain(&r.p).enumerate() {
            let fresh = was(i).is_some_and(|v| v != a);
            match self.span(a).filter(|_| fresh) {
                Some((_, end)) => {
                    let t = text(a, end);
                    if t.len() >= 4 {
                        let n = if i < 8 {
                            format!("r{i}")
                        } else {
                            format!("p{}", i - 8)
                        };
                        s += &format!("  str {n} {a:08x} \"{t}\"\n");
                    }
                }
                // read for the count only, as the unfiltered report would have found it
                None if text(a, u64::from(a) + 512).len() >= 4 => w.strs += 1,
                None => {}
            }
        }
        s
    }
}

/// A filter with no range at all: only small numbers and MMR addresses print.
fn strict() -> ReportOnly {
    ReportOnly::default()
}

/// Whether a model line starts a boot stream: everything of the last one is `Marks::load`.
pub(crate) fn is_stream_start(l: &str) -> bool {
    l.starts_with("bootkernel cfg ") || l.starts_with("rom boot ") || l.starts_with("rom reset ")
}

/// Whether a `bootkernel` line names `addr`: a block `code addr count arg` holding it, or the
/// stream's `start`.
fn names_address(l: &str, addr: u32) -> bool {
    let hex = |t: Option<&str>| t.and_then(|t| u64::from_str_radix(t, 16).ok());
    if let Some(f) = l.strip_prefix("bootkernel block ") {
        let mut f = f.split(' ').skip(1);
        return match (hex(f.next()), hex(f.next())) {
            (Some(a), Some(n)) => a <= u64::from(addr) && u64::from(addr) < a + n,
            _ => false,
        };
    }
    l.starts_with("bootkernel done,") && hex(l.rsplit(' ').next()) == Some(u64::from(addr))
}

/// A DMA channel's `r<addr>+<n>` or `w<addr>+<n>`, the start of a transfer's line.
fn transfer(rest: &str) -> bool {
    let hex = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_hexdigit());
    rest.split(' ')
        .next()
        .and_then(|t| t.strip_prefix(['r', 'w']))
        .and_then(|t| t.split_once('+'))
        .is_some_and(|(a, n)| hex(a) && hex(n))
}

/// The per-core counts of what the filter kept back.
#[derive(Default)]
struct Withheld {
    new: usize,
    tail: usize,
    frames: usize,
    strs: usize,
    steps: usize,
    labels: usize,
    polled: usize,
    regs: usize,
    dma: usize,
    lines: usize,
}

/// A guest time with its digits grouped, so that no time in the filtered report reads as a hex
/// address: `88_000_000`.
pub fn grouped(v: u64) -> String {
    let d = v.to_string();
    let mut s = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            s.push('_');
        }
        s.push(c);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardFile;
    use std::path::Path;

    // Made-up ranges and addresses throughout; none is taken from any image.
    fn only() -> ReportOnly {
        ReportOnly::parse("0x11a00100-0x11a00200 0x80001000-0x80002000").unwrap()
    }

    #[test]
    fn a_range_is_start_inclusive_end_exclusive() {
        let f = only();
        for (a, want) in [
            (0x11a0_00ff, false),
            (0x11a0_0100, true),
            (0x11a0_01ff, true),
            (0x11a0_0200, false),
            (0x8000_0fff, false),
            (0x8000_1000, true),
            (0x8000_1fff, true),
            (0x8000_2000, false),
        ] {
            assert_eq!(f.contains(a), want, "{a:08x}");
        }
    }

    #[test]
    fn ranges_may_touch_overlap_or_come_in_any_order_and_reach_the_top() {
        let f = ReportOnly::parse("0x3000-0x4000 0x1000-0x2000 0x1800-0x3000").unwrap();
        assert_eq!(f.ranges, [(0x1000, 0x4000)]);
        let f = ReportOnly::parse("  0xfffff000-0x100000000\t").unwrap();
        assert!(f.contains(u32::MAX));
    }

    #[test]
    fn a_bad_value_is_refused() {
        for (bad, says) in [
            ("", "empty"),
            ("   ", "empty"),
            ("0x1000", "not a range"),
            ("0x1000-", "0x and hex"),
            ("-0x1000", "0x and hex"),
            ("1000-2000", "0x and hex"),
            ("0x10zz-0x2000", "0x and hex"),
            ("0x1000-0x2000-0x3000", "0x and hex"),
            ("0x2000-0x2000", "start is not below"),
            ("0x3000-0x2000", "start is not below"),
            ("0x1000-0x100000001", "past the 32-bit"),
            ("0x1000-0x2000 nonsense", "not a range"),
        ] {
            let e = ReportOnly::parse(bad).unwrap_err();
            assert!(e.contains(says), "`{bad}`: {e}");
        }
    }

    /// One core's part with the gate open since before anything was recorded.
    fn core(
        f: &ReportOnly,
        name: &str,
        r: &Regs,
        mk: &Marks,
        otp: bool,
        mem: &dyn Fn(u32) -> Option<u8>,
    ) -> String {
        f.core(&CoreView {
            name,
            regs: r,
            marks: mk,
            handovers: 2,
            otp,
            opened: Some(&Opened::default()),
            mem,
        })
    }

    fn board(text: &str) -> Result<BoardFile, String> {
        BoardFile::parse(text, Path::new("/"))
    }

    #[test]
    fn the_board_file_refuses_what_the_key_cannot_mean() {
        let os = "[os]\nstall_ms = 1\n";
        let e16 = "00112233445566778899aabbccddeeff";
        let entry = format!("entry = \"0x1000:{e16}\"\n");
        let ok = board(&format!("{os}[report]\nonly = \"0x1000-0x2000\"\n{entry}")).unwrap();
        let f = ok.report_only.unwrap();
        assert_eq!(
            f.entry().map(|e| (e.addr, e.bytes.len())),
            Some((0x1000, 16))
        );
        for (extra, says) in [
            (format!("only = \"\"\n{entry}"), "empty"),
            (
                format!("only = \"0x2000-0x1000\"\n{entry}"),
                "start is not below",
            ),
            (format!("only = 5\n{entry}"), "a string"),
            (format!("only = true\n{entry}"), "a string"),
            (format!("{entry}unknown = \"0x1000-0x2000\"\n"), "no key"),
            // the two keys go together
            (
                "only = \"0x1000-0x2000\"\n".to_string(),
                "needs [report] entry",
            ),
            (entry.clone(), "needs [report] only"),
        ] {
            let e = board(&format!("{os}[report]\n{extra}")).unwrap_err();
            assert!(e.contains(says), "{extra}: {e}");
        }
        // a list is not a value the board parser takes at all
        let list = format!("{os}[report]\nonly = [\"0x1000-0x2000\"]\n{entry}");
        assert!(board(&list).is_err());
        // no [os]: the other boards' outputs would not be filtered
        let e = board(&format!("[report]\nonly = \"0x1000-0x2000\"\n{entry}")).unwrap_err();
        assert!(e.contains("[os]"), "{e}");
        // log_from_ms writes every entry and MMR access, unfiltered
        let e = board(&format!(
            "[os]\nlog_from_ms = 1\n[report]\nonly = \"0x1000-0x2000\"\n{entry}"
        ))
        .unwrap_err();
        assert!(e.contains("log_from_ms"), "{e}");
    }

    #[test]
    fn a_malformed_entry_is_refused() {
        let e16 = "00112233445566778899aabbccddeeff";
        for (bad, says) in [
            (String::new(), "0xADDR:HEXBYTES"),
            ("0x1000".to_string(), "0xADDR:HEXBYTES"),
            (e16.to_string(), "0xADDR:HEXBYTES"),
            (format!("1000:{e16}"), "32-bit 0x address"),
            (format!("0x100000000:{e16}"), "32-bit 0x address"),
            (format!("0xzz:{e16}"), "32-bit 0x address"),
            ("0x1000:".to_string(), "0 bytes"),
            ("0x1000:0011".to_string(), "2 bytes"),
            (format!("0x1000:{}", &e16[..30]), "15 bytes"),
            (
                format!("0x1000:{}", "00".repeat(ENTRY_MAX + 1)),
                "4097 bytes",
            ),
            (format!("0x1000:{}0", e16), "pairs of hex"),
            (format!("0x1000:{}zz", &e16[..30]), "pairs of hex"),
            (format!("0x3000:{e16}"), "outside [report] only"),
        ] {
            let e = ReportOnly::parse("0x1000-0x2000")
                .unwrap()
                .with_entry(&bad)
                .unwrap_err();
            assert!(e.contains(says), "`{bad}`: {e}");
        }
    }

    #[test]
    fn no_key_is_no_filter() {
        assert_eq!(board("[os]\nstall_ms = 1\n").unwrap().report_only, None);
        let table = board("[os]\nstall_ms = 1\n[report]\n").unwrap();
        assert_eq!(table.report_only, None);
        assert_eq!(ReportOnly::default().entry(), None);
    }

    #[test]
    fn a_value_prints_inside_the_ranges_small_or_an_mmr() {
        let f = only();
        for v in [
            0x11a0_0100, // in a range
            0x8000_1000,
            0,
            0x10,
            0x03ff_ffff, // below guest memory
            0x1fc0_2000, // core MMR
            0x2004_0000, // system MMR
            0x2fff_ffff,
        ] {
            assert!(f.shown(v), "{v:08x}");
            assert_eq!(f.word(v), format!("{v:08x}"));
        }
        for v in [
            0x0400_0000, // ROM
            0x0800_0000, // L2
            0x1180_0000, // L1 data
            0x11a0_00ff, // L1 instruction, one below the range
            0x11a0_0200, // at the range's end
            0x11b0_1000, // scratchpad
            0x4000_0000, // the flash window
            0x7000_0000, // the SMC
            0x8000_0fff, // DDR, one below the range
            0x8fff_fff0,
            0x1000_0000, // a reserved gap: no evidence it is no address
            0x3000_0000, // just above the MMRs
            0x1fbf_ffff, // just below them
            0xffff_ffff, // a data word of -1 reads as high memory: masked
        ] {
            assert!(!f.shown(v), "{v:08x}");
            assert_eq!(f.word(v), MASK);
        }
    }

    #[test]
    fn a_name_below_the_range_is_not_used_to_locate_inside_it() {
        let f = only();
        let t: BTreeMap<u32, String> = [
            (0x11a0_0010, "outside_fn".to_string()),
            (0x11a0_0180, "inside_fn".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(f.locate(&t, 0x11a0_0184), "inside_fn+0x4");
        assert_eq!(f.locate(&t, 0x11a0_0180), "inside_fn+0x0");
        // inside the range, the nearest name is below it: the address alone
        assert_eq!(f.locate(&t, 0x11a0_0104), "11a00104");
        assert_eq!(f.locate(&BTreeMap::new(), 0x11a0_0104), "11a00104");
    }

    #[test]
    fn the_last_pass_masks_addresses_and_leaves_the_rest() {
        let f = only();
        for (text, want) in [
            ("pc 08001234 11a00100", "pc xxxxxxxx 11a00100"),
            ("at 0x8fff0000.", "at xxxxxxxx."),
            ("at 0x8000000 (L2)", "at xxxxxxxx (L2)"),
            (
                "r 0x10 0x20040000 0x11a00180",
                "r 0x10 0x20040000 0x11a00180",
            ),
            // a state hash is 64 bits
            ("board 8fff00008fff0000", "board 8fff00008fff0000"),
            ("peak 00001234", "peak 00001234"),
            ("[08001234]", "[xxxxxxxx]"),
            ("w08001234+10", "wxxxxxxxx+10"),
            ("0x", "0x"),
            ("x", "x"),
            ("time 1_234_567_890 ns", "time 1_234_567_890 ns"),
        ] {
            assert_eq!(f.scrub(text), want, "{text}");
            assert_eq!(f.scrub(&f.scrub(text)), want, "idempotent: {text}");
        }
    }

    #[test]
    fn a_halt_reason_keeps_its_words_and_loses_its_addresses() {
        let f = only();
        // `{:?}` of a fault: decimal
        let what = format!(
            "fault Exception {{ cause: DataMisaligned, pc: {}, addr: Some({}) }}",
            0x8fff_0000u32, 0x0800_1234u32
        );
        match f.end(End::Halt(1, what), |_| true) {
            End::Halt(1, t) => {
                assert_eq!(
                    t,
                    "fault Exception { cause: DataMisaligned, pc: xxxxxxxx, addr: Some(xxxxxxxx) }"
                );
            }
            e => panic!("{e:?}"),
        }
        match f.end(
            End::Halt(0, "breakpoint 08001234 RomStop { pc: 67108936 }".into()),
            |_| true,
        ) {
            End::Halt(0, t) => assert_eq!(t, "breakpoint xxxxxxxx RomStop { pc: xxxxxxxx }"),
            e => panic!("{e:?}"),
        }
        match f.end(End::Halt(0, "halt DoubleFault".into()), |_| true) {
            End::Halt(0, t) => assert_eq!(t, "halt DoubleFault"),
            e => panic!("{e:?}"),
        }
        // in-range and small values stay
        let inside = format!("pc: {}, addr: Some(16)", 0x8000_1000u32);
        match f.end(End::Halt(0, inside.clone()), |_| true) {
            End::Halt(0, t) => assert_eq!(t, inside),
            e => panic!("{e:?}"),
        }
        // the same value on a core whose gate is shut
        match f.end(End::Halt(0, inside), |_| false) {
            End::Halt(0, t) => assert_eq!(t, "pc: xxxxxxxx, addr: Some(16)"),
            e => panic!("{e:?}"),
        }
        assert_eq!(f.end(End::Stall, |_| false), End::Stall);
        assert_eq!(f.end(End::Limit, |_| false), End::Limit);
    }

    #[test]
    fn model_lines_print_only_when_read_and_free_of_addresses() {
        let f = only();
        // (the line, what it prints as; None is withheld)
        let m = MASK;
        let bk_out = format!("bootkernel block {m}");
        let bk_cfg = format!("bootkernel cfg {m}");
        let bk_done = format!("bootkernel done, 3 blocks, start {m}");
        let rsi_arg = format!("rsi cmd 18 {m}");
        for (l, want) in [
            // asked for, addresses masked
            ("bootkernel cfg 08001234", Some(bk_cfg.as_str())),
            ("bootkernel done, 3 blocks, start 8fff0000", Some(&bk_done)),
            ("bootkernel block ad000001 8fff0000 200 0", Some(&bk_out)),
            ("bootkernel block ad000001 nonsense 200 0", Some(&bk_out)),
            ("rsi cmd 17 00000200", Some("rsi cmd 17 00000200")),
            ("rsi cmd 18 8a000000", Some(&rsi_arg)),
            ("rsi data r boot1 10+8", Some("rsi data r boot1 10+8")),
            // a device event with no address
            ("sec raise 2a", Some("sec raise 2a")),
            (
                "twi start 1a write dcnt 2",
                Some("twi start 1a write dcnt 2"),
            ),
            (
                "uart0 peer frame 01 42 +3",
                Some("uart0 peer frame 01 42 +3"),
            ),
            ("spi0 burst 16", Some("spi0 burst 16")),
            ("sport1 a enabled", Some("sport1 a enabled")),
            ("bridge pa6 high", Some("bridge pa6 high")),
            ("dma5 done", Some("dma5 done")),
            ("timer7 tick", Some("timer7 tick")),
            ("timer0 pulse end", Some("timer0 pulse end")),
            ("timer0 delay", Some("timer0 delay")),
            // a memory address: inside prints, outside goes whole
            ("dma4 r80001000+100", Some("dma4 r80001000+100")),
            ("dma4 w8fff0000+100", None),
            ("dma4 autobuffer 8fff0000+10", None),
            ("mdma0 dma16 r80001000 dma17 w8fff0000+40", None),
            (
                "rom boot 40000000 flags 0 blocks 0 hook 00000000 command 207",
                None,
            ),
            // {:x} of a low address drops a digit
            ("dma4 w8001000+100", None),
            // not on the list
            ("interrupt 11 -> 8fff0000", None),
            ("interrupt 11 -> 11a00100", None),
            ("flash erase 010000", None),
            ("usb a note", None),
            ("a line nobody has read", None),
            ("dma4 retired", None),
            ("uart0 tx 1", None),
            ("spix burst 1", None),
            ("timer0 stopped", None),
            ("timer delay", None),
            ("uart rx 1", None),
        ] {
            assert_eq!(f.line(l).as_deref(), want, "{l}");
        }
        // a block inside the ranges keeps its address and count
        assert_eq!(
            f.line("bootkernel block 00000001 80001000 200 0")
                .as_deref(),
            Some("bootkernel block 00000001 80001000 200 0")
        );
    }

    /// A core with made-up marks: entries inside and outside, names on both, the registers of a
    /// core just handed over (PC inside, the stack still another image's).
    fn marks() -> Marks {
        let names: BTreeMap<u32, String> = [
            (0x11a0_0010, "secret_outside".to_string()),
            (0x11a0_0120, "inside_one".to_string()),
            (0x8000_1800, "inside_two".to_string()),
            (0x8fff_0000, "secret_far".to_string()),
        ]
        .into_iter()
        .collect();
        let mut mk = Marks::for_test(names.clone(), names);
        for (t, pc) in [
            (100, 0x8fff_0000),
            (200, 0x11a0_0120),
            (300, 0x11a0_0010),
            (88_000_000, 0x8000_1800),
            (500, 0x8fff_0040), // no name
            (600, 0x8000_1810), // no name, inside
        ] {
            mk.test_entry(t, pc);
        }
        mk
    }

    /// `mem` over a little made-up guest memory.
    fn memory<'a>(blocks: &'a [(u32, &'a [u8])]) -> impl Fn(u32) -> Option<u8> + 'a {
        move |a| {
            blocks.iter().find_map(|(base, b)| {
                a.checked_sub(*base)
                    .and_then(|k| b.get(k as usize))
                    .copied()
            })
        }
    }

    fn handed_over() -> Regs {
        let mut r = Regs {
            pc: 0x8000_1804,
            sp: 0x0803_fff0,
            fp: 0x0803_ff00,
            rets: 0x8fff_0040,
            reti: 0x8000_1810,
            retx: 0x1180_0000,
            seqstat: 0x21,
            ..Regs::default()
        };
        r.r[0] = 0x8000_1f00; // a string, cut at the range's end below
        r.r[1] = 0x8fff_8000; // a string outside
        r.r[2] = 0x8000_1c00; // looks like an address inside: prints
        r.r[3] = 42;
        r.r[4] = 0x0800_4000; // a data word that looks like L2
        r.p[0] = 0x2004_0000;
        r
    }

    fn sample() -> String {
        let f = only();
        let mut frame = Vec::new();
        for w in [0x0803_ff80u32, 0x8000_1810] {
            frame.extend(w.to_le_bytes());
        }
        let mut frame2 = Vec::new();
        for w in [0u32, 0x8fff_0040] {
            frame2.extend(w.to_le_bytes());
        }
        // 0x100 bytes of text up to the range's end at 0x80002000, and more text past it
        let mut near_end = vec![b'a'; 0x100];
        near_end.extend(b"past_the_end\0");
        let blocks: Vec<(u32, &[u8])> = vec![
            (0x0803_ff00, &frame),
            (0x0803_ff80, &frame2),
            (0x8000_1f00, &near_end[..]),
            (0x8fff_8000, b"secret text\0"),
        ];
        let mem = memory(&blocks);
        core(&f, "master", &handed_over(), &marks(), false, &mem)
    }

    #[test]
    fn entries_outside_print_neither_address_nor_name_and_are_counted() {
        let s = sample();
        assert!(s.contains("  new 200 inside_one\n"), "{s}");
        assert!(s.contains("  new 88_000_000 inside_two\n"), "{s}");
        assert!(s.contains("  new 600 80001810\n"), "{s}");
        assert!(s.contains("  tail 200 inside_one\n"), "{s}");
        assert!(s.contains("  tail 600 80001810\n"), "{s}");
        assert!(!s.contains("secret"), "{s}");
        assert!(!s.contains("8fff"), "{s}");
        assert!(!s.contains("11a00010"), "{s}");
        // 3 of 6, both ways; 8fff0040 and 0803ff.. frames not shown
        assert!(s.contains("withheld: new 3, tail 3, "), "{s}");
    }

    #[test]
    fn the_header_pc_is_a_marker_outside() {
        let s = sample();
        assert!(
            s.starts_with(
                "master: pc 80001804 in inside_two+0x4, entry reached at 0 ns, 6 distinct"
            ),
            "{s}"
        );
        // no literal function name of the unfiltered header
        assert!(!s.contains("boot_step_begin"), "{s}");
        let mut r = handed_over();
        r.pc = 0x8fff_0044;
        let t = core(&only(), "slave", &r, &marks(), false, &|_| None);
        assert!(
            t.starts_with(&format!("slave: pc {MASK} (outside the ranges), ")),
            "{t}"
        );
        assert!(!t.contains("secret"), "{t}");
        assert!(!t.contains("  regs"), "the regs need the PC inside: {t}");
        assert!(t.contains("regs 1, "), "{t}");
    }

    #[test]
    fn registers_are_masked_one_by_one() {
        let s = sample();
        let m = MASK;
        let want = format!(
            "  regs r 80001f00 {m} 80001c00 0000002a {m} 00000000 00000000 00000000 | \
             p 20040000 00000000 00000000 00000000 00000000 00000000 | \
             fp {m} sp {m} rets {m} reti 80001810 retx {m} seqstat 00000021\n"
        );
        assert!(s.contains(&want), "{s}");
    }

    #[test]
    fn frames_inside_print_and_the_rest_are_counted() {
        let s = sample();
        // rets outside, then one inside, then one outside
        assert!(s.contains("  frames inside_two+0x10\n"), "{s}");
        assert!(s.contains(", frames 2, "), "{s}");
    }

    #[test]
    fn a_string_prints_from_inside_and_stops_at_the_range_end() {
        let s = sample();
        let text = "a".repeat(0x100);
        assert!(
            s.contains(&format!("  str r0 80001f00 \"{text}\"\n")),
            "{s}"
        );
        assert!(!s.contains("past_the_end"), "{s}");
        assert!(!s.contains("secret text"), "{s}");
        assert!(s.contains(", str 1, "), "{s}");
    }

    #[test]
    fn a_string_with_otp_on_the_board_stays_not_shown() {
        let f = only();
        let t = core(&f, "master", &handed_over(), &marks(), true, &|_| {
            Some(b'a')
        });
        assert!(
            t.contains("  str: not shown, the board has OTP contents\n"),
            "{t}"
        );
        assert!(!t.contains("str r"), "{t}");
    }

    #[test]
    fn the_first_layer_leaves_the_last_pass_nothing_to_do() {
        // Every line kind masks its own values; the whole-report pass is only a net.
        let s = sample();
        assert_eq!(only().scrub(&s), s);
        assert_eq!(only().rewrite(&s, 8, false), s);
    }

    #[test]
    fn polled_needs_the_pc_and_the_last_new_entry_inside() {
        let f = only();
        let read = |mk: &mut Marks, addr, value| {
            mk.mmr(&cpu_api::MmrEvent::Read {
                addr,
                width: cpu_api::Width::B4,
                value,
            })
        };
        // the last new entry (600) is inside
        let mut mk = marks();
        read(&mut mk, 0x2004_0010, 7);
        read(&mut mk, 0x2004_0014, 0x8fff_0000);
        let t = core(&f, "m", &handed_over(), &mk, false, &|_| None);
        assert!(t.contains("  polled 20040010 x1 last 0x7\n"), "{t}");
        assert!(
            t.contains(&format!("  polled 20040014 x1 last {MASK}\n")),
            "{t}"
        );
        // the PC outside
        let mut r = handed_over();
        r.pc = 0x8fff_0044;
        let t = core(&f, "m", &r, &mk, false, &|_| None);
        assert!(!t.contains("  polled "), "{t}");
        assert!(t.contains("polled 2, "), "{t}");
        // the PC inside but no call yet since a hand-over: the last new entry is the other image's
        let mut mk = marks();
        mk.test_entry(700, 0x8fff_0080);
        read(&mut mk, 0x2004_0010, 7);
        let t = core(&f, "m", &handed_over(), &mk, false, &|_| None);
        assert!(!t.contains("  polled "), "{t}");
        assert!(t.contains("polled 1, "), "{t}");
    }

    #[test]
    fn steps_and_labels_follow_their_addresses() {
        let f = only();
        let mut mk = marks();
        mk.steps.push((3_000_000, "inside_step".into()));
        mk.steps_at.push(0x8000_1000);
        mk.steps.push((4_000_000, "secret_step".into()));
        mk.steps_at.push(0x8fff_1000);
        mk.labels.push((5_000_000, "inside label".into()));
        mk.labels_at.push(0x8000_1000);
        mk.labels.push((6_000_000, "secret label".into()));
        mk.labels_at.push(0x8fff_1000);
        // starts inside, runs past the end
        mk.labels.push((7_000_000, "secret straddle".into()));
        mk.labels_at.push(0x8000_1ff8);
        let t = core(&f, "m", &handed_over(), &mk, false, &|_| None);
        assert!(t.contains("  steps: inside_step@3ms\n"), "{t}");
        assert!(t.contains("  labels (1): inside label@5ms\n"), "{t}");
        assert!(!t.contains("secret"), "{t}");
        assert!(t.contains("steps 1, labels 2, "), "{t}");
    }

    #[test]
    fn dma_lines_are_withheld_and_counted() {
        let f = only();
        let mut mk = marks();
        mk.dma_done.insert(5, (10, 20, 2));
        mk.dma_done.insert(6, (10, 20, 2));
        let t = core(&f, "m", &handed_over(), &mk, false, &|_| None);
        assert!(!t.contains("done:"), "{t}");
        assert!(t.contains("dma 2, "), "{t}");
    }

    /// A synthetic board on `tier`: the master spins in L1 after the ROM's boot
    /// (`os_reset::tests::flash`).
    fn synth_on(text: &str, tier: crate::Tier) -> crate::os::OsBoard {
        let cpu = || -> Box<dyn cpu_api::Cpu> {
            match tier {
                crate::Tier::Interp => Box::new(cpu_bf::interp::Interp::new()),
                crate::Tier::Translator => Box::new(cpu_bf::translate::Translator::new()),
                crate::Tier::Timed => {
                    let mut t = cpu_bf::translate::Translator::new();
                    t.keep_timing_model(cpu_bf::timing::TimingConfig::new());
                    Box::new(t)
                }
                crate::Tier::Model => {
                    let mut i = cpu_bf::interp::Interp::new();
                    i.set_timing_model(cpu_bf::timing::TimingModel::new(
                        cpu_bf::timing::TimingConfig::new(),
                    ));
                    Box::new(i)
                }
            }
        };
        let f = BoardFile::parse(text, Path::new("/")).unwrap();
        crate::os::OsBoard::new(
            &f,
            cpu(),
            cpu(),
            crate::os_reset::tests::flash(&[0x00, 0x20]),
            images::emmc::EmmcImage::new(images::emmc::Geometry::opxy(1)),
            crate::os::Observers::REPORT,
        )
        .unwrap()
    }

    fn synth(text: &str) -> crate::os::OsBoard {
        synth_on(text, crate::Tier::Interp)
    }

    const PLAIN: &str = "[os]\nstall_ms = 100000\n";
    /// Ranges and an entry nothing uses: a gap of the map, and bytes never written there.
    const KEYED: &str = "[os]\nstall_ms = 100000\n[report]\nonly = \"0x30000000-0x30001000\"\n\
                         entry = \"0x30000000:00112233445566778899aabbccddeeff\"\n";
    /// The synthetic master's PC: `flash`'s FINAL address.
    const SPIN: u32 = 0x11a0_0000;

    /// A board file whose range holds the spin, with `bytes` as the entry's.
    fn keyed_at_spin(bytes: &[u8]) -> String {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "{PLAIN}[report]\nonly = \"0x11a00000-0x11a00100\"\n\
             entry = \"{SPIN:#x}:{hex}\"\n"
        )
    }

    /// The 16 bytes at the spin once the synthetic boot has loaded it.
    fn spin_bytes() -> Vec<u8> {
        let mut b = synth(PLAIN);
        b.run(2_000_000, u64::MAX, |_| false);
        b.machine()
            .bus(crate::os::MASTER)
            .memory(SPIN, 16)
            .unwrap()
            .to_vec()
    }

    #[test]
    fn the_gate_opens_on_the_address_and_the_bytes_and_per_core() {
        let bytes = spin_bytes();
        for tier in [crate::Tier::Interp, crate::Tier::Translator] {
            let mut plain = synth_on(PLAIN, tier);
            let mut b = synth_on(&keyed_at_spin(&bytes), tier);
            assert_eq!(plain.run(2_000_000, u64::MAX, |_| false), End::Limit);
            assert_eq!(b.run(2_000_000, u64::MAX, |_| false), End::Limit);
            assert_eq!(b.state_hash(), plain.state_hash(), "{tier:?}");
            let s = b.report();
            assert!(
                s.contains("master: pc 11a00000 in 11a00000, entry reached at "),
                "{s}"
            );
            assert!(s.contains("  regs r "), "{s}");
            // the slave has no such code: its gate is its own
            assert!(
                s.contains(&format!("slave: pc {MASK} (entry not reached), ")),
                "{s}"
            );
            // the digest's values, one per core
            let t = b.scrub_report("pc 11a00000 11a00000\nboard 8fff00008fff0000\n".to_string());
            assert_eq!(t, format!("pc 11a00000 {MASK}\nboard 8fff00008fff0000\n"));
        }
    }

    #[test]
    fn other_bytes_at_the_entry_address_leave_the_gate_shut() {
        let mut other = spin_bytes();
        other[15] ^= 0xff;
        for tier in [crate::Tier::Interp, crate::Tier::Translator] {
            let mut plain = synth_on(PLAIN, tier);
            let mut b = synth_on(&keyed_at_spin(&other), tier);
            // the core spins on the address, hitting the trap each quantum, and goes on
            assert_eq!(plain.run(2_000_000, u64::MAX, |_| false), End::Limit);
            assert_eq!(b.run(2_000_000, u64::MAX, |_| false), End::Limit);
            assert_eq!(b.state_hash(), plain.state_hash(), "{tier:?}");
            let s = b.report();
            assert!(
                s.contains(&format!("master: pc {MASK} (entry not reached), ")),
                "{s}"
            );
            assert!(!s.contains("11a0"), "{s}");
            assert!(!s.contains("  regs "), "{s}");
            let t = b.scrub_report("pc 11a00000 11a00000\n".to_string());
            assert_eq!(t, format!("pc {MASK} {MASK}\n"));
        }
    }

    #[test]
    fn a_core_that_never_arrives_withholds_everything_inside_the_ranges() {
        let bytes = spin_bytes();
        // the right bytes for an address the core never reaches: two instructions on
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let text = format!(
            "{PLAIN}[report]\nonly = \"0x11a00000-0x11a00100\"\nentry = \"0x11a00004:{hex}\"\n"
        );
        let mut b = synth(&text);
        b.run(2_000_000, u64::MAX, |_| false);
        let s = b.report();
        for core in ["master", "slave"] {
            assert!(
                s.contains(&format!("{core}: pc {MASK} (entry not reached), ")),
                "{s}"
            );
        }
        assert!(!s.contains("11a0"), "{s}");
        for kind in [
            "  regs ",
            "  new ",
            "  tail ",
            "  frames ",
            "  str ",
            "  polled ",
        ] {
            assert!(!s.contains(kind), "{kind}: {s}");
        }
    }

    #[test]
    fn a_snapshot_and_a_reset_shut_the_gate_again() {
        let mut b = synth(&keyed_at_spin(&spin_bytes()));
        b.run(2_000_000, u64::MAX, |_| false);
        assert!(b.report().contains("master: pc 11a00000 in"));
        // restored over itself: past whatever arrival it had, and the spin arrives again at
        // once, so the opening is the later one
        let mut bytes = Vec::new();
        b.snapshot(&mut bytes).unwrap();
        b.restore(&mut bytes.as_slice()).unwrap();
        assert!(b
            .report()
            .contains(&format!("master: pc {MASK} (entry not reached), ")));
        b.run(3_000_000, u64::MAX, |_| false);
        assert!(b.report().contains("master: pc 11a00000 in"));
        // a reset: the new boot may run any image
        let at = |s: &str| {
            let k = s.find("entry reached at ").unwrap();
            s[k..].split(" ns").next().unwrap().to_string()
        };
        let before = at(&b.report());
        let now = b.machine().now_ns();
        b.send(
            now + 100_000,
            devices::script::Input::Reset(devices::script::ResetKind::System),
        );
        b.run(now + 2_000_000, u64::MAX, |_| false);
        assert!(!b.resets().is_empty());
        assert_ne!(at(&b.report()), before, "reopened after the reset");
    }

    /// The opening's marker, as a core arriving with these marks.
    fn opened_after(mk: &Marks, regs: &Regs) -> Opened {
        Opened {
            at_ns: 1,
            tail: mk.tail_at().count(),
            distinct: mk.distinct,
            steps: mk.steps.len(),
            labels: mk.labels.len(),
            lines: mk.lines_n,
            regs: regs.clone(),
        }
    }

    fn opened_core(f: &ReportOnly, r: &Regs, mk: &Marks, o: Option<&Opened>) -> String {
        f.core(&CoreView {
            name: "m",
            regs: r,
            marks: mk,
            handovers: 0,
            otp: false,
            opened: o,
            mem: &|_| None,
        })
    }

    #[test]
    fn what_was_recorded_before_the_opening_stays_withheld() {
        let f = only();
        let mut mk = marks();
        mk.line("dma4 r80001000+100");
        mk.line("rsi cmd 17 00000200");
        mk.steps.push((3_000_000, "secret_step".into()));
        mk.steps_at.push(0x8000_1000);
        mk.labels.push((3_000_000, "secret label".into()));
        mk.labels_at.push(0x8000_1000);
        let r = handed_over();
        let o = opened_after(&mk, &r);
        // all of it from before the opening: names and addresses inside the ranges, and none shows
        let s = opened_core(&f, &r, &mk, Some(&o));
        assert!(!s.contains("  new ") && !s.contains("  tail "), "{s}");
        // past the header, whose PC is the core's now
        let body = s.split_once('\n').unwrap().1;
        assert!(!body.contains("inside_") && !s.contains("secret"), "{s}");
        assert!(s.contains("withheld: new 6, tail 6, "), "{s}");
        assert!(s.contains("steps 1, labels 1, "), "{s}");
        // the line with an address inside the ranges goes; rsi stays, as asked
        assert!(!s.contains("dma4"), "{s}");
        assert!(s.contains("  line rsi cmd 17 00000200\n"), "{s}");
        // what comes after it shows
        mk.test_entry(700, 0x8000_1820);
        mk.line("dma4 r80001000+200");
        let s = opened_core(&f, &r, &mk, Some(&o));
        assert!(s.contains("  new 700 80001820\n"), "{s}");
        assert!(s.contains("  tail 700 80001820\n"), "{s}");
        assert!(s.contains("  line dma4 r80001000+200\n"), "{s}");
        assert!(!s.contains("+100"), "{s}");
        assert!(s.contains("withheld: new 6, tail 6, "), "{s}");
    }

    #[test]
    fn a_shut_gate_shows_nothing_of_the_kinds_it_covers() {
        let f = only();
        let mut mk = marks();
        mk.line("dma4 r80001000+100");
        mk.line("rsi cmd 17 00000200");
        let s = opened_core(&f, &handed_over(), &mk, None);
        assert!(
            s.starts_with(&format!("m: pc {MASK} (entry not reached), 6 distinct")),
            "{s}"
        );
        for kind in [
            "  regs ",
            "  new ",
            "  tail ",
            "  frames ",
            "  str ",
            "  polled ",
            "dma4",
        ] {
            assert!(!s.contains(kind), "{kind}: {s}");
        }
        assert!(!s.contains("inside_") && !s.contains("8000"), "{s}");
        assert!(s.contains("  line rsi cmd 17 00000200\n"), "{s}");
        assert!(s.contains("withheld: new 6, tail 6, frames 1, "), "{s}");
        assert!(s.contains("regs 1, "), "{s}");
        // the last pass has nothing to do here either
        assert_eq!(f.scrub(&s), s);
    }

    #[test]
    fn registers_unchanged_since_the_opening_are_masked_inside_the_ranges_too() {
        let f = only();
        // the stack, a return address and a data word left by the image before, all inside
        let was = Regs {
            pc: 0x8000_1000,
            sp: 0x8000_1f00,
            fp: 0x8000_1e00,
            rets: 0x8000_1d00,
            r: [0x8000_1c00, 5, 0, 0, 0, 0, 0, 0],
            ..Regs::default()
        };
        let mk = Marks::default();
        let o = Opened {
            regs: was.clone(),
            ..Opened::default()
        };
        // just arrived: nothing has changed
        let s = opened_core(&f, &was, &mk, Some(&o));
        let m = MASK;
        assert!(s.contains(&format!("| fp {m} sp {m} rets {m} ")), "{s}");
        assert!(s.contains(&format!("  regs r {m} 00000005 ")), "{s}");
        // the image set its own stack: that value, inside the ranges, prints
        let mut now = was.clone();
        now.sp = 0x8000_1a00;
        let s = opened_core(&f, &now, &mk, Some(&o));
        assert!(
            s.contains(&format!("| fp {m} sp 80001a00 rets {m} ")),
            "{s}"
        );
    }

    #[test]
    fn frames_stop_at_the_chain_the_core_arrived_with() {
        let f = only();
        // the image's first LINK saved the old RETS and FP; the walk then reaches the old frames
        let mut mem = Vec::new();
        for w in [0x8000_1f00u32, 0x8000_1d00] {
            mem.extend(w.to_le_bytes()); // the image's frame, at 0x80001e00
        }
        let mut old = Vec::new();
        for w in [0u32, 0x8000_1c00] {
            old.extend(w.to_le_bytes()); // the old image's frame, at 0x80001f00
        }
        let blocks: Vec<(u32, &[u8])> = vec![(0x8000_1e00, &mem), (0x8000_1f00, &old)];
        let read = memory(&blocks);
        let o = Opened {
            regs: Regs {
                fp: 0x8000_1f00,
                rets: 0x8000_1d00,
                ..Regs::default()
            },
            ..Opened::default()
        };
        let r = Regs {
            pc: 0x8000_1000,
            fp: 0x8000_1e00,
            rets: 0x8000_1810, // the image's own call
            ..Regs::default()
        };
        let s = f.core(&CoreView {
            name: "m",
            regs: &r,
            marks: &Marks::default(),
            handovers: 0,
            otp: false,
            opened: Some(&o),
            mem: &read,
        });
        assert!(s.contains("  frames 80001810\n"), "{s}");
        assert!(
            s.contains(", frames 2, "),
            "the saved RETS and the old frame: {s}"
        );
    }

    #[test]
    fn only_the_images_own_load_shows_its_blocks() {
        let entry = "0x80001000:00112233445566778899aabbccddeeff";
        let f = only().with_entry(entry).unwrap();
        let held: Vec<u8> = (0..16).map(|k| k * 0x11).collect();
        let blocks: Vec<(u32, &[u8])> = vec![(0x8000_1000, &held)];
        let there = memory(&blocks);
        let lines = |mk: &Marks, mem: &dyn Fn(u32) -> Option<u8>| {
            f.core(&CoreView {
                name: "m",
                regs: &Regs::default(),
                marks: mk,
                handovers: 0,
                otp: false,
                opened: None,
                mem,
            })
        };
        let mut mk = Marks::default();
        // an earlier stream, with blocks inside the ranges
        mk.line("bootkernel cfg 08001234");
        mk.line("bootkernel block ad000001 80001c00 200 0");
        // the image's, started by a new cfg; an address outside prints no fields
        mk.line("bootkernel cfg 80001f00");
        mk.line("bootkernel block ad000002 80001000 100 0");
        mk.line("bootkernel block ad000003 8fff0000 40 0");
        let s = lines(&mk, &there);
        assert!(
            s.contains("  line bootkernel block xxxxxxxx 80001000 100 0\n"),
            "{s}"
        );
        assert!(
            s.contains(&format!("  line bootkernel block {MASK}\n")),
            "{s}"
        );
        assert!(!s.contains("80001c00"), "the earlier stream: {s}");
        // cfg is the caller's pointer: masked though it is inside the ranges
        assert!(
            s.contains(&format!("  line bootkernel cfg {MASK}\n")),
            "{s}"
        );
        assert!(!s.contains("80001f00"), "{s}");
        // the earlier stream's two lines are counted, this one's are not
        assert!(s.contains(", lines 2\n"), "{s}");
        // the same stream with other bytes at the entry: another image's, that named the address
        let s = lines(&mk, &|_| Some(0xee));
        assert!(!s.contains("bootkernel"), "{s}");
        assert!(s.contains(", lines 5\n"), "{s}");
        // a stream that never names the entry
        let mut mk = Marks::default();
        mk.line("bootkernel cfg 08001234");
        mk.line("bootkernel block ad000001 80001c00 200 0");
        let s = lines(&mk, &there);
        assert!(!s.contains("bootkernel"), "{s}");
        // named by the stream's start, and the ring's turnover does not lose it
        mk.line("bootkernel done, 1 blocks, start 80001000");
        for k in 0..64 {
            mk.line(&format!("sec raise {k:x}"));
        }
        let s = lines(&mk, &there);
        assert!(
            s.contains("  line bootkernel block xxxxxxxx 80001c00 200 0\n"),
            "{s}"
        );
        assert!(
            s.contains("  line bootkernel done, 1 blocks, start 80001000\n"),
            "{s}"
        );
        // a new stream of the ROM's own forgets it
        mk.line("rom reset bmode 1");
        let s = lines(&mk, &there);
        assert!(!s.contains("bootkernel"), "{s}");
    }

    #[test]
    fn the_key_does_not_change_the_run() {
        let (mut a, mut b) = (synth(PLAIN), synth(KEYED));
        // out of the config hash: a snapshot restores across it
        assert_eq!(a.snapshot_ident(), b.snapshot_ident());
        for limit in [1_000_000, 5_000_000] {
            assert_eq!(a.run(limit, u64::MAX, |_| false), End::Limit);
            assert_eq!(b.run(limit, u64::MAX, |_| false), End::Limit);
            assert_eq!(a.state_hash(), b.state_hash());
        }
        assert_eq!(crate::os_snap::diff(&a, &b), Vec::<String>::new());
        // a snapshot taken with the key restores without it, and the other way
        for (from, text) in [(&a, KEYED), (&b, PLAIN)] {
            let mut bytes = Vec::new();
            from.snapshot(&mut bytes).unwrap();
            let mut to = synth(text);
            to.restore(&mut bytes.as_slice()).unwrap();
            assert_eq!(to.state_hash(), from.state_hash());
        }
    }

    #[test]
    fn without_the_key_the_report_is_the_unfiltered_one() {
        let run = |text: &str| {
            let mut b = synth(text);
            b.run(2_000_000, u64::MAX, |_| false);
            b.report()
        };
        let plain = run(PLAIN);
        assert_eq!(run("[os]\nstall_ms = 100000\n[report]\n"), plain);
        assert!(plain.contains("master: pc "), "{plain}");
        assert!(plain.contains(" boot_step_begin calls\n"), "{plain}");
        assert!(plain.contains("  regs r "), "{plain}");
        assert!(!plain.contains("withheld"), "{plain}");
    }

    #[test]
    fn a_synthetic_boot_outside_the_ranges_shows_no_address() {
        let mut plain = synth(PLAIN);
        plain.run(2_000_000, u64::MAX, |_| false);
        let plain = plain.report();
        // the control: the master's PC is in L1
        assert!(plain.contains("11a0"), "{plain}");
        let mut b = synth(KEYED);
        b.run(2_000_000, u64::MAX, |_| false);
        let s = b.report();
        assert!(
            s.contains(&format!("master: pc {MASK} (entry not reached), ")),
            "{s}"
        );
        assert!(!s.contains("11a0"), "{s}");
        assert!(!s.contains("  regs "), "{s}");
        assert!(s.contains("  withheld: new "), "{s}");
        assert_eq!(only().scrub(&s), s);
    }

    #[test]
    fn a_rom_stop_ending_the_run_holds_no_address_under_the_key() {
        // A jump into the ROM where no routine is known: the model stops, and the reason carries
        // the PC twice, in hex and in decimal. Both boards end the same way; only the text differs.
        let at = 0x0407_fff0u32;
        let run = |text: &str| {
            let mut b = synth(text);
            b.run(1_000_000, u64::MAX, |_| false);
            b.machine().cpu_mut(crate::os::MASTER).regs_mut().pc = at;
            let end = b.run(2_000_000, u64::MAX, |_| false);
            (end, b.state_hash())
        };
        let (plain, h0) = run(PLAIN);
        let (keyed, h1) = run(KEYED);
        assert_eq!(h0, h1);
        let (End::Halt(c0, t0), End::Halt(c1, t1)) = (&plain, &keyed) else {
            panic!("{plain:?} / {keyed:?}");
        };
        assert_eq!(c0, c1);
        let (hex, dec) = (format!("{at:08x}"), at.to_string());
        assert!(t0.contains(&hex) && t0.contains(&dec), "the control: {t0}");
        assert!(!t1.contains(&hex) && !t1.contains(&dec), "{t1}");
        assert!(t1.contains("RomStop"), "the reason's words stay: {t1}");
    }

    #[test]
    fn times_are_grouped_so_that_none_reads_as_an_address() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1_000");
        assert_eq!(grouped(88_000_000), "88_000_000");
        assert_eq!(only().scrub(&grouped(88_000_000)), "88_000_000");
    }
}
