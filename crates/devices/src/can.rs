//! CAN0 and CAN1 at rest: the register page as a unit reads it, with no controller behind it
//! (no bus, no mailbox transfers, no interrupt request). Nothing in the OP-XY firmware uses CAN;
//! the model is here so that reads of the page answer as the silicon's do.
//!
//! HRM Rev 1.0 chapter 27, "Controller Area Network (CAN)". Addresses, Appendix A (CAN0 at
//! `0x2006C000`, CAN1 at `0x2006D000`): the control registers from `+0x200` (`MC1`) to `+0x2CC`
//! (`UCCNF`), the acceptance masks at `+0x300` to `+0x3FF`, the mailboxes at `+0x400` to
//! `+0x7FF`. `CAN_GIS` (`+0x294`, Table 27-20, p. 27-48): every bit R/W1C; bit 5, `UIAIS`, is
//! set by a core access to an address the CAN does not implement (p. 27-19). `CAN_GIM`
//! (`+0x298`) masks it into `CAN_GIF` (`+0x29C`, Table 27-18, read-only), and `CAN_INT.GIRQ`
//! (`+0x2A4`, bit 2, Table 27-21, p. 27-50) is set while any `GIF` bit is. `CAN_INT.CANTX`
//! (bit 6, read-only) is the level on the transmit pin, recessive 1 while the controller is idle.
//!
//! What a unit shows (`docs/devices/can.md`; the hw-sweep read passes of both chips):
//! - `+0x000` to `+0x0FF` and `+0x100` to `+0x1FF` read as `+0x200` to `+0x2FF`: the control
//!   registers repeat every `0x100` below `+0x300`, on both CAN blocks. Modelled for reads only;
//!   a write there is stored at its own address, as before.
//! - Two words the HRM leaves out read constants: `+0x2A8` reads `0xF5C0` and `+0x2D4` reads
//!   `0x0104` (and so at their repeats). Linux's Blackfin CAN header names them `version` and
//!   `version2` (offsets only).
//! - `CAN_INT` reads `0x40`: `CANTX` set.
//! - `CAN_GIS` reads `0x20` on the master, whose read pass read the whole page, unimplemented
//!   words included, and 0 on the slave, whose pass read only the listed registers.
//!
//! Every other offset of the page is unimplemented: the HRM lists no register there. A read
//! returns 0 and a write is dropped, and either sets `GIS.UIAIS`; a write of 1 to it in `GIS`
//! clears it. The repeats count by the offset they repeat. The state is the backing store's
//! (`Device::stateless`).

use bus::{Device, DeviceCtx, MmrRead, MmrWrite, Range};
use cpu_api::Width;
use std::io::{Read, Write};

/// CAN0's page.
pub const CAN0_BASE: u32 = 0x2006_c000;
/// CAN1's page.
pub const CAN1_BASE: u32 = 0x2006_d000;
/// The page's size.
pub const PAGE: u32 = 0x1000;
/// `CAN_GIS`, `CAN_GIM`, `CAN_GIF`, `CAN_INT` (offsets).
pub const GIS: u32 = 0x294;
pub const GIM: u32 = 0x298;
pub const GIF: u32 = 0x29c;
pub const INT: u32 = 0x2a4;
/// `CAN_GIS.UIAIS`.
pub const GIS_UIAIS: u32 = 1 << 5;
/// `CAN_INT.GIRQ` and `CAN_INT.CANTX`.
pub const INT_GIRQ: u32 = 1 << 2;
pub const INT_CANTX: u32 = 1 << 6;
/// The two version words (offsets and values; measured, named by Linux's Blackfin CAN header).
pub const VERSION: (u32, u32) = (0x2a8, 0xf5c0);
pub const VERSION2: (u32, u32) = (0x2d4, 0x0104);

/// Whether the HRM lists a register at `off` (word aligned, at or above `+0x200`).
fn listed(off: u32) -> bool {
    matches!(off, 0x200..=0x230 | 0x240..=0x270 | 0x280..=0x2a4 | 0x2ac..=0x2b4 | 0x2c4..=0x2cc
        | 0x300..=0x7ff)
}

/// One CAN block's register page.
pub struct Can {
    name: &'static str,
    base: u32,
}

impl Can {
    /// CAN0 (`0`) or CAN1 (`1`).
    pub fn new(index: u8) -> Can {
        match index {
            0 => Can {
                name: "can0",
                base: CAN0_BASE,
            },
            _ => Can {
                name: "can1",
                base: CAN1_BASE,
            },
        }
    }

    /// The offset an access at `addr` reaches: below `+0x200` the control registers repeat
    /// every `0x100`.
    fn target(&self, addr: u32) -> u32 {
        let off = (addr - self.base) & !3;
        if off < 0x200 {
            0x200 + (off & 0xff)
        } else {
            off
        }
    }

    /// An access to an offset the CAN does not implement.
    fn unimplemented(&self, ctx: &mut DeviceCtx<'_>) {
        let gis = self.base + GIS;
        let v = ctx.backing_u32(gis);
        ctx.set_backing_u32(gis, v | GIS_UIAIS);
    }

    fn gif(&self, ctx: &DeviceCtx<'_>) -> u32 {
        ctx.backing_u32(self.base + GIS) & ctx.backing_u32(self.base + GIM)
    }
}

impl Device for Can {
    fn name(&self) -> &str {
        self.name
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(self.base, PAGE)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let lane = |v: u32| MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask());
        let off = self.target(addr);
        let word = match off {
            o if o == VERSION.0 => VERSION.1,
            o if o == VERSION2.0 => VERSION2.1,
            GIF => self.gif(ctx),
            INT => {
                let girq = if self.gif(ctx) != 0 { INT_GIRQ } else { 0 };
                ctx.backing_u32(self.base + INT) | INT_CANTX | girq
            }
            o if !listed(o) => {
                self.unimplemented(ctx);
                0
            }
            // the registers at their own addresses: the backing store, as it was
            o if o == (addr - self.base) & !3 => return MmrRead::Backing,
            o => ctx.backing_u32(self.base + o),
        };
        lane(word)
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let off = self.target(addr);
        if off == VERSION.0 || off == VERSION2.0 {
            return MmrWrite::Handled;
        }
        if !listed(off) {
            self.unimplemented(ctx);
            return MmrWrite::Handled;
        }
        if (addr - self.base) & !3 != off {
            // a repeat: stored at its own address, as before
            return MmrWrite::Backing;
        }
        match off {
            GIS => {
                let ones = ((value & width.mask()) << (8 * (addr & 3))) as u32;
                let v = ctx.backing_u32(self.base + GIS);
                ctx.set_backing_u32(self.base + GIS, v & !ones);
                MmrWrite::Handled
            }
            GIF => MmrWrite::Handled,
            _ => MmrWrite::Backing,
        }
    }

    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }

    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }

    fn stateless(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn the_page_reads_as_a_unit_shows() {
        let (mut b, _log) = bus();
        add(&mut b, Can::new(0));
        add(&mut b, Can::new(1));
        for base in [CAN0_BASE, CAN1_BASE] {
            b.mmr_init(base + 0x204, 0xff);
            b.mmr_init(base + 0x2a0, 0x80);
            // the listed registers read the backing store; their repeats read them too
            for off in [0x004, 0x104, 0x204] {
                assert_eq!(r32(&mut b, base + off), 0xff, "{off:x}");
            }
            for off in [0x0a0, 0x1a0, 0x2a0] {
                assert_eq!(r32(&mut b, base + off), 0x80, "{off:x}");
            }
            // the version words, CANTX
            for off in [0x0a8, 0x1a8, 0x2a8] {
                assert_eq!(r32(&mut b, base + off), 0xf5c0);
            }
            assert_eq!(r32(&mut b, base + 0x2d4), 0x0104);
            assert_eq!(r32(&mut b, base + 0x0d4), 0x0104);
            assert_eq!(r32(&mut b, base + INT), INT_CANTX);
            // no unimplemented access yet
            assert_eq!(r32(&mut b, base + GIS), 0);
            // a write to a repeat is stored at its own address
            w32(&mut b, base + 0x0a0, 0x81);
            assert_eq!(r32(&mut b, base + 0x2a0), 0x80);
            // the version words are read-only
            w32(&mut b, base + 0x2a8, 0);
            assert_eq!(r32(&mut b, base + 0x2a8), 0xf5c0);
            assert_eq!(r32(&mut b, base + GIS), 0);
        }
    }

    #[test]
    fn an_unimplemented_access_sets_uiais_until_cleared() {
        let (mut b, _log) = bus();
        add(&mut b, Can::new(0));
        // a read of a hole, and of a hole's repeat, reads 0 and sets UIAIS
        for off in [0x234, 0x034, 0x2b8, 0x2fc, 0x800] {
            assert_eq!(r32(&mut b, CAN0_BASE + off), 0, "{off:x}");
            assert_eq!(r32(&mut b, CAN0_BASE + GIS), GIS_UIAIS, "{off:x}");
            assert_eq!(r32(&mut b, CAN0_BASE + 0x094), GIS_UIAIS, "the repeat");
            // masked: GIF and GIRQ stay clear
            assert_eq!(r32(&mut b, CAN0_BASE + GIF), 0);
            assert_eq!(r32(&mut b, CAN0_BASE + INT), INT_CANTX);
            // write one to clear
            w32(&mut b, CAN0_BASE + GIS, GIS_UIAIS);
            assert_eq!(r32(&mut b, CAN0_BASE + GIS), 0);
        }
        // a write to a hole is dropped and sets it too
        w32(&mut b, CAN0_BASE + 0x23c, 5);
        assert_eq!(r32(&mut b, CAN0_BASE + GIS), GIS_UIAIS);
        w32(&mut b, CAN0_BASE + GIS, 0);
        assert_eq!(
            r32(&mut b, CAN0_BASE + GIS),
            GIS_UIAIS,
            "a write of 0 keeps it"
        );
        // unmasked, it reaches GIF and INT.GIRQ
        w32(&mut b, CAN0_BASE + GIM, GIS_UIAIS);
        assert_eq!(r32(&mut b, CAN0_BASE + GIF), GIS_UIAIS);
        assert_eq!(r32(&mut b, CAN0_BASE + INT), INT_CANTX | INT_GIRQ);
        w32(&mut b, CAN0_BASE + GIS, GIS_UIAIS);
        assert_eq!(r32(&mut b, CAN0_BASE + INT), INT_CANTX);
        assert_eq!(r32(&mut b, CAN0_BASE + 0x23c), 0, "the write was dropped");
        // the mailboxes and masks are storage, and implemented
        w32(&mut b, CAN0_BASE + GIS, GIS_UIAIS);
        w32(&mut b, CAN0_BASE + 0x404, 0x1234);
        assert_eq!(r32(&mut b, CAN0_BASE + 0x404), 0x1234);
        w32(&mut b, CAN0_BASE + 0x300, 0x5);
        assert_eq!(r32(&mut b, CAN0_BASE + 0x300), 0x5);
        assert_eq!(r32(&mut b, CAN0_BASE + GIS), 0);
    }
}
