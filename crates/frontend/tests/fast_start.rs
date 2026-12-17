//! Fast start on the real images (`docs/frontend.md` "Fast start"): a board started from
//! its fast-start file is in the state a continuous boot is in at the same guest time, and
//! continues identically.
//!
//! The board file of `os_platform.rs` (content-less) with a short mark (`[os] fast_start_ms`,
//! 300 ms: the window's 3600 ms would take minutes in a debug build; the mechanism is the same
//! at any mark). Board A boots from reset through `OsPlatform::start` and writes the file at
//! the mark; board B is built fresh and restores it; both then run 1 ms slices to the same
//! guest time and must hold the same `OsBoard::state_bytes`. Then the refusal path: a file
//! that is not a snapshot is deleted, the board boots from reset and writes it again; and a
//! touched run (an input before the mark) writes nothing.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`) and the function-name
//! tables beside it (`$OPXY_IMAGES/../tools`); reports itself SKIPPED otherwise.

use board::BoardFile;
use frontend::fast_start::{FastStart, Mode};
use frontend::os::OsPlatform;
use frontend::platform::{Input, Platform};
use std::path::{Path, PathBuf};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

const MARK_MS: u64 = 300;
const SLICE_NS: u64 = 1_000_000;
/// How far both boards run past the save.
const AFTER_NS: u64 = 40_000_000;

fn board_file(images: &Path, tools: &Path) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\nstall_ms = 1000\nfast_start_ms = {MARK_MS}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

fn run_to(p: &mut OsPlatform, t: u64) {
    while p.guest_ns() < t {
        p.step(SLICE_NS).expect("step");
    }
}

/// The fast-start files in `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn a_fast_started_board_continues_as_the_continuous_boot_does() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let t0 = std::time::Instant::now();
    let dir = std::env::temp_dir().join(format!("emu-xy-fast-start-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = board_file(&images, &tools);
    let fs = FastStart::new(&file, dir.clone(), Mode::On);
    assert_eq!(fs.mark_ns, MARK_MS * 1_000_000);

    // A: no file yet, so it boots from reset and writes one at the first boundary at the mark.
    let mut a = OsPlatform::start(&file, Some(&fs)).expect("board A");
    assert_eq!(a.guest_ns(), 0, "A boots from reset");
    assert!(!a.name().contains("FAST START"));
    let pending = a.take_message().expect("a notice");
    assert!(pending.contains("booting from reset"), "{pending}");
    run_to(&mut a, fs.mark_ns);
    let saved_ns = a.guest_ns();
    let saved = a.take_message().expect("the save's notice");
    eprintln!("{:?}: A {saved}", t0.elapsed());
    assert!(saved.starts_with("fast start: saved "), "{saved}");
    let written = files(&dir);
    assert_eq!(written.len(), 1, "one file: {written:?}");
    let path = written[0].clone();
    assert_eq!(path, fs.path(a.board().snapshot_ident(), &file));
    let end = saved_ns + AFTER_NS;
    run_to(&mut a, end);

    // B: restores the file, at the save's guest time, and continues to the same end.
    let mut b = OsPlatform::start(&file, Some(&fs)).expect("board B");
    let restored = b.take_message().expect("a notice");
    eprintln!("{:?}: B {restored}", t0.elapsed());
    assert!(restored.starts_with("fast start: restored "), "{restored}");
    assert!(b.name().contains("FAST START"), "{}", b.name());
    assert_eq!(b.guest_ns(), saved_ns, "B starts where A saved");
    run_to(&mut b, end);
    assert_eq!(a.guest_ns(), b.guest_ns());
    let (sa, sb) = (a.board().state_bytes(), b.board().state_bytes());
    let first = sa.iter().zip(&sb).position(|(x, y)| x != y);
    assert!(
        sa == sb,
        "the fast-started board differs from the continuous boot at {end} ns: lengths {} vs {}, \
         first difference at {first:?}; {:?}",
        sa.len(),
        sb.len(),
        board::os_snap::diff(a.board(), b.board())
    );
    assert!(a.frame() == b.frame(), "the same panel");
    assert!(
        b.take_message().is_none(),
        "a fast-started run writes nothing"
    );
    drop((a, b));

    // A file that does not restore: refused, deleted, and the board boots from reset and
    // writes it again.
    std::fs::write(&path, b"not a snapshot").expect("spoil");
    let mut c = OsPlatform::start(&file, Some(&fs)).expect("board C");
    let refused = c.take_message().expect("a notice");
    eprintln!("{:?}: C {refused}", t0.elapsed());
    assert!(
        refused.contains("refused: not an OS-board snapshot (magic), booting from reset"),
        "{refused}"
    );
    assert!(!path.exists(), "the refused file is deleted");
    assert_eq!(c.guest_ns(), 0, "C boots from reset");
    assert!(!c.name().contains("FAST START"));
    run_to(&mut c, fs.mark_ns);
    let again = c.take_message().expect("the save's notice");
    assert!(again.starts_with("fast start: saved "), "{again}");
    assert!(path.is_file(), "written again");
    drop(c);

    // A touched run writes nothing, and says why.
    std::fs::remove_file(&path).expect("remove");
    let mut d = OsPlatform::start(&file, Some(&fs)).expect("board D");
    let _ = d.take_message();
    d.step(SLICE_NS).expect("step");
    d.push_input(Input::Key {
        index: 0x21,
        down: true,
    });
    run_to(&mut d, fs.mark_ns);
    let skipped = d.take_message().expect("the skip's notice");
    eprintln!("{:?}: D {skipped}", t0.elapsed());
    assert!(
        skipped.starts_with("fast start: not saved: an input reached the board"),
        "{skipped}"
    );
    assert!(files(&dir).is_empty(), "nothing written: {:?}", files(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}
