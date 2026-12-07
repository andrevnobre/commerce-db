//! Per-tenant quotas: a write rate and stored bytes (`docs/design.md` §14,
//! *Quotas*).
//!
//! **Write rate.** A token bucket per tenant, filled at the tenant's rate
//! in operations a second and holding one second of it. A typed write
//! takes one token per operation, or is refused with `RESOURCE_EXHAUSTED`
//! and how long to wait; an import chunk takes its tokens and waits for
//! them, since an import is patient. A request larger than the bucket goes
//! through once the bucket is full and leaves it in debt, so no request is
//! refused forever.
//!
//! **Stored bytes.** The tenant's key range as the storage estimates it
//! ([`catalog::Catalog::stored_bytes`]), kept for a second: a tenant may
//! go over by what it writes in that second. At or over its quota, a
//! request that may add data is refused; one that only changes values in
//! place or removes data goes through, so a full shop can still change a
//! price and delete what it no longer sells.
//!
//! Buckets live in memory: a restart refills them, which costs at most one
//! second of a tenant's rate.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use catalog::TenantId;

/// How long a measure of a tenant's stored bytes is trusted.
pub(crate) const STORED_BYTES_FRESH: Duration = Duration::from_secs(1);

/// A token bucket.
#[derive(Debug, Clone)]
pub(crate) struct Bucket {
    /// Tokens a second, and the most it holds.
    rate: u64,
    tokens: f64,
    at: Instant,
}

impl Bucket {
    pub(crate) fn new(rate: u64, now: Instant) -> Bucket {
        Bucket {
            rate,
            tokens: rate as f64,
            at: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate as f64).min(self.rate as f64);
        self.at = now;
    }

    /// What `cost` must find in the bucket to go: all of it, or a full
    /// bucket for a request larger than the bucket.
    fn needed(&self, cost: u64) -> f64 {
        cost.min(self.rate) as f64
    }

    /// How long until the bucket holds `needed` tokens.
    fn until(&self, needed: f64) -> Duration {
        if self.tokens >= needed {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((needed - self.tokens) / self.rate as f64)
        }
    }

    /// Takes `cost` tokens if there are enough, or says how long to wait.
    pub(crate) fn try_take(&mut self, cost: u64, now: Instant) -> Result<(), Duration> {
        self.refill(now);
        let wait = self.until(self.needed(cost));
        if wait > Duration::ZERO {
            return Err(wait);
        }
        self.tokens -= cost as f64;
        Ok(())
    }

    /// Takes `cost` tokens now, and says how long to wait before using
    /// them: those who come after wait behind.
    pub(crate) fn reserve(&mut self, cost: u64, now: Instant) -> Duration {
        self.refill(now);
        let wait = self.until(self.needed(cost));
        self.tokens -= cost as f64;
        wait
    }

    /// Tokens now, rounded down; negative in debt.
    pub(crate) fn tokens(&mut self, now: Instant) -> i64 {
        self.refill(now);
        self.tokens.floor() as i64
    }
}

/// What a tenant has used of its quotas, and what was refused.
#[derive(Debug, Default)]
pub(crate) struct Usage {
    bucket: Option<Bucket>,
    /// The last measure of its stored bytes, and when.
    stored: Option<(u64, Instant)>,
    /// Typed writes refused for the rate.
    pub(crate) refused_rate: u64,
    /// Requests refused for stored bytes.
    pub(crate) refused_bytes: u64,
    /// Time import chunks waited for the rate.
    pub(crate) import_waited: Duration,
}

impl Usage {
    /// The bucket for `rate`, made full when the rate is new or changed.
    pub(crate) fn bucket(&mut self, rate: u64, now: Instant) -> &mut Bucket {
        match &mut self.bucket {
            Some(bucket) if bucket.rate == rate => {}
            slot => *slot = Some(Bucket::new(rate, now)),
        }
        self.bucket.as_mut().expect("just made")
    }

    /// Its stored bytes if measured within [`STORED_BYTES_FRESH`].
    pub(crate) fn stored(&self, now: Instant) -> Option<u64> {
        self.stored
            .filter(|&(_, at)| now.saturating_duration_since(at) < STORED_BYTES_FRESH)
            .map(|(bytes, _)| bytes)
    }

    pub(crate) fn measured(&mut self, bytes: u64, now: Instant) {
        self.stored = Some((bytes, now));
    }
}

/// Every tenant's usage.
pub(crate) type Usages = Mutex<HashMap<TenantId, Usage>>;

/// Runs `f` on `tenant`'s usage.
pub(crate) fn with<T>(usages: &Usages, tenant: TenantId, f: impl FnOnce(&mut Usage) -> T) -> T {
    let mut usages = usages.lock().unwrap_or_else(PoisonError::into_inner);
    f(usages.entry(tenant).or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_lets_a_second_through_then_paces() {
        let start = Instant::now();
        let mut bucket = Bucket::new(10, start);
        for _ in 0..10 {
            bucket.try_take(1, start).unwrap();
        }
        let wait = bucket.try_take(1, start).unwrap_err();
        assert!((wait.as_secs_f64() - 0.1).abs() < 1e-9, "{wait:?}");
        // 100 ms later one more goes.
        bucket
            .try_take(1, start + Duration::from_millis(100))
            .unwrap();
        // Never more than a second's worth, however long it rested.
        assert_eq!(bucket.tokens(start + Duration::from_secs(60)), 10);
    }

    #[test]
    fn a_request_larger_than_the_bucket_goes_when_it_is_full_and_leaves_debt() {
        let start = Instant::now();
        let mut bucket = Bucket::new(10, start);
        bucket.try_take(5, start).unwrap();
        // 50 operations wait for a full bucket, not for 50 tokens.
        let wait = bucket.try_take(50, start).unwrap_err();
        assert!((wait.as_secs_f64() - 0.5).abs() < 1e-9, "{wait:?}");
        let full = start + Duration::from_millis(500);
        bucket.try_take(50, full).unwrap();
        assert_eq!(bucket.tokens(full), -40);
        // Paying the debt back takes four seconds, then one more for 10.
        assert_eq!(
            bucket.try_take(10, full).unwrap_err(),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn reservations_queue_behind_each_other() {
        let start = Instant::now();
        let mut bucket = Bucket::new(100, start);
        assert_eq!(bucket.reserve(100, start), Duration::ZERO);
        assert_eq!(bucket.reserve(100, start), Duration::from_secs(1));
        assert_eq!(bucket.reserve(100, start), Duration::from_secs(2));
    }

    #[test]
    fn a_new_rate_makes_a_new_full_bucket() {
        let start = Instant::now();
        let mut usage = Usage::default();
        usage.bucket(10, start).try_take(10, start).unwrap();
        assert_eq!(usage.bucket(10, start).tokens(start), 0);
        assert_eq!(usage.bucket(20, start).tokens(start), 20);
    }
}
