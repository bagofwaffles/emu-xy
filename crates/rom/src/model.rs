//! The functional model: what runs when a core's PC is in the boot ROM and no ROM image is
//! loaded. `docs/rom.md` describes it; this is the dispatch.
//!
//! Entry points (all HRM unverified except where an observation is cited):
//! - `0x04000000`, the reset vector ([`crate::ENTRY_RESET`]; the reference boot emulator's
//!   ROM window):
//!   the reset path. Reads `RCU0_STAT.BMODE` (bits 11:8; observed: the bootloader's INIT stage
//!   tests `0x100` for SPI master boot and `0x300` for UART boot) and
//!   boots: mode 1 from the SPI2 flash window at offset 0; mode 2 (the SPI-slave mode the BFS
//!   boots in; the value is HRM unverified and harmless, since the INIT stage tests only 1 and
//!   3) from the slave link; anything else stops the run.
//! - `0x04000008` `adi_rom_BootKernel(cfg)` (bf70x_rom.tsv line 75; observed in the bootloader):
//!   the kernel over the caller's load hook; returns to the caller after FINAL with R0 =
//!   `pSource`, the byte after the stream (HRM 36-64; see the return in [`RomModel::resume`]).
//! - `0x0400000c` `adi_rom_Boot(addr, flags, blocks, hook, command)` (not a table row;
//!   observed: spiboot's `P2 = 0x0400000c; CALL (P2)` at `11a01066`, arguments R0 = window
//!   address of the slot, R1 = R2 = 0, `[SP+12]` = NULL, `[SP+16]` = `0x207`; Bootloader
//!   §spiboot): command `0x207` (memory-mapped SPI boot on SPI2) only, flags 0, no block limit,
//!   no hook. Does not return: after FINAL the core continues at the new application's start in
//!   the caller's CEC state (HRM 36-60, 36-4), on the ROM's stack. MDMA0, which this boot mode
//!   reads the stream through, is taken as the caller left it ([`mdma0_as_left`]).
//! - `0x04000048`, `0x0400004c`, `0x04000054`: the OTP API (table lines 76–78; HRM ch. 36
//!   pp. 36-76/36-77, ch. 13 p. 13-4), from the board's [`Otp`] contents (`crate::otp`).
//! - every other table row: [`crate::routines`].
//! - [`crate::RESUME`]: the return address of the model's own calls into guest code.

use crate::kernel::{Ctx, Kernel, Source, Step};
use crate::link::SlaveLink;
pub use crate::otp::Otp;
use crate::routines::{self, Next, Op};
use crate::{
    Outcome, RomStop, StopReason, ENTRY_BOOT, ENTRY_RESET, FLASH_WINDOW, RCU0_STAT, RESUME,
    ROM_STACK_TOP,
};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::{Bus, Cpu, Regs, Width};
use std::io::{Read, Write};

/// SPI2 registers the reset path and `adi_rom_Boot` program for memory-mapped reads.
/// Addresses: HRM Table A-57 (SPI2 MMR addresses: `SPI2_CTL` `0x20057004`, `SPI2_MMRDH`
/// `0x20057060`). Fields: HRM Table 29-17 (`SPI_CTL`: bit 31 MMSE, bit 1 MSTR, bit 0 EN) and
/// Table 29-24 (`SPI_MMRDH`: bits 7:0 OPCODE, bits 10:8 ADRSIZE where 3 = three address
/// bytes; the dummy, mode and pin fields are 0 = none, MOSI only). The window device
/// (`devices::spi2`) stores both writes in the backing store and serves the window.
pub mod spi2 {
    /// `SPI2_CTL`.
    pub const CTL: u32 = 0x2005_7004;
    /// `SPI2_MMRDH`, the memory-mapped read header.
    pub const MMRDH: u32 = 0x2005_7060;
    /// `SPI_CTL.EN`.
    pub const CTL_EN: u32 = 1 << 0;
    /// `SPI_CTL.MSTR`.
    pub const CTL_MSTR: u32 = 1 << 1;
    /// `SPI_CTL.MMSE`, memory-mapped SPI enable.
    pub const CTL_MMSE: u32 = 1 << 31;
    /// `MMRDH`: opcode `0x03` (READ, the command the flash model serves), three address bytes
    /// (`ADRSIZE` in bits 10:8).
    pub const MMRDH_READ: u32 = 0x03 | (3 << 8);
}

/// The values of `RCU0_STAT.BMODE` (bits 11:8, HRM Table 35-16) the model boots in. The
/// codes are HRM Table 36-21: 0 no boot, 1 SPI master (memory-mapped SPI2), 2 SPI slave
/// (SPI2 as a slave), 3 UART0 slave.
pub mod bmode {
    /// SPI master boot through the memory-mapped SPI2 window (HRM Table 36-21; observed:
    /// `0x100`, the master).
    pub const SPI_MASTER: u32 = 1;
    /// SPI slave boot through SPI2 as a slave (HRM Table 36-21; the BFS).
    pub const SPI_SLAVE: u32 = 2;
    /// UART boot (observed: `0x300` in the INIT stage's test). Not modelled.
    pub const UART: u32 = 3;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Reset,
    Boot,
    BootKernel { ret: u32 },
}

/// Which boot the kernel was running when it handed control to guest code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootPath {
    /// The reset path (spiboot on the master, the SPI-slave stream on the slave).
    Reset,
    /// `adi_rom_Boot` (spiboot's `0x207` boot of a slot).
    Boot,
    /// `adi_rom_BootKernel` (the bootloader's `ram_boot`).
    BootKernel,
}

/// A hand-over of control from the model to guest code: an INIT block call or the start of
/// the booted application after FINAL. A board uses it to stop at, and check the state at, a
/// boot stage's entry (`docs/board.md`, the reset path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// An INIT block (or the load hook) is called at `target`, returning to [`crate::RESUME`].
    Call { path: BootPath, target: u32 },
    /// FINAL: the application starts at `start` (for `BootKernel`, the caller resumes).
    Final { path: BootPath, start: u32 },
}

impl Mode {
    fn path(self) -> BootPath {
        match self {
            Mode::Reset => BootPath::Reset,
            Mode::Boot => BootPath::Boot,
            Mode::BootKernel { .. } => BootPath::BootKernel,
        }
    }
}

/// The functional ROM of one core.
pub struct RomModel {
    active: Option<(Kernel, Mode)>,
    link: Option<Box<dyn SlaveLink>>,
    otp: Otp,
    written: Vec<(u32, u32)>,
    services: u64,
    i64_div_remainder: bool,
    handovers: u64,
    last_handover: Option<Handover>,
}

impl Default for RomModel {
    fn default() -> RomModel {
        RomModel::new()
    }
}

impl std::fmt::Debug for RomModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RomModel")
            .field("active", &self.active)
            .field("link", &self.link.is_some())
            .field("otp", &self.otp)
            .field("services", &self.services)
            .finish()
    }
}

impl RomModel {
    /// A model with no slave link and no OTP contents.
    pub fn new() -> RomModel {
        RomModel {
            active: None,
            link: None,
            otp: Otp::default(),
            written: Vec::new(),
            services: 0,
            i64_div_remainder: true,
            handovers: 0,
            last_handover: None,
        }
    }

    /// Whether the 64-bit divisions (`rom_i64_div` and `rom_u64_div`) write the remainder to
    /// R3:R2 (default `true`: the firmware's callers read it there); `false` is the reference
    /// boot emulator's model, which the whole-image comparisons reproduce (`docs/board.md`).
    pub fn with_i64_div_remainder(mut self, on: bool) -> RomModel {
        self.i64_div_remainder = on;
        self
    }

    /// The slave's boot link (needed for SPI-slave boot).
    pub fn with_link(mut self, link: Box<dyn SlaveLink>) -> RomModel {
        self.link = Some(link);
        self
    }

    /// OTP contents.
    pub fn with_otp(mut self, otp: Otp) -> RomModel {
        self.otp = otp;
        self
    }

    /// Forget any boot in progress (a core reset), and the link's pin state.
    pub fn reset(&mut self) {
        self.active = None;
        self.written.clear();
        if let Some(l) = self.link.as_mut() {
            l.reset();
        }
    }

    /// Whether the kernel's receive would find nothing on the link now (`SlaveLink::empty`).
    pub(crate) fn link_empty(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.empty())
    }

    /// Whether a boot kernel is in progress.
    pub fn kernel_active(&self) -> bool {
        self.active.is_some()
    }

    /// The kernel in progress.
    pub fn kernel(&self) -> Option<&Kernel> {
        self.active.as_ref().map(|(k, _)| k)
    }

    /// Hand-overs to guest code since construction (INIT calls and FINAL starts).
    pub fn handovers(&self) -> u64 {
        self.handovers
    }

    /// The most recent hand-over to guest code.
    pub fn last_handover(&self) -> Option<Handover> {
        self.last_handover
    }

    /// Calls serviced since construction.
    pub fn services(&self) -> u64 {
        self.services
    }

    /// Count `k` services made for the model by a core's trap service (`RomCore`'s inline
    /// routines), as [`RomModel::service`] counts its own.
    pub(crate) fn add_services(&mut self, k: u64) {
        self.services += k;
    }

    /// Whether the 64-bit divisions leave the remainder (`with_i64_div_remainder`).
    pub(crate) fn i64_div_remainder(&self) -> bool {
        self.i64_div_remainder
    }

    /// The ranges the model wrote since the last call (FILL blocks and payloads the kernel
    /// loaded itself), for a translator to invalidate. Routines' writes (memcpy and the like)
    /// are data writes and not reported.
    pub fn take_written(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.written)
    }

    /// Run the model for the core's current PC, which the caller has found inside the ROM.
    /// Edits the core's registers (through `regs_mut`) and memory, and sets the PC where the
    /// core continues.
    pub fn service(&mut self, cpu: &mut dyn Cpu, bus: &mut dyn Bus) -> Outcome {
        self.service_regs(cpu.regs_mut(), bus)
    }

    /// [`RomModel::service`] on a bare register file.
    pub fn service_regs(&mut self, regs: &mut Regs, bus: &mut dyn Bus) -> Outcome {
        self.services += 1;
        let pc = regs.pc;
        match self.dispatch(pc, regs, bus) {
            Ok(o) => o,
            Err(reason) => Outcome::Stop(RomStop { pc, reason }),
        }
    }

    fn dispatch(
        &mut self,
        pc: u32,
        regs: &mut Regs,
        bus: &mut dyn Bus,
    ) -> Result<Outcome, StopReason> {
        if pc == RESUME {
            return self.resume(regs, bus);
        }
        if pc == ENTRY_RESET {
            return self.reset_path(regs, bus);
        }
        if pc == ENTRY_BOOT {
            return self.boot(regs, bus);
        }
        let Some(rt) = routines::find(pc) else {
            return Err(StopReason::UnknownEntry);
        };
        match rt.op {
            Op::BootKernel => {
                let cfg = regs.r[0];
                bus.model_line(&format!("bootkernel cfg {cfg:08x}"));
                self.start(
                    Kernel::new(Source::Hook { cfg }, cfg),
                    Mode::BootKernel { ret: regs.rets },
                    regs,
                    bus,
                )
            }
            Op::OtpGet | Op::OtpAdiGet => {
                let items = if rt.op == Op::OtpGet {
                    &self.otp.items
                } else {
                    &self.otp.adi_items
                };
                regs.r[0] = match items.get(&regs.r[0]) {
                    Some(data) => {
                        for (i, b) in data.iter().enumerate() {
                            bus.write(regs.r[1].wrapping_add(i as u32), Width::B1, u64::from(*b))
                                .map_err(StopReason::Bus)?;
                        }
                        1
                    }
                    None => 0,
                };
                regs.pc = regs.rets;
                Ok(Outcome::Continue)
            }
            Op::OtpCfg => {
                // `bool adi_rom_otp_cfg(void)` (HRM p. 36-76) gives no failure case; with
                // contents the OTPC is there and configured (assumed: true, as a successful
                // `adi_rom_otp_get` is); the empty default is the whole-image stub's 0
                regs.r[0] = u32::from(!self.otp.is_empty());
                regs.pc = regs.rets;
                Ok(Outcome::Continue)
            }
            Op::Unmodelled => Err(StopReason::Unmodelled { name: rt.name }),
            _ => {
                regs.pc = match routines::call_with(rt, regs, bus, self.i64_div_remainder)? {
                    Next::Return => regs.rets,
                    Next::Jump(a) => a,
                };
                Ok(Outcome::Continue)
            }
        }
    }

    fn reset_path(&mut self, regs: &mut Regs, bus: &mut dyn Bus) -> Result<Outcome, StopReason> {
        self.active = None;
        regs.sp = ROM_STACK_TOP;
        let stat = bus
            .read_untraced(RCU0_STAT, Width::B4)
            .map_err(StopReason::Bus)? as u32;
        let mode = (stat >> 8) & 0xf;
        bus.model_line(&format!("rom reset bmode {mode}"));
        match mode {
            bmode::SPI_MASTER => {
                spi2_memory_mapped(bus)?;
                self.start(
                    Kernel::new(Source::Memory { next: FLASH_WINDOW }, 0),
                    Mode::Reset,
                    regs,
                    bus,
                )
            }
            bmode::SPI_SLAVE => {
                if self.link.is_none() {
                    return Err(StopReason::NoSlaveLink);
                }
                self.start(Kernel::new(Source::Slave, 0), Mode::Reset, regs, bus)
            }
            m => Err(StopReason::BootMode(m)),
        }
    }

    fn boot(&mut self, regs: &mut Regs, bus: &mut dyn Bus) -> Result<Outcome, StopReason> {
        let (addr, flags, blocks) = (regs.r[0], regs.r[1], regs.r[2]);
        let rd = |bus: &mut dyn Bus, a: u32| {
            bus.read(a, Width::B4)
                .map(|v| v as u32)
                .map_err(StopReason::Bus)
        };
        let hook = rd(bus, regs.sp.wrapping_add(12))?;
        let cmd = rd(bus, regs.sp.wrapping_add(16))?;
        bus.model_line(&format!(
            "rom boot {addr:08x} flags {flags:x} blocks {blocks:x} hook {hook:08x} command {cmd:x}"
        ));
        if cmd != 0x207 || flags != 0 || blocks != 0 || hook != 0 {
            return Err(StopReason::Unsupported(format!(
                "adi_rom_Boot flags {flags:x} blocks {blocks:x} hook {hook:08x} command {cmd:x} \
                 (only memory-mapped SPI2 boot, command 0x207, flags 0, is modelled)"
            )));
        }
        mdma0_as_left(bus)?;
        spi2_memory_mapped(bus)?;
        self.active = None;
        regs.sp = ROM_STACK_TOP;
        self.start(
            Kernel::new(Source::Memory { next: addr }, 0),
            Mode::Boot,
            regs,
            bus,
        )
    }

    fn start(
        &mut self,
        kernel: Kernel,
        mode: Mode,
        regs: &mut Regs,
        bus: &mut dyn Bus,
    ) -> Result<Outcome, StopReason> {
        self.active = Some((kernel, mode));
        self.resume(regs, bus)
    }

    fn resume(&mut self, regs: &mut Regs, bus: &mut dyn Bus) -> Result<Outcome, StopReason> {
        let Some((kernel, mode)) = self.active.as_mut() else {
            return Err(StopReason::NoKernel);
        };
        let mode = *mode;
        let mut ctx = Ctx {
            bus,
            link: self.link.as_mut().map(|l| &mut **l as &mut dyn SlaveLink),
            written: &mut self.written,
        };
        let step = kernel.step(&mut ctx);
        let step = match step {
            Ok(s) => s,
            Err(e) => {
                self.active = None;
                return Err(e);
            }
        };
        match step {
            Step::Call { target, r0 } => {
                self.handovers += 1;
                self.last_handover = Some(Handover::Call {
                    path: mode.path(),
                    target,
                });
                regs.r[0] = r0;
                regs.rets = RESUME;
                regs.pc = target;
                // observed: the real kernel's own hardware loops run to completion before it
                // calls guest code, leaving LC0 = LC1 = 0; the model runs none, so it clears
                // them itself. The interpreter's boot test (`crates/cpu-bf/tests/interp_boot.rs`): spiboot
                // leaves LC1 from an `lsetup lc1 = 0xffffffff` loop it exits early, with LB1 at
                // an address where the bootloader's INIT block, loaded over spiboot, has a CALL;
                // the stale loop then captures that CALL's return (PRM p. 8-128) and the INIT
                // block never ends. A ROM dump settles whether hardware clears or preserves them
                // (docs/rom.md).
                regs.lc = [0, 0];
                Ok(Outcome::Continue)
            }
            Step::Wait => {
                regs.pc = RESUME;
                Ok(Outcome::Wait)
            }
            Step::Final { start } => {
                self.handovers += 1;
                self.last_handover = Some(Handover::Final {
                    path: mode.path(),
                    start,
                });
                let source = kernel.source();
                self.active = None;
                match mode {
                    Mode::Reset => {
                        // The application starts as from reset: supervisor at the reset level,
                        // nothing latched or enabled, the ROM's stack (observed: SP =
                        // 0x11b01ff0 at the INIT call and at _start, boot_run.py; IPEND = 2 at
                        // _start, the reference boot emulator).
                        regs.sp = ROM_STACK_TOP;
                        regs.ipend = 0x02;
                        regs.ilat = 0;
                        regs.imask = 0;
                        // observed: see Step::Call above (the interpreter's boot test).
                        regs.lc = [0, 0];
                        regs.pc = start;
                    }
                    Mode::Boot => {
                        // adi_rom_Boot: the kernel reads RCU_SVECT0 and calls that address
                        // (HRM 36-60 "Boot Termination and Application Execution"); nothing in
                        // the chapter resets the core (36-4), so the application starts in the
                        // caller's context: IPEND, ILAT, IMASK and RETS as the caller had them.
                        // The ROM's stack and LC as above (observed).
                        regs.sp = ROM_STACK_TOP;
                        regs.lc = [0, 0];
                        regs.pc = start;
                    }
                    Mode::BootKernel { ret } => {
                        // HRM 36-64: "Pointer containing the address of the byte immediately
                        // following the end of the boot stream". The kernel knows the stream
                        // only through the hook's `pSource`, so that is the value: its offset
                        // or address, as the hook keeps it. Assumed: the ROM returns the field
                        // unchanged. `// observed:` waffle-boot on a real unit, 2026-11-06
                        // (one run): R0 read `0x000900D8` after a load that went through, under a
                        // hook keeping an offset from 0, on a stream of 590,040 bytes. The factory
                        // bootloader reads nothing from R0 here (it vectors through
                        // `RCU0_SVECT0`, observed).
                        if let crate::kernel::Source::Hook { cfg } = source {
                            regs.r[0] = bus
                                .read_untraced(cfg + crate::kernel::cfg::P_SOURCE, Width::B4)
                                .map_err(StopReason::Bus)?
                                as u32;
                        }
                        regs.pc = ret;
                    }
                }
                Ok(Outcome::Continue)
            }
        }
    }

    /// Serialize the boot in progress (the slave link is the board's and not included; OTP
    /// contents and the link are configuration).
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"ROMMODL1")?;
        w.put_u64(self.services)?;
        match &self.active {
            None => w.put_u8(0)?,
            Some((k, m)) => {
                match m {
                    Mode::Reset => {
                        w.put_u8(1)?;
                        w.put_u32(0)?;
                    }
                    Mode::Boot => {
                        w.put_u8(2)?;
                        w.put_u32(0)?;
                    }
                    Mode::BootKernel { ret } => {
                        w.put_u8(3)?;
                        w.put_u32(*ret)?;
                    }
                }
                k.snapshot(w)?;
            }
        }
        w.put_u64(self.written.len() as u64)?;
        for (a, n) in &self.written {
            w.put_u32(*a)?;
            w.put_u32(*n)?;
        }
        Ok(())
    }

    /// The inverse of [`RomModel::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"ROMMODL1", "rom model")?;
        self.services = r.get_u64()?;
        let tag = r.get_u8()?;
        self.active = if tag == 0 {
            None
        } else {
            let v = r.get_u32()?;
            let mode = match tag {
                1 => Mode::Reset,
                2 => Mode::Boot,
                3 => Mode::BootKernel { ret: v },
                t => return Err(invalid(format!("rom model: mode {t}"))),
            };
            Some((Kernel::restore(r)?, mode))
        };
        let n = r.get_u64()?;
        if n > 1 << 24 {
            return Err(invalid("rom model: written list"));
        }
        self.written.clear();
        for _ in 0..n {
            let a = r.get_u32()?;
            let len = r.get_u32()?;
            self.written.push((a, len));
        }
        Ok(())
    }
}

/// Put SPI2 in memory-mapped read mode, as the ROM must before it reads the flash window.
/// The writes are untraced and described by a model line: the real register sequence is the
/// HRM's (unverified), so the trace does not pretend to show it.
/// `adi_rom_Boot`'s memory-mapped SPI boot loads over MDMA0 (HRM Table 36-19, p. 36-17; p. 36-19
/// "uses the MDMA channels by default"). The chapter has that call reset nothing of the
/// application's channels, and says as much for the SEC and faults (36-58), so the ROM meets them
/// as they are. The model copies directly and only keeps
/// the one left-over state known to stop it. `// observed:` waffle-boot on a real unit,
/// 2026-11-06, one case: with DMA16/17 left from panel frames (stopped, there CFG 0, DMA17
/// ADDRSTART in SMC bank 0) the call stopped inside the ROM with DMA17 in error at that bank;
/// with ADDRSTART, XCNT and XMOD written 0 it went on.
///
/// Assumed, since one case does not fix the rule: that DMA17's start address in the bank is what
/// counts, and neither its count nor DMA16; that a left-over destination in memory is no error
/// (it may be overwritten on the hardware, which the model does not do); that the channels
/// running at the call are nothing special here, though HRM 19-26 ("Illegal Register Write During
/// Run") suggests an error of its own. The mechanism inside the ROM is not known. The stop stands
/// for the ROM's error handler, which ends in an endless loop (HRM 36-58), so the channel's
/// `DMA_STAT` is not modelled: nothing runs after it. Not for the other entries: the reset path
/// finds the registers at their reset values, the slave boot uses SPI2's channels (Table 36-19),
/// and `adi_rom_BootKernel` "only makes calls to the load function" for the stream (HRM 36-64,
/// 36-97), so its reads are the caller's. Whether that kernel also uses MDMA0 for a FILL
/// block (36-35: "32-bit DMA for certain operations") is not known and not modelled.
fn mdma0_as_left(bus: &mut dyn Bus) -> Result<(), StopReason> {
    // HRM Table A-17: DMA17_ADDRSTART. The bank: `bus::memmap::SMC0_BANK0`.
    const DMA17_ADDRSTART: u32 = 0x2008_d004;
    const SMC0_BANK0: std::ops::Range<u32> = 0x7000_0000..0x7400_0000;
    let dst = bus
        .read_untraced(DMA17_ADDRSTART, Width::B4)
        .map_err(StopReason::Bus)? as u32;
    if !SMC0_BANK0.contains(&dst) {
        return Ok(());
    }
    bus.model_line(&format!("rom boot dma17 error at {dst:08x}"));
    Err(StopReason::DmaError(format!(
        "DMA17 in error at {dst:08x}: adi_rom_Boot found MDMA0 left set up towards SMC bank 0"
    )))
}

fn spi2_memory_mapped(bus: &mut dyn Bus) -> Result<(), StopReason> {
    let ctl = bus
        .read_untraced(spi2::CTL, Width::B4)
        .map_err(StopReason::Bus)? as u32;
    let ctl = ctl | spi2::CTL_EN | spi2::CTL_MSTR | spi2::CTL_MMSE;
    bus.write_untraced(spi2::MMRDH, Width::B4, u64::from(spi2::MMRDH_READ))
        .map_err(StopReason::Bus)?;
    bus.write_untraced(spi2::CTL, Width::B4, u64::from(ctl))
        .map_err(StopReason::Bus)?;
    bus.model_line(&format!(
        "rom spi2 memory-mapped ctl {ctl:08x} mmrdh {:08x}",
        spi2::MMRDH_READ
    ));
    Ok(())
}
