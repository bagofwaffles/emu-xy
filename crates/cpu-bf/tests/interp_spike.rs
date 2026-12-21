//! The programs of an earlier prototype core (copied to `tests/asm/interp`), with
//! its hand-derived expectations, which the reference emulator confirmed for the seven
//! repair-free cases.
//! The three cases the function oracle repairs (`loop_jump_in`, `loop_jump_only`, `loop_call`)
//! expect the PRM behaviour, which the interpreter gets from checking LB at every instruction.
mod harness;

use cpu_api::{Budget, Cpu, ExcCause, Exit, HaltReason, Ivg};
use harness::*;

#[test]
fn alu_dag_mix() {
    let Some((mut cpu, mut bus, _)) = load("alu_dag") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 100_000);
    assert_eq!(
        regs(&cpu),
        vec![30, 56, 56, 4, 0xfffb, 0xffff_fffb, 0x2468, 56]
    );
    assert_eq!(cpu.regs().p[1], 4, "circular buffer wrap");
    assert_eq!(cpu.regs().i[0], 0x1180_0104);
    assert_eq!(cpu.regs().sp, STACK_TOP, "stack balanced");
    assert_eq!(bus.read_u32(0x1180_0100), 4);
    assert_eq!(bus.read_u32(0x1180_0104), 56);
    assert!(bus.log.is_empty(), "no MMR traffic");
}

#[test]
fn multi_issue_bundles() {
    let Some((mut cpu, mut bus, _)) = load("bundle") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 100_000);
    assert_eq!(regs(&cpu), vec![2, 12, 24, 3, 3, 3, 5, 0x0004_0003]);
    assert_eq!(cpu.regs().i[0], 0x1180_020c);
    assert_eq!(cpu.regs().i[1], 0x1180_0208);
    assert_eq!(
        bus.read_u32(0x1180_020c),
        5,
        "the store slot saw R3 before the DSP op"
    );
    assert_eq!(cpu.regs().a0 & 0xff_ffff_ffff, 24, "fractional MAC");
}

fn run(name: &str) -> Option<(cpu_bf::interp::Interp, RamBus, Program, u64)> {
    let (mut cpu, mut bus, prog) = load(name)?;
    let n = run_to_end(&mut cpu, &mut bus, 1_000_000);
    Some((cpu, bus, prog, n))
}

#[test]
fn loop_basic() {
    let Some((cpu, ..)) = run("loop_basic") else {
        return;
    };
    assert_eq!(&regs(&cpu)[..7], &[5, 5, 7, 27, 3, 3, 0]);
}

#[test]
fn loop_nested() {
    let Some((cpu, ..)) = run("loop_nested") else {
        return;
    };
    assert_eq!(&regs(&cpu)[..4], &[12, 3, 24, 3]);
}

#[test]
fn loop_shared_bottom() {
    let Some((cpu, ..)) = run("loop_shared") else {
        return;
    };
    assert_eq!(&regs(&cpu)[..3], &[12, 3, 12]);
}

#[test]
fn loop_zero_count() {
    let Some((cpu, ..)) = run("loop_zero") else {
        return;
    };
    assert_eq!(regs(&cpu), vec![0, 0, 2, 2, 0, 0, 3, 3]);
}

#[test]
fn loop_cc_exit() {
    let Some((cpu, ..)) = run("loop_cc_exit") else {
        return;
    };
    assert_eq!(&regs(&cpu)[..4], &[3, 8, 12, 0]);
}

#[test]
fn loop_bottom_reached_by_jump_first() {
    let Some((cpu, ..)) = run("loop_jump_in") else {
        return;
    };
    let r = regs(&cpu);
    assert_eq!((r[0], r[1], r[3]), (6, 6, 3));
}

#[test]
fn loop_bounds_from_register_moves_only() {
    let Some((cpu, ..)) = run("loop_jump_only") else {
        return;
    };
    assert_eq!(&regs(&cpu)[..2], &[4, 4], "LB is checked at run time");
}

#[test]
fn loop_call_at_bottom() {
    let Some((cpu, ..)) = run("loop_call") else {
        return;
    };
    assert_eq!(
        &regs(&cpu)[..3],
        &[3, 3, 1],
        "RETS takes the loop top (PRM, CALL)"
    );
}

#[test]
fn budget_is_honoured_inside_a_loop() {
    let Some((mut cpu, mut bus, _)) = load("loop_basic") else {
        return;
    };
    let (n, exit) = cpu.run(&mut bus, Budget::instructions(7));
    assert_eq!((n, exit), (7, Exit::Budget));
    let (n2, exit) = cpu.run(&mut bus, Budget::cycles(1_000));
    assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
    assert_eq!(&regs(&cpu)[..4], &[5, 5, 7, 27]);
    assert!(n2 > 20);
}

#[test]
fn interrupts_exceptions_and_idle() {
    let Some((mut cpu, mut bus, prog)) = load("cec") else {
        return;
    };
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(10_000));
    assert_eq!(exit, Exit::Idle);
    assert_eq!(cpu.regs().pc, prog.sym("after_idle"), "resumes after IDLE");
    assert_eq!(cpu.regs().ipend, 0x8000);
    assert_eq!(cpu.regs().r[5], 0x31);
    cpu.raise(Ivg::SEC);
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(10_000));
    assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
    let r = cpu.regs();
    assert_eq!(r.r[1], 0x8008, "IPEND inside the exception handler");
    assert_eq!(r.r[2], 0x8210, "IPEND inside the nested IVG9 handler");
    assert_eq!(
        r.r[3], 0x8a1f,
        "EXCAUSE 5 | IMASK as its MMR reads it, bits 4:0 set"
    );
    assert_eq!(r.r[4], 0x8002, "IPEND in IVG15 | IPEND at reset level");
    assert_eq!(r.r[5], 0x61, "handler order");
    assert_eq!(r.r[6], 0x8000, "IPEND after IVG11 returned");
    assert_eq!(r.r[7], 1, "IVG11 ran once");
    assert_eq!(r.ipend, 0x8000);
    assert_eq!(r.ilat, 0);
    assert_eq!(r.imask, 0x8a00);
    assert_eq!(r.seqstat & 0x3f, 5);
    assert!(
        bus.log
            .iter()
            .all(|a| !matches!(a, BusAccess::Write { .. })),
        "the core served every CEC MMR write"
    );
}

#[test]
fn reset_state_and_lower() {
    let mut cpu = cpu_bf::interp::Interp::new();
    cpu.reset(CODE_BASE);
    let r = cpu.regs();
    assert_eq!((r.pc, r.ipend, r.ilat, r.imask), (CODE_BASE, 0x0002, 0, 0));
    cpu.raise(Ivg::SEC);
    assert_eq!(cpu.regs().ilat, 1 << 11);
    cpu.lower(Ivg::SEC);
    assert_eq!(cpu.regs().ilat, 0);
}

#[test]
fn exceptions_vector_through_evt3() {
    let Some((mut cpu, mut bus, prog)) = load("exc") else {
        return;
    };
    bus.fail_from = Some(0x2fff_0000);
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs().clone();
    assert_eq!(r.r[0], 15, "every handler returned to the right place");
    assert_eq!(r.r[7], 4, "four exceptions");
    let rec: Vec<u32> = (0..8).map(|k| bus.read_u32(0x1180_0300 + 4 * k)).collect();
    let after_excpt = prog.sym("after_excpt");
    assert_eq!(rec[0], 7, "EXCPT 7 -> EXCAUSE 7");
    assert_eq!(
        rec[1], after_excpt,
        "service exception returns to the next instruction"
    );
    assert_eq!(rec[2], 0x21, "undefined instruction");
    assert_eq!(
        rec[3],
        after_excpt + 2,
        "error exception returns to the excepting one"
    );
    assert_eq!(rec[4], 0x24, "misaligned MMR read");
    assert_eq!(rec[5], after_excpt + 14);
    assert_eq!(rec[6], 0x23, "refused bus access");
    assert_eq!(rec[7], rec[5] + 12);
    assert_eq!(r.ipend, 0x8000, "back in IVG15 after every RTX");
    assert_eq!(r.ilat, 0);
    assert_eq!(r.seqstat & 0x3f, 0x23, "last cause stays in SEQSTAT");
}

#[test]
fn exception_without_handler_is_a_fault() {
    let Some((mut cpu, mut bus, prog)) = load("exc_nohandler") else {
        return;
    };
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(100));
    let after = prog.sym("after");
    match exit {
        Exit::Fault(e) => {
            assert_eq!(e.cause, ExcCause::Excpt(3));
            assert_eq!(e.pc, after - 2, "the EXCPT instruction");
        }
        other => panic!("{other:?}"),
    }
    let r = cpu.regs();
    assert_eq!(r.seqstat & 0x3f, 3);
    assert_eq!(r.retx, after);
    assert_eq!(r.r[0], 5, "nothing after the fault ran");
    assert_eq!(r.ipend, 0x8000, "not delivered");
    assert_eq!(
        cpu.run(&mut bus, Budget::instructions(100)),
        (0, exit),
        "stays stopped"
    );
}

#[test]
fn exception_inside_the_handler_is_a_double_fault() {
    let Some((mut cpu, mut bus, _)) = load("exc_double") else {
        return;
    };
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(100));
    assert_eq!(exit, Exit::Halt(HaltReason::DoubleFault));
    let r = cpu.regs();
    assert_eq!(r.r[0], 1, "the handler ran up to the nested EXCPT");
    assert_eq!(r.seqstat & 0x3f, 0x25, "unrecoverable event");
    assert_eq!(r.ipend & 0x8, 0x8, "still in the exception");
}

#[test]
fn exception_at_reset_level_is_a_double_fault() {
    let mut cpu = cpu_bf::interp::Interp::new();
    let mut bus = RamBus::new();
    // EXCPT 2 then EMUEXCPT, at the reset level, with EVT3 pointing somewhere.
    bus.write_mem(CODE_BASE, &[0xa2, 0x00, 0x25, 0x00]);
    cpu.reset(CODE_BASE);
    cpu.cec_mut().evt[3] = CODE_BASE + 2;
    let (_, exit) = cpu.run(&mut bus, Budget::instructions(10));
    assert_eq!(exit, Exit::Halt(HaltReason::DoubleFault));
    assert_eq!(cpu.regs().seqstat & 0x3f, 0x25);
    assert_eq!(cpu.regs().ipend, 0x0002);
}

#[test]
fn cycle_counter() {
    let Some((mut cpu, mut bus, _)) = load("cycles") else {
        return;
    };
    let n = run_to_end(&mut cpu, &mut bus, 1_000);
    let r = cpu.regs().clone();
    assert_eq!(r.r[2] - r.r[1], 3, "three instructions between the reads");
    assert_eq!(r.r[4], 0x102, "a guest write is the new base");
    assert_eq!(cpu.cycles(), 0x100 + (n - 9), "cycles() after the run");
    cpu.advance_idle(50);
    assert_eq!(cpu.cycles(), 0x100 + (n - 9) + 50, "idle time counts");
    cpu.regs_mut().syscfg = 0;
    cpu.advance_idle(50);
    assert_eq!(cpu.cycles(), 0x100 + (n - 9) + 50, "not with CCEN clear");
}

/// An interrupt unmasked by a store to the IMASK MMR is taken before the next instruction.
#[test]
fn interrupt_unmasked_through_the_mmr_is_taken_at_once() {
    let Some((mut cpu, mut bus, _)) = load("irq_mmr") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[7], 1, "IVG11 ran once");
    assert_eq!(r.r[2], 0, "taken before any further instruction of main");
    assert_eq!(r.r[1], 5);
}

/// An interrupt unmasked by STI is taken before the next instruction, on every pass.
#[test]
fn interrupt_unmasked_by_sti_is_taken_at_once() {
    let Some((mut cpu, mut bus, _)) = load("irq_sti") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[7], 2, "IVG11 ran on each pass");
    assert_eq!(r.r[2], 0x02, "taken with R1 = 0, then R1 = 2");
    assert_eq!(r.r[1], 4);
}
