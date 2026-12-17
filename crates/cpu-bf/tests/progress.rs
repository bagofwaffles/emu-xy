//! Device time follows the core: before every access that may reach a device the
//! core reports its progress through `Bus::elapse`, the instructions completed before the
//! accessing instruction. The interpreter, the translator's interpreted tier and its compiled
//! tier report the same progress at every access, also when the run is cut into small budgets.
//!
//! `chain_spill.s`: a chain of compiled blocks carries the budget and CCEN in registers and
//! stores them to the run context only before a helper call; the helpers inside the chain must
//! see the interpreter's state at their instruction. Negative control: with
//! `EMU_XY_CHAIN_NEG=spill` (no budget store before a call) the test fails:
//! `EMU_XY_CHAIN_NEG=spill cargo test --release -p cpu-bf --test progress`.
mod harness;

use std::cell::RefCell;
use std::rc::Rc;

use cpu_api::{Budget, Cpu, Exit, HaltReason, Hooks};
use harness::*;

/// Run `cpu` to the program's end in runs of `chunk` instructions; the bus's progress at each
/// MMR access, and the total.
fn trace(cpu: &mut dyn Cpu, bus: &mut RamBus, chunk: u64) -> (Vec<u64>, u64, u64) {
    let mut total = 0;
    loop {
        let (n, exit) = cpu.run(bus, Budget::instructions(chunk));
        total += n;
        match exit {
            Exit::Budget => {}
            Exit::Halt(HaltReason::Emulation) => break,
            e => panic!("unexpected exit {e:?} at pc={:#x}", cpu.regs().pc),
        }
        assert!(total < 10_000, "runaway");
    }
    (bus.elapsed_at.clone(), bus.elapsed, total)
}

#[test]
fn every_tier_reports_the_same_progress_at_each_mmr_access() {
    let Some((mut i, mut bi, _)) = load("elapse") else {
        return;
    };
    let (at, elapsed, total) = trace(&mut i, &mut bi, 1_000);
    // Five setup instructions (two for P0) before the first write; each loop pass is six
    // instructions with the read second and the write fourth; then two more before the read.
    let mut expect = vec![5];
    for k in 0..5u64 {
        let top = 6 + 6 * k;
        expect.extend([top + 1, top + 3]);
    }
    expect.push(6 + 30 + 1);
    assert_eq!(at, expect);
    // The run's remainder is reported when it returns: the bus has seen every instruction.
    assert_eq!(elapsed, total);
    for chunk in [1_000, 3, 1] {
        let (mut i, mut bi, _) = load("elapse").unwrap();
        let reference = trace(&mut i, &mut bi, chunk);
        assert_eq!(reference.0, expect, "interpreter, runs of {chunk}");
        for tier_after in [1, 2, u32::MAX] {
            let (mut t, mut bt, _) = load_translator_tier("elapse", tier_after).unwrap();
            let got = trace(&mut t, &mut bt, chunk);
            assert_eq!(
                got, reference,
                "translator tier_after {tier_after}, runs of {chunk}"
            );
        }
    }
}

/// Everything a run of `chain_spill.s` shows a helper's view through: the progress at each MMR
/// access, the bus log (CYCLES as the slow path read it, written to MMRs), the `func_entry`
/// reports, the run lengths and exits, and the final registers and data.
type Seen = (
    Vec<u64>,
    Vec<BusAccess>,
    Vec<u32>,
    Vec<(u64, Exit)>,
    Vec<u32>,
    [u32; 2],
);

fn seen(cpu: &mut dyn Cpu, bus: &mut RamBus, budget: impl Fn() -> Budget) -> Seen {
    let entries = Rc::new(RefCell::new(Vec::new()));
    let e = entries.clone();
    cpu.set_hooks(Hooks {
        func_entry: Some(Box::new(move |pc| e.borrow_mut().push(pc))),
        ..Hooks::none()
    });
    let mut runs = Vec::new();
    loop {
        let (n, exit) = cpu.run(bus, budget());
        runs.push((n, exit));
        match exit {
            Exit::Budget => {}
            Exit::Halt(HaltReason::Emulation) => break,
            e => panic!("unexpected exit {e:?} at pc={:#x}", cpu.regs().pc),
        }
        assert!(runs.len() < 10_000, "runaway");
    }
    let r = cpu.regs();
    let regs = [r.r.as_slice(), &[r.cycles, r.cycles2, r.astat, r.pc]].concat();
    let data = [
        bus.read_u32(DATA_BASE + 0x100),
        bus.read_u32(DATA_BASE + 0x104),
    ];
    let log = bus.log.clone();
    let at = bus.elapsed_at.clone();
    let entries = entries.borrow().clone();
    (at, log, entries, runs, regs, data)
}

#[test]
fn a_helper_inside_a_chain_sees_the_interpreters_progress_cycles_and_budget() {
    let Some((mut i, mut bi, prog)) = load("chain_spill") else {
        return;
    };
    let full = seen(&mut i, &mut bi, || Budget::instructions(100_000));
    // Twelve passes, each with three MMR accesses (two in C, one in the routine), then one.
    assert_eq!(full.0.len(), 12 * 3 + 1);
    assert_eq!(full.2, vec![prog.sym("sub"); 12]);
    assert_eq!(full.5[0], 12);
    // Runs of a number of instructions, or of cycles with the turn-end overrun.
    let budgets = [
        (100_000, None),
        (7, None),
        (3, None),
        (11, Some(20)),
        (23, Some(5)),
        (40, Some(0)),
    ];
    for (n, overrun) in budgets {
        let what = format!("{n} {overrun:?}");
        let budget = || match overrun {
            None => Budget::instructions(n),
            Some(o) => Budget::cycles(n).with_overrun(o),
        };
        let (mut i, mut bi, _) = load("chain_spill").unwrap();
        let want = seen(&mut i, &mut bi, budget);
        // With the pinned tier on (where the host has it; it takes a block
        // past the first threshold alone) and off.
        for (tier_after, pinned) in [(1, true), (3, true), (1, false), (3, false)] {
            let (mut t, mut bt, _) = load_translator_tier("chain_spill", tier_after).unwrap();
            if !t.set_pinned(pinned) {
                continue;
            }
            let got = seen(&mut t, &mut bt, budget);
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let pin_blocks = t.pin_stats().map_or(0, |s| s.blocks);
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let pin_blocks = 0;
            assert!(
                t.stats.blocks_compiled + pin_blocks > 0,
                "{what}: {:?}",
                t.stats
            );
            let what = format!("{what} pinned {pinned}");
            assert_eq!(
                got.0, want.0,
                "{what}, tier {tier_after}: progress at the MMR accesses"
            );
            assert_eq!(got.1, want.1, "{what}, tier {tier_after}: bus accesses");
            assert_eq!(
                got.2, want.2,
                "{what}, tier {tier_after}: func_entry reports"
            );
            assert_eq!(got.3, want.3, "{what}, tier {tier_after}: runs");
            assert_eq!(got.4, want.4, "{what}, tier {tier_after}: registers");
            assert_eq!(got.5, want.5, "{what}, tier {tier_after}: data");
        }
    }
    // The helpers ran inside chains: with one long run, compiled on the first dispatch, the
    // dispatcher entered translated code far fewer times than blocks ran (five per pass).
    let (mut t, mut bt, _) = load_translator_tier("chain_spill", 1).unwrap();
    seen(&mut t, &mut bt, || Budget::instructions(100_000));
    assert!(
        t.stats.dispatches < 12 * 2,
        "not chained: {} dispatches",
        t.stats.dispatches
    );
}
