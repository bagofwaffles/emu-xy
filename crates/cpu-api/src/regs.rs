//! The Blackfin+ architectural register file.

use crate::snap::{SnapRead, SnapWrite};
use std::io::{Read, Write};

/// Every architectural register of a Blackfin+ core (PRM Table 1-1 "Registers", Table 4-1
/// "Non-Memory-Mapped Sequencer Registers", Table 3-6 "REGFILE Register List"). The CEC's
/// `IPEND`, `ILAT` and `IMASK` are core MMRs on the hardware; they are held here because the
/// board's interrupt delivery and the traces need them, and a core serves their MMR addresses
/// from this state.
///
/// Field order and widths are the snapshot format (`write_to`/`read_from`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    /// Data registers R0–R7.
    pub r: [u32; 8],
    /// Pointer registers P0–P5.
    pub p: [u32; 6],
    /// Stack pointer (the active one: USP in user mode, the supervisor stack otherwise).
    pub sp: u32,
    /// Frame pointer.
    pub fp: u32,
    /// User stack pointer, the shadow SP of user mode.
    pub usp: u32,
    /// DAG index registers I0–I3.
    pub i: [u32; 4],
    /// DAG modify registers M0–M3.
    pub m: [u32; 4],
    /// DAG length registers L0–L3.
    pub l: [u32; 4],
    /// DAG base registers B0–B3.
    pub b: [u32; 4],
    /// Accumulator A0, 40 bits held in the low 40 bits (`A0.X` in bits 39:32).
    pub a0: u64,
    /// Accumulator A1, likewise.
    pub a1: u64,
    /// Arithmetic status (PRM Table 2-18).
    pub astat: u32,
    /// Loop counters LC0, LC1.
    pub lc: [u32; 2],
    /// Loop tops LT0, LT1.
    pub lt: [u32; 2],
    /// Loop bottoms LB0, LB1.
    pub lb: [u32; 2],
    /// Return from subroutine.
    pub rets: u32,
    /// Return from interrupt.
    pub reti: u32,
    /// Return from exception.
    pub retx: u32,
    /// Return from NMI.
    pub retn: u32,
    /// Return from emulation.
    pub rete: u32,
    /// Sequencer status, including `EXCAUSE[5:0]`.
    pub seqstat: u32,
    /// System configuration (`CCEN` bit 1 enables the cycle counter, PRM Table 3-7).
    pub syscfg: u32,
    /// Cycle counter, low word.
    pub cycles: u32,
    /// Cycle counter, high word.
    pub cycles2: u32,
    /// Interrupts pending (in service); bit 1 set at reset (PRM, "Reset State": `IPEND = 0x02`).
    pub ipend: u32,
    /// Interrupts latched.
    pub ilat: u32,
    /// Interrupt mask; levels 0–4 are always enabled.
    pub imask: u32,
    /// Program counter.
    pub pc: u32,
}

impl Regs {
    /// The reset state at `entry`: supervisor mode via `IPEND = 0x02`, everything else clear.
    pub fn reset(entry: u32) -> Regs {
        Regs {
            ipend: 0x02,
            pc: entry,
            ..Regs::default()
        }
    }

    /// `CYCLES2:CYCLES` as one count.
    pub fn cycles64(&self) -> u64 {
        (u64::from(self.cycles2) << 32) | u64::from(self.cycles)
    }

    /// Set `CYCLES2:CYCLES` from one count.
    pub fn set_cycles64(&mut self, v: u64) {
        self.cycles = v as u32;
        self.cycles2 = (v >> 32) as u32;
    }

    /// Whether `SYSCFG.CCEN` is set.
    pub fn cycle_counter_enabled(&self) -> bool {
        self.syscfg & 0x2 != 0
    }

    /// Serialize in field order, little-endian.
    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in self.r.iter().chain(&self.p) {
            w.put_u32(*v)?;
        }
        w.put_u32(self.sp)?;
        w.put_u32(self.fp)?;
        w.put_u32(self.usp)?;
        for arr in [&self.i, &self.m, &self.l, &self.b] {
            for v in arr {
                w.put_u32(*v)?;
            }
        }
        w.put_u64(self.a0)?;
        w.put_u64(self.a1)?;
        w.put_u32(self.astat)?;
        for arr in [&self.lc, &self.lt, &self.lb] {
            for v in arr {
                w.put_u32(*v)?;
            }
        }
        for v in [
            self.rets,
            self.reti,
            self.retx,
            self.retn,
            self.rete,
            self.seqstat,
            self.syscfg,
            self.cycles,
            self.cycles2,
            self.ipend,
            self.ilat,
            self.imask,
            self.pc,
        ] {
            w.put_u32(v)?;
        }
        Ok(())
    }

    /// The inverse of [`Regs::write_to`].
    pub fn read_from(r: &mut dyn Read) -> std::io::Result<Regs> {
        let mut regs = Regs::default();
        for v in regs.r.iter_mut().chain(regs.p.iter_mut()) {
            *v = r.get_u32()?;
        }
        regs.sp = r.get_u32()?;
        regs.fp = r.get_u32()?;
        regs.usp = r.get_u32()?;
        for arr in [&mut regs.i, &mut regs.m, &mut regs.l, &mut regs.b] {
            for v in arr {
                *v = r.get_u32()?;
            }
        }
        regs.a0 = r.get_u64()?;
        regs.a1 = r.get_u64()?;
        regs.astat = r.get_u32()?;
        for arr in [&mut regs.lc, &mut regs.lt, &mut regs.lb] {
            for v in arr {
                *v = r.get_u32()?;
            }
        }
        regs.rets = r.get_u32()?;
        regs.reti = r.get_u32()?;
        regs.retx = r.get_u32()?;
        regs.retn = r.get_u32()?;
        regs.rete = r.get_u32()?;
        regs.seqstat = r.get_u32()?;
        regs.syscfg = r.get_u32()?;
        regs.cycles = r.get_u32()?;
        regs.cycles2 = r.get_u32()?;
        regs.ipend = r.get_u32()?;
        regs.ilat = r.get_u32()?;
        regs.imask = r.get_u32()?;
        regs.pc = r.get_u32()?;
        Ok(regs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_round_trip() {
        let mut regs = Regs::reset(0x11a0_0000);
        regs.r[3] = 0xdead_beef;
        regs.a1 = 0xff_1234_5678;
        regs.lb[1] = 7;
        regs.set_cycles64(0x1_0000_0002);
        let mut buf = Vec::new();
        regs.write_to(&mut buf).unwrap();
        let back = Regs::read_from(&mut buf.as_slice()).unwrap();
        assert_eq!(back, regs);
        assert_eq!(back.cycles64(), 0x1_0000_0002);
        assert_eq!(back.ipend, 2);
    }
}
