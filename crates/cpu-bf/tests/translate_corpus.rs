//! The function oracle's whole corpus (the oracle fixtures, `docs/fixtures.md`) replayed on the
//! translator through `oracle::report::run_fixture`, with the oracle's rules, zero differences
//! required, as `tests/corpus.rs` does for the interpreter. Runs when
//! `$OPXY_IMAGES/fixtures/manifest.json` exists and the build is a release one
//! (`cargo test --release -p cpu-bf --test translate_corpus`); reports itself SKIPPED otherwise.
//! `WP12_CORPUS_TRACK` and `WP12_CORPUS_FUNCTION` narrow a run; `WP12_CORPUS_THREADS` sets the
//! number of threads (default: the host's parallelism).
//!
//! The fixture runner steps one instruction at a time, so the dispatcher translates and runs
//! single-instruction blocks: every instruction of every case goes through the compiled form
//! of its operation (or the slow path), which is what this test checks against the oracle.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;

use cpu_bf::translate::fixture::FixtureTranslator;
use oracle::json::Value;
use oracle::report::{run_fixture, Report};
use oracle::Program;

/// A translator gives its code's memory back only when it goes, so a thread takes a new one after
/// this many blocks: with one for the whole corpus the test grew past 10 GB.
const MAX_BLOCKS: u64 = 20_000;

/// One thread's reports (by work-list index) and its translator's blocks compiled,
/// instructions compiled and slow instructions.
type ThreadResult = (Vec<(usize, Report)>, [u64; 3]);

#[test]
fn whole_corpus_reproduces_on_the_translator() {
    let Some(dir) = oracle::fixtures_dir() else {
        eprintln!("SKIPPED: OPXY_IMAGES is not set");
        return;
    };
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        eprintln!("SKIPPED: {} does not exist", manifest_path.display());
        return;
    }
    if cfg!(debug_assertions) && std::env::var_os("WP12_CORPUS").is_none() {
        eprintln!("SKIPPED: debug build; run with --release (or set WP12_CORPUS=1)");
        return;
    }
    let only_track = std::env::var("WP12_CORPUS_TRACK").ok();
    let only_fn = std::env::var("WP12_CORPUS_FUNCTION").ok();
    let manifest = oracle::json::parse(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(
        manifest.get("version").and_then(Value::as_u64),
        Some(oracle::fixture::VERSION)
    );
    let tracks = manifest
        .get("tracks")
        .and_then(Value::as_object)
        .expect("tracks");
    // The work list in manifest order: (track, fixture file, function).
    let mut work: Vec<(String, String, String)> = Vec::new();
    for (track, t) in tracks {
        if only_track.as_deref().is_some_and(|x| x != track) {
            continue;
        }
        let fns = t
            .get("functions")
            .and_then(Value::as_array)
            .expect("functions");
        for f in fns {
            let file = f.get("file").and_then(Value::as_str).unwrap();
            let name = f.get("function").and_then(Value::as_str).unwrap();
            if only_fn.as_deref().is_some_and(|x| x != name) {
                continue;
            }
            work.push((track.to_string(), file.to_string(), name.to_string()));
        }
    }
    // The fixtures are independent: each thread runs its share on its own translator
    // (`WP12_CORPUS_THREADS`, default the host's parallelism), and the report keeps the
    // manifest order.
    let threads = std::env::var("WP12_CORPUS_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
        .clamp(1, work.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let start = std::time::Instant::now();
    let per_thread: Vec<ThreadResult> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                sc.spawn(|| {
                    let mut cpu = FixtureTranslator::new();
                    let mut programs: HashMap<&str, Program> = HashMap::new();
                    let mut done = Vec::new();
                    let mut sum = [0u64; 3];
                    let mut add = |cpu: &FixtureTranslator| {
                        let s = cpu.cpu.stats;
                        for (t, n) in sum.iter_mut().zip([
                            s.blocks_compiled,
                            s.instructions_compiled,
                            s.instructions_slow,
                        ]) {
                            *t += n;
                        }
                    };
                    loop {
                        if cpu.cpu.stats.blocks_compiled > MAX_BLOCKS {
                            add(&cpu);
                            cpu = FixtureTranslator::new();
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((track, file, _)) = work.get(i) else {
                            break;
                        };
                        let program = programs.entry(track).or_insert_with(|| {
                            oracle::load_program(&dir.join(track).join("program.json")).unwrap()
                        });
                        let fx = oracle::load_fixture(&dir.join(file)).unwrap();
                        done.push((i, run_fixture(&fx, program, &mut cpu)));
                    }
                    add(&cpu);
                    (done, sum)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut reports: Vec<Option<Report>> = (0..work.len()).map(|_| None).collect();
    let mut stats = [0u64; 3];
    for (done, s) in per_thread {
        for (i, rep) in done {
            reports[i] = Some(rep);
        }
        for k in 0..3 {
            stats[k] += s[k];
        }
    }
    let out_path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("translate-corpus-report.txt");
    let mut out = std::fs::File::create(&out_path).unwrap();
    let (mut functions, mut reproduced, mut pass, mut fail, mut skip, mut cfault) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut cov, mut body, mut recorded_cov) = (0usize, 0usize, 0usize);
    let mut bad: Vec<String> = Vec::new();
    for ((track, _, name), rep) in work.iter().zip(reports) {
        let rep = rep.expect("every fixture ran");
        functions += 1;
        pass += rep.pass;
        fail += rep.fail;
        skip += rep.skip;
        cfault += rep.cfault;
        cov += rep.cov;
        body += rep.body_instrs;
        recorded_cov += rep.recorded_cov;
        let line = format!(
            "{}/{}: {} (recorded cov={})",
            track,
            name,
            rep.summary(),
            rep.recorded_cov
        );
        writeln!(out, "{line}").unwrap();
        if rep.ok() {
            reproduced += 1;
        } else {
            bad.push(line.clone());
            for l in rep.lines.iter().filter(|l| l.contains("\tFAIL\t")).take(3) {
                bad.push(format!("    {l}"));
                writeln!(out, "    {l}").unwrap();
            }
        }
    }
    for b in &bad {
        eprintln!("{b}");
    }
    let total = format!(
        "total: functions={} reproduced={} failed={} missing=0 cases: pass={} fail={} skip={} cfault={} cov={}/{} (recorded {}) in {:.1} s on {} threads; translator: {} blocks, {} compiled / {} slow instructions",
        functions,
        reproduced,
        functions - reproduced,
        pass,
        fail,
        skip,
        cfault,
        cov,
        body,
        recorded_cov,
        start.elapsed().as_secs_f64(),
        threads,
        stats[0],
        stats[1],
        stats[2]
    );
    writeln!(out, "{total}").unwrap();
    eprintln!("{total}");
    eprintln!("report: {}", out_path.display());
    assert!(functions > 0, "no fixture selected");
    assert_eq!(
        reproduced,
        functions,
        "{} functions differ from the recording",
        functions - reproduced
    );
}
