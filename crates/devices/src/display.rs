//! The display: a Sitronix ST7796 panel controller on the master's 8-bit parallel bus, reached
//! two ways, and the SMC0 bank 0 it hangs off.
//!
//! - **Commands and parameters are bit-banged over GPIO** (`// observed:` `boe_239.cpp`
//!   `0x8c0c9074`: D/C (PA5) low, `PORTB_DATA` = the byte bit-reversed, WR (PA14) low then
//!   high, D/C high; `0x8c0c9228` the same for a parameter without the D/C toggles;
//!   `0x8c0c92a0` reads with PORTB as input and an RD (PA13) low pulse; CS is PA15, low
//!   around a transaction; reset is PA8; the bootloader's display code uses the same
//!   pin map). The panel latches a byte on WR's rising edge
//!   while CS is low, D/C telling command from data, and drives a read byte onto PB0–7 on RD's
//!   falling edge.
//! - **Pixel data goes through SMC0 bank 0** (`0x70000000`): the memory DMA writes the frame
//!   there (DMA20 → CRC1 → DMA21, see [`crate::mdma`]) after `RAMWR`, and the white fill too. A
//!   byte written to the bank is a write cycle on the same bus (WR strobed by the SMC), with D/C
//!   still taken from PA5. That the SMC data lines reach the panel unreversed (only the GPIO
//!   path needs the bit reversal) follows from the pixel stream arriving with only the CRC's
//!   byte swap applied; assumed.
//!
//! HRM: reviewed against ch. 10 "Static Memory Controller (SMC)" (SMC0 part). Table A-52
//! (p. 2176): `SMC0_B0CTL` `0x2005d00c`, `B0TIM` `0x2005d010`, `B0ETIM` `0x2005d014`, banks 1–3
//! at `+0x10` each; all plain storage (`// observed:` the OS's SMC set-up at `0x8c0c8e50` and the
//! bootloader write `B0TIM`, `B0ETIM`, `B0CTL = 1`, then the port muxes). `B0CTL.EN` (bit 0, Table
//! 10-3, p. 348) gates the bank: with EN 0 a core access to the window faults (the HRM's "error
//! response"); the timing (Tables 10-4, 10-5) is not modelled, nor the memory DMA's error on a
//! disabled bank. Reset: `B0CTL` `0x0100_0000`, `B0ETIM` `0x0002_0200`, `B0TIM` `0x0101_0101`
//! (Figures 10-13–10-15, pp. 347–351). The bank's address and size are data-sheet facts
//! (p. 332), see `bus::memmap`.
//! The ST7796 command set is the controller datasheet's (Sitronix ST7796S); the model
//! covers the commands the firmware is observed to send.
//!
//! The panel model ([`Panel`]):
//!
//! - a 320 × 480 GRAM of RGB565 (the controller's 320 columns; the board sends columns 49–272,
//!   224 wide, of which 49–270 are visible: 222 × 480; the framebuffer behind it is 256 × 480);
//! - `CASET`/`RASET` windows, `RAMWR`/`RAMWRC` with the column-then-row address counter
//!   wrapping in the window, `MADCTL` row/column order and exchange (MY bit 7, MX bit 6, MV
//!   bit 5) applied to the GRAM address, BGR (bit 3) and inversion recorded, `COLMOD` 16 bpp
//!   (`0x55`, the firmware's) or 18 bpp (`0x66`, converted);
//! - sleep, display on/off, `TEON`/`TEOFF`, `SWRESET` and the hardware reset on PA8 (a pulse
//!   is recorded with its times; the registers return to their defaults: sleep in, display
//!   off, `MADCTL 0`, `COLMOD 0x66`, full window, TE off — datasheet defaults, assumed);
//! - every other command accepted and recorded with its parameters (the init sequence: the
//!   unlock `F0`, `B4`, `B6`, power and VCOM `C0`–`C5`, `E8`, gamma `E0`/`E1`, `E2`/`E3`,
//!   the undocumented `B9`);
//! - reads: `RDDID 04h` (a dummy byte, then the configured three ID bytes) and `RDID4 D3h`
//!   (dummy, `00 77 96`, the family's value per the notes); other reads return zeros.
//!
//! The **tearing-effect line** on PA7: while `TEON` is in force and the panel is out of reset, the
//! [`Display`] device raises PA7 once per frame period (default 60 Hz) for `te_width` (default 500
//! µs, about the V-blank of a 480-line panel at 60 Hz; assumed), by notifying the GPIO with quiet
//! input tokens. `// observed:` the OS starts each frame from the TE edge (its set-up at
//! `0x8c0c97f4` registers PA7 on PINT2). PINT2 is not modelled by the bootloader subset's `pint`
//! (two blocks), so the edge reaches the GPIO but not yet the core.
//!
//! **Pin functions.** The panel sees each of its lines at the level the pin actually has, which
//! depends on the pin's function enable (HRM ch. 20 "Port Multiplexing Control", pp. 830–831: with
//! its `PORT_FER` bit clear a pin is a GPIO, set it carries "one of the available peripheral
//! functions" as `PORT_MUX` selects; `PORT_MUX` "has no effect ... when the associated bit in the
//! `PORT_FER` register is 0", Table 20-22, p. 880 (20-56)). The SMC0 signals on the panel's pins
//! are each pin's **multiplexed function 3** (ADSP-BF70x data sheet Rev. D, Tables 8 and 9, p. 28:
//! PA13 `SMC0_ARE`, PA14 `SMC0_AWE`, PA15 `SMC0_AMS0`, PB7..PB0 `SMC0_D00`..`D07`), so a pin is in
//! its SMC function when its FER bit is set and its two `PORT_MUX` bits are 3. The rules:
//!
//! - A pin with FER clear follows the GPIO (`PORT_DATA` as [`crate::gpio`] reads it).
//! - A pin with FER set does not follow `PORT_DATA`. In its SMC function, RD, WR and CS idle
//!   high between accesses (the strobes and the select are low only while asserted, HRM
//!   "SMC Definitions", p. 330 (10-2)); in any other function the model holds the level the
//!   panel last saw (the other functions are not modelled).
//! - The panel latches only on a rising edge of the effective WR. A GPIO strobe latches
//!   PB0–7's GPIO value; with any of PB0–7 in a peripheral function the byte is not driven by
//!   the GPIO and is dropped and counted ([`Panel::unrouted`]).
//! - A write cycle through bank 0 reaches the panel only with PB0–7 and WR (PA14) in their SMC
//!   function; CS is asserted by the SMC when PA15 is in its SMC function, otherwise taken from
//!   its effective level, and D/C is its pin's effective level (PA5, or PA11 on the OP-1 Field:
//!   [`Panel::set_dc_pin`]). A read cycle needs PB0–7 and RD
//!   (PA13) in their SMC function. Otherwise the cycle reaches nothing and its bytes are
//!   counted as unrouted.
//! - FER comes from the GPIO's pin reports, `PORT_MUX` from the MMR store at the time of use (the
//!   GPIO stores it without reporting it, so a `PORT_MUX` write alone takes effect at the panel's
//!   next look at the pins). Until the GPIO has reported a port (a panel without GPIO wiring, or
//!   just restored from a `DSP1` snapshot, which predates pin functions), that port's pins are
//!   taken as GPIO levels, and the SMC path open.
//!
//! **CPU writes into bank 0** reach the panel as DMA writes do, but they are counted
//! ([`Panel::cpu_writes`]) and the OS report says so: that path is not proven on a real panel
//! (one drew a sheared frame from it, cause unknown), so the model stays optimistic there and
//! makes it visible instead.
//!
//! The front end reads the panel through [`DisplayView::frame`]; the memory DMA writes it
//! through the same shared handle. The handle is shared state between two devices (the bus
//! forbids devices calling each other, and DMA21's bytes have no other way to reach the
//! panel); only [`Display`] snapshots it.

use crate::gpio::{self, Gpio};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// The SMC0 register block.
pub const SMC0_BASE: u32 = 0x2005_d000;
/// `SMC0_B0CTL`.
pub const SMC0_B0CTL: u32 = 0x2005_d00c;
/// `SMC0_B0TIM`.
pub const SMC0_B0TIM: u32 = 0x2005_d010;
/// `SMC0_B0ETIM`.
pub const SMC0_B0ETIM: u32 = 0x2005_d014;
/// The bank 0 window.
pub const BANK0: u32 = bus::memmap::SMC0_BANK0.base;
/// Its size.
pub const BANK0_SIZE: u32 = bus::memmap::SMC0_BANK0.size;

/// GRAM columns.
pub const GRAM_W: u32 = 320;
/// GRAM rows.
pub const GRAM_H: u32 = 480;
/// The first column the board sends and shows.
pub const FIRST_COL: u32 = 49;
/// Columns sent per row.
pub const SENT_W: u32 = 224;
/// Columns visible.
pub const VISIBLE_W: u32 = 222;

/// Port A pins. D/C on the OP-XY; [`Panel::set_dc_pin`] moves it.
pub const PIN_DC: u32 = 5;
/// D/C on the OP-1 Field.
pub const PIN_DC_OP1F: u32 = 11;
/// TE, an input to the Blackfin.
pub const PIN_TE: u32 = 7;
/// Reset (active low).
pub const PIN_RESET: u32 = 8;
/// RD (active low).
pub const PIN_RD: u32 = 13;
/// WR (latches on the rising edge).
pub const PIN_WR: u32 = 14;
/// CS (active low).
pub const PIN_CS: u32 = 15;

/// Port B's pins carrying the 8-bit bus (PB0–7).
pub const BUS_PINS: u32 = 0xff;
/// `PORT_MUX`'s value for the SMC0 signals on the panel's pins: multiplexed function 3 (data
/// sheet Rev. D, Tables 8 and 9, p. 28).
pub const MUX_SMC: u32 = 3;

/// Ports A and B's `PORT_MUX` words, as the panel's pins need them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PinMux {
    /// `PORTA_MUX`.
    pub a: u32,
    /// `PORTB_MUX`.
    pub b: u32,
}

impl PinMux {
    /// Every pin of both ports on function 3, the SMC's (for tests and tools).
    pub const SMC: PinMux = PinMux {
        a: u32::MAX,
        b: u32::MAX,
    };

    /// The words as the GPIO stored them (it keeps `PORT_MUX` in the MMR store).
    pub fn read(ctx: &DeviceCtx<'_>) -> PinMux {
        PinMux {
            a: ctx.backing_u32(gpio::reg(gpio::PORT_A, gpio::MUX)),
            b: ctx.backing_u32(gpio::reg(gpio::PORT_B, gpio::MUX)),
        }
    }
}

/// Whether pin `n` of a port with function enables `fer` and `PORT_MUX` `mux` is in its SMC
/// function: FER set and MUX 3.
fn smc_fn(fer: u32, mux: u32, n: u32) -> bool {
    fer & (1 << n) != 0 && (mux >> (2 * n)) & 3 == MUX_SMC
}

/// Port A's lines as the panel sees them: GPIO pins at their `PORT_DATA` level, the SMC's
/// RD, WR and CS high (deasserted between accesses), other peripheral pins at `held`.
fn port_a_lines(value: u32, fer: u32, mux: u32, held: u32) -> u32 {
    let mut lines = (value & !fer) | (held & fer);
    for n in [PIN_RD, PIN_WR, PIN_CS] {
        if smc_fn(fer, mux, n) {
            lines |= 1 << n;
        }
    }
    lines & 0xffff
}

/// The default frame period.
pub const DEFAULT_FRAME_NS: u64 = 16_666_667;
/// The default TE high time.
pub const DEFAULT_TE_WIDTH_NS: u64 = 500_000;
/// Commands the panel keeps in its log (later ones are counted only).
pub const LOG_CAP: usize = 1024;

/// One command with its parameters, as received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// The command byte.
    pub cmd: u8,
    /// Its parameter bytes (for `RAMWR`/`RAMWRC`, none: the pixels are counted elsewhere).
    pub params: Vec<u8>,
}

/// A hardware reset pulse on PA8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetPulse {
    /// The fall, ns.
    pub low_ns: u64,
    /// The rise, ns.
    pub high_ns: u64,
}

/// A snapshot of what the panel shows, for the front end and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// GRAM columns (320).
    pub width: u32,
    /// GRAM rows (480).
    pub height: u32,
    /// RGB565, row-major in the panel's own (portrait) orientation.
    pub pixels: Vec<u16>,
    /// `MADCTL` (BGR is bit 3).
    pub madctl: u8,
    /// `DISPON` in force.
    pub display_on: bool,
    /// Sleep in.
    pub sleeping: bool,
    /// `INVON` in force.
    pub inverted: bool,
    /// TE pulses so far.
    pub te_pulses: u64,
}

impl Frame {
    /// The pixel at GRAM column `x`, row `y`.
    pub fn pixel(&self, x: u32, y: u32) -> u16 {
        self.pixels[(y * self.width + x) as usize]
    }

    /// A rectangle, row-major.
    pub fn window(&self, x0: u32, y0: u32, w: u32, h: u32) -> Vec<u16> {
        let mut v = Vec::with_capacity((w * h) as usize);
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                v.push(self.pixel(x, y));
            }
        }
        v
    }

    /// Whether `o` shows the same picture: all but the TE pulse count.
    pub fn same_picture(&self, o: &Frame) -> bool {
        (self.width, self.height) == (o.width, o.height)
            && self.madctl == o.madctl
            && self.display_on == o.display_on
            && self.sleeping == o.sleeping
            && self.inverted == o.inverted
            && self.pixels == o.pixels
    }

    /// The visible area: columns 49–270, all 480 rows (222 × 480).
    pub fn visible(&self) -> Vec<u16> {
        self.window(FIRST_COL, 0, VISIBLE_W, GRAM_H)
    }
}

/// The ST7796 model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Panel {
    gram: Vec<u16>,
    cmd: Option<u8>,
    params: Vec<u8>,
    log: Vec<Command>,
    commands: u64,
    ram_bytes: u64,
    xs: u16,
    xe: u16,
    ys: u16,
    ye: u16,
    col: u16,
    row: u16,
    pix: Vec<u8>,
    madctl: u8,
    colmod: u8,
    sleeping: bool,
    display_on: bool,
    inverted: bool,
    te_on: bool,
    in_reset: bool,
    reset_low_ns: u64,
    resets: Vec<ResetPulse>,
    read_q: VecDeque<u8>,
    id: [u8; 3],
    /// Port A's lines as the panel sees them (the effective levels; GPIO levels while untold).
    pa: u32,
    /// Port B's `PORT_DATA` value.
    pb: u32,
    smc_dropped: u64,
    te_pulses: u64,
    /// Ports A and B's `PORT_FER` as the GPIO last reported them; `None` until it has.
    fer: [Option<u32>; 2],
    cpu_writes: u64,
    unrouted: u64,
    /// Port A's D/C pin: the board's wiring, not state.
    pin_dc: u32,
}

impl Default for Panel {
    fn default() -> Self {
        Panel::new()
    }
}

impl Panel {
    /// A panel out of reset with the datasheet defaults and a black GRAM, every line high.
    pub fn new() -> Panel {
        let mut p = Panel {
            gram: vec![0; (GRAM_W * GRAM_H) as usize],
            cmd: None,
            params: Vec::new(),
            log: Vec::new(),
            commands: 0,
            ram_bytes: 0,
            xs: 0,
            xe: 0,
            ys: 0,
            ye: 0,
            col: 0,
            row: 0,
            pix: Vec::new(),
            madctl: 0,
            colmod: 0,
            sleeping: true,
            display_on: false,
            inverted: false,
            te_on: false,
            in_reset: false,
            reset_low_ns: 0,
            resets: Vec::new(),
            read_q: VecDeque::new(),
            id: [0; 3],
            pa: 0xffff,
            pb: 0,
            smc_dropped: 0,
            te_pulses: 0,
            fer: [None; 2],
            cpu_writes: 0,
            unrouted: 0,
            pin_dc: PIN_DC,
        };
        p.registers_to_default();
        p
    }

    /// The three bytes `RDDID` answers after its dummy byte.
    pub fn set_id(&mut self, id: [u8; 3]) {
        self.id = id;
    }

    /// Take D/C from port A's pin `n` ([`PIN_DC`] unless told).
    pub fn set_dc_pin(&mut self, n: u32) {
        self.pin_dc = n;
    }

    fn registers_to_default(&mut self) {
        self.finish_command();
        self.cmd = None;
        self.xs = 0;
        self.xe = (GRAM_W - 1) as u16;
        self.ys = 0;
        self.ye = (GRAM_H - 1) as u16;
        self.col = 0;
        self.row = 0;
        self.pix.clear();
        self.madctl = 0;
        self.colmod = 0x66;
        self.sleeping = true;
        self.display_on = false;
        self.inverted = false;
        self.te_on = false;
        self.read_q.clear();
    }

    /// The commands received so far (the first [`LOG_CAP`]).
    pub fn commands(&self) -> &[Command] {
        &self.log
    }

    /// Commands received in all.
    pub fn command_count(&self) -> u64 {
        self.commands
    }

    /// Pixel bytes written to GRAM in all.
    pub fn ram_bytes(&self) -> u64 {
        self.ram_bytes
    }

    /// The reset pulses seen on PA8.
    pub fn resets(&self) -> &[ResetPulse] {
        &self.resets
    }

    /// Bus bytes dropped because CS was high or the panel was in reset.
    pub fn dropped(&self) -> u64 {
        self.smc_dropped
    }

    /// CPU write accesses into bank 0 that reached the panel (any width; DMA writes are not
    /// counted). A path not proven on a real panel; see the module doc.
    pub fn cpu_writes(&self) -> u64 {
        self.cpu_writes
    }

    /// Bus bytes that reached nothing because the pins were not in the function of the path
    /// that strobed them: bank 0 cycles with the bus pins not in their SMC function, GPIO WR
    /// strobes with any of PB0–7 in a peripheral function.
    pub fn unrouted(&self) -> u64 {
        self.unrouted
    }

    /// The OS report's display lines about pin functions, each present only when its count is
    /// nonzero, so a run that drives the panel the proven way reports nothing new.
    pub fn report_lines(&self) -> String {
        let mut s = String::new();
        if self.cpu_writes > 0 {
            s += &format!(
                "display: {} CPU writes into SMC0 bank 0 reached the panel (unproven on \
                 hardware: the model draws them, a real panel may not)\n",
                self.cpu_writes
            );
        }
        if self.unrouted > 0 {
            s += &format!(
                "display: {} bus bytes reached nothing (pins not in the function of the path \
                 that strobed them)\n",
                self.unrouted
            );
        }
        s
    }

    /// Whether the GPIO has not yet reported both ports' function enables (no GPIO wiring, or a
    /// restore from a `DSP1` snapshot).
    pub fn pins_untold(&self) -> bool {
        self.fer.iter().any(Option::is_none)
    }

    /// `TEON` in force and out of reset: the TE line should pulse.
    pub fn te_active(&self) -> bool {
        self.te_on && !self.in_reset
    }

    /// The visible area's GRAM rows, in the order of [`Frame::visible`], without a copy.
    pub fn visible_rows(&self) -> impl Iterator<Item = &[u16]> + '_ {
        (0..GRAM_H).map(move |y| {
            let at = (y * GRAM_W + FIRST_COL) as usize;
            &self.gram[at..at + VISIBLE_W as usize]
        })
    }

    /// Whether the panel shows its GRAM: the display on and not asleep (a [`Frame`]'s
    /// `display_on && !sleeping`).
    pub fn showing(&self) -> bool {
        self.display_on && !self.sleeping
    }

    /// The snapshot for the front end.
    pub fn frame(&self) -> Frame {
        Frame {
            width: GRAM_W,
            height: GRAM_H,
            pixels: self.gram.clone(),
            madctl: self.madctl,
            display_on: self.display_on,
            sleeping: self.sleeping,
            inverted: self.inverted,
            te_pulses: self.te_pulses,
        }
    }

    /// Whether [`Panel::frame`] would be [`Frame::same_picture`] as `f`, without the copy.
    pub fn same_picture(&self, f: &Frame) -> bool {
        (f.width, f.height) == (GRAM_W, GRAM_H)
            && self.madctl == f.madctl
            && self.display_on == f.display_on
            && self.sleeping == f.sleeping
            && self.inverted == f.inverted
            && self.gram == f.pixels
    }

    /// TE pulses so far ([`Frame::te_pulses`]).
    pub fn te_pulses(&self) -> u64 {
        self.te_pulses
    }

    fn finish_command(&mut self) {
        if let Some(c) = self.cmd {
            if self.log.len() < LOG_CAP {
                let params = if matches!(c, 0x2c | 0x3c) {
                    Vec::new()
                } else {
                    std::mem::take(&mut self.params)
                };
                self.log.push(Command { cmd: c, params });
            }
        }
        self.params.clear();
    }

    fn command(&mut self, c: u8) {
        self.finish_command();
        self.commands += 1;
        self.cmd = Some(c);
        self.read_q.clear();
        match c {
            0x01 => {
                self.registers_to_default();
                self.cmd = Some(c);
            }
            0x10 => self.sleeping = true,
            0x11 => self.sleeping = false,
            0x20 => self.inverted = false,
            0x21 => self.inverted = true,
            0x28 => self.display_on = false,
            0x29 => self.display_on = true,
            0x2c => {
                self.col = self.xs;
                self.row = self.ys;
                self.pix.clear();
            }
            0x3c => self.pix.clear(),
            0x34 => self.te_on = false,
            0x04 => self.read_q.extend([0, self.id[0], self.id[1], self.id[2]]),
            0xd3 => self.read_q.extend([0, 0x00, 0x77, 0x96]),
            _ => {}
        }
    }

    fn gram_index(&self) -> Option<usize> {
        let (mut c, mut r) = (u32::from(self.col), u32::from(self.row));
        let mv = self.madctl & 0x20 != 0;
        let (cmax, rmax) = if mv {
            (GRAM_H - 1, GRAM_W - 1)
        } else {
            (GRAM_W - 1, GRAM_H - 1)
        };
        if c > cmax || r > rmax {
            return None;
        }
        if self.madctl & 0x40 != 0 {
            c = cmax - c;
        }
        if self.madctl & 0x80 != 0 {
            r = rmax - r;
        }
        let (x, y) = if mv { (r, c) } else { (c, r) };
        Some((y * GRAM_W + x) as usize)
    }

    fn pixel(&mut self, v: u16) {
        if let Some(i) = self.gram_index() {
            self.gram[i] = v;
        }
        if self.col >= self.xe {
            self.next_row();
        } else {
            self.col += 1;
        }
    }

    fn next_row(&mut self) {
        self.col = self.xs;
        self.row = if self.row >= self.ye {
            self.ys
        } else {
            self.row + 1
        };
    }

    /// 16-bit pixels, high byte first: the same as [`Panel::pixel`] on each, what is left of a
    /// row at once where columns run upward in GRAM (`MADCTL` MX and MV clear).
    fn pixels(&mut self, mut px: &[[u8; 2]]) {
        while !px.is_empty() {
            if self.madctl & 0x60 != 0 {
                self.pixel(u16::from_be_bytes(px[0]));
                px = &px[1..];
                continue;
            }
            // from the window's last column on, one pixel ends the row
            let left = usize::from(self.xe.saturating_sub(self.col)) + 1;
            let (now, rest) = px.split_at(left.min(px.len()));
            if let Some(at) = self.gram_index() {
                // columns past the panel's last are dropped
                let on = (GRAM_W - u32::from(self.col)) as usize;
                for (g, p) in self.gram[at..at + on].iter_mut().zip(now) {
                    *g = u16::from_be_bytes(*p);
                }
            }
            if now.len() == left {
                self.next_row();
            } else {
                self.col += now.len() as u16;
            }
            px = rest;
        }
    }

    fn ram_byte(&mut self, b: u8) {
        self.ram_bytes += 1;
        self.pix.push(b);
        if self.colmod & 0x7 == 0x6 {
            if self.pix.len() == 3 {
                let (r, g, bl) = (self.pix[0], self.pix[1], self.pix[2]);
                self.pix.clear();
                self.pixel(
                    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(bl >> 3),
                );
            }
        } else if self.pix.len() == 2 {
            let v = (u16::from(self.pix[0]) << 8) | u16::from(self.pix[1]);
            self.pix.clear();
            self.pixel(v);
        }
    }

    /// Memory-write bytes in a row: the same as [`Panel::ram_byte`] on each, whole pixels
    /// without the assembly buffer.
    fn ram_run(&mut self, mut bytes: &[u8]) {
        while !self.pix.is_empty() && !bytes.is_empty() {
            self.ram_byte(bytes[0]);
            bytes = &bytes[1..];
        }
        if self.colmod & 0x7 == 0x6 {
            let (px, rest) = bytes.as_chunks::<3>();
            self.ram_bytes += 3 * px.len() as u64;
            for &[r, g, bl] in px {
                self.pixel(
                    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(bl >> 3),
                );
            }
            bytes = rest;
        } else {
            let (px, rest) = bytes.as_chunks::<2>();
            self.ram_bytes += 2 * px.len() as u64;
            self.pixels(px);
            bytes = rest;
        }
        for &b in bytes {
            self.ram_byte(b);
        }
    }

    fn param(&mut self, b: u8) {
        let Some(c) = self.cmd else {
            return;
        };
        if matches!(c, 0x2c | 0x3c) {
            self.ram_byte(b);
            return;
        }
        self.params.push(b);
        let p = &self.params;
        let be = |i: usize| (u16::from(p[i]) << 8) | u16::from(p[i + 1]);
        match (c, p.len()) {
            (0x2a, 4) => {
                self.xs = be(0);
                self.xe = be(2);
            }
            (0x2b, 4) => {
                self.ys = be(0);
                self.ye = be(2);
            }
            (0x36, 1) => self.madctl = b,
            (0x3a, 1) => self.colmod = b,
            (0x35, 1) => self.te_on = true,
            _ => {}
        }
    }

    /// One bus write cycle: a command (`dc` low) or a parameter/pixel byte.
    pub fn bus_write(&mut self, dc: bool, b: u8) {
        if self.in_reset {
            self.smc_dropped += 1;
            return;
        }
        if dc {
            self.param(b);
        } else {
            self.command(b);
        }
    }

    /// One bus read cycle.
    pub fn bus_read(&mut self) -> u8 {
        self.read_q.pop_front().unwrap_or(0)
    }

    fn pin(&self, n: u32) -> bool {
        self.pa & (1 << n) != 0
    }

    /// Whether a bank 0 cycle reaches the panel's bus: PB0–7 and `strobe` (WR for a write, RD for a
    /// read) in their SMC function. A port the GPIO has not reported counts as routed (the
    /// behaviour without pin functions).
    fn smc_routed(&self, mux: PinMux, strobe: u32) -> bool {
        let a = self.fer[0].is_none_or(|f| smc_fn(f, mux.a, strobe));
        let b = self.fer[1].is_none_or(|f| (0..8).all(|n| smc_fn(f, mux.b, n)));
        a && b
    }

    /// CS during a bank 0 cycle: asserted by the SMC (`SMC0_AMS0`) when PA15 is in its SMC
    /// function, otherwise the line's level.
    fn smc_cs_low(&self, mux: PinMux) -> bool {
        self.fer[0].is_some_and(|f| smc_fn(f, mux.a, PIN_CS)) || !self.pin(PIN_CS)
    }

    /// A write cycle from the SMC (bank 0) with the ports' `PORT_MUX` `mux`: D/C from PA5,
    /// reaching nothing unless the bus pins are in their SMC function, dropped while CS is
    /// high. Returns whether the bytes reached the panel.
    pub fn smc_write(&mut self, bytes: &[u8], mux: PinMux) -> bool {
        if !self.smc_routed(mux, PIN_WR) {
            self.unrouted += bytes.len() as u64;
            return false;
        }
        if !self.smc_cs_low(mux) {
            self.smc_dropped += bytes.len() as u64;
            return false;
        }
        let dc = self.pin(self.pin_dc);
        if dc && !self.in_reset && matches!(self.cmd, Some(0x2c | 0x3c)) {
            self.ram_run(bytes);
        } else {
            for &b in bytes {
                self.bus_write(dc, b);
            }
        }
        true
    }

    /// A read cycle from the SMC (reads 0 when it does not reach the panel).
    pub fn smc_read(&mut self, mux: PinMux) -> u8 {
        if !self.smc_routed(mux, PIN_RD) {
            self.unrouted += 1;
            0
        } else if !self.smc_cs_low(mux) {
            0
        } else {
            self.bus_read()
        }
    }

    /// Port A or B's pins changed: `value` as `PORT_DATA` reads, `fer` the port's function
    /// enables, `mux` both ports' `PORT_MUX`. Returns a byte to drive onto PB0–7
    /// (bit-reversed for the GPIO bus) when RD fell.
    pub fn pins(&mut self, port: u8, value: u32, fer: u32, mux: PinMux, now_ns: u64) -> Option<u8> {
        match port {
            gpio::PORT_B => {
                self.pb = value;
                self.fer[1] = Some(fer & 0xffff);
                None
            }
            gpio::PORT_A => {
                let fer = fer & 0xffff;
                let held = self.pa;
                // The first report after an untold spell: the stored levels re-read under the
                // function enables now known, so that learning them is not itself an edge.
                let old = match self.fer[0] {
                    Some(_) => held,
                    None => port_a_lines(held, fer, mux.a, held),
                };
                self.fer[0] = Some(fer);
                let value = port_a_lines(value, fer, mux.a, held);
                self.pa = value;
                let rose = |n: u32| old & (1 << n) == 0 && value & (1 << n) != 0;
                let fell = |n: u32| old & (1 << n) != 0 && value & (1 << n) == 0;
                if fell(PIN_RESET) {
                    self.in_reset = true;
                    self.reset_low_ns = now_ns;
                }
                if rose(PIN_RESET) && self.in_reset {
                    self.in_reset = false;
                    if self.resets.len() < 64 {
                        self.resets.push(ResetPulse {
                            low_ns: self.reset_low_ns,
                            high_ns: now_ns,
                        });
                    }
                    self.registers_to_default();
                }
                let cs = !self.pin(PIN_CS);
                if rose(PIN_WR) && cs {
                    if self.fer[1].is_some_and(|f| f & BUS_PINS != 0) {
                        // PB0–7 not all GPIO: the byte is not the GPIO's to give
                        self.unrouted += 1;
                    } else {
                        let b = (self.pb as u8).reverse_bits();
                        self.bus_write(self.pin(self.pin_dc), b);
                    }
                }
                if fell(PIN_RD) && cs {
                    return Some(self.bus_read().reverse_bits());
                }
                None
            }
            _ => None,
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let mut g = Vec::with_capacity(self.gram.len() * 2);
        for &p in &self.gram {
            g.extend_from_slice(&p.to_le_bytes());
        }
        w.put_bytes(&g)?;
        match self.cmd {
            Some(c) => {
                w.put_u8(1)?;
                w.put_u8(c)?;
            }
            None => {
                w.put_u8(0)?;
                w.put_u8(0)?;
            }
        }
        w.put_bytes(&self.params)?;
        w.put_u32(self.log.len() as u32)?;
        for c in &self.log {
            w.put_u8(c.cmd)?;
            w.put_bytes(&c.params)?;
        }
        w.put_u64(self.commands)?;
        w.put_u64(self.ram_bytes)?;
        for v in [self.xs, self.xe, self.ys, self.ye, self.col, self.row] {
            w.put_u16(v)?;
        }
        w.put_bytes(&self.pix)?;
        w.put_u8(self.madctl)?;
        w.put_u8(self.colmod)?;
        let flags = u8::from(self.sleeping)
            | u8::from(self.display_on) << 1
            | u8::from(self.inverted) << 2
            | u8::from(self.te_on) << 3
            | u8::from(self.in_reset) << 4;
        w.put_u8(flags)?;
        w.put_u64(self.reset_low_ns)?;
        w.put_u32(self.resets.len() as u32)?;
        for r in &self.resets {
            w.put_u64(r.low_ns)?;
            w.put_u64(r.high_ns)?;
        }
        let q: Vec<u8> = self.read_q.iter().copied().collect();
        w.put_bytes(&q)?;
        w.put_bytes(&self.id)?;
        w.put_u32(self.pa)?;
        w.put_u32(self.pb)?;
        w.put_u64(self.smc_dropped)?;
        w.put_u64(self.te_pulses)?;
        // DSP2: the pin functions
        for f in self.fer {
            w.put_u8(u8::from(f.is_some()))?;
            w.put_u32(f.unwrap_or(0))?;
        }
        w.put_u64(self.cpu_writes)?;
        w.put_u64(self.unrouted)
    }

    /// `v2`: a `DSP2` snapshot, with the pin-function state after the `DSP1` fields; a `DSP1` one
    /// leaves the ports untold (re-learnt from the GPIO, [`Display`]) and the counts at zero.
    fn restore(&mut self, r: &mut dyn Read, v2: bool) -> std::io::Result<()> {
        let g = r.get_bytes((GRAM_W * GRAM_H * 2) as usize)?;
        if g.len() != self.gram.len() * 2 {
            return Err(cpu_api::snap::invalid("display: GRAM size"));
        }
        for (p, b) in self.gram.iter_mut().zip(g.as_chunks::<2>().0) {
            *p = u16::from_le_bytes(*b);
        }
        let has = r.get_u8()? != 0;
        let c = r.get_u8()?;
        self.cmd = has.then_some(c);
        self.params = r.get_bytes(1 << 16)?;
        self.log.clear();
        for _ in 0..r.get_u32()? {
            let cmd = r.get_u8()?;
            let params = r.get_bytes(1 << 16)?;
            self.log.push(Command { cmd, params });
        }
        self.commands = r.get_u64()?;
        self.ram_bytes = r.get_u64()?;
        for v in [
            &mut self.xs,
            &mut self.xe,
            &mut self.ys,
            &mut self.ye,
            &mut self.col,
            &mut self.row,
        ] {
            *v = r.get_u16()?;
        }
        self.pix = r.get_bytes(4)?;
        self.madctl = r.get_u8()?;
        self.colmod = r.get_u8()?;
        let f = r.get_u8()?;
        self.sleeping = f & 1 != 0;
        self.display_on = f & 2 != 0;
        self.inverted = f & 4 != 0;
        self.te_on = f & 8 != 0;
        self.in_reset = f & 16 != 0;
        self.reset_low_ns = r.get_u64()?;
        self.resets.clear();
        for _ in 0..r.get_u32()? {
            let low_ns = r.get_u64()?;
            let high_ns = r.get_u64()?;
            self.resets.push(ResetPulse { low_ns, high_ns });
        }
        self.read_q = r.get_bytes(1 << 16)?.into_iter().collect();
        let id = r.get_bytes(3)?;
        self.id.copy_from_slice(&id[..3.min(id.len())]);
        self.pa = r.get_u32()?;
        self.pb = r.get_u32()?;
        self.smc_dropped = r.get_u64()?;
        self.te_pulses = r.get_u64()?;
        self.fer = [None; 2];
        self.cpu_writes = 0;
        self.unrouted = 0;
        if v2 {
            for f in &mut self.fer {
                let told = r.get_u8()? != 0;
                let v = r.get_u32()?;
                *f = told.then_some(v);
            }
            self.cpu_writes = r.get_u64()?;
            self.unrouted = r.get_u64()?;
        }
        Ok(())
    }
}

/// The shared handle on the panel: the [`Display`] device and the memory DMA write it, the
/// front end reads it.
#[derive(Clone, Debug, Default)]
pub struct DisplayView(Rc<RefCell<Panel>>);

impl DisplayView {
    /// A new panel.
    pub fn new(panel: Panel) -> DisplayView {
        DisplayView(Rc::new(RefCell::new(panel)))
    }

    /// What the panel shows now.
    pub fn frame(&self) -> Frame {
        self.0.borrow().frame()
    }

    /// Read the panel's state.
    pub fn with<R>(&self, f: impl FnOnce(&Panel) -> R) -> R {
        f(&self.0.borrow())
    }

    pub(crate) fn with_mut<R>(&self, f: impl FnOnce(&mut Panel) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }
}

const TE_RISE: u64 = 1 << 62;
const TE_FALL: u64 = 2 << 62;

/// The display device: SMC0's registers, bank 0's window, the panel's GPIO lines and its TE
/// output.
pub struct Display {
    panel: DisplayView,
    gpio: Option<DeviceId>,
    frame_ns: u64,
    te_width_ns: u64,
    te_running: bool,
    te_gen: u64,
    /// The panel has not been told a port's pins (after a restore from a `DSP1` snapshot): ask
    /// the GPIO for them at the next callback. Derived from the panel, not snapshotted.
    resync: bool,
}

impl Display {
    /// A display on `panel`, its lines on `gpio` (subscribed at reset; `None` leaves the panel
    /// with the SMC path only, CS and D/C as the panel's last pin state).
    pub fn new(panel: DisplayView, gpio: Option<DeviceId>) -> Display {
        Display {
            panel,
            gpio,
            frame_ns: DEFAULT_FRAME_NS,
            te_width_ns: DEFAULT_TE_WIDTH_NS,
            te_running: false,
            te_gen: 0,
            resync: false,
        }
    }

    /// After a restore that left the panel untold of its pins, subscribe again: the GPIO
    /// answers with every port's state, which the panel takes without an edge.
    fn resync(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.resync {
            self.resync = false;
            if let Some(g) = self.gpio {
                ctx.notify(g, gpio::subscribe_token());
            }
        }
    }

    /// The TE period and high time.
    pub fn set_te_timing(&mut self, frame_ns: u64, width_ns: u64) {
        self.frame_ns = frame_ns.max(2);
        self.te_width_ns = width_ns.clamp(1, self.frame_ns - 1);
    }

    fn te_pin(&self, ctx: &mut DeviceCtx<'_>, high: bool) {
        if let Some(g) = self.gpio {
            ctx.notify(g, Gpio::quiet_input_token(gpio::PORT_A, 1 << PIN_TE, high));
        }
    }

    fn update_te(&mut self, ctx: &mut DeviceCtx<'_>) {
        let want = self.panel.with(|p| p.te_active());
        if want && !self.te_running {
            self.te_running = true;
            self.te_gen += 1;
            ctx.schedule(self.frame_ns, TE_RISE | self.te_gen);
        } else if !want && self.te_running {
            self.te_running = false;
            self.te_gen += 1;
            self.te_pin(ctx, false);
        }
    }
}

/// `SMC0_B0CTL.EN` (bit 0): HRM Table 10-3 (p. 348), accesses to a disabled bank 0 "return an
/// error response".
fn bank0_enabled(ctx: &DeviceCtx<'_>) -> bool {
    ctx.backing_u32(SMC0_B0CTL) & 1 != 0
}

impl Device for Display {
    fn name(&self) -> &str {
        "display"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(SMC0_BASE, 0x48), Range::new(BANK0, BANK0_SIZE)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        // HRM Figures 10-13–10-15 (pp. 347–351): bank 0's reset values, EN clear
        ctx.set_backing_u32(SMC0_B0CTL, 0x0100_0000);
        ctx.set_backing_u32(SMC0_B0TIM, 0x0101_0101);
        ctx.set_backing_u32(SMC0_B0ETIM, 0x0002_0200);
        if let Some(g) = self.gpio {
            ctx.notify(g, gpio::subscribe_token());
        }
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        // a window claim answering `Backing` faults: the disabled bank's error response
        self.resync(ctx);
        if addr < BANK0 || !bank0_enabled(ctx) {
            return MmrRead::Backing;
        }
        let mux = PinMux::read(ctx);
        let mut v = 0u64;
        self.panel.with_mut(|p| {
            for i in 0..width.bytes() {
                v |= u64::from(p.smc_read(mux)) << (8 * i);
            }
        });
        MmrRead::Value(v)
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        self.resync(ctx);
        if addr < BANK0 || !bank0_enabled(ctx) {
            return MmrWrite::Backing;
        }
        let bytes = value.to_le_bytes();
        let mux = PinMux::read(ctx);
        // a core access (the memory DMA writes the panel directly): counted when it arrives
        self.panel.with_mut(|p| {
            if p.smc_write(&bytes[..usize::from(width.bytes())], mux) {
                p.cpu_writes += 1;
            }
        });
        self.update_te(ctx);
        MmrWrite::Handled
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        self.resync(ctx);
        let Some(gpio::Pins {
            port, value, fer, ..
        }) = gpio::decode_pin_token(token)
        else {
            return;
        };
        let now = ctx.now_ns();
        let mux = PinMux::read(ctx);
        let drive = self.panel.with_mut(|p| p.pins(port, value, fer, mux, now));
        if let (Some(b), Some(g)) = (drive, self.gpio) {
            ctx.notify(g, Gpio::quiet_input_token(gpio::PORT_B, u32::from(b), true));
            ctx.notify(
                g,
                Gpio::quiet_input_token(gpio::PORT_B, u32::from(!b), false),
            );
        }
        self.update_te(ctx);
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        self.resync(ctx);
        if token & !(3 << 62) != self.te_gen || !self.te_running {
            return;
        }
        if token & TE_RISE != 0 {
            self.panel.with_mut(|p| p.te_pulses += 1);
            self.te_pin(ctx, true);
            ctx.schedule(self.te_width_ns, TE_FALL | self.te_gen);
        } else {
            self.te_pin(ctx, false);
            ctx.schedule(self.frame_ns - self.te_width_ns, TE_RISE | self.te_gen);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"DSP2")?;
        self.panel.with(|p| p.snapshot(w))?;
        w.put_u8(u8::from(self.te_running))?;
        w.put_u64(self.te_gen)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact(&mut tag)?;
        let v2 = match &tag {
            b"DSP2" => true,
            b"DSP1" => false,
            _ => return Err(cpu_api::snap::invalid("display: snapshot tag")),
        };
        self.panel.with_mut(|p| p.restore(r, v2))?;
        self.te_running = r.get_u8()? != 0;
        self.te_gen = r.get_u64()?;
        self.resync = self.gpio.is_some() && self.panel.with(Panel::pins_untold);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chip::testing::{bitbang, display_rig, display_rig_with, DisplayRig};
    use crate::gpio::{reg, DATA, DATA_CLR, DATA_SET, PORT_A};
    use crate::testutil::*;
    use cpu_api::Bus;

    #[test]
    fn visible_rows_are_the_visible_frame() {
        let mut p = Panel::new();
        for (i, px) in p.gram.iter_mut().enumerate() {
            *px = (i as u16).wrapping_mul(0x9e37);
        }
        let rows: Vec<u16> = p.visible_rows().flatten().copied().collect();
        let f = p.frame();
        assert_eq!(rows, f.visible());
        assert_eq!(p.showing(), f.display_on && !f.sleeping);
    }

    /// The whole-pixel memory-write path (`ram_run`) against one byte per bus cycle: random
    /// windows, colour modes, orientations and chunkings, a pending half pixel included.
    #[test]
    fn pixel_runs_equal_byte_cycles() {
        let mut s = 0x853c_49e6_748f_ea9bu64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for round in 0..1500 {
            let mut p = Panel::new();
            p.in_reset = false;
            p.pa = 1 << PIN_DC;
            p.fer = [Some(1 << PIN_WR), Some(BUS_PINS)];
            p.cmd = Some(if rnd() & 1 != 0 { 0x2c } else { 0x3c });
            p.colmod = [0x55, 0x66, 0x06, 0x05][(rnd() % 4) as usize];
            p.madctl = rnd() as u8;
            p.xs = (rnd() % 330) as u16;
            p.xe = p.xs + (rnd() % 20) as u16;
            p.ys = (rnd() % 490) as u16;
            p.ye = p.ys + (rnd() % 20) as u16;
            p.col = p.xs;
            p.row = p.ys;
            if rnd() % 4 == 0 {
                // the window moved under a write that goes on (`RAMWRC`)
                p.col = (rnd() % 330) as u16;
                p.row = (rnd() % 490) as u16;
            }
            let mut q = p.clone();
            for _ in 0..20 {
                let n = (rnd() % 150) as usize;
                let data: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
                assert!(p.smc_write(&data, PinMux::SMC));
                for b in &data {
                    q.smc_write(std::slice::from_ref(b), PinMux::SMC);
                }
                assert!(p == q, "round {round}");
            }
        }
    }

    /// The panel set-up `display_init` sends, as observed on the firmware
    /// (the command order and the documented values; the power, VCOM, DOCA and gamma bytes here
    /// are placeholders, not the firmware's).
    pub fn init_sequence() -> Vec<Command> {
        let c = |cmd: u8, params: &[u8]| Command {
            cmd,
            params: params.to_vec(),
        };
        vec![
            c(0x11, &[]),
            c(0x28, &[]),
            c(0xf0, &[0xc3]),
            c(0xf0, &[0x96]),
            c(0x36, &[0x98]),
            c(0x3a, &[0x55]),
            c(0xb4, &[0x01]),
            c(0xb6, &[0x80, 0x02, 0x3b]),
            c(0xc0, &[0x80, 0x10]),
            c(0xc1, &[0x13]),
            c(0xc2, &[0xa7]),
            c(0xc5, &[0x09]),
            c(0xe8, &[1, 2, 3, 4, 5, 6, 7, 8]),
            c(0xb9, &[0x02, 0xe0]),
            c(0xe0, &[0x10; 14]),
            c(0xe1, &[0x20; 14]),
            c(0xf0, &[0x3c]),
            c(0xf0, &[0x69]),
            c(0x35, &[0x00]),
            c(0x21, &[]),
            c(0x2a, &[0x00, 49, 0x01, 0x10]),
            c(0x2b, &[0x00, 0x00, 0x01, 0xdf]),
            c(0x29, &[]),
        ]
    }

    /// spiboot's reset pulse: PA8 low for 4000 cycles (10 µs at 400 MHz).
    fn reset_pulse(rig: &mut DisplayRig) {
        w32(
            &mut rig.b,
            reg(PORT_A, crate::gpio::DIR_SET),
            1 << PIN_RESET,
        );
        w32(&mut rig.b, reg(PORT_A, DATA_SET), 1 << PIN_RESET);
        let t = rig.b.timeline().now() + 1_000;
        run_events(&mut rig.b, t);
        w32(&mut rig.b, reg(PORT_A, DATA_CLR), 1 << PIN_RESET);
        let t0 = rig.b.timeline().now();
        run_events(&mut rig.b, t0 + 10_000);
        w32(&mut rig.b, reg(PORT_A, DATA_SET), 1 << PIN_RESET);
    }

    /// Reset values from the register diagrams: Figure 10-13 `SMC_B0CTL` `0x0100_0000` (bit 24,
    /// reserved, set), Figure 10-14 `SMC_B0ETIM` `0x0002_0200`, Figure 10-15 `SMC_B0TIM`
    /// `0x0101_0101` (pp. 347–351). EN is clear: the bank starts disabled.
    #[test]
    fn smc0_bank0_reset_values() {
        let mut rig = display_rig();
        assert_eq!(r32(&mut rig.b, SMC0_B0CTL), 0x0100_0000);
        assert_eq!(r32(&mut rig.b, SMC0_B0ETIM), 0x0002_0200);
        assert_eq!(r32(&mut rig.b, SMC0_B0TIM), 0x0101_0101);
    }

    /// HRM Table 10-3 (p. 348): `SMC_B0CTL.EN` "enables accesses to the memory in bank 0. When
    /// this bit is disabled, accesses to bank 0 return an error response." Out of reset
    /// (EN 0) a core access to the bank faults and reaches no panel; with `B0CTL = 1` (as
    /// the OS's SMC set-up at `0x8c0c8e50` writes it) it is a write cycle; clearing EN again faults
    /// again.
    #[test]
    fn bank0_needs_b0ctl_en() {
        let mut rig = display_rig();
        bitbang::pins_init(&mut rig.b);
        bitbang::to_smc(&mut rig.b);
        bitbang::cs(&mut rig.b, true);
        w32(&mut rig.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
        assert!(rig.b.write(BANK0, Width::B1, 0x11).is_err(), "EN 0: write");
        assert!(rig.b.read(BANK0, Width::B1).is_err(), "EN 0: read");
        assert!(rig.panel.with(|p| p.commands().is_empty()));
        w32(&mut rig.b, SMC0_B0CTL, 1);
        assert_eq!(r32(&mut rig.b, SMC0_B0CTL), 1, "B0CTL reads back");
        rig.b.write(BANK0, Width::B1, 0x11).unwrap();
        rig.b.write(BANK0, Width::B1, 0x00).unwrap();
        assert_eq!(rig.panel.with(|p| p.commands().len()), 1);
        w32(&mut rig.b, SMC0_B0CTL, 0);
        assert!(rig.b.write(BANK0 + 4, Width::B4, 0).is_err(), "EN cleared");
    }

    /// The init sequence over the GPIO bit-bang path (with the ID reads and the reset pulse)
    /// and the same bytes through SMC bank 0 parse to the same command log.
    #[test]
    fn init_sequence_over_gpio_and_over_smc() {
        let mut rig = display_rig();
        rig.panel.with_mut(|p| p.set_id([0x11, 0x22, 0x33]));
        reset_pulse(&mut rig);
        let pulses = rig.panel.with(|p| p.resets().to_vec());
        let last = pulses.last().unwrap();
        assert_eq!(last.high_ns - last.low_ns, 10_000, "the 4000-cycle pulse");
        bitbang::pins_init(&mut rig.b);
        // the OS's ID reads at 0x8c0c94b8: (4, ...) and (0xd3, ...)
        bitbang::cs(&mut rig.b, true);
        bitbang::cmd(&mut rig.b, 0x04);
        let id: Vec<u8> = (0..4).map(|_| bitbang::read(&mut rig.b)).collect();
        assert_eq!(id, [0, 0x11, 0x22, 0x33]);
        bitbang::cmd(&mut rig.b, 0xd3);
        let id4: Vec<u8> = (0..4).map(|_| bitbang::read(&mut rig.b)).collect();
        assert_eq!(id4, [0, 0x00, 0x77, 0x96]);
        for c in init_sequence() {
            bitbang::cmd(&mut rig.b, c.cmd);
            for &p in &c.params {
                bitbang::param(&mut rig.b, p);
            }
        }
        bitbang::cmd(&mut rig.b, 0x00); // a NOP closes the last record
        let got = rig.panel.with(|p| p.commands().to_vec());
        let mut want = vec![
            Command {
                cmd: 0x04,
                params: vec![],
            },
            Command {
                cmd: 0xd3,
                params: vec![],
            },
        ];
        want.extend(init_sequence());
        assert_eq!(got, want);
        let f = rig.panel.frame();
        assert!(f.display_on && !f.sleeping && f.inverted);
        assert_eq!(f.madctl, 0x98);
        // the same bytes as SMC write cycles, D/C from PA5
        let mut smc = display_rig();
        w32(&mut smc.b, SMC0_B0CTL, 1); // SMC set-up at 0x8c0c8e50: bank 0 enabled
        bitbang::pins_init(&mut smc.b);
        bitbang::to_smc(&mut smc.b); // the bus pins and WR on the SMC
        bitbang::cs(&mut smc.b, true);
        for c in init_sequence() {
            w32(&mut smc.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
            smc.b.write(BANK0, Width::B1, u64::from(c.cmd)).unwrap();
            w32(&mut smc.b, reg(PORT_A, DATA_SET), 1 << PIN_DC);
            for &p in &c.params {
                smc.b.write(BANK0, Width::B1, u64::from(p)).unwrap();
            }
        }
        w32(&mut smc.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
        smc.b.write(BANK0, Width::B1, 0).unwrap();
        assert_eq!(smc.panel.with(|p| p.commands().to_vec()), init_sequence());
        // pixels as bank 0 write cycles: RAMWR, then byte, halfword and word cycles (each split
        // into bytes low first); MADCTL 0x98 puts window row 0 at GRAM row 479
        w32(&mut smc.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
        smc.b.write(BANK0, Width::B1, 0x2c).unwrap();
        w32(&mut smc.b, reg(PORT_A, DATA_SET), 1 << PIN_DC);
        smc.b.write(BANK0, Width::B1, 0xa1).unwrap();
        smc.b.write(BANK0 + 1, Width::B1, 0xb2).unwrap();
        smc.b.write(BANK0, Width::B2, 0xd4c3).unwrap();
        smc.b.write(BANK0, Width::B4, 0x4433_2211).unwrap();
        let f = smc.panel.frame();
        assert_eq!(
            [
                f.pixel(49, 479),
                f.pixel(50, 479),
                f.pixel(51, 479),
                f.pixel(52, 479)
            ],
            [0xa1b2, 0xc3d4, 0x1122, 0x3344]
        );
        assert_eq!(f.pixel(49, 0), 0);
        assert_eq!(smc.panel.with(|p| p.ram_bytes()), 8);
        // with CS high the bank's cycles do not reach the panel
        bitbang::cs(&mut smc.b, false);
        smc.b.write(BANK0, Width::B2, 0x1234).unwrap();
        assert_eq!(smc.panel.with(|p| p.dropped()), 2);
    }

    /// PA8 is the panel's reset and a board strap. `// observed:` the OS samples its straps
    /// at about 0.75 s (master, the code around `0x8d5c213c`: `PORTA_DIR_CLR`/`INEN_SET`
    /// `0x105`, a `PORTA_DATA` read) after the bootloader has initialised the panel, and later
    /// drives PA8 high again (its pin set-up at `0x8c0c9020`) without re-initialising it (its TE
    /// set-up at `0x8c0c97f4` takes its "init_pt2 already done" path from the bootloader's
    /// record at `0x8fffff00` + 0x28). While
    /// PA8 is an input the panel sees the strap's level: pulled down, the panel resets (TE
    /// off, display off) and stays dark; pulled up, it keeps running.
    #[test]
    fn a_strap_read_resets_the_panel_only_when_pa8_is_pulled_down() {
        use crate::gpio::{DIR_CLR, DIR_SET};
        for (pulled_up, inputs) in [(false, 0x4), (true, 0x4 | 1 << PIN_RESET)] {
            let mut rig = display_rig_with([inputs, 0, 0x20]);
            bitbang::pins_init(&mut rig.b);
            bitbang::cs(&mut rig.b, true);
            bitbang::cmd(&mut rig.b, 0x11); // SLPOUT
            bitbang::cmd(&mut rig.b, 0x35); // TEON
            bitbang::param(&mut rig.b, 0x00);
            bitbang::cmd(&mut rig.b, 0x29); // DISPON
            bitbang::cs(&mut rig.b, false);
            let t0 = rig.b.timeline().now();
            run_events(&mut rig.b, t0 + DEFAULT_FRAME_NS + 1);
            assert_eq!(rig.panel.frame().te_pulses, 1);
            let before = rig.panel.with(|p| p.resets().len());
            // the OS's strap read: PA0, PA2, PA8 inputs, sampled, then back to outputs
            w32(&mut rig.b, reg(PORT_A, DIR_CLR), 0x105);
            w32(&mut rig.b, reg(PORT_A, 0x2c), 0x105); // INEN_CLR
            w32(&mut rig.b, reg(PORT_A, 0x28), 0x105); // INEN_SET
            let straps = r32(&mut rig.b, reg(PORT_A, DATA));
            assert_eq!(straps & (1 << PIN_RESET) != 0, pulled_up);
            let t1 = rig.b.timeline().now();
            run_events(&mut rig.b, t1 + 2 * DEFAULT_FRAME_NS);
            w32(&mut rig.b, reg(PORT_A, DIR_SET), 1 << PIN_RESET);
            bitbang::pins_init(&mut rig.b);
            run_events(&mut rig.b, t1 + 5 * DEFAULT_FRAME_NS);
            let f = rig.panel.frame();
            let resets = rig.panel.with(|p| p.resets().len()) - before;
            if pulled_up {
                assert_eq!(resets, 0, "no reset pulse");
                assert!(f.display_on && !f.sleeping);
                assert!(f.te_pulses >= 5, "TE keeps pulsing: {}", f.te_pulses);
            } else {
                assert_eq!(resets, 1, "the strap read is a reset pulse");
                assert!(!f.display_on && f.sleeping);
                assert!(f.te_pulses <= 3, "TE stopped: {}", f.te_pulses);
            }
        }
    }

    /// TEON makes PA7 pulse once per frame period; TEOFF stops it.
    #[test]
    fn te_line_pulses_at_the_frame_rate() {
        let mut rig = display_rig();
        bitbang::pins_init(&mut rig.b);
        // PA7's input enabled, as on the unit (port A's `INEN` 0xc0): `DATA` reads the pin only
        // where `INEN` is set
        w32(&mut rig.b, reg(PORT_A, 0x28), 0x80); // INEN_SET
        bitbang::cs(&mut rig.b, true);
        bitbang::cmd(&mut rig.b, 0x35);
        bitbang::param(&mut rig.b, 0x00);
        let t0 = rig.b.timeline().now();
        let pa7 = |b: &mut bus::SystemBus| r32(b, reg(PORT_A, DATA)) & (1 << PIN_TE) != 0;
        assert!(!pa7(&mut rig.b));
        run_events(&mut rig.b, t0 + DEFAULT_FRAME_NS + 1);
        assert!(pa7(&mut rig.b), "high in V-blank");
        run_events(&mut rig.b, t0 + DEFAULT_FRAME_NS + DEFAULT_TE_WIDTH_NS + 1);
        assert!(!pa7(&mut rig.b));
        run_events(&mut rig.b, t0 + 3 * DEFAULT_FRAME_NS + 1);
        assert_eq!(rig.panel.frame().te_pulses, 3);
        // with PINT2 armed as the OS arms it (PA7 rising edge), each TE rise raises SID 0x16
        use crate::pint::{self, PINT0_SID};
        w32(&mut rig.b, pint::reg(2, pint::INV_CLR), 1 << PIN_TE);
        w32(&mut rig.b, pint::reg(2, pint::EDGE_SET), 1 << PIN_TE);
        w32(&mut rig.b, pint::reg(2, pint::LATCH), 0xffff_ffff);
        w32(&mut rig.b, pint::reg(2, pint::MSK_SET), 1 << PIN_TE);
        rig.log.borrow_mut().clear();
        run_events(&mut rig.b, t0 + 4 * DEFAULT_FRAME_NS + 1);
        assert_eq!(model_lines(&rig.log), ["sec raise 16"]);
        assert_eq!(r32(&mut rig.b, crate::sec::CEC_SID), PINT0_SID + 2);
        w32(&mut rig.b, pint::reg(2, pint::LATCH), 1 << PIN_TE);
        w32(&mut rig.b, crate::sec::END, PINT0_SID + 2);
        w32(&mut rig.b, pint::reg(2, pint::MSK_CLR), 1 << PIN_TE);
        bitbang::cmd(&mut rig.b, 0x34);
        run_events(&mut rig.b, t0 + 6 * DEFAULT_FRAME_NS);
        assert_eq!(rig.panel.frame().te_pulses, 4, "TEOFF");
        assert!(
            model_lines(&rig.log).is_empty(),
            "quiet inputs: no log lines"
        );
        // snapshot round trip of the display device
        let id = rig.ids.display.unwrap();
        let mut s = Vec::new();
        rig.b.device(id).snapshot(&mut s).unwrap();
        let mut d2 = Display::new(DisplayView::new(Panel::new()), None);
        d2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        d2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
    }

    // The pins' function enables. The scenarios are the three ways a test image drove a real panel
    // (measured on a real unit), described, not copied.

    use crate::gpio::{DIR_SET, FER_CLR, FER_SET, MUX, PORT_B};

    /// The muxes for frames through the SMC: PB0–7 and PA14 on function 3.
    fn smc_muxes(b: &mut bus::SystemBus) {
        w32(b, reg(PORT_B, MUX), 0xffff);
        w32(b, reg(PORT_A, MUX), 3 << (2 * PIN_WR));
    }

    /// A command and its parameters over the GPIO bus.
    fn send(b: &mut bus::SystemBus, c: &Command) {
        bitbang::cmd(b, c.cmd);
        for &p in &c.params {
            bitbang::param(b, p);
        }
    }

    /// A short window, `RAMWR` and two pixels, as commands with parameters.
    fn two_pixels() -> Vec<Command> {
        let c = |cmd: u8, params: &[u8]| Command {
            cmd,
            params: params.to_vec(),
        };
        vec![
            c(0x3a, &[0x55]),
            c(0x2a, &[0, 49, 0, 50]),
            c(0x2b, &[0, 0, 0, 0]),
            c(0x2c, &[0x12, 0x34, 0xab, 0xcd]),
        ]
    }

    /// Build 2: the bus pins (PB0–7) back on GPIO, but WR (PA14) left in its SMC function
    /// (FER set, MUX 3) while commands are strobed by `PORTA_DATA` writes. A pin with its FER
    /// bit set does not follow `PORT_DATA` (HRM pp. 830–831), so no WR edge reaches the panel:
    /// nothing is received and nothing is drawn. Control: with PA14's FER cleared the same
    /// strobes draw.
    #[test]
    fn build2_wr_strobed_by_port_data_with_pa14_in_smc_function_draws_nothing() {
        let mut rig = display_rig();
        smc_muxes(&mut rig.b);
        bitbang::pins_init(&mut rig.b);
        bitbang::to_smc(&mut rig.b);
        // PB0-7 to GPIO, PA14 stays in its SMC function
        w32(&mut rig.b, reg(PORT_B, FER_CLR), 0xff);
        bitbang::cs(&mut rig.b, true);
        for c in two_pixels() {
            send(&mut rig.b, &c);
        }
        rig.panel.with(|p| {
            assert_eq!(p.command_count(), 0, "no command received");
            assert_eq!(p.ram_bytes(), 0, "nothing drawn");
            assert_eq!(p.unrouted(), 0, "no WR edge at all");
        });
        assert_eq!(rig.panel.frame().pixel(49, 0), 0);
        // control: PA14 to GPIO (its latch is high from pins_init), the same strobes draw
        w32(&mut rig.b, reg(PORT_A, FER_CLR), 1 << PIN_WR);
        for c in two_pixels() {
            send(&mut rig.b, &c);
        }
        bitbang::cmd(&mut rig.b, 0x00);
        let f = rig.panel.frame();
        assert_eq!([f.pixel(49, 0), f.pixel(50, 0)], [0x1234, 0xabcd]);
        let got = rig.panel.with(|p| p.commands().to_vec());
        let mut want = two_pixels();
        want[3].params.clear(); // RAMWR's pixels are counted, not logged
        assert_eq!(got, want);
    }

    /// Build 3: the panel set up over GPIO, the pins then handed to peripheral functions as a
    /// frame path leaves them (PB0–7 and WR on the SMC; CS on the SMC's select and D/C on
    /// another function here, so that every pin changes hands), then taken back to GPIO with
    /// each pin's latch (and direction) set first and its FER cleared after, the HRM's "set or
    /// clear the internal flip-flop first ... to avoid volatile levels" (p. 830). The bytes
    /// then strobed arrive exactly, with no glitch byte. Negative control: the FER cleared
    /// while WR's and CS's latches are still low (CS asserted, WR low), so that setting WR's
    /// latch afterwards is a rising edge that latches what PB0–7's latch holds: a glitch byte,
    /// which the log shows.
    #[test]
    fn build3_pins_to_gpio_latch_first_draw_byte_exact() {
        for latch_first in [true, false] {
            let mut rig = display_rig();
            bitbang::pins_init(&mut rig.b);
            smc_muxes(&mut rig.b);
            let ma = r32(&mut rig.b, reg(PORT_A, MUX));
            w32(&mut rig.b, reg(PORT_A, MUX), ma | 3 << (2 * PIN_CS));
            let pa = 1 << PIN_WR | 1 << PIN_CS | 1 << PIN_DC;
            w32(&mut rig.b, reg(PORT_B, FER_SET), 0xff);
            w32(&mut rig.b, reg(PORT_A, FER_SET), pa);
            w32(&mut rig.b, reg(PORT_B, DATA), 0xa5); // whatever PB's latch last held
            w32(&mut rig.b, reg(PORT_A, DATA_CLR), pa); // and port A's
            if latch_first {
                w32(&mut rig.b, reg(PORT_B, DATA_CLR), 0xff);
                w32(&mut rig.b, reg(PORT_B, DIR_SET), 0xff);
                w32(&mut rig.b, reg(PORT_A, DATA_SET), pa);
                w32(&mut rig.b, reg(PORT_A, DIR_SET), pa);
                w32(&mut rig.b, reg(PORT_B, FER_CLR), 0xff);
                w32(&mut rig.b, reg(PORT_A, FER_CLR), pa);
            } else {
                w32(&mut rig.b, reg(PORT_B, FER_CLR), 0xff);
                w32(&mut rig.b, reg(PORT_A, FER_CLR), pa); // WR falls, CS asserted
                w32(&mut rig.b, reg(PORT_A, DATA_SET), 1 << PIN_WR); // WR rises
                w32(&mut rig.b, reg(PORT_A, DATA_SET), pa);
                w32(&mut rig.b, reg(PORT_B, DATA_CLR), 0xff);
            }
            let handover = rig.panel.with(|p| p.command_count());
            assert_eq!(
                handover,
                u64::from(!latch_first),
                "bytes from the hand-over"
            );
            bitbang::cs(&mut rig.b, true);
            for c in two_pixels() {
                send(&mut rig.b, &c);
            }
            bitbang::cmd(&mut rig.b, 0x00);
            let got = rig.panel.with(|p| p.commands().to_vec());
            let mut want = two_pixels();
            want[3].params.clear(); // the closing NOP stays open, unlogged
            if latch_first {
                assert_eq!(got, want, "byte-exact, no glitch");
                let f = rig.panel.frame();
                assert_eq!([f.pixel(49, 0), f.pixel(50, 0)], [0x1234, 0xabcd]);
                assert_eq!(rig.panel.with(|p| p.unrouted()), 0);
            } else {
                assert_eq!(got.len(), want.len() + 1, "a glitch byte: {got:x?}");
                assert_eq!(got[0].cmd, 0xa5u8.reverse_bits(), "PB0-7's stale latch");
                assert_eq!(&got[1..], &want[..]);
            }
        }
    }

    /// A bank 0 write cycle reaches the panel only with PB0–7 and WR in their SMC function
    /// (FER set and MUX 3, data sheet Tables 8/9): with the pins on GPIO, with FER set but
    /// another function selected, or with WR alone on GPIO, it reaches nothing and is counted.
    /// With PA15 in its SMC function (`SMC0_AMS0`) the SMC asserts CS whatever its latch.
    #[test]
    fn bank_writes_reach_the_panel_only_with_the_bus_pins_on_the_smc() {
        let mut rig = display_rig();
        w32(&mut rig.b, SMC0_B0CTL, 1);
        smc_muxes(&mut rig.b);
        bitbang::pins_init(&mut rig.b);
        bitbang::cs(&mut rig.b, true);
        let cmd = |b: &mut bus::SystemBus, c: u8| {
            w32(b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
            b.write(BANK0, Width::B1, u64::from(c)).unwrap();
            w32(b, reg(PORT_A, DATA_SET), 1 << PIN_DC);
        };
        let count = |rig: &DisplayRig| rig.panel.with(|p| (p.command_count(), p.unrouted()));
        cmd(&mut rig.b, 0x11);
        assert_eq!(
            count(&rig),
            (0, 1),
            "pins on GPIO (MUX 3 alone does nothing)"
        );
        bitbang::to_smc(&mut rig.b);
        w32(&mut rig.b, reg(PORT_B, MUX), 0x5555);
        cmd(&mut rig.b, 0x11);
        assert_eq!(count(&rig), (0, 2), "FER set, function 1");
        w32(&mut rig.b, reg(PORT_B, MUX), 0xffff);
        w32(&mut rig.b, reg(PORT_A, FER_CLR), 1 << PIN_WR);
        cmd(&mut rig.b, 0x11);
        assert_eq!(count(&rig), (0, 3), "WR on GPIO");
        w32(&mut rig.b, reg(PORT_A, FER_SET), 1 << PIN_WR);
        cmd(&mut rig.b, 0x11);
        assert_eq!(count(&rig), (1, 3), "on the SMC: received");
        // CS: the latch high drops the cycle; PA15 on AMS0 asserts it
        bitbang::cs(&mut rig.b, false);
        cmd(&mut rig.b, 0x29);
        assert_eq!(count(&rig), (1, 3));
        assert_eq!(rig.panel.with(|p| p.dropped()), 1);
        let ma = r32(&mut rig.b, reg(PORT_A, MUX));
        w32(&mut rig.b, reg(PORT_A, MUX), ma | 3 << (2 * PIN_CS));
        w32(&mut rig.b, reg(PORT_A, FER_SET), 1 << PIN_CS);
        cmd(&mut rig.b, 0x29);
        assert_eq!(count(&rig), (2, 3));
        // a read cycle needs RD (PA13) on the SMC as well
        assert_eq!(rig.b.read(BANK0, Width::B1).unwrap(), 0);
        assert_eq!(count(&rig).1, 4, "RD on GPIO: unrouted");
        // a GPIO strobe with PB0-7 on the SMC is not the GPIO's byte
        w32(&mut rig.b, reg(PORT_A, FER_CLR), 1 << PIN_WR | 1 << PIN_CS);
        bitbang::cs(&mut rig.b, true);
        bitbang::cmd(&mut rig.b, 0x28);
        assert_eq!(count(&rig), (2, 5));
    }

    /// CPU writes into bank 0 draw as before (the model stays optimistic) but are counted and
    /// named in the OS report; the memory DMA's are not counted, and a run without CPU writes
    /// or unrouted bytes reports nothing new.
    #[test]
    fn cpu_writes_into_the_bank_are_counted_and_reported() {
        let mut rig = display_rig();
        w32(&mut rig.b, SMC0_B0CTL, 1);
        smc_muxes(&mut rig.b);
        bitbang::pins_init(&mut rig.b);
        bitbang::to_smc(&mut rig.b);
        bitbang::cs(&mut rig.b, true);
        assert_eq!(rig.panel.with(Panel::report_lines), "");
        w32(&mut rig.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
        rig.b.write(BANK0, Width::B1, 0x3a).unwrap();
        w32(&mut rig.b, reg(PORT_A, DATA_SET), 1 << PIN_DC);
        rig.b.write(BANK0, Width::B1, 0x55).unwrap(); // COLMOD 16 bpp
        w32(&mut rig.b, reg(PORT_A, DATA_CLR), 1 << PIN_DC);
        rig.b.write(BANK0, Width::B1, 0x2c).unwrap();
        w32(&mut rig.b, reg(PORT_A, DATA_SET), 1 << PIN_DC);
        rig.b.write(BANK0, Width::B2, 0x3412).unwrap();
        rig.b.write(BANK0, Width::B4, 0xcdab_7856).unwrap();
        // as the memory DMA delivers (crate::mdma): not a CPU write
        let mux = PinMux::SMC;
        assert!(rig.panel.with_mut(|p| p.smc_write(&[1, 2], mux)));
        let f = rig.panel.frame();
        assert_eq!(f.pixel(0, 0), 0x1234, "drawn as before");
        rig.panel.with(|p| {
            assert_eq!(p.cpu_writes(), 5, "five accesses, of any width");
            assert_eq!(p.ram_bytes(), 8);
            assert_eq!(
                p.report_lines(),
                "display: 5 CPU writes into SMC0 bank 0 reached the panel (unproven on \
                 hardware: the model draws them, a real panel may not)\n"
            );
        });
        // an access that reaches nothing is not a CPU write that reached the panel
        bitbang::to_gpio(&mut rig.b);
        rig.b.write(BANK0, Width::B2, 0).unwrap();
        rig.panel.with(|p| {
            assert_eq!((p.cpu_writes(), p.unrouted()), (5, 2));
            assert!(p.report_lines().ends_with(
                "display: 2 bus bytes reached nothing (pins not in the function of the path \
                 that strobed them)\n"
            ));
        });
    }

    /// The pin-function state goes in the display's snapshot (`DSP2`), round trip byte for byte; a
    /// `DSP1` snapshot restores with the ports untold, behaves as without pin functions until the
    /// display's next callback re-subscribes, and learning the pins then is no edge.
    #[test]
    fn pin_state_snapshots_and_old_snapshots_relearn_it() {
        let mut rig = display_rig();
        w32(&mut rig.b, SMC0_B0CTL, 1);
        smc_muxes(&mut rig.b);
        bitbang::pins_init(&mut rig.b);
        bitbang::cs(&mut rig.b, true);
        bitbang::cmd(&mut rig.b, 0x2c);
        rig.b.write(BANK0, Width::B1, 0).unwrap(); // unrouted
        bitbang::to_smc(&mut rig.b);
        rig.b.write(BANK0, Width::B2, 0x0ff0).unwrap(); // a CPU write
        w32(&mut rig.b, reg(PORT_A, DATA_CLR), 1 << PIN_WR); // latch low, line high (SMC)
        let id = rig.ids.display.unwrap();
        let mut s = Vec::new();
        rig.b.device(id).snapshot(&mut s).unwrap();
        assert_eq!(&s[..4], b"DSP2");
        let mut d2 = Display::new(DisplayView::new(Panel::new()), None);
        d2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        d2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        assert_eq!(d2.panel.with(|p| (p.cpu_writes(), p.unrouted())), (1, 1));
        // the same state as a DSP1 snapshot: the pin-function tail (2 x 5 + 16 bytes) left out
        let tail = 9; // te_running, te_gen
        let pins_tail = 2 * 5 + 16;
        let mut old = b"DSP1".to_vec();
        old.extend_from_slice(&s[4..s.len() - tail - pins_tail]);
        old.extend_from_slice(&s[s.len() - tail..]);
        let mut fresh = display_rig();
        fresh.b.device_mut(id).restore(&mut old.as_slice()).unwrap();
        fresh.panel.with(|p| {
            assert!(p.pins_untold());
            assert_eq!((p.cpu_writes(), p.unrouted()), (0, 0));
        });
        let before = fresh.panel.with(|p| p.commands().to_vec());
        // the fresh rig's GPIO is at reset (all GPIO): restore it from the old rig's GPIO, as
        // a whole-bus restore would
        let mut g = Vec::new();
        rig.b.device(bus::DeviceId(1)).snapshot(&mut g).unwrap();
        fresh
            .b
            .device_mut(bus::DeviceId(1))
            .restore(&mut g.as_slice())
            .unwrap();
        // the next callback (a TE-less event: any GPIO report) re-subscribes
        let t = fresh.b.timeline().now();
        fresh.b.fire(id, 0);
        run_events(&mut fresh.b, t + 1);
        fresh.panel.with(|p| {
            assert!(!p.pins_untold(), "relearnt from the GPIO");
            assert_eq!(p.commands(), &before[..], "no edge from learning");
            assert_eq!(p.ram_bytes(), 2);
        });
    }

    /// The difference pin functions make on the stock boot (found on the factory boot workload):
    /// the pin set-up hands WR (PA14), then PB0–7, to the SMC a few hundred µs after reset, while
    /// CS (PA15) and D/C (PA5) are still undriven GPIO inputs. WR then goes high (the SMC's idle
    /// level); the board model reads an undriven pin at its injected input level, 0 for PA15, so CS
    /// counts as asserted and the panel latches one byte: a NOP (`00`, D/C low, PB0–7 low). With CS
    /// pulled up on the board it would not. Whether a real board's CS idles high is not known; the
    /// model keeps its input levels and the rule as they are.
    #[test]
    fn wr_to_the_smc_while_cs_is_undriven_latches_a_nop() {
        for (cs_pulled_up, nops) in [(false, 1), (true, 0)] {
            let inputs = if cs_pulled_up { 0x4 | 1 << PIN_CS } else { 0x4 };
            let mut rig = display_rig_with([inputs | 1 << PIN_RESET, 0, 0x20]);
            smc_muxes(&mut rig.b);
            // port A first, then PB0-7: the GPIO's PB latch (0) is the byte
            w32(&mut rig.b, reg(PORT_A, FER_SET), 1 << PIN_WR);
            w32(&mut rig.b, reg(PORT_B, FER_SET), 0xffff);
            rig.panel
                .with(|p| assert_eq!((p.command_count(), p.unrouted()), (nops, 0)));
        }
    }
}
