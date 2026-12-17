//! A debugger stop on the OS board changes nothing the guest does (U11, `docs/board.md` "The
//! run and the debugger's stops"): the board is built twice from one file; run A goes to `T`
//! in 1 ms runs, run B the same but with a breakpoint armed at the master's pc each millisecond
//! from `T0` (an address it is executing), stopping there (the run ends with the quantum
//! suspended) and resumed with the trap lifted, many times over. Both end with the same state
//! bytes and the same log of quantum ends and quantum-policy windows (`OsBoard::log_windows`):
//! the end of a quantum a stop split is seen once, when it completes. Then each board is
//! checkpointed (`OsBoard::checkpoint`) at a stop, run on, restored and run on again: the same
//! state as the first time.
//!
//! Needs `$OPXY_IMAGES` (the images directory) and the name tables beside it; reports
//! SKIPPED without them.

use board::os::{board_from_file, End, OsBoard};
use board::BoardFile;
use bus::CoreId;
use cpu_api::{TrapSlot, Traps};
use cpu_bf::translate::Translator;
use std::path::PathBuf;

const MS: u64 = 1_000_000;

fn board() -> Option<OsBoard> {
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
    let file = BoardFile::parse(&text, &images).expect("board file");
    let b = board_from_file(
        &file,
        Box::new(Translator::new()),
        Box::new(Translator::new()),
        board::os::Observers::NONE,
    )
    .expect("board");
    Some(b)
}

fn set(b: &mut OsBoard, addrs: Vec<u32>) {
    b.machine()
        .cpu_mut(CoreId(0))
        .set_traps(TrapSlot::Debug, Traps::addrs(addrs));
}

/// Run to `limit`, stopping at the breakpoint (if armed) and going on with it lifted; the
/// stops met.
fn run(b: &mut OsBoard, limit: u64, bp: Option<u32>) -> u32 {
    let mut stops = 0;
    loop {
        match b.run(limit, u64::MAX, |_| false) {
            End::Limit => return stops,
            End::Halt(0, why) if why.starts_with("breakpoint") => {
                assert!(b.machine().mid_quantum(), "stopped inside the quantum");
                assert_eq!(Some(b.machine().cpu(CoreId(0)).regs().pc), bp);
                stops += 1;
                // lift it for the rest of this run, as a resume leaves the stop
                set(b, Vec::new());
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_stop_and_resume_is_the_run_without_it() {
    let (Some(mut a), Some(mut b)) = (board(), board()) else {
        eprintln!("SKIPPED: needs OPXY_IMAGES with opxy_flash.bin and ../tools");
        return;
    };
    let t0: u64 = std::env::var("OS_STOPS_FROM_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150)
        * MS;
    let t = t0 + 50 * MS;
    a.log_windows();
    b.log_windows();
    let mut stops = 0;
    let mut k = 1;
    while a.machine().now_ns() < t {
        let limit = k * MS;
        run(&mut a, limit, None);
        let bp = (limit > t0).then(|| b.machine().cpu(CoreId(0)).regs().pc);
        if let Some(pc) = bp {
            set(&mut b, vec![pc]);
        }
        stops += run(&mut b, limit, bp);
        set(&mut b, Vec::new());
        assert_eq!(a.machine().now_ns(), b.machine().now_ns(), "at {limit}");
        k += 1;
    }
    eprintln!("{stops} stops from {t0} to {t} ns");
    assert!(stops > 10, "the breakpoints were met: {stops}");
    let (la, lb) = (a.window_log(), b.window_log());
    let first = la.iter().zip(lb).position(|(x, y)| x != y);
    assert!(
        la == lb,
        "the quantum ends and windows: {} and {} entries, the first difference at {first:?}",
        la.len(),
        lb.len()
    );
    assert!(a.state_bytes() == b.state_bytes(), "the boards differ");

    // a checkpoint at a stop: restored, the board goes on as it did
    let pc = b.machine().cpu(CoreId(0)).regs().pc;
    set(&mut b, vec![pc]);
    let limit = b.machine().now_ns() + 2 * MS;
    let End::Halt(..) = b.run(limit, u64::MAX, |_| false) else {
        panic!("not met again within 2 ms");
    };
    assert!(b.machine().mid_quantum());
    let cp = b.checkpoint(None);
    // `Checkpoint::same_as` (the history on demand's check): the board as it is, yes
    assert!(b.checkpoint(Some(&cp)).same_as(&cp));
    set(&mut b, Vec::new());
    assert_eq!(run(&mut b, limit + 5 * MS, None), 0);
    let first = b.state_bytes();
    assert!(!b.checkpoint(Some(&cp)).same_as(&cp), "run on: no");
    b.restore_checkpoint(&cp).expect("restore");
    assert!(b.checkpoint(Some(&cp)).same_as(&cp), "restored: yes");
    assert!(b.machine().mid_quantum(), "the suspended quantum is back");
    run(&mut b, limit + 5 * MS, None);
    assert!(b.state_bytes() == first, "the same run from the checkpoint");
}
