//! The boot ROM's memory initialisation at start-up, the part of preboot a reset makes
//! visible (`docs/rom.md`, "Memory initialisation"), and the registers its preboot leaves
//! ([`registers`], [`msg_set`]; `docs/rom.md`, "Preboot's registers").
//!
//! HRM chapter 36: after a power-on, hardware or system reset the ROM initialises the
//! ECC-protected L2 through `L2CTL_INIT` (p. 36-5, PDF p. 1876; `L2CTL_INIT` "initializes memory
//! banks with 64'b0", p. 11-34) and fills the parity-protected L1 with zeros (Table 36-11, p. 36-11,
//! PDF p. 1881): data bank A `0x11800000` and B `0x11900000`, `0x8000` bytes each; the instruction
//! SRAM `0x11a00000`, `0x10000` bytes; data bank C (the scratchpad) `0x11b00000`, `0x2000` bytes.
//! Both are skipped when `RCU_BCODE.NOMEMINIT` (bit 4, Table 35-6, p. 35-9) is set (the notes
//! under p. 36-6 and Table 36-11).
//!
//! The model does not run this step itself: at the first power-on the emulator's memory is
//! already zero, so the step would change nothing but the trace. The OS board applies
//! [`memory_init`]'s ranges when it performs a reset (`board::os`), where it is visible. Of the
//! completion flags the HRM names, the OS board sets `RCU_MSG.L2INIT` with the other registers
//! the preboot leaves ([`msg_set`], [`registers`]), as a unit reads them; not `C1L1INIT` (Table
//! 36-11's flag column), a core the BF70x does not have. The reference boot emulator's runs
//! read `RCU_MSG` as 0 after power-on; its comparison boards and replay do not use these.

use bus::memmap::{L1_DATA_A, L1_DATA_B, L1_INSTR, L1_SCRATCH, L2_SRAM};

/// `RCU_BCODE.NOMEMINIT` (HRM Table 35-6).
pub const BCODE_NOMEMINIT: u32 = 1 << 4;

/// The L1 the ROM zero-fills, (base, bytes) (HRM Table 36-11).
pub const L1_INIT: [(u32, u32); 4] = [
    (L1_DATA_A.base, 0x8000),
    (L1_DATA_B.base, 0x8000),
    (L1_INSTR.base, 0x1_0000),
    (L1_SCRATCH.base, 0x2000),
];

/// The L2 the ROM initialises to zero, (base, bytes): every bank (HRM p. 36-5).
pub const L2_INIT: (u32, u32) = (L2_SRAM.base, L2_SRAM.size);

/// The ranges the ROM zeroes at start-up with `RCU_BCODE` = `bcode`: L2 and the L1 of
/// Table 36-11, or nothing when NOMEMINIT is set.
pub fn memory_init(bcode: u32) -> Vec<(u32, u32)> {
    if bcode & BCODE_NOMEMINIT != 0 {
        return Vec::new();
    }
    std::iter::once(L2_INIT).chain(L1_INIT).collect()
}

/// `RCU_MSG.L2INIT` (HRM Table 35-10): set by the ROM when its L2 initialisation completes
/// (p. 36-6).
pub const MSG_L2INIT: u32 = 1 << 22;

/// `SPU0_SECUREP0`, the first of the SPU's secure peripheral registers (HRM Table A-50).
pub const SPU0_SECUREP0: u32 = 0x2000_5a00;
/// How many `SPU0_SECUREPn` the BF703 has: `0x20005a00` to `0x20005b34` (HRM Table A-50; the
/// read pass reads the next word as a fault).
pub const SPU0_SECUREP_COUNT: u32 = 78;
/// `SPU_SECUREP[n]` after the open device's preboot: `MSEC` (bit 1) set, `SSEC` (bit 0) cleared
/// by `SPU_SECURECTL.SSECCLR` (HRM pp. 36-7, Table 4-8).
pub const SECUREP_OPEN: u32 = 1 << 1;
/// `SMPU0_SECURECTL` and `SMPU1_SECURECTL` (HRM Table A-52, A-53).
pub const SMPU_SECURECTL: [u32; 2] = [0x2000_6800, 0x200c_8800];
/// `SMPU_SECURECTL` after the open device's preboot: `WNSEN` | `RNSEN` (HRM Table 36-7;
/// bits 10 and 8, Table 5-17).
pub const SECURECTL_OPEN: u32 = (1 << 10) | (1 << 8);
/// `L2CTL0_STAT` (HRM Table A-54).
pub const L2CTL0_STAT: u32 = 0x2000_8010;
/// `L2CTL0_ISTAT` (HRM Table A-54).
pub const L2CTL0_ISTAT: u32 = 0x2000_8038;
/// `L2CTL_STAT.INITDN` (HRM Table 11-34): the L2 initialisation has completed.
pub const L2_STAT_INITDN: u32 = 1 << 5;
/// `L2CTL_ISTAT` with every bank's initialisation complete (`BK0` to `BK7`, HRM Table 11-27).
pub const L2_ISTAT_DONE: u32 = 0xff;

/// The registers the ROM's preboot leaves in units no device model serves, (address, value),
/// with `RCU_BCODE` = `bcode`, for an open device (no lock in OTP, as the OP-XY's chips):
///
/// - the SPU (HRM p. 36-7, "SPU Configuration"): `SSECCLR` clears every `SPU_SECUREP[n].SSEC`
///   and `MSEC` is set in each: each reads 2 (the HRM's reset value is 1);
/// - both SMPUs (Table 36-7): `SECURECTL` = `WNSEN` | `RNSEN`, `0x500`. A unit's read pass reads
///   it at `SECURECTL` and at the seven words after it, which alias it;
/// - the L2 controller (p. 36-6): the initialisation through `L2CTL_INIT` leaves `ISTAT` with
///   every bank done and `STAT.INITDN` set; with `NOMEMINIT` it does not run, and both read
///   their reset value 0.
///
/// A unit's master and slave read every one of these values at the test OS's monitor
/// (`tools/hw-sweep`). Not here: the preboot's SEC fault configuration (Tables 36-5, 36-12) and
/// `SMPU_CTL.RSDIS` (p. 36-8), which the unit's read pass does not show (the SEC's soft reset
/// and a later stage may clear them; `docs/rom.md`).
pub fn registers(bcode: u32) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = (0..SPU0_SECUREP_COUNT)
        .map(|n| (SPU0_SECUREP0 + 4 * n, SECUREP_OPEN))
        .collect();
    for base in SMPU_SECURECTL {
        out.extend((0..8).map(|k| (base + 4 * k, SECURECTL_OPEN)));
    }
    let init = bcode & BCODE_NOMEMINIT == 0;
    out.push((L2CTL0_STAT, if init { L2_STAT_INITDN } else { 0 }));
    out.push((L2CTL0_ISTAT, if init { L2_ISTAT_DONE } else { 0 }));
    out
}

/// The `RCU_MSG` bits the preboot sets with `RCU_BCODE` = `bcode`: `L2INIT` when it initialised
/// L2 (p. 36-6), nothing with `NOMEMINIT`.
pub fn msg_set(bcode: u32) -> u32 {
    if bcode & BCODE_NOMEMINIT == 0 {
        MSG_L2INIT
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values a unit's read pass shows on both chips, and NOMEMINIT's L2 status left at reset.
    #[test]
    fn the_preboot_registers_are_the_open_devices() {
        let r = registers(0);
        let get = |a: u32| r.iter().find(|&&(x, _)| x == a).map(|&(_, v)| v);
        assert_eq!(get(0x2000_5a00), Some(2));
        assert_eq!(get(0x2000_5b34), Some(2));
        assert_eq!(get(0x2000_5b38), None);
        assert_eq!(get(0x2000_6800), Some(0x500));
        assert_eq!(get(0x2000_681c), Some(0x500));
        assert_eq!(get(0x2000_6820), None);
        assert_eq!(get(0x200c_8800), Some(0x500));
        assert_eq!(get(L2CTL0_STAT), Some(0x20));
        assert_eq!(get(L2CTL0_ISTAT), Some(0xff));
        assert_eq!(msg_set(0), 0x0040_0000);
        let n = registers(BCODE_NOMEMINIT);
        assert!(n.contains(&(L2CTL0_STAT, 0)) && n.contains(&(L2CTL0_ISTAT, 0)));
        assert!(n.contains(&(0x2000_5a00, 2)));
        assert_eq!(msg_set(BCODE_NOMEMINIT), 0);
    }

    /// Table 36-11's ranges are the BF703's L1 regions whole; NOMEMINIT skips everything.
    #[test]
    fn nomeminit_skips_the_fill_and_the_table_covers_l1() {
        assert!(memory_init(BCODE_NOMEMINIT).is_empty());
        assert!(memory_init(BCODE_NOMEMINIT | 0x1).is_empty());
        let r = memory_init(0);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0], (0x0800_0000, 0x4_0000));
        for (reg, &(b, n)) in [L1_DATA_A, L1_DATA_B, L1_INSTR, L1_SCRATCH]
            .iter()
            .zip(&L1_INIT)
        {
            assert_eq!((reg.base, reg.size), (b, n));
        }
    }
}
