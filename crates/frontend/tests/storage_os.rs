//! The storage browser on the OS board ([`OsPlatform`]'s `storage`, `docs/frontend.md`
//! "Storage"), built from the real flash and OS images with a small content directory made
//! here, without running the guest:
//!
//! - with no storage file the board is the one it was (the same config and image hashes);
//! - both volumes list, and a file added to the FAT volume is in the storage file and, on the
//!   board built again (the restart), listed and saved out byte for byte;
//! - the boot partitions still come from the board file; Reset deletes the file and the next
//!   board is the factory one again;
//! - what is written to the card as the OS writes it is in the storage file once the machine is
//!   left ([`Platform::leave`]), an edit in the Storage tab keeps it, and a window snapshot
//!   brings its own card back though the storage has changed since.
//!
//! Needs `$OPXY_IMAGES` (`opxy_flash.bin`, `blackfin/bin/os.ldr`); reports itself SKIPPED
//! otherwise.

use board::BoardFile;
use devices::rsi::CardHandle;
use frontend::os::OsPlatform;
use frontend::platform::{Input, Platform};
use frontend::saves;
use frontend::storage::{self, Edit, StorageCommand, StorageListing};
use images::card::{self, CardIo, CardRead, Kind, Volume};
use images::emmc::Partition;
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

/// The card as the guest writes it, under a running machine.
struct Guest(CardHandle);
impl CardRead for Guest {
    fn read(&self, lba: u64, buf: &mut [u8]) {
        self.0.borrow().read(Partition::User, lba, buf)
    }
}
impl CardIo for Guest {
    fn write(&mut self, lba: u64, data: &[u8]) {
        self.0.borrow_mut().write(Partition::User, lba, data)
    }
}

fn guest_writes(p: &mut OsPlatform, name: &str, data: &[u8]) {
    let it = card::Item {
        name: name.into(),
        mtime: 5,
        body: card::Body::File(data.to_vec()),
    };
    let mut g = Guest(p.board().card.clone());
    card::add(&mut g, Volume::Fat, "PROJECTS", &[it], 5).expect("written");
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

/// The file browser's edits: a batch is done whole or not at all, on both volumes and between
/// them, and what is saved out before the restart is the changed storage, not the running one.
#[test]
fn a_batch_of_edits_is_made_whole_or_not_at_all() {
    let Some(images) = images() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin and blackfin/bin/os.ldr");
        return;
    };
    let dir = std::env::temp_dir().join(format!("emu-xy-storage-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let content = dir.join("content");
    std::fs::create_dir_all(content.join("presets")).unwrap();
    std::fs::write(content.join("presets/a.preset"), vec![7u8; 5000]).unwrap();
    let host = dir.join("tone.wav");
    std::fs::write(&host, vec![9u8; 70_000]).unwrap();
    let store = dir.join("storage");
    let board = dir.join("board.toml");
    let (mut p, _) = start(&images, &content, &board, &store);
    let at = |v: Volume, p: &str| (v, p.to_string());
    use Volume::{Fat, Yaffs};
    let add = |to: &str| Edit::Add {
        source: host.clone(),
        to: at(Fat, to),
        over: false,
    };
    let mv = |from, to, over| Edit::Move { from, to, over };

    // the last of these cannot be done: nothing is, and the unit goes on
    let e = p.storage(StorageCommand::Edit(vec![
        Edit::NewFolder(at(Fat, "kits")),
        add("kits/tone.wav"),
        add("kits/tone.wav"),
    ]));
    assert!(e.is_err_and(|e| e.to_string().contains("already there")));
    let l = listing(&mut p);
    assert!(!l.changed && find(&l, Fat, "kits").is_none());
    assert!(!storage::storage_file(&store, &board).exists());

    let o = p
        .storage(StorageCommand::Edit(vec![
            Edit::NewFolder(at(Fat, "kits")),
            add("kits/tone.wav"),
            add("tone 2.wav"),
        ]))
        .unwrap();
    assert!(o.stop);
    let msg = o.message.unwrap();
    assert!(msg.contains("2 added"), "{msg}");
    p.storage(StorageCommand::Edit(vec![
        // renamed with what is in it, on each volume; moved between them; copied; replaced
        mv(at(Fat, "kits"), at(Fat, "Drum kits"), false),
        mv(
            at(Yaffs, "content/presets"),
            at(Yaffs, "content/mine"),
            false,
        ),
        mv(
            at(Yaffs, "content/mine/a.preset"),
            at(Fat, "a.preset"),
            false,
        ),
        Edit::Copy {
            from: at(Fat, "a.preset"),
            to: at(Fat, "b.preset"),
            over: false,
        },
        mv(at(Fat, "tone 2.wav"), at(Fat, "b.preset"), true),
    ]))
    .unwrap();

    // saved out before the restart: the changed storage
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    p.storage(StorageCommand::Export {
        items: vec![at(Fat, "Drum kits")],
        dest: out.clone(),
    })
    .unwrap();
    let saved = out.join("Drum kits/tone.wav");
    for _ in 0..200 {
        if std::fs::metadata(&saved).is_ok_and(|m| m.len() == 70_000) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(&saved).unwrap(), vec![9u8; 70_000]);

    // the same before and after the restart
    let (mut q, _) = start(&images, &content, &board, &store);
    for l in [listing(&mut p), listing(&mut q)] {
        let file = |v, p| find(&l, v, p).map(|x| x.1);
        assert_eq!(file(Fat, "Drum kits/tone.wav"), Some(70_000));
        assert_eq!(file(Fat, "a.preset"), Some(5000));
        assert_eq!(file(Fat, "b.preset"), Some(70_000));
        for gone in ["kits", "tone 2.wav"] {
            assert_eq!(file(Fat, gone), None, "{gone}");
        }
        assert_eq!(find(&l, Yaffs, "content/mine"), Some((Kind::Dir, 0)));
        assert_eq!(file(Yaffs, "content/mine/a.preset"), None);
        assert_eq!(file(Yaffs, "content/presets"), None);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_the_unit_writes_is_kept_and_a_snapshot_brings_its_own_card() {
    let Some(images) = images() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin and blackfin/bin/os.ldr");
        return;
    };
    let dir = std::env::temp_dir().join(format!("emu-xy-storage-keep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let content = dir.join("content");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("op1.json"), b"{}").unwrap();
    let store = dir.join("storage");
    let board = dir.join("board.toml");
    std::fs::write(&board, "").unwrap();
    let file = storage::storage_file(&store, &board);
    let keep = |keep: bool| {
        let (mut p, _) = start(&images, &content, &board, &store);
        p.keep_storage(keep);
        // somebody uses the unit: also what it writes while it boots counts
        p.push_input(Input::Key {
            index: 0,
            down: true,
        });
        p
    };
    let has = |p: &mut OsPlatform, name: &str| {
        find(&listing(p), Volume::Fat, &format!("PROJECTS/{name}")).is_some()
    };

    // a run that keeps nothing: only the machine has it
    let mut p = keep(false);
    guest_writes(&mut p, "lost.xy", b"lost");
    assert_eq!(p.leave(false), None);
    assert!(!file.exists());

    let mut p = keep(true);
    guest_writes(&mut p, "one.xy", b"one");
    let snap = dir.join("one.snap");
    p.save_snapshot(&snap).unwrap();
    guest_writes(&mut p, "two.xy", b"two");
    assert_eq!(p.leave(false), None);
    assert!(file.is_file());

    // the next start has both; the snapshot of before brings the card of before
    let mut q = keep(true);
    assert!(has(&mut q, "one.xy") && has(&mut q, "two.xy"));
    assert!(!has(&mut q, "lost.xy"));
    guest_writes(&mut q, "three.xy", b"three");
    q.load_snapshot(&snap).unwrap();
    assert!(has(&mut q, "one.xy"));
    assert!(!has(&mut q, "two.xy") && !has(&mut q, "three.xy"));
    assert_eq!(q.leave(false), None);
    // which is not what is stored: the unit has saved nothing on it
    let mut r = keep(true);
    assert!(has(&mut r, "two.xy") && has(&mut r, "three.xy"));

    // one that does not say its card is refused here, and the guest left as it was
    let old = dir.join("old.snap");
    let mut bytes = Vec::new();
    r.board().machine().snapshot(&mut bytes).unwrap();
    std::fs::write(&old, bytes).unwrap();
    let f = std::fs::File::options().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    let e = r.load_snapshot(&old).unwrap_err().to_string();
    assert!(e.contains("which storage"), "{e}");
    assert!(has(&mut r, "three.xy"));

    // an edit in the tab takes what the unit wrote along; the file of before it is kept
    guest_writes(&mut r, "four.xy", b"four");
    let at = |n: &str| (Volume::Fat, format!("PROJECTS/{n}"));
    r.storage(StorageCommand::Edit(vec![
        Edit::Move {
            from: at("three.xy"),
            to: at("3.xy"),
            over: false,
        },
        Edit::Move {
            from: at("four.xy"),
            to: at("4.xy"),
            over: false,
        },
    ]))
    .unwrap();
    r.storage(StorageCommand::Delete {
        items: vec![at("two.xy")],
    })
    .unwrap();
    assert_eq!(r.leave(false), None);
    let mut s = keep(true);
    for (name, there) in [
        ("one.xy", true),
        ("two.xy", false),
        ("three.xy", false),
        ("3.xy", true),
        ("four.xy", false),
        ("4.xy", true),
    ] {
        assert_eq!(has(&mut s, name), there, "{name}");
    }
    let before = images::emmc::EmmcImage::open(&saves::previous(&file)).unwrap();
    let l = card::list(&before, Volume::Fat).unwrap();
    assert!(l.find("PROJECTS/two.xy").is_some());

    // the reset sets the storage aside, with what the unit wrote just before it, and nothing
    // of it comes back
    guest_writes(&mut s, "five.xy", b"five");
    s.storage(StorageCommand::Reset).unwrap();
    assert_eq!(s.leave(false), None);
    drop(s);
    assert!(!file.exists());
    let mut t = keep(true);
    for name in ["one.xy", "4.xy", "five.xy"] {
        assert!(!has(&mut t, name), "{name}");
    }
    let before = images::emmc::EmmcImage::open(&saves::previous(&file)).unwrap();
    let l = card::list(&before, Volume::Fat).unwrap();
    assert!(l.find("PROJECTS/4.xy").is_some() && l.find("PROJECTS/five.xy").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
