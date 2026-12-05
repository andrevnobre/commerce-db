//! Crashes at every byte of the log, and faults at every step that writes.
//!
//! A crash is simulated by cutting the log's files. Every write syncs before
//! it returns, and a closed segment is complete before the next one is
//! created, so the log on disk at any instant is a prefix of the bytes
//! appended to it: cutting it to `at` bytes is the crash that happened when
//! it was that long. The batches whose records ended by then must all come
//! back, and nothing after them.
//!
//! A rewrite breaks this: a compacted file holds what was live when it was
//! written, so a cut below the log's length at that time describes no
//! instant that ever existed. Cuts are only taken after the last rewrite.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::fault::{self, Point};
use crate::vfs::Dir;
use crate::{MemoryStorage, Snapshot};

/// Segments small enough that a few dozen batches span several.
pub(super) const SEGMENT_SIZE: u64 = 300;

pub(super) fn open(dir: &Path) -> LogStorage {
    LogStorage::open_with(&Dir::real(dir), SEGMENT_SIZE).unwrap()
}

pub(super) fn contents<S: Storage>(storage: &S) -> Vec<(Bytes, Bytes)> {
    storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect::<Result<_>>()
        .unwrap()
}

/// The segments of the log in `dir`, in order, with their lengths. A
/// compacted file is not among them: it never changes, so a crash cannot cut
/// it.
fn segments(dir: &Path) -> Vec<(PathBuf, u64)> {
    wal::segment_ids(&Dir::real(dir))
        .unwrap()
        .into_iter()
        .filter(|id| matches!(id, SegmentId::Log(_)))
        .map(|id| {
            let path = wal::segment_path(dir, id);
            let len = fs::metadata(&path).unwrap().len();
            (path, len)
        })
        .collect()
}

/// How many bytes the segments of the log hold, as if they were one file.
pub(super) fn log_len(dir: &Path) -> u64 {
    segments(dir).iter().map(|(_, len)| len).sum()
}

/// Leaves the segments with their first `at` bytes: the crash that happened
/// when the log was that long.
pub(super) fn cut(dir: &Path, at: u64) {
    let mut start = 0;
    for (path, len) in segments(dir) {
        if start >= at {
            fs::remove_file(&path).unwrap();
        } else if start + len > at {
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(at - start)
                .unwrap();
        }
        start += len;
    }
}

/// Cuts the log at `end`, the end of a record, and fills it with zeros from
/// `at`: a crash after the file grew but before the record's bytes reached
/// the disk. Returns `false`, changing nothing, if `at` falls in a segment's
/// header, which is synced before any record is written.
pub(super) fn zero(dir: &Path, at: u64, end: u64) -> bool {
    let mut start = 0;
    for (path, len) in segments(dir) {
        if at < start + len {
            let offset = at - start;
            if offset < wal::SEGMENT_HEADER_LEN as u64 {
                return false;
            }
            assert!(end <= start + len, "a record never spans segments");
            cut(dir, end);
            let zeros = vec![0; (end - at) as usize];
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.write_all_at(&zeros, offset).unwrap();
            return true;
        }
        start += len;
    }
    false
}

/// What the storage must hold after recovering from a log cut at `at`: the
/// batches whose records ended by then.
pub(super) fn survivors(written: &[(WriteBatch, u64)], at: u64) -> MemoryStorage {
    let model = MemoryStorage::new();
    for (batch, _) in written.iter().filter(|(_, end)| *end <= at) {
        model.write(batch.clone()).unwrap();
    }
    model
}

/// A batch of one to three operations over a few keys, with values of
/// varied lengths so records are too.
fn batch(round: usize) -> WriteBatch {
    let mut batch = WriteBatch::new();
    for op in 0..=round % 3 {
        let key = format!("k{}", (round * 7 + op * 3) % 11);
        if (round + op).is_multiple_of(5) {
            batch.delete(key).unwrap();
        } else {
            let value = format!("{round}{}", "x".repeat((round * 13 + op) % 12));
            batch.put(key, value).unwrap();
        }
    }
    batch
}

/// A log of several segments, and, if `compact`, a compacted file written
/// halfway. Returns each batch with where its record ends, and the length of
/// the log after the rewrite, below which no cut is real.
fn build(dir: &Path, compact: bool) -> (Vec<(WriteBatch, u64)>, u64) {
    let storage = open(dir);
    let mut written = Vec::new();
    let mut floor = 0;
    for round in 0..30 {
        let batch = batch(round);
        storage.write(batch.clone()).unwrap();
        written.push((batch, log_len(dir)));
        if compact && round == 15 {
            assert!(storage.compact().unwrap().is_some());
            floor = log_len(dir);
            for (_, end) in &mut written {
                *end = 0;
            }
        }
    }
    assert!(segments(dir).len() >= 4, "the log spans several segments");
    (written, floor)
}

fn copy(from: &Path) -> TempDir {
    let to = TempDir::new().unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        fs::copy(&path, to.path().join(path.file_name().unwrap())).unwrap();
    }
    to
}

/// Recovers the crashed log in `dir` and checks it against `expected`. If
/// `thoroughly`, also checks that it keeps working: the next batch gets the
/// next sequence number, and survives reopening. That costs syncs, so it is
/// done for a sample of the cuts.
fn check_recovery(dir: &Path, expected: MemoryStorage, thoroughly: bool, what: &str) {
    let storage = LogStorage::open_with(&Dir::real(dir), SEGMENT_SIZE)
        .unwrap_or_else(|error| panic!("{what}: recovery failed: {error}"));
    assert_eq!(contents(&storage), contents(&expected), "{what}");
    if !thoroughly {
        return;
    }
    let next = batch(99);
    assert_eq!(
        storage.write(next.clone()).unwrap(),
        expected.write(next).unwrap(),
        "{what}"
    );
    drop(storage);
    assert_eq!(
        contents(&open(dir)),
        contents(&expected),
        "{what}, reopened"
    );
}

fn crash_at_every_byte(compact: bool) {
    let pristine = TempDir::new().unwrap();
    let (written, floor) = build(pristine.path(), compact);
    let len = log_len(pristine.path());
    // Each cut recovers its own copy, and recovery syncs, so the cuts are
    // spread over threads to wait on the disk side by side.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for thread in 0..threads as u64 {
            let (pristine, written) = (pristine.path(), &written);
            scope.spawn(move || {
                let cuts = (floor..=len).filter(|at| at % threads as u64 == thread);
                for at in cuts {
                    crash_at(
                        pristine,
                        written,
                        at,
                        at % 16 == 0 || at == floor || at == len,
                    );
                }
            });
        }
    });
}

/// Recovers from the crash at `at` bytes into the log in `pristine`: once
/// with the log cut there, and once with the torn record's bytes arrived as
/// zeros.
fn crash_at(pristine: &Path, written: &[(WriteBatch, u64)], at: u64, thoroughly: bool) {
    let dir = copy(pristine);
    cut(dir.path(), at);
    let what = format!("cut at {at}");
    check_recovery(dir.path(), survivors(written, at), thoroughly, &what);

    let Some(&(_, end)) = written.iter().find(|(_, end)| *end > at) else {
        return;
    };
    let dir = copy(pristine);
    if zero(dir.path(), at, end) {
        let what = format!("zeros from {at} to {end}");
        check_recovery(dir.path(), survivors(written, at), thoroughly, &what);
    }
}

#[test]
fn a_crash_at_any_byte_of_the_log_recovers_every_acknowledged_batch() {
    crash_at_every_byte(false);
}

#[test]
fn a_crash_at_any_byte_after_a_rewrite_recovers_every_acknowledged_batch() {
    crash_at_every_byte(true);
}

/// A storage with the batches `batch(0..count)` written, and the model of
/// what it holds.
fn written(dir: &Path, count: usize) -> (LogStorage, MemoryStorage) {
    let storage = open(dir);
    let model = MemoryStorage::new();
    for round in 0..count {
        storage.write(batch(round)).unwrap();
        model.write(batch(round)).unwrap();
    }
    (storage, model)
}

#[test]
fn a_failed_sync_stops_every_write_until_the_log_is_reopened() {
    let dir = TempDir::new().unwrap();
    let (storage, model) = written(dir.path(), 10);
    let before = contents(&model);

    fault::arm(Point::WalSync);
    assert!(matches!(storage.write(batch(10)), Err(Error::Failed(_))));
    assert!(!fault::disarm(), "the sync was reached");
    assert!(matches!(storage.write(batch(11)), Err(Error::Failed(_))));
    assert!(storage.compact().is_err());
    // Reads still serve what was acknowledged, and only that.
    assert_eq!(contents(&storage), before);

    // The batch whose sync failed was never acknowledged: after recovery it
    // may be there or not, but nothing else may differ.
    drop(storage);
    let storage = open(dir.path());
    if storage.snapshot().unwrap().seq() > model.snapshot().unwrap().seq() {
        model.write(batch(10)).unwrap();
    }
    assert_eq!(contents(&storage), contents(&model));
    assert_eq!(
        storage.write(batch(12)).unwrap(),
        model.write(batch(12)).unwrap()
    );
}

#[test]
fn a_failed_write_is_undone_and_can_be_retried() {
    let dir = TempDir::new().unwrap();
    // Few enough batches that the next one fits in the segment.
    let (storage, model) = written(dir.path(), 2);
    let len = log_len(dir.path());

    fault::arm(Point::WalWrite);
    assert!(matches!(storage.write(batch(5)), Err(Error::Io(_))));
    assert!(!fault::disarm());
    assert_eq!(
        log_len(dir.path()),
        len,
        "the half-written record is cut off"
    );
    assert_eq!(
        storage.write(batch(5)).unwrap(),
        model.write(batch(5)).unwrap()
    );
    drop(storage);
    assert_eq!(contents(&open(dir.path())), contents(&model));
}

#[test]
fn a_failed_segment_creation_can_be_retried() {
    let dir = TempDir::new().unwrap();
    let (storage, model) = written(dir.path(), 1);
    let count = segments(dir.path()).len();

    fault::arm(Point::SegmentHeader);
    let mut round = 1;
    let failed = loop {
        match storage.write(batch(round)) {
            Ok(seq) => assert_eq!(seq, model.write(batch(round)).unwrap()),
            Err(error) => break error,
        }
        round += 1;
    };
    assert!(matches!(failed, Error::Io(_)), "{failed}");
    assert_eq!(
        segments(dir.path()).len(),
        count,
        "the half-made segment is removed"
    );
    assert_eq!(
        storage.write(batch(round)).unwrap(),
        model.write(batch(round)).unwrap()
    );
    assert_eq!(segments(dir.path()).len(), count + 1);
    drop(storage);
    assert_eq!(contents(&open(dir.path())), contents(&model));
}

const COMPACTION_STEPS: [Point; 7] = [
    Point::CompactWrite,
    Point::CompactSync,
    Point::CompactRename,
    Point::CompactDirSync,
    Point::CompactSwap,
    Point::CompactRetire,
    Point::RemoveFile,
];

#[test]
fn a_rewrite_that_fails_at_any_step_loses_nothing() {
    for point in COMPACTION_STEPS {
        for reopen in [false, true] {
            let what = format!("{point:?}, reopen: {reopen}");
            let dir = TempDir::new().unwrap();
            let (mut storage, model) = written(dir.path(), 40);
            let snapshot = storage.snapshot().unwrap();
            let seen = contents(&model);

            fault::arm(point);
            assert!(storage.compact().is_err(), "{what}");
            assert!(!fault::disarm(), "{what}: the step was reached");
            assert_eq!(contents(&storage), seen, "{what}");
            let in_snapshot: Vec<_> = snapshot
                .scan(&KeyRange::all(), Direction::Forward)
                .collect::<Result<_>>()
                .unwrap();
            assert_eq!(in_snapshot, seen, "{what}");
            drop(snapshot);

            if reopen {
                drop(storage);
                storage = open(dir.path());
                assert_eq!(contents(&storage), seen, "{what}, reopened");
            }
            // Trying again finishes the job, whatever step it failed at. After
            // the rename, reopening may already have finished it.
            let finished = storage.compact().unwrap();
            assert!(finished.is_some() || reopen, "{what}");
            assert_eq!(segments(dir.path()).len(), 1, "{what}");
            assert_eq!(
                storage.write(batch(40)).unwrap(),
                model.write(batch(40)).unwrap(),
                "{what}"
            );
            drop(storage);
            assert_eq!(contents(&open(dir.path())), contents(&model), "{what}");
            let leftovers: Vec<_> = fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name.to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{what}: {leftovers:?}");
        }
    }
}

#[test]
fn an_empty_write_reports_a_failed_log() {
    let dir = TempDir::new().unwrap();
    let (storage, _) = written(dir.path(), 3);
    fault::arm(Point::WalSync);
    assert!(storage.write(batch(3)).is_err());
    assert!(matches!(
        storage.write(WriteBatch::new()),
        Err(Error::Failed(_))
    ));
}

#[test]
fn a_rewrite_that_drops_the_last_batch_keeps_its_sequence_number() {
    let dir = TempDir::new().unwrap();
    let storage = open(dir.path());
    storage.write(batch(1)).unwrap();
    // A deletion of a key never written: nothing of it is live.
    let mut nothing = WriteBatch::new();
    nothing.delete("never written").unwrap();
    let last = storage.write(nothing).unwrap();
    let end = log_len(dir.path());
    // A batch that starts a new segment, lost in a crash that left one byte
    // of that segment's header. Recovery removes it and starts the segment
    // again, empty, so the deletion ends the last closed segment.
    let mut large = WriteBatch::new();
    large
        .put("large", "x".repeat(SEGMENT_SIZE as usize))
        .unwrap();
    storage.write(large).unwrap();
    drop(storage);
    cut(dir.path(), end + 1);

    let storage = open(dir.path());
    assert_eq!(storage.compact().unwrap(), Some(last));
    drop(storage);
    // The compacted file holds nothing of the last batch, but the snapshot
    // still has to be at or after it, since it was acknowledged.
    let storage = open(dir.path());
    assert_eq!(storage.snapshot().unwrap().seq(), last);
    assert_eq!(storage.write(batch(2)).unwrap(), last.next());
}

#[test]
fn files_left_by_a_failed_rewrite_are_not_copied_again() {
    for point in [Point::CompactRetire, Point::RemoveFile] {
        let dir = TempDir::new().unwrap();
        let (storage, model) = written(dir.path(), 5);
        // An old snapshot keeps the index holding the later deletions.
        let snapshot = storage.snapshot().unwrap();
        for round in 5..40 {
            storage.write(batch(round)).unwrap();
            model.write(batch(round)).unwrap();
        }
        fault::arm(point);
        assert!(storage.compact().is_err(), "{point:?}");
        // Enough writes to close another segment, then a rewrite that covers
        // it and the files the failed one left. Deletions are among them.
        for round in 40..60 {
            storage.write(batch(round)).unwrap();
            model.write(batch(round)).unwrap();
        }
        assert!(storage.compact().unwrap().is_some(), "{point:?}");
        drop((snapshot, storage));
        assert_eq!(contents(&open(dir.path())), contents(&model), "{point:?}");
    }
}
