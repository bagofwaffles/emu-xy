//! An instruction costs the same guest time on the timed translator whichever way it runs: on
//! tier 0 (the reference), compiled in the pinned tier, compiled and handed to the interpreter
//! when an access misses the map, or always a call-out (`docs/translator.md`, "Timed
//! translation").
mod harness;

use cpu_api::{Budget, Cpu, Exit, HaltReason};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;

const NAME: &str = "callout_cost";
const LIMIT: u64 = 2_000_000;

/// What a run leaves: cycles, instructions, the tick carry, the registers (CYCLES among them),
/// the data and L2 memories (the program's CYCLES marks in the first) and the line table.
struct End {
    cycles: u64,
    insns: u64,
    carry: u64,
    regs: String,
    data: Vec<u8>,
    l2: Vec<u8>,
    lines: Vec<u32>,
}

fn run(slave: bool, step: Option<u64>, set: &dyn Fn(&mut Translator)) -> Option<End> {
    let (mut t, mut bus, _) = load_translator_tier(NAME, 1)?;
    bus.windows = true;
    let mut c = TimingConfig::new();
    c.block_mode = true;
    c.slave = slave;
    t.keep_timing_model(c);
    set(&mut t);
    let mut cycles = 0;
    loop {
        assert!(cycles < LIMIT, "the program ends");
        let (n, exit) = t.run(&mut bus, Budget::cycles(step.unwrap_or(LIMIT)));
        cycles += n;
        match exit {
            Exit::Halt(HaltReason::Emulation) => break,
            Exit::Budget => {}
            e => panic!("unexpected exit {e:?} at pc={:#x}", t.regs().pc),
        }
    }
    let m = t.interp_mut().timing().expect("a timing model");
    let lines = (0..cpu_bf::timing::LINES as u32)
        .map(|k| m.line_at(k))
        .collect();
    Some(End {
        cycles,
        insns: t.instructions(),
        carry: t.tick_carry(),
        regs: format!("{:?}", t.regs()),
        data: bus.data.to_vec(),
        l2: bus.l2.to_vec(),
        lines,
    })
}

fn assert_same(what: &str, want: &End, got: &End) {
    let marks = |e: &End| -> Vec<u32> {
        e.data[0x100..0x400]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect()
    };
    for (k, (a, b)) in marks(want).iter().zip(&marks(got)).enumerate() {
        assert_eq!(a, b, "{what}: CYCLES at mark {k}");
    }
    assert_eq!(want.data, got.data, "{what}: data memory");
    assert_eq!(want.l2, got.l2, "{what}: L2 memory");
    assert_eq!(want.lines, got.lines, "{what}: the line table");
    assert_eq!(want.regs, got.regs, "{what}: registers");
    assert_eq!(want.insns, got.insns, "{what}: instructions");
    assert_eq!(
        (want.cycles, want.carry),
        (got.cycles, got.carry),
        "{what}: cycles and tick carry"
    );
}

fn tier0(t: &mut Translator) {
    t.set_pinned(false);
    t.set_tier_after(u32::MAX);
}

/// On a host without the pinned tier these are Cranelift runs, whose CYCLES is another.
const PINNED: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

#[test]
fn an_instruction_costs_the_same_compiled_handed_over_or_called_out() {
    if !PINNED {
        return;
    }
    for slave in [false, true] {
        let Some(want) = run(slave, None, &tier0) else {
            return;
        };
        for step in [None, Some(7), Some(101)] {
            for call_out in [false, true] {
                let got = run(slave, step, &|t| {
                    assert!(t.set_pinned(true));
                    t.set_pin_callouts(call_out);
                })
                .unwrap();
                let what = format!("slave {slave}, turns {step:?}, call-outs only {call_out}");
                assert_same(&what, &want, &got);
            }
        }
    }
}

/// Cranelift hands over one access at a time (its CYCLES leaves the estimates out between
/// entries, so only the run's own count is compared).
#[test]
fn cranelift_charges_what_tier_0_does() {
    for slave in [false, true] {
        let Some(want) = run(slave, None, &tier0) else {
            return;
        };
        let got = run(slave, None, &|t| {
            t.set_pinned(false);
        })
        .unwrap();
        assert_eq!(want.lines, got.lines, "the line table");
        assert_eq!((want.cycles, want.carry), (got.cycles, got.carry));
    }
}
