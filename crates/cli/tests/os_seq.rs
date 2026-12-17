//! The sequencer plays the factory project at the tempo the OS shows.
//!
//! From the board at `SNAP_NS` (factory content, the S1 sample page up), TEMPO (key 0x01) opens
//! the tempo page, which reads 120 (observed), and PLAY (0x33)
//! starts the sequencer. The factory project plays a kick on every beat (observed). The test
//! asserts that the DAC is not silent, that the tempo page animates while playing (its
//! metronome swings, observed), and that the kicks are one beat at 120 BPM (500 ms) apart.
//!
//! The tempo check is the oracle: before the codec frame rate was 44.1 kHz the kicks came
//! every 459.5 ms (130.6 BPM), 48000/44100 too fast, because the OS counts tempo in audio
//! blocks of 64 frames at 44.1 kHz (`audio_callback_bfs` 0x8c0c7b04, `devices::sport`).
//!
//! `OS_SEQ_SNAP=FILE` reads the snapshot from `FILE`, or writes it there when it is missing or
//! refused (the same board as `emu-xy run os-content.toml --snapshot-at 3600`).

use board::os::{board_from_file, End, Observers, OsBoard};
use board::os_io::DEFAULT_AUDIO_SLOTS;
use board::BoardFile;
use cli::run::build_core;
use devices::script::Input;
use std::path::PathBuf;

// Wall time (release, M-series Mac): about 35 s with OS_SEQ_SNAP present, about 30 s more to
// write it.
const SNAP_NS: u64 = 3_600_000_000;
const TEMPO_NS: u64 = 3_750_000_000;
const PLAY_NS: u64 = 3_900_000_000;
const HOLD_NS: u64 = 50_000_000;
/// Two bars at 120 BPM after PLAY.
const END_NS: u64 = PLAY_NS + 4_000_000_000;
const KEY_TEMPO: u8 = 0x01;
const KEY_PLAY: u8 = 0x33;
/// One beat at the 120 BPM the tempo page shows.
const BEAT_NS: f64 = 500e6;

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

fn key(b: &mut OsBoard, t: u64, index: u8) {
    b.send(t, Input::Key { index, down: true });
    b.send(t + HOLD_NS, Input::Key { index, down: false });
}

fn screen_hash(b: &OsBoard) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.io().screen().map(|s| s.rgb).hash(&mut h);
    h.finish()
}

/// Onset times (s from the first frame): a 5 ms window whose peak is above `floor` and more
/// than four times the decaying peak of the windows before it, at least 50 ms after the last.
fn onsets(mono: &[u32], rate: u32, floor: u32) -> Vec<f64> {
    let w = (rate / 200) as usize;
    let mut prev = 0f64;
    let mut out = Vec::new();
    for (k, win) in mono.chunks(w).enumerate() {
        let m = f64::from(*win.iter().max().unwrap_or(&0));
        let t = (k * w) as f64 / f64::from(rate);
        // one onset per hit: none within 50 ms of the last
        if m > f64::from(floor) && m > 4.0 * prev && out.last().is_none_or(|&l| t - l > 0.05) {
            out.push(t);
        }
        prev = m.max(prev * 0.9);
    }
    out
}

#[test]
#[ignore = "a minute or more of wall time; run with --ignored"]
fn sequencer_plays_the_factory_project_at_the_shown_tempo() {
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
    let snap = std::env::var_os("OS_SEQ_SNAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("os-seq-3600.snap"));
    let mut b = new_board();
    if b.restore_file(&snap).is_err() {
        b = new_board();
        run_to(&mut b, SNAP_NS);
        b.snapshot_file(&snap).expect("write the snapshot");
        eprintln!("wrote {} after {:?}", snap.display(), t0.elapsed());
    }
    let io = b.io();
    key(&mut b, TEMPO_NS, KEY_TEMPO);
    key(&mut b, PLAY_NS, KEY_PLAY);
    run_to(&mut b, PLAY_NS - 10_000_000);
    io.take_audio();
    // the screen every 100 ms while playing
    let mut screens = std::collections::BTreeSet::new();
    let mut words = Vec::new();
    let mut slots = 0;
    let mut t = PLAY_NS;
    while t < END_NS {
        t += 100_000_000;
        run_to(&mut b, t);
        screens.insert(screen_hash(&b));
        let a = io.take_audio();
        slots = a.slots;
        words.extend(a.words);
    }
    let rate = io.sample_rate();
    let (l, r) = DEFAULT_AUDIO_SLOTS;
    let mono: Vec<u32> = words
        .chunks(slots.max(1))
        .map(|f| {
            (f[l] as i32)
                .unsigned_abs()
                .max((f[r] as i32).unsigned_abs())
        })
        .collect();
    let peak = mono.iter().copied().max().unwrap_or(0);
    let on = onsets(&mono, rate, peak / 8);
    let gaps: Vec<f64> = on.windows(2).map(|p| (p[1] - p[0]) * 1e3).collect();
    eprintln!(
        "{} frames at {rate} Hz, peak {peak:#010x}, {} screens, onsets {on:.3?}, gaps ms {gaps:.1?}, {:?}",
        mono.len(),
        screens.len(),
        t0.elapsed()
    );
    assert!(peak > 0, "the sequencer is silent");
    assert!(
        screens.len() > 3,
        "the tempo page does not animate while playing ({} screens)",
        screens.len()
    );
    assert!(on.len() >= 6, "too few beats: {on:?}");
    let mut sorted = gaps.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    assert!(
        (median * 1e6 - BEAT_NS).abs() < BEAT_NS * 0.01,
        "beat {median:.1} ms, not 500 ms (120 BPM shown): gaps {gaps:.1?}"
    );
}
