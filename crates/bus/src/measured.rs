//! The MMR addresses whose reads the BF703's master core answers with an error, as a unit
//! answered them in the hardware read pass (`docs/devices/measured.md`).
//!
//! The table is data: `measured/read_faults.tsv` beside this file, made by
//! `tools/hw-sweep/sweep.py read-faults` from the read pass's fixture
//! (`crates/cli/tests/hw_sweep/`): byte ranges whose reads raised EXCAUSE 0x2E on the unit.
//! [`ReadFaults`] parses it once per process into a page table: per 4 KiB page of
//! `0x1FC00000..0x30000000` none, all, or a bitmap of its words, so the question a read asks
//! is two indexed loads. A bus with the table ([`crate::SystemBus::set_read_faults`]) answers
//! such a read with [`cpu_api::BusFault::ReadRefused`] before any device sees it. Writes are
//! not in it: the pass has not measured them.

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
/// A page entry from here up: the page's bitmap is `maps[entry - MAP0]`.
const MAP0: u16 = 2;

/// Reads that fault, by word.
pub struct ReadFaults {
    pages: Box<[u16]>,
    /// One bit per word of a page, word `i` at bit `i % 64` of `[i / 64]`.
    maps: Vec<[u64; 16]>,
    ranges: Vec<(u32, u32)>,
}

impl ReadFaults {
    /// From the table's text: `start<TAB>end` hex byte ranges, both ends included, after a
    /// `start end` header; `#` lines are comments. Ranges must be word-aligned, sorted, apart,
    /// and inside `0x1FC00000..0x30000000`.
    pub fn parse(text: &str) -> Result<ReadFaults, String> {
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut head = false;
        for (n, line) in text.lines().enumerate() {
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
        let mut f = ReadFaults {
            pages: vec![NONE; PAGES].into_boxed_slice(),
            maps: Vec::new(),
            ranges,
        };
        for i in 0..f.ranges.len() {
            let (s, e) = f.ranges[i];
            let mut w = s;
            while w <= e - 3 {
                let page = ((w - BASE) >> 12) as usize;
                // a page the range covers whole needs no bitmap
                if w & 0xFFF == 0 && e - w >= 0xFFF && f.pages[page] == NONE {
                    f.pages[page] = ALL;
                    w += 0x1000;
                    continue;
                }
                f.mark(w);
                w += 4;
            }
        }
        Ok(f)
    }

    fn mark(&mut self, word: u32) {
        let page = ((word - BASE) >> 12) as usize;
        if self.pages[page] == NONE {
            self.maps.push([0; 16]);
            self.pages[page] = MAP0 + u16::try_from(self.maps.len() - 1).expect("bitmaps");
        }
        let i = ((word >> 2) & 0x3FF) as usize;
        let m = usize::from(self.pages[page] - MAP0);
        self.maps[m][i / 64] |= 1 << (i % 64);
    }

    /// The BF703 master's table, measured on a unit (`measured/read_faults.tsv`), parsed on
    /// first use.
    pub fn bf703_master() -> &'static ReadFaults {
        static T: OnceLock<ReadFaults> = OnceLock::new();
        T.get_or_init(|| {
            ReadFaults::parse(include_str!("measured/read_faults.tsv")).expect("read_faults.tsv")
        })
    }

    /// Whether a read at `addr` faults (any width: the word that holds it decides).
    #[inline]
    pub fn faults(&self, addr: u32) -> bool {
        if !(BASE..END).contains(&addr) {
            return false;
        }
        match self.pages[((addr - BASE) >> 12) as usize] {
            NONE => false,
            ALL => true,
            m => {
                let i = ((addr >> 2) & 0x3FF) as usize;
                self.maps[usize::from(m - MAP0)][i / 64] >> (i % 64) & 1 != 0
            }
        }
    }

    /// The table's byte ranges, as parsed.
    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_pages_and_edges() {
        let t = ReadFaults::parse(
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
        assert_eq!(t.maps.len(), 1, "whole pages take no bitmap");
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
            let e = ReadFaults::parse(text).err().unwrap_or_default();
            assert!(e.contains(want), "{text:?}: {e}");
        }
    }

    #[test]
    fn the_measured_table_parses() {
        let t = ReadFaults::bf703_master();
        assert!(!t.ranges().is_empty());
        // SEC0_GCTL is a register; an unpopulated page faults whole
        assert!(!t.faults(0x2000_4000));
        assert!(t.faults(0x2000_9000) && t.faults(0x2000_9ffc));
    }
}
