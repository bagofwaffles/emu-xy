//! What differs between two states of one card, file by file, and a card that keeps it
//! (`docs/images.md`, "Keeping a run's changes"): the window saves the emulated unit's own
//! writes with it (`frontend::saves`).
//!
//! The OS writes to its card all the time (its log, about once a second), so sectors alone do
//! not say whether anything a person would miss has changed. [`diff`] compares the two volumes'
//! files and folders, leaving out the paths the caller names; [`keep`] builds the card to
//! store: the old one with those differences, so that what was left out (hundreds of MB of
//! log in a long run) is not stored either.

use std::collections::{BTreeMap, BTreeSet};

use crate::card::{self, Body, CardError, CardIo, CardRead, Item, Volume};
use crate::emmc::{self, EmmcImage, Partition, SECTOR, YAFFS_SECTORS};
use crate::fat::FatEditor;
use crate::yaffs;

/// One path that differs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub volume: Volume,
    /// From the volume's root (`a/b`); empty for a volume that is not one this crate reads.
    pub path: String,
    pub what: What,
    /// A hash of what it holds now (0 for a folder or something removed), so that two looks can
    /// tell whether it changed again.
    pub hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Added,
    Removed,
    Changed,
}

/// A file or folder and where its contents are.
#[derive(PartialEq, Eq)]
struct Entry {
    kind: card::Kind,
    size: u64,
    /// A link's target.
    link: Vec<u8>,
    /// The first user-area sector of each piece of a file, in file order (a hole:
    /// `u64::MAX`), and the pieces' length in sectors.
    at: Vec<u64>,
    piece: u64,
}

type Tree = BTreeMap<String, Entry>;

fn yaffs_tree(card: &dyn CardRead) -> Tree {
    let s = card::yaffs_scan(card);
    let mut t = Tree::new();
    for o in s.objects.values() {
        let Some(path) = s.path(o.id).filter(|p| !p.is_empty()) else {
            continue;
        };
        let (kind, link) = match o.otype {
            yaffs::TYPE_DIRECTORY => (card::Kind::Dir, Vec::new()),
            yaffs::TYPE_FILE => (card::Kind::File, Vec::new()),
            yaffs::TYPE_SYMLINK => (card::Kind::Link, o.alias.clone()),
            yaffs::TYPE_HARDLINK => (card::Kind::Link, o.equiv.to_le_bytes().to_vec()),
            _ => continue,
        };
        let pieces = if kind == card::Kind::File {
            o.size.div_ceil(yaffs::DATA_BYTES as u64) as u32
        } else {
            0
        };
        let at = (1..=pieces)
            .map(|k| {
                s.data_chunks.get(&(o.id, k)).map_or(u64::MAX, |&(c, _)| {
                    emmc::YAFFS_FIRST_SECTOR + (c * yaffs::SECTORS_PER_CHUNK) as u64
                })
            })
            .collect();
        t.insert(
            path,
            Entry {
                kind,
                size: if kind == card::Kind::File { o.size } else { 0 },
                link,
                at,
                piece: yaffs::SECTORS_PER_CHUNK as u64,
            },
        );
    }
    t
}

fn fat_tree(card: &dyn CardRead) -> Result<Tree, CardError> {
    let base = card::fat_base(card)?;
    let io = card::FatRead { card, base };
    let ed = FatEditor::open(&io)?;
    let mut t = Tree::new();
    let mut dirs = vec![(ed.root(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = dirs.pop() {
        if depth > 32 {
            return Err(CardError("FAT: directories nested too deep".into()));
        }
        for e in ed.entries(&io, dir)? {
            let path = card::join(&prefix, &e.name);
            if e.is_dir() {
                dirs.push((e.first, path.clone(), depth + 1));
            }
            let at = if e.is_dir() || e.size == 0 {
                Vec::new()
            } else {
                ed.chain(e.first)?
                    .into_iter()
                    .map(|c| emmc::fat_to_user(base + u64::from(ed.layout.cluster_sector(c))))
                    .collect()
            };
            t.insert(
                path,
                Entry {
                    kind: if e.is_dir() {
                        card::Kind::Dir
                    } else {
                        card::Kind::File
                    },
                    size: if e.is_dir() { 0 } else { u64::from(e.size) },
                    link: Vec::new(),
                    at,
                    piece: (ed.layout.cluster_bytes() / SECTOR) as u64,
                },
            );
        }
    }
    Ok(t)
}

fn hash(h: u64, b: &[u8]) -> u64 {
    // FNV-1a over 8-byte words (the last one padded) and the length: it tells two contents
    // apart, nothing more
    b.chunks(8).fold(h ^ b.len() as u64, |h, c| {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        (h ^ u64::from_le_bytes(w)).wrapping_mul(0x100_0000_01b3)
    })
}

const HASH0: u64 = 0xcbf2_9ce4_8422_2325;

/// The bytes of the file at `path`.
fn file(card: &dyn CardRead, v: Volume, path: &str) -> Result<Vec<u8>, CardError> {
    match card::read_items(card, v, &[path.to_string()])?.pop() {
        Some(Item {
            body: Body::File(d),
            ..
        }) => Ok(d),
        _ => Err(CardError(format!("{path}: not a file"))),
    }
}

/// Whether `volume` holds the user sector `l` (the sectors between the volumes go with the FAT).
fn holds(volume: Volume, l: u64) -> bool {
    (l < YAFFS_SECTORS) == (volume == Volume::Yaffs)
}

/// The entries of `volume` that differ between `a` and `b`, two states of one card, in path
/// order. `touched` (sorted) are the user-area sectors that may differ between them: what lies
/// elsewhere is not read. A path for which `skip` says so is left out. Files compare by their
/// contents and folders by being there; a time alone is no difference (the OS rewrites a
/// project it has just read). A volume that neither state has in a form this crate reads
/// compares by its sectors, as one change with an empty path.
pub fn diff(
    a: &dyn CardRead,
    b: &dyn CardRead,
    volume: Volume,
    touched: &[u64],
    skip: &dyn Fn(&str) -> bool,
) -> Result<Vec<Change>, CardError> {
    let mine: Vec<u64> = touched
        .iter()
        .copied()
        .filter(|&l| holds(volume, l))
        .collect();
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let trees = match volume {
        Volume::Yaffs => Ok((yaffs_tree(a), yaffs_tree(b))),
        Volume::Fat => fat_tree(a).and_then(|x| Ok((x, fat_tree(b)?))),
    };
    let Ok((ta, tb)) = trees else {
        let (mut x, mut y) = ([0u8; SECTOR], [0u8; SECTOR]);
        let mut h = HASH0;
        let mut same = true;
        for &l in &mine {
            a.read(l, &mut x);
            b.read(l, &mut y);
            if x != y {
                same = false;
                h = hash(h ^ l, &y);
            }
        }
        let whole = Change {
            volume,
            path: String::new(),
            what: What::Changed,
            hash: h,
        };
        return Ok(if same { Vec::new() } else { vec![whole] });
    };
    let moved = |e: &Entry| {
        e.at.iter().any(|&s| {
            let i = mine.partition_point(|&l| l < s);
            mine.get(i).is_some_and(|&l| l - s < e.piece)
        })
    };
    let mut out = Vec::new();
    let paths: BTreeSet<&String> = ta.keys().chain(tb.keys()).collect();
    for path in paths {
        if skip(path) {
            continue;
        }
        let what = match (ta.get(path), tb.get(path)) {
            (Some(_), None) => What::Removed,
            (None, _) => What::Added,
            (Some(x), Some(y)) if x == y && !moved(y) => continue,
            (Some(x), Some(y)) => {
                let same = x.kind == y.kind
                    && x.size == y.size
                    && x.link == y.link
                    && (x.kind != card::Kind::File
                        || file(a, volume, path)? == file(b, volume, path)?);
                if same {
                    continue;
                }
                What::Changed
            }
        };
        let hash = match tb.get(path) {
            Some(y) if y.kind == card::Kind::File => hash(HASH0, &file(b, volume, path)?),
            Some(y) => hash(HASH0, &y.link),
            None => 0,
        };
        out.push(Change {
            volume,
            path: path.clone(),
            what,
            hash,
        });
    }
    Ok(out)
}

/// The yaffs2 objects at the paths a caller of [`diff`] leaves out, so that it can tell without
/// reading the volume again (a scan reads a place in every chunk: some 0.1 s) that all the OS
/// wrote was theirs.
#[derive(Clone, Debug, Default)]
pub struct Skipped {
    /// The folders `skip` names themselves, and everything in them.
    tops: BTreeSet<u32>,
    ids: BTreeSet<u32>,
}

impl Skipped {
    /// Those of `card` as it stands.
    pub fn new(card: &dyn CardRead, skip: &dyn Fn(&str) -> bool) -> Skipped {
        let s = card::yaffs_scan(card);
        let ids: BTreeSet<u32> = s
            .objects
            .keys()
            .copied()
            .filter(|&id| s.path(id).is_some_and(|p| !p.is_empty() && skip(&p)))
            .collect();
        let tops = ids
            .iter()
            .copied()
            .filter(|id| !ids.contains(&s.objects[id].parent))
            .collect();
        Skipped { tops, ids }
    }

    /// Whether everything `written` (user-area sectors of the yaffs2 volume, in order) belongs
    /// to them on `card`, which has it: chunks of their data, their headers, new files in
    /// their folders. yaffs2 writes each chunk to a fresh place and names its object beside it,
    /// so nothing else on the volume has changed then. An erased or unreadable chunk, or a file
    /// moved out of a folder, answers no: scan again.
    pub fn have(&mut self, card: &dyn CardRead, written: &[u64]) -> bool {
        // the volume starts the card
        const { assert!(emmc::YAFFS_FIRST_SECTOR == 0) };
        let per = yaffs::SECTORS_PER_CHUNK as u64;
        let mut chunks: Vec<u64> = written.iter().map(|l| l / per).collect();
        chunks.dedup();
        let mut data = Vec::new();
        let mut b = vec![0u8; yaffs::CHUNK_BYTES];
        for c in chunks {
            card::read_bytes(card, 0, c * yaffs::CHUNK_BYTES as u64, &mut b);
            let tags = yaffs::Tags::decode(&b[yaffs::DATA_BYTES..]);
            if tags.seq == 0 || !(yaffs::SEQ_LOWEST..=yaffs::SEQ_HIGHEST).contains(&tags.seq) {
                return false;
            }
            let id = tags.object();
            if !tags.is_header() {
                data.push(id);
                continue;
            }
            let parent = crate::le::u32_at(&b, yaffs::oh::PARENT);
            if self.tops.contains(&id) {
                if parent != yaffs::OBJ_ROOT {
                    return false;
                }
            } else if self.ids.contains(&parent) {
                self.ids.insert(id);
            } else {
                return false;
            }
        }
        data.iter().all(|id| self.ids.contains(id))
    }
}

/// Copy the sectors of `touched` that `which` picks from `from` to `to`.
fn copy(to: &mut EmmcImage, from: &dyn CardRead, touched: &[u64], which: impl Fn(u64) -> bool) {
    let mut s = [0u8; SECTOR];
    for &l in touched.iter().filter(|&&l| which(l)) {
        from.read(l, &mut s);
        CardIo::write(to, l, &s);
    }
}

/// `base`'s user area on a card of its own.
fn user_area(base: &EmmcImage) -> EmmcImage {
    let mut out = EmmcImage::new(base.geometry);
    out.set_partition(Partition::User, base.partition(Partition::User).clone());
    out
}

/// The user area of `live` as it stands: `base` with the sectors of `touched` (every one
/// `live` differs in) from it.
pub fn copy_all(base: &EmmcImage, live: &dyn CardRead, touched: &[u64]) -> EmmcImage {
    let mut out = user_area(base);
    copy(&mut out, live, touched, |_| true);
    out
}

/// The user area to store for `live`, a later state of `base` that differs from it in the
/// sectors `touched` (sorted): `base` with what [`diff`] finds between them. The FAT volume is
/// taken sector by sector, as a power cut would leave it; on the yaffs2 volume the changed
/// files and folders are written into `base`'s volume as the storage browser writes them
/// ([`card::add`], [`card::delete`]), so the paths `skip` names (and the blocks they fill) stay
/// as they were in `base`. The result is compared with `live` before it is returned; an error
/// (a changed link, no room to append) leaves the caller [`copy_all`].
pub fn keep(
    base: &EmmcImage,
    live: &dyn CardRead,
    touched: &[u64],
    skip: &dyn Fn(&str) -> bool,
) -> Result<EmmcImage, CardError> {
    let mut out = user_area(base);
    copy(&mut out, live, touched, |l| holds(Volume::Fat, l));
    let changes = diff(base, live, Volume::Yaffs, touched, skip)?;
    if changes.is_empty() {
        return Ok(out);
    }
    if changes.iter().any(|c| c.path.is_empty()) {
        return Err(CardError("the yaffs2 volume cannot be read".into()));
    }
    // what is gone or is replaced by another kind of thing; a folder takes its contents along
    let (old, new) = (yaffs_tree(base), yaffs_tree(live));
    let mut gone: Vec<String> = Vec::new();
    for c in &changes {
        let replaced = match (old.get(&c.path), new.get(&c.path)) {
            (Some(x), Some(y)) => x.kind != y.kind,
            (Some(_), None) => true,
            _ => false,
        };
        let inside = gone.iter().any(|g| {
            c.path
                .strip_prefix(g.as_str())
                .is_some_and(|r| r.starts_with('/'))
        });
        if replaced && !inside {
            gone.push(c.path.clone());
        }
    }
    if !gone.is_empty() {
        card::delete(&mut out, Volume::Yaffs, &gone, 0)?;
    }
    // the rest in one tree: each folder on the way merges into the one there
    let listing = card::list(live, Volume::Yaffs)?;
    let times: BTreeMap<String, i64> = (0..listing.nodes.len())
        .map(|i| (listing.path(i), listing.nodes[i].mtime))
        .collect();
    let mut root: Vec<Item> = Vec::new();
    for c in changes.iter().filter(|c| c.what != What::Removed) {
        let body = match new[&c.path].kind {
            card::Kind::Dir => Body::Dir(Vec::new()),
            card::Kind::File => Body::File(file(live, Volume::Yaffs, &c.path)?),
            card::Kind::Link => return Err(CardError(format!("{}: a link", c.path))),
        };
        put(&mut root, "", &c.path, body, &times);
    }
    if !root.is_empty() {
        card::add(&mut out, Volume::Yaffs, "", &root, 0)?;
    }
    match diff(&out, live, Volume::Yaffs, touched, skip)?.first() {
        None => Ok(out),
        Some(c) => Err(CardError(format!("{}: not stored as it is", c.path))),
    }
}

/// Put `body` at `path` below `prefix` in `items`, making the folders on the way.
fn put(items: &mut Vec<Item>, prefix: &str, path: &str, body: Body, times: &BTreeMap<String, i64>) {
    let (name, rest) = path
        .split_once('/')
        .map_or((path, None), |(n, r)| (n, Some(r)));
    let here = card::join(prefix, name);
    let i = items
        .iter()
        .position(|i| i.name == name)
        .unwrap_or_else(|| {
            items.push(Item {
                name: name.to_string(),
                mtime: times.get(&here).copied().unwrap_or(0),
                body: Body::Dir(Vec::new()),
            });
            items.len() - 1
        });
    match (rest, &mut items[i].body) {
        (Some(rest), Body::Dir(kids)) => put(kids, &here, rest, body, times),
        (_, slot) => *slot = body,
    }
}

/// A card with both volumes formatted and empty and nothing in its boot partitions: no OS
/// boots from it; tests of what works on volumes start from it.
pub fn empty_card() -> EmmcImage {
    let mut img = EmmcImage::new(emmc::Geometry::opxy(1));
    let vb = yaffs::VolumeBuilder::new(yaffs::VOLUME_BLOCKS, yaffs::Attrs::at(0x5f00_0000));
    for (off, page) in vb.finish().nonzero_pages() {
        CardIo::write(
            &mut img,
            emmc::YAFFS_FIRST_SECTOR + off / SECTOR as u64,
            page,
        );
    }
    let time = crate::fat::fat_time(1980, 1, 1, 0, 0, 0);
    let (_, drive) = crate::fat::format_os_samples_volume(
        emmc::FAT_SECTORS,
        emmc::default_fat_vsn(),
        None,
        yaffs::TreeOptions::default(),
        time,
    )
    .expect("a fixed layout without files");
    for (off, page) in drive.nonzero_pages() {
        CardIo::write(&mut img, emmc::fat_to_user(off / SECTOR as u64), page);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A card with the sectors written to it noted, as the device's store notes them.
    struct Live {
        img: EmmcImage,
        touched: RefCell<BTreeSet<u64>>,
    }

    impl Live {
        fn of(img: &EmmcImage) -> Live {
            Live {
                img: img.clone(),
                touched: RefCell::default(),
            }
        }
        fn touched(&self) -> Vec<u64> {
            self.touched.borrow().iter().copied().collect()
        }
        fn put(&mut self, v: Volume, path: &str, data: &[u8]) {
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
            let it = Item {
                name: name.into(),
                mtime: 7,
                body: Body::File(data.to_vec()),
            };
            card::add(self, v, dir, &[it], 7).unwrap();
        }
    }

    impl CardRead for Live {
        fn read(&self, lba: u64, buf: &mut [u8]) {
            CardRead::read(&self.img, lba, buf)
        }
    }
    impl CardIo for Live {
        fn write(&mut self, lba: u64, data: &[u8]) {
            self.touched
                .borrow_mut()
                .extend(lba..lba + data.len().div_ceil(SECTOR) as u64);
            CardIo::write(&mut self.img, lba, data)
        }
    }

    fn logs(p: &str) -> bool {
        p == "logs" || p.starts_with("logs/")
    }

    fn found(a: &EmmcImage, b: &Live) -> Vec<(String, What)> {
        Volume::ALL
            .into_iter()
            .flat_map(|v| diff(a, b, v, &b.touched(), &logs).unwrap())
            .map(|c| (format!("{}:{}", c.volume.name(), c.path), c.what))
            .collect()
    }

    fn base() -> EmmcImage {
        let mut l = Live::of(&empty_card());
        l.put(Volume::Yaffs, "user/op1.json", b"{}");
        l.put(Volume::Yaffs, "content/old.preset", &[9; 9000]);
        l.put(Volume::Yaffs, "content/deep/x", b"x");
        l.put(Volume::Fat, "projects/a.xy", &[1; 40_000]);
        l.img
    }

    #[test]
    fn a_log_or_the_same_bytes_again_is_no_difference() {
        let a = base();
        let mut b = Live::of(&a);
        assert_eq!(found(&a, &b), vec![]);
        b.put(Volume::Yaffs, "logs/log_0.txt", &[b'l'; 50_000]);
        b.put(Volume::Yaffs, "user/op1.json", b"{}");
        b.put(Volume::Fat, "projects/a.xy", &[1; 40_000]);
        assert!(!b.touched().is_empty());
        assert_eq!(found(&a, &b), vec![]);
    }

    #[test]
    fn files_that_changed_came_or_went_are_named() {
        let a = base();
        let mut b = Live::of(&a);
        b.put(Volume::Yaffs, "user/op1.json", b"{\"v\":1}");
        b.put(Volume::Fat, "projects/a.xy", &[2; 40_000]);
        b.put(Volume::Fat, "projects/user/b.xy", b"new");
        card::delete(&mut b, Volume::Yaffs, &["content/deep".into()], 7).unwrap();
        let f = found(&a, &b);
        let want = [
            ("yaffs2:content/deep", What::Removed),
            ("yaffs2:content/deep/x", What::Removed),
            ("yaffs2:user/op1.json", What::Changed),
            ("fat:projects/a.xy", What::Changed),
            ("fat:projects/user", What::Added),
            ("fat:projects/user/b.xy", What::Added),
        ];
        assert_eq!(f, want.map(|(p, w)| (p.to_string(), w)));
        // another change to the same file is told by its hash
        let h = |b: &Live| {
            diff(&a, b, Volume::Yaffs, &b.touched(), &logs)
                .unwrap()
                .iter()
                .fold(0, |x, c| x ^ c.hash)
        };
        let before = h(&b);
        b.put(Volume::Yaffs, "user/op1.json", b"{\"v\":2}");
        assert_ne!(h(&b), before);
    }

    #[test]
    fn the_kept_card_has_the_changes_and_not_the_logs() {
        let a = base();
        let mut b = Live::of(&a);
        b.put(Volume::Yaffs, "logs/log_0.txt", &[b'l'; 3_000_000]);
        b.put(Volume::Yaffs, "user/op1.json", b"{\"v\":1}");
        b.put(Volume::Yaffs, "user/tunings/a.scl", &[5; 5000]);
        b.put(Volume::Yaffs, "logs/log_1.txt", &[b'm'; 3_000_000]);
        card::delete(&mut b, Volume::Yaffs, &["content/deep".into()], 7).unwrap();
        b.put(Volume::Fat, "projects/user/b.xy", b"new");
        let t = b.touched();
        let k = keep(&a, &b, &t, &logs).unwrap();
        for v in Volume::ALL {
            assert_eq!(diff(&k, &b, v, &t, &logs).unwrap(), vec![], "{v:?}");
        }
        let y = card::list(&k, Volume::Yaffs).unwrap();
        assert_eq!(y.find("logs"), None);
        assert_eq!(y.find("content/deep"), None);
        let n = y.find("user/tunings/a.scl").unwrap();
        assert_eq!((y.nodes[n].size, y.nodes[n].mtime), (5000, 7));
        assert_eq!(
            file(&k, Volume::Yaffs, "content/old.preset").unwrap(),
            [9; 9000]
        );
        let bytes = |i: &EmmcImage| i.partition(Partition::User).stored_bytes();
        assert!(bytes(&k) < bytes(&a) + 200_000, "no logs in it");
        // the whole copy is the card itself, logs and all
        let all = copy_all(&a, &b, &t);
        assert_eq!(
            all.partition(Partition::User),
            b.img.partition(Partition::User)
        );
        // nothing but logs: the old card, byte for byte
        let mut c = Live::of(&a);
        c.put(Volume::Yaffs, "logs/log_0.txt", b"l");
        let k = keep(&a, &c, &c.touched(), &logs).unwrap();
        assert_eq!(k.partition(Partition::User), a.partition(Partition::User));
    }

    /// What is written to the log's folder is told by the chunks alone; anything else is not
    /// taken for it.
    #[test]
    fn writes_of_the_log_are_known_without_a_scan() {
        let mut b = Live::of(&base());
        b.put(Volume::Yaffs, "logs/log_0.txt", b"first");
        let mut s = Skipped::new(&b, &logs);
        let write = |b: &mut Live, s: &mut Skipped, path: &str, n: usize| {
            b.touched.borrow_mut().clear();
            b.put(Volume::Yaffs, path, &vec![b'l'; n]);
            s.have(b, &b.touched())
        };
        // `put` replaces a file (deletes the old object: its parent is no folder of theirs)
        assert!(write(&mut b, &mut s, "logs/log_1.txt", 30_000));
        assert!(write(&mut b, &mut s, "logs/more/log_2.txt", 30_000));
        assert!(!write(&mut b, &mut s, "logs/log_1.txt", 10), "a deletion");
        assert!(!write(&mut b, &mut s, "user/new.json", 10));
        assert!(!write(&mut b, &mut s, "user/op1.json", 10));
        assert!(!write(&mut b, &mut s, "logsheet", 10));
        // a block erased
        assert!(!s.have(&b, &[emmc::YAFFS_FIRST_SECTOR + 1_000_000]));
        assert!(s.have(&b, &[]));
    }

    #[test]
    fn a_folder_over_a_file_and_an_unreadable_volume() {
        let a = base();
        let mut b = Live::of(&a);
        card::delete(&mut b, Volume::Yaffs, &["user/op1.json".into()], 7).unwrap();
        b.put(Volume::Yaffs, "user/op1.json/inside", b"i");
        let t = b.touched();
        let k = keep(&a, &b, &t, &logs).unwrap();
        assert_eq!(
            file(&k, Volume::Yaffs, "user/op1.json/inside").unwrap(),
            b"i"
        );
        // a FAT volume neither side can read compares by its sectors
        let mut x = a.clone();
        CardIo::write(&mut x, emmc::fat_to_user(0), &[0; SECTOR]);
        let mut y = Live::of(&x);
        assert_eq!(found(&x, &y), vec![]);
        CardIo::write(&mut y, emmc::fat_to_user(9), &[3; SECTOR]);
        assert_eq!(found(&x, &y), vec![("fat:".to_string(), What::Changed)]);
    }
}
