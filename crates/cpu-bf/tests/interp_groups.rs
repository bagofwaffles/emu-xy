//! Programs of our own, one per instruction group, with expected register, memory and ASTAT
//! values derived by hand from the PRM (the derivations are in the `.s` comments and in
//! `docs/interpreter.md`).
mod harness;

use cpu_api::Cpu;
use cpu_bf::decode::{decode, format_insn};
use harness::*;

fn records(bus: &RamBus, base: u32, n: usize) -> Vec<u32> {
    (0..n).map(|k| bus.read_u32(base + 4 * k as u32)).collect()
}

#[test]
fn alu_flags() {
    let Some((mut cpu, mut bus, _)) = load("flags") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    // (ASTAT, R2) pairs: AZ 0x1, AN 0x2, AC0_COPY 0x4, V_COPY 0x8, CC 0x20, AC0 0x1000,
    // AC1 0x2000, V 0x1000000, VS 0x2000000 (sticky from the first overflow on).
    let expected: [(u32, u32); 25] = [
        (0x0300_000a, 0x8000_0000),
        (0x0200_1004, 0x7fff_fffe),
        (0x0200_0002, 0x8000_0002),
        (0x0300_0008, 0x7fff_ffff),
        (0x0200_0000, 1),
        (0x0200_1005, 0),
        (0x0200_1004, 0),
        (0x0200_0022, 0),
        (0x0200_0022, 0xffff_fffe),
        (0x0300_0028, 0x7fff_ffff),
        (0x0200_0021, 0),
        (0x0200_0022, 0x8000_0001),
        (0x0300_002a, 0x8000_0000),
        (0x0300_0028, 0x7fff_ffff),
        (0x0200_0020, 0x7fff_ffff),
        (0x0200_0022, 0x8000_0000),
        (0x0300_002a, 0x8000_9000),
        (0x0300_0028, 0x8000_7fff),
        (0x0200_3024, 0x1fff_6fff),
        (0x0200_0020, 0x7001_2001),
        (0x0200_0020, 3),
        (0x0200_0022, 0x8000_0003),
        (0x0200_0022, 0x8000_0003),
        (0x0200_0022, 7),
        (0x0200_0022, 0x8000_0003),
    ];
    let got = records(&bus, 0x1180_0400, 50);
    for (k, (astat, r2)) in expected.iter().enumerate() {
        assert_eq!(
            (got[2 * k], got[2 * k + 1]),
            (*astat, *r2),
            "record {k}: (ASTAT, R2)"
        );
    }
}

#[test]
fn mac_modes_and_32bit_multiplies() {
    // The hand-encoded Rev 2.1 words decode to the operations the program names.
    for (bytes, text) in [
        ([0x19u8, 0xc2, 0x81, 0x20], "r3:2 = r0 * r1;"),
        ([0x11, 0xc2, 0x01, 0x21], "r4 = r0 * r1;"),
        ([0x01, 0xc2, 0x01, 0x00], "a1:0 = r0 * r1;"),
        ([0x01, 0xc2, 0x40, 0x39], "r5 = a1:0;"),
    ] {
        let i = decode(&bytes).expect("valid");
        assert_eq!(format_insn(&i, 0), text);
    }
    let Some((mut cpu, mut bus, _)) = load("dsp") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let got = records(&bus, 0x1180_0480, 12);
    assert_eq!(got[0], 0x1000_0000, "fractional product doubled");
    assert_eq!(got[1], 0x7fff_ffff, "W32 special case");
    assert_eq!(
        got[2], 0x7fff_1000,
        "ISS2 saturated, rounded fractional half"
    );
    assert_eq!(got[3], 0x2000_0000, "integer accumulate to a register");
    assert_eq!(
        got[4], 0x4000_0000,
        "0.5 * (1 - 2^-15) = 0x3fff8000: the midpoint rounds to even"
    );
    assert_eq!(got[5], 0x0800_0000, "integer product to a register");
    assert_eq!(
        &got[6..12],
        &[0, 0x1000_0000, 0x1000_0000, 0x1000_0000, 0x1000_0000, 0]
    );
    let r = cpu.regs();
    assert_eq!(r.a0, 0, "A0.W is the low word of A1:0");
    assert_eq!(r.a1, 0x1000_0000);
}

#[test]
fn dag_circular_and_bit_reversed() {
    let Some((mut cpu, mut bus, _)) = load("dag") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(&r.r[1..8], &[1, 2, 4, 1, 2, 0x0003_0000, 0xc000_0000]);
    assert_eq!(r.i[0], 0x1180_0508);
    assert_eq!(r.p[3], 0xc, "pointer bit-reversed add");
    assert_eq!(r.p[5], 0x1180_0500, "immediate modifies wrap");
}

#[test]
fn hardware_loop_edge_cases() {
    let Some((mut cpu, mut bus, _)) = load("loop_edge") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 100_000);
    let r = cpu.regs();
    assert_eq!(r.r, [1, 1, 6, 1, 1, 1, 1, 991]);
    assert_eq!(r.lc[0], 3, "a jump out of the body leaves the count");
    assert_eq!(r.lc[1], 0);
}

#[test]
fn divide_primitives() {
    let Some((mut cpu, mut bus, _)) = load("divide") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[2], 0x4000, "0.25 / 0.5");
    assert_eq!(r.r[6], 14, "100 / 7");
    // The whole dividend registers as the reference emulator leaves them.
    assert_eq!(r.r[0], 0x8000_4000);
    assert_eq!(r.r[3], 0xfff6_000e);
}

#[test]
fn stack_instructions() {
    let Some((mut cpu, mut bus, _)) = load("stack") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    // PRM p. 8-151: the lowest-indexed register is saved first, D before P, so P5 ends at SP
    // and R5 at the top (the reference emulator: R0 = 0x25, R1 = 0x15).
    assert_eq!(r.r[0], 0x25, "P5 at the lowest address");
    assert_eq!(r.r[1], 0x15, "R5 at the highest");
    assert_eq!((r.r[5], r.p[3], r.p[5]), (0x15, 0x23, 0x25), "popped back");
    assert_eq!(r.r[2], 0x1234, "LINK saved RETS above FP");
    assert_eq!(r.r[3], STACK_TOP, "LINK saved the old FP at FP");
    assert_eq!(r.p[2], 16, "frame size");
    assert_eq!(r.r[6], STACK_TOP, "UNLINK restored SP");
    assert_eq!(r.sp, STACK_TOP);
    assert_eq!(r.r[4], 0x25, "ASTAT through the stack");
    assert_eq!(r.rets, 0x1234);
}

#[test]
fn testset_and_exclusive_access() {
    let Some((mut cpu, mut bus, _)) = load("excl") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(&r.r[1..8], &[1, 0, 0x80, 0x80, 0x55, 1, 0]);
    assert_eq!(bus.read_u32(0x1180_0600), 0x55);
}

#[test]
fn core_mmrs_and_cplb_exceptions() {
    let Some((mut cpu, mut bus, _)) = load("mmr") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[2], 0x77);
    assert_eq!(r.r[7], 2, "two exceptions");
    assert_eq!(r.r[4], 0x8000, "IPEND through its MMR");
    let rec = records(&bus, 0x1180_0800, 6);
    assert_eq!(rec[0], 0x26, "DCPLB miss");
    assert_eq!(rec[1], 0x0800_0000, "fault address");
    assert_eq!(rec[2], 0x2_0000, "DSTAT: read, supervisor, no entry");
    assert_eq!(rec[3], 0x23, "protection violation");
    assert_eq!(rec[4], 0x11a0_f000);
    assert_eq!(rec[5], 0x3_0004, "DSTAT: write, supervisor, entry 2");
    assert_eq!(bus.read_u32(0x11a0_f000), 0x77, "the retried store landed");
    assert!(
        bus.log.is_empty(),
        "every core MMR access was served by the core: {:?}",
        bus.log
    );
    assert_eq!(cpu.mmu().dctl, 0);
}

#[test]
fn user_mode_protection() {
    let Some((mut cpu, mut bus, _)) = load("user") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[0], 3);
    assert_eq!(r.r[7], 4, "four exceptions");
    assert_eq!(records(&bus, 0x1180_0900, 4), vec![0x2e, 0x2e, 0x23, 9]);
    assert_eq!(r.ipend, 0, "user mode at the end");
    assert_eq!(r.sp, 0, "SP is USP in user mode");
    assert_eq!(r.usp, 0);
}

/// Options that live in the syntax template rather than in an encoding field (found by the
/// oracle corpus, `cybt/ProcessMetaRow_v1`).
#[test]
fn syntax_options() {
    let Some((mut cpu, mut bus, _)) = load("opts") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 10_000);
    let r = cpu.regs();
    assert_eq!(r.r[0], 0, "unsigned compare of a negative value");
    assert_eq!(r.r[1], 6, "signed, unsigned <=, pointer unsigned");
    assert_eq!(r.r[2], 0xffff_fff0, "half (x)");
    assert_eq!(r.r[3], 0xffff_fff0, "byte (x)");
    assert_eq!(r.r[6], 0xffff_ffff, "extract (x)");
    assert_eq!(r.r[5], 0x7fff_ffff, "A0 += A1 (w32) saturates at 32 bits");
    assert_eq!(r.r[4] & 0xffff, 4, "expadj (v)");
}

/// CLI clears IMASK to zero (PRM p. 8-142; found by the corpus, `res/critical_enter`). Read
/// through its MMR, `IMASK` has bits 4:0 set by default, as a unit reads it (PRM Table 4-30,
/// `Strict::imask_unmaskable`): the register itself, which `CLI` saves, is as stored.
#[test]
fn cli_clears_imask() {
    let Some((mut cpu, mut bus, _)) = load("cli") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 100);
    let r = cpu.regs();
    assert_eq!((r.r[1], r.r[2], r.r[3]), (0x881f, 0x1f, 0x881f));
    assert_eq!(
        r.r[4], 0x5b26_fa3f,
        "STI stores all 32 bits, the MMR reads 4:0 set"
    );
    assert_eq!(
        r.r[5], 0x5b26_fa27,
        "CLI saves all 32 bits: the register as stored"
    );
}

/// [`cli_clears_imask`] with the MMR reading the register as stored (the reference-compatible
/// reading, the board's `[strict] imask_hardware = false`).
#[test]
fn cli_clears_imask_reference_compatible() {
    let Some((mut cpu, mut bus, _)) = load("cli") else {
        return;
    };
    cpu.set_strict(cpu_api::Strict {
        imask_unmaskable: false,
        ..cpu_api::Strict::default()
    });
    run_to_end(&mut cpu, &mut bus, 100);
    let r = cpu.regs();
    assert_eq!((r.r[1], r.r[2], r.r[3]), (0x881f, 0, 0x881f));
    assert_eq!(r.r[4], 0x5b26_fa27, "STI stores all 32 bits");
    assert_eq!(r.r[5], 0x5b26_fa27, "CLI saves all 32 bits");
}

/// At task level SP is the user stack pointer also in supervisor mode (SYSCFG.SACC set), and
/// the supervisor stack pointer again inside an event (PRM p. 3-5). Found by the OS board: the
/// OS's FreeRTOS port starts its tasks so, and its context switch saves them at `USP`. Both
/// tiers.
#[test]
fn sacc_task_level_runs_on_usp() {
    fn check(cpu: &dyn Cpu, bus: &RamBus, tier: &str) {
        let r = cpu.regs();
        assert_eq!(r.r[3], 0x1180_0800, "{tier}: the task's SP is USP");
        assert_eq!(
            bus.read_u32(0x1180_07fc),
            0x55,
            "{tier}: the push landed on USP"
        );
        assert_eq!(
            r.r[5], 0x1180_07fc,
            "{tier}: the handler reads the task's SP as USP"
        );
        assert_eq!(
            r.r[7], r.r[2],
            "{tier}: the handler runs on the supervisor stack"
        );
        assert_eq!(
            r.r[6], 0x1180_07fc,
            "{tier}: the task's SP after the handler"
        );
        assert_eq!(
            (r.ipend, r.sp),
            (0, 0x1180_07fc),
            "{tier}: task level at the end"
        );
    }
    let Some((mut cpu, mut bus, _)) = load("sacc_stack") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 1_000);
    check(&cpu, &bus, "interp");
    let Some((mut cpu, mut bus, _)) = load_translator("sacc_stack") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 1_000);
    check(&cpu, &bus, "translator");
}

#[test]
fn accumulator_extension_moves_sign_extend() {
    fn check(cpu: &dyn Cpu, tier: &str) {
        let r = cpu.regs();
        assert_eq!(r.r[2], 0xffff_ffff, "{tier}: R2 = A1.X sign-extends 0xff");
        assert_eq!(r.r[1] & 1, 1, "{tier}: ~R2 is zero, AZ set");
        assert_eq!(r.r[3], 0x7f, "{tier}: R3 = A0.X, positive");
        assert_eq!(r.r[4], 0xffff_ff80, "{tier}: R4 = A0.X sign-extends 0x80");
        assert_eq!(r.r[5] & 0xffff, 0xff80, "{tier}: R5.L = A0.X (16 bits)");
    }
    let Some((mut cpu, mut bus, _)) = load("accx_move") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 1_000);
    check(&cpu, "interp");
    let Some((mut cpu, mut bus, _)) = load_translator("accx_move") else {
        return;
    };
    run_to_end(&mut cpu, &mut bus, 1_000);
    check(&cpu, "translator");
}
