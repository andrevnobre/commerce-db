//! A histogram of durations, for percentiles without keeping every sample.

use std::time::Duration;

/// Durations in nanoseconds, in log-linear buckets: each power of two is
/// split into `2^SUB_BITS` equal buckets, so a percentile is within
/// `1/2^SUB_BITS` of the true value at any scale, from nanoseconds to
/// hours. The idea is HdrHistogram's, in a few lines.
///
/// Two precisions are named: [`Histogram`] for benchmarks, and [`Coarse`]
/// for a distribution kept per tenant for as long as the node runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution<const SUB_BITS: u32> {
    /// Up to the highest bucket recorded: a distribution of milliseconds
    /// never holds the counters for hours.
    counts: Vec<u64>,
    count: u64,
    sum: u128,
    max: u64,
}

/// 128 buckets per power of two: within 0.8%, in at most 7,424 counters
/// (58 KiB); about 3,000 (24 KiB) for values up to a second. Values under
/// 128 ns are exact.
pub type Histogram = Distribution<7>;

/// 8 buckets per power of two: within 12.5%, in at most 496 counters
/// (3.9 KiB); about 225 (1.8 KiB) for values up to a second. Enough to tell
/// 25 ms from 100 ms, small enough to keep for every tenant.
pub type Coarse = Distribution<3>;

impl<const SUB_BITS: u32> Default for Distribution<SUB_BITS> {
    fn default() -> Self {
        Distribution {
            counts: Vec::new(),
            count: 0,
            sum: 0,
            max: 0,
        }
    }
}

/// The bucket of `value`.
fn bucket<const SUB_BITS: u32>(value: u64) -> usize {
    let sub_count = 1u64 << SUB_BITS;
    if value < sub_count {
        return value as usize;
    }
    let shift = 63 - value.leading_zeros() - SUB_BITS;
    let sub = (value >> shift) & (sub_count - 1);
    ((shift as usize + 1) << SUB_BITS) + sub as usize
}

/// The largest value in bucket `index`.
fn highest<const SUB_BITS: u32>(index: usize) -> u64 {
    let sub_count = 1usize << SUB_BITS;
    if index < sub_count {
        return index as u64;
    }
    let shift = (index >> SUB_BITS) - 1;
    let sub = (index & (sub_count - 1)) as u64;
    let lowest = (sub_count as u64 + sub) << shift;
    lowest + ((1u64 << shift) - 1)
}

impl<const SUB_BITS: u32> Distribution<SUB_BITS> {
    /// Records one duration.
    pub fn record(&mut self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let index = bucket::<SUB_BITS>(nanos);
        if index >= self.counts.len() {
            self.counts.resize(index + 1, 0);
        }
        self.counts[index] += 1;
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
                return Duration::from_nanos(highest::<SUB_BITS>(index).min(self.max));
            }
        }
        self.max()
    }

    /// Adds every sample of `other`.
    pub fn merge(&mut self, other: &Self) {
        if other.counts.len() > self.counts.len() {
            self.counts.resize(other.counts.len(), 0);
        }
        for (mine, theirs) in self.counts.iter_mut().zip(&other.counts) {
            *mine += theirs;
        }
        self.count += other.count;
        self.sum += other.sum;
        self.max = self.max.max(other.max);
    }

    /// The buckets holding a sample, smallest first: the largest duration
    /// each holds, and how many samples it has. Two readings of a
    /// distribution that only grows can be subtracted bucket by bucket to
    /// get what happened in between.
    pub fn buckets(&self) -> impl Iterator<Item = (Duration, u64)> + '_ {
        self.counts
            .iter()
            .enumerate()
            .filter(|&(_, &count)| count > 0)
            .map(|(index, &count)| (Duration::from_nanos(highest::<SUB_BITS>(index)), count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_contiguous_and_tight() {
        let mut previous_top = None;
        for index in 0..bucket::<7>(u64::MAX) {
            let top = highest::<7>(index);
            if let Some(previous) = previous_top {
                assert_eq!(
                    bucket::<7>(previous + 1),
                    index,
                    "bucket {index} starts after {previous}"
                );
            }
            assert_eq!(bucket::<7>(top), index);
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

    #[test]
    fn coarse_buckets_are_contiguous_and_within_an_eighth() {
        let mut previous_top: Option<u64> = None;
        for index in 0..bucket::<3>(u64::MAX) {
            let top = highest::<3>(index);
            let lowest = previous_top.map_or(0, |previous| previous + 1);
            assert_eq!(bucket::<3>(lowest), index);
            assert_eq!(bucket::<3>(top), index);
            assert!((top - lowest) as u128 * 8 <= u128::from(lowest.max(1)) || top < 8);
            previous_top = Some(top);
        }
        assert_eq!(bucket::<3>(u64::MAX) + 1, 496);
    }

    #[test]
    fn buckets_list_only_what_was_recorded() {
        let mut coarse = Coarse::default();
        for _ in 0..3 {
            coarse.record(Duration::from_millis(20));
        }
        coarse.record(Duration::from_millis(100));
        let buckets: Vec<_> = coarse.buckets().collect();
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].1, 3);
        assert!(buckets[0].0 >= Duration::from_millis(20));
        assert!(buckets[0].0 <= Duration::from_micros(22_500));
        assert_eq!(coarse.quantile(0.99), Duration::from_millis(100));
    }
}
