//! `emu-xy run --restore` takes a machine snapshot (`bus::Machine::snapshot`, what the
//! window's Ctrl+S writes) as well as a board snapshot (`board::os_snap`), told apart by the
//! file's leading bytes (`docs/cli.md`, "Snapshots and record/replay").
//!
//! A synthetic board, no images: a flash whose boot stream is our own six-instruction program
//! (a counter in L1 scratch, incremented forever), a blank card. The machine snapshot is
//! taken from a running board as the window takes it, and restored through `cli::run::execute`.
//!
//! (a) The restored run ends where the board it was taken from does when that board runs on,
//! and two restored runs write the same report byte for byte.
//! (b) What can be detected is refused cleanly (other flash, clock, quanta; a short, damaged
//! or foreign file), and so is what cannot work from a machine snapshot (`--replay`, a script
//! with inputs before the snapshot's time).

use board::os::{board_from_file, End, Observers};
use board::os_snap::{Digest, FNV0};
use board::BoardFile;
use cli::run::{build_core, execute, instructions, Outcome, RunArgs};
use images::emmc::{EmmcImage, Geometry};
use images::flash as fl;
use rom::ldr::{flags, BlockHeader};
use std::path::{Path, PathBuf};

const MS: u64 = 1_000_000;
const T1: u64 = 2 * MS;
const T2: u64 = 4 * MS;

/// Our own program at `0x11a00000`:
///
/// ```text
/// P0.L = 0x1f00; P0.H = 0x11b0;
/// loop: R0 = [P0]; R0 += 1; [P0] = R0; JUMP.S loop;
/// ```
///
/// (the first five encodings as in `board::os_reset`'s test program; `JUMP.S -6` is `0x2ffd`,
/// PRM "JUMP", 12-bit PC-relative offset in half-words).
const PROGRAM: [u8; 16] = [
    0x08, 0xe1, 0x00, 0x1f, 0x48, 0xe1, 0xb0, 0x11, 0x00, 0x91, 0x08, 0x64, 0x00, 0x93, 0xfd, 0x2f,
];

/// A flash whose spiboot area and both slots hold one LDR stream: `code` at `0x11a00000`,
/// then FINAL there (the layout of `board::os_reset`'s test flash).
fn flash(code: &[u8]) -> Vec<u8> {
    let mut stream =
        BlockHeader::encode(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, 0, 0).to_vec();
    stream.extend(BlockHeader::encode(4, 0x11a0_0000, code.len() as u32, 0));
    stream.extend_from_slice(code);
    stream.extend(BlockHeader::encode(flags::FINAL | 4, 0x11a0_0000, 0, 0));
    let mut d = vec![fl::ERASED; fl::FLASH_SIZE];
    d[..stream.len()].copy_from_slice(&stream);
    for k in 0..2 {
        let o = fl::SLOT_OFFSETS[k];
        d[o..o + stream.len()].copy_from_slice(&stream);
        let r = fl::SLOT_RECORD_OFFSETS[k];
        for (i, v) in [
            images::crc32::crc32(&stream),
            stream.len() as u32,
            fl::SLOT_TAG,
        ]
        .into_iter()
        .enumerate()
        {
            d[r + 4 * i..r + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    d[fl::METADATA_OFFSET..fl::METADATA_OFFSET + 4]
        .copy_from_slice(&fl::METADATA_MAGIC.to_le_bytes());
    d[fl::SELECTOR_OFFSET] = 1;
    d[fl::SELECTOR_OFFSET + 1] = 1;
    d
}

/// A fresh directory for one test.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("os_machine_snap_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The synthetic board in `dir` (its flash, card and board file), run to `limit`, with `cpu`
/// and `run` lines added to `[cpu]` and `[run]`.
fn board(dir: &Path, name: &str, code: &[u8], limit: u64, cpu: &str, run: &str) -> PathBuf {
    let flash_p = dir.join(format!("{name}.flash"));
    std::fs::write(&flash_p, flash(code)).unwrap();
    let card_p = dir.join("card.emmc");
    if !card_p.is_file() {
        EmmcImage::new(Geometry::opxy(1)).write_to(&card_p).unwrap();
    }
    let p = dir.join(format!("{name}.toml"));
    std::fs::write(
        &p,
        format!(
            "[images]\nflash = {flash_p:?}\n[cpu]\ntier = \"interp\"\n{cpu}[run]\nlimit_ns = {limit}\n{run}\
             [os]\nemmc = {card_p:?}\nstall_ms = 100000\n"
        ),
    )
    .unwrap();
    p
}

/// Build the board as the window does, run it to `T1`, and write its machine snapshot as the
/// window's Ctrl+S does (`frontend::os`, `save_snapshot`). Returns the board, still running.
fn window_snapshot(board_p: &Path, snap: &Path) -> board::os::OsBoard {
    let file = BoardFile::load(board_p).unwrap();
    let mut b = board_from_file(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::NONE,
    )
    .unwrap();
    assert_eq!(b.run(T1, u64::MAX, |_| false), End::Limit);
    let mut buf = Vec::new();
    b.machine().snapshot(&mut buf).unwrap();
    std::fs::write(snap, buf).unwrap();
    b
}

fn args(board_p: &Path, snap: &Path, out: Option<PathBuf>) -> RunArgs {
    RunArgs {
        board: board_p.to_path_buf(),
        restore: Some(snap.to_path_buf()),
        out,
        ..RunArgs::default()
    }
}

/// The digest lines of a report (`Session::end`), without `audio` (drained since the start).
fn digest_lines(text: &str) -> Vec<String> {
    let keys = [
        "now_ns ", "pc ", "cycles ", "insns ", "bus ", "board ", "frame ",
    ];
    text.lines()
        .filter(|l| keys.iter().any(|k| l.starts_with(k)))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_machine_snapshot_restores_through_run_and_continues_as_the_board_it_was_taken_from() {
    let dir = scratch("continue");
    let board_p = board(&dir, "a", &PROGRAM, T2, "", "");
    let snap = dir.join("window.snap");
    let mut src = window_snapshot(&board_p, &snap);
    let at = src.machine().now_ns();
    assert!(at >= T1);
    let counter = |b: &mut board::os::OsBoard| {
        let v = b
            .machine()
            .bus(board::os::MASTER)
            .memory(0x11b0_1f00, 4)
            .unwrap()
            .to_vec();
        u32::from_le_bytes([v[0], v[1], v[2], v[3]])
    };
    let c1 = counter(&mut src);
    assert!(c1 > 0, "the program ran before the snapshot");
    // The board it was taken from, run on to T2.
    assert_eq!(src.run(T2, u64::MAX, |_| false), End::Limit);
    assert!(counter(&mut src) > c1, "the program runs on");
    let want = Digest::of(&src, &instructions, FNV0).to_text();

    // The CLI's run from the file, with the report.
    let out1 = dir.join("out1");
    let o = execute(&args(&board_p, &snap, Some(out1.clone()))).expect("restore");
    let Outcome::Os(end, report) = o else {
        panic!("an [os] run")
    };
    assert_eq!(end, End::Limit, "{report}");
    assert_eq!(digest_lines(&report), digest_lines(&want), "{report}");
    assert!(
        report.contains(&format!("restored from a machine snapshot at {at} ns")),
        "{report}"
    );
    // A second run from the same file: the same files, byte for byte.
    let out2 = dir.join("out2");
    execute(&args(&board_p, &snap, Some(out2.clone()))).expect("restore again");
    for f in ["os_report.txt", "inputs.txt", "screen.txt"] {
        let (a, b) = (
            std::fs::read(out1.join(f)).unwrap(),
            std::fs::read(out2.join(f)).unwrap(),
        );
        assert!(a == b, "{f} differs between two runs from one snapshot");
    }
    // The plain run (no output) from it.
    let o = execute(&args(&board_p, &snap, None)).expect("plain restore");
    let s = cli::run::summary(&o);
    assert!(s.starts_with("end: Limit\ntime "), "{s}");
    // A board snapshot taken from it (`--snapshot-at`) restores as any board snapshot.
    let bsnap = dir.join("board.snap");
    let mut a = args(&board_p, &snap, Some(dir.join("snapshot-at")));
    a.snapshot_at = vec![(3 * MS, bsnap.clone())];
    execute(&a).expect("snapshot from a machine restore");
    let out3 = dir.join("out3");
    let o = execute(&args(&board_p, &bsnap, Some(out3))).expect("its board snapshot");
    let Outcome::Os(end, report) = o else {
        panic!("an [os] run")
    };
    assert_eq!(end, End::Limit);
    assert_eq!(digest_lines(&report), digest_lines(&want), "{report}");
    assert!(!report.contains("machine snapshot"), "{report}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_machine_snapshot_cannot_carry_is_refused_cleanly() {
    let dir = scratch("refuse");
    let board_p = board(&dir, "a", &PROGRAM, T2, "", "");
    let snap = dir.join("window.snap");
    window_snapshot(&board_p, &snap);
    let bytes = std::fs::read(&snap).unwrap();
    let refused = |a: &RunArgs| match execute(a) {
        Ok(o) => panic!("ran: {}", cli::run::summary(&o)),
        Err(e) => e,
    };

    // Short or damaged files: an error naming the file, never a panic.
    let bad = dir.join("bad.snap");
    for n in [0, 4, 8, 9, 64, 4096, bytes.len() / 2, bytes.len() - 1] {
        std::fs::write(&bad, &bytes[..n]).unwrap();
        let e = refused(&args(&board_p, &bad, None));
        assert!(e.starts_with(&bad.display().to_string()), "{n}: {e}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    std::fs::write(&bad, &longer).unwrap();
    let e = refused(&args(&board_p, &bad, None));
    assert!(e.contains("left"), "{e}");
    std::fs::write(&bad, b"not a snapshot at all").unwrap();
    let e = refused(&args(&board_p, &bad, None));
    assert!(e.contains("neither"), "{e}");

    // Another board: other flash contents, core clock, quanta, devices.
    let mut other = PROGRAM;
    other[2] = 0x04; // P0.L = 0x1f04
    let flash_b = board(&dir, "b", &other, T2, "", "");
    let e = refused(&args(&flash_b, &snap, None));
    assert!(e.contains("flash"), "{e}");
    let hz = board(&dir, "c", &PROGRAM, T2, "hz = 200000000\n", "");
    let e = refused(&args(&hz, &snap, None));
    assert!(e.contains("core clock"), "{e}");
    let q = board(&dir, "d", &PROGRAM, T2, "", "quantum_ns = 7000\n");
    let e = refused(&args(&q, &snap, None));
    assert!(e.contains("quant"), "{e}");
    let usb = board(&dir, "e", &PROGRAM, T2, "", "");
    let mut text = std::fs::read_to_string(&usb).unwrap();
    text.push_str("[usb]\nhost = true\n");
    std::fs::write(&usb, text).unwrap();
    let e = refused(&args(&usb, &snap, None));
    assert!(e.contains("usb"), "{e}");
    // a peer switched on where the snapshot's was off: the peer's own snapshot tag differs
    for (name, table, says) in [
        ("f", "[nordic]\nbehaviour = \"answer\"\n", "nordic"),
        ("g", "[psoc]\nbehaviour = \"answer\"\n", "psoc"),
    ] {
        let p = board(&dir, name, &PROGRAM, T2, "", "");
        let mut text = std::fs::read_to_string(&p).unwrap();
        text.push_str(table);
        std::fs::write(&p, text).unwrap();
        let e = refused(&args(&p, &snap, None));
        assert!(e.contains(says), "{e}");
    }

    // What cannot work from a machine snapshot.
    let mut a = args(&board_p, &snap, Some(dir.join("o")));
    a.replay = Some(dir.join("rec"));
    let e = refused(&a);
    assert!(
        e.contains("--replay") && e.contains("machine snapshot"),
        "{e}"
    );
    let script = dir.join("early.txt");
    std::fs::write(&script, "1ms key 3 down\n").unwrap();
    let mut a = args(&board_p, &snap, None);
    a.scenario = Some(script);
    let e = refused(&a);
    assert!(
        e.contains("before") && e.contains("machine snapshot"),
        "{e}"
    );
    // A script whose inputs are all at or after the snapshot's time is sent.
    let script = dir.join("late.txt");
    std::fs::write(&script, "3ms key 3 down\n").unwrap();
    let mut a = args(&board_p, &snap, Some(dir.join("late")));
    a.scenario = Some(script);
    execute(&a).expect("a later input");
    let inputs = std::fs::read_to_string(dir.join("late").join("inputs.txt")).unwrap();
    assert!(inputs.contains("key 3 down"), "{inputs}");
    let _ = std::fs::remove_dir_all(&dir);
}
