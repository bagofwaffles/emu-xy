//! Conversions between a core's cycles and the global nanosecond timeline. Exact integer
//! arithmetic, so two hosts agree bit for bit: in `u64` while the product fits (every time a
//! run reaches at 400 MHz below about 46 s of guest time, and a division by the constant
//! `NS_PER_S` is then a multiply), in `u128` past that. Both give the same value; the turn path
//! converts several times per turn (`docs/board.md`, "The per-quantum path").

/// Nanoseconds per second.
pub const NS_PER_S: u128 = 1_000_000_000;
const NS_PER_S_64: u64 = 1_000_000_000;

/// The smallest cycle count at `hz` that reaches `ns` (ceiling).
#[inline]
pub fn ns_to_cycles_ceil(ns: u64, hz: u64) -> u64 {
    match ns.checked_mul(hz) {
        Some(n) => n.div_ceil(NS_PER_S_64),
        None => (u128::from(ns) * u128::from(hz)).div_ceil(NS_PER_S) as u64,
    }
}

/// The cycles fully elapsed at `hz` by `ns` (floor).
#[inline]
pub fn ns_to_cycles_floor(ns: u64, hz: u64) -> u64 {
    match ns.checked_mul(hz) {
        Some(n) => n / NS_PER_S_64,
        None => (u128::from(ns) * u128::from(hz) / NS_PER_S) as u64,
    }
}

/// The nanoseconds fully elapsed after `cycles` at `hz` (floor).
#[inline]
pub fn cycles_to_ns_floor(cycles: u64, hz: u64) -> u64 {
    match cycles.checked_mul(NS_PER_S_64) {
        Some(n) => n / hz,
        None => (u128::from(cycles) * NS_PER_S / u128::from(hz)) as u64,
    }
}

/// The first nanosecond by which `cycles` at `hz` have fully elapsed (ceiling): an event for
/// the end of cycle `cycles` scheduled at this time sees `ns_to_cycles_floor(t, hz) >= cycles`.
#[inline]
pub fn cycles_to_ns_ceil(cycles: u64, hz: u64) -> u64 {
    match cycles.checked_mul(NS_PER_S_64) {
        Some(n) => n.div_ceil(hz),
        None => (u128::from(cycles) * NS_PER_S).div_ceil(u128::from(hz)) as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        assert_eq!(ns_to_cycles_ceil(1, 400_000_000), 1);
        assert_eq!(ns_to_cycles_ceil(2, 400_000_000), 1);
        assert_eq!(ns_to_cycles_ceil(3, 400_000_000), 2);
        assert_eq!(ns_to_cycles_floor(2, 400_000_000), 0);
        assert_eq!(ns_to_cycles_floor(5, 400_000_000), 2);
        assert_eq!(
            cycles_to_ns_floor(400_000_000, 400_000_000),
            NS_PER_S as u64
        );
        assert_eq!(cycles_to_ns_floor(1, 400_000_000), 2);
        assert_eq!(cycles_to_ns_floor(3, 300_000_000), 10);
        assert_eq!(cycles_to_ns_ceil(1, 400_000_000), 3);
        assert_eq!(cycles_to_ns_ceil(2, 400_000_000), 5);
        assert_eq!(cycles_to_ns_ceil(400_000, 400_000_000), 1_000_000);
        for c in 0..1000u64 {
            let t = cycles_to_ns_ceil(c, 400_000_000);
            assert!(ns_to_cycles_floor(t, 400_000_000) >= c);
            assert!(t == 0 || ns_to_cycles_floor(t - 1, 400_000_000) < c);
        }
    }

    /// The `u64` paths give the `u128` values, on both sides of the product's overflow.
    #[test]
    fn the_u64_paths_equal_u128_arithmetic() {
        let wide = |a: u64, b: u64| u128::from(a) * u128::from(b);
        for hz in [1, 3, 300_000_000, 400_000_000, 1_000_000_007, u64::MAX / 3] {
            let edge = u64::MAX / hz;
            let mut xs = vec![
                0,
                1,
                2,
                999_999_999,
                1_000_000_000,
                10_000_000_000,
                u64::MAX,
            ];
            xs.extend([edge.saturating_sub(1), edge, edge.saturating_add(1)]);
            let edge_c = u64::MAX / 1_000_000_000;
            xs.extend([edge_c - 1, edge_c, edge_c + 1]);
            for x in xs {
                assert_eq!(
                    ns_to_cycles_ceil(x, hz),
                    wide(x, hz).div_ceil(NS_PER_S) as u64
                );
                assert_eq!(ns_to_cycles_floor(x, hz), (wide(x, hz) / NS_PER_S) as u64);
                let c = wide(x, 1_000_000_000);
                assert_eq!(cycles_to_ns_floor(x, hz), (c / u128::from(hz)) as u64);
                assert_eq!(cycles_to_ns_ceil(x, hz), c.div_ceil(u128::from(hz)) as u64);
            }
        }
    }
}
