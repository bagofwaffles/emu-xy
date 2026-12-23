//! Memory-side timing: which region an address is in, the cacheability the CPLBs give it, the
//! L1 sub-bank it selects, and (behind `timing-fetch` / `timing-data`) the instruction and data
//! cache tag arrays, and (behind `timing-dma`) the DMA occupancy of the L1 sub-banks.
//!
//! Region bounds follow `bus::memmap` (the BF703 map, mostly HRM unverified; the PRM gives the
//! MMR ranges, p. 7-30). The caches follow PRM chapter 7: instruction cache 16 KB, 4-way, 128
//! sets of 32-byte lines (pp. 7-4 to 7-7); data cache per block A/B 16 KB, 2-way, 256 sets of
//! 32-byte lines, block chosen by address bit 14 or 23 (`L1DM_DCTL.DCBS`, pp. 7-8 to 7-11);
//! round-robin replacement ("ways are iteratively cycled through", p. 7-44) after invalid ways.
//! Only tags are held: the data stays in the bus, so the caches cannot change what the program
//! sees.

use crate::interp::cplb::Mmu;

/// Where an address lives, for latency purposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Region {
    /// L1 data blocks A, B and the scratchpad C.
    L1Data,
    /// L1 instruction memory.
    L1Inst,
    CoreMmr,
    SysMmr,
    /// L2 SRAM and the boot ROM (the ROM is part of L2, p. 7-3).
    L2,
    Ddr,
    /// The SPI2 flash window and the SMC banks.
    Window,
    Other,
}

pub fn region(addr: u32) -> Region {
    match addr {
        0x1180_0000..=0x119f_ffff | 0x11b0_0000..=0x11bf_ffff => Region::L1Data,
        0x11a0_0000..=0x11af_ffff => Region::L1Inst,
        0x1fc0_0000..=0x1fff_ffff => Region::CoreMmr,
        0x2000_0000..=0x2fff_ffff => Region::SysMmr,
        0x0400_0000..=0x0407_ffff | 0x0800_0000..=0x080f_ffff => Region::L2,
        0x8000_0000..=0x9fff_ffff => Region::Ddr,
        0x4000_0000..=0x7fff_ffff => Region::Window,
        _ => Region::Other,
    }
}

/// The L1 sub-bank an address selects (p. 7-34): block in bits 31:20, sub-bank in bits 19:15,
/// 13, 12 and 2. Block C (the scratchpad) has two sub-banks selected by bit 2. `None` outside L1
/// data memory.
pub fn sub_bank(addr: u32) -> Option<u32> {
    if region(addr) != Region::L1Data {
        return None;
    }
    let block = addr >> 20;
    if (0x11b0_0000..=0x11bf_ffff).contains(&addr) {
        return Some(block << 8 | (addr >> 2) & 1);
    }
    let sel = ((addr >> 15) & 0x1f) << 3 | ((addr >> 12) & 3) << 1 | (addr >> 2) & 1;
    Some(block << 8 | sel)
}

/// Data cacheability (`CPROPS`, Table 7-2 and p. 7-58).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataProps {
    NonCacheable,
    WriteBack,
    WriteThrough,
    Io,
}

fn dprops(c: u32) -> DataProps {
    match c & 7 {
        1 | 3 => DataProps::WriteBack,
        5 | 7 => DataProps::WriteThrough,
        4 => DataProps::Io,
        _ => DataProps::NonCacheable,
    }
}

const VALID: u32 = 1;

fn page_mask(data: u32) -> u32 {
    let psize = ((data >> 16) & 0xf).min(10);
    let size: u64 = 1024u64 << (2 * psize);
    !((size - 1) as u32)
}

fn lookup(addrs: &[u32; 16], datas: &[u32; 16], addr: u32) -> Option<u32> {
    let mut hit = None;
    for k in 0..16 {
        if datas[k] & VALID != 0 && addrs[k] & page_mask(datas[k]) == addr & page_mask(datas[k]) {
            if hit.is_some() {
                return None;
            }
            hit = Some(datas[k]);
        }
    }
    hit
}

/// The data cacheability of `addr` under the current CPLBs: non-cacheable unless `ENCPLB` is
/// set, the address is outside L1 and MMR space, and the matching DCPLB (or, with none,
/// `L1DM_DCPLB_DFLT.SYSCPROPS`, bits 2:0) says so (pp. 7-9, 7-58, 7-64).
pub fn data_props(mmu: &Mmu, addr: u32) -> DataProps {
    if mmu.dctl & 2 == 0 {
        return DataProps::NonCacheable;
    }
    match region(addr) {
        Region::L1Data | Region::L1Inst | Region::CoreMmr | Region::SysMmr => {
            return DataProps::NonCacheable
        }
        _ => {}
    }
    match lookup(&mmu.dcplb_addr, &mmu.dcplb_data, addr) {
        Some(d) => dprops(d >> 12),
        None => dprops(mmu.dcplb_dflt),
    }
}

/// Whether `addr` is instruction-cacheable: `ENCPLB` set and the matching ICPLB's CPROPS
/// (bits 13:12, values 1 and 3) or `L1IM_ICPLB_DFLT.SYSCPROPS` (bits 1:0) (pp. 7-49, 7-50).
pub fn inst_cacheable(mmu: &Mmu, addr: u32) -> bool {
    if mmu.ictl & 2 == 0 || matches!(region(addr), Region::L1Inst | Region::L1Data) {
        return false;
    }
    let c = match lookup(&mmu.icplb_addr, &mmu.icplb_data, addr) {
        Some(d) => (d >> 12) & 3,
        None => mmu.icplb_dflt & 3,
    };
    c & 1 != 0
}

/// A set-associative tag array with round-robin replacement after invalid ways, and an
/// optional dirty bit per line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tags {
    pub sets: usize,
    pub ways: usize,
    /// Line address (`addr >> 5`) per way, `u32::MAX` when invalid.
    pub line: Vec<u32>,
    pub dirty: Vec<bool>,
    /// Next victim per set.
    pub next: Vec<u8>,
}

/// What a tag lookup did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Hit,
    /// A miss that allocated; `victim_dirty` when the evicted line was dirty.
    Miss {
        victim_dirty: bool,
    },
}

impl Tags {
    pub fn new(sets: usize, ways: usize) -> Tags {
        Tags {
            sets,
            ways,
            line: vec![u32::MAX; sets * ways],
            dirty: vec![false; sets * ways],
            next: vec![0; sets],
        }
    }

    pub fn invalidate(&mut self) {
        self.line.iter_mut().for_each(|l| *l = u32::MAX);
        self.dirty.iter_mut().for_each(|d| *d = false);
        self.next.iter_mut().for_each(|n| *n = 0);
    }

    /// Drop the line holding `addr`, if present (FLUSHINV, IFLUSH).
    pub fn invalidate_line(&mut self, addr: u32) {
        let l = addr >> 5;
        let set = (l as usize) % self.sets;
        for w in 0..self.ways {
            let k = set * self.ways + w;
            if self.line[k] == l {
                self.line[k] = u32::MAX;
                self.dirty[k] = false;
            }
        }
    }

    /// Whether the line holding `addr` is present (no state change).
    pub fn present(&self, addr: u32) -> bool {
        let l = addr >> 5;
        let set = (l as usize) % self.sets;
        (0..self.ways).any(|w| self.line[set * self.ways + w] == l)
    }

    /// Look `addr` up; on a miss with `allocate`, fill the line. `write` marks it dirty.
    pub fn access(&mut self, addr: u32, allocate: bool, write: bool) -> Lookup {
        self.access_slot(addr, allocate, write).0
    }

    /// [`Self::access`], with the slot (`set * ways + way`) that holds the line after it
    /// (`usize::MAX` after a miss that did not allocate).
    pub fn access_slot(&mut self, addr: u32, allocate: bool, write: bool) -> (Lookup, usize) {
        let l = addr >> 5;
        let set = (l as usize) % self.sets;
        let base = set * self.ways;
        for w in 0..self.ways {
            if self.line[base + w] == l {
                if write {
                    self.dirty[base + w] = true;
                }
                return (Lookup::Hit, base + w);
            }
        }
        if !allocate {
            return (
                Lookup::Miss {
                    victim_dirty: false,
                },
                usize::MAX,
            );
        }
        let way = (0..self.ways)
            .find(|&w| self.line[base + w] == u32::MAX)
            .unwrap_or_else(|| {
                let v = self.next[set] as usize % self.ways;
                self.next[set] = ((v + 1) % self.ways) as u8;
                v
            });
        let victim_dirty = self.line[base + way] != u32::MAX && self.dirty[base + way];
        self.line[base + way] = l;
        self.dirty[base + way] = write;
        (Lookup::Miss { victim_dirty }, base + way)
    }

    /// The line a fill of `addr`, which is not present, pushes out, if any (no state change).
    pub fn victim(&self, addr: u32) -> Option<u32> {
        let set = ((addr >> 5) as usize) % self.sets;
        let ways = &self.line[set * self.ways..(set + 1) * self.ways];
        if ways.contains(&u32::MAX) {
            return None;
        }
        Some(ways[self.next[set] as usize % self.ways])
    }

    /// The slot holding the line of `addr`, if present.
    pub fn slot_of(&self, addr: u32) -> Option<usize> {
        let l = addr >> 5;
        let set = (l as usize) % self.sets;
        (0..self.ways)
            .map(|w| set * self.ways + w)
            .find(|&k| self.line[k] == l)
    }

    pub fn write_to(&self, w: &mut dyn std::io::Write) -> std::io::Result<()> {
        use cpu_api::snap::SnapWrite;
        for k in 0..self.line.len() {
            w.put_u32(self.line[k])?;
            w.put_u8(u8::from(self.dirty[k]))?;
        }
        for n in &self.next {
            w.put_u8(*n)?;
        }
        Ok(())
    }

    pub fn read_into(&mut self, r: &mut dyn std::io::Read) -> std::io::Result<()> {
        use cpu_api::snap::SnapRead;
        for k in 0..self.line.len() {
            self.line[k] = r.get_u32()?;
            self.dirty[k] = r.get_u8()? != 0;
        }
        for n in self.next.iter_mut() {
            *n = r.get_u8()?;
        }
        Ok(())
    }
}

/// The instruction cache tags (16 KB, 4-way, 128 sets).
pub fn new_icache() -> Tags {
    Tags::new(128, 4)
}

/// One data cache block's tags (16 KB, 2-way, 256 sets).
pub fn new_dcache() -> Tags {
    Tags::new(256, 2)
}

/// Which data cache block serves `addr`, or `None` when no block is configured as cache
/// (`L1DM_DCTL.CFG`, bits 3:2: 1 = block A, 3 = A and B; `DCBS` bit 4 selects address bit 23
/// over 14, pp. 7-10, 7-67).
pub fn dcache_block(mmu: &Mmu, addr: u32) -> Option<usize> {
    if mmu.dctl & (1 << 8) != 0 {
        return None; // CBYPASS
    }
    match (mmu.dctl >> 2) & 3 {
        1 => Some(0),
        3 => {
            let bit = if mmu.dctl & (1 << 4) != 0 { 23 } else { 14 };
            Some(if (addr >> bit) & 1 != 0 { 0 } else { 1 })
        }
        _ => None,
    }
}

/// Whether the instruction cache is configured (`L1IM_ICTL.CFG` bit 2) and not bypassed
/// (`CBYPASS` bit 8) (p. 7-52).
pub fn icache_on(mmu: &Mmu) -> bool {
    mmu.ictl & (1 << 2) != 0 && mmu.ictl & (1 << 8) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions() {
        assert_eq!(region(0x1180_0000), Region::L1Data);
        assert_eq!(region(0x11b0_1ff0), Region::L1Data);
        assert_eq!(region(0x11a0_0000), Region::L1Inst);
        assert_eq!(region(0x1fc0_2000), Region::CoreMmr);
        assert_eq!(region(0x2000_1000), Region::SysMmr);
        assert_eq!(region(0x0803_c000), Region::L2);
        assert_eq!(region(0x0400_0000), Region::L2);
        assert_eq!(region(0x8400_0000), Region::Ddr);
        assert_eq!(region(0x4000_0000), Region::Window);
    }

    #[test]
    fn sub_banks_follow_figure_7_7() {
        // Figure 7-7: block A's sub-banks are 4 KB apart in bits 13:12, and the two columns of
        // a row differ in bit 2.
        assert_eq!(sub_bank(0x1180_0000), sub_bank(0x1180_0ff8));
        assert_ne!(sub_bank(0x1180_0000), sub_bank(0x1180_0004));
        assert_ne!(sub_bank(0x1180_0000), sub_bank(0x1180_1000));
        assert_eq!(
            sub_bank(0x1180_0000),
            sub_bank(0x1180_4000),
            "bit 14 selects the row"
        );
        assert_ne!(
            sub_bank(0x1180_0000),
            sub_bank(0x1190_0000),
            "blocks never collide"
        );
        assert_eq!(sub_bank(0x0800_0000), None);
    }

    #[test]
    fn tags_round_robin_after_invalid_ways() {
        let mut t = Tags::new(1, 2);
        assert_eq!(
            t.access(0x000, true, false),
            Lookup::Miss {
                victim_dirty: false
            }
        );
        assert_eq!(
            t.access(0x020, true, true),
            Lookup::Miss {
                victim_dirty: false
            }
        );
        assert_eq!(t.access(0x000, true, false), Lookup::Hit);
        // both ways valid: round robin picks way 0 first, then way 1 (the dirty one)
        assert_eq!(
            t.access(0x040, true, false),
            Lookup::Miss {
                victim_dirty: false
            }
        );
        assert_eq!(
            t.access(0x060, true, false),
            Lookup::Miss { victim_dirty: true }
        );
    }

    #[test]
    fn cacheability_from_cplbs() {
        let mut m = Mmu::default();
        assert_eq!(data_props(&m, 0x8000_0000), DataProps::NonCacheable);
        m.dctl = 2 | (1 << 2);
        m.dcplb_dflt = 1; // SYSCPROPS write-back
        assert_eq!(data_props(&m, 0x8000_0000), DataProps::WriteBack);
        m.dcplb_addr[0] = 0x8000_0000;
        m.dcplb_data[0] = VALID | (5 << 16) | (5 << 12); // 1 MB page (PSIZE 5), write-through
        assert_eq!(data_props(&m, 0x8000_0000), DataProps::WriteThrough);
        assert_eq!(data_props(&m, 0x1180_0000), DataProps::NonCacheable);
        assert_eq!(dcache_block(&m, 0x8000_0000), Some(0));
        m.ictl = 2 | 4;
        m.icplb_dflt = 1;
        assert!(icache_on(&m) && inst_cacheable(&m, 0x8400_0000));
        assert!(!inst_cacheable(&m, 0x11a0_0000));
    }
}
