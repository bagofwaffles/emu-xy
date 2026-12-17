//! The pinned-register tier (AArch64 macOS): a differential harness over the workload's own hot
//! blocks.
//!
//! The blocks come from a file outside the repository (`EMU_XY_PIN_BLOCKS`): the `topb` lines
//! of an `EMU_XY_STATS=1 EMU_XY_TOP=N EMU_XY_TOP_BYTES=1` run, collected as
//! `core start count len hex [term]` (`term` the `top` line's class: a block whose class is
//! `bottom` gets loop registers aimed at it; derived from the firmware image, so never
//! committed). Each core's
//! blocks are placed at their own addresses in one test bus. Without the file the tests report
//! themselves skipped.
//!
//! `pinned_blocks_match_the_interpreter_and_cranelift`: every covered block is entered from
//! random valid states (pointers into a data region whose words are mostly pointers into it,
//! loop registers aimed at the block when it is a loop bottom, random ASTAT, CCEN, CYCLES) on
//! the interpreter, the Cranelift tier and the Cranelift tier with the pinned tier on, in budget
//! slices with random overruns, and at every budget length up to three block lengths for a
//! subset; after every slice the instruction count, exit, every register and the data memory
//! must be equal on the three.
//!
//! `pin_timing` (ignored; `EMU_XY_PIN_BENCH=core:index:tier:reps`): one block repeated in
//! translated code on one tier, for `tools/cycles.py` to count.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use cpu_api::{Budget, Bus, BusFault, Cpu, Exit, IrqLines, RamWindow, Regs, Width};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;

const DATA_BASE: u32 = 0x0400_0000;
const DATA_LEN: u32 = 0x0040_0000;
const PAGE: u32 = 0x1_0000;

struct Block {
    core: usize,
    start: u32,
    count: u64,
    len: usize,
    bytes: Vec<u8>,
    /// Ends at a hardware-loop bottom in the run it was taken from (the `term` class).
    bottom: Option<bool>,
}

fn load_blocks() -> Option<Vec<Block>> {
    let Some(path) = std::env::var_os("EMU_XY_PIN_BLOCKS") else {
        eprintln!("SKIPPED: EMU_XY_PIN_BLOCKS not set (the hot blocks file)");
        return None;
    };
    let text = std::fs::read_to_string(path).expect("blocks file");
    let mut v = Vec::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() != 5 && f.len() != 6 {
            continue;
        }
        let hex = f[4];
        let bytes = (0..hex.len() / 2)
            .map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap())
            .collect();
        v.push(Block {
            core: f[0].parse().unwrap(),
            start: u32::from_str_radix(f[1].trim_start_matches("0x"), 16).unwrap(),
            count: f[2].parse().unwrap(),
            len: f[3].parse().unwrap(),
            bytes,
            bottom: f.get(5).map(|t| *t == "bottom"),
        });
    }
    Some(v)
}

/// RAM regions in one arena (so translated code's map covers them) and MMR space answered
/// with zeros, writes dropped.
struct TestBus {
    regions: Vec<(u32, bus::RamBuf)>,
}

impl TestBus {
    fn new(code_pages: &[u32]) -> TestBus {
        let arena = bus::GuestArena::new().expect("arena");
        let mut regions = Vec::new();
        // Consecutive pages as one region, so a block may cross a page boundary.
        let mut k = 0;
        while k < code_pages.len() {
            let p = code_pages[k];
            let mut n = 1;
            while k + n < code_pages.len() && code_pages[k + n] == p + n as u32 * PAGE {
                n += 1;
            }
            regions.push((p, arena.region(p, n as u32 * PAGE).expect("code region")));
            k += n;
        }
        regions.push((
            DATA_BASE,
            arena.region(DATA_BASE, DATA_LEN).expect("data region"),
        ));
        TestBus { regions }
    }

    fn find(&mut self, addr: u32, n: u32) -> Option<(&mut bus::RamBuf, usize)> {
        for (b, r) in self.regions.iter_mut() {
            if addr >= *b
                && u64::from(addr) + u64::from(n) <= u64::from(*b) + r.bytes().len() as u64
            {
                return Some((r, (addr - *b) as usize));
            }
        }
        None
    }

    fn write_bytes(&mut self, addr: u32, bytes: &[u8]) {
        let (r, off) = self.find(addr, bytes.len() as u32).expect("mapped");
        r.bytes_mut()[off..off + bytes.len()].copy_from_slice(bytes);
    }

    fn data(&self) -> &[u8] {
        self.regions.last().unwrap().1.bytes()
    }

    fn data_mut(&mut self) -> &mut [u8] {
        self.regions.last_mut().unwrap().1.bytes_mut()
    }
}

fn is_mmr(addr: u32) -> bool {
    (0x1fc0_0000..0x3000_0000).contains(&addr) || addr >= 0xffc0_0000
}

impl Bus for TestBus {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if is_mmr(addr) {
            return Ok(0);
        }
        let n = u32::from(width.bytes());
        let (r, off) = self.find(addr, n).ok_or(BusFault::Unmapped { addr })?;
        let mut b = [0u8; 8];
        b[..n as usize].copy_from_slice(&r.bytes()[off..off + n as usize]);
        Ok(u64::from_le_bytes(b))
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        if is_mmr(addr) {
            return Ok(());
        }
        let n = u32::from(width.bytes());
        let (r, off) = self.find(addr, n).ok_or(BusFault::Unmapped { addr })?;
        r.bytes_mut()[off..off + n as usize].copy_from_slice(&value.to_le_bytes()[..n as usize]);
        Ok(())
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if is_mmr(addr) {
            return Err(BusFault::Unmapped { addr });
        }
        self.read(addr, width)
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        None
    }

    #[allow(unsafe_code)]
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        for (base, r) in self.regions.iter_mut() {
            // SAFETY: as `harness::RamBus::ram_windows`: `read` and `write` of these regions only
            // copy bytes, the buffers are never resized and are not touched while the core runs
            // (the bus is borrowed by `Cpu::run` for the whole call).
            sink(unsafe { RamWindow::new(*base, r.bytes().len() as u32, r.base(), true) });
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

fn ptr(rng: &mut Rng) -> u32 {
    let a = DATA_BASE + 0x10_0000 + rng.below(0x20_0000);
    match rng.below(16) {
        0 => a,
        1 => a & !1,
        2 => (a & !0x3ff) | (0x400 - 4 * (1 + rng.below(3))),
        _ => a & !3,
    }
}

/// A data word: mostly a pointer into the data region, else small or random.
fn word(rng: &mut Rng) -> u32 {
    match rng.below(4) {
        0 | 1 => ptr(rng) & !3,
        2 => rng.below(256),
        _ => rng.next(),
    }
}

fn code_pages(blocks: &[&Block]) -> Vec<u32> {
    let mut p: Vec<u32> = blocks
        .iter()
        .flat_map(|b| {
            let s = b.start & !(PAGE - 1);
            let e = (b.start + b.bytes.len() as u32 + 64) & !(PAGE - 1);
            [s, e]
        })
        .filter(|&p| !(DATA_BASE..DATA_BASE + DATA_LEN).contains(&p) && !is_mmr(p))
        .collect();
    p.sort_unstable();
    p.dedup();
    p
}

fn make_bus(blocks: &[&Block], pages: &[u32], seed: u64) -> TestBus {
    let mut bus = TestBus::new(pages);
    for b in blocks {
        bus.write_bytes(b.start, &b.bytes);
    }
    let mut rng = Rng(seed | 1);
    let d = bus.data_mut();
    for k in 0..d.len() / 4 {
        let w = word(&mut rng);
        d[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    bus
}

/// A random valid state at block `b`.
fn state(rng: &mut Rng, b: &Block, (last_pc, bottom): (u32, bool), timing: bool) -> Regs {
    let mut r = Regs::reset(b.start);
    let small = |rng: &mut Rng| -> u32 {
        if timing {
            rng.below(1 << 14).wrapping_sub(1 << 13)
        } else {
            match rng.below(4) {
                0 => rng.next(),
                1 => rng.below(64),
                2 => ptr(rng),
                _ => rng.next() >> rng.below(32),
            }
        }
    };
    for x in r.r.iter_mut() {
        *x = small(rng);
    }
    for x in r.p.iter_mut() {
        *x = ptr(rng);
    }
    r.sp = ptr(rng) & !3;
    r.fp = ptr(rng) & !3;
    for k in 0..4 {
        r.i[k] = ptr(rng);
        r.m[k] = (rng.below(33) as i32 - 16) as u32 * 4;
        if rng.below(4) == 0 && !timing {
            r.l[k] = 4 * (1 + rng.below(64));
            r.b[k] = r.i[k].wrapping_sub(rng.below(r.l[k]));
        }
    }
    r.a0 = u64::from(rng.next()) | (u64::from(rng.below(256)) << 32);
    r.a1 = u64::from(rng.next()) | (u64::from(rng.below(256)) << 32);
    if timing {
        r.a0 = 0;
        r.a1 = 0;
    }
    // ASTAT: random flags, the copies usually equal to their flags.
    let mut a = rng.next() & 0x030f_316f;
    if rng.below(8) != 0 {
        let ac0 = (a >> 12) & 1;
        let v = (a >> 24) & 1;
        a = (a & !(0x4 | 0x8)) | (ac0 << 2) | (v << 3);
    }
    if timing {
        a = 0;
    }
    r.astat = a;
    r.rets = b.start;
    r.syscfg = if rng.below(2) == 0 { 2 } else { 0 };
    r.set_cycles64(u64::from(rng.next()) << 4);
    // Loop registers: aimed at this block's last instruction when it may be a bottom, else
    // anywhere.
    let last_pc = if bottom { last_pc } else { rng.next() & !1 };
    let unit = rng.below(2) as usize;
    let count = if timing {
        1_000_000
    } else {
        [0, 1, 2, 3, 7, 40][rng.below(6) as usize]
    };
    r.lb[unit] = last_pc;
    r.lt[unit] = b.start;
    r.lc[unit] = count;
    let o = 1 - unit;
    match rng.below(3) {
        0 => {
            r.lc[o] = 0;
        }
        1 => {
            r.lb[o] = last_pc;
            r.lt[o] = b.start;
            r.lc[o] = rng.below(3);
        }
        _ => {
            r.lb[o] = rng.next() & !1;
            r.lt[o] = rng.next() & !1;
            r.lc[o] = rng.below(5);
        }
    }
    r
}

/// The last instruction's address of a block (from its bytes, decoded), and whether the block
/// may end at a loop bottom (its last instruction does not change the flow).
fn last_pc(b: &Block) -> (u32, bool) {
    let mut at = 0usize;
    let mut last = b.start;
    let mut seq = true;
    for _ in 0..b.len {
        last = b.start + at as u32;
        let i = cpu_bf::decode::decode(&b.bytes[at..]).expect("decodes");
        seq = i
            .slots()
            .iter()
            .all(|s| matches!(s.flow, cpu_bf::decode::Flow::Seq));
        at += usize::from(i.len);
    }
    (last, b.bottom.unwrap_or(seq && b.len < 64))
}

/// The first half of each core's guest instructions (the top list is sorted by executions).
fn hot_half(all: &[Block]) -> Vec<&Block> {
    let mut v = Vec::new();
    for core in 0..2 {
        let mine: Vec<&Block> = all.iter().filter(|b| b.core == core).collect();
        let total: u64 = std::env::var("EMU_XY_PIN_TOTAL")
            .ok()
            .and_then(|s| s.split(',').nth(core).and_then(|x| x.parse().ok()))
            .unwrap_or_else(|| mine.iter().map(|b| b.count * b.len as u64).sum::<u64>());
        let mut by: Vec<&Block> = mine.clone();
        by.sort_by_key(|b| std::cmp::Reverse(b.count * b.len as u64));
        let mut cum = 0;
        for b in by {
            if cum * 2 >= total {
                break;
            }
            cum += b.count * b.len as u64;
            v.push(b);
        }
    }
    v
}

fn regs_of(c: &dyn Cpu) -> Regs {
    c.regs().clone()
}

#[test]
fn pinned_blocks_match_the_interpreter_and_cranelift() {
    let Some(all) = load_blocks() else {
        return;
    };
    let trials: usize = std::env::var("EMU_XY_PIN_TRIALS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(24);
    let only: Option<usize> = std::env::var("EMU_XY_PIN_ONLY")
        .ok()
        .and_then(|s| s.parse().ok());
    let hot = if std::env::var_os("EMU_XY_PIN_ALL").is_some() {
        all.iter().collect()
    } else {
        hot_half(&all)
    };
    let mut covered = [0u64; 2];
    let mut total = [0u64; 2];
    let mut slices = 0u64;
    let mut entries = 0u64;
    let mut cl_diffs = 0u64;
    let mut cl_first: Option<String> = None;
    for core in 0..2 {
        let mine: Vec<&Block> = all.iter().filter(|b| b.core == core).collect();
        let pages = code_pages(&mine);
        let list: Vec<&Block> = hot.iter().copied().filter(|b| b.core == core).collect();
        for (bi, b) in list.iter().enumerate() {
            if only.is_some_and(|o| o != bi) {
                continue;
            }
            total[core] += b.count * b.len as u64;
            if std::env::var_os("EMU_XY_PIN_VERBOSE").is_some() {
                eprintln!("block core {core} {bi} {:#010x}", b.start);
            }
            let lp = last_pc(b);
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ u64::from(b.start));
            let mut was_covered = false;
            for trial in 0..trials {
                let seed = u64::from(rng.next()) << 20 | trial as u64;
                let mut bi_ = make_bus(&mine, &pages, seed);
                let mut bc = make_bus(&mine, &pages, seed);
                let mut bp = make_bus(&mine, &pages, seed);
                let mut i = Interp::new();
                let mut c = Translator::new();
                let mut p = Translator::new();
                c.set_tier_after(1);
                p.set_tier_after(1);
                assert!(p.set_pinned(true));
                let regs = state(&mut rng, b, lp, false);
                let init = format!(
                    "lc {:?} lt {:x?} lb {:x?} astat {:#x}",
                    regs.lc, regs.lt, regs.lb, regs.astat
                );
                *i.regs_mut() = regs.clone();
                *c.regs_mut() = regs.clone();
                *p.regs_mut() = regs;
                // Every budget length up to three block lengths for the first trials, then
                // random slices.
                let exhaustive = trial < 2;
                let nslices = if exhaustive { 3 * b.len } else { 16 };
                for s in 0..nslices {
                    let n = if exhaustive {
                        (s + 1) as u64
                    } else if rng.below(2) == 0 {
                        u64::from(1 + rng.below(3 * b.len as u32 + 2))
                    } else {
                        u64::from(1 + rng.below(400))
                    };
                    let o = [0, 0, 5, 64][rng.below(4) as usize];
                    let bud = Budget::cycles(n).with_overrun(o);
                    let wi = i.run(&mut bi_, bud);
                    let wc = c.run(&mut bc, bud);
                    let wp = p.run(&mut bp, bud);
                    slices += 1;
                    let ctx = format!(
                        "core {core} block {bi} {:#010x} trial {trial} slice {s} budget {n}+{o} (initial {init})",
                        b.start
                    );
                    let (ri, rc, rp) = (regs_of(&i), regs_of(&c), regs_of(&p));
                    // A difference of the Cranelift tier from the interpreter is not this
                    // tier's (the pinned tier falls back to it): recorded, the trial ended.
                    if wc != wi || rc != ri || bc.data() != bi_.data() {
                        cl_diffs += 1;
                        if cl_first.is_none() {
                            cl_first = Some(format!("{ctx}: cranelift {wc:?} interpreter {wi:?}"));
                        }
                        break;
                    }
                    assert_eq!(wp, wi, "{ctx}: pinned (n, exit)");
                    assert_eq!(rp, ri, "{ctx}: pinned registers");
                    assert!(bp.data() == bi_.data(), "{ctx}: pinned data memory");
                    if exhaustive {
                        // Back to the block's start with the same state on all three for the
                        // next length.
                        let r = state(&mut Rng(seed), b, lp, false);
                        *i.regs_mut() = r.clone();
                        *c.regs_mut() = r.clone();
                        *p.regs_mut() = r;
                    } else if !matches!(wi.1, Exit::Budget) {
                        break;
                    }
                }
                let st = p.pin_stats().unwrap();
                entries += st.entries_fast + st.entries_precise;
                was_covered |= p.pin_has(b.start);
            }
            if was_covered {
                covered[core] += b.count * b.len as u64;
            }
        }
    }
    eprintln!(
        "pin_tier: {slices} slices, {entries} pinned entries; hot-half guest instructions covered: master {:.1} % slave {:.1} %",
        100.0 * covered[0] as f64 / total[0].max(1) as f64,
        100.0 * covered[1] as f64 / total[1].max(1) as f64
    );
    eprintln!("pin_tier: Cranelift-tier differences from the interpreter (not compared further): {cl_diffs}; first: {cl_first:?}");
    assert!(entries > 0, "the pinned tier ran");
}

/// The static count: every block of the list compiled where it
/// starts; coverage (guest instructions of the run in covered blocks) and hot-path words per
/// guest instruction by category, weighted by the run's executions: a specialised loop's body
/// for a hardware-loop block, else the generic body. Prints one table.
#[test]
fn pin_static_count() {
    let Some(all) = load_blocks() else {
        return;
    };
    let hot = hot_half(&all);
    let names = cpu_bf::translate::pin::emit::cat::NAMES;
    for core in 0..2 {
        let mine: Vec<&Block> = all.iter().filter(|b| b.core == core).collect();
        let pages = code_pages(&mine);
        for (label, list) in [
            (
                "hot half",
                hot.iter()
                    .copied()
                    .filter(|b| b.core == core)
                    .collect::<Vec<_>>(),
            ),
            ("top list", mine.clone()),
        ] {
            let mut total = 0u64;
            let mut covered = 0u64;
            let mut words = [0f64; 8];
            for b in &list {
                let w = b.count * b.len as u64;
                total += w;
                let mut bus = make_bus(&mine, &pages, 3);
                let mut t = Translator::new();
                t.set_tier_after(1);
                assert!(t.set_pinned(true));
                let mut rng = Rng(5 ^ u64::from(b.start));
                *t.regs_mut() = state(&mut rng, b, last_pc(b), true);
                let _ = t.run(&mut bus, Budget::cycles(b.len as u64));
                if let Some((c, spec)) = t.pin_counts(b.start) {
                    covered += w;
                    let sec = if spec { 1 } else { 0 };
                    for k in 0..8 {
                        words[k] += w as f64 * c[sec][k] as f64 / b.len as f64;
                    }
                }
            }
            let per: Vec<String> = (0..8)
                .map(|k| format!("{} {:.2}", names[k], words[k] / covered.max(1) as f64))
                .collect();
            let sum: f64 = words.iter().sum::<f64>() / covered.max(1) as f64;
            println!(
                "static core {core} {label}: {} blocks, coverage {:.1} % of {total} guest instructions; hot words per guest instruction {sum:.2}: {}",
                list.len(),
                100.0 * covered as f64 / total.max(1) as f64,
                per.join(", ")
            );
        }
    }
}

/// A state from which the block, its successors linked to itself, runs 10 times its length on
/// the Cranelift tier without leaving translated code for an exception: the first of a fixed
/// sequence of random states (pointer registers as pointers, as small offsets, or mixed), so
/// the same on every run and for both tiers.
fn find_state(b: &Block, lp: (u32, bool), mine: &[&Block], pages: &[u32]) -> Option<Regs> {
    let mut bus = make_bus(mine, pages, 7);
    for k in 0..300u64 {
        let mut rng = Rng(0x1234_5678 ^ u64::from(b.start) ^ (k << 40));
        let mut st = state(&mut rng, b, lp, true);
        match k % 3 {
            1 => {
                for x in st.p.iter_mut() {
                    *x = 4 * rng.below(64);
                }
            }
            2 => {
                for x in st.p.iter_mut() {
                    if rng.below(2) == 0 {
                        *x = 4 * rng.below(64);
                    }
                }
            }
            _ => {}
        }
        let mut t = Translator::new();
        t.set_tier_after(1);
        *t.regs_mut() = st.clone();
        let (n, e) = t.run(&mut bus, Budget::cycles(b.len as u64));
        if n != b.len as u64 || e != Exit::Budget || !t.bench_self_link(b.start) {
            continue;
        }
        // Twice from the same registers (memory as the first left it), as the bench repeats.
        let want = 10 * b.len as u64;
        let mut ok = true;
        for _ in 0..3 {
            *t.regs_mut() = st.clone();
            ok &= t.bench_self_link(b.start);
            let (n, e) = t.run(&mut bus, Budget::cycles(want));
            if std::env::var_os("EMU_XY_PIN_DBG").is_some() && k < 3 {
                eprintln!(
                    "find_state {k}: {n} {e:?} pc {:#x} seqstat {:#x} ipend {:#x}",
                    t.regs().pc,
                    t.regs().seqstat,
                    t.regs().ipend
                );
            }
            ok &= n == want && e == Exit::Budget;
        }
        if ok && t.stats.dispatches <= 6 {
            return Some(st);
        }
    }
    None
}

/// `EMU_XY_PIN_BENCH=core:index:tier:reps` (tier `c` Cranelift, `p` pinned; `reps` 0 for the setup
/// alone): block `index` of the core's hot half run `reps` times 10,000 executions in translated
/// code, its successors linked to itself. Prints the instructions executed, the dispatches and
/// whether the pinned tier holds the block.
#[test]
#[ignore]
fn pin_timing() {
    let Some(all) = load_blocks() else {
        return;
    };
    let Ok(spec) = std::env::var("EMU_XY_PIN_BENCH") else {
        eprintln!("SKIPPED: EMU_XY_PIN_BENCH not set");
        return;
    };
    let f: Vec<&str> = spec.split(':').collect();
    let core: usize = f[0].parse().unwrap();
    // An index into the core's hot half, or `0x...`: a block of the whole list by its start.
    let by_start = f[1]
        .strip_prefix("0x")
        .map(|h| u32::from_str_radix(h, 16).unwrap());
    let index: usize = if by_start.is_some() {
        0
    } else {
        f[1].parse().unwrap()
    };
    let pinned = f[2] == "p";
    let reps: u64 = f[3].parse().unwrap();
    let hot = hot_half(&all);
    let list: Vec<&Block> = hot.iter().copied().filter(|b| b.core == core).collect();
    let b = match by_start {
        Some(st) => all
            .iter()
            .find(|b| b.core == core && b.start == st)
            .unwrap(),
        None => list[index],
    };
    let mine: Vec<&Block> = all.iter().filter(|b| b.core == core).collect();
    let pages = code_pages(&mine);
    let mut bus = make_bus(&mine, &pages, 7);
    let mut t = Translator::new();
    t.set_tier_after(1);
    if pinned {
        assert!(t.set_pinned(true));
        t.bench_pin_self(b.start);
    }
    let lp = last_pc(b);
    let Some(st) = find_state(b, lp, &mine, &pages) else {
        println!("pin_timing {spec} start {:#010x} no clean state", b.start);
        return;
    };
    // Compile it, then link its successors to itself.
    *t.regs_mut() = st.clone();
    let first = t.run(&mut bus, Budget::cycles(b.len as u64));
    assert!(t.bench_self_link(b.start), "block compiled");
    let per = 10_000 * b.len as u64;
    let mut done = 0u64;
    let mut last = None;
    for _ in 0..reps {
        *t.regs_mut() = st.clone();
        t.bench_self_link(b.start);
        let (n, e) = t.run(&mut bus, Budget::cycles(per));
        done += n;
        last = Some(e);
    }
    println!(
        "pin_timing first {first:?} last {last:?} pc {:#x}",
        t.regs().pc
    );
    let s = t.pin_stats();
    println!(
        "pin_timing {spec} start {:#010x} len {} count {} executed {done} dispatches {} covered {} pin {s:?}",
        b.start,
        b.len,
        b.count,
        t.stats.dispatches,
        t.pin_has(b.start)
    );
}

mod harness;

/// Every program under `tests/asm/interp/` on the interpreter and on the translator with the
/// pinned tier on, in lockstep slices of 1 to 7 instructions with random overruns: after every
/// slice the count, the exit and every register must be equal, and the data memory at the end
/// (the whole-run comparison with the hook traces is `translate_parity` under `EMU_XY_PIN=1`;
/// this one names the first slice that differs). Twice per program: every block promoted at its
/// discovery (Cranelift and the tier, `set_tier_after(1)`), and with the default thresholds
/// (the pinned tier alone at the first dispatch, its precise form at the first
/// budget tail, Cranelift only after a decline). Halfway, the translator restores its own
/// snapshot: its translations are dropped and, with RAM windows, the load-time walk compiles
/// what the state leads to before the next slice runs.
#[test]
fn programs_in_lockstep_with_the_pinned_tier() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asm/interp");
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension()? == "s").then(|| p.file_stem()?.to_str().map(str::to_owned))?
        })
        .collect();
    names.sort();
    if let Ok(only) = std::env::var("EMU_XY_PARITY_ONLY") {
        names.retain(|n| *n == only);
    }
    let mut entries = 0;
    let mut walked = 0;
    let mut cranelift_default = 0;
    let mut declines = 0;
    let runs = names
        .iter()
        .flat_map(|n| [(n, false, 1), (n, true, 1), (n, false, 0), (n, true, 0)]);
    for (name, windows, tier) in runs {
        let Some((mut a, mut ba, _)) = harness::load(name) else {
            return;
        };
        let (mut b, mut bb, _) = if tier == 0 {
            let (mut t, bus, p) = harness::load_translator_tier(name, 1).unwrap();
            t.set_tier_after(128);
            (t, bus, p)
        } else {
            harness::load_translator_tier(name, tier).unwrap()
        };
        assert!(b.set_pinned(true));
        ba.windows = windows;
        bb.windows = windows;
        for (c, bus) in [
            (&mut a as &mut dyn Cpu, &mut ba),
            (&mut b as &mut dyn Cpu, &mut bb),
        ] {
            match name.as_str() {
                "exc" | "exc_nohandler" | "exc_double" | "exc_later" | "exc_later_nh" | "user"
                | "sysops_native" => bus.fail_from = Some(0x2fff_0000),
                "cycles" => c.regs_mut().syscfg = 0,
                _ => {}
            }
        }
        let mut rng = Rng(0x5eed ^ name.len() as u64);
        // `EMU_XY_LOCK_MAX`: the longest slice (diagnostics; 7 by default).
        let slice_max: u32 = std::env::var("EMU_XY_LOCK_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(7);
        let mut total = 0u64;
        for s in 0..40_000u32 {
            let n = u64::from(1 + s % slice_max);
            let o = if slice_max < 7 {
                0
            } else {
                [0, 0, 3, 64][rng.below(4) as usize]
            };
            let bud = Budget::cycles(n).with_overrun(o);
            if s == 20_000 {
                let mut snap = Vec::new();
                b.snapshot(&mut snap).unwrap();
                b.restore(&mut snap.as_slice()).unwrap();
            }
            let before = a.regs().clone();
            let wa = a.run(&mut ba, bud);
            let wb = b.run(&mut bb, bud);
            total += wa.0;
            assert_eq!(
                (wa, a.regs()),
                (wb, b.regs()),
                "{name} (windows {windows}): slice {s} budget {n}+{o} after {total} instructions, from pc {:#x} (before {before:x?})",
                before.pc
            );
            if !matches!(wa.1, Exit::Budget) {
                break;
            }
        }
        assert!(ba.data == bb.data, "{name}: data memory");
        let st = b.pin_stats().unwrap();
        entries += st.entries_fast + st.entries_precise;
        walked += st.walk_blocks;
        if tier == 0 {
            cranelift_default += b.stats.blocks_compiled;
            declines += st.declines;
        }
    }
    assert!(entries > 0);
    println!(
        "lockstep: entries {entries}, walked {walked}, at the default thresholds: declines \
         {declines}, Cranelift compiles {cranelift_default}"
    );
    if names.len() > 1 {
        // The walk ran after the restores of the programs that got that far, with windows
        // (unless turned off); `pin_decline` declined blocks the tier alone held and promoted
        // them on Cranelift after their tier-0 runs.
        assert!(walked > 0 || std::env::var("EMU_XY_PIN_WALK").is_ok_and(|v| v == "0"));
        assert!(declines > 0 && cranelift_default > 0);
    }
}
