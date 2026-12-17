//! Budget tails chain: when a run's remaining budget is shorter than the block at the
//! pc, the translator runs single-instruction blocks, and a single's cells link to the next
//! pc's single, so a tail is one dispatch that stops exactly at the budget (each single checks
//! the budget at its entry). The state after every run equals the interpreter's after runs of
//! the same lengths.
mod harness;

use cpu_api::{Budget, Cpu, Exit};
use harness::*;

const CHUNK: u64 = 5;
const RUNS: u64 = 20_000;

fn run_chunks(cpu: &mut dyn Cpu, bus: &mut RamBus) -> Vec<String> {
    let mut seen = Vec::new();
    for k in 0..RUNS {
        let (n, exit) = cpu.run(bus, Budget::instructions(CHUNK));
        assert_eq!((n, exit), (CHUNK, Exit::Budget), "run {k}");
        if k % 997 == 0 {
            seen.push(format!("{:?}", cpu.regs()));
        }
    }
    seen.push(format!("{:?}", cpu.regs()));
    seen
}

#[test]
fn budget_tails_chain_and_stop_exactly_at_the_budget() {
    let Some((mut i, mut bi, _)) = load("bench_mixed") else {
        return;
    };
    let reference = run_chunks(&mut i, &mut bi);
    let (mut t, mut bt, _) = load_translator_tier("bench_mixed", 1).unwrap();
    let got = run_chunks(&mut t, &mut bt);
    assert_eq!(got, reference);
    // With the pinned tier on (`EMU_XY_PIN=1`) its precise form runs the tails instead of
    // compiled singles.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let precise = t.pin_stats().map(|p| p.entries_precise);
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let precise: Option<u64> = None;
    match precise {
        Some(n) => assert!(n > 0, "{:?}", t.stats),
        None => assert!(t.stats.singles_compiled > 0, "{:?}", t.stats),
    }
    // The inner loop's blocks are longer than most remainders of a 5-instruction run, so
    // unchained tails took one dispatch per instruction (56764 dispatches here, 2.8 per run).
    assert!(
        t.stats.dispatches < 2 * RUNS,
        "{} dispatches in {RUNS} runs: tails do not chain ({:?})",
        t.stats.dispatches,
        t.stats
    );
}
