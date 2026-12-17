//! The video ALUs: quad 8-bit operations on register pairs, with the byte alignment taken from
//! I0 (the first pair) and I1 (the second pair).
//!
//! Sources: PRM "Special SIMD Video ALU Operations" (p. 2-18) and the instruction pages
//! AddClip (p. 8-221), AddSub4x8 (p. 8-223), DisAlignExcept (p. 8-225), Avg4x8Vec (p. 8-227),
//! Avg8Vec (p. 8-230), AddAccHalf (p. 8-233), Sad8Vec (p. 8-234), AddOnSign (p. 8-236),
//! BytePack (p. 8-185), ByteUnPack (p. 8-186). The PRM's text extraction loses the figures
//! that place each byte, so the lane assignments below follow the classic Blackfin video ALU
//! description (unchanged on Blackfin+) and are listed as unverified in `docs/interpreter.md`
//! until a fixture exercises them.

/// The four bytes of a register pair (`hi:lo`) starting `align` (0 to 3) bytes up.
pub fn bytes(lo: u32, hi: u32, align: u32) -> [u8; 4] {
    let v = ((u64::from(hi) << 32) | u64::from(lo)) >> (8 * (align & 3));
    (v as u32).to_le_bytes()
}

fn from_bytes(b: [u8; 4]) -> u32 {
    u32::from_le_bytes(b)
}

/// `byteop16p`: four unsigned byte sums as 16-bit halves of two registers (low pair of lanes
/// in the first result).
pub fn byteop16p(a: [u8; 4], b: [u8; 4]) -> (u32, u32) {
    let s = |k: usize| u32::from(a[k]) + u32::from(b[k]);
    ((s(1) << 16) | s(0), (s(3) << 16) | s(2))
}

/// `byteop16m`: four signed byte differences as 16-bit halves.
pub fn byteop16m(a: [u8; 4], b: [u8; 4]) -> (u32, u32) {
    let d = |k: usize| (i32::from(a[k]) - i32::from(b[k])) as u16 as u32;
    ((d(1) << 16) | d(0), (d(3) << 16) | d(2))
}

/// `byteop1p`: four byte averages, rounded (`(a + b + 1) >> 1`) or truncated with (t).
pub fn byteop1p(a: [u8; 4], b: [u8; 4], truncate: bool) -> u32 {
    let mut r = [0u8; 4];
    for k in 0..4 {
        let s = u32::from(a[k]) + u32::from(b[k]) + u32::from(!truncate);
        r[k] = (s >> 1) as u8;
    }
    from_bytes(r)
}

/// `byteop2p`: two averages of four bytes each (lanes 0,1 of both sources, then lanes 2,3),
/// rounded or truncated, placed in the low (`high` false) or high bytes of the halves.
pub fn byteop2p(a: [u8; 4], b: [u8; 4], truncate: bool, high: bool) -> u32 {
    let avg = |k: usize| {
        let s = u32::from(a[k])
            + u32::from(a[k + 1])
            + u32::from(b[k])
            + u32::from(b[k + 1])
            + if truncate { 0 } else { 2 };
        (s >> 2) as u8
    };
    let (r0, r1) = (avg(0), avg(2));
    if high {
        from_bytes([0, r0, 0, r1])
    } else {
        from_bytes([r0, 0, r1, 0])
    }
}

/// `byteop3p`: two 16-bit halves of a register added to two bytes of the aligned second pair,
/// clipped to 0..255, in the low (`high` false) or high bytes of the halves (p. 8-221).
pub fn byteop3p(halves: u32, b: [u8; 4], high: bool) -> u32 {
    let clip = |v: i32| v.clamp(0, 255) as u8;
    let (k0, k1) = if high { (1, 3) } else { (0, 2) };
    let r0 = clip(i32::from(halves as u16 as i16) + i32::from(b[k0]));
    let r1 = clip(i32::from((halves >> 16) as u16 as i16) + i32::from(b[k1]));
    if high {
        from_bytes([0, r0, 0, r1])
    } else {
        from_bytes([r0, 0, r1, 0])
    }
}

/// `saa`: sum of absolute differences accumulated into the four 16-bit lanes of A0 and A1
/// (A0.L, A0.H, A1.L, A1.H), each lane wrapping at 16 bits; the extension bytes are not
/// touched (p. 8-234).
pub fn saa(a: [u8; 4], b: [u8; 4], a0: u64, a1: u64) -> (u64, u64) {
    let d = |k: usize| (i32::from(a[k]) - i32::from(b[k])).unsigned_abs() as u16;
    let lane = |acc: u64, shift: u32, add: u16| {
        let cur = ((acc >> shift) & 0xffff) as u16;
        // Each unsigned 16-bit lane saturates on overflow (p. 8-234).
        let new = cur.saturating_add(add);
        (acc & !(0xffffu64 << shift)) | (u64::from(new) << shift)
    };
    let a0 = lane(lane(a0, 0, d(0)), 16, d(1));
    let a1 = lane(lane(a1, 0, d(2)), 16, d(3));
    (a0, a1)
}

/// `bytepack (x, y)`: the low byte of each half of `x` then of `y` (p. 8-185).
pub fn bytepack(x: u32, y: u32) -> u32 {
    from_bytes([x as u8, (x >> 16) as u8, y as u8, (y >> 16) as u8])
}

/// `byteunpack`: the four aligned bytes zero-extended into halves: (low register, high
/// register) (p. 8-186).
pub fn byteunpack(b: [u8; 4]) -> (u32, u32) {
    (
        u32::from(b[0]) | (u32::from(b[1]) << 16),
        u32::from(b[2]) | (u32::from(b[3]) << 16),
    )
}

/// AddOnSign (p. 8-236): `sign(sh) * vh + sign(sl) * vl`, 16-bit, unsaturated.
pub fn add_on_sign(sh: u16, sl: u16, vh: u16, vl: u16) -> u16 {
    let sign = |s: u16| if (s as i16) < 0 { -1i32 } else { 1 };
    (sign(sh) * i32::from(vh as i16) + sign(sl) * i32::from(vl as i16)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_and_ops() {
        assert_eq!(bytes(0x4433_2211, 0x8877_6655, 0), [0x11, 0x22, 0x33, 0x44]);
        assert_eq!(bytes(0x4433_2211, 0x8877_6655, 2), [0x33, 0x44, 0x55, 0x66]);
        let a = [10, 20, 30, 40];
        let b = [1, 2, 3, 4];
        assert_eq!(byteop16p(a, b), (0x0016_000b, 0x002c_0021));
        assert_eq!(byteop16m(b, a), (0xffee_fff7, 0xffdc_ffe5));
        assert_eq!(byteop1p(a, b, false), from_bytes([6, 11, 17, 22]));
        assert_eq!(byteop1p(a, b, true), from_bytes([5, 11, 16, 22]));
        assert_eq!(bytepack(0x0011_0022, 0x0033_0044), 0x3344_1122);
        assert_eq!(byteunpack([1, 2, 3, 4]), (0x0002_0001, 0x0004_0003));
        assert_eq!(add_on_sign(0xfffe, 2, 23, 1234), 1211);
        assert_eq!(add_on_sign(2, 0xfffe, 23, 1234), (23 - 1234i32) as u16);
        let (a0, a1) = saa(a, b, 0x1_0000_fff0, 0);
        assert_eq!(a0, 0x1_0012_fff9);
        assert_eq!(a1, 0x0024_001b);
    }
}
