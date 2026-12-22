//! The factory chain (flash, `os.ldr`, content) from reset on the timed tier, the window's
//! default tier, at `[os] fine_quantum_ns` 25, 50 (the default) and 100: both OSes start and the
//! screen moves on from the bootloader's to the OS's. With quad I/O timing the RELEASE exchange
//! goes the master's way first on this tier, and while a slave SPI2 disabled with PA4 still handed
//! to it read as PA6 low the two OSes never got in step and the screen stayed at the
//! bootloader's (`docs/devices/bridge.md`, "The quantum near the bridge" and assumption 1).
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`, `blackfin/content`); reports
//! itself SKIPPED otherwise. `#[ignore]`: a few seconds of guest time per quantum; run with
//! `--ignored`, in either build (the same results; about 15 s of host time in release, a few
//! minutes in debug). `TIMED_BOOT_MS` sets the guest time (default 2500).

use std::path::PathBuf;

fn images() -> Option<PathBuf> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && images.join("blackfin/content").is_dir();
    ok.then_some(images)
}

/// The `os from Some(<ns>)` start time of each core's OS in `os_report.txt`, master first.
fn os_starts(report: &str) -> Vec<Option<u64>> {
    report
        .lines()
        .filter(|l| l.starts_with("master: ") || l.starts_with("slave: "))
        .map(|l| {
            let rest = l.split("os from ").nth(1)?;
            let n = rest.strip_prefix("Some(")?.split(')').next()?;
            n.parse().ok()
        })
        .collect()
}

#[test]
#[ignore = "seconds of guest time from reset at three quanta; needs OPXY_IMAGES"]
fn factory_chain_reaches_the_os_screens_on_the_timed_tier() {
    let Some(images) = images() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and content"
        );
        return;
    };
    let ms: u64 = std::env::var("TIMED_BOOT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2500);
    for quantum in [25u64, 50, 100] {
        let text = format!(
            "[images]\nflash = {:?}\n[cpu]\ntier = \"timed\"\n[os]\nos = {:?}\ncontent = {:?}\n\
             fine_quantum_ns = {quantum}\nstall_ms = 40000\n[run]\nlimit_ns = {}\n",
            images.join("opxy_flash.bin"),
            images.join("blackfin/bin/os.ldr"),
            images.join("blackfin/content"),
            ms * 1_000_000,
        );
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("timed_boot_{quantum}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let board = dir.join("board.toml");
        std::fs::write(&board, text).expect("board file");
        let st = std::process::Command::new(env!("CARGO_BIN_EXE_emu-xy"))
            .arg("run")
            .arg(&board)
            .arg("--out")
            .arg(&dir)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("emu-xy");
        assert!(st.success(), "emu-xy {st} at {quantum} ns");
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).expect(f);
        let starts = os_starts(&read("os_report.txt"));
        assert_eq!(starts.len(), 2, "a master and a slave line at {quantum} ns");
        let (Some(master), Some(slave)) = (starts[0], starts[1]) else {
            panic!("an OS did not start at {quantum} ns: {starts:?}");
        };
        // screen.txt: `<seconds> <hash>` per change; the OS's screens come after both OSes
        // started (the stall left the bootloader's screen, drawn before either)
        let both_ns = master.max(slave);
        let screens: Vec<(u64, String)> = read("screen.txt")
            .lines()
            .map(|l| {
                let (t, h) = l.split_once(' ').expect("time and hash");
                let ns = (t.parse::<f64>().expect("seconds") * 1e9).round() as u64;
                (ns, h.to_string())
            })
            .collect();
        let after: Vec<&(u64, String)> = screens.iter().filter(|(t, _)| *t > both_ns).collect();
        eprintln!(
            "{quantum} ns: OS starts {master} / {slave} ns, {} screens, {} after both started",
            screens.len(),
            after.len()
        );
        assert!(
            after.len() >= 2,
            "the screen did not move on after both OSes started at {quantum} ns: {screens:?}"
        );
    }
}

/// The same chain at the default quantum with the wait-loop fast-forward on and off
/// (`EMU_XY_WAITLOOPS`, `docs/wait-loops.md`, "Under timing"): the same run, to the end state's
/// digests (registers, instructions, cycles, bus and board hashes), the screens and the
/// schedule. Needs and skips as the test above; `TIMED_BOOT_MS` sets the guest time.
#[test]
#[ignore = "seconds of guest time from reset, twice; needs OPXY_IMAGES"]
fn factory_chain_runs_the_same_with_the_wait_loop_fast_forward_off() {
    let Some(images) = images() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and content"
        );
        return;
    };
    let ms: u64 = std::env::var("TIMED_BOOT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2500);
    let text = format!(
        "[images]\nflash = {:?}\n[cpu]\ntier = \"timed\"\n[os]\nos = {:?}\ncontent = {:?}\n\
         stall_ms = 40000\n[run]\nlimit_ns = {}\n",
        images.join("opxy_flash.bin"),
        images.join("blackfin/bin/os.ldr"),
        images.join("blackfin/content"),
        ms * 1_000_000,
    );
    let mut results = Vec::new();
    for mode in ["off", "on"] {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("timed_boot_wl_{mode}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let board = dir.join("board.toml");
        std::fs::write(&board, &text).expect("board file");
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_emu-xy"))
            .env("EMU_XY_WAITLOOPS", mode)
            .arg("run")
            .arg(&board)
            .arg("--out")
            .arg(&dir)
            .output()
            .expect("emu-xy");
        assert!(out.status.success(), "emu-xy {} with {mode}", out.status);
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).expect(f);
        let report = read("os_report.txt");
        let end: Vec<&str> = report
            .lines()
            .skip_while(|l| !l.starts_with("now_ns"))
            .collect();
        assert!(!end.is_empty(), "the report's end digests with {mode}");
        results.push((
            end.join("\n"),
            read("screen.txt"),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ));
    }
    let (off, on) = (&results[0], &results[1]);
    assert_eq!(off.0, on.0, "the end state");
    assert_eq!(off.1, on.1, "the screens");
    assert_eq!(off.2, on.2, "the run's output");
    eprintln!(
        "{} ms: the same with the fast-forward off and on\n{}",
        ms, on.0
    );
}
