//! A synthetic machine as a window platform, for the tests of the debugger, the GDB server and
//! rewind: any `bus::Machine` behind `frontend::platform::Platform`, no firmware and no display.
//! And a guest for the GDB tests, `gdb_guest/guest.c`, our own, on both cores: a loop that counts,
//! calls `work` (which calls `square`) and adds to a total. The slave's counter starts at 0x100,
//! so the cores differ.
#![allow(dead_code)]

use bus::{CoreId, Machine, MemoryMap, Progress, SystemBus};
use cpu_api::Cpu;
use frontend::debug::{set_watches, take_watch_stop, Breakpoints, Stop, WatchPoint};
use frontend::platform::{Frame, Input, Platform, PlatformError, Power, Saved, LEDS};

/// The machine's whole snapshot.
pub fn snapshot(m: &Machine) -> Vec<u8> {
    let mut v = Vec::new();
    m.snapshot(&mut v).expect("snapshot");
    v
}

/// The synthetic machine as a window platform, its debugger side as `OsPlatform`'s (the
/// breakpoints and watchpoints of `frontend::debug`, a stop kept for `take_break` and
/// `take_watch`, the cores stepped off their breakpoints at the next run). A scripted slave
/// (`cpu_api::null`) takes neither: it accepts any list and holds none.
pub struct Synth {
    pub m: Machine,
    pub bps: Breakpoints,
    scripted_slave: bool,
    hit: Option<(usize, u32)>,
    watch: Option<frontend::debug::WatchStop>,
    leave: bool,
}

impl Synth {
    pub fn new(m: Machine, scripted_slave: bool) -> Synth {
        Synth {
            m,
            scripted_slave,
            bps: Breakpoints::new(2),
            hit: None,
            watch: None,
            leave: false,
        }
    }
}

impl Platform for Synth {
    fn name(&self) -> String {
        "synthetic".into()
    }
    fn guest_ns(&self) -> u64 {
        self.m.now_ns()
    }
    fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
        if std::mem::take(&mut self.leave) {
            let left = self.bps.leave(&mut self.m);
            if let Some(w) = take_watch_stop(&mut self.m) {
                (self.watch, self.leave) = (Some(w), true);
                return Ok(());
            }
            if let Some(Stop::Hit { core, pc }) = left {
                (self.hit, self.leave) = (Some((core, pc)), true);
                return Ok(());
            }
        }
        let until = self.m.now_ns() + ns;
        match self.m.run_until(until) {
            Progress::Breakpoint { core, .. } => {
                let core = usize::from(core.0);
                if let Some(w) = take_watch_stop(&mut self.m) {
                    (self.watch, self.leave) = (Some(w), true);
                } else if let Some(pc) = self.bps.hit_at(&self.m, core) {
                    (self.hit, self.leave) = (Some((core, pc)), true);
                }
                Ok(())
            }
            Progress::Stuck => Err(PlatformError::Failed("stuck".into())),
            _ => Ok(()),
        }
    }
    fn frame(&self) -> Frame {
        frontend::fake::FakePlatform::new().frame()
    }
    fn leds(&self) -> [u16; LEDS] {
        [0; LEDS]
    }
    fn power(&self) -> Power {
        Power::default()
    }
    fn push_input(&mut self, _input: Input) {}
    fn pull_audio(&mut self, _out: &mut Vec<[f32; 2]>) -> u32 {
        0
    }
    fn set_breakpoints(&mut self, core: usize, addrs: &[u32]) -> Result<(), PlatformError> {
        if core == 1 && self.scripted_slave {
            return Ok(());
        }
        self.bps
            .set(&mut self.m, core, addrs)
            .map_err(PlatformError::Failed)?;
        self.leave = true;
        Ok(())
    }
    fn step_instruction(&mut self, core: usize) -> Result<Option<(usize, u32)>, PlatformError> {
        let s = self.bps.step(&mut self.m, core);
        self.leave = true;
        if let Some(w) = take_watch_stop(&mut self.m) {
            self.watch = Some(w);
            return Ok(None);
        }
        match s {
            Stop::Stepped => Ok(None),
            Stop::Hit { core, pc } => Ok(Some((core, pc))),
            other => Err(PlatformError::Failed(format!("{other:?}"))),
        }
    }
    fn take_break(&mut self) -> Option<(usize, u32)> {
        self.hit.take()
    }
    fn set_watchpoints(&mut self, core: usize, l: &[WatchPoint]) -> Result<(), PlatformError> {
        if core == 1 && self.scripted_slave {
            return Ok(());
        }
        set_watches(&mut self.m, core, l).map_err(PlatformError::Failed)
    }
    fn take_watch(&mut self) -> Option<frontend::debug::WatchStop> {
        self.watch.take()
    }
    fn machine(&self) -> Option<&Machine> {
        Some(&self.m)
    }
    fn machine_mut(&mut self) -> Option<&mut Machine> {
        Some(&mut self.m)
    }
    // rewind: the machine's whole snapshot, the quantum a stop suspended, the leave
    fn rewind_save(&mut self, _prev: Option<&Saved>) -> Result<Saved, PlatformError> {
        let bytes = snapshot(&self.m);
        Ok(Saved {
            guest_ns: self.m.now_ns(),
            bytes: bytes.len(),
            new_bytes: bytes.len(),
            data: Box::new((bytes, self.m.suspension(), self.leave)),
        })
    }
    fn rewind_load(&mut self, s: &Saved) -> Result<(), PlatformError> {
        type Data = (Vec<u8>, Option<bus::Suspension>, bool);
        let (bytes, susp, leave) = s.data.downcast_ref::<Data>().expect("Synth's");
        self.m
            .restore(&mut bytes.as_slice())
            .map_err(|e| PlatformError::Failed(e.to_string()))?;
        self.m.set_suspension(*susp);
        (self.leave, self.hit, self.watch) = (*leave, None, None);
        Ok(())
    }
    fn rewind_position(&self) -> u64 {
        (0..2).map(|c| self.m.core_cycles(CoreId(c))).sum()
    }
    fn rewind_landed(&mut self, at_stop: bool) {
        self.leave = at_stop;
    }
}

pub const TEXT: u32 = 0x11a0_0000;
/// Where `.text` lies in `guest.elf`, and its length.
pub const TEXT_AT: usize = 0x7c;
const TEXT_LEN: usize = 0x9c;
/// `counter`; `total` is the word after it.
pub const COUNTER: u32 = 0x1180_0000;
const STACK: u32 = 0x1180_7ff0;

/// The guest's ELF file (`gdb_guest/README.md` says how it was made).
pub fn elf() -> Vec<u8> {
    let h: String = include_str!("../gdb_guest/guest.elf.hex")
        .split_whitespace()
        .collect();
    gdb::packet::from_hex(h.as_bytes()).expect("hex")
}

/// Both cores at the guest's entry.
pub fn guest_machine() -> Machine {
    guest_machine_with(false)
}

/// [`guest_machine`]; with `drift` each core counts its instructions as the translator's wait
/// loop skipping can (`Drifting`).
pub fn guest_machine_with(drift: bool) -> Machine {
    let elf = elf();
    let mut m = Machine::new(10_000);
    for c in 0..2u32 {
        let mut b = SystemBus::new(CoreId(c as u8), MemoryMap::bf703_with_ddr(0x1000));
        b.load(TEXT, &elf[TEXT_AT..TEXT_AT + TEXT_LEN])
            .expect("load");
        b.load(COUNTER, &(c * 0x100).to_le_bytes()).expect("load");
        let mut cpu = cpu_bf::interp::Interp::new();
        cpu.reset(TEXT);
        let r = cpu.regs_mut();
        (r.sp, r.usp, r.fp) = (STACK, STACK, STACK);
        let cpu: Box<dyn Cpu> = if drift {
            Box::new(Drifting {
                cpu: Box::new(cpu),
                restores: 0,
            })
        } else {
            Box::new(cpu)
        };
        m.add_core(cpu, b, 20_000_000);
    }
    m.reset_devices();
    m
}

/// A core whose instruction count is not the same at the same point of two replays, as the
/// translator's on the OS board (its count after a restore depends on which wait loops it
/// skipped since): each restore adds 1000 to it. Everything else is the core's.
pub struct Drifting {
    cpu: Box<dyn Cpu>,
    restores: u64,
}

impl Cpu for Drifting {
    fn reset(&mut self, entry: u32) {
        self.cpu.reset(entry)
    }
    fn run(&mut self, bus: &mut dyn cpu_api::Bus, budget: cpu_api::Budget) -> (u64, cpu_api::Exit) {
        self.cpu.run(bus, budget)
    }
    fn raise(&mut self, ivg: cpu_api::Ivg) {
        self.cpu.raise(ivg)
    }
    fn lower(&mut self, ivg: cpu_api::Ivg) {
        self.cpu.lower(ivg)
    }
    fn regs(&self) -> &cpu_api::Regs {
        self.cpu.regs()
    }
    fn regs_mut(&mut self) -> &mut cpu_api::Regs {
        self.cpu.regs_mut()
    }
    fn cycles(&self) -> u64 {
        self.cpu.cycles()
    }
    fn advance_idle(&mut self, cycles: u64) {
        self.cpu.advance_idle(cycles)
    }
    fn snapshot(&self, w: &mut dyn std::io::Write) -> std::io::Result<()> {
        self.cpu.snapshot(w)
    }
    fn restore(&mut self, r: &mut dyn std::io::Read) -> std::io::Result<()> {
        self.restores += 1;
        self.cpu.restore(r)
    }
    fn set_hooks(&mut self, hooks: cpu_api::Hooks) {
        self.cpu.set_hooks(hooks)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self.cpu.as_any()
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self.cpu.as_any_mut()
    }
    fn set_traps(&mut self, slot: cpu_api::TrapSlot, traps: cpu_api::Traps) -> bool {
        self.cpu.set_traps(slot, traps)
    }
    fn traps(&self, slot: cpu_api::TrapSlot) -> &cpu_api::Traps {
        self.cpu.traps(slot)
    }
    fn instructions(&self) -> Option<u64> {
        Some(self.cpu.instructions()? + 1000 * self.restores)
    }
    fn invalidate(&mut self, start: u32, end: u32) {
        self.cpu.invalidate(start, end)
    }
    fn set_step_controller(
        &mut self,
        controller: Option<Box<dyn cpu_api::StepController>>,
    ) -> bool {
        self.cpu.set_step_controller(controller)
    }
    fn set_trap_service(&mut self, service: Option<cpu_api::TrapService>) -> bool {
        self.cpu.set_trap_service(service)
    }
    fn set_watches(&mut self, watches: cpu_api::Watches) -> bool {
        self.cpu.set_watches(watches)
    }
    fn take_watch_hit(&mut self) -> Option<cpu_api::WatchHit> {
        self.cpu.take_watch_hit()
    }
}
