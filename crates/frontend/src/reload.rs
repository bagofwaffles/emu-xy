//! `--watch-images` (`docs/frontend.md`, "Reload and reboot"): a helper thread that polls the
//! modification times of the files a board file names and asks the emulation thread for a
//! [`Command::Reload`] when one has changed and settled.
//!
//! Watched: the board file itself, `[images] flash` or `bootloader`, `[os] os` (the OS `.ldr`), `[os] emmc`,
//! `[names] elf` (the ELF files whose symbols the debugger shows) and `[names] rom`. Not the
//! factory content directory (`[os] content`, many files) and not the function tables. A change
//! is a different modification time or size, or a file appearing or going; it is acted on once
//! the files have stayed as they are for one more poll, so a build that writes a file in pieces
//! (or deletes then writes it) reloads once, on the finished file. While a watched file is
//! missing nothing is reloaded. After a reload the list is read again from the board file (it
//! may name other files now).
//!
//! The emulator never writes these files (an eMMC image is written only by `emu-xy run --out`),
//! so its own run cannot trigger a reload. Nothing of this runs without the option.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use board::BoardFile;

use crate::runner::Command;

/// How often the files are polled (about twice a second).
pub const EVERY: Duration = Duration::from_millis(500);

/// The files `file` names that a reload re-reads, the board file `board` first.
pub fn watched_files(board: &Path, file: &BoardFile) -> Vec<PathBuf> {
    let mut v = vec![board.to_path_buf()];
    v.extend(file.boot().path());
    if let Some(os) = &file.os {
        v.extend(os.os.clone());
        v.extend(os.emmc.clone());
    }
    v.extend(file.elf.iter().cloned());
    v.extend(file.rom.clone());
    v.dedup();
    v
}

/// What a poll sees of a file: its modification time and size, `None` when it is not there.
pub type Stamp = Option<(SystemTime, u64)>;

fn stamp(p: &Path) -> Stamp {
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The polling state: the files, what the last poll saw, and whether a change waits to settle.
#[derive(Debug)]
pub struct Watch {
    files: Vec<PathBuf>,
    seen: Vec<Stamp>,
    changed: Vec<PathBuf>,
}

impl Watch {
    /// Watch `files` from how they are now.
    pub fn new(files: Vec<PathBuf>) -> Watch {
        let seen = files.iter().map(|p| stamp(p)).collect();
        Watch {
            files,
            seen,
            changed: Vec::new(),
        }
    }

    /// The files watched.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// One poll: the files that changed, once they have settled (unchanged since the last poll,
    /// every one present); empty otherwise.
    pub fn poll(&mut self) -> Vec<PathBuf> {
        let now: Vec<Stamp> = self.files.iter().map(|p| stamp(p)).collect();
        if now != self.seen {
            for (i, p) in self.files.iter().enumerate() {
                if now[i] != self.seen[i] && !self.changed.contains(p) {
                    self.changed.push(p.clone());
                }
            }
            self.seen = now;
            return Vec::new();
        }
        if self.changed.is_empty() || now.iter().any(Option::is_none) {
            return Vec::new();
        }
        std::mem::take(&mut self.changed)
    }
}

/// Start the watcher for the board file at `board`, its boot source replaced by `boot` (the
/// window's `--flash` / `--bootloader`): every [`EVERY`] it polls, and on a settled change
/// sends [`Command::Reload`] through `send` (and reads the list again); it ends when `send` says
/// the emulator is gone.
pub fn spawn_watcher(
    board: PathBuf,
    boot: Option<board::boot::BootSource>,
    send: impl Fn(Command) -> bool + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let list = move |board: &Path| match crate::os::load_board_file(board) {
        Ok(mut f) => {
            if let Some(b) = &boot {
                f.set_boot(b.clone());
            }
            watched_files(board, &f)
        }
        Err(e) => {
            eprintln!("emu-xy-gui: --watch-images: {e}; watching the board file only");
            vec![board.to_path_buf()]
        }
    };
    let mut w = Watch::new(list(&board));
    eprintln!(
        "emu-xy-gui: --watch-images: watching {}",
        w.files()
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    std::thread::Builder::new()
        .name("emu-xy watch images".into())
        .spawn(move || loop {
            std::thread::sleep(EVERY);
            let changed = w.poll();
            if changed.is_empty() {
                continue;
            }
            let names: Vec<String> = changed.iter().map(|p| p.display().to_string()).collect();
            eprintln!(
                "emu-xy-gui: --watch-images: {} changed: reloading",
                names.join(", ")
            );
            if !send(Command::Reload) {
                return;
            }
            w = Watch::new(list(&board));
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_reloads_once_it_has_settled() {
        let dir = std::env::temp_dir().join(format!("emu-xy-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.bin"), dir.join("b.ldr"));
        std::fs::write(&a, b"one").unwrap();
        std::fs::write(&b, b"two").unwrap();
        let mut w = Watch::new(vec![a.clone(), b.clone()]);
        assert!(w.poll().is_empty(), "nothing changed");
        // a different size (the time may not move within the file system's resolution)
        std::fs::write(&b, b"two, rebuilt").unwrap();
        assert!(
            w.poll().is_empty(),
            "changed: wait one poll for it to settle"
        );
        assert_eq!(w.poll(), std::slice::from_ref(&b), "settled: reload");
        assert!(w.poll().is_empty(), "once");
        // deleted and written again in pieces: nothing while it is missing or moving
        std::fs::remove_file(&a).unwrap();
        assert!(w.poll().is_empty());
        assert!(w.poll().is_empty(), "missing: no reload");
        std::fs::write(&a, b"o").unwrap();
        assert!(w.poll().is_empty());
        std::fs::write(&a, b"one, rebuilt").unwrap();
        assert!(w.poll().is_empty());
        assert_eq!(w.poll(), std::slice::from_ref(&a));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_board_files_images_are_watched() {
        let file = BoardFile {
            flash: Some("f.bin".into()),
            elf: vec!["a.elf".into()],
            os: Some(board::os::OsSection {
                os: Some("os.ldr".into()),
                emmc: Some("card.emmc".into()),
                content: Some("content".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = watched_files(Path::new("b.toml"), &file);
        let v: Vec<&str> = v.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(v, ["b.toml", "f.bin", "os.ldr", "card.emmc", "a.elf"]);
        let file = BoardFile {
            bootloader: Some("bl.ldr".into()),
            ..Default::default()
        };
        assert_eq!(
            watched_files(Path::new("b.toml"), &file),
            [Path::new("b.toml"), Path::new("bl.ldr")]
        );
    }
}
