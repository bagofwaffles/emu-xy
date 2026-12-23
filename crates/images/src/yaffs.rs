//! yaffs2 volumes in TE's eMMC format: the OS's `/yaffs2` volume on the eMMC user area.
//!
//! Sources:
//! - the geometry and driver: the bootloader's fixed eMMC geometry and the OS's `yaffs_te_drv.c`: `yaffs_te_install` (OS `8d4fe440`) sets
//!   inband tags, 4096-byte chunks, 128 chunks per block, 5 reserved blocks, and
//!   `yaffs_te_mount` (OS `8d4fe514`) installs `/yaffs2` on blocks 0..`0x11ff`; the chunk read
//!   (OS `8d4fe2da`) reads sector `chunk * 8 + 7` for the tags, so a chunk is 8 sectors with the
//!   16-byte tags in its last 16 bytes;
//! - TE's deviations that touch the format, observed on the firmware: sequence number 0 is an
//!   empty chunk, because the eMMC erases to 0, and erased blocks are checked for zero words;
//! - the on-media layouts: `struct yaffs_obj_hdr` and `yaffs_packed_tags2_tags_only` as
//!   the firmware's yaffs2 code lays them out;
//! - the image conventions: the maintainers' `make_yaffs_image.py` (physical block b holds internal
//!   block b + 1, because `start_block` 0 gives a block offset of 1; sequence numbers from
//!   `0x1001`; extra header info in the tags), which is the byte-exact oracle for [`ChunkWriter`]
//!   and [`ObjHeader::encode`] in the tests;
//! - how the firmware fills a header it writes: `yaffs_update_oh` in
//!   the firmware's `yaffs_guts.c` (the buffer memset to `0xff`, then the fields per type),
//!   which [`ObjHeader::as_written`] follows for the content builder.
//!
//! The OS opens content by relative paths (`content/presets/...`), which `posix_make_abs_path`
//! turns into `/yaffs2/content/...` (observed), so
//! the factory content directory belongs under a `content` directory in the volume's root.

use crate::le::{put_u32, u32_at};
use crate::sparse::Sparse;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub const SECTOR_BYTES: usize = 512;
// observed: the OS's chunk read (8d4fe2da) reads sector chunk * 8 + 7 for the tags.
pub const SECTORS_PER_CHUNK: usize = 8;
pub const CHUNK_BYTES: usize = SECTOR_BYTES * SECTORS_PER_CHUNK;
// observed: yaffs_te_install (OS 8d4fe440): 0x1000-byte chunks, 0x80 chunks per block, inband tags.
pub const CHUNKS_PER_BLOCK: usize = 128;
pub const BLOCK_BYTES: usize = CHUNK_BYTES * CHUNKS_PER_BLOCK;
/// Data bytes per chunk with inband tags.
pub const DATA_BYTES: usize = CHUNK_BYTES - TAGS_BYTES;
pub const TAGS_BYTES: usize = 16;
/// Blocks of the OS's volume (`yaffs_te_mount`: blocks 0..`0x11ff`).
// observed: yaffs_te_mount (OS 8d4fe514) calls yaffs_te_install("/yaffs2", 0, 0x11ff).
pub const VOLUME_BLOCKS: usize = 0x1200;
/// `n_reserved_blocks` in `yaffs_te_install`.
// observed: yaffs_te_install sets n_reserved_blocks = 5 (param word 7).
pub const RESERVED_BLOCKS: usize = 5;
pub const SEQ_LOWEST: u32 = 0x1000;
pub const SEQ_HIGHEST: u32 = 0xefff_ff00;
/// The first block's sequence number (`make_yaffs_image.py`; yaffs starts at the lowest and
/// increments before allocating a block).
pub const SEQ_FIRST: u32 = SEQ_LOWEST + 1;
/// The sequence number of a checkpoint block's chunks (`YAFFS_SEQUENCE_CHECKPOINT_DATA`).
pub const SEQ_CHECKPOINT: u32 = 0x21;

pub const OBJ_ROOT: u32 = 1;
pub const OBJ_LOSTNFOUND: u32 = 2;
pub const OBJ_UNLINKED: u32 = 3;
pub const OBJ_DELETED: u32 = 4;
/// First object id the builder hands out (as `make_yaffs_image.py`).
pub const OBJ_FIRST_USER: u32 = 0x101;
/// Object ids are 18 bits (`YAFFS_MAX_OBJECT_ID`).
pub const OBJ_MAX: u32 = 0x3ffff;

pub const TYPE_FILE: u32 = 1;
pub const TYPE_SYMLINK: u32 = 2;
pub const TYPE_DIRECTORY: u32 = 3;
pub const TYPE_HARDLINK: u32 = 4;
pub const TYPE_SPECIAL: u32 = 5;

/// Tag `chunk_id` bits of a header chunk (`yaffs_packedtags2.c`).
pub const EXTRA_HEADER_INFO: u32 = 0x8000_0000;
pub const EXTRA_SHRINK: u32 = 0x4000_0000;
pub const EXTRA_SHADOWS: u32 = 0x2000_0000;
pub const EXTRA_PARENT_MASK: u32 = 0x0fff_ffff;
pub const EXTRA_TYPE_SHIFT: u32 = 28;

pub const NAME_MAX: usize = 255;
pub const ALIAS_MAX: usize = 159;

/// Default modes, as `make_yaffs_image.py` writes them.
pub const MODE_FILE: u32 = 0o100666;
pub const MODE_DIR: u32 = 0o40777;
pub const MODE_SYMLINK: u32 = 0o120777;

/// `yaffs_obj_hdr` field offsets.
pub(crate) mod oh {
    pub const TYPE: usize = 0x00;
    pub const PARENT: usize = 0x04;
    pub const NAME: usize = 0x0a;
    pub const NAME_LEN: usize = 256;
    pub const MODE: usize = 0x10c;
    pub const UID: usize = 0x110;
    pub const GID: usize = 0x114;
    pub const ATIME: usize = 0x118;
    pub const MTIME: usize = 0x11c;
    pub const CTIME: usize = 0x120;
    pub const FILE_SIZE_LOW: usize = 0x124;
    pub const EQUIV_ID: usize = 0x128;
    pub const ALIAS: usize = 0x12c;
    pub const ALIAS_LEN: usize = 160;
    pub const RDEV: usize = 0x1cc;
    pub const INBAND_SHADOWED: usize = 0x1e8;
    pub const INBAND_IS_SHRINK: usize = 0x1ec;
    pub const FILE_SIZE_HIGH: usize = 0x1f0;
    pub const SHADOWS_OBJ: usize = 0x1f8;
    pub const IS_SHRINK: usize = 0x1fc;
}

/// Errors from building a volume.
#[derive(Debug)]
pub enum YaffsError {
    Full { blocks: usize },
    Name(String),
    TooManyObjects,
    Io(std::io::Error),
}

impl fmt::Display for YaffsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            YaffsError::Full { blocks } => write!(
                f,
                "volume full: {blocks} blocks (keeping {RESERVED_BLOCKS} reserved)"
            ),
            YaffsError::Name(n) => write!(f, "unusable name: {n}"),
            YaffsError::TooManyObjects => write!(f, "more than {OBJ_MAX} objects"),
            YaffsError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for YaffsError {}

impl From<std::io::Error> for YaffsError {
    fn from(e: std::io::Error) -> Self {
        YaffsError::Io(e)
    }
}

/// `yaffs_packed_tags2_tags_only`, the last 16 bytes of a chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tags {
    pub seq: u32,
    pub obj_id: u32,
    pub chunk_id: u32,
    pub n_bytes: u32,
}

impl Tags {
    /// Tags of data chunk `chunk` (1-based) of a file.
    pub fn data(seq: u32, obj_id: u32, chunk: u32, n_bytes: u32) -> Tags {
        Tags {
            seq,
            obj_id,
            chunk_id: chunk,
            n_bytes,
        }
    }

    /// Tags of a header chunk with the extra header info packed in, as
    /// `yaffs_pack_tags2_tags_only` packs it: the type in the object id's top nibble, the parent
    /// and the shrink/shadows flags in the chunk id, the file size or the equivalent id in
    /// `n_bytes`.
    pub fn header(seq: u32, obj_id: u32, otype: u32, parent: u32, n_bytes: u32) -> Tags {
        Tags {
            seq,
            obj_id: obj_id | otype << EXTRA_TYPE_SHIFT,
            chunk_id: EXTRA_HEADER_INFO | parent,
            n_bytes,
        }
    }

    pub fn with_flags(mut self, flags: u32) -> Tags {
        self.chunk_id |= flags;
        self
    }

    pub fn encode(&self) -> [u8; TAGS_BYTES] {
        let mut t = [0u8; TAGS_BYTES];
        put_u32(&mut t, 0, self.seq);
        put_u32(&mut t, 4, self.obj_id);
        put_u32(&mut t, 8, self.chunk_id);
        put_u32(&mut t, 12, self.n_bytes);
        t
    }

    pub fn decode(b: &[u8]) -> Tags {
        Tags {
            seq: u32_at(b, 0),
            obj_id: u32_at(b, 4),
            chunk_id: u32_at(b, 8),
            n_bytes: u32_at(b, 12),
        }
    }

    pub fn is_header(&self) -> bool {
        self.chunk_id & EXTRA_HEADER_INFO != 0
    }

    /// The object id without the type nibble (header chunks carry the type there).
    pub fn object(&self) -> u32 {
        if self.is_header() {
            self.obj_id & 0x0fff_ffff
        } else {
            self.obj_id
        }
    }
}

/// An object header. Fields that are `None` keep the `0xff` the writer's buffer starts with, as
/// `yaffs_update_oh` leaves fields a type does not use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjHeader {
    pub otype: u32,
    pub parent: u32,
    pub name: Vec<u8>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub atime: u32,
    pub mtime: u32,
    pub ctime: u32,
    pub file_size_low: Option<u32>,
    pub equiv_id: Option<i32>,
    pub alias: Option<Vec<u8>>,
    pub rdev: Option<u32>,
    pub inband_shadowed_obj_id: Option<u32>,
    pub inband_is_shrink: Option<u32>,
    pub file_size_high: Option<u32>,
    pub shadows_obj: Option<i32>,
    pub is_shrink: Option<u32>,
}

/// Attributes the builder gives every object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attrs {
    pub uid: u32,
    pub gid: u32,
    pub atime: u32,
    pub mtime: u32,
    pub ctime: u32,
}

impl Attrs {
    /// All three times equal to `t`, uid and gid 0.
    pub fn at(t: u32) -> Attrs {
        Attrs {
            uid: 0,
            gid: 0,
            atime: t,
            mtime: t,
            ctime: t,
        }
    }
}

/// What an object is, for [`ObjHeader::as_written`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Variant {
    File { size: u64 },
    Directory,
    Symlink { alias: Vec<u8> },
    Hardlink { equiv: u32 },
}

/// Which convention fills the fields a header's type does not use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeaderStyle {
    /// As the firmware's `yaffs_update_oh` writes a new object ([`ObjHeader::as_written`]); what
    /// `opxy-mkemmc` uses.
    #[default]
    AsWritten,
    /// As `make_yaffs_image.py`'s `obj_hdr` writes one ([`ObjHeader::make_yaffs_image`]); used to
    /// compare the builder with that oracle byte for byte.
    MakeYaffsImage,
}

impl ObjHeader {
    /// A header in the given style.
    pub fn new(style: HeaderStyle, parent: u32, name: &[u8], v: &Variant, a: Attrs) -> ObjHeader {
        match style {
            HeaderStyle::AsWritten => ObjHeader::as_written(parent, name, v, a),
            HeaderStyle::MakeYaffsImage => ObjHeader::make_yaffs_image(parent, name, v, a),
        }
    }

    /// A header as `make_yaffs_image.py`'s `obj_hdr` fills one: the same as
    /// [`ObjHeader::as_written`] except that it sets the file size (low and high) for every type
    /// (0 unless a file) and the equivalent id for every type (-1 unless a hard link), and leaves
    /// `rdev` at `0xff`. Readers ignore those fields for the types concerned.
    pub fn make_yaffs_image(parent: u32, name: &[u8], v: &Variant, a: Attrs) -> ObjHeader {
        let mut h = ObjHeader::as_written(parent, name, v, a);
        let size = match v {
            Variant::File { size } => *size,
            _ => 0,
        };
        h.file_size_low = Some(size as u32);
        h.file_size_high = Some((size >> 32) as u32);
        h.equiv_id = Some(match v {
            Variant::Hardlink { equiv } => *equiv as i32,
            _ => -1,
        });
        h.rdev = None;
        h
    }

    /// A header filled the way the firmware's `yaffs_update_oh` fills one for a new object: type,
    /// mode, `shadows_obj = inband_shadowed_obj_id = 0`, uid/gid/times/rdev, parent, the name
    /// zero-filled, `is_shrink = 0`, then per type the file size (low and high), the equivalent
    /// id, or the alias (`strncpy` to 159 bytes, NUL at 159). Everything else stays `0xff`.
    // observed: the firmware's yaffs_update_oh (yaffs_guts.c) memsets the buffer to 0xff and sets these fields.
    pub fn as_written(parent: u32, name: &[u8], variant: &Variant, a: Attrs) -> ObjHeader {
        let (otype, mode) = match variant {
            Variant::File { .. } => (TYPE_FILE, MODE_FILE),
            Variant::Directory => (TYPE_DIRECTORY, MODE_DIR),
            Variant::Symlink { .. } => (TYPE_SYMLINK, MODE_SYMLINK),
            Variant::Hardlink { .. } => (TYPE_HARDLINK, MODE_FILE),
        };
        let mut h = ObjHeader {
            otype,
            parent,
            name: name.to_vec(),
            mode,
            uid: a.uid,
            gid: a.gid,
            atime: a.atime,
            mtime: a.mtime,
            ctime: a.ctime,
            file_size_low: None,
            equiv_id: None,
            alias: None,
            rdev: Some(0),
            inband_shadowed_obj_id: Some(0),
            inband_is_shrink: None,
            file_size_high: None,
            shadows_obj: Some(0),
            is_shrink: Some(0),
        };
        match variant {
            Variant::File { size } => {
                h.file_size_low = Some(*size as u32);
                h.file_size_high = Some((*size >> 32) as u32);
            }
            Variant::Hardlink { equiv } => h.equiv_id = Some(*equiv as i32),
            Variant::Symlink { alias } => h.alias = Some(alias.clone()),
            Variant::Directory => {}
        }
        h
    }

    /// The header chunk's data area: the `0x200`-byte header in a `0xff`-filled `0xff0`-byte
    /// buffer.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![0xffu8; DATA_BYTES];
        put_u32(&mut b, oh::TYPE, self.otype);
        put_u32(&mut b, oh::PARENT, self.parent);
        let n = &mut b[oh::NAME..oh::NAME + oh::NAME_LEN];
        n.fill(0);
        let len = self.name.len().min(NAME_MAX);
        n[..len].copy_from_slice(&self.name[..len]);
        put_u32(&mut b, oh::MODE, self.mode);
        put_u32(&mut b, oh::UID, self.uid);
        put_u32(&mut b, oh::GID, self.gid);
        put_u32(&mut b, oh::ATIME, self.atime);
        put_u32(&mut b, oh::MTIME, self.mtime);
        put_u32(&mut b, oh::CTIME, self.ctime);
        let opt = |b: &mut Vec<u8>, o: usize, v: Option<u32>| {
            if let Some(v) = v {
                put_u32(b, o, v)
            }
        };
        opt(&mut b, oh::FILE_SIZE_LOW, self.file_size_low);
        opt(&mut b, oh::EQUIV_ID, self.equiv_id.map(|v| v as u32));
        if let Some(a) = &self.alias {
            let f = &mut b[oh::ALIAS..oh::ALIAS + oh::ALIAS_LEN];
            f.fill(0);
            let len = a.len().min(ALIAS_MAX);
            f[..len].copy_from_slice(&a[..len]);
        }
        opt(&mut b, oh::RDEV, self.rdev);
        opt(&mut b, oh::INBAND_SHADOWED, self.inband_shadowed_obj_id);
        opt(&mut b, oh::INBAND_IS_SHRINK, self.inband_is_shrink);
        opt(&mut b, oh::FILE_SIZE_HIGH, self.file_size_high);
        opt(&mut b, oh::SHADOWS_OBJ, self.shadows_obj.map(|v| v as u32));
        opt(&mut b, oh::IS_SHRINK, self.is_shrink);
        b
    }
}

/// Places chunks one after another in blocks, as yaffs allocates them: each block gets one
/// sequence number; a full block moves on to the next with the next sequence number.
#[derive(Clone, Debug)]
pub struct ChunkWriter {
    img: Sparse,
    blocks: usize,
    block: usize,
    page: usize,
    seq: u32,
}

impl ChunkWriter {
    /// A writer over `blocks` physical blocks, starting at block 0 with sequence `SEQ_FIRST`.
    pub fn new(blocks: usize) -> ChunkWriter {
        ChunkWriter {
            img: Sparse::new(),
            blocks,
            block: 0,
            page: 0,
            seq: SEQ_FIRST,
        }
    }

    /// The sequence number of the block being filled.
    pub fn seq(&self) -> u32 {
        self.seq
    }

    /// Moves to a fresh block with sequence number `seq` (unless the current one is empty).
    pub fn start_block(&mut self, seq: u32) {
        if self.page != 0 {
            self.block += 1;
            self.page = 0;
        }
        self.seq = seq;
    }

    /// Writes one chunk: `data` (at most `DATA_BYTES`, zero-padded) and its tags, whose `seq`
    /// field is replaced by the block's. Returns the physical chunk number.
    pub fn put(&mut self, data: &[u8], tags: Tags) -> Result<usize, YaffsError> {
        assert!(data.len() <= DATA_BYTES);
        if self.page == CHUNKS_PER_BLOCK {
            let next = self.seq + 1;
            self.start_block(next);
        }
        if self.block + RESERVED_BLOCKS >= self.blocks {
            return Err(YaffsError::Full {
                blocks: self.blocks,
            });
        }
        let chunk = self.block * CHUNKS_PER_BLOCK + self.page;
        let off = (chunk * CHUNK_BYTES) as u64;
        self.img.write(off, data);
        let t = Tags {
            seq: self.seq,
            ..tags
        };
        self.img.write(off + DATA_BYTES as u64, &t.encode());
        self.page += 1;
        Ok(chunk)
    }

    /// Blocks holding at least one chunk.
    pub fn blocks_used(&self) -> usize {
        self.block + usize::from(self.page != 0)
    }

    pub fn finish(self) -> Sparse {
        self.img
    }
}

/// Statistics of a built volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuildStats {
    pub files: usize,
    pub dirs: usize,
    pub symlinks: usize,
    pub bytes: u64,
    pub chunks: usize,
    pub blocks: usize,
}

/// Options for adding a host directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeOptions {
    /// Include entries whose names start with `.` (excluded by default: host tooling such as a
    /// `.claude/` directory is not content).
    pub include_hidden: bool,
}

/// Builds a fresh volume object by object: a directory's header before its children, a file's
/// data chunks before its header (the order `yaffs_wr_file` then the header update produce), ids
/// from `OBJ_FIRST_USER` in creation order.
#[derive(Clone, Debug)]
pub struct VolumeBuilder {
    w: ChunkWriter,
    next_id: u32,
    attrs: Attrs,
    style: HeaderStyle,
    stats: BuildStats,
}

fn check_name(name: &[u8]) -> Result<(), YaffsError> {
    let s = String::from_utf8_lossy(name);
    if name.is_empty() || name.len() > NAME_MAX || name.contains(&b'/') || name.contains(&0) {
        return Err(YaffsError::Name(s.into_owned()));
    }
    Ok(())
}

impl VolumeBuilder {
    pub fn new(blocks: usize, attrs: Attrs) -> VolumeBuilder {
        VolumeBuilder::with_style(blocks, attrs, HeaderStyle::AsWritten)
    }

    pub fn with_style(blocks: usize, attrs: Attrs, style: HeaderStyle) -> VolumeBuilder {
        VolumeBuilder {
            w: ChunkWriter::new(blocks),
            next_id: OBJ_FIRST_USER,
            attrs,
            style,
            stats: BuildStats::default(),
        }
    }

    fn new_id(&mut self) -> Result<u32, YaffsError> {
        let id = self.next_id;
        if id > OBJ_MAX {
            return Err(YaffsError::TooManyObjects);
        }
        self.next_id += 1;
        Ok(id)
    }

    fn header(&mut self, id: u32, parent: u32, name: &[u8], v: &Variant) -> Result<(), YaffsError> {
        check_name(name)?;
        let h = ObjHeader::new(self.style, parent, name, v, self.attrs);
        let n_bytes = match v {
            Variant::File { size } => *size as u32,
            Variant::Hardlink { equiv } => *equiv,
            _ => 0,
        };
        let seq = self.w.seq();
        self.w
            .put(&h.encode(), Tags::header(seq, id, h.otype, parent, n_bytes))?;
        self.stats.chunks += 1;
        Ok(())
    }

    pub fn mkdir(&mut self, parent: u32, name: &[u8]) -> Result<u32, YaffsError> {
        let id = self.new_id()?;
        self.header(id, parent, name, &Variant::Directory)?;
        self.stats.dirs += 1;
        Ok(id)
    }

    pub fn file(&mut self, parent: u32, name: &[u8], data: &[u8]) -> Result<u32, YaffsError> {
        check_name(name)?;
        let id = self.new_id()?;
        for (k, part) in data.chunks(DATA_BYTES).enumerate() {
            let seq = self.w.seq();
            self.w
                .put(part, Tags::data(seq, id, k as u32 + 1, part.len() as u32))?;
            self.stats.chunks += 1;
        }
        self.header(
            id,
            parent,
            name,
            &Variant::File {
                size: data.len() as u64,
            },
        )?;
        self.stats.files += 1;
        self.stats.bytes += data.len() as u64;
        Ok(id)
    }

    /// A hard link to object `equiv`.
    pub fn hardlink(&mut self, parent: u32, name: &[u8], equiv: u32) -> Result<u32, YaffsError> {
        let id = self.new_id()?;
        self.header(id, parent, name, &Variant::Hardlink { equiv })?;
        Ok(id)
    }

    pub fn symlink(&mut self, parent: u32, name: &[u8], alias: &[u8]) -> Result<u32, YaffsError> {
        let id = self.new_id()?;
        self.header(
            id,
            parent,
            name,
            &Variant::Symlink {
                alias: alias.to_vec(),
            },
        )?;
        self.stats.symlinks += 1;
        Ok(id)
    }

    /// Adds the contents of host directory `dir` under object `parent`, in sorted name order
    /// (UTF-8 bytes), recursively. Names must be UTF-8 and at most 255 bytes.
    pub fn add_tree(
        &mut self,
        parent: u32,
        dir: &Path,
        opt: TreeOptions,
    ) -> Result<(), YaffsError> {
        for (name, path, ft) in sorted_entries(dir, opt)? {
            let n = name.as_bytes();
            if ft.is_dir() {
                let id = self.mkdir(parent, n)?;
                self.add_tree(id, &path, opt)?;
            } else if ft.is_symlink() {
                let target = std::fs::read_link(&path)?;
                let t = target
                    .to_str()
                    .ok_or_else(|| YaffsError::Name(target.display().to_string()))?
                    .replace('\\', "/");
                self.symlink(parent, n, t.as_bytes())?;
            } else {
                let data = std::fs::read(&path)?;
                self.file(parent, n, &data)?;
            }
        }
        Ok(())
    }

    pub fn stats(&self) -> BuildStats {
        BuildStats {
            blocks: self.w.blocks_used(),
            ..self.stats
        }
    }

    pub fn finish(self) -> Sparse {
        self.w.finish()
    }
}

/// A directory's entries, filtered and sorted by UTF-8 name.
pub(crate) fn sorted_entries(
    dir: &Path,
    opt: TreeOptions,
) -> Result<Vec<(String, std::path::PathBuf, std::fs::FileType)>, YaffsError> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|n| YaffsError::Name(n.to_string_lossy().into_owned()))?;
        if !opt.include_hidden && name.starts_with('.') {
            continue;
        }
        v.push((name, e.path(), e.file_type()?));
    }
    v.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(v)
}

/// What a scan finds for one object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedObject {
    pub id: u32,
    pub otype: u32,
    pub parent: u32,
    pub name: Vec<u8>,
    pub size: u64,
    pub equiv: i32,
    pub alias: Vec<u8>,
    pub header_chunk: usize,
    /// The header's modification time (seconds since 1970, as the OS's clock gave it).
    pub mtime: u32,
    /// The file's bytes ([`ScannedVolume::scan`]); empty from [`ScannedVolume::scan_meta`].
    pub data: Vec<u8>,
}

/// An entry of the reconstructed tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Dir,
    File(Vec<u8>),
    Symlink(Vec<u8>),
    /// A hard link to the object with this id.
    Hardlink(u32),
}

/// A read-back of a volume, for checking what a builder wrote. It follows a yaffs2 backward scan
/// in the one way that matters for a builder's output: the newest copy (highest sequence number,
/// then highest chunk) of a header or a data chunk wins; blocks whose first chunk has sequence 0
/// are empty (TE's rule), and sequence numbers outside the yaffs range (checkpoint, bad) are
/// skipped. Objects in the unlinked and deleted directories are dropped.
#[derive(Clone, Debug, Default)]
pub struct ScannedVolume {
    pub objects: BTreeMap<u32, ScannedObject>,
    /// Chunks in use (tags with a non-zero sequence number), all copies.
    pub chunks: usize,
    /// Each block's first chunk's sequence number as stored (0: empty; [`SEQ_CHECKPOINT`]: a
    /// checkpoint block; others outside the yaffs range are skipped by the scan).
    pub block_seq: Vec<u32>,
    /// The highest sequence number of a block in use (0: none).
    pub max_seq: u32,
    /// The highest object id any chunk's tags name (0: none).
    pub max_obj: u32,
    /// The newest copy of each data chunk: (object, chunk id) to (physical chunk, bytes).
    pub data_chunks: BTreeMap<(u32, u32), (usize, u32)>,
}

impl ScannedVolume {
    /// Scans `blocks` physical blocks read through `read(byte offset, buf)`, with every file's
    /// bytes.
    pub fn scan(blocks: usize, read: impl Fn(u64, &mut [u8])) -> ScannedVolume {
        ScannedVolume::scan_with(blocks, &read, true)
    }

    /// [`ScannedVolume::scan`] without the files' bytes (sizes, names and times only), for a
    /// listing; [`ScannedVolume::read_data`] reads one file's.
    pub fn scan_meta(blocks: usize, read: impl Fn(u64, &mut [u8])) -> ScannedVolume {
        ScannedVolume::scan_with(blocks, &read, false)
    }

    fn scan_with(blocks: usize, read: &dyn Fn(u64, &mut [u8]), with_data: bool) -> ScannedVolume {
        let mut found: Vec<(u32, usize, Tags)> = Vec::new();
        let mut t = [0u8; TAGS_BYTES];
        let mut block_seq = Vec::with_capacity(blocks);
        for b in 0..blocks {
            let first = (b * BLOCK_BYTES + DATA_BYTES) as u64;
            read(first, &mut t);
            let seq = Tags::decode(&t).seq;
            block_seq.push(seq);
            // observed: TE's yaffs_unpack_tags2_tags_only treats seq_number 0 as an empty chunk.
            if seq == 0 || !(SEQ_LOWEST..=SEQ_HIGHEST).contains(&seq) {
                continue;
            }
            for p in 0..CHUNKS_PER_BLOCK {
                let c = b * CHUNKS_PER_BLOCK + p;
                read((c * CHUNK_BYTES + DATA_BYTES) as u64, &mut t);
                let tags = Tags::decode(&t);
                if tags.seq != 0 {
                    found.push((tags.seq, c, tags));
                }
            }
        }
        let chunks = found.len();
        found.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        let mut objects: BTreeMap<u32, ScannedObject> = BTreeMap::new();
        let mut datas: BTreeMap<(u32, u32), (usize, u32)> = BTreeMap::new();
        let mut buf = vec![0u8; DATA_BYTES];
        for (_, c, tags) in &found {
            if tags.is_header() {
                let id = tags.object();
                if objects.contains_key(&id) {
                    continue;
                }
                read((c * CHUNK_BYTES) as u64, &mut buf);
                let name_end = buf[oh::NAME..oh::NAME + oh::NAME_LEN]
                    .iter()
                    .position(|&x| x == 0)
                    .unwrap_or(oh::NAME_LEN);
                let alias_end = buf[oh::ALIAS..oh::ALIAS + oh::ALIAS_LEN]
                    .iter()
                    .position(|&x| x == 0)
                    .unwrap_or(oh::ALIAS_LEN);
                let otype = u32_at(&buf, oh::TYPE);
                let high = u32_at(&buf, oh::FILE_SIZE_HIGH);
                let size = if otype == TYPE_FILE {
                    u32_at(&buf, oh::FILE_SIZE_LOW) as u64
                        | if high == 0xffff_ffff {
                            0
                        } else {
                            (high as u64) << 32
                        }
                } else {
                    0
                };
                objects.insert(
                    id,
                    ScannedObject {
                        id,
                        otype,
                        parent: u32_at(&buf, oh::PARENT),
                        name: buf[oh::NAME..oh::NAME + name_end].to_vec(),
                        size,
                        equiv: u32_at(&buf, oh::EQUIV_ID) as i32,
                        alias: buf[oh::ALIAS..oh::ALIAS + alias_end].to_vec(),
                        header_chunk: *c,
                        mtime: u32_at(&buf, oh::MTIME),
                        data: Vec::new(),
                    },
                );
            } else {
                datas
                    .entry((tags.obj_id, tags.chunk_id))
                    .or_insert((*c, tags.n_bytes));
            }
        }
        let max_seq = found.first().map_or(0, |f| f.0);
        let max_obj = found.iter().map(|f| f.2.object()).max().unwrap_or(0);
        objects.retain(|_, o| o.parent != OBJ_UNLINKED && o.parent != OBJ_DELETED);
        // a file written since its last header (the OS had it open) reaches to the end of its
        // newest data chunks, as the OS's own scan finds it
        let place = |c: usize| (block_seq[c / CHUNKS_PER_BLOCK], c);
        for (&(id, chunk), &(c, n)) in &datas {
            if let Some(o) = objects.get_mut(&id) {
                if o.otype == TYPE_FILE && chunk > 0 && place(c) > place(o.header_chunk) {
                    let end = u64::from(chunk - 1) * DATA_BYTES as u64 + u64::from(n);
                    o.size = o.size.max(end);
                }
            }
        }
        let mut v = ScannedVolume {
            objects,
            chunks,
            block_seq,
            max_seq,
            max_obj,
            data_chunks: datas,
        };
        if with_data {
            let ids: Vec<u32> = v.objects.keys().copied().collect();
            for id in ids {
                let data = v.read_data(id, read);
                if let Some(o) = v.objects.get_mut(&id) {
                    o.data = data;
                }
            }
        }
        v
    }

    /// The bytes of file object `id` (empty for anything else), read through `read`.
    pub fn read_data(&self, id: u32, read: &dyn Fn(u64, &mut [u8])) -> Vec<u8> {
        let Some(o) = self.objects.get(&id).filter(|o| o.otype == TYPE_FILE) else {
            return Vec::new();
        };
        let mut data = vec![0u8; o.size as usize];
        for (k, piece) in data.chunks_mut(DATA_BYTES).enumerate() {
            if let Some(&(c, n)) = self.data_chunks.get(&(o.id, k as u32 + 1)) {
                let n = (n as usize).min(piece.len());
                read((c * CHUNK_BYTES) as u64, &mut piece[..n]);
            }
        }
        data
    }

    /// The objects whose parent is `parent`.
    pub fn children(&self, parent: u32) -> impl Iterator<Item = &ScannedObject> {
        self.objects.values().filter(move |o| o.parent == parent)
    }

    /// Scans a volume held in a [`Sparse`] store at byte offset `base`.
    pub fn scan_sparse(s: &Sparse, base: u64, blocks: usize) -> ScannedVolume {
        ScannedVolume::scan(blocks, |o, b| s.read(base + o, b))
    }

    /// The object's path from the root (`a/b/c`), or `None` if a parent is missing.
    pub fn path(&self, id: u32) -> Option<String> {
        let mut parts = Vec::new();
        let mut cur = id;
        for _ in 0..64 {
            if cur == OBJ_ROOT {
                parts.reverse();
                return Some(parts.join("/"));
            }
            let o = self.objects.get(&cur)?;
            parts.push(String::from_utf8_lossy(&o.name).into_owned());
            cur = o.parent;
        }
        None
    }

    /// Every object by path, with its contents.
    pub fn tree(&self) -> BTreeMap<String, Entry> {
        let mut out = BTreeMap::new();
        for o in self.objects.values() {
            let Some(p) = self.path(o.id) else { continue };
            let e = match o.otype {
                TYPE_DIRECTORY => Entry::Dir,
                TYPE_FILE => Entry::File(o.data.clone()),
                TYPE_SYMLINK => Entry::Symlink(o.alias.clone()),
                TYPE_HARDLINK => Entry::Hardlink(o.equiv as u32),
                _ => continue,
            };
            out.insert(p, e);
        }
        out
    }
}

/// A volume's bytes, read and written in place: byte offsets from the volume's first block.
/// What [`Appender`] edits through (a [`Sparse`] store, or the card's user area).
pub trait VolumeIo {
    fn read(&self, off: u64, buf: &mut [u8]);
    fn write(&mut self, off: u64, data: &[u8]);
}

/// A volume in a [`Sparse`] store at byte offset `.1`.
impl VolumeIo for (&mut Sparse, u64) {
    fn read(&self, off: u64, buf: &mut [u8]) {
        self.0.read(self.1 + off, buf)
    }
    fn write(&mut self, off: u64, data: &[u8]) {
        self.0.write(self.1 + off, data)
    }
}

/// Blocks an [`Appender`] leaves empty beyond the [`RESERVED_BLOCKS`] yaffs keeps for itself
/// (room for its checkpoint and for garbage collection to make progress).
pub const APPEND_SPARE_BLOCKS: usize = 32;

/// Adds objects to a volume that is already there (one the OS has mounted and written), the way
/// yaffs itself writes after a mount: each chunk in an empty block whose sequence number is above
/// every block's in use, the next block with the next number, new objects with ids above every
/// id any chunk names. A deletion is a new header moving the object to the deleted directory
/// (the shrink flag set, as `yaffs_unlink_file_if_needed` leaves it), so the next scan drops it
/// and its data chunks; nothing already written is changed, except that a checkpoint is erased
/// first (see [`Appender::new`]).
///
/// The scan the OS does at mount finds the new blocks as it finds the builder's: by their tags.
#[derive(Clone, Debug)]
pub struct Appender {
    /// Empty blocks, ascending, not yet used.
    free: std::collections::VecDeque<usize>,
    /// The block being filled and its next page.
    block: Option<usize>,
    page: usize,
    seq: u32,
    next_id: u32,
    attrs: Attrs,
    /// Blocks this appender filled (at least one chunk).
    pub blocks_used: usize,
    /// The chunks written since [`Editor`] last took them: the physical chunk and its tags.
    written: Vec<(usize, Tags)>,
}

impl Appender {
    /// An appender for the volume `scan` read from `io` ([`ScannedVolume::scan_meta`] or
    /// [`ScannedVolume::scan`]), stamping objects with `attrs`. A checkpoint (blocks whose chunks
    /// carry [`SEQ_CHECKPOINT`]) is erased here: it describes the volume without what is
    /// appended, and a mount that finds one trusts it instead of scanning.
    pub fn new(scan: &ScannedVolume, io: &mut dyn VolumeIo, attrs: Attrs) -> Appender {
        let zero = vec![0u8; BLOCK_BYTES];
        let mut free = std::collections::VecDeque::new();
        for (b, &seq) in scan.block_seq.iter().enumerate() {
            if seq == SEQ_CHECKPOINT {
                io.write((b * BLOCK_BYTES) as u64, &zero);
                free.push_back(b);
            } else if seq == 0 {
                free.push_back(b);
            }
        }
        Appender {
            free,
            block: None,
            page: 0,
            seq: scan.max_seq.max(SEQ_LOWEST),
            next_id: (scan.max_obj + 1).max(OBJ_FIRST_USER),
            attrs,
            blocks_used: 0,
            written: Vec::new(),
        }
    }

    /// Empty blocks left (not counting the one being filled).
    pub fn free_blocks(&self) -> usize {
        self.free.len()
    }

    /// Bytes of file data that still fit, keeping [`RESERVED_BLOCKS`] and
    /// [`APPEND_SPARE_BLOCKS`] empty.
    pub fn room(&self) -> u64 {
        let keep = RESERVED_BLOCKS + APPEND_SPARE_BLOCKS;
        let pages = self.free.len().saturating_sub(keep) * CHUNKS_PER_BLOCK
            + self.block.map_or(0, |_| CHUNKS_PER_BLOCK - self.page);
        pages as u64 * DATA_BYTES as u64
    }

    /// Writes one chunk (data padded with zeros to the data area, then the tags with the
    /// block's sequence number).
    fn put(&mut self, io: &mut dyn VolumeIo, data: &[u8], tags: Tags) -> Result<(), YaffsError> {
        assert!(data.len() <= DATA_BYTES);
        if self.block.is_none() || self.page == CHUNKS_PER_BLOCK {
            if self.free.len() <= RESERVED_BLOCKS + APPEND_SPARE_BLOCKS {
                return Err(YaffsError::Full {
                    blocks: self.free.len(),
                });
            }
            let b = self.free.pop_front().expect("free block");
            // an empty block's first chunk says so; make sure the rest is erased too
            let mut buf = vec![0u8; BLOCK_BYTES];
            io.read((b * BLOCK_BYTES) as u64, &mut buf);
            if buf.iter().any(|&x| x != 0) {
                buf.fill(0);
                io.write((b * BLOCK_BYTES) as u64, &buf);
            }
            self.block = Some(b);
            self.page = 0;
            self.seq += 1;
            self.blocks_used += 1;
        }
        let b = self.block.expect("block");
        let mut chunk = vec![0u8; CHUNK_BYTES];
        chunk[..data.len()].copy_from_slice(data);
        let t = Tags {
            seq: self.seq,
            ..tags
        };
        chunk[DATA_BYTES..].copy_from_slice(&t.encode());
        let c = b * CHUNKS_PER_BLOCK + self.page;
        io.write((c * CHUNK_BYTES) as u64, &chunk);
        self.written.push((c, t));
        self.page += 1;
        Ok(())
    }

    fn new_id(&mut self) -> Result<u32, YaffsError> {
        let id = self.next_id;
        if id > OBJ_MAX {
            return Err(YaffsError::TooManyObjects);
        }
        self.next_id += 1;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn header(
        &mut self,
        io: &mut dyn VolumeIo,
        id: u32,
        parent: u32,
        name: &[u8],
        v: &Variant,
        attrs: Attrs,
        flags: u32,
    ) -> Result<(), YaffsError> {
        let mut h = ObjHeader::as_written(parent, name, v, attrs);
        if flags & EXTRA_SHRINK != 0 {
            h.is_shrink = Some(1);
        }
        let n_bytes = match v {
            Variant::File { size } => *size as u32,
            Variant::Hardlink { equiv } => *equiv,
            _ => 0,
        };
        let t = Tags::header(0, id, h.otype, parent, n_bytes).with_flags(flags);
        self.put(io, &h.encode(), t)
    }

    /// A new directory `name` in directory object `parent`; its id.
    pub fn mkdir(
        &mut self,
        io: &mut dyn VolumeIo,
        parent: u32,
        name: &[u8],
        mtime: u32,
    ) -> Result<u32, YaffsError> {
        check_name(name)?;
        let id = self.new_id()?;
        let a = Attrs {
            mtime,
            ..self.attrs
        };
        self.header(io, id, parent, name, &Variant::Directory, a, 0)?;
        Ok(id)
    }

    /// A new file `name` in directory object `parent` holding `data`: its data chunks, then its
    /// header; its id.
    pub fn file(
        &mut self,
        io: &mut dyn VolumeIo,
        parent: u32,
        name: &[u8],
        data: &[u8],
        mtime: u32,
    ) -> Result<u32, YaffsError> {
        check_name(name)?;
        let need = data.len().div_ceil(DATA_BYTES) as u64 * DATA_BYTES as u64 + DATA_BYTES as u64;
        if need > self.room() {
            return Err(YaffsError::Full {
                blocks: self.free.len(),
            });
        }
        let id = self.new_id()?;
        for (k, part) in data.chunks(DATA_BYTES).enumerate() {
            self.put(io, part, Tags::data(0, id, k as u32 + 1, part.len() as u32))?;
        }
        let a = Attrs {
            mtime,
            ..self.attrs
        };
        let v = Variant::File {
            size: data.len() as u64,
        };
        self.header(io, id, parent, name, &v, a, 0)?;
        Ok(id)
    }

    /// Deletes object `o` (a directory's children first: the caller's part): a header that
    /// moves it to the deleted directory as `deleted`, with the shrink flag and a size of 0 for
    /// a file.
    pub fn delete(&mut self, io: &mut dyn VolumeIo, o: &ScannedObject) -> Result<(), YaffsError> {
        let v = match o.otype {
            TYPE_FILE => Variant::File { size: 0 },
            TYPE_SYMLINK => Variant::Symlink {
                alias: o.alias.clone(),
            },
            TYPE_HARDLINK => Variant::Hardlink {
                equiv: o.equiv as u32,
            },
            _ => Variant::Directory,
        };
        let a = Attrs {
            mtime: o.mtime,
            ..self.attrs
        };
        self.header(io, o.id, OBJ_DELETED, b"deleted", &v, a, EXTRA_SHRINK)
    }

    /// Renames object `o` to `name` in directory object `parent` (the same one, or another: a
    /// move): one new header for the same object id, newer than the one it has, which is how
    /// yaffs2 records a rename (the maintainers' image builder writes one too, byte-exact in
    /// `tests/oracles.rs`). The header is the object's own with the parent and the name changed,
    /// so its data chunks, mode, owner, times, link target and size stay what they are, and a
    /// directory's children, which name it by id, move with it. One chunk is written: before
    /// it the object has its old name, after it the new one.
    pub fn rename(
        &mut self,
        io: &mut dyn VolumeIo,
        o: &ScannedObject,
        parent: u32,
        name: &[u8],
    ) -> Result<(), YaffsError> {
        check_name(name)?;
        let mut h = vec![0u8; DATA_BYTES];
        io.read((o.header_chunk * CHUNK_BYTES) as u64, &mut h);
        put_u32(&mut h, oh::PARENT, parent);
        let n = &mut h[oh::NAME..oh::NAME + oh::NAME_LEN];
        n.fill(0);
        n[..name.len()].copy_from_slice(name);
        // it shadows nothing and shrinks nothing, whatever its last header did
        put_u32(&mut h, oh::SHADOWS_OBJ, 0);
        put_u32(&mut h, oh::INBAND_SHADOWED, 0);
        put_u32(&mut h, oh::IS_SHRINK, 0);
        put_u32(&mut h, oh::INBAND_IS_SHRINK, u32::MAX);
        let n_bytes = match o.otype {
            TYPE_FILE => {
                put_u32(&mut h, oh::FILE_SIZE_LOW, o.size as u32);
                put_u32(&mut h, oh::FILE_SIZE_HIGH, (o.size >> 32) as u32);
                o.size as u32
            }
            TYPE_HARDLINK => o.equiv as u32,
            _ => 0,
        };
        self.put(io, &h, Tags::header(0, o.id, o.otype, parent, n_bytes))
    }
}

/// A volume being edited: its scan, kept up to date with what an [`Appender`] writes, so a run
/// of changes needs one scan and fills one block after another rather than a block each.
#[derive(Clone, Debug)]
pub struct Editor {
    pub vol: ScannedVolume,
    app: Appender,
}

impl Editor {
    /// Opens the volume of `blocks` blocks in `io` ([`Appender::new`] erases its checkpoint).
    pub fn open(blocks: usize, io: &mut dyn VolumeIo, attrs: Attrs) -> Editor {
        let vol = ScannedVolume::scan_meta(blocks, |o, b| io.read(o, b));
        let app = Appender::new(&vol, io, attrs);
        Editor { vol, app }
    }

    /// Bytes of file data that still fit ([`Appender::room`]).
    pub fn room(&self) -> u64 {
        self.app.room()
    }

    /// The object `name` in directory object `parent`.
    pub fn child(&self, parent: u32, name: &[u8]) -> Option<&ScannedObject> {
        self.vol.children(parent).find(|o| o.name == name)
    }

    /// The scan with the chunks just written; the last of them is `id`'s header.
    fn note(&mut self, id: u32) {
        for (c, t) in std::mem::take(&mut self.app.written) {
            if !t.is_header() {
                self.vol
                    .data_chunks
                    .insert((t.obj_id, t.chunk_id), (c, t.n_bytes));
            } else if let Some(o) = self.vol.objects.get_mut(&id) {
                o.header_chunk = c;
            }
        }
    }

    fn made(&mut self, id: u32, otype: u32, parent: u32, name: &[u8], size: u64, mtime: u32) {
        self.vol.objects.insert(
            id,
            ScannedObject {
                id,
                otype,
                parent,
                name: name.to_vec(),
                size,
                equiv: -1,
                alias: Vec::new(),
                header_chunk: 0,
                mtime,
                data: Vec::new(),
            },
        );
        self.note(id);
    }

    /// [`Appender::mkdir`].
    pub fn mkdir(
        &mut self,
        io: &mut dyn VolumeIo,
        parent: u32,
        name: &[u8],
        mtime: u32,
    ) -> Result<u32, YaffsError> {
        let id = self.app.mkdir(io, parent, name, mtime)?;
        self.made(id, TYPE_DIRECTORY, parent, name, 0, mtime);
        Ok(id)
    }

    /// [`Appender::file`].
    pub fn file(
        &mut self,
        io: &mut dyn VolumeIo,
        parent: u32,
        name: &[u8],
        data: &[u8],
        mtime: u32,
    ) -> Result<u32, YaffsError> {
        let id = self.app.file(io, parent, name, data, mtime)?;
        self.made(id, TYPE_FILE, parent, name, data.len() as u64, mtime);
        Ok(id)
    }

    /// [`Appender::rename`] of object `id`.
    pub fn rename(
        &mut self,
        io: &mut dyn VolumeIo,
        id: u32,
        parent: u32,
        name: &[u8],
    ) -> Result<(), YaffsError> {
        let o = self.vol.objects[&id].clone();
        self.app.rename(io, &o, parent, name)?;
        if let Some(o) = self.vol.objects.get_mut(&id) {
            o.parent = parent;
            o.name = name.to_vec();
        }
        self.note(id);
        Ok(())
    }

    /// [`Appender::delete`] of object `id`, a directory's children first.
    pub fn delete(&mut self, io: &mut dyn VolumeIo, id: u32) -> Result<(), YaffsError> {
        let kids: Vec<u32> = self.vol.children(id).map(|o| o.id).collect();
        for k in kids {
            self.delete(io, k)?;
        }
        if let Some(o) = self.vol.objects.get(&id).cloned() {
            self.app.delete(io, &o)?;
            self.vol.objects.remove(&id);
            self.app.written.clear();
        }
        Ok(())
    }
}

/// The tree of a host directory, as [`VolumeBuilder::add_tree`] would store it, keyed by path
/// relative to `dir` with `prefix` prepended.
pub fn host_tree(
    dir: &Path,
    prefix: &str,
    opt: TreeOptions,
) -> Result<BTreeMap<String, Entry>, YaffsError> {
    let mut out = BTreeMap::new();
    for (name, path, ft) in sorted_entries(dir, opt)? {
        let p = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if ft.is_dir() {
            out.insert(p.clone(), Entry::Dir);
            out.extend(host_tree(&path, &p, opt)?);
        } else if ft.is_symlink() {
            let t = std::fs::read_link(&path)?;
            out.insert(
                p,
                Entry::Symlink(t.to_string_lossy().replace('\\', "/").into_bytes()),
            );
        } else {
            out.insert(p, Entry::File(std::fs::read(&path)?));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_pack_extra_info() {
        let t = Tags::header(0x1001, 0x102, TYPE_FILE, 0x101, 4196).with_flags(EXTRA_SHRINK);
        assert_eq!(t.obj_id, 0x1000_0102);
        assert_eq!(t.chunk_id, 0xc000_0101);
        assert_eq!(t.object(), 0x102);
        assert_eq!(Tags::decode(&t.encode()), t);
    }

    #[test]
    fn header_as_written() {
        let h = ObjHeader::as_written(1, b"dir", &Variant::Directory, Attrs::at(7));
        let b = h.encode();
        assert_eq!(b.len(), DATA_BYTES);
        assert_eq!(u32_at(&b, oh::TYPE), TYPE_DIRECTORY);
        assert_eq!(&b[oh::NAME..oh::NAME + 4], b"dir\0");
        assert!(b[oh::NAME + 3..oh::NAME + oh::NAME_LEN]
            .iter()
            .all(|&x| x == 0));
        assert_eq!(u32_at(&b, oh::FILE_SIZE_LOW), 0xffff_ffff); // unused for a directory
        assert_eq!(u32_at(&b, oh::RDEV), 0);
        assert_eq!(u32_at(&b, oh::INBAND_IS_SHRINK), 0xffff_ffff);
        assert!(b[0x200..].iter().all(|&x| x == 0xff));
        let f = ObjHeader::as_written(
            1,
            b"f",
            &Variant::File {
                size: 0x1_0000_0005,
            },
            Attrs::at(0),
        )
        .encode();
        assert_eq!(u32_at(&f, oh::FILE_SIZE_LOW), 5);
        assert_eq!(u32_at(&f, oh::FILE_SIZE_HIGH), 1);
        let s = ObjHeader::as_written(
            1,
            b"s",
            &Variant::Symlink {
                alias: vec![b'x'; 200],
            },
            Attrs::at(0),
        )
        .encode();
        assert_eq!(s[oh::ALIAS + 158], b'x');
        assert_eq!(s[oh::ALIAS + 159], 0);
    }

    /// The one deliberate difference from the `make_yaffs_image.py` oracle: `opxy-mkemmc` fills
    /// headers as the firmware's `yaffs_update_oh` does (`yaffs_guts.c`,
    /// observed on the firmware): `rdev` written (0), file size only for files; the tool
    /// writes the size for every type and leaves `rdev`. (The tool's equivalent id -1 for
    /// non-links is `0xffffffff`, the bytes the firmware leaves, so it does not show.) Those
    /// are the only bytes that differ, per type.
    #[test]
    fn header_styles_differ_only_in_unused_fields() {
        let a = Attrs::at(0x5f00_0000);
        let fields = |offs: &[usize]| -> Vec<usize> {
            let mut v: Vec<usize> = offs.iter().flat_map(|&o| o..o + 4).collect();
            v.sort();
            v
        };
        let cases = [
            (Variant::File { size: 5 }, fields(&[oh::RDEV])),
            (
                Variant::Directory,
                fields(&[oh::FILE_SIZE_LOW, oh::RDEV, oh::FILE_SIZE_HIGH]),
            ),
            (
                Variant::Symlink {
                    alias: b"x".to_vec(),
                },
                fields(&[oh::FILE_SIZE_LOW, oh::RDEV, oh::FILE_SIZE_HIGH]),
            ),
            (
                Variant::Hardlink { equiv: 0x102 },
                fields(&[oh::FILE_SIZE_LOW, oh::RDEV, oh::FILE_SIZE_HIGH]),
            ),
        ];
        for (v, want) in cases {
            let w = ObjHeader::as_written(1, b"n", &v, a).encode();
            let m = ObjHeader::make_yaffs_image(1, b"n", &v, a).encode();
            let diff: Vec<usize> = (0..w.len()).filter(|&i| w[i] != m[i]).collect();
            assert_eq!(diff, want, "{v:?}");
        }
    }

    #[test]
    fn build_and_scan() {
        let mut v = VolumeBuilder::new(VOLUME_BLOCKS, Attrs::at(0x5f00_0000));
        let d = v.mkdir(OBJ_ROOT, b"content").unwrap();
        let big: Vec<u8> = (0..(DATA_BYTES * 130 + 17))
            .map(|i| (i * 31) as u8)
            .collect();
        v.file(d, b"big", &big).unwrap();
        v.file(d, b"empty", b"").unwrap();
        let e = v.mkdir(d, b"sub").unwrap();
        v.file(e, b"x.txt", b"hello").unwrap();
        v.symlink(OBJ_ROOT, b"ln", b"content/sub/x.txt").unwrap();
        assert!(v.file(d, b"a/b", b"").is_err());
        assert!(v.file(d, &[b'n'; 256], b"").is_err());
        let st = v.stats();
        assert_eq!((st.files, st.dirs, st.symlinks), (3, 2, 1));
        assert_eq!(st.blocks, 2); // 131 data chunks + 6 headers: a second block
        let img = v.finish();
        // Block 1's chunks carry the next sequence number.
        let mut t = [0u8; 16];
        img.read((BLOCK_BYTES + DATA_BYTES) as u64, &mut t);
        assert_eq!(Tags::decode(&t).seq, SEQ_FIRST + 1);
        let s = ScannedVolume::scan_sparse(&img, 0, VOLUME_BLOCKS);
        let tree = s.tree();
        assert_eq!(tree["content"], Entry::Dir);
        assert_eq!(tree["content/big"], Entry::File(big));
        assert_eq!(tree["content/empty"], Entry::File(vec![]));
        assert_eq!(tree["content/sub/x.txt"], Entry::File(b"hello".to_vec()));
        assert_eq!(tree["ln"], Entry::Symlink(b"content/sub/x.txt".to_vec()));
        assert_eq!(tree.len(), 6);
    }

    #[test]
    fn an_appender_writes_after_the_builder_and_keeps_its_spare_blocks() {
        let blocks = RESERVED_BLOCKS + APPEND_SPARE_BLOCKS + 3;
        let mut v = VolumeBuilder::new(blocks, Attrs::at(5));
        let d = v.mkdir(OBJ_ROOT, b"d").unwrap();
        v.file(d, b"old", b"old bytes").unwrap();
        let mut img = v.finish();
        let s = ScannedVolume::scan_sparse(&img, 0, blocks);
        assert_eq!(s.max_seq, SEQ_FIRST);
        let mut io = (&mut img, 0u64);
        let mut a = Appender::new(&s, &mut io, Attrs::at(9));
        // two empty blocks are usable (block 0 is the builder's)
        assert_eq!(a.room(), 2 * (CHUNKS_PER_BLOCK * DATA_BYTES) as u64);
        let n = a.file(&mut io, d, b"new", b"new bytes", 7).unwrap();
        assert!(n > s.max_obj);
        a.delete(&mut io, &s.objects[&(OBJ_FIRST_USER + 1)])
            .unwrap();
        let too_big = vec![1u8; 2 * CHUNKS_PER_BLOCK * DATA_BYTES];
        assert!(matches!(
            a.file(&mut io, d, b"big", &too_big, 7),
            Err(YaffsError::Full { .. })
        ));
        let t = ScannedVolume::scan_sparse(&img, 0, blocks);
        assert_eq!(t.max_seq, SEQ_FIRST + 1, "the appended block's number");
        let tree = t.tree();
        assert_eq!(tree.get("d/new"), Some(&Entry::File(b"new bytes".to_vec())));
        assert!(!tree.contains_key("d/old"), "deleted");
        assert_eq!(t.objects[&n].mtime, 7);
        // the deletion header: in the deleted directory, the shrink flag in its tags
        let mut tags = [0u8; TAGS_BYTES];
        img.read(
            (CHUNKS_PER_BLOCK + 2) as u64 * CHUNK_BYTES as u64 + DATA_BYTES as u64,
            &mut tags,
        );
        let tg = Tags::decode(&tags);
        assert_eq!(tg.chunk_id & EXTRA_PARENT_MASK, OBJ_DELETED);
        assert_ne!(tg.chunk_id & EXTRA_SHRINK, 0);
    }

    /// A rename and a move are one header each: the object keeps its id, bytes, mode, owner and
    /// times, a directory's children go with it, and the editor's own view agrees with a scan.
    #[test]
    fn a_rename_is_a_new_header_for_the_same_object() {
        let blocks = RESERVED_BLOCKS + APPEND_SPARE_BLOCKS + 4;
        let at = Attrs {
            uid: 3,
            gid: 4,
            atime: 10,
            mtime: 20,
            ctime: 30,
        };
        let mut v = VolumeBuilder::new(blocks, at);
        let d = v.mkdir(OBJ_ROOT, b"d").unwrap();
        let big: Vec<u8> = (0..DATA_BYTES * 2 + 5).map(|i| i as u8).collect();
        let f = v.file(d, b"old", &big).unwrap();
        let ln = v.symlink(d, b"ln", b"d/old").unwrap();
        let hard = v.hardlink(OBJ_ROOT, b"hard", f).unwrap();
        let mut img = v.finish();
        let header = |img: &Sparse, id: u32| {
            let s = ScannedVolume::scan_sparse(img, 0, blocks);
            let mut b = vec![0u8; CHUNK_BYTES];
            img.read((s.objects[&id].header_chunk * CHUNK_BYTES) as u64, &mut b);
            b
        };
        let before = header(&img, f);
        let mut io = (&mut img, 0u64);
        let mut e = Editor::open(blocks, &mut io, Attrs::at(99));
        let sub = e.mkdir(&mut io, OBJ_ROOT, b"sub", 1).unwrap();
        e.rename(&mut io, f, d, b"new name").unwrap();
        e.rename(&mut io, ln, OBJ_ROOT, b"ln2").unwrap();
        e.rename(&mut io, hard, sub, b"hard").unwrap();
        e.rename(&mut io, d, sub, b"d2").unwrap();
        assert!(e.rename(&mut io, d, sub, b"a/b").is_err());
        assert_eq!(e.app.blocks_used, 1, "one block for all of them");
        let s = ScannedVolume::scan_sparse(&img, 0, blocks);
        let tree = s.tree();
        assert_eq!(tree.len(), 5, "{:?}", tree.keys());
        assert_eq!(tree["sub/d2/new name"], Entry::File(big));
        assert_eq!(tree["ln2"], Entry::Symlink(b"d/old".to_vec()));
        assert_eq!(tree["sub/hard"], Entry::Hardlink(f));
        // the header is the old one but for the name and the block's sequence number
        let after = header(&img, f);
        let diff: Vec<usize> = (0..CHUNK_BYTES)
            .filter(|&i| before[i] != after[i])
            .collect();
        assert!(
            diff.iter()
                .all(|&i| (oh::NAME..oh::NAME + oh::NAME_LEN).contains(&i)
                    || (DATA_BYTES..DATA_BYTES + 4).contains(&i)),
            "{diff:?}"
        );
        for o in s.objects.values() {
            let k = &e.vol.objects[&o.id];
            assert_eq!(
                (k.parent, &k.name, k.size, k.header_chunk),
                (o.parent, &o.name, o.size, o.header_chunk)
            );
        }
        // deleted from the editor's view and from the next scan
        let mut io = (&mut img, 0u64);
        e.delete(&mut io, sub).unwrap();
        assert!(e.child(OBJ_ROOT, b"sub").is_none());
        let s = ScannedVolume::scan_sparse(&img, 0, blocks);
        assert_eq!(s.tree().into_keys().collect::<Vec<_>>(), ["ln2"]);
    }

    /// Data written after a file's last header (a file the OS had open) counts, and a rename
    /// keeps it.
    #[test]
    fn a_file_reaches_to_its_newest_data() {
        let blocks = RESERVED_BLOCKS + APPEND_SPARE_BLOCKS + 4;
        let mut v = VolumeBuilder::new(blocks, Attrs::at(5));
        let f = v.file(OBJ_ROOT, b"log", b"one").unwrap();
        let mut img = v.finish();
        let mut io = (&mut img, 0u64);
        let mut e = Editor::open(blocks, &mut io, Attrs::at(5));
        e.app
            .put(&mut io, b"one, two", Tags::data(0, f, 1, 8))
            .unwrap();
        let s = ScannedVolume::scan_sparse(&img, 0, blocks);
        assert_eq!(s.tree()["log"], Entry::File(b"one, two".to_vec()));
        let mut io = (&mut img, 0u64);
        let mut e = Editor::open(blocks, &mut io, Attrs::at(5));
        e.rename(&mut io, f, OBJ_ROOT, b"log2").unwrap();
        let s = ScannedVolume::scan_sparse(&img, 0, blocks);
        assert_eq!(s.tree()["log2"], Entry::File(b"one, two".to_vec()));
    }

    #[test]
    fn full_volume_is_refused() {
        let mut w = ChunkWriter::new(RESERVED_BLOCKS + 1);
        for _ in 0..CHUNKS_PER_BLOCK {
            w.put(b"x", Tags::data(0, 0x101, 1, 1)).unwrap();
        }
        assert!(matches!(
            w.put(b"x", Tags::data(0, 0x101, 1, 1)),
            Err(YaffsError::Full { .. })
        ));
    }
}
