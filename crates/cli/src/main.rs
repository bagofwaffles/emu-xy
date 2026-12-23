#![forbid(unsafe_code)]
//! `emu-xy`: the headless runner: `run`, `replay`, `precompile`, `memory-report` and `cost`
//! (`docs/cli.md`).

use std::path::PathBuf;
use std::process::ExitCode;

use cli::cost;
use cli::memory::{self, ReportArgs};
use cli::precompile::{self, PrecompileArgs};
use cli::run::{self as runner, RunArgs};

const USAGE: &str = "usage:
  emu-xy run BOARD.toml [--scenario FILE] [--out DIR] [--core interp|translator]
              [--clear-code-cache] [--flash FILE | --bootloader FILE|waffle-boot]
              [--snapshot-at MS [--snapshot-out FILE]]... [--restore FILE]
              [--record DIR [--snapshot-every MS] | --replay DIR]
  emu-xy replay BOARD.toml EVENTS [--out DIR] [--core interp|translator]
  emu-xy precompile BOARD.toml [--until-ms N] [--threads N] [--if-missing] [--for-report]
                    [--prune] [--flash FILE | --bootloader FILE|waffle-boot]
  emu-xy memory-report BOARD.toml [--restore FILE] [--scenario FILE] [--from-ms N] [--ms N]
                       [--warm-up-ms N] [--elf FILE] [--assume WHAT=l1|l2|ddr]... [--top N]
                       [--tsv FILE] [--flash FILE | --bootloader FILE|waffle-boot]
  emu-xy fetch-waffle-boot [--url URL] [--dir DIR]
  emu-xy cost rules [--markdown] [--overrides FILE]
  emu-xy cost flat FILE [--base ADDR] [--entry ADDR] [--sp ADDR] [--max-insns N] [COMMON]
  emu-xy cost boot [--images DIR] [--ns N] [COMMON]
  emu-xy cost call FILE --base ADDR [--entry ADDR] [--arg N] [--poke ADDR=VALUE]...
                   [--dump ADDR:WORDS]... [--sp ADDR] [--max-insns N] [--report] [COMMON]
  emu-xy cost replay
  emu-xy --version
COMMON: [--overrides FILE] [--names TSV] [--top N]
  --overrides  lines 'RULE-KEY VALUE [STATUS]' replacing rule values (e.g. hardware measurements)
  --names      'ADDR<TAB>NAME' lines naming functions in the report
  --images     an $OPXY_IMAGES directory (default: $OPXY_IMAGES)
  --ns         board time to run the boot chain for (default 400000000, 400 ms)
run/replay (docs/cli.md):
  --scenario   a reference run directory or <run>.json, or an input script
               (docs/devices/input_script.md)
  --out        the output directory (default ./out)
  --core       the cpu-bf tier, overriding the board file's [cpu] tier
  --clear-code-cache  delete the translator's code cache files ([cpu] code_cache or
               EMU_XY_CODE_CACHE) before the run
  --flash      boot from this SPI flash image (1 MiB, a unit's dump), in place of the board
               file's boot source (docs/board.md, Boot source; also for precompile)
  --bootloader boot this bootloader LDR from a flash built around it; `waffle-boot` names the
               downloaded one (fetch-waffle-boot), the default when the board file gives no [images] flash or
               bootloader ([os] boards; also for precompile)
[os] boards only (docs/cli.md, Snapshots and record/replay):
  --snapshot-at    write a board snapshot at the first step boundary at or after MS
                   guest milliseconds (default file snap_<MS>ms.bin; --snapshot-out names it)
  --restore        start from a snapshot instead of reset: a board snapshot (--snapshot-at)
                   or a machine snapshot (the window's Ctrl+S), told apart by its first bytes
  --record         write the inputs as sent (inputs.rec), snapshots and the end state
                   (end.txt) into DIR; --snapshot-every MS adds periodic snapshots
  --replay         feed DIR's inputs instead of the scenario and fail unless the end
                   state matches end.txt (with --restore of one of DIR's snapshots, all
                   but the audio hash)
fetch-waffle-boot (docs/board.md, Boot source): download the latest waffle-boot release, checked
  against its SHA256SUMS, into the per-user folder, where [os] boards boot it by default; only
  when asked, never at start-up (also --fetch-waffle-boot)
  --url        the GitHub API's latest-release URL (default the waffle-boot project's)
  --dir        where to put it (default the per-user folder's waffle-boot/)
precompile (docs/cli.md, Pre-translation): fill the code cache of an [os] board before a run
  --until-ms   run headless from reset to this guest time first (default [os] fast_start_ms,
               else 10000); the blocks found and the code they lead to are translated
  --threads    compile threads (default: all the host has)
  --if-missing do nothing when the cache already holds this build's files
  --for-report key the blocks for runs with --out (the report's hooks) instead of plain runs
  --prune      then delete the cache files (<role>-<version>.ccache) of other builds
memory-report (docs/cli.md, Memory report): which functions and variables wait most for memory, and
  what to move between L1, L2 and DDR2; needs a build with the timing features
  --from-ms    guest time the window starts at (default right after the warm-up)
  --ms         the window's length in guest milliseconds (default 100)
  --warm-up-ms run this long before it on the timing model, to fill the caches (default 10)
  --elf        the firmware's ELF file (default the last of [names] elf)
  --assume     run the window again with this function, variable or 0xSTART-0xEND priced as if it
               were in L1, L2 or DDR2, and compare
  --top        lines per list (default 15)
  --tsv        also write everything counted to FILE, tab-separated";

/// `run` and `replay`.
fn run_board(replay: bool, args: &[String]) -> Result<String, String> {
    let mut it = args.iter();
    let mut a = RunArgs {
        process: true,
        ..RunArgs::default()
    };
    let mut positional = Vec::new();
    while let Some(arg) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--scenario" if !replay => a.scenario = Some(PathBuf::from(val()?)),
            "--out" => a.out = Some(PathBuf::from(val()?)),
            "--core" => a.tier = Some(board::Tier::parse(&val()?)?),
            "--snapshot-at" => {
                let ms = num(&val()?)?;
                a.snapshot_at
                    .push((ms * 1_000_000, PathBuf::from(format!("snap_{ms}ms.bin"))));
            }
            "--snapshot-out" => match a.snapshot_at.last_mut() {
                Some(s) => s.1 = PathBuf::from(val()?),
                None => return Err("--snapshot-out follows --snapshot-at".into()),
            },
            "--restore" => a.restore = Some(PathBuf::from(val()?)),
            "--record" => a.record = Some(PathBuf::from(val()?)),
            "--snapshot-every" => a.snapshot_every_ns = Some(num(&val()?)? * 1_000_000),
            "--replay" if !replay => a.replay = Some(PathBuf::from(val()?)),
            "--clear-code-cache" => a.clear_code_cache = true,
            o @ ("--flash" | "--bootloader") => {
                a.boot = Some(boot_option(a.boot.is_some(), o, val()?)?)
            }
            s if !s.starts_with("--") => positional.push(PathBuf::from(s)),
            s => return Err(format!("unknown option {s}\n{USAGE}")),
        }
    }
    let want = if replay { 2 } else { 1 };
    if positional.len() != want {
        return Err(USAGE.into());
    }
    a.board = positional[0].clone();
    if replay {
        a.events = Some(positional[1].clone());
    }
    // The code cache's new blocks survive an interrupted run (docs/cli.md, "The code cache").
    // (`host`: the periodic save and the save on SIGINT/SIGTERM, on helper threads.)
    host::keep_compiled_blocks("emu-xy");
    let o = runner::execute(&a)?;
    Ok(runner::summary(&o))
}

/// `precompile`.
fn run_precompile(args: &[String]) -> Result<String, String> {
    let mut it = args.iter();
    let mut a = PrecompileArgs::default();
    let mut positional = Vec::new();
    while let Some(arg) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--until-ms" => a.until_ms = Some(num(&val()?)?),
            "--threads" => a.threads = Some((num(&val()?)? as usize).max(1)),
            "--if-missing" => a.if_missing = true,
            "--for-report" => a.for_report = true,
            "--prune" => a.prune = true,
            o @ ("--flash" | "--bootloader") => {
                a.boot = Some(boot_option(a.boot.is_some(), o, val()?)?)
            }
            s if !s.starts_with("--") => positional.push(PathBuf::from(s)),
            s => return Err(format!("unknown option {s}\n{USAGE}")),
        }
    }
    if positional.len() != 1 {
        return Err(USAGE.into());
    }
    a.board = positional[0].clone();
    Ok(precompile::execute(&a)?.unwrap_or_default())
}

/// `memory-report`.
fn run_memory(args: &[String]) -> Result<String, String> {
    let mut it = args.iter();
    let mut a = ReportArgs::default();
    let mut positional = Vec::new();
    while let Some(arg) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--restore" => a.restore = Some(PathBuf::from(val()?)),
            "--scenario" => a.scenario = Some(PathBuf::from(val()?)),
            "--from-ms" => a.from_ms = Some(num(&val()?)?),
            "--ms" => a.ms = num(&val()?)?,
            "--warm-up-ms" => a.warm_up_ms = num(&val()?)?,
            "--elf" => a.elf = Some(PathBuf::from(val()?)),
            "--assume" => a.assume.push(val()?),
            "--top" => a.top = num(&val()?)? as usize,
            "--tsv" => a.tsv = Some(PathBuf::from(val()?)),
            o @ ("--flash" | "--bootloader") => {
                a.boot = Some(boot_option(a.boot.is_some(), o, val()?)?)
            }
            s if !s.starts_with("--") => positional.push(PathBuf::from(s)),
            s => return Err(format!("unknown option {s}\n{USAGE}")),
        }
    }
    if positional.len() != 1 {
        return Err(USAGE.into());
    }
    a.board = positional[0].clone();
    memory::execute(&a)
}

/// `fetch-waffle-boot` (also `--fetch-waffle-boot`).
fn run_fetch(args: &[String]) -> Result<String, String> {
    let mut it = args.iter();
    let mut url = cli::fetch::LATEST_URL.to_string();
    let mut dir = board::boot::waffle_boot_dir();
    while let Some(arg) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--url" => url = val()?,
            "--dir" => dir = Some(PathBuf::from(val()?)),
            s => return Err(format!("unknown option {s}\n{USAGE}")),
        }
    }
    let dir = dir.ok_or(format!("{}; give --dir", board::boot::NO_CONFIG_DIR))?;
    let mut last = None;
    let f = cli::fetch::fetch_latest(&url, &dir, &mut |p| {
        let line = match p {
            cli::fetch::Progress::Asking => "asking for the latest release".to_string(),
            cli::fetch::Progress::Downloading { .. } => "downloading".to_string(),
            cli::fetch::Progress::Checking => "checking".to_string(),
        };
        if last.as_ref() != Some(&line) {
            eprintln!("fetch-waffle-boot: {line}");
            last = Some(line);
        }
    })?;
    Ok(format!("{}\n", f.describe()))
}

/// `--flash PATH` / `--bootloader PATH|waffle-boot`, at most one of them.
fn boot_option(
    already: bool,
    option: &str,
    value: String,
) -> Result<board::boot::BootSource, String> {
    if already {
        return Err("--flash and --bootloader: give one boot source".into());
    }
    board::boot::BootSource::from_option(option, &value)
}

fn num(s: &str) -> Result<u64, String> {
    let r = if let Some(h) = s.strip_prefix("0x") {
        u64::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("bad number {s}"))
}

fn run(args: &[String]) -> Result<String, String> {
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("cost") => {}
        Some("run") => return run_board(false, &args[1..]),
        Some("replay") => return run_board(true, &args[1..]),
        Some("precompile") => return run_precompile(&args[1..]),
        Some("memory-report") => return run_memory(&args[1..]),
        Some("fetch-waffle-boot" | "--fetch-waffle-boot") => return run_fetch(&args[1..]),
        Some("--version" | "-V") => return Ok(format!("{}\n", host::version_line("emu-xy"))),
        _ => return Err(USAGE.into()),
    }
    let what = it.next().cloned().ok_or(USAGE)?;
    let mut opts = cost::Options::default();
    let mut markdown = false;
    let mut file: Option<PathBuf> = None;
    let mut base = 0x11a0_0000u64;
    let mut entry: Option<u64> = None;
    let mut sp = 0x11b0_1ff0u64;
    let mut max_insns = 100_000_000u64;
    let mut images: Option<PathBuf> = std::env::var_os("OPXY_IMAGES").map(PathBuf::from);
    let mut ns = 400_000_000u64;
    let mut arg = 0u64;
    let mut pokes: Vec<(u32, u32)> = Vec::new();
    let mut dumps: Vec<(u32, u32)> = Vec::new();
    let mut show_report = false;
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--markdown" => markdown = true,
            "--overrides" => {
                let p = val()?;
                let t = std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?;
                opts.config.parse_overrides(&t)?;
            }
            "--names" => {
                let p = val()?;
                let t = std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?;
                opts.names = cost::read_names(&t);
            }
            "--top" => opts.top = num(&val()?)? as usize,
            "--base" => base = num(&val()?)?,
            "--entry" => entry = Some(num(&val()?)?),
            "--sp" => sp = num(&val()?)?,
            "--max-insns" => max_insns = num(&val()?)?,
            "--images" => images = Some(PathBuf::from(val()?)),
            "--ns" => ns = num(&val()?)?,
            "--arg" => arg = num(&val()?)?,
            "--report" => show_report = true,
            "--poke" => {
                let v = val()?;
                let (a, w) = v.split_once('=').ok_or(format!("--poke {v}: ADDR=VALUE"))?;
                pokes.push((num(a)? as u32, num(w)? as u32));
            }
            "--dump" => {
                let v = val()?;
                let (a, n) = v.split_once(':').ok_or(format!("--dump {v}: ADDR:WORDS"))?;
                dumps.push((num(a)? as u32, num(n)? as u32));
            }
            s if !s.starts_with("--") && file.is_none() => file = Some(PathBuf::from(s)),
            s => return Err(format!("unknown option {s}\n{USAGE}")),
        }
    }
    match what.as_str() {
        "rules" => Ok(format!(
            "{}{} rules\n",
            cost::rules_table(&opts.config, markdown),
            cost::rule_count()
        )),
        "flat" => {
            let f = file.ok_or("cost flat needs a FILE")?;
            let bytes = std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            let r = cost::run_flat(
                &bytes,
                base as u32,
                entry.map(|e| e as u32),
                sp as u32,
                max_insns,
                &opts,
            )?;
            Ok(format!(
                "flat {}: exit {:?} after {} instructions\n\n{}",
                f.display(),
                r.exit,
                r.instructions,
                r.report
            ))
        }
        "call" => {
            let f = file.ok_or("cost call needs a FILE")?;
            let bytes = std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            let r = cost::run_call(
                &bytes,
                base as u32,
                entry.unwrap_or(base) as u32,
                arg as u32,
                &pokes,
                &dumps,
                sp as u32,
                max_insns,
                &opts,
            )?;
            let mut s = format!(
                "call {}: {} r0 {:#010x}, exit {:?}, {} instructions, {} cycles\n",
                f.display(),
                if r.returned {
                    "returned"
                } else {
                    "DID NOT RETURN"
                },
                r.r0,
                r.exit,
                r.instructions,
                r.cycles
            );
            for (a, words) in &r.dumps {
                for (i, w) in words.iter().enumerate() {
                    s.push_str(&format!("{:08x}: {w:08x}\n", a + 4 * i as u32));
                }
            }
            if show_report {
                s.push('\n');
                s.push_str(&r.report);
            }
            if r.returned {
                Ok(s)
            } else {
                Err(s)
            }
        }
        "boot" => {
            let dir = images.ok_or("cost boot needs --images or $OPXY_IMAGES")?;
            let r = cost::run_boot(&dir, ns, None, &opts)?;
            Ok(format!(
                "boot: {} instructions on the interpreter, {} bootkernel done lines, {:?} at {} ns; bus MMR reads {}, IDLEs {}\n\n{}",
                r.instructions, r.kernel_done, r.progress, r.now_ns, r.mmr_reads, r.idles, r.report
            ))
        }
        "replay" => Err(cost::REPLAY_UNAVAILABLE.into()),
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(s) => {
            print!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
