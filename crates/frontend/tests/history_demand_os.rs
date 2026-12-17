//! The history on demand on the OS board (`frontend::rewind`, `docs/frontend.md`
//! "History"): with `--rewind` and without `--history`, the debugger's History section at a
//! stop is a replay from the newest checkpoint with the interpreter's `insn` hook on for the
//! replay's last ops. Two engines run the same board from reset, in 1 ms slices with a key
//! press at 120 ms:
//!
//! - A: `--rewind` (checkpoints every 50 ms), no history while it runs;
//! - B: `--history 1024` (every instruction kept as it runs, the reference).
//!
//! At a pause (190 ms) and at a breakpoint stop (a pc the master was executing, set then), A's
//! view carries the same last 32 instructions of each core as B's, A's state is the state it
//! had before the capture (the board's state hash), and both boards are in the same state; three
//! steps after the stop extend A's history as B's. The capture's host time is printed. Needs
//! `$OPXY_IMAGES` and the name tables beside it; reports itself SKIPPED otherwise.

use board::BoardFile;
use frontend::debug::{DebugCommand, MemAt, ViewRequest};
use frontend::os::OsPlatform;
use frontend::platform::{Input, Platform};
use frontend::rewind::RewindConfig;
use frontend::runner::{Command, Engine, Published, RunConfig};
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

/// Each core's history in the published view.
fn histories(e: &mut Engine<OsPlatform>) -> (Vec<Vec<(u32, u8)>>, String) {
    let mut out = Published::default();
    e.publish(&mut out, None);
    let v = out.debug.expect("the view");
    (
        v.cores.iter().map(|c| c.history.clone()).collect(),
        out.status.message,
    )
}

#[test]
fn the_history_on_demand_is_the_history_kept_as_it_ran() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools);
    let plain = RunConfig {
        throttled: false,
        ..RunConfig::default()
    };
    let rewind = RunConfig {
        rewind: Some(RewindConfig {
            every_ns: 50 * MS,
            ..Default::default()
        }),
        ..plain.clone()
    };
    let mut a = Engine::new(OsPlatform::new(&file).expect("board"), rewind, None);
    let mut live = OsPlatform::new(&file).expect("board");
    live.set_history(1024);
    let mut b = Engine::new(live, plain, None);
    let view = ViewRequest {
        mem_core: 0,
        mem: MemAt::Reg(14),
        mem_len: 16,
    };
    for e in [&mut a, &mut b] {
        e.handle(Command::Debug(DebugCommand::View(Some(view))));
        let mut pressed = false;
        while e.status().guest_ns < 190 * MS {
            e.run_slice().expect("slice");
            if !pressed && e.status().guest_ns >= 120 * MS {
                pressed = true;
                for down in [true, false] {
                    e.handle(Command::Input(Input::Key { index: 0x21, down }));
                }
            }
        }
        e.handle(Command::SetPaused(true));
    }
    assert_eq!(a.status().guest_ns, b.status().guest_ns);
    let ha = hash(&mut a);
    assert_eq!(ha, hash(&mut b), "the same run");

    // 1. at a pause
    let t = std::time::Instant::now();
    let (got, msg) = histories(&mut a);
    let pause_s = t.elapsed().as_secs_f64();
    let (want, _) = histories(&mut b);
    assert!(msg.contains("history: 32 + 32 instructions"), "{msg}");
    assert_eq!(got, want, "{msg}");
    assert_eq!(hash(&mut a), ha, "the guest as it was");
    eprintln!("at the pause: {msg} (the publish {pause_s:.3} s)");
    // asked again at the same place: not replayed again
    let t = std::time::Instant::now();
    assert_eq!(histories(&mut a).0, want);
    assert!(t.elapsed().as_secs_f64() < pause_s / 2.0);

    // 2. at a breakpoint stop: a pc the master is executing
    let pc = a
        .platform()
        .machine()
        .expect("m")
        .cpu(bus::CoreId(0))
        .regs()
        .pc;
    for e in [&mut a, &mut b] {
        e.handle(Command::Debug(DebugCommand::Break { core: 0, addr: pc }));
    }
    // leaving the breakpoint just set at the master's pc takes more than its quantum, which
    // closes the log (`docs/frontend.md` "Rewind"): the next checkpoint is at the leave, and
    // a stop soon after has the instructions since then only, the newest of B's; on to a
    // stop with full rings
    let mut hits = 0;
    let (ha, got, msg, stop_s) = loop {
        hits += 1;
        assert!(hits <= 8, "a stop with full rings");
        for e in [&mut a, &mut b] {
            e.handle(Command::Debug(DebugCommand::Continue));
            e.run_slice().expect("slice");
            while e.status().hit.is_none() {
                assert!(
                    e.status().guest_ns < 400 * MS,
                    "the breakpoint is met again"
                );
                e.run_slice().expect("slice");
            }
        }
        assert_eq!(a.status().hit, Some((0, pc)));
        assert_eq!(
            a.platform().rewind_position(),
            b.platform().rewind_position()
        );
        let ha = hash(&mut a);
        assert_eq!(ha, hash(&mut b), "the same stop");
        let t = std::time::Instant::now();
        let (got, msg) = histories(&mut a);
        let took = t.elapsed().as_secs_f64();
        let (want, _) = histories(&mut b);
        assert_eq!(hash(&mut a), ha, "the guest as it was at the stop");
        eprintln!("hit {hits}: {msg} (the publish {took:.3} s)");
        if msg.contains("history: none here") {
            // the stop came in the slice that left the breakpoint
            assert!(got.iter().all(Vec::is_empty), "{msg}");
        }
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g[..], w[w.len() - g.len()..], "the newest of B's: {msg}");
        }
        if got.iter().all(|g| g.len() == 32) {
            break (ha, got, msg, took);
        }
    };
    let (want, _) = histories(&mut b);
    assert!(msg.contains("history: 32 + "), "{msg}");
    assert_eq!(got[0], want[0], "the master's: {msg}");
    assert_eq!(got, want, "both cores': {msg}");
    assert_eq!(hash(&mut a), ha, "the guest as it was at the stop");
    eprintln!(
        "at the breakpoint at {:.3} s: {msg} (the publish {stop_s:.3} s)",
        a.status().guest_ns as f64 / 1e9
    );

    // 3. steps from there: the captured history goes on
    for e in [&mut a, &mut b] {
        e.handle(Command::Debug(DebugCommand::Step { core: 0, count: 3 }));
    }
    let (got, msg) = histories(&mut a);
    let (want, _) = histories(&mut b);
    assert_eq!(got, want, "after three steps: {msg}");
    assert_eq!(hash(&mut a), hash(&mut b));

    // 4. running on drops it; a stop after a step's closed log has none to show
    a.handle(Command::Debug(DebugCommand::Continue));
    a.run_slice().expect("slice");
    a.handle(Command::SetPaused(true));
    a.handle(Command::Debug(DebugCommand::Step { core: 0, count: 1 }));
    let (got, msg) = histories(&mut a);
    assert!(got.iter().all(Vec::is_empty), "{msg}");
    assert!(msg.contains("history: none here"), "{msg}");
}
