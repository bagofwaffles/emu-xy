//! Single-precision arithmetic and the libm subset, as the functional ROM model computes them.
//!
//! **Not ADI's libm.** The boot ROM's software-float and libm routines are ADI's code, which is
//! not available; these are written from the C/IEEE 754 semantics of the functions the firmware
//! calls (the ROM routine table names them from their call sites). The
//! results differ from the real ROM's in low bits wherever ADI's algorithms round differently,
//! so audio and other float-dependent behaviour is not bit-exact until a real ROM image is
//! used (`docs/rom.md`).
//!
//! **Determinism.** Every result is a function of the input bits only, identical on macOS
//! arm64 and Windows x64:
//! - `+ - * /`, `sqrt`, `floor` and the integer/float conversions are IEEE 754 binary32
//!   operations (round to nearest even, gradual underflow), which Rust specifies exactly and both
//!   hosts implement in hardware. They are the same operations Java's `float` performs, which
//!   is what the function oracle's `romCall` model uses.
//! - `sin cos exp log10 pow atan atan2` do not call the platform's libm (whose low bits differ
//!   between hosts): they are evaluated here in binary64 with basic operations only (argument
//!   reduction, polynomials), then rounded once to binary32. The binary64 error is about 1e-16
//!   relative, far below the binary32 half-ulp, so the result is the correctly rounded one
//!   except where the exact value lies within ~1e-16 of a rounding boundary; the tests bound it
//!   at 1 ulp against the host's binary64 libm.
//! - `fmod` and `frexp` are exact and computed with integer arithmetic; `modf` is exact
//!   (truncation and an exact subtraction).
//! - NaN results: Rust leaves a NaN's sign and payload to the hardware, which differs between
//!   the hosts, so every NaN result is replaced by the quiet NaN `0x7fc00000` ([`CANONICAL_NAN`]).
//!   What ADI's ROM returns for a NaN is unknown.

use core::f64::consts::{FRAC_PI_2 as PI_2, FRAC_PI_4 as PI_4, LN_10 as LN10, LOG2_E, PI};

/// The NaN every routine returns in place of any NaN result.
pub const CANONICAL_NAN: u32 = 0x7fc0_0000;

/// The bits of a result, with NaNs canonicalized.
pub fn bits(f: f32) -> u32 {
    if f.is_nan() {
        CANONICAL_NAN
    } else {
        f.to_bits()
    }
}

/// From register bits.
pub fn f(b: u32) -> f32 {
    f32::from_bits(b)
}

// ---------------------------------------------------------------------------------------------
// The arithmetic entries (the function oracle's `romCall`: f32_add/sub/mul/div, conversions,
// compares).

/// `rom_f32_add`.
pub fn add(a: u32, b: u32) -> u32 {
    bits(f(a) + f(b))
}

/// `rom_f32_sub`.
pub fn sub(a: u32, b: u32) -> u32 {
    bits(f(a) - f(b))
}

/// `rom_f32_mul`.
pub fn mul(a: u32, b: u32) -> u32 {
    bits(f(a) * f(b))
}

/// `rom_f32_div`.
pub fn div(a: u32, b: u32) -> u32 {
    bits(f(a) / f(b))
}

/// `rom_i32_to_f32`: round to nearest even.
pub fn i32_to_f32(a: u32) -> u32 {
    bits(a as i32 as f32)
}

/// `rom_u32_to_f32`: round to nearest even.
pub fn u32_to_f32(a: u32) -> u32 {
    bits(a as f32)
}

/// `rom_u64_to_f32` (R1:R0): round to nearest even.
pub fn u64_to_f32(a: u64) -> u32 {
    bits(a as f32)
}

/// `rom_f32_to_i32`: truncation toward zero, saturating, NaN to 0 (Java's `(int)` cast, as
/// the function oracle's model; Rust's `as` is the same). ROM behaviour out of range: unknown.
pub fn f32_to_i32(a: u32) -> u32 {
    f(a) as i32 as u32
}

/// `rom_f32_to_u32`: `x <= 0` (and NaN) give 0; otherwise truncation to a 64-bit integer
/// (saturating at `i64::MAX`) whose low 32 bits are the result. This is the oracle's model
/// (`f <= 0 ? 0 : (long) f & 0xffffffff`) bit for bit, including its wrap for `x >= 2^32`
/// (`2^32` gives 0), where a saturating conversion would give `0xffffffff`. ROM behaviour out
/// of range: unknown.
pub fn f32_to_u32(a: u32) -> u32 {
    let x = f(a);
    if x <= 0.0 || x.is_nan() {
        0
    } else {
        x as i64 as u32
    }
}

/// `0x04021310` (proposed `rom_f32_to_fr16`): to a Q15 fraction, `x * 2^15` truncated toward
/// zero and saturated to `[-2^15, 2^15 - 1]`, sign-extended to 32 bits, NaN to 0.
/// `// observed:` its one OS site (0x8c098756) turns an encoder event's fract32 into the int16
/// step its ctl_knob adds, where the same page's other knobs use the event's high half; no
/// oracle. Truncation and the sign extension are assumptions (the site reads only the low half).
pub fn f32_to_fr16(a: u32) -> u32 {
    let x = f64::from(f(a));
    if x.is_nan() {
        return 0;
    }
    (x * 32_768.0).trunc().clamp(-32_768.0, 32_767.0) as i32 as u32
}

/// `rom_f32_to_fr32`: to a Q31 fraction, `x * 2^31` truncated toward zero and saturated to
/// `[-2^31, 2^31 - 1]`, NaN to 0. No oracle: the function oracle has no model of it; the
/// bf70x_rom.tsv row only shows the result used as a saturating Q31 operand. Truncation (rather
/// than rounding) is an assumption.
pub fn f32_to_fr32(a: u32) -> u32 {
    let x = f64::from(f(a));
    if x.is_nan() {
        return 0;
    }
    let v = (x * 2_147_483_648.0).trunc();
    if v >= 2_147_483_647.0 {
        0x7fff_ffff
    } else if v <= -2_147_483_648.0 {
        0x8000_0000
    } else {
        v as i32 as u32
    }
}

/// `rom_f32_cmp_040217fc`: `a < b` (false when either is NaN).
pub fn lt(a: u32, b: u32) -> bool {
    f(a) < f(b)
}

/// `rom_f32_cmp_040217d0`: `a >= b` (false when either is NaN).
pub fn ge(a: u32, b: u32) -> bool {
    f(a) >= f(b)
}

// ---------------------------------------------------------------------------------------------
// Exact libm entries.

/// `floorf`.
pub fn floorf(a: u32) -> u32 {
    bits(f(a).floor())
}

/// `sqrtf` (IEEE squareRoot, correctly rounded; negative inputs give NaN, `-0` gives `-0`).
pub fn sqrtf(a: u32) -> u32 {
    bits(f(a).sqrt())
}

/// `|x| = m * 2^e` with `m` a 24-bit-or-smaller integer (subnormals unnormalized), for
/// finite nonzero x.
fn decompose(x: u32) -> (u64, i32) {
    let e = ((x >> 23) & 0xff) as i32;
    let frac = u64::from(x & 0x7f_ffff);
    if e == 0 {
        (frac, -149)
    } else {
        (frac | 0x80_0000, e - 150)
    }
}

/// `2^e` as a binary64, for `-1022 <= e <= 1023`.
fn pow2(e: i32) -> f64 {
    debug_assert!((-1022..=1023).contains(&e));
    f64::from_bits(((e + 1023) as u64) << 52)
}

/// `fmodf`: the exact remainder `x - n*y` with `n` the quotient truncated toward zero, the sign
/// of `x` (C99 7.12.10.1). NaN for a NaN argument, infinite `x` or zero `y`; `x` for infinite
/// `y`.
pub fn fmodf(xa: u32, ya: u32) -> u32 {
    let (x, y) = (f(xa), f(ya));
    if x.is_nan() || y.is_nan() || x.is_infinite() || y == 0.0 {
        return CANONICAL_NAN;
    }
    if y.is_infinite() || x == 0.0 {
        return xa;
    }
    let (ax, ay) = (xa & 0x7fff_ffff, ya & 0x7fff_ffff);
    if ax < ay {
        return xa;
    }
    let (mx, ex) = decompose(ax);
    let (my, ey) = decompose(ay);
    // |x| >= |y| implies ex >= ey for these representations.
    let mut r = mx % my;
    for _ in ey..ex {
        r = (r << 1) % my;
    }
    // r * 2^ey is exactly representable in binary32 (r < my), so this conversion is exact.
    let mag = (r as f64 * pow2(ey)) as f32;
    let sign = xa & 0x8000_0000;
    mag.to_bits() | sign
}

/// `frexpf`: `x = m * 2^e` with `0.5 <= |m| < 1`; returns `(m bits, e)`. Zero gives (x, 0);
/// infinities and NaN give (x, 0) (the exponent is unspecified by C; 0 here), NaN canonical.
pub fn frexpf(xa: u32) -> (u32, i32) {
    let x = f(xa);
    if x.is_nan() {
        return (CANONICAL_NAN, 0);
    }
    if x == 0.0 || x.is_infinite() {
        return (xa, 0);
    }
    let sign = xa & 0x8000_0000;
    let mut a = xa & 0x7fff_ffff;
    let mut adj = 0;
    if a < 0x80_0000 {
        // Subnormal: scale by 2^25 exactly.
        a = (f(a) * 33_554_432.0).to_bits();
        adj = -25;
    }
    let e = ((a >> 23) & 0xff) as i32 - 126 + adj;
    let m = (a & 0x807f_ffff) | (126 << 23);
    (m | sign, e)
}

/// Dinkumware's `_FDscale(float *px, long lexp)` on the value `xa`: `(x * 2^lexp, class)`
/// (ISO C 7.12.6.6 `ldexpf`, rounded to nearest even, F.9.3.6). A NaN, infinity or zero is
/// returned as it is, with class 2, 1 or 0. Otherwise the class is 1 when the result
/// overflows to infinity, 0 when it underflows to zero (the exact value is below 2^-150, half
/// the smallest subnormal) and -1 (finite) else. Observed: the OS's `ldexpf` raises underflow
/// on 0 and overflow on 1 (`0x8fed2f3a`), and its `_FDunscale` (`0x8fed36cc`) uses the same
/// codes. Assumed: an exact 2^-150, which rounds to zero, is finite (-1), as the scaled-value
/// rule gives; the ROM's answer there is unverified.
pub fn fdscale(xa: u32, lexp: i32) -> (u32, i32) {
    let x = f(xa);
    if x.is_nan() {
        return (xa, 2);
    }
    if x.is_infinite() {
        return (xa, 1);
    }
    if x == 0.0 {
        return (xa, 0);
    }
    // |x| is in [2^-149, 2^128), so with |n| <= 400 the product is exact in binary64.
    let p2 = |e: i32| f64::from_bits(((1023 + e) as u64) << 52);
    let v = f64::from(x) * p2(lexp.clamp(-400, 400));
    let r = v as f32;
    let code = if r.is_infinite() {
        1
    } else if v.abs() < p2(-150) {
        0
    } else {
        -1
    };
    (r.to_bits(), code)
}

/// `modff`: `x = ip + frac` exactly, both with the sign of `x`, `ip` integral; returns
/// `(frac bits, ip bits)` (C99 7.12.6.12 and F.9.3.12: `modf(±inf)` = `±0` with `±inf` stored,
/// a NaN argument gives NaN for both, here canonical). `f32::trunc` is IEEE roundToIntegral
/// toward zero, exact and sign-preserving, and `x - ip` is then exact (Sterbenz), so only its
/// sign needs fixing: an integral or infinite `x` gives a zero fraction with the sign of `x`.
pub fn modff(xa: u32) -> (u32, u32) {
    let x = f(xa);
    if x.is_nan() {
        return (CANONICAL_NAN, CANONICAL_NAN);
    }
    let ip = x.trunc();
    let sign = xa & 0x8000_0000;
    if x.is_infinite() || ip == x {
        return (sign, ip.to_bits());
    }
    ((x - ip).to_bits() | sign, ip.to_bits())
}

/// The binary64 quiet NaN [`f32_to_f64`] returns for any NaN (the widening of [`CANONICAL_NAN`]).
pub const CANONICAL_NAN64: u64 = 0x7ff8_0000_0000_0000;

/// `float` to `long double`, binary32 to binary64 (the ROM's `long double` is binary64): exact,
/// C99 6.3.1.5 and IEEE 754 5.4.2 `convertFormat`. A NaN gives [`CANONICAL_NAN64`]; which NaN
/// the ROM returns is unobserved.
pub fn f32_to_f64(xa: u32) -> u64 {
    let x = f(xa);
    if x.is_nan() {
        CANONICAL_NAN64
    } else {
        f64::from(x).to_bits()
    }
}

/// Dinkumware's `_FDtest(float *px)` on the value `xa`: 2 for a NaN, 1 for an infinity, 0 for
/// a zero, -1 for a normal and -2 for a subnormal number (C99 7.12.3.1's classes; the codes
/// are the ones [`fdscale`] returns, and observed: the OS's `ldexpf` scales only on a negative
/// code). Normal -1 against subnormal -2 is Dinkumware's split (`_FINITE`, `_DENORM`), which
/// no OS caller observed here distinguishes.
pub fn fdtest(xa: u32) -> i32 {
    match ((xa >> 23) & 0xff, xa & 0x7f_ffff) {
        (0xff, 0) => 1,
        (0xff, _) => 2,
        (0, 0) => 0,
        (0, _) => -2,
        _ => -1,
    }
}

/// Dinkumware's `_FDnorm(unsigned short *ps)` on the value `xa`, whose exponent field the
/// caller has found zero: `(word, xchar)`. A zero fraction gives `(sign, 1)`. Otherwise the
/// fraction is shifted left until its top bit is the hidden bit, which is then dropped, and
/// `xchar = 1 - shift`, so `|x| = 1.f * 2^(xchar - 127)` with the word's exponent field still
/// zero and the sign kept. Observed: the OS's `_FDunscale` (`0x8fed36cc`) completes `frexpf`
/// from it (exponent 126 ORed in, `xchar - 126` stored). An argument with a nonzero exponent
/// field (no OS caller passes one) is treated by its fraction alone.
pub fn fdnorm(xa: u32) -> (u32, i32) {
    let sign = xa & 0x8000_0000;
    let m = xa & 0x7f_ffff;
    if m == 0 {
        return (sign, 1);
    }
    let shift = m.leading_zeros() - 8;
    (sign | ((m << shift) & 0x7f_ffff), 1 - shift as i32)
}

// ---------------------------------------------------------------------------------------------
// Binary64 kernels (basic operations only).

/// ln 2 split so that `k * LN2_HI` is exact for |k| < 2^21 (the high part, `0x3fe62e42fee00000`,
/// has its low 21 mantissa bits clear); `LN2_LO` is the rest (`0x3dea39ef35793c76`).
const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);

/// `e^t` for finite `t` in about `[-700, 700]`.
fn exp64(t: f64) -> f64 {
    let k = (t * LOG2_E).round();
    let r = (t - k * LN2_HI) - k * LN2_LO;
    // Taylor series to r^17/17!; |r| <= 0.35.
    let mut p = 1.0 / 355_687_428_096_000.0;
    for d in [
        20_922_789_888_000.0,
        1_307_674_368_000.0,
        87_178_291_200.0,
        6_227_020_800.0,
        479_001_600.0,
        39_916_800.0,
        3_628_800.0,
        362_880.0,
        40_320.0,
        5_040.0,
        720.0,
        120.0,
        24.0,
        6.0,
        2.0,
        1.0,
        1.0,
    ] {
        p = p * r + 1.0 / d;
    }
    let k = k as i32;
    // Split the scale so neither factor leaves the normal binary64 range.
    let (k1, k2) = (k / 2, k - k / 2);
    p * pow2(k1) * pow2(k2)
}

/// `ln x` for finite `x > 0` (binary64 normal).
fn ln64(x: f64) -> f64 {
    let b = x.to_bits();
    let mut e = ((b >> 52) & 0x7ff) as i32 - 1023;
    let mut m = f64::from_bits((b & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let s2 = s * s;
    let mut p = 1.0 / 23.0;
    for d in [21.0, 19.0, 17.0, 15.0, 13.0, 11.0, 9.0, 7.0, 5.0, 3.0, 1.0] {
        p = p * s2 + 1.0 / d;
    }
    let ef = f64::from(e);
    ef * LN2_HI + (ef * LN2_LO + 2.0 * s * p)
}

/// `sin r` for |r| <= pi/4 (a little beyond is fine).
fn sin64(r: f64) -> f64 {
    if r == 0.0 {
        return r; // keeps the sign of zero
    }
    let r2 = r * r;
    // (-1)^k / (2k+1)!, k = 9 down to 1.
    let mut p = -1.0 / 121_645_100_408_832_000.0;
    for d in [
        355_687_428_096_000.0,
        -1_307_674_368_000.0,
        6_227_020_800.0,
        -39_916_800.0,
        362_880.0,
        -5_040.0,
        120.0,
        -6.0,
    ] {
        p = p * r2 + 1.0 / d;
    }
    r + r * r2 * p
}

/// `cos r` for |r| <= pi/4.
fn cos64(r: f64) -> f64 {
    let r2 = r * r;
    // (-1)^k / (2k)!, k = 10 down to 1.
    let mut p = 1.0 / 2_432_902_008_176_640_000.0;
    for d in [
        -6_402_373_705_728_000.0,
        20_922_789_888_000.0,
        -87_178_291_200.0,
        479_001_600.0,
        -3_628_800.0,
        40_320.0,
        -720.0,
        24.0,
        -2.0,
    ] {
        p = p * r2 + 1.0 / d;
    }
    1.0 + r2 * p
}

/// `atan u` for |u| <= 0.42.
fn atan_small(u: f64) -> f64 {
    // One argument halving, atan u = 2 atan(v) with v = u / (1 + sqrt(1 + u^2)), |v| <= 0.21;
    // then atan v = v * sum_{k=0..13} (-1)^k v^(2k) / (2k+1) (next term below 1e-19).
    let v = u / (1.0 + (1.0 + u * u).sqrt());
    let w = v * v;
    let mut p = 0.0;
    for k in (0..=13u32).rev() {
        let c = if k % 2 == 0 { 1.0 } else { -1.0 } / f64::from(2 * k + 1);
        p = p * w + c;
    }
    2.0 * v * p
}

/// `atan t` for `0 <= t <= 1`.
fn atan01(t: f64) -> f64 {
    if t > 0.414_213_562_373_095_03 {
        PI_4 + atan_small((t - 1.0) / (t + 1.0))
    } else {
        atan_small(t)
    }
}

/// 2/pi as a 256-bit fixed-point fraction, little-endian 64-bit limbs:
/// `floor(2/pi * 2^256)`, computed with Machin's formula in exact integer arithmetic.
const TWO_OVER_PI: [u64; 4] = [
    0xfe51_63ab_debb_c561,
    0xdb62_9599_3c43_9041,
    0xfc27_57d1_f534_ddc0,
    0xa2f9_836e_4e44_1529,
];

/// Reduce a finite binary32 `x` (as bits) modulo pi/2: `x = q*pi/2 + r`, |r| <= pi/4, with
/// `q` mod 4 and `r` in binary64. Exact reduction (Payne-Hanek style) for every |x| > pi/4:
/// `x * 2/pi` is formed exactly from the 24-bit mantissa and 256 bits of 2/pi.
fn rem_pio2(xa: u32) -> (u32, f64) {
    let x = f(xa);
    if x.abs() <= core::f32::consts::FRAC_PI_4 {
        return (0, f64::from(x));
    }
    let (m, e) = decompose(xa & 0x7fff_ffff);
    // P = m * T, 320 bits.
    let mut p = [0u64; 5];
    let mut carry = 0u128;
    for (i, &t) in TWO_OVER_PI.iter().enumerate() {
        let v = u128::from(t) * u128::from(m) + carry;
        p[i] = v as u64;
        carry = v >> 64;
    }
    p[4] = carry as u64;
    // x * 2/pi = P * 2^(e - 256): the binary point sits at bit s = 256 - e of P.
    let s = (256 - e) as u32;
    let bit = |i: u32| -> u128 {
        if i >= 320 {
            0
        } else {
            u128::from((p[(i / 64) as usize] >> (i % 64)) & 1)
        }
    };
    let get = |lo: u32, n: u32| -> u128 {
        // n <= 128 bits starting at lo.
        let mut v = 0u128;
        for k in (0..n).rev() {
            v = (v << 1) | bit(lo + k);
        }
        v
    };
    let int = get(s, 3) as u32;
    let frac = get(s - 128, 128);
    let (mut q, fr) = if frac >> 127 != 0 {
        (int.wrapping_add(1), frac as i128) // frac - 2^128, as a signed fraction
    } else {
        (int, frac as i128)
    };
    let mut r = (fr as f64) * pow2(-64) * pow2(-64) * PI_2;
    if xa & 0x8000_0000 != 0 {
        q = q.wrapping_neg();
        r = -r;
    }
    (q & 3, r)
}

// ---------------------------------------------------------------------------------------------
// The libm entries.

/// `sinf`.
pub fn sinf(a: u32) -> u32 {
    let x = f(a);
    if !x.is_finite() {
        return CANONICAL_NAN;
    }
    let (q, r) = rem_pio2(a);
    let v = match q {
        0 => sin64(r),
        1 => cos64(r),
        2 => -sin64(r),
        _ => -cos64(r),
    };
    bits(v as f32)
}

/// `tanf`: `sin r / cos r` on the exact reduction (odd quadrants `-cos r / sin r`).
pub fn tanf(a: u32) -> u32 {
    let x = f(a);
    if !x.is_finite() {
        return CANONICAL_NAN;
    }
    let (q, r) = rem_pio2(a);
    let v = if q % 2 == 0 {
        sin64(r) / cos64(r)
    } else {
        -cos64(r) / sin64(r)
    };
    bits(v as f32)
}

/// `asinf`: `atan(x / sqrt(1 - x^2))`; NaN outside [-1, 1] (C99 7.12.4.2 domain error).
pub fn asinf(a: u32) -> u32 {
    let x = f(a);
    if x.is_nan() || x.abs() > 1.0 {
        return CANONICAL_NAN;
    }
    if x == 0.0 {
        return a;
    }
    let ax = f64::from(x.abs());
    let c = ((1.0 - ax) * (1.0 + ax)).sqrt();
    let v = if ax <= c {
        atan01(ax / c)
    } else {
        PI_2 - atan01(c / ax)
    };
    bits(if x < 0.0 { -v } else { v } as f32)
}

/// `cosf`.
pub fn cosf(a: u32) -> u32 {
    let x = f(a);
    if !x.is_finite() {
        return CANONICAL_NAN;
    }
    let (q, r) = rem_pio2(a);
    let v = match q {
        0 => cos64(r),
        1 => -sin64(r),
        2 => -cos64(r),
        _ => sin64(r),
    };
    bits(v as f32)
}

/// `expf`.
pub fn expf(a: u32) -> u32 {
    let x = f(a);
    if x.is_nan() {
        return CANONICAL_NAN;
    }
    if x > 100.0 {
        return f32::INFINITY.to_bits();
    }
    if x < -200.0 {
        return 0;
    }
    bits(exp64(f64::from(x)) as f32)
}

/// `log10f`.
pub fn log10f(a: u32) -> u32 {
    let x = f(a);
    if x.is_nan() || x < 0.0 {
        return CANONICAL_NAN;
    }
    if x == 0.0 {
        return f32::NEG_INFINITY.to_bits();
    }
    if x.is_infinite() {
        return a;
    }
    bits((ln64(f64::from(x)) / LN10) as f32)
}

fn is_odd_integer(y: f32) -> bool {
    y.is_finite() && y.floor() == y && y.abs() < 16_777_216.0 && (y as i64) & 1 == 1
}

/// `powf`, with the special cases of C99 F.9.4.4.
pub fn powf(xa: u32, ya: u32) -> u32 {
    let (x, y) = (f(xa), f(ya));
    if y == 0.0 || x == 1.0 {
        return 1.0f32.to_bits();
    }
    if x.is_nan() || y.is_nan() {
        return CANONICAL_NAN;
    }
    let y_odd = is_odd_integer(y);
    let y_int = y.is_infinite() || y.floor() == y;
    if x == 0.0 {
        let neg = xa & 0x8000_0000 != 0 && y_odd;
        let mag = if y < 0.0 { f32::INFINITY } else { 0.0 };
        return if neg { (-mag).to_bits() } else { mag.to_bits() };
    }
    if y.is_infinite() {
        let ax = x.abs();
        let r = if ax == 1.0 {
            1.0
        } else if (ax < 1.0) == (y < 0.0) {
            f32::INFINITY
        } else {
            0.0
        };
        return r.to_bits();
    }
    if x.is_infinite() {
        let neg = x < 0.0 && y_odd;
        let mag = if y < 0.0 { 0.0 } else { f32::INFINITY };
        return if neg { (-mag).to_bits() } else { mag.to_bits() };
    }
    if x < 0.0 && !y_int {
        return CANONICAL_NAN;
    }
    let t = f64::from(y) * ln64(f64::from(x.abs()));
    let mag = if t > 200.0 {
        f32::INFINITY
    } else if t < -200.0 {
        0.0
    } else {
        exp64(t) as f32
    };
    let r = if x < 0.0 && y_odd { -mag } else { mag };
    bits(r)
}

/// `atanf(x)`: binary64 evaluation, one rounding; C99 F.9.1.3 (`atan(±0) = ±0`,
/// `atan(±inf) = ±π/2`), NaN in gives the canonical NaN.
pub fn atanf(a: u32) -> u32 {
    let x = f(a);
    if x.is_nan() {
        return CANONICAL_NAN;
    }
    let ax = f64::from(x.abs());
    let r = if x.is_infinite() {
        PI_2
    } else if ax <= 1.0 {
        atan01(ax)
    } else {
        PI_2 - atan01(1.0 / ax)
    } as f32;
    bits(if a & 0x8000_0000 != 0 { -r } else { r })
}

/// `atan2f(y, x)`, with the special cases of C99 F.9.1.4.
pub fn atan2f(ya: u32, xa: u32) -> u32 {
    let (y, x) = (f(ya), f(xa));
    if y.is_nan() || x.is_nan() {
        return CANONICAL_NAN;
    }
    let yneg = ya & 0x8000_0000 != 0;
    let xneg = xa & 0x8000_0000 != 0;
    let (ay, ax) = (f64::from(y.abs()), f64::from(x.abs()));
    let a = if y == 0.0 {
        if xneg {
            PI
        } else {
            0.0
        }
    } else if x == 0.0 {
        PI_2
    } else if y.is_infinite() && x.is_infinite() {
        if xneg {
            3.0 * PI_4
        } else {
            PI_4
        }
    } else if y.is_infinite() {
        PI_2
    } else if x.is_infinite() {
        if xneg {
            PI
        } else {
            0.0
        }
    } else {
        let base = if ay <= ax {
            atan01(ay / ax)
        } else {
            PI_2 - atan01(ax / ay)
        };
        if xneg {
            PI - base
        } else {
            base
        }
    };
    let r = a as f32;
    bits(if yneg { -r } else { r })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atan_small_matches_series_identity() {
        // atan(1) via the reduction is pi/4.
        assert!((atan01(1.0) - PI_4).abs() < 1e-16);
        assert!((atan_small(0.1) - 0.099_668_652_491_162_04).abs() < 1e-17);
    }

    #[test]
    fn reduction_of_large_arguments() {
        // sin(2^100) = -0.87218360541826727..., computed independently in Python by reducing
        // 2^100 modulo 2*pi in exact integer arithmetic with 800 bits of pi (Machin's formula).
        let (q, r) = rem_pio2((2.0f32).powi(100).to_bits());
        let s = match q {
            0 => sin64(r),
            1 => cos64(r),
            2 => -sin64(r),
            _ => -cos64(r),
        };
        assert!((s - (-0.872_183_605_418_267_3)).abs() < 1e-14, "{s}");
    }
}
