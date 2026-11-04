//! The first durable implementation of the storage contract: the write-ahead
//! log holds the values, and an ordered index in memory says where each one
//! is.
//!
//! This is the shape of Bitcask, with an ordered index instead of a hash so
//! that range scans work. Every key must fit in memory; values stay on disk
//! and are read with positioned I/O, which the operating system's page cache
//! serves from memory when they are hot.
//!
//! # Locking
//!
//! A write appends to the log and waits for the sync while holding only the
//! writer lock. Only then does it take the index lock, for the microseconds
//! it takes to insert the new versions, so reads never wait for a sync, and
//! nothing reaches the index before it is durable. Reads hold the index lock
//! only to find a value's location, and read the disk after releasing it.
//! When both locks are needed, the index lock is taken first.
//!
//! # Versions
//!
//! The index keeps, for each key, only the versions a live snapshot can
//! still see. Snapshots register their sequence number while they exist; the
//! oldest one is the horizon below which a write prunes the versions of the
//! keys it touches. The values of pruned versions stay in the log until it
//! is rewritten.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bytes::Bytes;

use crate::wal::{self, ValueLocation, Wal};
use crate::{Direction, Error, KeyRange, Op, Result, SeqNo, Snapshot, Storage, WriteBatch};

/// How many keys a scan copies out of the index each time it takes the
/// lock.
const SCAN_CHUNK: usize = 256;

/// One write to a key: where its value is, or `None` for a deletion.
type Version = (SeqNo, Option<ValueLocation>);

/// Storage kept in a write-ahead log, with an ordered index of every key in
/// memory.
#[derive(Debug)]
pub struct LogStorage {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    writer: Mutex<Wal>,
    index: RwLock<Index>,
    /// Live snapshots: how many are open at each sequence number.
    snapshots: Mutex<BTreeMap<SeqNo, usize>>,
}

#[derive(Debug, Default)]
struct Index {
    keys: BTreeMap<Bytes, Vec<Version>>,
    /// The latest batch whose versions are all in `keys`.
    last_seq: SeqNo,
    /// A read handle on every segment a version points into.
    segments: BTreeMap<SeqNo, Arc<File>>,
}

impl Index {
    /// Adds the versions batch `seq` wrote, pruning what no reader at
    /// `horizon` or later can see.
    ///
    /// Fallible only while opening a new segment, which happens before
    /// anything changes, so on error the index is as it was.
    fn apply(
        &mut self,
        dir: &Path,
        seq: SeqNo,
        ops: &[Op],
        locations: Vec<Option<ValueLocation>>,
        horizon: SeqNo,
    ) -> Result<()> {
        for location in locations.iter().flatten() {
            if let Entry::Vacant(entry) = self.segments.entry(location.segment) {
                let file = File::open(wal::segment_path(dir, location.segment))?;
                entry.insert(Arc::new(file));
            }
        }
        for (op, location) in ops.iter().zip(locations) {
            let versions = self.keys.entry(op.key().clone()).or_default();
            versions.push((seq, location));
            prune(versions, horizon);
            if versions.is_empty() {
                self.keys.remove(op.key());
            }
        }
        self.last_seq = seq;
        Ok(())
    }

    /// The location of the value a snapshot at `seq` sees for `versions`,
    /// with a handle on its segment.
    fn locate(
        &self,
        versions: &[Version],
        seq: SeqNo,
    ) -> Result<Option<(ValueLocation, Arc<File>)>> {
        let Some(location) = visible(versions, seq) else {
            return Ok(None);
        };
        let segment = self.segments.get(&location.segment).ok_or_else(|| {
            Error::Failed(format!(
                "index points into unknown segment {}",
                location.segment
            ))
        })?;
        Ok(Some((*location, Arc::clone(segment))))
    }
}

/// The location a snapshot at `seq` sees: the latest version at or before
/// it. Within one batch the same key can appear more than once with the same
/// sequence number; the last one pushed wins, as batch order says.
fn visible(versions: &[Version], seq: SeqNo) -> Option<&ValueLocation> {
    versions
        .iter()
        .rev()
        .find(|(version_seq, _)| *version_seq <= seq)
        .and_then(|(_, location)| location.as_ref())
}

/// Drops the versions no snapshot at `horizon` or later can see: everything
/// before the latest version at or before the horizon, and that version too
/// if it is a deletion, since seeing a deletion is the same as seeing no
/// version at all.
fn prune(versions: &mut Vec<Version>, horizon: SeqNo) {
    if let Some(latest) = versions.iter().rposition(|(seq, _)| *seq <= horizon) {
        let keep_from = if versions[latest].1.is_none() {
            latest + 1
        } else {
            latest
        };
        versions.drain(..keep_from);
    }
}

fn poisoned<T>(_: PoisonError<T>) -> Error {
    Error::Failed("a thread panicked while holding a storage lock".into())
}

impl Shared {
    fn read_index(&self) -> Result<RwLockReadGuard<'_, Index>> {
        self.index.read().map_err(poisoned)
    }

    fn write_index(&self) -> Result<RwLockWriteGuard<'_, Index>> {
        self.index.write().map_err(poisoned)
    }

    fn snapshots(&self) -> Result<MutexGuard<'_, BTreeMap<SeqNo, usize>>> {
        self.snapshots.lock().map_err(poisoned)
    }
}

impl LogStorage {
    /// Opens the storage in `dir`, creating it if needed, and rebuilds the
    /// index by replaying the log.
    ///
    /// A write torn by a crash is discarded. Any other damage to the log is
    /// [`Error::Corruption`]. If another process has the directory open, the
    /// error is [`Error::Io`] with kind [`std::io::ErrorKind::WouldBlock`].
    pub fn open(dir: impl AsRef<Path>) -> Result<LogStorage> {
        let dir = dir.as_ref().to_path_buf();
        let mut index = Index::default();
        let wal = Wal::open(&dir, |batch| {
            let locations = wal::value_locations(batch.position, &batch.ops);
            // No snapshot exists yet, so only the latest version of each key
            // is kept.
            index.apply(&dir, batch.seq, &batch.ops, locations, batch.seq)
        })?;
        Ok(LogStorage {
            shared: Arc::new(Shared {
                dir,
                writer: Mutex::new(wal),
                index: RwLock::new(index),
                snapshots: Mutex::new(BTreeMap::new()),
            }),
        })
    }

    /// How many versions of `key` the index holds.
    #[cfg(test)]
    fn version_count(&self, key: &[u8]) -> usize {
        let index = self.shared.read_index().unwrap();
        index.keys.get(key).map_or(0, Vec::len)
    }
}

impl Storage for LogStorage {
    type Snapshot = LogSnapshot;

    fn write(&self, batch: WriteBatch) -> Result<SeqNo> {
        let shared = &self.shared;
        let mut wal = shared.writer.lock().map_err(poisoned)?;
        if batch.is_empty() {
            return Ok(wal.last_seq());
        }
        let (seq, position) = wal.append(&batch)?;

        // The batch is durable. From here on, failing to index it would
        // leave the log ahead of what readers see, so any failure is fatal.
        let locations = wal::value_locations(position, batch.ops());
        let indexed = shared.write_index().and_then(|mut index| {
            let horizon = shared.snapshots()?.keys().next().copied().unwrap_or(seq);
            index.apply(&shared.dir, seq, batch.ops(), locations, horizon)
        });
        match indexed {
            Ok(()) => Ok(seq),
            Err(error) => Err(wal.fail(format!(
                "batch {seq} is durable but could not be indexed: {error}"
            ))),
        }
    }

    fn snapshot(&self) -> Result<LogSnapshot> {
        // Reading the sequence number and registering it happen under the
        // index lock, so no write can prune what this snapshot will need in
        // between.
        let index = self.shared.read_index()?;
        let seq = index.last_seq;
        *self.shared.snapshots()?.entry(seq).or_default() += 1;
        drop(index);
        Ok(LogSnapshot {
            shared: Arc::clone(&self.shared),
            seq,
        })
    }
}

/// A snapshot of a [`LogStorage`]. The versions it can see are kept until it
/// is dropped.
#[derive(Debug)]
pub struct LogSnapshot {
    shared: Arc<Shared>,
    seq: SeqNo,
}

impl Drop for LogSnapshot {
    fn drop(&mut self) {
        // Unregister even if another thread panicked while holding the lock:
        // the registry is a map of counters, never left half-updated.
        let mut snapshots = self
            .shared
            .snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = snapshots.get_mut(&self.seq) {
            *count -= 1;
            if *count == 0 {
                snapshots.remove(&self.seq);
            }
        }
    }
}

impl Snapshot for LogSnapshot {
    fn seq(&self) -> SeqNo {
        self.seq
    }

    fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let found = {
            let index = self.shared.read_index()?;
            match index.keys.get(key) {
                Some(versions) => index.locate(versions, self.seq)?,
                None => None,
            }
        };
        // The index lock is released: the disk read holds nobody up.
        match found {
            Some((location, segment)) => wal::read_value(&segment, &location, key).map(Some),
            None => Ok(None),
        }
    }

    fn scan(
        &self,
        range: &KeyRange,
        direction: Direction,
    ) -> impl Iterator<Item = Result<(Bytes, Bytes)>> + '_ {
        Scan {
            snapshot: self,
            range: range.clone(),
            direction,
            resume_after: None,
            pending: VecDeque::new(),
            done: false,
        }
    }
}

/// A lazy scan. It copies the locations of up to [`SCAN_CHUNK`] keys out of
/// the index at a time, then reads their values one by one as it is
/// advanced, with no lock held. Writes between chunks cannot change what it
/// sees: it reads at its snapshot's sequence number, and the snapshot keeps
/// those versions from being pruned.
struct Scan<'a> {
    snapshot: &'a LogSnapshot,
    range: KeyRange,
    direction: Direction,
    /// The last key taken from the index; the next chunk starts past it.
    resume_after: Option<Bytes>,
    pending: VecDeque<(Bytes, ValueLocation, Arc<File>)>,
    done: bool,
}

impl Scan<'_> {
    /// The part of the range not yet taken from the index.
    fn remaining(&self) -> KeyRange {
        let (start, end) = (self.range.start().clone(), self.range.end().clone());
        match (&self.resume_after, self.direction) {
            (None, _) => KeyRange::new(start, end),
            (Some(last), Direction::Forward) => KeyRange::new(Bound::Excluded(last.clone()), end),
            (Some(last), Direction::Reverse) => KeyRange::new(start, Bound::Excluded(last.clone())),
        }
    }

    fn fill(&mut self) -> Result<()> {
        let remaining = self.remaining();
        if remaining.is_empty() {
            self.done = true;
            return Ok(());
        }
        let index = self.snapshot.shared.read_index()?;
        let bounds = (remaining.start().clone(), remaining.end().clone());
        let entries = index.keys.range::<Bytes, _>(bounds);
        let entries: Box<dyn Iterator<Item = (&Bytes, &Vec<Version>)>> = match self.direction {
            Direction::Forward => Box::new(entries),
            Direction::Reverse => Box::new(entries.rev()),
        };
        let mut taken = 0;
        for (key, versions) in entries.take(SCAN_CHUNK) {
            taken += 1;
            self.resume_after = Some(key.clone());
            if let Some((location, segment)) = index.locate(versions, self.snapshot.seq)? {
                self.pending.push_back((key.clone(), location, segment));
            }
        }
        if taken < SCAN_CHUNK {
            self.done = true;
        }
        Ok(())
    }
}

impl Iterator for Scan<'_> {
    type Item = Result<(Bytes, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((key, location, segment)) = self.pending.pop_front() {
                let value = wal::read_value(&segment, &location, &key);
                return Some(value.map(|value| (key, value)));
            }
            if self.done {
                return None;
            }
            if let Err(error) = self.fill() {
                self.done = true;
                return Some(Err(error));
            }
        }
    }
}

#[cfg(test)]
mod tests;
