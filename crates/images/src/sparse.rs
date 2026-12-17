//! A sparse byte store: 4 KiB pages kept only where something was written. Unwritten bytes read
//! as zero, which is the eMMC's erased state on the OP-XY (TE's yaffs2 treats a zero sequence
//! number as an empty chunk and checks erased blocks for zero words;
//! observed on the firmware: the eMMC erases to 0).

use std::collections::BTreeMap;

/// Page size of the store.
pub const PAGE: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sparse {
    pages: BTreeMap<u64, Box<[u8; PAGE]>>,
}

impl Sparse {
    pub fn new() -> Sparse {
        Sparse::default()
    }

    /// Writes `data` at byte offset `off`.
    pub fn write(&mut self, off: u64, data: &[u8]) {
        let mut done = 0;
        while done < data.len() {
            let pos = off + done as u64;
            let page = pos / PAGE as u64;
            let in_page = (pos % PAGE as u64) as usize;
            let n = (PAGE - in_page).min(data.len() - done);
            let chunk = &data[done..done + n];
            if let Some(p) = self.pages.get_mut(&page) {
                p[in_page..in_page + n].copy_from_slice(chunk);
            } else if chunk.iter().any(|&b| b != 0) {
                let mut p = Box::new([0u8; PAGE]);
                p[in_page..in_page + n].copy_from_slice(chunk);
                self.pages.insert(page, p);
            }
            done += n;
        }
    }

    /// Reads `buf.len()` bytes at `off`; holes read as zero.
    pub fn read(&self, off: u64, buf: &mut [u8]) {
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done as u64;
            let page = pos / PAGE as u64;
            let in_page = (pos % PAGE as u64) as usize;
            let n = (PAGE - in_page).min(buf.len() - done);
            match self.pages.get(&page) {
                Some(p) => buf[done..done + n].copy_from_slice(&p[in_page..in_page + n]),
                None => buf[done..done + n].fill(0),
            }
            done += n;
        }
    }

    pub fn read_vec(&self, off: u64, len: usize) -> Vec<u8> {
        let mut v = vec![0; len];
        self.read(off, &mut v);
        v
    }

    /// One past the highest byte any stored page covers (page granular).
    pub fn extent(&self) -> u64 {
        self.pages
            .keys()
            .next_back()
            .map_or(0, |&p| (p + 1) * PAGE as u64)
    }

    /// The pages holding non-zero bytes, in order: `(byte offset, page)`.
    pub fn nonzero_pages(&self) -> impl Iterator<Item = (u64, &[u8; PAGE])> {
        self.pages
            .iter()
            .filter(|(_, p)| p.iter().any(|&b| b != 0))
            .map(|(&k, p)| (k * PAGE as u64, &**p))
    }

    /// Runs of consecutive non-zero pages: `(byte offset, length)`.
    pub fn runs(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (off, _) in self.nonzero_pages() {
            match out.last_mut() {
                Some((s, l)) if *s + *l == off => *l += PAGE as u64,
                _ => out.push((off, PAGE as u64)),
            }
        }
        out
    }

    /// Bytes held in non-zero pages.
    pub fn stored_bytes(&self) -> u64 {
        self.nonzero_pages().count() as u64 * PAGE as u64
    }

    /// The first `len` bytes as a dense vector.
    pub fn to_dense(&self, len: usize) -> Vec<u8> {
        self.read_vec(0, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_read_holes() {
        let mut s = Sparse::new();
        s.write(PAGE as u64 - 2, &[1, 2, 3, 4]);
        s.write(10 * PAGE as u64, &[0; 100]); // zeros allocate nothing
        assert_eq!(s.read_vec(PAGE as u64 - 3, 6), vec![0, 1, 2, 3, 4, 0]);
        assert_eq!(s.runs(), vec![(0, 2 * PAGE as u64)]);
        s.write(PAGE as u64 - 2, &[0, 0]);
        s.write(PAGE as u64, &[0, 0]);
        assert_eq!(s.runs(), Vec::<(u64, u64)>::new());
        assert_eq!(s.read_vec(5 * PAGE as u64, 3), vec![0, 0, 0]);
    }
}
