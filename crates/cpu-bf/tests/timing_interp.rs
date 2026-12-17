//! The timing model inside the interpreter: `TimingMode::OnePerInstruction` leaves every
//! result as it is without a model; `Model` mode changes only cycle counts (never
//! architectural state) and its `CYCLES` deltas follow the documented rules; the model is
//! deterministic and snapshot-safe; `run` returns model cycles to the board.
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use cpu_bf::interp::{Interp, TimingMode};
use cpu_bf::timing::RuleId;
use harness::*;

/// Every program under `tests/asm/interp/` except those whose results read `CYCLES` (their
/// registers legitimately differ between modes).
const PROGRAMS: &[&str] = &[
    "alu_dag",
    "bundle",
    "cec",
    "cli",
    "count",
    "dag",
    "divide",
    "dsp",
    "exc",
    "exc_double",
    "exc_nohandler",
    "excl",
    "flags",
    "loop_basic",
    "loop_call",
    "loop_cc_exit",
    "loop_edge",
    "loop_jump_in",
    "loop_jump_only",
    "loop_nested",
    "loop_shared",
    "loop_zero",
    "mmr",
    "opts",
    "stack",
    "user",
];

fn snap(cpu: &Interp) -> Vec<u8> {
    let mut s = Vec::new();
    cpu.snapshot(&mut s).unwrap();
    s
}

fn run_n(cpu: &mut Interp, bus: &mut RamBus, insns: u64) -> (u64, Exit) {
    bus.fail_from = Some(0x2fff_0000);
    cpu.run(bus, Budget::instructions(insns))
}

#[test]
fn one_per_instruction_is_the_default_and_is_unchanged() {
    for name in PROGRAMS {
        let Some((mut a, mut ba, _)) = load(name) else {
            return;
        };
        let (mut b, mut bb, _) = load(name).unwrap();
        assert_eq!(a.timing_mode(), TimingMode::OnePerInstruction);
        // switching the model on and off again leaves nothing behind
        b.set_timing_mode(TimingMode::Model);
        b.set_timing_mode(TimingMode::OnePerInstruction);
        let ra = run_n(&mut a, &mut ba, 100_000);
        let rb = run_n(&mut b, &mut bb, 100_000);
        assert_eq!(ra, rb, "{name}");
        assert_eq!(snap(&a), snap(&b), "{name}");
        assert_eq!(ba.log, bb.log, "{name}");
        // one cycle per instruction: `run` returns instructions (the interpreter's contract; a run
        // ending in a fault or double fault does not count the faulting instruction)
        if matches!(ra.1, Exit::Halt(HaltReason::Emulation) | Exit::Budget) {
            assert_eq!(
                ra.0,
                a.instructions(),
                "{name}: cycles returned = instructions"
            );
        }
    }
}

#[test]
fn model_mode_changes_cycles_only() {
    for name in PROGRAMS {
        let Some((mut a, mut ba, _)) = load(name) else {
            return;
        };
        let (mut b, mut bb, _) = load(name).unwrap();
        b.set_timing_mode(TimingMode::Model);
        let ea = run_n(&mut a, &mut ba, 100_000).1;
        let eb = run_n(&mut b, &mut bb, 100_000).1;
        assert_eq!(ea, eb, "{name}");
        let mut ra = a.regs().clone();
        let mut rb = b.regs().clone();
        ra.set_cycles64(0);
        rb.set_cycles64(0);
        assert_eq!(ra, rb, "{name}: architectural state");
        assert_eq!(ba.data, bb.data, "{name}: memory");
        assert_eq!(ba.log, bb.log, "{name}: MMR traffic");
        assert_eq!(a.instructions(), b.instructions(), "{name}");
        let t = b.timing().unwrap();
        assert!(t.stats().insns <= b.instructions(), "{name}");
        assert!(t.stats().cycles >= t.stats().insns, "{name}");
    }
}

#[test]
fn cycles_deltas_follow_the_documented_rules() {
    let Some((mut one, mut b1, _)) = load("timing_flow") else {
        return;
    };
    let (mut m, mut bm, _) = load("timing_flow").unwrap();
    m.set_timing_mode(TimingMode::Model);
    run_to_end(&mut one, &mut b1, 10_000);
    run_to_end(&mut m, &mut bm, 10_000);
    let d = |c: &Interp| {
        let r = &c.regs().r;
        [
            r[2] - r[1],
            r[3] - r[2],
            r[4] - r[3],
            r[5] - r[4],
            r[6] - r[5],
            r[7] - r[6],
        ]
    };
    assert_eq!(d(&one), [2, 5, 4, 9, 10, 3], "one cycle per instruction");
    // The calibrated rules (`timing/rules.rs`, measured on a unit): H-DAG-RAW 4 for `P0` written
    // just before the LSETUP that loads LC from it (both loops), LOOP-FIRST-SOFF 3, and the
    // push and pop multiple at B-PUSHPOP-MULTI.
    assert_eq!(d(&m), [6, 17, 12, 13, 17, 11], "the model");
    let s = m.timing().unwrap().stats();
    for (rule, hits) in [
        (RuleId::Uncond, 2),
        (RuleId::CondTOk, 1),
        (RuleId::CondNtOk, 1),
        (RuleId::CondNtMiss, 1),
        (RuleId::Rts, 1),
        (RuleId::LoopFirstSoff, 1),
    ] {
        assert_eq!(s.rule_hits[rule as usize], hits, "{rule:?}");
    }
}

#[test]
fn run_returns_model_cycles_and_respects_the_cycle_budget() {
    // Every program, faulting ones included: the sum of `run`'s returns is the model's total,
    // and no call overruns its budget by more than one instruction (the dearest documented
    // instruction is a 14-register push or pop multiple; these programs stay below 16).
    for name in PROGRAMS.iter().chain(["timing_flow"].iter()) {
        let Some((mut m, mut bm, _)) = load(name) else {
            return;
        };
        bm.fail_from = Some(0x2fff_0000);
        m.set_timing_mode(TimingMode::Model);
        let mut used = 0;
        for _ in 0..100_000 {
            let (u, e) = m.run(&mut bm, Budget::cycles(7));
            assert!(u < 7 + 16, "{name}: used {u}");
            used += u;
            if e != Exit::Budget {
                break;
            }
        }
        assert_eq!(used, m.timing().unwrap().stats().cycles, "{name}");
        if *name == "timing_flow" {
            assert!(
                used > m.instructions(),
                "branches cost more than one cycle each"
            );
        }
    }
}

#[test]
fn model_runs_are_deterministic_and_snapshot_safe() {
    for name in ["timing_flow", "loop_nested", "cec", "exc", "mmr"] {
        let Some((mut a, mut ba, _)) = load(name) else {
            return;
        };
        let (mut b, mut bb, _) = load(name).unwrap();
        a.set_timing_mode(TimingMode::Model);
        b.set_timing_mode(TimingMode::Model);
        let ea = run_n(&mut a, &mut ba, 100_000);
        let eb = run_n(&mut b, &mut bb, 100_000);
        assert_eq!(ea, eb, "{name}");
        assert_eq!(snap(&a), snap(&b), "{name}");

        // a snapshot mid-run restores into a fresh core (default mode) and finishes the same
        let (mut c, mut bc, _) = load(name).unwrap();
        c.set_timing_mode(TimingMode::Model);
        let (_, first) = run_n(&mut c, &mut bc, 17);
        if first != Exit::Budget {
            continue;
        }
        let s = snap(&c);
        let mut d = Interp::new();
        d.restore(&mut s.as_slice()).unwrap();
        assert_eq!(
            d.timing_mode(),
            TimingMode::Model,
            "{name}: the mode is state"
        );
        assert_eq!(snap(&d), s, "{name}: restore then snapshot is the identity");
        let mut bd = RamBus::new();
        bd.code.copy_from_slice(&bc.code);
        bd.data.copy_from_slice(&bc.data);
        bd.l2.copy_from_slice(&bc.l2);
        bd.values = bc.values.clone();
        let ec = run_n(&mut c, &mut bc, 100_000).1;
        let ed = run_n(&mut d, &mut bd, 100_000).1;
        assert_eq!(ec, ed, "{name}");
        assert_eq!(
            snap(&c),
            snap(&d),
            "{name}: final state including the model"
        );
        assert_eq!(c.cycles(), d.cycles(), "{name}");
    }
}

#[test]
fn a_taken_branch_costs_more_in_model_mode() {
    // Negative control for the mode switch: the same program, the two modes, different cycles.
    let Some((mut one, mut b1, _)) = load("timing_flow") else {
        return;
    };
    let (mut m, mut bm, _) = load("timing_flow").unwrap();
    m.set_timing_mode(TimingMode::Model);
    let (c1, _) = one.run(&mut b1, Budget::instructions(10_000));
    let (cm, _) = m.run(&mut bm, Budget::instructions(10_000));
    assert_eq!(one.instructions(), m.instructions());
    assert!(cm > c1, "model {cm} vs one per instruction {c1}");
    assert_ne!(one.cycles(), m.cycles());
}

/// Guest instruction rate with the model on (the default-mode figures are `interp_bench`'s);
/// ignored by default, run with `--ignored --nocapture`.
#[test]
#[ignore]
fn bench_model_mode() {
    for name in ["bench_tight", "bench_mixed"] {
        let Some((mut cpu, mut bus, _)) = load(name) else {
            return;
        };
        cpu.set_timing_mode(TimingMode::Model);
        let t = std::time::Instant::now();
        let (c, exit) = cpu.run(&mut bus, Budget::instructions(200_000_000));
        let dt = t.elapsed().as_secs_f64();
        assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
        let n = cpu.instructions();
        eprintln!(
            "{name} (model): {n} instructions, {c} cycles in {dt:.2} s = {:.1} M instructions/s",
            n as f64 / dt / 1e6
        );
    }
}
