//! The OS board's observers (`board::os::Observers`, `docs/board.md` §Observers) watch the
//! guest and never change it.
//!
//! Two boards of one board file run side by side through the same stops and inputs, one with no
//! observers (the plain run: the window, `emu-xy run` with no output) and one with the report's
//! (`Observers::REPORT`). They must end with the same machine
//! snapshot (both cores, both buses with RAM and every device, the timeline), the same
//! scheduling counters (the `schedule:` line's quanta and executed instructions), the same
//! audio and the same LEDs; the plain board's hooks must have seen nothing (no hook installed),
//! the report board's must have seen the run. `state_hash` is not compared: it holds the
//! backing-store audit switches, which only the report turns on.
//!
//! (a) From reset on the content-less board to `OS_OBS_RESET_MS` (default 800), past both
//! cores' hand-over to the OS. (b) From the
//! content board's 3.6 s snapshot `OS_OBS_SNAP` (`emu-xy run os-content.toml --snapshot-at
//! 3600`) with `tools/bench/play.txt` (PLAY at 3.9 s) to `OS_OBS_PLAY_MS` (default 4200), the
//! benchmark's playing workload. (c) As (a) with `[os] fine_policy = "window"`, the policy whose
//! bridge marks come from the MMR hooks (kept on a plain board). All need `$OPXY_IMAGES` as `m2_os.rs` does and report
//! themselves SKIPPED otherwise; run in release.

use board::os::{board_from_file, Observers, OsBoard, MASTER, SLAVE};
use board::os_snap::{audio_hash, FNV0};
use board::BoardFile;
use cli::run::build_core;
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

fn ms(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
        * 1_000_000
}

/// What a run leaves that the guest decides: the machine snapshot, the scheduling counters,
/// the audio drained, the LEDs.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    machine: Vec<u8>,
    stats: bus::MachineStats,
    audio: u64,
    leds: Vec<u16>,
    end: board::os::End,
}

/// Build `file`'s board with `obs`, restore `snap` if given, send `events` (those the snapshot
/// does not hold), and run to `until` in 10 ms steps as `emu-xy run` does.
fn run(
    file: &BoardFile,
    obs: Observers,
    snap: Option<&[u8]>,
    events: &[devices::script::Event],
    until: u64,
) -> (Outcome, OsBoard) {
    let mut b = board_from_file(
        file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        obs,
    )
    .expect("board");
    if let Some(s) = snap {
        b.restore(&mut &s[..]).expect("restore");
    }
    for e in events.iter().skip(b.inputs_sent() as usize) {
        b.send(e.at_ns, e.input.clone());
    }
    let io = b.io();
    let mut audio = FNV0;
    let end = loop {
        let t = b.machine().now_ns();
        let end = b.run((t + 10_000_000).min(until), u64::MAX, |_| false);
        audio = audio_hash(audio, &io.take_audio().words);
        if end != board::os::End::Limit || b.machine().now_ns() >= until {
            break end;
        }
    };
    let mut machine = Vec::new();
    b.machine().snapshot(&mut machine).expect("snapshot");
    let stats = b.machine().stats().clone();
    let leds = io.leds().to_vec();
    (
        Outcome {
            machine,
            stats,
            audio,
            leds,
            end,
        },
        b,
    )
}

/// Run the plain and the report board and compare them; returns the report board.
fn compare(
    file: &BoardFile,
    snap: Option<&[u8]>,
    events: &[devices::script::Event],
    until: u64,
) -> OsBoard {
    let (plain, pb) = run(file, Observers::NONE, snap, events, until);
    let (report, rb) = run(file, Observers::REPORT, snap, events, until);
    for core in [MASTER, SLAVE] {
        let (p, r) = (pb.marks(core), rb.marks(core));
        // the `"window"` policy keeps the MMR hooks (its bridge marks), never the entry hook
        let window = file.os.as_ref().and_then(|o| o.fine_policy.as_deref()) == Some("window");
        assert_eq!(
            p.calls.0, 0,
            "core {}: the plain board has no entry hook",
            core.0
        );
        assert_eq!(
            p.calls.1 > 0,
            window,
            "core {}: MMR hooks only for the window policy",
            core.0
        );
        assert_eq!(p.distinct, 0, "core {}: no entries seen", core.0);
        assert!(p.recent.is_empty());
        assert!(
            r.calls.0 > 0 && r.calls.1 > 0,
            "core {}: the report board's hooks ran",
            core.0
        );
    }
    assert!(!pb.observers().report && rb.observers().report);
    eprintln!(
        "executed {:?}, {} quanta",
        plain.stats.executed, plain.stats.quanta
    );
    assert_eq!(plain.end, report.end);
    assert_eq!(plain.stats, report.stats, "scheduling counters");
    assert_eq!(plain.audio, report.audio, "audio");
    assert_eq!(plain.leds, report.leds, "LEDs");
    assert!(plain.machine == report.machine, "machine snapshots differ");
    rb
}

/// The content-less board; `extra` adds `[os]` keys.
fn content_less(images: &Path, tools: &Path, extra: &str) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\n{extra}",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

/// (a) From reset.
#[test]
#[ignore = "tens of ms of guest time from reset; needs OPXY_IMAGES; release"]
fn observers_do_not_change_the_guest_from_reset() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let file = content_less(&images, &tools, "");
    let rb = compare(&file, None, &[], ms("OS_OBS_RESET_MS", 800));
    // past the hand-over to the OS, where the report starts the backing-store audit
    for core in [MASTER, SLAVE] {
        assert!(rb.marks(core).os_ns.is_some(), "core {}: in the OS", core.0);
    }
}

/// (c) From reset with `fine_policy = "window"`, where the MMR hooks' bridge marks open the fine
/// windows: a plain board keeps them, so it runs the same schedule.
#[test]
#[ignore = "tens of ms of guest time from reset; needs OPXY_IMAGES; release"]
fn observers_do_not_change_the_guest_under_the_window_policy() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let file = content_less(&images, &tools, "fine_policy = \"window\"\n");
    compare(&file, None, &[], ms("OS_OBS_RESET_MS", 800));
}

/// (b) The playing workload from the content snapshot.
#[test]
#[ignore = "hundreds of ms of guest time from a content snapshot; needs OS_OBS_SNAP; release"]
fn observers_do_not_change_the_guest_while_playing() {
    let (Some((images, tools)), Some(snap)) = (inputs(), std::env::var_os("OS_OBS_SNAP")) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES (with blackfin/content) and OS_OBS_SNAP");
        return;
    };
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\nstall_ms = 100000\n\
         fine_quantum_ns = 50\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        images.join("blackfin/content"),
        tools.join("names/functions.tsv"),
    );
    let file = BoardFile::parse(&text, &images).expect("board file");
    let snap = std::fs::read(&snap).expect("read OS_OBS_SNAP");
    let play = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/bench/play.txt");
    let events = cli::run::read_script(&play).expect("play.txt");
    compare(&file, Some(&snap), &events, ms("OS_OBS_PLAY_MS", 4200));
}
