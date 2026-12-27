//! Where the OS board's SPI flash comes from (`docs/board.md`, "Boot source"): a flash image the
//! user gives (`[images] flash`), or a flash built from a bootloader (`[images] bootloader`, by
//! default the downloaded waffle-boot) with the emulator's own first stage
//! (`images::flash::build`).
//!
//! waffle-boot is not part of emu-xy: the user downloads it (`emu-xy fetch-waffle-boot`, the
//! window's Settings tab; `cli::fetch`) into [`waffle_boot_dir`], and this module only reads
//! what is there.

use std::path::{Path, PathBuf};

/// `[images] bootloader`'s value that names the downloaded waffle-boot.
pub const WAFFLE_BOOT_NAME: &str = "waffle-boot";

/// The downloaded image's file name in [`waffle_boot_dir`].
pub const WAFFLE_BOOT_FILE: &str = "waffle-boot.ldr";

/// The record of what was downloaded, beside it ([`Installed`]).
pub const RELEASE_FILE: &str = "release.txt";

/// emu-xy's per-user folder: `$EMU_XY_CONFIG_DIR`, else the platform's application-support
/// folder's `emu-xy` (macOS `~/Library/Application Support/emu-xy`, Windows `%APPDATA%\emu-xy`,
/// else `$XDG_CONFIG_HOME/emu-xy` or `~/.config/emu-xy`). The window keeps its key map, settings
/// and storage there too.
pub fn config_dir() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    config_dir_from(&var)
}

/// [`config_dir`] from the environment `var` gives (tests).
pub fn config_dir_from(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(d) = var("EMU_XY_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    let dir = if cfg!(target_os = "macos") {
        PathBuf::from(var("HOME")?).join("Library/Application Support")
    } else if cfg!(windows) {
        PathBuf::from(var("APPDATA")?)
    } else {
        match var("XDG_CONFIG_HOME") {
            Some(x) => PathBuf::from(x),
            None => PathBuf::from(var("HOME")?).join(".config"),
        }
    };
    Some(dir.join("emu-xy"))
}

/// Why [`config_dir`] is `None`: the variable it needed is unset (`EMU_XY_CONFIG_DIR` overrides
/// it on every host).
pub const NO_CONFIG_DIR: &str = if cfg!(windows) {
    "no per-user folder (APPDATA unset)"
} else {
    "no per-user folder (HOME unset)"
};

/// Where the downloaded waffle-boot lives: [`config_dir`]`/waffle-boot`.
pub fn waffle_boot_dir() -> Option<PathBuf> {
    Some(config_dir()?.join("waffle-boot"))
}

/// A downloaded waffle-boot: the image and what its [`RELEASE_FILE`] records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The image.
    pub path: PathBuf,
    /// The release's tag (`v0.9.57`).
    pub tag: String,
    /// The image's SHA-256, hex, as the release published it.
    pub sha256: String,
    /// The release page it came from.
    pub url: String,
}

impl Installed {
    /// The release file's text for these fields.
    pub fn release_text(&self) -> String {
        format!(
            "# what `emu-xy fetch-waffle-boot` or the window's Settings tab fetched\n\
             tag = \"{}\"\nsha256 = \"{}\"\nurl = \"{}\"\n",
            self.tag, self.sha256, self.url
        )
    }

    /// The version without the tag's `v`.
    pub fn version(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }
}

/// The waffle-boot downloaded into `dir`, if its image is there (with what its release record
/// says; empty fields without one).
pub fn installed_in(dir: &Path) -> Option<Installed> {
    let path = dir.join(WAFFLE_BOOT_FILE);
    if !path.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(dir.join(RELEASE_FILE)).unwrap_or_default();
    let field = |key: &str| {
        text.lines()
            .find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
            })
            .unwrap_or_default()
    };
    Some(Installed {
        path,
        tag: field("tag"),
        sha256: field("sha256"),
        url: field("url"),
    })
}

/// The waffle-boot downloaded into [`waffle_boot_dir`], if any.
pub fn installed() -> Option<Installed> {
    installed_in(&waffle_boot_dir()?)
}

/// What to do when no waffle-boot is downloaded.
pub const NOT_DOWNLOADED: &str = "waffle-boot is not downloaded: run `emu-xy fetch-waffle-boot` \
     (or the window's Settings tab), or give a bootloader (`[images] bootloader`, \
     `--bootloader FILE`) or a unit's SPI flash image (`[images] flash`, `--flash FILE`)";

/// The OS board's boot source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootSource {
    /// The downloaded waffle-boot in a built flash (the default).
    WaffleBoot,
    /// A whole SPI flash image, 1 MiB, as dumped from a unit.
    Flash(PathBuf),
    /// A bootloader LDR stream of the user's, in a built flash in place of waffle-boot.
    Bootloader(PathBuf),
}

impl BootSource {
    /// From the command line's `--flash PATH` / `--bootloader PATH|waffle-boot`.
    pub fn from_option(option: &str, value: &str) -> Result<BootSource, String> {
        match option {
            "--flash" => Ok(BootSource::Flash(PathBuf::from(value))),
            "--bootloader" if value == WAFFLE_BOOT_NAME => Ok(BootSource::WaffleBoot),
            "--bootloader" => Ok(BootSource::Bootloader(PathBuf::from(value))),
            o => Err(format!("{o} is not a boot source option")),
        }
    }

    /// The command-line options that name this source.
    pub fn to_options(&self) -> [String; 2] {
        match self {
            BootSource::WaffleBoot => ["--bootloader".into(), WAFFLE_BOOT_NAME.into()],
            BootSource::Flash(p) => ["--flash".into(), p.display().to_string()],
            BootSource::Bootloader(p) => ["--bootloader".into(), p.display().to_string()],
        }
    }

    /// One line for logs and the window: what the master boots.
    pub fn describe(&self) -> String {
        match self {
            BootSource::WaffleBoot => match installed() {
                Some(i) => format!("waffle-boot {} (downloaded)", i.version()),
                None => "waffle-boot (not downloaded)".into(),
            },
            BootSource::Flash(p) => format!("SPI flash image {}", p.display()),
            BootSource::Bootloader(p) => format!("bootloader {}", p.display()),
        }
    }

    /// Whether the board can be built from it as things are: false only for waffle-boot not
    /// downloaded (a named file that is missing fails with its own error).
    pub fn available(&self) -> bool {
        *self != BootSource::WaffleBoot || installed().is_some()
    }

    /// The file it reads, if any (the window's `--watch-images`).
    pub fn path(&self) -> Option<PathBuf> {
        match self {
            BootSource::WaffleBoot => installed().map(|i| i.path),
            BootSource::Flash(p) | BootSource::Bootloader(p) => Some(p.clone()),
        }
    }

    /// The flash's 1 MiB for `model`: the image as read, or one built around the bootloader.
    pub fn flash(&self, model: images::Model) -> Result<Vec<u8>, String> {
        let built = |p: &Path| {
            let ldr = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            images::flash::build_for(&ldr, model)
                .map_err(|e| format!("bootloader {}: {e}", p.display()))
        };
        match self {
            BootSource::Flash(p) => std::fs::read(p).map_err(|e| format!("{}: {e}", p.display())),
            BootSource::WaffleBoot => built(&installed().ok_or(NOT_DOWNLOADED)?.path),
            BootSource::Bootloader(p) => built(p),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardFile;
    use images::flash::FlashImage;
    use std::ffi::OsString;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("board-boot-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A small LDR stream standing in for a bootloader: one code block, then FINAL.
    fn tiny_ldr() -> Vec<u8> {
        use images::ldr::{flags, BlockHeader};
        let h = |f: u16, count: u32| {
            BlockHeader {
                flags: f | 4,
                addr: 0x11a0_0000,
                count,
                arg: 0,
            }
            .encode()
        };
        let mut v = h(0, 4).to_vec();
        v.extend([0; 4]);
        v.extend(h(flags::FINAL, 0));
        v
    }

    #[test]
    fn the_config_dir_follows_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            config_dir_from(&env(&[("EMU_XY_CONFIG_DIR", "/c"), ("HOME", "/h")])),
            Some(PathBuf::from("/c"))
        );
        // (Windows reads APPDATA, the others HOME)
        let home = config_dir_from(&env(&[("HOME", "/h"), ("APPDATA", "/h")])).unwrap();
        assert!(
            home.starts_with("/h") && home.ends_with("emu-xy"),
            "{home:?}"
        );
    }

    #[test]
    fn an_installed_waffle_boot_is_read_with_its_release_record() {
        let d = tmp("installed");
        assert_eq!(installed_in(&d), None);
        let i = Installed {
            path: d.join(WAFFLE_BOOT_FILE),
            tag: "v1.2.3".into(),
            sha256: "ab".repeat(32),
            url: "https://example.invalid/r".into(),
        };
        std::fs::write(&i.path, tiny_ldr()).unwrap();
        std::fs::write(d.join(RELEASE_FILE), i.release_text()).unwrap();
        assert_eq!(installed_in(&d), Some(i.clone()));
        assert_eq!(i.version(), "1.2.3");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_bootloader_file_is_built_into_a_flash() {
        let d = tmp("bootloader");
        let p = d.join("other.ldr");
        std::fs::write(&p, tiny_ldr()).unwrap();
        let src = BootSource::from_option("--bootloader", p.to_str().unwrap()).unwrap();
        assert_eq!(src, BootSource::Bootloader(p.clone()));
        let f = FlashImage::parse(src.flash(images::Model::OpXy).unwrap()).unwrap();
        assert_eq!(f.selected_slot_bytes(), tiny_ldr());
        assert_eq!(f.selector.verified, 1);
        std::fs::write(&p, b"not an LDR").unwrap();
        assert!(src
            .flash(images::Model::OpXy)
            .unwrap_err()
            .contains("other.ldr"));
        let missing = BootSource::Bootloader(d.join("missing.ldr")).flash(images::Model::OpXy);
        assert!(missing.unwrap_err().contains("missing.ldr"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_flash_file_is_read_as_it_is() {
        let d = tmp("flash");
        let p = d.join("flash.bin");
        std::fs::write(&p, [1u8, 2, 3]).unwrap();
        let src = BootSource::from_option("--flash", p.to_str().unwrap()).unwrap();
        assert_eq!(src.flash(images::Model::OpXy).unwrap(), vec![1, 2, 3]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_options_name_the_sources_both_ways() {
        for s in [
            BootSource::WaffleBoot,
            BootSource::Flash("/f.bin".into()),
            BootSource::Bootloader("/b.ldr".into()),
        ] {
            let [o, v] = s.to_options();
            assert_eq!(BootSource::from_option(&o, &v), Ok(s));
        }
        assert!(BootSource::from_option("--other", "x").is_err());
    }

    fn parse(images: &str) -> Result<BoardFile, String> {
        BoardFile::parse(&format!("[images]\n{images}\n"), Path::new("/b"))
    }

    #[test]
    fn the_board_file_names_the_boot_source() {
        assert_eq!(
            BoardFile::parse("", Path::new("/b")).unwrap().boot(),
            BootSource::WaffleBoot
        );
        assert_eq!(
            parse("bootloader = \"waffle-boot\"").unwrap().boot(),
            BootSource::WaffleBoot
        );
        assert_eq!(
            parse("bootloader = \"bl.ldr\"").unwrap().boot(),
            BootSource::Bootloader(PathBuf::from("/b/bl.ldr"))
        );
        assert_eq!(
            parse("flash = \"f.bin\"").unwrap().boot(),
            BootSource::Flash(PathBuf::from("/b/f.bin"))
        );
    }

    #[test]
    fn flash_and_bootloader_together_or_a_bad_value_are_refused() {
        let e = parse("flash = \"f.bin\"\nbootloader = \"waffle-boot\"").unwrap_err();
        assert!(e.contains("two boot sources"), "{e}");
        assert!(parse("bootloader = 3").is_err());
    }

    #[test]
    fn set_boot_replaces_the_board_files_source() {
        let mut f = parse("flash = \"f.bin\"").unwrap();
        f.set_boot(BootSource::WaffleBoot);
        assert_eq!(f.boot(), BootSource::WaffleBoot);
        f.set_boot(BootSource::Bootloader("x.ldr".into()));
        assert_eq!(
            (f.flash.clone(), f.boot()),
            (None, BootSource::Bootloader("x.ldr".into()))
        );
        f.set_boot(BootSource::Flash("y.bin".into()));
        assert_eq!(
            (f.bootloader.clone(), f.boot()),
            (None, BootSource::Flash("y.bin".into()))
        );
    }

    fn computed(text: &str) -> bool {
        BoardFile::parse(text, Path::new("/b"))
            .unwrap()
            .peers_compute_crc()
    }

    #[test]
    fn a_built_flash_has_the_peers_compute_their_check_byte() {
        assert!(computed("[os]\nos = \"a.ldr\"\n"), "waffle-boot");
        assert!(computed(
            "[images]\nbootloader = \"b.ldr\"\n[os]\nos = \"a.ldr\"\n"
        ));
        assert!(
            !computed("[images]\nflash = \"f.bin\"\n[os]\nos = \"a.ldr\"\n"),
            "a dump"
        );
        assert!(computed(
            "[images]\nflash = \"f.bin\"\n[os]\nos = \"a.ldr\"\ncrc = \"s06\"\n"
        ));
        assert!(
            !computed("[os]\nos = \"a.ldr\"\ncrc_table = 0x1000\n"),
            "a table asked for"
        );
        assert!(!computed(""), "no [os]");
    }
}
