//! `LSETUP`, `LSETUPZ` and `LSETUPLEZ` in translated code (`plan::Skip`): random programs of
//! loops, set up with every form and with counts of 0, 1, 2, more, very many and below zero, against
//! the interpreter. Loops nest, share a bottom, end their bodies in instructions of 2, 4 and 8
//! bytes (a skip goes on after it), sit at another loop's bottom, are left by a branch, and have
//! their bottom rewritten by one of another length. After every run the count, the exit and the
//! registers with CYCLES are the interpreter's in every tier; with a timing model, whose block
//! prices the interpreter does not have, they are the first tier's (tier 0).
mod harness;

use cpu_api::{Budget, Cpu, Exit, Ivg, Regs};
use cpu_bf::decode::parcel_len;
use cpu_bf::interp::Interp;
use cpu_bf::timing::{CalibrationStatus, RuleId, TimingConfig};
use cpu_bf::translate::Translator;
use harness::*;

const HANDLER: u32 = CODE_BASE + 0x8000;
/// Where the programs keep the loops' counts, and the bottoms they write.
const COUNTS: u32 = DATA_BASE + 0x100;
const NOP: u16 = 0x0000;

/// SplitMix64 (Steele, Lea and Flood, 2014).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u64) as usize]
    }
}

/// The set-ups with a count register.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Plain,
    Z,
    Lez,
}

/// `<form> (top, bottom) LCunit = Pp`, or `Pp >> 1`; `top` and `bottom` in parcels from it.
fn lsetup(form: Form, half: bool, unit: u16, p: u16, top: usize, bottom: usize) -> [u16; 2] {
    let lop = match form {
        Form::Plain => 0,
        Form::Z => 1,
        Form::Lez => 2,
    };
    let rop = if half { 3 } else { 1 };
    [
        0xe080 | rop << 5 | unit << 4 | top as u16,
        p << 12 | lop << 10 | bottom as u16,
    ]
}

/// `Pp = [P5 + 4 * k]`
fn load_p(p: u16, k: u16) -> u16 {
    0xac00 | k << 6 | 5 << 3 | p
}

/// `Rr += v`, 7 bits.
fn add(r: u16, v: u16) -> u16 {
    0x6400 | (v & 127) << 3 | r
}

/// An instruction of 2, 4 or 8 bytes that leaves its mark in R0 to R3.
fn mark(r: &mut Rng) -> Vec<u16> {
    let (k, v) = (r.below(4) as u16, r.below(128) as u16);
    match r.below(4) {
        0 | 1 => vec![add(k, v)],
        // Rk = v << 5 (X), 16 bits
        2 => vec![0xe120 | k, v << 5],
        // A bundle: R2 = R3 + R1, NOP, NOP
        _ => vec![0xcc04, 0x0419, NOP, NOP],
    }
}

/// Counts that end soon, and ones below zero: `LSETUPLEZ` skips those, and for the others they are
/// too many to end, so that loop is left by a branch.
const COUNT: [u32; 12] = [
    0,
    0,
    1,
    1,
    2,
    3,
    5,
    9,
    0,
    u32::MAX,
    0x8000_0000,
    0xffff_fff0,
];

#[derive(Default)]
struct Program {
    code: Vec<u16>,
    /// The counts are [`COUNT`]; how many loops skip, end and are left.
    kinds: [u64; 3],
    /// The bottoms (parcels from the start) but those that are a set-up.
    bottoms: Vec<usize>,
}

impl Program {
    /// A loop on unit `unit`; with unit 1, perhaps one of unit 0 inside. Its set-up and its bottom.
    fn hold(&mut self, r: &mut Rng, unit: u16) -> (usize, usize) {
        let form = r.pick(&[Form::Plain, Form::Z, Form::Z, Form::Lez, Form::Lez]);
        let half = r.below(4) == 0;
        let k = r.below(COUNT.len() as u64) as usize;
        let count = COUNT[k] >> u32::from(half);
        let skips = match form {
            Form::Plain => false,
            Form::Z => count == 0,
            Form::Lez => count as i32 <= 0,
        };
        let endless = !skips && count > 1000;
        self.kinds[if skips { 0 } else { 1 + usize::from(endless) }] += 1;
        let p = 1 + unit;
        // The passes an endless loop makes.
        let left = 4 + 2 * unit;
        self.code.push(load_p(p, k as u16));
        if endless {
            self.code.push(0x6000 | 3 << 3 | left);
        }
        let at = self.code.len();
        self.code.extend([0, 0]);
        for _ in 0..r.below(3) * r.below(2) {
            self.code.extend(mark(r));
        }
        let top = self.code.len();
        let mut leave = None;
        if endless {
            // Rn += -1; CC = Rn == 0; IF CC JUMP out
            self.code.extend([add(left, 127), 0x0c00 | left]);
            leave = Some(self.code.len());
            self.code.push(0);
        }
        for _ in 0..r.below(4) {
            self.code.extend(mark(r));
        }
        let mut bottom = None;
        if unit == 1 && r.below(3) != 0 {
            let inner = self.hold(r, 0);
            // The same bottom, or the inner loop's set-up, or neither.
            bottom = r.pick(&[Some(inner.1), Some(inner.0), None]);
        }
        let bottom = bottom.unwrap_or_else(|| {
            let k = self.code.len();
            self.code.extend(mark(r));
            self.bottoms.push(k);
            k
        });
        // Without a start address the top is the next instruction.
        let near = top == at + 2 && r.below(2) == 0;
        let soff = if near { 0 } else { top - at };
        let l = lsetup(form, half, unit, p, soff, bottom - at);
        self.code[at..at + 2].copy_from_slice(&l);
        if let Some(b) = leave {
            self.code[b] = 0x1800 | (self.code.len() - b) as u16;
        }
        (at, bottom)
    }
}

fn program(r: &mut Rng) -> Program {
    let mut p = Program::default();
    for _ in 0..2 + r.below(6) {
        for _ in 0..r.below(3) {
            let m = mark(r);
            p.code.extend(m);
        }
        let unit = r.below(2) as u16;
        p.hold(r, unit);
    }
    // R5 = CYCLES
    p.code.push(0x31ae);
    let back = -(p.code.len() as i32);
    p.code.push(0x2000 | (back as u16 & 0xfff));
    p
}

fn bytes(code: &[u16]) -> Vec<u8> {
    code.iter().flat_map(|p| p.to_le_bytes()).collect()
}

fn bus(p: &Program) -> RamBus {
    let mut b = RamBus::new();
    b.windows = true;
    b.write_mem(CODE_BASE, &bytes(&p.code));
    // R7 += 1; RTI
    b.write_mem(HANDLER, &bytes(&[add(7, 1), 0x0011]));
    for (k, c) in COUNT.iter().enumerate() {
        b.write_mem(COUNTS + 4 * k as u32, &c.to_le_bytes());
    }
    b
}

fn start(g: &mut Regs) {
    g.ipend = 1 << 15;
    g.imask |= 1 << 11;
    g.syscfg |= 2;
    g.p[5] = COUNTS;
    g.r = [0; 8];
}

#[derive(Clone, Copy, Debug)]
enum Tier {
    Zero,
    Cranelift,
    Pinned,
    /// Pinned blocks with every instruction handed to the interpreter that can be.
    CallOuts,
}

/// `timed`: with a timing model, a skip costing what is given if anything is.
fn translator(tier: Tier, after: u32, timed: Option<Option<u32>>) -> Option<Translator> {
    let mut t = Translator::new();
    t.set_tier_after(if matches!(tier, Tier::Zero) {
        u32::MAX
    } else {
        after
    });
    t.set_single_after(2);
    let pinned = matches!(tier, Tier::Pinned | Tier::CallOuts);
    if t.set_pinned(pinned) != pinned && pinned {
        return None;
    }
    if matches!(tier, Tier::CallOuts) {
        t.set_pin_callouts(true);
    }
    if let Some(skip) = timed {
        let mut c = TimingConfig::new();
        c.block_mode = true;
        if let Some(v) = skip {
            c.set_override(RuleId::LoopSkip, v, CalibrationStatus::Unknown);
        }
        t.keep_timing_model(c);
    }
    t.reset(CODE_BASE);
    t.interp_mut().cec_mut().evt[11] = HANDLER;
    start(t.regs_mut());
    Some(t)
}

/// What the runs met: interrupts, bottoms rewritten.
#[derive(Default, Debug)]
struct Met {
    interrupts: u64,
    rewritten: u64,
    runs: u64,
    kinds: [u64; 3],
}

/// The runs of one program: `cores` side by side, each compared with the first.
fn side_by_side(what: &str, p: &Program, cores: &mut [(String, Box<dyn Cpu>)], r: &mut Rng) -> Met {
    let mut met = Met::default();
    let mut buses: Vec<RamBus> = cores.iter().map(|_| bus(p)).collect();
    // Every budget up to a pass of the program or so, one after the other, in half of them.
    let sweep = r.below(2) == 0;
    for k in 0..500u64 {
        if r.below(20) == 0 {
            cores.iter_mut().for_each(|(_, c)| c.raise(Ivg::SEC));
        }
        if r.below(25) == 0 {
            // A loop's bottom becomes shorter, or what it was again, in as many bytes: a skip then
            // goes elsewhere. A write from outside (a DMA) tells the core.
            let k = r.pick(&p.bottoms);
            let at = CODE_BASE + 2 * k as u32;
            let n = usize::from(parcel_len(p.code[k])) / 2;
            let shorter = [add(1, 3), add(2, 6), add(3, 7), NOP];
            let was = &p.code[k..k + n];
            let now = if buses[0].read_u16(at) == was[0] {
                &shorter[..n]
            } else {
                was
            };
            let pc = cores[0].1.regs().pc;
            if !(at..at + 8).contains(&pc) {
                for ((_, c), b) in cores.iter_mut().zip(&mut buses) {
                    b.write_mem(at, &bytes(now));
                    c.invalidate(at, at + 2 * n as u32);
                }
                met.rewritten += u64::from(n > 1);
            }
        }
        let cycles = if sweep {
            1 + k % 90
        } else {
            let most = r.pick(&[4, 30, 300, 3000]);
            1 + r.below(most)
        };
        let overrun = r.pick(&[0, 0, 5, 20, 100]);
        let b = Budget::cycles(cycles).with_overrun(overrun);
        let mut want: Option<((u64, Exit), Regs)> = None;
        for ((name, c), bus) in cores.iter_mut().zip(&mut buses) {
            let got = (c.run(bus, b), c.regs().clone());
            match &want {
                None => want = Some(got),
                Some(w) => assert_eq!(*w, got, "{what} {name}: run {k} of {cycles}+{overrun}"),
            }
        }
        met.runs += 1;
    }
    met.interrupts += u64::from(cores[0].1.regs().r[7]);
    met
}

fn seeds() -> u64 {
    std::env::var("EMU_XY_SEEDS").map_or(30, |v| v.parse().unwrap())
}

#[test]
fn loops_run_and_are_skipped_as_the_interpreter_does() {
    let mut met = Met::default();
    for seed in 0..seeds() {
        let mut r = Rng(seed);
        let p = program(&mut r);
        let mut i = Interp::new();
        i.reset(CODE_BASE);
        i.cec_mut().evt[11] = HANDLER;
        start(i.regs_mut());
        let mut cores: Vec<(String, Box<dyn Cpu>)> = vec![("interpreter".into(), Box::new(i))];
        for tier in [Tier::Zero, Tier::Cranelift, Tier::Pinned, Tier::CallOuts] {
            if let Some(t) = translator(tier, 1 + (seed % 3) as u32, None) {
                cores.push((format!("{tier:?}"), Box::new(t)));
            }
        }
        let m = side_by_side(&format!("seed {seed}"), &p, &mut cores, &mut r);
        met.interrupts += m.interrupts;
        met.rewritten += m.rewritten;
        met.runs += m.runs;
        (0..3).for_each(|k| met.kinds[k] += p.kinds[k]);
    }
    eprintln!("{met:?}");
    assert!(met.interrupts > 100 && met.rewritten > 150, "{met:?}");
    assert!(met.kinds.iter().all(|&n| n > 20), "{met:?}");
}

#[test]
fn loops_cost_the_same_in_every_tier() {
    for seed in 0..seeds() {
        let mut r = Rng(seed ^ 0x5eed);
        let p = program(&mut r);
        let mut cores: Vec<(String, Box<dyn Cpu>)> = Vec::new();
        // A skip has no price of its own yet (LOOP-SKIP): with one the tiers that compile it
        // charge it. A pinned call-out does not, and with the exact data-side pricing the
        // set-ups that skip are call-outs.
        let skip = (seed % 2 == 1 && !cfg!(feature = "timing-data")).then_some(7);
        for tier in [Tier::Zero, Tier::Cranelift, Tier::Pinned, Tier::CallOuts] {
            if skip.is_some() && matches!(tier, Tier::CallOuts) {
                continue;
            }
            if let Some(t) = translator(tier, 1 + (seed % 3) as u32, Some(skip)) {
                cores.push((format!("{tier:?}"), Box::new(t)));
            }
        }
        side_by_side(&format!("seed {seed} timed"), &p, &mut cores, &mut r);
    }
}

/// A set-up near the end of a page, `LSETUPZ` with a count of 0, whose bottom is in the next page
/// and never runs: the last two bytes of a 64-byte granule no block covers (`PageBlocks`). After it
/// R1 += 1; R2 += 1; and back to parcel 100: the bottom of 2 bytes, or of 4 taking in the first of
/// them.
const SET: usize = 0xff8 / 2;
const BOTTOM: usize = 0x103e / 2;

fn far(head: &[u16]) -> Program {
    let mut code = vec![NOP; BOTTOM + 8];
    code[0] = 0x2000 | 100;
    code[100..100 + head.len()].copy_from_slice(head);
    let at = 100 + head.len();
    code[at] = 0x2000 | (SET - at) as u16;
    code[SET..SET + 2].copy_from_slice(&lsetup(Form::Z, false, 0, 1, 2, BOTTOM - SET));
    code[BOTTOM..BOTTOM + 4].copy_from_slice(&[add(0, 1), add(1, 1), add(2, 1), 0x31ae]);
    code[BOTTOM + 4] = 0x2000 | ((100 - (BOTTOM as i32 + 4)) as u16 & 0xfff);
    Program {
        code,
        ..Program::default()
    }
}

/// R3 holds the first parcel of a 2-byte instruction, R6 what makes a 4-byte one's of it.
fn far_regs(g: &mut Regs) {
    start(g);
    g.p[1] = 0;
    g.p[4] = CODE_BASE + 2 * BOTTOM as u32;
    g.r[3] = u32::from(add(0, 1));
    g.r[6] = u32::from(add(0, 1) ^ 0xe120);
}

/// W[P4] = R3
const PATCH: u16 = 0x9700 | 4 << 3 | 3;

/// The skip goes where the code at the bottom says, whoever writes it: here the program, before
/// each time it comes to the set-up. With a code cache a block goes by where its skip goes too.
#[test]
fn a_store_into_the_bottom_moves_the_skip() {
    // R3 = R3 ^ R6; W[P4] = R3
    let p = far(&[0x58f3, PATCH]);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cpu-bf-loop-skip-{}", std::process::id()));
    for tier in [Tier::Zero, Tier::Cranelift, Tier::Pinned, Tier::CallOuts] {
        for (after, cache) in [(1, false), (5, false), (1, true), (1, true)] {
            // The code cache is for AArch64 hosts only.
            if cache && !cfg!(target_arch = "aarch64") {
                continue;
            }
            let Some(mut t) = translator(tier, after, None) else {
                continue;
            };
            if cache {
                t.set_code_cache(&dir, "loop").unwrap();
            }
            far_regs(t.regs_mut());
            let mut i = Interp::new();
            i.reset(CODE_BASE);
            far_regs(i.regs_mut());
            let (mut bt, mut bi) = (bus(&p), bus(&p));
            for k in 0..400 {
                let b = Budget::cycles(1 + k % 37);
                let (x, y) = (i.run(&mut bi, b), t.run(&mut bt, b));
                assert_eq!(x, y, "{tier:?} {after}: run {k}");
                assert_eq!(i.regs(), t.regs(), "{tier:?} {after}: run {k}");
            }
            let g = i.regs();
            assert!(
                g.r[1] > 100 && g.r[2] >= 2 * g.r[1] - 2,
                "both lengths: {:?}",
                g.r
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bottom is watched from the time the set-up is translated, though nothing else in its page
/// is code yet: an interrupt between the set-up and what comes after the loop has it rewritten by
/// a handler whose stores there were direct until then.
#[test]
fn a_bottom_is_watched_as_soon_as_the_set_up_is_translated() {
    let mut p = far(&[]);
    let handler = [PATCH, add(7, 1), 0x0011];
    p.code.resize((HANDLER - CODE_BASE) as usize / 2 + 3, NOP);
    for tier in [Tier::Zero, Tier::Cranelift, Tier::Pinned, Tier::CallOuts] {
        let Some(mut t) = translator(tier, 1, None) else {
            continue;
        };
        far_regs(t.regs_mut());
        let mut b = bus(&p);
        b.write_mem(HANDLER, &bytes(&handler));
        let until = |t: &mut Translator, b: &mut RamBus, done: &dyn Fn(&Regs) -> bool| {
            for _ in 0..200 {
                if done(t.regs()) {
                    return;
                }
                t.run(b, Budget::cycles(1).with_overrun(20));
            }
            panic!("{tier:?}: at {:#x}", t.regs().pc);
        };
        // The handler's store, twice: the second is direct.
        for k in 1..3 {
            t.raise(Ivg::SEC);
            until(&mut t, &mut b, &|g| g.r[7] == k && g.ipend == 1 << 15);
        }
        let after = CODE_BASE + 2 * (BOTTOM as u32 + 1);
        assert!(t.regs().pc < CODE_BASE + 2 * SET as u32);
        until(&mut t, &mut b, &|g| g.pc == after);
        t.regs_mut().r[3] = 0xe121;
        t.raise(Ivg::SEC);
        until(&mut t, &mut b, &|g| g.r[7] == 3 && g.ipend == 1 << 15);
        assert_eq!(b.read_u16(after - 2), 0xe121);
        // Once more round: the skip goes past 4 bytes now.
        until(&mut t, &mut b, &|g| g.pc == after + 2);
        let r1 = t.regs().r[1];
        until(&mut t, &mut b, &|g| g.pc < after - 0x200);
        until(&mut t, &mut b, &|g| g.pc == after + 2);
        assert_eq!(t.regs().r[1], r1, "{tier:?}: the parcel after is skipped");
    }
}
