//! A pre-translation pass cancelled through `PrecompileArgs::cancel` (the window's quit while
//! it pre-translates, `docs/frontend.md` "Start-up status") stops soon after the flag is set,
//! during the run to the mark or during a core's translation, returns `CANCELLED` and leaves no
//! cache file: not the translation's, not the run's compiles. Needs `$OPXY_IMAGES`; reports
//! itself SKIPPED otherwise.

use cli::precompile::{execute_with, PrecompileArgs, Progress, CANCELLED};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "emu-xy-precompile-cancel-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The `.ccache` files in `d` (temporaries included: they end in `.tmp`, so are not counted).
fn cache_files(d: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(d) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".ccache"))
        .collect();
    v.sort();
    v
}

/// Run the pass on the OS board to a 500 ms mark, setting the cancel flag when `when` says so
/// for a progress report; the result and the time from the flag set to the pass's return.
fn cancelled_at(
    name: &str,
    when: impl Fn(&Progress) -> bool,
) -> Option<(Result<Option<String>, String>, Duration, PathBuf)> {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: set OPXY_IMAGES (opxy_flash.bin, blackfin/bin/os.ldr, ../tools)");
        return None;
    };
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return None;
    }
    let dir = scratch(name);
    let board = dir.join("board.toml");
    std::fs::write(
        &board,
        format!(
            "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"timed\"\n\
             code_cache = \"cc\"\n[os]\nos = {:?}\nfunctions = {:?}\n",
            images.join("opxy_flash.bin"),
            tools.join("bootloader/functions.tsv"),
            images.join("blackfin/bin/os.ldr"),
            tools.join("names/functions.tsv"),
        ),
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let a = PrecompileArgs {
        board,
        until_ms: Some(500),
        if_missing: true,
        cancel: Some(cancel.clone()),
        ..PrecompileArgs::default()
    };
    let mut set: Option<Instant> = None;
    let mut tell = |p: Progress| {
        if set.is_none() && when(&p) {
            cancel.store(true, Ordering::Relaxed);
            set = Some(Instant::now());
        }
    };
    // the board file's code cache, not the environment's
    std::env::remove_var("EMU_XY_CODE_CACHE");
    let r = execute_with(&a, Some(&mut tell));
    let took = set.expect("the flag was set").elapsed();
    Some((r, took, dir.join("cc")))
}

#[test]
fn a_pass_cancelled_in_the_run_to_the_mark_stops_and_writes_nothing() {
    let Some((r, took, cc)) = cancelled_at(
        "run",
        |p| matches!(p, Progress::Run { guest_ns, .. } if *guest_ns >= 200_000_000),
    ) else {
        return;
    };
    eprintln!("cancelled in the run: returned {took:?} after the flag");
    assert_eq!(r, Err(CANCELLED.to_string()));
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(cache_files(&cc).is_empty(), "{:?}", cache_files(&cc));
    let _ = std::fs::remove_dir_all(cc.parent().unwrap());
}

#[test]
fn a_pass_cancelled_in_a_cores_translation_stops_and_writes_nothing() {
    // After the master core's first batch of compiles: its store holds the run's blocks and a
    // batch of the pass's, and the slave's the run's; no file is written for either.
    let Some((r, took, cc)) = cancelled_at(
        "translate",
        |p| matches!(p, Progress::Translate { core: 0, report, .. } if report.added > 0),
    ) else {
        return;
    };
    eprintln!("cancelled in the master's translation: returned {took:?} after the flag");
    assert_eq!(r, Err(CANCELLED.to_string()));
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(cache_files(&cc).is_empty(), "{:?}", cache_files(&cc));
    let _ = std::fs::remove_dir_all(cc.parent().unwrap());
}
