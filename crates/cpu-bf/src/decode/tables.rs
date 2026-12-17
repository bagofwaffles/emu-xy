//! Encoding tables, transcribed from the PRM's instruction page tables (chapter 8, pp. 8-243 to
//! 8-350; PDF pp. 539-646). Each block names the table and page it was built from. Patterns are
//! written as the PRM figures draw the instruction, most significant bit first: `0`/`1` are the
//! figure's fixed (shaded) bits and the table row's selector values, letters are fields, `-` is a
//! bit the row leaves free. Rows are tried in order; the first whose fields are all valid wins.

#![allow(clippy::vec_init_then_push)]

use super::engine::{r, Fl, Row, Src::*};
use super::ops::fl;
use super::ops::Op::*;
use super::regs::Reg;
use super::{MemKind, Operand, Rev, Slot};

const A0: Operand = Operand::Acc(0);
const A1: Operand = Operand::Acc(1);

/// 16-bit instructions (Multi table MAIN16A/MAIN16B, p. 8-326).
#[rustfmt::skip]
pub(crate) fn t16_rows() -> Vec<Row> {
    let mut v = Vec::new();
    // NOP16 (p. 8-327, Figure 8-112)
    v.push(r("0000 0000 0000 0000", Nop, "nop", &[]).s16());
    // ProgCtrl (p. 8-328, Figure 8-114): 0000 0000 OPC[3:0] REG[3:0]
    v.push(r("0000 0000 0001 0000", Return, "rts", &[]).ir(&[Reg::Rets]).flow(Fl::Ret(Reg::Rets)));
    v.push(r("0000 0000 0001 0001", Return, "rti", &[]).ir(&[Reg::Reti]).flow(Fl::Ret(Reg::Reti)));
    v.push(r("0000 0000 0001 0010", Return, "rtx", &[]).ir(&[Reg::Retx]).flow(Fl::Ret(Reg::Retx)));
    v.push(r("0000 0000 0001 0011", Return, "rtn", &[]).ir(&[Reg::Retn]).flow(Fl::Ret(Reg::Retn)));
    v.push(r("0000 0000 0001 0100", Return, "rte", &[]).ir(&[Reg::Rete]).flow(Fl::Ret(Reg::Rete)));
    v.push(r("0000 0000 0010 0000", Sync, "idle", &[]).flow(Fl::Event));
    v.push(r("0000 0000 0010 0011", Sync, "csync", &[]));
    v.push(r("0000 0000 0010 0100", Sync, "ssync", &[]));
    v.push(r("0000 0000 0010 0101", Mode, "emuexcpt", &[]).flow(Fl::Event));
    v.push(r("0000 0000 0011 0ddd", IMaskMv, "cli {0}", &[D('d')]).w(&[0]).ir(&[Reg::Imask]).iw(&[Reg::Imask]));
    v.push(r("0000 0000 0100 0ddd", IMaskMv, "sti {0}", &[D('d')]).iw(&[Reg::Imask]));
    v.push(r("0000 0000 0101 0ppp", Jump, "jump ({0})", &[P('p')]).flow(Fl::JumpReg(0)));
    v.push(r("0000 0000 0110 0ppp", Call, "call ({0})", &[P('p')]).flow(Fl::CallReg(0)));
    v.push(r("0000 0000 0111 0ppp", Call, "call (pc + {0})", &[P('p')]).flow(Fl::CallPcReg(0)));
    v.push(r("0000 0000 1000 0ppp", Jump, "jump (pc + {0})", &[P('p')]).flow(Fl::JumpPcReg(0)));
    v.push(r("0000 0000 1001 iiii", Raise, "raise {0}", &[U('i', 0)]).flow(Fl::Event));
    v.push(r("0000 0000 1010 iiii", Raise, "excpt {0}", &[U('i', 0)]).flow(Fl::Event));
    v.push(r("0000 0000 1011 0ppp", TestSet, "testset ({0})", &[PP('p')]).mem(MemKind::ReadModifyWrite, 1, 1));
    v.push(r("0000 0000 1100 0ddd", Sync, "sti idle {0}", &[D('d')]).iw(&[Reg::Imask]).flow(Fl::Event).rev(Rev::V2_1_1));
    // PushPopReg (p. 8-331, Figure 8-117): 0000 0001 0 W GRP[2:0] REG[2:0]; POPREG omits D and P.
    v.push(r("0000 0001 0 0 ggg rrr", Pop, "{0} = [sp++]", &[G('g', 'r')]).w(&[0]).ld(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]).chk(|w| (w >> 3) & 7 >= 2));
    v.push(r("0000 0001 0 1 ggg rrr", Push, "[--sp] = {0}", &[G('g', 'r')]).st(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    // PushPopMult (p. 8-330, Figure 8-116): 0000 010 D P W DR[2:0] PR[2:0]
    v.push(r("0000 010 0 1 0 --- ppp", PushPopMul16, "({0}) = [sp++]", &[PR('p')]).w(&[0]).ld(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    v.push(r("0000 010 1 0 0 ddd ---", PushPopMul16, "({0}) = [sp++]", &[DR('d')]).w(&[0]).ld(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    v.push(r("0000 010 1 1 0 ddd ppp", PushPopMul16, "({0}, {1}) = [sp++]", &[DR('d'), PR('p')]).w(&[0, 1]).ld(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    v.push(r("0000 010 0 1 1 --- ppp", PushPopMul16, "[--sp] = ({0})", &[PR('p')]).st(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    v.push(r("0000 010 1 0 1 ddd ---", PushPopMul16, "[--sp] = ({0})", &[DR('d')]).st(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    v.push(r("0000 010 1 1 1 ddd ppp", PushPopMul16, "[--sp] = ({0}, {1})", &[DR('d'), PR('p')]).st(4).ir(&[Reg::Sp]).iw(&[Reg::Sp]));
    // CC2Dreg (p. 8-245, Figure 8-78): 0000 0010 000 OPC[1:0] REG[2:0]
    v.push(r("0000 0010 000 00 ddd", CCToDreg, "{0} = cc", &[D('d')]).w(&[0]).ir(&[Reg::Cc]));
    v.push(r("0000 0010 000 01 ddd", MvToCC, "cc = {0}", &[D('d')]));
    v.push(r("0000 0010 000 10 ddd", CCToDreg, "{0} = !cc", &[D('d')]).w(&[0]).ir(&[Reg::Cc]).rev(Rev::V2_0));
    v.push(r("0000 0010 000 11 ---", MvToCC, "cc = !cc", &[]).ir(&[Reg::Cc]));
    // CacheCtrl (p. 8-250, Figure 8-82): 0000 0010 01 A OPC[1:0] REG[2:0]
    for (op, name) in [
        (0, "prefetch"),
        (1, "flushinv"),
        (2, "flush"),
        (3, "iflush"),
    ] {
        let (p0, p1, s0, s1) = CACHE[op];
        debug_assert!(s0.starts_with(name));
        v.push(r(p0, CacheCtrl, s0, &[P('p')]).mem(MemKind::CacheLine, 32, 1));
        v.push(r(p1, CacheCtrl, s1, &[P('p')]).rw(&[0]).mem(MemKind::CacheLine, 32, 1));
    }
    // CC2Stat (p. 8-246, Figure 8-79): 0000 0011 D OP[1:0] CBIT[4:0]
    v.push(r("0000 0011 0 00 ccccc", MvToCCStat, "cc = {0}", &[Cbit('c')]));
    v.push(r("0000 0011 0 01 ccccc", MvToCCStat, "cc |= {0}", &[Cbit('c')]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 0 10 ccccc", MvToCCStat, "cc &= {0}", &[Cbit('c')]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 0 11 ccccc", MvToCCStat, "cc ^= {0}", &[Cbit('c')]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 1 00 ccccc", CCToStat16, "{0} = cc", &[Cbit('c')]).w(&[0]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 1 01 ccccc", CCToStat16, "{0} |= cc", &[Cbit('c')]).rw(&[0]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 1 10 ccccc", CCToStat16, "{0} &= cc", &[Cbit('c')]).rw(&[0]).ir(&[Reg::Cc]));
    v.push(r("0000 0011 1 11 ccccc", CCToStat16, "{0} ^= cc", &[Cbit('c')]).rw(&[0]).ir(&[Reg::Cc]));
    // CCMV (p. 8-249, Figure 8-81): 0000 011 T D S DST[2:0] SRC[2:0]; GDST/GSRC D/S select D or P
    v.push(r("0000 011 1 D S ddd sss", MvRegToRegCond, "if cc {0} = {1}", &[G('D', 'd'), G('S', 's')]).rw(&[0]).ir(&[Reg::Cc]));
    v.push(r("0000 011 0 D S ddd sss", MvRegToRegCond, "if !cc {0} = {1}", &[G('D', 'd'), G('S', 's')]).rw(&[0]).ir(&[Reg::Cc]));
    // CCFlag (p. 8-247, Figure 8-80): 0000 1 I OPC[2:0] G Y[2:0] X[2:0]
    ccflag(&mut v);
    // BrCC (p. 8-244, Figure 8-77): 0001 T B OFF[9:0], imm10s2
    v.push(r("0001 0 0 oooooooooo", BrCC, "if !cc jump {0}", &[Pc('o', 1)]).ir(&[Reg::Cc]).flow(Fl::Cond(0, false, false)));
    v.push(r("0001 0 1 oooooooooo", BrCC, "if !cc jump {0} (bp)", &[Pc('o', 1)]).ir(&[Reg::Cc]).flow(Fl::Cond(0, false, true)));
    v.push(r("0001 1 0 oooooooooo", BrCC, "if cc jump {0}", &[Pc('o', 1)]).ir(&[Reg::Cc]).flow(Fl::Cond(0, true, false)));
    v.push(r("0001 1 1 oooooooooo", BrCC, "if cc jump {0} (bp)", &[Pc('o', 1)]).ir(&[Reg::Cc]).flow(Fl::Cond(0, true, true)));
    // UJump (p. 8-334, Figure 8-119): 0010 OFF[11:0], imm12nxs2
    v.push(r("0010 oooooooooooo", JumpAbs, "jump.s {0}", &[Pc('o', 1)]).flow(Fl::Jump(0)));
    // RegMv (p. 8-332, Figure 8-118): 0011 GD[2:0] GS[2:0] DST[2:0] SRC[2:0]
    v.push(r("0011 DDD SSS ddd sss", MvRegToReg, "{0} = {1}", &[G('D', 'd'), G('S', 's')]).w(&[0]));
    // ALU2op (p. 8-243, Figure 8-76): 0100 00 OPC[3:0] SRC[2:0] DST[2:0]
    v.push(r("0100 00 0000 sss ddd", AShift32, "{0} >>>= {1}", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 0001 sss ddd", LShift, "{0} >>= {1}", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 0010 sss ddd", LShift, "{0} <<= {1}", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 0011 sss ddd", MultInt, "{0} *= {1}", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 0100 sss ddd", AddSubShift, "{0} = ({0} + {1}) << 1", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 0101 sss ddd", AddSubShift, "{0} = ({0} + {1}) << 2", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 1000 sss ddd", Divide, "divq ({0}, {1})", &[D('d'), D('s')]).rw(&[0]).ir(&[Reg::Aq]));
    v.push(r("0100 00 1001 sss ddd", Divide, "divs ({0}, {1})", &[D('d'), D('s')]).rw(&[0]));
    v.push(r("0100 00 1010 sss ddd", MvDregLToDreg, "{0} = {1} (x)", &[D('d'), DL('s')]).w(&[0]));
    v.push(r("0100 00 1011 sss ddd", MvDregLToDreg, "{0} = {1} (z)", &[D('d'), DL('s')]).w(&[0]));
    v.push(r("0100 00 1100 sss ddd", MvDregBToDreg, "{0} = {1} (x)", &[D('d'), DB('s')]).w(&[0]));
    v.push(r("0100 00 1101 sss ddd", MvDregBToDreg, "{0} = {1} (z)", &[D('d'), DB('s')]).w(&[0]));
    v.push(r("0100 00 1110 sss ddd", Neg32, "{0} = -{1}", &[D('d'), D('s')]).w(&[0]));
    v.push(r("0100 00 1111 sss ddd", Not32, "{0} = ~{1}", &[D('d'), D('s')]).w(&[0]));
    // Ptr2op (p. 8-329, Figure 8-115): 0100 010 OPC[2:0] SRC[2:0] DST[2:0]
    v.push(r("0100 010 000 sss ddd", DagAdd32, "{0} -= {1}", &[P('d'), P('s')]).rw(&[0]));
    v.push(r("0100 010 001 sss ddd", LShiftPtr, "{0} = {1} << 2", &[P('d'), P('s')]).w(&[0]));
    v.push(r("0100 010 010 sss ddd", LShiftPtr, "{0} = {1} << 1", &[P('d'), P('s')]).w(&[0]));
    v.push(r("0100 010 011 sss ddd", LShiftPtr, "{0} = {1} >> 2", &[P('d'), P('s')]).w(&[0]));
    v.push(r("0100 010 100 sss ddd", LShiftPtr, "{0} = {1} >> 1", &[P('d'), P('s')]).w(&[0]));
    v.push(r("0100 010 101 sss ddd", DagAdd32, "{0} += {1} (brev)", &[P('d'), P('s')]).rw(&[0]));
    v.push(r("0100 010 110 sss ddd", DagAddSubShift, "{0} = ({0} + {1}) << 1", &[P('d'), P('s')]).rw(&[0]));
    v.push(r("0100 010 111 sss ddd", DagAddSubShift, "{0} = ({0} + {1}) << 2", &[P('d'), P('s')]).rw(&[0]));
    // Logi2Op (p. 8-324, Figure 8-109): 0100 1 OPC[2:0] SRC[4:0] DST[2:0], uimm5
    v.push(r("0100 1 000 sssss ddd", ShiftBitTst, "cc = !bittst ({0}, {1})", &[D('d'), U('s', 0)]));
    v.push(r("0100 1 001 sssss ddd", ShiftBitTst, "cc = bittst ({0}, {1})", &[D('d'), U('s', 0)]));
    v.push(r("0100 1 010 sssss ddd", ShiftBitMod, "bitset ({0}, {1})", &[D('d'), U('s', 0)]).rw(&[0]));
    v.push(r("0100 1 011 sssss ddd", ShiftBitMod, "bittgl ({0}, {1})", &[D('d'), U('s', 0)]).rw(&[0]));
    v.push(r("0100 1 100 sssss ddd", ShiftBitMod, "bitclr ({0}, {1})", &[D('d'), U('s', 0)]).rw(&[0]));
    v.push(r("0100 1 101 sssss ddd", AShift32, "{0} >>>= {1}", &[D('d'), U('s', 0)]).rw(&[0]));
    v.push(r("0100 1 110 sssss ddd", LShift, "{0} >>= {1}", &[D('d'), U('s', 0)]).rw(&[0]));
    v.push(r("0100 1 111 sssss ddd", LShift, "{0} <<= {1}", &[D('d'), U('s', 0)]).rw(&[0]));
    // Comp3op (p. 8-251, Figure 8-84): 0101 OPC[2:0] DST[2:0] SRC1[2:0] SRC0[2:0]
    v.push(r("0101 000 ddd ttt sss", AddSub32, "{0} = {1} + {2}", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r("0101 001 ddd ttt sss", AddSub32, "{0} = {1} - {2}", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r("0101 010 ddd ttt sss", Logic32, "{0} = {1} & {2}", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r("0101 011 ddd ttt sss", Logic32, "{0} = {1} | {2}", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r("0101 100 ddd ttt sss", Logic32, "{0} = {1} ^ {2}", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r("0101 101 ddd ttt sss", DagAdd32, "{0} = {1} + {2}", &[P('d'), P('s'), P('t')]).w(&[0]));
    v.push(r("0101 110 ddd ttt sss", PtrOp, "{0} = {1} + ({2} << 1)", &[P('d'), P('s'), P('t')]).w(&[0]));
    v.push(r("0101 111 ddd ttt sss", PtrOp, "{0} = {1} + ({2} << 2)", &[P('d'), P('s'), P('t')]).w(&[0]));
    // CompI2opD / CompI2opP (pp. 8-252, 8-253, Figures 8-85, 8-86): 0110 G OPC SRC[6:0] DST[2:0], imm7
    v.push(r("0110 0 0 sssssss ddd", LdImmToReg, "{0} = {1} (x)", &[D('d'), S('s', 0)]).w(&[0]));
    v.push(r("0110 0 1 sssssss ddd", AddImm, "{0} += {1}", &[D('d'), S('s', 0)]).rw(&[0]));
    v.push(r("0110 1 0 sssssss ddd", LdImmToReg, "{0} = {1} (x)", &[P('d'), S('s', 0)]).w(&[0]));
    v.push(r("0110 1 1 sssssss ddd", DagAddImm, "{0} += {1}", &[P('d'), S('s', 0)]).rw(&[0]));
    // LdStPmod (p. 8-321, Figure 8-104): 1000 W AOP[1:0] REG[2:0] IDX[2:0] PTR[2:0]; when IDX
    // equals PTR the access does not modify the pointer (p. 8-174), see `pmod_same`.
    v.push(r("1000 0 00 rrr iii ppp", LdM32bitToDreg, "{0} = [{1} ++ {2}]", &[D('r'), P('p'), P('i')]).w(&[0]).rw(&[1]).ld(4).s16().fix(pmod_same));
    v.push(r("1000 0 01 rrr iii ppp", LdM16bitToDregL, "{0} = w[{1} ++ {2}]", &[DL('r'), P('p'), P('i')]).w(&[0]).rw(&[1]).ld(2).s16().fix(pmod_same));
    v.push(r("1000 0 10 rrr iii ppp", LdM16bitToDregH, "{0} = w[{1} ++ {2}]", &[DH('r'), P('p'), P('i')]).w(&[0]).rw(&[1]).ld(2).s16().fix(pmod_same));
    v.push(r("1000 0 11 rrr iii ppp", LdM16bitToDreg, "{0} = w[{1} ++ {2}] (z)", &[D('r'), P('p'), P('i')]).w(&[0]).rw(&[1]).ld(2).s16().fix(pmod_same));
    v.push(r("1000 1 00 rrr iii ppp", StDregToM32bit, "[{0} ++ {1}] = {2}", &[P('p'), P('i'), D('r')]).rw(&[0]).st(4).s16().fix(pmod_same));
    v.push(r("1000 1 01 rrr iii ppp", StDregLToM16bit, "w[{0} ++ {1}] = {2}", &[P('p'), P('i'), DL('r')]).rw(&[0]).st(2).s16().fix(pmod_same));
    v.push(r("1000 1 10 rrr iii ppp", StDregHToM16bit, "w[{0} ++ {1}] = {2}", &[P('p'), P('i'), DH('r')]).rw(&[0]).st(2).s16().fix(pmod_same));
    v.push(r("1000 1 11 rrr iii ppp", LdM16bitToDreg, "{0} = w[{1} ++ {2}] (x)", &[D('r'), P('p'), P('i')]).w(&[0]).rw(&[1]).ld(2).s16().fix(pmod_same));
    // DAGModIm (p. 8-254, Figure 8-88): 1001 1110 BR 11 OP M[1:0] I[1:0]
    v.push(r("1001 1110 0 11 0 mm ii", DagAdd32, "{0} += {1}", &[I('i'), M('m')]).rw(&[0]).s16());
    v.push(r("1001 1110 1 11 0 mm ii", DagAdd32, "{0} += {1} (brev)", &[I('i'), M('m')]).rw(&[0]).s16());
    v.push(r("1001 1110 0 11 1 mm ii", DagAdd32, "{0} -= {1}", &[I('i'), M('m')]).rw(&[0]).s16());
    // DAGModIk (p. 8-253, Figure 8-87): 1001 1111 0110 OPC[1:0] I[1:0]
    v.push(r("1001 1111 0110 00 ii", DagAddImm, "{0} += 2", &[I('i')]).rw(&[0]).s16());
    v.push(r("1001 1111 0110 01 ii", DagAddImm, "{0} -= 2", &[I('i')]).rw(&[0]).s16());
    v.push(r("1001 1111 0110 10 ii", DagAddImm, "{0} += 4", &[I('i')]).rw(&[0]).s16());
    v.push(r("1001 1111 0110 11 ii", DagAddImm, "{0} -= 4", &[I('i')]).rw(&[0]).s16());
    // DspLdSt (p. 8-308, Figure 8-94): 1001 11 W AOP[1:0] M[1:0] I[1:0] REG[2:0]
    dspldst(&mut v);
    // LdSt and Ldp (pp. 8-314, 8-322, Figures 8-98, 8-105): 1001 SZ[1:0] W AOP[1:0] Z PTR[2:0] REG[2:0]
    ldst(&mut v);
    // LdStIIFP and LdpIIFP (pp. 8-319, 8-323, Figures 8-102, 8-107): 1011 10 W OFF[4:0] G REG[2:0]
    v.push(r("1011 10 0 ooooo 0 rrr", LdM32bitToDreg, "{0} = [fp - {1}]", &[D('r'), NegNz('o', 2)]).w(&[0]).ir(&[Reg::Fp]).ld(4).s16());
    v.push(r("1011 10 0 ooooo 1 rrr", LdM32bitToPreg, "{0} = [fp - {1}]", &[P('r'), NegNz('o', 2)]).w(&[0]).ir(&[Reg::Fp]).ld(4).s16());
    v.push(r("1011 10 1 ooooo 0 rrr", StDregToM32bit, "[fp - {0}] = {1}", &[NegNz('o', 2), D('r')]).ir(&[Reg::Fp]).st(4).s16());
    // observed: Table 8-34 lists StPregToM32bit for LdSt only, but the shipped firmware issues the
    // LdStII and LdStIIFP forms in 16-bit slots (OS and bootloader code); they are accepted there.
    v.push(r("1011 10 1 ooooo 1 rrr", StPregToM32bit, "[fp - {0}] = {1}", &[NegNz('o', 2), P('r')]).ir(&[Reg::Fp]).st(4).s16());
    // LdStII and LdpII (pp. 8-318, 8-322, Figures 8-101, 8-106): 101 W OP[1:0] OFF[3:0] PTR[2:0] REG[2:0]
    v.push(r("101 0 00 oooo ppp rrr", LdM32bitToDreg, "{0} = [{1} + {2}]", &[D('r'), P('p'), U('o', 2)]).w(&[0]).ld(4).s16());
    v.push(r("101 0 01 oooo ppp rrr", LdM16bitToDreg, "{0} = w[{1} + {2}] (z)", &[D('r'), P('p'), U('o', 1)]).w(&[0]).ld(2).s16());
    v.push(r("101 0 10 oooo ppp rrr", LdM16bitToDreg, "{0} = w[{1} + {2}] (x)", &[D('r'), P('p'), U('o', 1)]).w(&[0]).ld(2).s16());
    v.push(r("101 0 11 oooo ppp rrr", LdM32bitToPreg, "{0} = [{1} + {2}]", &[P('r'), P('p'), U('o', 2)]).w(&[0]).ld(4).s16());
    v.push(r("101 1 00 oooo ppp rrr", StDregToM32bit, "[{0} + {1}] = {2}", &[P('p'), U('o', 2), D('r')]).st(4).s16());
    v.push(r("101 1 01 oooo ppp rrr", StDregLToM16bit, "w[{0} + {1}] = {2}", &[P('p'), U('o', 1), D('r')]).st(2).s16());
    v.push(r("101 1 11 oooo ppp rrr", StPregToM32bit, "[{0} + {1}] = {2}", &[P('p'), U('o', 2), P('r')]).st(4).s16());
    v
}

/// CacheCtrl rows per OPC: patterns and syntax for `[p]` and `[p++]` (PREGA, p. 8-250).
#[rustfmt::skip]
const CACHE: [(&str, &str, &str, &str); 4] = [
    ("0000 0010 01 0 00 ppp", "0000 0010 01 1 00 ppp", "prefetch [{0}]", "prefetch [{0}++]"),
    ("0000 0010 01 0 01 ppp", "0000 0010 01 1 01 ppp", "flushinv [{0}]", "flushinv [{0}++]"),
    ("0000 0010 01 0 10 ppp", "0000 0010 01 1 10 ppp", "flush [{0}]", "flush [{0}++]"),
    ("0000 0010 01 0 11 ppp", "0000 0010 01 1 11 ppp", "iflush [{0}]", "iflush [{0}++]"),
];

/// CCFlag (p. 8-247, Figure 8-80): 0000 1 I OPC[2:0] G Y[2:0] X[2:0]. OPC 000 to 100 compare D
/// registers (G = 0) or P registers (G = 1) with a register (I = 0) or with imm3 / uimm3 (I = 1);
/// OPC 101 to 111 compare the accumulators (G = I = 0; X and Y are not used).
#[rustfmt::skip]
fn ccflag(v: &mut Vec<Row>) {
    const SYN: [&str; 5] = ["cc = {0} == {1}", "cc = {0} < {1}", "cc = {0} <= {1}", "cc = {0} < {1} (iu)", "cc = {0} <= {1} (iu)"];
    for (k, syn) in SYN.iter().enumerate() {
        let pat = |g: u8, i: u8| leak(format!("0000 1 {i} {k:03b} {g} yyy xxx"));
        v.push(r(pat(0, 0), CompRegisters, syn, &[D('x'), D('y')]).iw(&[Reg::Cc]));
        v.push(r(pat(0, 1), CompRegisters, syn, leak_src(&[D('x'), IMMS[k]])).iw(&[Reg::Cc]));
        v.push(r(pat(1, 0), CCFlagP, syn, &[P('x'), P('y')]).iw(&[Reg::Cc]));
        v.push(r(pat(1, 1), CCFlagP, syn, leak_src(&[P('x'), IMMS[k]])).iw(&[Reg::Cc]));
    }
    v.push(r("0000 1 0 101 0 --- ---", CompAccumulators, "cc = a0 == a1", &[Fix(A0), Fix(A1)]));
    v.push(r("0000 1 0 110 0 --- ---", CompAccumulators, "cc = a0 < a1", &[Fix(A0), Fix(A1)]));
    v.push(r("0000 1 0 111 0 --- ---", CompAccumulators, "cc = a0 <= a1", &[Fix(A0), Fix(A1)]));
}

/// imm3 (signed, p. 8-338) for the signed compares, uimm3 (p. 8-340) for the (iu) ones.
const IMMS: [super::engine::Src; 5] = [S('y', 0), S('y', 0), S('y', 0), U('y', 0), U('y', 0)];

/// DspLdSt (p. 8-308): loads and stores through I registers.
#[rustfmt::skip]
fn dspldst(v: &mut Vec<Row>) {
    // W M AOP; M selects 32-bit, low half, high half; AOP 00 ++, 01 --, 10 none, 11 ++Mreg
    let lds: [(&str, &str, super::ops::Op, u8, super::engine::Src); 3] = [
        ("00", "", LdM32bitToDreg, 4, D('r')),
        ("01", "w", LdM16bitToDregL, 2, DL('r')),
        ("10", "w", LdM16bitToDregH, 2, DH('r')),
    ];
    for (m, w, op, width, reg) in lds {
        let p = |aop: &str| leak(format!("1001 11 0 {aop} {m} ii rrr"));
        v.push(r(p("00"), op, leak(format!("{{0}} = {w}[{{1}}++]")), leak_src(&[reg, I('i')])).w(&[0]).rw(&[1]).ld(width).s16());
        v.push(r(p("01"), op, leak(format!("{{0}} = {w}[{{1}}--]")), leak_src(&[reg, I('i')])).w(&[0]).rw(&[1]).ld(width).s16());
        v.push(r(p("10"), op, leak(format!("{{0}} = {w}[{{1}}]")), leak_src(&[reg, I('i')])).w(&[0]).ld(width).s16());
    }
    let sts: [(&str, &str, super::ops::Op, u8, super::engine::Src); 3] = [
        ("00", "", StDregToM32bit, 4, D('r')),
        ("01", "w", StDregLToM16bit, 2, DL('r')),
        ("10", "w", StDregHToM16bit, 2, DH('r')),
    ];
    for (m, w, op, width, reg) in sts {
        let p = |aop: &str| leak(format!("1001 11 1 {aop} {m} ii rrr"));
        v.push(r(p("00"), op, leak(format!("{w}[{{0}}++] = {{1}}")), leak_src(&[I('i'), reg])).rw(&[0]).st(width).s16());
        v.push(r(p("01"), op, leak(format!("{w}[{{0}}--] = {{1}}")), leak_src(&[I('i'), reg])).rw(&[0]).st(width).s16());
        v.push(r(p("10"), op, leak(format!("{w}[{{0}}] = {{1}}")), leak_src(&[I('i'), reg])).st(width).s16());
    }
    v.push(r("1001 11 0 11 mm ii rrr", LdM32bitToDreg, "{0} = [{1} ++ {2}]", &[D('r'), I('i'), M('m')]).w(&[0]).rw(&[1]).ld(4).s16());
    v.push(r("1001 11 1 11 mm ii rrr", StDregToM32bit, "[{0} ++ {1}] = {2}", &[I('i'), M('m'), D('r')]).rw(&[0]).st(4).s16());
}

/// LdSt and Ldp (pp. 8-314, 8-322).
#[rustfmt::skip]
fn ldst(v: &mut Vec<Row>) {
    use super::engine::Src;
    use super::ops::Op;
    // (W SZ Z, op, load?, width, reg src, prefix, suffix)
    let rows: [(&str, Op, bool, u8, Src, &str, &str); 12] = [
        ("0 00 aa 0", LdM32bitToDreg, true, 4, D('r'), "", ""),
        ("0 00 aa 1", LdM32bitToPreg, true, 4, P('r'), "", ""),
        ("0 01 aa 0", LdM16bitToDreg, true, 2, D('r'), "w", " (z)"),
        ("0 01 aa 1", LdM16bitToDreg, true, 2, D('r'), "w", " (x)"),
        ("0 10 aa 0", LdM08bitToDreg, true, 1, D('r'), "b", " (z)"),
        ("0 10 aa 1", LdM08bitToDreg, true, 1, D('r'), "b", " (x)"),
        ("1 00 aa 0", StDregToM32bit, false, 4, D('r'), "", ""),
        ("1 00 aa 1", StPregToM32bit, false, 4, P('r'), "", ""),
        ("1 01 aa 0", StDregLToM16bit, false, 2, D('r'), "w", ""),
        ("1 10 aa 0", StDregToM08bit, false, 1, D('r'), "b", ""),
        ("", Nop, false, 0, D('r'), "", ""),
        ("", Nop, false, 0, D('r'), "", ""),
    ];
    for (sel, op, load, width, reg, pre, suf) in rows {
        if sel.is_empty() {
            continue;
        }
        let b: Vec<char> = sel.chars().filter(|c| *c != ' ').collect();
        let (w, sz, z) = (b[0], [b[1], b[2]], b[5]);
        for (aop, m) in [("00", "++"), ("01", "--"), ("10", "")] {
            let no_sp_pop = op == LdM32bitToPreg && !m.is_empty();
            let pat = leak(format!(
                "1001 {}{} {} {} {} ppp rrr",
                sz[0], sz[1], w, aop, z
            ));
            let row = if load {
                r(
                    pat,
                    op,
                    leak(format!("{{0}} = {pre}[{{1}}{m}]{suf}")),
                    leak_src(&[reg, P('p')]),
                )
                .w(&[0])
                .ld(width)
            } else {
                r(
                    pat,
                    op,
                    leak(format!("{pre}[{{0}}{m}] = {{1}}")),
                    leak_src(&[P('p'), reg]),
                )
                .st(width)
            };
            let row = match (load, m) {
                (true, "") | (false, "") => row,
                (true, _) => row.rw(&[1]),
                (false, _) => row.rw(&[0]),
            };
            let row = if no_sp_pop {
                row.chk(|w| w & 0x3f != 0x36)
            } else {
                row
            };
            v.push(row.s16());
        }
    }
}

/// Patterns and syntax built at table construction live for the program's lifetime.
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}
fn leak_src(s: &[super::engine::Src]) -> &'static [super::engine::Src] {
    Box::leak(s.to_vec().into_boxed_slice())
}

/// 32-bit instructions other than the Dsp32 groups and LoopSetup.
#[rustfmt::skip]
pub(crate) fn t32_rows() -> Vec<Row> {
    let mut v = Vec::new();
    // LdImmHalf (p. 8-312, Figure 8-97): 1110 0001 Z H S GRP[1:0] REG[2:0] HWORD[15:0]
    v.push(r("1110 0001 0 0 0 gg rrr hhhhhhhhhhhhhhhh", LdImmToDregHL, "{0} = {1}", &[GL('g', 'r'), U('h', 0)]).w(&[0]));
    v.push(r("1110 0001 0 1 0 gg rrr hhhhhhhhhhhhhhhh", LdImmToDregHL, "{0} = {1}", &[GH('g', 'r'), U('h', 0)]).w(&[0]));
    v.push(r("1110 0001 0 0 1 gg rrr hhhhhhhhhhhhhhhh", LdImmToReg, "{0} = {1} (x)", &[G('g', 'r'), S('h', 0)]).w(&[0]));
    v.push(r("1110 0001 1 0 0 gg rrr hhhhhhhhhhhhhhhh", LdImmToReg, "{0} = {1} (z)", &[G('g', 'r'), U('h', 0)]).w(&[0]));
    // CallA (p. 8-251, Figure 8-83): 1110 001 S SW[23:0], imm24s2 / imm24nxs2
    v.push(r("1110 001 0 oooooooo oooooooooooooooo", JumpAbs, "jump.l {0}", &[Pc('o', 1)]).flow(Fl::Jump(0)));
    v.push(r("1110 001 1 oooooooo oooooooooooooooo", Call, "call {0}", &[Pc('o', 1)]).flow(Fl::Call(0)));
    // LdStIdxI (p. 8-320, Figure 8-103): 1110 01 W Z SZ[1:0] PTR[2:0] REG[2:0] OFF[15:0]
    let o = "oooooooooooooooo";
    let p = |s: &str| leak(format!("1110 01 {s} ppp rrr {o}"));
    v.push(r(p("0 0 00"), LdM32bitToDreg, "{0} = [{1} + {2}]", &[D('r'), P('p'), S('o', 2)]).w(&[0]).ld(4));
    v.push(r(p("0 1 00"), LdM32bitToPreg, "{0} = [{1} + {2}]", &[P('r'), P('p'), S('o', 2)]).w(&[0]).ld(4));
    v.push(r(p("0 0 01"), LdM16bitToDreg, "{0} = w[{1} + {2}] (z)", &[D('r'), P('p'), S('o', 1)]).w(&[0]).ld(2));
    v.push(r(p("0 1 01"), LdM16bitToDreg, "{0} = w[{1} + {2}] (x)", &[D('r'), P('p'), S('o', 1)]).w(&[0]).ld(2));
    v.push(r(p("0 0 10"), LdM08bitToDreg, "{0} = b[{1} + {2}] (z)", &[D('r'), P('p'), S('o', 0)]).w(&[0]).ld(1));
    v.push(r(p("0 1 10"), LdM08bitToDreg, "{0} = b[{1} + {2}] (x)", &[D('r'), P('p'), S('o', 0)]).w(&[0]).ld(1));
    v.push(r(p("1 0 00"), StDregToM32bit, "[{0} + {1}] = {2}", &[P('p'), S('o', 2), D('r')]).st(4));
    v.push(r(p("1 1 00"), StPregToM32bit, "[{0} + {1}] = {2}", &[P('p'), S('o', 2), P('r')]).st(4));
    v.push(r(p("1 0 01"), StDregLToM16bit, "w[{0} + {1}] = {2}", &[P('p'), S('o', 1), D('r')]).st(2));
    v.push(r(p("1 0 10"), StDregToM08bit, "b[{0} + {1}] = {2}", &[P('p'), S('o', 0), D('r')]).st(1));
    // Linkage (p. 8-323, Figure 8-108): 1110 1000 0000 000 R FRM[15:0], uimm16s4
    v.push(r("1110 1000 0000 000 0 ffffffffffffffff", Linkage, "link {0}", &[U('f', 2)]).ir(&[Reg::Sp, Reg::Fp, Reg::Rets]).iw(&[Reg::Sp, Reg::Fp]).mem(MemKind::Store, 4, 2));
    v.push(r("1110 1000 0000 000 1 ----------------", Linkage, "unlink", &[]).ir(&[Reg::Sp, Reg::Fp]).iw(&[Reg::Sp, Reg::Fp, Reg::Rets]).mem(MemKind::Load, 4, 2));
    // LdStExcl (p. 8-317, Figure 8-100): 1110 11 W Z SZ[1:0] PTR[2:0] REG[2:0], low parcel zero
    let x = |s: &str| leak(format!("1110 11 {s} ppp rrr 0000000000000000"));
    let ld = MemKind::LoadExcl;
    let st = MemKind::StoreExcl;
    v.push(r(x("0 0 00"), LdX32bitToDreg, "{0} = [{1}] (excl)", &[D('r'), P('p')]).w(&[0]).mem(ld, 4, 1).rev(Rev::V2_2));
    v.push(r(x("0 0 01"), LdX16bitToDreg, "{0} = w[{1}] (z, excl)", &[D('r'), P('p')]).w(&[0]).mem(ld, 2, 1).rev(Rev::V2_2));
    v.push(r(x("0 1 01"), LdX16bitToDreg, "{0} = w[{1}] (x, excl)", &[D('r'), P('p')]).w(&[0]).mem(ld, 2, 1).rev(Rev::V2_2));
    v.push(r(x("0 0 10"), LdX08bitToDreg, "{0} = b[{1}] (z, excl)", &[D('r'), P('p')]).w(&[0]).mem(ld, 1, 1).rev(Rev::V2_2));
    v.push(r(x("0 1 10"), LdX08bitToDreg, "{0} = b[{1}] (x, excl)", &[D('r'), P('p')]).w(&[0]).mem(ld, 1, 1).rev(Rev::V2_2));
    v.push(r(x("0 0 11"), LdX16bitToDregL, "{0} = w[{1}] (excl)", &[DL('r'), P('p')]).w(&[0]).mem(ld, 2, 1).rev(Rev::V2_2));
    v.push(r(x("0 1 11"), LdX16bitToDregH, "{0} = w[{1}] (excl)", &[DH('r'), P('p')]).w(&[0]).mem(ld, 2, 1).rev(Rev::V2_2));
    v.push(r(x("1 0 00"), StDregToX32bit, "cc = ([{0}] = {1}) (excl)", &[P('p'), D('r')]).mem(st, 4, 1).rev(Rev::V2_2));
    v.push(r(x("1 0 01"), StDregLToX16bit, "cc = (w[{0}] = {1}) (excl)", &[P('p'), D('r')]).mem(st, 2, 1).rev(Rev::V2_2));
    v.push(r(x("1 0 10"), StDregToX08bit, "cc = (b[{0}] = {1}) (excl)", &[P('p'), D('r')]).mem(st, 1, 1).rev(Rev::V2_2));
    v.push(r(x("1 0 11"), StDregHToX16bit, "cc = (w[{0}] = {1}) (excl)", &[P('p'), DH('r')]).mem(st, 2, 1).rev(Rev::V2_2));
    v.push(r("1110 11 1 1 11 --- --- 0000000000000000", SyncExcl, "syncexcl", &[]).rev(Rev::V2_2));
    v
}

/// LoopSetup (p. 8-325, Figure 8-110): 1110 0000 1 ROP[1:0] C SOFF[3:0] IMM REG[2:0] LOP[1:0]
/// EOFF[9:0]. For ROP = 10 the count `uimm10` takes the instruction bits 19:10 (SOFF, IMM, REG
/// and LOP of the other forms); a count field of 0 means 0xFFFFFFFF (`uimm10` iencode attribute,
/// p. 8-339, and p. 8-133). See `docs/decoder.md`.
#[rustfmt::skip]
pub(crate) fn loop_setup(w: u32) -> Option<Slot> {
    if w >> 23 != 0b1_1100_0001 {
        return None;
    }
    let rop = (w >> 21) & 3;
    let c = (w >> 20) & 1;
    let soff = (w >> 16) & 0xf;
    let reg = (w >> 12) & 7;
    let lop = (w >> 10) & 3;
    let eoff = w & 0x3ff;
    let lc = if c == 0 { Reg::Lc0 } else { Reg::Lc1 };
    let (lt, lb) = if c == 0 {
        (Reg::Lt0, Reg::Lb0)
    } else {
        (Reg::Lt1, Reg::Lb1)
    };
    let bottom = i64::from(eoff) * 2;
    let top = i64::from(soff) * 2;
    let mut ops = [None; 8];
    ops[2] = Some(Operand::Reg(lc));
    let mut reads = super::ResSet::EMPTY;
    let (syn, rev): (&'static str, Rev) = match (lop, rop) {
        (_, 2) => {
            let n = (w >> 10) & 0x3ff;
            let count = if n == 0 { 0xffff_ffffu32 } else { n };
            ops[0] = Some(Operand::PcRel(bottom));
            ops[3] = Some(Operand::Imm(i64::from(count)));
            return Some(super::engine::loop_slot(
                w,
                "lsetup ({0}) {2} = {3}",
                ops,
                reads,
                lc,
                lt,
                lb,
                c,
                4,
                bottom,
                Rev::V2_0,
            ));
        }
        // IMM (and REG in the first form) are not used by these rows and left free
        (0, 0) => ("lsetup ({0}, {1}) {2}", Rev::Base),
        (0, 1) => ("lsetup ({0}, {1}) {2} = {3}", Rev::Base),
        (0, 3) => ("lsetup ({0}, {1}) {2} = {3} >> 1", Rev::Base),
        (1, 1) => ("lsetupz ({0}, {1}) {2} = {3}", Rev::V2_0),
        (1, 3) => ("lsetupz ({0}, {1}) {2} = {3} >> 1", Rev::V2_0),
        (2, 1) => ("lsetuplez ({0}, {1}) {2} = {3}", Rev::V2_0),
        (2, 3) => ("lsetuplez ({0}, {1}) {2} = {3} >> 1", Rev::V2_0),
        _ => return None,
    };
    ops[0] = Some(Operand::PcRel(top));
    ops[1] = Some(Operand::PcRel(bottom));
    if rop != 0 {
        let p = Reg::p(reg);
        ops[3] = Some(Operand::Reg(p));
        reads.insert(p);
    }
    Some(super::engine::loop_slot(
        w, syn, ops, reads, lc, lt, lb, c, top, bottom, rev,
    ))
}

/// 64-bit instructions (Multi table MAIN64, Rev 2.0, p. 8-326).
#[rustfmt::skip]
pub(crate) fn t64_rows() -> Vec<Row> {
    let mut v = Vec::new();
    let i32f = "iiiiiiiiiiiiiiii iiiiiiiiiiiiiiii";
    // LdStAbs (p. 8-316, Figure 8-99): 0xD800 IMM[31:0] 0000 SZ[1:0] W 00 Z 000 REG[2:0]
    let a = |s: &str| leak(format!("1101 1000 0000 0000 {i32f} 0000 {s} 000 rrr"));
    // s = "SZ SZ W 0 0 Z"
    v.push(r(a("00 0 00 0"), LdM32bitToDreg, "{0} = [{1}]", &[D('r'), Abs('i')]).w(&[0]).ld(4).rev(Rev::V2_0));
    v.push(r(a("00 0 00 1"), LdM32bitToPreg, "{0} = [{1}]", &[P('r'), Abs('i')]).w(&[0]).ld(4).rev(Rev::V2_0));
    v.push(r(a("01 0 00 0"), LdM16bitToDreg, "{0} = w[{1}] (z)", &[D('r'), Abs('i')]).w(&[0]).ld(2).rev(Rev::V2_0));
    v.push(r(a("01 0 00 1"), LdM16bitToDreg, "{0} = w[{1}] (x)", &[D('r'), Abs('i')]).w(&[0]).ld(2).rev(Rev::V2_0));
    v.push(r(a("10 0 00 0"), LdM08bitToDreg, "{0} = b[{1}] (z)", &[D('r'), Abs('i')]).w(&[0]).ld(1).rev(Rev::V2_0));
    v.push(r(a("10 0 00 1"), LdM08bitToDreg, "{0} = b[{1}] (x)", &[D('r'), Abs('i')]).w(&[0]).ld(1).rev(Rev::V2_0));
    v.push(r(a("11 0 00 0"), LdM16bitToDregL, "{0} = w[{1}]", &[DL('r'), Abs('i')]).w(&[0]).ld(2).rev(Rev::V2_0));
    v.push(r(a("11 0 00 1"), LdM16bitToDregH, "{0} = w[{1}]", &[DH('r'), Abs('i')]).w(&[0]).ld(2).rev(Rev::V2_0));
    v.push(r(a("00 1 00 0"), StDregToM32bit, "[{0}] = {1}", &[Abs('i'), D('r')]).st(4).rev(Rev::V2_0));
    v.push(r(a("00 1 00 1"), StPregToM32bit, "[{0}] = {1}", &[Abs('i'), P('r')]).st(4).rev(Rev::V2_0));
    v.push(r(a("01 1 00 0"), StDregLToM16bit, "w[{0}] = {1}", &[Abs('i'), D('r')]).st(2).rev(Rev::V2_0));
    v.push(r(a("10 1 00 0"), StDregToM08bit, "b[{0}] = {1}", &[Abs('i'), D('r')]).st(1).rev(Rev::V2_0));
    v.push(r(a("11 1 00 1"), StDregHToM16bit, "w[{0}] = {1}", &[Abs('i'), DH('r')]).st(2).rev(Rev::V2_0));
    // LdImm (p. 8-311, Figure 8-96): 0xDA00 | GRP[2:0] REG[2:0], IMM[31:0], DUMMY[15:0]
    v.push(r(leak(format!("1101 1010 00 ggg rrr {i32f} ----------------")), LdImmToReg, "{0} = {1}", &[G('g', 'r'), Abs('i')]).w(&[0]).rev(Rev::V2_0).chk(|w| (w >> 51) & 7 != 5));
    // Jump32 (p. 8-310, Figure 8-95): 1101 11 C 0 0000 000 REL, IMM[31:0], low parcel zero
    let j = |c: char, rel: char| {
        leak(format!(
            "1101 11 {c} 0 0000 000 {rel} {i32f} 0000000000000000"
        ))
    };
    v.push(r(j('0', '0'), JumpAbs, "jump.a {0}", &[Abs('i')]).flow(Fl::Jump(0)).rev(Rev::V2_0));
    v.push(r(j('0', '1'), JumpAbs, "jump {0}", &[Pc('i', 0)]).flow(Fl::Jump(0)).rev(Rev::V2_0));
    v.push(r(j('1', '0'), Call, "call.a {0}", &[Abs('i')]).flow(Fl::Call(0)).rev(Rev::V2_0));
    v.push(r(j('1', '1'), Call, "call {0}", &[Pc('i', 0)]).flow(Fl::Call(0)).rev(Rev::V2_0));
    v
}

/// Dsp32Alu (p. 8-255, Figure 8-89):
/// 1100 M 10 DEAD[2:0] HL AOPC[4:0] | AOP[1:0] S X DST0[2:0] DST1[2:0] SRC0[2:0] SRC1[2:0].
/// DEAD bits are required to be zero (see `docs/decoder.md`); M is free (bundles).
#[rustfmt::skip]
pub(crate) fn alu_rows() -> Vec<Row> {
    let mut v = Vec::new();
    let pat = |aopc: &str, rest: &str| leak(format!("1100 - 10 000 {aopc} {rest}"));
    // option tables
    const NS: &[&str] = &[" (ns)", " (s)"];
    const SX: &[&str] = &["", " (co)", " (s)", " (sco)"];
    const SXA: &[&str] = &[
        "",
        " (co)",
        " (s)",
        " (sco)",
        "!",
        "!",
        "!",
        "!",
        " (asr)",
        " (co, asr)",
        " (s, asr)",
        " (sco, asr)",
        " (asl)",
        " (co, asl)",
        " (s, asl)",
        " (sco, asl)",
    ];
    const AOPL: &[&str] = &["+|+", "+|-", "-|+", "-|-"];
    const RS: &[&str] = &["", " (r)"];
    const RSC: &[&str] = &["", ", r"];
    const XM: &[&str] = &[" (x)", " (z)"];
    // AddSubVec16 (AOPC 00000, 00001)
    v.push(r(pat("- 00000", "aa qq ddd --- sss ttt"), AddSubVec16, "{0} = {1} {2} {3}{4}", &[D('d'), D('s'), O('a', AOPL), D('t'), O('q', SX)]).w(&[0]));
    v.push(r(pat("0 00001", "zz zz ddd eee sss ttt"), AddSubVec16, "{0} = {1} +|+ {2}, {3} = {1} -|- {2}{4}", &[D('e'), D('s'), D('t'), D('d'), O('z', SXA)]).w(&[0, 3]));
    v.push(r(pat("1 00001", "zz zz ddd eee sss ttt"), AddSubVec16, "{0} = {1} +|- {2}, {3} = {1} -|+ {2}{4}", &[D('e'), D('s'), D('t'), D('d'), O('z', SXA)]).w(&[0, 3]));
    // AddSub16 (00010, 00011): DDST0_HL = DREG_x op DREG_y SAT2
    v.push(r(pat("h 00010", "u v S 0 ddd --- sss ttt"), AddSub16, "{0} = {1} + {2}{3}", &[Dhl('d', 'h'), Dhl('s', 'u'), Dhl('t', 'v'), O('S', NS)]).w(&[0]));
    v.push(r(pat("h 00011", "u v S 0 ddd --- sss ttt"), AddSub16, "{0} = {1} - {2}{3}", &[Dhl('d', 'h'), Dhl('s', 'u'), Dhl('t', 'v'), O('S', NS)]).w(&[0]));
    // AddSub32, AddSub32Dual (00100)
    v.push(r(pat("0 00100", "00 S 0 ddd --- sss ttt"), AddSub32, "{0} = {1} + {2}{3}", &[D('d'), D('s'), D('t'), O('S', NS)]).w(&[0]));
    v.push(r(pat("0 00100", "01 S 0 ddd --- sss ttt"), AddSub32, "{0} = {1} - {2}{3}", &[D('d'), D('s'), D('t'), O('S', NS)]).w(&[0]));
    v.push(r(pat("0 00100", "10 S 0 ddd eee sss ttt"), AddSub32Dual, "{0} = {1} + {2}, {3} = {1} - {2}{4}", &[D('e'), D('s'), D('t'), D('d'), O('S', NS)]).w(&[0, 3]));
    // AddSubRnd12 / AddSubRnd20 (00101)
    v.push(r(pat("h 00101", "00 0 0 ddd --- sss ttt"), AddSubRnd12, "{0} = {1} + {2} (rnd12)", &[Dhl('d', 'h'), D('s'), D('t')]).w(&[0]).ir(&[Reg::RndMod]));
    v.push(r(pat("h 00101", "01 0 0 ddd --- sss ttt"), AddSubRnd12, "{0} = {1} - {2} (rnd12)", &[Dhl('d', 'h'), D('s'), D('t')]).w(&[0]).ir(&[Reg::RndMod]));
    v.push(r(pat("h 00101", "10 0 1 ddd --- sss ttt"), AddSubRnd20, "{0} = {1} + {2} (rnd20)", &[Dhl('d', 'h'), D('s'), D('t')]).w(&[0]).ir(&[Reg::RndMod]));
    v.push(r(pat("h 00101", "11 0 1 ddd --- sss ttt"), AddSubRnd20, "{0} = {1} - {2} (rnd20)", &[Dhl('d', 'h'), D('s'), D('t')]).w(&[0]).ir(&[Reg::RndMod]));
    // Max/Min/Abs vector (00110) and 32-bit (00111)
    v.push(r(pat("0 00110", "00 0 0 ddd --- sss ttt"), Max16Vec, "{0} = max ({1}, {2}) (v)", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r(pat("0 00110", "01 0 0 ddd --- sss ttt"), Min16Vec, "{0} = min ({1}, {2}) (v)", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r(pat("0 00110", "10 0 0 ddd --- sss ---"), Abs2x16, "{0} = abs {1} (v)", &[D('d'), D('s')]).w(&[0]));
    v.push(r(pat("0 00111", "00 0 0 ddd --- sss ttt"), Max32, "{0} = max ({1}, {2})", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r(pat("0 00111", "01 0 0 ddd --- sss ttt"), Min32, "{0} = min ({1}, {2})", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r(pat("0 00111", "10 0 0 ddd --- sss ---"), Abs32, "{0} = abs {1}", &[D('d'), D('s')]).w(&[0]));
    v.push(r(pat("0 00111", "11 S 0 ddd --- sss ---"), Neg32, "{0} = -{1}{2}", &[D('d'), D('s'), O('S', NS)]).w(&[0]));
    // Accumulator clear, saturate, move (01000)
    let any = "--- --- --- ---";
    let acc = |aop: &str, s: &str| leak(format!("1100 - 10 000 0 01000 {aop} {s} 0 {any}"));
    v.push(r(acc("00", "0"), LdImmToAx, "{0} = 0", &[Fix(A0)]).w(&[0]));
    v.push(r(acc("00", "1"), AluSatAcc0, "{0} = {0} (s)", &[Fix(A0)]).rw(&[0]));
    v.push(r(acc("01", "0"), LdImmToAx, "{0} = 0", &[Fix(A1)]).w(&[0]));
    v.push(r(acc("01", "1"), AluSatAcc1, "{0} = {0} (s)", &[Fix(A1)]).rw(&[0]));
    v.push(r(acc("10", "0"), LdImmToAxDual, "{0} = {1} = 0", &[Fix(A1), Fix(A0)]).w(&[0, 1]));
    v.push(r(acc("10", "1"), AluSatAccDual, "{0} = {0} (s), {1} = {1} (s)", &[Fix(A1), Fix(A0)]).rw(&[0, 1]));
    v.push(r(acc("11", "0"), MvAxToAx, "{0} = {1}", &[Fix(A0), Fix(A1)]).w(&[0]));
    v.push(r(acc("11", "1"), MvAxToAx, "{0} = {1}", &[Fix(A1), Fix(A0)]).w(&[0]));
    // Moves into accumulators (01001)
    v.push(r(pat("h 01001", "00 0 0 --- --- sss ---"), MvDregHLToAxHL, "{0} = {1}", &[AccHL(0, 'h'), Dhl('s', 'h')]).w(&[0]));
    v.push(r(pat("0 01001", "00 1 x --- --- sss ---"), MvDregToAx, "{0} = {1}{2}", &[Fix(A0), D('s'), O('x', XM)]).w(&[0]).rev(Rev::V2_1));
    v.push(r(pat("0 01001", "01 0 0 --- --- sss ---"), MvDregLToAxX, "{0} = {1}", &[Fix(Operand::Reg(Reg::A0x)), DL('s')]).w(&[0]));
    v.push(r(pat("h 01001", "10 0 0 --- --- sss ---"), MvDregHLToAxHL, "{0} = {1}", &[AccHL(1, 'h'), Dhl('s', 'h')]).w(&[0]));
    v.push(r(pat("0 01001", "10 1 x --- --- sss ---"), MvDregToAx, "{0} = {1}{2}", &[Fix(A1), D('s'), O('x', XM)]).w(&[0]).rev(Rev::V2_1));
    v.push(r(pat("0 01001", "11 0 0 --- --- sss ---"), MvDregLToAxX, "{0} = {1}", &[Fix(Operand::Reg(Reg::A1x)), DL('s')]).w(&[0]));
    // Accumulator extension to register (01010)
    v.push(r(pat("0 01010", "00 0 0 ddd --- --- ---"), MvAxXToDregL, "{0} = {1}", &[DL('d'), Fix(Operand::Reg(Reg::A0x))]).w(&[0]));
    v.push(r(pat("0 01010", "01 0 0 ddd --- --- ---"), MvAxXToDregL, "{0} = {1}", &[DL('d'), Fix(Operand::Reg(Reg::A1x))]).w(&[0]));
    // Accumulator add (01011)
    v.push(r(pat("0 01011", "00 0 0 ddd --- --- ---"), AddAccExt, "{0} = ({1} += {2})", &[D('d'), Fix(A0), Fix(A1)]).w(&[0]).rw(&[1]));
    v.push(r(pat("h 01011", "01 0 0 ddd --- --- ---"), AddAccExt, "{0} = ({1} += {2})", &[Dhl('d', 'h'), Fix(A0), Fix(A1)]).w(&[0]).rw(&[1]));
    v.push(r(pat("0 01011", "10 0 0 --- --- --- ---"), AddSubAcc, "{0} += {1}", &[Fix(A0), Fix(A1)]).rw(&[0]));
    v.push(r(pat("0 01011", "10 1 0 --- --- --- ---"), AddSubAcc, "{0} += {1} (w32)", &[Fix(A0), Fix(A1)]).rw(&[0]));
    v.push(r(pat("0 01011", "11 0 0 --- --- --- ---"), AddSubAcc, "{0} -= {1}", &[Fix(A0), Fix(A1)]).rw(&[0]));
    v.push(r(pat("0 01011", "11 1 0 --- --- --- ---"), AddSubAcc, "{0} -= {1} (w32)", &[Fix(A0), Fix(A1)]).rw(&[0]));
    // 01100: AddOnSign, AddAccHalf, Pass32Rnd16
    v.push(r(pat("0 01100", "00 0 0 ddd --- sss ttt"), AddOnSign, "{0} = {1} = sign ({2}) * {3} + sign ({4}) * {5}", &[DH('d'), DL('d'), DH('s'), DH('t'), DL('s'), DL('t')]).w(&[0, 1]));
    v.push(r(pat("0 01100", "01 0 0 ddd eee --- ---"), AddAccHalf, "{0} = a1.l + a1.h, {1} = a0.l + a0.h", &[D('e'), D('d')]).w(&[0, 1]).ir(&[Reg::A0w, Reg::A1w]));
    v.push(r(pat("h 01100", "11 0 0 ddd --- sss ---"), Pass32Rnd16, "{0} = {1} (rnd)", &[Dhl('d', 'h'), D('s')]).w(&[0]).ir(&[Reg::RndMod]));
    // Search (01101): (DST1, DST0) = search SRC0 (gt/ge/lt/le); uses P0 and A0/A1 (p. 8-34)
    for (aop, m) in [("00", "gt"), ("01", "ge"), ("10", "lt"), ("11", "le")] {
        let syn = leak(format!("({{0}}, {{1}}) = search {{2}} ({m})"));
        v.push(r(pat("0 01101", leak(format!("{aop} 0 0 ddd eee sss ---"))), Search, syn, &[D('e'), D('d'), D('s'), Fix(A0), Fix(A1)]).w(&[0, 1]).rw(&[3, 4]).ir(&[Reg::P0]));
    }
    // Negate and absolute value of accumulators (01110, 10000), vector negate (01111)
    v.push(r(pat("0 01110", "00 0 0 --- --- --- ---"), NegAcc0, "{0} = -{1}", &[Fix(A0), Fix(A0)]).w(&[0]));
    v.push(r(pat("1 01110", "00 0 0 --- --- --- ---"), NegAcc1, "{0} = -{1}", &[Fix(A1), Fix(A0)]).w(&[0]));
    v.push(r(pat("0 01110", "01 0 0 --- --- --- ---"), NegAcc0, "{0} = -{1}", &[Fix(A0), Fix(A1)]).w(&[0]));
    v.push(r(pat("1 01110", "01 0 0 --- --- --- ---"), NegAcc1, "{0} = -{1}", &[Fix(A1), Fix(A1)]).w(&[0]));
    v.push(r(pat("0 01110", "11 0 0 --- --- --- ---"), NegAccDual, "{0} = -{0}, {1} = -{1}", &[Fix(A1), Fix(A0)]).rw(&[0, 1]));
    v.push(r(pat("0 01111", "11 0 0 ddd --- sss ---"), Neg16Vec, "{0} = -{1} (v)", &[D('d'), D('s')]).w(&[0]));
    v.push(r(pat("0 10000", "00 0 0 --- --- --- ---"), AbsAcc0, "{0} = abs {1}", &[Fix(A0), Fix(A0)]).w(&[0]));
    v.push(r(pat("1 10000", "00 0 0 --- --- --- ---"), AbsAcc1, "{0} = abs {1}", &[Fix(A1), Fix(A0)]).w(&[0]));
    v.push(r(pat("0 10000", "01 0 0 --- --- --- ---"), AbsAcc0, "{0} = abs {1}", &[Fix(A0), Fix(A1)]).w(&[0]));
    v.push(r(pat("1 10000", "01 0 0 --- --- --- ---"), AbsAcc1, "{0} = abs {1}", &[Fix(A1), Fix(A1)]).w(&[0]));
    v.push(r(pat("0 10000", "11 0 0 --- --- --- ---"), AbsAccDual, "{0} = abs {0}, {1} = abs {1}", &[Fix(A1), Fix(A0)]).rw(&[0, 1]));
    v.push(r(pat("1 10000", "11 S X --- --- sss ttt"), MvDregToAxDual, "{0} = {1}{2}, {3} = {4}{5}", &[Fix(A1), D('t'), O('S', XM), Fix(A0), D('s'), O('X', XM)]).w(&[0, 3]).rev(Rev::V2_1));
    // Dual accumulator add/subtract to registers (10001)
    v.push(r(pat("0 10001", "00 S 0 ddd eee --- ---"), AddSubAccExt, "{0} = a1 + a0, {1} = a1 - a0{2}", &[D('e'), D('d'), O('S', NS)]).w(&[0, 1]).ir(&[Reg::A0x, Reg::A0w, Reg::A1x, Reg::A1w]));
    v.push(r(pat("0 10001", "01 S 0 ddd eee --- ---"), AddSubAccExt, "{0} = a0 + a1, {1} = a0 - a1{2}", &[D('e'), D('d'), O('S', NS)]).w(&[0, 1]).ir(&[Reg::A0x, Reg::A0w, Reg::A1x, Reg::A1w]));
    // Video ALU (10010 to 11000); the byte operations take their alignment from I0 and I1
    const VID: &[Reg] = &[Reg::I0, Reg::I1];
    v.push(r(pat("0 10010", "00 S 0 --- --- sss ttt"), Sad8Vec, "saa ({0}, {1}){2}", &[Pair2('s'), Pair2('t'), O('S', RS), Fix(A0), Fix(A1)]).rw(&[3, 4]).ir(VID));
    v.push(r(pat("0 10010", "11 0 0 --- --- --- ---"), DisAlignExcept, "disalgnexcpt", &[]));
    v.push(r(pat("0 10100", "00 S 0 ddd --- sss ttt"), Avg8Vec, "{0} = byteop1p ({1}, {2}){3}", &[D('d'), Pair2('s'), Pair2('t'), O('S', RS)]).w(&[0]).ir(VID));
    v.push(r(pat("0 10100", "01 S 0 ddd --- sss ttt"), Avg8Vec, "{0} = byteop1p ({1}, {2}) (t{3})", &[D('d'), Pair2('s'), Pair2('t'), O('S', RSC)]).w(&[0]).ir(VID));
    v.push(r(pat("0 10101", "00 S 0 ddd eee sss ttt"), AddSub4x8, "({0}, {1}) = byteop16p ({2}, {3}){4}", &[D('e'), D('d'), Pair2('s'), Pair2('t'), O('S', RS)]).w(&[0, 1]).ir(VID));
    v.push(r(pat("0 10101", "01 S 0 ddd eee sss ttt"), AddSub4x8, "({0}, {1}) = byteop16m ({2}, {3}){4}", &[D('e'), D('d'), Pair2('s'), Pair2('t'), O('S', RS)]).w(&[0, 1]).ir(VID));
    for (aop, hl, m) in [
        ("00", "0", "rndl"),
        ("00", "1", "rndh"),
        ("01", "0", "tl"),
        ("01", "1", "th"),
    ] {
        let syn = leak(format!("{{0}} = byteop2p ({{1}}, {{2}}) ({m}{{3}})"));
        v.push(r(leak(format!("1100 - 10 000 {hl} 10110 {aop} S 0 ddd --- sss ttt")), Avg4x8Vec, syn, &[D('d'), Pair2('s'), Pair2('t'), O('S', RSC)]).w(&[0]).ir(VID));
    }
    v.push(r(pat("0 10111", "00 S 0 ddd --- sss ttt"), AddClip, "{0} = byteop3p ({1}, {2}) (lo{3})", &[D('d'), Pair2('s'), Pair2('t'), O('S', RSC)]).w(&[0]).ir(VID));
    v.push(r(pat("1 10111", "00 S 0 ddd --- sss ttt"), AddClip, "{0} = byteop3p ({1}, {2}) (hi{3})", &[D('d'), Pair2('s'), Pair2('t'), O('S', RSC)]).w(&[0]).ir(VID));
    v.push(r(pat("0 11000", "00 0 0 ddd --- sss ttt"), BytePack, "{0} = bytepack ({1}, {2})", &[D('d'), D('s'), D('t')]).w(&[0]));
    v.push(r(pat("0 11000", "01 S 0 ddd eee sss ---"), ByteUnPack, "({0}, {1}) = byteunpack {2}{3}", &[D('e'), D('d'), Pair2('s'), O('S', RS)]).w(&[0, 1]).ir(VID));
    // AddSubAC0 (11001), Rev 2.0
    v.push(r(pat("0 11001", "00 S 0 ddd --- sss ttt"), AddSubAC0, "{0} = {1} + {2} + ac0{3}", &[D('d'), D('s'), D('t'), O('S', NS)]).w(&[0]).ir(&[Reg::Ac0]).rev(Rev::V2_0));
    v.push(r(pat("0 11001", "01 S 0 ddd --- sss ttt"), AddSubAC0, "{0} = {1} - {2} + ac0 - 1{3}", &[D('d'), D('s'), D('t'), O('S', NS)]).w(&[0]).ir(&[Reg::Ac0]).rev(Rev::V2_0));
    v
}

/// Dsp32Shf (p. 8-301, Figure 8-92) and Dsp32ShfImm (p. 8-305, Figure 8-93):
/// 1100 M 110 I DEAD[1:0] SOPC[4:0] | SOP[1:0] HLS[1:0] DST[2:0] (000 | IMM[5:0]) SRC0/SRC1 or SRC.
/// DEAD is required to be zero.
#[rustfmt::skip]
pub(crate) fn shf_rows() -> Vec<Row> {
    let mut v = Vec::new();
    let reg = |sopc: &str, sop: &str, hls: &str| {
        leak(format!(
            "1100 - 110 0 00 {sopc} {sop} {hls} ddd 000 sss ttt"
        ))
    };
    // AShift16 / LShift16 by register: value SRC1, magnitude SRC0.L; HLS = dst half, src half
    for (sop, op, syn) in [
        ("00", AShift16, "{0} = ashift {1} by {2}"),
        ("01", AShift16, "{0} = ashift {1} by {2} (s)"),
        ("10", LShift16, "{0} = lshift {1} by {2}"),
    ] {
        v.push(r(leak(format!("1100 - 110 0 00 00000 {sop} H h ddd 000 sss ttt")), op, syn, &[Dhl('d', 'H'), Dhl('t', 'h'), DL('s')]).w(&[0]));
    }
    v.push(r(reg("00001", "00", "00"), AShift16Vec, "{0} = ashift {1} by {2} (v)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00001", "01", "00"), AShift16Vec, "{0} = ashift {1} by {2} (v, s)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00001", "10", "00"), LShift16Vec, "{0} = lshift {1} by {2} (v)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00010", "00", "00"), AShift32, "{0} = ashift {1} by {2}", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00010", "01", "00"), AShift32, "{0} = ashift {1} by {2} (s)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00010", "10", "00"), LShift, "{0} = lshift {1} by {2}", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00010", "11", "00"), ShiftRot32, "{0} = rot {1} by {2}", &[D('d'), D('t'), DL('s')]).w(&[0]).ir(&[Reg::Cc]));
    let accr =
        |sop: &str, n: &str| leak(format!("1100 - 110 0 00 00011 {sop} {n} --- 000 sss ---"));
    for (n, a) in [("00", A0), ("01", A1)] {
        v.push(r(accr("00", n), AShiftAcc, "{0} = ashift {0} by {1}", leak_src(&[Fix(a), DL('s')])).rw(&[0]).astat(acc_flags(a)));
        v.push(r(accr("01", n), LShiftA, "{0} = lshift {0} by {1}", leak_src(&[Fix(a), DL('s')])).rw(&[0]).astat(acc_flags(a)));
        v.push(r(accr("10", n), ShiftRotAcc, "{0} = rot {0} by {1}", leak_src(&[Fix(a), DL('s')])).rw(&[0]).ir(&[Reg::Cc]));
    }
    v.push(r(leak("1100 - 110 0 00 00100 u v 00 ddd 000 sss ttt".to_string()), Pack16Vec, "{0} = pack ({1}, {2})", &[D('d'), Dhl('t', 'u'), Dhl('s', 'v')]).w(&[0]));
    let un =
        |sopc: &str, sop: &str| leak(format!("1100 - 110 0 00 {sopc} {sop} 00 ddd 000 --- ttt"));
    v.push(r(un("00101", "00"), ShiftSignBits32, "{0} = signbits {1}", &[DL('d'), D('t')]).w(&[0]));
    v.push(r(un("00101", "01"), ShiftSignBits32, "{0} = signbits {1}", &[DL('d'), DL('t')]).w(&[0]));
    v.push(r(un("00101", "10"), ShiftSignBits32, "{0} = signbits {1}", &[DL('d'), DH('t')]).w(&[0]));
    let nn =
        |sopc: &str, sop: &str| leak(format!("1100 - 110 0 00 {sopc} {sop} 00 ddd 000 --- ---"));
    v.push(r(nn("00110", "00"), ShiftSignBitsAcc, "{0} = signbits {1}", &[DL('d'), Fix(A0)]).w(&[0]));
    v.push(r(nn("00110", "01"), ShiftSignBitsAcc, "{0} = signbits {1}", &[DL('d'), Fix(A1)]).w(&[0]));
    v.push(r(un("00110", "11"), ShiftOnes, "{0} = ones {1}", &[DL('d'), D('t')]).w(&[0]));
    v.push(r(reg("00111", "00", "00"), ShiftExpAdj32, "{0} = expadj ({1}, {2})", &[DL('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00111", "01", "00"), ShiftExpAdj32, "{0} = expadj ({1}, {2}) (v)", &[DL('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00111", "10", "00"), ShiftExpAdj32, "{0} = expadj ({1}, {2})", &[DL('d'), DL('t'), DL('s')]).w(&[0]));
    v.push(r(reg("00111", "11", "00"), ShiftExpAdj32, "{0} = expadj ({1}, {2})", &[DL('d'), DH('t'), DL('s')]).w(&[0]));
    let bm = |sop: &str| leak(format!("1100 - 110 0 00 01000 {sop} 00 --- 000 sss ttt"));
    v.push(r(bm("00"), BitMux, "bitmux ({0}, {1}, {2}) (asr)", &[D('s'), D('t'), Fix(A0)]).rw(&[0, 1, 2]));
    v.push(r(bm("01"), BitMux, "bitmux ({0}, {1}, {2}) (asl)", &[D('s'), D('t'), Fix(A0)]).rw(&[0, 1, 2]));
    v.push(r(un("01001", "00"), ShiftVitMax, "{0} = vit_max ({1}) (asl)", &[DL('d'), D('t'), Fix(A0)]).w(&[0]).rw(&[2]));
    v.push(r(un("01001", "01"), ShiftVitMax, "{0} = vit_max ({1}) (asr)", &[DL('d'), D('t'), Fix(A0)]).w(&[0]).rw(&[2]));
    v.push(r(reg("01001", "10", "00"), ShiftDualVitMax, "{0} = vit_max ({1}, {2}) (asl)", &[D('d'), D('t'), D('s'), Fix(A0)]).w(&[0]).rw(&[3]));
    v.push(r(reg("01001", "11", "00"), ShiftDualVitMax, "{0} = vit_max ({1}, {2}) (asr)", &[D('d'), D('t'), D('s'), Fix(A0)]).w(&[0]).rw(&[3]));
    v.push(r(reg("01010", "00", "00"), ShiftExtract, "{0} = extract ({1}, {2}) (z)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("01010", "01", "00"), ShiftExtract, "{0} = extract ({1}, {2}) (x)", &[D('d'), D('t'), DL('s')]).w(&[0]));
    v.push(r(reg("01010", "10", "00"), ShiftDeposit, "{0} = deposit ({1}, {2})", &[D('d'), D('t'), D('s')]).w(&[0]));
    v.push(r(reg("01010", "11", "00"), ShiftDeposit, "{0} = deposit ({1}, {2}) (x)", &[D('d'), D('t'), D('s')]).w(&[0]));
    let bx = |sop: &str| leak(format!("1100 - 110 0 00 01011 {sop} 00 ddd 000 sss ---"));
    v.push(r(bx("00"), BxorNf, "{0} = cc = bxorshift (a0, {1})", &[DL('d'), D('s')]).w(&[0]).ir(&[Reg::A0x, Reg::A0w]));
    v.push(r(bx("01"), BxorNf, "{0} = cc = bxor (a0, {1})", &[DL('d'), D('s')]).w(&[0]).ir(&[Reg::A0x, Reg::A0w]));
    v.push(r(nn("01100", "00"), BxorShiftNf, "{0} = bxorshift ({0}, {1}, cc)", &[Fix(A0), Fix(A1)]).rw(&[0]).ir(&[Reg::Cc]));
    v.push(r(nn("01100", "01"), Bxor, "{0} = cc = bxor (a0, a1, cc)", &[DL('d')]).w(&[0]).ir(&[Reg::A0x, Reg::A0w, Reg::A1x, Reg::A1w, Reg::Cc]));
    v.push(r(reg("01101", "00", "00"), ShiftAlign, "{0} = align8 ({1}, {2})", &[D('d'), D('t'), D('s')]).w(&[0]));
    v.push(r(reg("01101", "01", "00"), ShiftAlign, "{0} = align16 ({1}, {2})", &[D('d'), D('t'), D('s')]).w(&[0]));
    v.push(r(reg("01101", "10", "00"), ShiftAlign, "{0} = align24 ({1}, {2})", &[D('d'), D('t'), D('s')]).w(&[0]));
    // Dsp32ShfImm: IMM[5:0] at bits 8:3, SRC at 2:0
    let im = |sopc: &str, sop: &str, hls: &str| {
        leak(format!("1100 - 110 1 00 {sopc} {sop} {hls} ddd iiiiii ttt"))
    };
    for (sop, op, pos, neg, sfx) in [
        ("00", AShift16, "<<<", ">>>", ""),
        ("01", AShift16, "<<", ">>>", " (s)"),
        ("10", LShift16, "<<", ">>", ""),
    ] {
        let syn = leak(format!("{{0}} = {{1}} {{2}} {{3}}{sfx}"));
        v.push(r(leak(format!("1100 - 110 1 00 00000 {sop} H h ddd iiiiii ttt")), op, syn, leak_src(&[Dhl('d', 'H'), Dhl('t', 'h'), ShOp('i', 4, pos, neg), ShAmt('i', 4)])).w(&[0]));
    }
    v.push(r(im("00001", "00", "00"), AShift16Vec, "{0} = {1} {2} {3} (v)", &[D('d'), D('t'), ShOp('i', 4, "<<<", ">>>"), ShAmt('i', 4)]).w(&[0]));
    v.push(r(im("00001", "01", "00"), AShift16Vec, "{0} = {1} {2} {3} (v, s)", &[D('d'), D('t'), ShOp('i', 4, "<<", ">>>"), ShAmt('i', 4)]).w(&[0]));
    v.push(r(im("00001", "10", "00"), LShift16Vec, "{0} = {1} {2} {3} (v)", &[D('d'), D('t'), ShOp('i', 4, "<<", ">>"), ShAmt('i', 4)]).w(&[0]));
    v.push(r(im("00010", "00", "00"), AShift32, "{0} = {1} {2} {3}", &[D('d'), D('t'), ShOp('i', 5, "<<<", ">>>"), ShAmt('i', 5)]).w(&[0]));
    v.push(r(im("00010", "01", "00"), AShift32, "{0} = {1} {2} {3} (s)", &[D('d'), D('t'), ShOp('i', 5, "<<", ">>>"), ShAmt('i', 5)]).w(&[0]));
    v.push(r(im("00010", "10", "00"), LShift, "{0} = {1} {2} {3}", &[D('d'), D('t'), ShOp('i', 5, "<<", ">>"), ShAmt('i', 5)]).w(&[0]));
    v.push(r(im("00010", "11", "00"), ShiftRot32, "{0} = rot {1} by {2}", &[D('d'), D('t'), S('i', 0)]).w(&[0]).ir(&[Reg::Cc]));
    let acci = |sop: &str, n: &str| leak(format!("1100 - 110 1 00 00011 {sop} {n} --- iiiiii ---"));
    for (n, a) in [("00", A0), ("01", A1)] {
        v.push(r(acci("00", n), AShiftAcc, "{0} = {0} {1} {2}", leak_src(&[Fix(a), ShOp('i', 5, "<<<", ">>>"), ShAmt('i', 5)])).rw(&[0]).astat(acc_flags(a)));
        v.push(r(acci("01", n), LShiftA, "{0} = {0} {1} {2}", leak_src(&[Fix(a), ShOp('i', 5, "<<", ">>"), ShAmt('i', 5)])).rw(&[0]).astat(acc_flags(a)));
        v.push(r(acci("10", n), ShiftRotAcc, "{0} = rot {0} by {1}", leak_src(&[Fix(a), S('i', 0)])).rw(&[0]).ir(&[Reg::Cc]));
    }
    v
}

/// AShiftAcc / LShiftA flags: AZ, AN and the shifted accumulator's AV bit (pp. 8-113, 8-121).
fn acc_flags(a: Operand) -> super::ResSet {
    if a == A0 {
        fl::set(&[Reg::Az, Reg::An, Reg::Av0])
    } else {
        fl::set(&[Reg::Az, Reg::An, Reg::Av1])
    }
}

/// LdStPmod with the same register as pointer and index "functions as a simple,
/// non-incrementing" access (p. 8-174): printed without the post-modify, pointer not written.
fn pmod_same(s: &mut Slot) {
    let (ptr, idx) = ((s.raw & 7) as u32, ((s.raw >> 3) & 7) as u32);
    if ptr != idx {
        return;
    }
    if let super::Syntax::Template(t) = s.syntax {
        s.syntax = super::Syntax::Template(match t {
            "{0} = [{1} ++ {2}]" => "{0} = [{1}]",
            "{0} = w[{1} ++ {2}]" => "{0} = w[{1}]",
            "{0} = w[{1} ++ {2}] (z)" => "{0} = w[{1}] (z)",
            "{0} = w[{1} ++ {2}] (x)" => "{0} = w[{1}] (x)",
            "[{0} ++ {1}] = {2}" => "[{0}] = {2}",
            "w[{0} ++ {1}] = {2}" => "w[{0}] = {2}",
            other => other,
        });
    }
    let p = Reg::p(ptr);
    let mut w = s.writes;
    w.0 &= !(1u128 << p as u8);
    s.writes = w;
}
