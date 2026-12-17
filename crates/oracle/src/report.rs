//! Per-function verdicts in the oracle's `cand.out` format: one line per case (PASS, FAIL with the
//! differences, SKIP when the recorded original did not complete) and a summary line
//! `orig-vs-cand: pass=P fail=F skip=S cfault=C cov=N/T(P%)`.

use std::collections::HashSet;

use crate::cpu::FixtureCpu;
use crate::diff::diff;
use crate::fixture::{Fixture, Program, ResultFile, RunResult};
use crate::harness::run_case;

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub function: String,
    pub lines: Vec<String>,
    pub pass: usize,
    pub fail: usize,
    pub skip: usize,
    pub cfault: usize,
    pub cov: usize,
    pub body_instrs: usize,
    /// the fixture's own recorded coverage, for comparison
    pub recorded_cov: usize,
}

impl Report {
    pub fn summary(&self) -> String {
        let pct = (self.cov * 100).checked_div(self.body_instrs).unwrap_or(0);
        format!(
            "orig-vs-cand: pass={} fail={} skip={} cfault={} cov={}/{}({}%)",
            self.pass, self.fail, self.skip, self.cfault, self.cov, self.body_instrs, pct
        )
    }

    pub fn ok(&self) -> bool {
        self.fail == 0 && self.cfault == 0
    }

    fn record(&mut self, fx: &Fixture, index: u64, a: &RunResult, b: &RunResult) {
        if b.status != "ok" {
            self.cfault += 1;
        }
        let d = diff(fx, a, b);
        if d.is_empty() {
            self.lines.push(format!(
                "{}\tPASS\tR0={:x}, {}/{} steps, {} calls, {} bytes written",
                index,
                a.r0,
                a.steps,
                b.steps,
                a.calls.len(),
                a.writes.len()
            ));
            self.pass += 1;
        } else {
            self.lines
                .push(format!("{}\tFAIL\t{}", index, d.join("; ")));
            self.fail += 1;
        }
    }
}

fn skip_reason(case: &crate::fixture::Case) -> String {
    if case.status == "ok" {
        "no recorded result".into()
    } else {
        case.status.clone()
    }
}

/// Drive `cpu` through every compared case of `fx` and compare with the recording.
pub fn run_fixture(fx: &Fixture, program: &Program, cpu: &mut dyn FixtureCpu) -> Report {
    let mut rep = Report {
        function: fx.function.clone(),
        body_instrs: fx.body.len(),
        recorded_cov: fx.coverage.len(),
        ..Default::default()
    };
    let mut covered: HashSet<u32> = HashSet::new();
    for case in &fx.cases {
        let Some(a) = case.result.as_ref().filter(|_| case.status == "ok") else {
            rep.lines.push(format!(
                "{}\tSKIP\toriginal: {}",
                case.index,
                skip_reason(case)
            ));
            rep.skip += 1;
            continue;
        };
        let run = run_case(fx, program, case, cpu);
        covered.extend(run.covered.iter().copied());
        rep.record(fx, case.index, a, &run.result);
    }
    rep.cov = covered.len();
    rep
}

/// Compare a result file (the reference replay, or a runner's saved results) with the recording.
pub fn compare_results(fx: &Fixture, results: &ResultFile) -> Report {
    let mut rep = Report {
        function: fx.function.clone(),
        body_instrs: fx.body.len(),
        recorded_cov: fx.coverage.len(),
        ..Default::default()
    };
    for case in &fx.cases {
        let Some(a) = case.result.as_ref().filter(|_| case.status == "ok") else {
            rep.lines.push(format!(
                "{}\tSKIP\toriginal: {}",
                case.index,
                skip_reason(case)
            ));
            rep.skip += 1;
            continue;
        };
        match results.cases.iter().find(|(ix, _)| *ix == case.index) {
            Some((_, Some(b))) => rep.record(fx, case.index, a, b),
            _ => {
                rep.lines.push(format!(
                    "{}\tFAIL\tcandidate: no result for this case",
                    case.index
                ));
                rep.fail += 1;
                rep.cfault += 1;
            }
        }
    }
    rep.cov = results.coverage.len();
    rep
}
