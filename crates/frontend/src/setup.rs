//! The window's Settings tab (`docs/frontend.md`, "Settings"): the firmware the window runs and
//! the bootloader it boots, kept in `setup.txt` in the per-user folder
//! (`board::boot::config_dir`). Without `--board` the window runs the board file it writes from
//! them, `board.toml` beside it ([`Setup::write_board`]).
//!
//! - **Firmware:** a firmware folder (`blackfin/bin/os.ldr`, `blackfin/content/`, optionally
//!   `blackfin/bin/bootloader.ldr` and `firmware.version`) imported, that is copied, into
//!   `firmware/<version>/` ([`import_firmware`]), so the run does not depend on where it came
//!   from. The last one imported is the one run.
//! - **Bootloader** ([`BootChoice`]): the downloaded waffle-boot (the default), the firmware's
//!   own `bootloader.ldr`, a bootloader file, or a unit's SPI flash image.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use board::boot::BootSource;

/// The setup file's name in the per-user folder.
pub const SETUP_FILE: &str = "setup.txt";
/// The board file the window writes from the setup.
pub const BOARD_FILE: &str = "board.toml";

/// What the master boots, as the Settings tab offers it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BootChoice {
    /// The downloaded waffle-boot (`board::boot::installed`).
    #[default]
    WaffleBoot,
    /// The imported firmware's `blackfin/bin/bootloader.ldr`.
    Firmware,
    /// A bootloader LDR file.
    Bootloader(PathBuf),
    /// A unit's SPI flash image.
    Flash(PathBuf),
}

/// The Settings tab's choices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// The imported firmware's folder (`firmware/<version>`).
    pub firmware: Option<PathBuf>,
    pub boot: BootChoice,
    /// The last bootloader file and flash image chosen, kept while another choice is active so
    /// that switching back needs no new file dialog.
    pub bootloader_file: Option<PathBuf>,
    pub flash_file: Option<PathBuf>,
}

/// The OS image in a firmware folder.
pub fn os_ldr(fw: &Path) -> PathBuf {
    fw.join("blackfin/bin/os.ldr")
}

/// The bootloader in a firmware folder.
pub fn firmware_bootloader(fw: &Path) -> PathBuf {
    fw.join("blackfin/bin/bootloader.ldr")
}

/// A firmware folder's version: the first line of `firmware.version`, else of
/// `blackfin/bin/os.version` (up to a `+`, `@` or space), else `None`.
pub fn firmware_version(fw: &Path) -> Option<String> {
    ["firmware.version", "blackfin/bin/os.version"]
        .iter()
        .find_map(|f| std::fs::read_to_string(fw.join(f)).ok())
        .and_then(|t| {
            let v = t.lines().next()?.trim();
            let v = v.split(['+', '@', ' ']).next()?.trim();
            (!v.is_empty()).then(|| v.to_string())
        })
}

impl Setup {
    /// Read from the text of a setup file (unknown lines and bad values are skipped).
    pub fn parse(text: &str) -> Setup {
        let mut s = Setup::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim().trim_matches('"');
            let path = || (!v.is_empty()).then(|| PathBuf::from(v));
            match k.trim() {
                "firmware" => s.firmware = path(),
                "bootloader_file" => s.bootloader_file = path(),
                "flash_file" => s.flash_file = path(),
                "boot" => {
                    s.boot = match v {
                        "waffle-boot" => BootChoice::WaffleBoot,
                        "firmware" => BootChoice::Firmware,
                        _ => match v.split_once(':') {
                            Some(("bootloader", p)) => BootChoice::Bootloader(p.into()),
                            Some(("flash", p)) => BootChoice::Flash(p.into()),
                            _ => continue,
                        },
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// As a setup file.
    pub fn to_text(&self) -> String {
        let mut t = String::from("# emu-xy window setup (written by the Settings tab)\n");
        let boot = match &self.boot {
            BootChoice::WaffleBoot => "waffle-boot".to_string(),
            BootChoice::Firmware => "firmware".to_string(),
            BootChoice::Bootloader(p) => format!("bootloader:{}", p.display()),
            BootChoice::Flash(p) => format!("flash:{}", p.display()),
        };
        t.push_str(&format!("boot = \"{boot}\"\n"));
        for (k, v) in [
            ("firmware", &self.firmware),
            ("bootloader_file", &self.bootloader_file),
            ("flash_file", &self.flash_file),
        ] {
            if let Some(p) = v {
                t.push_str(&format!("{k} = \"{}\"\n", p.display()));
            }
        }
        t
    }

    /// Read from `dir`'s setup file; the defaults when there is none.
    pub fn load(dir: &Path) -> Setup {
        std::fs::read_to_string(dir.join(SETUP_FILE))
            .map(|t| Setup::parse(&t))
            .unwrap_or_default()
    }

    /// Write to `dir`'s setup file (through a temporary file renamed into place).
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        write_atomic(&dir.join(SETUP_FILE), self.to_text().as_bytes())
    }

    /// The boot source the choice names (`None`: the firmware's bootloader without a firmware).
    pub fn boot_source(&self) -> Option<BootSource> {
        Some(match &self.boot {
            BootChoice::WaffleBoot => BootSource::WaffleBoot,
            BootChoice::Firmware => {
                BootSource::Bootloader(firmware_bootloader(self.firmware.as_ref()?))
            }
            BootChoice::Bootloader(p) => BootSource::Bootloader(p.clone()),
            BootChoice::Flash(p) => BootSource::Flash(p.clone()),
        })
    }

    /// What is missing before the window can run the setup: `None` when nothing is.
    pub fn missing(&self) -> Option<String> {
        let Some(fw) = &self.firmware else {
            return Some("import a firmware folder".into());
        };
        if !os_ldr(fw).is_file() {
            return Some(format!(
                "the imported firmware has no {}; import it again",
                os_ldr(fw).display()
            ));
        }
        match self.boot_source() {
            Some(BootSource::WaffleBoot) if board::boot::installed().is_none() => {
                Some("download waffle-boot, or choose another bootloader".into())
            }
            Some(BootSource::Bootloader(p) | BootSource::Flash(p)) if !p.is_file() => {
                Some(format!("{} is not there; choose it again", p.display()))
            }
            None => Some("the firmware has no bootloader".into()),
            _ => None,
        }
    }

    /// The board file the setup makes: the firmware's OS and content, the boot source, the
    /// timed translator (`tier = "timed"`: the timing model's cycles) with its code cache in
    /// `dir`, and the window's run settings.
    pub fn board_text(&self, dir: &Path) -> Result<String, String> {
        if let Some(m) = self.missing() {
            return Err(m);
        }
        let fw = self.firmware.as_ref().ok_or("no firmware")?;
        let q = |p: &Path| format!("{:?}", p.display().to_string());
        let mut t = String::from(
            "# Written by emu-xy-gui's Settings tab from setup.txt; written again on Apply.\n",
        );
        match self.boot_source() {
            Some(BootSource::Flash(p)) => t.push_str(&format!("[images]\nflash = {}\n", q(&p))),
            Some(BootSource::Bootloader(p)) => {
                t.push_str(&format!("[images]\nbootloader = {}\n", q(&p)))
            }
            _ => {}
        }
        t.push_str(&format!(
            "[cpu]\ntier = \"timed\"\ncode_cache = {}\n[os]\nos = {}\n",
            q(&dir.join("code-cache")),
            q(&os_ldr(fw)),
        ));
        let content = fw.join("blackfin/content");
        if content.is_dir() {
            t.push_str(&format!("content = {}\n", q(&content)));
        }
        t.push_str("stall_ms = 100000\nfine_quantum_ns = 50\n");
        Ok(t)
    }

    /// Write [`Setup::board_text`] to `dir`'s board file; its path.
    pub fn write_board(&self, dir: &Path) -> Result<PathBuf, String> {
        let p = dir.join(BOARD_FILE);
        write_atomic(&p, self.board_text(dir)?.as_bytes())?;
        Ok(p)
    }
}

fn write_atomic(p: &Path, bytes: &[u8]) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let tmp = p.with_extension("part");
    std::fs::write(&tmp, bytes).map_err(err)?;
    std::fs::rename(&tmp, p).map_err(err)
}

/// The firmware root `picked` names: the folder itself when it holds `blackfin/bin/os.ldr`, or
/// its parent when `picked` is the `blackfin` folder.
pub fn firmware_root(picked: &Path) -> Result<PathBuf, String> {
    for r in [picked, picked.parent().unwrap_or(picked)] {
        if os_ldr(r).is_file() {
            return Ok(r.to_path_buf());
        }
    }
    Err(format!(
        "{}: not a firmware folder (no blackfin/bin/os.ldr in it)",
        picked.display()
    ))
}

/// Copy the firmware at `picked` ([`firmware_root`]) into `dest/firmware/<version>`: the
/// version files, `blackfin/bin/` and `blackfin/content/`. Written to a `.part` folder renamed
/// into place, replacing an older import of the same version. `progress` gets (files copied,
/// files in all). The imported folder.
pub fn import_firmware(
    picked: &Path,
    dest: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<PathBuf, String> {
    let root = firmware_root(picked)?;
    let version = firmware_version(&root).unwrap_or_else(|| "imported".into());
    let mut files = Vec::new();
    for f in ["firmware.version", "versions.txt"] {
        if root.join(f).is_file() {
            files.push(PathBuf::from(f));
        }
    }
    for d in ["blackfin/bin", "blackfin/content"] {
        list_files(&root, Path::new(d), &mut files)?;
    }
    let base = dest.join("firmware");
    let out = base.join(&version);
    let part = base.join(format!("{version}.part"));
    let _ = std::fs::remove_dir_all(&part);
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    for (k, rel) in files.iter().enumerate() {
        let to = part.join(rel);
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|e| err(d, e))?;
        }
        std::fs::copy(root.join(rel), &to).map_err(|e| err(&to, e))?;
        progress(k + 1, files.len());
    }
    let _ = std::fs::remove_dir_all(&out);
    std::fs::rename(&part, &out).map_err(|e| err(&out, e))?;
    Ok(out)
}

/// Every file under `root/rel`, as paths relative to `root` (nothing when it is missing).
fn list_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
        return Ok(());
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let r = rel.join(e.file_name());
        let ty = e.file_type().map_err(|x| format!("{}: {x}", r.display()))?;
        if ty.is_dir() {
            list_files(root, &r, out)?;
        } else if ty.is_file() {
            out.push(r);
        }
    }
    Ok(())
}

/// A firmware import on a helper thread ([`import_firmware`]); the window polls it.
#[derive(Clone, Debug, Default)]
pub struct Importer {
    state: Arc<Mutex<Import>>,
}

/// Where an import is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Import {
    #[default]
    Idle,
    /// Files copied of all.
    Busy(usize, usize),
    /// Finished, not yet taken.
    Done(Result<PathBuf, String>),
    /// Taken: the line to keep showing.
    Shown(Result<String, String>),
}

impl Importer {
    /// Import `picked` into `dest`, unless an import is running.
    pub fn start(&self, picked: PathBuf, dest: PathBuf) {
        let Ok(mut s) = self.state.lock() else { return };
        if matches!(*s, Import::Busy(..)) {
            return;
        }
        *s = Import::Busy(0, 0);
        drop(s);
        let state = self.state.clone();
        let spawned = std::thread::Builder::new()
            .name("emu-xy import".into())
            .spawn(move || {
                let r = import_firmware(&picked, &dest, &mut |k, n| {
                    if let Ok(mut s) = state.lock() {
                        *s = Import::Busy(k, n);
                    }
                });
                if let Ok(mut s) = state.lock() {
                    *s = Import::Done(r);
                }
            });
        if let Err(e) = spawned {
            if let Ok(mut s) = self.state.lock() {
                *s = Import::Done(Err(format!("import thread: {e}")));
            }
        }
    }

    /// A finished import's outcome, once.
    pub fn take(&self) -> Option<Result<PathBuf, String>> {
        let mut s = self.state.lock().ok()?;
        let Import::Done(r) = &*s else { return None };
        let r = r.clone();
        *s = Import::Shown(
            r.as_ref()
                .map(|p| format!("imported to {}", p.display()))
                .map_err(Clone::clone),
        );
        Some(r)
    }

    /// The state now.
    pub fn state(&self) -> Import {
        self.state.lock().map(|s| s.clone()).unwrap_or(Import::Idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A firmware folder with an OS, a bootloader, content and versions.
    fn firmware(at: &Path) {
        std::fs::create_dir_all(at.join("blackfin/bin")).unwrap();
        std::fs::create_dir_all(at.join("blackfin/content/sub")).unwrap();
        std::fs::write(at.join("blackfin/bin/os.ldr"), b"os").unwrap();
        std::fs::write(at.join("blackfin/bin/bootloader.ldr"), b"bl").unwrap();
        std::fs::write(at.join("blackfin/content/sub/a.wav"), b"a").unwrap();
        std::fs::write(at.join("firmware.version"), "1.2.0+0\n").unwrap();
    }

    #[test]
    fn the_setup_round_trips() {
        for boot in [
            BootChoice::WaffleBoot,
            BootChoice::Firmware,
            BootChoice::Bootloader("/b l.ldr".into()),
            BootChoice::Flash("/f.bin".into()),
        ] {
            let s = Setup {
                firmware: Some("/fw/1.2.0".into()),
                boot,
                bootloader_file: Some("/x.ldr".into()),
                flash_file: None,
            };
            assert_eq!(Setup::parse(&s.to_text()), s);
        }
        assert_eq!(Setup::parse("boot = \"sideways\"\n# c\n"), Setup::default());
    }

    #[test]
    fn a_firmware_folder_is_imported_by_its_version() {
        let d = tmp("import");
        let src = d.join("src");
        firmware(&src);
        let dest = d.join("cfg");
        let mut seen = Vec::new();
        // the blackfin folder picked instead of the root: its parent is the root
        let out =
            import_firmware(&src.join("blackfin"), &dest, &mut |k, n| seen.push((k, n))).unwrap();
        assert_eq!(out, dest.join("firmware/1.2.0"));
        assert_eq!(std::fs::read(os_ldr(&out)).unwrap(), b"os");
        assert_eq!(std::fs::read(firmware_bootloader(&out)).unwrap(), b"bl");
        assert!(out.join("blackfin/content/sub/a.wav").is_file());
        assert_eq!(seen.last(), Some(&(4, 4)));
        assert_eq!(firmware_version(&out).as_deref(), Some("1.2.0"));
        // again: replaced, no .part left
        import_firmware(&src, &dest, &mut |_, _| {}).unwrap();
        assert!(!dest.join("firmware/1.2.0.part").exists());
        assert!(
            import_firmware(&d, &dest, &mut |_, _| {}).is_err(),
            "not firmware"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_board_file_follows_the_choice() {
        let d = tmp("board");
        let fw = d.join("fw");
        firmware(&fw);
        let mut s = Setup::default();
        assert!(s.missing().unwrap().contains("import"));
        s.firmware = Some(fw.clone());
        s.boot = BootChoice::Firmware;
        assert_eq!(s.missing(), None);
        let text = s.board_text(&d).unwrap();
        let f = board::BoardFile::parse(&text, &d).unwrap();
        assert_eq!(f.boot(), BootSource::Bootloader(firmware_bootloader(&fw)));
        let os = f.os.unwrap();
        assert_eq!(os.os, Some(os_ldr(&fw)));
        assert_eq!(os.content, Some(fw.join("blackfin/content")));
        s.boot = BootChoice::Flash(d.join("missing.bin"));
        assert!(s.missing().unwrap().contains("missing.bin"));
        std::fs::write(d.join("f.bin"), b"f").unwrap();
        s.boot = BootChoice::Flash(d.join("f.bin"));
        let p = s.write_board(&d).unwrap();
        let f = board::BoardFile::load(&p).unwrap();
        assert_eq!(f.boot(), BootSource::Flash(d.join("f.bin")));
        s.save(&d).unwrap();
        assert_eq!(Setup::load(&d), s);
        std::fs::remove_dir_all(&d).ok();
    }
}
