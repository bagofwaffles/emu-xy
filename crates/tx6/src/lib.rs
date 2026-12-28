//! The TX-6 as a machine: an ADSP-BF703 and an nRF52840 with the parts on their board, which run
//! the firmware of the unit.
//!
//! The machine is in C (`machine/`): the peripherals of both chips, the Nordic's processor, the
//! boot ROM's functions and the board. Its Blackfin core is `cpu-bf`'s translator (`core.rs`).
//! [`Machine`] is the unit for a program around it, and [`Firmware`] puts its two flash memories
//! together from the files of a firmware: none of a unit's own data is needed.
//!
//! Its time goes in cycles of the Blackfin ([`HZ`]). A run depends on nothing but its input: the
//! same calls at the same cycles give the same pictures, sound and memories.

#[cfg(machine)]
mod core;
mod firmware;
mod machine;
#[cfg(not(machine))]
mod nothing;

pub use firmware::{Firmware, FLASH_SIZE, NORDIC_FLASH_SIZE};
pub use machine::{Config, Hands, Load, Machine, Shown, OUTS};

/// Whether the machine runs on this computer: where it is not built, [`Machine::open`] is an error.
pub const fn runs_here() -> bool {
    cfg!(machine)
}

/// The machine's clock: the Blackfin's core.
pub const HZ: u64 = 400_000_000;
/// Frames of sound a second, in and out.
pub const RATE: u32 = 48_000;
