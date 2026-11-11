use std::fs;
use std::thread;

use tempfile::TempDir;

use super::*;
use crate::{MemorySnapshot, MemoryStorage};

fn open(dir: &TempDir) -> LogStorage {
    LogStorage::open(dir.path()).unwrap()
}

fn scan<S: Snapshot>(snapshot: &S, range: KeyRange, direction: Direction) -> Vec<(Bytes, Bytes)> {
    snapshot
        .scan(&range, direction)
        .collect::<Result<_>>()
        .unwrap()
}

fn all<S: Storage>(storage: &S) -> Vec<(Bytes, Bytes)> {
    scan(
        &storage.snapshot().unwrap(),
        KeyRange::all(),
        Direction::Forward,
    )
}

#[test]
fn reads_back_writes_and_survives_reopening() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open(&dir);
        assert_eq!(storage.get(b"k").unwrap(), None);
        storage.put("k", "v1").unwrap();
        storage.put("k", "v2").unwrap();
        storage.put("gone", "x").unwrap();
        storage.delete("gone").unwrap();
        assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v2")));
        assert_eq!(storage.get(b"gone").unwrap(), None);
    }
    let storage = open(&dir);
    assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v2")));
    assert_eq!(storage.get(b"gone").unwrap(), None);
    assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(4));
    assert_eq!(storage.put("k", "v3").unwrap(), SeqNo::new(5));
    // After replay only the latest version of each key is kept, and a key
    // whose latest version is a deletion is gone from the index.
    assert_eq!(storage.version_count(b"k"), 1);
    assert_eq!(storage.version_count(b"gone"), 0);
}

#[test]
fn empty_batch_returns_the_latest_sequence() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("a", "1").unwrap();
    assert_eq!(storage.write(WriteBatch::new()).unwrap(), SeqNo::new(1));
}

#[test]
fn snapshot_keeps_its_versions_until_dropped() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("stock", "10").unwrap();
    let before = storage.snapshot().unwrap();
    for stock in (0..9).rev() {
        storage.put("stock", stock.to_string()).unwrap();
    }
    storage.delete("stock").unwrap();

    assert_eq!(before.get(b"stock").unwrap(), Some(Bytes::from("10")));
    assert_eq!(storage.get(b"stock").unwrap(), None);
    // The version the snapshot sees, and the ones after it that the next
    // write cannot yet prune.
    assert!(storage.version_count(b"stock") > 1);

    drop(before);
    storage.put("stock", "5").unwrap();
    assert_eq!(storage.version_count(b"stock"), 1);
}

#[test]
fn versions_are_pruned_without_snapshots() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..100 {
        storage.put("price", i.to_string()).unwrap();
    }
    assert_eq!(storage.version_count(b"price"), 1);
    storage.delete("price").unwrap();
    assert_eq!(storage.version_count(b"price"), 0);
}

#[test]
fn scans_lazily_across_chunks_while_writes_continue() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    let count = SCAN_CHUNK * 3 + 7;
    let key = |i: usize| format!("product/{i:05}");
    let mut batch = WriteBatch::new();
    for i in 0..count {
        batch.put(key(i), format!("v{i}")).unwrap();
    }
    storage.write(batch).unwrap();

    let snapshot = storage.snapshot().unwrap();
    let expected = all(&storage);
    for direction in [Direction::Forward, Direction::Reverse] {
        let mut seen = Vec::new();
        for pair in snapshot.scan(&KeyRange::prefix("product/"), direction) {
            seen.push(pair.unwrap());
            // Interfere between chunks: change, delete and add keys.
            if seen.len() % 100 == 0 {
                let i = seen.len();
                storage.put(key(i), "changed").unwrap();
                storage.delete(key(i + 1)).unwrap();
                storage.put(format!("{}-new", key(i)), "new").unwrap();
            }
        }
        if direction == Direction::Reverse {
            seen.reverse();
        }
        assert_eq!(seen.len(), count);
        assert_eq!(seen, expected, "{direction:?}");
    }
}

#[test]
fn scan_respects_bounds_and_skips_deleted_keys() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for key in ["c", "a", "e", "b", "d"] {
        storage.put(key, key.to_uppercase()).unwrap();
    }
    storage.delete("d").unwrap();
    let snapshot = storage.snapshot().unwrap();
    let pairs = |items: &[(&'static str, &'static str)]| -> Vec<(Bytes, Bytes)> {
        items
            .iter()
            .map(|(k, v)| (Bytes::from(*k), Bytes::from(*v)))
            .collect()
    };
    assert_eq!(
        scan(&snapshot, KeyRange::between("b", "e"), Direction::Reverse),
        pairs(&[("c", "C"), ("b", "B")])
    );
    assert_eq!(
        scan(&snapshot, KeyRange::all(), Direction::Forward),
        pairs(&[("a", "A"), ("b", "B"), ("c", "C"), ("e", "E")])
    );
    assert!(scan(&snapshot, KeyRange::between("e", "a"), Direction::Forward).is_empty());
}

#[test]
fn damaged_value_is_reported_not_served() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("price/1", "a-distinctive-value").unwrap();
    storage.put("price/2", "fine").unwrap();

    let path = wal::segment_path(dir.path(), wal::SegmentId::Log(SeqNo::new(1)));
    let mut data = fs::read(&path).unwrap();
    let at = data
        .windows(19)
        .position(|w| w == b"a-distinctive-value")
        .unwrap();
    data[at] ^= 0x01;
    fs::write(&path, data).unwrap();

    assert!(matches!(storage.get(b"price/1"), Err(Error::Corruption(_))));
    assert_eq!(storage.get(b"price/2").unwrap(), Some(Bytes::from("fine")));
    let results: Vec<_> = storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect();
    assert!(matches!(results[0], Err(Error::Corruption(_))));
    assert!(results[1].is_ok());
}

#[test]
fn only_one_storage_opens_a_directory() {
    let dir = TempDir::new().unwrap();
    let first = open(&dir);
    assert!(matches!(LogStorage::open(dir.path()), Err(Error::Io(_))));
    drop(first);
    open(&dir);
}

/// A small deterministic pseudo-random generator, so failures reproduce.
struct XorShift(u64);

impl XorShift {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

#[test]
fn behaves_like_the_reference_model() {
    let dir = TempDir::new().unwrap();
    let model = MemoryStorage::new();
    let mut storage = open(&dir);
    let mut rng = XorShift(0x5EED);

    for round in 0..400 {
        let mut batch = WriteBatch::new();
        for _ in 0..=rng.below(4) {
            let key = format!("k{:02}", rng.below(30));
            if rng.below(4) == 0 {
                batch.delete(key).unwrap();
            } else {
                batch.put(key, format!("v{round}")).unwrap();
            }
        }
        assert_eq!(
            storage.write(batch.clone()).unwrap(),
            model.write(batch).unwrap()
        );
        if round % 50 == 49 {
            drop(storage);
            storage = open(&dir);
        }
        if round % 10 == 0 {
            assert_eq!(all(&storage), all(&model), "round {round}");
            let key = format!("k{:02}", rng.below(30));
            assert_eq!(
                storage.get(key.as_bytes()).unwrap(),
                model.get(key.as_bytes()).unwrap()
            );
        }
    }
    assert_eq!(all(&storage), all(&model));
}

#[test]
fn readers_and_writers_run_concurrently() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    thread::scope(|scope| {
        for writer in 0..4 {
            let storage = &storage;
            scope.spawn(move || {
                for i in 0..25 {
                    let mut batch = WriteBatch::new();
                    // Both keys of a pair always land together.
                    batch
                        .put(format!("w{writer}/{i:03}/a"), "x")
                        .unwrap()
                        .put(format!("w{writer}/{i:03}/b"), "x")
                        .unwrap();
                    storage.write(batch).unwrap();
                }
            });
        }
        for _ in 0..4 {
            let storage = &storage;
            scope.spawn(move || {
                for _ in 0..50 {
                    let snapshot = storage.snapshot().unwrap();
                    let count = scan(&snapshot, KeyRange::all(), Direction::Forward).len();
                    assert_eq!(count % 2, 0, "saw half of a batch");
                }
            });
        }
    });
    assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(100));
    assert_eq!(all(&storage).len(), 200);
}

// Log rewrite.

/// A storage whose segments close after every batch, so each write lands in
/// a segment of its own and the last one is always the active one.
fn open_small(dir: &TempDir) -> LogStorage {
    LogStorage::open_with(dir.path(), 1).unwrap()
}

fn files(dir: &TempDir) -> Vec<wal::SegmentId> {
    wal::segment_ids(dir.path()).unwrap()
}

fn compacted(through: u64) -> wal::SegmentId {
    wal::SegmentId::Compacted(SeqNo::new(through))
}

fn log(first: u64) -> wal::SegmentId {
    wal::SegmentId::Log(SeqNo::new(first))
}

/// The batches a file of the log holds: each sequence number with its
/// operations.
fn batches_in(dir: &TempDir, id: wal::SegmentId) -> Vec<(u64, Vec<Op>)> {
    wal::read_segment(dir.path(), id)
        .unwrap()
        .into_iter()
        .map(|batch| (batch.seq.get(), batch.ops))
        .collect()
}

fn put(key: &str, value: &str) -> Op {
    Op::Put {
        key: Bytes::from(key.to_owned()),
        value: Bytes::from(value.to_owned()),
    }
}

fn delete(key: &str) -> Op {
    Op::Delete {
        key: Bytes::from(key.to_owned()),
    }
}

#[test]
fn compaction_keeps_what_is_live_and_drops_the_rest() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("a", "1").unwrap();
    storage.put("a", "2").unwrap();
    storage.put("b", "1").unwrap();
    storage.delete("b").unwrap();
    storage.put("c", "1").unwrap();
    let before = all(&storage);

    assert_eq!(storage.compact().unwrap(), Some(SeqNo::new(4)));
    assert_eq!(files(&dir), vec![compacted(4), log(5)]);
    assert_eq!(
        batches_in(&dir, compacted(4)),
        vec![(2, vec![put("a", "2")])]
    );
    assert_eq!(all(&storage), before);

    // Nothing has closed since, so there is nothing to do.
    assert_eq!(storage.compact().unwrap(), None);
    drop(storage);
    let storage = open_small(&dir);
    assert_eq!(all(&storage), before);
    assert_eq!(storage.put("d", "1").unwrap(), SeqNo::new(6));
}

#[test]
fn compaction_without_closed_segments_does_nothing() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    assert_eq!(storage.compact().unwrap(), None);
    storage.put("a", "1").unwrap();
    assert_eq!(storage.compact().unwrap(), None);
    assert_eq!(files(&dir), vec![log(1)]);
}

#[test]
fn a_partly_live_batch_keeps_its_sequence_number() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    let mut batch = WriteBatch::new();
    batch.put("x", "1").unwrap().put("y", "1").unwrap();
    storage.write(batch).unwrap();
    storage.put("x", "2").unwrap();
    storage.put("z", "1").unwrap();

    assert_eq!(storage.compact().unwrap(), Some(SeqNo::new(2)));
    assert_eq!(
        batches_in(&dir, compacted(2)),
        vec![(1, vec![put("y", "1")]), (2, vec![put("x", "2")])]
    );
    drop(storage);
    let storage = open_small(&dir);
    assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(3));
    assert_eq!(storage.get(b"x").unwrap(), Some(Bytes::from("2")));
    assert_eq!(storage.get(b"y").unwrap(), Some(Bytes::from("1")));
}

#[test]
fn open_snapshots_keep_their_versions_through_a_rewrite() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("stock", "10").unwrap();
    let before = storage.snapshot().unwrap();
    storage.put("stock", "9").unwrap();
    storage.delete("stock").unwrap();
    storage.put("other", "x").unwrap();

    storage.compact().unwrap();
    assert_eq!(before.get(b"stock").unwrap(), Some(Bytes::from("10")));
    assert_eq!(storage.get(b"stock").unwrap(), None);
    // The snapshot's version and the deletion after it both survive.
    assert_eq!(
        batches_in(&dir, compacted(3)),
        vec![
            (1, vec![put("stock", "10")]),
            (2, vec![put("stock", "9")]),
            (3, vec![delete("stock")]),
        ]
    );

    drop(before);
    storage.put("stock-trigger", "x").unwrap();
    storage.delete("stock-trigger").unwrap();
    // A write to the key prunes it now that no snapshot needs it.
    storage.delete("stock").unwrap();
    storage.put("last", "x").unwrap();
    assert_eq!(storage.compact().unwrap(), Some(SeqNo::new(7)));
    assert_eq!(files(&dir), vec![compacted(7), log(8)]);
    assert_eq!(
        batches_in(&dir, compacted(7)),
        vec![(4, vec![put("other", "x")])]
    );
}

#[test]
fn deleted_keys_never_come_back() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("product/42", "blue shirt").unwrap();
    storage.put("filler", "1").unwrap();
    storage.compact().unwrap();
    // The value is now in the compacted file, the deletion in a segment.
    storage.delete("product/42").unwrap();
    storage.put("filler", "2").unwrap();
    storage.compact().unwrap();
    for _ in 0..2 {
        assert_eq!(storage.get(b"product/42").unwrap(), None);
    }
    drop(storage);
    let storage = open_small(&dir);
    assert_eq!(storage.get(b"product/42").unwrap(), None);
    assert_eq!(storage.get(b"filler").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn dead_bytes_are_counted_and_reclaimed() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    for i in 0..10 {
        storage.put("price", format!("{i:04}")).unwrap();
    }
    let dead = |storage: &LogStorage| -> u64 {
        storage
            .segment_stats()
            .unwrap()
            .iter()
            .map(|stats| stats.dead_bytes)
            .sum()
    };
    // Nine superseded puts of a 5-byte key and a 4-byte value.
    assert_eq!(dead(&storage), 9 * (13 + 5 + 4));

    storage.compact().unwrap();
    let stats = storage.segment_stats().unwrap();
    assert_eq!(dead(&storage), 0);
    assert_eq!(
        stats.iter().map(|stats| stats.segment).collect::<Vec<_>>(),
        vec![compacted(9), log(10)]
    );
    // The compacted file holds nothing: the only live value is in the
    // active segment.
    assert_eq!(stats[0].len, 24);

    // Counts are rebuilt on replay.
    storage.put("price", "x").unwrap();
    let counted = dead(&storage);
    drop(storage);
    assert_eq!(dead(&open_small(&dir)), counted);
}

#[test]
fn a_rewrite_interrupted_before_its_rename_never_happened() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open_small(&dir);
        storage.put("a", "1").unwrap();
        storage.put("a", "2").unwrap();
        storage.put("b", "1").unwrap();
    }
    // A crash while writing: a temporary file that is never renamed.
    let mut writer = wal::CompactedWriter::create(dir.path(), SeqNo::new(2)).unwrap();
    writer.append(SeqNo::new(2), &[put("a", "2")]).unwrap();
    std::mem::forget(writer);
    assert!(fs::read_dir(dir.path()).unwrap().count() > 4);

    let storage = open_small(&dir);
    assert_eq!(files(&dir), vec![log(1), log(2), log(3)]);
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn a_rewrite_interrupted_after_its_rename_is_finished_on_open() {
    let dir = TempDir::new().unwrap();
    let aside = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("a", "1").unwrap();
    storage.put("a", "2").unwrap();
    storage.put("b", "1").unwrap();
    storage.compact().unwrap();
    let first = fs::read(wal::segment_path(dir.path(), compacted(2))).unwrap();
    storage.put("b", "2").unwrap();
    storage.put("c", "1").unwrap();
    for id in [log(3), log(4)] {
        let name = wal::segment_path(dir.path(), id);
        fs::copy(&name, aside.path().join(name.file_name().unwrap())).unwrap();
    }
    storage.compact().unwrap();
    let expected = all(&storage);
    drop(storage);

    // A crash after the rename, before the files it covers were removed:
    // the segments and the older compacted file are all still there.
    for entry in fs::read_dir(aside.path()).unwrap() {
        let path = entry.unwrap().path();
        fs::copy(&path, dir.path().join(path.file_name().unwrap())).unwrap();
    }
    fs::write(wal::segment_path(dir.path(), compacted(2)), first).unwrap();
    assert_eq!(
        files(&dir),
        vec![compacted(2), compacted(4), log(3), log(4), log(5)]
    );

    let storage = open_small(&dir);
    assert_eq!(files(&dir), vec![compacted(4), log(5)]);
    assert_eq!(all(&storage), expected);
}

#[test]
fn a_rewrite_that_failed_after_its_rename_is_finished_next_time() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("a", "1").unwrap();
    storage.put("a", "2").unwrap();
    storage.put("b", "1").unwrap();
    let stale = fs::read(wal::segment_path(dir.path(), log(1))).unwrap();
    storage.compact().unwrap();
    // As if removing the covered files had failed.
    fs::write(wal::segment_path(dir.path(), log(1)), stale).unwrap();

    assert_eq!(storage.compact().unwrap(), Some(SeqNo::new(2)));
    assert_eq!(files(&dir), vec![compacted(2), log(3)]);
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn a_rewrite_that_failed_before_the_index_used_it_is_redone() {
    let dir = TempDir::new().unwrap();
    let storage = open_small(&dir);
    storage.put("a", "1").unwrap();
    storage.put("a", "2").unwrap();
    storage.put("b", "1").unwrap();
    // A compacted file the index never switched to, here deliberately
    // wrong so that reading it by mistake would show.
    let mut writer = wal::CompactedWriter::create(dir.path(), SeqNo::new(2)).unwrap();
    writer.append(SeqNo::new(1), &[put("a", "1")]).unwrap();
    writer.commit().unwrap();

    assert_eq!(storage.compact().unwrap(), Some(SeqNo::new(2)));
    assert_eq!(
        batches_in(&dir, compacted(2)),
        vec![(2, vec![put("a", "2")])]
    );
    drop(storage);
    assert_eq!(open_small(&dir).get(b"a").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn a_compacted_file_is_strict() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open_small(&dir);
        storage.put("a", "1").unwrap();
        storage.put("b", "1").unwrap();
        storage.compact().unwrap();
    }
    // Damage at its very end is not a torn write: the file was synced
    // before it was renamed.
    let path = wal::segment_path(dir.path(), compacted(1));
    let mut data = fs::read(&path).unwrap();
    let last = data.len() - 1;
    data[last] ^= 0x01;
    fs::write(&path, &data).unwrap();
    assert!(matches!(
        LogStorage::open_with(dir.path(), 1),
        Err(Error::Corruption(_))
    ));
    data[last] ^= 0x01;
    fs::write(&path, &data).unwrap();

    // The segment right after it must be there.
    fs::remove_file(wal::segment_path(dir.path(), log(2))).unwrap();
    assert!(matches!(
        LogStorage::open_with(dir.path(), 1),
        Err(Error::Corruption(_))
    ));
}

#[test]
fn compaction_runs_beside_readers_and_writers() {
    let dir = TempDir::new().unwrap();
    let storage = LogStorage::open_with(dir.path(), 4096).unwrap();
    thread::scope(|scope| {
        for writer in 0..4 {
            let storage = &storage;
            scope.spawn(move || {
                for i in 0..200 {
                    let mut batch = WriteBatch::new();
                    // Both keys of a pair always land together, and each
                    // pair is overwritten often, so most of the log is dead.
                    let slot = i % 10;
                    batch
                        .put(format!("w{writer}/{slot}/a"), format!("{i}"))
                        .unwrap()
                        .put(format!("w{writer}/{slot}/b"), format!("{i}"))
                        .unwrap();
                    storage.write(batch).unwrap();
                }
            });
        }
        for _ in 0..2 {
            let storage = &storage;
            scope.spawn(move || {
                for _ in 0..100 {
                    let snapshot = storage.snapshot().unwrap();
                    let pairs = scan(&snapshot, KeyRange::all(), Direction::Forward);
                    assert_eq!(pairs.len() % 2, 0, "saw half of a batch");
                    for pair in pairs.chunks(2) {
                        assert_eq!(pair[0].1, pair[1].1, "saw half of a batch");
                    }
                }
            });
        }
        let storage = &storage;
        scope.spawn(move || {
            for _ in 0..30 {
                storage.compact().unwrap();
            }
        });
    });
    storage.compact().unwrap();
    let expected = all(&storage);
    assert_eq!(expected.len(), 80);
    // Slot `s` was last written in round `190 + s`.
    for (key, value) in &expected {
        let slot = key[3] - b'0';
        assert_eq!(value, &format!("{}", 190 + u32::from(slot)), "{key:?}");
    }
    drop(storage);
    assert_eq!(all(&open(&dir)), expected);
}

#[test]
fn compaction_behaves_like_the_reference_model() {
    let dir = TempDir::new().unwrap();
    let model = MemoryStorage::new();
    let mut storage = LogStorage::open_with(dir.path(), 300).unwrap();
    let mut rng = XorShift(0xC0DE);
    let mut held: Option<(LogSnapshot, MemorySnapshot)> = None;

    for round in 0..600 {
        let mut batch = WriteBatch::new();
        for _ in 0..=rng.below(4) {
            let key = format!("k{:02}", rng.below(30));
            if rng.below(4) == 0 {
                batch.delete(key).unwrap();
            } else {
                batch.put(key, format!("v{round}")).unwrap();
            }
        }
        assert_eq!(
            storage.write(batch.clone()).unwrap(),
            model.write(batch).unwrap()
        );
        match rng.below(20) {
            0 => {
                storage.compact().unwrap();
            }
            1 => held = Some((storage.snapshot().unwrap(), model.snapshot().unwrap())),
            2 => held = None,
            3 => {
                held = None;
                drop(storage);
                storage = LogStorage::open_with(dir.path(), 300).unwrap();
            }
            _ => {}
        }
        if let Some((ours, theirs)) = &held {
            assert_eq!(
                scan(ours, KeyRange::all(), Direction::Forward),
                scan(theirs, KeyRange::all(), Direction::Forward),
                "round {round}, snapshot at {}",
                ours.seq()
            );
        }
        if round % 10 == 0 {
            assert_eq!(all(&storage), all(&model), "round {round}");
        }
    }
    drop(held);
    storage.compact().unwrap();
    drop(storage);
    assert_eq!(all(&open(&dir)), all(&model));
}
