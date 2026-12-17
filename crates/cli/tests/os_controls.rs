//! The continuous controls and live recording act on the sound.
//!
//! Both tests restore the factory-content board at 3.6 s, select S5 (PSoC key 0x12, a sustained
//! synth: middle C held gives a steady 262 Hz tone, observed) and measure the left DAC slot in
//! 100 ms windows: RMS and the zero-crossing frequency.
//!
//! - `volume_and_bend_act_on_a_held_note`: `0x45` index 7 bends up, 6 bends down (psoc_poll
//!   0x8d5b0916 keeps the pair and hands the larger, less a calibration, to the sequencer),
//!   index 5 is the volume (psoc_poll 0x8d5b0994 squares it; 0 is silence). observed.
//! - `rec_held_with_play_records_notes_that_play_back`: REC held while PLAY is pressed starts
//!   recording at the first note; C4, C4, E4 half a second apart come back at 262, 262 and
//!   330 Hz when the pattern plays again. observed.
//!
//! Needs `$OPXY_IMAGES` like `os_seq`; reports itself SKIPPED otherwise. `OS_CTL_SNAP=FILE`
//! reads the 3.6 s snapshot from `FILE` (the same board as `emu-xy run os-content.toml
//! --snapshot-at 3600`, so `M4_IO_SNAP`'s file serves), or writes it there when missing.

use board::os::{board_from_file, End, Observers, OsBoard};
use board::os_io::DEFAULT_AUDIO_SLOTS;
use board::BoardFile;
use cli::run::build_core;
use devices::script::Input;
use std::path::PathBuf;

// Wall time: about 40 s each with OS_CTL_SNAP present (release, M-series Mac).
const SNAP_NS: u64 = 3_600_000_000;
const MS: u64 = 1_000_000;
const KEY_S5: u8 = 0x12;
const KEY_C4: u8 = 0x21;
const KEY_E4: u8 = 0x25;
const KEY_REC: u8 = 0x32;
const KEY_PLAY: u8 = 0x33;
const KEY_STOP: u8 = 0x34;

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

fn run_to(b: &mut OsBoard, t: u64) {
    let end = b.run(t, 100_000_000_000, |_| false);
    assert_eq!(end, End::Limit, "ran to {t} ns\n{}", b.report());
}

/// The board restored at `SNAP_NS`, or `None` (SKIPPED) without the images.
fn board() -> Option<OsBoard> {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr, blackfin/content and ../tools");
        return None;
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
    let snap = std::env::var_os("OS_CTL_SNAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("os-ctl-3600.snap"));
    let mut b = new_board();
    if b.restore_file(&snap).is_err() {
        b = new_board();
        run_to(&mut b, SNAP_NS);
        b.snapshot_file(&snap).expect("write the snapshot");
        eprintln!("wrote {}", snap.display());
    }
    Some(b)
}

fn key(b: &mut OsBoard, down_ms: u64, up_ms: u64, index: u8) {
    b.send(down_ms * MS, Input::Key { index, down: true });
    b.send(up_ms * MS, Input::Key { index, down: false });
}

fn ctl(b: &mut OsBoard, ms: u64, index: u8, value: u16) {
    b.send(ms * MS, Input::Ctl { index, value });
}

/// Runs to `end_ms` and returns the left slot from the snapshot time on, with its rate.
fn left(b: &mut OsBoard, end_ms: u64) -> (Vec<i32>, u32) {
    let io = b.io();
    io.take_audio();
    let mut out = Vec::new();
    let mut t = SNAP_NS;
    while t < end_ms * MS {
        t += 100 * MS;
        run_to(b, t);
        let a = io.take_audio();
        out.extend(
            a.words
                .chunks(a.slots.max(1))
                .map(|f| f[DEFAULT_AUDIO_SLOTS.0] as i32),
        );
    }
    (out, io.sample_rate())
}

/// RMS and zero-crossing frequency of the window [from_ms, from_ms + 100 ms).
fn window(s: &[i32], rate: u32, from_ms: u64) -> (f64, f64) {
    let a = ((from_ms * MS - SNAP_NS) as f64 * f64::from(rate) / 1e9) as usize;
    let n = rate as usize / 10;
    let w = &s[a..a + n];
    let rms = (w.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / n as f64).sqrt();
    let zc = w.windows(2).filter(|p| (p[0] >= 0) != (p[1] >= 0)).count();
    (rms, zc as f64 * f64::from(rate) / (2.0 * n as f64))
}

#[test]
#[ignore = "about 40 s of wall time; run with --ignored"]
fn volume_and_bend_act_on_a_held_note() {
    let Some(mut b) = board() else { return };
    key(&mut b, 3800, 3860, KEY_S5);
    key(&mut b, 4050, 5600, KEY_C4);
    ctl(&mut b, 4300, 7, 0x1000); // bend up
    ctl(&mut b, 4500, 7, 0);
    ctl(&mut b, 4600, 6, 0x1000); // bend down
    ctl(&mut b, 4800, 6, 0);
    ctl(&mut b, 4900, 5, 0x3000); // volume (0x3000/0x8000)^2 = 0.14
    ctl(&mut b, 5100, 5, 0);
    let (s, rate) = left(&mut b, 5400);
    let w: Vec<(f64, f64)> = [4200, 4400, 4700, 5000, 5200]
        .iter()
        .map(|&t| window(&s, rate, t))
        .collect();
    eprintln!("(rms, Hz) at 4.2 (plain), 4.4 (up), 4.7 (down), 5.0 (0x3000), 5.2 (0): {w:.1?}");
    let (r0, f0) = w[0];
    assert!(
        r0 > 1e7 && (f0 - 262.0).abs() < 8.0,
        "S5 C4 not a steady 262 Hz: {w:?}"
    );
    assert!(w[1].1 > f0 * 1.07, "index 7 does not bend up: {w:?}");
    assert!(w[2].1 < f0 * 0.93, "index 6 does not bend down: {w:?}");
    assert!(
        w[3].0 < r0 * 0.3 && w[3].0 > 0.0,
        "index 5 = 0x3000 not quieter: {w:?}"
    );
    assert_eq!(w[4].0, 0.0, "index 5 = 0 is not silence: {w:?}");
}

#[test]
#[ignore = "about 40 s of wall time; run with --ignored"]
fn rec_held_with_play_records_notes_that_play_back() {
    let Some(mut b) = board() else { return };
    key(&mut b, 3800, 3860, KEY_S5);
    key(&mut b, 3950, 4150, KEY_REC);
    key(&mut b, 4050, 4100, KEY_PLAY);
    key(&mut b, 4400, 4500, KEY_C4);
    key(&mut b, 4900, 5000, KEY_C4);
    key(&mut b, 5400, 5500, KEY_E4);
    key(&mut b, 6200, 6260, KEY_STOP);
    key(&mut b, 6600, 6660, KEY_PLAY);
    let (s, rate) = left(&mut b, 8200);
    // late in each played-back note, after the kick on the same beat has died away
    let w: Vec<(f64, f64)> = [7000, 7500, 8000]
        .iter()
        .map(|&t| window(&s, rate, t))
        .collect();
    eprintln!("(rms, Hz) at 7.0, 7.5, 8.0 s: {w:.1?}");
    for (&(rms, hz), want) in w.iter().zip([262.0, 262.0, 330.0]) {
        assert!(
            rms > 1e7 && (hz - want).abs() < 12.0,
            "playback does not repeat C4 C4 E4: {w:?}"
        );
    }
}
