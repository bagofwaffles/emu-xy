//! What a unit's master core showed of its MMRs in the hardware sweep's passes, as data
//! (`docs/devices/measured.md`): the addresses whose reads fault, the read-only constants of
//! pages no HRM register is on, and the reset values of registers no device model gives a value.
//!
//! The tables are files under `measured/` beside this one, compiled in:
//!
//! - `read_faults.tsv` (`sweep.py read-faults`, from the read and dense pass fixtures in
//!   `crates/cli/tests/hw_sweep/`): byte ranges whose reads raised EXCAUSE 0x2E on the unit.
//! - `constants.tsv` (edited by hand, checked against the dense pass fixture): registers that
//!   read a fixed value the unit showed and a public specification identifies (the CoreSight
//!   components' identification registers, the core's `DSPID`).
//!
//!   [`MeasuredReads`] parses both once per process into one page table: per 4 KiB page of
//!   `0x1FC00000..0x30000000` nothing, all faulting, or a map of its words (faulting, constant),
//!   so the question a read asks is two indexed loads. A bus with the table
//!   ([`crate::SystemBus::set_measured_reads`]) answers a faulting read with
//!   [`cpu_api::BusFault::ReadRefused`] and a constant's read with its value, before any device
//!   sees either. Writes are not in it: the passes have not measured them.
//! - `reset_values.tsv` (`sweep.py reset-values`): registers whose unit value is the HRM's reset
//!   value where the emulator read 0 from plain storage ([`reset_values`]); a board presets the
//!   backing store with them ([`crate::SystemBus::mmr_init`]).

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

/// The BF703 master's reset values (`measured/reset_values.tsv`): `(address, value)` of 32-bit
/// registers, parsed on first use.
pub fn reset_values() -> &'static [(u32, u32)] {
    static T: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    T.get_or_init(|| {
        parse_reset_values(include_str!("measured/reset_values.tsv")).expect("reset_values.tsv")
    })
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
    fn reset_values_parse() {
        let v = parse_reset_values(
            "# c\naddr\twidth\tvalue\tname\n20000070\t32\t00000020\tRCU0_REVID\n",
        );
        assert_eq!(v.unwrap(), [(0x2000_0070, 0x20)]);
        let e = parse_reset_values("addr\twidth\tvalue\tname\n20000072\t16\t0020\tX\n");
        assert!(e.unwrap_err().contains("not `addr 32"));
        assert!(!reset_values().is_empty());
        // none is a measured fault: a register that reads cannot fault
        let f = MeasuredReads::bf703_master(true, true);
        assert!(reset_values().iter().all(|&(a, _)| !f.faults(a)));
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
