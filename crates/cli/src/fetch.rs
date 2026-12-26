//! Download waffle-boot (`docs/board.md`, "Boot source"): the latest release's `waffle-boot.ldr`
//! from the project's GitHub releases, checked against the `SHA256SUMS` the release publishes,
//! into `board::boot::waffle_boot_dir()`, where the OS board's default boot source reads it.
//! `emu-xy fetch-waffle-boot` and the window's Download and Update buttons call it; nothing
//! fetches it at start-up. The release and its files come through [`crate::release`].
//!
//! waffle-boot is GPL-2.0-or-later and is never shipped with emu-xy: the user downloads it.

use crate::release::{self, hex, published_sha256, sha256, Client};
use board::boot::{Installed, RELEASE_FILE, WAFFLE_BOOT_FILE};
use std::path::Path;
use std::time::Duration;

/// The project's repository (its git remote, `github.com/bagofwaffles/waffle-boot`).
pub const REPOSITORY: &str = "bagofwaffles/waffle-boot";

/// The GitHub API's latest release of [`REPOSITORY`].
pub const LATEST_URL: &str =
    "https://api.github.com/repos/bagofwaffles/waffle-boot/releases/latest";

/// The release asset that is the bootloader image, and the one holding the hashes.
const ASSET: &str = WAFFLE_BOOT_FILE;
const SUMS: &str = "SHA256SUMS";

/// The image must fit a flash slot (`images::flash::SLOT_ROOM`); anything larger is refused
/// before it is read in full.
const MAX_LEN: u64 = images::flash::SLOT_ROOM as u64;

/// Where a fetch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Asking for the latest release.
    Asking,
    /// Downloading the image: bytes so far, of the total when the release says it.
    Downloading { got: u64, total: Option<u64> },
    /// Checking and installing it.
    Checking,
}

/// What a fetch did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub installed: Installed,
    /// False when that release was already installed: nothing was downloaded.
    pub updated: bool,
}

impl Fetched {
    /// One line for the terminal or the window.
    pub fn describe(&self) -> String {
        let i = &self.installed;
        if self.updated {
            format!(
                "waffle-boot {} downloaded to {} (sha256 {})",
                i.tag,
                i.path.display(),
                i.sha256
            )
        } else {
            format!(
                "waffle-boot {} is the latest release; already downloaded",
                i.tag
            )
        }
    }
}

/// Fetch the latest release the GitHub API at `latest_url` names into `dir` ([`LATEST_URL`],
/// `board::boot::waffle_boot_dir()`), telling `progress` how it goes. The image is checked
/// against the release's `SHA256SUMS` (else the asset's own `sha256:` digest), and must be an LDR
/// stream that fits a flash slot; it replaces what `dir` held only once all of that holds.
pub fn fetch_latest(
    latest_url: &str,
    dir: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<Fetched, String> {
    let client = Client::new(latest_url, Duration::from_secs(120));
    progress(Progress::Asking);
    let release = release::latest(&client, latest_url)?;
    let tag = release.tag.clone();
    let page = release.page.clone().unwrap_or_else(|| latest_url.into());
    let image = release
        .asset(ASSET)
        .ok_or_else(|| format!("release {tag} has no {ASSET}"))?;
    let total = image.size;
    // the hash the release publishes: SHA256SUMS, else the asset's digest
    let published =
        published_sha256(&client, &release, image, SUMS)?.or_else(|| image.digest.clone());
    if let Some(i) = board::boot::installed_in(dir) {
        if i.tag == tag && published.as_deref().is_some_and(|p| p == i.sha256) {
            return Ok(Fetched {
                installed: i,
                updated: false,
            });
        }
    }
    if total.is_some_and(|n| n > MAX_LEN) {
        return Err(format!(
            "release {tag}: {ASSET} is {} bytes, more than a flash slot holds",
            total.unwrap_or(0)
        ));
    }
    progress(Progress::Downloading { got: 0, total });
    let mut data = Vec::new();
    client.download(&image.url, MAX_LEN, &mut |piece| {
        data.extend_from_slice(piece);
        progress(Progress::Downloading {
            got: data.len() as u64,
            total,
        });
        Ok(())
    })?;
    progress(Progress::Checking);
    let sha = hex(&sha256(&data));
    if let Some(p) = &published {
        if *p != sha {
            return Err(format!(
                "{ASSET} of {tag}: its SHA-256 is {sha}, the release publishes {p}; not installed"
            ));
        }
    }
    images::flash::build(&data).map_err(|e| format!("{ASSET} of {tag}: {e}; not installed"))?;
    let installed = Installed {
        path: dir.join(WAFFLE_BOOT_FILE),
        tag,
        sha256: sha,
        url: page,
    };
    install(dir, &data, &installed)?;
    Ok(Fetched {
        installed,
        updated: true,
    })
}

/// Write the image and its release record into `dir`, each through a temporary file renamed
/// into place, the image first.
fn install(dir: &Path, data: &[u8], i: &Installed) -> Result<(), String> {
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::create_dir_all(dir).map_err(|e| err(dir, e))?;
    for (name, bytes) in [
        (WAFFLE_BOOT_FILE, data.to_vec()),
        (RELEASE_FILE, i.release_text().into_bytes()),
    ] {
        let p = dir.join(name);
        let tmp = dir.join(format!("{name}.part"));
        std::fs::write(&tmp, bytes).map_err(|e| err(&tmp, e))?;
        std::fs::rename(&tmp, &p).map_err(|e| err(&p, e))?;
    }
    Ok(())
}
