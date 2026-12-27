//! The Core Event Controller: ILAT, IMASK, IPEND, the event vector table and the priority logic.
//!
//! Written from the PRM, "Events and Interrupts" (pp. 4-32 to 4-46):
//! - Table 4-8: priority is the bit index, 0 (EMU) highest, IVG7 to IVG15 lowest.
//! - "Interrupt Pending Register": the least significant set bit of IPEND is the event being
//!   serviced; IPEND[4] is not an event but the interrupt disable set on entry and cleared when
//!   RETI is saved (p. 4-33, step 4 on p. 4-40).
//! - "Interrupt Latch Register": a latched bit is cleared when the event is accepted; software
//!   clears ILAT[n] by writing 1 while IMASK[n] is 0; RAISE sets ILAT[15:5] and ILAT[2:1],
//!   EXCPT sets ILAT[3], only JTAG controls ILAT[0] (p. 4-34).
//! - "Interrupt Mask Register": IMASK[4:0] are hard-coded to enable the highest-priority events
//!   (p. 4-34).
//! - "Servicing Interrupts": the controller ANDs ILAT, IMASK and the current priority level
//!   (p. 4-40); exceptions, NMI and emulation are accepted while IPEND[4] is set ("this
//!   restriction does not apply to emulation, NMI, and exception events", p. 4-41).
//! - "Return Registers and Instructions" (Table 4-10, p. 4-37): RTE clears IPEND[0], RTN
//!   IPEND[2], RTX IPEND[3], RTI "the highest-priority set interrupt bit"; the reset event
//!   (priority 1) is left by RTI too (p. 3-8: "an RTI instruction will exit the priority 1
//!   event"); reads of RETI clear IPEND[4] and writes set it (p. 4-36).
//! - Table 4-9 prints the EVT addresses at 0x1FE02000; the firmware programs them at
//!   0x1FC02000, the core MMR block the PRM names on p. 7-30 (a PRM erratum).
//! - Reset: Table 3-5 (IPEND, IMASK, ILAT cleared, IPEND[4] set) and p. 3-8 ("As the reset
//!   state is exited, IPEND is set to 0x02"). The core starts where the boot ROM hands over, at
//!   the reset event level, `IPEND = 0x02` (cpu-api `Regs::reset`). `EVT_OVERRIDE` resets to
//!   `0x8000`, its IVG1 bit (bit 15) set: PRM Figure 4-19 (p. 4-71) prints a 1 there and 0 in every
//!   other bit, Table 4-28 names the bit, and p. 4-38 says software clears it to have `RAISE 1`
//!   take EVT1. A unit's read passes read `0x8000` there on both chips at the test OS's monitor.
//! - Self-nesting (PRM "Self-Nesting of Core Interrupts", p. 4-43; SYSCFG.SNEN, Table 3-7):
//!   with SNEN set, an interrupt at the level being serviced is taken once IPEND[4] is clear
//!   (RETI saved), "for any interrupt level generated with the RAISE instruction, as well as
//!   for core level interrupts" (IVHW to IVG15 here). Modelled only when the run asks for it
//!   (`Strict::self_nest`, the board's `[strict] self_nest`); otherwise SNEN is stored and
//!   ignored. OPEN: IPEND has one bit per level (p. 4-33) and the PRM does not say how an RTI
//!   leaves a self-nested level without clearing the outer service's bit. The model marks a
//!   same-level entry in bit 0 of RETI, which an instruction address never uses: the entry
//!   saves `pc | 1`, and an RTI whose RETI has bit 0 set returns to the address without it and
//!   leaves IPEND's level bit set (IPEND[4] still clears). This is the scheme the Blackfin
//!   toolchain's simulator describes in its CEC test cases (behaviour only); unconfirmed on
//!   silicon.

use cpu_api::snap::{SnapRead, SnapWrite};
use std::io::{Read, Write};

/// Core MMR addresses of the CEC registers (classic layout at the BF70x core MMR base).
pub const EVT_BASE: u32 = 0x1fc0_2000;
pub const EVT_OVERRIDE: u32 = 0x1fc0_2100;
pub const IMASK_ADDR: u32 = 0x1fc0_2104;
pub const IPEND_ADDR: u32 = 0x1fc0_2108;
pub const ILAT_ADDR: u32 = 0x1fc0_210c;

pub const LEVEL_EMU: u8 = 0;
pub const LEVEL_RST: u8 = 1;
pub const LEVEL_NMI: u8 = 2;
pub const LEVEL_EVX: u8 = 3;
pub const LEVEL_IVHW: u8 = 5;

/// IPEND[4], the interrupt disable.
pub const DISABLE: u32 = 1 << 4;
/// Levels IMASK cannot mask.
pub const ALWAYS_ENABLED: u32 = 0x1f;
/// Levels RTI leaves: the reset event and IVHW to IVG15.
const RTI_LEVELS: u32 = 0xffe2;

/// The return register an accepted event loads (Table 4-10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetReg {
    None,
    Rete,
    Retn,
    Retx,
    Reti,
}

impl RetReg {
    pub fn for_level(level: u8) -> RetReg {
        match level {
            LEVEL_EMU => RetReg::Rete,
            LEVEL_RST | 4 => RetReg::None,
            LEVEL_NMI => RetReg::Retn,
            LEVEL_EVX => RetReg::Retx,
            _ => RetReg::Reti,
        }
    }
}

/// Where the core starts out of reset: the boot ROM.
pub const RESET_VECTOR: u32 = 0x0400_0000;

/// `EVT_OVERRIDE`'s reset value: IVG1 (bit 15) set (PRM Figure 4-19, p. 4-71).
pub const EVT_OVERRIDE_RESET: u32 = 0x8000;

/// The CEC state that is not in `cpu_api::Regs` (which holds ILAT, IMASK and IPEND).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cec {
    pub evt: [u32; 16],
    pub evt_override: u32,
}

impl Default for Cec {
    /// The reset state: the vectors 0, `EVT_OVERRIDE` [`EVT_OVERRIDE_RESET`].
    fn default() -> Cec {
        Cec {
            evt: [0; 16],
            evt_override: EVT_OVERRIDE_RESET,
        }
    }
}

impl Cec {
    pub fn reset(&mut self) {
        *self = Cec::default();
    }

    /// The level to take next: the highest-priority latched and enabled level above the active
    /// one, interrupts (level 5 and up) gated by IPEND[4].
    pub fn pending(ilat: u32, imask: u32, ipend: u32) -> Option<u8> {
        Cec::pending_nest(ilat, imask, ipend, false)
    }

    /// [`Cec::pending`]; with `self_nest` (SYSCFG.SNEN set and modelled) an interrupt at the
    /// active level is taken too, IPEND[4] permitting (PRM p. 4-43).
    pub fn pending_nest(ilat: u32, imask: u32, ipend: u32, self_nest: bool) -> Option<u8> {
        let enabled = ilat & (imask | ALWAYS_ENABLED) & 0xffff;
        if enabled == 0 {
            return None;
        }
        let level = enabled.trailing_zeros() as u8;
        let active = ipend & !DISABLE & 0xffff;
        let active_level = if active == 0 {
            16
        } else {
            active.trailing_zeros() as u8
        };
        if level > active_level || level == active_level && !(self_nest && level >= LEVEL_IVHW) {
            return None;
        }
        if level >= LEVEL_IVHW && ipend & DISABLE != 0 {
            return None;
        }
        Some(level)
    }

    /// The vector for `level`: EVT1 only when EVT_OVERRIDE[15] is clear (p. 4-38); with it set
    /// (its reset value) the RCU supplies the reset vector, the start of the boot ROM.
    pub fn vector(&self, level: u8) -> u32 {
        if level == LEVEL_RST && self.evt_override & EVT_OVERRIDE_RESET != 0 {
            return RESET_VECTOR;
        }
        self.evt[usize::from(level & 15)]
    }

    /// Whether `addr` is a CEC register.
    pub fn owns(addr: u32) -> bool {
        (EVT_BASE..EVT_BASE + 0x40).contains(&addr)
            || matches!(addr, EVT_OVERRIDE | IMASK_ADDR | IPEND_ADDR | ILAT_ADDR)
    }

    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in self.evt {
            w.put_u32(v)?;
        }
        w.put_u32(self.evt_override)
    }

    pub fn read_from(r: &mut dyn Read) -> std::io::Result<Cec> {
        let mut c = Cec::default();
        for v in c.evt.iter_mut() {
            *v = r.get_u32()?;
        }
        c.evt_override = r.get_u32()?;
        Ok(c)
    }
}

/// `RTI`: the highest-priority active interrupt (or the reset event) leaves IPEND, and
/// IPEND[4] clears.
pub fn rti(ipend: u32) -> u32 {
    let mut p = ipend;
    let m = p & RTI_LEVELS;
    if m != 0 {
        p &= !(1 << m.trailing_zeros());
    }
    p & !DISABLE
}

/// `RTI` with self-nesting modelled: a RETI with bit 0 set (a same-level entry,
/// [`Cec::pending_nest`]) leaves the level's IPEND bit set and clears IPEND[4] only; otherwise
/// [`rti`]. Returns IPEND and the return address.
pub fn rti_nest(ipend: u32, reti: u32) -> (u32, u32) {
    if reti & 1 != 0 {
        (ipend & !DISABLE, reti & !1)
    } else {
        (rti(ipend), reti)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PRM Figure 4-19 (p. 4-71): `EVT_OVERRIDE` comes out of reset with IVG1 (bit 15) set, as a
    /// unit's read passes read it on both chips; a write still replaces it.
    #[test]
    fn evt_override_resets_to_ivg1() {
        let mut c = Cec::default();
        assert_eq!(c.evt_override, 0x8000);
        c.evt_override = 0;
        c.evt[1] = 0x1234;
        c.reset();
        assert_eq!((c.evt_override, c.evt[1]), (0x8000, 0));
        let mut snap = Vec::new();
        c.evt_override = 0x0100;
        c.write_to(&mut snap).unwrap();
        assert_eq!(Cec::read_from(&mut &snap[..]).unwrap().evt_override, 0x0100);
    }

    #[test]
    fn priority_logic() {
        // Reset level active: nothing below it is taken.
        assert_eq!(Cec::pending(1 << 15, 1 << 15, 0x02), None);
        assert_eq!(Cec::pending(1 << 15, 1 << 15, rti(0x02)), Some(15));
        // In IVG15 with IPEND[4] set: IVG9 waits until RETI is pushed, the exception does not.
        let ipend = (1 << 15) | DISABLE;
        assert_eq!(Cec::pending(1 << 9, 1 << 9, ipend), None);
        assert_eq!(Cec::pending(1 << 3, 0, ipend), Some(3));
        assert_eq!(Cec::pending(1 << 9, 1 << 9, 1 << 15), Some(9));
        // Masked levels stay latched and are not taken.
        assert_eq!(Cec::pending(1 << 11, 0, 0), None);
        // RTI leaves the highest-priority interrupt first.
        assert_eq!(rti((1 << 7) | (1 << 9) | DISABLE), 1 << 9);
        assert_eq!(rti(0x02), 0);
    }

    #[test]
    fn self_nesting() {
        // In IVG14 with RETI saved: another IVG14 is taken only with self-nesting.
        let ipend = 1 << 14;
        assert_eq!(Cec::pending(1 << 14, 1 << 14, ipend), None);
        assert_eq!(Cec::pending_nest(1 << 14, 1 << 14, ipend, true), Some(14));
        // ... not before RETI is saved, and never for a lower level or a masked one
        assert_eq!(
            Cec::pending_nest(1 << 14, 1 << 14, ipend | DISABLE, true),
            None
        );
        assert_eq!(Cec::pending_nest(1 << 15, 1 << 15, ipend, true), None);
        assert_eq!(Cec::pending_nest(1 << 14, 0, ipend, true), None);
        // the exception level does not self-nest (an exception in its handler is a double fault)
        assert_eq!(Cec::pending_nest(1 << 3, 0, 1 << 3, true), None);
        // the inner RTI keeps the level; the outer one clears it
        let (p, a) = rti_nest(ipend | DISABLE, 0x1000_0001);
        assert_eq!((p, a), (ipend, 0x1000_0000));
        assert_eq!(
            rti_nest(ipend | (1 << 15), 0x1000_0000),
            (1 << 15, 0x1000_0000)
        );
    }

    #[test]
    fn return_registers() {
        assert_eq!(RetReg::for_level(3), RetReg::Retx);
        assert_eq!(RetReg::for_level(1), RetReg::None);
        assert_eq!(RetReg::for_level(11), RetReg::Reti);
        assert!(Cec::owns(EVT_BASE + 0x3c));
        assert!(!Cec::owns(0x1fc0_2118));
    }
}
