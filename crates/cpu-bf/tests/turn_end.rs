//! The turn-end rule (`Budget::overrun`): past its cycle budget a run goes on to the
//! first stop point of its instruction stream (a terminator, a taken loop-back, an MMR access,
//! a delivered exception), never more than `overrun` instructions past the budget. Where a run
//! ends must depend on the instructions executed only, not on how the translator happens to
//! cover them, so every translator configuration (compile on the first dispatch, after the
//! default interpreted tier, never; budget-tail singles at once, by default, never) ends every
//! run where the interpreter ends it, with the same state.
mod harness;

use cpu_api::{Budget, Cpu, Exit};
use harness::*;

const RUNS: usize = 6_000;

/// Run lengths 1..=48 from a fixed LCG, so runs start and end all over the blocks.
fn budgets() -> Vec<u64> {
    let mut x = 0x2545_f491_u32;
    (0..RUNS)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u64::from(x >> 27) + 1 + u64::from((x >> 20) & 15)
        })
        .collect()
}

/// Per run: the instructions it ran; every 97th run and the last: the registers.
fn turns(cpu: &mut dyn Cpu, bus: &mut RamBus, overrun: u64) -> (Vec<u64>, Vec<String>) {
    let mut ns = Vec::new();
    let mut regs = Vec::new();
    for (k, &c) in budgets().iter().enumerate() {
        let (n, exit) = cpu.run(bus, Budget::cycles(c).with_overrun(overrun));
        assert_eq!(exit, Exit::Budget, "run {k}");
        assert!(
            n >= c && n <= c + overrun,
            "run {k}: {n} for budget {c} + {overrun}"
        );
        ns.push(n);
        if k % 97 == 0 {
            regs.push(format!("{:?}", cpu.regs()));
        }
    }
    regs.push(format!("{:?}", cpu.regs()));
    (ns, regs)
}

/// A loop bottom that is event-sensitive (`loop_reti.s`: `RETI = [SP++]` at LB0): its taken
/// loop-back is a stop point like any other, on every tier (the Cranelift tier once ended a run one
/// instruction early here).
#[test]
fn an_event_sensitive_loop_bottom_ends_runs_where_the_interpreter_does() {
    for overrun in [0, 5, 64] {
        let Some((mut i, mut bi, _)) = load("loop_reti") else {
            return;
        };
        let (want_n, want_regs) = turns(&mut i, &mut bi, overrun);
        for tier_after in [1, 128] {
            let (mut t, mut bt, _) = load_translator_tier("loop_reti", tier_after).unwrap();
            let (n, regs) = turns(&mut t, &mut bt, overrun);
            let first = n.iter().zip(&want_n).position(|(a, b)| a != b);
            assert_eq!(
                first,
                None,
                "overrun {overrun} tier_after {tier_after}: run lengths differ first at run \
                 {first:?}: {:?} against {:?}",
                first.map(|k| n[k]),
                first.map(|k| want_n[k])
            );
            assert_eq!(regs, want_regs, "overrun {overrun} tier_after {tier_after}");
        }
    }
}

#[test]
fn every_tier_ends_every_run_where_the_interpreter_does() {
    for overrun in [0, 5, 20, 64] {
        let Some((mut i, mut bi, _)) = load("bench_mixed") else {
            return;
        };
        let (want_n, want_regs) = turns(&mut i, &mut bi, overrun);
        let late = want_n
            .iter()
            .zip(budgets())
            .filter(|&(&n, c)| n > c)
            .count();
        if overrun == 0 {
            assert_eq!(late, 0);
        } else {
            // the rule is exercised: many runs went past their budget to a stop point
            assert!(late > RUNS / 4, "overrun {overrun}: {late} late runs");
        }
        for tier_after in [1, 128, u32::MAX] {
            for single_after in [1, 64, u32::MAX] {
                let (mut t, mut bt, _) = load_translator_tier("bench_mixed", tier_after).unwrap();
                t.set_single_after(single_after);
                let (n, regs) = turns(&mut t, &mut bt, overrun);
                let first = n.iter().zip(&want_n).position(|(a, b)| a != b);
                assert_eq!(
                    first, None,
                    "overrun {overrun} tier_after {tier_after} single_after {single_after}: \
                     run lengths differ first at run {first:?} ({:?})",
                    t.stats
                );
                assert_eq!(
                    regs, want_regs,
                    "overrun {overrun} tier_after {tier_after} single_after {single_after}"
                );
            }
        }
    }
}
