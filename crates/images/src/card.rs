//! The card's two volumes as files and folders: listing them, reading files out, adding files
//! and folders, renaming, moving and deleting them, on the card's user-area sectors directly,
//! whatever firmware is running (`docs/images.md`, "The storage browser").
//!
//! - **yaffs2** (`/yaffs2`, user sectors from 0): listed from a scan of the chunks' tags and
//!   headers ([`ScannedVolume::scan_meta`]); written with a [`yaffs::Editor`]: new chunks in empty
//!   blocks with sequence numbers above every one in use, as yaffs writes after a mount, so the
//!   OS's next mount finds them by its scan.
//! - **FAT** (the samples volume, FatFs sectors mapped as `fat_diskio.cpp` maps them,
//!   [`emmc::fat_to_user`]): listed by walking the directories; written with a [`FatEditor`].
//!
//! Editing a volume a running OS has mounted would race its caches, so the callers edit a copy
//! of the card and start the OS again on it (`frontend::storage`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::emmc::{self, EmmcImage, Partition, SECTOR};
use crate::fat::{self, FatEditor, SectorIo};
use crate::yaffs::{self, Attrs, ScannedVolume, VolumeIo};

/// The card's user area, read by sector (`lba` and `buf` in whole sectors).
pub trait CardRead {
    fn read(&self, lba: u64, buf: &mut [u8]);
}

/// The card's user area, read and written by sector.
pub trait CardIo: CardRead {
    fn write(&mut self, lba: u64, data: &[u8]);
}

impl CardRead for EmmcImage {
    fn read(&self, lba: u64, buf: &mut [u8]) {
        EmmcImage::read(self, Partition::User, lba, buf)
    }
}

impl CardIo for EmmcImage {
    fn write(&mut self, lba: u64, data: &[u8]) {
        EmmcImage::write(self, Partition::User, lba, data)
    }
}

/// Bytes `off..off + buf.len()` of the user area from sector `first` on, any alignment.
pub(crate) fn read_bytes(card: &dyn CardRead, first: u64, off: u64, buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    let s0 = off / SECTOR as u64;
    let s1 = (off + buf.len() as u64).div_ceil(SECTOR as u64);
    let skip = (off - s0 * SECTOR as u64) as usize;
    if skip == 0 && buf.len().is_multiple_of(SECTOR) {
        card.read(first + s0, buf);
        return;
    }
    let mut tmp = vec![0u8; ((s1 - s0) as usize) * SECTOR];
    card.read(first + s0, &mut tmp);
    buf.copy_from_slice(&tmp[skip..skip + buf.len()]);
}

/// The yaffs2 volume of a card, as [`VolumeIo`].
struct YaffsOn<'a>(&'a mut dyn CardIo);

impl VolumeIo for YaffsOn<'_> {
    fn read(&self, off: u64, buf: &mut [u8]) {
        read_bytes(self.0, emmc::YAFFS_FIRST_SECTOR, off, buf)
    }
    fn write(&mut self, off: u64, data: &[u8]) {
        let sec = SECTOR as u64;
        if off.is_multiple_of(sec) && (data.len() as u64).is_multiple_of(sec) {
            self.0.write(emmc::YAFFS_FIRST_SECTOR + off / sec, data);
            return;
        }
        // read, modify, write the sectors it touches (the appender writes whole chunks)
        let s0 = off / sec;
        let s1 = (off + data.len() as u64).div_ceil(sec);
        let mut tmp = vec![0u8; ((s1 - s0) * sec) as usize];
        self.0.read(emmc::YAFFS_FIRST_SECTOR + s0, &mut tmp);
        let skip = (off - s0 * sec) as usize;
        tmp[skip..skip + data.len()].copy_from_slice(data);
        self.0.write(emmc::YAFFS_FIRST_SECTOR + s0, &tmp);
    }
}

pub(crate) fn yaffs_scan(card: &dyn CardRead) -> ScannedVolume {
    ScannedVolume::scan_meta(yaffs::VOLUME_BLOCKS, |o, b| {
        read_bytes(card, emmc::YAFFS_FIRST_SECTOR, o, b)
    })
}

/// FatFs sectors of the FAT volume from its boot sector at FatFs sector `base`.
struct FatOn<'a> {
    card: &'a mut dyn CardIo,
    base: u64,
}

impl SectorIo for FatOn<'_> {
    fn read(&self, s: u64, buf: &mut [u8]) {
        fat_read(self.card, self.base + s, buf)
    }
    fn write(&mut self, s: u64, data: &[u8]) {
        for (i, c) in data.chunks(SECTOR).enumerate() {
            let mut b = [0u8; SECTOR];
            b[..c.len()].copy_from_slice(c);
            self.card
                .write(emmc::fat_to_user(self.base + s + i as u64), &b);
        }
    }
}

/// Read-only [`SectorIo`] for listing (its writes are never called).
pub(crate) struct FatRead<'a> {
    pub(crate) card: &'a dyn CardRead,
    pub(crate) base: u64,
}

impl SectorIo for FatRead<'_> {
    fn read(&self, s: u64, buf: &mut [u8]) {
        fat_read(self.card, self.base + s, buf)
    }
    fn write(&mut self, _s: u64, _data: &[u8]) {
        unreachable!("a listing writes nothing")
    }
}

/// FatFs sectors from `s`, through the OS's mapping (contiguous runs read at once).
fn fat_read(card: &dyn CardRead, s: u64, buf: &mut [u8]) {
    let n = buf.len().div_ceil(SECTOR) as u64;
    let mut done = 0u64;
    while done < n {
        let at = s + done;
        // the mapping is contiguous up to the rotation point
        let run_end = if at < emmc::FAT_ROTATE {
            emmc::FAT_ROTATE
        } else {
            u64::MAX
        };
        let k = (n - done).min(run_end - at);
        let a = (done as usize) * SECTOR;
        let b = (a + k as usize * SECTOR).min(buf.len());
        card.read(emmc::fat_to_user(at), &mut buf[a..b]);
        done += k;
    }
}

/// The FAT volume's boot sector (FatFs sector), or why there is none.
pub(crate) fn fat_base(card: &dyn CardRead) -> Result<u64, CardError> {
    let mut s0 = [0u8; SECTOR];
    fat_read(card, 0, &mut s0);
    if s0.iter().all(|&b| b == 0) {
        return Err(CardError(
            "not formatted yet (the OS formats it when it first starts)".into(),
        ));
    }
    Ok(fat::find_volume(|s, b| fat_read(card, s, b))?)
}

/// Why a storage operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardError(pub String);

impl fmt::Display for CardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CardError {}

impl From<yaffs::YaffsError> for CardError {
    fn from(e: yaffs::YaffsError) -> Self {
        CardError(e.to_string())
    }
}
impl From<fat::FatError> for CardError {
    fn from(e: fat::FatError) -> Self {
        CardError(e.to_string())
    }
}
impl From<std::io::Error> for CardError {
    fn from(e: std::io::Error) -> Self {
        CardError(e.to_string())
    }
}

/// One of the card's two volumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Volume {
    /// `/yaffs2`: the OS's own files and the factory content.
    Yaffs,
    /// The samples volume (FAT32, label `XY`).
    Fat,
}

impl Volume {
    pub const ALL: [Volume; 2] = [Volume::Yaffs, Volume::Fat];

    /// A short name (`yaffs2`, `fat`).
    pub fn name(self) -> &'static str {
        match self {
            Volume::Yaffs => "yaffs2",
            Volume::Fat => "fat",
        }
    }

    pub fn from_name(s: &str) -> Option<Volume> {
        Volume::ALL.into_iter().find(|v| v.name() == s)
    }
}

/// What a listed entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A yaffs symbolic or hard link (listed, not followed).
    Link,
}

/// One entry of a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// The parent: 0 for the volume's root, else the parent's index in the listing plus 1
    /// (always an earlier entry).
    pub parent: u32,
    pub name: String,
    pub kind: Kind,
    /// A file's size in bytes (0 otherwise).
    pub size: u64,
    /// Last modified, seconds since 1970 UTC (0: not known).
    pub mtime: i64,
}

/// A volume's entries, parents before children, each directory's entries in name order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub nodes: Vec<Node>,
    /// Bytes in use and free.
    pub used: u64,
    pub free: u64,
    /// The volume label (FAT), if any.
    pub label: Option<String>,
}

impl Listing {
    /// Entry `i`'s path from the volume's root (`a/b/c`).
    pub fn path(&self, i: usize) -> String {
        let mut parts = vec![self.nodes[i].name.as_str()];
        let mut p = self.nodes[i].parent;
        let mut guard = 0;
        while p != 0 && guard < 256 {
            let n = &self.nodes[p as usize - 1];
            parts.push(&n.name);
            p = n.parent;
            guard += 1;
        }
        parts.reverse();
        parts.join("/")
    }

    /// The index of the entry at `path`.
    pub fn find(&self, path: &str) -> Option<usize> {
        (0..self.nodes.len()).find(|&i| self.path(i) == path)
    }

    fn from_paths(entries: BTreeMap<String, (Kind, u64, i64)>) -> Listing {
        let mut idx: BTreeMap<String, u32> = BTreeMap::new();
        let mut nodes = Vec::new();
        // parents first: shorter paths of a branch sort before longer ones component-wise
        let mut keys: Vec<&String> = entries.keys().collect();
        keys.sort_by(|a, b| a.split('/').cmp(b.split('/')));
        for path in keys {
            // the volume's root itself (yaffs2's root object has the empty path) is no entry
            if path.is_empty() {
                continue;
            }
            let (kind, size, mtime) = entries[path];
            let (parent, name) = match path.rsplit_once('/') {
                Some((p, n)) => match idx.get(p) {
                    Some(&i) => (i, n),
                    None => continue,
                },
                None => (0, path.as_str()),
            };
            nodes.push(Node {
                parent,
                name: name.to_string(),
                kind,
                size,
                mtime,
            });
            idx.insert(path.clone(), nodes.len() as u32);
        }
        Listing {
            nodes,
            ..Listing::default()
        }
    }
}

/// The FAT packing ([`fat::fat_time`]) of `t` seconds since 1970 UTC, clamped to FAT's range
/// (1980 to 2107).
pub fn unix_to_fat(t: i64) -> u32 {
    let lo = 315_532_800; // 1980-01-01
    let hi = 4_354_819_199; // 2107-12-31 23:59:59
    let t = t.clamp(lo, hi);
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    fat::fat_time(y as u32, m, d, secs / 3600, secs / 60 % 60, secs % 60)
}

/// Seconds since 1970 UTC of a FAT packed date and time (0 for a zero date).
pub fn fat_to_unix(p: u32) -> i64 {
    let date = p >> 16;
    if date == 0 {
        return 0;
    }
    let y = 1980 + (date >> 9) as i64;
    let m = ((date >> 5) & 15).clamp(1, 12);
    let d = (date & 31).max(1);
    let time = p & 0xffff;
    let s = (time >> 11) as i64 * 3600 + ((time >> 5) & 63) as i64 * 60 + (time & 31) as i64 * 2;
    days_from_civil(y, m, d) * 86_400 + s
}

/// `t` (seconds since 1970) as `YYYY-MM-DD HH:MM` UTC; empty for 0 (not known).
pub fn utc_text(t: i64) -> String {
    if t == 0 {
        return String::new();
    }
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s / 60 % 60)
}

/// The civil date of a day count from 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Lists volume `v` of `card`.
pub fn list(card: &dyn CardRead, v: Volume) -> Result<Listing, CardError> {
    match v {
        Volume::Yaffs => {
            let s = yaffs_scan(card);
            let mut m = BTreeMap::new();
            for o in s.objects.values() {
                let Some(p) = s.path(o.id) else { continue };
                let kind = match o.otype {
                    yaffs::TYPE_DIRECTORY => Kind::Dir,
                    yaffs::TYPE_FILE => Kind::File,
                    yaffs::TYPE_SYMLINK | yaffs::TYPE_HARDLINK => Kind::Link,
                    _ => continue,
                };
                m.insert(p, (kind, o.size, i64::from(o.mtime)));
            }
            let mut l = Listing::from_paths(m);
            let used = s.block_seq.iter().filter(|&&q| q != 0).count() as u64;
            l.used = used * yaffs::BLOCK_BYTES as u64;
            l.free = (yaffs::VOLUME_BLOCKS as u64 - used) * yaffs::BLOCK_BYTES as u64;
            Ok(l)
        }
        Volume::Fat => {
            let base = fat_base(card)?;
            let io = FatRead { card, base };
            let ed = FatEditor::open(&io)?;
            let mut m = BTreeMap::new();
            walk_fat(&ed, &io, ed.root(), "", &mut m, 0)?;
            let mut l = Listing::from_paths(m);
            let cb = ed.layout.cluster_bytes() as u64;
            let free = u64::from(ed.free_clusters());
            l.free = free * cb;
            l.used = (u64::from(ed.layout.cluster_count()) - free) * cb;
            let mut root = vec![0u8; ed.layout.cluster_bytes()];
            io.read(ed.layout.cluster_sector(ed.root()) as u64, &mut root);
            l.label = root
                .chunks(fat::DIRENT)
                .take_while(|e| e[0] != 0)
                .find(|e| e[0] != 0xe5 && e[11] & 0x3f == fat::ATTR_VOLUME)
                .map(|e| String::from_utf8_lossy(&e[..11]).trim_end().to_string());
            Ok(l)
        }
    }
}

fn walk_fat(
    ed: &FatEditor,
    io: &dyn SectorIo,
    dir: u32,
    prefix: &str,
    out: &mut BTreeMap<String, (Kind, u64, i64)>,
    depth: usize,
) -> Result<(), CardError> {
    if depth > 32 {
        return Err(CardError("FAT: directories nested too deep".into()));
    }
    for e in ed.entries(io, dir)? {
        let p = join(prefix, &e.name);
        if e.is_dir() {
            out.insert(p.clone(), (Kind::Dir, 0, fat_to_unix(e.mtime)));
            walk_fat(ed, io, e.first, &p, out, depth + 1)?;
        } else {
            out.insert(p, (Kind::File, u64::from(e.size), fat_to_unix(e.mtime)));
        }
    }
    Ok(())
}

pub(crate) fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

pub(crate) fn components(path: &str) -> Vec<&str> {
    path.split('/').filter(|c| !c.is_empty()).collect()
}

/// A file or a folder with its contents, going onto the card or coming off it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    /// Last modified, seconds since 1970 UTC.
    pub mtime: i64,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    File(Vec<u8>),
    Dir(Vec<Item>),
}

fn mtime_of(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

impl Item {
    /// A host file or folder (a folder with everything in it, names starting with `.` left
    /// out: `.DS_Store` and the like are not content), links followed.
    pub fn from_host(path: &Path) -> Result<Item, CardError> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| CardError(format!("{}: not a UTF-8 file name", path.display())))?
            .to_string();
        let m =
            std::fs::metadata(path).map_err(|e| CardError(format!("{}: {e}", path.display())))?;
        let body = if m.is_dir() {
            let mut kids = Vec::new();
            let mut names: Vec<PathBuf> = std::fs::read_dir(path)
                .map_err(|e| CardError(format!("{}: {e}", path.display())))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            names.sort();
            for p in names {
                kids.push(Item::from_host(&p)?);
            }
            Body::Dir(kids)
        } else {
            Body::File(
                std::fs::read(path).map_err(|e| CardError(format!("{}: {e}", path.display())))?,
            )
        };
        Ok(Item {
            name,
            mtime: mtime_of(&m),
            body,
        })
    }

    /// File bytes in it, all levels.
    pub fn bytes(&self) -> u64 {
        match &self.body {
            Body::File(d) => d.len() as u64,
            Body::Dir(k) => k.iter().map(Item::bytes).sum(),
        }
    }

    /// The space its files take in whole units of `unit` bytes.
    fn space(&self, unit: u64) -> u64 {
        match &self.body {
            Body::File(d) => (d.len() as u64).div_ceil(unit) * unit,
            Body::Dir(k) => k.iter().map(|i| i.space(unit)).sum(),
        }
    }

    /// Files in it, all levels (a file is one).
    pub fn files(&self) -> usize {
        match &self.body {
            Body::File(_) => 1,
            Body::Dir(k) => k.iter().map(Item::files).sum(),
        }
    }

    /// Writes it into host folder `dir` under its name, or, when that name is taken, under
    /// `name 2.ext`, `name 3.ext`, ... (nothing on the host is overwritten); the path written.
    /// Folders are written whole into the new folder.
    pub fn write_to(&self, dir: &Path) -> Result<PathBuf, CardError> {
        let taken = |n: &str| std::fs::symlink_metadata(dir.join(n)).is_ok();
        let target = dir.join(free_name(&self.name, taken));
        self.write_at(&target)?;
        Ok(target)
    }

    fn write_at(&self, p: &Path) -> Result<(), CardError> {
        let err = |e: std::io::Error| CardError(format!("{}: {e}", p.display()));
        match &self.body {
            Body::File(d) => std::fs::write(p, d).map_err(err)?,
            Body::Dir(kids) => {
                std::fs::create_dir(p).map_err(err)?;
                for k in kids {
                    k.write_at(&p.join(&k.name))?;
                }
            }
        }
        Ok(())
    }
}

/// Object `id` with everything in it (`None` for a link; links in a folder are left out).
fn yaffs_item(s: &ScannedVolume, id: u32, read: &dyn Fn(u64, &mut [u8])) -> Option<Item> {
    let o = &s.objects[&id];
    let name = String::from_utf8_lossy(&o.name).into_owned();
    let body = match o.otype {
        yaffs::TYPE_FILE => Body::File(s.read_data(id, read)),
        yaffs::TYPE_DIRECTORY => {
            let mut kids: Vec<&yaffs::ScannedObject> = s.children(id).collect();
            kids.sort_by(|a, b| a.name.cmp(&b.name));
            Body::Dir(
                kids.iter()
                    .filter_map(|k| yaffs_item(s, k.id, read))
                    .collect(),
            )
        }
        _ => return None,
    };
    Some(Item {
        name,
        mtime: i64::from(o.mtime),
        body,
    })
}

/// FAT entry `e` with everything in it.
fn fat_item(ed: &FatEditor, io: &dyn SectorIo, e: &fat::DirEntry) -> Result<Item, CardError> {
    let body = if e.is_dir() {
        let mut kids = Vec::new();
        for k in ed.entries(io, e.first)? {
            kids.push(fat_item(ed, io, &k)?);
        }
        Body::Dir(kids)
    } else {
        Body::File(ed.read_file(io, e)?)
    };
    Ok(Item {
        name: e.name.clone(),
        mtime: fat_to_unix(e.mtime),
        body,
    })
}

/// Reads the entries at `paths` of volume `v` off `card`, folders with everything in them.
pub fn read_items(
    card: &dyn CardRead,
    v: Volume,
    paths: &[String],
) -> Result<Vec<Item>, CardError> {
    match v {
        Volume::Yaffs => {
            let s = yaffs_scan(card);
            let read = |o: u64, b: &mut [u8]| read_bytes(card, emmc::YAFFS_FIRST_SECTOR, o, b);
            let by_path: BTreeMap<String, u32> = s
                .objects
                .keys()
                .filter_map(|&id| s.path(id).map(|p| (p, id)))
                .collect();
            paths
                .iter()
                .map(|p| {
                    let id = by_path
                        .get(&components(p).join("/"))
                        .ok_or_else(|| CardError(format!("{p}: not on the yaffs2 volume")))?;
                    yaffs_item(&s, *id, &read).ok_or_else(|| CardError(format!("{p}: a link")))
                })
                .collect()
        }
        Volume::Fat => {
            let base = fat_base(card)?;
            let io = FatRead { card, base };
            let ed = FatEditor::open(&io)?;
            paths
                .iter()
                .map(|p| {
                    let (_, e) = fat_lookup(&ed, &io, p)?;
                    fat_item(&ed, &io, &e)
                })
                .collect()
        }
    }
}

/// The entry at `path` and the first cluster of the directory holding it.
fn fat_lookup(
    ed: &FatEditor,
    io: &dyn SectorIo,
    path: &str,
) -> Result<(u32, fat::DirEntry), CardError> {
    let parts = components(path);
    let Some((last, dirs)) = parts.split_last() else {
        return Err(CardError("the volume's root".into()));
    };
    let mut dir = ed.root();
    for d in dirs {
        let e = ed
            .find(io, dir, d)?
            .filter(fat::DirEntry::is_dir)
            .ok_or_else(|| CardError(format!("{path}: no folder {d}")))?;
        dir = e.first;
    }
    let e = ed
        .find(io, dir, last)?
        .ok_or_else(|| CardError(format!("{path}: not on the FAT volume")))?;
    Ok((dir, e))
}

/// What an edit did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    /// Entries of the same name that were replaced (added) or removed (deleted).
    pub replaced: usize,
    /// Entries added under another name, theirs being one the volume cannot hold.
    pub renamed: usize,
}

impl Summary {
    /// This and `o`.
    pub fn add(&mut self, o: Summary) {
        self.files += o.files;
        self.dirs += o.dirs;
        self.bytes += o.bytes;
        self.replaced += o.replaced;
        self.renamed += o.renamed;
    }
}

/// Why volume `v` cannot hold an entry called `name`, in words for the person typing it
/// (`None`: it can). FAT: [`fat::valid_name`]; yaffs2: up to 255 bytes, any but `/` and NUL.
/// Whether another entry has the name already is [`same_entry`]'s question.
pub fn name_problem(v: Volume, name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Type a name.".into());
    }
    if name == "." || name == ".." {
        return Some(format!("\u{201c}{name}\u{201d} can't be used as a name."));
    }
    let bad = match v {
        Volume::Fat => name
            .chars()
            .find(|&c| c < ' ' || c == '\x7f' || fat::NAME_BAD.contains(c)),
        Volume::Yaffs => name.chars().find(|&c| c < ' ' || c == '\x7f' || c == '/'),
    };
    match bad {
        Some(c) if c.is_control() => {
            return Some("A name can't contain control characters.".into())
        }
        Some(c) => return Some(format!("A name here can't contain {c}")),
        None => {}
    }
    let (n, max) = match v {
        Volume::Fat => (name.encode_utf16().count(), 255),
        Volume::Yaffs => (name.len(), yaffs::NAME_MAX),
    };
    if n > max {
        return Some(format!("The name is {} too long.", n - max));
    }
    if v == Volume::Fat && name.ends_with([' ', '.']) {
        return Some("A name here can't end with a space or a full stop.".into());
    }
    None
}

/// Whether `a` and `b` name the same entry of a folder of `v`: FAT compares without case.
pub fn same_entry(v: Volume, a: &str, b: &str) -> bool {
    match v {
        Volume::Yaffs => a == b,
        Volume::Fat => fat::same_name(a, b),
    }
}

/// `name` when `taken` says it is free, else the first free of `stem 2.ext`, `stem 3.ext`, ...
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| format!("{stem} {n}{ext}"))
        .find(|n| !taken(n))
        .expect("a free name")
}

/// `name` with what volume `v` cannot hold replaced by `_` (a host file may be called
/// `what?.wav`; FatFs could not open that).
pub fn fitting_name(v: Volume, name: &str) -> String {
    if name_problem(v, name).is_none() {
        return name.to_string();
    }
    let mut out: String = name
        .chars()
        .map(|c| {
            let ok = match v {
                Volume::Fat => c >= ' ' && c != '\x7f' && !fat::NAME_BAD.contains(c),
                Volume::Yaffs => c != '\0' && c != '/',
            };
            if ok {
                c
            } else {
                '_'
            }
        })
        .collect();
    if v == Volume::Fat {
        let keep = out.trim_end_matches([' ', '.']).len();
        out.truncate(keep);
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// A folder's path and an entry's name in it, from the entry's path.
pub fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// An entry as an [`Editor`] finds it: on the yaffs2 volume its object; on FAT the directory
/// holding it (first cluster) and its entry.
#[derive(Clone, Debug)]
enum Found {
    Yaffs(u32, Kind),
    Fat(u32, fat::DirEntry),
}

impl Found {
    fn kind(&self) -> Kind {
        match self {
            Found::Yaffs(_, k) => *k,
            Found::Fat(_, e) if e.is_dir() => Kind::Dir,
            Found::Fat(..) => Kind::File,
        }
    }
}

fn kind_of(o: &yaffs::ScannedObject) -> Kind {
    match o.otype {
        yaffs::TYPE_DIRECTORY => Kind::Dir,
        yaffs::TYPE_FILE => Kind::File,
        _ => Kind::Link,
    }
}

/// A run of changes to a card's volumes, each volume opened once at its first change (one
/// scan of the yaffs2 volume, one read of the FAT), written out by [`Editor::finish`].
///
/// Paths are from the volume's root (`a/b/c`). Nothing is promised about the card after an
/// error, nor before `finish`: edit a copy.
pub struct Editor<'a> {
    card: &'a mut dyn CardIo,
    /// Seconds since 1970, for what has no time of its own.
    now: i64,
    yaffs: Option<yaffs::Editor>,
    fat: Option<(u64, FatEditor)>,
}

impl<'a> Editor<'a> {
    pub fn new(card: &'a mut dyn CardIo, now: i64) -> Editor<'a> {
        Editor {
            card,
            now,
            yaffs: None,
            fat: None,
        }
    }

    fn yaffs(&mut self) -> (&mut yaffs::Editor, YaffsOn<'_>) {
        let mut io = YaffsOn(&mut *self.card);
        let t = self.now.clamp(0, u32::MAX as i64) as u32;
        let e = self.yaffs.get_or_insert_with(|| {
            yaffs::Editor::open(yaffs::VOLUME_BLOCKS, &mut io, Attrs::at(t))
        });
        (e, io)
    }

    fn fat(&mut self) -> Result<(&mut FatEditor, FatOn<'_>), CardError> {
        if self.fat.is_none() {
            let base = fat_base(self.card)?;
            let ed = FatEditor::open(&FatRead {
                card: self.card,
                base,
            })?;
            self.fat = Some((base, ed));
        }
        let (base, ed) = self.fat.as_mut().expect("opened");
        let io = FatOn {
            card: &mut *self.card,
            base: *base,
        };
        Ok((ed, io))
    }

    /// The entry at `path`, if there is one.
    fn find(&mut self, v: Volume, path: &str) -> Result<Option<Found>, CardError> {
        let parts = components(path);
        let Some((last, dirs)) = parts.split_last() else {
            return Err(CardError(
                "that is the whole volume, not a file in it".into(),
            ));
        };
        match v {
            Volume::Yaffs => {
                let (e, _) = self.yaffs();
                let mut at = yaffs::OBJ_ROOT;
                for d in dirs {
                    match e.child(at, d.as_bytes()) {
                        Some(o) if o.otype == yaffs::TYPE_DIRECTORY => at = o.id,
                        _ => return Ok(None),
                    }
                }
                Ok(e.child(at, last.as_bytes())
                    .map(|o| Found::Yaffs(o.id, kind_of(o))))
            }
            Volume::Fat => {
                let (ed, io) = self.fat()?;
                let mut at = ed.root();
                for d in dirs {
                    match ed.find(&io, at, d)? {
                        Some(e) if e.is_dir() => at = e.first,
                        _ => return Ok(None),
                    }
                }
                Ok(ed.find(&io, at, last)?.map(|e| Found::Fat(at, e)))
            }
        }
    }

    fn need(&mut self, v: Volume, path: &str) -> Result<Found, CardError> {
        let f = self
            .find(v, path)?
            .ok_or_else(|| CardError(format!("{path}: no longer there")))?;
        // the volume's own directories (lost+found and the like)
        if matches!(f, Found::Yaffs(id, _) if id <= yaffs::OBJ_DELETED) {
            return Err(CardError(format!("{path}: part of the file system itself")));
        }
        Ok(f)
    }

    /// What is at `path`.
    pub fn kind(&mut self, v: Volume, path: &str) -> Result<Option<Kind>, CardError> {
        Ok(self.find(v, path)?.map(|f| f.kind()))
    }

    /// Whether a link is at `path` or anywhere in it ([`Editor::read`] leaves links out, and
    /// FAT has none).
    pub fn has_links(&mut self, v: Volume, path: &str) -> Result<bool, CardError> {
        fn any(s: &ScannedVolume, id: u32) -> bool {
            kind_of(&s.objects[&id]) == Kind::Link || s.children(id).any(|k| any(s, k.id))
        }
        Ok(match self.need(v, path)? {
            Found::Yaffs(id, _) => any(&self.yaffs().0.vol, id),
            Found::Fat(..) => false,
        })
    }

    /// The names in the folder `id` ([`Editor::folder`]).
    fn names(&mut self, v: Volume, id: u32) -> Result<Vec<String>, CardError> {
        Ok(match v {
            Volume::Yaffs => {
                let (e, _) = self.yaffs();
                e.vol
                    .children(id)
                    .map(|o| String::from_utf8_lossy(&o.name).into_owned())
                    .collect()
            }
            Volume::Fat => {
                let (ed, io) = self.fat()?;
                ed.entries(&io, id)?.into_iter().map(|e| e.name).collect()
            }
        })
    }

    /// The folder at `path` (yaffs2: its object id; FAT: its first cluster). Missing folders
    /// on the way are made when `made` counts them, else an error.
    fn folder(
        &mut self,
        v: Volume,
        path: &str,
        mut made: Option<&mut Summary>,
    ) -> Result<u32, CardError> {
        let now = self.now;
        let mut at = match v {
            Volume::Yaffs => yaffs::OBJ_ROOT,
            Volume::Fat => self.fat()?.0.root(),
        };
        for c in components(path) {
            let next = match v {
                Volume::Yaffs => {
                    let (e, _) = self.yaffs();
                    e.child(at, c.as_bytes()).map(|o| (o.id, kind_of(o)))
                }
                Volume::Fat => {
                    let (ed, io) = self.fat()?;
                    ed.find(&io, at, c)?.map(|e| {
                        let k = if e.is_dir() { Kind::Dir } else { Kind::File };
                        (e.first, k)
                    })
                }
            };
            at = match (next, made.as_deref_mut()) {
                (Some((id, Kind::Dir)), _) => id,
                (Some(_), _) => return Err(CardError(format!("{path}: {c} is not a folder"))),
                (None, None) => return Err(CardError(format!("{path}: no folder {c}"))),
                (None, Some(sum)) => {
                    sum.dirs += 1;
                    self.new_folder(v, at, c, now)?
                }
            };
        }
        Ok(at)
    }

    fn new_folder(&mut self, v: Volume, at: u32, name: &str, t: i64) -> Result<u32, CardError> {
        Ok(match v {
            Volume::Yaffs => {
                let (e, mut io) = self.yaffs();
                let t = t.clamp(0, u32::MAX as i64) as u32;
                e.mkdir(&mut io, at, name.as_bytes(), t)?
            }
            Volume::Fat => {
                let (ed, mut io) = self.fat()?;
                ed.mkdir(&mut io, at, name, unix_to_fat(t))?
            }
        })
    }

    /// Refuses `items` when volume `v` has no room for their bytes (in whole clusters or
    /// chunks).
    fn check_room(&mut self, v: Volume, items: &[Item]) -> Result<(), CardError> {
        let (room, unit) = match v {
            Volume::Yaffs => (self.yaffs().0.room(), yaffs::DATA_BYTES as u64),
            Volume::Fat => {
                let ed = self.fat()?.0;
                let cb = ed.layout.cluster_bytes() as u64;
                (u64::from(ed.free_clusters()) * cb, cb)
            }
        };
        let need: u64 = items.iter().map(|it| it.space(unit)).sum();
        if need > room {
            let mb = |n: u64| format!("{:.1} MB", n as f64 / 1e6);
            return Err(CardError(format!(
                "not enough space: {} needed, {} free",
                mb(need),
                mb(room)
            )));
        }
        Ok(())
    }

    /// Makes the folder `path`; the folder it goes in must be there and the name free.
    pub fn mkdir(&mut self, v: Volume, path: &str) -> Result<(), CardError> {
        let (dir, name) = split_path(path);
        self.check_new(v, path, name)?;
        let at = self.folder(v, dir, None)?;
        let now = self.now;
        self.new_folder(v, at, name, now)?;
        Ok(())
    }

    /// Refuses a `name` the volume cannot hold and a `path` that is taken.
    fn check_new(&mut self, v: Volume, path: &str, name: &str) -> Result<(), CardError> {
        if let Some(why) = name_problem(v, name) {
            return Err(CardError(format!("{name}: {why}")));
        }
        if self.find(v, path)?.is_some() {
            return Err(CardError(format!("{path}: already there")));
        }
        Ok(())
    }

    /// Puts `it` into folder `dir` (made if missing), under its name. A file replaces a file of
    /// the same name; a folder merges into a folder of the same name; a file over a folder or a
    /// folder over a file is refused. A name the volume cannot hold is changed to one it can
    /// ([`Summary::renamed`]).
    pub fn put(&mut self, v: Volume, dir: &str, it: &Item) -> Result<Summary, CardError> {
        let mut sum = Summary::default();
        self.check_room(v, std::slice::from_ref(it))?;
        let at = self.folder(v, dir, Some(&mut sum))?;
        self.put_at(v, at, it, &mut sum)?;
        Ok(sum)
    }

    fn put_at(
        &mut self,
        v: Volume,
        at: u32,
        it: &Item,
        sum: &mut Summary,
    ) -> Result<(), CardError> {
        let mut name = fitting_name(v, &it.name);
        let changed = name != it.name;
        let there = |ed: &mut Self, name: &str| -> Result<Option<(u32, Kind)>, CardError> {
            Ok(match v {
                Volume::Yaffs => {
                    let (e, _) = ed.yaffs();
                    e.child(at, name.as_bytes()).map(|o| (o.id, kind_of(o)))
                }
                Volume::Fat => {
                    let (e, io) = ed.fat()?;
                    e.find(&io, at, name)?.map(|e| {
                        let k = if e.is_dir() { Kind::Dir } else { Kind::File };
                        (e.first, k)
                    })
                }
            })
        };
        let mut old = there(self, &name)?;
        if changed {
            sum.renamed += 1;
            // two host names may become one: neither replaces the other
            if old.is_some() {
                let names = self.names(v, at)?;
                name = free_name(&name, |n| names.iter().any(|x| same_entry(v, x, n)));
                old = None;
            }
        }
        match (&it.body, old) {
            (Body::File(_), Some((_, Kind::Dir))) => {
                Err(CardError(format!("{name}: a folder is there")))
            }
            (Body::Dir(_), Some((_, k))) if k != Kind::Dir => {
                Err(CardError(format!("{name}: a file is there")))
            }
            (Body::File(d), old) => {
                match v {
                    Volume::Yaffs => {
                        let (e, mut io) = self.yaffs();
                        if let Some((id, _)) = old {
                            e.delete(&mut io, id)?;
                        }
                        let t = it.mtime.clamp(0, u32::MAX as i64) as u32;
                        e.file(&mut io, at, name.as_bytes(), d, t)?;
                    }
                    Volume::Fat => {
                        let (e, mut io) = self.fat()?;
                        e.add_file(&mut io, at, &name, d, unix_to_fat(it.mtime))?;
                    }
                }
                sum.replaced += usize::from(old.is_some());
                sum.files += 1;
                sum.bytes += d.len() as u64;
                Ok(())
            }
            (Body::Dir(kids), old) => {
                let id = match old {
                    Some((id, _)) => id,
                    None => {
                        sum.dirs += 1;
                        self.new_folder(v, at, &name, it.mtime)?
                    }
                };
                for k in kids {
                    self.put_at(v, id, k, sum)?;
                }
                Ok(())
            }
        }
    }

    /// The entry at `path` with everything in it.
    pub fn read(&mut self, v: Volume, path: &str) -> Result<Item, CardError> {
        match self.find(v, path)? {
            None => Err(CardError(format!("{path}: no longer there"))),
            Some(Found::Yaffs(id, _)) => {
                let (e, io) = self.yaffs();
                yaffs_item(&e.vol, id, &|o, b| io.read(o, b))
                    .ok_or_else(|| CardError(format!("{path}: a link")))
            }
            Some(Found::Fat(_, entry)) => {
                let (ed, io) = self.fat()?;
                fat_item(ed, &io, &entry)
            }
        }
    }

    /// Renames or moves the entry at `from` to the path `to` of the same volume, in place:
    /// one new object header on yaffs2 ([`yaffs::Appender::rename`]), new directory entries on FAT
    /// ([`FatEditor::rename`]); no file data is read or written, and dates and attributes stay.
    /// `to` must be free (a change of case on FAT is a rename like any other) and its folder
    /// there; a folder cannot go into itself.
    pub fn rename(&mut self, v: Volume, from: &str, to: &str) -> Result<(), CardError> {
        let (from, to) = (components(from).join("/"), components(to).join("/"));
        if from == to {
            return Ok(());
        }
        let f = self.need(v, &from)?;
        let (dir, name) = split_path(&to);
        if let Some(why) = name_problem(v, name) {
            return Err(CardError(format!("{name}: {why}")));
        }
        if inside(v, &from, dir) {
            return Err(CardError(format!("{from}: a folder can't go into itself")));
        }
        let there = self.find(v, &to)?;
        let itself = match (&f, &there) {
            (_, None) => true,
            (Found::Yaffs(a, _), Some(Found::Yaffs(b, _))) => a == b,
            (Found::Fat(a, x), Some(Found::Fat(b, y))) => a == b && x.slot == y.slot,
            _ => false,
        };
        if !itself {
            return Err(CardError(format!("{to}: already there")));
        }
        let at = self.folder(v, dir, None)?;
        match f {
            Found::Yaffs(id, _) => {
                let (e, mut io) = self.yaffs();
                e.rename(&mut io, id, at, name.as_bytes())?;
            }
            Found::Fat(parent, entry) => {
                let (e, mut io) = self.fat()?;
                e.rename(&mut io, parent, &entry, at, name)?;
            }
        }
        Ok(())
    }

    /// Moves the entry at `from` onto what is at `to`: a file replaces a file, a folder's
    /// contents go into a folder one by one (the rest of that folder stays); a file and a
    /// folder never replace each other. With nothing at `to` it is [`Editor::rename`]. Returns
    /// how many files were replaced.
    pub fn rename_over(&mut self, v: Volume, from: &str, to: &str) -> Result<usize, CardError> {
        let (from, to) = (components(from).join("/"), components(to).join("/"));
        let f = self.need(v, &from)?.kind();
        let there = match self.kind(v, &to)? {
            // the same entry, perhaps in another case
            Some(_) if same_entry(v, &from, &to) => None,
            k => k,
        };
        match (f, there) {
            (_, None) => self.rename(v, &from, &to).map(|()| 0),
            (Kind::Dir, Some(Kind::Dir)) => {
                if inside(v, &from, &to) {
                    return Err(CardError(format!("{from}: a folder can't go into itself")));
                }
                let mut n = 0;
                let id = self.folder(v, &from, None)?;
                for name in self.names(v, id)? {
                    n += self.rename_over(v, &join(&from, &name), &join(&to, &name))?;
                }
                self.delete(v, &from)?;
                Ok(n)
            }
            (a, Some(b)) if (a == Kind::Dir) != (b == Kind::Dir) => Err(CardError(format!(
                "{to}: a {} is there",
                if b == Kind::Dir { "folder" } else { "file" }
            ))),
            _ => {
                self.delete(v, &to)?;
                self.rename(v, &from, &to)?;
                Ok(1)
            }
        }
    }

    /// Deletes the entry at `path`, a folder with everything in it.
    pub fn delete(&mut self, v: Volume, path: &str) -> Result<Summary, CardError> {
        let mut sum = Summary {
            replaced: 1,
            ..Summary::default()
        };
        match self.need(v, path)? {
            Found::Yaffs(id, _) => {
                let (e, mut io) = self.yaffs();
                fn count(s: &ScannedVolume, id: u32, sum: &mut Summary) {
                    let o = &s.objects[&id];
                    if o.otype == yaffs::TYPE_DIRECTORY {
                        sum.dirs += 1;
                        for k in s.children(id) {
                            count(s, k.id, sum);
                        }
                    } else {
                        sum.files += 1;
                        sum.bytes += o.size;
                    }
                }
                count(&e.vol, id, &mut sum);
                e.delete(&mut io, id)?;
            }
            Found::Fat(dir, entry) => {
                if entry.is_dir() {
                    sum.dirs += 1;
                } else {
                    sum.files += 1;
                    sum.bytes += u64::from(entry.size);
                }
                let (ed, mut io) = self.fat()?;
                ed.remove(&mut io, dir, &entry)?;
            }
        }
        Ok(sum)
    }

    fn flush(&mut self) {
        if let Some((base, ed)) = &mut self.fat {
            ed.flush(&mut FatOn {
                card: &mut *self.card,
                base: *base,
            });
        }
    }

    /// Writes out what is held back (the FAT, both copies, and its FSInfo).
    pub fn finish(mut self) {
        self.flush();
    }
}

/// Whether `path` is `folder` or in it.
fn inside(v: Volume, folder: &str, path: &str) -> bool {
    let (f, p) = (components(folder), components(path));
    p.len() >= f.len() && f.iter().zip(&p).all(|(a, b)| same_entry(v, a, b))
}

/// Adds `items` into folder `dir` (`a/b`, `''` for the root; missing folders are made) of
/// volume `v` on `card`, stamped `now` (seconds since 1970) where an item has no time of its
/// own, as [`Editor::put`] does. Nothing is promised about `card` after an error: edit a copy.
pub fn add(
    card: &mut dyn CardIo,
    v: Volume,
    dir: &str,
    items: &[Item],
    now: i64,
) -> Result<Summary, CardError> {
    let mut sum = Summary::default();
    let mut e = Editor::new(card, now);
    e.check_room(v, items)?;
    e.folder(v, dir, Some(&mut sum))?;
    for it in items {
        sum.add(e.put(v, dir, it)?);
    }
    e.finish();
    Ok(sum)
}

/// Deletes the entries at `paths` of volume `v` on `card`, folders with everything in them.
/// Nothing is promised about `card` after an error: edit a copy.
pub fn delete(
    card: &mut dyn CardIo,
    v: Volume,
    paths: &[String],
    now: i64,
) -> Result<Summary, CardError> {
    let mut sum = Summary::default();
    let mut e = Editor::new(card, now);
    for p in paths {
        sum.add(e.delete(v, p)?);
    }
    e.finish();
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fat_times_round_trip() {
        // 2026-12-01 10:20:30 UTC
        let t = 1_796_120_430;
        let p = unix_to_fat(t);
        assert_eq!(p >> 25, 2026 - 1980);
        assert_eq!((p >> 21) & 15, 12);
        assert_eq!((p >> 16) & 31, 1);
        assert_eq!(fat_to_unix(p), t);
        assert_eq!(fat_to_unix(unix_to_fat(0)), 315_532_800, "clamped to 1980");
        assert_eq!(fat_to_unix(0), 0);
        assert_eq!(utc_text(t), "2026-12-01 10:20");
        assert_eq!(utc_text(0), "");
        for d in [0i64, 59, 365, 10_957, 20_000, 47_482] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }

    #[test]
    fn listings_put_parents_first() {
        let mut m = BTreeMap::new();
        m.insert("a".to_string(), (Kind::Dir, 0, 0));
        m.insert("a/b".to_string(), (Kind::File, 3, 0));
        m.insert("a-c".to_string(), (Kind::File, 1, 0));
        m.insert("a/z/q".to_string(), (Kind::File, 1, 0));
        m.insert("a/z".to_string(), (Kind::Dir, 0, 0));
        let l = Listing::from_paths(m);
        for (i, n) in l.nodes.iter().enumerate() {
            assert!((n.parent as usize) <= i, "{l:?}");
        }
        assert_eq!(l.path(l.find("a/z/q").unwrap()), "a/z/q");
        assert_eq!(l.nodes.len(), 5);
    }
}

#[cfg(test)]
mod root_entry_tests {
    use super::*;

    /// The yaffs2 root object (path `""`, which the OS writes a header for on a used card) is
    /// the volume itself, not an entry: it showed in the window as a nameless `/` row.
    #[test]
    fn the_volume_root_is_not_listed_as_an_entry() {
        let mut m = BTreeMap::new();
        m.insert(String::new(), (Kind::Dir, 0, 1));
        m.insert("content".to_string(), (Kind::Dir, 0, 1));
        m.insert("content/a.txt".to_string(), (Kind::File, 3, 1));
        let l = Listing::from_paths(m);
        assert_eq!(l.nodes.len(), 2);
        assert!(l.nodes.iter().all(|n| !n.name.is_empty()));
        assert_eq!(l.path(1), "content/a.txt");
    }
}
