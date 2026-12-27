//! Unsigned arithmetic. The accumulating MACs of the unsigned modes (FU, TFU, IU, with the (M)
//! option too) saturate between 0 and all ones: the interpreter against known words, and both
//! tiers of the translator against the interpreter. The add and shift wraps.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use cpu_api::{Budget, Bus, BusFault, Cpu, IrqLines, RamWindow, Regs, Width};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;

const CODE_BASE: u32 = 0x11a0_0000;
const CODE_LEN: u32 = 0x1_0000;

/// One page range of RAM at its own address in a reserved 4 GiB, as the pinned tier wants it.
struct RamBus(*mut u8);

impl RamBus {
    fn new() -> RamBus {
        // SAFETY: a fresh private mapping, of which one range becomes usable; it is never
        // unmapped, for a test's process ends soon.
        unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
            let base = libc::mmap(std::ptr::null_mut(), 1 << 32, libc::PROT_NONE, flags, -1, 0);
            assert_ne!(base, libc::MAP_FAILED);
            let ram = base.cast::<u8>().add(CODE_BASE as usize);
            let all = libc::PROT_READ | libc::PROT_WRITE;
            assert_eq!(libc::mprotect(ram.cast(), CODE_LEN as usize, all), 0);
            RamBus(ram)
        }
    }

    fn at(&self, addr: u32, len: usize) -> Result<*mut u8, BusFault> {
        let at = addr.wrapping_sub(CODE_BASE) as usize;
        if at + len > CODE_LEN as usize {
            return Err(BusFault::Unmapped { addr });
        }
        // SAFETY: inside the range that `new` opened.
        Ok(unsafe { self.0.add(at) })
    }

    fn write_mem(&mut self, addr: u32, data: &[u8]) {
        let p = self.at(addr, data.len()).unwrap();
        // SAFETY: `at` checked the length.
        unsafe { p.copy_from(data.as_ptr(), data.len()) }
    }
}

impl Bus for RamBus {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let mut b = [0u8; 8];
        let n = width.bytes() as usize;
        // SAFETY: as in `write_mem`.
        unsafe { b.as_mut_ptr().copy_from(self.at(addr, n)?, n) };
        Ok(u64::from_le_bytes(b))
    }
    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.at(addr, width.bytes() as usize)?;
        self.write_mem(addr, &value.to_le_bytes()[..width.bytes() as usize]);
        Ok(())
    }
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.read(addr, width)
    }
    fn poll_irq(&mut self) -> Option<IrqLines> {
        None
    }
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        // SAFETY: the range lives as long as the process.
        sink(unsafe { RamWindow::new(CODE_BASE, CODE_LEN, self.0, true) });
    }
    fn ram_epoch(&self) -> Option<u64> {
        Some(1)
    }
}

const ACC: [u64; 8] = [
    0,
    1,
    0x7f_ffff_ffff,
    0x80_0000_0000,
    0xff_ffff_ffff,
    0xff_ffff_0000,
    0x00_ffff_ffff,
    0x12_3456_789a,
];
const WORDS: [u32; 7] = [
    0,
    1,
    0xffff_ffff,
    0x8000_0000,
    0x7fff_ffff,
    0x8000_ffff,
    0x1234_5678,
];

fn program(w: u32) -> Vec<u8> {
    // the instruction, then a jump to itself
    [(w >> 16) as u16, w as u16, 0x2000]
        .iter()
        .flat_map(|h| h.to_le_bytes())
        .collect()
}

fn set(r: &mut Regs, x: u32, y: u32, a0: u64, a1: u64, astat: u32) {
    r.pc = CODE_BASE;
    r.r = [0x5555_5555; 8];
    r.r[2] = x;
    r.r[3] = y;
    r.a0 = a0;
    r.a1 = a1;
    r.astat = astat;
}

#[test]
fn known_words() {
    let run = |w: u32, x: u32, y: u32, a0: u64, a1: u64| {
        let mut c = Interp::new();
        let mut b = RamBus::new();
        c.reset(CODE_BASE);
        b.write_mem(CODE_BASE, &program(w));
        set(c.regs_mut(), x, y, a0, a1, 0);
        c.run(&mut b, Budget::instructions(1));
        (c.regs().a0, c.regs().a1, c.regs().astat >> 16 & 3)
    };
    let av0 = 3; // AV0 and AV0S
                 // A0 += R2.L * R3.L (FU), A0 -= the same
    let add = 0xc003_0800 | 4 << 21 | 2 << 3 | 3;
    let sub = 0xc003_1000 | 4 << 21 | 2 << 3 | 3;
    assert_eq!(run(add, 2, 3, 0x7f_ffff_ffff, 0), (0x80_0000_0005, 0, 0));
    assert_eq!(run(add, 2, 3, 0xff_ffff_fffe, 0), (0xff_ffff_ffff, 0, av0));
    assert_eq!(run(sub, 2, 3, 5, 0), (0, 0, av0));
    assert_eq!(run(sub, 2, 3, 0x80_0000_0000, 0), (0x7f_ffff_fffa, 0, 0));
    // A1:0 += R2 * R3 (FU), A1:0 -= the same
    let add = 0xc201_0800 | 4 << 21 | 2 << 3 | 3;
    let sub = 0xc201_1000 | 4 << 21 | 2 << 3 | 3;
    assert_eq!(
        run(add, 2, 3, 0xffff_ffff, 0x7f_ffff_ffff),
        (5, 0x80_0000_0000, 0)
    );
    assert_eq!(
        run(add, 2, 3, 0xffff_ffff, 0xff_ffff_ffff),
        (0xffff_ffff, 0xff_ffff_ffff, av0)
    );
    assert_eq!(run(sub, 2, 3, 5, 0), (0, 0, av0));
}

fn tiers(words: &[u32]) {
    for pinned in [false, true] {
        let mut t = Translator::new();
        assert!(t.set_pinned(pinned));
        let mut i = Interp::new();
        let (mut bi, mut bt) = (RamBus::new(), RamBus::new());
        i.reset(CODE_BASE);
        t.reset(CODE_BASE);
        let mut ran = 0;
        for &w in words {
            let code = program(w);
            bi.write_mem(CODE_BASE, &code);
            bt.write_mem(CODE_BASE, &code);
            t.invalidate(CODE_BASE, CODE_BASE + code.len() as u32);
            'operands: for (n, &x) in WORDS.iter().enumerate() {
                for &y in &WORDS {
                    for &a in &ACC {
                        let astat = [0, 0x030f_1108][n & 1];
                        let other = ACC[(n * 3 + 1) % ACC.len()];
                        let (a0, a1) = if n & 2 == 0 { (a, other) } else { (other, a) };
                        set(i.regs_mut(), x, y, a0, a1, astat);
                        set(t.regs_mut(), x, y, a0, a1, astat);
                        let ri = i.run(&mut bi, Budget::instructions(2));
                        let rt = t.run(&mut bt, Budget::instructions(2));
                        let what =
                            format!("{w:#010x} pinned {pinned} {x:#x} {y:#x} {a0:#x} {a1:#x}");
                        assert_eq!(ri, rt, "{what}");
                        assert_eq!(i.regs(), t.regs(), "{what}");
                        if ri.0 != 2 {
                            // no such instruction: the same on both, whatever the operands
                            i.reset(CODE_BASE);
                            t.reset(CODE_BASE);
                            break 'operands;
                        }
                        ran += 1;
                    }
                }
            }
        }
        assert!(ran > 10_000, "{ran}");
        if let Some(p) = t.pin_stats() {
            assert!(!pinned || p.entries_fast + p.entries_precise > 0, "{p:?}");
        }
    }
}

#[test]
fn mac16_in_both_tiers() {
    let mut words = Vec::new();
    for mode in [4u32, 6, 12] {
        for mm in 0..2 {
            for ops in 0..16u32 {
                for out in [
                    0u32,
                    1 << 13,
                    1 << 18,
                    1 << 18 | 1 << 13,
                    1 << 19 | 1 << 18 | 1 << 13,
                ] {
                    let halves = if ops & 1 == 0 { 0 } else { 0xc600 };
                    words.push(
                        0xc000_0000
                            | mode << 21
                            | mm << 20
                            | (ops >> 2) << 16
                            | (ops & 3) << 11
                            | out
                            | halves
                            | 4 << 6
                            | 2 << 3
                            | 3,
                    );
                }
            }
        }
    }
    tiers(&words);
}

#[test]
fn mac32_in_both_tiers() {
    let mut words = Vec::new();
    for mode in 0..16u32 {
        for op in 0..4u32 {
            for out in [0u32, 1 << 13, 1 << 19 | 1 << 13] {
                words.push(0xc201_0000 | mode << 21 | op << 11 | out | 4 << 6 | 2 << 3 | 3);
            }
        }
    }
    tiers(&words);
}

/// `Dreg = (Dreg + Dreg) << 1` and `<< 2` wrap (PRM p. 8-15, "Saturation is not supported"); V
/// says that bits were lost. The translator leaves it to the interpreter.
#[test]
fn add_and_shift_wraps() {
    let run = |op: u32, x: u32, y: u32| {
        let mut c = Interp::new();
        let mut b = RamBus::new();
        c.reset(CODE_BASE);
        b.write_mem(CODE_BASE, &program(op << 16));
        set(c.regs_mut(), x, y, 0, 0, 0);
        c.run(&mut b, Budget::instructions(1));
        (c.regs().r[2], c.regs().astat >> 24 & 1)
    };
    // R2 = (R2 + R3) << 1, << 2
    let (by1, by2) = (0x411a, 0x415a);
    assert_eq!(run(by1, 3, 4), (14, 0));
    assert_eq!(run(by2, 3, 4), (28, 0));
    assert_eq!(run(by1, 0x7000_0000, 1), (0xe000_0002, 1));
    assert_eq!(run(by2, 0x7000_0001, 0), (0xc000_0004, 1));
}
