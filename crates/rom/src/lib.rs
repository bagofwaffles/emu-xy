#![forbid(unsafe_code)]
//! `rom`: the ADSP-BF703 boot ROM at `0x04000000`, with two back ends behind [`Rom`]:
//!
//! 1. **A ROM image** the user supplies ([`RomImage`], `$OPXY_IMAGES/rom/bf70x_rom.bin`), mapped
//!    into the ROM region and executed by the core like any other code. The preferred path:
//!    a real dump replaces the functional model wholesale. Obtaining one needs hardware access
//!    and is the user's job, as with any emulator's BIOS file. Nothing of the ROM is in this
//!    repository.
//! 2. **The functional model** ([`RomModel`]): the boot ROM's behaviour written from the
//!    firmware's observed use of it and, where the HRM's boot
//!    chapter would be the source, marked HRM unverified (it was not obtainable). It covers
//!    only what spiboot, the bootloader and the OS use: the reset path, the boot
//!    kernel, `adi_rom_Boot`, `adi_rom_BootKernel`, the OTP API and the routines of
//!    `tools/rom/bf70x_rom.tsv`.
//!
//! **The functional model is not bit-identical to ADI's libm**: its libm results differ from the
//! real ROM's in low bits (`docs/rom.md`, "Measured on a unit"), so the OS's audio and other
//! float-dependent behaviour differ until a real ROM image is used ([`float`]).
//!
//! How the model runs: a core in model mode stops before executing any address in the ROM
//! window (`Cpu::set_traps`, the `Rom` slot), and [`RomCore`], a `Cpu` adaptor around the real core, runs
//! the model against the core's registers and bus and lets the core continue where the model
//! put the PC. `docs/rom.md` has the design and what the cores must provide.

pub mod core;
pub mod data;
pub mod float;
pub mod image;
pub mod kernel;
pub mod ldr;
pub mod link;
pub mod model;
pub mod otp;
pub mod preboot;
pub mod routines;

pub use crate::core::RomCore;
pub use image::{RomImage, RomImageError};
pub use link::{QueueLink, SlaveLink};
pub use model::{BootPath, Handover, Otp, RomModel};

use cpu_api::{BusFault, Cpu};

/// First address of the ROM window (`bus::memmap::BOOT_ROM`).
pub const ROM_BASE: u32 = bus::memmap::BOOT_ROM.base;
/// One past the ROM window (512 KB, HRM unverified; the reference boot emulator's ROM window).
pub const ROM_END: u32 = ROM_BASE + bus::memmap::BOOT_ROM.size;
/// The reset vector: the start of the ROM (HRM unverified; the reference's reset entry).
pub const ENTRY_RESET: u32 = 0x0400_0000;
/// `adi_rom_BootKernel` (bf70x_rom.tsv line 75).
pub const ENTRY_BOOT_KERNEL: u32 = 0x0400_0008;
/// `adi_rom_Boot` (observed: spiboot calls it at `11a01072`; ADI's
/// `_adi_rom_Boot` stub calls `0x0400000c`).
pub const ENTRY_BOOT: u32 = 0x0400_000c;
/// The return address of the model's calls into guest code (INIT blocks, the load hook): an
/// address inside the ROM window that is no known entry point, so the core traps there when
/// the guest function returns and the model resumes the boot kernel. Model-only.
pub const RESUME: u32 = 0x0407_fff0;
/// The stack pointer the ROM uses and leaves at the INIT call and the application's start
/// (observed: SP = `0x11b01ff0` in both, the maintainers' `boot_run.py` model of the
/// master, and at the bootloader's `_start`).
pub const ROM_STACK_TOP: u32 = 0x11b0_1ff0;
/// `RCU0_STAT` (seed name list; BMODE in bits 11:8, observed in the INIT stage).
pub const RCU0_STAT: u32 = 0x2000_0004;
/// `RCU0_SVECT0`, where the kernel leaves the application's start (the reference's `bkStep`; the
/// bootloader's `ram_boot` jumps through it).
pub const RCU0_SVECT0: u32 = 0x2000_0020;
/// The SPI2 memory-mapped flash window (observed in spiboot).
pub const FLASH_WINDOW: u32 = 0x4000_0000;
/// The file under `$OPXY_IMAGES` a user-supplied ROM image is read from (CONTRIBUTING.md).
pub const IMAGE_PATH: &str = "rom/bf70x_rom.bin";

/// Whether `pc` is in the ROM window.
pub const fn in_rom(pc: u32) -> bool {
    pc >= ROM_BASE && pc < ROM_END
}

/// Why the model could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// A table row with no known semantics (signature `-` in bf70x_rom.tsv).
    Unmodelled { name: &'static str },
    /// An address in the ROM that is no known entry point.
    UnknownEntry,
    /// The core came back to [`RESUME`] with no boot in progress.
    NoKernel,
    /// A boot mode the model does not implement (`RCU0_STAT.BMODE`).
    BootMode(u32),
    /// SPI-slave boot without a slave link configured.
    NoSlaveLink,
    /// An SPI slave boot command byte other than single-bit 0x03 (HRM 36-27, Table 36-24,
    /// SPICMD): the dual and quad switches are not modelled, and any other byte is no command.
    SpiCmd { code: u8 },
    /// A parameter or stream feature outside the modelled surface.
    Unsupported(String),
    /// A bad LDR block header.
    Ldr(ldr::LdrError),
    /// A bus access the model made faulted.
    Bus(BusFault),
    /// A DMA channel the boot process uses ended in error, as text for the report: on the
    /// hardware the ROM's error handler ends in an endless loop (HRM 36-58).
    DmaError(String),
    /// A model-only guard (a runaway string scan, an oversized switch table).
    Guard(&'static str),
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopReason::Unmodelled { name } => write!(f, "ROM routine {name} is not modelled"),
            StopReason::UnknownEntry => write!(f, "no ROM entry point is known here"),
            StopReason::NoKernel => write!(f, "return to the boot kernel with no boot in progress"),
            StopReason::BootMode(m) => write!(f, "boot mode {m} is not modelled"),
            StopReason::NoSlaveLink => write!(f, "SPI-slave boot needs a slave link"),
            StopReason::SpiCmd { code } => {
                write!(f, "SPI slave boot command {code:#04x} is not modelled")
            }
            StopReason::Unsupported(s) => write!(f, "{s}"),
            StopReason::Ldr(e) => write!(f, "{e}"),
            StopReason::Bus(e) => write!(f, "{e}"),
            StopReason::DmaError(s) => write!(f, "{s}"),
            StopReason::Guard(s) => write!(f, "{s}"),
        }
    }
}

/// Where the model stopped and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomStop {
    /// The PC in the ROM.
    pub pc: u32,
    /// Why.
    pub reason: StopReason,
}

impl std::fmt::Display for RomStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rom model at {:08x}: {}", self.pc, self.reason)
    }
}

/// What one model call did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The core continues at its (updated) PC.
    Continue,
    /// The model waits for input (the slave's boot stream); the PC is [`RESUME`], call again
    /// once time has passed.
    Wait,
    /// The model cannot continue.
    Stop(RomStop),
}

/// The ROM back end of one core.
pub enum Rom {
    /// A user-supplied image, executed by the core.
    Image(RomImage),
    /// The functional model.
    Model(RomModel),
}

impl Rom {
    /// The image at `$OPXY_IMAGES/rom/bf70x_rom.bin` under `images_dir` when it exists (the
    /// preferred back end), else `model`.
    pub fn select(
        images_dir: Option<&std::path::Path>,
        model: RomModel,
    ) -> Result<Rom, RomImageError> {
        if let Some(dir) = images_dir {
            let p = dir.join(IMAGE_PATH);
            if p.is_file() {
                return Ok(Rom::Image(RomImage::load(&p)?));
            }
        }
        Ok(Rom::Model(model))
    }

    /// Whether this is the functional model.
    pub fn is_model(&self) -> bool {
        matches!(self, Rom::Model(_))
    }

    /// Put the back end into a core and its bus: an image is loaded into the ROM region and
    /// the core is returned as it is; the model maps its [`data`] and wraps the core in a
    /// [`RomCore`].
    pub fn attach(
        self,
        cpu: Box<dyn Cpu>,
        bus: &mut bus::SystemBus,
    ) -> Result<Box<dyn Cpu>, bus::BusError> {
        match self {
            Rom::Image(img) => {
                img.install(bus)?;
                Ok(cpu)
            }
            Rom::Model(m) => {
                data::install(bus)?;
                Ok(Box::new(RomCore::new(cpu, m)))
            }
        }
    }
}
