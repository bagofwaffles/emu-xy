//! `opxy-mkemmc` on synthetic inputs committed in the repository (`tests/data/tree`) and an LDR
//! generated here; runs without `$OPXY_IMAGES`.

mod common;

use common::*;
use images::card;
use images::emmc::{EmmcImage, Partition};
use images::fat::FatEntry;
use images::ldr::{flags, Block, BlockHeader, Ldr};
use images::yaffs::{self, host_tree, Entry, TreeOptions};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn block(flags: u16, addr: u32, payload: Vec<u8>, arg: u32) -> Block {
    let count = payload.len() as u32;
    Block {
        header: BlockHeader {
            flags,
            addr,
            count,
            arg,
        },
        payload,
        trailer: Vec::new(),
        offset: 0,
    }
}

/// A small OS-shaped LDR: FIRST/IGNORE, code to L1, a FILL, data to DDR, FINAL.
fn synthetic_os() -> Vec<u8> {
    let code: Vec<u8> = (0..4096u32).map(|i| (i * 5 + 1) as u8).collect();
    let data: Vec<u8> = (0..20000u32).map(|i| (i ^ (i >> 7)) as u8).collect();
    let mut fill = block(flags::FILL | 4, 0x0801_0000, Vec::new(), 0);
    fill.header.count = 0x400;
    Ldr {
        blocks: vec![
            block(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, Vec::new(), 0),
            block(4, 0x11a0_0000, code, 0),
            fill,
            block(4, 0x8400_0000, data, 0),
            block(flags::FINAL | 4, 0x11a0_0000, Vec::new(), 0),
        ],
    }
    .to_bytes()
}

fn data_tree() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tree")
}

/// The committed tree plus a file spanning several yaffs2 chunks and FAT clusters.
fn input_tree(dir: &Path) -> PathBuf {
    let t = dir.join("tree");
    copy_dir(&data_tree(), &t);
    let big: Vec<u8> = (0..100_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(t.join("sub/big sample.wav"), big).unwrap();
    t
}

fn mkemmc(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opxy-mkemmc"))
        .args(args)
        .output()
        .unwrap()
}

fn as_fat(t: BTreeMap<String, Entry>) -> BTreeMap<String, FatEntry> {
    t.into_iter()
        .map(|(k, v)| {
            let v = match v {
                Entry::Dir => FatEntry::Dir,
                Entry::File(d) => FatEntry::File(d),
                other => panic!("{other:?} in a FAT tree"),
            };
            (k, v)
        })
        .collect()
}

#[test]
fn mkemmc_on_synthetic_inputs() {
    let dir = scratch("mkemmc_on_synthetic_inputs");
    let os = dir.join("os.ldr");
    std::fs::write(&os, synthetic_os()).unwrap();
    let tree = input_tree(&dir);
    let out = dir.join("syn.emmc");
    let s = |p: &Path| p.to_str().unwrap().to_string();
    let run = mkemmc(&[
        "--os",
        &s(&os),
        "--content",
        &s(&tree),
        "--fat-dir",
        &s(&tree),
        "-o",
        &s(&out),
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let img = EmmcImage::open(&out).unwrap();
    let (p, _, data) = img.load_os().unwrap();
    assert_eq!(p, Partition::Boot1);
    assert_eq!(data, synthetic_os());

    let opt = TreeOptions::default();
    let mut want = host_tree(&tree, "content", opt).unwrap();
    want.insert("content".into(), Entry::Dir);
    assert!(!want.keys().any(|k| k.ends_with(".hidden")));
    assert_eq!(img.scan_yaffs().tree(), want);

    let (_, r) = img.fat_volume().unwrap().unwrap();
    assert_eq!(r.label().unwrap().as_deref(), Some("XY"));
    assert_eq!(
        r.tree().unwrap(),
        as_fat(host_tree(&tree, "", opt).unwrap())
    );
}

#[test]
fn mkemmc_options() {
    let dir = scratch("mkemmc_options");
    let os = dir.join("os.ldr");
    std::fs::write(&os, synthetic_os()).unwrap();
    let tree = input_tree(&dir);
    let s = |p: &Path| p.to_str().unwrap().to_string();
    // Hidden names included on request, content at the root.
    let out = dir.join("hidden.emmc");
    let run = mkemmc(&[
        "--os",
        &s(&os),
        "--content",
        &s(&tree),
        "--content-at",
        "",
        "--include-hidden",
        "--active",
        "b",
        "--os-b",
        &s(&os),
        "-o",
        &s(&out),
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let img = EmmcImage::open(&out).unwrap();
    assert_eq!(img.load_os().unwrap().0, Partition::Boot2);
    let t = img.scan_yaffs().tree();
    assert!(t.contains_key(".hidden"));
    assert!(t.contains_key("sub/deeper/data.json"));
    assert_eq!(
        img.scan_yaffs().objects[&yaffs::OBJ_FIRST_USER].name,
        b".hidden"
    );

    // Refusals: not an LDR; an OS larger than the boot partition.
    let junk = dir.join("junk.ldr");
    std::fs::write(&junk, vec![0u8; 20000]).unwrap();
    assert!(!mkemmc(&["--os", &s(&junk), "-o", &s(&dir.join("x.emmc"))])
        .status
        .success());
    let small = mkemmc(&[
        "--os",
        &s(&os),
        "--boot-size-mult",
        "0",
        "-o",
        &s(&dir.join("y.emmc")),
    ]);
    assert!(!small.status.success());
    assert!(String::from_utf8_lossy(&small.stderr).contains("boot partition"));
}

/// A card `opxy-mkemmc` builds from the synthetic tree on both volumes.
fn built_card(dir: &Path) -> (EmmcImage, PathBuf) {
    let os = dir.join("os.ldr");
    std::fs::write(&os, synthetic_os()).unwrap();
    let tree = input_tree(dir);
    let out = dir.join("card.emmc");
    let s = |p: &Path| p.to_str().unwrap().to_string();
    let run = mkemmc(&[
        "--os",
        &s(&os),
        "--content",
        &s(&tree),
        "--fat-dir",
        &s(&tree),
        "-o",
        &s(&out),
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    (EmmcImage::open(&out).unwrap(), tree)
}

fn listing_tree(l: &card::Listing) -> BTreeMap<String, (card::Kind, u64)> {
    (0..l.nodes.len())
        .map(|i| (l.path(i), (l.nodes[i].kind, l.nodes[i].size)))
        .collect()
}

fn host_listing(t: &BTreeMap<String, Entry>) -> BTreeMap<String, (card::Kind, u64)> {
    t.iter()
        .map(|(k, v)| {
            let v = match v {
                Entry::Dir => (card::Kind::Dir, 0),
                Entry::File(d) => (card::Kind::File, d.len() as u64),
                _ => (card::Kind::Link, 0),
            };
            (k.clone(), v)
        })
        .collect()
}

fn file(name: &str, data: Vec<u8>) -> card::Item {
    card::Item {
        name: name.into(),
        mtime: 1_796_120_430,
        body: card::Body::File(data),
    }
}

fn folder(name: &str, kids: Vec<card::Item>) -> card::Item {
    card::Item {
        name: name.into(),
        mtime: 1_796_120_430,
        body: card::Body::Dir(kids),
    }
}

fn pattern(n: usize, k: u32) -> Vec<u8> {
    (0..n as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761).wrapping_add(k) >> 11) as u8)
        .collect()
}

#[test]
fn the_storage_browser_lists_both_volumes() {
    let dir = scratch("the_storage_browser_lists_both_volumes");
    let (img, tree) = built_card(&dir);
    let opt = TreeOptions::default();
    let mut want = host_tree(&tree, "content", opt).unwrap();
    want.insert("content".into(), Entry::Dir);
    let y = card::list(&img, card::Volume::Yaffs).unwrap();
    assert_eq!(listing_tree(&y), host_listing(&want));
    // every yaffs object carries the builder's time
    assert!(y.nodes.iter().all(|n| n.mtime == 0x5f00_0000));
    assert!(y.used > 0 && y.free > y.used);
    let f = card::list(&img, card::Volume::Fat).unwrap();
    assert_eq!(
        listing_tree(&f),
        host_listing(&host_tree(&tree, "", opt).unwrap())
    );
    assert_eq!(f.label.as_deref(), Some("XY"));
    // the FAT epoch the builder stamps
    assert!(f.nodes.iter().all(|n| n.mtime == 315_532_800), "{f:?}");
    // a card whose FAT volume is still erased lists the yaffs volume and says why not the other
    let mut blank = img.clone();
    blank.write(
        Partition::User,
        images::emmc::fat_to_user(0),
        &[0u8; images::emmc::SECTOR],
    );
    assert!(card::list(&blank, card::Volume::Fat)
        .unwrap_err()
        .0
        .contains("not formatted"));
}

#[test]
fn files_added_read_back_through_the_volume_readers() {
    let dir = scratch("files_added_read_back_through_the_volume_readers");
    let (mut img, _) = built_card(&dir);
    let before_y = img.scan_yaffs().tree();
    let before_f = img.fat_volume().unwrap().unwrap().1.tree().unwrap();
    let big = pattern(yaffs::DATA_BYTES * 3 + 77, 1);
    let wav = pattern(70_000, 2);
    let items = vec![
        file("added sample.wav", wav.clone()),
        folder(
            "kit",
            vec![
                file("kick.wav", big.clone()),
                folder("deep", vec![file("x.txt", b"hello".to_vec())]),
                file("empty", Vec::new()),
            ],
        ),
    ];
    let y = card::Volume::Yaffs;
    let fv = card::Volume::Fat;
    let sy = card::add(&mut img, y, "content/new/place", &items, 0x6000_0000).unwrap();
    assert_eq!((sy.files, sy.dirs, sy.replaced), (4, 4, 0));
    let sf = card::add(&mut img, fv, "", &items, 1_796_120_430).unwrap();
    assert_eq!((sf.files, sf.dirs, sf.replaced), (4, 2, 0));
    // a second add into an existing FAT folder, and a replacement on both volumes
    let again = vec![file("added sample.wav", b"short now".to_vec())];
    assert_eq!(
        card::add(&mut img, fv, "sub", &again, 0).unwrap().replaced,
        0
    );
    assert_eq!(card::add(&mut img, fv, "", &again, 0).unwrap().replaced, 1);
    let r = card::add(&mut img, y, "content/new/place", &again, 0).unwrap();
    assert_eq!(r.replaced, 1);

    // yaffs2: the existing reader sees the old tree plus exactly what was added
    let mut want = before_y.clone();
    let short = Entry::File(b"short now".to_vec());
    for (p, e) in [
        ("content/new", Entry::Dir),
        ("content/new/place", Entry::Dir),
        ("content/new/place/added sample.wav", short),
        ("content/new/place/kit", Entry::Dir),
        ("content/new/place/kit/kick.wav", Entry::File(big.clone())),
        ("content/new/place/kit/deep", Entry::Dir),
        (
            "content/new/place/kit/deep/x.txt",
            Entry::File(b"hello".to_vec()),
        ),
        ("content/new/place/kit/empty", Entry::File(Vec::new())),
    ] {
        want.insert(p.to_string(), e);
    }
    assert_eq!(img.scan_yaffs().tree(), want);
    // FAT: likewise
    let mut want = before_f.clone();
    for (p, e) in [
        ("added sample.wav", FatEntry::File(b"short now".to_vec())),
        (
            "sub/added sample.wav",
            FatEntry::File(b"short now".to_vec()),
        ),
        ("kit", FatEntry::Dir),
        ("kit/kick.wav", FatEntry::File(big.clone())),
        ("kit/deep", FatEntry::Dir),
        ("kit/deep/x.txt", FatEntry::File(b"hello".to_vec())),
        ("kit/empty", FatEntry::File(Vec::new())),
    ] {
        want.insert(p.to_string(), e);
    }
    assert_eq!(img.fat_volume().unwrap().unwrap().1.tree().unwrap(), want);
    let l = card::list(&img, fv).unwrap();
    let i = l.find("kit/kick.wav").unwrap();
    assert_eq!(l.nodes[i].mtime, 1_796_120_430);

    // the card survives its container: written and read back, the same trees
    let p = dir.join("edited.emmc");
    img.write_to(&p).unwrap();
    let back = EmmcImage::open(&p).unwrap();
    assert_eq!(back.scan_yaffs().tree(), img.scan_yaffs().tree());

    // refusals: a file over a folder
    let clash = vec![file("kit", b"x".to_vec())];
    assert!(card::add(&mut img.clone(), fv, "", &clash, 0).is_err());
    assert!(card::add(&mut img.clone(), y, "content/new/place", &clash, 0).is_err());
}

#[test]
fn a_fat_folder_grows_when_its_entries_fill_a_cluster() {
    let dir = scratch("a_fat_folder_grows_when_its_entries_fill_a_cluster");
    let (mut img, _) = built_card(&dir);
    // 32 KiB clusters hold 1024 entries; each of these names takes an LFN entry and its short
    // entry, so 600 of them need two clusters
    let items: Vec<card::Item> = (0..600)
        .map(|i| file(&format!("s{i:03}.wav"), vec![i as u8; 10]))
        .collect();
    card::add(&mut img, card::Volume::Fat, "many", &items, 0).unwrap();
    let t = img.fat_volume().unwrap().unwrap().1.tree().unwrap();
    for i in 0..600 {
        assert_eq!(
            t[&format!("many/s{i:03}.wav")],
            FatEntry::File(vec![i as u8; 10])
        );
    }
    img.write_to(&dir.join("edited.emmc")).unwrap();
}

#[test]
fn saved_files_are_the_cards_bytes() {
    let dir = scratch("saved_files_are_the_cards_bytes");
    let (img, tree) = built_card(&dir);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for v in card::Volume::ALL {
        let base = if v == card::Volume::Yaffs {
            "content/"
        } else {
            ""
        };
        let paths = [format!("{base}sub"), format!("{base}README.TXT")];
        let items = card::read_items(&img, v, &paths).unwrap();
        let to = out.join(v.name());
        std::fs::create_dir_all(&to).unwrap();
        for it in &items {
            it.write_to(&to).unwrap();
        }
        let opt = TreeOptions::default();
        let got = host_tree(&to, "", opt).unwrap();
        let mut want = host_tree(&tree.join("sub"), "sub", opt).unwrap();
        want.insert("sub".into(), Entry::Dir);
        want.insert(
            "README.TXT".into(),
            Entry::File(std::fs::read(tree.join("README.TXT")).unwrap()),
        );
        assert_eq!(got, want, "{}", v.name());
        // a second save does not overwrite: it takes the next free name
        let again = items[1].write_to(&to).unwrap();
        assert_eq!(again.file_name().unwrap(), "README 2.TXT");
    }
    assert!(card::read_items(&img, card::Volume::Fat, &["nope".into()]).is_err());
}

#[test]
fn deletions_take_entries_and_space_back() {
    let dir = scratch("deletions_take_entries_and_space_back");
    let (mut img, _) = built_card(&dir);
    let (y, fv) = (card::Volume::Yaffs, card::Volume::Fat);
    let f0 = card::list(&img, fv).unwrap();
    let before_y = img.scan_yaffs().tree();
    let items = vec![folder("kit", vec![file("a.wav", pattern(100_000, 3))])];
    card::add(&mut img, fv, "", &items, 0).unwrap();
    card::add(&mut img, y, "content", &items, 0).unwrap();
    let gone = ["kit".to_string(), "sub/big sample.wav".to_string()];
    let s = card::delete(&mut img, fv, &gone, 0).unwrap();
    assert_eq!((s.files, s.dirs), (1, 1), "the entries named");
    let gone = ["content/kit".to_string(), "content/sub".to_string()];
    let s = card::delete(&mut img, y, &gone, 0).unwrap();
    assert!(s.dirs >= 2);
    let f1 = card::list(&img, fv).unwrap();
    assert!(f1.find("kit").is_none() && f1.find("sub/big sample.wav").is_none());
    assert!(f1.find("sub").is_some());
    // the clusters of the deleted file are free again (and the added folder's)
    let big = f0.nodes[f0.find("sub/big sample.wav").unwrap()].size;
    assert_eq!(f1.free, f0.free + big.div_ceil(32768) * 32768);
    let mut want = before_y;
    want.retain(|k, _| k != "content/sub" && !k.starts_with("content/sub/"));
    assert_eq!(img.scan_yaffs().tree(), want);
    // kept for a check by hand: `opxy-mkemmc extract` then `fsck_msdos -n`
    img.write_to(&dir.join("edited.emmc")).unwrap();
}

#[test]
fn an_append_erases_a_checkpoint_and_uses_new_sequence_numbers() {
    let dir = scratch("an_append_erases_a_checkpoint_and_uses_new_sequence_numbers");
    let (mut img, _) = built_card(&dir);
    let s0 = img.scan_yaffs();
    // a checkpoint block (tags with the checkpoint sequence number) past the volume's blocks
    let cp = 100usize;
    let mut chunk = vec![0x5au8; yaffs::CHUNK_BYTES];
    let t = yaffs::Tags::data(yaffs::SEQ_CHECKPOINT, 0x20, 1, 0xff0);
    chunk[yaffs::DATA_BYTES..].copy_from_slice(&t.encode());
    let sec = (cp * yaffs::BLOCK_BYTES / images::emmc::SECTOR) as u64;
    img.write(Partition::User, sec, &chunk);
    assert_eq!(img.scan_yaffs().block_seq[cp], yaffs::SEQ_CHECKPOINT);
    let one = [file("n", b"1".to_vec())];
    card::add(&mut img, card::Volume::Yaffs, "", &one, 0).unwrap();
    let s1 = img.scan_yaffs();
    assert_eq!(s1.block_seq[cp], 0, "the checkpoint is erased");
    let erased = img.read_sectors(Partition::User, sec, 8);
    assert!(erased.iter().all(|&b| b == 0));
    assert_eq!(s1.max_seq, s0.max_seq + 1, "one new block, the next number");
    assert!(s1.max_obj > s0.max_obj);
    assert_eq!(s1.tree()["n"], Entry::File(b"1".to_vec()));
}

/// The FAT volume's structure, checked end to end: both FAT copies equal, every directory's `.`
/// and `..` naming it and its parent, every file's chain as long as its size, every cluster in
/// use in exactly one chain (none lost, none shared), no name twice in a folder, and the
/// FSInfo's free count right.
fn check_fat(img: &EmmcImage) {
    use images::fat::{same_name, DirEntry, FatEditor, SectorIo, DIRENT};
    struct Io<'a>(&'a EmmcImage, u64);
    impl SectorIo for Io<'_> {
        fn read(&self, s: u64, buf: &mut [u8]) {
            for (i, b) in buf.chunks_mut(images::emmc::SECTOR).enumerate() {
                self.0.read_fat_sector(self.1 + s + i as u64, b);
            }
        }
        fn write(&mut self, _: u64, _: &[u8]) {
            unreachable!()
        }
    }
    let io = Io(img, img.fat_volume().unwrap().unwrap().0);
    let ed = FatEditor::open(&io).unwrap();
    let l = &ed.layout;
    let n = l.fat_sectors as usize * images::emmc::SECTOR;
    let (mut a, mut b) = (vec![0u8; n], vec![0u8; n]);
    io.read(u64::from(l.fat_start()), &mut a);
    io.read(u64::from(l.fat_start() + l.fat_sectors), &mut b);
    assert!(a == b, "the two FATs differ");
    let mut used = std::collections::BTreeSet::new();
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u16_at = |b: &[u8], o: usize| u32::from(b[o]) | u32::from(b[o + 1]) << 8;
    let mut todo = vec![(ed.root(), ed.root(), String::new())];
    while let Some((dir, up, path)) = todo.pop() {
        if dir != ed.root() {
            let mut c = vec![0u8; 512];
            io.read(u64::from(l.cluster_sector(dir)), &mut c);
            let first = |k: usize| u16_at(&c, k * DIRENT + 20) << 16 | u16_at(&c, k * DIRENT + 26);
            assert_eq!(&c[..2], b". ", "{path}");
            assert_eq!(&c[DIRENT..DIRENT + 3], b".. ", "{path}");
            assert_eq!(first(0), dir, "{path}: .");
            let want = if up == ed.root() { 0 } else { up };
            assert_eq!(first(1), want, "{path}: ..");
        }
        let mut chain = |c: u32, what: &str| {
            let v = ed.chain(c).unwrap();
            for &k in &v {
                assert!(used.insert(k), "{what}: cluster {k} is in two chains");
            }
            v.len()
        };
        chain(dir, &path);
        let entries = ed.entries(&io, dir).unwrap();
        for (i, e) in entries.iter().enumerate() {
            let p = format!("{path}/{}", e.name);
            let twice = |x: &DirEntry| same_name(&x.name, &e.name) || x.sfn == e.sfn;
            assert!(!entries[..i].iter().any(twice), "{p}: twice");
            if e.is_dir() {
                todo.push((e.first, dir, p));
            } else {
                let k = if e.first == 0 { 0 } else { chain(e.first, &p) };
                assert_eq!(k, (e.size as usize).div_ceil(l.cluster_bytes()), "{p}");
            }
        }
    }
    let in_use = (2..l.cluster_count() + 2).filter(|&c| ed.get(c) != 0);
    assert!(in_use.eq(used.iter().copied()), "clusters lost");
    let mut fi = vec![0u8; 512];
    io.read(u64::from(l.fsinfo_sector), &mut fi);
    assert_eq!(u32_at(&fi, 488), ed.free_clusters(), "FSInfo's free count");
}

/// Every entry of a volume: path, kind, size, time; and each file's bytes.
type Snapshot = BTreeMap<String, (card::Kind, i64, Option<Vec<u8>>)>;

fn snapshot(img: &EmmcImage, v: card::Volume) -> Snapshot {
    let l = card::list(img, v).unwrap();
    (0..l.nodes.len())
        .map(|i| {
            let (p, n) = (l.path(i), &l.nodes[i]);
            let data = (n.kind == card::Kind::File).then(|| {
                match &card::read_items(img, v, std::slice::from_ref(&p)).unwrap()[0].body {
                    card::Body::File(d) => d.clone(),
                    b => panic!("{p}: {b:?}"),
                }
            });
            (p, (n.kind, n.mtime, data))
        })
        .collect()
}

/// `s` with everything at or under `from` at `to` instead.
fn moved(s: &Snapshot, from: &str, to: &str) -> Snapshot {
    s.iter()
        .map(|(p, e)| {
            let q = match p.strip_prefix(from) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{to}{rest}"),
                _ => p.clone(),
            };
            (q, e.clone())
        })
        .collect()
}

/// Renames and moves on both volumes, each checked by listing and reading the card again: the
/// same entries, bytes and dates under the new paths, no space taken on FAT, and the volume's
/// structure sound.
#[test]
fn renames_and_moves_keep_bytes_and_dates_on_both_volumes() {
    let dir = scratch("renames_and_moves_keep_bytes_and_dates_on_both_volumes");
    let (mut img, _) = built_card(&dir);
    for v in card::Volume::ALL {
        let items = vec![folder(
            "kit",
            vec![
                file("Kick Long.wav", pattern(70_000, 1)),
                file("empty", Vec::new()),
                folder("deep", vec![file("x.txt", b"hello".to_vec())]),
            ],
        )];
        card::add(&mut img, v, "", &items, 1_796_000_000).unwrap();
        let long = format!("{}.wav", "n".repeat(251));
        let steps = [
            // a new name, a long one, one in other letters, and back to a short one
            ("kit/Kick Long.wav", "kit/snare.wav".to_string()),
            ("kit/snare.wav", format!("kit/{long}")),
            (&format!("kit/{long}"), "kit/Größe – ☃.wav".into()),
            ("kit/Größe – ☃.wav", "kit/SNARE.WAV".into()),
            // the case alone
            ("kit/SNARE.WAV", "kit/Snare.wav".into()),
            // a move, a move with a new name, a folder renamed, moved down and to the top
            ("kit/Snare.wav", "Snare.wav".into()),
            ("Snare.wav", "kit/deep/s.wav".into()),
            ("kit", "Kit 2".into()),
            ("Kit 2/deep", "deep".into()),
            ("Kit 2", "deep/inner".into()),
            ("deep", "Deep".into()),
        ]
        .map(|(a, b): (&str, String)| (a.to_string(), b));
        for (from, to) in steps {
            let before = snapshot(&img, v);
            let free = card::list(&img, v).unwrap().free;
            let mut e = card::Editor::new(&mut img, 0);
            e.rename(v, &from, &to).unwrap();
            e.finish();
            assert_eq!(
                snapshot(&img, v),
                moved(&before, &from, &to),
                "{from} -> {to}"
            );
            if v == card::Volume::Fat {
                assert_eq!(card::list(&img, v).unwrap().free, free);
                check_fat(&img);
            }
        }
        let after = snapshot(&img, v);
        assert_eq!(after["Deep/s.wav"].2.as_ref().unwrap(), &pattern(70_000, 1));
        assert_eq!(after["Deep/s.wav"].1, 1_796_120_430, "its own date");

        // refused, and the card as it was
        let whole = img.clone();
        for (from, to) in [
            ("Deep", "Deep/inner/Deep"),
            ("Deep", "Deep/Deep"),
            ("Deep/s.wav", "Deep/x.txt"),
            ("Deep/s.wav", "nowhere/s.wav"),
            ("Deep/s.wav", "Deep/x.txt/s.wav"),
            ("Deep/s.wav", ""),
            ("nothing", "something"),
        ] {
            let mut e = card::Editor::new(&mut img, 0);
            assert!(e.rename(v, from, to).is_err(), "{from} -> {to}");
            e.finish();
        }
        assert_eq!(snapshot(&img, v), snapshot(&whole, v));
    }
    // kept for a check by hand: `opxy-mkemmc extract` then `fsck_msdos -n`
    img.write_to(&dir.join("edited.emmc")).unwrap();
}

#[test]
fn a_move_onto_a_folder_merges_and_onto_a_file_replaces() {
    let dir = scratch("a_move_onto_a_folder_merges_and_onto_a_file_replaces");
    let (mut img, _) = built_card(&dir);
    for v in card::Volume::ALL {
        let kit = |a: &[u8], extra: &str| {
            folder(
                "kit",
                vec![file("a.wav", a.to_vec()), file(extra, b"x".to_vec())],
            )
        };
        card::add(&mut img, v, "one", &[kit(b"new", "only one")], 0).unwrap();
        card::add(&mut img, v, "two", &[kit(b"old", "only two")], 0).unwrap();
        let mut e = card::Editor::new(&mut img, 0);
        assert!(e.rename(v, "one/kit", "two/kit").is_err(), "taken");
        assert_eq!(e.rename_over(v, "one/kit", "two/kit").unwrap(), 1);
        assert!(e.rename_over(v, "two/kit", "two/kit/a.wav").is_err());
        assert!(e.rename_over(v, "two/kit/a.wav", "one").is_err());
        assert_eq!(e.rename_over(v, "two", "two").unwrap(), 0);
        e.finish();
        let s = snapshot(&img, v);
        assert!(!s.contains_key("one/kit"));
        assert_eq!(s["two/kit/a.wav"].2.as_deref(), Some(&b"new"[..]));
        assert!(s.contains_key("two/kit/only one") && s.contains_key("two/kit/only two"));
        if v == card::Volume::Fat {
            check_fat(&img);
        }
    }
}

/// A run of changes on one editor, each seeing the ones before it, across both volumes; and a
/// duplicate is the original's bytes and date under another name.
#[test]
fn one_editor_makes_folders_copies_moves_and_deletes() {
    let dir = scratch("one_editor_makes_folders_copies_moves_and_deletes");
    let (mut img, _) = built_card(&dir);
    let (y, f) = (card::Volume::Yaffs, card::Volume::Fat);
    let used = |img: &EmmcImage| card::list(img, y).unwrap().used;
    let used0 = used(&img);
    let mut e = card::Editor::new(&mut img, 1_796_000_000);
    for (v, top) in [(f, ""), (y, "content/")] {
        let p = |s: &str| format!("{top}{s}");
        e.mkdir(v, &p("New")).unwrap();
        assert!(e.mkdir(v, &p("New")).is_err(), "taken");
        assert!(e.mkdir(v, &p("no/such")).is_err());
        let mut it = e.read(v, &p("sub")).unwrap();
        it.name = "sub 2".into();
        e.put(v, &p("New"), &it).unwrap();
        e.rename(v, &p("New/sub 2/deeper"), &p("New/up")).unwrap();
        e.delete(v, &p("sub")).unwrap();
        assert_eq!(e.kind(v, &p("sub")).unwrap(), None);
    }
    // from one volume to the other
    let it = e.read(y, "content/New/up").unwrap();
    e.put(f, "from the unit", &it).unwrap();
    for i in 0..300 {
        e.mkdir(y, &format!("d{i}")).unwrap();
        e.rename(y, &format!("d{i}"), &format!("e{i}")).unwrap();
    }
    e.finish();
    let blocks = (used(&img) - used0) / yaffs::BLOCK_BYTES as u64;
    assert!(blocks <= 6, "{blocks} blocks for 600 headers and a copy");
    check_fat(&img);
    let s = snapshot(&img, f);
    let wav = &s["New/sub 2/big sample.wav"];
    assert_eq!(wav.1, 315_532_800, "the original's date");
    assert_eq!(wav.2.as_ref().unwrap().len(), 100_000);
    assert!(s.contains_key("from the unit/up/data.json"));
    assert!(!s.keys().any(|p| p == "sub" || p.starts_with("sub/")));
    let s = snapshot(&img, y);
    assert!(s.contains_key("content/New/up/data.json") && s.contains_key("e299"));
    assert!(!s.contains_key("content/sub") && !s.contains_key("d0"));
}

#[test]
fn names_follow_each_volumes_rules() {
    use card::{name_problem, same_entry, Volume::*};
    for v in card::Volume::ALL {
        for ok in ["a", "kick.wav", ".hidden", "Größe ☃", "a b", " a"] {
            assert_eq!(name_problem(v, ok), None, "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a\nb", &"n".repeat(256)] {
            assert!(name_problem(v, bad).is_some(), "{bad}");
        }
    }
    for only_fat in [
        "a?", "a:b", "a*", "\"a\"", "<", ">", "|", "a\\b", "a.", "a ",
    ] {
        assert!(name_problem(Fat, only_fat).is_some(), "{only_fat}");
        assert_eq!(name_problem(Yaffs, only_fat), None, "{only_fat}");
    }
    // FAT counts UTF-16 units, yaffs2 bytes
    let umlauts = "ü".repeat(200);
    assert_eq!(name_problem(Fat, &umlauts), None);
    assert!(name_problem(Yaffs, &umlauts).unwrap().contains("145"));
    assert!(same_entry(Fat, "Kick.WAV", "kick.wav"));
    assert!(!same_entry(Yaffs, "Kick.WAV", "kick.wav"));

    // host names FAT cannot hold are changed, and two that become one stay two
    let dir = scratch("names_follow_each_volumes_rules");
    let (mut img, _) = built_card(&dir);
    let items = [
        file("what?.wav", b"1".to_vec()),
        file("what*.wav", b"2".to_vec()),
    ];
    let s = card::add(&mut img, Fat, "", &items, 0).unwrap();
    assert_eq!((s.renamed, s.replaced), (2, 0));
    let t = snapshot(&img, Fat);
    assert_eq!(t["what_.wav"].2.as_deref(), Some(&b"1"[..]));
    assert_eq!(t["what_ 2.wav"].2.as_deref(), Some(&b"2"[..]));
}

/// FatFs keeps an all lower-case 8.3 name without LFN entries, as a bit per part in the short
/// entry; it is read as it was written.
#[test]
fn a_lower_case_short_name_reads_as_written() {
    use images::fat::{dirent, name83, parse_dir, ATTR_DIR};
    let mut d = Vec::new();
    for (n, bits) in [
        ("KICK.WAV", 0x18),
        ("KICK2.WAV", 0x10),
        ("SAMPLES", 0x08),
        ("PLAIN.TXT", 0),
    ] {
        let mut e = dirent(&name83(n), ATTR_DIR, 5, 0, 0);
        e[12] = bits;
        d.extend_from_slice(&e);
    }
    let names: Vec<String> = parse_dir(&d).into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["kick.wav", "KICK2.wav", "samples", "PLAIN.TXT"]);
}
