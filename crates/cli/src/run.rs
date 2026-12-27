//! `emu-xy run` and `emu-xy replay`: a board file run headless on `cpu-bf`
//! (`docs/cli.md`).
//!
//! Two kinds of run, chosen by what the board file and the command line name:
//! - a **reference scenario** (`[scenario] run`, or `--scenario <run dir | run.json>`): the
//!   OP-XY board of `docs/board.md` ([`board::Board`]), which needs the core's step controller
//!   (`cpu_api::Cpu::set_step_controller`, both cpu-bf tiers: "Step control" in
//!   `docs/interpreter.md`). A core without one stops the run before anything is built, with
//!   [`missing_step_controller`]'s message;
//! - a **program** (`[program] file`): [`board::program`], a flat binary with the bootloader
//!   subset of devices and the serial peers, on either tier.
//!
//! The input script (`[scenario] script`, `--scenario <events>`, `replay`'s `<events>`) is
//! `devices::script`'s format (`docs/devices/input_script.md`).

use board::program::{self, ProgramRun};
use board::scenario::Scenario;
use board::{Board, BoardFile, RunResult, Tier};
use cpu_api::Cpu;
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;
use devices::script::{self, Event};
use std::path::{Path, PathBuf};

/// The command line of `run` and `replay`.
#[derive(Clone, Debug, Default)]
pub struct RunArgs {
    /// The board file.
    pub board: PathBuf,
    /// `--scenario`: a reference run directory, a `<run>.json`, or an input script.
    pub scenario: Option<PathBuf>,
    /// `replay`'s events (an input script; wins over `--scenario`'s script).
    pub events: Option<PathBuf>,
    /// `--out` (default `out`; an `[os]` board with no output asked for writes nothing, the
    /// plain run: [`os_output`]).
    pub out: Option<PathBuf>,
    /// `--core interp|translator`: overrides `[cpu] tier`.
    pub tier: Option<Tier>,
    /// `--snapshot-at MS [--snapshot-out FILE]`: board snapshots (`[os]` boards) at guest
    /// times in ns, each to its file.
    pub snapshot_at: Vec<(u64, PathBuf)>,
    /// `--restore FILE`: start from a board or a machine snapshot (overrides `[os] restore`;
    /// `board::os_snap`, `OsBoard::restore_any`).
    pub restore: Option<PathBuf>,
    /// `--record DIR`: write the inputs, the snapshots and the end state there.
    pub record: Option<PathBuf>,
    /// `--snapshot-every MS` with `--record`: a snapshot every so often into the record dir.
    pub snapshot_every_ns: Option<u64>,
    /// `--replay DIR`: feed a recording's inputs and check its end state.
    pub replay: Option<PathBuf>,
    /// `--clear-code-cache`: delete the code cache's files before the run.
    pub clear_code_cache: bool,
    /// `--flash PATH` / `--bootloader PATH|waffle-boot`: the boot source in place of the board
    /// file's (`board::boot`).
    pub boot: Option<board::boot::BootSource>,
    /// The command line's own run: with `[report] only`, panic messages are withheld
    /// ([`withhold_panic_messages`]). A test calling [`execute`] leaves the hook of its process alone.
    pub process: bool,
}

/// What ran.
#[derive(Debug)]
pub enum Outcome {
    /// A program run.
    Program(ProgramRun),
    /// A reference scenario on the board.
    Board(Box<RunResult>),
    /// The OS board (`[os]`): how it ended and the progress report.
    Os(board::os::End, String),
}

/// A `cpu-bf` core of the tier.
pub fn build_core(tier: Tier) -> Box<dyn Cpu> {
    match tier {
        Tier::Interp => Box::new(Interp::new()),
        Tier::Translator => Box::new(Translator::new()),
        Tier::Model => model_core(&board::CpuSection::default()),
        Tier::Timed => timed_core(&board::CpuSection::default(), "master", None),
    }
}

/// The `model` tier's core: the interpreter with the timing model and `[cpu] timing_overrides`.
/// A file that does not read or parse ends the process with its message.
pub fn model_core(cpu: &board::CpuSection) -> Box<dyn Cpu> {
    let cfg =
        cpu_bf::timing::TimingConfig::load(cpu.timing_overrides.as_deref()).unwrap_or_else(|e| {
            eprintln!("[cpu] timing_overrides: {e}");
            std::process::exit(2)
        });
    let mut i = Interp::new();
    i.keep_timing_model(cfg);
    Box::new(i)
}

/// The `timed` tier's core for CPU `role` (`master`, `slave`: the per-core estimates,
/// `EST-*`): the translator with the timing model and `[cpu] timing_overrides` (as
/// [`model_core`]), with the code cache in `cache` when given.
pub fn timed_core(
    cpu: &board::CpuSection,
    role: &str,
    cache: Option<std::path::PathBuf>,
) -> Box<dyn Cpu> {
    let mut cfg = cpu_bf::timing::TimingConfig::load(cpu.timing_overrides.as_deref())
        .unwrap_or_else(|e| {
            eprintln!("[cpu] timing_overrides: {e}");
            std::process::exit(2)
        });
    cfg.slave = role == "slave";
    let mut t = Translator::new();
    t.keep_timing_model(cfg);
    if let Some(dir) = cache {
        if let Err(e) = t.set_code_cache(&dir, role) {
            eprintln!("code cache: {e}");
        }
    }
    Box::new(t)
}

/// A `cpu-bf` core of the tier for CPU `role` (`master`, `slave`), using the board's code
/// cache (`[cpu] code_cache`, `EMU_XY_CODE_CACHE`) when it is a translator. A cache that cannot
/// be opened is reported on stderr and the core compiles every block.
pub fn build_core_for(cpu: &board::CpuSection, tier: Tier, role: &str) -> Box<dyn Cpu> {
    match (tier, cpu.code_cache_dir()) {
        (Tier::Translator, Some(dir)) => {
            let mut t = Translator::new();
            if let Err(e) = t.set_code_cache(&dir, role) {
                eprintln!("code cache: {e}");
            }
            Box::new(t)
        }
        (Tier::Model, _) => model_core(cpu),
        (Tier::Timed, dir) => timed_core(cpu, role, dir),
        _ => build_core(tier),
    }
}

/// The instruction count of a `cpu-bf` core (either tier).
pub fn instructions(cpu: &dyn Cpu) -> Option<u64> {
    let a = cpu.as_any();
    a.downcast_ref::<Interp>()
        .map(Interp::instructions)
        .or_else(|| a.downcast_ref::<Translator>().map(Translator::instructions))
}

/// Whether `cpu` takes a step controller. `set_step_controller(None)` installs nothing: the
/// trait's default answers `false`, a core that implements it `true`.
pub fn has_step_controller(cpu: &mut dyn Cpu) -> bool {
    cpu.set_step_controller(None)
}

/// The message of a reference run on a core without the step controller: what the board needs
/// from it (`crates/board/src/runner.rs`, `docs/board.md` "How the run follows the reference").
pub fn missing_step_controller(tier: Tier) -> String {
    format!(
        "core lacks step controller: this core (cpu-bf {}) refuses \
cpu_api::Cpu::set_step_controller, which the reference scenario board needs (docs/board.md). \
Missing: (1) a StepController::before call before every instruction with StepInfo {{ pc, kind \
(Executed, Resumed, Interrupt, Other), ilat, ipend, imask, reads_cycles, is_rti, wrote_cycles }}; \
(2) StepAction::stop: return Exit::Breakpoint(pc) with the instruction not executed, and call \
again for it with StepKind::Resumed; (3) StepAction::cycles: CYCLES2:CYCLES hold the value \
when the instruction reads them; (4) RTI performed by the core after the call. \
A [program] board file runs on this core.",
        tier.name()
    )
}

/// An input script; its USB events' relative host paths are taken from the script's directory.
pub fn read_script(path: &Path) -> Result<Vec<Event>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut events =
        script::parse(&text).map_err(|e| format!("{}:{}: {}", path.display(), e.line, e.msg))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    // On Windows canonicalize gives a `\\?\` path, in which Windows takes `/` and `..`
    // literally; `absolute` gives the plain `C:\...` form.
    let dir = if cfg!(windows) {
        std::path::absolute(dir)
    } else {
        std::fs::canonicalize(dir)
    }
    .unwrap_or_else(|_| dir.to_path_buf());
    script::resolve_paths(&mut events, &dir).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(events)
}

/// Whether `--scenario`'s path is a reference run (a directory or a `.json`) rather than a
/// script.
fn is_run(p: &Path) -> bool {
    p.is_dir() || p.extension().is_some_and(|e| e == "json")
}

/// The scenario of a reference run path: `<dir>` (its `<dir>.json` beside it) or the json.
fn load_scenario(p: &Path) -> Result<Scenario, String> {
    if p.extension().is_some_and(|e| e == "json") {
        let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        Scenario::parse(&text)
    } else {
        Scenario::for_run_dir(p)
    }
}

/// What a panic prints from now on: where in the emulator, not its message, which can hold a guest
/// address (`[report] only`, `docs/cli.md`). The process still exits as a panic does.
pub fn withhold_panic_messages() {
    std::panic::set_hook(Box::new(|info| {
        let at = info
            .location()
            .map_or("?".to_string(), |l| format!("{}:{}", l.file(), l.line()));
        eprintln!("emu-xy: panicked at {at}; the message is withheld by [report] only");
    }));
}

/// Refuse a run with `[report] only` under a variable whose diagnostics print guest addresses to
/// stderr (`board::os_only::ADDRESS_ENV`), given how to read the environment.
pub fn refuse_address_env(set: impl Fn(&str) -> bool) -> Result<(), String> {
    match board::os_only::ADDRESS_ENV.iter().find(|v| set(v)) {
        Some(v) => Err(format!(
            "[report] only: {v} is set, and its diagnostics print guest addresses to stderr; \
             unset it (docs/cli.md)"
        )),
        None => Ok(()),
    }
}

/// Run as the arguments say.
pub fn execute(args: &RunArgs) -> Result<Outcome, String> {
    let mut file = BoardFile::load(&args.board)?;
    if !file.model.on_the_board() {
        return Err(format!(
            "the {} runs in the window only (emu-xy-gui --board)",
            file.model.title()
        ));
    }
    if let Some(b) = &args.boot {
        if file.os.is_none() && matches!(b, board::boot::BootSource::Bootloader(_)) {
            return Err("--bootloader needs an [os] board (docs/board.md, \"Boot source\")".into());
        }
        file.set_boot(b.clone());
    }
    if file.report_only.is_some() {
        refuse_address_env(|v| std::env::var_os(v).is_some())?;
        if !args.snapshot_at.is_empty() || args.record.is_some() {
            return Err(
                "[report] only beside --snapshot-at or --record: a snapshot holds all of guest \
                 memory, and end.txt the cores' PCs (docs/cli.md)"
                    .into(),
            );
        }
        if args.process {
            withhold_panic_messages();
        }
    }
    let tier = args.tier.unwrap_or(file.cpu.tier);
    // the default stall window goes by it (`board::os::default_stall_ms`)
    file.cpu.tier = tier;
    let snap_args = !args.snapshot_at.is_empty()
        || args.restore.is_some()
        || args.record.is_some()
        || args.replay.is_some();
    if snap_args && file.os.is_none() {
        return Err(
            "--snapshot-at, --restore, --record and --replay need an [os] board (docs/cli.md)"
                .into(),
        );
    }
    if args.record.is_some() && args.replay.is_some() {
        return Err("--record and --replay together".into());
    }
    if let (Some(p), Some(os)) = (&args.restore, file.os.as_mut()) {
        os.restore = Some(p.clone());
    }
    let out = args.out.clone().unwrap_or_else(|| PathBuf::from("out"));
    let (mut run, mut script_path) = (file.scenario.run.clone(), file.scenario.script.clone());
    if let Some(s) = &args.scenario {
        if is_run(s) {
            run = Some(s.clone());
        } else {
            script_path = Some(s.clone());
        }
    }
    if let Some(e) = &args.events {
        script_path = Some(e.clone());
    }
    let events = match &script_path {
        Some(p) => read_script(p)?,
        None => Vec::new(),
    };
    if args.clear_code_cache {
        match file.cpu.code_cache_dir() {
            Some(dir) => {
                let n = cpu_bf::translate::codecache::clear(&dir)?;
                eprintln!("code cache: removed {n} files from {}", dir.display());
            }
            None => eprintln!("code cache: none configured; nothing to clear"),
        }
    }
    let mut cpu = build_core_for(&file.cpu, tier, "master");
    if file.os.is_some() {
        // The OS board takes the input script through its input queues and writes what
        // `[io]` asks for (`board::os_io`, docs/board.md).
        // Snapshots and record/replay (`board::os_snap`, docs/cli.md) are its run hooks.
        let os_out = os_output(args, &file).then_some(out.as_path());
        let mut session = board::os_snap::Session::new(&instructions);
        session.snapshots = args.snapshot_at.clone();
        session.replay = args.replay.clone();
        if let Some(dir) = &args.record {
            let limit = file.run.limit_ns.unwrap_or(board::os::DEFAULT_LIMIT_NS);
            let times = args.snapshot_every_ns.map_or(Vec::new(), |every| {
                (1..=limit / every.max(1)).map(|k| k * every).collect()
            });
            session.record = Some(board::os_snap::Recorder::new(dir, times)?);
        }
        let (end, report, _) = board::os_io::run_file_with(
            &file,
            cpu,
            build_core_for(&file.cpu, tier, "slave"),
            &events,
            os_out,
            &mut session,
        )
        // an error can quote the end digest (`--replay`) or a value from the run, and cannot be
        // tied to a core's gate
        .map_err(|e| match &file.report_only {
            Some(f) => f.scrub_strict(&e),
            None => e,
        })?;
        return Ok(Outcome::Os(end, report));
    }
    match run {
        Some(run) => {
            if !has_step_controller(cpu.as_mut()) {
                return Err(missing_step_controller(tier));
            }
            if !events.is_empty() {
                return Err(
                    "an input script is not wired into the reference scenario board (its \
UART peers are the scenario's `uart_peer`/`inject`); use a [program] board"
                        .into(),
                );
            }
            let mut scenario = load_scenario(&run)?;
            if file.scenario.from_reset {
                scenario = scenario.from_reset();
            }
            let board = match file.cpu.slave {
                Some(_) => {
                    let mut slave = build_core_for(&file.cpu, tier, "slave");
                    if !has_step_controller(slave.as_mut()) {
                        return Err(missing_step_controller(tier));
                    }
                    Board::with_slave(cpu, slave, &file, scenario, &out)?
                }
                None => Board::new(cpu, &file, scenario, &out)?,
            };
            Ok(Outcome::Board(Box::new(board.run()?)))
        }
        None if file.program.is_some() => Ok(Outcome::Program(program::run(
            cpu,
            &file,
            &events,
            &out,
            &instructions,
        )?)),
        None => Err(format!(
            "{}: nothing to run: the board file has neither [program] file nor [scenario] run, \
and --scenario names no reference run",
            args.board.display()
        )),
    }
}

/// Whether an `[os]` run writes its output directory (`os_report.txt` and the rest): when
/// `--out` is given, or anything else asks for a file (`--snapshot-at`, `--record`,
/// `--replay`, a file `[io]` writes, `[os] log_from_ms`). Otherwise it is the plain run, which
/// writes nothing and watches nothing (`board::os::Observers::NONE`, docs/cli.md).
pub fn os_output(args: &RunArgs, file: &BoardFile) -> bool {
    args.out.is_some()
        || !args.snapshot_at.is_empty()
        || args.record.is_some()
        || args.replay.is_some()
        || file.io.writes_files()
        || file.os.as_ref().is_some_and(|os| os.log_from_ms.is_some())
}

/// The line `emu-xy run` prints.
pub fn summary(o: &Outcome) -> String {
    match o {
        Outcome::Program(r) => format!(
            "end: {}; time {} ns, cycles {}, instructions {}, pc {:08x}, mmr lines {}, trace entries {}, events {}\n",
            r.end,
            r.time_ns,
            r.cycles,
            r.instructions.map_or("?".to_string(), |n| n.to_string()),
            r.pc,
            r.mmr_lines,
            r.trace_entries,
            r.events
        ),
        Outcome::Os(end, report) => format!("end: {end:?}\n{report}"),
        Outcome::Board(r) => format!(
            "end: {}; steps {}, instructions {}, time {}, mmr lines {}, trace entries {}, spi0 bytes {}, stops {}\n",
            r.end, r.steps, r.instructions, r.time, r.mmr_lines, r.trace_entries, r.spi0_bytes, r.stops
        ),
    }
}
