use std::fs;
use std::thread;

use tempfile::TempDir;

use super::*;
use crate::MemoryStorage;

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

    let path = wal::segment_path(dir.path(), SeqNo::new(1));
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
