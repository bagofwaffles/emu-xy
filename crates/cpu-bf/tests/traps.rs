//! Execution trap slots (`docs/gdb.md`) on both tiers. Two slots armed with
//! a range and exact addresses trap at every member of the union and nowhere else; clearing one
//! slot leaves the other; `traps(slot)` round-trips. On the translator, adding an address
//! inside a compiled block drops that block and no other, removing it drops nothing, and a
//! chain into a trapped address is never made.
//!
//! The program is hand-encoded (PRM "Instruction Set": `Dreg += imm7` is `0110 01ii iiii iddd`,
//! `JUMP.S pcrel13m2` is `0010 oooo oooo oooo`, `NOP` is `0x0000`), so no toolchain is needed:
//!
//! ```text
//! A:  +0  R0 += 1      B: +16  R2 += 1
//!     +2  R1 += 1         +18  NOP
//!     +4  JUMP.S B        +20  JUMP.S A
//! ```
mod harness;

use cpu_api::{Budget, Cpu, Exit, TrapSlot, Traps};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::{RamBus, CODE_BASE, STACK_TOP};

const PROGRAM: [(u32, u16); 6] = [
    (0, 0x6408),
    (2, 0x6409),
    (4, 0x2006),
    (16, 0x640a),
    (18, 0x0000),
    (20, 0x2ff6),
];

fn bus() -> RamBus {
    let mut b = RamBus::new();
    for (off, op) in PROGRAM {
        b.write_mem(CODE_BASE + off, &op.to_le_bytes());
    }
    b
}

fn start(cpu: &mut dyn Cpu) {
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
}

fn translator(tier_after: u32) -> Translator {
    let mut t = Translator::new();
    t.set_tier_after(tier_after);
    t
}

/// Every core under test: the interpreter, the translator compiling on the 1st and 3rd
/// dispatch, and one that never compiles.
fn cores() -> Vec<(String, Box<dyn Cpu>)> {
    vec![
        ("interp".into(), Box::new(Interp::new())),
        ("tier 1".into(), Box::new(translator(1))),
        ("tier 3".into(), Box::new(translator(3))),
        ("never".into(), Box::new(translator(u32::MAX))),
    ]
}

/// Run `n` instructions, stepping over each trap with every slot cleared for that one
/// instruction; the trapped pcs (offsets from the program's base) in order.
fn trap_log(cpu: &mut dyn Cpu, bus: &mut RamBus, n: u64) -> Vec<u32> {
    let mut log = Vec::new();
    let mut left = n;
    while left > 0 {
        let (k, exit) = cpu.run(bus, Budget::instructions(left));
        left -= k;
        match exit {
            Exit::Budget => {}
            Exit::Breakpoint(pc) => {
                assert_eq!(cpu.regs().pc, pc, "stopped before the instruction");
                log.push(pc - CODE_BASE);
                let saved = TrapSlot::ALL.map(|s| cpu.traps(s).clone());
                for s in TrapSlot::ALL {
                    assert!(cpu.set_traps(s, Traps::EMPTY));
                }
                let (k, exit) = cpu.run(bus, Budget::instructions(1));
                assert_eq!((k, exit), (1, Exit::Budget), "the step over {pc:#x}");
                left -= 1;
                for (s, t) in TrapSlot::ALL.into_iter().zip(saved) {
                    assert!(cpu.set_traps(s, t));
                }
            }
            other => panic!("unexpected exit {other:?}"),
        }
    }
    log
}

#[test]
fn two_slots_trap_on_their_union_and_clear_independently() {
    let rom = Traps::range(CODE_BASE + 16, CODE_BASE + 18);
    let debug = Traps::addrs([CODE_BASE + 20, CODE_BASE + 2, CODE_BASE + 20]);
    assert_eq!(
        debug.addrs,
        vec![CODE_BASE + 2, CODE_BASE + 20],
        "sorted, deduplicated"
    );
    for (name, mut cpu) in cores() {
        let mut b = bus();
        start(cpu.as_mut());
        // Some untrapped laps first, so that the translator has blocks to cut.
        assert!(trap_log(cpu.as_mut(), &mut b, 60).is_empty(), "{name}");
        assert!(cpu.set_traps(TrapSlot::Rom, rom.clone()), "{name}");
        assert!(cpu.set_traps(TrapSlot::Debug, debug.clone()), "{name}");
        assert_eq!(cpu.traps(TrapSlot::Rom), &rom, "{name}");
        assert_eq!(cpu.traps(TrapSlot::Debug), &debug, "{name}");
        assert_eq!(cpu.traps(TrapSlot::Step), &Traps::EMPTY, "{name}");
        // 60 instructions = 10 laps of 6, from +0: each lap traps at +2, +16, +20.
        let want: Vec<u32> = (0..10).flat_map(|_| [2, 16, 20]).collect();
        assert_eq!(
            trap_log(cpu.as_mut(), &mut b, 60),
            want,
            "{name}: the union"
        );
        assert!(cpu.set_traps(TrapSlot::Debug, Traps::EMPTY), "{name}");
        assert_eq!(cpu.traps(TrapSlot::Rom), &rom, "{name}");
        assert_eq!(
            trap_log(cpu.as_mut(), &mut b, 60),
            vec![16; 10],
            "{name}: Rom alone"
        );
        assert!(cpu.set_traps(TrapSlot::Rom, Traps::EMPTY), "{name}");
        assert!(cpu.set_traps(TrapSlot::Debug, debug.clone()), "{name}");
        assert_eq!(
            trap_log(cpu.as_mut(), &mut b, 60),
            (0..10).flat_map(|_| [2, 20]).collect::<Vec<_>>(),
            "{name}: Debug alone"
        );
        assert!(cpu.set_traps(TrapSlot::Debug, Traps::EMPTY), "{name}");
        assert!(
            trap_log(cpu.as_mut(), &mut b, 60).is_empty(),
            "{name}: none"
        );
        // 5 * 60 instructions = 50 laps; R0, R1, R2 count laps.
        let r = cpu.regs().r;
        assert_eq!((r[0], r[1], r[2]), (50, 50, 50), "{name}: the program ran");
        assert_eq!(cpu.instructions(), Some(300), "{name}");
    }
}

#[test]
fn adding_a_trap_drops_only_its_block_and_removing_drops_nothing() {
    let mut t = translator(1);
    let mut b = bus();
    start(&mut t);
    trap_log(&mut t, &mut b, 60);
    let blocks = t.cached_blocks();
    assert!(blocks >= 2, "both blocks compiled: {:?}", t.stats);
    let flushes = t.stats.flushes;
    // Inside B: B goes, A stays.
    t.set_traps(TrapSlot::Debug, Traps::addrs([CODE_BASE + 18]));
    assert_eq!(t.cached_blocks(), blocks - 1, "{:?}", t.stats);
    assert_eq!(trap_log(&mut t, &mut b, 12), vec![18, 18]);
    let cut = t.cached_blocks();
    t.set_traps(TrapSlot::Debug, Traps::EMPTY);
    assert_eq!(t.cached_blocks(), cut, "removing drops nothing");
    assert_eq!(t.stats.flushes, flushes, "no flush");
    // Re-adding the same address to an unchanged slot drops nothing either.
    t.set_traps(TrapSlot::Debug, Traps::addrs([CODE_BASE + 18]));
    t.set_traps(TrapSlot::Debug, Traps::addrs([CODE_BASE + 18]));
    assert_eq!(t.stats.flushes, flushes, "no flush");
}

#[test]
fn a_chain_into_a_trapped_address_is_never_made() {
    for tier in [1, 3] {
        let mut t = translator(tier);
        let mut b = bus();
        start(&mut t);
        // A chains to B and B to A once both are compiled.
        trap_log(&mut t, &mut b, 120);
        let flushes = t.stats.flushes;
        t.set_traps(TrapSlot::Debug, Traps::addrs([CODE_BASE + 16]));
        // Each lap runs A (its chain into B now refused) and traps at B, every time.
        assert_eq!(trap_log(&mut t, &mut b, 60), vec![16; 10], "tier {tier}");
        assert_eq!(t.stats.flushes, flushes, "tier {tier}");
    }
}

#[test]
fn the_step_slot_runs_one_instruction_on_every_tier() {
    for (name, mut cpu) in cores() {
        let mut b = bus();
        start(cpu.as_mut());
        trap_log(cpu.as_mut(), &mut b, 60);
        for k in 0..30 {
            let pc = cpu.regs().pc;
            let all_but_pc = Traps {
                ranges: vec![(0, pc), (pc + 1, u32::MAX)],
                addrs: Vec::new(),
            };
            assert!(cpu.set_traps(TrapSlot::Step, all_but_pc), "{name}");
            let (n, exit) = cpu.run(&mut b, Budget::instructions(100));
            assert!(cpu.set_traps(TrapSlot::Step, Traps::EMPTY), "{name}");
            let next = cpu.regs().pc;
            assert_eq!(
                (n, exit),
                (1, Exit::Breakpoint(next)),
                "{name}: step {k} from {pc:#x}"
            );
        }
        let r = cpu.regs().r;
        assert_eq!((r[0], r[1], r[2]), (15, 15, 15), "{name}: 90 instructions");
    }
}

/// [`trap_log`] with the Debug slot armed and cleared on the translator's interpreter, behind
/// the translator's back: `set_traps` on the translator would drop the trapped translations,
/// and with them the only reason a chain could reach a trapped address.
fn trap_log_behind(t: &mut Translator, bus: &mut RamBus, at: u32, n: u64) -> Vec<u32> {
    let mut log = Vec::new();
    let mut left = n;
    while left > 0 {
        let (k, exit) = t.run(bus, Budget::instructions(left));
        left -= k;
        match exit {
            Exit::Budget => {}
            Exit::Breakpoint(pc) => {
                log.push(pc - CODE_BASE);
                assert!(Cpu::set_traps(
                    t.interp_mut(),
                    TrapSlot::Debug,
                    Traps::EMPTY
                ));
                let (k, exit) = t.run(bus, Budget::instructions(1));
                assert_eq!((k, exit), (1, Exit::Budget), "the step over {pc:#x}");
                left -= 1;
                let armed = Traps::addrs([at]);
                assert!(Cpu::set_traps(t.interp_mut(), TrapSlot::Debug, armed));
            }
            other => panic!("unexpected exit {other:?}"),
        }
    }
    log
}

/// The dispatcher's own refusal (`run_blocks`, the `miss_cell` branch: `Interp::trapped` on the
/// target) is the only guard here: B stays compiled with its address trapped, and A, compiled
/// afresh, has an empty cell into it. Without the refusal the first lap links A's cell to B and
/// every later lap runs through B without trapping.
#[test]
fn the_dispatcher_refuses_to_link_a_cell_into_a_trapped_address() {
    for tier in [1, 3] {
        let mut t = translator(tier);
        let mut b = bus();
        start(&mut t);
        trap_log(&mut t, &mut b, 120);
        let blocks = t.cached_blocks();
        assert!(blocks >= 2, "both blocks compiled: {:?}", t.stats);
        t.invalidate(CODE_BASE, CODE_BASE + 6);
        assert_eq!(t.cached_blocks(), blocks - 1, "A dropped, B kept");
        let at = CODE_BASE + 16;
        assert!(Cpu::set_traps(
            t.interp_mut(),
            TrapSlot::Debug,
            Traps::addrs([at])
        ));
        assert_eq!(
            trap_log_behind(&mut t, &mut b, at, 60),
            vec![16; 10],
            "tier {tier}"
        );
        assert!(t.cached_blocks() >= blocks, "B was never dropped");
    }
}

/// A program whose loop goes through `RTS`, a dynamic chain through the dispatch table
/// (`RTS` is `0x0010`, PRM "Instruction Set"; RETS is set to B once and never changes):
///
/// ```text
/// A:  +0  R0 += 1      B: +16  R2 += 1
///     +2  RTS             +18  NOP
///                         +20  JUMP.S A
/// ```
const RTS_PROGRAM: [(u32, u16); 5] = [
    (0, 0x6408),
    (2, 0x0010),
    (16, 0x640a),
    (18, 0x0000),
    (20, 0x2ff6),
];

/// The `Step` slot with a dynamic successor: the block compiled at the stepped `RTS` must not
/// reach the (compiled, untrapped-when-compiled) block at its target through the table.
#[test]
fn the_step_slot_runs_one_instruction_through_a_dynamic_chain() {
    for (name, mut cpu) in cores() {
        let mut b = RamBus::new();
        for (off, op) in RTS_PROGRAM {
            b.write_mem(CODE_BASE + off, &op.to_le_bytes());
        }
        start(cpu.as_mut());
        cpu.regs_mut().rets = CODE_BASE + 16;
        // 10 laps of 5, so that every block is compiled and in the table.
        assert!(trap_log(cpu.as_mut(), &mut b, 50).is_empty(), "{name}");
        for k in 0..25 {
            let pc = cpu.regs().pc;
            let all_but_pc = Traps {
                ranges: vec![(0, pc), (pc + 1, u32::MAX)],
                addrs: Vec::new(),
            };
            assert!(cpu.set_traps(TrapSlot::Step, all_but_pc), "{name}");
            let (n, exit) = cpu.run(&mut b, Budget::instructions(100));
            assert!(cpu.set_traps(TrapSlot::Step, Traps::EMPTY), "{name}");
            let next = cpu.regs().pc;
            assert_eq!(
                (n, exit),
                (1, Exit::Breakpoint(next)),
                "{name}: step {k} from {pc:#x}"
            );
        }
        let r = cpu.regs().r;
        assert_eq!((r[0], r[2]), (15, 15), "{name}: 75 instructions");
    }
}
