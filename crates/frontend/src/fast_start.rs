//! Fast start (`docs/frontend.md` "Fast start"): the window boots once, writes a board
//! snapshot (`board::os_snap`) at the OS's main screen, and starts from it the next time the
//! same build runs the same board file on the same images.
//!
//! This module is the policy, without a board: the file's name (every input that shapes the
//! state at the mark is in it), restoring with the refusal path (a file that does not restore is
//! deleted, and the board boots from reset and writes it again), the save decision (only a run
//! from reset that nothing has touched yet) and the write (a temporary file renamed into place,
//! so an interrupted write never leaves a truncated snapshot). [`crate::os::OsPlatform`] applies
//! it.

use board::os_snap::{fnv64, Header, FNV0};
use board::BoardFile;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The default mark, guest ms (`[os] fast_start_ms`). Observed on the timed tier (the window's
/// default): from reset the OS draws its main screen (the sample page of the factory content)
/// between 4860 and 5420 ms, redraws once at 7891 ms and changes no pixel from then to 14 s.
/// (Untimed, the main screen was up by 3493 ms, and the mark was 3600 ms.)
pub const DEFAULT_MARK_MS: u64 = 10_000;

/// What the window does with the fast-start file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Restore it when there is one; else boot from reset and write it at the mark.
    On,
    /// Ignore it, boot from reset and write it again at the mark (`--boot-from-reset`).
    BootFromReset,
}

/// Where and when: the window's settings for one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastStart {
    /// The directory the files go in (the code cache's: derived from the images, never in the
    /// repository).
    pub dir: PathBuf,
    /// The mark, guest ns.
    pub mark_ns: u64,
    /// Restore or rewrite.
    pub mode: Mode,
}

impl FastStart {
    /// The settings for `file`: its `[os] fast_start_ms` (default [`DEFAULT_MARK_MS`]), files in
    /// `dir`.
    pub fn new(file: &BoardFile, dir: PathBuf, mode: Mode) -> FastStart {
        let ms = file
            .os
            .as_ref()
            .and_then(|o| o.fast_start_ms)
            .unwrap_or(DEFAULT_MARK_MS);
        FastStart {
            dir,
            mark_ns: ms.saturating_mul(1_000_000),
            mode,
        }
    }

    /// The fast-start file of a board with snapshot ident `ident` (`OsBoard::snapshot_ident`:
    /// what restore checks) built from `file` by this build.
    pub fn path(&self, ident: (u64, u64), file: &BoardFile) -> PathBuf {
        self.dir
            .join(file_name(ident, host_hash(file, self.mark_ns, build_id())))
    }
}

/// `fast-start-CONFIG-IMAGES-HOST.snap`: the header's two hashes and [`host_hash`].
pub fn file_name(ident: (u64, u64), host: u64) -> String {
    format!(
        "fast-start-{:016x}-{:016x}-{host:016x}.snap",
        ident.0, ident.1
    )
}

/// What shapes the state at the mark beyond the header's hashes: the board file as the window
/// built it (after `--usb-midi` and `--usb-audio` changed it; `[cpu] tier` is not in the config
/// hash), the contents of its `[io] adc_wav`, the mark, and the build. Any change boots once.
pub fn host_hash(file: &BoardFile, mark_ns: u64, build: u64) -> u64 {
    let text = format!("{file:?}");
    let h = fnv64(FNV0, text.as_bytes());
    // a file that cannot be read fails the board's build, so what it hashes as does not matter
    let wav = file.io.adc_wav.as_ref().and_then(|p| std::fs::read(p).ok());
    let h = wav.map_or(h, |b| fnv64(h, &b));
    let h = fnv64(h, &mark_ns.to_le_bytes());
    fnv64(h, &build.to_le_bytes())
}

/// This build: the running executable's length and modification time. A file written by
/// another build would restore a state its device models reached, which a boot of this build
/// might not reach (assumed: a rebuild that changes any code relinks the binary).
pub fn build_id() -> u64 {
    let meta = std::env::current_exe().and_then(std::fs::metadata);
    match meta {
        Ok(m) => {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            fnv64(fnv64(FNV0, &m.len().to_le_bytes()), &t.to_le_bytes())
        }
        Err(_) => 0,
    }
}

/// What [`try_restore`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restored {
    /// No file: boot from reset.
    Missing,
    /// Restored; the log line.
    Done(String),
    /// The file did not restore and was deleted; the log line. The board may be half restored:
    /// build it again and boot from reset.
    Refused(String),
}

/// Restore `path` with `restore` (`OsBoard::restore_file`) if it exists; delete it if it does
/// not restore.
pub fn try_restore(path: &Path, restore: impl FnOnce(&Path) -> Result<Header, String>) -> Restored {
    if !path.is_file() {
        return Restored::Missing;
    }
    let t0 = Instant::now();
    match restore(path) {
        Ok(_) => Restored::Done(format!(
            "fast start: restored {} ({} ms)",
            path.display(),
            t0.elapsed().as_millis()
        )),
        Err(e) => {
            // `restore_file`'s errors start with the path; say it once
            let why = e
                .strip_prefix(&format!("{}: ", path.display()))
                .unwrap_or(&e)
                .to_string();
            let removed = match std::fs::remove_file(path) {
                Ok(()) => String::new(),
                Err(r) => format!(" (and it could not be deleted: {r})"),
            };
            Restored::Refused(format!(
                "fast start: {} refused: {why}, booting from reset{removed}",
                path.display()
            ))
        }
    }
}

/// Whether a run from reset that has reached `now_ns` writes its file now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Save {
    /// Not at the mark yet.
    NotYet,
    /// At the first boundary at or after the mark, untouched: write it.
    Write,
    /// At the mark, but not the pristine main screen; the log line.
    Skip(String),
}

/// The save decision at a step boundary: `touched` names what reached the guest before the
/// mark (inputs, USB MIDI, a snapshot load, a replay), if anything did.
pub fn save_decision(now_ns: u64, mark_ns: u64, touched: Option<&str>) -> Save {
    if now_ns < mark_ns {
        return Save::NotYet;
    }
    match touched {
        None => Save::Write,
        Some(what) => Save::Skip(format!(
            "fast start: not saved: {what} reached the board before {} ms, so this is not the \
             pristine main screen",
            mark_ns / 1_000_000
        )),
    }
}

/// Write the file through `write` (`OsBoard::snapshot_file`) to a temporary name beside it,
/// then rename it into place; returns the log line.
pub fn write(
    path: &Path,
    write: impl FnOnce(&Path) -> Result<Header, String>,
) -> Result<String, String> {
    let t0 = Instant::now();
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = path.with_extension(format!("snap.tmp{}", std::process::id()));
    let h = write(&tmp).and_then(|h| {
        std::fs::rename(&tmp, path)
            .map(|()| h)
            .map_err(|e| format!("{}: {e}", path.display()))
    });
    match h {
        Ok(h) => Ok(format!(
            "fast start: saved {} at {:.3} s guest ({} ms)",
            path.display(),
            h.now_ns as f64 / 1e9,
            t0.elapsed().as_millis()
        )),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("fast start: not saved: {e}"))
        }
    }
}

/// How close to the mark (guest ns) the window's start-up card names the save rather than the
/// boot: the save runs inside the slice that crosses the mark, so the last snapshot published
/// before it is within one publish interval of guest time of it (16 ms wall at a few times real
/// time).
pub const SAVE_LEAD_NS: u64 = 100_000_000;

/// The start-up phase of a run from reset that writes the fast-start file at `mark_ns`, at guest
/// time `now_ns` (the window's start-up card, `crate::gui::startup`): booting to the mark, with
/// the guest time's fraction of it, then saving; `None` once the run was touched (it will not
/// save) or is past the mark.
pub fn boot_phase(
    now_ns: u64,
    mark_ns: u64,
    touched: Option<&str>,
) -> Option<crate::runner::Startup> {
    use crate::runner::Startup;
    if touched.is_some() || mark_ns == 0 || now_ns > mark_ns.saturating_add(SAVE_LEAD_NS) {
        return None;
    }
    if now_ns.saturating_add(SAVE_LEAD_NS) >= mark_ns {
        return Some(Startup::new("Saving the fast-start snapshot", "").at(1.0));
    }
    Some(
        Startup::new(
            "Booting to the fast-start mark",
            format!(
                "{:.1} of {:.1} s guest time; the snapshot saved there makes the next start fast",
                now_ns as f64 / 1e9,
                mark_ns as f64 / 1e9
            ),
        )
        .at(now_ns as f64 / mark_ns as f64),
    )
}

/// Delete the other fast-start files of `path`'s board configuration (the same config hash in
/// the name: an older build, other images, another tier), so the directory keeps one file per
/// configuration and a rebuild or a firmware change replaces it. Returns how many went.
pub fn prune(path: &Path) -> usize {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return 0;
    };
    let name = name.to_string_lossy();
    // `fast-start-` and the config hash with its dash
    let Some(prefix) = name.get(..28) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n != name && n.starts_with(prefix) && n.ends_with(".snap")
        })
        .filter(|e| std::fs::remove_file(e.path()).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_phase_counts_guest_time_to_the_mark_then_names_the_save() {
        let mark = 3_600_000_000;
        let b = boot_phase(1_800_000_000, mark, None).unwrap();
        assert_eq!(b.phase, "Booting to the fast-start mark");
        assert_eq!(b.progress, Some(0.5));
        assert!(b.detail.starts_with("1.8 of 3.6 s"), "{}", b.detail);
        let s = boot_phase(mark - SAVE_LEAD_NS / 2, mark, None).unwrap();
        assert_eq!(s.phase, "Saving the fast-start snapshot");
        assert_eq!(boot_phase(1_000, mark, Some("an input")), None, "touched");
        assert_eq!(boot_phase(mark + 2 * SAVE_LEAD_NS, mark, None), None);
    }

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("emu-xy-fast-start-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    fn header(now_ns: u64) -> Header {
        Header {
            version: 1,
            config: 1,
            images: 2,
            now_ns,
            sent: 0,
        }
    }

    #[test]
    fn the_name_carries_both_header_hashes_and_the_host_hash() {
        let n = file_name((0x1234, 0xabcd), 0x77);
        assert_eq!(
            n,
            "fast-start-0000000000001234-000000000000abcd-0000000000000077.snap"
        );
        assert_ne!(n, file_name((0x1235, 0xabcd), 0x77), "config");
        assert_ne!(n, file_name((0x1234, 0xabce), 0x77), "images");
        assert_ne!(n, file_name((0x1234, 0xabcd), 0x78), "host");
    }

    #[test]
    fn the_host_hash_sees_the_board_file_the_tier_the_mark_and_the_build() {
        let base = BoardFile::parse(
            "[cpu]\ntier = \"translator\"\n[os]\nos = \"a.ldr\"\n",
            Path::new("/"),
        )
        .unwrap();
        let h = host_hash(&base, 3_600_000_000, 1);
        assert_eq!(h, host_hash(&base.clone(), 3_600_000_000, 1), "stable");
        let interp = BoardFile::parse(
            "[cpu]\ntier = \"interp\"\n[os]\nos = \"a.ldr\"\n",
            Path::new("/"),
        )
        .unwrap();
        assert_ne!(h, host_hash(&interp, 3_600_000_000, 1), "tier");
        let mut usb = base.clone();
        crate::os::with_usb_host(&mut usb);
        assert_ne!(h, host_hash(&usb, 3_600_000_000, 1), "--usb-midi");
        let mut audio = base.clone();
        crate::os::with_usb_audio(&mut audio);
        assert_ne!(
            host_hash(&usb, 3_600_000_000, 1),
            host_hash(&audio, 3_600_000_000, 1),
            "--usb-audio"
        );
        let p = std::env::temp_dir().join(format!("emu-xy-adc-{}.wav", std::process::id()));
        let mut adc = base.clone();
        adc.io.adc_wav = Some(p.clone());
        std::fs::write(&p, b"one").unwrap();
        let one = host_hash(&adc, 3_600_000_000, 1);
        std::fs::write(&p, b"two").unwrap();
        assert_ne!(one, host_hash(&adc, 3_600_000_000, 1), "the wav's contents");
        std::fs::remove_file(&p).ok();
        assert_ne!(h, host_hash(&base, 3_700_000_000, 1), "mark");
        assert_ne!(h, host_hash(&base, 3_600_000_000, 2), "build");
    }

    #[test]
    fn the_mark_comes_from_the_board_file_or_the_default() {
        let f = BoardFile::parse("[os]\nos = \"a.ldr\"\n", Path::new("/")).unwrap();
        let fs = FastStart::new(&f, "/c".into(), Mode::On);
        assert_eq!(fs.mark_ns, DEFAULT_MARK_MS * 1_000_000);
        let g = BoardFile::parse(
            "[os]\nos = \"a.ldr\"\nfast_start_ms = 250\n",
            Path::new("/"),
        )
        .unwrap();
        let fs = FastStart::new(&g, "/c".into(), Mode::On);
        assert_eq!(fs.mark_ns, 250_000_000);
        let p = fs.path((1, 2), &g);
        assert_eq!(p.parent(), Some(Path::new("/c")));
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("fast-start-0000000000000001-0000000000000002-"));
        assert_eq!(p, fs.path((1, 2), &g), "the same build names the same file");
    }

    #[test]
    fn a_missing_file_boots_from_reset_without_calling_restore() {
        let d = dir("missing");
        let r = try_restore(&d.join("none.snap"), |_| panic!("no file to restore"));
        assert_eq!(r, Restored::Missing);
    }

    #[test]
    fn a_file_that_restores_is_kept_and_logged() {
        let d = dir("ok");
        let p = d.join("f.snap");
        std::fs::write(&p, b"x").unwrap();
        match try_restore(&p, |_| Ok(header(3_600_000_000))) {
            Restored::Done(line) => {
                assert!(line.starts_with("fast start: restored "), "{line}");
                assert!(line.ends_with(" ms)"), "{line}");
            }
            r => panic!("{r:?}"),
        }
        assert!(p.is_file());
    }

    #[test]
    fn a_refused_file_is_deleted_and_the_reason_logged_once() {
        let d = dir("refused");
        let p = d.join("f.snap");
        std::fs::write(&p, b"x").unwrap();
        let shown = p.display().to_string();
        let r = try_restore(&p, |q| {
            Err(format!(
                "{}: snapshot taken with other images (1, this board 2)",
                q.display()
            ))
        });
        assert_eq!(
            r,
            Restored::Refused(format!(
                "fast start: {shown} refused: snapshot taken with other images (1, this board \
                 2), booting from reset"
            ))
        );
        assert!(!p.exists(), "the stale file is deleted");
    }

    #[test]
    fn the_save_waits_for_the_mark_and_skips_a_touched_run() {
        assert_eq!(
            save_decision(3_599_000_000, 3_600_000_000, None),
            Save::NotYet
        );
        assert_eq!(
            save_decision(3_600_000_000, 3_600_000_000, None),
            Save::Write
        );
        assert_eq!(
            save_decision(3_601_000_000, 3_600_000_000, None),
            Save::Write
        );
        match save_decision(3_600_000_000, 3_600_000_000, Some("an input")) {
            Save::Skip(line) => assert!(
                line.starts_with(
                    "fast start: not saved: an input reached the board before 3600 ms"
                ),
                "{line}"
            ),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn a_write_lands_whole_or_not_at_all() {
        let d = dir("write");
        let p = d.join("sub").join("f.snap");
        let line = write(&p, |tmp| {
            assert_ne!(tmp, p.as_path(), "written beside it first");
            std::fs::write(tmp, b"snapshot").unwrap();
            Ok(header(3_600_600_000))
        })
        .expect("written");
        assert_eq!(std::fs::read(&p).unwrap(), b"snapshot");
        assert!(line.contains("at 3.601 s guest"), "{line}");
        let q = d.join("g.snap");
        let e = write(&q, |tmp| {
            std::fs::write(tmp, b"half").unwrap();
            Err("disk full".into())
        })
        .expect_err("failed");
        assert_eq!(e, "fast start: not saved: disk full");
        assert!(!q.exists());
        let left: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n.to_string_lossy().contains(".tmp"))
            .collect();
        assert!(left.is_empty(), "no temporary file left: {left:?}");
    }

    #[test]
    fn a_save_replaces_the_files_of_its_configuration_only() {
        let d = dir("prune");
        let mine = d.join(file_name((1, 2), 3));
        let older_build = d.join(file_name((1, 2), 4));
        let other_images = d.join(file_name((1, 5), 3));
        let other_config = d.join(file_name((6, 2), 3));
        let cache = d.join("master-0123.ccache");
        for p in [&mine, &older_build, &other_images, &other_config, &cache] {
            std::fs::write(p, b"x").unwrap();
        }
        assert_eq!(prune(&mine), 2);
        assert!(mine.is_file() && other_config.is_file() && cache.is_file());
        assert!(!older_build.exists() && !other_images.exists());
    }
}
