//! The boot kernel: reads LDR blocks from a source and acts on them.
//!
//! One kernel serves the three ways the firmware boots (observed: the bootloader's main flow,
//! spiboot and the two-CPU boot):
//! - [`Source::Memory`]: the stream is readable memory, the SPI2 flash window at `0x40000000`
//!   (the master's reset path from offset 0, and `adi_rom_Boot`'s memory-mapped SPI boot on a
//!   bootloader slot);
//! - [`Source::Hook`]: `adi_rom_BootKernel(cfg)`, where every read goes through the caller's
//!   load function `cfg->bootRegistry.pLoadFunction` (the bootloader's `ram_boot`);
//! - [`Source::Slave`]: the slave's SPI-slave boot, bytes arriving from the master after the
//!   SPICMD byte 0x03 (HRM 36-27, Table 36-24)
//!   ([`crate::link::SlaveLink`]).
//!
//! Per block (HRM unverified; the order is the one the OP-XY's streams need): FILL blocks are
//! filled by the kernel with the argument word; IGNORE blocks' payloads are skipped; other
//! payloads are loaded to the target address; then an INIT block's target address is called as
//! a function that returns to the kernel; then a FINAL block ends the boot: the kernel stores
//! the block's target address in `RCU0_SVECT0` and the boot continues there (or, for
//! `adi_rom_BootKernel`, returns to its caller, which vectors through `RCU0_SVECT0` itself).
//!
//! Guest code (an INIT block, the load hook) runs on the emulated core, so the kernel is a
//! resumable state machine: [`Kernel::step`] returns [`Step::Call`] and the model resumes it
//! when the core returns to [`crate::RESUME`].
//!
//! Choices where the two existing oracles disagree (no OP-XY image exercises either; pinned by
//! tests):
//! - A FILL count that is not a multiple of 4 fills exactly `count` bytes with the word's bytes
//!   in order (the reference boot emulator's `bkStep`; `ldr_unpack.py` writes `count / 4`
//!   whole words).
//! - An IGNORE block with a payload skips it: the memory source moves past it, the hook source
//!   advances `cfg->pSource` by the count, the slave source discards the bytes (`ldr_unpack.py`
//!   skips; the reference's `bkStep` neither loads nor advances).
//! - `RCU0_SVECT0` gets the FINAL block's target address (the reference). In every OP-XY stream the
//!   FIRST and FINAL blocks carry the same address (`0x11a00000`), so which one the ROM uses is
//!   not observable from them.

use crate::ldr::{flags, BlockHeader};
use crate::link::SlaveLink;
use crate::{StopReason, RCU0_SVECT0};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::{Bus, Width};
use std::io::{Read, Write};

/// Offsets in `ADI_ROM_BOOT_CONFIG` the hook source uses (from the DWARF
/// of ADI's CCES example binaries; the reference's `bkStep` uses the same).
pub mod cfg {
    /// `pSource`: the stream position (the hook advances it).
    pub const P_SOURCE: u32 = 0x00;
    /// `pDestination`: where the hook copies to.
    pub const P_DESTINATION: u32 = 0x04;
    /// `dByteCount`: how many bytes the hook copies.
    pub const BYTE_COUNT: u32 = 0x08;
    /// `pHeader`: the 16-byte header buffer.
    pub const P_HEADER: u32 = 0x7c;
    /// `bootRegistry.pLoadFunction` (`bootRegistry` at +0xB8, the function at +8 in it).
    pub const P_LOAD_FUNCTION: u32 = 0xc0;
}

/// Where the stream comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Readable memory; `next` is the address of the next stream byte.
    Memory { next: u32 },
    /// The load hook of the `ADI_ROM_BOOT_CONFIG` at `cfg`.
    Hook { cfg: u32 },
    /// The slave boot link.
    Slave,
}

/// What the model must do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Call guest code at `target` with `R0 = r0`, returning to [`crate::RESUME`].
    Call { target: u32, r0: u32 },
    /// Nothing to read yet (the slave source): try again later.
    Wait,
    /// The FINAL block was processed; `RCU0_SVECT0` holds `start`.
    Final { start: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Header,
    AwaitHeader,
    Payload,
    AwaitPayload,
    Skip,
    AfterPayload,
    AwaitInit,
    Done,
    /// The slave source's first byte, the SPI slave boot command (HRM 36-27, Table 36-24).
    Command,
}

impl Stage {
    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(c: u8) -> Option<Stage> {
        use Stage::*;
        [
            Header,
            AwaitHeader,
            Payload,
            AwaitPayload,
            Skip,
            AfterPayload,
            AwaitInit,
            Done,
            Command,
        ]
        .get(usize::from(c))
        .copied()
    }
}

/// A boot kernel in progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kernel {
    source: Source,
    stage: Stage,
    cur: BlockHeader,
    /// Payload bytes of `cur` handled so far (slave source).
    done: u32,
    hdr: [u8; 16],
    hdr_have: u8,
    blocks: u32,
    /// `R0` for an INIT block's call.
    init_r0: u32,
    /// The slave's ready line as last driven.
    ready: bool,
}

/// The bus and link a step works on, and where it records what it wrote.
pub struct Ctx<'a> {
    /// The core's bus.
    pub bus: &'a mut dyn Bus,
    /// The slave link, for the slave source.
    pub link: Option<&'a mut dyn SlaveLink>,
    /// `(addr, len)` of every range the kernel itself wrote (FILL and loaded payloads; not
    /// what guest hooks write), for the core's translator to invalidate.
    pub written: &'a mut Vec<(u32, u32)>,
}

/// SPICMD for a single-bit host that stays single-bit (HRM 36-27, Table 36-24).
const SPICMD_SINGLE: u8 = 0x03;

fn bus_err(e: cpu_api::BusFault) -> StopReason {
    StopReason::Bus(e)
}

impl Kernel {
    /// A kernel at the start of a stream. `init_r0` is what an INIT block's call gets in R0.
    pub fn new(source: Source, init_r0: u32) -> Kernel {
        // HRM 36-27, Table 36-24: the SPI slave takes the host's mode from the first byte
        // (SPICMD) before the stream.
        let stage = if source == Source::Slave {
            Stage::Command
        } else {
            Stage::Header
        };
        Kernel {
            source,
            stage,
            cur: BlockHeader::default(),
            done: 0,
            hdr: [0; 16],
            hdr_have: 0,
            blocks: 0,
            init_r0,
            ready: false,
        }
    }

    /// Blocks seen so far.
    pub fn blocks(&self) -> u32 {
        self.blocks
    }

    /// The source.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Whether the kernel is suspended in a guest call (an INIT block or the load hook).
    pub fn in_guest_call(&self) -> bool {
        matches!(
            self.stage,
            Stage::AwaitHeader | Stage::AwaitPayload | Stage::AwaitInit
        )
    }

    /// Run until the kernel needs guest code, input, or is done. Called at the start and every
    /// time the core comes back to [`crate::RESUME`].
    pub fn step(&mut self, ctx: &mut Ctx<'_>) -> Result<Step, StopReason> {
        loop {
            match self.stage {
                Stage::Command => {
                    // HRM 36-27, Table 36-24 (SPICMD): a host that starts single-bit sends 0x03
                    // to stay single-bit, 0x07 or 0x0B to switch to dual or quad; only 0x03 is
                    // modelled (the OP-XY master sends it, `boot_bfs_from_spi_flash`).
                    self.set_ready(ctx, true);
                    let mut b = [0u8; 1];
                    let n = match ctx.link.as_mut() {
                        Some(l) => l.recv(ctx.bus, &mut b),
                        None => return Err(StopReason::NoSlaveLink),
                    };
                    if n == 0 {
                        return Ok(Step::Wait);
                    }
                    if b[0] != SPICMD_SINGLE {
                        return Err(StopReason::SpiCmd { code: b[0] });
                    }
                    self.stage = Stage::Header;
                }
                Stage::Header => match self.source {
                    Source::Memory { next } => {
                        let mut b = [0u8; 16];
                        for (i, x) in b.iter_mut().enumerate() {
                            *x = ctx
                                .bus
                                .read(next.wrapping_add(i as u32), Width::B1)
                                .map_err(bus_err)? as u8;
                        }
                        self.source = Source::Memory {
                            next: next.wrapping_add(16),
                        };
                        self.begin_block(ctx, &b)?;
                    }
                    Source::Hook { cfg } => {
                        let hdr = self.rd32(ctx, cfg + cfg::P_HEADER)?;
                        let target = self.hook_load(ctx, cfg, hdr, 16)?;
                        self.stage = Stage::AwaitHeader;
                        return Ok(Step::Call { target, r0: cfg });
                    }
                    Source::Slave => {
                        self.set_ready(ctx, true);
                        let have = usize::from(self.hdr_have);
                        let mut buf = [0u8; 16];
                        let n = match ctx.link.as_mut() {
                            Some(l) => l.recv(ctx.bus, &mut buf[..16 - have]),
                            None => return Err(StopReason::NoSlaveLink),
                        };
                        self.hdr[have..have + n].copy_from_slice(&buf[..n]);
                        self.hdr_have += n as u8;
                        if self.hdr_have < 16 {
                            return Ok(Step::Wait);
                        }
                        self.hdr_have = 0;
                        let b = self.hdr;
                        self.begin_block(ctx, &b)?;
                    }
                },
                Stage::AwaitHeader => {
                    let Source::Hook { cfg } = self.source else {
                        unreachable!("only the hook source awaits a header")
                    };
                    let hdr = self.rd32(ctx, cfg + cfg::P_HEADER)?;
                    let mut b = [0u8; 16];
                    for (i, x) in b.iter_mut().enumerate() {
                        *x = ctx
                            .bus
                            .read(hdr.wrapping_add(i as u32), Width::B1)
                            .map_err(bus_err)? as u8;
                    }
                    self.begin_block(ctx, &b)?;
                }
                Stage::Payload => {
                    let (addr, count) = (self.cur.addr, self.cur.count);
                    match self.source {
                        Source::Memory { next } => {
                            copy_mem(ctx.bus, addr, next, count)?;
                            ctx.written.push((addr, count));
                            self.source = Source::Memory {
                                next: next.wrapping_add(count),
                            };
                            self.stage = Stage::AfterPayload;
                        }
                        Source::Hook { cfg } => {
                            let target = self.hook_load(ctx, cfg, addr, count)?;
                            self.stage = Stage::AwaitPayload;
                            return Ok(Step::Call { target, r0: cfg });
                        }
                        Source::Slave => {
                            self.set_ready(ctx, true);
                            let mut buf = [0u8; 1024];
                            while self.done < count {
                                let want = ((count - self.done) as usize).min(buf.len());
                                let n = match ctx.link.as_mut() {
                                    Some(l) => l.recv(ctx.bus, &mut buf[..want]),
                                    None => return Err(StopReason::NoSlaveLink),
                                };
                                if n == 0 {
                                    return Ok(Step::Wait);
                                }
                                write_bytes(ctx.bus, addr.wrapping_add(self.done), &buf[..n])?;
                                self.done += n as u32;
                            }
                            ctx.written.push((addr, count));
                            self.stage = Stage::AfterPayload;
                        }
                    }
                }
                Stage::AwaitPayload => self.stage = Stage::AfterPayload,
                Stage::Skip => {
                    let count = self.cur.count;
                    match self.source {
                        Source::Memory { next } => {
                            self.source = Source::Memory {
                                next: next.wrapping_add(count),
                            };
                        }
                        Source::Hook { cfg } => {
                            let p = self.rd32(ctx, cfg + cfg::P_SOURCE)?;
                            self.wr32(ctx, cfg + cfg::P_SOURCE, p.wrapping_add(count))?;
                        }
                        Source::Slave => {
                            self.set_ready(ctx, true);
                            let mut buf = [0u8; 1024];
                            while self.done < count {
                                let want = ((count - self.done) as usize).min(buf.len());
                                let n = match ctx.link.as_mut() {
                                    Some(l) => l.recv(ctx.bus, &mut buf[..want]),
                                    None => return Err(StopReason::NoSlaveLink),
                                };
                                if n == 0 {
                                    return Ok(Step::Wait);
                                }
                                self.done += n as u32;
                            }
                        }
                    }
                    self.stage = Stage::AfterPayload;
                }
                Stage::AfterPayload => {
                    if self.cur.has(flags::INIT) {
                        self.stage = Stage::AwaitInit;
                        if self.source == Source::Slave {
                            self.set_ready(ctx, false);
                        }
                        ctx.bus
                            .model_line(&format!("bootkernel init call {:08x}", self.cur.addr));
                        return Ok(Step::Call {
                            target: self.cur.addr,
                            r0: self.init_r0,
                        });
                    }
                    if let Some(s) = self.finish(ctx)? {
                        return Ok(s);
                    }
                }
                Stage::AwaitInit => {
                    if let Some(s) = self.finish(ctx)? {
                        return Ok(s);
                    }
                }
                Stage::Done => {
                    return Err(StopReason::Unsupported(
                        "the boot kernel already finished".into(),
                    ))
                }
            }
        }
    }

    fn finish(&mut self, ctx: &mut Ctx<'_>) -> Result<Option<Step>, StopReason> {
        if !self.cur.has(flags::FINAL) {
            self.stage = Stage::Header;
            return Ok(None);
        }
        let start = self.cur.addr;
        ctx.bus
            .write_untraced(RCU0_SVECT0, Width::B4, u64::from(start))
            .map_err(bus_err)?;
        ctx.bus.model_line(&format!(
            "bootkernel done, {} blocks, start {start:08x}",
            self.blocks
        ));
        if self.source == Source::Slave {
            self.set_ready(ctx, false);
        }
        self.stage = Stage::Done;
        Ok(Some(Step::Final { start }))
    }

    fn begin_block(&mut self, ctx: &mut Ctx<'_>, b: &[u8; 16]) -> Result<(), StopReason> {
        let h = BlockHeader::parse(b).map_err(StopReason::Ldr)?;
        self.blocks += 1;
        ctx.bus.model_line(&format!(
            "bootkernel block {:08x} {:08x} {:x} {:x}",
            h.code, h.addr, h.count, h.arg
        ));
        self.cur = h;
        self.done = 0;
        self.stage = if h.has(flags::FILL) {
            fill(ctx.bus, h.addr, h.count, h.arg)?;
            if h.count != 0 {
                ctx.written.push((h.addr, h.count));
            }
            Stage::AfterPayload
        } else if h.count == 0 {
            Stage::AfterPayload
        } else if h.has(flags::IGNORE) {
            Stage::Skip
        } else {
            Stage::Payload
        };
        Ok(())
    }

    /// Set up a load-hook call: `pDestination`, `dByteCount`; returns the hook's address.
    fn hook_load(
        &mut self,
        ctx: &mut Ctx<'_>,
        cfg_addr: u32,
        dst: u32,
        n: u32,
    ) -> Result<u32, StopReason> {
        self.wr32(ctx, cfg_addr + cfg::P_DESTINATION, dst)?;
        self.wr32(ctx, cfg_addr + cfg::BYTE_COUNT, n)?;
        self.rd32(ctx, cfg_addr + cfg::P_LOAD_FUNCTION)
    }

    fn rd32(&self, ctx: &mut Ctx<'_>, a: u32) -> Result<u32, StopReason> {
        ctx.bus
            .read(a, Width::B4)
            .map(|v| v as u32)
            .map_err(bus_err)
    }

    fn wr32(&self, ctx: &mut Ctx<'_>, a: u32, v: u32) -> Result<(), StopReason> {
        ctx.bus.write(a, Width::B4, u64::from(v)).map_err(bus_err)
    }

    fn set_ready(&mut self, ctx: &mut Ctx<'_>, ready: bool) {
        if self.ready != ready {
            self.ready = ready;
            if let Some(l) = ctx.link.as_mut() {
                l.set_ready(ctx.bus, ready);
            }
        }
    }

    /// Serialize.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        match self.source {
            Source::Memory { next } => {
                w.put_u8(0)?;
                w.put_u32(next)?;
            }
            Source::Hook { cfg } => {
                w.put_u8(1)?;
                w.put_u32(cfg)?;
            }
            Source::Slave => {
                w.put_u8(2)?;
                w.put_u32(0)?;
            }
        }
        w.put_u8(self.stage.code())?;
        for v in [self.cur.code, self.cur.addr, self.cur.count, self.cur.arg] {
            w.put_u32(v)?;
        }
        w.put_u32(self.done)?;
        w.write_all(&self.hdr)?;
        w.put_u8(self.hdr_have)?;
        w.put_u32(self.blocks)?;
        w.put_u32(self.init_r0)?;
        w.put_u8(u8::from(self.ready))
    }

    /// The inverse of [`Kernel::snapshot`].
    pub fn restore(r: &mut dyn Read) -> std::io::Result<Kernel> {
        let kind = r.get_u8()?;
        let v = r.get_u32()?;
        let source = match kind {
            0 => Source::Memory { next: v },
            1 => Source::Hook { cfg: v },
            2 => Source::Slave,
            k => return Err(invalid(format!("rom kernel: source {k}"))),
        };
        let stage = Stage::from_code(r.get_u8()?).ok_or_else(|| invalid("rom kernel: stage"))?;
        let cur = BlockHeader {
            code: r.get_u32()?,
            addr: r.get_u32()?,
            count: r.get_u32()?,
            arg: r.get_u32()?,
        };
        let done = r.get_u32()?;
        let mut hdr = [0u8; 16];
        r.read_exact(&mut hdr)?;
        let hdr_have = r.get_u8()?;
        if hdr_have > 16 {
            return Err(invalid("rom kernel: header fill"));
        }
        Ok(Kernel {
            source,
            stage,
            cur,
            done,
            hdr,
            hdr_have,
            blocks: r.get_u32()?,
            init_r0: r.get_u32()?,
            ready: r.get_u8()? != 0,
        })
    }
}

/// Fill `count` bytes at `addr` with the bytes of `word` (little-endian) in order.
fn fill(bus: &mut dyn Bus, addr: u32, count: u32, word: u32) -> Result<(), StopReason> {
    /// The most bytes given to the bus at once, a whole number of words: a fill can be megabytes.
    const PART: usize = 1 << 16;
    let w = word.to_le_bytes();
    // RAM in runs where the bus can (`Bus::write_plain_run`): the loop's bytes, the word
    // repeated, the first write a word when there is one. Each run goes on where the last ended.
    let mut run = w.repeat((count as usize).min(PART).div_ceil(4));
    let mut k = 0u32;
    while k < count {
        run.truncate((count - k) as usize);
        if !bus.write_plain_run(
            addr.wrapping_add(k),
            &run,
            if run.len() >= 4 { 4 } else { 1 },
        ) {
            break;
        }
        k += run.len() as u32;
    }
    while k < count {
        let a = addr.wrapping_add(k);
        if count - k >= 4 {
            bus.write(a, Width::B4, u64::from(word)).map_err(bus_err)?;
            k += 4;
        } else {
            bus.write(a, Width::B1, u64::from(w[(k & 3) as usize]))
                .map_err(bus_err)?;
            k += 1;
        }
    }
    Ok(())
}

fn write_bytes(bus: &mut dyn Bus, addr: u32, data: &[u8]) -> Result<(), StopReason> {
    // RAM in one step where the bus can, as `fill`.
    if bus.write_plain_run(addr, data, if data.len() >= 4 { 4 } else { 1 }) {
        return Ok(());
    }
    let mut k = 0usize;
    while k < data.len() {
        let a = addr.wrapping_add(k as u32);
        if data.len() - k >= 4 {
            let v = u32::from_le_bytes([data[k], data[k + 1], data[k + 2], data[k + 3]]);
            bus.write(a, Width::B4, u64::from(v)).map_err(bus_err)?;
            k += 4;
        } else {
            bus.write(a, Width::B1, u64::from(data[k]))
                .map_err(bus_err)?;
            k += 1;
        }
    }
    Ok(())
}

/// Copy `n` stream bytes at `src` to `dst`: 32-bit reads where the source is aligned.
fn copy_mem(bus: &mut dyn Bus, dst: u32, src: u32, n: u32) -> Result<(), StopReason> {
    let mut chunk = Vec::with_capacity(4096);
    let mut k = 0u32;
    while k < n {
        chunk.clear();
        while k < n && chunk.len() < 4096 {
            let a = src.wrapping_add(k);
            if n - k >= 4 && a.is_multiple_of(4) {
                let v = bus.read(a, Width::B4).map_err(bus_err)? as u32;
                chunk.extend_from_slice(&v.to_le_bytes());
                k += 4;
            } else {
                chunk.push(bus.read(a, Width::B1).map_err(bus_err)? as u8);
                k += 1;
            }
        }
        let at = dst.wrapping_add(k - chunk.len() as u32);
        write_bytes(bus, at, &chunk)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::{CoreId, MemoryMap, SystemBus};

    /// A fill gives RAM the word's bytes, and leaves the bus as the writes it stands for, over the
    /// parts it is made in too; past the end of RAM it stops at the first write that fails.
    #[test]
    fn a_fill_is_the_words_writes() {
        let base = 0x8000_0000;
        let bus = || SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x3_0000));
        for (at, count) in [
            (0u32, 0u32),
            (4, 3),
            (0, 4),
            (3, 9),
            (8, 0x1_0000),
            (0, 0x1_0001),
            (2, 0x2_0007),
            (0x2_fff0, 0x10),
            (0x2_0000, 0x1_0001),
            (0x1_0000, 0x2_0010),
        ] {
            let word = 0x4433_2211u32;
            let (mut x, mut y) = (bus(), bus());
            let made = fill(&mut x, base + at, count, word);
            let mut k = 0;
            let mut want = Ok(());
            while k < count && want.is_ok() {
                let (w, n) = if count - k >= 4 {
                    (Width::B4, 4)
                } else {
                    (Width::B1, 1)
                };
                let v = u64::from(word >> (8 * (k & 3)));
                want = y.write(base + at + k, w, v & w.mask()).map_err(bus_err);
                k += n;
            }
            assert_eq!(
                format!("{made:?}"),
                format!("{want:?}"),
                "{at:#x}, {count:#x}"
            );
            let (mut a, mut b) = (Vec::new(), Vec::new());
            x.snapshot(&mut a).unwrap();
            y.snapshot(&mut b).unwrap();
            assert!(a == b, "{at:#x}, {count:#x}");
        }
    }
}
