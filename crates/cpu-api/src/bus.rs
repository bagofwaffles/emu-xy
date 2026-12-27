//! The bus as a core sees it.

use crate::exc::ExcCause;

/// Access width in bytes. Blackfin+ loads and stores are 1, 2 or 4 bytes; 8 covers a 64-bit
/// instruction fetch and DMA word pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    /// One byte.
    B1,
    /// Two bytes.
    B2,
    /// Four bytes.
    B4,
    /// Eight bytes.
    B8,
}

impl Width {
    /// The width in bytes.
    pub const fn bytes(self) -> u8 {
        match self {
            Width::B1 => 1,
            Width::B2 => 2,
            Width::B4 => 4,
            Width::B8 => 8,
        }
    }

    /// From a byte count, `None` for anything but 1, 2, 4 or 8.
    pub const fn from_bytes(n: u8) -> Option<Width> {
        match n {
            1 => Some(Width::B1),
            2 => Some(Width::B2),
            4 => Some(Width::B4),
            8 => Some(Width::B8),
            _ => None,
        }
    }

    /// The value mask for this width.
    pub const fn mask(self) -> u64 {
        match self {
            Width::B8 => u64::MAX,
            w => (1u64 << (8 * w.bytes() as u32)) - 1,
        }
    }
}

/// Why the bus refused an access. The core turns it into an exception; the suggested cause is
/// [`BusFault::excause`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BusFault {
    /// No memory, device or MMR at this address.
    Unmapped { addr: u32 },
    /// The address is not aligned to the access width. The PRM requires MMR and I/O accesses to
    /// be aligned to the data size; the bus applies that rule to MMR space only (misaligned RAM
    /// accesses are legal and the core handles their cost).
    Misaligned { addr: u32, width: Width },
    /// A write to read-only memory (the boot ROM).
    ReadOnly { addr: u32 },
    /// An MMR address inside a mapped MMR space that no device claims, when the bus is
    /// configured to fault on those (see the bus crate's unmapped-MMR policy).
    UnmappedMmr { addr: u32 },
    /// An MMR address whose read the silicon answers with an error instead of a value: a
    /// reserved offset in a peripheral's page or an unpopulated page, as the BF703 master's
    /// answered a read pass on a unit (the bus crate's `measured::MeasuredReads`,
    /// `docs/devices/measured.md`). The core raises EXCAUSE 0x2E, the code the unit gave.
    ReadRefused { addr: u32 },
}

impl BusFault {
    /// The faulting address.
    pub const fn addr(self) -> u32 {
        match self {
            BusFault::Unmapped { addr }
            | BusFault::Misaligned { addr, .. }
            | BusFault::ReadOnly { addr }
            | BusFault::UnmappedMmr { addr }
            | BusFault::ReadRefused { addr } => addr,
        }
    }

    /// Whether the fault is an access to a location that does not exist (an unmapped address,
    /// an unclaimed MMR), which the core reports by setting `ILLADDR` (bit 19) in
    /// `L1DM_DSTAT` for a data access or `L1IM_ISTAT` for a fetch, with the address in
    /// `L1DM_DCPLB_FAULT_ADDR` / `L1IM_ICPLB_FAULT_ADDR` (PRM Tables 7-26 and 7-18). A
    /// misaligned access and a write to the ROM are not illegal addresses, and neither is a
    /// refused MMR read: the read pass recorded only its `EXCAUSE`, not `DSTAT`. The OS's exception
    /// reporter at `0x8c0d002c` reads both status and fault-address registers for every
    /// exception.
    pub const fn illegal_address(self) -> bool {
        matches!(
            self,
            BusFault::Unmapped { .. } | BusFault::UnmappedMmr { .. }
        )
    }

    /// The `EXCAUSE` a core should register for this fault, per the PRM's Table 4-12: an
    /// illegal data memory access is a data protection violation (0x23), a misaligned I/O
    /// access 0x24, a fetch from a non-existent location an I-fetch access exception (0x29), a
    /// misaligned fetch 0x2A. HRM unverified: whether the BF70x reports an access to a
    /// non-populated region as 0x23 or as a hardware error (`IVHW`) is the HRM's call; the
    /// bootloader's handlers (observed) decode 0x23 and the CPLB codes, so 0x23 is
    /// the defensible default until the HRM is checked.
    pub const fn excause(self, fetch: bool) -> ExcCause {
        match (self, fetch) {
            (BusFault::Misaligned { .. }, false) => ExcCause::DataMisaligned,
            (BusFault::Misaligned { .. }, true) => ExcCause::FetchMisaligned,
            // measured: the unit's master took 0x2E for these reads (PRM Table 4-12 also makes
            // 0x2E the code of an error no other cause covers)
            (BusFault::ReadRefused { .. }, false) => ExcCause::IllegalSupervisorResource,
            (_, false) => ExcCause::DataProtection,
            (_, true) => ExcCause::FetchAccess,
        }
    }
}

#[cfg(test)]
mod fault_tests {
    use super::*;

    #[test]
    fn illegal_address_marks_non_existent_locations_only() {
        assert!(BusFault::Unmapped { addr: 0 }.illegal_address());
        assert!(BusFault::UnmappedMmr { addr: 0x2000_0000 }.illegal_address());
        assert!(!BusFault::ReadOnly { addr: 0x0400_0000 }.illegal_address());
        assert!(!BusFault::Misaligned {
            addr: 0x2000_0001,
            width: Width::B4
        }
        .illegal_address());
    }
}

impl std::fmt::Display for BusFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BusFault::Unmapped { addr } => write!(f, "unmapped address {addr:08x}"),
            BusFault::Misaligned { addr, width } => {
                write!(f, "misaligned {}-byte access at {addr:08x}", width.bytes())
            }
            BusFault::ReadOnly { addr } => write!(f, "write to read-only memory at {addr:08x}"),
            BusFault::UnmappedMmr { addr } => write!(f, "unmapped MMR {addr:08x}"),
            BusFault::ReadRefused { addr } => write!(f, "MMR read refused at {addr:08x}"),
        }
    }
}

/// The interrupt lines as [`Bus::poll_irq`] reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IrqLines {
    /// Current level of each of the sixteen CEC lines, bit n = `IVGn` asserted.
    pub level: u16,
    /// Lines that went from deasserted to asserted since the previous poll, whether or not they
    /// are still asserted: a pulse shorter than a poll interval must still latch in `ILAT`.
    pub rose: u16,
}

/// What [`Bus::mmr_word`] gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MmrWord {
    /// The word read; 0 for a store.
    pub value: u32,
    /// [`Bus::poll_irq`] after the access.
    pub lines: Option<IrqLines>,
}

/// What a core needs from the outside world. The bus crate's `SystemBus` implements it; tests
/// may implement it directly.
///
/// Values are little-endian as the Blackfin+ sees them: a `read` of width 4 at `a` returns the
/// bytes `a..a+4` with `a` in the low byte. Values wider than the width are masked by the bus.
pub trait Bus {
    /// A data load.
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault>;

    /// A data store.
    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault>;

    /// An instruction fetch. Distinct from `read` because L1 instruction memory is not
    /// accessible to loads and stores (PRM, L1 Instruction Memory) and because the trace hooks
    /// tell them apart.
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault>;

    /// The interrupt lines, if any changed since the last poll; `None` means unchanged. The
    /// core calls this at the start of `run` and after every MMR access at least, and applies
    /// [`crate::Cpu::raise`] for every bit in `rose` and every bit newly set in `level` since
    /// its own last view, and [`crate::Cpu::lower`] for every bit that fell.
    fn poll_irq(&mut self) -> Option<IrqLines>;

    /// Whether the machine asks the running core to end its `run` early, with
    /// [`crate::Exit::Budget`]: an event the core's own accesses scheduled is due before the
    /// end the machine planned for this run (`bus::Machine::set_solo_ns`). A core that honours
    /// it checks after an MMR access (the only accesses that reach devices) and returns once the
    /// instruction completes; one that never checks still runs, to its budget, but then the
    /// event fires up to a solo run late, so `Machine::set_solo_ns` assumes every core honours
    /// it (`cpu-bf`, `rom::RomCore` and `NullCpu` do).
    fn yield_requested(&mut self) -> bool {
        false
    }

    /// Whether a core that runs ahead of the machine's time ([`crate::Cpu::run_ahead`]) may load
    /// from `addr` now, not RAM: the read acts on nothing, does not read the time, and gives what
    /// it will give when that time comes. The answer holds for the next access.
    fn reads_ahead(&mut self, addr: u32) -> bool {
        let _ = addr;
        false
    }

    /// The access an instruction makes to the aligned MMR word at `addr`, a store of `store` or a
    /// load, with what a core does around one: [`Bus::elapse`] by `elapsed`, the access, and (but
    /// for a fault) [`Bus::poll_irq`]. The default makes these calls; a bus may do them at once.
    fn mmr_word(
        &mut self,
        elapsed: u64,
        addr: u32,
        store: Option<u32>,
    ) -> Result<MmrWord, BusFault> {
        if elapsed > 0 {
            self.elapse(elapsed);
        }
        let value = match store {
            Some(v) => {
                self.write(addr, Width::B4, u64::from(v))?;
                0
            }
            None => self.read(addr, Width::B4)? as u32,
        };
        Ok(MmrWord {
            value,
            lines: self.poll_irq(),
        })
    }

    /// Whether a run of several turns ([`crate::Cpu::run_turns`]) must end with the turn it is in:
    /// the core's accesses did something the machine or another core acts on between turns
    /// (`bus::SystemBus::begin_turns`), or asked for the run's end ([`Bus::yield_requested`]): a turn
    /// the core begins has no such request before it. The default, for a bus that does not know, is
    /// true.
    fn turns_over(&mut self) -> bool {
        true
    }

    /// A run of turns with [`crate::Turns::from_stop`] ends at `pc`, `n` cycles after its start:
    /// its cycles are used up, or an access has asked for the end; the bus has been told of all of
    /// them. A machine that can do what it does between two runs right here, without a call of the
    /// core, does it, puts the next run into `turns` (its `end` more than `n`, from the same start)
    /// and answers true: the core goes on as in a new run. By default the run ends.
    fn next_run(&mut self, _pc: u32, _n: u64, _turns: &mut crate::Turns) -> bool {
        false
    }

    /// A load performed by a functional model of hardware (the boot ROM's model, `crates/rom`)
    /// rather than by an instruction: dispatched exactly like [`Bus::read`] (devices see it and may
    /// act on it) but not reported to the MMR trace hook. The trace shows what such a model did
    /// through [`Bus::model_line`] instead, as the reference boot emulator's model lines do. The
    /// default is the traced load, for buses without a trace.
    fn read_untraced(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.read(addr, width)
    }

    /// A RAM store by the core that the core has already checked against the code it caches
    /// (the translator's write barrier, `code_written`, follows it): as [`Bus::write`], except that
    /// a bus need not add it to its record of RAM written behind the core's back
    /// (`docs/interfaces.md`); it still lands in the bus's memory, where devices (DMA) read it.
    /// Every other store goes through `write`. The default is `write`.
    fn write_checked(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.write(addr, width, value)
    }

    /// The plain memory a core may reach through host pointers while it runs, in place of
    /// `read` (every window) and `write_checked` (a `writable` window), handed to `sink` one
    /// window at a time (`docs/interfaces.md`, "Host pointers into RAM"). A window may be
    /// offered only where those two calls do nothing but read or write the bytes. A core asks
    /// at the start of each `Cpu::run` and forgets the windows before it returns; a bus that
    /// forwards another bus's windows must keep that bus alive and its bytes unreferenced for
    /// as long as the core runs. The default offers none: every access takes the full path.
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        let _ = sink;
    }

    /// A name for the set of windows [`Bus::ram_windows`] would offer now: while it stays the
    /// same `Some`, the windows are the ones it offered when it last had that value, so a core
    /// that kept them may skip the call. A bus whose windows may change returns a new value
    /// (never one any bus has returned before) from then on; a bus that forwards another's
    /// windows and offers a different set returns a value of its own. `None`, the default,
    /// promises nothing: ask every run.
    fn ram_epoch(&self) -> Option<u64> {
        None
    }

    /// The core's progress inside its current [`crate::Cpu::run`]: `cycles` more of its clock
    /// have passed since the run began or since the last call in this run. Devices see the
    /// time the machine started the run at plus the sum (`bus::DeviceCtx::now_ns`), so a core
    /// calls it before every access that may reach a device, with the cycles completed before
    /// the instruction making the access, and once more before `run` returns with the rest (a
    /// core that wraps another, as `rom::RomCore` does, then sees the sum over its inner runs).
    /// A core that never calls it leaves devices at the run's start time, the bound being one
    /// run. The default ignores it.
    fn elapse(&mut self, cycles: u64) {
        let _ = cycles;
    }

    /// Bulk access for a functional model (the boot ROM's memory routines and boot kernel,
    /// `crates/rom`), which otherwise moves bytes one [`Bus::read`] at a time: fill `buf` with
    /// the bytes at `addr..addr + buf.len()` in one step and answer `true`, but only where
    /// that is all the reads would have done (plain RAM or ROM, every byte in it). `false`
    /// leaves `buf` as it was and the caller reads as before. The default is `false`.
    fn read_plain_run(&mut self, addr: u32, buf: &mut [u8]) -> bool {
        let _ = (addr, buf);
        false
    }

    /// The store counterpart of [`Bus::read_plain_run`]: store `data` at `addr` upward in one
    /// step and answer `true`, but only where the result is exactly that of the caller's
    /// [`Bus::write`]s of it, made in address order, the first of `first` bytes (of one when
    /// `data` is shorter), each later one touching the bytes before it (the bus
    /// keeps the same record of RAM written behind the core's back, `docs/interfaces.md`).
    /// `false` stores nothing; the caller writes as before. The default is `false`.
    fn write_plain_run(&mut self, addr: u32, data: &[u8], first: usize) -> bool {
        let _ = (addr, data, first);
        false
    }

    /// The store counterpart of [`Bus::read_untraced`].
    fn write_untraced(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.write(addr, width, value)
    }

    /// A line for the MMR trace from a functional model running on this bus's behalf, in the
    /// reference's wording (`bootkernel block ...`), in order with the access lines. The default
    /// discards it.
    fn model_line(&mut self, line: &str) {
        let _ = line;
    }

    /// For a core that serves RAM from memory of its own ([`crate::OwnRam`]): hand over, in
    /// order, every write to RAM made through the bus since the last call (a device's DMA, a
    /// functional model running on the bus), with the bus's bytes, so the core can apply them
    /// to its memory before the next instruction. The bus's one record of such writes
    /// (`docs/interfaces.md`, "RAM written behind the core's back"); a bus whose RAM is the
    /// core's RAM hands them to `Cpu::invalidate` instead and gives nothing here. The default
    /// does nothing.
    fn drain_ram_writes(&mut self, sink: &mut dyn FnMut(u32, &[u8])) {
        let _ = sink;
    }

    /// Start a steady-loop record (`docs/wait-loops.md`): from now until
    /// [`Bus::steady_end`], the bus notes every MMR read the core makes through [`Bus::read`]
    /// (address, width, value) and whether each is *stable*: it returned a value without the
    /// device reading the time or acting through its context (no event scheduled or cancelled,
    /// no line driven, no notification, no model line, no RAM or backing write) and with the
    /// device's saved state unchanged, so the same read at any later point of the core's run,
    /// with nothing else reaching the bus in between, returns the same value and leaves the
    /// same state. Any other access through the bus during the record (a write, a read of a
    /// window region, an untraced access, a model line) spoils it. `false` (the default): the
    /// bus cannot tell, and the core must not skip anything that reads an MMR.
    fn steady_begin(&mut self) -> bool {
        false
    }

    /// End the record [`Bus::steady_begin`] started: `Some(n)` when every access since was a
    /// stable MMR read (`n` of them, possibly none), `None` otherwise or with no record. The
    /// reads stay available to [`Bus::steady_replay`] until the next `steady_begin`.
    fn steady_end(&mut self) -> Option<u32> {
        None
    }

    /// Account the recorded reads `first..first + count` once more, in order, as if the core had
    /// made them again: the MMR trace hook and the bus's own counters (the backing-store audit)
    /// see them; devices do not, since each read was shown to be stable. The default does
    /// nothing.
    fn steady_replay(&mut self, first: u32, count: u32) {
        let _ = (first, count);
    }

    /// Whether the bus models the data cache's contents or checks coherency against it
    /// (`crate::dcache`, `bus::dcache`): a core asks at the start of each `Cpu::run` and, while
    /// the answer is `true`, reports every data access outside L1 and MMR space, every data
    /// cache control instruction and every `L1DM_DCTL` write through [`Bus::dcache`], and makes
    /// no such access through a host pointer. The default: `false`.
    fn dcache_on(&self) -> bool {
        false
    }

    /// A data access or cache operation the core is about to make (`crate::dcache`), before it
    /// reaches memory. The answer may serve a load or take over a store. The default: go on.
    fn dcache(&mut self, op: &crate::dcache::DcacheOp) -> crate::dcache::DcacheAnswer {
        let _ = op;
        crate::dcache::DcacheAnswer::Normal
    }
}

/// A run of plain memory a core may access through a host pointer ([`Bus::ram_windows`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamWindow {
    base: u32,
    len: u32,
    ptr: *mut u8,
    writable: bool,
}

impl RamWindow {
    /// The window of guest addresses `base..base + len` at host address `ptr`.
    ///
    /// # Safety
    /// `ptr` must be valid for reads (and, if `writable`, writes) of `len` bytes for as long as
    /// a core may use the window: from the `ram_windows` call to the end of the `Cpu::run` that
    /// made it. During that time no Rust reference to those bytes may be alive except inside a
    /// call into the bus (which the core never overlaps with its own accesses), and the
    /// allocation must not move. The bytes are the memory itself: what `read` returns and what
    /// `write_checked` would store.
    #[allow(unsafe_code)]
    pub unsafe fn new(base: u32, len: u32, ptr: *mut u8, writable: bool) -> RamWindow {
        RamWindow {
            base,
            len,
            ptr,
            writable,
        }
    }

    /// The first guest address.
    pub fn base(&self) -> u32 {
        self.base
    }

    /// The length in bytes.
    pub fn len(&self) -> u32 {
        self.len
    }

    /// True for an empty window.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The host address of `base`.
    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// Stores may go through the pointer in place of `Bus::write_checked`.
    pub fn writable(&self) -> bool {
        self.writable
    }
}
