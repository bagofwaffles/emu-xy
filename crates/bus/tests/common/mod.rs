//! Shared test support: devices with scripted behaviour, a seeded generator, a trace sink.
#![allow(dead_code)]

use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{Ivg, MmrEvent, Width};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

/// SplitMix64 (Steele, Lea and Flood, "Fast splittable pseudorandom number generators", 2014):
/// a tiny seeded generator so the property tests need no dependency. Deterministic by
/// construction.
pub struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    pub fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

/// Compare byte strings, reporting the first difference instead of dumping both.
pub fn assert_same_bytes(a: &[u8], b: &[u8], what: &str) {
    if a != b {
        let i = a
            .iter()
            .zip(b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        panic!(
            "{what}: differ at byte {i} (lengths {} and {}): {:?} vs {:?}",
            a.len(),
            b.len(),
            &a[i..(i + 16).min(a.len())],
            &b[i..(i + 16).min(b.len())]
        );
    }
}

/// A shared, ordered list of trace lines.
#[derive(Clone, Default)]
pub struct Trace(pub Rc<RefCell<Vec<String>>>);

impl Trace {
    pub fn new() -> Trace {
        Trace::default()
    }

    pub fn push(&self, s: String) {
        self.0.borrow_mut().push(s);
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.borrow().clone()
    }

    /// An MMR hook that appends lines in the reference boot emulator's style, prefixed with the
    /// core.
    pub fn mmr_hook(&self, core: u8) -> cpu_api::MmrHook {
        let t = self.clone();
        Box::new(move |ev: &MmrEvent<'_>| {
            let s = match *ev {
                MmrEvent::Read { addr, width, value } => {
                    format!("c{core} r {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Write { addr, width, value } => {
                    format!("c{core} w {addr:08x}/{}={value:x}", width.bytes())
                }
                MmrEvent::Line(l) => format!("c{core} {l}"),
            };
            t.push(s);
        })
    }
}

/// A periodic device: `CTL` at `base` (bit 0 runs it), `CNT` at `base + 4` counts ticks. Each
/// tick logs `<name> tick`, pulses `line`, and notifies `peer` if set. Writing `CTL` with bit 1
/// cancels the pending tick.
pub struct Ticker {
    name: String,
    base: u32,
    period_ns: u64,
    line: Ivg,
    peer: Option<DeviceId>,
    running: bool,
    count: u32,
    pending: Option<bus::EventHandle>,
    notified: u32,
}

impl Ticker {
    pub fn new(name: &str, base: u32, period_ns: u64, line: Ivg, peer: Option<DeviceId>) -> Ticker {
        Ticker {
            name: name.to_string(),
            base,
            period_ns,
            line,
            peer,
            running: false,
            count: 0,
            pending: None,
            notified: 0,
        }
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn notified(&self) -> u32 {
        self.notified
    }

    fn arm(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.pending = Some(ctx.schedule(self.period_ns, 1));
    }
}

impl Device for Ticker {
    fn name(&self) -> &str {
        &self.name
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(self.base, 8)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        if let Some(h) = self.pending.take() {
            ctx.cancel(h);
        }
        self.running = false;
        self.count = 0;
        self.notified = 0;
        ctx.set_irq(self.line, false);
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        if addr == self.base + 4 {
            ctx.log(&format!("{} read-count", self.name));
            MmrRead::Value(u64::from(self.count))
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        if addr == self.base {
            if value & 2 != 0 {
                if let Some(h) = self.pending.take() {
                    ctx.cancel(h);
                }
                self.running = false;
                ctx.log(&format!("{} stop", self.name));
            } else if value & 1 != 0 && !self.running {
                self.running = true;
                ctx.log(&format!("{} start", self.name));
                self.arm(ctx);
            }
            MmrWrite::Backing
        } else {
            MmrWrite::Handled
        }
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        assert_eq!(token, 1);
        self.pending = None;
        if !self.running {
            return;
        }
        self.count += 1;
        ctx.log(&format!("{} tick {}", self.name, self.count));
        ctx.set_irq(self.line, true);
        ctx.set_irq(self.line, false);
        if let Some(p) = self.peer {
            ctx.notify(p, u64::from(self.count));
        }
        self.arm(ctx);
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        self.notified += 1;
        ctx.log(&format!(
            "{} notified by dev{} {}",
            self.name, from.0, token
        ));
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(u8::from(self.running))?;
        w.put_u32(self.count)?;
        w.put_u32(self.notified)?;
        match self.pending {
            None => w.put_u8(0),
            Some(h) => {
                w.put_u8(1)?;
                h.write_to(w)
            }
        }
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.running = r.get_u8()? != 0;
        self.count = r.get_u32()?;
        self.notified = r.get_u32()?;
        self.pending = if r.get_u8()? != 0 {
            Some(bus::EventHandle::read_from(r)?)
        } else {
            None
        };
        Ok(())
    }
}

/// A latch device: a register at `base` that remembers writes and logs reads; `base + 4` is a
/// "level" register driving `line` as a level while bit 0 is set.
pub struct Latch {
    name: String,
    base: u32,
    value: u64,
    line: Ivg,
}

impl Latch {
    pub fn new(name: &str, base: u32, line: Ivg) -> Latch {
        Latch {
            name: name.to_string(),
            base,
            value: 0,
            line,
        }
    }
}

impl Device for Latch {
    fn name(&self) -> &str {
        &self.name
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(self.base, 8)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        if addr == self.base {
            MmrRead::Value(self.value)
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        if addr == self.base {
            self.value = value;
            MmrWrite::Handled
        } else {
            ctx.set_irq(self.line, value & 1 != 0);
            MmrWrite::Backing
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.value)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.value = r.get_u64()?;
        Ok(())
    }
}
