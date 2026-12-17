//! Rewind on the OS board (`frontend::rewind`, `docs/frontend.md` "Rewind"), through the
//! window's engine, from reset, with checkpoints every 80 ms:
//!
//! 1. Determinism: run to 300 ms with key presses at 170 and 190 ms and note the board's state
//!    hash (`OsBoard::state_hash`, everything that decides its future) at 200 and 300 ms; rewind
//!    100 ms: the guest lands at 200 ms (replayed from the checkpoint at 160 ms, the presses
//!    with it) in the same state, and the run from there reaches 300 ms in the same state.
//! 2. Reverse-continue: at 300 ms a breakpoint is set at a pc the master was seen executing
//!    (none was armed in the run); `rc` lands at the last time it was reached before now, and
//!    with the breakpoint deleted the run from there reaches 300 ms in the same state: the
//!    replays' stops left the guest on the path of the run without them.
//!
//! Needs `$OPXY_IMAGES` and the name tables beside it, as `debugger_os.rs` does; reports itself
//! SKIPPED otherwise.

use board::BoardFile;
use frontend::debug::DebugCommand;
use frontend::os::OsPlatform;
use frontend::platform::{Input, Platform};
use frontend::rewind::RewindConfig;
use frontend::runner::{Command, Engine, RunConfig};
use std::path::{Path, PathBuf};

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    ok.then_some((images, tools))
}

fn board_file(images: &Path, tools: &Path) -> BoardFile {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    BoardFile::parse(&text, images).expect("board file")
}

const MS: u64 = 1_000_000;

fn hash(e: &mut Engine<OsPlatform>) -> u64 {
    e.platform_mut().board().state_hash()
}

#[test]
fn rewind_and_reverse_continue_on_the_os_board() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools);
    let cfg = RunConfig {
        throttled: false,
        rewind: Some(RewindConfig {
            every_ns: 80 * MS,
            ..Default::default()
        }),
        ..RunConfig::default()
    };
    let mut e = Engine::new(OsPlatform::new(&file).expect("board"), cfg, None);
    let t0 = std::time::Instant::now();
    // slices end at the first quantum end at or after their limit, not on whole ms
    let (mut t200, mut at200, mut pressed) = (0, 0, 0);
    let mut last_limit = 0;
    while e.status().guest_ns < 300 * MS {
        last_limit = e.status().guest_ns + MS;
        e.run_slice().expect("slice");
        let now = e.status().guest_ns;
        if (pressed == 0 && now >= 170 * MS) || (pressed == 1 && now >= 190 * MS) {
            pressed += 1;
            for down in [true, false] {
                e.handle(Command::Input(Input::Key { index: 0x21, down }));
            }
        }
        if t200 == 0 && now >= 200 * MS {
            (t200, at200) = (now, hash(&mut e));
        }
    }
    let end = e.status().guest_ns;
    let at_end = hash(&mut e);
    let run_s = t0.elapsed().as_secs_f64();

    // 1. back to the slice boundary at 200 ms
    let t = std::time::Instant::now();
    let ms = (end - t200) / MS;
    e.handle(Command::Debug(DebugCommand::Rewind { ms }));
    let rew_s = t.elapsed().as_secs_f64();
    let msg = e.status().message.clone();
    assert_eq!(e.status().guest_ns, t200, "{msg}");
    assert!(e.status().paused, "{msg}");
    assert_eq!(hash(&mut e), at200, "the state at 200 ms again: {msg}");
    e.handle(Command::Debug(DebugCommand::Continue));
    while e.status().guest_ns < end {
        e.run_slice().expect("slice");
    }
    assert_eq!(e.status().guest_ns, end);
    assert_eq!(hash(&mut e), at_end, "the run from there is the run it was");
    eprintln!("ran {end} ns in {run_s:.2} s; {msg} (the call {rew_s:.2} s)");

    // 2. a breakpoint where the master is, never armed in the run
    let pc = e
        .platform()
        .machine()
        .expect("m")
        .cpu(bus::CoreId(0))
        .regs()
        .pc;
    e.handle(Command::Debug(DebugCommand::Break { core: 0, addr: pc }));
    let before = e.platform().rewind_position();
    let t = std::time::Instant::now();
    e.handle(Command::Debug(DebugCommand::ReverseContinue));
    let rc_s = t.elapsed().as_secs_f64();
    let st = e.status().clone();
    assert!(
        st.message.starts_with("reverse-continue: breakpoint"),
        "{}",
        st.message
    );
    assert_eq!(st.hit, Some((0, pc)));
    let regs = e
        .platform()
        .machine()
        .expect("m")
        .cpu(bus::CoreId(0))
        .regs()
        .clone();
    assert_eq!(regs.pc, pc, "stopped before it");
    assert!(e.platform().rewind_position() < before);
    eprintln!("{} (the call {rc_s:.2} s)", st.message);
    // three hits further back: each replay runs through the stops between its checkpoint and
    // there, which must leave the guest as it was
    for _ in 0..3 {
        let p = e.platform().rewind_position();
        e.handle(Command::Debug(DebugCommand::ReverseContinue));
        assert!(e.platform().rewind_position() < p, "{}", e.status().message);
        assert_eq!(e.status().hit, Some((0, pc)), "{}", e.status().message);
    }
    eprintln!("{}", e.status().message);
    // a step and a reverse step: the state before the step, the guest still on the run's path
    let before = hash(&mut e);
    e.handle(Command::Debug(DebugCommand::Step { core: 0, count: 3 }));
    assert_ne!(hash(&mut e), before);
    for _ in 0..3 {
        let t = std::time::Instant::now();
        e.handle(Command::Debug(DebugCommand::ReverseStep { core: 0 }));
        let msg = e.status().message.clone();
        assert!(msg.starts_with("reverse-step"), "{msg}");
        eprintln!("{msg} (the call {:.2} s)", t.elapsed().as_secs_f64());
    }
    assert_eq!(hash(&mut e), before, "three steps forward, three back");
    e.handle(Command::Debug(DebugCommand::ClearBreaks));
    e.handle(Command::Debug(DebugCommand::Continue));
    // on to the run's end by the same limit as its last slice
    let now = e.platform().guest_ns();
    e.platform_mut().step(last_limit - now).expect("step");
    assert_eq!(e.platform().guest_ns(), end);
    assert_eq!(
        hash(&mut e),
        at_end,
        "from the reverse-continue's stop the guest is on the run's path"
    );
}

/// Checkpoints change nothing: the window's engine with `--rewind` (a checkpoint every 50 ms)
/// and a plain board, both in 1 ms slices to 200 ms, end with the same machine snapshot and
/// scheduling counters.
#[test]
fn checkpoints_leave_the_run_as_it_was() {
    let Some((images, tools)) = inputs() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES");
        return;
    };
    let file = board_file(&images, &tools);
    let core = || -> Box<dyn cpu_api::Cpu> { Box::new(cpu_bf::translate::Translator::new()) };
    let mut plain =
        board::os::board_from_file(&file, core(), core(), board::os::Observers::NONE).unwrap();
    let cfg = RunConfig {
        throttled: false,
        rewind: Some(RewindConfig {
            every_ns: 50 * MS,
            ..Default::default()
        }),
        ..RunConfig::default()
    };
    let mut e = Engine::new(OsPlatform::new(&file).expect("board"), cfg, None);
    while e.status().guest_ns < 200 * MS {
        let t = plain.machine().now_ns();
        plain.run(t + MS, u64::MAX, |_| false);
        e.run_slice().expect("slice");
        assert_eq!(plain.machine().now_ns(), e.status().guest_ns);
    }
    let r = e.rewind().expect("on");
    assert_eq!(r.taken, 4, "checkpoints at 0, 50, 100 and 150 ms");
    assert_eq!(
        plain.machine().stats(),
        e.platform_mut().board().machine().stats()
    );
    assert!(plain.state_bytes() == e.platform_mut().board().state_bytes());
}
