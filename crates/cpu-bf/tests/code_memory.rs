//! Where the Cranelift tier's code lies: dense regions (`translate/codemem.rs`) or a mapping for
//! each block, as cranelift-jit does by itself. Both run a ring of blocks as the interpreter does,
//! and `dense_code_against_a_mapping_for_each_block` (ignored) prints how much faster the first
//! runs it:
//! `cargo test --release -p cpu-bf --test code_memory -- --ignored --nocapture`.
//! Both ways run in turn in one process, so the ratio holds on a shared or unknown computer.
//! `blocks_from_the_code_cache_against_compiled_ones` does the same for the persistent code cache.
mod harness;

use cpu_api::{Budget, Cpu, Exit};
use cpu_bf::interp::Interp;
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use harness::*;
use std::time::Instant;

/// Instructions of a block of the ring.
const BLOCK: u64 = 6;

/// `n` blocks, each ending in a jump to the next, the last to the first: additions, a load and a
/// store of L1 data.
fn ring(n: u32) -> Vec<u8> {
    let mut code = Vec::new();
    for k in 0..n {
        let (r, at) = (k % 4, k % 16);
        let next = if k + 1 == n { -(14 * k as i32) } else { 14 };
        let jump = ((next - 10) / 2) as u32;
        let words = [
            0x6400 | (k % 63) << 3 | r,   // Rr += k
            0xa000 | at << 6 | 4,         // R4 = [P0 + 4 * at]
            0x5000 | r << 3 | 4 | 5 << 6, // R5 = R4 + Rr
            0xb000 | (15 - at) << 6 | 5,  // [P0 + 4 * (15 - at)] = R5
            0x6400 | 1 << 3 | 6,          // R6 += 1
            0xe200 | (jump >> 16 & 0xff), // JUMP.L next
            jump & 0xffff,
        ];
        code.extend(words.iter().flat_map(|w| (*w as u16).to_le_bytes()));
    }
    assert!(code.len() <= CODE_LEN as usize);
    code
}

fn start(cpu: &mut dyn Cpu, blocks: u32) -> RamBus {
    let mut bus = RamBus::new();
    bus.windows = true;
    bus.write_mem(CODE_BASE, &ring(blocks));
    cpu.reset(CODE_BASE);
    cpu.regs_mut().p[0] = DATA_BASE;
    bus
}

/// The Cranelift tier, compiling at a block's first dispatch, in memory of the given kind.
fn translator(dense: bool, timed: bool) -> Translator {
    let mut t = Translator::new();
    t.set_pinned(false);
    t.set_tier_after(1);
    t.bench_code_memory(dense);
    if timed {
        let mut c = TimingConfig::new();
        c.block_mode = true;
        t.keep_timing_model(c);
    }
    t
}

fn go(cpu: &mut dyn Cpu, bus: &mut RamBus, insns: u64) {
    let (n, exit) = cpu.run(bus, Budget::instructions(insns));
    assert_eq!((n, exit), (insns, Exit::Budget));
}

/// Run at least `insns` instructions (a timed run's budget is in cycles): seconds a million.
fn time(t: &mut Translator, bus: &mut RamBus, insns: u64) -> f64 {
    let (from, s) = (t.instructions(), Instant::now());
    while t.instructions() - from < insns {
        let (_, exit) = t.run(bus, Budget::cycles(insns));
        assert_eq!(exit, Exit::Budget);
    }
    s.elapsed().as_secs_f64() * 1e6 / (t.instructions() - from) as f64
}

#[test]
fn either_code_memory_runs_as_the_interpreter() {
    for blocks in [3, 700] {
        let insns = BLOCK * u64::from(blocks) * 5 + 3;
        let mut i = Interp::new();
        let mut bi = start(&mut i, blocks);
        go(&mut i, &mut bi, insns);
        assert!(bi.data.iter().any(|&b| b != 0), "the stores store");
        for dense in [true, false] {
            let mut t = translator(dense, false);
            let mut bt = start(&mut t, blocks);
            go(&mut t, &mut bt, insns);
            assert_eq!(i.regs(), t.regs(), "{blocks} blocks, dense {dense}");
            assert_eq!(*bi.data, *bt.data, "{blocks} blocks, dense {dense}");
            assert!(t.stats.blocks_compiled >= u64::from(blocks));
        }
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[test]
#[ignore]
fn dense_code_against_a_mapping_for_each_block() {
    const PAIRS: usize = 7;
    println!("blocks, timed: ns a block dense, each its own; run ratio; first pass ratio");
    for timed in [false, true] {
        for blocks in [64u32, 512, 1024, 2048, 4096] {
            let once = BLOCK * u64::from(blocks);
            let (mut run, mut first, mut ns) = (Vec::new(), Vec::new(), [f64::MAX; 2]);
            for pair in 0..PAIRS {
                let mut took = [[0.0; 2]; 2];
                for dense in [pair % 2 == 0, pair % 2 != 0] {
                    let mut t = translator(dense, timed);
                    let mut bus = start(&mut t, blocks);
                    let compile = time(&mut t, &mut bus, once);
                    time(&mut t, &mut bus, once * 4);
                    let s = time(&mut t, &mut bus, 6 << 20);
                    let k = usize::from(!dense);
                    took[k] = [s, compile];
                    ns[k] = ns[k].min(s * 1e3 * BLOCK as f64);
                }
                run.push(took[1][0] / took[0][0]);
                first.push(took[1][1] / took[0][1]);
            }
            let (run, first) = (median(&mut run), median(&mut first));
            let [a, b] = ns;
            println!("{blocks:6} {timed:5}: {a:6.2} {b:6.2}; {run:.3}; {first:.3}");
        }
    }
}

/// The first pass over a ring, each block compiled or installed as it is met, from an empty and
/// from a full code cache.
#[test]
#[ignore]
fn blocks_from_the_code_cache_against_compiled_ones() {
    const PAIRS: usize = 7;
    let dir = std::env::temp_dir().join(format!("cpu-bf-cache-bench-{}", std::process::id()));
    println!("blocks, timed: us a block compiled, installed; ratio");
    for timed in [false, true] {
        for blocks in [512u32, 4096] {
            let (mut ratio, mut us) = (Vec::new(), [f64::MAX; 2]);
            for _ in 0..PAIRS {
                let _ = std::fs::remove_dir_all(&dir);
                let took = [false, true].map(|warm| {
                    let mut t = translator(true, timed);
                    t.set_code_cache(&dir, "master").unwrap();
                    let mut bus = start(&mut t, blocks);
                    let s = time(&mut t, &mut bus, BLOCK * u64::from(blocks)) * BLOCK as f64;
                    // A few in a thousand cannot be patched on AArch64: compiled both times.
                    let st = t.stats;
                    let hits = [0, st.blocks_compiled - st.cache_unpatchable];
                    assert_eq!(st.cache_hits, hits[usize::from(warm)], "{st:?}");
                    assert!(st.cache_unpatchable <= st.blocks_compiled / 100, "{st:?}");
                    us[usize::from(warm)] = us[usize::from(warm)].min(s);
                    s
                });
                ratio.push(took[0] / took[1]);
            }
            let ([a, b], ratio) = (us, median(&mut ratio));
            println!("{blocks:6} {timed:5}: {a:7.2} {b:7.2}; {ratio:.3}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
