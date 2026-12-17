//! Cheap containers for the OS board's per-call hooks (`os::Marks`), which run on every
//! function entry and every MMR access of both cores: a bitmap set of addresses and a
//! `u32`-keyed hash map without SipHash.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Address bits per page of an [`AddrSet`]: 1 MiB of address space, one bit per byte address.
const PAGE_BITS: u32 = 20;
const PAGE_WORDS: usize = (1 << PAGE_BITS) / 64;

/// A set of 32-bit addresses: one bit per address, in 1 MiB pages (128 KiB each) allocated on
/// first insert. Membership and insertion are a shift, an index and a mask: no hashing.
pub struct AddrSet {
    pages: Vec<Option<Box<[u64]>>>,
    len: u64,
}

impl Default for AddrSet {
    fn default() -> AddrSet {
        AddrSet {
            pages: (0..1usize << (32 - PAGE_BITS)).map(|_| None).collect(),
            len: 0,
        }
    }
}

impl std::fmt::Debug for AddrSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddrSet").field("len", &self.len).finish()
    }
}

impl AddrSet {
    fn at(a: u32) -> (usize, usize, u64) {
        let off = (a & ((1 << PAGE_BITS) - 1)) as usize;
        ((a >> PAGE_BITS) as usize, off / 64, 1u64 << (off % 64))
    }

    /// Add `a`; whether it was not in the set before.
    pub fn insert(&mut self, a: u32) -> bool {
        let (p, w, m) = Self::at(a);
        let page = self.pages[p].get_or_insert_with(|| vec![0u64; PAGE_WORDS].into_boxed_slice());
        let new = page[w] & m == 0;
        page[w] |= m;
        self.len += u64::from(new);
        new
    }

    /// Whether `a` is in the set.
    pub fn contains(&self, a: u32) -> bool {
        let (p, w, m) = Self::at(a);
        self.pages[p].as_ref().is_some_and(|page| page[w] & m != 0)
    }

    /// The number of addresses in the set.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// A hasher for `u32` keys: two multiply-and-fold rounds (no SipHash), so keys that differ only
/// in a few bits (word-aligned MMR addresses) still spread over the low bits the table indexes
/// by.
#[derive(Default)]
pub struct U32Hasher(u64);

impl Hasher for U32Hasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b) ^ (self.0 as u32).rotate_left(8));
        }
    }

    fn write_u32(&mut self, n: u32) {
        let mut h = (u64::from(n) ^ self.0).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= h >> 32;
        h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.0 = h ^ (h >> 32);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// A `u32`-keyed map with [`U32Hasher`].
pub type U32Map<V> = HashMap<u32, V, BuildHasherDefault<U32Hasher>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addr_set_is_exact_per_byte_address() {
        let mut s = AddrSet::default();
        assert!(s.is_empty());
        for a in [
            0u32,
            1,
            2,
            63,
            64,
            0x000f_ffff,
            0x0010_0000,
            0x8c04_a064,
            u32::MAX,
        ] {
            assert!(!s.contains(a), "{a:#x}");
            assert!(s.insert(a), "{a:#x}");
            assert!(s.contains(a), "{a:#x}");
            assert!(!s.insert(a), "{a:#x}");
        }
        assert_eq!(s.len(), 9);
        // neighbours of the inserted addresses stay out (no halfword or word aliasing)
        for a in [
            3u32,
            62,
            65,
            0x000f_fffe,
            0x0010_0001,
            0x8c04_a065,
            0x8c04_a066,
        ] {
            assert!(!s.contains(a), "{a:#x}");
        }
    }

    #[test]
    fn u32_map_spreads_aligned_mmr_addresses() {
        let mut m: U32Map<u32> = U32Map::default();
        for i in 0..4096u32 {
            m.insert(0x2000_0000 + 4 * i, i);
        }
        for i in 0..4096u32 {
            assert_eq!(m.get(&(0x2000_0000 + 4 * i)), Some(&i));
        }
        // the low bits of the hashes of word-aligned keys are not constant
        let lows: std::collections::BTreeSet<u64> = (0..64u32)
            .map(|i| {
                let mut h = U32Hasher::default();
                h.write_u32(0x2007_6000 + 4 * i);
                h.finish() & 63
            })
            .collect();
        assert!(lows.len() > 32, "{}", lows.len());
    }
}
