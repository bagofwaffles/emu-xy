//! The emulated unit keeps what it saves (`docs/frontend.md`, "Storage", "The unit's own
//! writes"): what the OS writes to the card's user area goes to the storage file
//! ([`crate::storage`]) as the window runs and when it quits.
//!
//! **What counts.** The OS writes its log to the card about once a second for as long as it
//! runs, and some files at every boot. So the card is compared with what the next start would
//! come up with anyway, file by file (`images::changes`), its log and temporary folders
//! ([`skip`]) left out: a run in which nobody saved anything writes nothing, the storage file
//! stays as it is, and with it the fast-start snapshot that is keyed on it.
//!
//! **Who does it.** A thread per machine ([`Keeper`]) holds a copy of the card's changes, which
//! the emulation thread brings up to date about once a second (the sectors written since), and
//! does the comparing and the writing; the emulation thread waits for the disk only when the
//! machine is about to go ([`Keeper::flush`]: quit, restart, reload, an edit in the Storage
//! tab). [`Pacing`] says when a running machine is saved.
//!
//! **Files.** The storage file is replaced whole ([`replace`]); the one the session started on
//! stays beside it as `….previous.emmc`, and the one from before a snapshot was loaded as
//! `….before-snapshot.emmc`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use devices::rsi::{CardDelta, CardHandle, CardStore};
use images::card::{CardRead, Volume};
use images::changes::{self, Change, Skipped, What};
use images::emmc::{EmmcImage, Partition, SECTOR, YAFFS_SECTORS};

/// How often the emulation thread hands over what was written.
const HAND_OVER: Duration = Duration::from_secs(1);
/// How often the thread compares, while something is being written.
const LOOK: Duration = Duration::from_secs(2);
/// How long [`Keeper::flush`] waits for the save before the machine goes without it.
const FLUSH_WAIT: Duration = Duration::from_secs(60);

/// The paths on the yaffs2 volume that are not worth a save, and are not stored: the OS's log
/// (some 2.5 MB a minute, never pruned) and its temporary folder.
pub fn skip(path: &str) -> bool {
    ["logs", "tmp"].iter().any(|d| {
        path.strip_prefix(d)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    })
}

/// The storage file the session started on, beside it.
pub fn previous(path: &Path) -> PathBuf {
    path.with_extension("previous.emmc")
}

/// The storage file as it was when a snapshot was loaded (or the guest rewound), beside it.
pub fn before_snapshot(path: &Path) -> PathBuf {
    path.with_extension("before-snapshot.emmc")
}

/// The copies [`before_snapshot`] made earlier, one place further: the last three stay.
fn older_snapshots(path: &Path) {
    let first = before_snapshot(path);
    let at = |n: u32| path.with_extension(format!("before-snapshot-{n}.emmc"));
    if first.is_file() {
        let _ = std::fs::rename(at(2), at(3));
        let _ = std::fs::rename(&first, at(2));
    }
}

/// Keep the file at `path` as `copy` too, replacing what is there; nothing without one. A hard
/// link where the file system has them (the storage file is only ever replaced, never written
/// in place), else a copy.
pub fn set_aside(path: &Path, copy: &Path) -> std::io::Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let tmp = copy.with_extension("emmc.link");
    let _ = std::fs::remove_file(&tmp);
    let r = std::fs::hard_link(path, &tmp)
        .or_else(|_| std::fs::copy(path, &tmp).map(|_| ()))
        .and_then(|()| std::fs::rename(&tmp, copy));
    // renaming one name of a file onto another of the same file does nothing
    let _ = std::fs::remove_file(&tmp);
    r
}

/// Write `card`'s user area to the storage file at `path`, and the note naming the board file
/// `board` beside it. It is written whole and on the disk under a temporary name before it
/// takes the place of the old one, so whatever happens there is one good file; each of `keep`
/// becomes a copy of the old one first ([`set_aside`]).
pub fn replace(
    path: &Path,
    card: &EmmcImage,
    board: &str,
    keep: &[PathBuf],
) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut user = EmmcImage::new(card.geometry);
    user.set_partition(Partition::User, card.partition(Partition::User).clone());
    let tmp = path.with_extension(format!("emmc.tmp{}", std::process::id()));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(&user.to_bytes())?;
            f.sync_all()
        })
        .and_then(|()| {
            keep.iter().try_for_each(|k| {
                if *k == before_snapshot(path) {
                    older_snapshots(path);
                }
                set_aside(path, k)
            })
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    NO_START.store(true, Ordering::Release);
    let note = format!(
        "# emu-xy: the emulated unit's storage (yaffs2 and FAT volumes) for this board file.\n\
         # The window writes it when the unit saves something and when files are added or\n\
         # deleted in the Storage tab. Beside it: .previous.emmc, the storage before the last\n\
         # session, edit or reset that changed it; .before-snapshot.emmc, the storage before a\n\
         # snapshot was loaded (-2 and -3: earlier ones). To go back to one, quit emu-xy and give it this file's name.\n\
         board = {board}\n"
    );
    // for a person looking at the folder; the storage is written
    let _ = std::fs::write(path.with_extension("txt"), note);
    Ok(())
}

/// The storage files whose state from before this run of the emulator is set aside already
/// ([`previous`]): once a run, whatever is restarted in it.
static ASIDE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn is_aside(path: &Path) -> bool {
    ASIDE.lock().is_ok_and(|s| s.contains(path))
}

fn now_aside(path: &Path) {
    if let Ok(mut s) = ASIDE.lock() {
        s.insert(path.to_path_buf());
    }
}

/// [`replace`] for an edit of the Storage tab: the file as it was before the machine stopped
/// for it (`first`) becomes [`previous`].
pub fn replace_edited(
    path: &Path,
    card: &EmmcImage,
    board: &str,
    first: bool,
) -> std::io::Result<()> {
    let keep = [previous(path)];
    replace(path, card, board, &keep[..usize::from(first)])?;
    now_aside(path);
    Ok(())
}

/// Back to the factory storage: the storage file, if there is one, becomes [`previous`] (which
/// `Ok(true)` says).
pub fn reset(path: &Path) -> std::io::Result<bool> {
    match std::fs::rename(path, previous(path)) {
        Ok(()) => {
            now_aside(path);
            NO_START.store(true, Ordering::Release);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Remove what a killed emulator left of a storage file it was writing at `path` (temporary
/// files no one has written to for ten minutes).
fn remove_leftovers(path: &Path) {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else {
        return;
    };
    let start = format!("{}.emmc.tmp", stem.to_string_lossy());
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(600)));
        if old && e.file_name().to_string_lossy().starts_with(&start) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The note beside the storage file at `path` that a process is preparing the next start on it
/// (`emu-xy-gui --prepare-start`); it ends when the note is gone.
pub fn preparing(path: &Path) -> PathBuf {
    path.with_extension("preparing")
}

/// Set while the storage as it is on the disk has no fast-start snapshot.
static NO_START: AtomicBool = AtomicBool::new(false);

/// Whether this process changed the storage and no machine has written its fast-start snapshot
/// ([`crate::fast_start`]) since: the next start would boot from reset.
pub fn next_start_is_slow() -> bool {
    NO_START.load(Ordering::Acquire)
}

/// A machine that started on the storage as it is has restored or written its fast-start
/// snapshot.
pub fn has_start() {
    NO_START.store(false, Ordering::Release);
}

/// When a running machine is saved: once what differs has stayed the same for [`Pacing::QUIET`]
/// (the OS is done writing it, and a power cut then would lose nothing), or has kept changing
/// for [`Pacing::LONGEST`]; and not within [`Pacing::APART`] of the last save, since each
/// writes the whole file (some 134 MB with the factory content).
#[derive(Debug, Default)]
pub struct Pacing {
    since: Option<Instant>,
    same: Option<(u64, Instant)>,
    last: Option<Instant>,
}

impl Pacing {
    pub const QUIET: Duration = Duration::from_secs(3);
    pub const LONGEST: Duration = Duration::from_secs(30);
    pub const APART: Duration = Duration::from_secs(60);

    /// A look at `now` found the differences whose fingerprint is `print` (`None`: none).
    /// Whether to save.
    pub fn look(&mut self, now: Instant, print: Option<u64>) -> bool {
        let Some(p) = print else {
            (self.since, self.same) = (None, None);
            return false;
        };
        let since = *self.since.get_or_insert(now);
        let same = match self.same {
            Some((q, t)) if q == p => t,
            _ => {
                self.same = Some((p, now));
                now
            }
        };
        (now - same >= Pacing::QUIET || now - since >= Pacing::LONGEST)
            && self.last.is_none_or(|t| now - t >= Pacing::APART)
    }

    /// A save was made, or tried, at `now`.
    pub fn saved(&mut self, now: Instant) {
        *self = Pacing {
            last: Some(now),
            ..Pacing::default()
        };
    }

    /// The save at `now` did not work: again after [`Pacing::APART`], though nothing changes.
    pub fn failed(&mut self, now: Instant) {
        self.since = Some(now);
    }

    /// Whether something waits to be saved, so that a look is due though nothing was written.
    pub fn waiting(&self) -> bool {
        self.since.is_some()
    }
}

/// The card's changes since it was loaded, by user-area LBA.
type Changes = BTreeMap<u64, Arc<[u8]>>;

/// A card: the one loaded with the changes `.1`.
struct View<'a>(&'a EmmcImage, &'a Changes);

impl CardRead for View<'_> {
    fn read(&self, lba: u64, buf: &mut [u8]) {
        for (i, s) in buf.chunks_mut(SECTOR).enumerate() {
            let l = lba + i as u64;
            match self.1.get(&l) {
                Some(v) => s.copy_from_slice(&v[..s.len()]),
                None => self.0.read(Partition::User, l, s),
            }
        }
    }
}

enum Msg {
    /// What was written.
    Delta(CardDelta),
    /// Save from now on. `as_it_is`: the card as it stands is what the next start comes up
    /// with; else the card as loaded is.
    On { as_it_is: bool },
    /// Save nothing from now on.
    Off,
    /// Save now if anything differs, then answer whether the storage has everything.
    Flush(Option<Sender<bool>>),
    /// The guest is now another one, with an older card (a snapshot, a rewind).
    Loaded,
    /// The machine is gone.
    End,
}

/// The thread's side.
struct Worker {
    base: Arc<EmmcImage>,
    live: Changes,
    /// What the next start comes up with: the storage file, or the card at the fast-start mark.
    clean: Changes,
    /// What differed at the last look, by volume (as [`Volume::ALL`]), and the sectors written
    /// since; `None`: to be compared again.
    found: [Option<Vec<Change>>; 2],
    fresh: BTreeSet<u64>,
    /// The log's files, for telling that only they were written.
    log: Skipped,
    on: bool,
    path: PathBuf,
    board: String,
    out: Sender<String>,
    pacing: Pacing,
    /// A snapshot was loaded and nothing saved since: the next save replaces the storage of
    /// another time.
    loaded: bool,
    /// The storage file as this session read or wrote it.
    known: Option<(u64, SystemTime)>,
}

fn stamp(p: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// What was saved, for the status line: `projects/user/a.xy and 2 more`.
fn named(c: &[Change]) -> String {
    // the folder a new file came with is no news
    let files: Vec<&Change> = c
        .iter()
        .filter(|x| {
            !c.iter().any(|y| {
                y.path
                    .strip_prefix(&x.path)
                    .is_some_and(|r| r.starts_with('/'))
            })
        })
        .collect();
    let first = files.first().map_or(String::new(), |c| match c.what {
        _ if c.path.is_empty() => format!("the {} volume", c.volume.name()),
        What::Removed => format!("{} deleted", c.path),
        _ => c.path.clone(),
    });
    match files.len() {
        0 | 1 => first,
        n => format!("{first} and {} more", n - 1),
    }
}

impl Worker {
    fn delta(&mut self, d: CardDelta) {
        if d.whole {
            self.live.clear();
            self.found = [None, None];
        }
        let user = Partition::User as u8;
        for ((p, l), v) in d.sectors {
            if p == user {
                self.fresh.insert(l);
                self.live.insert(l, v);
            }
        }
    }

    /// The sectors that may differ between the clean card and the live one.
    fn touched(&self) -> Vec<u64> {
        let mut t: Vec<u64> = self
            .live
            .iter()
            .filter(|(l, v)| {
                !self
                    .clean
                    .get(l)
                    .is_some_and(|c| Arc::ptr_eq(c, v) || c == *v)
            })
            .map(|(l, _)| *l)
            .collect();
        t.extend(self.clean.keys().filter(|l| !self.live.contains_key(l)));
        t.sort_unstable();
        t
    }

    /// The card as it stands is the clean one from now on.
    fn now_clean(&mut self) {
        self.clean = self.live.clone();
        self.found = [None, None];
    }

    /// What differs from the clean card, the log aside.
    fn differs(&mut self) -> Vec<Change> {
        let fresh: Vec<u64> = std::mem::take(&mut self.fresh).into_iter().collect();
        let (yaffs, fat) = fresh.split_at(fresh.partition_point(|&l| l < YAFFS_SECTORS));
        let live = View(&self.base, &self.live);
        // the OS writes its log all the time and the rest seldom
        if !self.log.have(&live, yaffs) {
            self.found[0] = None;
        }
        if !fat.is_empty() {
            self.found[1] = None;
        }
        if self.found.iter().any(Option::is_none) {
            let t = self.touched();
            let clean = View(&self.base, &self.clean);
            for (found, v) in self.found.iter_mut().zip(Volume::ALL) {
                if found.is_some() {
                    continue;
                }
                if v == Volume::Yaffs {
                    self.log = Skipped::new(&live, &skip);
                }
                let d = changes::diff(&clean, &live, v, &t, &skip);
                *found = Some(d.unwrap_or_else(|e| {
                    // a volume caught half written: look again later, save it at a flush
                    vec![Change {
                        volume: v,
                        path: String::new(),
                        what: What::Changed,
                        hash: e.0.len() as u64 ^ t.len() as u64,
                    }]
                }));
            }
        }
        self.found.iter().flatten().flatten().cloned().collect()
    }

    fn save(&mut self, what: &[Change]) -> bool {
        let now = Instant::now();
        self.pacing.saved(now);
        let view = View(&self.base, &self.live);
        let all: Vec<u64> = self.live.keys().copied().collect();
        let img = changes::keep(&self.base, &view, &all, &skip).unwrap_or_else(|e| {
            eprintln!("emu-xy-gui: storage: {e}; the card is stored as it stands, log and all");
            changes::copy_all(&self.base, &view, &all)
        });
        let mut keep = Vec::new();
        // another emulator on this board file wrote it meanwhile: not lost either
        let theirs = stamp(&self.path) != self.known;
        if !is_aside(&self.path) || theirs {
            keep.push(previous(&self.path));
        }
        if self.loaded {
            keep.push(before_snapshot(&self.path));
        }
        let line = match replace(&self.path, &img, &self.board, &keep) {
            Ok(()) => {
                now_aside(&self.path);
                let mut line = format!("storage: saved {}", named(what));
                if std::mem::take(&mut self.loaded) {
                    let kept = before_snapshot(&self.path);
                    line += &format!(
                        "; the storage before the snapshot was loaded is kept as {}",
                        kept.display()
                    );
                } else if theirs {
                    let kept = previous(&self.path);
                    line += &format!("; another window's storage is kept as {}", kept.display());
                }
                self.now_clean();
                format!("{line} ({} ms)", now.elapsed().as_millis())
            }
            Err(e) => {
                self.pacing.failed(now);
                format!(
                    "storage: NOT SAVED: {}: {e}; the file is as it was, trying again in {} s",
                    self.path.display(),
                    Pacing::APART.as_secs()
                )
            }
        };
        self.known = stamp(&self.path);
        let _ = self.out.send(line);
        !self.pacing.waiting()
    }

    fn run(mut self, rx: Receiver<Msg>) {
        let mut looked = Instant::now();
        let mut news = false;
        loop {
            let wait = if news || self.pacing.waiting() {
                LOOK.saturating_sub(looked.elapsed())
            } else {
                Duration::from_secs(3600)
            };
            match rx.recv_timeout(wait) {
                Ok(Msg::Delta(d)) => {
                    self.delta(d);
                    news = true;
                }
                Ok(Msg::On { as_it_is }) => {
                    self.on = true;
                    if as_it_is {
                        self.now_clean();
                    }
                }
                Ok(Msg::Off) => self.on = false,
                Ok(Msg::End) => return,
                Ok(Msg::Loaded) => {
                    self.now_clean();
                    self.pacing = Pacing::default();
                    self.loaded = true;
                }
                Ok(Msg::Flush(done)) => {
                    let d = if self.on { self.differs() } else { Vec::new() };
                    let ok = d.is_empty() || self.save(&d);
                    if let Some(tx) = done {
                        let _ = tx.send(ok);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if (news || self.pacing.waiting()) && looked.elapsed() >= LOOK {
                (looked, news) = (Instant::now(), false);
                if self.on {
                    let d = self.differs();
                    let print = d.iter().fold(d.len() as u64, |h, c| {
                        h.rotate_left(7) ^ c.hash ^ c.path.len() as u64
                    });
                    if self.pacing.look(looked, (!d.is_empty()).then_some(print)) {
                        self.save(&d);
                    }
                }
            }
        }
    }
}

/// The keepers running, for [`flush_all`].
static RUNNING: Mutex<Vec<(u64, Sender<Msg>)>> = Mutex::new(Vec::new());

/// Save what every machine's keeper has, now (SIGINT, SIGTERM: at most [`HAND_OVER`] behind the
/// machine).
pub fn flush_all() {
    let list = RUNNING.lock().map(|l| l.clone()).unwrap_or_default();
    for (_, tx) in list {
        let (done, wait) = channel();
        if tx.send(Msg::Flush(Some(done))).is_ok() {
            let _ = wait.recv_timeout(FLUSH_WAIT);
        }
    }
}

/// Where a machine is with its saves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Booting, to the mark (guest ns): what the OS writes at every boot is not a change.
    Boot(u64),
    On,
    /// Not any more, on this machine.
    Off,
}

/// The emulation thread's side of a machine's saves.
pub struct Keeper {
    tx: Sender<Msg>,
    state: State,
    /// Before [`Keeper::off`].
    was: State,
    revision: u64,
    last: Instant,
}

impl Keeper {
    /// Keep the changes of `card` in the storage file at `path`, for the board file `board`;
    /// lines for the status bar go to `out`. `mark_ns`: the guest time by which the OS has
    /// booted (the fast start's mark), `None` for a machine restored there: the card as it
    /// stands is where it starts.
    pub fn new(
        card: &CardHandle,
        path: &Path,
        board: &str,
        mark_ns: Option<u64>,
        out: Sender<String>,
    ) -> std::io::Result<Keeper> {
        let mut c = card.borrow_mut();
        c.track_changes();
        let (tx, rx) = channel();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let w = Worker {
            base: c.base(),
            live: Changes::new(),
            clean: Changes::new(),
            found: [None, None],
            fresh: BTreeSet::new(),
            log: Skipped::default(),
            on: false,
            path: path.to_path_buf(),
            board: board.to_string(),
            out,
            pacing: Pacing::default(),
            loaded: false,
            known: stamp(path),
        };
        std::thread::Builder::new()
            .name("emu-xy storage".into())
            .spawn(move || {
                remove_leftovers(&w.path);
                w.run(rx);
                if let Ok(mut l) = RUNNING.lock() {
                    l.retain(|(i, _)| *i != id);
                }
            })?;
        if let Ok(mut l) = RUNNING.lock() {
            l.push((id, tx.clone()));
        }
        let mut k = Keeper {
            tx,
            state: mark_ns.map_or(State::On, State::Boot),
            was: State::Off,
            revision: 0,
            last: Instant::now(),
        };
        if k.state == State::On {
            k.hand_over(&mut c);
            k.send(Msg::On { as_it_is: true });
        }
        Ok(k)
    }

    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
    }

    /// The sectors written since the last time.
    fn hand_over(&mut self, c: &mut CardStore) {
        self.last = Instant::now();
        self.revision = c.revision();
        self.send(Msg::Delta(c.take_changed()));
    }

    /// The boot is over: from here on what differs is saved. With `touched` (something reached
    /// the guest before the mark) all the boot wrote counts, since some of it may be the
    /// user's; else none of it.
    fn booted(&mut self, c: &mut CardStore, touched: bool) {
        self.hand_over(c);
        self.send(Msg::On { as_it_is: !touched });
        self.state = State::On;
    }

    /// After a slice, at guest time `now_ns`.
    pub fn step(&mut self, card: &CardHandle, now_ns: u64, touched: bool) {
        match self.state {
            State::Boot(mark) if now_ns >= mark => self.booted(&mut card.borrow_mut(), touched),
            State::On if self.last.elapsed() >= HAND_OVER => {
                self.last = Instant::now();
                let mut c = card.borrow_mut();
                if c.revision() != self.revision {
                    self.hand_over(&mut c);
                }
            }
            _ => {}
        }
    }

    /// Save now what is not saved yet, and wait until it is: the machine is about to go. False
    /// when it could not be saved. Nothing of a boot nobody touched.
    pub fn flush(&mut self, card: &CardHandle, touched: bool) -> bool {
        if touched && matches!(self.state, State::Boot(_)) {
            self.booted(&mut card.borrow_mut(), true);
        }
        if self.state != State::On {
            return true;
        }
        self.hand_over(&mut card.borrow_mut());
        self.wait()
    }

    /// Until the thread has done everything asked of it, a save (if it is on) included.
    fn wait(&self) -> bool {
        let (done, wait) = channel();
        self.send(Msg::Flush(Some(done)));
        wait.recv_timeout(FLUSH_WAIT).unwrap_or(false)
    }

    /// Nothing of this machine is saved from here on; a save being written is waited for, so
    /// the caller may write the file.
    pub fn off(&mut self) {
        if self.state != State::Off {
            self.was = std::mem::replace(&mut self.state, State::Off);
            self.send(Msg::Off);
            self.wait();
        }
    }

    /// After [`Keeper::off`], when what it was for did not happen.
    pub fn on_again(&mut self) {
        self.state = self.was;
        if self.state == State::On {
            self.send(Msg::On { as_it_is: false });
        }
    }

    /// Whether this machine's writes are saved.
    pub fn is_on(&self) -> bool {
        self.state != State::Off
    }

    /// A snapshot is about to be loaded or the guest rewound: what is not saved yet is saved,
    /// without waiting for it.
    pub fn before_load(&mut self, card: &CardHandle, touched: bool) {
        if touched && matches!(self.state, State::Boot(_)) {
            self.booted(&mut card.borrow_mut(), true);
        }
        if self.state == State::On {
            self.hand_over(&mut card.borrow_mut());
            self.send(Msg::Flush(None));
        }
    }

    /// It was: the card is the one of that time. It is not saved as it is; what the unit saves
    /// from here on is, the storage file of before set aside.
    pub fn after_load(&mut self, card: &CardHandle) {
        if self.state == State::Off {
            return;
        }
        self.hand_over(&mut card.borrow_mut());
        self.send(Msg::Loaded);
        self.send(Msg::On { as_it_is: true });
        self.state = State::On;
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.send(Msg::End);
    }
}

/// The user area of `card` as a power cut now would leave it, for the Storage tab to edit: as
/// a save would store it, without the log.
pub fn copy_to_edit(card: &CardStore) -> EmmcImage {
    let base = card.base();
    let user = Partition::User as u8;
    let live: Changes = card
        .changes()
        .into_iter()
        .filter(|((p, _), _)| *p == user)
        .map(|((_, l), v)| (l, v))
        .collect();
    let lbas: Vec<u64> = live.keys().copied().collect();
    let view = View(&base, &live);
    changes::keep(&base, &view, &lbas, &skip)
        .unwrap_or_else(|_| changes::copy_all(&base, &view, &lbas))
}

#[cfg(test)]
mod tests {
    use super::*;
    use images::card::{self, Body, CardIo, Item};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-saves-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    /// The device's card, written through as the OS writes it.
    struct Guest(CardHandle);
    impl CardRead for Guest {
        fn read(&self, lba: u64, buf: &mut [u8]) {
            self.0.borrow().read(Partition::User, lba, buf)
        }
    }
    impl CardIo for Guest {
        fn write(&mut self, lba: u64, data: &[u8]) {
            self.0.borrow_mut().write(Partition::User, lba, data)
        }
    }

    fn put(card: &mut dyn CardIo, v: Volume, path: &str, data: &[u8]) {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let body = Body::File(data.to_vec());
        let it = Item {
            name: name.into(),
            mtime: 5,
            body,
        };
        card::add(card, v, dir, &[it], 5).expect("written");
    }

    /// The file at `path` of `v` on the storage file (`None`: no such file there).
    fn on(file: &Path, v: Volume, path: &str) -> Option<Vec<u8>> {
        let img = EmmcImage::open(file).expect("a whole container");
        match card::read_items(&img, v, &[path.into()]).ok()?.pop()?.body {
            Body::File(d) => Some(d),
            Body::Dir(_) => None,
        }
    }

    struct Unit {
        guest: Guest,
        keeper: Keeper,
        said: Receiver<String>,
    }

    const PROJECT: &str = "projects/workspace.xy";

    /// A unit started on `base` with its storage at `path`, restored at the mark.
    fn start(base: &EmmcImage, path: &Path) -> Unit {
        start_at(base, path, None)
    }

    fn start_at(base: &EmmcImage, path: &Path, mark: Option<u64>) -> Unit {
        let card = CardStore::new(base.clone());
        let (tx, said) = channel();
        let keeper = Keeper::new(&card, path, "b.toml", mark, tx).expect("a thread");
        Unit {
            guest: Guest(card),
            keeper,
            said,
        }
    }

    impl Unit {
        fn save(&mut self, data: &[u8]) {
            put(&mut self.guest, Volume::Fat, PROJECT, data);
        }
        fn quit(&mut self) -> bool {
            self.keeper.flush(&self.guest.0, true)
        }
        fn said(&self) -> Vec<String> {
            self.said.try_iter().collect()
        }
    }

    fn factory() -> EmmcImage {
        let mut c = changes::empty_card();
        put(&mut c, Volume::Yaffs, "user/op1.json", b"{}");
        put(&mut c, Volume::Fat, PROJECT, b"factory");
        c
    }

    fn files(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_run_that_only_logs_writes_nothing() {
        let d = dir("logs");
        let f = d.join("board-1.emmc");
        let mut u = start(&factory(), &f);
        put(&mut u.guest, Volume::Yaffs, "logs/log_1.txt", &[b'l'; 9000]);
        put(&mut u.guest, Volume::Yaffs, "user/op1.json", b"{}");
        u.save(b"factory");
        assert!(u.quit());
        assert_eq!(files(&d), Vec::<String>::new());
        assert_eq!(u.said(), Vec::<String>::new());
    }

    #[test]
    fn what_the_unit_saved_is_there_at_the_next_start_and_stays_when_nothing_changes() {
        let d = dir("next");
        let f = d.join("board-1.emmc");
        let mut u = start(&factory(), &f);
        u.save(b"one");
        put(&mut u.guest, Volume::Yaffs, "logs/log_1.txt", b"l");
        put(&mut u.guest, Volume::Yaffs, "user/op1.json", b"{1}");
        assert!(u.quit());
        assert_eq!(files(&d), ["board-1.emmc", "board-1.txt"]);
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"one");
        assert_eq!(on(&f, Volume::Yaffs, "user/op1.json").unwrap(), b"{1}");
        assert_eq!(on(&f, Volume::Yaffs, "logs/log_1.txt"), None);
        let said = u.said();
        assert_eq!(said.len(), 1);
        assert!(
            said[0].contains("saved user/op1.json and 1 more"),
            "{said:?}"
        );
        // nothing new: the file is not written again
        let was = std::fs::read(&f).unwrap();
        std::fs::remove_file(&f).unwrap();
        assert!(u.quit());
        assert!(!f.exists());
        std::fs::write(&f, was).unwrap();
        // the next start, on it
        let img = EmmcImage::open(&f).unwrap();
        let before = stamp(&f);
        let mut n = start(&img, &f);
        put(&mut n.guest, Volume::Yaffs, "logs/log_1.txt", b"m");
        assert!(n.quit());
        assert_eq!(stamp(&f), before);
    }

    /// The run's first save keeps the storage of before it; the later ones do not touch that.
    #[test]
    fn the_storage_of_before_the_run_is_kept_once() {
        let d = dir("previous");
        let f = d.join("board-1.emmc");
        let mut old = factory();
        put(&mut old, Volume::Fat, PROJECT, b"old");
        crate::storage::save_user_area(&old, &f, "b").unwrap();
        let mut u = start(&EmmcImage::open(&f).unwrap(), &f);
        for v in [b"new1", b"new2"] {
            u.save(v);
            assert!(u.quit());
            assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), v);
            assert_eq!(on(&previous(&f), Volume::Fat, PROJECT).unwrap(), b"old");
        }
        // a restart in the same run is no new run
        let mut u = start(&EmmcImage::open(&f).unwrap(), &f);
        u.save(b"new3");
        assert!(u.quit());
        assert_eq!(on(&previous(&f), Volume::Fat, PROJECT).unwrap(), b"old");
        // a file someone else wrote meanwhile is kept too, and said
        put(&mut old, Volume::Fat, PROJECT, b"another window's");
        crate::storage::save_user_area(&old, &f, "b").unwrap();
        u.save(b"new4");
        assert!(u.quit());
        let p = on(&previous(&f), Volume::Fat, PROJECT).unwrap();
        assert_eq!(p, b"another window's");
        assert!(u.said().last().unwrap().contains("another window's"));
        // the reset sets it aside
        assert!(reset(&f).unwrap());
        assert!(!f.exists());
        let p = on(&previous(&f), Volume::Fat, PROJECT).unwrap();
        assert_eq!(p, b"new4");
        assert!(!reset(&f).unwrap(), "nothing to reset");
        assert!(previous(&f).exists());
    }

    /// A save that ends half way (killed, or a full disk) leaves the old file whole.
    #[test]
    fn an_interrupted_save_leaves_the_old_storage() {
        let d = dir("interrupted");
        let f = d.join("board-1.emmc");
        crate::storage::save_user_area(&factory(), &f, "b").unwrap();
        let was = std::fs::read(&f).unwrap();
        // what a killed emulator leaves; an old one is cleaned up, a new one may be in use
        let half = d.join("board-1.emmc.tmp99");
        let fresh = d.join("board-1.emmc.tmp98");
        std::fs::write(&half, &was[..was.len() / 2]).unwrap();
        std::fs::write(&fresh, b"x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        let h = std::fs::File::options().write(true).open(&half).unwrap();
        h.set_modified(old).unwrap();
        let mut u = start(&factory(), &f);
        assert!(u.quit());
        assert!(!half.exists());
        assert!(fresh.exists());
        assert_eq!(std::fs::read(&f).unwrap(), was);
        // the temporary file cannot be made: a folder has its name
        let tmp = d.join(format!("board-1.emmc.tmp{}", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        u.save(b"new");
        assert!(!u.quit());
        assert_eq!(std::fs::read(&f).unwrap(), was);
        assert!(u.said()[0].contains("NOT SAVED"));
        // and saved once it can be
        std::fs::remove_dir(&tmp).unwrap();
        assert!(u.quit());
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"new");
        assert!(!tmp.exists());
    }

    /// An older card put back is not saved as it is; what the unit saves on it is, and the
    /// storage it replaces is kept, the last three times.
    #[test]
    fn a_loaded_snapshot_overwrites_nothing_until_the_unit_saves() {
        let d = dir("snapshot");
        let f = d.join("board-1.emmc");
        let mut u = start(&factory(), &f);
        u.save(b"early");
        let early = u.guest.0.borrow().changes();
        u.save(b"late");
        let load = |u: &mut Unit| {
            u.keeper.before_load(&u.guest.0, true);
            u.guest.0.borrow_mut().set_changes(early.clone());
            u.keeper.after_load(&u.guest.0);
        };
        load(&mut u);
        assert!(u.quit());
        let now = |p: &Path| on(p, Volume::Fat, PROJECT).unwrap();
        assert_eq!(now(&f), b"late", "saved before the load, and still there");
        assert!(!before_snapshot(&f).exists());
        u.save(b"on the early one");
        assert!(u.quit());
        assert_eq!(now(&f), b"on the early one");
        assert_eq!(now(&before_snapshot(&f)), b"late");
        assert!(u.said().last().unwrap().contains("before the snapshot"));
        u.save(b"more");
        assert!(u.quit());
        assert_eq!(now(&before_snapshot(&f)), b"late");
        load(&mut u);
        u.save(b"again");
        assert!(u.quit());
        assert_eq!(now(&before_snapshot(&f)), b"more");
        assert_eq!(now(&f.with_extension("before-snapshot-2.emmc")), b"late");
    }

    #[test]
    fn a_replay_or_an_edit_ends_the_saving_and_a_failed_edit_does_not() {
        let d = dir("off");
        let f = d.join("board-1.emmc");
        let mut u = start(&factory(), &f);
        u.save(b"mine");
        u.keeper.before_load(&u.guest.0, true);
        u.keeper.off();
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"mine");
        u.save(b"replayed");
        assert!(u.quit());
        u.keeper.after_load(&u.guest.0);
        assert!(u.quit());
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"mine");
        u.keeper.on_again();
        assert!(u.quit());
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"replayed");
    }

    /// Before the mark: a boot nobody touched is not saved, however it ends; one somebody
    /// touched is.
    #[test]
    fn a_boot_counts_only_when_it_was_touched() {
        let d = dir("boot");
        let f = d.join("board-1.emmc");
        let mark = Some(1_000);
        let mut u = start_at(&factory(), &f, mark);
        u.save(b"written by every boot");
        u.keeper.step(&u.guest.0, 500, false);
        assert!(u.keeper.flush(&u.guest.0, false));
        assert!(!f.exists());
        u.keeper.step(&u.guest.0, 1_000, false);
        assert!(u.quit());
        assert!(
            !f.exists(),
            "what the boot wrote is what the next one writes"
        );
        u.save(b"mine");
        assert!(u.quit());
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"mine");
        // touched before the mark
        std::fs::remove_file(&f).unwrap();
        let mut u = start_at(&factory(), &f, mark);
        u.save(b"early mine");
        assert!(u.keeper.flush(&u.guest.0, true));
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"early mine");
    }

    /// A signal: what the keepers have is saved without the emulation thread.
    #[test]
    fn a_signal_saves_what_was_handed_over() {
        let d = dir("signal");
        let f = d.join("board-1.emmc");
        let mut u = start(&factory(), &f);
        u.save(b"mine");
        u.keeper.hand_over(&mut u.guest.0.borrow_mut());
        flush_all();
        assert_eq!(on(&f, Volume::Fat, PROJECT).unwrap(), b"mine");
        // a machine that is gone is asked no more
        drop(u.keeper);
        let t0 = Instant::now();
        flush_all();
        assert!(t0.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn the_pacing_waits_for_quiet_and_keeps_saves_apart() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut p = Pacing::default();
        assert!(!p.look(s(0), None));
        assert!(!p.waiting());
        assert!(!p.look(s(1), Some(1)));
        assert!(p.waiting());
        assert!(!p.look(s(3), Some(2)), "it changed again");
        assert!(!p.look(s(5), Some(2)));
        assert!(p.look(s(6), Some(2)), "3 s the same");
        p.saved(s(6));
        assert!(!p.waiting());
        // the next: quiet, but not a minute after the last
        assert!(!p.look(s(10), Some(3)));
        assert!(!p.look(s(20), Some(3)));
        assert!(p.look(s(66), Some(3)));
        p.saved(s(66));
        // never quiet: after 30 s all the same
        let mut last = 0;
        for n in 130..200 {
            if p.look(s(n), Some(n)) {
                last = n;
                break;
            }
        }
        assert_eq!(last, 160);
        // undone before it was saved: nothing to save
        p.saved(s(160));
        assert!(!p.look(s(230), Some(9)));
        assert!(!p.look(s(240), None));
        assert!(!p.waiting());
        // a failure is tried again though nothing changes
        p.saved(s(240));
        p.failed(s(240));
        assert!(p.waiting());
        assert!(!p.look(s(242), Some(9)));
        assert!(p.look(s(300), Some(9)));
    }

    #[test]
    fn only_the_log_and_temporary_folders_are_left_out() {
        for p in ["logs", "logs/a.txt", "tmp", "tmp/x/y"] {
            assert!(skip(p), "{p}");
        }
        for p in ["logsheet", "user/logs", "user/tmp/x", ""] {
            assert!(!skip(p), "{p}");
        }
    }
}
