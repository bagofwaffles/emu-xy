//! PRM-literal expectations for the decisions a semantics review found both tiers
//! deviating from (numbered F1 to F5), on the program
//! `tests/asm/interp/prm_semantics.s`, plus the vit_max examples of PRM pp. 8-242 and 8-243.
//! The parity gate (`translate_parity.rs`) runs the program on both tiers.
mod harness;

use harness::*;

const RES: u32 = 0x1180_0480;

fn run() -> Option<RamBus> {
    let (mut cpu, mut bus, _) = load("prm_semantics")?;
    run_to_end(&mut cpu, &mut bus, 100_000);
    Some(bus)
}

#[test]
fn ashr_eq_by_32_or_more_sign_fills() {
    let Some(bus) = run() else {
        return;
    };
    assert_eq!(bus.read_u32(RES), 0xffff_ffff, "0x80000000 >>>= 32");
    assert_eq!(bus.read_u32(RES + 4), 0xffff_ffff, "0x80000001 >>>= 40");
    assert_eq!(bus.read_u32(RES + 8), 0, "0x40000000 >>>= 32");
}

#[test]
fn bxorshift_nf_reduces_shifted_a0() {
    let Some(bus) = run() else {
        return;
    };
    assert_eq!(bus.read_u32(RES + 12), 1, "CC = parity ((A0 << 1) & 2)");
    assert_eq!(bus.read_u32(RES + 16), 2, "A0 shifted");
}

#[test]
fn saa_saturates_lanes() {
    let Some(bus) = run() else {
        return;
    };
    assert_eq!(
        bus.read_u32(RES + 20),
        0xfff0_ffff,
        "A0.L saturated at 0xffff"
    );
}

#[test]
fn vit_max_asr_history_in_a0w() {
    let Some(bus) = run() else {
        return;
    };
    let a0w = bus.read_u32(RES + 24);
    assert!(
        a0w == 0x8000_0000 || a0w == 0x4000_0000,
        "one history bit at the top of A0.W, got {a0w:#x}"
    );
    assert_eq!(bus.read_u32(RES + 28), 0, "A0.X untouched");
    // The p. 8-243 example: A0 = 0x00FFFFFFFF stays 0x00FFFFFFFF.
    assert_eq!(bus.read_u32(RES + 40), 0x1234, "r3.l = vit_max (r1) (asr)");
    assert_eq!(
        bus.read_u32(RES + 44),
        0xffff_ffff,
        "A0.W after the example"
    );
    assert_eq!(bus.read_u32(RES + 48), 0, "A0.X after the example");
}

#[test]
fn vit_max_dual_history_order() {
    let Some(bus) = run() else {
        return;
    };
    let c = bus.read_u32(RES + 32);
    assert!(c <= 1, "the single form's one history bit, got {c:#x}");
    let expect = ((c ^ 1) << 1) | c;
    assert_eq!(
        bus.read_u32(RES + 36),
        expect,
        "src_reg_1's bit above src_reg_0's"
    );
    // The p. 8-242 examples.
    assert_eq!(
        bus.read_u32(RES + 52),
        0xfeed_0000,
        "r7 = vit_max (r1, r0) (asr)"
    );
    assert_eq!(
        bus.read_u32(RES + 56),
        0x8000_0000,
        "A0.W after the asr example"
    );
    assert_eq!(bus.read_u32(RES + 60), 0, "A0.X after the asr example");
    assert_eq!(bus.read_u32(RES + 64), 0, "r5 = vit_max (r3, r2) (asl)");
    assert_eq!(bus.read_u32(RES + 68), 2, "A0.W after the asl example");
}
