//! The user-supplied ROM image back end.
//!
//! A dump of the BF703's boot ROM, read from a file at run time (`$OPXY_IMAGES/rom/bf70x_rom.bin`
//! by convention, CONTRIBUTING.md) and loaded into the ROM region at `0x04000000`, where the
//! core executes it. Nothing of it is in this repository. The ROM's size is HRM unverified;
//! the window is 512 KB (`bus::memmap::BOOT_ROM`); an image may be shorter (the rest reads as
//! zero) but not longer.

use crate::{ROM_BASE, ROM_END};
use std::path::Path;

/// A ROM image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomImage {
    bytes: Vec<u8>,
}

/// Why an image was refused.
#[derive(Debug)]
pub enum RomImageError {
    /// The file could not be read.
    Io(std::io::Error),
    /// Empty, or larger than the ROM window.
    Size(usize),
}

impl std::fmt::Display for RomImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RomImageError::Io(e) => write!(f, "ROM image: {e}"),
            RomImageError::Size(n) => write!(
                f,
                "ROM image of {n} bytes: must be 1 to {} bytes",
                ROM_END - ROM_BASE
            ),
        }
    }
}

impl std::error::Error for RomImageError {}

impl RomImage {
    /// From bytes.
    pub fn new(bytes: Vec<u8>) -> Result<RomImage, RomImageError> {
        if bytes.is_empty() || bytes.len() > (ROM_END - ROM_BASE) as usize {
            return Err(RomImageError::Size(bytes.len()));
        }
        Ok(RomImage { bytes })
    }

    /// From a file.
    pub fn load(path: &Path) -> Result<RomImage, RomImageError> {
        RomImage::new(std::fs::read(path).map_err(RomImageError::Io)?)
    }

    /// The bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Load into the bus's ROM region.
    pub fn install(&self, bus: &mut bus::SystemBus) -> Result<(), bus::BusError> {
        bus.load(ROM_BASE, &self.bytes)
    }
}
