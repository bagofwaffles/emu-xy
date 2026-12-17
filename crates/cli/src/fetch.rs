//! Download waffle-boot (`docs/board.md`, "Boot source"): the latest release's `waffle-boot.ldr`
//! from the project's GitHub releases, checked against the `SHA256SUMS` the release publishes,
//! into `board::boot::waffle_boot_dir()`, where the OS board's default boot source reads it.
//! `emu-xy fetch-waffle-boot` and the window's Download and Update buttons call it; nothing
//! fetches at start-up.
//!
//! waffle-boot is GPL-2.0-or-later and is never shipped with emu-xy: the user downloads it.

use board::boot::{Installed, RELEASE_FILE, WAFFLE_BOOT_FILE};
use board::json::Json;
use std::io::Read;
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

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent("emu-xy")
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    agent
        .get(url)
        .header("Accept", "application/vnd.github+json, */*")
        .call()
        .map_err(|e| format!("{url}: {e}"))
}

/// The SHA-256 a `SHA256SUMS` file gives `name` (`<hex>  <name>` lines, `*` before a binary
/// file's name allowed).
pub fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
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
    let agent = agent();
    progress(Progress::Asking);
    let text = get(&agent, latest_url)?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("{latest_url}: {e}"))?;
    let release = Json::parse(&text).map_err(|e| format!("{latest_url}: {e}"))?;
    let tag = release
        .get("tag_name")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("{latest_url}: no tag_name"))?
        .to_string();
    let page = release
        .get("html_url")
        .and_then(Json::as_str)
        .unwrap_or(latest_url)
        .to_string();
    let assets = release.get("assets").and_then(Json::items).unwrap_or(&[]);
    let asset = |name: &str| {
        assets
            .iter()
            .find(|a| a.get("name").and_then(Json::as_str) == Some(name))
    };
    let image = asset(ASSET).ok_or_else(|| format!("release {tag} has no {ASSET}"))?;
    let image_url = image
        .get("browser_download_url")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("release {tag}: {ASSET} has no download URL"))?;
    let total = image.get("size").and_then(Json::as_u64);
    // the hash the release publishes: SHA256SUMS, else the asset's digest
    let digest = image
        .get("digest")
        .and_then(Json::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase);
    let published = match asset(SUMS).and_then(|a| a.get("browser_download_url")?.as_str()) {
        Some(url) => {
            let sums = get(&agent, url)?
                .body_mut()
                .read_to_string()
                .map_err(|e| format!("{url}: {e}"))?;
            Some(sum_for(&sums, ASSET).ok_or_else(|| format!("{SUMS} of {tag} lists no {ASSET}"))?)
        }
        None => digest.clone(),
    };
    if let (Some(p), Some(d)) = (&published, &digest) {
        if p != d {
            return Err(format!(
                "release {tag}: {SUMS} says {p}, the asset's digest {d}"
            ));
        }
    }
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
    let mut resp = get(&agent, image_url)?;
    let mut reader = resp.body_mut().as_reader();
    let mut data = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("{image_url}: {e}"))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() as u64 > MAX_LEN {
            return Err(format!("{image_url}: more than a flash slot holds"));
        }
        progress(Progress::Downloading {
            got: data.len() as u64,
            total,
        });
    }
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

/// Lowercase hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// SHA-256 (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (x, y) in h.iter_mut().zip(v) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (o, x) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *o = x.to_be_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_standards_examples() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            hex(&sha256(&vec![b'a'; 1_000_000])),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn a_sums_file_names_the_image() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  waffle-install.ldr\n{b} *waffle-boot.ldr\n");
        assert_eq!(sum_for(&sums, "waffle-boot.ldr"), Some("b".repeat(64)));
        assert_eq!(sum_for(&sums, "other"), None);
        assert_eq!(sum_for("xyz  waffle-boot.ldr", "waffle-boot.ldr"), None);
    }
}
