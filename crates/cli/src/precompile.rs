//! `emu-xy precompile` (B1, `docs/cli.md` "Pre-translation"): fill the translator's code cache
//! for an `[os]` board before it runs, so that a plain run or the window installs blocks from
//! the cache at first sight instead of compiling them on the emulation thread.
//!
//! The board is built as a plain run and the window build it (`board::os::board_from_file` with
//! [`Observers::NONE`]: no hook, so the cache entries are the ones they look up), run headless
//! from reset to a mark where both cores' code is in guest memory (the window's fast-start mark
//! by default: the booted memory image is the loaded `.ldr`, so no separate loader parser is
//! needed), and then each core's translator translates what it found and what that code leads to,
//! without executing it (`cpu_bf::translate::Translator::precompile`).

use board::os::{board_from_file, Observers, MASTER, SLAVE};
use board::{BoardFile, Tier};
use cpu_api::Cpu;
use cpu_bf::translate::{codecache, PrecompileReport, Translator};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// The command line of `precompile`.
#[derive(Clone, Debug, Default)]
pub struct PrecompileArgs {
    pub board: PathBuf,
    /// `--flash` / `--bootloader`: the boot source in place of the board file's.
    pub boot: Option<board::boot::BootSource>,
    /// `--until-ms`: the mark, guest ms (default `[os] fast_start_ms`, else 10000).
    pub until_ms: Option<u64>,
    /// `--threads`: compile threads (default: the host's parallelism).
    pub threads: Option<usize>,
    /// `--if-missing`: do nothing (and print nothing) when the cache directory already holds a
    /// file of this build's code version for each core.
    pub if_missing: bool,
    /// `--for-report`: build the board with the report's observers (`Observers::REPORT`, what
    /// `emu-xy run --out` installs: the function-entry hook routes `CALL` through the slow
    /// path, so those runs key their blocks apart from a plain run's).
    pub for_report: bool,
    /// `--prune`: once this build's files are in the directory (written by this pass, or found
    /// there with `--if-missing`), delete the cache files of other code versions
    /// (`codecache::prune`: `<role>-<version>.ccache` only).
    pub prune: bool,
    /// Not an option of the command line: a flag another thread sets to stop the pass early (the
    /// window's quit while it pre-translates). The run to the mark stops at its next turn and
    /// the translation at its next block; [`execute_with`] then returns [`CANCELLED`], and no
    /// cache file is written for a core whose translation did not complete (the stores are held,
    /// `Translator::hold_code_cache`). `None`, or never set: the pass as without it.
    pub cancel: Option<Arc<AtomicBool>>,
}

/// The error of a pass stopped by [`PrecompileArgs::cancel`].
pub const CANCELLED: &str = "precompile: cancelled; no cache file written for an unfinished core";

/// The window's fast-start mark (`frontend::fast_start::DEFAULT_MARK_MS`): the OS's main screen.
pub const DEFAULT_MARK_MS: u64 = 10_000;

/// The translator inside `cpu` (bare, or wrapped in the ROM model as the OS board does).
fn translator(cpu: &mut dyn Cpu) -> Option<&mut Translator> {
    if cpu.as_any().is::<Translator>() {
        return cpu.as_any_mut().downcast_mut::<Translator>();
    }
    let rc = cpu.as_any_mut().downcast_mut::<rom::RomCore>()?;
    rc.inner_mut().as_any_mut().downcast_mut::<Translator>()
}

/// The function tables the board file names (`[names] functions`, `[os] functions`): their
/// addresses, in order, without repeats.
fn seeds(file: &BoardFile) -> Result<Vec<u32>, String> {
    let mut out = std::collections::BTreeSet::new();
    let os = file.os.as_ref().and_then(|o| o.functions.as_deref());
    for p in [file.functions.as_deref(), os].into_iter().flatten() {
        let t = board::names::NameTable::load(Some(p), None, 0)?;
        out.extend(t.names.keys().copied());
    }
    Ok(out.into_iter().collect())
}

/// Whether `dir` holds both cores' files for this build's code version.
fn present(dir: &Path, v: u128) -> bool {
    ["master", "slave"]
        .iter()
        .all(|r| dir.join(codecache::file_name(r, v)).is_file())
}

fn part(r: &PrecompileReport) -> String {
    let pin = if r.pin_blocks + r.pin_refused > 0 {
        format!(
            "; pinned tier {} blocks, {} refused, {:.1} ms, {} KiB",
            r.pin_blocks,
            r.pin_refused,
            r.pin_ns as f64 / 1e6,
            r.pin_bytes / 1024
        )
    } else {
        String::new()
    };
    format!(
        "{} blocks ({} cached, {} added, {} KiB, {} unpatchable; {} starts found, {} of {} from \
         pointers, {} refused, {} singles{pin})",
        r.blocks,
        r.cached,
        r.added,
        r.bytes / 1024,
        r.unpatchable,
        r.found,
        r.pointers - r.pointers_refused,
        r.pointers,
        r.refused,
        r.singles
    )
}

/// Where a pass is, for [`execute_with`]'s callback (the window's start-up card).
#[derive(Clone, Copy, Debug)]
pub enum Progress {
    /// The run from reset to the mark: guest time reached, and the mark (ns).
    Run { guest_ns: u64, mark_ns: u64 },
    /// Core `core` (0: master, 1: slave) of two translating: its report so far
    /// (`Translator::precompile_with`).
    Translate {
        core: usize,
        role: &'static str,
        report: PrecompileReport,
    },
}

/// The guest time between [`Progress::Run`] calls, ns.
const RUN_STEP_NS: u64 = 100_000_000;

/// Run the pass; the summary line, or `None` with `--if-missing` when there is nothing to do.
pub fn execute(a: &PrecompileArgs) -> Result<Option<String>, String> {
    execute_with(a, None)
}

/// [`execute`], telling `progress` where the pass is. With a callback the run to the mark goes
/// in steps of [`RUN_STEP_NS`] (the board's run stops only between turns and carries nothing
/// from one run to the next, as the window's slices do); the translation is the same.
pub fn execute_with(
    a: &PrecompileArgs,
    mut progress: Option<&mut dyn FnMut(Progress)>,
) -> Result<Option<String>, String> {
    let mut file = BoardFile::load(&a.board)?;
    if let Some(b) = &a.boot {
        file.set_boot(b.clone());
    }
    let os = file.os.as_ref().ok_or_else(|| {
        format!(
            "{}: precompile needs an [os] board (docs/cli.md)",
            a.board.display()
        )
    })?;
    let dir = file.cpu.code_cache_dir().ok_or(
        "precompile: no code cache directory ([cpu] code_cache or EMU_XY_CODE_CACHE)".to_string(),
    )?;
    if !cfg!(target_arch = "aarch64") {
        return Err("precompile: the code cache needs an AArch64 host".into());
    }
    let version = Translator::new().code_version();
    // `--prune`, only once both of this build's files are there: the line it adds, if any.
    let prune = || -> Result<String, String> {
        if !a.prune || !present(&dir, version) {
            return Ok(String::new());
        }
        let gone = codecache::prune(&dir, version)?;
        Ok(match gone.len() {
            0 => String::new(),
            n => format!(
                "precompile: pruned {n} cache files of other builds from {}\n",
                dir.display()
            ),
        })
    };
    if a.if_missing && present(&dir, version) {
        let p = prune()?;
        return Ok((!p.is_empty()).then_some(p));
    }
    let mark_ms = a.until_ms.or(os.fast_start_ms).unwrap_or(DEFAULT_MARK_MS);
    let threads = a
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
    let seeds = seeds(&file)?;
    let t0 = Instant::now();
    // The timed tier's blocks carry their costs, and its code cache's keys with them.
    let tier = if file.cpu.tier == Tier::Timed {
        Tier::Timed
    } else {
        Tier::Translator
    };
    let core = |role| crate::run::build_core_for(&file.cpu, tier, role);
    let obs = if a.for_report {
        Observers::REPORT
    } else {
        Observers::NONE
    };
    let mut b = board_from_file(&file, core("master"), core("slave"), obs)?;
    // What the run to the mark compiles is written by each core's completed translation (or the
    // drop after it), never by a pass cut short: the stores are held until then.
    for id in [MASTER, SLAVE] {
        b.machine().with_core(id, |cpu, _| {
            if let Some(t) = translator(cpu) {
                t.hold_code_cache(true);
            }
        });
    }
    let cancel = a.cancel.as_deref();
    let stop = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let mark_ns = mark_ms.saturating_mul(1_000_000);
    match progress.as_deref_mut() {
        None => {
            b.run(mark_ns, u64::MAX, |_| stop());
        }
        Some(f) => loop {
            let now = b.machine().now_ns();
            f(Progress::Run {
                guest_ns: now,
                mark_ns,
            });
            if now >= mark_ns || stop() {
                break;
            }
            b.run((now + RUN_STEP_NS).min(mark_ns), u64::MAX, |_| stop());
            if b.machine().now_ns() == now {
                break;
            }
        },
    }
    if stop() {
        return Err(CANCELLED.into());
    }
    let ran = t0.elapsed();
    let now = b.machine().now_ns();
    let mut parts = Vec::new();
    for (core, (id, role)) in [(MASTER, "master"), (SLAVE, "slave")]
        .into_iter()
        .enumerate()
    {
        let mut tell = |report: &PrecompileReport| {
            if let Some(f) = progress.as_deref_mut() {
                f(Progress::Translate {
                    core,
                    role,
                    report: *report,
                });
            }
        };
        tell(&PrecompileReport::default());
        let r = b
            .machine()
            .with_core(id, |cpu, bus| match translator(cpu) {
                Some(t) => t.precompile_with(bus, &seeds, threads, &mut tell, cancel),
                None => Err(format!("precompile: the {role} core is not a translator")),
            })?;
        if r.cancelled {
            return Err(CANCELLED.into());
        }
        parts.push(format!("{role} {}", part(&r)));
    }
    let total = t0.elapsed();
    // Both cores' passes wrote their files (`precompile` fails otherwise).
    drop(b);
    let pruned = prune()?;
    Ok(Some(format!(
        "precompile: {} in {}; {}; ran to {:.3} s guest in {:.1} s, translated in {:.1} s on {threads} threads\n",
        if a.if_missing {
            "no code cache for this build"
        } else {
            "code cache"
        },
        dir.display(),
        parts.join("; "),
        now as f64 / 1e9,
        ran.as_secs_f64(),
        (total - ran).as_secs_f64(),
    ) + &pruned))
}
