use std::fs;
use std::sync::atomic::AtomicUsize;
use std::thread;

use tempfile::TempDir;

use super::*;
use crate::LogStorage;

/// Memtables of a few hundred bytes, so a handful of writes flushes.
fn tiny(background: bool) -> LsmOptions {
    LsmOptions {
        memtable_size: 256,
        table: TableOptions {
            block_size: 128,
            ..TableOptions::default()
        },
        background,
        ..LsmOptions::default()
    }
}

fn open_with(dir: &TempDir, options: LsmOptions) -> LsmStorage {
    LsmStorage::open_with(&Dir::real(dir.path()), options).unwrap()
}

fn open(dir: &TempDir) -> LsmStorage {
    open_with(dir, tiny(false))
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

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn tables(dir: &TempDir) -> usize {
    names(dir.path())
        .iter()
        .filter(|name| name.ends_with(".sst"))
        .count()
}

#[test]
fn reads_back_writes_through_flushes_and_reopening() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open(&dir);
        assert_eq!(storage.get(b"k").unwrap(), None);
        for i in 0..50 {
            storage.put("k", format!("v{i}")).unwrap();
            storage
                .put(format!("other/{i:02}"), "x".repeat(20))
                .unwrap();
        }
        storage.put("gone", "x").unwrap();
        storage.delete("gone").unwrap();
        assert!(
            storage.stats().unwrap().written.flushed > 0,
            "small memtables flush"
        );
        assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v49")));
        assert_eq!(storage.get(b"gone").unwrap(), None);
    }
    let storage = open(&dir);
    assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v49")));
    assert_eq!(storage.get(b"gone").unwrap(), None);
    assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(102));
    assert_eq!(storage.put("k", "v50").unwrap(), SeqNo::new(103));
    assert_eq!(all(&storage).len(), 51);
}

#[test]
fn empty_batch_returns_the_latest_sequence() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("a", "1").unwrap();
    assert_eq!(storage.write(WriteBatch::new()).unwrap(), SeqNo::new(1));
    storage.flush().unwrap();
    drop(storage);
    let storage = open(&dir);
    assert_eq!(storage.write(WriteBatch::new()).unwrap(), SeqNo::new(1));
}

#[test]
fn a_snapshot_reads_the_same_through_flushes() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("stock", "10").unwrap();
    let before = storage.snapshot().unwrap();
    for stock in (0..30).rev() {
        storage.put("stock", stock.to_string()).unwrap();
        storage
            .put(format!("filler/{stock:02}"), "y".repeat(30))
            .unwrap();
    }
    storage.delete("stock").unwrap();
    storage.flush().unwrap();

    assert_eq!(before.get(b"stock").unwrap(), Some(Bytes::from("10")));
    assert_eq!(all(&storage).len(), 30);
    assert_eq!(
        scan(&before, KeyRange::all(), Direction::Reverse),
        vec![(Bytes::from("stock"), Bytes::from("10"))]
    );
    assert_eq!(storage.get(b"stock").unwrap(), None);
}

#[test]
fn a_flush_keeps_one_version_per_key() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(
        &dir,
        LsmOptions {
            memtable_size: 1 << 20,
            ..tiny(false)
        },
    );
    for i in 0..100 {
        storage.put("price", i.to_string()).unwrap();
    }
    storage.flush().unwrap();
    let stats = storage.stats().unwrap();
    assert_eq!(stats.tables.iter().sum::<usize>(), 1);
    let version = storage.shared.read_state().unwrap().version.clone();
    let table = version.tables().next().unwrap();
    assert_eq!(table.meta.entries, 1);
    assert_eq!(storage.get(b"price").unwrap(), Some(Bytes::from("99")));
}

#[test]
fn scans_merge_memtables_and_tables_in_both_directions() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    // Spread versions of the same keys over several tables and the
    // memtable: puts, overwrites and deletions.
    for round in 0..4 {
        for key in ["a", "b", "c", "d", "e", "f"] {
            storage.put(key, format!("{key}{round}")).unwrap();
        }
        storage.delete(["b", "d", "f", "a"][round]).unwrap();
        if round < 3 {
            storage.flush().unwrap();
        }
    }
    let snapshot = storage.snapshot().unwrap();
    let pairs = |items: &[&str]| -> Vec<(Bytes, Bytes)> {
        items
            .iter()
            .map(|k| (Bytes::from(k.to_string()), Bytes::from(format!("{k}3"))))
            .collect()
    };
    assert_eq!(
        scan(&snapshot, KeyRange::all(), Direction::Forward),
        pairs(&["b", "c", "d", "e", "f"])
    );
    assert_eq!(
        scan(&snapshot, KeyRange::between("b", "e"), Direction::Reverse),
        pairs(&["d", "c", "b"])
    );
    let open_ends = KeyRange::new(Bound::Excluded("b".into()), Bound::Included("e".into()));
    assert_eq!(
        scan(&snapshot, open_ends.clone(), Direction::Forward),
        pairs(&["c", "d", "e"])
    );
    assert_eq!(
        scan(&snapshot, open_ends, Direction::Reverse),
        pairs(&["e", "d", "c"])
    );
    assert!(scan(&snapshot, KeyRange::between("e", "a"), Direction::Forward).is_empty());
}

#[test]
fn scans_lazily_across_chunks_while_writes_and_flushes_continue() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(&dir, tiny(true));
    let count = 3 * 256 + 7;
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
        assert_eq!(seen, expected, "{direction:?}");
    }
}

#[test]
fn the_log_keeps_only_what_is_not_flushed() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..40 {
        storage.put(format!("k{i:02}"), "z".repeat(40)).unwrap();
    }
    storage.flush().unwrap();
    // Every memtable is in a table: only the active segment is left.
    assert_eq!(
        names(&dir.path().join("wal")).len(),
        2,
        "LOCK and one segment"
    );
    storage.put("after", "flush").unwrap();
    drop(storage);
    let storage = open(&dir);
    assert_eq!(storage.get(b"after").unwrap(), Some(Bytes::from("flush")));
    assert_eq!(
        storage.get(b"k00").unwrap(),
        Some(Bytes::from("z".repeat(40)))
    );
}

#[test]
fn strays_from_an_unfinished_flush_are_removed() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open(&dir);
        storage.put("a", "1").unwrap();
        storage.flush().unwrap();
    }
    fs::write(dir.path().join(Manifest::table_name(99)), b"half a table").unwrap();
    fs::write(dir.path().join(manifest::TEMPORARY), b"half a manifest").unwrap();
    let storage = open(&dir);
    assert_eq!(tables(&dir), 1);
    assert!(!dir.path().join(manifest::TEMPORARY).exists());
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("1")));
}

#[test]
fn a_failed_flush_stops_writes_and_loses_nothing() {
    let dir = TempDir::new().unwrap();
    for point in [Point::FlushWrite, Point::ManifestWrite, Point::ManifestSync] {
        {
            let storage = open(&dir);
            storage.put(format!("{point:?}"), "kept").unwrap();
            fault::arm(point);
            assert!(
                matches!(storage.flush(), Err(Error::Failed(_))),
                "{point:?}"
            );
            assert!(!fault::disarm());
            assert!(matches!(storage.put("b", "2"), Err(Error::Failed(_))));
            // Reads still work.
            assert_eq!(
                storage.get(format!("{point:?}").as_bytes()).unwrap(),
                Some(Bytes::from("kept"))
            );
        }
        let storage = open(&dir);
        assert_eq!(
            storage.get(format!("{point:?}").as_bytes()).unwrap(),
            Some(Bytes::from("kept"))
        );
        storage.put("b", "2").unwrap();
    }
}

#[test]
fn damage_in_a_table_is_reported_not_served() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("price/1", "a-distinctive-value").unwrap();
    storage.put("price/2", "fine").unwrap();
    storage.flush().unwrap();
    drop(storage);

    let path = dir.path().join(Manifest::table_name(1));
    let mut data = fs::read(&path).unwrap();
    let at = data
        .windows(19)
        .position(|w| w == b"a-distinctive-value")
        .unwrap();
    data[at] ^= 0x01;
    fs::write(&path, data).unwrap();

    let storage = open_with(
        &dir,
        LsmOptions {
            block_cache: 0,
            ..tiny(false)
        },
    );
    assert!(matches!(storage.get(b"price/1"), Err(Error::Corruption(_))));
    let results: Vec<_> = storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect();
    assert!(matches!(results[..], [Err(Error::Corruption(_))]));
}

#[test]
fn a_missing_table_is_corruption() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open(&dir);
        storage.put("a", "1").unwrap();
        storage.flush().unwrap();
    }
    fs::remove_file(dir.path().join(Manifest::table_name(1))).unwrap();
    assert!(matches!(
        LsmStorage::open_with(&Dir::real(dir.path()), tiny(false)),
        Err(Error::Corruption(_))
    ));
}

#[test]
fn the_two_storages_refuse_each_others_directories() {
    let old = TempDir::new().unwrap();
    {
        let storage = LogStorage::open(old.path()).unwrap();
        storage.put("a", "1").unwrap();
    }
    let refused = LsmStorage::open(old.path()).unwrap_err();
    assert!(
        matches!(&refused, Error::InvalidInput(m) if m.contains("LogStorage")),
        "{refused}"
    );
    assert!(!old.path().join(manifest::NAME).exists(), "left as it was");

    let new = TempDir::new().unwrap();
    open(&new).put("a", "1").unwrap();
    assert!(matches!(
        LogStorage::open(new.path()),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn only_one_storage_opens_a_directory() {
    let dir = TempDir::new().unwrap();
    let first = open(&dir);
    assert!(matches!(
        LsmStorage::open_with(&Dir::real(dir.path()), tiny(false)),
        Err(Error::Io(_))
    ));
    drop(first);
    open(&dir);
}

#[test]
fn readers_and_writers_run_concurrently_with_backgroundes() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(&dir, tiny(true));
    thread::scope(|scope| {
        for writer in 0..4 {
            let storage = &storage;
            scope.spawn(move || {
                for i in 0..100 {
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
                for _ in 0..100 {
                    let snapshot = storage.snapshot().unwrap();
                    let forward = scan(&snapshot, KeyRange::all(), Direction::Forward);
                    // Every batch adds two new keys: a snapshot sees exactly
                    // the batches up to its sequence number.
                    assert_eq!(
                        forward.len() as u64,
                        2 * snapshot.seq().get(),
                        "saw a batch partly or not at all"
                    );
                    let mut reverse = scan(&snapshot, KeyRange::all(), Direction::Reverse);
                    reverse.reverse();
                    assert_eq!(forward, reverse);
                }
            });
        }
    });
    assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(400));
    assert_eq!(all(&storage).len(), 800);
    storage.flush().unwrap();
    let stats = storage.stats().unwrap();
    assert_eq!(stats.memtables, 1);
    assert!(stats.tables.iter().sum::<usize>() > 0);
    assert!(
        stats.written.compacted > 0,
        "compactions ran in the background"
    );
    drop(storage);
    assert_eq!(all(&open(&dir)).len(), 800);
}

#[test]
fn hot_reads_come_from_the_block_cache() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..20 {
        storage.put(format!("k{i:02}"), "v".repeat(30)).unwrap();
    }
    storage.flush().unwrap();
    // Compactions read around the cache: so far, nothing went through it.
    let before = storage.stats().unwrap().cache;
    assert_eq!((before.hits, before.misses, before.blocks), (0, 0, 0));
    for _ in 0..10 {
        storage.get(b"k05").unwrap().unwrap();
    }
    let cache = storage.stats().unwrap().cache;
    assert_eq!(cache.misses, 1);
    assert_eq!(cache.hits, 9);
}

#[test]
fn a_table_that_overlaps_nothing_below_moves_down_unwritten() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(
        &dir,
        LsmOptions {
            l0_trigger: 1,
            l1_size: 1 << 20,
            ..tiny(false)
        },
    );
    storage.put("a", "1").unwrap();
    storage.flush().unwrap();
    let stats = storage.stats().unwrap();
    assert_eq!(stats.tables[..2], [0, 1], "moved to level 1");
    assert_eq!(stats.written.compacted, 0, "without being rewritten");
    // The next one overlaps it, so it is merged.
    storage.put("a", "2").unwrap();
    storage.flush().unwrap();
    let stats = storage.stats().unwrap();
    assert_eq!(stats.tables[..2], [0, 1]);
    assert!(stats.written.compacted > 0);
    drop(storage);
    let storage = open(&dir);
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn compaction_keeps_reads_to_a_few_tables() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for round in 0..40 {
        for k in 0..20 {
            storage
                .put(format!("key/{k:02}"), format!("{round}-{}", "x".repeat(20)))
                .unwrap();
        }
        storage.delete(format!("key/{:02}", round % 20)).unwrap();
    }
    storage.compact().unwrap();
    let stats = storage.stats().unwrap();
    assert!(
        stats.tables[0] < 4,
        "level 0 below its trigger: {:?}",
        stats.tables
    );
    let total: usize = stats.tables.iter().sum();
    assert!(total < 20, "{:?}", stats.tables);
    // Every key was rewritten 40 times; what is left is about one version
    // of each.
    assert!(stats.table_bytes < 20 * 200, "{} bytes", stats.table_bytes);
    assert_eq!(all(&storage).len(), 19);
}

#[test]
fn a_deletion_keeps_hiding_a_key_in_a_frozen_memtable() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    storage.put("k", "v").unwrap();
    // Frozen, and not yet flushed: the put waits in an older memtable.
    {
        let mut writer = storage.shared.writer.lock().unwrap();
        storage.shared.freeze(&mut writer, false).unwrap();
    }
    storage.delete("k").unwrap();
    assert_eq!(storage.get(b"k").unwrap(), None);
    storage.flush().unwrap();
    assert_eq!(storage.get(b"k").unwrap(), None);
    drop(storage);
    assert_eq!(open(&dir).get(b"k").unwrap(), None);
}

#[test]
fn keys_born_and_deleted_in_the_memtable_leave_nothing() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(
        &dir,
        LsmOptions {
            memtable_size: 1 << 20,
            ..tiny(false)
        },
    );
    for i in 0..1000 {
        let mut batch = WriteBatch::new();
        batch.put(format!("rank/{i:04}"), "").unwrap();
        storage.write(batch).unwrap();
        storage.delete(format!("rank/{i:04}")).unwrap();
    }
    assert_eq!(storage.stats().unwrap().memtable_bytes, 0);
    assert!(all(&storage).is_empty());
}

/// Background threads, level 0 compacted at 2 tables; typed writes slow
/// down at 3 and stop at 4, bulk ones at 2 and 3.
fn pressured(dir: &TempDir, stall_timeout: Duration) -> LsmStorage {
    open_with(dir, pressured_options(stall_timeout))
}

fn pressured_options(stall_timeout: Duration) -> LsmOptions {
    {
        LsmOptions {
            l0_trigger: 2,
            normal: Thresholds {
                frozen_stop: usize::MAX,
                l0_slowdown: 3,
                l0_stop: 4,
                pending_slowdown: u64::MAX,
                pending_stop: u64::MAX,
            },
            bulk: Thresholds {
                frozen_stop: usize::MAX,
                l0_slowdown: 2,
                l0_stop: 3,
                pending_slowdown: u64::MAX,
                pending_stop: u64::MAX,
            },
            max_delay: Duration::from_millis(1),
            stall_timeout,
            ..tiny(true)
        }
    }
}

/// Stops the compaction thread and flushes `tables` tables into level 0.
fn fill_level_0(storage: &LsmStorage, tables: usize) {
    storage
        .shared
        .compaction_paused
        .store(true, Ordering::Relaxed);
    for i in 0..tables {
        storage.put(format!("fill/{i}"), "x").unwrap();
        storage.flush().unwrap();
    }
    assert_eq!(storage.stats().unwrap().tables[0], tables);
}

fn resume_compaction(storage: &LsmStorage) {
    storage
        .shared
        .compaction_paused
        .store(false, Ordering::Relaxed);
    storage.shared.notify();
}

#[test]
fn writes_wait_while_level_0_is_full_and_go_once_compaction_catches_up() {
    let dir = TempDir::new().unwrap();
    let storage = pressured(&dir, Duration::from_secs(10));
    fill_level_0(&storage, 4);
    thread::scope(|scope| {
        let waiting = scope.spawn(|| storage.put("late", "1"));
        thread::sleep(Duration::from_millis(100));
        assert!(!waiting.is_finished(), "a typed write waits at the stop");
        let resumed = std::time::Instant::now();
        resume_compaction(&storage);
        waiting.join().unwrap().unwrap();
        // Woken by the compaction, not by the stall timeout.
        assert!(resumed.elapsed() < Duration::from_secs(2));
    });
    let stats = storage.stats().unwrap();
    assert!(stats.tables[0] < 4);
    assert_eq!(stats.stalls.stopped, 1);
    assert_eq!(storage.get(b"late").unwrap(), Some(Bytes::from("1")));
}

#[test]
fn a_write_held_too_long_gives_up_having_written_nothing() {
    let dir = TempDir::new().unwrap();
    let storage = pressured(&dir, Duration::from_millis(200));
    fill_level_0(&storage, 4);
    let started = std::time::Instant::now();
    let result = storage.put("late", "1");
    assert!(matches!(result, Err(Error::Busy(_))), "{result:?}");
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(storage.get(b"late").unwrap(), None);
    assert_eq!(storage.stats().unwrap().stalls.busy, 1);
    // Empty batches are never held: they only ask whether writes go on.
    storage.write(WriteBatch::new()).unwrap();
}

#[test]
fn bulk_writes_stop_first_and_never_hold_up_typed_ones() {
    let dir = TempDir::new().unwrap();
    let storage = pressured(&dir, Duration::from_secs(10));
    fill_level_0(&storage, 3);
    thread::scope(|scope| {
        let bulk = scope.spawn(|| {
            let mut batch = WriteBatch::new();
            batch.put("import", "1").unwrap();
            storage.write_with(batch, Priority::Bulk)
        });
        thread::sleep(Duration::from_millis(100));
        assert!(!bulk.is_finished(), "bulk stops at 3 tables");
        // A typed write is only slowed down at 3, and the waiting bulk
        // write holds no lock it needs. Held up, it would wait the 10 s
        // stall timeout; the bound leaves room for a slow sync on a
        // shared CI runner, where 100 ms was once exceeded.
        let started = std::time::Instant::now();
        storage.put("price", "49").unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!bulk.is_finished());
        resume_compaction(&storage);
        bulk.join().unwrap().unwrap();
    });
    let stats = storage.stats().unwrap();
    assert_eq!((stats.stalls.stopped, stats.stalls.delayed), (1, 1));
}

/// What a quota on stored bytes reads (#86): each of three tenants' size,
/// from the indexes, within two blocks per table of its live keys and
/// values once compacted, and counting the old versions compaction has
/// not removed yet.
#[test]
fn approximate_size_follows_each_range_within_a_block_per_end_per_table() {
    let dir = TempDir::new().unwrap();
    let options = LsmOptions {
        memtable_size: 64 * 1024,
        table: TableOptions {
            block_size: 1024,
            ..TableOptions::default()
        },
        background: false,
        ..LsmOptions::default()
    };
    let storage = open_with(&dir, options);
    // Tenant 2 holds ten times what 1 and 3 hold.
    let sizes = [(b'1', 200), (b'2', 2_000), (b'3', 200)];
    // In batches of 100: one sync each.
    let write = |prefix: &str, count: usize, value: u8| {
        for chunk in (0..count).collect::<Vec<_>>().chunks(100) {
            let mut batch = WriteBatch::new();
            for i in chunk {
                batch
                    .put(format!("{prefix}/product/{i:06}"), vec![value; 100])
                    .unwrap();
            }
            storage.write(batch).unwrap();
        }
    };
    for &(tenant, count) in &sizes {
        write(&(tenant as char).to_string(), count, b'v');
    }
    let range = |tenant: u8| KeyRange::prefix(vec![tenant, b'/']);
    let exact = |storage: &LsmStorage, tenant| {
        scan(
            &storage.snapshot().unwrap(),
            range(tenant),
            Direction::Forward,
        )
        .iter()
        .map(|(k, v)| (k.len() + v.len()) as u64)
        .sum::<u64>()
    };

    storage.compact().unwrap();
    let tables_now = storage.stats().unwrap().tables.iter().sum::<usize>() as u64;
    for &(tenant, _) in &sizes {
        let truth = exact(&storage, tenant);
        let estimate = storage.approximate_size(&range(tenant)).unwrap();
        // Prefix compression makes blocks smaller than the raw bytes, and
        // each block carries a trailer and restart points.
        let slack = 2 * 1024 * tables_now + truth / 10;
        assert!(
            estimate.abs_diff(truth) <= slack,
            "tenant {}: estimate {estimate}, exact {truth}, slack {slack}",
            tenant as char
        );
    }
    // The big tenant reads as about ten times a small one.
    let big = storage.approximate_size(&range(b'2')).unwrap();
    let small = storage.approximate_size(&range(b'1')).unwrap();
    assert!((7..=13).contains(&(big / small)), "{big} vs {small}");

    // Rewriting every key doubles what is kept until compaction.
    write("1", 200, b'w');
    let before = storage.approximate_size(&range(b'1')).unwrap();
    assert!(before > small * 3 / 2, "{before} vs {small}");
    storage.compact().unwrap();
    // Compaction only removes the old versions where it merges them with
    // the new: what it has not reached still takes room, and counts.
    let after = storage.approximate_size(&range(b'1')).unwrap();
    assert!(after <= before, "{after} vs {before}");
    // A range nothing is in is empty, but for the blocks at its edge.
    assert!(storage.approximate_size(&range(b'9')).unwrap() <= 2 * 1024 * tables_now);
}

/// Group commit (#88): typed writes from many threads at once are logged
/// in groups, each write gets its own sequence number, every one is
/// visible once acknowledged, and all of them are there after a reopen.
#[test]
fn concurrent_typed_writes_commit_in_groups_and_survive_a_reopen() {
    let dir = TempDir::new().unwrap();
    let options = LsmOptions {
        background: true,
        ..LsmOptions::default()
    };
    let storage = open_with(&dir, options);
    let seqs = std::sync::Mutex::new(Vec::new());
    thread::scope(|scope| {
        for t in 0..8 {
            let (storage, seqs) = (&storage, &seqs);
            scope.spawn(move || {
                for i in 0..50 {
                    let key = format!("t{t}/k{i:03}");
                    let seq = storage.put(key.clone(), format!("v{i}")).unwrap();
                    // Visible as soon as it is acknowledged.
                    assert_eq!(
                        storage.get(key.as_bytes()).unwrap().unwrap(),
                        format!("v{i}")
                    );
                    seqs.lock().unwrap().push(seq);
                }
            });
        }
        // A bulk writer alongside: it goes alone, and never joins a group.
        let storage = &storage;
        scope.spawn(move || {
            for chunk in 0..5 {
                let mut batch = WriteBatch::new();
                for i in 0..200 {
                    batch
                        .put(format!("bulk/{chunk}/{i:03}"), vec![b'x'; 200])
                        .unwrap();
                }
                storage.write_with(batch, Priority::Bulk).unwrap();
            }
        });
    });
    let mut seqs = seqs.into_inner().unwrap();
    seqs.sort();
    seqs.dedup();
    assert_eq!(seqs.len(), 400, "every write has its own sequence number");
    drop(storage);
    let reopened = open_with(&dir, options);
    let all = all(&reopened);
    assert_eq!(all.len(), 400 + 5 * 200);
}

/// Fair backpressure (#88): under a slowdown, a writer is delayed in
/// proportion to its share of the recent writes, and a write already
/// admitted is not delayed again; a stop holds every writer alike.
#[test]
fn a_slowdown_delays_a_writer_by_its_share_and_a_stop_holds_everyone() {
    let dir = TempDir::new().unwrap();
    let storage = LsmStorage::open_with(
        &Dir::real(dir.path()),
        LsmOptions {
            max_delay: Duration::from_millis(200),
            ..pressured_options(Duration::from_millis(300))
        },
    )
    .unwrap();
    fill_level_0(&storage, 3);
    let timed = |share: f64| {
        let started = std::time::Instant::now();
        storage.admit_share(Priority::Normal, share).unwrap();
        started.elapsed()
    };
    // At 3 tables the slowdown is half way: 100 ms at a full share.
    let full = timed(1.0);
    let small = timed(0.01);
    assert!(full >= Duration::from_millis(90), "{full:?}");
    assert!(small < Duration::from_millis(10), "{small:?}");
    let started = std::time::Instant::now();
    let mut batch = WriteBatch::new();
    batch.put("admitted", "1").unwrap();
    storage.write_admitted(batch, Priority::Normal).unwrap();
    assert!(started.elapsed() < Duration::from_millis(50));
    // At the stop, a writer with no share at all still waits, and gives up.
    storage.put("fill/extra", "x").unwrap();
    storage.flush().unwrap();
    assert!(matches!(
        storage.admit_share(Priority::Normal, 0.0),
        Err(Error::Busy(_))
    ));
    resume_compaction(&storage);
}

fn batch(key: &str, value: &str) -> WriteBatch {
    let mut batch = WriteBatch::new();
    batch.put(key.to_owned(), value.to_owned()).unwrap();
    batch
}

#[test]
fn submitted_writes_share_a_sync_and_wait_for_it() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(&dir, tiny(true));
    let a = storage.submit(batch("a", "1"), Priority::Normal, None);
    assert!(a.in_line());
    // Not durable, so not in a snapshot yet.
    assert_eq!(storage.get(b"a").unwrap(), None);
    let link = a.link().unwrap();
    let b = storage.submit(batch("b", "2"), Priority::Normal, Some(&link));
    let sa = a.wait().unwrap();
    let sb = b.wait().unwrap();
    assert!(sb > sa, "logged in the order submitted");
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("1")));
    assert_eq!(storage.get(b"b").unwrap(), Some(Bytes::from("2")));
}

#[test]
fn a_write_chained_to_a_failed_one_fails_unwritten() {
    let dir = TempDir::new().unwrap();
    {
        let storage = open_with(&dir, tiny(true));
        // In the same group: a fails to be written (a full disk, say),
        // b read from it and fails too, c is independent and goes.
        let a = storage.submit(batch("a", "1"), Priority::Normal, None);
        let link = a.link().unwrap();
        let b = storage.submit(batch("b", "2"), Priority::Normal, Some(&link));
        let c = storage.submit(batch("c", "3"), Priority::Normal, None);
        fault::arm(Point::WalWrite);
        assert!(matches!(a.wait(), Err(Error::Io(_))));
        assert!(!fault::disarm());
        assert!(matches!(b.wait(), Err(Error::Io(_))));
        c.wait().unwrap();
        // In a later group: chained to a write already failed.
        let d = storage.submit(batch("d", "4"), Priority::Normal, Some(&link));
        assert!(matches!(d.wait(), Err(Error::Io(_))));
        // A write failure is not fatal: the storage goes on.
        storage.put("e", "5").unwrap();
        for (key, value) in [("a", None), ("b", None), ("c", Some("3")), ("d", None)] {
            assert_eq!(
                storage.get(key.as_bytes()).unwrap(),
                value.map(Bytes::from),
                "{key}"
            );
        }
    }
    // And the log agrees after a restart.
    let storage = open_with(&dir, tiny(true));
    assert_eq!(
        all(&storage)
            .into_iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>(),
        vec![Bytes::from("c"), Bytes::from("e")]
    );
}

#[test]
fn a_pending_write_dropped_unwaited_is_still_logged() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(&dir, tiny(true));
    let a = storage.submit(batch("a", "1"), Priority::Normal, None);
    let b = storage.submit(batch("b", "2"), Priority::Normal, None);
    drop(a);
    b.wait().unwrap();
    assert_eq!(storage.get(b"a").unwrap(), Some(Bytes::from("1")));
}

fn put_one(storage: &LsmStorage, key: &str) -> SeqNo {
    let mut batch = WriteBatch::new();
    batch.put(key.to_owned(), "x").unwrap();
    storage.write(batch).unwrap()
}

fn keys(storage: &LsmStorage) -> std::collections::BTreeSet<Vec<u8>> {
    all(storage)
        .into_iter()
        .map(|(key, _)| key.to_vec())
        .collect()
}

#[test]
fn a_backup_opens_as_the_storage_was_at_its_moment() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..50 {
        put_one(&storage, &format!("a{i:03}"));
    }
    storage.flush().unwrap();
    for i in 0..20 {
        put_one(&storage, &format!("b{i:03}"));
    }
    let backup = dir.path().join("backup");
    let seq = storage.backup_to(&Dir::real(&backup)).unwrap();
    for i in 0..20 {
        put_one(&storage, &format!("c{i:03}"));
    }

    let restored = LsmStorage::open(&backup).unwrap();
    assert_eq!(restored.snapshot().unwrap().seq(), seq);
    let expected: std::collections::BTreeSet<Vec<u8>> = (0..50)
        .map(|i| format!("a{i:03}").into_bytes())
        .chain((0..20).map(|i| format!("b{i:03}").into_bytes()))
        .collect();
    assert_eq!(
        keys(&restored),
        expected,
        "the writes after the backup are not in it"
    );
    // The original is untouched by the backup and keeps every write.
    assert_eq!(all(&storage).len(), 90);
}

#[test]
fn backups_taken_under_writes_and_compactions_hold_exactly_what_came_before() {
    let dir = TempDir::new().unwrap();
    let storage = open_with(&dir, tiny(true));
    let written = Mutex::new(Vec::new());
    let done = AtomicUsize::new(0);
    let taken = thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..400 {
                let key = format!("k{i:04}");
                let seq = put_one(&storage, &key);
                written.lock().unwrap().push((seq, key));
                done.fetch_add(1, Ordering::SeqCst);
            }
        });
        let mut taken = Vec::new();
        for n in 0..6 {
            // Each backup is taken after the writer has moved on, so the
            // backups see different moments whatever the machine's speed.
            while done.load(Ordering::SeqCst) < (n + 1) * 60 {
                thread::yield_now();
            }
            let path = dir.path().join(format!("backup-{n}"));
            let seq = storage.backup_to(&Dir::real(&path)).unwrap();
            taken.push((path, seq));
        }
        taken
    });

    let written = written.into_inner().unwrap();
    assert_eq!(written.len(), 400);
    let moments: std::collections::BTreeSet<_> = taken.iter().map(|(_, seq)| *seq).collect();
    assert!(moments.len() > 1, "every backup saw the same moment");
    for (path, seq) in taken {
        let restored = LsmStorage::open(&path).unwrap();
        assert_eq!(restored.snapshot().unwrap().seq(), seq);
        let expected: std::collections::BTreeSet<Vec<u8>> = written
            .iter()
            .filter(|(written_at, _)| *written_at <= seq)
            .map(|(_, key)| key.clone().into_bytes())
            .collect();
        assert_eq!(keys(&restored), expected, "backup at {seq:?}");
    }
    assert_eq!(keys(&storage).len(), 400);
}

#[test]
fn a_restore_holds_the_backup_and_refuses_an_existing_directory() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..30 {
        put_one(&storage, &format!("a{i:03}"));
    }
    storage.flush().unwrap();
    for i in 0..10 {
        put_one(&storage, &format!("b{i:03}"));
    }
    let backup = dir.path().join("backup");
    storage.backup_to(&Dir::real(&backup)).unwrap();
    drop(storage);

    let restored = dir.path().join("restored");
    let seen = LsmStorage::restore_into(&Dir::real(&backup), &Dir::real(&restored), |storage| {
        Ok::<_, Error>(keys(&storage))
    })
    .unwrap();
    assert_eq!(seen.len(), 40);
    assert_eq!(keys(&LsmStorage::open(&restored).unwrap()), seen);
    assert!(
        !names(&restored).contains(&"RESTORING".to_owned()),
        "a finished restore has no marker"
    );

    let again = LsmStorage::restore_into(&Dir::real(&backup), &Dir::real(&restored), |_| {
        Ok::<_, Error>(())
    });
    assert!(
        again.is_err(),
        "a restore never writes into an existing directory"
    );
}

#[test]
fn a_restore_that_does_not_finish_is_refused_by_open() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    put_one(&storage, "a");
    let backup = dir.path().join("backup");
    storage.backup_to(&Dir::real(&backup)).unwrap();
    drop(storage);

    let restored = dir.path().join("restored");
    let result = LsmStorage::restore_into(&Dir::real(&backup), &Dir::real(&restored), |_| {
        Err::<(), _>(Error::InvalidInput("the caller gave up".to_owned()))
    });
    assert!(result.is_err());
    let refused = LsmStorage::open(&restored).unwrap_err().to_string();
    assert!(refused.contains("did not finish"), "{refused}");
}

#[test]
fn a_directory_with_files_but_no_manifest_is_not_opened_as_an_empty_storage() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..30 {
        put_one(&storage, &format!("a{i:03}"));
    }
    storage.flush().unwrap();
    let backup = dir.path().join("backup");
    storage.backup_to(&Dir::real(&backup)).unwrap();
    drop(storage);
    fs::remove_file(backup.join("MANIFEST")).unwrap();

    let refused = LsmStorage::open(&backup).unwrap_err().to_string();
    assert!(refused.contains("no MANIFEST"), "{refused}");
    let not_a_backup = LsmStorage::restore_into(
        &Dir::real(&backup),
        &Dir::real(dir.path().join("x")),
        |_| Ok::<_, Error>(()),
    );
    assert!(
        not_a_backup.is_err(),
        "only a finished backup can be restored"
    );
    assert!(!dir.path().join("x").exists(), "nothing is created for it");
}

#[test]
fn a_restored_copy_changes_nothing_in_the_backup() {
    let dir = TempDir::new().unwrap();
    let storage = open(&dir);
    for i in 0..20 {
        put_one(&storage, &format!("a{i:03}"));
    }
    let backup = dir.path().join("backup");
    storage.backup_to(&Dir::real(&backup)).unwrap();
    drop(storage);

    let restored_dir = dir.path().join("restored");
    LsmStorage::restore_into(&Dir::real(&backup), &Dir::real(&restored_dir), |storage| {
        for i in 0..40 {
            put_one(&storage, &format!("z{i:03}"));
        }
        storage.flush().unwrap();
        Ok::<_, Error>(())
    })
    .unwrap();
    assert_eq!(keys(&LsmStorage::open(&restored_dir).unwrap()).len(), 60);
    assert_eq!(
        keys(&LsmStorage::open(&backup).unwrap()).len(),
        20,
        "the backup is what it was"
    );
}

#[test]
fn scheduled_backups_open_and_stop_with_the_storage() {
    let dir = TempDir::new().unwrap();
    let mut storage = open_with(&dir, tiny(true));
    let into = dir.path().join("backups");
    storage
        .schedule_backups(BackupSchedule {
            into: Dir::real(&into),
            every: Duration::from_millis(20),
            keep: 100,
            after_tick: None,
        })
        .unwrap();
    for i in 0..30 {
        put_one(&storage, &format!("k{i:03}"));
        thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while storage.backups().taken < 2 {
        assert!(
            Instant::now() < deadline,
            "no backups: {:?}",
            storage.backups()
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(storage.backups().last_error, None);
    // A backup is finished once its MANIFEST is written, the last file. The
    // one being copied right now has a directory but no MANIFEST yet.
    let finished: Vec<String> = names(&into)
        .into_iter()
        .filter(|name| into.join(name).join("MANIFEST").exists())
        .collect();
    assert!(finished.len() >= 2, "{finished:?}");
    assert!(finished.iter().all(|name| name.starts_with("backup-")));
    // The newest finished backup opens, and holds a prefix of what was written.
    let newest = LsmStorage::open(into.join(finished.last().unwrap())).unwrap();
    assert!(all(&newest).len() <= 30);
    // Dropping the storage stops the backup thread; this returns.
    drop(storage);
}

#[test]
fn a_tick_with_nothing_new_takes_no_backup() {
    let dir = TempDir::new().unwrap();
    let mut storage = open_with(&dir, tiny(true));
    storage
        .schedule_backups(BackupSchedule {
            into: Dir::real(dir.path().join("backups")),
            every: Duration::from_millis(10),
            keep: 100,
            after_tick: None,
        })
        .unwrap();
    put_one(&storage, "a");
    let deadline = Instant::now() + Duration::from_secs(10);
    while storage.backups().taken < 1 {
        assert!(Instant::now() < deadline, "no backup was taken");
        thread::sleep(Duration::from_millis(5));
    }
    let before = storage.backups().taken;
    // Many ticks pass with no write: none of them takes a backup.
    thread::sleep(Duration::from_millis(200));
    assert_eq!(storage.backups().taken, before);
}

#[test]
fn a_failed_after_tick_is_retried_on_the_next_tick_even_without_a_backup() {
    use std::sync::atomic::Ordering;

    use crate::AfterTick;

    let dir = TempDir::new().unwrap();
    let mut storage = open_with(&dir, tiny(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let hook: AfterTick = Arc::new(move |_| {
        if seen.fetch_add(1, Ordering::SeqCst) < 2 {
            Err("the store is down".to_owned())
        } else {
            Ok(())
        }
    });
    storage
        .schedule_backups(BackupSchedule {
            into: Dir::real(dir.path().join("backups")),
            every: Duration::from_millis(10),
            keep: 100,
            after_tick: Some(hook),
        })
        .unwrap();
    // No write at all: the hook still runs on every tick.
    let deadline = Instant::now() + Duration::from_secs(10);
    while calls.load(Ordering::SeqCst) < 3 {
        assert!(
            Instant::now() < deadline,
            "the hook ran {} times",
            calls.load(Ordering::SeqCst)
        );
        thread::sleep(Duration::from_millis(5));
    }
    // The third call succeeded, so the error of the first two is cleared.
    while storage.backups().last_error.is_some() {
        assert!(Instant::now() < deadline, "{:?}", storage.backups());
        thread::sleep(Duration::from_millis(5));
    }
    // The hook ran on ticks that took no backup, and the storage did not
    // take one for each of them.
    let taken = storage.backups().taken;
    thread::sleep(Duration::from_millis(100));
    assert_eq!(storage.backups().taken, taken);
}
