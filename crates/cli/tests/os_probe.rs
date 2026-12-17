//! A debugging probe for `[os]` boards, not a check: restore or boot the board file
//! `PROBE_TOML`, send the keys `PROBE_KEYS`, run to each time in `PROBE_MS` and print lines
//! starting `PROBE` (the frames and DAC peak since the last stop, and memory dumps).
//!
//! - `PROBE_KEYS="ms:key:d|u ..."`: key `key` (PSoC index, decimal or `0x`) down or up at `ms`;
//! - `PROBE_MS="ms ..."`: the stops;
//! - `PROBE_ADDR="m|s:ADDR[,OFF]*:LEN ..."`: dump `LEN` bytes on the master or slave at each
//!   stop; each `,OFF` dereferences the current address and adds `OFF`;
//! - `PROBE_FIND="m|s:START:LEN:VALUE ..."`: print up to 16 word-aligned addresses in
//!   `START..START+LEN` holding the 32-bit `VALUE` at each stop;
//! - `PROBE_MS` stops may be fractional (`6150.2`);
//! - `PROBE_POOL=1`: list the slave's used voice-pool slots (`voice_pool` 0x84c583b8, 128 x
//!   0x230).
//! - `PROBE_BREAK="PC ..."` with `PROBE_BREAK_MS="from to"`: between those times, stop the slave
//!   before each listed PC (a step controller, so the slave is interpreted in that window), print
//!   R0-R3, SP and RETS, and dump `PROBE_BDUMP="REG[,OFF]*:LEN ..."` (REG is r0-r7, p0-p5 or sp
//!   plus an offset `+OFF`; each `,OFF` dereferences and adds as in `PROBE_ADDR`); at most
//!   `PROBE_BREAK_MAX` (default 40) stops.
//!
//! `cargo test --release -p cli --test os_probe -- --ignored --nocapture | grep PROBE`
//! Without `PROBE_TOML` it reports SKIPPED.
use board::os::{board_from_file, Observers, OsBoard, MASTER, SLAVE};
use board::BoardFile;
use cli::run::build_core;
use cpu_api::{Bus, StepAction, StepController, StepInfo, StepKind, Width};
use devices::script::Input;

struct Brk(Vec<u32>);
impl StepController for Brk {
    fn before(&mut self, s: &StepInfo) -> StepAction {
        StepAction {
            stop: s.kind != StepKind::Resumed && self.0.contains(&s.pc),
            cycles: None,
        }
    }
}

fn reg(r: &cpu_api::Regs, name: &str) -> u32 {
    let (n, off) = match name.split_once('+') {
        Some((n, o)) => (n, num(o)),
        None => (name, 0),
    };
    let v = match n {
        "sp" => r.sp,
        "fp" => r.fp,
        _ if n.starts_with('r') => r.r[n[1..].parse::<usize>().unwrap()],
        _ => r.p[n[1..].parse::<usize>().unwrap()],
    };
    v.wrapping_add(off)
}

fn dump(b: &mut OsBoard, s: bool, label: &str, mut addr: u32, derefs: &[&str], len: u32) {
    for off in derefs {
        addr = rd(b, s, addr).wrapping_add(num(off));
    }
    let mut line = format!("PROBE {label} @{addr:08x}:");
    for i in (0..len).step_by(4) {
        line += &format!(" {:08x}", rd(b, s, addr + i));
    }
    println!("{line}");
}

/// Run to `t`, stopping at the slave breakpoints of `PROBE_BREAK` (when armed).
fn run_breaking(b: &mut OsBoard, t: u64, hits: &mut u32) -> board::os::End {
    let bdump = std::env::var("PROBE_BDUMP").unwrap_or_default();
    let max = std::env::var("PROBE_BREAK_MAX").map_or(40, |v| num(&v));
    loop {
        let end = b.run(t, 100_000_000_000, |_| false);
        let board::os::End::Halt(1, ref what) = end else {
            return end;
        };
        if !what.starts_with("breakpoint") {
            return end;
        }
        let r = b.machine().cpu(SLAVE).regs().clone();
        let now = b.machine().now_ns();
        println!(
            "PROBE brk t={now} {what} r={:08x?} p={:08x?} sp={:08x} rets={:08x} reti={:08x} \
             lc={:x?} lt={:08x?} lb={:08x?}",
            r.r, r.p, r.sp, r.rets, r.reti, r.lc, r.lt, r.lb
        );
        for spec in bdump.split_whitespace() {
            let f: Vec<&str> = spec.split(':').collect();
            let mut parts = f[0].split(',');
            let base = reg(&r, parts.next().unwrap());
            let derefs: Vec<&str> = parts.collect();
            dump(b, true, spec, base, &derefs, num(f[1]));
        }
        *hits += 1;
        if *hits >= max {
            b.machine().cpu_mut(SLAVE).set_step_controller(None);
        }
    }
}

fn rd(b: &mut OsBoard, s: bool, a: u32) -> u32 {
    let id = if s { SLAVE } else { MASTER };
    b.machine().with_bus(id, |bus| {
        bus.read(a, Width::B4).unwrap_or(0xdead_dead) as u32
    })
}

fn num(s: &str) -> u32 {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x") {
        u32::from_str_radix(h, 16).unwrap()
    } else if let Some(h) = s.strip_prefix("-0x") {
        0u32.wrapping_sub(u32::from_str_radix(h, 16).unwrap())
    } else {
        s.parse().unwrap()
    }
}

#[test]
#[ignore = "a debugging probe driven by PROBE_* variables"]
fn probe() {
    let Some(p) = std::env::var_os("PROBE_TOML") else {
        eprintln!("SKIPPED: set PROBE_TOML (a debugging probe, see the module doc)");
        return;
    };
    let p = std::path::PathBuf::from(p);
    let text = std::fs::read_to_string(&p).unwrap();
    let file = BoardFile::parse(&text, p.parent().unwrap()).unwrap();
    let mut b = board_from_file(
        &file,
        build_core(file.cpu.tier),
        build_core(file.cpu.tier),
        Observers::REPORT,
    )
    .unwrap();
    let io = b.io();
    for k in std::env::var("PROBE_KEYS")
        .unwrap_or_default()
        .split_whitespace()
    {
        let f: Vec<&str> = k.split(':').collect();
        let t = f[0].parse::<u64>().unwrap() * 1_000_000;
        b.send(
            t,
            Input::Key {
                index: num(f[1]) as u8,
                down: f[2] == "d",
            },
        );
    }
    let addrs = std::env::var("PROBE_ADDR").unwrap_or_default();
    let brk: Vec<u32> = std::env::var("PROBE_BREAK")
        .unwrap_or_default()
        .split_whitespace()
        .map(num)
        .collect();
    let window: Vec<u64> = std::env::var("PROBE_BREAK_MS")
        .unwrap_or_default()
        .split_whitespace()
        .map(|v| v.parse::<u64>().unwrap() * 1_000_000)
        .collect();
    let mut hits = 0;
    // PROBE_MS stops may be fractional (ms); the breakpoint window's ends are stops too.
    let mut stops: Vec<u64> = std::env::var("PROBE_MS")
        .unwrap()
        .split_whitespace()
        .map(|v| (v.parse::<f64>().unwrap() * 1e6).round() as u64)
        .collect();
    if !brk.is_empty() {
        stops.extend(window.iter().copied());
        stops.sort_unstable();
        stops.dedup();
    }
    for t in stops {
        let ms = t as f64 / 1e6;
        let end = run_breaking(&mut b, t, &mut hits);
        if !brk.is_empty() && Some(&t) == window.first() {
            b.machine()
                .cpu_mut(SLAVE)
                .set_step_controller(Some(Box::new(Brk(brk.clone()))));
        }
        if !brk.is_empty() && Some(&t) == window.get(1) {
            b.machine().cpu_mut(SLAVE).set_step_controller(None);
        }
        let a = io.take_audio();
        let peak = a.levels().iter().map(|l| l.peak).max().unwrap_or(0);
        println!(
            "PROBE t={ms} end={end:?} frames={} peak={peak:#x}",
            a.frames()
        );
        for spec in addrs.split_whitespace() {
            let f: Vec<&str> = spec.split(':').collect();
            let s = f[0] == "s";
            let mut parts = f[1].split(',');
            let addr = num(parts.next().unwrap());
            let derefs: Vec<&str> = parts.collect();
            dump(&mut b, s, spec, addr, &derefs, num(f[2]));
        }
        for spec in std::env::var("PROBE_FIND")
            .unwrap_or_default()
            .split_whitespace()
        {
            let f: Vec<&str> = spec.split(':').collect();
            let s = f[0] == "s";
            let (start, len, value) = (num(f[1]), num(f[2]), num(f[3]));
            let mut hits = Vec::new();
            let mut a = start;
            while a < start.wrapping_add(len) && hits.len() < 16 {
                if rd(&mut b, s, a) == value {
                    hits.push(format!("{a:08x}"));
                }
                a += 4;
            }
            println!("PROBE find {spec}: {}", hits.join(" "));
        }
        if std::env::var_os("PROBE_POOL").is_some() {
            for slot in 0..128u32 {
                let v = 0x84c5_83b8 + slot * 0x230;
                let w: Vec<u32> = (0..8).map(|i| rd(&mut b, true, v + 4 * i)).collect();
                if w[0] != 0 {
                    println!("PROBE pool {slot} @{v:08x}: {w:08x?}");
                }
            }
        }
    }
}
