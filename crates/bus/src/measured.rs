//! What a unit's master core showed of its MMRs in the hardware sweep's passes, as data
//! (`docs/devices/measured.md`): the addresses whose reads fault, the read-only constants of
//! pages no HRM register is on, and the reset values of registers no device model gives a value.
//!
//! The tables are files under `measured/` beside this one, compiled in:
//!
//! - `read_faults.tsv` (`sweep.py read-faults`, from the read and dense pass fixtures in
//!   `crates/cli/tests/hw_sweep/`): byte ranges whose reads raised EXCAUSE 0x2E on the unit.
//! - `constants.tsv` (edited by hand, checked against the dense and read pass fixtures):
//!   registers that read a fixed value the unit showed and a public specification identifies
//!   (the CoreSight components' identification registers, the core's `DSPID` and
//!   `L1DM_SRAM_BASE_ADDR`), and identification words the HRM's register lists leave out
//!   (revision IDs), each row saying whether a public register description names it.
//!
//!   [`MeasuredReads`] parses both once per process into one page table: per 4 KiB page of
//!   `0x1FC00000..0x30000000` nothing, all faulting, or a map of its words (faulting, constant),
//!   so the question a read asks is two indexed loads. A bus with the table
//!   ([`crate::SystemBus::set_measured_reads`]) answers a faulting read with
//!   [`cpu_api::BusFault::ReadRefused`] and a constant's read with its value, before any device
//!   sees either. Writes are not in it: the passes have not measured them.
//! - `addr_errors.tsv` (edited by hand): the address error status bit each block sets when one
//!   of its addresses refuses a read ([`AddrErrors`]), measured for some blocks and taken from
//!   the HRM for others, each row saying which.
//! - `reset_values.tsv` and `reset_values_slave.tsv` (`sweep.py reset-values`, from the master's
//!   and the slave's read pass): registers whose unit value is the HRM's reset value where the
//!   emulator read 0 from plain storage ([`reset_values`], [`reset_values_slave`]); a board
//!   presets each core's backing store with its own ([`crate::SystemBus::mmr_init`]).
//! - `write_masks.tsv` (edited by hand): the bits of registers no device model serves that a
//!   write keeps, where a mask pass measured it and the HRM's field table gives the same R/W bits
//!   ([`WriteMasks`]); a bus with the table ([`crate::SystemBus::set_write_masks`]) stores only
//!   those bits of a write that falls to the backing store.

use std::sync::OnceLock;

/// The first address the table covers (the core MMRs).
const BASE: u32 = 0x1FC0_0000;
/// One past the last (the end of the system MMR space the pass probed).
const END: u32 = 0x3000_0000;
const PAGES: usize = ((END - BASE) >> 12) as usize;
/// A page entry: no fault in the page.
const NONE: u16 = 0;
/// A page entry: every word of the page faults.
const ALL: u16 = 1;
/// A page entry from here up: the page's map is `maps[entry - MAP0]`.
const MAP0: u16 = 2;

/// What a read of a measured address gets ([`MeasuredReads::check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasuredRead {
    /// Nothing measured: the device or the backing store answers, as before.
    Plain,
    /// The read faults (EXCAUSE 0x2E on the unit).
    Refused,
    /// The word reads this constant whatever was written.
    Constant(u32),
}

/// One page's map: a bit per word, word `i` at bit `i % 64` of `[i / 64]`.
#[derive(Clone, Debug, Default)]
struct PageMap {
    fault: [u64; 16],
    constant: [u64; 16],
}

/// The measured reads, by word: the ones that fault and the read-only constants.
pub struct MeasuredReads {
    pages: Box<[u16]>,
    maps: Vec<PageMap>,
    ranges: Vec<(u32, u32)>,
    /// `(address, value)`, sorted by address.
    constants: Vec<(u32, u32)>,
}

impl MeasuredReads {
    /// From the faults table's text alone (see [`MeasuredReads::with_constants`]).
    pub fn parse(text: &str) -> Result<MeasuredReads, String> {
        Self::with_constants(text, "")
    }

    /// From the tables' text. `faults`: `start<TAB>end` hex byte ranges, both ends included,
    /// after a `start end` header; ranges must be word-aligned, sorted, apart, and inside
    /// `0x1FC00000..0x30000000`. `constants`: `addr<TAB>value<TAB>name<TAB>source` rows after
    /// that header (or empty), word addresses inside the same span, sorted, none in a faulting
    /// word. `#` lines are comments in both.
    pub fn with_constants(faults: &str, constants: &str) -> Result<MeasuredReads, String> {
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut head = false;
        for (n, line) in faults.lines().enumerate() {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !head {
                if line.split('\t').collect::<Vec<_>>() != ["start", "end"] {
                    return Err(format!("line {}: the header is `start<TAB>end`", n + 1));
                }
                head = true;
                continue;
            }
            let bad = || format!("line {}: `{line}` is not two hex addresses", n + 1);
            let mut it = line.split('\t');
            let (Some(s), Some(e), None) = (it.next(), it.next(), it.next()) else {
                return Err(bad());
            };
            let s = u32::from_str_radix(s, 16).map_err(|_| bad())?;
            let e = u32::from_str_radix(e, 16).map_err(|_| bad())?;
            if s % 4 != 0 || e % 4 != 3 || e < s || s < BASE || e >= END {
                return Err(format!(
                    "line {}: {s:08x}-{e:08x} is not whole words inside {BASE:08x}..{END:08x}",
                    n + 1
                ));
            }
            if let Some(&(_, pe)) = ranges.last() {
                if s <= pe.saturating_add(1) {
                    return Err(format!(
                        "line {}: {s:08x} is not after the previous range",
                        n + 1
                    ));
                }
            }
            ranges.push((s, e));
        }
        let mut f = MeasuredReads {
            pages: vec![NONE; PAGES].into_boxed_slice(),
            maps: Vec::new(),
            ranges,
            constants: parse_constants(constants)?,
        };
        for i in 0..f.ranges.len() {
            let (s, e) = f.ranges[i];
            let mut w = s;
            while w <= e - 3 {
                let page = ((w - BASE) >> 12) as usize;
                // a page the range covers whole needs no map
                if w & 0xFFF == 0 && e - w >= 0xFFF && f.pages[page] == NONE {
                    f.pages[page] = ALL;
                    w += 0x1000;
                    continue;
                }
                f.map(w).fault[bit(w).0] |= bit(w).1;
                w += 4;
            }
        }
        for i in 0..f.constants.len() {
            let a = f.constants[i].0;
            if f.faults(a) {
                return Err(format!("constant {a:08x} is a faulting word"));
            }
            f.map(a).constant[bit(a).0] |= bit(a).1;
        }
        Ok(f)
    }

    /// The map of the page holding `word`, made on first use.
    fn map(&mut self, word: u32) -> &mut PageMap {
        let page = ((word - BASE) >> 12) as usize;
        if self.pages[page] == NONE {
            self.maps.push(PageMap::default());
            self.pages[page] = MAP0 + u16::try_from(self.maps.len() - 1).expect("page maps");
        }
        let m = usize::from(self.pages[page] - MAP0);
        &mut self.maps[m]
    }

    /// The BF703 master's tables, measured on a unit (`measured/read_faults.tsv` and
    /// `measured/constants.tsv`), parsed on first use: with the faults, the constants or both.
    pub fn bf703_master(faults: bool, constants: bool) -> &'static MeasuredReads {
        static T: [OnceLock<MeasuredReads>; 4] = [const { OnceLock::new() }; 4];
        let k = usize::from(faults) | usize::from(constants) << 1;
        T[k].get_or_init(|| {
            let f = if faults {
                include_str!("measured/read_faults.tsv")
            } else {
                "start\tend\n"
            };
            let c = if constants {
                include_str!("measured/constants.tsv")
            } else {
                ""
            };
            MeasuredReads::with_constants(f, c).expect("measured tables")
        })
    }

    /// What a read at `addr` gets (any width: the word that holds it decides).
    #[inline]
    pub fn check(&self, addr: u32) -> MeasuredRead {
        if !(BASE..END).contains(&addr) {
            return MeasuredRead::Plain;
        }
        match self.pages[((addr - BASE) >> 12) as usize] {
            NONE => MeasuredRead::Plain,
            ALL => MeasuredRead::Refused,
            m => {
                let map = &self.maps[usize::from(m - MAP0)];
                let (i, b) = bit(addr);
                if map.fault[i] & b != 0 {
                    MeasuredRead::Refused
                } else if map.constant[i] & b != 0 {
                    self.constant(addr)
                        .map_or(MeasuredRead::Plain, MeasuredRead::Constant)
                } else {
                    MeasuredRead::Plain
                }
            }
        }
    }

    /// Whether a read at `addr` faults (any width: the word that holds it decides).
    pub fn faults(&self, addr: u32) -> bool {
        self.check(addr) == MeasuredRead::Refused
    }

    /// The constant the word holding `addr` reads, if it is one.
    pub fn constant(&self, addr: u32) -> Option<u32> {
        let a = addr & !3;
        self.constants
            .binary_search_by_key(&a, |&(k, _)| k)
            .ok()
            .map(|i| self.constants[i].1)
    }

    /// The faults table's byte ranges, as parsed.
    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    /// The constants, `(address, value)` by address.
    pub fn constants(&self) -> &[(u32, u32)] {
        &self.constants
    }
}

/// A word's place in a page map: the `u64` and the bit.
fn bit(word: u32) -> (usize, u64) {
    let i = ((word >> 2) & 0x3FF) as usize;
    (i / 64, 1 << (i % 64))
}

/// `addr<TAB>value<TAB>name<TAB>source` rows after that header; `#` lines are comments; empty
/// text is no constants.
fn parse_constants(text: &str) -> Result<Vec<(u32, u32)>, String> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut head = false;
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if !head {
            if f != ["addr", "value", "name", "source"] {
                return Err(format!(
                    "constants line {}: the header is `addr value name source`",
                    n + 1
                ));
            }
            head = true;
            continue;
        }
        let bad = || {
            format!(
                "constants line {}: `{line}` is not `addr value name source`",
                n + 1
            )
        };
        let [a, v, _, _] = f[..] else {
            return Err(bad());
        };
        let a = u32::from_str_radix(a, 16).map_err(|_| bad())?;
        let v = u32::from_str_radix(v, 16).map_err(|_| bad())?;
        if a % 4 != 0 || !(BASE..END).contains(&a) || out.last().is_some_and(|&(p, _)| p >= a) {
            return Err(format!(
                "constants line {}: {a:08x} is not a word after the previous inside \
                 {BASE:08x}..{END:08x}",
                n + 1
            ));
        }
        out.push((a, v));
    }
    Ok(out)
}

/// One block's address error status (`addr_errors.tsv`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddrError {
    /// The block's first address.
    pub start: u32,
    /// The block's last address.
    pub end: u32,
    /// The status register (word-aligned, inside the block).
    pub status: u32,
    /// The bit a refused read sets.
    pub set: u32,
    /// The status register's write-one-to-clear bits that are kept here (`set` among them).
    pub w1c: u32,
    /// The register that takes the refused address's offset in the block, when none of `w1c`
    /// was set before (`TRU_ERRADDR`).
    pub erraddr: Option<u32>,
}

/// What a refused read leaves in the block it was refused in ([`AddrError`]): a bus with the
/// table ([`crate::SystemBus::set_addr_errors`]) sets the block's status bit, keeps the kept bits
/// write-one-to-clear and shows them in reads of the status register whoever serves the rest.
#[derive(Debug)]
pub struct AddrErrors {
    blocks: Vec<AddrError>,
}

impl AddrErrors {
    /// `block start end status set w1c erraddr from source` rows, hex, `-` for no `erraddr`;
    /// `#` comments and the header line skipped. Blocks must not overlap, the status register
    /// must be in its block and `set` among `w1c`.
    pub fn parse(text: &str) -> Result<AddrErrors, String> {
        let mut blocks: Vec<AddrError> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with('#') || line.starts_with("block\t") {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 9 {
                return Err(format!("line {}: 9 columns", n + 1));
            }
            let hex = |s: &str| {
                u32::from_str_radix(s, 16).map_err(|_| format!("line {}: bad hex {s:?}", n + 1))
            };
            let b = AddrError {
                start: hex(f[1])?,
                end: hex(f[2])?,
                status: hex(f[3])?,
                set: hex(f[4])?,
                w1c: hex(f[5])?,
                erraddr: if f[6] == "-" { None } else { Some(hex(f[6])?) },
            };
            if !matches!(f[7], "measured" | "manual") {
                return Err(format!("line {}: from is measured or manual", n + 1));
            }
            let inside = |a: u32| (b.start..=b.end).contains(&a) && a.is_multiple_of(4);
            if b.start > b.end
                || !inside(b.status)
                || b.set == 0
                || b.set & !b.w1c != 0
                || b.erraddr.is_some_and(|a| !inside(a) || a == b.status)
            {
                return Err(format!("line {}: bad block", n + 1));
            }
            if blocks.iter().any(|o| o.start <= b.end && b.start <= o.end) {
                return Err(format!("line {}: overlaps another block", n + 1));
            }
            blocks.push(b);
        }
        Ok(AddrErrors { blocks })
    }

    /// The table for the BF703's master (`measured/addr_errors.tsv`), parsed once.
    pub fn bf703_master() -> &'static AddrErrors {
        static T: OnceLock<AddrErrors> = OnceLock::new();
        T.get_or_init(|| {
            AddrErrors::parse(include_str!("measured/addr_errors.tsv")).expect("addr_errors.tsv")
        })
    }

    /// The block `addr` is in, if any.
    pub fn block(&self, addr: u32) -> Option<&AddrError> {
        self.blocks
            .iter()
            .find(|b| (b.start..=b.end).contains(&addr))
    }

    /// The block whose status register holds `addr` (any byte of the word), if any.
    #[inline]
    pub fn status(&self, addr: u32) -> Option<&AddrError> {
        let w = addr & !3;
        self.blocks.iter().find(|b| b.status == w)
    }

    /// The blocks, in the file's order.
    pub fn blocks(&self) -> &[AddrError] {
        &self.blocks
    }
}

/// The BF703 master's reset values (`measured/reset_values.tsv`): `(address, value)` of 32-bit
/// registers, parsed on first use.
pub fn reset_values() -> &'static [(u32, u32)] {
    static T: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    T.get_or_init(|| {
        parse_reset_values(include_str!("measured/reset_values.tsv")).expect("reset_values.tsv")
    })
}

/// The OS board's slave's reset values (`measured/reset_values_slave.tsv`, from the slave's read
/// pass): `(address, value)` of 32-bit registers, parsed on first use.
pub fn reset_values_slave() -> &'static [(u32, u32)] {
    static T: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    T.get_or_init(|| {
        parse_reset_values(include_str!("measured/reset_values_slave.tsv"))
            .expect("reset_values_slave.tsv")
    })
}

/// Which cores a row of `reset_values_hand.tsv` applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cores {
    /// Both chips.
    Both,
    /// The master only.
    Master,
    /// The slave only.
    Slave,
}

impl Cores {
    /// Whether the row applies to core `core` (0 the master, 1 the slave).
    pub fn has(self, core: usize) -> bool {
        match self {
            Cores::Both => true,
            Cores::Master => core == 0,
            Cores::Slave => core == 1,
        }
    }
}

/// The hand-edited reset values (`measured/reset_values_hand.tsv`): `(address, value, cores)`,
/// parsed on first use.
pub fn reset_values_hand() -> &'static [(u32, u32, Cores)] {
    static T: OnceLock<Vec<(u32, u32, Cores)>> = OnceLock::new();
    T.get_or_init(|| {
        parse_reset_values_hand(include_str!("measured/reset_values_hand.tsv"))
            .expect("reset_values_hand.tsv")
    })
}

/// `addr<TAB>value<TAB>name<TAB>cores<TAB>from<TAB>source` rows after that header, hex word
/// addresses, sorted; `cores` is `both`, `master` or `slave`; `from` is `measured` (only a
/// unit's read pass gives the value), `manual` (the HRM or PRM gives it too) or `public` (a
/// named public register description gives it too). `#` lines are comments.
pub fn parse_reset_values_hand(text: &str) -> Result<Vec<(u32, u32, Cores)>, String> {
    let mut out: Vec<(u32, u32, Cores)> = Vec::new();
    let mut head = false;
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if !head {
            if f != ["addr", "value", "name", "cores", "from", "source"] {
                return Err(format!(
                    "line {}: the header is `addr value name cores from source`",
                    n + 1
                ));
            }
            head = true;
            continue;
        }
        let bad = || {
            format!(
                "line {}: `{line}` is not `addr value name cores from source`",
                n + 1
            )
        };
        let [a, v, _, cores, from, _] = f[..] else {
            return Err(bad());
        };
        let a = u32::from_str_radix(a, 16).map_err(|_| bad())?;
        let v = u32::from_str_radix(v, 16).map_err(|_| bad())?;
        let cores = match cores {
            "both" => Cores::Both,
            "master" => Cores::Master,
            "slave" => Cores::Slave,
            _ => return Err(format!("line {}: cores is both, master or slave", n + 1)),
        };
        if !matches!(from, "measured" | "manual" | "public") {
            return Err(format!(
                "line {}: from is measured, manual or public",
                n + 1
            ));
        }
        if a % 4 != 0 || out.last().is_some_and(|&(p, _, _)| p >= a) {
            return Err(format!(
                "line {}: {a:08x} is not a word after the previous",
                n + 1
            ));
        }
        out.push((a, v, cores));
    }
    Ok(out)
}

/// The span [`WriteMasks`] covers: the system MMRs.
const WM_BASE: u32 = 0x2000_0000;
const WM_END: u32 = 0x2040_0000;
const WM_PAGES: usize = ((WM_END - WM_BASE) >> 12) as usize;

/// The bits a write keeps of the registers in `write_masks.tsv`: a bit per 4 KiB page of the
/// system MMRs (a page with none costs a write one indexed load), then the page's registers by
/// address.
#[derive(Debug)]
pub struct WriteMasks {
    pages: [u64; WM_PAGES / 64],
    /// `(address, kept bits)`, sorted by address.
    regs: Vec<(u32, u32)>,
}

impl WriteMasks {
    /// `addr<TAB>kept<TAB>name<TAB>from<TAB>source` rows after that header, hex, word addresses
    /// inside `0x20000000..0x20400000`, sorted; `from` is `measured` (a mask pass on a unit) or
    /// `manual` (the HRM gives the block as the same as a measured one). `#` lines are comments.
    pub fn parse(text: &str) -> Result<WriteMasks, String> {
        let mut t = WriteMasks {
            pages: [0; WM_PAGES / 64],
            regs: Vec::new(),
        };
        let mut head = false;
        for (n, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if !head {
                if f != ["addr", "kept", "name", "from", "source"] {
                    return Err(format!(
                        "line {}: the header is `addr kept name from source`",
                        n + 1
                    ));
                }
                head = true;
                continue;
            }
            let bad = || {
                format!(
                    "line {}: `{line}` is not `addr kept name from source`",
                    n + 1
                )
            };
            let [a, k, _, from, _] = f[..] else {
                return Err(bad());
            };
            let a = u32::from_str_radix(a, 16).map_err(|_| bad())?;
            let k = u32::from_str_radix(k, 16).map_err(|_| bad())?;
            if !matches!(from, "measured" | "manual") {
                return Err(format!("line {}: from is measured or manual", n + 1));
            }
            if a % 4 != 0
                || !(WM_BASE..WM_END).contains(&a)
                || t.regs.last().is_some_and(|&(p, _)| p >= a)
            {
                return Err(format!(
                    "line {}: {a:08x} is not a word after the previous inside \
                     {WM_BASE:08x}..{WM_END:08x}",
                    n + 1
                ));
            }
            let page = ((a - WM_BASE) >> 12) as usize;
            t.pages[page / 64] |= 1 << (page % 64);
            t.regs.push((a, k));
        }
        Ok(t)
    }

    /// The BF703's table (`measured/write_masks.tsv`), parsed once.
    pub fn bf703() -> &'static WriteMasks {
        static T: OnceLock<WriteMasks> = OnceLock::new();
        T.get_or_init(|| {
            WriteMasks::parse(include_str!("measured/write_masks.tsv")).expect("write_masks.tsv")
        })
    }

    /// The bits a write keeps of the word holding `addr`, if it is in the table.
    #[inline]
    pub fn kept(&self, addr: u32) -> Option<u32> {
        let off = addr.wrapping_sub(WM_BASE);
        if off >= WM_END - WM_BASE {
            return None;
        }
        let page = (off >> 12) as usize;
        if self.pages[page / 64] & (1 << (page % 64)) == 0 {
            return None;
        }
        let w = addr & !3;
        self.regs
            .binary_search_by_key(&w, |&(a, _)| a)
            .ok()
            .map(|i| self.regs[i].1)
    }

    /// The registers and their kept bits, by address.
    pub fn regs(&self) -> &[(u32, u32)] {
        &self.regs
    }
}

/// `addr<TAB>width<TAB>value<TAB>name` rows after that header; `#` lines are comments. Only
/// 32-bit registers at word addresses (the presets are whole words of the backing store).
pub fn parse_reset_values(text: &str) -> Result<Vec<(u32, u32)>, String> {
    let mut out = Vec::new();
    let mut head = false;
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if !head {
            if f != ["addr", "width", "value", "name"] {
                return Err(format!(
                    "line {}: the header is `addr width value name`",
                    n + 1
                ));
            }
            head = true;
            continue;
        }
        let bad = || format!("line {}: `{line}` is not `addr 32 value name`", n + 1);
        let [a, w, v, _] = f[..] else {
            return Err(bad());
        };
        let a = u32::from_str_radix(a, 16).map_err(|_| bad())?;
        let v = u32::from_str_radix(v, 16).map_err(|_| bad())?;
        if w != "32" || a % 4 != 0 {
            return Err(bad());
        }
        out.push((a, v));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_pages_and_edges() {
        let t = MeasuredReads::parse(
            "# c\nstart\tend\n1fc00018\t1fc000ff\n20009000\t20009fff\n2ff00000\t2ff00fff\n",
        )
        .unwrap();
        assert!(!t.faults(0x1FC0_0014));
        assert!(t.faults(0x1FC0_0018) && t.faults(0x1FC0_001B) && t.faults(0x1FC0_00FC));
        assert!(!t.faults(0x1FC0_0100));
        assert!(t.faults(0x2000_9000) && t.faults(0x2000_9FFE));
        assert!(!t.faults(0x2000_8FFC) && !t.faults(0x2000_A000));
        assert!(t.faults(0x2FF0_0FFC));
        assert!(!t.faults(0x1FBF_FFFC) && !t.faults(0x3000_0000) && !t.faults(0));
        assert_eq!(t.maps.len(), 1, "whole pages take no map");
        assert_eq!(t.ranges().len(), 3);
    }

    #[test]
    fn bad_tables_are_refused() {
        for (text, want) in [
            ("1fc00000\t1fc00003\n", "header"),
            ("start\tend\n1fc00001\t1fc00003\n", "whole words"),
            (
                "start\tend\n20000000\t20000003\n1fc00000\t1fc00003\n",
                "after",
            ),
            ("start\tend\n30000000\t30000003\n", "inside"),
            ("start\tend\nzz\t1\n", "two hex"),
        ] {
            let e = MeasuredReads::parse(text).err().unwrap_or_default();
            assert!(e.contains(want), "{text:?}: {e}");
        }
    }

    #[test]
    fn the_addr_error_table_parses() {
        let t = AddrErrors::bf703_master();
        let tru = t.block(0x2000_11a0).unwrap();
        assert_eq!(
            (tru.status, tru.set, tru.erraddr),
            (0x2000_17ec, 2, Some(0x2000_17e8))
        );
        assert_eq!(t.status(0x2000_200a).unwrap().set, 1 << 16);
        assert!(t.block(0x2004_3044).is_none() && t.status(0x2000_2000).is_none());
        // each status register is one the HRM lists
        assert!(t.blocks().len() >= 9);
        for bad in [
            "x	20000000	20000fff	20001004	1	1	-	manual	s", // status outside
            "x	20000000	20000fff	20000004	3	1	-	manual	s", // set not w1c
            "x	20000000	20000fff	20000004	1	1	-	guess	s",  // from
            "x	20000000	20000fff	20000004	1	1	-	manual",   // columns
        ] {
            assert!(AddrErrors::parse(bad).is_err(), "{bad}");
        }
        let two = "a	20000000	20000fff	20000004	1	1	-	manual	s
                   b	20000800	20001fff	20001004	1	1	-	manual	s
";
        assert!(AddrErrors::parse(two).is_err());
    }

    #[test]
    fn write_masks_parse_and_look_up() {
        let t = WriteMasks::parse(
            "# c\naddr\tkept\tname\tfrom\tsource\n\
             2004d000\t033fffff\tX_CTL\tmeasured\ts\n2004d024\t0\tX_MSTAT\tmanual\ts\n",
        )
        .unwrap();
        assert_eq!(t.kept(0x2004_d000), Some(0x033f_ffff));
        assert_eq!(
            t.kept(0x2004_d002),
            Some(0x033f_ffff),
            "any byte of the word"
        );
        assert_eq!(t.kept(0x2004_d024), Some(0));
        assert_eq!(t.kept(0x2004_d004), None, "same page, not listed");
        assert_eq!(t.kept(0x2004_e000), None);
        assert_eq!(t.kept(0x1fc0_0000), None);
        assert_eq!(t.kept(0x3000_0000), None);
        for bad in [
            "addr\tkept\tname\tfrom\tsource\n2004d002\t1\tX\tmanual\ts\n",
            "addr\tkept\tname\tfrom\tsource\n2004d000\t1\tX\tguess\ts\n",
            "addr\tkept\tname\tfrom\tsource\n2004d004\t1\tX\tmanual\ts\n2004d000\t1\tY\tmanual\ts\n",
            "addr\tkept\n",
            "addr\tkept\tname\tfrom\tsource\n1fc00000\t1\tX\tmanual\ts\n",
        ] {
            assert!(WriteMasks::parse(bad).is_err(), "{bad}");
        }
        let b = WriteMasks::bf703();
        assert!(!b.regs().is_empty());
        // none is a measured fault: a register a pass wrote cannot fault
        let f = MeasuredReads::bf703_master(true, false);
        assert!(b.regs().iter().all(|&(a, _)| !f.faults(a)));
    }

    #[test]
    fn reset_values_parse() {
        let v = parse_reset_values(
            "# c\naddr\twidth\tvalue\tname\n20000070\t32\t00000020\tRCU0_REVID\n",
        );
        assert_eq!(v.unwrap(), [(0x2000_0070, 0x20)]);
        let e = parse_reset_values("addr\twidth\tvalue\tname\n20000072\t16\t0020\tX\n");
        assert!(e.unwrap_err().contains("not `addr 32"));
        assert!(!reset_values().is_empty() && !reset_values_slave().is_empty());
        // none is a measured fault: a register that reads cannot fault
        let f = MeasuredReads::bf703_master(true, true);
        assert!(reset_values().iter().all(|&(a, _)| !f.faults(a)));
    }

    #[test]
    fn hand_reset_values_parse() {
        let h = "# c\naddr\tvalue\tname\tcores\tfrom\tsource\n\
                 2005d01c\t01000000\tX\tboth\tmeasured\ts\n2005d02c\t1\tY\tslave\tmanual\ts\n";
        let v = parse_reset_values_hand(h).unwrap();
        assert_eq!(
            v,
            [
                (0x2005_d01c, 0x0100_0000, Cores::Both),
                (0x2005_d02c, 1, Cores::Slave)
            ]
        );
        assert!(Cores::Slave.has(1) && !Cores::Slave.has(0) && Cores::Both.has(0));
        for bad in [
            "addr\tvalue\tname\tcores\tfrom\tsource\n2005d01e\t1\tX\tboth\tmanual\ts\n",
            "addr\tvalue\tname\tcores\tfrom\tsource\n2005d01c\t1\tX\tall\tmanual\ts\n",
            "addr\tvalue\tname\tcores\tfrom\tsource\n2005d01c\t1\tX\tboth\tguess\ts\n",
            "addr\tvalue\tname\tcores\tfrom\tsource\n2005d02c\t1\tX\tboth\tmanual\ts\n\
             2005d01c\t1\tX\tboth\tmanual\ts\n",
            "addr\tvalue\tname\n",
        ] {
            assert!(parse_reset_values_hand(bad).is_err(), "{bad}");
        }
        // SMC0's bank 1 to 3 control words (HRM Figure 10-13 for bank 0; the unit on both chips)
        let t = reset_values_hand();
        for a in [0x2005_d01c, 0x2005_d02c, 0x2005_d03c] {
            assert!(t.contains(&(a, 0x0100_0000, Cores::Both)), "{a:08x}");
        }
        // MSI0's at-rest words: the slave's, which its generated table leaves out, and the
        // two the HRM leaves out on both
        assert!(t.contains(&(0x2007_6048, 0x106, Cores::Slave)), "MSI0_STAT");
        assert!(
            t.contains(&(0x2007_6068, 0x0796_7797, Cores::Both)),
            "MSI0_USRID"
        );
        // none is a measured fault, and none is also in the generated table of a core it is for
        let f = MeasuredReads::bf703_master(true, true);
        for &(a, _, cores) in t {
            assert!(!f.faults(a), "{a:08x}");
            let gen = |table: &[(u32, u32)]| table.iter().any(|&(b, _)| b == a);
            assert!(!(cores.has(0) && gen(reset_values())), "{a:08x}");
            assert!(!(cores.has(1) && gen(reset_values_slave())), "{a:08x}");
        }
    }

    #[test]
    fn the_measured_table_parses() {
        let t = MeasuredReads::bf703_master(true, true);
        assert!(!t.ranges().is_empty());
        // SEC0_GCTL is a register; an unpopulated page faults whole
        assert!(!t.faults(0x2000_4000));
        assert!(t.faults(0x2000_9000) && t.faults(0x2000_9ffc));
        // the dense pass: the core debug page faults but at its readable words
        assert!(t.faults(0x2001_1010) && !t.faults(0x2001_1000));
        assert_eq!(
            t.check(0x1FC0_5000),
            MeasuredRead::Constant(0xE505_0000),
            "DSPID"
        );
        assert_eq!(
            t.check(0x1FC0_0000),
            MeasuredRead::Constant(0x1180_0000),
            "L1DM_SRAM_BASE_ADDR"
        );
        // the words beside it are the core's or storage
        assert_eq!(t.check(0x1FC0_0004), MeasuredRead::Plain);
        assert_eq!(t.check(0x2001_0FFC), MeasuredRead::Constant(0xB1), "CIDR3");
        assert_eq!(
            t.check(0x2001_0FFE),
            MeasuredRead::Constant(0xB1),
            "any width"
        );
        assert_eq!(
            t.check(0x2001_002C),
            MeasuredRead::Plain,
            "past the ROM table"
        );
        let f = MeasuredReads::bf703_master(true, false);
        assert!(f.constants().is_empty() && f.faults(0x2001_1010));
        let c = MeasuredReads::bf703_master(false, true);
        assert!(c.ranges().is_empty() && !c.faults(0x2001_1010));
        assert_eq!(c.check(0x1FC0_5000), MeasuredRead::Constant(0xE505_0000));
        // revision IDs at offsets the HRM's lists leave out: TIMER0, UART0, SPI2 at +000, CRC0
        // at +060, PORTB at +07c (named by public headers), SPORT0's +07c words (measured)
        for (a, v) in [
            (0x2004_3000, 0x40),
            (0x2005_f000, 0x40),
            (0x2005_7000, 0x41),
            (0x200b_0060, 0x11),
            (0x2004_00fc, 1),
            (0x2004_d07c, 0x40),
            (0x2004_dffc, 0x40),
        ] {
            assert_eq!(t.check(a), MeasuredRead::Constant(v), "{a:08x}");
        }
        // the STM's and the TPIU's read-only feature words; their control registers are storage
        assert_eq!(t.check(0x2001_4dfc), MeasuredRead::Constant(1), "STMHEIDR");
        assert_eq!(
            t.check(0x2001_8000),
            MeasuredRead::Constant(0xff),
            "TPIU sizes"
        );
        assert_eq!(t.check(0x2001_4e80), MeasuredRead::Plain, "STMTCSR");
        assert_eq!(
            t.check(0x2001_8004),
            MeasuredRead::Plain,
            "TPIU current size"
        );
        assert_eq!(t.check(0x202c_4040), MeasuredRead::Plain, "wr_tidemark");
        // MSI0's version and configuration words; its user ID and card reset are reset values
        assert_eq!(
            t.check(0x2007_606c),
            MeasuredRead::Constant(0x5342_270a),
            "VERID"
        );
        assert_eq!(
            t.check(0x2007_6070),
            MeasuredRead::Constant(0x00c4_2c81),
            "HCON"
        );
        assert_eq!(t.check(0x2007_6068), MeasuredRead::Plain, "USRID");
        // the registers beside them are the devices'
        assert_eq!(t.check(0x2004_3004), MeasuredRead::Plain, "TIMER0_RUN");
        assert_eq!(t.check(0x2005_7004), MeasuredRead::Plain, "SPI2_CTL");
    }

    #[test]
    fn constants_beside_faults() {
        let t = MeasuredReads::with_constants(
            "start\tend\n20011004\t20011007\n20012000\t20012fff\n",
            "addr\tvalue\tname\tsource\n20011000\t00000020\tX\ts\n20011ffc\tb1\tCIDR3\ts\n",
        )
        .unwrap();
        assert_eq!(t.check(0x2001_1000), MeasuredRead::Constant(0x20));
        assert_eq!(t.check(0x2001_1004), MeasuredRead::Refused);
        assert_eq!(t.check(0x2001_1008), MeasuredRead::Plain);
        assert_eq!(t.check(0x2001_1FFC), MeasuredRead::Constant(0xB1));
        assert_eq!(t.check(0x2001_2000), MeasuredRead::Refused);
        assert_eq!(t.maps.len(), 1);
        for (c, want) in [
            ("addr\tvalue\tname\tsource\n20011004\t1\tX\ts\n", "faulting"),
            (
                "addr\tvalue\tname\tsource\n20011002\t1\tX\ts\n",
                "not a word",
            ),
            (
                "addr\tvalue\tname\tsource\n20011008\t1\tX\ts\n20011000\t1\tY\ts\n",
                "after the previous",
            ),
            ("addr\tvalue\n", "header"),
        ] {
            let e = MeasuredReads::with_constants("start\tend\n20011004\t20011007\n", c)
                .err()
                .unwrap_or_default();
            assert!(e.contains(want), "{c:?}: {e}");
        }
    }
}
