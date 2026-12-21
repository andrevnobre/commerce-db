//! The storage layer: ordered, durable key-value storage.
//!
//! Everything above this crate — shapes, indexes, the invalidation closure —
//! talks to storage only through the [`Storage`] and [`Snapshot`] traits, so
//! the implementation can change underneath without the layers above
//! noticing. It started as a write-ahead log with an ordered in-memory index
//! ([`LogStorage`]) and grows into an LSM in steps ([`LsmStorage`]).
//! [`MemoryStorage`] is the reference model the durable implementations are
//! tested against. See `docs/design.md` §13 and `docs/roadmap.md` M0 and M3.
//!
//! # The contract
//!
//! - **Keys and values are bytes.** Keys are ordered lexicographically, byte
//!   by byte. Encoding structured keys so that byte order matches logical
//!   order is the caller's job. Keys must be non-empty and at most
//!   [`MAX_KEY_LEN`] bytes; values at most [`MAX_VALUE_LEN`].
//! - **Writes are atomic batches.** A [`WriteBatch`] is applied entirely or
//!   not at all, and is assigned the next [`SeqNo`]. A batch is at most
//!   [`MAX_BATCH_LEN`] bytes, measured as it is encoded in the log.
//! - **A write that returned is durable.** Once [`Storage::write`] returns
//!   `Ok`, the batch survives a crash.
//! - **Reads go through snapshots.** A [`Snapshot`] sees exactly the batches
//!   with a sequence number up to its own, however many writes arrive while
//!   it is in use.
//! - **Shared access.** Every method takes `&self`; one writer proceeds at a
//!   time, and readers proceed concurrently with it and with each other.
//! - **Synchronous.** Calls block until done. Async callers run them on a
//!   blocking thread pool.
//! - **A failed sync is fatal.** If the storage cannot confirm that data
//!   reached disk, it stops accepting writes and reports [`Error::Failed`]
//!   until recovered from the log.

mod batch;
mod error;
mod fault;
mod log_storage;
mod lsm;
mod memory;
mod pending;
mod range;
mod seq;
pub mod table;
pub mod vfs;
pub mod wal;

pub use batch::{Op, WriteBatch};
pub use bytes::Bytes;
pub use error::{Error, Result};
pub use log_storage::{LogSnapshot, LogStorage, SegmentStats};
pub use lsm::{
    AfterTick, BackupSchedule, BackupStats, LsmOptions, LsmSnapshot, LsmStats, LsmStorage,
    StallStats, Thresholds,
};
pub use memory::{MemorySnapshot, MemoryStorage};
pub use pending::{Link, Pending};
pub use range::{Direction, KeyRange};
pub use seq::SeqNo;
pub use vfs::{Dir, FileSystem, RealFs, SimFs};

/// Largest accepted key, in bytes.
pub const MAX_KEY_LEN: usize = 16 * 1024;

/// Largest accepted value, in bytes.
pub const MAX_VALUE_LEN: usize = 16 * 1024 * 1024;

/// Largest accepted batch, in bytes, measured as it is encoded in the
/// write-ahead log: 12 bytes, plus for each operation 5 bytes and its key,
/// plus 8 bytes and the value for a put.
///
/// One batch is one log record, which is what makes a batch atomic across a
/// crash; the limit keeps records small enough to build in memory. Bulk
/// loads go through their own path rather than through huge batches.
pub const MAX_BATCH_LEN: usize = 64 * 1024 * 1024;

/// Ordered, durable key-value storage.
///
/// See the [crate documentation](crate) for the guarantees every
/// implementation provides.
pub trait Storage: Send + Sync {
    /// A consistent view of the storage as of one sequence number.
    type Snapshot: Snapshot;

    /// Applies `batch` atomically and returns its sequence number.
    ///
    /// Returns only once the batch is durable. An empty batch changes nothing
    /// and returns the latest sequence number without allocating a new one.
    fn write(&self, batch: WriteBatch) -> Result<SeqNo>;

    /// [`write`](Storage::write), saying who is writing. When background
    /// work falls behind, an implementation may slow writes down, and
    /// [`Priority::Bulk`] ones first. The default ignores the priority.
    fn write_with(&self, batch: WriteBatch, priority: Priority) -> Result<SeqNo> {
        let _ = priority;
        self.write(batch)
    }

    /// Holds the caller back, as a write of `priority` would be held, until
    /// the storage would take one — or fails with [`Error::Busy`] after its
    /// limit. A caller that must hold a lock of its own while it writes
    /// calls this first, so that it does not wait holding that lock. A
    /// write after it may still be held, if the storage fell behind in
    /// between. The default holds nothing.
    fn admit(&self, priority: Priority) -> Result<()> {
        let _ = priority;
        Ok(())
    }

    /// [`admit`](Storage::admit), for a writer whose share of the recent
    /// writes is `share`, from 0 to 1: a storage that slows writes down
    /// slows this one in proportion, so the writers causing the pressure
    /// wait and the others barely do. A stop holds every writer alike. The
    /// default ignores the share.
    fn admit_share(&self, priority: Priority, share: f64) -> Result<()> {
        let _ = share;
        self.admit(priority)
    }

    /// [`write_with`](Storage::write_with), for a caller that has just
    /// called [`admit_share`](Storage::admit_share): it is not slowed down
    /// again, though a storage that has fallen behind since still holds
    /// it. The default is `write_with`.
    fn write_admitted(&self, batch: WriteBatch, priority: Priority) -> Result<SeqNo> {
        self.write_with(batch, priority)
    }

    /// [`write_admitted`](Storage::write_admitted), split in two: puts
    /// `batch` in line for the log and returns, and [`Pending::wait`]
    /// returns once it is durable. Writes are logged in the order they were
    /// submitted, so a caller that submits under a lock of its own can
    /// release the lock before the sync and keep its order.
    ///
    /// With `after`, the write of an earlier [`Pending::link`], the batch is
    /// logged only if that write is: if it fails, this one fails the same
    /// way without being written. A caller whose batch was built from an
    /// earlier batch not yet durable names that batch here, so that no
    /// write is durable on top of one that was lost.
    ///
    /// A storage may commit at once, and return a write already over (not
    /// [`in_line`](Pending::in_line)). The default does: it writes and
    /// returns its result, and never makes a link, so `after` is always
    /// `None` for it.
    fn submit(&self, batch: WriteBatch, priority: Priority, after: Option<&Link>) -> Pending {
        let _ = after;
        Pending::done(self.write_admitted(batch, priority))
    }

    /// Takes a snapshot of everything written so far.
    fn snapshot(&self) -> Result<Self::Snapshot>;

    /// Writes a single key. Shorthand for a batch of one.
    fn put(&self, key: impl Into<Bytes>, value: impl Into<Bytes>) -> Result<SeqNo> {
        let mut batch = WriteBatch::new();
        batch.put(key, value)?;
        self.write(batch)
    }

    /// Deletes a single key. Shorthand for a batch of one.
    fn delete(&self, key: impl Into<Bytes>) -> Result<SeqNo> {
        let mut batch = WriteBatch::new();
        batch.delete(key)?;
        self.write(batch)
    }

    /// Reads a single key from a fresh snapshot.
    fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        self.snapshot()?.get(key)
    }

    /// About how many bytes the keys in `range` take: what a quota on
    /// stored bytes counts. An implementation may count what it really
    /// keeps — older versions not yet removed, its own encoding — and may
    /// be off by its unit of storage at each end of the range; it must not
    /// read the data to answer. The default reads it: the keys and values
    /// of a fresh snapshot, exactly.
    fn approximate_size(&self, range: &KeyRange) -> Result<u64> {
        let snapshot = self.snapshot()?;
        let mut size = 0u64;
        for entry in snapshot.scan(range, Direction::Forward) {
            let (key, value) = entry?;
            size += (key.len() + value.len()) as u64;
        }
        Ok(size)
    }
}

/// Who a write is for, so that a storage under pressure knows whom to slow
/// down first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Priority {
    /// A typed write: a price, a stock change, a sale. Slowed down last.
    #[default]
    Normal,
    /// A bulk load, large and patient: an import or a re-sync. Slowed down
    /// first.
    Bulk,
}

/// A read-only view of the storage as of one sequence number.
///
/// Every read through the same snapshot sees the same state. Holding a
/// snapshot keeps the versions it can see alive, so snapshots should not be
/// held longer than the reads they serve.
pub trait Snapshot: Send + Sync {
    /// The sequence number this snapshot reads at.
    fn seq(&self) -> SeqNo;

    /// Reads one key. A missing key is `Ok(None)`, not an error.
    fn get(&self, key: &[u8]) -> Result<Option<Bytes>>;

    /// Iterates the live key-value pairs inside `range`, in key order or in
    /// reverse.
    fn scan(
        &self,
        range: &KeyRange,
        direction: Direction,
    ) -> impl Iterator<Item = Result<(Bytes, Bytes)>> + '_;
}

/// Checks a key against the contract's limits.
pub(crate) fn validate_key(key: &[u8]) -> Result<()> {
    if key.is_empty() {
        return Err(Error::InvalidInput("key must not be empty".into()));
    }
    if key.len() > MAX_KEY_LEN {
        return Err(Error::InvalidInput(format!(
            "key is {} bytes, limit is {MAX_KEY_LEN}",
            key.len()
        )));
    }
    Ok(())
}

/// Checks a value against the contract's limits.
pub(crate) fn validate_value(value: &[u8]) -> Result<()> {
    if value.len() > MAX_VALUE_LEN {
        return Err(Error::InvalidInput(format!(
            "value is {} bytes, limit is {MAX_VALUE_LEN}",
            value.len()
        )));
    }
    Ok(())
}
