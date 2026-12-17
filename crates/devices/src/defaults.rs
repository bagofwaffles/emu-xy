//! Status bits the hardware sets by itself, and the register state a run inherits.
//!
//! The reference boot emulator's model of every register it does not model is the backing store: a
//! register reads back what was last written, initially 0 or `mmr_init`, with `read_or`/`read_and`
//! masks on the few status registers whose bits the hardware sets on its own (the reference's
//! source, lines 26–27, 88, 303–306, 1114–1115, 1202–1204; the values come from the scenario
//! builder `boot_run.py` lines 45–53). This module is that table, with each entry's provenance, and
//! the derivation of the post-INIT state.
//!
//! **HRM unverified** for every bit; the reason column rests on the firmware's own waits as
//! the notes describe them.

use bus::SystemBus;
use std::collections::BTreeMap;
use trace_entry::Entry;

/// A re-export so the post-INIT derivation can take parsed `mmr.log` entries without this
/// crate depending on the `trace` crate (the entry shape is the one `trace::format::Entry`
/// has; the replay test converts).
pub mod trace_entry {
    use cpu_api::Width;

    /// One `mmr.log` access, as `trace::format::Entry` carries it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Entry {
        /// A read.
        Read { addr: u32, width: Width, value: u64 },
        /// A write.
        Write { addr: u32, width: Width, value: u64 },
    }
}

/// One status default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusDefault {
    /// The register.
    pub addr: u32,
    /// Its name.
    pub name: &'static str,
    /// Bits a read always returns set (the reference's `read_or`).
    pub read_or: u64,
    /// Bits a read may return (the reference's `read_and`); `None` for all.
    pub read_and: Option<u64>,
    /// An initial value (the reference's `mmr_init`).
    pub init: Option<u32>,
    /// Where the reference gets it.
    pub refboot: &'static str,
    /// Why the hardware behaves so, as far as the notes say.
    pub reason: &'static str,
}

/// `RCU0_STAT`.
pub const RCU0_STAT: u32 = 0x2000_0004;
/// `CGU0_STAT`.
pub const CGU0_STAT: u32 = 0x2000_2008;
/// `DMC0_STAT`.
pub const DMC0_STAT: u32 = 0x200c_0008;
/// `UART0_STAT`.
pub const UART0_STAT: u32 = 0x2005_f008;
/// `UART1_STAT`.
pub const UART1_STAT: u32 = 0x2005_f408;

/// The status defaults the reference installs for every bootloader run.
pub const STATUS_DEFAULTS: &[StatusDefault] = &[
    StatusDefault {
        addr: RCU0_STAT,
        name: "RCU0_STAT",
        read_or: 0,
        read_and: None,
        init: Some(0x100),
        refboot: "boot_run.py 45, 167: mmr_init {20000004: 0x100} in the INIT and main runs",
        reason: "the boot mode the reset control unit latched from the straps: BMODE 1, SPI \
                 master boot (observed in the INIT stage: `RCU0_STAT` boot mode 0x100 selects \
                 the SPI2_CLK write; 0x300 is UART boot). The emulator's ROM reads it too.",
    },
    StatusDefault {
        addr: CGU0_STAT,
        name: "CGU0_STAT",
        read_or: 0x5,
        read_and: Some(0x5),
        init: None,
        refboot: "boot_run.py 46, 52-53: read_or {20002008: 0x5}, read_and {20002008: 0x5}",
        reason: "the PLL lock and clock-alignment bits `init_cgu` and `pwr_set_freq` wait for \
                 (observed: the INIT stage waits for lock); \
                 the and-mask keeps the busy bits clear whatever was written.",
    },
    StatusDefault {
        addr: DMC0_STAT,
        name: "DMC0_STAT",
        read_or: 0x4,
        read_and: None,
        init: None,
        refboot: "boot_run.py 46, 52: read_or {200c0008: 0x4}",
        reason: "MEMINITDONE: `dmc_program` starts the JEDEC initialisation and waits for it \
                 (observed).",
    },
    StatusDefault {
        addr: UART0_STAT,
        name: "UART0_STAT",
        read_or: 0xa0,
        read_and: None,
        init: None,
        refboot: "boot_run.py 52: read_or {2005f008: 0xa0} (main runs only)",
        reason: "THRE and TEMT: the transmitter is always empty, so a polled wait for the TX \
                 path to drain ends at once (the INIT stage's UART-boot path waits for TEMT; \
                 `write_raw` waits for its TX DMA).",
    },
    StatusDefault {
        addr: UART1_STAT,
        name: "UART1_STAT",
        read_or: 0xa0,
        read_and: None,
        init: None,
        refboot: "boot_run.py 52: read_or {2005f408: 0xa0} (main runs only)",
        reason: "as UART0_STAT, for the Nordic's link.",
    },
];

/// Install the status defaults on `bus`.
pub fn install_status_defaults(bus: &mut SystemBus) {
    for d in STATUS_DEFAULTS {
        if d.read_or != 0 {
            bus.read_or(d.addr, d.read_or);
        }
        if let Some(and) = d.read_and {
            bus.read_and(d.addr, and);
        }
        if let Some(v) = d.init {
            bus.mmr_init(d.addr, v);
        }
    }
}

/// The post-INIT register state: the last 32-bit value the INIT stage wrote to each MMR
/// (the reference's main runs start with it, `boot_run.py` `init_state`: "Every MMR starts with the
/// last value the original INIT run wrote to it"), plus
/// `RCU0_STAT`. In the emulator the INIT stage runs for real; this is for starting a run at
/// the main image's `_start` as the splice scenarios do. The values are derived from a log,
/// never embedded.
pub fn post_init_state(init_log: impl IntoIterator<Item = Entry>) -> BTreeMap<u32, u32> {
    let mut st = BTreeMap::new();
    st.insert(RCU0_STAT, 0x100);
    for e in init_log {
        if let Entry::Write {
            addr,
            width: cpu_api::Width::B4,
            value,
        } = e
        {
            st.insert(addr, value as u32);
        }
    }
    st
}

/// Install a post-INIT state.
pub fn install_mmr_init(bus: &mut SystemBus, state: &BTreeMap<u32, u32>) {
    for (&a, &v) in state {
        bus.mmr_init(a, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use cpu_api::Width;

    #[test]
    fn status_bits_read_as_the_firmware_waits_for_them() {
        let (mut b, _) = bus();
        install_status_defaults(&mut b);
        assert_eq!(r32(&mut b, RCU0_STAT), 0x100);
        assert_eq!(r32(&mut b, CGU0_STAT), 5);
        w32(&mut b, CGU0_STAT, 0xff);
        assert_eq!(r32(&mut b, CGU0_STAT), 5, "the and-mask");
        assert_eq!(r32(&mut b, DMC0_STAT), 4);
        w32(&mut b, DMC0_STAT, 0x10);
        assert_eq!(r32(&mut b, DMC0_STAT), 0x14);
        assert_eq!(r32(&mut b, UART0_STAT), 0xa0);
        assert_eq!(r32(&mut b, UART1_STAT), 0xa0);
        let st = post_init_state([
            Entry::Write {
                addr: 0x2000_2000,
                width: Width::B4,
                value: 0x2000,
            },
            Entry::Write {
                addr: 0x2000_2000,
                width: Width::B4,
                value: 0x2001,
            },
            Entry::Read {
                addr: 0x2000_2004,
                width: Width::B4,
                value: 7,
            },
            Entry::Write {
                addr: 0x2000_2008,
                width: Width::B2,
                value: 1,
            },
        ]);
        assert_eq!(st.get(&0x2000_2000), Some(&0x2001));
        assert_eq!(st.get(&0x2000_2004), None);
        assert_eq!(
            st.get(&0x2000_2008),
            None,
            "only 32-bit writes, as boot_run.py"
        );
        assert_eq!(st.get(&RCU0_STAT), Some(&0x100));
        install_mmr_init(&mut b, &st);
        assert_eq!(r32(&mut b, 0x2000_2000), 0x2001);
    }
}
