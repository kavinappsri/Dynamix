//! Conversions between counter ticks and nanoseconds.

/// Converts nanoseconds to counter ticks at `hz`, rounding down.
pub fn ns_to_ticks(ns: u64, hz: u64) -> u64 {
    let ticks = (ns as u128 * hz as u128) / 1_000_000_000;
    u64::try_from(ticks).unwrap_or(u64::MAX)
}

/// Converts counter ticks at `hz` to nanoseconds, rounding down. Returns 0 if
/// `hz` is 0.
pub fn ticks_to_ns(ticks: u64, hz: u64) -> u64 {
    if hz == 0 {
        return 0;
    }
    let secs = ticks / hz;
    let rem = ticks % hz;
    secs.wrapping_mul(1_000_000_000)
        .wrapping_add(rem * 1_000_000_000 / hz)
}
