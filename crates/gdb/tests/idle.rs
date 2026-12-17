//! A target with something to do while the stub waits for its client (`Target::idle_every`,
//! `Target::idle`; the window's GDB server publishes and takes the window's commands there):
//! between waits the stub calls it, and a `false` ends the session (`Session::Closed`) with the
//! breakpoints and watchpoints removed as at `D`. Its own breakpoint and watchpoint arming
//! (`Target::set_breakpoints`, `Target::set_watches`) is what the stub calls.

#[path = "../../cpu-bf/tests/harness/mod.rs"]
mod harness;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use cpu_api::{BusFault, Cpu, TrapSlot, Traps, WatchHit, Watches, Width};
use cpu_bf::interp::Interp;
use gdb::packet::{frame, Decoder, Event};
use gdb::{CoreTarget, Resumed, Session, Stub, Target, Transport, Waited};
use harness::{RamBus, CODE_BASE};

/// A core that counts idles and ends the session at the `stop_at`th; it logs what it armed.
struct Idler {
    t: CoreTarget<Interp, RamBus>,
    idles: u32,
    stop_at: u32,
    armed: Vec<Vec<u32>>,
    watched: Vec<usize>,
}

impl Target for Idler {
    fn threads(&self) -> usize {
        1
    }
    fn cpu(&self, t: usize) -> &dyn Cpu {
        self.t.cpu(t)
    }
    fn cpu_mut(&mut self, t: usize) -> &mut dyn Cpu {
        self.t.cpu_mut(t)
    }
    fn read(&mut self, t: usize, a: u32, w: Width) -> Result<u64, BusFault> {
        self.t.read(t, a, w)
    }
    fn write(&mut self, t: usize, a: u32, w: Width, v: u64) -> Result<(), BusFault> {
        self.t.write(t, a, w, v)
    }
    fn step(&mut self, t: usize) -> Resumed {
        self.t.step(t)
    }
    fn resume(&mut self) -> Resumed {
        self.t.resume()
    }
    fn set_breakpoints(&mut self, addrs: &[u32]) -> bool {
        self.armed.push(addrs.to_vec());
        self.t
            .cpu
            .set_traps(TrapSlot::Debug, Traps::addrs(addrs.iter().copied()))
    }
    fn set_watches(&mut self, w: &Watches) -> bool {
        self.watched.push(w.ranges().len());
        self.t.cpu.set_watches(w.clone())
    }
    fn take_watch_hit(&mut self, t: usize) -> Option<WatchHit> {
        self.t.take_watch_hit(t)
    }
    fn idle_every(&self) -> Option<Duration> {
        Some(Duration::from_millis(1))
    }
    fn idle(&mut self) -> bool {
        self.idles += 1;
        self.idles < self.stop_at
    }
}

/// An in-memory transport that never closes: no byte is `Waited::Nothing`.
#[derive(Default)]
struct Open {
    rx: Rc<RefCell<VecDeque<u8>>>,
    tx: Vec<u8>,
}

impl Transport for Open {
    fn try_read(&mut self) -> io::Result<Option<u8>> {
        Ok(self.rx.borrow_mut().pop_front())
    }
    fn read(&mut self) -> io::Result<Option<u8>> {
        panic!("a target with idle_every is waited for, not read from")
    }
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.tx.extend_from_slice(data);
        Ok(())
    }
    fn wait(&mut self, _timeout: Duration) -> io::Result<Waited> {
        Ok(match self.rx.borrow_mut().pop_front() {
            Some(b) => Waited::Byte(b),
            None => Waited::Nothing,
        })
    }
}

#[test]
fn the_stub_idles_between_waits_and_the_target_can_end_the_session() {
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    let mut t = Idler {
        t: CoreTarget {
            cpu,
            bus: RamBus::new(),
        },
        idles: 0,
        stop_at: 3,
        armed: Vec::new(),
        watched: Vec::new(),
    };
    let mut io = Open::default();
    for p in ["Z0,11a00010,2", "Z2,11800000,4", "qC"] {
        io.rx.borrow_mut().extend(frame(p.as_bytes()));
        io.rx.borrow_mut().push_back(b'+');
    }
    let s = Stub::new().serve(&mut t, &mut io).expect("serve");
    assert_eq!(s, Session::Closed);
    assert_eq!(t.idles, 3, "idle until the target said no");
    let mut d = Decoder::new();
    let replies: Vec<Vec<u8>> = io
        .tx
        .iter()
        .filter_map(|&b| match d.feed(b) {
            Some(Event::Packet(p)) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [b"OK".to_vec(), b"OK".to_vec(), b"QC1".to_vec()]);
    // armed through the target: the breakpoint, then (closing) nothing; the watchpoint, then none
    assert_eq!(t.armed, [vec![0x11a0_0010], vec![]]);
    assert_eq!(t.watched, [1, 0]);
    assert!(t.t.cpu.traps(TrapSlot::Debug).is_empty());
}
