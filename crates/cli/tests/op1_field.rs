//! The OP-1 Field (`docs/board.md`, "The OP-1 Field"): its own bootloader starts its OS on the
//! one core with the factory content, the unit plays a note, its light follows the sound, and a
//! run continued from a snapshot ends as the run that wrote it.
//!
//! Needs `$OP1F_IMAGES`, a directory with `blackfin/bin/{bootloader,os}.ldr` and
//! `blackfin/content/` of an OP-1 Field firmware; reports itself SKIPPED otherwise.

use board::os::{board_from_file, End, Observers, OsBoard, MASTER};
use board::os_io::DEFAULT_AUDIO_SLOTS;
use board::BoardFile;
use cli::run::build_core;
use devices::script::Input;
use std::path::PathBuf;

/// The OS has set up the storage and shows its main screen.
const SNAP_NS: u64 = 6_000_000_000;
const SYNTH_NS: u64 = 6_100_000_000;
const NOTE_NS: u64 = 6_600_000_000;
const END_NS: u64 = 7_200_000_000;
/// The synthesizer mode's key, and C4 (observed: the pages they open and the notes they play).
const KEY_SYNTH: u8 = 0x02;
const KEY_C4: u8 = 0x1c;

fn run_to(b: &mut OsBoard, t: u64) {
    let end = b.run(t, 100_000_000_000, |_| false);
    assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
}

/// The largest sample of what was played since the last call.
fn peak(b: &OsBoard) -> u32 {
    let a = b.io().take_audio();
    let (l, r) = DEFAULT_AUDIO_SLOTS;
    a.words
        .chunks(a.slots.max(1))
        .map(|f| {
            (f[l] as i32)
                .unsigned_abs()
                .max((f[r] as i32).unsigned_abs())
        })
        .max()
        .unwrap_or(0)
}

/// The synthesizer's page, then C4 held to the end.
fn play(b: &mut OsBoard) {
    let key = |b: &mut OsBoard, t, index, down| b.send(t, Input::Key { index, down });
    key(b, SYNTH_NS, KEY_SYNTH, true);
    key(b, SYNTH_NS + 50_000_000, KEY_SYNTH, false);
    key(b, NOTE_NS, KEY_C4, true);
    peak(b);
    run_to(b, NOTE_NS);
    let before = peak(b);
    run_to(b, END_NS);
    let after = peak(b);
    assert!(after > 1 << 20, "the note is silent: {after:#x}");
    assert!(before < after / 16, "sound before the note: {before:#x}");
}

#[test]
fn the_op1_field_boots_and_plays_and_a_snapshot_continues() {
    let Some(images) = std::env::var_os("OP1F_IMAGES")
        .map(PathBuf::from)
        .filter(|p| {
            p.join("blackfin/bin/bootloader.ldr").is_file()
                && p.join("blackfin/bin/os.ldr").is_file()
                && p.join("blackfin/content").is_dir()
        })
    else {
        eprintln!("SKIPPED: needs OP1F_IMAGES with blackfin/bin/{{bootloader,os}}.ldr and blackfin/content");
        return;
    };
    let text = format!(
        "[board]\ndevice = \"op-1-field\"\n[images]\nbootloader = {:?}\n\
         [cpu]\ntier = \"translator\"\n[os]\nos = {:?}\ncontent = {:?}\nstall_ms = 100000\n",
        images.join("blackfin/bin/bootloader.ldr"),
        images.join("blackfin/bin/os.ldr"),
        images.join("blackfin/content"),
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
    let mut a = new_board();
    assert_eq!(a.model(), images::Model::Op1Field);
    assert_eq!(a.cores(), [MASTER]);
    run_to(&mut a, SNAP_NS);
    let screen = a.io().screen().expect("the display is on");
    assert!(screen.rgb.iter().any(|&p| p != screen.rgb[0]), "blank");
    let snap = a.snapshot_bytes();
    play(&mut a);
    // the LED bar lit from the first without a gap, and the status LED's color
    let leds = a.io().leds();
    let lit = leds[..14].iter().take_while(|&&l| l != 0).count();
    assert!(lit > 0, "{:?}", &leds[..17]);
    assert!(leds[lit..14].iter().all(|&l| l == 0), "{:?}", &leds[..17]);
    assert!(leds[14..17].iter().any(|&c| c != 0), "{:?}", &leds[..17]);
    assert_ne!(a.io().screen().map(|s| s.rgb), Some(screen.rgb));
    // the audio runs at its real rate: a unit counts 689 blocks of 64 frames a second, both ways
    let report = a.report().to_string();
    for ch in ["dma2 done:", "dma3 done:"] {
        let hz: f64 = report
            .lines()
            .find(|l| l.trim_start().starts_with(ch))
            .and_then(|l| l.rsplit(", ").next()?.strip_suffix(" Hz")?.parse().ok())
            .unwrap_or_else(|| panic!("no rate for {ch}\n{report}"));
        assert!((hz - 44_100.0 / 64.0).abs() < 1.0, "{ch} {hz} Hz");
    }

    let mut b = new_board();
    b.restore(&mut &snap[..]).expect("restore");
    play(&mut b);
    assert!(
        a.state_bytes() == b.state_bytes(),
        "the continued run ends as the first: {:?}",
        board::os_snap::diff(&a, &b)
    );
}
