#![forbid(unsafe_code)]
//! Host-side services of the front ends (`emu-xy`, the window): what needs the host's clock or
//! its signals, kept out of the core and device layers (CONTRIBUTING, "Determinism": nothing
//! there reads wall-clock time). Nothing here touches the guest.
//!
//! The translator's code cache is written when its cores are dropped (a clean exit); this
//! crate also writes it every [`SAVE_EVERY`] and on SIGINT or SIGTERM, from helper threads,
//! through `cpu_bf::translate::codecache::save_all_marked`, so a killed run loses at most one
//! period of compiles and the emulation thread never waits on the disk (`docs/cli.md`, "The code
//! cache").

use cpu_bf::translate::codecache::{self, SaveMark, Saved};

/// The version the front ends show: the workspace's MAJOR.MINOR with the patch number counted in
/// commits since that line began (`build.rs`; CONTRIBUTING.md, "Versions"). Without git history,
/// the version in `Cargo.toml`.
pub const VERSION: &str = env!("EMU_XY_VERSION");

/// Whether [`VERSION`]'s patch number was counted from git. When it was not (a source archive, a
/// shallow clone), the build is some commit of the line and cannot tell which, so it is not
/// compared with a release (the window's update check).
pub const VERSION_COUNTED: bool = matches!(env!("EMU_XY_VERSION_COUNTED").as_bytes(), b"1");

/// HEAD's short hash at build time, empty when it is unknown.
pub const COMMIT: &str = env!("EMU_XY_COMMIT");

/// `NAME VERSION (COMMIT)`, the line `--version` prints.
pub fn version_line(name: &str) -> String {
    if COMMIT.is_empty() {
        format!("{name} {VERSION}")
    } else {
        format!("{name} {VERSION} ({COMMIT})")
    }
}
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the front ends write the code cache's new blocks.
pub const SAVE_EVERY: Duration = Duration::from_secs(30);

/// What a [`timed_save`] wrote and cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timed {
    pub saved: Saved,
    /// The longest a store's lock of changes was held (what a core recording a change on the
    /// emulation thread could have waited), and the whole call, us.
    pub lock_us: u64,
    pub total_us: u64,
}

/// `codecache::save_all_marked`, timed.
pub fn timed_save() -> (Timed, Vec<String>) {
    let t0 = Instant::now();
    let mut locked: Option<Instant> = None;
    let mut lock_us = 0u64;
    let (saved, errs) = codecache::save_all_marked(&mut |m| match m {
        SaveMark::Locked => locked = Some(Instant::now()),
        SaveMark::Unlocked => {
            if let Some(t) = locked.take() {
                lock_us = lock_us.max(t.elapsed().as_micros() as u64);
            }
        }
    });
    let t = Timed {
        saved,
        lock_us,
        total_us: t0.elapsed().as_micros() as u64,
    };
    (t, errs)
}

/// Both of the below for program `what` (its name in the lines they print); a failure to start
/// either is reported on stderr and the run goes on.
pub fn keep_compiled_blocks(what: &'static str) {
    if let Err(e) = save_on_signals(what) {
        eprintln!("{what}: code cache: no save on signals: {e}");
    }
    if let Err(e) = start_periodic_save(SAVE_EVERY) {
        eprintln!("{what}: code cache: no periodic save: {e}");
    }
}

/// Start a thread that writes every changed store every `period`. Errors go to stderr, once per
/// distinct message; with `EMU_XY_CACHE_LOG` (diagnostics) each save that wrote reports its cost.
pub fn start_periodic_save(period: Duration) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("code cache save".into())
        .spawn(move || {
            let mut said = HashSet::new();
            let log = std::env::var_os("EMU_XY_CACHE_LOG").is_some();
            loop {
                std::thread::sleep(period);
                let (t, errs) = timed_save();
                if log && t.saved.files > 0 {
                    eprintln!(
                        "code cache: periodic save: {} files, {} changes, lock held {} us, {} us",
                        t.saved.files, t.saved.changes, t.lock_us, t.total_us
                    );
                }
                for e in errs {
                    if said.insert(e.clone()) {
                        eprintln!("translator: {e}");
                    }
                }
            }
        })
        .map(|_| ())
}

/// What a program saves of its own at a signal ([`at_signal`]).
static AT_SIGNAL: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Have [`save_on_signals`]' thread call `f` too, before the code cache's save (the window's
/// storage file). One per program: the first stays.
pub fn at_signal(f: fn()) {
    let _ = AT_SIGNAL.set(f);
}

/// On SIGINT or SIGTERM, write every changed store and end the process with the shell's status
/// for the signal (130, 143), from a thread that polls a flag the signal sets (every 20 ms); a
/// second signal while the save runs ends the process at once.
pub fn save_on_signals(what: &'static str) -> std::io::Result<()> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let flags = [SIGINT, SIGTERM].map(|sig| {
        let f = Arc::new(AtomicBool::new(false));
        // Registered first, so it sees the flag as it was before this signal.
        signal_hook::flag::register_conditional_shutdown(sig, 128 + sig, f.clone())
            .and_then(|_| signal_hook::flag::register(sig, f.clone()))
            .map(|_| (sig, f))
    });
    let [a, b] = flags;
    let flags = [a?, b?];
    std::thread::Builder::new()
        .name("code cache signal save".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(20));
            if let Some((sig, _)) = flags.iter().find(|(_, f)| f.load(Ordering::Relaxed)) {
                if let Some(f) = AT_SIGNAL.get() {
                    f();
                }
                let (t, errs) = timed_save();
                eprintln!(
                    "{what}: signal {sig}: code cache saved ({} files, {} changes, {} ms)",
                    t.saved.files,
                    t.saved.changes,
                    t.total_us / 1000
                );
                for e in errs {
                    eprintln!("{what}: {e}");
                }
                std::process::exit(128 + sig);
            }
        })
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A timed save with nothing to write measures nothing and writes nothing.
    #[test]
    fn a_save_with_no_store_writes_nothing() {
        let (t, errs) = timed_save();
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(t.saved.files, 0);
    }
}
