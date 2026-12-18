//! Backups, restores and pruning on a simulated disk that stops at every step.
//!
//! Each test repeats one operation, cutting the machine off after 0, 1, 2 …
//! changes to the disk, until the operation finishes. After each cut the
//! machine reboots (keeping what was synced, deciding the rest by a seed),
//! and the test checks the same rule every time:
//!
//! - the source is whole: a backup or a restore never damages it;
//! - a directory that a reader takes as finished holds exactly the writes it
//!   should, and any other is refused.

use std::sync::Arc;

use super::backup::prune;
use super::manifest::Manifest;
use super::*;
use crate::vfs::SimFs;

/// Writes in the source each test starts from.
const SOURCE: usize = 40;

fn options() -> LsmOptions {
    LsmOptions {
        memtable_size: 200,
        max_frozen: 1,
        l0_trigger: 3,
        l1_size: 600,
        level_ratio: 2,
        levels: 4,
        table_size: 250,
        block_cache: 4096,
        table: TableOptions {
            block_size: 64,
            restart_interval: 2,
            ..TableOptions::default()
        },
        background: false,
        segment_size: 400,
        ..LsmOptions::default()
    }
}

fn key(i: usize) -> String {
    format!("k{i:03}")
}

fn value(i: usize) -> String {
    format!("v{i}")
}

/// The first `n` writes, as a scan of the storage returns them.
fn expected(n: usize) -> Vec<(Bytes, Bytes)> {
    (0..n)
        .map(|i| (Bytes::from(key(i)), Bytes::from(value(i))))
        .collect()
}

fn put(storage: &LsmStorage, i: usize) {
    let mut batch = WriteBatch::new();
    batch.put(key(i), value(i)).unwrap();
    storage.write(batch).unwrap();
}

fn contents(storage: &LsmStorage) -> Vec<(Bytes, Bytes)> {
    storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect::<Result<_>>()
        .unwrap()
}

/// A simulated disk, and a storage on it holding the first `SOURCE` writes.
fn source() -> (SimFs, Dir) {
    let fs = SimFs::new();
    let dir = Dir::new(Arc::new(fs.clone()), "/db");
    let storage = LsmStorage::open_with(&dir, options()).unwrap();
    for i in 0..SOURCE {
        put(&storage, i);
    }
    storage.compact().unwrap();
    drop(storage);
    (fs, dir)
}

/// Whether `dir` holds any file. A directory that does not exist holds none.
fn has_files(dir: &Dir) -> bool {
    dir.fs()
        .list(dir.path())
        .is_ok_and(|names| !names.is_empty())
}

/// Opens the finished storage in `dir`, and checks it holds the first `n`
/// writes.
fn assert_finished(dir: &Dir, n: usize) {
    let storage = LsmStorage::open_with(dir, options())
        .unwrap_or_else(|error| panic!("{} should open: {error}", dir.path().display()));
    assert_eq!(contents(&storage), expected(n), "{}", dir.path().display());
}

/// A directory with a MANIFEST is finished and must be whole. One without it
/// is not a backup: restoring it is refused, and so is opening it, unless it
/// holds nothing at all.
fn assert_whole_or_refused(fs: &SimFs, backup: &Dir, n: usize) {
    if Manifest::load(backup).unwrap().is_some() {
        assert_finished(backup, n);
        return;
    }
    let restored = Dir::new(Arc::new(fs.clone()), "/refused");
    assert!(
        LsmStorage::restore_into(backup, &restored, |_| Ok::<_, Error>(())).is_err(),
        "an unfinished backup must not restore"
    );
    if has_files(backup) {
        assert!(
            LsmStorage::open_with(backup, options()).is_err(),
            "an unfinished backup must not open"
        );
    }
}

#[test]
fn a_backup_cut_at_any_step_is_whole_or_refused() {
    let mut cuts = 0;
    for budget in 0.. {
        assert!(budget < 10_000, "the backup never finished");
        let (fs, dir) = source();
        let storage = LsmStorage::open_with(&dir, options()).unwrap();
        let backup = Dir::new(Arc::new(fs.clone()), "/backup");
        fs.crash_after(budget);
        let outcome = storage.backup_to(&backup);
        drop(storage);
        fs.crash(budget);

        let source = LsmStorage::open_with(&dir, options()).unwrap();
        assert_eq!(
            contents(&source),
            expected(SOURCE),
            "the source after cut {budget}"
        );
        drop(source);

        match outcome {
            Ok(_) => {
                // Finished before the cut landed: it survived the reboot.
                assert_finished(&backup, SOURCE);
                break;
            }
            Err(_) => {
                cuts += 1;
                assert_whole_or_refused(&fs, &backup, SOURCE);
            }
        }
    }
    assert!(
        cuts > 5,
        "only {cuts} steps were cut: the sweep is too short"
    );
}

#[test]
fn a_restore_cut_at_any_step_opens_whole_or_not_at_all() {
    let (fs, dir) = source();
    let storage = LsmStorage::open_with(&dir, options()).unwrap();
    let backup = Dir::new(Arc::new(fs.clone()), "/backup");
    storage.backup_to(&backup).unwrap();
    drop(storage);

    let mut cuts = 0;
    for budget in 0.. {
        assert!(budget < 10_000, "the restore never finished");
        let restored = Dir::new(Arc::new(fs.clone()), format!("/restored-{budget}"));
        fs.crash_after(budget);
        let outcome = LsmStorage::restore_into(&backup, &restored, |_| Ok::<_, Error>(()));
        fs.crash(budget);

        // A restore never touches the backup it reads from.
        assert_finished(&backup, SOURCE);
        // A restored directory opens only once the restore has finished, and
        // then it is whole. Opening an empty path would create a new storage,
        // so only look at directories that hold files.
        let opened = if has_files(&restored) {
            LsmStorage::open_with(&restored, options()).ok()
        } else {
            None
        };
        if let Some(storage) = opened {
            assert_eq!(
                contents(&storage),
                expected(SOURCE),
                "restore cut at {budget}"
            );
        }
        match outcome {
            Ok(()) => {
                assert_finished(&restored, SOURCE);
                break;
            }
            Err(_) => cuts += 1,
        }
    }
    assert!(
        cuts > 5,
        "only {cuts} steps were cut: the sweep is too short"
    );
}

#[test]
fn pruning_cut_at_any_step_keeps_the_newest_backup_and_finishes_later() {
    let mut cuts = 0;
    for budget in 0.. {
        assert!(budget < 10_000, "the pruning never finished");
        // An empty storage: each round adds ten new writes, so the k-th backup
        // holds exactly the first 10k.
        let fs = SimFs::new();
        let dir = Dir::new(Arc::new(fs.clone()), "/db");
        let storage = LsmStorage::open_with(&dir, options()).unwrap();
        let root = Dir::new(Arc::new(fs.clone()), "/backups");
        root.fs().create_dir_all(root.path()).unwrap();
        // Four finished backups, the k-th holding the first 10k writes, and
        // an unfinished copy older than all of them.
        let mut taken = Vec::new();
        for round in 1..=4 {
            for i in (round - 1) * 10..round * 10 {
                put(&storage, i);
            }
            let name = format!("backup-{round:020}");
            storage.backup_to(&root.child(&name)).unwrap();
            taken.push((name, round * 10));
        }
        drop(storage);
        root.fs()
            .create_dir(&root.join("backup-00000000000000000000"))
            .unwrap();

        fs.crash_after(budget);
        let outcome = prune(&root, 2);
        fs.crash(budget);

        // The newest backup is never deleted, and it is whole.
        let (newest, newest_n) = taken.last().unwrap();
        assert_finished(&root.child(newest), *newest_n);
        // Every backup still finished is whole.
        for (name, n) in &taken {
            let backup = root.child(name);
            if Manifest::load(&backup).unwrap().is_some() {
                assert_finished(&backup, *n);
            }
        }
        // Pruning again, with no cut, leaves exactly the two newest.
        prune(&root, 2).unwrap();
        let mut names: Vec<String> = root.fs().list(root.path()).unwrap();
        names.sort();
        let kept: Vec<String> = taken[2..].iter().map(|(name, _)| name.clone()).collect();
        assert_eq!(names, kept, "after pruning again, cut at {budget}");
        for (name, n) in &taken[2..] {
            assert_finished(&root.child(name), *n);
        }

        match outcome {
            Ok(_) => break,
            Err(_) => cuts += 1,
        }
    }
    assert!(
        cuts > 3,
        "only {cuts} steps were cut: the sweep is too short"
    );
}
