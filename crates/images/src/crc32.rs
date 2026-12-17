//! zlib's CRC-32 (reflected, polynomial 0xEDB88320, initial and final inversion).
//!
//! The firmware's `bf_crc32(crc, buf, len)` wraps zlib's `crc32` (observed in the
//! firmware upgrade path): spiboot checks a flash slot against its record with it and
//! `mmc_write_os`/`mmc_load_os` store and check the eMMC OS header's CRC with it. `bf_crc32(0, NULL, 0)` is
//! 0, so the firmware's CRC of a buffer is `update(0, buf)`.

const fn make_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
}

static TABLE: [u32; 256] = make_table();

/// The byte table (reflected polynomial `0xEDB88320`).
pub(crate) fn table() -> &'static [u32; 256] {
    &TABLE
}

/// Continues a CRC-32 over `data`, zlib style: `update(0, a ++ b) == update(update(0, a), b)`.
pub fn update(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    for &b in data {
        c = TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// The CRC-32 of `data` (what the firmware computes as `bf_crc32(bf_crc32(0, 0, 0), data, len)`).
pub fn crc32(data: &[u8]) -> u32 {
    update(0, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        // The standard CRC-32 check value (the CRC of the ASCII digits 1-9).
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn incremental() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
        let whole = crc32(&data);
        let parts = update(update(0, &data[..333]), &data[333..]);
        assert_eq!(whole, parts);
    }
}
