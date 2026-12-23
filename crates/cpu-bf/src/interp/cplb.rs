//! Memory-control and CPLB state as registers, with the functional lookups that produce the
//! miss, multiple-hit and protection exceptions the firmware's handlers decode. No cache
//! contents and no timing (that is [`crate::timing`]).
//!
//! Sources: PRM "Memory Protection and Properties" (pp. 7-13 to 7-19: the MMU, the 16-entry
//! ICPLB and DCPLB tables, page sizes, "CPLB Exception Cause"), the L1IM register list and
//! descriptions (pp. 7-45 to 7-56: L1IM_ICPLB_ADDR/DATA[n], L1IM_ICTL with ENCPLB bit 1,
//! L1IM_ISTAT with FAULT[15:0], MODE bit 17 and ILLADDR bit 19, L1IM_ICPLB_FAULT_ADDR) and the
//! L1DM ones (pp. 7-57 to 7-70: L1DM_DCPLB_ADDR/DATA[n] with UREAD bit 2, UWRITE bit 3, SWRITE
//! bit 4, DIRTY bit 7, CPROPS 14:12, PSIZE 19:16; L1DM_DCTL with ENCPLB bit 1; L1DM_DSTAT with
//! RW bit 16, MODE bit 17, DAG bit 18, ILLADDR bit 19). Page size = 4^(PSIZE + 5) bytes
//! (Table 7-13). Exception codes from Table 4-12 (p. 4-49).
//!
//! HRM unverified: the MMR addresses. The PRM gives only the core MMR block (0x1FC00000,
//! p. 7-30); the offsets below are the classic Blackfin core layout at that base, which the
//! firmware's own accesses confirm for the CEC.
//! The Blackfin+ `*_CPLB_DFLT` registers (pp. 7-49, 7-62) have no classic counterpart; their
//! addresses are observed: the firmware's CRT writes 0x300 to 0x1FC01010 and 0xF00 to
//! 0x1FC00010 before enabling the CPLBs, values that are exactly the L1UREAD/L1EOM and
//! L1SWRITE/L1UWRITE/L1UREAD/L1EOM fields of the two registers (spiboot's start-up code, seen
//! in the boot test's trace). A miss in L1 or system space with the matching EOM bit set
//! raises no exception and takes the register's default access rights.
//!
//! L1 data serving as cache: PRM "L1 Data Cache" (p. 7-8), "Extended Data Access" (pp. 7-12, 7-13)
//! and Table 7-24 (`L1DM_DCTL`: `CFG` bits 3:2, 1 block A, 3 blocks A and B; `ENX` bit 16): with
//! `ENX` clear a load or store to L1 data SRAM currently used as cache raises the Data Access CPLB
//! Protection Violation (0x23) "irrespective of the CPLB setting". Which SRAM: the upper 16 KB of
//! each block, Table 7-7's A[14] = 1, with the blocks' bases and sizes from HRM Table 36-11. `//
//! observed:` a test program on real hardware, 2026-11-06 (one unit): `CFG` = 3 and a data load
//! from the upper 16 KB of block B raised EXCAUSE 0x23. In `DSTAT` (Table 7-26) the fault names no
//! DCPLB entry, and `ILLADDR` stays 0: the memory exists. Not modelled: the rule's other restricted
//! spaces (L1 instruction SRAM, cache tags, dirty and parity bits, pp. 7-12/7-13), the DAG1 rule
//! under `ENX` (`DSTAT.DAG` always reads DAG0, as for every fault here), and the rule for the boot
//! ROM model's own memory routines, which do not go through this block at all. `CFG` = 2 is not in
//! Table 7-24 and counts as no cache, as in `timing::mem::dcache_block`.

use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::ExcCause;
use std::io::{Read, Write};

pub const DCPLB_DFLT: u32 = 0x1fc0_0010;
pub const DCTL: u32 = 0x1fc0_0004;
pub const DSTAT: u32 = 0x1fc0_0008;
pub const DCPLB_FAULT_ADDR: u32 = 0x1fc0_000c;
pub const DCPLB_ADDR: u32 = 0x1fc0_0100;
pub const DCPLB_DATA: u32 = 0x1fc0_0200;
pub const ICPLB_DFLT: u32 = 0x1fc0_1010;
pub const ICTL: u32 = 0x1fc0_1004;
pub const ISTAT: u32 = 0x1fc0_1008;
pub const ICPLB_FAULT_ADDR: u32 = 0x1fc0_100c;
/// `L1DM_DCTL` and `L1IM_ICTL` bit 0: no field, reads 1 (PRM Figures 7-12 and 7-19, reset value).
pub const RESERVED_ONE: u32 = 1;
pub const ICPLB_ADDR: u32 = 0x1fc0_1100;
pub const ICPLB_DATA: u32 = 0x1fc0_1200;

const ENCPLB: u32 = 1 << 1;
const ENX: u32 = 1 << 16;
const VALID: u32 = 1 << 0;
const UREAD: u32 = 1 << 2;
const UWRITE: u32 = 1 << 3;
const SWRITE: u32 = 1 << 4;
/// DFLT fields: exception-on-miss disable and the default rights for L1 and system space.
const L1_EOM: u32 = 1 << 8;
const L1_UREAD: u32 = 1 << 9;
const L1_UWRITE: u32 = 1 << 10;
const L1_SWRITE: u32 = 1 << 11;
const SYS_EOM: u32 = 1 << 4;
const SYS_UREAD: u32 = 1 << 5;
const SYS_UWRITE: u32 = 1 << 6;
const SYS_SWRITE: u32 = 1 << 7;

const CFG_MASK: u32 = 3 << 2;
const CFG_BLOCK_A: u32 = 1 << 2;
const CFG_BLOCKS_AB: u32 = 3 << 2;
/// The 16 KB of each block `L1DM_DCTL.CFG` can give to the cache (see the module doc).
const CACHE_A: std::ops::Range<u32> = 0x1180_4000..0x1180_8000;
const CACHE_B: std::ops::Range<u32> = 0x1190_4000..0x1190_8000;

/// L1 memory space (data banks A and B, instruction, scratchpad; PRM Table 7-1).
fn in_l1(addr: u32) -> bool {
    (0x1180_0000..0x11c0_0000).contains(&addr)
}

/// The memory-control block.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Mmu {
    pub icplb_dflt: u32,
    pub dcplb_dflt: u32,
    pub ictl: u32,
    pub istat: u32,
    pub ifault: u32,
    pub icplb_addr: [u32; 16],
    pub icplb_data: [u32; 16],
    pub dctl: u32,
    pub dstat: u32,
    pub dfault: u32,
    pub dcplb_addr: [u32; 16],
    pub dcplb_data: [u32; 16],
    /// Memo of granted data accesses; never part of the architectural state.
    memo: DataMemo,
}

/// Granted data-access decisions, one tag per slot, keyed by 1 KiB page, write and mode.
/// 1 KiB is the smallest CPLB page (PRM "Memory Pages"), and the L1 window that picks the
/// default-CPLB bits is page-aligned, so every address in a page gets the same decision.
/// Only grants are remembered: a grant leaves DSTAT and DCPLB_FAULT_ADDR untouched, so
/// replaying it is exact, and misses and faults always take the full path. Any write
/// through `Mmu::write` or `Interp::mmu_mut` clears the memo.
#[derive(Clone, Debug)]
struct DataMemo {
    slots: [u32; MEMO_SLOTS],
    /// Counts the flushes, so a cache built on the memo's grants (the translator's TLB)
    /// knows when they stop holding.
    epoch: u64,
    /// Counts the changes of the instruction-side registers (ICTL and the ICPLBs), for the
    /// caches built on instruction-fetch cacheability (the timing model's).
    iepoch: u64,
}

const MEMO_SLOTS: usize = 256;
const MEMO_EMPTY: u32 = u32::MAX;

impl Default for DataMemo {
    fn default() -> Self {
        DataMemo {
            slots: [MEMO_EMPTY; MEMO_SLOTS],
            epoch: 0,
            iepoch: 0,
        }
    }
}

/// The memo is a cache, so two blocks with the same registers compare equal.
impl PartialEq for DataMemo {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for DataMemo {}

fn memo_key(addr: u32, write: bool, supervisor: bool) -> u32 {
    ((addr >> 10) << 2) | (u32::from(write) << 1) | u32::from(supervisor)
}

/// Page mask for a DATA register's PSIZE field.
fn page_mask(data: u32) -> u32 {
    let psize = ((data >> 16) & 0xf).min(10);
    let size: u64 = 1024u64 << (2 * psize);
    !((size - 1) as u32)
}

/// Lookup result: the matching entry, none, or several.
enum Hit {
    None,
    One(usize),
    Many,
}

fn lookup(addrs: &[u32; 16], datas: &[u32; 16], addr: u32) -> Hit {
    let mut hit = Hit::None;
    for k in 0..16 {
        if datas[k] & VALID == 0 {
            continue;
        }
        let m = page_mask(datas[k]);
        if addrs[k] & m == addr & m {
            hit = match hit {
                Hit::None => Hit::One(k),
                _ => Hit::Many,
            };
        }
    }
    hit
}

impl Mmu {
    pub fn reset(&mut self) {
        *self = Mmu::default();
    }

    /// Whether this block serves `addr` (32-bit aligned core MMR addresses only).
    pub fn owns(addr: u32) -> bool {
        matches!(
            addr,
            DCTL | DSTAT
                | DCPLB_FAULT_ADDR
                | DCPLB_DFLT
                | ICTL
                | ISTAT
                | ICPLB_FAULT_ADDR
                | ICPLB_DFLT
        ) || (DCPLB_ADDR..DCPLB_ADDR + 0x40).contains(&addr)
            || (DCPLB_DATA..DCPLB_DATA + 0x40).contains(&addr)
            || (ICPLB_ADDR..ICPLB_ADDR + 0x40).contains(&addr)
            || (ICPLB_DATA..ICPLB_DATA + 0x40).contains(&addr)
    }

    pub fn read(&self, addr: u32) -> u32 {
        let idx = |base: u32| ((addr - base) / 4) as usize;
        match addr {
            // Bit 0 of both control registers has no field and reads 1 (its reset value in
            // Figures 7-12 and 7-19; a unit reads `0x207` after the firmware wrote `0x206`).
            DCTL => self.dctl | RESERVED_ONE,
            DCPLB_DFLT => self.dcplb_dflt,
            ICPLB_DFLT => self.icplb_dflt,
            DSTAT => self.dstat,
            DCPLB_FAULT_ADDR => self.dfault,
            ICTL => self.ictl | RESERVED_ONE,
            ISTAT => self.istat,
            ICPLB_FAULT_ADDR => self.ifault,
            a if (DCPLB_ADDR..DCPLB_ADDR + 0x40).contains(&a) => self.dcplb_addr[idx(DCPLB_ADDR)],
            a if (DCPLB_DATA..DCPLB_DATA + 0x40).contains(&a) => self.dcplb_data[idx(DCPLB_DATA)],
            a if (ICPLB_ADDR..ICPLB_ADDR + 0x40).contains(&a) => self.icplb_addr[idx(ICPLB_ADDR)],
            a if (ICPLB_DATA..ICPLB_DATA + 0x40).contains(&a) => self.icplb_data[idx(ICPLB_DATA)],
            _ => 0,
        }
    }

    pub fn write(&mut self, addr: u32, v: u32) {
        // The memo's grants rest on the data-side registers only; a write leaving them as
        // they were (an instruction-side register, a status register, the same value again)
        // keeps them.
        let data = (self.dctl, self.dcplb_dflt, self.dcplb_addr, self.dcplb_data);
        let inst = (self.ictl, self.icplb_dflt, self.icplb_addr, self.icplb_data);
        self.set(addr, v);
        if data != (self.dctl, self.dcplb_dflt, self.dcplb_addr, self.dcplb_data) {
            self.flush_memo();
        }
        if inst != (self.ictl, self.icplb_dflt, self.icplb_addr, self.icplb_data) {
            self.memo.iepoch = self.memo.iepoch.wrapping_add(1);
        }
    }

    fn set(&mut self, addr: u32, v: u32) {
        let idx = |base: u32| ((addr - base) / 4) as usize;
        match addr {
            DCTL => self.dctl = v,
            DCPLB_DFLT => self.dcplb_dflt = v,
            ICPLB_DFLT => self.icplb_dflt = v,
            DSTAT => {}
            DCPLB_FAULT_ADDR => {}
            ICTL => self.ictl = v,
            ISTAT => {}
            ICPLB_FAULT_ADDR => {}
            a if (DCPLB_ADDR..DCPLB_ADDR + 0x40).contains(&a) => {
                self.dcplb_addr[idx(DCPLB_ADDR)] = v
            }
            a if (DCPLB_DATA..DCPLB_DATA + 0x40).contains(&a) => {
                self.dcplb_data[idx(DCPLB_DATA)] = v
            }
            a if (ICPLB_ADDR..ICPLB_ADDR + 0x40).contains(&a) => {
                self.icplb_addr[idx(ICPLB_ADDR)] = v
            }
            a if (ICPLB_DATA..ICPLB_DATA + 0x40).contains(&a) => {
                self.icplb_data[idx(ICPLB_DATA)] = v
            }
            _ => {}
        }
    }

    /// A supervisor-mode MMR read the bus refused (`BusFault::ReadRefused`, EXCAUSE 0x2E):
    /// `L1DM_DCPLB_FAULT_ADDR` takes the address and `L1DM_DSTAT` reads `MODE` (bit 17,
    /// supervisor) with `RW` 0 (a read), no DCPLB entry and `ILLADDR` 0 (Table 7-26). `// observed:`
    /// a unit's master after one refused read of each of nine holes (the hardware sweep's
    /// fault-status pass, `docs/devices/measured.md`): the fault address was the address read and
    /// `DSTAT` read `0x00020000`. Only a supervisor reaches an MMR (a user-mode access raises
    /// 0x23 before the bus sees it), so `MODE` is always set here.
    pub fn note_refused_read(&mut self, addr: u32) {
        self.dstat = 1 << 17;
        self.dfault = addr;
    }

    /// Forget every remembered grant; call after changing the registers directly.
    pub fn flush_memo(&mut self) {
        let epoch = self.memo.epoch.wrapping_add(1);
        let iepoch = self.memo.iepoch.wrapping_add(1);
        self.memo = DataMemo::default();
        self.memo.epoch = epoch;
        self.memo.iepoch = iepoch;
    }

    /// Changes whenever the instruction-side registers may have (`DataMemo::iepoch`).
    pub(crate) fn inst_epoch(&self) -> u64 {
        self.memo.iepoch
    }

    /// Changes whenever the remembered grants are forgotten (every register write).
    pub(crate) fn memo_epoch(&self) -> u64 {
        self.memo.epoch
    }

    /// A data access check (DAG0 or DAG1 does not matter functionally; DAG0 is reported).
    pub fn check_data(&mut self, addr: u32, write: bool, supervisor: bool) -> Result<(), ExcCause> {
        if self.dctl & ENCPLB == 0 {
            // No CPLBs and no cache is the reset state: one test on this path, none on the
            // memo's, where a restricted address is never remembered as a grant.
            if self.dctl & CFG_MASK != 0 {
                return self.check_restricted(addr, write, supervisor);
            }
            return Ok(());
        }
        let key = memo_key(addr, write, supervisor);
        let slot = key as usize % MEMO_SLOTS;
        if self.memo.slots[slot] == key {
            return Ok(());
        }
        let r = self.check_data_full(addr, write, supervisor);
        if r.is_ok() {
            self.memo.slots[slot] = key;
        }
        r
    }

    /// Whether [`Mmu::check_data`] would pass the access, without its side effects (the memo,
    /// the fault registers).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn data_allowed(&self, addr: u32, write: bool, supervisor: bool) -> bool {
        if self.restricted(addr) {
            return false;
        }
        if self.dctl & ENCPLB == 0 {
            return true;
        }
        let ok = |d: u32, sw: u32, ur: u32, uw: u32| match (supervisor, write) {
            (true, false) => true,
            (true, true) => d & sw != 0,
            (false, false) => d & ur != 0,
            (false, true) => d & uw != 0,
        };
        match lookup(&self.dcplb_addr, &self.dcplb_data, addr) {
            Hit::None => {
                let d = self.dcplb_dflt;
                let (eom, uread, uwrite, swrite) = if in_l1(addr) {
                    (L1_EOM, L1_UREAD, L1_UWRITE, L1_SWRITE)
                } else {
                    (SYS_EOM, SYS_UREAD, SYS_UWRITE, SYS_SWRITE)
                };
                d & eom != 0 && ok(d, swrite, uread, uwrite)
            }
            Hit::Many => false,
            Hit::One(k) => ok(self.dcplb_data[k], SWRITE, UREAD, UWRITE),
        }
    }

    /// Whether `addr` is L1 data SRAM the current `CFG` gives to the cache, which only `ENX`
    /// lets a load or store reach (see the module doc).
    fn restricted(&self, addr: u32) -> bool {
        if self.dctl & ENX != 0 {
            return false;
        }
        match self.dctl & CFG_MASK {
            CFG_BLOCK_A => CACHE_A.contains(&addr),
            CFG_BLOCKS_AB => CACHE_A.contains(&addr) || CACHE_B.contains(&addr),
            _ => false,
        }
    }

    /// The restricted-space fault, before any CPLB is consulted.
    fn check_restricted(
        &mut self,
        addr: u32,
        write: bool,
        supervisor: bool,
    ) -> Result<(), ExcCause> {
        if !self.restricted(addr) {
            return Ok(());
        }
        self.dstat = (u32::from(write) << 16) | (u32::from(supervisor) << 17);
        self.dfault = addr;
        Err(ExcCause::DataProtection)
    }

    fn check_data_full(
        &mut self,
        addr: u32,
        write: bool,
        supervisor: bool,
    ) -> Result<(), ExcCause> {
        self.check_restricted(addr, write, supervisor)?;
        let status = |fault: u32| fault | (u32::from(write) << 16) | (u32::from(supervisor) << 17);
        match lookup(&self.dcplb_addr, &self.dcplb_data, addr) {
            Hit::None => {
                let d = self.dcplb_dflt;
                let (eom, uread, uwrite, swrite) = if in_l1(addr) {
                    (L1_EOM, L1_UREAD, L1_UWRITE, L1_SWRITE)
                } else {
                    (SYS_EOM, SYS_UREAD, SYS_UWRITE, SYS_SWRITE)
                };
                if d & eom == 0 {
                    self.dstat = status(0);
                    self.dfault = addr;
                    return Err(ExcCause::DataCplbMiss);
                }
                let ok = match (supervisor, write) {
                    (true, false) => true,
                    (true, true) => d & swrite != 0,
                    (false, false) => d & uread != 0,
                    (false, true) => d & uwrite != 0,
                };
                if ok {
                    Ok(())
                } else {
                    self.dstat = status(0);
                    self.dfault = addr;
                    Err(ExcCause::DataProtection)
                }
            }
            Hit::Many => {
                self.dstat = status(0);
                self.dfault = addr;
                Err(ExcCause::DataCplbMultipleHits)
            }
            Hit::One(k) => {
                let d = self.dcplb_data[k];
                let ok = match (supervisor, write) {
                    (true, false) => true,
                    (true, true) => d & SWRITE != 0,
                    (false, false) => d & UREAD != 0,
                    (false, true) => d & UWRITE != 0,
                };
                if ok {
                    Ok(())
                } else {
                    self.dstat = status(1 << k);
                    self.dfault = addr;
                    Err(ExcCause::DataProtection)
                }
            }
        }
    }

    /// An instruction fetch check.
    pub fn check_fetch(&mut self, addr: u32, supervisor: bool) -> Result<(), ExcCause> {
        if self.ictl & ENCPLB == 0 {
            return Ok(());
        }
        let status = |fault: u32| fault | (u32::from(supervisor) << 17);
        match lookup(&self.icplb_addr, &self.icplb_data, addr) {
            Hit::None => {
                let d = self.icplb_dflt;
                let (eom, uread) = if in_l1(addr) {
                    (L1_EOM, L1_UREAD)
                } else {
                    (SYS_EOM, SYS_UREAD)
                };
                if d & eom == 0 {
                    self.istat = status(0);
                    self.ifault = addr;
                    return Err(ExcCause::FetchCplbMiss);
                }
                if supervisor || d & uread != 0 {
                    Ok(())
                } else {
                    self.istat = status(0);
                    self.ifault = addr;
                    Err(ExcCause::FetchProtection)
                }
            }
            Hit::Many => {
                self.istat = status(0);
                self.ifault = addr;
                Err(ExcCause::FetchCplbMultipleHits)
            }
            Hit::One(k) => {
                if supervisor || self.icplb_data[k] & UREAD != 0 {
                    Ok(())
                } else {
                    self.istat = status(1 << k);
                    self.ifault = addr;
                    Err(ExcCause::FetchProtection)
                }
            }
        }
    }

    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in [
            self.ictl,
            self.istat,
            self.ifault,
            self.dctl,
            self.dstat,
            self.dfault,
            self.icplb_dflt,
            self.dcplb_dflt,
        ] {
            w.put_u32(v)?;
        }
        for arr in [
            &self.icplb_addr,
            &self.icplb_data,
            &self.dcplb_addr,
            &self.dcplb_data,
        ] {
            for v in arr {
                w.put_u32(*v)?;
            }
        }
        Ok(())
    }

    pub fn read_from(r: &mut dyn Read) -> std::io::Result<Mmu> {
        let mut m = Mmu {
            ictl: r.get_u32()?,
            istat: r.get_u32()?,
            ifault: r.get_u32()?,
            dctl: r.get_u32()?,
            dstat: r.get_u32()?,
            dfault: r.get_u32()?,
            icplb_dflt: r.get_u32()?,
            dcplb_dflt: r.get_u32()?,
            ..Default::default()
        };
        for arr in [
            &mut m.icplb_addr,
            &mut m.icplb_data,
            &mut m.dcplb_addr,
            &mut m.dcplb_data,
        ] {
            for v in arr.iter_mut() {
                *v = r.get_u32()?;
            }
        }
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit reads `0x207` from both control registers after the firmware wrote `0x206`.
    #[test]
    fn a_refused_read_leaves_its_address_and_supervisor_read() {
        let mut m = Mmu::default();
        m.note_refused_read(0x2000_2044);
        assert_eq!(m.read(DSTAT), 0x0002_0000);
        assert_eq!(m.read(DCPLB_FAULT_ADDR), 0x2000_2044);
    }

    #[test]
    fn control_registers_read_bit_0_set() {
        let mut m = Mmu::default();
        assert_eq!(m.read(DCTL), 1);
        assert_eq!(m.read(ICTL), 1);
        m.write(DCTL, 0x206);
        m.write(ICTL, 0x206);
        assert_eq!(m.read(DCTL), 0x207);
        assert_eq!(m.read(ICTL), 0x207);
    }

    #[test]
    fn data_lookup() {
        let mut m = Mmu::default();
        assert_eq!(m.check_data(0x1234, true, false), Ok(()), "CPLBs disabled");
        m.write(DCTL, ENCPLB);
        assert_eq!(
            m.check_data(0x1234, false, true),
            Err(ExcCause::DataCplbMiss)
        );
        assert_eq!(m.dfault, 0x1234);
        // A 4 KB page at 0x1000 readable by all, writable by supervisor only.
        m.write(DCPLB_ADDR, 0x1000);
        m.write(DCPLB_DATA, VALID | UREAD | SWRITE | (1 << 16));
        assert_eq!(m.check_data(0x1234, false, false), Ok(()));
        assert_eq!(m.check_data(0x1ffc, true, true), Ok(()));
        assert_eq!(
            m.check_data(0x1234, true, false),
            Err(ExcCause::DataProtection)
        );
        assert_eq!(m.dstat, 1 | (1 << 16));
        assert_eq!(
            m.check_data(0x2000, false, true),
            Err(ExcCause::DataCplbMiss)
        );
        // A second entry covering the same page: multiple hits.
        m.write(DCPLB_ADDR + 4, 0x1800);
        m.write(DCPLB_DATA + 4, VALID | (1 << 16));
        assert_eq!(
            m.check_data(0x1234, false, true),
            Err(ExcCause::DataCplbMultipleHits)
        );
        assert_eq!(m.read(DCPLB_DATA + 4), VALID | (1 << 16));
    }

    /// PRM pp. 7-12/7-13: with ENX clear a load or store to L1 data SRAM in use as cache is a
    /// Data Access CPLB Protection Violation "irrespective of the CPLB setting"; with ENX set
    /// the access is controlled by the data CPLBs if they are enabled. `CFG` (Table 7-24): 1
    /// block A, 3 blocks A and B, each giving its upper 16 KB (Table 7-7, A[14] = 1).
    #[test]
    fn l1_data_in_use_as_cache_is_restricted() {
        const CFG_A: u32 = 1 << 2;
        const CFG_AB: u32 = 3 << 2;
        const A: u32 = 0x1180_4000;
        const B: u32 = 0x1190_4000;
        let mut m = Mmu::default();
        for addr in [A, A + 0x3fff, B, B + 0x3fff] {
            assert_eq!(m.check_data(addr, false, true), Ok(()), "all SRAM at reset");
        }
        // Block A only, CPLBs off: the fault, its status and its address.
        m.write(DCTL, CFG_A);
        assert_eq!(m.check_data(A, false, true), Err(ExcCause::DataProtection));
        assert_eq!((m.dstat, m.dfault), (1 << 17, A));
        assert_eq!(
            m.check_data(A + 0x3ffc, true, false),
            Err(ExcCause::DataProtection)
        );
        assert_eq!((m.dstat, m.dfault), (1 << 16, A + 0x3ffc));
        assert_eq!(m.check_data(A - 4, false, true), Ok(()), "below: SRAM");
        assert_eq!(m.check_data(A + 0x4000, false, true), Ok(()), "above");
        assert_eq!(m.check_data(B, false, true), Ok(()), "block B is SRAM");
        // Both blocks; DCBS and CBYPASS choose how the cache works, not what it occupies.
        for extra in [0, 1 << 4, 1 << 8] {
            m.write(DCTL, CFG_AB | extra);
            for addr in [A, A + 0x3ffc, B, B + 0x3ffc] {
                assert_eq!(
                    m.check_data(addr, false, true),
                    Err(ExcCause::DataProtection)
                );
            }
            assert_eq!(m.check_data(B - 4, true, true), Ok(()));
        }
        // CPLBs on with an entry that grants the page, and with no entry at all: the same
        // fault, no entry named in FAULT, and never remembered as a grant.
        m.write(DCPLB_ADDR, A);
        m.write(DCPLB_DATA, VALID | UREAD | UWRITE | SWRITE | (1 << 16));
        m.write(DCTL, CFG_A | ENCPLB);
        for _ in 0..2 {
            assert_eq!(m.check_data(A, false, true), Err(ExcCause::DataProtection));
            assert_eq!(m.dstat & 0xffff, 0);
        }
        // ENX: back to the CPLBs, or no check with them off.
        m.write(DCTL, CFG_A | ENCPLB | ENX);
        assert_eq!(m.check_data(A, false, true), Ok(()));
        m.write(DCPLB_DATA, 0);
        assert_eq!(m.check_data(A, false, true), Err(ExcCause::DataCplbMiss));
        m.write(DCTL, CFG_A | ENX);
        assert_eq!(m.check_data(A, true, false), Ok(()));
        // A grant remembered as SRAM does not outlive the CFG write.
        m.write(DCTL, ENCPLB);
        m.write(DCPLB_DATA, VALID | UREAD | UWRITE | SWRITE | (1 << 16));
        assert_eq!(m.check_data(A, false, true), Ok(()));
        m.write(DCTL, ENCPLB | CFG_A);
        assert_eq!(m.check_data(A, false, true), Err(ExcCause::DataProtection));
        // CFG = 2 is not in Table 7-24; like `timing::mem::dcache_block`, no cache.
        m.write(DCTL, 2 << 2);
        assert_eq!(m.check_data(A, false, true), Ok(()));
    }

    #[test]
    fn remembered_grants_follow_register_changes() {
        let mut m = Mmu::default();
        m.write(DCTL, ENCPLB);
        m.write(DCPLB_ADDR, 0x1000);
        m.write(DCPLB_DATA, VALID | UREAD | UWRITE | SWRITE | (1 << 16));
        // Granted twice: the second answer comes from the memo.
        assert_eq!(m.check_data(0x1234, true, false), Ok(()));
        assert_eq!(m.check_data(0x1238, true, false), Ok(()));
        // An MMR write revoking user writes must be seen at once.
        m.write(DCPLB_DATA, VALID | UREAD | SWRITE | (1 << 16));
        assert_eq!(
            m.check_data(0x1234, true, false),
            Err(ExcCause::DataProtection)
        );
        assert_eq!((m.dstat, m.dfault), (1 | (1 << 16), 0x1234));
        // A grant in one mode or direction does not grant the other.
        assert_eq!(m.check_data(0x1234, true, true), Ok(()));
        assert_eq!(
            m.check_data(0x1234, true, false),
            Err(ExcCause::DataProtection)
        );
        // A direct register change followed by flush_memo (what Interp::mmu_mut does).
        assert_eq!(m.check_data(0x1234, false, false), Ok(()));
        m.dcplb_data[0] = 0;
        m.flush_memo();
        assert_eq!(
            m.check_data(0x1234, false, false),
            Err(ExcCause::DataCplbMiss)
        );
        // A clone with an empty memo compares equal to one with a full memo.
        let mut a = m.clone();
        a.flush_memo();
        assert_eq!(a, m);
    }

    #[test]
    fn fetch_lookup() {
        let mut m = Mmu::default();
        m.write(ICTL, ENCPLB);
        m.write(ICPLB_ADDR + 8, 0x11a0_0000);
        m.write(ICPLB_DATA + 8, VALID | (3 << 16));
        assert_eq!(m.check_fetch(0x11a0_ffff, true), Ok(()));
        assert_eq!(
            m.check_fetch(0x11a0_0000, false),
            Err(ExcCause::FetchProtection)
        );
        assert_eq!(
            m.check_fetch(0x11a1_0000, true),
            Err(ExcCause::FetchCplbMiss)
        );
        assert_eq!(m.ifault, 0x11a1_0000);
        let mut buf = Vec::new();
        m.write_to(&mut buf).unwrap();
        assert_eq!(Mmu::read_from(&mut buf.as_slice()).unwrap(), m);
    }
}
