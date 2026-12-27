#![forbid(unsafe_code)]
//! `board`: the OP-XY as a machine: the master core's bus with the bootloader
//! subset of devices (`devices::bootloader`), the slave's stand-in on it (the SPI bridge
//! responder, [`bridge`], when the second core is not run; with it the slave's own firmware
//! answers), image loading, reset and register setup, and the scenario runner that reproduces
//! the reference runs of the maintainers' whole-image reference boot emulator ([`runner`]).
//!
//! The board is generic over the core: it takes any `Box<dyn Cpu>`. For the reference-faithful
//! runs the core must implement `Cpu::set_step_controller`; a core that keeps RAM of its own
//! (`Cpu::own_ram`) gets its images and outside writes through that and the
//! bus's RAM buffers mirror it (`docs/board.md`, "RAM").
//!
//! Inputs are read at run time from the paths the board file names and `OPXY_IMAGES`; nothing of TE's
//! images is in this crate (CONTRIBUTING.md).

pub mod boot;
pub mod bridge;
pub mod dcache;
pub mod elf;
pub mod fastset;
pub mod json;
pub mod names;
pub mod os;
pub mod os_images;
pub mod os_io;
pub mod os_only;
pub mod os_profile;
pub mod os_reset;
pub mod os_snap;
pub mod os_usb;
pub mod program;
pub mod runner;
pub mod scenario;
pub mod slave;
pub mod strict;
pub mod toml;

use crate::bridge::{BridgeDevice, BridgeRx, BridgeTx, State as BridgeState};
use crate::names::NameTable;
use crate::runner::{BoardBus, Controller, Request, Sim};
use crate::scenario::Scenario;
use bus::{CoreId, DeviceId, MemoryMap, SystemBus};
use cpu_api::{AccessKind, Budget, Bus, Cpu, Exit, Hooks, MmrEvent};
use devices::bootloader::{self, Config, Extras, UartPeerConfig};
use devices::bridge as bridge_link;
use devices::dma::Token;
use devices::gpio::PORT_C;
use devices::time::{TimePolicy, EVENT_AFTER_BLOCKED_WAIT};
use devices::uart::Rule;
use rom::{Outcome, RomModel};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

/// The device clock the reference scenario runner configures: 1 GHz, so that one timeline
/// nanosecond is one core cycle and the reference's cycle counts convert without rounding
/// (`docs/board.md`).
pub const M1_CLOCK_HZ: u64 = 1_000_000_000;

/// The board file: where the images and tables are, the core,
/// the run, a program, the trace outputs and the scenario (`docs/cli.md` has the reference).
/// Paths are resolved against the file's directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardFile {
    /// `[board] device`: the unit, `"op-xy"` (the default) or `"op-1-field"`, on the OS board;
    /// or `"tx-6"`, a machine of its own, which the window runs from [`BoardFile::tx6`].
    pub model: images::Model,
    /// `[tx6]`: what the TX-6 starts with; only with that device, which needs it.
    pub tx6: Option<Tx6Section>,
    /// `[images] regions`: the bootloader's region table (`addr<TAB>size<TAB>file<TAB>name`),
    /// loaded for a `_start` run as the reference's program holds them.
    pub regions: Option<PathBuf>,
    /// `[images] flash`: a whole SPI flash image; overrides the scenario's flash path. On an OS
    /// board it is one of the boot sources ([`BoardFile::boot`]).
    pub flash: Option<PathBuf>,
    /// `[images] bootloader`: on an OS board, a bootloader LDR stream booted from a built flash
    /// in place of the downloaded waffle-boot; `"waffle-boot"` (kept as `None`) names the downloaded
    /// one. Not with `flash`.
    pub bootloader: Option<PathBuf>,
    /// `[names] functions`: the function table.
    pub functions: Option<PathBuf>,
    /// `[names] rom`: the ROM routine table.
    pub rom: Option<PathBuf>,
    /// `[names] elf`: ELF files whose symbol tables name functions (with sizes) and data
    /// objects (`elf`), as written: space-separated paths.
    pub elf: Vec<PathBuf>,
    /// Their symbols, read when the board file is parsed (a bad file fails the load), the
    /// files in order. Changes no guest behaviour: not in the config hash.
    pub elf_symbols: Vec<names::Sym>,
    /// `[paths] root`: the root directory the scenario's relative paths (`patches`) are
    /// under.
    pub root: Option<PathBuf>,
    /// `[rom] i64_div_remainder`: whether the ROM model's 64-bit divisions (`rom_i64_div` and
    /// `rom_u64_div`) write the remainder to R3:R2 (the `rom` crate's default, as the firmware's
    /// callers expect); `false` reproduces the reference's model for the comparisons
    /// (`docs/board.md`, differences table).
    pub rom_i64_div_remainder: bool,
    /// `[cpu]`: the core per CPU, the tier, the clock.
    pub cpu: CpuSection,
    /// `[run]`: the quantum and the limits.
    pub run: RunSection,
    /// `[program]`: a flat program to run instead of a reference scenario ([`program`]).
    pub program: Option<ProgramSection>,
    /// `[trace]`: the output file names of a program run ([`program`]; [`Board`] writes its
    /// fixed set, `docs/board.md` "Outputs").
    pub trace: TraceSection,
    /// `[scenario]`: the reference run and the input script.
    pub scenario: ScenarioSection,
    /// `[os]`: the OS board ([`os`]), both cores from reset to the OS.
    pub os: Option<os::OsSection>,
    /// `[io]`: what a headless OS run writes (`os_io`).
    pub io: os_io::IoSection,
    /// `[usb]`: a host on the OS board's USB0 cable (`os_usb`).
    pub usb: Option<os_usb::UsbSection>,
    /// `[nordic]`: the OS board's Nordic peer's info and DFU behaviour
    /// (`devices::nordic`); none is `silent`, the peer that answers no DFU.
    pub nordic: Option<devices::nordic::DfuConfig>,
    /// `[psoc]`: the OS board's PSoC peer's own bootloader (`devices::psoc_boot`); none
    /// is `none`, the peer without one.
    pub psoc: Option<devices::psoc_boot::BootConfig>,
    /// `[report] only`: limit the OS run's report to guest addresses in these ranges
    /// ([`os_only`]). Changes no guest behaviour: not in the config hash.
    pub report_only: Option<os_only::ReportOnly>,
    /// `[monitor] watch`: guest addresses the window shows live, as written (`docs/frontend.md`,
    /// "Watches"; the window parses it). Changes no guest behaviour: not in the config hash.
    pub monitor_watch: Option<String>,
    /// `[strict]`: silicon behaviours turned on ([`strict`]); in the config hash only when on.
    pub strict: strict::StrictSection,
    /// `[dcache]`: the data cache's contents and the coherency checker ([`dcache`]); in the
    /// config hash only when on.
    pub dcache: dcache::DcacheSection,
}

/// What the TX-6 starts with (`[tx6]`): its firmware, or its memories as they are on a unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tx6Section {
    /// `firmware`: a firmware folder (`blackfin/bin`, `ble/bin`), from which both flashes are
    /// made.
    pub firmware: Option<PathBuf>,
    /// `flash`: a unit's whole 2 MiB SPI flash, instead of the one made from the firmware.
    pub flash: Option<PathBuf>,
}

/// Which core implementation runs a CPU (`[cpu] master`/`slave`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoreImpl {
    /// The custom core, `crates/cpu-bf`.
    #[default]
    CpuBf,
}

/// The custom core's tier (`[cpu] tier`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tier {
    /// The accurate interpreter (`cpu_bf::interp`).
    Interp,
    /// The translator (`cpu_bf::translate`).
    Translator,
    /// The interpreter with the timing model installed (`TimingMode::Model`,
    /// `docs/timing_model.md`): the board advances by the model's cycles, so a core's load is
    /// model cycles over clock cycles. Slow: for measurements against a unit.
    Model,
    /// The translator with the timing model (`docs/translator.md`, "Timed translation"):
    /// translated code charged with the model's static block costs, so a core's load is the
    /// model's at translated speed. What a board file without `[cpu] tier` runs on.
    #[default]
    Timed,
}

impl Tier {
    /// `interp`, `translator`, `model` or `timed`.
    pub fn parse(s: &str) -> Result<Tier, String> {
        match s {
            "interp" => Ok(Tier::Interp),
            "translator" => Ok(Tier::Translator),
            "model" => Ok(Tier::Model),
            "timed" => Ok(Tier::Timed),
            _ => Err(format!(
                "unknown tier `{s}` (interp, translator, model or timed)"
            )),
        }
    }

    /// The name [`Tier::parse`] reads.
    pub fn name(self) -> &'static str {
        match self {
            Tier::Interp => "interp",
            Tier::Translator => "translator",
            Tier::Model => "model",
            Tier::Timed => "timed",
        }
    }
}

/// `[cpu]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuSection {
    /// `master = "cpu-bf"` (default `cpu-bf`).
    pub master: CoreImpl,
    /// `slave = "cpu-bf"`: a second core ([`Board::with_slave`]); absent, one core.
    pub slave: Option<CoreImpl>,
    /// `tier = "timed" | "translator" | "model" | "interp"` (default `timed`; `emu-xy run --core`
    /// overrides it).
    pub tier: Tier,
    /// `hz`: the core clock of a program run (default `devices::bootloader`'s CCLK).
    pub hz: Option<u64>,
    /// `code_cache = "DIR"`: the translator's persistent code cache (relative to the board
    /// file; `docs/translator.md`). Off when absent. [`CpuSection::code_cache_dir`] applies
    /// `EMU_XY_CODE_CACHE`.
    pub code_cache: Option<PathBuf>,
    /// `timing_overrides = "FILE"`: rule values for the `model` tier, lines `RULE-KEY VALUE
    /// [STATUS]` (`cpu_bf::timing::TimingConfig::load`, relative to the board file).
    pub timing_overrides: Option<PathBuf>,
}

impl CpuSection {
    /// The code cache directory in effect: `EMU_XY_CODE_CACHE` (a directory, or `off`) over
    /// `code_cache`. The cache holds host code compiled from the user's images: derived from
    /// them, it must live outside the repository (`docs/translator.md`).
    pub fn code_cache_dir(&self) -> Option<PathBuf> {
        match std::env::var_os("EMU_XY_CODE_CACHE") {
            Some(v) if v == "off" || v.is_empty() => None,
            Some(v) => Some(PathBuf::from(v)),
            None => self.code_cache.clone(),
        }
    }
}

/// `[run]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSection {
    /// `quantum_ns`: the machine's quantum for a program run (`docs/timing_model.md`; default 10,000 ns).
    pub quantum_ns: Option<u64>,
    /// `limit_ns`: board time a program run stops at (default 1 s).
    pub limit_ns: Option<u64>,
}

/// `[program]`: a flat binary loaded at `base` and started at `entry` with no ROM.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramSection {
    /// `file`: the bytes.
    pub file: PathBuf,
    /// `base` (default `0x11a00000`, L1 instruction SRAM).
    pub base: u32,
    /// `entry` (default `base`).
    pub entry: Option<u32>,
    /// `sp`: SP and FP at the start (default `0x11b01ff0`, as the reference's `_start` runs).
    pub sp: u32,
}

/// `[trace]`: file names under the output directory; `""` turns one off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceSection {
    /// `mmr` (default `mmr.log`).
    pub mmr: String,
    /// `functions` (default `trace.log`).
    pub functions: String,
    /// `events`: the input events the run was fed, in the script format (default
    /// `events.log`).
    pub events: String,
}

impl Default for TraceSection {
    fn default() -> Self {
        TraceSection {
            mmr: "mmr.log".into(),
            functions: "trace.log".into(),
            events: "events.log".into(),
        }
    }
}

/// `[scenario]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScenarioSection {
    /// `run`: a reference run directory (its `<run>.json` beside it) or the `.json` itself.
    pub run: Option<PathBuf>,
    /// `from_reset`: start the run at the reset vector ([`Scenario::from_reset`]).
    pub from_reset: bool,
    /// `script`: input events (`docs/devices/input_script.md`).
    pub script: Option<PathBuf>,
}

const KEYS: &[(&str, &[&str])] = &[
    (
        "cpu",
        &[
            "master",
            "slave",
            "tier",
            "hz",
            "code_cache",
            "timing_overrides",
        ],
    ),
    ("board", &["device"]),
    ("tx6", &["firmware", "flash"]),
    ("run", &["quantum_ns", "limit_ns"]),
    ("program", &["file", "base", "entry", "sp"]),
    ("trace", &["mmr", "functions", "events"]),
    ("scenario", &["run", "from_reset", "script"]),
    (
        "os",
        &[
            "emmc",
            "os",
            "content",
            "functions",
            "stall_ms",
            "log_from_ms",
            "fine_quantum_ns",
            "fine_window_us",
            "fine_idle_us",
            "fine_policy",
            "overrun",
            "restore",
            "fast_start_ms",
            "crc_table",
            "crc_whiten",
            "crc",
            "reset_memory",
            "otp",
            "otp_slave",
            "emmc_flush_ns",
            "emmc_flush_fail",
            "emmc_cache",
            "user_area",
            "read_faults",
            "reset_values",
            "id_registers",
            "write_masks",
        ],
    ),
    ("io", os_io::IO_KEYS),
    ("strict", strict::STRICT_KEYS),
    ("dcache", dcache::DCACHE_KEYS),
    ("report", &["only", "entry"]),
    ("monitor", &["watch"]),
    ("usb", os_usb::USB_KEYS),
    (
        "nordic",
        &[
            "behaviour",
            "sw_version",
            "bl_version",
            "boot_slot",
            "enter_ms",
            "exit_ms",
            "reply_ms",
        ],
    ),
    (
        "psoc",
        &[
            "behaviour",
            "key",
            "silicon_id",
            "silicon_rev",
            "bl_version",
            "arrays",
            "check",
            "enter_ms",
            "return_ms",
            "application",
            "app_valid",
            "version",
            "before_enter",
        ],
    ),
];

/// `[psoc]`: the PSoC peer's bootloader. `behaviour = "none"` (or no table) is the peer
/// without one, and then the other keys are read and checked but change nothing.
fn psoc_section(t: &toml::Toml, base: &Path) -> Result<devices::psoc_boot::BootConfig, String> {
    use devices::psoc_boot::{BeforeEnter, Behaviour, BootConfig, Check, Cyacd};
    let d = BootConfig::default();
    let e = |key: &str, what: String| format!("[psoc] {key}: {what}");
    let int = |key: &str, max: u64| -> Result<Option<u64>, String> {
        match t.int("psoc", key) {
            None if t.str("psoc", key).is_some() => Err(e(key, "a number".into())),
            None => Ok(None),
            Some(v) if v < 0 || v as u64 > max => {
                Err(e(key, format!("{v:#x} is outside 0 to {max:#x}")))
            }
            Some(v) => Ok(Some(v as u64)),
        }
    };
    let text = |key: &str| -> Result<Option<&str>, String> {
        match (t.str("psoc", key), t.int("psoc", key), t.bool("psoc", key)) {
            (Some(s), _, _) => Ok(Some(s)),
            (None, None, None) => Ok(None),
            _ => Err(e(key, "a string".into())),
        }
    };
    let ms = |key: &str, dflt: u64| -> Result<u64, String> {
        Ok(int(key, u64::MAX / 1_000_000)?.unwrap_or(dflt / 1_000_000) * 1_000_000)
    };
    let key = match text("key")? {
        None => d.key,
        Some(k) => devices::psoc_boot::parse_hex_bytes(k)
            .and_then(|b| <[u8; 6]>::try_from(b).ok())
            .ok_or_else(|| e("key", "6 bytes in hex".into()))?,
    };
    let application = match text("application")? {
        None => None,
        Some(p) => {
            let p = base.join(p);
            let s = std::fs::read_to_string(&p)
                .map_err(|x| e("application", format!("{}: {x}", p.display())))?;
            Some(Cyacd::parse(&s).map_err(|x| e("application", x))?)
        }
    };
    let version = text("version")?.map(str::to_string);
    if let Some(v) = &version {
        if v.contains(';') || !v.is_ascii() || v.len() > 200 {
            return Err(e(
                "version",
                "ASCII text without `;`, at most 200 bytes".into(),
            ));
        }
    }
    Ok(BootConfig {
        behaviour: text("behaviour")?
            .map(Behaviour::parse)
            .transpose()
            .map_err(|x| e("behaviour", x))?
            .unwrap_or_default(),
        key,
        silicon_id: int("silicon_id", u64::from(u32::MAX))?.map_or(d.silicon_id, |v| v as u32),
        silicon_rev: int("silicon_rev", 0xff)?.map_or(d.silicon_rev, |v| v as u8),
        bl_version: int("bl_version", 0xff_ffff)?.map_or(d.bl_version, |v| v as u32),
        arrays: match text("arrays")? {
            None => d.arrays,
            Some(a) => BootConfig::parse_arrays(a).map_err(|x| e("arrays", x))?,
        },
        check: text("check")?
            .map(Check::parse)
            .transpose()
            .map_err(|x| e("check", x))?
            .unwrap_or_default(),
        enter_ns: ms("enter_ms", d.enter_ns)?,
        return_ns: ms("return_ms", d.return_ns)?,
        application,
        app_valid: match (t.bool("psoc", "app_valid"), text("app_valid")) {
            (Some(b), _) => Some(b),
            (None, Ok(None)) => None,
            _ => return Err(e("app_valid", "true or false".into())),
        },
        version,
        before_enter: text("before_enter")?
            .map(BeforeEnter::parse)
            .transpose()
            .map_err(|x| e("before_enter", x))?
            .unwrap_or_default(),
    })
}

/// `[os] emmc_flush_fail`: one flush number (`2`) or several in a string (`"2 5"`), each
/// 1-based; the TOML reader takes no arrays.
fn flush_fail(t: &toml::Toml) -> Result<Vec<u32>, String> {
    let bad = |v: &str| {
        format!(
            "[os] emmc_flush_fail `{v}`: flush numbers from 1, one integer or several in a string \
             (\"2 5\")"
        )
    };
    let one = |v: i64| -> Result<u32, String> {
        if (1..=i64::from(u32::MAX)).contains(&v) {
            Ok(v as u32)
        } else {
            Err(bad(&v.to_string()))
        }
    };
    let mut v = match (
        t.int("os", "emmc_flush_fail"),
        t.str("os", "emmc_flush_fail"),
    ) {
        (Some(n), _) => vec![one(n)?],
        (None, Some(s)) => s
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|w| !w.is_empty())
            .map(|w| w.parse::<i64>().map_err(|_| bad(w)).and_then(one))
            .collect::<Result<Vec<u32>, String>>()?,
        (None, None) if t.keys("os").contains(&"emmc_flush_fail") => {
            return Err(bad("?"));
        }
        (None, None) => Vec::new(),
    };
    v.sort_unstable();
    v.dedup();
    Ok(v)
}

fn core_impl(s: &str) -> Result<CoreImpl, String> {
    match s {
        "cpu-bf" => Ok(CoreImpl::CpuBf),
        _ => Err(format!("unknown core `{s}` (the only core is cpu-bf)")),
    }
}

impl BoardFile {
    /// Parse the TOML text; relative paths are joined to `base`.
    pub fn parse(text: &str, base: &Path) -> Result<BoardFile, String> {
        let t = toml::Toml::parse(text)?;
        for (table, known) in KEYS {
            if let Some(k) = t.keys(table).into_iter().find(|k| !known.contains(k)) {
                return Err(format!(
                    "[{table}] has no key `{k}` (known: {})",
                    known.join(", ")
                ));
            }
        }
        let path = |table: &str, key: &str| t.str(table, key).map(|p| base.join(p));
        let uint = |table: &str, key: &str| -> Result<Option<u64>, String> {
            match t.int(table, key) {
                Some(v) if v < 0 => Err(format!("[{table}] {key} must not be negative")),
                v => Ok(v.map(|v| v as u64)),
            }
        };
        let addr = |table: &str, key: &str| -> Result<Option<u32>, String> {
            match uint(table, key)? {
                Some(v) if v > u64::from(u32::MAX) => {
                    Err(format!("[{table}] {key} is not a 32-bit address"))
                }
                v => Ok(v.map(|v| v as u32)),
            }
        };
        let cpu = CpuSection {
            master: t
                .str("cpu", "master")
                .map(core_impl)
                .transpose()?
                .unwrap_or_default(),
            slave: t.str("cpu", "slave").map(core_impl).transpose()?,
            tier: t
                .str("cpu", "tier")
                .map(Tier::parse)
                .transpose()?
                .unwrap_or_default(),
            hz: uint("cpu", "hz")?,
            code_cache: path("cpu", "code_cache"),
            timing_overrides: path("cpu", "timing_overrides"),
        };
        let run = RunSection {
            quantum_ns: uint("run", "quantum_ns")?,
            limit_ns: uint("run", "limit_ns")?,
        };
        if run.quantum_ns == Some(0) {
            return Err("[run] quantum_ns must be positive".into());
        }
        let program = match path("program", "file") {
            Some(file) => {
                let base = addr("program", "base")?.unwrap_or(program::DEFAULT_BASE);
                Some(ProgramSection {
                    file,
                    base,
                    entry: addr("program", "entry")?,
                    sp: addr("program", "sp")?.unwrap_or(program::DEFAULT_SP),
                })
            }
            None if !t.keys("program").is_empty() => {
                return Err("[program] needs `file`".into());
            }
            None => None,
        };
        let d = TraceSection::default();
        let name = |key: &str, dflt: String| t.str("trace", key).map_or(dflt, str::to_string);
        let trace = TraceSection {
            mmr: name("mmr", d.mmr),
            functions: name("functions", d.functions),
            events: name("events", d.events),
        };
        let scenario = ScenarioSection {
            run: path("scenario", "run"),
            from_reset: t.bool("scenario", "from_reset").unwrap_or(false),
            script: path("scenario", "script"),
        };
        let crc_table = match uint("os", "crc_table")? {
            None => None,
            Some(a) => Some(
                u32::try_from(a).map_err(|_| format!("[os] crc_table {a:#x} is not an address"))?,
            ),
        };
        let crc_whiten = match uint("os", "crc_whiten")? {
            None => None,
            Some(w) => {
                Some(u8::try_from(w).map_err(|_| format!("[os] crc_whiten {w:#x} is not a byte"))?)
            }
        };
        // `[os] crc`: the peers compute the check byte; present and anything but "s06" is
        // refused, a value of another type included, and so is naming a table beside it
        let crc = if t.keys("os").contains(&"crc") {
            match t.str("os", "crc") {
                Some("s06") => {}
                _ => return Err("[os] crc is not `s06`, the only value it takes".to_string()),
            }
            if crc_table.is_some() || crc_whiten.is_some() {
                return Err(
                    "[os] crc computes the check byte: it takes neither crc_table nor crc_whiten"
                        .to_string(),
                );
            }
            Some("s06".to_string())
        } else {
            None
        };
        let os = if t.keys("os").is_empty() {
            None
        } else {
            Some(os::OsSection {
                emmc: path("os", "emmc"),
                os: path("os", "os"),
                content: path("os", "content"),
                user_area: path("os", "user_area"),
                functions: path("os", "functions"),
                stall_ms: uint("os", "stall_ms")?,
                log_from_ms: uint("os", "log_from_ms")?,
                fine_quantum_ns: uint("os", "fine_quantum_ns")?,
                fine_window_us: uint("os", "fine_window_us")?,
                fine_idle_us: uint("os", "fine_idle_us")?,
                fine_policy: match t.str("os", "fine_policy") {
                    None => None,
                    Some(v @ ("events" | "window")) => Some(v.to_string()),
                    Some(v) => {
                        return Err(format!(
                            "[os] fine_policy `{v}` is not `events` or `window`"
                        ))
                    }
                },
                overrun: uint("os", "overrun")?,
                restore: path("os", "restore"),
                fast_start_ms: uint("os", "fast_start_ms")?,
                crc_table,
                crc_whiten,
                crc,
                reset_memory: match t.str("os", "reset_memory") {
                    None => None,
                    Some(v) => {
                        os_reset::ResetMemory::parse(v)?;
                        Some(v.to_string())
                    }
                },
                // read here, so a bad file fails the board load before any run
                otp: path("os", "otp").map(|p| rom::Otp::load(&p)).transpose()?,
                otp_slave: path("os", "otp_slave")
                    .map(|p| rom::Otp::load(&p))
                    .transpose()?,
                emmc_flush_ns: uint("os", "emmc_flush_ns")?,
                emmc_flush_fail: flush_fail(&t)?,
                emmc_cache: match (
                    t.bool("os", "emmc_cache"),
                    t.keys("os").contains(&"emmc_cache"),
                ) {
                    (Some(b), _) => b,
                    (None, false) => false,
                    (None, true) => return Err("[os] emmc_cache is `true` or `false`".into()),
                },
                no_read_faults: match (
                    t.bool("os", "read_faults"),
                    t.keys("os").contains(&"read_faults"),
                ) {
                    (Some(b), _) => !b,
                    (None, false) => false,
                    (None, true) => return Err("[os] read_faults is `true` or `false`".into()),
                },
                no_id_registers: match (
                    t.bool("os", "id_registers"),
                    t.keys("os").contains(&"id_registers"),
                ) {
                    (Some(b), _) => !b,
                    (None, false) => false,
                    (None, true) => return Err("[os] id_registers is `true` or `false`".into()),
                },
                no_reset_values: match (
                    t.bool("os", "reset_values"),
                    t.keys("os").contains(&"reset_values"),
                ) {
                    (Some(b), _) => !b,
                    (None, false) => false,
                    (None, true) => return Err("[os] reset_values is `true` or `false`".into()),
                },
                no_write_masks: match (
                    t.bool("os", "write_masks"),
                    t.keys("os").contains(&"write_masks"),
                ) {
                    (Some(b), _) => !b,
                    (None, false) => false,
                    (None, true) => return Err("[os] write_masks is `true` or `false`".into()),
                },
            })
        };
        let nordic = if t.keys("nordic").is_empty() {
            None
        } else if os.is_none() {
            return Err("[nordic] is the [os] board's Nordic peer: it needs [os]".into());
        } else {
            use devices::nordic::{Behaviour, DfuConfig};
            let d = DfuConfig::default();
            // a text value, or a number written as one (`boot_slot = 1`)
            let text = |key: &str, dflt: String| -> String {
                match (t.str("nordic", key), t.int("nordic", key)) {
                    (Some(s), _) => s.to_string(),
                    (None, Some(n)) => n.to_string(),
                    (None, None) => dflt,
                }
            };
            let ms = |key: &str, dflt: u64| -> Result<u64, String> {
                Ok(uint("nordic", key)?.unwrap_or(dflt / 1_000_000) * 1_000_000)
            };
            let c = DfuConfig {
                behaviour: t
                    .str("nordic", "behaviour")
                    .map(Behaviour::parse)
                    .transpose()
                    .map_err(|e| format!("[nordic] behaviour: {e}"))?
                    .unwrap_or_default(),
                sw_version: text("sw_version", d.sw_version),
                bl_version: text("bl_version", d.bl_version),
                boot_slot: text("boot_slot", d.boot_slot),
                enter_ns: ms("enter_ms", d.enter_ns)?,
                exit_ns: ms("exit_ms", d.exit_ns)?,
                reply_ns: ms("reply_ms", d.reply_ns)?,
            };
            c.check()?;
            Some(c)
        };
        let psoc = if t.keys("psoc").is_empty() {
            None
        } else if os.is_none() {
            return Err("[psoc] is the [os] board's PSoC peer: it needs [os]".into());
        } else {
            Some(psoc_section(&t, base)?)
        };
        // `[report] only` and `entry`: a value of another type would read as absent and print
        // everything, so the keys are looked at, not the values
        let report_keys = t.keys("report");
        let report_only = match (
            report_keys.contains(&"only"),
            report_keys.contains(&"entry"),
        ) {
            (false, false) => None,
            (false, true) => return Err("[report] entry needs [report] only".to_string()),
            (true, false) => {
                return Err(
                    "[report] only needs [report] entry, `0xADDR:HEXBYTES`, the image's entry \
                     and its first bytes there: ranges alone show what another image left at \
                     those addresses (docs/cli.md)"
                        .to_string(),
                )
            }
            (true, true) => {
                let v = t
                    .str("report", "only")
                    .ok_or("[report] only is a string of ranges, \"0xSTART-0xEND ...\"")?;
                let e = t
                    .str("report", "entry")
                    .ok_or("[report] entry is a string, \"0xADDR:HEXBYTES\"")?;
                let Some(os) = &os else {
                    return Err(
                        "[report] only limits the OS run's report: it needs [os]; no other \
                         board's outputs are filtered"
                            .to_string(),
                    );
                };
                if os.log_from_ms.is_some() {
                    return Err(
                        "[report] only beside [os] log_from_ms: master.log and slave.log hold \
                         every entry and MMR access, unfiltered"
                            .to_string(),
                    );
                }
                Some(os_only::ReportOnly::parse(v)?.with_entry(e)?)
            }
        };
        let elf: Vec<PathBuf> = match (t.str("names", "elf"), t.keys("names").contains(&"elf")) {
            (Some(s), _) => s.split_whitespace().map(|p| base.join(p)).collect(),
            (None, true) => {
                return Err("[names] elf is a string of paths, \"a.elf b.elf\"".to_string())
            }
            (None, false) => Vec::new(),
        };
        let flash = path("images", "flash");
        let bootloader = match t.str("images", "bootloader") {
            Some(boot::WAFFLE_BOOT_NAME) => None,
            Some(p) => Some(base.join(p)),
            None if t.keys("images").contains(&"bootloader") => {
                return Err(
                    "[images] bootloader is a string: a path, or \"waffle-boot\"".to_string(),
                )
            }
            None => None,
        };
        if flash.is_some() && t.keys("images").contains(&"bootloader") {
            return Err(
                "[images] flash and bootloader are two boot sources: give one \
                        (docs/board.md, \"Boot source\")"
                    .to_string(),
            );
        }
        let mut elf_symbols = Vec::new();
        for p in &elf {
            elf_symbols.extend(elf::read(p).map_err(|e| format!("[names] elf: {e}"))?);
        }
        let model = match (t.str("board", "device"), t.keys("board").is_empty()) {
            (Some(s), _) => images::Model::parse(s).map_err(|e| format!("[board] device: {e}"))?,
            (None, true) => images::Model::default(),
            (None, false) => return Err("[board] device is a string, \"op-xy\"".to_string()),
        };
        let tx6 = Some(Tx6Section {
            firmware: path("tx6", "firmware"),
            flash: path("tx6", "flash"),
        })
        .filter(|s| *s != Tx6Section::default());
        match (model.on_the_board(), &tx6) {
            (true, None) | (false, Some(_)) => {}
            (true, Some(_)) => {
                return Err("[tx6] is for [board] device = \"tx-6\"".to_string());
            }
            (false, None) => {
                return Err("[board] device = \"tx-6\" needs [tx6] firmware or flash".to_string());
            }
        }
        if !model.on_the_board() && !t.keys("os").is_empty() {
            return Err("[os] is not for [board] device = \"tx-6\"".to_string());
        }
        Ok(BoardFile {
            model,
            tx6,
            elf,
            elf_symbols,
            report_only,
            monitor_watch: t.str("monitor", "watch").map(str::to_string),
            strict: strict::StrictSection::parse(&t)?,
            dcache: dcache::DcacheSection::parse(&t)?,
            psoc,
            nordic,
            regions: path("images", "regions"),
            flash,
            bootloader,
            functions: path("names", "functions"),
            rom: path("names", "rom"),
            root: path("paths", "root"),
            rom_i64_div_remainder: t.bool("rom", "i64_div_remainder").unwrap_or(true),
            cpu,
            run,
            program,
            trace,
            scenario,
            os,
            io: {
                let mut io = os_io::IoSection::from_toml(&t)?;
                io.adc_wav = io.adc_wav.map(|p| base.join(p));
                io
            },
            usb: if t.keys("usb").is_empty() {
                None
            } else {
                Some(os_usb::UsbSection {
                    host: t.bool("usb", "host").unwrap_or(false),
                    audio: t.bool("usb", "audio").unwrap_or(false),
                    plug_ms: uint("usb", "plug_ms")?,
                    plug: t.bool("usb", "plug").unwrap_or(true),
                    config: uint("usb", "config")?
                        .map(|n| {
                            u8::try_from(n)
                                .ok()
                                .filter(|&n| n >= 1)
                                .ok_or_else(|| format!("[usb] config = {n}: 1 to 255"))
                        })
                        .transpose()?,
                })
            },
        })
    }

    /// The OS board's boot source: `[images] flash`, else `[images] bootloader`, else the
    /// downloaded waffle-boot (`boot::installed`).
    pub fn boot(&self) -> boot::BootSource {
        match (&self.flash, &self.bootloader) {
            (Some(p), _) => boot::BootSource::Flash(p.clone()),
            (None, Some(p)) => boot::BootSource::Bootloader(p.clone()),
            (None, None) => boot::BootSource::WaffleBoot,
        }
    }

    /// Whether the OS board's PSoC and Nordic peers compute their check byte (`[os] crc =
    /// "s06"`, `docs/board.md` "The peers' check byte"). Also the default, with none of the
    /// three `crc` keys given, when the master boots a built flash (a bootloader, not a flash
    /// image): the table the peers would look for is the factory bootloader's.
    pub fn peers_compute_crc(&self) -> bool {
        let Some(os) = &self.os else {
            return false;
        };
        os.crc.is_some()
            || (os.crc_table.is_none()
                && os.crc_whiten.is_none()
                && !matches!(self.boot(), boot::BootSource::Flash(_)))
    }

    /// Replace the boot source (the command line's `--flash` / `--bootloader`).
    pub fn set_boot(&mut self, source: boot::BootSource) {
        (self.flash, self.bootloader) = match source {
            boot::BootSource::WaffleBoot => (None, None),
            boot::BootSource::Flash(p) => (Some(p), None),
            boot::BootSource::Bootloader(p) => (None, Some(p)),
        };
    }

    /// Read and parse a file.
    pub fn load(path: &Path) -> Result<BoardFile, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new("."));
        BoardFile::parse(&text, base)
    }
}

/// How a run ended and what it measured.
#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    /// The reference's `end` string.
    pub end: String,
    /// The reference's `steps`.
    pub steps: u64,
    /// Guest instructions the core executed.
    pub instructions: u64,
    /// The event time at the end (cycles).
    pub time: u64,
    pub mmr_lines: u64,
    pub trace_entries: u64,
    pub spi0_bytes: u64,
    /// Wall-clock seconds of the run loop.
    pub seconds: f64,
    /// Stops the controller made (events, injections, stubs, ROM calls).
    pub stops: u64,
    /// `check_regions` results, the reference's strings.
    pub check_regions: Vec<String>,
    /// Every hand-over of the ROM model to guest code, with the registers and the time at it
    /// (the reset path's checks, `docs/board.md`).
    pub rom_handovers: Vec<RomHandover>,
    /// The MMRs named by [`Board::set_mmr_probe`], read untraced at the end.
    pub mmr_probe: Vec<(u32, u32)>,
    /// The core's registers at the end.
    pub regs: cpu_api::Regs,
    /// Two cores ([`Board::with_slave`]): what the slave did.
    pub slave: Option<slave::SlaveResult>,
}

/// One hand-over of the ROM model to guest code (an INIT call or a FINAL start).
#[derive(Clone, Debug, PartialEq)]
pub struct RomHandover {
    pub handover: rom::Handover,
    /// The core's registers as the model left them (PC = the target).
    pub regs: cpu_api::Regs,
    /// The event time (cycles) and the `mmr.log` line count at the hand-over.
    pub time: u64,
    pub mmr_lines: u64,
}

/// Two cores: the master runs at most this many cycles between slave catch-ups, so the slave's replies
/// reach it within a slice (`docs/board.md`, "Two cores").
pub const MASTER_SLICE: u64 = 20_000;

/// Events the slave's devices scheduled for the master, onto the master's timeline (clamped to
/// its clock: they arrive at most a slice late).
fn deliver(sys: &Rc<RefCell<SystemBus>>, evs: Vec<bus::Event>) {
    if evs.is_empty() {
        return;
    }
    let mut sys = sys.borrow_mut();
    let tl = sys.timeline_mut();
    for ev in evs {
        tl.schedule_at(ev.due, ev.core, ev.device, ev.token);
    }
}

/// The board.
pub struct Board {
    pub sys: Rc<RefCell<SystemBus>>,
    pub cpu: Box<dyn Cpu>,
    sim: Rc<RefCell<Sim>>,
    rom: Option<RomModel>,
    ids: bootloader::Ids,
    captures: Vec<(String, Rc<RefCell<Vec<u8>>>)>,
    spi0_cap: Rc<RefCell<Vec<u8>>>,
    scenario: Scenario,
    out: PathBuf,
    guard_lines: Rc<RefCell<Vec<String>>>,
    stop_at_boot_handover: bool,
    handovers: Vec<RomHandover>,
    probe: Vec<u32>,
    slave: Option<slave::Slave>,
}

/// The reference's `guard.log` rules, checked on every store the core makes.
struct Guard {
    /// `[guard]`: writes into the blob's reserved range are `blob-write` lines.
    guard: (u32, u32),
    /// `[stack]`: a blob address stored here is not an escaped pointer.
    stack: (u32, u32),
    /// The blob `[lo, hi)` (the `file` patch).
    blob: (u32, u32),
    /// The patched entry windows (the `hex` patches): rewritten with their own bytes by
    /// `l1_parity_init`, not pointers.
    windows: Vec<(u32, u32)>,
    /// The original image (the regions as loaded, before the patches), for `progWord`.
    images: Vec<(u32, Vec<u8>)>,
}

impl Guard {
    /// The original image's word at `a` (the reference's `progWord`), `None` outside it.
    fn prog_word(&self, a: u32) -> Option<u32> {
        for (base, data) in &self.images {
            if a >= *base && (a - base) as usize + 4 <= data.len() {
                let o = (a - base) as usize;
                return Some(u32::from_le_bytes([
                    data[o],
                    data[o + 1],
                    data[o + 2],
                    data[o + 3],
                ]));
            }
        }
        None
    }

    /// The `guard.log` line for a store, if any (`blob-write` first, then `blob-pointer`, as
    /// the reference's `processWrite` orders them; both when both apply).
    fn check(&self, addr: u32, size: u32, v: u64, at: &dyn Fn() -> String) -> Vec<String> {
        let mut out = Vec::new();
        if addr.wrapping_add(size) > self.guard.0 && addr < self.guard.1 {
            out.push(format!("blob-write {addr:08x}/{size}={v:x} at {}", at()));
        }
        let (blo, bhi) = self.blob;
        if size == 4 && bhi > blo && (blo as u64..bhi as u64).contains(&v) {
            let in_stack = addr >= self.stack.0 && addr < self.stack.1;
            let in_win = self
                .windows
                .iter()
                .any(|&(lo, hi)| addr < hi && addr + size > lo);
            if !in_stack && !in_win && self.prog_word(addr) != Some(v as u32) {
                out.push(format!("blob-pointer {addr:08x}/{size}={v:x} at {}", at()));
            }
        }
        out
    }
}

fn reg_by_name(regs: &mut cpu_api::Regs, name: &str, v: u32) -> Result<(), String> {
    match name {
        "SP" => regs.sp = v,
        "FP" => regs.fp = v,
        "USP" => regs.usp = v,
        "RETS" => regs.rets = v,
        "RETI" => regs.reti = v,
        "RETX" => regs.retx = v,
        "RETN" => regs.retn = v,
        n if n.len() == 2 && n.starts_with('R') => {
            let i = n[1..]
                .parse::<usize>()
                .map_err(|_| format!("register {n}"))?;
            *regs.r.get_mut(i).ok_or_else(|| format!("register {n}"))? = v;
        }
        n if n.len() == 2 && n.starts_with('P') => {
            let i = n[1..]
                .parse::<usize>()
                .map_err(|_| format!("register {n}"))?;
            *regs.p.get_mut(i).ok_or_else(|| format!("register {n}"))? = v;
        }
        n => return Err(format!("unsupported register {n} in the scenario's regs")),
    }
    Ok(())
}

impl Board {
    /// Build the master board for `scenario` on `cpu`, writing the run's outputs under
    /// `out`. The core must support the step controller (else an error), and its RAM must
    /// already be mapped if it keeps its own (the caller's, since that is core-specific).
    pub fn new(
        cpu: Box<dyn Cpu>,
        file: &BoardFile,
        scenario: Scenario,
        out: &Path,
    ) -> Result<Board, String> {
        Board::build(cpu, None, file, scenario, out)
    }

    /// Build both cores (`docs/board.md` "Two cores"): the master as [`Board::new`]
    /// does, but with the SPI link to the slave on its SPI0 in place of the `bridge` stand-in
    /// (`scenario.bridge` is ignored), and the slave on `slave_cpu` from reset, booting the
    /// master's stream in SPI slave mode. The slave's outputs go under `out/slave/`.
    pub fn with_slave(
        cpu: Box<dyn Cpu>,
        slave_cpu: Box<dyn Cpu>,
        file: &BoardFile,
        scenario: Scenario,
        out: &Path,
    ) -> Result<Board, String> {
        Board::build(cpu, Some(slave_cpu), file, scenario, out)
    }

    fn build(
        mut cpu: Box<dyn Cpu>,
        slave_cpu: Option<Box<dyn Cpu>>,
        file: &BoardFile,
        scenario: Scenario,
        out: &Path,
    ) -> Result<Board, String> {
        if file.dcache.cfg.on() {
            return Err(
                "[dcache] is the OS board's: a scenario run does not model the data cache"
                    .to_string(),
            );
        }
        std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
        let own_ram = cpu.own_ram().is_some();
        let mut sys = SystemBus::new(CoreId(0), MemoryMap::bf703());
        sys.set_ram_write_log(own_ram);
        let open = |name: &str| -> Result<BufWriter<std::fs::File>, String> {
            let p = out.join(name);
            Ok(BufWriter::with_capacity(
                1 << 20,
                std::fs::File::create(&p).map_err(|e| format!("{}: {e}", p.display()))?,
            ))
        };
        let trace = trace::TraceWriter::new(open("mmr.log")?, open("trace.log")?, BTreeMap::new());
        sys.set_mmr_hook(Some(trace.mmr_hook()));

        // The devices, configured as the reference's run was.
        let mut c = Config::new();
        c.cclk_hz = M1_CLOCK_HZ;
        let flash_path = file.flash.clone().or_else(|| scenario.flash.clone());
        if let Some(p) = &flash_path {
            let data = std::fs::read(p).map_err(|e| format!("flash {}: {e}", p.display()))?;
            // The layout check of `images`: a malformed dump is refused before the run.
            let img = images::flash::FlashImage::parse(data.clone())
                .map_err(|e| format!("flash {}: {e:?}", p.display()))?;
            c.flash = img.data;
        }
        if let Some(id) = &scenario.flash_id {
            c.flash_id = id.clone();
        }
        c.inputs = scenario.inputs;
        c.spi0_answer = scenario.spi0_answer;
        if !scenario.dma_sid.is_empty() {
            c.dma_sid = scenario.dma_sid.clone();
        }
        for (u, peer) in &scenario.uart_peers {
            let mut pc = UartPeerConfig::default();
            for (req, (id, data)) in &peer.replies {
                pc.rules.insert(
                    *req,
                    Rule {
                        id: *id,
                        data: data.clone(),
                    },
                );
            }
            pc.delay_cycles = peer.delay;
            c.uart_peers.insert(*u, pc);
        }
        for ij in &scenario.injects {
            c.injects.push((ij.uart, ij.route, ij.id, ij.data.clone()));
        }
        c.sec_redeliver = scenario.redeliver;
        c.status_defaults = false;
        let mut captures = Vec::new();
        for (ch, name) in &scenario.dma_sink {
            let sink = Rc::new(RefCell::new(Vec::new()));
            c.captures.dma.insert(*ch, sink.clone());
            captures.push((name.clone(), sink));
        }
        let spi0_cap = Rc::new(RefCell::new(Vec::new()));
        c.captures.spi0 = Some(spi0_cap.clone());
        c.input_labels = vec!["bridge pa6".into(), "bridge attention".into()];

        let mut extras = Extras::default();
        let bridge_id = DeviceId(sys.device_count() as u16 + 8);
        let master_gpio = DeviceId(sys.device_count() as u16 + 1);
        let link = slave_cpu.as_ref().map(|_| bridge_link::SpiLink::new());
        if let Some(link) = &link {
            // Two cores: the link is SPI0's peer; the master's mirror (PC11 to the slave's
            // PB15) takes the stand-in's id. The inputs the slave drives start at its reset
            // levels: PA6 high (busy), PC5 high (no attention).
            extras.spi0_peer = Some(Box::new(bridge_link::LinkPeer::new(link.clone())));
            extras.gpio_listeners = vec![bridge_id];
            c.inputs[0] |= 1 << 6;
            c.inputs[2] |= 1 << 5;
        }
        let bridge_state = match &scenario.bridge {
            _ if link.is_some() => None,
            None => None,
            Some(b) => {
                let mut emmc = BTreeMap::new();
                for (k, p) in &b.emmc {
                    emmc.insert(
                        k.clone(),
                        std::fs::read(p).map_err(|e| format!("emmc {}: {e}", p.display()))?,
                    );
                }
                let fs = match &b.fs {
                    Some(p) => bridge::Node::load_dir(p)
                        .map_err(|e| format!("bridge fs {}: {e}", p.display()))?,
                    None => bridge::Node::load_dir(Path::new("/nonexistent")).unwrap_or_default(),
                };
                let st = Rc::new(RefCell::new(BridgeState::new(bridge::Config {
                    rise: b.rise,
                    fall: b.fall,
                    exec: b.exec,
                    boot_part_size: b.boot_part_size,
                    erase_group: b.erase_group,
                    emmc,
                    fs,
                    cclk_hz: M1_CLOCK_HZ,
                })));
                extras.endpoints.insert(4, Box::new(BridgeTx(st.clone())));
                extras.endpoints.insert(5, Box::new(BridgeRx(st.clone())));
                extras.dma_done_first = vec![
                    (4, bridge_id, bridge::TOKEN_DMA4_DONE),
                    (5, bridge_id, bridge::TOKEN_DMA5_DONE),
                ];
                extras.gpio_set_listeners =
                    vec![(PORT_C, bridge::PC11, bridge_id, bridge::TOKEN_CS_RELEASED)];
                extras.pint_inv_set_listeners =
                    vec![(0, bridge::PINT0_PA6, bridge_id, bridge::TOKEN_INV_SET)];
                Some(st)
            }
        };
        let ids = bootloader::install_with(&mut sys, c, extras).map_err(|e| e.to_string())?;
        if ids.gpio != master_gpio {
            return Err("master gpio id".into());
        }
        if let Some(st) = bridge_state {
            let pa6 = ids.input_labels["bridge pa6"];
            let att = ids.input_labels["bridge attention"];
            let id = sys
                .add_device(Box::new(BridgeDevice::new(st, ids.gpio, pa6, att)))
                .map_err(|e| e.to_string())?;
            if id != bridge_id {
                return Err("bridge device id".into());
            }
        }
        for &(a, m) in &scenario.read_or {
            sys.read_or(a, m);
        }
        for &(a, m) in &scenario.read_and {
            sys.read_and(a, m);
        }
        for &(a, v) in &scenario.mmr_init {
            sys.mmr_init(a, v);
        }

        // The time policy, as the reference's run had it.
        let mut policy = TimePolicy::new();
        policy.ordered_events = scenario.redeliver;
        policy.spin_reads = scenario.spin_reads.unwrap_or(scenario.redeliver);
        for (v, slot) in [
            (scenario.idle_cycles, &mut policy.idle_cycles),
            (scenario.mmr_read_cycles, &mut policy.mmr_read_cycles),
            (scenario.cycles_read_cycles, &mut policy.cycles_read_cycles),
            (scenario.quiet_steps, &mut policy.quiet_steps),
            (scenario.spin_iters, &mut policy.spin_iters),
            (scenario.event_quiet, &mut policy.event_quiet),
        ] {
            if let Some(v) = v {
                *slot = v;
            }
        }

        // Names.
        let mut names = NameTable::load(
            file.functions.as_deref(),
            file.rom.as_deref(),
            scenario.entry,
        )?;
        names.add_symbols(&file.elf_symbols);
        let patches = match &scenario.patches {
            None => None,
            Some(p) => {
                let path = match &file.root {
                    Some(root) if p.is_relative() => root.join(p),
                    _ => p.clone(),
                };
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("patches {}: {e}", path.display()))?;
                let j = json::Json::parse(&text).map_err(|e| format!("patches: {e}"))?;
                names.apply_patches(&j)?;
                Some((path, j))
            }
        };

        // The slave, and the master's wire to it.
        let slave = match (slave_cpu, link) {
            (Some(scpu), Some(link)) => {
                let slave_names: BTreeMap<u32, String> =
                    names.names.iter().map(|(&a, n)| (a, n.clone())).collect();
                let s = slave::Slave::new(
                    scpu,
                    file,
                    &scenario,
                    slave_names,
                    slave::Wiring {
                        link,
                        master_gpio,
                        master_pa6_label: ids.input_labels["bridge pa6"],
                        master_attention_label: ids.input_labels["bridge attention"],
                    },
                    out,
                )?;
                let mirror = bridge_link::PinMirror::new(
                    "master mirror",
                    vec![bridge_link::Mirror {
                        port: PORT_C,
                        bit: 11,
                        kind: bridge_link::MirrorKind::Level,
                        target_core: slave::SLAVE,
                        target_gpio: s.ids.gpio,
                        target_port: devices::gpio::PORT_B,
                        target_bit: 15,
                        label: s.ids.input_labels["bridge pb15"],
                        delay_ns: 0,
                    }],
                );
                if sys
                    .add_device(Box::new(mirror))
                    .map_err(|e| e.to_string())?
                    != bridge_id
                {
                    return Err("master mirror id".into());
                }
                Some(s)
            }
            _ => None,
        };

        // Memory: the regions, then the spliced image's patches.
        let sys = Rc::new(RefCell::new(sys));
        let mut images: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut blob = (0u32, 0u32);
        let mut windows: Vec<(u32, u32)> = Vec::new();
        let mut load = |addr: u32, data: &[u8]| -> Result<(), String> {
            if let Some(ram) = cpu.own_ram() {
                ram.write(addr, data)
                    .map_err(|e| format!("load {addr:08x}+{:x}: {e}", data.len()))?;
            }
            sys.borrow_mut()
                .load(addr, data)
                .map_err(|e| format!("load: {e}"))
        };
        if let Some(p) = &file.regions {
            let text =
                std::fs::read_to_string(p).map_err(|e| format!("regions {}: {e}", p.display()))?;
            for line in text.lines() {
                if line.starts_with('#') || line.trim().is_empty() {
                    continue;
                }
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 3 {
                    return Err(format!("regions: bad line `{line}`"));
                }
                let addr = u32::from_str_radix(f[0], 16).map_err(|e| format!("regions: {e}"))?;
                let size: usize = f[1].parse().map_err(|e| format!("regions: {e}"))?;
                let file = Path::new(f[2]);
                let file = if file.is_relative() {
                    p.parent().unwrap_or(Path::new(".")).join(file)
                } else {
                    file.to_path_buf()
                };
                let mut data =
                    std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                data.truncate(size);
                load(addr, &data)?;
                images.push((addr, data));
            }
        }
        if let Some((path, j)) = &patches {
            let dir = path.parent().unwrap_or(Path::new("."));
            for pt in j.get("patches").and_then(json::Json::items).unwrap_or(&[]) {
                let addr = pt
                    .get("addr")
                    .and_then(json::Json::as_hex)
                    .ok_or("patches: addr")? as u32;
                let bytes = if let Some(f) = pt.get("file").and_then(json::Json::as_str) {
                    let b = std::fs::read(dir.join(f)).map_err(|e| format!("patch {f}: {e}"))?;
                    blob = (addr, addr + b.len() as u32);
                    b
                } else if let Some(h) = pt.get("hex").and_then(json::Json::as_str) {
                    let b = json::parse_hex_bytes(h);
                    windows.push((addr, addr + b.len() as u32));
                    b
                } else {
                    return Err("patches: neither file nor hex".into());
                };
                load(addr, &bytes)?;
            }
            names.blob = (blob.1 > blob.0).then_some(blob);
        }
        let guard = Guard {
            guard: scenario.guard,
            stack: scenario.stack,
            blob,
            windows,
            images,
        };
        let guard_lines: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        // What was loaded is in both copies already.
        sys.borrow_mut().drain_ram_writes(&mut |_, _| {});

        // Registers: the reset state at the entry, then the scenario's.
        cpu.reset(scenario.entry);
        for (name, v) in &scenario.regs {
            reg_by_name(cpu.regs_mut(), name, *v)?;
        }

        // The ROM: the functional model unless an image is supplied (then the core runs it).
        let rom_model = match rom::Rom::select(
            std::env::var_os("OPXY_IMAGES")
                .map(PathBuf::from)
                .as_deref(),
            RomModel::new().with_i64_div_remainder(file.rom_i64_div_remainder),
        )
        .map_err(|e| e.to_string())?
        {
            rom::Rom::Image(img) => {
                img.install(&mut sys.borrow_mut())
                    .map_err(|e| e.to_string())?;
                if let Some(ram) = cpu.own_ram() {
                    ram.write(rom::ROM_BASE, img.bytes())
                        .map_err(|e| format!("rom image: {e}"))?;
                }
                None
            }
            rom::Rom::Model(m) => {
                let window = cpu_api::Traps::range(rom::ROM_BASE, rom::ROM_END);
                if !cpu.set_traps(cpu_api::TrapSlot::Rom, window) {
                    return Err("the core does not support the ROM trap range".into());
                }
                // The ROM data the guest reads (the C library's tables).
                rom::data::install(&mut sys.borrow_mut()).map_err(|e| e.to_string())?;
                if let Some(ram) = cpu.own_ram() {
                    for (a, t) in rom::data::tables() {
                        ram.write(a, &t).map_err(|e| format!("rom data: {e}"))?;
                    }
                }
                Some(m)
            }
        };

        let sim = Rc::new(RefCell::new(Sim::new(
            policy,
            names,
            &scenario,
            trace,
            sys.clone(),
            rom_model.as_ref().map(|_| (rom::ROM_BASE, rom::ROM_END)),
        )));
        if !cpu.set_step_controller(Some(Box::new(Controller { sim: sim.clone() }))) {
            return Err(
                "the core does not support a step controller (needed for the reference-faithful run)"
                    .into(),
            );
        }
        let (s1, s2, y1, g1) = (sim.clone(), sim.clone(), sys.clone(), guard_lines.clone());
        let mut tw = sim.borrow().trace.mmr_hook();
        cpu.set_hooks(Hooks {
            // Every RAM access: the read signature (the reference's spin detector), the write
            // count, the guard, and the mirror of a core that keeps its own RAM.
            mem: Some(Box::new(move |a: &cpu_api::MemAccess| match a.kind {
                AccessKind::Load => s1.borrow_mut().on_load(a.addr),
                AccessKind::Store => {
                    s1.borrow_mut().on_store();
                    let lines = guard.check(a.addr, u32::from(a.width.bytes()), a.value, &|| {
                        s1.borrow().names.where_is(a.pc)
                    });
                    if !lines.is_empty() {
                        g1.borrow_mut().extend(lines);
                    }
                    if own_ram {
                        let _ = y1.borrow_mut().mirror_store(a.addr, a.width, a.value);
                    }
                }
                AccessKind::Fetch => {}
            })),
            mmr: Some(Box::new(move |e: &MmrEvent<'_>| {
                if let MmrEvent::Read { addr, .. } = *e {
                    let mut s = s2.borrow_mut();
                    let step = s.step;
                    s.policy.on_read(step, addr, true);
                }
                tw(e);
            })),
            ..Hooks::none()
        });
        Ok(Board {
            sys,
            cpu,
            sim,
            rom: rom_model,
            ids,
            captures,
            spi0_cap,
            guard_lines,
            scenario,
            out: out.to_path_buf(),
            stop_at_boot_handover: false,
            handovers: Vec::new(),
            probe: Vec::new(),
            slave,
        })
    }

    /// End the run when the ROM model starts the application `adi_rom_Boot` booted (spiboot's
    /// boot of a flash slot: the bootloader's `_start`), before its first instruction. The end
    /// is `rom handover <start>`. For the reset path (`Scenario::from_reset`).
    pub fn set_stop_at_boot_handover(&mut self, on: bool) {
        self.stop_at_boot_handover = on;
    }

    /// MMRs to read (untraced) at the end into [`RunResult::mmr_probe`].
    pub fn set_mmr_probe(&mut self, addrs: Vec<u32>) {
        self.probe = addrs;
    }

    /// Service a ROM trap at `pc`; `Some(end)` ends the run.
    fn service_rom(&mut self, pc: u32, bus: &mut BoardBus) -> Option<String> {
        let m = match self.rom.as_mut() {
            Some(m) => m,
            None => return Some(format!("rom call {pc:x}")),
        };
        let before = m.handovers();
        match m.service(&mut *self.cpu, bus) {
            Outcome::Continue => {}
            Outcome::Wait => {
                // Two cores: the ROM waits on the other side (`docs/board.md`, "Two cores"):
                // the slave gets a quantum and the master retries.
                return match self.slave.as_mut() {
                    None => Some("rom wait".to_string()),
                    Some(s) => {
                        let evs = s.run_until(s.now().saturating_add(slave::QUANTUM_NS));
                        deliver(&self.sys, evs);
                        None
                    }
                };
            }
            Outcome::Stop(s) => return Some(format!("rom call {pc:x}: {}", s.reason)),
        }
        if m.handovers() == before {
            return None;
        }
        let h = m.last_handover()?;
        let (time, mmr_lines) = {
            let s = self.sim.borrow();
            (s.policy.time(), s.trace.mmr_count())
        };
        self.handovers.push(RomHandover {
            handover: h,
            regs: self.cpu.regs().clone(),
            time,
            mmr_lines,
        });
        match h {
            rom::Handover::Final {
                path: rom::BootPath::Boot,
                start,
            } if self.stop_at_boot_handover => Some(format!("rom handover {start:08x}")),
            _ => None,
        }
    }

    /// Run the scenario to its end and write the outputs (`mmr.log`, `trace.log`, the capture
    /// streams, the dumps, `end.json`).
    pub fn run(mut self) -> Result<RunResult, String> {
        let started = Instant::now();
        let mut bus = BoardBus {
            sys: self.sys.clone(),
            sim: self.sim.clone(),
            slave: self.slave.as_ref().map(|s| s.sys.clone()),
        };
        let slice = if self.slave.is_some() {
            MASTER_SLICE
        } else {
            u64::MAX
        };
        let mut instructions = 0u64;
        let dbg_budget: u64 = std::env::var("M1_BUDGET")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(u64::MAX);
        // M1_REGTRACE=lo-hi (hex pcs), M1_REGTRACE_FROM=<mmr line>: single-step and print the
        // registers after every instruction executed in that range (debug aid).
        let regtrace: Option<(u32, u32, u64)> = std::env::var("M1_REGTRACE").ok().and_then(|v| {
            let (lo, hi) = v.split_once('-')?;
            let from = std::env::var("M1_REGTRACE_FROM")
                .ok()
                .and_then(|f| f.parse().ok())
                .unwrap_or(0);
            Some((
                u32::from_str_radix(lo, 16).ok()?,
                u32::from_str_radix(hi, 16).ok()?,
                from,
            ))
        });
        let end = loop {
            let budget = if regtrace.is_some() {
                Budget::instructions(1)
            } else {
                Budget::cycles(dbg_budget.saturating_sub(instructions).clamp(1, slice))
            };
            // RAM written behind the core's back (DMA, the ROM model, the board) since the last
            // run: a core with RAM of its own drains the record itself (`Bus::drain_ram_writes`);
            // one that executes from the bus's buffers (cpu-bf) gets it as `Cpu::invalidate`
            // ranges (`docs/interfaces.md`, "RAM written behind the core's back"), which also
            // keeps the record from growing with every store.
            if self.cpu.own_ram().is_none() {
                self.sys.borrow_mut().invalidate_ram_writes(&mut *self.cpu);
            }
            let pc_before = self.cpu.regs().pc;
            let (n, exit) = self.cpu.run(&mut bus, budget);
            // Two cores: the slave catches up with the master's clock, then the master's stop
            // is handled (`docs/board.md`, "Two cores").
            if let Some(s) = self.slave.as_mut() {
                bus.route();
                let now = self.sim.borrow().policy.time();
                deliver(&self.sys, s.run_until(now));
                if s.ended() {
                    break "slave ended".to_string();
                }
            }
            if let Some((lo, hi, from)) = regtrace {
                if pc_before >= lo && pc_before < hi && self.sim.borrow().trace.mmr_count() >= from
                {
                    let r = self.cpu.regs();
                    eprintln!("[reg] pc {pc_before:08x} R {:08x?} P {:08x?} SP {:08x} FP {:08x} A0 {:x} A1 {:x} F {}{}{}{}{} LC {:x?} mmr {}", r.r, r.p, r.sp, r.fp, r.a0, r.a1, (r.astat >> 5) & 1, r.astat & 1, (r.astat >> 1) & 1, (r.astat >> 12) & 1, (r.astat >> 24) & 1, r.lc, self.sim.borrow().trace.mmr_count());
                }
                if matches!(exit, Exit::Budget) {
                    instructions += n;
                    continue;
                }
            }
            instructions += n;
            if instructions >= dbg_budget {
                break "budget".to_string();
            }
            match exit {
                Exit::Breakpoint(pc) => {
                    let req = self.sim.borrow_mut().take_request();
                    match req {
                        Some(Request::FireEvent { after_blocked_wait }) => {
                            if after_blocked_wait {
                                self.sim.borrow().trace.line(EVENT_AFTER_BLOCKED_WAIT);
                            }
                            let now = self.sim.borrow().policy.time();
                            let mut sys = self.sys.borrow_mut();
                            sys.timeline_mut().set_now(now);
                            if let Some(ev) = sys.timeline_mut().pop_due(u64::MAX) {
                                if let Ok(w) = std::env::var("M1_DEBUG_EVENTS") {
                                    let s = self.sim.borrow();
                                    if s.trace.mmr_count() >= w.parse().unwrap_or(u64::MAX) {
                                        eprintln!(
                                            "[fire] step {} mmr {} time {now} due {} dev {} token {:x}",
                                            s.step,
                                            s.trace.mmr_count(),
                                            ev.due,
                                            ev.device.0,
                                            ev.token
                                        );
                                    }
                                }
                                sys.fire(ev.device, ev.token);
                            }
                        }
                        Some(Request::Inject(i)) => {
                            let now = self.sim.borrow().policy.time();
                            let mut sys = self.sys.borrow_mut();
                            sys.timeline_mut().set_now(now);
                            sys.fire(self.ids.dma, Token::Inject(i).encode());
                        }
                        Some(Request::Stub { name, value }) => {
                            self.sim.borrow().trace.line(&format!("stub {name}"));
                            let r = self.cpu.regs_mut();
                            r.r[0] = value;
                            r.pc = r.rets;
                        }
                        Some(Request::Rom) => {
                            if let Some(end) = self.service_rom(pc, &mut bus) {
                                break end;
                            }
                        }
                        Some(Request::End(why)) => break why,
                        None => {
                            if rom::in_rom(pc) {
                                if let Some(end) = self.service_rom(pc, &mut bus) {
                                    break end;
                                }
                            } else {
                                break format!("breakpoint at {pc:08x}");
                            }
                        }
                    }
                }
                Exit::Idle => self.sim.borrow_mut().on_idle(),
                Exit::Halt(r) => break format!("halt: {r:?}"),
                Exit::Fault(e) => {
                    break format!(
                        "fault at {}: {:?} ({:?})",
                        self.sim.borrow().names.where_is(e.pc),
                        e.cause,
                        e.addr
                    )
                }
                Exit::Budget => {}
            }
            bus.route();
        };
        // Two cores: the slave runs on alone to its own end once the master has stopped.
        bus.slave = None;
        let slave_result = match self.slave.take() {
            None => None,
            Some(mut s) => {
                s.run_until(u64::MAX);
                Some(s.finish(None)?)
            }
        };
        let seconds = started.elapsed().as_secs_f64();
        if let Some(h) = &self.sim.borrow().hot {
            let mut v: Vec<_> = h.iter().collect();
            v.sort_by(|a, b| b.1.cmp(a.1));
            for (f, n) in v.iter().take(15) {
                eprintln!("hot {f} {}", *n * 4096);
            }
        }
        drop(bus);
        let mut r = self.finish(end, instructions, seconds)?;
        r.slave = slave_result;
        Ok(r)
    }

    /// The slave (two cores, [`Board::with_slave`]), to set its stops and limits.
    pub fn slave_mut(&mut self) -> Option<&mut slave::Slave> {
        self.slave.as_mut()
    }

    fn read_memory(&mut self, addr: u32, len: usize) -> Vec<u8> {
        // Writes made through the bus since the core last ran (the ROM model's last blocks when
        // the run ends at a hand-over) are not in the core's own RAM yet: apply them first.
        if let Some(ram) = self.cpu.own_ram() {
            self.sys.borrow_mut().drain_ram_writes(&mut |a, d| {
                let _ = ram.write(a, d);
            });
        }
        let mut buf = vec![0u8; len];
        if let Some(ram) = self.cpu.own_ram() {
            let _ = ram.read(addr, &mut buf);
        } else if let Some(m) = self.sys.borrow().memory(addr, len) {
            buf.copy_from_slice(m);
        }
        buf
    }

    fn finish(mut self, end: String, instructions: u64, seconds: f64) -> Result<RunResult, String> {
        let pc = self.cpu.regs().pc;
        let regs = self.cpu.regs().clone();
        let (steps, time, mmr_lines, entries, stops, where_pc, where_rets) = {
            let s = self.sim.borrow();
            (
                s.step,
                s.policy.time(),
                s.trace.mmr_count(),
                s.trace.entry_count(),
                s.stat_stops,
                s.names.where_is(pc),
                s.names.where_is(regs.rets),
            )
        };
        // Captures.
        let out = self.out.clone();
        let write = move |name: &str, data: &[u8]| -> Result<(), String> {
            let p = out.join(name);
            std::fs::write(&p, data).map_err(|e| format!("{}: {e}", p.display()))
        };
        write("spi0_tx.bin", &self.spi0_cap.borrow())?;
        let spi0_bytes = self.spi0_cap.borrow().len() as u64;
        for (name, sink) in &self.captures {
            write(name, &sink.borrow())?;
        }
        // Dumps and region checks.
        let dumps = self.scenario.dumps.clone();
        for (lo, hi) in dumps {
            let data = self.read_memory(lo, (hi - lo) as usize);
            write(&format!("dump_{lo:08x}.bin"), &data)?;
        }
        let mut glog = String::new();
        for l in self.guard_lines.borrow().iter() {
            glog.push_str(l);
            glog.push('\n');
        }
        write("guard.log", glog.as_bytes())?;
        let mut check_regions = Vec::new();
        let checks = self.scenario.check_regions.clone();
        for (lo, file) in checks {
            let want = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let got = self.read_memory(lo, want.len());
            let bad = want.iter().zip(&got).filter(|(a, b)| a != b).count();
            let first = want.iter().zip(&got).position(|(a, b)| a != b);
            check_regions.push(format!(
                "{lo:08x}+{:x} {}",
                want.len(),
                match first {
                    None => "equal".to_string(),
                    Some(k) => format!("{bad} bytes differ, first at {:08x}", lo as usize + k),
                }
            ));
        }
        // Release the trace writer: the hooks hold it.
        self.sys.borrow_mut().set_mmr_hook(None);
        self.cpu.set_hooks(Hooks::none());
        self.cpu.set_step_controller(None);
        let sim = Rc::try_unwrap(self.sim)
            .map_err(|_| "the step controller still holds the run state".to_string())?
            .into_inner();
        let (mut m, mut f) = sim.trace.finish().map_err(|e| format!("trace: {e}"))?;
        m.flush().map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        // end.json, the reference's fields.
        let mut j = String::from("{\n");
        if !check_regions.is_empty() {
            j.push_str("  \"check_regions\": [\n");
            for (i, c) in check_regions.iter().enumerate() {
                j.push_str(&format!(
                    "    \"{c}\"{}\n",
                    if i + 1 < check_regions.len() { "," } else { "" }
                ));
            }
            j.push_str("  ],\n");
        }
        j.push_str(&format!("  \"end\": \"{end}\",\n"));
        j.push_str(&format!("  \"steps\": {steps},\n"));
        j.push_str(&format!("  \"pc\": \"{pc:x}\",\n"));
        j.push_str(&format!("  \"where\": \"{where_pc}\",\n"));
        j.push_str(&format!("  \"rets\": \"{where_rets}\",\n"));
        j.push_str(&format!("  \"time\": {time},\n"));
        j.push_str(&format!("  \"mmr_lines\": {mmr_lines},\n"));
        j.push_str(&format!("  \"spi0_bytes\": {spi0_bytes},\n"));
        j.push_str(&format!("  \"ipend\": \"{:x}\",\n", regs.ipend));
        j.push_str(&format!("  \"imask\": \"{:x}\",\n", regs.imask));
        j.push_str(&format!("  \"instructions\": {instructions},\n"));
        j.push_str(&format!("  \"seconds\": {seconds:.3},\n"));
        j.push_str("  \"regs\": {\n");
        let mut rl = Vec::new();
        for (i, v) in regs.r.iter().enumerate() {
            rl.push(format!("    \"R{i}\": \"{v:x}\""));
        }
        for (i, v) in regs.p.iter().enumerate() {
            rl.push(format!("    \"P{i}\": \"{v:x}\""));
        }
        rl.push(format!("    \"SP\": \"{:x}\"", regs.sp));
        rl.push(format!("    \"FP\": \"{:x}\"", regs.fp));
        rl.push(format!("    \"RETS\": \"{:x}\"", regs.rets));
        j.push_str(&rl.join(",\n"));
        j.push_str("\n  }\n}\n");
        write("end.json", j.as_bytes())?;
        let mmr_probe = {
            let mut sys = self.sys.borrow_mut();
            self.probe
                .iter()
                .map(|&a| {
                    (
                        a,
                        sys.read_untraced(a, cpu_api::Width::B4).unwrap_or(0) as u32,
                    )
                })
                .collect()
        };
        Ok(RunResult {
            slave: None,
            rom_handovers: std::mem::take(&mut self.handovers),
            regs: regs.clone(),
            mmr_probe,
            end,
            steps,
            instructions,
            time,
            mmr_lines,
            trace_entries: entries,
            spi0_bytes,
            seconds,
            stops,
            check_regions,
        })
    }
}

/// The memory regions a core that keeps its own RAM must map before `Board::new` loads into
/// them: every RAM region of the BF703 map plus the ROM window (the functional model needs the
/// window to be fetchable so the core can reach its trap; with an image the bytes go there).
pub fn ram_regions_to_map() -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = MemoryMap::bf703()
        .regions()
        .iter()
        .filter(|r| matches!(r.kind, bus::RegionKind::Ram | bus::RegionKind::Rom))
        .map(|r| (r.base, r.size))
        .collect();
    v.sort();
    v
}

/// The regions the bus serves (MMR spaces and the SPI2 window), for the same core.
pub fn mmr_regions_to_map() -> Vec<(u32, u32)> {
    MemoryMap::bf703()
        .regions()
        .iter()
        .filter(|r| matches!(r.kind, bus::RegionKind::SystemMmr | bus::RegionKind::Window))
        .map(|r| (r.base, r.size))
        .collect()
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn the_tx6_needs_its_own_section_and_no_others_does() {
        let parse = |t: &str| BoardFile::parse(t, Path::new("/b"));
        let f = parse("[board]\ndevice = \"tx-6\"\n[tx6]\nfirmware = \"fw\"\nflash = \"/f.bin\"\n");
        let f = f.expect("a TX-6");
        assert_eq!(f.model, images::Model::Tx6);
        let want = Tx6Section {
            firmware: Some("/b/fw".into()),
            flash: Some("/f.bin".into()),
        };
        assert_eq!(f.tx6, Some(want));
        for (text, says) in [
            ("[board]\ndevice = \"tx-6\"\n", "needs [tx6]"),
            ("[tx6]\nfirmware = \"fw\"\n", "[tx6] is for"),
            (
                "[board]\ndevice = \"tx-6\"\n[tx6]\nfirmware = \"fw\"\n[os]\nos = \"o\"\n",
                "[os] is not for",
            ),
        ] {
            let e = parse(text).expect_err(text);
            assert!(e.contains(says), "{e}");
        }
    }
}
