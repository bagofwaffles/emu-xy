//! Byte compatibility with the reference boot emulator's logs, checked against a real run directory
//! when one is named by `REF_RUN_DIR` (a directory holding `mmr.log` and `trace.log` written by the
//! reference). Without it the test reports itself skipped by printing so and returning: the logs
//! come from TE's images and never enter this repository.
//!
//! What is checked: every `mmr.log` line parses; every access line re-formats to the same
//! bytes; the file is `\n`-terminated lines; every `trace.log` line parses as `name\tcount`
//! with counts that never decrease and never exceed the `mmr.log` line count; and a log
//! written by this crate from the parsed entries is byte-identical to the original.

use cpu_api::MmrEvent;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use trace::format::{parse_entry, parse_line, write_event, Entry};

fn run_dir() -> Option<PathBuf> {
    let d = std::env::var_os("REF_RUN_DIR")?;
    let p = PathBuf::from(d);
    if p.join("mmr.log").is_file() && p.join("trace.log").is_file() {
        Some(p)
    } else {
        eprintln!(
            "skipped: REF_RUN_DIR={} has no mmr.log/trace.log",
            p.display()
        );
        None
    }
}

#[test]
fn mmr_log_round_trips_byte_for_byte() {
    let Some(dir) = run_dir() else {
        eprintln!("skipped: REF_RUN_DIR not set");
        return;
    };
    let data = fs::read(dir.join("mmr.log")).unwrap();
    assert!(
        data.ends_with(b"\n") || data.is_empty(),
        "mmr.log must end in a newline"
    );
    let text = String::from_utf8(data.clone()).expect("mmr.log is UTF-8");
    let mut out = Vec::with_capacity(data.len());
    let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
    let mut lines = 0u64;
    for line in text.lines() {
        lines += 1;
        let entry = parse_line(line);
        let key = match &entry {
            Entry::Read { width, .. } => format!("r /{}", width.bytes()),
            Entry::Write { width, .. } => format!("w /{}", width.bytes()),
            Entry::Line(l) => {
                let head = l.split(' ').next().unwrap_or("");
                let head = head.trim_end_matches(|c: char| c.is_ascii_hexdigit());
                format!("line {head}")
            }
        };
        *kinds.entry(key).or_default() += 1;
        let ev = match &entry {
            Entry::Read { addr, width, value } => MmrEvent::Read {
                addr: *addr,
                width: *width,
                value: *value,
            },
            Entry::Write { addr, width, value } => MmrEvent::Write {
                addr: *addr,
                width: *width,
                value: *value,
            },
            Entry::Line(l) => MmrEvent::Line(l),
        };
        write_event(&mut out, &ev).unwrap();
    }
    assert_eq!(out.len(), data.len(), "re-written mmr.log length differs");
    if out != data {
        let i = out.iter().zip(&data).position(|(a, b)| a != b).unwrap();
        panic!(
            "re-written mmr.log differs at byte {i}: {:?} vs {:?}",
            String::from_utf8_lossy(&out[i.saturating_sub(40)..(i + 40).min(out.len())]),
            String::from_utf8_lossy(&data[i.saturating_sub(40)..(i + 40).min(data.len())])
        );
    }
    let accesses: u64 = kinds
        .iter()
        .filter(|(k, _)| k.starts_with("r ") || k.starts_with("w "))
        .map(|(_, n)| n)
        .sum();
    eprintln!("mmr.log: {lines} lines, {accesses} access lines re-formatted identically; kinds:");
    for (k, n) in &kinds {
        eprintln!("  {n:>9}  {k}");
    }
    assert!(
        accesses > 0,
        "a run with no MMR access lines proves nothing"
    );

    let tdata = fs::read_to_string(dir.join("trace.log")).unwrap();
    let mut last = 0u64;
    let mut entries = 0u64;
    let mut names: BTreeMap<&str, u64> = BTreeMap::new();
    for line in tdata.lines() {
        let (name, count) = parse_entry(line).unwrap_or_else(|| panic!("trace.log line {line:?}"));
        assert!(count >= last, "trace.log counts decrease at {line:?}");
        assert!(count <= lines, "trace.log count beyond mmr.log at {line:?}");
        last = count;
        entries += 1;
        *names.entry(name).or_default() += 1;
    }
    let mut rewritten = String::new();
    for line in tdata.lines() {
        let (name, count) = parse_entry(line).unwrap();
        rewritten.push_str(name);
        rewritten.push('\t');
        rewritten.push_str(&count.to_string());
        rewritten.push('\n');
    }
    assert_eq!(rewritten, tdata, "re-written trace.log differs");
    eprintln!(
        "trace.log: {entries} entries, {} distinct names, all re-written identically",
        names.len()
    );
}
