//! The operation enum: one variant per instruction reference page of PRM chapter 8.
//!
//! Each variant carries the PRM page of its reference page, the ASTAT bits its "ASTAT Flags" table
//! marks as affected (the bold italic entries of that table; 89 tables in the PRM), its timing class
//! and whether Table 8-33 ("32-Bit DSP Instructions", pp. 8-352 to 8-355) lists it as issuable in
//! the 32-bit slot of a multi-issue instruction. Instructions whose reference page has no ASTAT
//! table affect no ASTAT bit according to the PRM. Where a table and the instruction's own
//! description disagree, the decision is recorded in `docs/decoder.md` ("ASTAT tables").

use super::regs::{Reg, ResSet};
use super::timing::TimingClass;

/// Compact ASTAT-bit sets used by the metadata table.
pub(crate) mod fl {
    use super::Reg::*;
    use super::{Reg, ResSet};
    pub const fn set(bits: &[Reg]) -> ResSet {
        let mut v = 0u128;
        let mut i = 0;
        while i < bits.len() {
            v |= 1u128 << bits[i] as u8;
            i += 1;
        }
        ResSet(v)
    }
    pub const NONE: ResSet = ResSet(0);
    pub const CC: ResSet = set(&[Cc]);
    pub const AQ: ResSet = set(&[Aq]);
    pub const ZN_V: ResSet = set(&[Az, An, V]);
    pub const ZN_V_VS: ResSet = set(&[Az, An, V, Vs]);
    pub const ZN_AC0_V: ResSet = set(&[Az, An, Ac0, V]);
    pub const ZN_AC0_V_VS: ResSet = set(&[Az, An, Ac0, V, Vs]);
    pub const ZN_AC01_V_VS: ResSet = set(&[Az, An, Ac0, Ac1, V, Vs]);
    pub const ZN_AV0: ResSet = set(&[Az, An, Av0, Av0s]);
    pub const ZN_AV1: ResSet = set(&[Az, An, Av1, Av1s]);
    pub const ZN_AV01: ResSet = set(&[Az, An, Av0, Av0s, Av1, Av1s]);
    pub const ZN_AV0_V_VS: ResSet = set(&[Az, An, Av0, Av0s, V, Vs]);
    pub const ZN_AC0_AV0: ResSet = set(&[Az, An, Ac0, Av0, Av0s]);
    pub const ZN_AC0_CC: ResSet = set(&[Az, An, Ac0, Cc]);
    pub const AV0: ResSet = set(&[Av0, Av0s]);
    pub const AV01: ResSet = set(&[Av0, Av0s, Av1, Av1s]);
    pub const V_VS: ResSet = set(&[V, Vs]);
    pub const V_VS_AV01: ResSet = set(&[V, Vs, Av0, Av0s, Av1, Av1s]);
    pub const ZN_V_VS_AV1: ResSet = set(&[Az, An, V, Vs, Av1, Av1s]);
    pub const ZN_V_VS_AV0: ResSet = set(&[Az, An, V, Vs, Av0, Av0s]);
    pub const ZN_AV0_ONLY: ResSet = set(&[Az, An, Av0]);
}

macro_rules! ops {
    ($( $v:ident, $page:literal, $t:ident, $p32:literal, $fl:ident; )*) => {
        /// An instruction, named as its PRM chapter 8 reference page names it.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Op { $( $v, )* }

        impl Op {
            /// The PRM's short name (the parenthesised name of the reference page).
            pub fn name(self) -> &'static str {
                match self { $( Op::$v => stringify!($v), )* }
            }
            /// PRM page of the instruction reference page (chapter 8 numbering).
            pub fn prm_page(self) -> &'static str {
                match self { $( Op::$v => $page, )* }
            }
            /// Timing class (see [`TimingClass`]).
            pub fn timing(self) -> TimingClass {
                match self { $( Op::$v => TimingClass::$t, )* }
            }
            /// Listed in Table 8-33 (32-bit instructions issuable in a multi-issue instruction).
            pub fn parallel32(self) -> bool {
                match self { $( Op::$v => $p32, )* }
            }
            /// ASTAT bits the reference page's ASTAT table marks as affected.
            pub fn astat_writes(self) -> ResSet {
                match self { $( Op::$v => fl::$fl, )* }
            }
            /// Every operation, in declaration order.
            pub const ALL: &'static [Op] = &[ $( Op::$v, )* ];
        }
    };
}

ops! {
    // Arithmetic: add and subtract (pp. 8-3 to 8-14)
    AddSub16, "8-4", Alu, false, ZN_AC0_V_VS;
    AddSubVec16, "8-5", Alu, true, ZN_AC01_V_VS;
    AddImm, "8-7", Alu, false, ZN_AC0_V_VS;
    AddSub32, "8-8", Alu, true, ZN_AC0_V_VS;
    AddSub32Dual, "8-9", Alu, false, ZN_AC0_V_VS;
    AddSubAC0, "8-10", Alu, false, ZN_V_VS;
    AddAccExt, "8-11", AluAcc, false, ZN_AV0_V_VS;
    AddSubAcc, "8-12", AluAcc, true, ZN_AC0_AV0;
    AddSubAccExt, "8-13", AluAcc, false, ZN_AC01_V_VS;
    AddSubShift, "8-14", Alu, false, ZN_V_VS;
    // Bit operations (pp. 8-15 to 8-28)
    ShiftOnes, "8-16", Shift, true, NONE;
    ShiftSignBits32, "8-16", Shift, true, NONE;
    ShiftSignBitsAcc, "8-17", Shift, false, NONE;
    BitMux, "8-18", Shift, true, NONE;
    ShiftBitMod, "8-21", Shift, false, ZN_AC0_V;
    ShiftBitTst, "8-22", Shift, false, CC;
    ShiftDeposit, "8-23", Shift, true, ZN_AC0_V;
    ShiftExtract, "8-26", Shift, true, ZN_AC0_V;
    // Comparison (pp. 8-29 to 8-35)
    Max16Vec, "8-30", Alu, true, ZN_V;
    Min16Vec, "8-31", Alu, true, ZN_V;
    Max32, "8-32", Alu, true, ZN_V;
    Min32, "8-33", Alu, true, ZN_V;
    Search, "8-34", AluAcc, true, NONE;
    // Conversion (pp. 8-36 to 8-49)
    Abs2x16, "8-36", Alu, true, ZN_V_VS;
    Abs32, "8-38", Alu, true, ZN_V_VS;
    AbsAcc0, "8-39", AluAcc, false, ZN_AV0;
    AbsAcc1, "8-40", AluAcc, false, ZN_AV1;
    AbsAccDual, "8-41", AluAcc, false, ZN_AV01;
    Neg16Vec, "8-42", Alu, true, ZN_AC0_V_VS;
    Neg32, "8-42", Alu, true, ZN_V_VS;
    NegAcc0, "8-44", AluAcc, false, ZN_AV0;
    NegAcc1, "8-44", AluAcc, false, ZN_AV1;
    NegAccDual, "8-45", AluAcc, false, ZN_AV01;
    Pass32Rnd16, "8-46", Alu, true, ZN_V_VS;
    AluSatAcc0, "8-47", AluAcc, true, ZN_AV0;
    AluSatAcc1, "8-48", AluAcc, true, ZN_AV1;
    AluSatAccDual, "8-49", AluAcc, true, ZN_AV01;
    // Logic (pp. 8-50 to 8-51)
    Logic32, "8-50", Alu, false, ZN_AC0_V;
    Not32, "8-51", Alu, false, ZN_AC0_V;
    // Moves (pp. 8-52 to 8-67)
    MvA0ToDregE, "8-52", AluAcc, true, ZN_V_VS;
    MvA0ToDregL, "8-53", AluAcc, false, ZN_V_VS;
    MvA1ToDregH, "8-54", AluAcc, false, ZN_V_VS;
    MvA1ToDregO, "8-56", AluAcc, true, ZN_V_VS;
    MvAxToAx, "8-57", AluAcc, false, NONE;
    MvAxToDreg, "8-57", AluAcc, false, ZN_V_VS;
    MvAxXToDregL, "8-58", AluAcc, false, NONE;
    MvDregBToDreg, "8-59", Alu, false, ZN_AC0_V;
    MvDregHLToAxHL, "8-60", AluAcc, true, NONE;
    MvDregLToAxX, "8-61", AluAcc, false, NONE;
    MvDregLToDreg, "8-62", Alu, false, ZN_AC0_V;
    MvDregToAx, "8-63", AluAcc, true, NONE;
    MvDregToAxDual, "8-64", AluAcc, false, NONE;
    MvRegToReg, "8-64", Move, false, NONE;
    MvRegToRegCond, "8-65", Move, false, NONE;
    ParaMvA1ToDregHwithMvA0ToDregL, "8-66", AluAcc, false, ZN_V_VS;
    ParaMvA1ToDregOwithMvA0ToDregE, "8-67", AluAcc, false, ZN_V_VS;
    // Multiplication (pp. 8-68 to 8-95)
    Mac16, "8-69", Mac16, true, AV01;
    Mac16WithMv, "8-70", Mac16, true, V_VS_AV01;
    Mac32, "8-72", Mac32, false, AV0;
    Mac32WithMv, "8-74", Mac32, false, V_VS_AV01;
    Mac32Cmplx, "8-76", MacCmplx, false, AV01;
    Mac32CmplxWithMv, "8-78", MacCmplx, false, V_VS_AV01;
    Mac32CmplxWithMvN, "8-80", MacCmplx, false, ZN_V_VS;
    Mult16, "8-83", Mac16, true, V_VS;
    Mult32, "8-85", Mac32, true, V_VS;
    MultInt, "8-86", Mac32, false, NONE;
    ParaMac16AndMac16, "8-87", Mac16, false, AV01;
    ParaMac16AndMac16WithMv, "8-88", Mac16, false, V_VS_AV01;
    ParaMac16WithMvAndMac16, "8-89", Mac16, false, V_VS_AV01;
    ParaMac16WithMvAndMac16WithMv, "8-90", Mac16, false, V_VS_AV01;
    ParaMac16AndMv, "8-91", Mac16, false, ZN_V_VS_AV1;
    ParaMac16WithMvAndMv, "8-92", Mac16, false, ZN_V_VS_AV1;
    ParaMult16AndMult16, "8-93", Mac16, false, V_VS;
    ParaMvAndMac16, "8-94", Mac16, false, ZN_V_VS_AV0;
    ParaMvAndMac16WithMv, "8-95", Mac16, false, ZN_V_VS_AV0;
    // Pointer math (pp. 8-96 to 8-101)
    DagAdd32, "8-97", Dag, false, NONE;
    DagAddImm, "8-98", Dag, false, NONE;
    DagAddSubShift, "8-99", Dag, false, NONE;
    PtrOp, "8-100", Dag, false, NONE;
    LShiftPtr, "8-101", Dag, false, NONE;
    // Rotate (pp. 8-101 to 8-103)
    ShiftRot32, "8-102", Shift, true, CC;
    ShiftRotAcc, "8-103", Shift, true, CC;
    // Shift (pp. 8-104 to 8-122)
    AShift16, "8-105", Shift, false, ZN_V_VS;
    AShift16Vec, "8-108", Shift, true, ZN_V_VS;
    AShift32, "8-110", Shift, true, ZN_V_VS;
    AShiftAcc, "8-113", Shift, true, ZN_AV0_ONLY;
    LShift16, "8-115", Shift, true, ZN_V;
    LShift16Vec, "8-117", Shift, true, ZN_V;
    LShift, "8-119", Shift, false, ZN_V;
    LShiftA, "8-121", Shift, false, ZN_AV0_ONLY;
    // Sequencer: branches (pp. 8-124 to 8-133)
    BrCC, "8-125", BranchCond, false, NONE;
    Jump, "8-126", BranchIndirect, false, NONE;
    JumpAbs, "8-127", Jump, false, NONE;
    Call, "8-128", Call, false, NONE;
    Return, "8-129", Return, false, NONE;
    LoopSetup, "8-130", LoopSetup, false, NONE;
    // CC bit management (pp. 8-134 to 8-141)
    CCToDreg, "8-134", CcOp, false, NONE;
    CCToStat16, "8-135", CcOp, false, NONE;
    MvToCC, "8-136", CcOp, false, CC;
    MvToCCStat, "8-137", CcOp, false, CC;
    CCFlagP, "8-138", CcOp, false, CC;
    CompAccumulators, "8-139", CcOp, false, ZN_AC0_CC;
    CompRegisters, "8-140", CcOp, false, ZN_AC0_CC;
    // Event management (pp. 8-142 to 8-144)
    IMaskMv, "8-142", InterruptMask, false, NONE;
    Mode, "8-143", Event, false, NONE;
    Raise, "8-144", Event, false, NONE;
    // Stack (pp. 8-145 to 8-154)
    Linkage, "8-146", Linkage, false, NONE;
    Pop, "8-148", PushPop, false, NONE;
    Push, "8-150", PushPop, false, NONE;
    PushPopMul16, "8-151", PushPopMulti, false, NONE;
    // Synchronization (pp. 8-155 to 8-162)
    CacheCtrl, "8-155", Cache, false, NONE;
    Sync, "8-157", Sync, false, NONE;
    SyncExcl, "8-160", Exclusive, false, NONE;
    Nop, "8-160", Nop, false, NONE;
    Nop32, "8-161", Nop, true, NONE;
    TestSet, "8-162", TestSet, false, CC;
    // Load immediate (pp. 8-163 to 8-168)
    LdImmToAx, "8-164", AluAcc, true, NONE;
    LdImmToAxW, "8-164", LoadImm, false, NONE;
    LdImmToAxX, "8-165", LoadImm, false, NONE;
    LdImmToDregHL, "8-166", LoadImm, false, NONE;
    LdImmToReg, "8-167", LoadImm, false, NONE;
    LdImmToAxDual, "8-168", AluAcc, true, NONE;
    // Loads (pp. 8-169 to 8-184)
    LdM08bitToDreg, "8-169", Load, false, NONE;
    LdM16bitToDreg, "8-170", Load, false, NONE;
    LdM16bitToDregH, "8-173", Load, false, NONE;
    LdM16bitToDregL, "8-175", Load, false, NONE;
    LdM32bitToDreg, "8-177", Load, false, NONE;
    LdM32bitToPreg, "8-180", Load, false, NONE;
    LdX08bitToDreg, "8-182", Exclusive, false, NONE;
    LdX16bitToDreg, "8-183", Exclusive, false, NONE;
    LdX16bitToDregH, "8-183", Exclusive, false, NONE;
    LdX16bitToDregL, "8-184", Exclusive, false, NONE;
    LdX32bitToDreg, "8-184", Exclusive, false, NONE;
    // Pack (pp. 8-185 to 8-189)
    BytePack, "8-185", Video, true, NONE;
    ByteUnPack, "8-186", Video, true, NONE;
    Pack16Vec, "8-189", Shift, true, NONE;
    // Stores (pp. 8-190 to 8-203)
    StDregHToM16bit, "8-190", Store, false, NONE;
    StDregLToM16bit, "8-192", Store, false, NONE;
    StDregToM08bit, "8-194", Store, false, NONE;
    StDregToM32bit, "8-195", Store, false, NONE;
    StPregToM32bit, "8-198", Store, false, NONE;
    StDregHToX16bit, "8-201", Exclusive, false, CC;
    StDregLToX16bit, "8-202", Exclusive, false, CC;
    StDregToX08bit, "8-203", Exclusive, false, CC;
    StDregToX32bit, "8-203", Exclusive, false, CC;
    // Specialized compute (pp. 8-204 to 8-242)
    ShiftExpAdj32, "8-205", Shift, true, NONE;
    AddSubRnd12, "8-207", Alu, true, ZN_V_VS;
    AddSubRnd20, "8-208", Alu, true, ZN_V;
    Divide, "8-210", Divide, false, AQ;
    Bxor, "8-213", Shift, false, CC;
    BxorShiftNf, "8-219", Shift, true, NONE;
    BxorNf, "8-220", Shift, true, CC;
    AddClip, "8-221", Video, true, NONE;
    AddSub4x8, "8-223", Video, true, NONE;
    DisAlignExcept, "8-225", Video, true, NONE;
    ShiftAlign, "8-226", Shift, true, NONE;
    Avg4x8Vec, "8-227", Video, true, NONE;
    Avg8Vec, "8-230", Video, true, NONE;
    AddAccHalf, "8-233", Video, true, NONE;
    Sad8Vec, "8-234", Video, true, NONE;
    AddOnSign, "8-236", Alu, true, NONE;
    ShiftDualVitMax, "8-238", Shift, false, NONE;
    ShiftVitMax, "8-239", Shift, true, NONE;
}
