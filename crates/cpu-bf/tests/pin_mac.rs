//! The pinned tier's 16-bit MAC (`translate/pin/emit.rs`, `mac16_ok`) against the interpreter,
//! on the accumulator-only rows (W0 and W1 clear: `A0 += R3.L * R1.H`, both units or one, MMOD0's
//! modes, the (M) option, P either way): every option combination, alone and as slot 0 of a
//! bundle whose load rewrites a source, on operand sets of edge values (the fractional
//! MIN x MIN, accumulators at and next to the 40-bit limits, AVn/AVnS and V/VS set and clear)
//! and pseudo-random ones. Compared: the run's count and exit and the whole register file
//! (ASTAT included). The rows the tier takes must compile with no call-out (the bundled form,
//! whose call-out is counted), the others must take one.
//!
//! `flags_before_an_accumulator_only_mac_survive`: a 16-bit multiply that clears V, then the
//! accumulator-only MAC, then the block end. The MAC leaves V alone, so the multiply's V must
//! still reach ASTAT.
//!
//! Negative controls: making `flags_of` claim V for the accumulator-only row (as for the
//! register-writing rows) fails `flags_before_an_accumulator_only_mac_survive` on the first
//! multiply that clears a V set before it. Letting `mac16_ok` take the accumulator-only (IS) rows
//! too (the emitter shifts every product) fails `accumulator_only_macs_match_the_interpreter`.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

mod harness;

use cpu_api::{Budget, Cpu, Exit, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use harness::*;

/// The `Dsp32Mac` word for the 16 option bits `f` (bits 9 to 24 of the word, MM bit 20
/// included) and the register fields.
fn word(f: u32, dst: u32, s0: u32, s1: u32) -> u32 {
    0xc000_0000 | (f << 9) | (dst << 6) | (s0 << 3) | s1
}

/// The instruction (16-bit halfwords), then `JUMP.S 0` (to itself).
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

/// ASTAT: V with its copy (bit 3) and VS, AV0/AV0S/AV1/AV1S (bits 16-19), RND_MOD.
const V: u32 = (1 << 24) | (1 << 3);
const V_VS: u32 = V | (1 << 25);
const AVS: u32 = 0xf << 16;
const RND_MOD: u32 = 1 << 8;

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
        0x8000_7fff,
        0x0000_8000,
        0xffff_8001,
    ];
    let accs = [
        0u64,
        0x7f_ffff_ffff,
        0x80_0000_0000,
        0x7f_7fff_ffff,
        0x80_8000_0000,
        0x7f_8000_0001,
        0xff_ffff_ffff,
        0x00_8000_0000,
        0x00_7fff_ffff,
    ];
    let astats = [0, V_VS | AVS | RND_MOD, AVS, V_VS, V, 0x5 << 16];
    let mut v = Vec::new();
    let mut k = 0;
    for &a in &words {
        for &b in &words {
            let mut r = [0u32; 8];
            for (j, e) in r.iter_mut().enumerate() {
                *e = if j % 2 == 0 { a } else { b };
            }
            v.push((
                r,
                accs[k % accs.len()],
                accs[(k * 7 + 3) % accs.len()],
                astats[k % astats.len()],
            ));
            k += 1;
        }
    }
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..n_random {
        let mut r = [0u32; 8];
        for e in r.iter_mut() {
            *e = xorshift(&mut x) as u32;
        }
        let a0 = xorshift(&mut x) & 0xff_ffff_ffff;
        let a1 = xorshift(&mut x) & 0xff_ffff_ffff;
        let astat = (xorshift(&mut x) as u32) & 0x030f_3163;
        v.push((r, a0, a1, copies(astat)));
    }
    v
}

/// ASTAT with V_COPY and AC0_COPY equal to V and AC0, as every flag-setting instruction leaves
/// them (the pinned tier declines an entry where they differ, so the test would not reach it).
fn copies(astat: u32) -> u32 {
    let v = (astat >> 24) & 1;
    let ac0 = (astat >> 12) & 1;
    astat & !((1 << 3) | (1 << 2)) | (v << 3) | (ac0 << 2)
}

struct Pair {
    i: Interp,
    t: Translator,
    bi: RamBus,
    bt: RamBus,
}

impl Pair {
    /// The interpreter and a translator with the pinned tier on, at its default thresholds
    /// (a block runs once in tier 0, then in the tier).
    fn new() -> Pair {
        let mut t = Translator::new();
        assert!(t.set_pinned(true));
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

    /// Run `n` instructions from CODE_BASE with the operands on both cores; panics on a
    /// difference. True when the run ended at its budget; after any other exit (a word that
    /// does not decode raises, no handler) both cores are reset.
    fn check(&mut self, what: &str, ops: &([u32; 8], u64, u64, u32), n: u64) -> bool {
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
        let ri = self.i.run(&mut self.bi, Budget::instructions(n));
        let rt = self.t.run(&mut self.bt, Budget::instructions(n));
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

    /// Instructions the pinned tier has compiled as a call-out so far.
    fn insns_callout(&self) -> u64 {
        self.t.pin_stats().unwrap().insns_callout
    }
}

/// The option bits (bits 9 to 24 of the word) of an accumulator-only row: W0 and W1 clear.
fn acc_only_fields() -> impl Iterator<Item = u32> {
    (0..1u32 << 16).filter(|f| {
        let w = f << 9;
        (w >> 18) & 1 == 0 && (w >> 13) & 1 == 0 && ((w >> 16) & 3 != 3 || (w >> 11) & 3 != 3)
    })
}

/// The rows the tier compiles: the default mode, no (M) option.
fn taken(w: u32) -> bool {
    (w >> 21) & 15 == 0 && (w >> 20) & 1 == 0
}

#[test]
fn accumulator_only_macs_match_the_interpreter() {
    let ops = operand_sets(if cfg!(debug_assertions) { 2 } else { 12 });
    let mut p = Pair::new();
    let (mut inline, mut called) = (0, 0);
    // A debug build runs every row the tier takes and every seventh of the others; the release
    // build all of them: `cargo test --release -p cpu-bf --test pin_mac`.
    let step = if cfg!(debug_assertions) { 7 } else { 1 };
    for f in acc_only_fields().filter(|f| taken(f << 9) || f % step == 0) {
        // Destination fields even and odd (unread here); sources R3 and R1, R1 also the
        // bundle's load destination.
        for dst in [2, 7] {
            let w = word(f, dst, 3, 1);
            for bundle in [false, true] {
                let code = if bundle {
                    // `r1 = [i0++]` in slot 1, NOP in slot 2.
                    let w = w | 1 << 27;
                    program(&[(w >> 16) as u16, w as u16, 0x9c01, 0x0000])
                } else {
                    program(&[(w >> 16) as u16, w as u16])
                };
                p.load(&code);
                let before = p.insns_callout();
                for o in &ops {
                    // A word that does not decode raises the same exception on both, whatever
                    // the operands: one set shows it.
                    if !p.check(&format!("{w:#010x} bundle {bundle}"), o, 2) {
                        break;
                    }
                }
                if bundle {
                    let c = p.insns_callout() - before;
                    // Words the decoder refuses raise on both cores; only the ones that run
                    // are counted (an illegal mode never compiles).
                    if taken(w) {
                        assert_eq!(c, 0, "{w:#010x}: compiled with a call-out");
                        inline += 1;
                    } else if c > 0 {
                        called += 1;
                    }
                }
            }
        }
    }
    let st = p.t.pin_stats().unwrap();
    assert!(st.entries_fast + st.entries_precise > 0);
    assert!(inline > 0 && called > 0);
    eprintln!("accumulator-only: {inline} bundles inline, {called} through a call-out; {st:?}");
}

/// Every register field of the hot accumulator-only rows: `A0 += lo * lo` and the dual
/// `A1 += hi * hi, A0 += lo * hi`.
#[test]
fn register_fields_of_accumulator_only_rows_match_the_interpreter() {
    let ops = operand_sets(4);
    let mut p = Pair::new();
    // OP0 = 01 (`+=`), OP1 = 11 (unit 1 off).
    let single = (3 << 7) | (1 << 2);
    // OP1 = 01, H01, H11; OP0 = 01, H10.
    let dual = (1 << 7) | (1 << 6) | (1 << 5) | (1 << 2) | 1;
    for f in [single, dual] {
        for dst in 0..8 {
            for s0 in 0..8 {
                for s1 in 0..8 {
                    let w = word(f, dst, s0, s1);
                    p.load(&program(&[(w >> 16) as u16, w as u16]));
                    for o in &ops {
                        assert!(p.check(&format!("{w:#010x}"), o, 2));
                    }
                }
            }
        }
    }
}

/// `R2 = R3.L * R1.L (IS)` (clears V), `A0 += R3.L * R1.L` (W0/W1 clear, P clear), then
/// `JUMP.S 0`: the multiply's V must reach ASTAT through the MAC, which leaves V alone.
#[test]
fn flags_before_an_accumulator_only_mac_survive() {
    let mac = word((3 << 7) | (1 << 2), 0, 3, 1);
    let mut p = Pair::new();
    p.load(&program(&[0xc308, 0x2099, (mac >> 16) as u16, mac as u16]));
    let mut before = p.insns_callout();
    for (a, b) in [(0x8000u32, 0x8000u32), (0x8000, 0x7fff), (1, 2), (0, 0)] {
        for astat in [0, V_VS, AVS, V] {
            let mut r = [0u32; 8];
            r[3] = a;
            r[1] = b;
            let ops = (r, 0x7f_ffff_ffff, 0, astat);
            let what = format!("{a:#x} * {b:#x}, astat {astat:#x}");
            assert!(p.check(&what, &ops, 3));
            assert!(p.check(&what, &ops, 2));
        }
        assert_eq!(
            p.insns_callout(),
            before,
            "the block compiled with a call-out"
        );
        before = p.insns_callout();
    }
    let st = p.t.pin_stats().unwrap();
    assert!(st.entries_fast > 0 && st.declines == 0, "{st:?}");
}
