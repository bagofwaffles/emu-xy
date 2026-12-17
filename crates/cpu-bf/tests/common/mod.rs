//! Shared test harness: run the GNU Blackfin objdump on bytes, normalise both texts, compare.
//!
//! objdump's output is data used as a cross-check; nothing here is derived from its source.
//! The normalisation rules are listed in `docs/decoder.md` ("Comparing with objdump"); each has
//! a negative control in `tests/normalise.rs`.

#![allow(dead_code, clippy::format_in_format_args)]

pub mod disposition;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use cpu_bf::decode::{decode, format_insn, DecodeError, Insn};

/// Locate `bfin-elf-objdump`: `$BFIN_OBJDUMP`, then a toolchain beside
/// `$OPXY_IMAGES` (`$OPXY_IMAGES/../tools/blackfin-plus-gnu/install/bin`), then `PATH`.
pub fn objdump() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BFIN_OBJDUMP") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(img) = std::env::var("OPXY_IMAGES") {
        let p = PathBuf::from(img).join("../tools/blackfin-plus-gnu/install/bin/bfin-elf-objdump");
        if p.is_file() {
            return Some(p);
        }
    }
    let ok = Command::new("bfin-elf-objdump")
        .arg("--version")
        .output()
        .map(|o| o.status.success());
    if ok.unwrap_or(false) {
        return Some(PathBuf::from("bfin-elf-objdump"));
    }
    None
}

/// One instruction as objdump lists it.
#[derive(Clone, Debug)]
pub struct ObjInsn {
    pub addr: u32,
    pub len: u32,
    pub text: String,
}

impl ObjInsn {
    pub fn illegal(&self) -> bool {
        // "ILLEGAL", or a parallel instruction with an ILLEGAL slot (objdump marks those
        // "ILLEGAL PARALLEL INSTRUCTION" and steps 2 bytes)
        self.text.to_ascii_lowercase().contains("illegal")
    }
}

/// Run `objdump -b binary -m bfin -D -z --adjust-vma=base` on `bytes`; `None` if objdump
/// exits abnormally (this objdump aborts on some encodings).
pub fn try_objdump(tool: &PathBuf, bytes: &[u8], base: u32, tag: &str) -> Option<Vec<ObjInsn>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let path = dir.join(format!("wp10-{tag}-{}.bin", std::process::id()));
    std::fs::File::create(&path)
        .and_then(|mut f| f.write_all(bytes))
        .expect("write temp file");
    let out = Command::new(tool)
        .args([
            "-b",
            "binary",
            "-m",
            "bfin",
            "-D",
            "-z",
            &format!("--adjust-vma=0x{base:x}"),
        ])
        .arg(&path)
        .output()
        .expect("run objdump");
    let _ = std::fs::remove_file(&path);
    if !out.status.success() {
        return None;
    }
    Some(parse_objdump(&String::from_utf8_lossy(&out.stdout)))
}

/// Run objdump over `bytes` in pieces split at `cuts` (byte offsets where an instruction starts,
/// ascending, beginning with 0). A piece on which objdump aborts is split in two at a cut until
/// it is a single piece; those are returned as aborted ranges `(start, end)` (byte offsets).
pub fn objdump_pieces(
    tool: &PathBuf,
    bytes: &[u8],
    base: u32,
    cuts: &[usize],
    tag: &str,
) -> (Vec<ObjInsn>, Vec<(usize, usize)>) {
    let mut out = Vec::new();
    let mut aborted = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    // initial pieces of about 256 KB
    let mut start = 0;
    let mut k = 0;
    while start < cuts.len() {
        let mut end = start + 1;
        while end < cuts.len() && cuts[end] - cuts[start] < 256 * 1024 {
            end += 1;
        }
        stack.push((start, end));
        start = end;
        k += 1;
    }
    let _ = k;
    stack.reverse();
    while let Some((a, b)) = stack.pop() {
        let lo = cuts[a];
        let hi = if b < cuts.len() { cuts[b] } else { bytes.len() };
        match try_objdump(tool, &bytes[lo..hi], base.wrapping_add(lo as u32), tag) {
            Some(mut v) => {
                // objdump may run past `hi` with a long instruction at the end; keep what starts
                // inside
                v.retain(|x| (x.addr.wrapping_sub(base) as usize) < hi);
                out.extend(v);
            }
            None if b - a > 1 => {
                let m = (a + b) / 2;
                stack.push((m, b));
                stack.push((a, m));
            }
            None => aborted.push((lo, hi)),
        }
    }
    (out, aborted)
}

/// Parse objdump's listing: `addr:\tbytes\ttext`, with continuation lines holding only bytes.
pub fn parse_objdump(s: &str) -> Vec<ObjInsn> {
    let mut v: Vec<ObjInsn> = Vec::new();
    for line in s.lines() {
        let Some((a, rest)) = line.split_once(":\t") else {
            continue;
        };
        let Ok(addr) = u32::from_str_radix(a.trim(), 16) else {
            continue;
        };
        let (bytes, text) = match rest.split_once('\t') {
            Some((b, t)) => (b, t.trim()),
            None => (rest, ""),
        };
        let n = bytes.split_whitespace().filter(|b| b.len() == 2).count() as u32;
        if text.is_empty() {
            // a continuation line follows a 4-byte line of a 6- or 8-byte instruction; a
            // text-less line after a 2-byte line is a truncated parcel at the end of the input
            if let Some(last) = v.last_mut() {
                if last.len == 4 && n == 4 && last.addr.wrapping_add(last.len) == addr {
                    last.len += n;
                    continue;
                }
            }
            v.push(ObjInsn {
                addr,
                len: n,
                text: "<truncated>".into(),
            });
            continue;
        }
        v.push(ObjInsn {
            addr,
            len: n,
            text: text.to_string(),
        });
    }
    v
}

/// Normalise an instruction text for comparison: lower case, comments dropped, `0x0x` fixed,
/// whitespace and the final `;` removed, every numeric literal replaced by its value modulo
/// 2^32 in hexadecimal, and the documented syntax rewrites applied.
pub fn normalise(text: &str) -> String {
    let mut s = text.to_ascii_lowercase();
    while let Some(i) = s.find("/*") {
        let j = s[i..].find("*/").map(|j| i + j + 2).unwrap_or(s.len());
        s.replace_range(i..j, "");
    }
    s = s.replace("0x0x", "0x");
    // drop whitespace, keeping one space only where it separates two word characters
    let c: Vec<char> = s.trim().chars().collect();
    let mut t = String::with_capacity(c.len());
    let word = |x: char| x.is_ascii_alphanumeric() || x == '_' || x == '.';
    for (i, &ch) in c.iter().enumerate() {
        if ch.is_whitespace() {
            let prev = t.chars().last();
            let next = c[i + 1..].iter().find(|x| !x.is_whitespace());
            if let (Some(p), Some(n)) = (prev, next) {
                if word(p) && word(*n) && !t.ends_with(' ') {
                    t.push(' ');
                }
            }
        } else {
            t.push(ch);
        }
    }
    let s = t.trim_end_matches(';').to_string();
    let s = canon_numbers(&s);
    let s: String = s.chars().filter(|c| *c != ' ').collect();
    rewrite(&s)
}

fn canon_numbers(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        let prev = if i > 0 { b[i - 1] } else { b' ' };
        let ident = prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' || prev == b':';
        let neg = b[i] == b'-'
            && i + 1 < b.len()
            && b[i + 1].is_ascii_digit()
            && !(prev.is_ascii_alphanumeric() || prev == b')' || prev == b']');
        if (b[i].is_ascii_digit() && !ident) || neg {
            let start = i;
            if neg {
                i += 1;
            }
            let (radix, digits_start) = if b[i] == b'0' && i + 1 < b.len() && b[i + 1] == b'x' {
                (16, i + 2)
            } else {
                (10, i)
            };
            let mut j = digits_start;
            while j < b.len() && (b[j] as char).is_digit(radix) {
                j += 1;
            }
            let v = i128::from_str_radix(&s[digits_start..j], radix).unwrap_or(0);
            let v = if neg { -v } else { v };
            let _ = start;
            out.push_str(&format!("#{:x}", (v as i64 as u64) & 0xffff_ffff));
            i = j;
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

/// Syntax rewrites between objdump's spelling and the PRM's; each is listed with its reason in
/// `docs/decoder.md` and has a negative control.
pub fn rewrite(s: &str) -> String {
    let mut s = s.to_string();
    for (from, to) in REWRITES {
        s = s.replace(from, to);
    }
    // R3: MvDregToAx (p. 8-63) with the default sign extension: the PRM's XMODE table spells it
    // `(x)`, objdump omits it. Only the whole-instruction form `a0=rN(x)` / `a1=rN(x)`.
    let b = s.as_bytes();
    if b.len() == 8
        && b[0] == b'a'
        && (b[1] == b'0' || b[1] == b'1')
        && &s[2..4] == "=r"
        && b[4].is_ascii_digit()
        && &s[5..] == "(x)"
    {
        s.truncate(5);
    }
    // R3 inside a multi-issue instruction: `a1=rN(x)||`
    for a in ["a0", "a1"] {
        for n in 0..8 {
            s = s.replace(&format!("{a}=r{n}(x)||"), &format!("{a}=r{n}||"));
        }
    }
    rewrite_regs(&s)
}

/// (objdump spelling, PRM spelling), applied to both sides after whitespace removal.
pub const REWRITES: &[(&str, &str)] = &[
    // R1: the PRM's NSAT/SAT/SAT2 tables spell the default option `(ns)`; objdump omits it.
    ("(ns)", ""),
    // R2: objdump brackets the accumulator pair, `(A1:0)`; the PRM writes `a1:0`.
    ("(a1:0)", "a1:0"),
];

/// R4 to R6: rewrites that need the register names, applied after `REWRITES`.
fn rewrite_regs(s: &str) -> String {
    let mut s = s.to_string();
    for a in REGS_P {
        // R4: Comp3op `Pd = Ps + Ps` (p. 8-251), which objdump prints `Pd = Ps << 1`
        s = s.replace(&format!("={a}+{a}"), &format!("={a}<<#1"));
        // R5: LdStPmod with the same pointer and index (p. 8-174, "functions as" [Preg]);
        // objdump keeps `++` for some forms
        s = s.replace(&format!("[{a}++{a}]"), &format!("[{a}]"));
    }
    // R6: objdump brackets a register pair destination, `(R1:0) = ...`; the PRM writes `r1:0`
    if s.len() > 6
        && s.as_bytes()[0] == b'('
        && s.as_bytes()[5] == b')'
        && &s[1..2] == "r"
        && &s[3..4] == ":"
    {
        s = format!("{}{}", &s[1..5], &s[6..]);
    }
    for sep in ["||("] {
        while let Some(i) = s.find(sep) {
            let j = i + 2;
            if s.len() > j + 6
                && &s[j + 1..j + 2] == "r"
                && &s[j + 3..j + 4] == ":"
                && &s[j + 5..j + 6] == ")"
            {
                s = format!("{}{}{}", &s[..j], &s[j + 1..j + 5], &s[j + 6..]);
            } else {
                break;
            }
        }
    }
    s
}

const REGS_P: [&str; 8] = ["p0", "p1", "p2", "p3", "p4", "p5", "sp", "fp"];

/// Decode with our decoder: (length, normalised text) or None for invalid.
pub fn ours(bytes: &[u8], addr: u32) -> Option<(u32, Insn, String)> {
    match decode(bytes) {
        Ok(i) => {
            let t = format_insn(&i, addr);
            Some((u32::from(i.len), i, t))
        }
        Err(_) => None,
    }
}

/// A difference between the decoder and objdump.
#[derive(Clone, Debug)]
pub struct Diff {
    pub addr: u32,
    pub bytes: Vec<u8>,
    pub ours: Option<(u32, String)>,
    pub theirs: (u32, String),
    /// Group key: (our op or "invalid", objdump mnemonic or "illegal").
    pub key: (String, String),
}

/// The first word of objdump's text (a rough mnemonic for grouping).
pub fn mnemonic(text: &str) -> String {
    let t = text.to_ascii_lowercase();
    if t.trim().starts_with("illegal") {
        return "illegal".into();
    }
    let t = t.replace(['(', ')', ';', ','], " ");
    let toks: Vec<&str> = t.split_whitespace().collect();
    // prefer an alphabetic operator word after '=' if present
    if let Some(p) = toks.iter().position(|w| *w == "=") {
        if let Some(w) = toks.get(p + 1) {
            if w.chars().all(|c| c.is_ascii_alphabetic() || c == '_') && w.len() > 2 {
                return format!("= {w}");
            }
        }
    }
    toks.first().map(|s| s.to_string()).unwrap_or_default()
}

/// Comparison counts.
#[derive(Default, Debug)]
pub struct Stats {
    pub compared: u64,
    pub matched: u64,
    pub both_invalid: u64,
    pub diffs: Vec<Diff>,
}

impl Stats {
    pub fn groups(&self) -> BTreeMap<(String, String), (usize, Diff)> {
        let mut m: BTreeMap<(String, String), (usize, Diff)> = BTreeMap::new();
        for d in &self.diffs {
            m.entry(d.key.clone())
                .and_modify(|e| e.0 += 1)
                .or_insert((1, d.clone()));
        }
        m
    }
    pub fn report(&self, title: &str) -> String {
        let mut s = format!(
            "{title}: compared {}, matched {} ({:.4}%), both invalid {}, differences {}\n",
            self.compared,
            self.matched,
            if self.compared > 0 {
                100.0 * self.matched as f64 / self.compared as f64
            } else {
                0.0
            },
            self.both_invalid,
            self.diffs.len()
        );
        for ((a, b), (n, d)) in self.groups() {
            let hex: Vec<String> = d.bytes.iter().map(|x| format!("{x:02x}")).collect();
            s += &format!(
                "  {n:7}  {a:<14} {b:<16} e.g. {:08x} [{}] ours: {} | objdump: {}\n",
                d.addr,
                hex.join(" "),
                d.ours
                    .as_ref()
                    .map(|(l, t)| format!("({l}) {t}"))
                    .unwrap_or_else(|| why_invalid(&d.bytes, d.addr)),
                format!("({}) {}", d.theirs.0, d.theirs.1)
            );
        }
        s
    }
}

/// Compare one instruction at `addr` against objdump's (length, text).
pub fn compare_one(st: &mut Stats, bytes: &[u8], addr: u32, theirs: &ObjInsn) {
    st.compared += 1;
    let o = ours(bytes, addr);
    let their_valid = !theirs.illegal();
    match (&o, their_valid) {
        (None, false) => {
            st.both_invalid += 1;
            st.matched += 1;
            return;
        }
        (Some((len, _, text)), true)
            if *len == theirs.len && normalise(text) == normalise(&theirs.text) =>
        {
            st.matched += 1;
            return;
        }
        _ => {}
    }
    let kind = match (&o, their_valid) {
        (None, true) => "ours-invalid",
        (Some(_), false) => "objdump-invalid",
        (Some((len, _, _)), true) if *len != theirs.len => "length",
        _ => "text",
    };
    let key = (table_key(bytes), kind.to_string());
    let n = theirs.len.max(o.as_ref().map(|x| x.0).unwrap_or(8)) as usize;
    st.diffs.push(Diff {
        addr,
        bytes: bytes[..n.min(bytes.len())].to_vec(),
        ours: o.map(|(l, _, t)| (l, t)),
        theirs: (theirs.len, theirs.text.clone()),
        key,
    });
}

/// Record an instruction on which objdump aborts.
pub fn abort_diff(st: &mut Stats, bytes: &[u8], addr: u32) {
    st.compared += 1;
    let o = ours(bytes, addr);
    let key = (table_key(bytes), "objdump-abort".to_string());
    let n = 8.min(bytes.len());
    st.diffs.push(Diff {
        addr,
        bytes: bytes[..n].to_vec(),
        ours: o.map(|(l, _, t)| (l, t)),
        theirs: (0, "<abort>".into()),
        key,
    });
}

/// Grouping key: the PRM table of the first parcel, `Multi` for a multi-issue instruction.
pub fn table_key(bytes: &[u8]) -> String {
    let h = u16::from_le_bytes([bytes[0], bytes[1]]);
    if h >> 11 == 0b11001 {
        "Multi".to_string()
    } else {
        cpu_bf::decode::table_of(h).to_string()
    }
}

/// Why our decoder rejects `bytes` (for reports).
pub fn why_invalid(bytes: &[u8], addr: u32) -> String {
    match decode(bytes) {
        Err(DecodeError::IllegalCombination(i)) => {
            let v: Vec<String> = i
                .violations
                .iter()
                .flatten()
                .map(|v| format!("{v:?}"))
                .collect();
            format!(
                "illegal combination {} [{}]",
                format_insn(&i, addr),
                v.join(",")
            )
        }
        Err(e) => format!("{e:?}"),
        Ok(_) => "valid".into(),
    }
}

/// Write every difference as a tab-separated line (for analysis; `WP10_REPORT_DIR`).
pub fn dump(st: &Stats, path: &std::path::Path) {
    let mut out = String::new();
    for d in &st.diffs {
        let hex: Vec<String> = d.bytes.iter().map(|x| format!("{x:02x}")).collect();
        out += &format!(
            "{:08x}\t{}\t{}\t{}\t{}\t{}\n",
            d.addr,
            hex.join(""),
            d.key.0,
            d.key.1,
            d.ours
                .as_ref()
                .map(|(l, t)| format!("({l}) {t}"))
                .unwrap_or_else(|| why_invalid(&d.bytes, d.addr)),
            format!("({}) {}", d.theirs.0, d.theirs.1)
        );
    }
    std::fs::write(path, out).unwrap();
}

/// Disposition table: counts per class and reason, plus the unrecognised differences.
pub fn dispose(st: &Stats) -> (String, Vec<Diff>) {
    let mut by: BTreeMap<(&'static str, String), (usize, Diff)> = BTreeMap::new();
    let mut unknown = Vec::new();
    for d in &st.diffs {
        match disposition::classify(d) {
            Some((id, why)) => {
                by.entry((id, why))
                    .and_modify(|e| e.0 += 1)
                    .or_insert((1, d.clone()));
            }
            None => unknown.push(d.clone()),
        }
    }
    let mut s = String::new();
    for ((id, why), (n, d)) in &by {
        let hex: Vec<String> = d.bytes.iter().map(|x| format!("{x:02x}")).collect();
        s += &format!(
            "  {n:7}  {id:<16} {why:<44} e.g. [{}] ours: {} | objdump: {}\n",
            hex.join(" "),
            d.ours
                .as_ref()
                .map(|(l, t)| format!("({l}) {t}"))
                .unwrap_or_else(|| "invalid".into()),
            format!(
                "({}) {}",
                d.theirs.0,
                d.theirs.1.split("/*").next().unwrap_or("").trim()
            )
        );
    }
    (s, unknown)
}
