//! Which 4 KiB pages of guest memory have been written since reset (or since a restore): a
//! statistic for the window's memory monitor (`docs/frontend.md`, "Memory"), opt-in, off unless
//! [`Interp::track_writes`] turns it on. Not state: it changes nothing the core does, is not in
//! a snapshot, and starts empty at every reset and restore.
//!
//! Where writes are seen, in both tiers: every RAM store the interpreter makes (`store_as`,
//! which the translator's store helper and its slow path use too), and every range written
//! behind the core's back that reaches `Cpu::invalidate` (DMA, the ROM model's loads, the
//! board). A translated block stores directly only to a 1 KiB page its page-flag map granted
//! `W`/`W_IN`, and a grant follows a store through the helper to that page (`translate/map.rs`),
//! which marked it; Blackfin data accesses are aligned (a misaligned one raises an exception),
//! so a direct store never reaches into the next page. So the set is every page stored to.

use super::Interp;

/// Pages of the 32-bit space.
const PAGES: usize = 1 << 20;

/// One bit per 4 KiB guest page.
pub(crate) struct Written {
    bits: Box<[u64]>,
}

impl Written {
    fn new() -> Written {
        Written {
            bits: vec![0u64; PAGES / 64].into_boxed_slice(),
        }
    }

    #[inline]
    fn mark_page(&mut self, page: u32) {
        // the mask keeps the index in range without a check (a page is below 2^20)
        self.bits[(page >> 6) as usize & (PAGES / 64 - 1)] |= 1u64 << (page & 63);
    }

    /// `[start, end)` written.
    #[inline]
    pub(crate) fn mark(&mut self, start: u32, end: u32) {
        if end <= start {
            return;
        }
        let (first, last) = (start >> 12, (end - 1) >> 12);
        if first == last {
            // a store: one page
            self.mark_page(first);
            return;
        }
        for p in first..=last {
            self.mark_page(p);
        }
    }

    fn clear(&mut self) {
        self.bits.fill(0);
    }

    /// Pages written in `[base, base + len)`, whole pages counted.
    fn count(&self, base: u32, len: u32) -> u64 {
        if len == 0 {
            return 0;
        }
        let (first, last) = (base >> 12, (u64::from(base) + u64::from(len) - 1) >> 12);
        let mut n = 0u64;
        let mut p = u64::from(first);
        while p <= last {
            let word = self.bits[(p >> 6) as usize];
            if p & 63 == 0 && p + 63 <= last {
                n += u64::from(word.count_ones());
                p += 64;
            } else {
                n += (word >> (p & 63)) & 1;
                p += 1;
            }
        }
        n
    }
}

impl Interp {
    /// Turn the written-page statistic on (empty) or off (`docs/frontend.md`, "Memory").
    pub fn track_writes(&mut self, on: bool) {
        self.written = on.then(|| Box::new(Written::new()));
    }

    /// Bytes in 4 KiB pages of `[base, base + len)` written since reset or restore, if
    /// tracking is on.
    pub fn written_bytes(&self, base: u32, len: u32) -> Option<u64> {
        self.written.as_ref().map(|w| w.count(base, len) * 4096)
    }

    /// Whether the statistic is on (the wait-loop skip reports skipped trips' stores then).
    #[inline]
    pub(crate) fn tracks_writes(&self) -> bool {
        self.written.is_some()
    }

    /// Note `[start, end)` written (a store, or a write behind the core's back).
    #[inline]
    pub(crate) fn note_written(&mut self, start: u32, end: u32) {
        if let Some(w) = self.written.as_deref_mut() {
            w.mark(start, end);
        }
    }

    /// Reset and restore start the statistic afresh.
    pub(crate) fn clear_written(&mut self) {
        if let Some(w) = self.written.as_deref_mut() {
            w.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_counted_once_and_by_range() {
        let mut w = Written::new();
        w.mark(0x1000, 0x1004);
        w.mark(0x1ffe, 0x2002);
        w.mark(0x0800_0000, 0x0804_0000);
        assert_eq!(w.count(0, 0x10_0000), 2);
        assert_eq!(w.count(0x1000, 1), 1);
        assert_eq!(w.count(0x3000, 0x1000), 0);
        assert_eq!(w.count(0x0800_0000, 0x4_0000), 64);
        assert_eq!(w.count(0x0800_1000, 0x2000), 2);
        assert_eq!(w.count(0xffff_f000, 0x1000), 0);
        w.mark(0xffff_fff0, 0xffff_ffff);
        assert_eq!(w.count(0xffff_f000, 0x1000), 1);
        w.clear();
        assert_eq!(w.count(0, u32::MAX), 0);
    }
}
