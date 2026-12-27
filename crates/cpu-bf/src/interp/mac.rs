//! The multiplier units: 16 x 16 products with the MMOD modes, accumulation into the 40-bit
//! accumulators, extraction to registers with rounding and saturation; the Blackfin+ 32 x 32
//! MAC through the 72-bit pair `A1:0`; the complex MAC.
//!
//! Sources: PRM "Multiply Accumulators (MACs)" (pp. 2-21 to 2-33): the product formats, "Placing
//! MAC Results in Accumulator Registers", "Rounding or Saturating MAC Results", "32-bit MAC Data
//! Flow Details", "16-bit MAC Data Flow Details", and "MAC Instruction Options" (the mode
//! definitions, pp. 2-31 to 2-33); the mode tables MMOD0/MMOD1/MMODE (pp. 8-275 to 8-278),
//! M32MMOD/M32MMOD1/M32MMOD2 (pp. 8-287 to 8-289), CMODE and NARROWING_CMODE (pp. 8-265,
//! 8-280); the instruction pages Mac16 (p. 8-69), Mac16WithMv (p. 8-70), Mac32 (p. 8-72),
//! Mac32WithMv (p. 8-74), Mac32Cmplx (p. 8-76) and following.
//!
//! Decisions the PRM leaves open are listed in `docs/interpreter.md`.

use super::alu::*;

/// 16-bit MMOD codes (MMOD table, p. 8-265).
pub const MM_DEFAULT: u32 = 0;
pub const MM_S2RND: u32 = 1;
pub const MM_T: u32 = 2;
pub const MM_W32: u32 = 3;
pub const MM_FU: u32 = 4;
pub const MM_TFU: u32 = 6;
pub const MM_IS: u32 = 8;
pub const MM_ISS2: u32 = 9;
pub const MM_IH: u32 = 11;
pub const MM_IU: u32 = 12;

/// Modes whose accumulator is an unsigned number, of 0 to 2^40 - 1 (the FU, TFU and IU rows of
/// the MMOD tables); the (M) option makes it a signed one.
pub fn unsigned16(mmod: u32) -> bool {
    matches!(mmod, MM_FU | MM_TFU | MM_IU)
}

fn integer16(mmod: u32) -> bool {
    matches!(mmod, MM_IS | MM_ISS2 | MM_IH | MM_IU)
}

/// A 16 x 16 product in the accumulator's 40-bit range. Signed fractional modes left-shift the
/// product by one to remove the redundant sign bit (p. 2-22); unsigned, integer and mixed modes
/// do not (pp. 2-31 to 2-33). `mixed` is the (M) option: the first operand signed, the second
/// unsigned, no shift. W32 maps 0x8000 x 0x8000 to 0x7FFFFFFF (p. 2-33).
pub fn product16(a: u16, b: u16, mmod: u32, mixed: bool) -> i64 {
    if mixed {
        return i64::from(a as i16) * i64::from(b);
    }
    if unsigned16(mmod) {
        return i64::from(a) * i64::from(b);
    }
    let p = i64::from(a as i16) * i64::from(b as i16);
    if integer16(mmod) {
        p
    } else if mmod == MM_W32 && a == 0x8000 && b == 0x8000 {
        0x7fff_ffff
    } else {
        p << 1
    }
}

/// Apply a MAC operation (0: `=`, 1: `+=`, 2: `-=`) to a 40-bit accumulator with 40-bit
/// saturation (p. 1-10), or 32-bit saturation under W32 (p. 8-69): returns the new
/// accumulator and the overflow (AVn) indication. `unsigned`: the mode saturates between 0 and
/// 0xFF_FFFF_FFFF (the MMOD tables, "saturate accumulator to maintain 8.32 precision").
pub fn accumulate(acc: i64, product: i64, op: u32, w32: bool, unsigned: bool) -> (i64, bool) {
    let old = if unsigned {
        unsigned40(acc)
    } else {
        i128::from(acc)
    };
    let v: i128 = match op {
        0 => i128::from(product),
        1 => old + i128::from(product),
        _ => old - i128::from(product),
    };
    if unsigned {
        let r = v.clamp(0, (1 << 40) - 1);
        return (acc_i64(r as u64), r != v);
    }
    if w32 {
        let (r, o) = sat32(v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
        (i64::from(r as i32), o)
    } else {
        sat40(v)
    }
}

/// Extract a 40-bit value to a 16-bit register half per the MMOD1 modes (p. 8-276, options
/// pp. 2-31 to 2-33): fractional modes take the rounded upper half, (T) truncates, integer
/// modes take the saturated value, ISS2 scales by two, IH rounds the integer at bit 16.
/// `biased` is `ASTAT.RND_MOD`. Returns (value, saturated).
pub fn extract16(acc: i64, mmod: u32, biased: bool) -> (u16, bool) {
    let a = i128::from(acc);
    match mmod {
        MM_DEFAULT => sat16(round_at(a, 16, biased) as i64),
        MM_S2RND => sat16(round_at(a << 1, 16, biased) as i64),
        MM_T => sat16(acc >> 16),
        MM_W32 => sat16(round_at(a, 16, biased) as i64),
        MM_FU => satu16(round_at(unsigned40(acc), 16, biased) as i64),
        MM_TFU => satu16((unsigned40(acc) >> 16) as i64),
        MM_IS => sat16(acc),
        MM_ISS2 => sat16(acc << 1),
        MM_IH => {
            let (s, o1) = sat32(acc);
            let (t, o2) = sat32(i64::from(s as i32) + 0x8000);
            (((t as i32) >> 16) as u16, o1 || o2)
        }
        MM_IU => satu16(unsigned40(acc) as i64),
        _ => sat16(acc >> 16),
    }
}

/// The accumulator read as an unsigned 40-bit quantity (FU/TFU/IU modes).
fn unsigned40(acc: i64) -> i128 {
    i128::from((acc as u64) & 0xff_ffff_ffff)
}

/// Extract a 40-bit value to a 32-bit register per the MMODE modes (p. 8-278): saturation to
/// 32 bits, signed or unsigned, with ISS2/S2RND scaling by two first. No rounding for 32-bit
/// destinations (p. 2-12: rounding is at bit 16 of 40-bit results).
pub fn extract32(acc: i64, mmod: u32) -> (u32, bool) {
    match mmod {
        MM_FU | MM_IU => satu32(unsigned40(acc)),
        MM_S2RND | MM_ISS2 => sat32(acc << 1),
        _ => sat32(acc),
    }
}

/// 32 x 32 M32MMOD code fields (pp. 8-287 to 8-289): bit 3 mixed, bit 2 unsigned, bit 1
/// integer, bit 0 truncate (fractional) or no-saturate (integer).
pub fn m32_mixed(mmod: u32) -> bool {
    mmod & 8 != 0
}
pub fn m32_unsigned(mmod: u32) -> bool {
    mmod & 4 != 0
}
pub fn m32_integer(mmod: u32) -> bool {
    mmod & 2 != 0
}
pub fn m32_flag0(mmod: u32) -> bool {
    mmod & 1 != 0
}

/// A 32 x 32 product in the 72-bit pair's range (p. 2-24): signed fractional shifted left by
/// one, integer and unsigned unshifted, mixed = first signed, second unsigned.
#[inline]
pub fn product32(a: u32, b: u32, mmod: u32) -> i128 {
    if m32_mixed(mmod) {
        return i128::from(a as i32) * i128::from(b);
    }
    if m32_unsigned(mmod) {
        return i128::from(a) * i128::from(b);
    }
    let p = i128::from(a as i32) * i128::from(b as i32);
    if m32_integer(mmod) {
        p
    } else {
        p << 1
    }
}

/// `Dreg = Dreg * Dreg` in the MAC syntax (the 32 x 32 multiply to one register, M32MMOD1,
/// p. 8-288): the product extracted to 32 bits, and whether it saturated (V).
#[inline]
pub fn mult32(a: u32, b: u32, mmod: u32, biased: bool) -> (u32, bool) {
    extract32_from72(product32(a, b, mmod), mmod, biased)
}

/// What an accumulating 32 x 32 Dsp32Mult row (OP1 = 01, MM clear: Mac32 p. 8-72, Mac32WithMv
/// p. 8-74, the pair move of p. 8-289) changes.
pub struct Mac32Out {
    /// With OP0 != 3: the new pair as (A0, A1) and AV0.
    pub acc: Option<(u64, u64, bool)>,
    /// With W0: the value for the destination register, the one for the next register of a
    /// pair (P), and V.
    pub dst: Option<(u32, Option<u32>, bool)>,
}

/// Run an accumulating 32 x 32 row (`w`, the 32-bit instruction) on the pair `a0`/`a1` with
/// the sources `src0`/`src1` and ASTAT.RND_MOD `biased`; the interpreter and the translator's
/// `h_mac` (through `exec::apply_mac`) both apply the result.
pub fn mac32(a0: u64, a1: u64, src0: u32, src1: u32, w: u32, biased: bool) -> Mac32Out {
    let mmod = (w >> 21) & 15;
    let p = (w >> 19) & 1 != 0;
    let w0 = (w >> 13) & 1 != 0;
    let op0 = (w >> 11) & 3;
    let unsigned = m32_unsigned(mmod) && !m32_mixed(mmod);
    let mut acc = pair_from(a0, a1);
    if unsigned {
        acc &= PAIR_MAX;
    }
    let mut out = Mac32Out {
        acc: None,
        dst: None,
    };
    if op0 != 3 {
        let prod = product32(src0, src1, mmod);
        let (r, ov) = accumulate72(acc, prod, op0, unsigned);
        acc = r;
        let (a0, a1) = pair_to(r);
        out.acc = Some((a0, a1, ov));
    }
    if w0 {
        out.dst = Some(if p {
            let (r, o) = extract64_from72(acc, mmod);
            (r as u32, Some((r >> 32) as u32), o)
        } else {
            let (r, o) = extract32_from72(acc, mmod, biased);
            (r, None, o)
        });
    }
    out
}

/// The largest unsigned number of the 72-bit pair.
const PAIR_MAX: i128 = (1 << 72) - 1;

/// Apply a MAC operation to the 72-bit pair with 72-bit saturation (p. 1-11), `unsigned`
/// between 0 and [`PAIR_MAX`].
pub fn accumulate72(acc: i128, product: i128, op: u32, unsigned: bool) -> (i128, bool) {
    let v = match op {
        0 => product,
        1 => acc + product,
        _ => acc - product,
    };
    if unsigned {
        let r = v.clamp(0, PAIR_MAX);
        return (r, r != v);
    }
    sat72(v)
}

/// Extract a 72-bit (or 65-bit product) value to a 32-bit register (M32MMOD1/M32MMOD2,
/// pp. 8-288, 8-289; p. 2-25): fractional modes take the upper half rounded at bit 32 (T
/// truncates), integer modes the lower half saturated (NS: the low bits).
#[inline]
pub fn extract32_from72(v: i128, mmod: u32, biased: bool) -> (u32, bool) {
    let unsigned = m32_unsigned(mmod) && !m32_mixed(mmod);
    if m32_integer(mmod) {
        if m32_flag0(mmod) {
            return (v as u32, false);
        }
        if unsigned {
            satu32(v)
        } else {
            let (r, o) = sat64(v);
            let (r, o2) = sat32(r);
            (r, o || o2)
        }
    } else {
        let hi = if m32_flag0(mmod) {
            v >> 32
        } else {
            round_at(v, 32, biased)
        };
        if unsigned {
            satu32(hi)
        } else {
            let (r, o) = sat64(hi);
            let (r, o2) = sat32(r);
            (r, o || o2)
        }
    }
}

/// Extract a 72-bit value to a 64-bit register pair (p. 2-25: "with saturation" unless NS).
pub fn extract64_from72(v: i128, mmod: u32) -> (u64, bool) {
    let unsigned = m32_unsigned(mmod) && !m32_mixed(mmod);
    if m32_integer(mmod) && m32_flag0(mmod) {
        return (v as u64, false);
    }
    if unsigned {
        satu64(v)
    } else {
        let (r, o) = sat64(v);
        (r as u64, o)
    }
}

/// The 72-bit pair from A1 (upper, its X byte the sign extension) and A0.W (p. 2-22).
pub fn pair_from(a0: u64, a1: u64) -> i128 {
    (i128::from(acc_i64(a1)) << 32) | i128::from(a0 as u32)
}

/// Split a 72-bit value into A1 (40 bits) and A0 (A0.W, A0.X zero, p. 2-23).
pub fn pair_to(v: i128) -> (u64, u64) {
    let a0 = (v as u64) & 0xffff_ffff;
    let a1 = acc_from_i64((v >> 32) as i64);
    (a0, a1)
}

/// A complex 16-bit product (p. 8-76): `a` and `b` hold (imag.H, real.L); `conj` 1 conjugates
/// `b`, 2 conjugates both. Fractional modes shift each partial product left by one; `is`
/// does not. Returns (real, imaginary) in the 40-bit range.
pub fn cmul(a: u32, b: u32, conj: u32, is: bool) -> (i64, i64) {
    let ar = i64::from(a as u16 as i16);
    let mut ai = i64::from((a >> 16) as u16 as i16);
    let br = i64::from(b as u16 as i16);
    let mut bi = i64::from((b >> 16) as u16 as i16);
    if conj >= 1 {
        bi = -bi;
    }
    if conj >= 2 {
        ai = -ai;
    }
    let re = ar * br - ai * bi;
    let im = ar * bi + ai * br;
    if is {
        (re, im)
    } else {
        (re << 1, im << 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_product_doubles() {
        assert_eq!(product16(3, 4, MM_DEFAULT, false), 24);
        assert_eq!(product16(3, 4, MM_IS, false), 12);
        assert_eq!(product16(0x8000, 0x8000, MM_DEFAULT, false), 0x8000_0000);
        assert_eq!(product16(0x8000, 0x8000, MM_W32, false), 0x7fff_ffff);
        assert_eq!(product16(0xffff, 2, MM_FU, false), 0x1fffe);
        assert_eq!(product16(0xffff, 2, MM_IS, false), -2);
    }

    #[test]
    fn extraction() {
        // 0.5 * 0.5 fractional = 0.25: 0x2000_0000 in the accumulator, 0x2000 in a half.
        let p = product16(0x4000, 0x4000, MM_DEFAULT, false);
        assert_eq!(p, 0x2000_0000);
        assert_eq!(extract16(p, MM_DEFAULT, false), (0x2000, false));
        assert_eq!(extract16(0x7fff_ffff, MM_DEFAULT, false), (0x7fff, true));
        assert_eq!(extract16(12, MM_IS, false), (12, false));
        assert_eq!(extract16(0x1_0000, MM_IS, false), (0x7fff, true));
        assert_eq!(extract32(0x1_0000_0000, MM_DEFAULT), (0x7fff_ffff, true));
        assert_eq!(
            extract32(-3, MM_FU),
            (0xffff_ffff, true),
            "read as unsigned 40-bit"
        );
    }

    #[test]
    fn pair_round_trip() {
        let v: i128 = -(1i128 << 40) + 5;
        let (a0, a1) = pair_to(v);
        assert_eq!(pair_from(a0, a1), v);
    }
}
