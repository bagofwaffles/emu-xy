//! Invalidation of translated code (`docs/translator.md`): by the core's own stores
//! (the write barrier in the store helper) and by writes behind the core's back reported through
//! `Cpu::invalidate` (DMA, the ROM model loading a stream). The negative control shows the
//! protocol is needed: without the call the translator runs the stale translation.
//!
//! The wait-loop fast-forward (`docs/wait-loops.md`) is off in these tests: they watch the
//! translator's own counters and a stale translation running, which a witness trip, run on the
//! interpreter from memory, would run past. `tests/wait_loops.rs` covers code changed behind the
//! core's back with the fast-forward on
//! (`a_ram_poll_whose_code_changes_between_turns_runs_as_on_the_interpreter`).
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use cpu_bf::translate::Translator;
use cpu_bf::waitloop::Mode;
use harness::*;

// These tests watch the translator's own mechanisms (the store barrier, the code cache, the page
// map, the interpreted tier) through its counters and through a stale translation running, which
// a wait-loop witness would run past on the interpreter: the fast-forward is off here
// (`tests/wait_loops.rs` covers it, including code changed behind the core's back).
fn load_translator(name: &str) -> Option<(Translator, RamBus, Program)> {
    load_translator_tier(name, 1)
}

fn load_translator_tier(name: &str, tier_after: u32) -> Option<(Translator, RamBus, Program)> {
    harness::load_translator_tier(name, tier_after).map(|(mut t, b, p)| {
        t.set_wait_loops(Mode::Off);
        (t, b, p)
    })
}

#[test]
fn a_store_into_translated_code_drops_the_translation() {
    smc_case(1);
}

/// The same store while the patched routine is still in the interpreted tier (never compiled):
/// the store barrier drops its cached decode.
#[test]
fn a_store_into_code_in_the_interpreted_tier_drops_the_block() {
    smc_case(u32::MAX);
}

fn smc_case(tier_after: u32) {
    let Some((mut cpu, mut bus, _)) = load_translator_tier("smc", tier_after) else {
        return;
    };
    let n = run_to_end(&mut cpu, &mut bus, 1_000);
    assert_eq!(
        cpu.regs().r[3],
        3,
        "the patched routine ran its new instruction"
    );
    assert_eq!(cpu.regs().r[4], 0x55);
    assert!(
        cpu.stats.invalidations >= 1,
        "the store barrier fired: {:?}",
        cpu.stats
    );
    // The interpreter agrees (the parity test also covers this program).
    let (mut i, mut bi, _) = load("smc").unwrap();
    let ni = run_to_end(&mut i, &mut bi, 1_000);
    assert_eq!((n, i.regs()), (ni, cpu.regs()));
}

/// The persistent code cache: the patched routine's new translation is not mistaken for
/// the stored old one, cold (both versions compiled and stored in one run) and warm (both
/// installed from the cache).
#[test]
fn a_store_into_translated_code_drops_the_translation_with_the_code_cache() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    let dir = cache_dir("smc");
    for warm in [false, true] {
        let Some((mut cpu, mut bus, _)) = load_translator("smc") else {
            return;
        };
        cpu.set_code_cache(&dir, "master").unwrap();
        let n = run_to_end(&mut cpu, &mut bus, 1_000);
        assert_eq!((cpu.regs().r[3], cpu.regs().r[4]), (3, 0x55));
        let (mut i, mut bi, _) = load("smc").unwrap();
        let ni = run_to_end(&mut i, &mut bi, 1_000);
        assert_eq!((n, i.regs()), (ni, cpu.regs()));
        let st = cpu.stats;
        assert!(st.invalidations >= 1, "{st:?}");
        if warm {
            assert_eq!(
                (st.cache_hits, st.cache_misses),
                (st.blocks_compiled, 0),
                "{st:?}"
            );
        } else {
            assert!(
                st.cache_misses >= 2,
                "both versions of `target` compiled: {st:?}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A guest byte changed between two runs (a relink, `docs/translator.md`): the block holding it
/// misses and is compiled, the others hit, and the run is the interpreter's on the new bytes.
#[test]
fn a_changed_guest_byte_misses_the_code_cache() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    let dir = cache_dir("edit");
    let Some((mut cpu, mut bus, prog)) = load_translator("smc") else {
        return;
    };
    cpu.set_code_cache(&dir, "master").unwrap();
    run_to_end(&mut cpu, &mut bus, 1_000);
    let cold = cpu.stats;
    drop(cpu);
    // `patch: R1 = 1` becomes `R1 = 3` (CompI2opD, PRM p. 8-252: the 7-bit immediate in bits
    // 9:3), as a rebuilt image would have it.
    let at = prog.sym("patch");
    let edit = |bus: &mut RamBus| {
        let mut w = [0u8; 2];
        w.copy_from_slice(&prog.bytes[(at - CODE_BASE) as usize..][..2]);
        let v = u16::from_le_bytes(w) + (2 << 3);
        bus.write_mem(at, &v.to_le_bytes());
    };
    let (mut cpu, mut bus, _) = load_translator("smc").unwrap();
    edit(&mut bus);
    cpu.set_code_cache(&dir, "master").unwrap();
    let n = run_to_end(&mut cpu, &mut bus, 1_000);
    let (mut i, mut bi, _) = load("smc").unwrap();
    edit(&mut bi);
    let ni = run_to_end(&mut i, &mut bi, 1_000);
    assert_eq!((n, i.regs()), (ni, cpu.regs()));
    assert_eq!(cpu.regs().r[3], 5, "R1 = 3, then the patched R1 = 2");
    let st = cpu.stats;
    assert!(st.cache_misses >= 1, "the edited block missed: {st:?}");
    assert!(st.cache_hits >= 1, "the unchanged blocks hit: {st:?}");
    assert!(
        st.cache_hits < cold.blocks_compiled,
        "{st:?} after {cold:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Promotion on a hit at first sight (`docs/translator.md`): with the tier threshold out of
/// reach, a block the code cache holds is installed on its first dispatch and never runs in tier
/// 0; with an empty cache, or a block whose bytes changed since it was stored (its start is in
/// the cache, its key is not), the block stays in tier 0. Every run is the interpreter's.
#[test]
fn a_cached_block_is_installed_at_first_sight_and_an_uncached_one_is_not() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    let dir = cache_dir("first");
    let empty = cache_dir("first-empty");
    let Some((mut cpu, mut bus, prog)) = load_translator("smc") else {
        return;
    };
    // Cold, compiling on the first dispatch: every block (both versions of `target`) stored.
    cpu.set_code_cache(&dir, "master").unwrap();
    run_to_end(&mut cpu, &mut bus, 1_000);
    assert!(cpu.stats.cache_misses >= 2, "{:?}", cpu.stats);
    drop(cpu);
    // `patch: R1 = 1` becomes `R1 = 3`, as in `a_changed_guest_byte_misses_the_code_cache`.
    let at = prog.sym("patch");
    let edit = |bus: &mut RamBus| {
        let mut w = [0u8; 2];
        w.copy_from_slice(&prog.bytes[(at - CODE_BASE) as usize..][..2]);
        let v = u16::from_le_bytes(w) + (2 << 3);
        bus.write_mem(at, &v.to_le_bytes());
    };
    for (cache, edited) in [(&dir, false), (&empty, false), (&dir, true)] {
        let (mut cpu, mut bus, _) = load_translator_tier("smc", u32::MAX).unwrap();
        // The cache is the Cranelift tier's: the pinned tier would take every block at its
        // second dispatch instead.
        cpu.set_pinned(false);
        let (mut i, mut bi, _) = load("smc").unwrap();
        if edited {
            edit(&mut bus);
            edit(&mut bi);
        }
        cpu.set_code_cache(cache, "master").unwrap();
        let n = run_to_end(&mut cpu, &mut bus, 1_000);
        let ni = run_to_end(&mut i, &mut bi, 1_000);
        assert_eq!((n, i.regs()), (ni, cpu.regs()));
        let st = cpu.stats;
        let tag = format!("empty {} edited {edited}: {st:?}", cache == &empty);
        // Nothing is compiled at this threshold: every installed block is a first-sight hit.
        assert_eq!(st.cache_misses, 0, "{tag}");
        assert_eq!(
            (st.cache_hits, st.cache_hits_first),
            (st.blocks_compiled, st.blocks_compiled),
            "{tag}"
        );
        if cache == &empty {
            // No start in the cache: no block keyed, all in tier 0.
            assert_eq!((st.blocks_compiled, st.cache_first_misses), (0, 0), "{tag}");
            assert!(st.tier0_runs > 0, "{tag}");
        } else if edited {
            // The edited `target` was keyed at first sight, missed and ran in tier 0; the
            // unchanged blocks were installed.
            assert!(st.cache_first_misses >= 1, "{tag}");
            assert!(st.tier0_runs >= 1, "{tag}");
            assert!(st.cache_hits_first >= 1, "{tag}");
        } else {
            assert!(st.blocks_compiled >= 2, "{tag}");
            assert_eq!((st.tier0_runs, st.cache_first_misses), (0, 0), "{tag}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
}

fn cache_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("cpu-bf-smc-cache-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// A counting loop whose body is translated, then rewritten "by DMA" (bytes written into the
/// bus's RAM directly) and reported with `invalidate`.
fn dma_case(report: bool, tier_after: u32) -> (u32, u64) {
    let Some((mut cpu, mut bus, prog)) = load_translator_tier("count", tier_after) else {
        return (u32::MAX, 0);
    };
    // Run long enough for the loop to be translated (or decoded, in the interpreted tier) and
    // executed.
    let (n, exit) = cpu.run(&mut bus, Budget::instructions(1_000));
    assert_eq!(exit, Exit::Budget);
    if tier_after == 1 {
        assert!(cpu.stats.blocks_compiled >= 1);
    } else {
        assert!(cpu.stats.tier0_runs >= 1, "{:?}", cpu.stats);
    }
    // Overwrite the loop's first instruction with the END marker (EMUEXCPT, 0x0025) as a DMA
    // engine would, through the RAM and not the core.
    let top = prog.sym("again");
    bus.write_mem(top, &0x0025u16.to_le_bytes());
    if report {
        cpu.invalidate(top, top + 2);
    }
    let (m, exit) = cpu.run(&mut bus, Budget::instructions(1_000));
    let halted = exit == Exit::Halt(HaltReason::Emulation);
    (u32::from(halted), n + m)
}

#[test]
fn dma_into_code_reported_through_invalidate_takes_effect() {
    let (halted, _) = dma_case(true, 1);
    if halted == u32::MAX {
        return;
    }
    assert_eq!(
        halted, 1,
        "the rewritten instruction executed after `invalidate`"
    );
}

#[test]
fn negative_control_without_invalidate_the_stale_translation_runs() {
    let (halted, _) = dma_case(false, 1);
    if halted == u32::MAX {
        return;
    }
    assert_eq!(
        halted, 0,
        "without `invalidate` the translator keeps executing the old bytes (the protocol is load-bearing)"
    );
}

/// DMA into a loop still in the interpreted tier: `invalidate` drops its cached decode, and
/// without it the stale decode runs.
#[test]
fn dma_into_code_in_the_interpreted_tier_follows_the_protocol() {
    let (halted, _) = dma_case(true, u32::MAX);
    if halted == u32::MAX {
        return;
    }
    assert_eq!(
        halted, 1,
        "the rewritten instruction executed after `invalidate`"
    );
    assert_eq!(
        dma_case(false, u32::MAX).0,
        0,
        "the stale decode ran without `invalidate`"
    );
}

#[test]
fn restore_drops_translations_and_continues_identically() {
    let Some((mut a, mut ba, _)) = load_translator("loop_nested") else {
        return;
    };
    let (mut b, mut bb, _) = load("loop_nested").unwrap();
    let (na, ea) = a.run(&mut ba, Budget::instructions(13));
    let (nb, eb) = b.run(&mut bb, Budget::instructions(13));
    assert_eq!((na, ea), (nb, eb));
    let mut snap = Vec::new();
    a.snapshot(&mut snap).unwrap();
    let mut snap_i = Vec::new();
    b.snapshot(&mut snap_i).unwrap();
    assert_eq!(
        snap, snap_i,
        "snapshots are byte-identical between the tiers"
    );
    let mut c = Translator::new();
    c.set_wait_loops(Mode::Off);
    c.restore(&mut snap.as_slice()).unwrap();
    let (nc, ec) = c.run(&mut ba, Budget::instructions(100_000));
    let (nb2, eb2) = b.run(&mut bb, Budget::instructions(100_000));
    assert_eq!((nc, ec), (nb2, eb2));
    assert_eq!(c.regs(), b.regs());
    assert_eq!(ba.data, bb.data);
}

/// The translator's page-flag map after `window` has set bits and been stopped
/// part-way: a change the map caches must reach the next access as it reaches the interpreter's.
/// With `disturbs`, the change must also make the run end otherwise than undisturbed.
fn map_case(disturbs: bool, change: impl Fn(&mut dyn Cpu, &mut RamBus)) {
    let Some((mut a, mut ba, _)) = load_translator("window") else {
        return;
    };
    let (mut b, mut bb, _) = load("window").unwrap();
    ba.windows = true;
    bb.windows = true;
    let (na, ea) = a.run(&mut ba, Budget::instructions(150));
    let (nb, eb) = b.run(&mut bb, Budget::instructions(150));
    assert_eq!((na, ea), (nb, eb));
    assert!(a.stats.map_fills > 0, "no map bits set");
    change(&mut a, &mut ba);
    change(&mut b, &mut bb);
    let (na, ea) = a.run(&mut ba, Budget::instructions(100_000));
    let (nb, eb) = b.run(&mut bb, Budget::instructions(100_000));
    assert_eq!((na, ea), (nb, eb));
    assert_eq!(a.regs(), b.regs());
    assert_eq!(ba.data, bb.data);
    assert_eq!(ba.l2, bb.l2);
    if disturbs {
        assert_ne!(a.regs().r[7], 8, "the change had no effect");
    } else {
        assert_eq!(eb, Exit::Halt(HaltReason::Emulation));
    }
}

fn mmu(cpu: &mut dyn Cpu) -> &mut cpu_bf::interp::cplb::Mmu {
    let any = cpu.as_any_mut();
    if any.is::<cpu_bf::translate::Translator>() {
        let t = any.downcast_mut::<cpu_bf::translate::Translator>().unwrap();
        t.interp_mut().mmu_mut()
    } else {
        any.downcast_mut::<cpu_bf::interp::Interp>()
            .unwrap()
            .mmu_mut()
    }
}

/// `L1DM_DCTL.ENCPLB` set (bit 1, `interp/cplb.rs`) with no valid DCPLB: every data access is
/// a CPLB miss, accesses the map had certified included.
#[test]
fn enabling_dcplbs_reaches_accesses_the_map_had_certified() {
    map_case(true, |cpu, _| mmu(cpu).write(0x1fc0_0004, 1 << 1));
}

/// The bus's memory moves between runs (new window pointers, a new arena): the map's bits and
/// the old arena must not be used. The old memory is kept alive so a stale store would land
/// there and show as a difference.
#[test]
fn a_moved_window_is_not_reached_through_old_entries() {
    map_case(false, |_, bus| {
        bus.move_memories();
    });
}

/// A program on both tiers with the RAM windows offered, to its end; the translator's state,
/// registers and memory must equal the interpreter's. Returns the translator.
fn map_pair(name: &str, setup: impl Fn(&mut dyn Cpu)) -> Option<cpu_bf::translate::Translator> {
    let (mut a, mut ba, _) = load_translator(name)?;
    let (mut b, mut bb, _) = load(name).unwrap();
    ba.windows = true;
    bb.windows = true;
    setup(&mut a);
    setup(&mut b);
    let na = run_to_end(&mut a, &mut ba, 100_000);
    let nb = run_to_end(&mut b, &mut bb, 100_000);
    assert_eq!(na, nb, "{name}");
    assert_eq!(a.regs(), b.regs(), "{name}");
    assert_eq!(ba.data, bb.data, "{name}");
    assert_eq!(ba.l2, bb.l2, "{name}");
    Some(a)
}

/// L1 data given to the cache (`L1DM_DCTL.CFG`) faults on both tiers, also where translated code
/// had those pages on its map as SRAM before the CFG write (PRM pp. 7-12/7-13; `l1_cache.s`).
/// CPLBs are off throughout: "irrespective of the CPLB setting".
#[test]
fn a_cfg_write_takes_cached_l1_off_the_map_and_both_tiers_fault() {
    const CACHE: u32 = 0x1180_4000;
    let Some((mut a, mut ba, _)) = load_translator("l1_cache") else {
        return;
    };
    let (mut b, mut bb, _) = load("l1_cache").unwrap();
    ba.windows = true;
    bb.windows = true;
    let na = run_to_end(&mut a, &mut ba, 100_000);
    let nb = run_to_end(&mut b, &mut bb, 100_000);
    assert_eq!(na, nb);
    assert_eq!(a.regs(), b.regs());
    assert_eq!(ba.data, bb.data);
    let r = a.regs();
    assert_eq!(r.r[4], 16 * 0x1234, "SRAM before the CFG write");
    assert_eq!(
        r.r[7], 3,
        "the load, the store, and the load after ENX went off"
    );
    assert_eq!(r.r[3], 0x1234, "ENX lets the load through");
    assert_eq!(r.r[1], 0x1234, "CFG = 0 is SRAM again");
    assert_eq!(
        ba.read_u32(CACHE),
        0x1234,
        "the faulting store wrote nothing"
    );
    // EXCAUSE, RETX, DSTAT, fault address per exception (PRM Table 4-12, Table 7-26, Table 7-23):
    // supervisor (bit 17), read or write (bit 16), no CPLB entry, no illegal address, DAG0.
    let rec = |k: u32, i: u32| ba.read_u32(0x1180_0300 + 16 * k + 4 * i);
    for (k, write) in [(0, false), (1, true), (2, false)] {
        assert_eq!(rec(k, 0), 0x23, "exception {k}");
        assert_eq!(
            rec(k, 2),
            (1 << 17) | (u32::from(write) << 16),
            "DSTAT of exception {k}"
        );
        assert_eq!(rec(k, 3), CACHE, "fault address of exception {k}");
    }
    assert!(a.stats.map_fills > 0, "the loop's accesses were on the map");
    assert!(
        a.stats.map_flushes.iter().sum::<u64>() > 0,
        "the CFG write emptied the map"
    );
}

/// A 4-byte load at offset 0x3fe of the L2 region's last 1 KiB page runs past the region: the
/// successor page is in no window, so the access takes the helper and faults (0x23) on every
/// iteration exactly as in the interpreter, while the aligned load of the same page, which lies
/// wholly in it, hits after the first (`R_IN`, `translate/map.rs`).
#[test]
fn an_access_running_past_a_certified_page_takes_the_helper_and_faults_exactly() {
    let Some(a) = map_pair("map_edge", |_| {}) else {
        return;
    };
    assert_eq!(a.regs().r[7], 8, "one 0x23 per iteration");
    assert_eq!(a.regs().r[6], 8);
    assert_eq!(a.regs().r[4], 8 * 0x1234);
    // Through the helper: loads, the 8 crossing ones and the first of the aligned load and of
    // the handler's stack pops (both then hit: `R_IN`, the pages are their windows' last);
    // stores, EVT15 and EVT3 (MMRs), and the first to each of the stack, the L2 page and the
    // record page.
    assert_eq!(helper_calls(&a), [8 + 2, 2 + 3], "{:?}", a.stats);
}

/// Loads and stores through the helpers: with the pinned tier on (`EMU_XY_PIN=1`) a missing
/// access of an instruction it compiles runs either through the same helpers or, with the
/// whole instruction, on the interpreter (`pin::p_insn`), which counts it apart.
fn helper_calls(t: &cpu_bf::translate::Translator) -> [u64; 2] {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if let Some(p) = t.pin_stats() {
        return [
            t.stats.mem_calls[0] + p.exec_mem[0],
            t.stats.mem_calls[1] + p.exec_mem[1],
        ];
    }
    t.stats.mem_calls
}

/// A misaligned store and load straddling a page boundary inside one window: after the first
/// access of each through the helper (which sets the bit), the other 15 iterations hit.
#[test]
fn a_misaligned_access_hits_after_the_first() {
    let Some(a) = map_pair("map_mis", |_| {}) else {
        return;
    };
    assert_eq!(a.stats.mem_calls, [1, 1], "{:?}", a.stats);
    assert_eq!(a.stats.map_fills, 2);
}

/// The program sets `L1DM_DCTL.ENCPLB` itself (a core-MMR store through the helper) and loads
/// a word whose page the map had certified, in the same block: the load misses the DCPLBs
/// (0x26) as in the interpreter.
#[test]
fn a_cplb_change_by_the_program_reaches_the_next_access() {
    let Some(a) = map_pair("map_cplb", |_| {}) else {
        return;
    };
    assert!(a.stats.map_fills > 0, "{:?}", a.stats);
    assert_eq!(a.regs().r[7], 1, "one exception");
    assert_eq!(a.regs().r[5], 0x26, "DCPLB miss");
    assert_eq!(a.regs().r[4], 9 * 5, "the skipped load left R1 = 5");
}

/// With a `mem` hook, or with the timing model, every access must reach the interpreter's
/// access path (the hook sees it, the model counts it): no bit is set.
#[test]
fn a_mem_hook_or_the_timing_model_sets_no_bit() {
    use std::{cell::Cell, rc::Rc};
    // The hook counts data accesses per tier: the translator's first, the interpreter's second.
    let seen = Rc::new([Cell::new(0u64), Cell::new(0u64)]);
    let s = seen.clone();
    let hook = move |cpu: &mut dyn Cpu| {
        let s = s.clone();
        let i = usize::from(cpu.as_any_mut().is::<cpu_bf::interp::Interp>());
        cpu.set_hooks(cpu_api::Hooks {
            mem: Some(Box::new(move |m| {
                if m.kind != cpu_api::AccessKind::Fetch {
                    s[i].set(s[i].get() + 1);
                }
            })),
            ..Default::default()
        });
    };
    let Some(a) = map_pair("map_mis", hook) else {
        return;
    };
    assert_eq!(a.stats.map_fills, 0, "{:?}", a.stats);
    assert_eq!(seen[0].get(), seen[1].get(), "the hook saw every access");
    assert_eq!(seen[0].get(), 2 * 16);
    let model = |cpu: &mut dyn Cpu| {
        let any = cpu.as_any_mut();
        if let Some(t) = any.downcast_mut::<cpu_bf::translate::Translator>() {
            t.interp_mut()
                .set_timing_mode(cpu_bf::interp::TimingMode::Model);
        } else {
            any.downcast_mut::<cpu_bf::interp::Interp>()
                .unwrap()
                .set_timing_mode(cpu_bf::interp::TimingMode::Model);
        }
    };
    let a = map_pair("map_mis", model).unwrap();
    assert_eq!(a.stats.map_fills, 0, "{:?}", a.stats);
}

/// A word whose page the map certified is rewritten through the bus between runs, as DMA
/// would, with no call into the core: the next load sees it (the arena is the bus's RAM).
#[test]
fn a_dma_write_is_seen_without_a_clear() {
    let Some((mut a, mut ba, _)) = load_translator("map_dma") else {
        return;
    };
    let (mut b, mut bb, _) = load("map_dma").unwrap();
    ba.windows = true;
    bb.windows = true;
    let (na, ea) = a.run(&mut ba, Budget::instructions(200));
    let (nb, eb) = b.run(&mut bb, Budget::instructions(200));
    assert_eq!((na, ea), (nb, eb));
    assert!(a.stats.map_fills > 0, "{:?}", a.stats);
    let flushes = a.stats.map_flushes;
    for bus in [&mut ba, &mut bb] {
        bus.write_mem(0x1180_0100, &1000u32.to_le_bytes());
    }
    run_to_end(&mut a, &mut ba, 100_000);
    run_to_end(&mut b, &mut bb, 100_000);
    assert_eq!(a.regs(), b.regs());
    assert!(a.regs().r[2] > 1000, "the new value was summed");
    assert_eq!(a.stats.map_flushes, flushes, "no clear was needed");
}

/// `stats.map_flushes` is taken from the map once per run, at its end, not at every dispatch:
/// after every run it equals the map's own counters, the clears that window-set changes
/// between runs force included, and the run's result is the interpreter's.
#[test]
fn map_flush_counts_are_current_after_each_run() {
    let Some((mut a, mut ba, _)) = load_translator("map_dma") else {
        return;
    };
    let (mut b, mut bb, _) = load("map_dma").unwrap();
    for k in 0..400 {
        // Windows on for three runs, off for one: each switch is a new window set.
        ba.windows = k % 4 != 3;
        bb.windows = ba.windows;
        let ra = a.run(&mut ba, Budget::instructions(7));
        let rb = b.run(&mut bb, Budget::instructions(7));
        assert_eq!(ra, rb, "run {k}");
        assert_eq!(a.stats.map_flushes, a.map_clears(), "run {k}");
        if ra.1 != Exit::Budget {
            break;
        }
    }
    assert_eq!(a.regs(), b.regs());
    assert!(a.stats.map_flushes[1] > 0, "{:?}", a.stats);
}

/// The store that patches code starts in the 1 KiB page before the code page, which the map let
/// stores hit before the block was registered. Under `EMU_XY_MAP_NEG=nodrop` (registration
/// keeps the page's store bit) the store skips the barrier and this test fails: the negative
/// control of the `W` clear.
#[test]
fn a_store_from_the_page_before_a_code_page_drops_the_translation() {
    let Some((mut cpu, mut bus, _)) = load_translator("smc_page_before") else {
        return;
    };
    bus.windows = true;
    let n = run_to_end(&mut cpu, &mut bus, 1_000);
    assert!(cpu.stats.map_fills > 0, "{:?}", cpu.stats);
    assert_eq!(
        cpu.regs().r[3],
        3,
        "the patched routine ran its new instruction"
    );
    assert!(cpu.stats.invalidations >= 1, "{:?}", cpu.stats);
    let (mut i, mut bi, _) = load("smc_page_before").unwrap();
    bi.windows = true;
    let ni = run_to_end(&mut i, &mut bi, 1_000);
    assert_eq!((n, i.regs()), (ni, cpu.regs()));
}
