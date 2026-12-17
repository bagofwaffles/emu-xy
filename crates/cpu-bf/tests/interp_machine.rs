//! The interpreter inside `bus::Machine` with the `trace` writer: a scripted device raises an
//! interrupt from a scheduled event, the `mmr.log` and `trace.log` text matches the reference boot
//! emulator's format, two cores run at different clocks, and the machine snapshot round-trips.
mod harness;

use std::collections::BTreeMap;
use std::io::{Read, Write};

use bus::{
    CoreId, Device, DeviceCtx, Machine, MemoryMap, MmrRead, MmrWrite, Progress, Range, SystemBus,
};
use cpu_api::{Cpu, Hooks, Ivg, Width};
use cpu_bf::interp::Interp;
use harness::*;
use trace::TraceWriter;

/// Ticks every `period_ns` from `first_ns`: asserts IVG11 and logs; a write to +0 acknowledges
/// (deasserts); +4 reads as 0x55.
struct Ticker {
    first_ns: u64,
    period_ns: u64,
}

impl Device for Ticker {
    fn name(&self) -> &str {
        "ticker"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(0x2004_3000, 0x100)]
    }
    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        ctx.schedule(self.first_ns, 1);
    }
    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        if addr == 0x2004_3004 {
            MmrRead::Value(0x55)
        } else {
            MmrRead::Backing
        }
    }
    fn write(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        addr: u32,
        _width: Width,
        _value: u64,
    ) -> MmrWrite {
        if addr == 0x2004_3000 {
            ctx.set_irq(Ivg::SEC, false);
            MmrWrite::Handled
        } else {
            MmrWrite::Backing
        }
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, _token: u64) {
        ctx.log("timer0 tick");
        ctx.set_irq(Ivg::SEC, true);
        ctx.schedule(self.period_ns, 1);
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// A core with `program` loaded into a `SystemBus` with the BF703 map (DDR shrunk so the
/// snapshot stays small).
fn core(id: u8, program: &str) -> Option<(Interp, SystemBus, Program)> {
    let prog = match assemble(program) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIPPED: {e}");
            return None;
        }
    };
    let mut bus = SystemBus::new(CoreId(id), MemoryMap::bf703_with_ddr(0x1000));
    bus.load(CODE_BASE, &prog.bytes).expect("load");
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
    cpu.regs_mut().fp = STACK_TOP;
    Some((cpu, bus, prog))
}

#[test]
fn device_interrupt_wakes_idle_core_and_trace_matches() {
    let Some((mut cpu, mut bus, prog)) = core(0, "irq_idle") else {
        return;
    };
    let isr = prog.sym("isr");
    let helper = prog.sym("helper");
    let names: BTreeMap<u32, String> = [(helper, "helper".to_string())].into_iter().collect();
    let tw = TraceWriter::new(Vec::new(), Vec::new(), names);
    bus.set_mmr_hook(Some(tw.mmr_hook()));
    cpu.set_hooks(Hooks {
        mmr: Some(tw.mmr_hook()),
        func_entry: Some(tw.func_entry_hook()),
        ..Hooks::none()
    });
    bus.add_device(Box::new(Ticker {
        first_ns: 2_000,
        period_ns: 3_000,
    }))
    .unwrap();
    let mut m = Machine::new(1_000);
    let id = m.add_core(Box::new(cpu), bus, 400_000_000);
    m.reset_devices();
    let p = m.run_until(9_500);
    assert!(
        matches!(p, Progress::Ran | Progress::TimeSkipped { .. }),
        "{p:?}"
    );
    let regs = m.cpu(id).regs().clone();
    assert_eq!(regs.r[7], 3, "ticks at 2, 5 and 8 us");
    assert_eq!(regs.r[6], 3, "helper called each time");
    assert_eq!(regs.r[2], 0x55, "status read through the bus");
    assert_eq!(regs.ipend, 0, "every handler returned");
    drop(m);
    let (mmr, func) = tw.finish().unwrap();
    let mmr = String::from_utf8(mmr).unwrap();
    let expected_tick = format!(
        "timer0 tick\ninterrupt 11 -> {isr:08x}\nw 20043000/4=1\nr 20043004/4=55\nrti\nidle\n"
    );
    let expected = format!(
        "w 1fc0202c/4={isr:x}\nw 1fc02104/4=800\nrti\nidle\n{expected_tick}{expected_tick}{expected_tick}"
    );
    assert_eq!(mmr, expected);
    let func = String::from_utf8(func).unwrap();
    assert_eq!(func, "helper\t8\nhelper\t14\nhelper\t20\n");
}

#[test]
fn two_cores_at_different_clocks() {
    let Some((cpu0, bus0, _)) = core(0, "count") else {
        return;
    };
    let Some((cpu1, bus1, _)) = core(1, "count") else {
        return;
    };
    let mut m = Machine::new(1_000);
    let c0 = m.add_core(Box::new(cpu0), bus0, 400_000_000);
    let c1 = m.add_core(Box::new(cpu1), bus1, 200_000_000);
    m.reset_devices();
    assert_eq!(m.run_until(100_000), Progress::Ran);
    assert_eq!(m.now_ns(), 100_000);
    assert_eq!(m.core_cycles(c0), 40_000);
    assert_eq!(m.core_cycles(c1), 20_000);
    // One cycle per instruction: R0 is half the instruction count (two per iteration, the
    // first `R0 = 0` aside).
    let r0 = u64::from(m.cpu(c0).regs().r[0]);
    let r1 = u64::from(m.cpu(c1).regs().r[0]);
    assert!(
        (r0 * 2 + 1).abs_diff(40_000) <= 2,
        "core0 ran {r0} iterations"
    );
    assert!(
        (r1 * 2 + 1).abs_diff(20_000) <= 2,
        "core1 ran {r1} iterations"
    );
}

#[test]
fn machine_snapshot_round_trip() {
    let Some((cpu, bus, _)) = core(0, "count") else {
        return;
    };
    let mut m = Machine::new(1_000);
    let c0 = m.add_core(Box::new(cpu), bus, 400_000_000);
    m.reset_devices();
    m.run_until(5_000);
    let mut snap = Vec::new();
    m.snapshot(&mut snap).unwrap();
    let r_before = m.cpu(c0).regs().clone();
    m.run_until(10_000);
    let mut s = snap.as_slice();
    m.restore(&mut s).unwrap();
    assert_eq!(m.cpu(c0).regs(), &r_before);
    assert_eq!(m.now_ns(), 5_000);
    let mut again = Vec::new();
    m.snapshot(&mut again).unwrap();
    assert_eq!(again, snap, "restore then snapshot is the identity");
    m.run_until(10_000);
    assert_eq!(m.core_cycles(c0), 4_000);
}
