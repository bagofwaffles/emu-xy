//! USB0 on the OS board's master (`board::os_usb`, `docs/devices/usb.md`).
//!
//! Both tests run the factory-content board from reset past the master's `init usb` boot step
//! (about 2.89 s of guest time, a minute of wall time each), so they are `#[ignore]`d; run them
//! with `cargo test --release -p cli --test os_usb -- --ignored --test-threads 1`.
//!
//! - Detached (no `[usb]`): `init usb` completes and every USB0 register the OS touches is
//!   served by the controller model, none by the bus's backing store.
//! - With `[usb] host = true`: the cable goes in at the default plug time, before the OS's
//!   bring-up writes (3089-3094 ms), and the host reads all three configurations and sets the
//!   first. The test checks classes and the bridges; the ids the run prints are observed values.
//! - `usb_midi_both_ways`: the host is plugged at 3.7 s, after the bring-up; a USB note-on on
//!   bulk OUT is played (audio tap), and what the OS sends on bulk IN is recorded. Fast start:
//!   `OS_USB_SNAP=FILE` restores (or writes) this board's snapshot at 3.6 s.
//! - `usb_audio_both_ways`: as that with `[usb] audio = true`: the OS's output over iso IN
//!   0x85 against the audio tap during a USB note, then a sine over iso OUT 0x06 with the
//!   feedback endpoint read (docs/devices/usb.md, "Audio"). Its own snapshot:
//!   `OS_USB_AUDIO_SNAP=FILE`.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`, `blackfin/content`) and the
//! function-name tables beside it (`$OPXY_IMAGES/../tools`); reports itself SKIPPED
//! otherwise.

use board::os::{run_file_until, Observers, OsBoard, MASTER};
use board::BoardFile;
use cli::run::build_core;
use devices::usb::host::desc::Configuration;
use devices::usb::host::HostState;
use std::path::PathBuf;

fn board_file(usb: &str) -> Option<BoardFile> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let content = images.join("blackfin/content");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && content.is_dir()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    if !ok {
        return None;
    }
    // the content run's settings (`target/os-content.toml`): a long stall window, the fine
    // quantum at 50 ns
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\ncontent = {:?}\nfunctions = {:?}\nstall_ms = 100000\n\
         fine_quantum_ns = 50\n{usb}",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        content,
        tools.join("names/functions.tsv"),
    );
    Some(BoardFile::parse(&text, &images).expect("board file"))
}

fn run(file: &BoardFile, limit_ns: u64, step: &str) -> OsBoard {
    let t0 = std::time::Instant::now();
    let (end, b) = run_file_until(
        file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        limit_ns,
        |m| m[0].steps.iter().any(|(_, s)| s == step),
    )
    .expect("board");
    eprintln!("{end:?} after {:?}\n{}", t0.elapsed(), b.report());
    b
}

/// The master's audit rows inside USB0's window: (address, served_by).
fn usb_rows(b: &OsBoard) -> Vec<(u32, String)> {
    b.mmr_audit(MASTER)
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let a = u32::from_str_radix(f[0], 16).ok()?;
            let base = devices::usb::BASE;
            (base..base + devices::usb::LEN)
                .contains(&a)
                .then(|| (a, f[5].to_string()))
        })
        .collect()
}

#[test]
#[ignore = "a minute: the content board from reset to init_controllers"]
fn detached_usb0_init_is_served_by_the_controller() {
    let Some(file) = board_file("") else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    // `init_controllers` is the master's boot step after `init usb`
    let b = run(&file, 3_300_000_000, "init_controllers");
    let m = b.marks(MASTER);
    for s in ["init_usb", "init_controllers"] {
        assert!(m.steps.iter().any(|(_, n)| n == s), "master step {s}");
    }
    drop(m);
    let rows = usb_rows(&b);
    eprintln!("USB0 rows: {rows:x?}");
    // observed: the OS's bring-up writes POWER, the endpoint enables, IEN, INDEX, the indexed
    // max-packet registers, SOFT_RST and PHY_CTL (docs/devices/os_stubs.md)
    for a in [0x01, 0x06, 0x08, 0x0b, 0x0e, 0x7f, 0x394] {
        assert!(
            rows.iter().any(|(r, _)| *r == devices::usb::BASE + a),
            "the OS touched USB0 +{a:#x}"
        );
    }
    for (a, by) in &rows {
        assert_eq!(
            by, "usb",
            "{a:08x} served by the controller, not the backing store"
        );
    }
    assert!(b.usb.is_none(), "no host without [usb]");
}

#[test]
#[ignore = "a minute: the content board from reset through enumeration"]
fn the_host_enumerates_the_os_from_reset() {
    let Some(file) = board_file("[usb]\nhost = true\n") else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    // the plug is at 3 s; debounce 100 ms, reset recovery 10 ms, then the requests
    let b = run(&file, 3_400_000_000, "never");
    let h = b.usb.as_ref().expect("host");
    let info = h.info();
    eprintln!("{}", board::os_usb::describe(h));
    assert_eq!(
        info.state,
        HostState::Configured,
        "events: {:#?}",
        info.events
    );
    let d = info.device.expect("device descriptor");
    assert_eq!(d.max_packet0, 64, "a high-speed EP0");
    // observed (this run, docs/devices/usb.md "On the OS board"): three configurations; the
    // host takes the first, an audio function (AudioControl and two AudioStreaming interfaces,
    // class 01) with a MIDI streaming interface (01/03) that the MIDI bridge binds. No bridge
    // claims the audio interfaces.
    assert_eq!(d.num_configurations, 3);
    let c = Configuration::parse(&info.config_raw).expect("configuration");
    let classes: Vec<(u8, u8, u8)> = c
        .interfaces
        .iter()
        .filter(|i| i.alternate == 0)
        .map(|i| (i.number, i.class, i.subclass))
        .collect();
    assert_eq!(classes, [(0, 1, 1), (1, 1, 2), (2, 1, 2), (3, 1, 3)]);
    let bound: Vec<(&str, &[u8])> = info
        .bound
        .iter()
        .map(|(n, i)| (n.as_str(), i.as_slice()))
        .collect();
    assert_eq!(bound, [("usb-midi", &[3u8][..])]);
    assert_eq!(info.unclaimed, [(0, 1), (1, 1), (2, 1)]);
    // observed (docs/devices/usb.md "Configurations"): the host reads all three; they carry
    // the same four interfaces and differ in bConfigurationValue (1, 2, 3) and bMaxPower
    // (0xfa, 0x32, 0x01: 500, 100 and 2 mA, USB 2.0 Table 9-10).
    assert_eq!(info.configs_raw.len(), 3);
    let mut seen = Vec::new();
    for raw in &info.configs_raw {
        let c = Configuration::parse(raw).expect("configuration");
        let classes: Vec<(u8, u8, u8)> = c
            .interfaces
            .iter()
            .filter(|i| i.alternate == 0)
            .map(|i| (i.number, i.class, i.subclass))
            .collect();
        assert_eq!(classes, [(0, 1, 1), (1, 1, 2), (2, 1, 2), (3, 1, 3)]);
        seen.push((raw[5], raw[8]));
    }
    assert_eq!(seen, [(1, 0xfa), (2, 0x32), (3, 0x01)]);
    assert_eq!(
        info.configs_raw[0], info.config_raw,
        "configuration 1 is the chosen one"
    );
    for (a, by) in usb_rows(&b) {
        assert!(by.ends_with("usb"), "{a:08x} served by {by}");
    }
}

#[test]
#[ignore = "a minute: the content board from reset past the bring-up"]
fn configuration_two_is_set_and_binds_midi() {
    let Some(file) = board_file("[usb]\nhost = true\nconfig = 2\n") else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    let b = run(&file, 3_400_000_000, "never");
    let info = b.usb.as_ref().expect("host").info();
    assert_eq!(
        info.state,
        HostState::Configured,
        "events: {:#?}",
        info.events
    );
    // the second configuration (value 2, 100 mA) is the one set; MIDI is on interface 3 there too
    assert_eq!(info.config_raw, info.configs_raw[1]);
    assert_eq!((info.config_raw[5], info.config_raw[8]), (2, 0x32));
    assert!(
        info.events
            .iter()
            .any(|e| e.contains("chose configuration 2 (value 2)")),
        "{:#?}",
        info.events
    );
    let bound: Vec<(&str, &[u8])> = info
        .bound
        .iter()
        .map(|(n, i)| (n.as_str(), i.as_slice()))
        .collect();
    assert_eq!(bound, [("usb-midi", &[3u8][..])]);
}

/// The audio tap's peak over the default output slots (as `m4_io`).
fn peak(a: &board::os_io::Audio) -> u32 {
    let l = a.levels();
    let (s0, s1) = board::os_io::DEFAULT_AUDIO_SLOTS;
    [s0, s1]
        .iter()
        .filter_map(|&s| l.get(s))
        .map(|x| x.peak)
        .max()
        .unwrap_or(0)
}

/// MIDI packets as hex words, for the log.
fn words(p: &[devices::usb::host::midi::MidiPacket]) -> Vec<String> {
    p.iter()
        .map(|p| p.0.iter().map(|b| format!("{b:02x}")).collect())
        .collect()
}

/// The host is plugged after the snapshot time, so a snapshot of this board at `SNAP_NS`
/// (`OS_USB_SNAP=FILE`, written when missing) holds the host still detached.
const LATE_PLUG_MS: u64 = 3_700;
const SNAP_NS: u64 = 3_600_000_000;
/// As `m4_io`: the GUI and the sample loader are up by 5 s; the USB note first, then the key.
const NOTE_NS: u64 = 5_000_000_000;
const KEY_NS: u64 = 5_600_000_000;
const HOLD_NS: u64 = 300_000_000;
const KEY_C4: u8 = 0x21;

#[test]
#[ignore = "minutes: the content board to 6 s with a host plugged after bring-up"]
fn usb_midi_both_ways() {
    let usb = format!("[usb]\nhost = true\nplug_ms = {LATE_PLUG_MS}\n");
    let Some(file) = board_file(&usb) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    let t0 = std::time::Instant::now();
    let fresh = || {
        board::os::board_from_file(
            &file,
            build_core(file.cpu.tier),
            build_core(file.cpu.tier),
            Observers::REPORT,
        )
        .expect("board")
    };
    let mut b = fresh();
    let run_to = |b: &mut OsBoard, t: u64| {
        let end = b.run(t, 100_000_000_000, |_| false);
        assert_eq!(end, board::os::End::Limit, "ran to {t} ns\n{}", b.report());
    };
    let snap = std::env::var_os("OS_USB_SNAP").map(PathBuf::from);
    let restored = match &snap {
        Some(p) if p.is_file() => match b.restore_file(p) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("{}: {e}; running from reset", p.display());
                b = fresh();
                false
            }
        },
        _ => false,
    };
    if !restored {
        run_to(&mut b, SNAP_NS);
        if let Some(p) = &snap {
            b.snapshot_file(p).expect("write the snapshot");
            eprintln!("wrote {}", p.display());
        }
    }
    let io = b.io();
    run_to(&mut b, NOTE_NS - HOLD_NS);
    let h = b.usb.as_ref().expect("host");
    eprintln!("{:?}\n{}", t0.elapsed(), board::os_usb::describe(h));
    assert_eq!(h.state(), HostState::Configured, "{:#?}", h.events());
    let idle_in = board::os_usb::midi_receive(&b);
    io.take_audio();
    run_to(&mut b, NOTE_NS);
    let quiet = io.take_audio();
    // host to device first, so nothing before it can sound in its window: note on, middle C,
    // velocity 100, channel 1 (cable 0, CIN 9)
    assert!(board::os_usb::midi_send(&mut b, &[0x90, 60, 100]));
    run_to(&mut b, NOTE_NS + HOLD_NS);
    let midi = &b.usb.as_ref().expect("host").midi;
    let (pending, errors) = (midi.pending(), midi.errors());
    assert!(board::os_usb::midi_send(&mut b, &[0x80, 60, 0]));
    let during = io.take_audio();
    run_to(&mut b, KEY_NS);
    let after_note = board::os_usb::midi_receive(&b);
    let gap = io.take_audio();
    // device to host: a note key on the unit (as `m4_io`)
    let key = |down| devices::script::Input::Key {
        index: KEY_C4,
        down,
    };
    b.send(KEY_NS, key(true));
    b.send(KEY_NS + HOLD_NS, key(false));
    run_to(&mut b, KEY_NS + HOLD_NS);
    let key_audio = io.take_audio();
    run_to(&mut b, KEY_NS + 2 * HOLD_NS);
    let after_key = board::os_usb::midi_receive(&b);
    let keys: Vec<(u8, bool)> = io
        .input_log()
        .iter()
        .filter_map(|e| match e.input {
            devices::script::Input::Key { index, down } => Some((index, down)),
            _ => None,
        })
        .collect();
    let (p0, p1, p2) = (peak(&quiet), peak(&key_audio), peak(&during));
    eprintln!(
        "{:?}: OUT pending {pending} errors {errors:?}; peak idle {p0:#x}, during the USB note \
         {p2:#x} ({} frames), after it {:#x}, during the key {p1:#x} ({} frames); keys {keys:?}\n\
         IN idle {:?}\nIN after the note {:?}\nIN after the key {:?}",
        t0.elapsed(),
        during.frames(),
        peak(&gap),
        key_audio.frames(),
        words(&idle_in),
        words(&after_note),
        words(&after_key),
    );
    assert_eq!((pending, errors.len()), (0, 0), "the OUT packet was taken");
    assert!(during.frames() > 10_000, "audio ran during the note");
    assert_eq!(
        keys,
        [(KEY_C4, true), (KEY_C4, false)],
        "the key-down and key-up reached the PSoC"
    );
    // as `m4_io`'s check of a note key
    assert!(
        p2 > 0 && p2 > 4 * p0.max(1),
        "the USB note is audible over the idle level"
    );
    // observed (at 44.1 kHz): the note key with the host attached sounds as in
    // `m4_io` without one (peak 0x09c77c71); the usb-host run's silence (48 kHz) is gone
    assert!(
        p1 > 4 * p0.max(1),
        "the note key is audible with the host attached"
    );
    // observed (this run, docs/devices/usb.md "MIDI"): the OS sends nothing on bulk IN 0x87,
    // idle, after a USB note or after a note key
    assert!(
        idle_in.is_empty() && after_key.is_empty() && after_note.is_empty(),
        "observed: no MIDI from the OS"
    );
}

/// The left channel's normalised cross-correlation of `a` (the reference) and `b`: the lag
/// `b` trails `a` by (in frames, within `max_lag`), the correlation there and the gain `b/a`.
fn xcorr(a: &[[i32; 2]], b: &[[i32; 2]], max_lag: usize) -> (i64, f64, f64) {
    let a: Vec<f64> = a.iter().map(|f| f[0] as f64).collect();
    let b: Vec<f64> = b.iter().map(|f| f[0] as f64).collect();
    let mut best = (0i64, 0.0f64, 0.0f64);
    for lag in -(max_lag as i64)..=max_lag as i64 {
        let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
        for (i, &x) in a.iter().enumerate() {
            let j = i as i64 + lag;
            if j < 0 || j as usize >= b.len() {
                continue;
            }
            let y = b[j as usize];
            ab += x * y;
            aa += x * x;
            bb += y * y;
        }
        if aa > 0.0 && bb > 0.0 {
            let r = ab / (aa * bb).sqrt();
            if r > best.1 {
                best = (lag, r, (bb / aa).sqrt());
            }
        }
    }
    best
}

/// The left channel's amplitude at `hz` (Goertzel), relative to its RMS.
fn tone(x: &[[i32; 2]], hz: f64, rate: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * hz / rate;
    let (mut s1, mut s2, mut sq) = (0.0f64, 0.0f64, 0.0f64);
    for f in x {
        let v = f[0] as f64;
        sq += v * v;
        let s = v + 2.0 * w.cos() * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let n = x.len().max(1) as f64;
    let p = (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2).sqrt() * 2.0 / n;
    let rms = (sq / n).sqrt();
    if rms > 0.0 {
        p / (rms * std::f64::consts::SQRT_2)
    } else {
        0.0
    }
}

fn peak_of(x: &[[i32; 2]]) -> i64 {
    x.iter()
        .flat_map(|f| f.iter())
        .map(|&v| (v as i64).abs())
        .max()
        .unwrap_or(0)
}

/// Where the master's RAM holds two consecutive frames of `played` (the right channel a
/// unique counter): (address, frame index). Scans each RAM region the bus serves at the
/// probed bases, word-aligned.
fn find_played(b: &mut OsBoard, played: &[[i32; 2]]) -> Vec<(u32, usize)> {
    let key: std::collections::HashMap<u32, usize> = played
        .iter()
        .enumerate()
        .map(|(i, f)| (f[1] as u32, i))
        .collect();
    let bus = b.machine().bus(board::os::MASTER);
    let mut hits = Vec::new();
    for base in [0x0800_0000u32, 0x1180_0000, 0x1190_0000, 0x8000_0000] {
        let Some(mem) = (12..=28).rev().find_map(|k| bus.memory(base, 1usize << k)) else {
            continue;
        };
        let w = |o: usize| u32::from_le_bytes([mem[o], mem[o + 1], mem[o + 2], mem[o + 3]]);
        for o in (0..mem.len().saturating_sub(16)).step_by(4) {
            let Some(&i) = key.get(&w(o + 4)) else {
                continue;
            };
            let Some(next) = played.get(i + 1) else {
                continue;
            };
            if w(o) == played[i][0] as u32
                && w(o + 8) == next[0] as u32
                && w(o + 12) == next[1] as u32
            {
                hits.push((base + o as u32, i));
            }
        }
    }
    hits
}

const SINE_NS: u64 = 5_400_000_000;
const SINE_HZ: f64 = 1_000.0;

#[test]
#[ignore = "minutes: the content board to 6 s with a USB audio host plugged after bring-up"]
fn usb_audio_both_ways() {
    let usb = format!("[usb]\nhost = true\nplug_ms = {LATE_PLUG_MS}\naudio = true\n");
    let Some(file) = board_file(&usb) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with the flash, os.ldr, content and ../tools");
        return;
    };
    let t0 = std::time::Instant::now();
    let fresh = || {
        board::os::board_from_file(
            &file,
            build_core(file.cpu.tier),
            build_core(file.cpu.tier),
            Observers::REPORT,
        )
        .expect("board")
    };
    let mut b = fresh();
    let run_to = |b: &mut OsBoard, t: u64| {
        let end = b.run(t, 100_000_000_000, |_| false);
        assert_eq!(end, board::os::End::Limit, "ran to {t} ns\n{}", b.report());
    };
    // its own snapshot: `[usb] audio` is in the board's config hash
    let snap = std::env::var_os("OS_USB_AUDIO_SNAP").map(PathBuf::from);
    let restored = match &snap {
        Some(p) if p.is_file() => match b.restore_file(p) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("{}: {e}; running from reset", p.display());
                b = fresh();
                false
            }
        },
        _ => false,
    };
    if !restored {
        run_to(&mut b, SNAP_NS);
        if let Some(p) = &snap {
            b.snapshot_file(p).expect("write the snapshot");
            eprintln!("wrote {}", p.display());
        }
    }
    let io = b.io();
    run_to(&mut b, NOTE_NS - HOLD_NS);
    let h = b.usb.as_ref().expect("host");
    let ua = h.audio.clone().expect("the audio bridge");
    eprintln!("{:?}\n{}", t0.elapsed(), board::os_usb::describe(h));
    assert_eq!(h.state(), HostState::Configured, "{:#?}", h.events());
    eprintln!(
        "uac: interfaces {:?} formats {:?} running {:?} errors {:?}\n{:?}",
        ua.interfaces(),
        ua.formats(),
        ua.running(),
        ua.errors(),
        ua.stats()
    );
    assert_eq!(ua.running(), (true, true), "{:?}", ua.errors());
    let s0 = ua.stats();
    io.take_audio();
    ua.take_captured();

    // device to host: the OS's output over iso IN 0x85, against the audio tap
    run_to(&mut b, NOTE_NS);
    let (tap_quiet, usb_quiet) = (io.take_audio(), ua.take_captured());
    assert!(board::os_usb::midi_send(&mut b, &[0x90, 60, 100]));
    run_to(&mut b, NOTE_NS + HOLD_NS);
    assert!(board::os_usb::midi_send(&mut b, &[0x80, 60, 0]));
    let (tap_note, usb_note) = (io.take_audio(), ua.take_captured());
    let s1 = ua.stats();
    let tap = tap_note.stereo(board::os_io::DEFAULT_AUDIO_SLOTS);
    let (lag, r, gain) = xcorr(&tap, &usb_note, 4_410);
    let span = (NOTE_NS + HOLD_NS - (NOTE_NS - HOLD_NS)) as f64 / 1e9;
    let in_rate = (s1.in_packets - s0.in_packets) as f64 / span;
    eprintln!(
        "{:?}: capture quiet {} frames peak {:#x} (tap {:#x}); note {} frames peak {:#x} \
         (tap {} frames peak {:#x}); lag {lag} r {r:.4} gain {gain:.4}; {in_rate:.1} IN \
         packets/s\n{s1:?}",
        t0.elapsed(),
        usb_quiet.len(),
        peak_of(&usb_quiet),
        peak(&tap_quiet),
        usb_note.len(),
        peak_of(&usb_note),
        tap_note.frames(),
        peak(&tap_note),
    );

    // host to device: a sine over iso OUT 0x06
    run_to(&mut b, SINE_NS);
    io.take_audio();
    ua.take_captured();
    let s2 = ua.stats();
    let amp = (1u64 << 29) as f64; // a quarter of full scale
    let sine: Vec<[i32; 2]> = (0..17_640)
        .map(|i| {
            let v =
                (amp * (2.0 * std::f64::consts::PI * SINE_HZ * i as f64 / 44_100.0).sin()) as i32;
            // the right channel a counter, so a packet in RAM tells which one it was
            [v, (i + 1) << 8]
        })
        .collect();
    ua.play(&sine);
    run_to(&mut b, SINE_NS + HOLD_NS);
    // mid-stream (the sine lasts 0.4 s): where the OUT packets land
    let hits = find_played(&mut b, &sine);
    let newest = hits.iter().map(|h| h.1).max();
    eprintln!(
        "played frames in RAM: {} hits at {:x?}..={:x?}, newest frame {newest:?} (of ~{}), {:x?}",
        hits.len(),
        hits.iter().map(|h| h.0).min(),
        hits.iter().map(|h| h.0).max(),
        HOLD_NS * 44_100 / 1_000_000_000,
        &hits[..hits.len().min(8)]
    );
    run_to(&mut b, SINE_NS + 2 * HOLD_NS);
    let (tap_sine, usb_sine) = (io.take_audio(), ua.take_captured());
    let s3 = ua.stats();
    let tap_s = tap_sine.stereo(board::os_io::DEFAULT_AUDIO_SLOTS);
    let fb = s3.feedback_raw.unwrap_or(0);
    eprintln!(
        "{:?}: playback pending {} out packets {} frames {} silent {}; feedback {} packets raw \
         {fb:#x} ({:.3} frames/ms); tap {} frames peak {:#x} tone {:.3}; capture {} frames \
         peak {:#x} tone {:.3}\n{s3:?}\n{}",
        t0.elapsed(),
        ua.pending(),
        s3.out_packets - s2.out_packets,
        s3.out_frames - s2.out_frames,
        s3.out_silent - s2.out_silent,
        s3.feedback_packets - s2.feedback_packets,
        fb as f64 / 16_384.0,
        tap_sine.frames(),
        peak(&tap_sine),
        tone(&tap_s, SINE_HZ, 44_100.0),
        usb_sine.len(),
        peak_of(&usb_sine),
        tone(&usb_sine, SINE_HZ, 44_100.0),
        b.report(),
    );

    assert!(ua.errors().is_empty(), "{:?}", ua.errors());
    assert!(
        (990.0..=1010.0).contains(&in_rate),
        "one capture IN per 1 ms frame"
    );
    assert!(usb_note.len() > 10_000, "the capture stream ran");
    let (q, n) = (peak_of(&usb_quiet), peak_of(&usb_note));
    assert!(n > 0 && n > 4 * q.max(1), "the note is audible over USB");
    assert!(r > 0.9, "the capture stream is the tap's content (r {r})");
    assert!(
        s3.out_packets - s2.out_packets > 500,
        "the playback stream ran"
    );
    assert!(
        s3.feedback_packets > s2.feedback_packets,
        "feedback was read"
    );
    assert_eq!(ua.pending(), 0, "the host sent the whole sine");
    // observed: the OS keeps the newest dozen or so OUT packets in L2 (0x0800_6xxx-0x0800_7xxx
    // on this run, 553 frames), so it reads every packet, not just the first; the sine
    // reaches neither the DAC tap nor the capture stream (no monitor in this state)
    let newest = newest.unwrap_or(0);
    assert!(
        (13_230 - 400..=13_230).contains(&newest),
        "the OS reads the OUT stream as it comes (newest frame {newest})"
    );
    // observed: the OS's feedback is 10.14 frames per 1 ms frame although the link is high
    // speed (docs/devices/usb.md, "Audio"); 0xb0660 is 44.0996 kHz
    let khz = fb as f64 / 16_384.0;
    assert!((44.0..=44.2).contains(&khz), "feedback {fb:#x}: {khz} kHz");
    // what the capture stream carried on this run, recorded: the device-to-host stream is
    // the tap's content sample for sample (r and gain 1.0000) a fixed lag behind
    assert!((gain - 1.0).abs() < 0.01, "gain {gain}");
}
