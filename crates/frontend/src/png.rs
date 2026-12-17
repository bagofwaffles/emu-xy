//! A minimal PNG writer for screenshots: 8-bit RGB, no filtering, zlib "stored" (uncompressed)
//! blocks. No compression keeps it dependency-free; a 480 × 222 shot is about 320 KB.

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

/// Encode `w` × `h` 0RGB pixels (`0x00RRGGBB`) as a PNG file.
pub fn encode(w: u32, h: u32, px: &[u32]) -> Vec<u8> {
    assert_eq!(px.len(), (w as usize) * (h as usize), "pixel count");
    // Scanlines: filter byte 0, then RGB.
    let mut raw = Vec::with_capacity((h as usize) * (1 + 3 * w as usize));
    for row in px.chunks(w.max(1) as usize) {
        raw.push(0);
        for &p in row {
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
    }
    // zlib: CMF/FLG (deflate, 32K window, no dictionary, check bits), stored blocks, Adler-32.
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(b) = blocks.next() {
        let last = blocks.peek().is_none();
        let n = b.len() as u16;
        z.push(u8::from(last));
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit, RGB, deflate, filter 0, no interlace
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// [`encode`], compressed: each row filtered with PNG's `Up` (the difference from the row
/// above), then deflated with the fixed Huffman codes and a greedy LZ77 match (RFC 1951 §3.2.6;
/// a hash of three bytes, 32 KiB window). The face's flat areas shrink twenty-fold or more,
/// which keeps the goldens small. The output is a function of the pixels alone.
pub fn encode_deflated(w: u32, h: u32, px: &[u32]) -> Vec<u8> {
    assert_eq!(px.len(), (w as usize) * (h as usize), "pixel count");
    let stride = 3 * w as usize;
    let mut raw = Vec::with_capacity((h as usize) * (1 + stride));
    let mut prev = vec![0u8; stride];
    let mut row = vec![0u8; stride];
    for line in px.chunks(w.max(1) as usize) {
        for (i, &p) in line.iter().enumerate() {
            row[3 * i..3 * i + 3].copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        raw.push(2); // Up
        raw.extend(row.iter().zip(&prev).map(|(a, b)| a.wrapping_sub(*b)));
        std::mem::swap(&mut prev, &mut row);
    }
    let mut z = vec![0x78, 0x01];
    z.extend(deflate_fixed(&raw));
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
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
    fn deflate_round_trips_and_shrinks_flat_pictures() {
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
        // a whole PNG: the IDAT inflates to the Up-filtered rows
        let px: Vec<u32> = (0..50 * 20)
            .map(|i| {
                if i % 50 < 25 {
                    0x0010_2030
                } else {
                    0x00ff_8000
                }
            })
            .collect();
        let png = encode_deflated(50, 20, &px);
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let idat = &png[41..41 + len];
        let raw = inflate_fixed(&idat[2..idat.len() - 4]);
        assert_eq!(raw.len(), 20 * (1 + 150));
        assert_eq!(&raw[..4], &[2, 0x10, 0x20, 0x30]);
        // the second row is all zero differences
        assert!(raw[151..302].iter().skip(1).all(|&b| b == 0));
        assert_eq!(
            u32::from_be_bytes(idat[idat.len() - 4..].try_into().unwrap()),
            adler32(&raw)
        );
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    #[test]
    fn layout_of_a_small_image() {
        let png = encode(2, 1, &[0x00ff_0000, 0x0000_00ff]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        // IDAT: zlib header, one final stored block of 7 bytes (filter + 2 × RGB).
        let idat = &png[33 + 8..];
        assert_eq!(&idat[..2], &[0x78, 0x01]);
        assert_eq!(&idat[2..7], &[1, 7, 0, !7u8, 0xff]);
        assert_eq!(&idat[7..14], &[0, 255, 0, 0, 0, 0, 255]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn large_images_split_into_stored_blocks() {
        // 200 × 200 RGB is 120 200 raw bytes: two stored blocks, the first not final.
        let png = encode(200, 200, &vec![0x0012_3456; 200 * 200]);
        let idat = &png[33 + 8..];
        assert_eq!(&idat[2..7], &[0, 0xff, 0xff, 0, 0]);
        let second = 2 + 5 + 65535;
        assert_eq!(idat[second], 1);
        assert_eq!(
            u16::from_le_bytes([idat[second + 1], idat[second + 2]]),
            (120_200 - 65535) as u16
        );
    }
}
