//! Block chains (`docs/translator.md`): a chained block takes the budget, CYCLES, CCEN,
//! ASTAT and the turn-end bound as arguments, and every way out of a chain must leave where the
//! interpreter would, with the same state.
//! The translator runs `chain.s` (a hardware loop of several blocks with a branch, a static
//! CALL and slow-path instructions) compiling on the 1st and 3rd dispatch, compared with the
//! interpreter:
//!
//! - over every run length 1..=40 with the turn-end overrun 0, 1 and 20 (budget exits at every
//!   block head, stop points at every loop-back and terminator);
//! - with an exit patched into every slot of the loop body and the routine: a service
//!   exception, a core MMR read, a store into translated code.
//!
//! `astat_lag.s` is a case an earlier chaining design got wrong: a block that writes no flag must
//! still store the ASTAT it was passed before a helper reads it.
//!
//! Negative control `EMU_XY_CHAIN_NEG=sync` (the stores before helpers are skipped) must make
//! these fail: `EMU_XY_CHAIN_NEG=sync cargo test --release -p cpu-bf --test chain_exits`.
mod harness;

use cpu_api::{Budget, Cpu, Exit};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

const SLOTS: [&str; 8] = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7"];

fn interp(bytes: &[u8]) -> (Interp, RamBus) {
    let mut bus = RamBus::new();
    bus.write_mem(CODE_BASE, bytes);
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
    cpu.regs_mut().fp = STACK_TOP;
    (cpu, bus)
}

/// Every block compiled on its `tier_after`th dispatch.
fn translator(bytes: &[u8], tier_after: u32) -> (Translator, RamBus) {
    let mut bus = RamBus::new();
    bus.write_mem(CODE_BASE, bytes);
    let mut cpu = Translator::new();
    cpu.set_tier_after(tier_after);
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
    cpu.regs_mut().fp = STACK_TOP;
    (cpu, bus)
}

type Trace = (Vec<(u64, Exit)>, Vec<String>);

/// Runs of `cycles` (turn-end `overrun`) to the program's end: every run's length and exit,
/// the registers every 50th run and at the end.
fn turns(cpu: &mut dyn Cpu, bus: &mut RamBus, cycles: u64, overrun: u64) -> Trace {
    let mut runs = Vec::new();
    let mut regs = Vec::new();
    for k in 0usize.. {
        let (n, exit) = cpu.run(bus, Budget::cycles(cycles).with_overrun(overrun));
        runs.push((n, exit));
        if k % 50 == 0 {
            regs.push(format!("{:?}", cpu.regs()));
        }
        if exit != Exit::Budget {
            break;
        }
        assert!(k < 2_000_000, "the program does not end");
    }
    regs.push(format!("{:?}", cpu.regs()));
    (runs, regs)
}

fn first_difference(a: &Trace, b: &Trace) -> Option<usize> {
    a.0.iter().zip(&b.0).position(|(x, y)| x != y)
}

/// Compare the translator with the interpreter on `bytes` for one run length.
fn compare(what: &str, bytes: &[u8], cycles: u64, overrun: u64) -> Trace {
    let (mut i, mut bi) = interp(bytes);
    let want = turns(&mut i, &mut bi, cycles, overrun);
    // Each threshold with the pinned tier on (on hosts that have it: a block
    // it takes past the first threshold is compiled there alone) and off (Cranelift alone).
    for (tier, pinned) in [(1, true), (3, true), (1, false), (3, false)] {
        let (mut t, mut bt) = translator(bytes, tier);
        if !t.set_pinned(pinned) {
            continue;
        }
        let got = turns(&mut t, &mut bt, cycles, overrun);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let pin_blocks = t.pin_stats().map_or(0, |s| s.blocks);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let pin_blocks = 0;
        assert!(
            t.stats.blocks_compiled + pin_blocks > 0,
            "{what}: {:?}",
            t.stats
        );
        let at = first_difference(&got, &want);
        assert_eq!(
            (at, got.0.len()),
            (None, want.0.len()),
            "{what}, cycles {cycles} overrun {overrun} tier {tier} pinned {pinned}: runs differ \
             first at {at:?} ({:?})",
            t.stats
        );
        assert_eq!(
            got.1, want.1,
            "{what}, cycles {cycles} overrun {overrun} tier {tier} pinned {pinned}"
        );
        assert_eq!(bt.read_u32(0x1180_0000), bi.read_u32(0x1180_0000), "{what}");
    }
    want
}

#[test]
fn a_block_that_writes_no_flag_stores_the_astat_it_was_passed_before_a_helper() {
    let Some((_, _, prog)) = load("astat_lag") else {
        return;
    };
    let (mut i, mut bi) = interp(&prog.bytes);
    turns(&mut i, &mut bi, 1_000_000, 0);
    // R6 counts the odd R0s: 100 of 200 iterations.
    assert_eq!((i.regs().r[0], i.regs().r[6]), (200, 100));
    for cycles in [1_000_000, 1, 2, 3, 5, 7, 11] {
        compare("astat_lag", &prog.bytes, cycles, 0);
    }
}

#[test]
fn every_run_length_and_overrun_ends_where_the_interpreter_does() {
    let Some((_, _, prog)) = load("chain") else {
        return;
    };
    for overrun in [0, 1, 20] {
        for cycles in 1..=40 {
            let want = compare("chain", &prog.bytes, cycles, overrun);
            assert_eq!(
                want.0.last().unwrap().1,
                Exit::Halt(cpu_api::HaltReason::Emulation)
            );
        }
    }
}

/// The program with slot `slot` replaced by the instruction at `with`.
fn patched(prog: &Program, slot: &str, with: &str) -> Vec<u8> {
    let mut bytes = prog.bytes.clone();
    let (s, w) = (
        (prog.sym(slot) - CODE_BASE) as usize,
        (prog.sym(with) - CODE_BASE) as usize,
    );
    let insn = [bytes[w], bytes[w + 1]];
    bytes[s..s + 2].copy_from_slice(&insn);
    bytes
}

#[test]
fn an_exit_at_every_position_inside_the_loop_leaves_where_the_interpreter_does() {
    let Some((_, _, prog)) = load("chain") else {
        return;
    };
    for with in ["px_exc", "px_mmr", "px_smc"] {
        for slot in SLOTS {
            let bytes = patched(&prog, slot, with);
            for (cycles, overrun) in [(1_000_000, 0), (23, 0), (37, 20)] {
                let what = format!("{with} at {slot}");
                let (i, _) = {
                    let (mut i, mut bi) = interp(&bytes);
                    turns(&mut i, &mut bi, cycles, overrun);
                    (i, bi)
                };
                if with == "px_exc" {
                    // the patched slot ran: the handler counted the exceptions
                    assert!(i.regs().r[5] > 0, "{what}: no exception taken");
                }
                compare(&what, &bytes, cycles, overrun);
            }
        }
    }
}
