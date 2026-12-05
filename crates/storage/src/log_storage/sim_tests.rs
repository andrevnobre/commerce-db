//! Crashes through the simulated file system, under generated histories.
//!
//! The byte-cut tests (`crash_tests`) crash the log at every byte, but only
//! as a prefix of what was appended, and never in the middle of a rewrite.
//! Here the storage runs on a [`SimFs`], and a crash is a power cut: what
//! was synced stays, and every unsynced change to a file or a directory may
//! be lost, kept or torn, independently. A crash can also come in the middle
//! of a write or a rewrite, after any number of its changes.
//!
//! After every crash, the storage must reopen with every acknowledged batch,
//! and the batch in flight either whole or absent.

use proptest::prelude::*;

use super::*;
use crate::vfs::{Dir, SimFs};
use crate::{MemoryStorage, Snapshot};

/// Segments small enough that a few dozen batches span several, so rewrites
/// have closed segments to work on.
const SEGMENT_SIZE: u64 = 300;

const KEYS: u8 = 10;

#[derive(Debug, Clone)]
enum Action {
    /// A batch of puts (with the length of the value) and deletions.
    Write(Vec<(u8, Option<u8>)>),
    Compact,
    Reopen,
    /// A power cut between operations.
    Crash(u64),
    /// A power cut after `changes` more changes on disk, in the middle of a
    /// write.
    CrashDuringWrite {
        ops: Vec<(u8, Option<u8>)>,
        changes: u8,
        seed: u64,
    },
    /// The same, in the middle of a rewrite.
    CrashDuringCompact {
        changes: u8,
        seed: u64,
    },
}

fn ops() -> impl Strategy<Value = Vec<(u8, Option<u8>)>> {
    prop::collection::vec((0..KEYS, prop::option::weighted(0.75, 0..60u8)), 1..4)
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        10 => ops().prop_map(Action::Write),
        2 => Just(Action::Compact),
        1 => Just(Action::Reopen),
        1 => any::<u64>().prop_map(Action::Crash),
        2 => (ops(), 0..8u8, any::<u64>())
            .prop_map(|(ops, changes, seed)| Action::CrashDuringWrite { ops, changes, seed }),
        2 => (0..24u8, any::<u64>())
            .prop_map(|(changes, seed)| Action::CrashDuringCompact { changes, seed }),
    ]
}

fn batch(ops: &[(u8, Option<u8>)]) -> WriteBatch {
    let mut batch = WriteBatch::new();
    for (k, value) in ops {
        let key = Bytes::from(format!("k{:02}", k % KEYS));
        match value {
            Some(len) => batch.put(key, "v".repeat(*len as usize + 1)),
            None => batch.delete(key),
        }
        .unwrap();
    }
    batch
}

fn contents<S: Storage>(storage: &S) -> Vec<(Bytes, Bytes)> {
    storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect::<Result<_>>()
        .unwrap()
}

/// A storage on a simulated disk, and the batches it acknowledged.
struct Run {
    fs: SimFs,
    dir: Dir,
    storage: Option<LogStorage>,
    acked: Vec<WriteBatch>,
    /// What the acknowledged batches leave.
    model: MemoryStorage,
}

impl Run {
    fn new() -> Run {
        let fs = SimFs::new();
        let dir = Dir::new(std::sync::Arc::new(fs.clone()), "/db");
        let storage = Some(LogStorage::open_with(&dir, SEGMENT_SIZE).unwrap());
        Run {
            fs,
            dir,
            storage,
            acked: Vec::new(),
            model: MemoryStorage::new(),
        }
    }

    fn storage(&self) -> &LogStorage {
        self.storage.as_ref().unwrap()
    }

    fn apply(&mut self, action: &Action) {
        match action {
            Action::Write(ops) => {
                let batch = batch(ops);
                self.storage().write(batch.clone()).unwrap();
                self.ack(batch);
                assert_eq!(contents(self.storage()), contents(&self.model));
            }
            Action::Compact => {
                self.storage().compact().unwrap();
                assert_eq!(contents(self.storage()), contents(&self.model));
            }
            Action::Reopen => self.restart(None, None),
            Action::Crash(seed) => self.restart(Some(*seed), None),
            Action::CrashDuringWrite { ops, changes, seed } => {
                let batch = batch(ops);
                self.fs.crash_after(u64::from(*changes));
                let in_flight = match self.storage().write(batch.clone()) {
                    Ok(_) => {
                        self.ack(batch);
                        None
                    }
                    Err(_) => Some(batch),
                };
                self.restart(Some(*seed), in_flight);
            }
            Action::CrashDuringCompact { changes, seed } => {
                self.fs.crash_after(u64::from(*changes));
                // Whether it finished or not, it changes no answer.
                let _ = self.storage().compact();
                self.restart(Some(*seed), None);
            }
        }
    }

    fn ack(&mut self, batch: WriteBatch) {
        self.model.write(batch.clone()).unwrap();
        self.acked.push(batch);
    }

    /// Closes the storage, cutting the power first if `crash` gives a seed,
    /// and opens it again. `in_flight` is a batch whose write failed: never
    /// acknowledged, it may come back or not, but only whole.
    fn restart(&mut self, crash: Option<u64>, in_flight: Option<WriteBatch>) {
        self.storage = None;
        if let Some(seed) = crash {
            self.fs.crash(seed);
        }
        let storage = LogStorage::open_with(&self.dir, SEGMENT_SIZE)
            .unwrap_or_else(|error| panic!("reopening after a crash: {error}"));
        let seq = storage.snapshot().unwrap().seq().get();
        let acked = self.acked.len() as u64;
        match in_flight {
            Some(batch) if seq == acked + 1 => self.ack(batch),
            _ => assert_eq!(seq, acked, "acknowledged batches lost or invented"),
        }
        assert_eq!(contents(&storage), contents(&self.model));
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
    fn every_acknowledged_batch_survives_a_power_cut(
        actions in prop::collection::vec(action(), 1..60)
    ) {
        let mut run = Run::new();
        for action in &actions {
            run.apply(action);
        }
        run.restart(Some(0), None);
    }
}
