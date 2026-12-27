//! `[strict]`: behaviours of the silicon the emulator otherwise forgives, each behind its own key
//! and off by default, so that a board file without the table runs, hashes and snapshots as it
//! did before the table existed (`docs/board.md`, "Strict behaviours"). The hardware-true keys
//! ([`HARDWARE_TRUE_KEYS`]) are the exception: on by default since 2026-12-20 (`irq_idle_high`
//! since 2026-12-24), each `= false` (or `hardware_true = false` for all) giving the reference
//! boot emulator's reading.

use cpu_api::Cpu;

/// The `[strict]` keys.
pub const STRICT_KEYS: &[&str] = &[
    "self_nest",
    "ram_fill",
    "unclaimed_mmr",
    "emmc_cmd_ns",
    "emmc_data_ns",
    "emmc_busy_ns",
    "emmc_switch_ns",
    "emmc_erase_ns",
    "cycles_offset",
    "uart_baud",
    "uart_gate",
    "peer_crc",
    "codec_boot_ns",
    "codec_clocks",
    "irq_idle_high",
    "emmc_ri_enabled",
    "emmc_stream",
    "emmc_idmac_lag_ns",
    "gp_timer_hardware",
    "dma_stat_hardware",
    "port_inen_hardware",
    "port_data_set_clr_hardware",
    "imask_hardware",
    "sec_hardware",
    "mdma0_hardware",
    "rcu_hardware",
    "hardware_true",
];

/// The keys `hardware_true` sets: where a unit (and mostly the manual) and the reference boot
/// emulator differ, each hardware-true (the unit's reading) by default.
pub const HARDWARE_TRUE_KEYS: &[&str] = &[
    "gp_timer_hardware",
    "dma_stat_hardware",
    "port_inen_hardware",
    "port_data_set_clr_hardware",
    "imask_hardware",
    "sec_hardware",
    "mdma0_hardware",
    "rcu_hardware",
    "irq_idle_high",
];

/// The `[strict]` table as read. `hardware_true` is not a field: it is the default of each of
/// [`HARDWARE_TRUE_KEYS`] (`true` when absent), which a key given overrides, so the config hash
/// sees the keys' values and a file with it hashes as one with those keys written out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrictSection {
    /// `self_nest`: SYSCFG.SNEN is obeyed (PRM "Self-Nesting of Core Interrupts", p. 4-43;
    /// `cpu_bf::interp::cec`).
    pub self_nest: bool,
    /// `ram_fill`: every RAM region of both chips holds this 32-bit word, little-endian and
    /// repeated, at power-on instead of zeros; the boot ROM's memory initialisation then zeroes
    /// what it zeroes (L2 and L1, HRM Table 36-11 and p. 36-5), so with the default `BCODE` the
    /// pattern survives in DDR. `None`: zeros.
    pub ram_fill: Option<u32>,
    /// `unclaimed_mmr`: a system MMR access no device model claims completes with nothing
    /// stored (a read returns 0) and raises the core's hardware error on the chip's SEC (PRM
    /// p. 4-47, HRM Table 8-2's `SYS_C0_HW_ERR`, `bus::UnmappedMmr::BusError`). Off: such an
    /// MMR is storage, as it was.
    pub unclaimed_mmr: bool,
    /// `emmc_cmd_ns`: the eMMC card's response latency, ns, added to every command with a
    /// response (`devices::rsi::RsiConfig::cmd_ns`). `None`: 0.
    pub emmc_cmd_ns: Option<u64>,
    /// `emmc_data_ns`: the card's read access time, ns, before a read's data phase
    /// (`RsiConfig::data_ns`). `None`: 0.
    pub emmc_data_ns: Option<u64>,
    /// `emmc_busy_ns`: how long the card stays busy (programming, READY_FOR_DATA clear) after a
    /// write, and after an erase or a switch without a time of its own (`RsiConfig::program_ns`).
    /// `None`: 0.
    pub emmc_busy_ns: Option<u64>,
    /// `emmc_switch_ns`: the card's busy time after a CMD6 switch other than a flush
    /// (`RsiConfig::switch_ns`). `None`: `emmc_busy_ns`'s.
    pub emmc_switch_ns: Option<u64>,
    /// `emmc_erase_ns`: the card's busy time after a CMD38 erase (`RsiConfig::erase_ns`).
    /// `None`: `emmc_busy_ns`'s.
    pub emmc_erase_ns: Option<u64>,
    /// `cycles_offset`: the cores' `CYCLES2:CYCLES` differ by this many cycles from reset on,
    /// the slave's ahead when positive and the master's when negative, as two chips whose
    /// counters did not start together would. `None`: both start at 0 (PRM: CYCLES resets to 0).
    pub cycles_offset: Option<i64>,
    /// `uart_baud`: a UART transmit DMA transfer completes at the line rate of `UART_CLK` and
    /// `UART_CTL`'s frame (`devices::dma::UartStrict::baud`). Off: 4000 core cycles whatever its
    /// length.
    pub uart_baud: bool,
    /// `uart_gate`: a UART moves transmit bytes only with `CTL.EN` and `IMSK.ETBEI`, receive bytes
    /// only with `CTL.EN` and `IMSK.ERBFI` (`devices::dma::UartStrict::gate`).
    pub uart_gate: bool,
    /// `peer_crc`: the PSoC and Nordic peers drop a frame whose CRC-8 is wrong, logged
    /// (`devices::teserial::Framer::set_check`). Off: the check byte is not read.
    pub peer_crc: bool,
    /// `codec_boot_ns`: after a software reset (a write to register 0) the codec's registers are
    /// back at their defaults and it NAKs its address for this long; its boot flags (`0x1880`,
    /// `0x1980` bit 7) read set only after it (`devices::twi::Codec`). `None`: the reset is
    /// instant, as before.
    pub codec_boot_ns: Option<u64>,
    /// `codec_clocks`: the codec drives the TDM bus's clocks (both SPORTs) only while its FLL,
    /// its system clock and AIF1's bit-clock and frame masters are set; a reset stops them
    /// (`devices::sport::CodecPort::clocks_run`). Off: the frames run from reset.
    pub codec_clocks: bool,
    /// `irq_idle_high` (on by default): the slave's three audio interrupt inputs, active low,
    /// idle as a unit's slave read them: PB4 (the codec's) and PC14 (the headphone DAC's) high
    /// always (`os::slave_inputs`), PA15 (the class-D amplifier's) as the amplifier's registers and
    /// its enable, PA11, have it, high once the OS has set it up (`devices::twi::ClassD::wired`).
    /// Off: all three low, which the OS takes as interrupts that never end.
    pub irq_idle_high: bool,
    /// `emmc_ri_enabled`: the eMMC controller's IDMAC sets `IDSTS.TI`/`RI` only when `IDINTEN`
    /// enables them (`devices::rsi::RsiConfig::ri_enabled_only`). Off: whatever `IDINTEN` holds.
    pub emmc_ri_enabled: bool,
    /// `emmc_stream`: the eMMC data phase moves each block to or from memory as the card's bus
    /// delivers it, `DTO` with the last (`RsiConfig::stream`). Off: every byte at the phase's end.
    pub emmc_stream: bool,
    /// `emmc_idmac_lag_ns` (implies `emmc_stream`): a read's last block lands this long after `DTO`
    /// (`RsiConfig::idmac_lag_ns`). `None`: 0.
    pub emmc_idmac_lag_ns: Option<u64>,
    /// `gp_timer_hardware` (on by default): the GP timers follow the hardware-true rules where
    /// the unit and the reference boot emulator differ (`devices::timer::TimerRules::HardwareTrue`).
    /// Off: reference-compatible.
    pub gp_timer_hardware: bool,
    /// `dma_stat_hardware` (on by default): DMA `STAT` of channels 0-17 reads as a unit's: the bus-width fields
    /// always, RUN 2 while running (`devices::dma::Dma::set_stat_hardware`). Off: as the reference
    /// boot emulator's, no bus widths and RUN 1.
    pub dma_stat_hardware: bool,
    /// `port_inen_hardware` (on by default): each port's `INEN`, `INEN_SET` and `INEN_CLR` are one register, and
    /// `INEN` gates the input: `DATA` reads the pin only where it is set, the PINT sees the pin
    /// only there (`devices::gpio::PortRules::inen_hardware`). Off: three stored registers and
    /// every pin's level in `DATA` and the PINT, as the reference boot emulator's.
    pub port_inen_hardware: bool,
    /// `port_data_set_clr_hardware` (on by default): each port's `DATA_SET` and `DATA_CLR` read the output
    /// latch, as `DATA_TGL` (`devices::gpio::PortRules::data_set_clr_latch`). Off: as `DATA`, the
    /// HRM's and the reference boot emulator's.
    pub port_data_set_clr_hardware: bool,
    /// `imask_hardware` (on by default): both cores' `IMASK` read through its MMR has bits 4:0 set
    /// (`cpu_api::Strict::imask_unmaskable`). Off: the MMR reads the register as stored.
    pub imask_hardware: bool,
    /// `sec_hardware` (on by default): a write to `SEC0_RAISE` pends its source whatever
    /// `SCTL.SEN` holds and reads back, and a level source stays pending while its input is
    /// asserted (`devices::sec::Sec::set_hardware`, a unit's case-sec). Off: as the reference
    /// boot emulator's, a raise with `SEN` clear dropped and `RAISE` reading 0.
    pub sec_hardware: bool,
    /// `mdma0_hardware` (on by default): MDMA0 (DMA16/17) as a unit's case-mdma0 showed it,
    /// whichever channel starts first, at the unit's rate, stoppable, with its errors, its
    /// `STAT` FIFO field, the source's request interrupt and the descriptor modes
    /// (`devices::dma::Dma::set_mdma0_hardware`). Off: as before, the reference's readings.
    pub mdma0_hardware: bool,
    /// `rcu_hardware` (on by default): RCU0's word at `+0x24` reads the value of the RCU's
    /// previous read, as a unit's slave did (`devices::rcu::Rcu::set_echo`). Off: `SVECT0`.
    pub rcu_hardware: bool,
}

impl Default for StrictSection {
    /// No table: every key off or absent but the hardware-true ones, which are on.
    fn default() -> Self {
        StrictSection {
            self_nest: false,
            ram_fill: None,
            unclaimed_mmr: false,
            emmc_cmd_ns: None,
            emmc_data_ns: None,
            emmc_busy_ns: None,
            emmc_switch_ns: None,
            emmc_erase_ns: None,
            cycles_offset: None,
            uart_baud: false,
            uart_gate: false,
            peer_crc: false,
            codec_boot_ns: None,
            codec_clocks: false,
            irq_idle_high: true,
            emmc_ri_enabled: false,
            emmc_stream: false,
            emmc_idmac_lag_ns: None,
            gp_timer_hardware: true,
            dma_stat_hardware: true,
            port_inen_hardware: true,
            port_data_set_clr_hardware: true,
            imask_hardware: true,
            sec_hardware: true,
            mdma0_hardware: true,
            rcu_hardware: true,
        }
    }
}

impl StrictSection {
    /// From the parsed board file; a key that is present must be a boolean.
    pub fn parse(t: &crate::toml::Toml) -> Result<StrictSection, String> {
        let flag = |key: &str| -> Result<bool, String> {
            match (t.bool("strict", key), t.keys("strict").contains(&key)) {
                (Some(b), _) => Ok(b),
                (None, false) => Ok(false),
                (None, true) => Err(format!("[strict] {key} is `true` or `false`")),
            }
        };
        let word = |key: &str| -> Result<Option<u32>, String> {
            match (t.int("strict", key), t.keys("strict").contains(&key)) {
                (Some(v), _) => u32::try_from(v)
                    .map(Some)
                    .map_err(|_| format!("[strict] {key} is a 32-bit word")),
                (None, false) => Ok(None),
                (None, true) => Err(format!("[strict] {key} is a 32-bit word")),
            }
        };
        let ns = |key: &str| -> Result<Option<u64>, String> {
            match (t.int("strict", key), t.keys("strict").contains(&key)) {
                (Some(v), _) => u64::try_from(v)
                    .map(Some)
                    .map_err(|_| format!("[strict] {key} is a time in ns, 0 or more")),
                (None, false) => Ok(None),
                (None, true) => Err(format!("[strict] {key} is a time in ns, 0 or more")),
            }
        };
        // `hardware_true` (true when absent) is the default of each hardware-true key; a key
        // given wins
        let hardware = match t.keys("strict").contains(&"hardware_true") {
            true => flag("hardware_true")?,
            false => true,
        };
        let hw = |key: &str| -> Result<bool, String> {
            match t.keys("strict").contains(&key) {
                true => flag(key),
                false => Ok(hardware),
            }
        };
        Ok(StrictSection {
            self_nest: flag("self_nest")?,
            ram_fill: word("ram_fill")?,
            unclaimed_mmr: flag("unclaimed_mmr")?,
            emmc_cmd_ns: ns("emmc_cmd_ns")?,
            emmc_data_ns: ns("emmc_data_ns")?,
            emmc_busy_ns: ns("emmc_busy_ns")?,
            emmc_switch_ns: ns("emmc_switch_ns")?,
            emmc_erase_ns: ns("emmc_erase_ns")?,
            cycles_offset: t.int("strict", "cycles_offset").map_or_else(
                || match t.keys("strict").contains(&"cycles_offset") {
                    true => Err("[strict] cycles_offset is an integer".to_string()),
                    false => Ok(None),
                },
                |v| Ok(Some(v)),
            )?,
            uart_baud: flag("uart_baud")?,
            uart_gate: flag("uart_gate")?,
            peer_crc: flag("peer_crc")?,
            codec_boot_ns: ns("codec_boot_ns")?,
            codec_clocks: flag("codec_clocks")?,
            irq_idle_high: hw("irq_idle_high")?,
            emmc_ri_enabled: flag("emmc_ri_enabled")?,
            emmc_stream: flag("emmc_stream")?,
            emmc_idmac_lag_ns: ns("emmc_idmac_lag_ns")?,
            gp_timer_hardware: hw("gp_timer_hardware")?,
            dma_stat_hardware: hw("dma_stat_hardware")?,
            port_inen_hardware: hw("port_inen_hardware")?,
            port_data_set_clr_hardware: hw("port_data_set_clr_hardware")?,
            imask_hardware: hw("imask_hardware")?,
            sec_hardware: hw("sec_hardware")?,
            mdma0_hardware: hw("mdma0_hardware")?,
            rcu_hardware: hw("rcu_hardware")?,
        })
    }

    /// The core's share ([`cpu_api::Strict`]).
    pub fn core(&self) -> cpu_api::Strict {
        cpu_api::Strict {
            self_nest: self.self_nest,
            imask_unmaskable: self.imask_hardware,
        }
    }

    /// Fold the keys that are on into the board's config hash (`os_snap::config_hash`): a file
    /// with none on hashes as one from before the table existed. The hardware-true keys are
    /// hashed by their value as the others are (a tag when on), not as a difference from their
    /// default: the default turned them on on 2026-12-20 (`irq_idle_high` on 2026-12-24), so a
    /// file without the table now hashes as one with the keys written out did before, and a
    /// snapshot taken under an earlier default is refused, restoring with the key that gives that
    /// default back (`os_snap::former_config_hashes`, which the restore's message names).
    pub fn hash(&self, h: u64) -> u64 {
        let h = [
            (self.self_nest, &b"strict self_nest"[..]),
            (self.unclaimed_mmr, b"strict unclaimed_mmr"),
            (self.uart_baud, b"strict uart_baud"),
            (self.uart_gate, b"strict uart_gate"),
            (self.peer_crc, b"strict peer_crc"),
            (self.codec_clocks, b"strict codec_clocks"),
            (self.irq_idle_high, b"strict irq_idle_high"),
            (self.emmc_ri_enabled, b"strict emmc_ri_enabled"),
            (self.emmc_stream, b"strict emmc_stream"),
            (self.gp_timer_hardware, b"strict gp_timer_hardware"),
            (self.dma_stat_hardware, b"strict dma_stat_hardware"),
            (self.port_inen_hardware, b"strict port_inen_hardware"),
            (
                self.port_data_set_clr_hardware,
                b"strict port_data_set_clr_hardware",
            ),
            (self.imask_hardware, b"strict imask_hardware"),
            (self.sec_hardware, b"strict sec_hardware"),
            (self.mdma0_hardware, b"strict mdma0_hardware"),
            (self.rcu_hardware, b"strict rcu_hardware"),
        ]
        .into_iter()
        .filter(|&(on, _)| on)
        .fold(h, |h, (_, tag)| crate::os_snap::fnv64(h, tag));
        let h = match self.ram_fill {
            Some(w) => crate::os_snap::fnv64(
                crate::os_snap::fnv64(h, b"strict ram_fill"),
                &w.to_le_bytes(),
            ),
            None => h,
        };
        // a time of 0 is the default: it hashes as no key
        let h = [
            (self.emmc_cmd_ns, &b"strict emmc_cmd_ns"[..]),
            (self.emmc_data_ns, b"strict emmc_data_ns"),
            (self.emmc_busy_ns, b"strict emmc_busy_ns"),
            (self.codec_boot_ns, b"strict codec_boot_ns"),
            (self.emmc_idmac_lag_ns, b"strict emmc_idmac_lag_ns"),
        ]
        .into_iter()
        .filter_map(|(v, tag)| v.filter(|&v| v != 0).map(|v| (v, tag)))
        .fold(h, |h, (v, tag)| {
            crate::os_snap::fnv64(crate::os_snap::fnv64(h, tag), &v.to_le_bytes())
        });
        // these replace emmc_busy_ns's time for their commands, so 0 is a value of its own
        let h = [
            (self.emmc_switch_ns, &b"strict emmc_switch_ns"[..]),
            (self.emmc_erase_ns, b"strict emmc_erase_ns"),
        ]
        .into_iter()
        .filter_map(|(v, tag)| v.map(|v| (v, tag)))
        .fold(h, |h, (v, tag)| {
            crate::os_snap::fnv64(crate::os_snap::fnv64(h, tag), &v.to_le_bytes())
        });
        match self.cycles_offset {
            Some(v) if v != 0 => crate::os_snap::fnv64(
                crate::os_snap::fnv64(h, b"strict cycles_offset"),
                &v.to_le_bytes(),
            ),
            _ => h,
        }
    }

    /// Each core's `CYCLES2:CYCLES` after a reset, `[master, slave]` ([`Self::cycles_offset`]).
    pub fn start_cycles(&self) -> [u64; 2] {
        match self.cycles_offset.unwrap_or(0) {
            v if v >= 0 => [0, v as u64],
            v => [v.unsigned_abs(), 0],
        }
    }

    /// Set the reset cores' counters (a no-op without `cycles_offset`).
    pub fn reset_cycles<'a>(&self, cores: impl IntoIterator<Item = &'a mut Box<dyn Cpu>>) {
        if self.cycles_offset.unwrap_or(0) == 0 {
            return;
        }
        for (cpu, c) in cores.into_iter().zip(self.start_cycles()) {
            cpu.regs_mut().set_cycles64(c);
        }
    }

    /// The UARTs' share, for both chips' device subsets.
    pub fn uart(&self) -> devices::dma::UartStrict {
        devices::dma::UartStrict {
            baud: self.uart_baud,
            gate: self.uart_gate,
        }
    }

    /// The GP timers' rule set, for both chips' device subsets.
    pub fn timer_rules(&self) -> devices::timer::TimerRules {
        if self.gp_timer_hardware {
            devices::timer::TimerRules::HardwareTrue
        } else {
            devices::timer::TimerRules::ReferenceCompatible
        }
    }

    /// The device subset's share, for both chips: SEC nesting, the timer rules, the UARTs' and
    /// the DMA's behaviours.
    pub fn devices(&self, c: &mut devices::bootloader::Config) {
        c.sec_nest = self.self_nest;
        c.timer_rules = self.timer_rules();
        c.uart_strict = self.uart();
        c.dma_stat_hardware = self.dma_stat_hardware;
        c.port_rules = self.port_rules();
        c.sec_hardware = self.sec_hardware;
        c.mdma0_hardware = self.mdma0_hardware;
    }

    /// The ports' rule set, for both chips' device subsets.
    pub fn port_rules(&self) -> devices::gpio::PortRules {
        devices::gpio::PortRules {
            inen_hardware: self.port_inen_hardware,
            data_set_clr_latch: self.port_data_set_clr_hardware,
        }
    }

    /// The eMMC card's latencies into its configuration.
    pub fn emmc(&self, cfg: &mut devices::rsi::RsiConfig) {
        cfg.cmd_ns = self.emmc_cmd_ns.unwrap_or(0);
        cfg.data_ns = self.emmc_data_ns.unwrap_or(0);
        cfg.program_ns = self.emmc_busy_ns.unwrap_or(0);
        cfg.switch_ns = self.emmc_switch_ns;
        cfg.erase_ns = self.emmc_erase_ns;
        cfg.ri_enabled_only = self.emmc_ri_enabled;
        cfg.idmac_lag_ns = self.emmc_idmac_lag_ns.unwrap_or(0);
        // a lag is a streamed phase's
        cfg.stream = self.emmc_stream || cfg.idmac_lag_ns > 0;
        cfg.flag_done = cfg.ri_enabled_only || cfg.stream;
    }

    /// One chip's bus: with `unclaimed_mmr` an unclaimed system MMR is a bus error that raises
    /// `SYS_C0_HW_ERR` on the SEC at `sec`.
    pub fn bus(&self, b: &mut bus::SystemBus, sec: bus::DeviceId) {
        if self.unclaimed_mmr {
            b.set_unmapped_mmr(bus::UnmappedMmr::BusError {
                sec,
                token: devices::sec::Request::Raise(devices::sec::SID_C0_HW_ERR).encode(),
            });
        }
    }

    /// The power-on RAM of one chip's bus: `ram_fill`'s word, or zeros (`fill` false keeps
    /// what the bus holds, a fresh bus's zeros), then the boot ROM's memory initialisation
    /// for `bcode`.
    pub fn power_on_ram(&self, b: &mut bus::SystemBus, fill: bool, bcode: u32) {
        match self.ram_fill {
            Some(w) => b.fill_ram(w),
            None if fill => b.zero_ram(0, u32::MAX),
            None => {}
        }
        for (base, len) in rom::preboot::memory_init(bcode) {
            b.zero_ram(base, len);
        }
    }

    /// This table with every hardware-true key off: the reference boot emulator's readings,
    /// the default before 2026-12-20.
    pub fn reference_compatible(&self) -> StrictSection {
        StrictSection {
            gp_timer_hardware: false,
            dma_stat_hardware: false,
            port_inen_hardware: false,
            port_data_set_clr_hardware: false,
            imask_hardware: false,
            sec_hardware: false,
            mdma0_hardware: false,
            rcu_hardware: false,
            irq_idle_high: false,
            ..*self
        }
    }

    /// Whether every hardware-true key is off (`hardware_true = false`).
    pub fn is_reference_compatible(&self) -> bool {
        *self == self.reference_compatible()
    }

    /// Give `cpu` the core's share; a core that does not model them is refused when one other
    /// than its own default is asked for.
    pub fn apply(&self, cpu: &mut dyn Cpu) -> Result<(), String> {
        let s = self.core();
        if !cpu.set_strict(s) && s != cpu_api::Strict::default() {
            return Err("[strict]: the core does not model these behaviours".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardFile;
    use std::path::Path;

    #[test]
    fn keys_parse_hash_and_default_off() {
        let off = BoardFile::parse("[os]\n", Path::new("/")).unwrap();
        assert_eq!(off.strict, StrictSection::default());
        let explicit = BoardFile::parse("[os]\n[strict]\nself_nest = false\n", Path::new("/"));
        let explicit = explicit.unwrap();
        assert_eq!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&explicit),
            "a key that is off hashes as no table"
        );
        let on = BoardFile::parse("[os]\n[strict]\nself_nest = true\n", Path::new("/")).unwrap();
        assert!(on.strict.self_nest);
        assert!(on.strict.core().self_nest);
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&on)
        );
        let e = BoardFile::parse("[strict]\nself_nest = 1\n", Path::new("/")).unwrap_err();
        assert!(e.contains("[strict] self_nest is `true` or `false`"), "{e}");
        let fill = BoardFile::parse("[os]\n[strict]\nram_fill = 0xdeadbeef\n", Path::new("/"));
        let fill = fill.unwrap();
        assert_eq!(fill.strict.ram_fill, Some(0xdead_beef));
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&fill)
        );
        let u = BoardFile::parse("[os]\n[strict]\nunclaimed_mmr = true\n", Path::new("/"));
        let u = u.unwrap();
        assert!(u.strict.unclaimed_mmr);
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&u)
        );
        let e = BoardFile::parse(
            "[os]\n[strict]\nemmc_cmd_ns = 0\nemmc_data_ns = 0\nemmc_busy_ns = 0\n",
            Path::new("/"),
        );
        assert_eq!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&e.unwrap()),
            "a latency of 0 hashes as no key"
        );
        let m = BoardFile::parse(
            "[os]\n[strict]\nemmc_cmd_ns = 20000\nemmc_data_ns = 300000\nemmc_busy_ns = 2000000\n",
            Path::new("/"),
        )
        .unwrap();
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&m)
        );
        let mut cfg = devices::rsi::RsiConfig::default();
        m.strict.emmc(&mut cfg);
        assert_eq!(
            (cfg.cmd_ns, cfg.data_ns, cfg.program_ns),
            (20_000, 300_000, 2_000_000)
        );
        let mut cfg = devices::rsi::RsiConfig::default();
        off.strict.emmc(&mut cfg);
        assert_eq!(
            (cfg.cmd_ns, cfg.data_ns, cfg.program_ns),
            (0, 0, devices::rsi::RsiConfig::default().program_ns)
        );
        // the done-bit line only with a key that concerns it
        assert!(!cfg.flag_done);
        for key in ["ri_enabled = true", "stream = true", "idmac_lag_ns = 100"] {
            let f = BoardFile::parse(&format!("[os]\n[strict]\nemmc_{key}\n"), Path::new("/"));
            let mut cfg = devices::rsi::RsiConfig::default();
            f.unwrap().strict.emmc(&mut cfg);
            assert!(cfg.flag_done, "{key}");
        }
        let se = BoardFile::parse(
            "[os]\n[strict]\nemmc_busy_ns = 300000000\nemmc_switch_ns = 0\nemmc_erase_ns = 50000000\n",
            Path::new("/"),
        )
        .unwrap();
        let busy = BoardFile::parse("[os]\n[strict]\nemmc_busy_ns = 300000000\n", Path::new("/"));
        assert_ne!(
            crate::os_snap::config_hash(&busy.unwrap()),
            crate::os_snap::config_hash(&se),
            "a switch time of 0 is not the busy time"
        );
        let mut cfg = devices::rsi::RsiConfig::default();
        se.strict.emmc(&mut cfg);
        assert_eq!(
            (cfg.program_ns, cfg.switch_busy_ns(), cfg.erase_busy_ns()),
            (300_000_000, 0, 50_000_000)
        );
        let c = BoardFile::parse("[os]\n[strict]\ncycles_offset = -400\n", Path::new("/"));
        let c = c.unwrap();
        assert_eq!(c.strict.start_cycles(), [400, 0]);
        let c = BoardFile::parse("[os]\n[strict]\ncycles_offset = 1000\n", Path::new("/"));
        let c = c.unwrap();
        assert_eq!(c.strict.start_cycles(), [0, 1000]);
        assert_eq!(off.strict.start_cycles(), [0, 0]);
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&c)
        );
        let mut m: Box<dyn Cpu> = Box::new(cpu_bf::interp::Interp::new());
        let mut s: Box<dyn Cpu> = Box::new(cpu_bf::interp::Interp::new());
        c.strict.reset_cycles([&mut m, &mut s]);
        assert_eq!((m.regs().cycles64(), s.regs().cycles64()), (0, 1000));
        let u = BoardFile::parse(
            "[os]\n[strict]\nuart_baud = true\nuart_gate = true\n",
            Path::new("/"),
        );
        let u = u.unwrap();
        assert_eq!(
            u.strict.uart(),
            devices::dma::UartStrict {
                baud: true,
                gate: true
            }
        );
        assert_eq!(off.strict.uart(), devices::dma::UartStrict::default());
        let none = BoardFile::parse("[os]\n", Path::new("/")).unwrap();
        for k in [
            "codec_boot_ns = 5000",
            "codec_clocks = true",
            "emmc_ri_enabled = true",
            "emmc_stream = true",
            "emmc_idmac_lag_ns = 500",
        ] {
            let f = BoardFile::parse(&format!("[os]\n[strict]\n{k}\n"), Path::new("/")).unwrap();
            assert_ne!(f.strict.hash(7), none.strict.hash(7), "{k}");
        }
        // the hardware-true keys: on by default, each `= true` as no key, each `= false` its own
        for k in HARDWARE_TRUE_KEYS {
            let on = BoardFile::parse(&format!("[os]\n[strict]\n{k} = true\n"), Path::new("/"));
            let on = on.unwrap();
            assert_eq!(on.strict, off.strict, "{k}");
            assert_eq!(
                crate::os_snap::config_hash(&on),
                crate::os_snap::config_hash(&off),
                "{k} = true hashes as no table"
            );
            let f = BoardFile::parse(&format!("[os]\n[strict]\n{k} = false\n"), Path::new("/"));
            let f = f.unwrap();
            assert_ne!(f.strict.hash(7), none.strict.hash(7), "{k}");
            assert!(!f.strict.is_reference_compatible(), "{k}: only one off");
        }
        assert_eq!(
            off.strict.timer_rules(),
            devices::timer::TimerRules::HardwareTrue
        );
        let g = BoardFile::parse(
            "[os]\n[strict]\ngp_timer_hardware = false\n",
            Path::new("/"),
        );
        assert_eq!(
            g.unwrap().strict.timer_rules(),
            devices::timer::TimerRules::ReferenceCompatible
        );
        let mut c = devices::bootloader::Config::new();
        off.strict.devices(&mut c);
        assert!(c.dma_stat_hardware);
        assert_eq!(c.port_rules, devices::gpio::PortRules::HARDWARE_TRUE);
        assert_eq!(c.port_rules, devices::gpio::PortRules::default());
        assert_eq!(c.timer_rules, devices::timer::TimerRules::HardwareTrue);
        let ds = BoardFile::parse(
            "[os]\n[strict]\ndma_stat_hardware = false\n",
            Path::new("/"),
        );
        let mut c = devices::bootloader::Config::new();
        ds.unwrap().strict.devices(&mut c);
        assert!(!c.dma_stat_hardware);
        let pi = BoardFile::parse(
            "[os]\n[strict]\nport_inen_hardware = false\n",
            Path::new("/"),
        );
        let pi = pi.unwrap().strict.port_rules();
        assert!(!pi.inen_hardware && pi.data_set_clr_latch);
        let pd = BoardFile::parse(
            "[os]\n[strict]\nport_data_set_clr_hardware = false\n",
            Path::new("/"),
        );
        let pd = pd.unwrap().strict.port_rules();
        assert!(!pd.data_set_clr_latch && pd.inen_hardware);
        let im = BoardFile::parse("[os]\n[strict]\nimask_hardware = false\n", Path::new("/"));
        let im = im.unwrap().strict.core();
        assert!(!im.imask_unmaskable && !im.self_nest);
        assert!(off.strict.core().imask_unmaskable);
        assert_eq!(off.strict.core(), cpu_api::Strict::default());
        // the umbrella: every hardware-true key, each overridable, hashed as the keys it sets
        let all = BoardFile::parse("[os]\n[strict]\nhardware_true = true\n", Path::new("/"));
        let all = all.unwrap();
        assert_eq!(
            all.strict, off.strict,
            "hardware_true = true is the default"
        );
        assert_eq!(
            crate::os_snap::config_hash(&all),
            crate::os_snap::config_hash(&off)
        );
        let each = HARDWARE_TRUE_KEYS
            .iter()
            .map(|k| format!("{k} = false\n"))
            .collect::<String>();
        let each = BoardFile::parse(&format!("[os]\n[strict]\n{each}"), Path::new("/")).unwrap();
        let ref_ = BoardFile::parse("[os]\n[strict]\nhardware_true = false\n", Path::new("/"));
        let ref_ = ref_.unwrap();
        assert_eq!(ref_.strict, each.strict);
        assert_eq!(ref_.strict, off.strict.reference_compatible());
        assert!(ref_.strict.is_reference_compatible() && !off.strict.is_reference_compatible());
        assert_eq!(
            crate::os_snap::config_hash(&ref_),
            crate::os_snap::config_hash(&each)
        );
        assert!(!ref_.strict.gp_timer_hardware && !ref_.strict.dma_stat_hardware);
        assert!(!ref_.strict.port_inen_hardware && !ref_.strict.port_data_set_clr_hardware);
        assert!(!ref_.strict.imask_hardware && !ref_.strict.self_nest);
        let mut c = devices::bootloader::Config::new();
        ref_.strict.devices(&mut c);
        let mut r = devices::bootloader::Config::new();
        r.reference_compatible();
        assert_eq!(
            (c.timer_rules, c.dma_stat_hardware, c.port_rules),
            (r.timer_rules, r.dma_stat_hardware, r.port_rules)
        );
        assert_eq!(r.port_rules, devices::gpio::PortRules::REFERENCE_COMPATIBLE);
        let but = BoardFile::parse(
            "[os]\n[strict]\nhardware_true = false\ndma_stat_hardware = true\n",
            Path::new("/"),
        );
        let but = but.unwrap();
        assert!(but.strict.dma_stat_hardware && !but.strict.imask_hardware);
        // the reference-compatible file hashes as a file without the table did before the
        // default changed: the five keys' tags are what tell the two apart
        assert_ne!(
            crate::os_snap::config_hash(&ref_),
            crate::os_snap::config_hash(&off),
        );
        let e = BoardFile::parse("[strict]\nhardware_true = 1\n", Path::new("/")).unwrap_err();
        assert!(
            e.contains("[strict] hardware_true is `true` or `false`"),
            "{e}"
        );
        let pc = BoardFile::parse("[os]\n[strict]\npeer_crc = true\n", Path::new("/")).unwrap();
        assert!(pc.strict.peer_crc && !off.strict.peer_crc);
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&pc)
        );
        assert_ne!(
            crate::os_snap::config_hash(&off),
            crate::os_snap::config_hash(&u)
        );
        let e = BoardFile::parse("[strict]\nemmc_busy_ns = -5\n", Path::new("/")).unwrap_err();
        assert!(e.contains("[strict] emmc_busy_ns is a time in ns"), "{e}");
        let e = BoardFile::parse("[strict]\nram_fill = -1\n", Path::new("/")).unwrap_err();
        assert!(e.contains("[strict] ram_fill is a 32-bit word"), "{e}");
        let e = BoardFile::parse("[strict]\nsnen = true\n", Path::new("/")).unwrap_err();
        assert!(e.contains("[strict] has no key `snen`"), "{e}");
    }

    #[test]
    fn apply_reaches_both_tiers() {
        let s = StrictSection {
            self_nest: true,
            ..StrictSection::default()
        };
        let mut i = cpu_bf::interp::Interp::new();
        s.apply(&mut i).unwrap();
        assert!(i.strict().self_nest);
        let mut t = cpu_bf::translate::Translator::new();
        s.apply(&mut t).unwrap();
        assert!(t.strict().self_nest);
        let mut n = cpu_api::null::NullCpu::new(Vec::new());
        assert!(s.apply(&mut n).is_err());
        StrictSection::default().apply(&mut n).unwrap();
    }

    /// With `unclaimed_mmr` an unclaimed system MMR raises SID 7 on the SEC; without, storage.
    #[test]
    fn unclaimed_mmr_raises_the_core_hardware_error() {
        use cpu_api::{Bus, Width};
        let lines = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let mut b = bus::SystemBus::new(bus::CoreId(0), bus::MemoryMap::bf703_with_ddr(0x1000));
        let l = lines.clone();
        b.set_mmr_hook(Some(Box::new(move |e: &cpu_api::MmrEvent<'_>| {
            if let cpu_api::MmrEvent::Line(s) = e {
                l.borrow_mut().push(s.to_string());
            }
        })));
        let sec = b.add_device(Box::new(devices::sec::Sec::new())).unwrap();
        StrictSection::default().bus(&mut b, sec);
        b.write(0x2000_0100, Width::B4, 5).unwrap();
        assert_eq!(b.read(0x2000_0100, Width::B4).unwrap(), 5, "off: storage");
        let on = StrictSection {
            unclaimed_mmr: true,
            ..StrictSection::default()
        };
        on.bus(&mut b, sec);
        assert_eq!(b.read(0x2000_0100, Width::B4).unwrap(), 0);
        assert_eq!(
            *lines.borrow(),
            ["bus error 20000100", "sec raise 7 (masked)"],
            "SID 7 is raised; its SCTL.SEN is clear here"
        );
    }

    /// The fill reaches DDR; the ROM's initialisation zeroes L2 and L1 unless NOMEMINIT.
    #[test]
    fn ram_fill_survives_where_the_rom_does_not_zero() {
        use cpu_api::{Bus, Width};
        let s = StrictSection {
            ram_fill: Some(0x5a5a_a5a5),
            ..StrictSection::default()
        };
        let mut b = bus::SystemBus::new(bus::CoreId(0), bus::MemoryMap::bf703_with_ddr(0x1000));
        s.power_on_ram(&mut b, false, 0);
        assert_eq!(b.read(0x8000_0000, Width::B4).unwrap(), 0x5a5a_a5a5);
        assert_eq!(
            b.read(0x0800_0000, Width::B4).unwrap(),
            0,
            "L2 zeroed by the ROM"
        );
        assert_eq!(
            b.read(0x1180_0000, Width::B4).unwrap(),
            0,
            "L1 zeroed by the ROM"
        );
        s.power_on_ram(&mut b, true, rom::preboot::BCODE_NOMEMINIT);
        assert_eq!(b.read(0x0800_0000, Width::B4).unwrap(), 0x5a5a_a5a5);
        let mut z = bus::SystemBus::new(bus::CoreId(0), bus::MemoryMap::bf703_with_ddr(0x1000));
        z.write(0x8000_0000, Width::B4, 7).unwrap();
        StrictSection::default().power_on_ram(&mut z, true, 0);
        assert_eq!(z.read(0x8000_0000, Width::B4).unwrap(), 0, "no fill: zeros");
    }
}
