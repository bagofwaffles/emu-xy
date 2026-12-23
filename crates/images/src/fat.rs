//! FAT12/16/32 volumes: a writer over a sparse store, the FAT32 format the OS's FatFs `f_mkfs`
//! produces for its samples volume, and a reader for checking.
//!
//! Sources:
//! - the on-disk layout (boot sector/BPB, FSInfo and the backup at sectors 6 and 7, two FATs, the
//!   FAT12/16 fixed root directory or the FAT32 root cluster 2, 32-byte directory entries, LFN
//!   entries with the SFN checksum, the FAT sub-type by cluster count) as
//!   the maintainers' `make_fat_image.py` builds it; that tool is the byte-exact oracle for
//!   [`FatLayout::from_clusters`] and [`FatWriter`] in the tests;
//! - the OS's samples volume: `samples_fat32.cpp` (OS `8d4fdd1c`) formats it, when mounting fails
//!   (OS `8c0c164c`, "mount failed ... format and re..."), with FatFs R0.14b `f_mkfs` (OS
//!   `8c050454`) and the parameter block `{FM_FAT32, n_fat 2, align 0, n_root 0, au_size 0}`,
//!   then `f_setlabel("XY")` (OS `8c0500cc`); `disk_ioctl` (OS `8d4f991c`) answers 0x1000000
//!   sectors, 512-byte sectors and a 0x400-sector erase block; `create_partition` (OS
//!   `8c0502b0`) writes the MBR. [`FatLayout::os_samples_volume`] and [`format_os_samples_volume`]
//!   follow that code; they have no byte-exact oracle (see `docs/images.md`).

use crate::le::{put_u16, put_u32, u16_at, u32_at};
use crate::sparse::Sparse;
use crate::yaffs::{sorted_entries, TreeOptions};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub const SECTOR: usize = 512;
pub const DIRENT: usize = 32;
pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_VOLUME: u8 = 0x08;
pub const ATTR_DIR: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
pub const ATTR_LFN: u8 = 0x0f;

/// FatFs's sub-type limits (`MAX_FAT12`, `MAX_FAT16`, `MAX_FAT32`).
pub const MAX_FAT12: u32 = 0xff5;
pub const MAX_FAT16: u32 = 0xfff5;
pub const MAX_FAT32: u32 = 0x0fff_fff5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FatType {
    Fat12,
    Fat16,
    Fat32,
}

impl FatType {
    /// End-of-chain value as the oracle writes it.
    pub fn eoc(self) -> u32 {
        match self {
            FatType::Fat12 => 0xfff,
            FatType::Fat16 => 0xffff,
            FatType::Fat32 => 0x0fff_ffff,
        }
    }

    /// The sub-type FatFs gives a volume with `n` clusters.
    pub fn for_clusters(n: u32) -> FatType {
        if n <= MAX_FAT12 {
            FatType::Fat12
        } else if n <= MAX_FAT16 {
            FatType::Fat16
        } else {
            FatType::Fat32
        }
    }
}

#[derive(Debug)]
pub enum FatError {
    NoSpace,
    Name(String),
    Format(String),
    Io(std::io::Error),
}

impl fmt::Display for FatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FatError::NoSpace => write!(f, "FAT volume full"),
            FatError::Name(n) => write!(f, "unusable name: {n}"),
            FatError::Format(s) => write!(f, "not a FAT volume: {s}"),
            FatError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FatError {}

impl From<std::io::Error> for FatError {
    fn from(e: std::io::Error) -> Self {
        FatError::Io(e)
    }
}

impl From<crate::yaffs::YaffsError> for FatError {
    fn from(e: crate::yaffs::YaffsError) -> Self {
        match e {
            crate::yaffs::YaffsError::Io(e) => FatError::Io(e),
            other => FatError::Name(other.to_string()),
        }
    }
}

/// Everything the boot sector says, plus the derived regions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FatLayout {
    pub fat_type: FatType,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub n_fats: u8,
    pub root_entries: u16,
    pub total_sectors: u32,
    pub fat_sectors: u32,
    pub media: u8,
    pub sectors_per_track: u16,
    pub heads: u16,
    pub hidden_sectors: u32,
    pub jump: [u8; 3],
    pub oem: [u8; 8],
    pub drive_number: u8,
    pub volume_id: u32,
    pub volume_label: [u8; 11],
    pub fs_type_label: [u8; 8],
    /// FAT32 only.
    pub root_cluster: u32,
    pub fsinfo_sector: u16,
    pub backup_boot_sector: u16,
}

fn label11(s: &[u8]) -> [u8; 11] {
    let mut l = [b' '; 11];
    l[..s.len()].copy_from_slice(s);
    l
}

impl FatLayout {
    /// The layout `make_fat_image.py` derives from a cluster count: FAT size from the entry
    /// count, then the fixed root (FAT12/16), the data region and the total.
    pub fn from_clusters(
        fat_type: FatType,
        spc: u8,
        reserved: u16,
        n_fats: u8,
        root_entries: u16,
        clusters: u32,
    ) -> FatLayout {
        let nent = clusters + 2;
        let fat_bytes = match fat_type {
            FatType::Fat12 => (nent * 3).div_ceil(2),
            FatType::Fat16 => nent * 2,
            FatType::Fat32 => nent * 4,
        };
        let spf = fat_bytes.div_ceil(SECTOR as u32);
        let root_secs = (root_entries as u32 * DIRENT as u32).div_ceil(SECTOR as u32);
        let data = reserved as u32 + n_fats as u32 * spf + root_secs;
        let fat32 = fat_type == FatType::Fat32;
        FatLayout {
            fat_type,
            sectors_per_cluster: spc,
            reserved_sectors: reserved,
            n_fats,
            root_entries,
            total_sectors: data + clusters * spc as u32,
            fat_sectors: spf,
            media: 0xf8,
            sectors_per_track: 63,
            heads: 255,
            hidden_sectors: 0,
            jump: if fat32 {
                [0xeb, 0x58, 0x90]
            } else {
                [0xeb, 0x3c, 0x90]
            },
            oem: *b"MSDOS5.0",
            drive_number: 0x80,
            volume_id: 0x1234_5678,
            volume_label: *b"TESTVOL    ",
            fs_type_label: match fat_type {
                FatType::Fat12 => *b"FAT12   ",
                FatType::Fat16 => *b"FAT16   ",
                FatType::Fat32 => *b"FAT32   ",
            },
            root_cluster: 2,
            fsinfo_sector: 1,
            backup_boot_sector: 6,
        }
    }

    /// The FAT32 layout FatFs R0.14b's `f_mkfs` computes, as the OS calls it for its samples
    /// volume: a drive of `drive_sectors` (the OS: `0x1000000`), partitioned in an MBR with the
    /// volume at sector 63 (no `FM_SFD`), `n_fats` FATs, the cluster size picked from
    /// `cst32 = {1, 2, 4, 8, 16, 32}` (128 Ki-sector units), 32 reserved sectors grown so the
    /// data area starts on an `align`-sector boundary (the OS's erase block, `0x400`), and the
    /// volume serial `vsn` (FatFs: `get_fattime() + volume size`).
    pub fn os_samples_volume(
        drive_sectors: u32,
        n_fats: u8,
        align: u32,
        vsn: u32,
    ) -> Result<FatLayout, FatError> {
        const N_SEC_TRACK: u32 = 63;
        let (b_vol, sz_vol) = if drive_sectors > N_SEC_TRACK {
            (N_SEC_TRACK, drive_sectors - N_SEC_TRACK)
        } else {
            (0, drive_sectors)
        };
        if sz_vol < 128 {
            return Err(FatError::Format("volume too small".into()));
        }
        let ss = SECTOR as u32;
        // observed: f_mkfs's FAT32 cluster-size table at OS 0x11802230; VBR prefix EB FE 90 "MSDOS5.0" at 0x11802240; labels at 0x118022f0.
        let cst32 = [1u32, 2, 4, 8, 16, 32];
        let n = sz_vol / 0x20000;
        let mut pau = 1u32;
        for &c in &cst32 {
            if c > n {
                break;
            }
            pau <<= 1;
        }
        // FatFs retries once with half the cluster size when the count falls into FAT16 range.
        let mut retried = false;
        loop {
            let n_clst = sz_vol / pau;
            // observed: f_mkfs (OS 8c050454): sz_fat = (n_clst * 4 + 0x207) >> 9, sz_rsv 32 grown by the alignment gap, vsn = get_fattime() + sz_vol.
            let sz_fat = (n_clst * 4 + 8).div_ceil(ss);
            let mut sz_rsv = 32u32;
            if n_clst <= MAX_FAT16 || n_clst > MAX_FAT32 {
                return Err(FatError::Format("cluster count out of FAT32 range".into()));
            }
            let b_fat = b_vol + sz_rsv;
            let b_data = b_fat + sz_fat * n_fats as u32;
            let gap = ((b_data + align - 1) & !(align - 1)) - b_data;
            sz_rsv += gap;
            if sz_vol < b_data + pau * 16 - b_vol {
                return Err(FatError::Format("volume too small".into()));
            }
            let n_clst = (sz_vol - sz_rsv - sz_fat * n_fats as u32) / pau;
            if n_clst <= MAX_FAT16 {
                pau /= 2;
                if retried || pau == 0 {
                    return Err(FatError::Format("too few clusters".into()));
                }
                retried = true;
                continue;
            }
            return Ok(FatLayout {
                fat_type: FatType::Fat32,
                sectors_per_cluster: pau as u8,
                reserved_sectors: sz_rsv as u16,
                n_fats,
                root_entries: 0,
                total_sectors: sz_vol,
                fat_sectors: sz_fat,
                media: 0xf8,
                sectors_per_track: 63,
                heads: 255,
                hidden_sectors: b_vol,
                jump: [0xeb, 0xfe, 0x90],
                oem: *b"MSDOS5.0",
                drive_number: 0x80,
                volume_id: vsn,
                volume_label: *b"NO NAME    ",
                fs_type_label: *b"FAT32   ",
                root_cluster: 2,
                fsinfo_sector: 1,
                backup_boot_sector: 6,
            });
        }
    }

    pub fn fat_start(&self) -> u32 {
        self.reserved_sectors as u32
    }
    pub fn root_dir_start(&self) -> u32 {
        self.fat_start() + self.n_fats as u32 * self.fat_sectors
    }
    pub fn root_dir_sectors(&self) -> u32 {
        (self.root_entries as u32 * DIRENT as u32).div_ceil(SECTOR as u32)
    }
    pub fn data_start(&self) -> u32 {
        self.root_dir_start() + self.root_dir_sectors()
    }
    pub fn cluster_count(&self) -> u32 {
        (self.total_sectors - self.data_start()) / self.sectors_per_cluster as u32
    }
    pub fn cluster_bytes(&self) -> usize {
        self.sectors_per_cluster as usize * SECTOR
    }
    /// Volume-relative sector of cluster `n`.
    pub fn cluster_sector(&self, n: u32) -> u32 {
        self.data_start() + (n - 2) * self.sectors_per_cluster as u32
    }

    /// The boot sector (VBR).
    pub fn boot_sector(&self) -> [u8; SECTOR] {
        let mut b = [0u8; SECTOR];
        let fat32 = self.fat_type == FatType::Fat32;
        b[0..3].copy_from_slice(&self.jump);
        b[3..11].copy_from_slice(&self.oem);
        put_u16(&mut b, 11, SECTOR as u16);
        b[13] = self.sectors_per_cluster;
        put_u16(&mut b, 14, self.reserved_sectors);
        b[16] = self.n_fats;
        put_u16(&mut b, 17, self.root_entries);
        if self.total_sectors < 0x10000 && !fat32 {
            put_u16(&mut b, 19, self.total_sectors as u16);
        } else {
            put_u32(&mut b, 32, self.total_sectors);
        }
        b[21] = self.media;
        if !fat32 {
            put_u16(&mut b, 22, self.fat_sectors as u16);
        }
        put_u16(&mut b, 24, self.sectors_per_track);
        put_u16(&mut b, 26, self.heads);
        put_u32(&mut b, 28, self.hidden_sectors);
        let ext = if fat32 {
            put_u32(&mut b, 36, self.fat_sectors);
            put_u32(&mut b, 44, self.root_cluster);
            put_u16(&mut b, 48, self.fsinfo_sector);
            put_u16(&mut b, 50, self.backup_boot_sector);
            64
        } else {
            36
        };
        b[ext] = self.drive_number;
        b[ext + 2] = 0x29;
        put_u32(&mut b, ext + 3, self.volume_id);
        b[ext + 7..ext + 18].copy_from_slice(&self.volume_label);
        b[ext + 18..ext + 26].copy_from_slice(&self.fs_type_label);
        put_u16(&mut b, 510, 0xaa55);
        b
    }

    /// Parses a boot sector, FatFs style: the sub-type comes from the cluster count.
    pub fn parse(b: &[u8]) -> Result<FatLayout, FatError> {
        if u16_at(b, 510) != 0xaa55 {
            return Err(FatError::Format("no 0xAA55 signature".into()));
        }
        if u16_at(b, 11) as usize != SECTOR {
            return Err(FatError::Format("sector size is not 512".into()));
        }
        let spc = b[13];
        if spc == 0 || !spc.is_power_of_two() {
            return Err(FatError::Format("bad cluster size".into()));
        }
        let fatsz16 = u16_at(b, 22) as u32;
        let fat_sectors = if fatsz16 != 0 { fatsz16 } else { u32_at(b, 36) };
        let tot16 = u16_at(b, 19) as u32;
        let total = if tot16 != 0 { tot16 } else { u32_at(b, 32) };
        let mut l = FatLayout {
            fat_type: FatType::Fat12,
            sectors_per_cluster: spc,
            reserved_sectors: u16_at(b, 14),
            n_fats: b[16],
            root_entries: u16_at(b, 17),
            total_sectors: total,
            fat_sectors,
            media: b[21],
            sectors_per_track: u16_at(b, 24),
            heads: u16_at(b, 26),
            hidden_sectors: u32_at(b, 28),
            jump: [b[0], b[1], b[2]],
            oem: b[3..11].try_into().unwrap(),
            drive_number: 0,
            volume_id: 0,
            volume_label: [0; 11],
            fs_type_label: [0; 8],
            root_cluster: 0,
            fsinfo_sector: 0,
            backup_boot_sector: 0,
        };
        if l.n_fats == 0 || l.reserved_sectors == 0 || l.data_start() >= total {
            return Err(FatError::Format("inconsistent BPB".into()));
        }
        l.fat_type = FatType::for_clusters(l.cluster_count());
        let ext = if l.fat_type == FatType::Fat32 {
            l.root_cluster = u32_at(b, 44);
            l.fsinfo_sector = u16_at(b, 48);
            l.backup_boot_sector = u16_at(b, 50);
            64
        } else {
            36
        };
        l.drive_number = b[ext];
        l.volume_id = u32_at(b, ext + 3);
        l.volume_label = b[ext + 7..ext + 18].try_into().unwrap();
        l.fs_type_label = b[ext + 18..ext + 26].try_into().unwrap();
        Ok(l)
    }
}

/// The FSInfo values: free clusters and the last allocated cluster (the "next free" hint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsInfo {
    pub free: u32,
    pub last: u32,
}

/// The FSInfo sector.
pub fn fsinfo_sector(fi: FsInfo) -> [u8; SECTOR] {
    let mut f = [0u8; SECTOR];
    put_u32(&mut f, 0, 0x4161_5252);
    put_u32(&mut f, 484, 0x6141_7272);
    put_u32(&mut f, 488, fi.free);
    put_u32(&mut f, 492, fi.last);
    put_u16(&mut f, 510, 0xaa55);
    f
}

/// An 11-byte 8.3 name (`HELLO.TXT` to `HELLO   TXT`), as `make_fat_image.py`'s `name83`.
pub fn name83(name: &str) -> [u8; 11] {
    let (base, ext) = name.split_once('.').unwrap_or((name, ""));
    let mut n = [b' '; 11];
    for (i, c) in base.bytes().take(8).enumerate() {
        n[i] = c.to_ascii_uppercase();
    }
    for (i, c) in ext.bytes().take(3).enumerate() {
        n[8 + i] = c.to_ascii_uppercase();
    }
    n
}

/// A short directory entry. `time` is the packed FAT date (high 16 bits) and time (low 16),
/// written as the creation, access and modification stamps (zero leaves them zero).
pub fn dirent(name: &[u8; 11], attr: u8, cluster: u32, size: u32, time: u32) -> [u8; DIRENT] {
    let mut e = [0u8; DIRENT];
    e[0..11].copy_from_slice(name);
    e[11] = attr;
    if time != 0 {
        put_u16(&mut e, 14, time as u16);
        put_u16(&mut e, 16, (time >> 16) as u16);
        put_u16(&mut e, 18, (time >> 16) as u16);
        put_u16(&mut e, 22, time as u16);
        put_u16(&mut e, 24, (time >> 16) as u16);
    }
    put_u16(&mut e, 20, (cluster >> 16) as u16);
    put_u16(&mut e, 26, cluster as u16);
    put_u32(&mut e, 28, size);
    e
}

/// The SFN checksum LFN entries carry.
pub fn sfn_checksum(sfn: &[u8; 11]) -> u8 {
    sfn.iter()
        .fold(0u8, |s, &c| s.rotate_right(1).wrapping_add(c))
}

const LFN_OFFSETS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// The LFN entries for `name`, in on-disk order (last fragment first); the SFN entry follows.
pub fn lfn_entries(name: &str, sfn: &[u8; 11]) -> Vec<[u8; DIRENT]> {
    let mut u: Vec<u16> = name.encode_utf16().collect();
    u.push(0);
    while !u.len().is_multiple_of(13) {
        u.push(0xffff);
    }
    let n = u.len() / 13;
    let chk = sfn_checksum(sfn);
    (1..=n)
        .rev()
        .map(|k| {
            let mut e = [0u8; DIRENT];
            e[0] = k as u8 | if k == n { 0x40 } else { 0 };
            e[11] = ATTR_LFN;
            e[13] = chk;
            for (i, &o) in LFN_OFFSETS.iter().enumerate() {
                put_u16(&mut e, o, u[(k - 1) * 13 + i]);
            }
            e
        })
        .collect()
}

/// The 8.3 name of short entry `e` as text, a part in lower case when the entry says so
/// (byte 12, bits 3 and 4: how FatFs and Windows store `kick.wav` without LFN entries).
fn short_text(e: &[u8]) -> String {
    let part = |b: &[u8], lower: bool| {
        let t = String::from_utf8_lossy(b).trim_end().to_string();
        if lower {
            t.to_ascii_lowercase()
        } else {
            t
        }
    };
    let base = part(&e[..8], e[12] & 0x08 != 0);
    let ext = part(&e[8..11], e[12] & 0x10 != 0);
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

/// Characters a long name may not hold (with the control characters).
pub const NAME_BAD: &str = "\"*/:<>?\\|";

/// Whether the volume can hold `name` as FatFs reads it back: 1 to 255 UTF-16 units, none of
/// [`NAME_BAD`] nor control characters, not `.` or `..`, no space or dot at the end (FatFs
/// drops those, so the file could not be opened).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name
            .chars()
            .any(|c| c < ' ' || c == '\x7f' || NAME_BAD.contains(c))
        && !name.ends_with([' ', '.'])
}

/// Writes a FAT volume into a sparse store, at sector `base` (the hidden sectors before it).
#[derive(Clone, Debug)]
pub struct FatWriter {
    pub layout: FatLayout,
    pub base: u64,
    disk: Sparse,
    fat: Vec<u32>,
    next_free: u32,
}

impl FatWriter {
    /// A writer for `layout`, placing the volume at sector `base` of a new store. Writes nothing
    /// yet; [`FatWriter::finish`] writes the boot sector(s), FSInfo and FATs.
    pub fn new(layout: FatLayout, base: u64) -> FatWriter {
        let n = layout.cluster_count() as usize + 2;
        FatWriter {
            layout,
            base,
            disk: Sparse::new(),
            fat: vec![0; n],
            next_free: 2,
        }
    }

    /// Writes `data` at volume-relative sector `lba`.
    pub fn write_sectors(&mut self, lba: u32, data: &[u8]) {
        self.disk
            .write((self.base + lba as u64) * SECTOR as u64, data);
    }

    pub fn read_sectors(&self, lba: u32, len: usize) -> Vec<u8> {
        self.disk
            .read_vec((self.base + lba as u64) * SECTOR as u64, len)
    }

    /// Sets FAT entry `n` (a raw value: FAT32 entries keep their top nibble as given).
    pub fn set_fat(&mut self, n: u32, v: u32) {
        self.fat[n as usize] = v;
    }

    pub fn fat(&self, n: u32) -> u32 {
        self.fat[n as usize]
    }

    pub fn write_cluster(&mut self, n: u32, data: &[u8]) {
        assert!(data.len() <= self.layout.cluster_bytes());
        let s = self.layout.cluster_sector(n);
        self.write_sectors(s, data);
    }

    /// Writes `data` over the clusters of `chain`.
    pub fn write_chain(&mut self, chain: &[u32], data: &[u8]) {
        let cb = self.layout.cluster_bytes();
        for (c, part) in chain.iter().zip(data.chunks(cb)) {
            self.write_cluster(*c, part);
        }
    }

    /// Links `chain` in the FAT, ending it with the end-of-chain value.
    pub fn link(&mut self, chain: &[u32]) {
        let eoc = self.layout.fat_type.eoc();
        for (i, &c) in chain.iter().enumerate() {
            let v = chain.get(i + 1).copied().unwrap_or(eoc);
            self.set_fat(c, v);
        }
    }

    /// Allocates and links `n` free clusters, first fit from the last allocation.
    pub fn alloc(&mut self, n: usize) -> Result<Vec<u32>, FatError> {
        let mut out = Vec::with_capacity(n);
        let total = self.fat.len() as u32;
        let mut c = self.next_free.max(2);
        while out.len() < n {
            if c >= total {
                return Err(FatError::NoSpace);
            }
            if self.fat[c as usize] == 0 {
                out.push(c);
            }
            c += 1;
        }
        self.link(&out);
        if let Some(&l) = out.last() {
            self.next_free = l + 1;
        }
        Ok(out)
    }

    /// Free clusters and the highest allocated one, from the FAT.
    pub fn fsinfo_from_fat(&self) -> FsInfo {
        let used: Vec<u32> = (2..self.fat.len() as u32)
            .filter(|&c| self.fat[c as usize] != 0)
            .collect();
        FsInfo {
            free: self.layout.cluster_count() - used.len() as u32,
            last: used.last().copied().unwrap_or(0xffff_ffff),
        }
    }

    /// Writes the boot sector, for FAT32 the FSInfo, its copy and the backup boot sector, and all
    /// FAT copies; returns the store.
    pub fn finish(mut self, fsinfo: Option<FsInfo>) -> Sparse {
        let l = self.layout.clone();
        let boot = l.boot_sector();
        self.write_sectors(0, &boot);
        if l.fat_type == FatType::Fat32 {
            let fi = fsinfo_sector(fsinfo.unwrap_or_else(|| self.fsinfo_from_fat()));
            self.write_sectors(l.fsinfo_sector as u32, &fi);
            self.write_sectors(l.backup_boot_sector as u32, &boot);
            self.write_sectors(l.backup_boot_sector as u32 + 1, &fi);
        }
        let mut fatb = vec![0u8; l.fat_sectors as usize * SECTOR];
        for (n, &v) in self.fat.iter().enumerate() {
            match l.fat_type {
                FatType::Fat16 => put_u16(&mut fatb, n * 2, v as u16),
                FatType::Fat32 => put_u32(&mut fatb, n * 4, v),
                FatType::Fat12 => {
                    let o = n * 3 / 2;
                    let w = u16_at(&fatb, o);
                    let w = if n % 2 == 0 {
                        (w & 0xf000) | (v as u16 & 0xfff)
                    } else {
                        (w & 0x000f) | ((v as u16) << 4)
                    };
                    put_u16(&mut fatb, o, w);
                }
            }
        }
        for k in 0..l.n_fats as u32 {
            self.write_sectors(l.fat_start() + k * l.fat_sectors, &fatb);
        }
        self.disk
    }

    /// Adds the contents of host directory `dir` to the root directory, after `root_prefix`
    /// (entries already in the root, e.g. the volume label). Long or lower-case names get LFN
    /// entries and a generated `BASE~N.EXT` short name; files and directories are allocated
    /// first fit. `time` stamps every entry (packed FAT date/time). FAT32 only.
    pub fn add_tree(
        &mut self,
        root_prefix: &[[u8; DIRENT]],
        dir: &Path,
        opt: TreeOptions,
        time: u32,
    ) -> Result<(), FatError> {
        assert_eq!(self.layout.fat_type, FatType::Fat32);
        let root = self.layout.root_cluster;
        self.write_dir(root, 0, root_prefix, dir, opt, time)
    }

    fn write_dir(
        &mut self,
        cluster: u32,
        parent: u32,
        prefix: &[[u8; DIRENT]],
        dir: &Path,
        opt: TreeOptions,
        time: u32,
    ) -> Result<(), FatError> {
        let entries = sorted_entries(dir, opt)?;
        let mut used: Vec<[u8; 11]> = Vec::new();
        let mut names = Vec::new();
        let mut count = prefix.len();
        for (name, _, _) in &entries {
            let (sfn, needs_lfn) = short_name(name, &used)?;
            used.push(sfn);
            count += 1 + if needs_lfn {
                (name.encode_utf16().count() + 1).div_ceil(13)
            } else {
                0
            };
            names.push((sfn, needs_lfn));
        }
        let is_root = cluster == self.layout.root_cluster;
        if !is_root {
            count += 2;
        }
        let cb = self.layout.cluster_bytes();
        let n_clusters = (count * DIRENT).div_ceil(cb).max(1);
        // The directory's own chain: the given first cluster, extended as needed.
        let mut chain = vec![cluster];
        if n_clusters > 1 {
            let more = self.alloc(n_clusters - 1)?;
            chain.extend(more);
            self.link(&chain);
        }
        let mut buf: Vec<u8> = Vec::new();
        if !is_root {
            buf.extend(dirent(b".          ", ATTR_DIR, cluster, 0, time));
            let up = if parent == self.layout.root_cluster {
                0
            } else {
                parent
            };
            buf.extend(dirent(b"..         ", ATTR_DIR, up, 0, time));
        }
        for p in prefix {
            buf.extend(p);
        }
        for ((name, path, ft), (sfn, needs_lfn)) in entries.iter().zip(names) {
            if needs_lfn {
                for e in lfn_entries(name, &sfn) {
                    buf.extend(e);
                }
            }
            if ft.is_dir() {
                let c = self.alloc(1)?[0];
                buf.extend(dirent(&sfn, ATTR_DIR, c, 0, time));
                self.write_dir(c, cluster, &[], path, opt, time)?;
            } else {
                let data = std::fs::read(path)?;
                let size = u32::try_from(data.len())
                    .map_err(|_| FatError::Name(format!("{name}: larger than 4 GiB")))?;
                let chain = if data.is_empty() {
                    Vec::new()
                } else {
                    self.alloc(data.len().div_ceil(cb))?
                };
                self.write_chain(&chain, &data);
                let first = chain.first().copied().unwrap_or(0);
                buf.extend(dirent(&sfn, ATTR_ARCHIVE, first, size, time));
            }
        }
        self.write_chain(&chain, &buf);
        Ok(())
    }
}

const SFN_BAD: &[u8] = b"+,;=[]/*:<>|\\\"?";

/// The short name for `name` in a directory already holding `used`, and whether it needs LFN
/// entries (anything but an upper-case 8.3 name does).
fn short_name(name: &str, used: &[[u8; 11]]) -> Result<([u8; 11], bool), FatError> {
    if name.is_empty() || name.encode_utf16().count() > 255 || name == "." || name == ".." {
        return Err(FatError::Name(name.into()));
    }
    let valid_char = |c: u8| c > 0x20 && c < 0x7f && !SFN_BAD.contains(&c) && c != b'.';
    let (base, ext) = match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(i) => (&name[..i], &name[i + 1..]),
    };
    let plain = base.len() <= 8
        && ext.len() <= 3
        && !base.is_empty()
        && base.bytes().chain(ext.bytes()).all(valid_char)
        && !name.bytes().any(|c| c.is_ascii_lowercase())
        && name.matches('.').count() <= 1;
    if plain {
        let n = name83(name);
        if !used.contains(&n) {
            return Ok((n, false));
        }
    }
    let clean = |s: &str, max: usize| -> Vec<u8> {
        s.chars()
            .filter(|&c| c != ' ' && c != '.')
            .map(|c| {
                if c.is_ascii() && valid_char(c as u8) {
                    c.to_ascii_uppercase() as u8
                } else {
                    b'_'
                }
            })
            .take(max)
            .collect()
    };
    let b = clean(base, 8);
    let e = clean(ext, 3);
    for k in 1..1_000_000u32 {
        let tail = format!("~{k}");
        let keep = (8 - tail.len()).min(b.len());
        let mut n = [b' '; 11];
        n[..keep].copy_from_slice(&b[..keep]);
        n[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
        n[8..8 + e.len()].copy_from_slice(&e);
        if !used.contains(&n) {
            return Ok((n, true));
        }
    }
    Err(FatError::Name(name.into()))
}

/// The MBR `create_partition` writes for one partition covering `sz_vol` sectors from `b_vol` on
/// a drive of `drive_sectors`, with system id `sys`: heads doubled from 8 while the cylinder
/// count exceeds 1024 (255 when the byte overflows), 63 sectors per track.
// observed: create_partition (OS 8c0502b0): heads from 8 doubling while cylinders > 1024 (byte overflow -> 255), 63 sectors per track, CHS bytes then start LBA and size; f_mkfs passes sys 0x0c for FAT32.
pub fn mbr(drive_sectors: u32, b_vol: u32, sz_vol: u32, sys: u8) -> [u8; SECTOR] {
    let mut b = [0u8; SECTOR];
    let n_sc = 63u32;
    let mut n_hd = 8u32;
    while n_hd != 0 && drive_sectors / n_hd / n_sc > 1024 {
        n_hd = (n_hd * 2) & 0xff;
    }
    if n_hd == 0 {
        n_hd = 255;
    }
    let chs = |lba: u32| {
        let cy = lba / n_sc / n_hd;
        let hd = (lba / n_sc % n_hd) as u8;
        let sc = (lba % n_sc + 1) as u8;
        (hd, ((cy >> 2) as u8 & 0xc0) | sc, cy as u8)
    };
    let p = 0x1be;
    let (h, s, c) = chs(b_vol);
    b[p + 1] = h;
    b[p + 2] = s;
    b[p + 3] = c;
    b[p + 4] = sys;
    let (h, s, c) = chs(b_vol + sz_vol - 1);
    b[p + 5] = h;
    b[p + 6] = s;
    b[p + 7] = c;
    put_u32(&mut b, p + 8, b_vol);
    put_u32(&mut b, p + 12, sz_vol);
    put_u16(&mut b, 510, 0xaa55);
    b
}

/// FatFs's `get_fattime` packing of a date and time.
pub fn fat_time(year: u32, month: u32, day: u32, h: u32, m: u32, s: u32) -> u32 {
    ((year - 1980) << 25) | (month << 21) | (day << 16) | (h << 11) | (m << 5) | (s / 2)
}

/// The OS's samples volume as its `f_mkfs` + `f_setlabel("XY")` leave it, optionally with the
/// contents of a host directory: the MBR at drive sector 0, the volume at 63. Returns the drive
/// (FatFs sectors from 0) as a sparse store.
pub fn format_os_samples_volume(
    drive_sectors: u32,
    vsn: u32,
    content: Option<&Path>,
    opt: TreeOptions,
    time: u32,
) -> Result<(FatLayout, Sparse), FatError> {
    // The OS's parameter block: FAT32, 2 FATs; align from GET_BLOCK_SIZE (0x400).
    // observed: samples_fat32.cpp (OS 8d4fdd1c) passes MKFS_PARM {FM_FAT32, 2, 0, 0, 0}; f_mkfs (OS 8c050454) takes the 0x400 alignment from disk_ioctl GET_BLOCK_SIZE (OS 8d4f991c).
    let l = FatLayout::os_samples_volume(drive_sectors, 2, 0x400, vsn)?;
    let b_vol = l.hidden_sectors;
    let mut w = FatWriter::new(l.clone(), b_vol as u64);
    // f_mkfs: entries 0, 1 and 2 (the root directory) of each FAT.
    w.set_fat(0, 0xffff_fff8);
    w.set_fat(1, 0xffff_ffff);
    w.set_fat(2, 0x0fff_ffff);
    w.next_free = 3;
    // observed: OS 8d4fdd1c calls f_setlabel("XY") after f_mkfs; f_setlabel (OS 8c0500cc) writes an all-zero entry with the name and attribute 0x08.
    let label = dirent(&label11(b"XY"), ATTR_VOLUME, 0, 0, 0);
    let fsinfo = match content {
        None => {
            w.write_cluster(2, &label);
            // f_mkfs's FSInfo; f_setlabel does not rewrite it.
            Some(FsInfo {
                free: l.cluster_count() - 1,
                last: 2,
            })
        }
        Some(dir) => {
            w.add_tree(&[label], dir, opt, time)?;
            None
        }
    };
    let mut disk = w.finish(fsinfo);
    disk.write(0, &mbr(drive_sectors, b_vol, l.total_sectors, 0x0c));
    Ok((l, disk))
}

/// One entry of a read-back FAT tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FatEntry {
    Dir,
    File(Vec<u8>),
}

/// A read-back of a FAT volume through `read(volume sector, buf)`.
pub struct FatReader<F: Fn(u64, &mut [u8])> {
    pub layout: FatLayout,
    read: F,
    fat: Vec<u32>,
}

impl<F: Fn(u64, &mut [u8])> FatReader<F> {
    /// Opens the volume whose boot sector is at sector 0 of `read`.
    pub fn open(read: F) -> Result<Self, FatError> {
        let mut b = [0u8; SECTOR];
        read(0, &mut b);
        let layout = FatLayout::parse(&b)?;
        let mut raw = vec![0u8; layout.fat_sectors as usize * SECTOR];
        read(layout.fat_start() as u64, &mut raw);
        let n = layout.cluster_count() as usize + 2;
        let fat = (0..n)
            .map(|i| match layout.fat_type {
                FatType::Fat16 => u16_at(&raw, i * 2) as u32,
                FatType::Fat32 => u32_at(&raw, i * 4) & 0x0fff_ffff,
                FatType::Fat12 => {
                    let w = u16_at(&raw, i * 3 / 2) as u32;
                    if i % 2 == 0 {
                        w & 0xfff
                    } else {
                        w >> 4
                    }
                }
            })
            .collect();
        Ok(FatReader { layout, read, fat })
    }

    fn is_eoc(&self, v: u32) -> bool {
        match self.layout.fat_type {
            FatType::Fat12 => v >= 0xff8,
            FatType::Fat16 => v >= 0xfff8,
            FatType::Fat32 => v >= 0x0fff_fff8,
        }
    }

    /// The cluster chain from `first`.
    pub fn chain(&self, first: u32) -> Result<Vec<u32>, FatError> {
        let mut out = Vec::new();
        let mut c = first;
        while c >= 2 && !self.is_eoc(c) {
            if c as usize >= self.fat.len() || out.len() > self.fat.len() {
                return Err(FatError::Format(format!("bad chain from {first}")));
            }
            out.push(c);
            c = self.fat[c as usize];
        }
        Ok(out)
    }

    fn read_chain(&self, first: u32) -> Result<Vec<u8>, FatError> {
        let cb = self.layout.cluster_bytes();
        let chain = self.chain(first)?;
        let mut v = vec![0u8; chain.len() * cb];
        for (i, &c) in chain.iter().enumerate() {
            (self.read)(
                self.layout.cluster_sector(c) as u64,
                &mut v[i * cb..(i + 1) * cb],
            );
        }
        Ok(v)
    }

    fn root_bytes(&self) -> Result<Vec<u8>, FatError> {
        if self.layout.fat_type == FatType::Fat32 {
            self.read_chain(self.layout.root_cluster)
        } else {
            let mut v = vec![0u8; self.layout.root_dir_sectors() as usize * SECTOR];
            (self.read)(self.layout.root_dir_start() as u64, &mut v);
            Ok(v)
        }
    }

    /// The volume label from the root directory, if any.
    pub fn label(&self) -> Result<Option<String>, FatError> {
        let root = self.root_bytes()?;
        Ok(root
            .chunks(DIRENT)
            .take_while(|e| e[0] != 0)
            .find(|e| e[0] != 0xe5 && e[11] & 0x3f == ATTR_VOLUME)
            .map(|e| String::from_utf8_lossy(&e[..11]).trim_end().to_string()))
    }

    /// Every file and directory by path, with file contents.
    pub fn tree(&self) -> Result<BTreeMap<String, FatEntry>, FatError> {
        let mut out = BTreeMap::new();
        let root = self.root_bytes()?;
        self.walk(&root, "", &mut out, 0)?;
        Ok(out)
    }

    fn walk(
        &self,
        dir: &[u8],
        prefix: &str,
        out: &mut BTreeMap<String, FatEntry>,
        depth: usize,
    ) -> Result<(), FatError> {
        if depth > 32 {
            return Err(FatError::Format("directory nesting too deep".into()));
        }
        let mut lfn: Vec<(u8, [u16; 13])> = Vec::new();
        for e in dir.chunks(DIRENT) {
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xe5 {
                lfn.clear();
                continue;
            }
            if e[11] & 0x3f == ATTR_LFN {
                let mut part = [0u16; 13];
                for (i, &o) in LFN_OFFSETS.iter().enumerate() {
                    part[i] = u16_at(e, o);
                }
                if e[0] & 0x40 != 0 {
                    lfn.clear();
                }
                lfn.push((e[13], part));
                continue;
            }
            if e[11] & ATTR_VOLUME != 0 {
                lfn.clear();
                continue;
            }
            let sfn: [u8; 11] = e[..11].try_into().unwrap();
            let name = if !lfn.is_empty() && lfn.iter().all(|(c, _)| *c == sfn_checksum(&sfn)) {
                let units: Vec<u16> = lfn
                    .iter()
                    .rev()
                    .flat_map(|(_, p)| p.iter().copied())
                    .take_while(|&u| u != 0)
                    .collect();
                String::from_utf16_lossy(&units)
            } else {
                short_text(e)
            };
            lfn.clear();
            if name == "." || name == ".." {
                continue;
            }
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let first = (u16_at(e, 20) as u32) << 16 | u16_at(e, 26) as u32;
            let size = u32_at(e, 28) as usize;
            if e[11] & ATTR_DIR != 0 {
                out.insert(path.clone(), FatEntry::Dir);
                let sub = self.read_chain(first)?;
                self.walk(&sub, &path, out, depth + 1)?;
            } else {
                let mut data = if first == 0 {
                    Vec::new()
                } else {
                    self.read_chain(first)?
                };
                if data.len() < size {
                    return Err(FatError::Format(format!("{path}: chain shorter than size")));
                }
                data.truncate(size);
                out.insert(path, FatEntry::File(data));
            }
        }
        Ok(())
    }
}

/// A volume's sectors, read and written in place: sector 0 is the volume's boot sector.
pub trait SectorIo {
    fn read(&self, s: u64, buf: &mut [u8]);
    fn write(&mut self, s: u64, data: &[u8]);
}

/// A volume in a [`Sparse`] store from sector `.1` (the hidden sectors before it).
impl SectorIo for (&mut Sparse, u64) {
    fn read(&self, s: u64, buf: &mut [u8]) {
        self.0.read((self.1 + s) * SECTOR as u64, buf)
    }
    fn write(&mut self, s: u64, data: &[u8]) {
        self.0.write((self.1 + s) * SECTOR as u64, data)
    }
}

/// One directory entry as found: the name (the long name when its LFN entries check out, else
/// the 8.3 one), the short entry's fields, and where the entry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub sfn: [u8; 11],
    pub attr: u8,
    pub first: u32,
    pub size: u32,
    /// The last modification, packed as [`fat_time`] packs it (date high, time low).
    pub mtime: u32,
    /// The short entry's index in the directory, and the index of its first LFN entry (the
    /// same without LFN entries).
    pub slot: usize,
    pub first_slot: usize,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        self.attr & ATTR_DIR != 0
    }
}

/// The entries of a directory's bytes, without `.`, `..`, the volume label and deleted ones.
pub fn parse_dir(dir: &[u8]) -> Vec<DirEntry> {
    let mut out = Vec::new();
    let mut lfn: Vec<(u8, [u16; 13])> = Vec::new();
    let mut lfn_start = 0;
    for (i, e) in dir.chunks(DIRENT).enumerate() {
        if e.len() < DIRENT || e[0] == 0 {
            break;
        }
        if e[0] == 0xe5 {
            lfn.clear();
            continue;
        }
        if e[11] & 0x3f == ATTR_LFN {
            let mut part = [0u16; 13];
            for (k, &o) in LFN_OFFSETS.iter().enumerate() {
                part[k] = u16_at(e, o);
            }
            if e[0] & 0x40 != 0 {
                lfn.clear();
                lfn_start = i;
            }
            lfn.push((e[13], part));
            continue;
        }
        if e[11] & ATTR_VOLUME != 0 {
            lfn.clear();
            continue;
        }
        let sfn: [u8; 11] = e[..11].try_into().unwrap();
        let long = !lfn.is_empty() && lfn.iter().all(|(c, _)| *c == sfn_checksum(&sfn));
        let name = if long {
            let units: Vec<u16> = lfn
                .iter()
                .rev()
                .flat_map(|(_, p)| p.iter().copied())
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            short_text(e)
        };
        let first_slot = if long { lfn_start } else { i };
        lfn.clear();
        if name == "." || name == ".." {
            continue;
        }
        out.push(DirEntry {
            name,
            sfn,
            attr: e[11],
            first: (u16_at(e, 20) as u32) << 16 | u16_at(e, 26) as u32,
            size: u32_at(e, 28),
            mtime: (u16_at(e, 24) as u32) << 16 | u16_at(e, 22) as u32,
            slot: i,
            first_slot,
        });
    }
    out
}

/// Whether two names are the same name on FAT (which compares without case).
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Edits a FAT32 volume in place (one FatFs has formatted and written): files and directories
/// added with LFN entries and generated short names (as [`FatWriter::add_tree`] writes them),
/// clusters allocated first fit from the FSInfo's last allocated cluster, deletions marking the
/// entries `0xE5` and freeing the chains. Changes to the FAT are kept here and written to every
/// FAT copy, with the FSInfo's free count and hint, by [`FatEditor::flush`].
#[derive(Clone, Debug)]
pub struct FatEditor {
    pub layout: FatLayout,
    /// The raw FAT32 entries (the top nibble kept as found).
    fat: Vec<u32>,
    /// FAT sectors (from the FAT's start) changed since the last flush.
    dirty: std::collections::BTreeSet<u32>,
    next_free: u32,
    free: u32,
}

impl FatEditor {
    /// Opens the volume `io` holds (FAT32 only: the OS's samples volume).
    pub fn open(io: &dyn SectorIo) -> Result<FatEditor, FatError> {
        let mut b = [0u8; SECTOR];
        io.read(0, &mut b);
        let layout = FatLayout::parse(&b)?;
        if layout.fat_type != FatType::Fat32 {
            return Err(FatError::Format("only FAT32 volumes are edited".into()));
        }
        let n = layout.cluster_count() as usize + 2;
        let mut raw = vec![0u8; (n * 4).div_ceil(SECTOR) * SECTOR];
        io.read(layout.fat_start() as u64, &mut raw);
        let fat = (0..n).map(|i| u32_at(&raw, i * 4)).collect();
        let mut fi = [0u8; SECTOR];
        io.read(layout.fsinfo_sector as u64, &mut fi);
        let hint = if u32_at(&fi, 0) == 0x4161_5252 && u32_at(&fi, 484) == 0x6141_7272 {
            u32_at(&fi, 492).wrapping_add(1)
        } else {
            2
        };
        let next_free = if (2..n as u32).contains(&hint) {
            hint
        } else {
            2
        };
        let mut ed = FatEditor {
            layout,
            fat,
            dirty: Default::default(),
            next_free,
            free: 0,
        };
        ed.free = (2..ed.fat.len() as u32).filter(|&c| ed.get(c) == 0).count() as u32;
        Ok(ed)
    }

    /// FAT entry `n` (28 bits).
    pub fn get(&self, n: u32) -> u32 {
        self.fat[n as usize] & 0x0fff_ffff
    }

    fn set(&mut self, n: u32, v: u32) {
        let was = self.get(n);
        let v = v & 0x0fff_ffff;
        match (was == 0, v == 0) {
            (true, false) => self.free -= 1,
            (false, true) => self.free += 1,
            _ => {}
        }
        let e = &mut self.fat[n as usize];
        *e = (*e & 0xf000_0000) | v;
        self.dirty.insert(n * 4 / SECTOR as u32);
    }

    /// Free clusters.
    pub fn free_clusters(&self) -> u32 {
        self.free
    }

    /// The cluster chain from `first`.
    pub fn chain(&self, first: u32) -> Result<Vec<u32>, FatError> {
        let mut out = Vec::new();
        let mut c = first;
        while (2..0x0fff_fff8).contains(&c) {
            if c as usize >= self.fat.len() || out.len() > self.fat.len() {
                return Err(FatError::Format(format!("bad chain from {first}")));
            }
            out.push(c);
            c = self.get(c);
        }
        Ok(out)
    }

    /// `n` free clusters, first fit from the last allocation (wrapping once), linked.
    fn alloc(&mut self, n: usize) -> Result<Vec<u32>, FatError> {
        if n == 0 {
            return Ok(Vec::new());
        }
        if (self.free_clusters() as usize) < n {
            return Err(FatError::NoSpace);
        }
        let total = self.fat.len() as u32;
        let mut out = Vec::with_capacity(n);
        let mut c = self.next_free;
        while out.len() < n {
            if c >= total {
                c = 2;
            }
            if self.get(c) == 0 {
                out.push(c);
            }
            c += 1;
        }
        let eoc = FatType::Fat32.eoc();
        for (i, &k) in out.iter().enumerate() {
            self.set(k, out.get(i + 1).copied().unwrap_or(eoc));
        }
        self.next_free = out[n - 1] + 1;
        Ok(out)
    }

    fn free_chain(&mut self, first: u32) -> Result<(), FatError> {
        for c in self.chain(first)? {
            self.set(c, 0);
        }
        Ok(())
    }

    fn read_clusters(&self, io: &dyn SectorIo, chain: &[u32]) -> Vec<u8> {
        let cb = self.layout.cluster_bytes();
        let mut v = vec![0u8; chain.len() * cb];
        for (i, &c) in chain.iter().enumerate() {
            io.read(
                self.layout.cluster_sector(c) as u64,
                &mut v[i * cb..(i + 1) * cb],
            );
        }
        v
    }

    fn write_clusters(&self, io: &mut dyn SectorIo, chain: &[u32], data: &[u8]) {
        let cb = self.layout.cluster_bytes();
        for (&c, part) in chain.iter().zip(data.chunks(cb)) {
            let mut buf = vec![0u8; cb];
            buf[..part.len()].copy_from_slice(part);
            io.write(self.layout.cluster_sector(c) as u64, &buf);
        }
    }

    /// The root directory's first cluster.
    pub fn root(&self) -> u32 {
        self.layout.root_cluster
    }

    /// The entries of the directory starting at `cluster`.
    pub fn entries(&self, io: &dyn SectorIo, cluster: u32) -> Result<Vec<DirEntry>, FatError> {
        let chain = self.chain(cluster)?;
        Ok(parse_dir(&self.read_clusters(io, &chain)))
    }

    /// A file's bytes.
    pub fn read_file(&self, io: &dyn SectorIo, e: &DirEntry) -> Result<Vec<u8>, FatError> {
        if e.first == 0 {
            return Ok(Vec::new());
        }
        let chain = self.chain(e.first)?;
        let mut v = self.read_clusters(io, &chain);
        if v.len() < e.size as usize {
            return Err(FatError::Format(format!(
                "{}: chain shorter than size",
                e.name
            )));
        }
        v.truncate(e.size as usize);
        Ok(v)
    }

    /// The entry named `name` (without case) in the directory at `dir`.
    pub fn find(
        &self,
        io: &dyn SectorIo,
        dir: u32,
        name: &str,
    ) -> Result<Option<DirEntry>, FatError> {
        Ok(self
            .entries(io, dir)?
            .into_iter()
            .find(|e| same_name(&e.name, name)))
    }

    /// Adds the entry for `name` to the directory at `dir`, `ent` its short entry but for the
    /// name: its LFN entries (unless an upper-case 8.3 name) and short entry in the first run of
    /// free slots, the directory grown by a zeroed cluster when there is none. `gone`: an entry
    /// of the same directory that goes in the same write (a rename). An error leaves the
    /// directory as it was.
    fn insert(
        &mut self,
        io: &mut dyn SectorIo,
        dir: u32,
        name: &str,
        ent: [u8; DIRENT],
        gone: Option<&DirEntry>,
    ) -> Result<(), FatError> {
        if !valid_name(name) {
            return Err(FatError::Name(name.into()));
        }
        let mut chain = self.chain(dir)?;
        let mut bytes = self.read_clusters(io, &chain);
        if let Some(g) = gone {
            for k in g.first_slot..=g.slot {
                bytes[k * DIRENT] = 0xe5;
            }
        }
        let used: Vec<[u8; 11]> = bytes
            .chunks(DIRENT)
            .take_while(|e| e[0] != 0)
            .filter(|e| e[0] != 0xe5 && e[11] & 0x3f != ATTR_LFN)
            .map(|e| e[..11].try_into().unwrap())
            .collect();
        let (sfn, needs_lfn) = short_name(name, &used)?;
        let mut ents = if needs_lfn {
            lfn_entries(name, &sfn)
        } else {
            Vec::new()
        };
        let mut short = ent;
        short[..11].copy_from_slice(&sfn);
        // the case bits were the old name's
        short[12] = 0;
        ents.push(short);
        let need = ents.len();
        let at = loop {
            let slots = bytes.len() / DIRENT;
            let mut run = 0;
            let mut found = None;
            let mut ended = false;
            for i in 0..slots {
                let b0 = bytes[i * DIRENT];
                ended |= b0 == 0;
                if ended || b0 == 0xe5 {
                    run += 1;
                    if run == need {
                        found = Some(i + 1 - need);
                        break;
                    }
                } else {
                    run = 0;
                }
            }
            if let Some(f) = found {
                break f;
            }
            let more = self.alloc(1)?;
            let last = *chain.last().expect("a directory has a cluster");
            self.set(last, more[0]);
            chain.push(more[0]);
            bytes.resize(bytes.len() + self.layout.cluster_bytes(), 0);
        };
        for (k, e) in ents.iter().enumerate() {
            bytes[(at + k) * DIRENT..(at + k + 1) * DIRENT].copy_from_slice(e);
        }
        self.write_clusters(io, &chain, &bytes);
        Ok(())
    }

    /// A new directory `name` in the directory at `parent`, with its `.` and `..`; its first
    /// cluster. An existing directory of that name is returned as it is; a file is an error.
    pub fn mkdir(
        &mut self,
        io: &mut dyn SectorIo,
        parent: u32,
        name: &str,
        time: u32,
    ) -> Result<u32, FatError> {
        if let Some(e) = self.find(io, parent, name)? {
            return if e.is_dir() {
                Ok(e.first)
            } else {
                Err(FatError::Name(format!(
                    "{name}: a file of that name is there"
                )))
            };
        }
        let c = self.alloc(1)?[0];
        let mut buf = vec![0u8; self.layout.cluster_bytes()];
        buf[..DIRENT].copy_from_slice(&dirent(b".          ", ATTR_DIR, c, 0, time));
        let up = if parent == self.layout.root_cluster {
            0
        } else {
            parent
        };
        buf[DIRENT..2 * DIRENT].copy_from_slice(&dirent(b"..         ", ATTR_DIR, up, 0, time));
        self.write_clusters(io, &[c], &buf);
        let ent = dirent(&[b' '; 11], ATTR_DIR, c, 0, time);
        if let Err(e) = self.insert(io, parent, name, ent, None) {
            self.set(c, 0);
            return Err(e);
        }
        Ok(c)
    }

    /// A file `name` holding `data` in the directory at `parent`; a file of that name already
    /// there is replaced (a directory is an error).
    pub fn add_file(
        &mut self,
        io: &mut dyn SectorIo,
        parent: u32,
        name: &str,
        data: &[u8],
        time: u32,
    ) -> Result<(), FatError> {
        let size = u32::try_from(data.len())
            .map_err(|_| FatError::Name(format!("{name}: larger than 4 GiB")))?;
        if let Some(e) = self.find(io, parent, name)? {
            if e.is_dir() {
                return Err(FatError::Name(format!(
                    "{name}: a directory of that name is there"
                )));
            }
            self.remove(io, parent, &e)?;
        }
        let chain = self.alloc(data.len().div_ceil(self.layout.cluster_bytes()))?;
        self.write_clusters(io, &chain, data);
        let first = chain.first().copied().unwrap_or(0);
        let ent = dirent(&[b' '; 11], ATTR_ARCHIVE, first, size, time);
        self.insert(io, parent, name, ent, None)
    }

    /// Renames entry `e` of the directory at `parent` to `name` in the directory at `to` (the
    /// same one, or another: a move), as FatFs's `f_rename` does: new directory entries with
    /// the old short entry's attributes, times, first cluster and size, the old entries marked
    /// free, and for a directory that moved its `..` pointed at the new parent. The clusters stay
    /// where they are. The name must be free in `to` (but for `e` itself: a change of case).
    ///
    /// Within one directory both changes are in one write of it. Between two, the new entry is
    /// written before the old one goes, so nothing is ever without a name.
    pub fn rename(
        &mut self,
        io: &mut dyn SectorIo,
        parent: u32,
        e: &DirEntry,
        to: u32,
        name: &str,
    ) -> Result<(), FatError> {
        if let Some(there) = self.find(io, to, name)? {
            if !(parent == to && there.slot == e.slot) {
                return Err(FatError::Name(format!("{name}: already there")));
            }
        }
        if e.is_dir() && to != parent {
            // up from the target: `e` must not be on the way
            let mut at = to;
            for _ in 0..64 {
                if at == e.first {
                    return Err(FatError::Name(format!("{}: into itself", e.name)));
                }
                if at == self.root() {
                    break;
                }
                at = self.parent_of(io, at)?;
            }
        }
        let chain = self.chain(parent)?;
        let bytes = self.read_clusters(io, &chain);
        let mut ent = [0u8; DIRENT];
        ent.copy_from_slice(&bytes[e.slot * DIRENT..(e.slot + 1) * DIRENT]);
        if parent == to {
            return self.insert(io, to, name, ent, Some(e));
        }
        self.insert(io, to, name, ent, None)?;
        if e.is_dir() {
            let c = self.chain(e.first)?;
            let mut b = self.read_clusters(io, &c[..1]);
            let up = if to == self.root() { 0 } else { to };
            put_u16(&mut b, DIRENT + 20, (up >> 16) as u16);
            put_u16(&mut b, DIRENT + 26, up as u16);
            self.write_clusters(io, &c[..1], &b);
        }
        self.unlink(io, parent, e)
    }

    /// The first cluster of the directory above the one at `dir`: its `..`.
    fn parent_of(&self, io: &dyn SectorIo, dir: u32) -> Result<u32, FatError> {
        let mut b = [0u8; SECTOR];
        io.read(self.layout.cluster_sector(dir) as u64, &mut b);
        if &b[DIRENT..DIRENT + 11] != b"..         " {
            return Err(FatError::Format(format!("directory {dir} has no ..")));
        }
        let up = u32::from(u16_at(&b, DIRENT + 20)) << 16 | u32::from(u16_at(&b, DIRENT + 26));
        Ok(if up == 0 { self.root() } else { up })
    }

    /// Marks entry `e` of the directory at `parent` free, its clusters left alone.
    fn unlink(&self, io: &mut dyn SectorIo, parent: u32, e: &DirEntry) -> Result<(), FatError> {
        let chain = self.chain(parent)?;
        let mut bytes = self.read_clusters(io, &chain);
        for k in e.first_slot..=e.slot {
            bytes[k * DIRENT] = 0xe5;
        }
        self.write_clusters(io, &chain, &bytes);
        Ok(())
    }

    /// Removes entry `e` of the directory at `parent`, a directory with everything in it.
    pub fn remove(
        &mut self,
        io: &mut dyn SectorIo,
        parent: u32,
        e: &DirEntry,
    ) -> Result<(), FatError> {
        if e.is_dir() {
            for c in self.entries(io, e.first)? {
                self.remove(io, e.first, &c)?;
            }
        }
        if e.first != 0 {
            self.free_chain(e.first)?;
        }
        self.unlink(io, parent, e)
    }

    /// Writes the changed FAT sectors to every FAT copy and the FSInfo's free count and last
    /// allocated cluster.
    pub fn flush(&mut self, io: &mut dyn SectorIo) {
        let l = self.layout.clone();
        for &s in &self.dirty {
            let mut b = [0u8; SECTOR];
            for k in 0..SECTOR / 4 {
                let n = s as usize * SECTOR / 4 + k;
                if let Some(&v) = self.fat.get(n) {
                    put_u32(&mut b, k * 4, v);
                }
            }
            for f in 0..l.n_fats as u32 {
                io.write((l.fat_start() + f * l.fat_sectors + s) as u64, &b);
            }
        }
        self.dirty.clear();
        let mut fi = [0u8; SECTOR];
        io.read(l.fsinfo_sector as u64, &mut fi);
        if u32_at(&fi, 0) == 0x4161_5252 && u32_at(&fi, 484) == 0x6141_7272 {
            put_u32(&mut fi, 488, self.free_clusters());
            put_u32(&mut fi, 492, self.next_free.saturating_sub(1).max(2));
            io.write(l.fsinfo_sector as u64, &fi);
        }
    }
}

/// Finds the FAT volume on a drive the way FatFs's `find_volume` does for partition 0: a VBR at
/// sector 0, else the first MBR partition. Returns the volume's first sector.
pub fn find_volume(read: impl Fn(u64, &mut [u8])) -> Result<u64, FatError> {
    let mut b = [0u8; SECTOR];
    read(0, &mut b);
    if u16_at(&b, 510) != 0xaa55 {
        return Err(FatError::Format("no signature in sector 0".into()));
    }
    let vbr = (b[0] == 0xeb || b[0] == 0xe9 || b[0] == 0xe8)
        && (&b[0x36..0x39] == b"FAT" || &b[0x52..0x57] == b"FAT32");
    if vbr {
        return Ok(0);
    }
    let start = u32_at(&b, 0x1be + 8) as u64;
    if b[0x1be + 4] == 0 || start == 0 {
        return Err(FatError::Format("no partition in the MBR".into()));
    }
    Ok(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(&name83("HELLO.TXT"), b"HELLO   TXT");
        assert_eq!(&name83("SUB"), b"SUB        ");
        assert_eq!(
            short_name("README.TXT", &[]).unwrap(),
            (*b"README  TXT", false)
        );
        assert_eq!(
            short_name("Readme Long Name.txt", &[]).unwrap(),
            (*b"README~1TXT", true)
        );
        assert_eq!(
            short_name("Readme Long Name.txt", &[*b"README~1TXT"]).unwrap(),
            (*b"README~2TXT", true)
        );
        assert_eq!(
            short_name("lower.txt", &[]).unwrap(),
            (*b"LOWER~1 TXT", true)
        );
        assert!(short_name("a.b.c", &[]).unwrap().1);
    }

    #[test]
    fn os_layout_from_firmware_parameters() {
        // FatFs R0.14b f_mkfs on the OS's 0x1000000-sector drive: volume at 63, 64-sector
        // clusters (cst32), FAT size from the first cluster estimate, reserved area grown so
        // the data area starts on a 0x400-sector boundary.
        let l = FatLayout::os_samples_volume(0x100_0000, 2, 0x400, 0).unwrap();
        assert_eq!(l.hidden_sectors, 63);
        assert_eq!(l.total_sectors, 0xff_ffc1);
        assert_eq!(l.sectors_per_cluster, 64);
        assert_eq!(l.fat_sectors, 2049);
        assert_eq!(l.reserved_sectors, 32 + 927);
        assert_eq!((l.hidden_sectors + l.data_start()) % 0x400, 0);
        assert_eq!(l.cluster_count(), 262_064);
        let m = mbr(0x100_0000, 63, l.total_sectors, 0x0c);
        assert_eq!(
            &m[0x1be..0x1ce],
            &[0, 1, 1, 0, 0x0c, 85, 1, 0x14, 63, 0, 0, 0, 0xc1, 0xff, 0xff, 0]
        );
    }

    #[test]
    fn os_volume_reads_back() {
        // A smaller drive keeps the test light; the code path is the same.
        let drive = 0x20_0000;
        let (l, disk) =
            format_os_samples_volume(drive, 0x1234, None, TreeOptions::default(), 0).unwrap();
        let base = find_volume(|s, b| disk.read(s * SECTOR as u64, b)).unwrap();
        assert_eq!(base, 63);
        let r = FatReader::open(|s, b| disk.read((base + s) * SECTOR as u64, b)).unwrap();
        assert_eq!(r.layout, l);
        assert_eq!(r.label().unwrap().as_deref(), Some("XY"));
        assert!(r.tree().unwrap().is_empty());
        let fi = disk.read_vec((base + 1) * SECTOR as u64, SECTOR);
        assert_eq!(u32_at(&fi, 488), l.cluster_count() - 1);
        assert_eq!(u32_at(&fi, 492), 2);
    }
}
