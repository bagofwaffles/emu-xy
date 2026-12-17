//! Byte-exact comparisons with the maintainers' Python image builders.
//!
//! `make_yaffs_image.py` and `make_fat_image.py` take no input directory: each builds a fixed
//! synthetic tree. These tests drive the Rust writers with the same tree (the same objects,
//! chunk placement, cluster numbers and field values the tools use) and compare every byte.
//! What they cover is the encoders: object headers, tags, chunk and block placement, sequence
//! numbers, boot sectors, FATs, FSInfo, directory and LFN entries. Building from a content
//! directory is checked separately, by reading the volume back (`real_images.rs`).
//! Skipped (printed `SKIPPED`) when `OPXY_IMAGES`, the tools or `python3` are unavailable.

mod common;

use common::*;
use images::fat::{
    self, dirent, lfn_entries, name83, FatEntry, FatLayout, FatReader, FatType, FatWriter,
};
use images::yaffs::{
    Attrs, ChunkWriter, Entry, HeaderStyle, ObjHeader, ScannedVolume, Tags, Variant, VolumeBuilder,
    BLOCK_BYTES, DATA_BYTES, EXTRA_SHRINK, TYPE_DIRECTORY, TYPE_FILE, TYPE_HARDLINK, TYPE_SYMLINK,
    VOLUME_BLOCKS,
};

/// `make_yaffs_image.py`'s `obj_hdr` field choices: every field it sets, the rest `0xff`.
fn oracle_hdr(
    otype: u32,
    parent: u32,
    name: &str,
    size: u64,
    alias: Option<&str>,
    equiv: i32,
) -> Vec<u8> {
    let mode = match otype {
        TYPE_DIRECTORY => 0o40777,
        TYPE_SYMLINK => 0o120777,
        _ => 0o100666,
    };
    let t = 0x5f00_0000;
    ObjHeader {
        otype,
        parent,
        name: name.as_bytes().to_vec(),
        mode,
        uid: 0,
        gid: 0,
        atime: t,
        mtime: t + 1,
        ctime: t + 2,
        file_size_low: Some(size as u32),
        equiv_id: Some(if otype == TYPE_HARDLINK { equiv } else { -1 }),
        alias: alias.map(|a| a.as_bytes().to_vec()),
        rdev: None,
        inband_shadowed_obj_id: Some(0),
        inband_is_shrink: None,
        file_size_high: Some((size >> 32) as u32),
        shadows_obj: Some(0),
        is_shrink: Some(0),
    }
    .encode()
}

enum Obj {
    Dir,
    File(Vec<u8>),
    Symlink(&'static str),
    Hardlink(u32),
}

/// `make_yaffs_image.build()`'s object table.
fn oracle_objects() -> Vec<(u32, u32, &'static str, Obj)> {
    let hello: Vec<u8> = (0..DATA_BYTES + 100)
        .map(|i| ((i * 7 + 3) & 0xff) as u8)
        .collect();
    vec![
        (0x101, 1, "user", Obj::Dir),
        (0x102, 0x101, "hello.txt", Obj::File(hello)),
        (0x103, 1, "link", Obj::Symlink("/yaffs2/user/hello.txt")),
        (0x104, 1, "logs", Obj::Dir),
        (0x105, 0x104, "empty.log", Obj::File(Vec::new())),
        (0x106, 0x101, "hard", Obj::Hardlink(0x102)),
        (
            0x107,
            0x101,
            "short",
            Obj::File(b"0123456789abcdef".to_vec()),
        ),
    ]
}

fn build_like_make_yaffs_image() -> Vec<u8> {
    let mut w = ChunkWriter::new(VOLUME_BLOCKS);
    for (oid, parent, name, obj) in oracle_objects() {
        let seq = w.seq();
        let (otype, size, alias, equiv) = match &obj {
            Obj::Dir => (TYPE_DIRECTORY, 0, None, 0),
            Obj::File(d) => {
                for (k, part) in d.chunks(DATA_BYTES).enumerate() {
                    w.put(part, Tags::data(seq, oid, k as u32 + 1, part.len() as u32))
                        .unwrap();
                }
                (TYPE_FILE, d.len() as u64, None, 0)
            }
            Obj::Symlink(a) => (TYPE_SYMLINK, 0, Some(*a), 0),
            Obj::Hardlink(e) => (TYPE_HARDLINK, 0, None, *e as i32),
        };
        let n_bytes = if otype == TYPE_HARDLINK {
            equiv as u32
        } else {
            size as u32
        };
        w.put(
            &oracle_hdr(otype, parent, name, size, alias, equiv),
            Tags::header(seq, oid, otype, parent, n_bytes),
        )
        .unwrap();
    }
    // Block 1: a newer header renaming hello.txt, and a file deleted with a shrink header.
    w.start_block(0x1002);
    let n = DATA_BYTES as u64 + 100;
    w.put(
        &oracle_hdr(TYPE_FILE, 0x101, "hello2.txt", n, None, 0),
        Tags::header(0, 0x102, TYPE_FILE, 0x101, n as u32),
    )
    .unwrap();
    w.put(b"gone", Tags::data(0, 0x108, 1, 4)).unwrap();
    w.put(
        &oracle_hdr(TYPE_FILE, 4, "deleted", 0, None, 0),
        Tags::header(0, 0x108, TYPE_FILE, 4, 0).with_flags(EXTRA_SHRINK),
    )
    .unwrap();
    w.finish().to_dense(4 * BLOCK_BYTES)
}

#[test]
fn yaffs_matches_make_yaffs_image() {
    let t = "yaffs_matches_make_yaffs_image";
    let Some(tool) = python_tool(t, "tools/rebuild/make_yaffs_image.py") else {
        return;
    };
    let dir = scratch(t);
    let out = dir.join("yaffs2.vol");
    run_python(&tool, &[out.to_str().unwrap()]);
    let want = std::fs::read(&out).unwrap();
    let got = build_like_make_yaffs_image();
    assert_eq!(want.len(), got.len());
    assert!(
        want == got,
        "yaffs2 image differs: {}",
        first_diff(&want, &got)
    );
    // Negative control: one field off (a modification time) is caught.
    let mut bad = got.clone();
    bad[0x11c] ^= 1;
    assert_ne!(want, bad);
    // The reader on the oracle's own image: the newer header wins, the deleted file is gone.
    let v = ScannedVolume::scan(4, |o, b| {
        let o = o as usize;
        b.copy_from_slice(&want[o..o + b.len()])
    });
    let tree = v.tree();
    let hello: Vec<u8> = (0..DATA_BYTES + 100)
        .map(|i| ((i * 7 + 3) & 0xff) as u8)
        .collect();
    assert_eq!(tree["user/hello2.txt"], Entry::File(hello));
    assert!(!tree.contains_key("user/hello.txt"));
    assert!(!tree.keys().any(|k| k.contains("deleted")));
    assert_eq!(
        tree["link"],
        Entry::Symlink(b"/yaffs2/user/hello.txt".to_vec())
    );
    assert_eq!(tree["user/hard"], Entry::Hardlink(0x102));
    assert_eq!(tree["logs/empty.log"], Entry::File(Vec::new()));
    assert_eq!(tree.len(), 7);
    println!(
        "PASS {t}: {} bytes identical; reader agrees on 7 objects",
        want.len()
    );
}

/// The tool's block 0 through `VolumeBuilder`, the code path `opxy-mkemmc` uses (id allocation,
/// write order, chunk placement), with the tool's header convention.
#[test]
fn yaffs_builder_matches_make_yaffs_image_block0() {
    let t = "yaffs_builder_matches_make_yaffs_image_block0";
    let Some(tool) = python_tool(t, "tools/rebuild/make_yaffs_image.py") else {
        return;
    };
    let dir = scratch(t);
    let out = dir.join("yaffs2.vol");
    run_python(&tool, &[out.to_str().unwrap()]);
    let want = std::fs::read(&out).unwrap();
    let ts = 0x5f00_0000;
    let attrs = Attrs {
        uid: 0,
        gid: 0,
        atime: ts,
        mtime: ts + 1,
        ctime: ts + 2,
    };
    let mut v = VolumeBuilder::with_style(VOLUME_BLOCKS, attrs, HeaderStyle::MakeYaffsImage);
    for (oid, parent, name, obj) in oracle_objects() {
        let n = name.as_bytes();
        let id = match &obj {
            Obj::Dir => v.mkdir(parent, n),
            Obj::File(d) => v.file(parent, n, d),
            Obj::Symlink(a) => v.symlink(parent, n, a.as_bytes()),
            Obj::Hardlink(e) => v.hardlink(parent, n, *e),
        }
        .unwrap();
        assert_eq!(id, oid);
        // The library's MakeYaffsImage style is the hand transcription above.
        let variant = match &obj {
            Obj::Dir => Variant::Directory,
            Obj::File(d) => Variant::File {
                size: d.len() as u64,
            },
            Obj::Symlink(a) => Variant::Symlink {
                alias: a.as_bytes().to_vec(),
            },
            Obj::Hardlink(e) => Variant::Hardlink { equiv: *e },
        };
        let (otype, size, alias, equiv) = match &obj {
            Obj::Dir => (TYPE_DIRECTORY, 0, None, 0),
            Obj::File(d) => (TYPE_FILE, d.len() as u64, None, 0),
            Obj::Symlink(a) => (TYPE_SYMLINK, 0, Some(*a), 0),
            Obj::Hardlink(e) => (TYPE_HARDLINK, 0, None, *e as i32),
        };
        assert_eq!(
            ObjHeader::make_yaffs_image(parent, n, &variant, attrs).encode(),
            oracle_hdr(otype, parent, name, size, alias, equiv)
        );
    }
    let got = v.finish().to_dense(4 * BLOCK_BYTES);
    assert!(
        want[..BLOCK_BYTES] == got[..BLOCK_BYTES],
        "block 0 differs: {}",
        first_diff(&want[..BLOCK_BYTES], &got[..BLOCK_BYTES])
    );
    assert!(got[BLOCK_BYTES..].iter().all(|&b| b == 0));
    println!("PASS {t}: VolumeBuilder reproduces the tool's block 0 ({BLOCK_BYTES} bytes)");
}

/// `make_fat_image.py`'s geometry table: (spc, reserved, FATs, root entries, clusters).
fn geometry(t: FatType) -> (u8, u16, u8, u16, u32) {
    match t {
        FatType::Fat12 => (4, 1, 2, 224, 2000),
        FatType::Fat16 => (4, 1, 2, 512, 5000),
        FatType::Fat32 => (1, 32, 2, 0, 66000),
    }
}

const LFN_NAME: &str = "Readme Long Name.txt";

fn hello() -> Vec<u8> {
    b"Hello from the FAT image! ".repeat(115)
}

/// `make_fat_image.py`'s tree with its cluster numbers.
fn build_like_make_fat_image(ft: FatType) -> (FatLayout, Vec<u8>) {
    let (spc, rsvd, nfat, nroot, nclst) = geometry(ft);
    let l = FatLayout::from_clusters(ft, spc, rsvd, nfat, nroot, nclst);
    let mut w = FatWriter::new(l.clone(), 0);
    let clu = l.cluster_bytes();
    let hello = hello();
    let inner = b"nested file contents\n";
    let longc = b"long file name contents\n";
    let fat32 = ft == FatType::Fat32;
    let first = if fat32 { 3 } else { 2 };
    let nh = hello.len().div_ceil(clu) as u32;
    let h1 = nh.div_ceil(2);
    let hello_ch: Vec<u32> = (first..first + h1)
        .chain(first + h1 + 2..first + h1 + 2 + nh - h1)
        .collect();
    let (sub_cl, inner_cl) = (first + h1, first + h1 + 1);
    let long_cl = hello_ch.last().unwrap() + 1;
    w.write_chain(&hello_ch, &hello);
    w.write_cluster(inner_cl, inner);
    w.write_cluster(long_cl, longc);
    let mut sub = Vec::new();
    sub.extend(dirent(b".          ", 0x10, sub_cl, 0, 0));
    sub.extend(dirent(b"..         ", 0x10, 0, 0, 0));
    sub.extend(dirent(
        &name83("INNER.TXT"),
        0x20,
        inner_cl,
        inner.len() as u32,
        0,
    ));
    w.write_cluster(sub_cl, &sub);
    let sfn = *b"README~1TXT";
    let mut root = Vec::new();
    root.extend(dirent(b"TESTVOL    ", 0x08, 0, 0, 0));
    root.extend(dirent(
        &name83("HELLO.TXT"),
        0x20,
        hello_ch[0],
        hello.len() as u32,
        0,
    ));
    root.extend(dirent(&name83("SUB"), 0x10, sub_cl, 0, 0));
    let mut deleted = dirent(&name83("OLD.TXT"), 0x20, 0, 0, 0);
    deleted[0] = 0xe5;
    root.extend(deleted);
    for e in lfn_entries(LFN_NAME, &sfn) {
        root.extend(e);
    }
    root.extend(dirent(&sfn, 0x20, long_cl, longc.len() as u32, 0));
    root.extend(dirent(&name83("EMPTY.TXT"), 0x20, 0, 0, 0));
    if fat32 {
        w.write_cluster(2, &root);
    } else {
        w.write_sectors(l.root_dir_start(), &root);
    }
    let eoc = ft.eoc();
    w.set_fat(0, 0x0fff_fff8 & eoc);
    w.set_fat(1, eoc);
    for ch in [
        hello_ch.clone(),
        vec![sub_cl],
        vec![inner_cl],
        vec![long_cl],
    ] {
        w.link(&ch);
    }
    if fat32 {
        w.link(&[2]);
    }
    let fsinfo = w.fsinfo_from_fat();
    let total = l.total_sectors as usize * fat::SECTOR;
    (l, w.finish(Some(fsinfo)).to_dense(total))
}

/// A top-level number from the tool's JSON (`"key": n`).
fn json_num(s: &str, key: &str) -> u64 {
    let pat = format!("\"{key}\": ");
    let i = s.find(&pat).unwrap_or_else(|| panic!("{key} not in JSON")) + pat.len();
    s[i..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap()
}

#[test]
fn fat_matches_make_fat_image() {
    let t = "fat_matches_make_fat_image";
    let Some(tool) = python_tool(t, "tools/rebuild/make_fat_image.py") else {
        return;
    };
    let dir = scratch(t);
    for (ft, n) in [
        (FatType::Fat12, "12"),
        (FatType::Fat16, "16"),
        (FatType::Fat32, "32"),
    ] {
        let prefix = dir.join(format!("fat{n}"));
        run_python(&tool, &[prefix.to_str().unwrap(), "--fat", n]);
        let want = std::fs::read(prefix.with_extension("img")).unwrap();
        let (l, got) = build_like_make_fat_image(ft);
        assert!(
            want == got,
            "FAT{n} image differs: {}",
            first_diff(&want, &got)
        );
        let mut bad = got.clone();
        bad[0x27] ^= 1; // negative control: a volume id byte (FAT12/16) or a FAT32 BPB byte
        assert_ne!(want, bad);
        // The tool's geometry JSON agrees with the layout's derived regions.
        let js = std::fs::read_to_string(prefix.with_extension("json")).unwrap();
        assert_eq!(json_num(&js, "csize"), l.sectors_per_cluster as u64);
        assert_eq!(json_num(&js, "n_fatent"), l.cluster_count() as u64 + 2);
        assert_eq!(json_num(&js, "fatbase"), l.fat_start() as u64);
        assert_eq!(json_num(&js, "database"), l.data_start() as u64);
        assert_eq!(json_num(&js, "total"), l.total_sectors as u64);
        assert_eq!(json_num(&js, "fsize"), l.fat_sectors as u64);
        let dirbase = if ft == FatType::Fat32 {
            2
        } else {
            l.root_dir_start()
        };
        assert_eq!(json_num(&js, "dirbase"), dirbase as u64);
        // The reader on the tool's image finds its files and their bytes.
        let r = FatReader::open(|s, b| {
            let o = s as usize * fat::SECTOR;
            b.copy_from_slice(&want[o..o + b.len()])
        })
        .unwrap();
        assert_eq!(r.layout.fat_type, ft);
        assert_eq!(r.label().unwrap().as_deref(), Some("TESTVOL"));
        let tree = r.tree().unwrap();
        assert_eq!(tree["HELLO.TXT"], FatEntry::File(hello()));
        assert_eq!(tree["SUB"], FatEntry::Dir);
        assert_eq!(
            tree["SUB/INNER.TXT"],
            FatEntry::File(b"nested file contents\n".to_vec())
        );
        assert_eq!(
            tree[LFN_NAME],
            FatEntry::File(b"long file name contents\n".to_vec())
        );
        assert_eq!(tree["EMPTY.TXT"], FatEntry::File(Vec::new()));
        assert_eq!(tree.len(), 5);
        println!(
            "PASS {t} FAT{n}: {} bytes identical; geometry and tree agree",
            want.len()
        );
    }
}
