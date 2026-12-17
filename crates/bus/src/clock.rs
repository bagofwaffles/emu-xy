//! Conversions between a core's cycles and the global nanosecond timeline. Exact integer
//! arithmetic in `u128`, so two hosts agree bit for bit.

/// Nanoseconds per second.
pub const NS_PER_S: u128 = 1_000_000_000;

/// The smallest cycle count at `hz` that reaches `ns` (ceiling).
pub fn ns_to_cycles_ceil(ns: u64, hz: u64) -> u64 {
    let n = u128::from(ns) * u128::from(hz);
    n.div_ceil(NS_PER_S) as u64
}

/// The cycles fully elapsed at `hz` by `ns` (floor).
pub fn ns_to_cycles_floor(ns: u64, hz: u64) -> u64 {
    (u128::from(ns) * u128::from(hz) / NS_PER_S) as u64
}

/// The nanoseconds fully elapsed after `cycles` at `hz` (floor).
pub fn cycles_to_ns_floor(cycles: u64, hz: u64) -> u64 {
    (u128::from(cycles) * NS_PER_S / u128::from(hz)) as u64
}

/// The first nanosecond by which `cycles` at `hz` have fully elapsed (ceiling): an event for
/// the end of cycle `cycles` scheduled at this time sees `ns_to_cycles_floor(t, hz) >= cycles`.
pub fn cycles_to_ns_ceil(cycles: u64, hz: u64) -> u64 {
    (u128::from(cycles) * NS_PER_S).div_ceil(u128::from(hz)) as u64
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
}
