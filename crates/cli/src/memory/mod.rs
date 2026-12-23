//! `emu-xy memory-report` (`docs/cli.md`): which functions and variables of the firmware lose
//! the most time waiting for memory over a window of a run, and what to move between L1, L2 and
//! DDR2 to win it back.
//!
//! The way to the window runs on the translator; from the warm-up on, both cores run on the
//! interpreter with the timing model (the `model` tier), whose recorder
//! ([`cpu_bf::timing::waits`]) charges each wait to who waited and for what. [`map`] names the
//! addresses, [`analyse`] ranks and suggests, [`print`] writes it down.

pub mod analyse;
pub mod map;
pub mod print;
#[cfg(all(test, feature = "timing-fetch", feature = "timing-data"))]
mod tests;

use std::path::{Path, PathBuf};

use board::os::{board_from_file, End, Observers, OsBoard, MASTER, SLAVE};
use board::{BoardFile, Tier};
use cpu_api::Cpu;
use cpu_bf::interp::Interp;
use cpu_bf::timing::waits::{self, Assume, CacheSetup};
use cpu_bf::timing::{feature_enabled, CalibrationStatus, RuleId, TimingModel, RULES};
use devices::script::Event;

use analyse::{CoreRun, RuleUse};
use map::{Kind, Map, Mem};

/// The command line of `memory-report`.
#[derive(Clone, Debug)]
pub struct ReportArgs {
    pub board: PathBuf,
    /// `--flash` / `--bootloader`: the boot source in place of the board file's.
    pub boot: Option<board::boot::BootSource>,
    pub restore: Option<PathBuf>,
    pub scenario: Option<PathBuf>,
    /// `--from-ms`: guest time the window starts at (default: right after the warm-up).
    pub from_ms: Option<u64>,
    pub ms: u64,
    pub warm_up_ms: u64,
    /// `--elf`: the firmware's file, else the last of `[names] elf`.
    pub elf: Option<PathBuf>,
    /// `--assume WHAT=l1|l2|ddr`.
    pub assume: Vec<String>,
    pub top: usize,
    pub tsv: Option<PathBuf>,
}

impl Default for ReportArgs {
    fn default() -> Self {
        ReportArgs {
            board: PathBuf::new(),
            boot: None,
            restore: None,
            scenario: None,
            from_ms: None,
            ms: 100,
            warm_up_ms: 10,
            elf: None,
            assume: Vec::new(),
            top: 15,
            tsv: None,
        }
    }
}

/// What a build without the cache model answers.
pub const NEEDS_FEATURES: &str = "memory-report: this build of emu-xy does not model the caches, \
so it cannot tell who waits for which memory. Build one that does (docs/cli.md, Memory report):
  cargo build --release -p cli --features timing-fetch,timing-data,timing-dma";

/// One thing priced as if it were elsewhere (`--assume`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assumed {
    pub what: String,
    pub start: u32,
    pub end: u32,
    pub to: Mem,
}

/// A window's outcome.
#[derive(Clone, Debug)]
pub struct Window {
    pub from_ns: u64,
    pub to_ns: u64,
    pub warm_up_ns: u64,
    pub cores: Vec<CoreRun>,
}

/// The interpreter inside `cpu` (wrapped in the ROM model on the OS board).
fn interp(cpu: &mut dyn Cpu) -> Option<&mut Interp> {
    if cpu.as_any().is::<Interp>() {
        return cpu.as_any_mut().downcast_mut::<Interp>();
    }
    let rc = cpu.as_any_mut().downcast_mut::<rom::RomCore>()?;
    rc.inner_mut().as_any_mut().downcast_mut::<Interp>()
}

/// Run the report; its text.
pub fn execute(a: &ReportArgs) -> Result<String, String> {
    if !(feature_enabled("timing-fetch") && feature_enabled("timing-data")) {
        return Err(NEEDS_FEATURES.into());
    }
    if a.ms == 0 {
        return Err("--ms needs at least 1".into());
    }
    let mut file = BoardFile::load(&a.board)?;
    if let Some(b) = &a.boot {
        file.set_boot(b.clone());
    }
    if file.report_only.is_some() {
        return Err(
            "memory-report names addresses and code of everything that runs: it does not run a \
             board file with [report] only"
                .into(),
        );
    }
    let Some(os) = file.os.as_mut() else {
        return Err(format!(
            "{}: memory-report needs an [os] board (docs/cli.md)",
            a.board.display()
        ));
    };
    if let Some(p) = &a.restore {
        os.restore = Some(p.clone());
    }
    let events = match &a.scenario {
        Some(p) => crate::run::read_script(p)?,
        None => Vec::new(),
    };
    let elf = a.elf.clone().or_else(|| file.elf.last().cloned());
    let map = match &elf {
        Some(p) => read_elf(p)?,
        None => Map::from_names(&names(&file)?),
    };
    let assumed = a
        .assume
        .iter()
        .map(|s| parse_assume(&map, s))
        .collect::<Result<Vec<_>, _>>()?;

    let start = before(&file, a, &events)?;
    let plain = window(&file, a, &map, &events, &start, &[])?;
    // A core that ran none of this program (it idled, or runs another image) has no say.
    let users: Vec<CoreRun> = plain
        .cores
        .iter()
        .filter(|c| !c.other_program && c.ran(&map))
        .cloned()
        .collect();
    if map.sized && users.is_empty() {
        return Err(
            "memory-report: neither core ran the program in the ELF file, so its names would be \
             wrong. Is the file from the build that runs, and the snapshot of that build?"
                .into(),
        );
    }
    let pools = analyse::pools(&map, &users);
    let advice = analyse::advise(&map, &users, &pools);
    let report = print::Report {
        map: &map,
        elf: elf
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned()),
        window: &plain,
        users: &users,
        pools: &pools,
        advice: &advice,
        top: a.top,
    };
    let mut text = print::text(&report);
    let mut tsv = print::tsv(&report);
    if !assumed.is_empty() {
        let tried = window(&file, a, &map, &events, &start, &assumed)?;
        let c = print::Comparison {
            map: &map,
            assumed: &assumed,
            pools: &pools,
            plain: &plain,
            tried: &tried,
        };
        // The answer to what was asked comes first.
        text = format!("{}\n{text}", print::comparison(&c));
        tsv.push_str(&print::comparison_tsv(&c));
    }
    if let Some(p) = &a.tsv {
        std::fs::write(p, tsv).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(text)
}

fn read_elf(p: &Path) -> Result<Map, String> {
    let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let bad = |e| format!("{}: {e}", p.display());
    let sections = board::elf::sections(&bytes).map_err(bad)?;
    let syms = board::elf::parse(&bytes).map_err(bad)?;
    let code = sections
        .iter()
        .filter(|s| s.code && s.loaded)
        .filter_map(|s| {
            let at = s.offset as usize;
            Some((s.addr, bytes.get(at..at + s.size as usize)?.to_vec()))
        })
        .collect();
    let mut map = Map::from_elf(sections, &syms);
    map.code = code;
    Ok(map)
}

/// The functions the board file's tables name, for a report without an ELF file.
fn names(file: &BoardFile) -> Result<Vec<(u32, String)>, String> {
    let mut all = std::collections::BTreeMap::new();
    let os = file.os.as_ref().and_then(|o| o.functions.as_deref());
    for p in [file.functions.as_deref(), os].into_iter().flatten() {
        let t = board::names::NameTable::load(Some(p), None, 0)?;
        all.extend(t.names.into_iter().filter(|(a, _)| *a != 0));
    }
    Ok(all.into_iter().collect())
}

/// `WHAT=l1|l2|ddr`.
pub fn parse_assume(map: &Map, s: &str) -> Result<Assumed, String> {
    let (what, to) = s
        .rsplit_once('=')
        .ok_or_else(|| format!("--assume {s}: write NAME=l1, NAME=l2 or NAME=ddr"))?;
    let (start, end) = map.find(what).map_err(|e| format!("--assume {s}: {e}"))?;
    let code = map
        .things
        .iter()
        .any(|t| t.kind == Kind::Code && t.addr < end && t.addr + t.size > start);
    let to = match (to, code) {
        ("l1", true) => Mem::L1Code,
        ("l1", false) => Mem::L1Data,
        ("l2", _) => Mem::L2,
        ("ddr", _) => Mem::Ddr,
        _ => return Err(format!("--assume {s}: to l1, l2 or ddr, not {to}")),
    };
    Ok(Assumed {
        what: what.into(),
        start,
        end,
        to,
    })
}

/// Addresses that stand for how the program set up L2, its DDR data and its DDR code.
fn likes(map: &Map) -> (u32, u32, u32) {
    let largest = |mem: Mem, code: Option<bool>| {
        map.sections
            .iter()
            .filter(|s| Mem::of(s.addr) == mem && code.is_none_or(|c| s.code == c))
            .max_by_key(|s| s.size)
            .map(|s| s.addr)
    };
    let ddr = bus::memmap::DDR2.base;
    (
        largest(Mem::L2, None).unwrap_or(bus::memmap::L2_SRAM.base),
        largest(Mem::Ddr, Some(false)).unwrap_or(ddr),
        largest(Mem::Ddr, Some(true)).unwrap_or(ddr),
    )
}

/// Run to `to_ns` of guest time.
fn run_to(b: &mut OsBoard, to_ns: u64) -> Result<(), String> {
    let io = b.io();
    loop {
        let now = b.machine().now_ns();
        if now >= to_ns {
            return Ok(());
        }
        let end = b.run((now + 100_000_000).min(to_ns), u64::MAX, |_| false);
        io.take_audio();
        if end != End::Limit {
            return Err(format!(
                "the run ended at {} ns, before the window did: {end:?}",
                b.machine().now_ns()
            ));
        }
    }
}

fn send(b: &mut OsBoard, events: &[Event]) -> Result<(), String> {
    for e in board::os_snap::events_to_send(b, events)?.to_vec() {
        b.send(e.at_ns, e.input);
    }
    Ok(())
}

/// Where the warm-up starts, as a board snapshot, and the window's first guest time: reached on
/// the translator, which is fast and knows no timing.
fn before(file: &BoardFile, a: &ReportArgs, events: &[Event]) -> Result<(Vec<u8>, u64), String> {
    let core = |role| crate::run::build_core_for(&file.cpu, Tier::Translator, role);
    let mut b = board_from_file(file, core("master"), core("slave"), Observers::NONE)?;
    board::os_usb::check_events(file.usb.as_ref(), events)?;
    send(&mut b, events)?;
    let now = b.machine().now_ns();
    let warm = a.warm_up_ms * 1_000_000;
    let from = match a.from_ms {
        Some(ms) => ms * 1_000_000,
        None => now + warm,
    };
    if from < now + warm {
        return Err(format!(
            "--from-ms {} is less than the warm-up ({} ms) after the start of the run ({} ms)",
            from / 1_000_000,
            a.warm_up_ms,
            now / 1_000_000
        ));
    }
    run_to(&mut b, from - warm)?;
    Ok((b.snapshot_bytes(), from))
}

/// The window from the state `start`, with `assumed` priced elsewhere.
fn window(
    file: &BoardFile,
    a: &ReportArgs,
    map: &Map,
    events: &[Event],
    start: &(Vec<u8>, u64),
    assumed: &[Assumed],
) -> Result<Window, String> {
    let mut plain = file.clone();
    if let Some(os) = plain.os.as_mut() {
        os.restore = None;
    }
    let core = |role| crate::run::build_core_for(&file.cpu, Tier::Model, role);
    let mut b = board_from_file(&plain, core("master"), core("slave"), Observers::NONE)?;
    b.restore_any(&start.0).map_err(|e| e.to_string())?;
    send(&mut b, events)?;
    let began = b.machine().now_ns();
    let ids = [MASTER, SLAVE];
    let ranges: Vec<_> = assumed
        .iter()
        .map(|x| (x.start, x.end, x.to.place()))
        .collect();
    let (l2, data, code) = likes(map);
    for id in ids {
        let assume = if ranges.is_empty() {
            None
        } else {
            Some(Assume::new(&ranges, l2, data, code)?)
        };
        b.machine().with_core(id, |cpu, bus| {
            let t = interp(cpu)
                .and_then(Interp::timing_mut)
                .ok_or("memory-report: the core has no timing model")?;
            t.record_waits(map.spans.clone());
            t.assume(assume);
            bus.record_dma(true);
            Ok::<_, String>(())
        })?;
    }
    run_to(&mut b, start.1)?;
    let from_ns = b.machine().now_ns();
    let mut at = [0; 2];
    for (k, id) in ids.into_iter().enumerate() {
        at[k] = b.machine().core_cycles(id);
        b.machine().with_core(id, |cpu, _| {
            if let Some(t) = interp(cpu).and_then(Interp::timing_mut) {
                t.restart_waits();
            }
        });
    }
    run_to(&mut b, start.1 + a.ms * 1_000_000)?;
    let to_ns = b.machine().now_ns();
    let mut cores = Vec::new();
    for (k, (id, name)) in ids.into_iter().zip(["master", "slave"]).enumerate() {
        let window = b.machine().core_cycles(id) - at[k];
        let run = b.machine().with_core(id, |cpu, bus| {
            let i = interp(cpu)?;
            let (l2_cached, _) = waits::cacheable(i.mmu(), l2);
            let cache = CacheSetup::of(i.mmu());
            let other = !map.is_in(|a, n| bus.memory(a, n).map(<[u8]>::to_vec));
            let run = collect(
                name,
                i.timing()?,
                window,
                cache,
                l2_cached,
                bus.dma_ranges(),
            )?;
            Some(CoreRun {
                other_program: other,
                ..run
            })
        });
        cores.push(run.ok_or("memory-report: the recorder was lost")?);
    }
    for c in &cores {
        if c.waited != c.model_waited {
            return Err(format!(
                "memory-report: the {}'s waits add up to {} cycles, but its timing model has \
                 {}: a bug in emu-xy, so nothing is reported",
                c.name, c.waited, c.model_waited
            ));
        }
    }
    Ok(Window {
        from_ns,
        to_ns,
        warm_up_ns: from_ns - began,
        cores,
    })
}

/// One core's window out of its timing model; `None` without a recorder.
pub fn collect(
    name: &'static str,
    t: &TimingModel,
    window: u64,
    cache: CacheSetup,
    l2_cached: bool,
    dma: Vec<(u32, u32)>,
) -> Option<CoreRun> {
    let w = t.waits()?;
    let s = t.stats();
    // Fetch, data and DMA rules (`RuleItem` 4 to 6), less those of the timed translator.
    let rules = RULES
        .iter()
        .filter(|r| (4..=6).contains(&r.item))
        .filter_map(|r| {
            let (_, times) = w.rule(s, r.id);
            let status = t.config().status(r.id);
            (times > 0).then_some(RuleUse {
                key: r.key,
                title: r.title,
                status: status.name(),
                // A documented rule without a number only says what waits, not how long.
                measured: match status {
                    CalibrationStatus::MeasuredMatches | CalibrationStatus::MeasuredCorrected => {
                        true
                    }
                    CalibrationStatus::Documented => r.value.is_none_or(|v| v == 0),
                    _ => false,
                },
                times,
            })
        })
        .collect();
    Some(CoreRun {
        name,
        other_program: false,
        window,
        busy: w.cycles(s),
        insns: w.insns(s),
        waited: w.total(),
        model_waited: w.model_total(s),
        counts: w.counts.clone(),
        touched: w.touched(),
        dma,
        cache,
        l2_cached,
        l2_read: t.config().value(RuleId::MemL2),
        far_call: analyse::far_call(t.config(), w.rule(s, RuleId::BpJump).1 > 0),
        rules,
    })
}
