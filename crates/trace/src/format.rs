//! The `mmr.log` and `trace.log` line formats, byte for byte as the reference boot emulator writes
//! them (`docs/trace_formats.md`):
//!
//! - an MMR read: `r <addr>/<size>=<value>` with `addr` as eight lowercase hex digits
//!   (`%08x`), `size` in decimal bytes, `value` as lowercase hex without leading zeros (`%x`,
//!   so 0 is `0`); the reference: `mmr(String.format("r %08x/%d=%x", off, size, v))`;
//! - an MMR write: the same with `w`;
//! - any other line is a model line, written as given;
//! - lines end in `\n` (the reference's `PrintWriter.println` on the JVM's `line.separator`,
//!   which is `\n` on the macOS runs the logs come from; a reader accepts `\r\n` too);
//! - `trace.log`: `<name>\t<count>` where count is the number of `mmr.log` lines written
//!   before the entry (the reference: `tlog.println(nm + "\t" + mcount)`).

use cpu_api::{MmrEvent, Width};
use std::io::{self, Write};

/// A parsed `mmr.log` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// `r addr/size=value`.
    Read { addr: u32, width: Width, value: u64 },
    /// `w addr/size=value`.
    Write { addr: u32, width: Width, value: u64 },
    /// Anything else, verbatim.
    Line(String),
}

/// Format one event as its line, without the newline.
pub fn format_event(ev: &MmrEvent<'_>) -> String {
    match *ev {
        MmrEvent::Read { addr, width, value } => {
            format!("r {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Write { addr, width, value } => {
            format!("w {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Line(l) => l.to_string(),
    }
}

/// Write one event as a line with its newline.
pub fn write_event(w: &mut dyn Write, ev: &MmrEvent<'_>) -> io::Result<()> {
    match *ev {
        MmrEvent::Read { addr, width, value } => {
            writeln!(w, "r {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Write { addr, width, value } => {
            writeln!(w, "w {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Line(l) => {
            w.write_all(l.as_bytes())?;
            w.write_all(b"\n")
        }
    }
}

/// Write one `trace.log` entry with its newline.
pub fn write_entry(w: &mut dyn Write, name: &str, mmr_count: u64) -> io::Result<()> {
    writeln!(w, "{name}\t{mmr_count}")
}

/// Parse one `mmr.log` line (without its newline). A line that starts like an access but does
/// not parse strictly (uppercase hex, a leading zero in the value, an unknown size) is
/// returned as [`Entry::Line`], so re-formatting it reproduces the input only when it was
/// written in the canonical form.
pub fn parse_line(line: &str) -> Entry {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if let Some(e) = parse_access(line) {
        return e;
    }
    Entry::Line(line.to_string())
}

fn parse_access(line: &str) -> Option<Entry> {
    let (kind, rest) = line.split_once(' ')?;
    if kind != "r" && kind != "w" {
        return None;
    }
    let (addr, rest) = rest.split_once('/')?;
    let (size, value) = rest.split_once('=')?;
    if addr.len() != 8 || !is_lower_hex(addr) || !is_lower_hex(value) || value.is_empty() {
        return None;
    }
    if value.len() > 1 && value.starts_with('0') || value.len() > 16 {
        return None;
    }
    let width = Width::from_bytes(size.parse::<u8>().ok()?)?;
    let addr = u32::from_str_radix(addr, 16).ok()?;
    let value = u64::from_str_radix(value, 16).ok()?;
    Some(if kind == "r" {
        Entry::Read { addr, width, value }
    } else {
        Entry::Write { addr, width, value }
    })
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse one `trace.log` line into `(name, mmr_count)`.
pub fn parse_entry(line: &str) -> Option<(&str, u64)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (name, count) = line.rsplit_once('\t')?;
    Some((name, count.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_lines() {
        let cases: [(MmrEvent<'_>, &str); 5] = [
            (
                MmrEvent::Read {
                    addr: 0x2000_0004,
                    width: Width::B4,
                    value: 0x100,
                },
                "r 20000004/4=100",
            ),
            (
                MmrEvent::Write {
                    addr: 0x200c_1000,
                    width: Width::B4,
                    value: 0,
                },
                "w 200c1000/4=0",
            ),
            (
                MmrEvent::Write {
                    addr: 0x200d_0394,
                    width: Width::B1,
                    value: 0x80,
                },
                "w 200d0394/1=80",
            ),
            (
                MmrEvent::Read {
                    addr: 0x1fc0_1004,
                    width: Width::B2,
                    value: 0xabcd,
                },
                "r 1fc01004/2=abcd",
            ),
            (
                MmrEvent::Line("interrupt 11 -> 11a01570"),
                "interrupt 11 -> 11a01570",
            ),
        ];
        for (ev, line) in cases {
            assert_eq!(format_event(&ev), line);
            let mut v = Vec::new();
            write_event(&mut v, &ev).unwrap();
            assert_eq!(v, format!("{line}\n").into_bytes());
            let back = parse_line(line);
            let expect = match ev {
                MmrEvent::Read { addr, width, value } => Entry::Read { addr, width, value },
                MmrEvent::Write { addr, width, value } => Entry::Write { addr, width, value },
                MmrEvent::Line(l) => Entry::Line(l.to_string()),
            };
            assert_eq!(back, expect);
        }
    }

    #[test]
    fn non_canonical_access_lines_stay_lines() {
        for l in [
            "r 20000004/4=0100",
            "r 20000004/4=1F",
            "r 2000004/4=1",
            "r 20000004/3=1",
            "r 20000004/4=",
        ] {
            assert_eq!(parse_line(l), Entry::Line(l.to_string()));
        }
        assert_eq!(parse_line("rti\r"), Entry::Line("rti".to_string()));
        assert_eq!(parse_entry("init_cgu\t3"), Some(("init_cgu", 3)));
        assert_eq!(parse_entry("a\tb\t12"), Some(("a\tb", 12)));
        assert_eq!(parse_entry("nocount"), None);
    }
}
