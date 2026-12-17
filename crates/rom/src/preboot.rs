//! The boot ROM's memory initialisation at start-up, the part of preboot a reset makes
//! visible (`docs/rom.md`, "Memory initialisation").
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
//! [`memory_init`]'s ranges when it performs a reset (`board::os`), where it is visible. The
//! completion flags the HRM names (`RCU_MSG.L2INIT`, and `C1L1INIT` in Table 36-11's flag
//! column, a core the BF70x does not have) are not set: the reference runs read `RCU_MSG` as 0
//! after power-on (`docs/rom.md`).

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

#[cfg(test)]
mod tests {
    use super::*;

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
