//! `emu-xy cost`: the timing model's cost report (`docs/timing_model.md`).
//!
//! Three sources of a run:
//! - `flat`: a flat binary loaded into the BF703 memory map and run on the interpreter from
//!   its first byte (or `--entry`) until `EMUEXCPT`, `IDLE`, a fault or the instruction limit;
//! - `boot`: the boot chain from the ROM reset vector (functional ROM, or the user's dump),
//!   spiboot and the bootloader on the interpreter with `devices::bootloader::install`'s
//!   models, as `crates/cpu-bf/tests/interp_boot.rs` runs it;
//! - `replay`: not available. A recorded `trace.log` holds function entries and MMR line
//!   counts only, from which no cycle count can be derived, and the board records no
//!   instruction-level replay stream (`--record` keeps inputs, not instructions). If it ever does,
//!   replaying it on the interpreter in `Model` mode is this tool's `boot` path with the log as
//!   input.
//!
//! The report: total cycles and instructions; the rule breakdown (every rule that applied, how
//! often, the cycles it charged, its calibration status; an unknown rule's value is printed
//! with `?`); memory counters (cache hits and misses with the `timing-*` features); the top
//! functions (call targets) by exclusive cycles; the top blocks; the values `CYCLES` reads saw.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use bus::{CoreId, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::{Budget, Cpu, Exit, MmrEvent};
use cpu_bf::interp::{Interp, TimingMode};
use cpu_bf::timing::{TimingConfig, TimingModel, RULES};
use rom::{Rom, RomCore, RomModel, ENTRY_RESET};

/// Options shared by the run sources.
#[derive(Clone, Debug)]
pub struct Options {
    pub config: TimingConfig,
    /// Address-to-name map for the report.
    pub names: BTreeMap<u32, String>,
    pub top: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            config: TimingConfig::new(),
            names: BTreeMap::new(),
            top: 20,
        }
    }
}

/// Read a name table: lines `ADDR<TAB>NAME[<TAB>...]` with a hexadecimal address (the
/// `functions.tsv` layout); `#` lines are comments. The table is the user's file and
/// is only read.
pub fn read_names(text: &str) -> BTreeMap<u32, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        let mut f = line.split('\t');
        let (Some(a), Some(n)) = (f.next(), f.next()) else {
            continue;
        };
        let a = a.trim().trim_start_matches("0x");
        if let Ok(v) = u32::from_str_radix(a, 16) {
            m.insert(v, n.trim().to_string());
        }
    }
    m
}

/// The rule table with the effective values and statuses (`--markdown` for the document).
pub fn rules_table(cfg: &TimingConfig, markdown: bool) -> String {
    let mut s = String::new();
    if markdown {
        s.push_str("| Rule | Item | What | PRM | Value | Status | Feature |\n");
        s.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
    }
    for v in cfg.rules() {
        let r = v.rule;
        let value = match (r.value, v.overridden) {
            (_, true) => format!("{} (override)", v.value),
            (Some(n), false) => format!("{n} {}", r.unit),
            (None, false) if v.status == cpu_bf::timing::CalibrationStatus::Unknown => {
                format!("unknown ({}; charged 0)", r.unit)
            }
            (None, false) => "structural".to_string(),
        };
        let feat = r.feature.unwrap_or("-");
        if markdown {
            s.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} | {} |\n",
                r.key,
                r.item,
                r.title,
                r.prm,
                value,
                v.status.name(),
                feat
            ));
        } else {
            s.push_str(&format!(
                "{:<22} {} {:<20} {:<12} {:<44} {}{}\n",
                r.key,
                r.item,
                v.status.name(),
                r.prm,
                value,
                r.title,
                if v.active { "" } else { " [feature off]" }
            ));
        }
    }
    s
}

fn model(opts: &Options) -> TimingModel {
    let mut t = TimingModel::new(opts.config.clone());
    t.set_profiling(true);
    t
}

fn report(t: &TimingModel, opts: &Options) -> String {
    t.report(&|a| opts.names.get(&a).cloned(), opts.top)
}

/// The result of a `flat` run.
pub struct FlatRun {
    pub exit: Exit,
    pub instructions: u64,
    pub report: String,
}

/// Run a flat binary at `base` on the interpreter in `Model` mode.
pub fn run_flat(
    bytes: &[u8],
    base: u32,
    entry: Option<u32>,
    sp: u32,
    max_insns: u64,
    opts: &Options,
) -> Result<FlatRun, String> {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    bus.load(base, bytes).map_err(|e| format!("{e:?}"))?;
    let mut cpu = Interp::new();
    cpu.set_timing_model(model(opts));
    cpu.reset(entry.unwrap_or(base));
    cpu.regs_mut().sp = sp;
    cpu.regs_mut().fp = sp;
    cpu.regs_mut().syscfg |= 2; // CCEN, so CYCLES counts as on hardware after the CRT sets it
    let mut left = max_insns;
    let mut exit = Exit::Budget;
    while left > 0 {
        let step = left.min(1_000_000);
        let before = cpu.instructions();
        let (_, e) = cpu.run(&mut bus, Budget::instructions(step));
        left -= (cpu.instructions() - before).min(left);
        exit = e;
        if e != Exit::Budget {
            break;
        }
    }
    let t = cpu.timing().expect("model mode");
    Ok(FlatRun {
        exit,
        instructions: cpu.instructions(),
        report: report(t, opts),
    })
}

/// Where [`run_call`] returns to: an `IDLE` placed at the top of L1 instruction SRAM.
pub const CALL_STOP: u32 = 0x11a0_fff0;

/// What a `call` run saw.
pub struct CallRun {
    pub exit: Exit,
    /// R0 at the return (the routine's result), or at the stop if it did not return.
    pub r0: u32,
    pub returned: bool,
    pub instructions: u64,
    /// Model cycles from the call to the return.
    pub cycles: u64,
    /// The words of each `dumps` range after the run.
    pub dumps: Vec<(u32, Vec<u32>)>,
    pub report: String,
}

/// Call a routine of a flat binary the way a monitor calls an uploaded `uint32_t f(uint32_t)`:
/// the binary at `base`, the words `pokes` written after it, R0 = `arg`, RETS = [`CALL_STOP`],
/// run on the interpreter in `Model` mode until it returns there (or faults, idles elsewhere
/// or reaches `max_insns`). The bus carries the bootloader subset of devices, so the routine
/// may read and write the system MMRs those model. `dumps` are `(address, words)` read back.
#[allow(clippy::too_many_arguments)]
pub fn run_call(
    bytes: &[u8],
    base: u32,
    entry: u32,
    arg: u32,
    pokes: &[(u32, u32)],
    dumps: &[(u32, u32)],
    sp: u32,
    max_insns: u64,
    opts: &Options,
) -> Result<CallRun, String> {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    devices::bootloader::install(&mut bus, devices::bootloader::Config::new())
        .map_err(|e| format!("{e:?}"))?;
    bus.load(base, bytes).map_err(|e| format!("{e:?}"))?;
    for &(a, v) in pokes {
        bus.load(a, &v.to_le_bytes())
            .map_err(|e| format!("poke {a:#x}: {e:?}"))?;
    }
    // IDLE (0x0020), PRM ch. 8.
    bus.load(CALL_STOP, &[0x20, 0x00, 0x20, 0x00])
        .map_err(|e| format!("{e:?}"))?;
    let mut cpu = Interp::new();
    cpu.set_timing_model(model(opts));
    cpu.reset(entry);
    {
        let r = cpu.regs_mut();
        r.sp = sp;
        r.fp = sp;
        r.r[0] = arg;
        r.rets = CALL_STOP;
        r.syscfg |= 2; // CCEN
                       // At IVG15, as the test OS's monitor calls a routine (IPEND 0x8000 recorded on a unit),
                       // so the routine can take a higher-priority interrupt of its own.
        r.ipend = 0x8000;
    }
    let start = cpu.cycles();
    let mut left = max_insns;
    let mut exit = Exit::Budget;
    while left > 0 {
        let step = left.min(1_000_000);
        let before = cpu.instructions();
        let (_, e) = cpu.run(&mut bus, Budget::instructions(step));
        left -= (cpu.instructions() - before).min(left);
        exit = e;
        if e != Exit::Budget {
            break;
        }
    }
    let pc = cpu.regs().pc;
    let returned = exit == Exit::Idle && (CALL_STOP..CALL_STOP + 4).contains(&pc);
    let mut out = Vec::new();
    for &(a, n) in dumps {
        let len = 4 * n as usize;
        let m = bus.memory(a, len).ok_or(format!("dump {a:#x}: not RAM"))?;
        let words = m
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        out.push((a, words));
    }
    let t = cpu.timing().expect("model mode");
    Ok(CallRun {
        exit,
        r0: cpu.regs().r[0],
        returned,
        instructions: cpu.instructions(),
        cycles: cpu.cycles() - start,
        dumps: out,
        report: report(t, opts),
    })
}

/// The interpreter inside a core as the board holds it: the ROM model's wrapper or the bare
/// interpreter (with a ROM image).
pub fn find_interp(cpu: &dyn Cpu) -> Option<&Interp> {
    if let Some(i) = cpu.as_any().downcast_ref::<Interp>() {
        return Some(i);
    }
    cpu.as_any()
        .downcast_ref::<RomCore>()?
        .inner()
        .as_any()
        .downcast_ref::<Interp>()
}

/// What a `boot` run saw.
pub struct BootRun {
    /// The kernel's `bootkernel done` lines (two: spiboot's stream and the bootloader's).
    pub kernel_done: usize,
    pub progress: Progress,
    pub now_ns: u64,
    pub instructions: u64,
    /// MMR reads and `IDLE`s the bus saw (the inputs of the reference boot emulator's time policy).
    pub mmr_reads: u64,
    pub idles: u64,
    pub model: TimingModel,
    pub report: String,
}

/// Run the boot chain from the ROM reset vector for `limit_ns` of board time (stopping early
/// when the machine is stuck, or after `stop_after_kernel_done` `bootkernel done` lines), with
/// the interpreter in `Model` mode. `images` is an `$OPXY_IMAGES` directory (`opxy_flash.bin`,
/// optionally `rom/bf70x_rom.bin`).
pub fn run_boot(
    images: &Path,
    limit_ns: u64,
    stop_after_kernel_done: Option<usize>,
    opts: &Options,
) -> Result<BootRun, String> {
    let flash = std::fs::read(images.join("opxy_flash.bin"))
        .map_err(|e| format!("{}: {e}", images.join("opxy_flash.bin").display()))?;
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let cfg = devices::bootloader::Config {
        flash,
        ..devices::bootloader::Config::new()
    };
    devices::bootloader::install(&mut bus, cfg).map_err(|e| format!("{e:?}"))?;
    let rom = Rom::select(Some(images), RomModel::new()).map_err(|e| format!("{e:?}"))?;
    let done = Rc::new(RefCell::new(0usize));
    let reads = Rc::new(RefCell::new((0u64, 0u64)));
    let (d, rd) = (done.clone(), reads.clone());
    bus.set_mmr_hook(Some(Box::new(move |ev: &MmrEvent<'_>| match ev {
        MmrEvent::Line(s) if s.starts_with("bootkernel done") => *d.borrow_mut() += 1,
        MmrEvent::Line(s) if *s == "idle" => rd.borrow_mut().1 += 1,
        MmrEvent::Read { .. } => rd.borrow_mut().0 += 1,
        _ => {}
    })));
    let mut cpu = Interp::new();
    cpu.set_timing_model(model(opts));
    debug_assert_eq!(cpu.timing_mode(), TimingMode::Model);
    let mut core = rom
        .attach(Box::new(cpu), &mut bus)
        .map_err(|e| format!("{e:?}"))?;
    core.reset(ENTRY_RESET);
    let mut m = Machine::new(10_000);
    let id = m.add_core(core, bus, 400_000_000);
    m.reset_devices();
    let mut now = 0u64;
    let mut progress = Progress::Ran;
    while now < limit_ns {
        now += 1_000_000;
        progress = m.run_until(now);
        if matches!(progress, Progress::Stuck | Progress::Breakpoint { .. }) {
            break;
        }
        if stop_after_kernel_done.is_some_and(|n| *done.borrow() >= n) {
            break;
        }
    }
    let interp = find_interp(m.cpu(id)).ok_or("the core is not the interpreter")?;
    let model = interp.timing().ok_or("not in model mode")?.clone();
    let report = report(&model, opts);
    let (mmr_reads, idles) = *reads.borrow();
    let kernel_done = *done.borrow();
    Ok(BootRun {
        kernel_done,
        progress,
        now_ns: m.now_ns(),
        instructions: interp.instructions(),
        mmr_reads,
        idles,
        model,
        report,
    })
}

/// The `replay` source's answer (see the module documentation).
pub const REPLAY_UNAVAILABLE: &str = "cost replay: not available. A trace.log holds function \
entries and MMR line counts, from which cycles cannot be derived, and the board records no \
instruction-level replay stream. Use `cost boot` or `cost flat`.";

/// Number of rules, for the usage text.
pub fn rule_count() -> usize {
    RULES.len()
}
