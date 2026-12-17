//! `usb midi` from the input script reaches the OS, and `[io] perf` and `midi_log` write their
//! files (`docs/devices/input_script.md` "USB", `docs/board.md` "Headless run").
//!
//! The factory content board with the USB host plugged at 3 s (the default): at 4.2 s the
//! volume (control 5) goes to 70 % (headless runs start at 0), at 4.4 s a note on, middle C on
//! channel 1, arrives as a script event; the test compares the DAC's peak in the 200 ms after it
//! with the 200 ms before (as `os_usb::usb_midi_both_ways` does for the board's own
//! `os_usb::midi_send`). `perf.txt` has a line per 100 ms with a load and an instruction rate
//! for each core, and `midi.log` is written.
//!
//! Needs `$OPXY_IMAGES` like `m4_io`; reports itself SKIPPED otherwise. `#[ignore]`: about 10 s
//! in release.

use board::os_io::{run_file_with, SendAll};
use board::BoardFile;
use cli::run::build_core;
use std::path::PathBuf;

const NOTE_MS: u64 = 4400;

fn board_file() -> Option<BoardFile> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let content = images.join("blackfin/content");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && content.is_dir()
        && tools.join("names/functions.tsv").is_file();
    if !ok {
        return None;
    }
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [run]\nlimit_ns = {}\n[os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\n\
         stall_ms = 100000\nfine_quantum_ns = 50\n[usb]\nhost = true\n\
         [io]\nperf = true\nperf_every_ms = 100\nmidi_log = true\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        (NOTE_MS + 200) * 1_000_000,
        images.join("blackfin/bin/os.ldr"),
        content,
        tools.join("names/functions.tsv"),
    );
    Some(BoardFile::parse(&text, &images).expect("board file"))
}

#[test]
#[ignore = "about 10 s in release; run with --ignored"]
fn a_scripted_usb_midi_note_sounds_and_perf_is_written() {
    let Some(file) = board_file() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr, blackfin/content and ../tools");
        return;
    };
    let events = devices::script::parse(&format!(
        "4200ms ctl 5 45875\n{NOTE_MS}ms usb midi 90 3c 64\n"
    ))
    .expect("script");
    let out = std::env::temp_dir().join(format!("os-usb-midi-script-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let (_, _, got) = run_file_with(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        &events,
        Some(&out),
        &mut SendAll,
    )
    .expect("run");
    let peak = |from_ms: u64, to_ms: u64| {
        got.peaks
            .iter()
            .filter(|(t, _)| (from_ms * 1_000_000..to_ms * 1_000_000).contains(t))
            .map(|&(_, p)| p)
            .max()
            .unwrap_or(0)
    };
    let (before, during) = (peak(NOTE_MS - 200, NOTE_MS), peak(NOTE_MS, NOTE_MS + 200));
    eprintln!("peak before {before:#010x}, during {during:#010x}");
    assert!(
        during > before.saturating_mul(4).max(0x10000),
        "the note does not sound: peak {during:#x} after it, {before:#x} before"
    );
    let inputs = std::fs::read_to_string(out.join("inputs.txt")).expect("inputs.txt");
    assert!(inputs.contains("usb midi 903c64"), "{inputs}");
    let perf = std::fs::read_to_string(out.join("perf.txt")).expect("perf.txt");
    let rows: Vec<Vec<f64>> = perf
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split('\t').map(|x| x.parse().expect("number")).collect())
        .collect();
    assert_eq!(rows.len() as u64, (NOTE_MS + 200) / 100, "{perf}");
    for r in &rows {
        assert_eq!(r.len(), 7, "{perf}");
        assert!(
            r[1] > 0.0 && r[1] <= 100.0 && r[2] > 0.0 && r[2] <= 100.0,
            "{perf}"
        );
        assert!(r[3] > 0.0 && r[4] > 0.0, "{perf}");
    }
    assert!(perf.contains("# all\t"), "{perf}");
    assert!(out.join("midi.log").is_file());
    let _ = std::fs::remove_dir_all(&out);
}
