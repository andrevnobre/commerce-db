//! The catalog handle, its write locks, and id allocation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use keys::{Space, TenantId};
use prost::Message;
use storage::{Bytes, Direction, KeyRange, Snapshot, Storage, WriteBatch};

use crate::model::MAX_NAME_LEN;
use crate::record::RecordType;
use crate::{Error, Result, layout, stored};

/// The commerce data model over a [`Storage`].
///
/// Reads take a fresh snapshot each and need no lock. Writes take their
/// tenant's write lock, read what they need from a snapshot taken under it,
/// and apply one atomic batch, so a write never acts on a state that another
/// write to the same tenant has changed. Tenants never wait for each other.
///
/// The storage must be used only through one `Catalog`: the locks and the
/// cached id counters live here.
pub struct Catalog<S> {
    storage: S,
    /// The system space's write lock and counters.
    system: Mutex<Counters>,
    /// Each tenant's write lock and counters, created on first write.
    tenants: Mutex<HashMap<TenantId, Arc<Mutex<Counters>>>>,
}

/// The next id of each record type in one space, as far as known. Missing
/// entries are read from storage on first use.
#[derive(Default)]
pub(crate) struct Counters(HashMap<RecordType, u64>);

impl<S: Storage> Catalog<S> {
    /// A catalog over `storage`.
    pub fn new(storage: S) -> Catalog<S> {
        Catalog {
            storage,
            system: Mutex::new(Counters::default()),
            tenants: Mutex::new(HashMap::new()),
        }
    }

    /// The storage underneath.
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// Creates a tenant and returns its id. Ids are never reused.
    pub fn create_tenant(&self, name: &str) -> Result<TenantId> {
        check_name("tenant name", name)?;
        self.write(Space::System, |tx| {
            if tx.view.exists(&layout::tenant_by_name(name))? {
                return Err(Error::AlreadyExists(format!("tenant {name:?}")));
            }
            let id =
                TenantId::new(tx.allocate(RecordType::Tenant)?).expect("ids are allocated from 1");
            tx.put(
                layout::tenant(id),
                &stored::Name {
                    name: name.to_owned(),
                },
            )?;
            tx.put(
                layout::tenant_by_name(name),
                &stored::IdRef { id: id.get() },
            )?;
            Ok(id)
        })
    }

    /// The id of the tenant named `name`.
    pub fn tenant(&self, name: &str) -> Result<Option<TenantId>> {
        let view = self.view(Space::System)?;
        let Some(found) = view.get::<stored::IdRef>(&layout::tenant_by_name(name))? else {
            return Ok(None);
        };
        TenantId::new(found.id)
            .map(Some)
            .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has id 0")))
    }

    /// A consistent view of `space` for one read.
    pub(crate) fn view(&self, space: impl Into<Space>) -> Result<View<S::Snapshot>> {
        Ok(View {
            space: space.into(),
            snapshot: self.storage.snapshot()?,
        })
    }

    /// Runs `op` under the write lock of `space` and applies what it wrote
    /// as one batch. Nothing is written if `op` fails.
    pub(crate) fn write<T>(
        &self,
        space: impl Into<Space>,
        op: impl FnOnce(&mut Tx<'_, S::Snapshot>) -> Result<T>,
    ) -> Result<T> {
        let space = space.into();
        let lock = match space {
            Space::System => None,
            Space::Tenant(tenant) => {
                Some(Arc::clone(lock(&self.tenants).entry(tenant).or_default()))
            }
        };
        let mut counters = match &lock {
            Some(lock) => self::lock(lock),
            None => self::lock(&self.system),
        };
        let mut tx = Tx {
            view: View {
                space,
                snapshot: self.storage.snapshot()?,
            },
            batch: WriteBatch::new(),
            counters: &mut counters,
            allocated: HashMap::new(),
        };
        let result = op(&mut tx)?;
        let Tx {
            mut batch,
            allocated,
            ..
        } = tx;
        for (&record, &next) in &allocated {
            batch.put(
                layout::id_counter(space, record),
                stored::Counter { next }.encode_to_vec(),
            )?;
        }
        self.storage.write(batch)?;
        counters.0.extend(allocated);
        Ok(result)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under the lock leaves nothing half-applied: counters change
    // only after a write succeeds, and the batch is atomic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One consistent snapshot of one space.
pub(crate) struct View<Sn> {
    space: Space,
    snapshot: Sn,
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

    pub(crate) fn get<M: Message + Default>(&self, key: &[u8]) -> Result<Option<M>> {
        self.snapshot
            .get(key)?
            .map(|value| stored::decode(&value))
            .transpose()
    }

    pub(crate) fn exists(&self, key: &[u8]) -> Result<bool> {
        Ok(self.snapshot.get(key)?.is_some())
    }

    /// Every pair in `range`, in key order.
    pub(crate) fn scan(&self, range: &KeyRange) -> Result<Vec<(Bytes, Bytes)>> {
        self.snapshot
            .scan(range, Direction::Forward)
            .map(|pair| pair.map_err(Error::from))
            .collect()
    }

    /// At most `limit` pairs in `range`, in key order.
    pub(crate) fn scan_limit(&self, range: &KeyRange, limit: usize) -> Result<Vec<(Bytes, Bytes)>> {
        self.snapshot
            .scan(range, Direction::Forward)
            .take(limit)
            .map(|pair| pair.map_err(Error::from))
            .collect()
    }

    pub(crate) fn is_empty(&self, range: &KeyRange) -> Result<bool> {
        Ok(self.scan_limit(range, 1)?.is_empty())
    }
}

/// A write in progress: what it reads, and the batch it builds.
///
/// Reads see the state before the write, never the write's own puts, so an
/// operation reads everything it needs before it starts writing.
pub(crate) struct Tx<'a, Sn> {
    pub(crate) view: View<Sn>,
    batch: WriteBatch,
    counters: &'a mut Counters,
    /// The next id of each record type this write allocated from.
    allocated: HashMap<RecordType, u64>,
}

impl<Sn: Snapshot> Tx<'_, Sn> {
    pub(crate) fn put(&mut self, key: Vec<u8>, value: &impl Message) -> Result<()> {
        self.batch.put(key, value.encode_to_vec())?;
        Ok(())
    }

    /// Puts a key whose value is empty: an index entry that is all key.
    pub(crate) fn put_empty(&mut self, key: Vec<u8>) -> Result<()> {
        self.batch.put(key, Bytes::new())?;
        Ok(())
    }

    pub(crate) fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        self.batch.delete(key)?;
        Ok(())
    }

    /// The next id of `record` in this space, from 1. The counter is written
    /// in the same batch as the record, and ids are never reused, even after
    /// the record is deleted.
    pub(crate) fn allocate(&mut self, record: RecordType) -> Result<u64> {
        let next = match self.allocated.get(&record) {
            Some(&next) => next,
            None => match self.counters.0.get(&record) {
                Some(&next) => next,
                None => self
                    .view
                    .get::<stored::Counter>(&layout::id_counter(self.view.space, record))?
                    .map_or(1, |counter| counter.next),
            },
        };
        let after = next
            .checked_add(1)
            .ok_or_else(|| Error::Invalid(format!("{record:?} ids exhausted")))?;
        self.allocated.insert(record, after);
        Ok(next)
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
