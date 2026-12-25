//! MSI0 (the "RSI"): the slave's eMMC host controller, a Synopsys DesignWare mobile-storage
//! host as ADI's `adi_rsi_synopsys_3891-0.c` drives it, with an eMMC card behind it that
//! answers the command set the bootloader's `rsi.c` and the OS issue, backed by a
//! [`CardStore`] over an [`images::emmc::EmmcImage`].
//!
//! HRM Rev 1.0 chapter 33, "Mobile Storage Interface (MSI)". Addresses from Table A-36 (p.
//! 2155-2156), base `0x20076000`; field tables 33-18..33-48 (p. 1777-1830). The firmware's
//! DesignWare names (its `adi_rsi.c`) map to the HRM's as noted: `CTL` `0x00` (Table
//! 33-28, p. 1792: bit 0 CTLRST, 1 FIFORST, 2 DMARST, all auto-cleared; bit 4 INTEN; bit 25 INTDMAC
//! = the firmware's USE_IDMAC), `CLKDIV` `0x08` (Table 33-24: DIV0 7:0, divide by `2 × DIV0`, 0
//! bypasses), `CLKEN` `0x10`, `CTYPE` `0x18` (Table 33-29, p. 1795: bit 0 WIDNIB0 4-bit, bit 16
//! WIDBYTE0 8-bit), `BLKSIZ` `0x1c`, `BYTCNT` `0x20`, `IMSK` `0x24`, `CMDARG` `0x28`, `CMD` `0x2c`
//! (Table 33-26, p. 1786: 5:0 INDX, 6 RXPECT, 7 RLEN, 8 CHKRESPCRC, 9 DXPECT, 10 RDWR, 11 XFRMODE
//! stream, 13 WTPRIVDATA, 21 UCLKREGS, 29 USEHOLDREG, 31 STARTCMD, cleared when the CIU takes the
//! command), `RESP0`–`RESP3` `0x30`–`0x3c`, `MSKISTAT` `0x40`, `ISTAT` `0x44` (Table 33-38, p.
//! 1810, all R/W1C: 0 CD card detect, 1 RE, 2 CMDDONE, 3 DTO, 4 TXDR, 5 RXDR, 6 RCRC, 7 DCRC, 8
//! RTO, 9 DRTO, 10 HTO, 11 FRUN, 12 HLE, 13 SBEBCI, 14 ACD, 15 EBE), `FIFOTH` `0x4c`, `CDETECT`
//! `0x50` (Table 33-22, p. 1782: bit 0 the `card_detect_n` input, 1 = no card), `DEBNCE` `0x64`,
//! `BUSMODE` `0x80` (Table 33-20, p. 1779: 0 SWR self-clearing, 7 DE the IDMAC enable, 10:8 PBL
//! R/NW), `DBADDR` `0x88`, `IDSTS` `0x8c` (Table 33-36, p. 1803-1805: 0 TI, 1 RI, 2 FBE, 4 DU, 5
//! CES, 8 NIS, 9 AIS, all R/W1C; 12:10 EB and 16:13 FSM read-only), `IDINTEN` `0x90` (Table 33-35,
//! p. 1801-1802: the same bit positions 0, 1, 2, 4, 5 as enables, 8 NI, 9 AI), `CDTHRCTL` `0x100`.
//! SEC source `MSI0_STAT` = 72 = `0x48`, level (Tables 33-2, 8-2). The card clock is `SCLK0 / 2`
//! (Table 33-11, `UHS_EXT` 31:30 = 0, never written) divided by `CLKDIV`. Descriptors (Table 33-5,
//! p. 1732): DES0 OWN 31, ER 5, CH 4, FS 3, LD 2, DIC 1; DES1 BS1 12:0; DES2 buffer 1; DES3 the
//! next descriptor with CH.
//!
//! Behaviour (`// observed:` throughout, from the rebuilt driver and `rsi.c`):
//! - `CMD` with START issues a command: START reads back clear at once (`0x8c04a204` spins on
//!   it); a clock-update command (bit 21) does nothing else; any other reaches the card, whose
//!   answer lands in `RESP0..3` and raises command done (`ISTAT` bit 2, polled) after the command's
//!   clocks at the current card clock (`CLKDIV`: `SCLK0 / 2 / (2 × CLKDIV)`, or `/ 1` when zero;
//!   `rsi_set_clock_div`), or RTO (bit 8) when the card does not answer. A long response is `RESP3`
//!   = bits 127:96 down to `RESP0` = bits 31:0 (`adi_rsi_get_long_response`).
//! - A data command moves `BYTCNT` bytes through the internal DMA (`BUSMODE` bit 7, `CTL` bit
//!   25, the descriptor chain at `DBADDR`: `{ctrl, size, buffer, next}` per descriptor with OWN
//!   bit 31, CH bit 4, FS bit 3, LD bit 2, `adi_rsi_setup_idma`'s shape) and raises data
//!   transfer over (bit 3) after the data's clocks at the bus width; OWN is cleared on each
//!   descriptor used. Without the IDMAC the data is dropped (the firmware never uses PIO).
//! - `IDSTS` and `IDINTEN` live in the MMR backing. A write to `IDSTS` clears the W1C bits
//!   written as 1 (Table 33-36); `IDINTEN` stores bits 0, 1, 2, 4, 5, 8, 9 (Table 33-35). When
//!   the IDMAC has moved a data command's bytes it sets `IDSTS.TI` (a write) or `IDSTS.RI` (a
//!   read), unless every descriptor it closed had DES0 DIC (bit 1) set (Table 33-5, p. 1733:
//!   DIC "prevents the setting of the TI/RI bit"); TI and RI are set whatever `IDINTEN` holds
//!   (the field descriptions on p. 1805 carry no condition), unless `RsiConfig::ri_enabled_only`
//!   (`[strict] emmc_ri_enabled`) takes the IDMAC section's reading instead (p. 33-13, step 10:
//!   "by setting the receive interrupt, when enabled"). The manual is ambiguous here, so with
//!   `RsiConfig::flag_done` a done bit requested with its enable clear is logged `rsi flag idsts
//!   ...`: an OS that polls it with `IDINTEN` clear relies on the reading the model takes.
//!   `NIS` is set with them only when the bit set is enabled in `IDINTEN` ("only unmasked bits affect this bit", p. 1804). A
//!   chain that ends at a descriptor whose OWN bit is clear before `BYTCNT` bytes moved sets
//!   `IDSTS.DU` (p. 1734 step 5), and `AIS` with it when `IDINTEN.DU` is set. `FBE` (an SCB
//!   error response) and `CES` (the OR of the card errors while the IDMAC is active) are never
//!   set: the model has no bus errors, and its only card error during a data command is a
//!   response timeout, which ends the command before the IDMAC runs. The FSM and EB fields read
//!   0, DMA idle: the data phase is one event, every byte moved at its end, unless
//!   `RsiConfig::stream` (`[strict] emmc_stream`) moves each block as the card's bus delivers
//!   it (p. 33-13, steps 7 and 8), `DTO` with the last, and `RsiConfig::idmac_lag_ns` lands a
//!   read's last block that long after `DTO` (an assumed bound: DTO says the bytes reached the
//!   FIFO). The card is done at `DTO`: it takes the next command while the IDMAC finishes. A
//!   command issued before the phase's end drops what is left of it, streamed or not.
//! - The interrupt is the OR of the BIU's and the IDMAC's (NOTE p. 1736): `ISTAT & IMSK`, or
//!   `IDSTS.NIS` with `IDINTEN.NI`, or `IDSTS.AIS` with `IDINTEN.AI`; both under `CTL.INTEN` (Table
//!   33-28, p. 1793: "the int port is 1 only when this bit is 1 and one or more unmasked interrupts
//!   are set"). The factory firmware never writes `IDSTS` or `IDINTEN` (observed), so for it
//!   `IDINTEN` stays 0 and only the BIU term counts.
//! - `MSKISTAT` reads `ISTAT & IMSK`; the source is a level, the interrupt above, re-evaluated
//!   after every `ISTAT`/`IMSK`/`CTL`/`IDSTS`/`IDINTEN` write and at the source's retire.
//! - `CDETECT` reads 0: a card is present (polled).
//! - **The card** follows the eMMC state machine for what the firmware does: CMD0, CMD1 (`RESP0`
//!   bit 31 busy-ready, polled; `RsiConfig::op_cond_polls` answers "busy" that many times first),
//!   CMD2 (CID), CMD3 (set RCA; `rsi.c` uses `0x5a7e`), CMD9 (CSD), CMD7 (select), CMD6 (SWITCH of
//!   an EXT_CSD byte, write-byte, set-bits and clear-bits modes; PARTITION_CONFIG `[179]` bits 2:0
//!   select the user area or a boot partition), CMD8 (SEND_EXT_CSD, 512 bytes), CMD13 (R1 with
//!   READY_FOR_DATA, bit 8, clear for `RsiConfig::program_ns` after a write,
//!   `RsiConfig::erase_ns` after an erase and `RsiConfig::switch_ns` after a switch, each
//!   `program_ns` when unset; polled), CMD16, CMD17/CMD18 (reads of `BYTCNT / BLKSIZ` sectors from the argument), CMD12
//!   (stop), CMD23 (block count, bit 31 reliable write), CMD24/CMD25 (writes), CMD35/CMD36/CMD38
//!   (erase of the erase groups holding the start and end sectors; erased sectors read zero).
//!   SD-only commands (CMD55, ACMD41, ACMD6, ACMD42) get no response.
//! - **CSD and EXT_CSD** carry what the firmware reads: CSD ERASE_GRP_SIZE and ERASE_GRP_MULT both
//!   31 (`rsi_get_erase_grp_size` = 32 × 32 = `0x400` sectors), EXT_CSD SEC_COUNT `[212..215]` =
//!   the container's user area, BOOT_SIZE_MULT `[226]` = the container's, OPTIMAL_WRITE_SIZE
//!   `[265]` = 8, DEVICE_TYPE `[196]` = 26 and 52 MHz (so `rsi_switch_high_speed` writes HS_TIMING
//!   = 1 and runs the clock at 52 MHz), DRIVER_STRENGTH `[197]` without bit 3, EXT_CSD_REV = 7,
//!   ERASED_MEM_CONT = 0. The CID names this model (no vendor's id is imitated).
//! - Every command is appended to a log (`Rsi::command_log`) with its time, word, argument,
//!   response and data length, and traced as `rsi cmd <n> <arg>` / `rsi data ...`.
//! - **Flush and cache** (`docs/devices/rsi.md` "Cache and flush"; JESD84-B51 is not in the
//!   reference set, its cache text is read as a vendor data sheet reproduces it, ISSI
//!   IS21/22TF16G-128G Rev. A9 §8.5-8.6): a FLUSH_CACHE switch (`[32]` bit 0) is numbered over the
//!   run, keeps the card busy for `RsiConfig::flush_ns` and commits the cache; one that
//!   `RsiConfig::flush_fail` names commits nothing and reports R1 ERROR (bit 19, JEDEC unverified)
//!   in the first response after its busy time. With `RsiConfig::cache` the card advertises
//!   CACHE_SIZE and, while CACHE_CTRL `[33]` bit 0 is 1, holds writes and erases in the store's
//!   cache (`CardStore::cache_write`); CACHE_CTRL 1 to 0 commits; CMD0 turns it off and loses it
//!   (the loss assumed), and so does every board reset (the board drops it, `board::os_reset`).
//!   Reliable and forced-programming writes go through (assumed). Every CMD6 and every loss is an
//!   `EmmcEvent` in the store's log, `emmc.log`.
//!
//! At rest (`docs/devices/rsi.md`, "At rest"): `CMD` resets to `0x20000000`, `USEHOLDREG` set
//! (HRM Table A-36). The other reset values the HRM gives (`TMOUT`, `BLKSIZ`, `BYTCNT`, `STAT`,
//! `FIFOTH`, `DEBNCE`) and the user ID and card reset words it leaves out are backing-store
//! presets of the OS board (`bus::measured::reset_values_hand`); the version and configuration
//! words are read-only constants the bus answers before this model (`constants.tsv`).
//!
//! Not modelled: the data FIFO and PIO, the FIFO thresholds, stream commands, boot mode
//! (CMD0 with `0xFFFFFFFA`), RPMB and general-purpose partitions, write protection, HS200
//! tuning, response CRCs (always good), the card-detect and debounce logic, the clock enable's
//! low-power mode, the effect of the `CTL` and `BUSMODE` resets (the bits only clear; `IDSTS` is
//! not cleared by `BUSMODE.SWR`), ring (non-chained) descriptors, the poll demand register and
//! the IDMAC's suspend state (a DU ends the transfer), `IDSTS` FBE, CES, EB and FSM (above),
//! `STAT`, `UHS_EXT`.

use crate::sec::Request;
use bus::{Device, DeviceCtx, DeviceId, EventHandle, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use images::emmc::{EmmcImage, Partition, SECTOR};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::Arc;

/// The block's base.
pub const MSI0_BASE: u32 = 0x2007_6000;
/// Register offsets.
pub const CTL: u32 = 0x00;
pub const CLKDIV: u32 = 0x08;
pub const CLKEN: u32 = 0x10;
pub const CTYPE: u32 = 0x18;
pub const BLKSIZ: u32 = 0x1c;
pub const BYTCNT: u32 = 0x20;
pub const IMSK: u32 = 0x24;
pub const CMDARG: u32 = 0x28;
pub const CMD: u32 = 0x2c;
pub const RESP0: u32 = 0x30;
/// `CMD`'s reset value: `USEHOLDREG` (bit 29) set (HRM Appendix A, Table A-36; the master reads
/// it at rest).
pub const CMD_RESET: u32 = 1 << 29;
pub const MSKISTAT: u32 = 0x40;
pub const ISTAT: u32 = 0x44;
pub const CDETECT: u32 = 0x50;
pub const BUSMODE: u32 = 0x80;
pub const DBADDR: u32 = 0x88;
pub const IDSTS: u32 = 0x8c;
/// The bytes moved to or from the card (not modelled: reads as last written).
pub const TCBCNT: u32 = 0x5c;
pub const IDINTEN: u32 = 0x90;
/// `BUSMODE.SWR`, the IDMAC software reset (self-clearing).
pub const BUSMODE_SWR: u32 = 1 << 0;
/// `BUSMODE.PBL`, the programmable burst length (read-only).
pub const BUSMODE_PBL: u32 = 0x7 << 8;
/// `ISTAT` bits. `ISTAT_CD` is the HRM's CMDDONE (bit 2), not its CD (card detect, bit 0).
pub const ISTAT_RE: u32 = 1 << 1;
pub const ISTAT_CD: u32 = 1 << 2;
pub const ISTAT_DTO: u32 = 1 << 3;
pub const ISTAT_RTO: u32 = 1 << 8;
pub const ISTAT_DRTO: u32 = 1 << 9;
/// `IDSTS` bits (Table 33-36); `IDINTEN` enables the same positions, NI and AI at 8 and 9.
pub const IDSTS_TI: u32 = 1 << 0;
pub const IDSTS_RI: u32 = 1 << 1;
pub const IDSTS_FBE: u32 = 1 << 2;
pub const IDSTS_DU: u32 = 1 << 4;
pub const IDSTS_CES: u32 = 1 << 5;
pub const IDSTS_NIS: u32 = 1 << 8;
pub const IDSTS_AIS: u32 = 1 << 9;
/// The W1C bits of `IDSTS`, and the defined bits of `IDINTEN`.
pub const IDSTS_W1C: u32 = 0x337;
/// DES0 bits (Table 33-5).
pub const DES0_OWN: u32 = 1 << 31;
pub const DES0_LD: u32 = 1 << 2;
pub const DES0_DIC: u32 = 1 << 1;
/// `CMD` bits.
pub const CMD_START: u32 = 1 << 31;
pub const CMD_UPDATE_CLK: u32 = 1 << 21;
pub const CMD_RESP: u32 = 1 << 6;
pub const CMD_LONG: u32 = 1 << 7;
pub const CMD_DATA: u32 = 1 << 9;
pub const CMD_WRITE: u32 = 1 << 10;
/// `CTL` bits.
pub const CTL_INT_ENABLE: u32 = 1 << 4;
pub const CTL_USE_IDMAC: u32 = 1 << 25;
/// The SEC source.
pub const SID: u32 = 0x48;
/// SCLK0 (observed after the INIT stage: 100 MHz).
pub const DEFAULT_SCLK_HZ: u64 = 100_000_000;
/// R1 bits.
pub const R1_READY_FOR_DATA: u32 = 1 << 8;
pub const R1_ADDRESS_OUT_OF_RANGE: u32 = 1 << 31;
pub const R1_ILLEGAL_COMMAND: u32 = 1 << 22;
pub const R1_SWITCH_ERROR: u32 = 1 << 7;
/// R1 bit 19, ERROR: "a general or an unknown error occurred" (JEDEC unverified: the bit a
/// failed flush sets, `docs/devices/rsi.md` "Cache and flush").
pub const R1_ERROR: u32 = 1 << 19;
/// The CACHE_SIZE `[249..252]` a card with `RsiConfig::cache` advertises, in kilobits (1024:
/// 128 KiB; the model never fills it).
pub const CACHE_SIZE_KBIT: u32 = 1024;
/// EXT_CSD CACHE_SIZE.
pub const EXT_CACHE_SIZE: usize = 249;
/// OCR: busy-ready and sector access mode, 1.7–1.95 V and 2.7–3.6 V.
pub const OCR_READY: u32 = 0xc0ff_8080;
/// EXT_CSD indices the firmware uses.
pub const EXT_FLUSH_CACHE: usize = 32;
pub const EXT_CACHE_CTRL: usize = 33;
pub const EXT_POWER_OFF_NOTIFICATION: usize = 34;
pub const EXT_BKOPS_EN: usize = 163;
pub const EXT_ERASE_GROUP_DEF: usize = 175;
pub const EXT_PARTITION_CONFIG: usize = 179;
pub const EXT_BUS_WIDTH: usize = 183;
pub const EXT_HS_TIMING: usize = 185;
pub const EXT_CSD_REV: usize = 192;
pub const EXT_DEVICE_TYPE: usize = 196;
pub const EXT_DRIVER_STRENGTH: usize = 197;
pub const EXT_SEC_COUNT: usize = 212;
pub const EXT_HC_ERASE_GRP_SIZE: usize = 224;
pub const EXT_BOOT_SIZE_MULT: usize = 226;
pub const EXT_OPTIMAL_WRITE_SIZE: usize = 265;

/// Card states (R1 bits 12:9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardState {
    Idle = 0,
    Ready = 1,
    Ident = 2,
    Stby = 3,
    Tran = 4,
    Data = 5,
    Rcv = 6,
    Prg = 7,
}

impl CardState {
    fn from_u8(v: u8) -> CardState {
        match v {
            0 => CardState::Idle,
            1 => CardState::Ready,
            2 => CardState::Ident,
            3 => CardState::Stby,
            4 => CardState::Tran,
            5 => CardState::Data,
            6 => CardState::Rcv,
            _ => CardState::Prg,
        }
    }
}

/// Sectors by (partition, LBA), each 512 bytes, shared: a write puts new ones in place.
pub type Sectors = BTreeMap<(u8, u64), Arc<[u8]>>;

/// The card's contents: the image as loaded plus everything written since, sector by sector,
/// so a snapshot carries only the changes. Shared with the board and tests.
pub struct CardStore {
    /// Shared so that a host thread can read it beside the machine ([`CardStore::base`]).
    base: Arc<EmmcImage>,
    overlay: Sectors,
    /// Writes and erases held in the card's volatile cache since the last successful flush
    /// (`RsiConfig::cache` with CACHE_CTRL on): read back, not yet in `overlay`.
    cache: Sectors,
    /// What [`CardStore::emmc_log`] writes: every CMD6 and every loss of cached data.
    /// Diagnostics: kept across resets, not in a snapshot (like `reset.log`).
    log: Vec<EmmcEvent>,
    /// FLUSH_CACHE switches so far (the last one's 1-based number).
    flushes: u32,
    /// Changes to `overlay` so far, for the host ([`CardStore::revision`]).
    revision: u64,
    /// With [`CardStore::track_changes`]: what changed since [`CardStore::take_changed`].
    track: Option<Changed>,
}

/// What [`CardStore::take_changed`] is to hand over.
#[derive(Default)]
struct Changed {
    /// The contents were replaced (a restore): everything.
    all: bool,
    keys: BTreeSet<(u8, u64)>,
}

/// The sectors that changed since the last look ([`CardStore::take_changed`]), as they stand
/// now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardDelta {
    /// `sectors` is every sector written or erased since the image was loaded, not only the
    /// ones since the last look (the first look, or a restore in between).
    pub whole: bool,
    pub sectors: Sectors,
}

/// One CMD6 SWITCH as the card took it (`emmc.log`, `docs/devices/rsi.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchRecord {
    /// When it was issued, guest ns.
    pub time_ns: u64,
    /// The partition selected when it was issued.
    pub partition: Partition,
    /// The access mode, argument bits 25:24 (0 command set, 1 set bits, 2 clear bits, 3 write
    /// byte).
    pub access: u8,
    /// The EXT_CSD index, bits 23:16.
    pub index: u8,
    /// The value, bits 15:8.
    pub value: u8,
    /// The R1 the CMD6 answered with.
    pub r1: u32,
    /// The status bits the switch raised: ILLEGAL_COMMAND (in `r1` itself), SWITCH_ERROR and
    /// ERROR (in the next response; ERROR once the busy time has passed).
    pub status: u32,
    /// How long the card stays busy after it (READY_FOR_DATA clear), ns.
    pub busy_ns: u64,
    /// A FLUSH_CACHE switch's number, counted from 1 over the run.
    pub flush: Option<u32>,
    /// Sectors this switch committed from the cache (a flush, or CACHE_CTRL turned off).
    pub committed: usize,
}

/// An `emmc.log` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmmcEvent {
    /// A CMD6.
    Switch(SwitchRecord),
    /// Cached sectors lost: at `time_ns`, `sectors` of them, by `cause` (`cmd0`, `power
    /// cycle`, `hardware reset`, `system reset`).
    Dropped {
        time_ns: u64,
        sectors: usize,
        cause: String,
    },
}

/// The short partition name `emmc.log` uses.
pub fn partition_tag(p: Partition) -> &'static str {
    match p {
        Partition::User => "user",
        Partition::Boot1 => "boot1",
        Partition::Boot2 => "boot2",
    }
}

impl EmmcEvent {
    /// The `emmc.log` line (without the newline).
    pub fn line(&self) -> String {
        match self {
            EmmcEvent::Switch(s) => {
                let access = ["cmdset", "set", "clear", "write"][usize::from(s.access & 3)];
                let mut status: Vec<&str> = Vec::new();
                for (bit, name) in [
                    (R1_ILLEGAL_COMMAND, "illegal_command"),
                    (R1_SWITCH_ERROR, "switch_error"),
                    (R1_ERROR, "error"),
                ] {
                    if s.status & bit != 0 {
                        status.push(name);
                    }
                }
                let status = if status.is_empty() {
                    "ok".to_string()
                } else {
                    status.join("+")
                };
                let mut l = format!(
                    "{} cmd6 {} {access} {} 0x{:02x} r1 0x{:08x} {status} busy {}",
                    s.time_ns,
                    partition_tag(s.partition),
                    s.index,
                    s.value,
                    s.r1,
                    s.busy_ns
                );
                if let Some(n) = s.flush {
                    l += &format!(" flush {n}");
                }
                if s.committed > 0 {
                    l += &format!(" committed {}", s.committed);
                }
                l
            }
            EmmcEvent::Dropped {
                time_ns,
                sectors,
                cause,
            } => format!("{time_ns} cache dropped {sectors} ({cause})"),
        }
    }
}

/// What a reset carries across ([`CardStore::run_state`]): the log and the flush count.
#[derive(Clone, Debug, Default)]
pub struct CardRunState {
    log: Vec<EmmcEvent>,
    flushes: u32,
}

/// A shared handle on the store.
pub type CardHandle = Rc<RefCell<CardStore>>;

impl CardStore {
    /// Over `image`.
    pub fn new(image: EmmcImage) -> CardHandle {
        Rc::new(RefCell::new(CardStore {
            base: Arc::new(image),
            overlay: BTreeMap::new(),
            cache: BTreeMap::new(),
            log: Vec::new(),
            flushes: 0,
            revision: 0,
            track: None,
        }))
    }

    /// The image as loaded.
    pub fn image(&self) -> &EmmcImage {
        &self.base
    }

    /// The image as loaded, shared (a host thread that keeps the card's changes reads it).
    pub fn base(&self) -> Arc<EmmcImage> {
        self.base.clone()
    }

    /// The contents changed: `keys` of the overlay, or all of it (`None`).
    fn changed(&mut self, keys: Option<(u8, std::ops::RangeInclusive<u64>)>) {
        self.revision += 1;
        if let Some(t) = &mut self.track {
            match keys {
                Some((p, r)) => t.keys.extend(r.map(|l| (p, l))),
                None => (t.all, t.keys) = (true, BTreeSet::new()),
            }
        }
    }

    /// Keep note of the sectors that change, for [`CardStore::take_changed`] (off by default:
    /// nothing is kept). Host-side only: not in a snapshot, no guest sees it.
    pub fn track_changes(&mut self) {
        self.track = Some(Changed {
            all: true,
            keys: BTreeSet::new(),
        });
    }

    /// The sectors that changed since the last call (the first: all changes since the image was
    /// loaded); nothing without [`CardStore::track_changes`].
    pub fn take_changed(&mut self) -> CardDelta {
        let Some(t) = self.track.as_mut().map(std::mem::take) else {
            return CardDelta::default();
        };
        CardDelta {
            whole: t.all,
            sectors: if t.all {
                self.overlay.clone()
            } else {
                t.keys
                    .iter()
                    .filter_map(|k| Some((*k, self.overlay.get(k)?.clone())))
                    .collect()
            },
        }
    }

    /// Sectors of `p`.
    pub fn sectors(&self, p: Partition) -> u64 {
        self.base.geometry.sectors(p)
    }

    /// Read `buf.len() / 512` sectors from `lba`.
    pub fn read(&self, p: Partition, lba: u64, buf: &mut [u8]) {
        for (i, s) in buf.chunks_mut(SECTOR).enumerate() {
            let l = lba + i as u64;
            match self
                .cache
                .get(&(p as u8, l))
                .or_else(|| self.overlay.get(&(p as u8, l)))
            {
                Some(v) => s.copy_from_slice(&v[..s.len()]),
                None => self.base.read(p, l, s),
            }
        }
    }

    /// Write whole sectors at `lba`.
    pub fn write(&mut self, p: Partition, lba: u64, data: &[u8]) {
        for (i, s) in data.chunks(SECTOR).enumerate() {
            let mut v = vec![0u8; SECTOR];
            v[..s.len()].copy_from_slice(s);
            self.overlay.insert((p as u8, lba + i as u64), v.into());
        }
        if !data.is_empty() {
            let last = lba + data.len().div_ceil(SECTOR) as u64 - 1;
            self.changed(Some((p as u8, lba..=last)));
        }
    }

    /// Erase sectors `[from, to]` to zero.
    pub fn erase(&mut self, p: Partition, from: u64, to: u64) {
        self.changed(Some((p as u8, from..=to)));
        for l in from..=to {
            self.overlay.insert((p as u8, l), [0u8; SECTOR].into());
        }
    }

    /// Write whole sectors at `lba` into the volatile cache (not yet committed).
    pub fn cache_write(&mut self, p: Partition, lba: u64, data: &[u8]) {
        for (i, s) in data.chunks(SECTOR).enumerate() {
            let mut v = vec![0u8; SECTOR];
            v[..s.len()].copy_from_slice(s);
            self.cache.insert((p as u8, lba + i as u64), v.into());
        }
    }

    /// Erase sectors `[from, to]` to zero in the volatile cache (not yet committed).
    pub fn cache_erase(&mut self, p: Partition, from: u64, to: u64) {
        for l in from..=to {
            self.cache.insert((p as u8, l), [0u8; SECTOR].into());
        }
    }

    /// Sectors held in the cache, not committed.
    pub fn cached_sectors(&self) -> usize {
        self.cache.len()
    }

    /// Commit the cache to the non-volatile contents; the sectors committed.
    pub fn commit(&mut self) -> usize {
        let n = self.cache.len();
        let cache = std::mem::take(&mut self.cache);
        for &(p, l) in cache.keys() {
            self.changed(Some((p, l..=l)));
        }
        self.overlay.extend(cache);
        n
    }

    /// Lose the cache at `time_ns` by `cause`, logged when it held anything; the sectors lost.
    pub fn drop_cache(&mut self, time_ns: u64, cause: &str) -> usize {
        let n = self.cache.len();
        self.cache.clear();
        if n > 0 {
            self.log.push(EmmcEvent::Dropped {
                time_ns,
                sectors: n,
                cause: cause.to_string(),
            });
        }
        n
    }

    /// Every CMD6 and every loss of cached data so far.
    pub fn emmc_events(&self) -> &[EmmcEvent] {
        &self.log
    }

    /// `emmc.log`'s text: one line per entry, each ended by `\n`.
    pub fn emmc_log(&self) -> String {
        self.log.iter().map(|e| e.line() + "\n").collect()
    }

    /// FLUSH_CACHE switches so far.
    pub fn flushes(&self) -> u32 {
        self.flushes
    }

    /// The log and the flush count, which a board carries across a reset with
    /// [`CardStore::set_run_state`] (the cache itself is lost).
    pub fn run_state(&self) -> CardRunState {
        CardRunState {
            log: self.log.clone(),
            flushes: self.flushes,
        }
    }

    /// Put back what [`CardStore::run_state`] returned.
    pub fn set_run_state(&mut self, s: CardRunState) {
        self.log = s.log;
        self.flushes = s.flushes;
    }

    /// Sectors written or erased since the image was loaded.
    pub fn changed_sectors(&self) -> usize {
        self.overlay.len()
    }

    /// The sectors written or erased, by (partition, LBA). With [`CardStore::set_changes`], how
    /// a board carries the card across a restore of the RSI's power-on state (a reset,
    /// `docs/board.md` "Resets").
    pub fn changes(&self) -> Sectors {
        self.overlay.clone()
    }

    /// Put back what [`CardStore::changes`] returned.
    pub fn set_changes(&mut self, changes: Sectors) {
        self.overlay = changes;
        self.changed(None);
    }

    /// Counts every change to the non-volatile contents (a write, an erase, a committed
    /// flush, a restore), so a host can tell cheaply that the card changed and when it was
    /// last quiet. Host-side only: not in a snapshot, no guest sees it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The card as it stands: the image as loaded with every write and erase applied, in
    /// every partition (`emu-xy run --out`'s card image, `docs/cli.md` "Outputs"). Writes still
    /// in the volatile cache are not in it: it is what a power-off now would leave.
    pub fn contents(&self) -> EmmcImage {
        let mut img = (*self.base).clone();
        for (&(p, l), v) in &self.overlay {
            if let Some(p) = Partition::from_index(u32::from(p)) {
                img.write(p, l, v);
            }
        }
        img
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.overlay.len() as u64)?;
        for ((p, l), v) in &self.overlay {
            w.put_u8(*p)?;
            w.put_u64(*l)?;
            w.write_all(v)?;
        }
        Ok(())
    }

    /// The cache and the flush count (an `RSI3` snapshot's part).
    fn snapshot_cache(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.cache.len() as u64)?;
        for ((p, l), v) in &self.cache {
            w.put_u8(*p)?;
            w.put_u64(*l)?;
            w.write_all(v)?;
        }
        w.put_u32(self.flushes)
    }

    fn restore_cache(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u64()?;
        self.cache.clear();
        for _ in 0..n {
            let p = r.get_u8()?;
            let l = r.get_u64()?;
            let mut v = vec![0u8; SECTOR];
            r.read_exact(&mut v)?;
            self.cache.insert((p, l), v.into());
        }
        self.flushes = r.get_u32()?;
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u64()?;
        self.changed(None);
        self.overlay.clear();
        // a snapshot without a cache part restores an empty cache (the power-on state)
        self.cache.clear();
        for _ in 0..n {
            let p = r.get_u8()?;
            let l = r.get_u64()?;
            let mut v = vec![0u8; SECTOR];
            r.read_exact(&mut v)?;
            self.overlay.insert((p, l), v.into());
        }
        Ok(())
    }
}

/// Construction parameters.
#[derive(Clone, Debug)]
pub struct RsiConfig {
    /// SCLK0 for the card clock.
    pub sclk_hz: u64,
    /// How many CMD1 polls answer "busy" before the OCR's ready bit is set.
    pub op_cond_polls: u32,
    /// How long the card stays busy (READY_FOR_DATA clear) after a write, and after an erase or
    /// a switch that has no time of its own (`[strict] emmc_busy_ns`).
    pub program_ns: u64,
    /// The busy time after a CMD6 switch other than a flush; `None` is `program_ns` (`[strict]
    /// emmc_switch_ns`; a card's EXT_CSD GENERIC_CMD6_TIME and PARTITION_SWITCH_TIME bound it).
    pub switch_ns: Option<u64>,
    /// The busy time after a CMD38 erase; `None` is `program_ns` (`[strict] emmc_erase_ns`; a
    /// card's ERASE_TIMEOUT_MULT bounds it).
    pub erase_ns: Option<u64>,
    /// The card's response latency, added to every command that expects a response before
    /// command done (`[strict] emmc_cmd_ns`; JEDEC's N_CR, up to 64 clocks, the default 0).
    pub cmd_ns: u64,
    /// The card's read access time, added before a read's data phase (`[strict] emmc_data_ns`;
    /// JEDEC's N_AC, the default 0).
    pub data_ns: u64,
    /// How long a FLUSH_CACHE switch (and CACHE_CTRL turned off with the cache on) keeps the
    /// card busy; `None` is `program_ns` (`[os] emmc_flush_ns`).
    pub flush_ns: Option<u64>,
    /// The FLUSH_CACHE switches that fail, by 1-based number over the run (`[os]
    /// emmc_flush_fail`).
    pub flush_fail: Vec<u32>,
    /// Advertise a volatile cache (CACHE_SIZE nonzero) and hold writes in it while CACHE_CTRL
    /// bit 0 is set (`[os] emmc_cache`); off, EXT_CSD and every answer are as before.
    pub cache: bool,
    /// The IDMAC sets `IDSTS.TI`/`RI` only when `IDINTEN` enables them (`[strict]
    /// emmc_ri_enabled`; HRM p. 33-13, step 10, "by setting the receive interrupt, when
    /// enabled"). Off: whatever `IDINTEN` holds (Table 33-36 states no condition).
    pub ri_enabled_only: bool,
    /// Log a done bit requested with its enable clear as `rsi flag idsts ...`, whichever way
    /// `ri_enabled_only` decides it (on with any of the `[strict]` eMMC keys here, or `[dcache]
    /// check`).
    pub flag_done: bool,
    /// The data phase moves each block through the IDMAC as the card's bus delivers it (HRM p.
    /// 33-13 steps 7 and 8: the IDMAC moves data at the FIFO's watermark), `DTO` with the last
    /// (`[strict] emmc_stream`). Off: every byte moves at once when the phase ends.
    pub stream: bool,
    /// With `stream`, a read's last block reaches memory, and its descriptor closes, this long
    /// after `DTO` (`[strict] emmc_idmac_lag_ns`): DTO says the card's bytes are in the FIFO,
    /// not that the IDMAC has written them (assumed bound, not measured). 0: with `DTO`.
    pub idmac_lag_ns: u64,
}

impl Default for RsiConfig {
    fn default() -> RsiConfig {
        RsiConfig {
            sclk_hz: DEFAULT_SCLK_HZ,
            op_cond_polls: 1,
            program_ns: 0,
            switch_ns: None,
            erase_ns: None,
            cmd_ns: 0,
            data_ns: 0,
            flush_ns: None,
            flush_fail: Vec::new(),
            cache: false,
            ri_enabled_only: false,
            flag_done: false,
            stream: false,
            idmac_lag_ns: 0,
        }
    }
}

impl RsiConfig {
    /// A FLUSH_CACHE switch's busy time.
    pub fn flush_busy_ns(&self) -> u64 {
        self.flush_ns.unwrap_or(self.program_ns)
    }

    /// Any other CMD6 switch's busy time.
    pub fn switch_busy_ns(&self) -> u64 {
        self.switch_ns.unwrap_or(self.program_ns)
    }

    /// A CMD38 erase's busy time.
    pub fn erase_busy_ns(&self) -> u64 {
        self.erase_ns.unwrap_or(self.program_ns)
    }

    /// The configuration has state the `RSI2` snapshot does not carry (the cache, the flush count a
    /// failure is chosen by): the snapshot is `RSI3`. Otherwise it is byte for byte the `RSI2`
    /// format.
    fn extended(&self) -> bool {
        self.cache || !self.flush_fail.is_empty()
    }
}

/// One command as issued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdRecord {
    /// When it was issued.
    pub time_ns: u64,
    /// The index.
    pub cmd: u8,
    /// The `CMD` word as written.
    pub word: u32,
    /// `CMDARG`.
    pub arg: u32,
    /// The response (`RESP3..RESP0` order for a long one, `RESP0` in `[0]` for a short one).
    pub resp: [u32; 4],
    /// Bytes moved by the data phase.
    pub data_bytes: u32,
    /// `ISTAT` bits the command raised besides command done.
    pub errors: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    CmdDone,
    DataDone,
    /// A block of a streamed data phase (`RsiConfig::stream`).
    DataBlock,
    /// A streamed read's last block landing after `DTO` (`RsiConfig::idmac_lag_ns`).
    DataTail,
}

/// A streamed data phase in flight (`RsiConfig::stream`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Stream {
    write: bool,
    lba: u64,
    /// A read's bytes from the card; a write's bytes as the IDMAC fetched them.
    payload: Vec<u8>,
    /// Bytes the IDMAC has moved, and blocks the card's bus has delivered or taken.
    moved: u32,
    blocks: u32,
    nblocks: u32,
    block: u32,
    /// The descriptor the IDMAC is on, and the bytes of its buffer used.
    desc: u32,
    used: u32,
    /// A descriptor without DIC was closed; the chain ran out of owned descriptors; the IDMAC
    /// has stopped (LD, OWN clear, or every byte moved).
    done_irq: bool,
    unavailable: bool,
    stopped: bool,
    /// When the phase began, the time before the first block's bits, and each block's time.
    t0: u64,
    head_ns: u64,
    block_ns: u64,
    total_ns: u64,
    /// The command's entry in the log, for its byte count.
    rec: u64,
}

/// The controller and its card.
pub struct Rsi {
    card: CardHandle,
    cfg: RsiConfig,
    sec: DeviceId,
    // controller
    ctl: u32,
    istat: u32,
    imsk: u32,
    cmd: u32,
    resp: [u32; 4],
    pending: Option<EventHandle>,
    istat_pending: u32,
    data: Option<(bool, u64, u32)>,
    // card
    state: CardState,
    rca: u16,
    op_cond_count: u32,
    ext_csd: Vec<u8>,
    partition: Partition,
    block_count: Option<u32>,
    reliable: bool,
    erase_start: Option<u64>,
    erase_end: Option<u64>,
    busy_until: u64,
    r1_errors: u32,
    /// Error bits a switch raised that appear once its busy time has passed (a failed flush's
    /// ERROR).
    deferred: u32,
    /// CMD23 bit 24, forced programming, for the next write.
    forced: bool,
    log: Vec<CmdRecord>,
    /// The streamed data phase in flight, or with `tail` (its event) the IDMAC's last block of
    /// one the card has finished (`RsiConfig::stream`).
    stream: Option<Stream>,
    tail: Option<EventHandle>,
}

impl Rsi {
    /// Over `card`, raising its source on `sec`.
    pub fn new(card: CardHandle, cfg: RsiConfig, sec: DeviceId) -> Rsi {
        let ext_csd = {
            let c = card.borrow();
            let mut e = Rsi::default_ext_csd(c.image());
            if cfg.cache {
                e[EXT_CACHE_SIZE..EXT_CACHE_SIZE + 4]
                    .copy_from_slice(&CACHE_SIZE_KBIT.to_le_bytes());
            }
            e
        };
        Rsi {
            card,
            cfg,
            sec,
            ctl: 0,
            istat: 0,
            imsk: 0,
            cmd: CMD_RESET,
            resp: [0; 4],
            pending: None,
            istat_pending: 0,
            data: None,
            state: CardState::Idle,
            rca: 0,
            op_cond_count: 0,
            ext_csd,
            partition: Partition::User,
            block_count: None,
            reliable: false,
            erase_start: None,
            erase_end: None,
            busy_until: 0,
            r1_errors: 0,
            deferred: 0,
            forced: false,
            log: Vec::new(),
            stream: None,
            tail: None,
        }
    }

    /// The volatile cache holds writes: advertised (`RsiConfig::cache`) and CACHE_CTRL bit 0
    /// set.
    pub fn cache_active(&self) -> bool {
        self.cfg.cache && self.ext_csd[EXT_CACHE_CTRL] & 1 != 0
    }

    fn record_switch(&mut self, rec: SwitchRecord) {
        self.card.borrow_mut().log.push(EmmcEvent::Switch(rec));
    }

    /// Every command issued so far.
    pub fn command_log(&self) -> &[CmdRecord] {
        &self.log
    }

    /// The card's EXT_CSD as it stands.
    pub fn ext_csd(&self) -> &[u8] {
        &self.ext_csd
    }

    /// The partition selected (EXT_CSD PARTITION_CONFIG bits 2:0).
    pub fn partition(&self) -> Partition {
        self.partition
    }

    /// The card state.
    pub fn state(&self) -> CardState {
        self.state
    }

    fn default_ext_csd(img: &EmmcImage) -> Vec<u8> {
        let mut e = vec![0u8; 512];
        e[EXT_CSD_REV] = 7;
        e[194] = 2; // CSD_STRUCTURE
        e[EXT_DEVICE_TYPE] = 0x03;
        e[EXT_DRIVER_STRENGTH] = 0;
        e[160] = 7; // PARTITIONING_SUPPORT
        e[181] = 0; // ERASED_MEM_CONT: erased reads 0
        let sectors = img.geometry.user_sectors as u32;
        e[EXT_SEC_COUNT..EXT_SEC_COUNT + 4].copy_from_slice(&sectors.to_le_bytes());
        e[221] = 1; // HC_WP_GRP_SIZE
        e[EXT_HC_ERASE_GRP_SIZE] = 1;
        e[225] = 6; // ACC_SIZE
        e[EXT_BOOT_SIZE_MULT] = img.geometry.boot_size_mult;
        e[228] = 1; // BOOT_INFO
        e[EXT_OPTIMAL_WRITE_SIZE] = 8;
        e[266] = 8; // OPTIMAL_READ_SIZE
        e[267] = 1; // PRE_EOL_INFO
        e[268] = 1;
        e[269] = 1;
        e
    }

    /// The CSD, bits 127:0, as described in the module doc.
    fn csd() -> [u32; 4] {
        let mut v: u128 = 0;
        let mut put = |hi: u32, lo: u32, val: u128| {
            v |= (val & ((1u128 << (hi - lo + 1)) - 1)) << lo;
        };
        put(127, 126, 3); // CSD_STRUCTURE
        put(125, 122, 4); // SPEC_VERS
        put(119, 112, 0x4f); // TAAC
        put(111, 104, 1); // NSAC
        put(103, 96, 0x32); // TRAN_SPEED 26 MHz
        put(95, 84, 0x8f5); // CCC
        put(83, 80, 9); // READ_BL_LEN
        put(73, 62, 0xfff); // C_SIZE (sector-mode card: capacity from EXT_CSD)
        put(61, 59, 7);
        put(58, 56, 7);
        put(55, 53, 7);
        put(52, 50, 7);
        put(49, 47, 7); // C_SIZE_MULT
        put(46, 42, 31); // ERASE_GRP_SIZE
        put(41, 37, 31); // ERASE_GRP_MULT
        put(28, 26, 2); // R2W_FACTOR
        put(25, 22, 9); // WRITE_BL_LEN
        put(0, 0, 1);
        [
            (v >> 96) as u32,
            (v >> 64) as u32,
            (v >> 32) as u32,
            v as u32,
        ]
    }

    /// The CID: manufacturer 0, BGA, product name `EMUXY `, revision 1.0, serial 1.
    fn cid() -> [u32; 4] {
        let mut v: u128 = 0;
        let mut put = |hi: u32, lo: u32, val: u128| {
            v |= (val & ((1u128 << (hi - lo + 1)) - 1)) << lo;
        };
        put(113, 112, 1); // CBX
        for (i, b) in b"EMUXY ".iter().enumerate() {
            let hi = 103 - 8 * i as u32;
            put(hi, hi - 7, u128::from(*b));
        }
        put(55, 48, 0x10); // PRV
        put(47, 16, 1); // PSN
        put(15, 8, 0xd3); // MDT
        put(0, 0, 1);
        [
            (v >> 96) as u32,
            (v >> 64) as u32,
            (v >> 32) as u32,
            v as u32,
        ]
    }

    fn card_hz(&self, ctx: &DeviceCtx<'_>) -> u64 {
        let div = ctx.backing_u32(MSI0_BASE + CLKDIV) & 0xff;
        let base = self.cfg.sclk_hz / 2;
        if div == 0 {
            base
        } else {
            base / (2 * u64::from(div))
        }
        .max(1)
    }

    fn clocks_ns(&self, ctx: &DeviceCtx<'_>, clocks: u64) -> u64 {
        (u128::from(clocks) * 1_000_000_000 / u128::from(self.card_hz(ctx))) as u64
    }

    fn bus_width(ctx: &DeviceCtx<'_>) -> u64 {
        let t = ctx.backing_u32(MSI0_BASE + CTYPE);
        if t & 0x10000 != 0 {
            8
        } else if t & 1 != 0 {
            4
        } else {
            1
        }
    }

    fn irq(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.ctl & CTL_INT_ENABLE != 0 && (self.istat & self.imsk != 0 || Rsi::idmac_irq(ctx)) {
            ctx.notify(self.sec, Request::RaiseIfNotPending(SID).encode());
        }
    }

    /// The IDMAC's interrupt term: NIS with NI, or AIS with AI (Tables 33-35, 33-36).
    fn idmac_irq(ctx: &DeviceCtx<'_>) -> bool {
        let ids = ctx.backing_u32(MSI0_BASE + IDSTS) & (IDSTS_NIS | IDSTS_AIS);
        ids != 0 && ids & ctx.backing_u32(MSI0_BASE + IDINTEN) != 0
    }

    /// Set `bits` in `IDSTS`, with NIS for an enabled TI/RI and AIS for an enabled DU/FBE.
    fn idsts_set(ctx: &mut DeviceCtx<'_>, bits: u32) {
        let a = MSI0_BASE + IDSTS;
        let en = ctx.backing_u32(MSI0_BASE + IDINTEN);
        let mut v = ctx.backing_u32(a) | bits;
        if bits & en & (IDSTS_TI | IDSTS_RI) != 0 {
            v |= IDSTS_NIS;
        }
        if bits & en & (IDSTS_FBE | IDSTS_DU) != 0 {
            v |= IDSTS_AIS;
        }
        ctx.set_backing_u32(a, v);
    }

    fn r1(&mut self, ctx: &DeviceCtx<'_>) -> u32 {
        let busy = ctx.now_ns() < self.busy_until;
        let state = if busy && self.state == CardState::Tran {
            CardState::Prg
        } else {
            self.state
        };
        let mut v = (state as u32) << 9;
        if !busy {
            v |= R1_READY_FOR_DATA;
            // an error found by the operation the card was busy with (type E X: reported in
            // the first response after it ended)
            v |= self.deferred;
            self.deferred = 0;
        }
        v |= self.r1_errors;
        self.r1_errors = 0;
        v
    }

    fn set_busy(&mut self, ctx: &DeviceCtx<'_>) {
        self.busy_until = ctx.now_ns().saturating_add(self.cfg.program_ns);
    }

    /// The card's answer: `Some(resp)` or `None` for no response. May queue a data phase.
    fn card_command(&mut self, ctx: &mut DeviceCtx<'_>, idx: u8, arg: u32) -> Option<[u32; 4]> {
        let mut resp = [0u32; 4];
        let rca_match = (arg >> 16) as u16 == self.rca;
        match idx {
            0 => {
                self.state = CardState::Idle;
                self.rca = 0;
                self.op_cond_count = 0;
                self.block_count = None;
                if self.cfg.cache {
                    // the cache is off after CMD0 (JESD84-B51 §6.6.x "Cache", as reproduced in
                    // vendor data sheets); what it held is lost (assumed, `docs/devices/rsi.md`)
                    self.ext_csd[EXT_CACHE_CTRL] = 0;
                    self.deferred = 0;
                    self.card.borrow_mut().drop_cache(ctx.now_ns(), "cmd0");
                }
                return None;
            }
            1 => {
                self.op_cond_count += 1;
                if self.op_cond_count >= self.cfg.op_cond_polls {
                    resp[0] = OCR_READY;
                    if matches!(self.state, CardState::Idle) {
                        self.state = CardState::Ready;
                    }
                } else {
                    resp[0] = OCR_READY & !(1 << 31);
                }
            }
            2 => {
                if !matches!(self.state, CardState::Ready | CardState::Idle) {
                    return None;
                }
                resp = Rsi::cid();
                self.state = CardState::Ident;
            }
            3 => {
                self.rca = (arg >> 16) as u16;
                resp[0] = self.r1(ctx);
                self.state = CardState::Stby;
            }
            9 => {
                if !rca_match || self.state != CardState::Stby {
                    return None;
                }
                resp = Rsi::csd();
            }
            7 => {
                if rca_match && self.rca != 0 {
                    resp[0] = self.r1(ctx);
                    if self.state == CardState::Stby {
                        self.state = CardState::Tran;
                    }
                } else {
                    if self.state == CardState::Tran {
                        self.state = CardState::Stby;
                    }
                    return None;
                }
            }
            6 => {
                let access = ((arg >> 24) & 3) as u8;
                let index = ((arg >> 16) & 0xff) as usize;
                let value = ((arg >> 8) & 0xff) as u8;
                let mut rec = SwitchRecord {
                    time_ns: ctx.now_ns(),
                    partition: self.partition,
                    access,
                    index: index as u8,
                    value,
                    r1: 0,
                    status: 0,
                    busy_ns: 0,
                    flush: None,
                    committed: 0,
                };
                if self.state != CardState::Tran {
                    self.r1_errors |= R1_ILLEGAL_COMMAND;
                    resp[0] = self.r1(ctx);
                    rec.r1 = resp[0];
                    rec.status = R1_ILLEGAL_COMMAND;
                    self.record_switch(rec);
                    return Some(resp);
                }
                resp[0] = self.r1(ctx);
                rec.r1 = resp[0];
                let was_cached = self.cache_active();
                match access {
                    1 => self.ext_csd[index] |= value,
                    2 => self.ext_csd[index] &= !value,
                    3 => self.ext_csd[index] = value,
                    _ => {}
                }
                let mut busy = self.cfg.switch_busy_ns();
                if index == EXT_PARTITION_CONFIG {
                    match Partition::from_index(u32::from(self.ext_csd[index] & 7)) {
                        Some(p) => self.partition = p,
                        None => {
                            self.r1_errors |= R1_SWITCH_ERROR;
                            rec.status |= R1_SWITCH_ERROR;
                        }
                    }
                }
                if index == EXT_FLUSH_CACHE {
                    if self.ext_csd[index] & 1 != 0 {
                        // FLUSH: busy for the flush time; the chosen ones fail (ERROR once
                        // the busy time is over, nothing committed); the others commit
                        let n = {
                            let mut c = self.card.borrow_mut();
                            c.flushes += 1;
                            c.flushes
                        };
                        rec.flush = Some(n);
                        busy = self.cfg.flush_busy_ns();
                        if self.cfg.flush_fail.contains(&n) {
                            self.deferred |= R1_ERROR;
                            rec.status |= R1_ERROR;
                        } else if was_cached {
                            rec.committed = self.card.borrow_mut().commit();
                        }
                    }
                    self.ext_csd[index] = 0;
                }
                if index == EXT_CACHE_CTRL && was_cached && !self.cache_active() {
                    // turning the cache off flushes it (JESD84-B51 "Cache", as reproduced in
                    // vendor data sheets)
                    busy = self.cfg.flush_busy_ns();
                    rec.committed = self.card.borrow_mut().commit();
                }
                self.busy_until = ctx.now_ns().saturating_add(busy);
                rec.busy_ns = busy;
                self.record_switch(rec);
            }
            8 => {
                if self.state != CardState::Tran {
                    return None;
                }
                resp[0] = self.r1(ctx);
                self.data = Some((false, u64::MAX, 512));
            }
            12 => {
                resp[0] = self.r1(ctx);
                if matches!(self.state, CardState::Data | CardState::Rcv) {
                    self.state = CardState::Tran;
                }
            }
            13 => {
                if !rca_match {
                    return None;
                }
                resp[0] = self.r1(ctx);
            }
            16 => resp[0] = self.r1(ctx),
            17 | 18 => {
                let lba = u64::from(arg);
                let bytes = ctx.backing_u32(MSI0_BASE + BYTCNT);
                let sectors = u64::from(bytes.div_ceil(SECTOR as u32));
                let limit = self.card.borrow().sectors(self.partition);
                if self.state != CardState::Tran {
                    return None;
                }
                if lba + sectors > limit {
                    self.r1_errors |= R1_ADDRESS_OUT_OF_RANGE;
                    resp[0] = self.r1(ctx);
                    return Some(resp);
                }
                resp[0] = self.r1(ctx);
                self.state = CardState::Data;
                self.data = Some((false, lba, bytes));
            }
            23 => {
                self.block_count = Some(arg & 0xffff);
                self.reliable = arg & (1 << 31) != 0;
                self.forced = arg & (1 << 24) != 0;
                resp[0] = self.r1(ctx);
            }
            24 | 25 => {
                let lba = u64::from(arg);
                let bytes = ctx.backing_u32(MSI0_BASE + BYTCNT);
                let sectors = u64::from(bytes.div_ceil(SECTOR as u32));
                let limit = self.card.borrow().sectors(self.partition);
                if self.state != CardState::Tran {
                    return None;
                }
                if lba + sectors > limit {
                    self.r1_errors |= R1_ADDRESS_OUT_OF_RANGE;
                    resp[0] = self.r1(ctx);
                    return Some(resp);
                }
                resp[0] = self.r1(ctx);
                self.state = CardState::Rcv;
                self.data = Some((true, lba, bytes));
            }
            35 => {
                self.erase_start = Some(u64::from(arg));
                resp[0] = self.r1(ctx);
            }
            36 => {
                self.erase_end = Some(u64::from(arg));
                resp[0] = self.r1(ctx);
            }
            38 => {
                resp[0] = self.r1(ctx);
                if let (Some(s), Some(e)) = (self.erase_start.take(), self.erase_end.take()) {
                    let group =
                        u64::from(self.card.borrow().image().geometry.erase_group_sectors).max(1);
                    let limit = self.card.borrow().sectors(self.partition);
                    let from = (s / group) * group;
                    let to = ((e / group) * group + group - 1).min(limit.saturating_sub(1));
                    if from < limit {
                        if self.cache_active() {
                            self.card.borrow_mut().cache_erase(self.partition, from, to);
                            ctx.log_fmt(format_args!(
                                "rsi erase {} {from:x}-{to:x} cached",
                                self.partition.name()
                            ));
                        } else {
                            self.card.borrow_mut().erase(self.partition, from, to);
                            ctx.log_fmt(format_args!(
                                "rsi erase {} {from:x}-{to:x}",
                                self.partition.name()
                            ));
                        }
                    } else {
                        self.r1_errors |= R1_ADDRESS_OUT_OF_RANGE;
                    }
                    self.busy_until = ctx.now_ns().saturating_add(self.cfg.erase_busy_ns());
                }
            }
            _ => return None,
        }
        Some(resp)
    }

    fn issue(&mut self, ctx: &mut DeviceCtx<'_>, word: u32) {
        self.cmd = word & !CMD_START;
        if word & CMD_UPDATE_CLK != 0 {
            return;
        }
        let idx = (word & 0x3f) as u8;
        let arg = ctx.backing_u32(MSI0_BASE + CMDARG);
        ctx.log_fmt(format_args!("rsi cmd {idx} {arg:08x}"));
        self.data = None;
        if self.stream.is_some() && self.tail.is_none() {
            // what is left of a streamed phase goes as `data` does, with its queued event
            self.stream = None;
            if let Some(h) = self.pending.take() {
                ctx.cancel(h);
            }
        }
        let answer = self.card_command(ctx, idx, arg);
        let mut errors = 0;
        let mut resp = [0u32; 4];
        match answer {
            Some(r) => {
                if word & CMD_LONG != 0 {
                    // RESP3 = bits 127:96 ... RESP0 = bits 31:0
                    self.resp = [r[3], r[2], r[1], r[0]];
                } else {
                    self.resp = [r[0], 0, 0, 0];
                }
                resp = r;
            }
            None => {
                if word & CMD_RESP != 0 {
                    errors |= ISTAT_RTO;
                }
                self.data = None;
            }
        }
        if self.data.is_some() && word & CMD_DATA == 0 {
            self.data = None;
        }
        self.log.push(CmdRecord {
            time_ns: ctx.now_ns(),
            cmd: idx,
            word,
            arg,
            resp,
            data_bytes: 0,
            errors,
        });
        let resp_bits = if word & CMD_LONG != 0 {
            136
        } else if word & CMD_RESP != 0 {
            48
        } else {
            0
        };
        let mut ns = self.clocks_ns(ctx, 48 + resp_bits + 8);
        if resp_bits != 0 {
            ns = ns.saturating_add(self.cfg.cmd_ns);
        }
        self.istat_pending = errors;
        self.pending = Some(ctx.schedule(ns, Token::CmdDone as u64));
    }

    fn cmd_done(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.pending = None;
        self.istat |= ISTAT_CD | self.istat_pending;
        self.istat_pending = 0;
        if let Some((write, lba, bytes)) = self.data {
            let width = Rsi::bus_width(ctx);
            let clocks = u64::from(bytes) * 8 / width + 64;
            let mut ns = self.clocks_ns(ctx, clocks);
            if !write {
                ns = ns.saturating_add(self.cfg.data_ns);
            }
            if self.cfg.stream {
                self.stream_start(ctx, write, lba, bytes, ns);
            } else {
                self.pending = Some(ctx.schedule(ns, Token::DataDone as u64));
            }
        }
        self.irq(ctx);
    }

    /// Begin a streamed data phase of `total_ns`: the blocks at the card's bus rate, the last
    /// at the end.
    fn stream_start(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        write: bool,
        lba: u64,
        bytes: u32,
        total_ns: u64,
    ) {
        self.data = None;
        // a read's tail still pending lands first: the IDMAC finishes one chain before the next
        if let Some(h) = self.tail.take() {
            ctx.cancel(h);
            self.data_tail(ctx);
        }
        let mut payload = vec![0u8; bytes as usize];
        if !write {
            self.card_read(ctx, lba, &mut payload);
        }
        let block = ctx.backing_u32(MSI0_BASE + BLKSIZ).clamp(1, 4096);
        let nblocks = bytes.div_ceil(block).max(1);
        let width = Rsi::bus_width(ctx);
        let block_ns = self.clocks_ns(ctx, u64::from(block) * 8 / width);
        let head_ns = total_ns.saturating_sub(block_ns * u64::from(nblocks));
        let use_idma =
            self.ctl & CTL_USE_IDMAC != 0 && ctx.backing_u32(MSI0_BASE + BUSMODE) & 0x80 != 0;
        if !use_idma {
            ctx.log("rsi data dropped (no idmac)");
        }
        self.stream = Some(Stream {
            write,
            lba,
            payload,
            nblocks,
            block,
            desc: ctx.backing_u32(MSI0_BASE + DBADDR),
            stopped: !use_idma,
            t0: ctx.now_ns(),
            head_ns,
            block_ns,
            total_ns,
            rec: self.log.len() as u64 - 1,
            ..Stream::default()
        });
        self.stream_schedule(ctx);
    }

    /// Schedule the next block of the stream.
    fn stream_schedule(&mut self, ctx: &mut DeviceCtx<'_>) {
        let Some(s) = self.stream.as_ref() else {
            return;
        };
        let k = u64::from(s.blocks) + 1;
        let due = if s.blocks + 1 >= s.nblocks {
            s.t0 + s.total_ns
        } else {
            s.t0 + s.head_ns + k * s.block_ns
        };
        self.pending = Some(ctx.schedule_at(due.max(ctx.now_ns()), Token::DataBlock as u64));
    }

    /// The IDMAC moves the stream's next `n` bytes through the descriptor chain, closing each
    /// descriptor whose buffer it fills (or the one it ends on).
    fn stream_move(ctx: &mut DeviceCtx<'_>, s: &mut Stream, n: u32) {
        let word = |ctx: &DeviceCtx<'_>, a: u32| {
            let mut b = [0u8; 4];
            let _ = ctx.ram_read(a, &mut b);
            u32::from_le_bytes(b)
        };
        let total = s.payload.len() as u32;
        let mut left = n.min(total - s.moved);
        for _ in 0..64 {
            if s.stopped || (left == 0 && s.moved < total) {
                break;
            }
            let ctrl = word(ctx, s.desc);
            if ctrl & DES0_OWN == 0 {
                s.unavailable = s.moved < total;
                s.stopped = true;
                Rsi::idsts_set(ctx, if s.unavailable { IDSTS_DU } else { 0 });
                break;
            }
            let size = word(ctx, s.desc + 4) & 0x1fff;
            let buffer = word(ctx, s.desc + 8);
            let take = (size - s.used.min(size)).min(left);
            if take > 0 {
                let (a, b) = (s.moved as usize, (s.moved + take) as usize);
                let at = buffer.wrapping_add(s.used);
                if s.write {
                    let _ = ctx.ram_read(at, &mut s.payload[a..b]);
                } else {
                    let _ = ctx.ram_write(at, &s.payload[a..b]);
                }
            }
            s.used += take;
            s.moved += take;
            left -= take;
            if s.used >= size || s.moved >= total {
                let _ = ctx.ram_write(s.desc, &(ctrl & !DES0_OWN).to_le_bytes());
                s.done_irq |= ctrl & DES0_DIC == 0;
                if ctrl & DES0_LD != 0 || s.moved >= total {
                    s.stopped = true;
                    break;
                }
                s.desc = word(ctx, s.desc + 12);
                s.used = 0;
            }
        }
    }

    /// A block of the stream: the card's bus delivered (or took) it.
    fn data_block(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.pending = None;
        let lag = self.cfg.idmac_lag_ns;
        let Some(s) = self.stream.as_mut() else {
            return;
        };
        s.blocks += 1;
        let last = s.blocks >= s.nblocks;
        if last && !s.write && lag > 0 {
            // every byte is in the FIFO: DTO now, the IDMAC's last writes later
            let n = s.block.saturating_mul(s.nblocks - 1);
            let n = n.saturating_sub(s.moved);
            Rsi::stream_move(ctx, s, n);
            let (lba, moved) = (s.lba, s.moved);
            // the card's part is over: it is ready for the next command
            self.data_end(ctx, false, lba, Vec::new(), moved);
            self.tail = Some(ctx.schedule(lag, Token::DataTail as u64));
            return;
        }
        let n = if last { u32::MAX } else { s.block };
        Rsi::stream_move(ctx, s, n);
        if last {
            self.stream_end(ctx);
        } else {
            self.stream_schedule(ctx);
        }
    }

    /// A streamed read's last block lands after its `DTO`. The IDMAC's part only: the card may
    /// be on another command by now.
    fn data_tail(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.tail = None;
        let Some(mut s) = self.stream.take() else {
            return;
        };
        Rsi::stream_move(ctx, &mut s, u32::MAX);
        let bits = self.done_bits(ctx, s.write, s.done_irq);
        if bits != 0 {
            Rsi::idsts_set(ctx, bits);
        }
        if let Some(c) = self.log.get_mut(s.rec as usize) {
            c.data_bytes = s.moved;
        }
        self.irq(ctx);
    }

    fn stream_end(&mut self, ctx: &mut DeviceCtx<'_>) {
        let Some(s) = self.stream.take() else {
            return;
        };
        let bits = self.done_bits(ctx, s.write, s.done_irq);
        if bits != 0 {
            Rsi::idsts_set(ctx, bits);
        }
        self.data_end(ctx, s.write, s.lba, s.payload, s.moved);
    }

    /// The IDMAC's done bit for a transfer that closed a descriptor without DIC (`done_irq`):
    /// TI for a write, RI for a read; with `RsiConfig::ri_enabled_only` only when `IDINTEN`
    /// enables it. With `RsiConfig::flag_done`, logs the case the manual leaves open, the bit
    /// requested with its enable clear.
    fn done_bits(&self, ctx: &mut DeviceCtx<'_>, write: bool, done_irq: bool) -> u32 {
        if !done_irq {
            return 0;
        }
        let bit = if write { IDSTS_TI } else { IDSTS_RI };
        if ctx.backing_u32(MSI0_BASE + IDINTEN) & bit != 0 {
            return bit;
        }
        let name = if write { "TI" } else { "RI" };
        let strict = self.cfg.ri_enabled_only;
        if self.cfg.flag_done && strict {
            ctx.log_fmt(format_args!(
                "rsi flag idsts {name} not set: IDINTEN.{name} clear (strict emmc_ri_enabled)"
            ));
        } else if self.cfg.flag_done {
            ctx.log_fmt(format_args!(
                "rsi flag idsts {name} set with IDINTEN.{name} clear: hardware may not (HRM p. 33-13)"
            ));
        }
        if strict {
            0
        } else {
            bit
        }
    }

    /// Walk the IDMAC chain moving `bytes` bytes; returns how many moved. Sets `IDSTS` TI or
    /// RI when a descriptor without DIC was closed, DU when the chain ran out of owned
    /// descriptors first.
    fn idma(&mut self, ctx: &mut DeviceCtx<'_>, write: bool, payload: &mut [u8]) -> u32 {
        let use_idma =
            self.ctl & CTL_USE_IDMAC != 0 && ctx.backing_u32(MSI0_BASE + BUSMODE) & 0x80 != 0;
        if !use_idma {
            ctx.log("rsi data dropped (no idmac)");
            return 0;
        }
        let mut desc = ctx.backing_u32(MSI0_BASE + DBADDR);
        let mut moved = 0usize;
        let total = payload.len();
        let word = |ctx: &DeviceCtx<'_>, a: u32| {
            let mut b = [0u8; 4];
            let _ = ctx.ram_read(a, &mut b);
            u32::from_le_bytes(b)
        };
        let mut done_irq = false;
        let mut unavailable = false;
        for _ in 0..64 {
            let ctrl = word(ctx, desc);
            if ctrl & DES0_OWN == 0 {
                unavailable = moved < total;
                break;
            }
            let size = (word(ctx, desc + 4) & 0x1fff) as usize;
            let buffer = word(ctx, desc + 8);
            let next = word(ctx, desc + 12);
            let n = size.min(total - moved);
            if write {
                let _ = ctx.ram_read(buffer, &mut payload[moved..moved + n]);
            } else {
                let _ = ctx.ram_write(buffer, &payload[moved..moved + n]);
            }
            moved += n;
            let _ = ctx.ram_write(desc, &(ctrl & !DES0_OWN).to_le_bytes());
            done_irq |= ctrl & DES0_DIC == 0;
            if ctrl & DES0_LD != 0 || moved >= total {
                break;
            }
            desc = next;
        }
        let mut bits = self.done_bits(ctx, write, done_irq);
        if unavailable {
            bits |= IDSTS_DU;
        }
        if bits != 0 {
            Rsi::idsts_set(ctx, bits);
        }
        moved as u32
    }

    fn data_done(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.pending = None;
        let Some((write, lba, bytes)) = self.data.take() else {
            return;
        };
        let mut payload = vec![0u8; bytes as usize];
        if !write {
            self.card_read(ctx, lba, &mut payload);
        }
        let moved = self.idma(ctx, write, &mut payload);
        self.data_end(ctx, write, lba, payload, moved);
    }

    /// A read's bytes from the card (or EXT_CSD), logged.
    fn card_read(&self, ctx: &mut DeviceCtx<'_>, lba: u64, payload: &mut [u8]) {
        if lba == u64::MAX {
            let n = payload.len().min(self.ext_csd.len());
            payload[..n].copy_from_slice(&self.ext_csd[..n]);
            ctx.log("rsi data r ext_csd");
        } else {
            self.card.borrow().read(self.partition, lba, payload);
            ctx.log_fmt(format_args!(
                "rsi data r {} {lba:x}+{:x}",
                self.partition.name(),
                payload.len() / SECTOR
            ));
        }
    }

    /// The end of a data phase whose IDMAC moved `moved` bytes: a write's sectors to the card,
    /// the card's state, and `DTO`.
    fn data_end(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        write: bool,
        lba: u64,
        mut payload: Vec<u8>,
        moved: u32,
    ) {
        if write {
            let mut sectors = (moved as usize).div_ceil(SECTOR);
            let counted = self.block_count.take();
            if let Some(n) = counted {
                sectors = sectors.min(n as usize);
            }
            payload.truncate(sectors * SECTOR);
            // a reliable or forced-programming write (CMD23 bits 31, 24) goes to the
            // non-volatile storage with the cache on (assumed, JEDEC unverified)
            let direct = counted.is_some() && (self.reliable || self.forced);
            if self.cache_active() && !direct {
                self.card
                    .borrow_mut()
                    .cache_write(self.partition, lba, &payload);
                ctx.log_fmt(format_args!(
                    "rsi data w {} {lba:x}+{sectors:x} cached",
                    self.partition.name()
                ));
            } else {
                self.card.borrow_mut().write(self.partition, lba, &payload);
                ctx.log_fmt(format_args!(
                    "rsi data w {} {lba:x}+{sectors:x}",
                    self.partition.name()
                ));
            }
            self.state = CardState::Tran;
            self.set_busy(ctx);
        } else if self.state == CardState::Data {
            self.state = CardState::Tran;
        }
        self.block_count = None;
        if let Some(last) = self.log.last_mut() {
            last.data_bytes = moved;
        }
        self.istat |= ISTAT_DTO;
        self.irq(ctx);
    }
}

impl Device for Rsi {
    fn name(&self) -> &str {
        "rsi"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(MSI0_BASE, 0x200)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        match addr - MSI0_BASE {
            CTL => MmrRead::Value(u64::from(self.ctl)),
            CMD => MmrRead::Value(u64::from(self.cmd)),
            ISTAT => MmrRead::Value(u64::from(self.istat)),
            IMSK => MmrRead::Value(u64::from(self.imsk)),
            MSKISTAT => MmrRead::Value(u64::from(self.istat & self.imsk)),
            CDETECT => MmrRead::Value(0),
            o if (RESP0..RESP0 + 16).contains(&o) => {
                MmrRead::Value(u64::from(self.resp[((o - RESP0) / 4) as usize]))
            }
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let v = value as u32;
        match addr - MSI0_BASE {
            CTL => {
                self.ctl = v & !7;
                self.irq(ctx);
                return MmrWrite::Handled;
            }
            ISTAT => {
                self.istat &= !v;
                self.irq(ctx);
                return MmrWrite::Handled;
            }
            IMSK => {
                self.imsk = v;
                self.irq(ctx);
                return MmrWrite::Handled;
            }
            IDSTS => {
                // HRM Table 33-36: the status bits are W1C, EB and FSM read-only.
                let left = ctx.backing_u32(addr) & !(v & IDSTS_W1C);
                ctx.set_backing_u32(addr, left);
                self.irq(ctx);
                return MmrWrite::Handled;
            }
            IDINTEN => {
                // HRM Table 33-35: bits 0, 1, 2, 4, 5, 8, 9.
                ctx.set_backing_u32(addr, v & IDSTS_W1C);
                self.irq(ctx);
                return MmrWrite::Handled;
            }
            BUSMODE => {
                // HRM Table 33-20: SWR (bit 0) clears itself after one clock; PBL (10:8) R/NW.
                let pbl = ctx.backing_u32(addr) & BUSMODE_PBL;
                ctx.set_backing_u32(addr, pbl | (v & !(BUSMODE_PBL | BUSMODE_SWR)));
                return MmrWrite::Handled;
            }
            CMD => {
                if v & CMD_START != 0 {
                    self.issue(ctx, v);
                } else {
                    self.cmd = v;
                }
                return MmrWrite::Handled;
            }
            _ => {}
        }
        MmrWrite::Backing
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token == Token::CmdDone as u64 {
            self.cmd_done(ctx);
        } else if token == Token::DataDone as u64 {
            self.data_done(ctx);
        } else if token == Token::DataBlock as u64 {
            self.data_block(ctx);
        } else if token == Token::DataTail as u64 {
            self.data_tail(ctx);
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if from == self.sec && token == u64::from(SID) {
            self.irq(ctx);
        }
    }

    /// A read of `ISTAT` is steady (W1, `docs/wait-loops.md`): HRM Table 33-38 (p. 1810, "Raw
    /// Interrupt Status Register") makes every field R/W1C, so a read clears nothing; the value
    /// changes only by a write of ones and by the controller's own completions, which this model
    /// raises from its events and writes. The read touches no other state. The same holds of
    /// `IDSTS` (Table 33-36: W1C bits and read-only ones) and of `TCBCNT` (a read-only count), which
    /// the backing store serves.
    fn steady_read(&self, addr: u32, _width: Width) -> bool {
        matches!(addr.wrapping_sub(MSI0_BASE), ISTAT | IDSTS | TCBCNT)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        // `RSI2` is the format without cache or flush state, kept byte for byte when the
        // configuration has no cache and no flush failures; `RSI3` adds the cache's state at the
        // end
        let ext = self.cfg.extended();
        w.write_all(if ext { b"RSI3" } else { b"RSI2" })?;
        for v in [
            self.ctl,
            self.istat,
            self.istat_pending,
            self.imsk,
            self.cmd,
        ] {
            w.put_u32(v)?;
        }
        for v in self.resp {
            w.put_u32(v)?;
        }
        w.put_u8(u8::from(self.pending.is_some()))?;
        if let Some(h) = &self.pending {
            h.write_to(w)?;
        }
        w.put_u8(u8::from(self.data.is_some()))?;
        if let Some((wr, lba, bytes)) = self.data {
            w.put_u8(u8::from(wr))?;
            w.put_u64(lba)?;
            w.put_u32(bytes)?;
        }
        w.put_u8(self.state as u8)?;
        w.put_u16(self.rca)?;
        w.put_u32(self.op_cond_count)?;
        w.write_all(&self.ext_csd)?;
        w.put_u8(self.partition as u8)?;
        w.put_u8(u8::from(self.block_count.is_some()))?;
        w.put_u32(self.block_count.unwrap_or(0))?;
        w.put_u8(u8::from(self.reliable))?;
        for e in [self.erase_start, self.erase_end] {
            w.put_u8(u8::from(e.is_some()))?;
            w.put_u64(e.unwrap_or(0))?;
        }
        w.put_u64(self.busy_until)?;
        w.put_u32(self.r1_errors)?;
        // the whole command log, so a restore into a fresh controller is exact
        w.put_u64(self.log.len() as u64)?;
        for c in &self.log {
            w.put_u64(c.time_ns)?;
            w.put_u8(c.cmd)?;
            w.put_u32(c.word)?;
            w.put_u32(c.arg)?;
            for v in c.resp {
                w.put_u32(v)?;
            }
            w.put_u32(c.data_bytes)?;
            w.put_u32(c.errors)?;
        }
        self.card.borrow().snapshot(w)?;
        if ext {
            w.put_u32(self.deferred)?;
            w.put_u8(u8::from(self.forced))?;
            self.card.borrow().snapshot_cache(w)?;
        }
        // only a controller configured to stream has the part, so other snapshots keep their
        // format
        if self.cfg.stream {
            w.write_all(b"RSIT")?;
            w.put_u8(u8::from(self.stream.is_some()))?;
            if let Some(st) = &self.stream {
                w.put_u8(u8::from(st.write))?;
                w.put_u64(st.lba)?;
                w.put_bytes(&st.payload)?;
                for v in [st.moved, st.blocks, st.nblocks, st.block, st.desc, st.used] {
                    w.put_u32(v)?;
                }
                w.put_u8(
                    u8::from(st.done_irq)
                        | u8::from(st.unavailable) << 1
                        | u8::from(st.stopped) << 2,
                )?;
                for v in [st.t0, st.head_ns, st.block_ns, st.total_ns, st.rec] {
                    w.put_u64(v)?;
                }
            }
            w.put_u8(u8::from(self.tail.is_some()))?;
            if let Some(h) = &self.tail {
                h.write_to(w)?;
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact(&mut tag)?;
        let ext = match &tag {
            b"RSI2" => false,
            b"RSI3" => true,
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "rsi: not an RSI2/RSI3 snapshot",
                ))
            }
        };
        self.ctl = r.get_u32()?;
        self.istat = r.get_u32()?;
        self.istat_pending = r.get_u32()?;
        self.imsk = r.get_u32()?;
        self.cmd = r.get_u32()?;
        for v in self.resp.iter_mut() {
            *v = r.get_u32()?;
        }
        self.pending = if r.get_u8()? != 0 {
            Some(EventHandle::read_from(r)?)
        } else {
            None
        };
        self.data = if r.get_u8()? != 0 {
            let wr = r.get_u8()? != 0;
            let lba = r.get_u64()?;
            let bytes = r.get_u32()?;
            Some((wr, lba, bytes))
        } else {
            None
        };
        self.state = CardState::from_u8(r.get_u8()?);
        self.rca = r.get_u16()?;
        self.op_cond_count = r.get_u32()?;
        r.read_exact(&mut self.ext_csd)?;
        self.partition = Partition::from_index(u32::from(r.get_u8()?)).unwrap_or(Partition::User);
        let has = r.get_u8()? != 0;
        let n = r.get_u32()?;
        self.block_count = has.then_some(n);
        self.reliable = r.get_u8()? != 0;
        let mut es = [None, None];
        for e in es.iter_mut() {
            let has = r.get_u8()? != 0;
            let v = r.get_u64()?;
            *e = has.then_some(v);
        }
        self.erase_start = es[0];
        self.erase_end = es[1];
        self.busy_until = r.get_u64()?;
        self.r1_errors = r.get_u32()?;
        let n = r.get_u64()?;
        self.log.clear();
        for _ in 0..n {
            let time_ns = r.get_u64()?;
            let cmd = r.get_u8()?;
            let word = r.get_u32()?;
            let arg = r.get_u32()?;
            let mut resp = [0; 4];
            for v in resp.iter_mut() {
                *v = r.get_u32()?;
            }
            self.log.push(CmdRecord {
                time_ns,
                cmd,
                word,
                arg,
                resp,
                data_bytes: r.get_u32()?,
                errors: r.get_u32()?,
            });
        }
        self.card.borrow_mut().restore(r)?;
        self.deferred = 0;
        self.forced = false;
        if ext {
            self.deferred = r.get_u32()?;
            self.forced = r.get_u8()? != 0;
            self.card.borrow_mut().restore_cache(r)?;
        }
        self.stream = None;
        self.tail = None;
        if self.cfg.stream {
            let mut tag = [0u8; 4];
            r.read_exact(&mut tag)?;
            if &tag != b"RSIT" {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "rsi: no stream part (configured with [strict] emmc_stream)",
                ));
            }
            if r.get_u8()? != 0 {
                let write = r.get_u8()? != 0;
                let lba = r.get_u64()?;
                let payload = r.get_bytes(1 << 24)?;
                let mut v = [0u32; 6];
                for x in v.iter_mut() {
                    *x = r.get_u32()?;
                }
                let f = r.get_u8()?;
                let mut t = [0u64; 5];
                for x in t.iter_mut() {
                    *x = r.get_u64()?;
                }
                self.stream = Some(Stream {
                    write,
                    lba,
                    payload,
                    moved: v[0],
                    blocks: v[1],
                    nblocks: v[2],
                    block: v[3],
                    desc: v[4],
                    used: v[5],
                    done_irq: f & 1 != 0,
                    unavailable: f & 2 != 0,
                    stopped: f & 4 != 0,
                    t0: t[0],
                    head_ns: t[1],
                    block_ns: t[2],
                    total_ns: t[3],
                    rec: t[4],
                });
            }
            if r.get_u8()? != 0 {
                self.tail = Some(EventHandle::read_from(r)?);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;
    use cpu_api::Bus;
    use images::emmc::Geometry;

    const RCA: u32 = 0x5a7e;

    fn setup(cfg: RsiConfig) -> (bus::SystemBus, Log, CardHandle) {
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(SID, DeviceId(1));
        let sec = add(&mut b, s);
        let card = CardStore::new(EmmcImage::new(Geometry::opxy(65)));
        add(&mut b, Rsi::new(card.clone(), cfg, sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * SID, SCTL_SEN_IEN);
        (b, log, card)
    }

    #[test]
    fn a_read_of_a_steady_register_changes_nothing() {
        let (mut b, _log, _card) = setup(RsiConfig::default());
        cmd(&mut b, 0, 0);
        w32(&mut b, MSI0_BASE + TCBCNT, 0x200);
        let regs = steady_regs(&mut b, DeviceId(1), MSI0_BASE, MSI0_BASE + 0x200);
        assert_eq!(regs, [ISTAT, TCBCNT, IDSTS].map(|o| MSI0_BASE + o));
    }

    /// `adi_rsi_send_command` + the command-done poll; returns `(ISTAT, RESP0)`.
    fn cmd(b: &mut bus::SystemBus, word: u32, arg: u32) -> (u32, u32) {
        w32(b, MSI0_BASE + ISTAT, 0xffff_fffe);
        w32(b, MSI0_BASE + CMDARG, arg);
        w32(b, MSI0_BASE + CMD, word | 0xa000_2000);
        assert_eq!(
            r32(b, MSI0_BASE + CMD) & CMD_START,
            0,
            "START clears at once"
        );
        let mut polls = 0;
        while r32(b, MSI0_BASE + ISTAT) & ISTAT_CD == 0 {
            polls += 1;
            let due = b.timeline().peek_due().expect("a completion event");
            run_events(b, due);
            assert!(polls < 100);
        }
        let st = r32(b, MSI0_BASE + ISTAT);
        w32(b, MSI0_BASE + ISTAT, st);
        (st, r32(b, MSI0_BASE + RESP0))
    }

    /// At rest `CMD` reads its reset value, `USEHOLDREG` set (HRM Table A-36, and the unit);
    /// a write without START replaces it, as before.
    #[test]
    fn cmd_reads_its_reset_value() {
        let (mut b, _log, _card) = setup(RsiConfig::default());
        assert_eq!(r32(&mut b, MSI0_BASE + CMD), 0x2000_0000);
        w32(&mut b, MSI0_BASE + CMD, 0x41);
        assert_eq!(r32(&mut b, MSI0_BASE + CMD), 0x41);
    }

    /// `cmd_ns` delays every command with a response and `data_ns` a read's data phase, not
    /// a write's (the card's busy after a write is `program_ns`).
    #[test]
    fn command_and_read_latency() {
        let delays = |cfg: RsiConfig| -> (u64, u64, u64) {
            let (mut b, _log, _card) = setup(cfg);
            w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE);
            cmd(&mut b, 0, 0);
            cmd(&mut b, 1 | CMD_RESP, 0x4000_0080);
            cmd(&mut b, 2 | CMD_RESP | CMD_LONG, 0);
            cmd(&mut b, 3 | CMD_RESP, RCA << 16);
            cmd(&mut b, 7 | CMD_RESP, RCA << 16);
            // a command with a response: the delay to command done
            w32(&mut b, MSI0_BASE + CMDARG, RCA << 16);
            let t0 = b.timeline().now();
            w32(&mut b, MSI0_BASE + CMD, 13 | CMD_RESP | 0xa000_2000);
            let cmd13 = b.timeline().peek_due().unwrap() - t0;
            let due = b.timeline().peek_due().unwrap();
            run_events(&mut b, due);
            w32(&mut b, MSI0_BASE + ISTAT, 0xffff_fffe);
            // a one-sector read without IDMA: the delay from command done to data over
            w32(&mut b, MSI0_BASE + BLKSIZ, 512);
            w32(&mut b, MSI0_BASE + BYTCNT, 512);
            let (st, _) = cmd(&mut b, 17 | CMD_RESP | CMD_DATA, 0);
            assert_eq!(st & 0xffc2, 0);
            let read = b.timeline().peek_due().unwrap() - b.timeline().now();
            let due = b.timeline().peek_due().unwrap();
            run_events(&mut b, due);
            w32(&mut b, MSI0_BASE + ISTAT, 0xffff_fffe);
            // a one-sector write: no data latency
            let (st, _) = cmd(&mut b, 24 | CMD_RESP | CMD_DATA | CMD_WRITE, 0);
            assert_eq!(st & 0xffc2, 0);
            let write = b.timeline().peek_due().unwrap() - b.timeline().now();
            (cmd13, read, write)
        };
        let base = delays(RsiConfig::default());
        let slow = delays(RsiConfig {
            cmd_ns: 50_000,
            data_ns: 200_000,
            ..RsiConfig::default()
        });
        assert_eq!(slow.0, base.0 + 50_000, "command latency");
        assert_eq!(slow.1, base.1 + 200_000, "read access time");
        assert_eq!(slow.2, base.2, "a write's data phase is not delayed");
    }

    /// Card identification, the firmware's poll loops, and the R2 responses' order.
    #[test]
    fn identification_and_poll_loops() {
        let (mut b, log, _card) = setup(RsiConfig {
            op_cond_polls: 2,
            ..RsiConfig::default()
        });
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        w32(&mut b, MSI0_BASE + IMSK, 0xffc2);
        assert_eq!(r32(&mut b, MSI0_BASE + CDETECT) & 1, 0, "card present");
        // the clock-update command: START clears, nothing else happens
        w32(&mut b, MSI0_BASE + CMD, 0x8020_0000);
        assert_eq!(r32(&mut b, MSI0_BASE + CMD), 0x0020_0000);
        assert!(b.timeline().is_empty());
        // CMD0: no response, command done
        let (st, _) = cmd(&mut b, 0, 0);
        assert_eq!(st & 0xffc2, 0);
        // CMD1 busy then ready
        let (_, ocr) = cmd(&mut b, 1 | CMD_RESP, 0x4000_0080);
        assert_eq!(ocr & (1 << 31), 0);
        let (_, ocr) = cmd(&mut b, 1 | CMD_RESP, 0x4000_0080);
        assert_eq!(ocr, OCR_READY);
        // CMD2: R2, RESP3 holds bits 127:96
        let (st, _) = cmd(&mut b, 2 | CMD_RESP | CMD_LONG | 0x100, 0);
        assert_eq!(st & 0xffc2, 0);
        let hi = r32(&mut b, MSI0_BASE + RESP0 + 12);
        assert_eq!(hi >> 24, 0, "MID");
        assert_eq!((hi >> 16) & 3, 1, "CBX");
        assert_eq!(hi & 0xff, u32::from(b'E'), "the first product name byte");
        let (_, r1) = cmd(&mut b, 3 | CMD_RESP | 0x100, RCA << 16);
        assert_eq!((r1 >> 9) & 0xf, 2, "was identifying");
        // CMD13 with the wrong RCA: no response
        let (st, _) = cmd(&mut b, 13 | CMD_RESP, 0x1234 << 16);
        assert_eq!(st & ISTAT_RTO, ISTAT_RTO);
        let (st, r1) = cmd(&mut b, 13 | CMD_RESP, RCA << 16);
        assert_eq!(st & 0xffc2, 0);
        assert_eq!((r1 >> 9) & 0xf, 3);
        // an SD-only command gets no response
        let (st, _) = cmd(&mut b, 55 | CMD_RESP, RCA << 16);
        assert_eq!(st & ISTAT_RTO, ISTAT_RTO);
        let lines = model_lines(&log);
        assert!(lines.iter().any(|l| l == "rsi cmd 1 40000080"));
        assert!(
            lines.iter().any(|l| l == "sec raise 48"),
            "errors are masked in"
        );
    }

    /// The store's contents: the loaded image with the writes and erases applied, in each
    /// partition, as a container that loads back to the same sectors.
    #[test]
    fn contents_apply_writes_and_erases() {
        let mut img = EmmcImage::new(Geometry::opxy(65));
        img.write(Partition::User, 0, &[0x11; 2 * SECTOR]);
        img.write(Partition::Boot1, 3, &[0x22; SECTOR]);
        let base = img.to_bytes();
        let card = CardStore::new(img);
        assert_eq!(
            card.borrow().contents().to_bytes(),
            base,
            "nothing written: the image"
        );
        card.borrow_mut()
            .write(Partition::Boot2, 7, &[0x33; SECTOR]);
        card.borrow_mut().write(Partition::User, 1, &[0x44; SECTOR]);
        card.borrow_mut().erase(Partition::Boot1, 3, 3);
        let out = EmmcImage::from_bytes(&card.borrow().contents().to_bytes()).unwrap();
        for (p, l) in [
            (Partition::User, 0),
            (Partition::User, 1),
            (Partition::User, 2),
            (Partition::Boot1, 3),
            (Partition::Boot2, 7),
        ] {
            let mut want = vec![0u8; SECTOR];
            card.borrow().read(p, l, &mut want);
            assert_eq!(out.read_sectors(p, l, 1), want, "{p:?} {l}");
        }
        assert_eq!(out.read_sectors(Partition::User, 0, 1), [0x11; SECTOR]);
        assert_eq!(out.read_sectors(Partition::User, 1, 1), [0x44; SECTOR]);
        assert_eq!(out.read_sectors(Partition::Boot1, 3, 1), [0; SECTOR]);
        assert_eq!(out.read_sectors(Partition::Boot2, 7, 1), [0x33; SECTOR]);
        assert_eq!(
            card.borrow().image().to_bytes(),
            base,
            "the loaded image is untouched"
        );
    }

    /// A write of two sectors through the IDMAC, the card busy afterwards (CMD13 polled
    /// until READY_FOR_DATA), an erase of the group, and the partition switch.
    /// A host that applies each hand-over to its own copy has the card, whatever happened to it.
    #[test]
    fn take_changed_hands_over_every_change_once() {
        let card = CardStore::new(EmmcImage::new(Geometry::opxy(1)));
        let sector = |b: u8| -> Arc<[u8]> { [b; SECTOR].into() };
        let user = |l: u64| (Partition::User as u8, l);
        assert_eq!(card.borrow_mut().take_changed(), CardDelta::default());
        card.borrow_mut().write(Partition::User, 5, &[1; SECTOR]);
        assert_eq!(
            card.borrow_mut().take_changed(),
            CardDelta::default(),
            "not asked to track"
        );
        card.borrow_mut().track_changes();
        let d = card.borrow_mut().take_changed();
        assert!(d.whole, "the first is everything so far");
        assert_eq!(d.sectors, Sectors::from([(user(5), sector(1))]));
        assert_eq!(card.borrow_mut().take_changed(), CardDelta::default());

        let r = card.borrow().revision();
        card.borrow_mut()
            .write(Partition::User, 6, &[2; 2 * SECTOR]);
        card.borrow_mut().write(Partition::User, 6, &[3; SECTOR]);
        card.borrow_mut().erase(Partition::User, 5, 5);
        card.borrow_mut()
            .cache_write(Partition::User, 9, &[4; SECTOR]);
        assert_ne!(card.borrow().revision(), r);
        let d = card.borrow_mut().take_changed();
        assert!(!d.whole);
        assert_eq!(
            d.sectors,
            Sectors::from([
                (user(5), sector(0)),
                (user(6), sector(3)),
                (user(7), sector(2))
            ]),
            "as they stand now, without the volatile cache"
        );
        card.borrow_mut().commit();
        let d = card.borrow_mut().take_changed();
        assert_eq!(d.sectors, Sectors::from([(user(9), sector(4))]));

        // the contents replaced: everything, not what was noted before it
        let before = BTreeMap::from([(user(1), sector(7))]);
        card.borrow_mut().erase(Partition::User, 2, 2);
        card.borrow_mut().set_changes(before);
        let d = card.borrow_mut().take_changed();
        assert!(d.whole);
        assert_eq!(d.sectors, Sectors::from([(user(1), sector(7))]));
    }

    #[test]
    fn write_busy_erase_and_partition_switch() {
        let (mut b, log, card) = setup(RsiConfig {
            program_ns: 1_000_000,
            ..RsiConfig::default()
        });
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE);
        cmd(&mut b, 0, 0);
        cmd(&mut b, 1 | CMD_RESP, 0x4000_0080);
        cmd(&mut b, 2 | CMD_RESP | CMD_LONG, 0);
        cmd(&mut b, 3 | CMD_RESP, RCA << 16);
        cmd(&mut b, 7 | CMD_RESP, RCA << 16);
        let _ = model_lines(&log);
        // two sectors at 0x88100000 described by one IDMA descriptor
        let buf = 0x8008_0000u32;
        for i in 0..256u32 {
            b.write(buf + 4 * i, Width::B4, u64::from(0x1000 + i))
                .unwrap();
        }
        let desc = 0x8000_0000u32;
        for (i, w) in [0x8000_001c, 1024, buf, desc].iter().enumerate() {
            b.write(desc + 4 * i as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, MSI0_BASE + BLKSIZ, 512);
        w32(&mut b, MSI0_BASE + BYTCNT, 1024);
        w32(&mut b, MSI0_BASE + BUSMODE, 0x80);
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        w32(&mut b, MSI0_BASE + DBADDR, desc);
        let (st, r1) = cmd(&mut b, 25 | CMD_RESP | CMD_DATA | CMD_WRITE, 5);
        assert_eq!(st & 0xffc2, 0);
        assert_eq!((r1 >> 9) & 0xf, 4, "was in transfer");
        assert_eq!(
            r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO,
            0,
            "data not yet moved"
        );
        let due = b.timeline().peek_due().unwrap();
        run_events(&mut b, due);
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
        w32(&mut b, MSI0_BASE + ISTAT, ISTAT_DTO);
        assert_eq!(b.read(desc, Width::B4).unwrap(), 0x1c, "OWN cleared");
        let mut got = vec![0u8; 1024];
        card.borrow().read(Partition::User, 5, &mut got);
        assert_eq!(&got[..8], &[0, 0x10, 0, 0, 1, 0x10, 0, 0]);
        cmd(&mut b, 12 | CMD_RESP, 0);
        // busy: CMD13 reads READY_FOR_DATA clear until program_ns passed
        let (_, r1) = cmd(&mut b, 13 | CMD_RESP, RCA << 16);
        assert_eq!(r1 & R1_READY_FOR_DATA, 0);
        assert_eq!((r1 >> 9) & 0xf, 7, "programming");
        let t = b.timeline().now() + 1_000_000;
        run_events(&mut b, t);
        let (_, r1) = cmd(&mut b, 13 | CMD_RESP, RCA << 16);
        assert_eq!(r1 & R1_READY_FOR_DATA, R1_READY_FOR_DATA);
        // erase the group holding sector 5
        cmd(&mut b, 35 | CMD_RESP, 5);
        cmd(&mut b, 36 | CMD_RESP, 5);
        let (st, _) = cmd(&mut b, 38 | CMD_RESP, 0);
        assert_eq!(st & 0xffc2, 0);
        card.borrow().read(Partition::User, 5, &mut got);
        assert!(got.iter().all(|&x| x == 0), "erased reads 0");
        assert!(model_lines(&log)
            .iter()
            .any(|l| l == "rsi erase user 0-3ff"));
        // a read past the partition's end: ADDRESS_OUT_OF_RANGE, no data
        w32(&mut b, MSI0_BASE + BYTCNT, 512);
        let (_, r1) = cmd(&mut b, 17 | CMD_RESP | CMD_DATA, 0x1cf_8000);
        assert_eq!(r1 & R1_ADDRESS_OUT_OF_RANGE, R1_ADDRESS_OUT_OF_RANGE);
        assert!(b.timeline().is_empty());
        // the boot partition: PARTITION_CONFIG, then a write that stays there
        let (_, _) = cmd(&mut b, 6 | CMD_RESP, 179 << 16 | 0x0300_0000 | 2 << 8);
        let t = b.timeline().now() + 1_000_000;
        run_events(&mut b, t);
        w32(&mut b, MSI0_BASE + BYTCNT, 1024);
        b.write(desc, Width::B4, 0x8000_001c).unwrap();
        cmd(&mut b, 25 | CMD_RESP | CMD_DATA | CMD_WRITE, 1);
        let due = b.timeline().peek_due().unwrap();
        run_events(&mut b, due);
        card.borrow().read(Partition::Boot2, 1, &mut got);
        assert_eq!(&got[..4], &[0, 0x10, 0, 0]);
        card.borrow().read(Partition::User, 1, &mut got);
        assert!(got.iter().all(|&x| x == 0));
        assert_eq!(card.borrow().changed_sectors(), 0x400 + 2);
        // a partition that does not exist: SWITCH_ERROR
        cmd(&mut b, 6 | CMD_RESP, 179 << 16 | 0x0300_0000 | 4 << 8);
        let (_, r1) = cmd(&mut b, 13 | CMD_RESP, RCA << 16);
        assert_eq!(r1 & R1_SWITCH_ERROR, R1_SWITCH_ERROR);
    }

    /// A switch and an erase keep the card busy for their own times when they are set, and a
    /// write for the program time.
    #[test]
    fn switch_and_erase_busy_have_their_own_times() {
        let (mut b, _log, _card) = setup(RsiConfig {
            program_ns: 300_000_000,
            switch_ns: Some(1_000_000),
            erase_ns: Some(50_000_000),
            ..RsiConfig::default()
        });
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE);
        select(&mut b);
        let ready_after = |b: &mut bus::SystemBus, ns: u64| {
            let (_, r1) = cmd(b, 13 | CMD_RESP, RCA << 16);
            assert_eq!(r1 & R1_READY_FOR_DATA, 0, "busy at first");
            // a command at the identification clock takes a few hundred microseconds
            let t = b.timeline().now() + ns / 2;
            run_events(b, t);
            let (_, r1) = cmd(b, 13 | CMD_RESP, RCA << 16);
            assert_eq!(
                r1 & R1_READY_FOR_DATA,
                0,
                "still busy half way through {ns} ns"
            );
            let t = b.timeline().now() + ns / 2;
            run_events(b, t);
            let (_, r1) = cmd(b, 13 | CMD_RESP, RCA << 16);
            assert_eq!(
                r1 & R1_READY_FOR_DATA,
                R1_READY_FOR_DATA,
                "ready after {ns} ns"
            );
        };
        cmd(&mut b, 6 | CMD_RESP, 179 << 16 | 0x0300_0000);
        ready_after(&mut b, 1_000_000);
        cmd(&mut b, 35 | CMD_RESP, 5);
        cmd(&mut b, 36 | CMD_RESP, 5);
        cmd(&mut b, 38 | CMD_RESP, 0);
        ready_after(&mut b, 50_000_000);
        let cfg = RsiConfig {
            program_ns: 7,
            ..RsiConfig::default()
        };
        assert_eq!(
            (cfg.switch_busy_ns(), cfg.erase_busy_ns()),
            (7, 7),
            "unset: program_ns"
        );
    }

    /// Card identification and select, so the card is in transfer state.
    fn select(b: &mut bus::SystemBus) {
        cmd(b, 0, 0);
        cmd(b, 1 | CMD_RESP, 0x4000_0080);
        cmd(b, 2 | CMD_RESP | CMD_LONG, 0);
        cmd(b, 3 | CMD_RESP, RCA << 16);
        cmd(b, 7 | CMD_RESP, RCA << 16);
    }

    /// A data command through a chain of descriptors (`DES0` flags besides CH, and the
    /// buffer size of each) at `0x80000000`, buffers from `0x80080000`; runs the data phase and
    /// returns `IDSTS`.
    fn data_cmd(
        b: &mut bus::SystemBus,
        word: u32,
        arg: u32,
        bytes: u32,
        descs: &[(u32, u32)],
    ) -> u32 {
        let desc = 0x8000_0000u32;
        let mut buf = 0x8008_0000u32;
        for (i, (flags, size)) in descs.iter().enumerate() {
            let d = desc + 16 * i as u32;
            for (j, w) in [*flags | (1 << 4), *size, buf, d + 16].iter().enumerate() {
                b.write(d + 4 * j as u32, Width::B4, u64::from(*w)).unwrap();
            }
            buf += size;
        }
        w32(b, MSI0_BASE + BYTCNT, bytes);
        w32(b, MSI0_BASE + BLKSIZ, 512);
        w32(b, MSI0_BASE + DBADDR, desc);
        let (st, _) = cmd(b, word | CMD_RESP | CMD_DATA, arg);
        assert_eq!(st & 0xffc2, 0);
        let due = b.timeline().peek_due().expect("the data phase");
        run_events(b, due);
        let st = r32(b, MSI0_BASE + ISTAT);
        assert_eq!(st & ISTAT_DTO, ISTAT_DTO, "data transfer over");
        w32(b, MSI0_BASE + ISTAT, ISTAT_DTO);
        r32(b, MSI0_BASE + IDSTS)
    }

    /// `IDSTS` is W1C and the IDMAC sets TI/RI and NIS as HRM Tables 33-5, 33-35 and 33-36 say,
    /// in the bootloader's sequence: `IDINTEN` 0 and `IDSTS` 0x337 written at init and before
    /// every data command, the chain's descriptors all with DIC, the data wait reading `IDSTS`
    /// for FBE, DU and CES. Then the same transfer without DIC and with RI and NI enabled, and
    /// a write with TI and NI enabled: the done bit and NIS, nothing else, cleared by writing
    /// back what was read.
    #[test]
    fn idsts_is_w1c_and_the_idmac_sets_ti_ri_and_nis() {
        let (mut b, log, _card) = setup(RsiConfig::default());
        w32(&mut b, MSI0_BASE + BUSMODE, 0x80);
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        w32(&mut b, MSI0_BASE + IDINTEN, 0);
        w32(&mut b, MSI0_BASE + IDSTS, IDSTS_W1C);
        assert_eq!(
            r32(&mut b, MSI0_BASE + IDSTS),
            0,
            "a clear does not read back"
        );
        select(&mut b);
        let _ = model_lines(&log);
        // the bootloader's EXT_CSD read: one descriptor, FS, LD and DIC
        w32(&mut b, MSI0_BASE + IDSTS, IDSTS_W1C);
        let ids = data_cmd(
            &mut b,
            8,
            0,
            512,
            &[(DES0_OWN | 0x8 | DES0_LD | DES0_DIC, 512)],
        );
        assert_eq!(ids, 0, "DIC: no TI/RI; no FBE, DU or CES");
        // its multi-block read: two descriptors of 4096 bytes, all DIC
        let ids = data_cmd(
            &mut b,
            18,
            0x400,
            8192,
            &[
                (DES0_OWN | 0x8 | DES0_DIC, 4096),
                (DES0_OWN | DES0_LD | DES0_DIC, 4096),
            ],
        );
        assert_eq!(ids, 0);
        cmd(&mut b, 12 | CMD_RESP, 0);
        assert!(!model_lines(&log).iter().any(|l| l == "sec raise 48"));
        // without DIC and IDINTEN 0: RI, but NIS only follows unmasked bits
        let ids = data_cmd(&mut b, 17, 7, 512, &[(DES0_OWN | 0x8 | DES0_LD, 512)]);
        assert_eq!(ids, IDSTS_RI);
        w32(&mut b, MSI0_BASE + IDSTS, ids);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), 0);
        let _ = model_lines(&log);
        // RI and NI enabled: RI and NIS, and the source raised with IMSK 0
        w32(&mut b, MSI0_BASE + IDINTEN, IDSTS_RI | IDSTS_NIS);
        assert_eq!(r32(&mut b, MSI0_BASE + IDINTEN), IDSTS_RI | IDSTS_NIS);
        let ids = data_cmd(&mut b, 8, 0, 512, &[(DES0_OWN | 0x8 | DES0_LD, 512)]);
        assert_eq!(ids, IDSTS_RI | IDSTS_NIS);
        assert!(model_lines(&log).iter().any(|l| l == "sec raise 48"));
        w32(&mut b, MSI0_BASE + IDSTS, ids);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), 0);
        // a write, TI and NI enabled: TI and NIS
        w32(&mut b, MSI0_BASE + IDINTEN, IDSTS_TI | IDSTS_NIS);
        let ids = data_cmd(
            &mut b,
            24 | CMD_WRITE,
            5,
            512,
            &[(DES0_OWN | 0x8 | DES0_LD, 512)],
        );
        assert_eq!(ids, IDSTS_TI | IDSTS_NIS);
        // only the W1C bits written as 1 clear
        w32(&mut b, MSI0_BASE + IDSTS, IDSTS_TI);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), IDSTS_NIS);
        w32(&mut b, MSI0_BASE + IDSTS, 0xffff_ffff);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), 0);
    }

    /// HRM p. 1734 step 5: a descriptor without OWN before the byte count is done sets
    /// `IDSTS.DU`, and AIS with `IDINTEN.DU`; the interrupt follows `IDINTEN.AI` under
    /// `CTL.INTEN`.
    #[test]
    fn idsts_du_when_the_chain_runs_out() {
        let (mut b, log, _card) = setup(RsiConfig::default());
        w32(&mut b, MSI0_BASE + BUSMODE, 0x80);
        w32(&mut b, MSI0_BASE + CTL, CTL_USE_IDMAC);
        select(&mut b);
        w32(&mut b, MSI0_BASE + IDINTEN, IDSTS_DU | IDSTS_AIS);
        let _ = model_lines(&log);
        // two sectors asked for: one owned descriptor of 512, then one the IDMAC does not own
        let ids = data_cmd(
            &mut b,
            18,
            0,
            1024,
            &[(DES0_OWN | 0x8 | DES0_DIC, 512), (DES0_LD, 512)],
        );
        assert_eq!(ids, IDSTS_DU | IDSTS_AIS);
        assert!(
            !model_lines(&log).iter().any(|l| l == "sec raise 48"),
            "CTL.INTEN clear"
        );
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        assert!(model_lines(&log).iter().any(|l| l == "sec raise 48"));
        w32(&mut b, MSI0_BASE + IDSTS, IDSTS_DU | IDSTS_AIS);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), 0);
    }

    /// HRM Table 33-20 (p. 1779): `BUSMODE.SWR` (bit 0) clears itself; `PBL` (bits 10:8) is
    /// read-only; `DE` (bit 7) is stored.
    #[test]
    fn busmode_swr_clears_itself_and_pbl_is_read_only() {
        let (mut b, _log, _card) = setup(RsiConfig::default());
        w32(&mut b, MSI0_BASE + BUSMODE, 0x781);
        assert_eq!(r32(&mut b, MSI0_BASE + BUSMODE), 0x80);
        w32(&mut b, MSI0_BASE + BUSMODE, 0);
        assert_eq!(r32(&mut b, MSI0_BASE + BUSMODE), 0);
    }

    /// A restore into a fresh controller (the board snapshot's case) reproduces the command log,
    /// so snapshot, restore, snapshot is the identity.
    #[test]
    fn restore_into_a_fresh_controller_keeps_the_command_log() {
        let (mut a, _log, _card) = setup(RsiConfig::default());
        cmd(&mut a, 0, 0);
        cmd(&mut a, CMD_RESP | 1, 0x40ff_8080);
        let mut snap = Vec::new();
        a.device(DeviceId(1)).snapshot(&mut snap).unwrap();
        let (mut b, _log, _card) = setup(RsiConfig::default());
        b.device_mut(DeviceId(1))
            .restore(&mut snap.as_slice())
            .unwrap();
        let mut again = Vec::new();
        b.device(DeviceId(1)).snapshot(&mut again).unwrap();
        assert!(again == snap, "snapshot after restore differs");
    }
    /// A card selected, with the IDMAC on, for the cache and flush tests.
    fn ready(cfg: RsiConfig) -> (bus::SystemBus, Log, CardHandle) {
        let (mut b, log, card) = setup(cfg);
        w32(&mut b, MSI0_BASE + BUSMODE, 0x80);
        w32(&mut b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        select(&mut b);
        (b, log, card)
    }

    /// CMD6 `access` of `value` to EXT_CSD `index`; returns the R1.
    fn switch(b: &mut bus::SystemBus, access: u32, index: u32, value: u32) -> u32 {
        cmd(b, 6 | CMD_RESP, access << 24 | index << 16 | value << 8).1
    }

    /// CMD13's R1.
    fn status(b: &mut bus::SystemBus) -> u32 {
        cmd(b, 13 | CMD_RESP, RCA << 16).1
    }

    /// Let `ns` of guest time pass.
    fn wait(b: &mut bus::SystemBus, ns: u64) {
        let t = b.timeline().now() + ns;
        run_events(b, t);
    }

    /// One sector of `fill` written at `lba` with CMD24 (or with CMD23 `cmd23` first).
    fn write_sector(b: &mut bus::SystemBus, lba: u32, fill: u8, cmd23: Option<u32>) {
        for i in 0..128u32 {
            b.write(
                0x8008_0000 + 4 * i,
                Width::B4,
                u64::from(u32::from_ne_bytes([fill; 4])),
            )
            .unwrap();
        }
        if let Some(a) = cmd23 {
            cmd(b, 23 | CMD_RESP, a);
        }
        data_cmd(
            b,
            24 | CMD_WRITE,
            lba,
            512,
            &[(DES0_OWN | 0x8 | DES0_LD, 512)],
        );
    }

    /// The first byte of sector `lba` of the user area as the card reads it, and in the
    /// non-volatile contents (what a power-off leaves).
    fn byte(card: &CardHandle, lba: u64) -> (u8, u8) {
        let mut v = vec![0u8; SECTOR];
        card.borrow().read(Partition::User, lba, &mut v);
        let c = card.borrow().contents();
        (v[0], c.read_sectors(Partition::User, lba, 1)[0])
    }

    fn switches(card: &CardHandle) -> Vec<SwitchRecord> {
        card.borrow()
            .emmc_events()
            .iter()
            .filter_map(|e| match e {
                EmmcEvent::Switch(s) => Some(s.clone()),
                EmmcEvent::Dropped { .. } => None,
            })
            .collect()
    }

    /// Every CMD6 is logged with its time, partition, access mode, index, value, R1, the status it
    /// raised and its busy time; the bring-up and shutdown sequences of the request (indices 34,
    /// 33, 163, 32) are all accepted, the flushes numbered.
    #[test]
    fn every_cmd6_is_logged_with_its_fields() {
        let (mut b, _log, card) = setup(RsiConfig {
            program_ns: 1_000,
            flush_ns: Some(7_000),
            ..RsiConfig::default()
        });
        // before select: ILLEGAL_COMMAND in the response itself
        let r1 = switch(&mut b, 3, 32, 1);
        assert_eq!(r1 & R1_ILLEGAL_COMMAND, R1_ILLEGAL_COMMAND);
        select(&mut b);
        // bring-up, a boot partition write's flushes, a bad partition, shutdown
        let seq: &[(u32, u32, u32)] = &[
            (3, 34, 1),
            (3, 33, 1),
            (3, 163, 2),
            (3, 179, 1),
            (3, 32, 1),
            (3, 32, 1),
            (3, 32, 1),
            (3, 179, 4),
            (3, 179, 0),
            (3, 32, 1),
            (3, 33, 0),
            (3, 163, 0),
            (3, 34, 3),
            (1, 185, 1),
            (2, 185, 1),
        ];
        let mut times = Vec::new();
        for &(a, i, v) in seq {
            wait(&mut b, 10_000);
            times.push(b.timeline().now());
            let r1 = switch(&mut b, a, i, v);
            assert_eq!(
                r1 & (R1_ILLEGAL_COMMAND | R1_ERROR),
                0,
                "index {i} accepted"
            );
        }
        let rec = switches(&card);
        assert_eq!(rec.len(), seq.len() + 1);
        let first = &rec[0];
        assert_eq!(first.status, R1_ILLEGAL_COMMAND);
        assert_eq!(first.busy_ns, 0);
        assert_eq!(first.flush, None, "a refused flush is not counted");
        for (k, (r, &(a, i, v))) in rec[1..].iter().zip(seq).enumerate() {
            assert_eq!(r.time_ns, times[k]);
            assert_eq!(
                (u32::from(r.access), u32::from(r.index), u32::from(r.value)),
                (a, i, v)
            );
            assert_eq!(r.r1 & R1_READY_FOR_DATA, R1_READY_FOR_DATA, "{k}");
            assert_eq!((r.r1 >> 9) & 0xf, 4, "in transfer");
        }
        // partition: the one selected when the switch was issued
        assert_eq!(rec[4].partition, Partition::User);
        assert_eq!(rec[5].partition, Partition::Boot1);
        assert_eq!(rec[10].partition, Partition::User);
        // busy: the flush time for a flush, the program time otherwise
        let flushes: Vec<_> = rec.iter().filter_map(|r| r.flush).collect();
        assert_eq!(flushes, [1, 2, 3, 4]);
        for r in &rec[1..] {
            let want = if r.flush.is_some() { 7_000 } else { 1_000 };
            assert_eq!(r.busy_ns, want, "{r:?}");
            assert_eq!(r.committed, 0, "no cache");
        }
        // a partition that does not exist: SWITCH_ERROR
        assert_eq!(rec[8].status, R1_SWITCH_ERROR);
        assert!(rec[1..]
            .iter()
            .enumerate()
            .all(|(k, r)| k == 7 || r.status == 0));
        assert_eq!(card.borrow().flushes(), 4);
        let text = card.borrow().emmc_log();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), seq.len() + 1);
        assert_eq!(
            lines[5],
            format!(
                "{} cmd6 boot1 write 32 0x01 r1 0x{:08x} ok busy 7000 flush 1",
                times[4], rec[5].r1
            )
        );
        assert_eq!(
            lines[8],
            format!(
                "{} cmd6 boot1 write 179 0x04 r1 0x{:08x} switch_error busy 1000",
                times[7], rec[8].r1
            )
        );
        assert!(
            lines[0].contains(" cmd6 user write 32 0x01 ")
                && lines[0].ends_with(" illegal_command busy 0")
        );
        assert!(lines[14].contains(" cmd6 user set 185 0x01 "));
        assert!(lines[15].contains(" cmd6 user clear 185 0x01 "));
    }

    /// The chosen FLUSH_CACHE fails. The card is busy for the flush time, then the first response
    /// after reports ERROR (bit 19) once; the other flushes pass. The default configuration (no
    /// cache) keeps EXT_CSD as before, and CACHE_CTRL holds nothing.
    #[test]
    fn the_chosen_flush_fails_with_error_after_its_busy_time() {
        let (mut b, _log, card) = ready(RsiConfig {
            flush_ns: Some(5_000_000),
            flush_fail: vec![2],
            ..RsiConfig::default()
        });
        for n in 1..=3u32 {
            let r1 = switch(&mut b, 3, 32, 1);
            assert_eq!(r1 & R1_ERROR, 0, "not in the CMD6 response");
            let r1 = status(&mut b);
            assert_eq!(r1 & R1_READY_FOR_DATA, 0, "busy");
            assert_eq!((r1 >> 9) & 0xf, 7, "programming");
            assert_eq!(r1 & R1_ERROR, 0, "not while busy");
            wait(&mut b, 5_000_000);
            let r1 = status(&mut b);
            assert_eq!(r1 & R1_READY_FOR_DATA, R1_READY_FOR_DATA);
            let want = if n == 2 { R1_ERROR } else { 0 };
            assert_eq!(r1 & R1_ERROR, want, "flush {n}");
            assert_eq!(status(&mut b) & R1_ERROR, 0, "cleared on read");
        }
        let rec = switches(&card);
        assert_eq!(rec[1].status, R1_ERROR);
        assert!(card
            .borrow()
            .emmc_log()
            .lines()
            .nth(1)
            .unwrap()
            .ends_with(" error busy 5000000 flush 2"));
        // no cache key: CACHE_SIZE 0, and CACHE_CTRL on holds nothing
        let (mut c, _log, card) = ready(RsiConfig::default());
        switch(&mut c, 3, 33, 1);
        write_sector(&mut c, 9, 0x5a, None);
        assert_eq!(byte(&card, 9), (0x5a, 0x5a), "written through");
        assert_eq!(card.borrow().cached_sectors(), 0);
    }

    /// The EXT_CSD a card shows: without the cache key, no cache; with it, CACHE_SIZE.
    #[test]
    fn cache_size_only_with_the_key() {
        let card = CardStore::new(EmmcImage::new(Geometry::opxy(65)));
        let plain = Rsi::new(card.clone(), RsiConfig::default(), DeviceId(0));
        assert_eq!(plain.ext_csd(), Rsi::default_ext_csd(card.borrow().image()));
        assert_eq!(&plain.ext_csd()[249..253], &[0; 4]);
        let cached = Rsi::new(
            card.clone(),
            RsiConfig {
                cache: true,
                ..RsiConfig::default()
            },
            DeviceId(0),
        );
        let mut want = Rsi::default_ext_csd(card.borrow().image());
        want[249..253].copy_from_slice(&1024u32.to_le_bytes());
        assert_eq!(cached.ext_csd(), want);
        assert_eq!(cached.ext_csd()[EXT_CACHE_CTRL], 0, "off at power-up");
    }

    /// With the cache key, writes and erases are held only while CACHE_CTRL bit 0 is set; reads see
    /// them; a flush commits them; a failed flush does not; CACHE_CTRL 1 to 0 commits (and keeps
    /// the card busy for the flush time); CMD0 loses them and turns the cache off; reliable and
    /// forced-programming writes go through.
    #[test]
    fn the_cache_holds_writes_while_cache_ctrl_is_on() {
        let (mut b, log, card) = ready(RsiConfig {
            cache: true,
            program_ns: 100,
            flush_ns: Some(2_000_000),
            flush_fail: vec![1],
            ..RsiConfig::default()
        });
        // off: straight through
        write_sector(&mut b, 1, 0x11, None);
        assert_eq!(byte(&card, 1), (0x11, 0x11));
        // on: held, read back, not in the contents
        switch(&mut b, 3, 33, 1);
        wait(&mut b, 100);
        let _ = model_lines(&log);
        write_sector(&mut b, 2, 0x22, None);
        assert!(model_lines(&log)
            .iter()
            .any(|l| l == "rsi data w user 2+1 cached"));
        assert_eq!(byte(&card, 2), (0x22, 0));
        // reliable (bit 31) and forced programming (bit 24): through (assumed)
        write_sector(&mut b, 3, 0x33, Some(1 << 31 | 1));
        write_sector(&mut b, 4, 0x44, Some(1 << 24 | 1));
        assert_eq!(byte(&card, 3), (0x33, 0x33));
        assert_eq!(byte(&card, 4), (0x44, 0x44));
        // an erase is held too
        cmd(&mut b, 35 | CMD_RESP, 1);
        cmd(&mut b, 36 | CMD_RESP, 1);
        cmd(&mut b, 38 | CMD_RESP, 0);
        assert_eq!(byte(&card, 1), (0, 0x11), "erased in the cache only");
        assert_eq!(byte(&card, 3), (0, 0x33));
        assert_eq!(card.borrow().cached_sectors(), 0x400);
        write_sector(&mut b, 2, 0x22, None);
        // flush 1 fails: nothing committed, ERROR after the busy time
        switch(&mut b, 3, 32, 1);
        wait(&mut b, 2_000_000);
        assert_eq!(status(&mut b) & R1_ERROR, R1_ERROR);
        assert_eq!(byte(&card, 2), (0x22, 0), "a failed flush commits nothing");
        // flush 2 commits everything
        switch(&mut b, 3, 32, 1);
        wait(&mut b, 2_000_000);
        assert_eq!(status(&mut b) & R1_ERROR, 0);
        assert_eq!(byte(&card, 2), (0x22, 0x22));
        assert_eq!(byte(&card, 1), (0, 0));
        assert_eq!(card.borrow().cached_sectors(), 0);
        let rec = switches(&card);
        let n = rec.len();
        assert_eq!((rec[n - 2].flush, rec[n - 2].committed), (Some(1), 0));
        assert_eq!((rec[n - 1].flush, rec[n - 1].committed), (Some(2), 0x400));
        // CACHE_CTRL 1 to 0 commits, busy for the flush time
        write_sector(&mut b, 5, 0x55, None);
        assert_eq!(byte(&card, 5), (0x55, 0));
        wait(&mut b, 100);
        switch(&mut b, 3, 33, 0);
        assert_eq!(status(&mut b) & R1_READY_FOR_DATA, 0);
        wait(&mut b, 2_000_000);
        assert_eq!(status(&mut b) & R1_READY_FOR_DATA, R1_READY_FOR_DATA);
        assert_eq!(byte(&card, 5), (0x55, 0x55));
        let last = switches(&card).pop().unwrap();
        assert_eq!(
            (last.busy_ns, last.committed, last.flush),
            (2_000_000, 1, None)
        );
        // off again: through
        write_sector(&mut b, 6, 0x66, None);
        assert_eq!(byte(&card, 6), (0x66, 0x66));
        // CMD0 loses what is held and turns the cache off
        switch(&mut b, 3, 33, 1);
        wait(&mut b, 100);
        write_sector(&mut b, 7, 0x77, None);
        assert_eq!(byte(&card, 7), (0x77, 0));
        select(&mut b);
        assert_eq!(byte(&card, 7), (0, 0));
        write_sector(&mut b, 8, 0x88, None);
        assert_eq!(byte(&card, 8), (0x88, 0x88), "cache off after CMD0");
        assert!(card
            .borrow()
            .emmc_log()
            .lines()
            .any(|l| l.ends_with(" cache dropped 1 (cmd0)")));
    }

    /// A FLUSH_CACHE with the cache off, or not advertised, is accepted: busy for the flush
    /// time, counted, nothing to commit.
    #[test]
    fn a_flush_with_the_cache_off_is_accepted() {
        for cache in [false, true] {
            let (mut b, _log, card) = ready(RsiConfig {
                cache,
                flush_ns: Some(3_000),
                ..RsiConfig::default()
            });
            let r1 = switch(&mut b, 3, 32, 1);
            assert_eq!(r1 & (R1_ERROR | R1_SWITCH_ERROR | R1_ILLEGAL_COMMAND), 0);
            assert_eq!(status(&mut b) & R1_READY_FOR_DATA, 0);
            wait(&mut b, 3_000);
            let r1 = status(&mut b);
            assert_eq!(r1 & (R1_ERROR | R1_SWITCH_ERROR), 0);
            assert_eq!(r1 & R1_READY_FOR_DATA, R1_READY_FOR_DATA);
            let rec = switches(&card);
            assert_eq!((rec[0].flush, rec[0].committed), (Some(1), 0));
        }
    }

    /// The cache, the flush count, a deferred ERROR and CACHE_CTRL are in the `RSI3` snapshot: a
    /// fresh controller restored from it reads the held sectors, reports the error, and snapshots
    /// to the same bytes. Without the cache and flush keys the tag is `RSI2`.
    #[test]
    fn the_rsi3_snapshot_carries_the_cache() {
        let cfg = RsiConfig {
            cache: true,
            flush_fail: vec![1],
            flush_ns: Some(1_000),
            ..RsiConfig::default()
        };
        let (mut a, _log, card_a) = ready(cfg.clone());
        switch(&mut a, 3, 33, 1);
        write_sector(&mut a, 2, 0x22, None);
        switch(&mut a, 3, 32, 1);
        wait(&mut a, 1_000);
        let mut snap = Vec::new();
        a.device(DeviceId(1)).snapshot(&mut snap).unwrap();
        assert_eq!(&snap[..4], b"RSI3");
        let (mut b, _log, card_b) = setup(cfg);
        b.device_mut(DeviceId(1))
            .restore(&mut snap.as_slice())
            .unwrap();
        let mut again = Vec::new();
        b.device(DeviceId(1)).snapshot(&mut again).unwrap();
        assert!(again == snap, "snapshot after restore differs");
        assert_eq!(byte(&card_b, 2), (0x22, 0));
        assert_eq!(card_b.borrow().flushes(), 1);
        assert_eq!(byte(&card_a, 2), byte(&card_b, 2));
        // the fresh bus's clock to the snapshot's time (the board restores its timeline)
        let t = a.timeline().now();
        run_events(&mut b, t);
        assert_eq!(status(&mut b) & R1_ERROR, R1_ERROR, "the deferred ERROR");
        // the flush count goes on from the snapshot: flush 2 passes and commits
        switch(&mut b, 3, 32, 1);
        wait(&mut b, 1_000);
        assert_eq!(status(&mut b) & R1_ERROR, 0);
        assert_eq!(byte(&card_b, 2), (0x22, 0x22));
        // an RSI2 snapshot restores into an empty cache
        let (c, _log, _card) = ready(RsiConfig::default());
        let mut plain = Vec::new();
        c.device(DeviceId(1)).snapshot(&mut plain).unwrap();
        assert_eq!(&plain[..4], b"RSI2");
    }

    /// A two-block read (CMD18 from sector 3) through one descriptor without DIC, `IDINTEN` 0:
    /// the controller ready, the card's sectors 3 and 4 filled with 0x33 and 0x44. Returns the
    /// buffer's address.
    fn two_block_read(b: &mut bus::SystemBus, card: &CardHandle) -> u32 {
        let mut data = vec![0x33u8; 512];
        data.extend_from_slice(&[0x44u8; 512]);
        card.borrow_mut().write(Partition::User, 3, &data);
        w32(b, MSI0_BASE + BUSMODE, 0x80);
        w32(b, MSI0_BASE + CTL, CTL_INT_ENABLE | CTL_USE_IDMAC);
        w32(b, MSI0_BASE + IDINTEN, 0);
        w32(b, MSI0_BASE + IDSTS, IDSTS_W1C);
        select(b);
        let (desc, buf) = (0x8000_0000u32, 0x8008_0000u32);
        for (j, w) in [DES0_OWN | 0x1c, 1024, buf, 0].iter().enumerate() {
            b.write(desc + 4 * j as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(b, MSI0_BASE + BYTCNT, 1024);
        w32(b, MSI0_BASE + BLKSIZ, 512);
        w32(b, MSI0_BASE + DBADDR, desc);
        let (st, _) = cmd(b, 18 | CMD_RESP | CMD_DATA, 3);
        assert_eq!(st & 0xffc2, 0);
        buf
    }

    fn ram_byte(b: &mut bus::SystemBus, a: u32) -> u8 {
        b.read(a, Width::B1).unwrap() as u8
    }

    fn next_event(b: &mut bus::SystemBus) {
        let due = b.timeline().peek_due().expect("an event");
        run_events(b, due);
    }

    /// `[strict] emmc_stream`: each block reaches memory as the card's bus delivers it, DTO with
    /// the last; the whole phase takes as long as the one-event phase.
    #[test]
    fn a_streamed_read_lands_block_by_block() {
        let whole = {
            let (mut b, _log, card) = setup(RsiConfig::default());
            two_block_read(&mut b, &card);
            let t0 = b.timeline().now();
            next_event(&mut b);
            assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
            b.timeline().now() - t0
        };
        let cfg = RsiConfig {
            stream: true,
            ..RsiConfig::default()
        };
        let (mut b, _log, card) = setup(cfg);
        let buf = two_block_read(&mut b, &card);
        let t0 = b.timeline().now();
        next_event(&mut b);
        assert_eq!(
            (
                ram_byte(&mut b, buf),
                ram_byte(&mut b, buf + 511),
                ram_byte(&mut b, buf + 512)
            ),
            (0x33, 0x33, 0),
            "the first block only"
        );
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, 0);
        assert_eq!(
            b.read(0x8000_0000, Width::B4).unwrap() as u32 & DES0_OWN,
            DES0_OWN
        );
        next_event(&mut b);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0x44);
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
        assert_eq!(b.read(0x8000_0000, Width::B4).unwrap() as u32 & DES0_OWN, 0);
        assert_eq!(b.timeline().now() - t0, whole);
    }

    /// `IDSTS.RI` with `IDINTEN.RI` clear: set by default; with `[strict] emmc_ri_enabled` not
    /// set. Flagged either way with `flag_done`, and not a line without it.
    #[test]
    fn ri_with_its_enable_clear_is_flagged_and_strict_leaves_it_clear() {
        for strict in [false, true] {
            let cfg = RsiConfig {
                ri_enabled_only: strict,
                flag_done: true,
                ..RsiConfig::default()
            };
            let (mut b, log, card) = setup(cfg);
            two_block_read(&mut b, &card);
            let _ = model_lines(&log);
            next_event(&mut b);
            let ids = r32(&mut b, MSI0_BASE + IDSTS);
            assert_eq!(ids, if strict { 0 } else { IDSTS_RI }, "strict {strict}");
            let flagged = model_lines(&log)
                .iter()
                .any(|l| l.starts_with("rsi flag idsts RI"));
            assert!(flagged, "strict {strict}");
        }
        // the default configuration logs nothing new
        let (mut b, log, card) = setup(RsiConfig::default());
        two_block_read(&mut b, &card);
        next_event(&mut b);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS), IDSTS_RI);
        assert!(!model_lines(&log).iter().any(|l| l.starts_with("rsi flag")));
        // enabled: RI either way, no flag
        let cfg = RsiConfig {
            ri_enabled_only: true,
            flag_done: true,
            ..RsiConfig::default()
        };
        let (mut b, log, card) = setup(cfg);
        two_block_read(&mut b, &card);
        w32(&mut b, MSI0_BASE + IDINTEN, IDSTS_RI);
        let _ = model_lines(&log);
        next_event(&mut b);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS) & IDSTS_RI, IDSTS_RI);
        assert!(!model_lines(&log).iter().any(|l| l.starts_with("rsi flag")));
    }

    /// `[strict] emmc_idmac_lag_ns`: DTO comes before the last block is in memory; the block, the
    /// descriptor's close and RI follow after the lag.
    #[test]
    fn with_a_lag_dto_comes_before_the_last_block() {
        let cfg = RsiConfig {
            stream: true,
            idmac_lag_ns: 1000,
            ..RsiConfig::default()
        };
        let (mut b, _log, card) = setup(cfg);
        let buf = two_block_read(&mut b, &card);
        w32(&mut b, MSI0_BASE + IDINTEN, IDSTS_RI);
        next_event(&mut b);
        next_event(&mut b);
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0, "the last block not yet");
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS) & IDSTS_RI, 0);
        let t = b.timeline().now();
        next_event(&mut b);
        assert_eq!(b.timeline().now() - t, 1000);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0x44);
        assert_eq!(r32(&mut b, MSI0_BASE + IDSTS) & IDSTS_RI, IDSTS_RI);
    }

    /// A streamed phase in flight survives a snapshot; a controller without streaming keeps
    /// its format.
    #[test]
    fn a_streamed_phase_survives_a_snapshot() {
        let cfg = RsiConfig {
            stream: true,
            ..RsiConfig::default()
        };
        let (mut b, _log, card) = setup(cfg.clone());
        let buf = two_block_read(&mut b, &card);
        next_event(&mut b);
        let mut snap = Vec::new();
        b.snapshot(&mut snap).unwrap();
        let (mut c, _log2, _card2) = setup(cfg);
        c.restore(&mut snap.as_slice()).unwrap();
        next_event(&mut c);
        assert_eq!(ram_byte(&mut c, buf + 1023), 0x44);
        assert_eq!(r32(&mut c, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
    }

    /// The card is done at `DTO`: within the IDMAC's lag CMD13 reports `tran` and the next read is
    /// taken; the late block still lands, and leaves the new command's state alone.
    #[test]
    fn within_the_lag_the_card_takes_the_next_command() {
        let cfg = RsiConfig {
            stream: true,
            // longer than a command and the phase's start
            idmac_lag_ns: 1_000_000,
            ..RsiConfig::default()
        };
        let (mut b, log, card) = setup(cfg);
        let buf = two_block_read(&mut b, &card);
        next_event(&mut b);
        next_event(&mut b);
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, ISTAT_DTO);
        w32(&mut b, MSI0_BASE + ISTAT, u32::MAX);
        let state = |b: &mut bus::SystemBus| {
            let (st, r) = cmd(b, 13 | CMD_RESP, RCA << 16);
            assert_eq!(st & ISTAT_RTO, 0);
            (r >> 9) & 0xf
        };
        assert_eq!(state(&mut b), CardState::Tran as u32);
        // CMD23, then a forced-size read of one block: its count and its state are its own
        let (st, _) = cmd(&mut b, 23 | CMD_RESP, 1);
        assert_eq!(st & ISTAT_RTO, 0);
        let buf2 = buf + 0x1000;
        for (j, w) in [DES0_OWN | 0x1c, 512, buf2, 0].iter().enumerate() {
            b.write(0x8000_0100 + 4 * j as u32, Width::B4, u64::from(*w))
                .unwrap();
        }
        w32(&mut b, MSI0_BASE + BYTCNT, 512);
        w32(&mut b, MSI0_BASE + DBADDR, 0x8000_0100);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0, "still in the FIFO");
        let _ = model_lines(&log);
        // the new phase's start lands the old tail first
        let (st, _) = cmd(&mut b, 18 | CMD_RESP | CMD_DATA, 4);
        assert_eq!(st & (ISTAT_RTO | ISTAT_DTO), 0);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0x44);
        assert_eq!(state_now(&mut b), (CardState::Data, Some(1)));
        next_event(&mut b);
        assert_eq!(state_now(&mut b), (CardState::Tran, None));
        next_event(&mut b);
        assert_eq!(ram_byte(&mut b, buf2 + 511), 0x44);
        // each command's byte count is its own
        assert_eq!(read_bytes_logged(&mut b), [1024, 512]);
    }

    /// The controller's card state and CMD23 count, from its snapshot's part.
    fn rsi_of(b: &mut bus::SystemBus) -> Rsi {
        let mut s = Vec::new();
        b.device(DeviceId(1)).snapshot(&mut s).unwrap();
        let cfg = RsiConfig {
            stream: true,
            ..RsiConfig::default()
        };
        let card = CardStore::new(EmmcImage::new(Geometry::opxy(1)));
        let mut r = Rsi::new(card, cfg, DeviceId(0));
        r.restore(&mut s.as_slice()).unwrap();
        r
    }

    fn state_now(b: &mut bus::SystemBus) -> (CardState, Option<u32>) {
        let r = rsi_of(b);
        (r.state, r.block_count)
    }

    /// The data bytes of the reads (CMD18) in the command log.
    fn read_bytes_logged(b: &mut bus::SystemBus) -> Vec<u32> {
        let r = rsi_of(b);
        let reads = r.command_log().iter().filter(|c| c.cmd == 18);
        reads.map(|c| c.data_bytes).collect()
    }

    /// A command before a streamed phase's end drops the rest of it, as it drops an unstreamed
    /// phase: nothing more moves, no `DTO`, and the next read keeps its own pace.
    #[test]
    fn a_command_aborts_a_streamed_phase() {
        let cfg = RsiConfig {
            stream: true,
            ..RsiConfig::default()
        };
        let (mut b, _log, card) = setup(cfg);
        let buf = two_block_read(&mut b, &card);
        next_event(&mut b);
        assert_eq!(ram_byte(&mut b, buf), 0x33);
        cmd(&mut b, 12 | CMD_RESP, 0);
        assert!(
            b.timeline().peek_due().is_none(),
            "no event of the old phase"
        );
        assert_eq!(r32(&mut b, MSI0_BASE + ISTAT) & ISTAT_DTO, 0);
        assert_eq!(
            ram_byte(&mut b, buf + 512),
            0,
            "the second block never came"
        );
        // the same read again: block by block, each at its time
        let whole = |b: &mut bus::SystemBus, card: &CardHandle| {
            w32(b, 0x8000_0000, DES0_OWN | 0x1c);
            let _ = card;
            cmd(b, 18 | CMD_RESP | CMD_DATA, 3);
            let t0 = b.timeline().now();
            next_event(b);
            let one = b.timeline().now() - t0;
            let dto = r32(b, MSI0_BASE + ISTAT) & ISTAT_DTO;
            next_event(b);
            (one, dto, b.timeline().now() - t0)
        };
        let aborted = whole(&mut b, &card);
        assert_eq!(aborted.1, 0);
        assert_eq!(ram_byte(&mut b, buf + 1023), 0x44);
        assert!(aborted.0 < aborted.2);
        w32(&mut b, MSI0_BASE + ISTAT, u32::MAX);
        assert_eq!(
            whole(&mut b, &card),
            aborted,
            "as a read with none before it"
        );
    }
}
