//! The ROM routines against values computed independently: hand-derived IEEE bit patterns,
//! the host's binary64 libm (for the transcendental functions, as a reference only: the model
//! does not call it), exact identities, and C's definitions of the string functions.

mod common;

use bus::SystemBus;
use common::*;
use cpu_api::{Bus, Regs, Width};
use rom::float::{self, CANONICAL_NAN, INVALID};
use rom::routines::{self, ASTAT_CC};
use rom::{Outcome, RomModel};

/// Call the routine at `addr` with R0..R3 and return the registers after.
fn call(bus: &mut SystemBus, addr: u32, args: &[u32]) -> Regs {
    call_on(RomModel::new(), bus, addr, args)
}

/// [`call`] on the given model.
fn call_on(mut model: RomModel, bus: &mut SystemBus, addr: u32, args: &[u32]) -> Regs {
    let mut regs = Regs::reset(addr);
    for (i, a) in args.iter().enumerate() {
        regs.r[i] = *a;
    }
    regs.rets = 0x11a0_0040;
    let o = model.service_regs(&mut regs, bus);
    assert_eq!(o, Outcome::Continue, "routine {addr:08x}");
    regs
}

fn bus() -> SystemBus {
    bus_with(Vec::new(), 0x100, 0x1000).0
}

fn fb(x: f32) -> u32 {
    x.to_bits()
}

// ---- table ---------------------------------------------------------------------------------

#[test]
fn table_has_the_66_rows_and_the_pending_additions_once_each() {
    let t = routines::ROUTINES;
    assert_eq!(t.len(), 66 + PENDING_TSV_ROWS.len());
    let mut a: Vec<u32> = t.iter().map(|r| r.addr).collect();
    a.sort();
    a.dedup();
    assert_eq!(a.len(), 66 + PENDING_TSV_ROWS.len());
    assert!(t.iter().all(|r| rom::in_rom(r.addr)));
    assert!(routines::find(rom::RESUME).is_none());
    assert!(routines::find(rom::ENTRY_RESET).is_none());
    assert!(routines::find(rom::ENTRY_BOOT).is_none());
    let unmodelled = t
        .iter()
        .filter(|r| r.op == routines::Op::Unmodelled)
        .count();
    assert_eq!(unmodelled, 0);
}

/// Entries identified in emu-xy and proposed for `bf70x_rom.tsv` but not yet rows of it
/// (`tsv_line` 0). When a row is added there, [`table_matches_bf70x_rom_tsv`] fails
/// until the entry gets its line number and leaves this list.
const PENDING_TSV_ROWS: &[(u32, &str)] = &[
    (0x0402_16d8, "rom_i64_to_f32"),
    (0x0402_051c, "rom_fr32_to_f32"),
    (0x0402_1bdc, "rom_fr16_to_f32"),
    (0x0401_7550, "rom_f32_to_i64_scaled"),
    (0x0401_a39c, "rom_u64_mul_high"),
    (0x0401_d8e4, "rom_tan_fr32"),
];

/// Rows whose name in `bf70x_rom.tsv` a unit showed to be wrong, with that name. When the row is
/// corrected there, [`table_matches_bf70x_rom_tsv`] fails until it leaves this list.
const MISNAMED_TSV_ROWS: &[(u32, &str)] = &[(0x0401_a76c, "rom_powf")];

/// The table agrees with `bf70x_rom.tsv` (path in `OPXY_ROM_TSV`): every row's address, name
/// and line number; the only other entries are the pending additions, which are not rows.
#[test]
fn table_matches_bf70x_rom_tsv() {
    let Some(p) = std::env::var_os("OPXY_ROM_TSV") else {
        eprintln!("SKIPPED: OPXY_ROM_TSV is not set");
        return;
    };
    let text = std::fs::read_to_string(p).expect("readable tsv");
    let mut n = 0;
    for (i, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut f = line.split('\t');
        let addr = u32::from_str_radix(f.next().unwrap(), 16).unwrap();
        let name = f.next().unwrap();
        let r = routines::find(addr).unwrap_or_else(|| panic!("{addr:08x} missing"));
        match MISNAMED_TSV_ROWS.iter().find(|&&(a, _)| a == addr) {
            Some(&(_, old)) => assert_eq!(name, old, "{} is corrected in the table", r.name),
            None => assert_eq!(r.name, name),
        }
        assert_eq!(usize::from(r.tsv_line), i + 1, "{name}");
        assert!(
            !PENDING_TSV_ROWS.iter().any(|&(a, _)| a == addr),
            "{name} is a row now: give it its line and drop it from PENDING_TSV_ROWS"
        );
        n += 1;
    }
    for &(addr, name) in PENDING_TSV_ROWS {
        let r = routines::find(addr).unwrap_or_else(|| panic!("{addr:08x} missing"));
        assert_eq!((r.name, r.tsv_line), (name, 0));
    }
    let pending = routines::ROUTINES
        .iter()
        .filter(|r| r.tsv_line == 0)
        .count();
    assert_eq!(pending, PENDING_TSV_ROWS.len());
    assert_eq!(n + pending, routines::ROUTINES.len());
}

// ---- integer support -----------------------------------------------------------------------

#[test]
fn integer_division_and_edges() {
    let mut b = bus();
    assert_eq!(
        call(&mut b, 0x0402_058c, &[(-7i32) as u32, 2]).r[0],
        (-3i32) as u32
    );
    assert_eq!(
        call(&mut b, 0x0402_058c, &[0x8000_0000, u32::MAX]).r[0],
        0x8000_0000
    );
    assert_eq!(
        call(&mut b, 0x0402_0610, &[0xffff_ffff, 0xea60_0000]).r[0],
        1
    );
    assert_eq!(
        call(&mut b, 0x0402_279c, &[(-7i32) as u32, 3]).r[0],
        (-1i32) as u32
    );
    assert_eq!(call(&mut b, 0x0402_279c, &[0x8000_0000, u32::MAX]).r[0], 0);
    assert_eq!(call(&mut b, 0x0402_287c, &[17, 5]).r[0], 2);
    let r = call(&mut b, 0x0402_0a70, &[(-7i32) as u32, 2]);
    assert_eq!((r.r[0], r.r[1]), ((-3i32) as u32, (-1i32) as u32));
    let r = call(&mut b, 0x0402_0b84, &[1234, 10]);
    assert_eq!((r.r[0], r.r[1]), (123, 4));
    // i64_div(-1000000007, 400) with remainder in R3:R2
    let a = (-1_000_000_007i64) as u64;
    let r = call(&mut b, 0x0402_0b22, &[a as u32, (a >> 32) as u32, 400, 0]);
    let q = u64::from(r.r[1]) << 32 | u64::from(r.r[0]);
    let rm = u64::from(r.r[3]) << 32 | u64::from(r.r[2]);
    assert_eq!((q as i64, rm as i64), (-2_500_000, -7));
}

/// The square root the OP-1 Field OS makes of the ROM's 64-bit product and seeds: three Newton
/// steps `y = y (3 - x y^2) / 2` to `1 / sqrt(x)`, x in U0.64 and y in U2.62, then `x y`.
#[test]
fn a_square_root_by_the_high_product_and_the_seeds() {
    let mut b = bus();
    let mut mul = |x: u64, y: u64| {
        let args = [x as u32, (x >> 32) as u32, y as u32, (y >> 32) as u32];
        let r = call(&mut b, 0x0401_a39c, &args).r;
        u64::from(r[1]) << 32 | u64::from(r[0])
    };
    assert_eq!(mul(u64::MAX, u64::MAX), u64::MAX - 1);
    assert_eq!(mul(1 << 63, 6), 3);
    let (_, seeds) = rom::data::op1f_tables()
        .into_iter()
        .find(|&(a, _)| a == rom::data::RSQRT_SEED)
        .unwrap();
    for i in 0x40..=0xffu64 {
        for low in [0, 0x5a_5a5a_5a5a_5a5a, 0xff_ffff_ffff_ffff] {
            let x = i << 56 | low;
            let mut y = u64::from(seeds[i as usize]) << 56;
            for _ in 0..3 {
                let yy = mul(y, y);
                let t = mul(yy, x);
                y = mul((3 << 60) - t, y) << 3;
            }
            let root = mul(y, x) as f64 / 2f64.powi(62);
            let want = (x as f64 / 2f64.powi(64)).sqrt();
            assert!(
                (root - want).abs() < 2f64.powi(-44),
                "{x:#x}: {root} {want}"
            );
        }
    }
}

/// A divisor of 0 gives what the ROM's division leaves (measured on a unit; the values here are
/// some of `tests/unit_results.tsv`'s, which `tests/unit_results.rs` compares in full).
#[test]
fn a_divisor_of_zero_gives_the_units_results() {
    let mut b = bus();
    let mut c = |addr, args: &[u32]| {
        let r = call(&mut b, addr, args).r;
        [r[0], r[1], r[2], r[3]]
    };
    assert_eq!(c(0x0402_0610, &[100, 0])[0], 0xd);
    assert_eq!(c(0x0402_287c, &[7, 0])[0], 1);
    assert_eq!(c(0x0402_0b84, &[0x23, 0])[..2], [0xe, 1]);
    assert_eq!(c(0x0402_058c, &[100, 0])[0], 0x4d);
    assert_eq!(c(0x0402_058c, &[0x8000_0000, 0])[0], 0xc000_0001);
    assert_eq!(c(0x0402_279c, &[(-7i32) as u32, 0])[0], u32::MAX);
    assert_eq!(
        c(0x0402_0a70, &[(-7i32) as u32, 0])[..2],
        [-4i32 as u32, u32::MAX]
    );
    assert_eq!(c(0x0402_0a70, &[0, 0])[..2], [0x8000_0000, 0]);
    assert_eq!(c(0x0402_0c02, &[5, 7, 0, 0]), [u32::MAX, 7, 1, 0]);
    assert_eq!(c(0x0402_0b22, &[5, 0, 0, 0]), [1, 0, 1, 0]);
    let minus = u32::MAX;
    assert_eq!(c(0x0402_0b22, &[-5i32 as u32, minus, 0, 0]), [minus; 4]);
}

/// `rom_u64_div`: the quotient in R1:R0 and the remainder in R3:R2, both unsigned; without
/// `i64_div_remainder` R3:R2 stay as the caller left them, for `rom_i64_div` too.
#[test]
fn unsigned_64_bit_division_returns_the_remainder() {
    let mut b = bus();
    let words = |x: u64, y: u64| [x as u32, (x >> 32) as u32, y as u32, (y >> 32) as u32];
    for (x, y, q, rm) in [
        (1u64 << 32, 1000u64, 0x0041_8937u64, 296u64),
        // A remainder over 32 bits.
        (
            0x0000_0012_3456_789a,
            0x0000_0010_0000_0000,
            1,
            0x0000_0002_3456_789a,
        ),
        // The top bit set, in the dividend and in the divisor: not signed.
        (u64::MAX, 10, 0x1999_9999_9999_9999, 5),
        (5, 0x8000_0000_0000_0000, 0, 5),
        (u64::MAX, 0x8000_0000_0000_0000, 1, 0x7fff_ffff_ffff_ffff),
    ] {
        let r = call(&mut b, 0x0402_0c02, &words(x, y));
        assert_eq!(r.r[..4], words(q, rm), "{x:#x} / {y:#x}");
        let off = RomModel::new().with_i64_div_remainder(false);
        let r = call_on(off, &mut b, 0x0402_0c02, &words(x, y));
        assert_eq!(
            r.r[..4],
            words(q, y),
            "{x:#x} / {y:#x} without the remainder"
        );
    }
    let off = RomModel::new().with_i64_div_remainder(false);
    let r = call_on(off, &mut b, 0x0402_0b22, &words(1007, 400));
    assert_eq!(r.r[..4], words(2, 400), "rom_i64_div without the remainder");
    // The reference's quotient for a divisor of 0 is 0.
    for addr in [0x0402_0b22, 0x0402_0c02] {
        let off = RomModel::new().with_i64_div_remainder(false);
        let r = call_on(off, &mut b, addr, &words(0x7_0000_0005, 0));
        assert_eq!(r.r[..4], [0; 4], "{addr:08x} by 0 without the remainder");
    }
}

#[test]
fn sixty_four_bit_shifts_and_multiply() {
    let mut b = bus();
    let sh = |b: &mut SystemBus, addr, v: u64, n: i32| {
        let r = call(b, addr, &[v as u32, (v >> 32) as u32, n as u32]);
        u64::from(r.r[1]) << 32 | u64::from(r.r[0])
    };
    // 0x04022340: signed count, logical right for negative, 0 at |n| >= 64.
    assert_eq!(sh(&mut b, 0x0402_2340, 1, 40), 1 << 40);
    assert_eq!(sh(&mut b, 0x0402_2340, u64::MAX, -56), 0xff);
    assert_eq!(sh(&mut b, 0x0402_2340, 1, 64), 0);
    assert_eq!(sh(&mut b, 0x0402_2340, u64::MAX, -64), 0);
    assert_eq!(sh(&mut b, 0x0402_2340, 3, 63), 1 << 63);
    // 0x040204ec: arithmetic right for negative counts.
    assert_eq!(
        sh(&mut b, 0x0402_04ec, 0x8000_0000_0000_0000, -4),
        0xf800_0000_0000_0000
    );
    assert_eq!(
        sh(&mut b, 0x0402_04ec, 0x8000_0000_0000_0000, -100),
        u64::MAX
    );
    assert_eq!(sh(&mut b, 0x0402_04ec, 1, 64), 0);
    let x = 0x1234_5678_9abc_def0u64;
    let y = 0x0fed_cba9_8765_4321u64;
    let r = call(
        &mut b,
        0x0402_24a2,
        &[x as u32, (x >> 32) as u32, y as u32, (y >> 32) as u32],
    );
    assert_eq!(
        u64::from(r.r[1]) << 32 | u64::from(r.r[0]),
        x.wrapping_mul(y)
    );
}

/// The reciprocal makes ccblkfn's divide-by-invariant sequence exact.
#[test]
fn u32_recip_divides_exactly() {
    let mut g = SplitMix64(7);
    let quot = |n: u32, d: u32| {
        let (m, l) = routines::u32_recip(d);
        let t = ((u64::from(m) * u64::from(n)) >> 32) as u32;
        (((n - t) >> l.min(1)) + t) >> l.saturating_sub(1)
    };
    for d in [
        1u32,
        2,
        3,
        7,
        10,
        25_000_000,
        0x8000_0000,
        0x8000_0001,
        u32::MAX,
    ] {
        for n in [0u32, 1, d.wrapping_sub(1), d, u32::MAX, u32::MAX - 1] {
            assert_eq!(quot(n, d), n / d, "{n} / {d}");
        }
    }
    for _ in 0..200_000 {
        let d = g.next_u32().max(1) >> g.below(32);
        let d = d.max(1);
        let n = g.next_u32();
        assert_eq!(quot(n, d), n / d, "{n} / {d}");
    }
    assert_eq!(routines::u32_recip(0), (2, u32::MAX), "measured");
    let r = call(&mut bus(), 0x0402_0920, &[25_000_000]);
    assert_eq!((r.r[0], r.r[1]), routines::u32_recip(25_000_000));
}

// ---- software float ------------------------------------------------------------------------

#[test]
fn float_arithmetic_edge_cases() {
    let mut b = bus();
    let op = |b: &mut SystemBus, addr, x: u32, y: u32| call(b, addr, &[x, y]).r[0];
    let (mul, div, add, sub) = (0x0402_1ac0, 0x0402_19e4, 0x0402_18e2, 0x0402_18e0);
    assert_eq!(op(&mut b, add, fb(1.0), fb(2.0)), 0x4040_0000);
    assert_eq!(op(&mut b, add, fb(0.1), fb(0.2)), 0x3e99_999a); // RNE of 0.30000001192...
    assert_eq!(op(&mut b, add, 0x8000_0000, 0x8000_0000), 0x8000_0000); // -0 + -0
    assert_eq!(op(&mut b, add, fb(1.0), fb(-1.0)), 0); // +0 in round-to-nearest
    assert_eq!(op(&mut b, sub, fb(1.0), fb(0.5)), fb(0.5));
    assert_eq!(op(&mut b, sub, 0x7f80_0000, 0x7f80_0000), INVALID);
    assert_eq!(op(&mut b, mul, 0, fb(-1.0)), 0x8000_0000);
    assert_eq!(op(&mut b, mul, 1, fb(0.5)), 0, "2^-150 ties to even: 0");
    assert_eq!(
        op(&mut b, mul, 3, fb(0.5)),
        2,
        "1.5 * 2^-149 ties to even: 2 * 2^-149"
    );
    assert_eq!(op(&mut b, mul, 0x7f7f_ffff, fb(2.0)), 0x7f80_0000);
    assert_eq!(op(&mut b, mul, 0x7f80_0000, 0), INVALID);
    assert_eq!(op(&mut b, div, fb(1.0), 0), 0x7f80_0000);
    assert_eq!(op(&mut b, div, fb(-1.0), 0), 0xff80_0000);
    assert_eq!(op(&mut b, div, 0, 0), INVALID);
    assert_eq!(op(&mut b, div, fb(1.0), fb(3.0)), 0x3eaa_aaab);
    // NaN operands and subnormal divisions, as a unit's ROM (all its values: unit_results.rs).
    assert_eq!(op(&mut b, div, 0xffc1_2345, fb(1.0)), INVALID);
    assert_eq!(op(&mut b, add, fb(1.0), 0xffc1_2345), 0xffc1_2345);
    assert_eq!(op(&mut b, sub, fb(1.0), 0xffc1_2345), 0x7fc1_2345);
    assert_eq!(op(&mut b, mul, 0x7f80_0001, fb(-1.0)), 0xff80_0001);
    assert_eq!(op(&mut b, mul, 0x7fc0_0000, 0x7fc0_0000), INVALID);
    assert_eq!(op(&mut b, div, fb(1.0), fb(f32::MAX)), 0, "2^-128: to zero");
    assert_eq!(
        op(&mut b, div, fb(1.0), 1),
        0x7eff_fffe,
        "1 / 1.0000001p-127"
    );
}

#[test]
fn conversions() {
    let mut b = bus();
    let c = |b: &mut SystemBus, addr, x: u32| call(b, addr, &[x]).r[0];
    let (i2f, u2f, f2i, f2u, f2fr) = (
        0x0402_1854,
        0x0402_18a0,
        0x0402_0fd8,
        0x0402_101c,
        0x0402_12cc,
    );
    assert_eq!(c(&mut b, i2f, 16_777_217), fb(16_777_216.0), "tie to even");
    assert_eq!(c(&mut b, i2f, 16_777_219), fb(16_777_220.0));
    assert_eq!(c(&mut b, i2f, (-3i32) as u32), fb(-3.0));
    assert_eq!(c(&mut b, i2f, 0x8000_0000), 0xcf00_0000);
    assert_eq!(c(&mut b, u2f, u32::MAX), 0x4f80_0000);
    assert_eq!(c(&mut b, f2i, fb(-1.9)), (-1i32) as u32);
    assert_eq!(c(&mut b, f2i, fb(2.5e9)), i32::MAX as u32);
    assert_eq!(c(&mut b, f2i, fb(-2.5e9)), i32::MIN as u32);
    assert_eq!(c(&mut b, f2i, 0x7fc0_0000), i32::MAX as u32);
    assert_eq!(c(&mut b, f2i, 0xffc1_2345), i32::MIN as u32);
    assert_eq!(c(&mut b, f2u, fb(-1.0)), 1, "the magnitude");
    assert_eq!(c(&mut b, f2u, fb(3.99)), 3);
    assert_eq!(c(&mut b, f2u, fb(4_294_967_040.0)), 4_294_967_040);
    assert_eq!(c(&mut b, f2u, fb(4_294_967_296.0)), 0, "modulo 2^32");
    assert_eq!(c(&mut b, f2u, fb(1e10)), 1_410_065_408);
    // From 2^55 on the shift count wraps to a right shift.
    assert_eq!(c(&mut b, f2u, fb(1e15)), 0xa400_0000);
    assert_eq!(c(&mut b, f2u, fb(1e20)), 5);
    assert_eq!(c(&mut b, f2u, 0x7f80_0000), u32::MAX);
    assert_eq!(c(&mut b, f2u, 0xff80_0000), 0);
    assert_eq!(c(&mut b, f2u, 0x7fc0_0000), 0);
    assert_eq!(c(&mut b, f2fr, fb(0.5)), 0x4000_0000);
    assert_eq!(c(&mut b, f2fr, fb(-0.5)), 0xc000_0000);
    assert_eq!(c(&mut b, f2fr, fb(1.0)), 0x7fff_ffff);
    assert_eq!(c(&mut b, f2fr, fb(-1.0)), 0x8000_0000);
    assert_eq!(c(&mut b, f2fr, fb(-7.0)), 0x8000_0000);
    assert_eq!(c(&mut b, f2fr, 1), 0, "2^-149 truncates to 0");
    assert_eq!(
        c(&mut b, f2fr, fb(-3.0e-10)),
        0,
        "-0.64 truncates toward zero"
    );
}

/// `0x04021310`, float to Q15 (`rom_f32_to_fr16`). Its one
/// site (0x8c098756, the settings page's encoder handler at 0x8c0986fc) passes an encoder
/// event's fract32 (the step in its high half) as `i32_to_f32(v) / 2^31` and adds the result's
/// low half to a ctl_knob value (0x8c089cae), as the page's other knobs add `v >> 16` directly
/// (0x8c08d5ca): so the routine must give back the step, `x * 2^15`.
#[test]
fn f32_to_fr16_returns_the_knob_step() {
    let mut b = bus();
    let fr16 = 0x0402_1310;
    let c = |b: &mut SystemBus, x: u32| call(b, fr16, &[x]).r[0];
    for step in [-1000i32, -5, -1, 0, 1, 2, 7, 1000, 32767, -32768] {
        let ev = call(&mut b, 0x0402_1854, &[(step << 16) as u32]).r[0];
        let x = call(&mut b, 0x0402_19e4, &[ev, 0x4f00_0000]).r[0];
        let r = c(&mut b, x);
        assert_eq!(r as u16 as i16, step as i16, "step {step}");
        assert_eq!(r, step as u32, "sign-extended");
    }
    assert_eq!(c(&mut b, fb(0.5)), 0x4000);
    assert_eq!(c(&mut b, fb(-0.5)), 0xffff_c000);
    assert_eq!(c(&mut b, fb(1.0)), 0x7fff, "saturates");
    assert_eq!(c(&mut b, fb(-1.0)), 0xffff_8000);
    assert_eq!(c(&mut b, fb(-7.0)), 0xffff_8000);
    assert_eq!(c(&mut b, fb(1e30)), 0x7fff);
    assert_eq!(c(&mut b, 0x7fc0_0000), 0x7fff);
    assert_eq!(c(&mut b, 0xffc0_0000), 0xffff_8000);
    assert_eq!(c(&mut b, fb(-3.0e-6)), 0, "-0.098 truncates toward zero");
    assert_eq!(c(&mut b, fb(0.999)), 32735, "32735.2 truncates");
}

#[test]
fn compares_answer_in_cc_only() {
    let mut b = bus();
    let cc = |b: &mut SystemBus, addr, x: f32, y: f32, astat: u32| {
        let mut regs = Regs::reset(addr);
        regs.r[0] = fb(x);
        regs.r[1] = fb(y);
        regs.r[2] = 0x55;
        regs.astat = astat;
        regs.rets = 0x11a0_0040;
        assert_eq!(
            RomModel::new().service_regs(&mut regs, b),
            Outcome::Continue
        );
        assert_eq!((regs.r[0], regs.r[1], regs.r[2]), (fb(x), fb(y), 0x55));
        assert_eq!(regs.astat & !ASTAT_CC, astat & !ASTAT_CC);
        regs.astat & ASTAT_CC != 0
    };
    let (lt, ge) = (0x0402_17fc, 0x0402_17d0);
    assert!(cc(&mut b, lt, 1.0, 2.0, 0));
    assert!(!cc(&mut b, lt, 1e6, 1e6, ASTAT_CC));
    assert!(!cc(&mut b, lt, f32::NAN, 1.0, ASTAT_CC));
    assert!(cc(&mut b, ge, 1e7, 1e7, 0x1003));
    assert!(!cc(&mut b, ge, -0.0f32.min(1.0) - 1.0, 0.0, ASTAT_CC));
    assert!(cc(&mut b, ge, -0.0, 0.0, 0));
    assert!(!cc(&mut b, ge, f32::NAN, f32::NAN, ASTAT_CC));
}

// ---- libm ----------------------------------------------------------------------------------

/// Distance in units in the last place between two finite binary32 values (or 0 for two NaNs).
fn ulps(a: u32, b: u32) -> u32 {
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    if x.is_nan() && y.is_nan() {
        return 0;
    }
    if x.is_nan() || y.is_nan() {
        return u32::MAX;
    }
    let ord = |v: u32| -> i64 {
        if v & 0x8000_0000 != 0 {
            -i64::from(v & 0x7fff_ffff)
        } else {
            i64::from(v)
        }
    };
    (ord(a) - ord(b)).unsigned_abs().min(u64::from(u32::MAX)) as u32
}

/// Compare a model function with a binary64 host reference over `xs`, at most 1 ulp; returns
/// how many were bit-identical to the correctly rounded reference.
fn within_one_ulp(
    name: &str,
    xs: &[f32],
    model: impl Fn(u32) -> u32,
    reference: impl Fn(f64) -> f64,
) -> usize {
    let mut exact = 0;
    for &x in xs {
        let got = model(x.to_bits());
        let want = float::bits(reference(f64::from(x)) as f32);
        let d = ulps(got, want);
        assert!(
            d <= 1,
            "{name}({x:e} = {:08x}): {got:08x} vs {want:08x}",
            x.to_bits()
        );
        exact += usize::from(d == 0);
    }
    exact
}

#[test]
fn the_ulp_check_catches_a_two_ulp_error() {
    // Negative control for the tolerance the libm tests use.
    let xs = [0.5f32, 1.0, 2.0, 10.0];
    let caught =
        std::panic::catch_unwind(|| within_one_ulp("bad", &xs, |b| float::sinf(b) + 2, f64::sin));
    assert!(caught.is_err());
}

fn sweep(seed: u64, n: usize, lo: f32, hi: f32) -> Vec<f32> {
    let mut g = SplitMix64(seed);
    (0..n)
        .map(|_| lo + (hi - lo) * (g.next_u32() as f32 / 4_294_967_296.0))
        .collect()
}

fn random_bits(seed: u64, n: usize, finite_only: bool) -> Vec<f32> {
    let mut g = SplitMix64(seed);
    let mut v = Vec::new();
    while v.len() < n {
        let x = f32::from_bits(g.next_u32());
        if !finite_only || x.is_finite() {
            v.push(x);
        }
    }
    v
}

#[test]
fn asinf_and_tanf_within_one_ulp() {
    let mut xa = sweep(11, 20_000, -1.0, 1.0);
    xa.extend(
        random_bits(12, 40_000, true)
            .into_iter()
            .filter(|x| x.abs() <= 1.0),
    );
    xa.extend([0.0, -0.0, 1.0, -1.0, 0.5, 1e-30, -1e-30, 0.999_999_94]);
    let ea = within_one_ulp("asinf", &xa, float::asinf, f64::asin);
    let mut xt = sweep(13, 20_000, -10.0, 10.0);
    xt.extend(sweep(14, 5_000, -1e6, 1e6));
    xt.extend(random_bits(15, 20_000, true));
    xt.extend([
        0.0,
        -0.0,
        1e-30,
        1.570_796_4,
        -1.570_796_4,
        355.0 / 2.0,
        1e10,
        f32::MAX,
    ]);
    let et = within_one_ulp("tanf", &xt, float::tanf, f64::tan);
    eprintln!(
        "asinf {ea}/{} tanf {et}/{} bit-identical",
        xa.len(),
        xt.len()
    );
    assert_eq!(float::asinf(0x8000_0000), 0x8000_0000);
    assert_eq!(float::tanf(0x8000_0000), 0x8000_0000);
    // Outside [-1, 1], NaN and the infinities: the domain error's NaN (C99 7.12.4.2, 7.12.4.7).
    for b in [
        1.0001f32.to_bits(),
        (-1.69f32).to_bits(),
        0x7fc0_0000,
        0x7f80_0000,
    ] {
        assert_eq!(float::asinf(b), CANONICAL_NAN, "asinf {b:08x}");
    }
    assert_eq!(float::tanf(0xff80_0000), CANONICAL_NAN);
    // Through the ROM entries.
    let mut b = bus();
    assert_eq!(
        call(&mut b, 0x0401_0d54, &[0.5f32.to_bits()]).r[0],
        float::asinf(0.5f32.to_bits())
    );
    assert_eq!(
        call(&mut b, 0x0401_dc0c, &[1.0f32.to_bits()]).r[0],
        float::tanf(1.0f32.to_bits())
    );
}

#[test]
fn sinf_cosf_within_one_ulp() {
    let mut xs = sweep(1, 20_000, -10.0, 10.0);
    xs.extend(sweep(2, 5_000, -1e6, 1e6));
    xs.extend(random_bits(3, 20_000, true));
    xs.extend([
        0.0,
        -0.0,
        1e-30,
        -1e-30,
        std::f32::consts::FRAC_PI_4,
        f32::from_bits(0x3f49_0fda),
        1.570_796_4,
        std::f32::consts::PI,
        1e10,
        f32::MAX,
        -f32::MAX,
        1.0,
        2.0f32.powi(100),
        22.0,
        355.0,
        103_993.0,
    ]);
    let es = within_one_ulp("sinf", &xs, float::sinf, f64::sin);
    let ec = within_one_ulp("cosf", &xs, float::cosf, f64::cos);
    eprintln!("sinf {es}/{n} cosf {ec}/{n} bit-identical", n = xs.len());
    assert_eq!(float::sinf(0x8000_0000), 0x8000_0000);
    assert_eq!(float::sinf(0x7f80_0000), CANONICAL_NAN);
    assert_eq!(float::cosf(0xff80_0000), CANONICAL_NAN);
}

#[test]
fn expf_log10f_within_one_ulp() {
    let xs = sweep(4, 30_000, -105.0, 89.0);
    let e = within_one_ulp("expf", &xs, float::expf, f64::exp);
    let mut ps: Vec<f32> = random_bits(5, 30_000, true)
        .into_iter()
        .map(f32::abs)
        .collect();
    ps.retain(|x| *x > 0.0);
    let l = within_one_ulp("log10f", &ps, float::log10f, f64::log10);
    eprintln!(
        "expf {e}/{} log10f {l}/{} bit-identical",
        xs.len(),
        ps.len()
    );
    assert_eq!(float::expf(fb(0.0)), fb(1.0));
    assert_eq!(float::expf(fb(89.0)), 0x7f80_0000);
    assert_eq!(float::expf(fb(-104.0)), 0);
    assert_eq!(float::expf(0xff80_0000), 0);
    for k in 0..=10 {
        assert_eq!(
            float::log10f(fb(10f32.powi(k))),
            fb(k as f32),
            "log10(1e{k})"
        );
    }
    assert_eq!(float::log10f(0), 0xff80_0000);
    assert_eq!(float::log10f(fb(-1.0)), CANONICAL_NAN);
}

/// `0x0401a76c`, named `rom_powf` until a unit was asked, is the natural logarithm of R0.
#[test]
fn logf_within_one_ulp_and_ignores_r1() {
    let mut xs: Vec<f32> = random_bits(6, 30_000, true)
        .into_iter()
        .map(f32::abs)
        .collect();
    xs.retain(|x| *x > 0.0);
    xs.extend(sweep(16, 20_000, 0.5, 2.0));
    let e = within_one_ulp("logf", &xs, float::logf, f64::ln);
    eprintln!("logf {e}/{} bit-identical", xs.len());
    let mut b = bus();
    // Measured on a unit, the second with R1 = 10.0.
    for (x, r1, ln) in [
        (fb(2.0), 0, 0x3f31_7218),
        (fb(2.0), fb(10.0), 0x3f31_7218),
        (fb(10.0), 0, 0x4013_5d8e),
        (0x3f87_9c7d, fb(-3.0), 0x3d6c_982e),
        (fb(1.0), 0, 0),
    ] {
        let r = call(&mut b, 0x0401_a76c, &[x, r1]);
        assert!(ulps(r.r[0], ln) <= 2, "ln {x:08x}: {:08x}", r.r[0]);
        assert_eq!(r.r[1], r1, "R1 is no result");
    }
    // Outside the domain: C99 F.9.3.7, assumed.
    assert_eq!(float::logf(0), 0xff80_0000);
    assert_eq!(float::logf(0x8000_0000), 0xff80_0000);
    assert_eq!(float::logf(fb(-1.0)), CANONICAL_NAN);
    assert_eq!(float::logf(0x7fc0_0001), CANONICAL_NAN);
    assert_eq!(float::logf(0x7f80_0000), 0x7f80_0000);
}

/// `rom_atanf` (`0x04011830`, the row first named `rom_ceilf`). observed: every call
/// site takes the angle of a slope: `prism_screen_update` (0x8d5256ec, 0x8d525752) feeds it
/// Q10 slopes from `rom_i64_div` and refracts with asin(n sin(t - A)) + A then `tanf`;
/// `prism_screen_setup` (0x8d52211a, 0x8d5221a6) stores it in Q10. Modelled as ceil it gave
/// whole-number "angles", and the prism page's line clip asserted (`y > 0xdb`, 0x8d523510).
#[test]
fn atanf_at_0x04011830_within_one_ulp_and_special_cases() {
    let mut b = bus();
    let mut a = |x: u32| call(&mut b, 0x0401_1830, &[x]).r[0];
    let mut exact = 0;
    let xs = random_bits(16, 20_000, true);
    for x in &xs {
        let got = a(fb(*x));
        let want = float::bits(f64::from(*x).atan() as f32);
        let d = ulps(got, want);
        assert!(d <= 1, "atanf({x:e}): {got:08x} vs {want:08x}");
        exact += usize::from(d == 0);
    }
    eprintln!("atanf {exact}/{} bit-identical", xs.len());
    assert_eq!(a(fb(1.0)), fb(std::f32::consts::FRAC_PI_4));
    assert_eq!(a(fb(-1.0)), fb(-std::f32::consts::FRAC_PI_4));
    assert_eq!(a(0), 0);
    assert_eq!(a(0x8000_0000), 0x8000_0000);
    assert_eq!(a(fb(f32::INFINITY)), fb(std::f32::consts::FRAC_PI_2));
    assert_eq!(a(fb(f32::NEG_INFINITY)), fb(-std::f32::consts::FRAC_PI_2));
    assert_eq!(a(0x7fc0_0001), CANONICAL_NAN);
    // A tiny argument is its own arctangent.
    assert_eq!(a(fb(1e-30)), fb(1e-30));
}

#[test]
fn atan2f_within_one_ulp_and_special_cases() {
    let ys = random_bits(7, 20_000, true);
    let xs = random_bits(8, 20_000, true);
    let mut exact = 0;
    for (y, x) in ys.iter().zip(&xs) {
        let got = float::atan2f(fb(*y), fb(*x));
        let want = float::bits(f64::from(*y).atan2(f64::from(*x)) as f32);
        let d = ulps(got, want);
        assert!(d <= 1, "atan2f({y:e}, {x:e}): {got:08x} vs {want:08x}");
        exact += usize::from(d == 0);
    }
    eprintln!("atan2f {exact}/{} bit-identical", ys.len());
    let a = |y: f32, x: f32| float::atan2f(fb(y), fb(x));
    let pi = fb(std::f32::consts::PI);
    assert_eq!(a(0.0, 0.0), 0);
    assert_eq!(a(-0.0, 0.0), 0x8000_0000);
    assert_eq!(a(0.0, -0.0), pi);
    assert_eq!(a(-0.0, -1.0), pi | 0x8000_0000);
    assert_eq!(a(1.0, 0.0), fb(std::f32::consts::FRAC_PI_2));
    assert_eq!(a(-1.0, -0.0), fb(-std::f32::consts::FRAC_PI_2));
    assert_eq!(
        a(f32::INFINITY, f32::INFINITY),
        fb(std::f32::consts::FRAC_PI_4)
    );
    assert_eq!(
        a(f32::INFINITY, f32::NEG_INFINITY),
        fb(3.0 * std::f32::consts::FRAC_PI_4)
    );
    assert_eq!(a(1.0, f32::NEG_INFINITY), pi);
    assert_eq!(a(-1.0, f32::INFINITY), 0x8000_0000);
    assert_eq!(a(f32::NAN, 1.0), CANONICAL_NAN);
}

#[test]
fn exact_functions() {
    // fmodf against the host's (exact on any correct libm): bit-identical.
    let xs = random_bits(9, 50_000, false);
    let ys = random_bits(10, 50_000, false);
    for (x, y) in xs.iter().zip(&ys) {
        let got = float::fmodf(fb(*x), fb(*y));
        let want = float::bits(x % y);
        assert_eq!(got, want, "fmodf({x:e}, {y:e})");
    }
    for (x, y) in [
        (5.5f32, 2.0f32),
        (-5.5, 2.0),
        (1e30, 3.0),
        (6.283_185_5, 6.283_185_5),
        (1.0, f32::INFINITY),
    ] {
        assert_eq!(
            float::fmodf(fb(x), fb(y)),
            float::bits(x % y),
            "fmodf({x}, {y})"
        );
    }
    // frexpf: x == m * 2^e exactly, 0.5 <= |m| < 1.
    for x in random_bits(11, 50_000, true) {
        let (m, e) = float::frexpf(fb(x));
        let m = f32::from_bits(m);
        if x == 0.0 {
            assert_eq!((m.to_bits(), e), (x.to_bits(), 0));
            continue;
        }
        assert!((0.5..1.0).contains(&m.abs()), "frexpf({x:e}) m = {m}");
        assert_eq!(f64::from(m) * 2f64.powi(e), f64::from(x), "frexpf({x:e})");
    }
    let mut b = bus();
    let r = call(&mut b, 0x0401_7868, &[fb(48.0), 0x1180_0010]);
    assert_eq!(r.r[0], fb(0.75));
    assert_eq!(b.read(0x1180_0010, Width::B4).unwrap(), 6);
    // floor, sqrt.
    let c = |b: &mut SystemBus, a, x: f32| f32::from_bits(call(b, a, &[fb(x)]).r[0]);
    assert_eq!(c(&mut b, 0x0401_75a4, -1.5), -2.0);
    assert_eq!(c(&mut b, 0x0401_75a4, -0.0).to_bits(), 0, "measured");
    assert_eq!(c(&mut b, 0x0401_d7e0, 2.0), std::f32::consts::SQRT_2);
    assert_eq!(c(&mut b, 0x0401_d7e0, -0.0).to_bits(), 0x8000_0000);
    assert_eq!(call(&mut b, 0x0401_d7e0, &[fb(-1.0)]).r[0], CANONICAL_NAN);
}

/// `rom_modff` (`0x0401adec`, proposed row): `x` in R0, `iptr` in R1; the integer part (sign of
/// `x`) is stored at `[R1]`, the fraction (sign of `x`) returned in R0 (C99 7.12.6.12, F.9.3.12).
#[test]
fn modff_splits_exactly() {
    let nan = CANONICAL_NAN;
    let inf = f32::INFINITY;
    // (x bits, fraction bits, integer-part bits)
    let cases: &[(u32, u32, u32)] = &[
        (fb(3.75), fb(0.75), fb(3.0)),
        (fb(-3.75), fb(-0.75), fb(-3.0)),
        (fb(5.0), fb(0.0), fb(5.0)),
        (fb(-5.0), fb(-0.0), fb(-5.0)),
        (fb(0.25), fb(0.25), fb(0.0)),
        (fb(-0.25), fb(-0.25), fb(-0.0)),
        (fb(0.0), fb(0.0), fb(0.0)),
        (fb(-0.0), fb(-0.0), fb(-0.0)),
        (fb(inf), fb(0.0), fb(inf)),
        (fb(-inf), fb(-0.0), fb(-inf)),
        (0x7fc0_0001, nan, nan),
        (0xffa0_0000, nan, nan),
        // Largest non-integral float: 2^23 - 0.5.
        (fb(8_388_607.5), fb(0.5), fb(8_388_607.0)),
        (fb(-8_388_607.5), fb(-0.5), fb(-8_388_607.0)),
        (fb(16_777_216.0), fb(0.0), fb(16_777_216.0)),
        (fb(-3.0e38), fb(-0.0), fb(-3.0e38)),
        (fb(f32::MAX), fb(0.0), fb(f32::MAX)),
        // Smallest subnormal and 1 - ulp.
        (1, 1, fb(0.0)),
        (0x8000_0001, 0x8000_0001, fb(-0.0)),
        (fb(0.999_999_94), fb(0.999_999_94), fb(0.0)),
    ];
    let mut b = bus();
    for &(x, frac, ip) in cases {
        assert_eq!(float::modff(x), (frac, ip), "modff({x:08x})");
        b.write(0x1180_0010, Width::B4, 0xdead_beef).unwrap();
        let r = call(&mut b, 0x0401_adec, &[x, 0x1180_0010]);
        assert_eq!(r.r[0], frac, "R0 for {x:08x}");
        assert_eq!(
            b.read(0x1180_0010, Width::B4).unwrap(),
            u64::from(ip),
            "[R1] for {x:08x}"
        );
    }
    // The OS's REDUCE step (16 * y, then the integer part): the fraction is exact.
    let (frac, ip) = float::modff(fb(20.8));
    assert_eq!(ip, fb(20.0));
    assert_eq!(frac, fb(20.8f32 - 20.0));
    // Exact split on random bits: ip integral (or not finite), |frac| < 1, ip + frac == x, both
    // with the sign of x.
    for x in random_bits(12, 50_000, false) {
        let (frac, ip) = float::modff(fb(x));
        let (frac, ip) = (f32::from_bits(frac), f32::from_bits(ip));
        if x.is_nan() {
            assert!(frac.is_nan() && ip.is_nan());
            continue;
        }
        assert_eq!(ip, x.trunc(), "modff({x:e}) ip");
        assert!(frac.abs() < 1.0, "modff({x:e}) frac = {frac}");
        assert_eq!(frac.is_sign_negative(), x.is_sign_negative(), "{x:e}");
        assert_eq!(ip.is_sign_negative(), x.is_sign_negative(), "{x:e}");
        if x.is_finite() {
            assert_eq!(
                f64::from(ip) + f64::from(frac),
                f64::from(x),
                "modff({x:e})"
            );
        }
    }
}

// ---- libc ----------------------------------------------------------------------------------

fn put(b: &mut SystemBus, a: u32, s: &[u8]) {
    b.load(a, s).unwrap();
}

#[test]
fn memory_routines() {
    const A: u32 = 0x1180_0000;
    let mut b = bus();
    put(&mut b, A, b"0123456789abcdef");
    // memmove with overlap: shift right by one.
    let r = call(&mut b, 0x0402_0218, &[A + 1, A, 8]);
    assert_eq!(r.r[0], A + 1);
    assert_eq!(mem(&b, A, 10), b"0012345679");
    // both memcpy entries.
    put(&mut b, A + 0x40, b"hello");
    call(&mut b, 0x0402_01c4, &[A + 0x80, A + 0x40, 5]);
    call(&mut b, 0x0402_30c4, &[A + 0x88, A + 0x40, 3]);
    assert_eq!(mem(&b, A + 0x80, 11), b"hello\0\0\0hel");
    let r = call(&mut b, 0x0402_2ea8, &[A + 0x80, 0x1ab, 4]);
    assert_eq!(r.r[0], A + 0x80);
    assert_eq!(mem(&b, A + 0x80, 5), b"\xab\xab\xab\xabo");
    put(&mut b, A + 0x100, b"0123456789abcdefABCDEF");
    assert_eq!(
        call(&mut b, 0x0402_3048, &[A + 0x100, u32::from(b'c'), 22]).r[0],
        A + 0x10c
    );
    assert_eq!(
        call(&mut b, 0x0402_3048, &[A + 0x100, u32::from(b'z'), 22]).r[0],
        0
    );
    assert_eq!(
        call(
            &mut b,
            0x0402_3048,
            &[A + 0x100, 0x100 + u32::from(b'0'), 22]
        )
        .r[0],
        A + 0x100
    );
    put(&mut b, A + 0x200, b"abcX\x80");
    put(&mut b, A + 0x210, b"abcY\x01");
    assert_eq!(
        call(&mut b, 0x0402_3068, &[A + 0x200, A + 0x210, 5]).r[0],
        (-1i32) as u32
    );
    assert_eq!(
        call(&mut b, 0x0402_3068, &[A + 0x200, A + 0x210, 3]).r[0],
        0
    );
    put(&mut b, A + 0x214, b"\x7f");
    assert_eq!(
        call(&mut b, 0x0402_3068, &[A + 0x204, A + 0x214, 1]).r[0],
        1,
        "unsigned bytes"
    );
}

#[test]
fn string_routines() {
    const S: u32 = 0x1180_0400;
    let mut b = bus();
    put(&mut b, S, b"/usr/lib/file.txt\0");
    put(&mut b, S + 0x40, b"/usr/lib\0");
    put(&mut b, S + 0x60, b"/usr/libz\0");
    assert_eq!(call(&mut b, 0x0402_319c, &[S, u32::from(b'/')]).r[0], S);
    assert_eq!(
        call(&mut b, 0x0402_319c, &[S, u32::from(b'.')]).r[0],
        S + 13
    );
    assert_eq!(
        call(&mut b, 0x0402_319c, &[S, 0]).r[0],
        S + 17,
        "the terminator is found"
    );
    assert_eq!(call(&mut b, 0x0402_319c, &[S, u32::from(b'#')]).r[0], 0);
    assert_eq!(call(&mut b, 0x0402_3384, &[S, u32::from(b'/')]).r[0], S + 8);
    assert_eq!(
        call(&mut b, 0x0402_31b4, &[S + 0x40, S + 0x60]).r[0],
        (-(b'z' as i32)) as u32
    );
    assert_eq!(call(&mut b, 0x0402_31b4, &[S + 0x40, S + 0x40]).r[0], 0);
    assert_eq!(call(&mut b, 0x0402_32b4, &[S + 0x40, S + 0x60, 8]).r[0], 0);
    assert_eq!(
        call(&mut b, 0x0402_32b4, &[S + 0x40, S + 0x60, 9]).r[0],
        (-(b'z' as i32)) as u32
    );
    assert_eq!(call(&mut b, 0x0402_33c4, &[S, S + 0x40]).r[0], S);
    put(&mut b, S + 0x80, b"lib\0");
    assert_eq!(call(&mut b, 0x0402_33c4, &[S, S + 0x80]).r[0], S + 5);
    put(&mut b, S + 0x90, b"\0");
    assert_eq!(
        call(&mut b, 0x0402_33c4, &[S, S + 0x90]).r[0],
        S,
        "empty needle"
    );
    assert_eq!(call(&mut b, 0x0402_33c4, &[S + 0x80, S]).r[0], 0);
    // strcpy, strncpy (pads with zeros, no terminator when full), strcat.
    put(&mut b, S + 0x100, &[0x77; 16]);
    let r = call(&mut b, 0x0402_3238, &[S + 0x100, S + 0x80]);
    assert_eq!(r.r[0], S + 0x100);
    assert_eq!(mem(&b, S + 0x100, 5), b"lib\0\x77");
    put(&mut b, S + 0x100, &[0x77; 16]);
    call(&mut b, 0x0402_32e4, &[S + 0x100, S + 0x80, 6]);
    assert_eq!(mem(&b, S + 0x100, 7), b"lib\0\0\0\x77");
    put(&mut b, S + 0x100, &[0x77; 16]);
    call(&mut b, 0x0402_32e4, &[S + 0x100, S + 0x80, 2]);
    assert_eq!(mem(&b, S + 0x100, 3), b"li\x77");
    put(&mut b, S + 0x100, b"ab\0");
    let r = call(&mut b, 0x0402_3174, &[S + 0x100, S + 0x80]);
    assert_eq!(r.r[0], S + 0x100);
    assert_eq!(mem(&b, S + 0x100, 6), b"ablib\0");
}

/// `0x0402339c` is `strspn` and `0x04023248` `strcspn` (C99 7.21.5.6, 7.21.5.3; proposed names).
/// observed: the OS's `strtok_r`-shaped routine at 0x8fed33f0 calls `s += 0x0402339c(s,
/// delim)`, returns NULL when `*s == 0`, then `e = s + 0x04023248(s, delim)`, writes a NUL at
/// `e` if `*e` and saves `e + 1`; both sit in the ROM's alphabetical libc string block (strcpy
/// 0x04023238 < 0x04023248 < strncmp; strrchr 0x04023384 < 0x0402339c < strstr 0x040233c4).
#[test]
fn u64_to_f32_rounds_to_nearest_even() {
    let mut b = bus();
    let f = 0x0402_173c;
    let c = |b: &mut SystemBus, v: u64| call(b, f, &[v as u32, (v >> 32) as u32]).r[0];
    assert_eq!(c(&mut b, 0), 0);
    assert_eq!(c(&mut b, 1_000_000), 1e6f32.to_bits());
    assert_eq!(
        c(&mut b, 1 << 40),
        ((1u64 << 40) as f32).to_bits(),
        "R1 is the high word"
    );
    // 2^24 + 1 is a tie between 2^24 and 2^24 + 2: to even
    assert_eq!(c(&mut b, (1 << 24) + 1), 16_777_216f32.to_bits());
    assert_eq!(c(&mut b, (1 << 24) + 3), 16_777_220f32.to_bits());
    assert_eq!(
        c(&mut b, u64::MAX),
        18_446_744_073_709_551_616f32.to_bits(),
        "unsigned"
    );
}

/// `0x040216d8` (proposed name `rom_i64_to_f32`): R1:R0 signed. The values are the kind OS 1.2.5's
/// MIDI clock fit passes (small counts, negative differences of microseconds), then the edges.
#[test]
fn i64_to_f32_is_signed_and_rounds_to_nearest_even() {
    let mut b = bus();
    let f = 0x0402_16d8;
    let mut c = |v: i64| call(&mut b, f, &[v as u32, (v >> 32) as u32]).r[0];
    assert_eq!(c(0), 0, "+0");
    assert_eq!(c(24), 24f32.to_bits());
    assert_eq!(c(-20_000), (-20_000f32).to_bits(), "the high word's sign");
    assert_eq!(c(1 << 40), 0x5380_0000, "R1 is the high word");
    assert_eq!(c(-(1 << 40)), 0xd380_0000);
    // 2^24 + 1 is a tie between 2^24 and 2^24 + 2, 2^24 + 3 one between + 2 and + 4: to even
    for (v, want) in [((1 << 24) + 1, 0x4b80_0000), ((1 << 24) + 3, 0x4b80_0002)] {
        assert_eq!(c(v), want);
        assert_eq!(c(-v), want | 0x8000_0000, "the same magnitude");
    }
    assert_eq!(c(i64::MAX), 0x5f00_0000);
    assert_eq!(c(i64::MIN), 0xdf00_0000);
}

#[test]
fn strpbrk_finds_the_first_byte_of_the_set() {
    const S: u32 = 0x1180_0400;
    let mut b = bus();
    put(&mut b, S, b"fatsync\0");
    put(&mut b, S + 0x10, b"a\"b\\c\0");
    put(&mut b, S + 0x20, b"\"\\\x08\x0c\n\r\t\0");
    put(&mut b, S + 0x30, b"\0");
    let f = 0x0402_3364;
    assert_eq!(call(&mut b, f, &[S, S + 0x20]).r[0], 0, "none: NULL");
    assert_eq!(call(&mut b, f, &[S + 0x10, S + 0x20]).r[0], S + 0x11);
    assert_eq!(call(&mut b, f, &[S, S + 0x30]).r[0], 0, "empty set");
    assert_eq!(
        call(&mut b, f, &[S + 0x30, S + 0x20]).r[0],
        0,
        "empty string"
    );
}

#[test]
fn strspn_and_strcspn() {
    const S: u32 = 0x1180_0400;
    let mut b = bus();
    put(&mut b, S, b" \t ab,cd\0");
    put(&mut b, S + 0x20, b" \t\0");
    put(&mut b, S + 0x28, b",\0");
    put(&mut b, S + 0x30, b"\0");
    put(&mut b, S + 0x38, b"ab\0");
    let spn = 0x0402_339c;
    let cspn = 0x0402_3248;
    assert_eq!(call(&mut b, spn, &[S, S + 0x20]).r[0], 3);
    assert_eq!(call(&mut b, spn, &[S + 3, S + 0x20]).r[0], 0);
    assert_eq!(call(&mut b, spn, &[S, S + 0x30]).r[0], 0, "empty set");
    assert_eq!(
        call(&mut b, spn, &[S + 0x30, S + 0x20]).r[0],
        0,
        "empty string"
    );
    assert_eq!(call(&mut b, spn, &[S + 3, S + 0x38]).r[0], 2);
    assert_eq!(call(&mut b, cspn, &[S + 3, S + 0x28]).r[0], 2);
    assert_eq!(call(&mut b, cspn, &[S + 5, S + 0x28]).r[0], 0);
    assert_eq!(
        call(&mut b, cspn, &[S + 6, S + 0x28]).r[0],
        2,
        "to the terminator"
    );
    assert_eq!(
        call(&mut b, cspn, &[S, S + 0x30]).r[0],
        8,
        "empty set: the length"
    );
    assert_eq!(
        call(&mut b, cspn, &[S + 0x30, S + 0x28]).r[0],
        0,
        "empty string"
    );
}

#[test]
fn sparse_switch_jumps_and_leaves_registers() {
    const T: u32 = 0x1180_0800;
    let mut b = bus();
    let table: Vec<u32> = vec![
        3,
        b'd' as u32,
        b'x' as u32,
        b's' as u32,
        0x8fed_0000,
        0x8fed_0010,
        0x8fed_0020,
        0x8fed_0030,
    ];
    let bytes: Vec<u8> = table.iter().flat_map(|w| w.to_le_bytes()).collect();
    put(&mut b, T, &bytes);
    for (v, want) in [
        (b'd' as u32, 0x8fed_0010),
        (b's' as u32, 0x8fed_0030),
        (b'q' as u32, 0x8fed_0000),
    ] {
        let mut regs = Regs::reset(0x0402_2a84);
        regs.r[0] = v;
        regs.p[0] = T;
        regs.rets = 0x1234;
        let before = regs.clone();
        assert_eq!(
            RomModel::new().service_regs(&mut regs, &mut b),
            Outcome::Continue
        );
        assert_eq!(regs.pc, want);
        regs.pc = before.pc;
        assert_eq!(regs, before, "registers untouched");
    }
}

#[test]
fn otp_absent_and_present() {
    let mut b = bus();
    let r = call(&mut b, 0x0400_0048, &[1, 0x1180_0000]);
    assert_eq!(r.r[0], 0, "absent: fail, as the whole-image runs stub it");
    assert_eq!(mem(&b, 0x1180_0000, 4), [0; 4]);
    assert_eq!(call(&mut b, 0x0400_0054, &[7]).r[0], 0);
    let mut otp = rom::Otp::default();
    otp.items.insert(1, b"XY0123456789ABCDEF\0\0".to_vec());
    otp.adi_items.insert(0x13, vec![0xaa; 16]);
    let mut m = RomModel::new().with_otp(otp);
    for (pc, cmd, n, want) in [
        (
            0x0400_0048u32,
            1u32,
            20usize,
            &b"XY0123456789ABCDEF\0\0"[..],
        ),
        (0x0400_004c, 0x13, 16, &[0xaa; 16][..]),
    ] {
        let mut regs = Regs::reset(pc);
        regs.r[0] = cmd;
        regs.r[1] = 0x1180_0100;
        regs.rets = 0x40;
        assert_eq!(m.service_regs(&mut regs, &mut b), Outcome::Continue);
        assert_eq!((regs.r[0], regs.pc), (1, 0x40));
        assert_eq!(mem(&b, 0x1180_0100, n), want);
    }
    let mut regs = Regs::reset(0x0400_0048);
    regs.r[0] = 9;
    assert_eq!(m.service_regs(&mut regs, &mut b), Outcome::Continue);
    assert_eq!(regs.r[0], 0, "absent item");
}

/// HRM pp. 36-76/36-77: `adi_rom_otp_get` has no length argument and places the field at
/// `data`; the model writes exactly the item's bytes (the file gives the field's size), none
/// past them. `adi_rom_otp_cfg` returns 1 when the chip has contents, 0 for the stub.
#[test]
fn otp_get_writes_the_item_and_nothing_past_it_and_cfg_succeeds_with_contents() {
    let mut b = bus();
    let mut otp = rom::Otp::default();
    otp.items.insert(1, vec![0x5a; 6]);
    let mut m = RomModel::new().with_otp(otp);
    let mut regs = Regs::reset(0x0400_0054);
    regs.rets = 0x40;
    regs.r[0] = 0x77;
    assert_eq!(m.service_regs(&mut regs, &mut b), Outcome::Continue);
    assert_eq!((regs.r[0], regs.pc), (1, 0x40), "cfg with contents");
    for i in 0..16 {
        b.write(0x1180_0200 + i, Width::B1, 0xee).unwrap();
    }
    let mut regs = Regs::reset(0x0400_0048);
    regs.r[0] = 1;
    regs.r[1] = 0x1180_0200;
    regs.rets = 0x40;
    assert_eq!(m.service_regs(&mut regs, &mut b), Outcome::Continue);
    assert_eq!(regs.r[0], 1);
    let mut want = vec![0x5a; 6];
    want.extend([0xee; 10]);
    assert_eq!(mem(&b, 0x1180_0200, 16), &want[..]);
    // the same item number through the ADI getter is another map: absent
    let mut regs = Regs::reset(0x0400_004c);
    regs.r[0] = 1;
    regs.r[1] = 0x1180_0200;
    assert_eq!(m.service_regs(&mut regs, &mut b), Outcome::Continue);
    assert_eq!(regs.r[0], 0);
}

#[test]
fn routines_leave_other_registers_alone() {
    let mut b = bus();
    let mut regs = Regs::reset(0x0402_1ac0);
    for (i, r) in regs.r.iter_mut().enumerate() {
        *r = 0x100 + i as u32;
    }
    regs.r[0] = fb(3.0);
    regs.r[1] = fb(0.5);
    regs.p = [1, 2, 3, 4, 5, 6];
    regs.sp = 0x11b0_1000;
    regs.astat = 0x1234;
    regs.rets = 0x11a0_0040;
    let before = regs.clone();
    assert_eq!(
        RomModel::new().service_regs(&mut regs, &mut b),
        Outcome::Continue
    );
    assert_eq!(regs.r[0], fb(1.5));
    let mut expect = before;
    expect.r[0] = fb(1.5);
    expect.pc = 0x11a0_0040;
    assert_eq!(regs, expect);
}

/// `0x04023434`, Dinkumware's `_FDscale(float *px, long lexp)`: `*px *= 2^lexp` in place,
/// returning the class of the result. Observed: the OS's `ldexpf` (`0x8fed2f3a`) calls it
/// with `(&x, n)` after a finite check and raises underflow (0x10) on code 0 and overflow
/// (8) on code 1; its extended-range multiply (`0x8fed354c`) unscales `*px` (`0x8fed36cc`,
/// codes 2 NaN, 1 inf, -1 finite), multiplies, and rescales through it. The value is ISO C
/// 7.12.6.6 `ldexpf` in round-to-nearest (F.9.3.6), checked exactly in binary64.
#[test]
fn fdscale_scales_in_place_and_classifies() {
    const P: u32 = 0x1180_0020;
    let mut b = bus();
    let mut run = |x: u32, n: i32| -> (u32, i32) {
        b.write(P, Width::B4, u64::from(x)).unwrap();
        let r = call(&mut b, 0x0402_3434, &[P, n as u32]);
        (b.read(P, Width::B4).unwrap() as u32, r.r[0] as i32)
    };
    let p2 = |e: i32| f64::from_bits(((1023 + e) as u64) << 52);
    let xs = random_bits(11, 20_000, true);
    let ns = [
        -300, -160, -150, -149, -127, -40, -1, 0, 1, 7, 40, 127, 128, 254, 300,
    ];
    for (i, x) in xs.iter().enumerate() {
        if *x == 0.0 {
            continue;
        }
        let n = ns[i % ns.len()];
        let v = f64::from(*x) * p2(n);
        let want = v as f32;
        let code = if want.is_infinite() {
            1
        } else if want == 0.0 {
            0
        } else {
            -1
        };
        assert_eq!(run(fb(*x), n), (fb(want), code), "_FDscale({x:e}, {n})");
    }
    // The classes of the argument, which is left as it is.
    assert_eq!(run(fb(f32::INFINITY), -5), (fb(f32::INFINITY), 1));
    assert_eq!(run(fb(-0.0), 5), (fb(-0.0), 0));
    assert_eq!(run(0x7fc0_1234, 5), (0x7fc0_1234, 2));
    // A rescale as the OS's multiply does it: 6.25 * 2^4 = 100.
    assert_eq!(run(fb(6.25), 4), (fb(100.0), -1));
    assert_eq!(run(fb(1.5), i32::MIN), (fb(0.0), 0));
    assert_eq!(run(fb(-1.5), i32::MAX), (fb(f32::NEG_INFINITY), 1));
}

// ---- rows identified by the ROM sweep (`docs/rom.md`, "The sweep") ------------------------

/// `0x04020860`, the signed divide-by-invariant reciprocal (Granlund and Montgomery,
/// "Division by Invariant Integers using Multiplication", PLDI 1994, Figure 5.2). Observed:
/// the OS (`0x8d4d4a62`, `0x8d4d4c8e`) calls it with R0 = d = 1000 << k, keeps R0 and R1, and
/// divides with exactly the figure's sequence (`0x8d4d4ac0`): `q0 = (n + mulsh(R0, n)) >>> R1`,
/// `q0 -= n >>> 31`, `q = (q0 ^ dsign) - dsign`. Checked here: that sequence gives C's
/// truncating `n / d` (C99 6.5.5) for every `d` tried.
#[test]
fn i32_recip_divides_exactly_by_the_os_sequence() {
    let mut b = bus();
    let mut quot = |n: i32, d: i32| {
        let r = call(&mut b, 0x0402_0860, &[d as u32]);
        let (m, s) = (r.r[0] as i32, r.r[1]);
        let t = ((i64::from(m) * i64::from(n)) >> 32) as i32;
        // 32-bit machine arithmetic, as the OS's (ns) adds and subtracts wrap.
        let q0 = (t.wrapping_add(n) >> s).wrapping_sub(n >> 31);
        let ds = d >> 31;
        (q0 ^ ds).wrapping_sub(ds)
    };
    let ds = [
        1i32,
        -1,
        2,
        3,
        -3,
        7,
        10,
        1000,
        16_000,
        -16_000,
        0x4000_0000,
        i32::MAX,
        i32::MIN,
        i32::MIN + 1,
    ];
    for d in ds {
        for n in [
            0i32,
            1,
            -1,
            d,
            d.wrapping_sub(1),
            i32::MAX,
            i32::MIN + 1,
            i32::MIN,
        ] {
            if n == i32::MIN && d == -1 {
                continue;
            }
            assert_eq!(quot(n, d), n.wrapping_div(d), "{n} / {d}");
        }
    }
    let mut g = SplitMix64(13);
    for _ in 0..100_000 {
        let d = (g.next_u32() as i32) >> g.below(32);
        let n = g.next_u32() as i32;
        if d == 0 || (n == i32::MIN && d == -1) {
            continue;
        }
        assert_eq!(quot(n, d), n.wrapping_div(d), "{n} / {d}");
    }
}

/// `0x04020f84`, `float` to `long double` (binary32 to binary64, C99 6.3.1.5: exact). Observed:
/// the OS's scanf float store (`0x8fed22ec`) converts its parsed float with it for the `L`
/// length modifier and stores R0 then R1 as the 8-byte `long double`; `l` and none store R0.
#[test]
fn f32_to_f64_widens_exactly() {
    let mut b = bus();
    let mut run = |x: u32| {
        let r = call(&mut b, 0x0402_0f84, &[x]);
        u64::from(r.r[1]) << 32 | u64::from(r.r[0])
    };
    for x in random_bits(17, 50_000, true) {
        assert_eq!(run(fb(x)), f64::from(x).to_bits(), "{x:e}");
    }
    // A NaN's bits, as a unit's ROM moves them.
    assert_eq!(run(0x7fc0_0000), 0x7ff0_0000_8000_0000);
    assert_eq!(run(0xffc1_2345), 0xfff1_2345_8246_8a00);
    assert_eq!(run(fb(1.0)), 0x3ff0_0000_0000_0000);
    assert_eq!(run(fb(-0.0)), 0x8000_0000_0000_0000);
    assert_eq!(run(1), (1023 - 149) << 52);
    assert_eq!(run(fb(f32::NEG_INFINITY)), 0xfff0_0000_0000_0000);
}

/// `0x04022e6c`, Dinkumware's `_FDtest(float *px)`: the class of `*px`, 2 NaN, 1 infinity, 0
/// zero, negative finite (C99 7.12.3.1 `fpclassify`'s classes). Observed: the OS's `ldexpf`
/// (`0x8fed2f34`) calls it with R0 = &x and returns x unchanged when R0 >= 0, else scales it
/// with `_FDscale`, whose codes these are. Normal -1 and subnormal -2 (`_FINITE`, `_DENORM`) are
/// Dinkumware's; the OS tests only the sign.
#[test]
fn fdtest_classifies_without_writing() {
    const P: u32 = 0x1180_0020;
    let mut b = bus();
    let mut run = |x: u32| {
        b.write(P, Width::B4, u64::from(x)).unwrap();
        let r = call(&mut b, 0x0402_2e6c, &[P]);
        assert_eq!(b.read(P, Width::B4).unwrap() as u32, x);
        r.r[0] as i32
    };
    for x in random_bits(19, 20_000, false) {
        let want = if x.is_nan() {
            2
        } else if x.is_infinite() {
            1
        } else if x == 0.0 {
            0
        } else if x.is_subnormal() {
            -2
        } else {
            -1
        };
        assert_eq!(run(fb(x)), want, "{x:e}");
    }
    assert_eq!(run(0), 0);
    assert_eq!(run(0x8000_0000), 0);
    assert_eq!(run(1), -2);
    assert_eq!(run(0x8080_0000), -1);
    assert_eq!(run(0xff80_0000), 1);
    assert_eq!(run(0xff80_0001), 2);
}

/// `0x04023564`, Dinkumware's `_FDnorm(unsigned short *ps)`: normalizes the fraction of a
/// zero-exponent float in place (hidden bit dropped, sign kept) and returns its exponent
/// character, 1 for a zero. Observed: the OS's `_FDunscale` (`0x8fed36cc`, frexp's helper)
/// calls it with R0 = px when the exponent field is 0; R0 > 0 means zero (`*pex = 0`, returns
/// 0), else it ORs biased exponent 126 into `*px` and stores `R0 - 126` as `*pex`. Checked here:
/// that completion gives `x = frac * 2^pex` with `frac` in [1/2, 1) (C99 7.12.6.4 `frexpf`).
#[test]
fn fdnorm_normalizes_a_subnormal_for_frexpf() {
    const P: u32 = 0x1180_0020;
    let mut b = bus();
    let mut run = |x: u32| {
        b.write(P, Width::B4, u64::from(x)).unwrap();
        let r = call(&mut b, 0x0402_3564, &[P]);
        (b.read(P, Width::B4).unwrap() as u32, r.r[0] as i32)
    };
    let p2 = |e: i32| f64::from_bits(((1023 + e) as u64) << 52);
    let mut g = SplitMix64(23);
    let mut xs: Vec<u32> = (0..23).map(|k| 1u32 << k).collect();
    xs.extend([0x7f_ffff, 0x40_0001, 3, 0x8000_0001, 0x807f_ffff]);
    xs.extend((0..20_000).map(|_| g.next_u32() & 0x807f_ffff));
    for x in xs {
        let (w, xchar) = run(x);
        if x & 0x7fff_ffff == 0 {
            assert_eq!((w, xchar), (x, 1), "{x:08x}");
            continue;
        }
        assert!(xchar <= 0, "{x:08x}: {xchar}");
        assert_eq!(w & 0x7f80_0000, 0, "{x:08x}: exponent field");
        assert_eq!(w & 0x8000_0000, x & 0x8000_0000, "{x:08x}: sign");
        let frac = f32::from_bits(w | 126 << 23);
        let want = f64::from(f32::from_bits(x));
        assert!((0.5..1.0).contains(&f64::from(frac).abs()), "{x:08x}");
        assert_eq!(f64::from(frac) * p2(xchar - 126), want, "{x:08x}");
    }
    assert_eq!(run(1), (0, -22));
    assert_eq!(run(0x40_0000), (0, 0));
    assert_eq!(run(0x8000_0003), (0x8040_0000, -21));
}

/// A snapshot holds the checksum of the ROM's window and is refused with another one: what the
/// OP-XY maps there may not change.
#[test]
fn the_op_xys_rom_window_stays_as_its_snapshots_have_it() {
    let mut window = vec![0u8; bus::memmap::BOOT_ROM.size as usize];
    for (a, t) in rom::data::tables() {
        let at = (a - rom::ROM_BASE) as usize;
        window[at..at + t.len()].copy_from_slice(&t);
    }
    let sum = bus::fnv::fnv64(bus::fnv::FNV0, &window);
    assert_eq!(sum, 0x71da_4941_271d_6035);
}
