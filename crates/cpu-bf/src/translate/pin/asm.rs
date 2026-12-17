//! A small AArch64 encoder for the pinned-register tier (ARM ARM, "A64 Instruction Set
//! Encoding"), grown from an earlier prototype's: the forms the tier emits,
//! with labels, branch fixups and a cold section laid out after the hot one. The unit tests
//! compare each form with the words `clang -x assembler -c` produced (`otool -t`).

/// A general register number, 0-30; 31 is `xzr`/`wzr` or `sp` by context.
pub type R = u32;
pub const ZR: R = 31;
pub const SP: R = 31;

/// Condition codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    Eq = 0,
    Ne = 1,
    Cs = 2,
    Cc = 3,
    Mi = 4,
    Pl = 5,
    Vs = 6,
    Vc = 7,
    Hi = 8,
    Ls = 9,
    Ge = 10,
    Lt = 11,
    Gt = 12,
    Le = 13,
}

impl Cond {
    pub fn invert(self) -> Cond {
        use Cond::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Cs => Cc,
            Cc => Cs,
            Mi => Pl,
            Pl => Mi,
            Vs => Vc,
            Vc => Vs,
            Hi => Ls,
            Ls => Hi,
            Ge => Lt,
            Lt => Ge,
            Gt => Le,
            Le => Gt,
        }
    }
}

/// Shift of a shifted-register operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sh {
    Lsl = 0,
    Lsr = 1,
    Asr = 2,
}

/// Extension of an extended-register operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ext {
    Uxtw = 2,
    Lsl = 3,
    Sxtw = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(pub usize);

#[derive(Clone, Copy)]
enum Fix {
    /// B, BL: imm26 at bit 0.
    B26,
    /// B.cond, CBZ, CBNZ: imm19 at bit 5.
    B19,
    /// TBZ, TBNZ: imm14 at bit 5.
    B14,
}

/// Memory access forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mem {
    Ldrb,
    Ldrh,
    Ldrsb,
    Ldrsh,
    LdrW,
    LdrX,
    Strb,
    Strh,
    StrW,
    StrX,
}

impl Mem {
    /// (unsigned-immediate base, register-offset base with LSL #0, log2 size).
    fn bases(self) -> (u32, u32, u32) {
        match self {
            Mem::Ldrb => (0x3940_0000, 0x3860_6800, 0),
            Mem::Ldrh => (0x7940_0000, 0x7860_6800, 1),
            Mem::Ldrsb => (0x39c0_0000, 0x38e0_6800, 0),
            Mem::Ldrsh => (0x79c0_0000, 0x78e0_6800, 1),
            Mem::LdrW => (0xb940_0000, 0xb860_6800, 2),
            Mem::LdrX => (0xf940_0000, 0xf860_6800, 3),
            Mem::Strb => (0x3900_0000, 0x3820_6800, 0),
            Mem::Strh => (0x7900_0000, 0x7820_6800, 1),
            Mem::StrW => (0xb900_0000, 0xb820_6800, 2),
            Mem::StrX => (0xf900_0000, 0xf820_6800, 3),
        }
    }
}

/// The encoding of a bitmask immediate (`N:immr:imms`) for `v` at `width` 32 or 64 bits, or
/// `None` when `v` is not a repeated rotated run of ones (ARM ARM `DecodeBitMasks`).
pub fn bitmask(v: u64, width: u32) -> Option<(u32, u32, u32)> {
    let v = if width == 32 {
        let w = v & 0xffff_ffff;
        w | (w << 32)
    } else {
        v
    };
    if v == 0 || v == u64::MAX {
        return None;
    }
    // The smallest element size the value repeats with.
    let mut size = 64u32;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half) - 1;
        if (v & mask) != ((v >> half) & mask) {
            break;
        }
        size = half;
    }
    let mask = if size == 64 {
        u64::MAX
    } else {
        (1u64 << size) - 1
    };
    let e = v & mask;
    let ones = e.count_ones();
    // Rotate right until the run of ones sits at bit 0: `rot` is the element rotated by r.
    let rot = |x: u64, r: u32| -> u64 {
        if r == 0 {
            x
        } else {
            ((x >> r) | (x << (size - r))) & mask
        }
    };
    let run = (1u64 << ones) - 1;
    let r = (0..size).find(|&r| rot(e, r) == run)?;
    // `immr` rotates the run right by `immr` to give the element: element = ROR(run, immr).
    let immr = (size - r) % size;
    let n = u32::from(size == 64);
    let imms = ((!(size * 2 - 1)) & 0x3f) | (ones - 1);
    if width == 32 && n == 1 {
        return None;
    }
    Some((n, immr, imms & 0x3f))
}

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u32>,
    /// The cold section: assembled after `code` by [`Asm::finish`].
    cold: Vec<u32>,
    in_cold: bool,
    /// Label positions: (cold, index).
    labels: Vec<Option<(bool, usize)>>,
    fixups: Vec<(bool, usize, Label, Fix)>,
    /// Branches to absolute addresses: (cold, index, target, form).
    ext: Vec<(bool, usize, u64, Fix)>,
    /// The static count (diagnostics): hot-section words by section and category, the
    /// current ones set by the emitter.
    pub counts: [[usize; 8]; 2],
    pub section: usize,
    pub tag: usize,
}

impl Asm {
    pub fn new() -> Asm {
        Asm::default()
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }

    pub fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0].is_none());
        let at = self.cur().len();
        self.labels[l.0] = Some((self.in_cold, at));
    }

    pub fn bound(&self, l: Label) -> bool {
        self.labels[l.0].is_some()
    }

    /// Emit into the cold section from here (`false`: the hot one).
    pub fn cold(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.in_cold, on)
    }

    fn cur(&mut self) -> &mut Vec<u32> {
        if self.in_cold {
            &mut self.cold
        } else {
            &mut self.code
        }
    }

    /// Words emitted in the hot section so far.
    pub fn hot_len(&self) -> usize {
        self.code.len()
    }

    pub fn put(&mut self, w: u32) {
        if !self.in_cold {
            self.counts[self.section][self.tag] += 1;
        }
        self.cur().push(w);
    }

    /// Set the category of the words emitted from here; returns the previous one.
    pub fn set_tag(&mut self, t: usize) -> usize {
        std::mem::replace(&mut self.tag, t)
    }

    /// Lay the cold section after the hot one and resolve the fixups; `None` when a label is
    /// unbound or a branch is out of range. Returns the words and each label's offset (words).
    pub fn finish(self) -> Option<(Vec<u32>, Vec<Option<usize>>)> {
        self.finish_at(0)
    }

    /// [`Asm::finish`] for code placed at `base`, resolving the branches to absolute
    /// addresses ([`Asm::b_abs`]).
    pub fn finish_at(mut self, base: u64) -> Option<(Vec<u32>, Vec<Option<usize>>)> {
        let hot = self.code.len();
        for &(cold, at, to, f) in &self.ext {
            let at = if cold { hot + at } else { at };
            let d = (to as i64 - (base as i64 + 4 * at as i64)) / 4;
            let (bits, shift) = match f {
                Fix::B26 => (26, 0),
                Fix::B19 => (19, 5),
                Fix::B14 => (14, 5),
            };
            let lim = 1i64 << (bits - 1);
            if base == 0 || d < -lim || d >= lim {
                return None;
            }
            let w = if cold {
                &mut self.cold[at - hot]
            } else {
                &mut self.code[at]
            };
            *w |= ((d as u32) & ((1u32 << bits) - 1)) << shift;
        }
        let pos = |l: Option<(bool, usize)>| l.map(|(c, i)| if c { hot + i } else { i });
        let mut code = std::mem::take(&mut self.code);
        code.extend_from_slice(&self.cold);
        for &(cold, at, l, f) in &self.fixups {
            let at = if cold { hot + at } else { at };
            let to = pos(self.labels[l.0])?;
            let d = to as i64 - at as i64;
            let (bits, shift) = match f {
                Fix::B26 => (26, 0),
                Fix::B19 => (19, 5),
                Fix::B14 => (14, 5),
            };
            let lim = 1i64 << (bits - 1);
            if d < -lim || d >= lim {
                return None;
            }
            let field = (d as u32) & ((1u32 << bits) - 1);
            code[at] |= field << shift;
        }
        let labels = self.labels.iter().map(|l| pos(*l)).collect();
        Some((code, labels))
    }

    fn fix(&mut self, w: u32, l: Label, f: Fix) {
        let c = self.in_cold;
        let at = self.cur().len();
        self.fixups.push((c, at, l, f));
        self.put(w);
    }

    // ---- branches -------------------------------------------------------------------------

    pub fn b(&mut self, l: Label) {
        self.fix(0x1400_0000, l, Fix::B26);
    }

    /// `b` to an absolute address (resolved by [`Asm::finish_at`]).
    pub fn b_abs(&mut self, to: u64) {
        let c = self.in_cold;
        let at = self.cur().len();
        self.ext.push((c, at, to, Fix::B26));
        self.put(0x1400_0000);
    }

    /// `bl` to an absolute address (resolved by [`Asm::finish_at`]).
    pub fn bl_abs(&mut self, to: u64) {
        let c = self.in_cold;
        let at = self.cur().len();
        self.ext.push((c, at, to, Fix::B26));
        self.put(0x9400_0000);
    }

    pub fn bl(&mut self, l: Label) {
        self.fix(0x9400_0000, l, Fix::B26);
    }

    pub fn bcond(&mut self, c: Cond, l: Label) {
        self.fix(0x5400_0000 | c as u32, l, Fix::B19);
    }

    /// CBZ (`nz` false) / CBNZ, 32- or 64-bit.
    pub fn cb(&mut self, nz: bool, x: bool, rt: R, l: Label) {
        let op = 0x3400_0000 | (u32::from(nz) << 24) | (u32::from(x) << 31);
        self.fix(op | rt, l, Fix::B19);
    }

    /// TBZ (`nz` false) / TBNZ: test bit `bit` (< 64) of `rt`.
    pub fn tb(&mut self, nz: bool, rt: R, bit: u32, l: Label) {
        debug_assert!(bit < 64);
        let op = if nz { 0x3700_0000 } else { 0x3600_0000 };
        let b5 = (bit >> 5) << 31;
        self.fix(op | b5 | ((bit & 31) << 19) | rt, l, Fix::B14);
    }

    pub fn br(&mut self, rn: R) {
        self.put(0xd61f_0000 | (rn << 5));
    }

    pub fn blr(&mut self, rn: R) {
        self.put(0xd63f_0000 | (rn << 5));
    }

    pub fn ret(&mut self) {
        self.put(0xd65f_03c0);
    }

    // ---- arithmetic -----------------------------------------------------------------------

    fn sf(x: bool) -> u32 {
        if x {
            1 << 31
        } else {
            0
        }
    }

    /// ADD/ADDS/SUB/SUBS (immediate, optionally LSL 12): `sub`, `s` set flags.
    #[allow(clippy::too_many_arguments)]
    fn addsub_imm(&mut self, x: bool, sub: bool, s: bool, rd: R, rn: R, imm: u32, lsl12: bool) {
        debug_assert!(imm < 4096);
        let w = Self::sf(x)
            | (u32::from(sub) << 30)
            | (u32::from(s) << 29)
            | 0x1100_0000
            | (u32::from(lsl12) << 22)
            | (imm << 10)
            | (rn << 5)
            | rd;
        self.put(w);
    }

    pub fn add_imm(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, false, false, rd, rn, imm, false);
    }

    pub fn sub_imm(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, true, false, rd, rn, imm, false);
    }

    pub fn adds_imm(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, false, true, rd, rn, imm, false);
    }

    pub fn subs_imm(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, true, true, rd, rn, imm, false);
    }

    pub fn add_imm12(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, false, false, rd, rn, imm, true);
    }

    pub fn sub_imm12(&mut self, x: bool, rd: R, rn: R, imm: u32) {
        self.addsub_imm(x, true, false, rd, rn, imm, true);
    }

    /// ADD/ADDS/SUB/SUBS (shifted register).
    #[allow(clippy::too_many_arguments)]
    pub fn addsub_sh(
        &mut self,
        x: bool,
        sub: bool,
        s: bool,
        rd: R,
        rn: R,
        rm: R,
        sh: Sh,
        amt: u32,
    ) {
        let w = Self::sf(x)
            | (u32::from(sub) << 30)
            | (u32::from(s) << 29)
            | 0x0b00_0000
            | ((sh as u32) << 22)
            | (rm << 16)
            | (amt << 10)
            | (rn << 5)
            | rd;
        self.put(w);
    }

    pub fn add(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.addsub_sh(x, false, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn sub(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.addsub_sh(x, true, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn adds(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.addsub_sh(x, false, true, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn subs(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.addsub_sh(x, true, true, rd, rn, rm, Sh::Lsl, 0);
    }

    /// ADD/SUB (extended register, 64-bit): `rd = rn +- ext(wm) << amt`.
    #[allow(clippy::too_many_arguments)]
    pub fn addsub_ext(&mut self, sub: bool, s: bool, rd: R, rn: R, rm: R, e: Ext, amt: u32) {
        let w = (1 << 31)
            | (u32::from(sub) << 30)
            | (u32::from(s) << 29)
            | 0x0b20_0000
            | (rm << 16)
            | ((e as u32) << 13)
            | (amt << 10)
            | (rn << 5)
            | rd;
        self.put(w);
    }

    /// ADCS (`sub` false) / SBCS, 32-bit.
    pub fn adcs_w(&mut self, sub: bool, rd: R, rn: R, rm: R) {
        let w = 0x3a00_0000 | (u32::from(sub) << 30) | (rm << 16) | (rn << 5) | rd;
        self.put(w);
    }

    /// NEGS (SUBS wd, wzr, wm).
    pub fn negs_w(&mut self, rd: R, rm: R) {
        self.subs(false, rd, ZR, rm);
    }

    /// NEG (SUB wd, wzr, wm).
    pub fn neg_w(&mut self, rd: R, rm: R) {
        self.sub(false, rd, ZR, rm);
    }

    /// `rd = rn + k` for a signed `k`, 32- or 64-bit; `k` within 24 bits (two adds at most).
    /// Uses no flags; `rd` may be `rn`.
    pub fn add_k(&mut self, x: bool, rd: R, rn: R, k: i64) {
        let (sub, m) = if k < 0 {
            (true, k.unsigned_abs())
        } else {
            (false, k as u64)
        };
        debug_assert!(m < 1 << 24);
        let lo = (m & 0xfff) as u32;
        let hi = (m >> 12) as u32;
        if m == 0 {
            if rd != rn {
                if x {
                    self.mov_x(rd, rn);
                } else {
                    self.mov_w(rd, rn);
                }
            }
            return;
        }
        let mut src = rn;
        if hi != 0 {
            self.addsub_imm(x, sub, false, rd, src, hi, true);
            src = rd;
        }
        if lo != 0 {
            self.addsub_imm(x, sub, false, rd, src, lo, false);
        }
    }

    // ---- logic ----------------------------------------------------------------------------

    /// AND/ORR/EOR/ANDS (shifted register): `opc` 0 and, 1 orr, 2 eor, 3 ands; `n` inverts
    /// the second operand (BIC, ORN, EON, BICS).
    #[allow(clippy::too_many_arguments)]
    pub fn logic_sh(&mut self, x: bool, opc: u32, n: bool, rd: R, rn: R, rm: R, sh: Sh, amt: u32) {
        let w = Self::sf(x)
            | (opc << 29)
            | 0x0a00_0000
            | ((sh as u32) << 22)
            | (u32::from(n) << 21)
            | (rm << 16)
            | (amt << 10)
            | (rn << 5)
            | rd;
        self.put(w);
    }

    pub fn and(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.logic_sh(x, 0, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn orr(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.logic_sh(x, 1, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn eor(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.logic_sh(x, 2, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn ands(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.logic_sh(x, 3, false, rd, rn, rm, Sh::Lsl, 0);
    }

    pub fn bic(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.logic_sh(x, 0, true, rd, rn, rm, Sh::Lsl, 0);
    }

    /// TST wn, wm (ANDS wzr): N, Z of `rn & rm`, C and V cleared.
    pub fn tst(&mut self, x: bool, rn: R, rm: R) {
        self.ands(x, ZR, rn, rm);
    }

    /// MVN wd, wm (ORN wd, wzr, wm).
    pub fn mvn_w(&mut self, rd: R, rm: R) {
        self.logic_sh(false, 1, true, rd, ZR, rm, Sh::Lsl, 0);
    }

    pub fn mov_w(&mut self, rd: R, rm: R) {
        self.orr(false, rd, ZR, rm);
    }

    pub fn mov_x(&mut self, rd: R, rm: R) {
        self.orr(true, rd, ZR, rm);
    }

    /// AND/ORR/EOR/ANDS (bitmask immediate); `false` when `v` has no encoding (nothing emitted).
    pub fn logic_imm(&mut self, x: bool, opc: u32, rd: R, rn: R, v: u64) -> bool {
        let Some((n, immr, imms)) = bitmask(v, if x { 64 } else { 32 }) else {
            return false;
        };
        let w = Self::sf(x)
            | (opc << 29)
            | 0x1200_0000
            | (n << 22)
            | (immr << 16)
            | (imms << 10)
            | (rn << 5)
            | rd;
        self.put(w);
        true
    }

    // ---- moves ----------------------------------------------------------------------------

    fn movw(&mut self, x: bool, opc: u32, rd: R, hw: u32, imm: u32) {
        let w = Self::sf(x) | (opc << 29) | 0x1280_0000 | (hw << 21) | (imm << 5) | rd;
        self.put(w);
    }

    /// A 32-bit constant in one or two instructions (MOVZ, MOVN, an ORR bitmask, MOVZ+MOVK).
    pub fn mov_imm_w(&mut self, rd: R, v: u32) {
        if v >> 16 == 0 {
            self.movw(false, 2, rd, 0, v);
        } else if v & 0xffff == 0 {
            self.movw(false, 2, rd, 1, v >> 16);
        } else if !v >> 16 == 0 {
            self.movw(false, 0, rd, 0, !v & 0xffff);
        } else if !v & 0xffff == 0 {
            self.movw(false, 0, rd, 1, (!v) >> 16);
        } else if !self.logic_imm(false, 1, rd, ZR, u64::from(v)) {
            self.movw(false, 2, rd, 0, v & 0xffff);
            self.movw(false, 3, rd, 1, v >> 16);
        }
    }

    /// A 64-bit constant: MOVZ and a MOVK per nonzero halfword.
    pub fn mov_imm_x(&mut self, rd: R, v: u64) {
        self.movw(true, 2, rd, 0, (v & 0xffff) as u32);
        for hw in 1..4u32 {
            let h = ((v >> (16 * hw)) & 0xffff) as u32;
            if h != 0 {
                self.movw(true, 3, rd, hw, h);
            }
        }
    }

    // ---- bitfields and shifts -------------------------------------------------------------

    /// SBFM (`opc` 0), BFM (1), UBFM (2).
    pub fn bfm(&mut self, x: bool, opc: u32, rd: R, rn: R, immr: u32, imms: u32) {
        let n = if x { 1 << 22 } else { 0 };
        let w = Self::sf(x) | (opc << 29) | 0x1300_0000 | n | (immr << 16) | (imms << 10);
        self.put(w | (rn << 5) | rd);
    }

    pub fn lsl_imm(&mut self, x: bool, rd: R, rn: R, s: u32) {
        let bits = if x { 64 } else { 32 };
        debug_assert!(s < bits);
        self.bfm(x, 2, rd, rn, (bits - s) % bits, bits - 1 - s);
    }

    pub fn lsr_imm(&mut self, x: bool, rd: R, rn: R, s: u32) {
        let bits = if x { 64 } else { 32 };
        self.bfm(x, 2, rd, rn, s, bits - 1);
    }

    pub fn asr_imm(&mut self, x: bool, rd: R, rn: R, s: u32) {
        let bits = if x { 64 } else { 32 };
        self.bfm(x, 0, rd, rn, s, bits - 1);
    }

    pub fn ubfx(&mut self, x: bool, rd: R, rn: R, lsb: u32, width: u32) {
        self.bfm(x, 2, rd, rn, lsb, lsb + width - 1);
    }

    pub fn sbfx(&mut self, x: bool, rd: R, rn: R, lsb: u32, width: u32) {
        self.bfm(x, 0, rd, rn, lsb, lsb + width - 1);
    }

    /// BFI rd, rn, #lsb, #width.
    pub fn bfi(&mut self, x: bool, rd: R, rn: R, lsb: u32, width: u32) {
        let bits = if x { 64 } else { 32 };
        self.bfm(x, 1, rd, rn, (bits - lsb) % bits, width - 1);
    }

    /// SXTH / SXTB / UXTH / UXTB (32-bit), by `bits` 8 or 16.
    pub fn ext_w(&mut self, signed: bool, rd: R, rn: R, bits: u32) {
        self.bfm(false, if signed { 0 } else { 2 }, rd, rn, 0, bits - 1);
    }

    /// SXTW xd, wn.
    pub fn sxtw(&mut self, rd: R, rn: R) {
        self.bfm(true, 0, rd, rn, 0, 31);
    }

    /// LSLV (`op` 0), LSRV (1), ASRV (2), RORV (3).
    pub fn shiftv(&mut self, x: bool, op: u32, rd: R, rn: R, rm: R) {
        let w = Self::sf(x) | 0x1ac0_2000 | (rm << 16) | (op << 10) | (rn << 5) | rd;
        self.put(w);
    }

    // ---- multiply and bit counts ----------------------------------------------------------

    /// MADD (`sub` false) / MSUB.
    pub fn madd(&mut self, x: bool, sub: bool, rd: R, rn: R, rm: R, ra: R) {
        let w = Self::sf(x) | 0x1b00_0000 | (rm << 16) | (u32::from(sub) << 15) | (ra << 10);
        self.put(w | (rn << 5) | rd);
    }

    pub fn mul(&mut self, x: bool, rd: R, rn: R, rm: R) {
        self.madd(x, false, rd, rn, rm, ZR);
    }

    /// SMULL xd, wn, wm (`signed`) / UMULL.
    pub fn mull(&mut self, signed: bool, rd: R, rn: R, rm: R) {
        let base = if signed { 0x9b20_0000 } else { 0x9ba0_0000 };
        self.put(base | (rm << 16) | (ZR << 10) | (rn << 5) | rd);
    }

    /// SMADDL xd, wn, wm, xa.
    pub fn smaddl(&mut self, rd: R, rn: R, rm: R, ra: R) {
        self.put(0x9b20_0000 | (rm << 16) | (ra << 10) | (rn << 5) | rd);
    }

    pub fn cls(&mut self, x: bool, rd: R, rn: R) {
        self.put(Self::sf(x) | 0x5ac0_1400 | (rn << 5) | rd);
    }

    pub fn rbit(&mut self, x: bool, rd: R, rn: R) {
        self.put(Self::sf(x) | 0x5ac0_0000 | (rn << 5) | rd);
    }

    pub fn clz(&mut self, x: bool, rd: R, rn: R) {
        self.put(Self::sf(x) | 0x5ac0_1000 | (rn << 5) | rd);
    }

    // ---- conditional ----------------------------------------------------------------------

    /// CSEL (`op` 0), CSINC (1), CSINV (2), CSNEG (3).
    pub fn csel_op(&mut self, x: bool, op: u32, rd: R, rn: R, rm: R, c: Cond) {
        let o = ((op >> 1) << 30) | ((op & 1) << 10);
        let w = Self::sf(x) | 0x1a80_0000 | o | (rm << 16) | ((c as u32) << 12) | (rn << 5) | rd;
        self.put(w);
    }

    pub fn csel(&mut self, x: bool, rd: R, rn: R, rm: R, c: Cond) {
        self.csel_op(x, 0, rd, rn, rm, c);
    }

    /// CSET wd, c.
    pub fn cset(&mut self, rd: R, c: Cond) {
        self.csel_op(false, 1, rd, ZR, ZR, c.invert());
    }

    /// CCMP (`neg` false) / CCMN, immediate, 32-bit: flags = c ? rn -/+ imm : nzcv.
    pub fn ccmp_imm(&mut self, neg: bool, rn: R, imm: u32, nzcv: u32, c: Cond) {
        let base = if neg { 0x3a40_0800 } else { 0x7a40_0800 };
        self.put(base | (imm << 16) | ((c as u32) << 12) | (rn << 5) | nzcv);
    }

    // ---- system ---------------------------------------------------------------------------

    pub fn mrs_nzcv(&mut self, rt: R) {
        self.put(0xd53b_4200 | rt);
    }

    pub fn msr_nzcv(&mut self, rt: R) {
        self.put(0xd51b_4200 | rt);
    }

    // ---- memory ---------------------------------------------------------------------------

    /// `[xn, #off]`, `off` a multiple of the size below 4096 x size.
    pub fn mem_imm(&mut self, m: Mem, rt: R, rn: R, off: u32) {
        let (base, _, sz) = m.bases();
        debug_assert!(
            off.is_multiple_of(1 << sz) && (off >> sz) < 4096,
            "{m:?} {off}"
        );
        self.put(base | ((off >> sz) << 10) | (rn << 5) | rt);
    }

    /// `[xn, xm]`.
    pub fn mem_reg(&mut self, m: Mem, rt: R, rn: R, rm: R) {
        let (_, base, _) = m.bases();
        self.put(base | (rm << 16) | (rn << 5) | rt);
    }

    /// `[xn, wm, uxtw]`.
    pub fn mem_uxtw(&mut self, m: Mem, rt: R, rn: R, rm: R) {
        let (_, base, _) = m.bases();
        self.put((base ^ 0x2000) | (rm << 16) | (rn << 5) | rt);
    }

    /// STP/LDP of W registers at `[xn, #off]` (`off` a multiple of 4 in -256..252).
    pub fn pair_w(&mut self, load: bool, rt: R, rt2: R, rn: R, off: i32) {
        debug_assert!(off % 4 == 0 && (-256..256).contains(&off));
        let imm7 = ((off / 4) as u32) & 0x7f;
        let w = 0x2900_0000 | (u32::from(load) << 22) | (imm7 << 15) | (rt2 << 10);
        self.put(w | (rn << 5) | rt);
    }

    /// STP/LDP of X registers at `[xn, #off]` (`off` a multiple of 8 in -512..504): `pre`
    /// writes back before (`[xn, #off]!`), `post` after (`[xn], #off`).
    #[allow(clippy::too_many_arguments)]
    pub fn pair(&mut self, load: bool, rt: R, rt2: R, rn: R, off: i32, pre: bool, post: bool) {
        debug_assert!(off % 8 == 0 && (-512..512).contains(&off));
        let mode = if post {
            0x0080_0000
        } else if pre {
            0x0180_0000
        } else {
            0x0100_0000
        };
        let imm7 = ((off / 8) as u32) & 0x7f;
        let w = 0xa800_0000 | mode | (u32::from(load) << 22) | (imm7 << 15) | (rt2 << 10);
        self.put(w | (rn << 5) | rt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(f: impl FnOnce(&mut Asm)) -> Vec<u32> {
        let mut a = Asm::new();
        f(&mut a);
        a.finish().unwrap().0
    }

    /// Words from `clang -x assembler -c` + `otool -t` (Apple clang, arm64), one per form.
    #[test]
    fn encodings_match_clang() {
        type Case = (fn(&mut Asm), &'static [u32], &'static str);
        let cases: &[Case] = &[
            (
                |a| a.add_imm(false, 9, 12, 8),
                &[0x1100_2189],
                "add w9, w12, #8",
            ),
            (
                |a| a.sub_imm(true, 4, 4, 2),
                &[0xd100_0884],
                "sub x4, x4, #2",
            ),
            (
                |a| a.subs_imm(false, 0, 1, 7),
                &[0x7100_1c20],
                "subs w0, w1, #7",
            ),
            (
                |a| a.add_imm12(true, 7, 7, 3),
                &[0x9140_0ce7],
                "add x7, x7, #3, lsl #12",
            ),
            (
                |a| a.adds(false, 19, 20, 21),
                &[0x2b15_0293],
                "adds w19, w20, w21",
            ),
            (
                |a| a.subs(false, 19, 20, 21),
                &[0x6b15_0293],
                "subs w19, w20, w21",
            ),
            (
                |a| a.subs(false, ZR, 20, 21),
                &[0x6b15_029f],
                "cmp w20, w21",
            ),
            (
                |a| a.addsub_sh(false, false, true, 0, 1, 2, Sh::Lsl, 16),
                &[0x2b02_4020],
                "adds w0, w1, w2, lsl #16",
            ),
            (
                |a| a.addsub_sh(true, false, false, 9, 9, 10, Sh::Lsl, 2),
                &[0x8b0a_0929],
                "add x9, x9, x10, lsl #2",
            ),
            (
                |a| a.addsub_ext(false, false, 0, 5, 19, Ext::Uxtw, 0),
                &[0x8b33_40a0],
                "add x0, x5, w19, uxtw",
            ),
            (
                |a| a.addsub_ext(true, false, 16, 0, 0, Ext::Sxtw, 0),
                &[0xcb20_c010],
                "sub x16, x0, w0, sxtw",
            ),
            (
                |a| a.adcs_w(false, 1, 2, 3),
                &[0x3a03_0041],
                "adcs w1, w2, w3",
            ),
            (
                |a| a.adcs_w(true, 1, 2, 3),
                &[0x7a03_0041],
                "sbcs w1, w2, w3",
            ),
            (|a| a.negs_w(1, 2), &[0x6b02_03e1], "negs w1, w2"),
            (|a| a.and(false, 1, 2, 3), &[0x0a03_0041], "and w1, w2, w3"),
            (|a| a.orr(false, 1, 2, 3), &[0x2a03_0041], "orr w1, w2, w3"),
            (|a| a.eor(false, 1, 2, 3), &[0x4a03_0041], "eor w1, w2, w3"),
            (
                |a| a.ands(false, 1, 2, 3),
                &[0x6a03_0041],
                "ands w1, w2, w3",
            ),
            (|a| a.tst(false, 2, 2), &[0x6a02_005f], "tst w2, w2"),
            (|a| a.bic(false, 1, 2, 3), &[0x0a23_0041], "bic w1, w2, w3"),
            (|a| a.mvn_w(1, 2), &[0x2a22_03e1], "mvn w1, w2"),
            (|a| a.mov_w(12, 9), &[0x2a09_03ec], "mov w12, w9"),
            (|a| a.mov_x(1, 9), &[0xaa09_03e1], "mov x1, x9"),
            (
                |a| {
                    a.logic_imm(false, 0, 1, 2, 0xffff);
                },
                &[0x1200_3c41],
                "and w1, w2, #0xffff",
            ),
            (
                |a| {
                    a.logic_imm(true, 0, 8, 8, !(1u64 << 12));
                },
                &[0x9273_f908],
                "and x8, x8, #0xffffffffffffefff",
            ),
            (
                |a| {
                    a.logic_imm(true, 1, 8, 8, 1 << 25);
                },
                &[0xb267_0108],
                "orr x8, x8, #0x2000000",
            ),
            (
                |a| {
                    a.logic_imm(false, 2, 0, 0, 0x8000_0000);
                },
                &[0x5201_0000],
                "eor w0, w0, #0x80000000",
            ),
            (
                |a| {
                    a.logic_imm(false, 2, 0, 0, 0x7fff_ffff);
                },
                &[0x5200_7800],
                "eor w0, w0, #0x7fffffff",
            ),
            (
                |a| {
                    a.logic_imm(false, 3, ZR, 1, 0x8000_8000);
                },
                &[0x7201_803f],
                "tst w1, #0x80008000",
            ),
            (|a| a.mov_imm_w(10, 5), &[0x5280_00aa], "mov w10, #5"),
            (
                |a| a.mov_imm_w(10, 0x8d5e_c0c8),
                &[0x5298_190a, 0x72b1_abca],
                "mov w10, #0x8d5ec0c8",
            ),
            (
                |a| a.mov_imm_w(10, 0xffff_fff0),
                &[0x1280_01ea],
                "mov w10, #-16",
            ),
            (
                |a| a.mov_imm_w(10, 0x7fff_ffff),
                &[0x12b0_000a],
                "mov w10, #0x7fffffff",
            ),
            (
                |a| a.mov_imm_w(10, 0x0001_0000),
                &[0x52a0_002a],
                "mov w10, #0x10000",
            ),
            (
                |a| a.mov_imm_x(9, 0x0001_2345_6789_abcd),
                &[0xd295_79a9, 0xf2ac_f129, 0xf2c4_68a9, 0xf2e0_0029],
                "mov x9, #0x123456789abcd",
            ),
            (
                |a| a.lsl_imm(false, 1, 2, 3),
                &[0x531d_7041],
                "lsl w1, w2, #3",
            ),
            (
                |a| a.lsr_imm(false, 10, 9, 10),
                &[0x530a_7d2a],
                "lsr w10, w9, #10",
            ),
            (
                |a| a.asr_imm(false, 1, 2, 31),
                &[0x131f_7c41],
                "asr w1, w2, #31",
            ),
            (
                |a| a.asr_imm(true, 16, 16, 31),
                &[0x935f_fe10],
                "asr x16, x16, #31",
            ),
            (
                |a| a.lsr_imm(true, 16, 16, 63),
                &[0xd37f_fe10],
                "lsr x16, x16, #63",
            ),
            (
                |a| a.lsl_imm(true, 16, 16, 32),
                &[0xd360_7e10],
                "lsl x16, x16, #32",
            ),
            (
                |a| a.ubfx(false, 10, 10, 1, 1),
                &[0x5301_054a],
                "ubfx w10, w10, #1, #1",
            ),
            (
                |a| a.ubfx(true, 17, 0, 1, 14),
                &[0xd341_3811],
                "ubfx x17, x0, #1, #14",
            ),
            (
                |a| a.sbfx(false, 1, 2, 0, 6),
                &[0x1300_1441],
                "sbfx w1, w2, #0, #6",
            ),
            (
                |a| a.bfi(false, 12, 9, 16, 16),
                &[0x3310_3d2c],
                "bfi w12, w9, #16, #16",
            ),
            (
                |a| a.bfi(true, 8, 16, 5, 1),
                &[0xb37b_0208],
                "bfi x8, x16, #5, #1",
            ),
            (|a| a.ext_w(true, 1, 2, 16), &[0x1300_3c41], "sxth w1, w2"),
            (|a| a.ext_w(false, 1, 2, 8), &[0x5300_1c41], "uxtb w1, w2"),
            (|a| a.sxtw(16, 2), &[0x9340_7c50], "sxtw x16, w2"),
            (
                |a| a.shiftv(false, 0, 1, 2, 3),
                &[0x1ac3_2041],
                "lsl w1, w2, w3",
            ),
            (
                |a| a.shiftv(false, 2, 1, 2, 3),
                &[0x1ac3_2841],
                "asr w1, w2, w3",
            ),
            (
                |a| a.shiftv(true, 1, 1, 2, 3),
                &[0x9ac3_2441],
                "lsr x1, x2, x3",
            ),
            (|a| a.mul(false, 1, 2, 3), &[0x1b03_7c41], "mul w1, w2, w3"),
            (
                |a| a.mull(true, 16, 19, 20),
                &[0x9b34_7e70],
                "smull x16, w19, w20",
            ),
            (
                |a| a.mull(false, 16, 19, 20),
                &[0x9bb4_7e70],
                "umull x16, w19, w20",
            ),
            (
                |a| a.smaddl(16, 19, 20, 17),
                &[0x9b34_4670],
                "smaddl x16, w19, w20, x17",
            ),
            (|a| a.cls(false, 1, 2), &[0x5ac0_1441], "cls w1, w2"),
            (|a| a.clz(false, 1, 2), &[0x5ac0_1041], "clz w1, w2"),
            (
                |a| a.csel(false, 7, ZR, 7, Cond::Eq),
                &[0x1a87_03e7],
                "csel w7, wzr, w7, eq",
            ),
            (|a| a.cset(16, Cond::Lt), &[0x1a9f_a7f0], "cset w16, lt"),
            (|a| a.cset(16, Cond::Cs), &[0x1a9f_37f0], "cset w16, hs"),
            (
                |a| a.ccmp_imm(false, 3, 0, 0, Cond::Cs),
                &[0x7a40_2860],
                "ccmp w3, #0, #0, hs",
            ),
            (|a| a.mrs_nzcv(16), &[0xd53b_4210], "mrs x16, nzcv"),
            (|a| a.msr_nzcv(16), &[0xd51b_4210], "msr nzcv, x16"),
            (
                |a| a.mem_imm(Mem::LdrX, 8, 2, 8),
                &[0xf940_0448],
                "ldr x8, [x2, #8]",
            ),
            (
                |a| a.mem_imm(Mem::StrW, 12, 3, 224),
                &[0xb900_e06c],
                "str w12, [x3, #224]",
            ),
            (
                |a| a.mem_imm(Mem::Strh, 1, 2, 2),
                &[0x7900_0441],
                "strh w1, [x2, #2]",
            ),
            (
                |a| a.mem_reg(Mem::Ldrb, 10, 5, 10),
                &[0x386a_68aa],
                "ldrb w10, [x5, x10]",
            ),
            (
                |a| a.mem_uxtw(Mem::LdrW, 1, 5, 19),
                &[0xb873_48a1],
                "ldr w1, [x5, w19, uxtw]",
            ),
            (
                |a| a.mem_uxtw(Mem::Ldrsh, 1, 5, 19),
                &[0x78f3_48a1],
                "ldrsh w1, [x5, w19, uxtw]",
            ),
            (
                |a| a.mem_uxtw(Mem::Strb, 1, 5, 19),
                &[0x3833_48a1],
                "strb w1, [x5, w19, uxtw]",
            ),
            (
                |a| a.pair(false, 29, 30, SP, -96, true, false),
                &[0xa9ba_7bfd],
                "stp x29, x30, [sp, #-96]!",
            ),
            (
                |a| a.pair(true, 29, 30, SP, 96, false, true),
                &[0xa8c6_7bfd],
                "ldp x29, x30, [sp], #96",
            ),
            (
                |a| a.pair(false, 19, 20, SP, 16, false, false),
                &[0xa901_53f3],
                "stp x19, x20, [sp, #16]",
            ),
            (
                |a| a.pair(true, 19, 20, SP, 16, false, false),
                &[0xa941_53f3],
                "ldp x19, x20, [sp, #16]",
            ),
            (
                |a| a.pair_w(true, 19, 20, 15, 8),
                &[0x2941_51f3],
                "ldp w19, w20, [x15, #8]",
            ),
            (
                |a| a.pair_w(false, 9, 10, 15, 40),
                &[0x2905_29e9],
                "stp w9, w10, [x15, #40]",
            ),
            (|a| a.rbit(false, 16, 0), &[0x5ac0_0010], "rbit w16, w0"),
            (|a| a.br(1), &[0xd61f_0020], "br x1"),
            (|a| a.blr(16), &[0xd63f_0200], "blr x16"),
            (|a| a.ret(), &[0xd65f_03c0], "ret"),
        ];
        for (f, want, text) in cases {
            let got = one(f);
            assert_eq!(&got[..], *want, "{text}: {got:08x?} != {want:08x?}");
        }
    }

    #[test]
    fn branches_match_clang() {
        // 0: b.lt 3 / 1: cbz x1, 3 / 2: tbnz w10, #2, 0 / 3: b 0 / 4: tbz w10, #0, 3 /
        // 5: tbnz x7, #63, 0 / 6: cbnz w3, 0
        let mut a = Asm::new();
        let top = a.label();
        let l3 = a.label();
        a.bind(top);
        a.bcond(Cond::Lt, l3);
        a.cb(false, true, 1, l3);
        a.tb(true, 10, 2, top);
        a.bind(l3);
        a.b(top);
        a.tb(false, 10, 0, l3);
        a.tb(true, 7, 63, top);
        a.cb(true, false, 3, top);
        let got = a.finish().unwrap().0;
        let want = [
            0x5400_006b,
            0xb400_0041,
            0x3717_ffca,
            0x17ff_fffd,
            0x3607_ffea,
            0xb7ff_ff67,
            0x35ff_ff43,
        ];
        assert_eq!(got, want, "{got:08x?}");
    }

    #[test]
    fn cold_section_follows_the_hot_one() {
        let mut a = Asm::new();
        let c = a.label();
        a.b(c);
        a.cold(true);
        a.bind(c);
        a.ret();
        a.cold(false);
        a.ret();
        let (code, labels) = a.finish().unwrap();
        assert_eq!(code, [0x1400_0002, 0xd65f_03c0, 0xd65f_03c0]);
        assert_eq!(labels[0], Some(2));
    }

    #[test]
    fn bitmask_immediates_round_trip() {
        // DecodeBitMasks of every 32-bit encoding, encoded again.
        for imms in 0..64u32 {
            for immr in 0..32u32 {
                let size = if imms & 0x20 == 0 {
                    32
                } else if imms & 0x10 == 0 {
                    16
                } else if imms & 0x08 == 0 {
                    8
                } else if imms & 0x04 == 0 {
                    4
                } else if imms & 0x02 == 0 {
                    2
                } else {
                    continue;
                };
                let s = imms & (size - 1);
                if s == size - 1 || immr >= size {
                    continue;
                }
                let run = (1u64 << (s + 1)) - 1;
                let mask = (1u64 << size) - 1;
                let e = if immr == 0 {
                    run
                } else {
                    ((run >> immr) | (run << (size - immr))) & mask
                };
                let mut v = 0u64;
                let mut k = 0;
                while k < 32 {
                    v |= e << k;
                    k += size;
                }
                let (n, r, i) = bitmask(v, 32).expect("encodable");
                assert_eq!((n, r, i), (0, immr, imms), "{v:#x}");
            }
        }
        assert!(bitmask(0x1004, 32).is_none());
    }
}
