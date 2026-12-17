//! Guest instruction rate of the translator (and the interpreter beside it) on the benchmark
//! programs of `tests/asm/interp` and on the bootloader's boot path; ignored by default, run with
//! `cargo test --release -p cpu-bf --test translate_bench -- --ignored --nocapture`.
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use harness::*;

/// `WP12_BENCH_TIER=translator|interpreter` runs one tier only; `WP12_BENCH_REPS` the repeats
/// (for sampling a profile).
fn skip(translator: bool) -> bool {
    match std::env::var("WP12_BENCH_TIER").ok().as_deref() {
        Some("translator") => !translator,
        Some("interpreter") => translator,
        _ => false,
    }
}

fn reps() -> usize {
    std::env::var("WP12_BENCH_REPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
}

fn bench(name: &str, translator: bool) {
    bench_on(name, translator, false);
}

/// As [`bench`]; `windows` gives the translator the bus's RAM windows (as the board does), so
/// loads and stores hit its memory map instead of calling out.
fn bench_on(name: &str, translator: bool, windows: bool) {
    if skip(translator) {
        return;
    }
    let (mut cpu, mut bus): (Box<dyn Cpu>, RamBus) = if translator {
        let Some((c, b, _)) = load_translator(name) else {
            return;
        };
        (Box::new(c), b)
    } else {
        let Some((c, b, _)) = load(name) else {
            return;
        };
        (Box::new(c), b)
    };
    bus.windows = windows;
    let mut best = f64::MAX;
    let mut count = 0;
    for _ in 0..reps() {
        cpu.reset(CODE_BASE);
        cpu.regs_mut().sp = STACK_TOP;
        cpu.regs_mut().fp = STACK_TOP;
        let t = std::time::Instant::now();
        let (n, exit) = cpu.run(&mut bus, Budget::instructions(200_000_000));
        let dt = t.elapsed().as_secs_f64();
        assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
        best = best.min(dt);
        count = n;
    }
    // With the pinned tier on: the instructions it ran on the interpreter (call-outs).
    let pin = cpu
        .as_any()
        .downcast_ref::<cpu_bf::translate::Translator>()
        .and_then(|t| t.pin_stats())
        .map(|p| {
            format!(
                ", pinned call-outs {} of {} executed",
                p.callouts, p.executed
            )
        })
        .unwrap_or_default();
    eprintln!(
        "{name} [{}]: {count} instructions, best of 3 {best:.3} s = {:.1} M instructions/s{pin}",
        if translator {
            "translator"
        } else {
            "interpreter"
        },
        count as f64 / best / 1e6
    );
}

#[test]
#[ignore]
fn tight_loop() {
    bench("bench_tight", true);
    bench("bench_tight", false);
}

#[test]
#[ignore]
fn mixed() {
    bench("bench_mixed", true);
    bench("bench_mixed", false);
}

/// A 16-tap FIR loop of accumulator-only MACs bundled with two loads.
#[test]
#[ignore]
fn fir() {
    bench_on("bench_fir", true, true);
    bench_on("bench_fir", false, true);
}

/// The bootloader's boot path: the ROM model boots spiboot and the bootloader from
/// `$OPXY_IMAGES/opxy_flash.bin` (as `translate_boot.rs`), then the bootloader runs on for a
/// fixed guest time (`WP12_BENCH_NS`, default 20 ms), on each tier. Skipped without the image.
fn boot_bench(translator: bool) {
    use bus::{CoreId, Machine, MemoryMap, SystemBus};
    if skip(translator) {
        return;
    }
    use devices::bootloader::{install, Config};
    use rom::{Rom, RomCore, RomModel, ENTRY_RESET};
    let Some(images) = std::env::var_os("OPXY_IMAGES").map(std::path::PathBuf::from) else {
        eprintln!("SKIPPED: OPXY_IMAGES is not set");
        return;
    };
    if !images.join("opxy_flash.bin").is_file() {
        eprintln!("SKIPPED: no opxy_flash.bin");
        return;
    }
    let flash = std::fs::read(images.join("opxy_flash.bin")).unwrap();
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    install(
        &mut bus,
        Config {
            flash,
            ..Config::new()
        },
    )
    .unwrap();
    let rom = Rom::select(Some(&images), RomModel::new()).unwrap();
    let cpu: Box<dyn Cpu> = if translator {
        Box::new(cpu_bf::translate::Translator::new())
    } else {
        Box::new(cpu_bf::interp::Interp::new())
    };
    let mut core = rom.attach(cpu, &mut bus).unwrap();
    core.reset(ENTRY_RESET);
    let mut m = Machine::new(10_000);
    let id = m.add_core(core, bus, 400_000_000);
    m.reset_devices();
    let limit: u64 = std::env::var("WP12_BENCH_NS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000_000);
    let t = std::time::Instant::now();
    let progress = m.run_until(limit);
    let dt = t.elapsed().as_secs_f64();
    let rc = m.cpu(id).as_any().downcast_ref::<RomCore>().unwrap();
    let (n, stats) = if translator {
        let tr = rc
            .inner()
            .as_any()
            .downcast_ref::<cpu_bf::translate::Translator>()
            .unwrap();
        (tr.instructions(), format!("{:?}", tr.stats))
    } else {
        let i = rc
            .inner()
            .as_any()
            .downcast_ref::<cpu_bf::interp::Interp>()
            .unwrap();
        (i.instructions(), String::new())
    };
    eprintln!(
        "boot path [{}]: {n} instructions in {dt:.3} s = {:.1} M instructions/s over {limit} ns of guest time ({progress:?}, pc {:#x}) {stats}",
        if translator { "translator" } else { "interpreter" },
        n as f64 / dt / 1e6,
        rc.inner().regs().pc
    );
}

#[test]
#[ignore]
fn boot_path() {
    boot_bench(true);
    boot_bench(false);
}
