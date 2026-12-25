//! Test scaffolding: a bus with a log hook, driven directly (no core).

use bus::{CoreId, Device, DeviceId, MemoryMap, SystemBus};
use cpu_api::{Bus, MmrEvent, Width};
use std::cell::RefCell;
use std::rc::Rc;

/// The shared log of a test bus: every `r`/`w` line and every model line, in order.
pub type Log = Rc<RefCell<Vec<String>>>;

/// A bus over the BF703 map with a small DDR and a log hook.
pub fn bus() -> (SystemBus, Log) {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10_0000));
    let log = Rc::new(RefCell::new(Vec::new()));
    let l = log.clone();
    b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
        l.borrow_mut().push(trace_line(e));
    })));
    (b, log)
}

/// The reference boot emulator's line for an event.
pub fn trace_line(e: &MmrEvent<'_>) -> String {
    match *e {
        MmrEvent::Read { addr, width, value } => {
            format!("r {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Write { addr, width, value } => {
            format!("w {addr:08x}/{}={value:x}", width.bytes())
        }
        MmrEvent::Line(s) => s.to_string(),
    }
}

/// Register a device.
pub fn add(b: &mut SystemBus, d: impl Device + 'static) -> DeviceId {
    b.add_device(Box::new(d)).expect("claims accepted")
}

/// A 32-bit MMR write.
pub fn w32(b: &mut SystemBus, addr: u32, v: u32) {
    b.write(addr, Width::B4, u64::from(v)).expect("write");
}

/// A 32-bit MMR read.
pub fn r32(b: &mut SystemBus, addr: u32) -> u32 {
    b.read(addr, Width::B4).expect("read") as u32
}

/// Take the log's lines (clearing it), with every `r`/`w` line removed: the model lines only.
pub fn model_lines(log: &Log) -> Vec<String> {
    let v: Vec<String> = log.borrow_mut().drain(..).collect();
    v.into_iter()
        .filter(|l| !(l.starts_with("r ") || l.starts_with("w ")))
        .collect()
}

/// Take all of the log's lines.
pub fn all_lines(log: &Log) -> Vec<String> {
    log.borrow_mut().drain(..).collect()
}

/// A device with no registers that logs every notification it receives (`notified <token>`).
pub struct Recorder;

impl Device for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }
    fn claims(&self) -> Vec<bus::Range> {
        Vec::new()
    }
    fn notify(&mut self, ctx: &mut bus::DeviceCtx<'_>, _from: DeviceId, token: u64) {
        ctx.log_fmt(format_args!("notified {token:x}"));
    }
    fn snapshot(&self, _w: &mut dyn std::io::Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn std::io::Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// Fire every due event up to `until_ns`, in order, moving the clock as the machine would.
pub fn run_events(b: &mut SystemBus, until_ns: u64) {
    while let Some(ev) = b.timeline_mut().pop_due(until_ns) {
        b.timeline_mut().set_now(ev.due);
        b.fire(ev.device, ev.token);
    }
    b.timeline_mut().set_now(until_ns);
}

/// The word registers of `id` from `base` up to `end` whose reads it calls steady
/// (`Device::steady_read`). Panics unless each reads the same twice and leaves the bus and its
/// devices as they were.
pub fn steady_regs(b: &mut SystemBus, id: DeviceId, base: u32, end: u32) -> Vec<u32> {
    let state = |b: &SystemBus| {
        let mut v = Vec::new();
        b.snapshot(&mut v).expect("snapshot");
        v
    };
    let steady: Vec<u32> = (base..end)
        .step_by(4)
        .filter(|&a| b.device(id).steady_read(a, Width::B4))
        .collect();
    for &a in &steady {
        let before = state(b);
        let v = r32(b, a);
        assert!(state(b) == before, "{a:#x}: a read changed something");
        assert_eq!(r32(b, a), v, "{a:#x}");
    }
    steady
}
