//! The engine: the catalog with its shapes' answers kept materialized.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use catalog::{Ack, Catalog, Observer, Request, Tag, TenantId, Version};
use measure::Coarse;
use storage::Storage;

use crate::store::{Answers, Inserted, Key, Output};
use crate::weigh::Weigh;
use crate::{Answer, Error, Result, Shape, answer_from, evaluate};

/// How much memory materialized answers may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Most answers kept per tenant. Each tenant has its own, so a tenant
    /// with millions of products cannot push out a small tenant's answers
    /// (`docs/design.md` §9). 0 keeps none.
    pub answers_per_tenant: usize,
    /// Most bytes one tenant's answers may take, as [`Weigh`] counts them.
    pub answer_bytes_per_tenant: usize,
    /// Most bytes every tenant's answers may take together. Past it, the
    /// tenant furthest over its fair share — the cap divided among the
    /// tenants keeping answers — gives back its least recently read ones
    /// first.
    pub answer_bytes_total: usize,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            answers_per_tenant: 10_000,
            answer_bytes_per_tenant: 64 << 20,
            answer_bytes_total: 1 << 30,
        }
    }
}

/// What the engine has done since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Reads answered from a materialized answer.
    pub hits: u64,
    /// Reads that computed their answer, of shapes whose answers are
    /// kept.
    pub misses: u64,
    /// Reads of shapes whose answers are never kept: computed every time.
    pub computed: u64,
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
    /// Writes whose closure ran: every write to a tenant.
    pub closures: u64,
    /// The most answers one write dropped.
    pub largest_closure: u64,
    /// Time spent running closures, under the tenants' write locks.
    pub closure_time: Duration,
    /// Times a closure failed halfway and its tenant's answers were all
    /// dropped.
    pub cleared: u64,
    /// Bytes every tenant's kept answers take now.
    pub answer_bytes: u64,
    /// Answers pushed out to keep every tenant's under the engine's cap,
    /// out of [`Stats::evicted`].
    pub capped: u64,
}

/// The catalog, answering shapes from materialized answers.
///
/// An answer is computed on its first read and kept in memory until a write
/// changes one of the tags it depends on, or the tenant's [`Budget`] pushes
/// it out. Reads of the same answer that arrive while it is being computed
/// wait for it rather than compute it again.
///
/// The engine is the catalog's [`Observer`]: every write to a tenant, by
/// any of the catalog's methods, drops the answers it changes — its
/// closure — under the tenant's write lock, before the write returns. A
/// read that starts after a write is acknowledged never gets an answer the
/// write changed.
///
/// The decisions behind this are in `docs/design.md` §14, *Materialized
/// answers* and *The invalidation closure*.
pub struct Engine<S> {
    catalog: Catalog<S>,
    shared: Arc<Shared>,
    /// The tenants' registered shapes, compiled.
    pub(crate) registry: crate::registered::Registry,
}

/// What the engine shares with the catalog, as its observer.
struct Shared {
    budget: Budget,
    tenants: Mutex<HashMap<TenantId, Arc<Tenant>>>,
    stats: Counters,
    /// Bytes every tenant's answers take: the sum of their `kept_bytes`.
    total_bytes: AtomicUsize,
    /// Held by whoever is bringing the total under the cap; others carry
    /// on rather than wait.
    rebalancing: Mutex<()>,
}

/// One tenant's answers and the answers being computed.
struct Tenant {
    state: Mutex<TenantState>,
    /// Bytes its answers take, as last settled: read without its lock to
    /// choose whom the cap takes from.
    kept_bytes: AtomicUsize,
    /// How long its writes took to be visible, since the node started:
    /// made on its first write, so a tenant that never writes costs
    /// nothing. Its own lock, so recording never waits on reads.
    visible: Mutex<Option<Box<Coarse>>>,
}

struct TenantState {
    answers: Answers,
    flights: HashMap<Key, Arc<Flight>>,
    /// The latest closures, oldest first, at most [`RECENT_CLOSURES`].
    closures: VecDeque<Closure>,
}

/// Closures kept per tenant for inspection.
pub const RECENT_CLOSURES: usize = 64;

/// One write's closure, as inspection reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    /// The write's version.
    pub version: Version,
    /// What the write changed.
    pub changed: Vec<Tag>,
    /// How many kept answers it dropped.
    pub dropped: u64,
    /// How long dropping them took, under the tenant's write lock.
    pub took: Duration,
    /// When it ran.
    pub at: SystemTime,
}

/// What an answer is made from, as inspection reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    /// Whether the answer is kept; if not, it was computed to explain it,
    /// and not kept.
    pub kept: bool,
    /// The version it is correct at.
    pub version: Version,
    /// The tags it depends on: a write that changes one drops it.
    pub tags: Vec<Tag>,
}

/// One tenant's share of the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantStats {
    /// Answers kept.
    pub kept: usize,
    /// Most answers it may keep.
    pub budget: usize,
    /// Bytes its kept answers take.
    pub kept_bytes: usize,
    /// Most bytes they may take.
    pub byte_budget: usize,
    /// Tags whose last change is remembered, to keep stale answers out.
    pub remembered: usize,
    /// How long its writes took to be visible to every read, since the
    /// node started; `None` before its first write. See
    /// [`Engine::apply_received`].
    pub write_to_visible: Option<Coarse>,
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
    computed: AtomicU64,
    coalesced: AtomicU64,
    stored: AtomicU64,
    stale: AtomicU64,
    evicted: AtomicU64,
    invalidated: AtomicU64,
    closures: AtomicU64,
    largest_closure: AtomicU64,
    closure_nanos: AtomicU64,
    cleared: AtomicU64,
    capped: AtomicU64,
}

fn bump(counter: &AtomicU64, by: u64) {
    counter.fetch_add(by, Ordering::Relaxed);
}

impl<S: Storage> Engine<S> {
    /// An engine over `catalog` with the default budget.
    pub fn new(catalog: Catalog<S>) -> Engine<S> {
        Engine::with_budget(catalog, Budget::default())
    }

    /// An engine over `catalog` that keeps at most `budget`. The engine
    /// becomes the catalog's observer, replacing any other.
    pub fn with_budget(mut catalog: Catalog<S>, budget: Budget) -> Engine<S> {
        let shared = Arc::new(Shared {
            budget,
            tenants: Mutex::new(HashMap::new()),
            stats: Counters::default(),
            total_bytes: AtomicUsize::new(0),
            rebalancing: Mutex::new(()),
        });
        catalog.set_observer(Arc::clone(&shared) as Arc<dyn Observer>);
        Engine {
            catalog,
            shared,
            registry: crate::registered::Registry::default(),
        }
    }

    /// The budget it was made with: what a tenant keeps unless given its
    /// own with [`Engine::set_answer_budget`].
    pub fn budget(&self) -> Budget {
        self.shared.budget
    }

    /// Lets `tenant` keep at most `answers` taking at most `bytes` from now
    /// on, pushing out its least recently used answers until they fit; 0
    /// drops them all and keeps none. Until it is called, a tenant keeps
    /// the engine's budget.
    pub fn set_answer_budget(&self, tenant: TenantId, answers: usize, bytes: usize) {
        let tenant = self.shared.tenant(tenant);
        let mut state = lock(&tenant.state);
        let evicted = state.answers.set_budget(answers, bytes);
        self.shared.settle(&tenant, &state);
        drop(state);
        bump(&self.shared.stats.evicted, evicted as u64);
    }

    /// The catalog underneath. Writes through any of its methods drop the
    /// answers they change.
    pub fn catalog(&self) -> &Catalog<S> {
        &self.catalog
    }

    /// Applies a request, as [`Catalog::apply`]. Once it returns, no read
    /// gets an answer it changed.
    pub fn apply(&self, tenant: TenantId, request: &Request) -> Result<Ack> {
        self.apply_received(tenant, request, Instant::now())
    }

    /// Applies a request that arrived at `received`, and records for the
    /// tenant how long it took to be visible: the closure runs before this
    /// returns, so from `received` to now is the write's write-to-visible
    /// latency as the node sees it (`docs/design.md` §5.1) — waiting for
    /// the tenant's write lock, the durable write and the closure. A
    /// retry's answer applied nothing and is not counted, nor is a failed
    /// request.
    pub fn apply_received(
        &self,
        tenant: TenantId,
        request: &Request,
        received: Instant,
    ) -> Result<Ack> {
        let ack = self.catalog.apply(tenant, request)?;
        if !ack.replayed {
            let took = received.elapsed();
            let state = self.shared.tenant(tenant);
            lock(&state.visible)
                .get_or_insert_with(Box::default)
                .record(took);
        }
        Ok(ack)
    }

    /// Answers shape `Sh` for `tenant`: from its materialized answer if one
    /// is kept, at `at_least` or later when given; otherwise computed from
    /// a fresh snapshot, and kept.
    ///
    /// The version is the latest one the answer is known to be correct at:
    /// for a kept answer, the last write to the tenant, since any write
    /// that changed it would have dropped it. So a read that must see a
    /// write it made just before is answered from a kept answer when the
    /// write did not change it.
    pub fn answer<Sh: Shape>(
        &self,
        tenant: TenantId,
        params: &Sh::Params,
        at_least: Option<Version>,
    ) -> Result<Answer<Arc<Sh::Output>>> {
        if !Sh::KEPT {
            bump(&self.shared.stats.computed, 1);
            let answer = answer_from::<Sh, _>(&self.catalog.read(tenant)?, params, at_least)?;
            return Ok(Answer {
                output: Arc::new(answer.output),
                version: answer.version,
            });
        }
        let key = Key::new::<Sh>(params);
        let state = self.shared.tenant(tenant);
        let mut waited = false;
        let flight = loop {
            let mut guard = lock(&state.state);
            if let Some((output, version)) = guard.answers.get(&key, at_least) {
                bump(&self.shared.stats.hits, 1);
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
                    bump(&self.shared.stats.coalesced, 1);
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
        bump(&self.shared.stats.misses, 1);

        let reader = self.catalog.read(tenant)?;
        let version = reader.version()?;
        if at_least.is_some_and(|at_least| at_least > version) {
            return Err(Error::NotYetVisible);
        }
        let (output, tags) = evaluate::<Sh, _>(&reader, params)?;
        drop(reader);

        let output = Arc::new(output);
        let weight = output.weight();
        let mut guard = lock(&state.state);
        let inserted =
            guard
                .answers
                .insert(key.clone(), output.clone() as Output, weight, version, tags);
        self.shared.settle(&state, &guard);
        drop(guard);
        if self.shared.total_bytes.load(Ordering::Relaxed) > self.shared.budget.answer_bytes_total {
            self.shared.rebalance();
        }
        match inserted {
            Inserted::Stored { evicted } => {
                bump(&self.shared.stats.stored, 1);
                bump(&self.shared.stats.evicted, evicted as u64);
            }
            Inserted::Stale => bump(&self.shared.stats.stale, 1),
            Inserted::Skipped => {}
        }
        Ok(Answer { output, version })
    }

    /// What answer `Sh(params)` for `tenant` is made from: from the kept
    /// answer if there is one, without counting as a read; otherwise
    /// computed from a fresh snapshot, and not kept.
    pub fn explain<Sh: Shape>(&self, tenant: TenantId, params: &Sh::Params) -> Result<Explanation> {
        let key = Key::new::<Sh>(params);
        if let Some((version, tags)) = lock(&self.shared.tenant(tenant).state).answers.peek(&key) {
            return Ok(Explanation {
                kept: true,
                version,
                tags: tags.into_iter().collect(),
            });
        }
        let reader = self.catalog.read(tenant)?;
        let (_, tags) = evaluate::<Sh, _>(&reader, params)?;
        Ok(Explanation {
            kept: false,
            version: reader.version()?,
            tags: tags.into_iter().collect(),
        })
    }

    /// The latest closures of `tenant`, newest first, at most `limit`.
    pub fn recent_closures(&self, tenant: TenantId, limit: usize) -> Vec<Closure> {
        lock(&self.shared.tenant(tenant).state)
            .closures
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    /// `tenant`'s share of the engine.
    pub fn tenant_stats(&self, tenant: TenantId) -> TenantStats {
        let tenant = self.shared.tenant(tenant);
        let write_to_visible = lock(&tenant.visible).as_deref().cloned();
        let state = lock(&tenant.state);
        TenantStats {
            kept: state.answers.len(),
            budget: state.answers.budget(),
            kept_bytes: state.answers.bytes(),
            byte_budget: state.answers.byte_budget(),
            remembered: state.answers.remembered(),
            write_to_visible,
        }
    }

    /// How many answers are kept for `tenant`.
    pub fn materialized(&self, tenant: TenantId) -> usize {
        lock(&self.shared.tenant(tenant).state).answers.len()
    }

    /// What the engine has done since it started.
    pub fn stats(&self) -> Stats {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let counters = &self.shared.stats;
        Stats {
            hits: read(&counters.hits),
            misses: read(&counters.misses),
            computed: read(&counters.computed),
            coalesced: read(&counters.coalesced),
            stored: read(&counters.stored),
            stale: read(&counters.stale),
            evicted: read(&counters.evicted),
            invalidated: read(&counters.invalidated),
            closures: read(&counters.closures),
            largest_closure: read(&counters.largest_closure),
            closure_time: Duration::from_nanos(read(&counters.closure_nanos)),
            cleared: read(&counters.cleared),
            answer_bytes: self.shared.total_bytes.load(Ordering::Relaxed) as u64,
            capped: read(&counters.capped),
        }
    }
}

impl Observer for Shared {
    fn written(&self, tenant: TenantId, changed: &BTreeSet<Tag>, version: Version) {
        let started = Instant::now();
        let tenant = self.tenant(tenant);
        let mut state = lock(&tenant.state);
        // On a panic halfway, the answers drop everything before it goes on.
        let dropped = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.answers.invalidate(changed, version)
        })) {
            Ok(dropped) => dropped as u64,
            Err(panic) => {
                bump(&self.stats.cleared, 1);
                self.settle(&tenant, &state);
                std::panic::resume_unwind(panic)
            }
        };
        self.settle(&tenant, &state);
        let took = started.elapsed();
        if state.closures.len() == RECENT_CLOSURES {
            state.closures.pop_front();
        }
        state.closures.push_back(Closure {
            version,
            changed: changed.iter().cloned().collect(),
            dropped,
            took,
            at: SystemTime::now(),
        });
        drop(state);
        let stats = &self.stats;
        bump(&stats.closures, 1);
        bump(&stats.invalidated, dropped);
        stats.largest_closure.fetch_max(dropped, Ordering::Relaxed);
        let nanos = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        bump(&stats.closure_nanos, nanos);
    }
}

impl Shared {
    /// Records what `tenant`'s answers take now, under its lock, in its
    /// own count and the engine's total.
    fn settle(&self, tenant: &Tenant, state: &TenantState) {
        let now = state.answers.bytes();
        let before = tenant.kept_bytes.swap(now, Ordering::Relaxed);
        if now >= before {
            self.total_bytes.fetch_add(now - before, Ordering::Relaxed);
        } else {
            self.total_bytes.fetch_sub(before - now, Ordering::Relaxed);
        }
    }

    /// Brings every tenant's answers back under the engine's cap: the
    /// tenant furthest over its fair share — the cap divided among the
    /// tenants keeping answers — gives back its least recently read
    /// answers until it is down to its share or the total fits, then the
    /// next. One caller at a time; others go on, a little over the cap
    /// for as long as it takes.
    fn rebalance(&self) {
        let Ok(_turn) = self.rebalancing.try_lock() else {
            return;
        };
        let cap = self.budget.answer_bytes_total;
        while self.total_bytes.load(Ordering::Relaxed) > cap {
            let holders: Vec<Arc<Tenant>> = lock(&self.tenants)
                .values()
                .filter(|t| t.kept_bytes.load(Ordering::Relaxed) > 0)
                .cloned()
                .collect();
            let fair = cap / holders.len().max(1);
            let Some(victim) = holders
                .into_iter()
                .max_by_key(|t| t.kept_bytes.load(Ordering::Relaxed))
            else {
                return;
            };
            let mut state = lock(&victim.state);
            let mut evicted = 0u64;
            while state.answers.bytes() > fair
                && self.total_bytes.load(Ordering::Relaxed) > cap
                && state.answers.evict_oldest().is_some()
            {
                evicted += 1;
                self.settle(&victim, &state);
            }
            // Down to its share and still over: the next largest goes too,
            // and if it was below its share, it gives one answer anyway so
            // that the loop ends.
            if evicted == 0 && state.answers.evict_oldest().is_some() {
                evicted = 1;
                self.settle(&victim, &state);
            }
            drop(state);
            bump(&self.stats.evicted, evicted);
            bump(&self.stats.capped, evicted);
            if evicted == 0 {
                return;
            }
        }
    }

    fn tenant(&self, tenant: TenantId) -> Arc<Tenant> {
        Arc::clone(lock(&self.tenants).entry(tenant).or_insert_with(|| {
            Arc::new(Tenant {
                state: Mutex::new(TenantState {
                    answers: Answers::new(
                        self.budget.answers_per_tenant,
                        self.budget.answer_bytes_per_tenant,
                    ),
                    flights: HashMap::new(),
                    closures: VecDeque::new(),
                }),
                kept_bytes: AtomicUsize::new(0),
                visible: Mutex::new(None),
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
