//! Turns run together (`Cpu::run_turns`, `docs/interfaces.md`, "Turns run together"): the timed
//! translator given many turns at once leaves everything as the same turns run one by one: the
//! registers, the memory, the MMR accesses and the times they are made at, the cycles, the
//! overruns, and the whole snapshot, the timing model in it.
#![cfg(not(any(feature = "timing-data", feature = "timing-fetch")))]
mod harness;

use cpu_api::{Budget, Cpu, Exit, Turns};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;
use rom::{QueueLink, RomCore, RomModel, ENTRY_RESET};
use std::cell::RefCell;
use std::rc::Rc;

/// Programs under `tests/asm/interp/`: loops of every kind, calls, MMR accesses, interrupts.
const PROGRAMS: &[&str] = &[
    "alu_dag",
    "count",
    "divide",
    "dsp",
    "flags",
    "loop_basic",
    "loop_call",
    "loop_cc_exit",
    "loop_edge",
    "loop_jump_in",
    "loop_nested",
    "loop_shared",
    "loop_zero",
    "stack",
];

/// How a machine runs the turns: each ends `step` cycles after the last one, the first at `step`.
#[derive(Clone, Copy, Debug)]
struct Plan {
    step: u64,
    overrun: u64,
    /// The turns given at once.
    joined: u64,
    /// DDR bytes noted before the first turn (what the model keeps of them decays at each turn).
    ddr: u64,
}

const STEP_NS: u64 = 50;
const TURNS: u64 = 600;

/// What the machine counts of the turns, and where the core stands after them.
#[derive(Debug, Default, PartialEq, Eq)]
struct Sums {
    cycles: u64,
    runs: u64,
    late: (u64, u64, u64),
    exit: Option<Exit>,
}

/// `TURNS` turns, `plan.joined` at a time (1: `Cpu::run` for each).
fn drive(cpu: &mut dyn Cpu, bus: &mut RamBus, plan: Plan) -> Sums {
    let mut s = Sums::default();
    cpu.note_ddr_dma(plan.ddr, 0);
    let mut k = 0;
    while k < TURNS {
        let end = (k + 1) * plan.step;
        if s.cycles >= end {
            k += 1;
            continue;
        }
        let start_ns = k * STEP_NS;
        cpu.note_ddr_dma(0, start_ns);
        let b = Budget::cycles(end - s.cycles).with_overrun(plan.overrun);
        let mut t = Turns {
            step: plan.step,
            step_ns: STEP_NS,
            left: (plan.joined - 1).min(TURNS - 1 - k),
            end: end - s.cycles,
            start_ns,
            ..Turns::default()
        };
        let given = t.left;
        let (n, exit) = if plan.joined == 1 {
            cpu.run(bus, b)
        } else {
            cpu.run_turns(bus, b, &mut t)
        };
        k += given - t.left;
        assert_eq!(t.start_ns, k * STEP_NS, "the turn the run says it ended in");
        assert_eq!(t.end + s.cycles, (k + 1) * plan.step);
        s.cycles += n;
        s.runs += 1 + t.begun;
        s.late.0 += t.overruns;
        s.late.1 += t.overrun_cycles;
        s.late.2 = s.late.2.max(t.overrun_max);
        let end = (k + 1) * plan.step;
        if s.cycles > end {
            s.late.0 += 1;
            s.late.1 += s.cycles - end;
            s.late.2 = s.late.2.max(s.cycles - end);
        }
        if exit != Exit::Budget {
            s.exit = Some(exit);
            break;
        }
        k += 1;
    }
    s
}

fn block_cfg() -> TimingConfig {
    let mut c = TimingConfig::new();
    c.block_mode = true;
    c
}

fn load_timed(name: &str, tier: u32, pinned: bool, windows: bool) -> Option<(Translator, RamBus)> {
    let (mut t, mut bus, _) = load_translator_tier(name, tier)?;
    t.set_pinned(pinned);
    t.keep_timing_model(block_cfg());
    bus.windows = windows;
    Some((t, bus))
}

fn snapshot(t: &dyn Cpu) -> Vec<u8> {
    let mut v = Vec::new();
    t.snapshot(&mut v).unwrap();
    v
}

/// The same turns one by one and together, from equal states; the turns that were joined.
fn compare(
    what: &str,
    make: &dyn Fn() -> Option<(Translator, RamBus)>,
    plan: Plan,
    until: usize,
) -> Option<u64> {
    let (mut a, mut ba) = make()?;
    let (mut b, mut bb) = make()?;
    bb.turns_until = until;
    let one = drive(&mut a, &mut ba, Plan { joined: 1, ..plan });
    let runs0 = b.stats.runs;
    let many = drive(&mut b, &mut bb, plan);
    assert_eq!(one, many, "{what}: {plan:?}: the sums");
    assert_eq!(a.regs(), b.regs(), "{what}: {plan:?}: registers");
    assert_eq!(ba.log, bb.log, "{what}: {plan:?}: bus log");
    assert_eq!(
        ba.elapsed_at, bb.elapsed_at,
        "{what}: {plan:?}: access times"
    );
    assert!(ba.data == bb.data, "{what}: {plan:?}: data memory");
    assert!(ba.l2 == bb.l2, "{what}: {plan:?}: L2");
    assert!(
        snapshot(&a) == snapshot(&b),
        "{what}: {plan:?}: the snapshots differ"
    );
    Some(many.runs - (b.stats.runs - runs0))
}

#[test]
fn turns_together_leave_what_the_same_turns_leave_one_by_one() {
    let mut joined = [0u64; 2];
    for name in PROGRAMS {
        for (tier, pinned, windows) in [(1, true, true), (1, false, true), (u32::MAX, false, false)]
        {
            for (step, overrun, given, ddr) in [
                (20, 20, 1000, 0),
                (20, 20, 7, 0),
                (20, 0, 1000, 0),
                (7, 7, 1000, 0),
                (133, 100, 40, 0),
                (20, 20, 1000, 5_000_000),
            ] {
                let plan = Plan {
                    step,
                    overrun,
                    joined: given,
                    ddr,
                };
                let what = format!("{name} (tier {tier} pinned {pinned})");
                let make = || load_timed(name, tier, pinned, windows);
                let Some(n) = compare(&what, &make, plan, usize::MAX) else {
                    return;
                };
                joined[usize::from(pinned)] += n;
            }
        }
    }
    assert!(
        joined[0] > 0 && joined[1] > 0,
        "turns were joined: {joined:?}"
    );
}

fn bytes(code: &[u16]) -> Vec<u8> {
    code.iter().flat_map(|p| p.to_le_bytes()).collect()
}

/// `P0 = MMR; loop: R0 = [P0]; R1 = R1 + R0; ... JUMP loop`, a read of a register in each pass.
fn mmr_loop(pinned: bool) -> (Translator, RamBus) {
    let mut bus = RamBus::new();
    // R0 = [P0]; R1 += 1; NOP; NOP; JUMP.S -8
    bus.write_mem(CODE_BASE, &bytes(&[0x9100, 0x6409, 0, 0, 0x2ffc]));
    let mut t = Translator::new();
    t.set_tier_after(1);
    t.set_pinned(pinned);
    t.keep_timing_model(block_cfg());
    t.reset(CODE_BASE);
    t.regs_mut().p[0] = 0x2000_3000;
    (t, bus)
}

/// An access after which the bus wants the run to end (`Bus::turns_over`) ends it in its turn,
/// wherever in a turn it falls: no access of a later turn is made in the run.
#[test]
fn an_access_that_ends_the_turns_ends_the_run_in_its_turn() {
    for pinned in [true, false] {
        for until in [1usize, 2, 3, 10, 57, 200] {
            for step in [5, 20, 33] {
                let plan = Plan {
                    step,
                    overrun: step,
                    joined: 1000,
                    ddr: 0,
                };
                compare(
                    &format!("mmr loop, pinned {pinned}, until {until}"),
                    &|| Some(mmr_loop(pinned)),
                    plan,
                    until,
                );
                // One run: it must end in the turn of the access number `until`.
                let (mut t, mut bus) = mmr_loop(pinned);
                bus.turns_until = until;
                let mut turns = Turns {
                    step,
                    step_ns: STEP_NS,
                    left: 100_000,
                    end: step,
                    ..Turns::default()
                };
                let b = Budget::cycles(step).with_overrun(step);
                let (n, exit) = t.run_turns(&mut bus, b, &mut turns);
                assert_eq!(exit, Exit::Budget);
                assert!(bus.log.len() >= until, "ran on to the access");
                let (mut o, mut bo) = mmr_loop(pinned);
                let mut at = 0;
                let mut k = 0;
                while bo.log.len() < until {
                    k += 1;
                    if at < k * step {
                        let b = Budget::cycles(k * step - at).with_overrun(step);
                        at += o.run(&mut bo, b).0;
                    }
                }
                assert_eq!(turns.end, k * step, "the turn of the access is the last");
                assert_eq!((n, bus.log.len()), (at, bo.log.len()));
            }
        }
    }
}

/// An interrupt that is latched and unmasked when a turn begins is taken there, as a run that
/// starts takes it: a handler returns in the middle of the turns.
#[test]
fn an_interrupt_latched_between_turns_is_taken() {
    for pinned in [true, false] {
        for step in [3, 20] {
            let make = || {
                let (mut t, mut bus) = mmr_loop(pinned);
                let handler = CODE_BASE + 0x40;
                // R2 += 1; RTI
                bus.write_mem(handler, &bytes(&[0x640a, 0x0011]));
                t.interp_mut().cec_mut().evt[14] = handler;
                let r = t.regs_mut();
                r.ipend = 1 << 15;
                r.imask |= 1 << 14;
                r.ilat |= 1 << 14;
                Some((t, bus))
            };
            let plan = Plan {
                step,
                overrun: step,
                joined: 1000,
                ddr: 0,
            };
            compare("interrupt", &make, plan, usize::MAX);
            let (mut t, mut bus) = make().unwrap();
            bus.turns_until = usize::MAX;
            drive(&mut t, &mut bus, plan);
            assert_eq!(t.regs().r[2], 1, "the handler ran once");
        }
    }
}

/// A loop that calls a ROM routine (a division) and reads an MMR now and then, on the core as the
/// board builds it: the model's routines run in the inner core's run (in `RomCore`'s loop, outside
/// it, with exact prices).
fn rom_loop(pinned: bool) -> (RomCore, RamBus) {
    let (mut t, mut bus) = mmr_loop(pinned);
    // R0 = R4; R1 = R5; CALL (P1); R3 = [P0]; NOP; JUMP.S -10
    bus.write_mem(
        CODE_BASE,
        &bytes(&[0x3004, 0x300d, 0x0061, 0x9103, 0, 0x2ffb]),
    );
    let r = t.regs_mut();
    (r.p[1], r.r[4], r.r[5]) = (0x0402_0b84, 1000, 7);
    (r.sp, r.fp) = (STACK_TOP, STACK_TOP);
    (RomCore::new(Box::new(t), RomModel::new()), bus)
}

/// Turns end in a ROM routine as in code, and the turns after it go on in the inner core.
#[test]
fn turns_go_on_over_rom_routines() {
    for pinned in [true, false] {
        for (step, until, ddr) in [
            (20, usize::MAX, 0),
            (3, usize::MAX, 0),
            (133, usize::MAX, 0),
            (20, usize::MAX, 5_000_000),
            (20, 1, 0),
            (20, 77, 0),
        ] {
            let plan = Plan {
                step,
                overrun: step.min(20),
                joined: 500,
                ddr,
            };
            let what = format!("pinned {pinned} until {until} {plan:?}");
            let (mut a, mut ba) = rom_loop(pinned);
            let (mut b, mut bb) = rom_loop(pinned);
            assert!(a.has_traps());
            bb.turns_until = until;
            let one = drive(&mut a, &mut ba, Plan { joined: 1, ..plan });
            let many = drive(&mut b, &mut bb, plan);
            assert_eq!(one, many, "{what}: the sums");
            assert_eq!(a.regs(), b.regs(), "{what}: registers");
            assert_eq!((ba.log, ba.elapsed_at), (bb.log, bb.elapsed_at), "{what}");
            assert!(snapshot(&a) == snapshot(&b), "{what}: snapshots");
            assert_eq!(a.regs().r[0], 142, "the routine ran");
            // One run given all turns goes far over the routines.
            let (mut c, mut bc) = rom_loop(pinned);
            bc.turns_until = usize::MAX;
            c.note_ddr_dma(ddr, 0);
            let mut t = Turns {
                step,
                step_ns: STEP_NS,
                left: 900,
                end: step,
                ..Turns::default()
            };
            let (n, _) = c.run_turns(&mut bc, Budget::cycles(step).with_overrun(step), &mut t);
            assert!(t.left < 40 && n >= t.end, "{what}: {n} cycles, {t:?}");
        }
    }
}

/// The boot ROM's kernel waiting for the link is parked, and its turns passed at once
/// (`Cpu::skip_parked`) leave what they leave one by one; it is not parked before it waits, with
/// something on the link, or once the registers were taken to be changed.
#[test]
fn a_core_that_waits_in_the_boot_rom_is_parked() {
    for ddr in [0, 5_000_000] {
        let link = Rc::new(RefCell::new(QueueLink::new()));
        let make = || {
            let (mut t, mut bus) = mmr_loop(true);
            t.reset(ENTRY_RESET);
            let slave = u64::from(rom::model::bmode::SPI_SLAVE) << 8;
            bus.values.insert(rom::RCU0_STAT, slave);
            let model = RomModel::new().with_link(Box::new(link.clone()));
            let mut c = RomCore::new(Box::new(t), model);
            assert!(!c.parked(), "before it waits");
            c.note_ddr_dma(ddr, 0);
            (c, bus)
        };
        let turn = |c: &mut RomCore, bus: &mut RamBus, k: u64| {
            c.note_ddr_dma(0, k * STEP_NS);
            let r = c.run(bus, Budget::cycles(20).with_overrun(20));
            assert_eq!(r, (20, Exit::Budget));
        };
        let ((mut a, mut ba), (mut b, mut bb)) = (make(), make());
        turn(&mut a, &mut ba, 0);
        turn(&mut b, &mut bb, 0);
        assert!(a.parked());
        for k in 1..=700 {
            turn(&mut a, &mut ba, k);
        }
        b.skip_parked(700, 14_000, STEP_NS, STEP_NS);
        assert_eq!(a.cycles(), b.cycles());
        assert!(
            snapshot(&a) == snapshot(&b),
            "ddr {ddr}: the snapshots differ"
        );
        assert_eq!(ba.log, bb.log);
        link.borrow_mut().push(&[0xff]);
        assert!(!b.parked(), "a byte has come");
        let mut one = [0];
        rom::SlaveLink::recv(&mut *link.borrow_mut(), &mut ba, &mut one);
        assert!(b.parked(), "it was taken again");
        b.regs_mut();
        assert!(!b.parked(), "the registers may have changed");
        turn(&mut b, &mut bb, 701);
        assert!(b.parked());
        let s = snapshot(&b);
        b.restore(&mut s.as_slice()).unwrap();
        assert!(!b.parked(), "restored");
        turn(&mut b, &mut bb, 702);
        b.reset(CODE_BASE);
        assert!(!b.parked(), "reset");
    }
}

/// Something that ended the turns before pinned code was entered (an access from another tier or
/// a ROM routine earlier in the turn, or a bus that does not know and always says so): that code
/// begins no turn, though it makes no access itself.
#[test]
fn turns_that_are_over_when_pinned_code_is_entered_stay_over() {
    for pinned in [true, false] {
        let (mut t, mut bus) = mmr_loop(pinned);
        // R1 += 1; NOP; NOP; JUMP.S -6
        bus.write_mem(CODE_BASE, &bytes(&[0x6409, 0, 0, 0x2ffd]));
        for k in 0..50 {
            let mut turns = Turns {
                step: 20,
                step_ns: STEP_NS,
                left: 1000,
                end: 20,
                start_ns: 1_000_000 * k,
                ..Turns::default()
            };
            let was = turns;
            let b = Budget::cycles(20).with_overrun(20);
            let (n, exit) = t.run_turns(&mut bus, b, &mut turns);
            assert_eq!((turns, exit), (was, Exit::Budget), "pinned {pinned}: {n}");
            assert!((20..=40).contains(&n));
        }
    }
}
