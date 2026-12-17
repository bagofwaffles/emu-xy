//! The window's monitors watch the guest and never change it (`docs/frontend.md`, "The
//! panel"; the style of `crates/cli/tests/os_observers.rs`).
//!
//! Two boards of one board file run side by side in 1 ms slices, as the window's runner steps
//! them: a plain one (`board::os::board_from_file` with `Observers::NONE`, no written-page
//! tracking, nothing read) and the window's (`OsPlatform`: the written-page statistic on in both
//! cores, each core's pc sampled after every slice, and every metric read after every slice,
//! far more often than the window's 60 Hz). They must end with the same machine snapshot (both
//! cores, both buses with RAM and every device, the timeline), the same scheduling counters and
//! the same LEDs. The monitored board's numbers must have moved (the monitors were live).
//!
//! From reset to `MONITOR_NOEFFECT_MS` of guest time (default 300), or until both boards halt
//! (the content-less board's OS stops in emulation mode without its content; the same place for
//! both is part of the check). `MONITOR_NOEFFECT_BOARD` names another board file (in release,
//! `target/os-content.toml` to 4000 ms reaches the OS's main screen). Needs `$OPXY_IMAGES` and
//! the name tables beside it, as `os_platform.rs` does; reports itself SKIPPED otherwise.

use board::os::{board_from_file, Observers};
use board::BoardFile;
use frontend::metrics::Metrics;
use frontend::os::OsPlatform;
use frontend::platform::Platform;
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
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

const SLICE_NS: u64 = 1_000_000;

#[test]
fn reading_the_monitors_every_slice_changes_nothing_in_the_guest() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let until = std::env::var("MONITOR_NOEFFECT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300)
        * 1_000_000;
    let file = match std::env::var_os("MONITOR_NOEFFECT_BOARD") {
        Some(p) => frontend::os::load_board_file(Path::new(&p)).expect("board file"),
        None => board_file(&images, &tools),
    };
    let core = || -> Box<dyn cpu_api::Cpu> { Box::new(cpu_bf::translate::Translator::new()) };
    let mut plain = board_from_file(&file, core(), core(), Observers::NONE).expect("board");
    let mut watched = OsPlatform::new(&file).expect("board");
    let mut m = Metrics::default();
    let (mut first, mut moved) = (None, false);
    while watched.guest_ns() < until {
        let t = plain.machine().now_ns();
        let end = plain.run(t + SLICE_NS, u64::MAX, |_| false);
        let step = watched.step(SLICE_NS);
        assert_eq!(plain.machine().now_ns(), watched.guest_ns(), "in step");
        let halted = matches!(end, board::os::End::Halt(..) | board::os::End::Stuck);
        assert_eq!(halted, step.is_err(), "{end:?} {step:?}");
        watched.metrics(&mut m);
        let fig = m
            .cores
            .iter()
            .map(|c| {
                (
                    c.executed,
                    c.pc,
                    c.regions.iter().filter_map(|r| r.written).sum::<u64>(),
                )
            })
            .collect::<Vec<_>>();
        match &first {
            None => first = Some(fig),
            Some(f) => moved |= *f != fig,
        }
        if halted {
            eprintln!("both halted at {} ns: {end:?}", watched.guest_ns());
            break;
        }
    }
    assert!(moved, "the monitors saw nothing move");
    assert_eq!(m.cores.len(), 2);
    assert!(
        m.cores.iter().all(|c| c.samples > 0 && !c.top.is_empty()),
        "{:?}",
        m.cores
    );
    assert!(
        m.cores
            .iter()
            .all(|c| c.regions.iter().any(|r| r.written.is_some_and(|w| w > 0))),
        "written pages tracked"
    );
    let snap = |b: &mut board::os::OsBoard| {
        let mut v = Vec::new();
        b.machine().snapshot(&mut v).expect("snapshot");
        v
    };
    let (a, b) = (snap(&mut plain), snap(watched.board()));
    assert_eq!(
        plain.machine().stats(),
        watched.board().machine().stats(),
        "scheduling counters"
    );
    assert_eq!(plain.io().leds(), watched.io().leds(), "LEDs");
    assert!(
        a == b,
        "machine snapshots differ ({} vs {} bytes)",
        a.len(),
        b.len()
    );
    eprintln!(
        "{} ms: same machine ({} bytes), master {} cycles executed",
        watched.guest_ns() / 1_000_000,
        a.len(),
        m.cores[0].executed
    );
}
