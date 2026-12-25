//! The MMR backing store: the bytes of registers no device handles (or handles by leaving
//! them to the store), and the bytes devices keep there themselves (`DeviceCtx::backing_u32`).
//!
//! A two-level page table over the 32-bit space, with a presence bit per byte: a register
//! access is two array indexings and a fixed-width load, where a byte-keyed map took one
//! search per byte. The store's observable content is the set of bytes ever
//! written, each with its last value, in address order: what a snapshot carries.

/// Bytes per page.
const PAGE_BITS: u32 = 12;
const PAGE: usize = 1 << PAGE_BITS;
/// Pages per directory.
const DIR_BITS: u32 = 10;
const DIR: usize = 1 << DIR_BITS;
/// Directories over the 32-bit space.
const TOP: usize = 1 << (32 - PAGE_BITS - DIR_BITS);

struct Page {
    data: [u8; PAGE],
    /// Bit `i % 64` of word `i / 64`: byte `i` was written.
    present: [u64; PAGE / 64],
}

type Dir = [Option<Box<Page>>; DIR];

/// A sparse byte store over the 32-bit space. Unwritten bytes read as zero.
pub(crate) struct Backing {
    top: Vec<Option<Box<Dir>>>,
    /// Bytes present.
    len: usize,
}

impl Default for Backing {
    fn default() -> Backing {
        Backing::new()
    }
}

#[inline]
fn split(addr: u32) -> (usize, usize, usize) {
    (
        (addr >> (PAGE_BITS + DIR_BITS)) as usize,
        ((addr >> PAGE_BITS) as usize) & (DIR - 1),
        (addr as usize) & (PAGE - 1),
    )
}

impl Backing {
    /// An empty store.
    pub(crate) fn new() -> Backing {
        Backing {
            top: (0..TOP).map(|_| None).collect(),
            len: 0,
        }
    }

    /// The number of bytes present.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Remove every byte.
    pub(crate) fn clear(&mut self) {
        self.top.iter_mut().for_each(|d| *d = None);
        self.len = 0;
    }

    #[inline]
    fn page(&self, addr: u32) -> Option<&Page> {
        let (t, d, _) = split(addr);
        self.top[t].as_ref()?[d].as_deref()
    }

    #[inline]
    fn page_mut(&mut self, addr: u32) -> &mut Page {
        let (t, d, _) = split(addr);
        let dir = self.top[t].get_or_insert_with(|| Box::new([const { None }; DIR]));
        dir[d].get_or_insert_with(|| {
            Box::new(Page {
                data: [0; PAGE],
                present: [0; PAGE / 64],
            })
        })
    }

    /// The byte at `addr` (zero if never written).
    pub(crate) fn get(&self, addr: u32) -> u8 {
        self.page(addr).map_or(0, |p| p.data[split(addr).2])
    }

    /// The `n` (at most 8) bytes from `addr` as a little-endian value, the address wrapping.
    #[inline]
    pub(crate) fn read_le(&self, addr: u32, n: usize) -> u64 {
        let off = split(addr).2;
        if off + n <= PAGE {
            let Some(p) = self.page(addr) else {
                return 0;
            };
            let s = &p.data[off..off + n];
            return match *s {
                [a] => u64::from(a),
                [a, b] => u64::from(u16::from_le_bytes([a, b])),
                [a, b, c, d] => u64::from(u32::from_le_bytes([a, b, c, d])),
                _ => {
                    let mut buf = [0u8; 8];
                    buf[..n].copy_from_slice(s);
                    u64::from_le_bytes(buf)
                }
            };
        }
        let mut v = 0u64;
        for k in (0..n).rev() {
            v = (v << 8) | u64::from(self.get(addr.wrapping_add(k as u32)));
        }
        v
    }

    /// [`Backing::read_le`] of four bytes: a register's word.
    #[inline]
    pub(crate) fn read_u32(&self, addr: u32) -> u32 {
        let off = split(addr).2;
        if !off.is_multiple_of(4) {
            return self.read_le(addr, 4) as u32;
        }
        let Some(p) = self.page(addr) else {
            return 0;
        };
        u32::from_le_bytes([
            p.data[off],
            p.data[off + 1],
            p.data[off + 2],
            p.data[off + 3],
        ])
    }

    /// [`Backing::write_le`] of four bytes: a register's word.
    #[inline]
    pub(crate) fn write_u32(&mut self, addr: u32, value: u32) {
        let off = split(addr).2;
        if !off.is_multiple_of(4) {
            return self.write_le(addr, 4, u64::from(value));
        }
        let p = self.page_mut(addr);
        p.data[off..off + 4].copy_from_slice(&value.to_le_bytes());
        let mask = 0xf << (off % 64);
        let w = &mut p.present[off / 64];
        let new = (mask & !*w).count_ones() as usize;
        *w |= mask;
        self.len += new;
    }

    /// Store the byte `b` at `addr`.
    pub(crate) fn set(&mut self, addr: u32, b: u8) {
        let off = split(addr).2;
        let p = self.page_mut(addr);
        p.data[off] = b;
        let bit = 1u64 << (off % 64);
        let w = &mut p.present[off / 64];
        if *w & bit == 0 {
            *w |= bit;
            self.len += 1;
        }
    }

    /// Store the low `n` (at most 8) bytes of `value`, little-endian, from `addr`, the
    /// address wrapping.
    #[inline]
    pub(crate) fn write_le(&mut self, addr: u32, n: usize, value: u64) {
        if n == 0 {
            return;
        }
        let off = split(addr).2;
        // within one presence word of one page: the common, aligned case
        if off % 64 + n <= 64 {
            let p = self.page_mut(addr);
            p.data[off..off + n].copy_from_slice(&value.to_le_bytes()[..n]);
            let mask = (u64::MAX >> (64 - n)) << (off % 64);
            let w = &mut p.present[off / 64];
            let new = (mask & !*w).count_ones() as usize;
            *w |= mask;
            self.len += new;
            return;
        }
        for k in 0..n {
            self.set(addr.wrapping_add(k as u32), (value >> (8 * k)) as u8);
        }
    }

    /// Every present byte in address order: (address, value).
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, u8)> + '_ {
        self.top.iter().enumerate().flat_map(|(t, dir)| {
            dir.iter().flat_map(move |dir| {
                dir.iter().enumerate().flat_map(move |(d, page)| {
                    page.iter().flat_map(move |p| {
                        let base = ((t << DIR_BITS | d) << PAGE_BITS) as u32;
                        p.present.iter().enumerate().flat_map(move |(w, &bits)| {
                            (0..64)
                                .filter(move |b| bits & (1u64 << b) != 0)
                                .map(move |b| {
                                    let off = w * 64 + b;
                                    (base + off as u32, p.data[off])
                                })
                        })
                    })
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The byte map this store replaced, as the reference.
    #[derive(Default)]
    struct Ref(BTreeMap<u32, u8>);

    impl Ref {
        fn write(&mut self, addr: u32, n: usize, v: u64) {
            for k in 0..n {
                self.0
                    .insert(addr.wrapping_add(k as u32), (v >> (8 * k)) as u8);
            }
        }
        fn read(&self, addr: u32, n: usize) -> u64 {
            let mut v = 0u64;
            for k in (0..n).rev() {
                let b = self.0.get(&addr.wrapping_add(k as u32)).copied();
                v = (v << 8) | u64::from(b.unwrap_or(0));
            }
            v
        }
    }

    #[test]
    fn matches_a_byte_map() {
        let mut s = Backing::new();
        let mut r = Ref::default();
        // a small LCG: aligned and unaligned, page-crossing and wrapping accesses
        let mut x = 0x1234_5678u64;
        let mut next = || {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            x >> 16
        };
        let bases = [
            0x2007_c000u32,
            0x1fc0_0ffc,
            0xffff_fffa,
            0x0000_0000,
            0x2000_0fff,
        ];
        for _ in 0..20_000 {
            let a = bases[(next() % 5) as usize].wrapping_add((next() % 24) as u32);
            let n = [1usize, 2, 4, 8][(next() % 4) as usize];
            if next() % 3 == 0 {
                let v = next();
                if n == 4 && v & 1 != 0 {
                    s.write_u32(a, v as u32);
                } else {
                    s.write_le(a, n, v);
                }
                r.write(a, n, v);
            } else {
                if n == 4 {
                    assert_eq!(u64::from(s.read_u32(a)), r.read(a, 4), "word {a:#x}");
                }
                assert_eq!(s.read_le(a, n), r.read(a, n), "read {a:#x}/{n}");
            }
        }
        assert_eq!(s.len(), r.0.len());
        let got: Vec<(u32, u8)> = s.iter().collect();
        let want: Vec<(u32, u8)> = r.0.iter().map(|(&a, &b)| (a, b)).collect();
        assert_eq!(got, want);
        s.clear();
        assert_eq!(s.len(), 0);
        assert_eq!(s.iter().count(), 0);
        assert_eq!(s.read_le(0x2007_c000, 4), 0);
    }

    #[test]
    fn a_zero_write_is_present() {
        let mut s = Backing::new();
        s.write_le(0x2000_0010, 4, 0);
        assert_eq!(s.len(), 4);
        s.set(0x2000_0012, 7);
        assert_eq!(s.len(), 4);
        assert_eq!(s.read_le(0x2000_0010, 4), 0x0007_0000);
    }
}
