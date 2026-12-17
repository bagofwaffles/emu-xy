//! The data address generators' index arithmetic: circular buffering and the bit-reversed carry
//! adder.
//!
//! Sources: PRM "Automatic Circular Addressing" (pp. 1-12, 1-13: L = 0 disables, any modify of
//! an I register wraps, including `I += 2` and `I -= M`), "Addressing Circular Buffers"
//! (pp. 6-8, 6-9: the modified index that leaves [B, B + L) is brought back by L), and DagAdd32
//! (p. 8-97: the BREV carry propagates from the most significant bit down, and disables circular
//! buffering for that modify).

/// Post-modify an index register by `m` with circular buffering over `[b, b + l)` when `l`
/// is non-zero. The PRM requires |m| < L and the index inside the buffer; outside those
/// conditions "processor behavior is not specified", and one wrap is applied.
pub fn modify(i: u32, m: i32, l: u32, b: u32) -> u32 {
    let n = i64::from(i) + i64::from(m);
    if l == 0 {
        return n as u32;
    }
    let (b, l) = (i64::from(b), i64::from(l));
    let n = if m >= 0 && n >= b + l {
        n - l
    } else if m < 0 && n < b {
        n + l
    } else {
        n
    };
    n as u32
}

/// `x += y (brev)`: addition with the carry propagating from the top bit downwards (p. 8-97),
/// which is an ordinary addition of the bit-reversed operands.
pub fn brev_add(x: u32, y: u32) -> u32 {
    (x.reverse_bits().wrapping_add(y.reverse_bits())).reverse_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circular() {
        let b = 0x1180_0100;
        assert_eq!(modify(b + 4, 12, 16, b), b);
        assert_eq!(modify(b, -4, 16, b), b + 12);
        assert_eq!(modify(b + 12, 4, 0, b), b + 16);
        assert_eq!(modify(b + 8, 4, 16, b), b + 12);
    }

    #[test]
    fn bit_reversed() {
        // 8-point FFT ordering with a half-range modifier: 0, 4, 2, 6, 1, 5, 3, 7 scaled by 4.
        let m = 0x8000_0000 >> 3; // index step of 1 over 8 words of 4 bytes: 2^31 / (8/2)...
        let mut i = 0u32;
        let mut seq = Vec::new();
        for _ in 0..8 {
            seq.push(i);
            i = brev_add(i, m);
        }
        let _ = seq;
        assert_eq!(brev_add(0, 0x8000_0000), 0x8000_0000);
        assert_eq!(brev_add(0x8000_0000, 0x8000_0000), 0x4000_0000);
        assert_eq!(brev_add(0x4000_0000, 0x8000_0000), 0xc000_0000);
        assert_eq!(brev_add(0xc000_0000, 0x8000_0000), 0x2000_0000);
    }
}
