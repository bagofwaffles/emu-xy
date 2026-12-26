//! A run interrupted with SIGINT or SIGTERM keeps the blocks it compiled (`docs/cli.md`, "The
//! code cache"). The program is our own: `spin: r0 += 1; jump.s spin;` at 0x11a0_0000, which
//! the translator compiles after its 128th dispatch and runs until the signal.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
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

/// The program under test; killed when the test ends, however it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    /// The exit status, or `None` when it still runs after `limit`.
    fn wait_for(&mut self, limit: Duration) -> Option<ExitStatus> {
        let t0 = Instant::now();
        loop {
            if let Some(st) = self.0.try_wait().unwrap() {
                return Some(st);
            }
            if t0.elapsed() > limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn interrupted(sig: &str, status: i32) {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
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
    let out = d.join("out");
    let child = Command::new(env!("CARGO_BIN_EXE_emu-xy"))
        .args([
            "run",
            board.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .env_remove("EMU_XY_CODE_CACHE")
        .env_remove("EMU_XY_STATS")
        // The cache is the Cranelift tier's; the pinned tier (on by default on Apple silicon)
        // takes the loop at its second dispatch and stores nothing (pin-stage3).
        .env("EMU_XY_PIN", "0")
        .spawn()
        .unwrap();
    let mut child = Running(child);
    // The program makes its output folder after it has installed the signal handlers. A signal
    // before that would end it without a save, or be lost (a shell's background job ignores
    // SIGINT until a handler is installed).
    let t0 = Instant::now();
    while !out.is_dir() {
        let st = child.0.try_wait().unwrap();
        assert!(st.is_none(), "ended before it ran: {st:?}");
        assert!(t0.elapsed() < Duration::from_secs(60), "no output folder");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Long enough for the loop to be compiled; nothing is written before the signal (the
    // periodic save waits 30 s).
    std::thread::sleep(Duration::from_millis(3000));
    assert!(child.0.try_wait().unwrap().is_none(), "still running");
    assert!(cache_files(&d.join("cc")).is_empty(), "nothing saved yet");
    let pid = child.0.id().to_string();
    assert!(Command::new("kill")
        .args([sig, &pid])
        .status()
        .unwrap()
        .success());
    let st = child
        .wait_for(Duration::from_secs(10))
        .unwrap_or_else(|| panic!("{sig}: still running 10 s later"));
    assert_eq!(st.code(), Some(status), "{sig}: {st:?}");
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
