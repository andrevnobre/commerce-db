//! An in-memory implementation of the storage contract.
//!
//! It exists to be the reference model: the durable implementations are
//! tested by checking that they behave exactly like this one. It also lets the
//! layers above start before the durable storage exists.
//!
//! It favours obviousness over speed. Every version of every key is kept
//! forever, nothing survives the process, and scans copy their results out
//! before returning.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockReadGuard};

use bytes::Bytes;

use crate::{Direction, Error, KeyRange, Op, Result, SeqNo, Snapshot, Storage, WriteBatch};

/// One write to a key: the value it set, or `None` for a deletion.
type Version = (SeqNo, Option<Bytes>);

#[derive(Debug, Default)]
struct State {
    /// Every key ever written, with all its versions in sequence order.
    keys: BTreeMap<Bytes, Vec<Version>>,
    /// Sequence number of the latest applied batch.
    last_seq: SeqNo,
}

impl State {
    /// The value `versions` held as of `seq`: the latest version at or before
    /// it. Within one batch the same key can appear several times with the
    /// same sequence number; the last one pushed wins, as batch order says.
    fn visible(versions: &[Version], seq: SeqNo) -> Option<&Bytes> {
        versions
            .iter()
            .rev()
            .find(|(version_seq, _)| *version_seq <= seq)
            .and_then(|(_, value)| value.as_ref())
    }
}

fn read(state: &RwLock<State>) -> Result<RwLockReadGuard<'_, State>> {
    state
        .read()
        .map_err(|_| Error::Failed("a writer panicked while holding the lock".into()))
}

/// Storage held entirely in memory. Not durable: everything is lost when it
/// is dropped.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage {
    state: Arc<RwLock<State>>,
}

impl MemoryStorage {
    /// Creates an empty storage.
    pub fn new() -> Self {
        Self::default()
    }
}

impl Storage for MemoryStorage {
    type Snapshot = MemorySnapshot;

    fn write(&self, batch: WriteBatch) -> Result<SeqNo> {
        let mut state = self
            .state
            .write()
            .map_err(|_| Error::Failed("a writer panicked while holding the lock".into()))?;
        if batch.is_empty() {
            return Ok(state.last_seq);
        }
        // Everything below is infallible, so the batch is applied entirely or,
        // if we never get here, not at all. Readers cannot observe it half
        // applied because they need the lock we hold.
        let seq = state.last_seq.next();
        for op in batch {
            let (key, value) = match op {
                Op::Put { key, value } => (key, Some(value)),
                Op::Delete { key } => (key, None),
            };
            state.keys.entry(key).or_default().push((seq, value));
        }
        state.last_seq = seq;
        Ok(seq)
    }

    fn snapshot(&self) -> Result<MemorySnapshot> {
        let seq = read(&self.state)?.last_seq;
        Ok(MemorySnapshot {
            state: Arc::clone(&self.state),
            seq,
        })
    }
}

/// A snapshot of a [`MemoryStorage`].
#[derive(Debug, Clone)]
pub struct MemorySnapshot {
    state: Arc<RwLock<State>>,
    seq: SeqNo,
}

impl MemorySnapshot {
    fn collect(&self, range: &KeyRange, direction: Direction) -> Result<Vec<(Bytes, Bytes)>> {
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let state = read(&self.state)?;
        let bounds = (range.start().clone(), range.end().clone());
        let mut pairs: Vec<(Bytes, Bytes)> = state
            .keys
            .range::<Bytes, _>(bounds)
            .filter_map(|(key, versions)| {
                State::visible(versions, self.seq).map(|value| (key.clone(), value.clone()))
            })
            .collect();
        if direction == Direction::Reverse {
            pairs.reverse();
        }
        Ok(pairs)
    }
}

impl Snapshot for MemorySnapshot {
    fn seq(&self) -> SeqNo {
        self.seq
    }

    fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let state = read(&self.state)?;
        Ok(state
            .keys
            .get(key)
            .and_then(|versions| State::visible(versions, self.seq))
            .cloned())
    }

    fn scan(
        &self,
        range: &KeyRange,
        direction: Direction,
    ) -> impl Iterator<Item = Result<(Bytes, Bytes)>> + '_ {
        // Copying the results out keeps the read lock short: a long scan must
        // not hold writers back. A real implementation iterates lazily over
        // immutable data instead.
        let (pairs, error) = match self.collect(range, direction) {
            Ok(pairs) => (pairs, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        error.into_iter().map(Err).chain(pairs.into_iter().map(Ok))
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn scan(
        snapshot: &MemorySnapshot,
        range: KeyRange,
        direction: Direction,
    ) -> Vec<(Bytes, Bytes)> {
        snapshot
            .scan(&range, direction)
            .collect::<Result<_>>()
            .unwrap()
    }

    fn pairs(items: &[(&'static str, &'static str)]) -> Vec<(Bytes, Bytes)> {
        items
            .iter()
            .map(|(k, v)| (Bytes::from(*k), Bytes::from(*v)))
            .collect()
    }

    #[test]
    fn reads_back_writes() {
        let storage = MemoryStorage::new();
        assert_eq!(storage.get(b"k").unwrap(), None);
        storage.put("k", "v1").unwrap();
        assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v1")));
        storage.put("k", "v2").unwrap();
        assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("v2")));
        storage.delete("k").unwrap();
        assert_eq!(storage.get(b"k").unwrap(), None);
    }

    #[test]
    fn sequence_numbers_increase_and_skip_empty_batches() {
        let storage = MemoryStorage::new();
        assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::ZERO);
        assert_eq!(storage.put("a", "1").unwrap(), SeqNo::new(1));
        assert_eq!(storage.write(WriteBatch::new()).unwrap(), SeqNo::new(1));
        assert_eq!(storage.delete("a").unwrap(), SeqNo::new(2));
    }

    #[test]
    fn snapshot_does_not_see_later_writes() {
        let storage = MemoryStorage::new();
        storage.put("a", "old").unwrap();
        let before = storage.snapshot().unwrap();
        storage.put("a", "new").unwrap();
        storage.put("b", "added").unwrap();
        storage.delete("a").unwrap();

        assert_eq!(before.get(b"a").unwrap(), Some(Bytes::from("old")));
        assert_eq!(before.get(b"b").unwrap(), None);
        assert_eq!(
            scan(&before, KeyRange::all(), Direction::Forward),
            pairs(&[("a", "old")])
        );
        assert_eq!(storage.get(b"a").unwrap(), None);
    }

    #[test]
    fn batch_is_all_or_nothing_to_readers() {
        let storage = MemoryStorage::new();
        let mut batch = WriteBatch::new();
        batch.put("a", "1").unwrap().put("b", "2").unwrap();
        let before = storage.snapshot().unwrap();
        storage.write(batch).unwrap();
        let after = storage.snapshot().unwrap();

        assert!(scan(&before, KeyRange::all(), Direction::Forward).is_empty());
        assert_eq!(
            scan(&after, KeyRange::all(), Direction::Forward),
            pairs(&[("a", "1"), ("b", "2")])
        );
    }

    #[test]
    fn later_operation_in_a_batch_wins() {
        let storage = MemoryStorage::new();
        let mut batch = WriteBatch::new();
        batch
            .put("k", "first")
            .unwrap()
            .put("k", "second")
            .unwrap()
            .put("gone", "x")
            .unwrap()
            .delete("gone")
            .unwrap();
        storage.write(batch).unwrap();
        assert_eq!(storage.get(b"k").unwrap(), Some(Bytes::from("second")));
        assert_eq!(storage.get(b"gone").unwrap(), None);
    }

    #[test]
    fn scans_in_order_both_ways_and_respects_bounds() {
        let storage = MemoryStorage::new();
        for key in ["c", "a", "e", "b", "d"] {
            storage.put(key, key.to_uppercase()).unwrap();
        }
        storage.delete("d").unwrap();
        let snapshot = storage.snapshot().unwrap();

        assert_eq!(
            scan(&snapshot, KeyRange::all(), Direction::Forward),
            pairs(&[("a", "A"), ("b", "B"), ("c", "C"), ("e", "E")])
        );
        assert_eq!(
            scan(&snapshot, KeyRange::between("b", "e"), Direction::Reverse),
            pairs(&[("c", "C"), ("b", "B")])
        );
        assert!(scan(&snapshot, KeyRange::between("e", "a"), Direction::Forward).is_empty());
    }

    #[test]
    fn prefix_scan_stays_inside_the_prefix() {
        let storage = MemoryStorage::new();
        for key in ["t1/a", "t1/b", "t1", "t10/a", "t2/a"] {
            storage.put(key, "v").unwrap();
        }
        let keys: Vec<Bytes> = scan(
            &storage.snapshot().unwrap(),
            KeyRange::prefix("t1/"),
            Direction::Forward,
        )
        .into_iter()
        .map(|(k, _)| k)
        .collect();
        assert_eq!(keys, vec![Bytes::from("t1/a"), Bytes::from("t1/b")]);
    }

    #[test]
    fn readers_and_writers_run_concurrently() {
        let storage = MemoryStorage::new();
        thread::scope(|scope| {
            for writer in 0..4 {
                let storage = &storage;
                scope.spawn(move || {
                    for i in 0..250 {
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
                        let count = snapshot.scan(&KeyRange::all(), Direction::Forward).count();
                        assert_eq!(count % 2, 0, "saw half of a batch");
                    }
                });
            }
        });
        assert_eq!(storage.snapshot().unwrap().seq(), SeqNo::new(1000));
    }
}
