//! DMC0, the DDR2 controller, as a succeed-instantly model: the memory is always initialised,
//! idle and calibrated, so every status wait ends at once. The DDR itself is the bus's RAM.
//!
//! HRM: chapter 12, "Dynamic Memory Controller (DMC)", reviewed against the HRM (Rev 1.0).
//! Addresses: Table A-30 (PDF p. 2151): `DMC0_CTL` `0x200c0004`, `DMC0_STAT` `0x200c0008`, both
//! reset 0 except `STAT` (reset `0x1`, IDLE: Figure 12-19's reset row). `DMC0_STAT` is Table 12-27
//! (p. 467): bit 0 IDLE, bit 2 INITDONE (the seed list's MEMINITDONE), bit 3 SRACK, bit 4 PDACK,
//! bit 5 DPDACK, bit 13 DLLCALDONE, bits 19:16 PENDREF, bits 23:20 PHYRDPHASE; so a read of `0x5`
//! (IDLE | INITDONE) is the HRM's idle, initialised controller, where the reference boot emulator's
//! `read_or` gave `0x4` (not idle). `DMC0_CTL` is Table 12-12 (p. 443–445): bit 1 LPDDR, bit 2 INIT
//! (R0/W), bit 3 SRREQ, bit 4 PDREQ, bit 5 DPDREQ, bit 6 PREC, bit 8 ADDRMODE, bit 12 PPREF
//! (postpone refresh), bit 13 DLLCAL (R0/W). Only these two registers are claimed; `CFG`,
//! `TR0`–`TR2`, `MR`/`EMR1`/`EMR2`, `DLLCTL` and the PHY block at `0x200c1000` stay plain storage
//! in the backing store (the INIT stage's `dmc_program` writes them once; `// observed:` the OS
//! never reprograms DDR timing).
//!
//! Behaviour:
//!
//! - `STAT` reads IDLE | MEMINITDONE, plus SRACK while `CTL.SRREQ` (bit 3) is set.
//!   - `// observed:` `dmc_program` (INIT stage, 11a001d0) writes `CTL` with INIT and polls
//!     MEMINITDONE; the reference's `read_or {200c0008: 0x4}` (`defaults::STATUS_DEFAULTS`) is the
//!     same answer.
//!   - `// observed:` the OS's hand-over path at `0x8c0d0a54` polls `STAT` bit 0 until 1,
//!     then sets `CTL` bit 12: PPREF per Table 12-12, not a self-refresh request (SRREQ is
//!     the BF60x reading). Nothing in either image waits on SRACK.
//!   - MEMINITDONE is set from power-on rather than after INIT, a deliberate deviation from the
//!     HRM's reset value (`0x1`): a run that starts at the bootloader's `_start` with the
//!     post-INIT state never writes INIT, and DDR is usable from the start in the emulator
//!     either way.
//! - `CTL` reads back what was written, except INIT and DLLCAL, which read 0 (R0/W). Neither
//!   self-refresh, power-down nor PPREF stops DDR accesses or refresh timing (none modelled).

use bus::{Device, DeviceCtx, MmrRead, MmrWrite, Range};
use cpu_api::Width;
use std::io::{Read, Write};

/// `DMC0_CTL`.
pub const CTL: u32 = 0x200c_0004;
/// `DMC0_STAT`.
pub const STAT: u32 = 0x200c_0008;
/// `CTL.INIT`.
pub const CTL_INIT: u32 = 1 << 2;
/// `CTL.SRREQ` (HRM Table 12-12).
pub const CTL_SRREQ: u32 = 1 << 3;
/// `CTL.PPREF` (HRM Table 12-12; the OS's hand-over sets it).
pub const CTL_PPREF: u32 = 1 << 12;
/// `CTL.DLLCAL` (HRM Table 12-12, R0/W).
pub const CTL_DLLCAL: u32 = 1 << 13;
/// `STAT.IDLE`.
pub const STAT_IDLE: u32 = 1 << 0;
/// `STAT.MEMINITDONE`.
pub const STAT_MEMINITDONE: u32 = 1 << 2;
/// `STAT.SRACK` (HRM Table 12-27).
pub const STAT_SRACK: u32 = 1 << 3;

/// The DMC.
#[derive(Clone, Debug, Default)]
pub struct Dmc;

impl Device for Dmc {
    fn name(&self) -> &str {
        "dmc"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(CTL, 8)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        if addr & !3 == STAT {
            let mut v = STAT_IDLE | STAT_MEMINITDONE;
            if ctx.backing_u32(CTL) & CTL_SRREQ != 0 {
                v |= STAT_SRACK;
            }
            MmrRead::Value(u64::from(v >> (8 * (addr & 3))))
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, v: u64) -> MmrWrite {
        match addr {
            a if a & !3 == STAT => MmrWrite::Handled,
            CTL if width == Width::B4 => {
                // INIT and DLLCAL are R0/W (HRM Table 12-12)
                ctx.set_backing_u32(CTL, v as u32 & !(CTL_INIT | CTL_DLLCAL));
                MmrWrite::Handled
            }
            _ => MmrWrite::Backing,
        }
    }

    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }

    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chip::testing::poll_until;
    use crate::testutil::*;

    /// `dmc_program`'s order (CFG, TR0–2, MR, EMR1, EMR2, then CTL with INIT, poll
    /// MEMINITDONE, then DLLCTL; values are arbitrary here), the OS hand-over (poll IDLE, then
    /// `CTL` bit 12, PPREF) and a self-refresh request (SRREQ, bit 3).
    #[test]
    fn init_and_hand_over_polls_terminate() {
        let (mut b, _log) = bus();
        add(&mut b, Dmc);
        for (i, off) in [0x40u32, 0x44, 0x48, 0x4c, 0x60, 0x64, 0x68]
            .iter()
            .enumerate()
        {
            w32(&mut b, 0x200c_0000 + off, 0x100 + i as u32);
        }
        w32(&mut b, CTL, CTL_INIT | (1 << 13));
        poll_until(&mut b, STAT, STAT_MEMINITDONE, STAT_MEMINITDONE, 1);
        w32(&mut b, 0x200c_0080, 0x123);
        assert_eq!(r32(&mut b, 0x200c_0080), 0x123, "DLLCTL is storage");
        assert_eq!(r32(&mut b, 0x200c_0044), 0x101, "TR0 is storage");
        // the OS's hand-over poll: STAT bit 0 until 1
        poll_until(&mut b, STAT, STAT_IDLE, STAT_IDLE, 1);
        let c = r32(&mut b, CTL);
        assert_eq!(c & (CTL_INIT | CTL_DLLCAL), 0, "R0/W");
        w32(&mut b, CTL, c | CTL_PPREF);
        assert_eq!(r32(&mut b, STAT), STAT_IDLE | STAT_MEMINITDONE);
        w32(&mut b, CTL, c | CTL_SRREQ);
        assert_eq!(r32(&mut b, STAT), STAT_IDLE | STAT_MEMINITDONE | STAT_SRACK);
        // the reference's read_or answer is included
        assert_eq!(r32(&mut b, STAT) & 0x4, 0x4);
    }

    /// HRM Table 12-12: `DMC_CTL` bit 12 is PPREF (postpone refresh), not a self-refresh
    /// request; SRREQ is bit 3 and its acknowledge is `STAT.SRACK` bit 3 (Table 12-27). The
    /// OS's hand-over sets bit 12, which acknowledges nothing.
    #[test]
    fn srack_follows_srreq_bit_3_not_bit_12() {
        let (mut b, _log) = bus();
        add(&mut b, Dmc);
        w32(&mut b, CTL, 1 << 12);
        assert_eq!(r32(&mut b, STAT) & (1 << 3), 0, "PPREF raises no SRACK");
        w32(&mut b, CTL, 1 << 3);
        assert_eq!(
            r32(&mut b, STAT) & (1 << 3),
            1 << 3,
            "SRREQ is acknowledged"
        );
        w32(&mut b, CTL, 0);
        assert_eq!(r32(&mut b, STAT) & (1 << 3), 0);
    }

    /// HRM Table 12-12: `DMC_CTL.INIT` (bit 2) and `DMC_CTL.DLLCAL` (bit 13) are R0/W.
    #[test]
    fn ctl_init_and_dllcal_read_zero() {
        let (mut b, _log) = bus();
        add(&mut b, Dmc);
        w32(&mut b, CTL, (1 << 2) | (1 << 13) | (1 << 12) | (1 << 1));
        assert_eq!(r32(&mut b, CTL), (1 << 12) | (1 << 1));
    }
}
