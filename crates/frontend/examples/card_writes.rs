//! What the OS writes to its card, and when (`docs/frontend.md` "Storage", "The unit's own
//! writes"): the board run as the window runs it (1 ms slices), every change to the card
//! logged with its guest time, the yaffs2 object or the FAT sectors it went to, and at the end
//! the files that differ from the start.
//!
//! `cargo run --release -p frontend --example card_writes -- BOARD.toml UNTIL_MS
//! [--replay SCRIPT] [--fast DIR] [--store DIR [--save]] [--export DIR]
//! [--png DIR --shot-ms MS,MS...]`
//!
//! `--replay` queues an input script's events; `--fast` starts from (or writes) the fast-start
//! file in DIR; `--store` takes the storage file in DIR, as the window does with its own, and
//! `--save` writes the card there at the end; `--export` copies the top-level entries something
//! changed in to DIR. The PNGs are derived from the images: keep them
//! out of the repository.

use board::os_snap::{fnv64, FNV0};
use frontend::fast_start::{FastStart, Mode};
use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::Platform;
use frontend::storage::{self, LiveCard};
use frontend::view::{self, ViewOpts};
use images::emmc::{Partition, SECTOR, YAFFS_SECTORS};
use images::yaffs::{Tags, SECTORS_PER_CHUNK, SEQ_CHECKPOINT, TAGS_BYTES};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;

type Changes = devices::rsi::Sectors;

/// What the sectors that differ between `a` and `b` belong to.
fn describe(p: &mut OsPlatform, a: &Changes, b: &Changes) -> String {
    let mut chunks = BTreeSet::new();
    let (mut fat, mut boot, mut other) = (Vec::new(), 0, 0);
    for (k, v) in b {
        if a.get(k) == Some(v) {
            continue;
        }
        match *k {
            (0, l) if l < YAFFS_SECTORS => {
                chunks.insert(l / SECTORS_PER_CHUNK as u64);
            }
            (0, l) if l >= 0xcf_8000 => fat.push(l),
            (0, _) => other += 1,
            _ => boot += 1,
        }
    }
    let card = p.board().card.borrow();
    let mut objs: BTreeMap<String, usize> = BTreeMap::new();
    for c in &chunks {
        let mut s = [0u8; SECTOR];
        card.read(
            Partition::User,
            (c + 1) * SECTORS_PER_CHUNK as u64 - 1,
            &mut s,
        );
        let t = Tags::decode(&s[SECTOR - TAGS_BYTES..]);
        let what = match t {
            t if t.seq == 0 => "erased".to_string(),
            t if t.seq == SEQ_CHECKPOINT => "checkpoint".to_string(),
            t if t.is_header() => format!("obj {:#x} header", t.object()),
            t => format!("obj {:#x} data", t.object()),
        };
        *objs.entry(what).or_default() += 1;
    }
    let mut out: Vec<String> = objs.iter().map(|(k, n)| format!("{k} x{n}")).collect();
    if let (Some(a), Some(b)) = (fat.first(), fat.last()) {
        out.push(format!("FAT {} sectors {a:#x}..{b:#x}", fat.len()));
    }
    if boot > 0 {
        out.push(format!("boot partitions {boot}"));
    }
    if other > 0 {
        out.push(format!("between the volumes {other}"));
    }
    out.join(", ")
}

/// Every entry of both volumes by path, with its size and time.
fn files(p: &mut OsPlatform) -> BTreeMap<String, (u64, i64)> {
    let card = p.board().card.borrow();
    let mut m = BTreeMap::new();
    for v in storage::list_all(&LiveCard(&card)) {
        match v.listing {
            Err(e) => println!("{}: {e}", v.volume.name()),
            Ok(l) => {
                println!(
                    "{}: {} entries, used {}, free {}",
                    v.volume.name(),
                    l.nodes.len(),
                    l.used,
                    l.free
                );
                for i in 0..l.nodes.len() {
                    m.insert(
                        format!("{}:/{}", v.volume.name(), l.path(i)),
                        (l.nodes[i].size, l.nodes[i].mtime),
                    );
                }
            }
        }
    }
    m
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .map(|i| PathBuf::from(&args[i + 1]))
    };
    let usage = "usage: card_writes BOARD.toml UNTIL_MS [options]";
    let board = PathBuf::from(args.first().expect(usage));
    let until: u64 = args.get(1).expect(usage).parse().expect("UNTIL_MS");
    let shots: Vec<u64> = opt("--shot-ms").map_or_else(Vec::new, |s| {
        let s = s.to_string_lossy().into_owned();
        s.split(',').map(|x| x.parse().expect("ms")).collect()
    });

    let mut file = load_board_file(&board).expect("board file");
    let store = opt("--store");
    let stored = storage::apply(&mut file, &board, store.as_deref());
    let fast = opt("--fast").map(|d| FastStart::new(&file, d, Mode::On));
    let t0 = Instant::now();
    let mut p = OsPlatform::start(&file, fast.as_ref()).expect("board");
    println!(
        "built in {} ms, at {} ms guest, images {:016x}",
        t0.elapsed().as_millis(),
        p.guest_ns() / 1_000_000,
        p.board().snapshot_ident().1
    );
    if let Some(s) = opt("--replay") {
        p.start_replay(&s).expect("replay");
    }
    let before = files(&mut p);
    let mut last = p.board().card.borrow().changes();
    let mut rev = p.board().card.borrow().revision();
    let mut audio = Vec::new();
    let mut shot = shots.iter().peekable();
    while p.guest_ns() < until * 1_000_000 {
        p.step(1_000_000).expect("step");
        audio.clear();
        p.pull_audio(&mut audio);
        let ms = p.guest_ns() / 1_000_000;
        let r = p.board().card.borrow().revision();
        if r != rev {
            let now = p.board().card.borrow().changes();
            let d = describe(&mut p, &last, &now);
            println!(
                "{ms} ms: {} commands, {} sectors changed since the image; {}",
                r - rev,
                now.len(),
                if d.is_empty() { "same bytes" } else { &d }
            );
            (last, rev) = (now, r);
        }
        if shot.next_if(|&&s| s <= ms).is_some() {
            if let Some(d) = opt("--png") {
                std::fs::create_dir_all(&d).expect("png dir");
                let (w, h, px) = view::render(&p.frame(), &ViewOpts::default());
                let png = frontend::png::encode(w, h, &px);
                std::fs::write(d.join(format!("{ms:06}.png")), png).expect("png");
            }
        }
    }
    println!("ran to {until} ms in {:.1} s", t0.elapsed().as_secs_f64());
    let h = last.iter().fold(FNV0, |h, ((p, l), v)| {
        fnv64(fnv64(fnv64(h, &[*p]), &l.to_le_bytes()), v)
    });
    println!("changes: {} sectors, hash {h:016x}", last.len());
    let after = files(&mut p);
    for (k, v) in &after {
        match before.get(k) {
            None => println!("new      {k} {v:?}"),
            Some(o) if o != v => println!("changed  {k} {o:?} -> {v:?}"),
            _ => {}
        }
    }
    for k in before.keys().filter(|k| !after.contains_key(*k)) {
        println!("gone     {k}");
    }
    if let Some(d) = opt("--export") {
        let card = p.board().card.borrow();
        for v in images::card::Volume::ALL {
            let top: BTreeSet<String> = after
                .iter()
                .filter(|(k, x)| before.get(*k) != Some(x))
                .filter_map(|(k, _)| k.strip_prefix(&format!("{}:/", v.name())))
                .map(|k| k.split('/').next().unwrap_or(k).to_string())
                .collect();
            let top: Vec<String> = top.into_iter().collect();
            if top.is_empty() {
                continue;
            }
            let to = d.join(v.name());
            std::fs::create_dir_all(&to).expect("export dir");
            for it in images::card::read_items(&LiveCard(&card), v, &top).expect("read") {
                it.write_to(&to).expect("write");
            }
        }
    }
    if args.iter().any(|a| a == "--save") {
        let path = stored.expect("--save needs --store");
        let img = p.board().card.borrow().contents();
        storage::save_user_area(&img, &path, &board.display().to_string()).expect("save");
        println!("saved {}", path.display());
    }
}
