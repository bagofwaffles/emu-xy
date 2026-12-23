//! The storage browser's emulator side (`docs/frontend.md` "Storage"): what the window
//! asks about the emulated unit's internal storage ([`StorageCommand`]), what comes back
//! ([`StorageListing`]), and where the files added to it are kept between runs.
//!
//! Everything reads and writes the card's sectors directly through `images::card` (the yaffs2
//! and FAT formats), so it works whatever firmware runs and never talks to the guest.
//!
//! **Adding or deleting** edits a copy of the card as it stands (the live card with everything
//! the OS has written), writes the copy's user area to the storage file and stops the machine:
//! further edits go to the same copy, and the listing shows it, until the user refreshes the
//! unit (a restart on the storage file), when the OS mounts the changed volumes as it would
//! after a power cycle. The running OS is never written under: its file systems cache
//! directory and FAT sectors, and a write beside them could be lost or corrupt the volume.
//! What the OS had not yet written out when the first edit stopped it is lost, as at a power
//! cut.
//!
//! **The storage file** is a card container (`docs/images.md`) holding only the user area,
//! `storage/<board>.emmc` in the per-user directory beside `keymap.txt`
//! (`~/Library/Application Support/emu-xy/` on macOS), one per board file (a hash of its
//! path; a `.txt` beside it names the board). The window's emulator sets `[os] user_area` to it,
//! so the board takes the yaffs2 and FAT volumes from it when it exists and the boot partitions
//! (the OS) from the board file as always. Until something is added the file does not exist and
//! the guest sees exactly the card it saw before; "Reset storage to factory" deletes it. A board
//! file that names `[os] user_area` itself keeps its storage there. `emu-xy run` reads the key
//! only when the board file has it.

use std::path::{Path, PathBuf};

use devices::rsi::CardStore;
use images::card::{self, CardError, CardRead, Listing, Volume};
use images::emmc::{EmmcImage, Partition};

/// What the window asks about the storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageCommand {
    /// List both volumes; sent back when they changed since the last listing, or always with
    /// `force` (the first listing, and Look again).
    List { force: bool },
    /// Copy entries (volume, path) to the host folder `dest`, folders whole.
    Export {
        items: Vec<(Volume, String)>,
        dest: PathBuf,
    },
    /// Add host files and folders into folder `dir` of `volume`; the machine stops until it is
    /// restarted.
    Add {
        volume: Volume,
        dir: String,
        sources: Vec<PathBuf>,
    },
    /// Delete entries (volume, path); the machine stops until it is restarted.
    Delete { items: Vec<(Volume, String)> },
    /// Make these changes in order, all of them or, if one fails, none; the machine stops until
    /// it is restarted.
    Edit(Vec<Edit>),
    /// Delete the storage file (the factory card at the next restart); the machine stops.
    Reset,
}

/// A place on the storage: the volume and the path from its root (`a/b/c`).
pub type Entry = (Volume, String);

/// One change of a [`StorageCommand::Edit`]. The new path is always given whole, so the window
/// decides every name and the emulator does exactly that; its folder must be there. `over`:
/// what is at the new path is replaced (a folder takes the new one's files in among its own);
/// without it a taken path fails the whole edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    NewFolder(Entry),
    /// A host file, or a folder with everything in it, to a path.
    Add {
        source: PathBuf,
        to: Entry,
        over: bool,
    },
    /// A rename, or a move to another folder: in place on one volume, a copy and a deletion
    /// between the two.
    Move {
        from: Entry,
        to: Entry,
        over: bool,
    },
    Copy {
        from: Entry,
        to: Entry,
        over: bool,
    },
}

impl StorageCommand {
    /// Whether it changes the storage (and so stops the machine) by [`edit`].
    pub fn is_edit(&self) -> bool {
        matches!(
            self,
            StorageCommand::Add { .. } | StorageCommand::Delete { .. } | StorageCommand::Edit(_)
        )
    }
}

/// One volume as listed, or why it could not be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeListing {
    pub volume: Volume,
    pub listing: Result<Listing, String>,
}

/// Both volumes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StorageListing {
    pub volumes: Vec<VolumeListing>,
    /// The storage file and whether it exists (`None`: this machine keeps no storage file:
    /// a board restored from a snapshot, or the fake).
    pub stored: Option<(PathBuf, bool)>,
    /// The storage was changed and the machine is stopped until it is restarted (restarted
    /// on the changed storage); the volumes are the changed ones.
    pub changed: bool,
}

/// What the machine stops with after a storage edit, until it is restarted.
pub const STOPPED: &str = "storage changed; restart the unit to use it (Storage tab)";

/// What a [`StorageCommand`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageOutcome {
    pub listing: Option<StorageListing>,
    pub message: Option<String>,
    /// The storage changed: stop the machine until it is restarted.
    pub stop: bool,
}

/// The live card's user area, read-only.
pub struct LiveCard<'a>(pub &'a CardStore);

impl CardRead for LiveCard<'_> {
    fn read(&self, lba: u64, buf: &mut [u8]) {
        self.0.read(Partition::User, lba, buf)
    }
}

/// Both volumes of `card`.
pub fn list_all(card: &dyn CardRead) -> Vec<VolumeListing> {
    Volume::ALL
        .into_iter()
        .map(|v| VolumeListing {
            volume: v,
            listing: card::list(card, v).map_err(|e| e.0),
        })
        .collect()
}

/// A short fingerprint of a listing, to send one only when it changed.
pub fn fingerprint(v: &[VolumeListing]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for &x in b {
            h = (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3);
        }
    };
    for vl in v {
        eat(vl.volume.name().as_bytes());
        match &vl.listing {
            Err(e) => eat(e.as_bytes()),
            Ok(l) => {
                eat(&l.free.to_le_bytes());
                for n in &l.nodes {
                    eat(&n.parent.to_le_bytes());
                    eat(n.name.as_bytes());
                    eat(&n.size.to_le_bytes());
                    eat(&n.mtime.to_le_bytes());
                    eat(&[n.kind as u8]);
                }
            }
        }
    }
    h
}

/// The directory the storage files go in: `storage/` beside the key map
/// (`crate::keymap::user_map_path`).
pub fn storage_dir() -> Option<PathBuf> {
    Some(crate::keymap::user_map_path()?.parent()?.join("storage"))
}

/// The storage file for the board file at `board` in `dir`: `<hash of the path>.emmc`.
pub fn storage_file(dir: &Path, board: &Path) -> PathBuf {
    let p = std::fs::canonicalize(board).unwrap_or_else(|_| board.to_path_buf());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in p.to_string_lossy().as_bytes() {
        h = (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3);
    }
    dir.join(format!("board-{h:016x}.emmc"))
}

/// The storage file of `file` (the board file at `board`): the one it names in
/// `[os] user_area`, else [`storage_file`] in `dir`, which becomes `[os] user_area` once it
/// exists (until then the board file is left as it is, so nothing about the run changes).
/// `None` for a board without `[os]` or one that starts from a snapshot (`[os] restore`: the
/// snapshot carries its card).
pub fn apply(file: &mut board::BoardFile, board: &Path, dir: Option<&Path>) -> Option<PathBuf> {
    let os = file.os.as_mut()?;
    if os.restore.is_some() {
        return None;
    }
    if let Some(p) = &os.user_area {
        return Some(p.clone());
    }
    let p = storage_file(dir?, board);
    if p.is_file() {
        os.user_area = Some(p.clone());
    }
    Some(p)
}

/// Write `card`'s user area to `path` as a container (written beside it and renamed, so a
/// reader never sees half a file), and `path` with `.txt` naming the board.
pub fn save_user_area(card: &EmmcImage, path: &Path, board: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut ua = EmmcImage::new(card.geometry);
    ua.set_partition(Partition::User, card.partition(Partition::User).clone());
    let tmp = path.with_extension("emmc.tmp");
    ua.write_to(&tmp)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::rename(&tmp, path)?;
    let note = format!(
        "# emu-xy: the emulated unit's storage (yaffs2 and FAT volumes) for this board file;\n\
         # the window writes it when files are added or deleted, and deletes it at\n\
         # \"Reset storage to factory\".\nboard = {board}\n"
    );
    std::fs::write(path.with_extension("txt"), note)
}

/// Remove the storage file at `path` (and its note); whether there was one.
pub fn reset(path: &Path) -> std::io::Result<bool> {
    let _ = std::fs::remove_file(path.with_extension("txt"));
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// A size for a message: `12 KB`, `3.4 MB`.
pub fn size_text(n: u64) -> String {
    match n {
        0..1_000 => format!("{n} B"),
        1_000..1_000_000 => format!("{} KB", n.div_ceil(1_000)),
        1_000_000..1_000_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}

/// Now, seconds since 1970 (the stamp on added folders that carry none of their own; the
/// guest sees it only in what the user added).
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The edit `cmd` asks for (an add or a delete) applied to `img` (a copy of the card); what to
/// say. Host files are read here.
pub fn edit(img: &mut EmmcImage, cmd: &StorageCommand) -> Result<String, String> {
    let now = now_unix();
    match cmd {
        StorageCommand::Add {
            volume,
            dir,
            sources,
        } => {
            let items = sources
                .iter()
                .map(|p| card::Item::from_host(p))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.0)?;
            let s = card::add(img, *volume, dir, &items, now).map_err(|e| e.0)?;
            let mut m = format!(
                "storage: added {} file{} ({}) to {}:/{}",
                s.files,
                if s.files == 1 { "" } else { "s" },
                size_text(s.bytes),
                volume.name(),
                dir
            );
            if s.replaced > 0 {
                m += &format!(", {} replaced", s.replaced);
            }
            Ok(m)
        }
        StorageCommand::Delete { items } => {
            let mut n = 0;
            for v in Volume::ALL {
                let paths: Vec<String> = items
                    .iter()
                    .filter(|(iv, _)| *iv == v)
                    .map(|(_, p)| p.clone())
                    .collect();
                if !paths.is_empty() {
                    card::delete(img, v, &paths, now).map_err(|e| e.0)?;
                    n += paths.len();
                }
            }
            Ok(format!(
                "storage: deleted {n} entr{}",
                if n == 1 { "y" } else { "ies" }
            ))
        }
        StorageCommand::Edit(edits) => {
            let mut e = card::Editor::new(img, now);
            for x in edits {
                one_edit(&mut e, x).map_err(|e| e.0)?;
            }
            e.finish();
            Ok(format!("storage: {}", edits_text(edits)))
        }
        _ => Err("not an edit".into()),
    }
}

fn one_edit(e: &mut card::Editor, x: &Edit) -> Result<(), CardError> {
    /// `it` at `to`.
    fn put(
        e: &mut card::Editor,
        mut it: card::Item,
        (v, path): &Entry,
        over: bool,
    ) -> Result<(), CardError> {
        let (dir, name) = card::split_path(path);
        if !over && e.kind(*v, path)?.is_some() {
            return Err(CardError(format!("{path}: already there")));
        }
        it.name = name.to_string();
        e.put(*v, dir, &it).map(|_| ())
    }
    match x {
        Edit::NewFolder((v, path)) => e.mkdir(*v, path),
        Edit::Add { source, to, over } => put(e, card::Item::from_host(source)?, to, *over),
        Edit::Copy { from, to, over } => {
            let it = e.read(from.0, &from.1)?;
            put(e, it, to, *over)
        }
        Edit::Move { from, to, over } if from.0 == to.0 => {
            if *over {
                e.rename_over(from.0, &from.1, &to.1).map(|_| ())
            } else {
                e.rename(from.0, &from.1, &to.1)
            }
        }
        Edit::Move { from, to, over } => {
            if e.has_links(from.0, &from.1)? {
                return Err(CardError(format!(
                    "{}: links can't leave the system files",
                    from.1
                )));
            }
            let it = e.read(from.0, &from.1)?;
            put(e, it, to, *over)?;
            e.delete(from.0, &from.1).map(|_| ())
        }
    }
}

/// What `edits` did, for the status bar: `added 2, moved 1`.
fn edits_text(edits: &[Edit]) -> String {
    let name = |p: &Entry| card::split_path(&p.1).1.to_string();
    if let [x] = edits {
        return match x {
            Edit::NewFolder(to) => format!("made the folder {}", name(to)),
            Edit::Add { to, .. } => format!("added {}", name(to)),
            Edit::Copy { to, .. } => format!("copied {}", name(to)),
            Edit::Move { from, to, .. } if name(from) == name(to) => format!("moved {}", name(to)),
            Edit::Move { from, to, .. } => format!("renamed {} to {}", name(from), name(to)),
        };
    }
    let count = |f: fn(&Edit) -> bool| edits.iter().filter(|x| f(x)).count();
    [
        (count(|x| matches!(x, Edit::NewFolder(_))), "folders made"),
        (count(|x| matches!(x, Edit::Add { .. })), "added"),
        (count(|x| matches!(x, Edit::Copy { .. })), "copied"),
        (count(|x| matches!(x, Edit::Move { .. })), "moved"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_storage_file_is_per_board_and_set_only_when_free_to() {
        let dir = Path::new("/tmp/emu-xy-storage-test");
        let a = storage_file(dir, Path::new("/x/a.toml"));
        let b = storage_file(dir, Path::new("/x/b.toml"));
        assert_ne!(a, b);
        assert_eq!(a, storage_file(dir, Path::new("/x/a.toml")));
        assert!(a.starts_with(dir));
        let mut f = board::BoardFile::default();
        assert_eq!(
            apply(&mut f, Path::new("/x/a.toml"), Some(dir)),
            None,
            "no [os]"
        );
        f.os = Some(Default::default());
        assert_eq!(
            apply(&mut f, Path::new("/x/a.toml"), Some(dir)),
            Some(a.clone())
        );
        assert_eq!(
            f.os.as_ref().unwrap().user_area,
            None,
            "no file yet: as it was"
        );
        // the board file's own wins
        let own = PathBuf::from("/y/own.emmc");
        f.os.as_mut().unwrap().user_area = Some(own.clone());
        assert_eq!(apply(&mut f, Path::new("/x/a.toml"), Some(dir)), Some(own));
        // a snapshot carries its card
        let mut g = board::BoardFile {
            os: Some(board::os::OsSection {
                restore: Some("s.snap".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(apply(&mut g, Path::new("/x/a.toml"), Some(dir)), None);
        assert_eq!(g.os.unwrap().user_area, None);
    }

    #[test]
    fn sizes_read_as_a_person_would() {
        assert_eq!(size_text(5), "5 B");
        assert_eq!(size_text(1500), "2 KB");
        assert_eq!(size_text(3_400_000), "3.4 MB");
        assert_eq!(size_text(2_500_000_000), "2.50 GB");
    }
}
