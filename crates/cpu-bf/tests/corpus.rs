//! The function oracle's whole corpus (the oracle fixtures, `docs/fixtures.md`) replayed on the
//! interpreter through `oracle::report::run_fixture`, with the oracle's rules, zero differences
//! required. Runs when `$OPXY_IMAGES/fixtures/manifest.json` exists, reports itself SKIPPED
//! otherwise. Prints the oracle's per-function lines and `oracle-run compare-all`'s total
//! line, and writes them to `target/corpus-report.txt`.
//!
//! The run needs a release build (`cargo test --release -p cpu-bf --test corpus`), or
//! `WP11_CORPUS=1` to insist on a debug one. `WP11_CORPUS_TRACK=<track>` limits the run to one
//! track and `WP11_CORPUS_FUNCTION=<name>` to one function (debugging); `WP11_CORPUS_VERBOSE=1`
//! prints every case line of a failing function.

use std::io::Write;
use std::path::Path;

use cpu_api::Cpu;
use cpu_bf::interp::fixture::FixtureInterp;
use oracle::cpu::{FixtureCpu, MemoryHooks, StepResult};
use oracle::json::Value;
use oracle::report::run_fixture;

/// Debugging aid: `WP11_CORPUS_TRACE=<case index>` prints every instruction of that case (with
/// `WP11_CORPUS_FUNCTION`) as it executes, with the registers after it.
struct Tracing {
    inner: FixtureInterp,
    on: bool,
    case: usize,
    seen: usize,
    want: usize,
}

impl FixtureCpu for Tracing {
    fn reset(&mut self) {
        self.inner.reset();
        self.case = self.seen;
        self.seen += 1;
        self.on = self.case == self.want;
    }
    fn set_reg(&mut self, name: &str, value: u64) -> Result<(), String> {
        self.inner.set_reg(name, value)
    }
    fn get_reg(&self, name: &str) -> Option<u64> {
        self.inner.get_reg(name)
    }
    fn load(&mut self, addr: u32, bytes: &[u8]) {
        self.inner.load(addr, bytes)
    }
    fn read(&self, addr: u32, buf: &mut [u8]) {
        self.inner.read(addr, buf)
    }
    fn step(&mut self, hooks: &mut dyn MemoryHooks) -> StepResult {
        let pc = self.inner.cpu.regs().pc;
        let mut bytes = [0u8; 8];
        self.inner.read(pc, &mut bytes);
        let text = cpu_bf::decode::decode(&bytes)
            .map(|i| cpu_bf::decode::format_insn(&i, pc))
            .unwrap_or_else(|e| format!("{e:?}"));
        let r = self.inner.step(hooks);
        if self.on {
            let g = self.inner.cpu.regs();
            eprintln!(
                "{pc:08x}  {text:<44} r0={:08x} r1={:08x} r2={:08x} r3={:08x} p0={:08x} p1={:08x} p2={:08x} sp={:08x} astat={:08x} lc0={:x} lc1={:x} a0={:010x} -> {:08x}",
                g.r[0], g.r[1], g.r[2], g.r[3], g.p[0], g.p[1], g.p[2], g.sp, g.astat, g.lc[0], g.lc[1], g.a0, g.pc
            );
        }
        r
    }
}

#[test]
fn whole_corpus_reproduces() {
    let Some(dir) = oracle::fixtures_dir() else {
        eprintln!("SKIPPED: OPXY_IMAGES is not set");
        return;
    };
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        eprintln!("SKIPPED: {} does not exist", manifest_path.display());
        return;
    }
    // 348,710 cases take about seven minutes in a release build and an hour unoptimised.
    if cfg!(debug_assertions) && std::env::var_os("WP11_CORPUS").is_none() {
        eprintln!("SKIPPED: debug build; run with --release (or set WP11_CORPUS=1)");
        return;
    }
    let only_track = std::env::var("WP11_CORPUS_TRACK").ok();
    let only_fn = std::env::var("WP11_CORPUS_FUNCTION").ok();
    let verbose = std::env::var_os("WP11_CORPUS_VERBOSE").is_some();
    let manifest = oracle::json::parse(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(
        manifest.get("version").and_then(Value::as_u64),
        Some(oracle::fixture::VERSION)
    );
    let tracks = manifest
        .get("tracks")
        .and_then(Value::as_object)
        .expect("tracks");
    let out_path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("corpus-report.txt");
    let mut out = std::fs::File::create(&out_path).unwrap();
    let (mut functions, mut reproduced, mut pass, mut fail, mut skip, mut cfault) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut cov, mut body, mut recorded_cov) = (0usize, 0usize, 0usize);
    let mut bad: Vec<String> = Vec::new();
    let want = std::env::var("WP11_CORPUS_TRACE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let mut cpu = Tracing {
        inner: FixtureInterp::new(),
        on: false,
        case: 0,
        seen: 0,
        want,
    };
    let start = std::time::Instant::now();
    for (track, t) in tracks {
        if only_track.as_deref().is_some_and(|x| x != track) {
            continue;
        }
        let program = oracle::load_program(&dir.join(track).join("program.json")).unwrap();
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
            let fx = oracle::load_fixture(&dir.join(file)).unwrap();
            if want != usize::MAX {
                if let Some(case) = fx.cases.iter().find(|c| c.index as usize == want) {
                    cpu.seen = want;
                    let run = oracle::harness::run_case(&fx, &program, case, &mut cpu);
                    let rec = case.result.as_ref();
                    eprintln!(
                        "case {}: ours status={} steps={} end={:?} calls={} rom={} seq={:?}\n  recorded steps={:?} end={:?} calls={:?} rom={:?} seq={:?}",
                        want,
                        run.result.status,
                        run.result.steps,
                        run.result.end,
                        run.result.calls.len(),
                        run.result.rom.len(),
                        run.result.seq,
                        rec.map(|r| r.steps),
                        rec.map(|r| &r.end),
                        rec.map(|r| r.calls.len()),
                        rec.map(|r| r.rom.len()),
                        rec.map(|r| &r.seq)
                    );
                    for (k, c) in run.result.calls.iter().enumerate() {
                        eprintln!("  our call {k}: {:x} args {:x?}", c.pc, c.args);
                    }
                    if let Some(r) = rec {
                        for (k, c) in r.calls.iter().enumerate() {
                            eprintln!(
                                "  rec call {k}: {:x} args {:x?} effect r0={:?} writes={}",
                                c.pc,
                                c.args,
                                c.effect.r0,
                                c.effect.writes.len()
                            );
                        }
                    }
                    cpu.seen = 0;
                }
            }
            let rep = run_fixture(&fx, &program, &mut cpu);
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
                let take = if verbose { usize::MAX } else { 3 };
                for l in rep
                    .lines
                    .iter()
                    .filter(|l| l.contains("\tFAIL\t"))
                    .take(take)
                {
                    bad.push(format!("    {l}"));
                    writeln!(out, "    {l}").unwrap();
                }
            }
        }
    }
    for b in &bad {
        eprintln!("{b}");
    }
    let total = format!(
        "total: functions={} reproduced={} failed={} missing=0 cases: pass={} fail={} skip={} cfault={} cov={}/{} (recorded {}) in {:.1} s",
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
        start.elapsed().as_secs_f64()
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

/// Which operations the corpus exercises: every body instruction of every fixture, decoded from
/// the fixture's image bytes, tallied by `Op` (and separately the multi-issue ones). Printed with
/// `--ignored --nocapture`; the list goes into the report's coverage section.
#[test]
#[ignore]
fn corpus_op_coverage() {
    use cpu_bf::decode::Op;
    use std::collections::BTreeMap;
    let Some(dir) = oracle::fixtures_dir() else {
        eprintln!("SKIPPED: OPXY_IMAGES is not set");
        return;
    };
    let manifest =
        oracle::json::parse(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
    let tracks = manifest
        .get("tracks")
        .and_then(Value::as_object)
        .expect("tracks");
    let mut ops: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut covered_ops: BTreeMap<&'static str, usize> = BTreeMap::new();
    let (mut insns, mut bundles, mut undecodable) = (0usize, 0usize, 0usize);
    for t in tracks.values() {
        for f in t.get("functions").and_then(Value::as_array).unwrap() {
            let file = f.get("file").and_then(Value::as_str).unwrap();
            let fx = oracle::load_fixture(&dir.join(file)).unwrap();
            let mut mem = cpu_bf::interp::fixture::FlatMem::default();
            for r in &fx.image {
                mem.write(r.addr, &r.bytes);
            }
            let covered: std::collections::HashSet<u32> = fx.coverage.iter().copied().collect();
            for &a in &fx.body {
                let mut b = [0u8; 8];
                mem.read(a, &mut b);
                match cpu_bf::decode::decode(&b) {
                    Ok(i) => {
                        insns += 1;
                        if i.bundle {
                            bundles += 1;
                        }
                        for s in i.slots() {
                            *ops.entry(s.op.name()).or_insert(0) += 1;
                            if covered.contains(&a) {
                                *covered_ops.entry(s.op.name()).or_insert(0) += 1;
                            }
                        }
                    }
                    Err(_) => undecodable += 1,
                }
            }
        }
    }
    let missing: Vec<&str> = Op::ALL
        .iter()
        .map(|o| o.name())
        .filter(|n| !covered_ops.contains_key(n))
        .collect();
    eprintln!(
        "corpus bodies: {insns} instructions ({bundles} multi-issue), {undecodable} undecodable; {} of {} Ops present, {} executed by a compared case",
        ops.len(),
        Op::ALL.len(),
        covered_ops.len()
    );
    eprintln!("executed Ops: {covered_ops:?}");
    eprintln!("Ops never executed by the corpus: {missing:?}");
}
