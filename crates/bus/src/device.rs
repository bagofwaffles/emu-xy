//! The peripheral interface: what a device model implements ([`Device`]) and what it may do
//! from inside a callback ([`DeviceCtx`]).

use crate::system::Shared;
use crate::timeline::EventHandle;
use crate::CoreId;
use cpu_api::{BusFault, Ivg, MmrEvent, Width};
use std::io::{Read, Write};

/// A device's index on its bus, in registration order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DeviceId(pub u16);

/// A half-open address range `[start, start + len)` a device claims: MMR registers inside the
/// MMR regions, or a memory window inside a `Window` region. A claim may not cross regions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// First address.
    pub start: u32,
    /// Length in bytes.
    pub len: u32,
}

impl Range {
    /// A range.
    pub const fn new(start: u32, len: u32) -> Range {
        Range { start, len }
    }

    /// One past the last address.
    pub const fn end(&self) -> u64 {
        self.start as u64 + self.len as u64
    }

    /// Whether `addr` is inside.
    pub const fn contains(&self, addr: u32) -> bool {
        addr >= self.start && (addr as u64) < self.end()
    }
}

/// A device's answer to an MMR read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmrRead {
    /// This value (masked to the width by the bus).
    Value(u64),
    /// Not modelled: return the backing store (what was last written, the `mmr_init` value, or
    /// 0, with the `read_or`/`read_and` masks applied). For a window claim this faults.
    Backing,
}

/// A device's answer to an MMR write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmrWrite {
    /// The device consumed the value; the backing store is not touched.
    Handled,
    /// Also store the value in the backing store so an unmodelled read returns it. A device
    /// that models a register's side effect but keeps no copy of its value returns this.
    Backing,
}

/// A peripheral model. One instance per peripheral per bus; see `docs/interfaces.md` for the
/// rules (determinism, no host time, no direct access to other devices, provenance comments).
pub trait Device {
    /// A short lowercase name (`sec`, `dma`, `spi2`), used in snapshots and errors.
    fn name(&self) -> &str;

    /// The address ranges this device answers for. Read once at registration.
    fn claims(&self) -> Vec<Range>;

    /// Hardware reset. The default does nothing.
    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        let _ = ctx;
    }

    /// A read of `width` at `addr` (inside one of the claims). Called before the trace line is
    /// written, so lines the device logs come before the `r` line, as in the reference boot
    /// emulator.
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let _ = (ctx, addr, width);
        MmrRead::Backing
    }

    /// A write of `width` at `addr`. Called after the `w` trace line is written.
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let _ = (ctx, addr, width, value);
        MmrWrite::Backing
    }

    /// A scheduled event came due. `token` is what the device passed to `schedule`.
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let _ = (ctx, token);
    }

    /// Another device posted a notification (see [`DeviceCtx::notify`]).
    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        let _ = (ctx, from, token);
    }

    /// Serialize all state that affects future behaviour. Event handles may be stored; they
    /// are plain values and the timeline is snapshotted beside the device.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;

    /// The inverse of `snapshot`, into an instance built the same way.
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;

    /// Whether the device keeps no state of its own: what it answers follows from its
    /// configuration and the MMR backing store, which the bus saves itself. Such a device is
    /// left out of the bus snapshot (its `snapshot` and `restore` are not called), so a board
    /// that gains one keeps its snapshot format and restores the snapshots taken before. The
    /// default is `false`.
    fn stateless(&self) -> bool {
        false
    }

    /// Whether a read of `addr` with `width` is *steady* (W1, `docs/wait-loops.md`): it changes
    /// no state (the device's own, state it shares with other devices, the bus's), does not
    /// read the time, and returns a value that only a write to the device or one of its events
    /// can change. A core may then skip repeating it inside one run, replaying only its trace
    /// event. A device opts in per register, citing the Hardware Reference section that says
    /// the read has no side effect and naming what the value follows; the default is `false`
    /// (no read is skipped). The bus also checks that the read acted through no `DeviceCtx`
    /// method, and with `EMU_XY_WAITLOOPS_VERIFY` that the device's snapshot is unchanged.
    fn steady_read(&self, addr: u32, width: Width) -> bool {
        let _ = (addr, width);
        false
    }
}

/// What a device may do inside a callback. Everything goes through here; a device holds no
/// reference to the bus, the timeline or another device.
pub struct DeviceCtx<'a> {
    pub(crate) core: CoreId,
    pub(crate) dev: DeviceId,
    pub(crate) shared: &'a mut Shared,
}

impl DeviceCtx<'_> {
    /// This bus's core.
    pub fn core(&self) -> CoreId {
        self.core
    }

    /// This device's id.
    pub fn device_id(&self) -> DeviceId {
        self.dev
    }

    /// The global time, ns. Inside a core's turn (an MMR access, and everything it triggers
    /// synchronously: notifications, the ROM model's accesses) this is the time the machine
    /// started the turn at plus the running core's progress, the cycles it reported through
    /// `Bus::elapse` at its clock, rounded down (a core runs ahead of devices within a quantum,
    /// so a device sees the time the core's cycle counter implies; `docs/interfaces.md`). In an
    /// event, a reset or outside a machine it is the timeline's time.
    pub fn now_ns(&self) -> u64 {
        self.shared.touch();
        self.shared.now()
    }

    /// Schedule an event for this device `delay_ns` from [`DeviceCtx::now_ns`] (inside a core's
    /// turn, the core's progress). Events fire at quantum ends, so one that falls due
    /// inside the running quantum fires at its end, after every event already due; delay 0
    /// fires in this quantum's event batch.
    pub fn schedule(&mut self, delay_ns: u64, token: u64) -> EventHandle {
        self.shared.touch();
        let due = self.shared.now().saturating_add(delay_ns);
        self.schedule_at(due, token)
    }

    /// Schedule an event at an absolute time (clamped to [`DeviceCtx::now_ns`]).
    pub fn schedule_at(&mut self, due_ns: u64, token: u64) -> EventHandle {
        self.shared.touch();
        let due = due_ns.max(self.shared.now());
        self.shared
            .timeline
            .schedule_at(due, self.core, self.dev, token)
    }

    /// Schedule an event for a device on **another core's bus** (or this one), `delay_ns`
    /// from now; it fires through that device's `event` with `token`, on the machine's
    /// timeline, in (due, registration) order like every other event. This is the one door
    /// between buses: a device that links two cores (the SPI bridge, the SPORT TDM link)
    /// carries its data in an object both sides share and uses this to tell the other
    /// side when the data is there, so cross-core ordering is a function of the timeline and
    /// the quantum, never of call nesting (`docs/devices/bridge.md`).
    pub fn schedule_for(
        &mut self,
        core: CoreId,
        device: DeviceId,
        delay_ns: u64,
        token: u64,
    ) -> EventHandle {
        self.shared.touch();
        let due = self.shared.now().saturating_add(delay_ns);
        self.shared.timeline.schedule_at(due, core, device, token)
    }

    /// Cancel an event; `false` if it already fired.
    pub fn cancel(&mut self, h: EventHandle) -> bool {
        self.shared.touch();
        self.shared.timeline.cancel(h)
    }

    /// Drive an interrupt line of this bus's core. The core sees it at its next poll (at the
    /// latest after the current MMR access, or at the start of its next quantum). The level is
    /// the line's state; a device asserting a pulse sets it and clears it, and the rising edge
    /// is remembered until the core polls, so the pulse latches in `ILAT` (the hardware's
    /// behaviour for an interrupt request shorter than the core's sampling).
    pub fn set_irq(&mut self, line: Ivg, asserted: bool) {
        self.shared.touch();
        let before = self.shared.irq_lines;
        if asserted {
            self.shared.irq_lines |= line.bit();
            if before & line.bit() == 0 {
                self.shared.irq_rose |= line.bit();
            }
        } else {
            self.shared.irq_lines &= !line.bit();
        }
        if self.shared.irq_lines != before {
            self.shared.irq_dirty = true;
        }
    }

    /// Whether a line is asserted.
    pub fn irq_asserted(&self, line: Ivg) -> bool {
        self.shared.irq_lines & line.bit() != 0
    }

    /// Post a notification to another device on this bus, delivered after the current
    /// callback returns, in posting order. The only way devices talk to each other.
    pub fn notify(&mut self, to: DeviceId, token: u64) {
        self.shared.touch();
        self.shared.outbox.push((self.dev, to, token));
    }

    /// Read bytes from a RAM or ROM region (a DMA source). Faults on MMR space, windows and
    /// holes; must not cross regions.
    pub fn ram_read(&self, addr: u32, buf: &mut [u8]) -> Result<(), BusFault> {
        self.count_ddr(addr, buf.len());
        self.note_dma(addr, buf.len());
        if let Some(dc) = self.shared.dcache.as_deref() {
            let now = self.shared.now();
            return dc
                .borrow_mut()
                .dma_read(&self.shared.mem, addr, buf, now, self.source());
        }
        self.shared.mem.read_bytes(addr, buf)
    }

    /// A row of a DMA source: the same as [`DeviceCtx::ram_read`] for each `elem` bytes of `buf`
    /// (a whole number of them, at least one), `step` bytes apart from `addr` on, an element that
    /// cannot be read as zeros. In one step where nothing watches the single reads (the data
    /// cache model, [`crate::SystemBus::record_dma`]) and the row lies in one region, so in DDR
    /// whole or not at all.
    pub fn ram_read_row(&self, addr: u32, step: u32, elem: usize, buf: &mut [u8]) {
        if !self.watched() && self.shared.mem.read_row(addr, step, elem, buf) {
            self.count_ddr(addr, buf.len());
            return;
        }
        let mut a = addr;
        for e in buf.chunks_exact_mut(elem) {
            if self.ram_read(a, e).is_err() {
                e.fill(0);
            }
            a = a.wrapping_add(step);
        }
    }

    /// Something follows the devices' single reads and writes of memory.
    fn watched(&self) -> bool {
        self.shared.dcache.is_some() || self.shared.dma_ranges.borrow().is_some()
    }

    /// The DDR bytes counted so far (`SystemBus::take_ddr_dma_bytes`), to give back to
    /// [`DeviceCtx::ddr_uncount`].
    pub fn ddr_mark(&self) -> u64 {
        self.shared.ddr_dma_bytes.get()
    }

    /// Leave the DDR bytes counted since `mark` ([`DeviceCtx::ddr_mark`], in the same callback)
    /// out of the count: a paced stream's, which the core's timing model takes at the stream's
    /// rate ([`DeviceCtx::ddr_stream`]), or bytes read that the hardware does not move then.
    pub fn ddr_uncount(&mut self, mark: u64) {
        let c = &self.shared.ddr_dma_bytes;
        c.set(c.get().min(mark));
    }

    /// A paced stream moves `bytes` in DDR from now until `end_ns`: the core's timing model
    /// takes them at the stream's rate while it runs (`SystemBus::ddr_stream_rate`). The device
    /// leaves them out of the burst count where it moves them ([`DeviceCtx::ddr_uncount`]).
    pub fn ddr_stream(&mut self, bytes: u64, end_ns: u64) {
        let now = self.shared.now();
        if end_ns > now && bytes > 0 {
            self.shared
                .ddr_streams
                .borrow_mut()
                .push((now, end_ns, bytes));
        }
    }

    /// Read the bytes the core sees (no DMA: a model's look at a table the firmware holds, for
    /// which the data cache model does not stand between). Same limits as `ram_read`.
    pub fn ram_peek(&self, addr: u32, buf: &mut [u8]) -> Result<(), BusFault> {
        self.count_ddr(addr, buf.len());
        self.shared.mem.read_bytes(addr, buf)
    }

    /// Names the DMA channel this device's next `ram_read`/`ram_write` belongs to, for the data
    /// cache checker's findings (`dcache.rs`); `u32::MAX` for none. Costs nothing else.
    pub fn set_dma_channel(&self, channel: u32) {
        self.shared.dma_channel.set(channel);
    }

    fn source(&self) -> crate::dcache::Source {
        crate::dcache::Source {
            dev: self.dev.0,
            channel: self.shared.dma_channel.get(),
        }
    }

    /// DMA traffic in DDR, for the core's timing model (`SystemBus::take_ddr_dma_bytes`).
    fn count_ddr(&self, addr: u32, len: usize) {
        if (0x8000_0000..=0x9fff_ffff).contains(&addr) {
            let c = &self.shared.ddr_dma_bytes;
            c.set(c.get().wrapping_add(len as u64));
        }
    }

    /// The memory a DMA moved data in, for a report that asked ([`crate::SystemBus::record_dma`]).
    fn note_dma(&self, addr: u32, len: usize) {
        if let Some(d) = self.shared.dma_ranges.borrow_mut().as_deref_mut() {
            d.note(addr, len);
        }
    }

    /// Write bytes to a RAM region (a DMA destination). Same limits as `ram_read`.
    pub fn ram_write(&mut self, addr: u32, data: &[u8]) -> Result<(), BusFault> {
        self.shared.touch();
        self.count_ddr(addr, data.len());
        self.note_dma(addr, data.len());
        if let Some(dc) = self.shared.dcache.as_deref() {
            let now = self.shared.now();
            let src = self.source();
            return dc
                .borrow_mut()
                .dma_write(&mut self.shared.mem, addr, data, now, src);
        }
        self.shared.mem.write_bytes(addr, data)
    }

    /// A row of a DMA destination: the same as [`DeviceCtx::ram_write`] for each `elem` bytes of
    /// `data` (a whole number of them, at least one), `step` bytes apart from `addr` on, an
    /// element that cannot be written dropped. One copy for packed elements, as
    /// [`DeviceCtx::ram_read_row`].
    pub fn ram_write_row(&mut self, addr: u32, step: u32, elem: usize, data: &[u8]) {
        if step as usize == elem && !self.watched() && self.shared.mem.write_run(addr, data, elem) {
            self.shared.touch();
            self.count_ddr(addr, data.len());
            return;
        }
        let mut a = addr;
        for e in data.chunks_exact(elem) {
            let _ = self.ram_write(a, e);
            a = a.wrapping_add(step);
        }
    }

    /// A model line on the MMR trace (`dma3 done`, `timer0 tick`, ...), in the reference's words so
    /// the logs compare. Goes to the bus's MMR hook, in order with the `r`/`w` lines.
    pub fn log(&mut self, line: &str) {
        self.shared.touch();
        if let Some(h) = self.shared.hook.as_mut() {
            h(&MmrEvent::Line(line));
        }
    }

    /// [`DeviceCtx::log`] of a formatted line, formatted only when a hook is installed and
    /// into a buffer the bus keeps, so that a line costs no allocation.
    #[inline]
    pub fn log_fmt(&mut self, args: std::fmt::Arguments<'_>) {
        self.shared.touch();
        let sh = &mut *self.shared;
        if let Some(h) = sh.hook.as_mut() {
            sh.line_buf.clear();
            let _ = std::fmt::Write::write_fmt(&mut sh.line_buf, args);
            h(&MmrEvent::Line(&sh.line_buf));
        }
    }

    /// Read a word from the MMR backing store (another register's last-written value, as
    /// the reference's `memWord` does for registers it does not model).
    #[inline]
    pub fn backing_u32(&self, addr: u32) -> u32 {
        self.shared.backing_read(addr, Width::B4) as u32
    }

    /// Write a word to the MMR backing store.
    #[inline]
    pub fn set_backing_u32(&mut self, addr: u32, value: u32) {
        self.shared.touch();
        self.shared.backing_write(addr, Width::B4, u64::from(value));
    }
}
