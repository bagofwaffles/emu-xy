//! The emulator in a process of its own, end to end with the real `emu-xy-gui` executable and
//! the fake platform (no images, no window, no audio device): a listening emulator outlives the
//! windows attached to it (`--listen`, `--attach`), and a window's emulator process that died is
//! started again (Ctrl+Shift+R, `remote::Spawned::restart`). `docs/frontend.md`, "Two
//! processes".
#![cfg(unix)]

use frontend::remote::{Attached, Spawned};
use frontend::runner::{Command, CommandLink, Shared};
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_emu-xy-gui");

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(secs), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn guest_ns(p: &Shared) -> u64 {
    p.lock().status.guest_ns
}

fn socket(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("emu-xy-{name}-{}.sock", std::process::id()))
}

#[test]
fn a_listening_emulator_keeps_running_between_windows() {
    let path = socket("listen-test");
    let mut emu = Process::new(EXE)
        .args(["--listen"])
        .arg(&path)
        .args(["--fake", "--no-audio"])
        .stdin(Stdio::null())
        .spawn()
        .expect("emu-xy-gui --listen");
    wait_for("the socket", 20, || path.exists());
    // a second emulator on the same socket is refused (its probe is a window that comes and goes
    // at once, which the first takes as one that detached)
    let second = Process::new(EXE)
        .args(["--listen"])
        .arg(&path)
        .args(["--fake", "--no-audio"])
        .output()
        .expect("a second --listen");
    assert!(!second.status.success());
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("already listens"), "{err}");

    // the first window: snapshots arrive, then it detaches (as Ctrl+Q does). While the probe is
    // still taken for a window, this one is refused, and tries again
    let t0 = Instant::now();
    let (shared, tx, a) = loop {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = channel();
        let a = Attached::connect(path.clone(), &shared, rx).expect("attach");
        wait_for("guest time in the first window", 20, || {
            guest_ns(&shared) > 0 || a.ended()
        });
        if guest_ns(&shared) > 0 {
            break (shared, tx, a);
        }
        let why = shared.lock().status.stopped.clone().unwrap_or_default();
        assert!(why.contains("another window is attached"), "{why}");
        assert!(t0.elapsed() < Duration::from_secs(20), "{why}");
        drop(tx);
        a.join();
        std::thread::sleep(Duration::from_millis(20));
    };
    tx.send(Command::Detach).unwrap();
    wait_for("the first window's end", 5, || a.ended());
    a.join();
    let left_at = guest_ns(&shared);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        emu.try_wait().unwrap().is_none(),
        "the emulator outlives the window"
    );

    // the second window sees the guest time go on from where the first left it
    let shared2 = Arc::new(Shared::default());
    let (tx2, rx2) = channel();
    let mut b = Attached::connect(path.clone(), &shared2, rx2).expect("attach again");
    wait_for("the second window's snapshot", 5, || {
        guest_ns(&shared2) > left_at
    });
    assert!(shared2.lock().frame.is_some(), "a frame at once");
    // a window that dies (its socket closed without a word) leaves it running as well
    drop(tx2);
    wait_for("the second window's end", 5, || b.ended());
    std::thread::sleep(Duration::from_millis(200));
    assert!(emu.try_wait().unwrap().is_none());
    // attaching again (Ctrl+Shift+R) through the same window, then stopping it (Ctrl+Shift+Q)
    let (tx3, _rx3) = channel();
    let link = CommandLink::new(tx3);
    b.restart(&link, &shared2).expect("attach again");
    wait_for("snapshots after attaching again", 5, || {
        shared2.lock().status.stopped.is_none() && guest_ns(&shared2) > 0
    });
    assert!(link.send(Command::Quit));
    let t0 = Instant::now();
    let st = loop {
        if let Some(st) = emu.try_wait().unwrap() {
            break st;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "Quit stops it");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(st.success(), "{st}");
    b.join();
    assert!(!path.exists(), "the socket is removed at the end");
}

#[test]
fn a_dead_emulator_process_is_started_again() {
    let shared = Arc::new(Shared::default());
    let (tx, rx) = channel();
    let link = CommandLink::new(tx);
    let args: Vec<String> = ["--fake", "--no-audio"].map(String::from).to_vec();
    let mut p = Spawned::start(
        PathBuf::from(EXE),
        args,
        socket("restart-test"),
        &shared,
        rx,
    )
    .expect("start");
    wait_for("guest time", 20, || guest_ns(&shared) > 0);
    let first = p.id();
    // the emulator process dies
    let killed = Process::new("kill")
        .args(["-9", &first.to_string()])
        .status()
        .expect("kill");
    assert!(killed.success());
    wait_for("the window sees it end", 10, || p.ended());
    let why = shared.lock().status.stopped.clone();
    assert!(
        why.as_deref().is_some_and(|w| w.contains("ended")),
        "why the window says it stopped: {why:?}"
    );
    // Ctrl+Shift+R
    p.restart(&link, &shared).expect("restart");
    assert_ne!(p.id(), first);
    wait_for("the new emulator's snapshots", 20, || {
        let s = shared.lock();
        s.status.stopped.is_none() && s.status.guest_ns > 0 && s.frame.is_some()
    });
    // commands sent through the link reach the new process
    assert!(link.send(Command::SetPaused(true)));
    wait_for("the pause", 5, || shared.lock().status.paused);
    assert!(link.send(Command::Quit));
    p.join();
}
