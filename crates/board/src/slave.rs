//! The slave core (`docs/board.md` "Two cores"): a second `SystemBus` with the
//! bootloader subset of devices as the slave's firmware sees them, the slave side of the SPI
//! link (`devices::spi::Spi` in `Role::Slave` on SPI2), the wires back to the master (a
//! [`PinMirror`]: PA4 to the master's PA6, PB2 to the master's PC5), and a core wrapped in the
//! functional ROM ([`rom::RomCore`]) whose kernel reads the master's boot stream off the link
//! ([`RomLink`]). The wiring is `docs/devices/bridge.md`'s.
//!
//! The slave runs in fixed quanta of [`QUANTUM_NS`] behind the master: the board drives the
//! master in slices and, after each, runs the slave until its clock reaches the master's
//! (`docs/board.md`, "Two cores: quantum and ordering").

use crate::scenario::Scenario;
use crate::BoardFile;
use bus::{CoreId, DeviceId, Event, MemoryMap, SystemBus};
use cpu_api::{AccessKind, Budget, Bus, BusFault, Cpu, Exit, Hooks, IrqLines, Width};
use devices::bootloader::{self, Config, Extras, Ids};
use devices::bridge::{Mirror, MirrorKind, PinMirror, RomLink, SpiLinkHandle};
use devices::gpio::{PORT_A, PORT_B, PORT_C};
use devices::spi::{Role, Spi, SpiConfig};
use rom::link::SlaveLink;
use rom::{RomCore, RomModel};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::rc::Rc;

/// The slave's core and bus.
pub const SLAVE: CoreId = CoreId(1);

/// The slave's quantum, ns (= cycles at [`crate::M1_CLOCK_HZ`]). Short against the link's
/// handshake (the master's `bfs_wait_ready` polls PA6 per block, tens of microseconds apart
/// in the reference) and long enough that the per-quantum bookkeeping stays cheap.
pub const QUANTUM_NS: u64 = 10_000;

/// The master's PA2 strap (`read_board_straps`, observed: PA2 high on the master, low on the
/// slave).
pub const STRAP_PA2: u32 = 1 << 2;

/// The slave's ready line to the master's PA6 (`devices::bridge::SLAVE_READY_PIN`).
pub const SLAVE_PA4: u32 = 1 << 4;
/// The slave's attention line to the master's PC5.
pub const SLAVE_PB2: u32 = 1 << 2;

/// The slave's DMA channels and their SEC sources: SPORT0 A/B, SPI2 TX/RX, and UART0 and UART1
/// TX/RX on DMA10 to DMA13 (HRM Table 8-2, sources 49, 50, 52, 53; Table 25-3), the same chip's
/// sources as the master's.
pub const SLAVE_DMA_SID: [(u8, u32); 8] = [
    (0, 0x1d),
    (1, 0x1f),
    (8, 0x2e),
    (9, 0x2f),
    (10, 0x31),
    (11, 0x32),
    (12, 0x34),
    (13, 0x35),
];

/// SPI2's status source on the SEC (HRM Table 9-3).
pub const SPI2_STATUS_SID: u32 = 0x2d;

type Log = BufWriter<File>;

/// Move the events `from`'s devices scheduled for `to`'s core onto `to`'s timeline, keeping
/// their due times (clamped to `to`'s clock: an event for a core that is ahead arrives late,
/// `docs/board.md` "Two cores").
pub fn move_events(from: &mut SystemBus, to: &mut SystemBus) {
    let core = to.core();
    let evs = from.timeline_mut().take_core(core);
    let tl = to.timeline_mut();
    for ev in evs {
        tl.schedule_at(ev.due, ev.core, ev.device, ev.token);
    }
}

/// The ROM link with a record of every byte the kernel took off it.
struct RecordingLink {
    inner: RomLink,
    received: Rc<RefCell<Vec<u8>>>,
}

impl SlaveLink for RecordingLink {
    fn set_ready(&mut self, bus: &mut dyn Bus, ready: bool) {
        self.inner.set_ready(bus, ready);
    }

    fn recv(&mut self, bus: &mut dyn Bus, buf: &mut [u8]) -> usize {
        let n = self.inner.recv(bus, buf);
        self.received.borrow_mut().extend_from_slice(&buf[..n]);
        n
    }
}

/// The slave core's view of its bus: a borrow per access, so the core's memory hook can
/// mirror its stores into the same bus (`docs/board.md`, "RAM").
pub struct SlaveBus {
    sys: Rc<RefCell<SystemBus>>,
}

impl Bus for SlaveBus {
    fn dcache_on(&self) -> bool {
        self.sys.borrow().dcache_on()
    }
    fn dcache(&mut self, op: &cpu_api::DcacheOp) -> cpu_api::DcacheAnswer {
        self.sys.borrow_mut().dcache(op)
    }
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.sys.borrow_mut().read(addr, width)
    }
    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.sys.borrow_mut().write(addr, width, value)
    }
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.sys.borrow_mut().fetch(addr, width)
    }
    fn poll_irq(&mut self) -> Option<IrqLines> {
        self.sys.borrow_mut().poll_irq()
    }
    fn read_untraced(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.sys.borrow_mut().read_untraced(addr, width)
    }
    fn write_untraced(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.sys.borrow_mut().write_untraced(addr, width, value)
    }
    fn model_line(&mut self, line: &str) {
        self.sys.borrow_mut().model_line(line);
    }
    fn drain_ram_writes(&mut self, sink: &mut dyn FnMut(u32, &[u8])) {
        self.sys.borrow_mut().drain_ram_writes(sink);
    }
    fn ram_windows(&mut self, sink: &mut dyn FnMut(cpu_api::RamWindow)) {
        self.sys.borrow_mut().ram_windows(sink);
    }
    fn ram_epoch(&self) -> Option<u64> {
        self.sys.borrow().ram_epoch()
    }
}

/// How the slave is wired to the master's side.
pub struct Wiring {
    pub link: SpiLinkHandle,
    /// The master's GPIO and the labels registered on it for the mirrored inputs.
    pub master_gpio: DeviceId,
    pub master_pa6_label: usize,
    pub master_attention_label: usize,
}

/// One ROM hand-over on the slave.
#[derive(Clone, Debug, PartialEq)]
pub struct SlaveHandover {
    pub handover: rom::Handover,
    /// Hand-overs the model made in the same quantum before this one (not recorded singly).
    pub skipped: u64,
    /// The slave's time (ns) at the end of the quantum it happened in.
    pub time: u64,
}

/// What the slave did, for the run result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlaveResult {
    /// Why the slave stopped (`None`: it was still running when the run ended).
    pub end: Option<String>,
    pub instructions: u64,
    /// The slave's time at the end, ns.
    pub time: u64,
    /// Every byte the boot kernel took off the link.
    pub received: Vec<u8>,
    pub handovers: Vec<SlaveHandover>,
    pub mmr_lines: u64,
    pub trace_entries: u64,
}

/// The slave board.
pub struct Slave {
    pub sys: Rc<RefCell<SystemBus>>,
    cpu: RomCore,
    bus: SlaveBus,
    pub ids: Ids,
    trace: trace::TraceWriter<Log, Log>,
    received: Rc<RefCell<Vec<u8>>>,
    handovers: Vec<SlaveHandover>,
    stubs: BTreeMap<u32, u32>,
    stop_at: Rc<RefCell<BTreeSet<u32>>>,
    hit: Rc<Cell<Option<u32>>>,
    names: BTreeMap<u32, String>,
    idle: bool,
    end: Option<String>,
    instructions: u64,
    max_instructions: u64,
}

impl Slave {
    /// Build the slave for `scenario` (the master's: straps, stubs and read masks are the
    /// board's, PA2 is cleared) on `cpu`, logging under `out/slave/`. `first_device` is the
    /// device id the subset starts at (the slave bus's own count).
    pub fn new(
        mut cpu: Box<dyn Cpu>,
        file: &BoardFile,
        scenario: &Scenario,
        names: BTreeMap<u32, String>,
        wiring: Wiring,
        out: &Path,
    ) -> Result<Slave, String> {
        let dir = out.join("slave");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let open = |name: &str| -> Result<Log, String> {
            let p = dir.join(name);
            Ok(BufWriter::with_capacity(
                1 << 20,
                File::create(&p).map_err(|e| format!("{}: {e}", p.display()))?,
            ))
        };
        let own_ram = cpu.own_ram().is_some();
        let mut sys = SystemBus::new(SLAVE, MemoryMap::bf703());
        sys.set_ram_write_log(own_ram);
        let trace = trace::TraceWriter::new(open("mmr.log")?, open("trace.log")?, names.clone());
        sys.set_mmr_hook(Some(trace.mmr_hook()));

        let mut c = Config::new();
        c.cclk_hz = crate::M1_CLOCK_HZ;
        // The straps: the master's with PA2 low (the slave), PB15 high (the master's chip
        // select released). The slave's ends of the two wires back, PA4 and
        // PB2, read high while they are inputs: the level the master's PA6 and PC5 start at,
        // so the wire agrees at both ends and the first drive low (the ROM's
        // ready, `RomLink::set_ready`) is a change the mirror reports.
        c.inputs = [
            (scenario.inputs[0] & !STRAP_PA2) | SLAVE_PA4,
            scenario.inputs[1] | (1 << 15) | SLAVE_PB2,
            scenario.inputs[2],
        ];
        c.dma_sid = SLAVE_DMA_SID.iter().copied().collect();
        c.sec_redeliver = scenario.redeliver;
        c.status_defaults = false;
        c.input_labels = vec!["bridge pb15".into()];

        let base = sys.device_count() as u16;
        let mirror_id = DeviceId(base + 8);
        let spi2_id = DeviceId(base + 5);
        let extras = Extras {
            // D7: SPI2's SPI_RDY output reaches the master through PA4 and the mirror
            spi2: Some(Box::new(
                Spi::new(
                    SpiConfig::spi2_slave(),
                    Role::Slave,
                    wiring.link.clone(),
                    DeviceId(base + 4),
                    DeviceId(base),
                )
                .with_rdy_gpio(DeviceId(base + 1), PORT_A),
            )),
            dma_paced: vec![(8, spi2_id), (9, spi2_id)],
            sec_retire_listeners: vec![(SPI2_STATUS_SID, spi2_id)],
            gpio_listeners: vec![mirror_id],
            ..Extras::default()
        };
        let ids = bootloader::install_with(&mut sys, c, extras).map_err(|e| e.to_string())?;
        if ids.spi2 != spi2_id {
            return Err("slave spi2 id".into());
        }
        let mirrors = vec![
            Mirror {
                port: PORT_A,
                bit: 4,
                kind: MirrorKind::LowWhenFer,
                target_core: CoreId(0),
                target_gpio: wiring.master_gpio,
                target_port: PORT_A,
                target_bit: 6,
                label: wiring.master_pa6_label,
                delay_ns: 0,
            },
            Mirror {
                port: PORT_B,
                bit: 2,
                kind: MirrorKind::Level,
                target_core: CoreId(0),
                target_gpio: wiring.master_gpio,
                target_port: PORT_C,
                target_bit: 5,
                label: wiring.master_attention_label,
                delay_ns: 0,
            },
        ];
        let id = sys
            .add_device(Box::new(
                PinMirror::new("slave mirror", mirrors)
                    .with_spi_rdy(wiring.link.clone(), devices::spi::SLAVE_RDY_PIN_MUX),
            ))
            .map_err(|e| e.to_string())?;
        if id != mirror_id {
            return Err("slave mirror id".into());
        }
        for &(a, m) in &scenario.read_or {
            sys.read_or(a, m);
        }
        for &(a, m) in &scenario.read_and {
            sys.read_and(a, m);
        }
        // BMODE = 2, SPI slave boot (HRM Table 35-16, `RCU_STAT.BMODE`).
        sys.mmr_init(rom::RCU0_STAT, 0x200);

        let received = Rc::new(RefCell::new(Vec::new()));
        let link = RecordingLink {
            inner: RomLink::new(wiring.link),
            received: received.clone(),
        };
        let sys = Rc::new(RefCell::new(sys));
        let stop_at: Rc<RefCell<BTreeSet<u32>>> = Rc::new(RefCell::new(BTreeSet::new()));
        let hit: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
        let (y1, s1, h1) = (sys.clone(), stop_at.clone(), hit.clone());
        let mut fe = trace.func_entry_hook();
        cpu.set_hooks(Hooks {
            mem: Some(Box::new(move |a: &cpu_api::MemAccess| {
                if own_ram && matches!(a.kind, AccessKind::Store) {
                    let _ = y1.borrow_mut().mirror_store(a.addr, a.width, a.value);
                }
            })),
            func_entry: Some(Box::new(move |pc: u32| {
                fe(pc);
                if h1.get().is_none() && s1.borrow().contains(&pc) {
                    h1.set(Some(pc));
                }
            })),
            ..Hooks::none()
        });
        let model = RomModel::new()
            .with_i64_div_remainder(file.rom_i64_div_remainder)
            .with_link(Box::new(link));
        let mut cpu = RomCore::new(cpu, model);
        if !cpu.has_traps() {
            return Err("the slave core does not support the ROM trap range".into());
        }
        cpu.reset(rom::ENTRY_RESET);
        let bus = SlaveBus { sys: sys.clone() };
        Ok(Slave {
            sys,
            cpu,
            bus,
            ids,
            trace,
            received,
            handovers: Vec::new(),
            stubs: scenario.stubs.iter().map(|(&a, s)| (a, s.value)).collect(),
            stop_at,
            hit,
            names,
            idle: false,
            end: None,
            instructions: 0,
            max_instructions: u64::MAX,
        })
    }

    /// Stop the slave at the entry of any of these functions (by name; unknown names are an
    /// error). The stop takes effect at the end of the quantum the entry falls in.
    pub fn set_stop_at(&mut self, names: &[&str]) -> Result<(), String> {
        let mut s = self.stop_at.borrow_mut();
        for n in names {
            let a = self
                .names
                .iter()
                .find(|(_, v)| v.as_str() == *n)
                .map(|(a, _)| *a)
                .ok_or_else(|| format!("slave stop: no function `{n}`"))?;
            s.insert(a);
        }
        Ok(())
    }

    /// End the slave after this many instructions.
    pub fn set_max_instructions(&mut self, n: u64) {
        self.max_instructions = n;
    }

    /// The slave's clock, ns.
    pub fn now(&self) -> u64 {
        self.sys.borrow().timeline().now()
    }

    /// Whether the slave has stopped.
    pub fn ended(&self) -> bool {
        self.end.is_some()
    }

    /// Events from the master's side for the slave's devices.
    pub fn deliver(&mut self, events: Vec<Event>) {
        let mut sys = self.sys.borrow_mut();
        let tl = sys.timeline_mut();
        for ev in events {
            tl.schedule_at(ev.due, ev.core, ev.device, ev.token);
        }
    }

    /// Run quanta until the slave's clock reaches `limit` (or it stops). Returns the events
    /// its devices scheduled for the master's side, in firing order.
    pub fn run_until(&mut self, limit: u64) -> Vec<Event> {
        let mut out = Vec::new();
        while self.end.is_none() && self.now() < limit {
            self.quantum(limit);
            out.extend(self.sys.borrow_mut().timeline_mut().take_core(CoreId(0)));
        }
        out
    }

    /// One quantum ending no later than `limit`: [`QUANTUM_NS`], cut at the next due event
    /// (as `bus::Machine::run_quantum`).
    fn quantum(&mut self, limit: u64) {
        let now = self.now();
        let next = self.sys.borrow().timeline().peek_due();
        let mut q_end = now.saturating_add(QUANTUM_NS).min(limit);
        if let Some(due) = next {
            q_end = q_end.min(due.max(now));
        }
        if self.idle {
            // Idle: the clock moves to the next event or the limit; the core follows.
            let to = next.map_or(limit, |d| d.max(now).min(limit));
            if to > now {
                self.cpu.advance_idle(to - now);
                self.sys.borrow_mut().timeline_mut().set_now(to);
            }
            self.fire_due();
            return;
        }
        if q_end > now {
            let before = self.cpu.model().handovers();
            let (used, exit) = self.cpu.run(&mut self.bus, Budget::cycles(q_end - now));
            self.instructions += used;
            self.record_handovers(before, q_end);
            self.on_exit(exit);
            self.sys.borrow_mut().timeline_mut().set_now(q_end);
        }
        self.fire_due();
        if let Some(pc) = self.hit.get() {
            let name = self.names.get(&pc).cloned().unwrap_or_default();
            self.end
                .get_or_insert(format!("slave stop at {name} {pc:08x}"));
        }
        if self.instructions >= self.max_instructions {
            self.end.get_or_insert("slave instruction limit".into());
        }
    }

    fn record_handovers(&mut self, before: u64, time: u64) {
        let after = self.cpu.model().handovers();
        if after == before {
            return;
        }
        if let Some(h) = self.cpu.model().last_handover() {
            self.handovers.push(SlaveHandover {
                handover: h,
                skipped: after - before - 1,
                time,
            });
        }
    }

    fn on_exit(&mut self, exit: Exit) {
        match exit {
            Exit::Budget => {}
            Exit::Idle => self.idle = true,
            Exit::Breakpoint(pc) => {
                let stop = self.cpu.stop().map(|s| format!("{:?}", s.reason));
                match (stop, self.stubs.get(&pc)) {
                    (Some(_), Some(&v)) => {
                        // A ROM routine the scenario stubs on the master, stubbed the same.
                        self.trace.line(&format!("stub {pc:08x}"));
                        let r = self.cpu.regs_mut();
                        r.r[0] = v;
                        r.pc = r.rets;
                    }
                    (Some(why), None) => self.end = Some(format!("slave rom stop {pc:08x}: {why}")),
                    (None, _) => self.end = Some(format!("slave breakpoint at {pc:08x}")),
                }
            }
            Exit::Halt(r) => self.end = Some(format!("slave halt: {r:?}")),
            Exit::Fault(e) => {
                self.end = Some(format!(
                    "slave fault at {:08x}: {:?} ({:?})",
                    e.pc, e.cause, e.addr
                ))
            }
        }
    }

    /// Fire the slave's due events on its bus, wake an idle core on a raised interrupt and
    /// drop translations DMA overwrote (as `bus::Machine::fire_due`). Events for the master
    /// stay queued for [`Slave::run_until`] to hand over.
    fn fire_due(&mut self) {
        let mut sys = self.sys.borrow_mut();
        let now = sys.timeline().now();
        let mut keep = Vec::new();
        while let Some(ev) = sys.timeline_mut().pop_due(now) {
            if ev.core == SLAVE {
                sys.fire(ev.device, ev.token);
            } else {
                keep.push(ev);
            }
        }
        for ev in keep {
            sys.timeline_mut()
                .schedule_at(ev.due, ev.core, ev.device, ev.token);
        }
        if self.idle && sys.irq_dirty() {
            self.idle = false;
        }
        sys.invalidate_ram_writes(&mut self.cpu);
    }

    /// The slave's registers.
    pub fn regs(&self) -> &cpu_api::Regs {
        self.cpu.regs()
    }

    /// Flush the logs and report.
    pub fn finish(self, end_if_running: Option<String>) -> Result<SlaveResult, String> {
        let time = self.now();
        let mmr_lines = self.trace.mmr_count();
        let trace_entries = self.trace.entry_count();
        let received = self.received.borrow().clone();
        let (end, instructions, handovers) = (
            self.end.or(end_if_running),
            self.instructions,
            self.handovers,
        );
        drop(self.cpu);
        drop(self.bus);
        drop(self.sys);
        self.trace
            .finish()
            .map_err(|e| format!("slave trace: {e}"))?;
        Ok(SlaveResult {
            end,
            instructions,
            time,
            received,
            handovers,
            mmr_lines,
            trace_entries,
        })
    }
}

#[cfg(test)]
mod uart_dma_tests {
    use super::*;

    /// The slave's UART DMA channels raise the same sources as the master's (one chip type):
    /// without them a UART0 TX transfer on the slave never interrupts.
    #[test]
    fn the_slaves_uart_dma_channels_have_the_chips_sources() {
        let master = devices::bootloader::Config::new().dma_sid;
        let slave: std::collections::BTreeMap<u8, u32> = SLAVE_DMA_SID.iter().copied().collect();
        for ch in 10..=13u8 {
            assert_eq!(slave.get(&ch), master.get(&ch), "DMA{ch}");
        }
        assert_eq!(slave[&10], 0x31);
    }
}
