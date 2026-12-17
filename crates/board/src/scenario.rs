//! The scenario: the run configuration of the reference boot emulator (`<run>.json`, written by
//! the maintainers' `boot_run.py`), read into a typed form. Every key the reference's `run()`
//! reads is here, with the same defaults; keys the board does not act on are listed in
//! [`Scenario::ignored`] so a run never silently drops one. The format is the reference's (its
//! header and `run()`), not this project's: the board reads it so that the same run reproduces.

use crate::json::{parse_hex_bytes, Json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A serial peer (`uart_peer`): replies by request id, and the reply delay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UartPeer {
    /// Request id → (reply id, payload).
    pub replies: BTreeMap<u8, (u8, Vec<u8>)>,
    /// Reply delay in core cycles (the reference: 20,000 by default).
    pub delay: Option<u64>,
}

/// An unsolicited frame (`inject`): sent on `uart` at the `nth` entry of the function at `at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inject {
    pub uart: u8,
    pub at: u32,
    pub nth: u32,
    pub route: u8,
    pub id: u8,
    pub data: Vec<u8>,
}

/// The slave SPI-bridge stand-in's configuration (`bridge`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    /// A host directory standing for the slave's `/` (`fs`).
    pub fs: Option<PathBuf>,
    /// eMMC partition images: `boot1`, `boot2`, `user`.
    pub emmc: BTreeMap<String, PathBuf>,
    /// PA6 rises this many cycles after a SPI0 DMA completes.
    pub rise: u64,
    /// PA6 falls this many cycles after the master releases its chip select.
    pub fall: u64,
    /// An io request finishes this many cycles after it was received.
    pub exec: u64,
    pub boot_part_size: u64,
    pub erase_group: u64,
}

impl Default for Bridge {
    fn default() -> Self {
        Bridge {
            fs: None,
            emmc: BTreeMap::new(),
            rise: 20_000,
            fall: 40_000,
            exec: 200_000,
            boot_part_size: 0x40_0000,
            erase_group: 0x400,
        }
    }
}

/// A stubbed function (`stub`): entered, it returns `value` in R0 at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stub {
    pub value: u32,
}

/// The run.
#[derive(Clone, Debug, PartialEq)]
pub struct Scenario {
    pub entry: u32,
    /// Registers set at the start, by the reference's names (`SP`, `RETS`, ...).
    pub regs: BTreeMap<String, u32>,
    pub max_steps: u64,
    pub max_mmr: u64,
    pub flash: Option<PathBuf>,
    pub flash_id: Option<Vec<u8>>,
    pub inputs: [u32; 3],
    pub spi0_answer: u8,
    pub read_or: Vec<(u32, u64)>,
    pub read_and: Vec<(u32, u64)>,
    pub mmr_init: Vec<(u32, u32)>,
    pub idle_cycles: Option<u64>,
    pub mmr_read_cycles: Option<u64>,
    pub cycles_read_cycles: Option<u64>,
    pub quiet_steps: Option<u64>,
    pub spin_iters: Option<u64>,
    pub event_quiet: Option<u64>,
    pub spin_reads: Option<bool>,
    pub dma_sid: BTreeMap<u8, u32>,
    /// Channel → file name the channel's memory-read bytes are saved under.
    pub dma_sink: BTreeMap<u8, String>,
    pub stops: Vec<u32>,
    /// (function entry, nth entry that ends the run).
    pub stop_after: Vec<(u32, u64)>,
    pub stubs: BTreeMap<u32, Stub>,
    pub boot_kernel: bool,
    /// (address, file the memory there must equal at the end).
    pub check_regions: Vec<(u32, PathBuf)>,
    /// (start, end) ranges dumped at the end.
    pub dumps: Vec<(u32, u32)>,
    pub pint: bool,
    pub bridge: Option<Bridge>,
    pub uart_peers: BTreeMap<u8, UartPeer>,
    pub injects: Vec<Inject>,
    /// The spliced image's `patches.json`, relative to the `[paths] root` directory.
    pub patches: Option<PathBuf>,
    /// `guard`: `[lo, hi)`, writes into it are logged in `guard.log` as `blob-write` (the
    /// reference's default is the blob's reserved range `87c00000..87d00000`).
    pub guard: (u32, u32),
    /// `stack`: `[lo, hi)`, the bootloader's stack, where a stored blob address is not an
    /// escaped pointer (the reference's default `88a60000..88a65c00`).
    pub stack: (u32, u32),
    /// The reference's `secRedeliver`: on with `pint`, `bridge` or `uart_peer`.
    pub redeliver: bool,
    /// Keys present in the file that the board does not act on.
    pub ignored: Vec<String>,
}

fn hex32(j: &Json, what: &str) -> Result<u32, String> {
    let v = j
        .as_hex()
        .ok_or_else(|| format!("{what}: not a hex value"))?;
    u32::try_from(v).map_err(|_| format!("{what}: does not fit 32 bits"))
}

fn hex_map<T>(
    cfg: &Json,
    key: &str,
    f: impl Fn(u64) -> Result<T, String>,
) -> Result<Vec<(u32, T)>, String> {
    let mut out = Vec::new();
    if let Some(m) = cfg.get(key).and_then(Json::members) {
        for (a, v) in m {
            let addr = u32::from_str_radix(a, 16).map_err(|e| format!("{key} {a}: {e}"))?;
            let val = v.as_hex().ok_or_else(|| format!("{key} {a}: bad value"))?;
            out.push((addr, f(val)?));
        }
    }
    Ok(out)
}

impl Scenario {
    /// The same run started from the master's reset vector instead of the bootloader's
    /// `_start` (`docs/board.md`, "From reset").
    ///
    /// What the reference's json sets up to stand in for the boot stages before `_start` is
    /// removed, so that the stages produce it themselves: the entry becomes `rom::ENTRY_RESET`, the
    /// registers are the reset state (no json `regs`), `stop`/`stop_after` are dropped (spiboot,
    /// the INIT block and the bootloader all start at the address the json stops at), and of
    /// `mmr_init` only `RCU0_STAT` stays: the boot mode pins (HRM Table 35-16, `BMODE`, read only),
    /// `0x100` = SPI master boot when the json has none. The other `mmr_init` values are the device
    /// state the INIT stage leaves (CGU, DMC, `SPI2_CLK`), which the run must now reach by
    /// executing it. `read_or`/`read_and` (status bits the hardware sets, such as the PLL lock)
    /// stay. The board file must not load `[images] regions`: memory starts empty and the ROM loads
    /// the flash's streams.
    pub fn from_reset(mut self) -> Scenario {
        self.entry = rom::ENTRY_RESET;
        self.regs.clear();
        self.stops.clear();
        self.stop_after.clear();
        let stat = self
            .mmr_init
            .iter()
            .find(|(a, _)| *a == rom::RCU0_STAT)
            .map_or(0x100, |&(_, v)| v);
        self.mmr_init = vec![(rom::RCU0_STAT, stat)];
        self.check_regions.clear();
        self
    }

    /// Read `<dir>/<name>.json` for the run directory `<dir>/<name>` (the reference's layout).
    pub fn for_run_dir(run: &Path) -> Result<Scenario, String> {
        let name = run
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("run directory has no name")?;
        let path = run
            .parent()
            .ok_or("run directory has no parent")?
            .join(format!("{name}.json"));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Scenario::parse(&text)
    }

    /// Parse the configuration text.
    pub fn parse(text: &str) -> Result<Scenario, String> {
        let cfg = Json::parse(text)?;
        let entry = hex32(cfg.get("entry").ok_or("entry missing")?, "entry")?;
        let mut regs = BTreeMap::new();
        if let Some(m) = cfg.get("regs").and_then(Json::members) {
            for (k, v) in m {
                regs.insert(k.clone(), hex32(v, &format!("regs.{k}"))?);
            }
        }
        let mut inputs = [0u32; 3];
        if let Some(a) = cfg.get("inputs").and_then(Json::items) {
            for (i, v) in a.iter().enumerate().take(3) {
                inputs[i] = hex32(v, "inputs")?;
            }
        }
        let mut dma_sid = BTreeMap::new();
        if let Some(m) = cfg.get("dma_sid").and_then(Json::members) {
            for (k, v) in m {
                dma_sid.insert(
                    k.parse::<u8>().map_err(|e| format!("dma_sid {k}: {e}"))?,
                    hex32(v, "dma_sid")?,
                );
            }
        }
        let mut dma_sink = BTreeMap::new();
        if let Some(m) = cfg.get("dma_sink").and_then(Json::members) {
            for (k, v) in m {
                dma_sink.insert(
                    k.parse::<u8>().map_err(|e| format!("dma_sink {k}: {e}"))?,
                    v.as_str().ok_or("dma_sink: file name")?.to_string(),
                );
            }
        }
        let mut stops = Vec::new();
        if let Some(a) = cfg.get("stop").and_then(Json::items) {
            for v in a {
                stops.push(hex32(v, "stop")?);
            }
        }
        let mut stop_after = Vec::new();
        if let Some(a) = cfg.get("stop_after").and_then(Json::items) {
            for v in a {
                let pair = v.items().ok_or("stop_after: expected [addr, n]")?;
                if pair.len() != 2 {
                    return Err("stop_after: expected [addr, n]".into());
                }
                stop_after.push((
                    hex32(&pair[0], "stop_after")?,
                    pair[1].as_u64().ok_or("stop_after: n")?,
                ));
            }
        }
        let mut stubs = BTreeMap::new();
        if let Some(m) = cfg.get("stub").and_then(Json::members) {
            for (a, v) in m {
                let addr = u32::from_str_radix(a, 16).map_err(|e| format!("stub {a}: {e}"))?;
                let value = match v {
                    Json::Obj(_) => {
                        if v.get("load_file").is_some() {
                            return Err(format!(
                                "stub {a}: load_file stubs are not supported by the board"
                            ));
                        }
                        v.get("ret")
                            .map(|r| hex32(r, "stub.ret"))
                            .transpose()?
                            .unwrap_or(0)
                    }
                    _ => hex32(v, "stub")?,
                };
                stubs.insert(addr, Stub { value });
            }
        }
        let mut check_regions = Vec::new();
        if let Some(a) = cfg.get("check_regions").and_then(Json::items) {
            for v in a {
                let pair = v.items().ok_or("check_regions: expected [addr, file]")?;
                if pair.len() != 2 {
                    return Err("check_regions: expected [addr, file]".into());
                }
                check_regions.push((
                    hex32(&pair[0], "check_regions")?,
                    PathBuf::from(pair[1].as_str().ok_or("check_regions: file")?),
                ));
            }
        }
        let range = |key: &str, dflt: (u32, u32)| -> Result<(u32, u32), String> {
            match cfg.get(key).and_then(Json::items) {
                None => Ok(dflt),
                Some(pair) if pair.len() == 2 => Ok((hex32(&pair[0], key)?, hex32(&pair[1], key)?)),
                Some(_) => Err(format!("{key}: expected [lo, hi]")),
            }
        };
        let guard = range("guard", (0x87c0_0000, 0x87d0_0000))?;
        let stack = range("stack", (0x88a6_0000, 0x88a6_5c00))?;
        let mut dumps = Vec::new();
        if let Some(a) = cfg.get("dump").and_then(Json::items) {
            for v in a {
                let pair = v.items().ok_or("dump: expected [lo, hi]")?;
                if pair.len() != 2 {
                    return Err("dump: expected [lo, hi]".into());
                }
                dumps.push((hex32(&pair[0], "dump")?, hex32(&pair[1], "dump")?));
            }
        }
        let bridge = match cfg.get("bridge") {
            None => None,
            Some(b) => {
                let mut br = Bridge::default();
                if let Some(p) = b.get("fs").and_then(Json::as_str) {
                    br.fs = Some(PathBuf::from(p));
                }
                if let Some(m) = b.get("emmc").and_then(Json::members) {
                    for (k, v) in m {
                        br.emmc.insert(
                            k.clone(),
                            PathBuf::from(v.as_str().ok_or("bridge.emmc: file")?),
                        );
                    }
                }
                for (key, slot) in [
                    ("rise", &mut br.rise),
                    ("fall", &mut br.fall),
                    ("exec", &mut br.exec),
                ] {
                    if let Some(v) = b.get(key).and_then(Json::as_u64) {
                        *slot = v;
                    }
                }
                for (key, slot) in [
                    ("boot_part_size", &mut br.boot_part_size),
                    ("erase_group", &mut br.erase_group),
                ] {
                    if let Some(v) = b.get(key).and_then(Json::as_hex) {
                        *slot = v;
                    }
                }
                Some(br)
            }
        };
        let mut uart_peers = BTreeMap::new();
        if let Some(m) = cfg.get("uart_peer").and_then(Json::members) {
            for (k, v) in m {
                let mut peer = UartPeer::default();
                if let Some(r) = v.get("replies").and_then(Json::members) {
                    for (req, rule) in r {
                        let req = u8::from_str_radix(req, 16)
                            .map_err(|e| format!("uart_peer reply {req}: {e}"))?;
                        let id = rule
                            .get("id")
                            .map(|x| hex32(x, "uart_peer.id"))
                            .transpose()?
                            .map_or(req, |x| x as u8);
                        let data = rule
                            .get("data")
                            .and_then(Json::as_str)
                            .map_or(Vec::new(), parse_hex_bytes);
                        peer.replies.insert(req, (id, data));
                    }
                }
                peer.delay = v.get("delay").and_then(Json::as_u64);
                uart_peers.insert(
                    k.parse::<u8>().map_err(|e| format!("uart_peer {k}: {e}"))?,
                    peer,
                );
            }
        }
        let mut injects = Vec::new();
        if let Some(a) = cfg.get("inject").and_then(Json::items) {
            for ij in a {
                injects.push(Inject {
                    uart: ij.get("uart").and_then(Json::as_u64).unwrap_or(0) as u8,
                    at: hex32(ij.get("at").ok_or("inject: at")?, "inject.at")?,
                    nth: ij.get("nth").and_then(Json::as_u64).unwrap_or(1) as u32,
                    route: hex32(ij.get("route").ok_or("inject: route")?, "inject.route")? as u8,
                    id: hex32(ij.get("id").ok_or("inject: id")?, "inject.id")? as u8,
                    data: ij
                        .get("data")
                        .and_then(Json::as_str)
                        .map_or(Vec::new(), parse_hex_bytes),
                });
            }
        }
        let pint = cfg.get("pint").and_then(Json::as_bool).unwrap_or(false);
        let redeliver = pint || bridge.is_some() || !uart_peers.is_empty();
        let known = [
            "entry",
            "max_steps",
            "max_mmr",
            "regs",
            "flash",
            "flash_id",
            "inputs",
            "spi0_answer",
            "read_or",
            "read_and",
            "mmr_init",
            "idle_cycles",
            "mmr_read_cycles",
            "cycles_read_cycles",
            "quiet_steps",
            "spin_iters",
            "event_quiet",
            "spin_reads",
            "dma_sid",
            "dma_sink",
            "stop",
            "stop_after",
            "stub",
            "boot_kernel",
            "check_regions",
            "dump",
            "pint",
            "bridge",
            "uart_peer",
            "inject",
            "patches",
            "rom_extra",
            "out",
            "progress",
            "guard",
            "watch",
            "stack",
        ];
        let acted = ["rom_extra", "out", "progress", "watch"];
        let mut ignored = Vec::new();
        if let Some(m) = cfg.members() {
            for k in m.keys() {
                if !known.contains(&k.as_str()) || acted.contains(&k.as_str()) {
                    ignored.push(k.clone());
                }
            }
        }
        Ok(Scenario {
            entry,
            regs,
            max_steps: cfg
                .get("max_steps")
                .and_then(Json::as_u64)
                .unwrap_or(10_000_000),
            max_mmr: cfg
                .get("max_mmr")
                .and_then(Json::as_u64)
                .unwrap_or(u64::MAX),
            flash: cfg.get("flash").and_then(Json::as_str).map(PathBuf::from),
            flash_id: cfg
                .get("flash_id")
                .and_then(Json::as_str)
                .map(parse_hex_bytes),
            inputs,
            spi0_answer: cfg
                .get("spi0_answer")
                .map(|v| hex32(v, "spi0_answer"))
                .transpose()?
                .map_or(0xff, |v| v as u8),
            read_or: hex_map(&cfg, "read_or", Ok)?,
            read_and: hex_map(&cfg, "read_and", Ok)?,
            mmr_init: hex_map(&cfg, "mmr_init", |v| {
                u32::try_from(v).map_err(|_| "mmr_init: value".to_string())
            })?,
            idle_cycles: cfg.get("idle_cycles").and_then(Json::as_u64),
            mmr_read_cycles: cfg.get("mmr_read_cycles").and_then(Json::as_u64),
            cycles_read_cycles: cfg.get("cycles_read_cycles").and_then(Json::as_u64),
            quiet_steps: cfg.get("quiet_steps").and_then(Json::as_u64),
            spin_iters: cfg.get("spin_iters").and_then(Json::as_u64),
            event_quiet: cfg.get("event_quiet").and_then(Json::as_u64),
            spin_reads: cfg.get("spin_reads").and_then(Json::as_bool),
            dma_sid,
            dma_sink,
            stops,
            stop_after,
            stubs,
            boot_kernel: cfg
                .get("boot_kernel")
                .and_then(Json::as_bool)
                .unwrap_or(false),
            check_regions,
            dumps,
            pint,
            bridge,
            uart_peers,
            injects,
            patches: cfg.get("patches").and_then(Json::as_str).map(PathBuf::from),
            guard,
            stack,
            redeliver,
            ignored,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_keys_refboot_reads() {
        let s = Scenario::parse(
            r#"{"entry": "11a00000", "max_steps": 5, "regs": {"SP": "0x11b01ff0"},
                "inputs": ["0x4", "0x0", "0x20"], "read_or": {"20002008": "0x5"},
                "mmr_init": {"20000004": "0x100"}, "cycles_read_cycles": 4000,
                "dma_sid": {"4": "0x26"}, "dma_sink": {"4": "spi0_dma_tx.bin"},
                "stop": ["11a00000"], "stop_after": [["88a35da2", 60]],
                "stub": {"04000054": "0", "04000048": {"ret": "1"}},
                "boot_kernel": true, "check_regions": [["8002000", "/x/a.bin"]],
                "dump": [["11800000", "11804000"]], "pint": true,
                "bridge": {"fs": "/f", "emmc": {"boot1": "/b1"}, "rise": 7},
                "uart_peer": {"0": {"replies": {"05": {"id": "06", "data": "40"}}, "delay": 9}},
                "inject": [{"uart": 0, "at": "88a35da2", "nth": 2, "route": "14", "id": "42", "data": "0001"}],
                "patches": "work/x.json", "rom_extra": {}, "out": "/o", "guard": ["1", "2"]}"#,
        )
        .unwrap();
        assert_eq!(s.entry, 0x11a0_0000);
        assert_eq!(s.regs["SP"], 0x11b0_1ff0);
        assert_eq!(s.inputs, [4, 0, 0x20]);
        assert_eq!(s.read_or, [(0x2000_2008, 5)]);
        assert_eq!(s.mmr_init, [(0x2000_0004, 0x100)]);
        assert_eq!(s.cycles_read_cycles, Some(4000));
        assert_eq!(s.dma_sid[&4], 0x26);
        assert_eq!(s.dma_sink[&4], "spi0_dma_tx.bin");
        assert_eq!(s.stops, [0x11a0_0000]);
        assert_eq!(s.stop_after, [(0x88a3_5da2, 60)]);
        assert_eq!(s.stubs[&0x0400_0054].value, 0);
        assert_eq!(s.stubs[&0x0400_0048].value, 1);
        assert!(s.boot_kernel);
        assert_eq!(s.check_regions[0].0, 0x0800_2000);
        assert_eq!(s.dumps, [(0x1180_0000, 0x1180_4000)]);
        let b = s.bridge.as_ref().unwrap();
        assert_eq!(b.rise, 7);
        assert_eq!(b.fall, 40_000);
        assert_eq!(b.emmc["boot1"], PathBuf::from("/b1"));
        assert_eq!(s.uart_peers[&0].replies[&5], (6, vec![0x40]));
        assert_eq!(s.uart_peers[&0].delay, Some(9));
        assert_eq!(s.injects[0].nth, 2);
        assert_eq!(s.injects[0].data, [0, 1]);
        assert!(s.redeliver);
        assert_eq!(s.max_mmr, u64::MAX);
        assert_eq!(s.ignored, ["out", "rom_extra"]);
        assert_eq!(s.guard, (1, 2));
        assert_eq!(s.stack, (0x88a6_0000, 0x88a6_5c00));
        assert!(Scenario::parse(r#"{"entry": "0", "stub": {"1": {"load_file": "x"}}}"#).is_err());
    }
}
