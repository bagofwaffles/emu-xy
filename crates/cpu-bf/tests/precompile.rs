//! Pre-translation (`docs/translator.md`, "Pre-translation"): a pass that translates a
//! program from its entry without running it fills the code cache with the blocks a later run
//! builds, keyed as the run keys them; the run then compiles nothing, and its results are the
//! interpreter's. Parallel compiles store the bytes of a single-threaded one.
mod harness;

use cpu_api::Cpu;
use cpu_bf::translate::PrecompileReport;
use harness::*;

/// Programs whose control flow is static: direct jumps, calls and returns to the instruction
/// after a call, conditional branches, hardware loops (nested, entered by a jump, with a call at
/// the bottom, sharing a bottom, at a page edge).
const STATIC: &[&str] = &[
    "bundle_native",
    "loop_basic",
    "loop_nested",
    "loop_call",
    "loop_jump_in",
    "loop_shared",
    "loop_edge",
    "loop_cc_exit",
    "chain",
    "stack",
    "dsp",
    "dag",
    "native_ops",
    "bundle_native",
];

fn cache_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("cpu-bf-precompile-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Precompile `name` from its entry, nothing run, into `dir` on `threads` threads.
/// The entry and, as a board's function table would name them, the handlers a program installs
/// in the event vector table (reached by `RTI` and events, which no static successor follows).
fn precompile(name: &str, dir: &std::path::Path, threads: usize) -> PrecompileReport {
    let (mut cpu, mut bus, prog) = load_translator_tier(name, u32::MAX).unwrap();
    cpu.set_code_cache(dir, "master").unwrap();
    let mut seeds = vec![CODE_BASE];
    for s in ["main", "isr3", "handler", "ivg14"] {
        seeds.extend(prog.symbols.get(s).copied());
    }
    cpu.precompile(&mut bus, &seeds, threads).unwrap()
}

#[test]
fn a_precompiled_program_compiles_nothing_and_runs_as_the_interpreter() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    if toolchain_bin().is_none() {
        eprintln!("SKIPPED: no Blackfin toolchain");
        return;
    }
    for &name in STATIC {
        let dir = cache_dir(name);
        let rep = precompile(name, &dir, 2);
        assert!(rep.added > 0 && rep.unpatchable == 0, "{name}: {rep:?}");
        let (mut i, mut bi, _) = load(name).unwrap();
        let ni = run_to_end(&mut i, &mut bi, 1_000_000);
        // Never compiling; compiling at the third dispatch (a pre-translated block is installed
        // at its promotion, not at first sight, since no run has promoted it yet); at the first
        // (every block installed through `promote`). The cache is the Cranelift tier's: with
        // the pinned tier on a block it takes is compiled there at its second
        // dispatch and never into Cranelift, so these runs turn it off; the last loop runs the
        // program with it on, through the cache, and checks the result alone.
        for tier in [u32::MAX, 3, 1] {
            let (mut cpu, mut bus, _) = load_translator_tier(name, tier).unwrap();
            cpu.set_pinned(false);
            cpu.set_code_cache(&dir, "master").unwrap();
            let n = run_to_end(&mut cpu, &mut bus, 1_000_000);
            assert_eq!((n, i.regs()), (ni, cpu.regs()), "{name} tier {tier}");
            let st = cpu.stats;
            let tag = format!("{name} tier {tier}: {st:?}");
            assert_eq!(st.cache_misses, 0, "{tag}");
            assert_eq!(st.cache_hits, st.blocks_compiled, "{tag}");
            if tier == 3 && name.starts_with("loop") {
                assert!(st.blocks_compiled > 0, "a loop body is promoted: {tag}");
            }
            if tier > 1 {
                assert_eq!(st.cache_hits_first, 0, "{tag}");
            }
        }
        for tier in [u32::MAX, 3, 1] {
            let (mut cpu, mut bus, _) = load_translator_tier(name, tier).unwrap();
            cpu.set_code_cache(&dir, "master").unwrap();
            let n = run_to_end(&mut cpu, &mut bus, 1_000_000);
            assert_eq!(
                (n, i.regs()),
                (ni, cpu.regs()),
                "{name} tier {tier}, pinned"
            );
        }
        // That run promoted its blocks: the next one installs them at first sight.
        let (mut cpu, mut bus, _) = load_translator_tier(name, 3).unwrap();
        cpu.set_pinned(false);
        cpu.set_code_cache(&dir, "master").unwrap();
        run_to_end(&mut cpu, &mut bus, 1_000_000);
        let st = cpu.stats;
        assert_eq!(
            st.cache_hits_first, st.blocks_compiled,
            "{name} after promotion: {st:?}"
        );
        assert_eq!(st.cache_misses, 0, "{name} after promotion: {st:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn parallel_compiles_store_a_single_threaded_compiles_bytes() {
    if !cpu_bf::translate::codecache::HOST || toolchain_bin().is_none() {
        eprintln!("SKIPPED: needs an AArch64 or x86-64 host and the Blackfin toolchain");
        return;
    }
    for &name in &["bench_mixed", "loop_nested", "chain"] {
        let (one, four) = (cache_dir("one"), cache_dir("four"));
        let untimed = |r: PrecompileReport| PrecompileReport { threads: 0, ..r };
        let a = untimed(precompile(name, &one, 1));
        let b = untimed(precompile(name, &four, 4));
        assert_eq!(a, b, "{name}");
        let files = |d: &std::path::Path| {
            let mut v: Vec<_> = std::fs::read_dir(d)
                .unwrap()
                .flatten()
                .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
                .collect();
            v.sort();
            v
        };
        let (fa, fb) = (files(&one), files(&four));
        assert_eq!(fa.len(), 1, "{name}: one file");
        assert!(fa == fb, "{name}: the files differ");
        let _ = std::fs::remove_dir_all(&one);
        let _ = std::fs::remove_dir_all(&four);
    }
}

#[test]
fn a_second_pass_finds_everything_cached() {
    if !cpu_bf::translate::codecache::HOST || toolchain_bin().is_none() {
        eprintln!("SKIPPED: needs an AArch64 or x86-64 host and the Blackfin toolchain");
        return;
    }
    let dir = cache_dir("again");
    let a = precompile("bench_mixed", &dir, 2);
    let b = precompile("bench_mixed", &dir, 2);
    assert_eq!(
        (b.added, b.cached, b.blocks),
        (0, a.blocks, a.blocks),
        "{a:?} {b:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_translator_without_a_code_cache_refuses_the_pass() {
    let Some((mut cpu, mut bus, _)) = load_translator_tier("count", u32::MAX) else {
        return;
    };
    let _ = cpu.regs();
    assert!(cpu.precompile(&mut bus, &[CODE_BASE], 1).is_err());
}

/// The cache files in `dir` (name, bytes), sorted; none for a missing directory.
fn cache_files(dir: &std::path::Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".ccache"))
        .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
        .collect();
    v.sort();
    v
}

/// [`precompile`] through `precompile_with` with a cancel flag, which `set_at` sets: before the
/// pass (`Some(0)`), or from the progress callback at its `n`th call (`Some(n)`: the last call
/// comes after the last batch is compiled, before the file is written). The translator is
/// dropped before this returns, as a caller drops it after the pass.
fn precompile_cancel(name: &str, dir: &std::path::Path, set_at: Option<usize>) -> PrecompileReport {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut cpu, mut bus, prog) = load_translator_tier(name, u32::MAX).unwrap();
    cpu.set_code_cache(dir, "master").unwrap();
    let mut seeds = vec![CODE_BASE];
    for s in ["main", "isr3", "handler", "ivg14"] {
        seeds.extend(prog.symbols.get(s).copied());
    }
    let cancel = AtomicBool::new(set_at == Some(0));
    let mut calls = 0;
    let mut tell = |_: &PrecompileReport| {
        calls += 1;
        if set_at == Some(calls) {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    cpu.precompile_with(&mut bus, &seeds, 2, &mut tell, Some(&cancel))
        .unwrap()
}

#[test]
fn a_cancelled_pass_stops_and_writes_no_cache_file() {
    if !cpu_bf::translate::codecache::HOST || toolchain_bin().is_none() {
        eprintln!("SKIPPED: needs an AArch64 or x86-64 host and the Blackfin toolchain");
        return;
    }
    let name = "bench_mixed";
    // Set before the pass: it stops at once, having compiled nothing.
    let dir = cache_dir("cancel-before");
    let r = precompile_cancel(name, &dir, Some(0));
    assert!(r.cancelled, "{r:?}");
    assert_eq!((r.added, r.bytes), (0, 0), "{r:?}");
    assert!(
        cache_files(&dir).is_empty(),
        "{:?}",
        cache_files(&dir).len()
    );
    // Set part-way, after every block is compiled and before the file is written: the store
    // holds them all, yet neither the pass nor the translator's drop writes it.
    let r = precompile_cancel(name, &dir, Some(1));
    assert!(r.cancelled, "{r:?}");
    assert!(r.added > 0, "it had compiled blocks: {r:?}");
    assert!(
        cache_files(&dir).is_empty(),
        "a cancelled pass wrote a file"
    );
    // Nothing of it is left behind: a full pass in that directory writes what it writes in a
    // fresh one, and its report counts nothing as cached.
    let full = precompile(name, &dir, 2);
    assert!(!full.cancelled && full.cached == 0, "{full:?}");
    let fresh = cache_dir("cancel-fresh");
    precompile(name, &fresh, 2);
    let (a, b) = (cache_files(&dir), cache_files(&fresh));
    assert_eq!(a.len(), 1);
    assert!(a == b, "the files differ");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fresh);
}

#[test]
fn a_cancel_flag_never_set_changes_nothing() {
    if !cpu_bf::translate::codecache::HOST || toolchain_bin().is_none() {
        eprintln!("SKIPPED: needs an AArch64 or x86-64 host and the Blackfin toolchain");
        return;
    }
    for &name in &["bench_mixed", "loop_nested", "chain"] {
        let (plain, flag) = (cache_dir("plain"), cache_dir("flag"));
        let untimed = |r: PrecompileReport| PrecompileReport { threads: 0, ..r };
        let a = untimed(precompile(name, &plain, 2));
        let b = untimed(precompile_cancel(name, &flag, None));
        assert!(!b.cancelled);
        assert_eq!(a, b, "{name}");
        let (fa, fb) = (cache_files(&plain), cache_files(&flag));
        assert_eq!(fa.len(), 1, "{name}: one file");
        assert!(fa == fb, "{name}: the files differ");
        let _ = std::fs::remove_dir_all(&plain);
        let _ = std::fs::remove_dir_all(&flag);
    }
}
