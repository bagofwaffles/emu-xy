//! What a core tells a bus that models the data cache's contents ([`crate::Bus::dcache`]).
//!
//! The core decodes cacheability itself (its CPLBs and `L1DM_DCTL`, PRM ch. 7); the bus keeps the
//! lines, their copies of memory, and the coherency checker (`bus::dcache`). A core reports
//! every data access outside L1 and the MMR spaces, every data cache control instruction and
//! every write of `L1DM_DCTL`, before the access touches memory, and only while
//! [`crate::Bus::dcache_on`] answered `true` at the start of its run.

/// How the data cache treats an access, as the core's CPLBs and `L1DM_DCTL` decode it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DcacheMode {
    /// Not cacheable (CPROPS, `ENCPLB` clear, or no block configured as cache): the access goes
    /// to memory.
    Uncached,
    /// A cacheable page with `L1DM_DCTL.CBYPASS` set: to memory, without disturbing the cache
    /// (PRM p. 7-11).
    Bypass,
    /// Write-back cacheable in data cache block `0` (A) or `1` (B).
    WriteBack(u8),
    /// Write-through cacheable in block `0` or `1`.
    WriteThrough(u8),
}

impl DcacheMode {
    /// The block a cacheable mode allocates in.
    pub fn block(self) -> Option<u8> {
        match self {
            DcacheMode::WriteBack(b) | DcacheMode::WriteThrough(b) => Some(b),
            _ => None,
        }
    }

    /// The modes of the first and the last byte of an access of `width` bytes at `addr`.
    pub fn span(
        modes: impl Fn(u32) -> DcacheMode,
        addr: u32,
        width: u8,
    ) -> (DcacheMode, DcacheMode) {
        let last = addr.wrapping_add(u32::from(width).saturating_sub(1));
        let mode = modes(addr);
        // a page is at least 1 KB: within one line the mode is the same
        let end = if last >> 5 == addr >> 5 {
            mode
        } else {
            modes(last)
        };
        (mode, end)
    }
}

/// One thing a core reports ([`crate::Bus::dcache`]). `pc` is the instruction's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DcacheOp {
    /// A data load of `width` bytes. `mode` is the first byte's and `end` the last byte's: they
    /// differ only for a misaligned access that crosses into another page ([`DcacheMode::span`]).
    Load {
        pc: u32,
        addr: u32,
        width: u8,
        mode: DcacheMode,
        end: DcacheMode,
    },
    /// A data store of `width` bytes of `value` (little-endian); `mode` and `end` as for a load.
    Store {
        pc: u32,
        addr: u32,
        width: u8,
        value: u64,
        mode: DcacheMode,
        end: DcacheMode,
    },
    /// `FLUSH [p]`: write the line back if dirty, keep it (PRM p. 7-12).
    Flush { pc: u32, addr: u32 },
    /// `FLUSHINV [p]`: write the line back if dirty and invalidate it.
    FlushInv { pc: u32, addr: u32 },
    /// `PREFETCH [p]`: allocate the line if `mode` is cacheable and it misses.
    Prefetch {
        pc: u32,
        addr: u32,
        mode: DcacheMode,
    },
    /// A write of `L1DM_DCTL` with `value` (the core's register after the write).
    Control { pc: u32, value: u32 },
}

/// The bus's answer to a [`DcacheOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DcacheAnswer {
    /// Go on as without the model: the access reads or writes the bus's memory as usual.
    Normal,
    /// A load served by the model (memory's bytes under a line the cache holds, for an access
    /// that bypasses the cache): use this value, the whole access's.
    Value(u64),
    /// A store the model made itself (to memory under a line the cache holds), the whole of it:
    /// do not write.
    Done,
}

/// A core's decoding of [`DcacheMode`] by address, as it stands (`Cpu::dcache_modes`).
pub type DcacheModes = Box<dyn Fn(u32) -> DcacheMode>;

/// A bus that reports every data access to the bus's data cache model as the core's own, at
/// `pc`: for code the emulator runs as a model in the core's place (the boot ROM's routines),
/// whose loads and stores the real core makes through its cache.
pub struct CachedBus<'a> {
    pub bus: &'a mut dyn crate::Bus,
    pub modes: &'a dyn Fn(u32) -> DcacheMode,
    pub pc: u32,
}

impl crate::Bus for CachedBus<'_> {
    fn read(&mut self, addr: u32, width: crate::Width) -> Result<u64, crate::BusFault> {
        let (mode, end) = DcacheMode::span(self.modes, addr, width.bytes());
        let op = DcacheOp::Load {
            pc: self.pc,
            addr,
            width: width.bytes(),
            mode,
            end,
        };
        match self.bus.dcache(&op) {
            DcacheAnswer::Value(v) => Ok(v),
            _ => self.bus.read(addr, width),
        }
    }

    fn write(&mut self, addr: u32, width: crate::Width, value: u64) -> Result<(), crate::BusFault> {
        let (mode, end) = DcacheMode::span(self.modes, addr, width.bytes());
        let op = DcacheOp::Store {
            pc: self.pc,
            addr,
            width: width.bytes(),
            value: value & width.mask(),
            mode,
            end,
        };
        match self.bus.dcache(&op) {
            DcacheAnswer::Done => Ok(()),
            _ => self.bus.write(addr, width, value),
        }
    }

    fn fetch(&mut self, addr: u32, width: crate::Width) -> Result<u64, crate::BusFault> {
        self.bus.fetch(addr, width)
    }

    fn poll_irq(&mut self) -> Option<crate::IrqLines> {
        self.bus.poll_irq()
    }

    fn yield_requested(&mut self) -> bool {
        self.bus.yield_requested()
    }

    fn turns_over(&mut self) -> bool {
        self.bus.turns_over()
    }

    fn next_run(&mut self, pc: u32, n: u64, turns: &mut crate::Turns) -> bool {
        self.bus.next_run(pc, n, turns)
    }

    fn read_untraced(&mut self, addr: u32, width: crate::Width) -> Result<u64, crate::BusFault> {
        self.bus.read_untraced(addr, width)
    }

    fn write_untraced(
        &mut self,
        addr: u32,
        width: crate::Width,
        value: u64,
    ) -> Result<(), crate::BusFault> {
        self.bus.write_untraced(addr, width, value)
    }

    fn elapse(&mut self, cycles: u64) {
        self.bus.elapse(cycles)
    }

    fn model_line(&mut self, line: &str) {
        self.bus.model_line(line)
    }

    fn dcache_on(&self) -> bool {
        self.bus.dcache_on()
    }

    fn dcache(&mut self, op: &DcacheOp) -> DcacheAnswer {
        self.bus.dcache(op)
    }
}

#[cfg(test)]
mod tests {
    use super::DcacheMode::{self, Uncached, WriteBack};

    #[test]
    fn an_access_across_a_page_has_a_mode_for_each_end() {
        let modes = |a: u32| {
            if a < 0x8000_1000 {
                WriteBack(0)
            } else {
                Uncached
            }
        };
        let span = |addr, width| DcacheMode::span(modes, addr, width);
        assert_eq!(span(0x8000_0ffc, 4), (WriteBack(0), WriteBack(0)));
        assert_eq!(span(0x8000_0ffe, 4), (WriteBack(0), Uncached));
        assert_eq!(span(0x8000_1000, 4), (Uncached, Uncached));
    }
}
