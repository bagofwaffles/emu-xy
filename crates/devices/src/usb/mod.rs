//! USB0, the Mentor-derived USB 2.0 OTG controller, in peripheral (B-device) mode: the register
//! level that the firmware's device stack (smxUSBD) and the bootloader's update path drive.
//!
//! HRM: chapter 28, "USB 2.0 On-The-Go Dual-Role Device Controller (USB)", reviewed against the
//! HRM (Rev 1.0). Base `0x200d0000`, register list Table A-77; the register-by-register table
//! with page citations is `docs/devices/usb.md`. SEC sources (HRM Table 8-2 and Table 28-3,
//! p. 1229): 77 (`0x4d`) `USB0_STAT`, the controller's common/endpoint interrupt, and 78
//! (`0x4e`) `USB0_DATA`, the DMA interrupt.
//!
//! Behaviour, in short (details and assumptions in `docs/devices/usb.md`):
//!
//! - **Registers** are decoded byte by byte, so any width works. `INTRTX`, `INTRRX`, `IRQ` and
//!   `DMA_IRQ` clear the bytes a read covers (RC/NW; Tables 28-65, 28-63, 28-67, 28-18). The
//!   `0x10`–`0x1f` window shows endpoint `INDEX`'s registers; the same registers sit flat at
//!   `0x100 + 0x10·n`. `FIFOn` (`0x20 + 4n`) pops or pushes one byte per byte of the access.
//!   The multipoint (host) registers `0x80`–`0xdf` and anything undefined fall to the bus's
//!   backing store.
//! - **Inputs**: VBUS level and the cable are scripted ([`input_vbus`], [`input_cable`]), as
//!   events or notifications. VBUS at or above session-valid sets `DEV_CTL.SESSION`; falling
//!   below ends the session with `IRQ.DISCON` (HRM p. 1263).
//! - **Interrupts** are a level: `(IRQ & IEN) | (INTRTX & INTRTXE) | (INTRRX & INTRRXE)` raises
//!   SEC 77 whenever it is high and the source is not already pending, re-evaluated after every
//!   access, event and SEC retire; any `DMA_IRQ` bit raises SEC 78 the same way. The board must
//!   register the device as a retire listener of 77 and 78 for the re-raise.
//! - **The host** is a [`peer::HostPeer`]: bus reset, SETUP/IN/OUT, SOF, suspend, resume. EP0
//!   follows the `CSR0` protocol of Table 28-28; other endpoints `TXCSR`/`RXCSR`
//!   (Tables 28-50, 28-45), single-buffered.
//! - **DMA**: the 8 channels of `USB_DMAn_CTL/ADDR/CNT` (Table 28-17) move bytes between memory
//!   and an endpoint FIFO in steps, completing by clearing `EN` and, with `IE`, setting the
//!   `DMA_IRQ` bit.

#![allow(clippy::module_name_repetitions)]

pub mod host;
pub mod peer;
mod state;
#[cfg(test)]
mod tests;

use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use peer::{Handshake, HostPeer, HostPort, InResponse};
use state::{Span, State, NDMA, NEP};
use std::io::{Read, Write};

use crate::sec::Request;

/// `USB0` base (HRM Table A-77).
pub const BASE: u32 = 0x200d_0000;
/// The claimed window: common, indexed, FIFO, multipoint, endpoint, DMA and PHY registers.
pub const LEN: u32 = 0x400;
/// SEC source `USB0_STAT` (HRM Table 28-3).
pub const SID_STAT: u32 = 0x4d;
/// SEC source `USB0_DATA`, the DMA interrupt (HRM Table 28-3).
pub const SID_DATA: u32 = 0x4e;

// register offsets (HRM Table A-77)
/// `USB_FADDR`.
pub const FADDR: u32 = 0x00;
/// `USB_POWER`.
pub const POWER: u32 = 0x01;
/// `USB_INTRTX`.
pub const INTRTX: u32 = 0x02;
/// `USB_INTRRX`.
pub const INTRRX: u32 = 0x04;
/// `USB_INTRTXE`.
pub const INTRTXE: u32 = 0x06;
/// `USB_INTRRXE`.
pub const INTRRXE: u32 = 0x08;
/// `USB_IRQ`.
pub const IRQ: u32 = 0x0a;
/// `USB_IEN`.
pub const IEN: u32 = 0x0b;
/// `USB_FRAME`.
pub const FRAME: u32 = 0x0c;
/// `USB_INDEX`.
pub const INDEX: u32 = 0x0e;
/// `USB_EPI_TXMAXP`, start of the indexed window.
pub const EPI_TXMAXP: u32 = 0x10;
/// `USB_EP0I_CSR0` / `USB_EPI_TXCSR` in the indexed window.
pub const EPI_CSR: u32 = 0x12;
/// `USB_EPI_RXMAXP`.
pub const EPI_RXMAXP: u32 = 0x14;
/// `USB_EPI_RXCSR`.
pub const EPI_RXCSR: u32 = 0x16;
/// `USB_EP0I_CNT0` / `USB_EPI_RXCNT`.
pub const EPI_CNT: u32 = 0x18;
/// `USB_FIFO0`; `FIFOn` at `+ 4n`.
pub const FIFO0: u32 = 0x20;
/// `USB_DEV_CTL`.
pub const DEV_CTL: u32 = 0x60;
/// `USB_TXFIFOSZ` (indexed).
pub const TXFIFOSZ: u32 = 0x62;
/// `USB_SOFT_RST`.
pub const SOFT_RST: u32 = 0x7f;
/// `USB_EP0_CSR0` in the flat endpoint space; endpoint `n` at `EP_BASE + 0x10·n`.
pub const EP_BASE: u32 = 0x100;
/// `USB_DMA_IRQ`.
pub const DMA_IRQ: u32 = 0x200;
/// `USB_DMA0_CTL`; channel `n` at `+ 0x10·n`, `ADDR` at `+4`, `CNT` at `+8`.
pub const DMA0_CTL: u32 = 0x204;
/// `USB_VBUS_CTL`.
pub const VBUS_CTL: u32 = 0x380;
/// `USB_PHY_CTL`.
pub const PHY_CTL: u32 = 0x394;

// POWER, Table 28-83
pub(crate) const POWER_ISOUPDT: u8 = 1 << 7;
/// `POWER.SOFTCONN`: the D+ pull-up is on.
pub const POWER_SOFTCONN: u8 = 1 << 6;
/// `POWER.HSEN`: negotiate high speed at reset (reset value 1).
pub const POWER_HSEN: u8 = 1 << 5;
/// `POWER.HSMODE` (RO): high speed was negotiated.
pub const POWER_HSMODE: u8 = 1 << 4;
pub(crate) const POWER_RESUME: u8 = 1 << 2;
/// `POWER.SUSPEND` (RO in peripheral mode).
pub const POWER_SUSPEND: u8 = 1 << 1;
pub(crate) const POWER_SUSEN: u8 = 1 << 0;

// IRQ / IEN, Tables 28-67 (p. 1414) and 28-61 (p. 1399)
/// `IRQ.DISCON`: the session ended.
pub const IRQ_DISCON: u8 = 1 << 5;
/// `IRQ.SOF`.
pub const IRQ_SOF: u8 = 1 << 3;
/// `IRQ.RSTBABBLE`: bus reset seen (peripheral mode).
pub const IRQ_RSTBABBLE: u8 = 1 << 2;
/// `IRQ.RESUME`.
pub const IRQ_RESUME: u8 = 1 << 1;
/// `IRQ.SUSPEND`.
pub const IRQ_SUSPEND: u8 = 1 << 0;

// DEV_CTL
pub(crate) const DEV_CTL_BDEVICE: u8 = 1 << 7;
/// `DEV_CTL.SESSION`.
pub const DEV_CTL_SESSION: u8 = 1 << 0;

// PHY_CTL, Table 28-81
/// `PHY_CTL.EN`.
pub const PHY_CTL_EN: u8 = 1 << 7;
pub(crate) const PHY_CTL_DIS: u8 = 1 << 4;
// VBUS_CTL, Table 28-92
pub(crate) const VBUS_CTL_DRVINT: u8 = 1 << 3;

// CSR0, peripheral mode, Table 28-28
/// `CSR0.FLUSHFIFO`.
pub const CSR0_FLUSHFIFO: u16 = 1 << 8;
/// `CSR0.SSETUPEND`: clear `SETUPEND`.
pub const CSR0_SSETUPEND: u16 = 1 << 7;
/// `CSR0.SPKTRDY`: clear `RXPKTRDY`.
pub const CSR0_SPKTRDY: u16 = 1 << 6;
/// `CSR0.SENDSTALL`.
pub const CSR0_SENDSTALL: u16 = 1 << 5;
/// `CSR0.SETUPEND`.
pub const CSR0_SETUPEND: u16 = 1 << 4;
/// `CSR0.DATAEND`.
pub const CSR0_DATAEND: u16 = 1 << 3;
/// `CSR0.SENTSTALL`.
pub const CSR0_SENTSTALL: u16 = 1 << 2;
/// `CSR0.TXPKTRDY`.
pub const CSR0_TXPKTRDY: u16 = 1 << 1;
/// `CSR0.RXPKTRDY`.
pub const CSR0_RXPKTRDY: u16 = 1 << 0;
/// `EP0_CFGDATA` reset value (Table A-77).
pub(crate) const EP0_CFGDATA_RESET: u8 = 0x1e;

// TXCSR, peripheral mode, Table 28-50
/// `TXCSR.AUTOSET`.
pub const TXCSR_AUTOSET: u16 = 1 << 15;
pub(crate) const TXCSR_ISO: u16 = 1 << 14;
pub(crate) const TXCSR_MODE: u16 = 1 << 13;
/// `TXCSR.DMAREQEN`.
pub const TXCSR_DMAREQEN: u16 = 1 << 12;
pub(crate) const TXCSR_FRCDATATGL: u16 = 1 << 11;
/// `TXCSR.DMAREQMODE`.
pub const TXCSR_DMAREQMODE: u16 = 1 << 10;
pub(crate) const TXCSR_INCOMPTX: u16 = 1 << 7;
pub(crate) const TXCSR_CLRDATATGL: u16 = 1 << 6;
/// `TXCSR.SENTSTALL`.
pub const TXCSR_SENTSTALL: u16 = 1 << 5;
/// `TXCSR.SENDSTALL`.
pub const TXCSR_SENDSTALL: u16 = 1 << 4;
/// `TXCSR.FLUSHFIFO`.
pub const TXCSR_FLUSHFIFO: u16 = 1 << 3;
pub(crate) const TXCSR_URUNERR: u16 = 1 << 2;
/// `TXCSR.NEFIFO` (RO).
pub const TXCSR_NEFIFO: u16 = 1 << 1;
/// `TXCSR.TXPKTRDY`.
pub const TXCSR_TXPKTRDY: u16 = 1 << 0;

// RXCSR, peripheral mode, Table 28-45
/// `RXCSR.AUTOCLR`.
pub const RXCSR_AUTOCLR: u16 = 1 << 15;
pub(crate) const RXCSR_ISO: u16 = 1 << 14;
/// `RXCSR.DMAREQEN`.
pub const RXCSR_DMAREQEN: u16 = 1 << 13;
pub(crate) const RXCSR_DNYETPERR: u16 = 1 << 12;
/// `RXCSR.DMAREQMODE`.
pub const RXCSR_DMAREQMODE: u16 = 1 << 11;
pub(crate) const RXCSR_INCOMPRX: u16 = 1 << 8;
pub(crate) const RXCSR_CLRDATATGL: u16 = 1 << 7;
pub(crate) const RXCSR_SENTSTALL: u16 = 1 << 6;
pub(crate) const RXCSR_SENDSTALL: u16 = 1 << 5;
pub(crate) const RXCSR_FLUSHFIFO: u16 = 1 << 4;
pub(crate) const RXCSR_DATAERR: u16 = 1 << 3;
pub(crate) const RXCSR_ORUNERR: u16 = 1 << 2;
pub(crate) const RXCSR_FIFOFULL: u16 = 1 << 1;
/// `RXCSR.RXPKTRDY`.
pub const RXCSR_RXPKTRDY: u16 = 1 << 0;

// DMAn_CTL, Table 28-17
/// `DMA_CTL.EN`.
pub const DMA_CTL_EN: u16 = 1 << 0;
/// `DMA_CTL.DIR`: 1 = memory to endpoint (Tx).
pub const DMA_CTL_DIR: u16 = 1 << 1;
/// `DMA_CTL.MODE`: 1 = packet-by-packet with endpoint DMA requests.
pub const DMA_CTL_MODE: u16 = 1 << 2;
/// `DMA_CTL.IE`.
pub const DMA_CTL_IE: u16 = 1 << 3;
/// `DMA_CTL.ERR`.
pub const DMA_CTL_ERR: u16 = 1 << 8;

/// Delay from a firmware-visible change to the peer's next poll (assumed; one bus
/// transaction's worth).
pub const PEER_KICK_NS: u64 = 1_000;
/// Delay of one DMA step (assumed; the HRM gives no number).
pub const DMA_STEP_NS: u64 = 2_000;

const TOKEN_PEER: u64 = 1;
const TOKEN_DMA: u64 = 0x10;
const TOKEN_VBUS: u64 = 0x100;
const TOKEN_CABLE: u64 = 0x200;
const TOKEN_WAKE: u64 = 0x300;

/// Scripted input: the VBUS comparator level, 0 (below session-end) to 3 (above VBUS-valid),
/// as `DEV_CTL.VBUS` shows it. Send as an event token or a notification.
pub const fn input_vbus(level: u8) -> u64 {
    TOKEN_VBUS | (level as u64 & 3)
}

/// Scripted input: the cable plugged into a host (VBUS valid) or pulled (VBUS gone).
pub const fn input_cable(plugged: bool) -> u64 {
    TOKEN_CABLE | plugged as u64
}

/// Scripted input: the host side has something new to send (a front end wrote into a class
/// bridge's pipe or queue). It kicks the peer as a firmware change does, so host-side input
/// enters as a timestamped event. Send as an event token or a notification.
pub const fn input_host_wake() -> u64 {
    TOKEN_WAKE
}

/// The controller.
pub struct Usb {
    sec: DeviceId,
    st: State,
    peer: Option<Box<dyn HostPeer>>,
    peer_due: Option<u64>,
}

impl Usb {
    pub fn new(sec: DeviceId) -> Usb {
        Usb {
            sec,
            st: State::new(),
            peer: None,
            peer_due: None,
        }
    }

    /// Attach the host at the other end of the cable.
    pub fn with_peer(mut self, peer: Box<dyn HostPeer>) -> Usb {
        self.peer = Some(peer);
        self
    }

    fn input(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) -> bool {
        match token & !0xff {
            TOKEN_VBUS => self.st.set_vbus((token & 3) as u8),
            TOKEN_CABLE => self.st.set_cable(token & 1 != 0),
            TOKEN_WAKE if token == TOKEN_WAKE => self.st.kick = true,
            _ => return false,
        }
        self.settle(ctx);
        true
    }

    /// After anything changed: logs, the peer's kick, DMA steps, interrupt levels.
    fn settle(&mut self, ctx: &mut DeviceCtx<'_>) {
        if std::mem::take(&mut self.st.kick) {
            let due = ctx.now_ns() + PEER_KICK_NS;
            if self.peer.is_some() && self.peer_due.is_none_or(|d| d > due) {
                self.peer_due = Some(due);
                ctx.schedule_at(due, TOKEN_PEER);
            }
        }
        for ch in 0..NDMA {
            let d = self.st.dma[ch];
            if d.ctl & DMA_CTL_EN != 0 && d.due.is_none() && !self.dma_blocked(ch) {
                let due = ctx.now_ns() + DMA_STEP_NS;
                self.st.dma[ch].due = Some(due);
                ctx.schedule_at(due, TOKEN_DMA + ch as u64);
            }
        }
        for n in std::mem::take(&mut self.st.notes) {
            ctx.log_fmt(format_args!("usb {n}"));
        }
        if self.st.stat_level() {
            ctx.notify(self.sec, Request::RaiseIfNotPending(SID_STAT).encode());
        }
        if self.st.dma_irq != 0 {
            ctx.notify(self.sec, Request::RaiseIfNotPending(SID_DATA).encode());
        }
    }

    /// Tx in mode 1 waits for the endpoint's packet to go out.
    fn dma_blocked(&self, ch: usize) -> bool {
        let d = &self.st.dma[ch];
        let ep = usize::from((d.ctl >> 4) & 0xf);
        d.ctl & (DMA_CTL_DIR | DMA_CTL_MODE) == DMA_CTL_DIR | DMA_CTL_MODE
            && ep < NEP
            && self.st.eps[ep].txcsr & TXCSR_TXPKTRDY != 0
    }

    fn dma_step(&mut self, ctx: &mut DeviceCtx<'_>, ch: usize) {
        ctx.set_dma_channel(ch as u32);
        let d = self.st.dma[ch];
        if d.ctl & DMA_CTL_EN == 0 {
            return;
        }
        let ep = usize::from((d.ctl >> 4) & 0xf);
        if ep >= NEP {
            self.dma_finish(ch, true);
            return;
        }
        let mut fault = false;
        if d.ctl & DMA_CTL_DIR != 0 {
            let mode1 = d.ctl & DMA_CTL_MODE != 0;
            let maxp = u32::from(self.st.eps[ep].txmaxp & 0x7ff).max(1);
            let n = if mode1 { d.cnt.min(maxp) } else { d.cnt };
            let mut buf = vec![0u8; n as usize];
            if ctx.ram_read(d.addr, &mut buf).is_err() {
                fault = true;
            } else {
                for &b in &buf {
                    self.st.fifo_push(ep, b);
                }
                let dm = &mut self.st.dma[ch];
                dm.addr = dm.addr.wrapping_add(n);
                dm.cnt -= n;
                let e = &mut self.st.eps[ep];
                // Table 28-8: with AUTOSET a full packet sets TXPKTRDY by itself
                if mode1 && n == maxp && e.txcsr & TXCSR_AUTOSET != 0 {
                    e.txcsr |= TXCSR_TXPKTRDY;
                    self.st.kick = true;
                }
            }
            if !fault && self.st.dma[ch].cnt != 0 && mode1 {
                return; // the next packet: settle() schedules it once the FIFO is free
            }
        } else {
            if d.ctl & DMA_CTL_MODE != 0 {
                self.st
                    .notes
                    .push(format!("dma{ch} rx mode 1 not modelled: run as mode 0"));
            }
            let n = d.cnt.min(self.st.eps[ep].rx.len() as u32);
            let buf: Vec<u8> = (0..n).map(|_| self.st.fifo_pop(ep)).collect();
            if ctx.ram_write(d.addr, &buf).is_err() {
                fault = true;
            } else {
                let dm = &mut self.st.dma[ch];
                dm.addr = dm.addr.wrapping_add(n);
                dm.cnt -= n;
            }
        }
        self.dma_finish(ch, fault);
    }

    fn dma_finish(&mut self, ch: usize, err: bool) {
        let d = &mut self.st.dma[ch];
        d.ctl &= !DMA_CTL_EN;
        if err {
            d.ctl |= DMA_CTL_ERR;
            self.st.notes.push(format!("dma{ch} bus error"));
        }
        // DMA_IRQ bit n is set only when the channel's IE is set (HRM p. 1311)
        if d.ctl & DMA_CTL_IE != 0 {
            self.st.dma_irq |= 1 << ch;
        }
    }

    fn poll_peer(&mut self, ctx: &mut DeviceCtx<'_>) {
        let Some(mut peer) = self.peer.take() else {
            return;
        };
        let now = ctx.now_ns();
        let next = {
            let mut port = Port {
                st: &mut self.st,
                now,
            };
            peer.poll(&mut port)
        };
        self.peer = Some(peer);
        // the peer's own transactions do not wake it again
        self.st.kick = false;
        if let Some(delay) = next {
            let due = now + delay.max(1);
            self.peer_due = Some(due);
            ctx.schedule_at(due, TOKEN_PEER);
        }
    }
}

/// The host's view, lent to the peer for one poll.
struct Port<'a> {
    st: &'a mut State,
    now: u64,
}

impl HostPort for Port<'_> {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn device_attached(&self) -> bool {
        self.st.attached()
    }
    fn device_address(&self) -> u8 {
        self.st.faddr
    }
    fn bus_reset(&mut self, high_speed: bool) {
        self.st.bus_reset(high_speed);
    }
    fn suspend(&mut self) {
        self.st.suspend();
    }
    fn resume(&mut self) {
        self.st.resume();
    }
    fn sof(&mut self, frame: u16) {
        self.st.sof(frame);
    }
    fn setup(&mut self, addr: u8, packet: [u8; 8]) -> Handshake {
        self.st.setup(addr, packet)
    }
    fn in_token(&mut self, addr: u8, ep: u8) -> InResponse {
        self.st.in_token(addr, ep)
    }
    fn out_token(&mut self, addr: u8, ep: u8, data: &[u8]) -> Handshake {
        self.st.out_token(addr, ep, data)
    }
}

/// Bytes of an access at `off`, grouped by register; `Err` when the first byte is not modelled.
fn spans(st: &State, off: u32, len: u32) -> Option<Vec<(Span, u32, u32)>> {
    let mut out: Vec<(Span, u32, u32)> = Vec::new();
    for o in off..off + len {
        let s = st.span(o);
        if o == off && s == Span::Backing {
            return None;
        }
        match out.last_mut() {
            Some((ls, _, n)) if *ls == s && !matches!(s, Span::Fifo(_)) => *n += 1,
            _ => out.push((s, o, 1)),
        }
    }
    Some(out)
}

impl Device for Usb {
    fn name(&self) -> &str {
        "usb"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(BASE, LEN)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.st.reset_registers();
        self.peer_due = None;
        self.settle(ctx);
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let off = addr - BASE;
        let len = u32::from(width.bytes());
        if spans(&self.st, off, len).is_none() {
            return MmrRead::Backing;
        }
        let mut v = 0u64;
        for i in 0..len {
            v |= u64::from(self.st.read_byte(off + i)) << (8 * i);
        }
        self.st.clear_on_read(off, len);
        self.settle(ctx);
        MmrRead::Value(v & width.mask())
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let off = addr - BASE;
        let len = u32::from(width.bytes());
        let Some(groups) = spans(&self.st, off, len) else {
            return MmrWrite::Backing;
        };
        for (span, start, n) in groups {
            let bytes = value >> (8 * (start - off));
            match span {
                Span::Fifo(ep) => self.st.fifo_push(ep, bytes as u8),
                Span::Reg { base, size } => {
                    // bytes not written keep their readback (a no-op for every bit type)
                    let mut v = self.st.peek(base);
                    for i in 0..n {
                        let sh = 8 * ((start + i) & (size - 1));
                        let byte = ((bytes >> (8 * i)) & 0xff) as u32;
                        v = (v & !(0xff << sh)) | (byte << sh);
                    }
                    self.st.write_reg(base, v);
                }
                Span::Backing => {}
            }
        }
        self.settle(ctx);
        MmrWrite::Handled
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let now = ctx.now_ns();
        // The machine fires what is due at the end of a quantum, so an event can arrive after
        // its due time: anything at or past the pending due time is it (a superseded, later
        // event finds its due time cleared or later).
        if token == TOKEN_PEER {
            if self.peer_due.is_some_and(|d| d <= now) {
                self.peer_due = None;
                self.poll_peer(ctx);
            }
        } else if (TOKEN_DMA..TOKEN_DMA + NDMA as u64).contains(&token) {
            let ch = (token - TOKEN_DMA) as usize;
            if self.st.dma[ch].due.is_some_and(|d| d <= now) {
                self.st.dma[ch].due = None;
                self.dma_step(ctx, ch);
            }
        } else if self.input(ctx, token) {
            return;
        }
        self.settle(ctx);
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if from == self.sec {
            // a retire of 77 or 78: still high, raise again
            self.settle(ctx);
        } else {
            self.input(ctx, token);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"USB1")?;
        self.st.write_to(w)?;
        w.put_u64(self.peer_due.unwrap_or(u64::MAX))?;
        w.put_u8(u8::from(self.peer.is_some()))?;
        if let Some(p) = &self.peer {
            p.snapshot(w)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"USB1", "usb")?;
        self.st.read_from(r)?;
        let due = r.get_u64()?;
        self.peer_due = (due != u64::MAX).then_some(due);
        let had_peer = r.get_u8()? != 0;
        match (&mut self.peer, had_peer) {
            (Some(p), true) => p.restore(r)?,
            (None, false) => {}
            _ => {
                return Err(cpu_api::snap::invalid(
                    "usb: host peer attached on one side of the snapshot only",
                ))
            }
        }
        Ok(())
    }
}
