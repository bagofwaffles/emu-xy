//! The program-level board: a flat binary on any core that does not need the step controller of the
//! reference boot emulator's runs. No ROM, no region images, no scenario json: the bytes of
//! `[program] file` are loaded at `base` and the core starts at `entry` in supervisor mode with the
//! reset state (`Cpu::reset`), SP and FP at `sp`.
//!
//! The devices are the bootloader subset (`devices::bootloader::install_with`, its defaults:
//! no flash image, no UART peer rules) with the PSoC on UART0 and the Nordic on UART1 as DMA
//! endpoints, so that an input script (`docs/devices/input_script.md`, `devices::script`)
//! reaches them. The machine is `bus::Machine` with one core at `[cpu] hz` and the quantum of
//! `[run] quantum_ns`, so `IDLE` skips time to the next event (`docs/timing_model.md`).
//!
//! The run ends when the core halts or faults, when nothing can happen any more (the core is
//! idle and no event is pending), at a breakpoint, or at `[run] limit_ns`. Outputs, under the
//! output directory with the names of `[trace]`: `mmr.log` (every MMR access and model line,
//! `docs/trace_formats.md`), `trace.log` (entries of the functions `[names]` names, at `CALL`
//! targets), `events.log` (the script the run was fed, in the script format: the record half
//! of record/replay), `end.json` (how it ended). Nothing in them depends on the
//! wall clock.
//!
//! The script's events become DMA injections as `devices::chip::attach_peers` makes them; that
//! function takes the `Dma` before it is registered, which `install_with` does not expose, so
//! the same three steps are done here through `Config::injects` and `Extras::endpoints`.

use crate::BoardFile;
use bus::{CoreId, CoreState, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::{Cpu, Exit, Hooks};
use devices::bootloader::{self, Config, Extras};
use devices::dma::Token;
use devices::nordic::{NordicConfig, NordicPeer};
use devices::psoc::{PsocConfig, PsocPeer};
use devices::script::{self, Event, Target, SCRIPT_ROUTE};
use devices::uart::tx_dma;
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::Path;

/// `[program] base` by default: L1 instruction SRAM, where `_start` runs.
pub const DEFAULT_BASE: u32 = 0x11a0_0000;
/// `[program] sp` by default: the stack the reference's `_start` runs start with.
pub const DEFAULT_SP: u32 = 0x11b0_1ff0;
/// `[run] quantum_ns` by default (a few microseconds, `docs/timing_model.md`).
pub const DEFAULT_QUANTUM_NS: u64 = 10_000;
/// `[run] limit_ns` by default: one second of board time.
pub const DEFAULT_LIMIT_NS: u64 = 1_000_000_000;

/// What a program run did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramRun {
    /// How it ended: `halt <reason>`, `fault <exception>`, `stuck`, `breakpoint <pc>`,
    /// `limit`.
    pub end: String,
    /// Board time at the end, ns.
    pub time_ns: u64,
    /// The core's cycles.
    pub cycles: u64,
    /// Instructions, when the caller's counter knows the core.
    pub instructions: Option<u64>,
    /// The PC at the end.
    pub pc: u32,
    pub mmr_lines: u64,
    pub trace_entries: u64,
    /// Script events scheduled (events for a peer that is not attached are none here: both
    /// are).
    pub events: usize,
}

/// The UART a script target is on (the master's links, `devices::chip`); a program board has
/// no USB host.
fn uart(t: Target) -> Result<u8, String> {
    match t {
        Target::Psoc => Ok(0),
        Target::Nordic => Ok(1),
        Target::Usb => Err(
            "a [program] board has no USB host: USB events need an [os] board \
                            with [usb] host = true"
                .into(),
        ),
        Target::Board => Err(
            "a [program] board performs no resets: reset events need an [os] \
                              board"
                .into(),
        ),
    }
}

fn create(out: &Path, name: &str) -> Result<Box<dyn Write>, String> {
    if name.is_empty() {
        return Ok(Box::new(std::io::sink()));
    }
    let p = out.join(name);
    let f = std::fs::File::create(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(Box::new(BufWriter::with_capacity(1 << 16, f)))
}

/// Run `file`'s program on `cpu` with the input `script`, writing the outputs to `out`.
/// `count` reads the core's instruction count at the end (the `Cpu` trait has none).
pub fn run(
    mut cpu: Box<dyn Cpu>,
    file: &BoardFile,
    script: &[Event],
    out: &Path,
    count: &dyn Fn(&dyn Cpu) -> Option<u64>,
) -> Result<ProgramRun, String> {
    let prog = file
        .program
        .as_ref()
        .ok_or("the board file has no [program] (a program run needs one)")?;
    let bytes = std::fs::read(&prog.file).map_err(|e| format!("{}: {e}", prog.file.display()))?;
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let entry = prog.entry.unwrap_or(prog.base);

    let mut names =
        crate::names::NameTable::load(file.functions.as_deref(), file.rom.as_deref(), entry)?;
    names.add_symbols(&file.elf_symbols);
    let names: BTreeMap<u32, String> = names.names.into_iter().collect();
    let tw = trace::TraceWriter::new(
        create(out, &file.trace.mmr)?,
        create(out, &file.trace.functions)?,
        names,
    );

    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    bus.set_mmr_hook(Some(tw.mmr_hook()));
    let mut cfg = Config::new();
    let hz = file.cpu.hz.unwrap_or(cfg.cclk_hz);
    if hz == 0 {
        return Err("[cpu] hz must be positive".into());
    }
    cfg.cclk_hz = hz;
    let mut extras = Extras::default();
    extras
        .endpoints
        .insert(tx_dma(0), Box::new(PsocPeer::new(PsocConfig::default())));
    extras.endpoints.insert(
        tx_dma(1),
        Box::new(NordicPeer::new(NordicConfig::default())),
    );
    // Injection indices are the positions in `cfg.injects` (`Dma::add_inject` in order).
    let first = cfg.injects.len() as u32;
    let mut schedule = Vec::with_capacity(script.len());
    for (k, e) in script.iter().enumerate() {
        let (id, data) = e.input.to_inject();
        cfg.injects
            .push((uart(e.input.target())?, SCRIPT_ROUTE, id, data));
        schedule.push((e.at_ns, first + k as u32));
    }
    let ids = bootloader::install_with(&mut bus, cfg, extras).map_err(|e| format!("{e:?}"))?;
    bus.load(prog.base, &bytes)
        .map_err(|e| format!("program at {:08x}: {e:?}", prog.base))?;

    cpu.set_hooks(Hooks {
        func_entry: Some(tw.func_entry_hook()),
        ..Hooks::default()
    });
    cpu.reset(entry);
    cpu.regs_mut().sp = prog.sp;
    cpu.regs_mut().fp = prog.sp;

    let mut m = Machine::new(file.run.quantum_ns.unwrap_or(DEFAULT_QUANTUM_NS));
    let id = m.add_core(cpu, bus, hz);
    m.reset_devices();
    // After the reset, on the machine's timeline (`Machine::with_bus`).
    m.with_bus(id, |b| {
        let core = b.core();
        for &(at, i) in &schedule {
            b.timeline_mut()
                .schedule_at(at, core, ids.dma, Token::Inject(i).encode());
        }
    });

    let limit = file.run.limit_ns.unwrap_or(DEFAULT_LIMIT_NS);
    let end = loop {
        if m.now_ns() >= limit {
            break "limit".to_string();
        }
        let p = m.run_quantum();
        match m.core_state(id) {
            CoreState::Halted(Exit::Halt(r)) => break format!("halt {r:?}"),
            CoreState::Halted(Exit::Fault(e)) => break format!("fault {e:?}"),
            CoreState::Halted(e) => break format!("halt {e:?}"),
            _ => {}
        }
        match p {
            Progress::Stuck => break "stuck".to_string(),
            Progress::Breakpoint { pc, .. } => break format!("breakpoint {pc:08x}"),
            Progress::Ran | Progress::TimeSkipped { .. } | Progress::Stepped { .. } => {}
        }
    };

    let run = ProgramRun {
        end,
        time_ns: m.now_ns(),
        cycles: m.core_cycles(id),
        instructions: count(m.cpu(id)),
        pc: m.cpu(id).regs().pc,
        mmr_lines: tw.mmr_count(),
        trace_entries: tw.entry_count(),
        events: schedule.len(),
    };
    // Drop the hooks (the bus's and the core's) so the writer can be finished.
    m.bus_mut(id).set_mmr_hook(None);
    m.cpu_mut(id).set_hooks(Hooks::default());
    drop(m);
    let (mut a, mut b) = tw.finish().map_err(|e| format!("trace: {e}"))?;
    a.flush().map_err(|e| format!("{}: {e}", file.trace.mmr))?;
    b.flush()
        .map_err(|e| format!("{}: {e}", file.trace.functions))?;
    if !file.trace.events.is_empty() {
        let p = out.join(&file.trace.events);
        std::fs::write(&p, script::format(script)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let p = out.join("end.json");
    std::fs::write(&p, end_json(&run)).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(run)
}

/// `end.json`: the run's end, deterministic (no wall-clock time).
pub fn end_json(r: &ProgramRun) -> String {
    let insns = r
        .instructions
        .map_or_else(|| "null".to_string(), |n| n.to_string());
    format!(
        "{{\n  \"end\": \"{}\",\n  \"time_ns\": {},\n  \"cycles\": {},\n  \"instructions\": {insns},\n  \"pc\": \"{:08x}\",\n  \"mmr_lines\": {},\n  \"trace_entries\": {},\n  \"events\": {}\n}}\n",
        r.end.replace('"', "'"),
        r.time_ns,
        r.cycles,
        r.pc,
        r.mmr_lines,
        r.trace_entries,
        r.events
    )
}
