//! Operations the translator compiles inline (`docs/translator.md`, "Slow operations compiled"):
//! the 16-bit shifts of Dsp32Shf and Dsp32ShfImm (AShift16 by an immediate is new; the others
//! were compiled or slow before and are swept with it), the dual 16-bit vector add and subtract
//! of Dsp32Alu (AddSubVec16, both AOPC rows, so the quad form still on the slow path is in the
//! sweep too) and `A1 = A0 = 0`, against the interpreter: every low halfword (operation, the
//! halves, the registers, the immediate or options) of each high halfword, alone, and the
//! shifts as slot 0 of the factory OS's bundle shape (a store of a D register and a load into
//! one, `[I1++] = R2 || R1 = [I0++]`), on edge and pseudo-random operands with the sticky flags
//! both ways. Compared: the run's count and exit and the whole register file (ASTAT included).
//!
//! Negative control: dropping the saturation select of `Plan::AShift16Imm` in `emit.rs` (`r`
//! instead of `select(ov, lim, r)`) fails `dsp32_shift_words_match_the_interpreter` on the first
//! `<< n (s)` that overflows.
mod harness;

use cpu_api::{Budget, Cpu, Exit, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

/// The program: the halfwords, then `JUMP.S 0` (to itself), so that a run of two instructions
/// executes the first once and ends at the budget with the core still running.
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

/// Operand sets: (R0..R7, ASTAT).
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
        0x0100_ff00,
        0x0000_ffff,
    ];
    let mut v = Vec::new();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for k in 0..words.len() * 2 {
        let mut r = [0u32; 8];
        for (j, e) in r.iter_mut().enumerate() {
            *e = words[(k + j * 3) % words.len()];
        }
        let astat = if k % 2 == 0 { 0 } else { 0x030f_316f };
        v.push((r, astat));
    }
    for _ in 0..n_random {
        let mut r = [0u32; 8];
        for e in r.iter_mut() {
            *e = xorshift(&mut x) as u32;
        }
        v.push((r, (xorshift(&mut x) as u32) & 0x030f_316f));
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
        for b in [&mut p.bi, &mut p.bt] {
            b.write_mem(DATA_BASE + 0x100, &0x8000_7fffu32.to_le_bytes());
        }
        p
    }

    fn load(&mut self, code: &[u8]) {
        self.bi.write_mem(CODE_BASE, code);
        self.bt.write_mem(CODE_BASE, code);
        self.t.invalidate(CODE_BASE, CODE_BASE + code.len() as u32);
    }

    /// Run from CODE_BASE with the operands on both cores; panics on a difference. True when
    /// the run ended at its budget (the word executed); after any other exit (an undefined
    /// word's exception, no handler) both cores are reset.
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
            "{what}: the bundle's store"
        );
        if ri.1 != Exit::Budget {
            self.i.reset(CODE_BASE);
            self.t.reset(CODE_BASE);
            return false;
        }
        true
    }
}

/// Every low halfword of each high halfword in `his`, with `ops`; `bundle` adds the store and
/// the load as slots 1 and 2. The number of programs that executed.
fn sweep(his: &[u16], bundle: bool, ops: &[([u32; 8], u32)]) -> usize {
    // Debug builds compile every 16th low halfword (Cranelift is slow unoptimised); release
    // builds all of them: `cargo test --release -p cpu-bf --test s1_ops`.
    let step = if cfg!(debug_assertions) { 16 } else { 1 };
    let mut p = Pair::new();
    let mut n = 0;
    for &hi in his {
        for lo in (0..=0xffffu32).step_by(step) {
            let code = if bundle {
                program(&[hi | 0x0800, lo as u16, 0x9e0a, 0x9c01])
            } else {
                program(&[hi, lo as u16])
            };
            p.load(&code);
            let mut ran = false;
            for o in ops {
                ran |= p.check(&format!("{hi:#06x} {lo:#06x} bundle {bundle}"), o);
            }
            n += usize::from(ran);
        }
    }
    eprintln!("{his:x?} bundle {bundle}: {n} programs executed");
    n
}

/// Dsp32Shf and Dsp32ShfImm, SOPC 0 (AShift16, LShift16) and 1 (their vector forms).
#[test]
fn dsp32_shift_words_match_the_interpreter() {
    let ops = operand_sets(if cfg!(debug_assertions) { 2 } else { 8 });
    assert!(sweep(&[0xc600, 0xc601, 0xc680, 0xc681], false, &ops) > 0);
}

/// The shifts by an immediate as slot 0 of `[I1++] = R2 || R1 = [I0++]`.
#[test]
fn dsp32_shift_bundles_match_the_interpreter() {
    let ops = operand_sets(4);
    assert!(sweep(&[0xc680], true, &ops) > 0);
}

/// Dsp32Alu AOPC 0 and 1 (AddSubVec16's dual and quad forms), both HL.
#[test]
fn dsp32_vector_add_words_match_the_interpreter() {
    let ops = operand_sets(if cfg!(debug_assertions) { 2 } else { 8 });
    assert!(sweep(&[0xc400, 0xc401, 0xc420, 0xc421], false, &ops) > 0);
}

/// `A1 = A0 = 0` and the other accumulator clears (Dsp32Alu AOPC 01000).
#[test]
fn accumulator_clears_match_the_interpreter() {
    let ops = operand_sets(2);
    assert!(sweep(&[0xc408, 0xc428], false, &ops) > 0);
}
