//! The timing model end to end: the boot chain (functional ROM, spiboot, the bootloader's
//! INIT stage and hand-over, as `crates/cpu-bf/tests/interp_boot.rs` runs it) on the
//! interpreter with the timing model on, reporting what the guest's own `CYCLES` reads see.
//!
//! The comparison with the reference boot emulator's time policy (`crates/devices/src/time.rs`: 40
//! cycles per MMR read, 20 per `CYCLES` read, 400,000 per `IDLE`) is a sanity band only. That
//! policy is a device-ordering device for the bootloader project's differential runs, not a timing
//! model; it is not an oracle for cycles, and neither number is calibrated: the model's band is
//! "unknown until measured on hardware" (`docs/timing_model.md`). What is asserted is the model's
//! own consistency (cycles per instruction between 1 and the dearest documented single instruction
//! cost, 14 for a push or pop of 14 registers, p. 4-6; `CYCLES` never running backwards between
//! reads at the same site; every call the profile opened closed again or is still live on the
//! guest's stack).
//!
//! Needs `$OPXY_IMAGES/opxy_flash.bin`; reports itself SKIPPED otherwise.

use std::path::PathBuf;

use cli::cost::{run_boot, Options};
use cpu_bf::timing::RuleId;
use devices::time::TimePolicy;

fn images_dir() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    d.join("opxy_flash.bin").is_file().then_some(d)
}

#[test]
fn boot_path_cycles_reads_under_the_model() {
    let Some(images) = images_dir() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin");
        return;
    };
    let ns: u64 = std::env::var("TIMING_BOOT_NS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400_000_000);
    let r = run_boot(&images, ns, Some(2), &Options::default()).expect("boot run");
    assert_eq!(
        r.kernel_done, 2,
        "spiboot's and the bootloader's streams booted"
    );
    let s = r.model.stats();
    let p = r.model.profile().expect("profiling on");
    let cpi = s.cycles as f64 / s.insns as f64;
    eprintln!(
        "boot under the model: {} instructions, {} cycles ({cpi:.3} per instruction), {} ns of board time",
        s.insns, s.cycles, r.now_ns
    );
    assert!(
        (1.0..=14.0).contains(&cpi),
        "cycles per instruction {cpi} outside [1, 14]"
    );
    eprintln!(
        "calls still open at the stop: {} (ROM-served calls close at their return address)",
        p.depth()
    );
    assert!(p.depth() < 64, "the profile's call stack does not balance");
    // CYCLES reads at one site never go backwards (the counter is written only by the guest).
    let mut last: std::collections::BTreeMap<u32, u64> = Default::default();
    for &(pc, v) in &p.cycles_reads {
        if let Some(prev) = last.insert(pc, v) {
            assert!(v >= prev, "CYCLES read at {pc:#x} went from {prev} to {v}");
        }
    }
    let reads = p.cycles_reads_total;
    eprintln!("guest CYCLES/CYCLES2 reads: {reads}");
    if let (Some(first), Some(lastv)) = (p.cycles_reads.first(), p.cycles_reads.last()) {
        eprintln!(
            "  first {:#x} -> {}, last {:#x} -> {}: {} model cycles between them",
            first.0,
            first.1,
            lastv.0,
            lastv.1,
            lastv.1.saturating_sub(first.1)
        );
    }
    // Per-site deltas between consecutive reads: the guest's own measurement of its loop.
    let mut deltas: std::collections::BTreeMap<u32, Vec<u64>> = Default::default();
    let mut prev: std::collections::BTreeMap<u32, u64> = Default::default();
    for &(pc, v) in &p.cycles_reads {
        if let Some(q) = prev.insert(pc, v) {
            deltas.entry(pc).or_default().push(v - q);
        }
    }
    for (pc, d) in &deltas {
        let mut sorted = d.clone();
        sorted.sort_unstable();
        eprintln!(
            "  site {pc:#x}: {} intervals, model cycles min {} median {} max {}",
            d.len(),
            sorted[0],
            sorted[sorted.len() / 2],
            sorted[sorted.len() - 1]
        );
    }
    // The reference policy's time over the same run, from its inputs.
    let pol = TimePolicy::new();
    let refboot = reads * pol.cycles_read_cycles
        + r.mmr_reads * pol.mmr_read_cycles
        + r.idles * pol.idle_cycles;
    eprintln!(
        "the reference time policy over the same run (sanity band only, not an oracle): {reads} CYCLES reads x {} + {} bus MMR reads x {} + {} IDLEs x {} = {refboot} cycles; the model: {} cycles (ratio {:.2})",
        pol.cycles_read_cycles,
        r.mmr_reads,
        pol.mmr_read_cycles,
        r.idles,
        pol.idle_cycles,
        s.cycles,
        s.cycles as f64 / refboot.max(1) as f64
    );
    eprintln!(
        "unknown rules that applied (charged 0): {}",
        cpu_bf::timing::RULES
            .iter()
            .filter(|x| x.value.is_none()
                && x.status == cpu_bf::timing::CalibrationStatus::Unknown
                && s.rule_hits[x.id as usize] > 0)
            .map(|x| format!("{} x{}", x.key, s.rule_hits[x.id as usize]))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert!(s.rule_hits[RuleId::Uncond as usize] + s.rule_hits[RuleId::Rts as usize] > 0);
}
