//! The multiplier operations as inline IR (`docs/translator.md`,
//! "Multiply and MAC inline"): `Dreg = Dreg * Dreg` (`Plan::Mult32`), the 16 x 16 MAC and
//! multiply rows (`MacKind::Trad`, `MacKind::Mult16`) and the 32 x 32 product to a register
//! pair, each specialised at translation time on the instruction's constant fields. The
//! semantics are the interpreter's (`interp::mac`, `exec::apply_mac`, PRM pp. 2-21 to 2-33 and
//! the mode tables pp. 8-265 to 8-289), restated on 64-bit values: every 16-bit row and every
//! 32 x 32 product fits a signed or unsigned 64-bit value, the doubled signed fractional
//! 32 x 32 product excepted, which is carried halved (see [`Prod`]). The accumulating 32 x 32
//! rows (the 72-bit pair) and the complex rows still call `h_mac`; `h_mult32` and `h_mac` stay
//! the reference the tests compare against (`tests/mac_inline.rs`).

use super::*;
use crate::interp::alu::{ACC_MAX, ACC_MIN};
use crate::interp::mac::{
    m32_flag0, m32_integer, m32_mixed, m32_unsigned, unsigned16, MM_DEFAULT, MM_FU, MM_IH, MM_IS,
    MM_ISS2, MM_IU, MM_S2RND, MM_TFU, MM_W32,
};

/// A 32 x 32 product as an `I64` value.
#[derive(Clone, Copy)]
enum Prod {
    /// Exact, signed.
    S(Value),
    /// Exact, unsigned.
    U(Value),
    /// The signed fractional product, whose value is twice the signed `p` held (65 bits).
    F(Value),
}

impl Emitter<'_, '_> {
    fn i64c(&mut self, v: i64) -> Value {
        self.b.ins().iconst(I64, v)
    }

    /// `x` (signed `I64`) clamped to `[lo, hi]`, and whether it was outside (`I32` 0/1).
    fn clamp(&mut self, x: Value, lo: i64, hi: i64) -> (Value, Value) {
        let gt = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, x, hi);
        let lt = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, lo);
        let h = self.i64c(hi);
        let l = self.i64c(lo);
        let v = self.b.ins().select(gt, h, x);
        let v = self.b.ins().select(lt, l, v);
        let o = self.b.ins().bor(gt, lt);
        let o = self.b.ins().uextend(I32, o);
        (v, o)
    }

    /// `x` (unsigned `I64`) clamped to `hi`, and whether it was above.
    fn clamp_u(&mut self, x: Value, hi: i64) -> (Value, Value) {
        let gt = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, x, hi);
        let h = self.i64c(hi);
        let v = self.b.ins().select(gt, h, x);
        let o = self.b.ins().uextend(I32, gt);
        (v, o)
    }

    /// `alu::round_at(v, bit, biased)` on a value that `v + 2^(bit-1)` does not overflow;
    /// `biased` is ASTAT.RND_MOD as an `I32` 0/1. `arith`: the shift is arithmetic (else the
    /// value is unsigned).
    fn round_at_v(&mut self, v: Value, bit: i64, biased: Value, arith: bool) -> Value {
        let half = 1i64 << (bit - 1);
        let t = self.b.ins().iadd_imm_s(v, half);
        let r = if arith {
            self.b.ins().sshr_imm_s(t, bit)
        } else {
            self.b.ins().ushr_imm_s(t, bit)
        };
        let m = self.b.ins().band_imm_s(v, (1i64 << bit) - 1);
        let tie = self.b.ins().icmp_imm_s(IntCC::Equal, m, half);
        let unb = self.b.ins().icmp_imm_s(IntCC::Equal, biased, 0);
        let even = self.b.ins().band(tie, unb);
        let r2 = self.b.ins().band_imm_s(r, !1);
        self.b.ins().select(even, r2, r)
    }

    /// ASTAT.RND_MOD (`biased`) as an `I32` 0/1: no compiled operation writes it, so the word
    /// loaded at entry (or after a slow call) is current.
    fn rnd_mod(&mut self) -> Value {
        let a = self.astat_in();
        let r = self.b.ins().ushr_imm_s(a, 8);
        self.b.ins().band_imm_s(r, 1)
    }

    fn dreg(n: u32) -> Loc {
        Loc::Off((offset_of!(Regs, r) + 4 * n as usize) as u32)
    }

    /// AVn = `v`, AVnS sticky.
    fn set_av(&mut self, n: u8, v: Value) {
        let (f, fs) = if n == 0 {
            (F_AV0, F_AV0S)
        } else {
            (F_AV1, F_AV1S)
        };
        self.set_flag(f, v);
        let s = self.flag(fs);
        let s = self.b.ins().bor(s, v);
        self.set_flag(fs, s);
    }

    /// A 16-bit half of `x` (`I32`): `h` 0 the low half, 1 the high half, as an `I32`.
    fn half(&mut self, x: Value, h: u32) -> Value {
        if h == 0 {
            self.b.ins().band_imm_s(x, 0xffff)
        } else {
            self.b.ins().ushr_imm_s(x, 16)
        }
    }

    fn sext16_64(&mut self, x: Value) -> Value {
        let s = self.b.ins().ishl_imm_s(x, 16);
        let s = self.b.ins().sshr_imm_s(s, 16);
        self.b.ins().sextend(I64, s)
    }

    /// `mac::product16` on two halves (`I32` 0..0xffff): an `I64`.
    fn product16_v(&mut self, a: Value, b: Value, mmod: u32, mixed: bool) -> Value {
        if mixed {
            let x = self.sext16_64(a);
            let y = self.b.ins().uextend(I64, b);
            return self.b.ins().imul(x, y);
        }
        if matches!(mmod, MM_FU | MM_TFU | MM_IU) {
            let x = self.b.ins().uextend(I64, a);
            let y = self.b.ins().uextend(I64, b);
            return self.b.ins().imul(x, y);
        }
        let x = self.sext16_64(a);
        let y = self.sext16_64(b);
        let p = self.b.ins().imul(x, y);
        if matches!(mmod, MM_IS | MM_ISS2 | MM_IH | MM_IU) {
            return p;
        }
        let d = self.b.ins().ishl_imm_s(p, 1);
        if mmod == MM_W32 {
            // 0x8000 x 0x8000 to 0x7FFFFFFF (p. 2-33).
            let ea = self.b.ins().icmp_imm_s(IntCC::Equal, a, 0x8000);
            let eb = self.b.ins().icmp_imm_s(IntCC::Equal, b, 0x8000);
            let both = self.b.ins().band(ea, eb);
            let m = self.i64c(0x7fff_ffff);
            return self.b.ins().select(both, m, d);
        }
        d
    }

    /// `mac::accumulate` (op 0 `=`, 1 `+=`, 2 `-=`) on a signed 40-bit accumulator value: the
    /// new value and AVn. Every operand fits 41 bits, so the sum is exact in 64. `unsigned`: the
    /// accumulator is a number of 0 to 2^40 - 1, and so is the new value.
    fn accumulate_v(
        &mut self,
        acc: Value,
        prod: Value,
        op: u32,
        w32: bool,
        unsigned: bool,
    ) -> (Value, Value) {
        let acc = if unsigned {
            self.b.ins().band_imm_s(acc, 0xff_ffff_ffff)
        } else {
            acc
        };
        let v = match op {
            0 => prod,
            1 => self.b.ins().iadd(acc, prod),
            _ => self.b.ins().isub(acc, prod),
        };
        if unsigned {
            self.clamp(v, 0, 0xff_ffff_ffff)
        } else if w32 {
            self.clamp(v, i64::from(i32::MIN), i64::from(i32::MAX))
        } else {
            self.clamp(v, ACC_MIN, ACC_MAX)
        }
    }

    /// The accumulator `n` as a signed 40-bit value (`alu::acc_i64`).
    fn acc_signed(&mut self, n: u8) -> Value {
        let a = self.load_acc(n);
        let a = self.b.ins().ishl_imm_s(a, 24);
        self.b.ins().sshr_imm_s(a, 24)
    }

    /// Store a signed accumulator value as its 40-bit image (`alu::acc_from_i64`).
    fn store_acc_signed(&mut self, n: u8, v: Value) {
        let img = self.b.ins().band_imm_s(v, 0xff_ffff_ffff);
        self.st(img, Self::acc_off(n));
    }

    /// `mac::extract16`: the half (`I32` 0..0xffff) and whether it saturated.
    fn extract16_v(&mut self, acc: Value, mmod: u32, biased: Value) -> (Value, Value) {
        let s16 = (i64::from(i16::MIN), i64::from(i16::MAX));
        let (v, o) = match mmod {
            MM_DEFAULT | MM_W32 => {
                let r = self.round_at_v(acc, 16, biased, true);
                self.clamp(r, s16.0, s16.1)
            }
            MM_S2RND => {
                let d = self.b.ins().ishl_imm_s(acc, 1);
                let r = self.round_at_v(d, 16, biased, true);
                self.clamp(r, s16.0, s16.1)
            }
            MM_FU => {
                let u = self.b.ins().band_imm_s(acc, 0xff_ffff_ffff);
                let r = self.round_at_v(u, 16, biased, false);
                self.clamp(r, 0, 0xffff)
            }
            MM_TFU => {
                let u = self.b.ins().band_imm_s(acc, 0xff_ffff_ffff);
                let r = self.b.ins().ushr_imm_s(u, 16);
                self.clamp(r, 0, 0xffff)
            }
            MM_IS => self.clamp(acc, s16.0, s16.1),
            MM_ISS2 => {
                let d = self.b.ins().ishl_imm_s(acc, 1);
                self.clamp(d, s16.0, s16.1)
            }
            MM_IH => {
                let s32 = (i64::from(i32::MIN), i64::from(i32::MAX));
                let (s, o1) = self.clamp(acc, s32.0, s32.1);
                let t = self.b.ins().iadd_imm_s(s, 0x8000);
                let (t, o2) = self.clamp(t, s32.0, s32.1);
                let r = self.b.ins().sshr_imm_s(t, 16);
                let o = self.b.ins().bor(o1, o2);
                (r, o)
            }
            MM_IU => {
                let u = self.b.ins().band_imm_s(acc, 0xff_ffff_ffff);
                self.clamp(u, 0, 0xffff)
            }
            // MM_T and the codes the table leaves unnamed.
            _ => {
                let r = self.b.ins().sshr_imm_s(acc, 16);
                self.clamp(r, s16.0, s16.1)
            }
        };
        let v = self.b.ins().ireduce(I32, v);
        let v = self.b.ins().band_imm_s(v, 0xffff);
        (v, o)
    }

    /// `mac::extract32`: the word and whether it saturated.
    fn extract32_v(&mut self, acc: Value, mmod: u32) -> (Value, Value) {
        let (v, o) = match mmod {
            MM_FU | MM_IU => {
                let u = self.b.ins().band_imm_s(acc, 0xff_ffff_ffff);
                self.clamp(u, 0, 0xffff_ffff)
            }
            MM_S2RND | MM_ISS2 => {
                let d = self.b.ins().ishl_imm_s(acc, 1);
                self.clamp(d, i64::from(i32::MIN), i64::from(i32::MAX))
            }
            _ => self.clamp(acc, i64::from(i32::MIN), i64::from(i32::MAX)),
        };
        (self.b.ins().ireduce(I32, v), o)
    }

    /// `mac::product32` of two words (`I32`).
    fn product32_v(&mut self, a: Value, b: Value, mmod: u32) -> Prod {
        if m32_mixed(mmod) {
            let x = self.b.ins().sextend(I64, a);
            let y = self.b.ins().uextend(I64, b);
            return Prod::S(self.b.ins().imul(x, y));
        }
        if m32_unsigned(mmod) {
            let x = self.b.ins().uextend(I64, a);
            let y = self.b.ins().uextend(I64, b);
            return Prod::U(self.b.ins().imul(x, y));
        }
        let x = self.b.ins().sextend(I64, a);
        let y = self.b.ins().sextend(I64, b);
        let p = self.b.ins().imul(x, y);
        if m32_integer(mmod) {
            Prod::S(p)
        } else {
            Prod::F(p)
        }
    }

    /// `mac::mult32` (`extract32_from72` of the product): the word and V.
    pub(super) fn mult32_v(&mut self, a: Value, b: Value, mmod: u32) -> (Value, Value) {
        let s32 = (i64::from(i32::MIN), i64::from(i32::MAX));
        let prod = self.product32_v(a, b, mmod);
        let (v, o) = if m32_integer(mmod) {
            // Integer modes (no F product): NS takes the low word, else saturate.
            let p = match prod {
                Prod::S(p) | Prod::U(p) | Prod::F(p) => p,
            };
            if m32_flag0(mmod) {
                let z = self.c32(0);
                return (self.b.ins().ireduce(I32, p), z);
            }
            match prod {
                Prod::U(p) => self.clamp_u(p, 0xffff_ffff),
                _ => self.clamp(p, s32.0, s32.1),
            }
        } else {
            // Fractional: the upper word, rounded at bit 32 or (T) truncated, saturated.
            let t = m32_flag0(mmod);
            match prod {
                Prod::S(p) => {
                    // Mixed: |p| < 2^63 - 2^32, so p + 2^31 does not overflow.
                    let hi = if t {
                        self.b.ins().sshr_imm_s(p, 32)
                    } else {
                        let r = self.rnd_mod();
                        self.round_at_v(p, 32, r, true)
                    };
                    self.clamp(hi, s32.0, s32.1)
                }
                Prod::U(p) => {
                    // p <= (2^32 - 1)^2, so p + 2^31 < 2^64; the result is below 2^32.
                    let hi = if t {
                        self.b.ins().ushr_imm_s(p, 32)
                    } else {
                        let r = self.rnd_mod();
                        self.round_at_v(p, 32, r, false)
                    };
                    self.clamp_u(hi, 0xffff_ffff)
                }
                Prod::F(p) => {
                    // The value is 2p: (2p) >> 32 = p >> 31, and rounding 2p at bit 32 is
                    // rounding p at bit 31 (the same carry, the same midpoint).
                    let hi = if t {
                        self.b.ins().sshr_imm_s(p, 31)
                    } else {
                        let r = self.rnd_mod();
                        self.round_at_v(p, 31, r, true)
                    };
                    self.clamp(hi, s32.0, s32.1)
                }
            }
        };
        (self.b.ins().ireduce(I32, v), o)
    }

    /// The 32 x 32 product to a register pair (`apply_mac`'s Mult32 with MM and P set,
    /// `extract64_from72`): the 64-bit value and V.
    fn mult64_v(&mut self, a: Value, b: Value, mmod: u32) -> (Value, Value) {
        let z = self.c32(0);
        match self.product32_v(a, b, mmod) {
            // Exact in 64 bits: NS, unsigned (below 2^64) and signed or mixed products alike.
            Prod::S(p) | Prod::U(p) => (p, z),
            Prod::F(p) => {
                // 2p overflows 64 bits only for MIN x MIN (p = 2^62).
                let ov = self.b.ins().icmp_imm_s(IntCC::Equal, p, 1i64 << 62);
                let d = self.b.ins().ishl_imm_s(p, 1);
                let m = self.i64c(i64::MAX);
                let v = self.b.ins().select(ov, m, d);
                (v, self.b.ins().uextend(I32, ov))
            }
        }
    }

    /// `Plan::Mac` inline when its row has an inline form; false leaves it to `h_mac`.
    pub(super) fn mac_inline(&mut self, w: u32, kind: u8) -> bool {
        let mmod = (w >> 21) & 15;
        let mm = (w >> 20) & 1 != 0;
        let p = (w >> 19) & 1 != 0;
        let dst = (w >> 6) & 7;
        match kind {
            1 | 2 => {
                if p && dst == 7 {
                    return false;
                }
                self.mac16(w, kind == 2);
                true
            }
            3 if mm && p && dst != 7 => {
                let a = self.load_loc(Self::dreg((w >> 3) & 7));
                let b = self.load_loc(Self::dreg(w & 7));
                let (v, o) = self.mult64_v(a, b, mmod);
                let lo = self.b.ins().ireduce(I32, v);
                let hi = self.b.ins().ushr_imm_s(v, 32);
                let hi = self.b.ins().ireduce(I32, hi);
                self.store_loc(Self::dreg(dst), lo);
                self.store_loc(Self::dreg(dst + 1), hi);
                self.set_v(o);
                true
            }
            _ => false,
        }
    }

    /// The 16-bit rows (`apply_mac`'s `Trad` and `Mult16` arm), in its order: unit 1, then
    /// unit 0; accumulators and AVn; extraction to halves or (P) words; V; AZ/AN for a pure
    /// move.
    fn mac16(&mut self, w: u32, mult: bool) {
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
        let dst = (w >> 6) & 7;
        let w32 = mmod == MM_W32;
        // Every read before any write: the sources, the destination a half merges into.
        let src0 = self.load_loc(Self::dreg((w >> 3) & 7));
        let src1 = self.load_loc(Self::dreg(w & 7));
        let cur = (!p && (w0 || w1)).then(|| self.load_loc(Self::dreg(dst)));
        let biased = (!p && (w0 || w1)).then(|| self.rnd_mod());
        let mut any_mac = false;
        let (mut res1, mut res0) = (None, None);
        if mult {
            if w1 {
                let a = self.half(src0, h01);
                let b = self.half(src1, h11);
                res1 = Some(self.product16_v(a, b, mmod, mm));
            }
            if w0 {
                let a = self.half(src0, h00);
                let b = self.half(src1, h10);
                res0 = Some(self.product16_v(a, b, mmod, false));
            }
        } else {
            let mut a1 = (op1 != 3 || w1).then(|| self.acc_signed(1));
            let mut a0 = (op0 != 3 || w0).then(|| self.acc_signed(0));
            if op1 != 3 {
                let a = self.half(src0, h01);
                let b = self.half(src1, h11);
                let prod = self.product16_v(a, b, mmod, mm);
                let (r, ov) =
                    self.accumulate_v(a1.unwrap(), prod, op1, w32, !mm && unsigned16(mmod));
                a1 = Some(r);
                self.store_acc_signed(1, r);
                self.set_av(1, ov);
                any_mac = true;
            }
            if op0 != 3 {
                let a = self.half(src0, h00);
                let b = self.half(src1, h10);
                let prod = self.product16_v(a, b, mmod, false);
                let (r, ov) = self.accumulate_v(a0.unwrap(), prod, op0, w32, unsigned16(mmod));
                a0 = Some(r);
                self.store_acc_signed(0, r);
                self.set_av(0, ov);
                any_mac = true;
            }
            if w1 {
                res1 = a1;
            }
            if w0 {
                res0 = a0;
            }
        }
        let mut sat: Option<Value> = None;
        let mut or = |e: &mut Self, o: Value| {
            sat = Some(match sat {
                Some(s) => e.b.ins().bor(s, o),
                None => o,
            });
        };
        let mut parts: Vec<Value> = Vec::new();
        let (mut hi16, mut lo16) = (None, None);
        if let Some(v) = res1 {
            if p {
                let (r, o) = self.extract32_v(v, mmod);
                self.store_loc(Self::dreg(dst + 1), r);
                or(self, o);
                parts.push(r);
            } else {
                let (r, o) = self.extract16_v(v, mmod, biased.unwrap());
                or(self, o);
                hi16 = Some(r);
                parts.push(r);
            }
        }
        if let Some(v) = res0 {
            if p {
                let (r, o) = self.extract32_v(v, mmod);
                self.store_loc(Self::dreg(dst), r);
                or(self, o);
                parts.push(r);
            } else {
                let (r, o) = self.extract16_v(v, mmod, biased.unwrap());
                or(self, o);
                lo16 = Some(r);
                parts.push(r);
            }
        }
        if !p && (hi16.is_some() || lo16.is_some()) {
            let cur = cur.unwrap();
            let h = match hi16 {
                Some(h) => self.b.ins().ishl_imm_s(h, 16),
                None => self.b.ins().band_imm_s(cur, 0xffff_0000u32 as i32 as i64),
            };
            let l = match lo16 {
                Some(l) => l,
                None => self.b.ins().band_imm_s(cur, 0xffff),
            };
            let r = self.b.ins().bor(h, l);
            self.store_loc(Self::dreg(dst), r);
        }
        if let Some(s) = sat {
            self.set_v(s);
            if !any_mac && !mult {
                // Pure accumulator-to-register moves set AZ/AN (pp. 8-52 to 8-56).
                let sign = if p { 31 } else { 15 };
                let mut z: Option<Value> = None;
                let mut n: Option<Value> = None;
                for &x in &parts {
                    let zx = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                    let zx = self.bool32(zx);
                    let nx = self.b.ins().ushr_imm_s(x, sign);
                    let nx = self.b.ins().band_imm_s(nx, 1);
                    z = Some(match z {
                        Some(a) => self.b.ins().bor(a, zx),
                        None => zx,
                    });
                    n = Some(match n {
                        Some(a) => self.b.ins().bor(a, nx),
                        None => nx,
                    });
                }
                self.set_flag(F_AZ, z.unwrap());
                self.set_flag(F_AN, n.unwrap());
            }
        }
    }
}
