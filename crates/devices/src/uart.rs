//! UART0 and UART1 (the PSoC and the Nordic links), and the scriptable serial peer that
//! answers the bootloader's teserial frames (the reference boot emulator's `uart_peer` and
//! `inject`).
//!
//! HRM: "UART Port Controller (UART)", chapter 25, checked (review D). `UART<n>` at
//! `0x2005f000 + 0x400 n` (Tables A-75/A-76) with `CTL` `0x04`, `STAT` `0x08` (bit 5 THRE, bit
//! 7 TEMT; reset `0xa0`), `SCR` `0x0c`, `CLK` `0x10`, `IMSK` `0x14`, `IMSK_SET` `0x18`,
//! `IMSK_CLR` `0x1c`, `RBR` `0x20`, `THR` `0x24`, `TAIP` `0x28`, `TSR` `0x2c`, `RSR` `0x30`,
//! `TXCNT` `0x34`, `RXCNT` `0x38`. `STAT` writes clear the flags written (W1C, Table 25-17);
//! `IMSK_SET`/`IMSK_CLR` set and clear `IMSK`, and all three read it (p. 1065). Sources (Table
//! 8-2): UART0 status `0x30`, TX/RX DMA `0x31`/`0x32`; UART1 `0x33`, `0x34`/`0x35`.
//!
//! The other registers read back what was written (the reference models no UART register). The
//! factory data path is the DMA's: the bootloader and the OS send through DMA10/12
//! (`CommUart`) and receive through the autobuffer rings
//! of DMA11/13, so the peer is a [`DmaEndpoint`] the DMA model owns for the TX channel, and
//! its replies land in the RX ring.
//!
//! **The register (core, "PIO") data path** (for a bootloader that drives the UART by registers;
//! HRM §"UART Operating Modes", p. 1045: "In core mode, the processor core moves data to and from
//! the UART. A write to the UART_THR register initiates the transmit operation"):
//!
//! - **`THR`** (`0x24`, Table 25-19, p. 1083): a write sends its low 8 bits at once to the same
//!   peer the TX DMA channel feeds ([`crate::dma::Pio::Tx`] to the DMA model, which owns the
//!   endpoint; the peer's replies are scheduled exactly as a DMA send's). `THR` reads back the
//!   byte written. `TAIP` is not modelled.
//! - **`STAT`** (`0x08`, Figure 25-20 and Table 25-17, pp. 1077–1081): reads the model.
//!   `THRE` (bit 5, p. 1079: cleared by a `THR` write, set again when `THR` is empty) and
//!   `TEMT` (bit 7, p. 1079: `THR` and `TSR` empty) are always set, because the byte leaves at
//!   once, which is also the reset value `0xa0` (p. 1077); `TFI` (bit 8, p. 1079, the sticky
//!   `TEMT` 0→1) is set by each `THR` write, so it is set by the time software can look;
//!   `DR` (bit 0, p. 1081: data in `RBR`, cleared by reading it) is set while reply bytes are
//!   in the receive buffer; `RFCS` (bit 17, p. 1077) while the buffer holds four characters or
//!   more, seven with `CTL.RFIT` (bit 29, Table 25-9, p. 1060, whose field enumeration this
//!   follows; the prose there and on p. 1054 also speaks of "two" and "four"). The W1C flags
//!   (`OE`, `PE`, `FE`, `BI`, `TFI`, `ASTKY`, `SCTS`) are kept in the backing store and a write
//!   clears the ones written, as before; `TFI` and `OE` are the ones the model sets. With the
//!   `STAT` model the [`crate::defaults`] `read_or` of `0xa0` is redundant: it gives the same
//!   bits. `CTS` (bit 16) reads set while the UART is enabled with `FCPOL` clear, and `SCTS`
//!   latches when a `CTL` write enables it so (`cts`, measured).
//! - **The receive buffer** (pp. 1046 and 1054): a reply that lands while the UART's RX DMA
//!   ring is not running ([`crate::dma::Pio::Rx`]; `uart<n> rx <k> bytes to rbr`) goes onto the
//!   line, and its characters complete one character time apart (`CLK`'s divisor and `EDBO`,
//!   `CTL`'s word length and parity, one stop bit; [`DEFAULT_CHAR_NS`], 1 Mbaud 8N1, while
//!   the divisor is 0). With the line idle the first completes at once, when the whole reply
//!   used to land. A completed character enters the 9-stage buffer ([`RX_DEPTH`]: `RBR` and
//!   the 8-deep FIFO); with the buffer full it is lost (it was in `RSR`), the nine held are
//!   kept, and `OE` latches until software writes 1 to it (Table 25-17, p. 1081). Nothing is
//!   logged, so the log of a run whose guest never reads `RBR` is unchanged. A reader that
//!   keeps up sees the bytes as before, paced at the line rate.
//! - **`RBR`** (`0x20`, Table 25-13, p. 1073): each read takes the next character from the
//!   buffer. With the buffer empty it returns the last byte read (0 before any), with `DR`
//!   clear. While a ring runs the ring keeps the bytes, as before, so the factory path (which
//!   never reads `RBR` or `STAT` nor writes `THR`, both the reference runs' `mmr.log`) is
//!   unchanged.
//! - **The status interrupt** (p. 1054), when the board gives the UART its SEC
//!   ([`Uart::set_sec`]): source [`status_sid`] is raised when its request rises, the request
//!   being a line error (`OE`; `PE`, `FE` and `BI` are never set) under `IMSK.ELSI`, or `RFCS`
//!   under `IMSK.ERFCI`. It falls when `OE` is cleared or the buffer drains below the
//!   threshold.
//!
//! Simplifications, against the HRM: after an overrun, characters are accepted again as soon
//! as the buffer has room, though `OE` stays set (p. 1081 says the buffer is protected "until
//! the UART_STAT.OE bit is cleared by software"; read here as protection from being
//! overwritten, which only a full buffer risks). The `OE` table entry's "stop bit of the sixth
//! data word" is taken to be a slip for the ninth of p. 1046. Characters on the line or in the
//! buffer stay there when a ring starts later. `CTL.EN` does not gate the path (with
//! `[strict] uart_gate` it gates the DMA path, `crate::dma::UartStrict`). The other status
//! interrupts (`ETFI`, `EDSSI`, `EAWI`, `ERXS`/`ETXS` redirection) and the RX and TX
//! interrupts are not raised. The receivers are the device's snapshot (`UAR2`; `UAR1`, from
//! before the buffer had a depth, still restores); in the reset state it writes nothing, which
//! is also the snapshot of the device before the register path, so the factory path's
//! snapshots are unchanged.
//!
//! The peer, from the reference's source, lines 600–689 and the firmware's observed framing:
//!
//! - **Framing** (teserial): `{route, seq, id, len, data..., crc8}`, COBS-encoded, `00`
//!   delimited. The CRC-8 uses the image's own 256-entry table, read from RAM at a configured
//!   address when first needed (`// observed:` the table at `0x11900280` in the bootloader;
//!   it is not embedded here).
//! - The TX bytes are split into frames at the delimiters; a frame whose id has a **rule**
//!   gets a reply `delay` cycles later: route with the nibbles swapped (a `serial_request`
//!   from reply slot `8 + n`, route `0x(8+n)4`, is answered on `0x4(8+n)`), seq 0, the rule's
//!   id (default the request's) and data. Logged `uart<n> peer frame <route> <id> +<len>`
//!   when queued, `uart<n> rx <k> bytes` when it lands.
//! - An **injected** frame is an unsolicited message (a key bitmap) sent at a moment the
//!   board chooses, with the same route swap.

use crate::dma::{DmaEndpoint, Pio, Reply};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};

/// UART0's base; UART `n` is at `UART_BASE + 0x400 n`.
pub const UART_BASE: u32 = 0x2005_f000;
/// Bytes between the blocks.
pub const UART_STRIDE: u32 = 0x400;
/// `UART_STAT`.
pub const STAT: u32 = 0x08;
/// `UART_IMSK`.
pub const IMSK: u32 = 0x14;
/// `UART_IMSK_SET`.
pub const IMSK_SET: u32 = 0x18;
/// `UART_IMSK_CLR`.
pub const IMSK_CLR: u32 = 0x1c;
/// `UART_RBR`.
pub const RBR: u32 = 0x20;
/// `UART_THR`.
pub const THR: u32 = 0x24;
/// `STAT.DR`: data is ready in `RBR`.
pub const STAT_DR: u32 = 0x1;
/// `STAT.THRE`: the transmit holding register is empty.
pub const STAT_THRE: u32 = 0x20;
/// `STAT.TEMT`: the transmitter is empty.
pub const STAT_TEMT: u32 = 0x80;
/// `STAT.TFI`: the transmission finished (sticky `TEMT`, W1C).
pub const STAT_TFI: u32 = 0x100;
/// `STAT.OE`: a character arrived with the receive buffer full (sticky, W1C; Table 25-17,
/// p. 1081).
pub const STAT_OE: u32 = 0x2;
/// `STAT`'s line status errors `OE`, `PE`, `FE`, `BI` (bits 1–4), which request the status
/// interrupt under `IMSK.ELSI` (p. 1054).
pub const STAT_LINE_ERRORS: u32 = 0x1e;
/// `STAT.RFCS`: the receive buffer holds at least the `CTL.RFIT` threshold (bit 17, read-only,
/// Table 25-17, p. 1077).
pub const STAT_RFCS: u32 = 1 << 17;
/// `STAT.SCTS`: `CTS` rose (sticky, W1C; bit 12, Table 25-17).
pub const STAT_SCTS: u32 = 1 << 12;
/// `STAT.CTS`: clear to send (bit 16, read-only, Table 25-17).
pub const STAT_CTS: u32 = 1 << 16;
/// `CTL.EN`: the UART's clock (bit 0, Table 25-9).
pub const CTL_EN: u32 = 1;
/// `CTL.FCPOL`: active-high `CTS`/`RTS` (bit 22, Table 25-9).
pub const CTL_FCPOL: u32 = 1 << 22;
/// `CTL.RFIT`: the `RFCS` threshold is seven words rather than four (bit 29, Table 25-9,
/// p. 1060).
pub const CTL_RFIT: u32 = 1 << 29;
/// `IMSK.ELSI`: the line status interrupt (bit 2, Table 25-10, p. 1068).
pub const IMSK_ELSI: u32 = 0x4;
/// `IMSK.ERFCI`: the receive FIFO count interrupt (bit 6, Table 25-10, p. 1067).
pub const IMSK_ERFCI: u32 = 0x40;
/// The receive buffer's depth: `RBR` and the 8-deep receive FIFO, "a 9-stage receive buffer"
/// (HRM p. 1046). The shift register `RSR` is not a stage: its character is the one lost on an
/// overrun.
pub const RX_DEPTH: usize = 9;
/// The time one received character takes on the line while `UART_CLK`'s divisor is 0
/// (unprogrammed): ten bits (8N1) at 1 Mbaud, the PSoC and Nordic links' rate.
pub const DEFAULT_CHAR_NS: u64 = 10_000;
/// The SEC source of UART `n`'s status interrupt (Table 8-2: `0x30`, `0x33`).
pub const fn status_sid(n: u8) -> u32 {
    0x30 + 3 * n as u32
}
/// The TX DMA channel of UART `n`.
pub const fn tx_dma(n: u8) -> u8 {
    10 + 2 * n
}
/// The RX DMA channel of UART `n`.
pub const fn rx_dma(n: u8) -> u8 {
    11 + 2 * n
}
/// The address of `reg` on UART `n`.
pub const fn reg(n: u8, reg: u32) -> u32 {
    UART_BASE + UART_STRIDE * n as u32 + reg
}
/// The reference's default reply delay, core cycles.
pub const DEFAULT_DELAY_CYCLES: u64 = 20_000;
/// Where the bootloader keeps its CRC-8 table.
pub const DEFAULT_CRC_TABLE_ADDR: u32 = 0x1190_0280;

/// One UART's receive side on the register path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Receiver {
    /// The 9-stage receive buffer (`RBR` first), at most [`RX_DEPTH`] characters.
    buf: VecDeque<u8>,
    /// Characters the peer has sent that are still on the line, landing one per character
    /// time.
    line: VecDeque<u8>,
    /// The last character read from `RBR`.
    rbr: u8,
    /// When the next character from `line` lands (its event is scheduled for then).
    due: Option<u64>,
    /// When the last character landed, so the next waits a character time after it.
    last: Option<u64>,
    /// The status interrupt request's level as last raised.
    irq: bool,
}

impl Receiver {
    fn is_reset(&self) -> bool {
        *self == Receiver::default()
    }
}

/// The two UART register blocks.
#[derive(Default)]
pub struct Uart {
    dma: Option<DeviceId>,
    rx: [Receiver; 2],
    /// Tell the DMA model of every `CTL`/`IMSK` write (`crate::dma::UartStrict::gate`).
    gate: bool,
    /// The SEC the status interrupts go to ([`Uart::set_sec`]).
    sec: Option<DeviceId>,
}

/// The event token for UART `n`'s next character landing at `due` ns.
fn land_token(n: usize, due: u64) -> u64 {
    ((n as u64) << 62) | (due & ((1 << 62) - 1))
}

impl Uart {
    /// The blocks with no register data path: `THR` writes go nowhere.
    pub fn new() -> Uart {
        Uart::default()
    }

    /// The blocks with the register data path through the DMA model `dma`, which owns the
    /// peers (wire the other direction with [`crate::dma::Dma::set_pio`]).
    pub fn with_dma(dma: DeviceId) -> Uart {
        Uart {
            dma: Some(dma),
            ..Uart::default()
        }
    }

    /// Tell the DMA model of every `CTL` and `IMSK` write, so a transmit held for `EN` and
    /// `ETBEI` starts when they are set (`crate::dma::UartStrict::gate`).
    pub fn set_gate(&mut self, on: bool) {
        self.gate = on;
    }

    /// Raise the status interrupts ([`status_sid`]) on `sec`: the line status interrupt
    /// (`OE`, under `IMSK.ELSI`) and the receive FIFO count interrupt (`RFCS`, under
    /// `IMSK.ERFCI`), HRM p. 1054. Without it no UART interrupt is raised.
    pub fn set_sec(&mut self, sec: DeviceId) {
        self.sec = Some(sec);
    }

    /// The time one character takes at UART `n`'s line rate: a start bit, `5 + WLS` data
    /// bits, `PEN`'s parity bit and one stop bit (the receiver checks one stop bit only,
    /// p. 1046), each `divisor × 16^(1-EDBO)` SCLK0 cycles (HRM "Bit Rate Generation";
    /// `UART_CTL`, Table 25-9). [`DEFAULT_CHAR_NS`] while the divisor is 0.
    fn char_ns(ctx: &DeviceCtx<'_>, n: usize) -> u64 {
        let clk = ctx.backing_u32(reg(n as u8, CLK));
        let div = u64::from(clk & 0xffff);
        if div == 0 {
            return DEFAULT_CHAR_NS;
        }
        let ctl = ctx.backing_u32(reg(n as u8, CTL));
        let bits = 1 + 5 + u64::from((ctl >> 8) & 3) + u64::from((ctl >> 14) & 1) + 1;
        let per_bit = if clk >> 31 != 0 { 1 } else { 16 };
        let num = u128::from(bits * div * per_bit) * 1_000_000_000;
        ((num / u128::from(crate::dma::DEFAULT_SCLK0_HZ)) as u64).max(1)
    }

    /// Whether UART `n`'s buffer holds at least the `CTL.RFIT` threshold (`STAT.RFCS`, Table
    /// 25-17: four entries, or seven with `RFIT`).
    fn rfcs(&self, ctx: &DeviceCtx<'_>, n: usize) -> bool {
        let rfit = ctx.backing_u32(reg(n as u8, CTL)) & CTL_RFIT != 0;
        self.rx[n].buf.len() >= if rfit { 7 } else { 4 }
    }

    /// Re-evaluate UART `n`'s status interrupt request and raise it on a rising edge (HRM
    /// p. 1054: asserted while a line error is set under `ELSI` or `RFCS` under `ERFCI`;
    /// it deasserts once the errors are cleared by W1C or the buffer drains below the
    /// threshold).
    fn update_irq(&mut self, ctx: &mut DeviceCtx<'_>, n: usize) {
        let Some(sec) = self.sec else {
            return;
        };
        let stat = ctx.backing_u32(reg(n as u8, STAT));
        let imsk = ctx.backing_u32(reg(n as u8, IMSK));
        let level = (stat & STAT_LINE_ERRORS != 0 && imsk & IMSK_ELSI != 0)
            || (imsk & IMSK_ERFCI != 0 && self.rfcs(ctx, n));
        if level && !self.rx[n].irq {
            ctx.notify(
                sec,
                crate::sec::Request::RaiseIfNotPending(status_sid(n as u8)).encode(),
            );
        }
        self.rx[n].irq = level;
    }

    /// The next character on UART `n`'s line has its stop bit: it moves into the receive
    /// buffer, or with the buffer full is lost and latches `OE` (HRM p. 1046: "If the stop bit
    /// of the ninth word is received before software reads the UART_RBR register, an overrun
    /// error is reported. Overruns protect data in the UART_RBR register and the receive FIFO
    /// from being overwritten"; the `RSR` character is destroyed; Table 25-17, p. 1081: `OE`
    /// sticky, W1C). The one after it is scheduled a character time later.
    fn land(&mut self, ctx: &mut DeviceCtx<'_>, n: usize) {
        let now = ctx.now_ns();
        let rx = &mut self.rx[n];
        rx.due = None;
        let Some(byte) = rx.line.pop_front() else {
            return;
        };
        rx.last = Some(now);
        if rx.buf.len() < RX_DEPTH {
            rx.buf.push_back(byte);
        } else {
            let at = reg(n as u8, STAT);
            ctx.set_backing_u32(at, ctx.backing_u32(at) | STAT_OE);
        }
        if !rx.line.is_empty() {
            let due = now + Uart::char_ns(ctx, n);
            self.rx[n].due = Some(due);
            ctx.schedule_at(due, land_token(n, due));
        }
        self.update_irq(ctx, n);
    }
}

/// `UART_CTL`.
pub const CTL: u32 = 0x04;
/// `UART_CLK`.
pub const CLK: u32 = 0x10;

/// Whether `STAT.CTS` reads set under `CTL` = `ctl`. `// observed:` a unit's master reads
/// `CTS` and `SCTS` set on both UARTs while they are enabled (`CTL` 0x301 and 0x18000301,
/// `ACTS` and `FCPOL` clear), and the slave, whose UARTs stay disabled, reads neither. Taken
/// as the `CTS` input low (no pin carries the function on this board) read through the
/// active-low polarity once the UART is enabled; the HRM gives the bit only with `ACTS`
/// (Table 25-9) and a reset value of 0 (Figure 25-20).
fn cts(ctl: u32) -> bool {
    ctl & CTL_EN != 0 && ctl & CTL_FCPOL == 0
}

impl Device for Uart {
    fn name(&self) -> &str {
        "uart"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(reg(0, 0), 0x100), Range::new(reg(1, 0), 0x100)]
    }

    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {
        // a landing event still on the timeline no longer matches `due` and is ignored
        self.rx = Default::default();
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let base = addr & !(UART_STRIDE - 1);
        let n = ((base - UART_BASE) / UART_STRIDE) as usize;
        match addr - base {
            // HRM Table 25-17: THRE and TEMT, the byte left at once; DR, characters in the
            // buffer; RFCS, the buffer at the RFIT threshold
            STAT => {
                let flags =
                    ctx.backing_u32(base + STAT) & !(STAT_DR | STAT_THRE | STAT_TEMT | STAT_RFCS);
                let dr = if self.rx[n].buf.is_empty() {
                    0
                } else {
                    STAT_DR
                };
                let rfcs = if self.rfcs(ctx, n) { STAT_RFCS } else { 0 };
                let cts = if cts(ctx.backing_u32(base + CTL)) {
                    STAT_CTS
                } else {
                    0
                };
                MmrRead::Value(u64::from(flags | STAT_THRE | STAT_TEMT | dr | rfcs | cts))
            }
            // HRM Table 25-13 and p. 1081: a read takes the byte and clears DR
            RBR => {
                if let Some(b) = self.rx[n].buf.pop_front() {
                    self.rx[n].rbr = b;
                    self.update_irq(ctx, n);
                }
                MmrRead::Value(u64::from(self.rx[n].rbr))
            }
            // HRM p. 1065: reads of either alias return the enabled bits
            IMSK_SET | IMSK_CLR => MmrRead::Value(u64::from(ctx.backing_u32(base + IMSK))),
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let base = addr & !(UART_STRIDE - 1);
        let n = ((base - UART_BASE) / UART_STRIDE) as u8;
        let v = value as u32;
        if addr - base == CTL && width == Width::B4 && !cts(ctx.backing_u32(addr)) && cts(v) {
            // CTS rose: SCTS latches (Table 25-17)
            ctx.set_backing_u32(base + STAT, ctx.backing_u32(base + STAT) | STAT_SCTS);
        }
        if let (true, Some(dma), CTL | IMSK | IMSK_SET | IMSK_CLR) =
            (self.gate, self.dma, addr - base)
        {
            // stored first: the DMA model reads them when it hears of the change
            match addr - base {
                IMSK_SET => ctx.set_backing_u32(base + IMSK, ctx.backing_u32(base + IMSK) | v),
                IMSK_CLR => ctx.set_backing_u32(base + IMSK, ctx.backing_u32(base + IMSK) & !v),
                _ => crate::util::store_backing(ctx, addr, width, value),
            }
            ctx.notify(dma, Pio::Changed { uart: n }.encode());
            self.update_irq(ctx, usize::from(n));
            return MmrWrite::Handled;
        }
        if let (Some(_), CTL | IMSK) = (self.sec, addr - base) {
            // stored first: RFIT and the masks decide the status interrupt
            crate::util::store_backing(ctx, addr, width, value);
            self.update_irq(ctx, usize::from(n));
            return MmrWrite::Handled;
        }
        let (at, new) = match addr - base {
            // HRM Table 25-17: the writable STAT flags are W1C, the rest read-only
            STAT => (base + STAT, ctx.backing_u32(base + STAT) & !v),
            IMSK_SET => (base + IMSK, ctx.backing_u32(base + IMSK) | v),
            IMSK_CLR => (base + IMSK, ctx.backing_u32(base + IMSK) & !v),
            // HRM p. 1045, Table 25-19: the byte goes to the peer; TEMT rises again (TFI)
            THR => {
                let byte = v as u8;
                if let Some(dma) = self.dma {
                    ctx.notify(
                        dma,
                        Pio::Tx {
                            ch: tx_dma(n),
                            byte,
                        }
                        .encode(),
                    );
                }
                let stat = ctx.backing_u32(base + STAT);
                ctx.set_backing_u32(base + STAT, stat | STAT_TFI);
                (base + THR, u32::from(byte))
            }
            _ => return MmrWrite::Backing,
        };
        ctx.set_backing_u32(at, new);
        if let STAT | IMSK_SET | IMSK_CLR = addr - base {
            // a W1C of OE, or a mask, may change the status interrupt request
            self.update_irq(ctx, usize::from(n));
        }
        MmrWrite::Handled
    }

    /// A character from the peer ([`crate::dma::Pio::Rx`]) goes onto the line. With the line
    /// idle the first lands at once (when the whole reply used to), the rest one character
    /// time apart.
    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        let Some(Pio::Rx { uart, byte }) = Pio::decode(token) else {
            return;
        };
        let n = usize::from(uart);
        let Some(rx) = self.rx.get_mut(n) else {
            return;
        };
        rx.line.push_back(byte);
        if rx.due.is_some() {
            return;
        }
        let now = ctx.now_ns();
        let at = match rx.last {
            Some(last) => now.max(last + Uart::char_ns(ctx, n)),
            None => now,
        };
        if at <= now {
            self.land(ctx, n);
        } else {
            self.rx[n].due = Some(at);
            ctx.schedule_at(at, land_token(n, at));
        }
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let n = (token >> 62) as usize;
        let due = token & ((1 << 62) - 1);
        if self.rx.get(n).is_some_and(|rx| rx.due == Some(due)) {
            self.land(ctx, n);
        }
    }

    /// Nothing while the register path is in its reset state, which is also what a snapshot
    /// from before the register path holds, so a run that never uses it (the factory path)
    /// snapshots as before; otherwise `UAR2` and per UART the last byte read, the buffer, the
    /// line, the next and last landing times (`u64::MAX` for none) and the interrupt level.
    /// A `UAR1` snapshot (before the buffer had a depth: the last byte read and the queue)
    /// restores with its queue as the buffer.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        if self.rx.iter().all(Receiver::is_reset) {
            return Ok(());
        }
        w.write_all(b"UAR2")?;
        for rx in &self.rx {
            w.put_u8(rx.rbr)?;
            w.put_bytes(&rx.buf.iter().copied().collect::<Vec<u8>>())?;
            w.put_bytes(&rx.line.iter().copied().collect::<Vec<u8>>())?;
            w.put_u64(rx.due.unwrap_or(u64::MAX))?;
            w.put_u64(rx.last.unwrap_or(u64::MAX))?;
            w.put_u8(u8::from(rx.irq))?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut buf = Vec::new();
        r.read_to_end(&mut buf)?;
        self.rx = Default::default();
        if buf.is_empty() {
            return Ok(());
        }
        let r = &mut buf.as_slice();
        let v2 = r.starts_with(b"UAR2");
        r.expect_tag(if v2 { b"UAR2" } else { b"UAR1" }, "uart")?;
        let time = |t: u64| (t != u64::MAX).then_some(t);
        for rx in &mut self.rx {
            rx.rbr = r.get_u8()?;
            rx.buf = r.get_bytes(1 << 24)?.into();
            if v2 {
                rx.line = r.get_bytes(1 << 24)?.into();
                rx.due = time(r.get_u64()?);
                rx.last = time(r.get_u64()?);
                rx.irq = r.get_u8()? != 0;
            }
        }
        if !r.is_empty() {
            return Err(cpu_api::snap::invalid("uart: trailing snapshot bytes"));
        }
        Ok(())
    }
}

/// A reply rule: what a request with a given id is answered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The reply's id.
    pub id: u8,
    /// The reply's payload.
    pub data: Vec<u8>,
}

/// The serial peer on one UART.
pub struct UartPeer {
    uart: u8,
    rules: BTreeMap<u8, Rule>,
    delay_cycles: u64,
    crc_table_addr: u32,
    crc_table: Option<Vec<u8>>,
    acc: Vec<u8>,
}

impl UartPeer {
    /// A peer on UART `uart` with no rules and the default delay.
    pub fn new(uart: u8) -> UartPeer {
        UartPeer {
            uart,
            rules: BTreeMap::new(),
            delay_cycles: DEFAULT_DELAY_CYCLES,
            crc_table_addr: DEFAULT_CRC_TABLE_ADDR,
            crc_table: None,
            acc: Vec::new(),
        }
    }

    /// Answer requests with id `request_id` by `rule`.
    pub fn add_rule(&mut self, request_id: u8, rule: Rule) {
        self.rules.insert(request_id, rule);
    }

    /// Reply delay in core cycles.
    pub fn set_delay_cycles(&mut self, cycles: u64) {
        self.delay_cycles = cycles;
    }

    /// Where the CRC-8 table lives in the guest's memory.
    pub fn set_crc_table_addr(&mut self, addr: u32) {
        self.crc_table_addr = addr;
    }

    /// COBS decode up to the first delimiter (the reference's `cobsDecode`).
    pub fn cobs_decode(f: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        let mut i = 0usize;
        while i < f.len() {
            let c = f[i] as usize;
            if c == 0 {
                break;
            }
            for k in 1..c {
                if i + k < f.len() {
                    d.push(f[i + k]);
                }
            }
            i += c;
            if i < f.len() {
                d.push(0);
            }
        }
        d
    }

    /// COBS encode and add the delimiter (the reference's `teFrame`, second half).
    pub fn cobs_encode(raw: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        let mut blk = Vec::new();
        let mut code = 1u8;
        for &b in raw {
            if b == 0 {
                o.push(code);
                o.extend_from_slice(&blk);
                blk.clear();
                code = 1;
            } else {
                blk.push(b);
                code += 1;
            }
        }
        o.push(code);
        o.extend_from_slice(&blk);
        o.push(0);
        o
    }

    fn table(&mut self, ctx: &DeviceCtx<'_>) -> &[u8] {
        if self.crc_table.is_none() {
            let mut t = vec![0u8; 256];
            if ctx.ram_peek(self.crc_table_addr, &mut t).is_err() {
                t.fill(0);
            }
            self.crc_table = Some(t);
        }
        self.crc_table.as_deref().unwrap_or(&[])
    }

    /// A teserial frame: header, payload, CRC-8 over all but the CRC, COBS and delimiter.
    pub fn frame(
        &mut self,
        ctx: &DeviceCtx<'_>,
        route: u8,
        seq: u8,
        id: u8,
        data: &[u8],
    ) -> Vec<u8> {
        let mut raw = Vec::with_capacity(data.len() + 5);
        raw.extend_from_slice(&[route, seq, id, data.len() as u8]);
        raw.extend_from_slice(data);
        let table = self.table(ctx);
        let mut crc = 0u8;
        for &b in &raw {
            crc = table.get(usize::from(crc ^ b)).copied().unwrap_or(0);
        }
        raw.push(crc);
        UartPeer::cobs_encode(&raw)
    }

    fn send(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Reply {
        let bytes = self.frame(ctx, route, 0, id, data);
        ctx.log_fmt(format_args!(
            "uart{} peer frame {route:02x} {id:02x} +{}",
            self.uart,
            data.len()
        ));
        Reply {
            uart: self.uart,
            rx_ch: rx_dma(self.uart),
            delay_cycles: self.delay_cycles,
            bytes,
        }
    }

    const fn swap(route: u8) -> u8 {
        route.rotate_right(4)
    }
}

impl DmaEndpoint for UartPeer {
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        let mut out = Vec::new();
        for &b in data {
            if b != 0 {
                self.acc.push(b);
                continue;
            }
            let f = UartPeer::cobs_decode(&self.acc);
            self.acc.clear();
            if f.len() < 5 {
                continue;
            }
            let (route, id) = (f[0], f[2]);
            let Some(rule) = self.rules.get(&id).cloned() else {
                continue;
            };
            out.push(self.send(ctx, UartPeer::swap(route), rule.id, &rule.data));
        }
        out
    }

    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        vec![self.send(ctx, UartPeer::swap(route), id, data)]
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"UPER")?;
        w.put_bytes(&self.acc)?;
        match &self.crc_table {
            Some(t) => {
                w.put_u8(1)?;
                w.put_bytes(t)
            }
            None => w.put_u8(0),
        }
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"UPER", "uart peer")?;
        self.acc = r.get_bytes(1 << 20)?;
        self.crc_table = if r.get_u8()? != 0 {
            Some(r.get_bytes(256)?)
        } else {
            None
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::{self, Dma};
    use crate::sec::Sec;
    use crate::testutil::*;
    use cpu_api::Bus;

    /// The standard CRC-8 (polynomial 0x07) table, for the test only; the model reads
    /// whatever the guest's table is.
    fn crc8_table() -> Vec<u8> {
        (0..256u32)
            .map(|i| {
                let mut c = i as u8;
                for _ in 0..8 {
                    c = if c & 0x80 != 0 {
                        (c << 1) ^ 0x07
                    } else {
                        c << 1
                    };
                }
                c
            })
            .collect()
    }

    /// HRM Table 25-17 (`UART_STAT`): the flags written are W1C (or read-only), never
    /// stored; p. 1065 (`UART_IMSK`): `IMSK_SET`/`IMSK_CLR` set and clear one mask, and
    /// reads of any of the three return it.
    #[test]
    fn stat_is_w1c_and_imsk_aliases_share_one_mask() {
        let (mut b, _log) = bus();
        add(&mut b, Uart::new());
        // the bootloader's `w 2005f008/4=171e` (mmr.log line 5150183): no flag is stored, and
        // the read-only THRE and TEMT keep their reset value (Figure 25-20, p. 1077)
        w32(&mut b, reg(0, STAT), 0x171e);
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT);
        w32(&mut b, reg(1, IMSK_SET), 0x2);
        w32(&mut b, reg(1, IMSK_SET), 0x30);
        w32(&mut b, reg(1, IMSK_CLR), 0x10);
        for off in [IMSK, IMSK_SET, IMSK_CLR] {
            assert_eq!(r32(&mut b, reg(1, off)), 0x22, "offset {off:#x}");
        }
        assert_eq!(r32(&mut b, reg(0, IMSK)), 0);
    }

    /// `// observed:` an enabled UART with `FCPOL` clear reads `CTS` and `SCTS` (the master's
    /// read pass, `0x111a0`); a disabled one neither (the slave's, `0xa0`). `SCTS` is W1C and
    /// latches again at the next enable; `CTS` follows `CTL`.
    #[test]
    fn cts_reads_set_while_enabled() {
        let (mut b, _log) = bus();
        add(&mut b, Uart::new());
        let idle = STAT_THRE | STAT_TEMT;
        assert_eq!(r32(&mut b, reg(0, STAT)), idle);
        w32(&mut b, reg(0, CTL), 0x301);
        assert_eq!(r32(&mut b, reg(0, STAT)), idle | STAT_CTS | STAT_SCTS);
        assert_eq!(r32(&mut b, reg(1, STAT)), idle);
        w32(&mut b, reg(0, STAT), 0x1e);
        assert_eq!(r32(&mut b, reg(0, STAT)), idle | STAT_CTS | STAT_SCTS);
        w32(&mut b, reg(0, STAT), STAT_SCTS);
        assert_eq!(r32(&mut b, reg(0, STAT)), idle | STAT_CTS);
        w32(&mut b, reg(0, CTL), 0);
        assert_eq!(r32(&mut b, reg(0, STAT)), idle);
        w32(&mut b, reg(0, CTL), 0x301);
        assert_eq!(r32(&mut b, reg(0, STAT)), idle | STAT_CTS | STAT_SCTS);
        w32(&mut b, reg(1, CTL), 0x301 | CTL_FCPOL);
        assert_eq!(r32(&mut b, reg(1, STAT)), idle);
    }

    #[test]
    fn cobs_round_trips() {
        for raw in [
            vec![],
            vec![0],
            vec![1, 2, 3],
            vec![0, 0, 1, 0],
            vec![0x14, 0, 0x42, 9, 0, 0, 0, 0, 0, 0, 0x80, 0, 0, 0x5a],
        ] {
            let enc = UartPeer::cobs_encode(&raw);
            assert_eq!(*enc.last().unwrap(), 0);
            assert!(!enc[..enc.len() - 1].contains(&0));
            assert_eq!(UartPeer::cobs_decode(&enc[..enc.len() - 1]), raw, "{raw:?}");
        }
    }

    /// The greeting as the notes describe it: the master sends id 0x05 on route 0x14; the
    /// PSoC answers 0x06 {0x40} on route 0x41, which lands in the RX ring after the delay.
    #[test]
    fn a_rule_answers_a_frame_and_an_inject_is_unsolicited() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        let mut peer = UartPeer::new(0);
        peer.add_rule(
            0x05,
            Rule {
                id: 0x06,
                data: vec![0x40],
            },
        );
        peer.set_crc_table_addr(0x1180_0400);
        d.set_endpoint(10, Box::new(peer));
        d.add_inject(dma::Inject {
            tx_ch: 10,
            route: 0x14,
            id: 0x42,
            data: vec![0, 0, 0, 0, 0, 0, 0x80, 0, 0],
        });
        let dma = add(&mut b, d);
        add(&mut b, Uart::new());
        for (i, t) in crc8_table().iter().enumerate() {
            b.write(0x1180_0400 + i as u32, Width::B1, u64::from(*t))
                .unwrap();
        }
        // the RX ring
        w32(&mut b, dma::reg(11, dma::ADDRSTART), 0x1180_0800);
        w32(&mut b, dma::reg(11, dma::XCNT), 0x100);
        w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
        // the request frame: {route 14, seq 1, id 05, len 2, 01 04, crc}, COBS, 00
        let raw = [0x14u8, 1, 5, 2, 1, 4];
        let mut crc = 0u8;
        let t = crc8_table();
        for &x in &raw {
            crc = t[usize::from(crc ^ x)];
        }
        let mut full = raw.to_vec();
        full.push(crc);
        let frame = UartPeer::cobs_encode(&full);
        for (i, x) in frame.iter().enumerate() {
            b.write(0x1180_0100 + i as u32, Width::B1, u64::from(*x))
                .unwrap();
        }
        w32(&mut b, dma::reg(10, dma::ADDRSTART), 0x1180_0100);
        w32(&mut b, dma::reg(10, dma::XCNT), frame.len() as u32);
        w32(&mut b, dma::reg(10, dma::CFG), 0x10_0005);
        assert_eq!(
            model_lines(&log),
            [
                "dma11 autobuffer 11800800+100",
                "uart0 peer frame 41 06 +1",
                &format!("dma10 r11800100+{:x}", frame.len())
            ]
        );
        run_events(&mut b, 10_000);
        assert_eq!(model_lines(&log), ["dma10 done"]);
        run_events(&mut b, 50_000);
        assert_eq!(model_lines(&log), ["uart0 rx 8 bytes"]);
        let ring = b.memory(0x1180_0800, 8).unwrap().to_vec();
        let dec = UartPeer::cobs_decode(&ring[..7]);
        assert_eq!(&dec[..5], &[0x41, 0, 0x06, 1, 0x40]);
        let mut c = 0u8;
        for &x in &dec[..5] {
            c = t[usize::from(c ^ x)];
        }
        assert_eq!(dec[5], c, "the CRC uses the guest's table");
        assert_eq!(ring[7], 0);
        // a frame without a rule is ignored; a split frame is reassembled across transfers
        w32(&mut b, dma::reg(10, dma::XCNT), 3);
        w32(&mut b, dma::reg(10, dma::CFG), 0x5);
        w32(&mut b, dma::reg(10, dma::ADDRSTART), 0x1180_0103);
        w32(&mut b, dma::reg(10, dma::XCNT), frame.len() as u32 - 3);
        w32(&mut b, dma::reg(10, dma::CFG), 0x5);
        assert_eq!(
            model_lines(&log),
            [
                "dma10 r11800100+3".to_string(),
                "uart0 peer frame 41 06 +1".to_string(),
                format!("dma10 r11800103+{:x}", frame.len() - 3)
            ]
        );
        // the inject
        b.fire(dma, dma::Token::Inject(0).encode());
        assert_eq!(model_lines(&log), ["uart0 peer frame 41 42 +9"]);
        run_events(&mut b, 200_000);
        let lines = model_lines(&log);
        assert!(
            lines.contains(&"uart0 rx 16 bytes".to_string()),
            "{lines:?}"
        );
        assert_eq!(r32(&mut b, dma::reg(11, dma::XCNT_CUR)), 0x100 - 8 - 8 - 16);
    }

    /// A bus with the subset's wiring of the register path: the DMA model owning a peer on
    /// UART0's TX channel (rule: id 0x05 is answered with 0x06 {0x40}) and the UART sending
    /// through it. Returns the bus, its log and the DMA device.
    fn pio_bus() -> (bus::SystemBus, Log, bus::DeviceId) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let uart = DeviceId(b.device_count() as u16 + 1);
        let mut d = Dma::with_default_clock(sec);
        let mut peer = UartPeer::new(0);
        peer.add_rule(
            0x05,
            Rule {
                id: 0x06,
                data: vec![0x40],
            },
        );
        peer.set_crc_table_addr(0x1180_0400);
        d.set_endpoint(tx_dma(0), Box::new(peer));
        d.set_pio(uart);
        let dma = add(&mut b, d);
        assert_eq!(add(&mut b, Uart::with_dma(dma)), uart);
        for (i, t) in crc8_table().iter().enumerate() {
            b.write(0x1180_0400 + i as u32, Width::B1, u64::from(*t))
                .unwrap();
        }
        (b, log, dma)
    }

    /// The request frame `{route 14, seq 1, id 05, len 2, 01 04, crc}`, COBS, 00.
    fn request_frame() -> Vec<u8> {
        let mut raw = vec![0x14u8, 1, 5, 2, 1, 4];
        let t = crc8_table();
        let mut crc = 0u8;
        for &x in &raw {
            crc = t[usize::from(crc ^ x)];
        }
        raw.push(crc);
        UartPeer::cobs_encode(&raw)
    }

    /// The described polled sequence (waffle-boot issue 53): before each byte, poll `STAT`
    /// until `THRE` and `TEMT` (HRM Table 25-17, p. 1079) are set, then write `THR`
    /// (p. 1045); the peer gets the bytes as a DMA send would deliver them. Its reply, with
    /// no RX ring running, sets `DR` (p. 1081) and is read back from `RBR` one byte per read
    /// (Table 25-13, p. 1073), `DR` clearing with the last.
    #[test]
    fn thr_reaches_the_peer_and_its_reply_is_read_from_rbr() {
        let (mut b, log, _dma) = pio_bus();
        // reset value, Figure 25-20 (p. 1077)
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT);
        let frame = request_frame();
        for &x in &frame {
            let mut polls = 0;
            while r32(&mut b, reg(0, STAT)) & (STAT_THRE | STAT_TEMT) != STAT_THRE | STAT_TEMT {
                polls += 1;
                assert!(polls < 10, "the transmitter never empties");
            }
            w32(&mut b, reg(0, THR), u32::from(x));
        }
        assert_eq!(model_lines(&log), ["uart0 peer frame 41 06 +1"]);
        // TFI: TEMT rose after each byte (p. 1079), W1C
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_TFI | STAT_THRE | STAT_TEMT);
        w32(&mut b, reg(0, STAT), STAT_TFI);
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT);
        assert_eq!(r32(&mut b, reg(0, THR)), u32::from(frame[frame.len() - 1]));
        // nothing before the peer's delay
        run_events(&mut b, 10_000);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_DR, 0);
        run_events(&mut b, 100_000);
        assert_eq!(model_lines(&log), ["uart0 rx 8 bytes to rbr"]);
        // the reply lands at 50 us, one character (10 us at 1 Mbaud 8N1) apart
        run_events(&mut b, 200_000);
        let mut got = Vec::new();
        while r32(&mut b, reg(0, STAT)) & STAT_DR != 0 {
            got.push(r32(&mut b, reg(0, RBR)) as u8);
            assert!(got.len() <= 8);
        }
        assert_eq!(got.len(), 8);
        assert_eq!(*got.last().unwrap(), 0);
        let dec = UartPeer::cobs_decode(&got[..7]);
        assert_eq!(&dec[..5], &[0x41, 0, 0x06, 1, 0x40]);
        // empty: RBR keeps the last byte, DR stays clear; UART1 saw nothing
        assert_eq!(r32(&mut b, reg(0, RBR)), 0);
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT);
        assert_eq!(r32(&mut b, reg(1, STAT)), STAT_THRE | STAT_TEMT);
    }

    /// With UART0's RX ring running (DMA11 autobuffer, as `CommUart` sets it up), a reply to a
    /// `THR` send lands in the ring as before and `RBR` does not take it.
    #[test]
    fn with_an_rx_ring_running_the_ring_keeps_the_reply() {
        let (mut b, log, _dma) = pio_bus();
        w32(&mut b, dma::reg(11, dma::ADDRSTART), 0x1180_0800);
        w32(&mut b, dma::reg(11, dma::XCNT), 0x100);
        w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
        for &x in &request_frame() {
            w32(&mut b, reg(0, THR), u32::from(x));
        }
        run_events(&mut b, 100_000);
        assert_eq!(
            model_lines(&log),
            [
                "dma11 autobuffer 11800800+100",
                "uart0 peer frame 41 06 +1",
                "uart0 rx 8 bytes"
            ]
        );
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_DR, 0);
        assert_eq!(r32(&mut b, reg(0, RBR)), 0);
        assert_eq!(r32(&mut b, dma::reg(11, dma::XCNT_CUR)), 0x100 - 8);
        let ring = b.memory(0x1180_0800, 8).unwrap().to_vec();
        assert_eq!(
            &UartPeer::cobs_decode(&ring[..7])[..5],
            &[0x41, 0, 0x06, 1, 0x40]
        );
    }

    /// The queue and the last byte read are state: a snapshot taken with bytes pending
    /// restores into a fresh device that reads the same.
    #[test]
    fn the_receive_queue_survives_a_snapshot() {
        let (mut b, _log, _dma) = pio_bus();
        for &x in &request_frame() {
            w32(&mut b, reg(0, THR), u32::from(x));
        }
        run_events(&mut b, 200_000);
        let first = r32(&mut b, reg(0, RBR));
        let mut snap = Vec::new();
        b.snapshot(&mut snap).unwrap();
        let rest: Vec<u32> = (0..7).map(|_| r32(&mut b, reg(0, RBR))).collect();
        let (mut c, _log2, _dma2) = pio_bus();
        c.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(r32(&mut c, reg(0, STAT)) & STAT_DR, STAT_DR);
        let again: Vec<u32> = (0..7).map(|_| r32(&mut c, reg(0, RBR))).collect();
        assert_eq!(again, rest);
        assert_ne!(first, 0);
        assert_eq!(r32(&mut c, reg(0, STAT)) & STAT_DR, 0);
    }

    /// A UART that never received by registers snapshots nothing, as before the register path
    /// existed (the factory path's snapshots are unchanged), and an empty section restores the
    /// reset state, clearing whatever was queued.
    #[test]
    fn an_unused_register_path_snapshots_nothing() {
        let mut snap = Vec::new();
        Uart::with_dma(DeviceId(1)).snapshot(&mut snap).unwrap();
        assert!(snap.is_empty());
        let (mut b, _log, _dma) = pio_bus();
        for &x in &request_frame() {
            w32(&mut b, reg(0, THR), u32::from(x));
        }
        run_events(&mut b, 100_000);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_DR, STAT_DR);
        let mut u = Uart::new();
        u.rx[0].buf.push_back(7);
        u.rx[0].line.push_back(8);
        u.rx[1].rbr = 3;
        u.restore(&mut [].as_slice()).unwrap();
        assert!(u.rx.iter().all(Receiver::is_reset));
        assert!(u.restore(&mut b"UAR1\x00".as_slice()).is_err());
        assert!(u.restore(&mut b"UAR2\x00".as_slice()).is_err());
        // a snapshot from before the buffer had a depth: the last byte read and the queue
        let mut old = b"UAR1".to_vec();
        for (rbr, q) in [(5u8, vec![1u8, 2]), (0, vec![])] {
            old.push(rbr);
            old.put_bytes(&q).unwrap();
        }
        u.restore(&mut old.as_slice()).unwrap();
        assert_eq!(u.rx[0].rbr, 5);
        assert_eq!(u.rx[0].buf, [1, 2]);
        assert!(u.rx[1].is_reset());
    }

    #[test]
    fn pio_tokens_round_trip() {
        for t in [Pio::Tx { ch: 12, byte: 0xff }, Pio::Rx { uart: 1, byte: 0 }] {
            assert_eq!(Pio::decode(t.encode()), Some(t));
        }
        assert_eq!(Pio::decode(dma::Token::Rx(3).encode()), None);
        assert_eq!(Pio::decode(dma::Paced::Stop { ch: 2 }.encode()), None);
    }

    /// Stands in for the DMA model's delivery: each event it gets is passed on to the UART
    /// as a notification (a [`Pio::Rx`] token).
    struct Feeder(DeviceId);

    impl Device for Feeder {
        fn name(&self) -> &str {
            "feeder"
        }
        fn claims(&self) -> Vec<Range> {
            Vec::new()
        }
        fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
            ctx.notify(self.0, token);
        }
        fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A bus with a UART (its status interrupts to a [`Recorder`] standing in for the SEC)
    /// and a feeder. Returns the bus, its log and the feeder.
    fn rx_bus() -> (bus::SystemBus, Log, DeviceId) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Recorder);
        let mut u = Uart::new();
        u.set_sec(sec);
        let uart = add(&mut b, u);
        let feeder = add(&mut b, Feeder(uart));
        (b, log, feeder)
    }

    /// The peer sends `bytes` on UART `n` at once, as a reply the DMA model delivers.
    fn send(b: &mut bus::SystemBus, feeder: DeviceId, n: u8, bytes: impl IntoIterator<Item = u8>) {
        for byte in bytes {
            b.fire(feeder, Pio::Rx { uart: n, byte }.encode());
        }
    }

    /// Read `RBR` until `DR` clears.
    fn drain(b: &mut bus::SystemBus, n: u8) -> Vec<u8> {
        let mut got = Vec::new();
        while r32(b, reg(n, STAT)) & STAT_DR != 0 {
            got.push(r32(b, reg(n, RBR)) as u8);
            assert!(got.len() <= RX_DEPTH, "more than the buffer holds");
        }
        got
    }

    /// HRM p. 1046: `RBR` and the 8-deep FIFO hold nine characters, which a reader gets back
    /// in order. The characters complete one character time apart (10 us at the default
    /// 1 Mbaud 8N1), the first at once; `RFCS` (Table 25-17, p. 1077) follows the count
    /// against `CTL.RFIT`'s threshold.
    #[test]
    fn nine_characters_are_held_and_read_back_in_order() {
        let (mut b, log, feeder) = rx_bus();
        send(&mut b, feeder, 0, 1..=9);
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT | STAT_DR);
        run_events(&mut b, 25_000);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_RFCS, 0, "three held");
        run_events(&mut b, 30_000);
        assert_eq!(
            r32(&mut b, reg(0, STAT)) & STAT_RFCS,
            STAT_RFCS,
            "four held"
        );
        run_events(&mut b, 80_000);
        // RFIT: the threshold is seven
        w32(&mut b, reg(0, CTL), CTL_RFIT);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_RFCS, STAT_RFCS);
        assert_eq!(r32(&mut b, reg(0, RBR)), 1);
        assert_eq!(r32(&mut b, reg(0, RBR)), 2);
        assert_eq!(
            r32(&mut b, reg(0, STAT)) & STAT_RFCS,
            STAT_RFCS,
            "seven held"
        );
        assert_eq!(r32(&mut b, reg(0, RBR)), 3);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_RFCS, 0, "six held");
        assert_eq!(drain(&mut b, 0), [4, 5, 6, 7, 8, 9]);
        assert_eq!(
            r32(&mut b, reg(0, STAT)),
            STAT_THRE | STAT_TEMT,
            "no overrun"
        );
        assert_eq!(r32(&mut b, reg(0, RBR)), 9, "empty: the last byte read");
        assert!(model_lines(&log).is_empty(), "no overrun, no interrupt");
        // a reader that keeps up gets any length
        send(&mut b, feeder, 0, 0..40);
        let mut got = Vec::new();
        for t in 0..40 {
            run_events(&mut b, 90_000 + 10_000 * t);
            got.extend(drain(&mut b, 0));
        }
        assert_eq!(got, (0..40).collect::<Vec<u8>>());
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, 0);
    }

    /// HRM p. 1046 and Table 25-17 (p. 1081): a character whose stop bit arrives with nine
    /// held is lost (it was in `RSR`), the nine are kept, and `OE` latches; it is sticky and
    /// only a write of 1 to it clears it.
    #[test]
    fn a_tenth_character_while_full_is_lost_and_latches_oe() {
        let (mut b, log, feeder) = rx_bus();
        send(&mut b, feeder, 0, 1..=11);
        run_events(&mut b, 85_000);
        assert_eq!(
            r32(&mut b, reg(0, STAT)) & STAT_OE,
            0,
            "nine held, no overrun yet"
        );
        run_events(&mut b, 200_000);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, STAT_OE);
        assert!(model_lines(&log).is_empty(), "silent: OE is the record");
        assert_eq!(r32(&mut b, reg(1, STAT)) & STAT_OE, 0, "UART1 unaffected");
        assert_eq!(drain(&mut b, 0), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        // sticky: reading does not clear it, nor a write of the other bits
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, STAT_OE);
        w32(&mut b, reg(0, STAT), !STAT_OE);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, STAT_OE);
        // with room again a character is taken, OE still set until cleared
        send(&mut b, feeder, 0, [0x55]);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, STAT_OE);
        assert_eq!(drain(&mut b, 0), [0x55]);
        w32(&mut b, reg(0, STAT), STAT_OE);
        assert_eq!(r32(&mut b, reg(0, STAT)), STAT_THRE | STAT_TEMT);
    }

    /// HRM p. 1054: the status interrupt is requested by `OE` under `IMSK.ELSI` and by `RFCS`
    /// under `IMSK.ERFCI`, and only then; it is raised once per request (a level source).
    #[test]
    fn the_status_interrupt_is_raised_only_when_unmasked() {
        let (mut b, log, feeder) = rx_bus();
        let raise = format!(
            "notified {:x}",
            crate::sec::Request::RaiseIfNotPending(status_sid(0)).encode()
        );
        // masked: an overrun and a full buffer raise nothing
        send(&mut b, feeder, 0, 0..10);
        run_events(&mut b, 200_000);
        assert!(model_lines(&log).is_empty());
        assert_eq!(
            r32(&mut b, reg(0, STAT)) & (STAT_OE | STAT_RFCS),
            STAT_OE | STAT_RFCS
        );
        // unmasking ELSI with OE set requests it
        w32(&mut b, reg(0, IMSK_SET), IMSK_ELSI);
        assert_eq!(model_lines(&log), std::slice::from_ref(&raise));
        // another overrun while it is requested: no second raise
        send(&mut b, feeder, 0, [0xaa]);
        assert!(model_lines(&log).is_empty());
        // cleared, then a new overrun raises again
        w32(&mut b, reg(0, STAT), STAT_OE);
        assert!(model_lines(&log).is_empty());
        run_events(&mut b, 300_000);
        send(&mut b, feeder, 0, [0xbb]);
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_OE, STAT_OE);
        assert_eq!(model_lines(&log), std::slice::from_ref(&raise));
        w32(&mut b, reg(0, STAT), STAT_OE);
        w32(&mut b, reg(0, IMSK_CLR), IMSK_ELSI);
        // ERFCI: nine held is at the threshold
        w32(&mut b, reg(0, IMSK_SET), IMSK_ERFCI);
        assert_eq!(model_lines(&log), std::slice::from_ref(&raise));
        for _ in 0..6 {
            r32(&mut b, reg(0, RBR));
        }
        assert_eq!(r32(&mut b, reg(0, STAT)) & STAT_RFCS, 0, "three held");
        assert!(model_lines(&log).is_empty());
        run_events(&mut b, 400_000);
        send(&mut b, feeder, 0, [1]);
        assert_eq!(
            model_lines(&log),
            std::slice::from_ref(&raise),
            "four again"
        );
        // RFIT: seven needed, so masked by the count; UART1 has its own source
        w32(&mut b, reg(0, CTL), CTL_RFIT);
        w32(&mut b, reg(0, IMSK_CLR), IMSK_ERFCI);
        w32(&mut b, reg(1, IMSK_SET), IMSK_ELSI);
        send(&mut b, feeder, 1, 0..10);
        run_events(&mut b, 600_000);
        assert_eq!(
            model_lines(&log),
            [format!(
                "notified {:x}",
                crate::sec::Request::RaiseIfNotPending(status_sid(1)).encode()
            )]
        );
    }

    /// The line rate follows `CLK` and `CTL` (HRM "Bit Rate Generation", Table 25-9): with a
    /// divisor of 100, 16 samples a bit, 8 data bits and parity, a character is 11 bits of
    /// 16 us.
    #[test]
    fn the_line_rate_follows_clk() {
        let (mut b, _log, feeder) = rx_bus();
        w32(&mut b, reg(0, CLK), 100);
        w32(&mut b, reg(0, CTL), 0x4301);
        send(&mut b, feeder, 0, [1, 2]);
        assert_eq!(drain(&mut b, 0), [1]);
        run_events(&mut b, 175_000);
        assert!(drain(&mut b, 0).is_empty());
        run_events(&mut b, 176_000);
        assert_eq!(drain(&mut b, 0), [2]);
        // the next reply waits for the line: its first character a character time after
        send(&mut b, feeder, 0, [3]);
        assert!(drain(&mut b, 0).is_empty());
        run_events(&mut b, 352_000);
        assert_eq!(drain(&mut b, 0), [3]);
    }

    /// Characters still on the line, the time of the next and the buffer are state: a bus
    /// restored from a snapshot taken mid-reply receives the rest exactly as the original.
    #[test]
    fn characters_on_the_line_survive_a_snapshot() {
        let (mut b, _log, feeder) = rx_bus();
        send(&mut b, feeder, 0, 1..=12);
        run_events(&mut b, 35_000);
        let mut snap = Vec::new();
        b.snapshot(&mut snap).unwrap();
        let (mut c, _log2, _feeder2) = rx_bus();
        c.restore(&mut snap.as_slice()).unwrap();
        for bus in [&mut b, &mut c] {
            run_events(bus, 300_000);
        }
        let stat = r32(&mut b, reg(0, STAT));
        assert_eq!(stat & STAT_OE, STAT_OE);
        assert_eq!(r32(&mut c, reg(0, STAT)), stat);
        assert_eq!(drain(&mut b, 0), (1..=9).collect::<Vec<u8>>());
        assert_eq!(drain(&mut c, 0), (1..=9).collect::<Vec<u8>>());
    }
}
