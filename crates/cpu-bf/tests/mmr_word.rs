//! Accesses to system MMRs by the timed translator's compiled code: the pinned tier's short path
//! (`pin::sys_mmr`, `Interp::sys_mmr_word`, `Bus::mmr_word`) against the other tier's helpers:
//! random programs of loads and stores of a device's registers, plain ones, core registers, words
//! off their alignment and refused reads, run in turns of many lengths, in supervisor and user
//! mode, with writes to MMRs posted or waited for. Compared after each turn: the count and exit, the
//! registers (CYCLES among them) and what the device saw, and when; at the end the snapshots.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#![cfg(not(any(feature = "timing-data", feature = "timing-fetch")))]

use bus::{CoreId, Device, DeviceCtx, MemoryMap, MmrRead, MmrWrite, Range, SystemBus};
use cpu_api::{Budget, Bus, Cpu, Exit, Ivg, Width};
use cpu_bf::timing::TimingConfig;
use cpu_bf::translate::Translator;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

const CODE: u32 = 0x11a0_0000;
const HANDLER: u32 = CODE + 0x4000;
const DATA: u32 = 0x1180_0000;
const PORT: u32 = 0x2004_3000;
/// No device's; reads of the second half are refused.
const PLAIN: u32 = 0x2004_5000;
/// ILAT and the core registers after it.
const CORE: u32 = 0x1fc0_210c;

type Log = Rc<RefCell<Vec<(u64, u32, u64)>>>;

/// A count of its accesses and the time; +0: a store raises a line for good or for a moment.
struct Port(Log);

impl Device for Port {
    fn name(&self) -> &str {
        "port"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(PORT, 0x40)]
    }
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
        let mut l = self.0.borrow_mut();
        l.push((ctx.now_ns(), addr, u64::MAX));
        MmrRead::Value((l.len() as u64) << 16 | ctx.now_ns() & 0xffff)
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, v: u64) -> MmrWrite {
        self.0.borrow_mut().push((ctx.now_ns(), addr, v));
        if addr == PORT {
            ctx.set_irq(Ivg::SEC, true);
            ctx.set_irq(Ivg::SEC, false);
        }
        MmrWrite::Backing
    }
    fn snapshot(&self, _: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// Blocks in a ring; P0 the port, P1 data, P2 plain registers, P3 core registers, P4 a word off its
/// alignment. `odd`: a few accesses that raise an exception.
fn program(r: &mut Rng, odd: bool) -> Vec<u16> {
    let mut code = Vec::new();
    for _ in 0..4 + r.below(8) {
        for _ in 0..r.below(12) {
            let (p, k) = match r.below(if odd { 40 } else { 38 }) {
                0..=13 => (0, r.below(8)),
                14..=22 => (2, r.below(8)),
                23..=36 => (1, r.below(16)),
                37 => (3, 0),
                38 => (4, 0),
                _ => (2, 8 + r.below(8)),
            };
            // [Pp + 4 * k] = Rr, or a load
            let store = p != 3 && r.below(2) == 0;
            let op = if store { 0xb000 } else { 0xa000 };
            code.push(op | (k as u16) << 6 | p << 3 | r.below(8) as u16);
            if r.below(3) == 0 {
                // R += imm7
                code.push(0x6400 | (r.below(128) as u16) << 3 | r.below(8) as u16);
            }
        }
        // CC = BITTST(Rr, bit); IF CC JUMP over the next
        code.push(0x4900 | (r.below(6) as u16) << 3 | r.below(8) as u16);
        code.extend([0x1802, 0x6409]);
    }
    let back = -(code.len() as i32);
    code.push(0x2000 | (back as u16 & 0xfff));
    code
}

struct Side {
    cpu: Translator,
    bus: SystemBus,
    log: Log,
    now: u64,
    clock: u64,
}

impl Side {
    fn new(pinned: bool, code: &[u16], syscfg: u32, user: bool) -> Side {
        let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10000));
        let log = Log::default();
        bus.add_device(Box::new(Port(log.clone()))).unwrap();
        bus.set_measured_reads(Some(Box::leak(Box::new(
            bus::measured::MeasuredReads::parse("start\tend\n20045020\t2004503f\n").unwrap(),
        ))));
        for (k, p) in code.iter().enumerate() {
            bus.write(CODE + 2 * k as u32, Width::B2, u64::from(*p))
                .unwrap();
        }
        // R7 += 1; RTI
        for (k, p) in [0x640fu64, 0x0011].iter().enumerate() {
            bus.write(HANDLER + 2 * k as u32, Width::B2, *p).unwrap();
        }
        let mut cpu = Translator::new();
        cpu.set_tier_after(1);
        assert!(cpu.set_pinned(pinned) || !pinned);
        let mut c = TimingConfig::new();
        c.block_mode = true;
        cpu.keep_timing_model(c);
        cpu.reset(CODE);
        cpu.interp_mut().cec_mut().evt[11] = HANDLER;
        let g = cpu.regs_mut();
        g.ipend = if user { 0 } else { 1 << 15 };
        g.imask |= 1 << 11;
        g.syscfg |= syscfg;
        g.p[..5].copy_from_slice(&[PORT, DATA, PLAIN, CORE, PORT + 2]);
        g.r = std::array::from_fn(|k| 0x9e37_79b9u32.wrapping_mul(k as u32 + 1));
        Side {
            cpu,
            bus,
            log,
            now: 0,
            clock: 0,
        }
    }

    fn turn(&mut self, cycles: u64, overrun: u64) -> (u64, Exit) {
        self.bus.begin_turn(self.now, 400_000_000, self.clock);
        let b = Budget::cycles(cycles).with_overrun(overrun);
        let r = self.cpu.run(&mut self.bus, b);
        self.bus.end_turn();
        self.clock += r.0;
        self.now += 5 * r.0 / 2;
        r
    }

    fn snap(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.cpu.snapshot(&mut v).unwrap();
        self.bus.snapshot(&mut v).unwrap();
        v
    }
}

#[test]
fn mmr_accesses_are_the_same_in_both_compiled_tiers() {
    let (mut accesses, mut ends, mut direct) = (0, 0, 0);
    for seed in 0..if cfg!(debug_assertions) { 20 } else { 120 } {
        let mut r = Rng(seed);
        let code = program(&mut r, seed % 3 == 0);
        // SYSCFG: CCEN, and MPWEN (writes to MMRs are posted)
        let syscfg = 2 | [0, 0x200][r.below(2) as usize];
        let user = seed % 10 == 9;
        let [mut a, mut b] = [true, false].map(|p| Side::new(p, &code, syscfg, user));
        let long = [40, 400, 5000][r.below(3) as usize];
        for turn in 0..300 {
            let (n, over) = (1 + r.below(long), [0, 20, 200][r.below(3) as usize]);
            let (x, y) = (a.turn(n, over), b.turn(n, over));
            let what = format!("seed {seed}, turn {turn} of {n}, {over}");
            assert_eq!(x, y, "{what}");
            assert_eq!(a.cpu.regs(), b.cpu.regs(), "{what}");
            assert_eq!(a.log.borrow().len(), b.log.borrow().len(), "{what}");
            if x.1 != Exit::Budget {
                ends += 1;
                break;
            }
        }
        assert_eq!(*a.log.borrow(), *b.log.borrow(), "seed {seed}");
        assert!(a.snap() == b.snap(), "seed {seed}: snapshots");
        accesses += a.log.borrow().len();
        direct += a.cpu.pin_stats().unwrap().mem_lean;
    }
    eprintln!("{accesses} accesses to the device, {direct} direct, {ends} ended in a fault");
    assert!(accesses > 5_000 && direct > 5_000 && ends > 2);
}
