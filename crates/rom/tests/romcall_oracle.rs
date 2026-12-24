//! The integer and software-float routines against the function oracle's `romCall` model, run on a
//! JVM.
//!
//! `ROMCALL_JAVA` below is our own re-expression of the per-op expressions of `romCall` in the
//! maintainers' function oracle (the default ROM table plus the
//! `rom_extra` ops the tracks use: f32 arithmetic, conversions, compares, `i64_divmod`,
//! `i64_mul`, `i64_ashift`, `u32_recip`), with the same Java types and casts, so a JVM computes
//! exactly what that model computes. One op says more than `romCall`: its `u64_div` leaves R3:R2,
//! ours returns the unsigned remainder there, as the firmware's callers read it. Needs `java`
//! (on `PATH` or under `JAVA_HOME`) with the single-file source launcher (JDK 11+); SKIPPED
//! otherwise.
//!
//! The comparison is bit-exact on R0–R3 and CC, with documented exceptions, each counted. In all
//! but the last a unit's ROM answers other than `romCall` and the model follows the unit
//! (`unit_results.rs` compares it with every measured value):
//! - NaN results: a case counts as equal when both results are NaNs, whatever their bits;
//! - what [`unit_differs`] lists: a divisor of 0, the conversions of a NaN, of a negative number
//!   to `u32` and of one from 2^55 on, and divisions with a subnormal operand or result;
//! - `i64_ashift` with a count of exactly `i32::MIN`: Java's `-sh` overflows, so its shift
//!   amount is `MIN & 63 = 0` and the value comes back unshifted; the model shifts by 63.

mod common;

use common::SplitMix64;
use cpu_api::Regs;
use rom::routines::ASTAT_CC;
use rom::{Outcome, RomModel};
use std::io::Write;
use std::process::{Command, Stdio};

const ROMCALL_JAVA: &str = r#"
import java.io.*;
import java.math.BigInteger;

public class RomCallOracle {
    public static void main(String[] args) throws Exception {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in), 1 << 20);
        PrintWriter out = new PrintWriter(new BufferedWriter(new OutputStreamWriter(System.out), 1 << 20));
        String line;
        while ((line = in.readLine()) != null) {
            String[] f = line.trim().split(" ");
            String op = f[0];
            long a = Long.parseLong(f[1], 16), b = Long.parseLong(f[2], 16);
            long c = Long.parseLong(f[3], 16), d = Long.parseLong(f[4], 16);
            long r0 = a, r1 = b, r2 = c, r3 = d;
            int cc = 0;
            long a64 = b << 32 | a, b64 = d << 32 | c;
            switch (op) {
                case "i32_div": r0 = b == 0 ? 0 : ((int) a / (int) b); break;
                case "u32_div": r0 = b == 0 ? 0 : a / b; break;
                case "i32_mod": r0 = b == 0 ? 0 : ((int) a % (int) b); break;
                case "u32_mod": r0 = b == 0 ? 0 : a % b; break;
                case "i32_divmod": if (b != 0) { r0 = (int) a / (int) b; r1 = (int) a % (int) b; } break;
                case "u32_divmod": if (b != 0) { r0 = a / b; r1 = a % b; } break;
                case "u64_div": { long q = b64 == 0 ? 0 : Long.divideUnsigned(a64, b64); r0 = q; r1 = q >>> 32;
                    long rm = b64 == 0 ? a64 : Long.remainderUnsigned(a64, b64); r2 = rm & 0xffffffffL; r3 = rm >>> 32; break; }
                case "i64_lshift": { int sc = (int) c; long q = sc >= 64 || sc <= -64 ? 0 : sc >= 0 ? a64 << sc : a64 >>> -sc; r0 = q; r1 = q >>> 32; break; }
                case "f32_add": r0 = Float.floatToRawIntBits(Float.intBitsToFloat((int) a) + Float.intBitsToFloat((int) b)) & 0xffffffffL; break;
                case "f32_sub": r0 = Float.floatToRawIntBits(Float.intBitsToFloat((int) a) - Float.intBitsToFloat((int) b)) & 0xffffffffL; break;
                case "f32_mul": r0 = Float.floatToRawIntBits(Float.intBitsToFloat((int) a) * Float.intBitsToFloat((int) b)) & 0xffffffffL; break;
                case "f32_div": r0 = Float.floatToRawIntBits(Float.intBitsToFloat((int) a) / Float.intBitsToFloat((int) b)) & 0xffffffffL; break;
                case "i32_to_f32": r0 = Float.floatToRawIntBits((float) (int) a) & 0xffffffffL; break;
                case "u32_to_f32": r0 = Float.floatToRawIntBits((float) a) & 0xffffffffL; break;
                case "f32_to_i32": r0 = (int) Float.intBitsToFloat((int) a) & 0xffffffffL; break;
                case "f32_to_u32": { float x = Float.intBitsToFloat((int) a); r0 = x <= 0 ? 0 : (long) x & 0xffffffffL; break; }
                case "i64_mul": { long q = a64 * b64; r0 = q; r1 = q >>> 32; break; }
                case "u32_recip": {
                    if (a == 0) { r0 = 0; r1 = 0; break; }
                    int l = 64 - Long.numberOfLeadingZeros(a - 1);
                    BigInteger m = BigInteger.ONE.shiftLeft(32).multiply(BigInteger.ONE.shiftLeft(l).subtract(BigInteger.valueOf(a)))
                        .divide(BigInteger.valueOf(a)).add(BigInteger.ONE);
                    r0 = m.longValue() & 0xffffffffL;
                    r1 = l;
                    break;
                }
                case "f32_lt": case "f32_ge": {
                    float x = Float.intBitsToFloat((int) a), y = Float.intBitsToFloat((int) b);
                    cc = (op.equals("f32_lt") ? x < y : x >= y) ? 1 : 0;
                    break;
                }
                case "i64_divmod": {
                    long q = b64 == 0 ? 0 : a64 / b64, rm = b64 == 0 ? a64 : a64 % b64;
                    r0 = q; r1 = q >>> 32;
                    r2 = rm & 0xffffffffL; r3 = (rm >>> 32) & 0xffffffffL;
                    break;
                }
                case "i64_ashift": {
                    int sh = (int) c;
                    long q = sh >= 0 ? (sh > 63 ? 0 : a64 << sh) : (a64 >> Math.min(63, -sh));
                    r0 = q; r1 = q >>> 32; break;
                }
                default: throw new RuntimeException("op " + op);
            }
            out.printf("%08x %08x %08x %08x %d%n", r0 & 0xffffffffL, r1 & 0xffffffffL, r2 & 0xffffffffL, r3 & 0xffffffffL, cc);
        }
        out.flush();
    }
}
"#;

/// (romCall op, ROM entry, result in R0 is a float).
const OPS: &[(&str, u32, bool)] = &[
    ("i32_div", 0x0402_058c, false),
    ("u32_div", 0x0402_0610, false),
    ("i32_mod", 0x0402_279c, false),
    ("u32_mod", 0x0402_287c, false),
    ("i32_divmod", 0x0402_0a70, false),
    ("u32_divmod", 0x0402_0b84, false),
    ("i64_divmod", 0x0402_0b22, false),
    ("u64_div", 0x0402_0c02, false),
    ("i64_lshift", 0x0402_2340, false),
    ("i64_mul", 0x0402_24a2, false),
    ("u32_recip", 0x0402_0920, false),
    ("i64_ashift", 0x0402_04ec, false),
    ("f32_add", 0x0402_18e2, true),
    ("f32_sub", 0x0402_18e0, true),
    ("f32_mul", 0x0402_1ac0, true),
    ("f32_div", 0x0402_19e4, true),
    ("i32_to_f32", 0x0402_1854, true),
    ("u32_to_f32", 0x0402_18a0, true),
    ("f32_to_i32", 0x0402_0fd8, false),
    ("f32_to_u32", 0x0402_101c, false),
    ("f32_lt", 0x0402_17fc, false),
    ("f32_ge", 0x0402_17d0, false),
];

/// Whether a unit's ROM is known to answer a case other than `romCall` does (NaN results apart).
fn unit_differs(op: &str, a: &[u32; 4], theirs: u32) -> bool {
    let subnormal = |b: u32| f32::from_bits(b).is_subnormal();
    let x = f32::from_bits(a[0]);
    match op {
        "i32_div" | "u32_div" | "i32_mod" | "u32_mod" | "i32_divmod" | "u32_divmod" => a[1] == 0,
        "i64_divmod" | "u64_div" => a[2] | a[3] == 0,
        "u32_recip" => a[0] == 0,
        "f32_to_i32" => x.is_nan(),
        "f32_to_u32" => x.is_nan() || x < 0.0 || x >= 2f32.powi(55),
        "f32_div" => subnormal(a[0]) || subnormal(a[1]) || subnormal(theirs),
        _ => false,
    }
}

fn java() -> Option<std::path::PathBuf> {
    let cands: Vec<std::path::PathBuf> = std::env::var_os("JAVA_HOME")
        .map(|h| std::path::PathBuf::from(h).join("bin/java"))
        .into_iter()
        .chain([std::path::PathBuf::from("java")])
        .collect();
    cands.into_iter().find(|c| {
        Command::new(c)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn edges() -> Vec<u32> {
    let mut v = vec![
        0,
        1,
        2,
        3,
        7,
        10,
        0x7f,
        0xff,
        400,
        1000,
        0xffff,
        0x7fff_ffff,
        0x8000_0000,
        0x8000_0001,
        0xffff_fffe,
        0xffff_ffff,
        0xea60_0000,
        63,
        64,
        65,
        0xffff_ffc1,
        0xffff_ffc0,
        0xffff_ffbf,
    ];
    for f in [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1.5,
        2.5,
        -2.5,
        3.0,
        1e6,
        1e7,
        2147483648.0,
        -2147483648.0,
        4294967296.0,
        4294967040.0,
        1e10,
        3e38,
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::EPSILON,
        f32::INFINITY,
        f32::NEG_INFINITY,
        16777217.0,
        0.1,
        1.0 / 3.0,
    ] {
        v.push(f.to_bits());
    }
    v.extend([
        1,
        2,
        3,
        0x007f_ffff,
        0x8000_0001,
        0x7fc0_0000,
        0x7f80_0001,
        0xffc1_2345,
    ]);
    v
}

/// The registers after the model runs `entry` on R0..R3.
fn model(entry: u32, a: [u32; 4]) -> ([u32; 4], u32) {
    let mut bus = common::bus_with(Vec::new(), 0x100, 0x1000).0;
    let mut regs = Regs::reset(entry);
    regs.r[..4].copy_from_slice(&a);
    regs.rets = 0x11a0_0040;
    assert_eq!(
        RomModel::new().service_regs(&mut regs, &mut bus),
        Outcome::Continue
    );
    (
        [regs.r[0], regs.r[1], regs.r[2], regs.r[3]],
        u32::from(regs.astat & ASTAT_CC != 0),
    )
}

#[test]
fn integer_and_float_routines_match_reference_romcall() {
    let Some(java) = java() else {
        eprintln!("SKIPPED: no java");
        return;
    };
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("romcall_oracle");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("RomCallOracle.java");
    std::fs::write(&src, ROMCALL_JAVA).unwrap();
    // Vectors: every pair of edge values, then random words, then random small integers.
    let e = edges();
    let mut g = SplitMix64(0x6b6f_6d61);
    let mut cases: Vec<(usize, [u32; 4])> = Vec::new();
    for (k, _) in OPS.iter().enumerate() {
        for &x in &e {
            for &y in &e {
                cases.push((k, [x, y, y, if g.below(2) == 0 { 0 } else { x }]));
            }
        }
        for _ in 0..20_000 {
            let mut a = [g.next_u32(), g.next_u32(), g.next_u32(), g.next_u32()];
            if g.below(3) == 0 {
                a[1] = (g.next_u32() >> g.below(32)) | 1;
                a[2] = (g.next_u32() as i32 >> g.below(32)) as u32;
            }
            if g.below(4) == 0 {
                a[3] = (a[2] as i32 >> 31) as u32;
            }
            cases.push((k, a));
        }
    }
    let mut input = String::new();
    for (k, a) in &cases {
        input.push_str(&format!(
            "{} {:x} {:x} {:x} {:x}\n",
            OPS[*k].0, a[0], a[1], a[2], a[3]
        ));
    }
    let mut child = Command::new(&java)
        .arg(&src)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("java runs");
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).unwrap());
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        out.status.success(),
        "java: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), cases.len());
    let mut nan_cases = 0usize;
    let mut unit_cases = 0usize;
    let mut ashift_min = 0usize;
    let mut per_op = vec![0usize; OPS.len()];
    // Negative control: a plausible alternative model (a saturating f32_to_u32) must be caught
    // by the same comparison.
    let mut alt_caught = 0usize;
    for ((k, a), line) in cases.iter().zip(&lines) {
        let (name, entry, float_result) = OPS[*k];
        let f: Vec<u32> = line
            .split(' ')
            .map(|x| u32::from_str_radix(x, 16).unwrap())
            .collect();
        let (theirs, their_cc) = ([f[0], f[1], f[2], f[3]], f[4]);
        let (mut ours, our_cc) = model(entry, *a);
        if name == "f32_to_u32" && f32::from_bits(a[0]) as u32 != theirs[0] {
            alt_caught += 1;
        }
        if float_result && f32::from_bits(theirs[0]).is_nan() {
            assert!(f32::from_bits(ours[0]).is_nan(), "{name} {a:x?}");
            ours[0] = theirs[0];
            nan_cases += 1;
        }
        if unit_differs(name, a, theirs[0]) {
            unit_cases += 1;
            continue;
        }
        if name == "i64_ashift" && a[2] == 0x8000_0000 {
            ashift_min += 1;
            continue;
        }
        let cc_matters = name.starts_with("f32_lt") || name.starts_with("f32_ge");
        assert_eq!(ours, theirs, "{name} {a:08x?}");
        if cc_matters {
            assert_eq!(our_cc, their_cc, "{name} CC {a:08x?}");
        }
        per_op[*k] += 1;
    }
    eprintln!(
        "romCall oracle: {} cases over {} ops bit-identical; {nan_cases} NaN results equal up to \
         NaN bits; {unit_cases} cases where a unit differs from romCall left out; {ashift_min} i64_ashift cases with count i32::MIN excluded (pinned below)",
        per_op.iter().sum::<usize>(),
        OPS.len()
    );
    assert!(
        alt_caught > 0,
        "the comparison cannot tell a saturating f32_to_u32 apart"
    );
    eprintln!("negative control: a saturating f32_to_u32 differs in {alt_caught} cases");
    for (k, n) in per_op.iter().enumerate() {
        assert!(*n > 1000, "{} had only {n} cases", OPS[k].0);
    }
}

/// The one difference from `romCall` that no unit was asked about: a shift count of `i32::MIN`.
#[test]
fn i64_ashift_by_i32_min_shifts_by_63() {
    let (r, _) = model(0x0402_04ec, [0, 0x8000_0000, 0x8000_0000, 0]);
    assert_eq!((r[0], r[1]), (0xffff_ffff, 0xffff_ffff));
}
