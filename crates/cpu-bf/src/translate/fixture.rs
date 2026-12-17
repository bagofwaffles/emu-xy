//! The translator behind the oracle fixture runner's `FixtureCpu` (`docs/fixtures.md`): the
//! same contract as `interp::fixture::FixtureInterp`, with the core in flat-memory mode and one
//! instruction per `step`. A one-instruction budget makes the dispatcher translate and run
//! single-instruction blocks, so every instruction of the corpus exercises the compiled form of
//! its operation (or the slow path) rather than the interpreter's step loop.
//!
//! Translations survive from one case of a function to the next: `reset` zeroes only the pages
//! the previous case's stores touched (every other page is unchanged from the fixture's load),
//! and `load` writes and invalidates only where the bytes differ. The result is the same memory
//! a fresh `FlatMem` would hold after the runner's loads.

use std::collections::HashSet;

use cpu_api::{Bus, BusFault, Cpu, Exit, HaltReason, IrqLines, Regs, Width};
use oracle::cpu::{FixtureCpu, MemoryHooks, StepResult};

use super::Translator;
use crate::interp::fixture::{get, place, set, FlatMem};

const PAGE: u32 = 4096;

/// The bus of one `step`: the flat memory with the runner's hooks on data accesses, tracking
/// the pages stores touch.
struct HookedBus<'a> {
    mem: &'a mut FlatMem,
    dirty: &'a mut HashSet<u32>,
    hooks: &'a mut dyn MemoryHooks,
}

impl Bus for HookedBus<'_> {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let n = usize::from(width.bytes());
        let mut b = [0u8; 8];
        self.mem.read(addr, &mut b[..n]);
        self.hooks.read(addr, &mut b[..n]);
        Ok(u64::from_le_bytes(b))
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        let n = usize::from(width.bytes());
        let b = value.to_le_bytes();
        self.mem.write(addr, &b[..n]);
        self.dirty.insert(addr / PAGE);
        self.dirty.insert(addr.wrapping_add(n as u32 - 1) / PAGE);
        self.hooks.write(addr, &b[..n]);
        Ok(())
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let n = usize::from(width.bytes());
        let mut b = [0u8; 8];
        self.mem.read(addr, &mut b[..n]);
        Ok(u64::from_le_bytes(b))
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        None
    }
}

pub struct FixtureTranslator {
    pub cpu: Translator,
    pub mem: FlatMem,
    dirty: HashSet<u32>,
}

impl Default for FixtureTranslator {
    fn default() -> Self {
        FixtureTranslator::new()
    }
}

impl FixtureTranslator {
    pub fn new() -> FixtureTranslator {
        let mut cpu = Translator::new();
        cpu.set_flat_memory(true);
        // The fixtures test translated code: compile on the first dispatch.
        cpu.set_tier_after(1);
        FixtureTranslator {
            cpu,
            mem: FlatMem::default(),
            dirty: HashSet::new(),
        }
    }
}

impl FixtureCpu for FixtureTranslator {
    fn reset(&mut self) {
        // The interpreter's reset (registers, CEC, CPLBs, mode) without the translator's
        // cache flush: the code pages are unchanged until `load` says otherwise.
        self.cpu.interp.reset(0);
        self.cpu.exc = None;
        self.cpu.halt = None;
        *self.cpu.regs_mut() = Regs::default();
        self.cpu.interp.emudat = 0;
        let zero = [0u8; PAGE as usize];
        for page in std::mem::take(&mut self.dirty) {
            self.mem.write(page * PAGE, &zero);
            self.cpu.invalidate(page * PAGE, page * PAGE + PAGE);
        }
    }

    fn set_reg(&mut self, name: &str, value: u64) -> Result<(), String> {
        let p = place(name).ok_or_else(|| format!("unknown register {name}"))?;
        let mut emudat = self.cpu.interp.emudat;
        set(self.cpu.regs_mut(), &mut emudat, p, value);
        self.cpu.interp.emudat = emudat;
        Ok(())
    }

    fn get_reg(&self, name: &str) -> Option<u64> {
        place(name).map(|p| get(self.cpu.regs(), self.cpu.interp.emudat, p))
    }

    fn load(&mut self, addr: u32, bytes: &[u8]) {
        let mut cur = vec![0u8; bytes.len()];
        self.mem.read(addr, &mut cur);
        if cur == bytes {
            return;
        }
        self.mem.write(addr, bytes);
        // Loaded data counts as dirty too: the next case may not reload it.
        let end = addr.wrapping_add(bytes.len() as u32);
        for page in addr / PAGE..=end.wrapping_sub(1) / PAGE {
            self.dirty.insert(page);
        }
        self.cpu.invalidate(addr, end);
    }

    fn read(&self, addr: u32, buf: &mut [u8]) {
        self.mem.read(addr, buf);
    }

    fn step(&mut self, hooks: &mut dyn MemoryHooks) -> StepResult {
        let mut bus = HookedBus {
            mem: &mut self.mem,
            dirty: &mut self.dirty,
            hooks,
        };
        let (_, exit) = self.cpu.run(&mut bus, cpu_api::Budget::ONE_INSTRUCTION);
        match exit {
            Exit::Budget => StepResult::Ok,
            Exit::Fault(e) => {
                self.cpu.interp.stopped = None;
                StepResult::Fault(format!("{e}"))
            }
            Exit::Halt(HaltReason::DoubleFault) => {
                self.cpu.interp.stopped = None;
                StepResult::Fault("double fault".into())
            }
            other => StepResult::Fault(format!("unexpected exit {other:?}")),
        }
    }
}
