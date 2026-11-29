//! The engine: the catalog with its shapes' answers kept materialized.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use catalog::{Ack, Catalog, Request, TenantId, Version};
use storage::Storage;

use crate::store::{Answers, Inserted, Key, Output};
use crate::{Answer, Error, Result, Shape, evaluate};

/// How much memory materialized answers may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Most answers kept per tenant. Each tenant has its own, so a tenant
    /// with millions of products cannot push out a small tenant's answers
    /// (`docs/design.md` §9). 0 keeps none.
    pub answers_per_tenant: usize,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            answers_per_tenant: 10_000,
        }
    }
}

/// What the engine has done since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Reads answered from a materialized answer.
    pub hits: u64,
    /// Reads that computed their answer.
    pub misses: u64,
    /// Reads that waited for another read computing the same answer.
    pub coalesced: u64,
    /// Answers kept.
    pub stored: u64,
    /// Answers not kept because a write had already changed what they
    /// were made from.
    pub stale: u64,
    /// Answers pushed out to stay in budget.
    pub evicted: u64,
    /// Answers dropped because a write changed what they were made from.
    pub invalidated: u64,
}

/// The catalog, answering shapes from materialized answers.
///
/// An answer is computed on its first read and kept in memory until a write
/// changes one of the tags it depends on, or the tenant's [`Budget`] pushes
/// it out. Reads of the same answer that arrive while it is being computed
/// wait for it rather than compute it again. Writes go through
/// [`Engine::apply`], which drops the answers they change before it
/// returns; a write that bypasses it, through [`Engine::catalog`], leaves
/// answers stale.
///
/// The decisions behind this are in `docs/design.md` §14, *Materialized
/// answers*.
pub struct Engine<S> {
    catalog: Catalog<S>,
    budget: Budget,
    tenants: Mutex<HashMap<TenantId, Arc<Tenant>>>,
    stats: Counters,
}

/// One tenant's answers and the answers being computed.
struct Tenant {
    state: Mutex<TenantState>,
}

struct TenantState {
    answers: Answers,
    flights: HashMap<Key, Arc<Flight>>,
}

/// An answer being computed: those who want it wait until it is done.
#[derive(Default)]
struct Flight {
    done: Mutex<bool>,
    finished: Condvar,
}

impl Flight {
    fn wait(&self) {
        let mut done = lock(&self.done);
        while !*done {
            done = self
                .finished
                .wait(done)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Ends a flight when the computation ends, however it ends: the waiters
/// then read the answer, or compute their own if there is none.
struct Landing<'a> {
    tenant: &'a Tenant,
    key: &'a Key,
    flight: Option<Arc<Flight>>,
}

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        let Some(flight) = self.flight.take() else {
            return;
        };
        lock(&self.tenant.state).flights.remove(self.key);
        *lock(&flight.done) = true;
        flight.finished.notify_all();
    }
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    coalesced: AtomicU64,
    stored: AtomicU64,
    stale: AtomicU64,
    evicted: AtomicU64,
    invalidated: AtomicU64,
}

fn bump(counter: &AtomicU64, by: u64) {
    counter.fetch_add(by, Ordering::Relaxed);
}

impl<S: Storage> Engine<S> {
    /// An engine over `catalog` with the default budget.
    pub fn new(catalog: Catalog<S>) -> Engine<S> {
        Engine::with_budget(catalog, Budget::default())
    }

    /// An engine over `catalog` that keeps at most `budget`.
    pub fn with_budget(catalog: Catalog<S>, budget: Budget) -> Engine<S> {
        Engine {
            catalog,
            budget,
            tenants: Mutex::new(HashMap::new()),
            stats: Counters::default(),
        }
    }

    /// The catalog underneath. Writes made through it directly do not drop
    /// the answers they change: use it to read, to create tenants, or to
    /// load data before any answer is read.
    pub fn catalog(&self) -> &Catalog<S> {
        &self.catalog
    }

    /// Applies a request, as [`Catalog::apply`], and drops the answers it
    /// changes before returning: a read that starts after this returns
    /// sees the request's writes.
    pub fn apply(&self, tenant: TenantId, request: &Request) -> Result<Ack> {
        let applied = self.catalog.apply_tracked(tenant, request)?;
        if !applied.changed.is_empty() {
            let tenant = self.tenant(tenant);
            let dropped = lock(&tenant.state)
                .answers
                .invalidate(&applied.changed, applied.ack.version);
            bump(&self.stats.invalidated, dropped as u64);
        }
        Ok(applied.ack)
    }

    /// Answers shape `Sh` for `tenant`: from its materialized answer if one
    /// is kept, at `at_least` or later when given; otherwise computed from
    /// a fresh snapshot, and kept.
    ///
    /// The version is the one the answer was computed at. A kept answer is
    /// still correct at later versions — any write that changed it would
    /// have dropped it — but is reported at the version it was made.
    pub fn answer<Sh: Shape>(
        &self,
        tenant: TenantId,
        params: &Sh::Params,
        at_least: Option<Version>,
    ) -> Result<Answer<Arc<Sh::Output>>> {
        let key = Key::new::<Sh>(params);
        let state = self.tenant(tenant);
        let mut waited = false;
        let flight = loop {
            let mut guard = lock(&state.state);
            if let Some((output, version)) = guard.answers.get(&key, at_least) {
                bump(&self.stats.hits, 1);
                return Ok(Answer {
                    output: downcast::<Sh>(output),
                    version,
                });
            }
            match guard.flights.get(&key) {
                // Someone is computing it: wait, then look again, once.
                Some(flight) if !waited => {
                    let flight = Arc::clone(flight);
                    drop(guard);
                    bump(&self.stats.coalesced, 1);
                    flight.wait();
                    waited = true;
                }
                // Still computing after the wait, which means a newer
                // flight: compute alongside it rather than wait again.
                Some(_) => break None,
                None => {
                    let flight = Arc::new(Flight::default());
                    guard.flights.insert(key.clone(), Arc::clone(&flight));
                    break Some(flight);
                }
            }
        };
        let _landing = Landing {
            tenant: &state,
            key: &key,
            flight,
        };
        bump(&self.stats.misses, 1);

        let reader = self.catalog.read(tenant)?;
        if let Some(at_least) = at_least
            && !reader.sees(at_least)
        {
            return Err(Error::NotYetVisible);
        }
        let (output, tags) = evaluate::<Sh, _>(&reader, params)?;
        let version = reader.version();
        drop(reader);

        let output = Arc::new(output);
        let inserted =
            lock(&state.state)
                .answers
                .insert(key.clone(), output.clone() as Output, version, tags);
        match inserted {
            Inserted::Stored { evicted } => {
                bump(&self.stats.stored, 1);
                bump(&self.stats.evicted, evicted as u64);
            }
            Inserted::Stale => bump(&self.stats.stale, 1),
            Inserted::Skipped => {}
        }
        Ok(Answer { output, version })
    }

    /// How many answers are kept for `tenant`.
    pub fn materialized(&self, tenant: TenantId) -> usize {
        lock(&self.tenant(tenant).state).answers.len()
    }

    /// What the engine has done since it started.
    pub fn stats(&self) -> Stats {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let counters = &self.stats;
        Stats {
            hits: read(&counters.hits),
            misses: read(&counters.misses),
            coalesced: read(&counters.coalesced),
            stored: read(&counters.stored),
            stale: read(&counters.stale),
            evicted: read(&counters.evicted),
            invalidated: read(&counters.invalidated),
        }
    }

    fn tenant(&self, tenant: TenantId) -> Arc<Tenant> {
        Arc::clone(lock(&self.tenants).entry(tenant).or_insert_with(|| {
            Arc::new(Tenant {
                state: Mutex::new(TenantState {
                    answers: Answers::new(self.budget.answers_per_tenant),
                    flights: HashMap::new(),
                }),
            })
        }))
    }
}

fn downcast<Sh: Shape>(output: Output) -> Arc<Sh::Output> {
    output
        .downcast::<Sh::Output>()
        .unwrap_or_else(|_| unreachable!("a key holds its shape's type"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here is left half-changed by a panic: each change to the
    // answers completes under one lock.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
