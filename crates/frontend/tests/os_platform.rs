//! [`OsPlatform`] on the real images, without a window or an audio device: the board file of
//! `crates/cli/tests/m2_os.rs` (content-less), stepped as the runner steps it.
//!
//! - the bootloader's splash reaches the panel (a lit, non-black visible area) within 0.3 s of
//!   guest time (it does at about 0.15–0.2 s);
//! - an input pushed between two slices is applied at that slice boundary and logged by
//!   `OsIo::input_log`, and recorded in the input-script format;
//! - a snapshot restored and run again reproduces the same guest time and panel.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`) and the function-name
//! tables beside it (`$OPXY_IMAGES/../tools`); reports itself SKIPPED otherwise.

use board::BoardFile;
use frontend::os::OsPlatform;
use frontend::platform::{Input, Platform};
use std::path::{Path, PathBuf};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn board_file(images: &Path, tools: &Path) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 1000\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

const SLICE_NS: u64 = 10_000_000;
const SPLASH_LIMIT_NS: u64 = 300_000_000;

fn lit(p: &OsPlatform) -> bool {
    let f = p.frame();
    f.display_on && f.visible().iter().any(|&px| px != 0)
}

#[test]
fn os_platform_shows_the_splash_logs_an_input_and_restores_a_snapshot() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let t0 = std::time::Instant::now();
    let mut p = OsPlatform::new(&board_file(&images, &tools)).expect("board");
    assert_eq!(p.guest_ns(), 0);
    assert!(!lit(&p), "the panel is dark at reset");
    while !lit(&p) && p.guest_ns() < SPLASH_LIMIT_NS {
        p.step(SLICE_NS).expect("step");
    }
    let splash_ns = p.guest_ns();
    eprintln!("{:?}: splash by {splash_ns} ns", t0.elapsed());
    assert!(lit(&p), "no lit, non-black panel by {SPLASH_LIMIT_NS} ns");

    // An input between two slices, recorded.
    let dir = std::env::temp_dir().join(format!("emu-xy-os-platform-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let rec = dir.join("inputs.script");
    p.start_recording(&rec).expect("record");
    let key = Input::Key {
        index: 0x21,
        down: true,
    };
    let sent_ns = p.guest_ns();
    p.push_input(key.clone());
    p.step(SLICE_NS).expect("step");
    // The input is in the file before any stop (quitting while recording sends none).
    let early = std::fs::read_to_string(&rec).expect("read");
    assert_eq!(devices::script::parse(&early).expect("parses").len(), 1);
    p.stop_recording().expect("stop");
    let log = p.io().input_log();
    eprintln!("{:?}: inputs {log:?}", t0.elapsed());
    assert_eq!(log.len(), 1, "the input reached its peer");
    assert_eq!(log[0].input, key);
    assert!(
        (sent_ns..p.guest_ns()).contains(&log[0].at_ns),
        "applied in the slice after it was sent ({} not in {sent_ns}..{})",
        log[0].at_ns,
        p.guest_ns()
    );
    let recorded = devices::script::parse(&std::fs::read_to_string(&rec).expect("read"))
        .expect("the recording parses as an input script");
    assert_eq!(recorded.len(), 1);
    assert_eq!((recorded[0].at_ns, &recorded[0].input), (sent_ns, &key));

    // Snapshot, run, restore, run again: the same time and panel.
    let snap = dir.join("board.snap");
    p.save_snapshot(&snap).expect("save");
    p.step(SLICE_NS).expect("step");
    let (t1, f1) = (p.guest_ns(), p.frame());
    p.load_snapshot(&snap).expect("load");
    p.step(SLICE_NS).expect("step");
    let (t2, f2) = (p.guest_ns(), p.frame());
    eprintln!("{:?}: snapshot rerun {t1} / {t2}", t0.elapsed());
    assert_eq!(t1, t2, "the rerun ends at the same guest time");
    assert!(f1 == f2, "the rerun shows the same panel");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--scenario`: a script's events go in at their own guest times from power-on (the
/// timeline's, as `emu-xy run --scenario` sends them), not shifted as a replay is; a board that
/// has already run refuses one; a script that does not parse names its file and line.
#[test]
fn a_scenario_applies_from_power_on() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let dir = std::env::temp_dir().join(format!("emu-xy-os-scenario-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("held.txt");
    std::fs::write(&path, "0ms keystatus 0000000100000000\n50ms key 3 down\n").expect("write");
    let events = frontend::os::read_script(&path).expect("reads");
    let want: Vec<u64> = events.iter().map(|e| e.at_ns).collect();
    assert_eq!(want, [0, 50_000_000]);

    let mut p = OsPlatform::new(&board_file(&images, &tools)).expect("board");
    assert_eq!(p.apply_scenario(events.clone()).expect("applies"), 2);
    while p.guest_ns() < 100_000_000 {
        p.step(SLICE_NS).expect("step");
    }
    let log = p.io().input_log();
    assert_eq!(log.len(), 2, "both events reached their peer: {log:?}");
    for (l, e) in log.iter().zip(&events) {
        assert_eq!(l.input, e.input);
        assert!(
            (e.at_ns..e.at_ns + SLICE_NS).contains(&l.at_ns),
            "applied at {} ns for a script time of {} ns",
            l.at_ns,
            e.at_ns
        );
    }
    let late = p.apply_scenario(events).unwrap_err();
    assert!(late.to_string().contains("power-on"), "{late}");

    std::fs::write(&path, "0ms keystatus 00\n").expect("write");
    let bad = frontend::os::read_script(&path).unwrap_err().to_string();
    assert!(bad.contains("held.txt:1"), "{bad}");
    let _ = std::fs::remove_dir_all(&dir);
}
