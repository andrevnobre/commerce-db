//! The storage against its reference model, under generated histories.
//!
//! Each case is a sequence of actions — writes, reads, snapshots, rewrites,
//! reopening, crashes and injected faults — applied to a [`LogStorage`] and to
//! a [`MemoryStorage`], whose answers must agree. When a case fails, proptest
//! shrinks it to the shortest history that still fails.
//!
//! Cases default to 64; set `PROPTEST_CASES` for a longer run. A failing case
//! is saved under `proptest-regressions/` and replayed first from then on;
//! the file is meant to be committed.

use std::path::Path;

use proptest::prelude::*;
use tempfile::TempDir;

use super::crash_tests::{contents, cut, log_len, open, survivors, zero};
use super::*;
use crate::fault::{self, Point};
use crate::{MemorySnapshot, MemoryStorage, Snapshot};

#[derive(Debug, Clone)]
enum Action {
    /// A batch of puts (with the length of the value) and deletions over a
    /// few keys.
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
    Compact,
    Reopen,
    /// A crash with the log cut somewhere in what was written since the last
    /// rewrite or reopening, at this fraction of it.
    Crash(u16),
    /// The same crash, with the torn record's bytes arrived as zeros.
    Tear(u16),
    /// A fault at `Point`, then the operation that reaches it.
    Fault(Point),
}

const KEYS: u8 = 12;

fn key(key: u8) -> Bytes {
    Bytes::from(format!("k{:02}", key % KEYS))
}

fn action() -> impl Strategy<Value = Action> {
    let op = (0..KEYS, prop::option::weighted(0.75, 0..40u8));
    let point = prop::sample::select(vec![
        Point::WalWrite,
        Point::WalSync,
        Point::SegmentHeader,
        Point::CompactWrite,
        Point::CompactSync,
        Point::CompactRename,
        Point::CompactDirSync,
        Point::CompactSwap,
        Point::CompactRetire,
        Point::RemoveFile,
    ]);
    prop_oneof![
        12 => prop::collection::vec(op, 0..4).prop_map(Action::Write),
        2 => (0..KEYS).prop_map(Action::Get),
        2 => (0..KEYS, 0..KEYS, any::<bool>())
            .prop_map(|(from, to, reverse)| Action::Scan { from, to, reverse }),
        1 => Just(Action::TakeSnapshot),
        1 => any::<usize>().prop_map(Action::DropSnapshot),
        2 => (any::<usize>(), any::<bool>())
            .prop_map(|(which, reverse)| Action::ReadSnapshot { which, reverse }),
        2 => Just(Action::Compact),
        1 => Just(Action::Reopen),
        1 => any::<u16>().prop_map(Action::Crash),
        1 => any::<u16>().prop_map(Action::Tear),
        2 => point.prop_map(Action::Fault),
    ]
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

/// A storage and its model, run side by side.
struct Run {
    dir: TempDir,
    storage: Option<LogStorage>,
    model: MemoryStorage,
    /// Every batch the model holds, with where its record ends in the log,
    /// or 0 if a cut can no longer reach it.
    written: Vec<(WriteBatch, u64)>,
    /// How long the log was at the last rewrite or reopening. Cuts are taken
    /// above it (see `crash_tests`).
    floor: u64,
    /// Snapshots taken from both, in step.
    snapshots: Vec<(LogSnapshot, MemorySnapshot)>,
    /// A batch whose sync failed: never acknowledged, it may or may not come
    /// back, and the log refuses writes until reopened.
    unconfirmed: Option<(WriteBatch, u64)>,
}

impl Run {
    fn new() -> Run {
        let dir = TempDir::new().unwrap();
        let storage = Some(open(dir.path()));
        Run {
            dir,
            storage,
            model: MemoryStorage::new(),
            written: Vec::new(),
            floor: 0,
            snapshots: Vec::new(),
            unconfirmed: None,
        }
    }

    fn dir(&self) -> &Path {
        self.dir.path()
    }

    fn storage(&self) -> &LogStorage {
        self.storage.as_ref().unwrap()
    }

    fn apply(&mut self, action: &Action) {
        match action {
            Action::Write(ops) => self.write(ops, None),
            Action::Get(k) => {
                let (ours, theirs) = (self.storage(), &self.model);
                assert_eq!(
                    ours.snapshot().unwrap().get(&key(*k)).unwrap(),
                    theirs.snapshot().unwrap().get(&key(*k)).unwrap()
                );
            }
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
                    assert_eq!(
                        scan(ours, &KeyRange::all(), *reverse),
                        scan(theirs, &KeyRange::all(), *reverse)
                    );
                }
            }
            Action::Compact => self.compact(None),
            Action::Reopen => self.restart(None),
            Action::Crash(fraction) => self.restart(Some((*fraction, false))),
            Action::Tear(fraction) => self.restart(Some((*fraction, true))),
            Action::Fault(point) => match point {
                Point::WalWrite | Point::WalSync | Point::SegmentHeader => {
                    self.write(&[(0, Some(39)), (1, Some(39))], Some(*point))
                }
                _ => self.compact(Some(*point)),
            },
        }
    }

    fn write(&mut self, ops: &[(u8, Option<u8>)], fault: Option<Point>) {
        let mut batch = WriteBatch::new();
        for (k, value) in ops {
            match value {
                Some(len) => batch.put(key(*k), "v".repeat(*len as usize + 1)),
                None => batch.delete(key(*k)),
            }
            .unwrap();
        }
        if let Some(point) = fault {
            fault::arm(point);
        }
        let result = self.storage().write(batch.clone());
        let hit = fault.is_some() && !fault::disarm();

        if self.unconfirmed.is_some() {
            assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
            return;
        }
        match (hit.then_some(fault).flatten(), result) {
            (None, Ok(seq)) => {
                assert_eq!(seq, self.model.write(batch.clone()).unwrap());
                if !batch.is_empty() {
                    self.written.push((batch, log_len(self.dir())));
                }
            }
            (Some(Point::WalSync), Err(Error::Failed(_))) => {
                self.unconfirmed = Some((batch, log_len(self.dir())));
            }
            (Some(Point::WalWrite | Point::SegmentHeader), Err(Error::Io(_))) => {}
            (fault, result) => panic!("write with fault {fault:?} returned {result:?}"),
        }
        assert_eq!(contents(self.storage()), contents(&self.model));
    }

    fn compact(&mut self, fault: Option<Point>) {
        if let Some(point) = fault {
            fault::arm(point);
        }
        let result = self.storage().compact();
        let hit = fault.is_some() && !fault::disarm();
        if self.unconfirmed.is_some() {
            assert!(result.is_err(), "a failed log refuses to compact");
        } else if hit {
            assert!(result.is_err(), "{fault:?}");
        } else {
            result.unwrap();
        }
        // Whether or not it took effect, a rewrite may have replaced what a
        // cut below this point would need.
        self.raise_floor();
        assert_eq!(contents(self.storage()), contents(&self.model));
    }

    fn raise_floor(&mut self) {
        self.floor = log_len(self.dir());
        for (_, end) in &mut self.written {
            *end = 0;
        }
    }

    /// Closes the storage, cutting the log as a crash would if `crash` says
    /// where, and opens it again.
    fn restart(&mut self, crash: Option<(u16, bool)>) {
        self.snapshots.clear();
        self.storage = None;

        let len = log_len(self.dir());
        let at = match crash {
            None => len,
            Some((fraction, tear)) => {
                let span = len.saturating_sub(self.floor);
                let at = self.floor + span * u64::from(fraction) / u64::from(u16::MAX);
                let torn_end = self
                    .written
                    .iter()
                    .chain(&self.unconfirmed)
                    .map(|(_, end)| *end)
                    .find(|end| *end > at);
                let zeroed = match torn_end {
                    Some(end) if tear => zero(self.dir(), at, end),
                    _ => false,
                };
                if !zeroed {
                    cut(self.dir(), at);
                }
                at
            }
        };

        self.storage = Some(open(self.dir()));
        let recovered = contents(self.storage());
        self.written.retain(|(_, end)| *end <= at);
        if let Some((batch, end)) = self.unconfirmed.take() {
            // Never acknowledged, so either answer is right, if it was not
            // cut off. Its sequence number tells which one recovery gave: its
            // contents may change nothing.
            let seq = self.storage().snapshot().unwrap().seq();
            if end <= at && seq.get() > self.written.len() as u64 {
                self.written.push((batch, end));
            }
        }
        self.model = survivors(&self.written, u64::MAX);
        assert_eq!(
            recovered,
            contents(&self.model),
            "recovered from a cut at {at}"
        );
        assert_eq!(
            self.storage().snapshot().unwrap().seq(),
            self.model.snapshot().unwrap().seq()
        );
        self.raise_floor();
    }
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(64)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    #[test]
    fn behaves_like_the_reference_model(actions in prop::collection::vec(action(), 1..80)) {
        let mut run = Run::new();
        for action in &actions {
            run.apply(action);
        }
        run.restart(None);
    }
}
