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
//!
//! # Rewriting the log
//!
//! [`LogStorage::compact`] replaces the closed segments with one compacted
//! file holding only what the index still holds, so the index is the one
//! definition of what is live. It copies alongside writes and reads, taking
//! the index lock only briefly, and relies on one fact: a version that has
//! left the index never comes back. So the only race is a version that dies
//! after it was copied, and the index is switched over to the copies by
//! compare-and-swap, a chunk of keys at a time, skipping versions that died.
//! The old files are deleted only once nothing in the index points into
//! them; reads already holding one keep reading it, since an open file
//! outlives its name on Unix. The decisions are in `docs/design.md` §13.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bytes::Bytes;

use crate::fault::{self, Point};
use crate::vfs::{Dir, File};
use crate::wal::{self, CompactedWriter, SegmentId, ValueLocation, Wal};
use crate::{Direction, Error, KeyRange, Op, Result, SeqNo, Snapshot, Storage, WriteBatch};

/// How many keys a scan copies out of the index each time it takes the
/// lock, and how many a log rewrite switches over or checks at a time.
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
    dir: Dir,
    writer: Mutex<Wal>,
    index: RwLock<Index>,
    /// Live snapshots: how many are open at each sequence number.
    snapshots: Mutex<BTreeMap<SeqNo, usize>>,
    /// Held for the whole of a log rewrite, so that only one runs at a time.
    compacting: Mutex<()>,
}

#[derive(Debug, Default)]
struct Index {
    keys: BTreeMap<Bytes, Vec<Version>>,
    /// The latest batch whose versions are all in `keys`.
    last_seq: SeqNo,
    /// A read handle on every file of the log a version points into.
    segments: BTreeMap<SegmentId, Arc<dyn File>>,
    /// Bytes in each file taken by puts whose version has left the index:
    /// what rewriting the log would reclaim from it.
    dead: BTreeMap<SegmentId, u64>,
}

impl Index {
    /// Adds the versions batch `seq` wrote, pruning what no reader at
    /// `horizon` or later can see.
    ///
    /// Fallible only while opening a new segment, which happens before
    /// anything changes, so on error the index is as it was.
    fn apply(
        &mut self,
        dir: &Dir,
        seq: SeqNo,
        ops: &[Op],
        locations: Vec<Option<ValueLocation>>,
        horizon: SeqNo,
    ) -> Result<()> {
        for location in locations.iter().flatten() {
            if let Entry::Vacant(entry) = self.segments.entry(location.segment) {
                let path = wal::segment_path(dir.path(), location.segment);
                entry.insert(dir.fs().open(&path)?);
            }
        }
        for (op, location) in ops.iter().zip(locations) {
            let key = op.key();
            let versions = self.keys.entry(key.clone()).or_default();
            versions.push((seq, location));
            let dead = &mut self.dead;
            prune(versions, horizon, |location| {
                *dead.entry(location.segment).or_default() += dead_len(key, location);
            });
            if versions.is_empty() {
                self.keys.remove(key);
            }
        }
        self.last_seq = seq;
        Ok(())
    }

    /// Whether the index still holds the version `seq` of `key` stored at
    /// `location`, or the deletion `seq` of `key` if `location` is `None`.
    /// Location and sequence number together tell apart two writes of one
    /// key in the same batch.
    fn holds(&self, key: &[u8], seq: SeqNo, location: Option<ValueLocation>) -> bool {
        self.keys
            .get(key)
            .is_some_and(|versions| versions.contains(&(seq, location)))
    }

    /// Points the version `seq` of `key` at `to` instead of `from`, if the
    /// index still holds it there: a compare-and-swap. If the version died
    /// since it was copied, the copy at `to` is counted as dead instead.
    fn relocate(&mut self, key: &[u8], seq: SeqNo, from: ValueLocation, to: ValueLocation) {
        let version = self.keys.get_mut(key).and_then(|versions| {
            versions
                .iter_mut()
                .find(|version| **version == (seq, Some(from)))
        });
        match version {
            Some(version) => version.1 = Some(to),
            None => *self.dead.entry(to.segment).or_default() += dead_len(key, &to),
        }
    }

    /// The location of the value a snapshot at `seq` sees for `versions`,
    /// with a handle on its segment.
    fn locate(
        &self,
        versions: &[Version],
        seq: SeqNo,
    ) -> Result<Option<(ValueLocation, Arc<dyn File>)>> {
        let Some(location) = visible(versions, seq) else {
            return Ok(None);
        };
        let segment = self.segments.get(&location.segment).ok_or_else(|| {
            Error::Failed(format!("index points into unknown {}", location.segment))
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
///
/// `dropped` is called with the location of each value dropped.
fn prune(versions: &mut Vec<Version>, horizon: SeqNo, mut dropped: impl FnMut(&ValueLocation)) {
    if let Some(latest) = versions.iter().rposition(|(seq, _)| *seq <= horizon) {
        let keep_from = if versions[latest].1.is_none() {
            latest + 1
        } else {
            latest
        };
        for (_, location) in versions.drain(..keep_from) {
            if let Some(location) = location {
                dropped(&location);
            }
        }
    }
}

/// Bytes the put of `key` with the value at `location` takes in the log, as
/// [`Op::encoded_len`] counts them.
fn dead_len(key: &[u8], location: &ValueLocation) -> u64 {
    (1 + 4 + key.len() + 4 + 4) as u64 + u64::from(location.len)
}

/// A version a log rewrite copied, to be switched over in the index.
struct Move {
    key: Bytes,
    seq: SeqNo,
    from: ValueLocation,
    to: ValueLocation,
}

/// How much of one file of the log is still worth keeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentStats {
    /// The file.
    pub segment: SegmentId,
    /// Its size in bytes.
    pub len: u64,
    /// Bytes taken by puts whose version no snapshot can see any more: what
    /// rewriting the log would reclaim. Deletions and record framing are not
    /// counted, so the true figure is a little higher.
    pub dead_bytes: u64,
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
        LogStorage::open_in(&Dir::real(dir.as_ref()))
    }

    /// [`open`](LogStorage::open), in a directory on any file system — a
    /// [`SimFs`](crate::vfs::SimFs) in crash tests.
    pub fn open_in(dir: &Dir) -> Result<LogStorage> {
        LogStorage::open_with(dir, wal::SEGMENT_SIZE)
    }

    pub(crate) fn open_with(dir: &Dir, segment_size: u64) -> Result<LogStorage> {
        let dir = dir.clone();
        if dir.fs().read(&dir.join("MANIFEST")).is_ok() {
            return Err(Error::InvalidInput(format!(
                "{} holds an LSM storage, which LogStorage does not read",
                dir.path().display()
            )));
        }
        let mut index = Index::default();
        let wal = Wal::open_with(&dir, segment_size, |batch| {
            let locations = wal::value_locations(batch.position, &batch.ops);
            // No snapshot exists yet, so only the latest version of each key
            // is kept.
            index.apply(&dir, batch.seq, &batch.ops, locations, batch.seq)
        })?;
        // A rewrite drops batches with nothing live in them, so the last batch
        // replayed can be older than the last one acknowledged. Snapshots
        // must still be at or after every acknowledged write.
        debug_assert!(index.last_seq <= wal.last_seq());
        index.last_seq = wal.last_seq();
        Ok(LogStorage {
            shared: Arc::new(Shared {
                dir,
                writer: Mutex::new(wal),
                index: RwLock::new(index),
                snapshots: Mutex::new(BTreeMap::new()),
                compacting: Mutex::new(()),
            }),
        })
    }

    /// Rewrites the closed segments of the log into one compacted file that
    /// keeps only what is live, so superseded values and deletions stop
    /// taking space. The active segment is left alone.
    ///
    /// Live means held by the index: the latest version of every key, and
    /// the older versions an open snapshot can still see. Writes and reads
    /// carry on meanwhile, and a crash at any point leaves a log that opens
    /// with nothing lost. One rewrite runs at a time; a second call waits.
    ///
    /// Returns the last sequence number the compacted file covers, or `None`
    /// if no segment has closed since the last rewrite.
    pub fn compact(&self) -> Result<Option<SeqNo>> {
        let shared = &self.shared;
        let _one_at_a_time = shared.compacting.lock().map_err(poisoned)?;
        // Every write into a segment before the active one has returned, and
        // so has indexed its versions: whatever the index lacks is dead.
        let active = shared.writer.lock().map_err(poisoned)?.active_segment()?;
        let Some(through) = active.get().checked_sub(1).map(SeqNo::new) else {
            return Ok(None);
        };
        let output = SegmentId::Compacted(through);

        // Always a prefix of the log: the compacted file from the last
        // rewrite, if any, and every closed segment. A deletion dropped here
        // takes every older version of its key with it, so nothing can come
        // back on replay.
        let files = wal::segment_ids(&shared.dir)?;
        let prefix: Vec<SegmentId> = files
            .iter()
            .copied()
            .filter(|id| match *id {
                SegmentId::Compacted(_) => *id != output,
                SegmentId::Log(first) => first < active,
            })
            .collect();
        if !prefix.iter().any(|id| matches!(id, SegmentId::Log(_))) {
            return Ok(None);
        }
        if files.contains(&output) && shared.read_index()?.segments.contains_key(&output) {
            // A rewrite to this same point took effect but failed before it
            // removed everything it covers.
            self.retire(&prefix)?;
            return Ok(Some(through));
        }
        // Otherwise an `output` already on disk is from a rewrite that failed
        // before the index used it; it is complete, and is simply replaced.

        // Read only the compacted file the index uses and the segments after
        // what it covers. What it covers is in it or dead, so files it covers
        // that a failed rewrite left behind are removed but never read: a
        // deletion has no location, so its copy there would look live too,
        // and the batch would be copied twice.
        let covered = {
            let index = shared.read_index()?;
            prefix
                .iter()
                .filter(|id| index.segments.contains_key(id))
                .filter_map(|id| match id {
                    SegmentId::Compacted(through) => Some(*through),
                    SegmentId::Log(_) => None,
                })
                .max()
        };
        let sources = prefix.iter().filter(|id| match id {
            SegmentId::Compacted(through) => Some(*through) == covered,
            SegmentId::Log(first) => covered.is_none_or(|covered| *first > covered),
        });

        let mut writer = CompactedWriter::create(&shared.dir, through)?;
        let mut moves = Vec::new();
        for id in sources {
            for batch in wal::read_segment(&shared.dir, *id)? {
                let locations = wal::value_locations(batch.position, &batch.ops);
                let live: Vec<_> = {
                    let index = shared.read_index()?;
                    batch
                        .ops
                        .into_iter()
                        .zip(locations)
                        .filter(|(op, location)| index.holds(op.key(), batch.seq, *location))
                        .collect()
                };
                if live.is_empty() {
                    continue;
                }
                // What survives of a batch keeps its sequence number, so
                // snapshots and replay see it where it always was.
                let (ops, from): (Vec<Op>, Vec<_>) = live.into_iter().unzip();
                let position = writer.append(batch.seq, &ops)?;
                let to = wal::value_locations(position, &ops);
                for ((op, from), to) in ops.into_iter().zip(from).zip(to) {
                    if let (Some(from), Some(to)) = (from, to) {
                        moves.push(Move {
                            key: op.key().clone(),
                            seq: batch.seq,
                            from,
                            to,
                        });
                    }
                }
            }
        }

        let file = writer.commit()?;
        fault::inject(Point::CompactSwap)?;
        // The compacted file is now the log's prefix. Until the last chunk is
        // switched, some versions point into it and some into the old files;
        // both hold the same bytes, and both stay open.
        shared.write_index()?.segments.insert(output, file);
        for chunk in moves.chunks(SCAN_CHUNK) {
            let mut index = shared.write_index()?;
            for Move { key, seq, from, to } in chunk {
                index.relocate(key, *seq, *from, *to);
            }
        }
        fault::inject(Point::CompactRetire)?;
        self.retire(&prefix)?;
        Ok(Some(through))
    }

    /// Forgets and deletes `files`, which a committed compacted file covers,
    /// once nothing in the index points into them.
    fn retire(&self, files: &[SegmentId]) -> Result<()> {
        self.check_unreferenced(files)?;
        {
            let mut index = self.shared.write_index()?;
            for id in files {
                index.segments.remove(id);
                index.dead.remove(id);
            }
        }
        wal::remove_segments(&self.shared.dir, files)
    }

    /// Checks that no version in the index points into `files`, a chunk of
    /// keys at a time. Versions only ever stop pointing into a retired file,
    /// so checking each key once is enough.
    fn check_unreferenced(&self, files: &[SegmentId]) -> Result<()> {
        let mut resume_after: Option<Bytes> = None;
        loop {
            let index = self.shared.read_index()?;
            let start = match &resume_after {
                Some(key) => Bound::Excluded(key.clone()),
                None => Bound::Unbounded,
            };
            let mut taken = 0;
            for (key, versions) in index
                .keys
                .range::<Bytes, _>((start, Bound::Unbounded))
                .take(SCAN_CHUNK)
            {
                taken += 1;
                resume_after = Some(key.clone());
                let stale = versions
                    .iter()
                    .filter_map(|(_, location)| location.as_ref())
                    .find(|location| files.contains(&location.segment));
                if let Some(location) = stale {
                    return Err(Error::Failed(format!(
                        "a log rewrite left a version pointing into {}",
                        location.segment
                    )));
                }
            }
            if taken < SCAN_CHUNK {
                return Ok(());
            }
        }
    }

    /// The size of each file of the log that holds a value the index points
    /// to, and how much of it a rewrite would reclaim.
    pub fn segment_stats(&self) -> Result<Vec<SegmentStats>> {
        let files: Vec<_> = {
            let index = self.shared.read_index()?;
            index
                .segments
                .iter()
                .map(|(id, file)| {
                    let dead = index.dead.get(id).copied().unwrap_or(0);
                    (*id, Arc::clone(file), dead)
                })
                .collect()
        };
        files
            .into_iter()
            .map(|(segment, file, dead_bytes)| {
                Ok(SegmentStats {
                    segment,
                    len: file.len()?,
                    dead_bytes,
                })
            })
            .collect()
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
        // Even an empty batch reports a failed log: its caller may be asking
        // whether writes are still accepted.
        wal.check()?;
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
            Some((location, segment)) => wal::read_value(&*segment, &location, key).map(Some),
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
    pending: VecDeque<(Bytes, ValueLocation, Arc<dyn File>)>,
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
                let value = wal::read_value(&*segment, &location, &key);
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
mod crash_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod sim_tests;
#[cfg(test)]
mod tests;
