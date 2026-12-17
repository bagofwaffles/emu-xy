//! Arithmetic primitives: 16-, 32- and 40-bit add, subtract, saturate and round, with the
//! carry and overflow results the ASTAT tables of PRM chapter 8 need.
//!
//! Sources: PRM "Saturation" and "Rounding and Truncating" (pp. 1-10 to 1-12), "Rounding MAC
//! Results" (pp. 2-12 to 2-15), Table 2-9 "ALU Instructions and Status" (pp. 2-19 to 2-21),
//! and the ASTAT register description (p. 2-47): AZ = zero result, AN = negative result,
//! AC0/AC1 = carry out of ALU0/ALU1, V = overflow of a register result, AV0/AV1 = overflow of an
//! accumulator result, the S bits sticky.

/// ASTAT bit positions (PRM p. 2-47, Table 2-18).
pub const AZ: u32 = 1 << 0;
pub const AN: u32 = 1 << 1;
pub const AC0_COPY: u32 = 1 << 2;
pub const V_COPY: u32 = 1 << 3;
pub const CC: u32 = 1 << 5;
pub const AQ: u32 = 1 << 6;
pub const RND_MOD: u32 = 1 << 8;
pub const AC0: u32 = 1 << 12;
pub const AC1: u32 = 1 << 13;
pub const AV0: u32 = 1 << 16;
pub const AV0S: u32 = 1 << 17;
pub const AV1: u32 = 1 << 18;
pub const AV1S: u32 = 1 << 19;
pub const V: u32 = 1 << 24;
pub const VS: u32 = 1 << 25;

/// Result of an add or subtract: the value, the carry out (for a subtraction: no borrow) and
/// the signed overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arith<T> {
    pub value: T,
    pub carry: bool,
    pub overflow: bool,
}

/// 32-bit add.
pub fn add32(a: u32, b: u32) -> Arith<u32> {
    let (value, carry) = a.overflowing_add(b);
    let overflow = ((a ^ value) & (b ^ value)) >> 31 != 0;
    Arith {
        value,
        carry,
        overflow,
    }
}

/// 32-bit add with a carry in (AddSubAC0, p. 8-10).
pub fn add32c(a: u32, b: u32, c: bool) -> Arith<u32> {
    let s = u64::from(a) + u64::from(b) + u64::from(c);
    let value = s as u32;
    let carry = s >> 32 != 0;
    let overflow = ((a ^ value) & (b ^ value)) >> 31 != 0;
    Arith {
        value,
        carry,
        overflow,
    }
}

/// 32-bit subtract; `carry` is set when no borrow occurred (a >= b unsigned), the Blackfin
/// convention for AC0 on subtraction (a + ~b + 1).
pub fn sub32(a: u32, b: u32) -> Arith<u32> {
    add32c(a, !b, true)
}

/// 32-bit subtract with the carry in (`a - b + ac0 - 1`, p. 8-10): a + ~b + ac0.
pub fn sub32c(a: u32, b: u32, c: bool) -> Arith<u32> {
    add32c(a, !b, c)
}

/// 16-bit add on the low 16 bits of the arguments.
pub fn add16(a: u16, b: u16) -> Arith<u16> {
    let s = u32::from(a) + u32::from(b);
    let value = s as u16;
    let carry = s >> 16 != 0;
    let overflow = ((a ^ value) & (b ^ value)) >> 15 != 0;
    Arith {
        value,
        carry,
        overflow,
    }
}

/// 16-bit subtract (carry = no borrow).
pub fn sub16(a: u16, b: u16) -> Arith<u16> {
    let s = u32::from(a) + u32::from(!b) + 1;
    let value = s as u16;
    let carry = s >> 16 != 0;
    let overflow = ((a ^ value) & (!b ^ value)) >> 15 != 0;
    Arith {
        value,
        carry,
        overflow,
    }
}

/// Saturate a signed value to 32 bits: (value, saturated).
#[inline]
pub fn sat32(v: i64) -> (u32, bool) {
    if v > i64::from(i32::MAX) {
        (i32::MAX as u32, true)
    } else if v < i64::from(i32::MIN) {
        (i32::MIN as u32, true)
    } else {
        (v as u32, false)
    }
}

/// Saturate an unsigned value to 32 bits.
#[inline]
pub fn satu32(v: i128) -> (u32, bool) {
    if v > i128::from(u32::MAX) {
        (u32::MAX, true)
    } else if v < 0 {
        (0, true)
    } else {
        (v as u32, false)
    }
}

/// Saturate a signed value to 16 bits.
pub fn sat16(v: i64) -> (u16, bool) {
    if v > i64::from(i16::MAX) {
        (i16::MAX as u16, true)
    } else if v < i64::from(i16::MIN) {
        (i16::MIN as u16, true)
    } else {
        (v as u16, false)
    }
}

/// Saturate an unsigned value to 16 bits.
pub fn satu16(v: i64) -> (u16, bool) {
    if v > i64::from(u16::MAX) {
        (u16::MAX, true)
    } else if v < 0 {
        (0, true)
    } else {
        (v as u16, false)
    }
}

/// The 40-bit accumulator range.
pub const ACC_MAX: i64 = (1i64 << 39) - 1;
pub const ACC_MIN: i64 = -(1i64 << 39);

/// Saturate to the 40-bit accumulator range (p. 1-10: 0x7F_FFFF_FFFF / 0x80_0000_0000).
pub fn sat40(v: i128) -> (i64, bool) {
    if v > i128::from(ACC_MAX) {
        (ACC_MAX, true)
    } else if v < i128::from(ACC_MIN) {
        (ACC_MIN, true)
    } else {
        (v as i64, false)
    }
}

/// Saturate to 64 bits.
#[inline]
pub fn sat64(v: i128) -> (i64, bool) {
    if v > i128::from(i64::MAX) {
        (i64::MAX, true)
    } else if v < i128::from(i64::MIN) {
        (i64::MIN, true)
    } else {
        (v as i64, false)
    }
}

/// Saturate to the 72-bit range of the accumulator pair (p. 1-11: 0x7F_FFFF_FFFF_FFFF_FFFF).
pub fn sat72(v: i128) -> (i128, bool) {
    let max = (1i128 << 71) - 1;
    let min = -(1i128 << 71);
    if v > max {
        (max, true)
    } else if v < min {
        (min, true)
    } else {
        (v, false)
    }
}

/// Unsigned saturation to 64 bits.
pub fn satu64(v: i128) -> (u64, bool) {
    if v > i128::from(u64::MAX) {
        (u64::MAX, true)
    } else if v < 0 {
        (0, true)
    } else {
        (v as u64, false)
    }
}

/// The signed value of a 40-bit accumulator image (bits 39:0, `A.X` in 39:32).
pub fn acc_i64(a: u64) -> i64 {
    ((a << 24) as i64) >> 24
}

/// The 40-bit image of a signed value (the low 40 bits).
pub fn acc_from_i64(v: i64) -> u64 {
    (v as u64) & 0xff_ffff_ffff
}

/// Round a value at bit `bit` (the result is shifted right by `bit`), biased or unbiased per
/// `RND_MOD` (PRM pp. 2-12 to 2-14): biased adds the half LSB; unbiased does the same but, when
/// the discarded part is exactly the midpoint, forces the result's LSB to 0 (round to even).
#[inline]
pub fn round_at(v: i128, bit: u32, biased: bool) -> i128 {
    let half = 1i128 << (bit - 1);
    let mask = (1i128 << bit) - 1;
    let mut r = (v + half) >> bit;
    if !biased && (v & mask) == half {
        r &= !1;
    }
    r
}

/// Sign-extend the low `bits` bits.
pub fn sext(v: u64, bits: u32) -> i64 {
    let s = 64 - bits;
    ((v << s) as i64) >> s
}

/// Flag update for a 32-bit register result: AZ, AN.
pub fn zn32(r: u32) -> u32 {
    let mut f = 0;
    if r == 0 {
        f |= AZ;
    }
    if r >> 31 != 0 {
        f |= AN;
    }
    f
}

/// AZ, AN for a 16-bit result.
pub fn zn16(r: u16) -> u32 {
    let mut f = 0;
    if r == 0 {
        f |= AZ;
    }
    if r >> 15 != 0 {
        f |= AN;
    }
    f
}

/// AZ, AN for a 40-bit accumulator result.
pub fn zn40(r: i64) -> u32 {
    let mut f = 0;
    if r == 0 {
        f |= AZ;
    }
    if r < 0 {
        f |= AN;
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_sub_flags() {
        let a = add32(0x7fff_ffff, 1);
        assert_eq!((a.value, a.carry, a.overflow), (0x8000_0000, false, true));
        let s = sub32(0, 1);
        assert_eq!((s.value, s.carry, s.overflow), (0xffff_ffff, false, false));
        let s = sub32(5, 5);
        assert_eq!((s.value, s.carry, s.overflow), (0, true, false));
        let s = sub32(0x8000_0000, 1);
        assert!(s.overflow && s.carry);
        let h = add16(0x7000, 0x2000);
        assert_eq!((h.value, h.overflow), (0x9000, true));
    }

    #[test]
    fn rounding() {
        // PRM Table 2-7: biased vs unbiased at bit 16.
        assert_eq!(round_at(0x0000_8000, 16, true), 1);
        assert_eq!(round_at(0x0000_8000, 16, false), 0);
        assert_eq!(round_at(0x0001_8000, 16, false), 2);
        assert_eq!(round_at(0x0000_8001, 16, false), 1);
        assert_eq!(round_at(0x0000_7fff, 16, false), 0);
        assert_eq!(round_at(0x0001_7fff, 16, true), 1);
    }

    #[test]
    fn accumulator_images() {
        assert_eq!(acc_i64(0xff_ffff_ffff), -1);
        assert_eq!(acc_from_i64(-1), 0xff_ffff_ffff);
        assert_eq!(sat40(1i128 << 40), (ACC_MAX, true));
        assert_eq!(sat40(-5), (-5, false));
    }
}
