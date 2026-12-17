//! What the rewind ring costs on a board file (`docs/frontend.md`, "Rewind"): boots it as the
//! window does (1 ms slices; `--restore FILE` starts from a board snapshot instead), runs to
//! `MS`, then takes checkpoints every 500 ms of guest time for `--secs S` seconds (default 5),
//! timing each and its size (all, and what it does not share with the one before), then
//! restores the first and replays to the end, checking the state is the one the run reached,
//! and prints the host time of the same guest seconds without checkpoints. With `--history N`
//! it runs the same seconds once more with the instruction history on (`--history`). With
//! `--demand N` it then runs a fresh board through the window's engine with `--rewind` (the
//! default ring), pauses N times at different distances after a checkpoint and times the
//! history on demand at each (the debugger's view asked for, as with the debugger open).
//!
//! `cargo run --release -p frontend --example rewind_cost -- BOARD.toml [MS] [--restore FILE]
//! [--secs S] [--history N] [--demand N]`

use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::{Platform, Saved};
use std::time::{Duration, Instant};

const SLICE: u64 = 1_000_000;
const EVERY: u64 = 500_000_000;

fn run(p: &mut OsPlatform, until: u64) {
    while p.guest_ns() < until {
        p.step(SLICE).expect("step");
        let mut a = Vec::new();
        p.pull_audio(&mut a);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let board = args.first().expect("usage: rewind_cost BOARD.toml [MS]");
    let ms: u64 = args
        .get(1)
        .filter(|a| !a.starts_with("--"))
        .map_or(4000, |s| s.parse().expect("MS"));
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .map(|i| args[i + 1].clone())
    };
    let secs: u64 = opt("--secs").map_or(5, |s| s.parse().expect("--secs"));
    let mut file = load_board_file(board.as_ref()).expect("board file");
    if let Some(r) = opt("--restore") {
        file.os.as_mut().expect("os").restore = Some(r.into());
    }
    let mut p = OsPlatform::new(&file).expect("board");
    let t0 = Instant::now();
    run(&mut p, ms * 1_000_000);
    println!(
        "ran to {} ms in {:.2} s",
        p.guest_ns() / 1_000_000,
        t0.elapsed().as_secs_f64()
    );
    let start = p.guest_ns();
    let end = start + secs * 1_000_000_000;
    let first = p.rewind_save(None).expect("save");
    let t = Instant::now();
    run(&mut p, end);
    println!(
        "{secs} s of guest, plain (compiling): {:.2} s",
        t.elapsed().as_secs_f64()
    );
    let at_end = p.board().state_hash();
    let t = Instant::now();
    p.rewind_load(&first).expect("load");
    println!("restore {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let t = Instant::now();
    run(&mut p, end);
    let plain = t.elapsed();
    let same = |p: &mut OsPlatform| {
        if p.board().state_hash() == at_end {
            "the same state"
        } else {
            "a DIFFERENT state"
        }
    };
    println!(
        "{secs} s of guest again from the restore, plain: {:.2} s, {}",
        plain.as_secs_f64(),
        same(&mut p)
    );
    p.rewind_load(&first).expect("load");
    let mut ring: Vec<Saved> = Vec::new();
    let mut saving = Duration::ZERO;
    let t0 = Instant::now();
    while p.guest_ns() < end {
        let t = Instant::now();
        let s = p.rewind_save(ring.last()).expect("save");
        let d = t.elapsed();
        saving += d;
        println!(
            "checkpoint at {:.3} s: {:.1} ms, {:.1} MB, {:.2} MB new",
            s.guest_ns as f64 / 1e9,
            d.as_secs_f64() * 1e3,
            s.bytes as f64 / 1e6,
            s.new_bytes as f64 / 1e6
        );
        ring.push(s);
        let next = (p.guest_ns() + EVERY).min(end);
        run(&mut p, next);
    }
    let with = t0.elapsed();
    let total: usize = ring[0].bytes + ring[1..].iter().map(|s| s.new_bytes).sum::<usize>();
    println!(
        "{secs} s of guest with a checkpoint every 500 ms: {:.2} s ({:.3} s of it in checkpoints, \
         {:.1} % of the plain run), {}; the ring holds {:.1} MB",
        with.as_secs_f64(),
        saving.as_secs_f64(),
        100.0 * saving.as_secs_f64() / plain.as_secs_f64(),
        same(&mut p),
        total as f64 / 1e6
    );
    if let Some(n) = opt("--history") {
        p.rewind_load(&first).expect("load");
        p.set_history(n.parse().expect("--history N"));
        let t = Instant::now();
        run(&mut p, end);
        let on = t.elapsed();
        println!(
            "{secs} s of guest again with --history {n}: {:.2} s ({:.1}x the plain run), {}",
            on.as_secs_f64(),
            on.as_secs_f64() / plain.as_secs_f64(),
            same(&mut p)
        );
    }
    if let Some(n) = opt("--demand") {
        demand(&file, ms, n.parse().expect("--demand N"));
    }
}

/// The history on demand at `n` pauses after `ms`, 0.37 s of guest time apart (so at
/// different distances after the checkpoints, 0.5 s apart).
fn demand(file: &board::BoardFile, ms: u64, n: usize) {
    use frontend::debug::{DebugCommand, MemAt, ViewRequest};
    use frontend::runner::{Command, Engine, Published, RunConfig};
    let cfg = RunConfig {
        throttled: false,
        rewind: Some(Default::default()),
        ..RunConfig::default()
    };
    let mut e = Engine::new(OsPlatform::new(file).expect("board"), cfg, None);
    while e.status().guest_ns < ms * 1_000_000 {
        e.run_slice().expect("slice");
    }
    let view = ViewRequest {
        mem_core: 0,
        mem: MemAt::Reg(14),
        mem_len: 16,
    };
    e.handle(Command::Debug(DebugCommand::View(Some(view))));
    let mut out = Published::default();
    let mut times = Vec::new();
    for k in 0..n {
        let until = e.status().guest_ns + 370_000_000;
        e.handle(Command::SetPaused(false));
        while e.status().guest_ns < until {
            e.run_slice().expect("slice");
        }
        e.handle(Command::SetPaused(true));
        let before = e.platform_mut().board().state_hash();
        let t = Instant::now();
        e.publish(&mut out, None);
        let d = t.elapsed();
        let same = e.platform_mut().board().state_hash() == before;
        times.push(d.as_secs_f64());
        println!(
            "pause {k} at {:.3} s: {:.0} ms, {}; {}",
            e.status().guest_ns as f64 / 1e9,
            d.as_secs_f64() * 1e3,
            if same {
                "the same state"
            } else {
                "a DIFFERENT state"
            },
            out.status.message
        );
    }
    times.sort_by(f64::total_cmp);
    if let (Some(lo), Some(hi)) = (times.first(), times.last()) {
        println!(
            "history on demand: {n} pauses, {:.0} to {:.0} ms, median {:.0} ms",
            lo * 1e3,
            hi * 1e3,
            times[times.len() / 2] * 1e3
        );
    }
}
