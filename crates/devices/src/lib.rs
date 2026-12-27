#![forbid(unsafe_code)]
//! `devices`: the OP-XY's and the OP-1 Field's peripheral models, one module per peripheral, each a [`bus::Device`]
//! (`docs/devices/README.md`). The **bootloader subset** is what the bootloader needs from the
//! chip, ported from the behaviour the maintainers' whole-image reference boot emulator
//! was verified with, so that an `mmr.log` written through
//! these models compares with the reference's under `boot_compare.py`.
//!
//! The bootloader subset:
//!
//! - [`sec`]: the system event controller (sources, the IVG11 latch, re-raise delivery, `CEC_SID`).
//! - [`dma`]: DMA channels 0–21 (register, autobuffer and descriptor modes; completion events).
//! - [`timer`]: the general-purpose timers (periodic data events, `DATA_ILAT`).
//! - [`gpio`]: ports A–C with input injection.
//! - [`pint`]: the pin interrupts PINT0/1.
//! - [`flash`]: the SPI NOR flash (commands and the per-run overlay).
//! - [`spi2`]: SPI2 with the flash on it and the memory-mapped window at `0x40000000`.
//! - [`spi0`]: SPI0, the master's link to the slave, with a scriptable peer.
//! - [`uart`]: UART0/1 registers and the scriptable serial peer (`uart_peer`, `inject`).
//! - [`link`]: the capture of the UART links' bytes (`link.log`).
//! - [`defaults`]: the status bits hardware sets by itself (`read_or`/`read_and`) and the
//!   post-INIT register state, as tables with their provenance.
//! - [`time`]: the reference's time policy (cycles per MMR read, per `IDLE`, per `CYCLES` read, the
//!   spin detector, forced ticks, events ordered with interrupts), a board-level type applied
//!   through hooks, never inside the bus.
//! - [`bootloader`]: the installer that wires the subset onto a [`bus::SystemBus`].
//!
//! Storage and links:
//!
//! - [`stream`]: the peripheral's side of a paced DMA channel (`dma::Dma::set_paced`).
//! - [`spi`]: a SPI controller in master or slave mode with paced DMA: SPI0 on the master and
//!   SPI2 on the slave, the two ends of the SPI bridge.
//! - [`bridge`]: the link between the cores: the shared word queues, the GPIO pin mirror, the
//!   boot ROM's `rom::SlaveLink` over the same link (`docs/devices/bridge.md`).
//! - [`rsi`]: MSI0, the eMMC host controller and the card behind it (`images::emmc`).
//! - [`sport`]: SPORT0/SPORT1 TDM at the frame rate, the inter-core TDM link, the codec port.
//! - [`twi`]: TWI0 and the codec, class-D amplifier, CS43131, CV regulator and CV DAC models.
//! - [`fm`]: the OP-1 Field's FM radio chip, on its TWI0.
//!
//! The rest of the chip (clocks, the DDR controller, reset, watchdog, RTC, memory DMA, the display,
//! the PSoC and Nordic peers) is installed by [`chip`]; the board wires [`crc`], [`core_timer`] and
//! [`usb`] itself.
//!
//! Provenance (CONTRIBUTING.md): the models cite the ADSP-BF70x Hardware Reference (HRM) by section
//! where they follow it. The first models were written before the HRM was at hand; a register
//! layout still marked **HRM unverified** rests on the observation named beside it: the reference's
//! model (its source lines are cited per module) and the bootloader's observed behaviour. Register
//! names were seeded from an unverified third-party name list and checked against the HRM.
//! Firmware-learned behaviour carries `// observed:`. Nothing from TE's images is embedded:
//! register values a model must accept are described, not copied.
//!
//! Determinism: no device reads host time, randomness or thread state; every map is a
//! `BTreeMap`; every order is derived from the inputs (`docs/interfaces.md`).

pub mod bootloader;
pub mod bridge;
pub mod can;
pub mod cgu;
pub mod chip;
pub mod core_timer;
pub mod crc;
pub mod defaults;
pub mod display;
pub mod dma;
pub mod dmc;
pub mod flash;
pub mod fm;
pub mod gpio;
pub mod link;
pub mod mdma;
pub mod nordic;
pub mod pint;
pub mod psoc;
pub mod psoc_boot;
pub mod rcu;
pub mod refboot;
pub mod rsi;
pub mod rtc;
pub mod script;
pub mod sec;
pub mod spi;
pub mod spi0;
pub mod spi2;
pub mod sport;
pub mod stream;
pub mod teserial;
pub mod time;
pub mod timer;
pub mod twi;
pub mod uart;
pub mod usb;
pub mod util;
pub mod wdog;

#[cfg(test)]
pub(crate) mod testutil;
