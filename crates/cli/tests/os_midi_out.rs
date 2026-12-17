//! MIDI out over USB (bulk IN 0x87): what gates it, and that the path works once it is open.
//!
//! observed (firmware): a note goes to MIDI out only when the track's MIDI channel, the signed
//! byte at `[0x8409d2c8] + 0x58 + track` (project data, written by data.cpp's setter
//! 0x8d587c48 from the settings page's channel list at 0x8c099cd0), is 0..15. The sequencer
//! (0x8d593a70) reads it through the routine at 0x8d59366c and calls the note sender 0x8d57929c
//! only when it is >= 0. The factory content's project has -1 ("off") on every track, so a key
//! sends nothing. The global flags byte 0x84ec3b0c (bits 0/1 clock in/out, 2/3 notes, 4/5
//! other; setters at 0x8d574a9c, 0x8d574a6c and 0x8d574a3c from the
//! `midi_clock`/`midi_notes`/`midi_other` settings) already allows notes out with the defaults (3);
//! `midi_clock` 1 leaves clock out off.
//!
//! The menu route to the channel setting is not scripted yet: the test writes the byte the way
//! the setter at 0x8d587c48 does (without its dirty flags), so it checks the OS's send path and the
//! USB model, not the settings UI. Run with `--ignored`; `OS_MIDI_SNAP=FILE` keeps the 3.6 s
//! snapshot of this board (written when missing).
use board::os::{board_from_file, End, Observers, OsBoard, MASTER};
use board::BoardFile;
use cli::run::build_core;
use cpu_api::{Bus, Width};
use devices::script::Input;
use std::path::PathBuf;

const SNAP_NS: u64 = 3_600_000_000;
const KEY_C4: u8 = 0x21;
const KEY_PLAY: u8 = 0x33;
/// The pointer to the project data (data.cpp; the routine at 0x8d5827b0 returns it).
const PROJECT_PTR: u32 = 0x8409d2c8;
/// The per-track MIDI channel bytes in the project data.
const CHANNELS: u32 = 0x58;
/// midi.cpp's global send/receive flags.
const MIDI_FLAGS: u32 = 0x84ec3b0c;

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
    // the content board of `os_usb::usb_midi_both_ways`: the host plugged at 3.7 s
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\nstall_ms = 100000\n\
         fine_quantum_ns = 50\n[usb]\nhost = true\nplug_ms = 3700\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        content,
        tools.join("names/functions.tsv"),
    );
    Some(BoardFile::parse(&text, &images).expect("board file"))
}

fn rd(b: &mut OsBoard, a: u32, w: Width) -> u32 {
    b.machine()
        .with_bus(MASTER, |bus| bus.read(a, w).expect("read") as u32)
}

fn wr(b: &mut OsBoard, a: u32, v: u8) {
    b.machine().with_bus(MASTER, |bus| {
        bus.write(a, Width::B1, v as u64).expect("write")
    });
}

fn run_to(b: &mut OsBoard, t: u64) {
    let end = b.run(t, 100_000_000_000, |_| false);
    assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
}

fn packets(b: &OsBoard) -> Vec<[u8; 4]> {
    board::os_usb::midi_receive(b).iter().map(|p| p.0).collect()
}

fn tap(b: &mut OsBoard, key: u8, at_ns: u64, hold_ns: u64) {
    b.send(
        at_ns,
        Input::Key {
            index: key,
            down: true,
        },
    );
    b.send(
        at_ns + hold_ns,
        Input::Key {
            index: key,
            down: false,
        },
    );
}

#[test]
#[ignore = "about a minute: the content board with a USB host, 3.6 s to 7 s"]
fn notes_go_out_on_usb_once_the_track_has_a_midi_channel() {
    let Some(file) = board_file() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    let t0 = std::time::Instant::now();
    let mut b = board_from_file(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::REPORT,
    )
    .expect("board");
    let snap = std::env::var_os("OS_MIDI_SNAP").map(PathBuf::from);
    match &snap {
        Some(p) if p.is_file() => {
            b.restore_file(p).expect("restore the snapshot");
        }
        _ => {
            run_to(&mut b, SNAP_NS);
            if let Some(p) = &snap {
                b.snapshot_file(p).expect("write the snapshot");
            }
        }
    }
    run_to(&mut b, 4_900_000_000);
    let project = rd(&mut b, PROJECT_PTR, Width::B4);
    let ch0 = rd(&mut b, project + CHANNELS, Width::B1);
    let flags = rd(&mut b, MIDI_FLAGS, Width::B1);
    assert_eq!(
        ch0, 0xff,
        "track 1's MIDI channel in the factory project is off (-1)"
    );
    assert_eq!(
        flags & 0b1100,
        0b1100,
        "notes in and out allowed: {flags:#x}"
    );
    assert_eq!(
        flags & 0b10,
        0,
        "clock out off with midi_clock 1: {flags:#x}"
    );
    packets(&b);

    // default settings: a key sends nothing
    tap(&mut b, KEY_C4, 5_000_000_000, 200_000_000);
    run_to(&mut b, 5_400_000_000);
    let off = packets(&b);
    assert!(off.is_empty(), "IN with the channel off: {off:02x?}");

    // track 1 on MIDI channel 6 (byte 5): note on and off, cable 0, CIN 9 and 8
    // (USB-MIDI 1.0 Table 4-1), C4 = 60, velocity 127 from the key
    wr(&mut b, project + CHANNELS, 5);
    tap(&mut b, KEY_C4, 5_500_000_000, 200_000_000);
    run_to(&mut b, 5_900_000_000);
    let on = packets(&b);
    assert_eq!(
        on,
        vec![[0x09, 0x95, 0x3c, 0x7f], [0x08, 0x85, 0x3c, 0x00]],
        "IN with the channel set"
    );

    // clock out: midi_clock's send bit, then PLAY for a second
    wr(&mut b, MIDI_FLAGS, (flags | 0b10) as u8);
    tap(&mut b, KEY_PLAY, 6_000_000_000, 50_000_000);
    run_to(&mut b, 7_000_000_000);
    let clock = packets(&b);
    let count = |s: u8| clock.iter().filter(|p| p[0] == 0x0f && p[1] == s).count();
    eprintln!(
        "{:?}: clock run {} packets, FA {} F8 {} FC {}; others {:02x?}",
        t0.elapsed(),
        clock.len(),
        count(0xfa),
        count(0xf8),
        count(0xfc),
        clock
            .iter()
            .filter(|p| p[0] != 0x0f)
            .take(12)
            .collect::<Vec<_>>()
    );
    // observed: the timing clock (F8, CIN 0xF single byte) runs from the moment its send bit
    // is set at 5.9 s, before PLAY; start (FA) comes at PLAY. MIDI 1.0 System Real Time: 24
    // clocks per beat, so 48 in the second after PLAY at the 120 BPM tempo page
    let start = clock.iter().position(|p| *p == [0x0f, 0xfa, 0, 0]);
    let start = start.unwrap_or_else(|| panic!("no FA: {clock:02x?}"));
    assert_eq!(count(0xfa), 1);
    assert_eq!(count(0xf8) + 1, clock.len(), "only FA and F8: {clock:02x?}");
    assert_eq!(clock.len() - start - 1, 48, "F8 in the second after PLAY");
    assert!(start > 0, "F8 before PLAY: {start}");
}
