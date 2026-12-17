//! Every instrument engine of the factory content renders a note.
//!
//! For each sound key S1–S8 (PSoC keys 0x0e–0x15, the OS's key-name table `0x8d5b69a4`) the test
//! restores the board at `SNAP_NS`, presses the sound key at `SELECT_NS` (which selects that
//! sound's engine page on track 1), then middle C (0x21) 250 ms later, and compares the audio
//! tap's peak during the note with the peak just before it. Each sound starts from the same
//! snapshot so that one engine's failure does not hide the others (observed: in one session
//! that selects S1..S8 in turn, the OS stops rendering after the fourth note; open item in the
//! report).
//!
//! Needs `$OPXY_IMAGES` like `m4_io`; reports itself SKIPPED otherwise. With
//! `OS_TRACKS_SNAP=FILE` the snapshot is read from `FILE`, or written there when it is missing
//! or stale (the same board as `emu-xy run os-content.toml --snapshot-at 3600`).

use board::os::{board_from_file, End, Observers, OsBoard};
use board::os_io::{Audio, DEFAULT_AUDIO_SLOTS};
use board::BoardFile;
use cli::run::build_core;
use devices::script::Input;
use std::path::PathBuf;

// Wall time (release, M-series Mac): about 2 min to `SNAP_NS` when no snapshot is given, then
// about 20 s per sound: about 3 min with OS_TRACKS_SNAP present, 5 min without.
const SNAP_NS: u64 = 3_600_000_000;
/// The main screen is up and the sample map loaded (m4_io presses its note at 5 s; the
/// sound-key pages answer from 3.8 s, observed).
const SELECT_NS: u64 = 3_800_000_000;
const KEY_HOLD_NS: u64 = 60_000_000;
const NOTE_NS: u64 = SELECT_NS + 250_000_000;
const NOTE_HOLD_NS: u64 = 200_000_000;
const KEY_C4: u8 = 0x21;
const KEY_S1: u8 = 0x0e;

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

fn run_to(b: &mut OsBoard, t: u64) {
    let end = b.run(t, 100_000_000_000, |_| false);
    assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
}

fn key(b: &mut OsBoard, t: u64, hold: u64, index: u8) {
    b.send(t, Input::Key { index, down: true });
    b.send(t + hold, Input::Key { index, down: false });
}

#[test]
#[ignore = "minutes of wall time; run with --ignored"]
fn every_sound_renders_a_note() {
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
    let new_board = || {
        board_from_file(
            &file,
            build_core(file.cpu.tier),
            build_core(file.cpu.tier),
            Observers::REPORT,
        )
        .expect("board")
    };
    let t0 = std::time::Instant::now();
    let snap = std::env::var_os("OS_TRACKS_SNAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("os-tracks-3600.snap"));
    if new_board().restore_file(&snap).is_err() {
        let mut b = new_board();
        run_to(&mut b, SNAP_NS);
        b.snapshot_file(&snap).expect("write the snapshot");
        eprintln!("wrote {} after {:?}", snap.display(), t0.elapsed());
    }
    let mut results = Vec::new();
    for s in 0..8u8 {
        let mut b = new_board();
        b.restore_file(&snap).expect("restore the snapshot");
        let io = b.io();
        key(&mut b, SELECT_NS, KEY_HOLD_NS, KEY_S1 + s);
        key(&mut b, NOTE_NS, NOTE_HOLD_NS, KEY_C4);
        run_to(&mut b, NOTE_NS - NOTE_HOLD_NS);
        io.take_audio();
        run_to(&mut b, NOTE_NS);
        let before = peak(&io.take_audio());
        run_to(&mut b, NOTE_NS + NOTE_HOLD_NS);
        let during = io.take_audio();
        let p = peak(&during);
        eprintln!(
            "S{}: peak before {before:#010x}, during {p:#010x} ({} frames) at {:?}",
            s + 1,
            during.frames(),
            t0.elapsed()
        );
        results.push((s + 1, before, p, during.frames()));
    }
    let silent: Vec<_> = results
        .iter()
        .filter(|&&(_, p0, p1, frames)| !(frames > 5_000 && p1 > 0 && p1 > 4 * p0.max(1)))
        .collect();
    assert!(
        silent.is_empty(),
        "sounds without an audible note (S, before, during, frames): {silent:?}"
    );
}
