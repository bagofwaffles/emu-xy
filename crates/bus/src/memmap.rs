//! The ADSP-BF703 address map as the emulator relies on it.
//!
//! Sizes and their sources. "PRM" is the ADSP-BF70x Blackfin+ Processor Programming
//! Reference; "HRM" the Hardware
//! Reference, which was not obtainable while this was written (analog.com unreachable from the
//! build sandbox), so every HRM-only size below is marked **HRM unverified** and rests on the
//! observation beside it. The board loads sizes from its configuration; these constants are the
//! defaults and the test values.
//!
//! | Region | Base | Size | Source |
//! | --- | --- | --- | --- |
//! | Boot ROM | `0x0400_0000` | 512 KB | HRM unverified. The reference boot emulator treats `0x04000000..0x04080000` as the ROM window ("the boot ROM: modelled, else the end"); the 63 known routines lie in its first pages |
//! | L2 SRAM | `0x0800_0000` | 256 KB | HRM unverified. Observed: the OS uses `0x08002000`–`0x0803fff8` and the bootloader's L2 data at `0x0803c000`; the reference's L2 dump of a whole-image run is 256 KB |
//! | L1 data A | `0x1180_0000` | 32 KB | PRM Figure 7-7 shows bank A's sub-banks spanning `0x11800000`–`0x11807FF8` for the first 32 KB row set; the PRM (L1 Data Memory) allows 16 KB per bank as cache, "32 KB (16 KB from each of blocks A and B)". Total 64 KB data SRAM: HRM unverified |
//! | L1 data B | `0x1190_0000` | 32 KB | Same; observed: the OS's audio buffers at `0x11900000` and `0x11902000` plus 2 × 0xC00 |
//! | L1 instruction | `0x11a0_0000` | 64 KB | HRM unverified. PRM (L1 Instruction Memory): 16 KB of it can be 4-way cache. Observed: the OS loads `0xc000` bytes there |
//! | L1 scratchpad | `0x11b0_0000` | 8 KB | HRM unverified; the BF70x family figure would be 4 KB, but observed: the bootloader's stack pointer at `_start` is `0x11b01ff0` and the reboot record sits at `0x11b01f00`, both above 4 KB, so the block is at least 8 KB and 8 KB is used here |
//! | Core MMRs | `0x1fc0_0000` | 4 MB | PRM, Memory-Mapped Registers: "core MMRs are mapped to 0x1FC00000-0x1FFFFFFF" |
//! | System MMRs | `0x2000_0000` | 256 MB | PRM, Memory-Mapped Registers: "0x20000000-0x2FFFFFFF" |
//! | SPI2 memory-mapped window | `0x4000_0000` | 64 MB | HRM unverified. The boot ROM reads the flash through it (`adi_rom_Boot(0x40000000 + slot, …, 0x207)`, observed in spiboot); the bootloader's CPLB tables cover windows at `0x40000000` and `0x44000000` (observed), so one window is at most 64 MB. The SPI2 device claims what it serves; the flash itself is 1 MB |
//! | SMC0 bank 0 window | `0x7000_0000` | 64 MB | HRM unverified. The display's 8-bit parallel bus: the OS and the bootloader point DMA21 at `0x70000000` after enabling `SMC0_B0CTL` (observed). The 64 MB bank size is the BF60x figure, assumed; the display device claims what it serves |
//! | DDR2 | `0x8000_0000` | 256 MB | Observed: `init_ddr` programs a 2 Gbit x16 part; the OS lives at `0x84000000`–`0x8fed8dc8` |
//!
//! Not mapped: the classic-Blackfin core MMR alias at `0xffe0_0000` (the PRM names only `0x1fc00000`, and the firmware uses that), and the `0xffc0_0000`
//! system MMR alias the function oracle's `isMmr` accepts. A board that needs them adds regions.
//!
//! Accesses to addresses in no region fault ([`cpu_api::BusFault::Unmapped`]). Inside the two
//! MMR regions the bus's unmapped-MMR policy applies ([`crate::system::UnmappedMmr`]).

/// What a region is backed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegionKind {
    /// Read-write memory held by the bus.
    Ram,
    /// Read-only memory held by the bus (writes fault).
    Rom,
    /// System MMR space: dispatched to devices by address, else the unmapped-MMR policy.
    SystemMmr,
    /// Core MMR space: dispatched the same way. A core that serves core MMRs from its own
    /// registers may still claim them here for the trace (see `docs/interfaces.md`).
    CoreMmr,
    /// A device-owned memory window (the SPI2 flash window). Unclaimed parts fault.
    Window,
}

/// One region of the address map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// A short name for traces and errors.
    pub name: &'static str,
    /// First address.
    pub base: u32,
    /// Size in bytes; `base + size` may be exactly `0x1_0000_0000`.
    pub size: u32,
    /// Backing.
    pub kind: RegionKind,
}

impl Region {
    /// One past the last address.
    pub const fn end(&self) -> u64 {
        self.base as u64 + self.size as u64
    }

    /// Whether `addr` lies inside.
    pub const fn contains(&self, addr: u32) -> bool {
        addr >= self.base && (addr as u64) < self.end()
    }
}

/// The boot ROM.
pub const BOOT_ROM: Region = Region {
    name: "rom",
    base: 0x0400_0000,
    size: 0x8_0000,
    kind: RegionKind::Rom,
};
/// L2 SRAM.
pub const L2_SRAM: Region = Region {
    name: "l2",
    base: 0x0800_0000,
    size: 0x4_0000,
    kind: RegionKind::Ram,
};
/// L1 data bank A.
pub const L1_DATA_A: Region = Region {
    name: "l1da",
    base: 0x1180_0000,
    size: 0x8000,
    kind: RegionKind::Ram,
};
/// L1 data bank B.
pub const L1_DATA_B: Region = Region {
    name: "l1db",
    base: 0x1190_0000,
    size: 0x8000,
    kind: RegionKind::Ram,
};
/// L1 instruction SRAM.
pub const L1_INSTR: Region = Region {
    name: "l1i",
    base: 0x11a0_0000,
    size: 0x1_0000,
    kind: RegionKind::Ram,
};
/// L1 scratchpad (data block C).
pub const L1_SCRATCH: Region = Region {
    name: "l1scr",
    base: 0x11b0_0000,
    size: 0x2000,
    kind: RegionKind::Ram,
};
/// Core MMR space.
pub const CORE_MMR: Region = Region {
    name: "cmmr",
    base: 0x1fc0_0000,
    size: 0x40_0000,
    kind: RegionKind::CoreMmr,
};
/// System MMR space.
pub const SYSTEM_MMR: Region = Region {
    name: "smmr",
    base: 0x2000_0000,
    size: 0x1000_0000,
    kind: RegionKind::SystemMmr,
};
/// The SPI2 memory-mapped flash window.
pub const SPI2_WINDOW: Region = Region {
    name: "spi2win",
    base: 0x4000_0000,
    size: 0x400_0000,
    kind: RegionKind::Window,
};
/// The SMC0 bank 0 window (the display's parallel bus). A `Window`: unclaimed parts fault.
pub const SMC0_BANK0: Region = Region {
    name: "smc0b0",
    base: 0x7000_0000,
    size: 0x400_0000,
    kind: RegionKind::Window,
};
/// DDR2.
pub const DDR2: Region = Region {
    name: "ddr",
    base: 0x8000_0000,
    size: 0x1000_0000,
    kind: RegionKind::Ram,
};

/// Why a map was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    /// A region has size 0.
    Empty(&'static str),
    /// A region runs past the end of the address space.
    Overflow(&'static str),
    /// Two regions overlap.
    Overlap(&'static str, &'static str),
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapError::Empty(n) => write!(f, "region {n} is empty"),
            MapError::Overflow(n) => write!(f, "region {n} overflows the address space"),
            MapError::Overlap(a, b) => write!(f, "regions {a} and {b} overlap"),
        }
    }
}

impl std::error::Error for MapError {}

/// A validated, sorted set of regions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryMap {
    regions: Vec<Region>,
}

impl MemoryMap {
    /// Build from any order; rejects empty, overflowing and overlapping regions.
    pub fn new(mut regions: Vec<Region>) -> Result<MemoryMap, MapError> {
        regions.sort_by_key(|r| r.base);
        for r in &regions {
            if r.size == 0 {
                return Err(MapError::Empty(r.name));
            }
            if r.end() > 0x1_0000_0000 {
                return Err(MapError::Overflow(r.name));
            }
        }
        for w in regions.windows(2) {
            if w[0].end() > u64::from(w[1].base) {
                return Err(MapError::Overlap(w[0].name, w[1].name));
            }
        }
        Ok(MemoryMap { regions })
    }

    /// The ADSP-BF703 map of the table above.
    pub fn bf703() -> MemoryMap {
        MemoryMap::new(vec![
            BOOT_ROM,
            L2_SRAM,
            L1_DATA_A,
            L1_DATA_B,
            L1_INSTR,
            L1_SCRATCH,
            CORE_MMR,
            SYSTEM_MMR,
            SPI2_WINDOW,
            SMC0_BANK0,
            DDR2,
        ])
        .expect("the BF703 map is valid")
    }

    /// The same layout with DDR2 reduced to `ddr_size` bytes, for tests that snapshot.
    pub fn bf703_with_ddr(ddr_size: u32) -> MemoryMap {
        let mut regions = MemoryMap::bf703().regions;
        for r in &mut regions {
            if r.base == DDR2.base {
                r.size = ddr_size;
            }
        }
        MemoryMap::new(regions).expect("valid")
    }

    /// The regions, sorted by base.
    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    /// The region containing `addr`.
    pub fn find(&self, addr: u32) -> Option<&Region> {
        let i = self.regions.partition_point(|r| r.base <= addr);
        let r = self.regions.get(i.checked_sub(1)?)?;
        r.contains(addr).then_some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bf703_lookup() {
        let m = MemoryMap::bf703();
        assert_eq!(m.find(0x11a0_0000).unwrap().name, "l1i");
        assert_eq!(m.find(0x11a0_ffff).unwrap().name, "l1i");
        assert!(m.find(0x11a1_0000).is_none());
        assert_eq!(m.find(0x2004_3000).unwrap().kind, RegionKind::SystemMmr);
        assert_eq!(m.find(0x1fc0_2000).unwrap().kind, RegionKind::CoreMmr);
        assert_eq!(m.find(0x8fff_ffff).unwrap().name, "ddr");
        assert!(m.find(0x9000_0000).is_none());
        assert!(m.find(0).is_none());
        assert_eq!(m.find(0x11b0_1ff0).unwrap().name, "l1scr");
    }

    #[test]
    fn rejects_overlap() {
        let r = Region {
            name: "x",
            base: 0x0800_1000,
            size: 0x10,
            kind: RegionKind::Ram,
        };
        let e = MemoryMap::new(vec![L2_SRAM, r]).unwrap_err();
        assert_eq!(e, MapError::Overlap("l2", "x"));
        let top = Region {
            name: "top",
            base: 0xffff_0000,
            size: 0x1_0000,
            kind: RegionKind::Ram,
        };
        assert!(MemoryMap::new(vec![top]).is_ok());
    }
}
