//! The side panel's Storage tab (`docs/frontend.md` "Storage"): a file browser for the emulated
//! unit's internal storage. Two places at the left ("Your files", the FAT volume the unit keeps
//! samples, projects and presets on; "System files", its yaffs2 volume), the open folder at the
//! right with its path, a search, a toolbar, right-click menus and the usual keys.
//!
//! What it shows is the listing the emulator sends ([`crate::storage::StorageListing`]); what
//! the user does comes back as [`StorageEvent`]s, which the window's loop does (the file dialogs
//! run there). The first change stops the unit, and it stays stopped, with a bar saying so,
//! until the user restarts it: so any number of changes need one restart.
//!
//! - [`actions`]: everything that can be done, and when;
//! - [`plan`]: what goes where under which name, and the names that are taken;
//! - [`keys`]: whose the computer's keyboard is;
//! - `page`: the drawing; `dialogs`: the questions.

pub mod actions;
mod dialogs;
pub mod icons;
pub mod keys;
mod page;
pub mod plan;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use images::card::{self, Kind, Listing, Node, Volume};

pub use crate::storage::Entry;
use crate::storage::{Edit, StorageCommand, StorageListing};
use actions::{Action, Facts, Why};
use dialogs::Ask;
use plan::{join, Plan, Source, Verb};

pub use page::show;

/// What the tab asks the window for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageEvent {
    /// The bar's Restart unit: restart it on the changed storage.
    Restart,
    /// Look again: list the storage now.
    Look,
    /// Add files, Add folder: a file dialog, then [`StorageView::ask_add`].
    PickFiles,
    PickFolder,
    /// Save to Mac: a folder dialog, then this export with the chosen folder.
    PickDestination(Vec<Entry>),
    /// File > Reset storage to factory…: [`StorageView::ask_reset`].
    AskReset,
    /// A command for the emulator, confirmed where it needs to be.
    Run(StorageCommand),
}

/// How the entries are sorted (folders always first).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Date,
}

/// The places, in the order shown: the user's own first.
pub const PLACES: [Volume; 2] = [Volume::Fat, Volume::Yaffs];

/// The name a volume is shown under.
// observed: the OS keeps /fat32/projects, /fat32/samples, /fat32/presets and /fat32/autosave on
// the FAT volume, and its content, user, logs and settings on /yaffs2.
pub fn place_name(v: Volume) -> &'static str {
    match v {
        Volume::Fat => "Your files",
        Volume::Yaffs => "System files",
    }
}

/// `path` on `v` as the unit's own software names it (`/fat32/samples/kick.wav`).
pub fn unit_path((v, path): &Entry) -> String {
    let root = match v {
        Volume::Fat => "/fat32",
        Volume::Yaffs => "/yaffs2",
    };
    format!("{root}/{path}")
}

/// Before this a date is a placeholder, not one anybody set: an unset clock's 1970, the FAT
/// epoch's first day.
const REAL_DATES: i64 = 315_619_200; // 1980-01-02

/// `t` (seconds since 1970) as a row shows it at time `now`, UTC: `Today 02:14`,
/// `12 Dec 2026`, or a dash for no date and a placeholder.
pub fn date_text(t: i64, now: i64) -> String {
    if t < REAL_DATES {
        return "–".into();
    }
    let full = card::utc_text(t);
    let (day, time) = full.split_once(' ').unwrap_or((&full, ""));
    let today = now.div_euclid(86_400);
    match t.div_euclid(86_400) {
        d if d == today => return format!("Today {time}"),
        d if d == today - 1 => return format!("Yesterday {time}"),
        _ => {}
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut p = day.split('-');
    let (y, m, d) = (p.next(), p.next(), p.next());
    let n = |x: Option<&str>| x.and_then(|x| x.parse::<usize>().ok()).unwrap_or(1);
    format!("{} {} {}", n(d), MONTHS[(n(m) - 1).min(11)], n(y))
}

/// `1 item`, `14 items`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A listed volume, indexed for browsing.
#[derive(Clone, Debug, Default)]
struct Tree {
    nodes: Vec<Node>,
    paths: Vec<String>,
    /// The names in lower case, for sorting and searching.
    lower: Vec<String>,
    /// Each entry's children, by [`Node::parent`] (0: the root's).
    kids: Vec<Vec<usize>>,
    at: HashMap<String, usize>,
    /// Files in each entry at every depth, and their bytes.
    total: Vec<(usize, u64)>,
    free: u64,
    used: u64,
}

impl Tree {
    fn new(l: &Listing) -> Tree {
        let n = l.nodes.len();
        let mut t = Tree {
            nodes: l.nodes.clone(),
            paths: (0..n).map(|i| l.path(i)).collect(),
            lower: l.nodes.iter().map(|x| x.name.to_lowercase()).collect(),
            kids: vec![Vec::new(); n + 1],
            at: HashMap::with_capacity(n),
            total: vec![(0, 0); n],
            free: l.free,
            used: l.used,
        };
        for (i, x) in l.nodes.iter().enumerate() {
            t.kids[x.parent as usize].push(i);
            t.at.insert(t.paths[i].clone(), i);
        }
        // parents come before their children: from the end, a child's total is ready
        for i in (0..n).rev() {
            if t.nodes[i].kind != Kind::Dir {
                t.total[i] = (1, t.nodes[i].size);
            }
            if let Some(p) = (t.nodes[i].parent as usize).checked_sub(1) {
                let (f, b) = t.total[i];
                t.total[p].0 += f;
                t.total[p].1 += b;
            }
        }
        t
    }

    fn find(&self, path: &str) -> Option<usize> {
        self.at.get(path).copied()
    }

    /// The entries of the folder at `path` (`''`: the root); none when it is not a folder.
    fn folder(&self, path: &str) -> &[usize] {
        if path.is_empty() {
            return &self.kids[0];
        }
        self.find(path).map_or(&[], |i| &self.kids[i + 1])
    }

    fn is_folder(&self, path: &str) -> bool {
        path.is_empty()
            || self
                .find(path)
                .is_some_and(|i| self.nodes[i].kind == Kind::Dir)
    }
}

/// A name being typed in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Naming {
    /// The entry being renamed; `None`: a new folder, made when the name is given.
    path: Option<String>,
    text: String,
    /// The field takes the keyboard, its name selected, the next time it is drawn.
    start: bool,
}

/// What was copied, to paste; and the text put on the computer's clipboard with it, by which a
/// paste is known to be of this and not of something copied since.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Copied {
    entries: Vec<Entry>,
    text: String,
}

/// The tab's state: the listing, where the user is in it, the selection (by path, so it
/// survives a new listing), what is being typed or asked, and what waits for the restart.
#[derive(Clone, Debug, Default)]
pub struct StorageView {
    listing: Option<StorageListing>,
    trees: BTreeMap<Volume, Result<Tree, String>>,
    /// The place and the folder shown (`''`: its top).
    place: Option<Volume>,
    dir: String,
    selected: BTreeSet<String>,
    /// The row clicked last in this folder: a double click opens one when both were on it.
    clicked: Option<String>,
    /// Where a Shift-click's range starts, and the entry the arrow keys move from.
    anchor: Option<String>,
    lead: Option<String>,
    /// Scroll to `lead` at the next frame.
    reveal: bool,
    sort: Sort,
    descending: bool,
    search: String,
    /// The search field takes the keyboard at the next frame.
    find: bool,
    naming: Option<Naming>,
    ask: Option<Ask>,
    /// The frame `ask` came up in: the Enter that caused it does not answer it.
    asked_at: u64,
    copied: Option<Copied>,
    /// The browser has the computer's keyboard ([`StorageView::has_keys`]).
    focused: bool,
    /// Changes made since the unit stopped, and when the one being saved was sent.
    changes: u32,
    saving: Option<Instant>,
    /// Entries to select when the listing shows them.
    select_next: Vec<Entry>,
    /// Why the last change failed; what the emulator last said of the storage.
    error: Option<String>,
    said: String,
    /// The machine has no storage to browse.
    none: bool,
    /// What the emulator says of a save to the computer, and when it said so.
    told: Option<(String, Instant)>,
    /// Files to add once there is a listing (added from the menu while another tab was shown).
    waiting: Vec<PathBuf>,
    /// Events for the window from outside a frame ([`StorageView::ask_add`]).
    outbox: Vec<StorageEvent>,
    /// Now (seconds since 1970) for "Today"; `None`: the clock's.
    pub now: Option<i64>,
}

/// How long a change may take before the browser stops waiting to hear of it.
const SAVING_MAX: Duration = Duration::from_secs(20);

impl StorageView {
    fn place(&self) -> Volume {
        self.place.unwrap_or(PLACES[0])
    }

    fn now(&self) -> i64 {
        self.now.unwrap_or_else(crate::storage::now_unix)
    }

    fn tree(&self) -> Option<&Tree> {
        self.trees.get(&self.place())?.as_ref().ok()
    }

    /// The folder shown.
    pub fn here(&self) -> Entry {
        (self.place(), self.dir.clone())
    }

    /// The folder shown, as a sentence names it.
    pub fn here_name(&self) -> String {
        folder_name(&self.here())
    }

    /// Whether there is a listing to show (the window forces one when there is none).
    pub fn listed(&self) -> bool {
        self.listing.is_some()
    }

    /// Whether the storage was changed and the unit waits for a restart.
    pub fn changed(&self) -> bool {
        self.listing.as_ref().is_some_and(|l| l.changed)
    }

    /// Whether the change that waits is a reset to factory (there is nothing to list then).
    fn reset_waits(&self) -> bool {
        self.changed() && !self.trees.is_empty() && self.trees.values().all(Result::is_err)
    }

    /// Whether the computer's keyboard is the browser's and not the unit's: after a click in the
    /// tab, until a click elsewhere, Escape with nothing left to cancel, or a restart; and while
    /// a name is typed or a question asked. Only while the tab is shown (the window's part).
    pub fn has_keys(&self) -> bool {
        self.focused || self.naming.is_some() || self.ask.is_some()
    }

    /// A new listing from the emulator. What is gone from it is no longer selected, a folder
    /// that is gone is left for the nearest one that is not, and the change being saved is
    /// counted once the listing shows it.
    pub fn set_listing(&mut self, l: StorageListing) {
        let new = self.listing.as_ref() != Some(&l);
        self.trees = l
            .volumes
            .iter()
            .map(|vl| {
                (
                    vl.volume,
                    vl.listing.as_ref().map(Tree::new).map_err(String::clone),
                )
            })
            .collect();
        let changed = l.changed;
        self.listing = Some(l);
        self.none = false;
        if self.saving.is_some() && changed && new {
            self.saving = None;
            self.changes += 1;
            let next = std::mem::take(&mut self.select_next);
            let here = self.here();
            let mine: Vec<String> = next
                .into_iter()
                .filter(|(v, p)| *v == here.0 && card::split_path(p).0 == here.1)
                .map(|x| x.1)
                .collect();
            if !mine.is_empty() {
                self.lead = mine.first().cloned();
                self.anchor.clone_from(&self.lead);
                self.selected = mine.into_iter().collect();
                self.reveal = true;
            }
        } else if self.saving.is_none() && !changed {
            self.changes = 0;
        }
        if self.reset_waits() {
            self.changes = 0;
        }
        if let Some(t) = self.trees.get(&self.place()).and_then(|t| t.as_ref().ok()) {
            while !t.is_folder(&self.dir) {
                self.dir = card::split_path(&self.dir).0.to_string();
            }
            self.selected.retain(|p| t.find(p).is_some());
            for x in [&mut self.anchor, &mut self.lead] {
                if x.as_ref().is_some_and(|p| t.find(p).is_none()) {
                    *x = None;
                }
            }
            let renamed = self.naming.as_ref().and_then(|n| n.path.as_ref());
            if renamed.is_some_and(|p| t.find(p).is_none()) {
                self.naming = None;
            }
        }
        if !self.waiting.is_empty() {
            let w = std::mem::take(&mut self.waiting);
            self.ask_add(w);
        }
    }

    /// The emulator's last message (the status's): what it says of the storage is shown here,
    /// the status bar having other things to say while the unit is stopped.
    pub fn hear(&mut self, message: &str) {
        // the same failure twice is one message: it is taken as the second's once that has
        // had its time
        let late = self.saving.is_some_and(|t| t.elapsed() >= SAVING_MAX);
        if message == self.said && !late {
            return;
        }
        self.said = message.to_string();
        let m = message.strip_prefix("storage: ").unwrap_or_default();
        if late {
            self.saving = None;
        }
        if m.starts_with("unsupported: ") {
            self.none = true;
        } else if m.starts_with("sav") {
            self.told = Some((m.to_string(), Instant::now()));
        } else if let Some(e) = m.strip_prefix("failed: ") {
            self.saving = None;
            self.select_next.clear();
            self.error = Some(e.to_string());
        }
    }

    /// The unit is being restarted: what is listed is out of date, and the keyboard its own.
    pub fn restarted(&mut self) {
        self.listing = None;
        self.trees.clear();
        self.selected.clear();
        (self.naming, self.ask, self.error) = (None, None, None);
        (self.changes, self.saving, self.focused) = (0, None, false);
    }

    /// Another tab is shown: the keyboard is not the browser's, and a name half typed is dropped.
    pub fn leave(&mut self) {
        (self.focused, self.naming) = (false, None);
    }

    /// Adds `sources` (files or folders of the computer's) to the folder shown, asking about
    /// what is in the way.
    pub fn ask_add(&mut self, sources: Vec<PathBuf>) {
        if self.listing.is_none() && !self.none {
            self.waiting = sources;
            return;
        }
        let sources = sources
            .into_iter()
            .map(|p| {
                let folder = p.is_dir();
                (Source::Host(p), folder)
            })
            .collect();
        self.put(Verb::Add, self.here(), sources);
    }

    /// Asks before resetting the storage to the factory card.
    pub fn ask_reset(&mut self) {
        self.ask(Ask::Reset);
    }

    fn ask(&mut self, a: Ask) {
        self.ask = Some(a);
        self.asked_at = u64::MAX;
        self.naming = None;
    }

    /// `sources` into `to`: planned, asked about, done.
    fn put(&mut self, verb: Verb, to: Entry, sources: Vec<(Source, bool)>) {
        self.error = None;
        if let Err(why) = self.change_state() {
            self.error = Some(format!("{why}."));
            return;
        }
        match Plan::new(verb, to, sources) {
            Ok(p) => self.follow(p),
            Err(e) => self.error = Some(e),
        }
    }

    /// Goes on with a plan: the next question, or the changes.
    fn follow(&mut self, p: Plan) {
        match p.edits(&self.names(&p.to)) {
            Err(clash) => self.ask(Ask::Clash {
                plan: p,
                clash,
                all: false,
            }),
            Ok(edits) if edits.is_empty() => {}
            Ok(edits) => self.change(StorageCommand::Edit(edits)),
        }
    }

    /// What the folder at `e` holds.
    fn names(&self, (v, dir): &Entry) -> Vec<(String, Kind)> {
        let Some(Ok(t)) = self.trees.get(v) else {
            return Vec::new();
        };
        t.folder(dir)
            .iter()
            .map(|&i| (t.nodes[i].name.clone(), t.nodes[i].kind))
            .collect()
    }

    /// Makes a change, once the user knows that it stops the unit: the first one says so.
    fn change(&mut self, c: StorageCommand) {
        if self.changed() {
            self.run(c);
        } else {
            self.ask(Ask::Stop(c));
        }
    }

    fn run(&mut self, c: StorageCommand) {
        self.error = None;
        self.saving = Some(Instant::now());
        self.select_next = match &c {
            StorageCommand::Edit(edits) => edits.iter().map(plan::target).cloned().collect(),
            _ => Vec::new(),
        };
        self.outbox.push(StorageEvent::Run(c));
    }

    /// Whether the storage can be changed now.
    fn change_state(&self) -> Result<(), Why> {
        let Some(l) = &self.listing else {
            return Err(if self.none {
                "This unit has no storage"
            } else {
                "The storage is still being read"
            });
        };
        if l.stored.is_none() {
            return Err("This unit starts from a saved state, which keeps no storage of its own");
        }
        if self.reset_waits() {
            return Err("Restart the unit first: it was reset to factory");
        }
        if self.saving.is_some_and(|t| t.elapsed() < SAVING_MAX) {
            return Err("The last change is still being saved");
        }
        Ok(())
    }

    /// What the actions of the selection (`None`) or of a place depend on.
    fn facts(&self, place: Option<Volume>, rows: usize) -> Facts {
        let t = self.tree();
        let nodes: Vec<&Node> = t.map_or(Vec::new(), |t| {
            self.selected
                .iter()
                .filter_map(|p| t.find(p).map(|i| &t.nodes[i]))
                .collect()
        });
        Facts {
            change: self.change_state(),
            readable: t.is_some(),
            selected: nodes.len(),
            one_folder: matches!(nodes[..], [n] if n.kind == Kind::Dir),
            link: nodes.iter().any(|n| n.kind == Kind::Link),
            fixed: self.place() == Volume::Yaffs
                && nodes
                    .iter()
                    .any(|n| n.parent == 0 && n.name == "lost+found"),
            rows,
            copied: self.copied.is_some(),
            changed_since_factory: self
                .listing
                .as_ref()
                .is_some_and(|l| l.changed || l.stored.as_ref().is_some_and(|s| s.1)),
            place: place.is_some(),
        }
    }

    /// The selected entries, in path order.
    pub fn selection(&self) -> Vec<Entry> {
        let v = self.place();
        self.selected.iter().map(|p| (v, p.clone())).collect()
    }

    /// The entries as sources of a plan.
    fn sources(&self, entries: &[Entry]) -> Vec<(Source, bool)> {
        entries
            .iter()
            .map(|e| {
                let folder = matches!(self.trees.get(&e.0), Some(Ok(t)) if t.is_folder(&e.1));
                (Source::Card(e.clone()), folder)
            })
            .collect()
    }

    /// Shows the folder `e`, nothing selected but the folder just left when going up.
    fn go(&mut self, e: Entry) {
        let left = std::mem::take(&mut self.dir);
        let same = self.place() == e.0;
        (self.place, self.dir) = (Some(e.0), e.1);
        self.selected.clear();
        (self.anchor, self.lead, self.naming) = (None, None, None);
        self.clicked = None;
        self.search.clear();
        let from = left
            .strip_prefix(&self.dir)
            .map(|r| r.trim_start_matches('/'));
        if let (true, Some(first)) = (same, from.and_then(|r| r.split('/').next())) {
            if !first.is_empty() && plan::inside(e.0, &self.dir, &left) {
                self.select(join(&self.dir, first));
                self.reveal = true;
            }
        }
    }

    fn up(&mut self) {
        if !self.dir.is_empty() {
            self.go((self.place(), card::split_path(&self.dir).0.to_string()));
        }
    }

    /// Selects `path` alone.
    fn select(&mut self, path: String) {
        self.selected = BTreeSet::from([path.clone()]);
        self.anchor = Some(path.clone());
        self.lead = Some(path);
    }

    /// A click on `path` with these modifiers, `rows` the paths as shown.
    fn click(&mut self, path: &str, m: egui::Modifiers, rows: &[String]) {
        if m.shift {
            self.extend(path, rows);
        } else if m.command || m.ctrl {
            if !self.selected.remove(path) {
                self.selected.insert(path.to_string());
            }
            self.anchor = Some(path.to_string());
            self.lead = Some(path.to_string());
        } else {
            self.select(path.to_string());
        }
    }

    /// Selects from the anchor to `path`.
    fn extend(&mut self, path: &str, rows: &[String]) {
        let at = |p: &str| rows.iter().position(|r| r == p);
        let Some(b) = at(path) else { return };
        let a = self.anchor.as_deref().and_then(at).unwrap_or(b);
        self.selected = rows[a.min(b)..=a.max(b)].iter().cloned().collect();
        self.anchor = Some(rows[a].clone());
        self.lead = Some(path.to_string());
    }

    /// The entries shown, sorted: the folder's, or with a search every entry of the place whose
    /// name has it.
    fn rows(&self) -> Vec<usize> {
        let Some(t) = self.tree() else {
            return Vec::new();
        };
        let q = self.search.trim().to_lowercase();
        let mut l: Vec<usize> = if q.is_empty() {
            t.folder(&self.dir).to_vec()
        } else {
            (0..t.nodes.len())
                .filter(|&i| t.lower[i].contains(&q))
                .collect()
        };
        l.sort_by(|&a, &b| {
            let (x, y) = (&t.nodes[a], &t.nodes[b]);
            let by = match self.sort {
                Sort::Name => t.lower[a].cmp(&t.lower[b]),
                // a folder's size is how much is in it to open
                Sort::Size if x.kind == Kind::Dir && y.kind == Kind::Dir => {
                    t.kids[a + 1].len().cmp(&t.kids[b + 1].len())
                }
                Sort::Size => x.size.cmp(&y.size),
                Sort::Date => x.mtime.cmp(&y.mtime),
            };
            let by = if self.descending { by.reverse() } else { by };
            (x.kind != Kind::Dir)
                .cmp(&(y.kind != Kind::Dir))
                .then(by)
                .then_with(|| t.paths[a].cmp(&t.paths[b]))
        });
        l
    }

    /// Why the name being typed cannot be used, if it cannot.
    fn name_error(&self) -> Option<String> {
        let n = self.naming.as_ref()?;
        let v = self.place();
        let name = n.text.trim();
        if let Some(e) = card::name_problem(v, name) {
            return Some(e);
        }
        let (dir, old) = match &n.path {
            Some(p) => card::split_path(p),
            None => (self.dir.as_str(), ""),
        };
        self.names(&(v, dir.to_string()))
            .iter()
            .any(|(x, _)| x != old && card::same_entry(v, x, name) && !card::same_entry(v, x, old))
            .then(|| format!("\u{201c}{name}\u{201d} is already here."))
    }

    /// The name typed is given: the rename, or the new folder.
    fn name_given(&mut self) {
        let Some(n) = self.naming.take() else { return };
        let name = n.text.trim().to_string();
        let v = self.place();
        match n.path {
            None => {
                let at = (v, join(&self.dir, &name));
                self.change(StorageCommand::Edit(vec![Edit::NewFolder(at)]));
            }
            Some(p) => {
                let (dir, old) = card::split_path(&p);
                if old != name {
                    let to = (v, join(dir, &name));
                    self.change(StorageCommand::Edit(vec![Edit::Move {
                        from: (v, p.clone()),
                        to,
                        over: false,
                    }]));
                }
            }
        }
    }

    /// Does `a` to the selection, or to a place; not when it cannot be done.
    fn act(&mut self, a: Action, place: Option<Volume>, ctx: &egui::Context) {
        let rows = self.rows();
        if a.can(&self.facts(place, rows.len())).is_err() {
            return;
        }
        let sel = self.selection();
        match a {
            Action::Open => match (place, sel.first()) {
                (Some(v), _) => self.go((v, String::new())),
                (None, Some(e)) => self.go(e.clone()),
                _ => {}
            },
            Action::AddFiles => self.outbox.push(StorageEvent::PickFiles),
            Action::AddFolder => self.outbox.push(StorageEvent::PickFolder),
            Action::NewFolder => {
                let v = self.place();
                let names = self.names(&self.here());
                let taken = |n: &str| names.iter().any(|(x, _)| card::same_entry(v, x, n));
                self.search.clear();
                self.selected.clear();
                self.naming = Some(Naming {
                    path: None,
                    text: card::free_name("New folder", taken),
                    start: true,
                });
            }
            Action::Rename => {
                let path = sel[0].1.clone();
                self.lead = Some(path.clone());
                self.reveal = true;
                self.naming = Some(Naming {
                    text: card::split_path(&path).1.to_string(),
                    path: Some(path),
                    start: true,
                });
            }
            Action::Duplicate => {
                // each beside itself (a search's selection can be from many folders)
                let mut edits = Vec::new();
                let mut by_dir: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
                for e in sel {
                    let dir = card::split_path(&e.1).0.to_string();
                    by_dir.entry(dir).or_default().push(e);
                }
                for (dir, l) in by_dir {
                    let to = (self.place(), dir);
                    let there = self.names(&to);
                    if let Ok(p) = Plan::new(Verb::Copy, to, self.sources(&l)) {
                        edits.extend(p.edits(&there).unwrap_or_default());
                    }
                }
                self.change(StorageCommand::Edit(edits));
            }
            Action::MoveTo => {
                let to = self.here();
                self.ask(Ask::move_to(sel, to));
            }
            Action::Save => self.outbox.push(StorageEvent::PickDestination(sel)),
            Action::Delete => self.ask(Ask::Delete(sel)),
            Action::Copy => {
                let text = paths_text(&sel);
                ctx.copy_text(text.clone());
                self.copied = Some(Copied { entries: sel, text });
            }
            Action::Paste => self.paste(),
            Action::CopyPath => {
                ctx.copy_text(paths_text(&sel));
                self.copied = None;
            }
            Action::Info => self.ask(Ask::Info(match place {
                Some(v) => (v, String::new()),
                None => sel[0].clone(),
            })),
            Action::SelectAll => {
                if let Some(t) = self.tree() {
                    let all: Vec<String> = rows.iter().map(|&i| t.paths[i].clone()).collect();
                    self.anchor = all.first().cloned();
                    self.lead = all.last().cloned();
                    self.selected = all.into_iter().collect();
                }
            }
            Action::Reset => self.ask(Ask::Reset),
        }
    }

    fn paste(&mut self) {
        let Some(c) = &self.copied else { return };
        let sources = self.sources(&c.entries);
        self.put(Verb::Copy, self.here(), sources);
    }

    /// Moves `entries` into the folder `to`.
    fn move_into(&mut self, entries: &[Entry], to: Entry) {
        self.put(Verb::Move, to, self.sources(entries));
    }

    /// The keys while the list has the keyboard (a text field or a question takes its own).
    fn keys(&mut self, ctx: &egui::Context) {
        use egui::{Event, Key};
        let typing = ctx.memory(|m| m.focused()).is_some();
        if !self.focused
            || typing
            || self.naming.is_some()
            || self.ask.is_some()
            || egui::Popup::is_any_open(ctx)
        {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        for e in events {
            match e {
                Event::Copy => self.act(Action::Copy, None, ctx),
                Event::Paste(t) => {
                    // something copied elsewhere since is not ours to paste
                    if self.copied.as_ref().is_some_and(|c| c.text == t) {
                        self.act(Action::Paste, None, ctx);
                    }
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers: m,
                    ..
                } => match key {
                    Key::A if m.command => self.act(Action::SelectAll, None, ctx),
                    Key::F if m.command => self.find = true,
                    Key::ArrowUp if m.command => self.up(),
                    Key::ArrowUp => self.step(-1, m.shift),
                    Key::ArrowDown => self.step(1, m.shift),
                    Key::Home => self.step(isize::MIN, m.shift),
                    Key::End => self.step(isize::MAX, m.shift),
                    Key::Enter => self.act(Action::Open, None, ctx),
                    Key::F2 => self.act(Action::Rename, None, ctx),
                    Key::Delete | Key::Backspace => self.act(Action::Delete, None, ctx),
                    Key::Escape => {
                        // one thing at a time, the keyboard last
                        if !self.search.is_empty() {
                            self.search.clear();
                        } else if !self.selected.is_empty() {
                            self.selected.clear();
                        } else {
                            self.focused = false;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// The arrow keys: `by` rows from the last one, with `extend` keeping the selection's start.
    fn step(&mut self, by: isize, extend: bool) {
        let Some(t) = self.tree() else { return };
        let rows: Vec<String> = self.rows().iter().map(|&i| t.paths[i].clone()).collect();
        let Some(end) = rows.len().checked_sub(1) else {
            return;
        };
        let to = match self
            .lead
            .as_ref()
            .and_then(|l| rows.iter().position(|r| r == l))
        {
            Some(i) => i.saturating_add_signed(by).min(end),
            None if by < 0 => end,
            None if by == isize::MAX => end,
            None => 0,
        };
        if extend {
            self.extend(&rows[to], &rows);
        } else {
            self.select(rows[to].clone());
        }
        self.reveal = true;
    }
}

/// A folder as a sentence names it: its name in quotes, or the place's.
fn folder_name((v, dir): &Entry) -> String {
    match card::split_path(dir).1 {
        "" => place_name(*v).to_string(),
        n => format!("\u{201c}{n}\u{201d}"),
    }
}

fn paths_text(entries: &[Entry]) -> String {
    let l: Vec<String> = entries.iter().map(unit_path).collect();
    l.join("\n")
}
