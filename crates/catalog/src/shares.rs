//! Each tenant's share of the recent writes, for fair backpressure
//! (`docs/design.md` §14, *Fair writes*).
//!
//! When the storage falls behind it slows writers down; it should slow
//! the ones causing it. The catalog knows which tenant each batch is for,
//! so it keeps the bytes each tenant wrote lately — a sum that halves every
//! second, so it follows a change of pace within a few seconds and forgets
//! a burst once it is over — and hands the storage the tenant's share of
//! the total with each admission. A tenant that wrote 95% of the recent
//! bytes is slowed down almost fully; one that wrote 0.1% hardly at all.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use keys::TenantId;

/// How long recent writes take to count half as much.
const HALF_LIFE: Duration = Duration::from_secs(1);

/// A sum of bytes that halves every [`HALF_LIFE`].
#[derive(Debug, Clone, Copy)]
struct Decaying {
    bytes: f64,
    at: Instant,
}

impl Decaying {
    fn at(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.bytes * 0.5f64.powf(elapsed / HALF_LIFE.as_secs_f64())
    }

    fn add(&mut self, bytes: f64, now: Instant) {
        self.bytes = self.at(now) + bytes;
        self.at = now;
    }
}

/// Recent bytes written, per tenant and in all.
#[derive(Debug, Default)]
pub(crate) struct Shares(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    tenants: HashMap<TenantId, Decaying>,
    total: Option<Decaying>,
}

impl Shares {
    /// `tenant`'s share of the recent bytes, from 0 to 1; 1 when nothing
    /// was written lately, so a writer alone is slowed as before.
    pub(crate) fn share(&self, tenant: TenantId) -> f64 {
        self.share_at(tenant, Instant::now())
    }

    fn share_at(&self, tenant: TenantId, now: Instant) -> f64 {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let total = state.total.map_or(0.0, |total| total.at(now));
        // Under a kilobyte in all: nobody is pushing.
        if total < 1024.0 {
            return 1.0;
        }
        let mine = state.tenants.get(&tenant).map_or(0.0, |t| t.at(now));
        (mine / total).clamp(0.0, 1.0)
    }

    /// Counts `bytes` written for `tenant`.
    pub(crate) fn wrote(&self, tenant: TenantId, bytes: usize) {
        self.wrote_at(tenant, bytes, Instant::now());
    }

    fn wrote_at(&self, tenant: TenantId, bytes: usize, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = Decaying {
            bytes: 0.0,
            at: now,
        };
        state
            .tenants
            .entry(tenant)
            .or_insert(fresh)
            .add(bytes as f64, now);
        state.total.get_or_insert(fresh).add(bytes as f64, now);
        // Forget tenants whose writes have faded to nothing, so the map
        // holds the tenants writing lately, not every tenant ever.
        if state.tenants.len() > 1_024 {
            state.tenants.retain(|_, t| t.at(now) >= 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: u64) -> TenantId {
        TenantId::new(id).unwrap()
    }

    #[test]
    fn the_tenant_writing_most_has_most_of_the_share() {
        let shares = Shares::default();
        let now = Instant::now();
        assert_eq!(shares.share_at(t(1), now), 1.0);
        shares.wrote_at(t(1), 95_000, now);
        shares.wrote_at(t(2), 5_000, now);
        assert!((shares.share_at(t(1), now) - 0.95).abs() < 1e-9);
        assert!((shares.share_at(t(2), now) - 0.05).abs() < 1e-9);
        assert_eq!(shares.share_at(t(3), now), 0.0);
    }

    #[test]
    fn a_burst_fades_and_a_new_pace_takes_over() {
        let shares = Shares::default();
        let start = Instant::now();
        shares.wrote_at(t(1), 1_000_000, start);
        // Ten seconds later tenant 2 writes steadily for three seconds.
        for tenth in 0..30 {
            let now = start + Duration::from_secs(10) + Duration::from_millis(100 * tenth);
            shares.wrote_at(t(2), 10_000, now);
        }
        let now = start + Duration::from_secs(13);
        assert!(
            shares.share_at(t(2), now) > 0.9,
            "{}",
            shares.share_at(t(2), now)
        );
        assert!(shares.share_at(t(1), now) < 0.1);
    }
}
