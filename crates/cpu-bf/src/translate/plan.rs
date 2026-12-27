//! Instruction analysis: turns a decoded [`Slot`] into a [`Plan`] the emitter compiles, or
//! [`Plan::Slow`] for an operation that runs through the interpreter's `exec_insn`. Every
//! operand is resolved here (register location, half, immediate, addressing form), so that the
//! emitter never has to give up once it has started producing IR.
//!
//! The semantics compiled mirror `interp::exec` instruction by instruction (the PRM pages are
//! named there); anything with a subtle case the emitter does not reproduce is `Slow`.

use std::mem::offset_of;

use cpu_api::Regs;

use crate::decode::{Flow, Insn, MacKind, Op, Operand, Reg, ResSet, Slot, Syntax, Target, F};
use crate::interp::exec::{addr_form, astat_bit, Addr};

/// A 32-bit register location in [`Regs`], or an accumulator part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Loc {
    /// Byte offset of a `u32` field.
    Off(u32),
    /// `A0.W` / `A1.W`.
    AccW(u8),
    /// `A0.X` / `A1.X`.
    AccX(u8),
}

/// A resolved operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Opnd {
    Reg(Loc),
    Lo(Loc),
    Hi(Loc),
    Byte(Loc),
    Imm(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AluOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShiftKind {
    /// Logical left.
    Lsl,
    /// Logical right.
    Lsr,
    /// Arithmetic right.
    Asr,
    /// Arithmetic left (sets V when a bit unlike the sign is lost; saturates with `sat`).
    Asl { sat: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CmpKind {
    Eq,
    Lt,
    Le,
    LtU,
    LeU,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitKind {
    Set,
    Clr,
    Tgl,
}

/// The pointer update of a post-modify access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Post {
    /// Plain pointer: `ptr += delta`.
    Plain(Loc, i32),
    /// Plain pointer: `ptr += Mreg`.
    PlainReg(Loc, Loc),
    /// DAG index register `n`: circular modify by a constant.
    Dag(usize, i32),
    /// DAG index register `n`: circular modify by `Mreg`.
    DagReg(usize, Loc),
}

/// The address of a load or store and its pointer update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddrPlan {
    /// `[reg]`, `[abs]`.
    Plain(Opnd),
    /// `[reg++]`, `[reg--]`, `[reg ++ m]`: the address is the pointer before the update.
    Post(Loc, Post),
    /// `[reg + imm]`, `[reg + reg]`.
    Offset(Opnd, Opnd),
    /// `[fp - imm]`.
    FpMinus(u32),
    /// `[--sp]`.
    Push,
    /// `[sp++]`.
    Pop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tgt {
    Static(u32),
    Reg(Loc),
    PcPlusReg(Loc),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Count {
    Keep,
    Imm(u32),
    Reg(Loc, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Plan {
    Nop,
    Mov {
        dst: Opnd,
        src: Opnd,
    },
    MovCond {
        dst: Opnd,
        src: Opnd,
        when: bool,
    },
    Alu32 {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        op: AluOp,
        sat: bool,
    },
    Not32 {
        dst: Opnd,
        a: Opnd,
    },
    Neg32 {
        dst: Opnd,
        a: Opnd,
        sat: bool,
    },
    MinMax32 {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        max: bool,
    },
    /// `Dreg = MAX/MIN (Dreg, Dreg) (V)` (Max16Vec/Min16Vec, PRM p. 8-30, 8-31): signed per
    /// half; AZ/AN from either half, V cleared (`Interp::exec_insn`).
    MinMax16V {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        max: bool,
    },
    /// `Dreg = Dreg + Dreg + AC0` / `Dreg = Dreg - Dreg + AC0 - 1` (AddSubAC0, PRM p. 8-10):
    /// AZ/AN of the (saturated) result, AC0 and V of the wrapped sum, as the interpreter.
    AddAc0 {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        sub: bool,
        sat: bool,
    },
    /// `Dreg = ABS Dreg` (Abs32, PRM p. 8-38): saturates 0x80000000; AN cleared, V on it.
    Abs32 {
        dst: Opnd,
        a: Opnd,
    },
    /// `A0 = Dreg` / `A1 = Dreg` (MvDregToAx, PRM p. 8-63): sign-extended to the 40 bits, or
    /// zero-extended with (Z); no flags.
    AccSet {
        acc: u8,
        src: Opnd,
        signed: bool,
    },
    /// `Dreg = ABS Dreg (V)` (Abs2x16, PRM p. 8-36): each half on its own, 0x8000 saturated; AZ
    /// on either half, AN cleared, V on either saturation.
    Abs16V {
        dst: Opnd,
        a: Opnd,
    },
    /// `Dreg = -Dreg (V)` (Neg16Vec, PRM p. 8-42): each half on its own, 0x8000 saturated; AZ/AN
    /// on either half, AC0 a low half of 0, V on either saturation.
    Neg16V {
        dst: Opnd,
        a: Opnd,
    },
    /// `Dreg = Dreg + Dreg, Dreg = Dreg - Dreg` with (S) (AddSub32Dual, PRM p. 8-9): the sum to
    /// `sum`, the difference to `diff`; AZ/AN and V on either, AC0 the sum's carry.
    AddSub32Dual {
        sum: Opnd,
        diff: Opnd,
        a: Opnd,
        b: Opnd,
        sat: bool,
    },
    /// `Dreg = ROT Dreg BY Dreg_lo / imm6` (ShiftRot32, PRM p. 8-102): a 33-bit rotate through
    /// CC; `n` is the immediate (sign-extended) or the register whose low six bits, signed, give
    /// the count, as `Interp::shift_amount`.
    Rot32 {
        dst: Opnd,
        a: Opnd,
        n: Opnd,
    },
    /// `Dreg = EXTRACT (Dreg, Dreg_lo) (Z/X)` (ShiftExtract, PRM p. 8-26): `shift::extract`;
    /// AZ/AN of the result, AC0 and V cleared.
    Extract {
        dst: Opnd,
        a: Opnd,
        pat: Opnd,
        signed: bool,
    },
    /// A Dsp32Mac or Dsp32Mult slot other than the pure `Plan::Mult32`: the 16-bit MAC and
    /// multiply rows (Mac16 pp. 8-52 to 8-83, Mult16 p. 8-83, ParaMult16AndMult16 p. 8-93), the
    /// 32 x 32 rows (Mac32 p. 8-72, Mac32WithMv p. 8-74, the pair move p. 8-289, the 64-bit pair
    /// product Mult32 p. 8-85) and the complex multiply (p. 8-288). `word` is the 32-bit
    /// instruction and `kind` its `MacKind` (`mac_code`), run on the register file by `h_mac`
    /// through the interpreter's own `apply_mac`.
    Mac {
        word: u32,
        kind: u8,
    },
    /// `A0 = 0` / `A1 = 0` (LdImmToAx, PRM p. 8-164): the whole 40-bit accumulator; `n` 2 is
    /// `A1 = A0 = 0` (LdImmToAxDual), both.
    AccZero {
        n: u8,
    },
    /// `Dreg = CYCLES` / `Dreg = CYCLES2` (MvRegToReg, PRM p. 8-64): the counter as the slow
    /// path sees it, CYCLES after the instruction has been counted (`Emitter::cyc_at`).
    RdCycles {
        dst: Opnd,
        hi: bool,
    },
    Add16 {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        sub: bool,
        sat: bool,
    },
    /// Zero- or sign-extend a half or byte.
    Ext {
        dst: Opnd,
        src: Opnd,
        bits: u32,
        signed: bool,
    },
    BitMod {
        dst: Opnd,
        a: Opnd,
        bit: Opnd,
        kind: BitKind,
    },
    BitTst {
        a: Opnd,
        bit: Opnd,
        neg: bool,
    },
    /// `dst = (a + b) << shift` without flags (pointer arithmetic).
    PtrAdd {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        shift: u8,
    },
    /// `dst = a + (b << shift)`.
    PtrAddShifted {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        shift: u8,
    },
    PtrSub {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
    },
    PtrShift {
        dst: Opnd,
        a: Opnd,
        left: bool,
        n: u8,
    },
    /// DAG index modify (`I += M`, `I -= M`, `I += 2`...).
    DagMod {
        n: usize,
        post: Post,
    },
    /// `Dreg = Dreg * Dreg` in the MAC syntax without the pair or an accumulator (PRM
    /// p. 8-288, `exec_mac`'s Mult32 with MM set and P clear), through `h_mult32`.
    Mult32 {
        dst: u8,
        a: u8,
        b: u8,
        mmod: u8,
    },
    Mul {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
    },
    /// `Dreg_lo_hi = PACK (Dreg_lo_hi, Dreg_lo_hi)` (Pack16Vec, PRM p. 8-189): `a` to the high
    /// half, `b` to the low half; no flags (`shift::pack`).
    Pack {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
    },
    /// `Dreg_lo_hi = Dreg_lo_hi << imm` / `>> imm` (LShift16 by an immediate, PRM p. 8-115):
    /// `n` signed, left when positive; `shift::lshift16` gives 0 at a magnitude of 16 or more.
    /// AZ/AN of the 16-bit result, V cleared (VS kept), AC0 untouched (`exec_shift16`).
    LShift16Imm {
        dst: Opnd,
        a: Opnd,
        n: i32,
    },
    /// `Dreg_lo_hi = Dreg_lo_hi >>> imm` / `<<< imm` / `<< imm (S)` (AShift16 by an
    /// immediate, PRM p. 8-105): `shift::ashift16` with `n` signed, left when positive, and
    /// `sat` the (S) option; AZ/AN of the 16-bit result, V the overflow (VS sticky)
    /// (`exec_shift16`).
    AShift16Imm {
        dst: Opnd,
        a: Opnd,
        n: i32,
        sat: bool,
    },
    /// `Dreg = Dreg >>> / << imm (V)` with (S) (AShift16Vec by an immediate, PRM p. 8-108):
    /// `shift::ashift16` of each half by `n`, -15 to 15, left when positive; AZ/AN and V on
    /// either half, AC0 untouched.
    AShift16VImm {
        dst: Opnd,
        a: Opnd,
        n: i32,
        sat: bool,
    },
    /// `Dreg_lo_hi = ASHIFT Dreg_lo_hi BY Dreg_lo` with (S) (AShift16 by a register, PRM
    /// p. 8-105): `shift::ashift16` by `shift::magnitude6` of `n`, -32 to 31, left when
    /// positive; the flags as [`Plan::AShift16Imm`]'s.
    AShift16By {
        dst: Opnd,
        a: Opnd,
        n: Opnd,
        sat: bool,
    },
    /// `Dreg = Dreg +|+ Dreg` and the other three operator pairs, with (S), (CO) or (SCO)
    /// (AddSubVec16's dual form, PRM p. 8-5): each half added or subtracted on its own,
    /// saturated under (S), the halves crossed under (CO); AZ/AN of either half, AC0 the low
    /// half's carry, AC1 the high half's, V either overflow (`exec_vec16`).
    AddSubVec16 {
        dst: Opnd,
        a: Opnd,
        b: Opnd,
        sub_hi: bool,
        sub_lo: bool,
        sat: bool,
        cross: bool,
    },
    /// Shift by an immediate magnitude `n` (0 to 31) in the direction `kind` names.
    ShiftImm {
        dst: Opnd,
        a: Opnd,
        n: i32,
        kind: ShiftKind,
    },
    /// Two-operand shift by a register (the whole register; 32 and above give 0, p. 2-35).
    ShiftReg {
        dst: Opnd,
        m: Opnd,
        kind: ShiftKind,
    },
    Cmp {
        a: Opnd,
        b: Opnd,
        kind: CmpKind,
        flags: bool,
    },
    CcToReg {
        dst: Opnd,
        neg: bool,
    },
    CcFromReg {
        src: Opnd,
    },
    CcNot,
    /// `CC = flag`, `CC |= flag`, `CC &= flag`, `CC ^= flag` (PRM p. 8-121, MvToCCStat):
    /// `bit` the ASTAT bit position, `op` 0 to 3 in that order.
    CcStat {
        bit: u8,
        op: u8,
    },
    Load {
        dst: Opnd,
        addr: AddrPlan,
        width: u32,
        signed: bool,
    },
    Store {
        src: Opnd,
        addr: AddrPlan,
        width: u32,
    },
    Push {
        src: Opnd,
    },
    Pop {
        dst: Opnd,
    },
    /// `[--SP] = (R7:d, P5:p)`: one push per register in the interpreter's order (D before P,
    /// lowest first, PRM p. 8-151); `d` 8 and `p` 6 name no register of that kind.
    PushMulti {
        d: u8,
        p: u8,
    },
    /// `(R7:d, P5:p) = [SP++]`: one pop per register, P before D, highest first (p. 8-151).
    PopMulti {
        d: u8,
        p: u8,
    },
    /// `[--SP] = ASTAT` / `[--SP] = RETI` (Push, PRM p. 8-150): the word as `Interp::val` reads
    /// it; pushing RETI first clears IPEND[4] (nesting enabled, PRM p. 4-36), as `exec_slot`
    /// does before the access. RETI is planned in supervisor mode only.
    PushSys {
        r: SysReg,
    },
    /// `ASTAT = [SP++]` / `RETI = [SP++]` (Pop, PRM p. 8-148): the whole word; popping RETI first
    /// sets IPEND[4] (nesting disabled, p. 4-36). RETI is planned in supervisor mode only.
    PopSys {
        r: SysReg,
    },
    /// `RTI` (Return, PRM p. 8-129), supervisor mode only: `h_sys` clears the level `cec::rti`
    /// names and IPEND[4] and reports the `rti` model line; the block leaves for the dispatcher
    /// at the RETI it read.
    Rti,
    /// `RAISE n` (Raise, PRM p. 8-144), supervisor mode only: `h_sys` reports the `raise n` line
    /// and latches ILAT[n] for the levels RAISE reaches (1, 2, 5 to 15). `EXCPT` stays `Slow`.
    Raise {
        n: u8,
    },
    /// `IDLE` (Sync, PRM p. 8-157), supervisor mode only: the block leaves with `EXIT_IDLE` after
    /// it (in the flat-memory mode it completes as a no-op, as the slow path's `ST_OK`).
    Idle,
    /// `AQ = CC`, `AQ |= CC`, `AQ &= CC`, `AQ ^= CC` (CCToStat16, PRM p. 8-135): `op` 0 to 3 in
    /// that order; AQ is a lazy flag (`emit::F_AQ`).
    AqFromCc {
        op: u8,
    },
    /// `Dreg = ASHIFT Dreg BY Dreg_lo` (with `(S)`) / `LSHIFT ... BY` (AShift32/LShift by a
    /// register, PRM pp. 8-110, 8-119): the count is `shift::magnitude6` of the operand's low
    /// half, -32 to 31, left when positive; `shift::ashift32` / `lshift32`. AZ/AN of the
    /// result, V of the arithmetic shift's overflow (VS sticky), cleared for the logical one;
    /// AC0 untouched (`exec_shift32`).
    ShiftBy {
        dst: Opnd,
        a: Opnd,
        n: Opnd,
        arith: bool,
        sat: bool,
    },
    /// `Dreg_lo = SIGNBITS Dreg` / `SIGNBITS Dreg_lo_hi` (Shift_SignBits32, PRM p. 8-16):
    /// `shift::signbits32` or `signbits16` of the half; no flags.
    SignBits {
        dst: Opnd,
        a: Opnd,
        half: bool,
    },
    /// `A0 = A1` / `A1 = A0` (MvAxToAx, PRM p. 8-57): the whole 40-bit accumulator, no flags
    /// (`exec_slot`).
    AccMov {
        dst: u8,
        src: u8,
    },
    /// `A0 = A0 << imm6` / `>>`, and of A1 (LShiftA by an immediate, PRM p. 8-121): the 40-bit
    /// image, `n` positive to the left. AZ/AN of the result, the accumulator's AV cleared (AVS
    /// kept); AC0 and V untouched (`exec_slot`).
    AccShift {
        acc: u8,
        n: i8,
    },
    /// `A0 += A1` (AddSubAcc, PRM p. 8-12): saturated to 40 bits. AZ/AN of the result, AC0 the
    /// carry out of bit 39, AV0 the overflow (AV0S sticky); V untouched (`exec_slot`).
    AccAdd,
    /// `CLI Dreg` (`dst = IMASK; IMASK = 0`, p. 8-142), planned in supervisor mode only.
    Cli {
        dst: Opnd,
    },
    /// `STI Dreg` (`IMASK = src`, p. 8-144), planned in supervisor mode only.
    Sti {
        src: Opnd,
    },
    Link {
        frame: u32,
    },
    Unlink,
    /// `ptr += 32` of the post-increment cache-control forms (`None`: no update).
    Cache {
        ptr: Option<Loc>,
    },
    Lsetup {
        unit: usize,
        top: u32,
        bottom: u32,
        count: Count,
        /// `LSETUPZ` and `LSETUPLEZ`: when the loop is skipped, and to where.
        skip: Option<Skip>,
    },
    BrCc {
        target: u32,
        when: bool,
    },
    Jump {
        target: Tgt,
    },
    Call {
        target: Tgt,
    },
    Rts,
    Slow,
}

/// The skip of an `LSETUPZ` or `LSETUPLEZ` (p. 8-132): a count of 0, or with `le` a signed count
/// of 0 or less, goes on after the loop's bottom instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Skip {
    pub le: bool,
    /// The address after the bottom instruction. Its length is in the code there, not in the
    /// `LSETUPZ`: [`plan`] gives the bottom itself and `block::discover` adds the length.
    pub to: u32,
}

/// The registers [`Plan::PushSys`] and [`Plan::PopSys`] move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SysReg {
    Astat,
    Reti,
}

/// The `Regs` offset of a whole 32-bit register, or `None` for the ones the compiled path does
/// not touch (ASTAT bits, CYCLES, the supervisor registers, EMUDAT, IMASK).
pub fn loc(r: Reg) -> Option<Loc> {
    use Reg::*;
    let n = r.num();
    let o = |base: usize, k: u32| Some(Loc::Off((base as u32) + 4 * k));
    match r {
        R0 | R1 | R2 | R3 | R4 | R5 | R6 | R7 => o(offset_of!(Regs, r), n),
        P0 | P1 | P2 | P3 | P4 | P5 => o(offset_of!(Regs, p), n),
        Sp => o(offset_of!(Regs, sp), 0),
        Fp => o(offset_of!(Regs, fp), 0),
        Usp => o(offset_of!(Regs, usp), 0),
        I0 | I1 | I2 | I3 => o(offset_of!(Regs, i), n),
        M0 | M1 | M2 | M3 => o(offset_of!(Regs, m), n),
        B0 | B1 | B2 | B3 => o(offset_of!(Regs, b), n),
        L0 | L1 | L2 | L3 => o(offset_of!(Regs, l), n),
        Rets => o(offset_of!(Regs, rets), 0),
        Lc0 => o(offset_of!(Regs, lc), 0),
        Lc1 => o(offset_of!(Regs, lc), 1),
        Lt0 => o(offset_of!(Regs, lt), 0),
        Lt1 => o(offset_of!(Regs, lt), 1),
        Lb0 => o(offset_of!(Regs, lb), 0),
        Lb1 => o(offset_of!(Regs, lb), 1),
        A0w => Some(Loc::AccW(0)),
        A1w => Some(Loc::AccW(1)),
        A0x => Some(Loc::AccX(0)),
        A1x => Some(Loc::AccX(1)),
        _ => None,
    }
}

/// Resolve an operand; `pc` for PC-relative ones.
fn opnd(o: Option<Operand>, pc: u32) -> Option<Opnd> {
    Some(match o? {
        Operand::Reg(r) => Opnd::Reg(loc(r)?),
        Operand::Lo(r) => Opnd::Lo(loc(r)?),
        Operand::Hi(r) => Opnd::Hi(loc(r)?),
        Operand::Byte(r) => Opnd::Byte(loc(r)?),
        Operand::Imm(v) => Opnd::Imm(v as u32),
        Operand::Abs(a) => Opnd::Imm(a),
        Operand::PcRel(off) => Opnd::Imm(pc.wrapping_add(off as u32)),
        _ => return None,
    })
}

fn ireg_index(o: Option<Operand>) -> Option<usize> {
    match o? {
        Operand::Reg(r) if r.is_ireg() => Some(r.num() as usize),
        _ => None,
    }
}

fn is_dreg(o: Option<Operand>) -> bool {
    matches!(o, Some(Operand::Reg(r)) if r.is_dreg())
}

/// The template of a slot, or `None` for the MAC grammar.
fn template(s: &Slot) -> Option<&'static str> {
    match s.syntax {
        Syntax::Template(t) => Some(t),
        Syntax::Mac(_) => None,
    }
}

fn opt(s: &Slot, t: &str, needle: &str) -> bool {
    t.contains(needle)
        || s.operands()
            .any(|x| matches!(x, Operand::Text(x) if x.contains(needle)))
}

fn target(t: Target, pc: u32) -> Option<Tgt> {
    Some(match t {
        Target::PcRel(off) => Tgt::Static(pc.wrapping_add(off as u32)),
        Target::Abs(a) => Tgt::Static(a),
        Target::Reg(r) => Tgt::Reg(loc(r)?),
        Target::PcPlusReg(r) => Tgt::PcPlusReg(loc(r)?),
    })
}

/// Addressing form of a load/store row with access width `width`.
fn addr_plan(s: &Slot, t: &str, pc: u32, width: u32) -> Option<AddrPlan> {
    let o = |n: usize| s.operands[n];
    let post = |k: usize, delta: Option<i32>, m: usize| -> Option<AddrPlan> {
        let ptr = match opnd(o(k), pc)? {
            Opnd::Reg(l) => l,
            _ => return None,
        };
        let p = match (ireg_index(o(k)), delta) {
            (Some(n), Some(d)) => Post::Dag(n, d),
            (Some(n), None) => match opnd(o(m), pc)? {
                Opnd::Reg(ml) => Post::DagReg(n, ml),
                _ => return None,
            },
            (None, Some(d)) => Post::Plain(ptr, d),
            (None, None) => match opnd(o(m), pc)? {
                Opnd::Reg(ml) => Post::PlainReg(ptr, ml),
                _ => return None,
            },
        };
        Some(AddrPlan::Post(ptr, p))
    };
    Some(match addr_form(t)? {
        Addr::Plain(k) => AddrPlan::Plain(opnd(o(k), pc)?),
        Addr::Post(k, inc) => post(k, Some(if inc { width as i32 } else { -(width as i32) }), 0)?,
        Addr::PostReg(k, m) => post(k, None, m)?,
        Addr::Offset(k, m) => AddrPlan::Offset(opnd(o(k), pc)?, opnd(o(m), pc)?),
        Addr::FpMinus(m) => match opnd(o(m), pc)? {
            Opnd::Imm(v) => AddrPlan::FpMinus(v),
            _ => return None,
        },
        Addr::Push => AddrPlan::Push,
        Addr::Pop => AddrPlan::Pop,
    })
}

/// Whether the dispatcher must re-run its event and mode checks after this operation: it may
/// change IPEND, ILAT, IMASK, SYSCFG, the loop bottoms or RETI's nesting state.
pub fn event_sensitive(s: &Slot) -> bool {
    use Reg::*;
    let sensitive_write = [Syscfg, Imask, Reti, Lb0, Lb1]
        .iter()
        .any(|r| s.writes.contains(*r));
    matches!(s.flow, Flow::Event)
        || matches!(s.flow, Flow::Return(r) if r != Reg::Rets)
        || matches!(s.op, Op::IMaskMv | Op::Raise | Op::Sync | Op::Mode)
        || sensitive_write
        || s.reads.contains(Reti)
}

/// Whether a planned single-slot instruction needs the dispatcher's visit after it
/// (`Decoded::event`): [`event_sensitive`] but for two plans after which
/// that visit would only re-enter translated code at the next instruction.
/// - `LSETUP` (`Plan::Lsetup`): it writes LT, LB and LC; what the visit does with a new LB is
///   register it as a known bottom, and an `LSETUP`'s bottom is static and registered when its
///   block is discovered (`block::discover`'s `new_bottoms`), before the block can run, so the
///   visit's registration finds it known and does nothing. The loop logic reads LT, LB and LC
///   at run time. It stays a terminator (a stop point of the turn-end rule).
/// - `CSYNC` and `SSYNC` in supervisor mode (`Plan::Nop` for `Op::Sync`): no effect at all
///   (`exec_slot`); the row is event-sensitive for `IDLE`, which shares it.
pub fn event_exit(s: &Slot, p: &Plan) -> bool {
    match p {
        Plan::Lsetup { .. } => false,
        Plan::Nop if s.op == Op::Sync => false,
        _ => event_sensitive(s),
    }
}

/// Whether a block ends after this operation.
pub fn terminates(s: &Slot) -> bool {
    !matches!(s.flow, Flow::Seq) || event_sensitive(s)
}

/// Plan one slot of a block translated for supervisor mode (`sup`) or user mode.
/// A multi-issue bundle (PRM "Issuing Parallel Instructions", p. 8-351) the emitter compiles:
/// slot 0 a plain data operation, slots 1 and 2 loads, stores, DAG modifies or NOPs, and no
/// two slots writing the same resource. The emitter runs the slots in the interpreter's order
/// (`exec_insn`) with every read seeing the registers as they were before the bundle. Two slots
/// may write the two halves of one D register (`R0.H = R0.L + R5.L || R0.L = W[P1++]`): each
/// leaves the other's half alone. With any other overlap the interpreter's order would matter, so
/// those stay `Slow`.
pub fn plan_bundle(insn: &Insn, pc: u32, sup: bool) -> Option<(Plan, [Plan; 2])> {
    let slots = insn.slots();
    if slots.len() < 2 || slots.len() > 3 {
        return None;
    }
    for (k, a) in slots.iter().enumerate() {
        if slots[k + 1..].iter().any(|b| {
            let both = a.writes.0 & b.writes.0;
            both != 0 && !other_halves(a, b, both)
        }) {
            return None;
        }
    }
    let p0 = plan(&slots[0], pc, sup);
    let dsp = matches!(
        p0,
        Plan::Nop
            | Plan::Mov { .. }
            | Plan::Alu32 { .. }
            | Plan::Not32 { .. }
            | Plan::Neg32 { .. }
            | Plan::MinMax32 { .. }
            | Plan::MinMax16V { .. }
            | Plan::AddAc0 { .. }
            | Plan::Abs32 { .. }
            | Plan::Abs16V { .. }
            | Plan::Neg16V { .. }
            | Plan::AddSub32Dual { .. }
            | Plan::AccZero { .. }
            | Plan::Rot32 { .. }
            | Plan::Extract { .. }
            | Plan::Mac { .. }
            | Plan::Add16 { .. }
            | Plan::Ext { .. }
            | Plan::Mul { .. }
            | Plan::Mult32 { .. }
            | Plan::ShiftImm { .. }
            | Plan::ShiftReg { .. }
            | Plan::Pack { .. }
            | Plan::LShift16Imm { .. }
            | Plan::AShift16Imm { .. }
            | Plan::AShift16By { .. }
            | Plan::AShift16VImm { .. }
            | Plan::AccSet { .. }
            | Plan::AddSubVec16 { .. }
            | Plan::ShiftBy { .. }
            | Plan::SignBits { .. }
            | Plan::AccMov { .. }
    );
    if !dsp {
        return None;
    }
    let mut par = [Plan::Nop; 2];
    for (k, s) in slots[1..].iter().enumerate() {
        par[k] = plan(s, pc, sup);
        if !matches!(
            par[k],
            Plan::Nop | Plan::Load { .. } | Plan::Store { .. } | Plan::DagMod { .. }
        ) {
            return None;
        }
    }
    Some((p0, par))
}

/// Whether the registers `both` that slots `a` and `b` write are one D register, of which each
/// writes another half.
fn other_halves(a: &Slot, b: &Slot, both: u128) -> bool {
    let (Some((ra, ha)), Some((rb, hb))) = (half_write(a), half_write(b)) else {
        return false;
    };
    ra == rb && ha != hb && both == ResSet::of(ra).0
}

/// The one register half a slot writes as its result, and whether it is the high one.
fn half_write(s: &Slot) -> Option<(Reg, bool)> {
    if let Syntax::Mac(m) = s.syntax {
        let w = m.word;
        let (p, w1, w0) = ((w >> 19) & 1, (w >> 18) & 1, (w >> 13) & 1);
        let halves = matches!(m.kind, MacKind::Trad | MacKind::Mult16) && p == 0;
        return (halves && w1 != w0).then(|| (Reg::d((w >> 6) & 7), w1 == 1));
    }
    match s.operands[0]? {
        Operand::Lo(r) => Some((r, false)),
        Operand::Hi(r) => Some((r, true)),
        _ => None,
    }
}

/// The `kind` code of [`Plan::Mac`] (`h_mac` maps it back).
pub fn mac_code(k: MacKind) -> u8 {
    match k {
        MacKind::Mnop => 0,
        MacKind::Trad => 1,
        MacKind::Mult16 => 2,
        MacKind::Mult32 => 3,
        MacKind::Cmplx => 4,
    }
}

pub fn plan(s: &Slot, pc: u32, sup: bool) -> Plan {
    plan_inner(s, pc, sup).unwrap_or(Plan::Slow)
}

fn plan_inner(s: &Slot, pc: u32, sup: bool) -> Option<Plan> {
    // The 32-bit `MNOP` (a Dsp32Mac word with every field off, `MacKind::Mnop`): no effect.
    if s.op == Op::Nop32 {
        return Some(Plan::Nop);
    }
    if let Syntax::Mac(m) = s.syntax {
        // The field layout `exec_mac` decodes: MM bit 20, P bit 19, dst 6..9, src0 3..6, src1 0..3.
        let w = m.word;
        if m.kind == MacKind::Mult32 && (w >> 20) & 1 != 0 && (w >> 19) & 1 == 0 {
            return Some(Plan::Mult32 {
                dst: ((w >> 6) & 7) as u8,
                a: ((w >> 3) & 7) as u8,
                b: (w & 7) as u8,
                mmod: ((w >> 21) & 15) as u8,
            });
        }
        // Every other row (the 72-bit pair's MAC and moves, the 64-bit pair product, the
        // 16-bit and complex rows): `exec_mac`'s own code through `h_mac`.
        if m.kind != MacKind::Mnop {
            return Some(Plan::Mac {
                word: w,
                kind: mac_code(m.kind),
            });
        }
    }
    let t = template(s)?;
    if s.op == Op::MvToCCStat {
        let Some(Operand::Reg(r)) = s.operands[0] else {
            return None;
        };
        let m = astat_bit(r);
        if m == 0 {
            return None;
        }
        let op = if t.contains("|=") {
            1
        } else if t.contains("&=") {
            2
        } else if t.contains("^=") {
            3
        } else {
            0
        };
        return Some(Plan::CcStat {
            bit: m.trailing_zeros() as u8,
            op,
        });
    }
    let o = |n: usize| s.operands[n];
    let v = |n: usize| opnd(o(n), pc);
    let sat = opt(s, t, "(s") || opt(s, t, "(sco");
    Some(match s.op {
        Op::Nop | Op::Nop32 | Op::DisAlignExcept => Plan::Nop,
        Op::MvRegToReg
            if matches!(
                o(1),
                Some(Operand::Reg(Reg::Cycles)) | Some(Operand::Reg(Reg::Cycles2))
            ) =>
        {
            Plan::RdCycles {
                dst: v(0)?,
                hi: o(1) == Some(Operand::Reg(Reg::Cycles2)),
            }
        }
        Op::LdImmToAx => Plan::AccZero {
            n: match o(0)? {
                Operand::Acc(n) if n < 2 => n,
                _ => return None,
            },
        },
        Op::LdImmToAxDual => Plan::AccZero { n: 2 },
        // The dual form only (`exec_vec16`); the quad form (`HasQuad`) stays slow.
        Op::AddSubVec16 if !s.has(F::HasQuad) => {
            let Some(Operand::Text(ops)) = o(2) else {
                return None;
            };
            let opts = match o(4) {
                Some(Operand::Text(x)) => x,
                None => "",
                _ => return None,
            };
            let ops = ops.as_bytes();
            if ops.len() != 3 || !is_dreg(o(0)) || !is_dreg(o(1)) || !is_dreg(o(3)) {
                return None;
            }
            Plan::AddSubVec16 {
                dst: v(0)?,
                a: v(1)?,
                b: v(3)?,
                sub_hi: ops[0] == b'-',
                sub_lo: ops[2] == b'-',
                sat: opts.contains("(s") || opts.contains("sco"),
                cross: opts.contains("co"),
            }
        }
        Op::Max16Vec | Op::Min16Vec => Plan::MinMax16V {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            max: s.op == Op::Max16Vec,
        },
        Op::AddSubAC0 => Plan::AddAc0 {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            // The interpreter's `HasPlus2`: the subtract form's template has " + ac0" too.
            sub: !t.contains("+ {2}"),
            sat,
        },
        Op::Abs32 => Plan::Abs32 {
            dst: v(0)?,
            a: v(1)?,
        },
        Op::MvDregToAx => Plan::AccSet {
            acc: u8::from(matches!(o(0), Some(Operand::Acc(1)))),
            src: v(1)?,
            signed: !s.has(F::OptZ),
        },
        Op::AShift16Vec if !s.has(F::HasBy) => {
            // The operator text and the magnitude, as `Interp::shift_dir_amount` reads them.
            let (Some(Operand::Text(op)), Some(Operand::Imm(m))) = (o(2), o(3)) else {
                return None;
            };
            let n = if op.starts_with(">>") { -m } else { m } as i32;
            if !(-15..=15).contains(&n) {
                return None;
            }
            Plan::AShift16VImm {
                dst: v(0)?,
                a: v(1)?,
                n,
                sat: s.has(F::HasSat) || s.has(F::HasCommaS),
            }
        }
        Op::Abs2x16 => Plan::Abs16V {
            dst: v(0)?,
            a: v(1)?,
        },
        Op::Neg16Vec => Plan::Neg16V {
            dst: v(0)?,
            a: v(1)?,
        },
        Op::AddSub32Dual => Plan::AddSub32Dual {
            sum: v(0)?,
            a: v(1)?,
            b: v(2)?,
            diff: v(3)?,
            sat,
        },
        Op::ShiftRot32 => Plan::Rot32 {
            dst: v(0)?,
            a: v(1)?,
            n: v(2)?,
        },
        Op::ShiftExtract => Plan::Extract {
            dst: v(0)?,
            a: v(1)?,
            pat: v(2)?,
            signed: opt(s, t, "(x)"),
        },
        // `Dreg = SYSCFG` / `SYSCFG = Dreg` (MvRegToReg, PRM p. 8-64): a plain copy in
        // `exec_slot`; SYSCFG is a supervisor resource, and its write is event-sensitive (the
        // block leaves for the dispatcher, which takes the mode and CCEN from it again).
        Op::MvRegToReg
            if sup
                && (o(0) == Some(Operand::Reg(Reg::Syscfg))
                    || o(1) == Some(Operand::Reg(Reg::Syscfg))) =>
        {
            let sys = |n: usize| match o(n)? {
                Operand::Reg(Reg::Syscfg) => {
                    Some(Opnd::Reg(Loc::Off(offset_of!(Regs, syscfg) as u32)))
                }
                _ => opnd(o(n), pc),
            };
            Plan::Mov {
                dst: sys(0)?,
                src: sys(1)?,
            }
        }
        Op::MvRegToReg | Op::LdImmToReg | Op::LdImmToDregHL | Op::LdImmToAxW | Op::LdImmToAxX => {
            Plan::Mov {
                dst: v(0)?,
                src: v(1)?,
            }
        }
        Op::MvRegToRegCond => Plan::MovCond {
            dst: v(0)?,
            src: v(1)?,
            when: !t.starts_with("if !"),
        },
        Op::AddImm => Plan::Alu32 {
            dst: v(0)?,
            a: v(0)?,
            b: v(1)?,
            op: AluOp::Add,
            sat: false,
        },
        Op::AddSub32 => Plan::Alu32 {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            op: if t.contains(" + ") {
                AluOp::Add
            } else {
                AluOp::Sub
            },
            sat,
        },
        Op::Logic32 => Plan::Alu32 {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            op: if t.contains(" & ") {
                AluOp::And
            } else if t.contains(" | ") {
                AluOp::Or
            } else {
                AluOp::Xor
            },
            sat: false,
        },
        Op::Not32 => Plan::Not32 {
            dst: v(0)?,
            a: v(1)?,
        },
        Op::Neg32 => Plan::Neg32 {
            dst: v(0)?,
            a: v(1)?,
            sat,
        },
        Op::Max32 | Op::Min32 => Plan::MinMax32 {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            max: s.op == Op::Max32,
        },
        Op::AddSub16 => {
            let (a, b) = (v(1)?, v(2)?);
            if !matches!(a, Opnd::Lo(_) | Opnd::Hi(_)) || !matches!(b, Opnd::Lo(_) | Opnd::Hi(_)) {
                return None;
            }
            Plan::Add16 {
                dst: v(0)?,
                a,
                b,
                sub: !t.contains(" + "),
                sat,
            }
        }
        Op::MvDregLToDreg => Plan::Ext {
            dst: v(0)?,
            src: v(1)?,
            bits: 16,
            signed: opt(s, t, "(x)"),
        },
        Op::MvDregBToDreg => Plan::Ext {
            dst: v(0)?,
            src: v(1)?,
            bits: 8,
            signed: opt(s, t, "(x)"),
        },
        Op::ShiftBitMod => Plan::BitMod {
            dst: v(0)?,
            a: v(0)?,
            bit: v(1)?,
            kind: if t.starts_with("bitset") {
                BitKind::Set
            } else if t.starts_with("bitclr") {
                BitKind::Clr
            } else {
                BitKind::Tgl
            },
        },
        Op::ShiftBitTst => Plan::BitTst {
            a: v(0)?,
            bit: v(1)?,
            neg: t.contains('!'),
        },
        Op::MultInt => Plan::Mul {
            dst: v(0)?,
            a: v(0)?,
            b: v(1)?,
        },
        Op::DagAdd32 => {
            let brev = opt(s, t, "brev");
            if brev {
                return None;
            }
            if let Some(n) = ireg_index(o(0)) {
                // `I += M` with the M register; `I -= M` negates it, which the circular
                // modify helper takes as a signed step: left to the interpreter.
                if t.contains("-=") {
                    return None;
                }
                let m = match v(1)? {
                    Opnd::Reg(l) => l,
                    _ => return None,
                };
                return Some(Plan::DagMod {
                    n,
                    post: Post::DagReg(n, m),
                });
            }
            if t.contains("-=") {
                Plan::PtrSub {
                    dst: v(0)?,
                    a: v(0)?,
                    b: v(1)?,
                }
            } else if t.contains("= {1} + {2}") {
                Plan::PtrAdd {
                    dst: v(0)?,
                    a: v(1)?,
                    b: v(2)?,
                    shift: 0,
                }
            } else {
                Plan::PtrAdd {
                    dst: v(0)?,
                    a: v(0)?,
                    b: v(1)?,
                    shift: 0,
                }
            }
        }
        Op::DagAddImm => {
            if let Some(n) = ireg_index(o(0)) {
                let m: i32 = match t {
                    "{0} += 2" => 2,
                    "{0} -= 2" => -2,
                    "{0} += 4" => 4,
                    _ => -4,
                };
                Plan::DagMod {
                    n,
                    post: Post::Dag(n, m),
                }
            } else {
                Plan::PtrAdd {
                    dst: v(0)?,
                    a: v(0)?,
                    b: v(1)?,
                    shift: 0,
                }
            }
        }
        Op::DagAddSubShift => Plan::PtrAdd {
            dst: v(0)?,
            a: v(0)?,
            b: v(1)?,
            shift: if t.ends_with("<< 2") { 2 } else { 1 },
        },
        Op::PtrOp => Plan::PtrAddShifted {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
            shift: if t.ends_with("<< 2)") { 2 } else { 1 },
        },
        Op::LShiftPtr => {
            let (left, n) = match t {
                "{0} = {1} << 2" => (true, 2),
                "{0} = {1} << 1" => (true, 1),
                "{0} = {1} >> 2" => (false, 2),
                _ => (false, 1),
            };
            Plan::PtrShift {
                dst: v(0)?,
                a: v(1)?,
                left,
                n,
            }
        }
        Op::AShift32 | Op::LShift => plan_shift(s, t, pc)?,
        Op::Pack16Vec => Plan::Pack {
            dst: v(0)?,
            a: v(1)?,
            b: v(2)?,
        },
        // The immediate form only (`exec_shift16` through `shift_dir_amount`'s ShOp text and
        // magnitude); by a register (`HasBy`) stays slow.
        // The immediate form of the arithmetic shift, as the logical one below.
        Op::AShift16 if !s.has(F::HasBy) => {
            let (Some(Operand::Text(dir)), Some(Operand::Imm(m))) = (o(2), o(3)) else {
                return None;
            };
            let m = m as i32;
            Plan::AShift16Imm {
                dst: v(0)?,
                a: v(1)?,
                n: if dir.starts_with(">>") { -m } else { m },
                sat: s.has(F::HasSat) || s.has(F::HasCommaS),
            }
        }
        Op::AShift16 => {
            let n = v(2)?;
            if matches!(n, Opnd::Imm(_)) {
                return None;
            }
            Plan::AShift16By {
                dst: v(0)?,
                a: v(1)?,
                n,
                sat: s.has(F::HasSat) || s.has(F::HasCommaS),
            }
        }
        Op::LShift16 if !s.has(F::HasBy) => {
            let (Some(Operand::Text(dir)), Some(Operand::Imm(m))) = (o(2), o(3)) else {
                return None;
            };
            let m = m as i32;
            Plan::LShift16Imm {
                dst: v(0)?,
                a: v(1)?,
                n: if dir.starts_with(">>") { -m } else { m },
            }
        }
        Op::CCFlagP | Op::CompRegisters => {
            let unsigned = opt(s, t, "iu");
            let kind = if t.contains("==") {
                CmpKind::Eq
            } else if t.contains("<=") {
                if unsigned {
                    CmpKind::LeU
                } else {
                    CmpKind::Le
                }
            } else if unsigned {
                CmpKind::LtU
            } else {
                CmpKind::Lt
            };
            Plan::Cmp {
                a: v(0)?,
                b: v(1)?,
                kind,
                flags: s.op == Op::CompRegisters,
            }
        }
        Op::CCToDreg => Plan::CcToReg {
            dst: v(0)?,
            neg: t.contains('!'),
        },
        Op::MvToCC => {
            if t == "cc = !cc" {
                Plan::CcNot
            } else {
                Plan::CcFromReg { src: v(0)? }
            }
        }
        Op::LdM08bitToDreg
        | Op::LdM16bitToDreg
        | Op::LdM16bitToDregH
        | Op::LdM16bitToDregL
        | Op::LdM32bitToDreg
        | Op::LdM32bitToPreg => {
            let width = s.mem.map(|m| u32::from(m.width)).unwrap_or(4);
            Plan::Load {
                dst: v(0)?,
                addr: addr_plan(s, t, pc, width)?,
                width,
                signed: t.contains("(x"),
            }
        }
        Op::StDregHToM16bit
        | Op::StDregLToM16bit
        | Op::StDregToM08bit
        | Op::StDregToM32bit
        | Op::StPregToM32bit => {
            let width = s.mem.map(|m| u32::from(m.width)).unwrap_or(4);
            let n = s.operands().count();
            Plan::Store {
                src: v(n - 1)?,
                addr: addr_plan(s, t, pc, width)?,
                width,
            }
        }
        Op::Push => match o(0)? {
            Operand::Astat => Plan::PushSys { r: SysReg::Astat },
            Operand::Reg(Reg::Reti) if sup => Plan::PushSys { r: SysReg::Reti },
            _ => Plan::Push { src: v(0)? },
        },
        Op::Pop => match o(0)? {
            Operand::Astat => Plan::PopSys { r: SysReg::Astat },
            Operand::Reg(Reg::Reti) if sup => Plan::PopSys { r: SysReg::Reti },
            _ => Plan::Pop { dst: v(0)? },
        },
        Op::Return if sup && s.flow == Flow::Return(Reg::Reti) => Plan::Rti,
        Op::Raise if sup && !s.has(F::StartsExcpt) => match o(0)? {
            Operand::Imm(n) => Plan::Raise { n: (n & 0xf) as u8 },
            _ => return None,
        },
        // `exec_slot` does nothing for CSYNC and SSYNC in supervisor mode (in user mode they
        // may raise, by SYSCFG); they are event-sensitive only because IDLE shares the row.
        Op::Sync if sup && s.has(F::IsIdle) => Plan::Idle,
        Op::Sync if sup && !s.has(F::StartsStiIdle) => Plan::Nop,
        Op::CCToStat16 if o(0) == Some(Operand::Reg(Reg::Aq)) => Plan::AqFromCc {
            op: if s.has(F::HasOrEq) {
                1
            } else if s.has(F::HasAndEq) {
                2
            } else if s.has(F::HasXorEq) {
                3
            } else {
                0
            },
        },
        Op::ShiftSignBits32 => Plan::SignBits {
            dst: v(0)?,
            a: v(1)?,
            half: !matches!(o(1), Some(Operand::Reg(_))),
        },
        Op::MvAxToAx => {
            let acc = |n: usize| match o(n)? {
                Operand::Acc(k) if k < 2 => Some(k),
                _ => None,
            };
            Plan::AccMov {
                dst: acc(0)?,
                src: acc(1)?,
            }
        }
        Op::LShiftA if !s.has(F::HasBy) => {
            let (Some(Operand::Acc(acc)), Some(Operand::Text(dir)), Some(Operand::Imm(m))) =
                (o(0), o(1), o(2))
            else {
                return None;
            };
            let m = i8::try_from(m).ok().filter(|m| (0..40).contains(m))?;
            Plan::AccShift {
                acc: Some(acc).filter(|&a| a < 2)?,
                n: if dir.starts_with(">>") { -m } else { m },
            }
        }
        Op::AddSubAcc if s.has(F::HasPlusEq) && !s.has(F::OptW32) => Plan::AccAdd,
        Op::Linkage => {
            if t.starts_with("link") {
                match v(0)? {
                    Opnd::Imm(f) => Plan::Link { frame: f },
                    _ => return None,
                }
            } else {
                Plan::Unlink
            }
        }
        Op::CacheCtrl => Plan::Cache {
            ptr: if t.contains("++") {
                match v(0)? {
                    Opnd::Reg(l) => Some(l),
                    _ => return None,
                }
            } else {
                None
            },
        },
        Op::LoopSetup => {
            let Flow::LoopSetup { lc, top, bottom } = s.flow else {
                return None;
            };
            let top_addr = if top == 0 {
                pc.wrapping_add(4)
            } else {
                pc.wrapping_add(top as u32)
            };
            let count = match o(3) {
                Some(Operand::Reg(p)) => Count::Reg(loc(p)?, t.contains(">> 1")),
                Some(Operand::Imm(v)) => Count::Imm(v as u32),
                _ => Count::Keep,
            };
            let bottom = pc.wrapping_add(bottom as u32);
            let le = s.has(F::StartsLsetuplez);
            Plan::Lsetup {
                unit: usize::from(lc),
                top: top_addr,
                bottom,
                count,
                skip: (le || s.has(F::StartsLsetupz)).then_some(Skip { le, to: bottom }),
            }
        }
        Op::BrCC => {
            let Flow::CondJump {
                target: Target::PcRel(off),
                when_cc,
                ..
            } = s.flow
            else {
                return None;
            };
            Plan::BrCc {
                target: pc.wrapping_add(off as u32),
                when: when_cc,
            }
        }
        Op::Jump | Op::JumpAbs => {
            let Flow::Jump(tg) = s.flow else {
                return None;
            };
            Plan::Jump {
                target: target(tg, pc)?,
            }
        }
        Op::PushPopMul16 => {
            let (mut d, mut p) = (8u8, 6u8);
            for x in s.operands() {
                match *x {
                    Operand::DRange(n) if n < 8 => d = n,
                    Operand::PRange(n) if n < 6 => p = n,
                    _ => {}
                }
            }
            if t.starts_with("[--sp]") {
                Plan::PushMulti { d, p }
            } else {
                Plan::PopMulti { d, p }
            }
        }
        // In user mode IMASK is a supervisor resource: the interpreter raises the exception.
        Op::IMaskMv if sup => {
            if t.starts_with("cli") {
                Plan::Cli { dst: v(0)? }
            } else {
                Plan::Sti { src: v(0)? }
            }
        }
        Op::Call => {
            let Flow::Call(tg) = s.flow else {
                return None;
            };
            Plan::Call {
                target: target(tg, pc)?,
            }
        }
        Op::Return if s.flow == Flow::Return(Reg::Rets) => Plan::Rts,
        _ => return None,
    })
}

fn plan_shift(s: &Slot, t: &str, pc: u32) -> Option<Plan> {
    let o = |n: usize| s.operands[n];
    let v = |n: usize| opnd(o(n), pc);
    let arith = s.op == Op::AShift32;
    if t.contains(">>>=") || t.contains(">>=") || t.contains("<<=") {
        let dst = v(0)?;
        if !is_dreg(o(0)) {
            return None;
        }
        let left = t.contains("<<=");
        let kind = if left {
            if arith {
                ShiftKind::Asl { sat: false }
            } else {
                ShiftKind::Lsl
            }
        } else if arith {
            ShiftKind::Asr
        } else {
            ShiftKind::Lsr
        };
        return Some(match v(1)? {
            Opnd::Imm(n) => Plan::ShiftImm {
                dst,
                a: dst,
                n: n as i32,
                kind,
            },
            m @ Opnd::Reg(_) => Plan::ShiftReg { dst, m, kind },
            _ => return None,
        });
    }
    if s.has(F::HasBy) {
        // `exec_shift32`: the magnitude through `shift_dir_amount`, the option as the
        // immediate forms spell it.
        let sat = s
            .operands()
            .any(|x| matches!(x, Operand::Text(x) if x.contains("(s")))
            || s.has(F::EndsSat);
        let n = v(2)?;
        if matches!(n, Opnd::Imm(_)) {
            return None;
        }
        return Some(Plan::ShiftBy {
            dst: v(0)?,
            a: v(1)?,
            n,
            arith,
            sat,
        });
    }
    // `{0} = {1} {2} {3}`: the operator text and the magnitude.
    let op = match o(2) {
        Some(Operand::Text(x)) => x,
        _ => return None,
    };
    let m = match o(3) {
        Some(Operand::Imm(m)) => m as i32,
        _ => return None,
    };
    let sat = s
        .operands()
        .any(|x| matches!(x, Operand::Text(x) if x.contains("(s")))
        || t.ends_with("(s)");
    let right = op.starts_with(">>");
    let kind = match (arith, right) {
        (true, true) => ShiftKind::Asr,
        (true, false) => ShiftKind::Asl { sat },
        (false, true) => ShiftKind::Lsr,
        (false, false) => ShiftKind::Lsl,
    };
    if sat && !matches!(kind, ShiftKind::Asl { .. }) {
        return None;
    }
    Some(Plan::ShiftImm {
        dst: v(0)?,
        a: v(1)?,
        n: m,
        kind,
    })
}
