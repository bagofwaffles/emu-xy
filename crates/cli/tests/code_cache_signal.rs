//! A run interrupted with SIGINT or SIGTERM keeps the blocks it compiled (`docs/cli.md`, "The
//! code cache"). The program is our own: `spin: r0 += 1; jump.s spin;` at 0x11a0_0000, which
//! the translator compiles after its 128th dispatch and runs until the signal.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const SPIN: [u8; 4] = [0x08, 0x64, 0xff, 0x2f];

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("emu-xy-ccsig-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The cache files in `d` and their sizes.
fn cache_files(d: &std::path::Path) -> Vec<(String, u64)> {
    let Ok(rd) = std::fs::read_dir(d) else {
        return Vec::new();
    };
    let mut v: Vec<_> = rd
        .flatten()
        .map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n, e.metadata().map_or(0, |m| m.len()))
        })
        .filter(|(n, _)| n.ends_with(".ccache"))
        .collect();
    v.sort();
    v
}

fn interrupted(sig: &str, status: i32) {
    if !cfg!(target_arch = "aarch64") {
        eprintln!("SKIPPED: the code cache needs an AArch64 host");
        return;
    }
    let d = dir(sig);
    std::fs::write(d.join("spin.bin"), SPIN).unwrap();
    let board = d.join("board.toml");
    std::fs::write(
        &board,
        "[program]\nfile = \"spin.bin\"\n[cpu]\ntier = \"translator\"\ncode_cache = \"cc\"\n\
         [run]\nlimit_ns = 100000000000000\n[trace]\nmmr = \"\"\nfunctions = \"\"\nevents = \"\"\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args([
            "run",
            board.to_str().unwrap(),
            "--out",
            d.join("out").to_str().unwrap(),
        ])
        .env_remove("EMU_XY_CODE_CACHE")
        .env_remove("EMU_XY_STATS")
        // The cache is the Cranelift tier's; the pinned tier (on by default on Apple silicon)
        // takes the loop at its second dispatch and stores nothing (pin-stage3).
        .env("EMU_XY_PIN", "0")
        .spawn()
        .unwrap();
    // Long enough for the loop to be compiled; nothing is written before the signal (the
    // periodic save waits 30 s).
    std::thread::sleep(Duration::from_millis(1500));
    assert!(child.try_wait().unwrap().is_none(), "still running");
    assert!(cache_files(&d.join("cc")).is_empty(), "nothing saved yet");
    let pid = child.id().to_string();
    assert!(Command::new("kill")
        .args([sig, &pid])
        .status()
        .unwrap()
        .success());
    let t0 = Instant::now();
    let st = child.wait().unwrap();
    assert_eq!(st.code(), Some(status), "{sig}: {st:?}");
    assert!(t0.elapsed() < Duration::from_secs(10));
    let files = cache_files(&d.join("cc"));
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].0.starts_with("master-"), "{files:?}");
    // The header (32 bytes) and at least one entry.
    assert!(files[0].1 > 100, "{files:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_run_interrupted_with_sigint_keeps_its_compiled_blocks() {
    interrupted("-INT", 130);
}

#[test]
fn a_run_ended_with_sigterm_keeps_its_compiled_blocks() {
    interrupted("-TERM", 143);
}
