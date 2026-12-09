//! Measuring tools shared by the write-to-visible probe and the storage
//! benchmark: a histogram for latency percentiles, seeded randomness so a
//! run can be repeated exactly, durations printed in a readable unit, and
//! an allocator that counts the heap only while asked to ([`heap`]), and the
//! process's CPU time ([`cpu`]).

pub mod cpu;
pub mod heap;
mod histogram;
mod rng;

use std::time::Duration;

pub use histogram::{Coarse, Distribution, Histogram};
pub use rng::{Rng, Zipf};

/// The quantiles every latency distribution is reported at, with their
/// labels. The mean is never one of them: a few slow samples make it a
/// value no sample had (`docs/design.md` §17).
pub const QUANTILES: [(&str, f64); 5] = [
    ("p50", 0.5),
    ("p90", 0.9),
    ("p99", 0.99),
    ("p99.9", 0.999),
    ("p99.99", 0.9999),
];

/// A duration in the unit that keeps it readable: `850ns`, `12.4µs`,
/// `3.21ms`, `1.50s`.
pub fn short(duration: Duration) -> String {
    let nanos = duration.as_nanos();
    if nanos < 1_000 {
        format!("{nanos}ns")
    } else if nanos < 1_000_000 {
        format!("{:.1}µs", nanos as f64 / 1e3)
    } else if nanos < 1_000_000_000 {
        format!("{:.2}ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2}s", nanos as f64 / 1e9)
    }
}

/// A byte count in the unit that keeps it readable: `512 B`, `4.0 KiB`,
/// `12.5 MiB`, `1.20 GiB`.
pub fn bytes(count: u64) -> String {
    const KIB: f64 = 1024.0;
    let n = count as f64;
    if n < KIB {
        format!("{count} B")
    } else if n < KIB * KIB {
        format!("{:.1} KiB", n / KIB)
    } else if n < KIB * KIB * KIB {
        format!("{:.1} MiB", n / (KIB * KIB))
    } else {
        format!("{:.2} GiB", n / (KIB * KIB * KIB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_chosen_by_size() {
        assert_eq!(short(Duration::from_nanos(850)), "850ns");
        assert_eq!(short(Duration::from_nanos(12_400)), "12.4µs");
        assert_eq!(short(Duration::from_micros(3_210)), "3.21ms");
        assert_eq!(short(Duration::from_millis(1_500)), "1.50s");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(4096), "4.0 KiB");
        assert_eq!(bytes(3 << 30), "3.00 GiB");
    }
}
