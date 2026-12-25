//! Unit tests per rule, from the PRM's own cycle statements and examples. Encodings were
//! produced by the Blackfin+ GNU assembler (`bfin-elf-as -mcpu=bf706`) from the source in each
//! comment; they are this project's own snippets.

use super::*;
use crate::decode::decode;

const BASE: u32 = 0x11a0_0000;

fn ins(b: &[u8]) -> Insn {
    decode(b).unwrap_or_else(|e| panic!("{b:02x?}: {e:?}"))
}

/// One instruction through the model: pre, the accesses, post. Returns its cycles.
fn one(m: &mut TimingModel, pc: u32, i: &Insn, out: Outcome, regs: &Regs) -> u64 {
    one_mem(m, pc, i, out, regs, &Mmu::default(), &[])
}

fn one_mem(
    m: &mut TimingModel,
    pc: u32,
    i: &Insn,
    out: Outcome,
    regs: &Regs,
    mmu: &Mmu,
    acc: &[(u32, u8, bool)],
) -> u64 {
    let a = m.pre(pc, i, regs, mmu);
    for &(addr, w, wr) in acc {
        m.note_access(addr, w, wr);
    }
    a + m.post(pc, i, out, regs, mmu)
}

fn regs() -> Regs {
    Regs::reset(BASE)
}

// if cc jump 1b (bp);   if cc jump 1b;   jump.s 1b;   call 1b;   rts;   jump (p0);
const BRCC_BP: [u8; 2] = [0xfe, 0x1f];
const BRCC: [u8; 2] = [0xfd, 0x1b];
const JUMP_S: [u8; 2] = [0xfc, 0x2f];
const CALL: [u8; 4] = [0xff, 0xe3, 0xfb, 0xff];
const RTS: [u8; 2] = [0x10, 0x00];
const JUMP_P0: [u8; 2] = [0x50, 0x00];
const NOP: [u8; 2] = [0x00, 0x00];
// r0 = [p0];   r1 = r0 + r0;   p0 = [p1];   r0 = [p0] is LOAD_R0
const LOAD_R0: [u8; 2] = [0x00, 0x91];
// [p0] = r0;
const STORE_R0: [u8; 2] = [0x00, 0x93];
const ADD_R1_R0: [u8; 2] = [0x40, 0x50];
const LOAD_P0: [u8; 2] = [0x48, 0x91];
const CSYNC: [u8; 2] = [0x23, 0x00];
const SSYNC: [u8; 2] = [0x24, 0x00];
// [--sp] = (r7:4, p5:3);   lt0 = [sp++];   lb0 = [sp++];   lc0 = [sp++];
const PUSH_MULTI: [u8; 2] = [0xe3, 0x05];
const POP_LT0: [u8; 2] = [0x31, 0x01];
const POP_LB0: [u8; 2] = [0x32, 0x01];
const POP_LC0: [u8; 2] = [0x30, 0x01];
// lsetup (1f, 2f) lc0 = p0; with 1f the next instruction, and with one NOP between
const LSETUP_NEXT: [u8; 4] = [0xa2, 0xe0, 0x03, 0x00];
const LSETUP_GAP: [u8; 4] = [0xa3, 0xe0, 0x04, 0x00];
// r1 = r4.l * r5.h (is) || r3 = [i0++] || r4 = [i1++];   (the PRM's PMU example, p. 9-8)
const BUNDLE_PMU: [u8; 8] = [0x0c, 0xcb, 0x25, 0x40, 0x03, 0x9c, 0x0c, 0x9c];
// r0 = cycles;
const READ_CYCLES: [u8; 2] = [0x86, 0x31];

#[test]
fn static_branch_latencies_p4_14() {
    // "Correctly predicts a non-taken branch: 0; mispredicts a non-taken branch: 8; correctly
    // predicts a taken branch: 4; mispredicts a taken branch: 8" (cycles beyond the branch's
    // own issue cycle).
    let r = regs();
    let cases = [
        (BRCC, false, 1, RuleId::CondNtOk),
        (BRCC_BP, false, 9, RuleId::CondNtMiss),
        (BRCC_BP, true, 5, RuleId::CondTOk),
        (BRCC, true, 9, RuleId::CondTMiss),
    ];
    for (code, taken, want, rule) in cases {
        let mut m = TimingModel::default();
        let i = ins(&code);
        let out = if taken {
            Outcome::Taken(BASE - 4)
        } else {
            Outcome::Fall
        };
        assert_eq!(one(&mut m, BASE, &i, out, &r), want, "{rule:?}");
        assert_eq!(m.stats().rule_hits[rule as usize], 1);
    }
}

#[test]
fn unconditional_branches_cost_four_p4_14() {
    let r = regs();
    for (code, rule) in [
        (&JUMP_S[..], RuleId::Uncond),
        (&CALL[..], RuleId::Uncond),
        (&RTS[..], RuleId::Rts),
        (&JUMP_P0[..], RuleId::Indirect),
    ] {
        let mut m = TimingModel::default();
        let i = ins(code);
        assert_eq!(one(&mut m, BASE, &i, Outcome::Taken(BASE + 0x40), &r), 5);
        assert_eq!(m.stats().rule_cycles[rule as usize], 4, "{rule:?}");
    }
}

#[test]
fn push_multiple_takes_one_cycle_per_register_and_one_more_measured() {
    // p. 4-6: one decode cycle per register; measured on a unit (timing suite pushpop7: a
    // push and a pop of r7:4, p5:3 cost 16): plus B-PUSHPOP, one more per instruction.
    let mut m = TimingModel::default();
    let i = ins(&PUSH_MULTI);
    assert_eq!(
        one(&mut m, BASE, &i, Outcome::Fall, &regs()),
        8,
        "r7:4 and p5:3"
    );
}

#[test]
fn loop_register_restore_listing_p4_31() {
    // "LT0 = [SP++]; LB0 = [SP++]; LC0 = [SP++]; /* This will cause a replay */": p. 4-31 has
    // the LT0/LB0 pops single-cycle with LC0 zero; measured on a unit (timing suite
    // lt0_write_idle, lb0_write_idle: 11 each) they replay as the LC0 pop does. The pops' own
    // B-PUSHPOP cycle comes on top.
    let mut m = TimingModel::default();
    let mut r = regs();
    let c: Vec<u64> = [POP_LT0, POP_LB0, POP_LC0]
        .iter()
        .map(|b| one(&mut m, BASE, &ins(b), Outcome::Fall, &r))
        .collect();
    assert_eq!(c, [12, 12, 12]);
    // With LC0 non-zero, every LT/LB write replays too.
    r.lc[0] = 5;
    let mut m = TimingModel::default();
    let c: Vec<u64> = [POP_LT0, POP_LB0, POP_LC0]
        .iter()
        .map(|b| one(&mut m, BASE, &ins(b), Outcome::Fall, &r))
        .collect();
    assert_eq!(c, [12, 12, 12]);
}

#[test]
fn loop_back_is_free_and_a_gap_costs_three_on_the_first_loop_back_measured() {
    // p. 4-28 says 4; measured on a unit, 3 (timing suite inner_loop8_gap).
    for (setup, first) in [(LSETUP_NEXT, 0u64), (LSETUP_GAP, 3)] {
        let mut m = TimingModel::default();
        let r = regs();
        assert_eq!(one(&mut m, BASE, &ins(&setup), Outcome::Fall, &r), 1);
        let body = ins(&NOP);
        let mut per_iter = Vec::new();
        for _ in 0..3 {
            let a = one(&mut m, BASE + 6, &body, Outcome::Fall, &r);
            let b = one(&mut m, BASE + 8, &body, Outcome::LoopBack { unit: 0 }, &r);
            per_iter.push(a + b);
        }
        assert_eq!(per_iter, [2 + first, 2, 2], "setup {setup:02x?}");
    }
}

#[test]
fn bundle_costs_its_slowest_slot_p4_6() {
    let mut m = TimingModel::default();
    assert_eq!(
        one(&mut m, BASE, &ins(&BUNDLE_PMU), Outcome::Fall, &regs()),
        1
    );
}

#[test]
fn unknown_hazards_charge_nothing_but_count_back_to_back_pairs() {
    let mut m = TimingModel::default();
    let r = regs();
    assert_eq!(one(&mut m, BASE, &ins(&LOAD_R0), Outcome::Fall, &r), 1);
    assert_eq!(
        one(&mut m, BASE + 2, &ins(&ADD_R1_R0), Outcome::Fall, &r),
        1
    );
    assert_eq!(m.stats().rule_hits[RuleId::LoadUse as usize], 1);
    assert_eq!(m.stats().rule_cycles[RuleId::LoadUse as usize], 0);
}

#[test]
fn overridden_hazards_stall_and_distance_hides_them() {
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::LoadUse, 2, CalibrationStatus::Unknown);
    cfg.set_override(RuleId::LoadDag, 3, CalibrationStatus::Unknown);
    let r = regs();
    let mut m = TimingModel::new(cfg.clone());
    one(&mut m, BASE, &ins(&LOAD_R0), Outcome::Fall, &r);
    assert_eq!(
        one(&mut m, BASE + 2, &ins(&ADD_R1_R0), Outcome::Fall, &r),
        3
    );
    let mut m = TimingModel::new(cfg.clone());
    one(&mut m, BASE, &ins(&LOAD_R0), Outcome::Fall, &r);
    one(&mut m, BASE + 2, &ins(&NOP), Outcome::Fall, &r);
    assert_eq!(
        one(&mut m, BASE + 4, &ins(&ADD_R1_R0), Outcome::Fall, &r),
        2
    );
    // p0 = [p1]; r0 = [p0]: the loaded pointer is a DAG operand
    let mut m = TimingModel::new(cfg);
    one(&mut m, BASE, &ins(&LOAD_P0), Outcome::Fall, &r);
    assert_eq!(one(&mut m, BASE + 2, &ins(&LOAD_R0), Outcome::Fall, &r), 4);
    assert_eq!(m.stats().rule_cycles[RuleId::LoadDag as usize], 3);
}

#[test]
fn csync_drains_pending_loads_p7_29() {
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::LoadUse, 3, CalibrationStatus::Unknown);
    cfg.set_override(RuleId::Csync, 0, CalibrationStatus::Unknown);
    let r = regs();
    let mut m = TimingModel::new(cfg);
    one(&mut m, BASE, &ins(&LOAD_R0), Outcome::Fall, &r);
    // the load's 3, the drain's measured one more (csync_after_load), CSYNC's issue
    assert_eq!(one(&mut m, BASE + 2, &ins(&CSYNC), Outcome::Fall, &r), 5);
    // the fixed costs are unknown (0) until overridden; SSYNC adds its own to CSYNC's
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::Csync, 5, CalibrationStatus::Unknown);
    cfg.set_override(RuleId::Ssync, 7, CalibrationStatus::Unknown);
    let mut m = TimingModel::new(cfg);
    assert_eq!(one(&mut m, BASE, &ins(&CSYNC), Outcome::Fall, &r), 6);
    assert_eq!(one(&mut m, BASE + 2, &ins(&SSYNC), Outcome::Fall, &r), 13);
}

#[test]
fn mmr_rules() {
    let r = regs();
    let mmu = Mmu::default();
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::MmrSysRead, 40, CalibrationStatus::Unknown);
    cfg.set_override(RuleId::MmrCoreOrder, 2, CalibrationStatus::Unknown);
    let mut m = TimingModel::new(cfg);
    let ld = ins(&LOAD_R0);
    // core MMR read: same as L1 (0 extra)
    assert_eq!(
        one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1fc0_2104, 4, false)]
        ),
        1
    );
    // a system MMR read costs the (overridden) H-MMR-SYS-READ
    assert_eq!(
        one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x2000_1000, 4, false)]
        ),
        41
    );
    // a core MMR read right after an MMR write waits for it to commit
    one_mem(
        &mut m,
        BASE,
        &ld,
        Outcome::Fall,
        &r,
        &mmu,
        &[(0x1fc0_2104, 4, true)],
    );
    assert_eq!(
        one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1fc0_2108, 4, false)]
        ),
        3
    );
    assert_eq!(m.stats().mem.mmr_sys_reads, 1);
    assert_eq!(m.stats().mem.mmr_core_reads, 2);
}

/// Measured on a unit (the unit bench's calibration round): the core timer's registers cost 3
/// (mmr_core_read_timer, _write_timer), a SEC register read 36 (mmr_sys_read_sec), a posted
/// write to a DMA channel's register 28.2 (mmr_sys_write_dma).
#[test]
fn mmr_regions_measured() {
    let mut r = regs();
    r.syscfg |= 0x200; // MPWEN, as the OS runs
    let mmu = Mmu::default();
    let ld = ins(&LOAD_R0);
    let st = ins(&STORE_R0);
    let at = |i: &Insn, a: u32, w: bool| {
        let mut m = TimingModel::default();
        one_mem(&mut m, BASE, i, Outcome::Fall, &r, &mmu, &[(a, 4, w)])
    };
    assert_eq!(at(&ld, 0x1fc0_3004, false), 3, "TCOUNT read");
    assert_eq!(at(&st, 0x1fc0_3000, true), 3, "TCNTL write");
    assert_eq!(at(&ld, 0x1fc0_2104, false), 1, "another core MMR");
    assert_eq!(at(&ld, 0x2000_4038, false), 36, "SEC0_GSTAT");
    assert_eq!(at(&st, 0x200a_0030, true), 28, "DMA18 STAT, posted");
    assert_eq!(at(&st, 0x2008_1030, true), 28, "DMA17 STAT, posted");
}

/// The run-time costs the timed translator gives an `LSETUP`: LOOP-EXIT-FIRST-ONE for a
/// one-instruction loop of count 1 (loop_setup_one 10.4), LOOP-EXIT-FIRST for a longer one,
/// LOOP-FIRST-SOFF for a loop that runs twice or more with its top away from the LSETUP.
#[test]
fn lsetup_costs_by_count_and_shape() {
    let mut m = TimingModel::default();
    let v = |k| TimingConfig::new().value(k);
    assert_eq!(
        m.lsetup_cost(0x100, 0x100, 1, false),
        v(RuleId::LoopExitFirstOne)
    );
    assert_eq!(v(RuleId::LoopExitFirstOne), 10);
    assert_eq!(
        m.lsetup_cost(0x100, 0x104, 1, false),
        v(RuleId::LoopExitFirst)
    );
    assert_eq!(
        m.lsetup_cost(0x100, 0x104, 2, true),
        v(RuleId::LoopFirstSoff)
    );
    assert_eq!(m.lsetup_cost(0x100, 0x104, 2, false), 0);
    assert_eq!(m.lsetup_cost(0x100, 0x104, 0, true), 0);
}

/// The boot ROM's arithmetic helpers take their measured constants (B-ROM-DIV, the second
/// calibration's rom_* rows less the call); routines the model does not price nothing.
#[test]
fn rom_arithmetic_routines_cost_their_measurement() {
    let mut m = TimingModel::default();
    let mmu = Mmu::default();
    let mut r = |pc| m.rom_routine(pc, [0; 3], 0, &mmu);
    assert_eq!(r(0x0402_058c), 42);
    assert_eq!(r(0x0402_0b84), 42);
    assert_eq!(r(0x0402_1ac0), 39, "f32 multiply");
    assert_eq!(r(0x0402_18e2), 51, "f32 add");
    assert_eq!(r(0x0402_19e4), 223, "f32 divide");
    assert_eq!(r(0x0402_17fc), 8, "f32 compare");
    assert_eq!(r(0x0402_1854), 19, "i32 to f32");
    assert_eq!(r(0x0402_0fd8), 17, "f32 to i32");
    assert_eq!(r(0x0402_0c02), 219, "u64 divide");
    assert_eq!(r(0x0402_0000), 0);
}

/// memset and memcpy in L1 cost B-ROM-MEM-CALL and a cycle a word (memset_l1_* 44, 92, 284
/// a call with the caller's 13); misaligned copies a byte at a time (B-ROM-MEM-BYTE).
#[test]
fn rom_memory_routines_run_their_loop_through_the_data_side() {
    let mut m = TimingModel::default();
    let mmu = Mmu::default();
    let l1 = 0x1190_0000;
    assert_eq!(
        m.rom_routine(0x0402_2ea8, [l1, 0x5a, 1024], 0, &mmu),
        16 + 256
    );
    assert_eq!(m.rom_routine(0x0402_2ea8, [l1, 0x5a, 64], 0, &mmu), 16 + 16);
    assert_eq!(
        m.rom_routine(0x0402_2ea8, [l1 + 1, 0x5a, 9], 0, &mmu),
        16 + 3 * 3 + 1 + 2 * 3,
        "three bytes, a word, two bytes"
    );
    assert_eq!(
        m.rom_routine(0x0402_01c4, [l1 + 0x800, 0x1180_0000, 1024], 0, &mmu),
        16 + 256,
        "block A to block B: no collisions"
    );
    assert_eq!(
        m.rom_routine(0x0402_01c4, [l1 + 3, 0x1180_0001, 64], 0, &mmu),
        16 + 64 * 3
    );
    let before = m.pipe().now;
    assert_eq!(m.rom_routine(0x0402_01c4, [l1, l1, 0], 1_000_000, &mmu), 16);
    assert!(
        m.pipe().now >= 1_000_016 && before < 1_000_000,
        "the clock moves to the call"
    );
}

/// A block that is its own loop pays the stalls a pass takes from the previous pass: a pointer
/// chase `P0 = [P0]` costs the load-to-address hazard across the loop-back (chase_l1a 4.0).
#[test]
fn a_loop_block_pays_the_stalls_across_its_loop_back() {
    let cfg = TimingConfig::new();
    let chase = ins(&[0x40, 0x91]); // p0 = [p0];
    let once = block::timeline_loop(&cfg, &[&chase], false, true);
    let looped = block::timeline_loop(&cfg, &[&chase], true, true);
    let two = block::timeline(&cfg, &[&chase, &chase]);
    assert_eq!(two.cum, [1, 5], "the loaded pointer, not a post-modify");
    assert_eq!(once.cum, [1]);
    assert_eq!(looped.cum, [4], "1 + H-LOAD-DAG 3");
}

/// A load's slack: the cycles its block leaves before the first reader of its result (less that
/// use's hazard latency); to the block's end when nothing in it reads the result; none to
/// wait for in a loop that never reads it.
#[test]
fn load_slack_is_the_distance_to_its_first_reader() {
    let cfg = TimingConfig::new();
    let ld = ins(&LOAD_R0);
    let nop = ins(&NOP);
    let add = ins(&ADD_R1_R0);
    let t = block::timeline_loop(&cfg, &[&ld, &add], false, true);
    assert_eq!(t.slack, [(0, 1)]);
    let t = block::timeline_loop(&cfg, &[&ld, &nop, &nop, &add], false, true);
    assert_eq!(t.slack, [(0, 3)]);
    let t = block::timeline_loop(&cfg, &[&ld, &nop], false, true);
    assert_eq!(t.slack, [(0, 2)], "to the block's end");
    let t = block::timeline_loop(&cfg, &[&ld, &nop], false, false);
    assert!(t.slack.is_empty(), "a capped block: unknown");
    let t = block::timeline_loop(&cfg, &[&ld, &nop], true, true);
    assert_eq!(t.slack, [(0, u16::MAX)], "a loop that never reads it");
}

#[test]
fn exception_charges_an_issue_cycle_when_nothing_issued() {
    // EVT-ENTRY measured 13 (excpt_rtx)
    let mut m = TimingModel::default();
    assert_eq!(m.exception(BASE), 1 + 13);
    let r = regs();
    assert_eq!(m.pre(BASE, &ins(&PUSH_MULTI), &r, &Mmu::default()), 8);
    assert_eq!(m.exception(BASE), 13, "pre already charged the issue");
    assert_eq!(
        m.stats().cycles,
        1 + 13 + 8 + 13,
        "both count toward the total"
    );
}

#[test]
fn block_cost_matches_the_per_instruction_sum() {
    let cfg = TimingConfig::new();
    let block = [
        ins(&LOAD_R0),
        ins(&ADD_R1_R0),
        ins(&PUSH_MULTI),
        ins(&BRCC_BP),
    ];
    let bc = block_cost(&cfg, &block);
    assert_eq!((bc.insns, bc.issue, bc.stall), (4, 11, 0));
    assert_eq!((bc.exit_fall, bc.exit_taken), (8, 4));
    for taken in [false, true] {
        let mut m = TimingModel::new(cfg.clone());
        let r = regs();
        let mut sum = 0;
        for (k, i) in block.iter().enumerate() {
            let out = if k + 1 == block.len() && taken {
                Outcome::Taken(BASE)
            } else {
                Outcome::Fall
            };
            sum += one(&mut m, BASE + 2 * k as u32, i, out, &r);
        }
        assert_eq!(sum, bc.cycles(taken), "taken {taken}");
    }
    // the static figure keeps intra-block stalls
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::LoadUse, 2, CalibrationStatus::Unknown);
    let bc = block_cost(&cfg, &block[..2]);
    assert_eq!((bc.issue, bc.stall), (4, 2));
}

#[test]
fn profile_records_blocks_functions_and_cycles_reads() {
    let mut m = TimingModel::default();
    m.set_profiling(true);
    let mut r = regs();
    r.cycles = 1234;
    one(&mut m, BASE, &ins(&CALL), Outcome::Taken(BASE + 0x100), &r);
    one(&mut m, BASE + 0x100, &ins(&READ_CYCLES), Outcome::Fall, &r);
    one(
        &mut m,
        BASE + 0x102,
        &ins(&RTS),
        Outcome::Taken(BASE + 4),
        &r,
    );
    let p = m.profile().unwrap();
    let f = p.functions[&(BASE + 0x100)];
    assert_eq!((f.calls, f.exclusive, f.inclusive), (1, 6, 6));
    assert_eq!(p.cycles_reads, [(BASE + 0x100, 1234)]);
    assert_eq!(p.blocks[&(BASE + 0x100)].insns, 2);
    let rep = m.report(&|a| (a == BASE + 0x100).then(|| "callee".to_string()), 5);
    assert!(rep.contains("callee") && rep.contains("BR-UNCOND") && rep.contains("BR-RTS"));
}

#[test]
fn profile_closes_calls_that_return_without_rts() {
    // A call the functional ROM serves through its trap comes back at the return address with
    // no RTS on the interpreter: the next block there closes the frame.
    let mut m = TimingModel::default();
    m.set_profiling(true);
    let r = regs();
    one(&mut m, BASE, &ins(&CALL), Outcome::Taken(0x0400_0100), &r);
    one(&mut m, BASE + 4, &ins(&NOP), Outcome::Fall, &r);
    let p = m.profile().unwrap();
    assert_eq!(p.depth(), 0);
    // the functional ROM ran it outside the interpreter: no model cycles inside the call
    assert_eq!(p.functions[&0x0400_0100].inclusive, 0);
    assert_eq!(p.functions[&0x0400_0100].calls, 1);
    // A recursive call site: two frames with one return address; a real RTS pops only one.
    let mut m = TimingModel::default();
    m.set_profiling(true);
    let f = BASE + 0x100;
    one(&mut m, BASE, &ins(&CALL), Outcome::Taken(f), &r);
    one(&mut m, f, &ins(&CALL), Outcome::Taken(f), &r);
    one(&mut m, f, &ins(&RTS), Outcome::Taken(f + 4), &r);
    one(&mut m, f + 4, &ins(&NOP), Outcome::Fall, &r);
    assert_eq!(m.profile().unwrap().depth(), 1);
}

#[test]
fn snapshot_round_trip_is_the_identity_and_continues_identically() {
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::LoadUse, 2, CalibrationStatus::MeasuredCorrected);
    let mut a = TimingModel::new(cfg);
    let r = regs();
    one(&mut a, BASE, &ins(&LOAD_R0), Outcome::Fall, &r);
    let mut snap = Vec::new();
    a.write_to(&mut snap).unwrap();
    let mut b = TimingModel::default();
    b.read_from(&mut snap.as_slice()).unwrap();
    let mut again = Vec::new();
    b.write_to(&mut again).unwrap();
    assert_eq!(snap, again);
    let ca = one(&mut a, BASE + 2, &ins(&ADD_R1_R0), Outcome::Fall, &r);
    let cb = one(&mut b, BASE + 2, &ins(&ADD_R1_R0), Outcome::Fall, &r);
    assert_eq!((ca, cb), (3, 3));
    assert_eq!(a.stats(), b.stats());
}

#[test]
fn overrides_parse_and_report_their_status() {
    let mut cfg = TimingConfig::new();
    cfg.parse_overrides(
        "# measured\nH-LOAD-USE 1 measured-corrected\nBR-COND-T-OK 4 measured-matches\n",
    )
    .unwrap();
    assert_eq!(cfg.value(RuleId::LoadUse), 1);
    assert_eq!(
        cfg.status(RuleId::CondTOk),
        CalibrationStatus::MeasuredMatches
    );
    assert!(cfg.parse_overrides("NO-SUCH 1").is_err());
    let v: Vec<RuleView> = cfg.rules().collect();
    assert_eq!(v.len(), RuleId::COUNT);
    assert!(v[RuleId::LoadUse as usize].overridden);
}

#[test]
fn every_rule_is_documented() {
    let doc = include_str!("../../../../docs/timing_model.md");
    for r in RULES {
        assert!(
            doc.contains(&format!("`{}`", r.key)),
            "{} is missing from docs/timing_model.md",
            r.key
        );
    }
}

#[cfg(feature = "timing-data")]
mod data {
    use super::*;

    #[test]
    fn same_sub_bank_loads_in_a_bundle_stall_one_cycle_p9_8() {
        // The PMU example: I0 and I1 into the same sub-bank of block A collide once.
        let i = ins(&BUNDLE_PMU);
        let r = regs();
        let mmu = Mmu::default();
        let mut m = TimingModel::default();
        let same = [(0x1180_1000, 4, false), (0x1180_1ff0, 4, false)];
        assert_eq!(one_mem(&mut m, BASE, &i, Outcome::Fall, &r, &mmu, &same), 2);
        assert_eq!(m.stats().mem.subbank_collisions, 1);
        // different blocks never collide (p. 7-8)
        let apart = [(0x1180_1000, 4, false), (0x1190_1000, 4, false)];
        assert_eq!(
            one_mem(&mut m, BASE, &i, Outcome::Fall, &r, &mmu, &apart),
            1
        );
    }

    #[test]
    fn crossed_access_costs_one_extra_cycle_p7_35() {
        let r = regs();
        let mmu = Mmu::default();
        let mut m = TimingModel::default();
        let ld = ins(&LOAD_R0);
        assert_eq!(
            one_mem(
                &mut m,
                BASE,
                &ld,
                Outcome::Fall,
                &r,
                &mmu,
                &[(0x1180_0002, 4, false)]
            ),
            1
        );
        assert_eq!(
            one_mem(
                &mut m,
                BASE,
                &ld,
                Outcome::Fall,
                &r,
                &mmu,
                &[(0x1180_0006, 4, false)]
            ),
            2
        );
    }

    /// A load of R0 from `a` and an instruction reading R0 right after it: the cycles both
    /// take beyond the reader's own one (a miss's line fill does not block the load; its
    /// reader waits for the word, PRM p. 7-42).
    pub(super) fn load_use(m: &mut TimingModel, mmu: &Mmu, a: u32) -> u64 {
        let r = regs();
        let c = one_mem(
            m,
            BASE,
            &ins(&LOAD_R0),
            Outcome::Fall,
            &r,
            mmu,
            &[(a, 4, false)],
        );
        c + one(m, BASE + 2, &ins(&ADD_R1_R0), Outcome::Fall, &r) - 1
    }

    /// A store of R0 to `a`: its cycles.
    fn store(m: &mut TimingModel, mmu: &Mmu, a: u32) -> u64 {
        let r = regs();
        one_mem(
            m,
            BASE,
            &ins(&STORE_R0),
            Outcome::Fall,
            &r,
            mmu,
            &[(a, 4, true)],
        )
    }

    #[test]
    fn data_cache_misses_pay_the_region_latency_and_hits_are_free() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (1 << 2); // ENCPLB, block A as cache
        mmu.dcplb_dflt = 1; // system space write-back
        let mut cfg = TimingConfig::new();
        cfg.set_override(RuleId::MemDdrFill, 30, CalibrationStatus::Unknown);
        cfg.set_override(RuleId::MemDdr, 30, CalibrationStatus::Unknown);
        cfg.set_override(RuleId::Victim, 4, CalibrationStatus::Unknown);
        // the fill's own length and the DDR row are other tests' business
        cfg.set_override(RuleId::MemDdrLine, 0, CalibrationStatus::Unknown);
        cfg.set_override(RuleId::MemBeat, 0, CalibrationStatus::Unknown);
        cfg.set_override(RuleId::DdrPage, 0, CalibrationStatus::Unknown);
        let mut m = TimingModel::new(cfg);
        assert_eq!(load_use(&mut m, &mmu, 0x8000_0000), 1 + 30, "miss");
        assert_eq!(load_use(&mut m, &mmu, 0x8000_001c), 1, "same line");
        assert_eq!(
            store(&mut m, &mmu, 0x8000_0000),
            1,
            "write hit, line now dirty"
        );
        // two more lines of the same set (16 KB apart for a 2-way 256-set block) evict it
        assert_eq!(load_use(&mut m, &mmu, 0x8000_2000), 1 + 30);
        assert_eq!(
            load_use(&mut m, &mmu, 0x8000_4000),
            1 + 4 + 30,
            "fill plus the dirty victim"
        );
        let s = m.stats().mem;
        assert_eq!(
            (s.dcache_hits, s.dcache_misses, s.dcache_victims),
            (2, 3, 1)
        );
        // uncached (CPLBs off): every load pays the latency
        let mut m = TimingModel::new(m.config().clone());
        let off = Mmu::default();
        assert_eq!(load_use(&mut m, &off, 0x8000_0000), 31);
    }

    /// Measured on a unit (the unit bench's calibration round): a DDR line fill delivers its
    /// critical word MEM-DDR-FILL after it starts (MEM-DDR-PAGE more in a new 2 KB row), its
    /// other words a beat apart in the wrapping order, and holds the interface MEM-DDR-LINE,
    /// so the next line's fill starts after it.
    #[test]
    fn ddr_line_fills_deliver_the_critical_word_first_and_queue_measured() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (3 << 2); // ENCPLB, blocks A and B as cache (the unit's DCTL 0x20f)
        mmu.dcplb_dflt = 5; // system space write-through (the unit's DDR: CPROPS 5)
        let mut m = TimingModel::default();
        // the first fill: a new row (13) and the critical word (64)
        assert_eq!(load_use(&mut m, &mmu, 0x8000_0000), 1 + 13 + 64);
        // the line's next beat follows the critical one (MEM-BURST-BEAT 2); the word was
        // there already by the time the load issues after the reader
        assert_eq!(load_use(&mut m, &mmu, 0x8000_0008), 1);
        // the next line: its fill waits for the interface (23 + 13 after the first's start,
        // which is already 78 cycles back), then the critical word
        assert_eq!(load_use(&mut m, &mmu, 0x8000_0020), 1 + 64);
        // another row
        assert_eq!(load_use(&mut m, &mmu, 0x8000_0800), 1 + 13 + 64);
    }

    /// Two misses in a row overlap: the second fill starts when the first frees the interface,
    /// not when its word arrives (PRM p. 7-42, the fill buffers).
    #[test]
    fn independent_misses_overlap() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (3 << 2);
        mmu.dcplb_dflt = 5;
        let r = regs();
        let mut m = TimingModel::default();
        let ld = ins(&LOAD_R0);
        let a = one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x8000_0000, 4, false)],
        );
        let b = one_mem(
            &mut m,
            BASE + 2,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x8000_0020, 4, false)],
        );
        assert_eq!((a, b), (1, 1), "neither load waits for its line");
        // the reader waits for the second line's word: it starts at the first's start plus
        // the line (13 + 23) and arrives 64 later
        let c = one(&mut m, BASE + 4, &ins(&ADD_R1_R0), Outcome::Fall, &r);
        // (the first fill starts as its load's issue ends)
        assert_eq!(1 + 1 + c, 1 + (13 + 23) + 64 + 1);
    }

    /// Loads complete in order: an L1 load after a miss waits for the miss's data, so the
    /// address it loads, used by the next load, comes after the line (dc_indep_miss 67.8: the
    /// list kernel's address loads behind independent misses).
    #[test]
    fn a_load_after_a_miss_completes_after_it() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (1 << 2);
        mmu.dcplb_dflt = 5;
        let r = regs();
        let mut m = TimingModel::default();
        let miss = one_mem(
            &mut m,
            BASE,
            &ins(&LOAD_R0),
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x8000_0000, 4, false)],
        );
        assert_eq!(miss, 1, "the miss itself goes on");
        // p0 = [p1] from L1, then r0 = [p0]: the address waits for the line's word
        let l1 = one_mem(
            &mut m,
            BASE + 2,
            &ins(&LOAD_P0),
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1190_0000, 4, false)],
        );
        let next = one_mem(
            &mut m,
            BASE + 4,
            &ins(&LOAD_R0),
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1190_0004, 4, false)],
        );
        assert_eq!(miss + l1 + next, 1 + 13 + 64 + 1 + 3);
    }

    /// The timed translator's slack: in the list kernel (`P1 = [P0++]; R1 = [P1];` as a loop),
    /// the DDR load's own result is never read, but the next address load is, so the miss
    /// stalls the core (dc_way_s8192_m3 80, dc_indep_miss 67.8); a lone load loop does not
    /// stall (dc_line_s32_cold 22.8, the fills overlapping).
    #[test]
    fn the_slack_of_a_load_ends_at_a_later_load_s_use() {
        let cfg = TimingConfig::new();
        let addr = ins(&[0x41, 0x90]); // p1 = [p0++];
        let data = ins(&[0x09, 0x91]); // r1 = [p1];
        let t = block::timeline_loop(&cfg, &[&addr, &data], true, true);
        let s: Vec<(u32, u16)> = t.slack.clone();
        assert_eq!(s, [(0, 1), (1, 2)], "{s:?}");
        let alone = ins(&[0x01, 0x90]); // r1 = [p0++];
        let t = block::timeline_loop(&cfg, &[&alone], true, true);
        assert_eq!(t.slack, [(0, u16::MAX)]);
    }

    /// Stores to one word overwrite it in the newest Read/Write buffer entry until it drains:
    /// a store every cycle to one address costs one (st32_fixed_ddr 1.0 on the slave), a push
    /// and pop of one register with the stack in DDR four the pair (push_one_ddr 4.0).
    #[test]
    fn stores_to_one_word_merge_until_the_entry_drains() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (1 << 2);
        mmu.dcplb_dflt = 5;
        let r = regs();
        let n = 512u32;
        let mut m = TimingModel::default();
        let total: u64 = (0..n).map(|_| store(&mut m, &mmu, 0x8001_0000)).sum();
        let per = total as f64 / f64::from(n);
        assert!(per < 1.2, "{per}");
        let mut m = TimingModel::default();
        let mut total = 0;
        for _ in 0..n {
            total += store(&mut m, &mmu, 0x8001_0000);
            for _ in 0..3 {
                total += one(&mut m, BASE + 2, &ins(&NOP), Outcome::Fall, &r);
            }
        }
        let per = total as f64 / f64::from(n);
        assert!(per < 4.3, "{per}");
    }

    /// Stores to system memory go through the Read/Write buffer (D-WRITE-BUFFER): a store
    /// takes an entry, or gathers into the newest when it has the same 8-byte block and has
    /// not started to drain; entries drain one after another (D-WRITE-DDR, D-WRITE-GATHER,
    /// D-WRITE-L2); a store with every entry taken waits for the oldest.
    #[test]
    fn stores_queue_in_the_write_buffer_measured() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (3 << 2);
        mmu.dcplb_dflt = 5;
        let mut m = TimingModel::default();
        // one a line: six entries take them, the seventh waits for the first
        let c: Vec<u64> = (0..8)
            .map(|k| store(&mut m, &mmu, 0x8001_0000 + 32 * k))
            .collect();
        assert_eq!(&c[..6], &[1; 6], "{c:?}");
        assert_eq!(&c[6..], &[3, 7], "then one a drain (st32_ddr 6.9)");
        // sequential words: two to an entry, 8 an entry (st_ddr 3.94 a store)
        let mut m = TimingModel::default();
        let n = 1024u32;
        let total: u64 = (0..n)
            .map(|k| store(&mut m, &mmu, 0x8001_0000 + 4 * k))
            .sum();
        let per = total as f64 / f64::from(n);
        assert!((3.5..4.3).contains(&per), "{per}");
        // two cycles apart they still gather (copy_ddr 3.9), three apart not (rmw_ddr 6.7)
        let r = regs();
        for (gap, want) in [(1u32, 4.0), (2, 7.0)] {
            let mut m = TimingModel::default();
            let mut total = 0;
            for k in 0..n {
                total += store(&mut m, &mmu, 0x8001_0000 + 4 * k);
                for _ in 0..gap {
                    total += one(&mut m, BASE + 2, &ins(&NOP), Outcome::Fall, &r);
                }
            }
            let per = total as f64 / f64::from(n);
            assert!((per - want).abs() < 0.2, "{gap} between: {per}");
        }
        // L2: 3 an entry, sequential words 1.5 a store (st_l2 1.49)
        let mut m = TimingModel::default();
        let total: u64 = (0..n)
            .map(|k| store(&mut m, &mmu, 0x0802_0000 + 4 * k))
            .sum();
        let per = total as f64 / f64::from(n);
        assert!((1.3..1.8).contains(&per), "{per}");
        // two cycles apart they take an entry each (copy_l2 3.0)
        let mut m = TimingModel::default();
        let mut total = 0;
        for k in 0..n {
            total += store(&mut m, &mmu, 0x0802_0000 + 4 * k);
            total += one(&mut m, BASE + 2, &ins(&NOP), Outcome::Fall, &r);
        }
        let per = total as f64 / f64::from(n);
        assert!((per - 3.0).abs() < 0.1, "{per}");
    }
}

#[cfg(feature = "timing-fetch")]
mod fetch {
    use super::*;

    #[test]
    fn instruction_cache_and_uncached_fetch() {
        let r = regs();
        let mut mmu = Mmu::default();
        let mut cfg = TimingConfig::new();
        cfg.set_override(RuleId::MemL2, 10, CalibrationStatus::Unknown);
        // the mechanism: a cached fill here costs what MEM-L2-READ does (measured, F-FETCH-L2 is 0)
        cfg.set_override(RuleId::FetchMissL2, 10, CalibrationStatus::Unknown);
        let nop = ins(&NOP);
        // L1 instruction SRAM: free
        let mut m = TimingModel::new(cfg.clone());
        assert_eq!(one(&mut m, BASE, &nop, Outcome::Fall, &r), 1);
        // uncached L2: one 64-bit fetch per line, each paying the latency
        let l2 = 0x0800_0000;
        let mut m = TimingModel::new(cfg.clone());
        let c: Vec<u64> = (0..5)
            .map(|k| one_mem(&mut m, l2 + 2 * k, &nop, Outcome::Fall, &r, &mmu, &[]))
            .collect();
        assert_eq!(c, [11, 1, 1, 1, 11]);
        // cached: a 32-byte line fills once
        mmu.ictl = 2 | 4;
        mmu.icplb_dflt = 1;
        let mut m = TimingModel::new(cfg);
        let c: u64 = (0..16)
            .map(|k| one_mem(&mut m, l2 + 2 * k, &nop, Outcome::Fall, &r, &mmu, &[]))
            .sum();
        assert_eq!(c, 16 + 10);
        assert_eq!(m.stats().mem.icache_misses, 1);
        assert_eq!(m.stats().mem.icache_hits, 3);
    }

    /// The BP table (BR-BP-TABLE, BR-BP-REPLACE): two branches a row of 128 by address bits
    /// 9:3; a third in a full row is learned only every eighth time, so with k branches cycling
    /// through a row two stay held (bp_lines_384: 4.88 a branch on the unit, 2 held, 9 not).
    #[test]
    fn the_bp_table_holds_two_branches_a_row() {
        let mut m = TimingModel::default();
        // 256 branches one a 64-bit line: two a row, all learned on the first pass and
        // predicted from the third (BR-BP-CONFIRM, bp_cold 9.0, bp_pass2 8.5)
        let lines: Vec<u32> = (0..256).map(|k| 0x8000_0000 + 8 * k).collect();
        let held =
            |m: &mut TimingModel, l: &[u32]| l.iter().filter(|&&pc| m.bp_lookup(pc).0).count();
        assert_eq!(held(&mut m, &lines), 0, "a cold table");
        assert_eq!(held(&mut m, &lines), 0, "the second pass");
        assert_eq!(held(&mut m, &lines), 256);
        // 384: three a row; after warming, about two of three predicted a pass (bp_lines_384
        // 4.88), over passes enough for the replacements' cycle
        let mut m = TimingModel::default();
        let lines: Vec<u32> = (0..384).map(|k| 0x8100_0000 + 8 * k).collect();
        for _ in 0..8 {
            held(&mut m, &lines);
        }
        let h: usize = (0..32).map(|_| held(&mut m, &lines)).sum::<usize>() / 32;
        let cost = (2 * h + 9 * (384 - h)) as f64 / 384.0;
        assert!((4.4..5.4).contains(&cost), "{h} held: {cost} a branch");
        // a row's count moves when the row changes, not on a hit
        let mut m = TimingModel::default();
        let (_, g) = m.bp_lookup(0x8200_0000);
        let before = m.fetch_gens()[g];
        assert!(!m.bp_lookup(0x8200_0000).0, "not yet predicted");
        assert!(m.bp_lookup(0x8200_0000).0);
        assert_eq!(m.fetch_gens()[g], before);
        // the row is address bits 9:3; every row's count moves when BPEN changes
        assert_eq!(m.bp_row(0x8200_0000), g);
        assert_eq!(m.bp_row(0x8200_0400), g);
        assert_ne!(m.bp_row(0x8200_0008), g);
        m.bp_moved();
        assert_ne!(m.fetch_gens()[g], before);
        assert!(m.bp_lookup(0x8200_0000).0, "the table itself is kept");
    }

    /// With BPEN set, a taken branch the table does not predict costs its static rule;
    /// predicted, its BR-BP-* rule (bp_cold 9.0, bp_pass2 8.5, bp_warm 1.95 a branch with a
    /// NOP).
    #[test]
    fn a_taken_branch_off_the_bp_table_costs_its_static_latency() {
        let mut r = regs();
        r.syscfg |= 0x100;
        let mut m = TimingModel::default();
        let br = ins(&BRCC);
        let mut at = || one(&mut m, BASE, &br, Outcome::Taken(BASE - 2), &r);
        assert_eq!([at(), at(), at()], [1 + 8, 1 + 8, 1 + 1]);
    }

    /// DDR code: lines one after another stream (F-FETCH-DDR, ic_line_s32_cold), a line that
    /// does not follow the last fill waits for its word (F-FETCH-DDR-JUMP, ic_line_s128_cold
    /// 69 against 4.9 warm), plus MEM-DDR-PAGE in a new row with the data side built.
    #[test]
    fn a_ddr_fetch_miss_off_the_stream_waits_for_its_word() {
        let r = regs();
        let mut mmu = Mmu::default();
        mmu.ictl = 2 | 4;
        mmu.icplb_dflt = 1;
        let nop = ins(&NOP);
        let ddr = 0x8000_0000;
        let mut m = TimingModel::default();
        let page = if cfg!(feature = "timing-data") { 13 } else { 0 };
        let at = |m: &mut TimingModel, pc| one_mem(m, pc, &nop, Outcome::Fall, &r, &mmu, &[]);
        assert_eq!(
            at(&mut m, ddr),
            1 + 64 + page,
            "the first line: a new stream"
        );
        assert_eq!(at(&mut m, ddr + 32), 1 + 12, "the next line streams");
        assert_eq!(at(&mut m, ddr + 160), 1 + 64, "off the stream, same row");
        assert_eq!(at(&mut m, ddr + 4096), 1 + 64 + page, "and in a new row");
        assert_eq!(at(&mut m, ddr + 160), 1, "a hit");
    }
}

#[cfg(feature = "timing-dma")]
mod dma {
    use super::*;

    #[test]
    fn a_dma_read_holds_the_sub_bank_for_three_cycles_p7_34() {
        let r = regs();
        let mmu = Mmu::default();
        let mut m = TimingModel::default();
        let ld = ins(&LOAD_R0);
        let now = m.now();
        m.dma_access(0x1180_0000, false, now);
        let c = one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1180_0000, 4, false)],
        );
        assert_eq!(
            c,
            1 + 3,
            "the core waits out the DMA read (fairness unknown: DMA wins)"
        );
        let now = m.now();
        m.dma_access(0x1180_0000, true, now);
        let c = one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x1190_0000, 4, false)],
        );
        assert_eq!(c, 1, "another block does not wait");
        assert_eq!(m.stats().mem.dma_collisions, 1);
    }
}

#[test]
fn load_reads_an_overrides_file_and_names_it_in_errors() {
    let dir = std::env::temp_dir().join(format!("cpubf-load-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ok = dir.join("ok.txt");
    std::fs::write(&ok, "H-LOAD-USE 1 measured-corrected\n").unwrap();
    let c = TimingConfig::load(Some(&ok)).unwrap();
    assert_eq!(c.value(RuleId::LoadUse), 1);
    assert_eq!(
        c.status(RuleId::LoadUse),
        CalibrationStatus::MeasuredCorrected
    );
    assert_eq!(TimingConfig::load(None).unwrap().value(RuleId::LoadUse), 0);
    let bad = dir.join("bad.txt");
    std::fs::write(&bad, "NO-SUCH-RULE 3\n").unwrap();
    let e = TimingConfig::load(Some(&bad)).unwrap_err();
    assert!(e.contains("bad.txt"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn keep_timing_model_survives_a_restore_of_a_snapshot_without_one() {
    use crate::interp::Interp;
    use cpu_api::Cpu;
    let plain = Interp::new();
    let mut snap = Vec::new();
    plain.snapshot(&mut snap).unwrap();

    let mut kept = Interp::new();
    kept.keep_timing_model(TimingConfig::new());
    assert_eq!(kept.timing_mode(), TimingMode::Model);
    kept.restore(&mut snap.as_slice()).unwrap();
    assert_eq!(kept.timing_mode(), TimingMode::Model);

    // Without it the snapshot's mode wins, as before.
    let mut set = Interp::new();
    set.set_timing_model(TimingModel::new(TimingConfig::new()));
    set.restore(&mut snap.as_slice()).unwrap();
    assert_eq!(set.timing_mode(), TimingMode::OnePerInstruction);
}

/// Hazards and base costs measured on a unit (OP-XY master, timing suite, 2026-12-02). Each
/// case is a back-to-back pair; the figure is the second instruction's cost.
mod measured {
    use super::*;

    // Encodings from bfin-elf-as.
    const P2_R6: [u8; 2] = [0x16, 0x32]; // P2 = R6;
    const LOAD_R0_P2: [u8; 2] = [0x10, 0x91]; // R0 = [P2];
    const I2_R6: [u8; 2] = [0x16, 0x34]; // I2 = R6;
    const LOAD_R0_I2: [u8; 2] = [0x10, 0x9d]; // R0 = [I2];
    const M2_R0: [u8; 2] = [0x30, 0x34]; // M2 = R0;
    const LOAD_R1_I0_M2: [u8; 2] = [0xc1, 0x9d]; // R1 = [I0 ++ M2];
    const ADD_R0: [u8; 2] = [0x11, 0x50]; // R0 = R1 + R2;
    const MAC_A0_R0: [u8; 4] = [0x03, 0xc0, 0x02, 0x00]; // A0 = R0.L * R2.L;
    const STORE_P1: [u8; 2] = [0x08, 0x93]; // [P1] = R0;
    const PUSH_R0: [u8; 2] = [0x40, 0x01]; // [--SP] = R0;
    const POP_R0: [u8; 2] = [0x30, 0x90]; // R0 = [SP++];

    fn pair(a: &[u8], b: &[u8]) -> u64 {
        let mut m = TimingModel::default();
        let r = regs();
        one(&mut m, BASE, &ins(a), Outcome::Fall, &r);
        one(&mut m, BASE + 4, &ins(b), Outcome::Fall, &r)
    }

    #[test]
    fn dag_write_then_use_by_register_file() {
        assert_eq!(pair(&P2_R6, &LOAD_R0_P2), 1 + 4, "dag_raw_p_d0");
        assert_eq!(pair(&I2_R6, &LOAD_R0_I2), 1 + 5, "dag_raw_i");
        assert_eq!(pair(&M2_R0, &LOAD_R1_I0_M2), 1 + 1, "dag_raw_m");
    }

    #[test]
    fn load_pointer_then_use_is_three() {
        assert_eq!(pair(&LOAD_P0, &LOAD_R0), 1 + 3, "load_dag_d0");
    }

    #[test]
    fn alu_result_to_a_multiplier_operand_is_one_to_an_alu_none() {
        assert_eq!(pair(&ADD_R0, &MAC_A0_R0), 1 + 1, "compute_raw_mac");
        assert_eq!(pair(&ADD_R0, &ADD_R1_R0), 1, "compute_raw_alu");
        assert_eq!(pair(&LOAD_R0, &ADD_R1_R0), 1, "load_use_alu_d0");
    }

    #[test]
    fn single_push_and_pop_cost_two() {
        assert_eq!(pair(&NOP, &PUSH_R0), 2, "pushpop1");
        assert_eq!(pair(&NOP, &POP_R0), 2, "pushpop1");
    }

    #[test]
    fn syncs_cost_and_wait_for_a_store() {
        assert_eq!(pair(&NOP, &CSYNC), 15, "csync");
        assert_eq!(pair(&NOP, &SSYNC), 26, "ssync");
        assert_eq!(pair(&STORE_P1, &CSYNC), 22, "csync_after_store");
        assert_eq!(pair(&STORE_P1, &SSYNC), 33, "ssync_after_store");
        assert_eq!(pair(&LOAD_R0, &CSYNC), 16, "csync_after_load");
    }

    #[test]
    fn ssync_after_a_system_mmr_write_waits_twelve_more() {
        let mut m = TimingModel::default();
        let mut r = regs();
        r.syscfg |= 0x200; // MPWEN, as on the unit
        let st = ins(&STORE_P1);
        let mmu = Mmu::default();
        let w = one_mem(
            &mut m,
            BASE,
            &st,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x2004_0010, 4, true)],
        );
        assert_eq!(w, 1 + 22, "mmr_sys_write");
        let s = one(&mut m, BASE + 2, &ins(&SSYNC), Outcome::Fall, &r);
        assert_eq!(s, 26 + 12, "ssync_after_mmr_write");
    }

    #[test]
    fn a_loop_that_ends_on_its_first_pass_costs_four() {
        // LSETUP (top next), then the body's last instruction at LB with LC 1, falling out.
        let mut m = TimingModel::default();
        let mut r = regs();
        one(&mut m, BASE, &ins(&LSETUP_NEXT), Outcome::Fall, &r);
        r.lc[0] = 1;
        r.lb[0] = BASE + 8;
        let c = one(&mut m, BASE + 8, &ins(&NOP), Outcome::Fall, &r);
        assert_eq!(c, 1 + 4, "inner_loop1");
        // after a loop-back the exit is free
        let mut m = TimingModel::default();
        one(&mut m, BASE, &ins(&LSETUP_NEXT), Outcome::Fall, &r);
        r.lc[0] = 2;
        one(
            &mut m,
            BASE + 8,
            &ins(&NOP),
            Outcome::LoopBack { unit: 0 },
            &r,
        );
        r.lc[0] = 1;
        let c = one(&mut m, BASE + 8, &ins(&NOP), Outcome::Fall, &r);
        assert_eq!(c, 1, "inner_loop8");
    }
}

#[cfg(feature = "timing-data")]
mod measured_data {
    use super::*;

    const TESTSET_P0: [u8; 2] = [0xb0, 0x00]; // TESTSET (P0); (bfin-elf-as)

    #[test]
    fn testset_costs_eight_wherever_it_points() {
        let r = regs();
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (3 << 2);
        mmu.dcplb_dflt = 5;
        for a in [0x1180_0100u32, 0x0802_0040, 0x8000_0040] {
            let mut m = TimingModel::default();
            let t = ins(&TESTSET_P0);
            let c = one_mem(
                &mut m,
                BASE,
                &t,
                Outcome::Fall,
                &r,
                &mmu,
                &[(a, 1, false), (a, 1, true)],
            );
            assert_eq!(c, 8, "testset at {a:#x} (testset_l1, _l2, _ddr)");
        }
    }

    /// FLUSHINV of a line the cache holds costs D-FLUSHINV and drops it, so the next load
    /// misses; of a line it does not hold it is a NOP (PRM p. 7-12).
    #[test]
    fn flushinv_drops_the_line_so_the_next_load_misses() {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (3 << 2);
        mmu.dcplb_dflt = 5;
        let r = regs();
        let mut m = TimingModel::default();
        let ld = ins(&LOAD_R0);
        one_mem(
            &mut m,
            BASE,
            &ld,
            Outcome::Fall,
            &r,
            &mmu,
            &[(0x8000_0000, 4, false)],
        );
        for _ in 0..100 {
            one(&mut m, BASE + 2, &ins(&NOP), Outcome::Fall, &r);
        }
        assert_eq!(data::load_use(&mut m, &mmu, 0x8000_0000), 1, "warm");
        // FLUSHINV [P0] (bfin-elf-as: 0x0248)
        let f = ins(&[0x48, 0x02]);
        assert_eq!(
            m.cache_op(&f.slots()[0], 0x8000_0000),
            4,
            "flushinv_line 5.2"
        );
        assert_eq!(m.cache_op(&f.slots()[0], 0x8000_0000), 0, "not held: a NOP");
        assert_eq!(
            data::load_use(&mut m, &mmu, 0x8000_0000),
            1 + 64,
            "flushed, it misses again"
        );
    }
}

/// SYSCFG.BPEN set: the measured BR-BP-* costs (timing suite, mode bp-on).
#[test]
fn with_bpen_predicted_forms_cost_the_measured_table() {
    let mut r = regs();
    r.syscfg |= 0x100;
    // warm: the third execution (the first teaches the BP table, BR-BP-TABLE, the second
    // confirms the branch, BR-BP-CONFIRM)
    let cost = |code: &[u8], out: Outcome| {
        let mut m = TimingModel::default();
        one(&mut m, BASE, &ins(code), out, &r);
        one(&mut m, BASE, &ins(code), out, &r);
        one(&mut m, BASE, &ins(code), out, &r)
    };
    let t = Outcome::Taken(BASE + 0x40);
    assert_eq!(cost(&CALL, t), 2, "call_next 2.42");
    assert_eq!(cost(&JUMP_S, t), 2, "jump_s 1.94");
    assert_eq!(cost(&RTS, t), 2, "call_rts - call_next 2.23");
    assert_eq!(cost(&JUMP_P0, t), 5, "indirect: not predicted (Table 4-6)");
    assert_eq!(cost(&BRCC_BP, t), 2, "br_taken_bp 2.27, 2.01");
    assert_eq!(cost(&BRCC, t), 2, "br_taken 1.57");
    assert_eq!(cost(&BRCC_BP, Outcome::Fall), 4, "br_untaken_bp 3.53");
    assert_eq!(cost(&BRCC, Outcome::Fall), 1, "br_nt_ok 1");
}

/// Measured on a unit (timing suite, second session).
mod measured_events {
    use super::*;

    #[test]
    fn interrupt_entry_costs_fifteen() {
        let mut m = TimingModel::default();
        assert_eq!(
            m.interrupt_entry(),
            15,
            "raise14_rti: 20 = RAISE 1 + 15 + RTI 5 - NOP 1"
        );
    }

    #[test]
    fn a_system_mmr_write_without_mpwen_waits_for_its_response() {
        let r = regs(); // MPWEN clear
        let mut m = TimingModel::default();
        let st = ins(&[0x08, 0x93]); // [P1] = R0;
        let c = one_mem(
            &mut m,
            BASE,
            &st,
            Outcome::Fall,
            &r,
            &Mmu::default(),
            &[(0x2004_0010, 4, true)],
        );
        assert_eq!(c, 1 + 43, "mmr_sys_write, mode mpwen-off");
    }
}

/// Without a memory side that prices by it the DMA's DDR traffic is not kept, nor taken from a
/// snapshot that has it.
#[cfg(not(any(feature = "timing-data", feature = "timing-fetch")))]
#[test]
fn the_dma_rate_is_kept_only_where_a_price_follows_it() {
    let snap = |m: &TimingModel| {
        let mut b = Vec::new();
        m.write_to(&mut b).unwrap();
        b
    };
    let mut m = TimingModel::default();
    let none = snap(&m);
    m.note_ddr_dma(0, 0);
    m.note_ddr_dma(500_000, 1);
    assert!(m.ddr_dma_quiet());
    assert_eq!(snap(&m), none);
    (m.ddr_dma_avg, m.ddr_dma_at) = (500_000, Some(1));
    let old = snap(&m);
    assert_ne!(old, none);
    let mut r = TimingModel::default();
    r.read_from(&mut old.as_slice()).unwrap();
    assert!(r.ddr_dma_quiet());
    assert_eq!(snap(&r), none);
}

/// DDR contention from DMA (DMA-SYSTEM, scaled by DMA-DDR-FULL): nothing while the full rate is
/// unknown; half the measured penalty at half the full rate; capped at the penalty.
#[cfg(any(feature = "timing-data", feature = "timing-fetch"))]
#[test]
fn ddr_contention_scales_with_the_dma_rate() {
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::DmaDdrFull, 100, CalibrationStatus::Unknown); // 100 bytes a microsecond
    let mut m = TimingModel::new(cfg.clone());
    assert_eq!(m.ddr_contention(), 0, "no DMA");
    // 10 ms at 50 bytes a microsecond, delivered in one burst at the start of the window
    m.note_ddr_dma(0, 0);
    m.note_ddr_dma(500_000, 1);
    assert_eq!(m.ddr_contention(), 43, "87 x 50/100");
    let mut m = TimingModel::new(cfg);
    m.note_ddr_dma(0, 0);
    m.note_ddr_dma(10_000_000, 1);
    assert_eq!(m.ddr_contention(), 87, "capped");
    // decay: 10 ms later with nothing new, the sum halves
    m.note_ddr_dma(0, 10_000_001);
    assert_eq!(m.ddr_contention(), 87, "still above the full rate");
    // the measured full rate (267 bytes a microsecond): the OS's 39 bytes a microsecond
    let mut m = TimingModel::default();
    m.note_ddr_dma(0, 0);
    m.note_ddr_dma(390_000, 1);
    assert_eq!(m.ddr_contention(), 87 * 39 / 267, "about 12 a DDR miss");
    // a paced stream adds its rate while it runs
    m.note_ddr_streams(267);
    assert_eq!(m.ddr_contention(), 87, "a full-rate stream");
}

/// Block mode forgets the hazard state at a leader (a not-taken branch here); full mode keeps it.
#[test]
fn block_mode_forgets_hazards_at_a_leader() {
    let r = regs();
    let cost = |block: bool| {
        let mut cfg = TimingConfig::new();
        cfg.block_mode = block;
        let mut m = TimingModel::new(cfg);
        one(&mut m, BASE, &ins(&LOAD_P0), Outcome::Fall, &r); // p0 = [p1]
        one(&mut m, BASE + 2, &ins(&BRCC), Outcome::Fall, &r); // not taken: one cycle
        let c = one(&mut m, BASE + 4, &ins(&LOAD_R0), Outcome::Fall, &r); // r0 = [p0]
        assert_eq!(
            m.stats().cross_block,
            if block { 0 } else { 2 },
            "what block mode forgets"
        );
        c
    };
    assert_eq!(cost(false), 1 + 2, "H-LOAD-DAG 3, one instruction between");
    assert_eq!(cost(true), 1, "forgotten at the branch");
    let mut c = TimingConfig::new();
    c.parse_overrides("MODE block\n").unwrap();
    assert!(c.block_mode);
    assert!(c.parse_overrides("MODE fast\n").is_err());
}

/// The recorder of who waits for which memory (`waits`).
#[cfg(all(feature = "timing-fetch", feature = "timing-data"))]
mod waits_recorded {
    use super::super::waits::{Assume, Miss, Place, Recorder, Span, Wait};
    use super::*;

    const CODE: u32 = 0x8d00_0000;
    const TABLE: u32 = 0x8100_0000;
    const OTHER: u32 = 0x8200_0000;
    const NEAR: u32 = 0x0800_0000;
    const FAST: u32 = 0x1180_0000;

    fn cached() -> Mmu {
        let mut mmu = Mmu::default();
        mmu.dctl = 2 | (1 << 2); // ENCPLB, block A as cache
        mmu.ictl = 2 | (1 << 2);
        mmu.dcplb_dflt = 1; // everything write-back cacheable
        mmu.icplb_dflt = 1;
        mmu
    }

    fn spans() -> Vec<Span> {
        let s = |start, len, id| Span {
            start,
            end: start + len,
            id,
        };
        vec![
            s(CODE, 0x100, 1),
            s(CODE + 0x100, 0x100, 2),
            s(TABLE, 0x1_0000, 3),
            s(OTHER, 0x1_0000, 4),
            s(NEAR, 0x1000, 5),
            s(FAST, 0x4000, 6),
        ]
    }

    fn recorded() -> TimingModel {
        let mut m = TimingModel::default();
        m.record_waits(spans());
        m
    }

    fn check(m: &TimingModel) -> &Recorder {
        let w = m.waits().unwrap();
        assert_eq!(w.total(), w.model_total(m.stats()));
        let ran: u64 = w.counts.objects.values().map(|o| o.cycles).sum();
        assert_eq!(ran + w.counts.entries, m.stats().cycles);
        w
    }

    /// `r0 = [p0]` at `pc`, from `a`.
    fn load(m: &mut TimingModel, mmu: &Mmu, pc: u32, a: u32) {
        let i = ins(&LOAD_R0);
        one_mem(m, pc, &i, Outcome::Fall, &regs(), mmu, &[(a, 4, false)]);
    }

    fn nops(m: &mut TimingModel, mmu: &Mmu, pc: u32, n: u32) {
        for _ in 0..n {
            one_mem(m, pc, &ins(&NOP), Outcome::Fall, &regs(), mmu, &[]);
        }
    }

    #[test]
    fn a_miss_costs_what_its_reader_waits_not_its_latency() {
        let mmu = cached();
        // The code is in L1, so nothing but the load can wait.
        let pc = BASE;
        for (between, want) in [(0, 64), (20, 44), (200, 0)] {
            let mut m = recorded();
            load(&mut m, &mmu, pc, TABLE);
            nops(&mut m, &mmu, pc, between);
            one_mem(
                &mut m,
                pc,
                &ins(&ADD_R1_R0),
                Outcome::Fall,
                &regs(),
                &mmu,
                &[],
            );
            let page = 13; // the first access opens its DDR row
            let w = check(&m);
            let o = &w.counts.objects[&3];
            let want = if want == 0 { 0 } else { want + page };
            assert_eq!(o.waits[Wait::Load as usize], want, "{between} between");
            assert_eq!(o.saved_in_l1, want);
            // From L2 the word would have been there 22 cycles after the load.
            let l2 = 22u64.saturating_sub(u64::from(between));
            assert_eq!(o.saved_in_l2, want.saturating_sub(l2), "{between}");
            assert_eq!(o.misses[Miss::First as usize], 1);
        }
    }

    #[test]
    fn the_wait_goes_to_the_line_that_held_the_value_up() {
        // An L1 load after a miss completes after it: its reader waits for the miss's line.
        let mmu = cached();
        let mut m = recorded();
        let i = ins(&LOAD_P0);
        one_mem(
            &mut m,
            BASE,
            &i,
            Outcome::Fall,
            &regs(),
            &mmu,
            &[(TABLE, 4, false)],
        );
        load(&mut m, &mmu, BASE, FAST);
        one_mem(
            &mut m,
            BASE,
            &ins(&ADD_R1_R0),
            Outcome::Fall,
            &regs(),
            &mmu,
            &[],
        );
        let w = check(&m);
        assert!(w.counts.objects[&3].waited() > 60);
        assert_eq!(w.counts.objects[&6].waited(), 0);
    }

    #[test]
    fn code_fetches_and_uncached_reads_are_charged_to_what_was_read() {
        let mmu = cached();
        let mut m = recorded();
        nops(&mut m, &mmu, CODE + 0x100, 1);
        let w = check(&m);
        assert_eq!(w.counts.objects[&2].waits[Wait::Fetch as usize], 64 + 13);
        assert_eq!(w.counts.pairs[&(2, 2)].misses, 1);
        let mut m = recorded();
        load(&mut m, &Mmu::default(), BASE, NEAR);
        let w = check(&m);
        assert_eq!(w.counts.objects[&5].waits[Wait::Uncached as usize], 9);
    }

    #[test]
    fn two_things_that_push_each_other_out_are_named() {
        // Three lines of one set of a two-way cache, one of TABLE and two of OTHER.
        let mmu = cached();
        let mut m = recorded();
        for _ in 0..10 {
            for a in [TABLE, OTHER, OTHER + 0x2000] {
                load(&mut m, &mmu, BASE, a);
                one_mem(
                    &mut m,
                    BASE,
                    &ins(&ADD_R1_R0),
                    Outcome::Fall,
                    &regs(),
                    &mmu,
                    &[],
                );
            }
        }
        let w = check(&m);
        let o = &w.counts.objects[&3];
        assert_eq!(o.misses, [1, 0, 9, 0], "first use, then conflicts");
        assert_eq!(w.counts.evictions[&(3, 4)].misses, 9);
        assert!(w.counts.evictions[&(3, 4)].cycles > 0);
        assert!(
            !w.counts.evictions.contains_key(&(4, 3)) || w.counts.evictions[&(4, 3)].misses > 0
        );
    }

    #[test]
    fn a_wide_step_uses_little_of_each_line_and_is_seen() {
        let mmu = cached();
        let mut m = recorded();
        for k in 0..2048 {
            load(&mut m, &mmu, BASE, TABLE + (k % 1024) * 64);
        }
        let w = check(&m);
        let o = &w.counts.objects[&3];
        assert_eq!(o.words_used, o.lines_out, "one word of each line");
        assert!(o.lines_out > 1000);
        assert_eq!(o.misses[Miss::Capacity as usize], 1024);
        let s = &w.counts.sites[&BASE];
        assert_eq!((s.step, s.id), (64, 3));
        assert!(s.same_step > 2000);
    }

    #[test]
    fn assumed_addresses_are_priced_elsewhere_and_named_as_before() {
        let mmu = cached();
        let run = |a: Option<Place>| {
            let mut m = recorded();
            m.assume(
                a.map(|p| Assume::new(&[(TABLE, TABLE + 0x1_0000, p)], NEAR, OTHER, CODE).unwrap()),
            );
            for k in 0..64 {
                load(&mut m, &mmu, BASE, TABLE + k * 32);
                one_mem(
                    &mut m,
                    BASE,
                    &ins(&ADD_R1_R0),
                    Outcome::Fall,
                    &regs(),
                    &mmu,
                    &[],
                );
            }
            let o = check(&m).counts.objects[&3].clone();
            (m.stats().cycles, o)
        };
        let (real, o) = run(None);
        let (l1, in_l1) = run(Some(Place::L1Data));
        let (l2, in_l2) = run(Some(Place::L2));
        assert_eq!(o.reads, in_l1.reads);
        assert_eq!(in_l1.waited(), 0);
        assert_eq!(real - l1, o.saved_in_l1);
        assert_eq!(real - l2, o.saved_in_l2);
        assert_eq!(in_l2.missed(), 64);
        assert!(Assume::new(&[(0, 8, Place::L2), (4, 6, Place::L2)], 0, 0, 0).is_err());
        assert!(Assume::new(&[(0, 0x20_0000, Place::L1Code)], 0, 0, 0).is_err());
    }

    #[test]
    fn the_boot_rom_s_copies_are_charged_to_their_caller() {
        let mmu = cached();
        let mut m = recorded();
        m.rom_caller(CODE + 0x104);
        m.rom_routine(0x0402_01c4, [FAST, TABLE, 256], 0, &mmu);
        let w = check(&m);
        assert!(w.counts.pairs[&(2, 3)].cycles > 0);
        assert_eq!(w.counts.objects[&3].reads, 64);
        assert_eq!(w.counts.objects[&6].writes, 64);
        // a copy too long to walk in full
        let mut m = recorded();
        m.rom_caller(CODE);
        m.rom_routine(0x0402_2ea8, [OTHER, 0, (1 << 22) + 4096], 0, &mmu);
        check(&m);
    }

    /// Mixed code and data in every memory: the sum of the waits is the model's own total,
    /// recording changes no cycle, and with everything in L1 only what L1 itself costs is left.
    #[test]
    fn the_waits_add_up_and_recording_changes_nothing() {
        let mmu = cached();
        let code = [
            ins(&LOAD_R0),
            ins(&LOAD_P0),
            ins(&STORE_R0),
            ins(&ADD_R1_R0),
            ins(&BUNDLE_PMU),
            ins(&CSYNC),
            ins(&SSYNC),
            ins(&NOP),
            ins(&JUMP_S),
        ];
        let run = |record: bool, l1: bool| {
            let mut m = TimingModel::default();
            if record {
                m.record_waits(spans());
            }
            if l1 {
                let a = [
                    (CODE, CODE + 0x200, Place::L1Code),
                    (TABLE, TABLE + 0x1_0000, Place::L1Data),
                    (OTHER, OTHER + 0x1_0000, Place::L1Data),
                    (NEAR, NEAR + 0x1000, Place::L1Data),
                ];
                m.assume(Some(Assume::new(&a, NEAR, OTHER, CODE).unwrap()));
            }
            let mut x = 12345u32;
            let mut next = |n: u32| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) % n
            };
            for k in 0..20_000 {
                let i = &code[next(9) as usize];
                let pc = CODE + next(0x1f0) / 2 * 2;
                let mut a = || {
                    let (base, len) = [
                        (TABLE, 0x1_0000),
                        (OTHER, 0x1_0000),
                        (NEAR, 0x1000),
                        (FAST, 0x4000),
                    ][next(4) as usize];
                    base + next(len - 8) / 2 * 2
                };
                let acc: Vec<(u32, u8, bool)> = match i.slots() {
                    s if s.len() > 1 => vec![(a(), 4, false), (a(), 4, false)],
                    s => match s[0].mem {
                        Some(mem) => vec![(a(), 4, mem.kind == crate::decode::MemKind::Store)],
                        None => vec![],
                    },
                };
                let out = if *i == code[8] {
                    Outcome::Taken(CODE)
                } else {
                    Outcome::Fall
                };
                one_mem(&mut m, pc, i, out, &regs(), &mmu, &acc);
                if k % 500 == 0 {
                    m.rom_caller(pc);
                    m.rom_routine(0x0402_01c4, [OTHER + k, TABLE + k * 2, 200], 0, &mmu);
                    m.interrupt_entry();
                    m.exception(pc);
                }
            }
            m
        };
        let (plain, m) = (run(false, false), run(true, false));
        assert_eq!(plain.stats(), m.stats());
        let w = check(&m);
        assert!(w.total() > 100_000);
        let near = run(true, true);
        let left = check(&near);
        let l1_only = [Wait::Bank, Wait::Split].map(|k| {
            left.counts
                .objects
                .values()
                .map(|o| o.waits[k as usize])
                .sum::<u64>()
        });
        assert_eq!(left.total(), l1_only.iter().sum::<u64>());
        // Waits hide others, so taking them all away wins at most their sum.
        let won = m.stats().cycles - near.stats().cycles;
        assert!(won <= w.total(), "{won} of {}", w.total());
        assert!(won * 10 > w.total() * 8, "{won} of {}", w.total());
    }

    #[test]
    fn counting_restarts_without_forgetting_the_caches() {
        let mmu = cached();
        let mut m = recorded();
        load(&mut m, &mmu, BASE, TABLE);
        m.restart_waits();
        load(&mut m, &mmu, BASE, TABLE + 4);
        let w = m.waits().unwrap();
        assert_eq!(w.total(), w.model_total(m.stats()));
        assert_eq!(w.counts.objects[&3].missed(), 0);
        assert_eq!(w.insns(m.stats()), 1);
        assert_eq!(
            w.touched(),
            [(BASE, 0xff), (TABLE, 0xff)],
            "since the start"
        );
    }
}

/// The core a model prices is the machine's, not the snapshot's: a slave's model still prices
/// data as the slave after a restore. An override of any status comes back.
#[test]
fn a_restore_keeps_the_core_and_every_override() {
    let mut cfg = TimingConfig::new();
    cfg.set_override(RuleId::EstMissSlave, 77, CalibrationStatus::Estimated);
    cfg.slave = true;
    let mut m = TimingModel::new(cfg.clone());
    let before = m.est_data();
    let mut snap = Vec::new();
    m.write_to(&mut snap).unwrap();
    m.read_from(&mut snap.as_slice()).unwrap();
    assert_eq!(m.est_data(), before);
    assert_eq!(before.1, 77);
    assert_eq!(m.cfg, cfg);
}
