//! The storage browser's check on the real OS (`docs/frontend.md` "Storage"): boot a
//! board file as the window does, add a WAV made here to the FAT samples volume and a text file
//! to the yaffs2 volume through the same call the Storage tab makes (`Platform::storage`), build
//! the board again on the storage file as the restart does, boot it, and check the files are on
//! the card after the OS has mounted its volumes (the OS formats a FAT volume it cannot mount,
//! so a bad write would show as the file gone and a new serial number). A control boots a card
//! whose FAT volume is erased and checks that the OS formats it within the same time, so the
//! OS does mount the volume in that window.
//!
//! `cargo run --release -p frontend --example storage_check -- BOARD.toml [BOOT_MS] [--png DIR]
//! [--store DIR]`
//!
//! The storage file goes in a temporary directory (not the user's), or in `--store DIR`, where
//! it is kept (`EMU_XY_CONFIG_DIR` set to that directory's parent then has the window start on
//! it); `--png DIR` writes the display at the end of each boot (derived from the images: keep it
//! under `target/`).

use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::Platform;
use frontend::storage::{self, StorageCommand, StorageListing};
use frontend::view::{self, ViewOpts};
use images::card::{self, Kind, Volume};
use images::emmc::{self, Partition, SECTOR};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn boot(p: &mut OsPlatform, until_ms: u64, what: &str) {
    let t0 = Instant::now();
    while p.guest_ns() < until_ms * 1_000_000 {
        p.step(1_000_000).expect("step");
    }
    println!(
        "{what}: booted to {} ms in {:.1} s",
        p.guest_ns() / 1_000_000,
        t0.elapsed().as_secs_f64()
    );
}

fn listing(p: &mut OsPlatform) -> StorageListing {
    p.storage(StorageCommand::List { force: true })
        .expect("list")
        .listing
        .expect("listing")
}

fn find(l: &StorageListing, v: Volume, path: &str) -> Option<(Kind, u64)> {
    let li = l
        .volumes
        .iter()
        .find(|x| x.volume == v)?
        .listing
        .as_ref()
        .ok()?;
    let i = li.find(path)?;
    Some((li.nodes[i].kind, li.nodes[i].size))
}

/// The FAT volume's serial number (boot sector offset 0x43), from the live card.
fn fat_serial(p: &mut OsPlatform) -> Option<u32> {
    let card = p.board().card.borrow();
    let mut s0 = [0u8; SECTOR];
    card.read(Partition::User, emmc::fat_to_user(0), &mut s0);
    if s0.iter().all(|&b| b == 0) {
        return None;
    }
    let base = u64::from(u32::from_le_bytes(s0[0x1c6..0x1ca].try_into().unwrap()));
    let mut b = [0u8; SECTOR];
    card.read(Partition::User, emmc::fat_to_user(base), &mut b);
    Some(u32::from_le_bytes(b[0x43..0x47].try_into().unwrap()))
}

fn shot(p: &OsPlatform, png: &Option<PathBuf>, name: &str) {
    if let Some(d) = png {
        let (w, h, px) = view::render(&p.frame(), &ViewOpts::default());
        let path = d.join(format!("{name}.png"));
        std::fs::write(&path, frontend::png::encode(w, h, &px)).expect("png");
        println!("wrote {}", path.display());
    }
}

/// A 1 s 440 Hz sine, 16-bit mono 44.1 kHz WAV.
fn wav() -> Vec<u8> {
    let n = 44_100u32;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + n * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&44_100u32.to_le_bytes());
    b.extend_from_slice(&88_200u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(n * 2).to_le_bytes());
    for i in 0..n {
        let v = (f64::from(i) * 440.0 * std::f64::consts::TAU / 44_100.0).sin() * 12_000.0;
        b.extend_from_slice(&(v as i16).to_le_bytes());
    }
    b
}

fn start(board: &Path, dir: &Path) -> OsPlatform {
    let mut file = load_board_file(board).expect("board file");
    let stored = storage::apply(&mut file, board, Some(dir));
    let mut p = OsPlatform::new(&file).expect("board");
    p.set_storage(stored, board);
    p
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .map(|i| PathBuf::from(&args[i + 1]))
    };
    let png = opt("--png");
    let keep = opt("--store");
    if let Some(d) = &png {
        std::fs::create_dir_all(d).expect("png dir");
    }
    let board = PathBuf::from(
        args.first()
            .expect("usage: storage_check BOARD.toml [BOOT_MS]"),
    );
    let boot_ms: u64 = args
        .get(1)
        .filter(|a| !a.starts_with("--"))
        .map_or(8000, |s| s.parse().expect("BOOT_MS"));
    let dir = std::env::temp_dir().join(format!("emu-xy-storage-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = keep.clone().unwrap_or_else(|| dir.join("storage"));

    // 1. the factory card, booted as the window boots it
    let mut a = start(&board, &store);
    boot(&mut a, boot_ms, "factory");
    let serial0 = fat_serial(&mut a);
    println!("factory: FAT serial {serial0:08x?}");
    shot(&a, &png, "1-factory");

    // 2. add through the Storage tab's call
    let tone = wav();
    let host = dir.join("emu-xy tone.wav");
    std::fs::write(&host, &tone).unwrap();
    let note = dir.join("added.txt");
    std::fs::write(&note, b"added by the storage browser\n").unwrap();
    for (v, d, src) in [
        (Volume::Fat, "", host.clone()),
        (Volume::Yaffs, "content", note.clone()),
    ] {
        let o = a
            .storage(StorageCommand::Add {
                volume: v,
                dir: d.into(),
                sources: vec![src],
            })
            .expect("add");
        println!("{}", o.message.unwrap_or_default());
        assert!(o.stop);
        // the restart: the board built again on the storage file
        a = start(&board, &store);
    }
    let file = storage::storage_file(&store, &board);
    println!(
        "storage file {} ({} bytes)",
        file.display(),
        std::fs::metadata(&file).map_or(0, |m| m.len())
    );

    // 3. the restarted unit boots; the files are still there after it mounted its volumes
    boot(&mut a, boot_ms, "restarted");
    let l = listing(&mut a);
    let f = find(&l, Volume::Fat, "emu-xy tone.wav");
    let y = find(&l, Volume::Yaffs, "content/added.txt");
    println!("after the boot: fat:/emu-xy tone.wav {f:?}, yaffs2:/content/added.txt {y:?}");
    let serial1 = fat_serial(&mut a);
    println!("restarted: FAT serial {serial1:08x?}");
    let back = {
        let c = a.board().card.borrow();
        card::read_items(
            &storage::LiveCard(&c),
            Volume::Fat,
            &["emu-xy tone.wav".into()],
        )
    };
    let same = matches!(back.as_deref(), Ok([it]) if it.body == card::Body::File(tone.clone()));
    shot(&a, &png, "2-restarted");
    let changed = a.board().card.borrow().changed_sectors();
    println!("restarted: {changed} sectors written by the OS during the boot");

    // 4. control: an erased FAT volume is formatted by the OS within the same boot
    let mut ctl = {
        let mut img = a.board().card.borrow().image().clone();
        img.write(Partition::User, emmc::fat_to_user(0), &[0u8; SECTOR]);
        let p = dir.join("erased-fat.emmc");
        storage::save_user_area(&img, &p, "control").unwrap();
        let mut file = load_board_file(&board).expect("board file");
        file.os.as_mut().unwrap().user_area = Some(p);
        OsPlatform::new(&file).expect("board")
    };
    assert_eq!(fat_serial(&mut ctl), None);
    boot(&mut ctl, boot_ms, "control (FAT erased)");
    let serial2 = fat_serial(&mut ctl);
    println!("control: FAT serial after the boot {serial2:08x?} (None: not formatted)");

    let ok = f == Some((Kind::File, tone.len() as u64))
        && y == Some((Kind::File, 29))
        && same
        && serial1 == serial0
        && serial2.is_some();
    println!("{}", if ok { "PASS" } else { "FAIL" });
    let _ = std::fs::remove_dir_all(&dir);
    if !ok {
        std::process::exit(1);
    }
}
