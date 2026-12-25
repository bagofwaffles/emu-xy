//! The pinned tier's line map under the timed translator (`translate/map.rs`, `Lines`): a run
//! that mixes hits, misses, lines that share a slot of the recent-line table, grants dropped by a
//! CPLB change and by a block's code page, accesses made by the interpreter, both modes, pages
//! granted only in part and multiple pushes and pops costs what it costs when the interpreter
//! prices every access, and the map never says more than the page map and the table do.
//! Only with the estimated prices: exact data prices have no pinned tier under timing, and exact
//! fetch prices differ in tier 0.
#![cfg(all(
    target_os = "macos",
    target_arch = "aarch64",
    not(any(feature = "timing-data", feature = "timing-fetch"))
))]
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason, TrapSlot, Traps};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;

const LIMIT: u64 = 4_000_000;

/// The run's cycles and tick carry, instructions, registers, memories and line table.
#[derive(PartialEq)]
struct End {
    data: Vec<u8>,
    l2: Vec<u8>,
    lines: Vec<u32>,
    regs: String,
    insns: u64,
    cycles: (u64, u64),
}

/// Runs the program in turns of `step` cycles; with the most lines the map held at a turn's end.
fn run(slave: bool, step: u64, set: &dyn Fn(&mut Translator, u64)) -> Option<(End, usize)> {
    let (mut t, mut bus, _) = load_translator_tier("line_map", 1)?;
    bus.windows = true;
    let mut c = TimingConfig::new();
    c.block_mode = true;
    c.slave = slave;
    t.keep_timing_model(c);
    let (mut cycles, mut turn, mut held) = (0, 0, 0);
    loop {
        assert!(cycles < LIMIT, "no end by pc {:#x}", t.regs().pc);
        set(&mut t, turn);
        turn += 1;
        let (n, exit) = t.run(&mut bus, Budget::cycles(step));
        cycles += n;
        let pc = t.regs().pc;
        let lines = t.check_line_map(false);
        held = held.max(lines.unwrap_or_else(|e| panic!("turn {turn}, pc {pc:#x}: {e}")));
        match exit {
            Exit::Halt(HaltReason::Emulation) => break,
            // Once in the runs of this many turns, the bytes of pages not granted too.
            Exit::Budget if turn == 41 => {
                t.check_line_map(true).expect("the whole map");
            }
            Exit::Budget => {}
            e => panic!("unexpected exit {e:?} at pc={pc:#x}"),
        }
    }
    let m = t.interp_mut().timing().expect("a timing model");
    let lines = (0..cpu_bf::timing::LINES as u32)
        .map(|k| m.line_at(k))
        .collect();
    let end = End {
        data: bus.data.to_vec(),
        l2: bus.l2.to_vec(),
        lines,
        regs: format!("{:?}", t.regs()),
        insns: t.instructions(),
        cycles: (cycles, t.tick_carry()),
    };
    Some((end, held))
}

/// The CYCLES the program stored.
fn marks(e: &End) -> Vec<u32> {
    let m = e.data[0x100..0x500].as_chunks::<4>().0;
    m.iter().map(|b| u32::from_le_bytes(*b)).collect()
}

fn assert_same(what: &str, want: &End, got: &End) {
    for (k, (a, b)) in marks(want).iter().zip(&marks(got)).enumerate() {
        assert_eq!(a, b, "{what}: CYCLES at mark {k}");
    }
    assert!(want.data == got.data, "{what}: data memory");
    assert!(want.l2 == got.l2, "{what}: L2 memory");
    assert_eq!(want.lines, got.lines, "{what}: the line table");
    assert_eq!(want.regs, got.regs, "{what}: registers");
    assert_eq!(want.insns, got.insns, "{what}: instructions");
    assert_eq!(want.cycles, got.cycles, "{what}: cycles and tick carry");
}

/// The pinned tier; with `call_out`, every instruction that accesses memory goes to the
/// interpreter, which prices it by the table alone.
fn pinned(t: &mut Translator, turn: u64, call_out: bool) {
    if turn == 0 {
        assert!(t.set_pinned(true));
        t.set_pin_callouts(call_out);
    }
}

#[test]
fn the_line_map_prices_every_access_as_the_interpreter_does() {
    for slave in [false, true] {
        for step in [LIMIT, 997, 53] {
            let what = format!("slave {slave}, turns {step}");
            let Some((want, none)) = run(slave, step, &|t, n| pinned(t, n, true)) else {
                return;
            };
            assert_eq!(none, 0, "{what}: call-outs leave the line map alone");
            let (got, held) = run(slave, step, &|t, n| pinned(t, n, false)).unwrap();
            assert_same(&what, &want, &got);
            assert!(held > 20 || step == LIMIT, "{what}: {held} lines");
            // Tier 0 too, up to the first pass's exception and event returns, whose static
            // costs are not the translator's.
            let (zero, _) = run(slave, step, &|t, n| {
                if n == 0 {
                    t.set_pinned(false);
                    t.set_tier_after(u32::MAX);
                }
            })
            .unwrap();
            assert_eq!(
                marks(&zero)[..9],
                marks(&got)[..9],
                "{what}: tier 0's CYCLES"
            );
            assert_eq!(zero.lines, got.lines, "{what}: tier 0's line table");
            assert_eq!(zero.insns, got.insns, "{what}: tier 0's instructions");
        }
    }
}

/// Cranelift's code takes slots of the table without telling the line map, so the map forgets
/// the table's lines before it. A breakpoint (never reached) hands every other turn to Cranelift
/// and keeps the pinned tier's code and map: the prices and the map stay right.
#[test]
fn turns_on_cranelift_leave_no_stale_line() {
    let mixed = |step, call_out| {
        run(false, step, &|t, turn| {
            pinned(t, turn, call_out);
            let far = Traps::addrs([CODE_BASE + CODE_LEN - 2]);
            let traps = if turn % 2 == 0 { Traps::EMPTY } else { far };
            assert!(t.set_traps(TrapSlot::Debug, traps));
        })
    };
    for step in [997, 53] {
        let Some((want, _)) = mixed(step, true) else {
            return;
        };
        let (got, held) = mixed(step, false).unwrap();
        assert!(held > 0, "the pinned tier ran");
        assert_same(&format!("turns {step}"), &want, &got);
    }
}

/// A restored core's table of recent lines starts empty, and so does the line map: pinned code
/// that held lines before does not find them.
#[test]
fn a_restored_core_starts_with_an_empty_line_map() {
    let restored = |call_out| {
        run(false, 997, &|t, turn| {
            pinned(t, turn, call_out);
            if turn % 9 == 8 {
                let mut snap = Vec::new();
                t.snapshot(&mut snap).unwrap();
                t.restore(&mut snap.as_slice()).unwrap();
            }
        })
    };
    let Some((want, _)) = restored(true) else {
        return;
    };
    let (got, held) = restored(false).unwrap();
    assert!(held > 20, "{held} lines");
    assert_same("restored", &want, &got);
}
