//! The storage browser on the OS board ([`OsPlatform`]'s `storage`, `docs/frontend.md`
//! "Storage"), built from the real flash and OS images with a small content directory made
//! here, without running the guest:
//!
//! - with no storage file the board is the one it was (the same config and image hashes);
//! - both volumes list, and a file added to the FAT volume is in the storage file and, on the
//!   board built again (the restart), listed and saved out byte for byte;
//! - the boot partitions still come from the board file; Reset deletes the file and the next
//!   board is the factory one again.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`); reports itself SKIPPED
//! otherwise.

use board::BoardFile;
use frontend::os::OsPlatform;
use frontend::platform::Platform;
use frontend::storage::{self, StorageCommand, StorageListing};
use images::card::{Kind, Volume};
use std::path::{Path, PathBuf};

fn images() -> Option<PathBuf> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let ok =
        images.join("opxy_flash.bin").is_file() && images.join("blackfin/bin/os.ldr").is_file();
    ok.then_some(images)
}

fn board_file(images: &Path, content: &Path) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[cpu]\ntier = \"interp\"\n[os]\nos = {:?}\ncontent = {:?}\n",
        images.join("opxy_flash.bin"),
        images.join("blackfin/bin/os.ldr"),
        content,
    );
    BoardFile::parse(&text, images).expect("board file")
}

/// The board as the window's emulator builds it (`emu-xy-gui`'s factory).
fn start(images: &Path, content: &Path, board: &Path, dir: &Path) -> (OsPlatform, BoardFile) {
    let mut f = board_file(images, content);
    let stored = storage::apply(&mut f, board, Some(dir));
    let mut p = OsPlatform::new(&f).expect("board");
    p.set_storage(stored, board);
    (p, f)
}

fn listing(p: &mut OsPlatform) -> StorageListing {
    p.storage(StorageCommand::List { force: true })
        .expect("list")
        .listing
        .expect("a listing")
}

fn find(l: &StorageListing, v: Volume, path: &str) -> Option<(Kind, u64)> {
    let vl = l.volumes.iter().find(|x| x.volume == v)?;
    let li = vl.listing.as_ref().ok()?;
    let i = li.find(path)?;
    Some((li.nodes[i].kind, li.nodes[i].size))
}

#[test]
fn files_added_to_the_storage_wait_for_the_refresh_survive_it_and_reset_goes_back_to_factory() {
    let Some(images) = images() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin and blackfin/bin/os.ldr");
        return;
    };
    let dir = std::env::temp_dir().join(format!("emu-xy-storage-os-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let content = dir.join("content");
    std::fs::create_dir_all(content.join("presets")).unwrap();
    std::fs::write(content.join("op1.json"), b"{\"x\": 1}").unwrap();
    std::fs::write(content.join("presets/a.preset"), vec![7u8; 5000]).unwrap();
    let store = dir.join("storage");
    let board = dir.join("board.toml");
    std::fs::write(&board, "# stands for the board file's path\n").unwrap();

    // no storage file: the board is the one the board file gives
    let (mut p, f) = start(&images, &content, &board, &store);
    assert_eq!(f, board_file(&images, &content), "the board file as it was");
    let plain = OsPlatform::new(&board_file(&images, &content)).unwrap();
    let ident = |p: &mut OsPlatform| p.board().snapshot_ident();
    let mut plain = plain;
    assert_eq!(ident(&mut p), ident(&mut plain));
    let l = listing(&mut p);
    let file = storage::storage_file(&store, &board);
    assert_eq!(l.stored, Some((file.clone(), false)));
    assert_eq!(
        find(&l, Volume::Yaffs, "content/presets/a.preset"),
        Some((Kind::File, 5000))
    );
    assert_eq!(find(&l, Volume::Yaffs, "content"), Some((Kind::Dir, 0)));
    assert!(l.volumes.iter().all(|v| v.listing.is_ok()), "{l:?}");
    // unchanged: no second listing
    let again = p.storage(StorageCommand::List { force: false }).unwrap();
    assert!(again.listing.is_none());

    // add a WAV of our own to the samples volume
    let wav: Vec<u8> = (0..44_100u32 * 2).map(|i| (i * 7 % 251) as u8).collect();
    let host = dir.join("tone.wav");
    std::fs::write(&host, &wav).unwrap();
    let o = p
        .storage(StorageCommand::Add {
            volume: Volume::Fat,
            dir: "mine".into(),
            sources: vec![host.clone()],
        })
        .unwrap();
    assert!(o.stop, "an add stops the unit until it is refreshed");
    assert!(o.message.unwrap().contains("added 1 file"));
    // a second change before the refresh goes to the same edited copy, not the live card
    let host2 = dir.join("second.wav");
    std::fs::write(&host2, vec![3u8; 3000]).unwrap();
    let o = p
        .storage(StorageCommand::Add {
            volume: Volume::Fat,
            dir: "mine".into(),
            sources: vec![host2.clone()],
        })
        .unwrap();
    assert!(o.stop);
    // meanwhile the listing is the changed storage, marked so
    let l = listing(&mut p);
    assert!(l.changed);
    assert_eq!(
        find(&l, Volume::Fat, "mine/tone.wav"),
        Some((Kind::File, wav.len() as u64))
    );
    assert_eq!(
        find(&l, Volume::Fat, "mine/second.wav"),
        Some((Kind::File, 3000))
    );
    assert!(file.is_file(), "the storage file is written");
    assert!(std::fs::read_to_string(file.with_extension("txt"))
        .unwrap()
        .contains("board.toml"));

    // the restart: the board built again takes the storage file
    let (mut q, f2) = start(&images, &content, &board, &store);
    assert_eq!(f2.os.as_ref().unwrap().user_area.as_ref(), Some(&file));
    assert_ne!(ident(&mut q).1, ident(&mut plain).1, "another card");
    let l = listing(&mut q);
    assert_eq!(l.stored, Some((file.clone(), true)));
    assert_eq!(
        find(&l, Volume::Fat, "mine/tone.wav"),
        Some((Kind::File, wav.len() as u64))
    );
    assert_eq!(
        find(&l, Volume::Fat, "mine/second.wav"),
        Some((Kind::File, 3000))
    );
    assert!(!l.changed, "a fresh start is not a pending change");
    assert_eq!(
        find(&l, Volume::Yaffs, "content/op1.json"),
        Some((Kind::File, 8))
    );
    // the OS still comes from the board file's os.ldr
    let card = q.board().card.borrow().contents();
    let (_, _, ldr) = card.load_os().unwrap();
    assert_eq!(
        ldr,
        std::fs::read(images.join("blackfin/bin/os.ldr")).unwrap()
    );
    drop(card);

    // save it out: the bytes added
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    q.storage(StorageCommand::Export {
        items: vec![(Volume::Fat, "mine".into())],
        dest: out.clone(),
    })
    .unwrap();
    let saved = out.join("mine/tone.wav");
    for _ in 0..200 {
        if std::fs::metadata(&saved).is_ok_and(|m| m.len() == wav.len() as u64) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(&saved).unwrap(), wav);

    // reset: the file goes, and the next board is the factory one
    let o = q.storage(StorageCommand::Reset).unwrap();
    assert!(o.stop);
    assert!(listing(&mut q).changed);
    // no edits on top of a reset that waits for the refresh
    assert!(q
        .storage(StorageCommand::Delete {
            items: vec![(Volume::Fat, "mine".into())],
        })
        .is_err());
    assert!(!file.exists());
    let (mut r, _) = start(&images, &content, &board, &store);
    assert_eq!(ident(&mut r), ident(&mut plain));
    assert_eq!(find(&listing(&mut r), Volume::Fat, "mine/tone.wav"), None);
    let _ = std::fs::remove_dir_all(&dir);
}
