//! The hardware read pass (`tools/hw-sweep/`) against its fixture, a unit's master MMR reads at
//! the test OS's monitor (`hw_sweep/unit-master-p2-read.tsv`, masked by `tools/hw-sweep/
//! reads.tsv`), and the tables made from it (`crates/bus/src/measured/`,
//! `docs/devices/measured.md`).
//!
//! - **The fixture** is whole and masked: its header names the chain and the images' SHA-256
//!   prefixes, every row is a record, and no row a masked or skipped range of reads.tsv touches
//!   holds a value.
//! - **The measured tables** agree with it: every reset value is what the unit read, no
//!   reset-value register faults, and (with `python3`) `read_faults.tsv` is what
//!   `sweep.py read-faults` makes from the fixture.
//! - **The emulator's read pass** matches it apart from `tools/hw-sweep/known.tsv`'s entries;
//!   an unlisted difference or a stale entry fails. Needs `python3`, `BFIN_GNU_BIN` (the
//!   Blackfin toolchain that builds the probe routine), `HW_SWEEP_BOOTLOADER` (the waffle-boot
//!   image the unit ran) and `HW_SWEEP_TESTOS` (the test OS with its monitor), both with the
//!   SHA-256 prefixes in the fixture's header, and runs `EMU_XY` (a release build; else this
//!   build's `emu-xy`, which is slow in a debug build). Reports itself SKIPPED otherwise.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture() -> PathBuf {
    root().join("crates/cli/tests/hw_sweep/unit-master-p2-read.tsv")
}

/// A record file: its `# key value` header lines and its rows by (address, width, step), as
/// (result, value, class).
struct Records {
    head: BTreeMap<String, String>,
    rows: BTreeMap<(u32, u32, String), (String, String, String)>,
}

fn records(path: &Path) -> Records {
    let text = std::fs::read_to_string(path).unwrap();
    let mut head = BTreeMap::new();
    let mut rows = BTreeMap::new();
    let mut columns = false;
    for (n, line) in text.lines().enumerate() {
        if let Some(h) = line.strip_prefix("# ") {
            let (k, v) = h.split_once(' ').unwrap_or((h, ""));
            head.insert(k.to_string(), v.to_string());
            continue;
        }
        if !columns {
            assert_eq!(
                line,
                "addr\twidth\tstep\tresult\tvalue\tclass",
                "line {}",
                n + 1
            );
            columns = true;
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 6, "line {}: {line}", n + 1);
        let addr = u32::from_str_radix(f[0], 16).unwrap();
        let width: u32 = f[1].parse().unwrap();
        assert!(matches!(width, 8 | 16 | 32), "line {}", n + 1);
        let key = (addr, width, f[2].to_string());
        let old = rows.insert(key, (f[3].to_string(), f[4].to_string(), f[5].to_string()));
        assert!(old.is_none(), "line {}: a second row", n + 1);
    }
    Records { head, rows }
}

/// The 16-hex-digit prefix `name=` gives in a `chain` header.
fn chain_sha<'a>(chain: &'a str, name: &str) -> Option<&'a str> {
    chain
        .split(' ')
        .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
        .filter(|v| v.len() == 16 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[test]
fn the_fixture_is_whole_and_masked() {
    let f = records(&fixture());
    for (k, v) in [("side", "unit"), ("core", "master"), ("pass", "read")] {
        assert_eq!(f.head.get(k).map(String::as_str), Some(v), "header {k}");
    }
    let chain = f.head.get("chain").expect("a chain header");
    for image in ["waffle-boot", "testos"] {
        assert!(
            chain_sha(chain, image).is_some(),
            "the chain names {image}'s SHA-256"
        );
    }
    assert!(f.head.contains_key("masked"), "masked by reads.tsv");
    let mut ok = 0;
    for ((a, _, _), (res, val, _)) in &f.rows {
        match res.as_str() {
            "ok" => {
                assert!(
                    val.len() <= 8 && u32::from_str_radix(val, 16).is_ok(),
                    "{a:08x}: {val}"
                );
                ok += 1;
            }
            "exc2e" | "masked" | "skipped" => assert_eq!(val, "-", "{a:08x}"),
            other => panic!("{a:08x}: result {other}"),
        }
    }
    assert!(ok > 30_000, "{ok} values");
    // no value inside a range reads.tsv masks or skips for the master
    let reads = std::fs::read_to_string(root().join("tools/hw-sweep/reads.tsv")).unwrap();
    let mut hidden = Vec::new();
    for line in reads.lines().filter(|l| !l.starts_with('#')).skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if !matches!(f[2], "master" | "both") || !matches!(f[3], "masked" | "skip" | "labelled") {
            continue;
        }
        let s = u32::from_str_radix(f[0], 16).unwrap();
        let e = u32::from_str_radix(f[1], 16).unwrap();
        hidden.push((s, e));
    }
    assert!(!hidden.is_empty());
    for ((a, w, _), (res, _, _)) in &f.rows {
        let end = a + w / 8 - 1;
        if hidden.iter().any(|&(s, e)| *a <= e && end >= s) {
            assert!(
                res == "masked" || res == "skipped" || res == "exc2e",
                "{a:08x} holds a value reads.tsv hides"
            );
        }
    }
}

#[test]
fn the_measured_tables_agree_with_the_fixture() {
    let f = records(&fixture());
    let faults = bus::ReadFaults::bf703_master();
    let mut faulted = 0;
    for ((a, w, _), (res, _, _)) in &f.rows {
        if *w != 32 {
            continue;
        }
        assert_eq!(faults.faults(*a), res == "exc2e", "{a:08x}: {res}");
        faulted += usize::from(res == "exc2e");
    }
    assert!(faulted > 50_000, "{faulted} faults");
    for &(a, v) in bus::measured::reset_values() {
        let (res, val, _) = &f.rows[&(a, 32, "r".to_string())];
        assert_eq!(res, "ok", "{a:08x}");
        assert_eq!(u32::from_str_radix(val, 16).unwrap(), v, "{a:08x}");
    }
    let Some(dir) = scratch("measured") else {
        return;
    };
    let out = dir.join("read_faults.tsv");
    let o = Command::new("python3")
        .arg("-I")
        .arg(root().join("tools/hw-sweep/sweep.py"))
        .arg("read-faults")
        .arg(fixture())
        .arg("--out")
        .arg(&out)
        .output();
    let Ok(o) = o else {
        eprintln!("SKIPPED (the generated table's check): needs python3");
        return;
    };
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let made = std::fs::read_to_string(&out).unwrap();
    let kept =
        std::fs::read_to_string(root().join("crates/bus/src/measured/read_faults.tsv")).unwrap();
    assert!(
        made == kept,
        "crates/bus/src/measured/read_faults.tsv is not what sweep.py read-faults makes"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A fresh directory of this test's own under the system's temporary folder.
fn scratch(name: &str) -> Option<PathBuf> {
    let d = std::env::temp_dir().join(format!("emu-xy-hw-sweep-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

#[test]
fn the_emulator_read_pass_matches_the_unit() {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let (Some(bootloader), Some(testos), Some(_)) = (
        env("HW_SWEEP_BOOTLOADER"),
        env("HW_SWEEP_TESTOS"),
        env("BFIN_GNU_BIN"),
    ) else {
        eprintln!("SKIPPED: needs HW_SWEEP_BOOTLOADER, HW_SWEEP_TESTOS and BFIN_GNU_BIN");
        return;
    };
    if Command::new("python3").arg("-V").output().is_err() {
        eprintln!("SKIPPED: needs python3");
        return;
    }
    let exe = env("EMU_XY").unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_emu-xy")));
    let dir = scratch("pass").expect("a scratch directory");
    let emu = dir.join("emu-master-p2-read.tsv");
    let sweep = root().join("tools/hw-sweep/sweep.py");
    let o = Command::new("python3")
        .arg("-I")
        .arg(&sweep)
        .args(["emu", "--bootloader"])
        .arg(&bootloader)
        .arg("--testos")
        .arg(&testos)
        .arg("--out")
        .arg(&emu)
        .arg("--run-dir")
        .arg(dir.join("run"))
        .env("EMU_XY", &exe)
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "sweep.py emu: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let unit = records(&fixture());
    let ours = records(&emu);
    let (uc, ec) = (&unit.head["chain"], &ours.head["chain"]);
    for image in ["waffle-boot", "testos"] {
        if chain_sha(uc, image) != chain_sha(ec, image) {
            eprintln!(
                "SKIPPED: {image} is not the image the unit ran ({:?} against {:?})",
                chain_sha(ec, image),
                chain_sha(uc, image)
            );
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
    }
    let o = Command::new("python3")
        .arg("-I")
        .arg(&sweep)
        .arg("compare")
        .arg(fixture())
        .arg(&emu)
        .arg("--known")
        .arg(root().join("tools/hw-sweep/known.tsv"))
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&o.stdout);
    eprintln!("{}", report.lines().take(5).collect::<Vec<_>>().join("\n"));
    assert!(
        o.status.success(),
        "differences known.tsv does not list, or entries that no longer differ:\n{report}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
