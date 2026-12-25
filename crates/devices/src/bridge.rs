//! The inter-core link's plumbing: the shared object the master's SPI0 and the slave's SPI2
//! exchange words through ([`SpiLink`]), the device that mirrors one core's GPIO outputs onto
//! the other core's inputs ([`PinMirror`]), and the adaptor that lets the slave's boot ROM
//! model (`rom::SlaveLink`) read the master's boot stream from the same link ([`RomLink`]).
//! The SPI controller itself is [`crate::spi`]; the design is in `docs/devices/bridge.md`.
//!
//! Why a shared object: devices on different buses cannot reach each other through `DeviceCtx`. The
//! link is an `Rc<RefCell<_>>` both controllers hold; a controller touches it only inside its own
//! callback, and tells the other side when something changed with `DeviceCtx::schedule_for` (an
//! event on the machine's timeline for the other core's device). Every cross-core effect therefore
//! happens at an event time, ordered by (due, registration) like everything else, and a run is a
//! function of the inputs and the quantum (`docs/timing_model.md`). Which side snapshots the link
//! is fixed at construction so a machine snapshot holds it exactly once.
//!
//! Observed wiring (the firmware's `spi_bridge_bfm.cpp`/`spi_bridge_bfs.cpp`, the reference boot
//! emulator's `[bridge]` header):
//! - the master's PC11 output is the chip select; the slave reads it on PB15 and starts a
//!   transfer only while it is high ("master ready");
//! - the slave's PA4 is its ready line, read by the master on PA6 (low = ready). The slave drives
//!   it high as a GPIO, and hands the pin to SPI2 (`PORTA_FER_SET`) while a transfer is armed,
//!   taking it back (`PORTA_FER_CLR`) when the transfer ends. While SPI2 owns the pin the master
//!   sees it low (the reference: PA6 falls when the slave arms and rises when it is done). That
//!   level is SPI2's flow-control output `SPI_RDY` whenever SPI2 drives one (`CTL` FCEN on an
//!   enabled slave, HRM p. 29-9, Table 29-17) and PA4's `PORT_MUX` selects `SPI2_RDY`
//!   ([`PinMirror::with_spi_rdy`], [`SlaveFc`]); high while PA4 is routed to `SPI2_RDY` and SPI2
//!   is disabled (the pin undriven; measured on a unit), after [`UNDRIVEN_RISE_NS`]; otherwise the
//!   observed low (`bridge.md`, assumption 1);
//! - the slave's PB2 is the attention line, read by the master on PC5 (low = a finished
//!   asynchronous request waits for a `GetAsyncStatus` poll).

use crate::gpio::{self, decode_pin_token, Gpio};
use crate::spi0::Spi0Peer;
use bus::{CoreId, Device, DeviceCtx, DeviceId, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Bus;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// The word queues between the two SPI controllers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpiLink {
    /// Words the master clocked out that the slave controller has not taken yet.
    m2s: VecDeque<u32>,
    /// Words the slave controller supplied for the master's next clocks.
    s2m: VecDeque<u32>,
    /// The master's bytes while the slave's boot ROM is the receiver.
    boot_rx: VecDeque<u8>,
    /// Whether the boot ROM is the receiver (until the slave's firmware enables SPI2).
    boot_sink: bool,
    /// Whether the slave controller is enabled (its idle answer is 0 then, `ff` otherwise).
    slave_enabled: bool,
    /// Words moved master to slave, slave to master.
    pub words_m2s: u64,
    pub words_s2m: u64,
    /// Whether the master controller has a burst on the timeline (the board's
    /// fine-window policy reads it). Not in the link's snapshot: the master's restore sets it
    /// from its own `burst`, which is.
    burst_pending: bool,
    /// Whether the master controller holds back a transfer it would start as soon as the slave's
    /// flow control lets it. Not state: a restore takes it to.
    master_waits: bool,
    /// The slave controller's `SPI_RDY` output while it drives one (EN, slave, `CTL.FCEN`),
    /// published by the slave after every change of its FIFOs or control. Snapshotted by the slave
    /// controller after the link (`snapshot_fc`), not in `SPIL`.
    slave_fc: Option<SlaveFc>,
    /// Whether the ready wire carries that output now (the slave's ready pin handed to SPI2 and
    /// multiplexed to `SPI2_RDY`), as the pin mirror last derived it.
    rdy_wired: bool,
    /// The master controller that stopped at the slave's flow-control budget, to be woken when the
    /// slave publishes room again.
    fc_waiter: Option<(CoreId, DeviceId)>,
}

/// The slave controller's flow-control output (HRM p. 29-9, "Flow Control"; `CTL` FCEN, FCCH,
/// FCPL, FCWM, Table 29-17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlaveFc {
    /// The `SPI_RDY` pin level the slave drives (FCPL applied: deasserted is high when FCPL is
    /// 0).
    pub high: bool,
    /// Whether that level is the deasserted one.
    pub deasserted: bool,
    /// Words the master may clock, from the slave's FIFO state now, before the watermark is
    /// met and the output deasserts; `None` when a running DMA keeps the FIFO off the
    /// watermark (the model's assumption, `spi.md`).
    pub budget: Option<u32>,
}

/// The link, shared by both controllers and the board.
pub type SpiLinkHandle = Rc<RefCell<SpiLink>>;

impl SpiLink {
    /// A link with the boot ROM as the slave-side receiver.
    pub fn new() -> SpiLinkHandle {
        Rc::new(RefCell::new(SpiLink {
            boot_sink: true,
            ..SpiLink::default()
        }))
    }

    /// Whether the boot ROM receives.
    pub fn boot_sink(&self) -> bool {
        self.boot_sink
    }

    /// Route the master's words to the boot ROM (`true`) or the slave controller.
    pub fn set_boot_sink(&mut self, on: bool) {
        self.boot_sink = on;
    }

    /// Whether the slave controller is enabled (`CTL.EN`).
    pub fn slave_enabled(&self) -> bool {
        self.slave_enabled
    }

    /// The slave controller's enable.
    pub fn set_slave_enabled(&mut self, on: bool) {
        self.slave_enabled = on;
    }

    /// What the master reads when the slave has nothing queued: `ff..` while the slave's
    /// SPI is off or the ROM is booting (an undriven line; `// observed:` the master's boot
    /// stream expects `0xFF`, `rom::link::IDLE_ANSWER`), else 0 (`// observed:` the slave's
    /// bridge preloads a zero word, and the reference's reply model pads with zeros).
    pub fn idle_word(&self) -> u32 {
        if self.boot_sink || !self.slave_enabled {
            0xffff_ffff
        } else {
            0
        }
    }

    /// The master clocked `words` out, `bytes` wide each.
    pub fn push_m2s(&mut self, words: &[u32], bytes: u8) {
        self.words_m2s += words.len() as u64;
        if self.boot_sink {
            for &w in words {
                for k in 0..bytes {
                    self.boot_rx.push_back((w >> (8 * k)) as u8);
                }
            }
        } else {
            self.m2s.extend(words);
        }
    }

    /// The master clocked `n` words in: the slave's queued words, then the idle word.
    /// Returns the words and how many came from the slave.
    pub fn take_s2m(&mut self, n: usize) -> (Vec<u32>, usize) {
        let mut v = Vec::with_capacity(n);
        let taken = self.take_s2m_into(n, &mut v);
        (v, taken)
    }

    /// [`SpiLink::take_s2m`], the words added to `v`.
    pub fn take_s2m_into(&mut self, n: usize, v: &mut Vec<u32>) -> usize {
        let mut taken = 0;
        for _ in 0..n {
            match self.s2m.pop_front() {
                Some(w) => {
                    v.push(w);
                    taken += 1;
                }
                None => v.push(self.idle_word()),
            }
        }
        self.words_s2m += taken as u64;
        taken
    }

    /// Words the slave supplied that are still queued.
    pub fn s2m_len(&self) -> usize {
        self.s2m.len()
    }

    /// The slave queues words for the master's clocks.
    pub fn supply_s2m(&mut self, words: impl IntoIterator<Item = u32>) {
        self.s2m.extend(words);
    }

    /// The slave withdraws what it queued (its transmit side was disabled).
    pub fn flush_s2m(&mut self) {
        self.s2m.clear();
    }

    /// The slave takes up to `n` of the master's words.
    pub fn take_m2s(&mut self, n: usize) -> Vec<u32> {
        let mut v = Vec::new();
        self.take_m2s_into(n, &mut v);
        v
    }

    /// [`SpiLink::take_m2s`], the words added to `v`.
    pub fn take_m2s_into(&mut self, n: usize, v: &mut Vec<u32>) {
        let k = n.min(self.m2s.len());
        v.extend(self.m2s.drain(..k));
    }

    /// Whether the master controller has a burst in flight (scheduled, not yet complete).
    pub fn burst_pending(&self) -> bool {
        self.burst_pending
    }

    /// The master controller's burst started (`true`) or completed.
    pub fn set_burst_pending(&mut self, on: bool) {
        self.burst_pending = on;
    }

    /// Whether the slave's flow control letting the master go on would start a transfer.
    pub fn master_waits(&self) -> bool {
        self.master_waits
    }

    /// The master controller's flow control holds a transfer back (`true`), or none.
    pub fn set_master_waits(&mut self, on: bool) {
        self.master_waits = on;
    }

    /// Words the master clocked that the slave controller has not taken yet.
    pub fn m2s_len(&self) -> usize {
        self.m2s.len()
    }

    /// The slave controller's flow-control output, `None` while it drives none.
    pub fn slave_fc(&self) -> Option<SlaveFc> {
        self.slave_fc
    }

    /// The slave controller publishes its flow-control output.
    pub fn set_slave_fc(&mut self, fc: Option<SlaveFc>) {
        self.slave_fc = fc;
    }

    /// Whether the ready wire carries the slave controller's `SPI_RDY` (the mirror's view).
    pub fn rdy_wired(&self) -> bool {
        self.rdy_wired
    }

    /// The pin mirror records whether the ready wire carries the slave's `SPI_RDY`.
    pub fn set_rdy_wired(&mut self, on: bool) {
        self.rdy_wired = on;
    }

    /// How many more words a master that obeys `SPI_RDY` may clock before the slave's output
    /// deasserts: the slave's published budget less the words already clocked that the slave
    /// has not taken yet (they count against it once it does). `None`: no limit (the wire does
    /// not carry the slave's output, or the slave publishes no budget).
    pub fn fc_cap(&self) -> Option<u32> {
        if !self.rdy_wired || self.boot_sink {
            return None;
        }
        let b = self.slave_fc?.budget?;
        Some(b.saturating_sub(self.m2s.len() as u32))
    }

    /// A master that stopped at the cap waits to be woken.
    pub fn set_fc_waiter(&mut self, w: Option<(CoreId, DeviceId)>) {
        self.fc_waiter = w;
    }

    /// The waiting master, taken.
    pub fn take_fc_waiter(&mut self) -> Option<(CoreId, DeviceId)> {
        self.fc_waiter.take()
    }

    /// Serialize the slave flow-control state (written by the slave controller after its own
    /// fields, only when not at rest, [`SpiLink::fc_at_rest`]).
    pub fn snapshot_fc(&self, w: &mut dyn Write) -> std::io::Result<()> {
        match self.slave_fc {
            None => w.put_u8(0)?,
            Some(fc) => {
                w.put_u8(1 | u8::from(fc.high) << 1 | u8::from(fc.deasserted) << 2)?;
                w.put_u32(fc.budget.unwrap_or(u32::MAX))?;
            }
        }
        w.put_u8(u8::from(self.rdy_wired))?;
        match self.fc_waiter {
            None => w.put_u8(0),
            Some((c, d)) => {
                w.put_u8(1)?;
                w.put_u32(c.0 as u32)?;
                w.put_u32(d.0 as u32)
            }
        }
    }

    /// The inverse of [`SpiLink::snapshot_fc`].
    pub fn restore_fc(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let f = r.get_u8()?;
        self.slave_fc = if f & 1 != 0 {
            let b = r.get_u32()?;
            Some(SlaveFc {
                high: f & 2 != 0,
                deasserted: f & 4 != 0,
                budget: (b != u32::MAX).then_some(b),
            })
        } else {
            None
        };
        self.rdy_wired = r.get_u8()? != 0;
        self.fc_waiter = if r.get_u8()? != 0 {
            let c = r.get_u32()?;
            let d = r.get_u32()?;
            Some((CoreId(c as _), DeviceId(d as _)))
        } else {
            None
        };
        Ok(())
    }

    /// Whether the slave flow-control state behaves as a restore without it assumes (no output, not
    /// wired, no waiter), so it need not be snapshotted: no master waits, and the output is absent
    /// or asserted low with no budget. The mirror then drives the wire low either way, and the
    /// master's cap is `None` either way; the slave's next publish restores the rest. So a snapshot
    /// of a run whose slave rests there (the factory OS between transfers) is byte-identical to one
    /// in the format without that state.
    pub fn fc_at_rest(&self) -> bool {
        self.fc_waiter.is_none() && self.slave_fc.is_none_or(|f| !f.high && f.budget.is_none())
    }

    /// Bytes waiting for the boot ROM.
    pub fn boot_pending(&self) -> usize {
        self.boot_rx.len()
    }

    /// Serialize.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"SPIL")?;
        for q in [&self.m2s, &self.s2m] {
            w.put_u32(q.len() as u32)?;
            for &x in q {
                w.put_u32(x)?;
            }
        }
        let b: Vec<u8> = self.boot_rx.iter().copied().collect();
        w.put_bytes(&b)?;
        w.put_u8(u8::from(self.boot_sink))?;
        w.put_u8(u8::from(self.slave_enabled))?;
        w.put_u64(self.words_m2s)?;
        w.put_u64(self.words_s2m)
    }

    /// The inverse of [`SpiLink::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"SPIL", "spi link")?;
        for q in [&mut self.m2s, &mut self.s2m] {
            let n = r.get_u32()?;
            q.clear();
            for _ in 0..n {
                q.push_back(r.get_u32()?);
            }
        }
        self.boot_rx = r.get_bytes(1 << 30)?.into();
        self.boot_sink = r.get_u8()? != 0;
        self.slave_enabled = r.get_u8()? != 0;
        self.words_m2s = r.get_u64()?;
        self.words_s2m = r.get_u64()?;
        Ok(())
    }
}

/// The slave's boot ROM reading the master's stream off the link, and driving its ready line
/// through the slave's GPIO (PA4 as an output: low = ready) so the master's PA6 follows through
/// the [`PinMirror`].
pub struct RomLink {
    link: SpiLinkHandle,
    ready: Option<bool>,
}

impl RomLink {
    /// Over `link`.
    pub fn new(link: SpiLinkHandle) -> RomLink {
        RomLink { link, ready: None }
    }

    /// Serialize the ready state (the link is the slave controller's).
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(match self.ready {
            None => 2,
            Some(r) => u8::from(r),
        })
    }

    /// The inverse of [`RomLink::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.ready = match r.get_u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        Ok(())
    }
}

/// The slave's ready pin.
pub const SLAVE_READY_PIN: u32 = 1 << 4;

impl rom::link::SlaveLink for RomLink {
    fn set_ready(&mut self, bus: &mut dyn Bus, ready: bool) {
        if self.ready == Some(ready) {
            return;
        }
        self.ready = Some(ready);
        let w = cpu_api::Width::B4;
        let _ = bus.write_untraced(
            gpio::reg(gpio::PORT_A, gpio::DIR_SET),
            w,
            u64::from(SLAVE_READY_PIN),
        );
        let reg = if ready {
            gpio::DATA_CLR
        } else {
            gpio::DATA_SET
        };
        let _ = bus.write_untraced(gpio::reg(gpio::PORT_A, reg), w, u64::from(SLAVE_READY_PIN));
    }

    /// The ready pin is not driven after a reset (the GPIO returns to its power-on state).
    fn reset(&mut self) {
        self.ready = None;
    }

    fn recv(&mut self, _bus: &mut dyn Bus, buf: &mut [u8]) -> usize {
        let mut l = self.link.borrow_mut();
        let n = buf.len().min(l.boot_rx.len());
        for b in buf.iter_mut().take(n) {
            *b = l.boot_rx.pop_front().expect("counted");
        }
        n
    }

    fn empty(&self) -> bool {
        self.link.borrow().boot_rx.is_empty()
    }
}

/// The link as the peer of the scripted `spi0` (the polled boot stream only): every byte the master
/// sends goes to the slave side; the answer is the slave's queued word or the idle answer.
pub struct LinkPeer {
    link: SpiLinkHandle,
}

impl LinkPeer {
    /// Over `link`.
    pub fn new(link: SpiLinkHandle) -> LinkPeer {
        LinkPeer { link }
    }
}

impl Spi0Peer for LinkPeer {
    fn transfer(&mut self, byte: u8, _index: u64, selected: bool) -> u8 {
        if !selected {
            return 0xff;
        }
        let mut l = self.link.borrow_mut();
        l.push_m2s(&[u32::from(byte)], 1);
        let (v, _) = l.take_s2m(1);
        v[0] as u8
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// How a mirrored pin's level is derived from the source port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirrorKind {
    /// The pin's `PORT_DATA` level.
    Level,
    /// The pin's level while it is a GPIO, low while its FER bit hands it to a peripheral (the
    /// slave's PA4, `bridge.md` assumption 1). With [`PinMirror::with_spi_rdy`], while the FER is
    /// set and `PORT_MUX` selects the SPI's ready function, the level is the slave controller's
    /// `SPI_RDY` output whenever it drives one, high while the controller is disabled (the pin
    /// undriven, measured; it holds its level for [`UNDRIVEN_RISE_NS`] first), and low otherwise
    /// (enabled but driving none: assumed, as before).
    LowWhenFer,
}

/// One wire from an output pin on this bus to an input pin on another bus's GPIO.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mirror {
    /// Source port and bit on this bus.
    pub port: u8,
    pub bit: u8,
    pub kind: MirrorKind,
    /// The other bus's core and GPIO device.
    pub target_core: CoreId,
    pub target_gpio: DeviceId,
    /// Target port and bit.
    pub target_port: u8,
    pub target_bit: u8,
    /// The label registered on the target GPIO (`Gpio::add_label`) for the trace line.
    pub label: usize,
    /// Wire delay.
    pub delay_ns: u64,
}

/// Which bridge wires are off their rest level, shared by both sides' [`PinMirror`]s and read
/// by the board's fine-window policy (`bridge.md` "Fine windows"). Each watched wire
/// owns one bit of `off_rest`, set while the driver's level differs from the wire's rest level.
/// `edge` is raised when the set goes from empty to non-empty (the edge that starts a
/// transfer); the machine reads and clears it to end the running core's turn there.
#[derive(Debug, Default)]
pub struct BridgeWatch {
    off_rest: Cell<u32>,
    edge: Rc<Cell<bool>>,
    /// Changes of `off_rest` so far (a counter the board's policy compares, not state).
    changes: Cell<u64>,
    /// Whether any change, not only the first wire leaving rest, raises `edge`: set by the board
    /// while its fine window is closed with wires off rest (`bridge.md` "Fine windows").
    idle: Cell<bool>,
}

impl BridgeWatch {
    /// A watch with no wire off rest.
    pub fn new() -> Rc<BridgeWatch> {
        Rc::new(BridgeWatch::default())
    }

    /// The bits of the wires now off their rest level.
    pub fn off_rest(&self) -> u32 {
        self.off_rest.get()
    }

    /// The flag raised by the edge that takes the first wire off rest.
    pub fn edge_signal(&self) -> Rc<Cell<bool>> {
        self.edge.clone()
    }

    /// How many times the set of wires off rest has changed (a counter, not state: a restore
    /// that sets the bits counts too).
    pub fn changes(&self) -> u64 {
        self.changes.get()
    }

    /// While `idle`, every change raises the edge flag, as the first wire leaving rest does.
    pub fn set_idle(&self, idle: bool) {
        self.idle.set(idle);
    }

    fn set(&self, mask: u32, off: bool) {
        let before = self.off_rest.get();
        let after = if off { before | mask } else { before & !mask };
        if after == before {
            return;
        }
        self.off_rest.set(after);
        self.changes.set(self.changes.get() + 1);
        if before == 0 || self.idle.get() {
            self.edge.set(true);
        }
    }
}

/// How long the slave's ready line takes to read high at the master once SPI2 stops driving it:
/// the rise of an undriven line through a pull-up. Not measured: the unit trace that showed the
/// line high with PA4 handed to a disabled SPI2 (`bridge.md` assumption 1) resolves 1 ms, so it
/// bounds the rise at under 1 ms; 1 µs is the model's choice in that range (`bridge.md` gives
/// the boot's sensitivity to it). The fall is not delayed: a pin SPI2 drives is driven at once.
pub const UNDRIVEN_RISE_NS: u64 = 1_000;

/// A watched wire's bit in [`BridgeWatch`] and its rest level; `None`: not watched.
pub type WireRest = Option<(u32, bool)>;

/// The device the GPIO reports to (`Gpio::add_listener`); it forwards each mirrored pin's
/// level changes to the other core's GPIO as scheduled input events.
pub struct PinMirror {
    name: String,
    mirrors: Vec<Mirror>,
    last: Vec<Option<bool>>,
    /// The shared watch and, per mirror, its bit and rest level (`None`: not watched).
    watch: Option<(Rc<BridgeWatch>, Vec<WireRest>)>,
    /// The link whose slave controller drives the `LowWhenFer` pins while they are handed to it,
    /// and the `PORT_MUX` function that routes them to `SPI_RDY`.
    rdy: Option<(SpiLinkHandle, u32)>,
    /// Per mirror, when its pin was left undriven (handed to `SPI_RDY` with the slave controller
    /// disabled), while that lasts: the level holds until [`UNDRIVEN_RISE_NS`] later, then reads
    /// high. `None` while the pin is driven.
    undriven_at: Vec<Option<u64>>,
    /// The GPIO that reports to this mirror (the `from` of its notifications), re-told when a rise
    /// comes due.
    gpio: Option<DeviceId>,
    /// The rise time; [`UNDRIVEN_RISE_NS`] (other values for tests).
    rise_ns: u64,
}

impl PinMirror {
    /// With these wires.
    pub fn new(name: &str, mirrors: Vec<Mirror>) -> PinMirror {
        let n = mirrors.len();
        PinMirror {
            name: name.to_string(),
            mirrors,
            last: vec![None; n],
            watch: None,
            rdy: None,
            undriven_at: vec![None; n],
            gpio: None,
            rise_ns: UNDRIVEN_RISE_NS,
        }
    }

    /// With an undriven ready line rising in `ns` instead of [`UNDRIVEN_RISE_NS`] (tests).
    pub fn with_rise_ns(mut self, ns: u64) -> Self {
        self.rise_ns = ns;
        self
    }

    /// The `LowWhenFer` pins carry the slave controller's `SPI_RDY` output (published on `link`,
    /// [`SpiLink::slave_fc`]) while their FER is set and `PORT_MUX` selects function `mux` (PA4's
    /// function 2 is `SPI2_RDY`, data sheet Table 8), and read high there while the slave
    /// controller is disabled. The slave controller has the GPIO re-tell the port when its output
    /// or its enable changes ([`gpio::retell_token`]).
    pub fn with_spi_rdy(mut self, link: SpiLinkHandle, mux: u32) -> Self {
        self.rdy = Some((link, mux));
        self
    }

    /// Report the wires to `watch`: per mirror, `Some((bit mask, rest level))` or `None`. A wire
    /// whose level is not yet known counts as at rest.
    pub fn with_watch(mut self, watch: Rc<BridgeWatch>, rest: Vec<WireRest>) -> Self {
        assert_eq!(rest.len(), self.mirrors.len(), "one rest entry per mirror");
        self.watch = Some((watch, rest));
        self.sync_watch();
        self
    }

    /// Set every watched bit from `last`, without raising the edge flag.
    fn sync_watch(&self) {
        let Some((w, rest)) = &self.watch else {
            return;
        };
        let mut bits = w.off_rest.get();
        for (l, r) in self.last.iter().zip(rest) {
            if let Some((mask, at)) = r {
                if l.is_some_and(|v| v != *at) {
                    bits |= mask;
                } else {
                    bits &= !mask;
                }
            }
        }
        w.off_rest.set(bits);
    }
}

impl Device for PinMirror {
    fn name(&self) -> &str {
        &self.name
    }

    fn claims(&self) -> Vec<Range> {
        Vec::new()
    }

    /// A rise came due: have the GPIO re-tell the ports of the pins still undriven, so the level
    /// is derived again (a pin driven again since has its pending rise cleared, and the event
    /// changes nothing).
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, _token: u64) {
        let Some(g) = self.gpio else {
            return;
        };
        let mut ports: Vec<u8> = Vec::new();
        for (m, u) in self.mirrors.iter().zip(&self.undriven_at) {
            if u.is_some() && !ports.contains(&m.port) {
                ports.push(m.port);
            }
        }
        for port in ports {
            ctx.notify(g, gpio::retell_token(port));
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        let Some(gpio::Pins {
            port, value, fer, ..
        }) = decode_pin_token(token)
        else {
            return;
        };
        self.gpio = Some(from);
        let now = ctx.now_ns();
        for (i, m) in self.mirrors.iter().enumerate() {
            if m.port != port {
                continue;
            }
            let bit = 1u32 << m.bit;
            let mut undriven = false;
            let level = match m.kind {
                MirrorKind::Level => value & bit != 0,
                MirrorKind::LowWhenFer if fer & bit == 0 => {
                    if let Some((link, _)) = &self.rdy {
                        link.borrow_mut().set_rdy_wired(false);
                    }
                    value & bit != 0
                }
                MirrorKind::LowWhenFer => match &self.rdy {
                    Some((link, f)) => {
                        let mux = ctx.backing_u32(gpio::reg(port, gpio::MUX));
                        let routed = (mux >> (2 * u32::from(m.bit))) & 3 == *f;
                        let mut l = link.borrow_mut();
                        let out = l.slave_fc().filter(|_| routed);
                        l.set_rdy_wired(out.is_some());
                        match out {
                            Some(fc) => fc.high,
                            // measured: a disabled SPI2 leaves its SPI2_RDY pin undriven and the
                            // master reads it high (`bridge.md` assumption 1), after the rise
                            None if routed && !l.slave_enabled() => {
                                undriven = true;
                                let since = *self.undriven_at[i].get_or_insert_with(|| {
                                    ctx.schedule(self.rise_ns, 0);
                                    now
                                });
                                now >= since + self.rise_ns || self.last[i].unwrap_or(true)
                            }
                            None => false,
                        }
                    }
                    None => false,
                },
            };
            if !undriven {
                // driven, or handed to another owner: a pending rise is cancelled
                self.undriven_at[i] = None;
            }
            if self.last[i] == Some(level) {
                continue;
            }
            self.last[i] = Some(level);
            if let Some((w, rest)) = &self.watch {
                if let Some((mask, at)) = rest[i] {
                    w.set(mask, level != at);
                }
            }
            ctx.schedule_for(
                m.target_core,
                m.target_gpio,
                m.delay_ns,
                Gpio::input_token(m.target_port, 1 << m.target_bit, level, m.label),
            );
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"MIRR")?;
        for l in &self.last {
            w.put_u8(match l {
                None => 2,
                Some(v) => u8::from(*v),
            })?;
        }
        // the pending rises, only while there is one, so a snapshot without (every one between
        // transfers) is byte-identical to the format before them
        if self.undriven_at.iter().any(Option::is_some) {
            w.put_u32(self.gpio.map_or(u32::MAX, |g| g.0 as u32))?;
            for u in &self.undriven_at {
                w.put_u64(u.unwrap_or(u64::MAX))?;
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"MIRR", "pin mirror")?;
        for l in self.last.iter_mut() {
            *l = match r.get_u8()? {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            };
        }
        // an older snapshot, or one with no rise pending, ends here
        let mut rest = Vec::new();
        r.read_to_end(&mut rest)?;
        self.undriven_at.iter_mut().for_each(|u| *u = None);
        if !rest.is_empty() {
            let mut r = rest.as_slice();
            let g = r.get_u32()?;
            self.gpio = (g != u32::MAX).then_some(DeviceId(g as _));
            for u in self.undriven_at.iter_mut() {
                let t = r.get_u64()?;
                *u = (t != u64::MAX).then_some(t);
            }
        }
        self.sync_watch();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpio::{self, Gpio};
    use crate::spi0::{Spi0, SLVSEL, TFIFO};
    use crate::testutil::*;
    use rom::link::SlaveLink;

    /// The scripted `spi0` over the link as its peer, and the slave's ROM reading the bytes: the
    /// boot stream's bytes arrive in order, the answer is `ff`, and the ROM's ready line drives PA4
    /// on the slave's GPIO, which the mirror reports as an input event for the master's PA6 on the
    /// master's bus.
    #[test]
    fn boot_stream_reaches_the_rom_and_ready_drives_pa4() {
        let link = SpiLink::new();
        // the master's bus: the scripted spi0 with the link as its peer
        let (mut mb, _mlog) = bus();
        let sec = add(&mut mb, crate::sec::Sec::new());
        add(
            &mut mb,
            Spi0::new(Box::new(LinkPeer::new(link.clone())), sec),
        );
        w32(&mut mb, SLVSEL, 0x8);
        for byte in [0xad, 0x01, 0x02] {
            w32(&mut mb, TFIFO, byte);
            assert_eq!(r32(&mut mb, crate::spi0::RFIFO), 0xff);
        }
        w32(&mut mb, SLVSEL, 0x808);
        assert_eq!(link.borrow().boot_pending(), 3);
        // the slave's bus: GPIO with the mirror as its listener; the ROM's link
        let (mut sb, slog) = bus();
        let mut g = Gpio::new([0; 3]);
        g.add_listener(DeviceId(1));
        add(&mut sb, g);
        add(
            &mut sb,
            PinMirror::new(
                "mirror",
                vec![Mirror {
                    port: gpio::PORT_A,
                    bit: 4,
                    kind: MirrorKind::LowWhenFer,
                    target_core: CoreId(0),
                    target_gpio: DeviceId(7),
                    target_port: gpio::PORT_A,
                    target_bit: 6,
                    label: 0,
                    delay_ns: 50,
                }],
            ),
        );
        let mut rl = RomLink::new(link.clone());
        let mut buf = [0u8; 8];
        assert_eq!(rl.recv(&mut sb, &mut buf), 3);
        assert_eq!(&buf[..3], &[0xad, 1, 2]);
        assert_eq!(rl.recv(&mut sb, &mut buf), 0);
        rl.set_ready(&mut sb, false);
        assert_eq!(
            r32(&mut sb, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x10,
            0x10
        );
        rl.set_ready(&mut sb, true);
        assert_eq!(r32(&mut sb, gpio::reg(gpio::PORT_A, gpio::DATA)) & 0x10, 0);
        // the mirror scheduled the master's PA6 events (high, then low) on the timeline, for
        // core 0's device 7, 50 ns out
        let t = sb.timeline();
        assert_eq!(t.len(), 2);
        let ev = sb.timeline_mut().pop_due(u64::MAX).unwrap();
        assert_eq!((ev.core, ev.device, ev.due), (CoreId(0), DeviceId(7), 50));
        assert_eq!(ev.token, Gpio::input_token(gpio::PORT_A, 0x40, true, 0));
        let ev = sb.timeline_mut().pop_due(u64::MAX).unwrap();
        assert_eq!(ev.token, Gpio::input_token(gpio::PORT_A, 0x40, false, 0));
        assert_eq!(
            all_lines(&slog).len(),
            2,
            "two DATA reads; the untraced GPIO writes leave no r/w lines"
        );
        // the link's idle answer: ff while the ROM boots, 0 once the slave's SPI is enabled
        assert_eq!(link.borrow().idle_word(), 0xffff_ffff);
        link.borrow_mut().set_boot_sink(false);
        link.borrow_mut().set_slave_enabled(true);
        assert_eq!(link.borrow().idle_word(), 0);
        let mut s = Vec::new();
        link.borrow().snapshot(&mut s).unwrap();
        let mut l2 = SpiLink::default();
        l2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(l2, *link.borrow());
    }

    /// The watch follows the driver's level against the wire's rest level, raises the
    /// edge flag only when the first wire leaves rest, and a restore sets the bits from the
    /// saved levels without raising it.
    #[test]
    fn watch_tracks_wires_off_rest() {
        let link = SpiLink::new();
        let watch = BridgeWatch::new();
        let edge = watch.edge_signal();
        let (mut sb, _slog) = bus();
        let mut g = Gpio::new([0; 3]);
        g.add_listener(DeviceId(1));
        add(&mut sb, g);
        let pa4 = Mirror {
            port: gpio::PORT_A,
            bit: 4,
            kind: MirrorKind::LowWhenFer,
            target_core: CoreId(0),
            target_gpio: DeviceId(7),
            target_port: gpio::PORT_A,
            target_bit: 6,
            label: 0,
            delay_ns: 0,
        };
        add(
            &mut sb,
            PinMirror::new("mirror", vec![pa4.clone()])
                .with_watch(watch.clone(), vec![Some((2, false))]),
        );
        let mut rl = RomLink::new(link.clone());
        assert_eq!((watch.off_rest(), edge.get()), (0, false));
        rl.set_ready(&mut sb, false); // PA4 high: off rest
        assert_eq!((watch.off_rest(), edge.get()), (2, true));
        edge.set(false);
        rl.set_ready(&mut sb, true); // back to rest
        assert_eq!((watch.off_rest(), edge.get()), (0, false));
        rl.set_ready(&mut sb, false);
        assert_eq!((watch.off_rest(), edge.get()), (2, true));
        // a second wire leaving rest while one is already off raises nothing new
        edge.set(false);
        watch.set(1, true);
        assert_eq!((watch.off_rest(), edge.get()), (3, false));
        // unless the board's window is closed with wires off rest: then every change raises it
        watch.set_idle(true);
        watch.set(1, false);
        assert_eq!((watch.off_rest(), edge.get()), (2, true));
        edge.set(false);
        watch.set(1, false); // no change, nothing raised or counted
        assert_eq!(
            (watch.off_rest(), edge.get(), watch.changes()),
            (2, false, 5)
        );
        watch.set_idle(false);
        // restore: bits from the saved level, the flag untouched
        let w2 = BridgeWatch::new();
        let mut m2 = PinMirror::new("m2", vec![pa4]).with_watch(w2.clone(), vec![Some((2, false))]);
        m2.restore(&mut &b"MIRR\x01"[..]).unwrap();
        assert_eq!((w2.off_rest(), w2.edge_signal().get()), (2, false));
        m2.restore(&mut &b"MIRR\x00"[..]).unwrap();
        assert_eq!(w2.off_rest(), 0);
        m2.restore(&mut &b"MIRR\x02"[..]).unwrap(); // unknown level: at rest
        assert_eq!(w2.off_rest(), 0);
    }
}
