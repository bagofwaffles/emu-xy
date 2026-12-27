//! The window's Settings tab (`docs/frontend.md`, "Settings"): the firmware the window runs and
//! the bootloader it boots, kept in `setup.txt` in the per-user folder
//! (`board::boot::config_dir`). Without `--board` the window runs the board file it writes from
//! them, `board.toml` beside it ([`Setup::write_board`]).
//!
//! - **Firmware:** a firmware folder (`blackfin/bin/os.ldr`, `blackfin/content/`, optionally
//!   `blackfin/bin/bootloader.ldr` and `firmware.version`) imported, that is copied, into
//!   `firmware/<version>/` ([`import_firmware`]), so the run does not depend on where it came
//!   from. The last one imported is the one run, on the unit it is for ([`firmware_model`]): the
//!   OP-XY, or the OP-1 Field or the TX-6 with a board file of its own ([`board_file`]). A TX-6's
//!   folder has `ble/bin/` for its second processor and no content.
//! - **Bootloader** ([`BootChoice`]): the downloaded waffle-boot (the default), the firmware's
//!   own `bootloader.ldr`, a bootloader file, or a unit's SPI flash image.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use board::boot::BootSource;
use images::Model;

/// The setup file's name in the per-user folder.
pub const SETUP_FILE: &str = "setup.txt";
/// The board file the window writes from the setup for the OP-XY ([`board_file`]).
pub const BOARD_FILE: &str = "board.toml";

/// The board file the window writes for `model`: one each, so that each unit keeps its own
/// storage (`crate::storage::storage_file` goes by the board file).
pub fn board_file(model: Model) -> String {
    match model {
        Model::OpXy => BOARD_FILE.into(),
        m => format!("board-{}.toml", m.name()),
    }
}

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

/// The unit a firmware folder is for, read from its OS image ([`Model::of_os`]); the OP-XY when
/// the image does not say.
pub fn firmware_model(fw: &Path) -> Model {
    std::fs::read(os_ldr(fw))
        .ok()
        .and_then(|os| Model::of_os(&os))
        .unwrap_or_default()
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

/// The length of a TX-6's SPI flash.
pub const TX6_FLASH: u64 = 2 << 20;

/// Whether `p` can be a TX-6's flash dump, which its length says.
pub fn is_tx6_flash(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == TX6_FLASH)
}

impl BootChoice {
    /// The choice as `model` takes it. The TX-6 starts with its own firmware's bootloader, or
    /// with a unit's flash; a choice made for another unit is not one for it.
    pub fn on(&self, model: Model) -> BootChoice {
        match self {
            BootChoice::Flash(p) if model == Model::Tx6 && is_tx6_flash(p) => self.clone(),
            _ if model == Model::Tx6 => BootChoice::Firmware,
            _ => self.clone(),
        }
    }
}

impl Setup {
    /// The boot choice as the firmware's unit takes it.
    fn choice(&self) -> BootChoice {
        let model = self.firmware.as_deref().map(firmware_model);
        self.boot.on(model.unwrap_or_default())
    }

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
        Some(match &self.choice() {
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
        self.missing_with(board::boot::installed().is_some())
    }

    /// [`Setup::missing`], `waffle_boot` saying whether waffle-boot is downloaded.
    pub fn missing_with(&self, waffle_boot: bool) -> Option<String> {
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
            Some(BootSource::WaffleBoot) if !waffle_boot => {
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
        let model = firmware_model(fw);
        if model != Model::OpXy {
            t.push_str(&format!("[board]\ndevice = \"{}\"\n", model.name()));
        }
        if model == Model::Tx6 {
            t.push_str(&format!("[tx6]\nfirmware = {}\n", q(fw)));
            if let BootChoice::Flash(p) = self.choice() {
                t.push_str(&format!("flash = {}\n", q(&p)));
            }
            return Ok(t);
        }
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

    /// Write [`Setup::board_text`] to `dir`'s board file for the firmware's unit
    /// ([`board_file`]); its path.
    pub fn write_board(&self, dir: &Path) -> Result<PathBuf, String> {
        let text = self.board_text(dir)?;
        let model = self.firmware.as_deref().map(firmware_model);
        let p = dir.join(board_file(model.unwrap_or_default()));
        write_atomic(&p, text.as_bytes())?;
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

/// What every firmware folder holds: the OS image.
pub const FIRMWARE_LAYOUT: &str = "blackfin/bin/os.ldr";

/// The firmware root `picked` names: the folder itself when it holds `blackfin/bin/os.ldr`;
/// its parent or grandparent when `picked` is the `blackfin` or `blackfin/bin` folder; or the
/// one folder in it that is a firmware root (a package unpacked into a folder of its own).
/// Otherwise a message that says what is wrong and what to pick.
pub fn firmware_root(picked: &Path) -> Result<PathBuf, String> {
    if let Err(e) = std::fs::read_dir(picked) {
        return Err(unreadable(picked, &e));
    }
    let up = picked.ancestors().take(3);
    if let Some(r) = up.into_iter().find(|r| os_ldr(r).is_file()) {
        return Ok(r.to_path_buf());
    }
    let mut inside: Vec<PathBuf> = std::fs::read_dir(picked)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| os_ldr(p).is_file())
                .collect()
        })
        .unwrap_or_default();
    inside.sort();
    match inside.len() {
        1 => return Ok(inside.remove(0)),
        0 => {}
        _ => {
            let names: Vec<String> = inside
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            return Err(format!(
                "{} holds several firmware folders ({}): pick one of them",
                picked.display(),
                names.join(", ")
            ));
        }
    }
    if picked.join("blackfin").is_dir() {
        return Err(format!(
            "{}: the firmware is incomplete: it has a blackfin folder but no blackfin/bin/os.ldr; \
             unpack the firmware package again and pick the folder it makes",
            picked.display()
        ));
    }
    Err(format!(
        "{}: not a firmware folder: there is no blackfin/bin/os.ldr in it. Pick the folder an \
         OP-XY, OP-1 Field or TX-6 firmware package unpacks to, the one that holds {FIRMWARE_LAYOUT}",
        picked.display()
    ))
}

/// What is missing from a firmware folder that still runs: `None` when nothing is.
pub fn firmware_warning(root: &Path) -> Option<String> {
    if firmware_model(root) == Model::Tx6 {
        return (!root.join("ble/bin/ble.bin").is_file()).then(|| {
            "it has no ble/bin/ble.bin, the firmware of the unit's second processor, which the \
             TX-6 needs"
                .to_string()
        });
    }
    (!root.join("blackfin/content").is_dir()).then(|| {
        "it has no blackfin/content, so the unit starts without its factory content (its \
         sounds and projects)"
            .to_string()
    })
}

/// The message for a file or folder that could not be read: for a permission error, how to
/// allow it (on macOS, the privacy settings that guard Desktop, Documents, Downloads and
/// removable volumes).
pub fn unreadable(p: &Path, e: &std::io::Error) -> String {
    if e.kind() != std::io::ErrorKind::PermissionDenied {
        return format!("{}: cannot be read: {e}", p.display());
    }
    if cfg!(target_os = "macos") {
        format!(
            "{}: macOS does not let emu-xy read it ({e}). Allow emu-xy in System Settings, \
             Privacy & Security, Files and Folders, or copy the folder into your home folder \
             and pick the copy",
            p.display()
        )
    } else {
        format!(
            "{}: cannot be read ({e}). Check its permissions, or copy it to a folder of your \
             own and pick the copy",
            p.display()
        )
    }
}

/// Copy the firmware at `picked` ([`firmware_root`]) into `dest/firmware/<version>` (for the OP-1
/// Field `op-1-field-<version>`, for the TX-6 `tx-6-<version>`, as the units' versions overlap): the
/// version files, `blackfin/bin/`, `blackfin/content/` and (the TX-6's) `ble/bin/`. Written to a `.part` folder renamed
/// into place, replacing an older import of the same version. `progress` gets (files copied,
/// files in all). The imported folder.
pub fn import_firmware(
    picked: &Path,
    dest: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<PathBuf, String> {
    let root = firmware_root(picked)?;
    let version = firmware_version(&root).unwrap_or_else(|| "imported".into());
    let version = match firmware_model(&root) {
        Model::OpXy => version,
        m => format!("{}-{version}", m.name()),
    };
    let mut files = Vec::new();
    for f in ["firmware.version", "versions.txt"] {
        if root.join(f).is_file() {
            files.push(PathBuf::from(f));
        }
    }
    let second = if firmware_model(&root) == Model::Tx6 {
        "ble/bin"
    } else {
        "blackfin/content"
    };
    for d in ["blackfin/bin", second] {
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
        let from = root.join(rel);
        // a file that cannot be read says so; one that cannot be written names the target
        if let Err(e) = std::fs::File::open(&from) {
            let _ = std::fs::remove_dir_all(&part);
            return Err(unreadable(&from, &e));
        }
        std::fs::copy(&from, &to).map_err(|e| {
            let _ = std::fs::remove_dir_all(&part);
            err(&to, e)
        })?;
        progress(k + 1, files.len());
    }
    let _ = std::fs::remove_dir_all(&out);
    std::fs::rename(&part, &out).map_err(|e| err(&out, e))?;
    Ok(out)
}

/// Every file under `root/rel`, as paths relative to `root` (nothing when it is missing).
fn list_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let rd = match std::fs::read_dir(root.join(rel)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unreadable(&root.join(rel), &e)),
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let r = rel.join(e.file_name());
        let ty = e.file_type().map_err(|x| unreadable(&root.join(&r), &x))?;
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
            import_firmware(&dest, &d.join("other"), &mut |_, _| {}).is_err(),
            "not firmware"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn an_op1_field_firmware_gets_its_own_board_and_folder() {
        let d = tmp("op1f");
        let src = d.join("src");
        firmware(&src);
        std::fs::write(os_ldr(&src), b"\0OP-1 Midi\0").unwrap();
        assert_eq!(firmware_model(&src), Model::Op1Field);
        let fw = import_firmware(&src, &d, &mut |_, _| {}).unwrap();
        assert_eq!(fw, d.join("firmware/op-1-field-1.2.0"));
        let mut s = Setup {
            firmware: Some(fw),
            boot: BootChoice::Firmware,
            ..Setup::default()
        };
        let p = s.write_board(&d).unwrap();
        assert_eq!(p, d.join("board-op-1-field.toml"));
        let f = board::BoardFile::load(&p).unwrap();
        assert_eq!(f.model, Model::Op1Field);
        // the OP-XY's (it names the OP-1 too): the board file without a device, as ever
        std::fs::write(os_ldr(&src), b"OP-1\0OP-XY\0").unwrap();
        s.firmware = Some(import_firmware(&src, &d, &mut |_, _| {}).unwrap());
        let p = s.write_board(&d).unwrap();
        assert_eq!(p, d.join(BOARD_FILE));
        assert!(!std::fs::read_to_string(&p).unwrap().contains("device"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_tx6_firmware_brings_its_second_processors_and_needs_no_bootloader_choice() {
        let d = tmp("tx6");
        let src = d.join("src");
        firmware(&src);
        std::fs::remove_dir_all(src.join("blackfin/content")).unwrap();
        std::fs::write(os_ldr(&src), b"\0TX-6 MIDI\0").unwrap();
        assert!(firmware_warning(&src).unwrap().contains("ble.bin"));
        std::fs::create_dir_all(src.join("ble/bin")).unwrap();
        std::fs::write(src.join("ble/bin/ble.bin"), b"ble").unwrap();
        assert_eq!(firmware_warning(&src), None);
        let fw = import_firmware(&src, &d, &mut |_, _| {}).unwrap();
        assert_eq!(fw, d.join("firmware/tx-6-1.2.0"));
        assert!(fw.join("ble/bin/ble.bin").is_file());
        // waffle-boot is chosen and not downloaded: not a TX-6's business
        let mut s = Setup {
            firmware: Some(fw.clone()),
            ..Setup::default()
        };
        assert_eq!(s.missing_with(false), None);
        let p = s.write_board(&d).unwrap();
        assert_eq!(p, d.join("board-tx-6.toml"));
        let f = board::BoardFile::load(&p).unwrap();
        assert_eq!(f.model, Model::Tx6);
        let want = board::Tx6Section {
            firmware: Some(fw),
            flash: None,
        };
        assert_eq!(f.tx6, Some(want));
        // another unit's flash dump is not taken, one of its size is
        let dump = d.join("dump.bin");
        for (len, taken) in [(1 << 20, false), (TX6_FLASH as usize, true)] {
            std::fs::write(&dump, vec![0; len]).unwrap();
            s.boot = BootChoice::Flash(dump.clone());
            let f = board::BoardFile::load(&s.write_board(&d).unwrap()).unwrap();
            assert_eq!(f.tx6.unwrap().flash.is_some(), taken, "{len}");
        }
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_firmware_folder_is_found_from_near_it_and_a_wrong_one_says_what_to_pick() {
        let d = tmp("root");
        let fw = d.join("pkg/opxy-1.2.0");
        firmware(&fw);
        // the root, its blackfin and bin folders, and the folder it was unpacked into
        for p in [
            fw.clone(),
            fw.join("blackfin"),
            fw.join("blackfin/bin"),
            d.join("pkg"),
        ] {
            assert_eq!(firmware_root(&p).unwrap(), fw, "{}", p.display());
        }
        // two packages side by side: pick one
        firmware(&d.join("pkg/opxy-1.3.0"));
        let e = firmware_root(&d.join("pkg")).unwrap_err();
        assert!(e.contains("several") && e.contains("opxy-1.3.0"), "{e}");
        // a folder with nothing of a firmware in it
        std::fs::create_dir_all(d.join("photos")).unwrap();
        let e = firmware_root(&d.join("photos")).unwrap_err();
        assert!(
            e.contains("not a firmware folder") && e.contains(FIRMWARE_LAYOUT),
            "{e}"
        );
        // a partial one: blackfin without the OS
        std::fs::create_dir_all(d.join("partial/blackfin/content")).unwrap();
        let e = firmware_root(&d.join("partial")).unwrap_err();
        assert!(e.contains("incomplete"), "{e}");
        // one that is not there
        let e = firmware_root(&d.join("gone")).unwrap_err();
        assert!(e.contains("cannot be read"), "{e}");
        // the OS without the content runs, with a warning
        assert_eq!(firmware_warning(&fw), None);
        std::fs::remove_dir_all(fw.join("blackfin/content")).unwrap();
        assert!(firmware_warning(&fw).unwrap().contains("blackfin/content"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_folder_that_may_not_be_read_says_how_to_allow_it() {
        let e = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let m = unreadable(Path::new("/Volumes/x/fw"), &e);
        assert!(m.starts_with("/Volumes/x/fw: "), "{m}");
        assert!(m.contains("copy"), "{m}");
        if cfg!(target_os = "macos") {
            assert!(m.contains("Privacy & Security"), "{m}");
        }
        let nf = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(unreadable(Path::new("/x"), &nf).contains("cannot be read"));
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
