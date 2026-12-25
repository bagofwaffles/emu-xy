//! A BF60x-style SPI controller in master or slave mode with DMA on both sides: the two ends of the
//! SPI bridge between the cores (SPI0 on the master with DMA4/DMA5, SPI2 on the slave with
//! DMA8/DMA9), talking through a [`crate::bridge::SpiLink`]. The subset's `spi0` (a scripted peer)
//! and `spi2` (the flash) stay as they are for the bootloader replay; this module is what the board
//! installs when the slave is a real core.
//!
//! HRM: "Serial Peripheral Interface (SPI)" chapter (ch. 29). Register addresses checked against
//! Tables A-55 (SPI0) and A-57 (SPI2): `IMSK` is at `0x30` (it was modelled at `0x2c`, which is no
//! register; it is read-only, Table 29-21, so only `IMSK_SET`/`CLR` change it). Bits checked: `CTL`
//! EN/MSTR/SIZE (Table 29-17), `RXCTL`/`TXCTL` bits 0, 2, 3 (Tables 29-29, 29-35), `STAT` TF/RF and
//! their write-one-to-clear (Table 29-31), `ILAT`/`ILAT_CLR` (Tables 29-19, 29-20), `SLVSEL`
//! SSE3/SSEL3 (Table 29-30); SEC sources 0x24..0x27 and 0x2c..0x2f (Table 29-2). Layout as `spi2`
//! (`CTL` `0x04`, `RXCTL` `0x08`, `TXCTL` `0x0c`, `CLK` `0x10`, `DLY` `0x14`, `SLVSEL` `0x18`,
//! `RWC` `0x1c`, `RWCR` `0x20`, `TWC` `0x24`, `TWCR` `0x28`, `IMSK` `0x30`, `IMSK_CLR` `0x34`,
//! `IMSK_SET` `0x38`, `STAT` `0x40`, `ILAT` `0x44`, `ILAT_CLR` `0x48`, `RFIFO` `0x50`, `TFIFO`
//! `0x58`). Bits used, with the firmware writes they are read from (the rebuilt
//! `spi_bridge_bfm.cpp`/`spi_bridge_bfs.cpp`, `boot_bfs.c`): `CTL` bit 0 EN, bit 1 MSTR (`0x12` at
//! boot and `|= 0x2082` in the bridge on the master; never set on the slave), bits 9–10 SIZE (0 =
//! 8-bit, 1 = 16-bit, 2 = 32-bit words: `0x510` in the bridge, none in the byte-wise boot stream);
//! `TXCTL` bit 0 TEN, bit 2 TTI; `RXCTL` bit 0 REN, bit 2 RTI; `TWC`/`RWC` the word counts,
//! `TWCR`/`RWCR` the live counters; `STAT`/`ILAT` bit 10 RF, bit 11 TF; `SLVSEL` bit 3 / bit 11 the
//! hardware select SSEL3 (logged `select`/`deselect` as `spi0` does). The word-count enables
//! (`TXCTL`/`RXCTL` bit 3 by the seed's names) are **not** consulted: a non-zero `TWC`/`RWC` is the
//! count and a zero one means "unlimited, TF after every transfer" (`// observed:` the slave's
//! bridge initialises `TXCTL` to `0x10101`, clearing bit 3, writes `TWC = len / 4` for every reply
//! and expects TF once the master has clocked that many words; the master keeps bit 3 set from its
//! `0x10018`; the boot stream never writes `TWC` and polls TF after each byte).
//!
//! Behaviour:
//! - **Master.** A transfer ("burst") starts when EN and MSTR are set and either the transmit
//!   side has words (TEN and TTI, words from `TFIFO` writes or the paced TX DMA channel, up to
//!   what is left of `TWC`; with a non-zero `TWC` the DMA reads past the count into the TX FIFO
//!   and its own FIFO, so a DMA longer than `TWC` by less than those hold completes) or the receive side initiates (REN and RTI, what is left of `RWC`).
//!   Words written to `TFIFO` with no DMA running are clocked at once (the polled boot stream:
//!   `// observed:` `bfs_spi_send` writes `TFIFO`, polls `STAT.TF`, clears it and reads
//!   `RFIFO`); a DMA-fed burst completes after `words × clocks × (CLK + 1) / SCLK0`, where a
//!   word's clocks are its bits over the data lines `CTL.MIOM` uses ([`clocks_per_word`]). At
//!   completion the words go to the link, the slave's queued words (or its idle word) come
//!   back into the RX FIFO or the paced RX DMA channel when REN, the counters advance, TF
//!   latches when `TWC` is reached (or after every burst with `TWC` zero), RF when `RWC` is,
//!   and the slave controller is told how many words were clocked
//!   (`DeviceCtx::schedule_for`, `bridge.md`).
//! - **Slave.** With EN and TEN the controller queues its words on the link ahead of the master's
//!   clocks (what the hardware shifts out of its TX FIFO), `TWC` words at most (the FIFO's depth
//!   and the shift register with `TWC` zero); TF latches once the master has clocked `TWC` of them. Clearing TEN withdraws
//!   the unclocked words and empties the TX FIFO (`// observed:` the slave's reply descriptor lists
//!   end in an 8-byte pad past `TWC` that must not leak into the next reply, and the firmware never
//!   flushes a FIFO). Words clocked in with REN pass through the RX FIFO: the running RX DMA
//!   channel drains it a word at a time (the word that ends its program is taken whole), and what
//!   is left waits for the next program or `RFIFO` reads; without REN they go nowhere. Past the
//!   FIFO's depth the newest word is lost (logged `rx overrun`), except on a slave with RX flow
//!   control, which keeps them all (logged `rx held`: the words a master that does not obey the
//!   slave's `SPI_RDY` clocked in one burst; one that obeys stops at the watermark, below).
//!   Disabling the controller clears the RX and TX FIFOs (HRM p. 29-61, 29-75). Enabling the slave
//!   controller ends the boot ROM's turn on the link (`SpiLink::set_boot_sink`).
//! - **`STAT`'s FIFO fields** (HRM Table 29-31, pp. 29-70–29-71; p. 29-11: RFE says when
//!   `RFIFO` can be read, TFF when `TFIFO` can be written). The FIFOs hold 8 bytes: 8 words of 8
//!   bits, 4 of 16, 2 of 32 ([`fifo_words`]; p. 29-61, p. 29-75). RFS (bits 14:12) is the RX
//!   FIFO's occupancy in quarters, rounded up (0 empty to 4 full), and RFE (bit 22) is 1 exactly
//!   while it holds no word. TFS (bits 18:16) is the TX FIFO's free room in quarters, rounded
//!   down (0 full to 4 empty). TFF (bit 23) is 1 while no word can be written. On the master,
//!   the TX FIFO is `txq`. On the slave, the words that wait are `txq` plus the words queued on
//!   the link that the master has not clocked yet; the first of them is in the shift register,
//!   which the slave loads from the FIFO ahead of the next transfer (p. 29-34, step 4c), so TFF
//!   sets one word past the FIFO's depth and TFS counts the rest. A TX DMA reads memory ahead
//!   of the FIFO into its own 64-byte FIFO (Table 19-2, p. 19-3), and without SYNC its work unit
//!   completes once it has read the last data (p. 19-21), so `txq` can hold more than the TX
//!   FIFO; those words read as a full TX FIFO. A master
//!   with no DMA running drains `TFIFO` writes at once, so its TFF never sets on the register
//!   path. A receive-initiated master (REN and RTI) with no RX DMA clocks only as many words as
//!   its RX FIFO has room for, and clocks more as `RFIFO` reads free it. The HRM says, for
//!   RTI, that no new transfer initiates while the RX FIFO is full (p. 29-12). Before this, the
//!   master clocked all of `RWC` at once and lost the words past the FIFO's depth to overrun.
//! - **`STAT.SPIF`** (bit 0, R/NW; Table 29-31, p. 29-74: "a single word transfer is
//!   complete"; `STAT` resets to `0x00440001`, Figure 29-35, so SPIF reads 1 when idle). It is
//!   1 while no word is in flight and none waits to go out: the TX FIFO as TFF counts it is
//!   empty, and no burst is pending (the master's own; on the slave, the master's burst on the
//!   link). The HRM does not say when SPIF clears, and p. 29-11 warns that it can behave
//!   slightly differently from other devices; this rule is the model's (`docs/devices/spi.md`).
//!   `// observed:` waffle-boot's dual/quad I/O slave send has no receive side to count its
//!   words and ends on TFS empty and SPIF set.
//! - **Flow control at the master.** HRM p. 29-9 ("Flow Control"): in master mode `SPI_RDY` is an
//!   input; while the slave deasserts it the master initiates no new transfer, a transfer already
//!   in flight continues, and `STAT.FCS` (bit 20, R/NW, Table 29-31) reads 1 ("Stall (RDY pin
//!   deasserted)"); when it is asserted again the master resumes and FCS clears. `CTL.FCEN` (bit
//!   13) enables it and `CTL.FCPL` (bit 15) sets the polarity (0 active low, Table 29-17); FCCH and
//!   FCWM apply only to a slave. The input is PA6 while its FER is set and `PORT_MUX` selects
//!   function 2 (data sheet Table 8: PA_06's functions are TM0_TMR1, SPI0_SEL2, SPI0_RDY,
//!   SMC0_A06); the GPIO tells the master of PA6's level and FER
//!   ([`crate::gpio::Gpio::add_pin_listener`]). The stall is per word (Figure 29-6 shows the clock
//!   pausing between words): a polled `TFIFO` word written while RDY is deasserted waits in the TX
//!   FIFO, so TFS, TFF and SPIF count it and `TWCR`/TF wait for it; a scheduled DMA-fed burst is
//!   cut to the words started by the time RDY falls (the word in flight completes), and the rest go
//!   in the burst that starts when RDY returns; a receive-initiated transfer waits as well. Assumed
//!   where the HRM is silent: an unrouted `SPI_RDY` counts as asserted (no stall), and a stall
//!   begun by a `CTL` write (FCEN set while the pin is deasserted) does not cut a burst already
//!   scheduled. Logged `spi0 rdy stall` / `spi0 rdy resume` when the pin changes the state.
//!   `// observed:` waffle-boot's master sets FCEN with PA6 routed, and its slave takes its ready line
//!   back between the parts of a request; the factory bootloader routes PA6 too, but no word of its
//!   boot stream waits on it (it writes a byte only once PA6 is low); the factory OS takes PA6 back
//!   as a GPIO.
//! - **Flow control at the slave.** HRM p. 29-9: in slave mode `SPI_RDY` is an output, deasserted
//!   as the TX FIFO nears empty (`CTL.FCCH` 1) or the RX FIFO nears full (FCCH 0), at the
//!   `CTL.FCWM` watermark (Table 29-17, p. 29-39: 0 TX empty or RX full, 1 75 %, 2 50 %), "purely
//!   based on the FIFO status", with FCEN on an enabled slave; FCPL sets the polarity. The FIFOs'
//!   size for the watermark is the HRM's (8 bytes: 2 words of 32 bits, p. 29-75). The slave
//!   publishes its output on the link after every change ([`SlaveFc`]); while PA4 is handed to SPI2
//!   (FER) with `PORT_MUX` function 2 (`SPI2_RDY`, data sheet Table 8) the pin mirror carries it to
//!   the master's PA6 (the slave has its GPIO re-tell port A, [`crate::gpio::retell_token`]), and
//!   the master's stall acts on it. Since the model delivers a master burst's words at its end, the
//!   slave also publishes how many words the master may clock before the watermark is met; a master
//!   that obeys `SPI_RDY` clocks no more (so no word comes out of an empty TX FIFO, and none past
//!   the RX watermark) and is woken when the slave has room again. Assumed: a running RX DMA keeps
//!   the RX FIFO off the watermark (no limit), and words held past the end of an RX DMA program
//!   (`rx held`) do not count toward it (the burst-at-once delivery puts them there at an instant
//!   the FIFO never showed the master); FCWM 3 (reserved) is taken as 0. Logged `spi2 ready
//!   deassert` / `spi2 ready assert`.
//! - **Transmit status on the slave.** `TWC` reads the words left to clock out, one less per word
//!   (Table 29-13, p. 29-29: TF when "SPI_TWC decrements to zero"), on either role; on the slave TF
//!   sets when the last counted word has been clocked out (the HRM gives TF and TWCEN for a master
//!   only, Tables 29-31 and 29-35, p. 29-72 and p. 29-79; the model counts on the slave as before,
//!   the observed bridge's reading). `STAT.TUR` (bit 5, W1C): the master clocked a word with the
//!   slave's TX FIFO empty, TEN on (Table 29-14, p. 29-30; the word is the idle word, not the last
//!   word TDU 0 would resend). `STAT.TC` (bit 6, W1C): a core `TFIFO` write into an empty TX FIFO
//!   while the master's burst is being shifted (the model has no bit timing; the word still goes
//!   whole). Both are error interrupts (Table 29-14); the error source is not modelled, so they
//!   never raise the status source. Logged `spi2 tx underrun <n>`, `spi2 tx collision`.
//! - **Interrupt**: the status source (`0x25` / `0x2d`) is a level, `ILAT & IMSK`, re-evaluated
//!   after each `IMSK`/`STAT`/`ILAT_CLR` write and at the source's retire; the DMA channels'
//!   own sources are the `dma` device's. `IMSK_SET`/`IMSK_CLR` read `IMSK` and `ILAT_CLR` reads
//!   `ILAT` (their fields are R/W1S and R/W1C bits of those registers, Tables 29-20, 29-22,
//!   29-23).
//!
//! Not modelled: the chip-select signals' effect on the data path (the firmware's PA6/PB15
//! handshake orders the transfers; the GPIO pins are mirrored by `bridge::PinMirror`), the
//! clock phase and polarity, LSB-first, the data-request watermarks and sources (TDR, RDR,
//! TUWM, TRWM), `TXCTL.TDU`, the `TWCR` reload (`TWCR` reads the words clocked), the error
//! sources (`0x24`/`0x2c`) and the other error bits; of the MIO modes, everything but their
//! timing (the one-channel rule, `SOSI`'s bit order, the pins).
//!
//! - **Multi-I/O timing** (`CTL.MIOM`, bits 21:20, Table 29-17, p. 29-39; pp. 29-2, 29-12 and
//!   29-13): dual I/O shifts 2 bits on each edge and quad I/O 4, so a word takes half or a
//!   quarter of its single-I/O clocks ([`clocks_per_word`]). Only the master's burst is timed, on
//!   every path (TX DMA, receive-initiated with RX DMA, a burst cut by `SPI_RDY`), so its `CTL`
//!   decides; the slave's MIOM is not consulted, and a pair whose modes differ still passes whole
//!   words (assumed: the HRM does not say what a mismatch does). From the HRM, not measured.
//!   `// observed:` the factory bootloader and OS run the bridge in quad I/O from the link check
//!   on (the master's `CTL |= 0x240000`, the slave's `0x222510`); waffle-boot uses it for the OS
//!   copy.

use crate::bridge::{SlaveFc, SpiLinkHandle};
use crate::sec::Request;
use crate::stream::PacedChannel;
use crate::util::store_backing;
use bus::{CoreId, Device, DeviceCtx, DeviceId, EventHandle, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// SPI0's base (the master's bridge end).
pub const SPI0_BASE: u32 = 0x2005_5000;
/// SPI2's base (the slave's bridge end).
pub const SPI2_BASE: u32 = 0x2005_7000;
/// `SPI0` status source.
pub const SPI0_STATUS_SID: u32 = 0x25;
/// `SPI2` status source.
pub const SPI2_STATUS_SID: u32 = 0x2d;
/// Register offsets.
pub const CTL: u32 = 0x04;
pub const RXCTL: u32 = 0x08;
pub const TXCTL: u32 = 0x0c;
pub const CLK: u32 = 0x10;
pub const SLVSEL: u32 = 0x18;
pub const RWC: u32 = 0x1c;
pub const RWCR: u32 = 0x20;
pub const TWC: u32 = 0x24;
pub const TWCR: u32 = 0x28;
pub const IMSK: u32 = 0x30;
pub const IMSK_CLR: u32 = 0x34;
pub const IMSK_SET: u32 = 0x38;
pub const STAT: u32 = 0x40;
pub const ILAT: u32 = 0x44;
pub const ILAT_CLR: u32 = 0x48;
pub const RFIFO: u32 = 0x50;
pub const TFIFO: u32 = 0x58;
/// `STAT.RF`.
pub const STAT_RF: u32 = 0x400;
/// `STAT.TF`.
pub const STAT_TF: u32 = 0x800;
/// `STAT.SPIF`: SPI finished, no word in flight or waiting to go out (HRM Table 29-31).
pub const STAT_SPIF: u32 = 1;
/// `STAT.RFE`: the RX FIFO is empty (HRM Table 29-31).
pub const STAT_RFE: u32 = 1 << 22;
/// `STAT.TFF`: the TX FIFO is full (HRM Table 29-31).
pub const STAT_TFF: u32 = 1 << 23;
/// `CTL.FCEN`, flow control enable (HRM p. 29-9).
pub const CTL_FCEN: u32 = 1 << 13;
/// `CTL.FCPL`, flow control polarity: 0 active-low, 1 active-high `SPI_RDY` (Table 29-17).
pub const CTL_FCPL: u32 = 1 << 15;
/// `STAT.FCS`, flow control stall indication (bit 20, R/NW; Table 29-31, p. 29-71).
pub const STAT_FCS: u32 = 1 << 20;
/// `SPI0_RDY`'s pin: PA6, multiplexed function 2 (data sheet Table 8, "Signal Multiplexing for
/// Port A": `PA_06` TM0_TMR1, SPI0_SEL2, SPI0_RDY, SMC0_A06).
pub const RDY_PIN_MASK: u32 = 1 << 6;
/// The `PORT_MUX` function that routes PA6 to `SPI0_RDY`.
pub const RDY_PIN_MUX: u32 = 2;
/// `CTL.FCCH`, flow control channel: 0 = RX, 1 = TX.
pub const CTL_FCCH: u32 = 1 << 14;
/// `CTL.FCWM`, the slave's flow-control watermark (bits 17:16, Table 29-17, p. 29-39).
pub const CTL_FCWM_SHIFT: u32 = 16;
/// `STAT.TUR`, transmit underrun (bit 5, R/W1C; Table 29-31, p. 29-73).
pub const STAT_TUR: u32 = 1 << 5;
/// `STAT.TC`, transmit collision (bit 6, R/W1C; Table 29-31, p. 29-73).
pub const STAT_TC: u32 = 1 << 6;
/// The error bits the model latches. They belong to the error interrupt (Table 29-14), which
/// is not modelled, so they never raise the status source.
const ERR_BITS: u32 = STAT_TUR | STAT_TC;
/// The hardware FIFOs' size in bytes: 8 words of 8 bits, 4 of 16, 2 of 32 (HRM p. 29-75,
/// `SPI_TFIFO`; p. 29-61 for the RX FIFO). The slave's flow-control watermarks (FCWM) are
/// fractions of it, and the model's queues hold what it holds ([`fifo_words`]).
pub const FIFO_BYTES: usize = 8;

/// The RX and TX FIFOs' depth in words at this `CTL`'s word size: 8, 4 or 2 (HRM p. 29-61,
/// `SPI_RFIFO`, and p. 29-75, `SPI_TFIFO`: "the size of the ... FIFO is 8 if the word size is
/// 8-bit, or ... 4 if ... 16-bit, or ... 2 if ... 32-bit").
pub fn fifo_words(ctl: u32) -> usize {
    FIFO_BYTES / usize::from(ctl_word_bytes(ctl))
}

/// The SPI DMA channels' own FIFO, bytes (HRM Table 19-2, p. 19-3: 64 for DMA4 to DMA9). A
/// transmit channel reads memory into it ahead of the peripheral, and without SYNC its work unit
/// completes when it has read the last data from memory, with data still in its FIFO and not yet
/// at the peripheral (p. 19-21).
pub const DMA_FIFO_BYTES: usize = 64;
/// The `PORT_MUX` function that routes the slave's ready pin (PA4) to `SPI2_RDY` (data sheet
/// Table 8, "Signal Multiplexing for Port A": `PA_04`'s function 2).
pub const SLAVE_RDY_PIN_MUX: u32 = 2;
/// Words a DMA-fed burst clocks at most before re-evaluating.
pub const BURST_WORDS: usize = 1024;
/// SCLK0 (observed after the INIT stage: 100 MHz).
pub const DEFAULT_SCLK_HZ: u64 = 100_000_000;

/// `CTL.MIOM`, multiple I/O mode (bits 21:20, Table 29-17, p. 29-39): 0 off, 1 dual I/O (DIOM),
/// 2 quad I/O (QIOM), 3 reserved; changed only while EN is clear.
pub const CTL_MIOM_SHIFT: u32 = 20;

/// The bytes of a word at `CTL.SIZE` (bits 10:9): 1, 2 or 4 (3, reserved, as 4).
fn ctl_word_bytes(ctl: u32) -> u8 {
    match (ctl >> 9) & 3 {
        0 => 1,
        1 => 2,
        _ => 4,
    }
}

/// The data lines a word is shifted over at `CTL.MIOM`: 1, 2 in DIOM, 4 in QIOM. The HRM (pp.
/// 29-12 and 29-13) has DIOM shift 2 bits and QIOM 4 bits on each edge, over MOSI and MISO, or
/// `SPI_D3:0`, all in one direction. MIOM 3 is reserved; the model takes it as 1 (assumed).
pub fn ctl_lanes(ctl: u32) -> u64 {
    match (ctl >> CTL_MIOM_SHIFT) & 3 {
        1 => 2,
        2 => 4,
        _ => 1,
    }
}

/// The SPI clocks one word takes at this `CTL`: the word's bits (SIZE) over the data lines MIOM
/// uses ([`ctl_lanes`]): 8, 16 or 32 clocks in single I/O, half that in DIOM, a quarter in QIOM.
/// The one place the model derives a word's length; the burst times are this times `CLK + 1`
/// SCLK0 periods (`BAUD`, Table 29-16, p. 29-36). From the HRM, not measured on a unit. A transfer is timed only
/// at the master, which drives the clock, so a slave whose MIOM differs changes nothing: its words
/// still go both ways whole (the HRM does not say what a mismatch does on the wires; the model's
/// assumption).
pub fn clocks_per_word(ctl: u32) -> u64 {
    8 * u64::from(ctl_word_bytes(ctl)) / ctl_lanes(ctl)
}

/// Which end of the link this controller is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The master: clocks the transfers; `peer` is the slave controller's bus and device.
    Master { peer: (CoreId, DeviceId) },
    /// The slave: supplies words ahead of the master's clocks.
    Slave,
}

/// Construction parameters.
#[derive(Clone, Debug)]
pub struct SpiConfig {
    /// A short name for traces and snapshots (`spi0`, `spi2`).
    pub name: String,
    /// The register base.
    pub base: u32,
    /// The status SEC source.
    pub status_sid: u32,
    /// The TX and RX DMA channels (paced on the `dma` device).
    pub tx_ch: u8,
    pub rx_ch: u8,
    /// SCLK0 for the bit timing.
    pub sclk_hz: u64,
    /// Whether this controller snapshots the shared link (exactly one side must).
    pub snapshot_link: bool,
}

impl SpiConfig {
    /// SPI0 on the master.
    pub fn spi0() -> SpiConfig {
        SpiConfig {
            name: "spi0".into(),
            base: SPI0_BASE,
            status_sid: SPI0_STATUS_SID,
            tx_ch: 4,
            rx_ch: 5,
            sclk_hz: DEFAULT_SCLK_HZ,
            snapshot_link: false,
        }
    }

    /// SPI2 on the slave.
    pub fn spi2_slave() -> SpiConfig {
        SpiConfig {
            name: "spi2".into(),
            base: SPI2_BASE,
            status_sid: SPI2_STATUS_SID,
            tx_ch: 8,
            rx_ch: 9,
            sclk_hz: DEFAULT_SCLK_HZ,
            snapshot_link: true,
        }
    }
}

/// Event and notification tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// A master burst of `n` words completes.
    Burst(u32),
    /// The slave is told the master clocked `n` words, `taken` of them the slave's.
    Clocked { n: u32, taken: u32 },
    /// The master, stopped at the slave's flow-control budget, is told the slave has room again.
    Wake,
}

impl Token {
    /// Encode.
    pub fn encode(self) -> u64 {
        match self {
            Token::Burst(n) => (1 << 60) | u64::from(n),
            Token::Clocked { n, taken } => (2 << 60) | (u64::from(n) << 32) | u64::from(taken),
            Token::Wake => 3 << 60,
        }
    }

    /// Decode.
    pub fn decode(t: u64) -> Option<Token> {
        match t >> 60 {
            1 => Some(Token::Burst(t as u32)),
            3 => Some(Token::Wake),
            2 => Some(Token::Clocked {
                n: (t >> 32) as u32 & 0x0fff_ffff,
                taken: t as u32,
            }),
            _ => None,
        }
    }
}

/// The controller.
pub struct Spi {
    cfg: SpiConfig,
    role: Role,
    link: SpiLinkHandle,
    sec: DeviceId,
    tx: PacedChannel,
    rx: PacedChannel,
    /// Words waiting to go out (the TX FIFO and what the DMA staged).
    txq: VecDeque<u32>,
    /// Words from `TFIFO` writes in `txq` (the rest came from the DMA).
    rfifo: VecDeque<u32>,
    last_rx: u32,
    lat: u32,
    imsk: u32,
    twc: u32,
    rwc: u32,
    twcr: u32,
    rwcr: u32,
    selected: bool,
    n_sel: u64,
    burst: Option<(u32, EventHandle)>,
    ten_was: bool,
    capture: Option<Rc<RefCell<Vec<u8>>>>,
    /// The master's `SPI_RDY` pin (PA6) as the GPIO last told it: its level and whether its
    /// FER hands it to the peripheral. Snapshotted only while the FER is set (the level is
    /// told again with any FER change).
    rdy_level: bool,
    rdy_fer: bool,
    /// The slave: the GPIO and port of its ready pin, told to re-tell the port to its listeners
    /// (the pin mirror) when the `SPI_RDY` output changes.
    rdy_gpio: Option<(DeviceId, u8)>,
    /// The words at the front of `rfifo` that a burst delivered past the end of the RX DMA program
    /// running when it arrived (`rx held`); they do not count toward the slave's RX flow-control
    /// watermark (`slave_fc`).
    dma_held: usize,
    /// The words of the burst in hand, out and in: empty between callbacks, kept for their room.
    out: Vec<u32>,
    back: Vec<u32>,
}

impl Spi {
    /// A controller over `link`, with its DMA channels on `dma` and its status source on
    /// `sec`.
    pub fn new(
        cfg: SpiConfig,
        role: Role,
        link: SpiLinkHandle,
        dma: DeviceId,
        sec: DeviceId,
    ) -> Spi {
        Spi {
            tx: PacedChannel::new(cfg.tx_ch, dma),
            rx: PacedChannel::new(cfg.rx_ch, dma),
            cfg,
            role,
            link,
            sec,
            txq: VecDeque::new(),
            rfifo: VecDeque::new(),
            last_rx: 0,
            lat: 0,
            imsk: 0,
            twc: 0,
            rwc: 0,
            twcr: 0,
            rwcr: 0,
            selected: false,
            n_sel: 0,
            burst: None,
            ten_was: false,
            capture: None,
            rdy_level: false,
            rdy_fer: false,
            rdy_gpio: None,
            dma_held: 0,
            out: Vec::new(),
            back: Vec::new(),
        }
    }

    /// The slave's ready pin is on `port` of the GPIO `gpio`: when the controller's `SPI_RDY`
    /// output changes, the GPIO is asked to re-tell that port to its listeners, so the pin mirror
    /// ([`crate::bridge::PinMirror::with_spi_rdy`]) carries the new level. Wiring.
    pub fn with_rdy_gpio(mut self, gpio: DeviceId, port: u8) -> Spi {
        self.rdy_gpio = Some((gpio, port));
        self
    }

    /// Record every byte sent (the reference boot emulator's `spi0_tx.bin`).
    pub fn set_capture(&mut self, sink: Rc<RefCell<Vec<u8>>>) {
        self.capture = Some(sink);
    }

    /// The link.
    pub fn link(&self) -> &SpiLinkHandle {
        &self.link
    }

    fn reg(&self, off: u32) -> u32 {
        self.cfg.base + off
    }

    fn word_bytes(&self, ctx: &DeviceCtx<'_>) -> u8 {
        ctl_word_bytes(ctx.backing_u32(self.reg(CTL)))
    }

    /// The FIFOs' depth in words at the current word size ([`fifo_words`]).
    fn depth(&self, ctx: &DeviceCtx<'_>) -> usize {
        fifo_words(ctx.backing_u32(self.reg(CTL)))
    }

    /// The words that wait to be clocked out: on the master `txq` (the TX FIFO; the shift
    /// register is loaded at the start of a transfer, HRM p. 29-31 step 5); on the slave `txq`
    /// and the words queued on the link that the master has not clocked yet.
    fn tx_words(&self) -> usize {
        match self.role {
            Role::Master { .. } => self.txq.len(),
            Role::Slave => self.txq.len() + self.link.borrow().s2m_len(),
        }
    }

    /// How many words can wait to go out: the TX FIFO's depth, and on a slave one more in the
    /// transmit shift register, which the slave loads from the FIFO ahead of the next transfer
    /// (HRM p. 29-34, slave DMA mode, step 4c).
    fn tx_pipe(&self, ctx: &DeviceCtx<'_>) -> usize {
        match self.role {
            Role::Master { .. } => self.depth(ctx),
            Role::Slave => self.depth(ctx) + 1,
        }
    }

    /// How many words a TX DMA reads ahead of the clocks: the transmit pipe and the DMA
    /// channel's own FIFO ([`DMA_FIFO_BYTES`]).
    fn tx_read_ahead(&self, ctx: &DeviceCtx<'_>) -> usize {
        self.tx_pipe(ctx) + DMA_FIFO_BYTES / usize::from(self.word_bytes(ctx))
    }

    /// The words in the TX FIFO itself: on a slave the first waiting word is in the shift
    /// register.
    fn tx_fifo_level(&self) -> usize {
        match self.role {
            Role::Master { .. } => self.txq.len(),
            Role::Slave => self.tx_words().saturating_sub(1),
        }
    }

    fn stat(&self, ctx: &DeviceCtx<'_>) -> u32 {
        // RFS and TFS in quarters of the FIFO (Table 29-31: RFS 0 empty to 4 full, TFS 0 full
        // to 4 empty)
        let d = self.depth(ctx);
        let rfs = ((4 * self.rfifo.len()).div_ceil(d)).min(4) as u32;
        let tx_fifo = self.tx_fifo_level().min(d);
        let tfs = (4 * (d - tx_fifo) / d) as u32;
        let rfe = if self.rfifo.is_empty() { STAT_RFE } else { 0 };
        let tx_words = self.tx_words();
        let tff = if tx_words >= self.tx_pipe(ctx) {
            STAT_TFF
        } else {
            0
        };
        let shifting = match self.role {
            Role::Master { .. } => self.burst.is_some(),
            Role::Slave => self.link.borrow().burst_pending(),
        };
        let spif = if tx_words == 0 && !shifting {
            STAT_SPIF
        } else {
            0
        };
        let fcs = if self.rdy_deasserted(ctx) {
            STAT_FCS
        } else {
            0
        };
        self.lat | (rfs << 12) | (tfs << 16) | rfe | tff | spif | fcs
    }

    /// The slave's `SPI_RDY` output (HRM p. 29-9, "Flow Control": in slave mode the pin is an
    /// output, deasserted as the TX FIFO nears empty (FCCH 1) or the RX FIFO nears full
    /// (FCCH 0), at the FCWM watermark, "purely based on the FIFO status", not the word
    /// counters). FCWM (Table 29-17, p. 29-39): 0 TX FIFO empty or RX FIFO full, 1 TX FIFO
    /// 75 % or more empty or RX FIFO 75 % or more full, 2 the same at 50 %; 3 is reserved and
    /// taken as 0 (assumed). The FIFOs' size is the HRM's ([`FIFO_BYTES`]). The TX FIFO is
    /// `txq` and the words queued on the link (what `STAT.TFS`/TFF count); the RX FIFO is
    /// `rfifo`. `None` unless the controller is an enabled slave with FCEN.
    fn slave_fc(&self, ctx: &DeviceCtx<'_>) -> Option<SlaveFc> {
        if !matches!(self.role, Role::Slave) {
            return None;
        }
        let ctl = ctx.backing_u32(self.reg(CTL));
        if ctl & (1 | 2 | CTL_FCEN) != 1 | CTL_FCEN {
            return None;
        }
        let depth = self.depth(ctx);
        let wm = match (ctl >> CTL_FCWM_SHIFT) & 3 {
            3 => 0,
            w => w as usize,
        };
        let (deasserted, budget) = if ctl & CTL_FCCH != 0 {
            // deasserted while at most wm quarters of the TX FIFO are full
            let occ = self.txq.len() + self.link.borrow().s2m_len();
            let low = depth * wm / 4;
            (occ <= low, Some((occ - occ.min(low)) as u32))
        } else {
            // deasserted from (4 - wm) quarters full; a running RX DMA keeps the FIFO from
            // filling (assumed: no budget then), and with REN clear nothing enters it
            let occ = self.rfifo.len() - self.dma_held.min(self.rfifo.len());
            let high = (depth * (4 - wm)).div_ceil(4).max(1);
            let rx = ctx.backing_u32(self.reg(RXCTL));
            let draining = self.rx.running() && self.rx.wnr() == Some(true);
            let budget = if rx & 1 == 0 || draining {
                None
            } else {
                Some((high - occ.min(high)) as u32)
            };
            (occ >= high, budget)
        };
        Some(SlaveFc {
            high: deasserted != (ctl & CTL_FCPL != 0),
            deasserted,
            budget,
        })
    }

    /// Publish the slave's `SPI_RDY` output on the link; when the pin level changes, or the
    /// controller's enable changed since `was_enabled` (a disabled SPI2 leaves the pin undriven,
    /// which the master reads high, `bridge.md` assumption 1), have the GPIO re-tell the ready
    /// pin's port so the mirror carries it to the master, and wake a master that stopped at the
    /// budget once there is room.
    fn publish_fc(&mut self, ctx: &mut DeviceCtx<'_>, was_enabled: bool) {
        if !matches!(self.role, Role::Slave) {
            return;
        }
        let fc = self.slave_fc(ctx);
        let (old, wake, en_changed) = {
            let mut l = self.link.borrow_mut();
            let old = l.slave_fc();
            l.set_slave_fc(fc);
            let wake = if l.fc_cap() != Some(0) {
                l.take_fc_waiter()
            } else {
                None
            };
            (old, wake, l.slave_enabled() != was_enabled)
        };
        let was = old.is_some_and(|f| f.deasserted);
        let now = fc.is_some_and(|f| f.deasserted);
        if was != now {
            let what = if now { "deassert" } else { "assert" };
            ctx.log_fmt(format_args!("{} ready {what}", self.cfg.name));
        }
        if en_changed || old.map(|f| f.high) != fc.map(|f| f.high) {
            if let Some((g, port)) = self.rdy_gpio {
                ctx.notify(g, crate::gpio::retell_token(port));
            }
        }
        if let Some((core, dev)) = wake {
            ctx.schedule_for(core, dev, 0, Token::Wake.encode());
        }
    }

    /// Whether a master with flow control on sees its `SPI_RDY` input deasserted (HRM p. 29-9;
    /// `CTL` FCEN, FCPL, Table 29-17). The input is PA6 while its FER is set and `PORT_MUX`
    /// selects function 2; with the pin elsewhere the input counts as asserted (the HRM does
    /// not say what an unrouted `SPI_RDY` reads; the model's assumption).
    fn rdy_deasserted(&self, ctx: &DeviceCtx<'_>) -> bool {
        if !self.rdy_obeyed(ctx) {
            return false;
        }
        // FCPL 0: active-low, so a high pin is deasserted
        self.rdy_level != (ctx.backing_u32(self.reg(CTL)) & CTL_FCPL != 0)
    }

    /// Whether this is a master with flow control on and its `SPI_RDY` input routed (PA6's
    /// FER set, `PORT_MUX` function 2): a master that obeys the slave's ready line.
    fn rdy_obeyed(&self, ctx: &DeviceCtx<'_>) -> bool {
        if !matches!(self.role, Role::Master { .. }) || !self.rdy_fer {
            return false;
        }
        let ctl = ctx.backing_u32(self.reg(CTL));
        if ctl & (CTL_FCEN | 2) != CTL_FCEN | 2 {
            return false;
        }
        let mux = ctx.backing_u32(crate::gpio::reg(crate::gpio::PORT_A, crate::gpio::MUX));
        (mux >> (2 * RDY_PIN_MASK.trailing_zeros())) & 3 == RDY_PIN_MUX
    }

    /// The GPIO told a new PA6 state. Deasserting stops the master between words (the word in
    /// flight completes); asserting resumes it (HRM p. 29-9).
    fn rdy_pin(&mut self, ctx: &mut DeviceCtx<'_>, p: crate::gpio::Pins) {
        if !matches!(self.role, Role::Master { .. }) || p.port != crate::gpio::PORT_A {
            return;
        }
        let was = self.rdy_deasserted(ctx);
        self.rdy_level = p.value & RDY_PIN_MASK != 0;
        self.rdy_fer = p.fer & RDY_PIN_MASK != 0;
        let now = self.rdy_deasserted(ctx);
        if was == now {
            return;
        }
        if now {
            ctx.log_fmt(format_args!("{} rdy stall", self.cfg.name));
            self.stall_burst(ctx);
        } else {
            ctx.log_fmt(format_args!("{} rdy resume", self.cfg.name));
            self.master_update(ctx);
        }
    }

    /// `SPI_RDY` deasserted during a scheduled burst: the word in flight completes and no new
    /// one starts, so the burst is cut to the words started by now (HRM p. 29-9: "the current
    /// transfer continues, and the next transfer will not start"). The rest stay in `txq` (or,
    /// receive-initiated, in what is left of `RWC`) for the burst that starts on resume.
    fn stall_burst(&mut self, ctx: &mut DeviceCtx<'_>) {
        let Some((n, h)) = self.burst else {
            return;
        };
        let now = ctx.now_ns();
        let t0 = h.due().saturating_sub(self.burst_ns(ctx, n));
        // words finished by now, plus the one in flight
        let mut k = 1;
        while k < n && t0 + self.burst_ns(ctx, k) <= now {
            k += 1;
        }
        if k == n {
            return;
        }
        ctx.cancel(h);
        let h = ctx.schedule_at(t0 + self.burst_ns(ctx, k), Token::Burst(k).encode());
        self.burst = Some((k, h));
    }

    /// The time `n` words take: [`clocks_per_word`] of this controller's `CTL` (word size and
    /// MIOM) at the `CLK` rate. Only the master's burst is timed: it drives the clock, so its
    /// `CTL` decides, whatever the slave's says (assumed, see [`clocks_per_word`]).
    fn burst_ns(&self, ctx: &DeviceCtx<'_>, n: u32) -> u64 {
        let clocks = clocks_per_word(ctx.backing_u32(self.reg(CTL)));
        let clk = u64::from(ctx.backing_u32(self.reg(CLK)) & 0xffff) + 1;
        (u128::from(n) * u128::from(clocks) * u128::from(clk) * 1_000_000_000
            / u128::from(self.cfg.sclk_hz.max(1))) as u64
    }

    fn irq(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.lat & self.imsk & !ERR_BITS != 0 {
            ctx.notify(
                self.sec,
                Request::RaiseIfNotPending(self.cfg.status_sid).encode(),
            );
        }
    }

    /// Pull staged words from the TX DMA into `txq`, up to `max` words in whole DMA elements: an
    /// element (MSIZE) wider than the room left is not taken, since the DMA finishes it only once
    /// its last peripheral word is in the FIFO (HRM p. 19-14, MSIZE / PSIZE peripheral transfers
    /// per memory transfer), unless nothing at all waits to go out (an element wider than the
    /// whole pipe) or it completes a part-word.
    ///
    /// The DMA packs its elements into peripheral words across descriptor boundaries (a
    /// descriptor chain does not pause the channel, and PSIZE is the same across this one: HRM
    /// p. 19-22), so a read stops only on a word boundary or at the program's end; only the
    /// program's last word can be partial (zero-filled). `// observed:` the OS's CPU-link
    /// stream request chains a 12-byte header (MSIZE 4) and a slice of its transmit ring from
    /// a half-word-aligned address (MSIZE 2); a staging read that ended mid-word used to send
    /// a zero-padded word there, shifting the payload and losing its tail.
    fn stage_tx(&mut self, ctx: &mut DeviceCtx<'_>, max: usize) {
        if !self.tx.running() || self.txq.len() >= max {
            return;
        }
        let bytes = usize::from(self.word_bytes(ctx));
        let want_bytes = (max - self.txq.len()) * bytes;
        let mut buf = Vec::new();
        while buf.len() < want_bytes || buf.len() % bytes != 0 {
            let elem = self.tx.msize().unwrap_or(bytes);
            let short = if buf.len() < want_bytes {
                want_bytes - buf.len()
            } else {
                bytes - buf.len() % bytes
            };
            let mut n = short / elem;
            if n == 0 {
                let part_word = buf.len() % bytes != 0;
                let nothing_waits = buf.is_empty() && self.tx_words() == 0;
                if !(part_word || nothing_waits) {
                    break;
                }
                n = 1;
            }
            let before = buf.len();
            let moved = self.tx.read(ctx, n, &mut buf);
            if moved.finished || buf.len() == before {
                break;
            }
        }
        for chunk in buf.chunks(bytes) {
            let mut w = 0u32;
            for (k, &b) in chunk.iter().enumerate() {
                w |= u32::from(b) << (8 * k);
            }
            self.txq.push_back(w);
        }
    }

    /// Deliver received words through the RX FIFO: the running RX DMA drains it, oldest first,
    /// and what it leaves stays for the next program or `RFIFO` reads. Past the FIFO's depth the
    /// newest word is dropped (overrun, HRM p. 29-61) unless a slave holds the master with RX
    /// flow control (`holds_rx`).
    fn receive(&mut self, ctx: &mut DeviceCtx<'_>, words: &[u32]) {
        let rxctl = ctx.backing_u32(self.reg(RXCTL));
        if rxctl & 1 == 0 {
            return;
        }
        let hold = self.holds_rx(ctx);
        let depth = self.depth(ctx);
        let dma_at_start = self.rx.running() && self.rx.wnr() == Some(true);
        let mut dropped = 0usize;
        for &w in words {
            self.rfifo.push_back(w);
            self.drain_rx(ctx);
            if !hold && self.rfifo.len() > depth {
                self.rfifo.pop_back();
                dropped += 1;
            }
        }
        if dropped > 0 {
            ctx.log_fmt(format_args!("{} rx overrun {dropped}", self.cfg.name));
        }
        if dma_at_start || self.dma_held > 0 {
            self.dma_held = self.rfifo.len();
        }
        if hold && self.rfifo.len() > depth {
            ctx.log_fmt(format_args!(
                "{} rx held {}",
                self.cfg.name,
                self.rfifo.len()
            ));
        }
        self.rwcr = self.rwcr.wrapping_add(words.len() as u32);
        if self.rwc != 0 && self.rwcr >= self.rwc {
            self.lat |= STAT_RF;
        }
    }

    /// A slave with RX flow control on (`CTL.FCEN`, `CTL.FCCH` = 0) deasserts RDY when its RX FIFO
    /// crosses the watermark and the master stalls (HRM p. 29-9), so no word is lost to overrun.
    /// The slave's watermark output is not modelled (the master stalls only on the ready pin's
    /// level): the words the master has already clocked wait here instead of in the master's TX
    /// FIFO.
    fn holds_rx(&self, ctx: &DeviceCtx<'_>) -> bool {
        let ctl = ctx.backing_u32(self.reg(CTL));
        matches!(self.role, Role::Slave) && ctl & CTL_FCEN != 0 && ctl & CTL_FCCH == 0
    }

    /// Move RX FIFO words into the running RX DMA (REN set, a WNR program), one word at a
    /// time. The word that finishes the program is taken whole: bytes of it past the
    /// program's end are lost (`// observed:` the OS's request payloads are padded to whole
    /// words and the slave's payload DMA counts the unpadded bytes; the pad must not reach
    /// the next header).
    fn drain_rx(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.rfifo.is_empty() || ctx.backing_u32(self.reg(RXCTL)) & 1 == 0 {
            return;
        }
        let bytes = usize::from(self.word_bytes(ctx));
        while self.rx.running() && self.rx.wnr() == Some(true) {
            let Some(w) = self.rfifo.pop_front() else {
                break;
            };
            self.dma_held = self.dma_held.saturating_sub(1);
            if self.rx.write(ctx, &w.to_le_bytes()[..bytes]).finished {
                break;
            }
        }
    }

    fn count_tx(&mut self, n: u32) {
        self.twcr = self.twcr.wrapping_add(n);
        if self.twc != 0 {
            if self.twcr >= self.twc {
                self.lat |= STAT_TF;
            }
        } else if n > 0 {
            self.lat |= STAT_TF;
        }
    }

    // ---- master ----

    fn master_update(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.burst.is_some() {
            return;
        }
        self.link.borrow_mut().set_master_waits(false);
        let ctl = ctx.backing_u32(self.reg(CTL));
        let txctl = ctx.backing_u32(self.reg(TXCTL));
        let rxctl = ctx.backing_u32(self.reg(RXCTL));
        if ctl & 3 != 3 {
            return;
        }
        // flow control: no new transfer while the slave holds SPI_RDY deasserted (p. 29-9)
        if self.rdy_deasserted(ctx) {
            let tx = txctl & 5 == 5 && (self.tx.running() || !self.txq.is_empty());
            let waits = tx || rxctl & 5 == 5;
            self.link.borrow_mut().set_master_waits(waits);
            return;
        }
        let immediate = !self.tx.running() && !self.rx.running();
        let mut n = 0usize;
        if txctl & 5 == 5 {
            let limit = if self.twc != 0 {
                (self.twc.saturating_sub(self.twcr)) as usize
            } else {
                BURST_WORDS
            };
            // with a word count the TX DMA keeps reading past it into the FIFOs (`// observed:`
            // ClockSync's second phase gives DMA4 a 12-byte header with TWC = 2 and waits for
            // the DMA-done ISR, which unmasks TF)
            let stage = if self.twc != 0 {
                limit.min(BURST_WORDS) + self.tx_read_ahead(ctx)
            } else {
                limit.min(BURST_WORDS)
            };
            self.stage_tx(ctx, stage);
            n = self.txq.len().min(limit).min(BURST_WORDS);
        }
        if n == 0 && rxctl & 5 == 5 {
            n = if self.rwc != 0 {
                (self.rwc.saturating_sub(self.rwcr)) as usize
            } else if self.rx.running() {
                BURST_WORDS
            } else {
                self.depth(ctx).saturating_sub(self.rfifo.len())
            };
            if self.rx.running() {
                n = n.min(BURST_WORDS);
            } else {
                // RTI: no new transfer initiates while the RX FIFO is full (HRM p. 29-12)
                n = n.min(self.depth(ctx).saturating_sub(self.rfifo.len()));
            }
        }
        if n == 0 {
            return;
        }
        // A slave driving SPI_RDY on the wire deasserts it once its FIFO meets the watermark, after
        // the word that meets it; the master starts no word past that (HRM p. 29-9). The slave
        // publishes how many words that is; the master clocks no more, and waits to be woken when
        // it has stopped at none
        if self.rdy_obeyed(ctx) {
            let cap = self.link.borrow().fc_cap();
            match cap {
                Some(0) => {
                    let me = (ctx.core(), ctx.device_id());
                    self.link.borrow_mut().set_fc_waiter(Some(me));
                    self.link.borrow_mut().set_master_waits(true);
                    return;
                }
                Some(c) => n = n.min(c as usize),
                None => {}
            }
        }
        let n = n as u32;
        if immediate {
            self.finish_burst(ctx, n);
            return;
        }
        let ns = self.burst_ns(ctx, n);
        let h = ctx.schedule(ns, Token::Burst(n).encode());
        self.burst = Some((n, h));
        self.link.borrow_mut().set_burst_pending(true);
    }

    fn finish_burst(&mut self, ctx: &mut DeviceCtx<'_>, n: u32) {
        self.burst = None;
        self.link.borrow_mut().set_burst_pending(false);
        let bytes = self.word_bytes(ctx);
        let txctl = ctx.backing_u32(self.reg(TXCTL));
        let (mut out, mut back) = (
            std::mem::take(&mut self.out),
            std::mem::take(&mut self.back),
        );
        let mut sent = 0u32;
        for _ in 0..n {
            match self.txq.pop_front() {
                Some(w) => {
                    out.push(w);
                    sent += 1;
                }
                None => out.push(0),
            }
        }
        if let Some(c) = &self.capture {
            let mut c = c.borrow_mut();
            for &w in &out {
                c.extend_from_slice(&w.to_le_bytes()[..usize::from(bytes)]);
            }
        }
        let taken = {
            let mut l = self.link.borrow_mut();
            l.push_m2s(&out, bytes);
            l.take_s2m_into(n as usize, &mut back)
        };
        self.receive(ctx, &back);
        out.clear();
        back.clear();
        (self.out, self.back) = (out, back);
        if txctl & 1 != 0 {
            self.count_tx(if self.twc != 0 { sent } else { n });
        }
        ctx.log_fmt(format_args!("{} burst {n}", self.cfg.name));
        if let Role::Master { peer } = self.role {
            ctx.schedule_for(
                peer.0,
                peer.1,
                0,
                Token::Clocked {
                    n,
                    taken: taken as u32,
                }
                .encode(),
            );
        }
        self.irq(ctx);
        self.master_update(ctx);
    }

    // ---- slave ----

    fn slave_update(&mut self, ctx: &mut DeviceCtx<'_>) {
        let ctl = ctx.backing_u32(self.reg(CTL));
        let txctl = ctx.backing_u32(self.reg(TXCTL));
        let en = ctl & 1 != 0;
        {
            let mut l = self.link.borrow_mut();
            l.set_slave_enabled(en);
            if en && l.boot_sink() {
                l.set_boot_sink(false);
            }
        }
        let ten = txctl & 1 != 0;
        if self.ten_was && !ten {
            self.link.borrow_mut().flush_s2m();
            self.txq.clear();
        }
        self.ten_was = ten;
        if !(en && ten) {
            return;
        }
        let queued = self.link.borrow().s2m_len();
        let pipe = self.tx_pipe(ctx);
        // the words the master may clock: what is left of `TWC`, or what the transmit pipe holds
        let want = if self.twc != 0 {
            self.twc.saturating_sub(self.twcr) as usize
        } else {
            pipe
        };
        let limit = want.saturating_sub(queued);
        // The DMA fills the transmit pipe (shift register and FIFO, HRM p. 29-34 step 4) as long
        // as there is room, and reads memory ahead into its own FIFO (`tx_read_ahead`). The
        // master's burst arrives here whole at its end, so the counted words are staged ahead
        // (the DMA keeps up with the clocks); past them the DMA reads only what the FIFOs hold,
        // so a program longer than that finishes once the master has clocked enough of it
        let ahead = self.tx_read_ahead(ctx);
        let cap = want.max(ahead).min(BURST_WORDS + ahead);
        self.stage_tx(ctx, cap.saturating_sub(queued));
        if limit == 0 {
            return;
        }
        let k = limit.min(self.txq.len());
        if k > 0 {
            self.link.borrow_mut().supply_s2m(self.txq.drain(..k));
        }
    }

    /// TC (Table 29-14, p. 29-30; `STAT` bit 6, Table 29-31): in slave mode, data loaded into
    /// the transmit shift register too close to the first transmitting edge of a transfer
    /// already started. The model has no bit timing: a core write to `TFIFO` with the transmit
    /// channel on, the TX FIFO empty and the master's burst on the timeline (its words being
    /// shifted) is that load. The word is still sent whole (assumed; the HRM says it is
    /// corrupt).
    fn check_collision(&mut self, ctx: &mut DeviceCtx<'_>) {
        if !matches!(self.role, Role::Slave) || !self.txq.is_empty() {
            return;
        }
        let ctl = ctx.backing_u32(self.reg(CTL));
        let txctl = ctx.backing_u32(self.reg(TXCTL));
        let shifting = {
            let l = self.link.borrow();
            l.burst_pending() && l.s2m_len() == 0
        };
        if ctl & 1 != 0 && txctl & 1 != 0 && shifting {
            self.lat |= STAT_TC;
            ctx.log_fmt(format_args!("{} tx collision", self.cfg.name));
        }
    }

    fn slave_clocked(&mut self, ctx: &mut DeviceCtx<'_>, n: u32, taken: u32) {
        let mut words = std::mem::take(&mut self.back);
        self.link.borrow_mut().take_m2s_into(n as usize, &mut words);
        let ctl = ctx.backing_u32(self.reg(CTL));
        if ctl & 1 != 0 {
            self.receive(ctx, &words);
            self.count_tx(taken);
            if taken > 0 || n > 0 {
                ctx.log_fmt(format_args!("{} clocked {n}", self.cfg.name));
            }
            // TUR (Table 29-14, p. 29-30): a transfer started with the TX FIFO empty; only
            // while the transmit channel is enabled ("if a channel is disabled, all errors
            // related to it are ignored")
            let txctl = ctx.backing_u32(self.reg(TXCTL));
            if txctl & 1 != 0 && taken < n {
                self.lat |= STAT_TUR;
                ctx.log_fmt(format_args!("{} tx underrun {}", self.cfg.name, n - taken));
            }
        }
        words.clear();
        self.back = words;
        let was_enabled = self.link.borrow().slave_enabled();
        self.slave_update(ctx);
        self.publish_fc(ctx, was_enabled);
        self.irq(ctx);
    }

    fn update(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.drain_rx(ctx);
        match self.role {
            Role::Master { .. } => self.master_update(ctx),
            Role::Slave => {
                let was_enabled = self.link.borrow().slave_enabled();
                self.slave_update(ctx);
                self.publish_fc(ctx, was_enabled);
            }
        }
    }

    /// The remaining transmit word count as `SPI_TWC` reads it: it decrements once per word
    /// clocked out (HRM Table 29-13, TF "SPI_TWC decrements to zero"; Table 29-33). Zero when
    /// no count was loaded.
    fn twc_remaining(&self) -> u32 {
        self.twc.saturating_sub(self.twcr)
    }
}

impl Device for Spi {
    fn name(&self) -> &str {
        &self.cfg.name
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(self.cfg.base, 0x100)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        match addr - self.cfg.base {
            STAT => MmrRead::Value(u64::from(self.stat(ctx))),
            // HRM Tables 29-20, 29-22, 29-23: the clear and set ports' fields are R/W1C and
            // R/W1S, the bits of `ILAT` and `IMSK`, so they read those registers (a unit reads
            // them as `IMSK` and `ILAT` read, measured.md); a write is still stored, unread
            ILAT | ILAT_CLR => MmrRead::Value(u64::from(self.lat)),
            IMSK | IMSK_SET | IMSK_CLR => MmrRead::Value(u64::from(self.imsk)),
            TWCR => MmrRead::Value(u64::from(self.twcr)),
            TWC => MmrRead::Value(u64::from(self.twc_remaining())),
            RWCR => MmrRead::Value(u64::from(self.rwcr)),
            RFIFO => {
                if let Some(w) = self.rfifo.pop_front() {
                    self.dma_held = self.dma_held.saturating_sub(1);
                    self.last_rx = w;
                }
                self.update(ctx);
                MmrRead::Value(u64::from(self.last_rx))
            }
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let v = value as u32;
        match addr - self.cfg.base {
            CTL | RXCTL | TXCTL | CLK => {
                let was_en = ctx.backing_u32(self.reg(CTL)) & 1 != 0;
                store_backing(ctx, addr, width, value);
                // HRM p. 29-61 / 29-75: the RX and TX FIFOs are cleared when the SPI is
                // disabled after being enabled
                if was_en && ctx.backing_u32(self.reg(CTL)) & 1 == 0 {
                    self.rfifo.clear();
                    self.dma_held = 0;
                    self.txq.clear();
                }
                self.update(ctx);
            }
            SLVSEL => {
                let sel = v & 0x800 == 0 && v & 0x8 != 0;
                if sel && !self.selected {
                    self.n_sel = 0;
                    ctx.log_fmt(format_args!("{} select", self.cfg.name));
                }
                if !sel && self.selected {
                    ctx.log_fmt(format_args!("{} deselect {}", self.cfg.name, self.n_sel));
                }
                self.selected = sel;
            }
            TWC => {
                self.twc = v;
                self.twcr = 0;
                self.update(ctx);
            }
            RWC => {
                self.rwc = v;
                self.rwcr = 0;
                self.update(ctx);
            }
            TFIFO => {
                self.check_collision(ctx);
                if self.tx_words() < self.tx_pipe(ctx) {
                    self.txq.push_back(v);
                    if self.selected {
                        self.n_sel += 1;
                    }
                }
                self.update(ctx);
            }
            IMSK_SET => {
                self.imsk |= v;
                self.irq(ctx);
            }
            IMSK_CLR => {
                self.imsk &= !v;
                self.irq(ctx);
            }
            STAT | ILAT_CLR => {
                self.lat &= !v;
                self.irq(ctx);
            }
            _ => {}
        }
        MmrWrite::Backing
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        match Token::decode(token) {
            Some(Token::Burst(n)) => self.finish_burst(ctx, n),
            Some(Token::Clocked { n, taken }) => self.slave_clocked(ctx, n, taken),
            Some(Token::Wake) => self.master_update(ctx),
            None => {}
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if let Some(p) = crate::gpio::decode_pin_token(token) {
            self.rdy_pin(ctx, p);
            return;
        }
        if from == self.sec && token == u64::from(self.cfg.status_sid) {
            self.irq(ctx);
            return;
        }
        if self.tx.notify(ctx, token) || self.rx.notify(ctx, token) {
            self.update(ctx);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"SPIC")?;
        self.tx.snapshot(w)?;
        self.rx.snapshot(w)?;
        for q in [&self.txq, &self.rfifo] {
            w.put_u32(q.len() as u32)?;
            for &x in q {
                w.put_u32(x)?;
            }
        }
        for v in [
            self.last_rx,
            self.lat,
            self.imsk,
            self.twc,
            self.rwc,
            self.twcr,
            self.rwcr,
        ] {
            w.put_u32(v)?;
        }
        w.put_u8(u8::from(self.selected))?;
        w.put_u64(self.n_sel)?;
        w.put_u8(u8::from(self.burst.is_some()))?;
        if let Some((n, h)) = &self.burst {
            w.put_u32(*n)?;
            h.write_to(w)?;
        }
        w.put_u8(u8::from(self.ten_was))?;
        if self.cfg.snapshot_link {
            self.link.borrow().snapshot(w)?;
            // The slave's flow-control state, only when not at rest, so a snapshot of a run without
            // flow control, or resting between transfers, is unchanged
            let l = self.link.borrow();
            if !l.fc_at_rest() || self.dma_held != 0 {
                l.snapshot_fc(w)?;
                w.put_u32(self.dma_held as u32)?;
            }
        }
        // PA6 while routed to the peripheral; absent otherwise, so a snapshot of a run that never
        // routes it is unchanged
        if self.rdy_fer {
            w.put_u8(1 | u8::from(self.rdy_level) << 1)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"SPIC", "spi")?;
        self.tx.restore(r)?;
        self.rx.restore(r)?;
        for q in [&mut self.txq, &mut self.rfifo] {
            let n = r.get_u32()?;
            q.clear();
            for _ in 0..n {
                q.push_back(r.get_u32()?);
            }
        }
        self.last_rx = r.get_u32()?;
        self.lat = r.get_u32()?;
        self.imsk = r.get_u32()?;
        self.twc = r.get_u32()?;
        self.rwc = r.get_u32()?;
        self.twcr = r.get_u32()?;
        self.rwcr = r.get_u32()?;
        self.selected = r.get_u8()? != 0;
        self.n_sel = r.get_u64()?;
        self.burst = if r.get_u8()? != 0 {
            let n = r.get_u32()?;
            Some((n, EventHandle::read_from(r)?))
        } else {
            None
        };
        self.ten_was = r.get_u8()? != 0;
        if self.cfg.snapshot_link {
            self.link.borrow_mut().restore(r)?;
        }
        let mut rest = Vec::new();
        r.read_to_end(&mut rest)?;
        if self.cfg.snapshot_link {
            let mut l = self.link.borrow_mut();
            if rest.is_empty() {
                l.set_slave_fc(None);
                l.set_rdy_wired(false);
                l.set_fc_waiter(None);
                self.dma_held = 0;
            } else {
                let mut r = rest.as_slice();
                l.restore_fc(&mut r)?;
                self.dma_held = r.get_u32()? as usize;
                rest.clear();
            }
        }
        let rdy = rest.first().copied().unwrap_or(0);
        self.rdy_fer = rdy & 1 != 0;
        self.rdy_level = rdy & 2 != 0;
        if let Role::Master { .. } = self.role {
            self.link
                .borrow_mut()
                .set_burst_pending(self.burst.is_some());
            self.link.borrow_mut().set_master_waits(true);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::SpiLink;
    use crate::testutil::*;

    /// The slave alone on a bus; the test plays the master, taking the slave's words off the
    /// link and telling the slave how many it clocked, as the master's burst does.
    fn slave() -> (bus::SystemBus, SpiLinkHandle, DeviceId) {
        let (b, link, id, _log) = slave_logged();
        (b, link, id)
    }

    /// [`slave`] with its log; the recorder (the SEC and DMA stand-in) logs `notified <token>`.
    fn slave_logged() -> (bus::SystemBus, SpiLinkHandle, DeviceId, Log) {
        let (mut b, log) = bus();
        let rec = add(&mut b, Recorder);
        let link = SpiLink::new();
        let id = add(
            &mut b,
            Spi::new(SpiConfig::spi2_slave(), Role::Slave, link.clone(), rec, rec),
        );
        link.borrow_mut().set_boot_sink(false);
        (b, link, id, log)
    }

    fn clock(b: &mut bus::SystemBus, link: &SpiLinkHandle, id: DeviceId, n: usize) -> Vec<u32> {
        let (words, taken) = link.borrow_mut().take_s2m(n);
        let token = Token::Clocked {
            n: n as u32,
            taken: taken as u32,
        };
        b.fire(id, token.encode());
        words
    }

    /// The clocks a word takes (HRM Table 29-17, p. 29-39): SIZE's 8, 16 or 32 bits in single
    /// I/O, half in dual I/O (MIOM 1), a quarter in quad I/O (MIOM 2); MIOM 3 (reserved) as
    /// single (assumed). The firmware's values: the factory master's `0x00242592`, the slaves'
    /// `0x00222510` and `0x00206510`, all quad with 32-bit words.
    /// The FIFOs hold 8 bytes: 8 words of 8 bits, 4 of 16, 2 of 32 (HRM p. 29-61, p. 29-75). A
    /// slave also loads its shift register ahead of the next transfer (p. 29-34 step 4c), so its
    /// `TFIFO` writes stop (TFF) one word past the FIFO. TFS reads the FIFO in quarters (Table
    /// 29-31: 0 full to 4 empty).
    #[test]
    fn fifo_depth_follows_word_size() {
        for (ctl, depth) in [(0x0001u32, 8usize), (0x0201, 4), (0x0401, 2)] {
            assert_eq!(fifo_words(ctl), depth);
            let (mut b, link, id) = slave();
            w32(&mut b, SPI2_BASE + CTL, ctl & !1);
            w32(&mut b, SPI2_BASE + CTL, ctl);
            w32(&mut b, SPI2_BASE + TXCTL, 1);
            let tfs = |b: &mut bus::SystemBus| (r32(b, SPI2_BASE + STAT) >> 16) & 7;
            assert_eq!(tfs(&mut b), 4, "empty");
            let mut out = 0;
            while r32(&mut b, SPI2_BASE + STAT) & STAT_TFF == 0 {
                w32(&mut b, SPI2_BASE + TFIFO, out as u32);
                out += 1;
                assert!(out <= 9);
            }
            assert_eq!(out, depth + 1, "CTL {ctl:#x}");
            assert_eq!(tfs(&mut b), 0, "full");
            // the master clocks half as many: the shift register reloads, half the FIFO waits
            let got = clock(&mut b, &link, id, depth / 2);
            assert_eq!(got.len(), depth / 2);
            assert_eq!(tfs(&mut b), 2, "50 % empty, CTL {ctl:#x}");
            assert_eq!(r32(&mut b, SPI2_BASE + STAT) & STAT_TFF, 0);
        }
    }

    #[test]
    fn clocks_per_word_follows_size_and_miom() {
        for (size, bits) in [(0u32, 8u64), (1, 16), (2, 32)] {
            let ctl = size << 9;
            assert_eq!(clocks_per_word(ctl), bits);
            assert_eq!(clocks_per_word(ctl | 1 << CTL_MIOM_SHIFT), bits / 2);
            assert_eq!(clocks_per_word(ctl | 2 << CTL_MIOM_SHIFT), bits / 4);
            assert_eq!(clocks_per_word(ctl | 3 << CTL_MIOM_SHIFT), bits);
            // the other bits (EN, MSTR, FCEN, FMODE, SOSI) do not change it
            assert_eq!(
                clocks_per_word(ctl | 2 << CTL_MIOM_SHIFT | 0x0045_e003),
                bits / 4
            );
        }
        for ctl in [0x0024_2592, 0x0022_2510, 0x0020_6510] {
            assert_eq!(clocks_per_word(ctl), 8, "{ctl:#x}");
        }
        assert_eq!(clocks_per_word(0x2592), 32, "the OS before the link check");
        assert_eq!(clocks_per_word(0x12), 8, "the boot stream's bytes");
    }

    /// waffle-boot's dual/quad I/O slave send, described (not its code): the controller in
    /// quad I/O with 32-bit words and only the transmit channel on; the reply written to
    /// `TFIFO` while TFF is clear; then `STAT` polled, a word written whenever TFF is clear,
    /// and the send ends once every word is written, TFS reads empty and SPIF is set. With no
    /// receive side nothing else says the last word has gone. SPIF reads 1 at reset (HRM
    /// Figure 29-35, `STAT` = `0x00440001`), 0 while words wait in the TX FIFO or the master's
    /// burst is in flight, and 1 again once the master has clocked the last of them.
    #[test]
    fn quad_io_slave_send_ends_on_spif() {
        let (mut b, link, id) = slave();
        let stat = |b: &mut bus::SystemBus| r32(b, SPI2_BASE + STAT);
        assert_eq!(stat(&mut b), 0x0044_0001, "HRM reset value");
        let done =
            |s: u32, out: usize, n: usize| out == n && (s >> 16) & 7 == 4 && s & STAT_SPIF != 0;
        // quad I/O (MIOM 2), 32-bit words, enabled; transmit only
        w32(&mut b, SPI2_BASE + CTL, 0x20_0400);
        w32(&mut b, SPI2_BASE + CTL, 0x20_0401);
        w32(&mut b, SPI2_BASE + TXCTL, 1);
        assert_eq!(
            stat(&mut b) & STAT_SPIF,
            STAT_SPIF,
            "idle before the first word"
        );
        let reply: Vec<u32> = (0..12).map(|k| 0xa000 + k).collect();
        let mut out = 0;
        while out < reply.len() && stat(&mut b) & STAT_TFF == 0 {
            w32(&mut b, SPI2_BASE + TFIFO, reply[out]);
            out += 1;
        }
        // 32-bit words: a 2-word TX FIFO and the shift register the slave loads ahead (HRM
        // p. 29-75, p. 29-34 step 4c)
        assert_eq!(out, 3);
        assert_eq!(fifo_words(0x20_0401), 2);
        let s = stat(&mut b);
        assert_eq!(s & STAT_SPIF, 0, "words wait to go out");
        assert_eq!((s >> 16) & 7, 0, "TFS: TFIFO full");
        assert!(!done(s, out, reply.len()));
        // the master clocks two: one still waits, in the shift register; TFS reads empty
        let mut got = clock(&mut b, &link, id, 2);
        let s = stat(&mut b);
        assert_eq!(s & (STAT_SPIF | STAT_TFF), 0);
        assert_eq!((s >> 16) & 7, 4, "TFS: TFIFO empty");
        // the slave writes while TFF is clear, the master clocks, until every word is written
        while out < reply.len() {
            while out < reply.len() && stat(&mut b) & STAT_TFF == 0 {
                w32(&mut b, SPI2_BASE + TFIFO, reply[out]);
                out += 1;
            }
            let s = stat(&mut b);
            assert!(!done(s, out, reply.len()), "all written, not all gone");
            if out < reply.len() {
                got.extend(clock(&mut b, &link, id, 2));
            }
        }
        got.extend(clock(&mut b, &link, id, 1));
        assert_eq!(got.len(), reply.len() - 1);
        assert_eq!(stat(&mut b) & STAT_SPIF, 0, "one word left");
        // the master's last burst in flight: the shifter is busy
        link.borrow_mut().set_burst_pending(true);
        assert_eq!(stat(&mut b) & STAT_SPIF, 0);
        link.borrow_mut().set_burst_pending(false);
        got.extend(clock(&mut b, &link, id, 1));
        let s = stat(&mut b);
        assert!(done(s, out, reply.len()), "STAT {s:#x}");
        assert_eq!(
            s,
            0x0044_0001 | STAT_TF,
            "idle, TF from the unlimited count"
        );
        assert_eq!(got, reply);
        // a receive-only slave reads SPIF clear only while the master's burst is in flight
        w32(&mut b, SPI2_BASE + TXCTL, 0);
        w32(&mut b, SPI2_BASE + RXCTL, 1);
        link.borrow_mut().set_burst_pending(true);
        assert_eq!(stat(&mut b) & STAT_SPIF, 0);
        link.borrow_mut().set_burst_pending(false);
        assert_eq!(stat(&mut b) & STAT_SPIF, STAT_SPIF);
        // R/NW: writing the bit does not clear it
        w32(&mut b, SPI2_BASE + STAT, 0xffff_ffff);
        assert_eq!(stat(&mut b) & STAT_SPIF, STAT_SPIF);
    }

    /// The slave's `SPI_RDY` output as the link carries it: (pin high, deasserted, budget).
    fn fc(link: &SpiLinkHandle) -> Option<(bool, bool, Option<u32>)> {
        link.borrow()
            .slave_fc()
            .map(|f| (f.high, f.deasserted, f.budget))
    }

    /// Flow control on the transmit FIFO, as waffle-boot's slave sets it for a reply (described,
    /// not its code): `CTL` `0x6510` and then with EN (FCEN, FCCH = 1, FCWM = 0, FCPL = 0, 32-bit
    /// words), the reply's words written to `TFIFO`. HRM p. 29-9: the output is deasserted as the
    /// TX FIFO nears empty, at the FCWM level (Table 29-17: 0 = TX FIFO empty). Active low (FCPL
    /// 0): deasserted is high. The budget is the words the master may clock before the FIFO is
    /// empty.
    #[test]
    fn slave_ready_follows_the_tx_fifo() {
        let (mut b, link, id) = slave();
        assert_eq!(fc(&link), None, "not enabled");
        w32(&mut b, SPI2_BASE + CTL, 0x6510);
        assert_eq!(fc(&link), None, "EN clear: no output");
        w32(&mut b, SPI2_BASE + CTL, 0x6511);
        assert_eq!(
            fc(&link),
            Some((true, true, Some(0))),
            "empty: deasserted, high"
        );
        w32(&mut b, SPI2_BASE + TWC, 3);
        w32(&mut b, SPI2_BASE + TXCTL, 9); // TEN, TWCEN
        w32(&mut b, SPI2_BASE + TFIFO, 0xa1);
        assert_eq!(
            fc(&link),
            Some((false, false, Some(1))),
            "a word: asserted, low"
        );
        w32(&mut b, SPI2_BASE + TFIFO, 0xa2);
        assert_eq!(fc(&link), Some((false, false, Some(2))));
        assert_eq!(clock(&mut b, &link, id, 2), [0xa1, 0xa2]);
        assert_eq!(fc(&link), Some((true, true, Some(0))), "clocked empty");
        // FCPL 1: active high, so deasserted is low
        w32(&mut b, SPI2_BASE + CTL, 0xe511);
        assert_eq!(fc(&link), Some((false, true, Some(0))));
        // the same after the link, in quad I/O (0x00206510 with EN)
        w32(&mut b, SPI2_BASE + CTL, 0x20_6510);
        w32(&mut b, SPI2_BASE + CTL, 0x20_6511);
        assert_eq!(fc(&link), Some((true, true, Some(0))), "disable emptied it");
        w32(&mut b, SPI2_BASE + TWC, 1);
        w32(&mut b, SPI2_BASE + TXCTL, 9);
        w32(&mut b, SPI2_BASE + TFIFO, 0xa3);
        assert_eq!(fc(&link), Some((false, false, Some(1))));
        // FCWM 2 (TX FIFO 50 % or more empty): with 32-bit words the FIFO is 2 words (HRM
        // p. 29-75), so one word left is already the watermark
        w32(&mut b, SPI2_BASE + CTL, 0x2_6511);
        assert_eq!(fc(&link), Some((true, true, Some(0))));
        // FCEN clear, or a master: no output
        w32(&mut b, SPI2_BASE + CTL, 0x4511);
        assert_eq!(fc(&link), None);
        w32(&mut b, SPI2_BASE + CTL, 0x6513);
        assert_eq!(fc(&link), None);
    }

    /// Flow control on the receive FIFO with the half-full watermark, as waffle-boot's slave sets
    /// it for a request (`CTL` `0x00022510`, then with EN; FCCH = 0, FCWM = 2), receiving by
    /// `RFIFO` reads. HRM p. 29-9: deasserted as the RX FIFO nears full, at FCWM (Table 29-17: 2 =
    /// 50 % or more full); with 32-bit words the FIFO holds 2 words, so one word waiting deasserts
    /// it, and the read that empties it asserts it again. FCWM 0 waits for the FIFO full; with
    /// 8-bit words the FIFO holds 8.
    #[test]
    fn slave_ready_follows_the_rx_fifo() {
        let (mut b, link, id) = slave();
        w32(&mut b, SPI2_BASE + CTL, 0x2_2510);
        w32(&mut b, SPI2_BASE + CTL, 0x2_2511);
        assert_eq!(
            fc(&link),
            Some((false, false, None)),
            "REN clear: nothing enters"
        );
        w32(&mut b, SPI2_BASE + RXCTL, 1);
        assert_eq!(fc(&link), Some((false, false, Some(1))));
        link.borrow_mut().push_m2s(&[0xb1], 4);
        clock(&mut b, &link, id, 1);
        assert_eq!(
            fc(&link),
            Some((true, true, Some(0))),
            "half full: deasserted"
        );
        assert_eq!(r32(&mut b, SPI2_BASE + RFIFO), 0xb1);
        assert_eq!(fc(&link), Some((false, false, Some(1))), "read: asserted");
        // FCWM 0: deasserted only when full (2 words)
        w32(&mut b, SPI2_BASE + CTL, 0x2511);
        assert_eq!(fc(&link), Some((false, false, Some(2))));
        link.borrow_mut().push_m2s(&[0xb2], 4);
        clock(&mut b, &link, id, 1);
        assert_eq!(fc(&link), Some((false, false, Some(1))));
        link.borrow_mut().push_m2s(&[0xb3], 4);
        clock(&mut b, &link, id, 1);
        assert_eq!(fc(&link), Some((true, true, Some(0))), "full");
        // 8-bit words: an 8-word FIFO, half full at 4
        w32(&mut b, SPI2_BASE + CTL, 0x2_2110);
        w32(&mut b, SPI2_BASE + CTL, 0x2_2111);
        assert_eq!(
            fc(&link),
            Some((false, false, Some(4))),
            "disable emptied it"
        );
        // the same after the link, in quad I/O (0x00222510 with EN)
        w32(&mut b, SPI2_BASE + CTL, 0x22_2510);
        w32(&mut b, SPI2_BASE + CTL, 0x22_2511);
        assert_eq!(fc(&link), Some((false, false, Some(1))));
    }

    /// The transmit word counter on a slave, as waffle-boot's slave send loads it (`TWC` = the
    /// reply's words, `TXCTL` TEN and TWCEN): `TWC` reads one less per word the master clocks out
    /// (HRM Table 29-13, TF "SPI_TWC decrements to zero"), and `STAT.TF` sets when the last counted
    /// word has been clocked out (the master's burst has ended), not when it is written. TF is
    /// write-one-to-clear (Table 29-31).
    #[test]
    fn slave_twc_counts_down_to_tf() {
        let (mut b, link, id) = slave();
        w32(&mut b, SPI2_BASE + CTL, 0x6511);
        w32(&mut b, SPI2_BASE + TWC, 3);
        w32(&mut b, SPI2_BASE + TXCTL, 9);
        for x in [0xc1, 0xc2, 0xc3] {
            w32(&mut b, SPI2_BASE + TFIFO, x);
        }
        let tf = |b: &mut bus::SystemBus| r32(b, SPI2_BASE + STAT) & STAT_TF;
        assert_eq!(r32(&mut b, SPI2_BASE + TWC), 3);
        assert_eq!(tf(&mut b), 0, "all written, none clocked");
        clock(&mut b, &link, id, 1);
        assert_eq!(r32(&mut b, SPI2_BASE + TWC), 2);
        clock(&mut b, &link, id, 1);
        assert_eq!((r32(&mut b, SPI2_BASE + TWC), tf(&mut b)), (1, 0));
        // the master's burst with the last word in flight: not finished yet
        link.borrow_mut().set_burst_pending(true);
        assert_eq!(tf(&mut b), 0);
        link.borrow_mut().set_burst_pending(false);
        clock(&mut b, &link, id, 1);
        assert_eq!((r32(&mut b, SPI2_BASE + TWC), tf(&mut b)), (0, STAT_TF));
        w32(&mut b, SPI2_BASE + STAT, STAT_TF);
        assert_eq!(tf(&mut b), 0, "W1C");
    }

    /// TUR, a transfer started with the TX FIFO empty (HRM Table 29-14: "a new transfer starts but
    /// SPI_TFIFO is empty"), and TC, a word loaded while the master's word is already being shifted
    /// (Table 29-14: in slave mode, loading too near the first transmitting edge); `STAT` bits 5
    /// and 6, both write-one-to-clear (Table 29-31). Neither is latched with the transmit channel
    /// off ("if a channel is disabled, all errors related to it are ignored"). They are error
    /// interrupts (the error source is not modelled), so an unmasked one does not raise the status
    /// source.
    #[test]
    fn tur_and_tc_latch_and_clear_by_writing_one() {
        let (mut b, link, id, log) = slave_logged();
        let stat = |b: &mut bus::SystemBus| r32(b, SPI2_BASE + STAT) & (STAT_TUR | STAT_TC);
        w32(&mut b, SPI2_BASE + CTL, 0x0511); // no flow control
        w32(&mut b, SPI2_BASE + IMSK_SET, STAT_TUR | STAT_TC);
        // TEN clear: the master's clocks find no channel to underrun
        clock(&mut b, &link, id, 2);
        assert_eq!(stat(&mut b), 0);
        w32(&mut b, SPI2_BASE + TXCTL, 1);
        w32(&mut b, SPI2_BASE + TFIFO, 0xd1);
        assert_eq!(clock(&mut b, &link, id, 3), [0xd1, 0, 0]);
        assert_eq!(stat(&mut b), STAT_TUR, "two words had no data");
        // a word written while the master's burst is shifting, the TX FIFO empty
        link.borrow_mut().set_burst_pending(true);
        w32(&mut b, SPI2_BASE + TFIFO, 0xd2);
        assert_eq!(stat(&mut b), STAT_TUR | STAT_TC);
        // a second word behind it is no collision
        w32(&mut b, SPI2_BASE + TFIFO, 0xd3);
        link.borrow_mut().set_burst_pending(false);
        assert_eq!(clock(&mut b, &link, id, 2), [0xd2, 0xd3]);
        let lines = model_lines(&log);
        assert!(
            !lines.iter().any(|l| l.starts_with("notified")),
            "no status interrupt: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("tx "))
                .collect::<Vec<_>>(),
            ["spi2 tx underrun 2", "spi2 tx collision"]
        );
        // write-one-to-clear, each on its own
        w32(&mut b, SPI2_BASE + STAT, STAT_TC);
        assert_eq!(stat(&mut b), STAT_TUR);
        // HRM Tables 29-20, 29-22, 29-23: the clear and set ports read the registers they
        // change, not what was written to them
        let ilat = r32(&mut b, SPI2_BASE + ILAT);
        assert_eq!(ilat & STAT_TUR, STAT_TUR);
        assert_eq!(r32(&mut b, SPI2_BASE + ILAT_CLR), ilat);
        for port in [IMSK, IMSK_SET, IMSK_CLR] {
            assert_eq!(r32(&mut b, SPI2_BASE + port), STAT_TUR | STAT_TC);
        }
        w32(&mut b, SPI2_BASE + ILAT_CLR, STAT_TUR);
        assert_eq!(stat(&mut b), 0);
        assert_eq!(r32(&mut b, SPI2_BASE + ILAT_CLR) & STAT_TUR, 0);
        w32(&mut b, SPI2_BASE + IMSK_CLR, STAT_TC);
        assert_eq!(r32(&mut b, SPI2_BASE + IMSK_CLR), STAT_TUR);
        // TF (latched after every transfer with no count) still raises the status source
        w32(&mut b, SPI2_BASE + IMSK_SET, STAT_TF);
        assert!(model_lines(&log).iter().any(|l| l.starts_with("notified")));
    }

    /// The master's flow-control fields (HRM Table 29-17, p. 29-9; `STAT.FCS`, Table 29-31),
    /// as waffle-boot's bridge master sets them (described, not its code): PA6 to function 2
    /// (`SPI0_RDY`) with its FER set, `CTL` with FCEN and FCPL clear (active-low ready), words
    /// written to `TFIFO` one at a time. A word starts only while RDY is asserted; FCS reads
    /// the stall. Each field the stall depends on is varied in turn.
    #[test]
    fn fcen_fields_gate_the_master_stall() {
        use crate::gpio::{self, Gpio, PORT_A};
        let (mut b, log) = bus();
        let rec = add(&mut b, Recorder);
        let mut g = Gpio::new([RDY_PIN_MASK, 0, 0]); // PA6 high: the slave not ready
        let pa6 = g.add_label("bridge pa6");
        g.add_pin_listener(PORT_A, RDY_PIN_MASK, DeviceId(2));
        let gp = add(&mut b, g);
        let link = SpiLink::new();
        link.borrow_mut().set_boot_sink(false); // the slave's firmware owns its end
        let master = Role::Master {
            peer: (bus::CoreId(0), rec),
        };
        let id = add(
            &mut b,
            Spi::new(SpiConfig::spi0(), master, link.clone(), rec, rec),
        );
        assert_eq!(id, DeviceId(2));
        let base = SPI0_BASE;
        let stat = |b: &mut bus::SystemBus| r32(b, base + STAT);
        let sent = |b: &mut bus::SystemBus| r32(b, base + TWCR);
        let pin = |b: &mut bus::SystemBus, high: bool| {
            b.fire(gp, Gpio::input_token(PORT_A, RDY_PIN_MASK, high, pa6));
        };
        let mux = gpio::reg(PORT_A, gpio::MUX);
        // 32-bit words, FCEN, master, enabled; transmit with TTI, no word count
        w32(&mut b, base + CTL, 0x2403);
        w32(&mut b, base + TXCTL, 5);
        // 1. PA6 still a GPIO: SPI_RDY is not routed, so nothing stalls
        assert_eq!(stat(&mut b) & STAT_FCS, 0, "PA6 not routed");
        w32(&mut b, base + TFIFO, 0x11);
        assert_eq!(sent(&mut b), 1);
        // 2. PA6 handed to function 1 (SPI0_SEL2): still not SPI_RDY
        w32(&mut b, mux, 1 << 12);
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_SET), RDY_PIN_MASK);
        assert_eq!(stat(&mut b) & STAT_FCS, 0, "PA6 is SPI0_SEL2");
        w32(&mut b, base + TFIFO, 0x22);
        assert_eq!(sent(&mut b), 2);
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_CLR), RDY_PIN_MASK);
        // 3. PA6 as SPI0_RDY, high: active-low ready is deasserted
        w32(&mut b, mux, RDY_PIN_MUX << 12);
        w32(&mut b, gpio::reg(PORT_A, gpio::FER_SET), RDY_PIN_MASK);
        assert_eq!(stat(&mut b) & STAT_FCS, STAT_FCS, "stalled");
        w32(&mut b, base + TFIFO, 0x33);
        w32(&mut b, base + TFIFO, 0x44);
        assert_eq!(sent(&mut b), 2, "no word starts");
        assert_eq!(stat(&mut b) & (STAT_SPIF | 0x7_0000), 0, "two words wait");
        // FCS is R/NW
        w32(&mut b, base + STAT, 0xffff_ffff);
        assert_eq!(stat(&mut b) & STAT_FCS, STAT_FCS);
        // 4. the slave asserts (PA6 low): the waiting words go, in order
        pin(&mut b, false);
        assert_eq!(stat(&mut b) & STAT_FCS, 0);
        assert_eq!(sent(&mut b), 4);
        assert_eq!(link.borrow_mut().take_m2s(8), [0x11, 0x22, 0x33, 0x44]);
        // 5. FCPL set: ready is active-high, so the low pin now stalls
        w32(&mut b, base + CTL, 0xa403);
        assert_eq!(stat(&mut b) & STAT_FCS, STAT_FCS, "FCPL inverts");
        w32(&mut b, base + TFIFO, 0x55);
        assert_eq!(sent(&mut b), 4);
        pin(&mut b, true);
        assert_eq!(sent(&mut b), 5, "high is ready with FCPL");
        // 6. FCEN clear: no flow control, whatever the pin says
        w32(&mut b, base + CTL, 0x0403);
        pin(&mut b, false);
        assert_eq!(stat(&mut b) & STAT_FCS, 0, "FCEN off");
        w32(&mut b, base + TFIFO, 0x66);
        assert_eq!(sent(&mut b), 6);
        // 7. FCS is valid only in master mode (MSTR, Table 29-31)
        w32(&mut b, base + CTL, 0x2401);
        pin(&mut b, true);
        assert_eq!(stat(&mut b) & STAT_FCS, 0, "not a master");
        assert_eq!(link.borrow_mut().take_m2s(8), [0x55, 0x66], "nothing lost");
        let lines = model_lines(&log);
        let rdy: Vec<&str> = lines
            .iter()
            .filter(|l| l.contains(" rdy "))
            .map(String::as_str)
            .collect();
        assert_eq!(
            rdy,
            ["spi0 rdy stall", "spi0 rdy resume", "spi0 rdy resume",]
        );
    }
}
