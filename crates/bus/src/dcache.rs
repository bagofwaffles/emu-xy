//! The data cache's contents and a coherency checker, per chip (`docs/board.md`, "Data cache
//! contents and coherency").
//!
//! The core decodes cacheability and reports its accesses ([`cpu_api::dcache`]); this model keeps
//! the lines. Geometry from PRM ch. 7 ("L1 Data Cache", pp. 7-8 to 7-11) and the unit's sweeps: a
//! block is 16 KB, 2-way, 256 sets of 32-byte lines; two blocks when `L1DM_DCTL.CFG` gives both
//! (the core says which block an access selects). Replacement takes an invalid way first, then
//! round-robin ("ways are iteratively cycled through", p. 7-44); LRU and a seeded random choice
//! are selectable to shake out order-dependent faults. Write-back pages allocate on a write miss
//! and write the line back only on replacement, `FLUSH` and `FLUSHINV`; write-through pages update
//! a present line and memory and do not allocate on a write miss (p. 7-42). `PREFETCH` allocates
//! (p. 7-12). A change of `L1DM_DCTL.CFG` or `DCBS` re-initialises every line invalid (p. 7-12,
//! "Data Cache Invalidation"): dirty lines are dropped, not written (configurable).
//!
//! **Where the bytes live.** With `contents` on, the bus's RAM is what the core sees: memory
//! where no line is present, and the cache's copy where one is. Each present line keeps the bytes
//! *memory* holds under it. A DMA ([`crate::DeviceCtx::ram_read`] and `ram_write`) reads and writes
//! memory: under a present line that is the line's memory copy, elsewhere the bus's RAM. A dirty
//! line written back copies nothing (the RAM already holds the cache's bytes, which become
//! memory's); a clean line leaving the cache puts memory's bytes back into the RAM. So a missing
//! flush or invalidate around a DMA corrupts what the program sees the way it does on the chip.
//! The core's accesses through host pointers and the translator's inline paths keep working
//! unchanged on the RAM; only accesses that bypass the cache to a present line are served here.
//!
//! A debugger's write ([`cpu_api::Bus::write_untraced`]) goes to memory and to a present line
//! alike, so neither a write-back, an invalidation nor a DMA can bring the old bytes back.
//!
//! With `contents` off and `check` on, the RAM stays coherent memory (the emulator's behaviour
//! without the model) and each present line keeps the bytes *the cache* would hold instead, so
//! the checker can tell what a program would have read or written back.
//!
//! **The checker** records, with the core's pc, the line's fill, store and last access, and the
//! DMA (device and channel):
//! - `dma_write_under_line` (a): a DMA wrote memory under a valid line;
//! - `stale_read` (a, consumed): the core read such bytes from the line before invalidating it;
//! - `dma_read_dirty` (b): a DMA read memory under bytes a dirty line holds;
//! - `clobber` (c): a dirty line written back over bytes a DMA wrote since it was filled;
//! - `lost_dirty`: a dirty line dropped by a cache reconfiguration;
//! - `bypass_read_dirty` / `bypass_store_under_line`: an uncached or bypassing access meets a line.
//!
//! A finding is *real* when the bytes involved differ (the program consumed or wrote back wrong
//! data); the rest are hazards. Counts are kept per site; the first findings of each class in
//! full. The line's bits follow the newest writer of each byte: a core store clears the byte's
//! DMA mark, a DMA write its stored mark. The two chips of the OP-XY have their own memories
//! (each its own bus), so no line can see the other core's stores or DMA: there is no cross-core
//! class.

use crate::system::Memories;
use cpu_api::dcache::{DcacheAnswer, DcacheMode, DcacheOp};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::BusFault;
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// Bytes per line.
pub const LINE_BYTES: u32 = 32;
/// Sets per block.
pub const SETS: usize = 256;
/// Ways per set.
pub const WAYS: usize = 2;
/// Cache blocks (A, B).
pub const BLOCKS: usize = 2;
/// No line / no channel.
const NONE: u32 = u32::MAX;
/// The channel of a source that has none.
pub const NO_CHANNEL: u32 = u32::MAX;

/// Which way a full set gives up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Policy {
    /// The way after the last one replaced (PRM p. 7-44).
    #[default]
    RoundRobin,
    /// The way used less recently.
    Lru,
    /// A way from a seeded generator.
    Random,
}

/// What a reconfiguration (`L1DM_DCTL.CFG` or `DCBS` changed) does with dirty lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OnReconfig {
    /// Drop them (PRM p. 7-12: the lines are re-initialised invalid; no write-back is described).
    #[default]
    Drop,
    /// Write them back first.
    WriteBack,
}

/// The model's configuration (the board's `[dcache]` table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DcacheConfig {
    /// The core sees the cache's contents; DMA sees memory.
    pub contents: bool,
    /// Record findings.
    pub check: bool,
    pub policy: Policy,
    /// The seed of [`Policy::Random`].
    pub seed: u64,
    pub on_reconfig: OnReconfig,
    /// Stop at the first real finding of a consuming class ([`DcacheModel::stop`]).
    pub stop: bool,
    /// Findings kept in full per class.
    pub log_limit: usize,
}

impl Default for DcacheConfig {
    fn default() -> Self {
        DcacheConfig {
            contents: false,
            check: false,
            policy: Policy::RoundRobin,
            seed: 1,
            on_reconfig: OnReconfig::Drop,
            stop: false,
            log_limit: 100,
        }
    }
}

impl DcacheConfig {
    /// Whether the model runs at all.
    pub fn on(&self) -> bool {
        self.contents || self.check
    }
}

/// Who touched memory behind a line: a device (its id on the bus) and, for a multi-channel
/// engine, the channel; or the core itself, bypassing the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Source {
    pub dev: u16,
    pub channel: u32,
}

impl Source {
    /// The core, with an uncached or bypassing store.
    pub const CORE: Source = Source {
        dev: u16::MAX,
        channel: NO_CHANNEL,
    };
}

/// A kind of finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    DmaWriteUnderLine,
    StaleRead,
    DmaReadDirty,
    Clobber,
    LostDirty,
    BypassReadDirty,
    BypassStoreUnderLine,
}

impl Class {
    pub const ALL: [Class; 7] = [
        Class::DmaWriteUnderLine,
        Class::StaleRead,
        Class::DmaReadDirty,
        Class::Clobber,
        Class::LostDirty,
        Class::BypassReadDirty,
        Class::BypassStoreUnderLine,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Class::DmaWriteUnderLine => "dma_write_under_line",
            Class::StaleRead => "stale_read",
            Class::DmaReadDirty => "dma_read_dirty",
            Class::Clobber => "clobber",
            Class::LostDirty => "lost_dirty",
            Class::BypassReadDirty => "bypass_read_dirty",
            Class::BypassStoreUnderLine => "bypass_store_under_line",
        }
    }

    /// A class whose real findings are corruption that happened (the stop option's classes).
    pub fn corrupts(self) -> bool {
        !matches!(self, Class::DmaWriteUnderLine | Class::BypassStoreUnderLine)
    }
}

/// One finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub class: Class,
    /// The bytes involved differ: wrong data was consumed or written.
    pub real: bool,
    /// Guest time, ns.
    pub ns: u64,
    /// The core's instruction: the access, the flush, or the access that evicted; for a
    /// finding a DMA raised, the core's last access to the line.
    pub pc: u32,
    /// The instruction that filled the line, and the last that stored into it (0: none).
    pub fill_pc: u32,
    pub store_pc: u32,
    /// The first byte and the byte count involved, and how many of them differ.
    pub addr: u32,
    pub len: u32,
    pub differ: u32,
    /// The DMA involved: for a stale read or a clobber, the last one that wrote under the line.
    pub source: Option<Source>,
    pub source_ns: u64,
}

impl Finding {
    fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(self.class as u8)?;
        w.put_u8(u8::from(self.real))?;
        w.put_u64(self.ns)?;
        for v in [
            self.pc,
            self.fill_pc,
            self.store_pc,
            self.addr,
            self.len,
            self.differ,
        ] {
            w.put_u32(v)?;
        }
        w.put_u8(u8::from(self.source.is_some()))?;
        let s = self.source.unwrap_or(Source::CORE);
        w.put_u16(s.dev)?;
        w.put_u32(s.channel)?;
        w.put_u64(self.source_ns)
    }

    fn read_from(r: &mut dyn Read) -> std::io::Result<Finding> {
        let class = *Class::ALL
            .get(usize::from(r.get_u8()?))
            .ok_or_else(|| invalid("dcache: finding class"))?;
        Ok(Finding {
            class,
            real: r.get_u8()? != 0,
            ns: r.get_u64()?,
            pc: r.get_u32()?,
            fill_pc: r.get_u32()?,
            store_pc: r.get_u32()?,
            addr: r.get_u32()?,
            len: r.get_u32()?,
            differ: r.get_u32()?,
            source: {
                let some = r.get_u8()? != 0;
                let s = Source {
                    dev: r.get_u16()?,
                    channel: r.get_u32()?,
                };
                some.then_some(s)
            },
            source_ns: r.get_u64()?,
        })
    }
}

/// A finding's site, the key of the counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub class: Class,
    pub real: bool,
    pub pc: u32,
    pub source: Option<Source>,
}

/// A site's count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiteCount {
    pub count: u64,
    pub first_ns: u64,
    pub first_addr: u32,
    pub last_addr: u32,
}

/// Counters (observation, not state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub loads: u64,
    pub stores: u64,
    pub hits: u64,
    pub misses: u64,
    pub fills: u64,
    pub write_backs: u64,
    pub invalidations: u64,
    pub flushes: u64,
    pub served: u64,
    pub dma_reads: u64,
    pub dma_writes: u64,
    pub dma_bytes_under_lines: u64,
    pub reconfigs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    /// `addr >> 5`, or `NONE`.
    line: u32,
    dirty: bool,
    /// Memory's bytes under the line (`contents`), or the cache's (check only).
    other: [u8; 32],
    /// Bytes memory got from elsewhere (a DMA, an uncached store) since the line was filled or
    /// last written back, and the core has not stored since: the line's copy of them is stale.
    dma: u32,
    /// Bytes the core stored into the line since it was filled or last written back, and
    /// nothing wrote to memory since: memory's copy of them is stale.
    stored: u32,
    src: Source,
    src_ns: u64,
    fill_pc: u32,
    touch_pc: u32,
    store_pc: u32,
}

impl Line {
    const EMPTY: Line = Line {
        line: NONE,
        dirty: false,
        other: [0; 32],
        dma: 0,
        stored: 0,
        src: Source::CORE,
        src_ns: 0,
        fill_pc: 0,
        touch_pc: 0,
        store_pc: 0,
    };
}

/// The bits of bytes `off..off + n` of a line.
fn mask(off: u32, n: u32) -> u32 {
    if n >= 32 {
        u32::MAX
    } else {
        ((1u32 << n) - 1) << off
    }
}

/// The generator's first state for `seed`: splitmix64's output function, a bijection, so that
/// every seed gives its own sequence (xorshift's state may be anything but 0).
fn generator(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    if x == 0 {
        0x9e37_79b9_7f4a_7c15
    } else {
        x
    }
}

/// One chip's data cache.
pub struct DcacheModel {
    cfg: DcacheConfig,
    lines: Vec<Line>,
    /// Round-robin next way, and most recently used way, per block and set.
    next: Vec<u8>,
    mru: Vec<u8>,
    rng: u64,
    dctl: u32,
    stats: Stats,
    sites: BTreeMap<Site, SiteCount>,
    log: Vec<Finding>,
    logged: BTreeMap<Class, usize>,
    stop: Option<Finding>,
}

impl DcacheModel {
    pub fn new(cfg: DcacheConfig) -> DcacheModel {
        let rng = generator(cfg.seed);
        DcacheModel {
            cfg,
            lines: vec![Line::EMPTY; BLOCKS * SETS * WAYS],
            next: vec![0; BLOCKS * SETS],
            mru: vec![0; BLOCKS * SETS],
            rng,
            dctl: 0,
            stats: Stats::default(),
            sites: BTreeMap::new(),
            log: Vec::new(),
            logged: BTreeMap::new(),
            stop: None,
        }
    }

    pub fn config(&self) -> &DcacheConfig {
        &self.cfg
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The counts per site.
    pub fn sites(&self) -> &BTreeMap<Site, SiteCount> {
        &self.sites
    }

    /// The findings kept in full, in order.
    pub fn findings(&self) -> &[Finding] {
        &self.log
    }

    /// The first real finding of a corrupting class, with `stop` configured.
    pub fn stop(&self) -> Option<&Finding> {
        self.stop.as_ref()
    }

    /// Whether the line holding `addr` is present, and dirty.
    pub fn line_state(&self, addr: u32) -> Option<bool> {
        self.find(addr >> 5).map(|i| self.lines[i].dirty)
    }

    fn find(&self, l: u32) -> Option<usize> {
        let set = l as usize % SETS;
        for b in 0..BLOCKS {
            let base = (b * SETS + set) * WAYS;
            for w in 0..WAYS {
                if self.lines[base + w].line == l {
                    return Some(base + w);
                }
            }
        }
        None
    }

    fn line_bytes(mem: &Memories, l: u32) -> [u8; 32] {
        let mut b = [0u8; 32];
        let _ = mem.read_bytes(l << 5, &mut b);
        b
    }

    /// The cache's and memory's bytes of line `i`.
    fn views(&self, mem: &Memories, i: usize) -> ([u8; 32], [u8; 32]) {
        let ram = Self::line_bytes(mem, self.lines[i].line);
        if self.cfg.contents {
            (ram, self.lines[i].other)
        } else {
            (self.lines[i].other, ram)
        }
    }

    fn differ(a: &[u8; 32], b: &[u8; 32], m: u32) -> u32 {
        (0..32)
            .filter(|&k| m & (1 << k) != 0 && a[k] != b[k])
            .count() as u32
    }

    fn record(&mut self, f: Finding) {
        if !self.cfg.check {
            return;
        }
        let site = Site {
            class: f.class,
            real: f.real,
            pc: f.pc,
            source: f.source,
        };
        let c = self.sites.entry(site).or_insert(SiteCount {
            count: 0,
            first_ns: f.ns,
            first_addr: f.addr,
            last_addr: f.addr,
        });
        c.count += 1;
        c.last_addr = f.addr;
        if self.cfg.stop && f.real && f.class.corrupts() && self.stop.is_none() {
            self.stop = Some(f.clone());
        }
        let n = self.logged.entry(f.class).or_insert(0);
        if *n < self.cfg.log_limit || (f.real && *n < 4 * self.cfg.log_limit) {
            *n += 1;
            self.log.push(f);
        }
    }

    fn rand(&mut self) -> u64 {
        // xorshift64
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// A core access or cache operation (`cpu_api::Bus::dcache`).
    pub(crate) fn cpu(&mut self, mem: &mut Memories, op: &DcacheOp, ns: u64) -> DcacheAnswer {
        match *op {
            DcacheOp::Load {
                pc,
                addr,
                width,
                mode,
                end,
            } => self.access(mem, pc, addr, width, None, (mode, end), ns),
            DcacheOp::Store {
                pc,
                addr,
                width,
                value,
                mode,
                end,
            } => self.access(mem, pc, addr, width, Some(value), (mode, end), ns),
            DcacheOp::Flush { pc, addr } | DcacheOp::FlushInv { pc, addr } => {
                self.stats.flushes += 1;
                let keep = matches!(op, DcacheOp::Flush { .. });
                if let Some(i) = self.find(addr >> 5) {
                    self.evict(mem, i, pc, ns, keep);
                }
                DcacheAnswer::Normal
            }
            DcacheOp::Prefetch { pc, addr, mode } => {
                if let Some(b) = mode.block() {
                    if mem.is_ram(addr & !31, 32) && self.find(addr >> 5).is_none() {
                        let i = self.allocate(mem, b, addr >> 5, pc, ns);
                        // the newest line of its set, not the next victim (`Policy::Lru`)
                        self.touch(i, pc);
                    }
                }
                DcacheAnswer::Normal
            }
            DcacheOp::Control { pc, value } => {
                let old = std::mem::replace(&mut self.dctl, value);
                // CFG (3:2) and DCBS (4)
                if (old ^ value) & 0x1c != 0 && (old >> 2) & 3 != 0 {
                    self.reconfigure(mem, pc, ns);
                }
                DcacheAnswer::Normal
            }
        }
    }

    /// An access of `width` bytes. A misaligned one that crosses a line (the core makes it, PRM
    /// p. 7-35) is one access to each line; the answer is the whole access's.
    #[allow(clippy::too_many_arguments)]
    fn access(
        &mut self,
        mem: &mut Memories,
        pc: u32,
        addr: u32,
        width: u8,
        store: Option<u64>,
        (mode, end): (DcacheMode, DcacheMode),
        ns: u64,
    ) -> DcacheAnswer {
        let n = u32::from(width);
        if !mem.is_ram(addr, n as usize) {
            // a window, an MMR or a fault: not the cache's
            return DcacheAnswer::Normal;
        }
        let first = 32 - (addr & 31);
        if n <= first {
            return self.access_line(mem, pc, addr, n, store, mode, ns);
        }
        let parts = [(0, first, mode), (first, n - first, end)];
        let answers = parts.map(|(at, len, mode)| {
            let v = store.map(|v| v >> (8 * at));
            self.access_line(mem, pc, addr + at, len, v, mode, ns)
        });
        if answers == [DcacheAnswer::Normal; 2] {
            return DcacheAnswer::Normal;
        }
        // The bus took one part: the other part is made here, as the core would have made it.
        let mut b = store.unwrap_or(0).to_le_bytes();
        for ((at, len, _), answer) in parts.into_iter().zip(answers) {
            let part = &mut b[at as usize..(at + len) as usize];
            match answer {
                DcacheAnswer::Value(v) => part.copy_from_slice(&v.to_le_bytes()[..len as usize]),
                DcacheAnswer::Done => {}
                DcacheAnswer::Normal if store.is_some() => {
                    let _ = mem.write_bytes(addr + at, part);
                }
                DcacheAnswer::Normal => {
                    let _ = mem.read_bytes(addr + at, part);
                }
            }
        }
        match store {
            Some(_) => DcacheAnswer::Done,
            None => DcacheAnswer::Value(u64::from_le_bytes(b)),
        }
    }

    /// An access of `n` bytes of RAM within one line.
    #[allow(clippy::too_many_arguments)]
    fn access_line(
        &mut self,
        mem: &mut Memories,
        pc: u32,
        addr: u32,
        n: u32,
        store: Option<u64>,
        mode: DcacheMode,
        ns: u64,
    ) -> DcacheAnswer {
        let off = addr & 31;
        let l = addr >> 5;
        let m = mask(off, n);
        let Some(b) = mode.block() else {
            return self.bypass(mem, pc, addr, n, store, ns);
        };
        let wb = matches!(mode, DcacheMode::WriteBack(_));
        if store.is_some() {
            self.stats.stores += 1;
        } else {
            self.stats.loads += 1;
        }
        let mut i = self.find(l);
        if i.is_some() {
            self.stats.hits += 1;
        } else {
            self.stats.misses += 1;
            if store.is_none() || wb {
                i = Some(self.allocate(mem, b, l, pc, ns));
            }
        }
        let Some(i) = i else {
            return DcacheAnswer::Normal;
        };
        self.touch(i, pc);
        match store {
            None => {
                let stale = self.lines[i].dma & m;
                if stale != 0 {
                    let (cache, memory) = self.views(mem, i);
                    let line = &self.lines[i];
                    let differ = Self::differ(&cache, &memory, stale);
                    self.record(Finding {
                        class: Class::StaleRead,
                        real: differ > 0,
                        ns,
                        pc,
                        fill_pc: line.fill_pc,
                        store_pc: line.store_pc,
                        addr,
                        len: n,
                        differ,
                        source: Some(line.src),
                        source_ns: line.src_ns,
                    });
                }
            }
            Some(v) => {
                let bytes = v.to_le_bytes();
                let contents = self.cfg.contents;
                let line = &mut self.lines[i];
                // the core's bytes are the newest, in the line and (written through) in memory
                line.dma &= !m;
                if wb {
                    line.dirty = true;
                    line.store_pc = pc;
                    line.stored |= m;
                    if !contents {
                        line.other[off as usize..(off + n) as usize]
                            .copy_from_slice(&bytes[..n as usize]);
                    }
                } else {
                    // write-through: memory and the line both take the bytes
                    line.store_pc = pc;
                    line.other[off as usize..(off + n) as usize]
                        .copy_from_slice(&bytes[..n as usize]);
                    line.stored &= !m;
                }
            }
        }
        DcacheAnswer::Normal
    }

    /// An uncached or bypassing access: memory, past any line.
    fn bypass(
        &mut self,
        mem: &mut Memories,
        pc: u32,
        addr: u32,
        n: u32,
        store: Option<u64>,
        ns: u64,
    ) -> DcacheAnswer {
        let Some(i) = self.find(addr >> 5) else {
            return DcacheAnswer::Normal;
        };
        let off = (addr & 31) as usize;
        let m = mask(addr & 31, n);
        let contents = self.cfg.contents;
        match store {
            None => {
                if self.lines[i].dirty && self.lines[i].stored & m != 0 {
                    let (cache, memory) = self.views(mem, i);
                    let line = &self.lines[i];
                    let differ = if contents {
                        Self::differ(&cache, &memory, line.stored & m)
                    } else {
                        (line.stored & m).count_ones()
                    };
                    self.record(Finding {
                        class: Class::BypassReadDirty,
                        real: differ > 0,
                        ns,
                        pc,
                        fill_pc: line.fill_pc,
                        store_pc: line.store_pc,
                        addr,
                        len: n,
                        differ,
                        source: None,
                        source_ns: 0,
                    });
                }
                if !contents {
                    return DcacheAnswer::Normal;
                }
                self.stats.served += 1;
                let mut b = [0u8; 8];
                b[..n as usize].copy_from_slice(&self.lines[i].other[off..off + n as usize]);
                DcacheAnswer::Value(u64::from_le_bytes(b))
            }
            Some(v) => {
                let line = &mut self.lines[i];
                line.dma |= m;
                line.stored &= !m;
                line.src = Source::CORE;
                line.src_ns = ns;
                let f = Finding {
                    class: Class::BypassStoreUnderLine,
                    real: false,
                    ns,
                    pc,
                    fill_pc: line.fill_pc,
                    store_pc: line.store_pc,
                    addr,
                    len: n,
                    differ: 0,
                    source: None,
                    source_ns: 0,
                };
                let answer = if contents {
                    line.other[off..off + n as usize]
                        .copy_from_slice(&v.to_le_bytes()[..n as usize]);
                    self.stats.served += 1;
                    DcacheAnswer::Done
                } else {
                    DcacheAnswer::Normal
                };
                self.record(f);
                answer
            }
        }
    }

    fn touch(&mut self, i: usize, pc: u32) {
        self.lines[i].touch_pc = pc;
        self.mru[i / WAYS] = (i % WAYS) as u8;
    }

    /// Allocate line `l` in block `b`, evicting a victim; returns its slot.
    fn allocate(&mut self, mem: &mut Memories, b: u8, l: u32, pc: u32, ns: u64) -> usize {
        let set = usize::from(b) * SETS + l as usize % SETS;
        let base = set * WAYS;
        let way = match (0..WAYS).find(|&w| self.lines[base + w].line == NONE) {
            Some(w) => w,
            None => match self.cfg.policy {
                Policy::RoundRobin => {
                    let w = usize::from(self.next[set]) % WAYS;
                    self.next[set] = ((w + 1) % WAYS) as u8;
                    w
                }
                Policy::Lru => (usize::from(self.mru[set]) + 1) % WAYS,
                Policy::Random => (self.rand() % WAYS as u64) as usize,
            },
        };
        let i = base + way;
        if self.lines[i].line != NONE {
            self.evict(mem, i, pc, ns, false);
        }
        self.stats.fills += 1;
        self.lines[i] = Line {
            line: l,
            other: Self::line_bytes(mem, l),
            fill_pc: pc,
            touch_pc: pc,
            ..Line::EMPTY
        };
        i
    }

    /// Write line `i` back if dirty; with `keep` false, then invalidate it.
    fn evict(&mut self, mem: &mut Memories, i: usize, pc: u32, ns: u64, keep: bool) {
        let contents = self.cfg.contents;
        let l = self.lines[i].line;
        if self.lines[i].dirty {
            self.stats.write_backs += 1;
            let dma = self.lines[i].dma;
            if dma != 0 {
                let (cache, memory) = self.views(mem, i);
                let line = &self.lines[i];
                let differ = Self::differ(&cache, &memory, dma);
                self.record(Finding {
                    class: Class::Clobber,
                    real: differ > 0,
                    ns,
                    pc,
                    fill_pc: line.fill_pc,
                    store_pc: line.store_pc,
                    addr: (l << 5) + dma.trailing_zeros(),
                    len: dma.count_ones(),
                    differ,
                    source: Some(line.src),
                    source_ns: line.src_ns,
                });
            }
            let line = &mut self.lines[i];
            line.dirty = false;
            line.stored = 0;
            line.dma = 0;
            if keep {
                // memory now holds what the cache holds
                line.other = Self::line_bytes(mem, l);
            }
        } else if !keep && contents && self.lines[i].dma != 0 {
            // a clean line leaving: the core sees memory again
            let other = self.lines[i].other;
            let _ = mem.write_bytes(l << 5, &other);
        }
        if !keep {
            self.stats.invalidations += 1;
            self.lines[i] = Line::EMPTY;
        }
    }

    /// `L1DM_DCTL` changed the cache's configuration: every line re-initialised invalid.
    fn reconfigure(&mut self, mem: &mut Memories, pc: u32, ns: u64) {
        self.stats.reconfigs += 1;
        let contents = self.cfg.contents;
        let write_back = self.cfg.on_reconfig == OnReconfig::WriteBack;
        for i in 0..self.lines.len() {
            let l = self.lines[i].line;
            if l == NONE {
                continue;
            }
            if self.lines[i].dirty {
                let (cache, memory) = self.views(mem, i);
                let line = &self.lines[i];
                // only the core's stores are lost: bytes a DMA wrote since are memory's
                let differ = Self::differ(&cache, &memory, line.stored);
                self.record(Finding {
                    class: Class::LostDirty,
                    real: !write_back && differ > 0,
                    ns,
                    pc,
                    fill_pc: line.fill_pc,
                    store_pc: line.store_pc,
                    addr: l << 5,
                    len: line.stored.count_ones(),
                    differ,
                    source: None,
                    source_ns: 0,
                });
                if write_back {
                    self.lines[i].dirty = false;
                    self.lines[i].dma = 0;
                }
            }
            if contents && (self.lines[i].dirty || self.lines[i].dma != 0) {
                let other = self.lines[i].other;
                let _ = mem.write_bytes(l << 5, &other);
            }
            self.lines[i] = Line::EMPTY;
        }
    }

    /// Debug: with `contents`, a clean line no DMA wrote under holds what memory holds, so
    /// the RAM equals its memory copy; the first line that breaks this was written past the
    /// model. `EMU_XY_DCACHE_VERIFY=1` checks at every DMA access.
    fn verify(&self, mem: &Memories, at: &str) {
        for l in &self.lines {
            if l.line == NONE || l.dirty || l.dma != 0 {
                continue;
            }
            let ram = Self::line_bytes(mem, l.line);
            if ram != l.other {
                eprintln!(
                    "dcache verify ({at}): line {:08x} clean, RAM differs from memory: fill {:08x} touch {:08x} store {:08x}\n ram {:02x?}\n mem {:02x?}",
                    l.line << 5, l.fill_pc, l.touch_pc, l.store_pc, ram, l.other
                );
                std::process::abort();
            }
        }
    }

    fn verify_on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("EMU_XY_DCACHE_VERIFY").is_some())
    }

    /// A DMA's read of memory (`DeviceCtx::ram_read`).
    pub(crate) fn dma_read(
        &mut self,
        mem: &Memories,
        addr: u32,
        buf: &mut [u8],
        ns: u64,
        src: Source,
    ) -> Result<(), BusFault> {
        mem.read_bytes(addr, buf)?;
        if !mem.is_ram(addr, buf.len()) {
            return Ok(());
        }
        if self.cfg.contents && Self::verify_on() {
            self.verify(mem, "dma read");
        }
        self.stats.dma_reads += 1;
        let contents = self.cfg.contents;
        let mut first: Option<Finding> = None;
        let (mut bytes, mut differ, mut real) = (0u32, 0u32, false);
        let mut off = 0usize;
        while off < buf.len() {
            let a = addr.wrapping_add(off as u32);
            let lo = a & 31;
            let n = (32 - lo as usize).min(buf.len() - off);
            if let Some(i) = self.find(a >> 5) {
                let m = mask(lo, n as u32);
                if contents {
                    buf[off..off + n]
                        .copy_from_slice(&self.lines[i].other[lo as usize..lo as usize + n]);
                }
                let line = &self.lines[i];
                if line.dirty && line.stored & m != 0 {
                    let d = if contents {
                        let ram = Self::line_bytes(mem, line.line);
                        Self::differ(&ram, &line.other, line.stored & m)
                    } else {
                        (line.stored & m).count_ones()
                    };
                    bytes += n as u32;
                    differ += d;
                    real |= d > 0;
                    first.get_or_insert(Finding {
                        class: Class::DmaReadDirty,
                        real: false,
                        ns,
                        pc: line.touch_pc,
                        fill_pc: line.fill_pc,
                        store_pc: line.store_pc,
                        addr: a,
                        len: 0,
                        differ: 0,
                        source: Some(src),
                        source_ns: ns,
                    });
                }
            }
            off += n;
        }
        if let Some(mut f) = first {
            f.real = real;
            f.len = bytes;
            f.differ = differ;
            f.pc = f.store_pc;
            self.record(f);
        }
        Ok(())
    }

    /// A DMA's write of memory (`DeviceCtx::ram_write`).
    pub(crate) fn dma_write(
        &mut self,
        mem: &mut Memories,
        addr: u32,
        data: &[u8],
        ns: u64,
        src: Source,
    ) -> Result<(), BusFault> {
        if !mem.is_ram(addr, data.len()) {
            return mem.write_bytes(addr, data);
        }
        if self.cfg.contents && Self::verify_on() {
            self.verify(mem, "dma write");
        }
        self.stats.dma_writes += 1;
        let contents = self.cfg.contents;
        let mut first: Option<Finding> = None;
        let mut under = 0u32;
        // runs of bytes under no line go to the RAM in one write
        let mut run: Option<usize> = None;
        let mut off = 0usize;
        while off < data.len() {
            let a = addr.wrapping_add(off as u32);
            let lo = a & 31;
            let n = (32 - lo as usize).min(data.len() - off);
            match self.find(a >> 5) {
                None => {
                    run.get_or_insert(off);
                }
                Some(i) => {
                    if let Some(s) = run.take() {
                        mem.write_bytes(addr.wrapping_add(s as u32), &data[s..off])?;
                    }
                    if contents {
                        self.lines[i].other[lo as usize..lo as usize + n]
                            .copy_from_slice(&data[off..off + n]);
                    } else {
                        mem.write_bytes(a, &data[off..off + n])?;
                    }
                    let line = &mut self.lines[i];
                    line.dma |= mask(lo, n as u32);
                    // memory holds newer bytes than the core's store left in the line
                    line.stored &= !mask(lo, n as u32);
                    line.src = src;
                    line.src_ns = ns;
                    under += n as u32;
                    first.get_or_insert(Finding {
                        class: Class::DmaWriteUnderLine,
                        real: false,
                        ns,
                        pc: line.touch_pc,
                        fill_pc: line.fill_pc,
                        store_pc: line.store_pc,
                        addr: a,
                        len: 0,
                        differ: 0,
                        source: Some(src),
                        source_ns: ns,
                    });
                }
            }
            off += n;
        }
        if let Some(s) = run {
            mem.write_bytes(addr.wrapping_add(s as u32), &data[s..])?;
        }
        if let Some(mut f) = first {
            self.stats.dma_bytes_under_lines += u64::from(under);
            f.len = under;
            self.record(f);
        }
        Ok(())
    }

    /// A debugger's write of `data`, already in the RAM: the line's other copy takes it too, so
    /// cache and memory agree on these bytes.
    pub(crate) fn poke(&mut self, addr: u32, data: &[u8]) {
        for (k, &v) in data.iter().enumerate() {
            let a = addr.wrapping_add(k as u32);
            if let Some(i) = self.find(a >> 5) {
                let line = &mut self.lines[i];
                line.other[(a & 31) as usize] = v;
                line.dma &= !mask(a & 31, 1);
                line.stored &= !mask(a & 31, 1);
            }
        }
    }

    /// Drop every line as a reset does: the core sees memory again (contents), dirty data lost.
    pub(crate) fn reset(&mut self, mem: &mut Memories) {
        if self.cfg.contents {
            for i in 0..self.lines.len() {
                let l = self.lines[i].line;
                if l != NONE && (self.lines[i].dirty || self.lines[i].dma != 0) {
                    let other = self.lines[i].other;
                    let _ = mem.write_bytes(l << 5, &other);
                }
            }
        }
        self.lines.iter_mut().for_each(|l| *l = Line::EMPTY);
        self.next.iter_mut().for_each(|n| *n = 0);
        self.mru.iter_mut().for_each(|n| *n = 0);
        self.dctl = 0;
    }

    /// The state: lines, replacement, the generator, `L1DM_DCTL`, and the finding the run
    /// stopped at, so that going back to before it clears it. The log, the counts per site and the
    /// statistics are observation: they cover everything the run saw.
    pub fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"DCACHE2 ")?;
        w.put_u32(self.dctl)?;
        w.put_u64(self.rng)?;
        w.put_bytes(&self.next)?;
        w.put_bytes(&self.mru)?;
        let valid: Vec<usize> = (0..self.lines.len())
            .filter(|&i| self.lines[i].line != NONE)
            .collect();
        w.put_u32(valid.len() as u32)?;
        for i in valid {
            let l = &self.lines[i];
            w.put_u32(i as u32)?;
            w.put_u32(l.line)?;
            w.put_u8(u8::from(l.dirty))?;
            w.write_all(&l.other)?;
            w.put_u32(l.dma)?;
            w.put_u32(l.stored)?;
            w.put_u16(l.src.dev)?;
            w.put_u32(l.src.channel)?;
            w.put_u64(l.src_ns)?;
            w.put_u32(l.fill_pc)?;
            w.put_u32(l.touch_pc)?;
            w.put_u32(l.store_pc)?;
        }
        w.put_u8(u8::from(self.stop.is_some()))?;
        if let Some(f) = &self.stop {
            f.write_to(w)?;
        }
        Ok(())
    }

    pub fn read_from(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"DCACHE2 ", "dcache")?;
        self.dctl = r.get_u32()?;
        self.rng = r.get_u64()?;
        let next = r.get_bytes(self.next.len())?;
        let mru = r.get_bytes(self.mru.len())?;
        if next.len() != self.next.len() || mru.len() != self.mru.len() {
            return Err(invalid("dcache: replacement state"));
        }
        self.next = next;
        self.mru = mru;
        self.lines.iter_mut().for_each(|l| *l = Line::EMPTY);
        let n = r.get_u32()? as usize;
        if n > self.lines.len() {
            return Err(invalid("dcache: line count"));
        }
        for _ in 0..n {
            let i = r.get_u32()? as usize;
            if i >= self.lines.len() {
                return Err(invalid("dcache: slot"));
            }
            let line = r.get_u32()?;
            let dirty = r.get_u8()? != 0;
            let mut other = [0u8; 32];
            r.read_exact(&mut other)?;
            self.lines[i] = Line {
                line,
                dirty,
                other,
                dma: r.get_u32()?,
                stored: r.get_u32()?,
                src: Source {
                    dev: r.get_u16()?,
                    channel: r.get_u32()?,
                },
                src_ns: r.get_u64()?,
                fill_pc: r.get_u32()?,
                touch_pc: r.get_u32()?,
                store_pc: r.get_u32()?,
            };
        }
        self.stop = match r.get_u8()? {
            0 => None,
            _ => Some(Finding::read_from(r)?),
        };
        Ok(())
    }

    /// The findings as text: the counts per site, then the findings kept in full. `source`
    /// names a DMA source, `pc` an instruction (with its symbol when known).
    pub fn report(
        &self,
        core: &str,
        source: &dyn Fn(Source) -> String,
        pc: &dyn Fn(u32) -> String,
    ) -> String {
        let mut t = String::new();
        let s = &self.stats;
        t.push_str(&format!(
            "# {core}: {} loads {} stores ({} hits, {} misses), {} fills, {} write-backs, {} \
             invalidations, {} flushes, {} reconfigurations, {} served past the cache; DMA {} \
             reads {} writes, {} bytes written under lines\n",
            s.loads,
            s.stores,
            s.hits,
            s.misses,
            s.fills,
            s.write_backs,
            s.invalidations,
            s.flushes,
            s.reconfigs,
            s.served,
            s.dma_reads,
            s.dma_writes,
            s.dma_bytes_under_lines
        ));
        if let Some(f) = &self.stop {
            t.push_str(&format!("# stopped at: {}\n", line(core, f, source, pc)));
        }
        t.push_str(&format!(
            "# {core}: sites (class real count pc source first_ns addr)\n"
        ));
        for (site, c) in &self.sites {
            t.push_str(&format!(
                "{core} {} {} {} {} {} {} {:08x}..{:08x}\n",
                site.class.name(),
                if site.real { "real" } else { "hazard" },
                c.count,
                pc(site.pc),
                site.source.map_or("-".to_string(), source),
                c.first_ns,
                c.first_addr,
                c.last_addr
            ));
        }
        t.push_str(&format!("# {core}: findings\n"));
        for f in &self.log {
            t.push_str(&line(core, f, source, pc));
            t.push('\n');
        }
        t
    }

    /// The counts as JSON: `{"core":..., "stats":{...}, "stop":..., "sites":[...]}`.
    pub fn summary_json(
        &self,
        core: &str,
        source: &dyn Fn(Source) -> String,
        pc: &dyn Fn(u32) -> String,
    ) -> String {
        let s = &self.stats;
        let mut t = format!(
            "{{\"core\":\"{core}\",\"contents\":{},\"check\":{},\"stats\":{{\"loads\":{},\"stores\":{},\
             \"hits\":{},\"misses\":{},\"fills\":{},\"write_backs\":{},\"invalidations\":{},\
             \"flushes\":{},\"reconfigs\":{},\"served\":{},\"dma_reads\":{},\"dma_writes\":{},\
             \"dma_bytes_under_lines\":{}}},\"by_class\":{{",
            self.cfg.contents,
            self.cfg.check,
            s.loads,
            s.stores,
            s.hits,
            s.misses,
            s.fills,
            s.write_backs,
            s.invalidations,
            s.flushes,
            s.reconfigs,
            s.served,
            s.dma_reads,
            s.dma_writes,
            s.dma_bytes_under_lines
        );
        let mut first = true;
        for class in Class::ALL {
            let (mut real, mut hazard) = (0u64, 0u64);
            for (site, c) in self.sites.range(
                Site {
                    class,
                    real: false,
                    pc: 0,
                    source: None,
                }..,
            ) {
                if site.class != class {
                    break;
                }
                if site.real {
                    real += c.count;
                } else {
                    hazard += c.count;
                }
            }
            if !first {
                t.push(',');
            }
            first = false;
            t.push_str(&format!(
                "\"{}\":{{\"real\":{real},\"hazard\":{hazard}}}",
                class.name()
            ));
        }
        t.push_str("},\"stop\":");
        match &self.stop {
            Some(f) => t.push_str(&format!("\"{}\"", json_escape(&line(core, f, source, pc)))),
            None => t.push_str("null"),
        }
        t.push_str(",\"sites\":[");
        for (k, (site, c)) in self.sites.iter().enumerate() {
            if k > 0 {
                t.push(',');
            }
            t.push_str(&format!(
                "{{\"class\":\"{}\",\"real\":{},\"count\":{},\"pc\":\"{:08x}\",\"at\":\"{}\",\
                 \"source\":{},\"first_ns\":{},\"first_addr\":\"{:08x}\",\"last_addr\":\"{:08x}\"}}",
                site.class.name(),
                site.real,
                c.count,
                site.pc,
                json_escape(&pc(site.pc)),
                site.source
                    .map_or("null".to_string(), |s| format!("\"{}\"", json_escape(&source(s)))),
                c.first_ns,
                c.first_addr,
                c.last_addr
            ));
        }
        t.push_str("]}");
        t
    }
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn line(
    core: &str,
    f: &Finding,
    source: &dyn Fn(Source) -> String,
    pc: &dyn Fn(u32) -> String,
) -> String {
    let mut t = format!(
        "{:.6} {core} {} {} pc {} addr {:08x} line {:08x} bytes {} differ {}",
        f.ns as f64 / 1e9,
        f.class.name(),
        if f.real { "REAL" } else { "hazard" },
        pc(f.pc),
        f.addr,
        f.addr & !31,
        f.len,
        f.differ
    );
    if f.fill_pc != 0 {
        t.push_str(&format!(" filled-by {}", pc(f.fill_pc)));
    }
    if f.store_pc != 0 {
        t.push_str(&format!(" stored-by {}", pc(f.store_pc)));
    }
    if let Some(s) = f.source {
        t.push_str(&format!(
            " dma {} at {:.6}",
            source(s),
            f.source_ns as f64 / 1e9
        ));
    }
    t
}

#[cfg(test)]
mod tests;
