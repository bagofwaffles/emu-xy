//! The hardware sweep's passes (`tools/hw-sweep/`) against their fixtures, a unit's master MMR
//! reads at the test OS's monitor masked by `tools/hw-sweep/reads.tsv`, and the tables made from
//! them (`crates/bus/src/measured/`, `docs/devices/measured.md`). The fixtures in `hw_sweep/`:
//! the read pass (every register page, one word of each other page), the dense pass (every word
//! of the pages whose one word read a value), the fault-status pass (what a refused read leaves
//! behind; again with its clear list, twice on one boot: `-clear` and `-clear2`), the mask pass
//! (the bits TIMER0's and six DMA channels' registers keep) and its tier 2 (`mask-2`: TIMER0's
//! other registers, SPORT0, EPPI0, four CAN mailboxes of each CAN, CNT0, HADC0), the timer
//! cases (`tools/hw-sweep/cases/timer.case`: timer 7 driven through starts, stops, requests and
//! errors, with the core cycle of every record), and the slave's read pass
//! (`unit-slave-p2-read.tsv`, read through the master monitor's PEEK). Those of 2026-12-20: the
//! second timer set's and timer 6's cases (`case-timer2`, `case-timer6` with its `-u2` and
//! `-unarmed` runs), the core timer's (`case-coretimer`, `-k3`, `-unarmed`), the single-bit mask
//! pass (`mask-bits`) and the boot stage's read pass at waffle-boot's held mode on both chips
//! (`unit-master-stage-bootloader.tsv`, `unit-slave-stage-bootloader.tsv`).
//!
//! - **The fixtures** are whole and masked: each header names its pass and the chain with the
//!   images' SHA-256 prefixes, every row is a record, and no row a masked or skipped range of
//!   reads.tsv touches holds a value. The dense fixture writes each run of equal words as one
//!   `a-b` row; it reads back as one row a word. The case fixture holds only reads of the
//!   registers the case routine may read (TIMER0, PORTA to PORTC, WDOG0, `TRU0_GCTL`, the SEC's
//!   `FCTL` and source registers) and needs no mask.
//! - **The measured tables** agree with them: every reset value is what the unit read, no
//!   reset-value register faults, every measured constant is what the unit read, and (with
//!   `python3`) `read_faults.tsv` is what `sweep.py read-faults` makes from the read and dense
//!   fixtures.
//! - **The emulator's passes** match them apart from the known lists' entries
//!   (`tools/hw-sweep/known.tsv` for the master's read pass, `known-PASS.tsv` for the others,
//!   `known-slave.tsv` for the slave's); an
//!   unlisted difference or a stale entry fails. Needs `python3`, `BFIN_GNU_BIN` (the Blackfin
//!   toolchain that builds the probe routines), `HW_SWEEP_BOOTLOADER` (the waffle-boot image the
//!   unit ran) and `HW_SWEEP_TESTOS` (the test OS with its monitor), both with the SHA-256
//!   prefixes in the fixtures' headers, and runs `EMU_XY` (a release build; else this build's
//!   `emu-xy`, which is slow in a debug build). Reports itself SKIPPED otherwise. The passes run
//!   one at a time: they share `sweep.py`'s build directory. The timer cases run on the timed
//!   tier, so their `time` rules are compared between the two sides too. Every pass runs under
//!   emu-xy's default, every hardware-true rule (`docs/board.md`, "Strict behaviours"), and a
//!   second time with the reference boot emulator's readings (`sweep.py --reference-compatible`,
//!   the board's `[strict] hardware_true = false`; the timer cases keep the GP timers'
//!   hardware-true rules there, `--gp-timer-hardware`), each against the known list's entries
//!   for its setting (its `setting` column: `hardware-true`, `reference-compatible`, or empty
//!   for both).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture() -> PathBuf {
    fixture_of("read")
}

/// The unit's masked record file of a pass on the master.
fn fixture_of(pass: &str) -> PathBuf {
    fixture_named(&format!("master-p2-{pass}"))
}

/// The unit's masked record file `unit-NAME.tsv`.
fn fixture_named(name: &str) -> PathBuf {
    root().join(format!("crates/cli/tests/hw_sweep/unit-{name}.tsv"))
}

/// The known list of a pass.
fn known_of(pass: &str) -> PathBuf {
    root().join(match pass {
        "read" => "tools/hw-sweep/known.tsv".to_string(),
        p => format!("tools/hw-sweep/known-{p}.tsv"),
    })
}

/// The passes whose emulator runs share `sweep.py`'s build directory: one at a time.
static SWEEP: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A record file: its `# key value` header lines and its rows by (address, width, step), as
/// (result, value, class). A run row (`a-b`, 32-bit) is one row a word from `a` to `b`.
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
        let width: u32 = f[1].parse().unwrap();
        assert!(matches!(width, 8 | 16 | 32), "line {}", n + 1);
        let (lo, hi) = match f[0].split_once('-') {
            Some((lo, hi)) => {
                let (lo, hi) = (
                    u32::from_str_radix(lo, 16).unwrap(),
                    u32::from_str_radix(hi, 16).unwrap(),
                );
                assert!(
                    width == 32 && lo % 4 == 0 && hi % 4 == 0 && hi > lo,
                    "line {}: a run is of whole words",
                    n + 1
                );
                (lo, hi)
            }
            None => {
                let a = u32::from_str_radix(f[0], 16).unwrap();
                (a, a)
            }
        };
        for addr in (lo..=hi).step_by(if lo == hi { 1 } else { 4 }) {
            let key = (addr, width, f[2].to_string());
            let old = rows.insert(key, (f[3].to_string(), f[4].to_string(), f[5].to_string()));
            assert!(old.is_none(), "line {}: a second row", n + 1);
        }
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

/// A pass's fixture, checked whole and masked: its header (side, core, pass, the chain's image
/// hashes, the mask), each row's result and value, and no value where reads.tsv masks or skips
/// for the master. Returns it and the number of rows with a value.
fn whole_and_masked(pass: &str, results: &[&str]) -> (Records, usize) {
    whole_and_masked_file(&fixture_of(pass), "master", pass, results)
}

/// The same for the fixture at `path`, of `core`. In a mask pass's fixture a masked range hides
/// the saved and restored values only: the ones and zeros read-backs are the written pattern
/// through the register's writable bits, which is what the pass measures.
fn whole_and_masked_file(
    path: &Path,
    core: &str,
    pass: &str,
    results: &[&str],
) -> (Records, usize) {
    let f = records(path);
    for (k, v) in [("side", "unit"), ("core", core), ("pass", pass)] {
        assert_eq!(
            f.head.get(k).map(String::as_str),
            Some(v),
            "{pass}: header {k}"
        );
    }
    let chain = f.head.get("chain").expect("a chain header");
    for image in ["waffle-boot", "testos"] {
        assert!(
            chain_sha(chain, image).is_some(),
            "{pass}: the chain names {image}'s SHA-256"
        );
    }
    assert!(f.head.contains_key("masked"), "{pass}: masked by reads.tsv");
    let mut ok = 0;
    for ((a, _, step), (res, val, _)) in &f.rows {
        match res.as_str() {
            // `cleared`: the value the fault-status pass's clear list wrote
            "ok" | "cleared" => {
                assert!(
                    val.len() <= 8 && u32::from_str_radix(val, 16).is_ok(),
                    "{pass} {a:08x} {step}: {val}"
                );
                ok += 1;
            }
            r if results.contains(&r) => assert_eq!(val, "-", "{pass} {a:08x} {step}"),
            other => panic!("{pass} {a:08x} {step}: result {other}"),
        }
    }
    // no value inside a range reads.tsv masks or skips for the master
    let reads = std::fs::read_to_string(root().join("tools/hw-sweep/reads.tsv")).unwrap();
    let mut hidden = Vec::new();
    for line in reads.lines().filter(|l| !l.starts_with('#')).skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if (f[2] != core && f[2] != "both") || !matches!(f[3], "masked" | "skip" | "labelled") {
            continue;
        }
        let s = u32::from_str_radix(f[0], 16).unwrap();
        let e = u32::from_str_radix(f[1], 16).unwrap();
        hidden.push((s, e));
    }
    assert!(!hidden.is_empty());
    let mask_pass = pass.starts_with("mask");
    for ((a, w, step), (res, _, _)) in &f.rows {
        let end = a + w / 8 - 1;
        if mask_pass && (step == "ones" || step == "zeros") {
            continue;
        }
        if hidden.iter().any(|&(s, e)| *a <= e && end >= s) {
            assert!(
                res == "masked" || res == "skipped" || res == "exc2e",
                "{pass}: {a:08x} holds a value reads.tsv hides"
            );
        }
    }
    (f, ok)
}

#[test]
fn the_fixture_is_whole_and_masked() {
    let (_, ok) = whole_and_masked("read", &["exc2e", "masked", "skipped"]);
    assert!(ok > 30_000, "{ok} values");
}

/// The dense pass: 250 pages of 1024 words each, each word read once (step `r`).
#[test]
fn the_dense_fixture_is_whole_and_masked() {
    let (f, ok) = whole_and_masked("dense", &["exc2e", "masked", "skipped"]);
    assert_eq!(f.rows.len(), 250 * 1024);
    let mut pages = std::collections::BTreeSet::new();
    for (a, w, step) in f.rows.keys() {
        assert!(*w == 32 && step == "r" && a % 4 == 0, "{a:08x} {w} {step}");
        pages.insert(a & !0xfff);
    }
    assert_eq!(pages.len(), 250);
    assert!(ok > 200_000, "{ok} values");
}

/// The fault-status pass: ten cases, each the status set before and after one read, and what
/// the exception handler saw; every case but the control's read was refused with 0x2E.
#[test]
fn the_fault_status_fixture_is_whole_and_masked() {
    let (f, _) = whole_and_masked("fault-status", &["exc2e", "noexc"]);
    let reads: Vec<_> = f
        .rows
        .iter()
        .filter(|((_, _, step), _)| step.ends_with("-read"))
        .collect();
    assert_eq!(reads.len(), 10);
    for ((a, _, step), (res, _, _)) in reads {
        let want = if step == "c0-read" { "ok" } else { "exc2e" };
        assert_eq!(res, want, "{a:08x} {step}");
    }
}

/// The mask pass: each register saved, written with ones and zeros, restored, and the restore
/// held.
#[test]
fn the_mask_fixture_is_whole_and_masked() {
    let (f, _) = whole_and_masked("mask", &[]);
    let mut regs = std::collections::BTreeSet::new();
    for ((a, _, step), (res, _, class)) in &f.rows {
        assert_eq!(res, "ok", "{a:08x} {step}");
        regs.insert(*a);
        if step == "restore" {
            assert!(class.contains("restore=held"), "{a:08x}: {class}");
        }
    }
    assert_eq!(regs.len(), 121);
    assert_eq!(f.rows.len(), 4 * 121);
}

/// Mask tier 2: 119 registers; the 8 CAN mailbox `LENGTH` words held bits outside their pattern
/// and were left unwritten (`busy`), every other register was restored and held. The mailbox
/// words are RAM with power-on contents: their saved and restored values are masked.
#[test]
fn the_mask_2_fixture_is_whole_and_masked() {
    let (f, _) = whole_and_masked("mask-2", &["masked"]);
    let mut regs = std::collections::BTreeSet::new();
    let (mut busy, mut held) = (0, 0);
    for ((a, _, step), (res, _, class)) in &f.rows {
        regs.insert(*a);
        let mailbox =
            (0x2006_c400..0x2006_c800).contains(a) || (0x2006_d400..0x2006_d800).contains(a);
        match step.as_str() {
            "save" | "restore" if mailbox => assert_eq!(res, "masked", "{a:08x} {step}"),
            _ => assert_eq!(res, "ok", "{a:08x} {step}"),
        }
        busy += usize::from(step == "save" && class.contains("busy"));
        if step == "restore" {
            assert!(class.contains("restore=held"), "{a:08x}: {class}");
            held += 1;
        }
    }
    assert_eq!((regs.len(), busy, held), (119, 8, 111));
    assert_eq!(f.rows.len(), 119 + 3 * 111);
}

/// The fault-status pass with `--clear-status`, run twice on the same boot: before every case
/// the routine writes 1 to `TRU0_STAT` bits 1:0 and `SEC0_GSTAT` bit 30. The facts the docs give
/// as measured (`docs/devices/measured.md`) are read here from the fixtures.
#[test]
fn the_fault_status_clear_fixtures_are_whole() {
    let one = whole_and_masked_file(
        &fixture_of("fault-status-clear"),
        "master",
        "fault-status",
        &["exc2e", "noexc"],
    )
    .0;
    let two = whole_and_masked_file(
        &fixture_of("fault-status-clear2"),
        "master",
        "fault-status",
        &["exc2e", "noexc"],
    )
    .0;
    let v = |f: &Records, a: u32, step: &str| {
        let (res, val, _) = &f.rows[&(a, 32, step.to_string())];
        assert_eq!(res, "ok", "{a:08x} {step}");
        u32::from_str_radix(val, 16).unwrap()
    };
    let (gstat, tru_stat, tru_addr, cgu, smpu) = (
        0x2000_4004,
        0x2000_17ec,
        0x2000_17e8,
        0x2000_2008,
        0x2000_6004,
    );
    for f in [&one, &two] {
        assert!(f.head["plan"].ends_with(" clear"), "{}", f.head["plan"]);
        for c in 0..10 {
            for a in [tru_stat, gstat] {
                let (res, _, _) = &f.rows[&(a, 32, format!("c{c}-clear"))];
                assert_eq!(res, "cleared", "c{c} {a:08x}");
            }
        }
        // the SEC0 hole (case 7) sets GSTAT.ADRERR; the clear before case 8 takes it away
        assert_eq!(v(f, gstat, "c7-after") & 1 << 30, 1 << 30);
        assert_eq!(v(f, gstat, "c8-before") & 1 << 30, 0);
        // the TRU0 hole (the last case) sets ADDRERR and the error address
        assert_eq!(v(f, tru_stat, "c9-after"), 2);
        assert_eq!(v(f, tru_addr, "c9-after"), 0x1a0);
    }
    // run one began on a fresh boot; run two after it, with no restart: the clear took
    // TRU0_STAT back to 0, ERRADDR kept 0x1a0, and the bits nothing wrote stayed set
    assert_eq!(v(&one, tru_addr, "c0-before"), 0);
    assert_eq!(v(&one, cgu, "c0-before") & 1 << 16, 0);
    assert_eq!(v(&one, smpu, "c0-before") & 1 << 16, 0);
    assert_eq!(v(&two, tru_stat, "c0-before"), 0);
    assert_eq!(v(&two, tru_addr, "c0-before"), 0x1a0);
    assert_eq!(v(&two, cgu, "c0-before") & 1 << 16, 1 << 16);
    assert_eq!(v(&two, smpu, "c0-before") & 1 << 16, 1 << 16);
}

/// The slave's first read pass, by the master monitor's PEEK: 1530 32-bit registers, each read
/// twice, all read.
#[test]
fn the_slave_fixture_is_whole_and_masked() {
    let (f, ok) = whole_and_masked_file(&fixture_named("slave-p2-read"), "slave", "read", &[]);
    assert_eq!((f.rows.len(), ok), (1530, 1530));
    assert!(f.rows.keys().all(|(_, w, step)| *w == 32 && step == "r"));
}

/// The slave's reset values are what its read pass read, and so are its `DSPID` and
/// `L1DM_SRAM_BASE_ADDR` (constants the slave gets too).
#[test]
fn the_slave_tables_agree_with_the_fixture() {
    let slave = records(&fixture_named("slave-p2-read"));
    let rv = bus::measured::reset_values_slave();
    assert!(rv.len() > 100);
    let consts = bus::MeasuredReads::bf703_master(false, true);
    let core = [(0x1fc0_0000, 0x1180_0000), (0x1fc0_5000, 0xe505_0000)];
    for (a, v) in rv.iter().copied().chain(core) {
        let (res, val, _) = &slave.rows[&(a, 32, "r".to_string())];
        assert_eq!(res, "ok", "{a:08x}");
        assert_eq!(u32::from_str_radix(val, 16).unwrap(), v, "{a:08x}");
    }
    for (a, v) in core {
        assert_eq!(consts.constant(a), Some(v), "{a:08x}");
    }
}

/// Each hand-edited reset value is what each core it applies to read: the master's read pass,
/// and the slave's where it read the word; a slave row the slave's pass did not read agrees with
/// the master's read (the same part).
#[test]
fn the_hand_reset_values_agree_with_the_fixtures() {
    let master = records(&fixture());
    let slave = records(&fixture_named("slave-p2-read"));
    let hand = bus::measured::reset_values_hand();
    assert!(!hand.is_empty());
    for &(a, v, cores) in hand {
        let key = (a, 32, "r".to_string());
        let mut seen = 0;
        for (core, f) in [(0, &master), (1, &slave)] {
            let Some((res, val, _)) = f.rows.get(&key) else {
                assert!(
                    core == 1,
                    "{a:08x}: the master's read pass reads every register"
                );
                continue;
            };
            if !cores.has(core) {
                continue;
            }
            assert_eq!(res, "ok", "{a:08x} core {core}");
            assert_eq!(
                u32::from_str_radix(val, 16).unwrap(),
                v,
                "{a:08x} core {core}"
            );
            seen += 1;
        }
        if seen == 0 && !cores.has(0) {
            // a slave row the slave's pass did not read: the master's read of the same part
            let (res, val, _) = &master.rows[&key];
            assert_eq!(res, "ok", "{a:08x}");
            assert_eq!(
                u32::from_str_radix(val, 16).unwrap(),
                v,
                "{a:08x} on the master"
            );
            seen += 1;
        }
        assert!(seen > 0, "{a:08x}: no fixture read it");
    }
}

/// Each measured write mask keeps every bit the unit kept of the ones write in mask tier 2 (the
/// unit kept none outside it, and kept nothing of the zeros write); a manual row is a register
/// the pass did not write.
#[test]
fn the_write_mask_table_agrees_with_the_fixture() {
    let mask = records(&fixture_named("master-p2-mask-2"));
    let table =
        std::fs::read_to_string(root().join("crates/bus/src/measured/write_masks.tsv")).unwrap();
    let mut measured = 0;
    for line in table.lines().filter(|l| !l.starts_with('#')).skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        let a = u32::from_str_radix(f[0], 16).unwrap();
        let kept = u32::from_str_radix(f[1], 16).unwrap();
        assert_eq!(bus::WriteMasks::bf703().kept(a), Some(kept), "{a:08x}");
        let read = |step: &str| {
            let (res, val, _) = &mask.rows[&(a, 32, step.to_string())];
            assert_eq!(res, "ok", "{a:08x} {step}");
            u32::from_str_radix(val, 16).unwrap()
        };
        if f[3] == "measured" {
            measured += 1;
            let ones = read("ones");
            assert_eq!(ones & !kept, 0, "{a:08x}: the unit kept {ones:08x}");
            assert_eq!(read("zeros"), 0, "{a:08x}");
        } else {
            assert!(!mask.rows.contains_key(&(a, 32, "ones".to_string())));
        }
    }
    assert!(measured >= 20, "{measured}");
}

#[test]
fn the_measured_tables_agree_with_the_fixture() {
    let f = records(&fixture());
    let dense = records(&fixture_of("dense"));
    let faults = bus::MeasuredReads::bf703_master(true, false);
    let mut faulted = 0;
    for ((a, w, _), (res, _, _)) in f.rows.iter().chain(&dense.rows) {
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
    // every constant is what the unit read: the dense pass's reading where it read the word
    // (the pages no HRM register is on), the read pass's for a core register only it read
    let consts = bus::MeasuredReads::bf703_master(false, true).constants();
    assert!(consts.len() > 100);
    let mut from_read = Vec::new();
    for &(a, v) in consts {
        let key = (a, 32, "r".to_string());
        let (res, val, _) = match dense.rows.get(&key) {
            Some(row) => row,
            None => {
                from_read.push(a);
                &f.rows[&key]
            }
        };
        assert_eq!(res, "ok", "{a:08x}");
        assert_eq!(u32::from_str_radix(val, 16).unwrap(), v, "{a:08x}");
    }
    // L1DM_SRAM_BASE_ADDR (PRM Table 7-27), and the identification words of register pages
    // the dense pass did not read (revision IDs the HRM's lists leave out, a word at +07c of
    // every 0x80 of the two SPORT pages, MSI0's version and configuration words): the read pass
    // read them
    let mut want = vec![
        0x1fc0_0000,
        0x2000_17f0,
        0x2004_007c,
        0x2004_00fc,
        0x2004_017c,
        0x2004_3000,
        0x2004_3400,
        0x2004_3800,
        0x2004_3c00,
    ];
    for base in [0x2004_d000u32, 0x2004_e000] {
        want.extend((0..32).map(|k| base + 0x80 * k + 0x7c));
    }
    want.extend([
        0x2005_5000,
        0x2005_6000,
        0x2005_7000,
        0x2005_d000,
        0x2005_f000,
        0x2005_f400,
        0x2007_00f0,
        0x2007_606c,
        0x2007_6070,
        0x200b_0060,
        0x200b_1060,
        0x200c_0000,
        0x200d_12a0,
    ]);
    want.sort_unstable();
    assert_eq!(from_read, want, "constants the dense pass did not read");
    let Some(dir) = scratch("measured") else {
        return;
    };
    let out = dir.join("read_faults.tsv");
    let o = Command::new("python3")
        .arg("-I")
        .arg(root().join("tools/hw-sweep/sweep.py"))
        .arg("read-faults")
        .arg(fixture())
        .arg(fixture_of("dense"))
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

/// The timer cases: every case ran to its end on the unit and every register it put back held;
/// every row is a read or write of a register the case routine may touch, or a row of its own
/// (address 0: `sti`, a case's end).
#[test]
fn the_case_timer_fixture_is_whole() {
    let f = records(&fixture_of("case-timer"));
    for (k, v) in [("side", "unit"), ("core", "master"), ("pass", "case-timer")] {
        assert_eq!(f.head.get(k).map(String::as_str), Some(v), "header {k}");
    }
    let chain = f.head.get("chain").expect("a chain header");
    for image in ["waffle-boot", "testos"] {
        assert!(chain_sha(chain, image).is_some(), "the chain names {image}");
    }
    assert!(!f.head.contains_key("unit"), "no unit label");
    // TIMER0, PORTA to PORTC, WDOG0, TRU0_GCTL, SEC0_FCTL and the SEC's source registers
    let allowed = [
        (0x2004_3000, 0x2004_31ff),
        (0x2004_0000, 0x2004_017f),
        (0x2004_6000, 0x2004_60ff),
        (0x2000_17f4, 0x2000_17f4),
        (0x2000_4010, 0x2000_4010),
        (0x2000_4800, 0x2000_4bff),
    ];
    let mut cases = std::collections::BTreeSet::new();
    let mut held = 0;
    for ((a, w, step), (res, val, _)) in &f.rows {
        assert_eq!(*w, 32, "{step}");
        let case = step.split('.').next().unwrap();
        cases.insert(case.to_string());
        assert!(
            *a == 0 || allowed.iter().any(|&(lo, hi)| (lo..=hi).contains(a)),
            "{a:08x} {step}"
        );
        assert!(
            val.len() == 8 && u32::from_str_radix(val, 16).is_ok(),
            "{step}: {val}"
        );
        match step.split('.').nth(1).unwrap_or("") {
            "end" => assert_eq!(res, "done", "{step}"),
            "restore" => {
                assert_eq!(res, "held", "{a:08x} {step}");
                held += 1;
            }
            "stop" => assert_eq!(res, "stopped", "{step}"),
            _ => assert!(
                matches!(res.as_str(), "ok" | "wrote" | "saved" | "held"),
                "{a:08x} {step}: {res}"
            ),
        }
    }
    assert_eq!(cases.len(), 15, "T0 to T11 with T3a to T3d: {cases:?}");
    assert!(held > 100, "{held} restores");
}

/// emu-xy's pass `pass` against the unit's fixture, apart from the pass's known list.
fn emulator_pass_matches_the_unit(pass: &str) {
    emulator_pass_matches_the_unit_with(pass, &[]);
}

/// The same, with `args` given to `sweep.py emu`.
fn emulator_pass_matches_the_unit_with(pass: &str, args: &[&str]) {
    let mut all = vec!["emu", "--pass", pass];
    all.extend_from_slice(args);
    emulator_matches(&format!("master-p2-{pass}"), pass, &all);
}

/// `sweep.py ARGS` (with the images, `--out` and `--run-dir` added) against the fixture
/// `unit-NAME.tsv`, apart from the known list `known-KNOWN.tsv` (`known.tsv` for `read`).
fn emulator_matches(name: &str, known: &str, sweep_args: &[&str]) {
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
    let _one = SWEEP.lock().unwrap_or_else(|e| e.into_inner());
    let exe = env("EMU_XY").unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_emu-xy")));
    let setting = if sweep_args.contains(&"--reference-compatible") {
        "-reference-compatible"
    } else {
        ""
    };
    let dir = scratch(&format!("pass-{name}{setting}")).expect("a scratch directory");
    let emu = dir.join(format!("emu-{name}.tsv"));
    let sweep = root().join("tools/hw-sweep/sweep.py");
    let mut cmd = Command::new("python3");
    cmd.arg("-I").arg(&sweep).args(sweep_args);
    if sweep_args[0] == "emu-session" {
        cmd.arg("--session").arg(dir.join("session"));
    }
    let o = cmd
        .arg("--bootloader")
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
        "sweep.py {}: {}{}",
        sweep_args.join(" "),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let unit = records(&fixture_named(name));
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
        .arg(fixture_named(name))
        .arg(&emu)
        .arg("--known")
        .arg(known_of(known))
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&o.stdout);
    eprintln!("{}", report.lines().take(5).collect::<Vec<_>>().join("\n"));
    assert!(
        o.status.success(),
        "{name}: differences the known list does not list, or entries that no longer differ:\n\
         {report}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_emulator_read_pass_matches_the_unit() {
    emulator_pass_matches_the_unit("read");
}

#[test]
fn the_emulator_dense_pass_matches_the_unit() {
    emulator_pass_matches_the_unit("dense");
}

#[test]
fn the_emulator_fault_status_pass_matches_the_unit() {
    emulator_pass_matches_the_unit("fault-status");
}

#[test]
fn the_emulator_mask_pass_matches_the_unit() {
    emulator_pass_matches_the_unit("mask");
}

/// Mask tier 2 (`sweep.py emu --pass mask --tier 2`).
#[test]
fn the_emulator_mask_2_pass_matches_the_unit() {
    emulator_matches(
        "master-p2-mask-2",
        "mask-2",
        &["emu", "--pass", "mask", "--tier", "2"],
    );
}

/// The fault-status pass with its clear list, on a fresh boot.
#[test]
fn the_emulator_fault_status_clear_pass_matches_the_unit() {
    emulator_matches(
        "master-p2-fault-status-clear",
        "fault-status-clear",
        &["emu", "--pass", "fault-status", "--clear-status"],
    );
}

/// The same pass run a second time on the same boot (`--repeat 2`): what the first run's
/// refused reads left, and what its clears took away, is what the second run starts with.
#[test]
fn the_emulator_fault_status_clear_second_run_matches_the_unit() {
    emulator_matches(
        "master-p2-fault-status-clear2",
        "fault-status-clear2",
        &[
            "emu",
            "--pass",
            "fault-status",
            "--clear-status",
            "--repeat",
            "2",
        ],
    );
}

/// The slave's read pass, by the master monitor's PEEK (`sweep.py emu-session --core slave`,
/// about 50 s on the translator).
#[test]
fn the_emulator_slave_read_pass_matches_the_unit() {
    emulator_matches(
        "slave-p2-read",
        "slave",
        &["emu-session", "--core", "slave"],
    );
}

/// The timer cases (the default: the hardware-true timer rules), on the timed tier.
#[test]
fn the_emulator_case_timer_pass_matches_the_unit() {
    emulator_pass_matches_the_unit_with("case-timer", &["--timed"]);
}

/// `sweep.py ARGS --reference-compatible` (the reference boot emulator's readings, the board's
/// `[strict] hardware_true = false`) against the fixture `unit-NAME.tsv`, apart from the entries
/// of the known list `known-KNOWN.tsv` that hold under that setting (its `setting` column).
fn emulator_matches_reference_compatible(name: &str, known: &str, sweep_args: &[&str]) {
    let mut all = sweep_args.to_vec();
    all.push("--reference-compatible");
    emulator_matches(name, known, &all);
}

#[test]
fn the_emulator_read_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible("master-p2-read", "read", &["emu", "--pass", "read"]);
}

#[test]
fn the_emulator_dense_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible("master-p2-dense", "dense", &["emu", "--pass", "dense"]);
}

#[test]
fn the_emulator_fault_status_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "master-p2-fault-status",
        "fault-status",
        &["emu", "--pass", "fault-status"],
    );
}

#[test]
fn the_emulator_mask_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible("master-p2-mask", "mask", &["emu", "--pass", "mask"]);
}

#[test]
fn the_emulator_mask_2_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "master-p2-mask-2",
        "mask-2",
        &["emu", "--pass", "mask", "--tier", "2"],
    );
}

#[test]
fn the_emulator_fault_status_clear_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "master-p2-fault-status-clear",
        "fault-status-clear",
        &["emu", "--pass", "fault-status", "--clear-status"],
    );
}

#[test]
fn the_emulator_fault_status_clear_second_run_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "master-p2-fault-status-clear2",
        "fault-status-clear2",
        &[
            "emu",
            "--pass",
            "fault-status",
            "--clear-status",
            "--repeat",
            "2",
        ],
    );
}

#[test]
fn the_emulator_slave_read_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "slave-p2-read",
        "slave",
        &["emu-session", "--core", "slave"],
    );
}

/// The timer cases with the reference's readings but the GP timers' hardware-true rules, timed
/// (without them the reference's timer rules fail the cases from T4 on).
#[test]
fn the_emulator_case_timer_pass_matches_the_unit_reference_compatible() {
    emulator_matches_reference_compatible(
        "master-p2-case-timer",
        "case-timer",
        &[
            "emu",
            "--pass",
            "case-timer",
            "--gp-timer-hardware",
            "--timed",
        ],
    );
}

/// The records of 2026-12-20 (waffle-boot 0.9.66): the second timer set's and timer 6's cases,
/// the core timer's, each with the runs of one case before the whole pass (`-u2`, `-k3`, and the
/// unarmed read-only case, `-unarmed`), the single-bit mask pass and the boot stage's read pass
/// on both chips.
const FIXTURES_2026_12_20: [(&str, &str); 10] = [
    ("master-p2-case-timer2", "case-timer2"),
    ("master-p2-case-timer6", "case-timer6"),
    ("master-p2-case-timer6-u2", "case-timer6"),
    ("master-p2-case-timer6-unarmed", "case-timer6"),
    ("master-p2-case-coretimer", "case-coretimer"),
    ("master-p2-case-coretimer-k3", "case-coretimer"),
    ("master-p2-case-coretimer-unarmed", "case-coretimer"),
    ("master-p2-mask-bits", "mask-bits"),
    ("master-stage-bootloader", "stage-bootloader"),
    ("slave-stage-bootloader", "stage-bootloader"),
];

/// Each of them is a unit's whole record: its header names the pass and the chain's images, no
/// unit label; every case ran to its end and every register a case or the mask pass put back
/// held; every word of the mask and stage passes read.
#[test]
fn the_2026_12_20_fixtures_are_whole() {
    for (name, pass) in FIXTURES_2026_12_20 {
        let f = records(&fixture_named(name));
        assert_eq!(
            f.head.get("side").map(String::as_str),
            Some("unit"),
            "{name}"
        );
        assert_eq!(f.head.get("pass").map(String::as_str), Some(pass), "{name}");
        assert!(!f.head.contains_key("unit"), "{name}: no unit label");
        let chain = f.head.get("chain").expect("a chain header");
        assert!(chain_sha(chain, "waffle-boot").is_some(), "{name}");
        assert!(!f.rows.is_empty(), "{name}");
        for ((a, w, step), (res, _, class)) in &f.rows {
            assert_eq!(*w, 32, "{name} {step}");
            let ok = match step.split('.').nth(1).unwrap_or("") {
                "end" => res == "done",
                // a case's restore, or the mask pass's (its class says it held)
                "restore" => res == "held" || (res == "ok" && class == "restore=held"),
                "stop" => res == "stopped",
                _ => matches!(res.as_str(), "ok" | "wrote" | "saved" | "held"),
            };
            assert!(ok, "{name} {a:08x} {step}: {res}");
        }
    }
}

/// The single-bit pass kept, of each register, the bits its measured write mask gives and only
/// those, each bit alone (the ones write of bit n read back bit n or 0, the zeros write 0).
#[test]
fn the_single_bit_pass_agrees_with_the_write_masks() {
    let f = records(&fixture_named("master-p2-mask-bits"));
    let mut regs = std::collections::BTreeSet::new();
    for ((a, _, step), (res, val, _)) in &f.rows {
        let (bit, kind) = step.split_once('.').unwrap();
        let bit: u32 = bit.strip_prefix('b').unwrap().parse().unwrap();
        let v = u32::from_str_radix(val, 16).unwrap();
        assert_eq!(res, "ok", "{a:08x} {step}");
        let kept = bus::WriteMasks::bf703()
            .kept(*a)
            .expect("a write mask for each register of the pass");
        match kind {
            "ones" => assert_eq!(v, kept & (1 << bit), "{a:08x} {step}"),
            "zeros" => assert_eq!(v, 0, "{a:08x} {step}"),
            _ => {}
        }
        regs.insert(*a);
    }
    assert_eq!(regs.len(), 6, "{regs:x?}");
}

/// emu-xy's run of a 2026-12-20 record's pass (`args`) against its fixture and known list.
fn emulator_matches_2026_12_20(name: &str, args: &[&str], reference: bool) {
    let known = name
        .strip_prefix("master-p2-")
        .unwrap_or(match name {
            "master-stage-bootloader" => "stage-bootloader",
            _ => "stage-bootloader-slave",
        })
        .to_string();
    if reference {
        emulator_matches_reference_compatible(name, &known, args);
    } else {
        emulator_matches(name, &known, args);
    }
}

#[test]
fn the_emulator_case_timer2_pass_matches_the_unit() {
    let a = ["emu", "--pass", "case-timer2", "--timed"];
    emulator_matches_2026_12_20("master-p2-case-timer2", &a, false);
}

/// The second timer set's and timer 6's cases with the reference's readings and the GP timers'
/// hardware-true rules, as `case-timer`.
#[test]
fn the_emulator_case_timer2_pass_matches_the_unit_reference_compatible() {
    let a = [
        "emu",
        "--pass",
        "case-timer2",
        "--gp-timer-hardware",
        "--timed",
    ];
    emulator_matches_2026_12_20("master-p2-case-timer2", &a, true);
}

#[test]
fn the_emulator_case_timer6_passes_match_the_unit() {
    for (name, cases) in [("", None), ("-u2", Some("U2")), ("-unarmed", Some("U0"))] {
        let mut a = vec!["emu", "--pass", "case-timer6", "--timed"];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-timer6{name}"), &a, false);
    }
}

#[test]
fn the_emulator_case_timer6_passes_match_the_unit_reference_compatible() {
    for (name, cases) in [("", None), ("-u2", Some("U2")), ("-unarmed", Some("U0"))] {
        let mut a = vec![
            "emu",
            "--pass",
            "case-timer6",
            "--gp-timer-hardware",
            "--timed",
        ];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-timer6{name}"), &a, true);
    }
}

#[test]
fn the_emulator_case_coretimer_passes_match_the_unit() {
    for (name, cases) in [("", None), ("-k3", Some("K3")), ("-unarmed", Some("K0"))] {
        let mut a = vec!["emu", "--pass", "case-coretimer", "--timed"];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-coretimer{name}"), &a, false);
    }
}

#[test]
fn the_emulator_case_coretimer_passes_match_the_unit_reference_compatible() {
    for (name, cases) in [("", None), ("-k3", Some("K3")), ("-unarmed", Some("K0"))] {
        let mut a = vec!["emu", "--pass", "case-coretimer", "--timed"];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-coretimer{name}"), &a, true);
    }
}

#[test]
fn the_emulator_mask_bits_pass_matches_the_unit() {
    let a = ["emu", "--pass", "mask-bits"];
    emulator_matches_2026_12_20("master-p2-mask-bits", &a, false);
}

#[test]
fn the_emulator_mask_bits_pass_matches_the_unit_reference_compatible() {
    let a = ["emu", "--pass", "mask-bits"];
    emulator_matches_2026_12_20("master-p2-mask-bits", &a, true);
}

/// The boot stage's read pass at waffle-boot's held mode, both chips.
#[test]
fn the_emulator_stage_passes_match_the_unit() {
    let a = ["emu", "--stage", "bootloader"];
    emulator_matches_2026_12_20("master-stage-bootloader", &a, false);
    let a = ["emu", "--stage", "bootloader", "--core", "slave"];
    emulator_matches_2026_12_20("slave-stage-bootloader", &a, false);
}

#[test]
fn the_emulator_stage_passes_match_the_unit_reference_compatible() {
    let a = ["emu", "--stage", "bootloader"];
    emulator_matches_2026_12_20("master-stage-bootloader", &a, true);
    let a = ["emu", "--stage", "bootloader", "--core", "slave"];
    emulator_matches_2026_12_20("slave-stage-bootloader", &a, true);
}

/// The records of 2026-12-21 (waffle-boot 0.9.66): MDMA0's cases (M7 and M8 refused by the
/// routine's guard, `-m1` M1 alone, `-unarmed` the read-only M0) and the SEC's (`-s1` S1 alone,
/// the read-only S0 before and after the armed cases); `case-sec` holds S0 to S4 and S5, two runs
/// on one boot joined.
const FIXTURES_2026_12_21: [(&str, &str); 7] = [
    ("master-p2-case-mdma0", "case-mdma0"),
    ("master-p2-case-mdma0-m1", "case-mdma0"),
    ("master-p2-case-mdma0-unarmed", "case-mdma0"),
    ("master-p2-case-sec", "case-sec"),
    ("master-p2-case-sec-s1", "case-sec"),
    ("master-p2-case-sec-unarmed", "case-sec"),
    ("master-p2-case-sec-unarmed-after", "case-sec"),
];

/// Each of them is a unit's whole record, as the 2026-12-20 ones: every case ran to its end and
/// put back what it kept, but MDMA0's M7 and M8, which the routine's guard refused at their
/// source's start (README, "MDMA0 memory to memory") and which still put everything back.
#[test]
fn the_2026_12_21_fixtures_are_whole() {
    for (name, pass) in FIXTURES_2026_12_21 {
        let f = records(&fixture_named(name));
        assert_eq!(
            f.head.get("side").map(String::as_str),
            Some("unit"),
            "{name}"
        );
        assert_eq!(f.head.get("pass").map(String::as_str), Some(pass), "{name}");
        assert!(!f.head.contains_key("unit"), "{name}: no unit label");
        let chain = f.head.get("chain").expect("a chain header");
        assert!(chain_sha(chain, "waffle-boot").is_some(), "{name}");
        let mut refused = Vec::new();
        for ((a, w, step), (res, _, class)) in &f.rows {
            assert_eq!(*w, 32, "{name} {step}");
            let (case, kind) = step.split_once('.').unwrap_or((step, ""));
            let ok = match kind {
                "end" if res == "aborted" => {
                    refused.push(case.to_string());
                    class.contains("reason=write-refused")
                }
                "end" => res == "done",
                "abort" => class.contains("refusal=a-start-with-a-guarded-word-out-of-its-bounds"),
                "restore" => res == "held",
                "stop" => res == "stopped",
                _ => matches!(res.as_str(), "ok" | "wrote" | "saved" | "skipped"),
            };
            assert!(ok, "{name} {a:08x} {step}: {res}");
        }
        let want: &[&str] = if name == "master-p2-case-mdma0" {
            &["M7", "M8"]
        } else {
            &[]
        };
        assert_eq!(refused, want, "{name}");
    }
}

/// The record of 2026-12-22 (waffle-boot 0.9.67 on the unit, the same test OS): MDMA0's M7 and
/// M8 alone, with the routine whose guard lets the running channel's fetched pointer through.
const FIXTURES_2026_12_22: [(&str, &str); 1] = [("master-p2-case-mdma0-m78", "case-mdma0")];

/// It is a unit's whole record: that routine, both cases ran to their end (none refused) and
/// put back what they kept.
#[test]
fn the_2026_12_22_fixture_is_whole() {
    for (name, pass) in FIXTURES_2026_12_22 {
        let f = records(&fixture_named(name));
        assert_eq!(
            f.head.get("side").map(String::as_str),
            Some("unit"),
            "{name}"
        );
        assert_eq!(f.head.get("pass").map(String::as_str), Some(pass), "{name}");
        assert_eq!(
            f.head.get("probe").map(String::as_str),
            Some("33d5dc0a232088ca v1"),
            "{name}: the routine"
        );
        assert!(!f.head.contains_key("unit"), "{name}: no unit label");
        let chain = f.head.get("chain").expect("a chain header");
        assert!(chain_sha(chain, "waffle-boot").is_some(), "{name}");
        let mut ends = Vec::new();
        let mut restores = 0;
        for ((a, w, step), (res, _, _)) in &f.rows {
            assert_eq!(*w, 32, "{name} {step}");
            let (case, kind) = step.split_once('.').unwrap_or((step, ""));
            let ok = match kind {
                "end" => {
                    ends.push(case.to_string());
                    res == "done"
                }
                "restore" => {
                    restores += 1;
                    res == "held"
                }
                "stop" => res == "stopped",
                _ => matches!(res.as_str(), "ok" | "wrote" | "saved"),
            };
            assert!(ok, "{name} {a:08x} {step}: {res}");
        }
        ends.sort();
        assert_eq!(ends, ["M7", "M8"], "{name}");
        assert_eq!(restores, 46, "{name}");
    }
}

/// MDMA0's cases under emu-xy's default; M7 and M8 are known in the 2026-12-21 record (not run
/// there) and agree in their own of 2026-12-22 (`-m78`).
#[test]
fn the_emulator_case_mdma0_passes_match_the_unit() {
    for (name, cases) in [
        ("", None),
        ("-m1", Some("M1")),
        ("-unarmed", Some("M0")),
        ("-m78", Some("M7,M8")),
    ] {
        let mut a = vec!["emu", "--pass", "case-mdma0", "--timed"];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-mdma0{name}"), &a, false);
    }
}

/// MDMA0's cases with the reference's readings but DMA `STAT` as a unit's (without it every
/// `STAT` row differs by its bus widths): what differs is MDMA0's own model, listed.
#[test]
fn the_emulator_case_mdma0_passes_match_the_unit_reference_compatible() {
    for (name, cases) in [
        ("", None),
        ("-m1", Some("M1")),
        ("-unarmed", Some("M0")),
        ("-m78", Some("M7,M8")),
    ] {
        let mut a = vec![
            "emu",
            "--pass",
            "case-mdma0",
            "--dma-stat-hardware",
            "--timed",
        ];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-mdma0{name}"), &a, true);
    }
}

/// The SEC's cases under emu-xy's default.
#[test]
fn the_emulator_case_sec_passes_match_the_unit() {
    for (name, cases) in [
        ("", None),
        ("-s1", Some("S1")),
        ("-unarmed", Some("S0")),
        ("-unarmed-after", Some("S0")),
    ] {
        let mut a = vec!["emu", "--pass", "case-sec", "--timed"];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-sec{name}"), &a, false);
    }
}

/// The SEC's cases with the reference's readings but the GP timers' hardware-true rules (timer
/// 7 is the level source's input), as `case-timer2`.
#[test]
fn the_emulator_case_sec_passes_match_the_unit_reference_compatible() {
    for (name, cases) in [
        ("", None),
        ("-s1", Some("S1")),
        ("-unarmed", Some("S0")),
        ("-unarmed-after", Some("S0")),
    ] {
        let mut a = vec![
            "emu",
            "--pass",
            "case-sec",
            "--gp-timer-hardware",
            "--timed",
        ];
        a.extend(cases.map(|c| ["--cases", c]).iter().flatten());
        emulator_matches_2026_12_20(&format!("master-p2-case-sec{name}"), &a, true);
    }
}

/// The case passes written for the next unit session and not yet run on a unit as they stand:
/// (pass, the routine's SHA-256 prefix, the plan's), as the README's session commands name
/// them. A change to either is a change to what the owner is asked to run. None now:
/// case-mdma0's M7 and M8, the last, ran on 2026-12-22 with the routine `33d5dc0a232088ca`.
const NOT_YET_RUN: [(&str, &str, &str); 0] = [];

/// `sweep.py emu --pass PASS --timed` (and `--reference-compatible`) into `dir`: the record
/// file, or None (SKIPPED) without the images, the toolchain or python3, or with images other
/// than the ones the unit runs (the coretimer fixture's chain).
fn emulator_case_run(pass: &str, reference: bool, dir: &Path, name: &str) -> Option<Records> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let (Some(bootloader), Some(testos), Some(_)) = (
        env("HW_SWEEP_BOOTLOADER"),
        env("HW_SWEEP_TESTOS"),
        env("BFIN_GNU_BIN"),
    ) else {
        eprintln!("SKIPPED: needs HW_SWEEP_BOOTLOADER, HW_SWEEP_TESTOS and BFIN_GNU_BIN");
        return None;
    };
    if Command::new("python3").arg("-V").output().is_err() {
        eprintln!("SKIPPED: needs python3");
        return None;
    }
    let exe = env("EMU_XY").unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_emu-xy")));
    let out = dir.join(format!("{name}.tsv"));
    let mut cmd = Command::new("python3");
    cmd.arg("-I")
        .arg(root().join("tools/hw-sweep/sweep.py"))
        .args(["emu", "--pass", pass, "--timed"]);
    if reference {
        cmd.arg("--reference-compatible");
    }
    let o = cmd
        .arg("--bootloader")
        .arg(&bootloader)
        .arg("--testos")
        .arg(&testos)
        .arg("--out")
        .arg(&out)
        .arg("--run-dir")
        .arg(dir.join(format!("run-{name}")))
        .env("EMU_XY", &exe)
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "sweep.py emu --pass {pass}: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let f = records(&out);
    let unit = records(&fixture_named("master-p2-case-coretimer"));
    for image in ["waffle-boot", "testos"] {
        if chain_sha(&f.head["chain"], image) != chain_sha(&unit.head["chain"], image) {
            eprintln!("SKIPPED: {image} is not the image the unit runs");
            return None;
        }
    }
    Some(f)
}

/// Each pass not yet run on a unit, under emu-xy's default and with the reference's readings,
/// twice each on one build: its routine and plan are the pinned ones, the two runs give the same
/// records, every case runs to its end, the routine's stop holds and every register it keeps is
/// put back.
#[test]
fn the_case_passes_not_yet_run_are_pinned_and_run_in_the_emulator() {
    let _one = SWEEP.lock().unwrap_or_else(|e| e.into_inner());
    for (pass, routine, plan) in NOT_YET_RUN {
        for reference in [false, true] {
            let dir = scratch(&format!("unrun-{pass}-{reference}")).expect("a scratch directory");
            let Some(a) = emulator_case_run(pass, reference, &dir, "a") else {
                return;
            };
            let b = emulator_case_run(pass, reference, &dir, "b").expect("the second run");
            assert_eq!(a.head["pass"], pass);
            assert_eq!(
                a.head["probe"],
                format!("{routine} v1"),
                "{pass}: the routine"
            );
            assert_eq!(a.head["plan"], format!("{pass} {plan}"), "{pass}: the plan");
            assert_eq!(a.head["cpu"], "timed", "{pass}");
            assert!(a.rows == b.rows, "{pass}: two runs differ");
            let mut ends = 0;
            for ((addr, _, step), (res, _, _)) in &a.rows {
                let ok = match step.split('.').nth(1).unwrap_or("") {
                    "end" => {
                        ends += 1;
                        res == "done"
                    }
                    "restore" => res == "held",
                    "stop" => res == "stopped",
                    _ => matches!(res.as_str(), "ok" | "wrote" | "saved" | "timeout"),
                };
                assert!(ok, "{pass} reference={reference} {addr:08x} {step}: {res}");
            }
            assert!(ends > 1, "{pass}: {ends} cases");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
