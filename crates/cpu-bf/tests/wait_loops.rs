//! The exact wait-loop fast-forward (`docs/wait-loops.md`): a translator that skips steady
//! trips of a loop must end every run where the interpreter executing every instruction ends
//! it, with the same registers, memory, bus log and hook events, whatever the run lengths (so
//! that the event ending the wait arrives at every phase of the loop, and the skip leaves the
//! budget's tail to execution). Each program is run in turns of every length from 1 to several
//! trips, and in long turns where the skip has room, with and without the turn-end overrun.
mod harness;

use std::cell::RefCell;
use std::rc::Rc;

use cpu_api::{Budget, Cpu, Exit, HaltReason, Hooks};
use cpu_bf::interp::Interp;
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use cpu_bf::waitloop::Mode;
use harness::*;

/// What a sequence of turns did.
#[derive(Debug, PartialEq)]
struct Trace {
    /// Per turn: the instructions it ran, how it ended, and a digest of the data memory the
    /// programs use (the flags and the top of the stack) after it.
    turns: Vec<(u64, Exit, u64)>,
    regs: String,
    data: Vec<u8>,
    log: Vec<BusAccess>,
    entries: Vec<u32>,
    insns: Option<u64>,
    /// The timed translator's tick carry at the end (0 for the interpreter).
    carry: u64,
}

/// How the test drives a program: the turn's cycle budget and overrun, when (after how many
/// instructions) the interrupt that ends the wait is raised, and the bus's set-up.
#[derive(Clone, Copy)]
struct Drive {
    budget: u64,
    overrun: u64,
    /// Raise IVG11 between turns once this many instructions have run (`None`: never).
    wake: Option<u64>,
    /// Set the polled MMR's bit 8 between turns once this many instructions have run.
    mmr_at: Option<u64>,
    /// Write the polled RAM flag between turns, behind the core's back (as DMA would), once
    /// this many instructions have run.
    poke: Option<u64>,
    /// Write a word of garbage into a stack slot `wl_call.s` writes before it reads (its
    /// callees' local), behind the core's back, after every third turn (as an interrupt
    /// handler's frame between two turns would).
    clobber: bool,
    /// Copy the 2-byte instruction at `patch_src` over the one at `patch_at` between turns, as
    /// DMA into code would, and tell the core (`Cpu::invalidate`, as the machine does after a
    /// quantum's events), once this many instructions have run.
    patch: Option<u64>,
    patch_at: u32,
    patch_src: u32,
    /// Turn the written-page statistic on (`Interp::track_writes`) before this turn, and report
    /// the data memory's written bytes after every turn from then on.
    track_at: Option<usize>,
    /// The bus offers its steady record; the polled MMR's reads advance a count.
    steady: bool,
    counting: bool,
    /// Flip SYSCFG.BPEN between turns, after every third turn (as a handler between two turns
    /// might leave it): a proof kept from a turn is met under the other setting.
    bpen_flip: bool,
    /// Raise IVG12 after every this many turns (lowered after the next): `wl_l2_poll.s`'s
    /// handler takes the polled line's slot in the timed translator's table of recent lines.
    evict: Option<usize>,
}

const MAX_TURNS: usize = 100_000;
const MMR: u32 = 0x2000_0100;
/// `wl_call.s`'s callees' local: `[FP - 4]` of their frame, two words of `LINK 8` below the
/// stack top less `main`'s push of RETI.
const LOCAL: u32 = STACK_TOP - 4 - 8 - 4;

/// The interpreter of either tier (the written-page statistic lives there).
fn interp_of(cpu: &mut dyn Cpu) -> &mut Interp {
    let any = cpu.as_any_mut();
    if any.is::<Translator>() {
        return any.downcast_mut::<Translator>().unwrap().interp_mut();
    }
    any.downcast_mut::<Interp>()
        .expect("an Interp or a Translator")
}

/// FNV-1a over the flag words and the top 256 bytes of the stack.
fn digest(bus: &RamBus) -> u64 {
    let top = (DATA_LEN - 256) as usize;
    bus.data[..0x20]
        .iter()
        .chain(&bus.data[top..])
        .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        })
}

/// `batch`: install `Hooks::func_entry_repeat` too (the skip then reports a skipped trip's
/// entries at once), else the skip calls `func_entry` per entry.
fn drive_with(cpu: &mut dyn Cpu, bus: &mut RamBus, d: Drive, batch: bool) -> Trace {
    bus.windows = true;
    bus.steady = d.steady;
    if d.counting {
        bus.counter_mmr = Some(MMR);
    }
    let entries = Rc::new(RefCell::new(Vec::new()));
    let (e, r) = (entries.clone(), entries.clone());
    cpu.set_hooks(Hooks {
        func_entry: Some(Box::new(move |pc| e.borrow_mut().push(pc))),
        func_entry_repeat: batch.then(|| -> cpu_api::RepeatHook {
            Box::new(move |pcs, k| {
                for _ in 0..k {
                    r.borrow_mut().extend_from_slice(pcs);
                }
            })
        }),
        ..Hooks::none()
    });
    let mut turns = Vec::new();
    let mut total = 0u64;
    let (mut woke, mut set, mut poked, mut patched) = (false, false, false, false);
    for _ in 0..MAX_TURNS {
        if d.track_at == Some(turns.len()) {
            interp_of(cpu).track_writes(true);
        }
        let (n, exit) = cpu.run(bus, Budget::cycles(d.budget).with_overrun(d.overrun));
        let written = interp_of(cpu)
            .written_bytes(DATA_BASE, DATA_LEN)
            .unwrap_or(0);
        turns.push((n, exit, digest(bus) ^ written));
        total += n;
        if exit == Exit::Halt(HaltReason::Emulation) {
            break;
        }
        assert_eq!(exit, Exit::Budget, "turn {}", turns.len());
        if !woke && d.wake.is_some_and(|w| total >= w) {
            bus.set_irq(11, true);
            woke = true;
        }
        if !set && d.mmr_at.is_some_and(|w| total >= w) {
            bus.values.insert(MMR, 0x100);
            set = true;
        }
        if !poked && d.poke.is_some_and(|w| total >= w) {
            bus.write_mem(DATA_BASE, &[0x17]);
            poked = true;
        }
        if !patched && d.patch.is_some_and(|w| total >= w) {
            let (m, off) = (&bus.code, (d.patch_src - CODE_BASE) as usize);
            let insn = [m[off], m[off + 1]];
            bus.write_mem(d.patch_at, &insn);
            cpu.invalidate(d.patch_at, d.patch_at + 2);
            patched = true;
        }
        if d.clobber && turns.len() % 3 == 0 {
            bus.write_mem(LOCAL, &(turns.len() as u32 ^ 0xdead_beef).to_le_bytes());
        }
        if d.bpen_flip && turns.len() % 3 == 0 {
            cpu.regs_mut().syscfg ^= 0x100;
        }
        if let Some(k) = d.evict {
            bus.set_irq(12, turns.len() % k == 0);
        }
    }
    let entries = entries.borrow().clone();
    Trace {
        turns,
        regs: format!("{:?}", cpu.regs()),
        data: bus.data.to_vec(),
        log: bus.log.clone(),
        entries,
        insns: cpu.instructions(),
        carry: cpu
            .as_any()
            .downcast_ref::<Translator>()
            .map_or(0, |t| t.tick_carry()),
    }
}

/// The interpreter's trace, the translator's (skip on, at two tier thresholds) compared with it,
/// and the instructions the translator skipped in all.
fn drive(cpu: &mut dyn Cpu, bus: &mut RamBus, d: Drive) -> Trace {
    drive_with(cpu, bus, d, false)
}

/// Tier 1 replays entries one by one, tier 128 through the batched hook.
fn compare(name: &str, d: Drive) -> Option<u64> {
    let (mut i, mut bi, _) = load(name)?;
    let want = drive(&mut i, &mut bi, d);
    assert!(
        matches!(want.turns.last(), Some((_, Exit::Halt(_), _))),
        "{name}: the program ends within {MAX_TURNS} turns of {}",
        d.budget
    );
    let mut skipped = 0;
    for tier in [1, 128] {
        let (mut t, mut bt, _) = load_translator_tier(name, tier)?;
        t.set_wait_loops(Mode::Skip);
        let got = drive_with(&mut t, &mut bt, d, tier > 1);
        assert_trace_eq(name, d, tier, &want, &got, &t);
        skipped += t.wait_loop_stats().insns;
    }
    Some(skipped)
}

fn assert_trace_eq(name: &str, d: Drive, tier: u32, want: &Trace, got: &Trace, t: &Translator) {
    let ctx = format!(
        "{name} budget {} overrun {} tier {tier} ({:?})",
        d.budget,
        d.overrun,
        t.wait_loop_stats()
    );
    let first = want.turns.iter().zip(&got.turns).position(|(a, b)| a != b);
    assert_eq!(first, None, "{ctx}: turns differ first at {first:?}");
    assert_eq!(want.turns.len(), got.turns.len(), "{ctx}: turns");
    assert_eq!(want.regs, got.regs, "{ctx}: registers");
    assert!(want.data == got.data, "{ctx}: data memory");
    assert_eq!(want.log, got.log, "{ctx}: MMR log");
    assert_eq!(want.entries, got.entries, "{ctx}: function entries");
    assert_eq!(want.insns, got.insns, "{ctx}: instruction count");
    assert_eq!(want.carry, got.carry, "{ctx}: tick carry");
}

/// Turn lengths 1 to 48 (several trips of each loop: every phase, and the budget's tail), a few
/// up to 144, and long
/// turns where a skip has room, at overrun 0 and 20.
fn drives(base: Drive) -> Vec<Drive> {
    let mut v = Vec::new();
    for overrun in [0, 20] {
        for budget in (1..=48)
            .chain((53..=144).step_by(7))
            .chain([200, 257, 500, 1000, 1001, 1003, 4000, 4007])
        {
            v.push(Drive {
                budget,
                overrun,
                ..base
            });
        }
    }
    v
}

fn wake(at: u64) -> Drive {
    Drive {
        budget: 0,
        overrun: 0,
        wake: Some(at),
        mmr_at: None,
        poke: None,
        clobber: false,
        patch: None,
        patch_at: 0,
        patch_src: 0,
        track_at: None,
        steady: false,
        counting: false,
        bpen_flip: false,
        evict: None,
    }
}

/// A RAM poll ended by an interrupt handler's store: skipped in long turns, and exact at every
/// turn length (the interrupt arrives at every phase of the loop).
#[test]
fn a_ram_poll_ended_by_a_handler_runs_as_on_the_interpreter() {
    let mut skipped = 0;
    for d in drives(wake(20_011)) {
        let Some(s) = compare("wl_ram_poll", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// A RAM poll ended by a write behind the core's back between turns (as DMA writes): a proof
/// kept from an earlier turn is checked against memory before it is used again, so the turn
/// after the write leaves the loop where the interpreter does.
#[test]
fn a_ram_poll_ended_by_a_write_behind_the_core_runs_as_on_the_interpreter() {
    let mut skipped = 0;
    for d in drives(Drive {
        wake: None,
        poke: Some(20_011),
        ..wake(0)
    }) {
        let Some(s) = compare("wl_ram_poll", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// The loop's code changed behind the core's back between turns (and the core told, as DMA
/// into code is followed by `Cpu::invalidate`): a proof kept from an earlier turn does not hold
/// for the new code, which counts the trips in R4 from then on.
#[test]
fn a_ram_poll_whose_code_changes_between_turns_runs_as_on_the_interpreter() {
    let Ok(prog) = assemble("wl_ram_poll") else {
        eprintln!("SKIPPED: no toolchain");
        return;
    };
    let mut skipped = 0;
    for d in drives(Drive {
        patch: Some(15_013),
        patch_at: prog.sym("patch_at"),
        patch_src: prog.sym("patch_src"),
        ..wake(30_011)
    }) {
        let Some(s) = compare("wl_ram_poll", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// A loop through a call with a stack frame and stores of the values the locations hold: steady
/// from its second trip, skipped, and every `func_entry` event replayed.
#[test]
fn a_loop_with_idempotent_stores_and_a_call_runs_as_on_the_interpreter() {
    let mut skipped = 0;
    for d in drives(wake(30_007)) {
        let Some(s) = compare("wl_call", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// The same loop with its callees' local slot overwritten between turns: the trip writes that
/// slot before it reads it, so a proof kept from an earlier turn still holds, and the skip
/// writes the slot as the trip's stores would have (the per-turn memory digest checks it).
#[test]
fn a_write_first_slot_clobbered_between_turns_is_written_back() {
    let mut skipped = 0;
    for d in drives(Drive {
        clobber: true,
        ..wake(30_007)
    }) {
        let Some(s) = compare("wl_call", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// The written-page statistic (`Interp::track_writes`, the window's memory monitor) on from the
/// first turn, as the window turns it on: skipped trips store to the pages the witness's stores
/// marked (and the skip reports them too), so the written bytes after every turn are the
/// interpreter's. (Turned on later, the statistic misses a translated block's direct stores to a
/// page granted before it, with or without the fast-forward: the window does not do that.)
#[test]
fn the_written_page_statistic_counts_skipped_trips_stores() {
    let mut skipped = 0;
    for d in drives(Drive {
        track_at: Some(0),
        ..wake(30_007)
    }) {
        let Some(s) = compare("wl_call", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "the long turns skip trips");
}

/// A store that changes memory every trip: never skipped, and exact.
#[test]
fn a_loop_whose_store_changes_memory_is_not_skipped() {
    for d in drives(wake(20_011)) {
        let Some(s) = compare("wl_store", d) else {
            return;
        };
        assert_eq!(s, 0, "budget {}: nothing skipped", d.budget);
    }
}

/// A loop reading CYCLES: its trips leave the key as they found it, but when it ends depends on
/// the counter, so it is never skipped.
#[test]
fn a_loop_reading_cycles_is_not_skipped() {
    for d in drives(Drive {
        wake: None,
        ..wake(0)
    }) {
        let Some(s) = compare("wl_cycles", d) else {
            return;
        };
        assert_eq!(s, 0, "budget {}: nothing skipped", d.budget);
    }
}

/// A witness that fails in the middle of its anchor's block (`wl_cycles.s` reads CYCLES at the
/// loop's first instruction) steps on to where a run starts a block anyway, so it makes no block
/// that pre-translation does not key: from a pre-translated cache the run compiles
/// nothing at tier 1, with the fast-forward on as with it off, and runs as the interpreter.
#[test]
fn a_failed_witness_makes_no_block_pre_translation_did_not_find() {
    if !cpu_bf::translate::codecache::HOST {
        eprintln!("SKIPPED: the code cache needs an AArch64 or x86-64 host");
        return;
    }
    let Some((mut i, mut bi, _)) = load("wl_cycles") else {
        return;
    };
    for budget in [200u64, 1000, 4007] {
        let d = Drive {
            budget,
            overrun: 20,
            wake: None,
            ..wake(0)
        };
        let want = drive(&mut i, &mut bi, d);
        (i, bi, _) = load("wl_cycles").unwrap();
        for mode in [Mode::Off, Mode::Skip] {
            let dir = std::env::temp_dir().join(format!(
                "cpu-bf-wl-precompile-{budget}-{mode:?}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let (mut p, mut bp, _) = load_translator_tier("wl_cycles", u32::MAX).unwrap();
            p.set_code_cache(&dir, "master").unwrap();
            // As the drive sets them up (the hooks are part of what a block compiles to).
            bp.windows = true;
            p.set_hooks(Hooks {
                func_entry: Some(Box::new(|_| {})),
                ..Hooks::none()
            });
            let rep = p.precompile(&mut bp, &[CODE_BASE], 1).unwrap();
            assert!(rep.added > 0, "{rep:?}");
            drop(p);
            let (mut t, mut bt, _) = load_translator_tier("wl_cycles", 1).unwrap();
            t.set_code_cache(&dir, "master").unwrap();
            t.set_wait_loops(mode);
            let got = drive(&mut t, &mut bt, d);
            assert_trace_eq("wl_cycles", d, 1, &want, &got, &t);
            let (st, wl) = (t.stats, t.wait_loop_stats());
            let ctx = format!("budget {budget} {mode:?}: {st:?} {wl:?}");
            assert_eq!(st.cache_misses, 0, "{ctx}");
            if mode == Mode::Skip && budget > 200 {
                assert!(wl.witnesses > 0 && wl.steady == 0, "{ctx}");
            }
            drop(t);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// An MMR poll: with a register the bus shows stable the trips are skipped and the bus replays
/// the reads (the MMR log equals the interpreter's); with one whose read has an effect nothing is
/// skipped; with a bus that keeps no record nothing is skipped.
#[test]
fn an_mmr_poll_is_skipped_only_when_the_bus_shows_its_reads_stable() {
    let base = Drive {
        wake: None,
        mmr_at: Some(25_013),
        ..wake(0)
    };
    let mut skipped = 0;
    for d in drives(Drive {
        steady: true,
        ..base
    }) {
        let Some(s) = compare("wl_mmr", d) else {
            return;
        };
        skipped += s;
    }
    assert!(skipped > 0, "a stable register's poll is skipped");
    for d in drives(base) {
        let Some(s) = compare("wl_mmr", d) else {
            return;
        };
        assert_eq!(s, 0, "budget {}: no record, nothing skipped", d.budget);
    }
    // The counting register: bit 8 comes up after 256 reads.
    for d in drives(Drive {
        steady: true,
        counting: true,
        mmr_at: None,
        ..base
    }) {
        let Some(s) = compare("wl_mmr", d) else {
            return;
        };
        assert_eq!(
            s, 0,
            "budget {}: an effectful read, nothing skipped",
            d.budget
        );
    }
}

/// The budget's tail: in a turn the skip leaves at least one instruction before the soft budget,
/// so the run still reaches the stop point where execution ends it; the per-turn lengths above
/// check that at every length, and this checks that skips happened at lengths where a single
/// trip more would have crossed the budget.
#[test]
fn the_skip_leaves_the_budget_tail_to_execution() {
    for budget in [258u64, 259, 260, 261, 262] {
        for overrun in [0, 20] {
            let d = Drive {
                budget,
                overrun,
                ..wake(50_021)
            };
            let Some(s) = compare("wl_ram_poll", d) else {
                return;
            };
            assert!(s > 0, "budget {budget}: skipped");
        }
    }
}

/// The negative control: a trip whose only fault is a store that changes memory declared steady
/// (`EMU_XY_WAITLOOPS_NEG=steady`) skips trips of `wl_store.s` and its count comes out wrong,
/// which the comparison above would catch.
#[test]
fn the_negative_control_declaring_a_changing_store_steady_is_caught() {
    let d = Drive {
        budget: 4000,
        overrun: 20,
        ..wake(20_011)
    };
    let Some((mut i, mut bi, _)) = load("wl_store") else {
        return;
    };
    let want = drive(&mut i, &mut bi, d);
    let (mut t, mut bt, _) = load_translator_tier("wl_store", 1).unwrap();
    t.set_wait_loops(Mode::Skip);
    t.set_wait_loops_neg(true);
    let got = drive(&mut t, &mut bt, d);
    assert!(t.wait_loop_stats().insns > 0, "the control skipped trips");
    assert_ne!(
        want.data, got.data,
        "the count in memory differs from the interpreter's"
    );
}

/// The census mode runs every instruction on the interpreter and skips nothing: the same run.
#[test]
fn the_census_runs_as_the_interpreter_does() {
    for budget in [7, 64, 1000] {
        let d = Drive {
            budget,
            overrun: 20,
            ..wake(20_011)
        };
        let Some((mut i, mut bi, _)) = load("wl_call") else {
            return;
        };
        let want = drive(&mut i, &mut bi, d);
        let (mut t, mut bt, _) = load_translator_tier("wl_call", 128).unwrap();
        t.set_wait_loops(Mode::Census);
        let got = drive(&mut t, &mut bt, d);
        assert_trace_eq("wl_call", d, 128, &want, &got, &t);
        assert_eq!(t.wait_loop_stats().insns, 0);
    }
}

// ---- under timing (`docs/wait-loops.md`, "Under timing") ----------------------------------

/// The timing model's configuration of the timed translator's tests (`timed_translator.rs`).
fn block_cfg() -> TimingConfig {
    let mut c = TimingConfig::new();
    c.block_mode = true;
    c
}

/// Whether the host has the pinned tier, where the fast-forward runs under timing; the builds
/// with exact data or fetch prices have no fast-forward.
const PINNED: bool = cfg!(all(
    target_os = "macos",
    target_arch = "aarch64",
    not(any(feature = "timing-data", feature = "timing-fetch"))
));

/// Under timing there is no reference interpreter at block costs: the timed translator with the
/// fast-forward off is the reference, and with it on every turn must take the same cycles and
/// end the same, with the same registers (CYCLES included), memory, bus log, entries,
/// instruction count and tick carry. At tier thresholds 1 and 128 (tier 0 then the pinned
/// tier). The instructions skipped in all.
fn compare_timed(name: &str, d: Drive) -> Option<u64> {
    let mut skipped = 0;
    for tier in [1, 128] {
        let mut traces = Vec::new();
        for mode in [Mode::Off, Mode::Skip] {
            let (mut t, mut bt, _) = load_translator_tier(name, tier)?;
            t.keep_timing_model(block_cfg());
            t.set_wait_loops(mode);
            let tr = drive_with(&mut t, &mut bt, d, tier > 1);
            if mode == Mode::Skip {
                skipped += t.wait_loop_stats().insns;
                let want = &traces[0];
                assert!(
                    matches!(tr.turns.last(), Some((_, Exit::Halt(_), _))),
                    "{name}: the program ends within {MAX_TURNS} turns of {}",
                    d.budget
                );
                assert_trace_eq(name, d, tier, want, &tr, &t);
            }
            traces.push(tr);
        }
    }
    Some(skipped)
}

/// Turn lengths in cycles: 1 to 40, a few to 300, and long turns where a skip has room.
fn timed_drives(base: Drive) -> Vec<Drive> {
    let mut v = Vec::new();
    for overrun in [0, 20] {
        for budget in (1..=40)
            .chain((47..=300).step_by(23))
            .chain([500, 1000, 1001, 1003, 4000, 4007, 20_000])
        {
            v.push(Drive {
                budget,
                overrun,
                ..base
            });
        }
    }
    v
}

fn check_timed(name: &str, base: Drive, skips: bool) {
    let mut skipped = 0;
    for d in timed_drives(base) {
        let Some(s) = compare_timed(name, d) else {
            return;
        };
        skipped += s;
    }
    if skips && PINNED {
        assert!(skipped > 0, "{name}: the long turns skip trips");
    } else {
        assert_eq!(skipped, 0, "{name}: nothing skipped");
    }
}

/// A RAM poll in L1 (no memory price) ended by a handler: skipped under timing, every turn
/// length exact (the interrupt, and its entry's cost, at every phase of the loop).
#[test]
fn under_timing_a_ram_poll_runs_as_without_the_fast_forward() {
    check_timed("wl_ram_poll", wake(20_011), true);
}

/// The loop through calls with a stack frame: skipped under timing, exact.
#[test]
fn under_timing_a_loop_with_a_call_runs_as_without_the_fast_forward() {
    check_timed("wl_call", wake(30_007), true);
}

/// A proof kept across turns met after a write behind the core's back: exact under timing.
#[test]
fn under_timing_a_ram_poll_ended_behind_the_core_runs_as_without_the_fast_forward() {
    check_timed(
        "wl_ram_poll",
        Drive {
            wake: None,
            poke: Some(20_011),
            ..wake(0)
        },
        true,
    );
}

/// A poll that reads cacheable L2 memory, priced by the table of recent lines: its first trip
/// misses (the witness is taken again at once), later trips hit and are skipped, CYCLES on.
#[test]
fn under_timing_a_poll_whose_lines_stay_held_is_skipped_exactly() {
    check_timed("wl_l2_poll", wake(20_011), true);
}

/// The same with the line taken from the table between turns (an interrupt handler reads one
/// that shares its slot): a proof kept from an earlier turn is not used while the line is not
/// held, and a witness whose trip misses is taken again at once and skips from the next trip.
#[test]
fn under_timing_a_poll_whose_line_is_evicted_between_turns_runs_as_without_the_fast_forward() {
    check_timed(
        "wl_l2_poll",
        Drive {
            evict: Some(5),
            ..wake(20_011)
        },
        true,
    );
}

/// Two lines sharing a slot of the table: every trip misses twice and leaves the slot as it
/// found it, so every trip costs the same and is skipped, exactly.
#[test]
fn under_timing_a_trip_missing_the_same_lines_every_time_is_skipped_exactly() {
    check_timed("wl_l2_conflict", wake(20_011), true);
}

/// A witness given up after a block that cost a fraction of a cycle: that block ran as its own
/// dispatch, the next as another, where the pinned tier would have run both in one. The budget
/// carries the tick carry into every dispatch, so every turn ends where it would have.
#[test]
fn under_timing_a_witness_given_up_mid_trip_ends_every_turn_where_it_would() {
    check_timed("wl_split", wake(20_011), false);
}

/// Short turns with a long overrun, the line taken from the table by a handler that ends a turn:
/// the next turn's witness starts at the loop with the slot holding the other line, so its trip
/// changes the table (another price than the next trip's). That trip is not used; the witness
/// is taken again at once, and the trips after it are skipped. Every turn as without the
/// fast-forward.
#[test]
fn under_timing_a_trip_that_changes_the_line_table_is_witnessed_again() {
    let mut fails = 0;
    let mut skipped = 0;
    for (budget, k) in [(100u64, 4usize), (110, 3), (130, 5), (160, 2), (200, 4)] {
        let d = Drive {
            budget,
            overrun: 1000,
            evict: Some(k),
            ..wake(20_011)
        };
        if load_translator_tier("wl_l2_poll", 1).is_none() {
            return;
        }
        for tier in [1, 128] {
            let mut traces = Vec::new();
            for mode in [Mode::Off, Mode::Skip] {
                let (mut t, mut bt, _) = load_translator_tier("wl_l2_poll", tier).unwrap();
                t.keep_timing_model(block_cfg());
                t.set_wait_loops(mode);
                let tr = drive_with(&mut t, &mut bt, d, false);
                if mode == Mode::Skip {
                    let st = t.wait_loop_stats();
                    fails += st.fails[12];
                    skipped += st.insns;
                    assert_trace_eq("wl_l2_poll", d, tier, &traces[0], &tr, &t);
                }
                traces.push(tr);
            }
        }
    }
    if PINNED {
        assert!(fails > 0, "a witness's trip changed the table");
        assert!(skipped > 0, "the trips after it were skipped");
    }
}

/// BPEN on (the loop's exit priced with the predictor) and flipped between turns: a proof kept
/// from a turn under one setting is not used under the other (SYSCFG is in the key), and the
/// runs are exact.
#[test]
fn under_timing_a_bpen_dependent_exit_is_priced_as_executed() {
    check_timed(
        "wl_bpen",
        Drive {
            bpen_flip: true,
            ..wake(20_011)
        },
        true,
    );
}

/// A loop whose store changes memory, and one reading CYCLES: never skipped under timing.
#[test]
fn under_timing_unsteady_loops_are_not_skipped() {
    check_timed("wl_store", wake(20_011), false);
    check_timed(
        "wl_cycles",
        Drive {
            wake: None,
            ..wake(0)
        },
        false,
    );
}

/// An MMR poll (the model prices an MMR read by its own state): never skipped under timing, even
/// with a bus that shows its reads stable.
#[test]
fn under_timing_an_mmr_poll_is_not_skipped() {
    check_timed(
        "wl_mmr",
        Drive {
            wake: None,
            mmr_at: Some(25_013),
            steady: true,
            ..wake(0)
        },
        false,
    );
}

/// The blocks of an MMR poll and of a CYCLES poll observe the time, which an access in the
/// middle of a block reports differently on the interpreter than in pinned code: the witness
/// never runs them (the run is the pinned tier's alone), so it gives them up before their
/// first instruction.
#[test]
fn under_timing_the_witness_runs_no_block_that_observes_the_time() {
    for (name, base) in [
        (
            "wl_mmr",
            Drive {
                wake: None,
                mmr_at: Some(25_013),
                steady: true,
                ..wake(0)
            },
        ),
        (
            "wl_cycles",
            Drive {
                wake: None,
                ..wake(0)
            },
        ),
    ] {
        for budget in [500, 1000, 4000] {
            let d = Drive { budget, ..base };
            let Some((mut t, mut bt, _)) = load_translator_tier(name, 128) else {
                return;
            };
            t.keep_timing_model(block_cfg());
            t.set_wait_loops(Mode::Skip);
            drive_with(&mut t, &mut bt, d, true);
            let s = t.wait_loop_stats();
            assert_eq!(
                s.witness_insns, 0,
                "{name}: no instruction witnessed: {s:?}"
            );
            if PINNED {
                assert!(s.witnesses > 0, "{name}: witnesses started: {s:?}");
            }
        }
    }
}

/// Without the pinned tier (Cranelift under timing leaves the estimates out of CYCLES) the
/// fast-forward stays off under timing.
#[test]
fn under_timing_without_the_pinned_tier_nothing_is_skipped() {
    let d = Drive {
        budget: 4000,
        overrun: 20,
        ..wake(20_011)
    };
    let Some((mut t, mut bt, _)) = load_translator_tier("wl_ram_poll", 1) else {
        return;
    };
    t.set_pinned(false);
    t.keep_timing_model(block_cfg());
    t.set_wait_loops(Mode::Skip);
    drive_with(&mut t, &mut bt, d, false);
    assert_eq!(t.wait_loop_stats().witnesses, 0);
}
