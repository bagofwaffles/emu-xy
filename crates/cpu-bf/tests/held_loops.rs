//! The one-instruction multiply loops the pinned tier runs with their state in host registers
//! (`pin/emit/held.rs`): random 16-bit multiplies into one or both accumulators, with one or two
//! word loads through circular and plain pointers, looped 0 to 200 times over priced and unpriced
//! memory, with sums that pass 32 and 40 bits, from accumulators at the edges, stopped by budgets
//! and interrupts at any pass, some running off the end of the memory. After every run the count,
//! the exit and the registers are the interpreter's; with a timing model, whose block prices the
//! interpreter does not have, tier 0's.
mod harness;

use cpu_api::{Budget, Cpu, Exit, Ivg, Regs};
use cpu_bf::interp::Interp;
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;

const HANDLER: u32 = CODE_BASE + 0x8000;
/// The exception handler, which waits too.
const FAULT: u32 = CODE_BASE + 0x8100;
/// After the loop, where the program waits.
const END: u32 = CODE_BASE + 12;

/// SplitMix64 (Steele, Lea and Flood, 2014).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u64) as usize]
    }
}

/// `LSETUP (top, top) LC0 = P1; top: MAC || load || load; JUMP 0`, with the pointers' numbers.
struct Loop {
    code: Vec<u16>,
    /// The index register and its modifier register, if a load has them.
    rings: Vec<(usize, Option<usize>)>,
    /// The pointer registers.
    ptrs: Vec<usize>,
}

fn a_loop(r: &mut Rng) -> Loop {
    // The options: each unit adds, subtracts or (one of them) rests; the halves; the results.
    let ops = r.pick(&[
        (1, 1),
        (1, 1),
        (1, 2),
        (2, 1),
        (2, 2),
        (3, 1),
        (1, 3),
        (3, 2),
    ]);
    let (w1, w0) = (
        u32::from(ops.0 != 3 && r.below(4) != 0),
        u32::from(ops.1 != 3 && r.below(4) != 0),
    );
    let halves = r.below(16) as u32;
    // The sources, mostly what the loads load; the results elsewhere, or now and then on them.
    let (s0, s1) = r.pick(&[(5, 4), (4, 5), (5, 5), (4, 3), (0, 1)]);
    let dst = r.pick(&[2, 2, 6, 6, 0, 4]);
    let w = 0xc800_0000
        | 1 << 19
        | w1 << 18
        | ops.0 << 16
        | (halves >> 2) << 14
        | w0 << 13
        | ops.1 << 11
        | (halves & 3) << 9
        | dst << 6
        | s0 << 3
        | s1;
    let mut l = Loop {
        code: vec![0xe0a2, 0x1002],
        rings: Vec::new(),
        ptrs: Vec::new(),
    };
    l.code.extend([(w >> 16) as u16, w as u16]);
    let mut slots = Vec::new();
    let i = r.below(4) as usize;
    let ring = |l: &mut Loop, r: &mut Rng, i: usize, d: u16| {
        let m = r.below(4) as usize;
        // R = [I ++ M], [I++] or [I--]
        let aop = r.pick(&[3, 3, 3, 0, 1]);
        l.rings.push((i, (aop == 3).then_some(m)));
        let m = if aop == 3 { m as u16 } else { 0 };
        0x9c00 | aop << 7 | m << 5 | (i as u16) << 3 | d
    };
    let plain = |l: &mut Loop, r: &mut Rng, d: u16| {
        // R = [P++], [P--], W[P++] (Z) or (X)
        let p = 2 + r.below(4) as usize;
        l.ptrs.push(p);
        r.pick(&[0x9000, 0x9000, 0x9080, 0x9400, 0x9440]) | (p as u16) << 3 | d
    };
    let (a, b) = r.pick(&[(4, 5), (5, 4), (4, 5), (3, 4)]);
    match r.below(6) {
        // Two index registers (the second slot takes the forms without a modifier only)
        0 => {
            slots.push(ring(&mut l, r, i, a));
            let j = (i + 1) % 4;
            l.rings.push((j, None));
            slots.push(0x9c00 | (j as u16) << 3 | b);
        }
        1 => slots.push(ring(&mut l, r, i, a)),
        2 => slots.push(plain(&mut l, r, a)),
        _ => {
            slots.push(plain(&mut l, r, a));
            slots.push(ring(&mut l, r, i, b));
        }
    }
    slots.resize(2, 0);
    l.code.extend(slots);
    l.code.push(0x2000);
    l
}

/// The registers of one go at the loop.
fn go(g: &mut Regs, l: &Loop, faults: bool, seed: u64) {
    let r = &mut Rng(seed);
    // In the middle of a region: 200 passes of any step stay inside.
    let place = |r: &mut Rng| {
        let base = r.pick(&[DATA_BASE, L2_BASE]);
        let len = if base == L2_BASE { L2_LEN } else { DATA_LEN };
        match r.below(12) {
            // Off the end of the region soon
            0 if faults => base + len - 4 * r.below(40) as u32,
            _ => base + 0x3400 + 4 * r.below(0x1b00 / 4) as u32,
        }
    };
    for x in g.r.iter_mut() {
        *x = r.pick(&[0, 0x7fff_7fff, 0x8000_8000, 0x0123_ff00]) ^ (r.below(256) as u32);
    }
    g.p[1] = r.pick(&[
        0, 1, 2, 3, 4, 7, 15, 15, 16, 40, 64, 129, 130, 131, 132, 200,
    ]);
    for &p in &l.ptrs {
        g.p[p] = place(r);
    }
    for &(i, m) in &l.rings {
        let at = place(r);
        g.i[i] = at;
        g.l[i] = r.pick(&[0, 0, 32, 60, 64, 256, 0x1000]);
        g.b[i] = at - 4 * r.below(u64::from(g.l[i] / 4).max(1)) as u32;
        if let Some(m) = m {
            g.m[m] = r.pick(&[
                4,
                4,
                4,
                -4i32 as u32,
                8,
                -12i32 as u32,
                0,
                32,
                -64i32 as u32,
            ]);
        }
    }
    for a in [&mut g.a0, &mut g.a1] {
        let edge = r.pick(&[
            0i64,
            0,
            1 << 31,
            -(1 << 31),
            1 << 37,
            -(1 << 37),
            (1 << 39) - 1,
        ]);
        let v = edge + r.pick(&[-1, 0, 1, 0x1234_5678, -0x1234_5678]);
        *a = v as u64 & 0xff_ffff_ffff;
    }
    // The flags a multiply changes or keeps: V and VS, AV0 to AV1S, AZ, AN, AC0.
    // AC0 and V with their copies: the pinned tier leaves an ASTAT where they differ to Cranelift.
    g.astat = r.next() as u32 & 0x030f_1003;
    g.astat |= g.astat >> 10 & 1 << 2 | g.astat >> 21 & 1 << 3;
    // Out of the exception handler, if the last go ended there.
    g.ipend = 1 << 15;
    g.pc = CODE_BASE;
}

fn bus(l: &Loop, seed: u64) -> RamBus {
    let r = &mut Rng(seed ^ 0xda7a);
    let mut b = RamBus::new();
    b.windows = true;
    let bytes = |c: &[u16]| c.iter().flat_map(|p| p.to_le_bytes()).collect::<Vec<u8>>();
    b.write_mem(CODE_BASE, &bytes(&l.code));
    // P0 += 1; RTI
    b.write_mem(HANDLER, &bytes(&[0x6c08, 0x0011]));
    b.write_mem(FAULT, &bytes(&[0x2000]));
    for (base, len) in [(DATA_BASE, DATA_LEN), (L2_BASE, L2_LEN)] {
        let mut v = Vec::new();
        for k in 0..len / 4 {
            // Any from 0x4000, the edges from 0x4800, small elsewhere.
            let w = match k * 4 {
                0x4000..0x4800 => r.next() as u32,
                0x4800..0x5000 => r.pick(&[0x7fff_7fff, 0x8000_8000, 0x8000_7fff]),
                _ => r.next() as u32 & 0x00ff_00ff,
            };
            v.extend(w.to_le_bytes());
        }
        b.write_mem(base, &v);
    }
    b
}

fn start(g: &mut Regs) {
    g.imask |= 1 << 11;
    g.syscfg |= 2;
}

fn translator(pinned: bool, after: u32, timed: bool) -> Option<Translator> {
    let mut t = Translator::new();
    t.set_tier_after(after);
    if t.set_pinned(pinned) != pinned && pinned {
        return None;
    }
    if timed {
        let mut c = TimingConfig::new();
        c.block_mode = true;
        t.keep_timing_model(c);
    }
    t.reset(CODE_BASE);
    if timed {
        // L2 cacheable, so that its lines have prices (`wl_cacheable.inc`): L1DM_DCPLB_DFLT, and
        // ENCPLB in L1DM_DCTL.
        let mmu = t.interp_mut().mmu_mut();
        mmu.write(0x1fc0_0010, 0xff1);
        mmu.write(0x1fc0_0004, 2);
    }
    t.interp_mut().cec_mut().evt[11] = HANDLER;
    t.interp_mut().cec_mut().evt[3] = FAULT;
    start(t.regs_mut());
    Some(t)
}

#[derive(Default, Debug)]
struct Met {
    ended: u64,
    /// Runs that stopped with passes left.
    inside: u64,
    faults: u64,
    interrupts: u64,
    /// Ends with V set, and with VS set and V clear.
    v: [u64; 2],
}

fn side_by_side(
    what: &str,
    l: &Loop,
    (seed, faults): (u64, bool),
    mut a: Box<dyn Cpu>,
    mut b: Box<dyn Cpu>,
) -> Met {
    let mut met = Met::default();
    let (mut ba, mut bb) = (bus(l, seed), bus(l, seed));
    let r = &mut Rng(seed ^ 0xb0d6);
    for k in 0..60u64 {
        go(a.regs_mut(), l, faults, seed << 8 | k);
        go(b.regs_mut(), l, faults, seed << 8 | k);
        // Whole, in random parts, or a cycle more each time.
        let how = r.below(3);
        for n in 0..400u64 {
            if r.below(60) == 0 {
                a.raise(Ivg::SEC);
                b.raise(Ivg::SEC);
            }
            let c = match how {
                0 => 5000,
                1 => 1 + r.below(120),
                _ => 1 + n % 50,
            };
            let c = Budget::cycles(c).with_overrun(r.pick(&[0, 0, 3, 40]));
            let (x, y) = (a.run(&mut ba, c), b.run(&mut bb, c));
            assert_eq!(x, y, "{what}: go {k}, run {n} of {c:?}");
            let (mut ga, mut gb) = (a.regs().clone(), b.regs().clone());
            if ga.ilat & 1 << 3 != 0 {
                // An exception yet to be taken: RETX has the address, PC may be behind it.
                (ga.pc, gb.pc) = (0, 0);
            }
            assert_eq!(ga, gb, "{what}: go {k}, run {n} of {c:?}");
            let g = a.regs();
            met.inside += u64::from(g.lc[0] > 0 && g.lc[0] < g.p[1]);
            assert!(!matches!(x.1, Exit::Fault { .. }), "{what}: {x:?}");
            if g.pc == FAULT {
                met.faults += 1;
                break;
            }
            if g.pc == END {
                met.ended += 1;
                match g.astat >> 24 & 3 {
                    1 | 3 => met.v[0] += 1,
                    2 => met.v[1] += 1,
                    _ => {}
                }
                break;
            }
        }
    }
    met.interrupts += u64::from(a.regs().p[0]);
    met
}

fn all(timed: bool, seeds: std::ops::Range<u64>) {
    let mut met = Met::default();
    for seed in seeds {
        let l = a_loop(&mut Rng(seed));
        let first: Box<dyn Cpu> = if timed {
            Box::new(translator(false, u32::MAX, true).unwrap())
        } else {
            let mut i = Interp::new();
            i.reset(CODE_BASE);
            i.cec_mut().evt[11] = HANDLER;
            i.cec_mut().evt[3] = FAULT;
            start(i.regs_mut());
            Box::new(i)
        };
        let Some(t) = translator(true, 1, timed) else {
            return;
        };
        let what = format!("seed {seed} timed {timed} {:04x?}", l.code);
        let m = side_by_side(&what, &l, (seed, !timed), first, Box::new(t));
        met.ended += m.ended;
        met.inside += m.inside;
        met.faults += m.faults;
        met.interrupts += m.interrupts;
        (0..2).for_each(|k| met.v[k] += m.v[k]);
    }
    eprintln!("{met:?}");
    // (The tiers price a bundle whose second load faults differently, by a cycle.)
    assert!(met.ended > 1000 && (timed || met.faults > 100), "{met:?}");
    assert!(met.interrupts > 100, "{met:?}");
    assert!(met.inside > 10_000, "{met:?}");
    assert!(met.v.iter().all(|&n| n > 50), "{met:?}");
}

fn seeds() -> u64 {
    std::env::var("EMU_XY_SEEDS").map_or(300, |v| v.parse().unwrap())
}

#[test]
fn multiply_loops_are_the_interpreters() {
    all(false, 0..seeds());
}

#[test]
fn multiply_loops_cost_what_they_do_in_tier_0() {
    all(true, 0..seeds());
}

/// Every pass adds (or takes off) the largest product there is, 2^31, from an accumulator at the
/// edge of what the held form takes: loops long enough to leave the 40 bits saturate where the
/// interpreter's do.
#[test]
fn long_loops_of_the_largest_products_saturate() {
    let mut saturated = 0;
    for op in [1u32, 2] {
        // A1 += R5.L * R4.L, A0 += R5.L * R4.L || R4 = [P3++] || R5 = [I0 ++ M0]
        let w = 0xc800_0000u32
            | 1 << 19
            | 1 << 18
            | op << 16
            | 1 << 13
            | op << 11
            | 2 << 6
            | 5 << 3
            | 4;
        let l = Loop {
            code: vec![
                0xe0a2,
                0x1002,
                (w >> 16) as u16,
                w as u16,
                0x901c,
                0x9d85,
                0x2000,
            ],
            rings: vec![(0, Some(0))],
            ptrs: vec![3],
        };
        let mut i = Interp::new();
        i.reset(CODE_BASE);
        start(i.regs_mut());
        let Some(mut t) = translator(true, 1, false) else {
            return;
        };
        let (mut bi, mut bt) = (bus(&l, 0), bus(&l, 0));
        for b in [&mut bi, &mut bt] {
            b.write_mem(DATA_BASE, &0x8000_8000u32.to_le_bytes().repeat(0x1000));
        }
        for n in [100u32, 130, 131, 190, 191, 192, 193, 194, 200, 1000] {
            for g in [i.regs_mut(), t.regs_mut()] {
                g.p[1] = n;
                g.p[3] = DATA_BASE;
                (g.i[0], g.m[0], g.l[0], g.b[0]) = (DATA_BASE, 4, 64, DATA_BASE);
                (g.r[4], g.r[5]) = (0x8000_8000, 0x8000_8000);
                let a = (1i64 << 37) - 1;
                (g.a0, g.a1) = if op == 1 {
                    (a as u64, a as u64)
                } else {
                    (!a as u64 & 0xff_ffff_ffff, !a as u64 & 0xff_ffff_ffff)
                };
                g.astat = 0;
                g.pc = CODE_BASE;
            }
            let c = Budget::cycles(1 + u64::from(n));
            assert_eq!(i.run(&mut bi, c), t.run(&mut bt, c), "{op} {n}");
            assert_eq!(i.regs(), t.regs(), "{op} {n}");
            // AV0S
            saturated += i.regs().astat >> 17 & 1;
        }
    }
    // From 193 passes on.
    assert_eq!(saturated, 8);
}
