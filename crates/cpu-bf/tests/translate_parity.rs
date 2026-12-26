//! Parity between the tiers: every program under `tests/asm/interp/` runs on the
//! interpreter and on the translator from the same state with the same budget; the exit, the
//! register file (through the snapshot, which also covers the instruction count), the memory,
//! the bus log of MMR accesses, the `mem` hook's loads and stores and the `mmr` hook's events
//! must be identical. (The `mem` hook's fetch events differ by design: the translator fetches
//! a block once when it translates it; `docs/translator.md`.)
//!
//! The `.s` files one level up, `tests/asm/*.s`, are the decoder's one-line snippet fixtures,
//! not programs (`tests/asm/README.md`).
mod harness;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use cpu_api::{AccessKind, Budget, Cpu, Exit, Hooks, MemAccess, MmrEvent};
use harness::*;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    Mem(AccessKind, u32, u8, u64),
    Mmr(String),
    Entry(u32),
}

fn programs() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asm/interp");
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension()? == "s").then(|| p.file_stem()?.to_str().map(str::to_owned))?
        })
        .collect();
    v.sort();
    // `EMU_XY_PARITY_ONLY=name`: that program alone, for a negative control that an earlier
    // program would otherwise catch first (diagnostics; unset in every gate).
    if let Ok(only) = std::env::var("EMU_XY_PARITY_ONLY") {
        v.retain(|n| *n == only);
        assert!(!v.is_empty(), "no program {only}");
    }
    v
}

/// Per-program setup the interpreter tests also apply.
fn setup(name: &str, cpu: &mut dyn Cpu, bus: &mut RamBus) {
    match name {
        "exc" | "exc_nohandler" | "exc_double" | "exc_later" | "exc_later_nh" | "user"
        | "sysops_native" => bus.fail_from = Some(0x2fff_0000),
        "cycles" => cpu.regs_mut().syscfg = 0,
        _ => {}
    }
}

/// With `mem` false no `mem` hook is installed, which leaves the translator free to reach RAM
/// through host pointers.
fn hooks(events: &Rc<RefCell<Vec<Ev>>>, mem: bool) -> Hooks {
    let (m, r, f) = (events.clone(), events.clone(), events.clone());
    let mut h = Hooks {
        func_entry: Some(Box::new(move |pc| f.borrow_mut().push(Ev::Entry(pc)))),
        mem: Some(Box::new(move |a: &MemAccess| {
            if a.kind != AccessKind::Fetch {
                m.borrow_mut()
                    .push(Ev::Mem(a.kind, a.addr, a.width.bytes(), a.value));
            }
        })),
        mmr: Some(Box::new(move |e: &MmrEvent<'_>| {
            r.borrow_mut().push(Ev::Mmr(format!("{e:?}")));
        })),
        ..Hooks::none()
    };
    if !mem {
        h.mem = None;
    }
    h
}

struct Outcome {
    exit: Exit,
    n: u64,
    snap: Vec<u8>,
    code: Vec<u8>,
    data: Vec<u8>,
    l2: Vec<u8>,
    log: Vec<BusAccess>,
    events: Vec<Ev>,
}

fn run(name: &str, cpu: &mut dyn Cpu, bus: &mut RamBus, budget: u64, windows: bool) -> Outcome {
    setup(name, cpu, bus);
    bus.windows = windows;
    let events = Rc::new(RefCell::new(Vec::new()));
    cpu.set_hooks(hooks(&events, !windows));
    let (n, exit) = cpu.run(bus, Budget::instructions(budget));
    let mut snap = Vec::new();
    cpu.snapshot(&mut snap).unwrap();
    let evs = events.borrow().clone();
    Outcome {
        exit,
        n,
        snap,
        code: bus.code.to_vec(),
        data: bus.data.to_vec(),
        l2: bus.l2.to_vec(),
        log: bus.log.clone(),
        events: evs,
    }
}

fn budget_for(name: &str) -> u64 {
    if name.starts_with("bench") {
        300_000
    } else {
        200_000
    }
}

#[test]
fn every_program_runs_identically_on_both_tiers() {
    parity(1);
}

/// Blocks interpreted from their decode for two dispatches, compiled on the third:
/// both execution modes of the translator, and the switch between them, match the interpreter.
#[test]
fn every_program_runs_identically_with_tiered_compilation() {
    parity(3);
}

/// No block reaches the compile threshold: the interpreted tier alone matches the interpreter.
#[test]
fn every_program_runs_identically_in_the_interpreted_tier_alone() {
    parity(u32::MAX);
}

/// RAM offered as host-pointer windows and no `mem` hook: compiled code loads and stores
/// through the page-flag map and still matches
/// the interpreter, including `window.s`'s region-end, page-straddling and misaligned
/// accesses.
#[test]
fn every_program_runs_identically_through_ram_windows() {
    let fills = parity_with(1, true);
    if let Some(&(_, f, calls)) = fills.iter().find(|(n, _, _)| n == "window") {
        assert!(f > 0, "window: no map bits set");
        // 8 iterations of 22 RAM accesses (16 in the loop, 6 in the handler): only the fills,
        // the misaligned accesses, the fault and the uncompiled first pass reach the helpers.
        eprintln!("window: {f} map fills, {calls} helper calls");
        assert!(
            calls < 8 * 16,
            "window: {calls} helper calls, the map is not hit"
        );
    }
}

fn parity(tier_after: u32) {
    parity_with(tier_after, false);
}

/// Per program: name, map fills, load and store helper calls.
fn parity_with(tier_after: u32, windows: bool) -> Vec<(String, u64, u64)> {
    let mut fills = Vec::new();
    let progs = programs();
    let only = std::env::var_os("EMU_XY_PARITY_ONLY").is_some();
    assert!(only || progs.len() > 20, "programs found: {progs:?}");
    for name in &progs {
        let Some((mut a, mut ba, _)) = load(name) else {
            return fills;
        };
        let (mut b, mut bb, _) = load_translator_tier(name, tier_after).unwrap();
        let budget = budget_for(name);
        let oa = run(name, &mut a, &mut ba, budget, windows);
        let ob = run(name, &mut b, &mut bb, budget, windows);
        assert_eq!(oa.exit, ob.exit, "{name}: exit");
        assert_eq!(oa.n, ob.n, "{name}: instructions run");
        assert_eq!(a.regs(), b.regs(), "{name}: registers");
        assert_eq!(oa.snap, ob.snap, "{name}: snapshot");
        assert_eq!(oa.data, ob.data, "{name}: data memory");
        assert_eq!(oa.code, ob.code, "{name}: code memory");
        assert_eq!(oa.l2, ob.l2, "{name}: L2 memory");
        assert_eq!(oa.log, ob.log, "{name}: MMR bus log");
        if oa.events != ob.events {
            let first = oa
                .events
                .iter()
                .zip(ob.events.iter())
                .position(|(x, y)| x != y)
                .unwrap_or(oa.events.len().min(ob.events.len()));
            panic!(
                "{name}: hook traces differ at event {first}: interpreter {:?} translator {:?} (lengths {} / {})",
                oa.events.get(first),
                ob.events.get(first),
                oa.events.len(),
                ob.events.len()
            );
        }
        let stats = b.stats;
        eprintln!(
            "{name}: {} instructions, exit {:?}; translator: {} blocks, {} compiled / {} slow instructions, {} dispatches",
            oa.n, oa.exit, stats.blocks_compiled, stats.instructions_compiled, stats.instructions_slow, stats.dispatches
        );
        fills.push((
            name.clone(),
            stats.map_fills,
            stats.mem_calls[0] + stats.mem_calls[1],
        ));
    }
    fills
}

/// An exception on a later access of a compiled block or of one instruction (`exc_later.s`:
/// the second load of a block, a multi-register pop's third access, UNLINK's second) is taken
/// as that instruction's: the handler sees its cause and RETX, and resuming after it leaves the
/// registers as the earlier, completed accesses of the block left them. Delivery takes the
/// pc from the helper's record; the PC the shared exception exit stores is observable only when
/// the exception is not delivered (the next test).
#[test]
fn a_later_access_exception_reports_its_instruction() {
    let Some((mut cpu, mut bus, prog)) = load_translator_tier("exc_later", 1) else {
        return;
    };
    setup("exc_later", &mut cpu, &mut bus);
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs().clone();
    assert_eq!(r.r[0], 21, "every handler resumed after its instruction");
    assert_eq!(r.p[5], 0x1180_0300 + 9 * 8, "three exceptions per pass");
    assert_eq!(
        (r.sp, r.fp),
        (STACK_TOP - 4, STACK_TOP - 4),
        "SP and FP restored"
    );
    let rec: Vec<u32> = (0..18).map(|k| bus.read_u32(0x1180_0300 + 4 * k)).collect();
    for pass in 0..3 {
        for (j, f) in ["f_load", "f_pop", "f_unlink"].into_iter().enumerate() {
            let k = 2 * (3 * pass + j);
            assert_eq!(rec[k], 0x23, "pass {pass} {f}: refused bus access");
            assert_eq!(rec[k + 1], prog.sym(f), "pass {pass} {f}: RETX");
        }
    }
    assert!(cpu.stats.instructions_compiled > 0, "the loop ran compiled");
}

/// The same with the exception not delivered (`exc_later_nh.s`, EVT3 never programmed): the
/// fault names the instruction and the PC stays on it, as the shared exception exit stores it.
#[test]
fn an_undelivered_later_access_exception_leaves_the_pc_on_its_instruction() {
    let Some((mut cpu, mut bus, prog)) = load_translator_tier("exc_later_nh", 1) else {
        return;
    };
    setup("exc_later_nh", &mut cpu, &mut bus);
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(100));
    let f = prog.sym("f_load");
    match exit {
        Exit::Fault(e) => assert_eq!(e.pc, f, "the fault's instruction"),
        other => panic!("{other:?}"),
    }
    let r = cpu.regs();
    assert_eq!(r.pc, f, "the PC");
    assert_eq!(r.retx, f, "RETX");
    assert_eq!(r.r[0], 5, "nothing after the fault ran");
    assert!(
        cpu.stats.instructions_compiled > 0,
        "the block ran compiled"
    );
}

/// The persistent code cache (`docs/translator.md`): every program runs with a cache in a
/// fresh directory (cold: every compile a miss, stored when the core is dropped), then again
/// from it (warm: every compile a hit), both against the interpreter, with and without RAM
/// windows. On the warm run each hit is also compiled afresh and the bytes it would install
/// compared with the stored template's (`set_code_cache_verify`): compile, store, load,
/// compare, for every block of every program. Every template is patchable. At a tier threshold
/// of 3 the warm run installs every cached block at its first sight, and runs fewer
/// blocks in tier 0 than the cold run.
#[test]
fn every_program_runs_identically_from_a_cold_and_a_warm_code_cache() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    for (windows, tier) in [(false, 1), (true, 1), (false, 3), (true, 3)] {
        for name in &programs() {
            let Some((mut a, mut ba, _)) = load(name) else {
                return;
            };
            let budget = budget_for(name);
            let oa = run(name, &mut a, &mut ba, budget, windows);
            let dir = std::env::temp_dir().join(format!(
                "cpu-bf-parity-cache-{name}-{windows}-{tier}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let mut cold_tier0 = 0;
            for warm in [false, true] {
                let (mut b, mut bb, _) = load_translator_tier(name, tier).unwrap();
                b.set_code_cache(&dir, "master").unwrap();
                b.set_code_cache_verify(warm);
                let ob = run(name, &mut b, &mut bb, budget, windows);
                let tag = format!("{name} (windows {windows}, tier {tier}, warm {warm})");
                assert_eq!(
                    (oa.exit, oa.n),
                    (ob.exit, ob.n),
                    "{tag}: exit, instructions"
                );
                assert_eq!(oa.snap, ob.snap, "{tag}: snapshot");
                assert_eq!(
                    (&oa.data, &oa.code, &oa.l2),
                    (&ob.data, &ob.code, &ob.l2),
                    "{tag}: memory"
                );
                assert_eq!(oa.log, ob.log, "{tag}: MMR bus log");
                assert_eq!(oa.events, ob.events, "{tag}: hook traces");
                let st = b.stats;
                assert_eq!(st.cache_unpatchable, 0, "{tag}: {st:?}");
                assert_eq!(st.cache_rejected, 0, "{tag}: {st:?}");
                if warm {
                    assert_eq!(st.cache_hits, st.blocks_compiled, "{tag}: {st:?}");
                    assert_eq!(st.cache_misses, 0, "{tag}: {st:?}");
                    assert_eq!(st.cache_verify_mismatch, 0, "{tag}: {st:?}");
                    // With the pinned tier on, a block it takes is compiled there at its second
                    // dispatch and never installed from the cache at first sight:
                    // its Cranelift function, if a decline needs one, comes at its promotion.
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let pinned = b.pin_stats().is_some();
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let pinned = false;
                    if tier > 1 && pinned {
                        assert_eq!(st.cache_hits_first, 0, "{tag}: {st:?}");
                    } else if tier > 1 {
                        assert_eq!(st.cache_hits_first, st.cache_hits, "{tag}: {st:?}");
                        if st.cache_hits > 0 {
                            assert!(st.tier0_runs < cold_tier0, "{tag}: {st:?}");
                        }
                    } else {
                        assert_eq!(st.cache_hits_first, 0, "{tag}: {st:?}");
                    }
                } else {
                    cold_tier0 = st.tier0_runs;
                    assert_eq!(
                        st.cache_hits + st.cache_misses,
                        st.blocks_compiled,
                        "{tag}: {st:?}"
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// The translator with per-instruction hooks installed takes the interpreter path and still
/// matches.
#[test]
fn insn_hook_forces_the_interpreter_path_with_the_same_result() {
    let Some((mut a, mut ba, _)) = load("alu_dag") else {
        return;
    };
    let (mut b, mut bb, _) = load_translator("alu_dag").unwrap();
    let count = Rc::new(std::cell::Cell::new(0u64));
    let c = count.clone();
    b.set_hooks(Hooks {
        insn: Some(Box::new(move |_| c.set(c.get() + 1))),
        ..Hooks::none()
    });
    let (na, ea) = a.run(&mut ba, Budget::instructions(100_000));
    let (nb, eb) = b.run(&mut bb, Budget::instructions(100_000));
    assert_eq!((na, ea), (nb, eb));
    assert_eq!(a.regs(), b.regs());
    assert_eq!(count.get(), nb);
    assert_eq!(
        b.stats.blocks_compiled, 0,
        "nothing translated under an insn hook"
    );
}
