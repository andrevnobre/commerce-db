//! The LSM storage against its reference model, under generated histories
//! on a simulated disk.
//!
//! Each case is a sequence of writes, reads, scans, snapshots, flushes,
//! compactions, reopenings, injected faults and power cuts — between
//! operations, or after any number of changes inside a write, a flush or a
//! compaction. Memtables are a few hundred bytes, levels a few hundred
//! more, and flushes and compactions run on the writing thread, so they
//! happen every few writes, reach several levels, and a seed always gives
//! the same history.
//!
//! Every read must agree with a [`MemoryStorage`] holding the acknowledged
//! batches; after a crash, every acknowledged batch must be back, and the
//! one in flight whole or absent. After every write, no level may need a
//! compaction any more — the number of tables stays bounded — and the
//! tables of each level below 0 must cover separate key ranges.

use proptest::prelude::*;

use super::*;
use crate::vfs::SimFs;
use crate::{MemorySnapshot, MemoryStorage};

const KEYS: u8 = 12;

#[derive(Debug, Clone)]
enum Action {
    /// A batch of puts (with the length of the value) and deletions.
    Write(Vec<(u8, Option<u8>)>),
    Get(u8),
    Scan {
        from: u8,
        to: u8,
        reverse: bool,
    },
    TakeSnapshot,
    DropSnapshot(usize),
    ReadSnapshot {
        which: usize,
        reverse: bool,
    },
    Flush,
    Compact,
    Reopen,
    /// A power cut between operations.
    Crash(u64),
    /// A power cut after `changes` more changes on disk, in the middle of a
    /// write, which may be flushing.
    CrashDuringWrite {
        ops: Vec<(u8, Option<u8>)>,
        changes: u8,
        seed: u64,
    },
    /// The same, in the middle of an explicit flush.
    CrashDuringFlush {
        changes: u8,
        seed: u64,
    },
    /// The same, in the middle of a flush and the compactions after it.
    CrashDuringCompact {
        changes: u8,
        seed: u64,
    },
    /// An error at one step of a flush or a compaction, then a reopening.
    Fault(Point),
}

fn ops() -> impl Strategy<Value = Vec<(u8, Option<u8>)>> {
    prop::collection::vec((0..KEYS, prop::option::weighted(0.75, 0..60u8)), 1..4)
}

fn action() -> impl Strategy<Value = Action> {
    let point = prop::sample::select(vec![
        Point::FlushWrite,
        Point::ManifestWrite,
        Point::ManifestSync,
        Point::RemoveFile,
        Point::LevelWrite,
        Point::LevelRemove,
    ]);
    prop_oneof![
        12 => ops().prop_map(Action::Write),
        2 => (0..KEYS).prop_map(Action::Get),
        2 => (0..KEYS, 0..KEYS, any::<bool>())
            .prop_map(|(from, to, reverse)| Action::Scan { from, to, reverse }),
        1 => Just(Action::TakeSnapshot),
        1 => any::<usize>().prop_map(Action::DropSnapshot),
        2 => (any::<usize>(), any::<bool>())
            .prop_map(|(which, reverse)| Action::ReadSnapshot { which, reverse }),
        2 => Just(Action::Flush),
        1 => Just(Action::Compact),
        1 => Just(Action::Reopen),
        1 => any::<u64>().prop_map(Action::Crash),
        2 => (ops(), 0..12u8, any::<u64>())
            .prop_map(|(ops, changes, seed)| Action::CrashDuringWrite { ops, changes, seed }),
        2 => (0..12u8, any::<u64>())
            .prop_map(|(changes, seed)| Action::CrashDuringFlush { changes, seed }),
        2 => (0..40u8, any::<u64>())
            .prop_map(|(changes, seed)| Action::CrashDuringCompact { changes, seed }),
        1 => point.prop_map(Action::Fault),
    ]
}

fn key(k: u8) -> Bytes {
    Bytes::from(format!("k{:02}", k % KEYS))
}

fn batch(ops: &[(u8, Option<u8>)]) -> WriteBatch {
    let mut batch = WriteBatch::new();
    for (k, value) in ops {
        match value {
            Some(len) => batch.put(key(*k), "v".repeat(*len as usize + 1)),
            None => batch.delete(key(*k)),
        }
        .unwrap();
    }
    batch
}

fn scan<S: Snapshot>(snapshot: &S, range: &KeyRange, reverse: bool) -> Vec<(Bytes, Bytes)> {
    let direction = if reverse {
        Direction::Reverse
    } else {
        Direction::Forward
    };
    snapshot
        .scan(range, direction)
        .collect::<Result<_>>()
        .unwrap()
}

fn contents<S: Storage>(storage: &S) -> Vec<(Bytes, Bytes)> {
    scan(&storage.snapshot().unwrap(), &KeyRange::all(), false)
}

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

/// No level needs a compaction, and each level below 0 is one sorted run.
fn check_levels(storage: &LsmStorage) {
    let manifest = storage.shared.manifest.lock().unwrap().clone();
    let scores = compaction::scores(&manifest, &options());
    assert!(
        scores.iter().all(|s| *s < 1.0),
        "left uncompacted: {scores:?}"
    );
    let version = storage.shared.read_state().unwrap().version.clone();
    for tables in &version.levels[1..] {
        for pair in tables.windows(2) {
            assert!(
                pair[0].meta.last_key < pair[1].meta.first_key,
                "overlapping tables in a level"
            );
        }
    }
}

/// A storage on a simulated disk, its model, and snapshots of both.
struct Run {
    fs: SimFs,
    dir: Dir,
    storage: Option<LsmStorage>,
    acked: usize,
    model: MemoryStorage,
    snapshots: Vec<(LsmSnapshot, MemorySnapshot)>,
}

impl Run {
    fn new() -> Run {
        let fs = SimFs::new();
        let dir = Dir::new(Arc::new(fs.clone()), "/db");
        let storage = Some(LsmStorage::open_with(&dir, options()).unwrap());
        Run {
            fs,
            dir,
            storage,
            acked: 0,
            model: MemoryStorage::new(),
            snapshots: Vec::new(),
        }
    }

    fn storage(&self) -> &LsmStorage {
        self.storage.as_ref().unwrap()
    }

    fn apply(&mut self, action: &Action) {
        match action {
            Action::Write(ops) => {
                let batch = batch(ops);
                let seq = self.storage().write(batch.clone()).unwrap();
                assert_eq!(seq, self.model.write(batch).unwrap());
                self.acked += 1;
                assert_eq!(contents(self.storage()), contents(&self.model));
                check_levels(self.storage());
            }
            Action::Get(k) => assert_eq!(
                self.storage().get(&key(*k)).unwrap(),
                self.model.get(&key(*k)).unwrap()
            ),
            Action::Scan { from, to, reverse } => {
                let range = KeyRange::between(key(*from), key(*to));
                assert_eq!(
                    scan(&self.storage().snapshot().unwrap(), &range, *reverse),
                    scan(&self.model.snapshot().unwrap(), &range, *reverse)
                );
            }
            Action::TakeSnapshot => {
                let ours = self.storage().snapshot().unwrap();
                let theirs = self.model.snapshot().unwrap();
                assert_eq!(ours.seq(), theirs.seq());
                self.snapshots.push((ours, theirs));
            }
            Action::DropSnapshot(which) => {
                if !self.snapshots.is_empty() {
                    let which = which % self.snapshots.len();
                    self.snapshots.swap_remove(which);
                }
            }
            Action::ReadSnapshot { which, reverse } => {
                if !self.snapshots.is_empty() {
                    let (ours, theirs) = &self.snapshots[which % self.snapshots.len()];
                    let range = KeyRange::all();
                    assert_eq!(scan(ours, &range, *reverse), scan(theirs, &range, *reverse));
                    for k in 0..KEYS {
                        assert_eq!(ours.get(&key(k)).unwrap(), theirs.get(&key(k)).unwrap());
                    }
                }
            }
            Action::Flush => {
                self.storage().flush().unwrap();
                assert_eq!(self.storage().stats().unwrap().memtables, 1);
                assert_eq!(contents(self.storage()), contents(&self.model));
            }
            Action::Compact => {
                self.storage().compact().unwrap();
                check_levels(self.storage());
                assert_eq!(contents(self.storage()), contents(&self.model));
            }
            Action::Reopen => self.restart(None, None),
            Action::Crash(seed) => self.restart(Some(*seed), None),
            Action::CrashDuringWrite { ops, changes, seed } => {
                let batch = batch(ops);
                self.fs.crash_after(u64::from(*changes));
                let in_flight = match self.storage().write(batch.clone()) {
                    Ok(seq) => {
                        assert_eq!(seq, self.model.write(batch).unwrap());
                        self.acked += 1;
                        None
                    }
                    Err(_) => Some(batch),
                };
                self.restart(Some(*seed), in_flight);
            }
            Action::CrashDuringFlush { changes, seed } => {
                self.fs.crash_after(u64::from(*changes));
                // Whether it finished or not, it changes no answer.
                let _ = self.storage().flush();
                self.restart(Some(*seed), None);
            }
            Action::CrashDuringCompact { changes, seed } => {
                self.fs.crash_after(u64::from(*changes));
                let _ = self.storage().compact();
                self.restart(Some(*seed), None);
            }
            Action::Fault(point) => {
                // Enough in the memtable for a flush to have work; for
                // RemoveFile, two old segments to remove; and for the
                // compaction points, tables in level 0 to compact once flushed.
                self.apply(&Action::Write(vec![(0, Some(59)), (1, Some(59))]));
                self.apply(&Action::Flush);
                self.apply(&Action::Write(vec![(2, Some(59)), (3, Some(59))]));
                if matches!(point, Point::LevelWrite | Point::LevelRemove) {
                    self.apply(&Action::Flush);
                    self.apply(&Action::Write(vec![(4, Some(59)), (5, Some(59))]));
                }
                fault::arm(*point);
                let result = match point {
                    Point::LevelWrite | Point::LevelRemove => self.storage().compact(),
                    _ => self.storage().flush(),
                };
                let hit = !fault::disarm();
                match point {
                    // Removing old segments or a compaction's inputs happens
                    // after the commit: the call still succeeds.
                    Point::RemoveFile | Point::LevelRemove => {
                        assert!(result.is_ok(), "{result:?}")
                    }
                    // A compaction whose every version is a deletion it may
                    // drop writes no table.
                    Point::LevelWrite if !hit => assert!(result.is_ok(), "{result:?}"),
                    _ => {
                        assert!(hit, "{point:?} not reached");
                        assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
                        assert!(matches!(
                            self.storage().put("x", "y"),
                            Err(Error::Failed(_))
                        ));
                    }
                }
                assert_eq!(contents(self.storage()), contents(&self.model));
                self.restart(None, None);
            }
        }
    }

    /// Closes the storage, cutting the power first if `crash` gives a seed,
    /// and opens it again. `in_flight` is a batch whose write failed: never
    /// acknowledged, it may come back or not, but only whole.
    fn restart(&mut self, crash: Option<u64>, in_flight: Option<WriteBatch>) {
        self.snapshots.clear();
        self.storage = None;
        if let Some(seed) = crash {
            self.fs.crash(seed);
        }
        let storage = LsmStorage::open_with(&self.dir, options())
            .unwrap_or_else(|error| panic!("reopening after a crash: {error}"));
        let seq = storage.snapshot().unwrap().seq().get();
        let acked = self.acked as u64;
        match in_flight {
            Some(batch) if seq == acked + 1 => {
                self.model.write(batch).unwrap();
                self.acked += 1;
            }
            _ => assert_eq!(seq, acked, "acknowledged batches lost or invented"),
        }
        assert_eq!(contents(&storage), contents(&self.model));
        let mut reverse = scan(&storage.snapshot().unwrap(), &KeyRange::all(), true);
        reverse.reverse();
        assert_eq!(reverse, contents(&self.model));
        self.storage = Some(storage);
    }
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(256)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    #[test]
    fn behaves_like_the_model_through_flushes_and_power_cuts(
        actions in prop::collection::vec(action(), 1..80)
    ) {
        let mut run = Run::new();
        for action in &actions {
            run.apply(action);
        }
        run.restart(Some(0), None);
    }
}
