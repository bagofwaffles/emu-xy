//! The instruction history on the OS board (`--history`, `frontend::history`,
//! `docs/frontend.md` "History"). From reset, in 1 ms slices to 150 ms, three boards of one
//! board file side by side:
//!
//! 1. a plain board (`board_from_file`, no observers);
//! 2. the window's (`OsPlatform`) without the history: the same state, and its translators
//!    took the interpreter's loop no more often than the plain board's (the same path, so no
//!    slower);
//! 3. the window's with `set_history(1024)`: the same state (the interpreter's run is the
//!    translator's), every run of both cores in the interpreter, the history full; a step's
//!    instruction is the newest entry after it, and the debugger's view carries the last 32.
//!
//! The host time of each is printed (the history's cost). Needs `$OPXY_IMAGES` and the name
//! tables beside it; reports itself SKIPPED otherwise.

use board::os::{board_from_file, Observers, OsBoard};
use board::BoardFile;
use bus::CoreId;
use frontend::debug::{DebugView, MemAt, ViewRequest};
use frontend::os::OsPlatform;
use frontend::platform::Platform;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MS: u64 = 1_000_000;

fn board_file() -> Option<BoardFile> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    if !images.join("opxy_flash.bin").is_file() || !tools.join("names/functions.tsv").is_file() {
        return None;
    }
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    Some(BoardFile::parse(&text, &images).expect("board file"))
}

/// Each core's translator's (runs, runs in the interpreter).
fn runs(b: &mut OsBoard) -> [(u64, u64); 2] {
    [0, 1].map(|c| {
        let cpu = b.machine().cpu(CoreId(c));
        let inner = cpu
            .as_any()
            .downcast_ref::<rom::RomCore>()
            .map_or(cpu, |r| r.inner());
        let t = inner
            .as_any()
            .downcast_ref::<cpu_bf::translate::Translator>()
            .expect("a translator");
        (t.stats.runs, t.stats.runs_interp)
    })
}

#[test]
fn the_history_is_exact_and_off_costs_nothing() {
    let Some(file) = board_file() else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin and ../tools");
        return;
    };
    let core = || -> Box<dyn cpu_api::Cpu> { Box::new(cpu_bf::translate::Translator::new()) };
    let mut plain = board_from_file(&file, core(), core(), Observers::NONE).expect("board");
    let mut off = OsPlatform::new(&file).expect("board");
    let mut on = OsPlatform::new(&file).expect("board");
    on.set_history(1024);
    let mut host = [Duration::ZERO; 3];
    while on.guest_ns() < 150 * MS {
        let t = Instant::now();
        let now = plain.machine().now_ns();
        plain.run(now + MS, u64::MAX, |_| false);
        host[0] += t.elapsed();
        let t = Instant::now();
        off.step(MS).expect("slice");
        host[1] += t.elapsed();
        let t = Instant::now();
        on.step(MS).expect("slice");
        host[2] += t.elapsed();
        assert_eq!(plain.machine().now_ns(), on.guest_ns());
        assert_eq!(off.guest_ns(), on.guest_ns());
    }
    eprintln!(
        "150 ms from reset: plain board {:.2} s, window without the history {:.2} s, with it \
         {:.2} s ({:.1}x)",
        host[0].as_secs_f64(),
        host[1].as_secs_f64(),
        host[2].as_secs_f64(),
        host[2].as_secs_f64() / host[1].as_secs_f64()
    );
    let s = plain.state_bytes();
    assert!(off.board().state_bytes() == s, "without the history");
    assert!(
        on.board().state_bytes() == s,
        "with the history: the same guest"
    );
    let (p, f, o) = (runs(&mut plain), runs(off.board()), runs(on.board()));
    eprintln!("translator (runs, in the interpreter): plain {p:?}, off {f:?}, on {o:?}");
    assert_eq!(f, p, "off: the translator's path is the plain board's");
    for (runs, interp) in o {
        assert_eq!(runs, interp, "on: every run in the interpreter");
    }

    // exact: a step's instruction is the newest entry, the view carries the last 32
    let req = ViewRequest {
        mem_core: 0,
        mem: MemAt::Reg(14),
        mem_len: 16,
    };
    let mut v = DebugView::default();
    on.debug_view(&req, &mut v);
    assert_eq!(v.cores[0].history.len(), frontend::history::SHOWN);
    for _ in 0..5 {
        let pc = on.board().machine().cpu(CoreId(0)).regs().pc;
        assert_eq!(on.step_instruction(0), Ok(None));
        on.debug_view(&req, &mut v);
        let h = &v.cores[0].history;
        let (last, len) = *h.last().expect("history");
        assert_eq!(last, pc, "the stepped instruction");
        let now = v.cores[0].regs.pc;
        eprintln!("stepped {pc:08x} ({len} bytes) to {now:08x}");
    }
    let mut w = DebugView::default();
    off.debug_view(&req, &mut w);
    assert!(w.cores.iter().all(|c| c.history.is_empty()), "off: none");
}
