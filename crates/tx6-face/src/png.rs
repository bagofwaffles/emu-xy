//! PNG files. Each row is stored as the difference from the row above, packed with the fixed
//! Huffman codes and matches found by a hash of three bytes (RFC 1951, 3.2.6).

use crate::picture::Picture;

/// CRC-32 (ISO 3309, the one PNG chunks use).
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for p in parts {
        for &b in *p {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

/// `p` as a PNG file with alpha.
pub fn encode(p: &Picture) -> Vec<u8> {
    let stride = 4 * p.width as usize;
    let mut raw = Vec::with_capacity(p.height as usize * (1 + stride));
    let mut above = vec![0u8; stride];
    let mut row = vec![0u8; stride];
    for line in p.pixels.chunks_exact(p.width.max(1) as usize) {
        for (to, &[r, g, b, a]) in row.as_chunks_mut::<4>().0.iter_mut().zip(line) {
            // a PNG's colours are not multiplied with alpha
            let whole = |c: u8| match a {
                0 => 0,
                255 => c,
                a => ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
            };
            *to = [whole(r), whole(g), whole(b), a];
        }
        raw.push(2); // the difference from above
        raw.extend(row.iter().zip(&above).map(|(a, b)| a.wrapping_sub(*b)));
        std::mem::swap(&mut above, &mut row);
    }
    let mut z = vec![0x78, 0x01];
    z.extend(deflate_fixed(&raw));
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&p.width.to_be_bytes());
    header.extend_from_slice(&p.height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bits, RGBA, no interlace
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// `len` bits of `v`, least significant first.
    fn put(&mut self, v: u32, len: u32) {
        self.acc |= u64::from(v) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A Huffman code of `len` bits, most significant first.
    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn lit(&mut self, v: u32) {
        match v {
            0..=143 => self.code(0x30 + v, 8),
            144..=255 => self.code(0x190 + v - 144, 9),
            256..=279 => self.code(v - 256, 7),
            _ => self.code(0xc0 + v - 280, 8),
        }
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// One final deflate block with the fixed codes.
fn deflate_fixed(data: &[u8]) -> Vec<u8> {
    const WINDOW: usize = 32 * 1024;
    const HASH: usize = 1 << 15;
    const CHAIN: usize = 48;
    let mut b = Bits {
        out: Vec::with_capacity(data.len() / 8 + 16),
        acc: 0,
        n: 0,
    };
    b.put(1, 1); // final
    b.put(1, 2); // fixed Huffman
    let mut head = vec![usize::MAX; HASH];
    let mut prev = vec![usize::MAX; data.len()];
    let hash = |i: usize| {
        let v = u32::from(data[i]) | u32::from(data[i + 1]) << 8 | u32::from(data[i + 2]) << 16;
        (v.wrapping_mul(0x9e37_79b1) >> 17) as usize & (HASH - 1)
    };
    let insert = |i: usize, head: &mut Vec<usize>, prev: &mut Vec<usize>| {
        if i + 2 < data.len() {
            let h = hash(i);
            prev[i] = head[h];
            head[h] = i;
        }
    };
    let mut i = 0;
    while i < data.len() {
        let mut best = (0usize, 0usize);
        if i + 2 < data.len() {
            let mut c = head[hash(i)];
            let mut n = 0;
            while c != usize::MAX && i - c <= WINDOW && n < CHAIN {
                let max = (data.len() - i).min(258);
                let mut l = 0;
                while l < max && data[c + l] == data[i + l] {
                    l += 1;
                }
                if l > best.0 {
                    best = (l, i - c);
                    if l == max {
                        break;
                    }
                }
                c = prev[c];
                n += 1;
            }
        }
        if best.0 >= 3 {
            let (len, dist) = best;
            let li = LEN_BASE
                .iter()
                .rposition(|&x| usize::from(x) <= len)
                .unwrap_or(0);
            b.lit(257 + li as u32);
            b.put(
                (len - usize::from(LEN_BASE[li])) as u32,
                u32::from(LEN_EXTRA[li]),
            );
            let di = DIST_BASE
                .iter()
                .rposition(|&x| usize::from(x) <= dist)
                .unwrap_or(0);
            b.code(di as u32, 5);
            b.put(
                (dist - usize::from(DIST_BASE[di])) as u32,
                u32::from(DIST_EXTRA[di]),
            );
            for k in i..i + len {
                insert(k, &mut head, &mut prev);
            }
            i += len;
        } else {
            b.lit(u32::from(data[i]));
            insert(i, &mut head, &mut prev);
            i += 1;
        }
    }
    b.lit(256);
    if b.n > 0 {
        b.out.push(b.acc as u8);
    }
    b.out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed-Huffman inflater (the test's check of [`deflate_fixed`]).
    fn inflate_fixed(z: &[u8]) -> Vec<u8> {
        let mut pos = 0usize; // bit position
        let bit = |pos: &mut usize| {
            let v = (z[*pos / 8] >> (*pos % 8)) & 1;
            *pos += 1;
            u32::from(v)
        };
        let bits = |pos: &mut usize, n: u32| (0..n).fold(0, |a, k| a | bit(pos) << k);
        let code = |pos: &mut usize, n: u32| (0..n).fold(0, |a, _| a << 1 | bit(pos));
        assert_eq!(bits(&mut pos, 3), 0b011, "final, fixed");
        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut c = code(&mut pos, 7);
            let sym = if c <= 0x17 {
                c + 256
            } else {
                c = c << 1 | bit(&mut pos);
                if (0x30..=0xbf).contains(&c) {
                    c - 0x30
                } else if (0xc0..=0xc7).contains(&c) {
                    c - 0xc0 + 280
                } else {
                    (c << 1 | bit(&mut pos)) - 0x190 + 144
                }
            };
            match sym {
                0..=255 => out.push(sym as u8),
                256 => return out,
                _ => {
                    let li = (sym - 257) as usize;
                    let len = usize::from(LEN_BASE[li])
                        + bits(&mut pos, u32::from(LEN_EXTRA[li])) as usize;
                    let di = code(&mut pos, 5) as usize;
                    let dist = usize::from(DIST_BASE[di])
                        + bits(&mut pos, u32::from(DIST_EXTRA[di])) as usize;
                    for _ in 0..len {
                        out.push(out[out.len() - dist]);
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_packed_comes_out_again() {
        let mut data = Vec::new();
        for i in 0..20_000u32 {
            data.push((i % 7) as u8 ^ (i / 300) as u8);
        }
        data.extend(std::iter::repeat_n(9u8, 70_000));
        data.extend((0..=255u8).cycle().take(1000));
        let z = deflate_fixed(&data);
        assert_eq!(inflate_fixed(&z), data);
        assert!(z.len() < data.len() / 10, "{}", z.len());
        assert_eq!(inflate_fixed(&deflate_fixed(&[])), Vec::<u8>::new());
        assert_eq!(inflate_fixed(&deflate_fixed(&[1, 2])), vec![1, 2]);
    }

    #[test]
    fn a_file_holds_the_picture_with_its_alpha() {
        let png = encode(&Picture {
            width: 2,
            height: 1,
            pixels: vec![[255, 0, 128, 255], [64, 0, 32, 128]],
        });
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        let len = u32::from_be_bytes([png[33], png[34], png[35], png[36]]) as usize;
        let idat = &png[41..41 + len];
        let raw = inflate_fixed(&idat[2..idat.len() - 4]);
        // the half transparent pixel has its whole colour back
        assert_eq!(raw, [2, 255, 0, 128, 255, 128, 0, 64, 128]);
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }
}
