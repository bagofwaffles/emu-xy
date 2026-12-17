//! FNV-1a, 64-bit, with a fast path for zero bytes (snapshot hashes run over RAM, which is
//! mostly zeros). A zero byte only multiplies the hash by the prime, so a run of `n` zeros
//! multiplies it by the prime's `n`th power: the result is bit-identical to the bytewise
//! definition ([`fnv64_bytewise`], tested against it).

use std::io::Write;

/// FNV-1a's offset basis.
pub const FNV0: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a's 64-bit prime.
const PRIME: u64 = 0x0000_0100_0000_01b3;

const fn prime_pow(n: u32) -> u64 {
    let mut p = 1u64;
    let mut i = 0;
    while i < n {
        p = p.wrapping_mul(PRIME);
        i += 1;
    }
    p
}

const PRIME_8: u64 = prime_pow(8);
const PRIME_64: u64 = prime_pow(64);

/// The reference definition, one byte at a time.
pub fn fnv64_bytewise(h: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(h, |h, &b| (h ^ u64::from(b)).wrapping_mul(PRIME))
}

/// FNV-1a of `bytes` continuing from `h` (start from [`FNV0`]).
pub fn fnv64(mut h: u64, bytes: &[u8]) -> u64 {
    let (blocks, rest) = bytes.as_chunks::<64>();
    for b in blocks {
        let (words, _) = b.as_chunks::<8>();
        if words.iter().all(|w| u64::from_ne_bytes(*w) == 0) {
            h = h.wrapping_mul(PRIME_64);
            continue;
        }
        for w in words {
            h = word(h, w);
        }
    }
    let (words, tail) = rest.as_chunks::<8>();
    for w in words {
        h = word(h, w);
    }
    fnv64_bytewise(h, tail)
}

fn word(h: u64, w: &[u8; 8]) -> u64 {
    if u64::from_ne_bytes(*w) == 0 {
        h.wrapping_mul(PRIME_8)
    } else {
        fnv64_bytewise(h, w)
    }
}

/// A [`Write`] that folds everything written into an FNV-1a hash, without a buffer: the hash
/// of a snapshot without the snapshot.
#[derive(Clone, Copy, Debug)]
pub struct FnvWriter(pub u64);

impl Default for FnvWriter {
    fn default() -> FnvWriter {
        FnvWriter(FNV0)
    }
}

impl Write for FnvWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = fnv64(self.0, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift bytes, with zero runs of random length mixed in.
    fn sample(seed: u64, len: usize) -> Vec<u8> {
        let mut s = seed | 1;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut v = Vec::with_capacity(len);
        while v.len() < len {
            let r = next();
            let n = (r >> 8) as usize % 300;
            if r & 3 == 0 {
                v.extend(std::iter::repeat_n(0u8, n));
            } else {
                v.extend((0..n).map(|_| next() as u8));
            }
        }
        v.truncate(len);
        v
    }

    #[test]
    fn fast_path_equals_the_bytewise_definition() {
        for seed in 1..200u64 {
            let v = sample(seed, (seed as usize * 37) % 5000);
            for start in [0, 1, 3, 7] {
                let s = &v[start.min(v.len())..];
                assert_eq!(
                    fnv64(FNV0, s),
                    fnv64_bytewise(FNV0, s),
                    "seed {seed} +{start}"
                );
                assert_eq!(fnv64(seed, s), fnv64_bytewise(seed, s));
            }
        }
        let zeros = vec![0u8; 100_003];
        assert_eq!(fnv64(FNV0, &zeros), fnv64_bytewise(FNV0, &zeros));
        assert_eq!(fnv64(FNV0, b""), FNV0);
    }

    #[test]
    fn the_writer_hashes_as_one_slice() {
        let v = sample(9, 4096);
        let mut w = FnvWriter::default();
        for c in v.chunks(13) {
            w.write_all(c).unwrap();
        }
        assert_eq!(w.0, fnv64_bytewise(FNV0, &v));
    }
}
