//! The monitors' numbers (`docs/frontend.md`, "The panel").
//!
//! - [`Metrics`]: plain data the platform fills on the emulation thread when the runner
//!   publishes (about 60 Hz; `runner::Engine::publish`, `Platform::metrics`). Counters are
//!   cumulative (cycles executed, instructions, blocks compiled); rates are the window's work.
//!   Reading them changes nothing in the guest: read-only accessors only, no hooks, no wall
//!   clock below this crate.
//! - [`Profile`]: where a core has been, from its pc sampled once per slice (1 ms of guest
//!   time) over the last second, grouped by function when the board file names them
//!   ([`Names`]).
//! - [`Monitor`]: the window's side: histories (30 s at 4 samples a second) and the rates
//!   derived from two publishes, fed with the wall time by the window so that the logic here
//!   stays testable.

use std::collections::{HashMap, VecDeque};

/// What a core is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoreRun {
    #[default]
    Running,
    /// Executed IDLE; waiting for an interrupt.
    Idle,
    /// Halted (a double fault, emulation mode, a fault the board stops on).
    Halted,
}

/// One RAM region of a core's bus.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegionUse {
    /// The bus's name for it (`l1da`, `l2`, `ddr`, ...).
    pub name: String,
    pub base: u32,
    pub size: u32,
    /// Bytes in 4 KiB pages written since reset or restore (`cpu_bf::interp::Interp::
    /// written_bytes`); `None` when the core does not track it.
    pub written: Option<u64>,
}

/// The translator's figures for one core (`cpu_bf::translate::Translator`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TranslatorFigures {
    /// Blocks held now.
    pub blocks: usize,
    /// Blocks compiled since creation (cumulative).
    pub compiled: u64,
    /// Host time spent compiling, µs (cumulative).
    pub compile_us: u64,
    /// Blocks taken from the persistent code cache, and looked for there in vain.
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// Host code bytes emitted.
    pub code_bytes: usize,
    /// Translations dropped by writes into code.
    pub invalidations: u64,
}

/// One core.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreMetrics {
    /// `master` or `slave`.
    pub name: String,
    /// Its clock, Hz.
    pub hz: u64,
    /// Cycles executed since reset, idle excluded (`bus::MachineStats::executed`).
    pub executed: u64,
    /// Instructions executed since reset.
    pub instructions: Option<u64>,
    pub pc: u32,
    pub sp: u32,
    pub ipend: u32,
    pub run: CoreRun,
    /// The most sampled places over the last second, most first.
    pub top: Vec<Place>,
    /// Samples in that second.
    pub samples: u32,
    pub regions: Vec<RegionUse>,
    pub translator: Option<TranslatorFigures>,
}

/// Everything the panel reads from the platform.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    /// Guest time when filled, ns.
    pub guest_ns: u64,
    pub cores: Vec<CoreMetrics>,
    /// Device counters: (label, value), in the order shown.
    pub io: Vec<(String, String)>,
    /// The board file's watches: (name, value).
    pub watches: Vec<(String, String)>,
}

/// The mode a core is in and the highest-priority event it is servicing, from IPEND (PRM,
/// "Events and Interrupts": a core is in User mode when no event is being serviced, bit 4 being
/// the global interrupt disable; bit 0 is emulation).
pub fn mode_of(ipend: u32) -> (&'static str, Option<u32>) {
    let active = ipend & !0x10 & 0xffff;
    let level = (active != 0).then(|| active.trailing_zeros());
    let mode = match level {
        None => "user",
        Some(0) => "emu",
        Some(_) => "super",
    };
    (mode, level)
}

/// An event level's name (PRM, the core event table).
pub fn level_name(n: u32) -> String {
    match n {
        0 => "EMU".into(),
        1 => "RST".into(),
        2 => "NMI".into(),
        3 => "EVX".into(),
        5 => "IVHW".into(),
        6 => "IVTMR".into(),
        n => format!("IVG{n}"),
    }
}

pub use board::names::{Sym, SymKind};

/// A function table: each named entry, sorted by address, with its size where an ELF symbol
/// gave one (`[names] elf`); and the data objects such a file names.
#[derive(Clone, Debug, Default)]
pub struct Names {
    sorted: Vec<(u32, String)>,
    /// Per entry of `sorted`: its size, 0 when unknown.
    sizes: Vec<u32>,
    /// Data objects, sorted by address.
    data: Vec<Sym>,
}

/// A function without a size is taken to end this far past its entry at most (beyond, the pc
/// is shown as an address: a table has no sizes).
const MAX_FN: u32 = 0x1_0000;

impl Names {
    /// From (address, name) pairs (any order; the later of two names at one address wins).
    pub fn new(entries: impl IntoIterator<Item = (u32, String)>) -> Names {
        Names::from_symbols(entries.into_iter().map(|(addr, name)| Sym {
            addr,
            size: 0,
            kind: SymKind::Func,
            name,
        }))
    }

    /// From symbols, functions and data (any order; of two functions at one address the later
    /// wins, its size with it).
    pub fn from_symbols(syms: impl IntoIterator<Item = Sym>) -> Names {
        let (funcs, mut data): (Vec<Sym>, Vec<Sym>) =
            syms.into_iter().partition(|s| s.kind == SymKind::Func);
        let mut f: Vec<(u32, u32, String)> = funcs
            .into_iter()
            .map(|s| (s.addr, s.size, s.name))
            .collect();
        f.sort_by_key(|e| e.0);
        f.dedup_by(|b, a| {
            let same = a.0 == b.0;
            if same {
                std::mem::swap(a, b);
            }
            same
        });
        data.sort_by_key(|d| d.addr);
        Names {
            sizes: f.iter().map(|e| e.1).collect(),
            sorted: f.into_iter().map(|e| (e.0, e.2)).collect(),
            data,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sorted.is_empty() && self.data.is_empty()
    }

    /// Every function entry, sorted by address.
    pub fn entries(&self) -> &[(u32, String)] {
        &self.sorted
    }

    /// Every symbol: the functions with their sizes, then the data objects.
    pub fn symbols(&self) -> Vec<Sym> {
        let f = self
            .sorted
            .iter()
            .zip(&self.sizes)
            .map(|((addr, name), &size)| Sym {
                addr: *addr,
                size,
                kind: SymKind::Func,
                name: name.clone(),
            });
        f.chain(self.data.iter().cloned()).collect()
    }

    /// The address of the function or data object named `name` (the first, if several have
    /// it; functions first). A name the Blackfin's C compiler prefixes with `_` is found
    /// without it too (`main` for `_main`).
    pub fn find(&self, name: &str) -> Option<u32> {
        let exact = |n: &str| {
            self.sorted
                .iter()
                .find(|e| e.1 == n)
                .map(|e| e.0)
                .or_else(|| self.data.iter().find(|d| d.name == n).map(|d| d.addr))
        };
        exact(name).or_else(|| exact(&format!("_{name}")))
    }

    /// The data object named `name` (as [`Names::find`]).
    pub fn find_data(&self, name: &str) -> Option<&Sym> {
        let exact = |n: &str| self.data.iter().find(|d| d.name == n);
        exact(name).or_else(|| exact(&format!("_{name}")))
    }

    /// The entry of the function `pc` is in: the nearest named entry at or below it, when `pc`
    /// is inside its size (one from an ELF symbol) or, without a size, within 64 KiB of it.
    pub fn entry_of(&self, pc: u32) -> Option<u32> {
        let i = self.sorted.partition_point(|e| e.0 <= pc).checked_sub(1)?;
        let (a, _) = self.sorted.get(i)?;
        let size = self.sizes.get(i).copied().filter(|&s| s > 0);
        (pc - a < size.unwrap_or(MAX_FN)).then_some(*a)
    }

    /// The size of the function at `entry`, when known.
    pub fn size(&self, entry: u32) -> Option<u32> {
        let i = self.sorted.binary_search_by_key(&entry, |e| e.0).ok()?;
        self.sizes.get(i).copied().filter(|&s| s > 0)
    }

    /// The name at `entry`.
    pub fn name(&self, entry: u32) -> Option<&str> {
        let i = self.sorted.binary_search_by_key(&entry, |e| e.0).ok()?;
        Some(&self.sorted[i].1)
    }

    /// The data object `addr` is in (`[addr, addr + size)`, or its address for a sized-0 one):
    /// its name and the offset.
    pub fn data_at(&self, addr: u32) -> Option<(&str, u32)> {
        let i = self
            .data
            .partition_point(|d| d.addr <= addr)
            .checked_sub(1)?;
        // the nearest below may be a small object past which a larger one still covers `addr`
        self.data[..=i]
            .iter()
            .rev()
            .take(8)
            .find(|d| addr - d.addr < d.size.max(1))
            .map(|d| (d.name.as_str(), addr - d.addr))
    }
}

/// The key a sample of an idle core is counted under.
pub const IDLE_KEY: u32 = u32::MAX;

/// The key of a sample that fell in a stretch of execution the core ran entirely inside one
/// quantum, begun by the wake at the quantum's start (`sampling::sample_across`): the core was
/// executing, but no pc from that stretch is seen (at both ends it is at its `IDLE`).
pub const WOKEN_KEY: u32 = u32::MAX - 1;

/// One of a profile's most sampled keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hot {
    /// A function entry, a pc, or [`IDLE_KEY`].
    pub key: u32,
    /// Samples on it.
    pub samples: u32,
    /// The pc sampled most often under it (the lowest of a tie).
    pub pc: u32,
}

/// Where a core has been: the last `cap` samples (key and pc), how many fall on each key and
/// on each pc under it.
#[derive(Clone, Debug)]
pub struct Profile {
    cap: usize,
    ring: VecDeque<(u32, u32)>,
    counts: HashMap<u32, u32>,
    pcs: HashMap<(u32, u32), u32>,
}

/// One less of `k` in `map`, the entry removed at zero.
fn take<K: std::hash::Hash + Eq>(map: &mut HashMap<K, u32>, k: K) {
    if let std::collections::hash_map::Entry::Occupied(mut e) = map.entry(k) {
        *e.get_mut() -= 1;
        if *e.get() == 0 {
            e.remove();
        }
    }
}

impl Profile {
    /// The last `cap` samples (1000: a second of 1 ms slices).
    pub fn new(cap: usize) -> Profile {
        Profile {
            cap: cap.max(1),
            ring: VecDeque::with_capacity(cap),
            counts: HashMap::new(),
            pcs: HashMap::new(),
        }
    }

    /// One sample: its key (a function entry, a pc, or [`IDLE_KEY`]) and the pc.
    pub fn push(&mut self, key: u32, pc: u32) {
        if self.ring.len() == self.cap {
            if let Some((k, p)) = self.ring.pop_front() {
                take(&mut self.counts, k);
                take(&mut self.pcs, (k, p));
            }
        }
        self.ring.push_back((key, pc));
        *self.counts.entry(key).or_insert(0) += 1;
        *self.pcs.entry((key, pc)).or_insert(0) += 1;
    }

    /// Samples held.
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Samples held on `key`.
    pub fn count(&self, key: u32) -> u32 {
        self.counts.get(&key).copied().unwrap_or(0)
    }

    /// The `n` keys sampled most, most first (ties by key), each with its most sampled pc.
    pub fn top(&self, n: usize) -> Vec<Hot> {
        let mut v: Vec<(u32, u32)> = self.counts.iter().map(|(&k, &c)| (k, c)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(n);
        let mut best: HashMap<u32, (u32, u32)> = HashMap::with_capacity(v.len());
        for (&(k, pc), &c) in &self.pcs {
            if let Some(b) = best.get_mut(&k) {
                if c > b.1 || (c == b.1 && pc < b.0) {
                    *b = (pc, c);
                }
            } else if v.iter().any(|e| e.0 == k) {
                best.insert(k, (pc, c));
            }
        }
        v.into_iter()
            .map(|(key, samples)| Hot {
                key,
                samples,
                pc: best.get(&key).map_or(key, |b| b.0),
            })
            .collect()
    }

    /// Forget every sample (a snapshot load).
    pub fn clear(&mut self) {
        self.ring.clear();
        self.counts.clear();
        self.pcs.clear();
    }
}

/// How a "where" entry is shown: a name, and where inside it the core was most often (kept
/// whole when the name is cut to fit).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// The function's name, the address (no name covers it), or `(idle)`.
    pub name: String,
    /// The most sampled pc's offset from a named entry (`+0x194`), or empty.
    pub at: String,
    /// Samples on it.
    pub samples: u32,
}

/// The place of a profile entry: a named function with the offset of its most sampled pc
/// (a table's names carry no sizes, so a large offset may be another, unnamed function; an ELF
/// symbol's size bounds it exactly), an address, or
/// `(idle)`, or `(woken)` ([`WOKEN_KEY`]).
pub fn place(names: &Names, hot: &Hot) -> Place {
    let (name, at) = if hot.key == IDLE_KEY {
        ("(idle)".to_string(), String::new())
    } else if hot.key == WOKEN_KEY {
        ("(woken)".to_string(), String::new())
    } else {
        match names.name(hot.key) {
            Some(n) => (
                n.to_string(),
                format!("+{:#x}", hot.pc.wrapping_sub(hot.key)),
            ),
            None => (format!("{:08x}", hot.key), String::new()),
        }
    };
    Place {
        name,
        at,
        samples: hot.samples,
    }
}

/// Unnamed addresses this close to the next one sampled are shown as one stretch.
const STRETCH_GAP: u32 = 0x80;

/// The `n` most sampled places of a profile's entries `hot` (all of them: `Profile::top` of
/// `usize::MAX`), most first. Entries no name covers are joined into stretches first: sampled
/// addresses each within [`STRETCH_GAP`] of the next are one place, shown as its lowest and
/// highest sampled address (`8d01ba44` and `..8d01bab6`), so a loop in unnamed code is one line
/// and not one line per instruction.
pub fn places(names: &Names, hot: &[Hot], n: usize) -> Vec<Place> {
    let special = |k: u32| k == IDLE_KEY || k == WOKEN_KEY;
    let (named, mut bare): (Vec<&Hot>, Vec<&Hot>) = hot
        .iter()
        .partition(|h| special(h.key) || names.name(h.key).is_some());
    let mut out: Vec<(u32, Place)> = named.iter().map(|h| (h.key, place(names, h))).collect();
    bare.sort_by_key(|h| h.key);
    let mut i = 0;
    while i < bare.len() {
        let (lo, mut hi, mut samples) = (bare[i].key, bare[i].key, bare[i].samples);
        i += 1;
        while i < bare.len() && bare[i].key - hi <= STRETCH_GAP {
            hi = bare[i].key;
            samples += bare[i].samples;
            i += 1;
        }
        let at = if hi == lo {
            String::new()
        } else {
            format!("..{hi:08x}")
        };
        out.push((
            lo,
            Place {
                name: format!("{lo:08x}"),
                at,
                samples,
            },
        ));
    }
    out.sort_by(|a, b| b.1.samples.cmp(&a.1.samples).then(a.0.cmp(&b.0)));
    out.truncate(n);
    out.into_iter().map(|(_, p)| p).collect()
}

/// A value over time, at a fixed rate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    cap: usize,
    v: VecDeque<f32>,
}

impl History {
    pub fn new(cap: usize) -> History {
        History {
            cap,
            v: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, x: f32) {
        if self.v.len() == self.cap {
            self.v.pop_front();
        }
        self.v.push_back(x);
    }

    /// Oldest first.
    pub fn values(&self) -> impl Iterator<Item = f32> + '_ {
        self.v.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.v.len()
    }

    pub fn is_empty(&self) -> bool {
        self.v.is_empty()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn max(&self) -> f32 {
        self.v.iter().copied().fold(0.0, f32::max)
    }
}

/// History samples a second.
pub const HISTORY_HZ: f64 = 4.0;
/// History length, seconds.
pub const HISTORY_S: f64 = 30.0;

/// What the window derives per core.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreRates {
    /// The share of guest time spent executing over the last publish interval, 0..1.
    pub load: Option<f32>,
    /// Load history (each sample over its quarter second).
    pub load_hist: History,
    /// Guest instructions per guest second, and per wall second.
    pub ips_guest: Option<f64>,
    pub ips_host: Option<f64>,
    /// Blocks compiled, and compile time (ms), in the last second of wall time.
    pub compiled_1s: u64,
    pub compile_ms_1s: f64,
}

/// The window's side of the monitors.
#[derive(Clone, Debug, Default)]
pub struct Monitor {
    /// The last metrics seen and when (wall seconds).
    last: Option<(f64, Metrics)>,
    /// Since the last history sample: wall start, and the sums (per core: executed cycles,
    /// clock cycles).
    bucket: Option<(f64, Vec<(f64, f64)>)>,
    /// (wall s, per core (compiled, compile µs)) of the last second or so.
    compiles: VecDeque<(f64, Vec<(u64, u64)>)>,
    pub cores: Vec<CoreRates>,
    /// Speed (guest s per wall s) history.
    pub speed_hist: History,
    /// When the histories' newest sample was taken (wall seconds, as given to
    /// [`Monitor::update`]).
    pub sampled_s: Option<f64>,
    /// The latest metrics.
    pub now: Metrics,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor {
            speed_hist: History::new((HISTORY_S * HISTORY_HZ) as usize),
            ..Monitor::default()
        }
    }

    /// Take `m` (published at about `now_s`, wall seconds) and the speed shown.
    pub fn update(&mut self, now_s: f64, m: &Metrics, speed: Option<f64>) {
        let hist = (HISTORY_S * HISTORY_HZ) as usize;
        if self.speed_hist.cap() == 0 {
            self.speed_hist = History::new(hist);
        }
        if self.cores.len() != m.cores.len() {
            self.cores = m
                .cores
                .iter()
                .map(|_| CoreRates {
                    load_hist: History::new(hist),
                    ..CoreRates::default()
                })
                .collect();
            self.bucket = None;
            self.compiles.clear();
        }
        let fresh = self
            .last
            .as_ref()
            .is_none_or(|(_, l)| l.guest_ns != m.guest_ns || l.cores != m.cores);
        if let Some((t0, prev)) = &self.last {
            let dg = m.guest_ns.saturating_sub(prev.guest_ns) as f64;
            let dw = now_s - t0;
            if dg > 0.0 && prev.cores.len() == m.cores.len() {
                let n = m.cores.len();
                let bucket = self
                    .bucket
                    .get_or_insert_with(|| (now_s, vec![(0.0, 0.0); n]));
                for (i, (c, p)) in m.cores.iter().zip(&prev.cores).enumerate() {
                    let ex = c.executed.saturating_sub(p.executed) as f64;
                    let clock = dg * c.hz as f64 / 1e9;
                    let r = &mut self.cores[i];
                    r.load = (clock > 0.0).then(|| (ex / clock).min(1.0) as f32);
                    bucket.1[i].0 += ex;
                    bucket.1[i].1 += clock;
                    if let (Some(a), Some(b)) = (c.instructions, p.instructions) {
                        let di = a.saturating_sub(b) as f64;
                        r.ips_guest = Some(di / (dg / 1e9));
                        r.ips_host = (dw > 0.0).then(|| di / dw);
                    }
                }
            } else if dg == 0.0 && fresh {
                for r in &mut self.cores {
                    r.load = None;
                    r.ips_guest = None;
                    r.ips_host = None;
                }
            }
        }
        // a history sample every quarter second
        match &self.bucket {
            Some((t, sums)) if now_s - t >= 1.0 / HISTORY_HZ => {
                for (i, (ex, clock)) in sums.iter().enumerate() {
                    let v = if *clock > 0.0 {
                        (ex / clock).min(1.0)
                    } else {
                        0.0
                    };
                    self.cores[i].load_hist.push(v as f32);
                }
                self.speed_hist.push(speed.unwrap_or(0.0) as f32);
                self.sampled_s = Some(now_s);
                self.bucket = Some((now_s, vec![(0.0, 0.0); m.cores.len()]));
            }
            Some(_) => {}
            // the first: the histories start now (a paused run adds zeros)
            None => self.bucket = Some((now_s, vec![(0.0, 0.0); m.cores.len()])),
        }
        // compiles in the last second
        let figs: Vec<(u64, u64)> = m
            .cores
            .iter()
            .map(|c| {
                c.translator
                    .as_ref()
                    .map_or((0, 0), |t| (t.compiled, t.compile_us))
            })
            .collect();
        self.compiles.push_back((now_s, figs.clone()));
        while self.compiles.len() > 2 && now_s - self.compiles[1].0 >= 1.0 {
            self.compiles.pop_front();
        }
        if let Some((_, old)) = self.compiles.front() {
            for (i, r) in self.cores.iter_mut().enumerate() {
                if let (Some(o), Some(n)) = (old.get(i), figs.get(i)) {
                    r.compiled_1s = n.0.saturating_sub(o.0);
                    r.compile_ms_1s = n.1.saturating_sub(o.1) as f64 / 1000.0;
                }
            }
        }
        if fresh || self.last.is_none() {
            self.last = Some((now_s, m.clone()));
        }
        self.now = m.clone();
    }
}

/// One `[monitor] watch` entry: a guest address shown live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
    pub name: String,
    /// 0 master, 1 slave.
    pub core: usize,
    pub addr: u32,
    /// Bytes: 1, 2 or 4.
    pub width: u8,
}

/// `[monitor] watch`: entries separated by `;`, each `NAME CORE ADDR [WIDTH]` (core `master` or
/// `slave`, the address in hex with `0x` or decimal, the width 1, 2 or 4 bytes, default 4),
/// for example `"tick master 0x80001234 4; flags slave 0x08000010 1"`.
pub fn parse_watches(s: &str) -> Result<Vec<Watch>, String> {
    let num = |t: &str| -> Result<u64, String> {
        let t = t.replace('_', "");
        match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            Some(h) => u64::from_str_radix(h, 16),
            None => t.parse(),
        }
        .map_err(|_| format!("[monitor] watch: {t:?} is not a number"))
    };
    let mut out = Vec::new();
    for e in s.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let w: Vec<&str> = e.split_whitespace().collect();
        if !(3..=4).contains(&w.len()) {
            return Err(format!(
                "[monitor] watch: {e:?}: NAME CORE ADDR [WIDTH] (e.g. \"tick master 0x80001234 4\")"
            ));
        }
        let core = match w[1] {
            "master" => 0,
            "slave" => 1,
            c => {
                return Err(format!(
                    "[monitor] watch: {e:?}: core {c:?} (master or slave)"
                ))
            }
        };
        let addr = u32::try_from(num(w[2])?)
            .map_err(|_| format!("[monitor] watch: {e:?}: not a 32-bit address"))?;
        let width = match w.get(3).map(|t| num(t)).transpose()?.unwrap_or(4) {
            n @ (1 | 2 | 4) => n as u8,
            n => return Err(format!("[monitor] watch: {e:?}: width {n} (1, 2 or 4)")),
        };
        out.push(Watch {
            name: w[0].to_string(),
            core,
            addr,
            width,
        });
    }
    Ok(out)
}

/// A watch's value as shown, from its bytes (little-endian), or why there is none.
pub fn watch_value(w: &Watch, bytes: Option<&[u8]>) -> String {
    match bytes {
        Some(b) if b.len() == usize::from(w.width) => {
            let v = b.iter().rev().fold(0u64, |a, &x| a << 8 | u64::from(x));
            format!("{v:0n$x} ({v})", n = 2 * usize::from(w.width))
        }
        _ => "not RAM or ROM".to_string(),
    }
}

/// `n` bytes for the panel: `512 B`, `12.0 K`, `3.25 M`.
pub fn bytes(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1 << 20 => format!("{:.1} K", n as f64 / 1024.0),
        n => format!("{:.2} M", n as f64 / f64::from(1 << 20)),
    }
}

/// An instruction rate at a fixed precision, millions a second with one decimal (`0.4 M`,
/// `45.6 M`, `1234.5 M`): the unit never changes, so the figure keeps its place as it moves.
pub fn rate_fixed(v: f64) -> String {
    format!("{:.1} M", v / 1e6)
}

/// A rate for the panel: `950`, `12.3 k`, `45.6 M`.
pub fn rate(v: f64) -> String {
    match v {
        v if v < 1e3 => format!("{v:.0}"),
        v if v < 1e6 => format!("{:.1} k", v / 1e3),
        v if v < 1e9 => format!("{:.1} M", v / 1e6),
        v => format!("{:.2} G", v / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instruction_rates_keep_their_unit() {
        assert_eq!(rate_fixed(400_000.0), "0.4 M");
        assert_eq!(rate_fixed(45_650_000.0), "45.6 M");
        assert_eq!(rate_fixed(1_234_500_000.0), "1234.5 M");
    }

    #[test]
    fn watches_parse_and_show() {
        let w = parse_watches("tick master 0x8000_1234 4; flags slave 16 1 ;").unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].core, w[0].addr, w[0].width), (0, 0x8000_1234, 4));
        assert_eq!(
            (w[1].name.as_str(), w[1].core, w[1].addr, w[1].width),
            ("flags", 1, 16, 1)
        );
        assert_eq!(parse_watches("a master 0x10").unwrap()[0].width, 4);
        for bad in [
            "a",
            "a cpu 0x10",
            "a master zz",
            "a master 0x1_0000_0000",
            "a master 0 3",
        ] {
            assert!(parse_watches(bad).is_err(), "{bad}");
        }
        assert_eq!(
            watch_value(&w[0], Some(&[0x34, 0x12, 0, 0])),
            "00001234 (4660)"
        );
        assert_eq!(watch_value(&w[1], None), "not RAM or ROM");
    }

    #[test]
    fn modes_from_ipend() {
        assert_eq!(mode_of(0), ("user", None));
        assert_eq!(mode_of(0x10), ("user", None));
        assert_eq!(mode_of(0x8000), ("super", Some(15)));
        assert_eq!(mode_of(0x8010 | 0x40), ("super", Some(6)));
        assert_eq!(mode_of(1), ("emu", Some(0)));
        assert_eq!(level_name(15), "IVG15");
        assert_eq!(level_name(3), "EVX");
    }

    #[test]
    fn unnamed_addresses_are_joined_into_stretches() {
        let names = Names::new([(0x1000, "f".to_string())]);
        let mut p = Profile::new(1000);
        // a loop in unnamed code, an unnamed address far from it, a named function, idle
        for (pc, n) in [
            (0x9_0044u32, 5),
            (0x9_0068, 58),
            (0x9_00b6, 16),
            (0x9_0400, 2),
        ] {
            for _ in 0..n {
                p.push(pc, pc);
            }
        }
        for _ in 0..10 {
            p.push(0x1000, 0x1010);
        }
        for _ in 0..9 {
            p.push(IDLE_KEY, 0);
        }
        let all = p.top(usize::MAX);
        let got: Vec<(String, String, u32)> = places(&names, &all, 24)
            .into_iter()
            .map(|p| (p.name, p.at, p.samples))
            .collect();
        let row = |n: &str, at: &str, s: u32| (n.to_string(), at.to_string(), s);
        assert_eq!(
            got,
            [
                row("00090044", "..000900b6", 79),
                row("f", "+0x10", 10),
                row("(idle)", "", 9),
                row("00090400", "", 2),
            ]
        );
        // the most sampled first, cut to n
        assert_eq!(places(&names, &all, 2).len(), 2);
        assert!(places(&names, &[], 5).is_empty());
    }

    #[test]
    fn elf_symbols_bound_their_functions() {
        let f = |addr, size, name: &str| Sym {
            addr,
            size,
            kind: SymKind::Func,
            name: name.into(),
        };
        let n = Names::from_symbols([
            f(0x100, 0x20, "_sized"),
            f(0x200, 0, "unsized"),
            Sym {
                addr: 0x8000,
                size: 8,
                kind: SymKind::Data,
                name: "_buf".into(),
            },
        ]);
        assert_eq!(n.entry_of(0x11f), Some(0x100));
        assert_eq!(n.entry_of(0x120), None, "past its size");
        assert_eq!(n.entry_of(0x200 + MAX_FN - 1), Some(0x200));
        assert_eq!(n.size(0x100), Some(0x20));
        assert_eq!(n.size(0x200), None);
        assert_eq!(
            n.find("sized"),
            Some(0x100),
            "without the leading underscore"
        );
        assert_eq!(n.find("_buf"), Some(0x8000));
        assert_eq!(n.find("buf"), Some(0x8000));
        assert_eq!(n.data_at(0x8007), Some(("_buf", 7)));
        assert_eq!(n.data_at(0x8008), None);
        assert!(n.name(0x8000).is_none(), "a data object is no function");
        // through the wire's form and back
        let back = Names::from_symbols(n.symbols());
        assert_eq!(back.symbols(), n.symbols());
    }

    #[test]
    fn names_find_the_function_a_pc_is_in() {
        let n = Names::new([
            (0x100, "b".to_string()),
            (0x10, "a".into()),
            (0x100, "c".into()),
        ]);
        assert_eq!(n.entry_of(0x10), Some(0x10));
        assert_eq!(n.entry_of(0xff), Some(0x10));
        assert_eq!(n.entry_of(0x104), Some(0x100));
        assert_eq!(n.name(0x100), Some("c"));
        assert_eq!(n.entry_of(0x8), None);
        assert_eq!(n.entry_of(0x100 + MAX_FN), None);
        let at = |key, pc| {
            let p = place(
                &n,
                &Hot {
                    key,
                    samples: 7,
                    pc,
                },
            );
            (p.name, p.at, p.samples)
        };
        assert_eq!(at(0x10, 0x10), ("a".into(), "+0x0".into(), 7));
        assert_eq!(at(0x10, 0xa4), ("a".into(), "+0x94".into(), 7));
        assert_eq!(at(0x44, 0x44), ("00000044".into(), String::new(), 7));
        assert_eq!(at(IDLE_KEY, 0x30), ("(idle)".into(), String::new(), 7));
        assert_eq!(at(WOKEN_KEY, 0x30), ("(woken)".into(), String::new(), 7));
    }

    #[test]
    fn the_profile_keeps_the_last_samples() {
        let hot = |key, samples, pc| Hot { key, samples, pc };
        let mut p = Profile::new(4);
        for (k, pc) in [(1, 1), (2, 2), (2, 6), (3, 3), (3, 9), (3, 9)] {
            p.push(k, pc);
        }
        // the first two (1, 2) have gone, and the pcs with them
        assert_eq!(p.len(), 4);
        assert_eq!(p.top(5), vec![hot(3, 3, 9), hot(2, 1, 6)]);
        assert_eq!(p.top(1), vec![hot(3, 3, 9)]);
        assert_eq!((p.count(3), p.count(1)), (3, 0));
        // a tie between pcs: the lowest; between keys: the lowest key first
        p.push(2, 8);
        p.push(2, 4);
        assert_eq!(p.top(5), vec![hot(2, 2, 4), hot(3, 2, 9)]);
        p.clear();
        assert!(p.is_empty() && p.top(3).is_empty());
    }

    fn core(executed: u64, insns: u64, compiled: u64) -> CoreMetrics {
        CoreMetrics {
            name: "c".into(),
            hz: 1_000_000_000,
            executed,
            instructions: Some(insns),
            translator: Some(TranslatorFigures {
                compiled,
                compile_us: compiled * 100,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn the_monitor_derives_load_rates_and_histories() {
        let mut m = Monitor::new();
        let at = |g: u64, ex: u64, i: u64, c: u64| Metrics {
            guest_ns: g,
            cores: vec![core(ex, i, c)],
            ..Default::default()
        };
        m.update(0.0, &at(0, 0, 0, 0), Some(1.0));
        assert_eq!(m.cores[0].load, None);
        // 10 ms of guest time at 1 GHz, 4 M cycles executed: 40 %
        m.update(0.01, &at(10_000_000, 4_000_000, 2_000_000, 3), Some(1.0));
        assert_eq!(m.cores[0].load, Some(0.4));
        assert_eq!(m.cores[0].ips_guest, Some(2e8));
        assert!((m.cores[0].ips_host.unwrap() - 2e8).abs() < 1.0);
        assert_eq!(m.cores[0].compiled_1s, 3);
        // a quarter second on: one history sample of what that quarter averaged
        m.update(
            0.3,
            &at(300_000_000, 4_000_000 + 290_000_000, 9_000_000, 10),
            Some(0.97),
        );
        assert_eq!(m.cores[0].load_hist.len(), 1);
        let v: Vec<f32> = m.cores[0].load_hist.values().collect();
        assert!((v[0] - 0.98).abs() < 0.01, "{v:?}");
        assert_eq!(m.speed_hist.values().collect::<Vec<_>>(), vec![0.97]);
        assert_eq!(m.sampled_s, Some(0.3), "when the newest sample was taken");
        // compiles: 10 in the last second
        assert_eq!(m.cores[0].compiled_1s, 10);
        assert!((m.cores[0].compile_ms_1s - 1.0).abs() < 1e-9);
        // the window runs from the newest sample at least a second old (0.3 s here, with
        // nothing published between)
        m.update(2.5, &at(2_500_000_000, 1, 9_000_000, 12), Some(1.0));
        m.update(2.6, &at(2_600_000_000, 2, 9_000_001, 12), Some(1.0));
        assert_eq!(m.cores[0].compiled_1s, 2);
        m.update(3.7, &at(3_700_000_000, 3, 9_000_002, 12), Some(1.0));
        assert_eq!(m.cores[0].compiled_1s, 0);
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(12 * 1024), "12.0 K");
        assert_eq!(rate(12_300_000.0), "12.3 M");
    }
}
