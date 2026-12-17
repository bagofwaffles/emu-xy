//! Headless I/O: the OS board with the factory content reaches its main screen and plays a note
//! when a note key is pressed.
//!
//! Both cores from reset on the cpu-bf translator with the card built from `os.ldr` and the
//! factory content; after the main screen the test presses middle C (PSoC key 0x21: the note
//! keys are 0x1a–0x31, the OS's note test at `0x8d5b698c` is `key - 0x1a < 0x18`) through
//! `OsBoard::send` and compares the audio tap's level before and during the press.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`, `blackfin/content`) and the
//! name tables beside it (`$OPXY_IMAGES/../tools`); reports itself SKIPPED
//! otherwise. `#[ignore]`: minutes of wall time (in release on an M-series Mac, about 3 min from
//! reset, about 1 min from `M4_IO_SNAP`).
//!
//! Fast start: with `M4_IO_SNAP=FILE` the test restores the board snapshot `FILE` (taken at
//! `SNAP_NS`) instead of running from reset; when `FILE` is missing or was taken with other
//! images or devices, the test runs from reset and writes it. The same board as
//! `emu-xy run os-content.toml --snapshot-at 3600 --snapshot-out FILE` (the CLI's snapshot of
//! that board is accepted too).

use board::os::{board_from_file, End, Observers};
use board::os_io::{Audio, DEFAULT_AUDIO_SLOTS};
use board::BoardFile;
use cli::run::build_core;
use devices::script::Input;
use std::path::PathBuf;

// Wall time (release, M-series Mac): about 2 min from reset to `SNAP_NS`, then about 1 min for
// the rest; from a snapshot only the second part.
/// Where the run is snapshotted (and `M4_IO_SNAP` restored from): after the master sends the
/// slave the sample set (0xa4 messages at 3.49 s) and the slave's loader has started.
const SNAP_NS: u64 = 3_600_000_000;
/// Guest time of the press: the master reaches `main_loop_bfm` at about 3.1 s; 5 s leaves the
/// GUI time to draw and the slave's loader time to fill the sample map.
const PRESS_NS: u64 = 5_000_000_000;
/// How long the key is held.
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

#[test]
#[ignore = "minutes of wall time; run with --ignored"]
fn note_key_after_main_screen_makes_sound() {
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
    let t0 = std::time::Instant::now();
    let mut b = board_from_file(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::REPORT,
    )
    .expect("board");
    let stall = 100_000_000_000;
    let run_to = |b: &mut board::os::OsBoard, t: u64| {
        let end = b.run(t, stall, |_| false);
        assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
    };
    let snap = std::env::var_os("M4_IO_SNAP").map(PathBuf::from);
    let restored = match &snap {
        Some(p) if p.is_file() => match b.restore_file(p) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("{}: {e}; running from reset", p.display());
                b = board_from_file(
                    &file,
                    build_core(file.cpu.tier),
                    build_core(file.cpu.tier),
                    Observers::REPORT,
                )
                .expect("board");
                false
            }
        },
        _ => false,
    };
    let io = b.io();
    if !restored {
        run_to(&mut b, SNAP_NS);
        if let Some(p) = &snap {
            b.snapshot_file(p).expect("write the snapshot");
            eprintln!("wrote {}", p.display());
        }
    }
    run_to(&mut b, PRESS_NS - HOLD_NS);
    io.take_audio();
    run_to(&mut b, PRESS_NS);
    let before = io.take_audio();
    let frame = io.frame().expect("display");
    assert!(frame.display_on, "the display is on before the press");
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
    eprintln!(
        "{:?}: peak before {p0:#010x} ({} frames), during {p1:#010x} ({} frames); inputs {:?}",
        t0.elapsed(),
        before.frames(),
        during.frames(),
        io.input_log(),
    );
    assert!(during.frames() > 10_000, "audio ran during the press");
    // The key-up is due at the window's end; an input is applied at the next injection point,
    // which may fall after it, so run 1 ms on before reading the log.
    run_to(&mut b, PRESS_NS + HOLD_NS + 1_000_000);
    let keys: Vec<(u8, bool)> = io
        .input_log()
        .iter()
        .filter_map(|e| match e.input {
            Input::Key { index, down } => Some((index, down)),
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        [(KEY_C4, true), (KEY_C4, false)],
        "the key-down and key-up reached the PSoC"
    );
    assert!(
        p1 > 0 && p1 > 4 * p0.max(1),
        "the note is audible over the idle level"
    );
}
