//! The rest of the chip on a bus: the installer for the models beyond the bootloader subset, and
//! the handles a board keeps.
//!
//! [`install`] registers, after whatever is already on the bus (normally the bootloader subset,
//! [`crate::bootloader::install`]): CGU0, DMC0, RCU0, WDOG0, RTC0, the memory-DMA streams 18–21
//! with CRC0/1, and on the master the display (SMC0 bank 0 and the panel). Nothing the subset
//! installs is changed, so its replay of the reference boot emulator's runs is unaffected. Each
//! chip (master and slave) has its own set; the slave has no display and a different boot mode.
//!
//! The serial peers live inside the DMA model as endpoints, so they are attached to a [`Dma`]
//! before it is registered: [`attach_peers`] puts the PSoC on UART0 and the Nordic on UART1 (the
//! master's links) and turns the input script into injections; [`Peers::schedule`] then puts them
//! on the timeline.

use crate::cgu::Cgu;
use crate::display::{Display, DisplayView, Panel};
use crate::dma::{Dma, Inject, Token};
use crate::dmc::Dmc;
use crate::mdma::Mdma;
use crate::nordic::{BleMidiSink, NordicConfig, NordicPeer};
use crate::psoc::{PsocConfig, PsocPeer, PsocView};
use crate::rcu::{Rcu, ResetSignal, BMODE_SPI_MASTER};
use crate::rtc::Rtc;
use crate::script::{Event, Target, SCRIPT_ROUTE};
use crate::uart::tx_dma;
use crate::wdog::Wdog;
use bus::{BusError, DeviceId, SystemBus};

/// What [`install`] builds.
#[derive(Clone, Debug)]
pub struct ChipConfig {
    /// `RCU0_STAT.BMODE` (1, SPI master boot, on the master; the slave's mode is an assumption
    /// for its board to set).
    pub bmode: u32,
    /// `RCU0_STAT`'s power-on cause bits (none by default, as the reference runs read it).
    pub power_on_cause: u32,
    /// `CGU0_CTL`/`CGU0_DIV` loaded at reset, if any (see [`Cgu::post_init`]).
    pub cgu_state: Option<(u32, u32)>,
    /// The watchdog's clock.
    pub sclk0_hz: u64,
    /// `RTC0_CLK` at time 0.
    pub rtc_start: u32,
    /// The RTC's write-complete interrupt.
    pub rtc_irq: bool,
    /// Install the display (the master's).
    pub display: bool,
    /// The panel's `RDDID` bytes.
    pub panel_id: [u8; 3],
    /// The panel's D/C pin on port A ([`crate::display::Panel::set_dc_pin`]).
    pub panel_dc: u32,
    /// TE period and high time, ns.
    pub te: (u64, u64),
    /// MDMA1/2's rates, when paced (`crate::dma::DmaPacing`; none by default).
    pub dma_pacing: Option<crate::dma::DmaPacing>,
    /// RCU0's `+0x24` reads the previous read's value, as a unit's ([`Rcu::set_echo`]; on by
    /// default, the board's `[strict] rcu_hardware`).
    pub rcu_echo: bool,
}

impl Default for ChipConfig {
    fn default() -> Self {
        ChipConfig {
            bmode: BMODE_SPI_MASTER,
            power_on_cause: 0,
            cgu_state: None,
            sclk0_hz: crate::wdog::DEFAULT_SCLK0_HZ,
            rtc_start: 0,
            rtc_irq: true,
            display: true,
            panel_id: [0; 3],
            panel_dc: crate::display::PIN_DC,
            te: (
                crate::display::DEFAULT_FRAME_NS,
                crate::display::DEFAULT_TE_WIDTH_NS,
            ),
            dma_pacing: None,
            rcu_echo: true,
        }
    }
}

/// The installed devices and the outputs a board keeps.
#[derive(Clone, Debug)]
pub struct ChipHandles {
    /// CGU0.
    pub cgu: DeviceId,
    /// DMC0.
    pub dmc: DeviceId,
    /// RCU0.
    pub rcu: DeviceId,
    /// WDOG0.
    pub wdog: DeviceId,
    /// RTC0.
    pub rtc: DeviceId,
    /// DMA18–21 and CRC0/1.
    pub mdma: DeviceId,
    /// The display, on the master.
    pub display: Option<DeviceId>,
    /// Reset requests for the board to perform.
    pub reset: ResetSignal,
    /// The panel, on the master.
    pub panel: Option<DisplayView>,
}

/// Register the chip's other devices on `bus`, raising their sources on `sec` and watching
/// `gpio` (the display's lines; the GPIO must be registered already). Devices are reset by the
/// board's `reset_devices`, which also subscribes the display to the GPIO.
pub fn install(
    bus: &mut SystemBus,
    sec: DeviceId,
    gpio: Option<DeviceId>,
    cfg: &ChipConfig,
) -> Result<ChipHandles, BusError> {
    let cgu = match cfg.cgu_state {
        Some((ctl, div)) => Cgu::with_reset_state(ctl, div),
        None => Cgu::new(),
    };
    let cgu = bus.add_device(Box::new(cgu))?;
    let dmc = bus.add_device(Box::new(Dmc))?;
    let reset = ResetSignal::new();
    let mut rcu = Rcu::new(cfg.bmode, reset.clone()).with_sec(sec);
    rcu.set_power_on_cause(cfg.power_on_cause);
    rcu.set_echo(cfg.rcu_echo);
    let rcu = bus.add_device(Box::new(rcu))?;
    let mut wdog = Wdog::new(sec);
    wdog.set_sclk0_hz(cfg.sclk0_hz);
    let wdog = bus.add_device(Box::new(wdog))?;
    let mut rtc = Rtc::new(sec, cfg.rtc_start);
    rtc.set_irq(cfg.rtc_irq);
    let rtc = bus.add_device(Box::new(rtc))?;
    let mut mdma = Mdma::new(sec);
    mdma.set_pacing(cfg.dma_pacing);
    let mut parts = None;
    if cfg.display {
        let mut p = Panel::new();
        p.set_id(cfg.panel_id);
        p.set_dc_pin(cfg.panel_dc);
        let view = DisplayView::new(p);
        mdma.set_panel(view.clone());
        let mut d = Display::new(view.clone(), gpio);
        d.set_te_timing(cfg.te.0, cfg.te.1);
        parts = Some((view, d));
    }
    let mdma = bus.add_device(Box::new(mdma))?;
    let (panel, display) = match parts {
        Some((view, d)) => (Some(view), Some(bus.add_device(Box::new(d))?)),
        None => (None, None),
    };
    Ok(ChipHandles {
        cgu,
        dmc,
        rcu,
        wdog,
        rtc,
        mdma,
        display,
        reset,
        panel,
    })
}

/// The serial peers' outputs and the script's injections.
#[derive(Clone, Debug, Default)]
pub struct Peers {
    /// The PSoC's LEDs, PMIC, power and battery.
    pub psoc: Option<PsocView>,
    /// BLE-MIDI out.
    pub nordic: Option<BleMidiSink>,
    /// `(time, injection index)` for every script event.
    pub schedule: Vec<(u64, u32)>,
}

impl Peers {
    /// Put the script's injections on `bus`'s timeline for `dma`.
    pub fn schedule(&self, bus: &mut SystemBus, dma: DeviceId) {
        let core = bus.core();
        for &(at, i) in &self.schedule {
            bus.timeline_mut()
                .schedule_at(at, core, dma, Token::Inject(i).encode());
        }
    }
}

/// Attach the PSoC (UART0) and the Nordic (UART1) to `dma` as endpoints and register the
/// script's events as injections. Events for a peer that is not attached are skipped.
pub fn attach_peers(
    dma: &mut Dma,
    psoc: Option<PsocConfig>,
    nordic: Option<NordicConfig>,
    script: &[Event],
) -> Peers {
    let mut peers = Peers::default();
    if let Some(c) = psoc {
        let p = PsocPeer::new(c);
        peers.psoc = Some(p.view());
        dma.set_endpoint(tx_dma(0), Box::new(p));
    }
    if let Some(c) = nordic {
        let n = NordicPeer::new(c);
        peers.nordic = Some(n.sink());
        dma.set_endpoint(tx_dma(1), Box::new(n));
    }
    for e in script {
        let ch = match e.input.target() {
            Target::Psoc if peers.psoc.is_some() => tx_dma(0),
            Target::Nordic if peers.nordic.is_some() => tx_dma(1),
            _ => continue,
        };
        let (id, data) = e.input.to_inject();
        let i = dma.add_inject(Inject {
            tx_ch: ch,
            route: SCRIPT_ROUTE,
            id,
            data,
        });
        peers.schedule.push((e.at_ns, i));
    }
    peers
}

#[cfg(test)]
pub(crate) mod testing {
    //! Test scaffolding shared by the chip's modules.

    use crate::testutil::{r32, run_events};
    use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range, SystemBus};
    use cpu_api::Width;
    use std::io::{Read, Write};

    /// Read `addr` until `value & mask == want`, at most `max_reads` times, running the
    /// timeline 1 µs between reads; returns the value that ended the loop. Panics if the poll
    /// would not terminate: the model has to answer the firmware's wait.
    pub fn poll_until(b: &mut SystemBus, addr: u32, mask: u32, want: u32, max_reads: u32) -> u32 {
        poll_until_step(b, addr, mask, want, max_reads, 1_000)
    }

    /// [`poll_until`] with the time between reads.
    pub fn poll_until_step(
        b: &mut SystemBus,
        addr: u32,
        mask: u32,
        want: u32,
        max_reads: u32,
        step_ns: u64,
    ) -> u32 {
        for _ in 0..max_reads {
            let v = r32(b, addr);
            if v & mask == want {
                return v;
            }
            let t = b.timeline().now() + step_ns;
            run_events(b, t);
        }
        panic!("poll on {addr:08x} for {want:x} under {mask:x} did not end in {max_reads} reads");
    }

    /// A master's display path on a test bus: SEC, GPIO (PA2 strapped high), the chip's
    /// devices with the display, reset, the SEC enabled with SID 0x3b routed.
    pub struct DisplayRig {
        pub b: SystemBus,
        pub log: crate::testutil::Log,
        pub ids: super::ChipHandles,
        pub panel: crate::display::DisplayView,
    }

    pub fn display_rig() -> DisplayRig {
        display_rig_with([0x4, 0, 0x20])
    }

    /// [`display_rig`] with the GPIO's input levels (straps) given.
    pub fn display_rig_with(inputs: [u32; 3]) -> DisplayRig {
        display_rig_cfg(inputs, &super::ChipConfig::default())
    }

    /// [`display_rig_with`] with the chip's configuration given.
    pub fn display_rig_cfg(inputs: [u32; 3], cfg: &super::ChipConfig) -> DisplayRig {
        use crate::testutil::{add, bus, w32};
        let (mut b, log) = bus();
        let mut sec = crate::sec::Sec::new();
        sec.add_retire_listener(crate::pint::PINT0_SID + 2, DeviceId(2));
        let sec = add(&mut b, sec);
        let mut g = crate::gpio::Gpio::new(inputs);
        g.set_pint(DeviceId(2));
        let gpio = add(&mut b, g);
        add(&mut b, crate::pint::Pint::with_pint2(sec));
        let ids = super::install(&mut b, sec, Some(gpio), cfg).unwrap();
        b.reset_devices();
        w32(&mut b, crate::sec::CCTL0, 1);
        w32(&mut b, crate::sec::GCTL, 1);
        w32(
            &mut b,
            crate::sec::SCTL0 + 8 * crate::mdma::DMA21_SID,
            crate::sec::SCTL_SEN_IEN,
        );
        w32(
            &mut b,
            crate::sec::SCTL0 + 8 * (crate::pint::PINT0_SID + 2),
            crate::sec::SCTL_SEN_IEN,
        );
        log.borrow_mut().clear();
        let panel = ids.panel.clone().unwrap();
        DisplayRig { b, log, ids, panel }
    }

    /// The display's GPIO protocol, as `boe_239.cpp` drives it.
    pub mod bitbang {
        use crate::gpio::{reg, DATA, DATA_CLR, DATA_SET, DIR_CLR, DIR_SET, PORT_A, PORT_B};
        use crate::testutil::{r32, w32};
        use bus::SystemBus;

        /// The OS's pin set-up at `0x8c0c9020`: PB0–7 outputs low, PA5/8/13/14/15 outputs high.
        pub fn pins_init(b: &mut SystemBus) {
            w32(b, reg(PORT_B, DATA_CLR), 0xff);
            w32(b, reg(PORT_B, 0x08), 0xff); // FER_CLR
            w32(b, reg(PORT_B, DIR_SET), 0xff);
            w32(b, reg(PORT_A, 0x08), 0xe120);
            w32(b, reg(PORT_A, DIR_SET), 0xe120);
            w32(b, reg(PORT_A, DATA_SET), 0xe120);
        }

        fn put(b: &mut SystemBus, byte: u8) {
            let old = r32(b, reg(PORT_B, DATA));
            w32(
                b,
                reg(PORT_B, DATA),
                u32::from(byte.reverse_bits()) | (old & 0xff00),
            );
            w32(b, reg(PORT_A, DATA_CLR), 0x4000);
            w32(b, reg(PORT_A, DATA_SET), 0x4000);
        }

        /// As the OS's routine at `0x8c0c9074`: a command.
        pub fn cmd(b: &mut SystemBus, c: u8) {
            w32(b, reg(PORT_A, DATA_CLR), 0x20);
            put(b, c);
            w32(b, reg(PORT_A, DATA_SET), 0x20);
        }

        /// As the OS's routine at `0x8c0c9228`: a parameter.
        pub fn param(b: &mut SystemBus, p: u8) {
            put(b, p);
        }

        /// As the OS's routine at `0x8c0c92a0`: a read.
        pub fn read(b: &mut SystemBus) -> u8 {
            w32(b, reg(PORT_B, DIR_CLR), 0xff);
            w32(b, reg(PORT_B, 0x28), 0xff); // INEN_SET
            w32(b, reg(PORT_A, DATA_CLR), 0x2000);
            let v = r32(b, reg(PORT_B, DATA));
            w32(b, reg(PORT_A, DATA_SET), 0x2000);
            w32(b, reg(PORT_B, DIR_SET), 0xff);
            w32(b, reg(PORT_B, 0x2c), 0xff); // INEN_CLR
            (v as u8).reverse_bits()
        }

        /// PB0–7 and WR (PA14) to their SMC function (function 3) for frames through bank 0:
        /// the muxes, then the function enables (the GPIO latches and directions are left as
        /// they are, WR's latch high from the last strobe).
        pub fn to_smc(b: &mut SystemBus) {
            use crate::gpio::{FER_SET, MUX};
            let mb = r32(b, reg(PORT_B, MUX));
            w32(b, reg(PORT_B, MUX), mb | 0xffff);
            let ma = r32(b, reg(PORT_A, MUX));
            w32(b, reg(PORT_A, MUX), ma | 3 << 28);
            w32(b, reg(PORT_B, FER_SET), 0xff);
            w32(b, reg(PORT_A, FER_SET), 0x4000);
        }

        /// PB0–7 and WR back to GPIO (their latches and directions already set).
        pub fn to_gpio(b: &mut SystemBus) {
            use crate::gpio::FER_CLR;
            w32(b, reg(PORT_B, FER_CLR), 0xff);
            w32(b, reg(PORT_A, FER_CLR), 0x4000);
        }

        /// CS (PA15) low or high.
        pub fn cs(b: &mut SystemBus, low: bool) {
            w32(
                b,
                reg(PORT_A, if low { DATA_CLR } else { DATA_SET }),
                0x8000,
            );
        }
    }

    /// A device whose events notify another device with the event's token: a stand-in for a
    /// peer that would notify.
    pub struct Poke(pub DeviceId);

    impl Device for Poke {
        fn name(&self) -> &str {
            "poke"
        }
        fn claims(&self) -> Vec<Range> {
            Vec::new()
        }
        fn read(&mut self, _ctx: &mut DeviceCtx<'_>, _a: u32, _w: Width) -> MmrRead {
            MmrRead::Backing
        }
        fn write(&mut self, _ctx: &mut DeviceCtx<'_>, _a: u32, _w: Width, _v: u64) -> MmrWrite {
            MmrWrite::Backing
        }
        fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
            ctx.notify(self.0, token);
        }
        fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::poll_until;
    use super::*;
    use crate::testutil::*;

    /// The chip's devices claim nothing the bootloader subset claims, read what the reference's
    /// status defaults read, and answer the OS's CGU and DMC polls next to it.
    #[test]
    fn installs_beside_the_bootloader_subset() {
        let (mut b, _log) = bus();
        let ids = crate::bootloader::install(&mut b, crate::bootloader::Config::new()).unwrap();
        let chip = install(&mut b, ids.sec, Some(ids.gpio), &ChipConfig::default()).unwrap();
        b.reset_devices();
        assert_eq!(r32(&mut b, crate::cgu::STAT), 5);
        assert_eq!(r32(&mut b, crate::rcu::STAT), 0x100);
        assert_eq!(r32(&mut b, crate::dmc::STAT) & 0x4, 0x4);
        poll_until(&mut b, crate::cgu::STAT, 0xc, 0x4, 1);
        poll_until(&mut b, crate::dmc::STAT, 1, 1, 1);
        assert!(chip.display.is_some() && chip.panel.is_some());
        assert_eq!(chip.reset.peek(), None);
        // the slave's set: no display
        let (mut b2, _) = bus();
        let ids2 = crate::bootloader::install(&mut b2, crate::bootloader::Config::new()).unwrap();
        let slave = ChipConfig {
            display: false,
            ..ChipConfig::default()
        };
        let chip2 = install(&mut b2, ids2.sec, Some(ids2.gpio), &slave).unwrap();
        assert!(chip2.display.is_none());
    }

    /// The script's events become injections on the right links and fire at their times.
    #[test]
    fn peers_and_script_on_a_dma() {
        let (mut b, log) = bus();
        let sec = b.add_device(Box::new(crate::sec::Sec::new())).unwrap();
        let mut dma = Dma::with_default_clock(sec);
        let script =
            crate::script::parse("1ms key 3 down\n2ms ble connect 1\n3ms enc 0 1\n").unwrap();
        let peers = attach_peers(
            &mut dma,
            Some(PsocConfig::default()),
            Some(NordicConfig::default()),
            &script,
        );
        let dma = b.add_device(Box::new(dma)).unwrap();
        assert_eq!(
            peers.schedule,
            [(1_000_000, 0), (2_000_000, 1), (3_000_000, 2)]
        );
        peers.schedule(&mut b, dma);
        run_events(&mut b, 1_000_000);
        assert_eq!(model_lines(&log), ["psoc key dropped (not subscribed)"]);
        run_events(&mut b, 3_000_000);
        let lines = model_lines(&log);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("uart1 peer frame 31 a7")),
            "{lines:?}"
        );
        assert!(lines.contains(&"psoc ctl dropped (not subscribed)".to_string()));
        // without a Nordic its events are skipped
        let mut d2 = Dma::with_default_clock(sec);
        let p2 = attach_peers(&mut d2, Some(PsocConfig::default()), None, &script);
        assert_eq!(p2.schedule.len(), 2);
        assert!(p2.nordic.is_none());
    }
}
