//! The OS board: both cores from reset on one [`Machine`], the master booting from the SPI flash (a
//! dump, or one built around a bootloader, [`crate::boot`]) in SPI-master mode, the slave from the
//! master in SPI-slave mode, the bootloader then loading the OS from a synthesized eMMC
//! (`images::emmc::build`). Selected by an `[os]` section in the board file; nothing of the
//! comparison with the reference boot emulator (step controller, scripted peers, 1 GHz device
//! clock) is used. The design is in `docs/board.md` §OS board.
//!
//! Each bus carries the full chip: the bootloader subset (`bootloader::install_with`, with
//! PINT2), the rest of the chip (`chip::install`, HRM power-on values), and the storage and link devices:
//! the bridge's two SPI controllers (`spi::Spi`, master SPI0 / slave SPI2, over one
//! `bridge::SpiLink`), the pin mirrors, SPORT1 (master) / SPORT0 (slave) over one TDM link,
//! TWI0 on both (the slave's with the OP-XY's I2C devices), and on the slave the RSI over the
//! card. The PSoC and Nordic peers are on the master's UART0/1.
//!
//! Progress is watched through the cores' function-entry hooks (one table per phase: the
//! bootloader's until the core enters `ram_boot`, the OS's after) and the MMR hooks (reads per
//! address since the last new function entry). A run stops at a limit, a halt, a ROM-model
//! stop, or a **stall**: no core has entered a function it had not entered before for
//! `stall_ns` of guest time. The hooks are installed only for the [`Observers`] the caller
//! asks for (`docs/board.md` §Observers); a plain board installs none.

use crate::fastset::{AddrSet, U32Map};
use crate::names::NameTable;
use crate::os_io::{InputPort, OsIo, PortQueue, QUEUE_ROUTE};
use crate::BoardFile;
use bus::{CoreId, CoreState, DeviceId, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::{Cpu, Exit, Hooks, MmrEvent, Regs, TrapSlot, Traps};
use devices::bootloader::{self, Config, Extras};
use devices::bridge::{
    BridgeWatch, Mirror, MirrorKind, PinMirror, RomLink, SpiLink, SpiLinkHandle,
};
use devices::chip::{self, ChipConfig};
use devices::core_timer::CoreTimer;
use devices::dma::DmaPacing;
use devices::gpio::{PORT_A, PORT_B, PORT_C};
use devices::nordic::{NordicConfig, NordicPeer};
use devices::psoc::{PsocConfig, PsocPeer};
use devices::rsi::{CardStore, Rsi, RsiConfig};
use devices::spi::{Role, Spi, SpiConfig};
use devices::sport::{CodecPort, Sport, SportConfig, TdmLink};
use devices::twi::Twi;
use devices::uart::tx_dma;
use images::emmc::{self, BuildOptions, EmmcImage, FatMode, Partition};
use images::Model;
use rom::{RomCore, RomModel};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

/// The master's core id (the bus's and the machine's).
pub const MASTER: CoreId = CoreId(0);
/// The slave's.
pub const SLAVE: CoreId = CoreId(1);

/// The OTP of a chip whose contents the board file does not give. The OP-XY's is empty. The OP-1
/// Field's OS halts on an assertion when item 1, whose first 18 bytes it takes for the unit's
/// serial, cannot be read (observed: 1.7.6, `0x8f05cb80`), so its board has a made-up one.
fn default_otp(model: Model) -> rom::Otp {
    let mut otp = rom::Otp::default();
    if model == Model::Op1Field {
        let mut serial = b"EMU-XY-OP1F-000001".to_vec();
        serial.resize(32, 0);
        otp.items.insert(1, serial);
    }
    otp
}

/// The CPUs of `model`, in turn order. The OP-1 Field's one CPU is [`MASTER`].
pub fn cores_of(model: Model) -> &'static [CoreId] {
    &[MASTER, SLAVE][..model.cores()]
}

/// The default quantum: 10 us of guest time per core turn.
pub const DEFAULT_QUANTUM_NS: u64 = 10_000;
/// The default stall window of a run on `tier`, in ms of guest time with no new function entry. The
/// tiers with prices take a unit's time for what runs in one function: the factory bootloader sends
/// the slave its program for about half a second.
pub fn default_stall_ms(tier: crate::Tier) -> u64 {
    match tier {
        crate::Tier::Interp | crate::Tier::Translator => 200,
        crate::Tier::Model | crate::Tier::Timed => 2000,
    }
}
/// The default limit: 10 s of guest time.
pub const DEFAULT_LIMIT_NS: u64 = 10_000_000_000;
/// The default fine quantum, run for a window after bridge activity (`[os] fine_quantum_ns`).
pub const DEFAULT_FINE_QUANTUM_NS: u64 = 50;
/// The default turn-end cap, instructions (`[os] overrun`): a core turn may run on past its
/// budget to the first stop point of its instruction stream, by at most this many instructions
/// and never past the next due event ([`Machine::set_overrun`]). At 400 MHz, 20
/// instructions are 50 ns, one fine quantum; `docs/devices/bridge.md` has why the bridge's
/// races still resolve.
pub const DEFAULT_OVERRUN: u64 = 20;
/// The default idle close of the `"events"` window, guest us (`[os] fine_idle_us`;
/// `docs/devices/bridge.md`, "Idle close"). The longest quiet gap inside an exchange (a wire
/// off rest, then a change or link word with one still off) is about 10 ms on both chains and
/// tiers (the factory boot's first, at 0.5 ms); the longest with wires off rest before they
/// return to it is the factory boot's OS handover, about 196 ms. 300 ms leaves both alone, so
/// the factory chain's schedule does not move; waffle-boot's two-second stall closes.
pub const DEFAULT_FINE_IDLE_US: u64 = 300_000;
/// The default fine window, guest us (`[os] fine_window_us`).
pub const DEFAULT_FINE_WINDOW_US: u64 = 100;
/// The slave SPORT0's frame rate, the codec's sample rate (44.1 kHz, observed from the OS's
/// audio code: `devices::sport::DEFAULT_FRAME_HZ`).
pub const SAMPLE_HZ: u32 = devices::sport::DEFAULT_FRAME_HZ;

/// The bridge wires' bits in the [`BridgeWatch`]: the master's CS (PC11, its view on the
/// slave's PB15), the slave's ready (PA4, read on the master's PA6) and attention (PB2, read on
/// PC5).
const WIRE_CS: u32 = 1 << 0;
const WIRE_READY: u32 = 1 << 1;
const WIRE_ATTENTION: u32 = 1 << 2;

/// What the `"events"` [`QuantumPolicy`] reads of the bridge.
#[derive(Clone)]
pub struct BridgeState {
    /// The wires off their rest level, as their drivers set them.
    pub watch: Rc<BridgeWatch>,
    /// The SPI link, for the master's pending burst.
    pub link: SpiLinkHandle,
}

impl BridgeState {
    /// What the `"events"` policy reads at a quantum's end ([`QuantumPolicy::bridge`]).
    pub fn now(&self) -> BridgeNow {
        BridgeNow {
            off_rest: self.watch.off_rest() != 0,
            burst: self.link.borrow().burst_pending(),
            changes: self.changes(),
        }
    }

    /// The bridge's activity count: the watch's wire changes and the words the link has moved
    /// either way (a transfer can move data with no wire changing and no burst pending: the
    /// boot ROM's receive, a burst that completes at once).
    pub fn changes(&self) -> u64 {
        let l = self.link.borrow();
        self.watch.changes() + l.words_m2s + l.words_s2m
    }
}

/// The bridge as the `"events"` policy sees it at a quantum's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BridgeNow {
    /// A wire off its rest level.
    pub off_rest: bool,
    /// A master SPI burst pending.
    pub burst: bool,
    /// The activity count ([`BridgeState::changes`]).
    pub changes: u64,
}

/// The board's quantum: the coarse one, and a fine one for a window after bridge activity.
///
/// The bridge has a race the firmware wins on hardware by a few hundred ns: after the
/// RELEASE reply the master's CS rise (from its PA6-rise ISR, `te/spi_bridge_bfm.c`
/// `ready_isr`) must reach the slave's PB15 pin interrupt, which its rx-DMA-done park path
/// armed (`te/spi_bridge_bfs.c` `spi_bridge_bfs_rx_dma_done`), before the slave's
/// `bootloader_start_cpu` loop sees `released` and `SpiBridgeBfs__deinit` masks PB15
/// (`PINT0_MSK_CLR`). Measured margin ~300 ns. A cross-core edge is
/// seen up to a quantum late (`docs/devices/bridge.md`), so a 10 us quantum loses it; a fine
/// quantum everywhere is too slow. The triggers are guest activity (bridge MMR writes) and the
/// bridge SPI's own events (a burst end, [`bridge_event_hook`]), so the schedule is a function
/// of the inputs. The policy is board state, not in a machine snapshot.
///
/// Two policies open windows (`[os] fine_policy`). `"events"` (the default) keeps the
/// window open exactly while a bridge transfer can have an edge in flight: a bridge wire off
/// its rest level on either side, or a master SPI burst pending ([`BridgeState`]); the start
/// of a transfer ends the running turn at once ([`Machine::set_edge_signal`]). `"window"` (the
/// legacy one) opens a `window_ns` window after any bridge MMR write or SPI event.
///
/// Under `"events"`, with `idle_ns` set (`[os] fine_idle_us`), a window held open only by wires
/// off rest closes once no wire has changed, no word has crossed the link and no burst has been
/// pending for `idle_ns` of guest time (seen at quantum ends): a firmware that leaves a wire off rest between transfers
/// (waffle-boot) would otherwise run fine quanta with nothing in flight. The next wire change
/// ends the running turn as the first wire leaving rest does, and reopens the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantumPolicy {
    /// Windows follow the bridge state (`"events"`) rather than activity marks (`"window"`).
    pub events: bool,
    /// The quantum outside a window, ns.
    pub coarse_ns: u64,
    /// The quantum in a window, ns; 0 turns windows off.
    pub fine_ns: u64,
    /// A window's length after the last activity, ns.
    pub window_ns: u64,
    /// `"events"`: how long wires off rest with no change keep the window open, ns; 0: as long
    /// as they stay off rest.
    pub idle_ns: u64,
    /// The bridge's activity count at the last quantum end ([`BridgeState::changes`]; not
    /// state: a restore sets it, [`QuantumPolicy::seen`]).
    seen_changes: u64,
    /// The open window's end (board state: `os_snap` saves it).
    pub(crate) fine_until_ns: u64,
    /// Fine quanta run, and the guest time they covered (counters, not state).
    pub fine_quanta: u64,
    pub fine_guest_ns: u64,
    /// Quanta that ended with both cores' bridge marks set (a counter, not state).
    pub both_marked: u64,
    /// Windows opened, and the turns the edge signal ended (counters, not state).
    pub windows_opened: u64,
}

impl QuantumPolicy {
    /// A policy with no window open.
    pub fn new(coarse_ns: u64, fine_ns: u64, window_ns: u64) -> QuantumPolicy {
        QuantumPolicy {
            events: false,
            coarse_ns,
            fine_ns,
            window_ns,
            idle_ns: 0,
            seen_changes: 0,
            fine_until_ns: 0,
            fine_quanta: 0,
            fine_guest_ns: 0,
            both_marked: 0,
            windows_opened: 0,
        }
    }

    /// The same, windows following the bridge state (`"events"`).
    pub fn events(coarse_ns: u64, fine_ns: u64) -> QuantumPolicy {
        QuantumPolicy {
            events: true,
            ..QuantumPolicy::new(coarse_ns, fine_ns, 0)
        }
    }

    /// The same with wires still for `idle_ns` closing a window (0: never).
    pub fn with_idle(self, idle_ns: u64) -> QuantumPolicy {
        QuantumPolicy { idle_ns, ..self }
    }

    /// Take the bridge's activity count as seen (after a restore, whose wire levels count as
    /// changes).
    pub fn seen(&mut self, changes: u64) {
        self.seen_changes = changes;
    }

    /// Whether the window is closed at `now_ns` while a wire is off rest: then every wire
    /// change, not only the first leaving rest, must end the running turn.
    pub fn idle_closed(&self, now_ns: u64, off_rest: bool) -> bool {
        self.idle_ns > 0 && off_rest && now_ns >= self.fine_until_ns
    }

    /// Note the bridge state at the end of the quantum that ended at `now_ns` (`"events"`):
    /// with a burst pending the window is open with no end (`u64::MAX`), and with a wire off
    /// rest too unless `idle_ns` is set; then it stays open to `idle_ns` after the last wire
    /// change or burst end. With nothing in flight it ends at `now_ns`, and stays there until
    /// the next transfer.
    pub fn bridge(&mut self, now_ns: u64, b: BridgeNow) {
        let changed = b.changes != self.seen_changes;
        self.seen_changes = b.changes;
        let until = self.fine_until_ns;
        let open = until > now_ns;
        let end = if b.burst || (b.off_rest && self.idle_ns == 0) {
            u64::MAX
        } else if b.off_rest {
            if changed || until == u64::MAX {
                now_ns.saturating_add(self.idle_ns)
            } else {
                until
            }
        } else if open {
            now_ns
        } else {
            until
        };
        if end > now_ns && !open {
            self.windows_opened += 1;
        }
        self.fine_until_ns = end;
    }

    /// How many quanta may follow the one that starts at `now_ns` and end like it for this policy,
    /// the bridge staying as it is (`b`): all of them fine, the window's end not moving
    /// ([`QuantumPolicy::bridge`] changes nothing).
    pub fn steady_quanta(&self, now_ns: u64, b: BridgeNow) -> u64 {
        let end = self.fine_until_ns;
        let open = b.burst || (b.off_rest && self.idle_ns == 0);
        let same = b.changes == self.seen_changes
            && if open {
                end == u64::MAX
            } else {
                b.off_rest && end != u64::MAX
            };
        if !self.events || !same || self.quantum(now_ns) != self.fine_ns {
            return 0;
        }
        (end - now_ns - 1) / self.fine_ns
    }

    /// Note bridge activity seen in the quantum that ended at `now_ns`: open (or extend) a
    /// window to `now_ns + window_ns`.
    pub fn activity(&mut self, now_ns: u64) {
        let end = now_ns.saturating_add(self.window_ns);
        if end > self.fine_until_ns {
            if self.fine_until_ns <= now_ns {
                self.windows_opened += 1;
            }
            self.fine_until_ns = end;
        }
    }

    /// The quantum for a turn starting at `now_ns`.
    pub fn quantum(&self, now_ns: u64) -> u64 {
        if self.fine_ns > 0 && now_ns < self.fine_until_ns {
            self.fine_ns
        } else {
            self.coarse_ns
        }
    }
}

/// Host time per kind of quantum and what opens fine windows (`EMU_XY_SCHEDPROF`; kept
/// apart from `EMU_XY_STATS` because it reads the host clock every quantum, which skews the
/// wall times the `EMU_XY_STATS` runs compare).
#[derive(Default)]
pub struct SchedProf {
    host_ns: [u64; 2],
    executed: [u64; 2],
    quanta: [u64; 2],
    /// Fine quanta by the number of cores running at their start.
    fine_running: [u64; 3],
    /// (core << 32 | trigger address; `u32::MAX`: a bridge SPI event) -> (quanta it marked,
    /// windows it opened).
    triggers: BTreeMap<u64, (u64, u64)>,
    /// Host time of each core's turns in the current quantum, from the machine's turn probe
    /// (a diagnostic of where host time goes).
    turn: Rc<RefCell<TurnClock>>,
    /// Per quantum class (solo; two cores running, fine; two running, coarse; then the rest,
    /// split by the one core running at the quantum's start, master or slave, and
    /// fine or coarse; and none running): the quanta, the master's and the slave's turn host
    /// time, the sum over quanta of the longer of the two, ns, the cycles each core executed,
    /// and the whole quantum's host time (`run_quantum`, turns and the machine's work between
    /// them), ns.
    class: [[u64; 7]; 8],
    /// The decoupled-time estimate (x-bc-measure, C2): per guest-time cell length
    /// ([`CELL_NS`]), the current cell and its sums, and the totals over finished cells.
    cells: [Cells; CELL_NS.len()],
    /// Fine quanta by what each core could receive from the other in them (`schedsens:`):
    /// indexed by phase ([`SENS_PHASES`]) times [`SENS_CLASSES`] plus the class bits
    /// (`SENS_*`); quanta,
    /// guest ns, host ns. Empty until the first fine quantum.
    sens: Vec<[u64; 3]>,
    /// Whether each core touched a register of a device that receives from the other core in
    /// the current quantum ([`receives_from_peer`]), set by the MMR hook the profile wraps
    /// ([`SchedProf::touch_hook`]): `TOUCH_*` bits.
    touch: [Rc<Cell<u8>>; 2],
    /// Both cores' OSes have been loaded (sticky: the last phase of `schedsens:`).
    os_up: bool,
    /// `schedgap:`: the bridge at the last quantum end that changed it (guest ns, the watch's
    /// change count, a burst pending, a wire off rest), the quiet gaps since a change that
    /// left a transfer in flight, by power of two of their guest ns, and the longest gaps ended
    /// by a change that left one in flight (inside an exchange) or none (its end).
    gap_last: Option<(u64, u64, bool, bool)>,
    gaps: Vec<u64>,
    gap_inside: Vec<(u64, u64)>,
    gap_end: Vec<(u64, u64)>,
}

/// How many of the longest gaps of each kind `schedgap:` lists.
const GAP_TOP: usize = 12;

/// `schedsens:` phases: before 750 ms of guest time with an OS not yet loaded on both cores,
/// from 750 ms with one not yet loaded, and from both loaded on.
const SENS_PHASES: usize = 3;
/// The guest time that splits the bootloader part of `schedsens:`, ns.
const SENS_SPLIT_NS: u64 = 750_000_000;
/// `schedsens:` class bits. The master's interrupt path for PA6 (the ready line, PINT0 bit 22)
/// is open: its PINT mask bit, SEC source 0x14's `SCTL` SEN and IEN, `GCTL.EN`, `CCTL0.EN` and
/// the core's IMASK IVG11 bit, at the quantum's start or end.
const SENS_M_PA6: u16 = 1 << 0;
/// The same for PC5 (attention, PINT1 bit 5, source 0x15).
const SENS_M_PC5: u16 = 1 << 1;
/// The master touched port A/C data, PINT0/1 or SPI0 in the quantum.
const SENS_M_TOUCH: u16 = 1 << 2;
/// The master's SPI0 had a burst on the timeline at the quantum's start or end.
const SENS_BURST: u16 = 1 << 3;
/// The slave was running at the quantum's start.
const SENS_S_RUN: u16 = 1 << 4;
/// The master was running at the quantum's start.
const SENS_M_RUN: u16 = 1 << 5;
/// The slave's interrupt path for PB15 (chip select, PINT0 bit 15, source 0x14) is open.
const SENS_S_PB15: u16 = 1 << 6;
/// The slave touched port B data, PINT0/1 or SPI2 in the quantum.
const SENS_S_TOUCH: u16 = 1 << 7;
/// The slave's SPI2 is armed to receive (`CTL.EN` and `RXCTL.REN`): a burst the master starts
/// lands in it.
const SENS_S_ARMED: u16 = 1 << 8;
/// The slave's boot ROM is the link's receiver (it reads the master's bytes inline).
const SENS_S_BOOT_RX: u16 = 1 << 9;
/// The master's touch included a read of a port data register (`SENS_M_TOUCH` then also set).
const SENS_M_PIN: u16 = 1 << 10;
/// The master's touch included a PINT0/1 access.
const SENS_M_PINT: u16 = 1 << 11;
/// `schedsens:` classes per phase.
const SENS_CLASSES: usize = 1 << 12;
/// [`SchedProf::touch`] bits: a port data read, a PINT access, a bridge SPI access.
const TOUCH_PIN: u8 = 1 << 0;
const TOUCH_PINT: u8 = 1 << 1;
const TOUCH_SPI: u8 = 1 << 2;

/// Which `TOUCH_*` kind of access (0: none) an MMR access by core `k` (0 master, 1 slave) is to a
/// device that receives from the other core: a read of the data register of a port carrying a
/// bridge input (the master's ports A and C for PA6 and PC5, the slave's port B for PB15), any
/// PINT0/1 register, or the core's bridge SPI (SPI0 on the master, SPI2 on the slave).
fn receives_from_peer(k: usize, ev: &MmrEvent<'_>) -> u8 {
    use devices::gpio::{reg, DATA};
    let (addr, read) = match *ev {
        MmrEvent::Read { addr, .. } => (addr, true),
        MmrEvent::Write { addr, .. } => (addr, false),
        MmrEvent::Line(_) => return 0,
    };
    let ports: &[u8] = if k == 0 { &[PORT_A, PORT_C] } else { &[PORT_B] };
    let spi = if k == 0 {
        devices::spi::SPI0_BASE
    } else {
        devices::spi::SPI2_BASE
    };
    let pint = devices::pint::PINT_BASE..devices::pint::PINT_BASE + 2 * devices::pint::PINT_STRIDE;
    if read && ports.iter().any(|&p| addr == reg(p, DATA)) {
        TOUCH_PIN
    } else if pint.contains(&addr) {
        TOUCH_PINT
    } else if (spi..spi + 0x100).contains(&addr) {
        TOUCH_SPI
    } else {
        0
    }
}

/// Whether PINT lets one of `pins` (block, bit) through to the SEC: its mask, read from the PINT
/// model's snapshot, its only outside view.
fn pins_unmasked(bus: &SystemBus, pins: &[(usize, u32)]) -> bool {
    let Some(id) = bus.claimant(devices::pint::PINT_BASE) else {
        return true;
    };
    let mut buf = Vec::with_capacity(96);
    if bus.device(id).snapshot(&mut buf).is_err() || buf.get(..4) != Some(b"PINT") {
        return true;
    }
    pins.iter().any(|&(block, bit)| {
        buf.get(4 + 4 * block..8 + 4 * block)
            .is_none_or(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & (1 << bit) != 0)
    })
}

/// Which of `core`'s interrupt paths from PINT0/1 pins to the core are open (`schedsens:`),
/// for each `(block, bit, flag)` of `pins`: the PINT mask bit (read from the PINT model's
/// snapshot, its only outside view), the SEC source's `SCTL` SEN and IEN, `GCTL.EN`, `CCTL0.EN`
/// (the SEC's backing store) and the core's IMASK IVG11 bit.
fn pin_irqs_open(m: &Machine, core: CoreId, pins: &[(usize, u32, u16)]) -> u16 {
    use devices::sec::{CCTL0, GCTL, SCTL0, SCTL_SEN_IEN};
    let bus = m.bus(core);
    let w = |a: u32| bus.backing(a, cpu_api::Width::B4) as u32;
    if m.cpu(core).regs().imask & (1 << 11) == 0 || w(GCTL) & 1 == 0 || w(CCTL0) & 1 == 0 {
        return 0;
    }
    let Some(id) = bus.claimant(devices::pint::PINT_BASE) else {
        return 0;
    };
    let mut buf = Vec::with_capacity(96);
    if bus.device(id).snapshot(&mut buf).is_err() || buf.get(..4) != Some(b"PINT") {
        return 0;
    }
    let mut open = 0;
    for &(block, bit, flag) in pins {
        let Some(b) = buf.get(4 + 4 * block..8 + 4 * block) else {
            continue;
        };
        let mask = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let sid = devices::pint::PINT0_SID + block as u32;
        if mask & (1 << bit) != 0 && w(SCTL0 + 8 * sid) & SCTL_SEN_IEN == SCTL_SEN_IEN {
            open |= flag;
        }
    }
    open
}

/// Cell lengths of the decoupled-time estimate, guest ns: 10 us, 100 us, 1 ms, one audio block
/// (64 frames at 44.1 kHz), 10 ms.
const CELL_NS: [u64; 5] = [10_000, 100_000, 1_000_000, 1_451_247, 10_000_000];

/// One cell length's sums (`SchedProf::cells`): both cores free inside a cell, meeting only at
/// its ends.
#[derive(Default, Clone, Copy)]
struct Cells {
    cur: u64,
    /// The current cell: master turns, slave turns, work between turns, ns; bridge activity.
    m: u64,
    s: u64,
    b: u64,
    bridge: bool,
    /// Over finished cells: count, cells with bridge activity, sum of max(m, s), sum of the
    /// between-turn work, sum of max(m, s + b) (that work on the slave's side).
    n: u64,
    n_bridge: u64,
    max: u64,
    between: u64,
    max_sb: u64,
}

impl Cells {
    fn close(&mut self) {
        if self.m + self.s + self.b > 0 {
            self.n += 1;
            self.n_bridge += self.bridge as u64;
            self.max += self.m.max(self.s);
            self.between += self.b;
            self.max_sb += self.m.max(self.s + self.b);
        }
        (self.m, self.s, self.b, self.bridge) = (0, 0, 0, false);
    }
}

/// The turn probe's clock (`SchedProf::turn`).
#[derive(Default)]
struct TurnClock {
    t0: Option<Instant>,
    ns: [u64; 2],
}

impl SchedProf {
    /// The machine's turn probe for this profile.
    fn probe(&self) -> bus::TurnProbe {
        let t = self.turn.clone();
        Box::new(move |k: usize, end: bool| {
            let mut t = t.borrow_mut();
            if end {
                if let Some(t0) = t.t0.take() {
                    t.ns[k.min(1)] += t0.elapsed().as_nanos() as u64;
                }
            } else {
                t.t0 = Some(Instant::now());
            }
        })
    }

    /// One quantum's turns by class: `solo` (the machine ran one core up to a coarse quantum),
    /// `fine`, the cores running at its start, and the cycles each core executed in it.
    fn add_class(
        &mut self,
        solo: bool,
        fine: bool,
        mask: u8,
        cyc: [u64; 2],
        q_ns: u64,
        start_ns: u64,
    ) {
        let ns = std::mem::take(&mut self.turn.borrow_mut().ns);
        for (c, len) in self.cells.iter_mut().zip(CELL_NS) {
            let k = start_ns / len;
            if k != c.cur {
                c.close();
                c.cur = k;
            }
            c.m += ns[0];
            c.s += ns[1];
            c.b += q_ns.saturating_sub(ns[0] + ns[1]);
        }
        let k = match (solo, mask, fine) {
            (true, ..) => 0,
            (false, 3, true) => 1,
            (false, 3, false) => 2,
            (false, 1, true) => 3,
            (false, 2, true) => 4,
            (false, 1, false) => 5,
            (false, 2, false) => 6,
            _ => 7,
        };
        let c = &mut self.class[k];
        c[0] += 1;
        c[1] += ns[0];
        c[2] += ns[1];
        c[3] += ns[0].max(ns[1]);
        c[4] += cyc[0];
        c[5] += cyc[1];
        c[6] += q_ns;
    }

    /// Core `k`'s MMR hook for this profile: notes accesses to a device that receives from the
    /// other core ([`receives_from_peer`]), then passes every event to `inner`, the hook the
    /// board installs anyway, if any.
    fn touch_hook(&self, k: usize, mut inner: Option<cpu_api::MmrHook>) -> cpu_api::MmrHook {
        let t = self.touch[k].clone();
        Box::new(move |ev: &MmrEvent<'_>| {
            let kind = receives_from_peer(k, ev);
            if kind != 0 {
                t.set(t.get() | kind);
            }
            if let Some(h) = inner.as_mut() {
                h(ev);
            }
        })
    }

    /// One fine quantum for `schedsens:`: its phase, class bits, guest and host ns.
    fn add_sens(&mut self, phase: usize, class: u16, guest_ns: u64, host_ns: u64) {
        if self.sens.is_empty() {
            self.sens = vec![[0; 3]; SENS_PHASES * SENS_CLASSES];
        }
        let e = &mut self.sens[phase * SENS_CLASSES + usize::from(class)];
        e[0] += 1;
        e[1] += guest_ns;
        e[2] += host_ns;
    }

    /// `schedgap:`: note the bridge at the end of a quantum ending at `now_ns`.
    fn note_gap(&mut self, now_ns: u64, b: BridgeNow) {
        let last = self.gap_last;
        let changed = last.is_none_or(|(_, c, burst, _)| c != b.changes || burst != b.burst);
        if !changed {
            return;
        }
        if let Some((t, _, burst, off)) = last {
            if burst || off {
                let gap = now_ns - t;
                self.gaps.resize(64, 0);
                self.gaps[63 - gap.max(1).leading_zeros() as usize] += 1;
                let top = if b.burst || b.off_rest {
                    &mut self.gap_inside
                } else {
                    &mut self.gap_end
                };
                top.push((gap, t));
                top.sort_unstable_by(|a, b| b.cmp(a));
                top.truncate(GAP_TOP);
            }
        }
        self.gap_last = Some((now_ns, b.changes, b.burst, b.off_rest));
    }

    /// The `schedgap:` lines.
    fn report_gap(&self) -> String {
        let hist: Vec<String> = (0..self.gaps.len())
            .filter(|&k| self.gaps[k] > 0)
            .map(|k| format!("2^{k}:{}", self.gaps[k]))
            .collect();
        let top = |v: &[(u64, u64)]| {
            v.iter()
                .map(|(g, t)| format!("{g}@{t}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        format!(
            "schedgap: quiet gaps in flight (guest ns, by power of two) {}\n\
             schedgap: longest inside an exchange (gap@start ns) {}\n\
             schedgap: longest before the wires' return to rest {}",
            hist.join(" "),
            top(&self.gap_inside),
            top(&self.gap_end)
        )
    }

    /// `schedsens:` lines: per phase, every class of fine quanta seen (quanta, guest ns, host
    /// ns), then the two-core totals and the parts an exact timestamped channel between the
    /// cores would still run in step: `lead` where the master can receive (`SENS_M_PA6`,
    /// `SENS_M_PC5`, `SENS_M_TOUCH` or `SENS_BURST`) while the slave runs, `both` where the
    /// slave can receive too (`SENS_S_PB15`, `SENS_S_TOUCH` or `SENS_BURST`).
    fn report_sens(&self) -> String {
        let mut s = String::new();
        let names = ["boot<750ms", "boot>=750ms", "os"];
        let both_run = SENS_M_RUN | SENS_S_RUN;
        for (p, name) in names.iter().enumerate() {
            let mut sums = [[0u64; 3]; 3];
            let mut classes = String::new();
            for c in 0..SENS_CLASSES {
                let Some(e) = self.sens.get(p * SENS_CLASSES + c).filter(|e| e[0] > 0) else {
                    continue;
                };
                classes += &format!(" {c:03x}:{}/{}/{}", e[0], e[1], e[2]);
                let c = c as u16;
                if c & both_run != both_run {
                    continue;
                }
                let lead = c & (SENS_M_PA6 | SENS_M_PC5 | SENS_M_TOUCH | SENS_BURST) != 0;
                let follow = c
                    & (SENS_S_PB15 | SENS_S_TOUCH | SENS_BURST | SENS_S_ARMED | SENS_S_BOOT_RX)
                    != 0;
                for (k, on) in [true, lead, lead && follow].into_iter().enumerate() {
                    if on {
                        for (a, b) in sums[k].iter_mut().zip(e) {
                            *a += b;
                        }
                    }
                }
            }
            s += &format!(
                "schedsens: {name} fine2 {} {} {} lead {} {} {} both {} {} {} (quanta, guest ns, \
                 host ns); classes{classes}\n",
                sums[0][0],
                sums[0][1],
                sums[0][2],
                sums[1][0],
                sums[1][1],
                sums[1][2],
                sums[2][0],
                sums[2][1],
                sums[2][2]
            );
        }
        s.pop();
        s
    }

    /// Bridge activity seen after the last quantum: its cells count as carrying link traffic.
    fn cell_bridge(&mut self) {
        for c in self.cells.iter_mut() {
            c.bridge = true;
        }
    }

    /// `schedcell:` per cell length: cells, cells with bridge activity, and the sums over
    /// cells of max(t_m, t_s), of the between-turn work and of max(t_m, t_s + between), ns.
    fn report_cells(&self) -> String {
        let mut s = String::from("schedcell:");
        for (c, len) in self.cells.iter().zip(CELL_NS) {
            let mut c = *c;
            c.close();
            s += &format!(
                " {len} ns {} cells {} bridge max {} between {} max_sb {};",
                c.n, c.n_bridge, c.max, c.between, c.max_sb
            );
        }
        s
    }

    fn report_class(&self) -> String {
        let mut s = String::from("schedclass:");
        let names = [
            "solo", "fine2", "coarse2", "fine1m", "fine1s", "coarse1m", "coarse1s", "none",
        ];
        for (k, name) in names.iter().enumerate() {
            let c = &self.class[k];
            s += &format!(
                " {name} {} quanta t_m {} t_s {} max {} ns cyc {} {} q {};",
                c[0], c[1], c[2], c[3], c[4], c[5], c[6]
            );
        }
        s
    }

    fn add(&mut self, fine: bool, host_ns: u64, executed: u64, running: usize) {
        let k = fine as usize;
        if fine {
            self.fine_running[running.min(2)] += 1;
        }
        self.host_ns[k] += host_ns;
        self.executed[k] += executed;
        self.quanta[k] += 1;
    }

    fn trigger(&mut self, why: u64, opens: bool) {
        let e = self.triggers.entry(why).or_default();
        e.0 += 1;
        e.1 += opens as u64;
    }

    fn report(&self) -> String {
        let mut s = String::from("schedprof:");
        for (k, name) in [(0, "coarse"), (1, "fine")] {
            s += &format!(
                " {name} {} quanta {} ms host {} instr ({} ns/quantum);",
                self.quanta[k],
                self.host_ns[k] / 1_000_000,
                self.executed[k],
                self.host_ns[k] / self.quanta[k].max(1)
            );
        }
        s += &format!(" fine by running cores {:?};", self.fine_running);
        let mut t: Vec<_> = self.triggers.iter().collect();
        t.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
        for (a, (n, o)) in t.iter().take(24) {
            s += &format!(" {}:{:08x}:{n}/{o}", **a >> 32, **a & 0xffff_ffff);
        }
        s
    }
}

/// Whether an MMR write is bridge activity: GPIO ports A-C (the bridge pins PA4/PA6, PB2/PC5,
/// PC11/PB15; HRM Table A-45..A-47, 0x2004_0000..0x2004_017f) or SPI0/SPI2 (the bridge SPI on
/// the master and the slave; HRM Tables A-55, A-57).
pub fn is_bridge_mmr(addr: u32) -> bool {
    (0x2004_0000..0x2004_0180).contains(&addr)
        || (devices::spi::SPI0_BASE..devices::spi::SPI0_BASE + 0x100).contains(&addr)
        || (devices::spi::SPI2_BASE..devices::spi::SPI2_BASE + 0x100).contains(&addr)
}

/// The machine's event hook for the board: a fired event of the bridge SPI on either core (the
/// master's SPI0 burst completing, the slave's SPI2 told its words were clocked) is bridge
/// activity, like a bridge MMR write ([`QuantumPolicy`]).
fn bridge_event_hook(marks: [Rc<RefCell<Marks>>; 2]) -> bus::EventHook {
    Box::new(move |e: &bus::FiredEvent| {
        let spi = if e.core == MASTER {
            ids::SPI0
        } else {
            ids::SPI2
        };
        if e.device == DeviceId(spi) {
            if let Some(mk) = marks.get(e.core.0 as usize) {
                let mut mk = mk.borrow_mut();
                mk.bridge = true;
                mk.bridge_why = u32::MAX;
            }
        }
    })
}

/// The OS boot steps, in order (Firmware Architecture §Boot sequence): `main_init_bfm`'s on the
/// master, `main_init_bfs`'s on the slave. Names as in the OS function table.
pub const BFM_STEPS: &[&str] = &[
    "main_init",
    "main_init_bfm",
    "init_rtc",
    "init_cdc",
    "init_nordic",
    "synchronize_clocks",
    "init_command_routing",
    "init_log_system",
    "init_leds",
    "init_midi_log",
    "init_i2c",
    "init_pmic",
    "init_filesystem",
    "init_data",
    "init_engines",
    "init_tuning",
    "init_db",
    "init_user_disk",
    "scan_presets",
    "init_samples",
    "init_gui",
    "synchronize_cpus",
    "init_screens",
    "create_controllers",
    "init_sequencer",
    "init_input_handler",
    "init_usb",
    "init_controllers",
];
/// The slave's.
pub const BFS_STEPS: &[&str] = &[
    "main_init",
    "main_init_bfs",
    "init_filesystem",
    "init_command_handler",
    "init_i2c",
    "init_amp",
    "init_amp_request",
    "init_amp_start",
    "init_codec_power",
    "init_codec",
    "init_audio",
    "init_cv",
    "init_logging",
    "init_engines",
    "init_tuning",
    "init_blit",
];

/// The slave's input levels at power-on, ports A to C: PA2 low (the slave strap), PB15 high (the
/// master's select released), PA4 and PB2 high while inputs (`slave.rs`). With `irq_idle_high`
/// (the default) two of the audio interrupt inputs, active low, read high as well, their chips
/// not asserting: PB4 (the codec's) and PC14 (the headphone DAC's), which a unit's slave read high
/// at the test OS's monitor. The third, PA15 (the class-D amplifier's), is low until the amplifier
/// drives it (`Twi::wire_class_d`).
fn slave_inputs(strict: &crate::strict::StrictSection) -> [u32; 3] {
    let mut inputs = [
        crate::slave::SLAVE_PA4,
        1 << 15 | crate::slave::SLAVE_PB2,
        0,
    ];
    if strict.irq_idle_high {
        inputs[1] |= 1 << 4;
        inputs[2] |= 1 << 14;
    }
    inputs
}

/// `[os]`: the OS board.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsSection {
    /// `emmc`: a card image (`opxy-mkemmc`'s output); else one is built from `os`.
    pub emmc: Option<PathBuf>,
    /// `os`: the OS loader stream (`os.ldr`) to build the card from.
    pub os: Option<PathBuf>,
    /// `content`: the yaffs2 volume's directory for the built card.
    pub content: Option<PathBuf>,
    /// `user_area`: a card container whose user area (the yaffs2 and FAT volumes) replaces the
    /// card's when the file exists; the boot partitions stay those of `emmc` or `os`. The
    /// window's storage browser keeps the files added to the unit there
    /// (`docs/frontend.md`, "Storage"); a missing file is the card as built.
    pub user_area: Option<PathBuf>,
    /// `functions`: the OS function table (`addr<TAB>name`); `[names] functions` is the
    /// bootloader's.
    pub functions: Option<PathBuf>,
    /// `stall_ms`: the stall window, guest ms.
    pub stall_ms: Option<u64>,
    /// `log_from_ms`: write every entry, MMR access and model line from this guest time on
    /// to `master.log`/`slave.log` (the time is the quantum's start).
    pub log_from_ms: Option<u64>,
    /// `fine_quantum_ns`: the quantum after bridge activity (0: none); see [`QuantumPolicy`].
    pub fine_quantum_ns: Option<u64>,
    /// `fine_window_us`: how long it lasts after the last activity, guest us (`"window"`).
    pub fine_window_us: Option<u64>,
    /// `fine_policy`: `"events"` (the default: fine while a bridge transfer is in flight) or
    /// `"window"` (the legacy window after bridge activity); see [`QuantumPolicy`].
    pub fine_policy: Option<String>,
    /// `fine_idle_us`: under `"events"`, how long bridge wires off rest with no change and no
    /// burst keep the fine window open, guest us (0: while they stay off rest); see
    /// [`DEFAULT_FINE_IDLE_US`].
    pub fine_idle_us: Option<u64>,
    /// `overrun`: the turn-end cap, instructions (0: exact budgets); see [`DEFAULT_OVERRUN`].
    pub overrun: Option<u64>,
    /// `restore`: a board snapshot (`os_snap`) to start from instead of reset.
    pub restore: Option<PathBuf>,
    /// `fast_start_ms`: the guest time the window saves its fast-start snapshot at (the OS's
    /// main screen; `docs/frontend.md` "Fast start"). The window's only; no guest effect.
    pub fast_start_ms: Option<u64>,
    /// `crc_table`: the guest address of the CRC-8 table the PSoC and Nordic peers frame
    /// with, for an image other than the factory's; it replaces the factory candidates
    /// (`devices::teserial`).
    pub crc_table: Option<u32>,
    /// `crc_whiten`: the CRC's input whitening, `crc = t[crc ^ b ^ whiten]` (default 0).
    pub crc_whiten: Option<u8>,
    /// `crc`: `"s06"` (the only value), the PSoC and Nordic peers compute the check byte from
    /// the parameters of S-06.003 and read no table from the guest; refused beside `crc_table`
    /// or `crc_whiten`. The choice for a run where more than one image talks to the peers in one
    /// boot (`devices::teserial`).
    pub crc: Option<String>,
    /// `reset_memory`: `"kept"` (the default) or `"lost"`, what a system or hardware reset does
    /// to L1, L2 and DDR before the boot ROM's own initialisation (`os_reset::ResetMemory`).
    pub reset_memory: Option<String>,
    /// `otp`: the master's OTP contents, read from the file the key names when the board file
    /// is loaded (`rom::otp`'s format; `docs/board.md` "OTP contents"); none is the empty
    /// stub. Configuration, not state: a snapshot does not carry it, the config hash does.
    pub otp: Option<rom::Otp>,
    /// `otp_slave`: the slave's, likewise (each chip has its own OTP).
    pub otp_slave: Option<rom::Otp>,
    /// `emmc_flush_ns`: how long a FLUSH_CACHE switch keeps the card busy, ns (default the
    /// card's program time, 0; `docs/devices/rsi.md` "Cache and flush").
    pub emmc_flush_ns: Option<u64>,
    /// `emmc_flush_fail`: the FLUSH_CACHE switches that fail, by 1-based number over the run.
    pub emmc_flush_fail: Vec<u32>,
    /// `emmc_cache`: the card advertises a volatile cache and holds writes in it while
    /// CACHE_CTRL is on (default off: EXT_CSD as before).
    pub emmc_cache: bool,
    /// `read_faults = false` (this field `true`): the master's reads of the MMR addresses that
    /// faulted on a unit read storage, as before the measurement. The default (no key, or
    /// `true`, this field `false`): they raise EXCAUSE 0x2E as on the unit
    /// (`bus::MeasuredReads::bf703_master`, `docs/devices/measured.md`), and leave the owning
    /// block's address error status (`bus::AddrErrors::bf703_master`). The slave is not
    /// measured and keeps storage either way.
    pub no_read_faults: bool,
    /// `id_registers = false` (this field `true`): the measured read-only constants (the
    /// CoreSight components' identification registers, `DSPID`, `L1DM_SRAM_BASE_ADDR`, revision
    /// IDs) read storage, as before the measurement. The default: they read the values a unit's master
    /// showed, on both cores (`bus::measured`, `constants.tsv`; the slave is a BF703 of its own
    /// and read the same `DSPID` and `L1DM_SRAM_BASE_ADDR`).
    pub no_id_registers: bool,
    /// `reset_values = false` (this field `true`): the MMRs that no device model gives a value
    /// come out of power-on as 0, as before the measurement. The default: those whose reset
    /// value the HRM gives and a unit showed start with it, each core with what its own read
    /// pass showed (`bus::measured::reset_values`, `reset_values_slave`,
    /// `docs/devices/measured.md`), and those of `bus::measured::reset_values_hand`, where the
    /// unit's reading and a register diagram or a public description agree.
    pub no_reset_values: bool,
    /// `write_masks = false` (this field `true`): a write to an MMR that falls to the backing
    /// store keeps every bit, as before the measurement. The default: the registers of
    /// `bus::WriteMasks::bf703` keep only the bits a unit kept and the HRM gives as R/W, on
    /// both cores (`docs/devices/measured.md`).
    pub no_write_masks: bool,
}

/// Build the card `opxy-mkemmc --os <os> [--content <dir>]` builds, with its default
/// (fixed) times so the image is a function of the inputs.
pub fn build_emmc(os: &Path, content: Option<&Path>) -> Result<EmmcImage, String> {
    let os_a = std::fs::read(os).map_err(|e| format!("{}: {e}", os.display()))?;
    let opt = BuildOptions {
        os_a,
        os_b: None,
        active: Partition::Boot1,
        boot_size_mult: emmc::DEFAULT_BOOT_SIZE_MULT,
        content: content.map(Path::to_path_buf),
        content_at: "content".into(),
        tree: images::yaffs::TreeOptions::default(),
        yaffs_time: 0x5f00_0000,
        fat: FatMode::Format {
            vsn: emmc::default_fat_vsn(),
            dir: None,
            time: images::fat::fat_time(1980, 1, 1, 0, 0, 0),
        },
    };
    emmc::build(&opt)
        .map(|(img, _)| img)
        .map_err(|e| format!("emmc: {e}"))
}

/// Model lines of the periodic tick (the bootloader's and the OS's timer), not kept.
const PERIODIC: &[&str] = &[
    "timer7 tick",
    "sec raise 12",
    "interrupt 11 ->",
    devices::core_timer::EXPIRED_LINE,
];

/// The entries [`Marks::tail`] keeps.
const TAIL: usize = 48;
/// Its ring's size: a power of two, at least [`TAIL`].
const TAIL_RING: usize = 64;

/// How many `bootkernel` lines [`Marks`] keeps of one stream. A longer stream's end is not kept,
/// and if that holds what ties it to an image it just is not tied.
const LOAD_KEEP: usize = 256;

/// One MMR's counts in [`Marks`].
#[derive(Clone, Copy, Debug, Default)]
struct MmrCount {
    /// The OS's reads and writes (from `ram_boot` on), for the MMR audit.
    reads: u64,
    writes: u64,
    /// Reads since the last new entry (valid while `epoch` is the marks' epoch) and the last
    /// value read.
    epoch: u64,
    polled: u64,
    last: u64,
}

/// One core's progress, filled by its hooks.
#[derive(Debug, Default)]
pub struct Marks {
    /// The bootloader's names, then (from the `ram_boot` entry on) the OS's.
    boot_names: BTreeMap<u32, String>,
    os_names: BTreeMap<u32, String>,
    ram_boot: Option<u32>,
    /// When the core entered `ram_boot` (the hand-over to the ROM's `BootKernel` and the OS),
    /// or, with no `ram_boot` in the bootloader's table, the end of the turn in which the ROM
    /// finished loading the OS ([`OsBoard::os_loaded`]).
    pub os_ns: Option<u64>,
    /// Entries seen, per table (the bootloader's, the OS's): a bitmap, since this hook runs on
    /// every CALL of both cores.
    pub(crate) seen: [AddrSet; 2],
    /// Per table, the addresses named `boot_step_begin`.
    bsb: [Vec<u32>; 2],
    /// Distinct function entries.
    pub distinct: u64,
    /// The time of the last new entry.
    pub last_new_ns: u64,
    /// The last new entries: (time, name or address).
    pub recent: VecDeque<(u64, Rc<str>)>,
    /// Their addresses, one per entry of `recent` (`[report] only`: a label may be a name).
    pub(crate) recent_at: VecDeque<u32>,
    /// The OS boot steps entered, first time each: (time, name).
    pub steps: Vec<(u64, String)>,
    /// Their addresses, one per entry of `steps`.
    pub(crate) steps_at: Vec<u32>,
    /// `boot_step_begin` calls.
    pub boot_step_calls: u64,
    /// Per MMR: the OS's reads and writes and the reads since the last new entry, in one map
    /// so a read costs one lookup ([`Marks::top_polled`], [`Marks::touched`]).
    mmrs: U32Map<MmrCount>,
    /// New entries so far: an [`MmrCount`]'s `polled` counts only while its `epoch` is this.
    epoch: u64,
    /// The model's last lines, the periodic ones (the timer's tick and its interrupt) left
    /// out.
    pub lines: VecDeque<String>,
    /// How many have ever been kept there (`[report] only`: which came before the gate opened).
    pub(crate) lines_n: u64,
    /// The `bootkernel` lines of the boot stream last started, up to [`LOAD_KEEP`]
    /// (`[report] only`: they outlast the ring, and a load can be tied to an image).
    pub(crate) load: Vec<String>,
    /// The last entries, new or not, in a ring of [`TAIL_RING`] (`tail_n` written so far): (time,
    /// whether in the OS's table, address); see [`Marks::tail`] for their labels.
    tail: Vec<(u64, bool, u32)>,
    tail_n: usize,
    /// Log every entry, MMR access and model line from this time on (`[os] log_from_ms`).
    log_from: Option<u64>,
    pub(crate) now: u64,
    /// That log.
    pub log: Vec<String>,
    /// A bridge MMR write ([`is_bridge_mmr`]) since the board last looked.
    bridge: bool,
    /// The last such trigger's address (`u32::MAX`: a bridge SPI event), for `EMU_XY_SCHEDPROF`.
    bridge_why: u32,
    /// `boot_step_begin`'s address in the OS table.
    boot_step_begin: Option<u32>,
    /// Label pointers seen, not yet read: (time, address).
    pending_labels: Vec<(u64, u32)>,
    /// The labels the OS passed to `boot_step_begin`, in order: (time, label).
    pub labels: Vec<(u64, String)>,
    /// The guest addresses they were read from, one per entry of `labels`.
    pub(crate) labels_at: Vec<u32>,
    /// Per DMA channel, from the OS on: the first and last `dmaN done` model line's time and
    /// their count. Times are the hook's notion of now (a function entry's or the quantum's).
    pub dma_done: BTreeMap<u32, (u64, u64, u64)>,
    /// Per interrupt level, the core's same-level entries (`[strict] self_nest`, the core's
    /// `nested <level> at <pc>` line): their count, the first one's time and interrupted PC, and
    /// where that PC was in the table current then (the bootloader's or the OS's).
    pub nested: BTreeMap<u8, (u64, u64, u32, String)>,
    /// Hook calls: function entries, MMR events (accesses and model lines); `EMU_XY_STATS`.
    pub calls: (u64, u64),
}

/// Take both cores' bridge marks at a quantum's end, for one [`QuantumPolicy::activity`] at
/// that end: (the first marked core's trigger, `core << 32 | address`, for `EMU_XY_SCHEDPROF`;
/// how many cores were marked). Consuming both at once leaves no mark for a later quantum, so
/// the window's end is a function of the turns, not of where a run stops and restores
/// (a second mark left set would be state the snapshot lacks).
fn take_bridge_marks(marks: &[Rc<RefCell<Marks>>; 2]) -> (Option<u64>, usize) {
    let mut first = None;
    let mut n = 0;
    for (k, mk) in marks.iter().enumerate() {
        let mut mk = mk.borrow_mut();
        if std::mem::take(&mut mk.bridge) {
            n += 1;
            first.get_or_insert((k as u64) << 32 | u64::from(mk.bridge_why));
        }
    }
    (first, n)
}

impl Marks {
    pub(crate) fn table(&self) -> &BTreeMap<u32, String> {
        self.names(self.os_ns.is_some())
    }

    /// The bootloader's table (`os` false) or the OS's.
    fn names(&self, os: bool) -> &BTreeMap<u32, String> {
        if os {
            &self.os_names
        } else {
            &self.boot_names
        }
    }

    /// An entry's label: its name in the table, else its address.
    fn label(&self, os: bool, pc: u32) -> String {
        match self.names(os).get(&pc) {
            Some(n) => n.clone(),
            None => format!("{pc:08x}"),
        }
    }

    /// The last entries, new or not: (time, name or address).
    pub fn tail(&self) -> impl Iterator<Item = (u64, String)> + '_ {
        let n = self.tail_n.min(TAIL);
        (self.tail_n - n..self.tail_n).map(|k| {
            let (t, os, pc) = self.tail[k & (TAIL_RING - 1)];
            (t, self.label(os, pc))
        })
    }

    /// [`Marks::tail`] with each entry's sequence number and address: (seq, time, address, name
    /// or address).
    pub(crate) fn tail_at(&self) -> impl Iterator<Item = (usize, u64, u32, String)> + '_ {
        let n = self.tail_n.min(TAIL);
        (self.tail_n - n..self.tail_n).map(|k| {
            let (t, os, pc) = self.tail[k & (TAIL_RING - 1)];
            (k, t, pc, self.label(os, pc))
        })
    }

    /// Where these marks stand as the core arrives at the entry, with its registers.
    fn opening(&self, now_ns: u64, regs: Regs) -> crate::os_only::Opened {
        crate::os_only::Opened {
            at_ns: now_ns,
            tail: self.tail_n,
            distinct: self.distinct,
            steps: self.steps.len(),
            labels: self.labels.len() + self.pending_labels.len(),
            lines: self.lines_n,
            regs,
        }
    }

    /// The nearest named function at or below `pc` in the current table, as `name+off`.
    pub fn locate(&self, pc: u32) -> String {
        match self.table().range(..=pc).next_back() {
            Some((a, n)) => format!("{n}+{:#x}", pc - a),
            None => format!("{pc:08x}"),
        }
    }

    /// `k` times the entries `pcs` in order, as `k × pcs.len()` calls of [`Marks::entry`] would
    /// leave the marks (the core's `func_entry_repeat`, W1: the trips of a wait loop it
    /// skipped). Repetitions run one by one until one changes nothing but the counters and the
    /// ring (no new entry, no hand-over to the OS, no log): every later one is that one again,
    /// so the rest only count and write the ring, whose last [`TAIL_RING`] writes are all that
    /// stay.
    fn entry_repeat(&mut self, now: u64, pcs: &[u32], k: u64, steps: &[&str]) {
        let mut done = 0;
        while done < k {
            let (distinct, os) = (self.distinct, self.os_ns.is_some());
            for &pc in pcs {
                self.entry(now, pc, steps);
            }
            done += 1;
            let logging = self.log_from.is_some_and(|t| now >= t);
            if self.distinct == distinct && self.os_ns.is_some() == os && !logging {
                break;
            }
        }
        let rest = k - done;
        if rest == 0 || pcs.is_empty() {
            return;
        }
        let os = self.os_ns.is_some();
        let t = usize::from(os);
        let m = pcs.len() as u64;
        let total = rest * m;
        self.now = now;
        self.calls.0 += total;
        let steps_per = pcs.iter().filter(|pc| self.bsb[t].contains(pc)).count() as u64;
        self.boot_step_calls += rest * steps_per;
        // The ring: the writes that leave something, in order (each write is entry `j` of the
        // repeated sequence, `j` counted from the start of the rest).
        let ring = TAIL_RING as u64;
        let first = if self.tail.len() < TAIL_RING {
            0
        } else {
            total.saturating_sub(ring)
        };
        let mut j = first;
        while j < total {
            if self.tail.len() == TAIL_RING && total - j > ring {
                j = total - ring;
                continue;
            }
            let pc = pcs[(j % m) as usize];
            let at = (self.tail_n + j as usize) & (TAIL_RING - 1);
            if at < self.tail.len() {
                self.tail[at] = (now, os, pc);
            } else {
                self.tail.push((now, os, pc));
            }
            j += 1;
        }
        self.tail_n += total as usize;
    }

    // This hook and `mmr` run on every CALL and MMR access of both cores (about 50 M and
    // 28 M calls in the 6 s boot). The hot path allocates nothing: an entry is a bitmap test
    // and a ring write, an MMR read one lookup in a map with a two-multiply hash; everything
    // that formats, allocates or searches (new entries, the log, model lines) is out of line
    // so it does not weigh on the hot path's code.
    fn entry(&mut self, now: u64, pc: u32, steps: &[&str]) {
        if self.os_ns.is_none() && Some(pc) == self.ram_boot {
            self.os_ns = Some(now);
        }
        self.now = now;
        let os = self.os_ns.is_some();
        let t = usize::from(os);
        self.calls.0 += 1;
        let new = self.seen[t].insert(pc);
        if self.log_from.is_some_and(|t| now >= t) {
            self.log_entry(now, os, pc);
        }
        let k = self.tail_n & (TAIL_RING - 1);
        if k < self.tail.len() {
            self.tail[k] = (now, os, pc);
        } else {
            self.tail.push((now, os, pc));
        }
        self.tail_n += 1;
        if self.bsb[t].contains(&pc) {
            self.boot_step_calls += 1;
        }
        if new {
            self.new_entry(now, os, pc, steps);
        }
    }

    #[cold]
    #[inline(never)]
    fn log_entry(&mut self, now: u64, os: bool, pc: u32) {
        let label = self.label(os, pc);
        self.log.push(format!("{now} E {label}"));
    }

    #[cold]
    #[inline(never)]
    fn new_entry(&mut self, now: u64, os: bool, pc: u32, steps: &[&str]) {
        let label: Rc<str> = self.label(os, pc).into();
        self.distinct += 1;
        self.last_new_ns = now;
        self.epoch += 1;
        if os && steps.contains(&&*label) {
            self.steps.push((now, label.to_string()));
            self.steps_at.push(pc);
        }
        if self.recent.len() == 12 {
            self.recent.pop_front();
            self.recent_at.pop_front();
        }
        self.recent.push_back((now, label));
        self.recent_at.push_back(pc);
    }

    /// The `n` MMRs with the most OS accesses: `address=reads/writes`, most first (diagnostics).
    fn mmr_top(&self, n: usize) -> String {
        let mut v: Vec<(u32, u64, u64)> = self
            .mmrs
            .iter()
            .map(|(a, c)| (*a, c.reads, c.writes))
            .collect();
        v.sort_by_key(|e| (std::cmp::Reverse(e.1 + e.2), e.0));
        let top: Vec<String> = v
            .iter()
            .take(n)
            .map(|(a, r, w)| format!("{a:#010x}={r}/{w}"))
            .collect();
        top.join(", ")
    }

    pub(crate) fn mmr(&mut self, ev: &MmrEvent<'_>) {
        self.calls.1 += 1;
        if self.log_from.is_some_and(|t| self.now >= t) {
            self.log_mmr(ev);
        }
        let os = self.os_ns.is_some();
        match ev {
            MmrEvent::Read { addr, value, .. } => {
                let e = self.mmrs.entry(*addr).or_default();
                e.reads += u64::from(os);
                if e.epoch != self.epoch {
                    e.epoch = self.epoch;
                    e.polled = 0;
                }
                e.polled += 1;
                e.last = *value;
            }
            MmrEvent::Write { addr, .. } => {
                if os {
                    self.mmrs.entry(*addr).or_default().writes += 1;
                }
                if is_bridge_mmr(*addr) {
                    self.bridge = true;
                    self.bridge_why = *addr;
                }
            }
            MmrEvent::Line(l) => self.line(l),
        }
    }

    #[cold]
    #[inline(never)]
    fn log_mmr(&mut self, ev: &MmrEvent<'_>) {
        let l = match ev {
            MmrEvent::Read { addr, value, .. } => format!("R {addr:08x} {value:x}"),
            MmrEvent::Write { addr, value, .. } => format!("W {addr:08x} {value:x}"),
            MmrEvent::Line(l) => format!("L {l}"),
        };
        self.log.push(format!("{} {l}", self.now));
    }

    /// A model line: a DMA channel's `dmaN done` (from the OS on), and the last non-periodic
    /// lines.
    #[inline(never)]
    pub(crate) fn line(&mut self, l: &str) {
        if let Some(r) = l.strip_prefix("nested ") {
            self.nested_line(r);
        }
        if self.os_ns.is_some() {
            let ch = l
                .strip_prefix("dma")
                .and_then(|r| r.strip_suffix(" done"))
                .and_then(|n| n.parse::<u32>().ok());
            if let Some(ch) = ch {
                let now = self.now;
                let e = self.dma_done.entry(ch).or_insert((now, now, 0));
                e.1 = now;
                e.2 += 1;
            }
        }
        if PERIODIC.iter().any(|p| l.starts_with(p)) || l == "rti" {
            return;
        }
        if matches!(l.as_bytes().first(), Some(b'b' | b'r')) {
            if crate::os_only::is_stream_start(l) {
                self.load.clear();
            }
            if l.starts_with("bootkernel ") && self.load.len() < LOAD_KEEP {
                self.load.push(l.to_string());
            }
        }
        self.lines_n += 1;
        // the oldest line's buffer takes the new one: no allocation once the ring is full
        let mut s = if self.lines.len() == 24 {
            self.lines.pop_front().unwrap_or_default()
        } else {
            String::new()
        };
        s.clear();
        s.push_str(l);
        self.lines.push_back(s);
    }

    #[cold]
    #[inline(never)]
    fn nested_line(&mut self, r: &str) {
        let parsed = r
            .split_once(" at ")
            .and_then(|(lv, pc)| Some((lv.parse::<u8>().ok()?, u32::from_str_radix(pc, 16).ok()?)));
        if let Some((level, pc)) = parsed {
            if !self.nested.contains_key(&level) {
                let at = self.locate(pc);
                self.nested.insert(level, (0, self.now, pc, at));
            }
            if let Some(e) = self.nested.get_mut(&level) {
                e.0 += 1;
            }
        }
    }

    /// A ROM call the model is about to serve. `boot_step_begin(char *label)` hands its label
    /// to the ROM's `strncpy` before anything else, so a ROM call returning into it carries
    /// the label in R1.
    // observed: boot_step_begin moves its argument from R0 to R1, sets R0 to a stack buffer
    // and R2 to 0x20, and calls the ROM's strncpy (0x040232e4) first (objdump of the OS at the
    // `functions.tsv` address of boot_step_begin).
    fn rom_call(&mut self, _rom_pc: u32, regs: &Regs) {
        if self.os_ns.is_none() {
            return;
        }
        if let Some(b) = self.boot_step_begin {
            if regs.rets > b && regs.rets < b + 0x40 {
                self.pending_labels.push((self.now, regs.r[1]));
            }
        }
    }

    /// Marks with these tables, for the filter's tests (`os_only`).
    #[cfg(test)]
    pub(crate) fn for_test(
        boot_names: BTreeMap<u32, String>,
        os_names: BTreeMap<u32, String>,
    ) -> Marks {
        Marks {
            boot_names,
            os_names,
            ..Marks::default()
        }
    }

    /// A function entry, for the filter's tests.
    #[cfg(test)]
    pub(crate) fn test_entry(&mut self, now: u64, pc: u32) {
        self.entry(now, pc, &[]);
    }

    /// The first `dmaN done` of the OS on `channel`: (first, last, count).
    pub fn dma(&self, channel: u32) -> Option<(u64, u64, u64)> {
        self.dma_done.get(&channel).copied()
    }

    /// Whether the label `l` was passed to `boot_step_begin`.
    pub fn labelled(&self, l: &str) -> bool {
        self.labels.iter().any(|(_, x)| x == l)
    }

    /// Whether the function `name` of the bootloader's table (`os` false) or the OS's has
    /// been entered.
    pub fn entered(&self, os: bool, name: &str) -> bool {
        self.names(os)
            .iter()
            .any(|(&a, n)| n == name && self.seen[usize::from(os)].contains(a))
    }

    /// The furthest OS boot step entered.
    pub fn furthest(&self) -> Option<&str> {
        self.steps.last().map(|(_, s)| s.as_str())
    }

    /// Every MMR the OS touched (from `ram_boot` on), in address order: (address, reads,
    /// writes).
    pub fn touched(&self) -> Vec<(u32, u64, u64)> {
        let mut v: Vec<(u32, u64, u64)> = self
            .mmrs
            .iter()
            .filter(|(_, c)| c.reads + c.writes > 0)
            .map(|(&a, c)| (a, c.reads, c.writes))
            .collect();
        v.sort_unstable_by_key(|&(a, _, _)| a);
        v
    }

    /// The most-read MMRs since the last new entry: (address, reads, last value).
    pub fn top_polled(&self, n: usize) -> Vec<(u32, u64, u64)> {
        let mut v: Vec<(u32, u64, u64)> = self
            .mmrs
            .iter()
            .filter(|(_, c)| c.epoch == self.epoch && c.polled > 0)
            .map(|(&a, c)| (a, c.polled, c.last))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(n);
        v
    }
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The guest-time limit.
    Limit,
    /// The caller's condition.
    Reached,
    /// No new function entry on any core for the stall window.
    Stall,
    /// A core halted or faulted, or the ROM model stopped: (core, what).
    Halt(u8, String),
    /// The machine has nothing to run.
    Stuck,
}

/// The master's GPIO input levels at power-up (ports A, B, C).
///
/// - PA2 high: the master strap (observed on the firmware's two-CPU boot).
/// - PA6 and PC5 at the slave's released levels (busy, no attention).
/// - PA8 high: PA8 is the panel's reset and a board-revision strap (with PA0). `// observed:`
///   at about 0.75 s the OS makes PA0, PA2 and PA8 inputs to sample them (`PORTA_DIR_CLR`
///   `0x105`, `INEN_SET`, a `PORTA_DATA` read), and later drives PA8 high again
///   (its pin set-up at `0x8c0c9020`) without re-initialising the panel: its TE set-up at
///   `0x8c0c97f4` takes its "init_pt2 already done" path from the bootloader's record at
///   `0x8fffff00` (+0x28 = 1). With the strap pulled down the panel is reset there and stays
///   dark, so the strap must idle high on a working unit. Revision `{0xff, 4, 5, 6}[PA8:PA0]`
///   = 5, which the OS's `dsp_revision >= 5` assert (`cv_midi.cpp`) also needs; PA0 low
///   is a choice (the real unit's board revision is not yet known). The reference
///   scenarios (`slave.rs`, golden) keep PA8 low as their references do.
pub const MASTER_INPUTS: [u32; 3] = [
    crate::slave::STRAP_PA2 | 1 << 6 | 1 << devices::display::PIN_RESET,
    0,
    1 << 5,
];

/// The OP-1 Field's GPIO input levels at power-up (ports A, B, C). It has no straps. PA8, the
/// panel's reset, is high as on the OP-XY ([`MASTER_INPUTS`]); the interrupt lines of the FM radio
/// (PA2), the codec (PC11) and the other chip on PA1 are active low and idle high; the class-D
/// amplifier's, PC14, is low until the amplifier drives it (`Twi::wire`).
pub const OP1F_INPUTS: [u32; 3] = [
    1 << 1 | 1 << 2 | 1 << devices::display::PIN_RESET,
    0,
    1 << 11,
];

/// What watches the board (`docs/board.md` §Observers): each observer installs the hooks it
/// needs when the board is built, and a hook nobody asked for is not installed. None of them
/// changes the guest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observers {
    /// The progress marks behind `os_report.txt` and `mmr_*.tsv`: function entries, MMR
    /// counts, model lines, `boot_step_begin` labels, the backing-store audit.
    pub report: bool,
    /// The stall detector's entry tracking ([`End::Stall`]).
    pub stall: bool,
    /// `[os] log_from_ms`'s entry and MMR log.
    pub log: bool,
    /// The `EMU_XY_STATS` lines; [`OsBoard::new`] also turns it on when that is set.
    pub stats: bool,
    /// The master's UART0/1 bytes (`devices::link`), behind `link.log` ([`OsBoard::link_log`]).
    pub link: bool,
}

impl Observers {
    /// Nothing watched: the plain run (the window, `emu-xy run` with no output).
    pub const NONE: Observers = Observers {
        report: false,
        stall: false,
        log: false,
        stats: false,
        link: false,
    };
    /// The report, the stall detector and the link capture.
    pub const REPORT: Observers = Observers {
        report: true,
        stall: true,
        log: true,
        stats: false,
        link: true,
    };

    /// Whether the function-entry hook is needed.
    fn entries(&self) -> bool {
        self.report || self.stall || self.log || self.stats
    }

    /// Whether the MMR hooks are needed for an observer.
    fn mmrs(&self) -> bool {
        self.report || self.log || self.stats
    }
}

/// The OS board.
pub struct OsBoard {
    /// The unit: how many cores `m` has, and what is on their buses. The per-core pairs below keep
    /// an unused second entry on a unit with one.
    pub(crate) model: Model,
    pub(crate) m: Machine,
    pub(crate) now: Rc<Cell<u64>>,
    pub(crate) marks: [Rc<RefCell<Marks>>; 2],
    pub(crate) policy: QuantumPolicy,
    /// What the `"events"` policy reads of the bridge.
    pub(crate) bridge: BridgeState,
    /// Host-time profile of the schedule (`EMU_XY_SCHEDPROF` only).
    pub(crate) prof: Option<Box<SchedProf>>,
    /// What watches the board ([`Observers`]).
    pub(crate) obs: Observers,
    /// Whether any hook feeds the marks (an observer's, or the `"window"` policy's MMR hooks).
    hooked: bool,
    /// Per turn: (the turn's end, the fine window's end after it), when a caller asked for it
    /// ([`OsBoard::log_windows`]); an observer, not state, never in a snapshot.
    window_log: Option<Vec<(u64, u64)>>,
    /// Whether fine quanta run together ([`OsBoard::joint_quanta`]; `EMU_XY_TURNS=off`: each by
    /// itself, for comparisons). Not state: the guest is the same either way.
    join_quanta: bool,
    /// Of each core, whether PINT masks the bridge's wires, and the MMR writes
    /// (`SystemBus::mmr_writes`) this was asked at.
    pins_shut: [(u64, bool); 2],
    /// Whether each bus's backing-store audit is on (from the core's `ram_boot` on).
    pub(crate) audit_on: [bool; 2],
    /// What a snapshot's header says of the configuration (`os_snap::config_hash`).
    pub(crate) config_ident: u64,
    /// What it says of the images (`os_snap::image_hash`), once something asked: hashing a card
    /// of 136 MB takes a fifth of a second of the start, and only snapshots use it
    /// ([`OsBoard::snapshot_ident`]).
    pub(crate) images_ident: std::cell::OnceCell<u64>,
    /// The configuration hashes the same board file had under earlier defaults, with what the
    /// restore says of a snapshot that has one (`os_snap::former_config_hashes`).
    pub(crate) ident_former: Vec<(u64, &'static str)>,
    /// Inputs sent through [`OsBoard::send`] so far (a replay from a snapshot skips them).
    pub(crate) sent: u64,
    /// The guest time of the machine snapshot the board was restored from, if it was
    /// (`os_snap`, `OsBoard::restore_machine`): the report says its marks start there.
    /// Diagnostics, not board state.
    pub(crate) from_machine: Option<u64>,
    /// The card, shared with the slave's RSI.
    pub card: devices::rsi::CardHandle,
    /// The master's SPI flash contents, shared with its SPI2 (`os_images`).
    pub flash: devices::flash::FlashView,
    pub(crate) io: OsIo,
    /// The host on the master's USB0 cable (`[usb] host`), if any.
    pub usb: Option<crate::os_usb::UsbHost>,
    /// The master's link capture ([`Observers::link`]).
    link: Option<devices::link::LinkCapture>,
    /// Resets: the power-on inputs, the RCUs' requests, the log (`os_reset`).
    pub(crate) resets: crate::os_reset::Resets,
    /// `[os] otp`/`otp_slave` as `os_report.txt` names them (items and lengths, never the
    /// bytes), or empty without either key.
    otp_line: String,
    /// `[nordic]` as `os_report.txt` names it, or empty without the table.
    nordic_line: String,
    /// `[psoc]` as `os_report.txt` names it, or empty without the table.
    psoc_line: String,
    /// `[report] only`: what the report and the run's end may show (`os_only`). No effect on the
    /// guest: not in the config hash or a snapshot.
    only: Option<crate::os_only::ReportOnly>,
    /// `[dcache] stop`: end the run at the checker's first corruption.
    dcache_stop: bool,
    /// Each core's gate (`[report] entry`, `os_only`): state of the report, not of the guest.
    gates: [Gate; 2],
}

/// One core's gate.
#[derive(Clone, Debug, Default)]
struct Gate {
    /// Open: where the core's records stood at its arrival.
    opened: Option<crate::os_only::Opened>,
    /// Other code was at the entry address this quantum: the trap is lifted until it ends.
    lifted: bool,
}

fn names(path: Option<&Path>, rom: Option<&Path>) -> Result<BTreeMap<u32, String>, String> {
    Ok(NameTable::load(path, rom, 0)?.names.into_iter().collect())
}

fn check(got: DeviceId, want: u16, what: &str) -> Result<(), String> {
    if got == DeviceId(want) {
        Ok(())
    } else {
        Err(format!("{what}: id {} (wanted {want})", got.0))
    }
}

/// Device ids on each bus (the subset is 0..=7: SEC 0, GPIO 1, PINT 2, timer 3, DMA 4,
/// SPI2 5, SPI0 6, UART 7).
pub(crate) mod ids {
    pub const SEC: u16 = 0;
    pub const GPIO: u16 = 1;
    pub const DMA: u16 = 4;
    pub const SPI2: u16 = 5;
    pub const SPI0: u16 = 6;
    pub const MIRROR: u16 = 8;
    /// The chip's first device (CGU0); the master's has seven (with the display), the slave's
    /// six.
    pub const CHIP: u16 = 9;
    /// The chip's MDMA streams (`chip::install`'s sixth device), MDMA0's partner on each bus.
    pub const MDMA: u16 = CHIP + 5;
    pub const M_SPORT1: u16 = 16;
    pub const M_TWI: u16 = 17;
    pub const S_RSI: u16 = 15;
    pub const S_SPORT0: u16 = 16;
    pub const S_TWI: u16 = 17;
    /// The core timer (core MMRs, IVTMR), one per bus.
    pub const CORE_TIMER: u16 = 18;
    /// USB0 (`os_usb`), the master only.
    pub const M_USB: u16 = 19;
    /// The OP-1 Field's CPU has the master's devices, with the card's controller in the place of
    /// the bridge's mirror.
    pub const ONE_RSI: u16 = MIRROR;
}

/// The chip's power-on state (HRM: `RCU_STAT` after a hardware reset, Table 35-x via
/// `rcu::POWER_ON_CAUSE`; `CGU_CTL`/`CGU_DIV` reset values, Table A-3, `Cgu::power_on`).
/// The registers the boot ROM's preboot leaves on a chip whose `RCU_BCODE` is `bcode`
/// (`rom::preboot::registers` and `msg_set`; `docs/rom.md`, "Preboot's registers"): at power-on
/// and after each reset ([`crate::os_reset`]).
pub(crate) fn apply_preboot(b: &mut SystemBus, bcode: u32) {
    for (a, v) in rom::preboot::registers(bcode) {
        b.mmr_init(a, v);
    }
    let set = rom::preboot::msg_set(bcode);
    if set != 0 {
        // through the RCU, which holds `MSG`; an untraced write, as the ROM model's own
        let _ = cpu_api::Bus::write_untraced(
            b,
            devices::rcu::MSG_SET,
            cpu_api::Width::B4,
            u64::from(set),
        );
    }
}

fn chip_config(
    bmode: u32,
    display: bool,
    pacing: Option<DmaPacing>,
    file: &BoardFile,
) -> ChipConfig {
    let (model, strict) = (file.model, &file.strict);
    ChipConfig {
        bmode,
        dma_pacing: pacing,
        rcu_echo: strict.rcu_hardware,
        power_on_cause: devices::rcu::POWER_ON_CAUSE,
        cgu_state: Some((devices::cgu::POWER_ON_CTL, devices::cgu::POWER_ON_DIV)),
        display,
        panel_dc: match model {
            Model::OpXy | Model::Tx6 => devices::display::PIN_DC,
            Model::Op1Field => devices::display::PIN_DC_OP1F,
        },
        ..ChipConfig::default()
    }
}

/// What [`slave_bus`] takes of the board.
struct SlaveParts<'a> {
    file: &'a BoardFile,
    hz: u64,
    pacing: Option<DmaPacing>,
    hook: Option<cpu_api::MmrHook>,
    link: &'a devices::bridge::SpiLinkHandle,
    watch: &'a Rc<BridgeWatch>,
    tdm: devices::sport::TdmLinkHandle,
    codec: &'a devices::sport::CodecPortHandle,
    card: &'a devices::rsi::CardHandle,
    rsi: RsiConfig,
    /// The master GPIO's labels of the bridge's two wires from the slave.
    pa6: usize,
    attention: usize,
}

/// A chip's reset request, its RCU and its RTC.
type ResetParts = (devices::rcu::ResetSignal, DeviceId, DeviceId);

/// The card's controller as the board file has it, on `core`.
fn rsi_config(file: &BoardFile, core: usize) -> RsiConfig {
    let os = file.os.clone().unwrap_or_default();
    let mut c = RsiConfig {
        flush_ns: os.emmc_flush_ns,
        flush_fail: os.emmc_flush_fail,
        cache: os.emmc_cache,
        ..RsiConfig::default()
    };
    file.strict.emmc(&mut c);
    c.flag_done |= file.dcache.for_core(core).check;
    c
}

/// The OP-XY's slave: the storage, the codec's port, the audio chips' control bus and its end of
/// the bridge.
fn slave_bus(p: SlaveParts<'_>) -> Result<(SystemBus, ResetParts), String> {
    let SlaveParts {
        file,
        hz,
        pacing,
        link,
        watch,
        tdm,
        codec,
        card,
        ..
    } = p;
    let d = DeviceId;
    let mut sb = SystemBus::new(SLAVE, MemoryMap::bf703());
    sb.set_mmr_hook(p.hook);
    let mut c = Config::new();
    c.cclk_hz = hz;
    c.dma_pacing = pacing;
    c.inputs = slave_inputs(&file.strict);
    c.dma_sid = crate::slave::SLAVE_DMA_SID.iter().copied().collect();
    file.strict.devices(&mut c);
    c.status_defaults = false;
    c.input_labels = vec!["bridge pb15".into(), "class-d irq".into()];
    let ex = Extras {
        // D7: SPI2's SPI_RDY output reaches the master through PA4 and the mirror
        spi2: Some(Box::new(
            Spi::new(
                SpiConfig::spi2_slave(),
                Role::Slave,
                link.clone(),
                d(ids::DMA),
                d(ids::SEC),
            )
            .with_rdy_gpio(d(ids::GPIO), PORT_A),
        )),
        dma_paced: vec![
            (8, d(ids::SPI2)),
            (9, d(ids::SPI2)),
            (0, d(ids::S_SPORT0)),
            (1, d(ids::S_SPORT0)),
        ],
        sec_retire_listeners: vec![
            (devices::spi::SPI2_STATUS_SID, d(ids::SPI2)),
            (devices::rsi::SID, d(ids::S_RSI)),
            (devices::twi::SID, d(ids::S_TWI)),
        ],
        gpio_listeners: vec![d(ids::MIRROR)],
        // SPORT0's half A frame sync, PA12: the slave hands it to the SPORT through FER; and
        // the class-D amplifier's enable, PA11, to the TWI's model of the chip
        gpio_pin_listeners: [(devices::sport::SPT0_AFS_PIN, ids::S_SPORT0)]
            .into_iter()
            .chain(
                file.strict
                    .irq_idle_high
                    .then_some((devices::twi::CLASS_D_ENABLE_PIN, ids::S_TWI)),
            )
            .map(|((port, pin), id)| (port, 1 << pin, d(id)))
            .collect(),
        pint2: true,
        mdma0: Some(d(ids::MDMA)),
        ..Extras::default()
    };
    let sids = bootloader::install_with(&mut sb, c, ex).map_err(|e| e.to_string())?;
    check(sids.spi2, ids::SPI2, "slave spi2")?;
    let mirror = PinMirror::new(
        "slave mirror",
        vec![
            Mirror {
                port: PORT_A,
                bit: 4,
                kind: MirrorKind::LowWhenFer,
                target_core: MASTER,
                target_gpio: d(ids::GPIO),
                target_port: PORT_A,
                target_bit: 6,
                label: p.pa6,
                delay_ns: 0,
            },
            Mirror {
                port: PORT_B,
                bit: 2,
                kind: MirrorKind::Level,
                target_core: MASTER,
                target_gpio: d(ids::GPIO),
                target_port: PORT_C,
                target_bit: 5,
                label: p.attention,
                delay_ns: 0,
            },
        ],
    )
    .with_spi_rdy(link.clone(), devices::spi::SLAVE_RDY_PIN_MUX)
    // observed: ready rests low (the slave armed for the next header), attention high
    .with_watch(
        watch.clone(),
        vec![Some((WIRE_READY, false)), Some((WIRE_ATTENTION, true))],
    );
    check(
        sb.add_device(Box::new(mirror)).map_err(|e| e.to_string())?,
        ids::MIRROR,
        "slave mirror",
    )?;
    // BMODE 2, SPI slave boot (HRM Table 35-16, `RCU_STAT.BMODE`).
    let ch = chip::install(
        &mut sb,
        d(ids::SEC),
        Some(d(ids::GPIO)),
        &chip_config(2, false, pacing, file),
    )
    .map_err(|e| e.to_string())?;
    check(ch.cgu, ids::CHIP, "slave cgu")?;
    check(ch.mdma, ids::MDMA, "slave mdma")?;
    let slave_reset = (ch.reset.clone(), ch.rcu, ch.rtc);
    let rsi = Rsi::new(card.clone(), p.rsi, d(ids::SEC));
    check(
        sb.add_device(Box::new(rsi)).map_err(|e| e.to_string())?,
        ids::S_RSI,
        "slave rsi",
    )?;
    let sport0 = Sport::new(
        SportConfig {
            fs_pins: [Some(devices::sport::SPT0_AFS_PIN), None],
            ..SportConfig::sport0_slave(SAMPLE_HZ, Some((MASTER, d(ids::M_SPORT1))))
        },
        tdm,
        Some(codec.clone()),
        d(ids::DMA),
    );
    check(
        sb.add_device(Box::new(sport0)).map_err(|e| e.to_string())?,
        ids::S_SPORT0,
        "slave sport0",
    )?;
    let mut twi = Twi::with_opxy_devices(d(ids::SEC), codec.clone());
    if file.strict.irq_idle_high {
        twi.wire_class_d(d(ids::GPIO), sids.input_labels["class-d irq"]);
    }
    check(
        sb.add_device(Box::new(twi)).map_err(|e| e.to_string())?,
        ids::S_TWI,
        "slave twi",
    )?;
    check(
        sb.add_device(Box::new(CoreTimer::new(hz)))
            .map_err(|e| e.to_string())?,
        ids::CORE_TIMER,
        "slave core timer",
    )?;
    Ok((sb, slave_reset))
}

impl OsBoard {
    /// Build both buses and the machine. `master`/`slave` are bare cores (the ROM model is
    /// wrapped around them here); `flash` the SPI flash's bytes; `card` the eMMC. A unit with one
    /// CPU (`[board] device`) runs `master` and drops `slave`.
    /// `obs` is what watches it ([`Observers`]; `stats` is also turned on by `EMU_XY_STATS`).
    pub fn new(
        file: &BoardFile,
        master: Box<dyn Cpu>,
        slave: Box<dyn Cpu>,
        flash: Vec<u8>,
        card: EmmcImage,
        obs: Observers,
    ) -> Result<OsBoard, String> {
        let mut b = OsBoard::build(file, master, slave, flash, card, obs, None)?;
        b.gates_reset();
        Ok(b)
    }

    /// [`OsBoard::new`]; with `origin` `Some((now, seq))` the board is powered on at guest time
    /// `now` with its timeline's sequence numbers from `seq` (the scratch board a reset takes
    /// its power-on state from, `os_reset`; no snapshot identity is computed for it).
    pub(crate) fn build(
        file: &BoardFile,
        master: Box<dyn Cpu>,
        slave: Box<dyn Cpu>,
        flash: Vec<u8>,
        card: EmmcImage,
        mut obs: Observers,
        origin: Option<(u64, u64)>,
    ) -> Result<OsBoard, String> {
        obs.stats |= std::env::var_os("EMU_XY_STATS").is_some() && origin.is_none();
        let config_ident = match origin {
            None => crate::os_snap::config_hash(file),
            Some(_) => 0,
        };
        let ident_former = match origin {
            None => crate::os_snap::former_config_hashes(file),
            Some(_) => Vec::new(),
        };
        let flash_file = flash.clone();
        let os = file.os.clone().unwrap_or_default();
        let boot_names = names(file.functions.as_deref(), file.rom.as_deref())?;
        let os_names = names(os.functions.as_deref(), file.rom.as_deref())?;
        let ram_boot = boot_names
            .iter()
            .find(|(_, n)| n.as_str() == "ram_boot")
            .map(|(&a, _)| a);
        let boot_step_begin = os_names
            .iter()
            .find(|(_, n)| n.as_str() == "boot_step_begin")
            .map(|(&a, _)| a);
        let hz = file.cpu.hz.unwrap_or(devices::util::DEFAULT_CCLK_HZ);
        let model = file.model;
        let one = model.cores() == 1;
        // Cores that keep exact time on memory get memory DMAs that take the unit's time.
        let pacing = (master.exact_memory_timing() && (one || slave.exact_memory_timing()))
            .then_some(DmaPacing::MEASURED);
        let link = SpiLink::new();
        let watch = BridgeWatch::new();
        let tdm = TdmLink::new();
        let codec = CodecPort::new();
        codec.borrow_mut().clocks_strict = file.strict.codec_clocks;
        codec.borrow_mut().boot_ns = file.strict.codec_boot_ns;
        if let Some(p) = &file.io.adc_wav {
            let bytes = std::fs::read(p).map_err(|e| format!("adc_wav {}: {e}", p.display()))?;
            let g = crate::os_io::read_adc_wav(&bytes, file.io.adc_at_ns)
                .map_err(|e| format!("adc_wav {}: {e}", p.display()))?;
            codec.borrow_mut().adc_signal = Some(g);
        }
        let card = CardStore::new(card);
        let now = Rc::new(Cell::new(0u64));
        let coarse = file.run.quantum_ns.unwrap_or(DEFAULT_QUANTUM_NS);
        let fine = os.fine_quantum_ns.unwrap_or(DEFAULT_FINE_QUANTUM_NS);
        let policy = if os.fine_policy.as_deref() == Some("window") {
            QuantumPolicy::new(
                coarse,
                fine,
                os.fine_window_us.unwrap_or(DEFAULT_FINE_WINDOW_US) * 1_000,
            )
        } else {
            QuantumPolicy::events(coarse, fine)
                .with_idle(os.fine_idle_us.unwrap_or(DEFAULT_FINE_IDLE_US) * 1_000)
        };
        // The `"window"` policy opens windows on bridge MMR writes, which the MMR hooks mark:
        // there they shape the schedule and are installed whatever watches.
        let mmrs = obs.mmrs() || !policy.events;
        let marks = [MASTER, SLAVE].map(|_| {
            Rc::new(RefCell::new(Marks {
                boot_names: boot_names.clone(),
                os_names: os_names.clone(),
                ram_boot,
                boot_step_begin,
                log_from: os.log_from_ms.filter(|_| obs.log).map(|ms| ms * 1_000_000),
                bsb: [&boot_names, &os_names].map(|t| {
                    t.iter()
                        .filter(|(_, n)| n.as_str() == "boot_step_begin")
                        .map(|(&a, _)| a)
                        .collect()
                }),
                ..Marks::default()
            }))
        });
        let mmr_hook = |k: usize| -> Option<cpu_api::MmrHook> {
            let mk = marks[k].clone();
            mmrs.then(|| -> cpu_api::MmrHook {
                Box::new(move |ev: &MmrEvent<'_>| mk.borrow_mut().mmr(ev))
            })
        };
        let d = DeviceId;

        // The master.
        let link_capture = obs.link.then(devices::link::LinkLog::shared);
        let mut mb = SystemBus::new(MASTER, MemoryMap::bf703());
        mb.set_mmr_hook(mmr_hook(0));
        let mut c = Config::new();
        c.cclk_hz = hz;
        c.dma_pacing = pacing;
        // The flash device is built here rather than by the subset, so the board keeps a view
        // of its contents (`flash`, `os_images`).
        let nor = devices::flash::NorFlash::new(
            images::flash::FlashImage::parse(flash)
                .map_err(|e| format!("flash: {e}"))?
                .data,
            c.flash_id.clone(),
        );
        let flash_view = nor.view();
        c.inputs = if one { OP1F_INPUTS } else { MASTER_INPUTS };
        c.status_defaults = false;
        c.input_labels = if one {
            vec!["class-d irq".into(), "fm irq".into()]
        } else {
            vec!["bridge pa6".into(), "bridge attention".into()]
        };
        c.dma_sid.insert(2, devices::sport::DMA2_SID);
        c.dma_sid.insert(3, devices::sport::DMA3_SID);
        c.dma_sid.insert(16, devices::mdma::DMA16_SID);
        c.dma_sid.insert(17, devices::mdma::DMA17_SID);
        file.strict.devices(&mut c);
        let mut ex = Extras {
            // the OP-1 Field uses no SPI0: it keeps the subset's own, with nothing on it
            spi0: (!one).then(|| -> Box<dyn bus::Device> {
                Box::new(Spi::new(
                    SpiConfig::spi0(),
                    Role::Master {
                        peer: (SLAVE, d(ids::SPI2)),
                    },
                    link.clone(),
                    d(ids::DMA),
                    d(ids::SEC),
                ))
            }),
            spi2: Some(Box::new(devices::spi2::Spi2::new(nor, d(ids::SEC)))),
            dma_paced: [
                (4, d(ids::SPI0)),
                (5, d(ids::SPI0)),
                (2, d(ids::M_SPORT1)),
                (3, d(ids::M_SPORT1)),
            ]
            .into_iter()
            .filter(|&(_, dev)| !(one && dev == d(ids::SPI0)))
            .collect(),
            sec_retire_listeners: [(devices::twi::SID, d(ids::M_TWI))]
                .into_iter()
                .chain(crate::os_usb::retire_listeners(d(ids::M_USB)))
                .chain(one.then_some((devices::rsi::SID, d(ids::ONE_RSI))))
                .collect(),
            gpio_listeners: if one {
                Vec::new()
            } else {
                vec![d(ids::MIRROR)]
            },
            // the class-D amplifier's enable, to the TWI's model of the chip
            gpio_pin_listeners: one
                .then_some(devices::twi::CLASS_D_ENABLE_PIN_OP1F)
                .map(|(port, pin)| (port, 1 << pin, d(ids::M_TWI)))
                .into_iter()
                .collect(),
            pint2: true,
            mdma0: Some(d(ids::MDMA)),
            link: link_capture.clone(),
            ..Extras::default()
        };
        // The peers behind input queues (`os_io`), one queue injection each.
        let mut pc = PsocConfig {
            op1_field: one,
            ..PsocConfig::default()
        };
        let mut nc = NordicConfig::default();
        if let Some(a) = os.crc_table {
            pc.crc_table_addrs = vec![a];
            nc.crc_table_addrs = vec![a];
        }
        pc.crc_whiten = os.crc_whiten.unwrap_or(0);
        nc.crc_whiten = pc.crc_whiten;
        pc.crc_computed = file.peers_compute_crc();
        nc.crc_computed = pc.crc_computed;
        pc.crc_check = file.strict.peer_crc;
        nc.crc_check = file.strict.peer_crc;
        // `[nordic]`: the info and DFU behaviour; without it `silent`, a peer that answers no DFU
        nc.dfu = file.nordic.clone().unwrap_or_default();
        nc.cclk_hz = hz;
        // `[psoc]`: the PSoC's own bootloader; without it `none`, a peer without one
        pc.boot = file.psoc.clone().unwrap_or_default();
        pc.cclk_hz = hz;
        let psoc = PsocPeer::new(pc);
        let psoc_view = psoc.view();
        let psoc_boot = psoc.boot_view();
        let nordic = NordicPeer::new(nc);
        let nordic_sink = nordic.sink();
        let mut queues = Vec::new();
        for (uart, peer) in [
            (0u8, Box::new(psoc) as Box<dyn devices::dma::DmaEndpoint>),
            (1, Box::new(nordic)),
        ] {
            let (port, queue) = InputPort::new(peer);
            ex.endpoints.insert(tx_dma(uart), Box::new(port));
            let inject = c.injects.len() as u32;
            c.injects.push((uart, QUEUE_ROUTE, 0, Vec::new()));
            queues.push(PortQueue { queue, inject });
        }
        let mids = bootloader::install_with(&mut mb, c, ex).map_err(|e| e.to_string())?;
        check(mids.spi0, ids::SPI0, "master spi0")?;
        if one {
            let rsi = Rsi::new(card.clone(), rsi_config(file, 0), d(ids::SEC));
            check(
                mb.add_device(Box::new(rsi)).map_err(|e| e.to_string())?,
                ids::ONE_RSI,
                "rsi",
            )?;
        } else {
            let mirror = PinMirror::new(
                "master mirror",
                vec![Mirror {
                    port: PORT_C,
                    bit: 11,
                    kind: MirrorKind::Level,
                    target_core: SLAVE,
                    target_gpio: d(ids::GPIO),
                    target_port: PORT_B,
                    target_bit: 15,
                    label: 0, // the slave's "bridge pb15"
                    delay_ns: 0,
                }],
            )
            // observed: CS rests high between transfers (`bridge.md` "Fine windows")
            .with_watch(watch.clone(), vec![Some((WIRE_CS, true))]);
            check(
                mb.add_device(Box::new(mirror)).map_err(|e| e.to_string())?,
                ids::MIRROR,
                "master mirror",
            )?;
        }
        let ch = chip::install(
            &mut mb,
            d(ids::SEC),
            Some(d(ids::GPIO)),
            &chip_config(devices::rcu::BMODE_SPI_MASTER, true, pacing, file),
        )
        .map_err(|e| e.to_string())?;
        check(ch.cgu, ids::CHIP, "master cgu")?;
        check(ch.mdma, ids::MDMA, "master mdma")?;
        let panel = ch.panel.clone();
        let master_reset = (ch.reset.clone(), ch.rcu, ch.rtc);
        let sport1 = if one {
            // the codec's port itself, clocked by the codec
            Sport::new(
                SportConfig {
                    frame_hz: Some(SAMPLE_HZ),
                    snapshot_link: true,
                    ..SportConfig::sport1_master()
                },
                tdm.clone(),
                Some(codec.clone()),
                d(ids::DMA),
            )
        } else {
            Sport::new(SportConfig::sport1_master(), tdm.clone(), None, d(ids::DMA))
        };
        check(
            mb.add_device(Box::new(sport1)).map_err(|e| e.to_string())?,
            ids::M_SPORT1,
            "master sport1",
        )?;
        let twi = if one {
            let mut t = Twi::with_op1f_devices(d(ids::SEC), codec.clone());
            t.wire(devices::twi::Wire {
                addr: devices::twi::ADDR_CLASS_D,
                gpio: d(ids::GPIO),
                irq: devices::twi::CLASS_D_IRQ_PIN_OP1F,
                label: mids.input_labels["class-d irq"],
                enable: Some(devices::twi::CLASS_D_ENABLE_PIN_OP1F),
            });
            t.wire(devices::twi::Wire {
                addr: devices::fm::ADDR_FM,
                gpio: d(ids::GPIO),
                irq: devices::fm::FM_IRQ_PIN,
                label: mids.input_labels["fm irq"],
                enable: None,
            });
            t
        } else {
            Twi::new(d(ids::SEC), devices::twi::DEFAULT_SCLK_HZ)
        };
        check(
            mb.add_device(Box::new(twi)).map_err(|e| e.to_string())?,
            ids::M_TWI,
            "master twi",
        )?;
        check(
            mb.add_device(Box::new(CoreTimer::new(hz)))
                .map_err(|e| e.to_string())?,
            ids::CORE_TIMER,
            "master core timer",
        )?;
        let usb = crate::os_usb::install(&mut mb, d(ids::SEC), file.usb.as_ref())?;
        check(usb.id, ids::M_USB, "master usb")?;

        // The slave, on a unit that has one.
        let (mut sb, slave_reset) = match one {
            true => (None, None),
            false => {
                let (sb, reset) = slave_bus(SlaveParts {
                    file,
                    hz,
                    pacing,
                    hook: mmr_hook(1),
                    link: &link,
                    watch: &watch,
                    tdm: tdm.clone(),
                    codec: &codec,
                    card: &card,
                    rsi: rsi_config(file, 1),
                    pa6: mids.input_labels["bridge pa6"],
                    attention: mids.input_labels["bridge attention"],
                })?;
                (Some(sb), Some(reset))
            }
        };

        // The ROM data both OSes read (the C library's tables): the model executes nothing
        // in the ROM window, which otherwise reads as zeros.
        for b in std::iter::once(&mut mb).chain(sb.as_mut()) {
            rom::data::install(b).map_err(|e| e.to_string())?;
        }
        if model == Model::Op1Field {
            rom::data::install_op1f(&mut mb).map_err(|e| e.to_string())?;
        }
        // `[strict] ram_fill`: the power-on RAM is the word, and the ROM's memory
        // initialisation (at power-on `BCODE` is 0) zeroes L2 and L1 again
        if file.strict.ram_fill.is_some() {
            for b in std::iter::once(&mut mb).chain(sb.as_mut()) {
                file.strict.power_on_ram(b, false, 0);
            }
        }

        // The cores: the functional ROM model around each, the hooks.
        let wrap = |mut cpu: Box<dyn Cpu>, k: usize, model: RomModel| -> Box<dyn Cpu> {
            let mk = marks[k].clone();
            let n = now.clone();
            let steps: &'static [&'static str] = if k == 0 { BFM_STEPS } else { BFS_STEPS };
            let (mk2, n2) = (mk.clone(), n.clone());
            let func_entry: Option<cpu_api::PcHook> = obs.entries().then(|| -> cpu_api::PcHook {
                Box::new(move |pc| mk.borrow_mut().entry(n.get(), pc, steps))
            });
            // The same marks for a run of repeated entries at once (W1).
            let func_entry_repeat = obs.entries().then(|| -> cpu_api::RepeatHook {
                Box::new(move |pcs, k| mk2.borrow_mut().entry_repeat(n2.get(), pcs, k, steps))
            });
            cpu.set_hooks(Hooks {
                func_entry,
                func_entry_repeat,
                mmr: mmr_hook(k),
                ..Hooks::none()
            });
            let mut core = RomCore::new(cpu, model);
            if obs.report {
                let mk = marks[k].clone();
                core.set_call_observer(Some(Box::new(move |pc, regs| {
                    mk.borrow_mut().rom_call(pc, regs)
                })));
            }
            core.reset(rom::ENTRY_RESET);
            Box::new(core)
        };
        let div = file.rom_i64_div_remainder;
        let (mut master, mut slave) = (master, slave);
        file.strict.apply(master.as_mut())?;
        file.strict.apply(slave.as_mut())?;
        file.strict.bus(&mut mb, d(ids::SEC));
        if let Some(sb) = &mut sb {
            file.strict.bus(sb, d(ids::SEC));
        }
        // CAN0 and CAN1 at rest, on both chips (`devices::can`): the last devices, stateless, so
        // no other device's id and no snapshot changes
        for b in std::iter::once(&mut mb).chain(sb.as_mut()) {
            for k in 0..2 {
                b.add_device(Box::new(devices::can::Can::new(k)))
                    .map_err(|e| e.to_string())?;
            }
        }
        // the read faults measured on the master only (the slave's read pass skipped them);
        // the constants, reset values and write masks on both (a BF703 each)
        if !os.no_read_faults || !os.no_id_registers {
            mb.set_measured_reads(Some(bus::MeasuredReads::bf703_master(
                !os.no_read_faults,
                !os.no_id_registers,
            )));
        }
        if let Some(sb) = sb.as_mut().filter(|_| !os.no_id_registers) {
            sb.set_measured_reads(Some(bus::MeasuredReads::bf703_master(false, true)));
        }
        if !os.no_read_faults {
            mb.set_addr_errors(Some(bus::AddrErrors::bf703_master()));
        }
        if !os.no_reset_values {
            for &(a, v) in bus::measured::reset_values() {
                mb.mmr_init(a, v);
            }
            if let Some(sb) = &mut sb {
                for &(a, v) in bus::measured::reset_values_slave() {
                    sb.mmr_init(a, v);
                }
            }
            for &(a, v, cores) in bus::measured::reset_values_hand() {
                if cores.has(0) {
                    mb.mmr_init(a, v);
                }
                if let Some(sb) = sb.as_mut().filter(|_| cores.has(1)) {
                    sb.mmr_init(a, v);
                }
            }
        }
        if !os.no_write_masks {
            mb.set_write_masks(Some(bus::WriteMasks::bf703()));
            if let Some(sb) = &mut sb {
                sb.set_write_masks(Some(bus::WriteMasks::bf703()));
            }
        }
        mb.set_dcache(file.dcache.for_core(0));
        if let Some(sb) = &mut sb {
            sb.set_dcache(file.dcache.for_core(1));
        }
        let mcore = wrap(
            master,
            0,
            RomModel::new()
                .with_i64_div_remainder(div)
                .with_otp(os.otp.clone().unwrap_or_else(|| default_otp(model))),
        );
        let mut mcore = mcore;
        let mut slave = sb.map(|sb| {
            let core = wrap(
                slave,
                1,
                RomModel::new()
                    .with_i64_div_remainder(div)
                    .with_otp(os.otp_slave.clone().unwrap_or_default())
                    .with_link(Box::new(RomLink::new(link.clone()))),
            );
            (core, sb)
        });
        file.strict
            .reset_cycles(std::iter::once(&mut mcore).chain(slave.as_mut().map(|(core, _)| core)));
        let bridge = BridgeState {
            watch: watch.clone(),
            link: link.clone(),
        };
        let mut m = Machine::new(coarse);
        m.set_overrun(os.overrun.unwrap_or(DEFAULT_OVERRUN));
        if m.add_core(mcore, mb, hz) != MASTER {
            return Err("core ids".into());
        }
        if let Some((core, sb)) = slave {
            if m.add_core(core, sb, hz) != SLAVE {
                return Err("core ids".into());
            }
        }
        if let Some((now, seq)) = origin {
            m.replace_timeline(bus::Timeline::starting_at(now, seq));
        }
        m.reset_devices();
        // the boot ROM's preboot on each chip, as it leaves the registers before the first
        // instruction runs (at power-on `BCODE` is 0)
        for &core in cores_of(model) {
            m.with_bus(core, |b| apply_preboot(b, 0));
        }
        m.set_event_hook(Some(bridge_event_hook(marks.clone())));
        // What `run_inner` acts on between quanta that an access can change: the bridge as the
        // policy sees it, and a reset asked for. The slave's boot stream counts in the bridge's
        // changes, so the quantum that sends it a byte runs its turn.
        m.set_turn_mark(Some(Rc::new({
            let bridge = BridgeState {
                watch: watch.clone(),
                link: link.clone(),
            };
            let resets: Vec<_> = std::iter::once(&master_reset)
                .chain(&slave_reset)
                .map(|r| r.0.clone())
                .collect();
            move || {
                let b = bridge.now();
                let asked = resets.iter().filter(|r| r.peek().is_some()).count() as u64;
                b.changes << 3 | u64::from(b.burst) << 2 | asked
            }
        })));
        if policy.events && policy.fine_ns > 0 {
            m.set_edge_signal(Some(watch.edge_signal()));
        }
        let prof: Option<Box<SchedProf>> =
            std::env::var_os("EMU_XY_SCHEDPROF").map(|_| Box::default());
        if let Some(p) = &prof {
            m.set_turn_probe(Some(p.probe()));
            // the same observer hooks as above, wrapped to note what receives from the peer
            for (k, &core) in cores_of(model).iter().enumerate() {
                m.bus_mut(core)
                    .set_mmr_hook(Some(p.touch_hook(k, mmr_hook(k))));
            }
        }
        usb.plug(&mut m, MASTER);
        let nordic_in = queues.pop().ok_or("queues")?;
        let psoc_in = queues.pop().ok_or("queues")?;
        let io = OsIo {
            display: panel,
            psoc: psoc_view,
            nordic: nordic_sink,
            psoc_boot,
            codec,
            sample_hz: SAMPLE_HZ,
            psoc_in,
            nordic_in,
            dma: mids.dma,
            usb: usb.host.as_ref().map(|h| (h.script.clone(), h.id)),
            rcu: master_reset.1,
        };
        let otp_line = if os.otp.is_none() && os.otp_slave.is_none() {
            String::new()
        } else {
            let say = |o: &Option<rom::Otp>| o.as_ref().map_or("none".into(), rom::Otp::summary);
            format!(
                "otp: master {}; slave {}\n",
                say(&os.otp),
                say(&os.otp_slave)
            )
        };
        // `[nordic]`, named in `os_report.txt` only when given
        let nordic_line = file.nordic.as_ref().map_or(String::new(), |n| {
            format!(
                "nordic: {} (sw_version {}, bl_version {}, boot_slot {}, enter {} ms, exit {} ms, reply {} ms)\n",
                n.behaviour.name(),
                n.sw_version,
                n.bl_version,
                n.boot_slot,
                n.enter_ns / 1_000_000,
                n.exit_ns / 1_000_000,
                n.reply_ns / 1_000_000
            )
        });
        // `[psoc]`, named in `os_report.txt` only when given (not the key or silicon values)
        let psoc_line = file.psoc.as_ref().map_or(String::new(), |p| {
            format!(
                "psoc: {} (check {}, arrays [{}], enter {} ms, return {} ms, application {}, app_valid {}, version {}, before_enter {})\n",
                p.behaviour.name(),
                p.check.name(),
                p.arrays_text(),
                p.enter_ns / 1_000_000,
                p.return_ns / 1_000_000,
                p.application.as_ref().map_or("none".to_string(), |a| format!("{} rows", a.rows.len())),
                p.app_valid.map_or("from the application", |v| if v { "true" } else { "false" }),
                p.version.as_deref().unwrap_or("none"),
                p.before_enter.name()
            )
        });
        // a unit with one chip has no second signal to take: one nobody gives
        let slave_reset = slave_reset.unwrap_or((
            devices::rcu::ResetSignal::new(),
            master_reset.1,
            master_reset.2,
        ));
        Ok(OsBoard {
            model,
            only: file.report_only.clone(),
            dcache_stop: file.dcache.cfg.stop,
            gates: Default::default(),
            psoc_line,
            nordic_line,
            otp_line,
            m,
            now,
            marks,
            policy,
            bridge,
            prof,
            obs,
            hooked: mmrs || obs.entries(),
            window_log: None,
            pins_shut: [(u64::MAX, false); 2],
            join_quanta: !std::env::var("EMU_XY_TURNS").is_ok_and(|v| v == "off"),
            audit_on: [false; 2],
            config_ident,
            images_ident: std::cell::OnceCell::new(),
            ident_former,
            sent: 0,
            from_machine: None,
            card,
            flash: flash_view,
            io,
            usb: usb.host,
            link: link_capture,
            resets: crate::os_reset::Resets {
                file: file.clone(),
                flash: flash_file,
                signals: [master_reset.0, slave_reset.0],
                rcu: [master_reset.1, slave_reset.1],
                rtc: [master_reset.2, slave_reset.2],
                memory: os
                    .reset_memory
                    .as_deref()
                    .map(crate::os_reset::ResetMemory::parse)
                    .transpose()?
                    .unwrap_or_default(),
                log: Vec::new(),
            },
        })
    }

    /// `link.log`'s text: the master's UART0/1 bytes so far (`devices::link`), or `None` on a
    /// board without the link observer ([`Observers::link`]).
    pub fn link_log(&self) -> Option<String> {
        self.link.as_ref().map(|l| l.borrow().text())
    }

    /// The I/O handles (`os_io`).
    pub fn io(&self) -> OsIo {
        self.io.clone()
    }

    /// Queue `input` for guest time `at_ns` (now if earlier); returns the time used.
    pub fn send(&mut self, at_ns: u64, input: devices::script::Input) -> u64 {
        self.sent += 1;
        self.io.send(&mut self.m, at_ns, input)
    }

    /// The unit.
    pub fn model(&self) -> Model {
        self.model
    }

    /// Its cores, in turn order.
    pub fn cores(&self) -> &'static [CoreId] {
        cores_of(self.model)
    }

    /// The machine.
    pub fn machine(&mut self) -> &mut Machine {
        &mut self.m
    }

    /// The machine, to read (the window's GDB server reads the cores' registers through it).
    pub fn machine_ref(&self) -> &Machine {
        &self.m
    }

    /// The data cache checker's log and JSON summary over both chips (`[dcache]`), `None`
    /// when neither bus has the model: instructions as `pc function+offset`, DMA as the
    /// device's name and channel.
    pub fn dcache_reports(&self) -> Option<(String, String)> {
        let mut log = String::new();
        let mut json = Vec::new();
        for &core in self.cores() {
            let bus = self.m.bus(core);
            let Some(dc) = bus.dcache_model() else {
                continue;
            };
            let name = if core == MASTER { "master" } else { "slave" };
            let marks = self.marks[core.0 as usize].borrow();
            // a name far below is not this code's (a pc of the boot stage against the OS table)
            let pc = |pc: u32| {
                let at = marks.locate(pc);
                let near = at
                    .rsplit_once("+0x")
                    .and_then(|(_, off)| u32::from_str_radix(off, 16).ok())
                    .is_some_and(|off| off < 0x10000);
                if near {
                    format!("{pc:08x} {at}")
                } else {
                    format!("{pc:08x}")
                }
            };
            let source = |s: bus::dcache::Source| {
                let dev = if s == bus::dcache::Source::CORE {
                    "core-uncached".to_string()
                } else {
                    bus.device_name(s.dev).unwrap_or("?").to_string()
                };
                match s.channel {
                    bus::dcache::NO_CHANNEL => dev,
                    c => format!("{dev}/{c}"),
                }
            };
            log.push_str(&dc.report(name, &source, &pc));
            json.push(dc.summary_json(name, &source, &pc));
        }
        if json.is_empty() {
            return None;
        }
        Some((log, format!("[{}]\n", json.join(","))))
    }

    /// A core's progress (filled only by the observers that install hooks).
    pub fn marks(&self, core: CoreId) -> std::cell::Ref<'_, Marks> {
        self.marks[core.0 as usize].borrow()
    }

    /// What watches the board.
    pub fn observers(&self) -> Observers {
        self.obs
    }

    /// Run until the first turn end at or after `limit_ns` (up to a coarse quantum later; the
    /// limit never splits a turn), a stall of `stall_ns`, a halt, or `until`
    /// holds. A board without the stall observer ([`Observers::stall`]) never stalls and does
    /// not look at `stall_ns`.
    pub fn run(
        &mut self,
        limit_ns: u64,
        stall_ns: u64,
        mut until: impl FnMut(&[std::cell::Ref<'_, Marks>; 2]) -> bool,
    ) -> End {
        let end = self.run_inner(limit_ns, stall_ns, &mut until);
        // Every route a run's end takes starts here: the report's `end` line, `emu-xy run`'s own.
        let end = match &self.only {
            Some(f) => f.end(end, |c| {
                self.gates
                    .get(usize::from(c))
                    .is_some_and(|g| g.opened.is_some())
            }),
            None => end,
        };
        if self.obs.stats {
            let (st, joins) = (self.m.stats(), self.m.join_stats());
            eprintln!(
                "schedule: {} quanta ({} fine, {} ns of guest time in them, {} with both cores \
                 marked), {} joined in {} runs, {} runs ahead ({} cycles, {} vain), {} core runs, \
                 {} skips, {} solo ({} yields), executed {:?}, {} overruns ({} cycles, max {})",
                st.quanta,
                self.policy.fine_quanta,
                self.policy.fine_guest_ns,
                self.policy.both_marked,
                joins.quanta,
                joins.runs,
                joins.leads,
                joins.lead_cycles,
                joins.vain,
                joins.core_runs,
                st.skips,
                st.solo_quanta,
                st.solo_yields,
                st.executed,
                joins.overruns,
                joins.overrun_cycles,
                joins.overrun_max
            );
            eprintln!(
                "windows: {} policy, {} opened, {} fine quanta, {} ns of guest time in them, {} \
                 edge yields",
                if self.policy.events {
                    "events"
                } else {
                    "window"
                },
                self.policy.windows_opened,
                self.policy.fine_quanta,
                self.policy.fine_guest_ns,
                self.m.stats().edge_yields
            );
            let c = [0, 1].map(|k| self.marks[k].borrow().calls);
            eprintln!(
                "marks: entries {} / {}, mmr events {} / {} (master / slave)",
                c[0].0, c[1].0, c[0].1, c[1].1
            );
            // The MMR accesses the hook saw from the OS on, per address (diagnostics;
            // untraced accesses are not in them).
            for k in 0..2 {
                eprintln!("mmrtop core {k}: {}", self.marks[k].borrow().mmr_top(20));
            }
        }
        if let Some(p) = &self.prof {
            eprintln!("{}", p.report());
            eprintln!("{}", p.report_class());
            eprintln!("{}", p.report_cells());
            eprintln!("{}", p.report_sens());
            eprintln!("{}", p.report_gap());
        }
        end
    }

    /// Log every turn's end and the fine window's end after it from now on (for tests that
    /// compare schedules; [`OsBoard::window_log`]).
    pub fn log_windows(&mut self) {
        self.window_log.get_or_insert_with(Vec::new);
    }

    /// The log [`OsBoard::log_windows`] started: (turn end, fine window end), ns.
    pub fn window_log(&self) -> &[(u64, u64)] {
        self.window_log.as_deref().unwrap_or(&[])
    }

    fn run_inner(
        &mut self,
        limit_ns: u64,
        stall_ns: u64,
        until: &mut impl FnMut(&[std::cell::Ref<'_, Marks>; 2]) -> bool,
    ) -> End {
        // `until` has said so, and the run goes on to where no core is ahead of the time.
        let mut reached = false;
        loop {
            let t = self.m.now_ns();
            self.now.set(t);
            if t >= limit_ns {
                return End::Limit;
            }
            let q = self.policy.quantum(t);
            self.m.set_quantum_ns(q);
            // A lone running core may run up to a coarse quantum inside the fine window, stopping
            // as soon as it schedules an event inside it (`Machine::set_solo_ns`). Not
            // clipped at `limit_ns`: a run ends at the first turn end at or after its limit, as
            // a two-core quantum always did, so where a run stops (a snapshot, a send, a chunk)
            // does not split a turn and move the fine window's end.
            self.m.set_solo_ns(self.policy.coarse_ns);
            if self.join_quanta && q == self.policy.fine_ns && !reached && self.m.may_run_ahead() {
                self.run_ahead(limit_ns);
            }
            let turns = if self.join_quanta && self.m.follower_parked() {
                self.joint_quanta(t, q, limit_ns)
            } else {
                0
            };
            self.m.set_turns(turns);
            let joined0 = (turns > 0).then(|| self.m.join_stats().quanta);
            // `schedsens:` (a fine quantum under the profile): the receiving paths at the start
            let sens0 = (q == self.policy.fine_ns)
                .then_some(())
                .and(self.prof.as_ref())
                .map(|pr| {
                    for t in &pr.touch {
                        t.set(0);
                    }
                    self.sens_paths()
                });
            let t0 = self.prof.as_ref().map(|_| {
                let mask = self
                    .cores()
                    .iter()
                    .enumerate()
                    .filter(|(_, &c)| self.m.core_state(c) == CoreState::Running)
                    .fold(0u8, |m, (k, _)| m | 1 << k);
                let running = mask.count_ones() as usize;
                let st = self.m.stats();
                let e = st.executed.iter().sum::<u64>();
                (
                    Instant::now(),
                    e,
                    running,
                    st.solo_quanta,
                    [st.executed[0], st.executed.get(1).copied().unwrap_or(0)],
                    mask,
                )
            });
            let p = self.m.run_quantum();
            // The gate's trap suspends the turn; the quantum goes on where it stopped, with no
            // end of quantum seen by anything below.
            if let Progress::Breakpoint { core, pc } = p {
                if self.gate_stop(core, pc) {
                    continue;
                }
                // A debugger stop (a breakpoint, a watchpoint): the quantum is suspended, and
                // its end (resets, the quantum policy, the marks) is seen once, when the next
                // run completes it, as by an uninterrupted run (U11: a stop changes nothing the
                // guest does, so a run with stops replays as one without).
                let stop = self.rom_stop(core).unwrap_or_default();
                return End::Halt(core.0, format!("breakpoint {pc:08x} {stop}"));
            }
            if self.only.is_some() {
                self.gates_rearm();
            }
            if let Err(e) = self.service_resets() {
                return End::Halt(0, e);
            }
            let fine = q == self.policy.fine_ns;
            if fine {
                self.policy.fine_quanta += 1;
                if let Some(j) = joined0 {
                    self.policy.fine_quanta += self.m.join_stats().quanta - j;
                }
                self.policy.fine_guest_ns += self.m.now_ns() - t;
            }
            if let (Some((h0, e0, running, solo0, c0, mask)), Some(mut pr)) = (t0, self.prof.take())
            {
                let st = self.m.stats();
                let e = st.executed.iter().sum::<u64>() - e0;
                let solo = st.solo_quanta != solo0;
                let cyc = [
                    st.executed[0] - c0[0],
                    st.executed.get(1).copied().unwrap_or(0) - c0[1],
                ];
                let q_ns = h0.elapsed().as_nanos() as u64;
                pr.add(fine, q_ns, e, running);
                pr.add_class(solo, fine, mask, cyc, q_ns, t);
                if let Some(s0) = sens0 {
                    let mut class = s0;
                    for (k, bit) in [(0, SENS_M_TOUCH), (1, SENS_S_TOUCH)] {
                        if pr.touch[k].get() != 0 {
                            class |= bit;
                        }
                    }
                    let m = pr.touch[0].get();
                    if m & TOUCH_PIN != 0 {
                        class |= SENS_M_PIN;
                    }
                    if m & TOUCH_PINT != 0 {
                        class |= SENS_M_PINT;
                    }
                    // the paths again at the end only after an access that can change a PINT
                    // (a later change of the SEC or IMASK shows at the next quantum's start)
                    class |= if class & (SENS_M_TOUCH | SENS_S_TOUCH) != 0 {
                        self.sens_paths()
                    } else if self.bridge.link.borrow().burst_pending() {
                        SENS_BURST
                    } else {
                        0
                    };
                    if mask & 1 != 0 {
                        class |= SENS_M_RUN;
                    }
                    if mask & 2 != 0 {
                        class |= SENS_S_RUN;
                    }
                    pr.os_up = pr.os_up || self.cores().iter().all(|&c| self.os_loaded(c));
                    let phase = if pr.os_up {
                        2
                    } else if t < SENS_SPLIT_NS {
                        0
                    } else {
                        1
                    };
                    pr.add_sens(phase, class, self.m.now_ns() - t, q_ns);
                }
                self.prof = Some(pr);
            }
            let (why, marked) = take_bridge_marks(&self.marks);
            if let (Some(_), Some(pr)) = (why, self.prof.as_mut()) {
                pr.cell_bridge();
            }
            if marked == 2 {
                self.policy.both_marked += 1;
            }
            if self.policy.events {
                let b = self.bridge.now();
                if let Some(pr) = self.prof.as_mut() {
                    pr.note_gap(self.m.now_ns(), b);
                }
                self.policy.bridge(self.m.now_ns(), b);
                if self.policy.idle_ns > 0 {
                    self.bridge
                        .watch
                        .set_idle(self.policy.idle_closed(self.m.now_ns(), b.off_rest));
                }
            } else if let Some(why) = why {
                if let Some(pr) = self.prof.as_mut() {
                    pr.trigger(why, self.m.now_ns() >= self.policy.fine_until_ns);
                }
                self.policy.activity(self.m.now_ns());
            }
            if let Some(log) = self.window_log.as_mut() {
                log.push((self.m.now_ns(), self.policy.fine_until_ns));
            }
            for &core in self.cores() {
                // `[dcache] stop`: the checker saw stale data consumed or written back
                if self.dcache_stop {
                    if let Some(c) = self.m.bus(core).dcache_stopped() {
                        return End::Halt(core.0, format!("dcache: corruption ({})", c.name()));
                    }
                }
                if let CoreState::Halted(e) = self.m.core_state(core) {
                    let what = match e {
                        Exit::Halt(r) => format!("halt {r:?}"),
                        Exit::Fault(f) => format!("fault {f:?}"),
                        other => format!("{other:?}"),
                    };
                    return End::Halt(core.0, what);
                }
            }
            match p {
                Progress::Stuck => return End::Stuck,
                Progress::Breakpoint { core, pc } => {
                    let stop = self.rom_stop(core).unwrap_or_default();
                    return End::Halt(core.0, format!("breakpoint {pc:08x} {stop}"));
                }
                Progress::Ran | Progress::TimeSkipped { .. } | Progress::Stepped { .. } => {}
            }
            for (&core, mk) in cores_of(self.model).iter().zip(&self.marks) {
                if !self.hooked {
                    break;
                }
                let k = usize::from(core.0);
                let mut mk = mk.borrow_mut();
                mk.now = self.m.now_ns();
                // the labels are string constants: read them after the quantum
                for (t, a) in std::mem::take(&mut mk.pending_labels) {
                    let l = read_cstr(self.m.bus(core), a, 64);
                    mk.labels.push((t, l));
                    mk.labels_at.push(a);
                }
                // A bootloader whose table names no `ram_boot` (waffle-boot, or no table): the
                // OS's part starts at the turn its ROM kernel finished loading the OS.
                if mk.os_ns.is_none() && mk.ram_boot.is_none() && self.os_loaded(core) {
                    mk.os_ns = Some(mk.now);
                }
                // the MMR audit counts the OS's accesses only, not the bootloader's
                if self.obs.report && mk.os_ns.is_some() && !self.audit_on[k] {
                    self.audit_on[k] = true;
                    self.m.bus_mut(core).set_backing_audit(true);
                }
            }
            let ms = [self.marks[0].borrow(), self.marks[1].borrow()];
            reached = reached || until(&ms);
            if reached && !self.m.is_ahead() {
                return End::Reached;
            }
            let last = ms[0].last_new_ns.max(ms[1].last_new_ns);
            if self.obs.stall && self.m.now_ns().saturating_sub(last) >= stall_ns {
                return End::Stall;
            }
        }
    }

    /// Let the cores that nothing can act on run ahead (`Machine::run_ahead`), as long as every
    /// end of a run comes after the place where they stop.
    fn run_ahead(&mut self, limit_ns: u64) {
        if self.looks_at_each_quantum() || self.model.cores() == 1 {
            return;
        }
        let closed = [self.is_closed(MASTER), self.is_closed(SLAVE)];
        self.m
            .run_ahead(limit_ns, self.policy.fine_until_ns, &closed);
    }

    /// Whether nothing the other chip does can reach `core` before the next due event, until it
    /// accesses a device itself. The other chip acts on it only through events of its devices
    /// (`devices::bridge`): a wire's edge, which interrupts it unless PINT masks the pin, and
    /// which starts or stops the master's bridge SPI under flow control; and the end of a master's
    /// burst, which is on the timeline from its start.
    fn is_closed(&mut self, core: CoreId) -> bool {
        use devices::spi::{CTL, CTL_FCEN, SPI0_BASE, SPI2_BASE};
        let bus = self.m.bus(core);
        let on = |base: u32, bits: u32| {
            bus.backing(base + CTL, cpu_api::Width::B4) as u32 & bits == bits
        };
        let (burst, waits) = {
            let l = self.bridge.link.borrow();
            (l.burst_pending(), l.master_waits())
        };
        let open = if core == MASTER {
            (burst || waits) && on(SPI0_BASE, 1 | CTL_FCEN)
        } else {
            !burst && on(SPI2_BASE, 1)
        };
        if open {
            return false;
        }
        let k = usize::from(core.0);
        let writes = bus.mmr_writes();
        if self.pins_shut[k].0 != writes {
            let pins: &[_] = [&[(0, 22), (1, 5)][..], &[(0, 15)]][k];
            self.pins_shut[k] = (writes, !pins_unmasked(bus, pins));
        }
        self.pins_shut[k].1
    }

    /// Whether something here looks at every quantum: none are run together then, nor a core ahead.
    fn looks_at_each_quantum(&self) -> bool {
        self.hooked
            || self.obs.stall
            || self.only.is_some()
            || self.dcache_stop
            || self.prof.is_some()
            || self.window_log.is_some()
    }

    /// How many quanta the machine may run together with the one that starts at `t`
    /// (`Machine::set_turns`): the fine ones for which everything `run_inner` does between two
    /// quanta changes nothing. None while an observer, the gate, the cache checker, a profile or
    /// a log looks at each; the last one starts before `limit_ns`, as the run's last one does.
    fn joint_quanta(&self, t: u64, q: u64, limit_ns: u64) -> u64 {
        if q != self.policy.fine_ns || self.looks_at_each_quantum() {
            return 0;
        }
        let steady = self.policy.steady_quanta(t, self.bridge.now());
        steady.min((limit_ns - t - 1) / q)
    }

    /// Shut both gates and arm their traps at the entry: a new board, a restored one, a reset one,
    /// each of which may run any image next. A core without traps never stops there, so its gate
    /// stays shut.
    pub(crate) fn gates_reset(&mut self) {
        let Some(addr) = self.gate_addr() else {
            return;
        };
        self.gates = Default::default();
        for &core in self.cores() {
            self.m
                .cpu_mut(core)
                .set_traps(TrapSlot::Debug, Traps::addrs([addr]));
        }
    }

    fn gate_addr(&self) -> Option<u32> {
        self.only.as_ref()?.entry().map(|e| e.addr)
    }

    /// A core stopped at `pc`: whether it was the gate's trap. Opens the gate if guest memory at
    /// the entry holds the key's bytes; otherwise this is other code at that address, and the trap
    /// is lifted for it until the quantum ends. Either way the trap comes off, so the core goes on
    /// (`Machine::quantum` resumes the turn, the schedule unchanged, `docs/gdb.md`).
    #[cold]
    #[inline(never)]
    fn gate_stop(&mut self, core: CoreId, pc: u32) -> bool {
        let Some(e) = self.only.as_ref().and_then(|f| f.entry()) else {
            return false;
        };
        // a ROM stop is a breakpoint too
        if pc != e.addr || self.rom_stop(core).is_some() {
            return false;
        }
        let held = self.m.bus(core).memory(pc, e.bytes.len()) == Some(&e.bytes[..]);
        let k = usize::from(core.0);
        if held {
            let regs = self.m.cpu(core).regs().clone();
            self.gates[k].opened = Some(self.marks[k].borrow().opening(self.m.now_ns(), regs));
        } else {
            self.gates[k].lifted = true;
        }
        self.m
            .cpu_mut(core)
            .set_traps(TrapSlot::Debug, Traps::EMPTY);
        true
    }

    /// At a quantum's end: put back a trap [`OsBoard::gate_stop`] lifted. An arrival between the
    /// two is missed and the gate stays shut.
    fn gates_rearm(&mut self) {
        for (k, &core) in self.cores().iter().enumerate() {
            if std::mem::take(&mut self.gates[k].lifted) {
                if let Some(addr) = self.gate_addr() {
                    self.m
                        .cpu_mut(core)
                        .set_traps(TrapSlot::Debug, Traps::addrs([addr]));
                }
            }
        }
    }

    fn rom(&self, core: CoreId) -> Option<&RomCore> {
        self.m.cpu(core).as_any().downcast_ref::<RomCore>()
    }

    /// The ROM model's stop on `core`, if it stopped.
    pub fn rom_stop(&self, core: CoreId) -> Option<String> {
        self.rom(core)?.stop().map(|s| format!("{s:?}"))
    }

    /// Whether the ROM model on `core` last handed over at the end of an `adi_rom_BootKernel`
    /// load: the bootloader has had the ROM load the OS and is about to start it, or the OS
    /// runs (what the factory bootloader's `ram_boot` does; any bootloader's way to the OS).
    pub fn os_loaded(&self, core: CoreId) -> bool {
        matches!(
            self.rom(core).and_then(|r| r.model().last_handover()),
            Some(rom::Handover::Final {
                path: rom::BootPath::BootKernel,
                ..
            })
        )
    }

    /// `schedsens:`'s receiving paths as they stand now: `SENS_M_PA6`, `SENS_M_PC5`,
    /// `SENS_S_PB15` ([`pin_irqs_open`]), `SENS_BURST`, `SENS_S_ARMED` and `SENS_S_BOOT_RX`.
    fn sens_paths(&self) -> u16 {
        if self.model.cores() == 1 {
            return 0;
        }
        let mut s = pin_irqs_open(&self.m, MASTER, &[(0, 22, SENS_M_PA6), (1, 5, SENS_M_PC5)])
            | pin_irqs_open(&self.m, SLAVE, &[(0, 15, SENS_S_PB15)]);
        let l = self.bridge.link.borrow();
        if l.burst_pending() {
            s |= SENS_BURST;
        }
        if l.boot_sink() {
            s |= SENS_S_BOOT_RX;
        }
        let spi2 = |r: u32| {
            self.m
                .bus(SLAVE)
                .backing(devices::spi::SPI2_BASE + r, cpu_api::Width::B4)
                & 1
                != 0
        };
        if spi2(devices::spi::CTL) && spi2(devices::spi::RXCTL) {
            s |= SENS_S_ARMED;
        }
        s
    }

    /// The ROM model's hand-overs to guest code on `core`.
    pub fn handovers(&self, core: CoreId) -> usize {
        self.rom(core).map_or(0, |r| r.model().handovers() as usize)
    }

    /// A core's registers, its call chain and the C strings its registers point at: what a
    /// halt (an assert's `EMUEXCPT`) or a stop is diagnosed from. The chain follows the frame
    /// pointer: `LINK` stores RETS at `[FP + 4]` and the caller's FP at `[FP]` (PRM, LINK).
    /// Memory is read from the bus's backing store only (no MMR is touched).
    fn halt_context(&self, core: CoreId, mk: &Marks) -> String {
        let bus = self.m.bus(core);
        let word = |a: u32| {
            bus.memory(a, 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let r = self.m.cpu(core).regs();
        let hex = |v: &[u32]| {
            v.iter()
                .map(|x| format!("{x:08x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut s = format!(
            "  regs r {} | p {} | fp {:08x} sp {:08x} rets {:08x} reti {:08x} retx {:08x} \
             seqstat {:08x}\n",
            hex(&r.r),
            hex(&r.p),
            r.fp,
            r.sp,
            r.rets,
            r.reti,
            r.retx,
            r.seqstat
        );
        let mut frames = vec![format!("rets {}", mk.locate(r.rets))];
        let mut fp = r.fp;
        for _ in 0..16 {
            let (Some(next), Some(ret)) = (word(fp), word(fp.wrapping_add(4))) else {
                break;
            };
            frames.push(mk.locate(ret));
            if next <= fp {
                break;
            }
            fp = next;
        }
        s += &format!("  frames {}\n", frames.join(" < "));
        // a register may point at a guest buffer the ROM's OTP API filled: with OTP contents
        // on the board (`[os] otp`/`otp_slave`, keys) the strings are not shown
        if !self.otp_line.is_empty() {
            s += "  str: not shown, the board has OTP contents\n";
            return s;
        }
        let regs = r.r.iter().chain(&r.p).enumerate();
        for (i, &a) in regs {
            let mut text = String::new();
            for k in 0..512 {
                match bus.memory(a.wrapping_add(k), 1).map(|b| b[0]) {
                    Some(c @ (0x20..=0x7e)) => text.push(c as char),
                    Some(b'\n') => text.push_str("\\n"),
                    _ => break,
                }
            }
            if text.len() >= 4 {
                let n = if i < 8 {
                    format!("r{i}")
                } else {
                    format!("p{}", i - 8)
                };
                s += &format!("  str {n} {a:08x} \"{text}\"\n");
            }
        }
        s
    }

    /// The MMR audit of `core`: every MMR its OS touched, one line each:
    /// `addr reads writes backing_reads backing_writes served_by`, where `served_by` is the
    /// claiming device's name, `backing:<device>` when that device left some accesses to the
    /// backing store, `backing` for an address no device claims, `measured` for a measured
    /// read-only constant (`bus::measured`, which answers before any device), or `core` for a
    /// core MMR the core served itself (it never reached the bus).
    pub fn mmr_audit(&self, core: CoreId) -> String {
        let bus = self.m.bus(core);
        let backed: BTreeMap<u32, (u64, u64)> = bus
            .backing_audit()
            .into_iter()
            .map(|(a, r, w)| (a, (r, w)))
            .collect();
        let mk = self.marks[core.0 as usize].borrow();
        let mut s = String::from("addr\treads\twrites\tbacking_reads\tbacking_writes\tserved_by\n");
        for (a, r, w) in mk.touched() {
            let claim = bus.claimant(a).map(|id| bus.device(id).name().to_string());
            let (br, bw) = backed.get(&a).copied().unwrap_or((0, 0));
            let constant = bus.measured_reads().and_then(|m| m.constant(a)).is_some();
            let by = match (claim, br + bw > 0) {
                _ if constant => "measured".into(),
                (Some(d), false) => d,
                (Some(d), true) => format!("backing:{d}"),
                (None, true) => "backing".into(),
                (None, false) if (0x1fc0_0000..0x2000_0000).contains(&a) => "core".into(),
                (None, false) => "?".into(),
            };
            s += &format!("{a:08x}\t{r}\t{w}\t{br}\t{bw}\t{by}\n");
        }
        s
    }

    /// A report of where each core is: PC and function, the OS boot steps, the most-read
    /// MMRs since the last new entry, the last new entries and model lines, and each core's
    /// registers, frame chain and register-pointed strings.
    ///
    /// With `[report] only`, the filtered report instead ([`OsBoard::report_only`]).
    pub fn report(&self) -> String {
        if let Some(f) = &self.only {
            return self.report_only(f);
        }
        let mut s = format!("time {} ns\n", self.m.now_ns());
        s += &self.restored_line();
        for (k, &core) in self.cores().iter().enumerate() {
            let mk = self.marks[k].borrow();
            let pc = self.m.cpu(core).regs().pc;
            s += &format!(
                "{}: pc {pc:08x} in {}, {} distinct entries, last new at {} ns, os from {:?} ns, \
                 {} handovers, {} boot_step_begin calls\n",
                if k == 0 { "master" } else { "slave" },
                mk.locate(pc),
                mk.distinct,
                mk.last_new_ns,
                mk.os_ns,
                self.handovers(core),
                mk.boot_step_calls,
            );
            s += &format!(
                "  steps: {}\n",
                mk.steps
                    .iter()
                    .map(|(t, n)| format!("{n}@{}ms", t / 1_000_000))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            s += &format!(
                "  labels ({}): {}\n",
                mk.labels.len(),
                mk.labels
                    .iter()
                    .map(|(t, n)| format!("{n}@{}ms", t / 1_000_000))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            for (ch, (first, last, n)) in &mk.dma_done {
                let rate = if *n > 1 && last > first {
                    format!("{:.1} Hz", (*n - 1) as f64 * 1e9 / (*last - *first) as f64)
                } else {
                    "-".into()
                };
                s += &format!(
                    "  dma{ch} done: first {first} ns, last {last} ns, {n} blocks, {rate}\n"
                );
            }
            for (level, (n, t, at, place)) in &mk.nested {
                s += &format!(
                    "  nested ivg{level}: {n} entries, first at {t} ns, pc {at:08x} in {place}\n"
                );
            }
            for (a, c, v) in mk.top_polled(4) {
                s += &format!("  polled {a:08x} x{c} last {v:#x}\n");
            }
            for (t, n) in &mk.recent {
                s += &format!("  new {t} {n}\n");
            }
            s += &self.halt_context(core, &mk);
            for (t, n) in mk.tail() {
                s += &format!("  tail {t} {n}\n");
            }
            for l in &mk.lines {
                s += &format!("  line {l}\n");
            }
        }
        if let Some(h) = &self.usb {
            s += &crate::os_usb::describe(h);
        }
        for e in self.resets() {
            s += &format!("reset {}\n", e.line());
        }
        s += &self.otp_line;
        s += &self.nordic_line;
        s += &self.psoc_line;
        if let Some(d) = &self.io.display {
            s += &d.with(devices::display::Panel::report_lines);
        }
        s
    }

    /// The report under `[report] only`: `os_only` rebuilds each core's part. The rest:
    /// `reset` lines (times, a kind, a cause's label, a system ID), `otp:`, `nordic:`, `psoc:` (the
    /// board file's own values, never the OTP bytes) and the panel's lines (counts) hold no guest
    /// address and stay. The USB host's lines hold descriptor bytes the guest sent: withheld,
    /// counted.
    fn report_only(&self, f: &crate::os_only::ReportOnly) -> String {
        let mut s = format!("time {} ns\n", crate::os_only::grouped(self.m.now_ns()));
        s += &self.restored_line();
        for (k, &core) in self.cores().iter().enumerate() {
            let bus = self.m.bus(core);
            s += &f.core(&crate::os_only::CoreView {
                name: if k == 0 { "master" } else { "slave" },
                regs: self.m.cpu(core).regs(),
                marks: &self.marks[k].borrow(),
                handovers: self.handovers(core),
                otp: !self.otp_line.is_empty(),
                opened: self.gates[k].opened.as_ref(),
                mem: &|a| bus.memory(a, 1).map(|b| b[0]),
            });
        }
        if let Some(h) = &self.usb {
            let n = crate::os_usb::describe(h).lines().count();
            s += &format!("usb host: {n} lines withheld\n");
        }
        for e in self.resets() {
            s += &format!("reset {}\n", e.line());
        }
        s += &self.otp_line;
        s += &self.nordic_line;
        s += &self.psoc_line;
        if let Some(d) = &self.io.display {
            s += &d.with(devices::display::Panel::report_lines);
        }
        f.scrub(&s)
    }

    /// The finished report text as this board may show it: `run_file_with` adds `io:`, `display:`
    /// and the end digest to [`OsBoard::report`]'s, and passes the whole through here. The digest's
    /// `pc` line has a value per core, masked while that core's gate is shut.
    pub(crate) fn scrub_report(&self, text: String) -> String {
        let Some(f) = &self.only else {
            return text;
        };
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| match l.strip_prefix("pc ") {
                Some(rest) => {
                    let values = rest.split(' ').enumerate().map(|(k, v)| {
                        if self.gates.get(k).is_some_and(|g| g.opened.is_some()) {
                            v
                        } else {
                            crate::os_only::MASK
                        }
                    });
                    format!("pc {}", values.collect::<Vec<_>>().join(" "))
                }
                None => l.to_string(),
            })
            .collect();
        f.scrub(&lines.join("\n"))
    }
}

/// A NUL-terminated string at `addr` on `bus`, at most `max` bytes, non-printable bytes as
/// `\xNN`.
fn read_cstr(bus: &SystemBus, addr: u32, max: u32) -> String {
    let mut s = String::new();
    for k in 0..max {
        match bus.memory(addr.wrapping_add(k), 1).map(|b| b[0]) {
            Some(0) | None => break,
            Some(c @ 0x20..=0x7e) => s.push(c as char),
            Some(c) => s += &format!("\\x{c:02x}"),
        }
    }
    s
}

/// Build the board from the file (its boot source, [`BoardFile::boot`], and `[os]`) with [`Observers::REPORT`], run it
/// to the limit or a stall, and write the report to `out/os_report.txt`.
pub fn run_file(
    file: &BoardFile,
    master: Box<dyn Cpu>,
    slave: Box<dyn Cpu>,
    out: &Path,
) -> Result<(End, String), String> {
    let os = file.os.as_ref().ok_or("the board file has no [os]")?;
    let (flash, card) = load_images(file)?;
    let (end, b) = run_board(
        file,
        master,
        slave,
        flash,
        card,
        file.run.limit_ns.unwrap_or(DEFAULT_LIMIT_NS),
        |_| false,
    )?;
    let report = format!("end {end:?}\n{}", b.report());
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let p = out.join("os_report.txt");
    std::fs::write(&p, &report).map_err(|e| format!("{}: {e}", p.display()))?;
    if !b.resets().is_empty() {
        let p = out.join(crate::os_reset::RESET_LOG);
        std::fs::write(&p, b.reset_log()).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    crate::os_images::write_emmc_log(&b, out)?;
    let two = [(MASTER, "mmr_master.tsv"), (SLAVE, "mmr_slave.tsv")];
    for &(core, name) in &two[..b.cores().len()] {
        let p = out.join(name);
        std::fs::write(&p, b.mmr_audit(core)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    if os.log_from_ms.is_some() {
        let two = [(MASTER, "master.log"), (SLAVE, "slave.log")];
        for &(core, name) in &two[..b.cores().len()] {
            let mut text = b.marks(core).log.join("\n");
            text.push('\n');
            let p = out.join(name);
            std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok((end, report))
}

/// `card` with the user area of the container at `path` (`[os] user_area`): the yaffs2 and
/// FAT volumes from the file, the boot partitions as they were.
pub fn with_user_area(card: &mut EmmcImage, path: &Path) -> Result<(), String> {
    let ua = EmmcImage::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if ua.geometry.user_sectors != card.geometry.user_sectors {
        return Err(format!(
            "{}: a user area of {} sectors, the card has {}",
            path.display(),
            ua.geometry.user_sectors,
            card.geometry.user_sectors
        ));
    }
    card.set_partition(Partition::User, ua.into_partition(Partition::User));
    Ok(())
}

/// The card the board file describes before its `[os] user_area`, if it names one: the one
/// `emmc` holds or the one built from `os` and `content`.
pub fn factory_card(file: &BoardFile) -> Result<EmmcImage, String> {
    let os = file.os.as_ref().ok_or("the board file has no [os]")?;
    match (&os.emmc, &os.os) {
        (Some(p), _) => EmmcImage::open(p).map_err(|e| format!("{}: {e}", p.display())),
        (None, Some(p)) => build_emmc(p, os.content.as_deref()),
        (None, None) => Err("[os] needs `emmc` or `os`".into()),
    }
}

fn load_images(file: &BoardFile) -> Result<(Vec<u8>, EmmcImage), String> {
    let os = file.os.as_ref().ok_or("the board file has no [os]")?;
    let flash = file.boot().flash(file.model)?;
    let mut card = factory_card(file)?;
    if let Some(p) = os.user_area.as_ref().filter(|p| p.is_file()) {
        with_user_area(&mut card, p)?;
    }
    Ok((flash, card))
}

/// The board of `file` (its `[os]`) watched by `obs`, built and reset (or restored from
/// `[os] restore`: a board or a machine snapshot, `OsBoard::restore_any`), not run.
pub fn board_from_file(
    file: &BoardFile,
    master: Box<dyn Cpu>,
    slave: Box<dyn Cpu>,
    obs: Observers,
) -> Result<OsBoard, String> {
    let (flash, card) = load_images(file)?;
    let mut b = OsBoard::new(file, master, slave, flash, card, obs)?;
    if let Some(p) = file.os.as_ref().and_then(|os| os.restore.as_ref()) {
        b.restore_any_file(p)?;
    }
    Ok(b)
}

fn run_board(
    file: &BoardFile,
    master: Box<dyn Cpu>,
    slave: Box<dyn Cpu>,
    flash: Vec<u8>,
    card: EmmcImage,
    limit_ns: u64,
    until: impl FnMut(&[std::cell::Ref<'_, Marks>; 2]) -> bool,
) -> Result<(End, OsBoard), String> {
    let os = file.os.clone().unwrap_or_default();
    let mut b = OsBoard::new(file, master, slave, flash, card, Observers::REPORT)?;
    let stall = os
        .stall_ms
        .unwrap_or_else(|| default_stall_ms(file.cpu.tier))
        * 1_000_000;
    let end = b.run(limit_ns, stall, until);
    Ok((end, b))
}

/// Build the board of `file` (its `[os]` with `os`, the card synthesized) with
/// [`Observers::REPORT`] and run it for at most `limit_ns` of guest time or until `until` holds;
/// for tests.
pub fn run_file_until(
    file: &BoardFile,
    master: Box<dyn Cpu>,
    slave: Box<dyn Cpu>,
    limit_ns: u64,
    until: impl FnMut(&[std::cell::Ref<'_, Marks>; 2]) -> bool,
) -> Result<(End, OsBoard), String> {
    let os = file.os.as_ref().ok_or("the board file has no [os]")?;
    let flash = file.boot().flash(file.model)?;
    let p = os.os.as_ref().ok_or("[os] needs `os`")?;
    let card = build_emmc(p, os.content.as_deref())?;
    run_board(file, master, slave, flash, card, limit_ns, until)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `irq_idle_high`, on by default, raises two of the slave's audio interrupt inputs, the codec's
    /// PB4 and the headphone DAC's PC14, and nothing else (the amplifier drives its PA15 itself);
    /// off, they read low as before.
    #[test]
    fn idle_high_raises_the_codecs_and_the_dacs_interrupt_inputs() {
        let on = crate::strict::StrictSection::default();
        assert!(on.irq_idle_high);
        let off = crate::strict::StrictSection {
            irq_idle_high: false,
            ..on
        };
        let (a, b) = (slave_inputs(&off), slave_inputs(&on));
        assert_eq!(
            a,
            [
                crate::slave::SLAVE_PA4,
                1 << 15 | crate::slave::SLAVE_PB2,
                0
            ]
        );
        let raised: Vec<u32> = (0..3).map(|p| b[p] & !a[p]).collect();
        assert_eq!(raised, [0, 1 << 4, 1 << 14]);
    }

    /// The slave board's lines as a unit's PINTs saw them with the pins set up as the test OS
    /// leaves them (PA11 driven low; PA15, PB4 and PC14 enabled inputs): PB4 and PC14 high, PA15
    /// low, still low with PA11 driven high, high once the amplifier's 0x2011 is written with 5 as
    /// the OS does before it unmasks PA15's interrupt, and low again with PA11.
    /// `irq_idle_high = false` and `hardware_true = false`: low throughout.
    #[test]
    fn the_boards_audio_interrupt_lines_idle_as_the_units() {
        use cpu_api::{Bus, Width};
        use devices::gpio::{reg, DATA, DATA_CLR, DATA_SET, DIR_SET, INEN_SET, PORT_C};
        use devices::twi;
        let lines = |text: &str| {
            let f = BoardFile::parse(text, Path::new("/")).unwrap();
            let mut b = OsBoard::new(
                &f,
                Box::new(cpu_bf::interp::Interp::new()),
                Box::new(cpu_bf::interp::Interp::new()),
                crate::os_reset::tests::flash(&[0x00, 0x20]),
                EmmcImage::new(images::emmc::Geometry::opxy(1)),
                Observers::NONE,
            )
            .unwrap();
            let bus = b.machine().bus_mut(SLAVE);
            let read = |bus: &mut SystemBus| {
                [(PORT_A, 15), (PORT_B, 4), (PORT_C, 14)]
                    .map(|(p, bit)| bus.read(reg(p, DATA), Width::B4).unwrap() >> bit & 1)
            };
            for (a, v) in [
                (reg(PORT_A, DIR_SET), 1 << 11),
                (reg(PORT_A, INEN_SET), 1 << 15),
                (reg(PORT_B, INEN_SET), 1 << 4),
                (reg(PORT_C, INEN_SET), 1 << 14),
            ] {
                bus.write(a, Width::B4, v).unwrap();
            }
            let disabled = read(bus);
            bus.write(reg(PORT_A, DATA_SET), Width::B4, 1 << 11)
                .unwrap();
            let enabled = read(bus);
            // 0x2011 = 5 over TWI0, the third byte once the FIFO has room
            let twi = |off| twi::TWI0_BASE + off;
            for (a, v) in [
                (twi::CTL, 8 | 0x80),
                (twi::CLKDIV, 0x0d0c),
                (twi::MSTRADDR, u64::from(twi::ADDR_CLASS_D)),
                (twi::TXDATA8, 0x20),
                (twi::TXDATA8, 0x11),
                (
                    twi::MSTRCTL,
                    u64::from(3 << 6 | twi::FAST | twi::STOP | twi::MEN),
                ),
            ] {
                bus.write(twi(a), Width::B2, v).unwrap();
            }
            // (no run: this transfer's events are fired by hand, the master's left out)
            let mut third = Some(5);
            while bus.read(twi(twi::MSTRSTAT), Width::B2).unwrap() & u64::from(twi::MPROG) != 0 {
                let due = bus.timeline().peek_due().expect("a byte is due");
                let ev = bus.timeline_mut().pop_due(due).unwrap();
                if ev.core == SLAVE {
                    bus.fire(ev.device, ev.token);
                }
                if bus.read(twi(twi::FIFOSTAT), Width::B2).unwrap() & 3 != 3 {
                    if let Some(v) = third.take() {
                        bus.write(twi(twi::TXDATA8), Width::B2, v).unwrap();
                    }
                }
            }
            let set_up = read(bus);
            bus.write(reg(PORT_A, DATA_CLR), Width::B4, 1 << 11)
                .unwrap();
            [disabled, enabled, set_up, read(bus)]
        };
        let low = [0, 1, 1];
        assert_eq!(lines("[os]\n"), [low, low, [1, 1, 1], low]);
        for off in ["irq_idle_high", "hardware_true"] {
            let text = format!("[os]\n[strict]\n{off} = false\n");
            assert_eq!(lines(&text), [[0; 3]; 4], "{off}");
        }
    }

    /// The core's `nested` lines are counted per level, the first one's time and PC kept.
    #[test]
    fn nested_lines_are_counted_per_level() {
        let mut mk = Marks {
            now: 10,
            ..Marks::default()
        };
        mk.line("nested 15 at 11a000c2");
        mk.now = 20;
        mk.line("nested 15 at 11a000c4");
        mk.line("nested 14 at 8d001000");
        mk.line("nested x at y");
        assert_eq!(
            mk.nested.get(&15),
            Some(&(2, 10, 0x11a0_00c2, "11a000c2".into()))
        );
        assert_eq!(
            mk.nested.get(&14),
            Some(&(1, 20, 0x8d00_1000, "8d001000".into()))
        );
        assert_eq!(mk.nested.len(), 2);
    }

    #[test]
    fn a_user_area_file_replaces_the_cards_user_area_only() {
        use images::emmc::Geometry;
        let mut card = EmmcImage::new(Geometry::opxy(emmc::DEFAULT_BOOT_SIZE_MULT));
        card.write(Partition::Boot1, 0, &[1u8; 512]);
        card.write(Partition::User, 5, &[2u8; 512]);
        let mut ua = EmmcImage::new(Geometry::opxy(1));
        ua.write(Partition::User, 7, &[3u8; 512]);
        let p = std::env::temp_dir().join(format!("emu-xy-user-area-{}.emmc", std::process::id()));
        ua.write_to(&p).unwrap();
        with_user_area(&mut card, &p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(card.read_sectors(Partition::Boot1, 0, 1), vec![1u8; 512]);
        assert_eq!(card.read_sectors(Partition::User, 5, 1), vec![0u8; 512]);
        assert_eq!(card.read_sectors(Partition::User, 7, 1), vec![3u8; 512]);
        // the key, resolved against the board file's directory
        let f = BoardFile::parse(
            "[os]\nos = \"x.ldr\"\nuser_area = \"s.emmc\"\n",
            Path::new("/d"),
        )
        .unwrap();
        assert_eq!(f.os.unwrap().user_area, Some(PathBuf::from("/d/s.emmc")));
    }

    #[test]
    fn the_master_straps_pull_the_panel_reset_up() {
        // PA8 low while the OS samples the straps resets the panel it never re-initialises
        assert_ne!(MASTER_INPUTS[0] & 1 << devices::display::PIN_RESET, 0);
        assert_ne!(MASTER_INPUTS[0] & crate::slave::STRAP_PA2, 0);
        assert_eq!(MASTER_INPUTS[0] & 1, 0, "PA0 low: revision 5");
    }

    /// The quanta `steady_quanta` lets run together: at the end of each of them, and of the one
    /// before them, the policy with the bridge unchanged changes nothing and the next is fine.
    #[test]
    fn steady_quanta_are_those_the_policy_changes_nothing_after() {
        let mut together = 0;
        for idle in [0, 100, 1000, 20_000] {
            for (burst, off_rest) in [(false, false), (false, true), (true, false), (true, true)] {
                for until in [0, 60, 150, 1000, 1001, 20_000, u64::MAX] {
                    for (changes, events) in [(5, true), (6, true), (5, false)] {
                        let mut p = QuantumPolicy::events(10_000, 50);
                        (p.events, p.idle_ns, p.fine_until_ns) = (events, idle, until);
                        p.seen(5);
                        let b = BridgeNow {
                            off_rest,
                            burst,
                            changes,
                        };
                        let now = 100;
                        let n = p.steady_quanta(now, b);
                        if !events || changes != 5 {
                            assert_eq!(n, 0, "a change the policy has not seen");
                        }
                        if n > 0 {
                            together += 1;
                            assert_eq!(p.quantum(now), 50);
                        }
                        for k in 0..n.min(1000) {
                            p.bridge(now + 50 * (k + 1), b);
                            assert_eq!(p.fine_until_ns, until, "the window's end stays");
                            assert_eq!(p.quantum(now + 50 * (k + 1)), 50, "and the next is fine");
                        }
                    }
                }
            }
        }
        assert!(together > 10);
    }

    /// What can reach a core through the bridge before the next due event leaves it open to the
    /// other core, one by one.
    #[test]
    fn a_core_is_closed_when_nothing_of_the_bridge_reaches_it() {
        use cpu_api::{Bus, Width::B4};
        use devices::pint::{reg, MSK_CLR, MSK_SET};
        use devices::spi::{CTL, CTL_FCEN, SPI0_BASE, SPI2_BASE};
        let f = BoardFile::parse("[os]\n", Path::new("/")).unwrap();
        let mut b = OsBoard::new(
            &f,
            Box::new(cpu_bf::interp::Interp::new()),
            Box::new(cpu_bf::interp::Interp::new()),
            crate::os_reset::tests::flash(&[0x00, 0x20]),
            EmmcImage::new(images::emmc::Geometry::opxy(1)),
            Observers::NONE,
        )
        .unwrap();
        let shut = |b: &mut OsBoard| [b.is_closed(MASTER), b.is_closed(SLAVE)];
        let put = |b: &mut OsBoard, core: CoreId, addr: u32, v: u32| {
            b.m.bus_mut(core).write(addr, B4, u64::from(v)).unwrap();
        };
        assert_eq!(shut(&mut b), [true, true], "at reset");
        // The wires' edges.
        for (core, block, bit) in [(MASTER, 0, 22), (MASTER, 1, 5), (SLAVE, 0, 15)] {
            put(&mut b, core, reg(block, MSK_SET), 1 << bit);
            let open = [core != MASTER, core != SLAVE];
            assert_eq!(shut(&mut b), open, "PINT{block} bit {bit} of {core:?}");
            put(&mut b, core, reg(block, MSK_CLR), 1 << bit);
            assert_eq!(shut(&mut b), [true, true]);
            put(&mut b, core, reg(block, MSK_SET), 1 << (bit ^ 1));
            assert_eq!(shut(&mut b), [true, true], "another pin");
        }
        // The slave's SPI: a burst of the master's may begin at any time, and one that goes on ends
        // with an event.
        put(&mut b, SLAVE, SPI2_BASE + CTL, 1);
        assert_eq!(shut(&mut b), [true, false], "SPI2 on");
        b.bridge.link.borrow_mut().set_burst_pending(true);
        assert_eq!(shut(&mut b), [true, true], "a burst under way");
        // The master's, which the slave's flow control stops and lets go on.
        put(&mut b, MASTER, SPI0_BASE + CTL, 1);
        assert_eq!(shut(&mut b), [true, true], "no flow control");
        put(&mut b, MASTER, SPI0_BASE + CTL, 1 | CTL_FCEN);
        assert_eq!(shut(&mut b), [false, true], "a burst under flow control");
        b.bridge.link.borrow_mut().set_burst_pending(false);
        put(&mut b, SLAVE, SPI2_BASE + CTL, 0);
        assert_eq!(shut(&mut b), [true, true]);
        b.bridge.link.borrow_mut().set_master_waits(true);
        assert_eq!(shut(&mut b), [false, true], "a transfer held back");
    }

    /// Nothing that looks at each quantum lets them run together, and none starts at or after the
    /// limit of the run.
    #[test]
    fn quanta_run_together_only_when_nothing_looks_at_each() {
        let f = BoardFile::parse("[os]\n", Path::new("/")).unwrap();
        let mut b = OsBoard::new(
            &f,
            Box::new(cpu_bf::interp::Interp::new()),
            Box::new(cpu_bf::interp::Interp::new()),
            crate::os_reset::tests::flash(&[0x00, 0x20]),
            EmmcImage::new(images::emmc::Geometry::opxy(1)),
            Observers::NONE,
        )
        .unwrap();
        b.policy = QuantumPolicy::events(10_000, 50);
        b.policy.idle_ns = 1_000_000;
        b.policy.fine_until_ns = 500_000;
        b.policy.seen(b.bridge.changes());
        b.join_quanta = true;
        assert_eq!(b.joint_quanta(0, 50, 100_000), 0, "every wire at rest");
        b.policy.idle_ns = 0;
        b.policy.fine_until_ns = u64::MAX;
        b.bridge.link.borrow_mut().set_burst_pending(true);
        let all = b.joint_quanta(0, 50, 100_000);
        assert_eq!(all, 1999, "the run's quanta after this one");
        assert_eq!(b.joint_quanta(40, 50, 100_000), 1999);
        assert_eq!(b.joint_quanta(99_950, 50, 100_000), 0);
        assert_eq!(b.joint_quanta(0, 10_000, 100_000), 0, "a coarse quantum");
        type Set = fn(&mut OsBoard, bool);
        let looks: [(&str, Set); 4] = [
            ("hooks", |b, on| b.hooked = on),
            ("the stall watch", |b, on| b.obs.stall = on),
            ("the cache checker", |b, on| b.dcache_stop = on),
            ("the window log", |b, on| {
                b.window_log = on.then(Vec::new);
            }),
        ];
        for (what, set) in looks {
            set(&mut b, true);
            assert_eq!(b.joint_quanta(0, 50, 100_000), 0, "{what}");
            assert!(b.looks_at_each_quantum(), "no core runs ahead either");
            set(&mut b, false);
            assert_eq!(b.joint_quanta(0, 50, 100_000), all, "{what} off again");
        }
    }

    #[test]
    fn the_quantum_is_fine_for_a_window_after_activity() {
        let mut p = QuantumPolicy::new(10_000, 50, 100_000);
        assert_eq!(p.quantum(0), 10_000, "no window before any activity");
        p.activity(20_000);
        assert_eq!(p.quantum(20_000), 50);
        assert_eq!(p.quantum(119_999), 50);
        assert_eq!(p.quantum(120_000), 10_000, "the window closes");
        // activity in the window extends it; earlier activity never shortens it
        p.activity(100_000);
        assert_eq!(p.quantum(150_000), 50);
        p.activity(10_000);
        assert_eq!(p.quantum(199_999), 50);
        assert_eq!(p.quantum(200_000), 10_000);
    }

    #[test]
    fn entries_are_counted_and_labelled_per_table() {
        // The entry hook's bookkeeping (hash- and allocation-free per call):
        // new entries per (table, address), `boot_step_begin` calls, the tail's labels taken
        // from the table the entry was seen in, and the log's lines.
        let t = |v: &[(u32, &str)]| -> BTreeMap<u32, String> {
            v.iter().map(|&(a, n)| (a, n.to_string())).collect()
        };
        let boot_names = t(&[(0x100, "ram_boot"), (0x200, "foo")]);
        let os_names = t(&[
            (0x200, "bar"),
            (0x300, "boot_step_begin"),
            (0x500, "init_i2c"),
        ]);
        let mut mk = Marks {
            bsb: [Vec::new(), vec![0x300]],
            boot_names,
            os_names,
            ram_boot: Some(0x100),
            log_from: Some(25),
            ..Marks::default()
        };
        let steps: &[&str] = &["init_i2c"];
        for (now, pc) in [
            (10, 0x200),
            (20, 0x100),
            (30, 0x200),
            (40, 0x200),
            (50, 0x300),
            (60, 0x300),
            (70, 0x400),
            (80, 0x500),
        ] {
            mk.entry(now, pc, steps);
        }
        assert_eq!(mk.os_ns, Some(20));
        assert_eq!(mk.distinct, 6);
        assert_eq!(mk.last_new_ns, 80);
        assert_eq!(mk.boot_step_calls, 2);
        assert_eq!(mk.steps, vec![(80, "init_i2c".to_string())]);
        let tail: Vec<String> = mk.tail().map(|(t, n)| format!("{t} {n}")).collect();
        assert_eq!(
            tail,
            [
                "10 foo",
                "20 00000100",
                "30 bar",
                "40 bar",
                "50 boot_step_begin",
                "60 boot_step_begin",
                "70 00000400",
                "80 init_i2c"
            ]
        );
        let recent: Vec<String> = mk.recent.iter().map(|(t, n)| format!("{t} {n}")).collect();
        assert_eq!(
            recent,
            [
                "10 foo",
                "20 00000100",
                "30 bar",
                "50 boot_step_begin",
                "70 00000400",
                "80 init_i2c"
            ]
        );
        assert_eq!(
            mk.log,
            [
                "30 E bar",
                "40 E bar",
                "50 E boot_step_begin",
                "60 E boot_step_begin",
                "70 E 00000400",
                "80 E init_i2c"
            ]
        );
        assert!(mk.entered(false, "foo") && mk.entered(true, "bar"));
        assert!(
            !mk.entered(false, "ram_boot"),
            "0x100 was entered in the OS's table"
        );
        assert!(!mk.entered(true, "foo"));
        // the tail keeps the last 48
        for k in 0..100u64 {
            mk.entry(100 + k, 0x200, steps);
        }
        assert_eq!(mk.tail().count(), 48);
        assert_eq!(mk.tail().next(), Some((152, "bar".to_string())));
    }

    /// `entry_repeat` (W1's batched `func_entry_repeat`) leaves the marks exactly as the same
    /// entries one by one: from every ring fill, with new entries and the hand-over to the OS
    /// in the first repetitions, boot-step calls, and with the log on.
    #[test]
    fn repeated_entries_leave_the_marks_as_one_by_one() {
        let fresh = |log: bool| Marks {
            ram_boot: Some(0x100),
            bsb: [vec![0x300], vec![0x300]],
            log_from: log.then_some(0),
            ..Marks::default()
        };
        let seqs: [&[u32]; 4] = [
            &[0x200, 0x300],
            &[0x400, 0x100, 0x500, 0x300],
            &[0x600; 3],
            &[0x700, 0x701, 0x702, 0x703, 0x704],
        ];
        for log in [false, true] {
            for pre in [0u32, 5, 63, 64, 100] {
                for seq in seqs {
                    for k in [1u64, 2, 3, 15, 16, 17, 40, 200] {
                        let (mut a, mut b) = (fresh(log), fresh(log));
                        for i in 0..pre {
                            a.entry(5, 0x9000 + i % 7, &[]);
                            b.entry(5, 0x9000 + i % 7, &[]);
                        }
                        for _ in 0..k {
                            for &pc in seq {
                                a.entry(10, pc, &[]);
                            }
                        }
                        b.entry_repeat(10, seq, k, &[]);
                        assert_eq!(
                            format!("{a:?}"),
                            format!("{b:?}"),
                            "log {log} pre {pre} k {k} seq {seq:x?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mmr_reads_are_polled_per_entry_and_audited_from_the_os_on() {
        // `top_polled` counts reads since the last new entry; the audit (`touched`) counts the
        // OS's reads and writes only. One map serves both.
        let mut mk = Marks {
            ram_boot: Some(0x100),
            ..Marks::default()
        };
        let rd = |mk: &mut Marks, addr, value| {
            mk.mmr(&MmrEvent::Read {
                addr,
                width: cpu_api::Width::B4,
                value,
            })
        };
        let wr = |mk: &mut Marks, addr| {
            mk.mmr(&MmrEvent::Write {
                addr,
                width: cpu_api::Width::B4,
                value: 0,
            })
        };
        let (a, b, c) = (0x2007_6044, 0x2004_0000, 0x2000_1000);
        rd(&mut mk, a, 1);
        rd(&mut mk, a, 2);
        assert_eq!(mk.top_polled(4), [(a, 2, 2)]);
        mk.entry(10, 0x200, &[]);
        assert_eq!(mk.top_polled(4), []);
        rd(&mut mk, a, 3);
        rd(&mut mk, b, 4);
        rd(&mut mk, b, 5);
        wr(&mut mk, c);
        assert_eq!(mk.top_polled(4), [(b, 2, 5), (a, 1, 3)]);
        assert!(mk.touched().is_empty(), "nothing before ram_boot");
        assert!(!mk.bridge, "0x20001000 is not a bridge MMR");
        mk.entry(20, 0x100, &[]);
        rd(&mut mk, a, 6);
        wr(&mut mk, c);
        wr(&mut mk, a);
        mk.entry(30, 0x200, &[]); // new in the OS's table
        rd(&mut mk, b, 7);
        assert_eq!(mk.touched(), [(c, 0, 1), (b, 1, 0), (a, 1, 1)]);
        assert_eq!(mk.top_polled(1), [(b, 1, 7)]);
    }

    #[test]
    fn a_bridge_spi_event_is_activity() {
        // A burst completing (an event, no MMR write) must open the window, so the ISRs that
        // react to it and their pin edges run at the fine quantum (docs/devices/bridge.md).
        let marks = [MASTER, SLAVE].map(|_| Rc::new(RefCell::new(Marks::default())));
        let mut hook = bridge_event_hook(marks.clone());
        let ev = |core, dev| bus::FiredEvent {
            time: 0,
            seq: 0,
            core,
            device: DeviceId(dev),
            token: 0,
        };
        hook(&ev(MASTER, ids::SEC));
        hook(&ev(SLAVE, ids::SPI0));
        assert!(!marks[0].borrow().bridge && !marks[1].borrow().bridge);
        hook(&ev(MASTER, ids::SPI0));
        assert!(marks[0].borrow().bridge, "master SPI0 burst");
        hook(&ev(SLAVE, ids::SPI2));
        assert!(marks[1].borrow().bridge, "slave SPI2 clocked");
    }

    #[test]
    fn both_cores_bridge_marks_are_taken_in_the_quantum_they_were_set() {
        // a mark left for the next quantum is hidden state a snapshot lacks
        let marks = [MASTER, SLAVE].map(|_| Rc::new(RefCell::new(Marks::default())));
        for (k, mk) in marks.iter().enumerate() {
            let mut mk = mk.borrow_mut();
            mk.bridge = true;
            mk.bridge_why = 0x2004_0110 + k as u32;
        }
        let (why, n) = take_bridge_marks(&marks);
        assert_eq!(n, 2);
        assert_eq!(why, Some(0x2004_0110), "the master's trigger is reported");
        assert!(!marks[0].borrow().bridge && !marks[1].borrow().bridge);
        let mut p = QuantumPolicy::new(10_000, 50, 100_000);
        p.activity(30_000);
        assert_eq!(p.fine_until_ns, 130_000);
        assert_eq!(
            take_bridge_marks(&marks),
            (None, 0),
            "nothing left for the next quantum"
        );
        marks[1].borrow_mut().bridge = true;
        assert_eq!(take_bridge_marks(&marks), (Some(1 << 32 | 0x2004_0111), 1));
    }

    #[test]
    fn wires_still_off_rest_close_the_events_window_after_idle_ns() {
        let b = |off_rest, burst, changes| BridgeNow {
            off_rest,
            burst,
            changes,
        };
        // without `idle_ns` the window stays open while a wire is off rest
        let mut p = QuantumPolicy::events(10_000, 50);
        p.bridge(1_000, b(true, false, 1));
        p.bridge(9_000_000, b(true, false, 1));
        assert_eq!(p.quantum(9_000_000), 50);
        p.bridge(9_000_050, b(false, false, 2));
        assert_eq!(p.quantum(9_000_050), 10_000);
        assert_eq!(p.windows_opened, 1);
        // with it, the window ends `idle_ns` after the last change or burst
        let mut p = QuantumPolicy::events(10_000, 50).with_idle(100_000);
        p.bridge(1_000, b(true, false, 1));
        assert_eq!(p.fine_until_ns, 101_000);
        p.bridge(50_000, b(true, false, 2));
        assert_eq!(p.fine_until_ns, 150_000, "a change moves the end");
        p.bridge(60_000, b(true, true, 2));
        assert_eq!(p.fine_until_ns, u64::MAX, "a burst holds it open");
        p.bridge(70_000, b(true, false, 3));
        assert_eq!(p.fine_until_ns, 170_000, "from the burst's end");
        p.bridge(169_950, b(true, false, 3));
        assert_eq!(p.quantum(169_950), 50);
        assert!(!p.idle_closed(169_950, true));
        p.bridge(170_000, b(true, false, 3));
        assert_eq!(p.quantum(170_000), 10_000, "still for idle_ns: closed");
        assert!(p.idle_closed(170_000, true));
        assert!(!p.idle_closed(170_000, false));
        assert_eq!(p.windows_opened, 1);
        p.bridge(500_000, b(true, false, 4));
        assert_eq!(p.fine_until_ns, 600_000, "the next change reopens it");
        assert_eq!(p.windows_opened, 2);
        p.bridge(500_050, b(false, false, 5));
        assert_eq!(p.fine_until_ns, 500_050, "back at rest: closed at once");
        // a restore's count is taken as seen, not as a change
        p.seen(9);
        p.bridge(800_000, b(true, false, 9));
        assert_eq!(p.quantum(800_000), 10_000);
    }

    #[test]
    fn a_zero_fine_quantum_turns_windows_off() {
        let mut p = QuantumPolicy::new(10_000, 0, 100_000);
        p.activity(0);
        assert_eq!(p.quantum(1), 10_000);
    }

    #[test]
    fn bridge_mmrs_are_the_gpio_ports_and_the_bridge_spis() {
        // PORTA_FER_CLR (PA4), PORTC_DATA_SET (PC11), SPI0_CTL, SPI2_TFIFO (HRM Table A-45..)
        for a in [0x2004_0008, 0x2004_0110, 0x2005_5004, 0x2005_7058] {
            assert!(is_bridge_mmr(a), "{a:08x}");
        }
        // PORTD_FER, SPI1_CTL, a PINT0 register
        for a in [0x2004_0180, 0x2005_6004, 0x2004_1000] {
            assert!(!is_bridge_mmr(a), "{a:08x}");
        }
    }

    /// `schedsens:`: what a core's access to a device that receives from the other core is.
    #[test]
    fn receiving_accesses_are_the_bridge_inputs_the_pints_and_the_bridge_spi() {
        let read = |addr| MmrEvent::Read {
            addr,
            width: cpu_api::Width::B4,
            value: 0,
        };
        let write = |addr| MmrEvent::Write {
            addr,
            width: cpu_api::Width::B4,
            value: 0,
        };
        // PORTA_DATA and PORTC_DATA read by the master (PA6, PC5), PORTB_DATA by the slave (PB15)
        assert_eq!(receives_from_peer(0, &read(0x2004_000c)), TOUCH_PIN);
        assert_eq!(receives_from_peer(0, &read(0x2004_010c)), TOUCH_PIN);
        assert_eq!(receives_from_peer(1, &read(0x2004_008c)), TOUCH_PIN);
        // the other core's input port, a data write, another port register: not a receive
        assert_eq!(receives_from_peer(0, &read(0x2004_008c)), 0);
        assert_eq!(receives_from_peer(1, &read(0x2004_000c)), 0);
        assert_eq!(receives_from_peer(0, &write(0x2004_000c)), 0);
        assert_eq!(receives_from_peer(0, &read(0x2004_0000)), 0);
        // PINT0/1 either way, not PINT2
        assert_eq!(receives_from_peer(1, &write(0x2004_1004)), TOUCH_PINT);
        assert_eq!(receives_from_peer(0, &read(0x2004_1124)), TOUCH_PINT);
        assert_eq!(receives_from_peer(0, &read(0x2004_1200)), 0);
        // the core's own bridge SPI only
        assert_eq!(receives_from_peer(0, &read(0x2005_5040)), TOUCH_SPI);
        assert_eq!(receives_from_peer(1, &write(0x2005_7004)), TOUCH_SPI);
        assert_eq!(receives_from_peer(0, &read(0x2005_7040)), 0);
        assert_eq!(receives_from_peer(0, &MmrEvent::Line("idle")), 0);
    }
}
