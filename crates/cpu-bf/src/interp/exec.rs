//! Instruction semantics: one function per PRM operation group, dispatched on the decoded
//! [`Op`] and the row's syntax template. Operand reads come from the register snapshot taken
//! before the instruction (`rd`), so the slots of a multi-issue instruction read the state
//! before any slot's writes (PRM "Issuing Parallel Instructions", p. 8-351 and the examples
//! on p. 8-357); writes go to the live register file.
//!
//! Page references are to the instruction reference pages of PRM chapter 8, as `Op::prm_page`
//! names them; the ASTAT effects follow each page's table, with the three departures recorded
//! in `docs/decoder.md` §16 and the decisions in `docs/interpreter.md`.

use cpu_api::{Bus, ExcCause, Exception, HaltReason, Regs, Width};

use super::alu::*;
use super::cec::{self, DISABLE};
use super::dag;
use super::mac;
use super::shift;
use super::video;
use super::{Ctl, Interp};
use crate::decode::{parcel_len, Flow, Insn, MacKind, Op, Operand, Reg, Slot, Syntax, Target, F};

type R<T> = Result<T, Exception>;

fn exc(cause: ExcCause, pc: u32) -> Exception {
    Exception {
        cause,
        pc,
        addr: None,
    }
}

/// Registers only supervisor code may touch (PRM Table 3-2, Table 3-3).
pub(crate) fn supervisor_only(r: Reg) -> bool {
    matches!(
        r,
        Reg::Seqstat | Reg::Syscfg | Reg::Reti | Reg::Retx | Reg::Retn | Reg::Rete | Reg::Emudat
    )
}

fn lo(v: u32) -> u16 {
    v as u16
}
fn hi(v: u32) -> u16 {
    (v >> 16) as u16
}
fn sx16(v: u16) -> i32 {
    i32::from(v as i16)
}

/// A memory addressing form read off a load/store template.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Addr {
    /// `[reg]`, `[abs]`.
    Plain(usize),
    /// `[reg++]`, `[reg--]`: post-modify by the access width.
    Post(usize, bool),
    /// `[reg ++ reg]`.
    PostReg(usize, usize),
    /// `[reg + imm]`.
    Offset(usize, usize),
    /// `[fp - imm]`.
    FpMinus(usize),
    /// `[--sp]`.
    Push,
    /// `[sp++]`.
    Pop,
}

fn operand_index(s: &str) -> usize {
    s.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .parse()
        .unwrap_or(0)
}

/// [`addr_form`] of a decoder template, memoised: templates are `'static` table strings, so
/// the pointer and length name the text, and the slow path asks for every load and store.
pub(crate) fn addr_form_static(t: &'static str) -> Option<Addr> {
    type Entry = (usize, usize, Option<Addr>);
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Entry>> =
            std::cell::RefCell::new(vec![(0, 0, None); 1024]);
    }
    let key = t.as_ptr() as usize;
    let slot = (key ^ (key >> 10)) & 1023;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let e = c[slot];
        if e.0 == key && e.1 == t.len() && key != 0 {
            return e.2;
        }
        let a = addr_form(t);
        c[slot] = (key, t.len(), a);
        a
    })
}

/// Parse the bracketed part of a template.
pub(crate) fn addr_form(t: &str) -> Option<Addr> {
    let a = t.find('[')?;
    let b = t[a..].find(']')? + a;
    let inner = t[a + 1..b].trim();
    Some(if inner == "--sp" {
        Addr::Push
    } else if inner == "sp++" {
        Addr::Pop
    } else if let Some(rest) = inner.strip_prefix("fp - ") {
        Addr::FpMinus(operand_index(rest))
    } else if let Some((x, y)) = inner.split_once(" ++ ") {
        Addr::PostReg(operand_index(x), operand_index(y))
    } else if let Some((x, y)) = inner.split_once(" + ") {
        Addr::Offset(operand_index(x), operand_index(y))
    } else if let Some(x) = inner.strip_suffix("++") {
        Addr::Post(operand_index(x), true)
    } else if let Some(x) = inner.strip_suffix("--") {
        Addr::Post(operand_index(x), false)
    } else {
        Addr::Plain(operand_index(inner))
    })
}

pub(crate) fn width_of(w: u8) -> Width {
    Width::from_bytes(w).unwrap_or(Width::B4)
}

impl Interp {
    // ---- register access ------------------------------------------------------------------

    fn rreg(&self, rd: &Regs, r: Reg) -> u32 {
        use Reg::*;
        match r {
            R0 | R1 | R2 | R3 | R4 | R5 | R6 | R7 => rd.r[r.num() as usize],
            P0 | P1 | P2 | P3 | P4 | P5 => rd.p[r.num() as usize],
            Sp => rd.sp,
            Fp => rd.fp,
            I0 | I1 | I2 | I3 => rd.i[r.num() as usize],
            M0 | M1 | M2 | M3 => rd.m[r.num() as usize],
            B0 | B1 | B2 | B3 => rd.b[r.num() as usize],
            L0 | L1 | L2 | L3 => rd.l[r.num() as usize],
            // The 8-bit extension reads sign-extended (PRM p. 8-64, MvRegToReg: "All moves
            // from smaller to larger registers are sign extended"; `r3 = a1.x`).
            A0x => i32::from((rd.a0 >> 32) as u8 as i8) as u32,
            A0w => rd.a0 as u32,
            A1x => i32::from((rd.a1 >> 32) as u8 as i8) as u32,
            A1w => rd.a1 as u32,
            Az | An | Ac0Copy | VCopy | Cc | Aq | RndMod | Ac0 | Ac1 | Av0 | Av0s | Av1 | Av1s
            | V | Vs => u32::from(rd.astat & astat_bit(r) != 0),
            Rets => rd.rets,
            Lc0 => rd.lc[0],
            Lt0 => rd.lt[0],
            Lb0 => rd.lb[0],
            Lc1 => rd.lc[1],
            Lt1 => rd.lt[1],
            Lb1 => rd.lb[1],
            Cycles => rd.cycles,
            Cycles2 => rd.cycles2,
            Usp => rd.usp,
            Seqstat => rd.seqstat,
            Syscfg => rd.syscfg,
            Reti => rd.reti,
            Retx => rd.retx,
            Retn => rd.retn,
            Rete => rd.rete,
            Emudat => self.emudat,
            Imask => rd.imask,
        }
    }

    fn wreg(&mut self, r: Reg, v: u32) {
        use Reg::*;
        let regs = &mut self.regs;
        match r {
            R0 | R1 | R2 | R3 | R4 | R5 | R6 | R7 => regs.r[r.num() as usize] = v,
            P0 | P1 | P2 | P3 | P4 | P5 => regs.p[r.num() as usize] = v,
            Sp => regs.sp = v,
            Fp => regs.fp = v,
            I0 | I1 | I2 | I3 => regs.i[r.num() as usize] = v,
            M0 | M1 | M2 | M3 => regs.m[r.num() as usize] = v,
            B0 | B1 | B2 | B3 => regs.b[r.num() as usize] = v,
            L0 | L1 | L2 | L3 => regs.l[r.num() as usize] = v,
            A0x => regs.a0 = (regs.a0 & 0xffff_ffff) | (u64::from(v & 0xff) << 32),
            A0w => regs.a0 = (regs.a0 & 0xff_0000_0000) | u64::from(v),
            A1x => regs.a1 = (regs.a1 & 0xffff_ffff) | (u64::from(v & 0xff) << 32),
            A1w => regs.a1 = (regs.a1 & 0xff_0000_0000) | u64::from(v),
            Az | An | Ac0Copy | VCopy | Cc | Aq | RndMod | Ac0 | Ac1 | Av0 | Av0s | Av1 | Av1s
            | V | Vs => {
                let b = astat_bit(r);
                regs.astat = if v & 1 != 0 {
                    regs.astat | b
                } else {
                    regs.astat & !b
                };
            }
            Rets => regs.rets = v,
            Lc0 => regs.lc[0] = v,
            Lt0 => regs.lt[0] = v,
            Lb0 => regs.lb[0] = v,
            Lc1 => regs.lc[1] = v,
            Lt1 => regs.lt[1] = v,
            Lb1 => regs.lb[1] = v,
            Cycles => regs.cycles = v,
            Cycles2 => regs.cycles2 = v,
            Usp => regs.usp = v,
            Seqstat => regs.seqstat = v,
            Syscfg => regs.syscfg = v,
            Reti => regs.reti = v,
            Retx => regs.retx = v,
            Retn => regs.retn = v,
            Rete => regs.rete = v,
            Emudat => self.emudat = v,
            Imask => regs.imask = v,
        }
    }

    /// The value of an operand (registers from the snapshot, halves and bytes extracted,
    /// immediates as written, PC-relative targets resolved against `pc`).
    fn val(&self, rd: &Regs, pc: u32, o: Operand) -> u32 {
        match o {
            Operand::Reg(r) => self.rreg(rd, r),
            Operand::Lo(r) => u32::from(lo(self.rreg(rd, r))),
            Operand::Hi(r) => u32::from(hi(self.rreg(rd, r))),
            Operand::Byte(r) => self.rreg(rd, r) & 0xff,
            Operand::Imm(v) => v as u32,
            Operand::Abs(a) => a,
            Operand::PcRel(off) => pc.wrapping_add(off as u32),
            Operand::Astat => rd.astat,
            Operand::Acc(0) => rd.a0 as u32,
            Operand::Acc(_) => rd.a1 as u32,
            _ => 0,
        }
    }

    fn acc(rd: &Regs, n: u8) -> i64 {
        acc_i64(if n == 0 { rd.a0 } else { rd.a1 })
    }

    fn set_acc(&mut self, n: u8, v: i64) {
        let img = acc_from_i64(v);
        if n == 0 {
            self.regs.a0 = img;
        } else {
            self.regs.a1 = img;
        }
    }

    /// Write an operand: whole registers, halves and bytes of D registers and A0.W/A1.W.
    fn wop(&mut self, o: Operand, v: u32) {
        match o {
            Operand::Reg(r) => self.wreg(r, v),
            // The other half as it is now, not as `rd` has it: another slot of the bundle may
            // have written it (`R0.H = R0.L + R5.L || R0.L = W[P1++]`).
            Operand::Lo(r) => {
                let cur = self.rreg(&self.regs, r);
                self.wreg(r, (cur & 0xffff_0000) | (v & 0xffff));
            }
            Operand::Hi(r) => {
                let cur = self.rreg(&self.regs, r);
                self.wreg(r, (cur & 0xffff) | (v << 16));
            }
            Operand::Astat => self.regs.astat = v,
            Operand::Acc(n) => self.set_acc(n, i64::from(v as i32)),
            _ => {}
        }
    }

    // ---- flags ----------------------------------------------------------------------------

    fn set_bits(&mut self, clear: u32, set: u32) {
        self.regs.astat = (self.regs.astat & !clear) | set;
    }

    fn flag_zn32(&mut self, r: u32) {
        self.set_bits(AZ | AN, zn32(r));
    }

    fn flag_zn16(&mut self, r: u16) {
        self.set_bits(AZ | AN, zn16(r));
    }

    /// AZ/AN for multi-result operations: any zero, any negative.
    fn flag_zn_any(&mut self, parts: &[u32]) {
        let mut f = 0;
        if parts.contains(&0) {
            f |= AZ;
        }
        if parts.iter().any(|p| *p >> 31 != 0) {
            f |= AN;
        }
        self.set_bits(AZ | AN, f);
    }

    fn flag_zn16_any(&mut self, parts: &[u16]) {
        let mut f = 0;
        if parts.contains(&0) {
            f |= AZ;
        }
        if parts.iter().any(|p| *p >> 15 != 0) {
            f |= AN;
        }
        self.set_bits(AZ | AN, f);
    }

    fn flag_v(&mut self, v: bool) {
        let set = if v { V | V_COPY | VS } else { 0 };
        self.set_bits(V | V_COPY, set);
    }

    fn flag_ac0(&mut self, c: bool) {
        self.set_bits(AC0 | AC0_COPY, if c { AC0 | AC0_COPY } else { 0 });
    }

    fn flag_ac1(&mut self, c: bool) {
        self.set_bits(AC1, if c { AC1 } else { 0 });
    }

    fn flag_av(&mut self, n: u8, v: bool) {
        let (b, s) = if n == 0 { (AV0, AV0S) } else { (AV1, AV1S) };
        self.set_bits(b, if v { b | s } else { 0 });
    }

    fn cc(&self, rd: &Regs) -> bool {
        rd.astat & CC != 0
    }

    fn set_cc(&mut self, v: bool) {
        self.set_bits(CC, if v { CC } else { 0 });
    }

    fn biased(&self) -> bool {
        self.regs.astat & RND_MOD != 0
    }

    // ---- entry ----------------------------------------------------------------------------

    pub(crate) fn exec_insn(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        next: u32,
        insn: &Insn,
    ) -> R<Ctl> {
        let rd = self.regs.clone();
        let mut ctl = Ctl::Fall;
        for s in insn.slots() {
            let c = self.exec_slot(bus, &rd, pc, next, s)?;
            if c != Ctl::Fall {
                ctl = c;
            }
        }
        Ok(ctl)
    }

    fn exec_slot(&mut self, bus: &mut dyn Bus, rd: &Regs, pc: u32, next: u32, s: &Slot) -> R<Ctl> {
        if !self.supervisor() {
            let touches = s.reads.iter().chain(s.writes.iter()).any(supervisor_only)
                || matches!(s.op, Op::Return | Op::IMaskMv)
                    && !(s.op == Op::Return && s.flow == Flow::Return(Reg::Rets))
                || (s.op == Op::Raise && s.has(F::StartsRaise))
                || (s.op == Op::Sync && self.regs.syscfg & 0x80 != 0);
            if touches {
                return Err(exc(ExcCause::IllegalSupervisorResource, pc));
            }
        }
        // Reads of RETI enable nesting (IPEND[4] cleared), writes disable it (PRM p. 4-36).
        if s.op != Op::Return {
            if s.reads.contains(Reg::Reti) {
                self.regs.ipend &= !DISABLE;
            }
            if s.writes.contains(Reg::Reti) {
                self.regs.ipend |= DISABLE;
            }
        }
        let t = match s.syntax {
            Syntax::Template(t) => t,
            Syntax::Mac(m) => {
                self.exec_mac(rd, m.kind, m.word);
                return Ok(Ctl::Fall);
            }
        };
        let o = |n: usize| s.operands[n].unwrap_or(Operand::Imm(0));
        let v = |n: usize| self.val(rd, pc, o(n));
        // An option is spelled either by a field's text operand (`(s)`, `(co)`, `(r)`, `(z)`)
        // or in the row's syntax itself (`(iu)`, `(x)`, `(w32)`, `(asr)`, `(gt)`, `(v)`); the
        // `F::Opt*` tests answer both at decode time (decode/feat.rs), as do the other `F`s.
        let sat = || s.has(F::OptParenS) || s.has(F::OptSco);
        match s.op {
            // ---- add and subtract (pp. 8-3 to 8-14) ----
            Op::AddSub16 => {
                let (a, b) = (lo(v(1)), lo(v(2)));
                let add = s.has(F::HasPlus);
                let r = if add { add16(a, b) } else { sub16(a, b) };
                let exact = if add {
                    i64::from(a as i16) + i64::from(b as i16)
                } else {
                    i64::from(a as i16) - i64::from(b as i16)
                };
                let value = if sat() && r.overflow {
                    sat16(exact).0
                } else {
                    r.value
                };
                self.wop(o(0), u32::from(value));
                self.flag_zn16(value);
                self.flag_ac0(r.carry);
                self.flag_v(r.overflow);
            }
            Op::AddSubVec16 => self.exec_vec16(rd, pc, s),
            Op::AddImm => {
                let r = add32(v(0), v(1));
                self.wop(o(0), r.value);
                self.flag_zn32(r.value);
                self.flag_ac0(r.carry);
                self.flag_v(r.overflow);
            }
            Op::AddSub32 => {
                let (a, b) = (v(1), v(2));
                let add = s.has(F::HasPlus);
                let r = if add { add32(a, b) } else { sub32(a, b) };
                let exact = if add {
                    i64::from(a as i32) + i64::from(b as i32)
                } else {
                    i64::from(a as i32) - i64::from(b as i32)
                };
                let value = if sat() && r.overflow {
                    sat32(exact).0
                } else {
                    r.value
                };
                self.wop(o(0), value);
                self.flag_zn32(value);
                self.flag_ac0(r.carry);
                self.flag_v(r.overflow);
            }
            Op::AddSub32Dual => {
                let (a, b) = (v(1), v(2));
                let p = add32(a, b);
                let m = sub32(a, b);
                let (pv, mv) = if sat() {
                    (
                        sat32(i64::from(a as i32) + i64::from(b as i32)).0,
                        sat32(i64::from(a as i32) - i64::from(b as i32)).0,
                    )
                } else {
                    (p.value, m.value)
                };
                self.wop(o(0), pv);
                self.wop(o(3), mv);
                self.flag_zn_any(&[pv, mv]);
                self.flag_ac0(p.carry);
                self.flag_v(p.overflow || m.overflow);
            }
            Op::AddSubAC0 => {
                let (a, b) = (v(1), v(2));
                let c = rd.astat & AC0 != 0;
                let add = s.has(F::HasPlus2);
                let r = if add {
                    add32c(a, b, c)
                } else {
                    sub32c(a, b, c)
                };
                let exact = if add {
                    i64::from(a as i32) + i64::from(b as i32) + i64::from(c)
                } else {
                    i64::from(a as i32) - i64::from(b as i32) + i64::from(c) - 1
                };
                let value = if sat() && r.overflow {
                    sat32(exact).0
                } else {
                    r.value
                };
                self.wop(o(0), value);
                self.flag_zn32(value);
                self.flag_ac0(r.carry);
                self.flag_v(r.overflow);
            }
            Op::AddAccExt => {
                let (a, ov) = sat40(i128::from(Self::acc(rd, 0)) + i128::from(Self::acc(rd, 1)));
                self.set_acc(0, a);
                self.flag_av(0, ov);
                match o(0) {
                    Operand::Reg(_) => {
                        let (r, sv) = sat32(a);
                        self.wop(o(0), r);
                        self.flag_zn32(r);
                        self.flag_v(sv);
                    }
                    d => {
                        let (r, sv) = mac::extract16(a, mac::MM_DEFAULT, self.biased());
                        self.wop(d, u32::from(r));
                        self.flag_zn16(r);
                        self.flag_v(sv);
                    }
                }
            }
            Op::AddSubAcc => {
                let (a0, a1) = (Self::acc(rd, 0), Self::acc(rd, 1));
                let add = s.has(F::HasPlusEq);
                let exact = if add {
                    i128::from(a0) + i128::from(a1)
                } else {
                    i128::from(a0) - i128::from(a1)
                };
                let (r, ov) = if s.has(F::OptW32) {
                    let (s, o) =
                        sat32(exact.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
                    (i64::from(s as i32), o)
                } else {
                    sat40(exact)
                };
                let carry = if add {
                    ((rd.a0 & 0xff_ffff_ffff) + (rd.a1 & 0xff_ffff_ffff)) >> 40 != 0
                } else {
                    (rd.a0 & 0xff_ffff_ffff) >= (rd.a1 & 0xff_ffff_ffff)
                };
                self.set_acc(0, r);
                self.set_bits(AZ | AN, zn40(r));
                self.flag_ac0(carry);
                self.flag_av(0, ov);
            }
            Op::AddSubAccExt => {
                let (a0, a1) = (Self::acc(rd, 0), Self::acc(rd, 1));
                let (x, y) = if s.has(F::StartsA1) {
                    (a1, a0)
                } else {
                    (a0, a1)
                };
                let sum = i128::from(x) + i128::from(y);
                let diff = i128::from(x) - i128::from(y);
                let (sv, so) = sat32(sum.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
                let (dv, d_o) =
                    sat32(diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
                let (sv, dv) = if sat() {
                    (sv, dv)
                } else {
                    (sum as u32, diff as u32)
                };
                self.wop(o(0), sv);
                self.wop(o(1), dv);
                self.flag_zn_any(&[sv, dv]);
                self.flag_ac0(
                    (((x as u64) & 0xff_ffff_ffff) + ((y as u64) & 0xff_ffff_ffff)) >> 40 != 0,
                );
                self.flag_ac1(((x as u64) & 0xff_ffff_ffff) >= ((y as u64) & 0xff_ffff_ffff));
                self.flag_v(sat() && (so || d_o));
            }
            Op::AddSubShift => {
                let n = if s.has(F::EndsShl2) { 2 } else { 1 };
                // The description on p. 8-15 ("Saturation is not supported"), not the abstract on
                // p. 8-14 ("always saturates"): compilers use this for unsigned arithmetic.
                let sum = (i64::from(v(0) as i32) + i64::from(v(1) as i32)) << n;
                let (r, ov) = (sum as u32, sat32(sum).1);
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_v(ov);
            }
            // ---- bit operations (pp. 8-15 to 8-28) ----
            Op::ShiftOnes => {
                let c = v(1).count_ones();
                self.wop(o(0), c);
            }
            Op::ShiftSignBits32 => {
                let r = match o(1) {
                    Operand::Reg(_) => shift::signbits32(v(1)),
                    _ => shift::signbits16(lo(v(1))),
                };
                self.wop(o(0), u32::from(r));
            }
            Op::ShiftSignBitsAcc => {
                let n = if matches!(o(1), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                let r = shift::signbits40(Self::acc(rd, n));
                self.wop(o(0), u32::from(r));
            }
            Op::BitMux => {
                let (x, y, a) = shift::bitmux(v(0), v(1), rd.a0, s.has(F::OptAsr));
                self.wop(o(0), x);
                self.wop(o(1), y);
                self.regs.a0 = a;
            }
            Op::ShiftBitMod => {
                let bit = 1u32 << (v(1) & 31);
                let a = v(0);
                let r = if s.has(F::StartsBitset) {
                    a | bit
                } else if s.has(F::StartsBitclr) {
                    a & !bit
                } else {
                    a ^ bit
                };
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            Op::ShiftBitTst => {
                let b = (v(0) >> (v(1) & 31)) & 1 != 0;
                self.set_cc(if s.has(F::HasBang) { !b } else { b });
            }
            Op::ShiftDeposit => {
                let r = shift::deposit(v(1), v(2), s.has(F::OptX));
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            Op::ShiftExtract => {
                let r = shift::extract(v(1), v(2), s.has(F::OptX));
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            // ---- comparison (pp. 8-29 to 8-35) ----
            Op::Max16Vec | Op::Min16Vec => {
                let (a, b) = (v(1), v(2));
                let max = s.op == Op::Max16Vec;
                let pick = |x: u16, y: u16| {
                    let gt = (x as i16) > (y as i16);
                    if gt == max {
                        x
                    } else {
                        y
                    }
                };
                let r = shift::pack(pick(hi(a), hi(b)), pick(lo(a), lo(b)));
                self.wop(o(0), r);
                self.flag_zn16_any(&[hi(r), lo(r)]);
                self.flag_v(false);
            }
            Op::Max32 | Op::Min32 => {
                let (a, b) = (v(1) as i32, v(2) as i32);
                let r = if (a > b) == (s.op == Op::Max32) { a } else { b } as u32;
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_v(false);
            }
            Op::Search => {
                let src = v(2);
                let mode = if s.has(F::OptGt) {
                    0
                } else if s.has(F::OptGe) {
                    1
                } else if s.has(F::OptLt) {
                    2
                } else {
                    3
                };
                let test = |x: i32, cur: i32| match mode {
                    0 => x > cur,
                    1 => x >= cur,
                    2 => x < cur,
                    _ => x <= cur,
                };
                let p0 = rd.p[0];
                let (h, l) = (sx16(hi(src)), sx16(lo(src)));
                if test(h, sx16(lo(rd.a1 as u32))) {
                    self.set_acc(1, i64::from(h));
                    self.wop(o(0), p0);
                }
                if test(l, sx16(lo(rd.a0 as u32))) {
                    self.set_acc(0, i64::from(l));
                    self.wop(o(1), p0);
                }
            }
            // ---- conversion (pp. 8-36 to 8-49) ----
            Op::Abs2x16 => {
                let a = v(1);
                let abs = |x: u16| sat16(i64::from(x as i16).abs());
                let (h, ho) = abs(hi(a));
                let (l, l_o) = abs(lo(a));
                let r = shift::pack(h, l);
                self.wop(o(0), r);
                self.flag_zn16_any(&[h, l]);
                self.set_bits(AN, 0);
                self.flag_v(ho || l_o);
            }
            Op::Abs32 => {
                let (r, ov) = sat32(i64::from(v(1) as i32).abs());
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.set_bits(AN, 0);
                self.flag_v(ov);
            }
            Op::AbsAcc0 | Op::AbsAcc1 => {
                let src = if matches!(o(1), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                let dst = if s.op == Op::AbsAcc0 { 0 } else { 1 };
                let (r, ov) = sat40(i128::from(Self::acc(rd, src)).abs());
                self.set_acc(dst, r);
                self.set_bits(AZ | AN, zn40(r) & AZ);
                self.flag_av(dst, ov);
            }
            Op::AbsAccDual => {
                let (r1, o1) = sat40(i128::from(Self::acc(rd, 1)).abs());
                let (r0, o0) = sat40(i128::from(Self::acc(rd, 0)).abs());
                self.set_acc(1, r1);
                self.set_acc(0, r0);
                self.set_bits(AZ | AN, if r0 == 0 || r1 == 0 { AZ } else { 0 });
                self.flag_av(0, o0);
                self.flag_av(1, o1);
            }
            Op::Neg16Vec => {
                let a = v(1);
                let (h, ho) = sat16(-i64::from(hi(a) as i16));
                let (l, l_o) = sat16(-i64::from(lo(a) as i16));
                let r = shift::pack(h, l);
                self.wop(o(0), r);
                self.flag_zn16_any(&[h, l]);
                self.flag_ac0(lo(a) == 0);
                self.flag_v(ho || l_o);
            }
            Op::Neg32 => {
                let a = v(1);
                let exact = -i64::from(a as i32);
                let (sv, ov) = sat32(exact);
                let r = if sat() { sv } else { a.wrapping_neg() };
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_v(ov);
            }
            Op::NegAcc0 | Op::NegAcc1 => {
                let src = if matches!(o(1), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                let dst = if s.op == Op::NegAcc0 { 0 } else { 1 };
                let (r, ov) = sat40(-i128::from(Self::acc(rd, src)));
                self.set_acc(dst, r);
                self.set_bits(AZ | AN, zn40(r));
                self.flag_av(dst, ov);
            }
            Op::NegAccDual => {
                let (r1, o1) = sat40(-i128::from(Self::acc(rd, 1)));
                let (r0, o0) = sat40(-i128::from(Self::acc(rd, 0)));
                self.set_acc(1, r1);
                self.set_acc(0, r0);
                let mut f = 0;
                if r0 == 0 || r1 == 0 {
                    f |= AZ;
                }
                if r0 < 0 || r1 < 0 {
                    f |= AN;
                }
                self.set_bits(AZ | AN, f);
                self.flag_av(0, o0);
                self.flag_av(1, o1);
            }
            Op::Pass32Rnd16 => {
                let (r, ov) = sat16(round_at(i128::from(v(1) as i32), 16, self.biased()) as i64);
                self.wop(o(0), u32::from(r));
                self.flag_zn16(r);
                self.flag_v(ov);
            }
            Op::AluSatAcc0 | Op::AluSatAcc1 => {
                let n = if s.op == Op::AluSatAcc0 { 0 } else { 1 };
                let (r, ov) = sat32(Self::acc(rd, n));
                self.set_acc(n, i64::from(r as i32));
                self.flag_zn32(r);
                self.flag_av(n, ov);
            }
            Op::AluSatAccDual => {
                let (r1, o1) = sat32(Self::acc(rd, 1));
                let (r0, o0) = sat32(Self::acc(rd, 0));
                self.set_acc(1, i64::from(r1 as i32));
                self.set_acc(0, i64::from(r0 as i32));
                self.flag_zn_any(&[r0, r1]);
                self.flag_av(0, o0);
                self.flag_av(1, o1);
            }
            // ---- logic (pp. 8-50, 8-51) ----
            Op::Logic32 => {
                let (a, b) = (v(1), v(2));
                let r = if s.has(F::HasAnd) {
                    a & b
                } else if s.has(F::HasOr) {
                    a | b
                } else {
                    a ^ b
                };
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            Op::Not32 => {
                let r = !v(1);
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            // ---- moves (pp. 8-52 to 8-67) ----
            Op::MvAxToAx => {
                let src = if matches!(o(1), Operand::Acc(1)) {
                    rd.a1
                } else {
                    rd.a0
                };
                if matches!(o(0), Operand::Acc(1)) {
                    self.regs.a1 = src;
                } else {
                    self.regs.a0 = src;
                }
            }
            Op::MvAxXToDregL => {
                let x = if matches!(o(1), Operand::Reg(Reg::A1x)) {
                    rd.a1
                } else {
                    rd.a0
                };
                let r = ((x >> 32) as u8) as i8 as i32 as u32 & 0xffff;
                self.wop(o(0), r);
            }
            Op::MvDregBToDreg => {
                let b = v(1) & 0xff;
                let r = if s.has(F::OptX) {
                    (b as u8) as i8 as i32 as u32
                } else {
                    b
                };
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            Op::MvDregHLToAxHL => {
                let h = lo(v(1));
                let (n, high) = match o(0) {
                    Operand::Lo(Reg::A0w) => (0, false),
                    Operand::Hi(Reg::A0w) => (0, true),
                    Operand::Lo(Reg::A1w) => (1, false),
                    _ => (1, true),
                };
                let cur = if n == 0 { rd.a0 } else { rd.a1 };
                let w = if high {
                    (cur & 0xff_0000_ffff) | (u64::from(h) << 16)
                } else {
                    (cur & 0xff_ffff_0000) | u64::from(h)
                };
                if n == 0 {
                    self.regs.a0 = w;
                } else {
                    self.regs.a1 = w;
                }
            }
            Op::MvDregLToAxX => {
                let x = u64::from(v(1) & 0xff);
                if matches!(o(0), Operand::Reg(Reg::A1x)) {
                    self.regs.a1 = (rd.a1 & 0xffff_ffff) | (x << 32);
                } else {
                    self.regs.a0 = (rd.a0 & 0xffff_ffff) | (x << 32);
                }
            }
            Op::MvDregLToDreg => {
                let h = lo(v(1));
                let r = if s.has(F::OptX) {
                    sx16(h) as u32
                } else {
                    u32::from(h)
                };
                self.wop(o(0), r);
                self.flag_zn32(r);
                self.flag_ac0(false);
                self.flag_v(false);
            }
            Op::MvDregToAx => {
                let x = v(1);
                let val = if s.has(F::OptZ) {
                    i64::from(x)
                } else {
                    i64::from(x as i32)
                };
                let n = if matches!(o(0), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                self.set_acc(n, val);
            }
            Op::MvDregToAxDual => {
                let ext = |x: u32, z: bool| if z { i64::from(x) } else { i64::from(x as i32) };
                let z1 = matches!(o(2), Operand::Text(x) if x.contains("(z)"));
                let z0 = matches!(o(5), Operand::Text(x) if x.contains("(z)"));
                let (x1, x0) = (v(1), v(4));
                self.set_acc(1, ext(x1, z1));
                self.set_acc(0, ext(x0, z0));
            }
            Op::MvRegToReg => {
                let x = v(1);
                self.wop(o(0), x);
            }
            Op::MvRegToRegCond => {
                let want = !s.has(F::StartsIfNot);
                if self.cc(rd) == want {
                    let x = v(1);
                    self.wop(o(0), x);
                }
            }
            // ---- multiplication: the 16-bit integer form (p. 8-86) ----
            Op::MultInt => {
                let r = v(0).wrapping_mul(v(1));
                self.wop(o(0), r);
            }
            // ---- pointer math (pp. 8-96 to 8-101) ----
            Op::DagAdd32 => {
                let brev = s.has(F::OptBrev) || s.has(F::HasBrev);
                match (o(0), t) {
                    (Operand::Reg(r), _) if r.is_ireg() => {
                        let n = r.num() as usize;
                        let m = v(1) as i32;
                        let r2 = if brev {
                            dag::brev_add(rd.i[n], v(1))
                        } else if s.has(F::HasMinusEq) {
                            dag::modify(rd.i[n], m.wrapping_neg(), rd.l[n], rd.b[n])
                        } else {
                            dag::modify(rd.i[n], m, rd.l[n], rd.b[n])
                        };
                        self.wreg(r, r2);
                    }
                    _ if s.has(F::HasMinusEq) => {
                        let r2 = v(0).wrapping_sub(v(1));
                        self.wop(o(0), r2);
                    }
                    _ if brev => {
                        let r2 = dag::brev_add(v(0), v(1));
                        self.wop(o(0), r2);
                    }
                    _ if s.has(F::HasSum12) => {
                        let r2 = v(1).wrapping_add(v(2));
                        self.wop(o(0), r2);
                    }
                    _ => {
                        let r2 = v(0).wrapping_add(v(1));
                        self.wop(o(0), r2);
                    }
                }
            }
            Op::DagAddImm => match o(0) {
                Operand::Reg(r) if r.is_ireg() => {
                    let n = r.num() as usize;
                    let m: i32 = match t {
                        "{0} += 2" => 2,
                        "{0} -= 2" => -2,
                        "{0} += 4" => 4,
                        _ => -4,
                    };
                    let r2 = dag::modify(rd.i[n], m, rd.l[n], rd.b[n]);
                    self.wreg(r, r2);
                }
                _ => {
                    let r2 = v(0).wrapping_add(v(1));
                    self.wop(o(0), r2);
                }
            },
            Op::DagAddSubShift => {
                let n = if s.has(F::EndsShl2) { 2 } else { 1 };
                let r2 = v(0).wrapping_add(v(1)) << n;
                self.wop(o(0), r2);
            }
            Op::PtrOp => {
                let n = if s.has(F::EndsShl2Paren) { 2 } else { 1 };
                let r2 = v(1).wrapping_add(v(2) << n);
                self.wop(o(0), r2);
            }
            Op::LShiftPtr => {
                let x = v(1);
                let r2 = match t {
                    "{0} = {1} << 2" => x << 2,
                    "{0} = {1} << 1" => x << 1,
                    "{0} = {1} >> 2" => x >> 2,
                    _ => x >> 1,
                };
                self.wop(o(0), r2);
            }
            // ---- rotate (pp. 8-101 to 8-103) ----
            Op::ShiftRot32 => {
                let n = self.shift_amount(rd, pc, o(2));
                let (r, c) = shift::rot32(v(1), n, self.cc(rd));
                self.wop(o(0), r);
                self.set_cc(c);
            }
            Op::ShiftRotAcc => {
                let n = self.shift_amount(rd, pc, o(1));
                let acc_n = if matches!(o(0), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                let img = if acc_n == 0 { rd.a0 } else { rd.a1 };
                let (r, c) = shift::rot40(img, n, self.cc(rd));
                if acc_n == 0 {
                    self.regs.a0 = r;
                } else {
                    self.regs.a1 = r;
                }
                self.set_cc(c);
            }
            // ---- shifts (pp. 8-104 to 8-122) ----
            Op::AShift16 | Op::LShift16 | Op::AShift16Vec | Op::LShift16Vec => {
                self.exec_shift16(rd, pc, s)
            }
            Op::AShift32 | Op::LShift => self.exec_shift32(rd, pc, s),
            Op::AShiftAcc | Op::LShiftA => {
                let n = self.shift_dir_amount(rd, pc, s, 1);
                let acc_n = if matches!(o(0), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                if s.op == Op::AShiftAcc {
                    let (r, ov) = shift::ashift40(Self::acc(rd, acc_n), n);
                    self.set_acc(acc_n, r);
                    self.set_bits(AZ | AN, zn40(r));
                    self.flag_av(acc_n, ov);
                } else {
                    let img = if acc_n == 0 { rd.a0 } else { rd.a1 };
                    let r = shift::lshift40(img, n);
                    if acc_n == 0 {
                        self.regs.a0 = r;
                    } else {
                        self.regs.a1 = r;
                    }
                    self.set_bits(AZ | AN, zn40(acc_i64(r)));
                    self.flag_av(acc_n, false);
                }
            }
            // ---- sequencer (pp. 8-124 to 8-133) ----
            Op::BrCC => {
                if let Flow::CondJump {
                    target: Target::PcRel(off),
                    when_cc,
                    ..
                } = s.flow
                {
                    if self.cc(rd) == when_cc {
                        return Ok(Ctl::Branch(pc.wrapping_add(off as u32)));
                    }
                }
            }
            Op::Jump | Op::JumpAbs => {
                if let Flow::Jump(target) = s.flow {
                    let a = self.target(rd, pc, target);
                    if a & 1 != 0 {
                        return Err(exc(ExcCause::FetchMisaligned, pc));
                    }
                    return Ok(Ctl::Branch(a));
                }
            }
            Op::Call => {
                if let Flow::Call(target) = s.flow {
                    let a = self.target(rd, pc, target);
                    if a & 1 != 0 {
                        return Err(exc(ExcCause::FetchMisaligned, pc));
                    }
                    // RETS takes the loop top when the CALL is a loop bottom (p. 8-128).
                    let ret = self.loop_fallthrough(pc, next);
                    self.regs.rets = ret;
                    if let Some(h) = self.hooks.func_entry.as_mut() {
                        if let Some(w) = self.wit.as_deref_mut() {
                            w.entry(a);
                        }
                        h(a);
                    }
                    return Ok(Ctl::Branch(a));
                }
            }
            Op::Return => {
                if let Flow::Return(r) = s.flow {
                    let a = match r {
                        Reg::Rets => rd.rets,
                        Reg::Reti if self.strict.self_nest => {
                            let (p, a) = cec::rti_nest(self.regs.ipend, rd.reti);
                            self.regs.ipend = p;
                            self.regs.reti = a;
                            self.mmr_hook(cpu_api::MmrEvent::Line("rti"));
                            a
                        }
                        Reg::Reti => {
                            self.regs.ipend = cec::rti(self.regs.ipend);
                            self.mmr_hook(cpu_api::MmrEvent::Line("rti"));
                            rd.reti
                        }
                        Reg::Retx => {
                            self.regs.ipend &= !(1 << cec::LEVEL_EVX);
                            rd.retx
                        }
                        Reg::Retn => {
                            self.regs.ipend &= !(1 << cec::LEVEL_NMI);
                            rd.retn
                        }
                        _ => {
                            self.regs.ipend &= !(1 << cec::LEVEL_EMU);
                            rd.rete
                        }
                    };
                    return Ok(Ctl::Branch(a));
                }
            }
            Op::LoopSetup => return self.exec_lsetup(bus, rd, pc, s),
            // ---- CC management (pp. 8-134 to 8-141) ----
            Op::CCToDreg => {
                let c = self.cc(rd) != s.has(F::HasBang);
                self.wop(o(0), u32::from(c));
            }
            Op::CCToStat16 => {
                let c = self.cc(rd);
                let cur = v(0) != 0;
                let r = if s.has(F::HasOrEq) {
                    cur | c
                } else if s.has(F::HasAndEq) {
                    cur & c
                } else if s.has(F::HasXorEq) {
                    cur ^ c
                } else {
                    c
                };
                self.wop(o(0), u32::from(r));
            }
            Op::MvToCC => {
                let c = if s.has(F::IsCcNotCc) {
                    !self.cc(rd)
                } else {
                    v(0) != 0
                };
                self.set_cc(c);
            }
            Op::MvToCCStat => {
                let b = v(0) != 0;
                let c = self.cc(rd);
                let r = if s.has(F::HasOrEq) {
                    c | b
                } else if s.has(F::HasAndEq) {
                    c & b
                } else if s.has(F::HasXorEq) {
                    c ^ b
                } else {
                    b
                };
                self.set_cc(r);
            }
            Op::CCFlagP | Op::CompRegisters => {
                let (a, b) = (v(0), v(1));
                let unsigned = s.has(F::OptIu);
                let c = if s.has(F::HasEq) {
                    a == b
                } else if s.has(F::HasLe) {
                    if unsigned {
                        a <= b
                    } else {
                        (a as i32) <= (b as i32)
                    }
                } else if unsigned {
                    a < b
                } else {
                    (a as i32) < (b as i32)
                };
                self.set_cc(c);
                if s.op == Op::CompRegisters {
                    let d = sub32(a, b);
                    self.flag_zn32(d.value);
                    self.flag_ac0(d.carry);
                }
            }
            Op::CompAccumulators => {
                let (a0, a1) = (Self::acc(rd, 0), Self::acc(rd, 1));
                let c = if s.has(F::HasEq) {
                    a0 == a1
                } else if s.has(F::HasLe) {
                    a0 <= a1
                } else {
                    a0 < a1
                };
                self.set_cc(c);
                let d = a0 - a1;
                self.set_bits(AZ | AN, zn40(d));
                self.flag_ac0(((a0 as u64) & 0xff_ffff_ffff) >= ((a1 as u64) & 0xff_ffff_ffff));
            }
            // ---- event management (pp. 8-142 to 8-144) ----
            Op::IMaskMv => {
                if s.has(F::StartsCli) {
                    // "clearing the IMASK register to all zeros" (p. 8-142); the CEC's levels
                    // 0 to 4 are enabled by its logic, not by stored bits.
                    // CLI saves the whole register (the corpus: usb/dcache_flush_range case 15,
                    // IMASK 0x8001f saved and restored).
                    self.wop(o(0), rd.imask);
                    self.regs.imask = 0;
                } else {
                    // STI stores the whole register (the PRM defines bits 15:5 and leaves the
                    // rest reserved; the corpus records the written value read back:
                    // rt/osal_interrupts_restore case 2, IMASK = 0x5b26fa27 after STI).
                    self.regs.imask = v(0);
                }
            }
            Op::Mode => return Ok(Ctl::Halt(HaltReason::Emulation)),
            Op::Raise => {
                let n = v(0) & 0xf;
                if s.has(F::StartsExcpt) {
                    self.regs.pc = next;
                    return Err(exc(ExcCause::Excpt(n as u8), pc));
                }
                // The model line the reference boot emulator logs for every RAISE (its `raise`
                // callback).
                // observed: both golden scenarios' `mmr.log` have `raise 15` at the reset
                // hand-over (`tests/interp_step.rs`).
                if self.hooks.mmr.is_some() {
                    self.mmr_hook(cpu_api::MmrEvent::Line(&format!("raise {n}")));
                }
                if matches!(n, 1 | 2 | 5..=15) {
                    self.regs.ilat |= 1 << n;
                }
            }
            // ---- stack (pp. 8-145 to 8-154) ----
            Op::Linkage => {
                if s.has(F::StartsLink) {
                    let sp = rd.sp;
                    let frame = v(0);
                    self.store(bus, pc, sp.wrapping_sub(4), Width::B4, u64::from(rd.rets))?;
                    self.store(bus, pc, sp.wrapping_sub(8), Width::B4, u64::from(rd.fp))?;
                    let fp = sp.wrapping_sub(8);
                    self.regs.fp = fp;
                    self.regs.sp = fp.wrapping_sub(frame);
                } else {
                    let sp = rd.fp;
                    let fp = self.load(bus, pc, sp, Width::B4)? as u32;
                    let rets = self.load(bus, pc, sp.wrapping_add(4), Width::B4)? as u32;
                    self.regs.fp = fp;
                    self.regs.rets = rets;
                    self.regs.sp = sp.wrapping_add(8);
                }
            }
            Op::Pop => {
                let sp = rd.sp;
                let x = self.load(bus, pc, sp, Width::B4)? as u32;
                self.regs.sp = sp.wrapping_add(4);
                self.wop(o(0), x);
            }
            Op::Push => {
                let sp = rd.sp.wrapping_sub(4);
                let x = v(0);
                self.store(bus, pc, sp, Width::B4, u64::from(x))?;
                self.regs.sp = sp;
            }
            Op::PushPopMul16 => self.exec_push_pop_multiple(bus, rd, pc, s)?,
            // ---- synchronization (pp. 8-155 to 8-162) ----
            Op::CacheCtrl => {
                let a = self.val(rd, pc, o(0));
                if let Some(t) = self.timing.as_deref_mut() {
                    // The timed translator's pricing (`static_timing`) takes the cost here; the
                    // model's own adds it after the instruction.
                    let c = t.cache_op(s, a);
                    if self.static_timing && crate::translate::timed::EXACT_DATA {
                        self.timed_extra += c;
                    }
                }
                if self.dc_on {
                    self.dc_cache_op(bus, s, pc, a);
                }
                if s.has(F::HasIncr) {
                    let r2 = a.wrapping_add(32);
                    self.wop(o(0), r2);
                }
            }
            Op::Sync => {
                if s.has(F::IsIdle) {
                    return Ok(Ctl::Idle);
                }
                if s.has(F::StartsStiIdle) {
                    self.regs.imask = v(0);
                    return Ok(Ctl::Idle);
                }
            }
            Op::SyncExcl => self.excl = None,
            Op::Nop | Op::Nop32 | Op::DisAlignExcept => {}
            Op::TestSet => {
                let a = v(0);
                let b = self.load(bus, pc, a, Width::B1)?;
                self.store(bus, pc, a, Width::B1, b | 0x80)?;
                self.set_cc(b == 0);
            }
            // ---- load immediate (pp. 8-163 to 8-168) ----
            Op::LdImmToAx => {
                let n = if matches!(o(0), Operand::Acc(1)) {
                    1
                } else {
                    0
                };
                self.set_acc(n, 0);
            }
            Op::LdImmToAxDual => {
                self.regs.a0 = 0;
                self.regs.a1 = 0;
            }
            Op::LdImmToAxW | Op::LdImmToAxX | Op::LdImmToDregHL | Op::LdImmToReg => {
                let x = v(1);
                self.wop(o(0), x);
            }
            // ---- loads and stores (pp. 8-169 to 8-203) ----
            Op::LdM08bitToDreg
            | Op::LdM16bitToDreg
            | Op::LdM16bitToDregH
            | Op::LdM16bitToDregL
            | Op::LdM32bitToDreg
            | Op::LdM32bitToPreg
            | Op::LdX08bitToDreg
            | Op::LdX16bitToDreg
            | Op::LdX16bitToDregH
            | Op::LdX16bitToDregL
            | Op::LdX32bitToDreg => self.exec_load(bus, rd, pc, s, t)?,
            Op::StDregHToM16bit
            | Op::StDregLToM16bit
            | Op::StDregToM08bit
            | Op::StDregToM32bit
            | Op::StPregToM32bit
            | Op::StDregHToX16bit
            | Op::StDregLToX16bit
            | Op::StDregToX08bit
            | Op::StDregToX32bit => self.exec_store(bus, rd, pc, s, t)?,
            // ---- pack (pp. 8-185 to 8-189) ----
            Op::BytePack => {
                let r = video::bytepack(v(1), v(2));
                self.wop(o(0), r);
            }
            Op::ByteUnPack => {
                let (l, h) = self.pair(rd, o(2), s.has(F::OptParenR));
                let (d_lo, d_hi) = video::byteunpack(video::bytes(l, h, rd.i[0]));
                self.wop(o(0), d_hi);
                self.wop(o(1), d_lo);
            }
            Op::Pack16Vec => {
                let r = shift::pack(lo(v(1)), lo(v(2)));
                self.wop(o(0), r);
            }
            // ---- specialized compute (pp. 8-204 to 8-242) ----
            Op::ShiftExpAdj32 => {
                let thr = lo(v(2));
                let x = v(1);
                let sb = match o(1) {
                    Operand::Reg(_) if s.has(F::OptV) => {
                        shift::signbits16(hi(x)).min(shift::signbits16(lo(x)))
                    }
                    Operand::Reg(_) => shift::signbits32(x),
                    _ => shift::signbits16(lo(x)),
                };
                self.wop(o(0), u32::from(shift::expadj(sb, thr)));
            }
            Op::AddSubRnd12 | Op::AddSubRnd20 => {
                let (a, b) = (i64::from(v(1) as i32), i64::from(v(2) as i32));
                let (a, b) = if s.op == Op::AddSubRnd12 {
                    (a << 4, b << 4)
                } else {
                    (a >> 4, b >> 4)
                };
                let sum = if s.has(F::HasPlus) { a + b } else { a - b };
                let (r, ov) = sat16(round_at(i128::from(sum), 16, true) as i64);
                self.wop(o(0), u32::from(r));
                self.flag_zn16(r);
                self.flag_v(ov);
            }
            Op::Divide => {
                let d = v(0);
                let y = lo(v(1));
                if s.has(F::StartsDivs) {
                    let aq = (d >> 31) ^ u32::from(y >> 15);
                    self.wop(o(0), (d << 1) | aq);
                    self.set_bits(AQ, if aq != 0 { AQ } else { 0 });
                } else {
                    let aq = rd.astat & AQ != 0;
                    let h = hi(d);
                    let r = if aq {
                        h.wrapping_add(y)
                    } else {
                        h.wrapping_sub(y)
                    };
                    let aq_new = ((r >> 15) ^ (y >> 15)) & 1 != 0;
                    let nd = ((u32::from(r) << 16) | u32::from(lo(d))) << 1 | u32::from(!aq_new);
                    self.wop(o(0), nd);
                    self.set_bits(AQ, if aq_new { AQ } else { 0 });
                }
            }
            Op::Bxor => {
                let c = shift::parity40(rd.a0 & rd.a1) ^ self.cc(rd);
                self.set_cc(c);
                self.wop(o(0), u32::from(c));
            }
            Op::BxorShiftNf => {
                let bit = shift::parity40(rd.a0 & rd.a1) ^ self.cc(rd);
                self.regs.a0 = ((rd.a0 << 1) | u64::from(bit)) & 0xff_ffff_ffff;
            }
            Op::BxorNf => {
                // `bxorshift (A0, Dreg)` shifts A0 left one place before the XOR reduction
                // (pp. 8-214, 8-215, Figure 8-36; BXOR_NF description, p. 8-220): CC is the
                // parity of the shifted A0 AND Dreg. `bxor (A0, Dreg)` reduces A0 as it is.
                let shifted = s.has(F::HasBxorshift);
                let a0 = if shifted {
                    (rd.a0 << 1) & 0xff_ffff_ffff
                } else {
                    rd.a0
                };
                let c = shift::parity40(a0 & u64::from(v(1)));
                if shifted {
                    self.regs.a0 = a0;
                }
                self.set_cc(c);
                self.wop(o(0), u32::from(c));
            }
            Op::AddClip => {
                let (bl, bh) = self.pair(rd, o(2), false);
                let b = video::bytes(bl, bh, rd.i[1]);
                let (al, ah) = self.pair(rd, o(1), false);
                let halves = if s.has(F::OptParenR) { ah } else { al };
                let r = video::byteop3p(halves, b, s.has(F::OptHi));
                self.wop(o(0), r);
            }
            Op::AddSub4x8 => {
                let (a, b) = self.video_sources(rd, o(2), o(3), s.has(F::OptParenR));
                let (r0, r1) = if s.has(F::Has16p) {
                    video::byteop16p(a, b)
                } else {
                    video::byteop16m(a, b)
                };
                self.wop(o(1), r0);
                self.wop(o(0), r1);
            }
            Op::ShiftAlign => {
                let n = if s.has(F::HasAlign8) {
                    8
                } else if s.has(F::HasAlign16) {
                    16
                } else {
                    24
                };
                let r = shift::align(v(1), v(2), n);
                self.wop(o(0), r);
            }
            Op::Avg4x8Vec => {
                let (a, b) = self.video_sources(rd, o(1), o(2), s.has(F::OptCommaR));
                let r = video::byteop2p(
                    a,
                    b,
                    s.has(F::HasParenT),
                    s.has(F::HasRndh) || s.has(F::HasParenTh),
                );
                self.wop(o(0), r);
            }
            Op::Avg8Vec => {
                let (a, b) = self.video_sources(rd, o(1), o(2), s.has(F::OptLetterR));
                let r = video::byteop1p(a, b, s.has(F::HasParenT));
                self.wop(o(0), r);
            }
            Op::AddAccHalf => {
                let sum = |acc: u64| (sx16(lo(acc as u32)) + sx16(hi(acc as u32))) as u32;
                self.wop(o(0), sum(rd.a1));
                self.wop(o(1), sum(rd.a0));
            }
            Op::Sad8Vec => {
                let (a, b) = self.video_sources(rd, o(0), o(1), s.has(F::OptParenR));
                let (a0, a1) = video::saa(a, b, rd.a0, rd.a1);
                self.regs.a0 = a0;
                self.regs.a1 = a1;
            }
            Op::AddOnSign => {
                let r = video::add_on_sign(lo(v(2)), lo(v(4)), lo(v(3)), lo(v(5)));
                self.wop(o(0), u32::from(r));
                self.wop(o(1), u32::from(r));
            }
            Op::ShiftDualVitMax => {
                let (r, a0) = shift::vit_max_dual(v(1), v(2), rd.a0, s.has(F::OptAsr));
                self.wop(o(0), r);
                self.regs.a0 = a0;
            }
            Op::ShiftVitMax => {
                let (r, a0) = shift::vit_max(v(1), rd.a0, s.has(F::OptAsr));
                self.wop(o(0), u32::from(r));
                self.regs.a0 = a0;
            }
            // MAC-syntax operations never arrive here (handled above); listed for completeness.
            Op::Mac16
            | Op::Mac16WithMv
            | Op::Mac32
            | Op::Mac32WithMv
            | Op::Mac32Cmplx
            | Op::Mac32CmplxWithMv
            | Op::Mac32CmplxWithMvN
            | Op::Mult16
            | Op::Mult32
            | Op::ParaMac16AndMac16
            | Op::ParaMac16AndMac16WithMv
            | Op::ParaMac16WithMvAndMac16
            | Op::ParaMac16WithMvAndMac16WithMv
            | Op::ParaMac16AndMv
            | Op::ParaMac16WithMvAndMv
            | Op::ParaMult16AndMult16
            | Op::ParaMvAndMac16
            | Op::ParaMvAndMac16WithMv
            | Op::MvA0ToDregE
            | Op::MvA0ToDregL
            | Op::MvA1ToDregH
            | Op::MvA1ToDregO
            | Op::MvAxToDreg
            | Op::ParaMvA1ToDregHwithMvA0ToDregL
            | Op::ParaMvA1ToDregOwithMvA0ToDregE => {
                return Err(exc(ExcCause::UndefinedInstruction, pc));
            }
        }
        Ok(Ctl::Fall)
    }

    /// A register pair operand as (low, high) registers; `rev` swaps them ((r) option).
    fn pair(&self, rd: &Regs, o: Operand, rev: bool) -> (u32, u32) {
        let Operand::Pair(r) = o else {
            return (0, 0);
        };
        let n = r.num() as usize;
        let (l, h) = (rd.r[n], rd.r[n + 1]);
        if rev {
            (h, l)
        } else {
            (l, h)
        }
    }

    /// The aligned byte vectors of two pair operands (I0 aligns the first, I1 the second);
    /// (r) reverses the source order.
    fn video_sources(&self, rd: &Regs, a: Operand, b: Operand, rev: bool) -> ([u8; 4], [u8; 4]) {
        let (al, ah) = self.pair(rd, a, false);
        let (bl, bh) = self.pair(rd, b, false);
        let va = video::bytes(al, ah, rd.i[0]);
        let vb = video::bytes(bl, bh, rd.i[1]);
        if rev {
            (vb, va)
        } else {
            (va, vb)
        }
    }

    fn target(&self, rd: &Regs, pc: u32, t: Target) -> u32 {
        match t {
            Target::PcRel(off) => pc.wrapping_add(off as u32),
            Target::Abs(a) => a,
            Target::Reg(r) => self.rreg(rd, r),
            Target::PcPlusReg(r) => pc.wrapping_add(self.rreg(rd, r)),
        }
    }

    /// A shift magnitude operand: a register's low half (six bits, signed) or an immediate.
    fn shift_amount(&self, rd: &Regs, pc: u32, o: Operand) -> i32 {
        match o {
            Operand::Imm(v) => v as i32,
            other => shift::magnitude6(self.val(rd, pc, other)),
        }
    }

    /// The signed shift amount of a shift row: `ashift x by y` uses the register magnitude;
    /// the immediate forms carry the operator text and the magnitude in operands `k` and `k+1`.
    fn shift_dir_amount(&self, rd: &Regs, pc: u32, s: &Slot, k: usize) -> i32 {
        if s.has(F::HasBy) {
            return self.shift_amount(rd, pc, s.operands[k].unwrap_or(Operand::Imm(0)));
        }
        let op = match s.operands[k] {
            Some(Operand::Text(x)) => x,
            _ => "<<",
        };
        let m = match s.operands[k + 1] {
            Some(Operand::Imm(v)) => v as i32,
            _ => 0,
        };
        if op.starts_with(">>") {
            -m
        } else {
            m
        }
    }

    fn exec_shift32(&mut self, rd: &Regs, pc: u32, s: &Slot) {
        let o = |n: usize| s.operands[n].unwrap_or(Operand::Imm(0));
        let arith = s.op == Op::AShift32;
        if s.has(F::HasAshrEq) || s.has(F::HasShrEq) || s.has(F::HasShlEq) {
            // Two-operand forms (ALU2op, Logi2Op): a register magnitude uses the whole
            // register, 32 and above giving 0 (p. 2-34) for `>>=` and `<<=`, and the sign
            // fill for `>>>=` (AShift32 table, p. 8-111: 0x00000000 for a positive input,
            // 0xFFFFFFFF for a negative one); an immediate is 0 to 31.
            let x = self.val(rd, pc, o(0));
            let (n, big) = match o(1) {
                Operand::Imm(v) => (v as i32, false),
                other => {
                    let m = self.val(rd, pc, other);
                    (m.min(32) as i32, m >= 32)
                }
            };
            let left = s.has(F::HasShlEq);
            let (r, ov) = if big && s.has(F::HasAshrEq) {
                (((x as i32) >> 31) as u32, false)
            } else if big {
                (0, left && x != 0)
            } else if left {
                if arith {
                    shift::ashift32(x, n, false)
                } else {
                    (shift::lshift32(x, n), false)
                }
            } else if arith {
                shift::ashift32(x, -n, false)
            } else {
                (shift::lshift32(x, -n), false)
            };
            self.wop(o(0), r);
            self.flag_zn32(r);
            self.flag_v(if arith { ov } else { false });
            return;
        }
        let x = self.val(rd, pc, o(1));
        let n = self.shift_dir_amount(rd, pc, s, 2);
        let sat = s
            .operands()
            .any(|x| matches!(x, Operand::Text(x) if x.contains("(s")))
            || s.has(F::EndsSat);
        let (r, ov) = if arith {
            shift::ashift32(x, n, sat)
        } else {
            (shift::lshift32(x, n), false)
        };
        self.wop(o(0), r);
        self.flag_zn32(r);
        self.flag_v(if arith { ov } else { false });
    }

    fn exec_shift16(&mut self, rd: &Regs, pc: u32, s: &Slot) {
        let o = |n: usize| s.operands[n].unwrap_or(Operand::Imm(0));
        let arith = matches!(s.op, Op::AShift16 | Op::AShift16Vec);
        let vec = matches!(s.op, Op::AShift16Vec | Op::LShift16Vec);
        let sat = s.has(F::HasSat) || s.has(F::HasCommaS);
        let n = self.shift_dir_amount(rd, pc, s, 2);
        let x = self.val(rd, pc, o(1));
        let one = |v: u16| -> (u16, bool) {
            if arith {
                shift::ashift16(v, n, sat)
            } else {
                (shift::lshift16(v, n), false)
            }
        };
        if vec {
            let (h, ho) = one(hi(x));
            let (l, lo_o) = one(lo(x));
            let r = shift::pack(h, l);
            self.wop(o(0), r);
            self.flag_zn16_any(&[h, l]);
            self.flag_v(arith && (ho || lo_o));
        } else {
            let (r, ov) = one(lo(x));
            self.wop(o(0), u32::from(r));
            self.flag_zn16(r);
            self.flag_v(arith && ov);
        }
    }

    fn exec_vec16(&mut self, rd: &Regs, pc: u32, s: &Slot) {
        let o = |n: usize| s.operands[n].unwrap_or(Operand::Imm(0));
        let v = |n: usize| self.val(rd, pc, o(n));
        let text = |n: usize| match o(n) {
            Operand::Text(x) => x,
            _ => "",
        };
        let apply = |op: char, a: u16, b: u16| -> (Arith<u16>, i64) {
            if op == '+' {
                (add16(a, b), i64::from(a as i16) + i64::from(b as i16))
            } else {
                (sub16(a, b), i64::from(a as i16) - i64::from(b as i16))
            }
        };
        if s.has(F::HasQuad) {
            // Quad form: {0} = {1} op_a {2}, {3} = {1} op_b {2} with SXA options.
            let opts = text(4);
            let (a, b) = (v(1), v(2));
            let (oh1, ol1, oh2, ol2) = if s.has(F::HasQuadPpmm) {
                ('+', '+', '-', '-')
            } else {
                ('+', '-', '-', '+')
            };
            let sat = opts.contains("(s") || opts.contains("sco");
            let scale = |x: i64| {
                if opts.contains("asr") {
                    x >> 1
                } else if opts.contains("asl") {
                    x << 1
                } else {
                    x
                }
            };
            let fin = |(r, exact): (Arith<u16>, i64)| -> (u16, bool) {
                let e = scale(exact);
                let (sv, so) = sat16(e);
                if sat {
                    (sv, so)
                } else {
                    (e as u16, r.overflow || so)
                }
            };
            let (h1, o1) = fin(apply(oh1, hi(a), hi(b)));
            let (l1, o2) = fin(apply(ol1, lo(a), lo(b)));
            let (h2, o3) = fin(apply(oh2, hi(a), hi(b)));
            let (l2, o4) = fin(apply(ol2, lo(a), lo(b)));
            let cross = opts.contains("co");
            let (r1, r2) = if cross {
                (shift::pack(l1, h1), shift::pack(l2, h2))
            } else {
                (shift::pack(h1, l1), shift::pack(h2, l2))
            };
            self.wop(o(0), r1);
            self.wop(o(3), r2);
            self.flag_zn16_any(&[h1, l1, h2, l2]);
            self.flag_v(o1 || o2 || o3 || o4);
            return;
        }
        // Dual form: {0} = {1} AOPL {3}{4}.
        let ops = text(2);
        let opts = text(4);
        let (a, b) = (v(1), v(3));
        let oh = ops.chars().next().unwrap_or('+');
        let ol = ops.chars().nth(2).unwrap_or('+');
        let sat = opts.contains("(s") || opts.contains("sco");
        let (rh, eh) = apply(oh, hi(a), hi(b));
        let (rl, el) = apply(ol, lo(a), lo(b));
        let (h, l) = if sat {
            (
                if rh.overflow { sat16(eh).0 } else { rh.value },
                if rl.overflow { sat16(el).0 } else { rl.value },
            )
        } else {
            (rh.value, rl.value)
        };
        let r = if opts.contains("co") {
            shift::pack(l, h)
        } else {
            shift::pack(h, l)
        };
        self.wop(o(0), r);
        self.flag_zn16_any(&[h, l]);
        self.flag_ac0(rl.carry);
        self.flag_ac1(rh.carry);
        self.flag_v(rh.overflow || rl.overflow);
    }

    fn exec_lsetup(&mut self, bus: &mut dyn Bus, rd: &Regs, pc: u32, s: &Slot) -> R<Ctl> {
        let Flow::LoopSetup { lc, top, bottom } = s.flow else {
            return Ok(Ctl::Fall);
        };
        let unit = usize::from(lc);
        // A start offset of 0 (the Blackfin+ forms without a start label) means the
        // instruction after the LSETUP (p. 8-132: "If a start address is not specified ...").
        let top_addr = if top == 0 {
            pc.wrapping_add(4)
        } else {
            pc.wrapping_add(top as u32)
        };
        let bottom_addr = pc.wrapping_add(bottom as u32);
        let count = match s.operands[3] {
            Some(Operand::Reg(p)) => {
                let x = self.rreg(rd, p);
                if s.has(F::HasShr1) {
                    x >> 1
                } else {
                    x
                }
            }
            Some(Operand::Imm(v)) => v as u32,
            _ => rd.lc[unit],
        };
        self.regs.lt[unit] = top_addr;
        self.regs.lb[unit] = bottom_addr;
        self.regs.lc[unit] = count;
        let skip = (s.has(F::StartsLsetupz) && count == 0)
            || (s.has(F::StartsLsetuplez) && (count as i32) <= 0);
        if self.static_timing && crate::translate::timed::EXACT_DATA && !skip {
            // The timed translator's blocks cannot see the loop's run-time costs: its exact
            // pricing has the model give them here, where the count is known.
            if let Some(t) = self.timing.as_deref_mut() {
                let soff = crate::timing::pipe::loop_setup_soff(s);
                self.timed_extra += t.lsetup_cost(top_addr, bottom_addr, count, soff);
            }
        }
        if skip && self.step_ctl.is_some() {
            // With a step controller the skip goes through the bottom, as the PRM describes
            // the hardware (p. 8-132: the LSB of LTn marks a zero-count LSETUPZ that commits,
            // for an interrupt in the loop; the end of the loop clears it): the core branches
            // to the bottom with the mark set, the bottom gets its own controller call and is
            // not executed (`Interp::zero_skip`).
            // observed: the reference boot emulator spends a step at the
            // bottom (the ZSKIP branch of the reference emulator's instruction specification);
            // without it `hold_ui3/orig` counted 353 steps fewer.
            self.regs.lt[unit] |= 1;
            return Ok(Ctl::Branch(bottom_addr));
        }
        if skip {
            // The loop is skipped (p. 8-132): continue after the bottom instruction.
            let hw0 = self.fetch_parcel(bus, pc, bottom_addr, Width::B2)? as u16;
            let after = bottom_addr.wrapping_add(u32::from(parcel_len(hw0)));
            return Ok(Ctl::Branch(after));
        }
        Ok(Ctl::Fall)
    }

    fn exec_push_pop_multiple(&mut self, bus: &mut dyn Bus, rd: &Regs, pc: u32, s: &Slot) -> R<()> {
        let mut dr = None;
        let mut pr = None;
        for o in s.operands() {
            match *o {
                Operand::DRange(n) => dr = Some(n),
                Operand::PRange(n) => pr = Some(n),
                _ => {}
            }
        }
        if s.has(F::StartsPush) {
            // The push saves the lowest-indexed register first and advances to the highest, the
            // D registers before the P registers, so the highest P register ends at SP
            // (p. 8-151, Figure 8-16); the reference emulator agrees (`stack.s`).
            let mut sp = rd.sp;
            if let Some(n) = dr {
                for k in n..8 {
                    sp = sp.wrapping_sub(4);
                    self.store(bus, pc, sp, Width::B4, u64::from(rd.r[usize::from(k)]))?;
                    self.regs.sp = sp;
                }
            }
            if let Some(n) = pr {
                for k in n..6 {
                    sp = sp.wrapping_sub(4);
                    self.store(bus, pc, sp, Width::B4, u64::from(rd.p[usize::from(k)]))?;
                    self.regs.sp = sp;
                }
            }
        } else {
            // The pop restores the highest-indexed register first (p. 8-151).
            let mut sp = rd.sp;
            if let Some(n) = pr {
                for k in (n..6).rev() {
                    let x = self.load(bus, pc, sp, Width::B4)? as u32;
                    self.regs.p[usize::from(k)] = x;
                    sp = sp.wrapping_add(4);
                    self.regs.sp = sp;
                }
            }
            if let Some(n) = dr {
                for k in (n..8).rev() {
                    let x = self.load(bus, pc, sp, Width::B4)? as u32;
                    self.regs.r[usize::from(k)] = x;
                    sp = sp.wrapping_add(4);
                    self.regs.sp = sp;
                }
            }
        }
        Ok(())
    }

    /// Resolve the address of a load/store row and the pointer post-modify it performs.
    /// Returns (address, Some((pointer operand, new value))).
    fn address(
        &self,
        rd: &Regs,
        pc: u32,
        s: &Slot,
        t: &'static str,
        width: u32,
    ) -> (u32, Option<(Operand, u32)>) {
        let o = |n: usize| s.operands[n].unwrap_or(Operand::Imm(0));
        let v = |n: usize| self.val(rd, pc, o(n));
        let post = |ptr: Operand, delta: i32| -> (u32, Option<(Operand, u32)>) {
            let base = self.val(rd, pc, ptr);
            let newv = match ptr {
                Operand::Reg(r) if r.is_ireg() => {
                    let n = r.num() as usize;
                    dag::modify(base, delta, rd.l[n], rd.b[n])
                }
                _ => base.wrapping_add(delta as u32),
            };
            (base, Some((ptr, newv)))
        };
        match addr_form_static(t).unwrap_or(Addr::Plain(0)) {
            Addr::Plain(k) => (v(k), None),
            Addr::Post(k, inc) => post(o(k), if inc { width as i32 } else { -(width as i32) }),
            Addr::PostReg(k, m) => post(o(k), v(m) as i32),
            Addr::Offset(k, m) => (v(k).wrapping_add(v(m)), None),
            Addr::FpMinus(m) => (rd.fp.wrapping_sub(v(m)), None),
            Addr::Push => (
                rd.sp.wrapping_sub(4),
                Some((Operand::Reg(Reg::Sp), rd.sp.wrapping_sub(4))),
            ),
            Addr::Pop => (rd.sp, Some((Operand::Reg(Reg::Sp), rd.sp.wrapping_add(4)))),
        }
    }

    fn exec_load(
        &mut self,
        bus: &mut dyn Bus,
        rd: &Regs,
        pc: u32,
        s: &Slot,
        t: &'static str,
    ) -> R<()> {
        let width = s.mem.map(|m| u32::from(m.width)).unwrap_or(4);
        let (addr, post) = self.address(rd, pc, s, t, width);
        let raw = self.load(bus, pc, addr, width_of(width as u8))? as u32;
        let dest = s.operands[0].unwrap_or(Operand::Imm(0));
        let signed = s.has(F::HasParenX);
        let value = match (width, signed) {
            (1, true) => (raw as u8) as i8 as i32 as u32,
            (2, true) => sx16(raw as u16) as u32,
            _ => raw,
        };
        if matches!(
            s.op,
            Op::LdX08bitToDreg
                | Op::LdX16bitToDreg
                | Op::LdX16bitToDregH
                | Op::LdX16bitToDregL
                | Op::LdX32bitToDreg
        ) {
            self.excl = Some(addr);
        }
        self.wop(dest, value);
        if let Some((ptr, nv)) = post {
            self.wop(ptr, nv);
        }
        Ok(())
    }

    fn exec_store(
        &mut self,
        bus: &mut dyn Bus,
        rd: &Regs,
        pc: u32,
        s: &Slot,
        t: &'static str,
    ) -> R<()> {
        let width = s.mem.map(|m| u32::from(m.width)).unwrap_or(4);
        let (addr, post) = self.address(rd, pc, s, t, width);
        let n = s.operands().count();
        let src = s.operands[n - 1].unwrap_or(Operand::Imm(0));
        let value = self.val(rd, pc, src);
        let excl = matches!(
            s.op,
            Op::StDregHToX16bit | Op::StDregLToX16bit | Op::StDregToX08bit | Op::StDregToX32bit
        );
        if excl {
            let ok = self.excl == Some(addr);
            if ok {
                self.store(bus, pc, addr, width_of(width as u8), u64::from(value))?;
                self.excl = None;
            }
            self.set_cc(ok);
            return Ok(());
        }
        self.store(bus, pc, addr, width_of(width as u8), u64::from(value))?;
        if let Some((ptr, nv)) = post {
            self.wop(ptr, nv);
        }
        Ok(())
    }

    /// The Dsp32Mac / Dsp32Mult operations from the encoding fields (Figure 8-90 / 8-91).
    fn exec_mac(&mut self, rd: &Regs, kind: MacKind, w: u32) {
        let (src0, src1) = (rd.r[((w >> 3) & 7) as usize], rd.r[(w & 7) as usize]);
        apply_mac(&mut self.regs, src0, src1, rd.a0, rd.a1, kind, w);
    }
}

/// One Dsp32Mac / Dsp32Mult slot (Figure 8-90 / 8-91, pp. 8-52 to 8-93 and 8-285 to 8-289)
/// applied to the register file `r`: `src0`, `src1`, `a0` and `a1` are the values the slot
/// reads (the bundle's registers before it, `exec_insn`'s `rd`); the rounding mode, the halves
/// a 16-bit result merges into and the flags are read from `r` itself. `exec_mac` and the
/// translator's `h_mac` both run this one function.
pub(crate) fn apply_mac(
    rf: &mut Regs,
    src0: u32,
    src1: u32,
    a0: u64,
    a1: u64,
    kind: MacKind,
    w: u32,
) {
    let mmod = (w >> 21) & 15;
    let mm = (w >> 20) & 1 != 0;
    let p = (w >> 19) & 1 != 0;
    let w1 = (w >> 18) & 1 != 0;
    let op1 = (w >> 16) & 3;
    let h01 = (w >> 15) & 1;
    let h11 = (w >> 14) & 1;
    let w0 = (w >> 13) & 1 != 0;
    let op0 = (w >> 11) & 3;
    let h00 = (w >> 10) & 1;
    let h10 = (w >> 9) & 1;
    let dst = ((w >> 6) & 7) as usize;
    let half = |x: u32, h: u32| if h == 0 { lo(x) } else { hi(x) };
    let biased = rf.astat & RND_MOD != 0;
    match kind {
        MacKind::Mnop => {}
        MacKind::Trad | MacKind::Mult16 => {
            let mult = kind == MacKind::Mult16;
            let mut a0 = acc_i64(a0);
            let mut a1 = acc_i64(a1);
            let mut any_mac = false;
            let w32 = mmod == mac::MM_W32;
            // Unit 1 then unit 0 (MAC1 the (M) option, p. 2-33).
            let (mut res1, mut res0) = (None, None);
            if mult {
                if w1 {
                    res1 = Some(mac::product16(half(src0, h01), half(src1, h11), mmod, mm));
                }
                if w0 {
                    res0 = Some(mac::product16(
                        half(src0, h00),
                        half(src1, h10),
                        mmod,
                        false,
                    ));
                }
            } else {
                if op1 != 3 {
                    let prod = mac::product16(half(src0, h01), half(src1, h11), mmod, mm);
                    let (r, ov) = mac::accumulate(a1, prod, op1, w32, !mm && mac::unsigned16(mmod));
                    a1 = r;
                    set_acc(rf, 1, r);
                    flag_av(rf, 1, ov);
                    any_mac = true;
                }
                if op0 != 3 {
                    let prod = mac::product16(half(src0, h00), half(src1, h10), mmod, false);
                    let (r, ov) = mac::accumulate(a0, prod, op0, w32, mac::unsigned16(mmod));
                    a0 = r;
                    set_acc(rf, 0, r);
                    flag_av(rf, 0, ov);
                    any_mac = true;
                }
                if w1 {
                    res1 = Some(a1);
                }
                if w0 {
                    res0 = Some(a0);
                }
            }
            let mut sat = false;
            let mut written = [0u32; 2];
            let mut written16 = [0u16; 2];
            let (mut nw, mut nw16) = (0usize, 0usize);
            if let Some(val) = res1 {
                if p {
                    let (r, o) = mac::extract32(val, mmod);
                    rf.r[dst + 1] = r;
                    sat |= o;
                    written[nw] = r;
                    nw += 1;
                } else {
                    let (r, o) = mac::extract16(val, mmod, biased);
                    let cur = rf.r[dst];
                    rf.r[dst] = (cur & 0xffff) | (u32::from(r) << 16);
                    sat |= o;
                    written16[nw16] = r;
                    nw16 += 1;
                }
            }
            if let Some(val) = res0 {
                if p {
                    let (r, o) = mac::extract32(val, mmod);
                    rf.r[dst] = r;
                    sat |= o;
                    written[nw] = r;
                    nw += 1;
                } else {
                    let (r, o) = mac::extract16(val, mmod, biased);
                    let cur = rf.r[dst];
                    rf.r[dst] = (cur & 0xffff_0000) | u32::from(r);
                    sat |= o;
                    written16[nw16] = r;
                    nw16 += 1;
                }
            }
            if res0.is_some() || res1.is_some() {
                flag_v(rf, sat);
                if !any_mac && !mult {
                    // Pure accumulator-to-register moves set AZ/AN (pp. 8-52 to 8-56).
                    if nw > 0 {
                        flag_zn_any(rf, &written[..nw]);
                    } else {
                        flag_zn16_any(rf, &written16[..nw16]);
                    }
                }
            }
        }
        MacKind::Mult32 => {
            if mm {
                let (sat, _) = if p {
                    let prod = mac::product32(src0, src1, mmod);
                    let (r, o) = mac::extract64_from72(prod, mmod);
                    rf.r[dst] = r as u32;
                    rf.r[dst + 1] = (r >> 32) as u32;
                    (o, ())
                } else {
                    // The translator's `h_mult32` calls the same function.
                    let (r, o) = mac::mult32(src0, src1, mmod, biased);
                    rf.r[dst] = r;
                    (o, ())
                };
                flag_v(rf, sat);
                return;
            }
            let out = mac::mac32(a0, a1, src0, src1, w, biased);
            if let Some((a0, a1, ov)) = out.acc {
                rf.a0 = a0;
                rf.a1 = a1;
                flag_av(rf, 0, ov);
            }
            if let Some((lo, hi, sat)) = out.dst {
                rf.r[dst] = lo;
                if let Some(h) = hi {
                    rf.r[dst + 1] = h;
                }
                flag_v(rf, sat);
            }
        }
        MacKind::Cmplx => {
            let is = mmod == 15;
            let (re, im) = mac::cmul(src0, src1, op1, is);
            let (mut vr, mut vi) = (re, im);
            if op0 != 3 {
                let (r0, o0) = mac::accumulate(acc_i64(a0), re, op0, false, false);
                let (r1, o1) = mac::accumulate(acc_i64(a1), im, op0, false, false);
                set_acc(rf, 0, r0);
                set_acc(rf, 1, r1);
                flag_av(rf, 0, o0);
                flag_av(rf, 1, o1);
                vr = r0;
                vi = r1;
            }
            if w0 {
                if p {
                    let (r0, o0) = sat32(vr);
                    let (r1, o1) = sat32(vi);
                    rf.r[dst] = r0;
                    rf.r[dst + 1] = r1;
                    flag_v(rf, o0 || o1);
                } else {
                    let emode = match mmod {
                        14 => mac::MM_T,
                        15 => mac::MM_IS,
                        _ => mac::MM_DEFAULT,
                    };
                    let (r0, o0) = mac::extract16(vr, emode, biased);
                    let (r1, o1) = mac::extract16(vi, emode, biased);
                    let r = shift::pack(r1, r0);
                    rf.r[dst] = r;
                    flag_zn16_any(rf, &[r0, r1]);
                    flag_v(rf, o0 || o1);
                }
            }
        }
    }
}

fn set_acc(r: &mut Regs, n: u8, v: i64) {
    let img = acc_from_i64(v);
    if n == 0 {
        r.a0 = img;
    } else {
        r.a1 = img;
    }
}

fn set_bits(r: &mut Regs, clear: u32, set: u32) {
    r.astat = (r.astat & !clear) | set;
}

fn flag_v(r: &mut Regs, v: bool) {
    set_bits(r, V | V_COPY, if v { V | V_COPY | VS } else { 0 });
}

fn flag_av(r: &mut Regs, n: u8, v: bool) {
    let (b, s) = if n == 0 { (AV0, AV0S) } else { (AV1, AV1S) };
    set_bits(r, b, if v { b | s } else { 0 });
}

fn flag_zn_any(r: &mut Regs, parts: &[u32]) {
    let mut f = 0;
    if parts.contains(&0) {
        f |= AZ;
    }
    if parts.iter().any(|p| *p >> 31 != 0) {
        f |= AN;
    }
    set_bits(r, AZ | AN, f);
}

fn flag_zn16_any(r: &mut Regs, parts: &[u16]) {
    let mut f = 0;
    if parts.contains(&0) {
        f |= AZ;
    }
    if parts.iter().any(|p| *p >> 15 != 0) {
        f |= AN;
    }
    set_bits(r, AZ | AN, f);
}

/// The ASTAT bit of an ASTAT-bit register.
pub(crate) fn astat_bit(r: Reg) -> u32 {
    use Reg::*;
    match r {
        Az => AZ,
        An => AN,
        Ac0Copy => AC0_COPY,
        VCopy => V_COPY,
        Cc => CC,
        Aq => AQ,
        RndMod => RND_MOD,
        Ac0 => AC0,
        Ac1 => AC1,
        Av0 => AV0,
        Av0s => AV0S,
        Av1 => AV1,
        Av1s => AV1S,
        V => super::alu::V,
        Vs => VS,
        _ => 0,
    }
}
