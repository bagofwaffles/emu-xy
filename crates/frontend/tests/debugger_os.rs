//! The debugger on the OS board (`docs/frontend.md`, "The debugger"; the style of
//! `monitor_no_effect.rs`).
//!
//! 1. Breakpoints set but never hit leave the guest as it was: two boards of one board file run
//!    side by side in 1 ms slices, a plain one and the window's (`OsPlatform`) with a breakpoint
//!    on each core at an address outside the memory map (never executed) and the debugger's
//!    view read after every slice. They must end with the same machine snapshot, the same
//!    scheduling counters and the same LEDs. To `DEBUGGER_NOEFFECT_MS` of guest time (default
//!    200), or until both halt.
//! 2. A breakpoint is hit, stepped and left: on the window's board, at the master's pc as a
//!    slice left it (an address the guest is executing; nothing from the firmware is named), a
//!    run of slices stops there, a step runs, the next slice leaves it, and with the
//!    breakpoints deleted the run goes on.
//!
//! Needs `$OPXY_IMAGES` and the name tables beside it, as `monitor_no_effect.rs` does; reports
//! itself SKIPPED otherwise.

use board::os::{board_from_file, Observers};
use board::BoardFile;
use frontend::debug::{DebugView, MemAt, ViewRequest};
use frontend::os::OsPlatform;
use frontend::platform::Platform;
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

const SLICE_NS: u64 = 1_000_000;
/// Never executed: outside every region of the board's memory map (`bus::MemoryMap`), so no
/// instruction is fetched there.
const NOWHERE: u32 = 0x3000_0000;

#[test]
fn unused_breakpoints_change_nothing_and_a_used_one_stops_the_guest() {
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let until = std::env::var("DEBUGGER_NOEFFECT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(200)
        * 1_000_000;
    let file = board_file(&images, &tools);
    let core = || -> Box<dyn cpu_api::Cpu> { Box::new(cpu_bf::translate::Translator::new()) };
    let mut plain = board_from_file(&file, core(), core(), Observers::NONE).expect("board");
    let mut watched = OsPlatform::new(&file).expect("board");
    watched.set_breakpoints(0, &[NOWHERE]).expect("master");
    watched.set_breakpoints(1, &[NOWHERE + 2]).expect("slave");
    let req = ViewRequest {
        mem_core: 1,
        mem: MemAt::Reg(14),
        mem_len: 96,
    };
    let mut view = DebugView::default();
    while watched.guest_ns() < until {
        let t = plain.machine().now_ns();
        let end = plain.run(t + SLICE_NS, u64::MAX, |_| false);
        let step = watched.step(SLICE_NS);
        assert_eq!(watched.take_break(), None, "never hit");
        assert_eq!(plain.machine().now_ns(), watched.guest_ns(), "in step");
        let halted = matches!(end, board::os::End::Halt(..) | board::os::End::Stuck);
        assert_eq!(halted, step.is_err(), "{end:?} {step:?}");
        watched.debug_view(&req, &mut view);
        if halted {
            eprintln!("both halted at {} ns: {end:?}", watched.guest_ns());
            break;
        }
    }
    assert_eq!(view.cores.len(), 2);
    assert!(view.cores.iter().all(|c| !c.code.is_empty()), "code read");
    let snap = |b: &mut board::os::OsBoard| {
        let mut v = Vec::new();
        b.machine().snapshot(&mut v).expect("snapshot");
        v
    };
    let (a, b) = (snap(&mut plain), snap(watched.board()));
    assert_eq!(
        plain.machine().stats(),
        watched.board().machine().stats(),
        "scheduling counters"
    );
    assert_eq!(plain.io().leds(), watched.io().leds(), "LEDs");
    assert!(
        a == b,
        "machine snapshots differ ({} vs {} bytes)",
        a.len(),
        b.len()
    );
    eprintln!(
        "{} ms: same machine with breakpoints armed and never hit",
        watched.guest_ns() / 1_000_000
    );

    // 2: a breakpoint where the master is executing
    let mut hit = None;
    for _attempt in 0..5 {
        let pc = watched.board().machine().cpu(bus::CoreId(0)).regs().pc;
        watched.set_breakpoints(0, &[pc]).expect("armed");
        for _ in 0..300 {
            watched.step(SLICE_NS).expect("slice");
            if let Some(h) = watched.take_break() {
                hit = Some(h);
                break;
            }
        }
        if hit.is_some() {
            break;
        }
    }
    let (core, pc) = hit.expect("a breakpoint at a pc the master ran is hit within 1.5 s");
    assert_eq!(core, 0);
    let regs = |w: &mut OsPlatform| w.board().machine().cpu(bus::CoreId(0)).regs().clone();
    assert_eq!(regs(&mut watched).pc, pc, "stopped before it");
    let t = watched.guest_ns();
    // a step from there executes it
    assert_eq!(watched.step_instruction(0), Ok(None));
    let after = regs(&mut watched).pc;
    eprintln!("hit {pc:08x} at {t} ns, stepped to {after:08x}");
    // the next slices leave it (and may stop there again, which a resume leaves again)
    for _ in 0..20 {
        watched.step(SLICE_NS).expect("slice");
        let _ = watched.take_break();
    }
    assert!(watched.guest_ns() > t);
    watched.set_breakpoints(0, &[]).expect("deleted");
    let t = watched.guest_ns();
    for _ in 0..20 {
        watched.step(SLICE_NS).expect("slice");
        assert_eq!(watched.take_break(), None);
    }
    assert!(watched.guest_ns() >= t + 20 * SLICE_NS - SLICE_NS);
}

/// 3. Watchpoints set and never touched (both cores, reads and writes, at an address
///    outside the memory map) leave the guest as it was: the window's board, whose translators
///    then run in their interpreters, against a plain one, the same snapshot, counters and LEDs
///    to `DEBUGGER_NOEFFECT_MS` (default 200). The host time of both is printed: what watching
///    costs. Then a write watchpoint on the 64 bytes below the master's stack pointer is hit
///    within a few slices, the stop naming the master and an address in that range, and the run
///    goes on once it is deleted.
#[test]
fn unused_watchpoints_change_nothing_and_a_used_one_stops_the_guest() {
    use frontend::debug::WatchPoint;
    use std::time::Instant;
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let until = std::env::var("DEBUGGER_NOEFFECT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(200)
        * 1_000_000;
    let file = board_file(&images, &tools);
    let core = || -> Box<dyn cpu_api::Cpu> { Box::new(cpu_bf::translate::Translator::new()) };
    let mut plain = board_from_file(&file, core(), core(), Observers::NONE).expect("board");
    let mut watched = OsPlatform::new(&file).expect("board");
    let wp = |core| WatchPoint {
        core,
        addr: NOWHERE,
        len: 16,
        load: true,
        store: true,
    };
    watched.set_watchpoints(0, &[wp(0)]).expect("master");
    watched.set_watchpoints(1, &[wp(1)]).expect("slave");
    let (mut t_plain, mut t_watched) = (0f64, 0f64);
    while watched.guest_ns() < until {
        let t = plain.machine().now_ns();
        let h = Instant::now();
        let end = plain.run(t + SLICE_NS, u64::MAX, |_| false);
        t_plain += h.elapsed().as_secs_f64();
        let h = Instant::now();
        let step = watched.step(SLICE_NS);
        t_watched += h.elapsed().as_secs_f64();
        assert_eq!(watched.take_watch(), None, "never hit");
        assert_eq!(plain.machine().now_ns(), watched.guest_ns(), "in step");
        let halted = matches!(end, board::os::End::Halt(..) | board::os::End::Stuck);
        assert_eq!(halted, step.is_err(), "{end:?} {step:?}");
        if halted {
            break;
        }
    }
    let snap = |b: &mut board::os::OsBoard| {
        let mut v = Vec::new();
        b.machine().snapshot(&mut v).expect("snapshot");
        v
    };
    let (a, b) = (snap(&mut plain), snap(watched.board()));
    assert_eq!(
        plain.machine().stats(),
        watched.board().machine().stats(),
        "scheduling counters"
    );
    assert_eq!(plain.io().leds(), watched.io().leds(), "LEDs");
    assert!(a == b, "machine snapshots differ");
    eprintln!(
        "{} ms: same machine with watchpoints armed and never hit; host {:.2} s plain \
         (translator), {:.2} s watched (interpreter), {:.1}x",
        watched.guest_ns() / 1_000_000,
        t_plain,
        t_watched,
        t_watched / t_plain.max(1e-9)
    );

    // a write watchpoint under the master's stack pointer
    let sp = watched.board().machine().cpu(bus::CoreId(0)).regs().sp;
    let w = WatchPoint {
        core: 0,
        addr: sp - 64,
        len: 64,
        load: false,
        store: true,
    };
    watched.set_watchpoints(0, &[w]).expect("armed");
    let mut hit = None;
    for _ in 0..300 {
        watched.step(SLICE_NS).expect("slice");
        if let Some(h) = watched.take_watch() {
            hit = Some(h);
            break;
        }
    }
    let h = hit.expect("a store under the master's stack pointer within 300 ms");
    assert_eq!(h.core, 0);
    assert!(h.store && (w.addr..w.addr + 64).contains(&h.addr), "{h:?}");
    let at = watched.board().machine().cpu(bus::CoreId(0)).regs().pc;
    assert_eq!(at, h.at, "the core stands after the access");
    eprintln!(
        "watch hit: {:08x} wrote {:08x} ({:?} -> {:#x}), now at {:08x}",
        h.pc, h.addr, h.old, h.value, h.at
    );
    watched.set_watchpoints(0, &[]).expect("deleted");
    let t = watched.guest_ns();
    for _ in 0..20 {
        watched.step(SLICE_NS).expect("slice");
        assert_eq!(watched.take_watch(), None);
    }
    assert!(watched.guest_ns() >= t + 20 * SLICE_NS - SLICE_NS);

    // a watch added at runtime (`watch NAME CORE LOC WIDTH`) is in the Watches section, read
    // from the bus's copy of RAM; replaced by name, removed by name
    use frontend::metrics::{Metrics, Watch};
    let w = |width| Watch {
        name: "stacktop".into(),
        core: 0,
        addr: h.addr,
        width,
    };
    watched.add_watch(w(4)).expect("added");
    watched.add_watch(w(2)).expect("replaced");
    let mut m = Metrics::default();
    watched.metrics(&mut m);
    let mine: Vec<_> = m.watches.iter().filter(|x| x.0 == "stacktop").collect();
    assert_eq!(mine.len(), 1, "{:?}", m.watches);
    assert_eq!(
        mine[0].1.split(' ').next().map(str::len),
        Some(4),
        "2 bytes: 4 digits"
    );
    assert!(watched.add_watch(Watch { width: 3, ..w(4) }).is_err());
    watched.remove_watch("stacktop").expect("removed");
    assert!(watched.remove_watch("stacktop").is_err());
    watched.metrics(&mut m);
    assert!(m.watches.iter().all(|x| x.0 != "stacktop"));
}

/// A reload on the OS board: the window's loop (`runner::Driver`) runs the board 100 ms
/// with a never-hit breakpoint on each core, reloads (a new board from the board file, booted
/// from reset) and runs 100 ms again: the breakpoints are armed on the new board, and its
/// machine is a fresh board's after 100 ms (snapshot and scheduling counters), so a reload is a
/// clean boot.
#[test]
fn a_reload_is_a_clean_boot_with_the_breakpoints_kept() {
    use frontend::runner::{Command, Driver, Engine, Published, RunConfig, Start};
    use std::sync::{mpsc::channel, Arc, Mutex};
    let Some((images, tools)) = inputs() else {
        eprintln!(
            "SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr and ../tools"
        );
        return;
    };
    let file = board_file(&images, &tools);
    let cfg = RunConfig {
        throttled: false,
        ..RunConfig::default()
    };
    let (tx, rx) = channel();
    let f = file.clone();
    let build = move |_: Start| OsPlatform::new(&f);
    let first = build(Start::First).expect("board");
    let eng = Engine::new(first, cfg.clone(), None);
    let shared = Arc::new(Mutex::new(Published::default()));
    let mut d = Driver::new(eng, rx, shared, None).with_builder(Box::new(build));
    use frontend::debug::DebugCommand as D;
    for (core, addr) in [(0, NOWHERE), (1, NOWHERE + 2)] {
        tx.send(Command::Debug(D::Break { core, addr })).unwrap();
    }
    // a watch added from the debugger, added again to the new board
    tx.send(Command::Debug(D::AddWatch {
        name: "w".into(),
        core: 0,
        addr: 0x1180_0000,
        width: 4,
    }))
    .unwrap();
    let run = |d: &mut Driver<OsPlatform>, ms: u64| {
        let until = d.engine().status().guest_ns + ms * 1_000_000;
        while d.engine().status().guest_ns < until {
            assert!(d.tick());
            assert!(!d.engine().status().paused, "never hit");
        }
    };
    run(&mut d, 100);
    assert_eq!(d.engine().status().breaks.len(), 2);
    d.reload();
    assert_eq!(d.engine().status().guest_ns, 0, "from reset");
    let msg = &d.engine().status().message;
    assert!(
        msg.starts_with("reloaded") && !msg.contains("re-arming"),
        "{msg}"
    );
    run(&mut d, 100);
    let mut fresh = OsPlatform::new(&file).expect("board");
    while fresh.guest_ns() < d.engine().status().guest_ns {
        fresh.step(SLICE_NS).expect("step");
    }
    let snap = |p: &mut OsPlatform| {
        let mut v = Vec::new();
        p.board().machine().snapshot(&mut v).expect("snapshot");
        v
    };
    // the reloaded board, read through the engine
    let reloaded = d.engine().platform();
    let m = reloaded.machine().expect("machine");
    assert_eq!(
        m.stats(),
        fresh.board().machine().stats(),
        "scheduling counters"
    );
    let mut v = Vec::new();
    m.snapshot(&mut v).expect("snapshot");
    assert!(
        v == snap(&mut fresh),
        "the reloaded board differs from a fresh one"
    );
    for (c, a) in [(0u8, NOWHERE), (1, NOWHERE + 2)] {
        assert!(
            m.cpu(bus::CoreId(c))
                .traps(cpu_api::TrapSlot::Debug)
                .contains(a),
            "core {c}'s breakpoint armed on the new board"
        );
    }
}
