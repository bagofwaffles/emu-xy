//! The DMA channels 0–21: register mode, autobuffer and descriptor array/list modes, with the
//! completion and status semantics the bootloader's drivers poll.
//!
//! HRM: "Direct Memory Access (DMA)", chapter 19, checked (review D). Channel `n` (0–17) at
//! `0x2007c000 + 0x1000 n` (Tables A-8..A-29, p. 2140ff; 18–21 are `mdma`'s) with
//! `DMA_DSCPTR_NXT` `0x00`, `DMA_ADDRSTART` `0x04`, `DMA_CFG` `0x08`, `DMA_XCNT` `0x0c`,
//! `DMA_XMOD` `0x10`, `DMA_YCNT` `0x14`, `DMA_YMOD` `0x18`, `DMA_DSCPTR_CUR` `0x24`,
//! `DMA_DSCPTR_PRV` `0x28`, `DMA_ADDR_CUR` `0x2c`, `DMA_STAT` `0x30`, `DMA_XCNT_CUR` `0x34`,
//! `DMA_YCNT_CUR` `0x38`. `CFG` (Table 19-26): bit 0 EN, bit 1 WNR (1 = memory write), bits
//! 8–10 MSIZE (log2 bytes), bits 12–14 FLOW (0 stop, 1 autobuffer, 4 descriptor list, 5
//! descriptor array, 6/7 on-demand), bits 16–18 NDSIZE (words per descriptor minus 1), bits
//! 20–21 INT (1 after X, 2 after Y, 3 peripheral), bit 26 TWOD. `STAT` (Table 19-30): bits 0–2
//! IRQDONE/IRQERR/PIRQ (R/W1C), bits 8–10 RUN, 12–13 PBWID, 14–15 MBWID. IRQDONE is set only
//! when the completion issues an interrupt (`CFG.INT` non-zero). Channel map (Tables 19-1..19-5):
//! DMA0–3 SPORT0/1 A/B, 4/5 SPI0 TX/RX, 6/7 SPI1, 8/9 SPI2, 10/11 UART0 TX/RX, 12/13 UART1, 14/15
//! EPPI0, 16/17 MDMA0.
//!
//! Kept as the reference boot emulator has them, against Table 19-30 (`// observed:`, hold run
//! `mmr.log`): a running channel reads RUN = 1 (`0x100`, "descriptor fetch") where the HRM gives 2
//! (data transfer) for an autobuffer ring (line 5150442 reads DMA11 `STAT` = `0x100`), and the
//! bus-width fields read 0 where every channel 0–13 is 32-bit on both sides (MBWID 1, PBWID 2:
//! `0x6000`; line 5149953 reads DMA4 `STAT` = 1 after completion). With [`Dma::set_stat_hardware`]
//! (the board's `[strict] dma_stat_hardware`) `STAT` reads as a unit's master did instead: the
//! bus-width fields always (`0x6000`, every channel 0-17 at rest) and RUN 2 while the channel runs
//! (`0x6200`, the running UART receive ring), the hardware sweep's read pass; the W1C bits are
//! the same under both.
//!
//! Behaviour, from the reference's source, lines 154–236 (`dmaStart`), 249–256 (completion),
//! 270–271 and 311–318 (`STAT`, `CFG`):
//!
//! - `CFG` with EN **starts** a transfer. Autobuffer (FLOW 1) is a circular receive that stays
//!   running and never gets data by itself (`STAT` = RUN, `XCNT_CUR` = `XCNT`, `ADDR_CUR` =
//!   `ADDRSTART`, line `dma<n> autobuffer <addr>+<count>`); a peer writes into its ring
//!   (`// observed:` `CommUart__poll_rx` reads `ADDR_CUR`/`XCNT_CUR` to find new bytes). Every other flow runs to its end at once: each work
//!   unit's data is read from memory (a memory-read transfer; it goes to the channel's
//!   endpoint, the peripheral side) or left alone (a memory-write transfer: nothing arrives),
//!   descriptors are fetched from memory in list (`DSCPTR_NXT` chain) or array (`DSCPTR_CUR`,
//!   consecutive) form with `NDSIZE + 1` words each, in the order `[next,] addr, cfg, xcnt,
//!   xmod`. The line is `dma<n>` followed by ` r<addr>+<bytes>` or ` w<addr>+<bytes>` per unit.
//! - A started transfer **completes** `done_cycles` later (the reference: 4,000 core cycles) as a
//!   device event: `STAT` loses RUN and gains IRQDONE (bit 0, set whether or not an interrupt
//!   was asked for), the line `dma<n> done`, and the channel's SEC source is raised if any
//!   unit asked for an interrupt and the board gave the channel a source (`dma_sid`).
//!   Registered listeners (SPI0 for its TX channel) are notified.
//! - `STAT` reads the model; writing it clears bits 0–2. `CFG` without EN stops the channel
//!   (`STAT` loses RUN). `CFG` keeps only its fields and `DSCPTR_PRV`, `XCNT_CUR` and
//!   `YCNT_CUR` ignore writes ([`write_keeps`], Tables 19-26 to 19-35; `// observed:` the
//!   hardware sweep's mask pass on DMA0-3, 14 and 15, applied to every channel). Every other
//!   register, `XMOD`/`YMOD` included, reads back what was
//!   written and is never touched by a transfer (`// observed:` spiboot leaves the display's
//!   reset timestamp in `DMA9_XMOD`/`YMOD` for the bootloader to read).
//! - The data of a memory-read transfer goes to the channel's [`DmaEndpoint`]; a UART's peer
//!   answers with frames that are written into the UART's RX ring (the autobuffer channel) a
//!   delay later: `uart<n> rx <k> bytes`, or `uart<n> rx dropped (dma off)` when the ring is
//!   not running (`uart<n> rx <k> bytes to rbr` instead when the UART's register path is wired
//!   with [`Dma::set_pio`]: the bytes go to its receive queue, [`Pio`]). The board can also
//!   inject an unsolicited frame (`inject`).
//! - With [`Dma::set_link`], the bytes of every UART TX transfer, every `THR` byte and every
//!   reply frame (into the ring, to `RBR` or dropped) are also recorded in a
//!   `crate::link::LinkLog` with the guest time (`link.log`, an output, `crate::link`).
//!
//! Not modelled (as in the reference): 2-D transfers (`YCNT`/`YMOD`), `MSIZE` alignment faults, the
//! `IRQERR`/`PIRQ` conditions, bandwidth (but MDMA0 under the unit's rules, below). The SPORT and SPI models drive their channels from real
//! peripheral FIFOs through paced channels.
//!
//! **Paced channels.** A channel registered with [`Dma::set_paced`] is driven by its peripheral at
//! the peripheral's rate instead of running to its end at once: `CFG` with EN only marks it running
//! (`dma<n> start <cfg>`) and tells the listener ([`Paced::Start`], the configuration word in the
//! token because the bus stores a `Backing` write after the callback); `CFG` without EN stops it
//! ([`Paced::Stop`]). The peripheral walks the registers and descriptors itself
//! ([`crate::stream::PacedChannel`]) and reports back with [`Paced::Irq`] (`STAT` gains IRQDONE,
//! `dma<n> done`, the SID is raised) and [`Paced::Finished`] (`STAT` loses RUN). `// observed:` the
//! OS's `sport_dma_isr` and the bridge's DMA ISRs acknowledge `STAT` bit 0 (and bit 2) with a
//! write-one-to-clear and expect RUN to stay set on a channel whose descriptor list continues.
//!
//! **MDMA0.** With [`Dma::set_mdma0`], DMA16/17 pair as memory-DMA stream 0 (HRM p. 77, Table 19-5
//! p. 754, pp. 765–766: "A memory-to-memory transfer always requires enabled source and destination
//! channels"; registers Tables A-16/A-17, pp. 2142–2143). A memory-write channel (WNR) in register
//! mode (FLOW stop) on 16 or 17 starts running (`dma<n> w<addr>+<bytes>`) and waits for its partner
//! instead of completing alone; when the partner runs as a memory-read channel, `crate::mdma`
//! streams the bytes (notified with `mdma::mdma0_token`) and the destination completes
//! `done_cycles` later as above. The source runs as every other channel. Without `set_mdma0`, and
//! in every other mode, 16/17 are generic channels as before.
//!
//! **MDMA0 under the unit's rules.** With [`Dma::set_mdma0_hardware`] as well (the board's
//! `[strict] mdma0_hardware`, on by default), DMA16/17 follow a unit's case-mdma0
//! (2026-12-21, `docs/devices/measured.md`) instead:
//!
//! - Either channel may be enabled first. A destination waits (`STAT` 6200, FIFO empty); a source
//!   fills its FIFO and waits (`STAT` 76200, FIFOFILL 7, bits 18:16) and never completes alone.
//!   A destination enabled while its source's `CFG.EN` is clear pends the source's SEC source
//!   (the source's peripheral data request event, HRM p. 19-36; measured in M1 and M9).
//! - The enable checks the work unit (HRM Table 19-30 ERRC): INT on Y count without TWOD is a
//!   configuration error (ERRC 0, `STAT` 6002), a start address not aligned to MSIZE an
//!   alignment error (ERRC 2, 6022); IRQERR is set, nothing moves, no SEC source is raised. A
//!   write of 1 to IRQERR clears an alignment error with its ERRC; a configuration error stays
//!   while the channel is enabled (M10).
//! - With both enabled the stream runs (destination FIFOFILL 7, source 1) and completes
//!   [`MDMA0_START_CYCLES`] plus 39.5 core cycles a destination element later (never sooner
//!   than its bytes at [`DmaPacing`]'s MDMA0 rate): two timed points, M1 and M5, the model's
//!   only footing. Then both channels idle (`STAT` 6000), each whose `CFG.INT` asks gains IRQDONE
//!   and raises its source, the bytes move (`crate::mdma`), and `ADDR_CUR`/`XCNT_CUR`/`YCNT_CUR`
//!   read the end (one element past the last in 1-D, the last plus `YMOD` in 2-D, counts 0).
//! - `CFG` without EN stops a running stream where its rate has it: the elements before are
//!   written, the rest not, no IRQDONE; the stopped destination reads FIFOFILL 3, the source 7
//!   (also after its own stop); `ADDR_CUR`/`XCNT_CUR` give the next element (M6). The source's
//!   own run ahead into its FIFO (the unit's was 26 words further) is not modelled.
//! - Descriptor list (FLOW 4) and array (FLOW 5) fetch their `NDSIZE + 1` words at the enable
//!   (HRM Tables 19-14/19-15: `NXT` first in a list, then `ADDRSTART`, `CFG`, `XCNT`, `XMOD`,
//!   `YCNT`, `YMOD`), load the registers and leave `DSCPTR_CUR` past the words read; the fetched
//!   `CFG` runs the unit, and a fetched descriptor flow fetches again at completion. Not
//!   measured: a unit's M7/M8 showed only the destination's fetch at its enable.
//! - Autobuffer and on-demand flows run as generic channels, as before.
//! - Not modelled: FIFOFILL's level from one moment to the next (M1 alone read 3 where the whole
//!   pass read 7), `XCNT_CUR` while the stream runs, other error conditions.

use crate::link::Dir;
use crate::sec::Request;
use crate::util::{cycles_ns, DEFAULT_CCLK_HZ};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// Channel 0's base; channel `n` is at `DMA_BASE + 0x1000 n`.
pub const DMA_BASE: u32 = 0x2007_c000;
/// Bytes per channel.
pub const CH_STRIDE: u32 = 0x1000;
/// Channels.
pub const CHANNELS: usize = 22;
/// Channels this device claims: 0–17, the contiguous block at `DMA_BASE`. Channels 18–21, the
/// memory-DMA streams, are at `0x200a0000` (the bootloader's display fill
/// writes `0x200a3004`–`0x200a3014`), not at `DMA_BASE + 0x1000 n`; `crate::mdma` models them
/// (nothing lives at the contiguous addresses above channel 17).
pub const CLAIMED_CHANNELS: usize = 18;
/// The memory DMAs' transfer rates, for a board whose cores keep exact time (the timing
/// model's `timing-data` and `timing-fetch`, `docs/timing_model.md`): a memory-to-memory stream
/// then completes after its bytes at its rate, not after [`DEFAULT_DONE_CYCLES`] whatever its
/// length, and a destination's `XCNT_CUR`/`YCNT_CUR` count down at that rate (`crate::mdma`).
/// Sixteenths of a core cycle a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaPacing {
    /// MDMA0 (DMA16/17), memory to memory.
    pub mdma0: u64,
    /// MDMA1/2 (DMA18–21), memory to memory.
    pub mdma: u64,
    /// MDMA1/2 into SMC0 bank 0 (the panel).
    pub smc: u64,
}

impl DmaPacing {
    /// Measured on a unit (OP-XY master): MDMA0 copies 256 KB DDR to DDR with 16-byte
    /// accesses at 3.0 cycles a byte (the unit bench's calibration round, `mdma_copy`); MDMA1
    /// 16 KB DDR to DDR at 1.6 (`tools/timing-suite`, `dma_ddr_rate_w16`, 26,200 cycles); the
    /// panel's frame path writes SMC0 at 28.0 a byte (`panel_byte`, a 215,040-byte frame in
    /// 15.05 ms).
    pub const MEASURED: DmaPacing = DmaPacing {
        mdma0: 48,
        mdma: 26,
        smc: 448,
    };

    /// The cycles `bytes` take at `rate` (sixteenths of a cycle a byte).
    pub fn cycles(bytes: u64, rate: u64) -> u64 {
        (bytes * rate).div_ceil(16)
    }
}

/// Whether `addr` is in DDR (the bus's DMA traffic count, `DeviceCtx::ddr_stream`).
pub fn is_ddr(addr: u32) -> bool {
    (0x8000_0000..=0x9fff_ffff).contains(&addr)
}

/// The reference's completion delay, core cycles.
pub const DEFAULT_DONE_CYCLES: u64 = 4000;

/// `DMA_DSCPTR_NXT`.
pub const DSCPTR_NXT: u32 = 0x00;
/// `DMA_ADDRSTART`.
pub const ADDRSTART: u32 = 0x04;
/// `DMA_CFG`.
pub const CFG: u32 = 0x08;
/// `DMA_XCNT`.
pub const XCNT: u32 = 0x0c;
/// `DMA_XMOD`.
pub const XMOD: u32 = 0x10;
/// `DMA_YMOD`.
pub const YMOD: u32 = 0x18;
/// `DMA_DSCPTR_CUR`.
pub const DSCPTR_CUR: u32 = 0x24;
/// `DMA_ADDR_CUR`.
pub const ADDR_CUR: u32 = 0x2c;
/// `DMA_STAT`.
pub const STAT: u32 = 0x30;
/// `DMA_XCNT_CUR`.
pub const XCNT_CUR: u32 = 0x34;
/// `DMA_DSCPTR_PRV`.
pub const DSCPTR_PRV: u32 = 0x28;
/// `DMA_YCNT_CUR`.
pub const YCNT_CUR: u32 = 0x38;
/// The bits `CFG` keeps: the fields of Table 19-26 (bits 7, 11, 19, 27 and 29 are reserved).
/// `// observed:` a unit's master kept exactly these (but EN, which the pass did not write) in
/// DMA0-3, 14 and 15 (the hardware sweep's mask pass).
pub const CFG_BITS: u32 = 0xd7f7_f77f;

/// What a write to channel register `reg` (its offset, any byte) keeps, as Table 19-26 to 19-35
/// give it and a unit's mask pass showed: `CFG` its fields ([`CFG_BITS`]); `DSCPTR_PRV`,
/// `XCNT_CUR` and `YCNT_CUR` nothing (R/NW, Tables 19-29, 19-32, 19-35); `None` for the rest,
/// which keep every bit (`STAT` is the model's).
pub fn write_keeps(reg: u32) -> Option<u32> {
    match reg & !3 {
        CFG => Some(CFG_BITS),
        DSCPTR_PRV | XCNT_CUR | YCNT_CUR => Some(0),
        _ => None,
    }
}

/// `STAT.RUN` as a running channel reads. observed: 1 (mmr.log line 5150442, DMA11
/// `STAT` = 0x100); HRM Table 19-30 would give 2, data transfer, for a running ring.
pub const STAT_RUN: u32 = 0x100;
/// `STAT.IRQDONE`.
pub const STAT_IRQDONE: u32 = 0x1;
/// `STAT.RUN` = 2, "Data Transfer" (HRM Table 19-30), what a running channel reads with
/// [`Dma::set_stat_hardware`] (`// observed:` a unit's master reads `0x6200` from its running UART
/// receive ring).
pub const STAT_RUN_DATA: u32 = 0x200;
/// `STAT.MBWID` 1 and `PBWID` 2 (four bytes each side, HRM Table 19-30, Figure 19-15's reset
/// value), read-only: what every channel 0-17 of a unit's master reads at rest, with
/// [`Dma::set_stat_hardware`].
pub const STAT_BUSWIDTH: u32 = 0x6000;

/// `STAT.IRQERR`.
pub const STAT_IRQERR: u32 = 0x2;
/// `STAT.ERRC` (bits 6:4, HRM Table 19-30): 0 configuration, 2 address alignment.
pub const STAT_ERRC: u32 = 0x70;
/// `STAT.FIFOFILL` (bits 18:16, HRM Table 19-30): 0 empty, 1 a quarter or less, 3 three
/// quarters or less, 7 full. Only MDMA0 under the unit's rules sets it.
pub const STAT_FIFOFILL: u32 = 0x7_0000;

/// `STAT` as the hardware reads it from the model's `stat`: the bus widths, RUN 2 for any
/// running state, the W1C bits, `ERRC` and `FIFOFILL` as they are.
pub const fn hardware_stat(stat: u32) -> u32 {
    let run = if stat & 0x700 != 0 { STAT_RUN_DATA } else { 0 };
    (stat & (7 | STAT_ERRC | STAT_FIFOFILL)) | run | STAT_BUSWIDTH
}

/// MDMA0's rate under the unit's rules ([`Dma::set_mdma0_hardware`]): a stream completes
/// [`MDMA0_START_CYCLES`] plus [`MDMA0_ELEMENT_SIXTEENTHS`] sixteenths of a core cycle for each
/// destination element after both channels run, and never sooner than its bytes at
/// [`DmaPacing`]'s MDMA0 rate. Fitted to two timed points of a unit's case-mdma0 (M1, 256
/// four-byte words, `IRQDONE` 2724 SCLK0 counts after the source's start; M5, 511 eight-byte
/// words, 5141), less the case routine's poll (41 counts, what the emulator's own run of the
/// case adds); the untimed M2 to M4 (48, 64 and 32 elements of 4, 1 and 2 bytes) and the stop
/// in M6 land within 6 % of it.
pub const MDMA0_START_CYCLES: u64 = 348;
/// See [`MDMA0_START_CYCLES`]: 39.5 core cycles an element.
pub const MDMA0_ELEMENT_SIXTEENTHS: u64 = 632;

/// The register `reg` of channel `ch` (0–17; channels 18–21 are `crate::mdma::reg`).
pub const fn reg(ch: u8, reg: u32) -> u32 {
    DMA_BASE + CH_STRIDE * ch as u32 + reg
}

/// A frame a peripheral peer sends back, to be written into a receive ring later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// The UART number, for the `uart<n> rx` line.
    pub uart: u8,
    /// The autobuffer channel whose ring receives it.
    pub rx_ch: u8,
    /// Core cycles before it lands.
    pub delay_cycles: u64,
    /// The bytes.
    pub bytes: Vec<u8>,
}

/// The peripheral side of a channel: what a memory-read transfer's data goes to.
pub trait DmaEndpoint {
    /// Bytes a transfer on this channel sent. Returns the frames to deliver later.
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply>;

    /// An unsolicited frame the board injects (see [`Inject`]).
    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        let _ = (ctx, route, id, data);
        Vec::new()
    }

    /// A memory-write transfer of `bytes` to `addr` started on this channel: the peripheral
    /// side supplies the data (writes it with `ctx.ram_write`). The default supplies nothing,
    /// the reference's "nothing arrives: memory unchanged"; the SPI bridge stand-in fills DMA5 with
    /// the slave's queued reply (the reference's `brSpiDma`).
    fn rx(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, bytes: u32) {
        let _ = (ctx, addr, bytes);
    }

    /// State that affects future behaviour.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;

    /// The inverse of `snapshot`.
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
}

/// An endpoint that records every byte sent (the reference's `dma_sink` files) and forwards to an
/// inner endpoint if there is one. The sink is an output, not state.
pub struct Capture {
    sink: Rc<RefCell<Vec<u8>>>,
    inner: Option<Box<dyn DmaEndpoint>>,
}

impl Capture {
    /// Record into `sink`, forwarding to `inner`.
    pub fn new(sink: Rc<RefCell<Vec<u8>>>, inner: Option<Box<dyn DmaEndpoint>>) -> Capture {
        Capture { sink, inner }
    }
}

impl DmaEndpoint for Capture {
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        self.sink.borrow_mut().extend_from_slice(data);
        match self.inner.as_mut() {
            Some(i) => i.tx(ctx, data),
            None => Vec::new(),
        }
    }
    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        match self.inner.as_mut() {
            Some(i) => i.inject(ctx, route, id, data),
            None => Vec::new(),
        }
    }
    fn rx(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, bytes: u32) {
        if let Some(i) = self.inner.as_mut() {
            i.rx(ctx, addr, bytes);
        }
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        match self.inner.as_ref() {
            Some(i) => i.snapshot(w),
            None => Ok(()),
        }
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        match self.inner.as_mut() {
            Some(i) => i.restore(r),
            None => Ok(()),
        }
    }
}

/// An unsolicited frame the board can have a channel's endpoint send (the reference's `inject`),
/// registered with [`Dma::add_inject`] and fired with [`Token::Inject`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inject {
    /// The transmit channel whose endpoint sends it (so the UART's peer).
    pub tx_ch: u8,
    /// The frame's route byte as the board states it (the peer swaps the nibbles).
    pub route: u8,
    /// The message id.
    pub id: u8,
    /// The payload.
    pub data: Vec<u8>,
}

/// Event tokens of this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// A transfer on `ch` completes, raising `sid` if any; `irq` when the program asked
    /// for an interrupt (`CFG.INT`), which is what sets `STAT.IRQDONE`.
    Done { ch: u8, sid: Option<u32>, irq: bool },
    /// A pending reply frame lands in its ring.
    Rx(u64),
    /// Injection `index` fires.
    Inject(u32),
    /// MDMA0's stream number `gen` completes (under the unit's rules, [`Dma::set_mdma0_hardware`]);
    /// a stream stopped before then has a later number, so a stale completion is ignored.
    Mdma0Done(u32),
}

impl Token {
    /// Encode.
    pub fn encode(self) -> u64 {
        match self {
            Token::Done { ch, sid, irq } => {
                (1 << 60)
                    | (u64::from(irq) << 40)
                    | (u64::from(ch) << 32)
                    | sid.map_or(0, |s| u64::from(s).wrapping_add(1) & 0xffff_ffff)
            }
            Token::Rx(seq) => (2 << 60) | (seq & 0x0fff_ffff_ffff_ffff),
            Token::Inject(i) => (3 << 60) | u64::from(i),
            Token::Mdma0Done(g) => (4 << 60) | u64::from(g),
        }
    }

    /// Decode; `None` for a token this device never made.
    pub fn decode(token: u64) -> Option<Token> {
        match token >> 60 {
            1 => Some(Token::Done {
                irq: token & (1 << 40) != 0,
                ch: ((token >> 32) & 0xff) as u8,
                sid: match token as u32 {
                    0 => None,
                    s => Some(s - 1),
                },
            }),
            2 => Some(Token::Rx(token & 0x0fff_ffff_ffff_ffff)),
            3 => Some(Token::Inject(token as u32)),
            4 => Some(Token::Mdma0Done(token as u32)),
            _ => None,
        }
    }
}

/// Notifications between the DMA model and the peripheral of a paced channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paced {
    /// DMA → peripheral: `CFG` with EN was written on `ch`; `cfg` is the word.
    Start { ch: u8, cfg: u32 },
    /// DMA → peripheral: `CFG` without EN was written on `ch`.
    Stop { ch: u8 },
    /// Peripheral → DMA: a work unit that asked for an interrupt completed on `ch`.
    Irq { ch: u8 },
    /// Peripheral → DMA: the channel's program ran out (FLOW stop reached): RUN clears.
    Finished { ch: u8 },
}

impl Paced {
    /// Encode as a notification token (tag 5 in the top nibble, distinct from [`Token`] and
    /// from the SEC's retire tokens).
    pub fn encode(self) -> u64 {
        let (kind, ch, cfg) = match self {
            Paced::Start { ch, cfg } => (0u64, ch, cfg),
            Paced::Stop { ch } => (1, ch, 0),
            Paced::Irq { ch } => (2, ch, 0),
            Paced::Finished { ch } => (3, ch, 0),
        };
        (5 << 60) | (kind << 48) | (u64::from(ch) << 32) | u64::from(cfg)
    }

    /// Decode; `None` for a token that is not one of these.
    pub fn decode(token: u64) -> Option<Paced> {
        if token >> 60 != 5 {
            return None;
        }
        let ch = ((token >> 32) & 0xff) as u8;
        let cfg = token as u32;
        match (token >> 48) & 0xf {
            0 => Some(Paced::Start { ch, cfg }),
            1 => Some(Paced::Stop { ch }),
            2 => Some(Paced::Irq { ch }),
            3 => Some(Paced::Finished { ch }),
            _ => None,
        }
    }
}

/// Notifications between the DMA model and the UARTs' register (PIO) data path (see `crate::uart`):
/// the peers are this model's endpoints, so a core write to `THR` reaches the TX channel's endpoint
/// through here, and a reply that lands while the UART's RX ring is not running goes to the UART's
/// receive queue instead of being dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pio {
    /// UART → DMA: the core wrote `byte` to `THR`; it goes to the endpoint of TX channel `ch`.
    Tx { ch: u8, byte: u8 },
    /// DMA → UART: `byte` of a reply arrived on UART `uart` with its RX ring off.
    Rx { uart: u8, byte: u8 },
    /// UART → DMA: UART `uart`'s `CTL` or `IMSK` was written (a held transmit may start,
    /// [`UartStrict::gate`]).
    Changed { uart: u8 },
}

impl Pio {
    /// Encode (tag 6 in the top nibble, distinct from [`Token`] and [`Paced`]).
    pub fn encode(self) -> u64 {
        let (kind, n, byte) = match self {
            Pio::Tx { ch, byte } => (0u64, ch, byte),
            Pio::Rx { uart, byte } => (1, uart, byte),
            Pio::Changed { uart } => (2, uart, 0),
        };
        (6 << 60) | (kind << 48) | (u64::from(n) << 8) | u64::from(byte)
    }

    /// Decode; `None` for a token that is not one of these.
    pub fn decode(token: u64) -> Option<Pio> {
        if token >> 60 != 6 {
            return None;
        }
        let n = (token >> 8) as u8;
        let byte = token as u8;
        match (token >> 48) & 0xf {
            0 => Some(Pio::Tx { ch: n, byte }),
            1 => Some(Pio::Rx { uart: n, byte }),
            2 => Some(Pio::Changed { uart: n }),
            _ => None,
        }
    }
}

/// The UARTs' strict behaviours (`[strict] uart_baud`, `uart_gate`), off by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UartStrict {
    /// A UART transmit transfer completes when its bytes have left at the line rate:
    /// `bytes × frame bits × divisor × 16^(1-EDBO) / SCLK0` (HRM "Bit Rate Generation",
    /// p. 25-5; the frame from `UART_CTL`, Table 25-9: a start bit, `5 + WLS` data bits, `PEN`'s
    /// parity bit, one stop bit plus `STB`'s and `STBH`'s half). Off, or with a divisor of 0:
    /// `done_cycles` whatever the length. The bytes still reach the peer at the start.
    pub baud: bool,
    /// A UART transmit transfer moves bytes only while `UART_CTL.EN` and `UART_IMSK.ETBEI` are
    /// set (HRM p. 25-26: "these interrupt request lines double as DMA requests"; "When the
    /// UART_IMSK.ETBEI bit is set, an initial transmit DMA request is issued immediately"): one
    /// started without them runs but holds (`dma<n> held`) until a `CTL`/`IMSK` write sets
    /// both. A reply lands in the receive ring only while `EN` and `IMSK.ERBFI` are set; otherwise
    /// it is dropped (`uart<n> rx dropped (uart off)`).
    pub gate: bool,
}

/// `UART_CTL.EN`.
const UART_CTL_EN: u32 = 1;
/// `UART_IMSK.ERBFI` and `ETBEI`.
const UART_IMSK_ERBFI: u32 = 1;
const UART_IMSK_ETBEI: u32 = 2;
/// `STAT`'s model-only bit for a gated transmit not yet started (never read by software:
/// [`Dma`]'s `STAT` read masks it; it rides in the snapshot's `STAT` words).
const STAT_HELD: u32 = 1 << 31;
/// SCLK0 for the UARTs' bit rate (observed after the INIT stage: 100 MHz, as `crate::spi`).
pub const DEFAULT_SCLK0_HZ: u64 = 100_000_000;

struct PendingRx {
    uart: u8,
    rx_ch: u8,
    bytes: Vec<u8>,
}

/// The channels.
pub struct Dma {
    stat: [u32; CHANNELS],
    sid: BTreeMap<u8, u32>,
    sec: DeviceId,
    done_cycles: u64,
    cclk_hz: u64,
    endpoints: BTreeMap<u8, Box<dyn DmaEndpoint>>,
    on_done: BTreeMap<u8, Vec<(DeviceId, u64)>>,
    pending_rx: BTreeMap<u64, PendingRx>,
    rx_seq: u64,
    injects: Vec<Inject>,
    paced: BTreeMap<u8, DeviceId>,
    mdma0: Option<DeviceId>,
    pio: Option<DeviceId>,
    link: Option<crate::link::LinkCapture>,
    uart_strict: UartStrict,
    /// `STAT` reads as the hardware's ([`Dma::set_stat_hardware`]).
    stat_hardware: bool,
    sclk0_hz: u64,
    /// MDMA0's rate, when paced ([`DmaPacing`]).
    pacing: Option<DmaPacing>,
    /// MDMA0 under the unit's rules ([`Dma::set_mdma0_hardware`]): configuration.
    mdma0_hw: bool,
    /// MDMA0's running stream, under the unit's rules.
    stream0: Option<Stream0>,
    /// The number of MDMA0's latest stream ([`Token::Mdma0Done`]).
    gen0: u32,
}

/// MDMA0's stream under the unit's rules: `src` into `dst` from `start_ns`, `elems`
/// destination elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stream0 {
    src: u8,
    dst: u8,
    start_ns: u64,
    elems: u64,
}

/// The UART whose TX channel `ch` is (Table 19-3, p. 753: DMA10 UART0, DMA12 UART1).
fn uart_of_tx(ch: u8) -> Option<u8> {
    (0..2).find(|&u| crate::uart::tx_dma(u) == ch)
}

/// MDMA0's channels (HRM p. 77, Table 19-5).
const MDMA0: [usize; 2] = [16, 17];

impl Dma {
    /// Channels raising their sources on `sec`, with delays at `cclk_hz`.
    pub fn new(sec: DeviceId, cclk_hz: u64) -> Dma {
        Dma {
            stat: [0; CHANNELS],
            sid: BTreeMap::new(),
            sec,
            done_cycles: DEFAULT_DONE_CYCLES,
            cclk_hz,
            endpoints: BTreeMap::new(),
            on_done: BTreeMap::new(),
            pending_rx: BTreeMap::new(),
            rx_seq: 0,
            injects: Vec::new(),
            paced: BTreeMap::new(),
            mdma0: None,
            pio: None,
            link: None,
            uart_strict: UartStrict::default(),
            stat_hardware: true,
            pacing: None,
            sclk0_hz: DEFAULT_SCLK0_HZ,
            mdma0_hw: false,
            stream0: None,
            gen0: 0,
        }
    }

    /// MDMA0 (with [`Dma::set_mdma0`]) as a unit's case-mdma0 showed it (the module doc,
    /// "MDMA0 under the unit's rules"; the board's `[strict] mdma0_hardware`, on by default in
    /// the boards and the bootloader subset). Off (`Dma::new`'s default): as before, the
    /// reference boot emulator's readings. Configuration, not state.
    pub fn set_mdma0_hardware(&mut self, on: bool) {
        self.mdma0_hw = on;
    }

    /// The UARTs' strict behaviours ([`UartStrict`]).
    pub fn set_uart_strict(&mut self, s: UartStrict) {
        self.uart_strict = s;
    }

    /// `STAT` reads as a unit's did ([`hardware_stat`]: the bus-width fields, RUN 2 while
    /// running; the default); off, as the reference boot emulator's (no bus widths, RUN 1).
    /// Configuration, not state: the model's `STAT` words are the same either way.
    pub fn set_stat_hardware(&mut self, on: bool) {
        self.stat_hardware = on;
    }

    /// UART `u`'s `CTL` and `IMSK`.
    fn uart_regs(ctx: &DeviceCtx<'_>, u: u8) -> (u32, u32) {
        (
            ctx.backing_u32(crate::uart::reg(u, crate::uart::CTL)),
            ctx.backing_u32(crate::uart::reg(u, crate::uart::IMSK)),
        )
    }

    /// The time `bytes` take at UART `u`'s line rate, `None` without a divisor.
    fn uart_line_ns(&self, ctx: &DeviceCtx<'_>, u: u8, bytes: u64) -> Option<u64> {
        let clk = ctx.backing_u32(crate::uart::reg(u, crate::uart::CLK));
        let div = u64::from(clk & 0xffff);
        if div == 0 {
            return None;
        }
        let ctl = Self::uart_regs(ctx, u).0;
        let bit = |n: u32| u64::from((ctl >> n) & 1);
        // in half bits: start, data, parity, stop, STB's extra stop, STBH's half
        let half_bits = 2 * (1 + 5 + u64::from((ctl >> 8) & 3) + bit(14) + 1 + bit(12)) + bit(13);
        let per_bit = if clk >> 31 != 0 { 1 } else { 16 };
        let num =
            u128::from(bytes) * u128::from(half_bits) * u128::from(div * per_bit) * 1_000_000_000;
        Some((num / (2 * u128::from(self.sclk0_hz.max(1)))) as u64)
    }

    /// With the default core clock.
    pub fn with_default_clock(sec: DeviceId) -> Dma {
        Dma::new(sec, DEFAULT_CCLK_HZ)
    }

    /// The SEC source a channel's completion interrupt raises (the reference's `dma_sid`; HRM
    /// Table 8-2: SPI0 TX/RX 0x26/0x27, SPI2 0x2e/0x2f, UART0 TX/RX 0x31/0x32, UART1 TX/RX
    /// 0x34/0x35, SPORT0 A/B 0x1d/0x1f, SPORT1 A/B 0x21/0x23).
    pub fn set_sid(&mut self, ch: u8, sid: u32) {
        self.sid.insert(ch, sid);
    }

    /// Completion delay in core cycles.
    /// Pace MDMA0 at `pacing`'s rate ([`DmaPacing`]); `None`, the default, completes it after
    /// `done_cycles` whatever its length.
    pub fn set_pacing(&mut self, pacing: Option<DmaPacing>) {
        self.pacing = pacing;
    }

    pub fn set_done_cycles(&mut self, cycles: u64) {
        self.done_cycles = cycles;
    }

    /// The peripheral side of `ch`.
    pub fn set_endpoint(&mut self, ch: u8, ep: Box<dyn DmaEndpoint>) {
        self.endpoints.insert(ch, ep);
    }

    /// Notify `device` with `token` whenever a transfer on `ch` completes.
    pub fn add_done_listener(&mut self, ch: u8, device: DeviceId, token: u64) {
        self.on_done.entry(ch).or_default().push((device, token));
    }

    /// Make `ch` a paced channel driven by `listener`: see the module doc.
    pub fn set_paced(&mut self, ch: u8, listener: DeviceId) {
        self.paced.insert(ch, listener);
    }

    /// Pair DMA16/17 as MDMA0, `mdma` moving the bytes (see the module doc).
    pub fn set_mdma0(&mut self, mdma: DeviceId) {
        self.mdma0 = Some(mdma);
    }

    /// The UART device whose register path ([`Pio`]) sends through the endpoints and takes the
    /// replies that land while its RX ring is off (without it they are dropped, as in the
    /// reference).
    pub fn set_pio(&mut self, uart: DeviceId) {
        self.pio = Some(uart);
    }

    /// Record the UARTs' bytes in both directions, on both paths, into `link`
    /// (`crate::link`; an output, not state).
    pub fn set_link(&mut self, link: crate::link::LinkCapture) {
        self.link = Some(link);
    }

    /// UART `uart`'s `bytes` into the capture, if there is one: a register-path burst
    /// (`register`) or a transfer.
    fn capture(&self, ctx: &DeviceCtx<'_>, dir: Dir, uart: u8, register: bool, bytes: &[u8]) {
        if let Some(l) = &self.link {
            let mut l = l.borrow_mut();
            if register {
                l.register(ctx.now_ns(), dir, uart, bytes);
            } else {
                l.transfer(ctx.now_ns(), dir, uart, bytes);
            }
        }
    }

    /// Register an injection; returns its index for [`Token::Inject`].
    pub fn add_inject(&mut self, inject: Inject) -> u32 {
        self.injects.push(inject);
        self.injects.len() as u32 - 1
    }

    /// The channel's `STAT`.
    pub fn stat(&self, ch: usize) -> u32 {
        self.stat[ch]
    }

    fn word(ctx: &DeviceCtx<'_>, addr: u32) -> u32 {
        let mut b = [0u8; 4];
        match ctx.ram_read(addr, &mut b) {
            Ok(()) => u32::from_le_bytes(b),
            Err(_) => 0,
        }
    }

    fn schedule_replies(&mut self, ctx: &mut DeviceCtx<'_>, replies: Vec<Reply>) {
        for r in replies {
            let seq = self.rx_seq;
            self.rx_seq += 1;
            let delay = cycles_ns(r.delay_cycles, self.cclk_hz);
            self.pending_rx.insert(
                seq,
                PendingRx {
                    uart: r.uart,
                    rx_ch: r.rx_ch,
                    bytes: r.bytes,
                },
            );
            ctx.schedule(delay, Token::Rx(seq).encode());
        }
    }

    fn start(&mut self, ctx: &mut DeviceCtx<'_>, ch: usize, cfg: u32) {
        ctx.set_dma_channel(ch as u32);
        let base = reg(ch as u8, 0);
        let flow = (cfg >> 12) & 7;
        if flow == 1 {
            self.stat[ch] = STAT_RUN;
            let xcnt = ctx.backing_u32(base + XCNT);
            let addr = ctx.backing_u32(base + ADDRSTART);
            ctx.set_backing_u32(base + XCNT_CUR, xcnt);
            ctx.set_backing_u32(base + ADDR_CUR, addr);
            ctx.log_fmt(format_args!("dma{ch} autobuffer {addr:08x}+{xcnt:x}"));
            return;
        }
        let uart = uart_of_tx(ch as u8).filter(|_| cfg & 2 == 0);
        if let (Some(u), true) = (uart, self.uart_strict.gate) {
            let (ctl, imsk) = Self::uart_regs(ctx, u);
            if ctl & UART_CTL_EN == 0 || imsk & UART_IMSK_ETBEI == 0 {
                self.stat[ch] = STAT_RUN | STAT_HELD;
                ctx.log_fmt(format_args!("dma{ch} held (uart{u} off)"));
                return;
            }
        }
        let mut total = 0u64;
        let mut c = cfg;
        let mut addr = ctx.backing_u32(base + ADDRSTART);
        let mut xcnt = ctx.backing_u32(base + XCNT);
        let mut desc = if flow == 4 {
            ctx.backing_u32(base + DSCPTR_NXT)
        } else {
            ctx.backing_u32(base + DSCPTR_CUR)
        };
        let mut irq = false;
        let mut line = format!("dma{ch}");
        for _ in 0..4096 {
            let f = (c >> 12) & 7;
            if f >= 4 {
                let nd = (((c >> 16) & 7) + 1) as usize;
                let mut w = [0u32; 8];
                for (k, slot) in w.iter_mut().enumerate().take(nd) {
                    *slot = Dma::word(ctx, desc.wrapping_add(4 * k as u32));
                }
                let mut k = 0;
                if f == 4 {
                    desc = w[0];
                    k = 1;
                } else {
                    desc = desc.wrapping_add(4 * nd as u32);
                }
                // the descriptor's words: addr, cfg, xcnt (xmod follows, unused here)
                if k < nd {
                    addr = w[k];
                    k += 1;
                }
                if k < nd {
                    c = w[k];
                    k += 1;
                }
                if k < nd {
                    xcnt = w[k];
                }
            }
            let msize = 1u64 << ((c >> 8) & 7);
            let bytes = u64::from(xcnt) * msize;
            if bytes > 0 && bytes < (1 << 24) {
                if c & 2 == 0 {
                    total += bytes;
                    let mut data = vec![0u8; bytes as usize];
                    if ctx.ram_read(addr, &mut data).is_err() {
                        data.fill(0);
                    }
                    if let Some(u) = uart_of_tx(ch as u8) {
                        self.capture(ctx, Dir::Tx, u, false, &data);
                    }
                    if let Some(ep) = self.endpoints.get_mut(&(ch as u8)) {
                        let replies = ep.tx(ctx, &data);
                        self.schedule_replies(ctx, replies);
                    }
                    line.push_str(&format!(" r{addr:08x}+{bytes:x}"));
                } else {
                    if let Some(ep) = self.endpoints.get_mut(&(ch as u8)) {
                        ep.rx(ctx, addr, bytes as u32);
                    }
                    line.push_str(&format!(" w{addr:08x}+{bytes:x}"));
                }
            }
            if (c >> 20) & 3 != 0 {
                irq = true;
            }
            if matches!((c >> 12) & 7, 0 | 1) {
                break;
            }
        }
        self.stat[ch] = STAT_RUN;
        ctx.log(&line);
        let sid = if irq {
            self.sid.get(&(ch as u8)).copied()
        } else {
            None
        };
        let line_ns = match uart {
            Some(u) if self.uart_strict.baud => self.uart_line_ns(ctx, u, total),
            _ => None,
        };
        let delay = line_ns.unwrap_or_else(|| cycles_ns(self.done_cycles, self.cclk_hz));
        ctx.schedule(
            delay,
            Token::Done {
                ch: ch as u8,
                sid,
                irq,
            }
            .encode(),
        );
    }

    /// UART `u`'s `CTL` or `IMSK` changed: a held transmit starts once both allow it.
    fn uart_changed(&mut self, ctx: &mut DeviceCtx<'_>, u: u8) {
        let ch = crate::uart::tx_dma(u) as usize;
        if self.stat[ch] & STAT_HELD == 0 {
            return;
        }
        let (ctl, imsk) = Self::uart_regs(ctx, u);
        if ctl & UART_CTL_EN != 0 && imsk & UART_IMSK_ETBEI != 0 {
            self.stat[ch] &= !STAT_HELD;
            let cfg = ctx.backing_u32(reg(ch as u8, CFG));
            self.start(ctx, ch, cfg);
        }
    }

    /// `CFG` with EN on DMA16/17 with MDMA0 paired (`cfg` already in the backing store).
    fn start_mdma0(&mut self, ctx: &mut DeviceCtx<'_>, mdma: DeviceId, ch: usize, cfg: u32) {
        let peer = ch ^ 1;
        let peer_cfg = ctx.backing_u32(reg(peer as u8, CFG));
        let peer_runs = self.stat[peer] & 0x700 != 0 && peer_cfg & 1 != 0;
        let stop = |c: u32| (c >> 12) & 7 == 0;
        if cfg & 2 != 0 && stop(cfg) {
            // a destination: runs, and completes only once its source has streamed
            let base = reg(ch as u8, 0);
            let addr = ctx.backing_u32(base + ADDRSTART);
            let bytes = u64::from(ctx.backing_u32(base + XCNT)) << ((cfg >> 8) & 7);
            self.stat[ch] = STAT_RUN;
            ctx.log_fmt(format_args!("dma{ch} w{addr:08x}+{bytes:x}"));
            if peer_runs && peer_cfg & 2 == 0 {
                self.pair(ctx, mdma, peer, ch, cfg);
            }
            return;
        }
        let was_running = self.stat[ch] & 0x700 != 0;
        let mark = ctx.ddr_mark();
        self.start(ctx, ch, cfg);
        if self.pacing.is_some() {
            // The start reads the source as a generic unit's; the stream moves the bytes.
            ctx.ddr_uncount(mark);
        }
        if cfg & 2 == 0 && !was_running && peer_runs && peer_cfg & 2 != 0 && stop(peer_cfg) {
            self.pair(ctx, mdma, ch, peer, peer_cfg);
        }
    }

    /// MDMA0's source `src` streams into the waiting destination `dst`, which completes
    /// `done_cycles` after its last byte.
    fn pair(&mut self, ctx: &mut DeviceCtx<'_>, mdma: DeviceId, src: usize, dst: usize, cfg: u32) {
        let paced = if self.pacing.is_some() {
            crate::mdma::MDMA0_PACED
        } else {
            0
        };
        ctx.notify(mdma, crate::mdma::mdma0_token(src as u8, dst as u8) | paced);
        let irq = (cfg >> 20) & 3 != 0;
        let sid = if irq {
            self.sid.get(&(dst as u8)).copied()
        } else {
            None
        };
        let mut cycles = self.done_cycles;
        if let Some(p) = self.pacing {
            // The destination's bytes at MDMA0's rate (2-D: rows of XCNT elements).
            let side = |c: usize, cfg: u32| {
                let base = reg(c as u8, 0);
                let rows = if (cfg >> 26) & 1 != 0 {
                    u64::from(ctx.backing_u32(base + crate::mdma::YCNT).max(1))
                } else {
                    1
                };
                (u64::from(ctx.backing_u32(base + XCNT)) * rows) << ((cfg >> 8) & 7)
            };
            let bytes = side(dst, cfg);
            cycles = cycles.max(DmaPacing::cycles(bytes, p.mdma0));
            // Both sides' DDR traffic, at the stream's rate while it runs: what both walks hold
            // (`Mdma::stream0` moves no more).
            let bytes = bytes.min(side(src, ctx.backing_u32(reg(src as u8, CFG))));
            let in_ddr = |c: usize| is_ddr(ctx.backing_u32(reg(c as u8, 0) + ADDRSTART));
            let (s, d) = (u64::from(in_ddr(src)), u64::from(in_ddr(dst)));
            let end = ctx.now_ns() + cycles_ns(cycles, self.cclk_hz);
            ctx.ddr_stream(bytes * (s + d), end);
        }
        let delay = cycles_ns(cycles, self.cclk_hz);
        ctx.schedule(
            delay,
            Token::Done {
                ch: dst as u8,
                sid,
                irq,
            }
            .encode(),
        );
    }

    /// MDMA0's channel `ch` (16 or 17) is enabled with `cfg` (in the backing store), under the
    /// unit's rules (module doc).
    fn mdma0_enable(&mut self, ctx: &mut DeviceCtx<'_>, mdma: DeviceId, ch: usize, cfg: u32) {
        let flow = (cfg >> 12) & 7;
        if !matches!(flow, 0 | 4 | 5) {
            // autobuffer and on-demand: not measured; the generic channel as before
            self.start(ctx, ch, cfg);
            return;
        }
        if self
            .stream0
            .is_some_and(|s| usize::from(s.src) == ch || usize::from(s.dst) == ch)
        {
            // already streaming: a second EN write changes nothing
            return;
        }
        ctx.set_dma_channel(ch as u32);
        let cfg = if flow >= 4 {
            self.mdma0_fetch(ctx, ch, cfg)
        } else {
            cfg
        };
        let base = reg(ch as u8, 0);
        let peer = ch ^ 1;
        let peer_cfg = ctx.backing_u32(reg(peer as u8, CFG));
        // the destination enabled while its source is not: the source's peripheral data request
        // event (HRM p. 19-36) pends the source's SEC source (a unit's M1 and M9)
        if cfg & 2 != 0 && peer_cfg & 1 == 0 {
            if let Some(&sid) = self.sid.get(&(peer as u8)) {
                ctx.notify(self.sec, Request::Raise(sid).encode());
            }
        }
        // the work unit's checks (HRM Table 19-30 ERRC): INT on Y count in 1-D mode, a start
        // address not aligned to MSIZE (a unit's M10 and M9); nothing moves
        let msize = 1u32 << ((cfg >> 8) & 7);
        let errc = if (cfg >> 20) & 3 == 2 && cfg & (1 << 26) == 0 {
            Some(0)
        } else if ctx.backing_u32(base + ADDRSTART) & (msize - 1) != 0 {
            Some(2)
        } else {
            None
        };
        let keep = self.stat[ch] & 7;
        if let Some(e) = errc {
            self.stat[ch] = keep | STAT_IRQERR | (e << 4);
            ctx.log_fmt(format_args!("dma{ch} error {e}"));
            return;
        }
        let bytes = self.mdma0_elements(ctx, ch, cfg) << ((cfg >> 8) & 7);
        let addr = ctx.backing_u32(base + ADDRSTART);
        if cfg & 2 != 0 {
            // a destination waits for its data, FIFO empty
            self.stat[ch] = keep | STAT_RUN;
            ctx.log_fmt(format_args!("dma{ch} w{addr:08x}+{bytes:x}"));
        } else {
            // a source fills its FIFO and waits for its destination (a unit's M11)
            self.stat[ch] = keep | STAT_RUN | STAT_FIFOFILL;
            ctx.log_fmt(format_args!("dma{ch} r{addr:08x}+{bytes:x}"));
        }
        let waiting = |d: &Dma, c: usize| {
            d.stat[c] & 0x700 != 0 && d.stat[c] & STAT_IRQERR == 0 && d.stream0.is_none()
        };
        if peer_cfg & 1 != 0 && waiting(self, peer) && (peer_cfg ^ cfg) & 2 != 0 {
            let (src, dst) = if cfg & 2 != 0 { (peer, ch) } else { (ch, peer) };
            self.mdma0_pair(ctx, mdma, src, dst);
        }
    }

    /// A descriptor fetch on MDMA0's channel `ch` (FLOW 4 from `DSCPTR_NXT`, FLOW 5 from
    /// `DSCPTR_CUR`): `NDSIZE + 1` words in the order of HRM Tables 19-14/19-15 (`NXT` first in
    /// a list) load their registers, `DSCPTR_CUR` is left past them; returns the `CFG` the work
    /// unit runs with (the fetched one, if the set holds it). Not measured on a unit.
    fn mdma0_fetch(&mut self, ctx: &mut DeviceCtx<'_>, ch: usize, cfg: u32) -> u32 {
        let base = reg(ch as u8, 0);
        let list = (cfg >> 12) & 7 == 4;
        let mut at = ctx.backing_u32(base + if list { DSCPTR_NXT } else { DSCPTR_CUR });
        let n = ((cfg >> 16) & 7) + 1;
        let regs: &[u32] = if list {
            &[DSCPTR_NXT, ADDRSTART, CFG, XCNT, XMOD, 0x14, YMOD]
        } else {
            &[ADDRSTART, CFG, XCNT, XMOD, 0x14, YMOD]
        };
        let mut out = cfg;
        for &r in regs.iter().take(n as usize) {
            let w = Dma::word(ctx, at);
            at = at.wrapping_add(4);
            if r == CFG {
                out = w & CFG_BITS;
            }
            ctx.set_backing_u32(base + r, if r == CFG { w & CFG_BITS } else { w });
        }
        ctx.set_backing_u32(base + DSCPTR_CUR, at);
        ctx.log_fmt(format_args!("dma{ch} descriptor -> {at:08x} cfg {out:x}"));
        out
    }

    /// The elements of channel `ch`'s work unit (`XCNT`, times `YCNT` in 2-D; 0 counts as 1).
    fn mdma0_elements(&self, ctx: &DeviceCtx<'_>, ch: usize, cfg: u32) -> u64 {
        let base = reg(ch as u8, 0);
        let x = u64::from(ctx.backing_u32(base + XCNT).max(1));
        let y = if cfg & (1 << 26) != 0 {
            u64::from(ctx.backing_u32(base + 0x14).max(1))
        } else {
            1
        };
        x * y
    }

    /// The core cycles MDMA0's stream of `elems` destination elements of `elem` bytes takes
    /// under the unit's rules ([`MDMA0_START_CYCLES`]).
    fn mdma0_cycles(&self, elems: u64, elem: u64) -> u64 {
        let rate = self.pacing.unwrap_or(DmaPacing::MEASURED).mdma0;
        let by_elements = MDMA0_START_CYCLES + (elems * MDMA0_ELEMENT_SIXTEENTHS).div_ceil(16);
        by_elements.max(DmaPacing::cycles(elems * elem, rate))
    }

    /// MDMA0's source `src` streams into the waiting destination `dst` (unit's rules).
    fn mdma0_pair(&mut self, ctx: &mut DeviceCtx<'_>, _mdma: DeviceId, src: usize, dst: usize) {
        let dcfg = ctx.backing_u32(reg(dst as u8, CFG));
        let elems = self.mdma0_elements(ctx, dst, dcfg);
        let elem = 1u64 << ((dcfg >> 8) & 7);
        let cycles = self.mdma0_cycles(elems, elem);
        if self.pacing.is_some() {
            // both sides' DDR traffic at the stream's rate, as `Dma::pair`
            let in_ddr = |c: usize| is_ddr(ctx.backing_u32(reg(c as u8, 0) + ADDRSTART));
            let (s, d) = (u64::from(in_ddr(src)), u64::from(in_ddr(dst)));
            let end = ctx.now_ns() + cycles_ns(cycles, self.cclk_hz);
            ctx.ddr_stream(elems * elem * (s + d), end);
        }
        self.stat[dst] = (self.stat[dst] & 7) | STAT_RUN | STAT_FIFOFILL;
        self.stat[src] = (self.stat[src] & 7) | STAT_RUN | (1 << 16);
        self.gen0 = self.gen0.wrapping_add(1);
        self.stream0 = Some(Stream0 {
            src: src as u8,
            dst: dst as u8,
            start_ns: ctx.now_ns(),
            elems,
        });
        ctx.log_fmt(format_args!(
            "mdma0 dma{src} dma{dst} {elems} elements, {cycles} cycles"
        ));
        ctx.schedule(
            cycles_ns(cycles, self.cclk_hz),
            Token::Mdma0Done(self.gen0).encode(),
        );
    }

    /// `ADDR_CUR`, `XCNT_CUR` and `YCNT_CUR` of MDMA0's channel `ch` once `done` of its work
    /// unit's elements have moved (all of them: one element past the last in 1-D, the last plus
    /// `YMOD` in 2-D, the counts 0, as a unit's M1 and M2 read; part: the next element, as a
    /// unit's M6 read the stopped destination's).
    fn mdma0_position(ctx: &mut DeviceCtx<'_>, ch: usize, done: u64) {
        let base = reg(ch as u8, 0);
        let cfg = ctx.backing_u32(base + CFG);
        let two_d = cfg & (1 << 26) != 0;
        let start = ctx.backing_u32(base + ADDRSTART);
        let xcnt = ctx.backing_u32(base + XCNT).max(1);
        let xmod = ctx.backing_u32(base + XMOD);
        let ycnt = if two_d {
            ctx.backing_u32(base + 0x14).max(1)
        } else {
            1
        };
        let ymod = ctx.backing_u32(base + YMOD);
        let total = u64::from(xcnt) * u64::from(ycnt);
        let (addr, xc, yc) = if done >= total {
            let end = if two_d {
                let row = (xcnt - 1).wrapping_mul(xmod).wrapping_add(ymod);
                start.wrapping_add(ycnt.wrapping_mul(row))
            } else {
                start.wrapping_add(xcnt.wrapping_mul(xmod))
            };
            (end, 0, 0)
        } else {
            let (y, x) = (
                (done / u64::from(xcnt)) as u32,
                (done % u64::from(xcnt)) as u32,
            );
            let row = (xcnt - 1).wrapping_mul(xmod).wrapping_add(ymod);
            let a = start
                .wrapping_add(y.wrapping_mul(row))
                .wrapping_add(x.wrapping_mul(xmod));
            (a, xcnt - x, ycnt - y)
        };
        ctx.set_backing_u32(base + ADDR_CUR, addr);
        ctx.set_backing_u32(base + XCNT_CUR, xc);
        ctx.set_backing_u32(base + YCNT_CUR, yc);
    }

    /// MDMA0's stream `gen` completes (unit's rules): the bytes move, both channels idle, each
    /// that asked for an interrupt gains `IRQDONE` and raises its source; a channel in a
    /// descriptor flow fetches its next work unit.
    fn mdma0_done(&mut self, ctx: &mut DeviceCtx<'_>, gen: u32) {
        let Some(st) = self.stream0.filter(|_| gen == self.gen0) else {
            return;
        };
        let Some(mdma) = self.mdma0 else {
            return;
        };
        self.stream0 = None;
        let paced = if self.pacing.is_some() {
            crate::mdma::MDMA0_PACED
        } else {
            0
        };
        ctx.notify(mdma, crate::mdma::mdma0_token(st.src, st.dst) | paced);
        let mut next = Vec::new();
        for ch in [st.dst as usize, st.src as usize] {
            let cfg = ctx.backing_u32(reg(ch as u8, CFG));
            Dma::mdma0_position(ctx, ch, u64::MAX);
            self.stat[ch] &= !(0x700 | STAT_FIFOFILL);
            ctx.log_fmt(format_args!("dma{ch} done"));
            if (cfg >> 20) & 3 != 0 {
                self.stat[ch] |= STAT_IRQDONE;
                if let Some(&sid) = self.sid.get(&(ch as u8)) {
                    ctx.notify(self.sec, Request::Raise(sid).encode());
                }
            }
            if let Some(ls) = self.on_done.get(&(ch as u8)) {
                for &(d, t) in ls {
                    ctx.notify(d, t);
                }
            }
            if cfg & 1 != 0 && (cfg >> 12) & 7 >= 4 {
                next.push((ch, cfg));
            }
        }
        // a descriptor flow goes on: the destination first, so it waits for its source
        for (ch, cfg) in next {
            self.mdma0_enable(ctx, mdma, ch, cfg);
        }
    }

    /// `CFG` without EN on MDMA0's channel `ch` (unit's rules): a stream it is part of stops
    /// where it is (a unit's M6: the destination's elements before the stop are written, no
    /// `IRQDONE`; its `FIFOFILL` reads 3, the source's 7).
    fn mdma0_stop(&mut self, ctx: &mut DeviceCtx<'_>, ch: usize) {
        self.stat[ch] &= !0x700;
        let Some(st) = self
            .stream0
            .filter(|s| usize::from(s.src) == ch || usize::from(s.dst) == ch)
        else {
            return;
        };
        self.stream0 = None;
        let dst = st.dst as usize;
        let dcfg = ctx.backing_u32(reg(st.dst, CFG));
        let elem = 1u64 << ((dcfg >> 8) & 7);
        let ns = ctx.now_ns() - st.start_ns;
        let cycles = u128::from(ns) * u128::from(self.cclk_hz) / 1_000_000_000;
        let cycles = u64::try_from(cycles).unwrap_or(u64::MAX);
        let done = (cycles.saturating_sub(MDMA0_START_CYCLES) * 16 / MDMA0_ELEMENT_SIXTEENTHS)
            .min(st.elems.saturating_sub(1));
        if let Some(mdma) = self.mdma0 {
            let bytes = u32::try_from(done * elem).unwrap_or(u32::MAX);
            let scfg = ctx.backing_u32(reg(st.src, CFG));
            let token = crate::mdma::mdma0_token_limited(st.src, st.dst, bytes, scfg, dcfg);
            ctx.notify(mdma, token);
        }
        for c in [st.src as usize, dst] {
            Dma::mdma0_position(ctx, c, done);
        }
        let fifo = if ch == dst { 3 << 16 } else { STAT_FIFOFILL };
        self.stat[ch] = (self.stat[ch] & !STAT_FIFOFILL) | fifo;
        let peer = ch ^ 1;
        if peer == st.src as usize {
            // the source, still enabled, holds a full FIFO
            self.stat[peer] |= STAT_FIFOFILL;
        }
        ctx.log_fmt(format_args!("dma{ch} stopped after {done} elements"));
    }

    fn done(&mut self, ctx: &mut DeviceCtx<'_>, ch: usize, sid: Option<u32>, irq: bool) {
        // HRM Table 19-30: RUN returns to idle; IRQDONE only when an interrupt was issued
        // (CFG.INT, Table 19-26)
        self.stat[ch] &= !0x700;
        if irq {
            self.stat[ch] |= STAT_IRQDONE;
        }
        ctx.log_fmt(format_args!("dma{ch} done"));
        if let Some(sid) = sid {
            ctx.notify(self.sec, Request::Raise(sid).encode());
        }
        if let Some(ls) = self.on_done.get(&(ch as u8)) {
            for &(d, t) in ls {
                ctx.notify(d, t);
            }
        }
    }

    fn deliver_rx(&mut self, ctx: &mut DeviceCtx<'_>, seq: u64) {
        let Some(p) = self.pending_rx.remove(&seq) else {
            return;
        };
        let ch = p.rx_ch as usize;
        ctx.set_dma_channel(ch as u32);
        if self.stat[ch] & 0x700 == 0 {
            self.capture(ctx, Dir::Rx, p.uart, self.pio.is_some(), &p.bytes);
            match self.pio {
                Some(u) => {
                    for &byte in &p.bytes {
                        ctx.notify(u, Pio::Rx { uart: p.uart, byte }.encode());
                    }
                    ctx.log_fmt(format_args!(
                        "uart{} rx {} bytes to rbr",
                        p.uart,
                        p.bytes.len()
                    ));
                }
                None => ctx.log_fmt(format_args!("uart{} rx dropped (dma off)", p.uart)),
            }
            return;
        }
        if self.uart_strict.gate {
            let (ctl, imsk) = Self::uart_regs(ctx, p.uart);
            if ctl & UART_CTL_EN == 0 || imsk & UART_IMSK_ERBFI == 0 {
                self.capture(ctx, Dir::Rx, p.uart, false, &p.bytes);
                ctx.log_fmt(format_args!("uart{} rx dropped (uart off)", p.uart));
                return;
            }
        }
        let base = reg(p.rx_ch, 0);
        let start = ctx.backing_u32(base + ADDRSTART);
        let size = ctx.backing_u32(base + XCNT);
        let mut cur = ctx.backing_u32(base + ADDR_CUR);
        let mut cnt = ctx.backing_u32(base + XCNT_CUR);
        for &b in &p.bytes {
            let _ = ctx.ram_write(cur, &[b]);
            cur = cur.wrapping_add(1);
            cnt = cnt.wrapping_sub(1);
            if cnt == 0 {
                cnt = size;
                cur = start;
            }
        }
        ctx.set_backing_u32(base + ADDR_CUR, cur);
        ctx.set_backing_u32(base + XCNT_CUR, cnt);
        self.capture(ctx, Dir::Rx, p.uart, false, &p.bytes);
        ctx.log_fmt(format_args!("uart{} rx {} bytes", p.uart, p.bytes.len()));
    }
}

impl Device for Dma {
    fn name(&self) -> &str {
        "dma"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(DMA_BASE, CH_STRIDE * CLAIMED_CHANNELS as u32)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let ch = ((addr - DMA_BASE) / CH_STRIDE) as usize;
        if addr & (CH_STRIDE - 1) == STAT {
            let s = self.stat[ch] & !STAT_HELD;
            let s = if self.stat_hardware {
                hardware_stat(s)
            } else {
                s & !STAT_FIFOFILL
            };
            MmrRead::Value(u64::from(s))
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let ch = ((addr - DMA_BASE) / CH_STRIDE) as usize;
        let keeps = write_keeps(addr & (CH_STRIDE - 1));
        let value = match keeps {
            Some(0) => return MmrWrite::Handled,
            Some(k) => value & (u64::from(k) >> (8 * (addr & 3))),
            None => value,
        };
        // the configuration a stopped MDMA0 stream ran with
        let old_cfg = ctx.backing_u32(reg(ch as u8, CFG));
        if keeps.is_some() {
            crate::util::store_backing(ctx, addr, width, value);
        }
        let v = value as u32;
        match addr & (CH_STRIDE - 1) {
            STAT => {
                let err = self.stat[ch] & STAT_IRQERR != 0 && v & STAT_IRQERR != 0;
                // a configuration error stays while the channel is enabled (a unit's M10);
                // clearing IRQERR clears ERRC (M9)
                let sticky = err
                    && self.stat[ch] & STAT_ERRC == 0
                    && ctx.backing_u32(reg(ch as u8, CFG)) & 1 != 0;
                if sticky {
                    self.stat[ch] &= !(v & 5);
                } else {
                    self.stat[ch] &= !(v & 7);
                    if err {
                        self.stat[ch] &= !STAT_ERRC;
                    }
                }
            }
            CFG => {
                if let Some(&listener) = self.paced.get(&(ch as u8)) {
                    if v & 1 != 0 {
                        self.stat[ch] |= STAT_RUN;
                        ctx.log_fmt(format_args!("dma{ch} start {v:x}"));
                        ctx.notify(
                            listener,
                            Paced::Start {
                                ch: ch as u8,
                                cfg: v,
                            }
                            .encode(),
                        );
                    } else {
                        self.stat[ch] &= !0x700;
                        ctx.notify(listener, Paced::Stop { ch: ch as u8 }.encode());
                    }
                } else if v & 1 != 0 {
                    match self.mdma0 {
                        Some(mdma) if MDMA0.contains(&ch) => {
                            // the partner reads both channels' registers from the backing store
                            crate::util::store_backing(ctx, addr, width, value);
                            if self.mdma0_hw {
                                self.mdma0_enable(ctx, mdma, ch, v);
                            } else {
                                self.start_mdma0(ctx, mdma, ch, v);
                            }
                        }
                        _ => self.start(ctx, ch, v),
                    }
                } else if self.mdma0_hw && self.mdma0.is_some() && MDMA0.contains(&ch) {
                    // the stream's bytes and addresses by the configuration it ran with
                    ctx.set_backing_u32(reg(ch as u8, CFG), old_cfg);
                    self.mdma0_stop(ctx, ch);
                    crate::util::store_backing(ctx, addr, width, value);
                } else {
                    self.stat[ch] &= !(0x700 | STAT_HELD);
                }
            }
            _ => {}
        }
        if keeps.is_some() {
            MmrWrite::Handled
        } else {
            MmrWrite::Backing
        }
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        match Token::decode(token) {
            Some(Token::Done { ch, sid, irq }) => self.done(ctx, ch as usize, sid, irq),
            Some(Token::Rx(seq)) => self.deliver_rx(ctx, seq),
            Some(Token::Mdma0Done(gen)) => self.mdma0_done(ctx, gen),
            Some(Token::Inject(i)) => {
                let Some(inj) = self.injects.get(i as usize).cloned() else {
                    return;
                };
                if let Some(ep) = self.endpoints.get_mut(&inj.tx_ch) {
                    let replies = ep.inject(ctx, inj.route, inj.id, &inj.data);
                    self.schedule_replies(ctx, replies);
                }
            }
            None => {}
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        if let Some(Pio::Changed { uart }) = Pio::decode(token) {
            self.uart_changed(ctx, uart);
            return;
        }
        if let Some(Pio::Tx { ch, byte }) = Pio::decode(token) {
            if let Some(u) = uart_of_tx(ch) {
                self.capture(ctx, Dir::Tx, u, true, &[byte]);
            }
            if let Some(ep) = self.endpoints.get_mut(&ch) {
                let replies = ep.tx(ctx, &[byte]);
                self.schedule_replies(ctx, replies);
            }
            return;
        }
        match Paced::decode(token) {
            Some(Paced::Irq { ch }) => {
                let ch = ch as usize;
                self.stat[ch] |= STAT_IRQDONE;
                ctx.log_fmt(format_args!("dma{ch} done"));
                if let Some(&sid) = self.sid.get(&(ch as u8)) {
                    ctx.notify(self.sec, Request::Raise(sid).encode());
                }
                if let Some(ls) = self.on_done.get(&(ch as u8)) {
                    for &(d, t) in ls {
                        ctx.notify(d, t);
                    }
                }
            }
            Some(Paced::Finished { ch }) => self.stat[ch as usize] &= !0x700,
            _ => {}
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        // `DMA2` adds MDMA0's stream under the unit's rules, written once there has been one
        w.write_all(if self.gen0 != 0 { b"DMA2" } else { b"DMA1" })?;
        for &s in &self.stat {
            w.put_u32(s)?;
        }
        w.put_u64(self.rx_seq)?;
        w.put_u32(self.pending_rx.len() as u32)?;
        for (&seq, p) in &self.pending_rx {
            w.put_u64(seq)?;
            w.put_u8(p.uart)?;
            w.put_u8(p.rx_ch)?;
            w.put_bytes(&p.bytes)?;
        }
        w.put_u32(self.endpoints.len() as u32)?;
        for (&ch, ep) in &self.endpoints {
            w.put_u8(ch)?;
            let mut buf = Vec::new();
            ep.snapshot(&mut buf)?;
            w.put_bytes(&buf)?;
        }
        if self.gen0 != 0 {
            w.put_u32(self.gen0)?;
            match self.stream0 {
                None => w.put_u8(0)?,
                Some(st) => {
                    w.put_u8(1)?;
                    w.put_u8(st.src)?;
                    w.put_u8(st.dst)?;
                    w.put_u64(st.start_ns)?;
                    w.put_u64(st.elems)?;
                }
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact(&mut tag)?;
        if &tag != b"DMA1" && &tag != b"DMA2" {
            return Err(cpu_api::snap::invalid("snapshot: bad dma tag".to_string()));
        }
        for s in self.stat.iter_mut() {
            *s = r.get_u32()?;
        }
        self.rx_seq = r.get_u64()?;
        let n = r.get_u32()?;
        self.pending_rx.clear();
        for _ in 0..n {
            let seq = r.get_u64()?;
            let uart = r.get_u8()?;
            let rx_ch = r.get_u8()?;
            let bytes = r.get_bytes(1 << 24)?;
            self.pending_rx
                .insert(seq, PendingRx { uart, rx_ch, bytes });
        }
        let n = r.get_u32()?;
        for _ in 0..n {
            let ch = r.get_u8()?;
            let buf = r.get_bytes(1 << 24)?;
            let Some(ep) = self.endpoints.get_mut(&ch) else {
                return Err(cpu_api::snap::invalid(format!(
                    "dma: no endpoint on channel {ch}"
                )));
            };
            ep.restore(&mut buf.as_slice())?;
        }
        self.gen0 = 0;
        self.stream0 = None;
        if &tag == b"DMA2" {
            self.gen0 = r.get_u32()?;
            if r.get_u8()? != 0 {
                self.stream0 = Some(Stream0 {
                    src: r.get_u8()?,
                    dst: r.get_u8()?,
                    start_ns: r.get_u64()?,
                    elems: r.get_u64()?,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;
    use cpu_api::Bus;

    fn setup() -> (bus::SystemBus, Log, DeviceId, Rc<RefCell<Vec<u8>>>) {
        setup_with(UartStrict::default())
    }

    fn setup_with(strict: UartStrict) -> (bus::SystemBus, Log, DeviceId, Rc<RefCell<Vec<u8>>>) {
        setup_dma(|d| d.set_uart_strict(strict))
    }

    /// The test rig with `f` applied to the channels before they are installed.
    fn setup_dma(
        f: impl FnOnce(&mut Dma),
    ) -> (bus::SystemBus, Log, DeviceId, Rc<RefCell<Vec<u8>>>) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        f(&mut d);
        d.set_sid(10, 0x31);
        d.set_sid(4, 0x26);
        let sink = Rc::new(RefCell::new(Vec::new()));
        d.set_endpoint(10, Box::new(Capture::new(sink.clone(), None)));
        let dma = add(&mut b, d);
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * 0x31, SCTL_SEN_IEN);
        (b, log, dma, sink)
    }

    /// What the registers keep of a write, as a unit's mask pass showed (and Tables 19-26 to
    /// 19-35): `CFG` its fields, `DSCPTR_PRV`/`XCNT_CUR`/`YCNT_CUR` nothing, the rest every bit;
    /// on every channel, MDMA's included.
    #[test]
    fn the_registers_keep_what_a_unit_keeps() {
        let (mut b, _log, _dma, _sink) = setup();
        add(&mut b, crate::mdma::Mdma::new(DeviceId(0)));
        let mut chans: Vec<u32> = (0..CLAIMED_CHANNELS as u8).map(|c| reg(c, 0)).collect();
        chans.extend((18..22u8).map(|c| crate::mdma::reg(c, 0)));
        for base in chans {
            for (off, keeps) in [
                (DSCPTR_NXT, !0),
                (ADDRSTART, !0),
                (XCNT, !0),
                (XMOD, !0),
                (DSCPTR_CUR, !0),
                (DSCPTR_PRV, 0),
                (ADDR_CUR, !0),
                (XCNT_CUR, 0),
                (YCNT_CUR, 0),
            ] {
                w32(&mut b, base + off, 0xffff_ffff);
                assert_eq!(r32(&mut b, base + off), keeps, "{:08x}", base + off);
                w32(&mut b, base + off, 0);
            }
            // CFG without EN: the fields, and a byte write keeps the fields of its lane
            w32(&mut b, base + CFG, 0xffff_fffe);
            assert_eq!(r32(&mut b, base + CFG), 0xd7f7_f77e, "{base:08x}");
            w32(&mut b, base + CFG, 0);
            b.write(base + CFG + 3, cpu_api::Width::B1, 0xff).unwrap();
            assert_eq!(r32(&mut b, base + CFG), 0xd700_0000, "{base:08x}");
            w32(&mut b, base + CFG, 0);
        }
    }

    /// `[strict] uart_baud`: a UART transmit completes when its bytes have left at the line rate.
    #[test]
    fn uart_baud_paces_a_transmit_by_its_length() {
        let (mut b, _log, _dma, _sink) = setup();
        // no strict: 4000 cycles whatever the length
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 7);
        w32(&mut b, reg(10, CFG), 0x10_0005);
        assert_eq!(b.timeline().peek_due(), Some(10_000));
        let (mut b, _log, _dma, _sink) = setup_with(UartStrict {
            baud: true,
            gate: false,
        });
        // 8 data bits, one stop bit, divisor 100 at 16x: 16 us a bit, 160 us a byte
        w32(&mut b, crate::uart::reg(0, crate::uart::CLK), 100);
        w32(&mut b, crate::uart::reg(0, crate::uart::CTL), 0x301);
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 7);
        w32(&mut b, reg(10, CFG), 0x10_0005);
        assert_eq!(b.timeline().peek_due(), Some(7 * 160_000));
        // EDBO, two stop bits, parity: 12 bits of 1 us
        let t0 = b.timeline().now();
        run_events(&mut b, 7 * 160_000);
        w32(&mut b, crate::uart::reg(0, crate::uart::CLK), 1 << 31 | 100);
        w32(&mut b, crate::uart::reg(0, crate::uart::CTL), 0x5301);
        w32(&mut b, reg(10, XCNT), 2);
        w32(&mut b, reg(10, CFG), 0x10_0005);
        let now = b.timeline().now().max(t0);
        assert_eq!(b.timeline().peek_due(), Some(now + 2 * 12_000));
    }

    /// `[strict] uart_gate`: a transmit started without `EN` and `ETBEI` holds until both are set.
    #[test]
    fn uart_gate_holds_a_transmit_until_enabled() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_uart_strict(UartStrict {
            baud: false,
            gate: true,
        });
        let sink = Rc::new(RefCell::new(Vec::new()));
        d.set_endpoint(10, Box::new(Capture::new(sink.clone(), None)));
        let dma = add(&mut b, d);
        let mut u = crate::uart::Uart::with_dma(dma);
        u.set_gate(true);
        add(&mut b, u);
        b.write(0x1180_0100, Width::B4, 0x0403_0201).unwrap();
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 3);
        w32(&mut b, reg(10, CFG), 0x10_0005);
        assert_eq!(model_lines(&log), ["dma10 held (uart0 off)"]);
        assert!(sink.borrow().is_empty(), "nothing moved");
        assert_eq!(
            r32(&mut b, reg(10, STAT)),
            STAT_RUN,
            "runs, the held bit unseen"
        );
        w32(&mut b, crate::uart::reg(0, crate::uart::CTL), 1);
        assert!(sink.borrow().is_empty(), "EN alone: still held");
        w32(
            &mut b,
            crate::uart::reg(0, crate::uart::IMSK_SET),
            UART_IMSK_ETBEI,
        );
        assert_eq!(sink.borrow().as_slice(), &[1, 2, 3]);
        assert_eq!(model_lines(&log), ["dma10 r11800100+3"]);
        assert_eq!(b.timeline().peek_due(), Some(b.timeline().now() + 10_000));
        // already enabled: starts at once; stopped: the held bit goes
        w32(&mut b, reg(10, CFG), 0);
        w32(
            &mut b,
            crate::uart::reg(0, crate::uart::IMSK_CLR),
            UART_IMSK_ETBEI,
        );
        w32(&mut b, reg(10, CFG), 0x10_0005);
        w32(&mut b, reg(10, CFG), 0);
        w32(
            &mut b,
            crate::uart::reg(0, crate::uart::IMSK_SET),
            UART_IMSK_ETBEI,
        );
        assert_eq!(
            sink.borrow().len(),
            3,
            "a stopped held transmit does not start"
        );
    }

    /// A UART TX transfer as the bootloader's `CommUart` issues it: ADDRSTART, XCNT, XMOD,
    /// then CFG with EN, MSIZE 1 byte, an interrupt at the end (`0x100005`).
    #[test]
    fn register_mode_transfer_sends_data_and_completes_with_irq() {
        let (mut b, log, _dma, sink) = setup();
        b.write(0x1180_0100, Width::B4, 0x0403_0201).unwrap();
        b.write(0x1180_0104, Width::B4, 0x0807_0605).unwrap();
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 7);
        w32(&mut b, reg(10, XMOD), 1);
        w32(&mut b, reg(10, STAT), 1);
        w32(&mut b, reg(10, CFG), 0x10_0005);
        assert_eq!(model_lines(&log), ["dma10 r11800100+7"]);
        assert_eq!(sink.borrow().as_slice(), &[1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(r32(&mut b, reg(10, STAT)), STAT_RUN);
        assert_eq!(
            b.timeline().peek_due(),
            Some(10_000),
            "4000 cycles at 400 MHz"
        );
        run_events(&mut b, 10_000);
        assert_eq!(model_lines(&log), ["dma10 done", "sec raise 31"]);
        assert_eq!(r32(&mut b, reg(10, STAT)), STAT_IRQDONE);
        w32(&mut b, reg(10, STAT), 1);
        assert_eq!(r32(&mut b, reg(10, STAT)), 0);
        // XMOD/YMOD are plain registers: the spiboot timestamp survives
        w32(&mut b, reg(9, XMOD), 0x1234_5678);
        w32(&mut b, reg(9, YMOD), 42);
        assert_eq!(r32(&mut b, reg(9, XMOD)), 0x1234_5678);
        assert_eq!(r32(&mut b, reg(9, YMOD)), 42);
        // no interrupt asked for: done raises nothing and sets no IRQDONE
        w32(&mut b, reg(10, CFG), 0x5);
        run_events(&mut b, 30_000);
        assert_eq!(model_lines(&log), ["dma10 r11800100+7", "dma10 done"]);
        assert_eq!(sink.borrow().len(), 14);
    }

    /// `STAT` under both rule sets: the reference's (no bus widths, RUN 1) by default, the
    /// unit's with `set_stat_hardware` (HRM Table 19-30: MBWID 1 and PBWID 2 always, read-only,
    /// RUN 2 while running), at rest, running, done, after the W1C, as an autobuffer ring and as a
    /// held transmit; the model's `STAT` words are the same under both.
    #[test]
    fn stat_reads_the_reference_or_the_hardware_fields() {
        for hw in [false, true] {
            let (mut b, _log, _dma, _sink) = setup_dma(|d| {
                d.set_uart_strict(UartStrict {
                    baud: false,
                    gate: true,
                });
                d.set_stat_hardware(hw);
            });
            let (width, run) = if hw {
                (STAT_BUSWIDTH, STAT_RUN_DATA)
            } else {
                (0, STAT_RUN)
            };
            for ch in 0..CLAIMED_CHANNELS as u8 {
                assert_eq!(
                    r32(&mut b, reg(ch, STAT)),
                    width,
                    "dma{ch} at rest, hw {hw}"
                );
                w32(&mut b, reg(ch, STAT), 0xffff_ffff);
                assert_eq!(r32(&mut b, reg(ch, STAT)), width, "dma{ch} read-only");
            }
            // register mode with an interrupt: running, then done with IRQDONE, then cleared
            w32(&mut b, reg(4, ADDRSTART), 0x1180_0100);
            w32(&mut b, reg(4, XCNT), 4);
            w32(&mut b, reg(4, CFG), 0x10_0005);
            assert_eq!(r32(&mut b, reg(4, STAT)), width | run, "hw {hw}");
            run_events(&mut b, 10_000);
            assert_eq!(r32(&mut b, reg(4, STAT)), width | STAT_IRQDONE);
            w32(&mut b, reg(4, STAT), 1);
            assert_eq!(r32(&mut b, reg(4, STAT)), width);
            // the UART receive ring runs until stopped
            w32(&mut b, reg(11, ADDRSTART), 0x1180_0200);
            w32(&mut b, reg(11, XCNT), 0x40);
            w32(&mut b, reg(11, CFG), 0x1007);
            assert_eq!(r32(&mut b, reg(11, STAT)), width | run);
            w32(&mut b, reg(11, CFG), 0);
            assert_eq!(r32(&mut b, reg(11, STAT)), width);
            // a held transmit (uart_gate) runs; its model-only bit is never read
            w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
            w32(&mut b, reg(10, XCNT), 3);
            w32(&mut b, reg(10, CFG), 0x10_0005);
            assert_eq!(r32(&mut b, reg(10, STAT)), width | run);
        }
        assert_eq!(hardware_stat(STAT_RUN | STAT_IRQDONE | 4), 0x6205);
        assert_eq!(hardware_stat(STAT_RUN_DATA), 0x6200);
        assert_eq!(hardware_stat(0), 0x6000);
    }

    /// HRM Table 19-30 (`DMA_STAT.IRQDONE`): set when the channel "has detected completion
    /// ... and has issued an interrupt"; a program without `CFG.INT` (Table 19-26) issues none.
    #[test]
    fn irqdone_only_when_an_interrupt_was_asked_for() {
        let (mut b, log, _dma, _sink) = setup();
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 4);
        w32(&mut b, reg(10, XMOD), 1);
        w32(&mut b, reg(10, CFG), 0x5);
        run_events(&mut b, 30_000);
        assert_eq!(model_lines(&log), ["dma10 r11800100+4", "dma10 done"]);
        assert_eq!(r32(&mut b, reg(10, STAT)), 0, "idle, no IRQDONE");
    }

    #[test]
    fn descriptor_array_and_list_modes_follow_memory() {
        let (mut b, log, _dma, _sink) = setup();
        // an array of two 4-word descriptors {addr, cfg, xcnt, xmod} at 0x11b000e0: a 12-byte
        // read and a 16-byte write, then a list descriptor chain ending in a stop
        let arr = 0x11b0_00e0u32;
        let words = [
            0x11b0_0080u32,
            0x0003_5021, // array, NDSIZE 3, no irq, more follow
            0xc,
            1,
            0x8800_0000,
            0x0010_0023, // write, irq, stop
            0x10,
            1,
        ];
        for (i, w) in words.iter().enumerate() {
            b.write(arr + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, reg(4, DSCPTR_CUR), arr);
        w32(&mut b, reg(4, CFG), 0x3_5021);
        assert_eq!(model_lines(&log), ["dma4 r11b00080+c w88000000+10"]);
        run_events(&mut b, 10_000);
        assert_eq!(
            model_lines(&log),
            ["dma4 done", "sec raise 26 (masked)"],
            "the source is raised (masked: not enabled)"
        );
        // list mode: {next, addr, cfg, xcnt}
        let l1 = 0x11b0_0200u32;
        let l2 = 0x11b0_0220u32;
        for (i, w) in [l2, 0x1180_0000, 0x0003_4001, 4].iter().enumerate() {
            b.write(l1 + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        for (i, w) in [0u32, 0x1180_0010, 0x0003_0001, 8].iter().enumerate() {
            b.write(l2 + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, reg(5, DSCPTR_NXT), l1);
        w32(&mut b, reg(5, CFG), 0x3_4001);
        assert_eq!(model_lines(&log), ["dma5 r11800000+4 r11800010+8"]);
        // CFG without EN stops a running channel
        assert_eq!(r32(&mut b, reg(5, STAT)), STAT_RUN);
        w32(&mut b, reg(5, CFG), 0);
        assert_eq!(r32(&mut b, reg(5, STAT)), 0);
    }

    #[test]
    fn autobuffer_receive_ring_and_delayed_replies() {
        struct Echo;
        impl DmaEndpoint for Echo {
            fn tx(&mut self, _ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
                vec![Reply {
                    uart: 0,
                    rx_ch: 11,
                    delay_cycles: 20_000,
                    bytes: data.to_vec(),
                }]
            }
            fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_endpoint(10, Box::new(Echo));
        add(&mut b, d);
        // the ring: 8 bytes at 0x11800200
        w32(&mut b, reg(11, ADDRSTART), 0x1180_0200);
        w32(&mut b, reg(11, XMOD), 1);
        w32(&mut b, reg(11, XCNT), 8);
        w32(&mut b, reg(11, CFG), 0x1007);
        assert_eq!(model_lines(&log), ["dma11 autobuffer 11800200+8"]);
        assert_eq!(r32(&mut b, reg(11, STAT)), STAT_RUN);
        assert_eq!(r32(&mut b, reg(11, XCNT_CUR)), 8);
        assert_eq!(r32(&mut b, reg(11, ADDR_CUR)), 0x1180_0200);
        // six bytes out, echoed back 20,000 cycles later, wrapping the ring on the second
        b.write(0x1180_0100, Width::B4, 0x0403_0201).unwrap();
        b.write(0x1180_0104, Width::B4, 0x0807_0605).unwrap();
        w32(&mut b, reg(10, ADDRSTART), 0x1180_0100);
        w32(&mut b, reg(10, XCNT), 6);
        w32(&mut b, reg(10, CFG), 0x5);
        run_events(&mut b, 10_000);
        assert_eq!(model_lines(&log), ["dma10 r11800100+6", "dma10 done"]);
        run_events(&mut b, 50_000);
        assert_eq!(model_lines(&log), ["uart0 rx 6 bytes"]);
        assert_eq!(r32(&mut b, reg(11, ADDR_CUR)), 0x1180_0206);
        assert_eq!(r32(&mut b, reg(11, XCNT_CUR)), 2);
        w32(&mut b, reg(10, CFG), 0x5);
        run_events(&mut b, 110_000);
        assert_eq!(
            model_lines(&log),
            ["dma10 r11800100+6", "dma10 done", "uart0 rx 6 bytes"]
        );
        assert_eq!(r32(&mut b, reg(11, ADDR_CUR)), 0x1180_0204);
        assert_eq!(r32(&mut b, reg(11, XCNT_CUR)), 4);
        assert_eq!(b.memory(0x1180_0200, 8).unwrap(), &[3, 4, 5, 6, 5, 6, 1, 2]);
        // a reply into a stopped ring is dropped
        w32(&mut b, reg(11, CFG), 0);
        w32(&mut b, reg(10, CFG), 0x5);
        run_events(&mut b, 200_000);
        assert_eq!(
            model_lines(&log),
            [
                "dma10 r11800100+6",
                "dma10 done",
                "uart0 rx dropped (dma off)"
            ]
        );
    }

    /// A memory-write transfer (CFG.WNR) is filled by the channel's endpoint (`DmaEndpoint::rx`:
    /// the SPI bridge stand-in supplies the slave's reply on DMA5); without an endpoint nothing
    /// arrives and memory is unchanged, the reference's `brSpiDma`/`dmaStart`.
    #[test]
    fn memory_write_transfer_is_filled_by_the_endpoint() {
        struct Fill;
        impl DmaEndpoint for Fill {
            fn tx(&mut self, _ctx: &mut DeviceCtx<'_>, _data: &[u8]) -> Vec<Reply> {
                Vec::new()
            }
            fn rx(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, bytes: u32) {
                let d: Vec<u8> = (0..bytes).map(|i| 0xa0 + i as u8).collect();
                ctx.ram_write(addr, &d).unwrap();
            }
            fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        d.set_endpoint(5, Box::new(Fill));
        add(&mut b, d);
        for ch in [5u8, 6] {
            w32(
                &mut b,
                reg(ch, ADDRSTART),
                0x1180_0300 + 0x10 * u32::from(ch),
            );
            w32(&mut b, reg(ch, XMOD), 1);
            w32(&mut b, reg(ch, XCNT), 4);
            w32(&mut b, reg(ch, CFG), 0x3);
        }
        run_events(&mut b, 1_000_000);
        assert_eq!(
            model_lines(&log),
            [
                "dma5 w11800350+4",
                "dma6 w11800360+4",
                "dma5 done",
                "dma6 done"
            ]
        );
        assert_eq!(b.memory(0x1180_0350, 4).unwrap(), &[0xa0, 0xa1, 0xa2, 0xa3]);
        assert_eq!(b.memory(0x1180_0360, 4).unwrap(), &[0, 0, 0, 0]);
    }

    #[test]
    fn tokens_round_trip() {
        for t in [
            Token::Done {
                ch: 21,
                sid: Some(0),
                irq: true,
            },
            Token::Done {
                ch: 4,
                sid: None,
                irq: false,
            },
            Token::Rx(12345),
            Token::Inject(7),
        ] {
            assert_eq!(Token::decode(t.encode()), Some(t));
        }
        assert_eq!(Token::decode(5), None);
    }
}
