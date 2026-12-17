//! The table engine: encoding rows written as PRM-style bit patterns, compiled once, matched in
//! order; and the top-level dispatch on the first parcel (Multi table, PRM p. 8-326).

use std::sync::OnceLock;

use super::ops::Op;
use super::regs::{Reg, ResSet};
use super::{
    dsp, tables, DecodeError, Flow, Insn, IssueViolation, MemAccess, MemKind, Operand, Rev, Slot,
    Syntax, Target,
};

/// How an operand is built from the pattern's field letters.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Src {
    /// D register from a 3-bit field.
    D(char),
    DL(char),
    DH(char),
    DB(char),
    /// P register (sp and fp included).
    P(char),
    /// P0 to P5 only (PREGP, p. 8-349).
    PP(char),
    I(char),
    M(char),
    /// Register from group and register fields (GDST/GSRC/PUSHREG tables, pp. 8-332, 8-333).
    G(char, char),
    /// Half of a group register (LdImmHalf DST_L / DST_H, p. 8-313).
    GL(char, char),
    GH(char, char),
    /// Signed immediate, shifted left by the second value.
    S(char, u8),
    /// Unsigned immediate, shifted left.
    U(char, u8),
    /// imm5nzs4negpos style: field f, printed value (2^w - f) << s.
    NegNz(char, u8),
    /// Signed PC-relative offset, shifted left.
    Pc(char, u8),
    /// Absolute 32-bit address from a 32-bit field.
    Abs(char),
    /// Fixed operand.
    Fix(Operand),
    /// Option text chosen by the field value; `"!"` marks an invalid value.
    O(char, &'static [&'static str]),
    /// DREG_RANGE / PREG_RANGE.
    DR(char),
    PR(char),
    /// ASTAT bit by its CBIT code.
    Cbit(char),
    /// D register half chosen by a one-bit field: 0 = `.l`, 1 = `.h` (DDST0_HL, DSRC0_HL, p. 8-260).
    Dhl(char, char),
    /// Accumulator half `a<n>.l` / `a<n>.h` chosen by a one-bit field (A0_HL, A1_HL, p. 8-259).
    AccHL(u8, char),
    /// PAIR0 / PAIR1 (p. 8-261): field `00-` = r1:0, `01-` = r3:2, others invalid.
    Pair2(char),
    /// Shift-immediate operator text and magnitude (AHSH4/ASH5/LHSH4/LSH5 tables, pp. 8-306 to
    /// 8-308): field of 6 bits, `w` = 4 or 5 magnitude bits; positive values use `pos`, negative
    /// ones `neg` with the magnitude negated.
    ShOp(char, u8, &'static str, &'static str),
    ShAmt(char, u8),
}

/// Control flow of a row.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fl {
    Seq,
    Jump(usize),
    JumpReg(usize),
    JumpPcReg(usize),
    Call(usize),
    CallReg(usize),
    CallPcReg(usize),
    Cond(usize, bool, bool),
    Ret(Reg),
    Event,
}

/// One encoding row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    pub pat: &'static str,
    pub op: Op,
    pub syn: &'static str,
    pub src: &'static [Src],
    /// Operand indices written (and not read).
    pub w: &'static [u8],
    /// Operand indices read and written.
    pub rw: &'static [u8],
    pub ir: &'static [Reg],
    pub iw: &'static [Reg],
    pub mem: Option<(MemKind, u8, u8)>,
    pub flow: Fl,
    pub astat: Option<ResSet>,
    pub rev: Rev,
    pub s16: bool,
    /// Extra validity test on the raw word.
    pub chk: Option<fn(u64) -> bool>,
    /// Adjustment of the built slot (operand-dependent syntax or effects).
    pub fix: Option<fn(&mut Slot)>,
}

pub(crate) const fn r(pat: &'static str, op: Op, syn: &'static str, src: &'static [Src]) -> Row {
    Row {
        pat,
        op,
        syn,
        src,
        w: &[],
        rw: &[],
        ir: &[],
        iw: &[],
        mem: None,
        flow: Fl::Seq,
        astat: None,
        rev: Rev::Base,
        s16: false,
        chk: None,
        fix: None,
    }
}

impl Row {
    pub(crate) const fn w(mut self, w: &'static [u8]) -> Row {
        self.w = w;
        self
    }
    pub(crate) const fn rw(mut self, rw: &'static [u8]) -> Row {
        self.rw = rw;
        self
    }
    pub(crate) const fn ir(mut self, ir: &'static [Reg]) -> Row {
        self.ir = ir;
        self
    }
    pub(crate) const fn iw(mut self, iw: &'static [Reg]) -> Row {
        self.iw = iw;
        self
    }
    pub(crate) const fn ld(mut self, width: u8) -> Row {
        self.mem = Some((MemKind::Load, width, 1));
        self
    }
    pub(crate) const fn st(mut self, width: u8) -> Row {
        self.mem = Some((MemKind::Store, width, 1));
        self
    }
    pub(crate) const fn mem(mut self, k: MemKind, width: u8, count: u8) -> Row {
        self.mem = Some((k, width, count));
        self
    }
    pub(crate) const fn flow(mut self, f: Fl) -> Row {
        self.flow = f;
        self
    }
    pub(crate) const fn astat(mut self, s: ResSet) -> Row {
        self.astat = Some(s);
        self
    }
    pub(crate) const fn rev(mut self, v: Rev) -> Row {
        self.rev = v;
        self
    }
    pub(crate) const fn s16(mut self) -> Row {
        self.s16 = true;
        self
    }
    pub(crate) const fn chk(mut self, f: fn(u64) -> bool) -> Row {
        self.chk = Some(f);
        self
    }
    pub(crate) const fn fix(mut self, f: fn(&mut Slot)) -> Row {
        self.fix = Some(f);
        self
    }
}

/// A row with its pattern compiled.
pub(crate) struct Compiled {
    pub row: Row,
    pub mask: u64,
    pub bits: u64,
    /// (letter, mask of its bits) in order of first appearance.
    fields: Vec<(char, u64)>,
}

impl Compiled {
    pub(crate) fn new(row: Row, width: u32) -> Compiled {
        let chars: Vec<char> = row
            .pat
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '|'))
            .collect();
        assert_eq!(chars.len() as u32, width, "pattern width: {}", row.pat);
        let (mut mask, mut bits) = (0u64, 0u64);
        let mut fields: Vec<(char, u64)> = Vec::new();
        for (i, c) in chars.iter().enumerate() {
            let bit = 1u64 << (width as usize - 1 - i);
            match c {
                '0' => mask |= bit,
                '1' => {
                    mask |= bit;
                    bits |= bit
                }
                '-' => {}
                c => match fields.iter_mut().find(|(l, _)| l == c) {
                    Some((_, m)) => *m |= bit,
                    None => fields.push((*c, bit)),
                },
            }
        }
        Compiled {
            row,
            mask,
            bits,
            fields,
        }
    }
    pub(crate) fn field(&self, raw: u64, c: char) -> u64 {
        let m = self
            .fields
            .iter()
            .find(|(l, _)| *l == c)
            .map(|(_, m)| *m)
            .unwrap_or_else(|| panic!("field {c} not in pattern {}", self.row.pat));
        let mut v = 0u64;
        let mut b = 63i32;
        while b >= 0 {
            if m & (1u64 << b) != 0 {
                v = (v << 1) | ((raw >> b) & 1);
            }
            b -= 1;
        }
        v
    }
    fn width(&self, c: char) -> u32 {
        self.fields
            .iter()
            .find(|(l, _)| *l == c)
            .map(|(_, m)| m.count_ones())
            .unwrap_or(0)
    }
}

/// A compiled table for one encoding width.
pub(crate) struct Table {
    pub rows: Vec<Compiled>,
}

impl Table {
    pub(crate) fn new(rows: &[Row], width: u32) -> Table {
        Table {
            rows: rows.iter().map(|r| Compiled::new(*r, width)).collect(),
        }
    }
}

fn sext(v: u64, bits: u32) -> i64 {
    let s = 64 - bits;
    ((v << s) as i64) >> s
}

/// Map a group/register field pair to a register (GDST/GSRC tables, p. 8-333).
pub(crate) fn greg(g: u64, r: u64) -> Option<Operand> {
    let r32 = r as u32;
    Some(match g {
        0 => Operand::Reg(Reg::d(r32)),
        1 => Operand::Reg(Reg::p(r32)),
        2 => Operand::Reg(if r < 4 { Reg::i(r32) } else { Reg::m(r32 - 4) }),
        3 => Operand::Reg(if r < 4 { Reg::b(r32) } else { Reg::l(r32 - 4) }),
        4 => match r {
            0 => Operand::Reg(Reg::A0x),
            1 => Operand::Reg(Reg::A0w),
            2 => Operand::Reg(Reg::A1x),
            3 => Operand::Reg(Reg::A1w),
            6 => Operand::Astat,
            7 => Operand::Reg(Reg::Rets),
            _ => return None,
        },
        6 => Operand::Reg(
            [
                Reg::Lc0,
                Reg::Lt0,
                Reg::Lb0,
                Reg::Lc1,
                Reg::Lt1,
                Reg::Lb1,
                Reg::Cycles,
                Reg::Cycles2,
            ][r as usize],
        ),
        7 => Operand::Reg(
            [
                Reg::Usp,
                Reg::Seqstat,
                Reg::Syscfg,
                Reg::Reti,
                Reg::Retx,
                Reg::Retn,
                Reg::Rete,
                Reg::Emudat,
            ][r as usize],
        ),
        _ => return None,
    })
}

/// Build the operand for `s`; `None` means the encoding is invalid.
fn operand(c: &Compiled, raw: u64, s: Src) -> Option<Operand> {
    let f = |l: char| c.field(raw, l);
    Some(match s {
        Src::D(l) => Operand::Reg(Reg::d(f(l) as u32)),
        Src::DL(l) => Operand::Lo(Reg::d(f(l) as u32)),
        Src::DH(l) => Operand::Hi(Reg::d(f(l) as u32)),
        Src::DB(l) => Operand::Byte(Reg::d(f(l) as u32)),
        Src::P(l) => Operand::Reg(Reg::p(f(l) as u32)),
        Src::PP(l) => {
            let v = f(l);
            if v > 5 {
                return None;
            }
            Operand::Reg(Reg::p(v as u32))
        }
        Src::I(l) => Operand::Reg(Reg::i(f(l) as u32)),
        Src::M(l) => Operand::Reg(Reg::m(f(l) as u32)),
        Src::G(g, rr) => greg(f(g), f(rr))?,
        Src::GL(g, rr) | Src::GH(g, rr) => {
            let Operand::Reg(reg) = greg(f(g), f(rr))? else {
                return None;
            };
            if matches!(s, Src::GL(..)) {
                Operand::Lo(reg)
            } else {
                Operand::Hi(reg)
            }
        }
        Src::S(l, sh) => Operand::Imm(sext(f(l), c.width(l)) << sh),
        Src::U(l, sh) => Operand::Imm((f(l) << sh) as i64),
        Src::NegNz(l, sh) => Operand::Imm((((1u64 << c.width(l)) - f(l)) << sh) as i64),
        Src::Pc(l, sh) => Operand::PcRel(sext(f(l), c.width(l)) << sh),
        Src::Abs(l) => Operand::Abs(f(l) as u32),
        Src::Fix(o) => o,
        Src::O(l, t) => {
            let txt = *t.get(f(l) as usize)?;
            if txt == "!" {
                return None;
            }
            Operand::Text(txt)
        }
        Src::DR(l) => Operand::DRange(f(l) as u8),
        Src::PR(l) => {
            let v = f(l);
            if v > 5 {
                return None;
            }
            Operand::PRange(v as u8)
        }
        Src::Cbit(l) => Operand::Reg(Reg::astat_bit(f(l) as u32)?),
        Src::Dhl(l, h) => {
            let r = Reg::d(f(l) as u32);
            if f(h) == 0 {
                Operand::Lo(r)
            } else {
                Operand::Hi(r)
            }
        }
        Src::AccHL(n, h) => {
            let r = if n == 0 { Reg::A0w } else { Reg::A1w };
            if f(h) == 0 {
                Operand::Lo(r)
            } else {
                Operand::Hi(r)
            }
        }
        Src::Pair2(l) => {
            let v = f(l);
            if v & 4 != 0 {
                return None;
            }
            Operand::Pair(Reg::d((v & 2) as u32))
        }
        Src::ShOp(l, w, pos, neg) => {
            let v = sext(f(l), 6);
            if !shift_ok(v, w) {
                return None;
            }
            Operand::Text(if v < 0 { neg } else { pos })
        }
        Src::ShAmt(l, w) => {
            let v = sext(f(l), 6);
            if !shift_ok(v, w) {
                return None;
            }
            Operand::Imm(v.abs())
        }
    })
}

/// A 6-bit shift-immediate field is valid when its value is in -(2^w - 1) ..= 2^w - 1
/// (uimm4nz/uimm5nz and their negpos forms, pp. 8-306 to 8-308).
fn shift_ok(v: i64, w: u8) -> bool {
    let lim = (1i64 << w) - 1;
    (-lim..=lim).contains(&v)
}

/// Add an operand's registers to a resource set.
pub(crate) fn add_operand(set: &mut ResSet, o: Operand) {
    match o {
        Operand::Reg(r) | Operand::Lo(r) | Operand::Hi(r) | Operand::Byte(r) => set.insert(r),
        Operand::Pair(r) => {
            set.insert(r);
            set.insert(Reg::d(r.num() + 1));
        }
        Operand::Acc(n) => *set = set.union(ResSet::acc(u32::from(n))),
        Operand::AccPair => *set = set.union(ResSet::acc(0)).union(ResSet::acc(1)),
        Operand::Astat => *set = set.union(ResSet::astat()),
        Operand::DRange(n) => {
            for k in n..8 {
                set.insert(Reg::d(u32::from(k)));
            }
        }
        Operand::PRange(n) => {
            for k in n..6 {
                set.insert(Reg::p(u32::from(k)));
            }
        }
        _ => {}
    }
}

fn is_partial(o: Operand) -> bool {
    matches!(o, Operand::Lo(_) | Operand::Hi(_) | Operand::Byte(_))
        || matches!(o, Operand::Reg(Reg::A0x | Reg::A0w | Reg::A1x | Reg::A1w))
}

/// Write-side rules shared by every row: a partial register write also reads the register; a
/// written AC0 or V also writes its copy bit (ASTAT bits 2 and 3, PRM p. 1-8); a modified I
/// register reads its L and B registers (circular addressing, p. 6-8).
pub(crate) fn finish_sets(reads: &mut ResSet, writes: &mut ResSet) {
    if writes.contains(Reg::Ac0) {
        writes.insert(Reg::Ac0Copy);
    }
    if writes.contains(Reg::V) {
        writes.insert(Reg::VCopy);
    }
    for n in 0..4 {
        if writes.contains(Reg::i(n)) {
            reads.insert(Reg::l(n));
            reads.insert(Reg::b(n));
        }
    }
}

fn target_of(o: Option<Operand>) -> Target {
    match o {
        Some(Operand::PcRel(v)) => Target::PcRel(v),
        Some(Operand::Abs(a)) => Target::Abs(a),
        Some(Operand::Reg(r)) => Target::Reg(r),
        _ => Target::PcRel(0),
    }
}

/// Build a slot from a matching row; `None` if a field value is invalid.
pub(crate) fn build(c: &Compiled, raw: u64, len: u8, group: &'static str) -> Option<Slot> {
    let row = &c.row;
    if let Some(chk) = row.chk {
        if !chk(raw) {
            return None;
        }
    }
    let mut operands = [None; 8];
    for (i, s) in row.src.iter().enumerate() {
        operands[i] = Some(operand(c, raw, *s)?);
    }
    let mut reads = ResSet::EMPTY;
    let mut writes = ResSet::EMPTY;
    for (i, o) in operands.iter().enumerate() {
        let Some(o) = *o else { continue };
        let iu = i as u8;
        if row.w.contains(&iu) {
            add_operand(&mut writes, o);
            if is_partial(o) {
                add_operand(&mut reads, o);
            }
        } else if row.rw.contains(&iu) {
            add_operand(&mut writes, o);
            add_operand(&mut reads, o);
        } else {
            add_operand(&mut reads, o);
        }
    }
    for r in row.ir {
        reads.insert(*r);
    }
    for r in row.iw {
        writes.insert(*r);
    }
    writes = writes.union(row.astat.unwrap_or_else(|| row.op.astat_writes()));
    finish_sets(&mut reads, &mut writes);
    let flow = match row.flow {
        Fl::Seq => Flow::Seq,
        Fl::Jump(i) => Flow::Jump(target_of(operands[i])),
        Fl::JumpReg(i) => Flow::Jump(target_of(operands[i])),
        Fl::JumpPcReg(i) => match operands[i] {
            Some(Operand::Reg(r)) => Flow::Jump(Target::PcPlusReg(r)),
            _ => return None,
        },
        Fl::Call(i) | Fl::CallReg(i) => Flow::Call(target_of(operands[i])),
        Fl::CallPcReg(i) => match operands[i] {
            Some(Operand::Reg(r)) => Flow::Call(Target::PcPlusReg(r)),
            _ => return None,
        },
        Fl::Cond(i, when_cc, bp) => Flow::CondJump {
            target: target_of(operands[i]),
            when_cc,
            bp,
        },
        Fl::Ret(r) => Flow::Return(r),
        Fl::Event => Flow::Event,
    };
    if let Flow::Call(_) = flow {
        writes.insert(Reg::Rets);
    }
    let mut slot = Slot {
        op: row.op,
        len,
        raw,
        group,
        syntax: Syntax::Template(row.syn),
        operands,
        reads,
        writes,
        mem: row
            .mem
            .map(|(kind, width, count)| MemAccess { kind, width, count }),
        flow,
        timing: row.op.timing(),
        rev: row.rev,
        slot16_ok: row.s16,
        feat: super::Feat::default(),
    };
    if let Some(fix) = row.fix {
        fix(&mut slot);
    }
    Some(slot)
}

/// Match `raw` against a table.
pub(crate) fn lookup(t: &Table, raw: u64, len: u8, group: &'static str) -> Option<Slot> {
    for c in &t.rows {
        if raw & c.mask == c.bits {
            if let Some(s) = build(c, raw, len, group) {
                return Some(s);
            }
        }
    }
    None
}

macro_rules! table {
    ($name:ident, $rows:expr, $w:expr) => {
        pub(crate) fn $name() -> &'static Table {
            static T: OnceLock<Table> = OnceLock::new();
            T.get_or_init(|| Table::new($rows, $w))
        }
    };
}

table!(t16, &tables::t16_rows(), 16);
table!(t32, &tables::t32_rows(), 32);
table!(t64, &tables::t64_rows(), 64);
table!(talu, &tables::alu_rows(), 32);
table!(tshf, &tables::shf_rows(), 32);

/// Decode a 16-bit parcel.
pub(crate) fn decode16(hw: u16) -> Option<Slot> {
    lookup(t16(), u64::from(hw), 2, "16").map(super::feat::resolve)
}

/// Decode a 32-bit word (non multi-issue; the M bit is part of `w`).
pub(crate) fn decode32(w: u32) -> Option<Slot> {
    let w64 = u64::from(w);
    let s = match w >> 28 {
        0xc => match (w >> 25) & 3 {
            0 => dsp::mac(w, false),
            1 => dsp::mac(w, true),
            2 => lookup(talu(), w64, 4, "Dsp32Alu"),
            _ => lookup(tshf(), w64, 4, "Dsp32Shf"),
        },
        0xe => tables::loop_setup(w).or_else(|| lookup(t32(), w64, 4, "32")),
        _ => None,
    };
    s.map(super::feat::resolve)
}

pub(crate) fn decode64(w: u64) -> Option<Slot> {
    lookup(t64(), w, 8, "64").map(super::feat::resolve)
}

fn hw(bytes: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes([
        *bytes.get(2 * i)?,
        *bytes.get(2 * i + 1)?,
    ]))
}

fn single(slot: Slot) -> Insn {
    Insn {
        len: slot.len,
        bundle: false,
        slots: [slot; 3],
        nslots: 1,
        reads: slot.reads,
        writes: slot.writes,
        violations: [None; 4],
        advisories: [None; 4],
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Insn, DecodeError> {
    let h0 = hw(bytes, 0).ok_or(DecodeError::Truncated { need: 2 })?;
    let len = super::parcel_len(h0);
    let need = |n: usize| hw(bytes, n).ok_or(DecodeError::Truncated { need: len });
    match len {
        2 => decode16(h0)
            .map(single)
            .ok_or(DecodeError::Invalid { len: 2 }),
        4 => {
            let w = (u32::from(h0) << 16) | u32::from(need(1)?);
            decode32(w)
                .map(single)
                .ok_or(DecodeError::Invalid { len: 4 })
        }
        _ => {
            let w = (u64::from(h0) << 48)
                | (u64::from(need(1)?) << 32)
                | (u64::from(need(2)?) << 16)
                | u64::from(need(3)?);
            if h0 >> 11 == 0b11011 {
                return decode64(w)
                    .map(single)
                    .ok_or(DecodeError::Invalid { len: 8 });
            }
            let b = bundle(w).ok_or(DecodeError::Invalid { len: 8 })?;
            if b.violations[0].is_some() {
                return Err(DecodeError::IllegalCombination(Box::new(b)));
            }
            Ok(b)
        }
    }
}

/// A multi-issue instruction: SLOTM || SLOT0 || SLOT1 (Multi table p. 8-326).
fn bundle(w: u64) -> Option<Insn> {
    let s32 = decode32((w >> 32) as u32)?;
    let a = decode16((w >> 16) as u16)?;
    let b = decode16(w as u16)?;
    let mut s32 = s32;
    s32.len = 4;
    let mut v = [None; 4];
    let mut adv = [None; 4];
    let (mut nv, mut na) = (0, 0);
    let mut push = |x: IssueViolation| {
        if x.enforced() {
            if nv < 4 {
                v[nv] = Some(x);
                nv += 1;
            }
        } else if na < 4 {
            adv[na] = Some(x);
            na += 1;
        }
    };
    if !s32.op.parallel32() {
        push(IssueViolation::Slot32NotListed);
    }
    for (k, s) in [a, b].iter().enumerate() {
        if !s.slot16_ok {
            push(IssueViolation::Slot16NotListed(k as u8));
        }
    }
    let is_store = |s: &Slot| {
        matches!(
            s.mem,
            Some(MemAccess {
                kind: MemKind::Store,
                ..
            })
        )
    };
    if is_store(&a) && is_store(&b) {
        push(IssueViolation::TwoStores);
    }
    let preg_load = |s: &Slot| {
        matches!(
            s.mem,
            Some(MemAccess {
                kind: MemKind::Load,
                ..
            })
        ) && matches!(s.operands[0], Some(Operand::Reg(r)) if r.is_preg())
    };
    if preg_load(&b) {
        push(IssueViolation::PregLoadSlot);
    }
    let shift = matches!(
        s32.op,
        Op::AShift16
            | Op::AShift16Vec
            | Op::AShift32
            | Op::AShiftAcc
            | Op::LShift16
            | Op::LShift16Vec
            | Op::LShift
            | Op::LShiftA
            | Op::ShiftRot32
            | Op::ShiftRotAcc
    );
    let preg_off_store = |s: &Slot| is_store(s) && matches!(s.group, "16") && s.syntax_has_offset();
    if shift && (preg_off_store(&a) || preg_off_store(&b)) {
        push(IssueViolation::ShiftWithPregOffsetStore);
    }
    if s32.op == Op::Search {
        let p0_load = |s: &Slot| {
            matches!(
                s.mem,
                Some(MemAccess {
                    kind: MemKind::Load,
                    ..
                })
            ) && s.group == "16"
                && !matches!(s.syntax, Syntax::Template(t) if t.contains(" ++ {"))
                && s.operands().any(|o| *o == Operand::Reg(Reg::P0))
        };
        let nop = |s: &Slot| s.op == Op::Nop;
        if !((p0_load(&a) && nop(&b)) || (nop(&a) && p0_load(&b))) {
            push(IssueViolation::SearchCompanions);
        }
    }
    let mut reads = s32.reads.union(a.reads).union(b.reads);
    let writes = s32.writes.union(a.writes).union(b.writes);
    reads = reads.union(ResSet::EMPTY);
    Some(Insn {
        len: 8,
        bundle: true,
        slots: [s32, a, b],
        nslots: 3,
        reads,
        writes,
        violations: v,
        advisories: adv,
    })
}

impl Slot {
    /// True for a store through `[preg + offset]` (LdStII, LdStIIFP).
    fn syntax_has_offset(&self) -> bool {
        matches!(self.syntax, Syntax::Template(t) if t.contains(" + {") || t.contains("fp - "))
            && self.operands().any(|o| matches!(o, Operand::Imm(_)))
    }
}

/// Build a LoopSetup slot (p. 8-130): writes LCx, LTx and LBx.
#[allow(clippy::too_many_arguments)]
pub(crate) fn loop_slot(
    w: u32,
    syn: &'static str,
    operands: [Option<Operand>; 8],
    reads: ResSet,
    lc: Reg,
    lt: Reg,
    lb: Reg,
    c: u32,
    top: i64,
    bottom: i64,
    rev: Rev,
) -> Slot {
    let mut writes = ResSet::EMPTY;
    writes.insert(lc);
    writes.insert(lt);
    writes.insert(lb);
    Slot {
        op: Op::LoopSetup,
        len: 4,
        raw: u64::from(w),
        group: "LoopSetup",
        syntax: Syntax::Template(syn),
        operands,
        reads,
        writes,
        mem: None,
        flow: Flow::LoopSetup {
            lc: c as u8,
            top,
            bottom,
        },
        timing: Op::LoopSetup.timing(),
        rev,
        slot16_ok: false,
        feat: super::Feat::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field letter used twice in a pattern merges the two places into one field; every field
    /// of the PRM figures is contiguous, so a non-contiguous field is a transcription error.
    #[test]
    fn fields_are_contiguous() {
        for (name, t) in [
            ("t16", t16()),
            ("t32", t32()),
            ("t64", t64()),
            ("alu", talu()),
            ("shf", tshf()),
        ] {
            for c in &t.rows {
                for (l, m) in &c.fields {
                    let shifted = m >> m.trailing_zeros();
                    assert!(
                        shifted & (shifted + 1) == 0,
                        "{name}: field {l} of `{}` is split",
                        c.row.pat
                    );
                }
            }
        }
    }
}
