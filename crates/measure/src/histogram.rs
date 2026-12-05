//! A histogram of durations, for percentiles without keeping every sample.

use std::time::Duration;

/// Bits of each value kept below its leading one: values under 2^7 ns are
/// exact, and every bucket above is at most 1/128 (0.8%) of its value wide.
const SUB_BITS: u32 = 7;
const SUB_COUNT: usize = 1 << SUB_BITS;
const SUB_MASK: u64 = (1 << SUB_BITS) - 1;

/// Durations in nanoseconds, in log-linear buckets.
///
/// Each power of two is split into 128 equal buckets, so a percentile is
/// within 0.8% of the true value at any scale, from nanoseconds to hours,
/// in a fixed 7,424 counters. The idea is HdrHistogram's, in a few lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Histogram {
    counts: Vec<u64>,
    count: u64,
    sum: u128,
    max: u64,
}

impl Default for Histogram {
    fn default() -> Histogram {
        Histogram {
            counts: vec![0; bucket(u64::MAX) + 1],
            count: 0,
            sum: 0,
            max: 0,
        }
    }
}

/// The bucket of `value`.
fn bucket(value: u64) -> usize {
    if value < SUB_COUNT as u64 {
        return value as usize;
    }
    let shift = 63 - value.leading_zeros() - SUB_BITS;
    let sub = (value >> shift) & SUB_MASK;
    ((shift as usize + 1) << SUB_BITS) + sub as usize
}

/// The largest value in bucket `index`.
fn highest(index: usize) -> u64 {
    if index < SUB_COUNT {
        return index as u64;
    }
    let shift = (index >> SUB_BITS) - 1;
    let sub = (index & SUB_MASK as usize) as u64;
    let lowest = (SUB_COUNT as u64 + sub) << shift;
    lowest + ((1u64 << shift) - 1)
}

impl Histogram {
    /// Records one duration.
    pub fn record(&mut self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.counts[bucket(nanos)] += 1;
        self.count += 1;
        self.sum += u128::from(nanos);
        self.max = self.max.max(nanos);
    }

    /// How many durations were recorded.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// The largest duration recorded, exactly.
    pub fn max(&self) -> Duration {
        Duration::from_nanos(self.max)
    }

    /// The mean.
    pub fn mean(&self) -> Duration {
        match self.count {
            0 => Duration::ZERO,
            count => Duration::from_nanos(
                u64::try_from(self.sum / u128::from(count)).unwrap_or(u64::MAX),
            ),
        }
    }

    /// The duration that `quantile` of the samples are at or under, from 0
    /// to 1, rounded up to its bucket's top and never above the maximum.
    pub fn quantile(&self, quantile: f64) -> Duration {
        if self.count == 0 {
            return Duration::ZERO;
        }
        let rank = ((quantile.clamp(0.0, 1.0) * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (index, &count) in self.counts.iter().enumerate() {
            seen += count;
            if seen >= rank {
                return Duration::from_nanos(highest(index).min(self.max));
            }
        }
        self.max()
    }

    /// Adds every sample of `other`.
    pub fn merge(&mut self, other: &Histogram) {
        for (mine, theirs) in self.counts.iter_mut().zip(&other.counts) {
            *mine += theirs;
        }
        self.count += other.count;
        self.sum += other.sum;
        self.max = self.max.max(other.max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_contiguous_and_tight() {
        let mut previous_top = None;
        for index in 0..bucket(u64::MAX) {
            let top = highest(index);
            if let Some(previous) = previous_top {
                assert_eq!(
                    bucket(previous + 1),
                    index,
                    "bucket {index} starts after {previous}"
                );
            }
            assert_eq!(bucket(top), index);
            let lowest = previous_top.map_or(0, |previous: u64| previous + 1);
            // Width at most 1/128 of the bucket's lowest value.
            assert!((top - lowest) as u128 * 128 <= u128::from(lowest.max(1)) || top < 128);
            previous_top = Some(top);
        }
    }

    #[test]
    fn quantiles_are_within_a_bucket_of_the_truth() {
        let mut histogram = Histogram::default();
        for micros in 1..=1000 {
            histogram.record(Duration::from_micros(micros));
        }
        for (quantile, truth) in [(0.5, 500), (0.9, 900), (0.99, 990), (1.0, 1000)] {
            let found = histogram.quantile(quantile).as_nanos() as f64;
            let truth = (truth * 1000) as f64;
            assert!(
                found >= truth && found <= truth * 1.008,
                "{quantile}: {found} vs {truth}"
            );
        }
        assert_eq!(histogram.max(), Duration::from_micros(1000));
        assert_eq!(histogram.mean(), Duration::from_nanos(500_500));
    }

    #[test]
    fn merging_adds_the_samples() {
        let (mut a, mut b) = (Histogram::default(), Histogram::default());
        a.record(Duration::from_millis(1));
        b.record(Duration::from_millis(3));
        a.merge(&b);
        assert_eq!(a.count(), 2);
        assert_eq!(a.max(), Duration::from_millis(3));
        assert_eq!(a.mean(), Duration::from_millis(2));
    }
}
