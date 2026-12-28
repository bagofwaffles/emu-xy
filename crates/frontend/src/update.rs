//! The check for a newer emu-xy (`docs/frontend.md`, "Updates"): once a day the window asks
//! GitHub for the project's latest release, says so when it is newer than the one running, and on
//! a click downloads this computer's package into the Downloads folder, checked against the
//! release's `SHA256SUMS.txt`. Nothing is installed and nothing downloaded is run.
//!
//! [`Updater`] is the state, with all that waits (the network, the disk) on helper threads;
//! `crate::gui::update` draws its [`Notice`], and the Settings window its [`Report`]. What the
//! release says is untrusted (`cli::release`): of its text only a version ([`Version::of_tag`])
//! gets past [`latest`], and file names and the page's address are made here from that.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cli::release::{self, hex, published_sha256, Client, Sha256};

/// The GitHub API's latest release of the project (drafts and previews are never it).
pub const LATEST_URL: &str = "https://api.github.com/repos/bagofwaffles/emu-xy/releases/latest";

/// The release's file with the hashes (`.github/workflows/release.yml`).
const SUMS: &str = "SHA256SUMS.txt";

/// How long after the window opens the first look is, and how often it looks whether a check is
/// due.
const FIRST_LOOK: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_secs(3600);

/// Seconds from a check to the next one, and from one that did not reach the server.
const DAY: u64 = 24 * 3600;
const HOUR: u64 = 3600;

/// The largest package taken (one is about 10 MB).
const MAX_PACKAGE: u64 = 256 << 20;

/// A release's version, MAJOR.MINOR.N.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// From `MAJOR.MINOR.N`: three decimal numbers of at most 9 digits, without leading zeros,
    /// and nothing else.
    pub fn parse(s: &str) -> Option<Version> {
        let number = |t: &str| {
            let plain = !t.is_empty() && t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit());
            (plain && (t == "0" || !t.starts_with('0'))).then(|| t.parse().ok())?
        };
        let mut p = s.split('.');
        let v = Version(number(p.next()?)?, number(p.next()?)?, number(p.next()?)?);
        p.next().is_none().then_some(v)
    }

    /// From a release's tag, `vMAJOR.MINOR.N`.
    pub fn of_tag(tag: &str) -> Option<Version> {
        Version::parse(tag.strip_prefix('v')?)
    }

    /// The release's page on GitHub.
    pub fn page(self) -> String {
        format!("https://github.com/bagofwaffles/emu-xy/releases/tag/v{self}")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The end of the package's name for this computer (`docs/release.md`), `None` where the
/// releases have none.
pub const PACKAGE: Option<&str> = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-arm64")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("windows-x86_64")
} else {
    None
};

/// What the updater works with.
#[derive(Clone, Debug)]
pub struct Config {
    /// The latest-release address; `None`: nobody is asked (a scripted run).
    pub api: Option<String>,
    /// The file with the time of the next check and the version skipped, `update.txt` in the
    /// per-user folder.
    pub store: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    /// [`PACKAGE`].
    pub package: Option<&'static str>,
    /// The version running; `None`: the build does not know (`host::VERSION_COUNTED`).
    pub running: Option<Version>,
    pub first_look: Duration,
}

/// Whether `u` may stand for the API's address: https, or http on this computer.
fn test_url(u: &str) -> bool {
    let Some((scheme, rest)) = u.split_once("://") else {
        return false;
    };
    let at = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = at.rsplit_once(':').map_or(at, |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            at
        }
    });
    let local = ["127.0.0.1", "localhost", "[::1]"].contains(&host);
    !at.contains('@') && (scheme == "https" || (scheme == "http" && local))
}

impl Config {
    /// The window's, with the environment `var` gives: `EMU_XY_UPDATE_URL` in place of
    /// [`LATEST_URL`], `EMU_XY_DOWNLOADS_DIR` in place of the Downloads folder (both for tests).
    /// A `scripted` run asks nobody unless it is given the address.
    pub fn from_env(var: &dyn Fn(&str) -> Option<std::ffi::OsString>, scripted: bool) -> Config {
        let var = |k: &str| var(k).filter(|v| !v.is_empty());
        let api = match var("EMU_XY_UPDATE_URL") {
            Some(u) => u.into_string().ok().filter(|u| test_url(u)),
            None => (!scripted).then(|| LATEST_URL.to_string()),
        };
        Config {
            api,
            store: board::boot::config_dir_from(&var).map(|d| d.join("update.txt")),
            downloads: var("EMU_XY_DOWNLOADS_DIR")
                .map(PathBuf::from)
                .or_else(|| Some(crate::capture::home()?.join("Downloads"))),
            package: PACKAGE,
            running: host::VERSION_COUNTED
                .then(|| Version::parse(host::VERSION))
                .flatten(),
            first_look: FIRST_LOOK,
        }
    }
}

/// Whether `EMU_XY_NO_UPDATE_CHECK` turns the automatic check off (set, and not to 0).
pub fn off_in_env(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    var("EMU_XY_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty() && v != "0")
}

/// `update.txt`: `name = value` lines; one that cannot be read is as if it were not there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Store {
    /// No automatic check before this (Unix seconds).
    next_check: u64,
    skipped: Option<Version>,
}

impl Store {
    fn load(p: &Path) -> Store {
        let mut s = Store::default();
        for l in std::fs::read_to_string(p).unwrap_or_default().lines() {
            match l.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("next_check", v)) => s.next_check = v.parse().unwrap_or(0),
                Some(("skipped", v)) => s.skipped = Version::parse(v),
                _ => {}
            }
        }
        s
    }

    /// Change the file, through a temporary one renamed over it.
    fn change(p: Option<&Path>, f: impl FnOnce(&mut Store)) -> Result<(), String> {
        let p = p.ok_or(board::boot::NO_CONFIG_DIR)?;
        let mut s = Store::load(p);
        f(&mut s);
        let mut t = format!(
            "# emu-xy's check for a newer release (written by the window)\nnext_check = {}\n",
            s.next_check
        );
        if let Some(v) = s.skipped {
            t.push_str(&format!("skipped = {v}\n"));
        }
        let write = || {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = p.with_extension("txt.tmp");
            std::fs::write(&tmp, t)?;
            std::fs::rename(&tmp, p)
        };
        write().map_err(|e| format!("{}: {e}", p.display()))
    }

    /// Whether a check is due at `now`. A time further off than a check ever sets it is a clock
    /// that was wrong.
    fn due(&self, now: u64) -> bool {
        now >= self.next_check || self.next_check > now + DAY
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A release's package for this computer: its name, made here, and the release it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Package {
    name: String,
    release: release::Release,
}

/// A release that was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub version: Version,
    package: Option<Package>,
}

impl Found {
    /// One with nothing to download (tests, the `ui_shot` example).
    pub fn new(version: Version) -> Found {
        Found {
            version,
            package: None,
        }
    }

    /// One with a package for this computer, which is nowhere (tests, the `ui_shot` example).
    pub fn sample(version: Version) -> Found {
        let release = release::Release {
            tag: format!("v{version}"),
            page: None,
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        };
        let name = "emu-xy.zip".into();
        Found {
            version,
            package: Some(Package { name, release }),
        }
    }

    /// There is a package for this computer.
    pub fn can_download(&self) -> bool {
        self.package.is_some()
    }
}

/// What the Settings window says of the check.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Report {
    /// None since the window opened.
    #[default]
    None,
    Asking,
    /// The latest release is this one, no newer than the one running.
    UpToDate(Version),
    Newer(Version),
    /// The latest release, in a build that does not know its own version.
    Unknown(Version),
    /// Only for a check the user asked for.
    Failed(String),
}

/// What the notice under the unit shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Notice {
    #[default]
    None,
    /// A newer release.
    Found(Found),
    /// Its download: bytes so far, of the total when the release says it.
    Downloading {
        found: Found,
        got: u64,
        total: Option<u64>,
    },
    /// The package is here; `had`: it was already.
    Ready {
        found: Found,
        file: PathBuf,
        had: bool,
    },
    Failed {
        found: Found,
        why: String,
    },
}

/// The state the window and the helper threads share.
#[derive(Debug, Default)]
struct State {
    report: Report,
    notice: Notice,
    /// A check is under way, and whether the user asked for it.
    asking: bool,
    asked: bool,
    download: Option<Arc<Download>>,
}

/// A download under way.
#[derive(Debug, Default)]
struct Download {
    cancelled: AtomicBool,
    /// Its temporary file, once there is one.
    part: Mutex<Option<PathBuf>>,
}

impl Download {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Delete the temporary file, if it is there.
    fn clean(&self) {
        if let Some(p) = lock(&self.part).take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called from a helper thread when the window has something new to show.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The check and the download, for a window.
pub struct Updater {
    cfg: Arc<Config>,
    state: Arc<Mutex<State>>,
    wake: Wake,
    next_look: Instant,
}

impl Updater {
    pub fn new(cfg: Config) -> Updater {
        Updater {
            next_look: Instant::now() + cfg.first_look,
            cfg: Arc::new(cfg),
            state: Arc::default(),
            wake: Arc::new(|| {}),
        }
    }

    /// Call `wake` whenever there is something new to show.
    pub fn wake_with(&mut self, wake: Wake) {
        self.wake = wake;
    }

    /// To be called now and then (each frame): checks when a check is due and the setting is
    /// `on`. How long until it has something to do.
    pub fn tick(&mut self, on: bool) -> Option<Duration> {
        let c = &self.cfg;
        // without a place for the time of the last one, a check could not be kept to one a day
        if !on || c.api.is_none() || c.running.is_none() || c.store.is_none() {
            return None;
        }
        let left = self.next_look.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            return Some(left);
        }
        self.next_look = Instant::now() + LOOK_EVERY;
        self.look(false);
        Some(LOOK_EVERY)
    }

    /// The user asks for a check, due or not.
    pub fn check_now(&self) {
        self.look(true);
    }

    fn look(&self, asked: bool) {
        {
            let mut s = lock(&self.state);
            s.asked |= asked;
            if asked {
                s.report = Report::Asking;
            }
            if std::mem::replace(&mut s.asking, true) {
                return;
            }
        }
        let (cfg, state, wake) = (self.cfg.clone(), self.state.clone(), self.wake.clone());
        let r = std::thread::Builder::new()
            .name("emu-xy update check".into())
            .spawn(move || {
                let r = check(&cfg, &state);
                checked(&cfg, &state, r);
                wake();
            });
        if let Err(e) = r {
            checked(&self.cfg, &self.state, Some(Err(format!("{e}"))));
        }
    }

    pub fn report(&self) -> Report {
        lock(&self.state).report.clone()
    }

    pub fn notice(&self) -> Notice {
        lock(&self.state).notice.clone()
    }

    /// Download the package of the release the notice is of.
    pub fn download(&self) {
        let d = Arc::new(Download::default());
        let found = {
            let mut s = lock(&self.state);
            let (Notice::Found(f) | Notice::Failed { found: f, .. }) = &s.notice else {
                return;
            };
            let f = f.clone();
            let Some(p) = &f.package else { return };
            s.notice = Notice::Downloading {
                got: 0,
                total: p.release.asset(&p.name).and_then(|a| a.size),
                found: f.clone(),
            };
            s.download = Some(d.clone());
            f
        };
        let (cfg, state, wake) = (self.cfg.clone(), self.state.clone(), self.wake.clone());
        let (f, job) = (found.clone(), d.clone());
        let r = std::thread::Builder::new()
            .name("emu-xy update download".into())
            .spawn(move || {
                let r = fetch(&cfg, &state, &f, &job);
                job.clean();
                downloaded(&state, &job, f, r);
                wake();
            });
        if let Err(e) = r {
            downloaded(&self.state, &d, found, Err(format!("{e}")));
        }
    }

    /// Stop the download, whose temporary file goes; the notice is as before it.
    pub fn cancel(&self) {
        let d = {
            let mut s = lock(&self.state);
            if let Notice::Downloading { found, .. } = &s.notice {
                s.notice = Notice::Found(found.clone());
            }
            s.download.take()
        };
        if let Some(d) = d {
            d.cancelled.store(true, Ordering::SeqCst);
            d.clean();
        }
    }

    /// Say nothing more of the release the notice is of, nor of an older one.
    pub fn skip(&self) -> Result<(), String> {
        let v = match &lock(&self.state).notice {
            Notice::Found(f) | Notice::Failed { found: f, .. } => f.version,
            _ => return Ok(()),
        };
        self.close();
        Store::change(self.cfg.store.as_deref(), |s| s.skipped = Some(v))
            .map_err(|e| format!("emu-xy {v}: the skip is not saved: {e}"))
    }

    /// Put the notice away; the next check brings it back.
    pub fn close(&self) {
        let mut s = lock(&self.state);
        if !matches!(s.notice, Notice::Downloading { .. }) {
            s.notice = Notice::None;
        }
    }
}

/// The window closes: a download under way leaves nothing behind.
impl Drop for Updater {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Ask for the latest release, on a helper thread; `None`: no automatic check is due.
fn check(cfg: &Config, state: &Mutex<State>) -> Option<Result<Found, String>> {
    let store = cfg.store.as_deref();
    let now = unix_now();
    let due = store.is_some_and(|p| Store::load(p).due(now));
    if !due && !lock(state).asked {
        return None;
    }
    // written before the request, so that two windows, or one that crashes, do not ask again
    let saved = Store::change(store, |s| s.next_check = now + DAY);
    if saved.is_err() && !lock(state).asked {
        return None;
    }
    let r = latest(cfg);
    if let Err(release::Error::Unreachable(_)) = r {
        let _ = Store::change(store, |s| s.next_check = now + HOUR);
    }
    Some(r.map_err(String::from))
}

/// The latest release, from the API.
fn latest(cfg: &Config) -> Result<Found, release::Error> {
    let bad = |e: &str| release::Error::Answer(e.into());
    let api = cfg
        .api
        .as_deref()
        .ok_or_else(|| bad("this run does not use the network"))?;
    let client = Client::new(api, Duration::from_secs(30));
    let release = release::latest(&client, api)?;
    if release.draft || release.prerelease {
        return Err(bad("the latest release is a draft or a preview"));
    }
    let version = Version::of_tag(&release.tag).ok_or_else(|| {
        bad(&format!(
            "the latest release's tag is not a version: {}",
            release::printable(&release.tag, 40)
        ))
    })?;
    let name = cfg.package.map(|p| format!("emu-xy-{version}-{p}.zip"));
    let package = name
        .filter(|n| release.asset(n).is_some())
        .map(|name| Package { name, release });
    Ok(Found { version, package })
}

/// Take a check's outcome.
fn checked(cfg: &Config, state: &Mutex<State>, r: Option<Result<Found, String>>) {
    let skipped = cfg.store.as_deref().and_then(|p| Store::load(p).skipped);
    let mut s = lock(state);
    s.asking = false;
    let asked = std::mem::take(&mut s.asked);
    let found = match r {
        None => return,
        Some(Err(e)) => {
            // an automatic check fails in silence
            if asked {
                s.report = Report::Failed(e);
            }
            return;
        }
        Some(Ok(f)) => f,
    };
    let v = found.version;
    s.report = match cfg.running {
        None => Report::Unknown(v),
        Some(r) if v > r => Report::Newer(v),
        Some(_) => Report::UpToDate(v),
    };
    let newer = matches!(s.report, Report::Newer(_));
    let wanted = asked || skipped.is_none_or(|k| v > k);
    // a download, or its result, stays
    let free = !matches!(s.notice, Notice::Downloading { .. } | Notice::Ready { .. });
    if newer && wanted && free {
        s.notice = Notice::Found(found);
    }
}

/// Take a download's outcome, unless it was cancelled.
fn downloaded(
    state: &Mutex<State>,
    d: &Arc<Download>,
    found: Found,
    r: Result<(PathBuf, bool), String>,
) {
    let mut s = lock(state);
    if d.cancelled() || !s.download.as_ref().is_some_and(|x| Arc::ptr_eq(x, d)) {
        drop(s);
        if let Ok((file, false)) = r {
            let _ = std::fs::remove_file(file);
        }
        return;
    }
    s.download = None;
    s.notice = match r {
        Ok((file, had)) => Notice::Ready { found, file, had },
        Err(why) => Notice::Failed { found, why },
    };
}

/// The names a file is given, the first free one taken: `x.zip`, `x (2).zip`...
fn names(dir: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let (dir, stem, ext) = (dir.to_path_buf(), stem.to_string(), ext.to_string());
    (1..=99).map(move |n| match n {
        1 => dir.join(format!("{stem}.{ext}")),
        n => dir.join(format!("{stem} ({n}).{ext}")),
    })
}

/// Make a new file under the first free name of [`names`].
fn new_file(dir: &Path, name: &str) -> Result<(File, PathBuf), String> {
    for p in names(dir, name) {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
        {
            Ok(f) => return Ok((f, p)),
            // Windows refuses the name of a folder with "access is denied"
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    || std::fs::symlink_metadata(&p).is_ok() => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Err(format!("{}: no free name for {name}", dir.display()))
}

/// Whether the file `p` has this hash.
fn has_sha(p: &Path, sha: &str) -> bool {
    let read = || -> std::io::Result<bool> {
        if !std::fs::metadata(p)?.is_file() {
            return Ok(false);
        }
        let mut f = File::open(p)?.take(MAX_PACKAGE + 1);
        let mut h = Sha256::default();
        let mut buf = [0u8; 64 * 1024];
        loop {
            match f.read(&mut buf)? {
                0 => return Ok(hex(&h.finish()) == sha),
                n => h.update(&buf[..n]),
            }
        }
    };
    read().unwrap_or(false)
}

/// Download `found`'s package, on a helper thread: where it is, and whether it was there
/// already. Its temporary file is `job`'s, who deletes it.
fn fetch(
    cfg: &Config,
    state: &Mutex<State>,
    found: &Found,
    job: &Arc<Download>,
) -> Result<(PathBuf, bool), String> {
    let (Some(p), Some(api)) = (&found.package, &cfg.api) else {
        return Err("there is no package for this computer".into());
    };
    let name = &p.name;
    let dir = cfg.downloads.as_deref().ok_or("no Downloads folder")?;
    let asset = p.release.asset(name).ok_or("the package is gone")?;
    let client = Client::new(api, Duration::from_secs(3600));
    let sha = published_sha256(&client, &p.release, asset, SUMS)?
        .ok_or_else(|| format!("the release has no {SUMS} to check it against; not downloaded"))?;
    if asset.size.is_some_and(|n| n > MAX_PACKAGE) {
        return Err(format!("{name} is larger than {} MB", MAX_PACKAGE >> 20));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if let Some(had) = names(dir, name)
        .take_while(|p| p.exists())
        .find(|p| has_sha(p, &sha))
    {
        return Ok((had, true));
    }
    let (mut file, part) = new_file(dir, &format!("{name}.part"))?;
    *lock(&job.part) = Some(part.clone());
    let mut h = Sha256::default();
    let mut got = 0u64;
    client.download(&asset.url, asset.size.unwrap_or(MAX_PACKAGE), &mut |b| {
        // also when it was cancelled before the file was `job`'s
        if job.cancelled() {
            return Err("cancelled".into());
        }
        file.write_all(b)
            .map_err(|e| format!("{}: {e}", part.display()))?;
        h.update(b);
        got += b.len() as u64;
        if let Notice::Downloading { got: g, .. } = &mut lock(state).notice {
            *g = got;
        }
        Ok(())
    })?;
    file.sync_all()
        .map_err(|e| format!("{}: {e}", part.display()))?;
    drop(file);
    if job.cancelled() {
        return Err("cancelled".into());
    }
    if hex(&h.finish()) != sha {
        return Err(format!(
            "Its SHA-256 is not the one {SUMS} gives. The file was deleted"
        ));
    }
    // the name is taken with an empty file of ours first: a rename alone would replace another's
    let (_, to) = new_file(dir, name)?;
    std::fs::rename(&part, &to).map_err(|e| {
        let _ = std::fs::remove_file(&to);
        format!("{}: {e}", to.display())
    })?;
    lock(&job.part).take();
    Ok((to, false))
}
