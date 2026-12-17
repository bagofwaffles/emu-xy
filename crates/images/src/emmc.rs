//! The slave CPU's eMMC: the geometry the firmware requires, the OS boot-partition records, a
//! sparse container for a whole card (boot partitions 1 and 2 and the user area), and the
//! builder behind `opxy-mkemmc`.
//!
//! Geometry, with the firmware references it is read from (OS addresses and bootloader function
//! names, observed on the firmware):
//!
//! | Property | Value | Where |
//! | --- | --- | --- |
//! | Sector | 512 bytes | OS `8c04a5f4`/`8c04a680` (CMD17/CMD18 with block size `0x200`); bootloader `rsi_read_block_impl`; `disk_ioctl` GET_SECTOR_SIZE (OS `8d4f991c`) |
//! | User area | `0x1cf8000` sectors | asserted by `yaffs_te_emmc_open` (OS `8d4fe068`, `yaffs_te_drv.c:130`) on `rsi_get_sector_count` (OS `8c04b6c0`: EXT_CSD SEC_COUNT) |
//! | Erase group | `0x400` sectors | asserted by `yaffs_te_emmc_open` (`yaffs_te_drv.c:131`) on OS `8c04a368` |
//! | Optimal write size | divides 8 | asserted by `yaffs_te_emmc_open` (`yaffs_te_drv.c:132`) on EXT_CSD[265] (OS `8c04a350`) |
//! | Boot partition | EXT_CSD[226] × 128 KiB, read from the card | OS `8c04b760`, bootloader `rsi_get_boot_partition_size`; not fixed by the firmware |
//! | yaffs2 | user sectors `0`–`0x47ffff` (blocks 0–`0x11ff`, 8 sectors per chunk) | `yaffs_te_mount` (OS `8d4fe514`) |
//! | FAT | `0x1000000` sectors; FatFs sector s at user sector s + `0x1000000` for s < `0xcf8000`, else s | `disk_ioctl` GET_SECTOR_COUNT; OS `8d4f98a0` |
//!
//! The boot partition size is the card's: the firmware only bounds it. `mmc_write_os` refuses an
//! OS when `len + 0x200` exceeds it, `boot_os` loads at most 8 MB, and the upgrade
//! (`upgrade_blackfin_os`) accepts at most `0x800000` bytes; so a card that takes every OS the
//! firmware accepts has at least `0x800200` bytes, i.e. `BOOT_SIZE_MULT` ≥ 65. That is the default
//! here ([`DEFAULT_BOOT_SIZE_MULT`]); a unit's log line "boot partition size: %dkB" would give the
//! real value.
//!
//! The OS header (`mmc_os_header`, observed on the firmware): sector 0 of a boot partition holds `{u32 format, u32 length, u32 crc, u8 active,
//! u8 encrypted}` and zeros to 512 bytes; the LDR follows from sector 1. `mmc_load_os` reads
//! partition 1's header, falls back to partition 2 when it is not active, loads
//! `(length >> 9) + 1` sectors from sector 1, decrypts when `encrypted` (and format ≥ 2), and
//! checks the CRC-32 of the plaintext. `mmc_write_os` writes format 3 and, after writing one
//! partition, erases sector 0 of the other, so exactly one partition is active.

use crate::fat::{self, FatLayout, FatReader};
use crate::ldr::Ldr;
use crate::le::{put_u32, put_u64, u32_at, u64_at};
use crate::sparse::{Sparse, PAGE};
use crate::yaffs::{self, Attrs, ScannedVolume, TreeOptions, VolumeBuilder};
use std::fmt;
use std::path::{Path, PathBuf};

// observed: OS 8c04a5f4/8c04a680 transfer 0x200-byte blocks; disk_ioctl GET_SECTOR_SIZE (OS 8d4f991c).
pub const SECTOR: usize = 512;
// observed: yaffs_te_emmc_open (OS 8d4fe068, yaffs_te_drv.c:130) asserts this sector count.
pub const USER_SECTORS: u64 = 0x1cf_8000;
// observed: yaffs_te_emmc_open (yaffs_te_drv.c:131) asserts this erase group (OS 8c04a368).
pub const ERASE_GROUP_SECTORS: u32 = 0x400;
/// EXT_CSD[226] unit.
// observed: rsi_get_boot_partition_size (OS 8c04b760): EXT_CSD[226] * 0x20000.
pub const BOOT_SIZE_UNIT: u64 = 0x2_0000;
pub const DEFAULT_BOOT_SIZE_MULT: u8 = 65;
/// Largest OS `boot_os` loads (`mmc_load_os(0x8a000000, 8 MB)`) and the upgrade accepts.
// observed: boot_os calls mmc_load_os(0x8a000000, 0x800000); upgrade_blackfin_os limit 0x800000.
pub const OS_MAX: usize = 0x80_0000;
/// `mmc_write_os` refuses `len + 0x200 < 10000`.
// observed: mmc_write_os logs "data len error" when len + 0x200 < 10000.
pub const OS_MIN_WITH_HEADER: usize = 10000;
// observed: mmc_write_os writes format 3 (mmc_os_header).
pub const OS_FORMAT: u32 = 3;
/// The yaffs2 volume: user sectors from 0, `0x1200` blocks of `0x400` sectors.
// observed: yaffs_te_mount (OS 8d4fe514) installs /yaffs2 on blocks 0..0x11ff from sector 0.
pub const YAFFS_FIRST_SECTOR: u64 = 0;
pub const YAFFS_SECTORS: u64 = (yaffs::VOLUME_BLOCKS * yaffs::BLOCK_BYTES / SECTOR) as u64;
/// The FAT volume's size in FatFs sectors and the rotation point of its mapping.
// observed: disk_ioctl GET_SECTOR_COUNT (OS 8d4f991c) answers 0x1000000.
pub const FAT_SECTORS: u32 = 0x100_0000;
pub const FAT_ROTATE: u64 = 0xcf_8000;

/// The user-area sector holding FatFs sector `s` (OS `8d4f98a0`).
// observed: fat_diskio.cpp's mapping, OS 8d4f98a0: s + (s < 0xcf8000) * 0x1000000.
pub fn fat_to_user(s: u64) -> u64 {
    if s < FAT_ROTATE {
        s + 0x100_0000
    } else {
        s
    }
}

/// eMMC partitions, numbered as `emmc_select_partition` (EXT_CSD[179] PARTITION_ACCESS) numbers
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Partition {
    User = 0,
    Boot1 = 1,
    Boot2 = 2,
}

impl Partition {
    pub const ALL: [Partition; 3] = [Partition::User, Partition::Boot1, Partition::Boot2];

    pub fn from_index(i: u32) -> Option<Partition> {
        Partition::ALL.get(i as usize).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Partition::User => "user",
            Partition::Boot1 => "boot1 (A)",
            Partition::Boot2 => "boot2 (B)",
        }
    }
}

#[derive(Debug)]
pub enum EmmcError {
    Container(String),
    Os(String),
    Yaffs(yaffs::YaffsError),
    Fat(fat::FatError),
    Io(std::io::Error),
}

impl fmt::Display for EmmcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EmmcError::Container(s) => write!(f, "eMMC image: {s}"),
            EmmcError::Os(s) => write!(f, "OS image: {s}"),
            EmmcError::Yaffs(e) => write!(f, "yaffs2 volume: {e}"),
            EmmcError::Fat(e) => write!(f, "FAT volume: {e}"),
            EmmcError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for EmmcError {}

impl From<std::io::Error> for EmmcError {
    fn from(e: std::io::Error) -> Self {
        EmmcError::Io(e)
    }
}
impl From<yaffs::YaffsError> for EmmcError {
    fn from(e: yaffs::YaffsError) -> Self {
        EmmcError::Yaffs(e)
    }
}
impl From<fat::FatError> for EmmcError {
    fn from(e: fat::FatError) -> Self {
        EmmcError::Fat(e)
    }
}

/// The card's geometry as the container records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub sector_size: u32,
    pub user_sectors: u64,
    pub boot_size_mult: u8,
    pub erase_group_sectors: u32,
}

impl Geometry {
    /// The geometry the OP-XY's firmware asserts, with the given boot partition size.
    pub fn opxy(boot_size_mult: u8) -> Geometry {
        Geometry {
            sector_size: SECTOR as u32,
            user_sectors: USER_SECTORS,
            boot_size_mult,
            erase_group_sectors: ERASE_GROUP_SECTORS,
        }
    }

    pub fn boot_sectors(&self) -> u64 {
        self.boot_size_mult as u64 * BOOT_SIZE_UNIT / SECTOR as u64
    }

    pub fn sectors(&self, p: Partition) -> u64 {
        match p {
            Partition::User => self.user_sectors,
            _ => self.boot_sectors(),
        }
    }

    /// What `yaffs_te_emmc_open` asserts (the optimal write size is the device model's).
    pub fn firmware_problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.sector_size != SECTOR as u32 {
            v.push(format!("sector size {} is not 512", self.sector_size));
        }
        if self.user_sectors != USER_SECTORS {
            v.push(format!(
                "user area {:#x} sectors; yaffs_te_emmc_open asserts {USER_SECTORS:#x}",
                self.user_sectors
            ));
        }
        if self.erase_group_sectors != ERASE_GROUP_SECTORS {
            v.push(format!(
                "erase group {:#x}; yaffs_te_emmc_open asserts {ERASE_GROUP_SECTORS:#x}",
                self.erase_group_sectors
            ));
        }
        v
    }
}

/// `mmc_os_header`, sector 0 of a boot partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OsHeader {
    pub format: u32,
    pub length: u32,
    pub crc: u32,
    pub active: u8,
    pub encrypted: u8,
}

impl OsHeader {
    /// The header `mmc_write_os` writes for a plaintext image.
    pub fn for_image(ldr: &[u8]) -> OsHeader {
        OsHeader {
            format: OS_FORMAT,
            length: ldr.len() as u32,
            crc: crate::crc32::crc32(ldr),
            active: 1,
            encrypted: 0,
        }
    }

    // observed: mmc_os_header: format +0, length +4, crc +8, active +0xc, encrypted +0xd, zero to 0x200 (g_mmc_os_header, bootloader 0x11802920).
    pub fn encode(&self) -> [u8; SECTOR] {
        let mut b = [0u8; SECTOR];
        put_u32(&mut b, 0, self.format);
        put_u32(&mut b, 4, self.length);
        put_u32(&mut b, 8, self.crc);
        b[12] = self.active;
        b[13] = self.encrypted;
        b
    }

    pub fn decode(b: &[u8]) -> OsHeader {
        OsHeader {
            format: u32_at(b, 0),
            length: u32_at(b, 4),
            crc: u32_at(b, 8),
            active: b[12],
            encrypted: b[13],
        }
    }
}

/// A whole card: three partitions, each a sparse store; unwritten sectors read as zero.
#[derive(Clone, Debug)]
pub struct EmmcImage {
    pub geometry: Geometry,
    parts: [Sparse; 3],
}

const MAGIC: &[u8; 8] = b"OPXYEMMC";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 64;
const EXTENT_LEN: usize = 32;

/// One stored run of a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub partition: Partition,
    pub first_sector: u64,
    pub sectors: u64,
    pub file_offset: u64,
}

impl EmmcImage {
    pub fn new(geometry: Geometry) -> EmmcImage {
        EmmcImage {
            geometry,
            parts: [Sparse::new(), Sparse::new(), Sparse::new()],
        }
    }

    /// Writes `data` (a whole number of sectors or not) at sector `lba` of `p`.
    pub fn write(&mut self, p: Partition, lba: u64, data: &[u8]) {
        let end = lba * SECTOR as u64 + data.len() as u64;
        assert!(
            end <= self.geometry.sectors(p) * SECTOR as u64,
            "write past the end of {}",
            p.name()
        );
        self.parts[p as usize].write(lba * SECTOR as u64, data);
    }

    /// Reads sectors from `lba` of `p` into `buf` (holes read as zero).
    pub fn read(&self, p: Partition, lba: u64, buf: &mut [u8]) {
        self.parts[p as usize].read(lba * SECTOR as u64, buf);
    }

    pub fn read_sectors(&self, p: Partition, lba: u64, n: usize) -> Vec<u8> {
        self.parts[p as usize].read_vec(lba * SECTOR as u64, n * SECTOR)
    }

    pub fn partition(&self, p: Partition) -> &Sparse {
        &self.parts[p as usize]
    }

    /// Replaces partition `p`'s contents with `s` (the window's stored user area,
    /// `docs/images.md` "The storage browser").
    pub fn set_partition(&mut self, p: Partition, s: Sparse) {
        self.parts[p as usize] = s;
    }

    /// Partition `p`'s contents, taken out of the image.
    pub fn into_partition(self, p: Partition) -> Sparse {
        let [a, b, c] = self.parts;
        match p {
            Partition::User => a,
            Partition::Boot1 => b,
            Partition::Boot2 => c,
        }
    }

    /// The stored runs, in partition then sector order, with the offsets `to_bytes` gives them.
    pub fn extents(&self) -> Vec<Extent> {
        let mut v = Vec::new();
        for p in Partition::ALL {
            for (off, len) in self.parts[p as usize].runs() {
                v.push(Extent {
                    partition: p,
                    first_sector: off / SECTOR as u64,
                    sectors: len / SECTOR as u64,
                    file_offset: 0,
                });
            }
        }
        let mut pos = (HEADER_LEN + v.len() * EXTENT_LEN).next_multiple_of(SECTOR) as u64;
        for e in &mut v {
            e.file_offset = pos;
            pos += e.sectors * SECTOR as u64;
        }
        v
    }

    /// The container: a 64-byte header, the extent table, then each extent's sectors.
    pub fn to_bytes(&self) -> Vec<u8> {
        let ext = self.extents();
        let data_start = ext
            .first()
            .map_or(HEADER_LEN.next_multiple_of(SECTOR) as u64, |e| {
                e.file_offset
            });
        let total = ext
            .last()
            .map_or(data_start, |e| e.file_offset + e.sectors * SECTOR as u64);
        let mut out = vec![0u8; total as usize];
        out[0..8].copy_from_slice(MAGIC);
        put_u32(&mut out, 8, VERSION);
        put_u32(&mut out, 12, self.geometry.sector_size);
        put_u64(&mut out, 16, self.geometry.user_sectors);
        put_u64(&mut out, 24, self.geometry.boot_sectors());
        put_u32(&mut out, 32, self.geometry.erase_group_sectors);
        out[36] = self.geometry.boot_size_mult;
        out[37] = 0; // erased value
        put_u32(&mut out, 40, ext.len() as u32);
        put_u64(&mut out, 48, data_start);
        for (i, e) in ext.iter().enumerate() {
            let o = HEADER_LEN + i * EXTENT_LEN;
            put_u32(&mut out, o, e.partition as u32);
            put_u64(&mut out, o + 8, e.first_sector);
            put_u64(&mut out, o + 16, e.sectors);
            put_u64(&mut out, o + 24, e.file_offset);
            let src = self.parts[e.partition as usize].read_vec(
                e.first_sector * SECTOR as u64,
                (e.sectors as usize) * SECTOR,
            );
            let fo = e.file_offset as usize;
            out[fo..fo + src.len()].copy_from_slice(&src);
        }
        out
    }

    /// Parses a container, checking that every extent lies inside its partition and the file,
    /// and that extents do not overlap.
    pub fn from_bytes(b: &[u8]) -> Result<EmmcImage, EmmcError> {
        let bad = |s: &str| EmmcError::Container(s.to_string());
        if b.len() < HEADER_LEN || &b[0..8] != MAGIC {
            return Err(bad("not an opxy eMMC container (magic)"));
        }
        if u32_at(b, 8) != VERSION {
            return Err(bad("unsupported container version"));
        }
        let mult = b[36];
        let geometry = Geometry {
            sector_size: u32_at(b, 12),
            user_sectors: u64_at(b, 16),
            boot_size_mult: mult,
            erase_group_sectors: u32_at(b, 32),
        };
        if geometry.sector_size != SECTOR as u32 {
            return Err(bad("sector size is not 512"));
        }
        if u64_at(b, 24) != geometry.boot_sectors() {
            return Err(bad("boot partition size disagrees with BOOT_SIZE_MULT"));
        }
        if b[37] != 0 {
            return Err(bad("erased value is not 0"));
        }
        let n = u32_at(b, 40) as usize;
        if HEADER_LEN + n * EXTENT_LEN > b.len() {
            return Err(bad("extent table past the end"));
        }
        let mut img = EmmcImage::new(geometry);
        let mut last: Option<(Partition, u64)> = None;
        for i in 0..n {
            let o = HEADER_LEN + i * EXTENT_LEN;
            let p = Partition::from_index(u32_at(b, o)).ok_or_else(|| bad("bad partition"))?;
            let first = u64_at(b, o + 8);
            let count = u64_at(b, o + 16);
            let fo = u64_at(b, o + 24);
            let end = first
                .checked_add(count)
                .filter(|&e| e <= geometry.sectors(p))
                .ok_or_else(|| bad("extent past the end of its partition"))?;
            if let Some((lp, le)) = last {
                if lp > p || (lp == p && le > first) {
                    return Err(bad("extents out of order or overlapping"));
                }
            }
            last = Some((p, end));
            let len = (count as usize)
                .checked_mul(SECTOR)
                .ok_or_else(|| bad("extent too large"))?;
            let data = b
                .get(fo as usize..fo as usize + len)
                .ok_or_else(|| bad("extent data past the end of the file"))?;
            img.parts[p as usize].write(first * SECTOR as u64, data);
        }
        Ok(img)
    }

    pub fn write_to(&self, path: &Path) -> Result<(), EmmcError> {
        std::fs::write(path, self.to_bytes())?;
        Ok(())
    }

    pub fn open(path: &Path) -> Result<EmmcImage, EmmcError> {
        EmmcImage::from_bytes(&std::fs::read(path)?)
    }

    /// The header in sector 0 of a boot partition.
    pub fn os_header(&self, p: Partition) -> OsHeader {
        OsHeader::decode(&self.read_sectors(p, 0, 1))
    }

    /// Loads the OS as `mmc_load_os(dest, OS_MAX)` does: boot partition 1, else 2 when 1 is not
    /// active; `(length >> 9) + 1` sectors from sector 1; the CRC over `length` bytes. Encrypted
    /// images are refused (the key is the unit's own, in OTP). Returns the partition, its header
    /// and the image.
    // observed: mmc_load_os (bootloader 88a07240): partition 1, then 2 when active == 0; (length >> 9) + 1 sectors from 1; bf_crc32.
    pub fn load_os(&self) -> Result<(Partition, OsHeader, Vec<u8>), EmmcError> {
        let mut p = Partition::Boot1;
        let mut h = self.os_header(p);
        if h.active == 0 {
            p = Partition::Boot2;
            h = self.os_header(p);
            if h.active == 0 {
                return Err(EmmcError::Os("failed to find any active firmware".into()));
            }
        }
        let encrypted = h.format >= 2 && h.encrypted != 0;
        if encrypted {
            return Err(EmmcError::Os(
                "the active image is encrypted (needs the unit's OTP key)".into(),
            ));
        }
        if h.length as usize > OS_MAX {
            return Err(EmmcError::Os(format!(
                "os too large {} > {OS_MAX}",
                h.length
            )));
        }
        let sectors = (h.length as usize >> 9) + 1;
        if 1 + sectors as u64 > self.geometry.boot_sectors() {
            return Err(EmmcError::Os("image runs past the boot partition".into()));
        }
        let mut data = self.read_sectors(p, 1, sectors);
        data.truncate(h.length as usize);
        let crc = crate::crc32::crc32(&data);
        if crc != h.crc {
            return Err(EmmcError::Os(format!(
                "calculated crc {crc:#010x} doesnt match stored {:#010x}",
                h.crc
            )));
        }
        Ok((p, h, data))
    }

    /// Reads the yaffs2 volume back.
    pub fn scan_yaffs(&self) -> ScannedVolume {
        let user = &self.parts[Partition::User as usize];
        ScannedVolume::scan_sparse(
            user,
            YAFFS_FIRST_SECTOR * SECTOR as u64,
            yaffs::VOLUME_BLOCKS,
        )
    }

    /// Reads FatFs sector `s` of the FAT volume through the OS's mapping.
    pub fn read_fat_sector(&self, s: u64, buf: &mut [u8]) {
        assert!(buf.len().is_multiple_of(SECTOR));
        for (i, chunk) in buf.chunks_mut(SECTOR).enumerate() {
            self.read(Partition::User, fat_to_user(s + i as u64), chunk);
        }
    }

    /// Opens the FAT volume as FatFs would (MBR or VBR at FatFs sector 0). `Ok(None)` when FatFs
    /// sector 0 is blank (the OS then formats the volume itself).
    pub fn fat_volume(&self) -> Result<Option<(u64, CardFatReader<'_>)>, EmmcError> {
        let mut s0 = [0u8; SECTOR];
        self.read_fat_sector(0, &mut s0);
        if s0.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let base = fat::find_volume(|s, b| self.read_fat_sector(s, b))?;
        let read: SectorFn<'_> = Box::new(move |s, b| self.read_fat_sector(base + s, b));
        let r = FatReader::open(read)?;
        Ok(Some((base, r)))
    }
}

/// A reader over the card's FAT volume (FatFs sectors from the volume's boot sector).
pub type CardFatReader<'a> = FatReader<SectorFn<'a>>;
/// A sector reader: `(sector, buffer)`.
pub type SectorFn<'a> = Box<dyn Fn(u64, &mut [u8]) + 'a>;

/// What to put on the FAT volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FatMode {
    /// Leave it erased; the OS formats it on its first mount ("mount failed ... format").
    Erased,
    /// Formatted as the OS's `f_mkfs` + `f_setlabel("XY")` would, with the volume serial `vsn`,
    /// optionally holding the contents of a host directory (entries stamped `time`).
    Format {
        vsn: u32,
        dir: Option<PathBuf>,
        time: u32,
    },
}

/// The default FAT volume serial: FatFs's `get_fattime()` at 1980-01-01 00:00:00 (the FAT
/// epoch) plus the volume size, as `f_mkfs` computes it.
pub fn default_fat_vsn() -> u32 {
    let l = FatLayout::os_samples_volume(FAT_SECTORS, 2, ERASE_GROUP_SECTORS, 0)
        .expect("the OS layout is valid");
    fat::fat_time(1980, 1, 1, 0, 0, 0).wrapping_add(l.total_sectors)
}

/// Inputs to [`build`].
#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// The OS LDR for boot partition 1 (A).
    pub os_a: Vec<u8>,
    /// The OS LDR for boot partition 2 (B); `None` writes the same image to both.
    pub os_b: Option<Vec<u8>>,
    /// Which partition carries the active header; the other's sector 0 stays erased.
    pub active: Partition,
    pub boot_size_mult: u8,
    /// Host directory for the yaffs2 volume, placed under `content_at` (a `/`-separated path of
    /// directories, empty for the root).
    pub content: Option<PathBuf>,
    pub content_at: String,
    pub tree: TreeOptions,
    /// Time stamped on every yaffs2 object (seconds since 1970).
    pub yaffs_time: u32,
    pub fat: FatMode,
}

/// What [`build`] made.
#[derive(Clone, Debug)]
pub struct BuildReport {
    pub os_a_len: usize,
    pub os_b_len: usize,
    pub yaffs: yaffs::BuildStats,
    pub fat: Option<FatLayout>,
}

fn check_os(ldr: &[u8], g: &Geometry, which: &str) -> Result<(), EmmcError> {
    let l = Ldr::parse(ldr).map_err(|e| EmmcError::Os(format!("{which}: {e}")))?;
    if l.final_block().is_none() {
        return Err(EmmcError::Os(format!("{which}: no FINAL block")));
    }
    if ldr.len() > OS_MAX {
        return Err(EmmcError::Os(format!(
            "{which}: {:#x} bytes, more than mmc_load_os loads ({OS_MAX:#x})",
            ldr.len()
        )));
    }
    if ldr.len() + SECTOR < OS_MIN_WITH_HEADER {
        return Err(EmmcError::Os(format!(
            "{which}: too short for mmc_write_os"
        )));
    }
    let room = g.boot_sectors() as usize * SECTOR;
    if ldr.len() + SECTOR > room {
        return Err(EmmcError::Os(format!(
            "{which}: {:#x} bytes + header do not fit a {room:#x}-byte boot partition",
            ldr.len()
        )));
    }
    Ok(())
}

/// Builds a card: the OS in both boot partitions (header on the active one), the yaffs2 volume
/// from a content directory, the FAT volume above it.
pub fn build(opt: &BuildOptions) -> Result<(EmmcImage, BuildReport), EmmcError> {
    let g = Geometry::opxy(opt.boot_size_mult);
    if !matches!(opt.active, Partition::Boot1 | Partition::Boot2) {
        return Err(EmmcError::Os(
            "the active partition must be boot1 or boot2".into(),
        ));
    }
    let os_b = opt.os_b.as_ref().unwrap_or(&opt.os_a);
    check_os(&opt.os_a, &g, "OS A")?;
    check_os(os_b, &g, "OS B")?;
    let mut img = EmmcImage::new(g);
    for (p, ldr) in [(Partition::Boot1, &opt.os_a), (Partition::Boot2, os_b)] {
        img.write(p, 1, ldr);
        if p == opt.active {
            img.write(p, 0, &OsHeader::for_image(ldr).encode());
        }
    }

    let mut vb = VolumeBuilder::new(yaffs::VOLUME_BLOCKS, Attrs::at(opt.yaffs_time));
    if let Some(dir) = &opt.content {
        let mut parent = yaffs::OBJ_ROOT;
        for part in opt.content_at.split('/').filter(|s| !s.is_empty()) {
            parent = vb.mkdir(parent, part.as_bytes())?;
        }
        vb.add_tree(parent, dir, opt.tree)?;
    }
    let ystats = vb.stats();
    let ysparse = vb.finish();
    for (off, page) in ysparse.nonzero_pages() {
        img.write(
            Partition::User,
            YAFFS_FIRST_SECTOR + off / SECTOR as u64,
            page,
        );
    }

    let fat_layout = match &opt.fat {
        FatMode::Erased => None,
        FatMode::Format { vsn, dir, time } => {
            let (l, drive) =
                fat::format_os_samples_volume(FAT_SECTORS, *vsn, dir.as_deref(), opt.tree, *time)?;
            const _: () = assert!(FAT_ROTATE.is_multiple_of((PAGE / SECTOR) as u64));
            for (off, page) in drive.nonzero_pages() {
                let s = off / SECTOR as u64;
                img.write(Partition::User, fat_to_user(s), page);
            }
            Some(l)
        }
    };
    let report = BuildReport {
        os_a_len: opt.os_a.len(),
        os_b_len: os_b.len(),
        yaffs: ystats,
        fat: fat_layout,
    };
    Ok((img, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic OS: the synthetic LDR padded with an IGNORE-free data block to pass
    /// `mmc_write_os`'s minimum.
    fn fake_os() -> Vec<u8> {
        let mut l = crate::ldr::tests::synthetic();
        l.blocks[5].payload = (0..12000u32).map(|i| (i * 13) as u8).collect();
        l.blocks[5].header.count = 12000;
        l.blocks.truncate(7);
        l.blocks[6].trailer.clear();
        l.to_bytes()
    }

    fn opts(active: Partition) -> BuildOptions {
        BuildOptions {
            os_a: fake_os(),
            os_b: None,
            active,
            boot_size_mult: DEFAULT_BOOT_SIZE_MULT,
            content: None,
            content_at: "content".into(),
            tree: TreeOptions::default(),
            yaffs_time: 0,
            fat: FatMode::Erased,
        }
    }

    #[test]
    fn geometry() {
        let g = Geometry::opxy(DEFAULT_BOOT_SIZE_MULT);
        assert!(g.firmware_problems().is_empty());
        assert!(g.boot_sectors() as usize * SECTOR >= OS_MAX + SECTOR);
        assert!(64u64 * BOOT_SIZE_UNIT < (OS_MAX + SECTOR) as u64);
        assert_eq!(YAFFS_SECTORS, 0x48_0000);
        assert_eq!(fat_to_user(0), 0x100_0000);
        assert_eq!(fat_to_user(FAT_ROTATE - 1), 0x1cf_7fff);
        assert_eq!(fat_to_user(FAT_ROTATE), FAT_ROTATE);
        assert_eq!(fat_to_user(FAT_SECTORS as u64 - 1), 0xff_ffff);
        const { assert!(YAFFS_SECTORS <= FAT_ROTATE) };
    }

    #[test]
    fn boot_partitions_like_mmc_write_os() {
        for active in [Partition::Boot1, Partition::Boot2] {
            let (img, _) = build(&opts(active)).unwrap();
            let (p, h, data) = img.load_os().unwrap();
            assert_eq!(p, active);
            assert_eq!(data, fake_os());
            assert_eq!(h.format, 3);
            let other = if active == Partition::Boot1 {
                Partition::Boot2
            } else {
                Partition::Boot1
            };
            assert!(img.read_sectors(other, 0, 1).iter().all(|&b| b == 0));
            assert_eq!(img.read_sectors(other, 1, 1), fake_os()[..SECTOR].to_vec());
            // Round trip through the container.
            let back = EmmcImage::from_bytes(&img.to_bytes()).unwrap();
            assert_eq!(back.load_os().unwrap().0, active);
        }
    }

    #[test]
    fn load_os_rejects() {
        let (mut img, _) = build(&opts(Partition::Boot1)).unwrap();
        img.write(Partition::Boot1, 3, &[0x55]);
        assert!(matches!(img.load_os(), Err(EmmcError::Os(m)) if m.contains("crc")));
        let mut none = EmmcImage::new(Geometry::opxy(DEFAULT_BOOT_SIZE_MULT));
        none.write(Partition::Boot1, 1, &fake_os());
        assert!(none.load_os().is_err());
        let mut o = opts(Partition::Boot1);
        o.boot_size_mult = 0;
        assert!(build(&o).is_err());
        o.boot_size_mult = DEFAULT_BOOT_SIZE_MULT;
        o.os_a.truncate(100);
        assert!(build(&o).is_err());
    }

    #[test]
    fn container_checks() {
        let (img, _) = build(&opts(Partition::Boot1)).unwrap();
        let b = img.to_bytes();
        assert!(EmmcImage::from_bytes(&b[..b.len() - 1]).is_err());
        let mut m = b.clone();
        m[0] = b'X';
        assert!(EmmcImage::from_bytes(&m).is_err());
        let mut m = b.clone();
        put_u64(&mut m, HEADER_LEN + 8, img.geometry.boot_sectors()); // first extent past end
        assert!(EmmcImage::from_bytes(&m).is_err());
    }
}
