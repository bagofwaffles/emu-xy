//! `[report] only` (`docs/cli.md` "Limiting the report"): the leak test on a factory boot.
//!
//! The same boot runs through the command line: without the key (the control, which must show
//! addresses and names, or the scan proves nothing), with a range that excludes every image in use,
//! with ranges holding L1 and all of DDR2 but an entry that is never met (the gate stays shut), and
//! with those ranges and the image's real entry (the gate opens, or the filter could simply print
//! nothing). `os_report.txt`, stdout and stderr are scanned for any value in guest memory outside the
//! ranges and for any function name. This file prints counts only, never the values.
//!
//! Needs `$OPXY_IMAGES` as `m2_os.rs` does and reports itself SKIPPED otherwise; run in release.
//! `OS_REPORT_ONLY_MS` sets the guest time of each run (default 1000 ms).
//!
//! `a_waffle_test_os_under_the_factory_bootloader` is ignored by default: it needs another
//! project's build and is no dependency of this repository (its doc comment has how to run it).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A range no image uses: a reserved gap of the map (data sheet Figure 3).
const NOWHERE: &str = "0x30000000-0x30001000";
/// Bytes never at any entry; made up.
const NEVER: &str = "00112233445566778899aabbccddeeff";
/// All of DDR2 (`bus::memmap::DDR2`, data sheet Figure 3): a plain memory block, not a place in an
/// image. The OS runs there.
const DDR: (u32, u64) = (0x8000_0000, 0x9000_0000);

/// Guest memory, per the map: ROM, L2, L1, the flash window, the SMC, DDR2.
fn in_guest_memory(v: u32) -> bool {
    bus::memmap::MemoryMap::bf703().find(v).is_some_and(|r| {
        !matches!(
            r.kind,
            bus::memmap::RegionKind::CoreMmr | bus::memmap::RegionKind::SystemMmr
        )
    })
}

/// What one scan found, in counts.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
struct Found {
    /// Values of 8 hex digits in guest memory outside the ranges.
    hex8: usize,
    /// Values of 7 hex digits there (`{:x}` of a low address).
    hex7: usize,
    /// Decimal values there, on the `end` lines (`{:?}` of a halt reason).
    decimal: usize,
    /// Function names, other than words of the report's own format.
    names: usize,
}

/// Words the report's own format and the device lines use. A function that happens to be called
/// one of these is not found by a scan of words.
const FORMAT: &str =
    "time ns master slave pc in outside the ranges distinct entries last new at os \
from none handovers steps labels polled regs r p fp sp rets reti retx seqstat frames str tail line \
withheld dma lines io screen changes screenshots audio peak on slots LED power inputs applied \
pending display sleeping true false commands ram bytes resets te not shown board has OTP contents \
end Limit Stall Stuck Reached Halt halt fault breakpoint usb host reset system hardware cycle \
requested software script watchdog bus frame now_ns cycles insns recorded snapshots replay matches \
recording all but sec raise forward masked twi start read write dcnt done nak error psoc nordic \
rcu wdog expired rom boot flags blocks hook command spi memory mapped ctl mmrdh bootkernel block \
cfg init call rsi cmd data erase ext_csd dropped no idmac uart rx tx peer no crc table bridge \
attention high low ready rdy stall resume overrun held burst collision clocked underrun select \
deselect a b sport enabled disabled tick mode midi connection vbus ilim pmic ignored selector soft \
bootloader reply frames subscribed application";

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

fn hex_runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .filter(|w| !w.is_empty())
}

/// Scan `text` against `ranges` and the names.
fn scan(text: &str, ranges: &[(u32, u64)], names: &BTreeSet<String>) -> Found {
    let outside =
        |v: u32| in_guest_memory(v) && !ranges.iter().any(|&(s, e)| s <= v && u64::from(v) < e);
    let mut f = Found::default();
    for run in hex_runs(text) {
        let Ok(v) = u32::from_str_radix(run, 16) else {
            continue;
        };
        match run.len() {
            8 if outside(v) => f.hex8 += 1,
            7 if outside(v) => f.hex7 += 1,
            _ => {}
        }
    }
    for line in text.lines().filter(|l| l.starts_with("end")) {
        f.decimal += words(line)
            .filter_map(|w| w.parse::<u32>().ok())
            .filter(|&v| outside(v))
            .count();
    }
    f.names = words(text).filter(|w| names.contains(*w)).count();
    f
}

struct Run {
    report: String,
    stdout: String,
    stderr: String,
    dir: PathBuf,
}

/// A board file for the factory boot with `report` as an extra `[report]` table, in `dir`.
fn board_file(dir: &Path, images: &Path, tools: &Path, report: &str) -> PathBuf {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).expect("dir");
    let ms: u64 = std::env::var("OS_REPORT_ONLY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [run]\nlimit_ns = {}\n[os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 100000\n{report}",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        ms * 1_000_000,
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    let toml = dir.join("board.toml");
    std::fs::write(&toml, text).expect("board file");
    toml
}

/// A scratch directory of this test.
fn scratch(tag: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("os_report_only")
        .join(tag)
}

/// One `emu-xy run` of the factory boot.
fn run(tag: &str, images: &Path, tools: &Path, report: &str) -> Run {
    let dir = scratch(tag);
    let toml = board_file(&dir, images, tools, report);
    let out = dir.join("out");
    let o = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args(["run"])
        .arg(&toml)
        .arg("--out")
        .arg(&out)
        .output()
        .expect("emu-xy");
    assert!(o.status.success(), "{tag}: exit {:?}", o.status.code());
    Run {
        report: std::fs::read_to_string(out.join("os_report.txt")).expect("os_report.txt"),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        dir: out,
    }
}

/// A `--record` without the key (a limited run refuses `--record`), then a `--replay` under
/// `report` against the recording with its end state altered, so that the replay's error quotes the
/// end digest's lines, the `pc` line among them: its stderr.
fn replay_error(tag: &str, images: &Path, tools: &Path, report: &str) -> String {
    let dir = scratch(tag);
    let plain = board_file(&dir, images, tools, "");
    let rec = dir.join("rec");
    let st = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args(["run"])
        .arg(&plain)
        .arg("--record")
        .arg(&rec)
        .arg("--out")
        .arg(dir.join("out1"))
        .output()
        .expect("record");
    assert!(st.status.success(), "{tag}: the recording ran");
    let end = rec.join("end.txt");
    let text = std::fs::read_to_string(&end).expect("end.txt");
    let altered: String = text
        .lines()
        .map(|l| {
            if l.starts_with("pc ") {
                // made up, and not the run's
                "pc 00000010 00000020\n".to_string()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    assert_ne!(altered, text);
    std::fs::write(&end, altered).expect("end.txt");
    let keyed = dir.join("keyed.toml");
    let text = std::fs::read_to_string(&plain).expect("board");
    std::fs::write(&keyed, format!("{text}{report}")).expect("board");
    let o = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args(["run"])
        .arg(&keyed)
        .arg("--replay")
        .arg(&rec)
        .arg("--out")
        .arg(dir.join("out2"))
        .output()
        .expect("replay");
    assert!(
        !o.status.success(),
        "{tag}: the altered recording must fail"
    );
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(
        err.contains("replay differs"),
        "{tag}: not the replay's error"
    );
    err
}

/// `os.ldr`'s entry as the key names it, read from the file at run time: the FINAL block's address
/// and the first bytes the stream last put there. As many as the block has, up to 256: other
/// images in this boot start with the same first bytes at that address, and a shorter key opens
/// the gate on them.
fn image_entry(images: &Path) -> Option<(u32, String)> {
    let data = std::fs::read(images.join("blackfin/bin/os.ldr")).ok()?;
    let ldr = images::ldr::Ldr::parse(&data).ok()?;
    let addr = ldr.final_block()?.header.addr;
    let bytes = ldr.blocks.iter().rev().find_map(|b| {
        let at = addr.checked_sub(b.header.addr)? as usize;
        let m = b.memory_bytes();
        (m.len() >= at + 16).then(|| m[at..m.len().min(at + 256)].to_vec())
    })?;
    let hex = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Some((addr, hex))
}

/// Every row of both tables: (address, name), the format's own words left out.
fn table(tools: &Path) -> Vec<(u32, String)> {
    let format: BTreeSet<&str> = FORMAT.split_whitespace().collect();
    let mut rows = Vec::new();
    let mut common = BTreeSet::new();
    for t in ["bootloader/functions.tsv", "names/functions.tsv"] {
        let text = std::fs::read_to_string(tools.join(t)).expect("table");
        for l in text.lines() {
            let mut f = l.split('\t').map(str::trim);
            let (Some(a), Some(n)) = (f.next(), f.next()) else {
                continue;
            };
            let Ok(a) = u32::from_str_radix(a.trim_start_matches("0x"), 16) else {
                continue;
            };
            if format.contains(n) {
                common.insert(n.to_string());
            } else if !n.is_empty() {
                rows.push((a, n.to_string()));
            }
        }
    }
    eprintln!(
        "names: {} rows; {} names are also words of the report's format and are not scanned for",
        rows.len(),
        common.len()
    );
    rows
}

/// The end digest's hash lines, and the time and the end.
fn hashes(report: &str) -> Vec<&str> {
    report
        .lines()
        .filter(|l| {
            ["bus ", "board ", "frame ", "audio ", "now_ns ", "end "]
                .iter()
                .any(|p| l.starts_with(p))
        })
        .collect()
}

#[test]
fn a_factory_boot_shows_nothing_outside_the_ranges() {
    let Some(images) = std::env::var_os("OPXY_IMAGES").map(PathBuf::from) else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let tools = images.parent().expect("parent").join("tools");
    if !(images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file())
    {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    }
    let rows = table(&tools);
    let names: BTreeSet<String> = rows.iter().map(|(_, n)| n.clone()).collect();
    let nowhere = (0x3000_0000u32, 0x3000_1000u64);

    // The control: the same scan finds plenty without the key.
    let plain = run("plain", &images, &tools, "");
    let control = scan(&plain.report, &[nowhere], &names);
    let control_out = scan(&plain.stdout, &[nowhere], &names);
    eprintln!("control: report {control:?}, stdout {control_out:?}");
    assert!(
        control.hex8 > 0,
        "the control's report shows no address: the scan proves nothing"
    );
    assert!(
        control.names > 0,
        "the control's report shows no name: the scan proves nothing"
    );
    assert!(
        control_out.hex8 > 0 && control_out.names > 0,
        "the control's stdout"
    );

    // Every image outside the ranges: nothing at all.
    let key = format!("[report]\nonly = \"{NOWHERE}\"\nentry = \"0x30000000:{NEVER}\"\n");
    let shut = run("shut", &images, &tools, &key);
    for (what, text) in [
        ("os_report.txt", &shut.report),
        ("stdout", &shut.stdout),
        ("stderr", &shut.stderr),
    ] {
        let f = scan(text, &[nowhere], &names);
        eprintln!("excluding every image: {what} {f:?}");
        assert_eq!(f, Found::default(), "{what}: counts only, see above");
    }
    assert!(
        shut.report.contains("  withheld: new "),
        "the counts appear"
    );
    let withheld = shut
        .report
        .lines()
        .filter(|l| l.starts_with("  withheld: ") && !l.contains("new 0, tail 0,"))
        .count();
    assert_eq!(withheld, 2, "both cores withheld entries");
    assert!(!shut.report.contains("  new ") && !shut.report.contains("  tail "));
    assert!(!shut.report.contains("  regs ") && !shut.report.contains("  frames "));

    // The key does not change the run: the end, the hashes, and the outputs the guest wrote.
    assert_eq!(
        hashes(&plain.report),
        hashes(&shut.report),
        "the state hashes"
    );
    for f in ["link.log", "screen.txt", "inputs.txt", "display.txt"] {
        let read = |r: &Run| std::fs::read(r.dir.join(f)).expect(f);
        assert!(read(&plain) == read(&shut), "{f} differs with the key");
    }

    // L1 and all of DDR2, which hold every image in this boot, and an entry never met: the same.
    // Every guest address counts here, inside the ranges or not.
    let wide = "0x11800000-0x11c00000 0x80000000-0x90000000";
    let wide_ranges = [(0x1180_0000u32, 0x11c0_0000u64), DDR];
    let key = format!("[report]\nonly = \"{wide}\"\nentry = \"0x11a00000:{NEVER}\"\n");
    let never = run("never", &images, &tools, &key);
    for (what, text) in [
        ("os_report.txt", &never.report),
        ("stdout", &never.stdout),
        ("stderr", &never.stderr),
    ] {
        let f = scan(text, &[], &names);
        eprintln!("an entry never met: {what} {f:?}");
        assert_eq!(f, Found::default(), "{what}: counts only, see above");
    }
    for kind in [
        "  regs ",
        "  new ",
        "  tail ",
        "  frames ",
        "  str ",
        "  polled ",
        "line bootkernel block",
    ] {
        assert!(!never.report.contains(kind), "the gate is shut");
    }
    assert_eq!(
        never.report.matches("(entry not reached)").count(),
        2,
        "both gates shut"
    );
    assert_eq!(
        hashes(&plain.report),
        hashes(&never.report),
        "the state hashes"
    );

    // The same ranges with the image's real entry: the gate opens, its entries appear, and still
    // nothing from outside.
    let (entry, bytes) = image_entry(&images).expect("the image's entry");
    let key = format!("[report]\nonly = \"{wide}\"\nentry = \"{entry:#x}:{bytes}\"\n");
    let open = run("open", &images, &tools, &key);
    let opened = open.report.matches("entry reached at ").count();
    eprintln!("the image's entry: {opened} cores arrived");
    assert!(opened > 0, "no core arrived at the image's entry");
    // not on an earlier image at the same address: each arrival follows that core's hand-over
    let time_after = |line: &str, label: &str| -> Option<u64> {
        let t = line.split(label).nth(1)?.split(" ns").next()?;
        t.replace('_', "").parse().ok()
    };
    let mut early = 0;
    for l in open
        .report
        .lines()
        .filter(|l| l.contains("entry reached at "))
    {
        let at = time_after(l, "entry reached at ").expect("the arrival's time");
        let from = time_after(l, "os from ").expect("the hand-over's time");
        early += usize::from(at < from);
    }
    eprintln!("the image's entry: {early} arrivals before the core's hand-over");
    assert_eq!(early, 0, "a gate opened before its core's hand-over");
    // the names with no address inside the range: none of them may appear
    let inside_wide = |a: u32| wide_ranges.iter().any(|&(s, e)| s <= a && u64::from(a) < e);
    let inside: BTreeSet<&String> = rows
        .iter()
        .filter(|(a, _)| inside_wide(*a))
        .map(|(_, n)| n)
        .collect();
    let outside: BTreeSet<String> = rows
        .iter()
        .filter(|(_, n)| !inside.contains(n))
        .map(|(_, n)| n.clone())
        .collect();
    assert!(
        !outside.is_empty(),
        "the tables name something outside the range"
    );
    for (what, text) in [
        ("os_report.txt", &open.report),
        ("stdout", &open.stdout),
        ("stderr", &open.stderr),
    ] {
        let f = scan(text, &wide_ranges, &outside);
        eprintln!("the gate open: {what} {f:?}");
        assert_eq!(f, Found::default(), "{what}: counts only");
    }
    let count = |prefix: &str| {
        open.report
            .lines()
            .filter(|l| l.starts_with(prefix))
            .count()
    };
    eprintln!(
        "the gate open: new {}, tail {}, regs {}, frames {}, str {}, bootkernel blocks {}",
        count("  new "),
        count("  tail "),
        count("  regs "),
        count("  frames "),
        count("  str "),
        count("  line bootkernel block "),
    );
    assert!(count("  tail ") > 0, "no tail entry inside the range");
    assert!(
        count("  line bootkernel block ") > 0,
        "the image's load does not show"
    );
    assert!(count("  regs ") > 0, "no core's PC is inside the range");
    assert!(
        scan(&open.report, &wide_ranges, &names).names > 0,
        "no name inside the range"
    );
    assert_eq!(
        hashes(&plain.report),
        hashes(&open.report),
        "the state hashes"
    );

    // An error quoting the end digest: the control shows the run's PCs, the key does not.
    let plain_err = scan(
        &replay_error("err-plain", &images, &tools, ""),
        &[nowhere],
        &names,
    );
    let key = format!("[report]\nonly = \"{NOWHERE}\"\nentry = \"0x30000000:{NEVER}\"\n");
    let shut_err = scan(
        &replay_error("err-shut", &images, &tools, &key),
        &[nowhere],
        &names,
    );
    eprintln!("the replay's error: control {plain_err:?}, with the key {shut_err:?}");
    assert!(
        plain_err.hex8 > 0,
        "the control's error shows no PC: the scan proves nothing"
    );
    assert_eq!(
        shut_err,
        Found::default(),
        "the replay's error: counts only"
    );
}

/// The hook that withholds a panic's message: run in a child, whose stderr this reads.
#[test]
fn a_panic_message_is_withheld_with_the_key() {
    const CHILD: &str = "EMU_XY_REPORT_ONLY_PANIC_CHILD";
    // made up: what a guest-derived panic message could carry
    let secret = "made-up address 8fff0000";
    if std::env::var_os(CHILD).is_some() {
        cli::run::withhold_panic_messages();
        panic!("{secret}");
    }
    let o = Command::new(std::env::current_exe().expect("exe"))
        .args([
            "--exact",
            "a_panic_message_is_withheld_with_the_key",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .expect("child");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "the panic still fails");
    assert!(!err.contains(secret), "{err}");
    assert!(err.contains("withheld by [report] only"), "{err}");
}

/// A board with the key and nothing to run, in a scratch directory.
fn keyed_board(tag: &str) -> PathBuf {
    let dir = scratch(tag);
    std::fs::create_dir_all(&dir).expect("dir");
    let toml = dir.join("board.toml");
    std::fs::write(
        &toml,
        format!(
            "[os]\nstall_ms = 1\n[report]\nonly = \"{NOWHERE}\"\nentry = \"0x30000000:{NEVER}\"\n"
        ),
    )
    .expect("board file");
    toml
}

#[test]
fn the_command_line_refuses_those_diagnostics_before_running() {
    let o = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args(["run"])
        .arg(keyed_board("env"))
        .env("EMU_XY_STATS", "1")
        .output()
        .expect("emu-xy");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(err.contains("[report] only: EMU_XY_STATS is set"), "{err}");
}

#[test]
fn the_command_line_refuses_the_outputs_that_hold_what_the_key_withholds() {
    for args in [vec!["--snapshot-at", "10"], vec!["--record", "rec"]] {
        let o = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
            .args(["run"])
            .arg(keyed_board("refuse"))
            .args(&args)
            .output()
            .expect("emu-xy");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{args:?}");
        assert!(
            err.contains("beside --snapshot-at or --record"),
            "{args:?}: {err}"
        );
    }
}

/// The case the gate exists for: a third-party test OS under the factory bootloader, a build
/// that is no dependency of this repository. Run by hand:
///
/// ```text
/// OPXY_IMAGES=... cargo test -p cli --release --test os_report_only -- --ignored --nocapture
/// ```
///
/// `WAFFLE_TESTOS_DIR` is the build's directory (holding `waffle-test.elf` and `waffle-test.ldr`,
/// read only) and `OPXY_FLASH_DUMP` the flash; without either the test reports itself SKIPPED. The ranges and
/// the entry come from that image's ELF at run time. Without the key the run is the control: the
/// addresses its `regs`, `pc`, `frames`, `new`, `tail` and digest `pc` lines show must not appear with
/// the key, and among them the two cores' stack pointers at the end of the control run on that
/// build ([`TESTOS_STACKS`]). Its own `bootkernel` lines must. Prints counts only. Only meaningful while no core
/// reaches the entry, as on the build this was written against; with a gate open, values inside the
/// ranges may rightly print, and the assertion on the control's set is skipped.
/// The master's and the slave's SP at the end of the control run on the build the test was
/// written against.
const TESTOS_STACKS: [&str; 2] = ["88a65b2c", "88a65afc"];

#[test]
#[ignore = "needs a third-party test OS build"]
fn a_waffle_test_os_under_the_factory_bootloader() {
    let (Some(build), Some(flash)) = (
        std::env::var_os("WAFFLE_TESTOS_DIR").map(PathBuf::from),
        std::env::var_os("OPXY_FLASH_DUMP").map(PathBuf::from),
    ) else {
        eprintln!("SKIPPED: needs WAFFLE_TESTOS_DIR and OPXY_FLASH_DUMP");
        return;
    };
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES").expect("OPXY_IMAGES"));
    let tools = images.parent().expect("parent").join("tools");
    let elf = std::fs::read(build.join("waffle-test.elf")).expect("the ELF");
    let u32_at = |o: usize| u32::from_le_bytes([elf[o], elf[o + 1], elf[o + 2], elf[o + 3]]);
    let u16_at = |o: usize| usize::from(u16::from_le_bytes([elf[o], elf[o + 1]]));
    let entry = u32_at(24);
    let (ph, size, n) = (u32_at(28) as usize, u16_at(42), u16_at(44));
    let mut ranges = Vec::new();
    let mut bytes = None;
    for k in 0..n {
        let p = ph + k * size;
        let (off, vaddr, filesz, memsz) =
            (u32_at(p + 4), u32_at(p + 8), u32_at(p + 16), u32_at(p + 20));
        if u32_at(p) != 1 || memsz == 0 {
            continue;
        }
        ranges.push((vaddr, u64::from(vaddr) + u64::from(memsz)));
        if vaddr <= entry && entry - vaddr + 16 <= filesz {
            let at = (off + entry - vaddr) as usize;
            bytes = Some(elf[at..at + 16].to_vec());
        }
    }
    let hex: String = bytes
        .expect("the entry's bytes")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let only: Vec<String> = ranges
        .iter()
        .map(|(s, e)| format!("{s:#x}-{e:#x}"))
        .collect();
    let key = format!(
        "[report]\nonly = \"{}\"\nentry = \"{entry:#x}:{hex}\"\n",
        only.join(" ")
    );
    let board = |tag: &str, report: &str| -> (String, String, String) {
        let dir = scratch(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let toml = dir.join("board.toml");
        std::fs::write(
            &toml,
            format!(
                "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
                 [run]\nlimit_ns = 25000000000\n[os]\ncontent = {:?}\nos = {:?}\nstall_ms = 100000\n\
                 fine_quantum_ns = 50\ncrc = \"s06\"\n{report}",
                flash,
                tools.join("bootloader/functions.tsv"),
                images.join("blackfin/content"),
                build.join("waffle-test.ldr"),
            ),
        )
        .expect("board");
        let out = dir.join("out");
        let o = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
            .args(["run"])
            .arg(&toml)
            .arg("--out")
            .arg(&out)
            .output()
            .expect("emu-xy");
        assert!(o.status.success(), "{tag}");
        (
            std::fs::read_to_string(out.join("os_report.txt")).expect("report"),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let (plain, _, _) = board("waffle-plain", "");
    let (report, stdout, stderr) = board("waffle-keyed", &key);

    // what the control shows on the lines the gate covers
    let gated = |l: &&str| {
        let l = l.trim_start();
        [
            "regs ", "frames ", "new ", "tail ", "master:", "slave:", "pc ", "str ",
        ]
        .iter()
        .any(|p| l.starts_with(p))
    };
    let values = |text: &str| -> BTreeSet<String> {
        text.lines()
            .filter(gated)
            .flat_map(|l| {
                hex_runs(l)
                    .filter(|r| r.len() == 8)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|r| u32::from_str_radix(r, 16).is_ok_and(in_guest_memory))
            .collect()
    };
    let control = values(&plain);
    let stacks: Vec<String> = TESTOS_STACKS.iter().map(|s| s.to_string()).collect();
    let opened = report.matches("entry reached at ").count();
    let shown = |text: &str| -> usize {
        // the image's own load is meant to show
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| !l.contains("line bootkernel "))
            .collect();
        let kept = kept.join("\n");
        let found: BTreeSet<&str> = hex_runs(&kept).filter(|r| r.len() == 8).collect();
        control
            .iter()
            .filter(|v| found.contains(v.as_str()))
            .count()
    };
    let in_control = stacks.iter().filter(|v| control.contains(*v)).count();
    let (r, o, e) = (shown(&report), shown(&stdout), shown(&stderr));
    let stack_hits = stacks
        .iter()
        .filter(|v| {
            [&report, &stdout, &stderr]
                .iter()
                .any(|t| t.contains(v.as_str()))
        })
        .count();
    let blocks = report.matches("line bootkernel block ").count();
    let addressed = ranges
        .iter()
        .filter(|(s, _)| report.contains(&format!(" {s:08x} ")))
        .count();
    eprintln!(
        "control: {} values on the gated lines, {in_control} of the 2 stack addresses among them",
        control.len()
    );
    eprintln!(
        "with the key: {opened} cores arrived; those values in os_report.txt {r}, stdout {o}, \
         stderr {e}; the 2 stack addresses {stack_hits}; bootkernel block lines {blocks}, naming \
         {addressed} of the image's {} segments",
        ranges.len()
    );
    assert_eq!(in_control, 2, "the control does not show the stacks");
    assert_eq!(stack_hits, 0);
    if opened == 0 {
        assert_eq!((r, o, e), (0, 0, 0));
    }
    assert!(
        blocks > 0 && addressed > 0,
        "the image's own load does not show"
    );
    assert_eq!(hashes(&plain), hashes(&report), "the state hashes");
}

#[test]
fn the_address_printing_diagnostics_are_refused_with_the_key() {
    assert_eq!(cli::run::refuse_address_env(|_| false), Ok(()));
    for v in [
        "EMU_XY_STATS",
        "EMU_XY_TOP",
        "EMU_XY_DUMP",
        "EMU_XY_RUNPROF",
    ] {
        let e = cli::run::refuse_address_env(|x| x == v).unwrap_err();
        assert!(e.contains(v), "{e}");
    }
}
