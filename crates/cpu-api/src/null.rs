//! A scripted core for tests: [`NullCpu`] executes a list of bus operations instead of
//! instructions, with the interrupt bookkeeping of a real core (ILAT/IMASK/IPEND, idle, wake)
//! but no vectoring. The bus and scheduler tests use it; so can any work package that needs a
//! core-shaped object before `cpu-bf` exists.

use crate::bus::{Bus, Width};
use crate::exc::{ExcCause, Exception};
use crate::hooks::{AccessKind, Hooks, MemAccess};
use crate::irq::Ivg;
use crate::regs::Regs;
use crate::snap::{invalid, SnapRead, SnapWrite};
use crate::{Budget, Cpu, Exit, HaltReason};
use std::io::{Read, Write};

/// One scripted step. Each costs [`NullCpu::cycles_per_op`] cycles unless it says otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// A data load; the value read is recorded in the observation log.
    Read { addr: u32, width: Width },
    /// A data store.
    Write { addr: u32, width: Width, value: u64 },
    /// An instruction fetch of `width` at `addr`.
    Fetch { addr: u32, width: Width },
    /// Spend cycles doing nothing observable.
    Delay(u64),
    /// `IDLE`: end the quantum, wait for an interrupt.
    Idle,
    /// `RTI`: leave the highest-priority active interrupt level.
    Rti,
    /// Set `IMASK` (levels 0–4 are always enabled regardless).
    Imask(u16),
    /// Continue at script index `n` (a loop).
    Jump(usize),
    /// Stop for good.
    Halt,
}

/// What the scripted core observed, in order. Tests compare these between runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// A load returned this value.
    Read { addr: u32, width: Width, value: u64 },
    /// A fetch returned this value.
    Fetch { addr: u32, width: Width, value: u64 },
    /// An interrupt was taken at this level, after this many instructions.
    Irq { level: u8, at_insn: u64 },
    /// A bus access faulted.
    Fault(Exception),
}

/// The scripted core.
pub struct NullCpu {
    script: Vec<Op>,
    ip: usize,
    regs: Regs,
    cycles: u64,
    insns: u64,
    /// Cycles each op costs by default.
    pub cycles_per_op: u64,
    halted: Option<HaltReason>,
    /// Set by `Idle`; cleared when an interrupt is taken. While set, `run` returns at once.
    idle: bool,
    lines: u16,
    log: Vec<Observed>,
    hooks: Hooks,
    base_pc: u32,
    /// The cycles of the current run already reported through `Bus::elapse`. Not state.
    reported: u64,
}

impl NullCpu {
    /// A core that will run `script` from its start after `reset`.
    pub fn new(script: Vec<Op>) -> NullCpu {
        NullCpu {
            script,
            ip: 0,
            regs: Regs::reset(0),
            cycles: 0,
            insns: 0,
            cycles_per_op: 1,
            halted: None,
            idle: false,
            lines: 0,
            log: Vec::new(),
            hooks: Hooks::none(),
            base_pc: 0,
            reported: 0,
        }
    }

    /// The observation log so far.
    pub fn observed(&self) -> &[Observed] {
        &self.log
    }

    /// Instructions (ops) executed since reset.
    pub fn instructions(&self) -> u64 {
        self.insns
    }

    /// The script index the core will execute next.
    pub fn ip(&self) -> usize {
        self.ip
    }

    /// Whether the core executed `Halt` or ran off the script's end.
    pub fn halted(&self) -> bool {
        self.halted.is_some()
    }

    fn pc(&self) -> u32 {
        self.base_pc.wrapping_add((self.ip as u32).wrapping_mul(2))
    }

    fn effective_imask(&self) -> u32 {
        self.regs.imask | 0x1f
    }

    /// Take the highest-priority latched, enabled level above the active one, if any.
    fn take_interrupt(&mut self) -> bool {
        let pend = self.regs.ilat & self.effective_imask();
        if pend == 0 {
            return false;
        }
        let lv = pend.trailing_zeros();
        let active = if self.regs.ipend == 0 {
            32
        } else {
            self.regs.ipend.trailing_zeros()
        };
        if lv >= active {
            return false;
        }
        self.regs.ilat &= !(1 << lv);
        self.regs.ipend |= 1 << lv;
        self.regs.reti = self.pc();
        self.log.push(Observed::Irq {
            level: lv as u8,
            at_insn: self.insns,
        });
        true
    }

    fn sync_lines(&mut self, bus: &mut dyn Bus) {
        if let Some(lines) = bus.poll_irq() {
            let rose = lines.rose | (lines.level & !self.lines);
            let fell = self.lines & !lines.level;
            self.lines = lines.level;
            for n in 0..16 {
                if rose & (1 << n) != 0 {
                    self.raise(Ivg::new(n).expect("level < 16"));
                }
                if fell & (1 << n) != 0 {
                    self.lower(Ivg::new(n).expect("level < 16"));
                }
            }
        }
    }

    fn count(&mut self, cycles: u64) {
        self.cycles += cycles;
        if self.regs.cycle_counter_enabled() {
            let c = self.regs.cycles64().wrapping_add(cycles);
            self.regs.set_cycles64(c);
        }
    }
}

impl Cpu for NullCpu {
    fn reset(&mut self, entry: u32) {
        self.base_pc = entry;
        self.ip = 0;
        self.regs = Regs::reset(entry);
        self.regs.syscfg = 0x2; // CCEN: the counter runs, so tests see CYCLES move
        self.cycles = 0;
        self.insns = 0;
        self.halted = None;
        self.idle = false;
        self.lines = 0;
        self.log.clear();
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        // The cycles reported through `Bus::elapse` in this run.
        self.reported = 0;
        let r = self.run_script(bus, budget);
        self.elapse_to(bus, r.0);
        r
    }

    fn raise(&mut self, ivg: Ivg) {
        self.regs.ilat |= u32::from(ivg.bit());
    }

    fn lower(&mut self, _ivg: Ivg) {
        // ILAT keeps what it latched; nothing in the null core samples levels.
    }

    fn regs(&self) -> &Regs {
        &self.regs
    }

    fn regs_mut(&mut self) -> &mut Regs {
        &mut self.regs
    }

    fn cycles(&self) -> u64 {
        self.regs.cycles64()
    }

    fn advance_idle(&mut self, cycles: u64) {
        self.count(cycles);
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"NULLCPU1")?;
        self.regs.write_to(w)?;
        w.put_u64(self.ip as u64)?;
        w.put_u64(self.cycles)?;
        w.put_u64(self.insns)?;
        w.put_u64(self.cycles_per_op)?;
        w.put_u8(match self.halted {
            None => 0,
            Some(HaltReason::ScriptEnd) => 1,
            Some(HaltReason::DoubleFault) => 2,
            Some(HaltReason::Emulation) => 3,
        })?;
        w.put_u8(u8::from(self.idle))?;
        w.put_u16(self.lines)?;
        w.put_u32(self.base_pc)?;
        w.put_u64(self.log.len() as u64)?;
        for o in &self.log {
            match o {
                Observed::Read { addr, width, value } => {
                    w.put_u8(0)?;
                    w.put_u32(*addr)?;
                    w.put_u8(width.bytes())?;
                    w.put_u64(*value)?;
                }
                Observed::Fetch { addr, width, value } => {
                    w.put_u8(1)?;
                    w.put_u32(*addr)?;
                    w.put_u8(width.bytes())?;
                    w.put_u64(*value)?;
                }
                Observed::Irq { level, at_insn } => {
                    w.put_u8(2)?;
                    w.put_u8(*level)?;
                    w.put_u64(*at_insn)?;
                }
                Observed::Fault(e) => {
                    w.put_u8(3)?;
                    w.put_u8(e.cause.code())?;
                    w.put_u32(e.pc)?;
                    w.put_u8(u8::from(e.addr.is_some()))?;
                    w.put_u32(e.addr.unwrap_or(0))?;
                }
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"NULLCPU1", "null cpu")?;
        self.regs = Regs::read_from(r)?;
        self.ip = r.get_u64()? as usize;
        self.cycles = r.get_u64()?;
        self.insns = r.get_u64()?;
        self.cycles_per_op = r.get_u64()?;
        self.halted = match r.get_u8()? {
            0 => None,
            1 => Some(HaltReason::ScriptEnd),
            2 => Some(HaltReason::DoubleFault),
            3 => Some(HaltReason::Emulation),
            _ => return Err(invalid("null cpu: halt reason")),
        };
        self.idle = r.get_u8()? != 0;
        self.lines = r.get_u16()?;
        self.base_pc = r.get_u32()?;
        let n = r.get_u64()?;
        if n > 1 << 32 {
            return Err(invalid("null cpu: log too long"));
        }
        self.log.clear();
        for _ in 0..n {
            let kind = r.get_u8()?;
            let o = match kind {
                0 | 1 => {
                    let addr = r.get_u32()?;
                    let width =
                        Width::from_bytes(r.get_u8()?).ok_or_else(|| invalid("null cpu: width"))?;
                    let value = r.get_u64()?;
                    if kind == 0 {
                        Observed::Read { addr, width, value }
                    } else {
                        Observed::Fetch { addr, width, value }
                    }
                }
                2 => Observed::Irq {
                    level: r.get_u8()?,
                    at_insn: r.get_u64()?,
                },
                3 => {
                    let cause = ExcCause::from_code(r.get_u8()?);
                    let pc = r.get_u32()?;
                    let has = r.get_u8()? != 0;
                    let addr = r.get_u32()?;
                    Observed::Fault(Exception {
                        cause,
                        pc,
                        addr: has.then_some(addr),
                    })
                }
                _ => return Err(invalid("null cpu: observation kind")),
            };
            self.log.push(o);
        }
        Ok(())
    }

    fn set_hooks(&mut self, hooks: Hooks) {
        self.hooks = hooks;
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl NullCpu {
    /// Report the run's progress up to `at` cycles to the bus (`Bus::elapse`).
    fn elapse_to(&mut self, bus: &mut dyn Bus, at: u64) {
        if at > self.reported {
            bus.elapse(at - self.reported);
            self.reported = at;
        }
    }

    fn run_script(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        if let Some(reason) = self.halted {
            return (0, Exit::Halt(reason));
        }
        let start = self.cycles;
        let mut done = 0u64;
        // a data access since the last `yield_requested` check
        let mut accessed = false;
        self.sync_lines(bus);
        loop {
            if self.take_interrupt() {
                self.idle = false;
            }
            if self.idle {
                return (self.cycles - start, Exit::Idle);
            }
            if self.cycles - start >= budget.cycles || done >= budget.instructions {
                return (self.cycles - start, Exit::Budget);
            }
            if std::mem::take(&mut accessed) && bus.yield_requested() {
                return (self.cycles - start, Exit::Budget);
            }
            let Some(op) = self.script.get(self.ip).copied() else {
                self.halted = Some(HaltReason::ScriptEnd);
                return (self.cycles - start, Exit::Halt(HaltReason::ScriptEnd));
            };
            let pc = self.pc();
            if let Some(h) = self.hooks.insn.as_mut() {
                h(pc);
            }
            self.regs.pc = pc;
            self.ip += 1;
            self.insns += 1;
            done += 1;
            let mut cost = self.cycles_per_op;
            if matches!(op, Op::Read { .. } | Op::Write { .. } | Op::Fetch { .. }) {
                self.elapse_to(bus, self.cycles - start);
            }
            match op {
                Op::Read { addr, width } => match bus.read(addr, width) {
                    Ok(value) => {
                        accessed = true;
                        self.log.push(Observed::Read { addr, width, value });
                        if let Some(h) = self.hooks.mem.as_mut() {
                            h(&MemAccess {
                                pc,
                                addr,
                                width,
                                value,
                                kind: AccessKind::Load,
                            });
                        }
                    }
                    Err(f) => return self.fault(pc, f.excause(false), f.addr(), start),
                },
                Op::Write { addr, width, value } => match bus.write(addr, width, value) {
                    Ok(()) => {
                        accessed = true;
                        if let Some(h) = self.hooks.mem.as_mut() {
                            h(&MemAccess {
                                pc,
                                addr,
                                width,
                                value,
                                kind: AccessKind::Store,
                            });
                        }
                    }
                    Err(f) => return self.fault(pc, f.excause(false), f.addr(), start),
                },
                Op::Fetch { addr, width } => match bus.fetch(addr, width) {
                    Ok(value) => {
                        self.log.push(Observed::Fetch { addr, width, value });
                        if let Some(h) = self.hooks.mem.as_mut() {
                            h(&MemAccess {
                                pc,
                                addr,
                                width,
                                value,
                                kind: AccessKind::Fetch,
                            });
                        }
                    }
                    Err(f) => return self.fault(pc, f.excause(true), f.addr(), start),
                },
                Op::Delay(c) => cost = c,
                Op::Idle => self.idle = true,
                Op::Rti => {
                    if self.regs.ipend != 0 {
                        self.regs.ipend &= self.regs.ipend - 1;
                    }
                }
                Op::Imask(m) => self.regs.imask = u32::from(m),
                Op::Jump(n) => {
                    self.ip = n;
                    let target = self.pc();
                    if let Some(h) = self.hooks.block.as_mut() {
                        h(target);
                    }
                }
                Op::Halt => {
                    self.count(cost);
                    self.halted = Some(HaltReason::ScriptEnd);
                    return (self.cycles - start, Exit::Halt(HaltReason::ScriptEnd));
                }
            }
            self.count(cost);
            self.sync_lines(bus);
        }
    }

    fn fault(&mut self, pc: u32, cause: ExcCause, addr: u32, start: u64) -> (u64, Exit) {
        let e = Exception {
            cause,
            pc,
            addr: Some(addr),
        };
        self.regs.seqstat = (self.regs.seqstat & !0x3f) | u32::from(cause.code());
        self.regs.retx = pc;
        self.log.push(Observed::Fault(e));
        self.halted = Some(HaltReason::DoubleFault);
        (self.cycles - start, Exit::Fault(e))
    }
}

impl std::fmt::Debug for NullCpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NullCpu")
            .field("ip", &self.ip)
            .field("cycles", &self.cycles)
            .field("insns", &self.insns)
            .field("halted", &self.halted)
            .field("idle", &self.idle)
            .field("observed", &self.log.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{BusFault, IrqLines};

    /// A bus of one word that remembers the last write.
    struct OneWord {
        v: u64,
        lines: Option<u16>,
    }

    impl Bus for OneWord {
        fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
            if addr == 0x100 {
                Ok(self.v & width.mask())
            } else {
                Err(BusFault::Unmapped { addr })
            }
        }
        fn write(&mut self, addr: u32, _width: Width, value: u64) -> Result<(), BusFault> {
            if addr == 0x100 {
                self.v = value;
                Ok(())
            } else {
                Err(BusFault::Unmapped { addr })
            }
        }
        fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
            self.read(addr, width)
        }
        fn poll_irq(&mut self) -> Option<IrqLines> {
            self.lines.take().map(|l| IrqLines { level: l, rose: l })
        }
    }

    #[test]
    fn script_runs_and_observes() {
        let mut cpu = NullCpu::new(vec![
            Op::Write {
                addr: 0x100,
                width: Width::B4,
                value: 0x1234,
            },
            Op::Read {
                addr: 0x100,
                width: Width::B2,
            },
            Op::Halt,
        ]);
        cpu.reset(0);
        let mut bus = OneWord { v: 0, lines: None };
        let (c, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert_eq!(exit, Exit::Halt(HaltReason::ScriptEnd));
        assert_eq!(c, 3);
        assert_eq!(cpu.cycles(), 3);
        assert_eq!(
            cpu.observed(),
            &[Observed::Read {
                addr: 0x100,
                width: Width::B2,
                value: 0x1234
            }]
        );
    }

    #[test]
    fn budget_and_idle_and_interrupt() {
        // The reset level (IPEND bit 1) blocks every lower priority; the firmware leaves it with
        // an RTI before anything else can be taken, and so does this script.
        let mut cpu = NullCpu::new(vec![Op::Imask(1 << 11), Op::Rti, Op::Idle, Op::Jump(2)]);
        cpu.reset(0);
        let mut bus = OneWord { v: 0, lines: None };
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(2));
        assert_eq!(exit, Exit::Budget);
        assert_eq!(cpu.regs().ipend, 0);
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert_eq!(exit, Exit::Idle);
        // no wake without an interrupt
        let (c, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert_eq!((c, exit), (0, Exit::Idle));
        bus.lines = Some(1 << 11);
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(1));
        assert_eq!(exit, Exit::Budget);
        assert_eq!(
            cpu.observed(),
            &[Observed::Irq {
                level: 11,
                at_insn: 3
            }]
        );
        assert_eq!(cpu.regs().ipend, 1 << 11);
        // a masked level does not wake the core
        cpu.regs_mut().imask = 0;
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert_eq!(exit, Exit::Idle);
        bus.lines = Some(1 << 11 | 1 << 12);
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert_eq!(exit, Exit::Idle);
    }

    #[test]
    fn fault_halts() {
        let mut cpu = NullCpu::new(vec![Op::Read {
            addr: 0x200,
            width: Width::B4,
        }]);
        cpu.reset(0x1000);
        let mut bus = OneWord { v: 0, lines: None };
        let (_, exit) = cpu.run(&mut bus, Budget::cycles(100));
        assert!(matches!(exit, Exit::Fault(e) if e.cause == ExcCause::DataProtection));
        assert_eq!(cpu.regs().seqstat & 0x3f, 0x23);
        assert_eq!(cpu.regs().retx, 0x1000);
    }

    #[test]
    fn snapshot_round_trip() {
        let mut cpu = NullCpu::new(vec![
            Op::Read {
                addr: 0x100,
                width: Width::B4,
            },
            Op::Jump(0),
        ]);
        cpu.reset(0);
        let mut bus = OneWord {
            v: 0x55,
            lines: Some(1 << 2),
        };
        cpu.run(&mut bus, Budget::cycles(7));
        let mut snap = Vec::new();
        cpu.snapshot(&mut snap).unwrap();
        let mut back = NullCpu::new(cpu.script.clone());
        back.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(back.regs(), cpu.regs());
        assert_eq!(back.observed(), cpu.observed());
        assert_eq!(back.ip(), cpu.ip());
        let mut snap2 = Vec::new();
        back.snapshot(&mut snap2).unwrap();
        assert_eq!(snap, snap2);
    }
}
