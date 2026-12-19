//! SPI2: the boot flash's port. The FIFOs, the transfer-count latches and the data-request
//! interrupts the bootloader's two SPI paths use (polled, and ADI's interrupt-mode driver),
//! with the NOR flash on slave select 1, and the memory-mapped flash window at `0x40000000`.
//!
//! HRM: "Serial Peripheral Interface (SPI)" chapter. Verified against the HRM: the register
//! addresses (Table A-57), `CTL` bit 0 EN, bit 1 MSTR, bit 31 MMSE (Table 29-17) and the
//! `MMRDH` fields the ROM model writes before it reads the window (`0x60`: bits 7:0 OPCODE,
//! bits 10:8 ADRSIZE, Table 29-24), `IMSK` at `0x30` (Table A-57; it was modelled at `0x2c`; read-only, Table 29-21), `RXCTL`/`TXCTL`
//! bits 0 REN/TEN, 2 RTI/TTI, 3 RWCEN/TWCEN (Tables 29-29, 29-35), `SLVSEL` SSE1/SSEL1
//! (Table 29-30), `STAT` RF 10 / TF 11 (Table 29-31); both are plain backing-store registers here, and the window
//! serves reads whether or not `MMSE` is set (the ROM path always sets it; the fabric error for
//! a window read with `MMSE` clear is not modelled). The other bit names below are as the
//! reference boot emulator and the firmware use them (RDR/TDR/RFS/TFS positions not checked):
//! `SPI2` at `0x20057000` with `CTL` `0x04` (bit 0 EN), `RXCTL` `0x08` (bit 0 REN, bit 2 RTI
//! receive-initiated, bit 3 RWCEN, bits 4–6 RDR request level), `TXCTL` `0x0c` (bit 0 TEN, bit 2
//! TTI, bit 3 TWCEN, bits 4–6 TDR), `CLK` `0x10`, `DLY` `0x14`, `SLVSEL` `0x18` (bit 1 SSE1 enable,
//! bit 9 SSEL1 value), `RWC` `0x1c`, `RWCR` `0x20`, `TWC` `0x24`, `TWCR` `0x28`, `IMSK` `0x30`,
//! `IMSK_CLR` `0x34`, `IMSK_SET` `0x38`, `STAT` `0x40` (bit 10 RF, bit 11 TF, bits 12–14 RFS, bits
//! 16–18 TFS), `ILAT` `0x44`, `ILAT_CLR` `0x48`, `RFIFO` `0x50`, `TFIFO` `0x58`. SEC sources: TX
//! data `0x2e`, RX data `0x2f`. Slave select 1 is the flash (`// observed:` the pins PB10/11/12/15
//! in spiboot; `SLVSEL` writes of `0x202`/`0x2`).
//!
//! Behaviour, from the reference's source, lines 394–442 and 350–365:
//!
//! - TX and RX FIFOs, 8 deep; a write to a full TX FIFO is lost; an empty RX FIFO reads the
//!   last word again.
//! - A word is clocked through the flash (while selected; else `ff` comes back) once `CTL.EN`
//!   and `TXCTL.TEN` are set and the TX FIFO holds one, up to `TWC` words when `TWCEN`. With
//!   `RXCTL.RTI` (and REN) dummy words are clocked while the RX FIFO has room and `RWC` (with
//!   `RWCEN`) is not reached; TX FIFO words are used first, then zeros.
//! - Received words enter the RX FIFO when REN is set. `TF` latches when `TWC` words went
//!   out (`TWCEN`), `RF` when `RWC` came in (`RWCEN`); in the polled path (neither enable) `TF`
//!   latches after each word. `STAT` is `TF | RF | RFS | TFS` with `RFS` = the RX FIFO's
//!   occupancy in halves (0–4) and `TFS` always "empty" (4): the model drains the TX FIFO at
//!   once. `STAT` is write-one-to-clear for `TF`/`RF`.
//! - `STAT.RFE` (bit 22, "SPI_RFIFO Empty") is 1 exactly while the RX FIFO holds no word
//!   (HRM Table 29-31, pp. 29-70–29-71; p. 29-11: RFE says when `RFIFO` can be read, TFF when
//!   `TFIFO` can be written). `STAT.TFF` (bit 23, "SPI_TFIFO Full") is never set. It follows
//!   the same convention as TFS above: the TX FIFO counts as drained at once. That holds on a
//!   register-driven path, where TEN and TTI clock each word as it is written. It does not
//!   hold where TEN is off: ADI's interrupt-mode receive fills the TX FIFO with dummy words
//!   while the RX FIFO is full, and the hardware would then show TFS 0 and TFF 1. Neither bit
//!   is in the reference, whose TFS is always 4, so its logs cannot confirm a change there.
//!   A register-driven driver polls RFE clear before each `RFIFO` read and TFF clear before
//!   each `TFIFO` write.
//! - **Interrupts** are levels re-evaluated after every SPI2 access and at each `SEC0_END`
//!   of `0x2e`/`0x2f`: the TX source while `TXCTL` has TEN and a TDR level and the TX FIFO has
//!   room; the RX source while `RXCTL` has REN and an RDR level and the RX FIFO holds a word.
//!   `TF` and `RF` raise nothing by themselves (`// observed:` ADI's handlers see them in
//!   `STAT` on the next data request; routing them to the status source made the status
//!   handler clear `TF` before the TX handler saw it).
//! - The **window** at `0x40000000` (`bus::memmap`; the ROM's `adi_rom_Boot(0x40000000 + slot, ...,
//!   0x207)` memory-mapped SPI boot, observed in spiboot) reads the flash's bytes
//!   straight through; the 24-bit flash address space is claimed; writes fault. The reference never
//!   runs the ROM and does not model it; the window's timing is not modelled.

use crate::flash::NorFlash;
use crate::sec::Request;
use crate::util::store_backing;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::collections::VecDeque;
use std::io::{Read, Write};

/// The block's base.
pub const SPI2_BASE: u32 = 0x2005_7000;
/// `SPI2_CTL`.
pub const CTL: u32 = SPI2_BASE + 0x04;
/// `SPI2_RXCTL`.
pub const RXCTL: u32 = SPI2_BASE + 0x08;
/// `SPI2_TXCTL`.
pub const TXCTL: u32 = SPI2_BASE + 0x0c;
/// `SPI2_CLK`.
pub const CLK: u32 = SPI2_BASE + 0x10;
/// `SPI2_SLVSEL`.
pub const SLVSEL: u32 = SPI2_BASE + 0x18;
/// `SPI2_RWC`.
pub const RWC: u32 = SPI2_BASE + 0x1c;
/// `SPI2_TWC`.
pub const TWC: u32 = SPI2_BASE + 0x24;
/// `SPI2_IMSK`.
pub const IMSK: u32 = SPI2_BASE + 0x30;
/// `SPI2_IMSK_CLR`.
pub const IMSK_CLR: u32 = SPI2_BASE + 0x34;
/// `SPI2_IMSK_SET`.
pub const IMSK_SET: u32 = SPI2_BASE + 0x38;
/// `SPI2_STAT`.
pub const STAT: u32 = SPI2_BASE + 0x40;
/// `SPI2_RFIFO`.
pub const RFIFO: u32 = SPI2_BASE + 0x50;
/// `SPI2_TFIFO`.
pub const TFIFO: u32 = SPI2_BASE + 0x58;
/// The TX data-request SEC source.
pub const TX_SID: u32 = 0x2e;
/// The RX data-request SEC source.
pub const RX_SID: u32 = 0x2f;
/// The memory-mapped window.
pub const WINDOW_BASE: u32 = 0x4000_0000;
/// The window's size: the flash's 24-bit address space.
pub const WINDOW_SIZE: u32 = 0x100_0000;
/// `STAT.RF`.
pub const STAT_RF: u32 = 0x400;
/// `STAT.TF`.
pub const STAT_TF: u32 = 0x800;
/// `STAT.RFE`: the RX FIFO is empty (HRM Table 29-31).
pub const STAT_RFE: u32 = 1 << 22;
/// `STAT.TFF`: the TX FIFO is full (HRM Table 29-31); never set here (module doc).
pub const STAT_TFF: u32 = 1 << 23;
/// FIFO depth.
pub const FIFO_DEPTH: usize = 8;

/// SPI2 with its flash.
pub struct Spi2 {
    flash: NorFlash,
    tx: VecDeque<u32>,
    rx: VecDeque<u32>,
    last: u32,
    rwc: u32,
    twc: u32,
    rxn: u32,
    txn: u32,
    imsk: u32,
    lat: u32,
    sec: DeviceId,
}

impl Spi2 {
    /// SPI2 over `flash`, raising its sources on `sec`.
    pub fn new(flash: NorFlash, sec: DeviceId) -> Spi2 {
        Spi2 {
            flash,
            tx: VecDeque::new(),
            rx: VecDeque::new(),
            last: 0,
            rwc: 0,
            twc: 0,
            rxn: 0,
            txn: 0,
            imsk: 0,
            lat: 0,
            sec,
        }
    }

    /// The flash.
    pub fn flash(&self) -> &NorFlash {
        &self.flash
    }

    fn stat(&self) -> u32 {
        let rfs = ((self.rx.len() as u32).div_ceil(2)).min(4);
        let rfe = if self.rx.is_empty() { STAT_RFE } else { 0 };
        // TFS 4 and TFF 0: the TX FIFO counts as drained (module doc)
        self.lat | (rfs << 12) | (4 << 16) | rfe
    }

    fn clock(&mut self, ctx: &DeviceCtx<'_>, b: u32) {
        let r = u32::from(self.flash.transfer(b as u8));
        let rx = ctx.backing_u32(RXCTL);
        let tx = ctx.backing_u32(TXCTL);
        self.txn = self.txn.wrapping_add(1);
        if tx & 8 != 0 && self.twc != 0 && self.txn == self.twc {
            self.lat |= STAT_TF;
        }
        if rx & 1 != 0 {
            if self.rx.len() < FIFO_DEPTH {
                self.rx.push_back(r);
            }
            self.rxn = self.rxn.wrapping_add(1);
            if rx & 8 != 0 && self.rwc != 0 && self.rxn == self.rwc {
                self.lat |= STAT_RF;
            }
        }
        if tx & 8 == 0 && rx & 8 == 0 {
            self.lat |= STAT_TF;
        }
    }

    fn pump(&mut self, ctx: &mut DeviceCtx<'_>) {
        let ctl = ctx.backing_u32(CTL);
        let rx = ctx.backing_u32(RXCTL);
        let tx = ctx.backing_u32(TXCTL);
        if ctl & 1 != 0 {
            if tx & 1 != 0 {
                while let Some(&w) = self.tx.front() {
                    if tx & 8 != 0 && self.twc != 0 && self.txn >= self.twc {
                        break;
                    }
                    self.tx.pop_front();
                    self.clock(ctx, w);
                }
            }
            if rx & 5 == 5 {
                while self.rx.len() < FIFO_DEPTH
                    && (rx & 8 == 0 || self.rwc == 0 || self.rxn < self.rwc)
                {
                    let w = self.tx.pop_front().unwrap_or(0);
                    self.clock(ctx, w);
                }
            }
        }
        self.irq(ctx);
    }

    fn irq(&mut self, ctx: &mut DeviceCtx<'_>) {
        let rx = ctx.backing_u32(RXCTL);
        let tx = ctx.backing_u32(TXCTL);
        if tx & 1 != 0 && tx & 0x70 != 0 && self.tx.len() < FIFO_DEPTH {
            ctx.notify(self.sec, Request::RaiseIfNotPending(TX_SID).encode());
        }
        if rx & 1 != 0 && rx & 0x70 != 0 && !self.rx.is_empty() {
            ctx.notify(self.sec, Request::RaiseIfNotPending(RX_SID).encode());
        }
    }

    fn window_read(&self, addr: u32, width: Width) -> u64 {
        let off = addr - WINDOW_BASE;
        let mut v = 0u64;
        for k in (0..width.bytes()).rev() {
            v = (v << 8) | u64::from(self.flash.read_byte(off.wrapping_add(u32::from(k))));
        }
        v
    }
}

impl Device for Spi2 {
    fn name(&self) -> &str {
        "spi2"
    }

    fn claims(&self) -> Vec<Range> {
        vec![
            Range::new(SPI2_BASE, 0x100),
            Range::new(WINDOW_BASE, WINDOW_SIZE),
        ]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        if (WINDOW_BASE..WINDOW_BASE + WINDOW_SIZE).contains(&addr) {
            return MmrRead::Value(self.window_read(addr, width));
        }
        match addr {
            STAT => MmrRead::Value(u64::from(self.stat())),
            RFIFO => {
                if let Some(w) = self.rx.pop_front() {
                    self.last = w;
                }
                self.pump(ctx);
                MmrRead::Value(u64::from(self.last))
            }
            // HRM Tables 29-22, 29-23: the set and clear ports' fields are R/W1S and R/W1C bits
            // of `IMSK`, so they read it
            IMSK | IMSK_SET | IMSK_CLR => MmrRead::Value(u64::from(self.imsk)),
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        if addr >= WINDOW_BASE {
            return MmrWrite::Backing; // the bus faults a window write nobody handles
        }
        let v = value as u32;
        match addr {
            SLVSEL => {
                let sel = v & 0x200 == 0 && v & 0x2 != 0;
                if sel && !self.flash.selected() {
                    self.flash.select();
                }
                if !sel && self.flash.selected() {
                    for line in self.flash.deselect() {
                        ctx.log(&line);
                    }
                }
                self.pump(ctx);
            }
            TFIFO => {
                if self.tx.len() < FIFO_DEPTH {
                    self.tx.push_back(v & 0xff);
                }
                self.pump(ctx);
            }
            CTL | RXCTL | TXCTL => {
                store_backing(ctx, addr, width, value);
                self.pump(ctx);
            }
            RWC => {
                self.rwc = v;
                self.rxn = 0;
                self.pump(ctx);
            }
            TWC => {
                self.twc = v;
                self.txn = 0;
            }
            IMSK_CLR => self.imsk &= !v,
            IMSK_SET => self.imsk |= v,
            STAT => self.lat &= !v,
            _ => {}
        }
        MmrWrite::Backing
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if from == self.sec && (token == u64::from(TX_SID) || token == u64::from(RX_SID)) {
            self.irq(ctx);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"SPI2")?;
        self.flash.snapshot(w)?;
        for q in [&self.tx, &self.rx] {
            w.put_u8(q.len() as u8)?;
            for &x in q {
                w.put_u32(x)?;
            }
        }
        for v in [
            self.last, self.rwc, self.twc, self.rxn, self.txn, self.imsk, self.lat,
        ] {
            w.put_u32(v)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"SPI2", "spi2")?;
        self.flash.restore(r)?;
        for which in 0..2 {
            let n = r.get_u8()?;
            let mut q = VecDeque::new();
            for _ in 0..n {
                q.push_back(r.get_u32()?);
            }
            if which == 0 {
                self.tx = q;
            } else {
                self.rx = q;
            }
        }
        self.last = r.get_u32()?;
        self.rwc = r.get_u32()?;
        self.twc = r.get_u32()?;
        self.rxn = r.get_u32()?;
        self.txn = r.get_u32()?;
        self.imsk = r.get_u32()?;
        self.lat = r.get_u32()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;
    use cpu_api::Bus;

    fn image() -> Vec<u8> {
        let mut v: Vec<u8> = (0..0x1_0000u32).map(|i| ((i * 7) & 0xff) as u8).collect();
        v[0xd000] = 1;
        v[0xd001] = 1;
        v
    }

    fn setup() -> (bus::SystemBus, Log) {
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(TX_SID, DeviceId(1));
        s.add_retire_listener(RX_SID, DeviceId(1));
        let sec = add(&mut b, s);
        add(
            &mut b,
            Spi2::new(NorFlash::new(image(), NorFlash::default_id()), sec),
        );
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        (b, log)
    }

    /// The bootloader's polled `spi2_xfer`: one word per TWC/RWC = 1, a TFIFO write, wait for
    /// TF in STAT, clear it, pop RFIFO. Set up as `boot_spi_init` does: CLK, DLY, SLVSEL idle,
    /// CTL then TXCTL/RXCTL with TWCEN/RWCEN, then the enables.
    fn polled_byte(b: &mut bus::SystemBus, byte: u32) -> u32 {
        w32(b, TWC, 1);
        w32(b, RWC, 1);
        w32(b, TFIFO, byte);
        let st = r32(b, STAT);
        assert_eq!(st & (STAT_TF | STAT_RF), STAT_TF | STAT_RF);
        assert_eq!((st >> 12) & 7, 1, "one word in the RX FIFO");
        assert_eq!((st >> 16) & 7, 4, "TX FIFO empty");
        w32(b, STAT, STAT_TF);
        r32(b, RFIFO)
    }

    #[test]
    fn polled_path_reads_the_selector_and_status() {
        let (mut b, log) = setup();
        w32(&mut b, CLK, 1);
        w32(&mut b, SPI2_BASE + 0x14, 0x301);
        w32(&mut b, SLVSEL, 0x202);
        w32(&mut b, CTL, 2);
        w32(&mut b, TXCTL, 0x10c);
        w32(&mut b, RXCTL, 0x8);
        w32(&mut b, TXCTL, 0x10d);
        w32(&mut b, RXCTL, 0x9);
        w32(&mut b, CTL, 3);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // RDSR
        w32(&mut b, SLVSEL, 0x2);
        assert_eq!(polled_byte(&mut b, 0x05), 0xff);
        assert_eq!(polled_byte(&mut b, 0x00), 0x00);
        w32(&mut b, SLVSEL, 0x202);
        assert_eq!(model_lines(&log), ["flash 05 n=2"]);
        // READ the selector at 0xd000
        w32(&mut b, SLVSEL, 0x2);
        for c in [0x03, 0x00, 0xd0, 0x00] {
            assert_eq!(polled_byte(&mut b, c), 0xff);
        }
        assert_eq!(polled_byte(&mut b, 0), 1);
        assert_eq!(polled_byte(&mut b, 0), 1);
        w32(&mut b, SLVSEL, 0x202);
        assert_eq!(model_lines(&log), ["flash 03 n=6 at 00d000"]);
        // the RX FIFO empty: the last word again; RF stays latched (the polled path clears
        // only TF, so STAT reads 0x41c00 every time in the real log); no interrupts
        assert_eq!(r32(&mut b, RFIFO), 1);
        assert_eq!(r32(&mut b, STAT) & (STAT_TF | STAT_RF), STAT_RF);
        // the window
        all_lines(&log);
        assert_eq!(b.read(WINDOW_BASE + 0xd000, Width::B2).unwrap(), 0x0101);
        assert_eq!(b.read(WINDOW_BASE + 0x4, Width::B4).unwrap(), 0x312a_231c);
        assert_eq!(b.read(WINDOW_BASE + 0x3_0000, Width::B1).unwrap(), 0xff);
        assert!(b.write(WINDOW_BASE, Width::B1, 0).is_err());
        assert_eq!(
            all_lines(&log).len(),
            0,
            "window reads are not MMR accesses"
        );
    }

    /// A register-driven full-duplex driver (waffle-boot's flash path, described): `STAT` W1C,
    /// REN, then TEN with TTI and no word counts, then for each word poll `STAT` until TFF is
    /// clear, write `TFIFO`, poll until RFE is clear, read `RFIFO`. RFE follows the RX FIFO
    /// (HRM Table 29-31); TF latches per word and is write-one-to-clear as before; a `STAT`
    /// write does not touch RFE.
    #[test]
    fn register_driver_polls_rfe_and_tff() {
        let (mut b, log) = setup();
        let poll_clear = |b: &mut bus::SystemBus, bit: u32| {
            for _ in 0..4 {
                if r32(b, STAT) & bit == 0 {
                    return;
                }
            }
            panic!("STAT bit {bit:#x} never cleared");
        };
        w32(&mut b, CTL, 2);
        w32(&mut b, CTL, 3);
        assert_eq!(
            r32(&mut b, STAT),
            STAT_RFE | (4 << 16),
            "reset: RX empty, TX empty"
        );
        w32(&mut b, STAT, 0xffff_ffff);
        assert_eq!(
            r32(&mut b, STAT) & (STAT_RFE | STAT_TFF),
            STAT_RFE,
            "W1C keeps RFE"
        );
        w32(&mut b, RXCTL, 1);
        w32(&mut b, TXCTL, 5);
        // RDID: the command, then three words clocked in
        w32(&mut b, SLVSEL, 0x2);
        let mut got = Vec::new();
        for c in [0x9f, 0, 0, 0] {
            poll_clear(&mut b, STAT_TFF);
            w32(&mut b, TFIFO, c);
            poll_clear(&mut b, STAT_RFE);
            let st = r32(&mut b, STAT);
            assert_eq!((st >> 12) & 7, 1, "one word waits");
            assert_eq!(st & STAT_TF, STAT_TF, "TF per word");
            got.push(r32(&mut b, RFIFO));
            assert_eq!(r32(&mut b, STAT) & STAT_RFE, STAT_RFE, "the word was taken");
            w32(&mut b, STAT, STAT_TF);
            assert_eq!(r32(&mut b, STAT) & STAT_TF, 0, "TF is W1C");
        }
        w32(&mut b, SLVSEL, 0x202);
        assert_eq!(got, [0xff, 0xef, 0x40, 0x14]);
        assert_eq!(model_lines(&log), ["flash 9f n=4"]);
        // the convention, not the hardware: with TEN off the TX FIFO holds its words, yet TFS
        // reads 4 and TFF 0 as in the reference (module doc)
        w32(&mut b, TXCTL, 0);
        for k in 0..FIFO_DEPTH as u32 {
            w32(&mut b, TFIFO, k);
        }
        assert_eq!(r32(&mut b, STAT) & (STAT_TFF | (7 << 16)), 4 << 16);
    }

    /// HRM Table A-57: `SPI2_IMSK` is at offset `0x30`; `0x2c` is not a register.
    #[test]
    fn imsk_reads_at_0x30() {
        let (mut b, _log) = setup();
        w32(&mut b, IMSK_SET, 0xc00);
        w32(&mut b, IMSK_CLR, 0x400);
        assert_eq!(r32(&mut b, SPI2_BASE + 0x30), 0x800);
        assert_eq!(r32(&mut b, SPI2_BASE + 0x2c), 0, "0x2c is not IMSK");
        // HRM Tables 29-22, 29-23: the set and clear ports read the mask, not what was written
        assert_eq!(r32(&mut b, IMSK_SET), 0x800);
        assert_eq!(r32(&mut b, IMSK_CLR), 0x800);
    }

    /// ADI's interrupt-mode driver as observed on the firmware: TEN with a
    /// TDR level raises the TX data request while the FIFO has room; the handler fills the
    /// FIFO and clears TEN when done; REN with RDR and RTI clocks the reply; RF latches at RWC;
    /// the RX request raises while words wait; both are re-evaluated at SEC0_END.
    #[test]
    fn interrupt_mode_data_requests_are_levels() {
        let (mut b, log) = setup();
        w32(&mut b, sec::SCTL0 + 8 * TX_SID, SCTL_SEN_IEN);
        w32(&mut b, sec::SCTL0 + 8 * RX_SID, SCTL_SEN_IEN);
        w32(&mut b, CTL, 2);
        w32(&mut b, TXCTL, 0x138);
        w32(&mut b, RXCTL, 0x38);
        w32(&mut b, SLVSEL, 0x2);
        // RDID: 1 command byte out, then 6 words in
        w32(&mut b, TWC, 1);
        w32(&mut b, RWC, 6);
        w32(&mut b, IMSK_SET, STAT_TF);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        w32(&mut b, TXCTL, 0x139);
        assert_eq!(
            model_lines(&log),
            ["sec raise 2e"],
            "TEN with a TDR level and room"
        );
        w32(&mut b, CTL, 3);
        assert_eq!(model_lines(&log), Vec::<String>::new(), "already pending");
        assert_eq!(r32(&mut b, IMSK), STAT_TF);
        w32(&mut b, TFIFO, 0x9f);
        assert_eq!(r32(&mut b, STAT) & STAT_TF, STAT_TF, "TWC reached");
        assert_eq!(
            (r32(&mut b, STAT) >> 12) & 7,
            0,
            "REN off: nothing received"
        );
        // the handler: TEN off, then retire; a level that is gone raises nothing
        w32(&mut b, TXCTL, 0x138);
        w32(&mut b, STAT, STAT_TF);
        w32(&mut b, sec::END, TX_SID);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // receive: REN | RTI | RWCEN | RDR clocks dummies up to RWC
        w32(&mut b, RXCTL, 0x3d);
        assert_eq!(model_lines(&log), ["sec raise 2f"]);
        assert_eq!(r32(&mut b, STAT) & STAT_RF, STAT_RF);
        assert_eq!((r32(&mut b, STAT) >> 12) & 7, 3, "6 words in halves");
        let got: Vec<u32> = (0..6).map(|_| r32(&mut b, RFIFO)).collect();
        assert_eq!(got, [0xef, 0x40, 0x14, 0xff, 0xff, 0xff]);
        assert_eq!((r32(&mut b, STAT) >> 12) & 7, 0);
        w32(&mut b, RXCTL, 0x38);
        w32(&mut b, SLVSEL, 0x202);
        assert_eq!(model_lines(&log), ["flash 9f n=7"]);
        w32(&mut b, sec::END, RX_SID);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // the retire re-evaluates a level that is still there
        w32(&mut b, TXCTL, 0x139);
        assert_eq!(model_lines(&log), ["sec raise 2e"]);
        w32(&mut b, sec::END, TX_SID);
        assert_eq!(model_lines(&log), ["sec raise 2e"]);
        let mut s = Vec::new();
        b.device(DeviceId(1)).snapshot(&mut s).unwrap();
        let mut d = Spi2::new(NorFlash::new(image(), NorFlash::default_id()), DeviceId(0));
        d.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        d.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
    }
}
