//! Resets of the OS board (`docs/board.md`, "Resets"): the system
//! reset the guest asks for (the watchdog through the SEC's fault interface, `RCU0_CTL.SYSRST`)
//! and the input script's `reset system`, `reset hardware` and `power cycle`.
//!
//! The RCU (`devices::rcu`) puts each request on its `ResetSignal`; the board takes it after the
//! quantum in which it was made (within a quantum of the request: the cores' turns are not cut
//! at it) and performs it here:
//!
//! 1. **Every unit to its power-on state.** A scratch board is built from the same board file
//!    and the same images, with its clock at the present and its timeline's sequence numbers
//!    following this one's, so its devices are what a power-on at this time gives (their own
//!    `reset` ran then). Each bus takes the scratch bus's state beside RAM
//!    (`SystemBus::restore_with`): devices, MMR backing store, interrupt lines; the machine
//!    takes the scratch timeline (the power-on events). This is the snapshot path the window's
//!    fast start and `--restore` use, so a device is reset exactly as far as its snapshot
//!    reaches. Both chips are reset together (assumed: the slave is booted by the master over
//!    the bridge, so a master reset that left the slave running would leave nothing to boot
//!    it; the board does not model the slave's reset wiring). The slave's reset is a hardware
//!    reset in every case.
//! 2. **What survives**, put back after: the SPI flash's and the eMMC's contents (their
//!    programs, erases and writes), the input script's events still to come (the PSoC and
//!    Nordic links' queues with their applied inputs, and the resets), the RTCs except on a
//!    power cycle (HRM Table 35-4: no reset touches the RTC; each keeps its state and events),
//!    and the USB
//!    host at the cable (its state, its script and its events; the controller itself is reset
//!    by its own `reset`, HRM ch. 28's register reset values). On a system reset the master's
//!    RCU keeps its registers as `rcu::Rcu::system_reset` gives them (HRM Table 35-4: `BCODE`,
//!    `STAT`, `CRCTL`; `MSG`; `CTL.SRSTREQEN`).
//! 3. **Memory.** A system or hardware reset keeps L1, L2 and DDR ([`ResetMemory::Kept`],
//!    the default; `[os] reset_memory = "lost"` zeroes them instead); a power cycle zeroes
//!    them. Then the boot ROM's memory initialisation runs on each chip as its `BCODE` says
//!    (`rom::preboot`: L2 and the L1 of HRM Table 36-11 zeroed unless `NOMEMINIT`): the master's
//!    kept `BCODE` after a system reset, 0 after a hardware reset or power cycle and on the
//!    slave, and the registers its preboot leaves (`rom::preboot::registers`, `RCU_MSG.L2INIT`
//!    unless `NOMEMINIT`).
//! 4. **The cores** restart at the reset vector through the ROM model (`Cpu::reset`, as at
//!    power-on; the translator drops its code), and run.
//!
//! The progress marks (`Observers`) start the new boot afresh: the bootloader's name table
//! again, every function entry new, the stall window from the reset.
//!
//! The reset is logged ([`ResetEntry`], `reset.log` and `os_report.txt`). A reset the slave's
//! RCU requests is logged and not performed (the slave's own reset path is not modelled).

use crate::os::{cores_of, ids, Observers, OsBoard, MASTER, SLAVE};
use bus::{CoreId, Device, DeviceId, Timeline};
use cpu_api::null::NullCpu;
use cpu_api::Cpu;
use devices::dma::Token;
use devices::rcu::{Rcu, ResetCause, ResetRequest, ResetSignal};
use devices::script::ResetKind;

/// What a system or hardware reset does to L1, L2 and DDR before the boot ROM's own
/// initialisation (`[os] reset_memory`). The HRM's reset tables list functional units, not
/// memory contents; a reset that keeps power keeps the SRAMs, and the DDR holds its contents
/// for the few microseconds the DMC is without refresh, so [`ResetMemory::Kept`] is the
/// default. waffle-boot's L1 scratch retention across a system reset is open on its side and
/// will be settled on hardware; `"lost"` lets it test the other answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResetMemory {
    /// Contents kept (the default).
    #[default]
    Kept,
    /// Contents lost (read as zeros), as after a power cycle.
    Lost,
}

impl ResetMemory {
    /// From `[os] reset_memory`.
    pub fn parse(s: &str) -> Result<ResetMemory, String> {
        match s {
            "kept" => Ok(ResetMemory::Kept),
            "lost" => Ok(ResetMemory::Lost),
            o => Err(format!("[os] reset_memory `{o}` is not `kept` or `lost`")),
        }
    }
}

/// One reset the board performed (or, for the slave, did not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetEntry {
    /// When the board performed it, guest ns (the turn end after the request).
    pub at_ns: u64,
    /// When it was requested, guest ns.
    pub requested_ns: u64,
    /// Which chip asked.
    pub core: CoreId,
    /// What was done.
    pub kind: ResetKind,
    /// Why.
    pub cause: ResetCause,
    /// Whether the board performed it.
    pub performed: bool,
}

impl ResetEntry {
    /// The `reset.log` line: `<ns> <kind> <cause> requested <ns>`, the slave's marked.
    pub fn line(&self) -> String {
        let kind = match self.kind {
            ResetKind::System => "system",
            ResetKind::Hardware => "hardware",
            ResetKind::PowerCycle => "power-cycle",
        };
        let who = if self.core == SLAVE {
            if self.performed {
                " slave"
            } else {
                " slave (not performed)"
            }
        } else {
            ""
        };
        format!(
            "{} {kind} {} requested {}{who}",
            self.at_ns,
            self.cause.label(),
            self.requested_ns
        )
    }
}

/// `reset.log`'s file name.
pub const RESET_LOG: &str = "reset.log";

/// The board's reset state: what it needs to build the power-on state again, the RCUs'
/// request outputs, and the log.
pub struct Resets {
    /// The board file and the flash file's bytes the board was built from.
    pub(crate) file: crate::BoardFile,
    pub(crate) flash: Vec<u8>,
    /// Each chip's RCU: its request output and its device id.
    pub(crate) signals: [ResetSignal; 2],
    pub(crate) rcu: [DeviceId; 2],
    /// Each chip's RTC (kept across every reset but a power cycle).
    pub(crate) rtc: [DeviceId; 2],
    pub(crate) memory: ResetMemory,
    pub(crate) log: Vec<ResetEntry>,
}

impl OsBoard {
    /// The resets so far.
    pub fn resets(&self) -> &[ResetEntry] {
        &self.resets.log
    }

    /// `reset.log`'s text: one [`ResetEntry::line`] per reset.
    pub fn reset_log(&self) -> String {
        self.resets.log.iter().map(|e| e.line() + "\n").collect()
    }

    /// After a quantum: perform the reset a chip's RCU asked for, if any. `Err` if the board
    /// could not be rebuilt (it was built once from the same file, so it does not happen).
    pub(crate) fn service_resets(&mut self) -> Result<(), String> {
        if let Some(r) = self.resets.signals[1].take() {
            self.resets.log.push(ResetEntry {
                at_ns: self.m.now_ns(),
                requested_ns: r.at_ns,
                core: SLAVE,
                kind: r.cause.kind(),
                cause: r.cause,
                performed: false,
            });
        }
        match self.resets.signals[0].take() {
            Some(r) => self.perform_reset(r),
            None => Ok(()),
        }
    }

    fn perform_reset(&mut self, req: ResetRequest) -> Result<(), String> {
        let kind = req.cause.kind();
        let now = self.m.now_ns();
        let d = DeviceId;

        // What survives, taken now. The card's volatile cache does not (the card is reset
        // with the board, `docs/devices/rsi.md` "Cache and flush"); its log and flush count do.
        let cause = match kind {
            ResetKind::System => "system reset",
            ResetKind::Hardware => "hardware reset",
            ResetKind::PowerCycle => "power cycle",
        };
        self.card.borrow_mut().drop_cache(now, cause);
        let flash = self.flash.changes();
        let card = self.card.borrow().changes();
        let card_run = self.card.borrow().run_state();
        let queues = [&self.io.psoc_in, &self.io.nordic_in].map(|p| p.queue.borrow().clone());
        // devices kept whole, with their events: the USB host at the cable (inside the
        // controller's device), and the RTCs, which no reset but a power cycle touches (HRM
        // Table 35-4: SYS_HWRST resets "all functional units, except RTC")
        let mut kept = vec![(MASTER, d(ids::M_USB))];
        if kind != ResetKind::PowerCycle {
            kept.extend(self.cores().iter().copied().zip(self.resets.rtc));
        }
        let kept_bytes: Vec<Vec<u8>> = kept
            .iter()
            .map(|&(c, id)| device_bytes(self, c, id))
            .collect();
        let rcu = device_bytes(self, MASTER, self.resets.rcu[0]);
        let bcode = {
            let mut r = Rcu::new(0, ResetSignal::new());
            r.restore(&mut rcu.as_slice()).map_err(|e| e.to_string())?;
            r.bcode()
        };

        // 1. Power-on state at this time: a scratch board's buses and timeline.
        let null = || -> Box<dyn Cpu> { Box::new(NullCpu::new(Vec::new())) };
        let mut scratch = OsBoard::build(
            &self.resets.file,
            null(),
            null(),
            self.resets.flash.clone(),
            self.card.borrow().image().clone(),
            Observers::NONE,
            Some((now, self.m.timeline().next_seq())),
        )?;
        for &core in cores_of(self.model) {
            let mut bytes = Vec::new();
            scratch
                .m
                .bus(core)
                .snapshot_with(&mut bytes, false)
                .map_err(|e| e.to_string())?;
            self.m
                .bus_mut(core)
                .restore_with(&mut bytes.as_slice(), false)
                .map_err(|e| format!("reset: {e}"))?;
        }
        let mut power_on = scratch.m.replace_timeline(Timeline::starting_at(now, 0));
        // the kept devices keep their own events (below)
        power_on.retain(|core, dev, _| !kept.contains(&(core, dev)));
        let mut old = self.m.replace_timeline(power_on);
        drop(scratch);

        // 2. What survives, put back.
        self.flash.set_changes(flash);
        self.card.borrow_mut().set_changes(card);
        self.card.borrow_mut().set_run_state(card_run);
        let injects = [self.io.psoc_in.inject, self.io.nordic_in.inject];
        for (p, q) in [&self.io.psoc_in, &self.io.nordic_in]
            .into_iter()
            .zip(queues)
        {
            *p.queue.borrow_mut() = q;
        }
        let rcu_id = self.resets.rcu[0];
        let mut keep: Vec<_> = old
            .take_core(MASTER)
            .into_iter()
            .chain(old.take_core(SLAVE))
            .filter(|e| {
                kept.contains(&(e.core, e.device))
                    || (e.core == MASTER
                        && ((e.device == rcu_id && devices::rcu::is_script_token(e.token))
                            || (e.device == d(ids::DMA)
                                && injects
                                    .iter()
                                    .any(|&i| e.token == Token::Inject(i).encode()))))
            })
            .collect();
        keep.sort_by_key(|e| (e.due, e.seq));
        self.m.with_bus(MASTER, |b| {
            for e in keep {
                b.timeline_mut()
                    .schedule_at(e.due, e.core, e.device, e.token);
            }
        });
        for (&(core, id), bytes) in kept.iter().zip(&kept_bytes) {
            self.m.with_bus(core, |b| restore_device(b, id, bytes));
        }
        // the USB controller itself is reset (HRM ch. 28's reset values); its host is not
        self.m.with_bus(MASTER, |b| b.reset_device(d(ids::M_USB)));
        if kind == ResetKind::System {
            let mut r = Rcu::new(0, ResetSignal::new());
            r.restore(&mut rcu.as_slice()).map_err(|e| e.to_string())?;
            r.system_reset();
            let mut bytes = Vec::new();
            r.snapshot(&mut bytes).map_err(|e| e.to_string())?;
            self.m
                .with_bus(MASTER, |b| restore_device(b, rcu_id, &bytes));
        }

        // 3. Memory, then the boot ROM's initialisation.
        let lose = kind == ResetKind::PowerCycle || self.resets.memory == ResetMemory::Lost;
        let master_bcode = if kind == ResetKind::System { bcode } else { 0 };
        let strict = self.resets.file.strict;
        for (&core, bcode) in cores_of(self.model).iter().zip([master_bcode, 0]) {
            let b = self.m.bus_mut(core);
            if lose {
                // memory lost: zeros, or `[strict] ram_fill`'s word
                strict.power_on_ram(b, true, bcode);
            } else {
                for (base, len) in rom::preboot::memory_init(bcode) {
                    b.zero_ram(base, len);
                }
            }
            crate::os::apply_preboot(b, bcode);
        }

        // 4. The cores.
        for &core in cores_of(self.model) {
            self.m.cpu_mut(core).reset(rom::ENTRY_RESET);
            self.m.set_running(core);
        }
        let start = self.resets.file.strict.start_cycles();
        if start != [0, 0] {
            for (&core, c) in cores_of(self.model).iter().zip(start) {
                self.m.cpu_mut(core).regs_mut().set_cycles64(c);
            }
        }
        self.now.set(now);
        // the marks follow the new boot: the bootloader's table again, every entry new
        for mk in &self.marks {
            let mut mk = mk.borrow_mut();
            mk.last_new_ns = now;
            mk.os_ns = None;
            mk.seen = Default::default();
        }
        // and so does `[report] entry`: this boot may run any image
        self.gates_reset();
        self.resets.log.push(ResetEntry {
            at_ns: now,
            requested_ns: req.at_ns,
            core: MASTER,
            kind,
            cause: req.cause,
            performed: true,
        });
        Ok(())
    }
}

/// A device's snapshot bytes.
fn device_bytes(b: &OsBoard, core: CoreId, id: DeviceId) -> Vec<u8> {
    let mut v = Vec::new();
    b.m.bus(core)
        .device(id)
        .snapshot(&mut v)
        .expect("a Vec takes every write");
    v
}

/// Restore `bytes` (the same device's own snapshot) into a device.
fn restore_device(b: &mut bus::SystemBus, id: DeviceId, bytes: &[u8]) {
    b.device_mut(id)
        .restore(&mut &bytes[..])
        .expect("the device's own snapshot restores");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::BoardFile;
    use cpu_api::Width;
    use devices::rcu::{BCODE, MSG, STAT};
    use devices::script::Input;
    use images::emmc::{EmmcImage, Geometry, Partition};
    use images::flash as fl;
    use rom::ldr::{flags, BlockHeader};

    /// The guest's reset path, assembled with GNU as for the test (our own code, at
    /// `0x11a00000`): count the boots in the L1 scratchpad at `0x11b01f00` and store there what
    /// it found at start-up (`+4` `RCU0_MSG`, `+8` `RCU0_STAT`, `+12` `RCU0_BCODE`); set
    /// `MSG` = the count; `BCODE` = `0x10` (NOMEMINIT; the byte at [`NOMEMINIT_AT`]); set
    /// `RCU0_CTL.SRSTREQEN`; `SEC0_GCTL` = 1, `SEC0_SCTL3` = 6 (SEN|FEN), `SEC0_FCTL` = `0x41`
    /// (EN|SREN); `WDOG0_CNT` = 100000 (1 ms of SCLK0), `WDOG0_CTL` = 0 (enabled); spin.
    ///
    /// ```text
    /// P0 = 0x11b01f00; P1 = 0x20000000; R0 = [P0]; R0 += 1; [P0] = R0;
    /// R1 = [P1 + 0x60]; [P0 + 4] = R1; R1 = [P1 + 4]; [P0 + 8] = R1;
    /// R1 = [P1 + 0x1c]; [P0 + 12] = R1; [P1 + 0x60] = R0;
    /// R1 = 0x10 (Z); [P1 + 0x1c] = R1; R1 = [P1]; BITSET (R1, 8); [P1] = R1;
    /// P2 = 0x20004000; R1 = 1; [P2] = R1; R1 = 6; [P2 + 0x818] = R1; R1 = 0x41; [P2 + 0x10] = R1;
    /// P2 = 0x20046000; R1 = 100000; [P2 + 4] = R1; R1 = 0; [P2] = R1; spin: JUMP.S spin;
    /// ```
    const PROGRAM: &str =
        "08e1001f48e1b01109e1000049e1002000910864009309e4180041b049a081b0c9a1c1b0\
                           08e6180081e11000c9b10991414a09930ae100404ae1002009601193316011e6060221e1\
                           410011b10ae100604ae1042001e1a08641e1010051b0016011930020";
    /// The offset of `R1 = 0x10 (Z)`'s immediate in [`PROGRAM`].
    const NOMEMINIT_AT: usize = 0x2a;
    const SCRATCH: u32 = 0x11b0_1f00;

    fn program(nomeminit: bool) -> Vec<u8> {
        let mut p: Vec<u8> = (0..PROGRAM.len() / 2)
            .map(|i| u8::from_str_radix(&PROGRAM[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert_eq!(p[NOMEMINIT_AT], 0x10);
        if !nomeminit {
            p[NOMEMINIT_AT] = 0;
        }
        p
    }

    /// A flash whose spiboot area and both slots hold one LDR stream: the program at
    /// `0x11a00000`, then FINAL there.
    pub(crate) fn flash(code: &[u8]) -> Vec<u8> {
        let mut stream =
            BlockHeader::encode(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, 0, 0).to_vec();
        stream.extend(BlockHeader::encode(4, 0x11a0_0000, code.len() as u32, 0));
        stream.extend_from_slice(code);
        stream.extend(BlockHeader::encode(flags::FINAL | 4, 0x11a0_0000, 0, 0));
        let mut d = vec![fl::ERASED; fl::FLASH_SIZE];
        d[..stream.len()].copy_from_slice(&stream);
        for k in 0..2 {
            let o = fl::SLOT_OFFSETS[k];
            d[o..o + stream.len()].copy_from_slice(&stream);
            let r = fl::SLOT_RECORD_OFFSETS[k];
            for (i, v) in [
                images::crc32::crc32(&stream),
                stream.len() as u32,
                fl::SLOT_TAG,
            ]
            .into_iter()
            .enumerate()
            {
                d[r + 4 * i..r + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        d[fl::METADATA_OFFSET..fl::METADATA_OFFSET + 4]
            .copy_from_slice(&fl::METADATA_MAGIC.to_le_bytes());
        d[fl::SELECTOR_OFFSET] = 1;
        d[fl::SELECTOR_OFFSET + 1] = 1;
        d
    }

    fn board(nomeminit: bool, extra: &str) -> OsBoard {
        let text = format!("[os]\nstall_ms = 100000\n{extra}");
        let file = BoardFile::parse(&text, std::path::Path::new(".")).unwrap();
        OsBoard::new(
            &file,
            Box::new(cpu_bf::interp::Interp::new()),
            Box::new(cpu_bf::interp::Interp::new()),
            flash(&program(nomeminit)),
            EmmcImage::new(Geometry::opxy(1)),
            Observers::NONE,
        )
        .unwrap()
    }

    fn word(b: &mut OsBoard, addr: u32) -> u32 {
        let bus = b.machine().bus_mut(MASTER);
        let v = bus.memory(addr, 4).unwrap();
        u32::from_le_bytes([v[0], v[1], v[2], v[3]])
    }

    fn mmr(b: &mut OsBoard, addr: u32) -> u32 {
        cpu_api::Bus::read_untraced(b.machine().bus_mut(MASTER), addr, Width::B4).unwrap() as u32
    }

    /// The watchdog resets the chip through the SEC's fault and the RCU (HRM Table 22-2, Tables
    /// 8-26/8-23/8-15, Table 35-9) about every millisecond; each start goes through the ROM again.
    /// With NOMEMINIT the boot count in the L1 scratchpad survives (memory kept, the ROM's
    /// initialisation skipped); `BCODE`, `STAT` (HWRST from power-on, SSRST sticky) and `MSG`
    /// read at each start as the previous boot left them (HRM Table 35-4).
    #[test]
    fn the_watchdog_resets_through_the_rom_and_nomeminit_keeps_l1() {
        let mut b = board(true, "");
        b.run(3_500_000, u64::MAX, |_| false);
        let n = b.resets().len();
        assert_eq!(n, 3, "{}", b.reset_log());
        for e in b.resets() {
            assert_eq!(
                (e.core, e.kind, e.cause, e.performed),
                (MASTER, ResetKind::System, ResetCause::Fault(3), true)
            );
            assert!(e.at_ns >= e.requested_ns && e.at_ns - e.requested_ns <= 10_000);
        }
        assert!(b.reset_log().contains(" system watchdog requested "));
        assert_eq!(b.handovers(MASTER), n + 1, "the ROM booted each start");
        assert_eq!(
            word(&mut b, SCRATCH),
            n as u32 + 1,
            "the L1 marker survived"
        );
        assert_eq!(word(&mut b, SCRATCH + 4), n as u32, "MSG kept");
        assert_eq!(word(&mut b, SCRATCH + 8), 0x105, "BMODE 1, HWRST, SSRST");
        assert_eq!(word(&mut b, SCRATCH + 12), 0x10, "BCODE kept");
        assert_eq!(mmr(&mut b, BCODE), 0x10);
        assert_eq!(mmr(&mut b, STAT), 0x105);
        assert_eq!(mmr(&mut b, MSG), n as u32 + 1);
    }

    /// Without NOMEMINIT the ROM zeroes the L1 (HRM Table 36-11) at each start, so the count
    /// starts again while `MSG` (in the RCU) is kept, with the ROM's `L2INIT` (p. 36-6) set
    /// again; `[os] reset_memory = "lost"` loses memory even with NOMEMINIT.
    #[test]
    fn without_nomeminit_or_with_memory_lost_the_marker_restarts() {
        for (nomeminit, extra) in [(false, ""), (true, "reset_memory = \"lost\"\n")] {
            let mut b = board(nomeminit, extra);
            b.run(2_500_000, u64::MAX, |_| false);
            assert_eq!(b.resets().len(), 2, "{extra}");
            assert_eq!(word(&mut b, SCRATCH), 1, "{extra}");
            let l2init = if nomeminit {
                0
            } else {
                rom::preboot::MSG_L2INIT
            };
            assert_eq!(
                word(&mut b, SCRATCH + 4),
                1 | l2init,
                "MSG kept: the previous boot's count"
            );
            assert_eq!(word(&mut b, SCRATCH + 8), 0x105);
        }
    }

    /// The script's events: `reset system` is a software reset (SWRST) at its time; `power
    /// cycle` loses memory and every register (STAT back to HWRST, BCODE 0 and MSG the ROM's
    /// `L2INIT` alone); the
    /// flash's and the card's changes survive both.
    #[test]
    fn script_resets_and_a_power_cycle() {
        let mut b = board(true, "");
        b.flash
            .set_changes([(0xf_0000, 0x42)].into_iter().collect());
        b.card.borrow_mut().write(Partition::User, 5, &[0x55; 512]);
        b.send(500_000, Input::Reset(ResetKind::System));
        b.send(1_700_000, Input::Reset(ResetKind::PowerCycle));
        b.run(2_500_000, u64::MAX, |_| false);
        let r: Vec<_> = b.resets().iter().map(|e| (e.kind, e.cause)).collect();
        assert_eq!(
            r,
            [
                (ResetKind::System, ResetCause::Script(ResetKind::System)),
                (ResetKind::System, ResetCause::Fault(3)),
                (
                    ResetKind::PowerCycle,
                    ResetCause::Script(ResetKind::PowerCycle)
                ),
            ]
        );
        assert_eq!(b.resets()[0].requested_ns, 500_000);
        assert!(b.reset_log().contains(" system script requested 500000\n"));
        assert!(b
            .reset_log()
            .contains(" power-cycle script requested 1700000\n"));
        assert_eq!(word(&mut b, SCRATCH), 1, "memory lost");
        assert_eq!(
            word(&mut b, SCRATCH + 4),
            rom::preboot::MSG_L2INIT,
            "MSG at power-on: the ROM's L2INIT"
        );
        assert_eq!(word(&mut b, SCRATCH + 8), 0x101, "HWRST only");
        assert_eq!(word(&mut b, SCRATCH + 12), 0, "BCODE at power-on");
        assert_eq!(b.flash.changes().get(&0xf_0000), Some(&0x42));
        assert_eq!(b.card.borrow().changed_sectors(), 1);
    }

    /// A snapshot names the images the board was built with, though they are hashed when one is
    /// first taken: writes to either and a power cycle before that change nothing.
    #[test]
    fn a_snapshot_names_the_images_as_they_were_loaded() {
        let early = board(true, "");
        let ident = early.snapshot_ident();
        let mut late = board(true, "");
        late.flash
            .set_changes([(0xf_0000, 0x42)].into_iter().collect());
        late.card
            .borrow_mut()
            .write(Partition::User, 5, &[0x55; 512]);
        late.send(500_000, Input::Reset(ResetKind::PowerCycle));
        late.run(1_000_000, u64::MAX, |_| false);
        assert_eq!(late.resets().len(), 1);
        assert_eq!(late.snapshot_ident(), ident);
        let written =
            crate::os_snap::image_hash(&late.flash.contents(), late.card.borrow().image());
        assert_ne!(written, ident.1, "the flash as it is now");
        let bytes = late.snapshot_bytes();
        let mut to = board(true, "");
        to.restore(&mut bytes.as_slice()).unwrap();
        assert_eq!(to.state_hash(), late.state_hash());
    }

    /// With `[os] emmc_cache` the card's volatile cache is lost at a power cycle, a
    /// hardware reset and a system reset (the card is reset with the board), logged in
    /// `emmc.log`; what was committed survives, and so does the log.
    #[test]
    fn the_card_cache_is_lost_at_every_reset() {
        for (kind, cause) in [
            (ResetKind::PowerCycle, "power cycle"),
            (ResetKind::Hardware, "hardware reset"),
            (ResetKind::System, "system reset"),
        ] {
            let mut b = board(true, "emmc_cache = true\n");
            b.card.borrow_mut().write(Partition::User, 5, &[0x55; 512]);
            b.card
                .borrow_mut()
                .cache_write(Partition::User, 6, &[0x66; 512]);
            let mut v = [0u8; 512];
            b.card.borrow().read(Partition::User, 6, &mut v);
            assert_eq!(v[0], 0x66, "read back before the reset");
            b.send(500_000, Input::Reset(kind));
            b.run(700_000, u64::MAX, |_| false);
            assert_eq!(b.resets().len(), 1, "{cause}");
            let c = b.card.borrow();
            assert_eq!(c.cached_sectors(), 0, "{cause}");
            c.read(Partition::User, 6, &mut v);
            assert_eq!(v[0], 0, "{cause}: lost");
            c.read(Partition::User, 5, &mut v);
            assert_eq!(v[0], 0x55, "{cause}: committed, kept");
            assert_eq!(c.changed_sectors(), 1);
            let log = c.emmc_log();
            assert!(
                log.lines()
                    .any(|l| l.ends_with(&format!(" cache dropped 1 ({cause})"))),
                "{log}"
            );
            drop(c);
            // the output file: written with the log's text; nothing when there is none
            let dir = std::env::temp_dir().join(format!("board-emmc-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = crate::os_images::write_emmc_log(&b, &dir).unwrap().unwrap();
            assert_eq!(std::fs::read_to_string(&p).unwrap(), log);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let b = board(true, "");
        let dir = std::env::temp_dir().join(format!("board-emmc0-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(crate::os_images::write_emmc_log(&b, &dir).unwrap(), None);
        assert!(!dir.join(crate::os_images::EMMC_LOG).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A snapshot taken after a reset, with a script reset still to come, restores into a
    /// fresh board, and both continue identically (`reset hardware`: STAT back to HWRST and
    /// BCODE to 0, so the ROM zeroes L1 again).
    #[test]
    fn a_snapshot_after_a_reset_restores_and_continues_identically() {
        let mut a = board(true, "");
        a.send(1_600_000, Input::Reset(ResetKind::Hardware));
        a.run(1_200_000, u64::MAX, |_| false);
        assert_eq!(a.resets().len(), 1);
        let snap = a.snapshot_bytes();
        let mut b = board(true, "");
        b.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(crate::os_snap::diff(&a, &b), Vec::<String>::new());
        assert_eq!(a.state_hash(), b.state_hash());
        for x in [&mut a, &mut b] {
            x.run(2_000_000, u64::MAX, |_| false);
        }
        assert_eq!(crate::os_snap::diff(&a, &b), Vec::<String>::new());
        assert_eq!(a.state_hash(), b.state_hash());
        assert_eq!(b.reset_log().lines().count(), 1);
        let last = &b.resets()[0];
        assert_eq!(
            (last.kind, last.requested_ns),
            (ResetKind::Hardware, 1_600_000)
        );
        assert_eq!(word(&mut b, SCRATCH), 1);
        assert_eq!(word(&mut b, SCRATCH + 8), 0x101);
    }

    /// A board restored from a snapshot taken before a reset performs it as the board that
    /// ran from power-on does: the reset depends on no state a snapshot leaves out (found:
    /// the slave ROM's link remembered driving its ready pin, `rom::link::SlaveLink::reset`).
    #[test]
    fn a_snapshot_before_a_reset_restores_and_resets_identically() {
        let mut a = board(true, "");
        a.run(500_000, u64::MAX, |_| false);
        let snap = a.snapshot_bytes();
        let mut b = board(true, "");
        b.restore(&mut snap.as_slice()).unwrap();
        for x in [&mut a, &mut b] {
            x.run(1_200_000, u64::MAX, |_| false);
            assert_eq!(x.resets().len(), 1);
        }
        assert_eq!(crate::os_snap::diff(&a, &b), Vec::<String>::new());
        assert_eq!(a.state_hash(), b.state_hash());
    }
}
