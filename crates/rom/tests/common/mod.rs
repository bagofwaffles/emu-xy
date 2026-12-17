//! Shared test support: a test-only flash window device, a core whose "instructions" are Rust
//! functions, synthetic LDR streams, a trace sink, a seeded generator.
#![allow(dead_code)]

use bus::{CoreId, Device, DeviceCtx, MemoryMap, MmrRead, MmrWrite, Range, SystemBus};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{Budget, Bus, Cpu, ExcCause, Exception, Exit, HaltReason, Hooks, Ivg, MmrEvent};
use cpu_api::{Regs, TrapSlot, Traps, Width};
use rom::ldr::BlockHeader;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// SplitMix64 (Steele, Lea and Flood 2014), as the bus crate's tests use.
pub struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

/// A read-only flash behind the SPI2 window: test-only stand-in for the `devices` SPI2
/// window device. Serves little-endian reads of any width inside the image.
pub struct FlashWindow {
    pub data: Vec<u8>,
}

impl Device for FlashWindow {
    fn name(&self) -> &str {
        "testflash"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(rom::FLASH_WINDOW, self.data.len() as u32)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let off = (addr - rom::FLASH_WINDOW) as usize;
        let n = usize::from(width.bytes());
        if off + n > self.data.len() {
            return MmrRead::Backing;
        }
        let mut b = [0u8; 8];
        b[..n].copy_from_slice(&self.data[off..off + n]);
        MmrRead::Value(u64::from_le_bytes(b))
    }

    fn write(&mut self, _: &mut DeviceCtx<'_>, _: u32, _: Width, _: u64) -> MmrWrite {
        MmrWrite::Backing
    }

    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }

    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// A shared, ordered list of MMR trace lines in the reference boot emulator's format.
#[derive(Clone, Default)]
pub struct Trace(pub Rc<RefCell<Vec<String>>>);

impl Trace {
    pub fn lines(&self) -> Vec<String> {
        self.0.borrow().clone()
    }

    pub fn install(&self, bus: &mut SystemBus) {
        let t = self.0.clone();
        bus.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
            let s = match e {
                MmrEvent::Read { addr, width, value } => {
                    format!("r {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Write { addr, width, value } => {
                    format!("w {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Line(l) => l.to_string(),
            };
            t.borrow_mut().push(s);
        })));
    }
}

/// A bus with the BF703 map (DDR of `ddr` bytes), the flash window over `flash`, `RCU0_STAT`
/// preset to `stat`, and a trace.
pub fn bus_with(flash: Vec<u8>, stat: u32, ddr: u32) -> (SystemBus, Trace) {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(ddr));
    if !flash.is_empty() {
        bus.add_device(Box::new(FlashWindow { data: flash }))
            .unwrap();
    }
    bus.mmr_init(rom::RCU0_STAT, stat);
    let t = Trace::default();
    t.install(&mut bus);
    (bus, t)
}

/// One synthetic LDR block: header (checksum computed) and payload.
pub fn blk(flags: u16, addr: u32, arg: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = BlockHeader::encode(flags | 4, addr, payload.len() as u32, arg).to_vec();
    v.extend_from_slice(payload);
    v
}

/// A FILL block (header only).
pub fn fill_blk(addr: u32, count: u32, word: u32) -> Vec<u8> {
    BlockHeader::encode(rom::ldr::flags::FILL | 4, addr, count, word).to_vec()
}

/// Bytes `0, 1, 2, ...` offset by `seed`.
pub fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

/// What a guest function does when it ends.
pub enum GuestRet {
    /// `RTS`: continue at RETS.
    Rts,
    /// The function set the PC itself (a `CALL` or `JUMP` it performed).
    Continue,
    /// Stop the core.
    Halt,
}

pub type GuestFn = Box<dyn FnMut(&mut Regs, &mut dyn Bus) -> GuestRet>;

/// A core whose code is Rust: each address in `funcs` is a whole function, executed as one
/// "instruction". Honours PC writes; traps on its slots' union when asked (unless built without trap
/// support, to test the adaptor's single-stepping fallback).
pub struct GuestCpu {
    pub regs: Regs,
    pub funcs: BTreeMap<u32, GuestFn>,
    pub calls: Rc<RefCell<Vec<u32>>>,
    /// Every `invalidate(start, end)` the core received, as `(start, len)`: what `RomCore`
    /// reports of the model's writes (`docs/rom.md`, "Invalidation").
    pub invalidated: Rc<RefCell<Vec<(u32, u32)>>>,
    trap_ok: bool,
    traps: [Traps; 3],
    cycles: u64,
    halted: bool,
}

impl GuestCpu {
    pub fn new(trap_ok: bool) -> GuestCpu {
        GuestCpu {
            regs: Regs::reset(0),
            funcs: BTreeMap::new(),
            calls: Rc::default(),
            invalidated: Rc::default(),
            trap_ok,
            traps: [Traps::EMPTY, Traps::EMPTY, Traps::EMPTY],
            cycles: 0,
            halted: false,
        }
    }

    pub fn func(
        mut self,
        addr: u32,
        f: impl FnMut(&mut Regs, &mut dyn Bus) -> GuestRet + 'static,
    ) -> GuestCpu {
        self.funcs.insert(addr, Box::new(f));
        self
    }
}

impl Cpu for GuestCpu {
    fn invalidate(&mut self, start: u32, end: u32) {
        self.invalidated
            .borrow_mut()
            .push((start, end.wrapping_sub(start)));
    }

    fn reset(&mut self, entry: u32) {
        self.regs = Regs::reset(entry);
        self.cycles = 0;
        self.halted = false;
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        let mut used = 0u64;
        let mut n = 0u64;
        loop {
            if self.halted {
                return (used, Exit::Halt(HaltReason::ScriptEnd));
            }
            if used >= budget.cycles || n >= budget.instructions {
                return (used, Exit::Budget);
            }
            let pc = self.regs.pc;
            if self.traps.iter().any(|t| t.contains(pc)) {
                return (used, Exit::Breakpoint(pc));
            }
            let Some(f) = self.funcs.get_mut(&pc) else {
                return (
                    used,
                    Exit::Fault(Exception {
                        cause: ExcCause::FetchAccess,
                        pc,
                        addr: Some(pc),
                    }),
                );
            };
            self.calls.borrow_mut().push(pc);
            let r = f(&mut self.regs, bus);
            used += 1;
            n += 1;
            self.cycles += 1;
            match r {
                GuestRet::Rts => self.regs.pc = self.regs.rets,
                GuestRet::Continue => {}
                GuestRet::Halt => {
                    self.halted = true;
                    return (used, Exit::Halt(HaltReason::ScriptEnd));
                }
            }
        }
    }

    fn raise(&mut self, ivg: Ivg) {
        self.regs.ilat |= u32::from(ivg.bit());
    }

    fn lower(&mut self, _ivg: Ivg) {}

    fn regs(&self) -> &Regs {
        &self.regs
    }

    fn regs_mut(&mut self) -> &mut Regs {
        &mut self.regs
    }

    fn cycles(&self) -> u64 {
        self.cycles
    }

    fn advance_idle(&mut self, cycles: u64) {
        self.cycles += cycles;
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.regs.write_to(w)?;
        w.put_u64(self.cycles)?;
        w.put_u8(u8::from(self.halted))
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.regs = Regs::read_from(r)?;
        self.cycles = r.get_u64()?;
        self.halted = r.get_u8()? != 0;
        Ok(())
    }

    fn set_hooks(&mut self, _hooks: Hooks) {}

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        if self.trap_ok {
            self.traps[slot.index()] = traps;
        }
        self.trap_ok
    }

    fn traps(&self, slot: TrapSlot) -> &Traps {
        &self.traps[slot.index()]
    }

    fn instructions(&self) -> Option<u64> {
        Some(self.cycles)
    }
}

/// Bytes of RAM.
pub fn mem(bus: &SystemBus, addr: u32, len: usize) -> Vec<u8> {
    bus.memory(addr, len).expect("mapped").to_vec()
}

/// The environment directory `var` names, if set and existing.
pub fn env_dir(var: &str) -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from(std::env::var_os(var)?);
    p.exists().then_some(p)
}
