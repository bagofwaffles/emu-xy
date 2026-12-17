//! `[dcache]`: the data cache's contents and the coherency checker (`bus::dcache`), off by
//! default, so that a board file without the table runs, hashes and snapshots as before
//! (`docs/board.md`, "Data cache").

use bus::dcache::{DcacheConfig, OnReconfig, Policy};

/// The `[dcache]` keys.
pub const DCACHE_KEYS: &[&str] = &[
    "contents",
    "check",
    "cores",
    "policy",
    "seed",
    "reconfig",
    "stop",
    "log_limit",
];

/// The `[dcache]` table as read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DcacheSection {
    /// The configuration both chips' buses get, when on.
    pub cfg: DcacheConfig,
    /// `cores`: `both` (the default), `master` or `slave`.
    pub master: bool,
    pub slave: bool,
}

impl DcacheSection {
    pub fn parse(t: &crate::toml::Toml) -> Result<DcacheSection, String> {
        let keys = t.keys("dcache");
        if keys.is_empty() {
            return Ok(DcacheSection::default());
        }
        let flag = |key: &str| -> Result<bool, String> {
            match (t.bool("dcache", key), keys.contains(&key)) {
                (Some(b), _) => Ok(b),
                (None, false) => Ok(false),
                (None, true) => Err(format!("[dcache] {key} is `true` or `false`")),
            }
        };
        let int = |key: &str| -> Result<Option<u64>, String> {
            match (t.int("dcache", key), keys.contains(&key)) {
                (Some(v), _) => u64::try_from(v)
                    .map(Some)
                    .map_err(|_| format!("[dcache] {key} is 0 or more")),
                (None, false) => Ok(None),
                (None, true) => Err(format!("[dcache] {key} is an integer")),
            }
        };
        let policy = match t.str("dcache", "policy") {
            None | Some("round_robin") => Policy::RoundRobin,
            Some("lru") => Policy::Lru,
            Some("random") => Policy::Random,
            Some(p) => return Err(format!("[dcache] policy {p:?}: round_robin, lru or random")),
        };
        let on_reconfig = match t.str("dcache", "reconfig") {
            None | Some("drop") => OnReconfig::Drop,
            Some("write_back") => OnReconfig::WriteBack,
            Some(p) => return Err(format!("[dcache] reconfig {p:?}: drop or write_back")),
        };
        let (master, slave) = match t.str("dcache", "cores") {
            None | Some("both") => (true, true),
            Some("master") => (true, false),
            Some("slave") => (false, true),
            Some(c) => return Err(format!("[dcache] cores {c:?}: both, master or slave")),
        };
        let cfg = DcacheConfig {
            contents: flag("contents")?,
            check: flag("check")?,
            policy,
            seed: int("seed")?.unwrap_or(1),
            on_reconfig,
            stop: flag("stop")?,
            log_limit: int("log_limit")?.unwrap_or(100) as usize,
        };
        if !cfg.on() {
            return Ok(DcacheSection::default());
        }
        Ok(DcacheSection { cfg, master, slave })
    }

    /// The configuration of core `k` (0 master, 1 slave).
    pub fn for_core(&self, k: usize) -> DcacheConfig {
        if (k == 0 && self.master) || (k == 1 && self.slave) {
            self.cfg.clone()
        } else {
            DcacheConfig::default()
        }
    }

    /// Fold into the board's config hash: nothing when off.
    pub fn hash(&self, h: u64) -> u64 {
        if !self.cfg.on() {
            return h;
        }
        let c = &self.cfg;
        let text = format!(
            "dcache {} {} {} {} {:?} {} {:?} {}",
            c.contents, c.check, self.master, self.slave, c.policy, c.seed, c.on_reconfig, c.stop
        );
        crate::os_snap::fnv64(h, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardFile;
    use std::path::Path;

    #[test]
    fn off_by_default_and_parsed() {
        let off = BoardFile::parse("[os]\n", Path::new("/")).unwrap();
        assert_eq!(off.dcache, DcacheSection::default());
        let on = BoardFile::parse(
            "[os]\n[dcache]\ncontents = true\ncheck = true\npolicy = \"random\"\nseed = 7\n\
             cores = \"slave\"\nstop = true\n",
            Path::new("/"),
        )
        .unwrap();
        assert!(on.dcache.cfg.contents && on.dcache.cfg.check && on.dcache.cfg.stop);
        assert_eq!(on.dcache.cfg.policy, Policy::Random);
        assert_eq!(on.dcache.cfg.seed, 7);
        assert!(!on.dcache.for_core(0).on());
        assert!(on.dcache.for_core(1).on());
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&on)
        );
        let none = BoardFile::parse("[os]\n[dcache]\ncontents = false\n", Path::new("/")).unwrap();
        assert_eq!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&none)
        );
        assert!(BoardFile::parse("[os]\n[dcache]\npolicy = \"fifo\"\n", Path::new("/")).is_err());
        // a board file may name the OS board's images by flags alone, so it parses without [os]
        assert!(BoardFile::parse("[dcache]\ncheck = true\n", Path::new("/"))
            .unwrap()
            .dcache
            .cfg
            .on());
    }

    fn board(extra: &str) -> crate::os::OsBoard {
        let file = BoardFile::parse(&format!("[os]\n{extra}"), Path::new("/")).unwrap();
        crate::os::OsBoard::new(
            &file,
            Box::new(cpu_bf::interp::Interp::new()),
            Box::new(cpu_bf::interp::Interp::new()),
            // `JUMP.S 0` at 0x11a00000
            crate::os_reset::tests::flash(&[0x00, 0x20]),
            images::emmc::EmmcImage::new(images::emmc::Geometry::opxy(1)),
            crate::os::Observers::NONE,
        )
        .unwrap()
    }

    /// The scenario board has no data cache model: it refuses the table, not ignores it.
    #[test]
    fn a_scenario_run_refuses_the_table() {
        let run = |text: &str| {
            let file = BoardFile::parse(text, Path::new("/")).unwrap();
            let out = std::env::temp_dir().join(format!("board-dcache-{}", std::process::id()));
            let cpu = Box::new(cpu_bf::interp::Interp::new());
            let scenario = crate::scenario::Scenario::parse("{\"entry\": \"0x08000000\"}").unwrap();
            let r = crate::Board::new(cpu, &file, scenario, &out);
            let _ = std::fs::remove_dir_all(&out);
            r.err()
        };
        let e = run("[dcache]\ncheck = true\n").expect("refused");
        assert!(e.starts_with("[dcache] "), "{e}");
        let off = run("[dcache]\ncheck = false\n").unwrap_or_default();
        assert!(!off.contains("[dcache]"), "{off}");
    }

    /// A checkpoint holds the lines, the replacement state and the generator beside the RAM, and
    /// the finding a run stopped at: going back to one puts all of them back.
    #[test]
    fn a_checkpoint_keeps_the_lines_and_clears_a_later_stop() {
        use cpu_api::{Bus, DcacheMode, DcacheOp, Width};
        const A: u32 = 0x8000_0100;
        const WB: DcacheMode = DcacheMode::WriteBack(0);
        let mut b =
            board("[dcache]\ncontents = true\ncheck = true\nstop = true\npolicy = \"random\"\n");
        let store = |b: &mut crate::os::OsBoard, addr: u32, v: u32| {
            let bus = b.machine().bus_mut(bus::CoreId(0));
            let op = DcacheOp::Store {
                pc: 0,
                addr,
                width: 4,
                value: u64::from(v),
                mode: WB,
                end: WB,
            };
            bus.dcache(&op);
            bus.write(addr, Width::B4, u64::from(v)).unwrap();
        };
        let load = |b: &mut crate::os::OsBoard, addr: u32, mode: DcacheMode| {
            let bus = b.machine().bus_mut(bus::CoreId(0));
            let op = DcacheOp::Load {
                pc: 0,
                addr,
                width: 4,
                mode,
                end: mode,
            };
            match bus.dcache(&op) {
                cpu_api::DcacheAnswer::Value(v) => v as u32,
                _ => bus.read(addr, Width::B4).unwrap() as u32,
            }
        };
        let state = |b: &mut crate::os::OsBoard| {
            let mut s = Vec::new();
            b.machine()
                .bus(bus::CoreId(0))
                .write_dcache(&mut s)
                .unwrap();
            s
        };
        store(&mut b, A, 0x1111_1111);
        // in a set nothing else uses: still held, and dirty, at the restore
        store(&mut b, A + 0x80, 0x3333_3333);
        let before = state(&mut b);
        let c = b.checkpoint(None);
        // after it: the line changed, others taken, a corruption found
        store(&mut b, A, 0x2222_2222);
        for k in 1..8 {
            store(&mut b, A + k * 0x2000, k);
        }
        store(&mut b, A + 0x40, 5);
        load(&mut b, A + 0x40, DcacheMode::Uncached);
        assert!(b.machine().bus(bus::CoreId(0)).dcache_stopped().is_some());
        assert_ne!(state(&mut b), before);
        b.restore_checkpoint(&c).unwrap();
        assert!(b.machine().bus(bus::CoreId(0)).dcache_stopped().is_none());
        assert_eq!(state(&mut b), before);
        assert_eq!(load(&mut b, A, WB), 0x1111_1111, "the core's");
        assert_eq!(load(&mut b, A + 0x80, WB), 0x3333_3333);
        assert_eq!(load(&mut b, A, DcacheMode::Uncached), 0, "memory's");
        for k in 1..8 {
            assert_eq!(load(&mut b, A + k * 0x2000, DcacheMode::Uncached), 0);
        }
    }
}
