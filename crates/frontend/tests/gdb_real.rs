//! The window's GDB server (`frontend::gdb_server`, `docs/frontend.md` "GDB in the window")
//! driven by a real GDB in batch mode, forward and backward, with no window and no display: the
//! emulation thread's `Driver` serves the client in this process.
//!
//! The guest is `gdb_guest/guest.c` on both cores of a synthetic machine (`synth`). The client attaches before the first instruction, so every
//! session is the same one each time. What GDB shows is compared with the same machine stepped
//! here without GDB, and what it shows going back with what it showed going forward.
//!
//! `the_os_board_runs_backward` does the same on the OS board from reset; it needs
//! `$OPXY_IMAGES` and the name tables beside it, as `rewind_os.rs` does.
//!
//! The GDB is `$EMU_XY_GDB`, else `gdb`. One that is missing or built without the `bfin`
//! architecture leaves every test here reported SKIPPED; the packets it sends are then covered
//! by the scripted clients (`debugger.rs`, `crates/gdb/tests/rsp.rs`).

mod synth;

use bus::{CoreId, Machine};
use frontend::debug::{Breakpoints, Stop};
use frontend::gdb_server::GdbListener;
use frontend::platform::Platform;
use frontend::rewind::RewindConfig;
use frontend::runner::{Driver, Engine, Published, RunConfig};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use synth::{elf, guest_machine, Synth, COUNTER, TEXT, TEXT_AT};

const MS: u64 = 1_000_000;

/// A GDB that knows the architecture, or `None`, said on stderr.
fn real_gdb() -> Option<PathBuf> {
    let gdb = PathBuf::from(std::env::var_os("EMU_XY_GDB").unwrap_or_else(|| "gdb".into()));
    let out = Command::new(&gdb)
        .args(["-nx", "-batch", "-ex", "set architecture bfin"])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) if String::from_utf8_lossy(&o.stdout).contains("set to \"bfin\"") => Some(gdb),
        Ok(_) => {
            eprintln!("SKIPPED: {} has no bfin architecture", gdb.display());
            None
        }
        Err(e) => {
            eprintln!("SKIPPED: no GDB ({}: {e}; set EMU_XY_GDB)", gdb.display());
            None
        }
    }
}

/// `SIGINT` to the client, as Ctrl+C in its terminal.
fn interrupt(c: &Child) {
    let pid = c.id().to_string();
    let ok = Command::new("kill").args(["-INT", &pid]).status();
    assert!(ok.expect("kill").success());
}

/// The longest a session may take: a client whose guest never stops is killed, and the test
/// fails.
const SESSION_MAX: Duration = Duration::from_secs(300);

/// Serve one GDB session on `p`, held at its start until the client attaches; what the client
/// printed. `cmds` run after `target remote`, with the guest's symbols if `symbols`.
/// With `ctrl_c`, the client is interrupted once the guest has run 20 ms.
fn session<P: Platform>(
    gdb: &Path,
    p: P,
    every_ms: u64,
    symbols: bool,
    ctrl_c: bool,
    cmds: &[String],
) -> Option<String> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let mut l = match GdbListener::bind(0) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("SKIPPED: binding a local port is not permitted here: {e}");
            return None;
        }
        Err(e) => panic!("bind: {e}"),
    };
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp =
        |x: &str| std::env::temp_dir().join(format!("emu-xy-gdb-{}-{n}.{x}", std::process::id()));
    let (script, sym) = (tmp("gdb"), tmp("elf"));
    let mut text = String::from("set pagination off\nset confirm off\nset architecture bfin\n");
    text.push_str(&format!("target remote {}\n", l.local_addr().unwrap()));
    text.push_str(&cmds.join("\n"));
    text.push('\n');
    std::fs::write(&script, text).unwrap();
    std::fs::write(&sym, elf()).unwrap();
    let mut c = Command::new(gdb);
    c.args(["-nx", "-batch", "-x"]).arg(&script);
    c.arg("-d")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/gdb_guest"));
    if symbols {
        c.arg(&sym);
    }
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("gdb");

    let cfg = RunConfig {
        throttled: false,
        publish_every: Duration::from_millis(2),
        rewind: Some(RewindConfig {
            every_ns: every_ms * MS,
            ..Default::default()
        }),
        ..RunConfig::default()
    };
    let (_tx, rx) = channel();
    let shared = Arc::new(Mutex::new(Published::default()));
    let mut d = Driver::new(Engine::new(p, cfg, None), rx, shared.clone(), None);
    let (mut io, peer) = loop {
        if let Some(c) = l.accept() {
            break c;
        }
        if let Some(s) = child.try_wait().unwrap() {
            let o = child.wait_with_output().unwrap();
            panic!("gdb did not connect ({s}): {o:?}");
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    frontend::gdb_server::attach(&mut d, &peer).expect("attach");
    let out = std::thread::scope(|s| {
        // the client's output is read while it runs, so its pipe never fills
        let client = s.spawn(move || {
            if ctrl_c {
                while shared.lock().unwrap().status.guest_ns < 20 * MS {
                    std::thread::sleep(Duration::from_millis(1));
                }
                interrupt(&child);
            }
            let pid = child.id().to_string();
            let (done, over) = channel::<()>();
            std::thread::spawn(move || {
                if over.recv_timeout(SESSION_MAX) == Err(RecvTimeoutError::Timeout) {
                    let _ = Command::new("kill").arg(&pid).status();
                }
            });
            let out = child.wait_with_output().unwrap();
            drop(done);
            out
        });
        let mut stub = gdb::Stub::new();
        let end = frontend::gdb_server::serve(&mut d, &mut stub, &mut io).expect("serve");
        let out = client.join().unwrap();
        assert_eq!(end, gdb::Session::Detached, "{out:?}");
        out
    });
    let _ = (std::fs::remove_file(&script), std::fs::remove_file(&sym));
    let err = String::from_utf8_lossy(&out.stderr);
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    // a command that fails ends the script
    assert!(out.contains("\nthe end\n"), "{out}\n{err}");
    assert!(!err.contains("not supported"), "{err}");
    Some(out)
}

/// The synthetic machine's session; every script ends with the last command here.
fn guest(symbols: bool, ctrl_c: bool, cmds: &[&str]) -> Option<String> {
    let gdb = real_gdb()?;
    let mut cmds: Vec<String> = cmds.iter().map(|c| c.to_string()).collect();
    cmds.insert(0, STATE.into());
    cmds.push("echo \\nthe end\\n".into());
    session(
        &gdb,
        Synth::new(guest_machine(), false),
        10,
        symbols,
        ctrl_c,
        &cmds,
    )
}

/// A GDB command, `state`, that prints what [`Seen`] holds.
const STATE: &str = "define state\nprintf \"\\nstate %x %x %x %x %x %x %x %x %x\\n\", \
                     $pc, $r0, $r1, $p2, $sp, $rets, $astat, *(unsigned*)0x11800000, \
                     *(unsigned*)0x11800004\nend";

/// pc, r0, r1, p2, sp, rets, astat and the guest's two words of data.
type Seen = Vec<u32>;

fn seen(out: &str) -> Vec<Seen> {
    out.lines()
        .filter_map(|l| l.strip_prefix("state "))
        .map(|l| {
            l.split(' ')
                .map(|x| u32::from_str_radix(x, 16).expect("hex"))
                .collect()
        })
        .collect()
}

/// What `state` prints for core `c` of `m`.
fn state_of(m: &Machine, c: usize) -> Seen {
    let id = CoreId(c as u8);
    let r = m.cpu(id).regs();
    let b = m.bus(id).memory(COUNTER, 8).expect("RAM");
    let w = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    vec![
        r.pc,
        r.r[0],
        r.r[1],
        r.p[2],
        r.sp,
        r.rets,
        r.astat,
        w(0),
        w(4),
    ]
}

/// `n` steps of core `c` without GDB, the state before each and after the last.
fn walk(m: &mut Machine, c: usize, n: usize) -> Vec<Seen> {
    let b = Breakpoints::new(2);
    let mut v = vec![state_of(m, c)];
    for _ in 0..n {
        assert!(matches!(b.step(m, c), Stop::Stepped));
        v.push(state_of(m, c));
    }
    v
}

/// The lines of `out` from the one holding `from` on.
fn after<'a>(out: &'a str, from: &str) -> &'a str {
    let i = out
        .find(from)
        .unwrap_or_else(|| panic!("no {from} in\n{out}"));
    &out[i..]
}

#[test]
fn attach_registers_memory_and_running_forward() {
    let Some(out) = guest(
        true,
        false,
        &[
            "info registers",
            "info threads",
            "x/2xw 0x11a00000",
            "set var $a0x = -128",
            "set var $a0w = 0x12345678",
            "maintenance flush register-cache",
            "printf \"\\na0 %x %x\\n\", $a0x, $a0w",
            "break square",
            "continue",
            "continue",
            "backtrace",
            "finish",
            "delete",
            "tbreak work thread 2",
            "continue",
            "state",
            "hbreak *0x11a00060",
            "continue",
            "printf \"\\nat %x\\n\", $pc",
            "set var counter = 0x40",
            "print/x counter",
        ],
    ) else {
        return;
    };
    let line = |name: &str| {
        let l = out.lines().find(|l| l.split(' ').next() == Some(name));
        l.and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or_else(|| panic!("{name}: {out}"))
            .to_string()
    };
    assert_eq!(line("pc"), "0x11a00000");
    assert_eq!((line("sp"), line("usp")), (line("fp"), "0x11807ff0".into()));
    assert!(out.contains("Thread 1 (core 0)") && out.contains("Thread 2 (core 1)"));
    let e = elf();
    let w = |i: usize| u32::from_le_bytes(e[TEXT_AT + i..TEXT_AT + i + 4].try_into().unwrap());
    let words = format!("0x{:08x}\t0x{:08x}", w(0), w(4));
    assert!(out.contains(&words), "{words}: {out}");
    assert!(out.contains("a0 ffffff80 12345678"), "{out}");
    let bt = after(&out, "#0 ");
    assert!(bt.contains("square (x=1)"), "{out}");
    assert!(bt.contains("in work (n=2)"), "{out}");
    assert!(bt.contains("in start ()"), "{out}");
    assert!(out.contains("Value returned is $1 = 1"), "{out}");
    let slave = &seen(&out)[0];
    assert_eq!((slave[0], slave[7]), (TEXT + 0x6a, 0x101), "the slave's");
    assert!(out.contains("\nat 11a00060\n"), "{out}");
    assert!(out.contains("= 0x40"), "{out}");
}

/// 300 steps forward and back on each core (across quanta: 200 cycles each), then forward again;
/// each state against the machine stepped without GDB.
#[test]
fn reverse_stepi_goes_back_through_the_same_states() {
    const N: usize = 300;
    let mut cmds = vec!["state".to_string()];
    let mut go = |step: &str, n: usize| {
        for _ in 0..n {
            cmds.push(step.into());
            cmds.push("state".into());
        }
    };
    go("stepi", N);
    go("reverse-stepi", N);
    // the beginning of the history: stays
    go("reverse-stepi", 1);
    go("stepi", N);
    cmds.push("thread 2".into());
    cmds.push("state".into());
    let mut go = |step: &str, n: usize| {
        for _ in 0..n {
            cmds.push(step.into());
            cmds.push("state".into());
        }
    };
    go("stepi", N);
    go("reverse-stepi", N);
    let refs: Vec<&str> = cmds.iter().map(String::as_str).collect();
    let Some(out) = guest(false, false, &refs) else {
        return;
    };
    let s = seen(&out);
    let mut m = guest_machine();
    let master = walk(&mut m, 0, N);
    let slave = walk(&mut m, 1, N);
    let back = |v: &[Seen]| -> Vec<Seen> { v[..N].iter().rev().cloned().collect() };
    assert_eq!(s[..=N], master, "forward");
    assert_eq!(s[N + 1..=2 * N], back(&master), "back");
    assert_eq!(s[2 * N + 1], master[0], "no further");
    assert!(out.contains("Reached end of recorded history"), "{out}");
    let s = &s[2 * N + 2..];
    assert_eq!(s[..N], master[1..], "forward again");
    let s = &s[N..];
    assert_eq!(s[..=N], slave, "the slave forward");
    assert_eq!(s[N + 1..=2 * N], back(&slave), "the slave back");
}

/// 30 hits forward (more than the ring holds checkpoints) and back, by either core; a
/// conditional breakpoint and one set after the run; and hits passed over by steps.
#[test]
fn reverse_continue_meets_the_breakpoints_again() {
    const N: usize = 30;
    let mut cmds = vec!["break *0x11a00052"];
    for _ in 0..N {
        cmds.extend(["continue", "thread", "state"]);
    }
    for _ in 1..N {
        cmds.extend(["reverse-continue", "thread", "state"]);
    }
    cmds.extend([
        "echo \\nno more\\n",
        "reverse-continue",
        "state",
        // set after the run: `work`'s entry, never armed in it
        "delete",
        "tbreak square",
        "continue",
        "stepi 40",
        "break *0x11a00064",
        "echo \\nthe entry\\n",
        "reverse-continue",
        "state",
        // the steps back are part of the history: a hit inside them is met
        "delete",
        "stepi 60",
        "reverse-stepi 20",
        "break *0x11a0004c",
        "echo \\nin the steps\\n",
        "reverse-continue",
        "state",
        "delete",
        "break square if x == 2",
        "echo \\nconditional\\n",
        "continue",
        "continue",
        "reverse-continue",
        "backtrace 1",
        "state",
    ]);
    let Some(out) = guest(true, false, &cmds) else {
        return;
    };
    let threads: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with("[Current thread is"))
        .collect();
    let s = seen(&out);
    let hits: Vec<(&str, &Seen)> = threads[..N].iter().copied().zip(&s[..N]).collect();
    assert!(hits.iter().any(|h| h.0.contains("is 1")) && hits.iter().any(|h| h.0.contains("is 2")));
    for k in 1..N {
        let at = N + k - 1;
        assert_eq!((threads[at], &s[at]), hits[N - 1 - k], "{k} back");
    }
    let s = &s[2 * N - 1..];
    assert_eq!(&s[0], hits[0].1, "nothing earlier: stays");
    assert!(after(&out, "\nno more").contains("Reached end of recorded history"));
    assert_eq!(s[1][0], 0x11a0_0064, "{}", after(&out, "\nthe entry"));
    assert_eq!(s[2][0], 0x11a0_004c, "{}", after(&out, "\nin the steps"));
    let c = after(&out, "\nconditional");
    assert_eq!(s[3][0], 0x11a0_0052, "{c}");
    assert!(after(c, "#0 ").contains("square (x=2)"), "{c}");
}

/// Every access to `total` met forward is met back, last first, before the instruction that makes
/// it and with the value there was then, the first one (which nothing precedes) too. An
/// `awatch`, which GDB reports whatever the value: the cores each have their own `total` at one
/// address, and GDB drops a `watch` hit that finds the value it saw last, on whichever core.
/// Then a `watch` on one core's: the store that changed the value is where it goes back to.
#[test]
fn reverse_continue_goes_back_over_a_watched_access() {
    const N: usize = 12;
    let mut cmds = vec!["awatch total"];
    for _ in 0..N {
        cmds.extend(["continue", "thread", "state"]);
    }
    for _ in 0..N {
        cmds.extend(["reverse-continue", "thread", "state"]);
    }
    cmds.extend(["echo \\nno more\\n", "reverse-continue"]);
    cmds.extend(["delete", "watch total", "echo \\nwatch\\n"]);
    cmds.extend(["continue", "reverse-continue", "state"]);
    let Some(out) = guest(true, false, &cmds) else {
        return;
    };
    let threads: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with("[Current thread is"))
        .collect();
    let s = seen(&out);
    let core = |k: usize| usize::from(threads[k].contains("is 2"));
    assert!((0..N).any(|k| core(k) == 0) && (0..N).any(|k| core(k) == 1));
    for k in 0..N {
        let (fwd, back) = (&s[k], &s[2 * N - 1 - k]);
        assert_eq!(core(k), core(2 * N - 1 - k), "stop {k}");
        // `R0 = [P2]` at 0x38 and `[P2] = R0` at 0x46, two bytes each
        assert_eq!(fwd[0] - 2, back[0], "stop {k}: before the instruction");
        assert!([TEXT + 0x38, TEXT + 0x46].contains(&back[0]));
        if back[0] == TEXT + 0x46 {
            assert_eq!(back[1], fwd[8], "about to store what was found stored");
        }
        // the value the same core's access before left, or none
        let was = (0..k).rev().find(|&j| core(j) == core(k));
        assert_eq!(back[8], was.map_or(0, |j| s[j][8]), "stop {k}");
    }
    assert!(after(&out, "\nno more").contains("Reached end of recorded history"));
    let w = after(&out, "\nwatch\n");
    assert!(w.contains("Old value = 0\nNew value = 1"), "{w}");
    assert!(w.contains("Old value = 1\nNew value = 0"), "{w}");
    assert_eq!((s[2 * N][0], s[2 * N][8]), (TEXT + 0x46, 0), "{w}");
}

/// GDB's own compound commands, built from `bs`, `bc` and breakpoints of its own.
#[test]
fn reverse_step_next_and_finish_with_symbols() {
    let Some(out) = guest(
        true,
        false,
        &[
            "break square if x == 1",
            "continue",
            "delete",
            "reverse-finish",
            "echo \\nfinish\\n",
            "state",
            "reverse-step",
            "echo \\nstep\\n",
            "state",
            "frame",
            // a register the client writes belongs to the history from there on
            "set var $r5 = 77",
            "stepi",
            "stepi",
            "reverse-stepi",
            "reverse-stepi",
            "printf \"\\nr5 %d\\n\", $r5",
            "reverse-stepi",
            "printf \"\\nr5 %d\\n\", $r5",
        ],
    ) else {
        return;
    };
    let s = seen(&out);
    assert_eq!(s[0][0], TEXT + 0x76, "at the call: {out}");
    let step = after(&out, "\nstep\n");
    assert!(step.contains("work (n="), "{out}");
    assert!(
        step.contains("\nr5 77\n") && step.contains("\nr5 0\n"),
        "{out}"
    );
}

/// Ctrl+C in the client stops the guest; the guest runs backward from there; `detach`.
#[test]
fn ctrl_c_stops_the_guest_and_it_runs_backward_from_there() {
    let Some(out) = guest(
        true,
        true,
        &[
            "continue",
            "state",
            "stepi",
            "reverse-stepi",
            "state",
            "break work",
            "reverse-continue",
            "detach",
        ],
    ) else {
        return;
    };
    assert!(out.contains("received signal SIGINT"), "{out}");
    let s = seen(&out);
    assert_eq!(s[0], s[1], "a step and back");
    assert!(
        after(&out, "SIGINT").contains("hit Breakpoint 1, work (n="),
        "{out}"
    );
    assert!(out.contains("detached"), "{out}");
}

/// The OS board from reset: 20 steps and back on each core that runs, a breakpoint at a pc the
/// master was at, hit forward and met again going back with the same registers.
#[test]
fn the_os_board_runs_backward() {
    let Some(gdb) = real_gdb() else { return };
    let images = std::env::var_os("OPXY_IMAGES").map(PathBuf::from);
    let Some((images, tools)) = images.and_then(|i| {
        let tools = i.parent()?.join("tools");
        let ok = i.join("opxy_flash.bin").is_file()
            && i.join("blackfin/bin/os.ldr").is_file()
            && tools.join("bootloader/functions.tsv").is_file()
            && tools.join("names/functions.tsv").is_file();
        ok.then_some((i, tools))
    }) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin, blackfin/bin/os.ldr, ../tools");
        return;
    };
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    let file = board::BoardFile::parse(&text, &images).expect("board file");
    let mut p = frontend::os::OsPlatform::new(&file).expect("board");
    // both cores past the bootloader's start, no client yet
    while p.guest_ns() < 300 * MS {
        p.step(MS).expect("step");
    }
    let regs = "define state\nprintf \"\\nstate\"\nset var $i = 0\nprintf \" %x %x %x %x %x %x %x \
                %x %x\\n\", $pc, $r0, $r1, $p0, $p1, $sp, $rets, $astat, *(unsigned*)$sp\nend";
    let mut cmds: Vec<String> = vec![regs.into()];
    let mut add = |c: &str| cmds.push(c.into());
    for t in ["thread 1", "thread 2"] {
        add(t);
        add("state");
        for step in ["stepi", "reverse-stepi"] {
            for _ in 0..20 {
                add(step);
                add("state");
            }
        }
    }
    add("thread 1");
    add("break *$pc");
    for go in ["continue", "reverse-continue"] {
        for _ in 0..if go == "continue" { 5 } else { 4 } {
            add(go);
            add("state");
        }
    }
    add("echo \\nthe end\\n");
    let t = std::time::Instant::now();
    let Some(out) = session(&gdb, p, 80, false, false, &cmds) else {
        return;
    };
    eprintln!("the OS board's session: {:.1} s", t.elapsed().as_secs_f64());
    let s = seen(&out);
    for s in s[..82].chunks(41) {
        for k in 0..20 {
            assert_eq!(s[40 - k], s[k], "{k} steps in");
        }
    }
    let s = &s[82..];
    for k in 0..4 {
        assert_eq!(s[8 - k], s[k], "hit {k}");
    }
}
