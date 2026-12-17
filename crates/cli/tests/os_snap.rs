//! Snapshots and record/replay on the content-less OS board (`board::os_snap`).
//!
//! (a) Determinism: run to T1, snapshot, continue to T2 (state A); build a fresh board,
//! restore the snapshot, continue to T2 (state B); A and B must be the same board state byte
//! for byte (`os_snap::diff` names what differs), on both cpu-bf tiers.
//! (b) Record/replay: a session with inputs sent between runs, replayed fresh and from its
//! mid-run snapshot, ends in the recording's state.
//!
//! (c) The turn-end rule (`Budget::overrun`, perf-os10): where a core turn ends depends on
//! the executed instructions only, so a board run continuously, from snapshots restored at
//! several times (a cold translation cache each time), with other tiering thresholds, and on
//! the interpreter, ends in the same state.
//!
//! Needs `$OPXY_IMAGES` as `m2_os.rs` does; reports itself SKIPPED otherwise. The times are
//! `OS_SNAP_T1_MS`/`OS_SNAP_T2_MS` (defaults below); run in release.

use board::os::{board_from_file, Observers, OsBoard};
use board::os_snap::{self, audio_hash, Digest, Player, Recorder, FNV0};
use board::{BoardFile, Tier};
use cli::run::{build_core, instructions};
use cpu_api::Cpu;
use cpu_bf::translate::Translator;
use devices::script::Input;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn board_file(images: &Path, tools: &Path, tier: &str) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = {tier:?}\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

fn ms(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
        * 1_000_000
}

const T1_MS: u64 = 40;
const T2_MS: u64 = 60;

fn fresh(file: &BoardFile) -> OsBoard {
    board_from_file(
        file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::REPORT,
    )
    .expect("board")
}

/// Run to `t`, folding the audio tap into `audio`.
fn run_to(b: &mut OsBoard, t: u64, audio: &mut u64) {
    let end = b.run(t, u64::MAX, |_| false);
    assert_eq!(end, board::os::End::Limit, "the board ran to {t}");
    *audio = audio_hash(*audio, &b.io().take_audio().words);
}

fn digest(b: &OsBoard, audio: u64) -> Digest {
    Digest::of(b, &instructions, audio)
}

fn determinism(tier: &str) {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools, tier);
    assert_eq!(file.cpu.tier, Tier::parse(tier).unwrap());
    let (t1, t2) = (ms("OS_SNAP_T1_MS", T1_MS), ms("OS_SNAP_T2_MS", T2_MS));
    let t0 = Instant::now();
    let mut a = fresh(&file);
    let mut audio = FNV0;
    run_to(&mut a, t1, &mut audio);
    let snap = a.snapshot_bytes();
    let at = a.machine().now_ns();
    let window = a.fine_window_until() > at;
    let to_t1 = t0.elapsed();
    let built = Instant::now();
    let mut b = fresh(&file);
    let build = built.elapsed();
    let restored = Instant::now();
    let h = b.restore(&mut snap.as_slice()).expect("restore");
    let restore = restored.elapsed();
    assert_eq!(h.now_ns, at);
    let d = os_snap::diff(&a, &b);
    assert!(
        d.is_empty(),
        "{tier}: restored B differs from A at T1 in {d:?}"
    );
    let again = b.snapshot_bytes();
    let first = again.iter().zip(&snap).position(|(x, y)| x != y);
    assert!(
        again == snap,
        "{tier}: restore then snapshot is not the identity: lengths {} vs {}, first difference at {first:?}",
        again.len(),
        snap.len()
    );
    let state_t1 = b.state_bytes();
    let mut audio_a = FNV0;
    run_to(&mut a, t2, &mut audio_a);
    let to_t2 = t0.elapsed();
    let resumed = Instant::now();
    let mut audio_b = FNV0;
    run_to(&mut b, t2, &mut audio_b);
    eprintln!(
        "{tier}: snapshot at {at} ns ({} bytes, fine window open: {window}), to T1 {to_t1:?}, \
         to T2 {to_t2:?}, build {build:?}, restore {restore:?}, B T1 to T2 {:?}",
        snap.len(),
        resumed.elapsed()
    );
    let d = os_snap::diff(&a, &b);
    assert!(d.is_empty(), "{tier}: A and B differ in {d:?}");
    let (da, db) = (digest(&a, audio_a), digest(&b, audio_b));
    eprintln!("{}", da.to_text());
    assert_eq!(da, db, "{tier}: digests");
    assert!(a.state_bytes() == b.state_bytes(), "{tier}: state at T2");
    // The digest hashes as it serialises (`bus::fnv::FnvWriter`, zero-run fast path): the
    // values of the bytewise FNV-1a over the serialised bytes.
    let state = a.state_bytes();
    assert_eq!(
        da.board,
        bus::fnv::fnv64_bytewise(FNV0, &state),
        "{tier}: state hash"
    );
    for (k, core) in [board::os::MASTER, board::os::SLAVE]
        .into_iter()
        .enumerate()
    {
        let mut v = Vec::new();
        a.machine().bus(core).snapshot(&mut v).expect("vec");
        assert_eq!(
            da.bus[k],
            bus::fnv::fnv64_bytewise(FNV0, &v),
            "{tier}: bus {k} hash"
        );
    }
    assert!(state_t1 != b.state_bytes(), "{tier}: the board moved");
}

#[test]
fn a_restored_snapshot_continues_bit_identically_on_the_translator() {
    determinism("translator");
}

#[test]
fn a_restored_snapshot_continues_bit_identically_on_the_interpreter() {
    determinism("interp");
}

/// Run `b` to `end`, stopping at `due()` and calling `at_stop` at every stop (and first).
fn drive(
    b: &mut OsBoard,
    end: u64,
    audio: &mut u64,
    mut due: impl FnMut() -> Option<u64>,
    mut at_stop: impl FnMut(&mut OsBoard),
) {
    loop {
        at_stop(b);
        let now = b.machine().now_ns();
        if now >= end {
            return;
        }
        let next = due().map_or(end, |d| d.min(end)).max(now + 1);
        run_to(b, next, audio);
    }
}

#[test]
fn a_recorded_session_replays_to_the_same_state_fresh_and_from_its_snapshot() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools, "translator");
    let m = 1_000_000;
    // (send at, queued for, input): sent between runs, as a front end does
    let plan = [
        (
            10 * m,
            12 * m,
            Input::Key {
                index: 5,
                down: true,
            },
        ),
        (
            20 * m,
            25 * m,
            Input::Key {
                index: 5,
                down: false,
            },
        ),
        (32 * m, 35 * m, Input::BleConnect { port: 0 }),
        (
            32 * m,
            36 * m,
            Input::Ctl {
                index: 1,
                value: 300,
            },
        ),
    ];
    let (snap_at, end) = (30 * m, 45 * m);
    let dir = std::env::temp_dir().join(format!("os_snap_rec_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // record
    let mut a = fresh(&file);
    let rec = std::cell::RefCell::new(Recorder::new(&dir, vec![snap_at]).expect("recorder"));
    let next = std::cell::Cell::new(0usize);
    let mut audio_a = FNV0;
    drive(
        &mut a,
        end,
        &mut audio_a,
        || {
            let r = rec.borrow().due_ns();
            [plan.get(next.get()).map(|p| p.0), r]
                .into_iter()
                .flatten()
                .min()
        },
        |b| {
            let mut r = rec.borrow_mut();
            while let Some(p) = plan.get(next.get()).filter(|p| p.0 <= b.machine().now_ns()) {
                r.send(b, p.1, p.2.clone());
                next.set(next.get() + 1);
            }
            r.after_run(b).expect("snapshot");
        },
    );
    let rec = rec.into_inner();
    let want = digest(&a, audio_a);
    rec.finish(&want).expect("finish");
    assert_eq!(rec.rec.sends.len(), plan.len());
    assert_eq!(rec.written.len(), 1, "one snapshot");
    let applied = a.io().input_log();
    assert_eq!(
        applied.len(),
        plan.len(),
        "every input was applied: {applied:?}"
    );

    // replay fresh
    let mut b = fresh(&file);
    let player = std::cell::RefCell::new(Player::load(&dir, 0).expect("load"));
    let mut audio_b = FNV0;
    drive(
        &mut b,
        end,
        &mut audio_b,
        || player.borrow().due_ns(),
        |b| player.borrow_mut().feed(b).expect("feed"),
    );
    assert_eq!(player.borrow().remaining(), 0);
    let d = os_snap::diff(&a, &b);
    assert!(d.is_empty(), "fresh replay differs in {d:?}");
    assert_eq!(digest(&b, audio_b), want, "fresh replay digest");
    assert_eq!(
        b.io().input_log(),
        applied,
        "the same inputs applied at the same times"
    );
    assert!(a.state_bytes() == b.state_bytes());

    // replay from the snapshot
    let (t, path) = rec.written[0].clone();
    assert!(t >= snap_at);
    let mut c = fresh(&file);
    let h = c.restore_file(&path).expect("restore");
    assert_eq!(h.sent, 2, "the snapshot holds the first two inputs");
    let player = std::cell::RefCell::new(Player::load(&dir, h.sent).expect("load"));
    let mut audio_c = FNV0;
    drive(
        &mut c,
        end,
        &mut audio_c,
        || player.borrow().due_ns(),
        |b| player.borrow_mut().feed(b).expect("feed"),
    );
    let d = os_snap::diff(&a, &c);
    assert!(d.is_empty(), "replay from the snapshot differs in {d:?}");
    let got = digest(&c, audio_c);
    assert_eq!(
        Digest {
            audio: want.audio,
            ..got
        },
        want,
        "digest from the snapshot (audio from {t} ns on)"
    );
    assert!(a.state_bytes() == c.state_bytes());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `emu-xy run` with `--record`, `--snapshot-at`, `--replay` and `--restore` (`RunArgs`).
#[test]
fn the_cli_records_replays_and_rejects_a_changed_end_state() {
    use cli::run::{execute, summary, RunArgs};
    use devices::script::Event;
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let dir = std::env::temp_dir().join(format!("os_snap_cli_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let board = dir.join("board.toml");
    std::fs::write(
        &board,
        format!(
            "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
             [run]\nlimit_ns = 30000000\n[os]\nos = {:?}\nfunctions = {:?}\n",
            images.join("opxy_flash.bin"),
            tools.join("bootloader/functions.tsv"),
            images.join("blackfin/bin/os.ldr"),
            tools.join("names/functions.tsv"),
        ),
    )
    .unwrap();
    let script = dir.join("keys.txt");
    let events = [
        Event {
            at_ns: 12_000_000,
            input: Input::Key {
                index: 3,
                down: true,
            },
        },
        Event {
            at_ns: 22_000_000,
            input: Input::Key {
                index: 3,
                down: false,
            },
        },
    ];
    std::fs::write(&script, devices::script::format(&events)).unwrap();
    let rec = dir.join("rec");
    let at = dir.join("at25.bin");
    let run = |a: RunArgs| execute(&a).map(|o| summary(&o));
    let base = || RunArgs {
        board: board.clone(),
        out: Some(dir.join("out")),
        ..RunArgs::default()
    };
    let r = run(RunArgs {
        scenario: Some(script.clone()),
        record: Some(rec.clone()),
        snapshot_every_ns: Some(20_000_000),
        snapshot_at: vec![(25_000_000, at.clone())],
        ..base()
    })
    .expect("record");
    assert!(r.contains("recorded 2 inputs, 1 snapshots"), "{r}");
    assert!(at.is_file() && rec.join("end.txt").is_file());
    let snap = std::fs::read_dir(&rec)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "bin"))
        .expect("a snapshot in the record dir");

    let r = run(RunArgs {
        replay: Some(rec.clone()),
        ..base()
    })
    .expect("replay");
    assert!(r.contains("replay matches the recording (all)"), "{r}");
    let r = run(RunArgs {
        replay: Some(rec.clone()),
        restore: Some(snap),
        ..base()
    })
    .expect("replay from the snapshot");
    assert!(
        r.contains("replay matches the recording (all but audio)"),
        "{r}"
    );
    // the plain run restored from --snapshot-at's file skips the inputs it holds
    let r = run(RunArgs {
        scenario: Some(script.clone()),
        restore: Some(at),
        ..base()
    })
    .expect("restore");
    assert!(r.contains("2 inputs applied"), "{r}");

    let end = std::fs::read_to_string(rec.join("end.txt")).unwrap();
    let changed: String = end
        .lines()
        .map(|l| match l.strip_prefix("board ") {
            Some(h) => format!(
                "board {}\n",
                if h.starts_with('0') { "1" } else { "0" }.to_string() + &h[1..]
            ),
            None => format!("{l}\n"),
        })
        .collect();
    std::fs::write(rec.join("end.txt"), changed).unwrap();
    let e = run(RunArgs {
        replay: Some(rec.clone()),
        ..base()
    })
    .unwrap_err();
    assert!(e.contains("replay differs") && e.contains("board"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A translator compiling a block on its `tier_after`th dispatch and a budget-tail single on
/// the `single_after`th tail.
fn translator(tier_after: u32, single_after: u32) -> Box<dyn Cpu> {
    let mut t = Translator::new();
    t.set_tier_after(tier_after);
    t.set_single_after(single_after);
    Box::new(t)
}

/// Builds the master's and the slave's cores.
type Cores = dyn Fn() -> (Box<dyn Cpu>, Box<dyn Cpu>);

/// Run a board built by `cores` to each time in `stops`, restoring the previous board's
/// snapshot into a freshly built one at every stop after the first; the end digest and state.
fn run_restoring(file: &BoardFile, cores: &Cores, stops: &[u64]) -> (Digest, Vec<u8>) {
    let build = || {
        let (m, s) = cores();
        board_from_file(file, m, s, Observers::REPORT).expect("board")
    };
    let mut b = build();
    let mut audio = FNV0;
    for (k, &t) in stops.iter().enumerate() {
        if k > 0 {
            let snap = b.snapshot_bytes();
            b = build();
            b.restore(&mut snap.as_slice()).expect("restore");
        }
        run_to(&mut b, t, &mut audio);
    }
    (digest(&b, audio), b.state_bytes())
}

#[test]
fn turn_ends_do_not_depend_on_the_translation_cache() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools, "translator");
    let over = file
        .os
        .as_ref()
        .and_then(|o| o.overrun)
        .unwrap_or(board::os::DEFAULT_OVERRUN);
    assert!(over > 0, "the rule is on for the board");
    let t2 = ms("OS_SNAP_T2_MS", T2_MS);
    let default = || (build_core(Tier::Translator), build_core(Tier::Translator));
    let t0 = Instant::now();
    let (want, want_state) = run_restoring(&file, &default, &[t2]);
    eprintln!(
        "continuous, default tiers: {:?}\n{}",
        t0.elapsed(),
        want.to_text()
    );
    // restored at 4 times, every 7 ms apart, then on to T2: a cold cache at each
    let stops: Vec<u64> = (1..=4)
        .map(|k| k * t2 / 9 + k * 1_000_000)
        .chain([t2])
        .collect();
    let cases: [(&str, &Cores, &[u64]); 5] = [
        ("restored at 4 times", &default, &stops),
        (
            "compile at once",
            &|| (translator(1, 1), translator(1, 1)),
            &[t2],
        ),
        (
            "never compile",
            &|| {
                (
                    translator(u32::MAX, u32::MAX),
                    translator(u32::MAX, u32::MAX),
                )
            },
            &[t2],
        ),
        (
            "other thresholds, restored",
            &|| (translator(3, 7), translator(200, 2)),
            &stops[1..],
        ),
        (
            "interpreter",
            &|| (build_core(Tier::Interp), build_core(Tier::Interp)),
            &[t2],
        ),
    ];
    for (name, cores, stops) in cases {
        let t = Instant::now();
        let (got, state) = run_restoring(&file, cores, stops);
        eprintln!("{name}: {:?}", t.elapsed());
        assert_eq!(got, want, "{name}: digest\n{}", got.to_text());
        assert!(state == want_state, "{name}: state bytes");
    }
}

/// (d) Where a run stops does not move the schedule. From the content
/// snapshot `OS_STOPS_SNAP` (`emu-xy run os-content-4s.toml --snapshot-at 3600`), run A
/// continuously, logging every turn end and the fine window's end after it; run B to the same
/// end, stopping every 25 us for `OS_STOPS_MS` (default 2) from one step before the first
/// fine-window change, snapshotting and restoring into a freshly built board at each stop.
/// Every stop of B must be a turn end of A with A's window end there, and the two must end in
/// the same state. The two ways this once failed: a stop that clipped a turn is not a turn end
/// of A, and a mark left for the next quantum is lost by the restore.
#[test]
#[ignore = "seconds of guest time from a content snapshot; needs OS_STOPS_SNAP; release"]
fn stops_and_restores_do_not_move_the_schedule() {
    let (Some((images, tools)), Some(snap)) = (inputs(), std::env::var_os("OS_STOPS_SNAP")) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES (with blackfin/content) and OS_STOPS_SNAP");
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
    let snap = std::fs::read(&snap).expect("read OS_STOPS_SNAP");
    let restored = || {
        let mut b = fresh(&file);
        // a stale snapshot (another board hash) fails here rather than running from reset
        b.restore(&mut snap.as_slice())
            .expect("restore OS_STOPS_SNAP");
        b
    };
    let span = ms("OS_STOPS_MS", 2);
    let step = 25_000;
    // The stops start one step before the first fine-window change after the snapshot, found
    // by a separate unbroken run (`OS_STOPS_SEEK_MS`, default 50): with fine windows only while
    // a bridge transfer is in flight (m5-p6), the first one can come several ms after it.
    let mut p = restored();
    let t0 = p.machine().now_ns();
    let s0 = {
        p.log_windows();
        let mut audio_p = FNV0;
        run_to(&mut p, t0 + ms("OS_STOPS_SEEK_MS", 50), &mut audio_p);
        let change = p.window_log().windows(2).find(|w| w[1].1 != w[0].1);
        change.map_or(t0, |w| {
            (w[1].0 / step).saturating_sub(1).max(t0 / step + 1) * step
        })
    };
    drop(p);
    let end = s0 + span;
    let mut a = restored();
    a.log_windows();
    let mut audio_a = FNV0;
    run_to(&mut a, end, &mut audio_a);
    let log: std::collections::BTreeMap<u64, u64> = a.window_log().iter().copied().collect();
    let opened = a
        .window_log()
        .windows(2)
        .filter(|w| w[1].1 != w[0].1)
        .count();
    let fine = a.window_log().iter().filter(|&&(t, u)| t < u).count();
    let mut b = restored();
    let mut audio_b = FNV0;
    let (mut stops, mut off_turn, mut window_differs) = (0, 0, 0);
    let mut first_bad = None;
    let (mut t, mut stops_open) = (s0.max((t0 / step + 1) * step), 0);
    while b.machine().now_ns() < end {
        run_to(&mut b, t.min(end), &mut audio_b);
        stops += 1;
        let now = b.machine().now_ns();
        let fu = b.fine_window_until();
        stops_open += usize::from(fu > now);
        match log.get(&now) {
            None => off_turn += 1,
            Some(&u) if u != fu => window_differs += 1,
            Some(_) => {}
        }
        if first_bad.is_none() && log.get(&now) != Some(&fu) {
            first_bad = Some((
                now,
                fu,
                log.range(..=now).next_back().map(|(&t, &u)| (t, u)),
            ));
        }
        let s = b.snapshot_bytes();
        b = fresh(&file);
        b.restore(&mut s.as_slice()).expect("restore");
        t = (now / step + 1) * step;
    }
    let (da, db) = (digest(&a, audio_a), digest(&b, audio_b));
    eprintln!(
        "stops: from {t0} ns, stopping from {s0} ns for {span} ns, A {} turns ({fine} in a \
         window, {opened} window changes); B {stops} stops ({stops_open} with the window open), \
         {off_turn} not a turn end of A, {window_differs} with \
         another window end; first difference (B now, B window end, A's last turn end and \
         window end at or before it): {first_bad:?}; end {} / {} ns, digests equal: {}",
        log.len(),
        a.machine().now_ns(),
        b.machine().now_ns(),
        da == db
    );
    assert!(
        opened > 0,
        "no bridge activity in the span: the test proves nothing"
    );
    assert_eq!(
        (off_turn, window_differs),
        (0, 0),
        "stops moved the schedule"
    );
    let d = os_snap::diff(&a, &b);
    assert!(d.is_empty(), "A and B differ in {d:?}");
    assert_eq!(da, db, "digests");
}
