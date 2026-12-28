//! The peripheral's side of a **paced** DMA channel: the register and descriptor walk that
//! [`crate::dma`] performs at once for the bootloader's channels, done element by element
//! at the rate a peripheral moves data (SPORT frames, SPI words, UART bytes).
//!
//! HRM: "Direct Memory Access (DMA)", chapter 19, checked with `dma` (review D): the `CFG` fields
//! as Table 19-26 gives them (TWOD bit 26, INT 1 after X, 2 after Y); registers a descriptor does
//! not load keep their values (p. 779), and RUN clears only at a FLOW stop (p. 769). What is
//! implemented is what the OS programs for its DMA channels, SPORT and SPI: register mode,
//! autobuffer (FLOW 1), descriptor list (FLOW 4, the next pointer first) and descriptor array (FLOW
//! 5–7, consecutive) with `NDSIZE + 1` words in the order `[next,] addr, cfg, xcnt, xmod, ycnt,
//! ymod`, a missing word keeping the register's current value (`// observed:` `sport_init` writes
//! `XCNT`/`XMOD`/`YCNT`/`YMOD`/`CFG` once and chains 2-word descriptors `{next, start}` that change
//! only the address); 1-D and 2-D addressing with signed modifiers (`XMOD` after each element but
//! the last of a row, `YMOD` after the last); `MSIZE` bytes per element, a receive's bytes short of
//! one held until the rest arrives (p. 19-14); INT = 1 raises after each X row, INT = 2 after the Y
//! count (`// observed:` the SPORT's receive half is 1-D with INT 1 and its transmit half 2-D with
//! INT 2, one interrupt per 64-frame block either way); FLOW 0 ends the program (RUN clears). The
//! current position is kept in the channel's `ADDR_CUR`, `XCNT_CUR`, `YCNT_CUR` and
//! `DSCPTR_CUR`/`DSCPTR_NXT` backing registers so the firmware reads what the hardware would show
//! between elements.
//!
//! The channel's `CFG`/`STAT` registers and its SEC source stay with the `dma` device: this
//! type is owned by the peripheral device, told to start and stop through [`dma::Paced`]
//! notifications, and reports interrupts and the end of the program back the same way.
//!
//! Not modelled: `PSIZE` (the peripheral bus width; the peripheral chooses its word size),
//! `SYNC`, the error conditions, bandwidth.

use crate::dma::{self, Paced};
use bus::{DeviceCtx, DeviceId};
use cpu_api::snap::{SnapRead, SnapWrite};
use std::io::{Read, Write};

/// `DMA_YCNT`.
pub const YCNT: u32 = 0x14;
/// `DMA_DSCPTR_PRV`.
pub const DSCPTR_PRV: u32 = 0x28;
/// `DMA_YCNT_CUR`.
pub const YCNT_CUR: u32 = 0x38;

/// Elements a single `read`/`write` call may move at most (a guard against a runaway
/// descriptor chain, not a hardware limit).
const MAX_ELEMS_PER_CALL: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Program {
    cfg: u32,
    addr: u32,
    xcnt_cfg: u32,
    ycnt_cfg: u32,
    xcnt: u32,
    xcnt_full: u32,
    ycnt: u32,
    xmod: i32,
    ymod: i32,
    start: u32,
    desc: u32,
}

impl Program {
    fn twod(&self) -> bool {
        self.cfg & (1 << 26) != 0
    }
    fn flow(&self) -> u32 {
        (self.cfg >> 12) & 7
    }
    fn int(&self) -> u32 {
        (self.cfg >> 20) & 3
    }
    fn msize(&self) -> usize {
        1 << ((self.cfg >> 8) & 7)
    }
    fn wnr(&self) -> bool {
        self.cfg & 2 != 0
    }
    /// Elements to the end of the row (an `XCNT` of 0 counts down from 2^32).
    fn row_left(&self) -> usize {
        self.xcnt.wrapping_sub(1) as usize + 1
    }
}

/// What one `read`/`write` call did, for the peripheral's bookkeeping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Bytes moved.
    pub bytes: usize,
    /// Work units (X rows for INT 1, whole units for INT 2) that asked for an interrupt.
    pub irqs: u32,
    /// Whether the program ran out (FLOW stop reached) during the call.
    pub finished: bool,
}

/// The peripheral side of channel `ch`.
pub struct PacedChannel {
    ch: u8,
    dma: DeviceId,
    prog: Option<Program>,
    /// Received bytes short of one `MSIZE` element, held in the channel's FIFO until the
    /// peripheral delivers the rest (HRM p. 19-14: `MSIZE / PSIZE` peripheral transfers per
    /// memory transfer).
    carry: Vec<u8>,
    /// Tests: one element at a time.
    #[cfg(test)]
    single: bool,
}

impl PacedChannel {
    /// For channel `ch`, reporting to the `dma` device.
    pub fn new(ch: u8, dma: DeviceId) -> PacedChannel {
        PacedChannel {
            ch,
            dma,
            prog: None,
            carry: Vec::new(),
            #[cfg(test)]
            single: false,
        }
    }

    /// The channel number.
    pub fn ch(&self) -> u8 {
        self.ch
    }

    /// Whether a program is loaded (the channel is running).
    pub fn running(&self) -> bool {
        self.prog.is_some()
    }

    /// Whether the running program writes memory (a receive channel).
    pub fn wnr(&self) -> Option<bool> {
        self.prog.map(|p| p.wnr())
    }

    /// Bytes per element of the running program.
    pub fn msize(&self) -> Option<usize> {
        self.prog.map(|p| p.msize())
    }

    /// Handle a `dma::Paced` notification addressed to this channel. Returns `true` if it was
    /// a start or stop of this channel.
    pub fn notify(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) -> bool {
        match Paced::decode(token) {
            Some(Paced::Start { ch, cfg }) if ch == self.ch => {
                self.start(ctx, cfg);
                true
            }
            Some(Paced::Stop { ch }) if ch == self.ch => {
                self.prog = None;
                self.carry.clear();
                true
            }
            _ => false,
        }
    }

    fn reg(&self, off: u32) -> u32 {
        dma::reg(self.ch, off)
    }

    fn word(ctx: &DeviceCtx<'_>, addr: u32) -> u32 {
        let mut b = [0u8; 4];
        match ctx.ram_read(addr, &mut b) {
            Ok(()) => u32::from_le_bytes(b),
            Err(_) => 0,
        }
    }

    /// `CFG` with EN was written: load the first work unit.
    pub fn start(&mut self, ctx: &mut DeviceCtx<'_>, cfg: u32) {
        let base = self.reg(0);
        let mut p = Program {
            cfg,
            addr: ctx.backing_u32(base + dma::ADDRSTART),
            xcnt_cfg: ctx.backing_u32(base + dma::XCNT),
            ycnt_cfg: ctx.backing_u32(base + YCNT),
            xcnt: 0,
            xcnt_full: 0,
            ycnt: 0,
            xmod: ctx.backing_u32(base + dma::XMOD) as i32,
            ymod: ctx.backing_u32(base + dma::YMOD) as i32,
            start: 0,
            desc: if (cfg >> 12) & 7 == 4 {
                ctx.backing_u32(base + dma::DSCPTR_NXT)
            } else {
                ctx.backing_u32(base + dma::DSCPTR_CUR)
            },
        };
        if p.flow() >= 4 {
            self.fetch(ctx, &mut p);
        }
        self.load_unit(ctx, &mut p);
        self.prog = Some(p);
        self.carry.clear();
        self.store_cur(ctx);
    }

    /// Fetch the next descriptor into `p` per `p.cfg`'s FLOW and NDSIZE.
    fn fetch(&self, ctx: &mut DeviceCtx<'_>, p: &mut Program) {
        ctx.set_dma_channel(u32::from(self.ch));
        let flow = p.flow();
        let nd = (((p.cfg >> 16) & 7) + 1) as usize;
        let mut w = [0u32; 8];
        for (k, slot) in w.iter_mut().enumerate().take(nd) {
            *slot = PacedChannel::word(ctx, p.desc.wrapping_add(4 * k as u32));
        }
        let base = self.reg(0);
        ctx.set_backing_u32(base + DSCPTR_PRV, p.desc);
        let mut k = 0;
        if flow == 4 {
            ctx.set_backing_u32(base + dma::DSCPTR_CUR, p.desc);
            p.desc = w[0];
            ctx.set_backing_u32(base + dma::DSCPTR_NXT, p.desc);
            k = 1;
        } else {
            p.desc = p.desc.wrapping_add(4 * nd as u32);
            ctx.set_backing_u32(base + dma::DSCPTR_CUR, p.desc);
        }
        let mut vals = [
            p.addr,
            p.cfg,
            p.xcnt_cfg,
            p.xmod as u32,
            p.ycnt_cfg,
            p.ymod as u32,
        ];
        for v in vals.iter_mut() {
            if k < nd {
                *v = w[k];
                k += 1;
            }
        }
        p.addr = vals[0];
        p.cfg = vals[1];
        p.xcnt_cfg = vals[2];
        p.xmod = vals[3] as i32;
        p.ycnt_cfg = vals[4];
        p.ymod = vals[5] as i32;
    }

    fn load_unit(&self, ctx: &mut DeviceCtx<'_>, p: &mut Program) {
        p.xcnt = p.xcnt_cfg;
        p.xcnt_full = p.xcnt_cfg;
        p.ycnt = if p.twod() { p.ycnt_cfg } else { 1 };
        p.start = p.addr;
        // for the log line only; a descriptor may hold anything
        let rows = u64::from(p.ycnt.max(1));
        let bytes = (u64::from(p.xcnt) * rows).wrapping_mul(p.msize() as u64);
        ctx.log_fmt(format_args!(
            "dma{} {}{:08x}+{:x}",
            self.ch,
            if p.wnr() { 'w' } else { 'r' },
            p.addr,
            bytes
        ));
    }

    fn store_cur(&self, ctx: &mut DeviceCtx<'_>) {
        let base = self.reg(0);
        if let Some(p) = &self.prog {
            ctx.set_backing_u32(base + dma::ADDR_CUR, p.addr);
            ctx.set_backing_u32(base + dma::XCNT_CUR, p.xcnt);
            ctx.set_backing_u32(base + YCNT_CUR, p.ycnt);
        }
    }

    /// How many of the next `most` elements to move at once: what is left of the row, whose last
    /// element alone does more than move on ([`PacedChannel::advance`]).
    fn at_once(&self, p: &Program, most: usize) -> usize {
        #[cfg(test)]
        if self.single {
            return most.min(1);
        }
        most.min(p.row_left())
    }

    /// Move the position past `n` elements, at most what is left of the row
    /// ([`Program::row_left`]); returns `(irq, finished)`.
    fn advance(&mut self, ctx: &mut DeviceCtx<'_>, n: usize) -> (bool, bool) {
        let Some(p) = self.prog.as_mut() else {
            return (false, true);
        };
        let n = n as u32;
        p.xcnt = p.xcnt.wrapping_sub(n);
        if p.xcnt != 0 {
            p.addr = p.addr.wrapping_add(n.wrapping_mul(p.xmod as u32));
            return (false, false);
        }
        p.addr = p.addr.wrapping_add((n - 1).wrapping_mul(p.xmod as u32));
        let mut p = *p;
        let mut irq = false;
        // a row is done
        if p.int() == 1 {
            irq = true;
        }
        if p.ycnt > 1 {
            p.ycnt -= 1;
            p.xcnt = p.xcnt_full;
            p.addr = p.addr.wrapping_add(p.ymod as u32);
            self.prog = Some(p);
            return (irq, false);
        }
        // the work unit is done
        if p.int() == 2 {
            irq = true;
        }
        match p.flow() {
            0 => {
                self.prog = None;
                return (irq, true);
            }
            1 => {
                p.addr = p.start;
                p.xcnt = p.xcnt_full;
                p.ycnt = if p.twod() { p.ycnt_cfg } else { 1 };
            }
            _ => {
                self.fetch(ctx, &mut p);
                self.load_unit(ctx, &mut p);
                if p.xcnt == 0 {
                    self.prog = None;
                    return (irq, true);
                }
            }
        }
        self.prog = Some(p);
        (irq, false)
    }

    /// A memory-read channel: take up to `max_elems` elements from memory, following the
    /// program, into `out`. Stops at the program's end.
    pub fn read(&mut self, ctx: &mut DeviceCtx<'_>, max_elems: usize, out: &mut Vec<u8>) -> Moved {
        ctx.set_dma_channel(u32::from(self.ch));
        let mut m = Moved::default();
        let mut left = max_elems.min(MAX_ELEMS_PER_CALL);
        while left > 0 {
            let Some(p) = &self.prog else {
                m.finished = true;
                break;
            };
            if p.wnr() {
                break;
            }
            let n = p.msize();
            let k = self.at_once(p, left);
            let start = out.len();
            out.resize(start + k * n, 0);
            ctx.ram_read_row(p.addr, p.xmod as u32, n, &mut out[start..]);
            left -= k;
            m.bytes += k * n;
            let (irq, fin) = self.advance(ctx, k);
            if irq {
                m.irqs += 1;
            }
            if fin {
                m.finished = true;
                break;
            }
        }
        self.store_cur(ctx);
        self.report(ctx, &m);
        m
    }

    /// A memory-read channel, by the peripheral's side: `bytes` bytes into `out`, whatever the
    /// program's element size. What an `MSIZE` element holds past them stays in the channel's
    /// FIFO for the next call (HRM p. 19-14: `MSIZE / PSIZE` peripheral transfers per memory
    /// transfer). Fewer bytes at the program's end.
    pub fn read_bytes(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        bytes: usize,
        out: &mut Vec<u8>,
    ) -> Moved {
        let start = out.len();
        let held = self.carry.len().min(bytes);
        out.extend(self.carry.drain(..held));
        let mut m = Moved::default();
        while out.len() < start + bytes {
            let Some(p) = &self.prog else {
                break;
            };
            let elems = (start + bytes - out.len()).div_ceil(p.msize());
            let had = out.len();
            let k = self.read(ctx, elems, out);
            m.bytes += k.bytes;
            m.irqs += k.irqs;
            m.finished |= k.finished;
            if out.len() == had || k.finished {
                break;
            }
        }
        if out.len() > start + bytes {
            self.carry.extend(out.drain(start + bytes..));
        }
        m
    }

    /// A memory-write channel: store `data` (whole elements) following the program. Returns
    /// what was moved; bytes past the program's end are dropped.
    pub fn write(&mut self, ctx: &mut DeviceCtx<'_>, input: &[u8]) -> Moved {
        ctx.set_dma_channel(u32::from(self.ch));
        // The carry's buffer is kept from call to call (a peripheral that delivers a byte at
        // a time into wider elements would otherwise allocate for every byte).
        let mut held = std::mem::take(&mut self.carry);
        let from_held = !held.is_empty();
        if from_held {
            held.extend_from_slice(input);
        }
        let data = if from_held { &held[..] } else { input };
        let mut m = Moved::default();
        let mut off = 0usize;
        let mut left = MAX_ELEMS_PER_CALL;
        let mut rest = None;
        while off < data.len() && left > 0 {
            let Some(p) = &self.prog else {
                m.finished = true;
                break;
            };
            if !p.wnr() {
                break;
            }
            let n = p.msize();
            let k = self.at_once(p, left.min((data.len() - off) / n));
            if k == 0 {
                rest = Some(off);
                break;
            }
            ctx.ram_write_row(p.addr, p.xmod as u32, n, &data[off..off + k * n]);
            off += k * n;
            left -= k;
            m.bytes += k * n;
            let (irq, fin) = self.advance(ctx, k);
            if irq {
                m.irqs += 1;
            }
            if fin {
                m.finished = true;
                break;
            }
        }
        // The bytes short of an element wait for the next call; any others are dropped.
        match rest {
            Some(off) if from_held => {
                held.drain(..off);
            }
            Some(off) => {
                held.clear();
                held.extend_from_slice(&input[off..]);
            }
            None => held.clear(),
        }
        self.carry = held;
        self.store_cur(ctx);
        self.report(ctx, &m);
        m
    }

    fn report(&self, ctx: &mut DeviceCtx<'_>, m: &Moved) {
        for _ in 0..m.irqs {
            ctx.notify(self.dma, Paced::Irq { ch: self.ch }.encode());
        }
        if m.finished {
            ctx.notify(self.dma, Paced::Finished { ch: self.ch }.encode());
        }
    }

    /// Serialize the running program.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"PACD")?;
        w.put_u8(u8::from(self.prog.is_some()))?;
        if let Some(p) = &self.prog {
            for v in [
                p.cfg,
                p.addr,
                p.xcnt_cfg,
                p.ycnt_cfg,
                p.xcnt,
                p.xcnt_full,
                p.ycnt,
                p.xmod as u32,
                p.ymod as u32,
                p.start,
                p.desc,
            ] {
                w.put_u32(v)?;
            }
        }
        w.put_u32(self.carry.len() as u32)?;
        w.write_all(&self.carry)?;
        Ok(())
    }

    /// The inverse of [`PacedChannel::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"PACD", "paced channel")?;
        self.prog = if r.get_u8()? != 0 {
            let mut v = [0u32; 11];
            for x in v.iter_mut() {
                *x = r.get_u32()?;
            }
            Some(Program {
                cfg: v[0],
                addr: v[1],
                xcnt_cfg: v[2],
                ycnt_cfg: v[3],
                xcnt: v[4],
                xcnt_full: v[5],
                ycnt: v[6],
                xmod: v[7] as i32,
                ymod: v[8] as i32,
                start: v[9],
                desc: v[10],
            })
        } else {
            None
        };
        let n = r.get_u32()? as usize;
        self.carry = vec![0; n];
        r.read_exact(&mut self.carry)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::{
        Dma, ADDRSTART, CFG, DSCPTR_CUR, DSCPTR_NXT, STAT, STAT_IRQDONE, STAT_RUN, XCNT, XMOD, YMOD,
    };
    use crate::sec::Sec;
    use crate::testutil::*;
    use bus::{Device, MmrRead, MmrWrite, Range};
    use cpu_api::{Bus, Width};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A stand-in peripheral owning one paced channel; MMR writes to it pull or push.
    struct Peri {
        ch: PacedChannel,
        out: Rc<RefCell<Vec<u8>>>,
    }
    const PULL: u32 = 0x2005_9000;
    const PUSH: u32 = 0x2005_9004;
    impl Device for Peri {
        fn name(&self) -> &str {
            "peri"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(PULL, 8)]
        }
        fn read(&mut self, _c: &mut DeviceCtx<'_>, _a: u32, _w: Width) -> MmrRead {
            MmrRead::Value(u64::from(self.ch.running()))
        }
        fn write(&mut self, ctx: &mut DeviceCtx<'_>, a: u32, w: Width, v: u64) -> MmrWrite {
            if w == Width::B1 {
                self.ch.single = v != 0;
            } else if a == PULL {
                let mut buf = Vec::new();
                self.ch.read(ctx, v as usize, &mut buf);
                self.out.borrow_mut().extend(buf);
            } else {
                let data: Vec<u8> = (0..v as u8).collect();
                self.ch.write(ctx, &data);
            }
            MmrWrite::Handled
        }
        fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _f: DeviceId, t: u64) {
            self.ch.notify(ctx, t);
        }
        fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
            self.ch.snapshot(w)
        }
        fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
            self.ch.restore(r)
        }
    }

    fn setup(ch: u8) -> (bus::SystemBus, Log, Rc<RefCell<Vec<u8>>>) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut d = Dma::with_default_clock(sec);
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_sid(ch, 0x1f);
        d.set_paced(ch, DeviceId(2));
        let dma = add(&mut b, d);
        let out = Rc::new(RefCell::new(Vec::new()));
        add(
            &mut b,
            Peri {
                ch: PacedChannel::new(ch, dma),
                out: out.clone(),
            },
        );
        (b, log, out)
    }

    /// The SPORT transmit shape: a self-linked 2-word list descriptor, 2-D with XCNT 2, XMOD
    /// 0x100, YCNT 3, YMOD 4 - 0x100, INT on Y: rows read channel-interleaved, one irq per
    /// unit, the list continuing.
    #[test]
    fn two_d_list_rows_and_interrupt_per_unit() {
        let (mut b, log, out) = setup(1);
        let desc = 0x11b0_07d0u32;
        b.write(desc, Width::B4, u64::from(desc)).unwrap();
        b.write(desc + 4, Width::B4, 0x1190_0000).unwrap();
        for i in 0..6u32 {
            let (c, r) = (i % 2, i / 2);
            b.write(
                0x1190_0000 + c * 0x100 + r * 4,
                Width::B4,
                u64::from(0x10 * c + r),
            )
            .unwrap();
        }
        w32(&mut b, dma::reg(1, DSCPTR_NXT), desc);
        w32(&mut b, dma::reg(1, XCNT), 2);
        w32(&mut b, dma::reg(1, XMOD), 0x100);
        w32(&mut b, dma::reg(1, YCNT), 3);
        w32(&mut b, dma::reg(1, YMOD), 4u32.wrapping_sub(0x100));
        w32(&mut b, dma::reg(1, CFG), 0x0421_4224);
        w32(&mut b, dma::reg(1, CFG), 0x0421_4225);
        assert_eq!(
            model_lines(&log),
            ["dma1 start 4214225", "dma1 r11900000+18"]
        );
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN);
        assert_eq!(r32(&mut b, dma::reg(1, dma::ADDR_CUR)), 0x1190_0000);
        w32(&mut b, PULL, 2);
        assert_eq!(out.borrow().len(), 8);
        assert_eq!(r32(&mut b, dma::reg(1, dma::ADDR_CUR)), 0x1190_0004);
        assert_eq!(r32(&mut b, dma::reg(1, YCNT_CUR)), 2);
        w32(&mut b, PULL, 4);
        let words: Vec<u32> = out
            .borrow()
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words, [0, 0x10, 1, 0x11, 2, 0x12]);
        assert_eq!(
            model_lines(&log),
            ["dma1 r11900000+18", "dma1 done", "sec raise 1f (masked)"]
        );
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN | STAT_IRQDONE);
        w32(&mut b, dma::reg(1, STAT), 1);
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), STAT_RUN);
        // the list continues: the next unit starts at the same buffer
        assert_eq!(r32(&mut b, dma::reg(1, dma::ADDR_CUR)), 0x1190_0000);
        w32(&mut b, dma::reg(1, CFG), 0);
        assert_eq!(r32(&mut b, dma::reg(1, STAT)), 0);
        assert_eq!(r32(&mut b, PULL), 0, "stopped");
        let _ = model_lines(&log);
    }

    /// HRM chapter 19 (p. 19-14: `MSIZE / PSIZE` peripheral transfers make one memory
    /// transfer): the channel's FIFO packs peripheral words into `MSIZE` elements across
    /// pushes. `// observed:` the master bridge's 64 KiB read (`spi_bridge_reply_buf_master_rx`)
    /// is a 4-byte 8-byte header descriptor followed by a 32-byte-`MSIZE` one, fed 1024 SPI
    /// words at a time, so the header leaves each burst's tail mid-element.
    #[test]
    fn receive_packs_partial_elements_across_pushes() {
        let (mut b, log, _out) = setup(5);
        let arr = 0x11b0_00e0u32;
        let words = [
            0x1180_0100u32,
            0x0003_5223, // array, NDSIZE 3, msize 4, WNR
            2,
            4,
            0x1180_0200,
            0x0013_0523, // stop, INT 1, NDSIZE 3, msize 32, WNR
            2,
            32,
        ];
        for (i, w) in words.iter().enumerate() {
            b.write(arr + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, dma::reg(5, DSCPTR_CUR), arr);
        w32(&mut b, dma::reg(5, CFG), 0x3_5023);
        let _ = model_lines(&log);
        w32(&mut b, PUSH, 12);
        w32(&mut b, PUSH, 32);
        w32(&mut b, PUSH, 28);
        assert_eq!(
            model_lines(&log),
            ["dma5 w11800200+40", "dma5 done", "sec raise 1f (masked)"]
        );
        assert_eq!(r32(&mut b, dma::reg(5, STAT)), STAT_IRQDONE, "RUN cleared");
        let mut want: Vec<u8> = vec![8, 9, 10, 11];
        want.extend(0..32u8);
        want.extend(0..28u8);
        assert_eq!(b.memory(0x1180_0200, 64).unwrap(), &want[..]);
    }

    /// The SPI bridge shape: a descriptor array of two 4-word descriptors (NDSIZE 3), the
    /// last with FLOW stop and INT 1; a receive channel; stray bytes past the end dropped.
    #[test]
    fn array_receive_stops_at_the_end() {
        let (mut b, log, _out) = setup(9);
        let arr = 0x11b0_00e0u32;
        let words = [
            0x1180_0100u32,
            0x0003_5223, // array, NDSIZE 3, msize 4, WNR
            3,
            4,
            0x1180_0200,
            0x0010_0223, // stop, INT 1, msize 4, WNR
            2,
            4,
        ];
        for (i, w) in words.iter().enumerate() {
            b.write(arr + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, dma::reg(9, DSCPTR_CUR), arr);
        w32(&mut b, dma::reg(9, CFG), 0x3_5023);
        assert_eq!(model_lines(&log), ["dma9 start 35023", "dma9 w11800100+c"]);
        w32(&mut b, PUSH, 8);
        assert_eq!(r32(&mut b, dma::reg(9, dma::XCNT_CUR)), 1);
        w32(&mut b, PUSH, 16);
        assert_eq!(
            model_lines(&log),
            ["dma9 w11800200+8", "dma9 done", "sec raise 1f (masked)"]
        );
        assert_eq!(r32(&mut b, dma::reg(9, STAT)), STAT_IRQDONE, "RUN cleared");
        assert_eq!(
            b.memory(0x1180_0100, 12).unwrap(),
            &[0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3]
        );
        assert_eq!(
            b.memory(0x1180_0200, 8).unwrap(),
            &[4, 5, 6, 7, 8, 9, 10, 11]
        );
        assert_eq!(r32(&mut b, PULL), 0);
        // register mode, autobuffer: wraps and never finishes
        w32(&mut b, dma::reg(9, ADDRSTART), 0x1180_0300);
        w32(&mut b, dma::reg(9, XCNT), 2);
        w32(&mut b, dma::reg(9, XMOD), 4);
        w32(&mut b, dma::reg(9, CFG), 0x1223);
        w32(&mut b, PUSH, 12);
        assert_eq!(
            b.memory(0x1180_0300, 8).unwrap(),
            &[8, 9, 10, 11, 4, 5, 6, 7]
        );
        assert_eq!(r32(&mut b, dma::reg(9, STAT)), STAT_RUN | STAT_IRQDONE);
        let _ = model_lines(&log);
    }

    /// Rows at once against one element at a time: random programs (every FLOW, 1-D and 2-D,
    /// element sizes, packed, strided and backward steps, addresses that run out of their
    /// region, descriptors the channel itself overwrites), calls of every length, so that they
    /// stop at every point of a row, stops and new starts in the middle, and a snapshot taken there
    /// into the other build. Bytes, memory, registers, interrupts and log lines are the same.
    #[test]
    fn rows_equal_elements() {
        let mut s = 0x3c6e_f372_fe94_f82bu64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        const DATA: u32 = 0x1190_0000;
        const DESC: u32 = 0x11b0_0000;
        let (mut mid_row, mut ends) = (0, 0);
        for round in 0..1500 {
            let mk = |single: bool| {
                let (b, log, out) = setup(1);
                (b, log, out, single)
            };
            let mut pair = [mk(false), mk(true)];
            for (b, _, _, single) in &mut pair {
                b.write(PULL, Width::B1, u64::from(*single)).unwrap();
            }
            let wnr = rnd() & 1 != 0;
            let msize = (rnd() % 6) as u32;
            let elem = 1u32 << msize;
            let mut step = || match rnd() % 6 {
                0..=2 => elem,
                3 => elem.wrapping_neg(),
                4 => 0x100,
                _ => rnd() as u32 % 80,
            };
            let (xmod, ymod) = (step(), step());
            let flow = [0u32, 1, 4, 5][(rnd() % 4) as usize];
            // the descriptors' words, and the data around them or by a region's end
            let nd = 1 + rnd() as u32 % if flow == 4 { 7 } else { 6 };
            let cfg = 1
                | u32::from(wnr) << 1
                | msize << 8
                | flow << 12
                | (nd - 1) << 16
                | (rnd() as u32 % 3) << 20
                | (rnd() as u32 & 1) << 26;
            let xcnt = 1 + rnd() as u32 % 12;
            let ycnt = rnd() as u32 % 4;
            let start = match rnd() % 4 {
                0 => DESC + rnd() as u32 % 0x100,
                1 => DATA + 0x8000 - rnd() as u32 % 0x100,
                2 => 0x8000_0000 + rnd() as u32 % 0x100,
                _ => DATA + 0x1000 + rnd() as u32 % 0x100,
            };
            let mut words = Vec::new();
            for k in 0..8u32 {
                let at = DESC + 4 * nd * k;
                let all = [start ^ (k & 1) << 6, cfg, xcnt, xmod, ycnt, ymod];
                let next = DESC + 4 * nd * (rnd() as u32 % 4);
                let d = (flow == 4).then_some(next).into_iter().chain(all);
                for (j, w) in d.take(nd as usize).enumerate() {
                    words.push((at + 4 * j as u32, w));
                }
            }
            let begin = |b: &mut bus::SystemBus| {
                for (off, v) in [
                    (ADDRSTART, start),
                    (XCNT, xcnt),
                    (XMOD, xmod),
                    (YCNT, ycnt),
                    (YMOD, ymod),
                    (DSCPTR_NXT, DESC),
                    (DSCPTR_CUR, DESC),
                    (CFG, cfg),
                ] {
                    w32(b, dma::reg(1, off), v);
                }
            };
            for (b, ..) in &mut pair {
                let fill: Vec<u8> = (0..0x400u32).map(|i| (i * 89 + round) as u8).collect();
                for a in [DATA + 0x1000, DATA + 0x7c00, 0x8000_0000, DESC] {
                    b.load(a, &fill).unwrap();
                }
                for &(a, w) in &words {
                    b.write(a, Width::B4, u64::from(w)).unwrap();
                }
                begin(b);
            }
            for _ in 0..12 {
                let n = 1 + rnd() as u32 % if rnd() & 1 == 0 { 9 } else { 60 };
                let act = rnd() % 16;
                for (b, ..) in &mut pair {
                    match act {
                        0 => w32(b, dma::reg(1, CFG), 0),
                        1 => begin(b),
                        _ => w32(b, if wnr { PUSH } else { PULL }, n),
                    }
                }
                if act == 2 {
                    // a snapshot of each goes on in the other
                    let [x, y] = &mut pair;
                    let state = |b: &bus::SystemBus| {
                        let mut v = Vec::new();
                        b.snapshot(&mut v).unwrap();
                        v
                    };
                    let (p, q) = (state(&x.0), state(&y.0));
                    assert!(p == q, "round {round}: snapshots");
                    x.0.restore(&mut q.as_slice()).unwrap();
                    y.0.restore(&mut p.as_slice()).unwrap();
                }
                let [x, y] = &mut pair;
                let lines = all_lines(&x.1);
                assert_eq!(
                    lines
                        .iter()
                        .filter(|l| !l.contains("/1="))
                        .collect::<Vec<_>>(),
                    all_lines(&y.1)
                        .iter()
                        .filter(|l| !l.contains("/1="))
                        .collect::<Vec<_>>(),
                    "round {round} cfg {cfg:08x}"
                );
                ends += lines.iter().filter(|l| l.contains("done")).count();
                assert_eq!(*x.2.borrow(), *y.2.borrow(), "round {round} cfg {cfg:08x}");
                assert_eq!(x.0.take_ddr_dma_bytes(), y.0.take_ddr_dma_bytes());
                for off in (0..0x40).step_by(4) {
                    let v = r32(&mut x.0, dma::reg(1, off));
                    assert_eq!(v, r32(&mut y.0, dma::reg(1, off)), "round {round} +{off:x}");
                    mid_row += u32::from(off == dma::XCNT_CUR && v != 0 && v != xcnt);
                }
                for a in [DATA + 0x1000, DATA + 0x7c00, 0x8000_0000, DESC] {
                    let (p, q) = (x.0.memory(a, 0x400), y.0.memory(a, 0x400));
                    assert!(p == q, "round {round} cfg {cfg:08x}: memory at {a:08x}");
                }
            }
        }
        assert!(mid_row > 1000 && ends > 1000, "{mid_row} {ends}");
    }
}
