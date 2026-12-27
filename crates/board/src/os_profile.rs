//! `[io] profile`: where each core spends its guest time, by function (`docs/board.md`,
//! "Headless run").
//!
//! The run stops at evenly spaced guest times (`profile_every_us` apart, from `profile_from_ms`
//! up to `profile_to_ms`) and reads each core's pc there. A stop happens only between quanta, at
//! the first quantum boundary at or after the point, and the board's loop carries nothing from
//! one run to the next, so the guest runs exactly as without the profile (the window's monitors
//! rest on the same property, `crates/frontend/tests/monitor_no_effect.rs`; this module's
//! acceptance compares the report's md5 with and without it). A quantum that steps over several
//! points counts its pc once per point, so the counts stay proportional to guest time.
//!
//! A sample is `(idle)` when the core executed nothing since the previous sample (it was in
//! `IDLE`, or woken but not yet running), `(halted)` when the core has stopped, and otherwise the
//! function the pc is in: the nearest entry at or below it in the board file's function tables
//! (`[names] functions`, `[os] functions` and `[names] rom`, merged, and the functions of
//! `[names] elf`, whose names win at a shared address), within its size when an ELF symbol gives
//! one (exactly: a pc past the end of the sized function below it is `(other)`), else at most
//! 64 KiB past it (the tables carry no sizes); a pc no entry covers is `(other)`.
//!
//! `profile.txt`: a `#` line with the window and the interval, then per core (master first) one
//! line per function, most samples first, then `(other)`, `(idle)`, `(halted)` (when any) and
//! `(total)`, each `core<TAB>name<TAB>samples<TAB>percent of the core's total`, the percent with
//! two decimals. Nothing in it depends on the wall clock.

use std::collections::HashMap;
use std::fmt::Write as _;

use bus::{CoreId, CoreState, Machine};

/// A function is taken to end this far past its entry at most.
const MAX_FN: u32 = 0x1_0000;

/// What `[io]` asks of the profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileConfig {
    /// `profile_from_ms`, as ns.
    pub from_ns: u64,
    /// `profile_to_ms`, as ns (`None`: to the end of the run).
    pub to_ns: Option<u64>,
    /// `profile_every_us`, as ns.
    pub every_ns: u64,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        ProfileConfig {
            from_ns: 0,
            to_ns: None,
            every_ns: 100_000,
        }
    }
}

/// Core `id`'s pc (inside the ROM model the board wraps each core in).
fn pc(m: &Machine, id: CoreId) -> u32 {
    let cpu = m.cpu(id);
    match cpu.as_any().downcast_ref::<rom::RomCore>() {
        Some(r) => r.inner().regs().pc,
        None => cpu.regs().pc,
    }
}

/// What a sample of one core was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    /// A function entry.
    Entry(u32),
    Other,
    Idle,
    Halted,
}

/// Sorted function entries, their sizes (0: none known) and names.
#[derive(Clone, Debug, Default)]
pub struct Table {
    sorted: Vec<(u32, u32, String)>,
}

impl Table {
    /// From (address, name) pairs; the later of two names at one address wins.
    pub fn new(entries: impl IntoIterator<Item = (u32, String)>) -> Table {
        Table::sized(entries.into_iter().map(|(a, n)| (a, 0, n)))
    }

    /// From (address, size, name) triples (size 0: unknown); the later of two at one address
    /// wins.
    pub fn sized(entries: impl IntoIterator<Item = (u32, u32, String)>) -> Table {
        let mut sorted: Vec<(u32, u32, String)> = entries.into_iter().collect();
        sorted.sort_by_key(|e| e.0);
        sorted.dedup_by(|b, a| {
            let same = a.0 == b.0;
            if same {
                std::mem::swap(a, b);
            }
            same
        });
        Table { sorted }
    }

    /// The board file's tables merged: `[names] functions`, `[os] functions`, `[names] rom`,
    /// then the functions of `[names] elf` with their sizes.
    pub fn from_file(file: &crate::BoardFile) -> Result<Table, String> {
        let mut all = Vec::new();
        let os = file.os.as_ref().and_then(|o| o.functions.clone());
        for path in [file.functions.clone(), os].into_iter().flatten() {
            let t = crate::names::NameTable::load(Some(&path), file.rom.as_deref(), 0)?;
            all.extend(t.names.into_iter().map(|(a, n)| (a, 0, n)));
        }
        if all.is_empty() && file.rom.is_some() {
            let t = crate::names::NameTable::load(None, file.rom.as_deref(), 0)?;
            all.extend(t.names.into_iter().map(|(a, n)| (a, 0, n)));
        }
        // the ELF's entries after the tables', so they win at a shared address (the sort is
        // stable)
        all.extend(
            file.elf_symbols
                .iter()
                .filter(|s| s.kind == crate::names::SymKind::Func)
                .map(|s| (s.addr, s.size, s.name.clone())),
        );
        Ok(Table::sized(all))
    }

    /// The function `pc` is in: the nearest entry at or below it, within its size when it has
    /// one, else within 64 KiB; `Other` past it.
    fn key(&self, pc: u32) -> Key {
        let i = self.sorted.partition_point(|e| e.0 <= pc);
        match i.checked_sub(1).map(|i| &self.sorted[i]) {
            Some(&(a, size, _)) if pc - a < if size > 0 { size } else { MAX_FN } => Key::Entry(a),
            _ => Key::Other,
        }
    }

    fn name(&self, entry: u32) -> &str {
        match self.sorted.binary_search_by_key(&entry, |e| e.0) {
            Ok(i) => &self.sorted[i].2,
            Err(_) => "?",
        }
    }
}

/// The samples of a run.
pub struct Profiler {
    cfg: ProfileConfig,
    table: Table,
    /// The next sample point, guest ns.
    next: u64,
    /// Per core: the executed count at the previous sample (`None` before the first).
    last: [Option<u64>; 2],
    counts: [HashMap<Key, u64>; 2],
}

impl Profiler {
    pub fn new(cfg: ProfileConfig, table: Table) -> Profiler {
        Profiler {
            cfg,
            table,
            next: if cfg.from_ns == 0 {
                cfg.every_ns
            } else {
                cfg.from_ns
            },
            last: [None; 2],
            counts: Default::default(),
        }
    }

    /// Whether a point at `t` is inside the window.
    fn in_window(&self, t: u64) -> bool {
        t >= self.cfg.from_ns && self.cfg.to_ns.is_none_or(|to| t < to)
    }

    /// Run `b` to `limit_ns` as [`crate::os::OsBoard::run`] does, stopping at the sample points
    /// on the way and sampling there. Returns the run's end (`End::Limit` when it reached
    /// `limit_ns`).
    pub fn run(
        &mut self,
        b: &mut crate::os::OsBoard,
        limit_ns: u64,
        stall_ns: u64,
    ) -> crate::os::End {
        use crate::os::End;
        loop {
            let now = b.machine().now_ns();
            // points already passed (a restore past the window's start): skip them
            if self.next < now && self.last == [None; 2] {
                let k = (now - self.next).div_ceil(self.cfg.every_ns);
                self.next += k * self.cfg.every_ns;
            }
            if !self.in_window(self.next) || self.next > limit_ns {
                return b.run(limit_ns, stall_ns, |_| false);
            }
            let end = b.run(self.next, stall_ns, |_| false);
            let m = b.machine();
            let now = m.now_ns();
            if now >= self.next {
                let mut n = 0;
                while self.next <= now && self.in_window(self.next) {
                    n += 1;
                    self.next += self.cfg.every_ns;
                }
                if self.next <= now {
                    // the window ended inside this quantum
                    self.next = u64::MAX;
                }
                self.sample(m, n);
            }
            if end != End::Limit || now >= limit_ns {
                return end;
            }
        }
    }

    fn sample(&mut self, m: &Machine, n: u64) {
        for i in 0..m.core_count() {
            let id = CoreId(i as u8);
            let executed = m.stats().executed.get(i).copied().unwrap_or(0);
            let key = match m.core_state(id) {
                CoreState::Halted(_) => Key::Halted,
                _ if self.last[i] == Some(executed) => Key::Idle,
                CoreState::Idle => Key::Idle,
                CoreState::Running => self.table.key(pc(m, id)),
            };
            self.last[i] = Some(executed);
            *self.counts[i].entry(key).or_default() += n;
        }
    }

    /// `profile.txt`.
    pub fn text(&self) -> String {
        let mut s = format!(
            "# profile: guest {} ms to {}, every {} us; core\tname\tsamples\tpercent\n",
            self.cfg.from_ns as f64 / 1e6,
            match self.cfg.to_ns {
                Some(t) => format!("{} ms", t as f64 / 1e6),
                None => "the end".into(),
            },
            self.cfg.every_ns as f64 / 1e3
        );
        for (i, core) in ["master", "slave"].iter().enumerate() {
            let c = &self.counts[i];
            let total: u64 = c.values().sum();
            if i > 0 && total == 0 {
                // a unit with one core
                break;
            }
            let pct = |n: u64| {
                if total == 0 {
                    0.0
                } else {
                    100.0 * n as f64 / total as f64
                }
            };
            let mut fns: Vec<(u32, u64)> = c
                .iter()
                .filter_map(|(k, &n)| match k {
                    Key::Entry(a) => Some((*a, n)),
                    _ => None,
                })
                .collect();
            fns.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            for (a, n) in fns {
                let _ = writeln!(s, "{core}\t{}\t{n}\t{:.2}", self.table.name(a), pct(n));
            }
            for (k, name) in [
                (Key::Other, "(other)"),
                (Key::Idle, "(idle)"),
                (Key::Halted, "(halted)"),
            ] {
                let n = c.get(&k).copied().unwrap_or(0);
                if n > 0 || k != Key::Halted {
                    let _ = writeln!(s, "{core}\t{name}\t{n}\t{:.2}", pct(n));
                }
            }
            let _ = writeln!(s, "{core}\t(total)\t{total}\t100.00");
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Table {
        Table::new([
            (0x1000, "audio_block".to_string()),
            (0x2000, "mix".to_string()),
            (0x1000, "audio_block2".to_string()),
        ])
    }

    #[test]
    fn a_pc_is_in_the_nearest_entry_below_it_within_64k() {
        let t = table();
        assert_eq!(t.key(0x0fff), Key::Other);
        assert_eq!(t.key(0x1000), Key::Entry(0x1000));
        assert_eq!(t.key(0x1fff), Key::Entry(0x1000));
        assert_eq!(t.key(0x2000 + 0xffff), Key::Entry(0x2000));
        assert_eq!(t.key(0x2000 + 0x1_0000), Key::Other);
        assert_eq!(t.name(0x1000), "audio_block2", "the later name wins");
    }

    #[test]
    fn a_sized_function_covers_its_size_exactly() {
        let t = Table::sized([
            (0x1000, 0x40, "_sized".to_string()),
            (0x2000, 0, "unsized".to_string()),
        ]);
        assert_eq!(t.key(0x1000), Key::Entry(0x1000));
        assert_eq!(t.key(0x103f), Key::Entry(0x1000));
        assert_eq!(t.key(0x1040), Key::Other, "one past the end");
        assert_eq!(t.key(0x1fff), Key::Other);
        assert_eq!(t.key(0x2000 + 0xffff), Key::Entry(0x2000));
    }

    #[test]
    fn the_board_files_elf_symbols_are_in_the_table() {
        use crate::names::{Sym, SymKind};
        let file = crate::BoardFile {
            elf_symbols: vec![
                Sym {
                    addr: 0x100,
                    size: 0x10,
                    kind: SymKind::Func,
                    name: "_f".into(),
                },
                Sym {
                    addr: 0x200,
                    size: 4,
                    kind: SymKind::Data,
                    name: "_d".into(),
                },
            ],
            ..Default::default()
        };
        let t = Table::from_file(&file).unwrap();
        assert_eq!(t.key(0x10f), Key::Entry(0x100));
        assert_eq!(t.key(0x110), Key::Other);
        assert_eq!(t.key(0x200), Key::Other, "data objects are not functions");
        assert_eq!(t.name(0x100), "_f");
    }

    #[test]
    fn the_text_has_functions_then_other_idle_and_total_per_core() {
        let mut p = Profiler::new(
            ProfileConfig {
                from_ns: 1_000_000,
                to_ns: Some(2_000_000),
                every_ns: 100_000,
            },
            table(),
        );
        p.counts[0].insert(Key::Entry(0x2000), 6);
        p.counts[0].insert(Key::Entry(0x1000), 2);
        p.counts[0].insert(Key::Other, 1);
        p.counts[0].insert(Key::Idle, 1);
        p.counts[1].insert(Key::Halted, 4);
        let t = p.text();
        let want = "\
# profile: guest 1 ms to 2 ms, every 100 us; core\tname\tsamples\tpercent
master\tmix\t6\t60.00
master\taudio_block2\t2\t20.00
master\t(other)\t1\t10.00
master\t(idle)\t1\t10.00
master\t(total)\t10\t100.00
slave\t(other)\t0\t0.00
slave\t(idle)\t0\t0.00
slave\t(halted)\t4\t100.00
slave\t(total)\t4\t100.00
";
        assert_eq!(t, want);
    }

    #[test]
    fn the_window_bounds_the_points() {
        let p = Profiler::new(
            ProfileConfig {
                from_ns: 5,
                to_ns: Some(10),
                every_ns: 1,
            },
            Table::default(),
        );
        assert!(!p.in_window(4));
        assert!(p.in_window(5));
        assert!(p.in_window(9));
        assert!(!p.in_window(10));
        assert_eq!(p.next, 5);
    }
}
