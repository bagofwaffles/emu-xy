//! The interpreter behind the oracle fixture runner's `FixtureCpu` (`docs/fixtures.md`,
//! `oracle::cpu`): a flat byte memory in place of the bus, registers by the fixtures' register
//! names, one instruction per `step` with every data load and store reported to the runner's
//! hooks (a load's bytes may be replaced by the fixture's `read_seq`).
//!
//! The contract's departures from the real core are the interpreter's flat-memory mode
//! (`Interp::set_flat_memory`): MMR addresses are plain bytes, no CPLB or mode checks, no event
//! delivery, an exception ends the step as a fault, `IDLE` and `EMUEXCPT` complete as no-ops.
//! Hardware loops and the cache-control post-increments run as on the core.

use std::collections::HashMap;

use cpu_api::{Bus, BusFault, Cpu, Exit, HaltReason, IrqLines, Regs, Width};
use oracle::cpu::{FixtureCpu, MemoryHooks, StepResult};

use super::alu::CC;
use super::Interp;

const PAGE: u32 = 4096;

/// A flat 32-bit byte space in 4 KB pages; bytes never written read as zero.
#[derive(Default)]
pub struct FlatMem {
    pages: HashMap<u32, Box<[u8; PAGE as usize]>>,
}

impl FlatMem {
    pub fn clear(&mut self) {
        self.pages.clear();
    }

    pub fn read(&self, addr: u32, buf: &mut [u8]) {
        for (i, b) in buf.iter_mut().enumerate() {
            let a = addr.wrapping_add(i as u32);
            *b = match self.pages.get(&(a / PAGE)) {
                Some(p) => p[(a % PAGE) as usize],
                None => 0,
            };
        }
    }

    pub fn write(&mut self, addr: u32, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            let a = addr.wrapping_add(i as u32);
            let p = self
                .pages
                .entry(a / PAGE)
                .or_insert_with(|| Box::new([0u8; PAGE as usize]));
            p[(a % PAGE) as usize] = *b;
        }
    }

    fn read_u64(&self, addr: u32, width: Width) -> u64 {
        let mut b = [0u8; 8];
        let n = usize::from(width.bytes());
        self.read(addr, &mut b[..n]);
        u64::from_le_bytes(b)
    }
}

/// The bus the interpreter sees during one `step`: the flat memory with the runner's hooks on
/// data accesses. Fetches are not reported (the contract allows either).
struct HookedBus<'a> {
    mem: &'a mut FlatMem,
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
        self.hooks.write(addr, &b[..n]);
        Ok(())
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        Ok(self.mem.read_u64(addr, width))
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        None
    }
}

/// The interpreter with a flat memory, as the fixture runner drives it.
pub struct FixtureInterp {
    pub cpu: Interp,
    pub mem: FlatMem,
}

impl Default for FixtureInterp {
    fn default() -> Self {
        FixtureInterp::new()
    }
}

impl FixtureInterp {
    pub fn new() -> FixtureInterp {
        let mut cpu = Interp::new();
        cpu.set_flat_memory(true);
        FixtureInterp {
            cpu,
            mem: FlatMem::default(),
        }
    }
}

/// A fixture register name as a place in `Regs`.
pub(crate) enum Place {
    R(usize),
    P(usize),
    Sp,
    Fp,
    Usp,
    I(usize),
    M(usize),
    B(usize),
    L(usize),
    A0,
    A1,
    Lc(usize),
    Lt(usize),
    Lb(usize),
    Rets,
    Reti,
    Retx,
    Retn,
    Rete,
    Astat,
    Cc,
    Cycles,
    Cycles2,
    Seqstat,
    Syscfg,
    Imask,
    Ipend,
    Ilat,
    Emudat,
    Pc,
    /// One ASTAT bit by its fixture register name (AZ, AN, AC0, AC0_COPY, AC1, AV0, AV0S, AV1,
    /// AV1S, V, V_COPY, VS, AQ, RND_MOD).
    AstatBit(u32),
}

pub(crate) fn place(name: &str) -> Option<Place> {
    let idx = |s: &str, max: usize| -> Option<usize> {
        let n = s.parse::<usize>().ok()?;
        (n < max).then_some(n)
    };
    Some(match name {
        "SP" => Place::Sp,
        "FP" => Place::Fp,
        "USP" => Place::Usp,
        "A0" => Place::A0,
        "A1" => Place::A1,
        "RETS" => Place::Rets,
        "RETI" => Place::Reti,
        "RETX" => Place::Retx,
        "RETN" => Place::Retn,
        "RETE" => Place::Rete,
        "ASTAT" => Place::Astat,
        "CC" => Place::Cc,
        "AZ" => Place::AstatBit(super::alu::AZ),
        "AN" => Place::AstatBit(super::alu::AN),
        "AC0_COPY" => Place::AstatBit(super::alu::AC0_COPY),
        "V_COPY" => Place::AstatBit(super::alu::V_COPY),
        "AQ" => Place::AstatBit(super::alu::AQ),
        "RND_MOD" => Place::AstatBit(super::alu::RND_MOD),
        "AC0" => Place::AstatBit(super::alu::AC0),
        "AC1" => Place::AstatBit(super::alu::AC1),
        "AV0" => Place::AstatBit(super::alu::AV0),
        "AV0S" => Place::AstatBit(super::alu::AV0S),
        "AV1" => Place::AstatBit(super::alu::AV1),
        "AV1S" => Place::AstatBit(super::alu::AV1S),
        "V" => Place::AstatBit(super::alu::V),
        "VS" => Place::AstatBit(super::alu::VS),
        "CYCLES" => Place::Cycles,
        "CYCLES2" => Place::Cycles2,
        "SEQSTAT" => Place::Seqstat,
        "SYSCFG" => Place::Syscfg,
        "IMASK" => Place::Imask,
        "IPEND" => Place::Ipend,
        "ILAT" => Place::Ilat,
        "EMUDAT" => Place::Emudat,
        "PC" => Place::Pc,
        _ => {
            let (k, n) = name.split_at(name.len().checked_sub(1)?);
            match k {
                "R" => Place::R(idx(n, 8)?),
                "P" => Place::P(idx(n, 6)?),
                "I" => Place::I(idx(n, 4)?),
                "M" => Place::M(idx(n, 4)?),
                "B" => Place::B(idx(n, 4)?),
                "L" => Place::L(idx(n, 4)?),
                "LC" => Place::Lc(idx(n, 2)?),
                "LT" => Place::Lt(idx(n, 2)?),
                "LB" => Place::Lb(idx(n, 2)?),
                _ => return None,
            }
        }
    })
}

pub(crate) fn get(regs: &Regs, emudat: u32, p: Place) -> u64 {
    match p {
        Place::R(n) => u64::from(regs.r[n]),
        Place::P(n) => u64::from(regs.p[n]),
        Place::Sp => u64::from(regs.sp),
        Place::Fp => u64::from(regs.fp),
        Place::Usp => u64::from(regs.usp),
        Place::I(n) => u64::from(regs.i[n]),
        Place::M(n) => u64::from(regs.m[n]),
        Place::B(n) => u64::from(regs.b[n]),
        Place::L(n) => u64::from(regs.l[n]),
        Place::A0 => regs.a0 & 0xff_ffff_ffff,
        Place::A1 => regs.a1 & 0xff_ffff_ffff,
        Place::Lc(n) => u64::from(regs.lc[n]),
        Place::Lt(n) => u64::from(regs.lt[n]),
        Place::Lb(n) => u64::from(regs.lb[n]),
        Place::Rets => u64::from(regs.rets),
        Place::Reti => u64::from(regs.reti),
        Place::Retx => u64::from(regs.retx),
        Place::Retn => u64::from(regs.retn),
        Place::Rete => u64::from(regs.rete),
        Place::Astat => u64::from(regs.astat),
        Place::Cc => u64::from(regs.astat & CC != 0),
        Place::AstatBit(b) => u64::from(regs.astat & b != 0),
        Place::Cycles => u64::from(regs.cycles),
        Place::Cycles2 => u64::from(regs.cycles2),
        Place::Seqstat => u64::from(regs.seqstat),
        Place::Syscfg => u64::from(regs.syscfg),
        Place::Imask => u64::from(regs.imask),
        Place::Ipend => u64::from(regs.ipend),
        Place::Ilat => u64::from(regs.ilat),
        Place::Emudat => u64::from(emudat),
        Place::Pc => u64::from(regs.pc),
    }
}

pub(crate) fn set(regs: &mut Regs, emudat: &mut u32, p: Place, v: u64) {
    let w = v as u32;
    match p {
        Place::R(n) => regs.r[n] = w,
        Place::P(n) => regs.p[n] = w,
        Place::Sp => regs.sp = w,
        Place::Fp => regs.fp = w,
        Place::Usp => regs.usp = w,
        Place::I(n) => regs.i[n] = w,
        Place::M(n) => regs.m[n] = w,
        Place::B(n) => regs.b[n] = w,
        Place::L(n) => regs.l[n] = w,
        Place::A0 => regs.a0 = v & 0xff_ffff_ffff,
        Place::A1 => regs.a1 = v & 0xff_ffff_ffff,
        Place::Lc(n) => regs.lc[n] = w,
        Place::Lt(n) => regs.lt[n] = w,
        Place::Lb(n) => regs.lb[n] = w,
        Place::Rets => regs.rets = w,
        Place::Reti => regs.reti = w,
        Place::Retx => regs.retx = w,
        Place::Retn => regs.retn = w,
        Place::Rete => regs.rete = w,
        Place::Astat => regs.astat = w,
        Place::Cc => {
            regs.astat = if v & 1 != 0 {
                regs.astat | CC
            } else {
                regs.astat & !CC
            }
        }
        Place::AstatBit(b) => {
            regs.astat = if v & 1 != 0 {
                regs.astat | b
            } else {
                regs.astat & !b
            }
        }
        Place::Cycles => regs.cycles = w,
        Place::Cycles2 => regs.cycles2 = w,
        Place::Seqstat => regs.seqstat = w,
        Place::Syscfg => regs.syscfg = w,
        Place::Imask => regs.imask = w,
        Place::Ipend => regs.ipend = w,
        Place::Ilat => regs.ilat = w,
        Place::Emudat => *emudat = w,
        Place::Pc => regs.pc = w,
    }
}

impl FixtureCpu for FixtureInterp {
    fn reset(&mut self) {
        self.cpu.reset(0);
        // The fixture's initial state is every register zero, IPEND included: the flat mode
        // makes the core supervisor regardless.
        *self.cpu.regs_mut() = Regs::default();
        self.cpu.emudat = 0;
        self.mem.clear();
    }

    fn set_reg(&mut self, name: &str, value: u64) -> Result<(), String> {
        let p = place(name).ok_or_else(|| format!("unknown register {name}"))?;
        let mut emudat = self.cpu.emudat;
        set(self.cpu.regs_mut(), &mut emudat, p, value);
        self.cpu.emudat = emudat;
        Ok(())
    }

    fn get_reg(&self, name: &str) -> Option<u64> {
        place(name).map(|p| get(self.cpu.regs(), self.cpu.emudat, p))
    }

    fn load(&mut self, addr: u32, bytes: &[u8]) {
        self.mem.write(addr, bytes);
    }

    fn read(&self, addr: u32, buf: &mut [u8]) {
        self.mem.read(addr, buf);
    }

    fn step(&mut self, hooks: &mut dyn MemoryHooks) -> StepResult {
        let mut bus = HookedBus {
            mem: &mut self.mem,
            hooks,
        };
        let (_, exit) = self.cpu.run(&mut bus, cpu_api::Budget::ONE_INSTRUCTION);
        match exit {
            Exit::Budget => StepResult::Ok,
            Exit::Fault(e) => {
                self.cpu.stopped = None;
                StepResult::Fault(format!("{e}"))
            }
            Exit::Halt(HaltReason::DoubleFault) => {
                self.cpu.stopped = None;
                StepResult::Fault("double fault".into())
            }
            other => StepResult::Fault(format!("unexpected exit {other:?}")),
        }
    }
}
