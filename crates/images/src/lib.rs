#![forbid(unsafe_code)]
//! Image tooling for the OP-XY and the OP-1 Field: the formats the emulator loads at run time from paths the user
//! supplies. Nothing here embeds or derives from teenage engineering's images; the formats are
//! written from the firmware's observed behaviour (cited per module) and checked against the
//! maintainers' Python tools, which serve only as byte-exact oracles in the tests.
//!
//! - [`ldr`]: ADSP-BF70x LDR boot streams (parse and write).
//! - [`flash`]: the master's 1 MiB SPI NOR flash image, with the layout checks of
//!   the observed flash map and the slot the boot selector names, and [`flash::build`], a flash
//!   made from a bootloader with the emulator's own first stage ([`first_stage`]).
//! - [`yaffs`]: yaffs2 volumes in TE's eMMC format (writer and a reader for checking).
//! - [`fat`]: FAT12/16/32 volumes (writer, FatFs-compatible FAT32 format, reader).
//! - [`emmc`]: the eMMC geometry the firmware requires and a sparse container holding the boot
//!   partitions and the user area.
//! - [`model`]: which of the two units is meant.
//! - [`sparse`]: the sparse byte store the writers share.
//! - [`card`]: the card's two volumes as files and folders: list, read out, add, delete.
//! - [`crc32`]: zlib's CRC-32, which the firmware uses for flash slots and the eMMC OS header.

pub mod card;
pub mod changes;
pub mod crc32;
pub mod emmc;
pub mod fat;
pub mod first_stage;
pub mod flash;
pub mod ldr;
pub mod model;
pub mod sparse;
pub mod yaffs;

pub use model::Model;

/// Little-endian field helpers shared by the format modules.
pub(crate) mod le {
    pub fn u16_at(b: &[u8], o: usize) -> u16 {
        u16::from_le_bytes([b[o], b[o + 1]])
    }
    pub fn u32_at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }
    pub fn u64_at(b: &[u8], o: usize) -> u64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(&b[o..o + 8]);
        u64::from_le_bytes(a)
    }
    pub fn put_u16(b: &mut [u8], o: usize, v: u16) {
        b[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    pub fn put_u32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn put_u64(b: &mut [u8], o: usize, v: u64) {
        b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    }
}
