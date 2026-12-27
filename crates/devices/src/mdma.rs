//! The memory-DMA streams DMA18–21 with the CRC engines between them: DMA18 → CRC0 → DMA19 and
//! DMA20 → CRC1 → DMA21, the display's pixel path (frame copy with the byte swap, the white
//! fill, the framebuffer clear).
//!
//! **Addresses.** The four channels are at `0x200a0000 + 0x1000 (n − 18)`: HRM Appendix A, Tables
//! A-18, A-19, A-21 and A-22 (pp. 2144–2147: `DMA18_DSCPTR_NXT` `0x200a0000` … `DMA21_STAT`
//! `0x200a3030`), as observed too (the OS's `REG_DMA21_STAT` reads; the bootloader run's log writes
//! `200a3004`–`200a3014` for its display fill), **not** at `0x2007c000 + 0x1000 n` where the
//! bootloader subset's `dma` model places channels 18–21. This module claims the real block; the
//! subset's model keeps its contiguous claim (nothing the bootloader subset replays touches it).
//!
//! HRM: reviewed against ch. 19 "Direct Memory Access (DMA)". Pairing (HRM p. 77 and the
//! trigger list p. 314): DMA18/19 are MDMA1 source/destination around CRC0, DMA20/21 MDMA2
//! around CRC1. Per channel (Tables A-18…A-22): `ADDRSTART` `0x04`, `CFG` `0x08`, `XCNT`
//! `0x0c`, `XMOD` `0x10`, `YCNT` `0x14`, `YMOD` `0x18`, `STAT` `0x30`. `CFG` (Table 19-26): EN
//! 0, WNR 1, SYNC 2, PSIZE 6:4, MSIZE 10:8 (1–32 bytes), INT 21:20 (0 never, 1 X count, 2 Y
//! count, 3 peripheral), TWOD 26; the firmware's `0x0010_0027` and `0x0400_0425` decode to what
//! the model does with them. `YMOD` (p. 824) is the step from a row's last element to the next
//! row's first. SEC sources 56–59 (Table 8-2, p. 267; 56 and 58 shared with CRC0/1). CRC0/1's
//! registers are claimed here too and served by [`CrcEngine`].
//!
//! Behaviour (register mode only; descriptor modes are not used on these channels by either
//! image):
//!
//! - **2-D addressing**: `XCNT` elements of `MSIZE` bytes per row; after each element the
//!   address moves by `XMOD`, after the last element of a row by `YMOD` instead; `YCNT` rows
//!   (1-D when TWOD is clear; `YCNT` 0 counts as 1). `// observed:` the frame source (DMA20:
//!   `XCNT 0x1c`, `XMOD 0x10`, 16-byte elements, `YCNT 0x1e0`, `YMOD 0x50`) covers 224 of each
//!   512-byte framebuffer row: 27 × 16 + 0x50 = 512.
//! - A **source** channel (DMA18/20, memory read) reads its whole block from RAM when started
//!   and pushes it through its CRC engine (passed straight on when the engine is disabled); its
//!   completion follows `done_cycles` later. An enabled copy whose count has run out holds the
//!   rest of the block, and the source stays in RUN until a `CTL` or `DCNT` write takes the
//!   engine out of that state: then the block goes on and the source completes (`crate::crc`,
//!   "The stall at the end of a copy"). Stopping the source drops what is held.
//! - A **destination** channel (DMA19/21, memory write) takes bytes from its stream as they
//!   come: what the source pushed (after the CRC's copy), or, in the CRC's fill mode, the fill
//!   words generated on demand. It may start before its source (`// observed:` the frame start
//!   at `0x8c0c9d3c` enables DMA21 first, then CRC1, then DMA20). Bytes to SMC0 bank 0 go to the
//!   panel ([`crate::display`]); bytes to RAM are written to RAM. It completes `done_cycles`
//!   after its last byte: `STAT` loses RUN and, if `CFG.INT` asked, gains IRQDONE and its SEC
//!   source is raised (`// observed:` DMA21 raises SID 0x3b, the OS's TE set-up at `0x8c0c97f4`
//!   installs the frame ISR there; the ISR acknowledges with `DMA21_STAT = 1` and
//!   `SEC0_SSTAT59 = 0x200`).
//! - `STAT` (Table 19-30, pp. 816–818): bits 0–2 IRQDONE/IRQERR/PIRQ write-one-to-clear; RUN (10:8)
//!   2 "Data Transfer" (`0x200`) from EN until done, then 0. IRQDONE is set at completion only when
//!   `CFG.INT` asked for the interrupt (the table: "has issued an interrupt"); a fill with `INT` 0
//!   ends with no IRQDONE (`// observed:` the firmware polls RUN only, `& 0x700 == 0`). `MBWID`
//!   (15:14) 1 and `PBWID` (13:12) 2 always read set (`0x6000`, the diagram's reset; 32-bit buses,
//!   Table 19-5 pp. 754–755, p. 767). IRQERR never (`// observed:` the ISR at `0x8c0c9520` spins
//!   while bit 1 is set). `CFG` without EN stops a channel and drops its pending bytes.
//! - Not modelled: descriptor modes, row interrupts (`INT` 1 with TWOD), RUN 1/3/4, the
//!   configuration and alignment errors (`ERRC`), and `STAT`'s FIFO-fill field (reads 0).
//! - Lines: `dma<n> r<addr>+<bytes>` / `dma<n> w<addr>+<bytes>` when a channel starts and
//!   `dma<n> done`, in the subset's wording.
//!
//! **MDMA0.** DMA16/17 are the memory-DMA stream 0 (HRM p. 77, Figure 2-3: "DMA16 (MDMA0, SRC)",
//! "DMA17 (MDMA0, DST)"; Table 19-5, p. 754; SEC sources 54/55 `SYS_MDMA0_SRC`/`_DST`, Table 8-2,
//! p. 267, and the channel list p. 756; trigger IDs 28/29, p. 314). Their registers stay at the
//! generic model's addresses, `0x2008c000` and `0x2008d000` (Tables A-16 and A-17, pp. 2142–2143,
//! the same layout as above), and `crate::dma` keeps serving them; this module only moves the
//! pair's bytes, nothing between (p. 767: "The CRC block can be enabled on MDMA1 and MDMA2 streams
//! only"). "A memory-to-memory transfer always requires enabled source and destination channels"
//! (p. 766, with Figure 19-3): `crate::dma` holds a register-mode destination (WNR, FLOW stop)
//! until its source runs (`// observed:` waffle-boot's `_send_frame` enables DMA17 270 µs before
//! DMA16, the D-cache flush between) and then posts [`mdma0_token`]. The roles follow each
//! channel's WNR, not its number (Table 19-5: "MDMA0 Source/Destination", "Destination/Source").
//! [`Mdma::stream0`] walks both sides from their own `ADDRSTART`/`CFG`/`XCNT`/`XMOD`/`YCNT`/`YMOD`
//! (the 2-D addressing above), the destination taking the source's bytes in order; bytes to SMC0
//! bank 0 go to the panel raw (the byte swap of the frame path is CRC1's, not the panel's), every
//! other destination byte to RAM. Completion and `STAT` stay `crate::dma`'s. Line: `mdma0 dma<s>
//! r<addr> dma<d> w<addr>+<bytes>`.

use crate::crc::{self, CrcEngine};
use crate::display::{DisplayView, PinMux, BANK0, BANK0_SIZE};
use crate::sec::Request;
use crate::util::{cycles_ns, DEFAULT_CCLK_HZ};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::collections::VecDeque;
use std::io::{Read, Write};

/// DMA18's base; channel `n` is at `MDMA_BASE + 0x1000 (n − 18)`.
pub const MDMA_BASE: u32 = 0x200a_0000;
/// The first channel.
pub const FIRST: u8 = 18;
/// `ADDRSTART`.
pub const ADDRSTART: u32 = 0x04;
/// `CFG`.
pub const CFG: u32 = 0x08;
/// `XCNT`.
pub const XCNT: u32 = 0x0c;
/// `XMOD`.
pub const XMOD: u32 = 0x10;
/// `YCNT`.
pub const YCNT: u32 = 0x14;
/// `YMOD`.
pub const YMOD: u32 = 0x18;
/// `ADDR_CUR`.
pub const ADDR_CUR: u32 = 0x2c;
/// `STAT`.
pub const STAT: u32 = 0x30;
/// `XCNT_CUR`.
pub const XCNT_CUR: u32 = 0x34;
/// `YCNT_CUR`.
pub const YCNT_CUR: u32 = 0x38;
/// `STAT.RUN` = 2, "Data Transfer" (bits 10:8, HRM Table 19-30, p. 817).
pub const STAT_RUN: u32 = 2 << 8;
/// `STAT.IRQDONE`.
pub const STAT_IRQDONE: u32 = 1;
/// `STAT.MBWID` 1 and `STAT.PBWID` 2, read-only: MDMA1/2's 32-bit memory and peripheral buses
/// (HRM Table 19-5, pp. 754–755; Table 19-30 and Figure 19-15's reset, p. 816).
pub const STAT_BUSWIDTH: u32 = (1 << 14) | (2 << 12);
/// `CFG.TWOD`.
pub const CFG_TWOD: u32 = 1 << 26;
/// DMA18's SEC source, 56 `SYS_MDMA1_SRC` (HRM Table 8-2, p. 267, shared with CRC0).
pub const DMA18_SID: u32 = 0x38;
/// DMA19's SEC source, 57 `SYS_MDMA1_DST` (HRM Table 8-2, p. 267).
pub const DMA19_SID: u32 = 0x39;
/// DMA20's SEC source, 58 `SYS_MDMA2_SRC` (HRM Table 8-2, p. 267, shared with CRC1).
pub const DMA20_SID: u32 = 0x3a;
/// DMA21's SEC source, 59 `SYS_MDMA2_DST` (HRM Table 8-2, p. 267; `// observed:` the frame
/// ISR is installed at SID 0x3b).
pub const DMA21_SID: u32 = 0x3b;

/// DMA16's SEC source, 54 `SYS_MDMA0_SRC` (HRM Table 8-2, p. 267).
pub const DMA16_SID: u32 = 0x36;
/// DMA17's SEC source, 55 `SYS_MDMA0_DST` (HRM Table 8-2, p. 267).
pub const DMA17_SID: u32 = 0x37;

/// The address of `reg` on channel `ch` (18–21).
pub const fn reg(ch: u8, reg: u32) -> u32 {
    MDMA_BASE + 0x1000 * (ch - FIRST) as u32 + reg
}

/// The notification `crate::dma` posts when MDMA0's channels pair: `src` (memory read) streams
/// into `dst` (memory write), both channels' registers in the backing store.
pub const fn mdma0_token(src: u8, dst: u8) -> u64 {
    (6 << 60) | ((src as u64) << 8) | dst as u64
}

/// With [`mdma0_token`]: the stream is paced (`crate::dma::DmaPacing`), so its DDR bytes are not
/// counted as a burst.
pub const MDMA0_PACED: u64 = 1 << 16;

/// [`mdma0_token`] for a stream stopped after its first `bytes` destination bytes (MDMA0 under
/// the unit's rules, `crate::dma`): only those move, each side walked with the `MSIZE` and
/// `TWOD` of its `CFG` as the stream ran (`src_cfg`, `dst_cfg`; the stopping write has
/// replaced one of them by the time the notification arrives).
pub const fn mdma0_token_limited(src: u8, dst: u8, bytes: u32, src_cfg: u32, dst_cfg: u32) -> u64 {
    mdma0_token(src, dst)
        | MDMA0_LIMITED
        | ((shape(dst_cfg) as u64) << 18)
        | ((bytes as u64) << 24)
        | ((shape(src_cfg) as u64) << 56)
}

/// `CFG`'s `MSIZE` (bits 2:0) and `TWOD` (bit 3), as [`mdma0_token_limited`] carries them.
const fn shape(cfg: u32) -> u32 {
    ((cfg >> 8) & 7) | if cfg & CFG_TWOD != 0 { 8 } else { 0 }
}

/// A `CFG` with [`shape`]'s fields.
const fn unshape(s: u32) -> u32 {
    ((s & 7) << 8) | if s & 8 != 0 { CFG_TWOD } else { 0 }
}

/// With [`mdma0_token_limited`]: bits 24 to 55 hold the destination bytes that move.
const MDMA0_LIMITED: u64 = 1 << 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Walk {
    addr: u32,
    elem: u32,
    xcnt: u32,
    xmod: u32,
    ycnt: u32,
    ymod: u32,
    x: u32,
    y: u32,
    off: u32,
}

impl Walk {
    fn new(addr: u32, cfg: u32, xcnt: u32, xmod: u32, ycnt: u32, ymod: u32) -> Walk {
        let ycnt = if cfg & CFG_TWOD != 0 { ycnt.max(1) } else { 1 };
        Walk {
            addr,
            elem: 1 << ((cfg >> 8) & 7),
            xcnt: xcnt.max(1),
            xmod,
            ycnt,
            ymod,
            x: 0,
            y: 0,
            off: 0,
        }
    }

    fn total(&self) -> u64 {
        u64::from(self.elem) * u64::from(self.xcnt) * u64::from(self.ycnt)
    }

    fn done(&self) -> bool {
        self.y >= self.ycnt
    }

    /// The address of the next byte, and advance (the definition `advance` is tested
    /// against).
    #[cfg(test)]
    fn next(&mut self) -> u32 {
        let a = self.here();
        self.off += 1;
        if self.off == self.elem {
            self.end_elem();
        }
        a
    }

    /// The address of the next byte.
    fn here(&self) -> u32 {
        self.addr.wrapping_add(self.off)
    }

    fn end_elem(&mut self) {
        self.off = 0;
        self.x += 1;
        if self.x == self.xcnt {
            self.x = 0;
            self.y += 1;
            self.addr = self.addr.wrapping_add(self.ymod);
        } else {
            self.addr = self.addr.wrapping_add(self.xmod);
        }
    }

    /// With `XMOD` 0 (each element of a row at the same addresses: a port), the rest of the
    /// row when all of the element's addresses fall in `[lo, lo + size)`; else 0.
    fn port_run(&self, lo: u32, size: u32) -> u32 {
        if self.done() || self.xmod != 0 {
            return 0;
        }
        let first = self.addr.wrapping_sub(lo);
        if first >= size || size - first < self.elem {
            return 0;
        }
        let after = self.xcnt.saturating_sub(self.x + 1);
        (self.elem - self.off).saturating_add(after.saturating_mul(self.elem))
    }

    /// Bytes still to walk.
    fn remaining(&self) -> u64 {
        if self.done() {
            return 0;
        }
        let elems = u64::from(self.ycnt - self.y) * u64::from(self.xcnt) - u64::from(self.x);
        elems * u64::from(self.elem) - u64::from(self.off)
    }

    /// How many of the next bytes are consecutive in memory: the rest of the element, and
    /// with packed elements (`XMOD` the element size) the rest of the row.
    fn span(&self) -> u32 {
        if self.done() {
            return 0;
        }
        let rest = self.elem - self.off;
        if self.xmod == self.elem {
            let after = self.xcnt.saturating_sub(self.x + 1);
            rest.saturating_add(after.saturating_mul(self.elem))
        } else {
            rest
        }
    }

    /// Advance `n` bytes: the same as `n` calls of [`Walk::next`], a row's whole elements
    /// at once.
    fn advance(&mut self, mut n: u32) {
        while n > 0 {
            if self.off == 0 && n >= self.elem && self.x + 1 < self.xcnt {
                let k = (n / self.elem).min(self.xcnt - self.x - 1);
                self.x += k;
                self.addr = self.addr.wrapping_add(k.wrapping_mul(self.xmod));
                n -= k * self.elem;
                continue;
            }
            let t = n.min(self.elem - self.off);
            self.off += t;
            n -= t;
            if self.off == self.elem {
                self.end_elem();
            }
        }
    }

    fn put(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in [
            self.addr, self.elem, self.xcnt, self.xmod, self.ycnt, self.ymod, self.x, self.y,
            self.off,
        ] {
            w.put_u32(v)?;
        }
        Ok(())
    }

    fn get(r: &mut dyn Read) -> std::io::Result<Walk> {
        let mut v = [0u32; 9];
        for x in v.iter_mut() {
            *x = r.get_u32()?;
        }
        Ok(Walk {
            addr: v[0],
            elem: v[1],
            xcnt: v[2],
            xmod: v[3],
            ycnt: v[4],
            ymod: v[5],
            x: v[6],
            y: v[7],
            off: v[8],
        })
    }
}

/// A paced channel's transfer (`DmaPacing`): from `start` (ns), `rate` sixteenths of a core
/// cycle a byte, through `xcnt` elements of `elem` bytes a row, `ycnt` rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pace {
    start: u64,
    rate: u64,
    elem: u32,
    xcnt: u32,
    ycnt: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Dest {
    walk: Walk,
    irq: bool,
}

/// DMA18–21 and CRC0/1.
pub struct Mdma {
    sec: DeviceId,
    sid: [Option<u32>; 4],
    done_cycles: u64,
    cclk_hz: u64,
    panel: Option<DisplayView>,
    stat: [u32; 4],
    gen: [u64; 4],
    crc: [CrcEngine; 2],
    fifo: [VecDeque<u8>; 2],
    dest: [Option<Dest>; 2],
    /// `pump`'s buffers, kept for their capacity (not state; empty between calls).
    run: Vec<u8>,
    smc: Vec<u8>,
    fill: Vec<u8>,
    /// The streams' rates, when paced (`crate::dma::DmaPacing`); `None` completes a channel
    /// `done_cycles` after its last byte whatever its length.
    pacing: Option<crate::dma::DmaPacing>,
    /// Per channel, the transfer in progress at a paced rate.
    pace: [Option<Pace>; 4],
}

impl Mdma {
    /// The streams raising their sources on `sec`, DMA18–21 on SIDs 56–59 (HRM Table 8-2).
    pub fn new(sec: DeviceId) -> Mdma {
        Mdma {
            sec,
            sid: [
                Some(DMA18_SID),
                Some(DMA19_SID),
                Some(DMA20_SID),
                Some(DMA21_SID),
            ],
            done_cycles: crate::dma::DEFAULT_DONE_CYCLES,
            cclk_hz: DEFAULT_CCLK_HZ,
            panel: None,
            stat: [0; 4],
            gen: [0; 4],
            crc: [CrcEngine::new(), CrcEngine::new()],
            fifo: [VecDeque::new(), VecDeque::new()],
            dest: [None, None],
            run: Vec::new(),
            smc: Vec::new(),
            fill: Vec::new(),
            pacing: None,
            pace: [None; 4],
        }
    }

    /// Pace the streams ([`crate::dma::DmaPacing`]): a channel completes after its bytes at
    /// its stream's rate (into SMC0 bank 0 the panel's), and `XCNT_CUR`/`YCNT_CUR` count down
    /// meanwhile; the bytes still move at the start, as unpaced.
    pub fn set_pacing(&mut self, pacing: Option<crate::dma::DmaPacing>) {
        self.pacing = pacing;
    }

    /// The panel behind SMC0 bank 0.
    pub fn set_panel(&mut self, panel: DisplayView) {
        self.panel = Some(panel);
    }

    /// Channel `ch`'s SEC source.
    pub fn set_sid(&mut self, ch: u8, sid: Option<u32>) {
        self.sid[usize::from(ch - FIRST) & 3] = sid;
    }

    /// The completion delay, core cycles at `cclk_hz`.
    pub fn set_done_cycles(&mut self, cycles: u64, cclk_hz: u64) {
        self.done_cycles = cycles;
        self.cclk_hz = cclk_hz;
    }

    fn schedule_done(&mut self, ctx: &mut DeviceCtx<'_>, i: usize, irq: bool) {
        self.gen[i] += 1;
        let token = (self.gen[i] << 8) | ((u64::from(irq)) << 4) | i as u64;
        let mut cycles = self.done_cycles;
        self.pace[i] = None;
        if let Some(p) = self.pacing {
            // The channel's bytes at the stream's rate: the panel's when the stream's
            // destination writes SMC0 bank 0.
            let ch = FIRST + i as u8;
            let walk = Mdma::walk_of(ctx, reg(ch, 0), ctx.backing_u32(reg(ch, CFG)));
            let dest = if i % 2 == 1 {
                Some(walk.addr)
            } else {
                self.dest[i / 2].as_ref().map(|d| d.walk.addr)
            };
            let smc = dest.is_some_and(|a| a.wrapping_sub(BANK0) < BANK0_SIZE);
            let rate = if smc { p.smc } else { p.mdma };
            cycles = cycles.max(crate::dma::DmaPacing::cycles(walk.total(), rate));
            if crate::dma::is_ddr(walk.addr) {
                ctx.ddr_stream(walk.total(), ctx.now_ns() + cycles_ns(cycles, self.cclk_hz));
            }
            self.pace[i] = Some(Pace {
                start: ctx.now_ns(),
                rate,
                elem: walk.elem,
                xcnt: walk.xcnt,
                ycnt: walk.ycnt,
            });
        }
        ctx.schedule(cycles_ns(cycles, self.cclk_hz), token);
    }

    /// A paced channel's `XCNT_CUR` and `YCNT_CUR` while it runs: the elements its rate has
    /// moved since its start counted off the row and the rows.
    fn counts(&self, ctx: &DeviceCtx<'_>, i: usize) -> Option<(u32, u32)> {
        let p = self.pace[i].filter(|_| self.stat[i] & 0x700 != 0)?;
        let ns = ctx.now_ns().saturating_sub(p.start);
        let cycles = u128::from(ns) * u128::from(self.cclk_hz) / 1_000_000_000;
        let bytes = cycles * 16 / u128::from(p.rate.max(1));
        let elems = (bytes / u128::from(p.elem.max(1))) as u64;
        let x = u64::from(p.xcnt.max(1));
        let rows = elems / x;
        if rows >= u64::from(p.ycnt.max(1)) {
            return Some((0, 0));
        }
        Some(((x - elems % x) as u32, p.ycnt.max(1) - rows as u32))
    }

    /// The walk of the channel whose registers are at `base`.
    fn walk_of(ctx: &DeviceCtx<'_>, base: u32, cfg: u32) -> Walk {
        let r = |o| ctx.backing_u32(base + o);
        Walk::new(r(ADDRSTART), cfg, r(XCNT), r(XMOD), r(YCNT), r(YMOD))
    }

    /// A source walk's bytes from RAM, at most 128 MiB (to the first element boundary at or
    /// past it; the OP-1 Field's loader clears 20 MiB in one transfer); unreadable elements read
    /// as zeros.
    fn read_walk(ctx: &DeviceCtx<'_>, walk: &mut Walk) -> Vec<u8> {
        const LIMIT: usize = 1 << 27;
        let mut data = Vec::with_capacity(walk.total().min(LIMIT as u64) as usize);
        while !walk.done() && data.len() < LIMIT {
            // A consecutive run of whole elements, read at once; the loop stops at the
            // first element boundary at or past `LIMIT` bytes.
            let elem = walk.elem as usize;
            let need = (LIMIT - data.len()).div_ceil(elem) * elem;
            let n = (walk.span() as usize).min(need);
            let at = data.len();
            data.resize(at + n, 0);
            if ctx.ram_read(walk.here(), &mut data[at..]).is_err() {
                // element by element, as unreadable elements read as zeros
                for (j, e) in data[at..].chunks_mut(elem).enumerate() {
                    let a = walk.here().wrapping_add((j * elem) as u32);
                    if ctx.ram_read(a, e).is_err() {
                        e.fill(0);
                    }
                }
            }
            walk.advance(n as u32);
        }
        data
    }

    /// The next bytes of a destination walk as one chunk: consecutive in the walk, on one
    /// side of the SMC window and of the address wrap (byte for byte the same as one byte at a
    /// time); on the SMC side a port walk (the panel's data register) may run on in place.
    /// Returns the length and whether the chunk goes to the panel.
    fn dest_chunk(walk: &Walk) -> (u32, bool) {
        let a = walk.here();
        let smc_side = a.wrapping_sub(BANK0) < BANK0_SIZE;
        let mut n = walk.span();
        if smc_side {
            n = n.min((BANK0 + BANK0_SIZE).wrapping_sub(a));
        } else if a < BANK0 {
            n = n.min(BANK0 - a);
        }
        if a != 0 {
            n = n.min(a.wrapping_neg());
        }
        if smc_side {
            n = n.max(walk.port_run(BANK0, BANK0_SIZE));
        }
        (n, smc_side)
    }

    /// MDMA0: `src`'s bytes into `dst` (see the module doc); with `limit` (bytes, the source's
    /// and the destination's `CFG` shapes, [`mdma0_token_limited`]) at most that many.
    fn stream0(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        src: u8,
        dst: u8,
        limit: Option<(u32, u32, u32)>,
    ) {
        ctx.set_dma_channel(u32::from(dst));
        let base = |ch| crate::dma::reg(ch, 0);
        let (scfg, dcfg) = match limit {
            Some((_, s, d)) => (s, d),
            None => (
                ctx.backing_u32(base(src) + CFG),
                ctx.backing_u32(base(dst) + CFG),
            ),
        };
        let mut sw = Mdma::walk_of(ctx, base(src), scfg);
        let mut dw = Mdma::walk_of(ctx, base(dst), dcfg);
        ctx.log_fmt(format_args!(
            "mdma0 dma{src} r{:08x} dma{dst} w{:08x}+{:x}",
            sw.addr,
            dw.addr,
            sw.total().min(dw.total())
        ));
        let mut data = Mdma::read_walk(ctx, &mut sw);
        if let Some((n, _, _)) = limit {
            data.truncate(n as usize);
        }
        let mut at = 0usize;
        while !dw.done() && at < data.len() {
            let (n, smc_side) = Mdma::dest_chunk(&dw);
            let n = (n as usize).min(data.len() - at);
            let chunk = &data[at..at + n];
            if smc_side {
                if let Some(p) = &self.panel {
                    let mux = PinMux::read(ctx);
                    p.with_mut(|p| p.smc_write(chunk, mux));
                }
            } else {
                let _ = ctx.ram_write(dw.here(), chunk);
            }
            dw.advance(n as u32);
            at += n;
        }
    }

    fn start(&mut self, ctx: &mut DeviceCtx<'_>, i: usize, cfg: u32) {
        let ch = FIRST + i as u8;
        let k = i / 2;
        ctx.set_dma_channel(u32::from(ch));
        let mut walk = Mdma::walk_of(ctx, reg(ch, 0), cfg);
        let irq = (cfg >> 20) & 3 != 0;
        self.stat[i] = STAT_RUN;
        let total = walk.total();
        if cfg & 2 == 0 {
            ctx.log_fmt(format_args!("dma{ch} r{:08x}+{total:x}", walk.addr));
            let mark = ctx.ddr_mark();
            let mut data = Mdma::read_walk(ctx, &mut walk);
            if self.pacing.is_some() {
                ctx.ddr_uncount(mark);
            }
            Mdma::moved(ctx, ch);
            self.crc[k].input_in_place(&mut data);
            if self.fifo[k].is_empty() {
                self.fifo[k] = VecDeque::from(data);
            } else {
                self.fifo[k].extend(&data);
            }
            // While the engine holds part of the block the source stays in RUN (crc.rs).
            if !self.crc[k].holds_stream() {
                self.schedule_done(ctx, i, irq);
            }
        } else {
            ctx.log_fmt(format_args!("dma{ch} w{:08x}+{total:x}", walk.addr));
            self.dest[k] = Some(Dest { walk, irq });
        }
        self.pump(ctx, k);
    }

    /// The engine of stream `k` no longer holds its source's block: the block goes on, and the
    /// source completes if it was still in RUN for it.
    fn release(&mut self, ctx: &mut DeviceCtx<'_>, k: usize) {
        let mut data = self.crc[k].take_held();
        self.crc[k].input_in_place(&mut data);
        self.fifo[k].extend(&data);
        let i = 2 * k;
        if self.stat[i] & 0x700 != 0 && !self.crc[k].holds_stream() {
            let cfg = ctx.backing_u32(reg(FIRST + i as u8, CFG));
            self.schedule_done(ctx, i, (cfg >> 20) & 3 != 0);
        }
    }

    fn pump(&mut self, ctx: &mut DeviceCtx<'_>, k: usize) {
        let mark = ctx.ddr_mark();
        self.pump_dest(ctx, k);
        if self.pacing.is_some() {
            // The destination's stream carries them (`schedule_done`).
            ctx.ddr_uncount(mark);
        }
    }

    fn pump_dest(&mut self, ctx: &mut DeviceCtx<'_>, k: usize) {
        // the stream's destination channel
        ctx.set_dma_channel(u32::from(FIRST) + 2 * k as u32 + 1);
        let Some(mut d) = self.dest[k].take() else {
            return;
        };
        // Buffers kept from call to call; empty between calls.
        let mut run = std::mem::take(&mut self.run);
        let mut run_addr = 0u32;
        let mut smc = std::mem::take(&mut self.smc);
        while !d.walk.done() {
            if self.fifo[k].is_empty() {
                // Fill words for up to 4 KiB of what the walk still takes: as many as one
                // word per emptied FIFO would make, so the engine counts the same words.
                let want = d.walk.remaining().min(4096) as usize;
                let mut fill = std::mem::take(&mut self.fill);
                fill.clear();
                let (word, n) = self.crc[k].fill_words(want.div_ceil(4));
                fill.resize(4 * n, 0);
                for f in fill.as_chunks_mut::<4>().0 {
                    *f = word.to_le_bytes();
                }
                self.fifo[k].extend(&fill);
                self.fill = fill;
                if self.fifo[k].is_empty() {
                    break;
                }
            }
            // The next bytes as one chunk, also consecutive in the FIFO.
            let a = d.walk.here();
            let (n, smc_side) = Mdma::dest_chunk(&d.walk);
            let n = n.min(self.fifo[k].as_slices().0.len() as u32);
            let chunk = &self.fifo[k].as_slices().0[..n as usize];
            if smc_side {
                smc.extend_from_slice(chunk);
            } else {
                if !run.is_empty() && run_addr.wrapping_add(run.len() as u32) != a {
                    let _ = ctx.ram_write(run_addr, &run);
                    run.clear();
                }
                if run.is_empty() {
                    run_addr = a;
                }
                run.extend_from_slice(chunk);
            }
            self.fifo[k].drain(..n as usize);
            d.walk.advance(n);
        }
        if !run.is_empty() {
            let _ = ctx.ram_write(run_addr, &run);
        }
        if !smc.is_empty() {
            if let Some(p) = &self.panel {
                let mux = PinMux::read(ctx);
                p.with_mut(|p| p.smc_write(&smc, mux));
            }
        }
        run.clear();
        smc.clear();
        self.run = run;
        self.smc = smc;
        if d.walk.done() {
            Mdma::moved(ctx, FIRST + 2 * k as u8 + 1);
            self.schedule_done(ctx, 2 * k + 1, d.irq);
        } else {
            self.dest[k] = Some(d);
        }
    }

    /// Channel `ch`'s bytes have all moved. HRM Table 19-21: `ADDR_CUR` is the work unit's
    /// present address; a 1-D unit leaves it one element past its last. `// observed:` a unit
    /// reads DMA18's so after waffle-boot's CRC of the image (start + `XCNT` × `XMOD`), kept
    /// through the later writes of 0 to `CFG`, `ADDRSTART` and `XCNT`. Not modelled: the address
    /// while the unit runs, and after a 2-D one.
    fn moved(ctx: &mut DeviceCtx<'_>, ch: u8) {
        let cfg = ctx.backing_u32(reg(ch, CFG));
        if cfg & CFG_TWOD == 0 {
            let start = ctx.backing_u32(reg(ch, ADDRSTART));
            let x = ctx.backing_u32(reg(ch, XCNT));
            let m = ctx.backing_u32(reg(ch, XMOD));
            let end = start.wrapping_add(x.wrapping_mul(m));
            crate::util::store_backing(ctx, reg(ch, ADDR_CUR), Width::B4, u64::from(end));
        }
    }

    fn done(&mut self, ctx: &mut DeviceCtx<'_>, i: usize, irq: bool) {
        let ch = FIRST + i as u8;
        // HRM Table 19-30 (p. 818): IRQDONE only when the work unit's interrupt is issued
        self.stat[i] &= !0x700;
        ctx.log_fmt(format_args!("dma{ch} done"));
        if irq {
            self.stat[i] |= STAT_IRQDONE;
            if let Some(sid) = self.sid[i] {
                ctx.notify(self.sec, Request::Raise(sid).encode());
            }
        }
    }
}

fn crc_of(addr: u32) -> Option<(usize, u32)> {
    let rel = addr.wrapping_sub(crc::CRC_BASE);
    let n = rel / crc::CRC_STRIDE;
    (n < 2 && rel % crc::CRC_STRIDE < crc::CRC_SPAN).then_some((n as usize, rel % crc::CRC_STRIDE))
}

impl Device for Mdma {
    fn name(&self) -> &str {
        "mdma"
    }

    fn claims(&self) -> Vec<Range> {
        vec![
            Range::new(MDMA_BASE, 0x4000),
            Range::new(crc::reg(0, 0), crc::CRC_SPAN),
            Range::new(crc::reg(1, 0), crc::CRC_SPAN),
        ]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        if let Some((n, off)) = crc_of(addr) {
            if width != Width::B4 {
                return MmrRead::Backing;
            }
            return match self.crc[n].read(off) {
                Some(v) => MmrRead::Value(u64::from(v)),
                None => MmrRead::Backing,
            };
        }
        let i = ((addr - MDMA_BASE) / 0x1000) as usize;
        if addr & 0xfff == STAT && width == Width::B4 {
            MmrRead::Value(u64::from(self.stat[i] | STAT_BUSWIDTH))
        } else if matches!(addr & 0xfff, XCNT_CUR | YCNT_CUR) && width == Width::B4 {
            match self.counts(ctx, i) {
                Some((x, y)) => {
                    MmrRead::Value(u64::from(if addr & 0xfff == XCNT_CUR { x } else { y }))
                }
                None => MmrRead::Backing,
            }
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let v = value as u32;
        if let Some((n, off)) = crc_of(addr) {
            let held = self.crc[n].holds_stream();
            if width != Width::B4 || !self.crc[n].write(off, v) {
                return MmrWrite::Backing;
            }
            if held && !self.crc[n].holds_stream() {
                self.release(ctx, n);
            }
            self.pump(ctx, n);
            return MmrWrite::Handled;
        }
        let i = ((addr - MDMA_BASE) / 0x1000) as usize;
        // the channel registers keep what DMA0-17's keep (`dma::write_keeps`)
        let value = match crate::dma::write_keeps(addr & 0xfff) {
            Some(0) => return MmrWrite::Handled,
            Some(k) if addr & 0xfff != CFG => {
                let lane = u64::from(k) >> (8 * (addr & 3));
                crate::util::store_backing(ctx, addr, width, value & lane);
                return MmrWrite::Handled;
            }
            Some(k) => value & (u64::from(k) >> (8 * (addr & 3))),
            None => value,
        };
        let v = value as u32;
        match addr & 0xfff {
            STAT => {
                self.stat[i] &= !(v & 7);
                return MmrWrite::Handled;
            }
            CFG => {
                crate::util::store_backing(ctx, addr, width, value);
                if v & 1 != 0 {
                    self.start(ctx, i, v);
                } else {
                    self.stat[i] &= !0x700;
                    self.gen[i] += 1;
                    if i % 2 == 1 {
                        self.dest[i / 2] = None;
                    } else if self.crc[i / 2].holds_stream() {
                        self.crc[i / 2].take_held();
                    }
                }
                return MmrWrite::Handled;
            }
            _ => {}
        }
        MmrWrite::Backing
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let i = (token & 3) as usize;
        if token >> 8 != self.gen[i] {
            return;
        }
        self.done(ctx, i, token & 0x10 != 0);
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        if token >> 60 == 6 {
            let mark = ctx.ddr_mark();
            let limit = (token & MDMA0_LIMITED != 0).then_some((
                (token >> 24) as u32,
                unshape(((token >> 56) & 0xf) as u32),
                unshape(((token >> 18) & 0xf) as u32),
            ));
            self.stream0(ctx, (token >> 8) as u8, token as u8, limit);
            if token & MDMA0_PACED != 0 {
                ctx.ddr_uncount(mark);
            }
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        // Unpaced, the format without the paces (`MDM1`).
        w.write_all(if self.pacing.is_some() {
            b"MDM2"
        } else {
            b"MDM1"
        })?;
        for i in 0..4 {
            w.put_u32(self.stat[i])?;
            w.put_u64(self.gen[i])?;
        }
        for k in 0..2 {
            self.crc[k].snapshot(w)?;
            let f: Vec<u8> = self.fifo[k].iter().copied().collect();
            w.put_bytes(&f)?;
            match &self.dest[k] {
                Some(d) => {
                    w.put_u8(1)?;
                    d.walk.put(w)?;
                    w.put_u8(u8::from(d.irq))?;
                }
                None => w.put_u8(0)?,
            }
        }
        if self.pacing.is_some() {
            for p in &self.pace {
                match p {
                    Some(p) => {
                        w.put_u8(1)?;
                        w.put_u64(p.start)?;
                        w.put_u64(p.rate)?;
                        w.put_u32(p.elem)?;
                        w.put_u32(p.xcnt)?;
                        w.put_u32(p.ycnt)?;
                    }
                    None => w.put_u8(0)?,
                }
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact(&mut tag)?;
        if &tag != b"MDM1" && &tag != b"MDM2" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "mdma: bad snapshot tag",
            ));
        }
        for i in 0..4 {
            self.stat[i] = r.get_u32()?;
            self.gen[i] = r.get_u64()?;
        }
        for k in 0..2 {
            self.crc[k].restore(r)?;
            self.fifo[k] = r.get_bytes(1 << 26)?.into_iter().collect();
            self.dest[k] = if r.get_u8()? != 0 {
                let walk = Walk::get(r)?;
                let irq = r.get_u8()? != 0;
                Some(Dest { walk, irq })
            } else {
                None
            };
        }
        self.pace = [None; 4];
        if &tag == b"MDM2" {
            for p in &mut self.pace {
                *p = if r.get_u8()? != 0 {
                    Some(Pace {
                        start: r.get_u64()?,
                        rate: r.get_u64()?,
                        elem: r.get_u32()?,
                        xcnt: r.get_u32()?,
                        ycnt: r.get_u32()?,
                    })
                } else {
                    None
                };
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chip::testing::{bitbang, display_rig, poll_until, poll_until_step, DisplayRig};
    use crate::crc::reg as crcr;
    use crate::gpio::{reg as gp, PORT_A, PORT_B};
    use crate::sec;
    use crate::testutil::*;
    use cpu_api::Bus;

    const FB: u32 = 0x8000_0000;

    /// The chunked walk (`span`, `advance`) the pump and the source read use, against the
    /// byte-at-a-time `next`: random 1D and 2D walks, element sizes, packed and strided,
    /// negative and wrapping modifiers.
    #[test]
    fn chunked_walk_equals_byte_steps() {
        let mut s = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for round in 0..4000 {
            let elem_log = (rnd() % 6) as u32;
            let elem = 1u32 << elem_log;
            let pick = |r: u64, e: u32| match r % 5 {
                4 => 0,
                0 => e,
                1 => e.wrapping_neg(),
                2 => (r >> 8) as u32 % 64,
                _ => (r >> 8) as u32,
            };
            let xmod = pick(rnd(), elem);
            let ymod = pick(rnd(), elem);
            let cfg = (elem_log << 8) | if rnd() & 1 != 0 { CFG_TWOD } else { 0 };
            let start = if rnd() % 5 == 0 {
                0u32.wrapping_sub(17)
            } else {
                rnd() as u32
            };
            let w0 = Walk::new(
                start,
                cfg,
                (rnd() % 9) as u32,
                xmod,
                (rnd() % 4) as u32,
                ymod,
            );
            let (mut fast, mut slow) = (w0, w0);
            while !fast.done() {
                let span = fast.span();
                assert!(span >= 1, "round {round}");
                let n = 1 + (rnd() % u64::from(span)) as u32;
                let a = fast.here();
                for j in 0..n {
                    assert_eq!(slow.next(), a.wrapping_add(j), "round {round}: consecutive");
                }
                let (lo, size) = (
                    start.wrapping_add((rnd() % 64) as u32),
                    (rnd() % 256) as u32,
                );
                let port = fast.port_run(lo, size);
                let mut probe = fast;
                for _ in 0..port {
                    let b = probe.next();
                    assert!(
                        b.wrapping_sub(lo) < size,
                        "round {round}: port byte outside"
                    );
                }
                let left = fast.remaining();
                fast.advance(n);
                assert_eq!(fast, slow, "round {round}: advance {n} of span {span}");
                assert_eq!(
                    fast.remaining(),
                    left - u64::from(n),
                    "round {round}: remaining"
                );
            }
            assert!(slow.done());
            assert_eq!(fast.span(), 0);
        }
    }

    fn fb_pixel(r: u32, c: u32) -> u16 {
        (r as u16).wrapping_mul(0x0123) ^ (c as u16).wrapping_mul(0x0b01) ^ 0x5aa5
    }

    fn fill_framebuffer(b: &mut bus::SystemBus) {
        let mut buf = Vec::with_capacity(256 * 480 * 2);
        for r in 0..480 {
            for c in 0..256 {
                buf.extend_from_slice(&fb_pixel(r, c).to_le_bytes());
            }
        }
        b.load(FB, &buf).unwrap();
    }

    /// The panel set up for frames (the init sequence's window, `RAMWR` on the sent window).
    fn set_up_panel(rig: &mut DisplayRig) {
        w32(&mut rig.b, crate::display::SMC0_B0CTL, 1); // SMC set-up at 0x8c0c8e50: bank 0 enabled
                                                        // then the port muxes: PB0-7 and PA14 on
                                                        // function 3, the SMC's
        w32(&mut rig.b, gp(PORT_B, crate::gpio::MUX), 0xffff);
        w32(&mut rig.b, gp(PORT_A, crate::gpio::MUX), 3 << 28);
        bitbang::pins_init(&mut rig.b);
        bitbang::cs(&mut rig.b, true);
        for c in crate::display::tests::init_sequence() {
            bitbang::cmd(&mut rig.b, c.cmd);
            for &p in &c.params {
                bitbang::param(&mut rig.b, p);
            }
        }
        bitbang::cs(&mut rig.b, false);
        rig.log.borrow_mut().clear();
    }

    /// The OS's routines at `0x8c0c8df4` / `0x8c0c8e20`: the data bus and WR to GPIO, and back to
    /// the SMC.
    fn bus_to_gpio(b: &mut bus::SystemBus, gpio: bool) {
        let (fer_b, fer_a) = if gpio { (0x08, 0x08) } else { (0x04, 0x04) };
        w32(b, gp(PORT_B, fer_b), 0xff);
        w32(b, gp(PORT_A, fer_a), 0x4000);
    }

    /// `// observed:` waffle-boot on a real unit, 2026-11-06, one case: an image found CRC1 on,
    /// `CTL` `0x000E0011`, in line with MDMA2, and DMA21 "delivered nothing, to the panel's bank or
    /// to L2"; `CTL` written 0, "it delivered at once". The state is a copy that ran its count out
    /// and was never turned off (a frame's end without the factory ISR's `CTL = 0`).
    #[test]
    fn a_stream_behind_a_crc_with_its_count_out_waits_for_ctl() {
        const DST: u32 = FB + 0x8_0000;
        let mut rig = display_rig();
        fill_framebuffer(&mut rig.b);
        let b = &mut rig.b;
        let copy = |b: &mut bus::SystemBus, dst: u32| {
            w32(b, reg(21, ADDRSTART), dst);
            w32(b, reg(21, XMOD), 1);
            w32(b, reg(21, XCNT), 16);
            w32(b, reg(21, CFG), 0x0010_0003);
            w32(b, reg(20, ADDRSTART), FB);
            w32(b, reg(20, XMOD), 1);
            w32(b, reg(20, XCNT), 16);
            w32(b, reg(20, CFG), 0x0000_0001);
        };
        // A copy of its count, left on: bytes swapped as ever, and both channels complete.
        w32(b, crcr(1, crc::DCNT), 4);
        w32(b, crcr(1, crc::DCNTRLD), 0);
        w32(b, crcr(1, crc::CTL), 0x000e_0011);
        copy(b, DST);
        let t = b.timeline().now() + 20_000;
        run_events(b, t);
        let word = |b: &mut bus::SystemBus, a: u32| b.read(a, Width::B4).unwrap() as u32;
        let src = word(b, FB);
        // the frame path's mirroring: the bytes of each 16-bit half swap
        assert_eq!(word(b, DST), src.swap_bytes().rotate_left(16));
        assert_eq!(r32(b, reg(21, STAT)) & 0x700, 0);
        assert_eq!(r32(b, crcr(1, crc::DCNT)), 0);
        // The next transfer, CRC1 still on: nothing arrives and neither channel completes.
        rig.log.borrow_mut().clear();
        let b = &mut rig.b;
        copy(b, DST + 0x100);
        let t = b.timeline().now() + 1_000_000;
        run_events(b, t);
        assert_eq!(word(b, DST + 0x100), 0, "nothing delivered");
        assert_eq!(r32(b, reg(21, STAT)) & 0x700, STAT_RUN);
        assert_eq!(r32(b, reg(20, STAT)) & 0x700, STAT_RUN);
        assert_eq!(
            model_lines(&rig.log),
            ["dma21 w80080100+10", "dma20 r80000000+10"]
        );
        // `CTL` = 0: delivered at once, raw (the engine is out of the path).
        let b = &mut rig.b;
        w32(b, crcr(1, crc::CTL), 0);
        assert_eq!(word(b, DST + 0x100), src, "at once");
        assert_eq!(word(b, DST + 0x10c), word(b, FB + 12));
        let t = b.timeline().now() + 20_000;
        run_events(b, t);
        assert_eq!(r32(b, reg(21, STAT)) & 0x700, 0);
        assert_eq!(r32(b, reg(20, STAT)) & 0x700, 0);
        // Stopping the source instead drops what the engine held.
        w32(b, crcr(1, crc::DCNT), 0);
        w32(b, crcr(1, crc::CTL), 0x000e_0011);
        copy(b, DST + 0x200);
        w32(b, reg(20, CFG), 0);
        w32(b, reg(21, CFG), 0);
        w32(b, crcr(1, crc::CTL), 0);
        assert_eq!(word(b, DST + 0x200), 0, "dropped");
        assert_eq!(r32(b, reg(20, STAT)) & 0x700, 0);
    }

    /// The frame transfer as the OS's routine at `0x8c0c9d3c` runs it and its ISR at `0x8c0c9520`
    /// finishes it, with its polls: DMA21 RUN = 0 before, CRC1 STAT bit 19 after POLY, and DMA21
    /// STAT bit 1 = 0 in the ISR; the panel's GRAM then holds the framebuffer's 224 sent columns,
    /// each pixel high byte first, rows reversed by MADCTL's MY.
    #[test]
    fn frame_through_crc1_to_the_panel() {
        let mut rig = display_rig();
        set_up_panel(&mut rig);
        fill_framebuffer(&mut rig.b);
        let b = &mut rig.b;
        poll_until(b, reg(21, STAT), 0x700, 0, 1);
        // the OS's CRC1 reset at 0x8c0c8f08
        for (off, v) in [
            (crc::CTL, 0),
            (crc::DCNT, 0),
            (crc::RESULT_FIN, 0),
            (crc::RESULT_CUR, 0),
            (crc::DCNTRLD, 0),
            (crc::COMP, 0),
            (crc::FILLVAL, 0),
            (crc::POLY, 0xffff_ffff),
            (crc::STAT, 0x12),
        ] {
            w32(b, crcr(1, off), v);
        }
        bus_to_gpio(b, true);
        bitbang::cs(b, true);
        bitbang::cmd(b, 0x2c);
        bus_to_gpio(b, false);
        w32(b, crcr(1, crc::POLY), 0x04c1_1db7); // any polynomial: the copy ignores the CRC
        poll_until(
            b,
            crcr(1, crc::STAT),
            crc::STAT_LUTDONE,
            crc::STAT_LUTDONE,
            1,
        );
        w32(b, reg(21, ADDRSTART), BANK0);
        w32(b, reg(21, XMOD), 0);
        w32(b, reg(21, XCNT), 0x34800);
        w32(b, reg(21, YCNT), 0);
        w32(b, reg(21, CFG), 0x0010_0027);
        w32(b, crcr(1, crc::CTL), 0);
        w32(b, crcr(1, crc::STAT), 0x12);
        w32(b, crcr(1, crc::DCNT), 0xd200);
        w32(b, crcr(1, crc::DCNTRLD), 0);
        w32(b, crcr(1, crc::CTL), 0x10);
        let c = r32(b, crcr(1, crc::CTL));
        w32(b, crcr(1, crc::CTL), c | 0xe_0000);
        let c = r32(b, crcr(1, crc::CTL));
        w32(b, crcr(1, crc::CTL), c | 1);
        w32(b, reg(20, ADDRSTART), FB);
        w32(b, reg(20, XCNT), 0x1c);
        w32(b, reg(20, XMOD), 0x10);
        w32(b, reg(20, YCNT), 0x1e0);
        w32(b, reg(20, YMOD), 0x50);
        w32(b, reg(20, CFG), 0x0400_0425);
        assert_eq!(
            model_lines(&rig.log),
            ["dma21 w70000000+34800", "dma20 r80000000+34800"]
        );
        assert_eq!(r32(&mut rig.b, reg(21, STAT)) & 0x700, STAT_RUN);
        let t = rig.b.timeline().now() + 20_000;
        run_events(&mut rig.b, t);
        assert_eq!(
            model_lines(&rig.log),
            ["dma20 done", "dma21 done", "sec raise 3b"]
        );
        let b = &mut rig.b;
        // the ISR
        assert_eq!(r32(b, sec::CEC_SID), DMA21_SID);
        poll_until(b, reg(21, STAT), 0x2, 0, 1);
        let c = r32(b, reg(21, CFG));
        w32(b, reg(21, CFG), c & 0xffcf_fffe);
        w32(b, crcr(1, crc::CTL), 0);
        w32(b, reg(21, STAT), 1);
        w32(b, sec::SCTL0 + 8 * 59 + 4, 0x200); // SEC0_SSTAT59
        bitbang::cs(b, false);
        w32(b, sec::END, DMA21_SID);
        assert_eq!(r32(b, reg(21, STAT)), STAT_BUSWIDTH, "IRQDONE cleared");
        assert_eq!(
            r32(b, crcr(1, crc::DCNT)),
            0xd200,
            "reads the register when disabled"
        );
        let f = rig.panel.frame();
        for r in (0..480).step_by(37) {
            for c in (0..224).step_by(13) {
                assert_eq!(
                    f.pixel(49 + c, 479 - r),
                    fb_pixel(r, c),
                    "fb row {r} col {c}"
                );
            }
        }
        assert_eq!(f.pixel(48, 0), 0, "outside the window");
        assert_eq!(rig.panel.with(|p| p.ram_bytes()), 0x34800);
        assert_eq!(f.visible().len(), 222 * 480);
    }

    /// HRM Table 19-30 (pp. 816–817) and Figure 19-15: `STAT.MBWID` (15:14) and `PBWID` (13:12)
    /// are read-only bus widths, reset `0x6000`; Table 19-5 (pp. 754–755) and p. 767 give
    /// MDMA1/2 32-bit memory and peripheral buses: MBWID 1 (4 bytes), PBWID 2 (4 bytes). They
    /// read so on every channel, idle or running, and a write does not clear them.
    #[test]
    fn stat_reads_the_bus_widths() {
        let mut rig = display_rig();
        let b = &mut rig.b;
        for ch in 18..=21 {
            assert_eq!(r32(b, reg(ch, STAT)), 0x6000, "dma{ch} after reset");
            w32(b, reg(ch, STAT), 0xffff_ffff);
            assert_eq!(r32(b, reg(ch, STAT)), 0x6000, "dma{ch}: read-only");
        }
    }

    /// MDMA1 copying 16 bytes RAM to RAM (CRC0 disabled: the bytes pass straight on), with
    /// `CFG.INT` as given on both channels; returns both `STAT`s after completion.
    fn mdma1_copy(rig: &mut DisplayRig, int: u32) -> (u32, u32) {
        let b = &mut rig.b;
        b.load(FB, &(0u8..16).collect::<Vec<_>>()).unwrap();
        w32(b, crcr(0, crc::CTL), 0);
        for (ch, addr, wnr) in [(19, FB + 0x100, 2), (18, FB, 0)] {
            w32(b, reg(ch, ADDRSTART), addr);
            w32(b, reg(ch, XCNT), 16);
            w32(b, reg(ch, XMOD), 1);
            w32(b, reg(ch, YCNT), 0);
            w32(b, reg(ch, CFG), (int << 20) | wnr | 1);
            // HRM Table 19-30 (p. 817): RUN 2 is "Data Transfer" (1 is "Descriptor Fetch")
            assert_eq!(r32(b, reg(ch, STAT)) & 0x700, 2 << 8, "dma{ch} running");
        }
        let t = rig.b.timeline().now() + 20_000;
        run_events(&mut rig.b, t);
        let b = &mut rig.b;
        assert_eq!(
            b.memory(FB + 0x100, 16).unwrap(),
            (0u8..16).collect::<Vec<_>>()
        );
        (r32(b, reg(18, STAT)), r32(b, reg(19, STAT)))
    }

    /// HRM Table 19-30 (p. 818): IRQDONE "indicates the DMA has detected the completion of a
    /// work unit or row ... and has issued an interrupt"; with `CFG.INT` 0 (Table 19-26: never)
    /// no interrupt is issued: the channel ends idle, `STAT` only the bus widths. With
    /// `CFG.INT` 1 it ends with IRQDONE and raises its SEC source, SIDs 56/57 for DMA18/19
    /// (Table 8-2, p. 267).
    #[test]
    fn irqdone_only_when_an_interrupt_is_issued() {
        let mut rig = display_rig();
        set_up_panel(&mut rig);
        let idle = STAT_BUSWIDTH;
        assert_eq!(
            mdma1_copy(&mut rig, 0),
            (idle, idle),
            "INT 0: no interrupt issued"
        );
        let l = model_lines(&rig.log);
        assert!(!l.iter().any(|l| l.starts_with("sec raise")), "{l:?}");
        rig.log.borrow_mut().clear();
        assert_eq!(
            mdma1_copy(&mut rig, 1),
            (idle | STAT_IRQDONE, idle | STAT_IRQDONE),
            "INT 1: work unit done, interrupt issued"
        );
        let l = model_lines(&rig.log);
        for sid in ["38", "39"] {
            assert!(
                l.iter().any(|l| l == &format!("sec raise {sid} (masked)")),
                "SID 0x{sid} in {l:?}"
            );
        }
    }

    /// HRM Table 19-21: `ADDR_CUR` is the work unit's present address; after a 1-D unit both
    /// channels read one element past the last (`// observed:` a unit's DMA18 after
    /// waffle-boot's CRC reads start + XCNT × XMOD), and the teardown's writes of 0 to
    /// `CFG`, `ADDRSTART` and `XCNT` leave it.
    #[test]
    fn addr_cur_ends_past_the_last_element() {
        let mut rig = display_rig();
        set_up_panel(&mut rig);
        mdma1_copy(&mut rig, 0);
        let b = &mut rig.b;
        assert_eq!(r32(b, reg(18, ADDR_CUR)), FB + 16);
        assert_eq!(r32(b, reg(19, ADDR_CUR)), FB + 0x110);
        for r in [CFG, ADDRSTART, XCNT] {
            w32(b, reg(18, r), 0);
        }
        assert_eq!(r32(b, reg(18, ADDR_CUR)), FB + 16);
    }

    /// [`display_rig`] with the generic DMA channels beside it, DMA16/17 paired as MDMA0 with
    /// their SEC sources (HRM Table 8-2, p. 267); returns the rig.
    fn mdma0_rig() -> DisplayRig {
        let mut rig = display_rig();
        // the SEC is the rig's first device
        let mut d = crate::dma::Dma::with_default_clock(DeviceId(0));
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_mdma0(rig.ids.mdma);
        d.set_sid(16, DMA16_SID);
        d.set_sid(17, DMA17_SID);
        add(&mut rig.b, d);
        rig.log.borrow_mut().clear();
        rig
    }

    /// waffle-boot's `_send_frame`, described: the
    /// destination DMA17 first (`STAT` = 7, `ADDRSTART` SMC0 bank 0, `XCNT` 0x34800, `XMOD` 0,
    /// `CFG` 0x100003: EN, WNR, one-byte elements, INT X), the D-cache flush of the frame buffer
    /// (`// observed:` 270 µs), then the source DMA16 (`ADDRSTART` the frame, `XCNT` 0x34800,
    /// `XMOD` 1, `CFG` 1), polling DMA17 `STAT` for IRQDONE with RUN = 0. HRM p. 766: the
    /// destination waits for its source; Table 19-30: IRQDONE and RUN 0 only at completion. The
    /// panel gets the frame's bytes as they are (no CRC between, p. 767), high byte first as the
    /// program stores them, in the window the init sequence opened.
    #[test]
    fn mdma0_frame_to_the_panel() {
        let mut rig = mdma0_rig();
        set_up_panel(&mut rig);
        let mut frame = Vec::with_capacity(0x34800);
        for r in 0..480 {
            for c in 0..224 {
                frame.extend_from_slice(&fb_pixel(r, c).to_be_bytes());
            }
        }
        assert_eq!(frame.len(), 0x34800);
        rig.b.load(FB, &frame).unwrap();
        let b = &mut rig.b;
        bus_to_gpio(b, true);
        bitbang::cs(b, true);
        bitbang::cmd(b, 0x2c);
        bus_to_gpio(b, false);
        let d17 = |o| crate::dma::reg(17, o);
        let d16 = |o| crate::dma::reg(16, o);
        w32(b, d17(STAT), 7);
        w32(b, d17(ADDRSTART), BANK0);
        w32(b, d17(XCNT), 0x34800);
        w32(b, d17(XMOD), 0);
        w32(b, d17(CFG), 0x0010_0003);
        assert_eq!(r32(b, d17(STAT)) & 0x701, crate::dma::STAT_RUN);
        // the cache flush: the destination waits, well past the generic completion delay
        let t = b.timeline().now() + 270_000;
        run_events(b, t);
        assert_eq!(model_lines(&rig.log), ["dma17 w70000000+34800"]);
        let b = &mut rig.b;
        assert_eq!(r32(b, d17(STAT)) & 0x701, crate::dma::STAT_RUN, "waits");
        assert_eq!(rig.panel.with(|p| p.ram_bytes()), 0);
        let b = &mut rig.b;
        w32(b, d16(STAT), 7);
        w32(b, d16(ADDRSTART), FB);
        w32(b, d16(XCNT), 0x34800);
        w32(b, d16(XMOD), 1);
        w32(b, d16(CFG), 1);
        assert_eq!(
            model_lines(&rig.log),
            [
                "dma16 r80000000+34800",
                "mdma0 dma16 r80000000 dma17 w70000000+34800"
            ]
        );
        assert_eq!(
            rig.panel.with(|p| p.ram_bytes()),
            0x34800,
            "the bytes are out"
        );
        let b = &mut rig.b;
        assert_eq!(
            r32(b, d17(STAT)) & 0x701,
            crate::dma::STAT_RUN,
            "not done before the completion delay"
        );
        let v = poll_until(b, d17(STAT), 0x701, STAT_IRQDONE, 30);
        assert_eq!(v, STAT_IRQDONE);
        assert_eq!(
            r32(b, d16(STAT)),
            0,
            "the source: done, INT 0 so no IRQDONE"
        );
        assert_eq!(
            model_lines(&rig.log),
            ["dma16 done", "dma17 done", "sec raise 37 (masked)"]
        );
        let f = rig.panel.frame();
        for r in (0..480).step_by(37) {
            for c in (0..224).step_by(13) {
                assert_eq!(f.pixel(49 + c, 479 - r), fb_pixel(r, c), "row {r} col {c}");
            }
        }
        assert_eq!(f.pixel(48, 0), 0, "outside the window");
    }

    /// Paced ([`crate::dma::DmaPacing`]): a 64 KB MDMA1 copy DDR to DDR takes its bytes at
    /// 1.6 cycles a byte (106,496 cycles, 266 µs at 400 MHz), not the fixed delay; the
    /// destination's `XCNT_CUR` counts down meanwhile; the bus sees both sides' DDR bytes as a
    /// stream over that time, not as a burst.
    #[test]
    fn paced_mdma1_takes_its_bytes_time() {
        let cfg = crate::chip::ChipConfig {
            dma_pacing: Some(crate::dma::DmaPacing::MEASURED),
            ..Default::default()
        };
        let mut rig = crate::chip::testing::display_rig_cfg([0x4, 0, 0x20], &cfg);
        let b = &mut rig.b;
        let n = 0x1_0000u32;
        w32(b, crcr(0, crc::CTL), 0);
        for (ch, addr, wnr) in [(19, FB + n, 2), (18, FB, 0)] {
            w32(b, reg(ch, ADDRSTART), addr);
            w32(b, reg(ch, XCNT), n);
            w32(b, reg(ch, XMOD), 1);
            w32(b, reg(ch, YCNT), 0);
            w32(b, reg(ch, CFG), wnr | 1);
        }
        assert_eq!(b.take_ddr_dma_bytes(), 0, "paced bytes are not a burst");
        let t0 = b.timeline().now();
        assert_eq!(b.ddr_stream_rate(t0 + 1), 2 * u64::from(n) * 1000 / 266_240);
        run_events(b, t0 + 100_000);
        assert_eq!(
            r32(b, reg(19, STAT)) & 0x700,
            STAT_RUN,
            "still running at 100 µs"
        );
        // 40,000 cycles at 1.6: 24,615 bytes moved
        assert_eq!(r32(b, reg(19, XCNT_CUR)), n - 24_615);
        assert_eq!(r32(b, reg(19, YCNT_CUR)), 1);
        run_events(b, t0 + 266_000);
        assert_eq!(
            r32(b, reg(19, STAT)) & 0x700,
            STAT_RUN,
            "still running at 266 µs"
        );
        run_events(b, t0 + 267_000);
        assert_eq!(r32(b, reg(19, STAT)) & 0x700, 0, "done at 266.24 µs");
        assert_eq!(b.ddr_stream_rate(t0 + 267_000), 0, "the stream is over");
    }

    /// Paced, MDMA0 copies DDR to DDR at 3.0 cycles a byte: a 256 KB copy with 16-byte
    /// elements completes after 786,432 cycles (1.97 ms), and its 512 KB of DDR traffic reach
    /// the cores as a stream over that time, not as a burst.
    #[test]
    fn paced_mdma0_takes_its_bytes_time() {
        let mut rig = display_rig();
        let mut d = crate::dma::Dma::with_default_clock(DeviceId(0));
        // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
        d.set_stat_hardware(false);
        d.set_mdma0(rig.ids.mdma);
        d.set_pacing(Some(crate::dma::DmaPacing::MEASURED));
        add(&mut rig.b, d);
        let b = &mut rig.b;
        let n = 0x4_0000u32;
        let d17 = |o| crate::dma::reg(17, o);
        let d16 = |o| crate::dma::reg(16, o);
        let size = 4 << 8;
        w32(b, d17(ADDRSTART), FB + n);
        w32(b, d17(XCNT), n / 16);
        w32(b, d17(XMOD), 16);
        w32(b, d17(CFG), size | 3);
        w32(b, d16(ADDRSTART), FB);
        w32(b, d16(XCNT), n / 16);
        w32(b, d16(XMOD), 16);
        w32(b, d16(CFG), size | 1);
        let t0 = b.timeline().now();
        run_events(b, t0 + 1);
        assert_eq!(b.take_ddr_dma_bytes(), 0, "paced bytes are not a burst");
        assert_eq!(
            b.ddr_stream_rate(t0 + 1),
            2 * u64::from(n) * 1000 / 1_966_080
        );
        run_events(b, t0 + 1_900_000);
        assert_eq!(
            r32(b, d17(STAT)) & 0x700,
            crate::dma::STAT_RUN,
            "still running at 1.9 ms"
        );
        run_events(b, t0 + 1_970_000);
        assert_eq!(r32(b, d17(STAT)) & 0x700, 0, "done at 1.97 ms");
        assert_eq!(b.take_ddr_dma_bytes(), 0);
    }

    /// Paced MDMA0 with the sides described unlike: only the stream's own bytes stay out of the
    /// burst count, whatever the shape of the source, so a later transfer's are counted in full;
    /// and the stream carries what both walks hold.
    #[test]
    fn paced_mdma0_leaves_other_traffic_counted() {
        // (source XCNT, YCNT, destination XCNT, bytes moved), 16-byte elements
        for (sx, sy, dx, moved) in [
            (64, 16, 1024, 0x4000u32),
            (256, 0, 1024, 0x1000),
            (2048, 0, 1024, 0x4000),
        ] {
            let mut rig = display_rig();
            let mut d = crate::dma::Dma::with_default_clock(DeviceId(0));
            // the reference's `STAT` readings (no bus widths, RUN 1), which these tests' values are
            d.set_stat_hardware(false);
            d.set_mdma0(rig.ids.mdma);
            d.set_pacing(Some(crate::dma::DmaPacing::MEASURED));
            add(&mut rig.b, d);
            let b = &mut rig.b;
            let r = crate::dma::reg;
            let size = 4 << 8;
            let twod = if sy > 0 { CFG_TWOD } else { 0 };
            w32(b, r(17, ADDRSTART), FB + 0x10_0000);
            w32(b, r(17, XCNT), dx);
            w32(b, r(17, XMOD), 16);
            w32(b, r(17, CFG), size | 3);
            w32(b, r(16, ADDRSTART), FB);
            w32(b, r(16, XCNT), sx);
            w32(b, r(16, XMOD), 16);
            w32(b, r(16, YCNT), sy);
            w32(b, r(16, YMOD), 16);
            w32(b, r(16, CFG), size | twod | 1);
            let what = format!("source {sx} x {sy}");
            let t0 = b.timeline().now();
            // 3.0 cycles a byte of the destination's 16 KB at 400 MHz
            assert_eq!(
                b.ddr_stream_rate(t0 + 1),
                2 * u64::from(moved) * 1000 / 122_880,
                "{what}: the stream"
            );
            // a channel of its own reads 256 bytes of DDR
            w32(b, r(2, ADDRSTART), FB);
            w32(b, r(2, XCNT), 256);
            w32(b, r(2, XMOD), 1);
            w32(b, r(2, CFG), 1);
            assert_eq!(b.take_ddr_dma_bytes(), 256, "{what}: the other transfer");
        }
    }

    /// The roles follow WNR (HRM Table 19-5, p. 754: DMA16 "Source/Destination", DMA17
    /// "Destination/Source"): DMA17 reads 64 packed bytes, started first (it runs and completes
    /// as a generic channel); DMA16 then writes them to RAM in 2-D (Table 19-26: MSIZE 4 bytes,
    /// TWOD; `XCNT` 4, `XMOD` 8, `YCNT` 4, `YMOD` 0x28: rows 0x40 apart, every other word), the
    /// gaps untouched, IRQDONE on DMA16 after its last byte (INT X).
    #[test]
    fn mdma0_2d_to_ram_roles_by_wnr() {
        let mut rig = mdma0_rig();
        let b = &mut rig.b;
        let src: Vec<u8> = (0u8..64).map(|x| x.wrapping_mul(7) ^ 0x5a).collect();
        b.load(FB, &src).unwrap();
        let dst = FB + 0x1000;
        b.load(dst, &[0xee; 0x100]).unwrap();
        let d17 = |o| crate::dma::reg(17, o);
        let d16 = |o| crate::dma::reg(16, o);
        w32(b, d17(ADDRSTART), FB);
        w32(b, d17(XCNT), 64);
        w32(b, d17(XMOD), 1);
        w32(b, d17(CFG), 1);
        w32(b, d16(ADDRSTART), dst);
        w32(b, d16(XCNT), 4);
        w32(b, d16(XMOD), 8);
        w32(b, d16(YCNT), 4);
        w32(b, d16(YMOD), 0x28);
        w32(b, d16(CFG), CFG_TWOD | (1 << 20) | (2 << 8) | 3);
        assert_eq!(
            model_lines(&rig.log),
            [
                "dma17 r80000000+40",
                "dma16 w80001000+10",
                "mdma0 dma17 r80000000 dma16 w80001000+40"
            ]
        );
        let b = &mut rig.b;
        let m = b.memory(dst, 0x100).unwrap();
        for y in 0..4 {
            for x in 0..4 {
                let at = 0x40 * y + 8 * x;
                let from = (y * 4 + x) * 4;
                assert_eq!(m[at..at + 4], src[from..from + 4], "row {y} element {x}");
                assert_eq!(m[at + 4..at + 8], [0xee; 4], "row {y} gap {x}");
            }
        }
        assert!(m[0xe0..].iter().all(|&x| x == 0xee), "past the last row");
        assert_eq!(r32(b, d16(STAT)) & 0x701, crate::dma::STAT_RUN);
        poll_until(b, d16(STAT), 0x701, STAT_IRQDONE, 30);
        assert_eq!(r32(b, d17(STAT)), 0);
        assert_eq!(
            model_lines(&rig.log),
            ["dma17 done", "dma16 done", "sec raise 36 (masked)"]
        );
    }

    /// Streams through CRC1 into RAM against a model that moves one byte and counts one word at a
    /// time: random copies and fills, 1-D and 2-D walks of any length (whole words or not), counts
    /// that run out before, at and after the end, with and without a reload. The memory, the CRC's
    /// registers, whether the channels still run and what is left over for the next stream agree.
    #[test]
    fn streams_equal_bytes_and_words_one_by_one() {
        let mut s = 0xa54f_f53a_5f1d_36f1u64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        const DST: u32 = 0x4000;
        const SIZE: usize = 0x8000;
        let mut rig = display_rig();
        let b = &mut rig.b;
        let mut mem: Vec<u8> = (0..SIZE as u32).map(|i| (i * 151 + 7) as u8).collect();
        b.load(FB, &mem).unwrap();
        let mut e = CrcEngine::new();
        let mut fifo = VecDeque::new();
        let (mut stuck, mut odd) = (0, 0);
        for round in 0..1500 {
            let fill = rnd() & 1 != 0;
            let mode = if fill { crc::MODE_FILL } else { crc::MODE_COPY };
            let walk = |rnd: &mut dyn FnMut() -> u64, base: u32| {
                let size = (rnd() % 5) as u32;
                let elem = 1u32 << size;
                let xmod = match rnd() % 3 {
                    0 => rnd() as u32 % (3 * elem),
                    _ => elem,
                };
                let regs = [
                    (ADDRSTART, base + rnd() as u32 % 64),
                    (XCNT, 1 + rnd() as u32 % 40),
                    (XMOD, xmod),
                    (YCNT, rnd() as u32 % 5),
                    (YMOD, rnd() as u32 % (3 * elem)),
                ];
                let cfg = 1 | size << 8 | if rnd() & 1 != 0 { CFG_TWOD } else { 0 };
                let [a, x, xm, y, ym] = regs.map(|r| r.1);
                (regs, cfg, Walk::new(a, cfg, x, xm, y, ym))
            };
            let (src, scfg, mut sw) = walk(&mut rnd, FB);
            let (dst, dcfg, mut dw) = walk(&mut rnd, FB + DST);
            let words = dw.total().div_ceil(4) as u32;
            let dcnt = match rnd() % 4 {
                0 => words,
                1 => 1 + rnd() as u32 % words,
                _ => words + 1 + rnd() as u32 % 9,
            };
            let ctl = crc::CTL_BLKEN | mode << 4 | (rnd() as u32 & 0xf << 16);
            for (off, v) in [
                (crc::STAT, 0x12),
                (crc::POLY, rnd() as u32),
                (crc::DCNT, dcnt),
                (crc::DCNTRLD, if rnd() % 3 == 0 { 5 } else { 0 }),
                (crc::FILLVAL, rnd() as u32),
                (crc::CTL, ctl),
            ] {
                w32(b, crcr(1, off), v);
                e.write(off, v);
            }
            for (ch, regs, cfg) in [(21, dst, dcfg | 2), (20, src, scfg)] {
                for (off, v) in regs {
                    w32(b, reg(ch, off), v);
                }
                if ch == 21 || !fill {
                    w32(b, reg(ch, CFG), cfg);
                }
            }
            if !fill {
                let mut data = Vec::new();
                while !sw.done() {
                    data.push(mem[(sw.next() - FB) as usize]);
                }
                fifo.extend(e.input_bytes(&data));
            }
            while !dw.done() {
                if fifo.is_empty() {
                    match e.fill_word() {
                        Some(w) => fifo.extend(w.to_le_bytes()),
                        None => break,
                    }
                }
                mem[(dw.next() - FB) as usize] = fifo.pop_front().unwrap();
            }
            let what = format!("round {round} ctl {ctl:08x} dcnt {dcnt} of {words}");
            assert!(b.memory(FB, SIZE).unwrap() == mem, "{what}: memory");
            for off in [crc::DCNT, crc::STAT, crc::RESULT_CUR, crc::RESULT_FIN] {
                assert_eq!(Some(r32(b, crcr(1, off))), e.read(off), "{what}: {off:x}");
            }
            let t = b.timeline().now() + 20_000;
            run_events(b, t);
            let runs = |b: &mut bus::SystemBus, ch| r32(b, reg(ch, STAT)) & 0x700 != 0;
            assert_eq!(runs(b, 21), !dw.done(), "{what}: DMA21");
            assert_eq!(runs(b, 20), !fill && e.holds_stream(), "{what}: DMA20");
            stuck += u32::from(!dw.done());
            odd += u32::from(fill && !fifo.is_empty());
            // both channels and the engine off; what the FIFO holds goes to the next stream
            w32(b, reg(21, CFG), 0);
            w32(b, reg(20, CFG), 0);
            if e.holds_stream() {
                e.take_held();
            }
            w32(b, crcr(1, crc::CTL), 0);
            e.write(crc::CTL, 0);
        }
        assert!(stuck > 100 && odd > 100, "{stuck} {odd}");
    }

    /// The white fill of the OS's routine at `0x8c0c9100` / `display_fill_gram` (CRC1 fill mode
    /// feeding DMA21, no interrupt; the poll for DMA21 RUN = 0 with its 1 ms re-tests), and
    /// `display_fill`'s framebuffer clear (CRC0 fill feeding DMA19 in the 2-D pattern, polled to
    /// its end).
    #[test]
    fn fills_through_crc1_and_crc0() {
        let mut rig = display_rig();
        set_up_panel(&mut rig);
        let b = &mut rig.b;
        // the visible window, as display_init has it before the fill
        bitbang::cs(b, true);
        bitbang::cmd(b, 0x2a);
        for p in [0x00, 49, 0x01, 0x0e] {
            bitbang::param(b, p);
        }
        poll_until(b, reg(21, STAT), 0x700, 0, 1);
        bus_to_gpio(b, true);
        bitbang::cmd(b, 0x2c);
        bus_to_gpio(b, false);
        let pixels = 222 * 480u32;
        let c = r32(b, reg(20, CFG));
        w32(b, reg(20, CFG), c & !1);
        w32(b, crcr(1, crc::CTL), 0);
        w32(b, crcr(1, crc::STAT), 0x12);
        w32(b, crcr(1, crc::DCNT), pixels / 2);
        w32(b, crcr(1, crc::DCNTRLD), 0);
        w32(b, crcr(1, crc::FILLVAL), 0xffff_ffff);
        w32(b, crcr(1, crc::CTL), 0x20);
        let c = r32(b, crcr(1, crc::CTL));
        w32(b, crcr(1, crc::CTL), c | 1);
        w32(b, reg(21, ADDRSTART), BANK0);
        w32(b, reg(21, XMOD), 0);
        w32(b, reg(21, XCNT), pixels * 2);
        w32(b, reg(21, YCNT), 0);
        w32(b, reg(21, CFG), 0x27);
        poll_until_step(b, reg(21, STAT), 0x700, 0, 3, 1_000_000);
        assert_eq!(
            model_lines(&rig.log),
            ["dma21 w70000000+34080", "dma21 done"],
            "no interrupt asked"
        );
        let f = rig.panel.frame();
        assert!(f.visible().iter().all(|&p| p == 0xffff));
        assert_eq!(f.pixel(271, 0), 0, "outside the fill window");
        // display_fill: CRC0 fill -> DMA19, 2-D like the frame source
        let b = &mut rig.b;
        b.load(FB, &vec![0x11u8; 0x3c000]).unwrap();
        w32(b, crcr(0, crc::STAT), 0x12);
        w32(b, crcr(0, crc::DCNT), 0xd200);
        w32(b, crcr(0, crc::DCNTRLD), 0);
        w32(b, crcr(0, crc::FILLVAL), 0x0841_0841);
        w32(b, crcr(0, crc::CTL), 0x21);
        w32(b, reg(19, ADDRSTART), FB);
        w32(b, reg(19, XCNT), 0x1c);
        w32(b, reg(19, XMOD), 0x10);
        w32(b, reg(19, YCNT), 0x1e0);
        w32(b, reg(19, YMOD), 0x50);
        // EN, WNR, SYNC, PSIZE 2, MSIZE 16 bytes, TWOD, Y-count interrupt (SID 57, masked here)
        w32(b, reg(19, CFG), 0x0420_0427);
        poll_until(b, reg(19, STAT), 0x700, 0, 30);
        let m = b.memory(FB, 0x3c000).unwrap();
        for r in [0usize, 1, 240, 479] {
            let row = &m[r * 512..(r + 1) * 512];
            assert!(row[..448].chunks(2).all(|p| p == [0x41, 0x08]), "row {r}");
            assert!(
                row[448..].iter().all(|&x| x == 0x11),
                "row {r} tail untouched"
            );
        }
        // snapshot round trip with a stream in flight
        w32(b, reg(21, ADDRSTART), BANK0);
        w32(b, reg(21, XCNT), 16);
        w32(b, reg(21, CFG), 0x27);
        let id = rig.ids.mdma;
        let mut s = Vec::new();
        rig.b.device(id).snapshot(&mut s).unwrap();
        let mut m2 = Mdma::new(DeviceId(0));
        m2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        m2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        // a stopped destination drops its pending bytes
        w32(&mut rig.b, reg(21, CFG), 0);
        assert_eq!(r32(&mut rig.b, reg(21, STAT)) & 0x700, 0);
        assert!(rig.b.read(BANK0, Width::B1).is_ok());
    }

    /// [`mdma0_rig`] under the unit's rules (`Dma::set_mdma0_hardware`, the hardware `STAT`),
    /// sources 54 and 55 with `SEN` set (as case-mdma0's `sec` block), 1 KiB of a pattern at
    /// `FB`; returns the rig and the DMA's id.
    fn mdma0_hw_rig() -> (DisplayRig, DeviceId) {
        let mut rig = display_rig();
        let mut d = crate::dma::Dma::with_default_clock(DeviceId(0));
        d.set_mdma0(rig.ids.mdma);
        d.set_mdma0_hardware(true);
        d.set_sid(16, DMA16_SID);
        d.set_sid(17, DMA17_SID);
        let id = add(&mut rig.b, d);
        let b = &mut rig.b;
        for sid in [DMA16_SID, DMA17_SID] {
            w32(b, sec::SCTL0 + 8 * sid, sec::SCTL_SEN);
        }
        let data: Vec<u8> = (0..0x2000u32).map(|i| (i % 253) as u8).collect();
        b.load(FB, &data).unwrap();
        rig.log.borrow_mut().clear();
        (rig, id)
    }

    /// One side of MDMA0, register mode 1-D: `n` elements of `size` (log2) from `addr`.
    fn mdma0_side(b: &mut bus::SystemBus, ch: u8, addr: u32, n: u32, size: u32) {
        let r = |o| crate::dma::reg(ch, o);
        w32(b, r(ADDRSTART), addr);
        w32(b, r(XCNT), n);
        w32(b, r(XMOD), 1 << size);
        w32(b, r(YCNT), 1);
        w32(b, r(YMOD), 0);
    }

    const SSTAT54: u32 = sec::SCTL0 + 8 * DMA16_SID + 4;
    const SSTAT55: u32 = sec::SCTL0 + 8 * DMA17_SID + 4;

    /// A unit's case-mdma0 M1 and M5: the destination enabled first waits (`STAT` 6200) and its
    /// enable pends the source's SEC source; with the source the stream runs (destination
    /// FIFOFILL 7, source 1) and completes after the unit's time (348 cycles and 39.5 an
    /// element: 10,460 for 256 four-byte words); then both idle, the destination with IRQDONE
    /// and its source pending, the addresses one past the last element.
    #[test]
    fn mdma0_under_the_units_rules_takes_its_elements_time() {
        for (n, size, cycles) in [(256u32, 2u32, 10_460u64), (511, 3, 20_533)] {
            let (mut rig, _) = mdma0_hw_rig();
            let b = &mut rig.b;
            let dst = FB + 0x1_0000;
            mdma0_side(b, 16, FB, n, size);
            mdma0_side(b, 17, dst, n, size);
            w32(b, crate::dma::reg(17, CFG), 0x0010_0003 | (size << 8));
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x6200);
            assert_eq!(r32(b, SSTAT54), sec::SSTAT_PND, "the source's data request");
            w32(b, crate::dma::reg(16, CFG), 1 | (size << 8));
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x7_6200);
            assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x1_6200);
            let t0 = b.timeline().now();
            let ns = crate::util::cycles_ns(cycles, DEFAULT_CCLK_HZ);
            run_events(b, t0 + ns - 10);
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x7_6200, "{n}: running");
            assert_eq!(r32(b, dst), 0, "{n}: nothing written yet");
            run_events(b, t0 + ns + 10);
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x6001, "{n}: done");
            assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x6000);
            assert_eq!(r32(b, SSTAT55), sec::SSTAT_PND);
            let bytes = n << size;
            for k in (0..bytes).step_by(4) {
                assert_eq!(r32(b, dst + k), r32(b, FB + k), "{n}: word {k:x}");
            }
            assert_eq!(r32(b, dst + bytes), 0, "{n}: nothing past the copy");
            assert_eq!(r32(b, crate::dma::reg(17, ADDR_CUR)), dst + bytes);
            assert_eq!(r32(b, crate::dma::reg(16, ADDR_CUR)), FB + bytes);
            assert_eq!(r32(b, crate::dma::reg(17, crate::dma::XCNT_CUR)), 0);
        }
    }

    /// A unit's M11: the source enabled first fills its FIFO and waits (`STAT` 76200, no
    /// completion alone); the destination's start runs the stream.
    #[test]
    fn mdma0_source_first_waits_for_its_destination() {
        let (mut rig, _) = mdma0_hw_rig();
        let b = &mut rig.b;
        let dst = FB + 0x1_0000;
        mdma0_side(b, 16, FB, 256, 2);
        mdma0_side(b, 17, dst, 256, 2);
        w32(b, crate::dma::reg(16, CFG), 0x221);
        let t0 = b.timeline().now();
        run_events(b, t0 + 1_000_000);
        assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x7_6200);
        assert_eq!(
            r32(b, SSTAT54),
            0,
            "no request: the destination is not enabled"
        );
        w32(b, crate::dma::reg(17, CFG), 0x0010_0223);
        assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x1_6200);
        run_events(b, t0 + 2_000_000);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x6001);
        assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x6000);
        assert_eq!(r32(b, dst + 0x3fc), r32(b, FB + 0x3fc));
    }

    /// A unit's M6: the destination stopped mid-stream stops the copy where it is (`STAT`
    /// 36000, no IRQDONE, the last word unwritten; `ADDR_CUR`/`XCNT_CUR` at the next element);
    /// the source, still enabled, holds a full FIFO and keeps it after its own stop (76000).
    /// A snapshot taken mid-stream restores a board that completes the same.
    #[test]
    fn mdma0_stopped_mid_stream_keeps_what_moved() {
        let (mut rig, _) = mdma0_hw_rig();
        let b = &mut rig.b;
        let dst = FB + 0x1_0000;
        mdma0_side(b, 16, FB, 511, 2);
        mdma0_side(b, 17, dst, 511, 2);
        w32(b, crate::dma::reg(17, CFG), 0x0010_0223);
        w32(b, crate::dma::reg(16, CFG), 0x221);
        let t0 = b.timeline().now();
        // 2,000 cycles in: (2000 - 348) / 39.5 = 41 whole elements
        run_events(b, t0 + crate::util::cycles_ns(2000, DEFAULT_CCLK_HZ));
        w32(b, crate::dma::reg(17, CFG), 2);
        w32(b, crate::dma::reg(16, CFG), 0);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x3_6000);
        assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x7_6000);
        assert_eq!(r32(b, crate::dma::reg(17, ADDR_CUR)), dst + 41 * 4);
        assert_eq!(r32(b, crate::dma::reg(17, crate::dma::XCNT_CUR)), 511 - 41);
        assert_eq!(r32(b, dst + 40 * 4), r32(b, FB + 40 * 4));
        assert_eq!(r32(b, dst + 41 * 4), 0);
        run_events(b, t0 + 1_000_000);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x3_6000, "no completion");
        assert_eq!(r32(b, dst + 510 * 4), 0);
        assert_eq!(r32(b, SSTAT55), 0);
    }

    /// A unit's M9 and M10: a destination start address not aligned to its 4-byte elements
    /// (ERRC 2) and INT on Y count in 1-D mode (ERRC 0) flag IRQERR, nothing moves, the source
    /// waits with a full FIFO; a write of 1 to IRQERR clears an alignment error, ERRC with it,
    /// and leaves a configuration error while the channel is enabled.
    #[test]
    fn mdma0_errors_stop_the_destination() {
        for (addr, cfg, stat, after) in [
            (FB + 0x1_0002, 0x0010_0223u32, 0x6022u32, 0x6000u32),
            (FB + 0x1_0000, 0x0020_0223, 0x6002, 0x6002),
        ] {
            let (mut rig, _) = mdma0_hw_rig();
            let b = &mut rig.b;
            mdma0_side(b, 16, FB, 64, 2);
            mdma0_side(b, 17, addr, 64, 2);
            w32(b, crate::dma::reg(17, CFG), cfg);
            w32(b, crate::dma::reg(16, CFG), 0x221);
            let t0 = b.timeline().now();
            run_events(b, t0 + 1_000_000);
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), stat);
            assert_eq!(r32(b, crate::dma::reg(16, STAT)), 0x7_6200);
            assert_eq!(r32(b, SSTAT55), 0, "an error raises no done source");
            assert_eq!(r32(b, FB + 0x1_0000), 0, "nothing moved");
            assert_eq!(r32(b, FB + 0x1_0004), 0);
            w32(b, crate::dma::reg(17, STAT), 2);
            assert_eq!(r32(b, crate::dma::reg(17, STAT)), after);
        }
    }

    /// The descriptor modes (HRM Tables 19-14/19-15; not measured on a unit): a list from
    /// `DSCPTR_NXT` (NDSIZE 4: NXT, ADDR, CFG, XCNT, XMOD) and an array from `DSCPTR_CUR` (NDSIZE
    /// 3) load their registers, leave `DSCPTR_CUR` past the words read, and run the fetched
    /// unit as register mode would.
    #[test]
    fn mdma0_descriptor_list_and_array_load_their_registers() {
        let (mut rig, _) = mdma0_hw_rig();
        let b = &mut rig.b;
        let desc = FB + 0x2_0000;
        let dst = FB + 0x1_0000;
        // the source's list at desc, the destination's array at desc + 0x40
        for (k, w) in [desc, FB + 0x100, 0x221, 64, 4].iter().enumerate() {
            w32(b, desc + 4 * k as u32, *w);
        }
        for (k, w) in [dst + 0x400, 0x0010_0223, 64, 4].iter().enumerate() {
            w32(b, desc + 0x40 + 4 * k as u32, *w);
        }
        w32(b, crate::dma::reg(16, crate::dma::DSCPTR_NXT), desc);
        w32(b, crate::dma::reg(17, crate::dma::DSCPTR_CUR), desc + 0x40);
        w32(b, crate::dma::reg(17, CFG), 0x0003_5223);
        assert_eq!(
            r32(b, crate::dma::reg(17, crate::dma::DSCPTR_CUR)),
            desc + 0x50
        );
        assert_eq!(r32(b, crate::dma::reg(17, ADDRSTART)), dst + 0x400);
        assert_eq!(r32(b, crate::dma::reg(17, CFG)), 0x0010_0223);
        w32(b, crate::dma::reg(16, CFG), 0x0004_4221);
        assert_eq!(
            r32(b, crate::dma::reg(16, crate::dma::DSCPTR_CUR)),
            desc + 0x14
        );
        assert_eq!(r32(b, crate::dma::reg(16, crate::dma::DSCPTR_NXT)), desc);
        assert_eq!(r32(b, crate::dma::reg(16, CFG)), 0x221);
        let t0 = b.timeline().now();
        run_events(b, t0 + 1_000_000);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x6001);
        assert_eq!(r32(b, dst + 0x400), r32(b, FB + 0x100));
        assert_eq!(r32(b, dst + 0x4fc), r32(b, FB + 0x1fc));
        assert_eq!(r32(b, dst + 0x500), 0);
    }

    /// A board snapshot taken mid-stream (`DMA2`) restores one whose stream completes at the
    /// same time with the same bytes; a board that never streamed under the unit's rules keeps
    /// `DMA1`.
    #[test]
    fn mdma0_stream_survives_a_snapshot() {
        let (mut rig, id) = mdma0_hw_rig();
        let mut v = Vec::new();
        rig.b.device(id).snapshot(&mut v).unwrap();
        assert_eq!(&v[..4], b"DMA1");
        let b = &mut rig.b;
        let dst = FB + 0x1_0000;
        mdma0_side(b, 16, FB, 256, 2);
        mdma0_side(b, 17, dst, 256, 2);
        w32(b, crate::dma::reg(17, CFG), 0x0010_0223);
        w32(b, crate::dma::reg(16, CFG), 0x221);
        let t0 = b.timeline().now();
        run_events(b, t0 + 5_000);
        let mut v = Vec::new();
        b.device(id).snapshot(&mut v).unwrap();
        assert_eq!(&v[..4], b"DMA2");
        let mut d = crate::dma::Dma::with_default_clock(DeviceId(0));
        d.set_mdma0_hardware(true);
        d.restore(&mut v.as_slice()).unwrap();
        let mut again = Vec::new();
        d.snapshot(&mut again).unwrap();
        assert_eq!(v, again);
        // the restored model in place of the running one: the same completion
        b.device_mut(id).restore(&mut v.as_slice()).unwrap();
        run_events(b, t0 + crate::util::cycles_ns(10_460, DEFAULT_CCLK_HZ) - 10);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x7_6200);
        run_events(b, t0 + crate::util::cycles_ns(10_460, DEFAULT_CCLK_HZ) + 10);
        assert_eq!(r32(b, crate::dma::reg(17, STAT)), 0x6001);
        assert_eq!(r32(b, dst + 0x3fc), r32(b, FB + 0x3fc));
    }
}
