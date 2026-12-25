//! The accumulator's shift by an immediate and `A0 += A1` compiled inline (`Plan::AccShift`,
//! `Plan::AccAdd`) in both compiled tiers, against the interpreter: every low halfword of their
//! high halfwords, alone, after an instruction that sets the flags and before one that overwrites
//! them, on accumulators at and next to the 40-bit limits and pseudo-random ones, with AVn and
//! AVnS set and clear. Compared: the run's count and exit and the whole register file.
//!
//! Negative controls: the saturation of `Plan::AccAdd` left out, or its AV0S; a right shift that
//! keeps bit 39; the AV that a shift clears left as it was, each in either tier, fail
//! `accumulator_shifts_and_adds_match_the_interpreter`.
mod harness;

use cpu_api::{Budget, Cpu, Exit, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

/// Dsp32ShfImm SOPC 3 (`A0 = A0 << 5`), Dsp32Alu AOPC 01011 (`A0 += A1`), both HL.
const WORDS: [u16; 3] = [0xc683, 0xc40b, 0xc42b];

/// `R2 = R0 + R1`: AZ, AN, AC0, V and VS.
const ADD: u16 = 0x5088;

/// The halfwords, then `JUMP.S 0` (to itself).
fn program(hw: &[u16]) -> Vec<u8> {
    let mut v: Vec<u8> = hw.iter().flat_map(|h| h.to_le_bytes()).collect();
    v.extend(0x2000u16.to_le_bytes());
    v
}

fn xorshift(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

/// ASTAT's copies of V and AC0 equal to them, as every instruction that sets flags leaves them (the
/// pinned tier takes no other).
fn copies(astat: u32) -> u32 {
    astat & !0xc | (astat >> 24 & 1) << 3 | (astat >> 12 & 1) << 2
}

/// (R0, R1, A0, A1, ASTAT).
type Ops = (u32, u32, u64, u64, u32);

fn operands(random: usize) -> Vec<Ops> {
    let accs = [
        0u64,
        1,
        0x7f_ffff_ffff,
        0x80_0000_0000,
        0x80_0000_0001,
        0xff_ffff_ffff,
        0x40_0000_0000,
        0xc0_0000_0000,
    ];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut v = Vec::new();
    for a in accs {
        for b in accs {
            v.push((a, b));
        }
    }
    for _ in 0..random {
        v.push((
            xorshift(&mut x) & 0xff_ffff_ffff,
            xorshift(&mut x) & 0xff_ffff_ffff,
        ));
    }
    v.into_iter()
        .map(|(a, b)| {
            let r = xorshift(&mut x);
            let astat = copies(xorshift(&mut x) as u32 & 0x030f_3163);
            (r as u32, (r >> 32) as u32, a, b, astat)
        })
        .collect()
}

/// The interpreter and a translator with the pinned tier or without.
fn sweep(pinned: bool) {
    let mut t = Translator::new();
    if !t.set_pinned(pinned) && pinned {
        // (no pinned tier on this host)
        return;
    }
    t.set_tier_after(1);
    let mut i = Interp::new();
    let (mut bi, mut bt) = (RamBus::new(), RamBus::new());
    i.reset(CODE_BASE);
    t.reset(CODE_BASE);
    let ops = operands(if cfg!(debug_assertions) { 0 } else { 30 });
    let mut ran = 0;
    // A debug build compiles every fifth word (Cranelift is slow unoptimised).
    let step = if cfg!(debug_assertions) { 5 } else { 1 };
    for hi in WORDS {
        for lo in (0..=0xffffu32).step_by(step) {
            let lo = lo as u16;
            // Only the fields the instructions have: the destination and the shift's count, the
            // sources of `A0 += A1`; the others' values decode alike or not at all.
            if hi == 0xc683 && lo & 0x0e07 != 0 || hi != 0xc683 && lo & 0x0e3f != 0 {
                continue;
            }
            for (k, code) in [&[hi, lo][..], &[ADD, hi, lo], &[hi, lo, ADD]]
                .into_iter()
                .enumerate()
            {
                let code = program(code);
                bi.write_mem(CODE_BASE, &code);
                bt.write_mem(CODE_BASE, &code);
                t.invalidate(CODE_BASE, CODE_BASE + code.len() as u32);
                for o in &ops {
                    let set = |r: &mut Regs| {
                        r.pc = CODE_BASE;
                        (r.r[0], r.r[1], r.a0, r.a1, r.astat) = *o;
                    };
                    set(i.regs_mut());
                    set(t.regs_mut());
                    let n = Budget::instructions(2 + u64::from(k > 0));
                    let (ri, rt) = (i.run(&mut bi, n), t.run(&mut bt, n));
                    let what = format!("{hi:#06x} {lo:#06x}, form {k}, pinned {pinned}, {o:x?}");
                    assert_eq!(ri, rt, "{what}");
                    assert_eq!(i.regs(), t.regs(), "{what}");
                    if ri.1 != Exit::Budget {
                        // An undefined word: the same with all operands.
                        i.reset(CODE_BASE);
                        t.reset(CODE_BASE);
                        break;
                    }
                    ran += 1;
                }
            }
        }
    }
    eprintln!("pinned {pinned}: {ran} runs");
    assert!(ran > 10_000, "{ran}");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if pinned {
        let st = t.pin_stats().unwrap();
        assert!(st.entries_fast + st.entries_precise > 0, "{st:?}");
    }
}

#[test]
fn accumulator_shifts_and_adds_match_the_interpreter() {
    sweep(false);
    sweep(true);
}

/// Both are compiled inline in the pinned tier.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn neither_takes_a_call_out() {
    // `A0 = A0 >> 14`, `A1 = A1 << 3`, `A0 += A1`.
    for w in [[0xc683, 0x4190], [0xc683, 0x5018], [0xc40b, 0x8000]] {
        let mut t = Translator::new();
        assert!(t.set_pinned(true));
        let mut b = RamBus::new();
        b.write_mem(CODE_BASE, &program(&w));
        t.reset(CODE_BASE);
        for _ in 0..8 {
            t.regs_mut().pc = CODE_BASE;
            assert_eq!(t.run(&mut b, Budget::instructions(2)).1, Exit::Budget);
        }
        let st = t.pin_stats().unwrap();
        assert!(st.entries_fast + st.entries_precise > 0, "{st:?}");
        assert_eq!(st.insns_callout, 0, "{w:x?}");
    }
}
