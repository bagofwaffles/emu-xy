//! The translator's inline multiply and MAC (`docs/translator.md`,
//! "Multiply and MAC inline") against the interpreter, which still runs `exec::apply_mac` (the
//! `h_mac` reference): every Dsp32Mac and Dsp32Mult word with fixed register fields (all 2^16
//! combinations of MMOD, MM, P, W1, OP1, H01, H11, W0, OP0, H00 and H10, word bits 9 to 24, in
//! each of the two formats; MMOD 0 to 7 and MMOD 8 to 15 are two tests that run in parallel; a
//! debug build takes every eighth combination, which leaves H10, H00 and OP0's low bit clear,
//! a release build all of them), alone and as slot 0 of a bundle whose load rewrites a source; a
//! sweep of the register fields on the hot rows (the 32 x 32 Dsp32Mult rows on every MMOD);
//! each on operand sets of edge values (the fractional MIN x MIN, rounding midpoints,
//! accumulators at the 40-bit limits) and pseudo-random ones, with ASTAT.RND_MOD and the sticky flags both ways. Compared: the run's count and exit and
//! the whole register file (ASTAT included). Words that do not decode compare too (both raise
//! the same exception).
//!
//! Negative control: replacing `round_at_v`'s tie test in `emit/mac.rs` with a constant false
//! (rounding always biased) fails `every_mac_word_matches_the_interpreter` on the first
//! fractional row that rounds a midpoint.
mod harness;

use cpu_api::{Budget, Cpu, Exit, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

/// The `Dsp32Mac` (`mult` false) or `Dsp32Mult` word for the 16 option bits `f` (bits 9 to 24 of
/// the word: MMOD in 21 to 24, MM in 20) and the register fields.
fn word(mult: bool, f: u32, dst: u32, s0: u32, s1: u32) -> u32 {
    0xc000_0000 | (u32::from(mult) << 25) | (f << 9) | (dst << 6) | (s0 << 3) | s1
}

/// The program: the instruction (16-bit halfwords), then `JUMP.S 0` (to itself), so that a run of
/// two instructions executes it once and ends at the budget with the core still running.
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

/// Operand sets: (R0..R7, A0, A1, ASTAT).
fn operand_sets(n_random: usize) -> Vec<([u32; 8], u64, u64, u32)> {
    let words = [
        0u32,
        1,
        0x7fff_ffff,
        0x8000_0000,
        0x8000_8000,
        0x7fff_7fff,
        0xffff_ffff,
        0x4000_4000,
        0x0000_8000,
        0x8000_0001,
        0x4000_0001,
        0xc000_0000,
    ];
    let accs = [
        0u64,
        0x7f_ffff_ffff,
        0x80_0000_0000,
        0x00_0000_8000,
        0x00_7fff_8000,
        0xff_ffff_ffff,
        0x00_8000_0000,
        0x7f_8000_0000,
    ];
    let mut v = Vec::new();
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for k in 0..words.len() * 2 {
        let a = words[k % words.len()];
        let b = words[(k * 5 + 3) % words.len()];
        let mut r = [0u32; 8];
        for (j, e) in r.iter_mut().enumerate() {
            *e = if j % 2 == 0 { a } else { b };
        }
        let astat = if k % 2 == 0 { 0 } else { 0x0100 | 0x02aa_0000 };
        v.push((r, accs[k % accs.len()], accs[(k + 3) % accs.len()], astat));
    }
    // Midpoints: products whose discarded part is exactly half an LSB.
    v.push((
        [
            0x4000_0000,
            1,
            0x4000_0000,
            3,
            0x0000_8000,
            0x0001_0001,
            0x0002_0001,
            0x8000,
        ],
        0x8000,
        0x1_8000,
        0,
    ));
    v.push((
        [
            0x4000_0000,
            1,
            0x4000_0000,
            3,
            0x0000_8000,
            0x0001_0001,
            0x0002_0001,
            0x8000,
        ],
        0x8000,
        0x1_8000,
        0x0100,
    ));
    for _ in 0..n_random {
        let mut r = [0u32; 8];
        for e in r.iter_mut() {
            *e = xorshift(&mut x) as u32;
        }
        let a0 = xorshift(&mut x) & 0xff_ffff_ffff;
        let a1 = xorshift(&mut x) & 0xff_ffff_ffff;
        let astat = (xorshift(&mut x) as u32) & 0x030f_316f;
        v.push((r, a0, a1, astat));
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
    fn new() -> Pair {
        let mut t = Translator::new();
        t.set_tier_after(1);
        let mut p = Pair {
            i: Interp::new(),
            t,
            bi: RamBus::new(),
            bt: RamBus::new(),
        };
        p.i.reset(CODE_BASE);
        p.t.reset(CODE_BASE);
        p
    }

    /// Load `code` at CODE_BASE on both buses (the translator told it was rewritten).
    fn load(&mut self, code: &[u8]) {
        self.bi.write_mem(CODE_BASE, code);
        self.bt.write_mem(CODE_BASE, code);
        self.t.invalidate(CODE_BASE, CODE_BASE + code.len() as u32);
    }

    /// Run from CODE_BASE with the operands on both cores; panics on a difference. True when
    /// the run ended at its budget (the word executed); after any other exit (an undefined
    /// word's exception, no handler) both cores are reset, so the next run starts clean.
    fn check(&mut self, what: &str, ops: &([u32; 8], u64, u64, u32)) -> bool {
        let set = |r: &mut Regs| {
            r.pc = CODE_BASE;
            r.r = ops.0;
            r.a0 = ops.1;
            r.a1 = ops.2;
            r.astat = ops.3;
            r.i[0] = DATA_BASE + 0x100;
            r.l[0] = 0;
            r.b[0] = DATA_BASE;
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
        if ri.1 != Exit::Budget {
            self.i.reset(CODE_BASE);
            self.t.reset(CODE_BASE);
            return false;
        }
        true
    }
}

/// Every option combination of both formats with the MMOD top bit (word bit 24) `mmod_hi`, alone
/// and bundled, on `dst = R2`, sources R3 and R1 (the bundle's load writes R1, a source, so the
/// slot must read the bundle's input). Returns the programs whose word executed, per MMOD.
fn sweep(mmod_hi: u32) -> [usize; 16] {
    let ops = operand_sets(if cfg!(debug_assertions) { 2 } else { 10 });
    // A debug build compiles every eighth combination (Cranelift is slow unoptimised); the
    // release build all of them: `cargo test --release -p cpu-bf --test mac_inline`.
    let step = if cfg!(debug_assertions) { 8 } else { 1 };
    let mut p = Pair::new();
    p.bi.write_mem(DATA_BASE + 0x100, &0x8000_7fffu32.to_le_bytes());
    p.bt.write_mem(DATA_BASE + 0x100, &0x8000_7fffu32.to_le_bytes());
    let mut n = [0usize; 16];
    for mult in [false, true] {
        for f in (mmod_hi << 15..(mmod_hi + 1) << 15).step_by(step) {
            let w = word(mult, f, 2, 3, 1);
            for bundle in [false, true] {
                let code = if bundle {
                    // `r1 = [i0++]` in slot 1, NOP in slot 2.
                    let w = w | 1 << 27;
                    program(&[(w >> 16) as u16, w as u16, 0x9c01, 0x0000])
                } else {
                    program(&[(w >> 16) as u16, w as u16])
                };
                p.load(&code);
                let mut ran = false;
                for o in &ops {
                    ran |= p.check(&format!("{w:#010x} bundle {bundle}"), o);
                }
                n[(w >> 21 & 15) as usize] += usize::from(ran);
            }
        }
    }
    eprintln!(
        "MMOD {}..={}: {} programs executed (per MMOD {n:?}); translator {:?}",
        mmod_hi * 8,
        mmod_hi * 8 + 7,
        n.iter().sum::<usize>(),
        p.t.stats
    );
    n
}

/// MMOD 0 to 7 (word bit 24 clear).
#[test]
fn every_mac_word_matches_the_interpreter() {
    sweep(0);
}

/// MMOD 8 to 15 (word bit 24 set): TRADMAC's integer modes (`is`, `iss2`, `ih`, `iu`), CMPLXMAC
/// (13 to 15), and the 32-bit Dsp32Mult `m` modes. A separate test so the halves run in parallel.
#[test]
fn every_mac_word_with_mmod_8_to_15_matches_the_interpreter() {
    sweep(1);
}

/// The register fields on the rows the factory OS runs most (the `Dreg = Dreg * Dreg` modes and
/// the 16-bit MAC with a pair move): every dst/src0/src1 combination.
#[test]
fn register_fields_of_the_hot_rows_match_the_interpreter() {
    let ops = operand_sets(4);
    let mut p = Pair::new();
    let mut rows = Vec::new();
    for mmod in 0..16u32 {
        // Dsp32Mult, MM set, P clear, W0, OP1 = 01 (the 32 x 32 row).
        rows.push((true, (mmod << 12) | (1 << 11) | (1 << 7) | (1 << 4)));
        // The same with P (the 64-bit pair product).
        rows.push((
            true,
            (mmod << 12) | (1 << 11) | (1 << 10) | (1 << 7) | (1 << 4),
        ));
    }
    // A 16-bit MAC on both units with a pair move, A1 += hi * hi, A0 += lo * hi.
    rows.push((
        false,
        (1 << 10) | (1 << 9) | (1 << 7) | (1 << 6) | (1 << 5) | (1 << 4) | (1 << 2) | 1,
    ));
    for (mult, f) in rows {
        for dst in 0..8 {
            for s0 in 0..8 {
                for s1 in 0..8 {
                    let w = word(mult, f, dst, s0, s1);
                    p.load(&program(&[(w >> 16) as u16, w as u16]));
                    for o in &ops {
                        p.check(&format!("{w:#010x}"), o);
                    }
                }
            }
        }
    }
}
