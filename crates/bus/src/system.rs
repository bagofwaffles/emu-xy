//! One core's bus: memories, devices, MMR dispatch, interrupt lines, the MMR trace hook, and
//! the timeline while this bus's core is running.

use crate::backing::Backing;
use crate::device::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use crate::measured::{AddrError, AddrErrors, MeasuredRead, MeasuredReads, WriteMasks};
use crate::memmap::{MemoryMap, Region, RegionKind};
use crate::ram::RamBuf;
use crate::timeline::Timeline;
use crate::CoreId;
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::{Bus, BusFault, Cpu, IrqLines, MmrEvent, MmrHook, MmrWord, RamWindow, Width};
use std::collections::BTreeMap;
use std::io::{Read, Write};

#[path = "steady.rs"]
mod steady;

/// What an access to an MMR address no device claims does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UnmappedMmr {
    /// The reference boot emulator's behaviour (its header: "every other MMR reads back what was
    /// last written, initial 0, or `mmr_init`"): reads return the backing store with the
    /// `read_or`/`read_and` masks applied, writes are stored. The default, because the bootloader
    /// and OS comparisons against the reference's logs need it and because the hardware's response
    /// to a non-existent MMR (an illegal access exception, PRM "Memory-Mapped Registers") would
    /// stop a run on the first register nobody has modelled yet.
    #[default]
    Backing,
    /// Fault ([`BusFault::UnmappedMmr`]); the core raises an exception. For finding every
    /// register a firmware touches.
    Fault,
    /// The silicon's answer to a system MMR address nothing claims: the access completes (a
    /// read returns 0, a write goes nowhere) and the bus error it gets raises the core's
    /// hardware error on the SEC (PRM "Hardware Error Interrupt", p. 4-47: logic outside the
    /// core that cannot complete a transfer "invokes a core hardware error interrupt on the
    /// SEC"), here `token` notified to device `sec`; each is logged `bus error <addr>`. Core
    /// MMR space (from `0x1FC00000`) keeps the backing store: what the core does with a core
    /// MMR it does not have is not this rule. The board's `[strict] unclaimed_mmr`.
    BusError { sec: DeviceId, token: u64 },
}

/// A registration error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusError {
    /// The claim is not inside an MMR or window region, or crosses a region boundary.
    ClaimOutsideMmr { device: String, range: Range },
    /// Two devices claim overlapping ranges.
    ClaimOverlap {
        device: String,
        other: String,
        range: Range,
    },
    /// More devices than `DeviceId` can number.
    TooManyDevices,
    /// A load into memory that does not exist or is not RAM/ROM.
    LoadOutsideMemory { addr: u32, len: usize },
}

impl std::fmt::Display for BusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BusError::ClaimOutsideMmr { device, range } => write!(
                f,
                "{device}: claim {:08x}+{:x} is not inside one MMR or window region",
                range.start, range.len
            ),
            BusError::ClaimOverlap {
                device,
                other,
                range,
            } => write!(
                f,
                "{device}: claim {:08x}+{:x} overlaps {other}",
                range.start, range.len
            ),
            BusError::TooManyDevices => write!(f, "too many devices"),
            BusError::LoadOutsideMemory { addr, len } => {
                write!(f, "load of {len} bytes at {addr:08x} is outside memory")
            }
        }
    }
}

impl std::error::Error for BusError {}

/// The memories: one buffer per RAM/ROM region, in map order.
pub(crate) struct Memories {
    map: MemoryMap,
    /// One buffer per region (empty for MMR and window regions), reached only through its raw
    /// base pointer so that cores may hold host pointers into it (`ram.rs`).
    data: Vec<RamBuf>,
    /// The RAM written behind the core's back: every non-empty `write_bytes` (a device's DMA,
    /// `Bus::write`, a functional model on the bus; not `Bus::write_checked`) as `[start, end)`,
    /// in order, a range that overlaps or touches the last one merged into it, since its one
    /// consumer last drained it (`docs/interfaces.md`, "RAM written behind the core's back").
    /// Part of the snapshot.
    ram_writes: Vec<(u32, u32)>,
    /// Who drains `ram_writes`: `false`, `SystemBus::invalidate_ram_writes` (ranges for
    /// `Cpu::invalidate`); `true`, `Bus::drain_ram_writes` (bytes for a core with `OwnRam`).
    own_ram: bool,
    /// The name of the windows `Bus::ram_windows` offers (`Bus::ram_epoch`): new whenever they
    /// may change (construction, `own_ram`). Not state: the snapshot leaves it out.
    epoch: u64,
    /// The region index of the last successful lookup (`index`): a cache, not state.
    hint: std::cell::Cell<usize>,
}

/// A value no bus has had for its windows before (`Bus::ram_epoch`): one counter for the
/// process, so two buses never share one, and below `1 << 63`, which a forwarding bus that
/// offers fewer windows may set for its own (`board::runner`).
fn new_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// `dst.copy_from_slice(src)`, with the core's widths (1, 2, 4 bytes) as fixed-size copies so
/// that a store is a store and not a `memmove` call.
#[inline]
fn put(dst: &mut [u8], src: &[u8]) {
    match src.len() {
        1 => dst[0] = src[0],
        2 => dst[..2].copy_from_slice(&src[..2]),
        4 => dst[..4].copy_from_slice(&src[..4]),
        _ => dst.copy_from_slice(src),
    }
}

impl Memories {
    fn new(map: MemoryMap) -> Memories {
        // Every RAM and ROM region at `arena + base` (`ram::GuestArena`), so the windows
        // the bus offers share one `host - guest` and the translator's page-flag map reaches
        // them at `arena + addr`; a region the arena refuses gets its own heap buffer.
        let arena = crate::ram::GuestArena::new();
        let data = map
            .regions()
            .iter()
            .map(|r| match r.kind {
                RegionKind::Ram | RegionKind::Rom => arena
                    .as_ref()
                    .and_then(|a| a.region(r.base, r.size))
                    .unwrap_or_else(|| RamBuf::zeroed(r.size as usize)),
                _ => RamBuf::zeroed(0),
            })
            .collect();
        Memories {
            map,
            data,
            ram_writes: Vec::new(),
            own_ram: false,
            epoch: new_epoch(),
            hint: std::cell::Cell::new(0),
        }
    }

    fn index(&self, addr: u32) -> Option<usize> {
        // The region of the last lookup first: a core's accesses stay in one region for long
        // runs. A cache only; the result is the binary search's.
        let regions = self.map.regions();
        let h = self.hint.get();
        if regions.get(h).is_some_and(|r| r.contains(addr)) {
            return Some(h);
        }
        let i = regions.partition_point(|r| r.base <= addr);
        let i = i.checked_sub(1)?;
        let hit = regions[i].contains(addr);
        if hit {
            self.hint.set(i);
        }
        hit.then_some(i)
    }

    /// A RAM or ROM read of `n` (at most 8) bytes, little-endian, in one region lookup: what
    /// `Bus::read` does for those regions (`region_kind`, then `read_bytes`). `None` for any
    /// other region or an access that leaves its region; the caller takes the full path.
    #[inline]
    fn read_plain(&self, addr: u32, n: usize) -> Option<u64> {
        let i = self.index(addr)?;
        let r = &self.map.regions()[i];
        if !matches!(r.kind, RegionKind::Ram | RegionKind::Rom)
            || u64::from(addr) + n as u64 > r.end()
        {
            return None;
        }
        let off = (addr - r.base) as usize;
        let src = &self.data[i].bytes()[off..off + n];
        // Fixed widths, so the copy is a load and not a `memmove` call.
        Some(match *src {
            [a] => u64::from(a),
            [a, b] => u64::from(u16::from_le_bytes([a, b])),
            [a, b, c, d] => u64::from(u32::from_le_bytes([a, b, c, d])),
            _ => {
                let mut buf = [0u8; 8];
                buf[..n].copy_from_slice(src);
                u64::from_le_bytes(buf)
            }
        })
    }

    /// The region holding `addr..addr+len` entirely, with its index.
    fn locate(&self, addr: u32, len: usize) -> Result<(usize, &Region), BusFault> {
        let i = self.index(addr).ok_or(BusFault::Unmapped { addr })?;
        let r = &self.map.regions()[i];
        if u64::from(addr) + len as u64 > r.end() {
            return Err(BusFault::Unmapped { addr });
        }
        Ok((i, r))
    }

    /// Whether `addr..addr+len` lies in one RAM region.
    pub(crate) fn is_ram(&self, addr: u32, len: usize) -> bool {
        self.locate(addr, len)
            .is_ok_and(|(_, r)| r.kind == RegionKind::Ram)
    }

    pub(crate) fn read_bytes(&self, addr: u32, buf: &mut [u8]) -> Result<(), BusFault> {
        let (i, r) = self.locate(addr, buf.len())?;
        if !matches!(r.kind, RegionKind::Ram | RegionKind::Rom) {
            return Err(BusFault::Unmapped { addr });
        }
        let off = (addr - r.base) as usize;
        buf.copy_from_slice(&self.data[i].bytes()[off..off + buf.len()]);
        Ok(())
    }

    pub(crate) fn write_bytes(&mut self, addr: u32, data: &[u8]) -> Result<(), BusFault> {
        let (i, r) = self.locate(addr, data.len())?;
        match r.kind {
            RegionKind::Ram => {}
            RegionKind::Rom => return Err(BusFault::ReadOnly { addr }),
            _ => return Err(BusFault::Unmapped { addr }),
        }
        let off = (addr - r.base) as usize;
        put(&mut self.data[i].bytes_mut()[off..off + data.len()], data);
        if !data.is_empty() {
            self.record(addr, addr.wrapping_add(data.len() as u32));
        }
        Ok(())
    }

    /// `data` stored at `addr` upward as `Bus::write`s of RAM in address order would store it,
    /// the first of `first` bytes (one when fewer are left), the rest touching it: one copy, and the record those writes
    /// leave (the first range merged or pushed as its own write's, every later one merges into
    /// the last, so one range for them all does the same). `false` when the run is not RAM in
    /// one region, or ends at the top of the address space (where a write's range wraps):
    /// nothing stored.
    pub(crate) fn write_run(&mut self, addr: u32, data: &[u8], first: usize) -> bool {
        let Ok((i, r)) = self.locate(addr, data.len()) else {
            return false;
        };
        if r.kind != RegionKind::Ram || u64::from(addr) + data.len() as u64 > u64::from(u32::MAX) {
            return false;
        }
        if data.is_empty() {
            return true;
        }
        let off = (addr - r.base) as usize;
        self.data[i].bytes_mut()[off..off + data.len()].copy_from_slice(data);
        let first = if first <= data.len() { first.max(1) } else { 1 } as u32;
        let end = addr + data.len() as u32;
        self.record(addr, addr + first);
        if addr + first < end {
            self.record(addr + first, end);
        }
        true
    }

    /// `buf` filled with elements of `elem` bytes, `step` bytes apart from `addr` on. `false` when
    /// one lies outside the first's RAM or ROM region: nothing read.
    pub(crate) fn read_row(&self, addr: u32, step: u32, elem: usize, buf: &mut [u8]) -> bool {
        let Ok((i, r)) = self.locate(addr, elem) else {
            return false;
        };
        let step = step as i32 as i64;
        let off = i64::from(addr - r.base);
        // the elements between the first and the last lie between them in memory too
        let last = off + step * (buf.len() / elem) as i64 - step;
        if !matches!(r.kind, RegionKind::Ram | RegionKind::Rom)
            || last < 0
            || last + elem as i64 > i64::from(r.size)
        {
            return false;
        }
        let mem = self.data[i].bytes();
        let mut at = off;
        if elem == 4 {
            // an audio word: a load and a store each, no `memmove` call
            for w in buf.as_chunks_mut::<4>().0 {
                w.copy_from_slice(&mem[at as usize..at as usize + 4]);
                at += step;
            }
        } else {
            for e in buf.chunks_exact_mut(elem) {
                e.copy_from_slice(&mem[at as usize..at as usize + elem]);
                at += step;
            }
        }
        true
    }

    /// Add `[start, end)` to the record, merged into the last range when the two overlap or
    /// touch (a copy loop, a stack of pushes): the consumers see the union either way, as
    /// ranges for `Cpu::invalidate` or as the bus's current bytes.
    fn record(&mut self, start: u32, end: u32) {
        if let Some(last) = self.ram_writes.last_mut() {
            if end >= start && start <= last.1 && end >= last.0 {
                last.0 = last.0.min(start);
                last.1 = last.1.max(end);
                return;
            }
        }
        self.ram_writes.push((start, end));
    }

    /// A RAM store the core made and checked against its own cached code (`Bus::write_checked`):
    /// written, not recorded.
    fn write_unrecorded(&mut self, addr: u32, data: &[u8]) -> Result<(), BusFault> {
        let (i, r) = self.locate(addr, data.len())?;
        if r.kind != RegionKind::Ram {
            return Err(BusFault::Unmapped { addr });
        }
        let off = (addr - r.base) as usize;
        put(&mut self.data[i].bytes_mut()[off..off + data.len()], data);
        Ok(())
    }

    /// The bus's copy of a RAM or ROM range, if it lies inside one region.
    fn slice(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let (i, r) = self.locate(addr, len).ok()?;
        if !matches!(r.kind, RegionKind::Ram | RegionKind::Rom) {
            return None;
        }
        let off = (addr - r.base) as usize;
        Some(&self.data[i].bytes()[off..off + len])
    }
}

/// The address ranges devices moved data in ([`SystemBus::record_dma`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct DmaRanges {
    /// `(start, end)`, in the order they came until [`DmaRanges::merge`] sorts them.
    ranges: Vec<(u32, u32)>,
    /// Sort and join at this many.
    limit: usize,
}

impl DmaRanges {
    pub(crate) fn note(&mut self, addr: u32, len: usize) {
        let end = addr.saturating_add(len as u32);
        if len == 0 {
            return;
        }
        if let Some(l) = self.ranges.last_mut() {
            if (l.0..=l.1).contains(&addr) {
                l.1 = l.1.max(end);
                return;
            }
        }
        if self.ranges.len() >= self.limit.max(4096) {
            self.merge();
            self.limit = 2 * self.ranges.len();
        }
        self.ranges.push((addr, end));
    }

    fn merge(&mut self) {
        self.ranges.sort_unstable();
        self.ranges.dedup_by(|b, a| {
            let joins = b.0 <= a.1;
            if joins {
                a.1 = a.1.max(b.1);
            }
            joins
        });
    }
}

/// State a device callback may touch, split from the device list so that a device can be
/// borrowed while its context is live.
pub(crate) struct Shared {
    /// Boxed so that lending it for a turn moves a pointer, not the timeline.
    pub(crate) timeline: Box<Timeline>,
    pub(crate) irq_lines: u16,
    pub(crate) irq_rose: u16,
    pub(crate) irq_dirty: bool,
    pub(crate) outbox: Vec<(DeviceId, DeviceId, u64)>,
    pub(crate) hook: Option<MmrHook>,
    /// `DeviceCtx::log_fmt`'s line buffer (kept for its capacity; not state).
    pub(crate) line_buf: String,
    /// Device effects and time reads so far: every `DeviceCtx` method that acts or reads the
    /// time bumps it ([`Shared::touch`]), the steady-loop record's evidence that a read may not
    /// repeat (W1, `steady.rs`). A counter, not state.
    pub(crate) touched: std::cell::Cell<u64>,
    /// Bytes devices read or wrote in DDR (DMA) since the core last took them
    /// ([`SystemBus::take_ddr_dma_bytes`]): what the core's timing model needs for DDR
    /// contention (`DMA-SYSTEM`). An observation, not state: not in a snapshot.
    pub(crate) ddr_dma_bytes: std::cell::Cell<u64>,
    /// The memory devices read or wrote, when asked for ([`SystemBus::record_dma`]). An
    /// observation, not state.
    pub(crate) dma_ranges: std::cell::RefCell<Option<Box<DmaRanges>>>,
    /// DDR traffic of paced DMA streams, `(start ns, end ns, bytes)`
    /// ([`DeviceCtx::ddr_stream`](crate::DeviceCtx::ddr_stream)): the core's timing model takes
    /// their rate while they run ([`SystemBus::ddr_stream_rate`]). In a snapshot while any
    /// runs ([`DDR_STREAMS`]); a restore and a reset clear them.
    pub(crate) ddr_streams: std::cell::RefCell<Vec<(u64, u64, u64)>>,
    pub(crate) mem: Memories,
    /// The data cache model (`dcache.rs`), when configured ([`SystemBus::set_dcache`]).
    pub(crate) dcache: Option<Box<std::cell::RefCell<crate::dcache::DcacheModel>>>,
    /// The channel the device acting now names for its DMA ([`DeviceCtx::set_dma_channel`]):
    /// the checker's attribution, not state.
    pub(crate) dma_channel: std::cell::Cell<u32>,
    backing: Backing,
    read_or: BTreeMap<u32, u64>,
    read_and: BTreeMap<u32, u64>,
    /// The addresses in either: bit `(addr >> 2) % 256` set for each ([`Shared::masked`]).
    masked: [u64; 4],
    /// The running core's turn while a [`crate::Machine`] runs it (`begin_turn`), else `None`.
    /// Transient: set and cleared around one `Cpu::run`, never in a snapshot.
    turn: Option<Turn>,
}

/// A core's turn on this bus: the global time the machine started its `Cpu::run`
/// at, its clock, and the cycles it has reported through [`Bus::elapse`] since.
#[derive(Clone, Copy, Debug)]
struct Turn {
    start_ns: u64,
    hz: u64,
    /// The core's clock when the turn began, and the cycles it reported since.
    base: u64,
    cycles: u64,
}

impl Shared {
    /// A device acted through its context or read the time (W1, `steady.rs`).
    #[inline]
    pub(crate) fn touch(&self) {
        self.touched.set(self.touched.get().wrapping_add(1));
    }

    /// The time a device sees: inside a turn the running core's clock (its cycles at the turn's
    /// start plus its progress, rounded down to whole ns), never before the quantum's start; the
    /// timeline's time otherwise (an event, a reset).
    pub(crate) fn now(&self) -> u64 {
        match self.turn {
            Some(t) => crate::clock::cycles_to_ns_floor(t.base.saturating_add(t.cycles), t.hz)
                .max(t.start_ns),
            None => self.timeline.now(),
        }
    }

    #[inline]
    pub(crate) fn backing_read(&self, addr: u32, width: Width) -> u64 {
        let v = match width {
            Width::B4 => u64::from(self.backing.read_u32(addr)),
            _ => self.backing.read_le(addr, usize::from(width.bytes())),
        };
        let (word, bit) = Self::mask_bit(addr);
        if self.masked[word] & bit == 0 {
            return v & width.mask();
        }
        self.backing_masked(addr, width, v)
    }

    #[cold]
    #[inline(never)]
    fn backing_masked(&self, addr: u32, width: Width, v: u64) -> u64 {
        let and = self.read_and.get(&addr).copied().unwrap_or(u64::MAX);
        let or = self.read_or.get(&addr).copied().unwrap_or(0);
        ((v & and) | or) & width.mask()
    }

    #[inline]
    fn mask_bit(addr: u32) -> (usize, u64) {
        let k = (addr >> 2) & 0xff;
        ((k >> 6) as usize, 1 << (k & 63))
    }

    /// Work `masked` out again.
    fn note_masks(&mut self) {
        self.masked = [0; 4];
        for &a in self.read_or.keys().chain(self.read_and.keys()) {
            let (word, bit) = Self::mask_bit(a);
            self.masked[word] |= bit;
        }
    }

    #[inline]
    pub(crate) fn backing_write(&mut self, addr: u32, width: Width, value: u64) {
        match width {
            Width::B4 => self.backing.write_u32(addr, value as u32),
            _ => self
                .backing
                .write_le(addr, usize::from(width.bytes()), value),
        }
    }
}

/// The registers [`SystemBus::reg_info`] keeps, direct-mapped by word address.
const REG_INFOS: usize = 256;

/// What the bus's configuration says of the word at `word` ([`SystemBus::reg_info`]).
#[derive(Clone, Copy)]
struct RegInfo {
    /// The word's address with bit 0 set (an entry not filled: 0).
    word: u32,
    claim: Option<DeviceId>,
    measured: MeasuredRead,
    /// The block whose address error status this is.
    status: Option<&'static AddrError>,
    /// The bits a write keeps ([`WriteMasks::kept`]).
    kept: Option<u32>,
}

impl RegInfo {
    const EMPTY: RegInfo = RegInfo {
        word: 0,
        claim: None,
        measured: MeasuredRead::Plain,
        status: None,
        kept: None,
    };
}

/// The bus of one core.
pub struct SystemBus {
    core: CoreId,
    devices: Vec<Box<dyn Device>>,
    names: Vec<String>,
    /// Sorted by start: (start, end, device).
    claims: Vec<(u32, u64, DeviceId)>,
    policy: UnmappedMmr,
    /// The MMR reads the silicon answers other than with storage, as measured: faults and
    /// read-only constants ([`SystemBus::set_measured_reads`]); `None`: none. Configuration,
    /// not state.
    measured: Option<&'static MeasuredReads>,
    /// The address error status a refused read leaves ([`SystemBus::set_addr_errors`]);
    /// `None`: nothing. Configuration, not state: the latched bits are in the backing store.
    addr_errors: Option<&'static AddrErrors>,
    /// The bits a backing-store write keeps of the registers listed
    /// ([`SystemBus::set_write_masks`]); `None`: all. Configuration, not state.
    write_masks: Option<&'static WriteMasks>,
    /// What the claims and the tables above say of a register, by its address: a cache of them,
    /// emptied when one changes ([`SystemBus::reg_info`]).
    regs: Box<[RegInfo; REG_INFOS]>,
    shared: Shared,
    /// The backing-store audit ([`SystemBus::set_backing_audit`]): address -> (reads,
    /// writes) that took the backing path; `None` when off.
    audit: Option<BTreeMap<u32, (u64, u64)>>,
    /// The end of the running core's planned run when it should yield to an earlier event
    /// ([`Bus::yield_requested`], [`crate::Machine::set_solo_ns`]); `None`: never.
    yield_before: Option<u64>,
    /// A flag that, once raised during the turn, asks the running core to yield
    /// ([`crate::Machine::set_edge_signal`]); `None`: none armed.
    yield_edge: Option<std::rc::Rc<std::cell::Cell<bool>>>,
    /// Whether `yield_edge` is asked now ([`SystemBus::arm_yield_edge`]).
    yield_edge_armed: bool,
    /// [`SystemBus::drain_outbox`]'s queue, kept for its capacity; empty between calls.
    queue: std::collections::VecDeque<(DeviceId, DeviceId, u64)>,
    /// The steady-loop record ([`Bus::steady_begin`], W1, `steady.rs`): `Some` from
    /// `steady_begin` to the next one (its reads serve `steady_replay` after `steady_end`).
    /// Not state.
    steady: Option<Box<steady::Steady>>,
    /// `EMU_XY_WAITLOOPS_VERIFY` (`steady.rs`). Not state.
    steady_verify: bool,
    /// The run of several turns in progress ([`SystemBus::begin_turns`]). Not state.
    turns: Option<TurnsWatch>,
    /// Whether a device has had a callback since [`Bus::turns_over`] last looked.
    acted: bool,
    /// The core runs ahead of the machine's time ([`SystemBus::set_ahead`]).
    ahead: Option<Ahead>,
    /// The MMR writes so far ([`SystemBus::mmr_writes`]).
    mmr_writes: u64,
    /// What the board acts on between turns, as a number that changes with it
    /// ([`crate::Machine::set_turn_mark`]).
    turn_mark: Option<TurnMark>,
}

/// A run ahead in progress ([`SystemBus::set_ahead`]).
#[derive(Clone, Copy, Debug)]
struct Ahead {
    /// It knows its turns: it may make a steady read.
    known: bool,
    /// The next access may reach a device ([`Bus::reads_ahead`]).
    read: bool,
    /// The last read was refused only because it does not.
    refused: bool,
}

/// The type of [`crate::Machine::set_turn_mark`]'s function.
pub type TurnMark = std::rc::Rc<dyn Fn() -> u64>;

/// What a run of several turns compares after its accesses: the timeline's next sequence number,
/// the paced DMA streams, and the board's mark as they were at its start, and
/// whether one of them (or anything else `turns_over` looks for) has changed.
#[derive(Clone, Copy, Debug)]
struct TurnsWatch {
    seq: u64,
    streams: usize,
    mark: u64,
    over: bool,
}

/// Upper bound on notifications delivered per drain, against a device pair that ping-pong
/// forever (a modelling bug, reported as a panic rather than a hang).
const NOTIFY_LIMIT: usize = 1_000_000;

/// In a snapshot's policy byte: paced DMA streams (`Shared::ddr_streams`) follow at its end. A
/// snapshot with none running has the bytes it had before streams were kept.
const DDR_STREAMS: u8 = 0x80;

impl SystemBus {
    /// An empty bus for `core` over `map`, with no devices and the `Backing` policy.
    pub fn new(core: CoreId, map: MemoryMap) -> SystemBus {
        SystemBus {
            core,
            devices: Vec::new(),
            names: Vec::new(),
            claims: Vec::new(),
            policy: UnmappedMmr::default(),
            measured: None,
            addr_errors: None,
            write_masks: None,
            regs: Box::new([RegInfo::EMPTY; REG_INFOS]),
            audit: None,
            yield_before: None,
            yield_edge: None,
            yield_edge_armed: false,
            queue: std::collections::VecDeque::new(),
            steady: None,
            steady_verify: steady::verify_from_env(),
            turns: None,
            acted: false,
            ahead: None,
            mmr_writes: 0,
            turn_mark: None,
            shared: Shared {
                timeline: Box::default(),
                irq_lines: 0,
                irq_rose: 0,
                irq_dirty: false,
                outbox: Vec::new(),
                hook: None,
                line_buf: String::new(),
                touched: std::cell::Cell::new(0),
                ddr_dma_bytes: std::cell::Cell::new(0),
                dma_ranges: std::cell::RefCell::new(None),
                ddr_streams: std::cell::RefCell::new(Vec::new()),
                mem: Memories::new(map),
                dcache: None,
                dma_channel: std::cell::Cell::new(u32::MAX),
                backing: Backing::new(),
                read_or: BTreeMap::new(),
                read_and: BTreeMap::new(),
                masked: [0; 4],
                turn: None,
            },
        }
    }

    /// This bus's core.
    pub fn core(&self) -> CoreId {
        self.core
    }

    /// The memory map.
    pub fn map(&self) -> &MemoryMap {
        &self.shared.mem.map
    }

    /// Register a device; its claims are checked against the map and the other devices. The
    /// id is the registration index. The device is not reset here (see `reset_devices`).
    pub fn add_device(&mut self, dev: Box<dyn Device>) -> Result<DeviceId, BusError> {
        if self.devices.len() >= usize::from(u16::MAX) {
            return Err(BusError::TooManyDevices);
        }
        let id = DeviceId(self.devices.len() as u16);
        let name = dev.name().to_string();
        let mut new = Vec::new();
        for range in dev.claims() {
            let region = self.map().find(range.start);
            let ok = match region {
                Some(r)
                    if matches!(
                        r.kind,
                        RegionKind::SystemMmr | RegionKind::CoreMmr | RegionKind::Window
                    ) =>
                {
                    range.len > 0 && range.end() <= r.end()
                }
                _ => false,
            };
            if !ok {
                return Err(BusError::ClaimOutsideMmr {
                    device: name,
                    range,
                });
            }
            for &(s, e, other) in self.claims.iter().chain(new.iter()) {
                if u64::from(range.start) < e && range.end() > u64::from(s) {
                    let other = if other == id {
                        name.clone()
                    } else {
                        self.names[other.0 as usize].clone()
                    };
                    return Err(BusError::ClaimOverlap {
                        device: name,
                        other,
                        range,
                    });
                }
            }
            new.push((range.start, range.end(), id));
        }
        self.claims.extend(new);
        self.claims.sort_by_key(|c| c.0);
        self.forget_regs();
        self.devices.push(dev);
        self.names.push(name);
        Ok(id)
    }

    /// Start (`true`, from empty) or stop recording which MMR accesses take the backing path:
    /// an address no device claims, or one whose device answers `MmrRead::Backing` /
    /// `MmrWrite::Backing`. An observation for audits (the OS board's MMR audit); not part of the
    /// snapshot.
    pub fn set_backing_audit(&mut self, on: bool) {
        self.audit = on.then(BTreeMap::new);
    }

    /// The backing-store audit: address -> (reads, writes) served by the backing store since
    /// [`SystemBus::set_backing_audit`]; empty when off.
    pub fn backing_audit(&self) -> Vec<(u32, u64, u64)> {
        self.audit
            .iter()
            .flatten()
            .map(|(&a, &(r, w))| (a, r, w))
            .collect()
    }

    /// The device claiming `addr`, if any.
    pub fn claimant(&self, addr: u32) -> Option<DeviceId> {
        self.claim_for(addr)
    }

    fn audit(&mut self, addr: u32, write: bool) {
        if let Some(a) = self.audit.as_mut() {
            let e = a.entry(addr).or_insert((0, 0));
            if write {
                e.1 += 1;
            } else {
                e.0 += 1;
            }
        }
    }

    /// A device by id.
    pub fn device(&self, id: DeviceId) -> &dyn Device {
        &*self.devices[id.0 as usize]
    }

    /// A device by id, mutably. For tests and the board's wiring; not for devices.
    pub fn device_mut(&mut self, id: DeviceId) -> &mut dyn Device {
        &mut *self.devices[id.0 as usize]
    }

    /// Number of devices.
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    /// Install (or remove) the MMR trace hook.
    pub fn set_mmr_hook(&mut self, hook: Option<MmrHook>) {
        self.shared.hook = hook;
    }

    /// Set the unmapped-MMR policy.
    pub fn set_unmapped_mmr(&mut self, policy: UnmappedMmr) {
        self.policy = policy;
    }

    /// The unmapped-MMR policy.
    pub fn unmapped_mmr(&self) -> UnmappedMmr {
        self.policy
    }

    /// Answer a read of an address the table says faults with [`BusFault::ReadRefused`], and
    /// one of a constant with the constant, before any device or the unmapped-MMR policy sees
    /// it (`docs/devices/measured.md`); `None`: no such reads. Writes are not affected.
    pub fn set_measured_reads(&mut self, table: Option<&'static MeasuredReads>) {
        self.measured = table;
        self.forget_regs();
    }

    /// What a refused read leaves in the block it was refused in (`docs/devices/measured.md`,
    /// [`AddrErrors`]): a core read the bus refuses ([`BusFault::ReadRefused`]) in a listed block
    /// sets the block's address error bit, and its ERRADDR register when it has one. The kept
    /// bits are write-one-to-clear, are never set by a write and show in reads of the status
    /// register whoever serves the rest of it. They live in the backing store at the status
    /// register, so snapshots keep them. `None`: nothing is left.
    pub fn set_addr_errors(&mut self, table: Option<&'static AddrErrors>) {
        self.addr_errors = table;
        self.forget_regs();
    }

    /// Store only the bits the table keeps of a write to a listed register that falls to the
    /// backing store (no device model, or a model that leaves the register to storage), the
    /// rest read 0 (`docs/devices/measured.md`, [`WriteMasks`]); `None`: every bit is stored.
    /// Reads and the MMR trace see what was written as before.
    pub fn set_write_masks(&mut self, table: Option<&'static WriteMasks>) {
        self.write_masks = table;
        self.forget_regs();
    }

    /// The table [`SystemBus::set_measured_reads`] gave, if any.
    pub fn measured_reads(&self) -> Option<&'static MeasuredReads> {
        self.measured
    }

    /// Preset an MMR's backing value (the reference's `mmr_init`).
    pub fn mmr_init(&mut self, addr: u32, value: u32) {
        self.shared.backing_write(addr, Width::B4, u64::from(value));
    }

    /// Bits a read of the backing store at `addr` always returns set (the reference's `read_or`,
    /// e.g. a clock-generator lock bit).
    pub fn read_or(&mut self, addr: u32, mask: u64) {
        self.shared.read_or.insert(addr, mask);
        self.shared.note_masks();
    }

    /// Bits a read of the backing store at `addr` always returns clear (the reference's
    /// `read_and`).
    pub fn read_and(&mut self, addr: u32, mask: u64) {
        self.shared.read_and.insert(addr, mask);
        self.shared.note_masks();
    }

    /// The backing store's value at `addr` (what an unmodelled read returns).
    pub fn backing(&self, addr: u32, width: Width) -> u64 {
        self.shared.backing_read(addr, width)
    }

    /// Load bytes into RAM or ROM (an image). The only way to write ROM.
    pub fn load(&mut self, addr: u32, data: &[u8]) -> Result<(), BusError> {
        let err = BusError::LoadOutsideMemory {
            addr,
            len: data.len(),
        };
        let (i, r) = self
            .shared
            .mem
            .locate(addr, data.len())
            .map_err(|_| err.clone())?;
        if !matches!(r.kind, RegionKind::Ram | RegionKind::Rom) {
            return Err(err);
        }
        let off = (addr - r.base) as usize;
        self.shared.mem.data[i].bytes_mut()[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Zero the RAM in `[addr, addr + len)` (whole RAM regions' parts only; anything else in the
    /// range is skipped). Only chunks holding a nonzero byte are written, so untouched memory
    /// stays untouched. For a board's reset (`docs/board.md`, "Resets"); not recorded as
    /// written behind the core's back (the board resets the core).
    pub fn zero_ram(&mut self, addr: u32, len: u32) {
        const CHUNK: usize = 4096;
        let end = u64::from(addr) + u64::from(len);
        for (i, r) in self.map().regions().to_vec().into_iter().enumerate() {
            if r.kind != RegionKind::Ram {
                continue;
            }
            let lo = u64::from(addr).max(u64::from(r.base));
            let hi = end.min(u64::from(r.base) + u64::from(r.size));
            if lo >= hi {
                continue;
            }
            let (lo, hi) = (
                (lo - u64::from(r.base)) as usize,
                (hi - u64::from(r.base)) as usize,
            );
            for c in self.shared.mem.data[i].bytes_mut()[lo..hi].chunks_mut(CHUNK) {
                if c.iter().any(|&b| b != 0) {
                    c.fill(0);
                }
            }
        }
    }

    /// Fill every RAM region with the 32-bit word `pattern`, little-endian, repeated from each
    /// region's base: the power-on contents of a board whose RAM does not come up zero
    /// (`[strict] ram_fill`, `docs/board.md` "Strict behaviours"). Not recorded as written behind
    /// the core's back, as [`SystemBus::zero_ram`].
    pub fn fill_ram(&mut self, pattern: u32) {
        let word = pattern.to_le_bytes();
        for (i, r) in self.map().regions().to_vec().into_iter().enumerate() {
            if r.kind != RegionKind::Ram {
                continue;
            }
            let bytes = self.shared.mem.data[i].bytes_mut();
            let (words, tail) = bytes.as_chunks_mut::<4>();
            words.fill(word);
            let n = tail.len();
            tail.copy_from_slice(&word[..n]);
        }
    }

    /// Who consumes the record of RAM written behind the core's back (`docs/interfaces.md`,
    /// "RAM written behind the core's back"). `true` for a core that keeps RAM of its own
    /// (`cpu_api::OwnRam`): [`Bus::drain_ram_writes`] hands it the written bytes from this
    /// bus's copy and [`SystemBus::invalidate_ram_writes`] hands over nothing. `false`, the
    /// default, for a core that executes from this bus's buffers: the reverse. Configuration,
    /// set once when the bus is built; switching discards what was recorded.
    pub fn set_ram_write_log(&mut self, on: bool) {
        self.shared.mem.own_ram = on;
        self.shared.mem.ram_writes.clear();
        // The windows come and go with `own_ram` (`ram_windows`).
        self.shared.mem.epoch = new_epoch();
    }

    /// A store the core made to its own RAM, mirrored here so that devices reading RAM (DMA
    /// descriptors, transmit buffers) see it; not recorded by the write log (the core has it).
    /// For the board of a core with [`cpu_api::OwnRam`]; `width` is 1, 2, 4 or 8 bytes,
    /// `value` little-endian.
    pub fn mirror_store(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        let bytes = value.to_le_bytes();
        let n = usize::from(width.bytes());
        let (i, r) = self.shared.mem.locate(addr, n)?;
        if r.kind != RegionKind::Ram {
            return Err(BusFault::Unmapped { addr });
        }
        let off = (addr - r.base) as usize;
        self.shared.mem.data[i].bytes_mut()[off..off + n].copy_from_slice(&bytes[..n]);
        Ok(())
    }

    /// Bytes of RAM or ROM, for tests and dumps.
    pub fn memory(&self, addr: u32, len: usize) -> Option<&[u8]> {
        self.shared.mem.slice(addr, len)
    }

    /// The DDR bytes devices moved since the last call (see `Shared::ddr_dma_bytes`).
    pub fn take_ddr_dma_bytes(&mut self) -> u64 {
        self.shared.ddr_dma_bytes.replace(0)
    }

    /// Start (from nothing) or stop noting the memory devices read and write by DMA.
    pub fn record_dma(&mut self, on: bool) {
        *self.shared.dma_ranges.borrow_mut() = on.then(Box::default);
    }

    /// The address ranges `(start, end)` devices moved data in since [`SystemBus::record_dma`],
    /// sorted and joined where they touch.
    pub fn dma_ranges(&self) -> Vec<(u32, u32)> {
        match self.shared.dma_ranges.borrow_mut().as_deref_mut() {
            None => Vec::new(),
            Some(d) => {
                d.merge();
                d.ranges.clone()
            }
        }
    }

    /// The DDR traffic of the paced DMA streams running at `now_ns`, bytes a microsecond
    /// (`Shared::ddr_streams`); streams that have ended are dropped.
    pub fn ddr_stream_rate(&mut self, now_ns: u64) -> u64 {
        let mut s = self.shared.ddr_streams.borrow_mut();
        s.retain(|&(_, end, _)| end > now_ns);
        s.iter()
            .filter(|&&(start, _, _)| start <= now_ns)
            .map(|&(start, end, bytes)| bytes * 1000 / (end - start).max(1))
            .sum()
    }

    /// Installs the data cache model and checker (`dcache.rs`), or with a configuration that
    /// turns nothing on, removes it. A bus without it behaves and costs as before.
    pub fn set_dcache(&mut self, cfg: crate::dcache::DcacheConfig) {
        self.shared.dcache = cfg.on().then(|| {
            Box::new(std::cell::RefCell::new(crate::dcache::DcacheModel::new(
                cfg,
            )))
        });
    }

    /// A DMA write by device `dev` as `DeviceCtx::ram_write` makes it (tests of the model).
    #[cfg(test)]
    pub(crate) fn test_dma_write(&mut self, dev: u16, addr: u32, data: &[u8]) {
        self.with_device(DeviceId(dev), |_, ctx| ctx.ram_write(addr, data).unwrap());
    }

    /// A DMA read by device `dev` as `DeviceCtx::ram_read` makes it (tests of the model).
    #[cfg(test)]
    pub(crate) fn test_dma_read(&mut self, dev: u16, addr: u32, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        self.with_device(DeviceId(dev), |_, ctx| ctx.ram_read(addr, &mut b).unwrap());
        b
    }

    /// The data cache model, when installed.
    pub fn dcache_model(&self) -> Option<std::cell::Ref<'_, crate::dcache::DcacheModel>> {
        self.shared.dcache.as_deref().map(|d| d.borrow())
    }

    /// The class of the first real corruption, when the checker stopped at one
    /// (`DcacheConfig::stop`).
    pub fn dcache_stopped(&self) -> Option<crate::dcache::Class> {
        let dc = self.shared.dcache.as_deref()?.borrow();
        dc.stop().map(|f| f.class)
    }

    /// The data cache model's state, for a checkpoint that keeps the RAM itself
    /// ([`SystemBus::snapshot_with`] without RAM leaves it out, being for a reset, which drops the
    /// lines). Nothing without the model.
    pub fn write_dcache(&self, w: &mut dyn Write) -> std::io::Result<()> {
        match self.shared.dcache.as_deref() {
            Some(dc) => dc.borrow().write_to(w),
            None => Ok(()),
        }
    }

    /// The inverse of [`SystemBus::write_dcache`], once the RAM is back. The lines the model held
    /// must have been dropped ([`SystemBus::drop_dcache`]) before the RAM was written.
    pub fn read_dcache(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        match self.shared.dcache.as_deref() {
            Some(dc) => dc.borrow_mut().read_from(r),
            None => Ok(()),
        }
    }

    /// Drop the data cache model's lines as a reset does, leaving memory's bytes in the RAM.
    pub fn drop_dcache(&mut self) {
        if let Some(dc) = self.shared.dcache.as_deref() {
            dc.borrow_mut().reset(&mut self.shared.mem);
        }
    }

    /// The name of a device by id (as registered).
    pub fn device_name(&self, id: u16) -> Option<&str> {
        self.names.get(usize::from(id)).map(String::as_str)
    }

    /// Reset every device, in registration order.
    pub fn reset_devices(&mut self) {
        self.shared.ddr_streams.borrow_mut().clear();
        for i in 0..self.devices.len() {
            self.with_device(DeviceId(i as u16), |d, ctx| d.reset(ctx));
        }
    }

    /// Reset one device (its `Device::reset`), then deliver its notifications.
    pub fn reset_device(&mut self, id: DeviceId) {
        self.with_device(id, |d, ctx| d.reset(ctx));
    }

    /// Deliver a due event to a device, then its notifications.
    pub fn fire(&mut self, device: DeviceId, token: u64) {
        self.with_device(device, |d, ctx| d.event(ctx, token));
    }

    /// The interrupt lines as devices drive them.
    pub fn irq_lines(&self) -> u16 {
        self.shared.irq_lines
    }

    /// Drain the record of RAM written behind the core's back into `cpu.invalidate(start,
    /// end)`, in order, unless the core takes it as bytes ([`SystemBus::set_ram_write_log`]).
    /// The machine calls it after each quantum's events; a board driving a bus by itself does
    /// the same (`docs/interfaces.md`, "RAM written behind the core's back").
    pub fn invalidate_ram_writes(&mut self, cpu: &mut dyn Cpu) {
        if self.shared.mem.own_ram {
            return;
        }
        // `drain`, not `take`: the record keeps its capacity, so the next quantum's first
        // write does not allocate.
        for (start, end) in self.shared.mem.ram_writes.drain(..) {
            cpu.invalidate(start, end);
        }
    }

    /// Ask the running core to yield when an event falls due before `end` (`None`: never);
    /// see [`Bus::yield_requested`]. Set by [`crate::Machine`] around a solo run.
    pub fn set_yield_before(&mut self, end: Option<u64>) {
        self.yield_before = end;
    }

    /// Ask the running core to yield once `flag` is raised (`None`: never); see
    /// [`Bus::yield_requested`]. Set by [`crate::Machine`] around a turn that may end early.
    pub fn set_yield_edge(&mut self, flag: Option<std::rc::Rc<std::cell::Cell<bool>>>) {
        self.yield_edge_armed = flag.is_some();
        self.yield_edge = flag;
    }

    /// Ask (`true`) or stop asking for the yield on the flag [`SystemBus::set_yield_edge`] gave,
    /// keeping the flag: the machine gives it once and arms it for the turns that may end early,
    /// with no reference counting per turn.
    #[inline]
    pub fn arm_yield_edge(&mut self, on: bool) {
        self.yield_edge_armed = on && self.yield_edge.is_some();
    }

    /// The function [`crate::Machine::set_turn_mark`] gave.
    pub(crate) fn set_turn_mark(&mut self, mark: Option<TurnMark>) {
        self.turn_mark = mark;
    }

    /// The machine starts a run of several turns on this bus's core, the timeline lent and the
    /// turn begun ([`SystemBus::begin_turn`]): until [`SystemBus::end_turns`],
    /// [`Bus::turns_over`] says whether an access since has done what is acted on between turns.
    pub(crate) fn begin_turns(&mut self) {
        let t = &self.shared.timeline;
        self.turns = Some(TurnsWatch {
            seq: t.next_seq(),
            streams: self.shared.ddr_streams.borrow().len(),
            mark: self.turn_mark.as_ref().map_or(0, |f| f()),
            over: false,
        });
        self.acted = false;
    }

    /// A number that changes with every MMR write of the core. Not state.
    pub fn mmr_writes(&self) -> u64 {
        self.mmr_writes
    }

    /// While the core runs ahead no access may reach a device but by leave of
    /// [`Bus::reads_ahead`]: the time is not its turn's. `Some`: it runs ahead from now on, and
    /// knows its turns or not (then it makes no read). `None`: it has stopped; whether at a read it
    /// could have made had it known them.
    pub(crate) fn set_ahead(&mut self, on: Option<bool>) -> bool {
        let new = on.map(|known| Ahead {
            known,
            read: false,
            refused: false,
        });
        std::mem::replace(&mut self.ahead, new).is_some_and(|a| a.refused)
    }

    /// The run of several turns has ended.
    pub(crate) fn end_turns(&mut self) {
        self.turns = None;
    }

    /// The first time after `now_ns` at which [`SystemBus::ddr_stream_rate`] changes, if any.
    pub(crate) fn ddr_stream_edge(&self, now_ns: u64) -> Option<u64> {
        let s = self.shared.ddr_streams.borrow();
        s.iter()
            .flat_map(|&(start, end, _)| [start, end])
            .filter(|&t| t > now_ns)
            .min()
    }

    /// Whether devices have moved DDR bytes since [`SystemBus::take_ddr_dma_bytes`].
    pub(crate) fn ddr_dma_pending(&self) -> bool {
        self.shared.ddr_dma_bytes.get() != 0
    }

    /// Whether the lines changed (or pulsed) since the core last polled them.
    pub fn irq_dirty(&self) -> bool {
        self.shared.irq_dirty
    }

    /// The timeline this bus holds. While a `Machine` runs this bus's core, the machine's
    /// timeline is lent here (`swap_timeline`); standalone, this is the only
    /// timeline.
    pub fn timeline(&self) -> &Timeline {
        &self.shared.timeline
    }

    /// Mutable access to the timeline held here.
    pub fn timeline_mut(&mut self) -> &mut Timeline {
        &mut self.shared.timeline
    }

    /// Take the timeline out, leaving an empty one.
    pub fn take_timeline(&mut self) -> Timeline {
        std::mem::take(&mut *self.shared.timeline)
    }

    /// Put a timeline in, returning the one that was here.
    pub fn put_timeline(&mut self, t: Timeline) -> Timeline {
        std::mem::replace(&mut *self.shared.timeline, t)
    }

    /// Exchange the timeline held here with `t`: the machine lends its timeline for a turn and
    /// takes it back with two swaps, so no empty timeline is built or dropped per turn.
    #[inline]
    pub fn swap_timeline(&mut self, t: &mut Box<Timeline>) {
        std::mem::swap(&mut self.shared.timeline, t);
    }

    /// The machine starts this bus's core on a `Cpu::run` in the quantum that starts at
    /// `start_ns`, the core's clock at `hz` standing at `cycles`: until [`SystemBus::end_turn`],
    /// devices see the time of `cycles` plus the cycles the core reports through
    /// [`Bus::elapse`], and never before `start_ns` (`DeviceCtx::now_ns`). A core whose last
    /// instruction ran past the previous quantum starts ahead of `start_ns`.
    pub fn begin_turn(&mut self, start_ns: u64, hz: u64, cycles: u64) {
        assert!(hz > 0, "the clock must be positive");
        self.shared.turn = Some(Turn {
            start_ns,
            hz,
            base: cycles,
            cycles: 0,
        });
    }

    /// The core's run returned: devices see the timeline's time again.
    pub fn end_turn(&mut self) {
        self.shared.turn = None;
    }

    /// The time a device on this bus sees now ([`SystemBus::begin_turn`]).
    pub fn device_now_ns(&self) -> u64 {
        self.shared.now()
    }

    fn with_device<R>(
        &mut self,
        id: DeviceId,
        f: impl FnOnce(&mut dyn Device, &mut DeviceCtx<'_>) -> R,
    ) -> R {
        if let Some(a) = self.ahead.as_mut() {
            assert!(
                std::mem::take(&mut a.read),
                "a core that runs ahead reached a device"
            );
        }
        self.acted = true;
        let r = {
            let d = &mut *self.devices[id.0 as usize];
            self.shared.dma_channel.set(u32::MAX);
            let mut ctx = DeviceCtx {
                core: self.core,
                dev: id,
                shared: &mut self.shared,
            };
            f(d, &mut ctx)
        };
        self.drain_outbox();
        r
    }

    /// Delivers the notifications a callback posted, depth first: what a notification's
    /// handler posts is delivered right after it, before the notifications posted beside it
    /// (the order of nested calls, which is how the reference's model, the oracle for the device
    /// layer, sequences its effects: a DMA completion raises its source, then runs the bridge's
    /// handler and everything that follows from it, then the SPI status interrupt).
    fn drain_outbox(&mut self) {
        if self.shared.outbox.is_empty() {
            return;
        }
        let mut delivered = 0usize;
        // The queue and the outbox keep their capacity from call to call; the
        // queue is empty between calls.
        let mut queue = std::mem::take(&mut self.queue);
        queue.extend(self.shared.outbox.drain(..));
        while let Some((from, to, token)) = queue.pop_front() {
            delivered += 1;
            assert!(
                delivered <= NOTIFY_LIMIT,
                "{}: notification storm between {} and {}",
                self.core,
                self.names[from.0 as usize],
                self.names[to.0 as usize]
            );
            let d = &mut *self.devices[to.0 as usize];
            self.shared.dma_channel.set(u32::MAX);
            let mut ctx = DeviceCtx {
                core: self.core,
                dev: to,
                shared: &mut self.shared,
            };
            d.notify(&mut ctx, from, token);
            while let Some(item) = self.shared.outbox.pop() {
                queue.push_front(item);
            }
        }
        self.queue = queue;
    }

    fn claim_for(&self, addr: u32) -> Option<DeviceId> {
        let i = self.claims.partition_point(|c| c.0 <= addr);
        let &(s, e, id) = self.claims.get(i.checked_sub(1)?)?;
        (addr >= s && u64::from(addr) < e).then_some(id)
    }

    /// The claim and the tables' entries for the register at `addr`. The tables go by words, and a
    /// claim's bounds are taken as whole words too: a word two claims share is looked up each time.
    #[inline]
    fn reg_info(&mut self, addr: u32) -> RegInfo {
        let word = addr & !3;
        let r = self.regs[Self::reg_slot(addr)];
        if r.word == word | 1 {
            return r;
        }
        self.reg_info_miss(addr)
    }

    #[inline]
    fn reg_slot(addr: u32) -> usize {
        (addr >> 2) as usize % REG_INFOS
    }

    #[cold]
    #[inline(never)]
    fn reg_info_miss(&mut self, addr: u32) -> RegInfo {
        let word = addr & !3;
        let r = RegInfo {
            word: word | 1,
            claim: self.claim_for(addr),
            measured: self.measured.map_or(MeasuredRead::Plain, |m| m.check(addr)),
            status: self.addr_errors.and_then(|t| t.status(addr)),
            kept: self.write_masks.and_then(|t| t.kept(addr)),
        };
        if (0..4).all(|k| self.claim_for(word | k) == r.claim) {
            self.regs[(addr >> 2) as usize % REG_INFOS] = r;
        }
        r
    }

    fn forget_regs(&mut self) {
        self.regs.fill(RegInfo::EMPTY);
    }

    fn emit(&mut self, ev: MmrEvent<'_>) {
        if let Some(h) = self.shared.hook.as_mut() {
            h(&ev);
        }
    }

    fn mmr_read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if self.steady.as_ref().is_some_and(|s| s.open) {
            return self.mmr_read_steady(addr, width);
        }
        let value = self
            .mmr_read_quiet(addr, width)
            .inspect_err(|f| self.refused(f))?;
        self.emit(MmrEvent::Read { addr, width, value });
        Ok(value)
    }

    /// A core read the bus refused: the address error the block keeps
    /// ([`SystemBus::set_addr_errors`]).
    #[cold]
    pub(super) fn refused(&mut self, fault: &BusFault) {
        let (BusFault::ReadRefused { addr }, Some(t)) = (*fault, self.addr_errors) else {
            return;
        };
        let Some(b) = t.block(addr).copied() else {
            return;
        };
        self.shared.touch();
        let stat = self.shared.backing.read_le(b.status, 4) as u32;
        if let Some(e) = b.erraddr {
            if stat & b.w1c == 0 {
                self.shared
                    .backing
                    .write_le(e, 4, u64::from(addr - b.start));
            }
        }
        self.shared
            .backing
            .write_le(b.status, 4, u64::from(stat | b.set));
    }

    /// The kept bits of a status register ([`SystemBus::set_addr_errors`]), as a read of
    /// `width` at `addr` sees them.
    fn kept(&self, b: &AddrError, addr: u32, width: Width) -> u64 {
        let kept = self.shared.backing.read_le(b.status, 4) as u32 & b.w1c;
        (u64::from(kept) >> (8 * (addr & 3))) & width.mask()
    }

    /// An MMR read dispatched as usual but not reported to the hook (`Bus::read_untraced`).
    fn mmr_read_quiet(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.mmr_read_inner(addr, width).map(|(v, _)| v)
    }

    /// [`SystemBus::mmr_read_quiet`], and whether the value came from the backing store (a
    /// read the audit counted).
    fn mmr_read_inner(&mut self, addr: u32, width: Width) -> Result<(u64, bool), BusFault> {
        let info = self.reg_info(addr);
        match info.measured {
            MeasuredRead::Plain => {}
            MeasuredRead::Refused => return Err(BusFault::ReadRefused { addr }),
            MeasuredRead::Constant(v) => {
                return Ok((u64::from(v >> (8 * (addr & 3))) & width.mask(), false));
            }
        }
        let value = match info.claim {
            Some(id) => match self.with_device(id, |d, ctx| d.read(ctx, addr, width)) {
                MmrRead::Value(v) => {
                    let mut v = v & width.mask();
                    if let Some(b) = info.status {
                        v |= self.kept(b, addr, width);
                    }
                    (v, false)
                }
                MmrRead::Backing => {
                    self.audit(addr, false);
                    (self.shared.backing_read(addr, width), true)
                }
            },
            None => match self.policy {
                UnmappedMmr::Backing => {
                    self.audit(addr, false);
                    (self.shared.backing_read(addr, width), true)
                }
                UnmappedMmr::Fault => return Err(BusFault::UnmappedMmr { addr }),
                UnmappedMmr::BusError { sec, token } if Self::system_mmr(addr) => {
                    self.bus_error(addr, sec, token);
                    (0, false)
                }
                UnmappedMmr::BusError { .. } => {
                    self.audit(addr, false);
                    (self.shared.backing_read(addr, width), true)
                }
            },
        };
        Ok(value)
    }

    /// The bits of a stored register that a write does not keep: action bits that read 0.
    /// `BP_CFG.CLRBP` (core MMR `0x1FC0A000`, bit 0) is R0/W, a write-one action that clears
    /// the branch predictor's table (PRM Table 4-33, p. 4-82); a unit reads `BP_CFG` without
    /// it after the OS wrote it with it (docs/devices/measured.md). The write is traced as
    /// written.
    fn action_bits(addr: u32, width: Width) -> u64 {
        const BP_CFG: u32 = 0x1fc0_a000;
        if addr == BP_CFG && width == Width::B4 {
            1
        } else {
            0
        }
    }

    /// Outside the core MMRs ([`UnmappedMmr::BusError`]).
    fn system_mmr(addr: u32) -> bool {
        let c = crate::memmap::CORE_MMR;
        !(u64::from(c.base)..u64::from(c.base) + u64::from(c.size)).contains(&u64::from(addr))
    }

    /// An unclaimed system MMR access under [`UnmappedMmr::BusError`]: the line, then the
    /// hardware-error request to the SEC, delivered at once.
    fn bus_error(&mut self, addr: u32, sec: DeviceId, token: u64) {
        let line = format!("bus error {addr:08x}");
        self.emit(MmrEvent::Line(&line));
        self.shared.touch();
        self.acted = true;
        self.shared.outbox.push((sec, sec, token));
        self.drain_outbox();
    }

    fn mmr_write(
        &mut self,
        addr: u32,
        width: Width,
        value: u64,
        trace: bool,
    ) -> Result<(), BusFault> {
        self.steady_spoil();
        self.mmr_writes += 1;
        let value = value & width.mask();
        let info = self.reg_info(addr);
        let claim = info.claim;
        if claim.is_none() && self.policy == UnmappedMmr::Fault {
            return Err(BusFault::UnmappedMmr { addr });
        }
        if trace {
            self.emit(MmrEvent::Write { addr, width, value });
        }
        let mut stored = value & !Self::action_bits(addr, width);
        if let Some(k) = info.kept {
            stored &= u64::from(k) >> (8 * (addr & 3));
        }
        // the kept address error bits: write-one-to-clear, never set by a write
        let kept = info
            .status
            .map(|b| (*b, self.shared.backing.read_le(b.status, 4) as u32 & b.w1c));
        match claim {
            Some(id) => {
                if self.with_device(id, |d, ctx| d.write(ctx, addr, width, value))
                    == MmrWrite::Backing
                {
                    self.audit(addr, true);
                    self.shared.backing_write(addr, width, stored);
                }
            }
            None => match self.policy {
                UnmappedMmr::BusError { sec, token } if Self::system_mmr(addr) => {
                    self.bus_error(addr, sec, token)
                }
                _ => {
                    self.audit(addr, true);
                    self.shared.backing_write(addr, width, stored)
                }
            },
        }
        if let Some((b, was)) = kept {
            let shift = 8 * (addr & 3);
            let ones = ((value & width.mask()) << shift) as u32;
            let word = self.shared.backing.read_le(b.status, 4) as u32;
            let now = (word & !b.w1c) | (was & !ones);
            self.shared.backing.write_le(b.status, 4, u64::from(now));
        }
        Ok(())
    }

    fn window_read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.steady_spoil();
        let id = self.claim_for(addr).ok_or(BusFault::Unmapped { addr })?;
        match self.with_device(id, |d, ctx| d.read(ctx, addr, width)) {
            MmrRead::Value(v) => Ok(v & width.mask()),
            MmrRead::Backing => Err(BusFault::Unmapped { addr }),
        }
    }

    fn window_write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.steady_spoil();
        let id = self.claim_for(addr).ok_or(BusFault::Unmapped { addr })?;
        match self.with_device(id, |d, ctx| d.write(ctx, addr, width, value & width.mask())) {
            MmrWrite::Handled => Ok(()),
            MmrWrite::Backing => Err(BusFault::Unmapped { addr }),
        }
    }

    fn region_kind(&self, addr: u32, width: Width) -> Result<RegionKind, BusFault> {
        let (_, r) = self.shared.mem.locate(addr, usize::from(width.bytes()))?;
        let kind = r.kind;
        if matches!(kind, RegionKind::SystemMmr | RegionKind::CoreMmr)
            && !addr.is_multiple_of(u32::from(width.bytes()))
        {
            // PRM, Memory-Mapped Registers: system MMRs "must be accessed aligned to the data
            // size"; core MMRs need 32-bit aligned accesses.
            return Err(BusFault::Misaligned { addr, width });
        }
        Ok(kind)
    }

    fn mem_read(&self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let mut buf = [0u8; 8];
        let n = usize::from(width.bytes());
        self.shared.mem.read_bytes(addr, &mut buf[..n])?;
        Ok(u64::from_le_bytes(buf) & width.mask())
    }

    /// The RAM regions' bytes in map order, (base, bytes): read-only, for an in-memory
    /// checkpoint's own copy of them (`Machine::snapshot_with` without RAM).
    pub fn ram_regions(&self) -> Vec<(u32, &[u8])> {
        self.map()
            .regions()
            .iter()
            .zip(&self.shared.mem.data)
            .filter(|(r, _)| r.kind == RegionKind::Ram)
            .map(|(r, d)| (r.base, d.bytes()))
            .collect()
    }

    /// The RAM regions' bytes, writable, in the order of [`SystemBus::ram_regions`]: for putting
    /// a checkpoint's copy back before `Machine::restore_with` without RAM restores the rest
    /// (whose CPU restore drops every translation, as a full restore does). In place, as
    /// [`SystemBus::restore`] writes them; nothing is told of the write.
    pub fn ram_regions_mut(&mut self) -> Vec<(u32, &mut [u8])> {
        let kinds: Vec<(bool, u32)> = self
            .shared
            .mem
            .map
            .regions()
            .iter()
            .map(|r| (r.kind == RegionKind::Ram, r.base))
            .collect();
        self.shared
            .mem
            .data
            .iter_mut()
            .zip(kinds)
            .filter(|(_, (ram, _))| *ram)
            .map(|(d, (_, base))| (base, d.bytes_mut()))
            .collect()
    }

    /// Serialize memories (ROM as a checksum), backing store, masks, lines, the record of RAM
    /// written behind the core's back, timeline, devices.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.snapshot_with(w, true)
    }

    /// [`SystemBus::snapshot`], with the RAM regions' bytes left out when `ram` is false: the
    /// bus's state beside its memory, which a board restores (with [`SystemBus::restore_with`])
    /// to put the devices and registers back to another bus's state while keeping RAM (a
    /// system reset, `docs/board.md` "Resets"). Not a snapshot format: read only by
    /// `restore_with` with the same `ram`.
    pub fn snapshot_with(&self, w: &mut dyn Write, ram: bool) -> std::io::Result<()> {
        assert!(self.shared.outbox.is_empty(), "snapshot inside a callback");
        w.write_all(b"EMUXYBUS")?;
        w.put_u8(self.core.0)?;
        let now = self.shared.now();
        let streams: Vec<(u64, u64, u64)> = self
            .shared
            .ddr_streams
            .borrow()
            .iter()
            .copied()
            .filter(|&(_, end, _)| end > now)
            .collect();
        let policy = match self.policy {
            UnmappedMmr::Backing => 0,
            UnmappedMmr::Fault => 1,
            // the target is configuration: a bus restoring it must be built with the same
            UnmappedMmr::BusError { .. } => 2,
        };
        w.put_u8(if streams.is_empty() {
            policy
        } else {
            policy | DDR_STREAMS
        })?;
        let regions = self.map().regions();
        w.put_u32(regions.len() as u32)?;
        for (i, r) in regions.iter().enumerate() {
            w.put_u32(r.base)?;
            w.put_u32(r.size)?;
            match r.kind {
                RegionKind::Ram if ram => w.put_bytes(self.shared.mem.data[i].bytes())?,
                RegionKind::Rom => w.put_u64(fnv1a(self.shared.mem.data[i].bytes()))?,
                _ => {}
            }
        }
        w.put_u64(self.shared.backing.len() as u64)?;
        for (a, b) in self.shared.backing.iter() {
            w.put_u32(a)?;
            w.put_u8(b)?;
        }
        for masks in [&self.shared.read_or, &self.shared.read_and] {
            w.put_u64(masks.len() as u64)?;
            for (&a, &m) in masks {
                w.put_u32(a)?;
                w.put_u64(m)?;
            }
        }
        w.put_u16(self.shared.irq_lines)?;
        w.put_u16(self.shared.irq_rose)?;
        w.put_u8(u8::from(self.shared.irq_dirty))?;
        w.put_u64(self.shared.mem.ram_writes.len() as u64)?;
        for &(start, end) in &self.shared.mem.ram_writes {
            w.put_u32(start)?;
            w.put_u32(end)?;
        }
        self.shared.timeline.write_to(w)?;
        // a stateless device (`Device::stateless`) is left out, so adding one keeps the format
        let saved = self.devices.iter().filter(|d| !d.stateless()).count();
        w.put_u32(saved as u32)?;
        for (d, name) in self.devices.iter().zip(&self.names) {
            if d.stateless() {
                continue;
            }
            w.put_str(name)?;
            let mut buf = Vec::new();
            d.snapshot(&mut buf)?;
            w.put_bytes(&buf)?;
        }
        // Only a bus with the data cache model configured has the section, so snapshots of
        // the default build keep their format.
        if let (Some(dc), true) = (self.shared.dcache.as_deref(), ram) {
            dc.borrow().write_to(w)?;
        }
        if !streams.is_empty() {
            w.put_u32(streams.len() as u32)?;
            for (start, end, bytes) in streams {
                w.put_u64(start)?;
                w.put_u64(end)?;
                w.put_u64(bytes)?;
            }
        }
        Ok(())
    }

    /// The inverse of `snapshot`, into a bus built with the same map and devices.
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.restore_with(r, true)
    }

    /// The inverse of [`SystemBus::snapshot_with`]: with `ram` false the RAM regions keep their
    /// bytes.
    pub fn restore_with(&mut self, r: &mut dyn Read, ram: bool) -> std::io::Result<()> {
        r.expect_tag(b"EMUXYBUS", "bus")?;
        if r.get_u8()? != self.core.0 {
            return Err(invalid("bus: core id differs"));
        }
        let policy = r.get_u8()?;
        self.policy = match (policy & !DDR_STREAMS, self.policy) {
            (0, _) => UnmappedMmr::Backing,
            (1, _) => UnmappedMmr::Fault,
            (2, p @ UnmappedMmr::BusError { .. }) => p,
            _ => return Err(invalid("bus: policy")),
        };
        let n = r.get_u32()? as usize;
        if n != self.map().regions().len() {
            return Err(invalid("bus: region count differs"));
        }
        for i in 0..n {
            let region = self.map().regions()[i];
            if r.get_u32()? != region.base || r.get_u32()? != region.size {
                return Err(invalid(format!("bus: region {} differs", region.name)));
            }
            match region.kind {
                RegionKind::Ram if ram => {
                    let data = r.get_bytes(region.size as usize)?;
                    if data.len() != region.size as usize {
                        return Err(invalid(format!("bus: region {} size", region.name)));
                    }
                    // In place: the buffer's address is part of the RAM windows' contract.
                    self.shared.mem.data[i].bytes_mut().copy_from_slice(&data);
                }
                RegionKind::Rom if r.get_u64()? != fnv1a(self.shared.mem.data[i].bytes()) => {
                    return Err(invalid(format!(
                        "bus: ROM {} content differs from the snapshot's",
                        region.name
                    )));
                }
                _ => {}
            }
        }
        let nb = r.get_u64()?;
        if nb > 1 << 32 {
            return Err(invalid("bus: backing store too large"));
        }
        self.shared.backing.clear();
        for _ in 0..nb {
            let a = r.get_u32()?;
            let b = r.get_u8()?;
            self.shared.backing.set(a, b);
        }
        for which in 0..2 {
            let nm = r.get_u64()?;
            if nm > 1 << 32 {
                return Err(invalid("bus: too many masks"));
            }
            let mut m = BTreeMap::new();
            for _ in 0..nm {
                let a = r.get_u32()?;
                let v = r.get_u64()?;
                m.insert(a, v);
            }
            if which == 0 {
                self.shared.read_or = m;
            } else {
                self.shared.read_and = m;
            }
        }
        self.shared.note_masks();
        self.shared.irq_lines = r.get_u16()?;
        self.shared.irq_rose = r.get_u16()?;
        self.shared.irq_dirty = r.get_u8()? != 0;
        let nw = r.get_u64()?;
        if nw > 1 << 32 {
            return Err(invalid("bus: RAM write record too large"));
        }
        self.shared.mem.ram_writes.clear();
        for _ in 0..nw {
            let start = r.get_u32()?;
            let end = r.get_u32()?;
            self.shared.mem.ram_writes.push((start, end));
        }
        *self.shared.timeline = Timeline::read_from(r)?;
        self.shared.outbox.clear();
        let nd = r.get_u32()? as usize;
        if nd != self.devices.iter().filter(|d| !d.stateless()).count() {
            return Err(invalid("bus: device count differs"));
        }
        for (d, name) in self.devices.iter_mut().zip(&self.names) {
            if d.stateless() {
                continue;
            }
            let got = r.get_str(256)?;
            if &got != name {
                return Err(invalid(format!("bus: device {got} where {name} expected")));
            }
            let buf = r.get_bytes(1 << 32)?;
            let mut slice = buf.as_slice();
            d.restore(&mut slice)?;
            if !slice.is_empty() {
                return Err(invalid(format!("bus: device {name} left snapshot bytes")));
            }
        }
        if let Some(dc) = self.shared.dcache.as_deref() {
            if ram {
                dc.borrow_mut().read_from(r)?;
            } else {
                // a system reset: the lines go, memory stays (a checkpoint puts its own lines
                // back after this, `read_dcache`)
                dc.borrow_mut().reset(&mut self.shared.mem);
            }
        }
        // What the devices moved before the restore is not this state's traffic.
        self.shared.ddr_dma_bytes.set(0);
        let mut streams = Vec::new();
        if policy & DDR_STREAMS != 0 {
            for _ in 0..r.get_u32()? {
                streams.push((r.get_u64()?, r.get_u64()?, r.get_u64()?));
            }
        }
        *self.shared.ddr_streams.borrow_mut() = streams;
        Ok(())
    }
}

impl Bus for SystemBus {
    fn dcache_on(&self) -> bool {
        self.shared.dcache.is_some()
    }

    fn dcache(&mut self, op: &cpu_api::dcache::DcacheOp) -> cpu_api::dcache::DcacheAnswer {
        match self.shared.dcache.as_deref() {
            Some(dc) => {
                let now = self.shared.now();
                dc.borrow_mut().cpu(&mut self.shared.mem, op, now)
            }
            None => cpu_api::dcache::DcacheAnswer::Normal,
        }
    }

    fn elapse(&mut self, cycles: u64) {
        if let Some(t) = self.shared.turn.as_mut() {
            t.cycles = t.cycles.saturating_add(cycles);
        }
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if let Some(v) = self.shared.mem.read_plain(addr, usize::from(width.bytes())) {
            return Ok(v);
        }
        match self.region_kind(addr, width)? {
            RegionKind::Ram | RegionKind::Rom => self.mem_read(addr, width),
            RegionKind::SystemMmr | RegionKind::CoreMmr => self.mmr_read(addr, width),
            RegionKind::Window => self.window_read(addr, width),
        }
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        match self.region_kind(addr, width)? {
            RegionKind::Ram | RegionKind::Rom => {
                let bytes = value.to_le_bytes();
                self.shared
                    .mem
                    .write_bytes(addr, &bytes[..usize::from(width.bytes())])
            }
            RegionKind::SystemMmr | RegionKind::CoreMmr => self.mmr_write(addr, width, value, true),
            RegionKind::Window => self.window_write(addr, width, value),
        }
    }

    fn mmr_word(
        &mut self,
        elapsed: u64,
        addr: u32,
        store: Option<u32>,
    ) -> Result<MmrWord, BusFault> {
        if let Some(t) = self.shared.turn.as_mut() {
            t.cycles = t.cycles.saturating_add(elapsed);
        }
        // A word the cache of `reg_info` holds is an aligned one of an MMR region.
        let known = self.regs[Self::reg_slot(addr)].word == addr | 1;
        let value = match store {
            Some(v) if known => {
                self.mmr_write(addr, Width::B4, u64::from(v), true)?;
                0
            }
            Some(v) => {
                self.write(addr, Width::B4, u64::from(v))?;
                0
            }
            None if known => self.mmr_read(addr, Width::B4)? as u32,
            None => self.read(addr, Width::B4)? as u32,
        };
        Ok(MmrWord {
            value,
            lines: self.poll_irq(),
        })
    }

    /// RAM or ROM reads have no effect but the bytes.
    fn read_plain_run(&mut self, addr: u32, buf: &mut [u8]) -> bool {
        match self.shared.mem.slice(addr, buf.len()) {
            Some(s) => {
                buf.copy_from_slice(s);
                true
            }
            None => false,
        }
    }

    /// A RAM store has no effect but the bytes and the record (`write`'s RAM arm).
    fn write_plain_run(&mut self, addr: u32, data: &[u8], first: usize) -> bool {
        self.shared.mem.write_run(addr, data, first)
    }

    fn write_checked(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        // A core that keeps RAM of its own takes the record as bytes: it stays complete there.
        if self.shared.mem.own_ram {
            return self.write(addr, width, value);
        }
        match self.region_kind(addr, width)? {
            RegionKind::Ram => {
                let bytes = value.to_le_bytes();
                self.shared
                    .mem
                    .write_unrecorded(addr, &bytes[..usize::from(width.bytes())])
            }
            _ => self.write(addr, width, value),
        }
    }

    #[allow(unsafe_code)]
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        let mem = &self.shared.mem;
        // A core with RAM of its own takes every store into the record (`write_checked`).
        if mem.own_ram {
            return;
        }
        for (i, r) in mem.map.regions().iter().enumerate() {
            // `read` of RAM and ROM is the bytes, `write_checked` of RAM is the bytes, unrecorded:
            // nothing else happens on either path, so a pointer may stand in for them.
            let writable = match r.kind {
                RegionKind::Ram => true,
                RegionKind::Rom => false,
                _ => continue,
            };
            let buf = &mem.data[i];
            if buf.is_empty() || buf.len() != r.size as usize {
                continue;
            }
            // SAFETY: `base` is the raw base pointer of the region's `r.size` bytes, not derived
            // from a reference; the buffer is never moved, resized or freed while this bus lives
            // (`load`, `mirror_store` and `restore` copy into it), and every reference the bus
            // makes to the bytes lives inside one of its methods or borrows the bus itself
            // (`memory`), so none is alive while a core that holds `&mut` of this bus uses the
            // pointer between bus calls (`ram.rs`, `docs/interfaces.md`).
            sink(unsafe { RamWindow::new(r.base, r.size, buf.base(), writable) });
        }
    }

    /// The windows depend on the map and the buffers, fixed while the bus lives, and on
    /// `own_ram`: the epoch changes when that is set.
    fn ram_epoch(&self) -> Option<u64> {
        Some(self.shared.mem.epoch)
    }

    fn read_untraced(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.steady_spoil();
        match self.region_kind(addr, width)? {
            RegionKind::SystemMmr | RegionKind::CoreMmr => self.mmr_read_quiet(addr, width),
            _ => self.read(addr, width),
        }
    }

    fn write_untraced(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.steady_spoil();
        match self.region_kind(addr, width)? {
            RegionKind::SystemMmr | RegionKind::CoreMmr => {
                self.mmr_write(addr, width, value, false)
            }
            _ => {
                self.write(addr, width, value)?;
                // a debugger's write: a line present takes it too (`DcacheModel::poke`)
                if let Some(dc) = self.shared.dcache.as_deref() {
                    let bytes = value.to_le_bytes();
                    dc.borrow_mut()
                        .poke(addr, &bytes[..usize::from(width.bytes())]);
                }
                Ok(())
            }
        }
    }

    fn model_line(&mut self, line: &str) {
        self.steady_spoil();
        self.emit(MmrEvent::Line(line));
    }

    fn drain_ram_writes(&mut self, sink: &mut dyn FnMut(u32, &[u8])) {
        let mem = &mut self.shared.mem;
        if !mem.own_ram || mem.ram_writes.is_empty() {
            return;
        }
        // The bytes are the bus's copy now (a later write to the same range is in it already,
        // and is also later in the record).
        for k in 0..mem.ram_writes.len() {
            let (start, end) = mem.ram_writes[k];
            if let Some(bytes) = mem.slice(start, end.wrapping_sub(start) as usize) {
                sink(start, bytes);
            }
        }
        mem.ram_writes.clear();
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        // Fetching from MMR space is not a thing the hardware does; report it as an unmapped
        // fetch rather than logging an MMR read.
        match self.region_kind(addr, width)? {
            RegionKind::Ram | RegionKind::Rom => self.mem_read(addr, width),
            RegionKind::Window => self.window_read(addr, width),
            RegionKind::SystemMmr | RegionKind::CoreMmr => Err(BusFault::Unmapped { addr }),
        }
    }

    fn steady_begin(&mut self) -> bool {
        self.steady_start();
        true
    }

    fn steady_end(&mut self) -> Option<u32> {
        self.steady_finish()
    }

    fn steady_replay(&mut self, first: u32, count: u32) {
        self.steady_account(first, count);
    }

    fn yield_requested(&mut self) -> bool {
        self.yield_before
            .is_some_and(|end| self.shared.timeline.peek_due().is_some_and(|d| d < end))
            || (self.yield_edge_armed && self.yield_edge.as_ref().is_some_and(|f| f.get()))
    }

    /// A register no device claims, or one of a device that declares the read steady
    /// (`Device::steady_read`): only a write of the core or an event of a device changes what it
    /// gives, and a core that knows its turns runs past no due event and no access of another core.
    /// (Whether an MMR read ends a turn is a matter of the turn's cycles.)
    fn reads_ahead(&mut self, addr: u32) -> bool {
        let Some(mut a) = self.ahead else {
            return false;
        };
        (a.read, a.refused) = (false, false);
        let plain = matches!(self.region_kind(addr, Width::B1), Ok(RegionKind::SystemMmr))
            && self
                .measured
                .is_none_or(|m| m.check(addr) != MeasuredRead::Refused);
        let id = self.claim_for(addr);
        let steady = plain
            && match id {
                None => self.policy == UnmappedMmr::Backing,
                Some(id) => self.devices[id.0 as usize].steady_read(addr, Width::B4),
            };
        a.refused = steady && !a.known;
        a.read = steady && a.known && id.is_some();
        self.ahead = Some(a);
        steady && a.known
    }

    /// Over once an access has scheduled an event (one cancelled needs nothing), moved bytes by
    /// DMA, written RAM behind the core's back, or changed the board's mark: each is acted on at a
    /// turn's end or at the start of the next one. (Its interrupt lines the core samples itself
    /// there.)
    #[inline]
    fn turns_over(&mut self) -> bool {
        match self.turns {
            None => true,
            Some(t) if t.over => true,
            Some(_) if !self.acted => false,
            Some(t) => {
                self.acted = false;
                let sh = &self.shared;
                let over = sh.timeline.next_seq() != t.seq
                    || sh.ddr_dma_bytes.get() != 0
                    || sh.ddr_streams.borrow().len() != t.streams
                    || !sh.mem.ram_writes.is_empty()
                    || self.turn_mark.as_ref().map_or(0, |f| f()) != t.mark;
                self.turns = Some(TurnsWatch { over, ..t });
                over
            }
        }
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        if self.shared.irq_dirty {
            self.shared.irq_dirty = false;
            let rose = std::mem::take(&mut self.shared.irq_rose);
            Some(IrqLines {
                level: self.shared.irq_lines,
                rose,
            })
        } else {
            None
        }
    }
}

/// FNV-1a over bytes, for the ROM checksum in snapshots.
pub(crate) fn fnv1a(data: &[u8]) -> u64 {
    crate::fnv::fnv64(crate::fnv::FNV0, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Range;
    use crate::memmap::MemoryMap;
    use cpu_api::Ivg;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Echo {
        base: u32,
        last: u64,
    }

    impl Device for Echo {
        fn name(&self) -> &str {
            "echo"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(self.base, 0x10)]
        }
        fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
            if addr == self.base {
                ctx.log("echo before-read");
                MmrRead::Value(self.last.wrapping_add(1))
            } else {
                MmrRead::Backing
            }
        }
        fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, v: u64) -> MmrWrite {
            ctx.log("echo after-write");
            if addr == self.base {
                self.last = v;
                ctx.set_irq(Ivg::SEC, true);
                ctx.notify(ctx.device_id(), 42);
                MmrWrite::Handled
            } else {
                MmrWrite::Backing
            }
        }
        fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
            ctx.log_fmt(format_args!("echo notified {token}"));
        }
        fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
            w.put_u64(self.last)
        }
        fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
            self.last = r.get_u64()?;
            Ok(())
        }
    }

    fn bus() -> (SystemBus, Rc<RefCell<Vec<String>>>) {
        let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
            l.borrow_mut().push(match *e {
                MmrEvent::Read { addr, width, value } => {
                    format!("r {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Write { addr, width, value } => {
                    format!("w {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Line(s) => s.to_string(),
            });
        })));
        (b, log)
    }

    #[test]
    fn ram_is_little_endian_and_rom_is_read_only() {
        let (mut b, _) = bus();
        b.write(0x1180_0010, Width::B4, 0x0403_0201).unwrap();
        assert_eq!(b.read(0x1180_0010, Width::B1).unwrap(), 0x01);
        assert_eq!(b.read(0x1180_0011, Width::B2).unwrap(), 0x0302);
        assert_eq!(b.read(0x1180_0010, Width::B8).unwrap(), 0x0403_0201);
        assert_eq!(b.memory(0x1180_0010, 4).unwrap(), &[1, 2, 3, 4]);
        b.load(0x0400_0000, &[0xaa, 0xbb]).unwrap();
        assert_eq!(b.fetch(0x0400_0000, Width::B2).unwrap(), 0xbbaa);
        assert_eq!(
            b.write(0x0400_0000, Width::B1, 0),
            Err(BusFault::ReadOnly { addr: 0x0400_0000 })
        );
        // holes and region-crossing accesses fault
        assert_eq!(
            b.read(0x1000_0000, Width::B4),
            Err(BusFault::Unmapped { addr: 0x1000_0000 })
        );
        assert_eq!(
            b.read(0x1180_7ffe, Width::B4),
            Err(BusFault::Unmapped { addr: 0x1180_7ffe })
        );
        assert_eq!(b.read(0x1180_7ffe, Width::B2).unwrap(), 0);
        // a fetch from MMR space is not an MMR read
        assert_eq!(
            b.fetch(0x2000_0000, Width::B4),
            Err(BusFault::Unmapped { addr: 0x2000_0000 })
        );
    }

    /// `fill_ram` writes the word over every RAM region and nothing else; `zero_ram` then clears
    /// the range it is given.
    #[test]
    fn fill_ram_covers_every_ram_region() {
        let (mut b, _) = bus();
        b.fill_ram(0xdead_beef);
        for addr in [0x1180_0000, 0x1190_7ffc, 0x0800_0000, 0x8000_0ffc] {
            assert_eq!(b.read(addr, Width::B4).unwrap(), 0xdead_beef, "{addr:08x}");
        }
        assert_eq!(b.read(0x1180_0001, Width::B1).unwrap(), 0xbe);
        assert_eq!(
            b.fetch(0x0400_0000, Width::B4).unwrap(),
            0,
            "the ROM is not RAM"
        );
        b.zero_ram(0x0800_0000, 0x4_0000);
        assert_eq!(b.read(0x0800_0000, Width::B4).unwrap(), 0);
        assert_eq!(b.read(0x8000_0000, Width::B4).unwrap(), 0xdead_beef);
    }

    /// `Bus::read_untraced`/`write_untraced` reach the device and the backing store like the
    /// traced accesses but emit no `r`/`w` line; `model_line` emits its line.
    #[test]
    fn untraced_accesses_and_model_lines() {
        let (mut b, log) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2004_3000,
            last: 0,
        }))
        .unwrap();
        b.write_untraced(0x2004_3000, Width::B4, 7).unwrap();
        assert_eq!(b.read_untraced(0x2004_3000, Width::B4).unwrap(), 8);
        b.write_untraced(0x2000_0020, Width::B4, 0x11a0_0000)
            .unwrap();
        assert_eq!(
            b.read_untraced(0x2000_0020, Width::B4).unwrap(),
            0x11a0_0000
        );
        b.model_line("bootkernel done");
        b.write_untraced(0x1180_0000, Width::B4, 0x55).unwrap();
        assert_eq!(b.read_untraced(0x1180_0000, Width::B4).unwrap(), 0x55);
        assert_eq!(
            *log.borrow(),
            [
                "echo after-write",
                "echo notified 42",
                "echo before-read",
                "bootkernel done"
            ]
        );
        assert_eq!(b.read(0x2000_0020, Width::B4).unwrap(), 0x11a0_0000);
        assert_eq!(log.borrow().last().unwrap(), "r 20000020/4=11a00000");
        b.set_unmapped_mmr(UnmappedMmr::Fault);
        assert_eq!(
            b.write_untraced(0x2000_0024, Width::B4, 1),
            Err(BusFault::UnmappedMmr { addr: 0x2000_0024 })
        );
    }

    /// The measured read faults: a read of a faulting word fails with `ReadRefused` (0x2E)
    /// before the device that claims it sees it, at any width; a write there still reaches
    /// storage; a word beside it reads; a bus without the table reads the stored value.
    #[test]
    fn measured_read_faults_refuse_reads_only() {
        let t: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::parse("start\tend\n20043004\t20043007\n20044000\t20044fff\n").unwrap(),
        ));
        let (mut b, log) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2004_3000,
            last: 0,
        }))
        .unwrap();
        b.set_measured_reads(Some(t));
        b.write_untraced(0x2004_4010, Width::B4, 7).unwrap();
        let n = log.borrow().len();
        for (addr, w) in [(0x2004_3004, Width::B4), (0x2004_3006, Width::B2)] {
            let e = b.read(addr, w).unwrap_err();
            assert_eq!(e, BusFault::ReadRefused { addr });
            assert_eq!(
                e.excause(false),
                cpu_api::ExcCause::IllegalSupervisorResource
            );
        }
        assert_eq!(
            b.read(0x2004_4010, Width::B4),
            Err(BusFault::ReadRefused { addr: 0x2004_4010 })
        );
        assert_eq!(log.borrow().len(), n, "the device saw no refused read");
        assert!(b.read(0x2004_3000, Width::B4).is_ok());
        b.set_measured_reads(None);
        assert_eq!(b.read(0x2004_4010, Width::B4).unwrap(), 7);
    }

    /// A listed register keeps only its kept bits of a write that falls to the backing store,
    /// at every width and lane, for no device or a device that leaves the write to storage; a
    /// device that handles the write, an unlisted word and an untraced write are as before
    /// except that the untraced write is masked too (it is the same store).
    #[test]
    fn write_masks_keep_the_listed_bits() {
        let t: &'static WriteMasks = Box::leak(Box::new(
            WriteMasks::parse(
                "addr\tkept\tname\tfrom\tsource\n\
                 20043004\t0000ffff\tE\tmanual\ts\n2004d000\t033fffff\tC\tmeasured\ts\n\
                 2004d024\t0\tM\tmeasured\ts\n",
            )
            .unwrap(),
        ));
        let (mut b, _) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2004_3000,
            last: 0,
        }))
        .unwrap();
        b.set_write_masks(Some(t));
        b.write(0x2004_D000, Width::B4, 0xffff_ffff).unwrap();
        assert_eq!(b.read(0x2004_D000, Width::B4).unwrap(), 0x033f_ffff);
        b.write(0x2004_D003, Width::B1, 0xff).unwrap();
        assert_eq!(b.read(0x2004_D000, Width::B4).unwrap(), 0x033f_ffff);
        b.write(0x2004_D002, Width::B2, 0).unwrap();
        assert_eq!(b.read(0x2004_D000, Width::B4).unwrap(), 0xffff);
        b.write(0x2004_D024, Width::B4, 0x3ff).unwrap();
        assert_eq!(b.read(0x2004_D024, Width::B4).unwrap(), 0);
        b.write(0x2004_D004, Width::B4, 0xffff_ffff).unwrap();
        assert_eq!(b.read(0x2004_D004, Width::B4).unwrap(), 0xffff_ffff);
        b.write_untraced(0x2004_D000, Width::B4, 0xffff_ffff)
            .unwrap();
        assert_eq!(b.read(0x2004_D000, Width::B4).unwrap(), 0x033f_ffff);
        // the device leaves +4 to storage: masked; +0 it handles itself
        b.write(0x2004_3004, Width::B4, 0x1234_5678).unwrap();
        assert_eq!(b.read(0x2004_3004, Width::B4).unwrap(), 0x5678);
        b.set_write_masks(None);
        b.write(0x2004_D024, Width::B4, 0x3ff).unwrap();
        assert_eq!(b.read(0x2004_D024, Width::B4).unwrap(), 0x3ff);
    }

    /// The bus keeps what the claims and tables say of a register it has accessed
    /// (`SystemBus::reg_info`): each change of them holds for the next access all the same.
    #[test]
    fn a_register_accessed_before_follows_each_change_of_the_tables() {
        const REG: u32 = 0x2004_3000;
        // (another register of the same entry of the cache, and of the same mask bit)
        const TWIN: u32 = REG + 4 * REG_INFOS as u32;
        let (mut b, _) = bus();
        let get = |b: &mut SystemBus, a: u32| b.read(a, Width::B4);
        for a in [REG, TWIN, REG, TWIN] {
            b.write(a, Width::B4, u64::from(a)).unwrap();
            assert_eq!(get(&mut b, a), Ok(u64::from(a)));
        }
        let masks: &'static WriteMasks = Box::leak(Box::new(
            WriteMasks::parse("addr\tkept\tname\tfrom\tsource\n20043000\tff\tE\tmanual\ts\n")
                .unwrap(),
        ));
        b.set_write_masks(Some(masks));
        b.write(REG, Width::B4, 0x1234).unwrap();
        assert_eq!(get(&mut b, REG), Ok(0x34));
        b.set_write_masks(None);
        b.write(REG, Width::B4, 0x1234).unwrap();
        assert_eq!(get(&mut b, REG), Ok(0x1234));
        b.read_or(REG, 0x1_0000);
        assert_eq!(get(&mut b, REG), Ok(0x1_1234));
        b.read_and(REG, 0xff0f);
        assert_eq!(get(&mut b, REG), Ok(0x1_1204));
        assert_eq!(b.read(REG, Width::B2), Ok(0x1204));
        assert_eq!(get(&mut b, TWIN), Ok(u64::from(TWIN)));
        let errors: &'static AddrErrors = Box::leak(Box::new(
            AddrErrors::parse("a\t20043000\t20043fff\t20043000\t2\t2\t-\tmanual\ts\n").unwrap(),
        ));
        b.set_addr_errors(Some(errors));
        b.write(REG, Width::B4, 0x1236).unwrap();
        assert_eq!(
            get(&mut b, REG),
            Ok(0x1_1204),
            "no write sets the error bit"
        );
        b.set_addr_errors(None);
        b.write(REG, Width::B4, 0x1236).unwrap();
        assert_eq!(get(&mut b, REG), Ok(0x1_1206));
        b.write(REG, Width::B4, 0x1234).unwrap();
        let faults: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::parse("start\tend\n20043000\t20043003\n").unwrap(),
        ));
        b.set_measured_reads(Some(faults));
        let refused = Err(BusFault::ReadRefused { addr: REG });
        assert_eq!(get(&mut b, REG), refused);
        b.set_measured_reads(None);
        assert_eq!(get(&mut b, REG), Ok(0x1_1204));
        b.add_device(Box::new(Echo { base: REG, last: 6 })).unwrap();
        assert_eq!(get(&mut b, REG), Ok(7), "the device's");
        // The masks of reads are in a snapshot.
        let mut snap = Vec::new();
        b.snapshot(&mut snap).unwrap();
        let (mut c, _) = bus();
        c.add_device(Box::new(Echo {
            base: 0x2004_4000,
            last: 0,
        }))
        .unwrap();
        c.write(TWIN, Width::B4, 5).unwrap();
        assert_eq!(get(&mut c, TWIN), Ok(5));
        c.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(get(&mut c, REG), Ok(0x1_1204));
        // A word that two claims share is not kept.
        struct Half(u32);
        impl Device for Half {
            fn name(&self) -> &str {
                "half"
            }
            fn claims(&self) -> Vec<Range> {
                vec![Range::new(self.0, 2)]
            }
            fn read(&mut self, _: &mut DeviceCtx<'_>, a: u32, _: Width) -> MmrRead {
                MmrRead::Value(u64::from(a & 3) + 0x10)
            }
            fn write(&mut self, _: &mut DeviceCtx<'_>, _: u32, _: Width, _: u64) -> MmrWrite {
                MmrWrite::Handled
            }
            fn snapshot(&self, _: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (mut d, _) = bus();
        d.add_device(Box::new(Half(REG + 2))).unwrap();
        for _ in 0..2 {
            assert_eq!(d.read(REG, Width::B2), Ok(0));
            assert_eq!(d.read(REG + 2, Width::B2), Ok(0x12));
        }
    }

    /// `Bus::mmr_word` is the calls its default makes: the values, the faults, the lines, the turn's
    /// time and the trace, for a device's register and the store's, seen before or not, for an
    /// address that is no register's.
    #[test]
    fn an_mmr_word_is_the_calls_it_stands_for() {
        /// The bus with the trait's own `mmr_word`.
        struct Plain<'a>(&'a mut SystemBus);
        impl Bus for Plain<'_> {
            fn read(&mut self, a: u32, w: Width) -> Result<u64, BusFault> {
                self.0.read(a, w)
            }
            fn write(&mut self, a: u32, w: Width, v: u64) -> Result<(), BusFault> {
                self.0.write(a, w, v)
            }
            fn fetch(&mut self, a: u32, w: Width) -> Result<u64, BusFault> {
                self.0.fetch(a, w)
            }
            fn poll_irq(&mut self) -> Option<IrqLines> {
                self.0.poll_irq()
            }
            fn elapse(&mut self, n: u64) {
                self.0.elapse(n);
            }
        }
        let faults: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::parse("start\tend\n20044000\t20044003\n").unwrap(),
        ));
        let make = || {
            let (mut b, log) = bus();
            b.add_device(Box::new(Echo {
                base: 0x2004_3000,
                last: 0,
            }))
            .unwrap();
            b.set_measured_reads(Some(faults));
            b.begin_turn(1000, 400_000_000, 0);
            (b, log)
        };
        let ((mut x, lx), (mut y, ly)) = (make(), make());
        let at = [
            0x2004_3000,
            0x2004_3004,
            0x2004_4000,
            0x2004_4004,
            0x1100_0000,
            0x0400_0000,
        ];
        let mut seen = [0; 2];
        for k in 0..240u32 {
            let a = at[(k * 7 % 11 % 6) as usize];
            let store = (k % 3 == 0).then_some(k * 0x0101);
            let n = u64::from(k % 4);
            let (p, q) = (x.mmr_word(n, a, store), Plain(&mut y).mmr_word(n, a, store));
            assert_eq!(p, q, "{k}: {a:#x}, {store:?}");
            assert_eq!(x.shared.now(), y.shared.now(), "{k}");
            seen[usize::from(p.is_ok())] += 1;
            if k % 5 == 0 {
                for b in [&mut x, &mut y] {
                    (b.shared.irq_lines, b.shared.irq_dirty) = (0, true);
                }
            }
        }
        assert!(seen.iter().all(|&n| n > 20), "{seen:?}");
        assert_eq!(*lx.borrow(), *ly.borrow());
    }

    /// Which reads a core that runs ahead may make (`Bus::reads_ahead`), and that no other access
    /// reaches a device then.
    #[test]
    fn a_core_ahead_reads_what_stays() {
        /// +0: steady; +8: not.
        struct Regs;
        impl Device for Regs {
            fn name(&self) -> &str {
                "regs"
            }
            fn claims(&self) -> Vec<Range> {
                vec![Range::new(0x2004_3000, 0x10)]
            }
            fn read(&mut self, _: &mut DeviceCtx<'_>, _: u32, _: Width) -> MmrRead {
                MmrRead::Value(1)
            }
            fn write(&mut self, _: &mut DeviceCtx<'_>, _: u32, _: Width, _: u64) -> MmrWrite {
                MmrWrite::Handled
            }
            fn steady_read(&self, addr: u32, _: Width) -> bool {
                addr & 0xf < 8
            }
            fn snapshot(&self, _: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let faults: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::parse("start\tend\n20044000\t20044003\n").unwrap(),
        ));
        let (mut b, _) = bus();
        b.add_device(Box::new(Regs)).unwrap();
        b.set_measured_reads(Some(faults));
        let regs = [
            (0x2004_3000, true),
            (0x2004_3008, false),
            (0x2004_4000, false),
            (0x2004_4004, true),
            (0x1100_0000, false),
        ];
        for (addr, steady) in regs {
            assert!(!b.reads_ahead(addr), "{addr:#x}: in its turn");
            b.set_ahead(Some(true));
            assert_eq!(b.reads_ahead(addr), steady, "{addr:#x}");
            assert!(!b.set_ahead(None));
            b.set_ahead(Some(false));
            assert!(!b.reads_ahead(addr), "{addr:#x}: its turns not known");
            assert_eq!(b.set_ahead(None), steady, "{addr:#x}: could be made");
        }
        b.policy = UnmappedMmr::Fault;
        b.set_ahead(Some(true));
        assert!(!b.reads_ahead(0x2004_4004), "a fault");
        assert!(b.reads_ahead(0x2004_3000));
        assert_eq!(b.read(0x2004_3000, Width::B4), Ok(1));
        let second = std::panic::AssertUnwindSafe(|| b.read(0x2004_3000, Width::B4));
        assert!(
            std::panic::catch_unwind(second).is_err(),
            "leave is for one"
        );
    }

    /// A measured constant reads its value at every width before the device or the backing
    /// store, whatever was written there; the next word is the store's.
    #[test]
    fn measured_constants_read_their_value() {
        let t: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::with_constants(
                "start\tend\n",
                "addr\tvalue\tname\tsource\n20010ff4\t11223390\tCIDR1\ts\n",
            )
            .unwrap(),
        ));
        let (mut b, _) = bus();
        b.set_measured_reads(Some(t));
        b.write_untraced(0x2001_0FF4, Width::B4, 7).unwrap();
        b.write_untraced(0x2001_0FF8, Width::B4, 9).unwrap();
        assert_eq!(b.read(0x2001_0FF4, Width::B4).unwrap(), 0x1122_3390);
        assert_eq!(b.read(0x2001_0FF6, Width::B2).unwrap(), 0x1122);
        assert_eq!(b.read(0x2001_0FF5, Width::B1).unwrap(), 0x33);
        assert_eq!(b.read(0x2001_0FF8, Width::B4).unwrap(), 9);
    }

    /// A refused read leaves its block's address error: the status bit, ERRADDR the first time
    /// (until the kept bits are cleared), write-one-to-clear, never set by a write, and shown
    /// over a device's value. A read outside any block, or an untraced one, leaves nothing.
    #[test]
    fn refused_reads_leave_the_blocks_address_error() {
        let faults: &'static MeasuredReads = Box::leak(Box::new(
            MeasuredReads::parse(
                "start\tend\n200011a0\t200011a3\n20043040\t20043047\n200430f0\t200430f3\n",
            )
            .unwrap(),
        ));
        let errs: &'static AddrErrors = Box::leak(Box::new(
            AddrErrors::parse(
                "tru\t20001000\t20001fff\t200017ec\t2\t3\t200017e8\tmeasured\ts\n\
                 echo\t20043000\t200430ff\t20043000\t10000\t10000\t-\tmanual\ts\n",
            )
            .unwrap(),
        ));
        let (mut b, _) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2004_3000,
            last: 0,
        }))
        .unwrap();
        b.set_measured_reads(Some(faults));
        b.set_addr_errors(Some(errs));
        // a write never sets a kept bit
        b.write(0x2000_17EC, Width::B4, 0xffff_fff3).unwrap();
        assert_eq!(b.read(0x2000_17EC, Width::B4).unwrap(), 0xffff_fff0);
        b.write(0x2000_17EC, Width::B4, 0).unwrap();
        assert!(b.read(0x2000_11A0, Width::B4).is_err());
        assert_eq!(b.read(0x2000_17EC, Width::B4).unwrap(), 2);
        assert_eq!(b.read(0x2000_17E8, Width::B4).unwrap(), 0x1a0);
        // ERRADDR holds the first until the kept bits are cleared; a 0 write keeps them
        b.write(0x2000_17E8, Width::B4, 0x55).unwrap();
        assert!(b.read(0x2000_11A0, Width::B4).is_err());
        assert_eq!(b.read(0x2000_17E8, Width::B4).unwrap(), 0x55);
        b.write(0x2000_17EC, Width::B4, 0x8).unwrap();
        assert_eq!(b.read(0x2000_17EC, Width::B4).unwrap(), 0xa);
        b.write(0x2000_17EC, Width::B1, 0xa).unwrap();
        assert_eq!(b.read(0x2000_17EC, Width::B4).unwrap(), 0x8);
        assert!(b.read(0x2000_11A0, Width::B4).is_err());
        assert_eq!(b.read(0x2000_17E8, Width::B4).unwrap(), 0x1a0);
        // over a device's value; the device still gets the write
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 1);
        assert!(b.read(0x2004_3044, Width::B4).is_err());
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 0x1_0001);
        assert_eq!(b.read(0x2004_3002, Width::B2).unwrap(), 1);
        b.write(0x2004_3000, Width::B4, 4).unwrap();
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 0x1_0005);
        b.write(0x2004_3000, Width::B4, 0x1_0000).unwrap();
        b.write(0x2004_3000, Width::B4, 4).unwrap();
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 5);
        // an untraced read is refused but leaves nothing
        assert!(b.read_untraced(0x2004_3044, Width::B4).is_err());
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 5);
        // the kept bits are in the snapshot (the backing store)
        assert!(b.read(0x2004_30F0, Width::B4).is_err());
        let mut snap = Vec::new();
        b.snapshot(&mut snap).unwrap();
        b.write(0x2004_3000, Width::B4, 0x1_0004).unwrap();
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 0x1_0005);
        b.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(b.read(0x2004_3000, Width::B4).unwrap(), 0x1_0005);
    }

    /// PRM Table 4-33: `BP_CFG.CLRBP` (bit 0) is R0/W, a write-one action: the rest of the
    /// register is kept, the bit reads 0, and the write is traced as the core made it.
    #[test]
    fn bp_cfg_clrbp_reads_0() {
        let (mut b, log) = bus();
        b.write(0x1fc0_a000, Width::B4, 0x0277_8001).unwrap();
        assert_eq!(b.read(0x1fc0_a000, Width::B4).unwrap(), 0x0277_8000);
        assert_eq!(log.borrow()[0], "w 1fc0a000/4=2778001");
        b.write(0x1fc0_a004, Width::B4, 1).unwrap();
        assert_eq!(b.read(0x1fc0_a004, Width::B4).unwrap(), 1, "only BP_CFG");
    }

    /// `BusError`: an unclaimed system MMR reads 0, keeps no write, and each access notifies
    /// the target; core MMR space keeps the backing store; the snapshot keeps the policy for a
    /// bus built with it.
    #[test]
    fn bus_error_policy_raises_and_stores_nothing() {
        let (mut b, log) = bus();
        let sec = b
            .add_device(Box::new(Echo {
                base: 0x2004_3000,
                last: 0,
            }))
            .unwrap();
        let policy = UnmappedMmr::BusError { sec, token: 42 };
        b.set_unmapped_mmr(policy);
        b.write(0x2000_0100, Width::B4, 5).unwrap();
        assert_eq!(
            b.read(0x2000_0100, Width::B4).unwrap(),
            0,
            "the write went nowhere"
        );
        let lines: Vec<String> = log.borrow().clone();
        assert_eq!(
            lines,
            [
                "w 20000100/4=5",
                "bus error 20000100",
                "echo notified 42",
                "bus error 20000100",
                "echo notified 42",
                "r 20000100/4=0"
            ]
        );
        b.write(0x1fc0_2000, Width::B4, 9).unwrap();
        assert_eq!(b.read(0x1fc0_2000, Width::B4).unwrap(), 9, "core MMR space");
        let mut v = Vec::new();
        b.snapshot(&mut v).unwrap();
        let (mut c, _) = bus();
        c.add_device(Box::new(Echo {
            base: 0x2004_3000,
            last: 0,
        }))
        .unwrap();
        assert!(c.restore(&mut v.as_slice()).is_err(), "not built with it");
        c.set_unmapped_mmr(policy);
        c.restore(&mut v.as_slice()).unwrap();
        assert_eq!(c.unmapped_mmr(), policy);
    }

    #[test]
    fn mmr_backing_masks_and_policy() {
        let (mut b, log) = bus();
        assert_eq!(b.read(0x2000_0004, Width::B4).unwrap(), 0);
        b.read_or(0x2000_0004, 0x100);
        b.mmr_init(0x2000_0008, 5);
        assert_eq!(b.read(0x2000_0004, Width::B4).unwrap(), 0x100);
        assert_eq!(b.read(0x2000_0008, Width::B4).unwrap(), 5);
        b.write(0x2000_0004, Width::B4, 0x800).unwrap();
        assert_eq!(b.read(0x2000_0004, Width::B4).unwrap(), 0x900);
        b.read_and(0x2000_0004, !0x800);
        assert_eq!(b.read(0x2000_0004, Width::B4).unwrap(), 0x100);
        // narrow accesses hit the same bytes
        b.write(0x200d_0006, Width::B2, 0x1234).unwrap();
        assert_eq!(b.read(0x200d_0007, Width::B1).unwrap(), 0x12);
        assert_eq!(b.read(0x200d_0004, Width::B4).unwrap(), 0x1234_0000);
        assert_eq!(
            b.read(0x2000_0002, Width::B4),
            Err(BusFault::Misaligned {
                addr: 0x2000_0002,
                width: Width::B4
            })
        );
        assert_eq!(
            log.borrow().as_slice(),
            &[
                "r 20000004/4=0",
                "r 20000004/4=100",
                "r 20000008/4=5",
                "w 20000004/4=800",
                "r 20000004/4=900",
                "r 20000004/4=100",
                "w 200d0006/2=1234",
                "r 200d0007/1=12",
                "r 200d0004/4=12340000",
            ]
        );
        b.set_unmapped_mmr(UnmappedMmr::Fault);
        assert_eq!(
            b.read(0x2000_0004, Width::B4),
            Err(BusFault::UnmappedMmr { addr: 0x2000_0004 })
        );
        assert_eq!(
            b.write(0x2000_0004, Width::B4, 1),
            Err(BusFault::UnmappedMmr { addr: 0x2000_0004 })
        );
        assert_eq!(log.borrow().len(), 9, "faulting accesses are not logged");
    }

    #[test]
    fn the_backing_audit_counts_unclaimed_and_device_left_accesses() {
        let (mut b, _log) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2005_5000,
            last: 0,
        }))
        .unwrap();
        b.read(0x2000_0004, Width::B4).unwrap();
        assert!(b.backing_audit().is_empty(), "off by default");
        b.set_backing_audit(true);
        b.write(0x2005_5000, Width::B4, 7).unwrap(); // modelled
        b.read(0x2005_5000, Width::B4).unwrap();
        b.write(0x2005_5004, Width::B4, 9).unwrap(); // claimed, left to the backing store
        b.read(0x2005_5004, Width::B4).unwrap();
        b.read(0x2000_0004, Width::B4).unwrap(); // unclaimed
        b.read(0x2000_0004, Width::B4).unwrap();
        assert_eq!(
            b.backing_audit(),
            [(0x2000_0004, 2, 0), (0x2005_5004, 1, 1)]
        );
        assert_eq!(b.claimant(0x2005_5004), Some(DeviceId(0)));
        assert_eq!(b.claimant(0x2000_0004), None);
        b.set_backing_audit(false);
        assert!(b.backing_audit().is_empty());
    }

    #[test]
    fn device_dispatch_hook_order_and_notifications() {
        let (mut b, log) = bus();
        let id = b
            .add_device(Box::new(Echo {
                base: 0x2005_5000,
                last: 0,
            }))
            .unwrap();
        assert_eq!(id, DeviceId(0));
        b.write(0x2005_5000, Width::B4, 7).unwrap();
        assert_eq!(b.read(0x2005_5000, Width::B4).unwrap(), 8);
        // the second register falls back to the backing store
        b.write(0x2005_5004, Width::B4, 9).unwrap();
        assert_eq!(b.read(0x2005_5004, Width::B4).unwrap(), 9);
        assert_eq!(
            log.borrow().as_slice(),
            &[
                "w 20055000/4=7",
                "echo after-write",
                "echo notified 42",
                "echo before-read",
                "r 20055000/4=8",
                "w 20055004/4=9",
                "echo after-write",
                "r 20055004/4=9",
            ]
        );
        assert_eq!(
            b.poll_irq(),
            Some(IrqLines {
                level: 1 << 11,
                rose: 1 << 11
            })
        );
        assert_eq!(b.poll_irq(), None);
        assert!(!b.irq_dirty());
        // claims are checked
        let e = b
            .add_device(Box::new(Echo {
                base: 0x2005_5008,
                last: 0,
            }))
            .unwrap_err();
        assert!(matches!(e, BusError::ClaimOverlap { .. }), "{e}");
        let e = b
            .add_device(Box::new(Echo {
                base: 0x1180_0000,
                last: 0,
            }))
            .unwrap_err();
        assert!(matches!(e, BusError::ClaimOutsideMmr { .. }), "{e}");
        let e = b
            .add_device(Box::new(Echo {
                base: 0x2fff_fff8,
                last: 0,
            }))
            .unwrap_err();
        assert!(matches!(e, BusError::ClaimOutsideMmr { .. }), "{e}");
        // a window with no device faults; one with a device that answers Backing faults too
        assert_eq!(
            b.read(0x4000_0000, Width::B4),
            Err(BusFault::Unmapped { addr: 0x4000_0000 })
        );
    }

    /// [`DeviceCtx::ram_read_row`] and [`DeviceCtx::ram_write_row`] against one `ram_read` or
    /// `ram_write` for each element: random element sizes, steps (packed, strided, backward,
    /// zero, wrapping) and lengths, near the ends of the regions, in ROM, MMR space and holes;
    /// plain, with the data cache model and with the DMA record. The bytes, the memory, the
    /// record for the core, the DDR count and what each watcher saw are the same.
    #[test]
    fn rows_equal_single_elements() {
        let mut s = 0xbb67_ae85_84ca_a73bu64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let fill: Vec<u8> = (0..0x1000u32).map(|i| (i * 167 + 13) as u8).collect();
        let edges = [
            0x0400_0000u32,
            0x0408_0000,
            0x0800_0000,
            0x1180_0000,
            0x1180_8000,
            0x1190_0000,
            0x11a1_0000,
            0x2000_0000,
            0x8000_0000,
            0x8000_1000,
            0,
        ];
        for watch in 0..3 {
            let mk = || {
                let (mut b, _) = bus();
                b.add_device(Box::new(Echo {
                    base: 0x2004_3000,
                    last: 0,
                }))
                .unwrap();
                for a in [0x0400_0000, 0x1180_0000, 0x1180_7000, 0x8000_0000] {
                    b.load(a, &fill).unwrap();
                }
                match watch {
                    1 => b.set_dcache(crate::dcache::DcacheConfig {
                        contents: true,
                        check: true,
                        ..Default::default()
                    }),
                    2 => b.record_dma(true),
                    _ => {}
                }
                b
            };
            let (mut rows, mut single) = (mk(), mk());
            let mut whole = 0;
            let mut before = 0u32;
            for round in 0..8000 {
                let elem = 1usize << (rnd() % 6);
                let n = 1 + (rnd() % 20) as usize;
                let step = match rnd() % 8 {
                    0..=2 => elem as u32,
                    3 => (elem as u32).wrapping_neg(),
                    4 => 0,
                    5 => 0x100,
                    6 => rnd() as u32 % 64,
                    _ => rnd() as u32,
                };
                let addr = match rnd() % 4 {
                    // a row that grows into the one before, whose range its first element
                    // alone does not touch
                    0 => before.wrapping_sub(rnd() as u32 % (n * elem) as u32),
                    _ => edges[(rnd() % edges.len() as u64) as usize]
                        .wrapping_add(rnd() as u32 % 0x400)
                        .wrapping_sub(0x200),
                };
                before = addr;
                let what =
                    format!("watch {watch} round {round}: {n} of {elem} at {addr:08x} by {step:x}");
                if rnd() & 1 == 0 {
                    // what the buffer held must not show through
                    let mut x = vec![0xa5; n * elem];
                    let mut y = x.clone();
                    rows.with_device(DeviceId(0), |_, ctx| {
                        ctx.ram_read_row(addr, step, elem, &mut x)
                    });
                    single.with_device(DeviceId(0), |_, ctx| {
                        for (k, e) in y.chunks_mut(elem).enumerate() {
                            let a = addr.wrapping_add((k as u32).wrapping_mul(step));
                            if ctx.ram_read(a, e).is_err() {
                                e.fill(0);
                            }
                        }
                    });
                    assert_eq!(x, y, "{what}");
                    whole += u32::from(rows.shared.mem.read_row(addr, step, elem, &mut x));
                } else {
                    let data: Vec<u8> = (0..n * elem).map(|_| rnd() as u8).collect();
                    let touched = rows.shared.touched.get();
                    rows.with_device(DeviceId(0), |_, ctx| {
                        ctx.ram_write_row(addr, step, elem, &data)
                    });
                    assert_ne!(rows.shared.touched.get(), touched, "{what}");
                    single.with_device(DeviceId(0), |_, ctx| {
                        for (k, e) in data.chunks(elem).enumerate() {
                            let a = addr.wrapping_add((k as u32).wrapping_mul(step));
                            let _ = ctx.ram_write(a, e);
                        }
                    });
                }
                assert_eq!(
                    rows.shared.mem.ram_writes, single.shared.mem.ram_writes,
                    "{what}"
                );
                if rnd() % 4 == 0 {
                    assert_eq!(rows.take_ddr_dma_bytes(), single.take_ddr_dma_bytes());
                    rows.shared.mem.ram_writes.clear();
                    single.shared.mem.ram_writes.clear();
                }
                if round % 500 == 499 {
                    let state = |b: &SystemBus| {
                        let mut v = Vec::new();
                        b.snapshot(&mut v).unwrap();
                        v
                    };
                    assert!(state(&rows) == state(&single), "{what}");
                    assert_eq!(rows.dma_ranges(), single.dma_ranges(), "{what}");
                    let seen = |b: &SystemBus| b.dcache_model().map(|d| d.stats());
                    assert_eq!(seen(&rows), seen(&single), "{what}");
                }
            }
            assert!(whole > 1000, "{whole} rows inside one region");
        }
    }

    #[test]
    fn dma_ranges_join_where_they_touch() {
        let mut d = DmaRanges::default();
        d.note(0x100, 0);
        // a run of words, a second run between two of the first, and many far apart
        for k in 0..64 {
            d.note(0x100 + 4 * k, 4);
            d.note(0x1000 + 8 * k, 8);
        }
        for k in 0..10_000 {
            d.note(0x8000_0000 + (k * 7919 % 5000) * 64, 32);
        }
        d.merge();
        assert_eq!(d.ranges[..2], [(0x100, 0x200), (0x1000, 0x1200)]);
        assert_eq!(d.ranges.len(), 5002);
        assert!(d.ranges.windows(2).all(|w| w[0].1 < w[1].0));
    }

    /// A device whose notification handler posts to another device: the nested post is
    /// delivered before the sibling posted beside it (call nesting, as the reference sequences its
    /// model), and the chain shows in the log in that order.
    struct Chain {
        base: u32,
        next: Option<DeviceId>,
    }

    impl Device for Chain {
        fn name(&self) -> &str {
            "chain"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(self.base, 0x10)]
        }
        fn write(&mut self, ctx: &mut DeviceCtx<'_>, _a: u32, _w: Width, _v: u64) -> MmrWrite {
            ctx.log("root");
            if let Some(n) = self.next {
                ctx.notify(n, 1);
            }
            ctx.notify(ctx.device_id(), 2);
            MmrWrite::Handled
        }
        fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
            ctx.log_fmt(format_args!("chain{} got {token}", ctx.device_id().0));
            if token == 1 {
                if let Some(n) = self.next {
                    ctx.notify(n, 3);
                }
            }
        }
        fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn notifications_are_delivered_depth_first() {
        let (mut b, log) = bus();
        b.add_device(Box::new(Chain {
            base: 0x2004_3000,
            next: Some(DeviceId(1)),
        }))
        .unwrap();
        b.add_device(Box::new(Chain {
            base: 0x2004_3100,
            next: Some(DeviceId(2)),
        }))
        .unwrap();
        b.add_device(Box::new(Chain {
            base: 0x2004_3200,
            next: None,
        }))
        .unwrap();
        b.write(0x2004_3000, Width::B4, 1).unwrap();
        assert_eq!(
            *log.borrow(),
            [
                "w 20043000/4=1",
                "root",
                "chain1 got 1",
                "chain2 got 3",
                "chain0 got 2",
            ]
        );
    }

    /// The RAM write log hands a core that keeps its own RAM every outside write in order,
    /// once; mirrored core stores are not in it.
    #[test]
    fn ram_write_log_drains_once_in_order() {
        let (mut b, _) = bus();
        let mut got = Vec::new();
        b.drain_ram_writes(&mut |a, d| got.push((a, d.to_vec())));
        assert!(got.is_empty(), "off by default");
        b.set_ram_write_log(true);
        b.write(0x1180_0010, Width::B4, 0x0403_0201).unwrap();
        b.mirror_store(0x1180_0020, Width::B2, 0x5566).unwrap();
        b.write_untraced(0x1190_0000, Width::B1, 9).unwrap();
        b.drain_ram_writes(&mut |a, d| got.push((a, d.to_vec())));
        assert_eq!(
            got,
            [(0x1180_0010, vec![1, 2, 3, 4]), (0x1190_0000, vec![9])]
        );
        got.clear();
        b.drain_ram_writes(&mut |a, d| got.push((a, d.to_vec())));
        assert!(got.is_empty());
        assert_eq!(b.memory(0x1180_0020, 2).unwrap(), &[0x66, 0x55]);
        assert_eq!(
            b.mirror_store(0x0400_0000, Width::B1, 0),
            Err(BusFault::Unmapped { addr: 0x0400_0000 })
        );
    }

    #[test]
    fn snapshot_round_trip() {
        let (mut b, _) = bus();
        b.add_device(Box::new(Echo {
            base: 0x2005_5000,
            last: 0,
        }))
        .unwrap();
        b.write(0x2005_5000, Width::B4, 3).unwrap();
        b.write(0x2000_0010, Width::B4, 0x55).unwrap();
        b.write(0x1190_0000, Width::B4, 0x1234_5678).unwrap();
        b.read_or(0x2000_0020, 1);
        b.timeline_mut().schedule_at(500, CoreId(0), DeviceId(0), 9);
        let mut s = Vec::new();
        b.snapshot(&mut s).unwrap();
        let mut c = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        c.add_device(Box::new(Echo {
            base: 0x2005_5000,
            last: 0,
        }))
        .unwrap();
        c.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        c.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        assert_eq!(c.read(0x2005_5000, Width::B4).unwrap(), 4);
        assert_eq!(c.read(0x1190_0000, Width::B4).unwrap(), 0x1234_5678);
        assert_eq!(c.timeline().peek_due(), Some(500));
        assert_eq!(c.poll_irq().map(|l| l.level), Some(1 << 11));
        // a bus with a different device set refuses
        let mut d = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        assert!(d.restore(&mut s.as_slice()).is_err());
    }

    /// A device whose state is the backing store alone.
    struct Plain;

    impl Device for Plain {
        fn name(&self) -> &str {
            "plain"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(0x2006_c000, 0x10)]
        }
        fn snapshot(&self, _: &mut dyn Write) -> std::io::Result<()> {
            panic!("a stateless device is not saved")
        }
        fn restore(&mut self, _: &mut dyn Read) -> std::io::Result<()> {
            panic!("a stateless device is not restored")
        }
        fn stateless(&self) -> bool {
            true
        }
    }

    /// A stateless device is left out of the snapshot: a bus that gains one writes the bytes it
    /// wrote without it and restores a snapshot taken without it, and the backing store it
    /// answers from goes with the bus.
    #[test]
    fn stateless_devices_keep_the_snapshot_format() {
        let snap = |b: &SystemBus| {
            let mut s = Vec::new();
            b.snapshot(&mut s).unwrap();
            s
        };
        let mut without = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        without.write(0x2006_c004, Width::B4, 7).unwrap();
        let mut with = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        with.add_device(Box::new(Plain)).unwrap();
        with.write(0x2006_c004, Width::B4, 7).unwrap();
        assert_eq!(snap(&with), snap(&without));
        let old = snap(&without);
        with.write(0x2006_c004, Width::B4, 9).unwrap();
        with.restore(&mut old.as_slice()).unwrap();
        assert_eq!(with.read(0x2006_c004, Width::B4).unwrap(), 7);
    }

    /// Streams `last` bytes of DDR over the next 1000 ns at every write.
    struct Streamer;

    impl Device for Streamer {
        fn name(&self) -> &str {
            "streamer"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(0x2005_5000, 0x10)]
        }
        fn write(&mut self, ctx: &mut DeviceCtx<'_>, _: u32, _: Width, v: u64) -> MmrWrite {
            ctx.ddr_stream(v, ctx.now_ns() + 1000);
            MmrWrite::Handled
        }
        fn snapshot(&self, _: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A paced DMA stream goes on after a restore; a restore to a state without one, and a
    /// reset, end it; a state without one has the snapshot it always had.
    #[test]
    fn ddr_streams_are_state() {
        let new = || {
            let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
            b.add_device(Box::new(Streamer)).unwrap();
            b
        };
        let snap = |b: &SystemBus| {
            let mut s = Vec::new();
            b.snapshot(&mut s).unwrap();
            s
        };
        let mut b = new();
        let none = snap(&b);
        b.write(0x2005_5000, Width::B4, 4000).unwrap();
        assert_eq!(b.ddr_stream_rate(1), 4000);
        let one = snap(&b);
        // the policy byte's flag, then a count and one stream at the end
        assert_eq!(none[9], 0);
        assert_eq!(one[9], DDR_STREAMS);
        assert_eq!(one.len(), none.len() + 4 + 24);

        let mut c = new();
        c.restore(&mut one.as_slice()).unwrap();
        assert_eq!(c.ddr_stream_rate(1), 4000, "goes on");
        assert_eq!(snap(&c), one);
        c.restore(&mut none.as_slice()).unwrap();
        assert_eq!(c.ddr_stream_rate(1), 0, "the restored state has none");
        assert_eq!(snap(&c), none);
        b.reset_devices();
        assert_eq!(b.ddr_stream_rate(1), 0, "reset");
        assert_eq!(snap(&b), none);
    }
}
