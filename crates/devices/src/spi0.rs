//! SPI0: the master's link to the slave Blackfin, with a scriptable peer standing for the
//! slave, and the transfer-finished status the bridge's interrupt path uses.
//!
//! HRM: "Serial Peripheral Interface (SPI)" chapter. Addresses checked against Table A-55, `SLVSEL`
//! SSE3/SSEL3 against Table 29-30, `STAT` TF and its write-one-to-clear against Table 29-31, the
//! status SID against Table 29-2. Layout as the reference boot emulator and the firmware use it: `SPI0` at `0x20055000` with the same registers as SPI2 (`spi2`);
//! `SLVSEL` bit 3 SSE3 / bit 11 SSEL3 is the slave (`// observed:` the master's chip select to
//! the slave is the GPIO PC11 during the bridge, and SSEL3 during the slave's boot stream).
//! SEC source: `0x25` (status).
//!
//! Behaviour, from the reference's source, lines 289–291 (reads), 366–379 (writes) and 591–598
//! (`[bridge]` status):
//!
//! - The **polled boot stream** (`bfs_spi_send`): a `SLVSEL` write with SSE3 and SSEL3 low
//!   selects the slave (`spi0 select`), one with SSEL3 high deselects it (`spi0 deselect <n>`
//!   with the bytes sent in the selection). Each `TFIFO` write sends one byte to the peer
//!   and latches the peer's answer for the next `RFIFO` read. `STAT` reads what was written
//!   with TF (bit 11) set: a transfer always finishes at once. The default peer answers the
//!   first byte of a selection with `spi0_answer` (`ff`, the slave acknowledging the boot
//!   command) and `ff` after it, and records every byte (the reference's `spi0_tx.bin`).
//! - The **bridge's status interrupt**: TF latches when the TX DMA channel (DMA4) completes
//!   (the DMA model notifies this device); `ILAT` (`0x44`) and `ILAT_CLR` (`0x48`) read the
//!   latch, `IMSK` (`0x30`) and `IMSK_SET`/`CLR` (`0x38`/`0x34`) the mask they change (Tables
//!   29-19 to 29-23), `STAT` and `ILAT_CLR` are write-one-to-clear for it. Latch & mask raises the
//!   status source, re-evaluated after each of those accesses and at the source's `SEC0_END`.
//!   The reference models this only with `[bridge]`; the emulator always has a slave, so it is
//!   always on (the only difference is `ILAT` reading the latch instead of memory).
//! - **`STAT`'s FIFO fields** (HRM Table 29-31, pp. 29-70–29-71; p. 29-11). They are not in
//!   the reference, whose `STAT` is only what was written with TF set. The register path's RX FIFO
//!   is the latched answer: it counts as one word from the `TFIFO` write until an `RFIFO` read
//!   takes it. So RFE (bit 22) is 1 exactly while no answer waits, and RFS (bits 14:12) reads 1
//!   ("25% full", one word as `spi2` counts it) while one does. A second `TFIFO` write before the
//!   read replaces the answer, as before: the factory boot stream reads after every write. TFF (bit
//!   23) is always 0, because the word leaves at once and the TX FIFO never holds one. TF reads set
//!   as before, and its DMA latch and W1C behave as before. Every other field reads what was
//!   written. A register-driven driver polls TFF clear before each `TFIFO` write and RFE clear
//!   before each `RFIFO` read.
//! - DMA data (the bridge's requests and replies) moves through the DMA model's endpoints;
//!   the slave's half of the protocol is not this module's (it is the slave core in the
//!   emulator; the reference's `[bridge]` responder is deliberately not ported).

use crate::sec::Request;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::Rc;

/// The block's base.
pub const SPI0_BASE: u32 = 0x2005_5000;
/// `SPI0_SLVSEL`.
pub const SLVSEL: u32 = SPI0_BASE + 0x18;
/// `SPI0_IMSK`.
pub const IMSK: u32 = SPI0_BASE + 0x30;
/// `SPI0_IMSK_CLR`.
pub const IMSK_CLR: u32 = SPI0_BASE + 0x34;
/// `SPI0_IMSK_SET`.
pub const IMSK_SET: u32 = SPI0_BASE + 0x38;
/// `SPI0_STAT`.
pub const STAT: u32 = SPI0_BASE + 0x40;
/// `SPI0_ILAT`.
pub const ILAT: u32 = SPI0_BASE + 0x44;
/// `SPI0_ILAT_CLR`.
pub const ILAT_CLR: u32 = SPI0_BASE + 0x48;
/// `SPI0_RFIFO`.
pub const RFIFO: u32 = SPI0_BASE + 0x50;
/// `SPI0_TFIFO`.
pub const TFIFO: u32 = SPI0_BASE + 0x58;
/// `STAT.TF`.
pub const STAT_TF: u32 = 0x800;
/// `STAT.RFS`, the RX FIFO's status (HRM Table 29-31).
pub const STAT_RFS: u32 = 7 << 12;
/// `STAT.RFE`: the RX FIFO is empty (HRM Table 29-31).
pub const STAT_RFE: u32 = 1 << 22;
/// `STAT.TFF`: the TX FIFO is full (HRM Table 29-31).
pub const STAT_TFF: u32 = 1 << 23;
/// The status SEC source.
pub const STATUS_SID: u32 = 0x25;
/// The notification token the DMA model sends when the TX channel completes.
pub const TOKEN_TX_DMA_DONE: u64 = 1 << 40;
/// The DMA channel of SPI0 TX (observed in the SPI bridge).
pub const TX_DMA: u8 = 4;
/// The DMA channel of SPI0 RX.
pub const RX_DMA: u8 = 5;

/// What stands in for the slave on the other end of SPI0.
pub trait Spi0Peer {
    /// A byte sent; `index` counts bytes in this selection from 0; `selected` says whether the
    /// chip select is active. Returns the byte the peer drives back.
    fn transfer(&mut self, byte: u8, index: u64, selected: bool) -> u8;

    /// State that affects future behaviour.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;

    /// The inverse of `snapshot`.
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
}

/// The reference's peer: the first byte of a selection is answered with `answer`, every other with
/// `ff`; nothing listens while deselected.
pub struct FirstByteAnswer {
    answer: u8,
}

impl FirstByteAnswer {
    /// Answer the first byte with `answer`.
    pub fn new(answer: u8) -> FirstByteAnswer {
        FirstByteAnswer { answer }
    }
}

impl Spi0Peer for FirstByteAnswer {
    fn transfer(&mut self, _byte: u8, index: u64, selected: bool) -> u8 {
        if selected && index == 0 {
            self.answer
        } else {
            0xff
        }
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// A scripted peer: answers the given bytes in order across selections, `ff` when the script
/// runs out or while deselected.
pub struct Scripted {
    answers: VecDeque<u8>,
}

impl Scripted {
    /// Answer `answers` in order.
    pub fn new(answers: Vec<u8>) -> Scripted {
        Scripted {
            answers: answers.into(),
        }
    }
}

impl Spi0Peer for Scripted {
    fn transfer(&mut self, _byte: u8, _index: u64, selected: bool) -> u8 {
        if !selected {
            return 0xff;
        }
        self.answers.pop_front().unwrap_or(0xff)
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let v: Vec<u8> = self.answers.iter().copied().collect();
        w.put_bytes(&v)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.answers = r.get_bytes(1 << 24)?.into();
        Ok(())
    }
}

/// The block.
pub struct Spi0 {
    peer: Box<dyn Spi0Peer>,
    capture: Option<Rc<RefCell<Vec<u8>>>>,
    selected: bool,
    n: u64,
    resp: u8,
    /// The latched answer has not been read from `RFIFO` yet (the RX FIFO holds one word).
    rx_full: bool,
    bytes: u64,
    lat: u32,
    imsk: u32,
    sec: DeviceId,
}

impl Spi0 {
    /// SPI0 with `peer`, raising its status source on `sec`.
    pub fn new(peer: Box<dyn Spi0Peer>, sec: DeviceId) -> Spi0 {
        Spi0 {
            peer,
            capture: None,
            selected: false,
            n: 0,
            resp: 0xff,
            rx_full: false,
            bytes: 0,
            lat: 0,
            imsk: 0,
            sec,
        }
    }

    /// Record every byte sent (the reference's `spi0_tx.bin`).
    pub fn set_capture(&mut self, sink: Rc<RefCell<Vec<u8>>>) {
        self.capture = Some(sink);
    }

    /// Bytes sent so far.
    pub fn bytes_sent(&self) -> u64 {
        self.bytes
    }

    fn irq(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.lat & self.imsk & STAT_TF != 0 {
            ctx.notify(self.sec, Request::RaiseIfNotPending(STATUS_SID).encode());
        }
    }
}

impl Device for Spi0 {
    fn name(&self) -> &str {
        "spi0"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(SPI0_BASE, 0x100)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        match addr {
            STAT => {
                let fifo = if self.rx_full { 1 << 12 } else { STAT_RFE };
                let v =
                    (ctx.backing_u32(STAT) & !(STAT_RFS | STAT_RFE | STAT_TFF)) | STAT_TF | fifo;
                MmrRead::Value(u64::from(v) & width.mask())
            }
            RFIFO => {
                self.rx_full = false;
                MmrRead::Value(u64::from(self.resp))
            }
            ILAT | ILAT_CLR => MmrRead::Value(u64::from(self.lat)),
            // HRM Tables 29-21 to 29-23: the set and clear ports read the mask they change
            IMSK | IMSK_SET | IMSK_CLR => MmrRead::Value(u64::from(self.imsk)),
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let v = value as u32;
        match addr {
            SLVSEL => {
                let sel = v & 0x800 == 0 && v & 0x8 != 0;
                if sel && !self.selected {
                    self.n = 0;
                    ctx.log("spi0 select");
                }
                if !sel && self.selected {
                    ctx.log_fmt(format_args!("spi0 deselect {}", self.n));
                }
                self.selected = sel;
            }
            TFIFO => {
                let b = (v & 0xff) as u8;
                self.resp = self.peer.transfer(b, self.n, self.selected);
                self.rx_full = true;
                self.n += 1;
                self.bytes += 1;
                if let Some(c) = &self.capture {
                    c.borrow_mut().push(b);
                }
            }
            IMSK_SET => {
                self.imsk |= v;
                self.irq(ctx);
            }
            IMSK_CLR => {
                self.imsk &= !v;
                self.irq(ctx);
            }
            // HRM Table 29-20: `ILAT_CLR` is write-one-to-clear on `ILAT`, as `STAT` is
            STAT | ILAT_CLR => {
                self.lat &= !v;
                self.irq(ctx);
            }
            _ => {}
        }
        MmrWrite::Backing
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if token == TOKEN_TX_DMA_DONE {
            self.lat |= STAT_TF;
            self.irq(ctx);
        } else if from == self.sec && token == u64::from(STATUS_SID) {
            self.irq(ctx);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"SPI0")?;
        w.put_u8(u8::from(self.selected))?;
        w.put_u64(self.n)?;
        w.put_u8(self.resp)?;
        w.put_u64(self.bytes)?;
        w.put_u32(self.lat)?;
        w.put_u32(self.imsk)?;
        let mut buf = Vec::new();
        self.peer.snapshot(&mut buf)?;
        w.put_bytes(&buf)?;
        // written only while an answer waits, so a snapshot between reads is as before
        if self.rx_full {
            w.put_u8(1)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"SPI0", "spi0")?;
        self.selected = r.get_u8()? != 0;
        self.n = r.get_u64()?;
        self.resp = r.get_u8()?;
        self.bytes = r.get_u64()?;
        self.lat = r.get_u32()?;
        self.imsk = r.get_u32()?;
        let buf = r.get_bytes(1 << 24)?;
        self.peer.restore(&mut buf.as_slice())?;
        let mut rest = Vec::new();
        r.read_to_end(&mut rest)?;
        self.rx_full = rest.first() == Some(&1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;
    use cpu_api::Bus;

    /// The slave boot stream as `bfs_spi_send` sends it: select, one byte per TFIFO write
    /// with STAT polled for TF and cleared, RFIFO read, deselect.
    #[test]
    fn polled_bytes_and_the_peer_answer() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut s = Spi0::new(Box::new(FirstByteAnswer::new(0xff)), sec);
        let cap = Rc::new(RefCell::new(Vec::new()));
        s.set_capture(cap.clone());
        add(&mut b, s);
        w32(&mut b, SLVSEL, 0x808);
        assert_eq!(r32(&mut b, SLVSEL), 0x808);
        w32(&mut b, SLVSEL, 0x8);
        w32(&mut b, SLVSEL, 0x8);
        for byte in [0x03u32, 0x00, 0x88, 0x00] {
            w32(&mut b, SPI0_BASE + 0x24, 1);
            w32(&mut b, SPI0_BASE + 0x1c, 1);
            w32(&mut b, TFIFO, byte);
            assert_eq!(r32(&mut b, STAT) & STAT_TF, STAT_TF);
            w32(&mut b, STAT, STAT_TF);
            assert_eq!(r32(&mut b, RFIFO), 0xff);
        }
        w32(&mut b, SLVSEL, 0x808);
        assert_eq!(model_lines(&log), ["spi0 select", "spi0 deselect 4"]);
        assert_eq!(cap.borrow().as_slice(), &[3, 0, 0x88, 0]);
        // a scripted peer answers in order, nothing while deselected
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        add(
            &mut b,
            Spi0::new(Box::new(Scripted::new(vec![0x11, 0x22])), sec),
        );
        w32(&mut b, TFIFO, 0);
        assert_eq!(r32(&mut b, RFIFO), 0xff);
        w32(&mut b, SLVSEL, 0x8);
        w32(&mut b, TFIFO, 0);
        assert_eq!(r32(&mut b, RFIFO), 0x11);
        w32(&mut b, TFIFO, 0);
        assert_eq!(r32(&mut b, RFIFO), 0x22);
        w32(&mut b, TFIFO, 0);
        assert_eq!(r32(&mut b, RFIFO), 0xff);
        w32(&mut b, SLVSEL, 0x808);
        assert_eq!(model_lines(&log), ["spi0 select", "spi0 deselect 3"]);
    }

    /// A register-driven driver of the boot link (waffle-boot's, described): for each byte,
    /// poll `STAT` until TFF is clear, write `TFIFO`, poll until RFE is clear, read `RFIFO`.
    /// The latched answer is the RX FIFO's one word (RFE clear, RFS 1) until the read takes
    /// it; TF reads set throughout and a `STAT` write does not touch the FIFO fields.
    #[test]
    fn register_driver_polls_rfe_and_tff() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let spi0 = add(
            &mut b,
            Spi0::new(Box::new(Scripted::new(vec![0x5a, 0x01, 0x0a])), sec),
        );
        let poll_clear = |b: &mut bus::SystemBus, bit: u32| {
            for _ in 0..4 {
                if r32(b, STAT) & bit == 0 {
                    return;
                }
            }
            panic!("STAT bit {bit:#x} never cleared");
        };
        assert_eq!(
            r32(&mut b, STAT),
            STAT_RFE | STAT_TF,
            "reset: nothing to read"
        );
        w32(&mut b, STAT, 0xffff_ffff);
        assert_eq!(
            r32(&mut b, STAT) & (STAT_RFE | STAT_TFF | STAT_RFS | STAT_TF),
            STAT_RFE | STAT_TF,
            "a W1C write leaves the FIFO fields to the FIFO"
        );
        w32(&mut b, STAT, 0);
        w32(&mut b, SLVSEL, 0x8);
        let mut got = Vec::new();
        for byte in [0x01u32, 0x0a, 0x00] {
            poll_clear(&mut b, STAT_TFF);
            w32(&mut b, TFIFO, byte);
            poll_clear(&mut b, STAT_RFE);
            assert_eq!(r32(&mut b, STAT), STAT_TF | (1 << 12), "one word waits");
            got.push(r32(&mut b, RFIFO));
            assert_eq!(r32(&mut b, STAT), STAT_TF | STAT_RFE, "the word was taken");
        }
        w32(&mut b, SLVSEL, 0x808);
        assert_eq!(got, [0x5a, 0x01, 0x0a]);
        assert_eq!(model_lines(&log), ["spi0 select", "spi0 deselect 3"]);
        // a read with nothing waiting repeats the answer and leaves RFE set
        assert_eq!(r32(&mut b, RFIFO), 0x0a);
        assert_eq!(r32(&mut b, STAT) & STAT_RFE, STAT_RFE);
        // a narrower read sees the low bytes of the same value
        w32(&mut b, TFIFO, 0);
        assert_eq!(
            b.read(STAT, Width::B2).unwrap(),
            u64::from(STAT_TF | (1 << 12))
        );
        // the waiting word survives a snapshot; with none waiting the section is as before
        let mut s = Vec::new();
        b.device(spi0).snapshot(&mut s).unwrap();
        let mut d = Spi0::new(Box::new(Scripted::new(vec![])), sec);
        d.restore(&mut s.as_slice()).unwrap();
        assert!(d.rx_full);
        r32(&mut b, RFIFO);
        let mut s2 = Vec::new();
        b.device(spi0).snapshot(&mut s2).unwrap();
        assert_eq!(s2.len() + 1, s.len(), "the flag is written only while set");
        d.restore(&mut s2.as_slice()).unwrap();
        assert!(!d.rx_full);
    }

    /// The bridge's TX path: STAT W1C, DMA4 completes (the DMA model notifies), TF latches in
    /// ILAT; IMSK_SET raises the status source; the ISR masks, clears, retires.
    #[test]
    fn tx_done_latches_tf_and_raises_when_masked_in() {
        let (mut b, log) = bus();
        let mut sec_dev = Sec::new();
        sec_dev.add_retire_listener(STATUS_SID, DeviceId(1));
        let sec = add(&mut b, sec_dev);
        let spi0 = add(&mut b, Spi0::new(Box::new(FirstByteAnswer::new(0xff)), sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * STATUS_SID, SCTL_SEN_IEN);
        w32(&mut b, STAT, 0xffff_ffff);
        // what was written, with TF set and the FIFO fields from the (empty) RX FIFO: RFE set,
        // RFS and TFF clear
        assert_eq!(r32(&mut b, STAT), 0xff7f_8fff, "reads back with TF");
        assert_eq!(r32(&mut b, ILAT), 0);
        struct Poke(DeviceId);
        impl Device for Poke {
            fn name(&self) -> &str {
                "poke"
            }
            fn claims(&self) -> Vec<Range> {
                vec![Range::new(0x2005_9000, 4)]
            }
            fn write(&mut self, ctx: &mut DeviceCtx<'_>, _a: u32, _w: Width, _v: u64) -> MmrWrite {
                ctx.notify(self.0, TOKEN_TX_DMA_DONE);
                MmrWrite::Handled
            }
            fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        add(&mut b, Poke(spi0));
        w32(&mut b, 0x2005_9000, 0);
        assert_eq!(r32(&mut b, ILAT), STAT_TF);
        assert_eq!(model_lines(&log), Vec::<String>::new(), "not masked in");
        w32(&mut b, IMSK_SET, STAT_TF);
        assert_eq!(model_lines(&log), ["sec raise 25"]);
        // HRM Tables 29-20 to 29-23: the set and clear ports read the registers they change
        for port in [IMSK, IMSK_SET, IMSK_CLR] {
            assert_eq!(r32(&mut b, port), STAT_TF);
        }
        assert_eq!(r32(&mut b, ILAT_CLR), STAT_TF);
        w32(&mut b, IMSK_CLR, STAT_TF);
        assert_eq!(r32(&mut b, IMSK_SET), 0);
        w32(&mut b, ILAT_CLR, STAT_TF);
        assert_eq!(r32(&mut b, ILAT), 0, "ILAT_CLR is write-one-to-clear");
        assert_eq!(r32(&mut b, ILAT_CLR), 0);
        w32(&mut b, sec::END, STATUS_SID);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // a latch that stays while masked raises again at the retire
        w32(&mut b, 0x2005_9000, 0);
        w32(&mut b, IMSK_SET, STAT_TF);
        w32(&mut b, sec::END, STATUS_SID);
        assert_eq!(model_lines(&log), ["sec raise 25", "sec raise 25"]);
        let mut s = Vec::new();
        b.device(spi0).snapshot(&mut s).unwrap();
        let mut d = Spi0::new(Box::new(FirstByteAnswer::new(0)), sec);
        d.restore(&mut s.as_slice()).unwrap();
        assert_eq!(d.lat, STAT_TF);
    }
}
