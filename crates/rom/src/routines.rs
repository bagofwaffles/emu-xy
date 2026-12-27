//! The ROM routines the firmware calls, with the ROM's register ABI.
//!
//! The table is the maintainers' ROM routine table, `bf70x_rom.tsv` (each row's line number there
//! is in [`Routine::tsv_line`]): entry addresses and names identified from the firmware's call
//! sites, not from the ROM (which has not been dumped). The ABI, from the table's header and
//! the call sites: arguments in R0, R1, R2 (64-bit values in R1:R0 and R3:R2), results in R0
//! (R1:R0 for 64 bits), float compares answer in `ASTAT.CC` only, the 32-bit divmods return
//! the remainder in R1. A routine returns through RETS (`rom_sparse_switch`, reached by
//! `JUMP.A`, jumps to its case instead). Registers a routine does not define as results are
//! left as they were (the real routines clobber the C ABI's scratch registers; no caller may
//! rely on those, so leaving them is one of the behaviours the real ROM may have).
//!
//! Semantics, in order of authority: what a unit's ROM returned (`tests/unit_results.rs`,
//! `docs/rom.md`, "Measured on a unit"); the routine's C standard (libc, libm, the compiler's
//! integer support); the function oracle's `romCall` model (the
//! maintainers' reference runner), which 2,360 verified functions have exercised,
//! for the choices C leaves open (the compares' sense); later observations on the firmware where they refine the table (cited
//! per row). Rows whose signature is `-` and that no note has identified are
//! [`Op::Unmodelled`]: calling one stops the run with its name rather than returning a value
//! nobody knows.

use crate::float;
use crate::StopReason;
use cpu_api::{Bus, PureService, Quad, Regs, Width};

/// `ASTAT.CC`, bit 5 (PRM Table 2-18).
pub const ASTAT_CC: u32 = 1 << 5;

/// Upper bound on a string or memory routine's length, a guard against a runaway scan of a
/// corrupt pointer (model-only; the real routine has none). 64 MiB.
pub const SCAN_LIMIT: u32 = 64 << 20;

/// What a routine does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    // Boot ROM API (handled by the model, which holds the state they need).
    /// `adi_rom_BootKernel(ADI_ROM_BOOT_CONFIG *)`.
    BootKernel,
    /// `adi_rom_otp_get(OTPCMD, uint32_t *)`.
    OtpGet,
    /// `adi_rom_otp_adi_get(OTPADICMD, uint32_t *)`.
    OtpAdiGet,
    /// `adi_rom_otp_cfg(void)`.
    OtpCfg,
    // Software float.
    F32Mul,
    F32Div,
    F32Add,
    F32Sub,
    I32ToF32,
    U32ToF32,
    /// `(float)(uint64_t)R1:R0`.
    U64ToF32,
    I64ToF32,
    F32ToI32,
    F32ToU32,
    F32ToFr32,
    /// Float to Q15 ([`float::f32_to_fr16`]), sign-extended in R0.
    F32ToFr16,
    /// `(long double)(float)R0`, binary32 to binary64, in R1:R0 ([`float::f32_to_f64`]).
    F32ToF64,
    /// Q31 to float ([`float::fr32_to_f32`]).
    Fr32ToF32,
    /// Q15 to float ([`float::fr16_to_f32`]).
    Fr16ToF32,
    /// A float times `2^R1` to a 64-bit integer in R1:R0 ([`float::f32_to_i64_scaled`]).
    F32ToI64Scaled,
    /// Dinkumware's `_FDtest(float *px)`: the class of `[R0]` in R0 ([`float::fdtest`]).
    FDtest,
    /// Dinkumware's `_FDnorm(unsigned short *ps)`: normalizes the zero-exponent float at `[R0]`
    /// in place, its exponent character in R0 ([`float::fdnorm`]).
    FDnorm,
    F32Lt,
    F32Ge,
    // libm.
    Atan2f,
    Atanf,
    Cosf,
    Expf,
    Floorf,
    Fmodf,
    Frexpf,
    Log10f,
    /// The natural logarithm ([`float::logf`]).
    Logf,
    /// `modff(float x, float *iptr)`: the integer part stored at `[R1]`, the fraction in R0.
    Modff,
    /// Dinkumware's `_FDscale(float *px, long lexp)`: `[R0] *= 2^R1`, the class in R0
    /// ([`float::fdscale`]).
    FDscale,
    Sinf,
    Asinf,
    Tanf,
    /// The tangent of a Q31 fraction of a quarter turn, in Q31 ([`float::tan_fr32`]).
    TanFr32,
    Sqrtf,
    // Integer support.
    I32Div,
    U32Div,
    I32Mod,
    U32Mod,
    I32Divmod,
    U32Divmod,
    I64Divmod,
    U64Divmod,
    I64Lshift,
    I64Mul,
    /// The high 64 bits of the unsigned product of R1:R0 and R3:R2, in R1:R0.
    U64MulHigh,
    U32Recip,
    /// The signed divide-by-invariant reciprocal of R0: multiplier in R0, shift in R1
    /// ([`i32_recip`]).
    I32Recip,
    I64Ashift,
    // libc.
    Memcpy,
    Memmove,
    Memset,
    Memchr,
    Memcmp,
    Strcat,
    Strchr,
    Strcmp,
    Strcpy,
    Strncmp,
    Strncpy,
    Strrchr,
    /// `strspn(s, set)`: the length of the prefix of `s` made of bytes in `set`.
    Strspn,
    /// `strcspn(s, set)`: the length of the prefix of `s` made of bytes not in `set`.
    Strcspn,
    /// `strpbrk(s, set)`: the first byte of `s` in `set`, or NULL.
    Strpbrk,
    Strstr,
    SparseSwitch,
    /// No semantics known: the run stops.
    Unmodelled,
}

/// One ROM entry point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routine {
    /// Entry address.
    pub addr: u32,
    /// The name in `bf70x_rom.tsv`.
    pub name: &'static str,
    /// The row's line number in `bf70x_rom.tsv` (the signature and evidence are there); 0 for
    /// an entry identified here and proposed for the table but not yet one of its rows (the
    /// evidence is then in the comment at the entry and in `docs/rom.md`).
    pub tsv_line: u16,
    /// The model.
    pub op: Op,
}

const fn r(addr: u32, name: &'static str, tsv_line: u16, op: Op) -> Routine {
    Routine {
        addr,
        name,
        tsv_line,
        op,
    }
}

/// Every row of `bf70x_rom.tsv`, in its order, plus the proposed rows (`tsv_line` 0) at their
/// place in address order within their section. The reset vector (`0x04000000`) and
/// `adi_rom_Boot` (`0x0400000c`) are not rows; the model handles them (`crate::model`).
pub const ROUTINES: &[Routine] = &[
    r(0x0402_1ac0, "rom_f32_mul", 10, Op::F32Mul),
    r(0x0402_19e4, "rom_f32_div", 11, Op::F32Div),
    r(0x0402_18e2, "rom_f32_add", 12, Op::F32Add),
    r(0x0402_18e0, "rom_f32_sub", 13, Op::F32Sub),
    r(0x0402_1854, "rom_i32_to_f32", 14, Op::I32ToF32),
    r(0x0402_0fd8, "rom_f32_to_i32", 15, Op::F32ToI32),
    r(0x0402_101c, "rom_f32_to_u32", 16, Op::F32ToU32),
    // Sense of the compares, observed in the float printing (0x040217d0 is >=,
    // 0x040217fc is strict <, from _vformat_float's 1e7 and 1e6 boundaries).
    r(0x0402_17d0, "rom_f32_cmp_040217d0", 17, Op::F32Ge),
    r(0x0402_17fc, "rom_f32_cmp_040217fc", 18, Op::F32Lt),
    r(0x0402_18a0, "rom_u32_to_f32", 19, Op::U32ToF32),
    r(0x0402_12cc, "rom_f32_to_fr32", 20, Op::F32ToFr32),
    // Float to Q15 (measured), the entry after f32_to_fr32. Its one OS site (0x8c098756,
    // init_controllers) passes R0 = an encoder event's fract32 / 2^31 and adds the result's low
    // half to a ctl_knob value (0x8c089cb8), where the page's other knobs add the event's high
    // half (0x8c08d5ca). R1 is the entry's label pointer ("brightness", the initializer at
    // 0x84009310), not an argument.
    r(0x0402_1310, "rom_f32_to_fr16", 21, Op::F32ToFr16),
    // observed: rapidjson `ParseNumber` (0x8d4f0fce and 3 more) converts its uint64_t
    // mantissa with R1:R0 = the value; other sites multiply the result by 1e6.
    r(0x0402_173c, "rom_u64_to_f32", 22, Op::U64ToF32),
    // The signed one (proposed name rom_i64_to_f32), right before the unsigned one as
    // rom_i32_to_f32 is before rom_u32_to_f32. observed: OS 1.2.5's fit of the MIDI clock's times
    // (0x8c17c260, 7 calls) and its tempo estimate (0x8c17c7c0) pass sign-extended 64-bit
    // counts, sums and time differences in R1:R0 and give R0 to the float routines. The rounding
    // is the other three conversions'; it is not measured here.
    r(0x0402_16d8, "rom_i64_to_f32", 0, Op::I64ToF32),
    // float to long double (proposed name rom_f32_to_f64). observed: the OS's scanf float
    // store (0x8fed230e) converts the parsed float with it for the `L` modifier only and stores
    // R0, R1 as the 8-byte long double; `l` and no modifier store R0.
    r(0x0402_0f84, "rom_f32_to_f64", 23, Op::F32ToF64),
    // Q31 to float (proposed name rom_fr32_to_f32), read from its callers. observed: the OP-1
    // Field OS 1.7.6's atan2f (0x11a0a41c) and asinf (0x11a0a304) work on a Q31 fraction and turn
    // it back into the float they go on with; they get theirs from rom_f32_to_fr32.
    r(0x0402_051c, "rom_fr32_to_f32", 0, Op::Fr32ToF32),
    // Q15 to float (proposed name rom_fr16_to_f32), read from its callers. observed: the same
    // OS's layout code passes a sign-extended int16 and scales the result by 1024.0 into Q10
    // (44 sites); f32_to_fr16 (0x04021310) is its inverse.
    r(0x0402_1bdc, "rom_fr16_to_f32", 0, Op::Fr16ToF32),
    // asinf, by a unit's results.
    // observed: `prism_screen_update` (0x8d525782) refracts with asin(n * sin(t - A)) + A,
    // n = 1.69 in R1 at the call; ROM order puts it before atan2f.
    r(0x0401_0d54, "rom_asinf", 25, Op::Asinf),
    r(0x0401_1354, "rom_atan2f", 26, Op::Atan2f),
    // Named rom_ceilf at first, from the ROM order read as atan2 < ceil < cos. observed:
    // all four call sites take the angle of a slope (`prism_screen_update` 0x8d5256ec and
    // 0x8d525752: atan of a Q10 slope, then asin(n sin(t - A)) + A, then tanf;
    // `prism_screen_setup` 0x8d52211a and 0x8d5221a6 store it in Q10), and the order read on
    // the C names, asinf < atan2f < atanf < ceilf < cosf, puts atanf here as well.
    r(0x0401_1830, "rom_atanf", 27, Op::Atanf),
    r(0x0401_5188, "rom_cosf", 28, Op::Cosf),
    r(0x0401_6a40, "rom_expf", 29, Op::Expf),
    // float * 2^R1 to a 64-bit integer (proposed name rom_f32_to_i64_scaled), read from its
    // callers. observed: the OP-1 Field OS 1.7.6's sinf and cosf (0x11a0acdc, 0x11a0a5b8) pass
    // |x| and 48 or 46, and subtract a multiple of pi held in Q48 or Q46 from R1:R0.
    r(0x0401_7550, "rom_f32_to_i64_scaled", 0, Op::F32ToI64Scaled),
    r(0x0401_75a4, "rom_floorf", 30, Op::Floorf),
    r(0x0401_7760, "rom_fmodf", 31, Op::Fmodf),
    r(0x0401_7868, "rom_frexpf", 32, Op::Frexpf),
    // The high half of a 64 x 64 unsigned multiply (proposed name rom_u64_mul_high), read from
    // its callers. observed: the OP-1 Field OS 1.7.6's fixed-point square root (0x11a0af22) is
    // Newton's y = y (3 - x y^2) / 2 with x in U0.64, y in U2.62 and 3 in Q4.60, which holds for
    // this product and no other.
    r(0x0401_a39c, "rom_u64_mul_high", 0, Op::U64MulHigh),
    r(0x0401_a450, "rom_log10f", 33, Op::Log10f),
    // The table's row says rom_powf, read off the ROM order (log10f < powf). Measured on a unit:
    // the natural logarithm of R0 alone (2.0 gives 0.693147, 10.0 gives 2.302585, with any R1).
    // The OS's callers pass one argument: a key-pressure curve and a drum's pitch.
    r(0x0401_a76c, "rom_logf", 34, Op::Logf),
    // modff, by a unit's results. The OS's own powf (L2 0x0800fc68) calls it four times, at
    // 0x0800fed8/ff30/ff80/ffc4, with R0 = the preceding rom_f32_mul's 16*v and R1 = the address
    // of a stack float, then multiplies the stored float by 0.0625 and never reads R0:
    // Cody-Waite's REDUCE, trunc(16v)/16.
    r(0x0401_adec, "rom_modff", 35, Op::Modff),
    r(0x0401_cfb8, "rom_sinf", 36, Op::Sinf),
    r(0x0401_d7e0, "rom_sqrtf", 37, Op::Sqrtf),
    // tan of a Q31 fraction of a quarter turn (proposed name rom_tan_fr32), read from its
    // caller. observed: the OP-1 Field OS 1.7.6's filter design (0x8f04b3b0) passes 2 f / fs, at
    // most 0.5, and makes a second-order section's coefficients of the result K and K^2 as the
    // bilinear transform does with K = tan(pi f / fs), which is 1 at that limit.
    r(0x0401_d8e4, "rom_tan_fr32", 0, Op::TanFr32),
    // tanf, by a unit's results.
    // observed: `prism_screen_update` (0x8d525858) draws a ray with slope tan(angle) * 1024
    // (Q10, then y0 + (dx * slope) >> 10); ROM order puts it after sqrtf.
    r(0x0401_dc0c, "rom_tanf", 38, Op::Tanf),
    r(0x0402_058c, "rom_i32_div", 40, Op::I32Div),
    r(0x0402_0610, "rom_u32_div", 41, Op::U32Div),
    r(0x0402_279c, "rom_i32_mod", 42, Op::I32Mod),
    r(0x0402_287c, "rom_u32_mod", 43, Op::U32Mod),
    r(0x0402_0a70, "rom_i32_divmod", 44, Op::I32Divmod),
    r(0x0402_0b84, "rom_u32_divmod", 45, Op::U32Divmod),
    // Both also return the 64-bit remainder in R3:R2, measured on a unit (docs/rom.md); the OS's
    // callers read it (_format_u64_digits after the signed one; 0x8c1aceac, 0x8c1ad314 and
    // 0x8c17b96a after the unsigned one). The function oracle's rom_extra op is i64_divmod.
    r(0x0402_0b22, "rom_i64_div", 46, Op::I64Divmod),
    r(0x0402_0c02, "rom_u64_div", 47, Op::U64Divmod),
    // A signed count (negative = logical right shift): the oracle's default model since the
    // final pass ("i64_lshift"), from sha256_final's R2 = -n calls (observed).
    r(0x0402_2340, "rom_i64_shl", 48, Op::I64Lshift),
    // 64 x 64 multiply, low 64 bits, observed in yaffs_totalspace_common and
    // mktime; the oracle's rom_extra i64_mul.
    r(0x0402_24a2, "rom_fn64_040224a2", 49, Op::I64Mul),
    // The divide-by-invariant reciprocal, observed in pwr_set_freq; the
    // oracle's rom_extra u32_recip.
    r(0x0402_0920, "rom_fn_04020920", 50, Op::U32Recip),
    // The signed reciprocal (proposed name rom_i32_recip). observed: both OS sites
    // (0x8d4d4a62, 0x8d4d4c8e) pass d = 1000 << k and divide with Granlund-Montgomery's signed
    // sequence using R0 as the multiplier and R1 as the post-shift (0x8d4d4ac0).
    r(0x0402_0860, "rom_i32_recip", 51, Op::I32Recip),
    // 64-bit shift by a signed count, arithmetic right, observed in
    // yaffs_addr_to_chunk; the oracle's rom_extra i64_ashift.
    r(0x0402_04ec, "rom_fn_040204ec", 52, Op::I64Ashift),
    r(0x0402_01c4, "rom_memcpy", 54, Op::Memcpy),
    r(0x0402_0218, "rom_memmove", 55, Op::Memmove),
    r(0x0402_2ea8, "rom_memset", 56, Op::Memset),
    r(0x0402_3048, "rom_memchr", 57, Op::Memchr),
    r(0x0402_3068, "rom_memcmp", 58, Op::Memcmp),
    r(0x0402_30c4, "rom_memcpy_libc", 59, Op::Memcpy),
    r(0x0402_3174, "rom_strcat", 60, Op::Strcat),
    r(0x0402_319c, "rom_strchr", 61, Op::Strchr),
    r(0x0402_31b4, "rom_strcmp", 62, Op::Strcmp),
    r(0x0402_3238, "rom_strcpy", 63, Op::Strcpy),
    // strcspn and strspn (C99 7.21.5.3, 7.21.5.6).
    // observed: the OS's strtok_r-shaped routine at 0x8fed33f0 skips `strspn(s, delim)`
    // bytes, then cuts at `strcspn`; both in the ROM's alphabetical string block.
    r(0x0402_3248, "rom_strcspn", 64, Op::Strcspn),
    r(0x0402_32b4, "rom_strncmp", 65, Op::Strncmp),
    r(0x0402_32e4, "rom_strncpy", 66, Op::Strncpy),
    // observed: jsoncpp `valueToQuotedString` (0x8c05839a) calls it with the JSON escape set
    // and takes the plain-quote path on NULL.
    r(0x0402_3364, "rom_strpbrk", 67, Op::Strpbrk),
    r(0x0402_3384, "rom_strrchr", 68, Op::Strrchr),
    r(0x0402_339c, "rom_strspn", 69, Op::Strspn),
    r(0x0402_33c4, "rom_strstr", 70, Op::Strstr),
    r(0x0402_3434, "rom_fdscale", 71, Op::FDscale),
    // Dinkumware's _FDnorm (proposed name rom_fdnorm). observed: the OS's _FDunscale
    // (0x8fed36cc) calls it with R0 = px for a zero exponent field and treats R0 > 0 as zero,
    // else sets the biased exponent to 126 and stores R0 - 126 as the exponent.
    r(0x0402_3564, "rom_fdnorm", 72, Op::FDnorm),
    r(0x0402_2a84, "rom_sparse_switch", 73, Op::SparseSwitch),
    // Dinkumware's _FDtest (proposed name rom_fdtest). observed: the OS's ldexpf (0x8fed2f34)
    // calls it with R0 = &x and returns x unchanged unless R0 < 0, then calls _FDscale.
    r(0x0402_2e6c, "rom_fdtest", 74, Op::FDtest),
    r(0x0400_0008, "adi_rom_BootKernel", 76, Op::BootKernel),
    r(0x0400_0048, "adi_rom_otp_get", 77, Op::OtpGet),
    r(0x0400_004c, "adi_rom_otp_adi_get", 78, Op::OtpAdiGet),
    r(0x0400_0054, "adi_rom_otp_cfg", 79, Op::OtpCfg),
];

/// The routine at `addr`: the first row of [`ROUTINES`] at that address, by a binary search of
/// an index sorted by address (every ROM call is serviced through this; the table is long).
pub fn find(addr: u32) -> Option<&'static Routine> {
    static INDEX: std::sync::OnceLock<Vec<(u32, u16)>> = std::sync::OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut v: Vec<(u32, u16)> = ROUTINES
            .iter()
            .enumerate()
            .map(|(i, r)| (r.addr, i as u16))
            .collect();
        v.sort_unstable();
        v
    });
    let k = index.partition_point(|&(a, _)| a < addr);
    match index.get(k) {
        Some(&(a, i)) if a == addr => Some(&ROUTINES[usize::from(i)]),
        _ => None,
    }
}

/// Where the core continues after a routine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// At RETS.
    Return,
    /// At this address (the sparse switch).
    Jump(u32),
}

fn rd8(bus: &mut dyn Bus, a: u32) -> Result<u8, StopReason> {
    bus.read(a, Width::B1)
        .map(|v| v as u8)
        .map_err(StopReason::Bus)
}

fn wr8(bus: &mut dyn Bus, a: u32, v: u8) -> Result<(), StopReason> {
    bus.write(a, Width::B1, u64::from(v))
        .map_err(StopReason::Bus)
}

fn rd32(bus: &mut dyn Bus, a: u32) -> Result<u32, StopReason> {
    bus.read(a, Width::B4)
        .map(|v| v as u32)
        .map_err(StopReason::Bus)
}

fn guard(n: u32) -> Result<(), StopReason> {
    if n > SCAN_LIMIT {
        Err(StopReason::Guard("length or string beyond 64 MiB"))
    } else {
        Ok(())
    }
}

/// The address of `s`'s terminating zero.
fn str_end(bus: &mut dyn Bus, s: u32) -> Result<u32, StopReason> {
    let mut i = 0u32;
    while rd8(bus, s.wrapping_add(i))? != 0 {
        i += 1;
        guard(i)?;
    }
    Ok(s.wrapping_add(i))
}

fn copy(bus: &mut dyn Bus, dst: u32, src: u32, n: u32) -> Result<(), StopReason> {
    guard(n)?;
    // Read everything first: a correct memmove, and memcpy's overlap behaviour as the function
    // oracle models it.
    // Plain memory in one step where the bus can (`Bus::read_plain_run`), the same bytes and
    // effects as the byte loops.
    let mut buf = vec![0u8; n as usize];
    if !bus.read_plain_run(src, &mut buf) {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = rd8(bus, src.wrapping_add(i as u32))?;
        }
    }
    if !bus.write_plain_run(dst, &buf, 1) {
        for (i, &b) in buf.iter().enumerate() {
            wr8(bus, dst.wrapping_add(i as u32), b)?;
        }
    }
    Ok(())
}

fn set64(r: &mut [u32; 4], v: u64) {
    r[0] = v as u32;
    r[1] = (v >> 32) as u32;
}

fn set_cc(regs: &mut Regs, cc: bool) {
    if cc {
        regs.astat |= ASTAT_CC;
    } else {
        regs.astat &= !ASTAT_CC;
    }
}

/// `ceil(log2 d)` and the Granlund-Montgomery multiplier `floor(2^32 (2^l - d) / d) + 1`, so
/// that `n / d == (((n - t) >> min(l, 1)) + t) >> max(l - 1, 0)` with `t = mulhi(m, n)` for
/// every 32-bit `n`. `d = 0` has none; the ROM returns (2, -1) (measured).
pub fn u32_recip(d: u32) -> (u32, u32) {
    if d == 0 {
        return (2, u32::MAX);
    }
    let l = 32 - (d - 1).leading_zeros();
    let l = if d == 1 { 0 } else { l };
    let m = ((1u128 << 32) * ((1u128 << l) - u128::from(d))) / u128::from(d) + 1;
    (m as u32, l)
}

/// The signed divide-by-invariant reciprocal of `d` (Granlund and Montgomery, "Division by
/// Invariant Integers using Multiplication", PLDI 1994, Figure 5.2, N = 32): with
/// `l = max(ceil(log2 |d|), 1)` and `m = 1 + floor(2^(31 + l) / |d|)`, returns `(m - 2^32,
/// l - 1)`, so that `q0 = ((n + mulsh(m - 2^32, n)) >> (l - 1)) - (n >> 31)` and
/// `q = (q0 ^ (d >> 31)) - (d >> 31)` is `n / d` truncated for every 32-bit `n` (the OS's
/// sequence; observed at `0x8d4d4ac0`). Any multiplier and shift the sequence divides with
/// would serve the OS; the ROM returned this one for each of the ten positive divisors a unit was
/// asked. `d = 0` has none: (0, 0), assumed.
pub fn i32_recip(d: u32) -> (u32, u32) {
    let ad = (d as i32).unsigned_abs();
    if ad == 0 {
        return (0, 0);
    }
    let l = (32 - (ad - 1).leading_zeros()).max(1);
    let m = (1u64 << (31 + l)) / u64::from(ad) + 1;
    (m as u32, l - 1)
}

/// `m / 0` as the ROM's unsigned divisions answer it: `(quotient, remainder)`, measured on a unit
/// (`docs/rom.md`, "A divisor of 0"). The remainder is `m mod 2`. The quotient of a dividend of
/// 32 bits is the complement of the bits below its top bit, without the lowest; of a longer one,
/// all ones up to the top bit. The dividends 0 and 1 give (1, 0) and (0, 0).
fn div_by_zero(m: u64) -> (u64, u64) {
    if m < 2 {
        return (u64::from(m == 0), 0);
    }
    let below = (1u64 << m.ilog2()) - 1;
    let q = if m >> 32 != 0 {
        below << 1 | 1
    } else {
        (!m & below) >> 1
    };
    (q, m & 1)
}

/// `a / 0` of the signed 32-bit divisions: on the magnitude, whose top bit stays in the 31-bit
/// quotient, with the dividend's sign on both results (measured). `zero` is `0 / 0`'s quotient,
/// 1 or, in the divmod, `0x80000000`.
fn i32_div_by_zero(a: u32, zero: u32) -> (u32, u32) {
    if a == 0 {
        return (zero, 0);
    }
    let m = (a as i32).unsigned_abs();
    let top = 1u32 << m.ilog2();
    let q = (top | (!m & (top - 1)) >> 1) & 0x7fff_ffff;
    if a >> 31 != 0 {
        (q.wrapping_neg(), (m & 1).wrapping_neg())
    } else {
        (q, m & 1)
    }
}

/// `x / 0` of the signed 64-bit division: [`div_by_zero`] of the magnitude, with the dividend's
/// sign on both results (measured).
fn i64_div_by_zero(x: i64) -> (i64, i64) {
    let (q, r) = div_by_zero(x.unsigned_abs());
    if x < 0 {
        ((q as i64).wrapping_neg(), -(r as i64))
    } else {
        (q as i64, r as i64)
    }
}

/// Run one routine (any [`Op`] except the boot API's, which the model handles).
pub fn call(rt: &Routine, regs: &mut Regs, bus: &mut dyn Bus) -> Result<Next, StopReason> {
    call_with(rt, regs, bus, true)
}

/// What a routine that only computes leaves in R0 to R3 (`None`: `op` does more, or another
/// register or CC is its result).
#[inline(always)]
fn pure(op: Op, mut r: [u32; 4], i64_div_remainder: bool) -> Option<[u32; 4]> {
    let [a, b, c, d] = r;
    let a64 = u64::from(b) << 32 | u64::from(a);
    let b64 = u64::from(d) << 32 | u64::from(c);
    match op {
        Op::F32Mul => r[0] = float::mul(a, b),
        Op::F32Div => r[0] = float::div(a, b),
        Op::F32Add => r[0] = float::add(a, b),
        Op::F32Sub => r[0] = float::sub(a, b),
        Op::I32ToF32 => r[0] = float::i32_to_f32(a),
        Op::U32ToF32 => r[0] = float::u32_to_f32(a),
        Op::U64ToF32 => r[0] = float::u64_to_f32(a64),
        Op::I64ToF32 => r[0] = float::i64_to_f32(a64),
        Op::F32ToI32 => r[0] = float::f32_to_i32(a),
        Op::F32ToU32 => r[0] = float::f32_to_u32(a),
        Op::F32ToFr32 => r[0] = float::f32_to_fr32(a),
        Op::F32ToFr16 => r[0] = float::f32_to_fr16(a),
        Op::Fr32ToF32 => r[0] = float::fr32_to_f32(a),
        Op::Fr16ToF32 => r[0] = float::fr16_to_f32(a),
        Op::F32ToI64Scaled => set64(&mut r, float::f32_to_i64_scaled(a, b)),
        Op::TanFr32 => r[0] = float::tan_fr32(a),
        Op::Atan2f => r[0] = float::atan2f(a, b),
        Op::Atanf => r[0] = float::atanf(a),
        Op::Cosf => r[0] = float::cosf(a),
        Op::Expf => r[0] = float::expf(a),
        Op::Floorf => r[0] = float::floorf(a),
        Op::Fmodf => r[0] = float::fmodf(a, b),
        Op::Log10f => r[0] = float::log10f(a),
        Op::Logf => r[0] = float::logf(a),
        Op::F32ToF64 => {
            let v = float::f32_to_f64(a);
            r[0] = v as u32;
            r[1] = (v >> 32) as u32;
        }
        Op::Sinf => r[0] = float::sinf(a),
        Op::Asinf => r[0] = float::asinf(a),
        Op::Tanf => r[0] = float::tanf(a),
        Op::Sqrtf => r[0] = float::sqrtf(a),
        // i32::MIN / -1 wraps, as Java's int division does; a divisor of 0 is `div_by_zero`'s.
        Op::I32Div => {
            r[0] = if b == 0 {
                i32_div_by_zero(a, 1).0
            } else {
                (a as i32).wrapping_div(b as i32) as u32
            }
        }
        Op::U32Div => {
            r[0] = a
                .checked_div(b)
                .unwrap_or(div_by_zero(u64::from(a)).0 as u32)
        }
        Op::I32Mod => {
            r[0] = if b == 0 {
                i32_div_by_zero(a, 1).1
            } else {
                (a as i32).wrapping_rem(b as i32) as u32
            }
        }
        Op::U32Mod => {
            r[0] = a
                .checked_rem(b)
                .unwrap_or(div_by_zero(u64::from(a)).1 as u32)
        }
        Op::I32Divmod => {
            (r[0], r[1]) = if b == 0 {
                i32_div_by_zero(a, 0x8000_0000)
            } else {
                let (x, y) = (a as i32, b as i32);
                (x.wrapping_div(y) as u32, x.wrapping_rem(y) as u32)
            }
        }
        Op::U32Divmod => {
            (r[0], r[1]) = match a.checked_div(b) {
                Some(q) => (q, a % b),
                None => {
                    let (q, m) = div_by_zero(u64::from(a));
                    (q as u32, m as u32)
                }
            };
        }
        Op::I64Divmod => {
            let (x, y) = (a64 as i64, b64 as i64);
            let (q, rm) = if y != 0 {
                (x.wrapping_div(y), x.wrapping_rem(y))
            } else if i64_div_remainder {
                i64_div_by_zero(x)
            } else {
                (0, 0)
            };
            set64(&mut r, q as u64);
            if i64_div_remainder {
                r[2] = rm as u32;
                r[3] = (rm as u64 >> 32) as u32;
            }
        }
        Op::U64Divmod => {
            let (q, rm) = match a64.checked_div(b64) {
                Some(q) => (q, a64 % b64),
                None if i64_div_remainder => div_by_zero(a64),
                None => (0, 0),
            };
            set64(&mut r, q);
            if i64_div_remainder {
                r[2] = rm as u32;
                r[3] = (rm >> 32) as u32;
            }
        }
        Op::I64Lshift => {
            let sc = c as i32;
            let q = if !(-63..=63).contains(&sc) {
                0
            } else if sc >= 0 {
                a64 << sc
            } else {
                a64 >> -sc
            };
            set64(&mut r, q);
        }
        Op::I64Mul => set64(&mut r, a64.wrapping_mul(b64)),
        Op::U64MulHigh => set64(&mut r, ((u128::from(a64) * u128::from(b64)) >> 64) as u64),
        Op::I32Recip => {
            let (m, s) = i32_recip(a);
            r[0] = m;
            r[1] = s;
        }
        Op::U32Recip => {
            let (m, l) = u32_recip(a);
            r[0] = m;
            r[1] = l;
        }
        Op::I64Ashift => {
            let sh = c as i32;
            let q = if sh >= 0 {
                if sh > 63 {
                    0
                } else {
                    a64 << sh
                }
            } else {
                ((a64 as i64) >> (-(sh as i64)).min(63)) as u64
            };
            set64(&mut r, q);
        }
        _ => return None,
    }
    Some(r)
}

/// [`pure`] of one `op` as a function of its own, for the core to call itself.
macro_rules! pure_services {
    ($($op:ident)*) => {
        fn pure_service(op: Op, i64_div_remainder: bool) -> Option<PureService> {
            match op {
                $(Op::$op => {
                    extern "C" fn plain(r10: u64, r32: u64) -> Quad {
                        quad(Op::$op, r10, r32, false)
                    }
                    extern "C" fn with_remainder(r10: u64, r32: u64) -> Quad {
                        quad(Op::$op, r10, r32, true)
                    }
                    Some(if i64_div_remainder { with_remainder } else { plain })
                })*
                _ => None,
            }
        }
    };
}

pure_services! {
    F32Mul F32Div F32Add F32Sub I32ToF32 U32ToF32 U64ToF32 I64ToF32 F32ToI32 F32ToU32 F32ToFr32 F32ToFr16 Fr32ToF32 Fr16ToF32 F32ToI64Scaled TanFr32 Atan2f Atanf Cosf Expf Floorf Fmodf Log10f Logf F32ToF64 Sinf Asinf Tanf Sqrtf I32Div U32Div I32Mod U32Mod I32Divmod U32Divmod I64Divmod U64Divmod I64Lshift I64Mul U64MulHigh I32Recip U32Recip I64Ashift
}

#[inline(always)]
fn quad(op: Op, r10: u64, r32: u64, i64_div_remainder: bool) -> Quad {
    let r = [
        r10 as u32,
        (r10 >> 32) as u32,
        r32 as u32,
        (r32 >> 32) as u32,
    ];
    let r = pure(op, r, i64_div_remainder).expect("an op `pure` has");
    Quad {
        r10: u64::from(r[1]) << 32 | u64::from(r[0]),
        r32: u64::from(r[3]) << 32 | u64::from(r[2]),
    }
}

/// The routines that only compute, by address (`Cpu::set_pure_services`).
pub fn pure_table(i64_div_remainder: bool) -> Vec<(u32, PureService)> {
    // By `find`, which decides for an address with two rows.
    ROUTINES
        .iter()
        .filter_map(|r| find(r.addr))
        .filter_map(|r| Some((r.addr, pure_service(r.op, i64_div_remainder)?)))
        .collect()
}

/// [`call`] with the one modelling choice the oracles disagree on: whether the 64-bit divisions,
/// `rom_i64_div` (`0x04020b22`) and `rom_u64_div` (`0x04020c02`), also write the remainder to
/// R3:R2 (the default, and what a unit does) or leave them as the reference boot emulator's
/// `i64_div` and `u64_div` do, whose quotient for a divisor of 0 is 0. The board's comparisons
/// with the reference runs use `false`.
pub fn call_with(
    rt: &Routine,
    regs: &mut Regs,
    bus: &mut dyn Bus,
    i64_div_remainder: bool,
) -> Result<Next, StopReason> {
    let op = rt.op;
    let r = [regs.r[0], regs.r[1], regs.r[2], regs.r[3]];
    if let Some(r) = pure(op, r, i64_div_remainder) {
        regs.r[..4].copy_from_slice(&r);
        return Ok(Next::Return);
    }
    let [a, b, c, _] = r;
    match op {
        Op::F32Lt => set_cc(regs, float::lt(a, b)),
        Op::F32Ge => set_cc(regs, float::ge(a, b)),
        Op::Frexpf => {
            let (m, e) = float::frexpf(a);
            bus.write(b, Width::B4, u64::from(e as u32))
                .map_err(StopReason::Bus)?;
            regs.r[0] = m;
        }
        Op::Modff => {
            let (frac, ip) = float::modff(a);
            bus.write(b, Width::B4, u64::from(ip))
                .map_err(StopReason::Bus)?;
            regs.r[0] = frac;
        }
        Op::FDtest => regs.r[0] = float::fdtest(rd32(bus, a)?) as u32,
        Op::FDnorm => {
            let (v, xchar) = float::fdnorm(rd32(bus, a)?);
            bus.write(a, Width::B4, u64::from(v))
                .map_err(StopReason::Bus)?;
            regs.r[0] = xchar as u32;
        }
        Op::FDscale => {
            let (v, class) = float::fdscale(rd32(bus, a)?, b as i32);
            bus.write(a, Width::B4, u64::from(v))
                .map_err(StopReason::Bus)?;
            regs.r[0] = class as u32;
        }
        Op::Memcpy | Op::Memmove => copy(bus, a, b, c)?,
        Op::Memset => {
            guard(c)?;
            if !bus.write_plain_run(a, &vec![b as u8; c as usize], 1) {
                for i in 0..c {
                    wr8(bus, a.wrapping_add(i), b as u8)?;
                }
            }
        }
        Op::Memchr => {
            guard(c)?;
            let mut hit = 0;
            for i in 0..c {
                if rd8(bus, a.wrapping_add(i))? == b as u8 {
                    hit = a.wrapping_add(i);
                    break;
                }
            }
            regs.r[0] = hit;
        }
        Op::Memcmp => {
            guard(c)?;
            let mut res = 0i32;
            for i in 0..c {
                let (x, y) = (rd8(bus, a.wrapping_add(i))?, rd8(bus, b.wrapping_add(i))?);
                if x != y {
                    res = i32::from(x) - i32::from(y);
                    break;
                }
            }
            regs.r[0] = res as u32;
        }
        Op::Strcmp | Op::Strncmp => {
            let n = if op == Op::Strcmp { u32::MAX } else { c };
            let mut res = 0i32;
            let mut i = 0u32;
            while i < n {
                let (x, y) = (rd8(bus, a.wrapping_add(i))?, rd8(bus, b.wrapping_add(i))?);
                if x != y {
                    res = i32::from(x) - i32::from(y);
                    break;
                }
                if x == 0 {
                    break;
                }
                i += 1;
                guard(i)?;
            }
            regs.r[0] = res as u32;
        }
        Op::Strcpy => {
            let mut i = 0u32;
            loop {
                let x = rd8(bus, b.wrapping_add(i))?;
                wr8(bus, a.wrapping_add(i), x)?;
                if x == 0 {
                    break;
                }
                i += 1;
                guard(i)?;
            }
        }
        Op::Strncpy => {
            guard(c)?;
            let mut end = false;
            for i in 0..c {
                let x = if end { 0 } else { rd8(bus, b.wrapping_add(i))? };
                if x == 0 {
                    end = true;
                }
                wr8(bus, a.wrapping_add(i), x)?;
            }
        }
        Op::Strcat => {
            let e = str_end(bus, a)?;
            let mut i = 0u32;
            loop {
                let x = rd8(bus, b.wrapping_add(i))?;
                wr8(bus, e.wrapping_add(i), x)?;
                if x == 0 {
                    break;
                }
                i += 1;
                guard(i)?;
            }
        }
        Op::Strchr | Op::Strrchr => {
            // The terminator is part of the string: strchr(s, 0) finds it.
            let e = str_end(bus, a)?;
            let mut hit = 0;
            let mut p = a;
            loop {
                if rd8(bus, p)? == b as u8 {
                    hit = p;
                    if op == Op::Strchr {
                        break;
                    }
                }
                if p == e {
                    break;
                }
                p = p.wrapping_add(1);
            }
            regs.r[0] = hit;
        }
        Op::Strspn | Op::Strcspn | Op::Strpbrk => {
            // The set's terminator is not a member: strcspn stops at the end of `s`. strpbrk is
            // strcspn's stop as a pointer, NULL at the end of `s` (C99 7.21.5.4).
            let set_end = str_end(bus, b)?;
            let mut n = 0u32;
            loop {
                let c = rd8(bus, a.wrapping_add(n))?;
                if c == 0 {
                    break;
                }
                let mut member = false;
                let mut q = b;
                while q != set_end {
                    if rd8(bus, q)? == c {
                        member = true;
                        break;
                    }
                    q = q.wrapping_add(1);
                }
                if member == (op != Op::Strspn) {
                    break;
                }
                n += 1;
                guard(n)?;
            }
            regs.r[0] = if op != Op::Strpbrk {
                n
            } else if rd8(bus, a.wrapping_add(n))? == 0 {
                0
            } else {
                a.wrapping_add(n)
            };
        }
        Op::Strstr => {
            let ea = str_end(bus, a)?;
            let nb = str_end(bus, b)?.wrapping_sub(b);
            let mut hit = 0;
            let mut p = a;
            while p.wrapping_add(nb) <= ea {
                let mut m = true;
                for k in 0..nb {
                    if rd8(bus, p.wrapping_add(k))? != rd8(bus, b.wrapping_add(k))? {
                        m = false;
                        break;
                    }
                }
                if m {
                    hit = p;
                    break;
                }
                p = p.wrapping_add(1);
            }
            regs.r[0] = hit;
        }
        Op::SparseSwitch => {
            // P0 = { N, key[N], default, target[N] }, R0 = the value; no register changes.
            let t = regs.p[0];
            let n = rd32(bus, t)?;
            if n > 4096 {
                return Err(StopReason::Guard("sparse switch table larger than 4096"));
            }
            let mut next = rd32(bus, t.wrapping_add(4 + 4 * n))?;
            for i in 0..n {
                if rd32(bus, t.wrapping_add(4 + 4 * i))? == a {
                    next = rd32(bus, t.wrapping_add(8 + 4 * n + 4 * i))?;
                    break;
                }
            }
            return Ok(Next::Jump(next));
        }
        Op::BootKernel | Op::OtpGet | Op::OtpAdiGet | Op::OtpCfg | Op::Unmodelled => {
            return Err(StopReason::Unmodelled { name: rt.name })
        }
        _ => unreachable!("`pure` has served the rest"),
    }
    Ok(Next::Return)
}

#[cfg(test)]
mod find_tests {
    use super::*;

    /// `find` is the first row at the address in table order, as the linear search was, for
    /// every row's address, its neighbours and the ends of the space.
    #[test]
    fn find_matches_a_linear_search() {
        let linear = |a: u32| ROUTINES.iter().find(|r| r.addr == a);
        let mut addrs = vec![0, 1, u32::MAX, 0x0400_0000, 0x0400_000c];
        for r in ROUTINES {
            addrs.extend([r.addr.wrapping_sub(2), r.addr, r.addr.wrapping_add(2)]);
        }
        for a in addrs {
            // By content, not pointer: each use of the `const` table may be its own copy.
            let key = |r: &Routine| (r.addr, r.name, r.tsv_line);
            assert_eq!(find(a).map(key), linear(a).map(key), "{a:#x}");
        }
    }

    /// `pure_table` has every routine `pure` has, and each function leaves what `pure` leaves.
    #[test]
    fn the_pure_table_is_what_pure_does() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for remainder in [false, true] {
            let table = pure_table(remainder);
            for r in ROUTINES {
                let op = find(r.addr).expect("a row").op;
                let f = table.iter().find(|t| t.0 == r.addr).map(|t| t.1);
                assert_eq!(f.is_some(), pure(op, [1; 4], remainder).is_some(), "{r:?}");
                let Some(f) = f else { continue };
                for k in 0..2000 {
                    // Whole words, small ones (a shift count, a divisor of 0) and floats near 1.
                    let v: [u32; 4] = std::array::from_fn(|_| match (next() >> 40) % 3 {
                        0 => next() as u32,
                        1 => ((next() >> 32) as i32 >> 25) as u32,
                        _ => 0x3f80_0000 ^ (next() as u32 & 0x87ff_ffff),
                    });
                    let q = f(
                        u64::from(v[1]) << 32 | u64::from(v[0]),
                        u64::from(v[3]) << 32 | u64::from(v[2]),
                    );
                    let got = [q.r10, q.r10 >> 32, q.r32, q.r32 >> 32].map(|w| w as u32);
                    assert_eq!(Some(got), pure(op, v, remainder), "{r:?} {k} {v:x?}");
                }
            }
        }
    }
}
