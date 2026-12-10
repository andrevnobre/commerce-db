//! The catalog handle, its write locks, and id allocation.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use keys::{Space, TenantId};
use prost::Message;
use storage::{Bytes, Direction, KeyRange, Priority, Snapshot, Storage, WriteBatch};

use crate::in_flight::{Changes, Overlay, Pipeline};
use crate::model::{MAX_NAME_LEN, Tag, Version};
use crate::record::RecordType;
use crate::shares::Shares;
use crate::{Error, Result, index, layout, stored, tags};

/// The commerce data model over a [`Storage`].
///
/// Reads take a fresh snapshot each and need no lock. Writes take their
/// tenant's write lock, read what they need from a snapshot taken under it
/// — with the tenant's earlier batches not yet durable on top — and put one
/// atomic batch in line for the log, so a write never acts on a state that
/// another write to the same tenant has changed. The lock is released
/// before the sync, which the write waits for without it: writes to one
/// tenant that follow each other closely share a sync (#136, see
/// `in_flight.rs`). Tenants never wait for each other.
///
/// The storage must be used only through one `Catalog`: the locks and the
/// cached id counters live here.
///
/// An [`Observer`] set with [`Catalog::set_observer`] hears of every write
/// to a tenant, whichever method made it.
pub struct Catalog<S> {
    storage: S,
    clock: Box<dyn Clock>,
    observer: Option<Arc<dyn Observer>>,
    /// The system space's write lock and counters.
    system: Mutex<Counters>,
    /// Each tenant's write lock and counters, created on first write.
    tenants: Mutex<HashMap<TenantId, Arc<TenantLock>>>,
    /// The key of the history hashes, once read or made.
    pub(crate) secret: OnceLock<stored::DatabaseSecret>,
    /// Each tenant's share of the recent writes: the storage slows the
    /// tenants causing pressure, not all of them alike.
    shares: Shares,
}

/// A tenant's write lock, typed writes first. Bulk writes — import chunks —
/// line up behind a gate, one at a time, and the one at the front steps
/// aside while a typed write waits: a chunk holds the lock for tens of
/// milliseconds, and a storefront write must wait for at most the one
/// under way, not for every chunk queued behind it.
#[derive(Default)]
struct TenantLock {
    counters: Mutex<Counters>,
    normal_waiting: AtomicU64,
    bulk_gate: Mutex<()>,
    /// The tenant's writes between the log and their answer (#136).
    pipeline: Pipeline,
}

impl TenantLock {
    fn lock(&self, priority: Priority) -> MutexGuard<'_, Counters> {
        match priority {
            Priority::Normal => {
                self.normal_waiting.fetch_add(1, AtomicOrdering::SeqCst);
                let counters = lock(&self.counters);
                self.normal_waiting.fetch_sub(1, AtomicOrdering::SeqCst);
                counters
            }
            Priority::Bulk => {
                let _gate = lock(&self.bulk_gate);
                while self.normal_waiting.load(AtomicOrdering::SeqCst) > 0 {
                    std::thread::sleep(Duration::from_micros(50));
                }
                lock(&self.counters)
            }
        }
    }
}

/// Hears of every write to a tenant's data, to keep what is derived from it
/// — materialized answers — in step.
///
/// It is called after the write's batch is durable and before the write
/// returns: in write order, one at a time per tenant, and never for a write
/// that failed. The tenant's write lock is no longer held by then (#136):
/// the next write may be under way, but not yet durable. It hears of every write,
/// including those that changed nothing an answer shows, so the versions it
/// sees are every version the tenant's data went through.
pub trait Observer: Send + Sync {
    /// The write at `version` to `tenant` changed `changed`.
    fn written(&self, tenant: TenantId, changed: &BTreeSet<Tag>, version: Version);
}

/// Where the catalog gets the time: only to expire idempotency keys.
pub trait Clock: Send + Sync {
    /// The current time.
    fn now(&self) -> SystemTime;
}

/// The operating system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// The next id of each record type in one space, as far as known. Missing
/// entries are read from storage on first use.
#[derive(Default)]
pub(crate) struct Counters(HashMap<RecordType, u64>);

impl<S: Storage> Catalog<S> {
    /// A catalog over `storage`, on the system clock.
    pub fn new(storage: S) -> Catalog<S> {
        Catalog::with_clock(storage, SystemClock)
    }

    /// A catalog over `storage` that tells time by `clock`: tests use it to
    /// expire idempotency keys without waiting.
    pub fn with_clock(storage: S, clock: impl Clock + 'static) -> Catalog<S> {
        Catalog {
            storage,
            clock: Box::new(clock),
            observer: None,
            system: Mutex::new(Counters::default()),
            tenants: Mutex::new(HashMap::new()),
            secret: OnceLock::new(),
            shares: Shares::default(),
        }
    }

    /// Now, in whole seconds since the Unix epoch; 0 for a clock set before
    /// it.
    pub(crate) fn now(&self) -> u64 {
        self.clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    }

    /// Makes `observer` hear of every write to a tenant from now on,
    /// replacing any earlier one.
    pub fn set_observer(&mut self, observer: Arc<dyn Observer>) {
        self.observer = Some(observer);
    }

    /// The storage underneath.
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// A reader of one tenant's catalog at one point in time: every read
    /// through it sees the same snapshot, so reads that span records never
    /// mix two states of the catalog.
    pub fn read(&self, tenant: TenantId) -> Result<Reader<S::Snapshot>> {
        Ok(Reader {
            view: self.view(tenant)?,
        })
    }

    /// A consistent view of `space` for one read.
    pub(crate) fn view(&self, space: impl Into<Space>) -> Result<View<S::Snapshot>> {
        Ok(View {
            space: space.into(),
            snapshot: self.storage.snapshot()?,
            pending: BTreeMap::new(),
        })
    }

    /// Runs `op` under the write lock of `space` and applies what it wrote
    /// as one batch. Nothing is written if `op` fails.
    pub(crate) fn write<T>(
        &self,
        space: impl Into<Space>,
        op: impl FnOnce(&mut Tx<'_, Overlay<S::Snapshot>>) -> Result<T>,
    ) -> Result<T> {
        self.write_versioned(space, op)
            .map(|written| written.result)
    }

    /// [`Catalog::write`], also returning the sequence number at which the
    /// write is visible — its batch's, or the latest one if it wrote
    /// nothing — and, for a tenant, the tags of what it changed, which the
    /// observer hears of before this returns.
    pub(crate) fn write_versioned<T>(
        &self,
        space: impl Into<Space>,
        op: impl FnOnce(&mut Tx<'_, Overlay<S::Snapshot>>) -> Result<T>,
    ) -> Result<Written<T>> {
        self.write_versioned_with(space, Priority::Normal, op)
    }

    /// [`Catalog::write_versioned`], at `priority`: the storage slows bulk
    /// writes down first when it falls behind.
    ///
    /// A pending write whose value is already stored — a put of the same
    /// bytes, a deletion of a missing key — is left out of the batch: it
    /// changes nothing, so neither the closure nor the storage needs it.
    /// A re-sync that sends a mostly unchanged catalog writes only what
    /// changed.
    pub(crate) fn write_versioned_with<T>(
        &self,
        space: impl Into<Space>,
        priority: Priority,
        op: impl FnOnce(&mut Tx<'_, Overlay<S::Snapshot>>) -> Result<T>,
    ) -> Result<Written<T>> {
        let space = space.into();
        // Held back here, before the tenant's lock, when the storage is
        // behind: a held write then holds up no other write to the tenant.
        // In proportion to the tenant's share of the recent writes, so the
        // tenants causing the pressure wait, not the others (#88).
        let share = match space {
            Space::Tenant(tenant) => self.shares.share(tenant),
            Space::System => 1.0,
        };
        self.storage.admit_share(priority, share)?;
        let lock = match space {
            Space::System => None,
            Space::Tenant(tenant) => {
                Some(Arc::clone(lock(&self.tenants).entry(tenant).or_default()))
            }
        };
        let mut counters = match &lock {
            Some(lock) => lock.lock(priority),
            None => self::lock(&self.system),
        };
        let pipeline = lock.as_ref().map(|lock| &lock.pipeline);
        // What is in flight is read first, then the snapshot: a batch that
        // leaves the list in between is in the snapshot already.
        let (snapshot, after, ahead_turn) = match pipeline {
            Some(pipeline) => {
                if priority == Priority::Bulk {
                    // Logged at once, not through the queue: after every
                    // write in flight, and reading none.
                    pipeline.drain();
                }
                pipeline.ahead().over(self.storage.snapshot()?)
            }
            None => (Overlay::plain(self.storage.snapshot()?), None, None),
        };
        let mut tx = Tx {
            view: View {
                space,
                snapshot,
                pending: BTreeMap::new(),
            },
            counters: &mut counters,
            allocated: HashMap::new(),
        };
        let result = op(&mut tx)?;
        if let Space::Tenant(_) = space {
            index::update(&mut tx)?;
        }
        let changed = match space {
            Space::Tenant(_) => tags::changed(&tx.view)?,
            Space::System => BTreeSet::new(),
        };
        let mut batch = WriteBatch::new();
        let mut changes = Changes::new();
        for (key, value) in std::mem::take(&mut tx.view.pending) {
            if tx.view.snapshot.get(&key)? == value {
                continue;
            }
            let key = Bytes::from(key);
            match &value {
                Some(value) => batch.put(key.clone(), value.clone())?,
                None => batch.delete(key.clone())?,
            };
            changes.insert(key, value);
        }
        // A tenant's write that changes something takes the tenant's next
        // version, in its batch; one that changes nothing is answered with
        // the current one, which shows everything it asked for.
        let version = match space {
            Space::Tenant(_) if !batch.is_empty() => {
                Version(tx.allocate(RecordType::WriteVersion)?)
            }
            Space::Tenant(_) => Version(tx.allocated_so_far(RecordType::WriteVersion)?),
            Space::System => Version(0),
        };
        let Tx { allocated, .. } = tx;
        for (&record, &next) in &allocated {
            let key = Bytes::from(layout::id_counter(space, record));
            let value = Bytes::from(stored::Counter { next }.encode_to_vec());
            batch.put(key.clone(), value.clone())?;
            changes.insert(key, Some(value));
        }
        let bytes = batch.encoded_len();
        let Some(pipeline) = pipeline else {
            // The system space: its lock is held through the sync.
            self.storage.write_admitted(batch, priority)?;
            counters.0.extend(allocated);
            return Ok(Written {
                result,
                version,
                changed,
            });
        };
        // In line under the tenant's lock, so the log keeps the tenant's
        // order; then the lock goes, and the sync is waited for without it.
        let mut turn = pipeline.take_turn(ahead_turn);
        let pending =
            (!batch.is_empty()).then(|| self.storage.submit(batch, priority, after.as_ref()));
        if let Some(link) = pending.as_ref().and_then(|pending| pending.link()) {
            turn.in_flight(changes, link);
        }
        // The counters now, for the next write: if this one fails, the ids
        // it took are skipped, never reused.
        counters.0.extend(allocated);
        drop(counters);
        let logged = pending.map(storage::Pending::wait).transpose();
        let stands = turn.settle(logged.is_ok());
        logged?;
        if !stands {
            return Err(Error::Storage(storage::Error::Io(std::io::Error::other(
                "an earlier write this one read from failed",
            ))));
        }
        if let Space::Tenant(tenant) = space {
            self.shares.wrote(tenant, bytes);
            if let Some(observer) = &self.observer {
                observer.written(tenant, &changed, version);
            }
        }
        drop(turn);
        Ok(Written {
            result,
            version,
            changed,
        })
    }
}

/// A write's result, where it is visible, and what it changed.
pub(crate) struct Written<T> {
    pub(crate) result: T,
    /// For a tenant, the version the write is visible at.
    pub(crate) version: Version,
    pub(crate) changed: BTreeSet<Tag>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under the lock leaves nothing half-applied: counters change
    // only after a write succeeds, and the batch is atomic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads one tenant's catalog from one snapshot. Made by [`Catalog::read`].
///
/// Hold it only for the reads of one answer: a snapshot keeps the versions
/// it sees alive in the storage.
pub struct Reader<Sn> {
    pub(crate) view: View<Sn>,
}

impl<Sn: Snapshot> Reader<Sn> {
    /// The tenant it reads.
    pub fn tenant(&self) -> TenantId {
        self.view.tenant()
    }

    /// The version it reads at: it sees every write acknowledged with this
    /// version or an earlier one. The tenant's count of writes as its
    /// snapshot holds it, written in each write's own batch.
    pub fn version(&self) -> Result<Version> {
        let counter = self.view.get::<stored::Counter>(&layout::id_counter(
            self.view.tenant(),
            RecordType::WriteVersion,
        ))?;
        Ok(Version(counter.map_or(0, |c| c.next.saturating_sub(1))))
    }

    /// Whether it sees the writes acknowledged with `version`, of the same
    /// tenant.
    pub fn sees(&self, version: Version) -> Result<bool> {
        Ok(version <= self.version()?)
    }
}

/// One consistent snapshot of one space, seen through the writes of the
/// write in progress, if any.
///
/// A read-only view has no pending writes. In a [`Tx`], every read sees the
/// state as the write has changed it so far, so an operation can read what
/// an earlier one in the same request created.
pub(crate) struct View<Sn> {
    space: Space,
    snapshot: Sn,
    /// Writes not yet applied: a value to put, or `None` to delete.
    pending: BTreeMap<Vec<u8>, Option<Bytes>>,
}

impl<Sn: Snapshot> View<Sn> {
    /// The tenant this view reads. Panics for the system space, which only
    /// the tenant table lives in.
    pub(crate) fn tenant(&self) -> TenantId {
        match self.space {
            Space::Tenant(tenant) => tenant,
            Space::System => unreachable!("catalog records live in tenant spaces"),
        }
    }

    pub(crate) fn raw(&self, key: &[u8]) -> Result<Option<Bytes>> {
        match self.pending.get(key) {
            Some(pending) => Ok(pending.clone()),
            None => Ok(self.snapshot.get(key)?),
        }
    }

    /// The writes not yet applied, in key order: a value to put, or `None`
    /// to delete.
    pub(crate) fn pending(&self) -> impl Iterator<Item = (&[u8], Option<&Bytes>)> {
        self.pending
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_ref()))
    }

    /// The value of `key` before the pending writes.
    pub(crate) fn before(&self, key: &[u8]) -> Result<Option<Bytes>> {
        Ok(self.snapshot.get(key)?)
    }

    /// Every pair in `range` before the pending writes, in key order.
    pub(crate) fn scan_before(&self, range: &KeyRange) -> Result<Vec<(Bytes, Bytes)>> {
        self.snapshot
            .scan(range, Direction::Forward)
            .map(|pair| pair.map_err(Error::from))
            .collect()
    }

    pub(crate) fn get<M: Message + Default>(&self, key: &[u8]) -> Result<Option<M>> {
        self.raw(key)?
            .map(|value| stored::decode(&value))
            .transpose()
    }

    pub(crate) fn exists(&self, key: &[u8]) -> Result<bool> {
        Ok(self.raw(key)?.is_some())
    }

    /// Every pair in `range`, in key order.
    pub(crate) fn scan(&self, range: &KeyRange) -> Result<Vec<(Bytes, Bytes)>> {
        self.scan_limit(range, usize::MAX)
    }

    /// At most `limit` pairs in `range`, in key order: the snapshot's pairs
    /// merged with the pending writes, which win over the snapshot for the
    /// same key and hide it when they delete it.
    pub(crate) fn scan_limit(&self, range: &KeyRange, limit: usize) -> Result<Vec<(Bytes, Bytes)>> {
        let mut found = Vec::new();
        if range.is_empty() {
            return Ok(found);
        }
        let mut stored = self.snapshot.scan(range, Direction::Forward).peekable();
        let mut pending = self
            .pending
            .range::<[u8], _>((as_slice(range.start()), as_slice(range.end())))
            .peekable();
        while found.len() < limit {
            if let Some(Err(_)) = stored.peek() {
                let error = stored
                    .next()
                    .and_then(|pair| pair.err())
                    .expect("peeked an error");
                return Err(error.into());
            }
            let order = match (stored.peek(), pending.peek()) {
                (None, None) => break,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(Ok((stored, _))), Some((pending, _))) => {
                    stored.as_ref().cmp(pending.as_slice())
                }
                (Some(Err(_)), _) => unreachable!("handled above"),
            };
            if order != Ordering::Greater {
                let pair = stored.next().expect("peeked").expect("peeked a pair");
                if order == Ordering::Less {
                    found.push(pair);
                    continue;
                }
            }
            let (key, value) = pending.next().expect("peeked");
            if let Some(value) = value {
                found.push((Bytes::copy_from_slice(key), value.clone()));
            }
        }
        Ok(found)
    }

    pub(crate) fn is_empty(&self, range: &KeyRange) -> Result<bool> {
        Ok(self.scan_limit(range, 1)?.is_empty())
    }
}

fn as_slice(bound: &Bound<Bytes>) -> Bound<&[u8]> {
    match bound {
        Bound::Included(key) => Bound::Included(key.as_ref()),
        Bound::Excluded(key) => Bound::Excluded(key.as_ref()),
        Bound::Unbounded => Bound::Unbounded,
    }
}

/// A write in progress: a view that sees its own writes, and the ids it
/// allocated. Its writes become one batch when the operation succeeds.
pub(crate) struct Tx<'a, Sn> {
    pub(crate) view: View<Sn>,
    counters: &'a mut Counters,
    /// The next id of each record type this write allocated from.
    allocated: HashMap<RecordType, u64>,
}

impl<Sn: Snapshot> Tx<'_, Sn> {
    pub(crate) fn put(&mut self, key: Vec<u8>, value: &impl Message) -> Result<()> {
        self.view
            .pending
            .insert(key, Some(value.encode_to_vec().into()));
        Ok(())
    }

    /// Puts a value that is not a message: a posting block.
    pub(crate) fn put_bytes(&mut self, key: Vec<u8>, value: Bytes) {
        self.view.pending.insert(key, Some(value));
    }

    /// Puts a key whose value is empty: an index entry that is all key.
    pub(crate) fn put_empty(&mut self, key: Vec<u8>) -> Result<()> {
        self.view.pending.insert(key, Some(Bytes::new()));
        Ok(())
    }

    pub(crate) fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        self.view.pending.insert(key, None);
        Ok(())
    }

    /// The next id of `record` in this space, from 1. The counter is written
    /// in the same batch as the record, and ids are never reused, even after
    /// the record is deleted.
    /// The last id of `record` allocated, by this write or before it; 0
    /// if none.
    pub(crate) fn allocated_so_far(&self, record: RecordType) -> Result<u64> {
        Ok(self.next(record)? - 1)
    }

    pub(crate) fn allocate(&mut self, record: RecordType) -> Result<u64> {
        let next = self.next(record)?;
        let after = next
            .checked_add(1)
            .ok_or_else(|| Error::Invalid(format!("{record:?} ids exhausted")))?;
        self.allocated.insert(record, after);
        Ok(next)
    }

    /// The next id of `record`: as this write left it, as the space's
    /// counters remember it, or as stored.
    fn next(&self, record: RecordType) -> Result<u64> {
        Ok(match self.allocated.get(&record) {
            Some(&next) => next,
            None => match self.counters.0.get(&record) {
                Some(&next) => next,
                None => self
                    .view
                    .get::<stored::Counter>(&layout::id_counter(self.view.space, record))?
                    .map_or(1, |counter| counter.next),
            },
        })
    }
}

/// Checks an external id or a name against the length limit.
pub(crate) fn check_name(what: &str, name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(Error::Invalid(format!(
            "{what} must be 1 to {MAX_NAME_LEN} bytes, got {}",
            name.len()
        )));
    }
    Ok(())
}
