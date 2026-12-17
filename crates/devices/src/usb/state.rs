//! The controller's register state and what the hardware does to it: register reads and writes
//! byte by byte, the endpoint FIFOs, and the bus transactions a host peer makes. No `DeviceCtx`
//! in here: interrupts, DMA steps and peer polls are the device's (`mod.rs`). HRM citations are
//! in `mod.rs` and `docs/devices/usb.md`.

use super::peer::{Handshake, InResponse};
use super::*;
use cpu_api::snap::{SnapRead, SnapWrite};
use std::collections::VecDeque;
use std::io::{Read, Write};

/// Endpoints (`EPINFO` = `0xCC`: 12 Tx and 12 Rx, counting EP0).
pub(super) const NEP: usize = 12;
/// DMA master channels (`RAMINFO.DMACHANS` = 8).
pub(super) const NDMA: usize = 8;

/// Endpoint 0's control-transfer phase, as far as the hardware tracks it.
pub(super) const EP0_IDLE: u8 = 0;
/// A SETUP was taken; data and status stages follow.
pub(super) const EP0_BUSY: u8 = 1;
/// The last IN data packet (with `DATAEND`) went out; the host's zero-length OUT status follows.
pub(super) const EP0_STATUS_OUT: u8 = 2;

#[derive(Clone, Default)]
pub(super) struct Ep {
    pub txmaxp: u16,
    /// `CSR0` for EP0, `TXCSR` otherwise.
    pub txcsr: u16,
    pub rxmaxp: u16,
    pub rxcsr: u16,
    pub txtype: u8,
    pub txinterval: u8,
    pub rxtype: u8,
    pub rxinterval: u8,
    pub txfifosz: u8,
    pub rxfifosz: u8,
    pub txfifoaddr: u16,
    pub rxfifoaddr: u16,
    /// The Tx packet being loaded (or, with `TXPKTRDY`, waiting for an IN token).
    pub tx: Vec<u8>,
    /// The received packet still in the FIFO.
    pub rx: VecDeque<u8>,
    /// Size of the received packet when it arrived (for `AUTOCLR`).
    pub rx_len: u16,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Dma {
    pub ctl: u16,
    pub addr: u32,
    pub cnt: u32,
    /// When the channel's next step is due (an event is scheduled for it), if any.
    pub due: Option<u64>,
}

/// What an MMR byte offset decodes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Span {
    /// A modelled register: its base offset (in the flat space: the `INDEX` window and the
    /// indexed FIFO-configuration registers are resolved) and its size in bytes.
    Reg { base: u32, size: u32 },
    /// A byte of `FIFOn`.
    Fifo(usize),
    /// Not modelled: the bus's backing store.
    Backing,
}

/// Flat bases for the indexed FIFO-configuration registers (`0x62`–`0x67`), above the MMR window.
const XFIFOCFG: u32 = 0x1000;
/// An `INDEX` window access with `INDEX` ≥ 12: reads 0, writes ignored.
const DEAD: u32 = 0x2000;

pub(super) struct State {
    pub faddr: u8,
    pub power: u8,
    pub intrtx: u16,
    pub intrrx: u16,
    pub intrtxe: u16,
    pub intrrxe: u16,
    pub irq: u8,
    pub ien: u8,
    pub frame: u16,
    pub index: u8,
    pub testmode: u8,
    /// `DEV_CTL` bits 1:0 (`HOSTREQ`, `SESSION`); the rest is computed.
    pub devctl: u8,
    /// `EPINFO`..`SOFT_RST` (`0x78`–`0x7f`).
    pub misc: [u8; 8],
    pub vbus_ctl: u8,
    pub bat_chg: u8,
    pub phy_ctl: u8,
    pub eps: [Ep; NEP],
    pub dma: [Dma; NDMA],
    pub dma_irq: u8,
    pub ep0_phase: u8,
    pub ep0_dataend: bool,
    // scripted inputs: survive every reset (they are the outside world)
    pub vbus: u8,
    pub cable: bool,
    // side channels to the device, not state
    pub kick: bool,
    pub notes: Vec<String>,
}

pub(super) const MISC_RESET: [u8; 8] = [0xcc, 0x8c, 0x5c, 0x3c, 0x80, 0x77, 0x72, 0x00];

fn set_bit16(v: &mut u16, bit: u16, on: bool) {
    if on {
        *v |= bit;
    } else {
        *v &= !bit;
    }
}

impl State {
    pub fn new() -> State {
        State {
            faddr: 0,
            power: POWER_HSEN,
            intrtx: 0,
            intrrx: 0,
            intrtxe: 0x0fff,
            intrrxe: 0x0ffe,
            irq: 0,
            ien: 0,
            frame: 0,
            index: 0,
            testmode: 0,
            devctl: 0,
            misc: MISC_RESET,
            vbus_ctl: 0,
            bat_chg: 0,
            phy_ctl: 0,
            eps: Default::default(),
            dma: Default::default(),
            dma_irq: 0,
            ep0_phase: EP0_IDLE,
            ep0_dataend: false,
            vbus: 0,
            cable: false,
            kick: false,
            notes: Vec::new(),
        }
    }

    /// System reset (and `SOFT_RST`): every register to its Table A-77 value; the inputs stay.
    pub fn reset_registers(&mut self) {
        let (vbus, cable) = (self.vbus, self.cable);
        let notes = std::mem::take(&mut self.notes);
        *self = State::new();
        self.vbus = vbus;
        self.cable = cable;
        self.notes = notes;
        self.session_update();
    }

    // ---- levels -------------------------------------------------------------------------------

    /// `USB0_STAT` (SID 77): any enabled common, Tx or Rx interrupt.
    pub fn stat_level(&self) -> bool {
        self.irq & self.ien != 0
            || self.intrtx & self.intrtxe & 0x0fff != 0
            || self.intrrx & self.intrrxe & 0x0ffe != 0
    }

    /// The device is on the bus as the host sees it.
    pub fn attached(&self) -> bool {
        self.cable
            && self.devctl & DEV_CTL_SESSION != 0
            && self.power & POWER_SOFTCONN != 0
            && self.phy_ctl & PHY_CTL_EN != 0
            && self.phy_ctl & PHY_CTL_DIS == 0
    }

    /// B-device session rules (HRM p. 1263): the controller sets `SESSION` when VBUS rises above
    /// session-valid and clears it, with a disconnect interrupt, when VBUS falls below.
    pub fn session_update(&mut self) {
        if self.vbus >= 2 {
            self.devctl |= DEV_CTL_SESSION;
        } else if self.devctl & DEV_CTL_SESSION != 0 {
            self.devctl &= !DEV_CTL_SESSION;
            self.irq |= IRQ_DISCON;
            self.ep0_phase = EP0_IDLE;
            self.ep0_dataend = false;
        }
    }

    pub fn set_vbus(&mut self, level: u8) {
        self.vbus = level.min(3);
        self.session_update();
        self.kick = true;
    }

    pub fn set_cable(&mut self, plugged: bool) {
        self.cable = plugged;
        self.set_vbus(if plugged { 3 } else { 0 });
    }

    // ---- MMR decoding ---------------------------------------------------------------------------

    pub fn span(&self, off: u32) -> Span {
        let reg = |base, size| Span::Reg { base, size };
        match off {
            0x00 | 0x01 | 0x0a | 0x0b | 0x0e | 0x0f => reg(off, 1),
            0x02..=0x0d => reg(off & !1, 2),
            0x10..=0x1f => {
                if self.index as usize >= NEP {
                    return reg(DEAD, 1);
                }
                match self.ep_span(0x100 + 0x10 * u32::from(self.index) + (off - 0x10)) {
                    Span::Backing => reg(DEAD, 1),
                    s => s,
                }
            }
            0x20..=0x4f => Span::Fifo(((off - 0x20) / 4) as usize),
            0x60 | 0x62 | 0x63 => reg(XFIFOCFG + off, 1),
            0x64..=0x67 => reg(XFIFOCFG + (off & !1), 2),
            0x78..=0x7f => reg(off, 1),
            0x100..=0x1bf => self.ep_span(off),
            0x200..=0x203 => reg(0x200, 4),
            0x204..=0x27f if off & 0xc != 0 => reg(off & !3, 4),
            0x380 | 0x381 | 0x394 => reg(off, 1),
            _ => Span::Backing,
        }
    }

    fn ep_span(&self, off: u32) -> Span {
        match off & 0xf {
            0x0..=0x9 => Span::Reg {
                base: off & !1,
                size: 2,
            },
            _ => Span::Reg { base: off, size: 1 },
        }
    }

    /// A register's value, without side effects.
    pub fn peek(&self, base: u32) -> u32 {
        if base == DEAD {
            return 0;
        }
        if base >= XFIFOCFG {
            let e = &self.eps[(self.index as usize).min(NEP - 1)];
            return match base - XFIFOCFG {
                0x60 => self.dev_ctl().into(),
                0x62 => e.txfifosz.into(),
                0x63 => e.rxfifosz.into(),
                0x64 => e.txfifoaddr.into(),
                0x66 => e.rxfifoaddr.into(),
                _ => 0,
            };
        }
        match base {
            0x00 => self.faddr.into(),
            0x01 => self.power.into(),
            0x02 => self.intrtx.into(),
            0x04 => self.intrrx.into(),
            0x06 => self.intrtxe.into(),
            0x08 => self.intrrxe.into(),
            0x0a => self.irq.into(),
            0x0b => self.ien.into(),
            0x0c => self.frame.into(),
            0x0e => self.index.into(),
            0x0f => self.testmode.into(),
            0x78..=0x7f => self.misc[(base - 0x78) as usize].into(),
            0x100..=0x1bf => self.peek_ep(((base - 0x100) >> 4) as usize, base & 0xf),
            0x200 => self.dma_irq.into(),
            0x204..=0x27f => {
                let d = &self.dma[((base - 0x200) >> 4) as usize];
                match base & 0xf {
                    0x4 => d.ctl.into(),
                    0x8 => d.addr,
                    _ => d.cnt,
                }
            }
            0x380 => self.vbus_ctl.into(),
            0x381 => self.bat_chg.into(),
            0x394 => self.phy_ctl.into(),
            _ => 0,
        }
    }

    fn dev_ctl(&self) -> u8 {
        let session = self.devctl & DEV_CTL_SESSION != 0;
        let bdevice = if session { DEV_CTL_BDEVICE } else { 0 };
        bdevice | (self.vbus << 3) | (self.devctl & 0x03)
    }

    fn peek_ep(&self, n: usize, r: u32) -> u32 {
        let e = &self.eps[n];
        match r {
            0x0 => e.txmaxp.into(),
            0x2 if n == 0 => e.txcsr.into(),
            0x2 => {
                let ne = if e.tx.is_empty() { 0 } else { TXCSR_NEFIFO };
                (e.txcsr | ne).into()
            }
            0x4 => e.rxmaxp.into(),
            0x6 => {
                let full = e.rxcsr & RXCSR_RXPKTRDY != 0 && n != 0;
                (e.rxcsr | if full { RXCSR_FIFOFULL } else { 0 }).into()
            }
            0x8 => (e.rx.len() as u32).min(if n == 0 { 0x7f } else { 0x1fff }),
            0xa => e.txtype.into(),
            0xb => e.txinterval.into(),
            0xc => e.rxtype.into(),
            0xd => e.rxinterval.into(),
            0xf if n == 0 => EP0_CFGDATA_RESET.into(),
            _ => 0,
        }
    }

    /// One byte of a read; a FIFO byte is popped.
    pub fn read_byte(&mut self, off: u32) -> u8 {
        match self.span(off) {
            Span::Fifo(n) => self.fifo_pop(n),
            // registers are naturally aligned, so the byte lane is the low address bits
            Span::Reg { base, size } => (self.peek(base) >> (8 * (off & (size - 1)))) as u8,
            Span::Backing => 0,
        }
    }

    /// Read-to-clear registers (RC/NW): the bytes a read covered.
    pub fn clear_on_read(&mut self, off: u32, len: u32) {
        for o in off..off + len {
            match o {
                0x02 => self.intrtx &= 0xff00,
                0x03 => self.intrtx &= 0x00ff,
                0x04 => self.intrrx &= 0xff00,
                0x05 => self.intrrx &= 0x00ff,
                0x0a => {
                    self.irq = 0;
                    // peripheral mode: reading IRQ clears POWER.SUSPEND (Table 28-83)
                    self.power &= !POWER_SUSPEND;
                }
                0x200 => self.dma_irq = 0,
                _ => {}
            }
        }
    }

    pub fn fifo_pop(&mut self, n: usize) -> u8 {
        if n >= NEP {
            return 0;
        }
        let e = &mut self.eps[n];
        let b = e.rx.pop_front().unwrap_or(0);
        // AUTOCLR: unloading a whole max-size packet clears RXPKTRDY (Table 28-45)
        if n != 0
            && e.rx.is_empty()
            && e.rxcsr & RXCSR_AUTOCLR != 0
            && e.rx_len != 0
            && e.rx_len == e.rxmaxp & 0x7ff
        {
            e.rxcsr &= !RXCSR_RXPKTRDY;
        }
        b
    }

    pub fn fifo_push(&mut self, n: usize, b: u8) {
        if n >= NEP {
            return;
        }
        let cap = if n == 0 {
            64
        } else {
            8usize << (self.eps[n].txfifosz & 0xf).min(9)
        };
        if self.eps[n].tx.len() >= cap {
            self.notes
                .push(format!("EP{n} Tx FIFO overrun ({cap} bytes): byte dropped"));
            return;
        }
        self.eps[n].tx.push(b);
    }

    /// A register write; `v` is the whole register (bytes the access did not cover were filled
    /// from [`State::peek`], which is a no-op for every bit type here).
    pub fn write_reg(&mut self, base: u32, v: u32) {
        if base == DEAD {
            return;
        }
        if base >= XFIFOCFG {
            let i = (self.index as usize).min(NEP - 1);
            match base - XFIFOCFG {
                0x60 => {
                    self.devctl = (self.devctl & !0x03) | (v as u8 & 0x03);
                    if v & u32::from(DEV_CTL_SESSION) != 0 {
                        // writing SESSION = 1 sets SOFTCONN (Table 28-83)
                        self.power |= POWER_SOFTCONN;
                    }
                    self.kick = true;
                }
                0x62 => self.eps[i].txfifosz = v as u8 & 0x1f,
                0x63 => self.eps[i].rxfifosz = v as u8 & 0x1f,
                0x64 => self.eps[i].txfifoaddr = v as u16 & 0x1fff,
                0x66 => self.eps[i].rxfifoaddr = v as u16 & 0x1fff,
                _ => {}
            }
            return;
        }
        match base {
            0x00 => {
                self.faddr = v as u8 & 0x7f;
                self.kick = true;
            }
            0x01 => {
                let v = v as u8;
                let rw = POWER_ISOUPDT | POWER_SOFTCONN | POWER_HSEN | POWER_RESUME | POWER_SUSEN;
                self.power = (self.power & !rw) | (v & rw);
                if self.power & POWER_RESUME != 0 {
                    self.power &= !POWER_SUSPEND;
                }
                self.kick = true;
            }
            0x06 => self.intrtxe = v as u16 & 0x0fff,
            0x08 => self.intrrxe = v as u16 & 0x0ffe,
            0x0b => self.ien = v as u8,
            0x0e => self.index = v as u8 & 0x0f,
            0x0f => self.testmode = v as u8,
            0x7c..=0x7e => self.misc[(base - 0x78) as usize] = v as u8,
            0x7f => {
                if v & 0x3 != 0 {
                    // RST / RSTX: reset the controller; both bits self-clear (Table 28-88)
                    let (phy, vbus_ctl) = (self.phy_ctl, self.vbus_ctl);
                    self.reset_registers();
                    self.phy_ctl = phy;
                    self.vbus_ctl = vbus_ctl;
                    self.notes.push("SOFT_RST: controller reset".into());
                }
            }
            0x100..=0x1bf => self.write_ep(((base - 0x100) >> 4) as usize, base & 0xf, v),
            0x204..=0x27f => {
                let d = &mut self.dma[((base - 0x200) >> 4) as usize];
                match base & 0xf {
                    0x4 => {
                        d.ctl = v as u16 & 0x07ff;
                        if d.ctl & DMA_CTL_EN == 0 {
                            d.due = None; // stopped: a pending step is dropped
                        }
                    }
                    0x8 => d.addr = v,
                    _ => d.cnt = v,
                }
            }
            0x380 => {
                let v = v as u8;
                self.vbus_ctl = (self.vbus_ctl & !0x07) | (v & 0x07);
                if v & VBUS_CTL_DRVINT != 0 {
                    self.vbus_ctl &= !VBUS_CTL_DRVINT;
                }
            }
            0x381 => self.bat_chg = v as u8,
            0x394 => {
                self.phy_ctl = v as u8;
                self.kick = true;
            }
            _ => {} // read-only
        }
    }

    fn write_ep(&mut self, n: usize, r: u32, v: u32) {
        let v16 = v as u16;
        match r {
            0x0 => self.eps[n].txmaxp = v16,
            0x2 if n == 0 => self.write_csr0(v16),
            0x2 => self.write_txcsr(n, v16),
            0x4 => self.eps[n].rxmaxp = v16,
            0x6 if n == 0 => self.eps[0].rxcsr = v16, // reserved for EP0
            0x6 => self.write_rxcsr(n, v16),
            0xa => self.eps[n].txtype = v as u8,
            0xb => self.eps[n].txinterval = v as u8,
            0xc => self.eps[n].rxtype = v as u8,
            0xd => self.eps[n].rxinterval = v as u8,
            _ => {} // counts and CFGDATA are read-only
        }
    }

    /// `CSR0` in peripheral mode (Table 28-28). Sets first, then the commands, so that a
    /// read-modify-write that carries a set `TXPKTRDY` together with `FLUSHFIFO` still flushes.
    fn write_csr0(&mut self, v: u16) {
        let e = &mut self.eps[0];
        let mut c = e.txcsr;
        if v & CSR0_TXPKTRDY != 0 {
            c |= CSR0_TXPKTRDY;
        }
        if v & CSR0_DATAEND != 0 {
            c |= CSR0_DATAEND;
            self.ep0_dataend = true;
        }
        set_bit16(&mut c, CSR0_SENDSTALL, v & CSR0_SENDSTALL != 0);
        if v & CSR0_SENTSTALL == 0 {
            c &= !CSR0_SENTSTALL;
        }
        if v & CSR0_RXPKTRDY == 0 || v & CSR0_SPKTRDY != 0 {
            if c & CSR0_RXPKTRDY != 0 {
                e.rx.clear();
            }
            c &= !CSR0_RXPKTRDY;
        }
        if v & CSR0_SSETUPEND != 0 {
            c &= !CSR0_SETUPEND;
        }
        if v & CSR0_FLUSHFIFO != 0 {
            e.tx.clear();
            e.rx.clear();
            c &= !(CSR0_TXPKTRDY | CSR0_RXPKTRDY);
        }
        e.txcsr = c;
        self.kick = true;
    }

    /// `TXCSR` in peripheral mode (Table 28-50).
    fn write_txcsr(&mut self, n: usize, v: u16) {
        let e = &mut self.eps[n];
        let rw = TXCSR_AUTOSET
            | TXCSR_ISO
            | TXCSR_MODE
            | TXCSR_DMAREQEN
            | TXCSR_FRCDATATGL
            | TXCSR_DMAREQMODE
            | TXCSR_SENDSTALL;
        let mut c = (e.txcsr & !rw) | (v & rw);
        if v & TXCSR_TXPKTRDY != 0 {
            c |= TXCSR_TXPKTRDY;
        }
        for w0c in [TXCSR_INCOMPTX, TXCSR_SENTSTALL, TXCSR_URUNERR] {
            if v & w0c == 0 {
                c &= !w0c;
            }
        }
        if v & TXCSR_FLUSHFIFO != 0 {
            e.tx.clear();
            c &= !TXCSR_TXPKTRDY;
        }
        e.txcsr = c & !(TXCSR_NEFIFO | TXCSR_FLUSHFIFO | TXCSR_CLRDATATGL);
        self.kick = true;
    }

    /// `RXCSR` in peripheral mode (Table 28-45).
    fn write_rxcsr(&mut self, n: usize, v: u16) {
        let e = &mut self.eps[n];
        let rw = RXCSR_AUTOCLR
            | RXCSR_ISO
            | RXCSR_DMAREQEN
            | RXCSR_DNYETPERR
            | RXCSR_DMAREQMODE
            | RXCSR_SENDSTALL;
        let mut c = (e.rxcsr & !rw) | (v & rw);
        for w0c in [RXCSR_INCOMPRX, RXCSR_SENTSTALL, RXCSR_ORUNERR] {
            if v & w0c == 0 {
                c &= !w0c;
            }
        }
        if v & RXCSR_RXPKTRDY == 0 || v & RXCSR_FLUSHFIFO != 0 {
            if c & RXCSR_RXPKTRDY != 0 {
                e.rx.clear(); // the packet is released (single-buffered model)
            }
            c &= !RXCSR_RXPKTRDY;
        }
        e.rxcsr = c & !(RXCSR_FIFOFULL | RXCSR_FLUSHFIFO | RXCSR_CLRDATATGL | RXCSR_DATAERR);
        self.kick = true;
    }

    // ---- the bus, as the host drives it ----------------------------------------------------------

    fn addressed(&self, addr: u8) -> bool {
        self.attached() && addr == self.faddr
    }

    /// Reset in peripheral mode (HRM pp. 1270-1271).
    pub fn bus_reset(&mut self, high_speed: bool) {
        if !self.attached() {
            return;
        }
        self.faddr = 0;
        self.index = 0;
        for e in &mut self.eps {
            e.tx.clear();
            e.rx.clear();
            e.txcsr = 0;
            e.rxcsr = 0;
        }
        self.intrtx = 0;
        self.intrrx = 0;
        self.intrtxe = 0x0fff;
        self.intrrxe = 0x0ffe;
        self.ep0_phase = EP0_IDLE;
        self.ep0_dataend = false;
        self.power &= !(POWER_SUSPEND | POWER_HSMODE);
        if high_speed && self.power & POWER_HSEN != 0 {
            self.power |= POWER_HSMODE;
        }
        self.irq |= IRQ_RSTBABBLE;
    }

    pub fn suspend(&mut self) {
        if self.attached() && self.power & POWER_SUSPEND == 0 {
            self.power |= POWER_SUSPEND;
            self.irq |= IRQ_SUSPEND;
        }
    }

    pub fn resume(&mut self) {
        if self.attached() && self.power & POWER_SUSPEND != 0 {
            self.power &= !POWER_SUSPEND;
            self.irq |= IRQ_RESUME;
        }
    }

    pub fn sof(&mut self, frame: u16) {
        if self.attached() {
            self.frame = frame & 0x7ff;
            self.irq |= IRQ_SOF;
        }
    }

    fn ep0_done(&mut self) {
        self.ep0_phase = EP0_IDLE;
        self.ep0_dataend = false;
        self.eps[0].txcsr &= !CSR0_DATAEND;
        self.intrtx |= 1;
    }

    pub fn setup(&mut self, addr: u8, packet: [u8; 8]) -> Handshake {
        if !self.addressed(addr) {
            return Handshake::NoResponse;
        }
        let e = &mut self.eps[0];
        if self.ep0_phase != EP0_IDLE || e.txcsr & CSR0_RXPKTRDY != 0 {
            // a SETUP before the last transfer ended: SETUPEND, FIFO flushed (Table 28-28)
            e.txcsr |= CSR0_SETUPEND;
            e.txcsr &= !(CSR0_TXPKTRDY | CSR0_DATAEND);
            e.tx.clear();
        }
        e.rx.clear();
        e.rx.extend(packet);
        e.rx_len = 8;
        e.txcsr |= CSR0_RXPKTRDY;
        self.ep0_phase = EP0_BUSY;
        self.ep0_dataend = false;
        self.intrtx |= 1;
        Handshake::Ack
    }

    fn stall_ep0(&mut self) {
        let e = &mut self.eps[0];
        e.txcsr &= !CSR0_SENDSTALL;
        e.txcsr |= CSR0_SENTSTALL;
        self.ep0_phase = EP0_IDLE;
        self.ep0_dataend = false;
        self.intrtx |= 1;
    }

    pub fn in_token(&mut self, addr: u8, ep: u8) -> InResponse {
        let n = ep as usize;
        if !self.addressed(addr) || n >= NEP {
            return InResponse::NoResponse;
        }
        if n == 0 {
            return self.in_ep0();
        }
        let e = &mut self.eps[n];
        let iso = e.txcsr & TXCSR_ISO != 0;
        if iso && e.txcsr & TXCSR_TXPKTRDY == 0 {
            // Figure 28-18: no NAK on an isochronous IN; a zero-length packet, URUNERR set
            // (Table 28-50)
            e.txcsr |= TXCSR_URUNERR;
            return InResponse::Data(Vec::new());
        }
        if !iso && e.txcsr & TXCSR_SENDSTALL != 0 {
            e.txcsr |= TXCSR_SENTSTALL;
            self.intrtx |= 1 << n;
            return InResponse::Stall;
        }
        if e.txcsr & TXCSR_TXPKTRDY == 0 {
            return InResponse::Nak;
        }
        let data = std::mem::take(&mut e.tx);
        e.txcsr &= !TXCSR_TXPKTRDY;
        // Table 28-8: no endpoint interrupt with DMAREQEN and DMAREQMODE both set
        if e.txcsr & (TXCSR_DMAREQEN | TXCSR_DMAREQMODE) != (TXCSR_DMAREQEN | TXCSR_DMAREQMODE) {
            self.intrtx |= 1 << n;
        }
        InResponse::Data(data)
    }

    fn in_ep0(&mut self) -> InResponse {
        if self.ep0_phase == EP0_IDLE {
            return InResponse::Nak;
        }
        if self.eps[0].txcsr & CSR0_SENDSTALL != 0 {
            self.stall_ep0();
            return InResponse::Stall;
        }
        let e = &mut self.eps[0];
        if e.txcsr & CSR0_TXPKTRDY != 0 {
            let data = std::mem::take(&mut e.tx);
            e.txcsr &= !CSR0_TXPKTRDY;
            if self.ep0_dataend {
                self.ep0_phase = EP0_STATUS_OUT;
            }
            self.intrtx |= 1;
            return InResponse::Data(data);
        }
        if self.ep0_dataend && self.ep0_phase == EP0_BUSY && e.txcsr & CSR0_RXPKTRDY == 0 {
            // the status stage of a no-data or OUT-data request: a zero-length packet
            self.ep0_done();
            return InResponse::Data(Vec::new());
        }
        InResponse::Nak
    }

    pub fn out_token(&mut self, addr: u8, ep: u8, data: &[u8]) -> Handshake {
        let n = ep as usize;
        if !self.addressed(addr) || n >= NEP {
            return Handshake::NoResponse;
        }
        if n == 0 {
            return self.out_ep0(data);
        }
        let e = &mut self.eps[n];
        let iso = e.rxcsr & RXCSR_ISO != 0;
        // SENDSTALL has no effect on an isochronous endpoint (Table 28-34)
        if !iso && e.rxcsr & RXCSR_SENDSTALL != 0 {
            e.rxcsr |= RXCSR_SENTSTALL;
            self.intrrx |= 1 << n;
            return Handshake::Stall;
        }
        if e.rxcsr & RXCSR_RXPKTRDY != 0 {
            if iso {
                // Figure 28-19: the packet is lost and ORUNERR set (Table 28-45). There is no
                // handshake on the wire; `Ack` stands for "no handshake" here.
                e.rxcsr |= RXCSR_ORUNERR;
                return Handshake::Ack;
            }
            return Handshake::Nak;
        }
        e.rx.clear();
        e.rx.extend(data);
        e.rx_len = data.len() as u16;
        e.rxcsr |= RXCSR_RXPKTRDY;
        // Table 28-7: the endpoint interrupt with DMAREQEN only for a short packet in mode 1
        let short = data.len() < usize::from(e.rxmaxp & 0x7ff);
        let irq = e.rxcsr & RXCSR_DMAREQEN == 0 || (e.rxcsr & RXCSR_DMAREQMODE != 0 && short);
        if irq {
            self.intrrx |= 1 << n;
        }
        Handshake::Ack
    }

    fn out_ep0(&mut self, data: &[u8]) -> Handshake {
        if self.ep0_phase == EP0_IDLE {
            return Handshake::Nak;
        }
        if self.eps[0].txcsr & CSR0_SENDSTALL != 0 {
            self.stall_ep0();
            return Handshake::Stall;
        }
        if self.ep0_phase == EP0_STATUS_OUT {
            // the status stage of an IN-data request
            self.ep0_done();
            return Handshake::Ack;
        }
        let e = &mut self.eps[0];
        if e.txcsr & CSR0_RXPKTRDY != 0 {
            return Handshake::Nak;
        }
        e.rx.clear();
        e.rx.extend(data);
        e.rx_len = data.len() as u16;
        e.txcsr |= CSR0_RXPKTRDY;
        self.intrtx |= 1;
        Handshake::Ack
    }

    // ---- snapshot -------------------------------------------------------------------------------

    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for b in [
            self.faddr,
            self.power,
            self.irq,
            self.ien,
            self.index,
            self.testmode,
            self.devctl,
            self.vbus_ctl,
            self.bat_chg,
            self.phy_ctl,
            self.dma_irq,
            self.ep0_phase,
            u8::from(self.ep0_dataend),
            self.vbus,
            u8::from(self.cable),
        ] {
            w.put_u8(b)?;
        }
        w.put_bytes(&self.misc)?;
        for h in [
            self.intrtx,
            self.intrrx,
            self.intrtxe,
            self.intrrxe,
            self.frame,
        ] {
            w.put_u16(h)?;
        }
        for e in &self.eps {
            for h in [
                e.txmaxp,
                e.txcsr,
                e.rxmaxp,
                e.rxcsr,
                e.txfifoaddr,
                e.rxfifoaddr,
                e.rx_len,
            ] {
                w.put_u16(h)?;
            }
            for b in [
                e.txtype,
                e.txinterval,
                e.rxtype,
                e.rxinterval,
                e.txfifosz,
                e.rxfifosz,
            ] {
                w.put_u8(b)?;
            }
            w.put_bytes(&e.tx)?;
            w.put_bytes(&e.rx.iter().copied().collect::<Vec<u8>>())?;
        }
        for d in &self.dma {
            w.put_u16(d.ctl)?;
            w.put_u32(d.addr)?;
            w.put_u32(d.cnt)?;
            w.put_u64(d.due.unwrap_or(u64::MAX))?;
        }
        Ok(())
    }

    pub fn read_from(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        for b in [
            &mut self.faddr,
            &mut self.power,
            &mut self.irq,
            &mut self.ien,
            &mut self.index,
            &mut self.testmode,
            &mut self.devctl,
            &mut self.vbus_ctl,
            &mut self.bat_chg,
            &mut self.phy_ctl,
            &mut self.dma_irq,
            &mut self.ep0_phase,
        ] {
            *b = r.get_u8()?;
        }
        self.ep0_dataend = r.get_u8()? != 0;
        self.vbus = r.get_u8()?;
        self.cable = r.get_u8()? != 0;
        let misc = r.get_bytes(8)?;
        if misc.len() != 8 {
            return Err(cpu_api::snap::invalid("usb: misc registers"));
        }
        self.misc.copy_from_slice(&misc);
        for h in [
            &mut self.intrtx,
            &mut self.intrrx,
            &mut self.intrtxe,
            &mut self.intrrxe,
            &mut self.frame,
        ] {
            *h = r.get_u16()?;
        }
        for e in &mut self.eps {
            for h in [
                &mut e.txmaxp,
                &mut e.txcsr,
                &mut e.rxmaxp,
                &mut e.rxcsr,
                &mut e.txfifoaddr,
                &mut e.rxfifoaddr,
                &mut e.rx_len,
            ] {
                *h = r.get_u16()?;
            }
            for b in [
                &mut e.txtype,
                &mut e.txinterval,
                &mut e.rxtype,
                &mut e.rxinterval,
                &mut e.txfifosz,
                &mut e.rxfifosz,
            ] {
                *b = r.get_u8()?;
            }
            e.tx = r.get_bytes(1 << 16)?;
            e.rx = r.get_bytes(1 << 16)?.into();
        }
        for d in &mut self.dma {
            d.ctl = r.get_u16()?;
            d.addr = r.get_u32()?;
            d.cnt = r.get_u32()?;
            let due = r.get_u64()?;
            d.due = (due != u64::MAX).then_some(due);
        }
        self.kick = false;
        self.notes.clear();
        Ok(())
    }
}
