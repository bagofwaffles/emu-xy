//! Dsp32Mac (p. 8-264, Figure 8-90) and Dsp32Mult (p. 8-285, Figure 8-91).
//!
//! 1100 M 0 X MMOD[3:0] MM P W1 OP1[1:0] | H01 H11 W0 OP0[1:0] H00 H10 DST[2:0] SRC0[2:0] SRC1[2:0]
//! with X = 0 for Dsp32Mac and 1 for Dsp32Mult. The MMOD table (p. 8-265) splits Dsp32Mac into
//! TRADMAC (MMOD `0---`, `10--`, `1100`, p. 8-280) and CMPLXMAC (`1101`, `111-`, p. 8-266);
//! Dsp32Mult's table (p. 8-285) covers the 16-bit multiplies (OP1 = OP0 = 00) and the Blackfin+
//! 32-bit forms (OP1 = 01, Rev 2.1). The option tables (MMOD0, MMOD1, MMODE, their MML variants,
//! M32MMOD, M32MMOD1, M32MMOD2, CMODE, NARROWING_CMODE) are transcribed below.

use super::ops::Op;
use super::regs::{Reg, ResSet};
use super::{engine, Flow, Operand, Rev, Slot, Syntax};

/// Which grammar a MAC text follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MacKind {
    /// TRADMAC rows of Dsp32Mac.
    Trad,
    /// 16 x 16 rows of Dsp32Mult.
    Mult16,
    /// 32 x 32 rows of Dsp32Mult (OP1 = 01).
    Mult32,
    /// CMPLXMAC rows of Dsp32Mac.
    Cmplx,
    /// MNOP (NOP32, p. 8-327).
    Mnop,
}

/// The fields a MAC text is produced from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MacText {
    pub kind: MacKind,
    pub word: u32,
}

/// MMOD0 (p. 8-275): accumulate-only modes.
const MMOD0: [Option<&str>; 16] = opts(&[(0, ""), (3, "w32"), (4, "fu"), (8, "is")]);
/// MMOD1 (p. 8-276): modes with extraction to a half register.
const MMOD1: [Option<&str>; 16] = opts(&[
    (0, ""),
    (1, "s2rnd"),
    (2, "t"),
    (4, "fu"),
    (6, "tfu"),
    (8, "is"),
    (9, "iss2"),
    (11, "ih"),
    (12, "iu"),
]);
/// MMODE (p. 8-278): modes with extraction to a whole register.
const MMODE: [Option<&str>; 16] = opts(&[
    (0, ""),
    (1, "s2rnd"),
    (4, "fu"),
    (8, "is"),
    (9, "iss2"),
    (12, "iu"),
]);
/// M32MMOD (p. 8-287).
const M32MMOD: [Option<&str>; 16] = opts(&[
    (0, ""),
    (2, "is"),
    (3, "is,ns"),
    (4, "fu"),
    (6, "iu"),
    (7, "iu,ns"),
    (8, "m"),
    (10, "m,is"),
    (11, "m,is,ns"),
]);
/// M32MMOD1 (p. 8-288): the PRM lists no default (0000), no `fu` and no `m` here.
const M32MMOD1: [Option<&str>; 16] = opts(&[
    (1, "t"),
    (2, "is"),
    (3, "is,ns"),
    (5, "tfu"),
    (6, "iu"),
    (7, "iu,ns"),
    (9, "m,t"),
    (10, "m,is"),
    (11, "m,is,ns"),
]);
/// M32MMOD2 (p. 8-289).
const M32MMOD2: [Option<&str>; 16] = opts(&[
    (0, ""),
    (1, "t"),
    (2, "is"),
    (3, "is,ns"),
    (4, "fu"),
    (5, "tfu"),
    (6, "iu"),
    (7, "iu,ns"),
    (8, "m"),
    (9, "m,t"),
    (10, "m,is"),
    (11, "m,is,ns"),
]);
/// CMODE (p. 8-265) and NARROWING_CMODE (p. 8-280).
const CMODE: [Option<&str>; 16] = opts(&[(13, ""), (15, "is")]);
const NCMODE: [Option<&str>; 16] = opts(&[(13, ""), (14, "t"), (15, "is")]);

const fn opts(list: &[(usize, &'static str)]) -> [Option<&'static str>; 16] {
    let mut t = [None; 16];
    let mut i = 0;
    while i < list.len() {
        t[list[i].0] = Some(list[i].1);
        i += 1;
    }
    t
}

struct F {
    mmod: u32,
    mm: bool,
    p: bool,
    w1: bool,
    op1: u32,
    h01: u32,
    h11: u32,
    w0: bool,
    op0: u32,
    h00: u32,
    h10: u32,
    dst: u32,
    src0: u32,
    src1: u32,
}

fn fields(w: u32) -> F {
    F {
        mmod: (w >> 21) & 15,
        mm: (w >> 20) & 1 != 0,
        p: (w >> 19) & 1 != 0,
        w1: (w >> 18) & 1 != 0,
        op1: (w >> 16) & 3,
        h01: (w >> 15) & 1,
        h11: (w >> 14) & 1,
        w0: (w >> 13) & 1 != 0,
        op0: (w >> 11) & 3,
        h00: (w >> 10) & 1,
        h10: (w >> 9) & 1,
        dst: (w >> 6) & 7,
        src0: (w >> 3) & 7,
        src1: w & 7,
    }
}

/// Decode a Dsp32Mac (`mult` false) or Dsp32Mult (`mult` true) word.
pub(crate) fn mac(w: u32, mult: bool) -> Option<Slot> {
    let f = fields(w);
    if !mult && w & !0x0800_0000 == 0xc003_1800 {
        return Some(slot(
            Op::Nop32,
            MacKind::Mnop,
            w,
            ResSet::EMPTY,
            ResSet::EMPTY,
            [None; 8],
            Rev::Base,
        ));
    }
    if mult {
        match f.op1 {
            0 if f.op0 == 0 => mult16(w, &f),
            1 => mult32(w, &f),
            _ => None,
        }
    } else if f.mmod >= 13 {
        cmplx(w, &f)
    } else {
        trad(w, &f)
    }
}

fn slot(
    op: Op,
    kind: MacKind,
    w: u32,
    reads: ResSet,
    writes: ResSet,
    operands: [Option<Operand>; 8],
    rev: Rev,
) -> Slot {
    let (mut reads, mut writes) = (reads, writes);
    engine::finish_sets(&mut reads, &mut writes);
    Slot {
        op,
        len: 4,
        raw: u64::from(w),
        group: if (w >> 25) & 3 == 0 {
            "Dsp32Mac"
        } else {
            "Dsp32Mult"
        },
        syntax: Syntax::Mac(MacText { kind, word: w }),
        operands,
        reads,
        writes,
        mem: None,
        flow: Flow::Seq,
        timing: op.timing(),
        rev,
        slot16_ok: false,
        feat: super::Feat::default(),
    }
}

fn add(set: &mut ResSet, o: Operand) {
    engine::add_operand(set, o);
}

/// Half of a source register (`H` bit 0 = low, 1 = high).
fn half(n: u32, h: u32) -> Operand {
    if h == 0 {
        Operand::Lo(Reg::d(n))
    } else {
        Operand::Hi(Reg::d(n))
    }
}

/// Rounding during extraction to a half register reads RND_MOD (MMOD1 descriptions, p. 8-276).
fn rounds(mmod: u32) -> bool {
    matches!(mmod, 0 | 1 | 4 | 11)
}

fn operands(f: &F, dst: Option<Operand>) -> [Option<Operand>; 8] {
    let mut o = [None; 8];
    o[0] = dst;
    o[1] = Some(Operand::Reg(Reg::d(f.src0)));
    o[2] = Some(Operand::Reg(Reg::d(f.src1)));
    o
}

fn trad(w: u32, f: &F) -> Option<Slot> {
    let mac1 = f.op1 != 3;
    let mac0 = f.op0 != 3;
    let part1 = mac1 || f.w1;
    let part0 = mac0 || f.w0;
    if !part1 && !part0 {
        return None;
    }
    if f.p && !f.w1 && !f.w0 {
        return None;
    }
    if f.p && f.dst & 1 != 0 {
        return None;
    }
    if f.mm && !part1 {
        return None;
    }
    let table = if f.w0 || f.w1 {
        if f.p {
            &MMODE
        } else {
            &MMOD1
        }
    } else {
        &MMOD0
    };
    table[f.mmod as usize]?;
    let (mut r, mut wr) = (ResSet::EMPTY, ResSet::EMPTY);
    for (on, op, acc, ha, hb) in [
        (mac1, f.op1, 1u32, f.h01, f.h11),
        (mac0, f.op0, 0, f.h00, f.h10),
    ] {
        if on {
            add(&mut r, half(f.src0, ha));
            add(&mut r, half(f.src1, hb));
            if op != 0 {
                r = r.union(ResSet::acc(acc));
            }
            wr = wr.union(ResSet::acc(acc));
        }
    }
    let mut dst = None;
    for (on, mac, acc) in [(f.w1, mac1, 1u32), (f.w0, mac0, 0)] {
        if !on {
            continue;
        }
        if !mac {
            r = r.union(ResSet::acc(acc));
        }
        let d = match (f.p, acc) {
            (true, 1) => Operand::Reg(Reg::d(f.dst + 1)),
            (true, _) => Operand::Reg(Reg::d(f.dst)),
            (false, 1) => Operand::Hi(Reg::d(f.dst)),
            (false, _) => Operand::Lo(Reg::d(f.dst)),
        };
        add(&mut wr, d);
        if !f.p {
            add(&mut r, d);
            if rounds(f.mmod) {
                r.insert(Reg::RndMod);
            }
        }
        dst = Some(d);
    }
    let op = trad_op(f, mac1, mac0);
    // ASTAT: the PRM table of the operation, with the AV bits of the units that accumulate.
    let av = ResSet::of(Reg::Av0)
        .union(ResSet::of(Reg::Av0s))
        .union(ResSet::of(Reg::Av1))
        .union(ResSet::of(Reg::Av1s));
    let mut flags = ResSet(op.astat_writes().0 & !av.0);
    if mac1 {
        flags = flags
            .union(ResSet::of(Reg::Av1))
            .union(ResSet::of(Reg::Av1s));
    }
    if mac0 {
        flags = flags
            .union(ResSet::of(Reg::Av0))
            .union(ResSet::of(Reg::Av0s));
    }
    Some(slot(
        op,
        MacKind::Trad,
        w,
        r,
        wr.union(flags),
        operands(f, dst),
        Rev::Base,
    ))
}

/// The PRM operation for a TRADMAC row (Instruction column of p. 8-280).
fn trad_op(f: &F, mac1: bool, mac0: bool) -> Op {
    use Op::*;
    match (f.w1, mac1, f.w0, mac0) {
        (false, _, false, _) => {
            if mac1 && mac0 {
                ParaMac16AndMac16
            } else {
                Mac16
            }
        }
        (false, false, true, true) | (true, true, false, false) => Mac16WithMv,
        (false, false, true, false) => {
            if f.p {
                MvA0ToDregE
            } else {
                MvA0ToDregL
            }
        }
        (true, false, false, false) => {
            if f.p {
                MvA1ToDregO
            } else {
                MvA1ToDregH
            }
        }
        (true, false, true, false) => {
            if f.p {
                ParaMvA1ToDregOwithMvA0ToDregE
            } else {
                ParaMvA1ToDregHwithMvA0ToDregL
            }
        }
        (false, true, true, true) => ParaMac16AndMac16WithMv,
        (true, true, false, true) => ParaMac16WithMvAndMac16,
        (true, true, true, true) => ParaMac16WithMvAndMac16WithMv,
        (false, true, true, false) => ParaMac16AndMv,
        (true, true, true, false) => ParaMac16WithMvAndMv,
        (true, false, false, true) => ParaMvAndMac16,
        (true, false, true, true) => ParaMvAndMac16WithMv,
    }
}

fn mult16(w: u32, f: &F) -> Option<Slot> {
    if !f.w1 && !f.w0 {
        return None;
    }
    if f.p && f.dst & 1 != 0 {
        return None;
    }
    if f.mm && !f.w1 {
        return None;
    }
    let table = if f.p { &MMODE } else { &MMOD1 };
    table[f.mmod as usize]?;
    let (mut r, mut wr) = (ResSet::EMPTY, ResSet::EMPTY);
    let mut dst = None;
    for (on, ha, hb, unit) in [(f.w1, f.h01, f.h11, 1u32), (f.w0, f.h00, f.h10, 0)] {
        if !on {
            continue;
        }
        add(&mut r, half(f.src0, ha));
        add(&mut r, half(f.src1, hb));
        let d = match (f.p, unit) {
            (true, 1) => Operand::Reg(Reg::d(f.dst + 1)),
            (true, _) => Operand::Reg(Reg::d(f.dst)),
            (false, 1) => Operand::Hi(Reg::d(f.dst)),
            (false, _) => Operand::Lo(Reg::d(f.dst)),
        };
        add(&mut wr, d);
        if !f.p {
            add(&mut r, d);
            if rounds(f.mmod) {
                r.insert(Reg::RndMod);
            }
        }
        dst = Some(d);
    }
    let op = if f.w1 && f.w0 {
        Op::ParaMult16AndMult16
    } else {
        Op::Mult16
    };
    Some(slot(
        op,
        MacKind::Mult16,
        w,
        r,
        wr.union(op.astat_writes()),
        operands(f, dst),
        Rev::Base,
    ))
}

/// The 32-bit Dsp32Mult rows (OP1 = 01): `(OP0, MM, P, W1, W0)` combinations of p. 8-285.
fn mult32(w: u32, f: &F) -> Option<Slot> {
    if f.w1 || !f.w0 && (f.mm || f.p) {
        return None;
    }
    let pair = f.p;
    if pair && f.dst & 1 != 0 {
        return None;
    }
    let (op, table) = match (f.op0, f.mm, f.p, f.w0) {
        (0..=2, false, false, false) => (Op::Mac32, &M32MMOD),
        (0..=2, false, false, true) => (Op::Mac32WithMv, &M32MMOD1),
        (3, false, false, true) => (Op::MvAxToDreg, &M32MMOD2),
        (0..=2, false, true, true) => (Op::Mac32WithMv, &M32MMOD),
        (3, false, true, true) => (Op::MvAxToDreg, &M32MMOD),
        (0, true, false, true) => (Op::Mult32, &M32MMOD2),
        (0, true, true, true) => (Op::Mult32, &M32MMOD),
        _ => return None,
    };
    table[f.mmod as usize]?;
    let (mut r, mut wr) = (ResSet::EMPTY, ResSet::EMPTY);
    let multiplies = f.op0 != 3;
    let uses_acc = !f.mm;
    if multiplies {
        add(&mut r, Operand::Reg(Reg::d(f.src0)));
        add(&mut r, Operand::Reg(Reg::d(f.src1)));
    }
    if uses_acc {
        if f.op0 != 0 {
            r = r.union(ResSet::acc(0)).union(ResSet::acc(1));
        }
        if multiplies {
            wr = wr.union(ResSet::acc(0)).union(ResSet::acc(1));
        }
    }
    let dst = if f.w0 {
        let d = if pair {
            Operand::Pair(Reg::d(f.dst))
        } else {
            Operand::Reg(Reg::d(f.dst))
        };
        add(&mut wr, d);
        Some(d)
    } else {
        None
    };
    Some(slot(
        op,
        MacKind::Mult32,
        w,
        r,
        wr.union(op.astat_writes()),
        operands(f, dst),
        Rev::V2_1,
    ))
}

fn cmplx(w: u32, f: &F) -> Option<Slot> {
    if f.op1 == 3 {
        return None;
    }
    let (op, table) = match (f.w0, f.p, f.op0) {
        (false, false, 0..=2) => (Op::Mac32Cmplx, &CMODE),
        (true, false, _) => (Op::Mac32CmplxWithMvN, &NCMODE),
        (true, true, _) => (Op::Mac32CmplxWithMv, &CMODE),
        _ => return None,
    };
    table[f.mmod as usize]?;
    if f.p && f.dst & 1 != 0 {
        return None;
    }
    let (mut r, mut wr) = (ResSet::EMPTY, ResSet::EMPTY);
    add(&mut r, Operand::Reg(Reg::d(f.src0)));
    add(&mut r, Operand::Reg(Reg::d(f.src1)));
    if f.op0 == 1 || f.op0 == 2 {
        r = r.union(ResSet::acc(0)).union(ResSet::acc(1));
    }
    if f.op0 != 3 {
        wr = wr.union(ResSet::acc(0)).union(ResSet::acc(1));
    }
    let dst = if f.w0 {
        let d = if f.p {
            Operand::Pair(Reg::d(f.dst))
        } else {
            Operand::Reg(Reg::d(f.dst))
        };
        add(&mut wr, d);
        Some(d)
    } else {
        None
    };
    Some(slot(
        op,
        MacKind::Cmplx,
        w,
        r,
        wr.union(op.astat_writes()),
        operands(f, dst),
        Rev::V2_0,
    ))
}

fn hname(n: u32, h: u32) -> String {
    format!("r{}.{}", n, if h == 0 { 'l' } else { 'h' })
}

const ACC_OP: [&str; 3] = ["=", "+=", "-="];

/// Option suffix: `(a, b)` from the non-empty parts.
fn suffix(parts: &[&str]) -> String {
    let v: Vec<&str> = parts.iter().copied().filter(|s| !s.is_empty()).collect();
    if v.is_empty() {
        String::new()
    } else {
        format!(" ({})", v.join(", "))
    }
}

/// Produce the text of a MAC operation.
pub(crate) fn format(t: &MacText) -> String {
    let f = fields(t.word);
    match t.kind {
        MacKind::Mnop => "mnop".to_string(),
        MacKind::Trad | MacKind::Mult16 => {
            let mult = t.kind == MacKind::Mult16;
            let mac1 = mult || f.op1 != 3;
            let mac0 = mult || f.op0 != 3;
            let ext = f.w0 || f.w1;
            let table = if ext {
                if f.p {
                    &MMODE
                } else {
                    &MMOD1
                }
            } else {
                &MMOD0
            };
            let mode = table[f.mmod as usize].unwrap_or("?");
            let unit =
                |on_w: bool, mac: bool, op: u32, acc: u32, ha: u32, hb: u32| -> Option<String> {
                    let prod = format!("{} * {}", hname(f.src0, ha), hname(f.src1, hb));
                    let d = match (f.p, acc) {
                        (true, 1) => format!("r{}", f.dst + 1),
                        (true, _) => format!("r{}", f.dst),
                        (false, 1) => format!("r{}.h", f.dst),
                        (false, _) => format!("r{}.l", f.dst),
                    };
                    match (on_w, mac) {
                        (true, true) if mult => Some(format!("{d} = {prod}")),
                        (true, true) => {
                            Some(format!("{d} = (a{acc} {} {prod})", ACC_OP[op as usize]))
                        }
                        (true, false) => Some(format!("{d} = a{acc}")),
                        (false, true) if !mult => {
                            Some(format!("a{acc} {} {prod}", ACC_OP[op as usize]))
                        }
                        _ => None,
                    }
                };
            let p1 = if mult && !f.w1 {
                None
            } else {
                unit(f.w1, mac1, f.op1, 1, f.h01, f.h11)
            };
            let p0 = if mult && !f.w0 {
                None
            } else {
                unit(f.w0, mac0, f.op0, 0, f.h00, f.h10)
            };
            let m = if f.mm { "m" } else { "" };
            match (p1, p0) {
                (Some(a), Some(b)) => format!("{a}{}, {b}{}", suffix(&[m]), suffix(&[mode])),
                (Some(a), None) => format!("{a}{}", suffix(&[m, mode])),
                (None, Some(b)) => format!("{b}{}", suffix(&[mode])),
                (None, None) => "?".to_string(),
            }
        }
        MacKind::Mult32 => {
            let prod = format!("r{} * r{}", f.src0, f.src1);
            let d = if f.p {
                format!("r{}:{}", f.dst + 1, f.dst)
            } else {
                format!("r{}", f.dst)
            };
            let (body, table) = match (f.op0, f.mm, f.p, f.w0) {
                (o @ 0..=2, false, false, false) => {
                    (format!("a1:0 {} {prod}", ACC_OP[o as usize]), &M32MMOD)
                }
                (o @ 0..=2, false, false, true) => (
                    format!("{d} = (a1:0 {} {prod})", ACC_OP[o as usize]),
                    &M32MMOD1,
                ),
                (3, false, false, true) => (format!("{d} = a1:0"), &M32MMOD2),
                (o @ 0..=2, false, true, true) => (
                    format!("{d} = (a1:0 {} {prod})", ACC_OP[o as usize]),
                    &M32MMOD,
                ),
                (3, false, true, true) => (format!("{d} = a1:0"), &M32MMOD),
                (0, true, false, true) => (format!("{d} = {prod}"), &M32MMOD2),
                _ => (format!("{d} = {prod}"), &M32MMOD),
            };
            format!("{body}{}", suffix(&[table[f.mmod as usize].unwrap_or("?")]))
        }
        MacKind::Cmplx => {
            let c = match f.op1 {
                0 => format!("cmul (r{}, r{})", f.src0, f.src1),
                1 => format!("cmul (r{}, r{}*)", f.src0, f.src1),
                _ => format!("cmul (r{}*, r{}*)", f.src0, f.src1),
            };
            let d = if f.p {
                format!("r{}:{}", f.dst + 1, f.dst)
            } else {
                format!("r{}", f.dst)
            };
            let table = if f.w0 && !f.p { &NCMODE } else { &CMODE };
            let body = match (f.w0, f.op0) {
                (false, o) => format!("a1:0 {} {c}", ACC_OP[o as usize]),
                (true, 3) => format!("{d} = {c}"),
                (true, o) => format!("{d} = (a1:0 {} {c})", ACC_OP[o as usize]),
            };
            format!("{body}{}", suffix(&[table[f.mmod as usize].unwrap_or("?")]))
        }
    }
}
