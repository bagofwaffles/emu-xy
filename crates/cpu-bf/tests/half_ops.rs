//! The 16-bit vector and half-register operations synthesis code leans on, compiled by both
//! translator tiers (`docs/translator.md`, "Slow operations compiled"), against the interpreter:
//! `ABS (V)`, vector negate, the dual 32-bit add and subtract, the 16-bit add and subtract, the
//! 16-bit shift by a register, the vector shift, the accumulator loads, and the 16-bit
//! multiplies with results in halves. Low halfwords
//! of each high halfword, alone and as slot 0 of bundles with two accesses, which load a word,
//! a half of the register the operation may write, or store one. Compared: the run's count and
//! exit, the whole register file (ASTAT included) and the stored word. In the pinned tier the
//! operations named must compile with no call-out.
//!
//! `two_slots_write_two_halves`: `R0.H = R0.L + R5.L || R0.L = W[I0++]` leaves both results,
//! with the values written out, in every tier.
//!
//! Negative controls: leaving out `round`'s tie to even in `E::mult16_half` fails
//! `half_multiplies_match_the_interpreter`; reading the other half from `rd` in `Interp::wop`
//! fails `two_slots_write_two_halves`.
mod harness;

use cpu_api::{Budget, Cpu, Exit, Regs};
use cpu_bf::decode::{decode, MacKind, Op, Syntax};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

/// `r1 = [i0++]`, `r1.l = w[i0++]`, `r1.h = w[i0++]`, `[i1++] = r2`.
const LD: u16 = 0x9c01;
const LD_L: u16 = 0x9c21;
const LD_H: u16 = 0x9c41;
const ST: u16 = 0x9e0a;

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

/// Operand sets: (R0..R7, ASTAT), ASTAT's copies of V and AC0 equal to them, as every
/// flag-setting instruction leaves them (the pinned tier declines an entry where they differ).
fn operand_sets(n_random: usize) -> Vec<([u32; 8], u32)> {
    let words = [
        0u32,
        0x0000_0001,
        0x7fff_7fff,
        0x8000_8000,
        0xffff_ffff,
        0x4000_c000,
        0x0001_8001,
        0x7fff_8000,
        0x8000_0000,
        0x7fff_ffff,
        0x0003_4000,
    ];
    let copies = |a: u32| a & !0xc | ((a >> 24) & 1) << 3 | ((a >> 12) & 1) << 2;
    let mut v = Vec::new();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for k in 0..words.len() * 2 {
        let mut r = [0u32; 8];
        for (j, e) in r.iter_mut().enumerate() {
            *e = words[(k + j * 3) % words.len()];
        }
        v.push((r, copies(if k % 2 == 0 { 0 } else { 0x030f_3163 })));
    }
    for _ in 0..n_random {
        let mut r = [0u32; 8];
        for e in r.iter_mut() {
            *e = xorshift(&mut x) as u32;
        }
        v.push((r, copies(xorshift(&mut x) as u32 & 0x030f_3163)));
    }
    v
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tier {
    Cranelift,
    Pinned,
}

/// The tiers of this host.
fn tiers() -> Vec<Tier> {
    let mut v = vec![Tier::Cranelift];
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        v.push(Tier::Pinned);
    }
    v
}

struct Pair {
    i: Interp,
    t: Translator,
    bi: RamBus,
    bt: RamBus,
}

impl Pair {
    fn new(tier: Tier) -> Pair {
        let mut t = Translator::new();
        match tier {
            Tier::Cranelift => {
                // The pinned tier is on by default where there is one.
                assert!(t.set_pinned(false));
                t.set_tier_after(1);
            }
            Tier::Pinned => assert!(t.set_pinned(true)),
        }
        let mut p = Pair {
            i: Interp::new(),
            t,
            bi: RamBus::new(),
            bt: RamBus::new(),
        };
        p.i.reset(CODE_BASE);
        p.t.reset(CODE_BASE);
        for b in [&mut p.bi, &mut p.bt] {
            b.write_mem(DATA_BASE + 0x100, &0x8000_1234u32.to_le_bytes());
        }
        p
    }

    fn load(&mut self, code: &[u8]) {
        self.bi.write_mem(CODE_BASE, code);
        self.bt.write_mem(CODE_BASE, code);
        self.t.invalidate(CODE_BASE, CODE_BASE + code.len() as u32);
    }

    /// Run the word from CODE_BASE on both cores; panics on a difference. True when it executed;
    /// after an exception (a word that does not decode) both cores are reset.
    fn check(&mut self, what: &str, ops: &([u32; 8], u32)) -> bool {
        let set = |r: &mut Regs| {
            r.pc = CODE_BASE;
            r.r = ops.0;
            r.a0 = 0x12_3456_789a;
            r.a1 = 0xfe_dcba_9876;
            r.astat = ops.1;
            r.i[0] = DATA_BASE + 0x100;
            r.i[1] = DATA_BASE + 0x200;
            r.l[0] = 0;
            r.l[1] = 0;
        };
        set(self.i.regs_mut());
        set(self.t.regs_mut());
        let ri = self.i.run(&mut self.bi, Budget::instructions(2));
        let rt = self.t.run(&mut self.bt, Budget::instructions(2));
        assert_eq!(ri, rt, "{what}: count and exit, operands {ops:x?}");
        assert_eq!(
            self.i.regs(),
            self.t.regs(),
            "{what}: registers, operands {ops:x?}"
        );
        assert_eq!(
            self.bi.read_u32(DATA_BASE + 0x200),
            self.bt.read_u32(DATA_BASE + 0x200),
            "{what}: the bundle's store, operands {ops:x?}"
        );
        if ri.1 != Exit::Budget {
            self.i.reset(CODE_BASE);
            self.t.reset(CODE_BASE);
            return false;
        }
        true
    }

    /// Instructions the pinned tier compiled as a call-out so far (0 in the other tier).
    fn callouts(&self) -> u64 {
        self.t.pin_stats().map_or(0, |s| s.insns_callout)
    }
}

/// Every `step`th word of `words`, alone (`with` None) or as slot 0 with the two slots `with`.
/// `inline(word)`: the pinned tier must compile it without a call-out. The number that did.
fn sweep(
    tier: Tier,
    words: impl Iterator<Item = u32>,
    with: Option<[u16; 2]>,
    ops: &[([u32; 8], u32)],
    inline: impl Fn(u32) -> bool,
) -> usize {
    let mut p = Pair::new(tier);
    let mut n = 0;
    for w in words {
        let mut hw = vec![(w >> 16) as u16, w as u16];
        if let Some(s) = with {
            hw[0] |= 0x0800;
            hw.extend(s);
        }
        p.load(&program(&hw));
        let before = p.callouts();
        let what = format!("{tier:?} {w:#010x} with {with:x?}");
        // A word that does not decode raises on both, whatever the operands.
        if ops.iter().all(|o| p.check(&what, o)) && inline(w) {
            assert_eq!(p.callouts(), before, "{what}: compiled with a call-out");
            n += 1;
        }
    }
    n
}

/// The bundles: two accesses, among them a load of either half of R1 and a store of R2.
const SHAPES: [Option<[u16; 2]>; 5] = [
    None,
    Some([ST, LD]),
    Some([LD_L, 0]),
    Some([LD_H, 0]),
    Some([ST, LD_L]),
];

/// The step between words: a debug build takes a sample (an odd step, so every field varies),
/// a release build many more: `cargo test --release -p cpu-bf --test half_ops`.
fn step(tier: Tier) -> usize {
    match (tier, cfg!(debug_assertions)) {
        (_, true) => 307,
        (Tier::Cranelift, false) => 37,
        (Tier::Pinned, false) => 5,
    }
}

fn op_of(w: u32) -> Option<Op> {
    let b = [(w >> 16) as u8, (w >> 24) as u8, w as u8, (w >> 8) as u8];
    decode(&b).ok().map(|i| i.slots()[0].op)
}

fn alu_sweep(his: &[u32], named: &[Op]) {
    let ops = operand_sets(4);
    for tier in tiers() {
        let mut n = 0;
        for with in SHAPES {
            for &hi in his {
                let words = (0..=0xffffu32).step_by(step(tier)).map(|lo| hi << 16 | lo);
                n += sweep(tier, words, with, &ops, |w| {
                    // Two slots that write the same half or the whole of one register stay with
                    // the interpreter.
                    with.is_none() && op_of(w).is_some_and(|o| named.contains(&o))
                });
            }
        }
        assert!(n > 0, "{tier:?}: none of {named:?} compiled");
        eprintln!("{tier:?} {named:?}: {n} words inline");
    }
}

#[test]
fn vector_abs_and_negate_match_the_interpreter() {
    alu_sweep(&[0xc406, 0xc40f], &[Op::Abs2x16, Op::Neg16Vec]);
}

#[test]
fn dual_adds_match_the_interpreter() {
    alu_sweep(&[0xc404], &[Op::AddSub32Dual]);
}

#[test]
fn half_adds_match_the_interpreter() {
    alu_sweep(&[0xc402, 0xc403, 0xc422, 0xc423], &[Op::AddSub16]);
}

#[test]
fn half_shifts_by_a_register_match_the_interpreter() {
    alu_sweep(&[0xc600], &[Op::AShift16]);
}

/// The shift by an immediate; by a register it stays with the interpreter.
#[test]
fn vector_shifts_match_the_interpreter() {
    alu_sweep(&[0xc681], &[Op::AShift16Vec]);
}

/// `A0 = Dreg` and `A1 = Dreg`, both extensions.
#[test]
fn accumulator_loads_match_the_interpreter() {
    alu_sweep(&[0xc409], &[Op::MvDregToAx]);
}

/// Dsp32Mult with P clear: every option field with the sources R3 and R1, the destinations R1
/// (the bundles' loads write a half of it) and R4. The default and T modes compile.
#[test]
fn half_multiplies_match_the_interpreter() {
    let ops = operand_sets(8);
    for tier in tiers() {
        // Bits 9 to 24 of the word but P (bit 19).
        let step = if cfg!(debug_assertions) { 7 } else { 1 };
        let words = |k: usize| {
            (0..1u32 << 16)
                .filter(|f| f & (1 << 10) == 0)
                .skip(k)
                .step_by(step)
                .flat_map(|f| [1, 4].map(|d| 0xc200_0000 | f << 9 | d << 6 | 3 << 3 | 1))
                .filter(|w| {
                    let b = [(w >> 16) as u8, (w >> 24) as u8, *w as u8, (w >> 8) as u8];
                    decode(&b).is_ok_and(|i| {
                        matches!(i.slots()[0].syntax, Syntax::Mac(m) if m.kind == MacKind::Mult16)
                    })
                })
        };
        let mut n = 0;
        for (k, with) in SHAPES.into_iter().enumerate() {
            n += sweep(tier, words(k), with, &ops, |w| {
                let mode = (w >> 21) & 15;
                let writes = (w >> 18) & 1 != 0 || (w >> 13) & 1 != 0;
                with.is_none() && matches!(mode, 0 | 2) && (w >> 20) & 1 == 0 && writes
            });
        }
        assert!(n > 0, "{tier:?}");
        eprintln!("{tier:?}: {n} half multiplies inline");
    }
}

/// `R0.H = R0.L + R5.L (NS) || R0.L = W[I0++] || NOP`: the sum from the old R0.L, then both
/// halves written, neither with the other's old value. The bundle compiles.
#[test]
fn two_slots_write_two_halves() {
    let code = program(&[0xcc22, 0x0005, 0x9c20, 0x0000]);
    let set = |r: &mut Regs| {
        r.pc = CODE_BASE;
        r.r = [0xaaaa_0011, 0, 0, 0, 0, 0xbbbb_0022, 0, 0];
        r.i[0] = DATA_BASE + 0x100;
        r.l[0] = 0;
    };
    for tier in tiers() {
        let mut p = Pair::new(tier);
        p.load(&code);
        for _ in 0..4 {
            set(p.i.regs_mut());
            set(p.t.regs_mut());
            p.i.run(&mut p.bi, Budget::instructions(2));
            p.t.run(&mut p.bt, Budget::instructions(2));
            assert_eq!(p.i.regs().r[0], 0x0033_1234, "the interpreter");
            assert_eq!(p.t.regs().r[0], 0x0033_1234, "{tier:?}");
        }
        assert_eq!(p.callouts(), 0, "{tier:?}");
    }
}
