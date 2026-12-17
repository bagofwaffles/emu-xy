//! `emu-xy run` and `emu-xy replay` end to end on program-level boards (`docs/cli.md`).
//!
//! The programs are our own, assembled by `bfin-elf-as -mcpu=bf706` and `bfin-elf-objcopy -O
//! binary` (the Blackfin+ GNU toolchain); their MMR logs are of our own runs, committed
//! inline as the golden output. Nothing here derives from TE's images.
//!
//! `PROG`, at 0x11a0_0000 (GPIO port A at 0x2004_0000, HRM ch. 20 "ADSP-BF70x PORT Register
//! Descriptions": DATA 0x0c, DATA_SET 0x10, DATA_CLR 0x14, DIR 0x18, DIR_SET 0x1c):
//! ```text
//! start: p0.l = 0x0000; p0.h = 0x2004; r0 = 0x5a (z);
//!        [p0 + 0x1c] = r0; [p0 + 0x10] = r0; r1 = [p0 + 0x0c];
//!        call func; r0 = 0x0a (z); [p0 + 0x14] = r0; emuexcpt;
//! func:  r2 = [p0 + 0x18]; rts;        // at 0x11a0_001e
//! ```
//! `IDLE`: `spin: idle; jump.s spin;`.

use cli::run::{
    build_core, execute, has_step_controller, missing_step_controller, Outcome, RunArgs,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const PROG: [u8; 36] = [
    0x08, 0xe1, 0x00, 0x00, 0x48, 0xe1, 0x04, 0x20, 0x80, 0xe1, 0x5a, 0x00, 0xc0, 0xb1, 0x00, 0xb1,
    0xc1, 0xa0, 0x00, 0xe3, 0x06, 0x00, 0x80, 0xe1, 0x0a, 0x00, 0x40, 0xb1, 0x25, 0x00, 0x82, 0xa1,
    0x10, 0x00, 0x00, 0x00,
];
const IDLE: [u8; 4] = [0x20, 0x00, 0xff, 0x2f];

/// `PROG`'s `mmr.log` (ours): the GPIO accesses in program order. DATA reads back DATA_SET's
/// bit (`PORT_DATA_SET` is write-one-to-set, HRM ch. 20 "Port x GPIO Data Set Register"), DIR
/// reads back DIR_SET's.
const PROG_MMR: &str =
    "w 2004001c/4=5a\nw 20040010/4=5a\nr 2004000c/4=5a\nr 20040018/4=5a\nw 20040014/4=a\n";

const SCRIPT: &str = "1ms key 3 down\n2ms ble connect 1\n3ms enc 0 1\n";

/// `IDLE` fed `SCRIPT`: no driver subscribes, so each event reaches its peer and is dropped
/// or answered there (`docs/devices/input_script.md`; the `ble connect` frame goes out on
/// UART1, whose RX DMA is off, so it is queued for UART1's `RBR`, `crate::uart` in devices).
const IDLE_MMR: &str = "psoc key dropped (not subscribed)\nuart1 peer no crc table\nuart1 peer frame 31 a7 +9\nuart1 rx 16 bytes to rbr\npsoc ctl dropped (not subscribed)\n";

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("emu-xy-run-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A program board in `d`: `prog.bin`, `names.tsv` naming `func`, `board.toml`.
fn board(d: &Path, prog: &[u8], extra: &str) -> PathBuf {
    std::fs::write(d.join("prog.bin"), prog).unwrap();
    std::fs::write(d.join("names.tsv"), "11a0001e\tfunc\n").unwrap();
    let p = d.join("board.toml");
    std::fs::write(
        &p,
        format!("[program]\nfile = \"prog.bin\"\n\n[names]\nfunctions = \"names.tsv\"\n{extra}"),
    )
    .unwrap();
    p
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn outputs(out: &Path) -> [String; 4] {
    ["mmr.log", "trace.log", "events.log", "end.json"].map(|n| read(&out.join(n)))
}

fn run(args: RunArgs) -> board::program::ProgramRun {
    match execute(&args).unwrap() {
        Outcome::Program(r) => r,
        o => panic!("not a program run: {o:?}"),
    }
}

#[test]
fn program_golden_on_both_tiers() {
    let d = dir("prog");
    let b = board(&d, &PROG, "");
    let mut first = None;
    for (k, tier) in [
        board::Tier::Interp,
        board::Tier::Translator,
        board::Tier::Interp,
    ]
    .into_iter()
    .enumerate()
    {
        let out = d.join(format!("out{k}"));
        let r = run(RunArgs {
            board: b.clone(),
            out: Some(out.clone()),
            tier: Some(tier),
            ..RunArgs::default()
        });
        assert_eq!(r.end, "halt Emulation");
        assert_eq!(r.instructions, Some(12));
        assert_eq!((r.mmr_lines, r.trace_entries, r.events), (5, 1, 0));
        // The PC the halt leaves: the instruction after EMUEXCPT (at 0x11a0_001c).
        assert_eq!(r.pc, 0x11a0_001e);
        let o = outputs(&out);
        assert_eq!(o[0], PROG_MMR, "mmr.log ({})", tier.name());
        assert_eq!(o[1], "func\t3\n", "trace.log ({})", tier.name());
        assert_eq!(o[2], "", "no events");
        // The tiers and a second run are byte-identical (determinism).
        match &first {
            None => first = Some(o),
            Some(f) => assert_eq!(&o, f, "{} differs from the first run", tier.name()),
        }
    }
}

#[test]
fn replay_injects_script_events() {
    let d = dir("replay");
    let b = board(&d, &IDLE, "\n[run]\nlimit_ns = 5_000_000\n");
    std::fs::write(d.join("ev.txt"), SCRIPT).unwrap();
    let out = d.join("out");
    let r = run(RunArgs {
        board: b.clone(),
        events: Some(d.join("ev.txt")),
        out: Some(out.clone()),
        ..RunArgs::default()
    });
    // IDLE skips time to each event; after the last nothing can happen.
    assert_eq!(r.end, "stuck");
    assert_eq!(r.time_ns, 3_000_000);
    assert_eq!(r.events, 3);
    let o = outputs(&out);
    assert_eq!(o[0], IDLE_MMR);
    // events.log is the script as run, in the script format, and parses back to it.
    let ev = devices::script::parse(SCRIPT).unwrap();
    assert_eq!(o[2], devices::script::format(&ev));
    assert_eq!(devices::script::parse(&o[2]).unwrap(), ev);
    // `run --scenario <script>` on the translator is the same run.
    let out2 = d.join("out2");
    run(RunArgs {
        board: b,
        scenario: Some(d.join("ev.txt")),
        out: Some(out2.clone()),
        tier: Some(board::Tier::Translator),
        ..RunArgs::default()
    });
    assert_eq!(outputs(&out2), o);
}

#[test]
fn limit_ends_a_run() {
    let d = dir("limit");
    let b = board(&d, &IDLE, "\n[run]\nlimit_ns = 2_000_000\n");
    std::fs::write(d.join("ev.txt"), SCRIPT).unwrap();
    let r = run(RunArgs {
        board: b,
        events: Some(d.join("ev.txt")),
        out: Some(d.join("out")),
        ..RunArgs::default()
    });
    assert_eq!(r.end, "limit");
    assert!(r.time_ns >= 2_000_000, "{}", r.time_ns);
}

#[test]
fn board_file_rejects_unknown_keys_and_bad_values() {
    let base = Path::new(".");
    for (text, want) in [
        ("[cpu]\ntire = \"interp\"\n", "[cpu] has no key `tire`"),
        ("[cpu]\ntier = \"jit\"\n", "jit"),
        ("[run]\nquantum_ns = 0\n", "quantum_ns"),
        ("[program]\nbase = 0x11a00000\n", "file"),
        ("[trace]\naudio = \"a.wav\"\n", "[trace] has no key `audio`"),
    ] {
        let e = board::BoardFile::parse(text, base).unwrap_err();
        assert!(e.contains(want), "{text:?}: {e}");
    }
    let f = board::BoardFile::parse(
        "[cpu]\ntier = \"translator\"\nhz = 400_000_000\n[run]\nquantum_ns = 5000\n[program]\nfile = \"p.bin\"\nentry = 0x11a00004\n[trace]\nfunctions = \"\"\n",
        base,
    )
    .unwrap();
    assert_eq!(f.cpu.tier, board::Tier::Translator);
    assert_eq!(f.cpu.hz, Some(400_000_000));
    assert_eq!(f.run.quantum_ns, Some(5000));
    let p = f.program.unwrap();
    assert_eq!(
        (p.base, p.entry),
        (board::program::DEFAULT_BASE, Some(0x11a0_0004))
    );
    assert_eq!(f.trace.functions, "");
    assert_eq!(f.trace.mmr, "mmr.log");
}

#[test]
fn refboot_scenario_is_accepted_on_both_tiers() {
    let d = dir("refboot");
    let b = board(&d, &PROG, "");
    // An empty run directory: both tiers have the step controller, so the run gets as far as
    // reading the scenario and fails there, not at the core probe.
    std::fs::create_dir_all(d.join("runs/x")).unwrap();
    for tier in [board::Tier::Interp, board::Tier::Translator] {
        assert!(has_step_controller(build_core(tier).as_mut()));
        let e = execute(&RunArgs {
            board: b.clone(),
            scenario: Some(d.join("runs/x")),
            out: Some(d.join("out")),
            tier: Some(tier),
            ..RunArgs::default()
        })
        .unwrap_err();
        assert_ne!(e, missing_step_controller(tier));
        assert!(!e.contains("core lacks step controller"), "{e}");
    }
}

#[test]
fn binary_run_and_replay() {
    let exe = env!("CARGO_BIN_EXE_emu-xy");
    let d = dir("bin");
    let b = board(&d, &PROG, "");
    let o = Command::new(exe)
        .args(["run", b.to_str().unwrap(), "--out"])
        .arg(d.join("out"))
        .args(["--core", "translator"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let s = String::from_utf8_lossy(&o.stdout);
    assert!(s.starts_with("end: halt Emulation;"), "{s}");
    assert_eq!(read(&d.join("out/mmr.log")), PROG_MMR);

    std::fs::write(d.join("ev.txt"), SCRIPT).unwrap();
    std::fs::create_dir_all(d.join("idle")).unwrap();
    let bi = board(&d.join("idle"), &IDLE, "");
    let o = Command::new(exe)
        .args(["replay", bi.to_str().unwrap()])
        .arg(d.join("ev.txt"))
        .arg("--out")
        .arg(d.join("rep"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(read(&d.join("rep/mmr.log")), IDLE_MMR);

    std::fs::create_dir_all(d.join("runs/x")).unwrap();
    let o = Command::new(exe)
        .args(["run", b.to_str().unwrap(), "--scenario"])
        .arg(d.join("runs/x"))
        .arg("--out")
        .arg(d.join("emu"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    let e = String::from_utf8_lossy(&o.stderr);
    assert!(!e.contains("core lacks step controller"), "{e}");

    let o = Command::new(exe)
        .args(["replay", b.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!o.status.success(), "replay needs its events");
}
