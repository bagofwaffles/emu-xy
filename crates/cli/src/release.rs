//! A GitHub release over HTTPS, for the programs that fetch one: waffle-boot's ([`crate::fetch`])
//! and emu-xy's own (the window's update check, `frontend::update`). [`latest`] asks the API for
//! a repository's latest release, [`Client::download`] gets an asset, [`published_sha256`] is the
//! hash the release publishes for one.
//!
//! What comes back is untrusted text. An address is only used when it is one of GitHub's
//! ([`HOSTS`], https), at each redirect too, or on the server the caller asked in GitHub's place;
//! every answer has a size limit; names and addresses are cut and cleaned before they are shown
//! ([`printable`]). A request says nothing but `User-Agent: emu-xy`.

use board::json::Json;
use std::io::Read;
use std::time::Duration;
use ureq::http::Uri;

/// Where a release and its files are: the API, the site, and where the site sends a download.
pub const HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];

/// The API's answer and a sums file are no larger than this.
const MAX_JSON: u64 = 2 << 20;
const MAX_SUMS: u64 = 64 << 10;
/// Redirects followed for one file (GitHub's downloads take one).
const MAX_HOPS: usize = 5;

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The server was not reached: no network, no such host, no secure connection.
    Unreachable(String),
    /// It answered, but not with what was asked for.
    Answer(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Unreachable(e) | Error::Answer(e) => f.write_str(e),
        }
    }
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

fn answer<T>(e: String) -> Result<T, Error> {
    Err(Error::Answer(e))
}

/// `s` from the network, to be shown: at most `max` characters, the printable ASCII ones.
pub fn printable(s: &str, max: usize) -> String {
    let ok = |c: char| c.is_ascii_graphic() || c == ' ';
    let mut out: String = s
        .chars()
        .take(max)
        .map(|c| if ok(c) { c } else { '?' })
        .collect();
    if s.chars().nth(max).is_some() {
        out.push_str("...");
    }
    out
}

/// An address as an error shows it.
fn shown(url: &str) -> String {
    printable(url, 200)
}

/// What asks: the connection's settings, and the server it may use besides [`HOSTS`].
pub struct Client {
    agent: ureq::Agent,
    /// The API's own server, when that is not GitHub's (a test, `--url`): scheme and host with
    /// its port.
    own: Option<(String, String)>,
}

/// The scheme and the host with its port, lower case.
fn origin(u: &Uri) -> Option<(String, String)> {
    Some((
        u.scheme_str()?.to_ascii_lowercase(),
        u.authority()?.as_str().to_ascii_lowercase(),
    ))
}

/// Whether `u` is on one of [`HOSTS`], over https on its usual port.
fn github(u: &Uri) -> bool {
    origin(u).is_some_and(|(scheme, at)| {
        let host = at.strip_suffix(":443").unwrap_or(&at);
        scheme == "https" && HOSTS.contains(&host)
    })
}

impl Client {
    /// A client for the release the API at `api_url` names. One request, with its whole answer,
    /// takes `timeout` at most.
    pub fn new(api_url: &str, timeout: Duration) -> Client {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .user_agent("emu-xy")
            // followed in `open`, which looks at where they go
            .max_redirects(0)
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        let own = api_url
            .parse::<Uri>()
            .ok()
            .filter(|u| !github(u))
            .and_then(|u| origin(&u));
        Client { agent, own }
    }

    /// `url` when it may be used.
    fn allowed(&self, url: &str) -> Result<Uri, Error> {
        let u = url.parse::<Uri>().ok();
        u.filter(|u| github(u) || (self.own.is_some() && origin(u) == self.own))
            .ok_or_else(|| Error::Answer(format!("{}: not an address of the release", shown(url))))
    }

    /// The answer at `url`, through its redirects.
    fn open(&self, url: &str) -> Result<ureq::http::Response<ureq::Body>, Error> {
        let mut at = self.allowed(url)?;
        for _ in 0..=MAX_HOPS {
            let here = shown(&at.to_string());
            let r = self
                .agent
                .get(&at)
                .header("Accept", "application/vnd.github+json, */*")
                .call()
                .map_err(|e| {
                    use ureq::Error as E;
                    let t = format!("{here}: {}", printable(&e.to_string(), 200));
                    match e {
                        E::Io(_)
                        | E::HostNotFound
                        | E::ConnectionFailed
                        | E::Timeout(_)
                        | E::Tls(_)
                        | E::NativeTls(_) => Error::Unreachable(t),
                        _ => Error::Answer(t),
                    }
                })?;
            if !r.status().is_redirection() {
                return Ok(r);
            }
            let to = r.headers().get("location").and_then(|l| l.to_str().ok());
            let Some(to) = to else {
                return answer(format!("{here}: a redirect to nowhere"));
            };
            // a path is on the same server
            at = match (to.starts_with('/') && !to.starts_with("//"), origin(&at)) {
                (true, Some((scheme, host))) => self.allowed(&format!("{scheme}://{host}{to}"))?,
                _ => self.allowed(to)?,
            };
        }
        answer(format!("{}: too many redirects", shown(url)))
    }

    /// The text at `url`, of `max` bytes at most.
    fn text(&self, url: &str, max: u64) -> Result<String, Error> {
        let mut out = Vec::new();
        self.download(url, max, &mut |b| {
            out.extend_from_slice(b);
            Ok(())
        })?;
        String::from_utf8(out).or_else(|_| answer(format!("{}: not text", shown(url))))
    }

    /// The file at `url`, given to `take` a piece at a time; more than `max` bytes, or an error
    /// of `take`, ends it. Its size.
    pub fn download(
        &self,
        url: &str,
        max: u64,
        take: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<u64, Error> {
        let mut r = self.open(url)?;
        let mut reader = r.body_mut().as_reader();
        let mut buf = [0u8; 16 * 1024];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| {
                Error::Unreachable(format!(
                    "{}: {}",
                    shown(url),
                    printable(&e.to_string(), 200)
                ))
            })?;
            if n == 0 {
                return Ok(got);
            }
            got += n as u64;
            if got > max {
                return answer(format!("{}: more than {max} bytes", shown(url)));
            }
            take(&buf[..n]).map_err(Error::Answer)?;
        }
    }
}

/// A file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    /// The hash GitHub gives it, hex.
    pub digest: Option<String>,
}

/// A release as the API describes it, unchecked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    /// Its page.
    pub page: Option<String>,
    /// Not published, or published as a preview.
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

impl Release {
    /// The file named exactly `name`.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// The release the API at `api_url` names.
pub fn latest(client: &Client, api_url: &str) -> Result<Release, Error> {
    let at = shown(api_url);
    let text = client.text(api_url, MAX_JSON)?;
    let j = Json::parse(&text).or_else(|e| answer(format!("{at}: {}", printable(&e, 200))))?;
    let text = |j: &Json, k: &str| j.get(k).and_then(Json::as_str).map(str::to_string);
    let is = |k: &str| j.get(k).and_then(Json::as_bool).unwrap_or(false);
    let Some(tag) = text(&j, "tag_name") else {
        return answer(format!("{at}: no tag_name"));
    };
    let assets = j.get("assets").and_then(Json::items).unwrap_or(&[]);
    Ok(Release {
        tag,
        page: text(&j, "html_url"),
        draft: is("draft"),
        prerelease: is("prerelease"),
        assets: assets
            .iter()
            .filter_map(|a| {
                Some(Asset {
                    name: text(a, "name")?,
                    url: text(a, "browser_download_url")?,
                    size: a.get("size").and_then(Json::as_u64),
                    digest: text(a, "digest")
                        .and_then(|d| d.strip_prefix("sha256:").map(str::to_ascii_lowercase)),
                })
            })
            .collect(),
    })
}

/// The SHA-256 `release` publishes for `asset`: from its sums file, the asset named `sums`; the
/// one GitHub gives the asset must not be another. `None`: the release has no sums file.
pub fn published_sha256(
    client: &Client,
    release: &Release,
    asset: &Asset,
    sums: &str,
) -> Result<Option<String>, Error> {
    let Some(s) = release.asset(sums) else {
        return Ok(None);
    };
    let tag = printable(&release.tag, 40);
    let name = printable(&asset.name, 80);
    let Some(p) = sum_for(&client.text(&s.url, MAX_SUMS)?, &asset.name) else {
        return answer(format!("{sums} of {tag} lists no {name}"));
    };
    match &asset.digest {
        Some(d) if *d != p => answer(format!(
            "release {tag}: {sums} says {p}, the asset's digest {}",
            printable(d, 64)
        )),
        _ => Ok(Some(p)),
    }
}

/// The SHA-256 a sums file gives `name` (`<hex>  <name>` lines, `*` before a binary file's name
/// allowed).
pub fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Lowercase hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// SHA-256 (FIPS 180-4) of what [`Sha256::update`] was given.
#[derive(Clone, Debug)]
pub struct Sha256 {
    h: [u32; 8],
    /// The bytes of a block not yet full.
    rest: Vec<u8>,
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Sha256 {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            rest: Vec::with_capacity(64),
            len: 0,
        }
    }
}

impl Sha256 {
    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.rest.is_empty() {
            let n = data.len().min(64 - self.rest.len());
            self.rest.extend_from_slice(&data[..n]);
            data = &data[n..];
            if let Some(b) = self.rest.first_chunk::<64>() {
                block(&mut self.h, b);
                self.rest.clear();
            }
        }
        let (blocks, rest) = data.as_chunks::<64>();
        for b in blocks {
            block(&mut self.h, b);
        }
        self.rest.extend_from_slice(rest);
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len * 8;
        let mut end = std::mem::take(&mut self.rest);
        end.push(0x80);
        while end.len() % 64 != 56 {
            end.push(0);
        }
        end.extend_from_slice(&bits.to_be_bytes());
        for b in end.as_chunks::<64>().0 {
            block(&mut self.h, b);
        }
        let mut out = [0u8; 32];
        for (o, x) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.h) {
            *o = x.to_be_bytes();
        }
        out
    }
}

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::default();
    s.update(data);
    s.finish()
}

/// One block of SHA-256.
fn block(h: &mut [u32; 8], block: &[u8; 64]) {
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
    let mut v = *h;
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
    fn sha256_does_not_depend_on_the_pieces() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let whole = sha256(&data);
        for n in [1, 3, 55, 63, 64, 65, 127, 200, 999] {
            let mut s = Sha256::default();
            data.chunks(n).for_each(|c| s.update(c));
            assert_eq!(s.finish(), whole, "pieces of {n}");
        }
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

    #[test]
    fn only_the_releases_own_addresses_are_used() {
        let github = Client::new(
            "https://api.github.com/repos/a/b/releases/latest",
            Duration::from_secs(1),
        );
        for u in [
            "https://github.com/a/b/releases/download/v1/x.zip",
            "https://GitHub.com:443/x",
            "https://api.github.com/x",
            "https://release-assets.githubusercontent.com/x?sig=1",
            "https://objects.githubusercontent.com/x",
        ] {
            assert!(github.allowed(u).is_ok(), "{u}");
        }
        for u in [
            "http://github.com/x",
            "https://github.com:8443/x",
            "https://github.com.example.com/x",
            "https://example.com/github.com",
            "https://github.com@elsewhere/x",
            "https://@github.com/x",
            "https://raw.githubusercontent.com/x",
            "https://gist.github.com/x",
            "http://127.0.0.1/x",
            "file:///etc/passwd",
            "ftp://github.com/x",
            "//github.com/x",
            "/x",
            "",
            "https://github.com/a b",
        ] {
            assert!(
                matches!(github.allowed(u), Err(Error::Answer(_))),
                "{u} was allowed"
            );
        }
        // another server in the API's place: it and GitHub, no third one
        let own = Client::new("http://127.0.0.1:8000/latest", Duration::from_secs(1));
        assert!(own.allowed("http://127.0.0.1:8000/x").is_ok());
        assert!(own.allowed("https://github.com/x").is_ok());
        assert!(own.allowed("http://127.0.0.1:8001/x").is_err());
        assert!(own.allowed("https://127.0.0.1:8000/x").is_err());
        assert!(own.allowed("https://example.com/x").is_err());
    }

    #[test]
    fn text_from_the_network_is_cut_and_cleaned() {
        assert_eq!(printable("v1.2", 10), "v1.2");
        assert_eq!(printable("a\nb\u{202e}c\u{1b}[1m", 20), "a?b?c?[1m");
        assert_eq!(printable(&"x".repeat(50), 4), "xxxx...");
    }
}
