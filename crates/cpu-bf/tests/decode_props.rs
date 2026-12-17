//! Decoded-form properties: read and write sets, memory access, control flow, issue rules, and
//! regression tests for the decoder corrections the objdump comparison led to (each names the
//! PRM page it rests on).

use cpu_bf::decode::{
    decode, format_insn, DecodeError, Flow, Insn, IssueViolation, MemKind, Op, Reg, ResSet, Rev,
    Target, TimingClass,
};

fn bytes(parcels: &[u16]) -> Vec<u8> {
    parcels.iter().flat_map(|p| p.to_le_bytes()).collect()
}

fn d(parcels: &[u16]) -> Insn {
    decode(&bytes(parcels)).unwrap_or_else(|e| panic!("{parcels:04x?}: {e:?}"))
}

fn set(regs: &[Reg]) -> ResSet {
    regs.iter().copied().collect()
}

fn has(s: ResSet, regs: &[Reg]) -> bool {
    regs.iter().all(|r| s.contains(*r))
}

#[test]
fn lengths_follow_the_multi_table() {
    assert_eq!(d(&[0x5011]).len, 2); // r0 = r1 + r2
    assert_eq!(d(&[0xc404, 0x0000]).len, 4); // r0 = r0 + r0 (ns)
    assert_eq!(d(&[0xda00, 0x1234, 0x5678, 0x0000]).len, 8); // r0 = 0x12345678
    let b = d(&[0xc803, 0x1800, 0x9c01, 0x9c0b]); // mnop || r1 = [i0++] || r3 = [i1++]
    assert!(b.bundle);
    assert_eq!((b.len, b.nslots), (8, 3));
    assert_eq!(b.slots[0].op, Op::Nop32);
    assert_eq!(b.slots[1].op, Op::LdM32bitToDreg);
}

#[test]
fn alu_sets() {
    // r0.l = r1.l + r2.h (ns): a half-register write also reads the register
    let i = d(&[0xc402, 0x000a]);
    assert!(has(i.reads, &[Reg::R0, Reg::R1, Reg::R2]));
    assert!(has(
        i.writes,
        &[
            Reg::R0,
            Reg::Az,
            Reg::An,
            Reg::Ac0,
            Reg::Ac0Copy,
            Reg::V,
            Reg::VCopy,
            Reg::Vs
        ]
    ));
    assert!(!i.writes.contains(Reg::Cc));
    assert_eq!(i.slots[0].timing, TimingClass::Alu);
    // r0 = r1 + r2 (16-bit) writes the whole register only
    let i = d(&[0x5011]);
    assert!(!i.reads.contains(Reg::R0));
    // divq reads AQ and writes AQ; AddSubAC0 reads AC0
    let i = d(&[0x4208]);
    assert!(i.reads.contains(Reg::Aq) && i.writes.contains(Reg::Aq));
    assert!(d(&[0xc419, 0x0202]).reads.contains(Reg::Ac0));
    // CC = r0 < r1 writes CC, AZ, AN, AC0 (ASTAT table p. 8-140)
    let i = d(&[0x0888]);
    assert!(has(i.writes, &[Reg::Cc, Reg::Az, Reg::An, Reg::Ac0]));
    // astat = r2 writes every ASTAT bit
    assert_eq!(
        ResSet(d(&[0x3832]).writes.0 & ResSet::astat().0),
        ResSet::astat()
    );
}

#[test]
fn dag_and_memory() {
    // [i3 ++ m3] = r3: I modified, M, L, B read (circular addressing, p. 6-8)
    let i = d(&[0x9ffb]);
    let s = &i.slots[0];
    assert!(has(i.reads, &[Reg::I3, Reg::M3, Reg::L3, Reg::B3, Reg::R3]));
    assert_eq!(i.writes, set(&[Reg::I3]));
    let m = s.mem.unwrap();
    assert_eq!((m.kind, m.width, m.count), (MemKind::Store, 4, 1));
    // r6 = b[p0++] (z): byte load, pointer post-incremented
    let i = d(&[0x9806]);
    assert_eq!(i.slots[0].mem.unwrap().width, 1);
    assert!(i.writes.contains(Reg::P0) && i.writes.contains(Reg::R6));
    // push multiple: count, SP read and written
    let i = d(&[0x05e3]); // [--sp] = (r7:4, p5:3)
    let m = i.slots[0].mem.unwrap();
    assert_eq!((m.kind, m.width), (MemKind::Store, 4));
    assert!(i.reads.contains(Reg::Sp) && i.writes.contains(Reg::Sp));
    assert!(has(i.reads, &[Reg::R4, Reg::R7, Reg::P3, Reg::P5]));
    // r1 = [p0] (excl)
    let i = d(&[0xec01, 0x0000]);
    assert_eq!(i.slots[0].mem.unwrap().kind, MemKind::LoadExcl);
    assert_eq!(i.slots[0].rev, Rev::V2_2);
    // testset writes CC, read-modify-write of a byte
    let i = d(&[0x00b5]);
    assert_eq!(i.slots[0].mem.unwrap().kind, MemKind::ReadModifyWrite);
    assert!(i.writes.contains(Reg::Cc));
}

#[test]
fn flow_classes() {
    // if cc jump 0x3fe (bp)
    let i = d(&[0x1dff]);
    assert_eq!(
        i.flow(),
        Flow::CondJump {
            target: Target::PcRel(0x3fe),
            when_cc: true,
            bp: true
        }
    );
    assert!(i.reads.contains(Reg::Cc));
    // call 0x3a0 writes RETS
    let i = d(&[0xe300, 0x01d0]);
    assert_eq!(i.flow(), Flow::Call(Target::PcRel(0x3a0)));
    assert!(i.writes.contains(Reg::Rets));
    // call.a and jump.a (Jump32, p. 8-310)
    assert_eq!(
        d(&[0xde00, 0x0800, 0x1234, 0]).flow(),
        Flow::Call(Target::Abs(0x0800_1234))
    );
    assert_eq!(
        d(&[0xdc00, 0x1234, 0x5678, 0]).flow(),
        Flow::Jump(Target::Abs(0x1234_5678))
    );
    // jump (pc + p3), rts
    assert_eq!(d(&[0x0083]).flow(), Flow::Jump(Target::PcPlusReg(Reg::P3)));
    assert_eq!(d(&[0x0010]).flow(), Flow::Return(Reg::Rets));
    // lsetup (4, 0x20) lc0 = p1 writes LC0, LT0, LB0 and reads P1
    let i = d(&[0xe0a2, 0x1010]);
    assert_eq!(
        i.flow(),
        Flow::LoopSetup {
            lc: 0,
            top: 4,
            bottom: 0x20
        }
    );
    assert!(has(i.writes, &[Reg::Lc0, Reg::Lt0, Reg::Lb0]) && i.reads.contains(Reg::P1));
    // raise, idle: event
    assert_eq!(d(&[0x0095]).flow(), Flow::Event);
    assert_eq!(d(&[0x0020]).flow(), Flow::Event);
}

#[test]
fn mac_sets() {
    // a0 += r3.h * r4.l (is): reads A0, R3, R4; writes A0 and AV0/AV0S only
    let i = d(&[0xc103, 0x0c1c]);
    assert_eq!(format_insn(&i, 0), "a0 += r3.h * r4.l (is);");
    assert!(has(i.reads, &[Reg::A0x, Reg::A0w, Reg::R3, Reg::R4]));
    assert!(has(i.writes, &[Reg::A0x, Reg::A0w, Reg::Av0, Reg::Av0s]));
    assert!(!i.writes.contains(Reg::Av1) && !i.writes.contains(Reg::A1w));
    // r1:0 = r0 * r1 (Mult32, Rev 2.1): no accumulator
    let i = d(&[0xc219, 0x2001]);
    assert_eq!(i.slots[0].op, Op::Mult32);
    assert!(has(i.writes, &[Reg::R0, Reg::R1]) && !i.writes.contains(Reg::A0w));
    assert_eq!(i.slots[0].timing, TimingClass::Mac32);
}

/// Comparison-driven correction: LdStPmod with PTR = IDX "functions as a simple,
/// non-incrementing" access (PRM p. 8-174): printed `[p0]`, pointer not written.
#[test]
fn ldstpmod_same_register_does_not_modify() {
    let i = d(&[0x8000]); // r0 = [p0 ++ p0]
    assert_eq!(format_insn(&i, 0), "r0 = [p0];");
    assert!(!i.writes.contains(Reg::P0));
    let i = d(&[0x8008]); // r0 = [p0 ++ p1]
    assert_eq!(format_insn(&i, 0), "r0 = [p0 ++ p1];");
    assert!(i.writes.contains(Reg::P0));
}

/// Comparison-driven correction: CBIT codes are those of the CBIT table (p. 8-246) only; cc,
/// ac0_copy and v_copy are not CBIT values (and `CC = CC` is illegal, p. 8-136).
#[test]
fn cbit_table_only() {
    for code in [2u16, 3, 4, 5, 7, 9, 31] {
        assert!(decode(&bytes(&[0x0300 | code])).is_err(), "cbit {code}");
    }
    assert_eq!(format_insn(&d(&[0x0306]), 0), "cc = aq;");
}

/// `sp = [sp++]` is an undefined instruction (p. 8-150); other pointer pops are valid.
#[test]
fn pop_into_sp_is_invalid() {
    assert!(decode(&bytes(&[0x9076])).is_err());
    assert!(decode(&bytes(&[0x9077])).is_ok()); // fp = [sp++]
}

/// Issue rules: the firmware's `Rx = ROT Ry BY 0 || [FP + off] = Rz || ...` is accepted with an
/// advisory (Table 8-33 footnote); two stores, or a P-register load in slot 1, are rejected.
#[test]
fn issue_rules() {
    let i = d(&[0xce82, 0xc605, 0xb1be, 0x0000]);
    assert_eq!(
        i.advisories[0],
        Some(IssueViolation::ShiftWithPregOffsetStore)
    );
    assert_eq!(
        format_insn(&i, 0),
        "r3 = rot r5 by 0x0 || [fp + 0x18] = r6 || nop;"
    );
    // P-register store through LdStII in a 16-bit slot is accepted (observed in firmware)
    assert!(decode(&bytes(&[0xc803, 0x1800, 0xbcb3, 0x0000])).is_ok());
    // mnop || [p0] = r0 || [p1] = r1: two stores
    match decode(&bytes(&[0xc803, 0x1800, 0x9300, 0x9309])) {
        Err(DecodeError::IllegalCombination(b)) => {
            assert_eq!(b.violations[0], Some(IssueViolation::TwoStores))
        }
        r => panic!("{r:?}"),
    }
    // mnop || nop || p0 = [p1]: P load in slot 1
    match decode(&bytes(&[0xc803, 0x1800, 0x0000, 0x9148])) {
        Err(DecodeError::IllegalCombination(b)) => {
            assert_eq!(b.violations[0], Some(IssueViolation::PregLoadSlot))
        }
        r => panic!("{r:?}"),
    }
    // a 16-bit instruction outside Table 8-34: mnop || r0 = r1 + r2 || nop
    assert!(matches!(
        decode(&bytes(&[0xc803, 0x1800, 0x5011, 0x0000])),
        Err(DecodeError::IllegalCombination(_))
    ));
    // search with anything but a P0 load and a NOP
    assert!(matches!(
        decode(&bytes(&[0xcc0d, 0x4050, 0x9301, 0x0000])),
        Err(DecodeError::IllegalCombination(_))
    ));
}

/// Fields a PRM row does not use are left free (LoopSetup REG and IMM, PushPopMult's unused
/// range, CCFlag's X/Y for accumulators).
#[test]
fn unused_fields_are_free() {
    assert_eq!(
        format_insn(&d(&[0xe085, 0x622e]), 0x0e0850),
        "lsetup (0xe085a, 0xe0cac) lc0;"
    );
    assert_eq!(format_insn(&d(&[0x0488]), 0), "(p5:0) = [sp++];");
    assert_eq!(format_insn(&d(&[0x0a81]), 0), "cc = a0 == a1;");
}

/// Reserved and unlisted encodings are invalid.
#[test]
fn invalid_encodings() {
    for p in [
        &[0x0001u16][..],
        &[0x4180],
        &[0xf880],
        &[0xc444, 0x0000],
        &[0xc602, 0x0051],
        &[0xd000, 0],
    ] {
        assert!(decode(&bytes(p)).is_err(), "{p:04x?}");
    }
    assert_eq!(decode(&[0x00]), Err(DecodeError::Truncated { need: 2 }));
    assert_eq!(
        decode(&bytes(&[0xe300])),
        Err(DecodeError::Truncated { need: 4 })
    );
}

/// Every operation has a PRM page and a timing class; Blackfin+ forms carry a revision.
#[test]
fn metadata() {
    for op in Op::ALL {
        assert!(op.prm_page().starts_with("8-"), "{op:?}");
        let _ = op.timing();
    }
    assert_eq!(d(&[0xd800, 0x3000, 0x1230, 0x0000]).slots[0].rev, Rev::V2_0);
    assert_eq!(d(&[0x0213]).slots[0].rev, Rev::V2_0);
    assert_eq!(d(&[0x00c2]).slots[0].rev, Rev::V2_1_1);
    assert_eq!(d(&[0x5011]).slots[0].rev, Rev::Base);
}
