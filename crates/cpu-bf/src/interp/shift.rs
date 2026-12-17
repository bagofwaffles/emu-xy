//! The barrel shifter: arithmetic and logical shifts of 16, 32 and 40 bits, rotates through CC,
//! sign-bit counting and the bit-field operations.
//!
//! Sources: PRM "Barrel Shifter" (pp. 2-33 to 2-36: register shifts take the magnitude from the
//! low six bits of a low half, "if this value exceeds 31, the shift result is 0" for logical
//! shifts), the instruction pages AShift32 (p. 8-110), AShift16 (p. 8-105), AShiftAcc
//! (p. 8-113), LShift (p. 8-119), ShiftRot32 (p. 8-102), ShiftRotAcc (p. 8-103), Shift_Ones
//! (p. 8-16), Shift_SignBits32 (p. 8-16), Shift_SignBitsAcc (p. 8-17), ShiftExpAdj32 (p. 8-205),
//! Shift_Extract (p. 8-26), Shift_Deposit (p. 8-23), BitMux (p. 8-18), Pack16Vec (p. 8-189),
//! ShiftAlign (p. 8-226), Shift_VitMax and Shift_DualVitMax (pp. 8-238, 8-239).

use super::alu::*;

/// A shift magnitude from a register: the low six bits of the low half, signed (p. 2-35).
pub fn magnitude6(v: u32) -> i32 {
    sext(u64::from(v & 0x3f), 6) as i32
}

/// Arithmetic shift of a 32-bit value: positive `n` shifts left (overflow when bits unlike the
/// sign are lost; saturating when `sat`), negative shifts right with sign fill. Returns
/// (result, overflow).
pub fn ashift32(v: u32, n: i32, sat: bool) -> (u32, bool) {
    if n == 0 {
        return (v, false);
    }
    if n < 0 {
        let k = (-n).min(31) as u32;
        return (((v as i32) >> k) as u32, false);
    }
    let s = v as i32;
    let overflow = if n >= 32 {
        s != 0
    } else {
        let kept = s >> (31 - n);
        kept != 0 && kept != -1
    };
    let r = if n >= 32 { 0 } else { v << n };
    if overflow && sat {
        (if s < 0 { 0x8000_0000 } else { 0x7fff_ffff }, true)
    } else {
        (r, overflow)
    }
}

/// Arithmetic shift of a 16-bit value, as [`ashift32`].
pub fn ashift16(v: u16, n: i32, sat: bool) -> (u16, bool) {
    if n == 0 {
        return (v, false);
    }
    if n < 0 {
        let k = (-n).min(15) as u32;
        return (((v as i16) >> k) as u16, false);
    }
    let s = v as i16;
    let overflow = if n >= 16 {
        s != 0
    } else {
        let kept = s >> (15 - n);
        kept != 0 && kept != -1
    };
    let r = if n >= 16 { 0 } else { v << n };
    if overflow && sat {
        (if s < 0 { 0x8000 } else { 0x7fff }, true)
    } else {
        (r, overflow)
    }
}

/// Arithmetic shift of a 40-bit accumulator value; overflow when bits unlike the sign are
/// lost (AVn). The result is not saturated (no saturation option exists for the accumulator
/// forms, p. 8-113).
pub fn ashift40(v: i64, n: i32) -> (i64, bool) {
    if n == 0 {
        return (v, false);
    }
    if n < 0 {
        let k = (-n).min(39) as u32;
        return (v >> k, false);
    }
    let overflow = if n >= 40 {
        v != 0
    } else {
        let kept = v >> (39 - n);
        kept != 0 && kept != -1
    };
    let r = if n >= 40 {
        0
    } else {
        acc_i64(acc_from_i64(v << n))
    };
    (r, overflow)
}

/// Logical shift of a 32-bit value (left for positive `n`); magnitudes of 32 or more give 0.
pub fn lshift32(v: u32, n: i32) -> u32 {
    if n >= 32 || n <= -32 {
        0
    } else if n >= 0 {
        v << n
    } else {
        v >> (-n)
    }
}

/// Logical shift of a 16-bit value.
pub fn lshift16(v: u16, n: i32) -> u16 {
    if n >= 16 || n <= -16 {
        0
    } else if n >= 0 {
        v << n
    } else {
        v >> (-n)
    }
}

/// Logical shift of a 40-bit value.
pub fn lshift40(v: u64, n: i32) -> u64 {
    let v = v & 0xff_ffff_ffff;
    if n >= 40 || n <= -40 {
        0
    } else if n >= 0 {
        (v << n) & 0xff_ffff_ffff
    } else {
        v >> (-n)
    }
}

/// Rotate a 32-bit value through CC (a 33-bit rotate, p. 8-102): positive `n` rotates left,
/// the bit leaving the top goes into CC and CC enters at the bottom. Returns (value, cc).
pub fn rot32(v: u32, n: i32, cc: bool) -> (u32, bool) {
    let mut x = u64::from(v) | (u64::from(cc) << 32);
    let n = n.clamp(-32, 32);
    for _ in 0..n.abs() {
        x = if n > 0 {
            ((x << 1) | (x >> 32)) & 0x1_ffff_ffff
        } else {
            ((x >> 1) | ((x & 1) << 32)) & 0x1_ffff_ffff
        };
    }
    (x as u32, x >> 32 != 0)
}

/// Rotate a 40-bit accumulator through CC (a 41-bit rotate, p. 8-103).
pub fn rot40(v: u64, n: i32, cc: bool) -> (u64, bool) {
    let mut x = (v & 0xff_ffff_ffff) | (u64::from(cc) << 40);
    let n = n.clamp(-40, 40);
    for _ in 0..n.abs() {
        x = if n > 0 {
            ((x << 1) | (x >> 40)) & 0x1ff_ffff_ffff
        } else {
            ((x >> 1) | ((x & 1) << 40)) & 0x1ff_ffff_ffff
        };
    }
    (x & 0xff_ffff_ffff, x >> 40 != 0)
}

/// Redundant sign bits of a 32-bit value: leading sign bits minus one, 0 to 31 (p. 8-16).
pub fn signbits32(v: u32) -> u16 {
    let s = v as i32;
    let n = if s < 0 {
        (!v).leading_zeros()
    } else {
        v.leading_zeros()
    };
    (n.max(1) - 1) as u16
}

/// Redundant sign bits of a 16-bit value, 0 to 15.
pub fn signbits16(v: u16) -> u16 {
    let n = if (v as i16) < 0 {
        (!v).leading_zeros()
    } else {
        v.leading_zeros()
    };
    (n.max(1) - 1) as u16
}

/// Redundant sign bits of a 40-bit accumulator: leading sign bits minus nine, -8 to 31
/// (p. 8-17); all zeros or all ones give 31.
pub fn signbits40(v: i64) -> u16 {
    if v == 0 || v == -1 {
        return 31;
    }
    let u = (v as u64) & 0xff_ffff_ffff;
    let n = if v < 0 {
        (!u & 0xff_ffff_ffff).leading_zeros() - 24
    } else {
        u.leading_zeros() - 24
    };
    (n as i32 - 9) as i16 as u16
}

/// `expadj`: the lesser of the sign-bit count and the threshold (p. 8-205).
pub fn expadj(sign_bits: u16, threshold: u16) -> u16 {
    sign_bits.min(threshold)
}

/// Bit-field extract (p. 8-26, Table 8-5): the pattern's bits 12:8 give the position of the
/// field's LSB and bits 4:0 its length; the field is zero- or sign-extended.
pub fn extract(v: u32, pat: u32, signed: bool) -> u32 {
    let pos = (pat >> 8) & 0x1f;
    let len = pat & 0x1f;
    if len == 0 {
        return 0;
    }
    let field = (v >> pos) & ((1u32 << len) - 1);
    if signed && field >> (len - 1) != 0 {
        field | (!0u32 << len)
    } else {
        field
    }
}

/// Bit-field deposit (p. 8-23, Table 8-4): the foreground register's bits 31:16 hold the
/// field, bits 12:8 the position of its LSB in the background and bits 4:0 its length (0 to
/// 16); the field replaces those bits of the background. With `signed`, the bits above the
/// field take the field's sign (a zero-length field at position 0 gives 0, and one at a
/// non-zero position keeps the background bits below it).
pub fn deposit(background: u32, foreground: u32, signed: bool) -> u32 {
    let value = foreground >> 16;
    let pos = (foreground >> 8) & 0x1f;
    let len = (foreground & 0x1f).min(16).min(32 - pos);
    let mask = if len == 0 {
        0
    } else {
        ((1u32 << len) - 1) << pos
    };
    let field = (value << pos) & mask;
    let mut r = (background & !mask) | field;
    if signed {
        let top = pos + len;
        let sign = if len == 0 {
            0
        } else {
            (field >> (top - 1)) & 1
        };
        let above = if top >= 32 { 0 } else { !0u32 << top };
        r = if sign != 0 { r | above } else { r & !above };
    }
    r
}

/// `pack`: the first half becomes the high half of the result (p. 8-189).
pub fn pack(hi: u16, lo: u16) -> u32 {
    (u32::from(hi) << 16) | u32::from(lo)
}

/// `align8/16/24 (x, y)`: bytes of the concatenation x:y from `shift` bits up (p. 8-226).
pub fn align(x: u32, y: u32, shift: u32) -> u32 {
    (((u64::from(x) << 32) | u64::from(y)) >> shift) as u32
}

/// The Viterbi modulo comparison (p. 8-239): `a` is greater than `b` when the 16-bit
/// difference is positive, wrapping (0x8000 > 0x7fff > 0 > 0xffff > 0x8000).
pub fn vit_gt(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) > 0
}

/// `vit_max` of one register: the greater half by the modulo rule, and the selection bit
/// (1 when the high half won) shifted into A0 from the left (asr) or the right (asl)
/// (p. 8-239).
pub fn vit_max(v: u32, a0: u64, asr: bool) -> (u16, u64) {
    let lo = v as u16;
    let hi = (v >> 16) as u16;
    let hi_wins = vit_gt(hi, lo);
    let r = if hi_wins { hi } else { lo };
    (r, vit_history(a0, &[hi_wins], asr))
}

/// `vit_max` of two registers: `y` gives the high half of the result, `x` the low; two
/// selection bits enter A0 (p. 8-238).
pub fn vit_max_dual(y: u32, x: u32, a0: u64, asr: bool) -> (u32, u64) {
    let (ry, wy) = {
        let lo = y as u16;
        let hi = (y >> 16) as u16;
        let w = vit_gt(hi, lo);
        (if w { hi } else { lo }, w)
    };
    let (rx, wx) = {
        let lo = x as u16;
        let hi = (x >> 16) as u16;
        let w = vit_gt(hi, lo);
        (if w { hi } else { lo }, w)
    };
    // src_reg_1's (`x`'s) bit enters A0 first, then src_reg_0's (p. 8-241; Tables 8-30
    // and 8-31, and the examples on p. 8-242).
    (pack(ry, rx), vit_history(a0, &[wx, wy], asr))
}

fn vit_history(a0: u64, bits: &[bool], asr: bool) -> u64 {
    let mut a = a0 & 0xff_ffff_ffff;
    for &b in bits {
        a = if asr {
            // (asr) shifts A0.W right and enters the bit at A0.W bit 31 (Figures 8-71 and
            // 8-75, pp. 8-240, 8-241; the p. 8-243 example takes A0 = 0x00FFFFFFFF to
            // 0x00FFFFFFFF). The PRM requires A0.X clear (p. 8-240); it is left as it is.
            (a & 0xff_0000_0000) | ((a & 0xffff_ffff) >> 1) | (u64::from(b) << 31)
        } else {
            ((a << 1) | u64::from(b)) & 0xff_ffff_ffff
        };
    }
    a
}

/// `bitmux (x, y, a0)`: the low bits of `x` then `y` enter A0 from the top with (asr), or the
/// high bits enter from the bottom with (asl), each register shifting one place (p. 8-18).
/// Returns (x, y, a0).
pub fn bitmux(x: u32, y: u32, a0: u64, asr: bool) -> (u32, u32, u64) {
    let mut a = a0 & 0xff_ffff_ffff;
    let (mut x, mut y) = (x, y);
    if asr {
        a = (a >> 1) | (u64::from(x & 1) << 39);
        x >>= 1;
        a = (a >> 1) | (u64::from(y & 1) << 39);
        y >>= 1;
    } else {
        a = ((a << 1) | u64::from(x >> 31)) & 0xff_ffff_ffff;
        x <<= 1;
        a = ((a << 1) | u64::from(y >> 31)) & 0xff_ffff_ffff;
        y <<= 1;
    }
    (x, y, a)
}

/// Reduce a 40-bit value's bits by XOR (BXOR, pp. 8-213 to 8-220): the parity of the masked
/// bits.
pub fn parity40(v: u64) -> bool {
    (v & 0xff_ffff_ffff).count_ones() & 1 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts() {
        assert_eq!(ashift32(0x0000_b6a3, 4, false), (0x000b_6a30, false));
        assert_eq!(ashift32(0xffff_fffd, -1, false), (0xffff_fffe, false));
        assert_eq!(ashift32(0x4000_0000, 1, false), (0x8000_0000, true));
        assert_eq!(ashift32(0x4000_0000, 1, true), (0x7fff_ffff, true));
        assert_eq!(ashift32(0xc000_0000, 1, true), (0x8000_0000, false));
        assert_eq!(lshift32(0xffff_fffd, -28), 0xf);
        assert_eq!(lshift32(1, 32), 0);
        assert_eq!(ashift16(0x1000, 3, true), (0x7fff, true));
    }

    #[test]
    fn rotates() {
        assert_eq!(rot32(0x8000_0001, 1, false), (0x0000_0002, true));
        assert_eq!(rot32(0x8000_0001, 1, true), (0x0000_0003, true));
        assert_eq!(rot32(0x8000_0001, -1, false), (0x4000_0000, true));
        assert_eq!(
            rot32(1, 32, false),
            (0, true),
            "clamped to 32: bit 0 reaches CC"
        );
    }

    #[test]
    fn sign_bits() {
        assert_eq!(signbits32(0), 31);
        assert_eq!(signbits32(0xffff_ffff), 31);
        assert_eq!(signbits32(1), 30);
        assert_eq!(signbits32(0x8000_0000), 0);
        assert_eq!(signbits16(0x0765), 4);
        assert_eq!(signbits16(0xc765), 1);
        assert_eq!(signbits40(0), 31);
        assert_eq!(signbits40(1), 30);
        assert_eq!(
            signbits40(1 << 38),
            (-8i16) as u16,
            "bit 38 set: expanded into the extension"
        );
        assert_eq!(expadj(signbits16(0x0765), 12), 4);
    }

    #[test]
    fn fields() {
        // Position in bits 12:8, length in bits 4:0 (Table 8-5).
        assert_eq!(extract(0x1234_5678, 0x0408, false), 0x67);
        assert_eq!(extract(0x1234_56f8, 0x0404, true), 0xffff_ffff);
        assert_eq!(extract(0x1234_5678, 0x0004, false), 8);
        // Foreground in bits 31:16, position in 12:8, length in 4:0 (Table 8-4).
        assert_eq!(deposit(0, 0x000f_0404, false), 0xf0);
        assert_eq!(deposit(0xffff_ffff, 0x0005_0404, false), 0xffff_ff5f);
        assert_eq!(deposit(0, 0x0008_0404, true), 0xffff_ff80);
        assert_eq!(deposit(0xffff_ffff, 0x0000_0000, true), 0);
        assert_eq!(pack(1, 2), 0x0001_0002);
        assert_eq!(align(0x1122_3344, 0x5566_7788, 8), 0x4455_6677);
        assert!(vit_gt(0x8000, 0x7fff));
        assert!(vit_gt(0, 0xffff));
        assert!(vit_gt(0xffff, 0x8000));
    }
}
