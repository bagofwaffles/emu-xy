//! Guest instruction rate of the interpreter on the benchmark programs of `tests/asm/interp`;
//! ignored by default, run with `--ignored --nocapture`.
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use harness::*;

fn bench(name: &str) {
    let Some((mut cpu, mut bus, _)) = load(name) else {
        return;
    };
    let t = std::time::Instant::now();
    let (n, exit) = cpu.run(&mut bus, Budget::instructions(200_000_000));
    let dt = t.elapsed().as_secs_f64();
    assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
    eprintln!(
        "{name}: {n} instructions in {dt:.2} s = {:.1} M instructions/s",
        n as f64 / dt / 1e6
    );
}

#[test]
#[ignore]
fn tight_loop() {
    bench("bench_tight");
}

#[test]
#[ignore]
fn mixed() {
    bench("bench_mixed");
}
