//! The timed translator (`docs/translator.md`, "Timed translation"): the translator with a timing
//! model charges each block its static cost (`timing::timeline`). Its contract:
//!
//! - architectural results are the interpreter's, as untimed;
//! - the cycles a program takes do not depend on which tier ran a block (tier 0, Cranelift, the
//!   pinned tier), on the tier thresholds or on budget tails;
//! - they are the interpreter's block-mode model (`MODE block`) to within what a static cost
//!   leaves out (`timing::block` module docs), and equal where nothing of that is met.
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use cpu_bf::timing::{TimingConfig, TimingModel};
use cpu_bf::translate::Translator;
use harness::*;

/// Programs under `tests/asm/interp/` that end at `END` and do not read `CYCLES` into results.
const PROGRAMS: &[&str] = &[
    "alu_dag",
    "bundle",
    "count",
    "dag",
    "divide",
    "dsp",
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
    "opts",
    "stack",
];

fn block_cfg() -> TimingConfig {
    let mut c = TimingConfig::new();
    c.block_mode = true;
    c
}

/// The cycles a program may run for (the suite's programs that loop forever stop here).
const LIMIT: u64 = 400_000;

/// Run to `END` or `LIMIT` cycles in turns of `step` cycles (one turn if `None`); the cycles
/// `run` returned, whether it halted, and the final registers but CYCLES.
fn finish(cpu: &mut dyn Cpu, bus: &mut RamBus, step: Option<u64>) -> (u64, bool, cpu_api::Regs) {
    bus.fail_from = Some(0x2fff_0000);
    let mut total = 0;
    let halted = loop {
        if total >= LIMIT {
            break false;
        }
        let b = Budget::cycles(step.unwrap_or(LIMIT - total).min(LIMIT - total));
        let (n, exit) = cpu.run(bus, b);
        total += n;
        match exit {
            Exit::Halt(HaltReason::Emulation) => break true,
            Exit::Budget => continue,
            e => panic!("unexpected exit {e:?} at pc={:#x}", cpu.regs().pc),
        }
    };
    let mut r = cpu.regs().clone();
    r.cycles = 0;
    r.cycles2 = 0;
    (total, halted, r)
}

fn timed(name: &str, tier_after: u32, pinned: bool) -> Option<(Translator, RamBus)> {
    let (mut t, bus, _) = load_translator_tier(name, tier_after)?;
    t.set_pinned(pinned);
    t.keep_timing_model(block_cfg());
    Some((t, bus))
}

#[test]
fn the_timed_translators_cycles_do_not_depend_on_the_tier() {
    for name in PROGRAMS {
        let Some((mut a, mut ba)) = timed(name, 1, false) else {
            return;
        };
        let ra = finish(&mut a, &mut ba, None);
        for (tier, pinned, step) in [
            (1, true, None),
            (3, false, None),
            (3, true, None),
            (u32::MAX, false, None),
            // short turns: every block still runs whole (no budget tails)
            (1, false, Some(7)),
            (1, true, Some(7)),
            (3, true, Some(13)),
        ] {
            let (mut b, mut bb) = timed(name, tier, pinned).unwrap();
            let rb = finish(&mut b, &mut bb, step);
            let what = format!("{name}: tier {tier} pinned {pinned} turns {step:?}");
            assert_eq!(ra.1, rb.1, "{what}: halted");
            if ra.1 {
                assert_eq!(ra.2, rb.2, "{what}: registers");
                assert_eq!(ba.log, bb.log, "{what}: bus log");
                assert_eq!(ra.0, rb.0, "{what}: cycles");
            }
        }
    }
}

/// The guest's state after a timed run of `line_map` (cached pages, stores of `CYCLES`) on
/// Cranelift's code with the code cache in `dir`, and the run's statistics.
fn cached_run(dir: Option<&std::path::Path>) -> Option<(String, cpu_bf::translate::Stats)> {
    let (mut t, mut bus) = timed("line_map", 3, false)?;
    if let Some(d) = dir {
        t.set_code_cache(d, "master").unwrap();
    }
    bus.windows = true;
    let mut total = 0;
    loop {
        assert!(total < 4_000_000, "no end by pc {:#x}", t.regs().pc);
        let (n, exit) = t.run(&mut bus, Budget::cycles(997));
        total += n;
        match exit {
            Exit::Halt(HaltReason::Emulation) => break,
            Exit::Budget => {}
            e => panic!("unexpected exit {e:?} at pc={:#x}", t.regs().pc),
        }
    }
    let end = format!(
        "{total} {} {} {:?} {:?} {:?}",
        t.tick_carry(),
        t.instructions(),
        t.regs(),
        bus.data.to_vec(),
        bus.l2.to_vec()
    );
    Some((end, t.stats))
}

/// With a timing model a filled code cache does not change when a block leaves tier 0, whose
/// `CYCLES` are not those of Cranelift's code: the run is the one without a cache.
#[test]
fn a_filled_code_cache_leaves_a_timed_run_as_it_is() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cpu-bf-timed-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let Some((want, none)) = cached_run(None) else {
        return;
    };
    let (cold, filled) = cached_run(Some(&dir)).unwrap();
    let (warm, hits) = cached_run(Some(&dir)).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(filled.cache_misses > 0, "{filled:?}");
    assert!(hits.cache_hits > 0 && hits.cache_misses == 0, "{hits:?}");
    assert!(want == cold, "an empty cache changes the run");
    assert!(want == warm, "a filled cache changes the run");
    assert_eq!(none.tier0_runs, hits.tier0_runs, "runs in tier 0");
}

#[test]
fn the_timed_translator_is_the_block_mode_model_to_within_its_static_costs() {
    let mut worst = (0.0f64, "");
    for name in PROGRAMS {
        let Some((mut t, mut bt)) = timed(name, 1, true) else {
            return;
        };
        let (mut i, mut bi, _) = load(name).unwrap();
        i.set_timing_model(TimingModel::new(block_cfg()));
        let rt = finish(&mut t, &mut bt, None);
        let ri = finish(&mut i, &mut bi, None);
        if !(rt.1 && ri.1) {
            continue;
        }
        assert_eq!(rt.2, ri.2, "{name}: registers");
        assert_eq!(bt.log, bi.log, "{name}: bus log");
        let d = rt.0.abs_diff(ri.0) as f64 / ri.0 as f64;
        eprintln!(
            "{name}: timed {} block-mode model {} ({:+.2}%)",
            rt.0,
            ri.0,
            100.0 * (rt.0 as f64 / ri.0 as f64 - 1.0)
        );
        if d > worst.0 {
            worst = (d, name);
        }
    }
    assert!(
        worst.0 < 0.05,
        "{}: {:.2}% from the block-mode model",
        worst.1,
        100.0 * worst.0
    );
}

#[test]
fn straight_line_code_costs_what_the_model_charges() {
    // No hazard across a block boundary, no dynamic cost: equal to the cycle.
    // `bundle`'s two loads share an L1 sub-bank (D-SUBBANK): with the data-side model built, the
    // model charges the collision, which the timed translator leaves out (L1 data accesses
    // are not priced, `translate/timed.rs`).
    let names: &[&str] = if cfg!(feature = "timing-data") {
        &["alu_dag", "dag", "divide", "flags", "stack"]
    } else {
        &["alu_dag", "bundle", "dag", "divide", "flags", "stack"]
    };
    for &name in names {
        let Some((mut t, mut bt)) = timed(name, 1, true) else {
            return;
        };
        let (mut i, mut bi, _) = load(name).unwrap();
        i.set_timing_model(TimingModel::new(block_cfg()));
        let rt = finish(&mut t, &mut bt, None);
        let ri = finish(&mut i, &mut bi, None);
        assert!(rt.1 && ri.1, "{name} halts");
        assert_eq!(rt.0, ri.0, "{name}");
    }
}

#[test]
fn an_untimed_translator_is_unchanged() {
    for name in PROGRAMS {
        let Some((mut a, mut ba, _)) = load_translator(name) else {
            return;
        };
        let (mut i, mut bi, _) = load(name).unwrap();
        let ra = finish(&mut a, &mut ba, None);
        let ri = finish(&mut i, &mut bi, None);
        assert_eq!(ra, ri, "{name}");
        assert_eq!(ba.log, bi.log, "{name}");
    }
}

/// A timed translator (compiling at once, pinned where there is a pinned tier) with `code` at
/// `CODE_BASE` and its PC there, needing no toolchain; the word at `DATA_BASE` points to itself.
fn timed_code(code: &[u16]) -> (Translator, RamBus) {
    let mut bus = RamBus::new();
    bus.write_mem(CODE_BASE, &bytes(code));
    bus.write_mem(DATA_BASE, &DATA_BASE.to_le_bytes());
    let mut t = Translator::new();
    t.set_tier_after(1);
    t.set_pinned(true);
    t.keep_timing_model(block_cfg());
    t.reset(CODE_BASE);
    (t, bus)
}

fn bytes(code: &[u16]) -> Vec<u8> {
    code.iter().flat_map(|p| p.to_le_bytes()).collect()
}

/// The program run to its end, and run for `first` cycles, put into a snapshot and restored into
/// a new translator that has run nothing (as a fresh process): both totals.
fn whole_and_restored(code: &[u16], set: &dyn Fn(&mut dyn Cpu), first: u64) -> (u64, u64) {
    let (mut a, mut ba) = timed_code(code);
    set(&mut a);
    let whole = finish(&mut a, &mut ba, None);
    assert!(whole.1, "halts");
    let (mut b, mut bb) = timed_code(code);
    set(&mut b);
    let (n, exit) = b.run(&mut bb, Budget::cycles(first));
    assert_eq!(exit, Exit::Budget);
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();
    let (mut c, _) = timed_code(code);
    c.restore(&mut snap.as_slice()).unwrap();
    let rest = finish(&mut c, &mut bb, None);
    assert!(rest.1, "halts after the restore");
    assert_eq!(whole.2, rest.2, "registers");
    (whole.0, n + rest.0)
}

/// `LSETUP (+4, bottom) LC0 = P2`.
const fn lsetup_p2(bottom: u16) -> [u16; 2] {
    [0xe0a2, 0x2000 | (bottom / 2)]
}
const NOP: u16 = 0x0000;
/// `EMUEXCPT`, the programs' end.
const END: u16 = 0x0025;

/// The clock the stores' buffer drains by goes on in a process that restores a snapshot: a loop
/// whose stores to L2 are far enough apart never to wait costs the same there.
#[cfg(feature = "timing-data")]
#[test]
fn a_restored_models_clock_goes_on() {
    let body = 64u16;
    let mut code = lsetup_p2(4 + 2 * body).to_vec();
    code.push(0x9208); // [P1++] = R0
    code.extend(std::iter::repeat_n(NOP, usize::from(body)));
    code.push(END);
    let (whole, parts) = whole_and_restored(
        &code,
        &|c| {
            c.regs_mut().p[1] = L2_BASE;
            c.regs_mut().p[2] = 2000;
        },
        60_000,
    );
    assert_eq!(whole, parts);
}

/// A state inside a loop of one block: the translator that restores it has not seen the loop's
/// `LSETUP`, and still charges the stall each pass takes from the pass before.
#[test]
fn a_loop_restored_inside_costs_what_it_did() {
    let l = lsetup_p2(6);
    // P1 = [P1] at the bottom: the next pass's load waits for it
    let code = [l[0], l[1], NOP, 0x9149, END];
    let (whole, parts) = whole_and_restored(
        &code,
        &|c| {
            c.regs_mut().p[1] = DATA_BASE;
            c.regs_mut().p[2] = 1000;
        },
        500,
    );
    assert_eq!(whole, parts);
}

/// `LSETUPLEZ (+6, +8) LC0 = P2` with a count of 0 or less skips its loop: none of the costs of
/// a loop that runs, as the model charges it.
#[test]
fn a_skipped_lsetuplez_costs_what_the_model_charges() {
    let code = [0xe0a3, 0x2804, NOP, NOP, NOP, END];
    for count in [0, -1i32, i32::MIN] {
        let (mut t, mut bt) = timed_code(&code);
        t.regs_mut().p[2] = count as u32;
        let mut bi = RamBus::new();
        bi.write_mem(CODE_BASE, &bytes(&code));
        let mut i = cpu_bf::interp::Interp::new();
        i.set_timing_model(TimingModel::new(block_cfg()));
        i.reset(CODE_BASE);
        i.regs_mut().p[2] = count as u32;
        let rt = finish(&mut t, &mut bt, None);
        let ri = finish(&mut i, &mut bi, None);
        assert!(rt.1 && ri.1, "{count}: halts");
        assert_eq!(rt.2, ri.2, "{count}: registers");
        assert_eq!(rt.0, ri.0, "{count}: cycles");
    }
}

/// `JUMP.S 0`, a loop of one instruction.
const SPIN: u16 = 0x2000;

/// A timed translator spinning in IVG15 at `CODE_BASE` with IVG14 unmasked and latched, its
/// handler (spinning too) at the address returned.
fn irq_pending() -> (Translator, RamBus, u32) {
    let handler = CODE_BASE + 0x40;
    let (mut t, mut bus) = timed_code(&[SPIN]);
    bus.write_mem(handler, &bytes(&[SPIN]));
    t.interp_mut().cec_mut().evt[14] = handler;
    let r = t.regs_mut();
    r.ipend = 1 << 15;
    r.imask |= 1 << 14;
    r.ilat |= 1 << 14;
    (t, bus, handler)
}

/// An interrupt taken with fewer cycles left than its entry costs (EVT-IRQ-ENTRY): the entry is
/// charged past the run's end and the run ends there, at the handler, without running any of
/// it (the remaining budget once underflowed: a panic in a debug build, and in a release build
/// a dispatch given the most cycles one may have). The runs after go on with their own limits.
#[test]
fn an_interrupt_entry_past_the_runs_end_ends_the_run() {
    let entry = TimingModel::new(block_cfg()).interrupt_entry();
    assert!(entry > 1);
    for budget in [1, entry / 2, entry - 1, entry] {
        let (mut t, mut bus, handler) = irq_pending();
        let (n, exit) = t.run(&mut bus, Budget::cycles(budget));
        assert_eq!(exit, Exit::Budget, "budget {budget}");
        assert_eq!(t.regs().pc, handler, "budget {budget}: the event is taken");
        assert_ne!(t.regs().ipend & (1 << 14), 0, "budget {budget}: in IVG14");
        assert_eq!(
            n, entry,
            "budget {budget}: the run ends right after the entry"
        );
        // The handler runs on in runs of one cycle: each charges at least its cycle and no
        // more than one pass of the loop (a block runs whole on any cycle left).
        for _ in 0..50 {
            let (n, exit) = t.run(&mut bus, Budget::cycles(1));
            assert_eq!(exit, Exit::Budget);
            assert!(
                (1..=8).contains(&n),
                "budget {budget}: a run of one cycle charged {n}"
            );
            assert_eq!(t.regs().pc, handler);
        }
    }
}

/// With room for the entry the run goes on into the handler, as before.
#[test]
fn an_interrupt_entry_inside_the_run_goes_on() {
    let entry = TimingModel::new(block_cfg()).interrupt_entry();
    let (mut t, mut bus, handler) = irq_pending();
    let (n, exit) = t.run(&mut bus, Budget::cycles(entry + 40));
    assert_eq!(exit, Exit::Budget);
    assert_eq!(t.regs().pc, handler);
    assert!((entry + 40..entry + 48).contains(&n), "charged {n}");
}
