//! Regression: after the OS asks the PSoC for its VBUS
//! status (request `0x33` at about 6.09 s, `power_update_vbus` 8d4d6438 through
//! `serial_request` 8c046332), the PSoC link leaves its awaiting-reply state and note keys
//! still play. Before the PSoC peer answered `0x33`, the link stayed in the request, the OS's
//! deliver path 11a01230 queued the `0x42` key bitmaps to `command_handler_dispatch`'s greeting
//! check, and every key after 6.15 s was lost.
//!
//! Needs `$OPXY_IMAGES` as `m4_io.rs` does; `M4_IO_SNAP=FILE` (the 3.6 s snapshot) for a fast
//! start, else the run starts from reset. `#[ignore]`: about 1.5 min from the snapshot.

use board::os::{board_from_file, End, Observers, OsBoard, MASTER};
use board::os_io::{Audio, DEFAULT_AUDIO_SLOTS};
use board::BoardFile;
use cli::run::build_core;
use cpu_api::{Bus, Width};
use devices::script::Input;
use std::path::PathBuf;

/// `// observed:` the PSoC SerialMessageHandler is at 0x84182710 in this OS image and its
/// in-request byte at +0x3f668 (set by `serial_request` 8c046332, read by 11a01230).
const IN_REQUEST: u32 = 0x8418_2710 + 0x3f668;
/// After the VBUS request (6.09 s) and its 100 ms timeout.
const PRESS_NS: u64 = 6_300_000_000;
const HOLD_NS: u64 = 300_000_000;
/// Middle C.
const KEY_C4: u8 = 0x21;

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && images.join("blackfin/content").is_dir()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn peak(a: &Audio) -> u32 {
    let l = a.levels();
    [DEFAULT_AUDIO_SLOTS.0, DEFAULT_AUDIO_SLOTS.1]
        .iter()
        .filter_map(|&s| l.get(s))
        .map(|x| x.peak)
        .max()
        .unwrap_or(0)
}

fn in_request(b: &mut OsBoard) -> u8 {
    let w = b.machine().with_bus(MASTER, |bus| {
        bus.read(IN_REQUEST & !3, Width::B4).expect("link") as u32
    });
    (w >> (8 * (IN_REQUEST & 3))) as u8
}

#[test]
#[ignore = "minutes of wall time; run with --ignored"]
fn keys_play_after_the_vbus_request() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr, blackfin/content and ../tools");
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
    let mut b = board_from_file(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::REPORT,
    )
    .expect("board");
    if let Some(p) = std::env::var_os("M4_IO_SNAP").map(PathBuf::from) {
        if let Err(e) = b.restore_file(&p) {
            eprintln!("{}: {e}; running from reset", p.display());
            b = board_from_file(
                &file,
                build_core(file.cpu.tier),
                build_core(file.cpu.tier),
                Observers::REPORT,
            )
            .expect("board");
        }
    }
    let run_to = |b: &mut OsBoard, t: u64| {
        let end = b.run(t, 100_000_000_000, |_| false);
        assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
    };
    let io = b.io();
    run_to(&mut b, PRESS_NS - HOLD_NS);
    io.take_audio();
    run_to(&mut b, PRESS_NS);
    let before = io.take_audio();
    assert_eq!(
        in_request(&mut b),
        0,
        "the PSoC link is not waiting for a reply"
    );
    b.send(
        PRESS_NS,
        Input::Key {
            index: KEY_C4,
            down: true,
        },
    );
    b.send(
        PRESS_NS + HOLD_NS,
        Input::Key {
            index: KEY_C4,
            down: false,
        },
    );
    run_to(&mut b, PRESS_NS + HOLD_NS);
    let during = io.take_audio();
    let (p0, p1) = (peak(&before), peak(&during));
    eprintln!("peak before {p0:#010x}, during {p1:#010x}");
    assert!(during.frames() > 10_000, "audio ran during the press");
    assert!(
        p1 > 0 && p1 > 4 * p0.max(1),
        "the note is audible over the idle level"
    );
}
