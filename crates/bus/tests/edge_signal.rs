//! `Machine::set_edge_signal`: a flag a device raises ends the running turn and the
//! quantum there, but only while no earlier core is running.

use bus::{CoreId, Device, DeviceCtx, Machine, MemoryMap, MmrWrite, Range, SystemBus};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Cpu, Width};
use std::cell::Cell;
use std::io::{Read, Write};
use std::rc::Rc;

const MHZ: u64 = 1_000_000;
const BASE: u32 = 0x2004_3000;

/// A register whose write raises the flag (a bridge wire leaving rest, in the board).
struct Edge(Rc<Cell<bool>>);

impl Device for Edge {
    fn name(&self) -> &str {
        "edge"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(BASE, 4)]
    }

    fn write(&mut self, _ctx: &mut DeviceCtx<'_>, _addr: u32, _w: Width, _v: u64) -> MmrWrite {
        self.0.set(true);
        MmrWrite::Handled
    }

    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }

    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// Core 0 and core 1 at 400 MHz; core `writer` writes the register after 2 us, the other
/// runs `other`. 10 us quanta.
fn machine(writer: usize, other: Vec<Op>, signal: bool) -> (Machine, Rc<Cell<bool>>) {
    let flag = Rc::new(Cell::new(false));
    let mut m = Machine::new(10_000);
    for core in 0..2u8 {
        let mut bus = SystemBus::new(CoreId(core), MemoryMap::bf703_with_ddr(0x1000));
        bus.add_device(Box::new(Edge(flag.clone()))).unwrap();
        let ops = if usize::from(core) == writer {
            vec![
                Op::Delay(800), // 2 us at 400 MHz
                Op::Write {
                    addr: BASE,
                    width: Width::B4,
                    value: 1,
                },
                Op::Delay(40_000_000),
            ]
        } else {
            other.clone()
        };
        let mut cpu = NullCpu::new(ops);
        cpu.reset(0);
        m.add_core(Box::new(cpu), bus, 400 * MHZ);
    }
    m.reset_devices();
    if signal {
        m.set_edge_signal(Some(flag.clone()));
    }
    (m, flag)
}

fn ns(m: &Machine, core: u8) -> u64 {
    bus::clock::cycles_to_ns_ceil(m.core_cycles(CoreId(core)), 400 * MHZ)
}

#[test]
fn the_first_core_yields_at_the_edge_and_the_quantum_ends_there() {
    let (mut m, flag) = machine(0, vec![Op::Delay(100), Op::Jump(0)], true);
    m.run_quantum();
    let at = m.now_ns();
    assert!((2_000..2_100).contains(&at), "quantum ended at {at}");
    assert_eq!(ns(&m, 0), at);
    // core 1 ran only up to the edge (its last `Delay(100)`, 250 ns, may end past it), not
    // to the 10 us quantum end
    assert!(ns(&m, 1) < at + 250, "core 1 at {}", ns(&m, 1));
    assert_eq!(m.stats().edge_yields, 1);
    assert!(!flag.get(), "cleared after the turn");
    // the next quantum is a full one
    m.run_quantum();
    assert_eq!(m.now_ns(), at + 10_000);
    assert_eq!(m.stats().edge_yields, 1);
}

#[test]
fn an_edge_after_an_earlier_core_ran_waits_for_the_quantum_end() {
    // core 0 already ran to the quantum's end: core 1's edge cannot end the quantum early
    let (mut m, _flag) = machine(1, vec![Op::Delay(100), Op::Jump(0)], true);
    m.run_quantum();
    assert_eq!(m.now_ns(), 10_000);
    assert_eq!(m.stats().edge_yields, 0);
}

#[test]
fn an_edge_on_the_second_core_ends_the_quantum_while_the_first_idles() {
    let (mut m, _flag) = machine(1, vec![Op::Idle], true);
    m.run_quantum();
    let at = m.now_ns();
    assert!((2_000..2_100).contains(&at), "quantum ended at {at}");
    assert_eq!(m.stats().edge_yields, 1);
}

#[test]
fn without_the_signal_the_flag_changes_nothing() {
    let (mut m, flag) = machine(0, vec![Op::Delay(100), Op::Jump(0)], false);
    m.run_quantum();
    assert_eq!(m.now_ns(), 10_000);
    assert_eq!(m.stats().edge_yields, 0);
    assert!(flag.get());
}
