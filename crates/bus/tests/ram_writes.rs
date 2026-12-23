//! The record of RAM written behind a core's back (`docs/interfaces.md`, "RAM written behind
//! the core's back"): what `bus::Machine` hands a core after each quantum's events, in order,
//! once; and that a pending record survives a snapshot.

use bus::{CoreId, Device, DeviceCtx, Machine, MemoryMap, MmrWrite, Range, SystemBus};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Budget, Bus, Cpu, Exit, Hooks, Ivg, Regs, Width};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

const DMA: u32 = 0x2004_3000;
/// Written by the device inside the core's MMR write.
const NOW: u32 = 0x1180_0100;
/// Written by the device's event, 10 ns later.
const LATER: u32 = 0x1180_0200;
/// A store the scripted core makes through `Bus::write`.
const STORE: u32 = 0x1180_0300;

/// A DMA-shaped device: a write of `v` to its register writes `v` (4 bytes) to `NOW` at once
/// and schedules an event that writes `v + 1` (2 bytes) to `LATER`.
struct Dma;

impl Device for Dma {
    fn name(&self) -> &str {
        "dma"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(DMA, 4)]
    }
    fn write(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        _addr: u32,
        _width: Width,
        value: u64,
    ) -> MmrWrite {
        ctx.ram_write(NOW, &(value as u32).to_le_bytes()).unwrap();
        ctx.schedule(10, value + 1);
        MmrWrite::Handled
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        ctx.ram_write(LATER, &(token as u16).to_le_bytes()).unwrap();
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// A scripted core that records every `invalidate` it receives.
struct Spy {
    inner: NullCpu,
    got: Got,
}

impl Cpu for Spy {
    fn reset(&mut self, entry: u32) {
        self.inner.reset(entry)
    }
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.inner.run(bus, budget)
    }
    fn raise(&mut self, ivg: Ivg) {
        self.inner.raise(ivg)
    }
    fn lower(&mut self, ivg: Ivg) {
        self.inner.lower(ivg)
    }
    fn regs(&self) -> &Regs {
        self.inner.regs()
    }
    fn regs_mut(&mut self) -> &mut Regs {
        self.inner.regs_mut()
    }
    fn cycles(&self) -> u64 {
        self.inner.cycles()
    }
    fn advance_idle(&mut self, cycles: u64) {
        self.inner.advance_idle(cycles)
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.inner.snapshot(w)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.inner.restore(r)
    }
    fn set_hooks(&mut self, hooks: Hooks) {
        self.inner.set_hooks(hooks)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
    fn invalidate(&mut self, start: u32, end: u32) {
        self.got.borrow_mut().push((start, end));
    }
}

/// The ranges a [`Spy`] received.
type Got = Rc<RefCell<Vec<(u32, u32)>>>;

fn machine(own_ram_log: bool) -> (Machine, Got) {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    bus.add_device(Box::new(Dma)).unwrap();
    bus.set_ram_write_log(own_ram_log);
    let script = vec![
        Op::Write {
            addr: DMA,
            width: Width::B4,
            value: 0x0403_0201,
        },
        Op::Write {
            addr: STORE,
            width: Width::B1,
            value: 0x77,
        },
        Op::Halt,
    ];
    let got = Rc::new(RefCell::new(Vec::new()));
    let mut cpu = Spy {
        inner: NullCpu::new(script),
        got: got.clone(),
    };
    cpu.reset(0x11a0_0000);
    let mut m = Machine::new(1000);
    m.add_core(Box::new(cpu), bus, 100_000_000);
    m.reset_devices();
    (m, got)
}

/// Every RAM write through the bus (a device's DMA inside an MMR access, a device's event, a
/// store through `Bus::write`) reaches `Cpu::invalidate` with its exact range, in order, once.
#[test]
fn machine_forwards_every_ram_write_to_invalidate_in_order_once() {
    let (mut m, got) = machine(false);
    m.run_quantum();
    assert_eq!(
        *got.borrow(),
        [(NOW, NOW + 4), (STORE, STORE + 1), (LATER, LATER + 2)]
    );
    got.borrow_mut().clear();
    m.run_quantum();
    assert!(got.borrow().is_empty(), "drained once");
    assert_eq!(
        m.bus(CoreId(0)).memory(LATER, 2).unwrap(),
        &[0x02, 0x02],
        "the event's bytes"
    );
}

/// A core that keeps its own RAM takes the record as bytes through `Bus::drain_ram_writes`;
/// the record then is not also handed to `invalidate` (one record, one consumer).
#[test]
fn own_ram_log_takes_the_record_as_bytes_and_invalidate_gets_nothing() {
    let (mut m, got) = machine(true);
    m.run_quantum();
    assert!(got.borrow().is_empty(), "invalidate: {:?}", got.borrow());
    let mut bytes = Vec::new();
    m.bus_mut(CoreId(0))
        .drain_ram_writes(&mut |a, d| bytes.push((a, d.to_vec())));
    assert_eq!(
        bytes,
        [
            (NOW, vec![1, 2, 3, 4]),
            (STORE, vec![0x77]),
            (LATER, vec![0x02, 0x02]),
        ]
    );
}

/// A record pending at a snapshot is in it: the restored bus drains the same ranges, and a
/// restore replaces whatever the target bus had recorded.
#[test]
fn pending_record_survives_snapshot_and_restore_replaces_it() {
    let mut a = SystemBus::new(CoreId(0), MemoryMap::bf703());
    a.write(STORE, Width::B2, 0x1234).unwrap();
    let mut snap = Vec::new();
    a.snapshot(&mut snap).unwrap();

    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    b.write(NOW, Width::B4, 0).unwrap();
    b.restore(&mut snap.as_slice()).unwrap();
    let mut got = Vec::new();
    for bus in [&mut a, &mut b] {
        let mut s = Spy {
            inner: NullCpu::new(Vec::new()),
            got: Rc::new(RefCell::new(Vec::new())),
        };
        bus.invalidate_ram_writes(&mut s);
        got.push(s.got.borrow().clone());
    }
    assert_eq!(got[0], [(STORE, STORE + 2)]);
    assert_eq!(got[0], got[1]);

    // and an empty record restores as empty
    let mut snap = Vec::new();
    a.snapshot(&mut snap).unwrap();
    b.write(NOW, Width::B4, 0).unwrap();
    b.restore(&mut snap.as_slice()).unwrap();
    let mut s = Spy {
        inner: NullCpu::new(Vec::new()),
        got: Rc::new(RefCell::new(Vec::new())),
    };
    b.invalidate_ram_writes(&mut s);
    assert!(s.got.borrow().is_empty());
}

fn invalidated(bus: &mut SystemBus) -> Vec<(u32, u32)> {
    let mut s = Spy {
        inner: NullCpu::new(Vec::new()),
        got: Rc::new(RefCell::new(Vec::new())),
    };
    bus.invalidate_ram_writes(&mut s);
    let got = s.got.borrow().clone();
    got
}

/// `Bus::write_checked` (the translator's store helper, which checks its own code) writes the
/// RAM, where a device reads it, and stays out of the record; `Bus::write` is recorded.
#[test]
fn write_checked_lands_in_ram_and_stays_out_of_the_record() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    b.write_checked(STORE, Width::B4, 0x1122_3344).unwrap();
    assert_eq!(b.memory(STORE, 4).unwrap(), &0x1122_3344u32.to_le_bytes());
    assert_eq!(invalidated(&mut b), []);
    b.write(STORE, Width::B4, 5).unwrap();
    assert_eq!(invalidated(&mut b), [(STORE, STORE + 4)]);
}

/// A core with RAM of its own takes the record as bytes, so for it `write_checked` is recorded
/// like `write` (its own copy has the store already; the record must stay complete).
#[test]
fn write_checked_is_recorded_for_a_core_with_its_own_ram() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    b.set_ram_write_log(true);
    b.write_checked(STORE, Width::B2, 0xbeef).unwrap();
    let mut bytes = Vec::new();
    b.drain_ram_writes(&mut |a, d| bytes.push((a, d.to_vec())));
    assert_eq!(bytes, [(STORE, vec![0xef, 0xbe])]);
}

/// Ranges that overlap or touch the last one merge into it; the consumer sees the union. A
/// range that does not touch starts a new entry, and the order is kept.
#[test]
fn touching_writes_merge_into_one_range() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    b.write(STORE, Width::B4, 1).unwrap();
    b.write(STORE + 4, Width::B4, 2).unwrap(); // above, touching
    b.write(STORE - 4, Width::B4, 3).unwrap(); // below, touching (a push)
    b.write(STORE + 2, Width::B2, 4).unwrap(); // inside
    b.write(NOW, Width::B2, 5).unwrap(); // elsewhere
    b.write(STORE, Width::B1, 6).unwrap(); // touches the first range, not the last
    assert_eq!(
        invalidated(&mut b),
        [(STORE - 4, STORE + 8), (NOW, NOW + 2), (STORE, STORE + 1)]
    );
    // drained: the next quantum starts empty
    assert_eq!(invalidated(&mut b), []);
}

/// The bus's one-lookup RAM/ROM read and its cache of the last region give what the
/// full path gives: values across regions in turn, a fault for an access that leaves its region
/// or lands in no region, ROM read but not written.
#[test]
fn plain_reads_and_writes_across_regions_match_the_full_path() {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let l1i_top = 0x11a0_fffc;
    let ddr = 0x8000_0010;
    bus.write(l1i_top, Width::B4, 0x1122_3344).unwrap();
    bus.write(ddr, Width::B2, 0xbeef).unwrap();
    for _ in 0..2 {
        assert_eq!(bus.read(l1i_top, Width::B4).unwrap(), 0x1122_3344);
        assert_eq!(bus.read(l1i_top + 3, Width::B1).unwrap(), 0x11);
        assert_eq!(bus.read(l1i_top + 2, Width::B2).unwrap(), 0x1122);
        assert_eq!(bus.read(ddr, Width::B2).unwrap(), 0xbeef);
        assert_eq!(bus.read(ddr, Width::B4).unwrap(), 0xbeef);
    }
    // The last region looked up is l1i: an access running past its end, or past it, faults.
    assert_eq!(bus.read(l1i_top, Width::B4).unwrap(), 0x1122_3344);
    assert!(bus.read(l1i_top + 2, Width::B4).is_err());
    assert!(bus.read(0x11a1_0000, Width::B1).is_err());
    assert!(bus.write(l1i_top + 2, Width::B4, 0).is_err());
    assert_eq!(bus.read(l1i_top, Width::B4).unwrap(), 0x1122_3344);
    // ROM: readable (an unloaded image reads 0), not writable.
    assert_eq!(bus.read(0x0400_0000, Width::B4).unwrap(), 0);
    assert!(bus.write(0x0400_0000, Width::B4, 1).is_err());
    assert_eq!(bus.read(0x0400_0000, Width::B4).unwrap(), 0);
}

/// `Bus::write_plain_run` leaves the bus as the writes it stands for would: the same bytes
/// and the same record (compared through whole snapshots), whatever the record held before;
/// outside RAM it does nothing and says so.
#[test]
fn write_plain_run_is_the_writes_it_stands_for() {
    let a = STORE;
    let before: [&[(u32, Width)]; 6] = [
        &[],
        &[(a + 2, Width::B1)],
        &[(a + 8, Width::B4)],
        &[(a - 4, Width::B4)],
        &[(a + 1, Width::B2), (a + 64, Width::B1)],
        &[(NOW, Width::B4)],
    ];
    for prior in before {
        for len in [0usize, 1, 2, 3, 4, 5, 7, 8, 13, 16] {
            for first in [1usize, 4] {
                let data: Vec<u8> = (0..len as u8).map(|i| i.wrapping_mul(37) ^ 0x5a).collect();
                let mut x = SystemBus::new(CoreId(0), MemoryMap::bf703());
                let mut y = SystemBus::new(CoreId(0), MemoryMap::bf703());
                for bus in [&mut x, &mut y] {
                    for &(p, w) in prior {
                        bus.write(p, w, 0xab).unwrap();
                    }
                }
                // the caller's writes: the first of `first` bytes when they are there, then
                // as wide as `first` while that many are left, then single bytes
                let mut k = 0;
                while k < len {
                    let w = if first == 4 && len - k >= 4 { 4 } else { 1 };
                    let mut v = [0u8; 8];
                    v[..w].copy_from_slice(&data[k..k + w]);
                    let width = if w == 4 { Width::B4 } else { Width::B1 };
                    x.write(a + k as u32, width, u64::from_le_bytes(v)).unwrap();
                    k += w;
                }
                assert!(y.write_plain_run(a, &data, first));
                let (mut sx, mut sy) = (Vec::new(), Vec::new());
                x.snapshot(&mut sx).unwrap();
                y.snapshot(&mut sy).unwrap();
                assert!(sx == sy, "prior {prior:?} len {len} first {first}");
            }
        }
    }
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let mut s0 = Vec::new();
    b.snapshot(&mut s0).unwrap();
    assert!(!b.write_plain_run(DMA, &[1, 2, 3, 4], 4), "an MMR");
    assert!(!b.write_plain_run(0xef00_0000, &[1], 1), "the ROM");
    let mut s1 = Vec::new();
    b.snapshot(&mut s1).unwrap();
    assert!(s0 == s1);
    let mut buf = [0u8; 4];
    assert!(!b.read_plain_run(DMA, &mut buf), "an MMR");
    assert!(b.read_plain_run(STORE, &mut buf) && buf == [0; 4]);
}

/// The memory devices moved data in, noted only when asked for: not the core's own stores.
#[test]
fn dma_ranges_hold_what_devices_moved_and_nothing_else() {
    let (mut m, _) = machine(false);
    m.run_quantum();
    assert!(m.bus(CoreId(0)).dma_ranges().is_empty(), "off by default");
    let (mut m, _) = machine(false);
    m.bus_mut(CoreId(0)).record_dma(true);
    m.run_quantum();
    assert_eq!(
        m.bus(CoreId(0)).dma_ranges(),
        [(NOW, NOW + 4), (LATER, LATER + 2)]
    );
    m.bus_mut(CoreId(0)).record_dma(true);
    assert!(m.bus(CoreId(0)).dma_ranges().is_empty(), "from nothing");
}
