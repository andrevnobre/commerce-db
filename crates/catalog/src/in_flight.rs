//! A tenant's writes in flight: logged in order, not yet durable (#136).
//!
//! A write to a tenant reads, decides and builds its batch under the
//! tenant's write lock, puts the batch in line for the log, and releases
//! the lock *before* the sync. The next write to the tenant starts while
//! the sync runs, and writes that follow each other closely share a sync,
//! as writes to different tenants already did (#88).
//!
//! What keeps this right:
//!
//! - **The next write sees the earlier ones.** A batch in line is not in
//!   the storage's snapshots yet. The tenant keeps its batches in flight
//!   ([`Pipeline`]), and a write reads through an [`Overlay`]: its
//!   snapshot with those batches on top, newest last.
//! - **Order.** A batch is put in line under the tenant's lock, so the
//!   log's order is the tenant's write order.
//! - **No write durable on a lost one.** Each batch is chained to the
//!   latest one in flight it may have read from ([`storage::Link`]): if
//!   that one fails, this one fails too, unwritten. A write that changed
//!   nothing writes no batch, and fails when the one it waited for did.
//! - **No early answer.** A write returns once it is durable, and only
//!   after every earlier write of the tenant has returned: it takes a turn,
//!   in write order. The observer hears of the writes in that order, one at
//!   a time.
//! - **Readers see only what is durable.** Only writes read through the
//!   overlay; a [`Reader`](crate::Reader) reads the storage's snapshot.

use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};
use std::iter::Peekable;
use std::ops::Bound;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use storage::{Bytes, Direction, KeyRange, Link, SeqNo, Snapshot};

/// What one batch in flight writes: a value to put, or `None` to delete.
pub(crate) type Changes = BTreeMap<Bytes, Option<Bytes>>;

/// A snapshot with the tenant's batches in flight on top, oldest first.
pub(crate) struct Overlay<Sn> {
    base: Sn,
    layers: Vec<Arc<Changes>>,
}

impl<Sn: Snapshot> Overlay<Sn> {
    /// `base` alone, with nothing on top: a write that cannot overlap
    /// another, to the system space.
    pub(crate) fn plain(base: Sn) -> Overlay<Sn> {
        Overlay {
            base,
            layers: Vec::new(),
        }
    }

    fn layered(&self, key: &[u8]) -> Option<&Option<Bytes>> {
        self.layers.iter().rev().find_map(|layer| layer.get(key))
    }
}

impl<Sn: Snapshot> Snapshot for Overlay<Sn> {
    /// The base snapshot's: batches in flight have no sequence number yet.
    fn seq(&self) -> SeqNo {
        self.base.seq()
    }

    fn get(&self, key: &[u8]) -> storage::Result<Option<Bytes>> {
        match self.layered(key) {
            Some(value) => Ok(value.clone()),
            None => self.base.get(key),
        }
    }

    fn scan(
        &self,
        range: &KeyRange,
        direction: Direction,
    ) -> impl Iterator<Item = storage::Result<(Bytes, Bytes)>> + '_ {
        let base: Pairs<'_> = Box::new(self.base.scan(range, direction));
        if self.layers.is_empty() {
            return Merge {
                base: base.peekable(),
                top: Vec::new().into_iter().peekable(),
                direction,
            };
        }
        // The layers' pairs in the range, newer over older.
        let mut top = Changes::new();
        let bounds = (bound(range.start()), bound(range.end()));
        for layer in &self.layers {
            for (key, value) in layer.range::<[u8], _>(bounds) {
                top.insert(key.clone(), value.clone());
            }
        }
        let mut top: Vec<(Bytes, Option<Bytes>)> = top.into_iter().collect();
        if direction == Direction::Reverse {
            top.reverse();
        }
        Merge {
            base: base.peekable(),
            top: top.into_iter().peekable(),
            direction,
        }
    }
}

fn bound(bound: &Bound<Bytes>) -> Bound<&[u8]> {
    match bound {
        Bound::Included(key) => Bound::Included(key.as_ref()),
        Bound::Excluded(key) => Bound::Excluded(key.as_ref()),
        Bound::Unbounded => Bound::Unbounded,
    }
}

/// A snapshot's pairs, in a range.
type Pairs<'a> = Box<dyn Iterator<Item = storage::Result<(Bytes, Bytes)>> + 'a>;

/// The base snapshot's pairs merged with the layers': a layer's pair wins
/// over the base's for the same key, and hides it when it deletes it.
struct Merge<'a> {
    base: Peekable<Pairs<'a>>,
    top: Peekable<std::vec::IntoIter<(Bytes, Option<Bytes>)>>,
    direction: Direction,
}

impl Iterator for Merge<'_> {
    type Item = storage::Result<(Bytes, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let order = match (self.base.peek(), self.top.peek()) {
                (None, None) => return None,
                (Some(Err(_)), _) => return self.base.next(),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(Ok((base, _))), Some((top, _))) => match self.direction {
                    Direction::Forward => base.cmp(top),
                    Direction::Reverse => top.cmp(base),
                },
            };
            if order == Ordering::Less {
                return self.base.next();
            }
            if order == Ordering::Equal {
                self.base.next();
            }
            let (key, value) = self.top.next().expect("peeked");
            if let Some(value) = value {
                return Some(Ok((key, value)));
            }
        }
    }
}

/// A tenant's writes between their place in the log and their answer.
#[derive(Default)]
pub(crate) struct Pipeline {
    state: Mutex<State>,
    /// Signalled each time a write's turn ends.
    turned: Condvar,
}

#[derive(Default)]
struct State {
    /// Batches in line, not yet known durable, in write order.
    in_flight: VecDeque<InFlight>,
    /// The turn the next write takes.
    next: u64,
    /// The turn under way: every earlier one has ended.
    current: u64,
    /// The latest turn whose batch failed.
    failed: Option<u64>,
}

struct InFlight {
    turn: u64,
    changes: Arc<Changes>,
    link: Link,
}

/// What a write starting now must read on top of its snapshot, and what
/// it must wait for: taken under the tenant's write lock, *before* the
/// snapshot, so that a batch leaving the list in between is already in
/// the snapshot.
pub(crate) struct Ahead {
    pub(crate) layers: Vec<Arc<Changes>>,
    /// The latest batch in flight, which this write's batch is chained to.
    pub(crate) link: Option<Link>,
    /// That batch's turn.
    turn: Option<u64>,
}

impl Ahead {
    pub(crate) fn over<Sn>(self, base: Sn) -> (Overlay<Sn>, Option<Link>, Option<u64>) {
        (
            Overlay {
                base,
                layers: self.layers,
            },
            self.link,
            self.turn,
        )
    }
}

/// A write's place in its tenant's order. Ended — the next write's turn
/// begins — when dropped, so a panic cannot hold the tenant's writes up.
pub(crate) struct Turn<'p> {
    pipeline: &'p Pipeline,
    turn: u64,
    /// The batch in flight this write's result rests on: its own, or for a
    /// write with no batch, the latest one when it started.
    rests_on: Option<u64>,
    has_batch: bool,
}

impl Pipeline {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The batches in flight. Called under the tenant's write lock.
    pub(crate) fn ahead(&self) -> Ahead {
        let state = self.state();
        Ahead {
            layers: state
                .in_flight
                .iter()
                .map(|f| Arc::clone(&f.changes))
                .collect(),
            link: state.in_flight.back().map(|f| f.link.clone()),
            turn: state.in_flight.back().map(|f| f.turn),
        }
    }

    /// Waits until no write is in flight. Called under the tenant's write
    /// lock, by a write that does not go through the log's queue (a bulk
    /// one), so that it is logged after every earlier write and reads
    /// none in flight.
    pub(crate) fn drain(&self) {
        let mut state = self.state();
        while state.current != state.next {
            state = self
                .turned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The next turn, for a write about to go in line. Called under the
    /// tenant's write lock. `ahead_turn` is the latest batch in flight
    /// when the write started.
    pub(crate) fn take_turn(&self, ahead_turn: Option<u64>) -> Turn<'_> {
        let mut state = self.state();
        let turn = state.next;
        state.next += 1;
        Turn {
            pipeline: self,
            turn,
            rests_on: ahead_turn,
            has_batch: false,
        }
    }
}

impl Turn<'_> {
    /// Records the write's batch as in flight, under the tenant's write
    /// lock, right after it went in line.
    pub(crate) fn in_flight(&mut self, changes: Changes, link: Link) {
        let mut state = self.pipeline.state();
        state.in_flight.push_back(InFlight {
            turn: self.turn,
            changes: Arc::new(changes),
            link,
        });
        self.rests_on = Some(self.turn);
        self.has_batch = true;
    }

    /// Waits for every earlier write of the tenant to end its turn, then
    /// settles this one: `durable` is whether its batch, if any, is.
    /// Returns whether the write stands: its batch is durable, or it wrote
    /// none and the batch it rests on did not fail. The turn goes on until
    /// this is dropped, so the observer can hear of the write in order.
    pub(crate) fn settle(&mut self, durable: bool) -> bool {
        let pipeline = self.pipeline;
        let mut state = pipeline.state();
        while state.current != self.turn {
            state = pipeline
                .turned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // Every earlier batch has settled, and this one too: none of them
        // is in flight any more (in the snapshots, or failed).
        while state
            .in_flight
            .front()
            .is_some_and(|front| front.turn <= self.turn)
        {
            state.in_flight.pop_front();
        }
        let stands = if self.has_batch {
            durable
        } else {
            !matches!((state.failed, self.rests_on), (Some(f), Some(r)) if f >= r)
        };
        if !stands && self.has_batch {
            state.failed = Some(self.turn);
        }
        stands
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let pipeline = self.pipeline;
        let mut state = pipeline.state();
        // A turn dropped before it settled (a panic, an early error) still
        // waits for its own: the next ones must not overtake it.
        while state.current != self.turn {
            state = pipeline
                .turned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if self.has_batch {
            // Unsettled with a batch in line: treat as failed, so that what
            // rests on it fails too. Settled: popped already.
            if state.in_flight.iter().any(|f| f.turn == self.turn) {
                state.in_flight.retain(|f| f.turn != self.turn);
                state.failed = Some(self.turn);
            }
        }
        state.current += 1;
        drop(state);
        pipeline.turned.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use storage::{MemoryStorage, Priority, Storage, WriteBatch};

    use super::*;

    fn changes(pairs: &[(&str, Option<&str>)]) -> Arc<Changes> {
        Arc::new(
            pairs
                .iter()
                .map(|(k, v)| {
                    (
                        Bytes::from(k.to_string()),
                        v.map(|v| Bytes::from(v.to_string())),
                    )
                })
                .collect(),
        )
    }

    fn scan<Sn: Snapshot>(overlay: &Overlay<Sn>, direction: Direction) -> Vec<(String, String)> {
        overlay
            .scan(&KeyRange::between("b", "y"), direction)
            .map(|pair| {
                let (k, v) = pair.unwrap();
                (
                    String::from_utf8(k.to_vec()).unwrap(),
                    String::from_utf8(v.to_vec()).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn the_overlay_reads_newer_layers_over_older_ones_and_the_base() {
        let storage = MemoryStorage::new();
        let mut batch = WriteBatch::new();
        for (k, v) in [("a", "0"), ("b", "0"), ("c", "0"), ("d", "0"), ("z", "0")] {
            batch.put(k, v).unwrap();
        }
        storage.write(batch).unwrap();
        let overlay = Overlay {
            base: storage.snapshot().unwrap(),
            layers: vec![
                changes(&[("c", Some("1")), ("e", Some("1")), ("x", Some("1"))]),
                changes(&[("b", None), ("e", Some("2")), ("x", None)]),
            ],
        };
        assert_eq!(overlay.get(b"b").unwrap(), None);
        assert_eq!(overlay.get(b"c").unwrap(), Some(Bytes::from("1")));
        assert_eq!(overlay.get(b"e").unwrap(), Some(Bytes::from("2")));
        assert_eq!(overlay.get(b"d").unwrap(), Some(Bytes::from("0")));
        let forward = scan(&overlay, Direction::Forward);
        let expected: Vec<(String, String)> = [("c", "1"), ("d", "0"), ("e", "2")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(forward, expected);
        let mut reverse = scan(&overlay, Direction::Reverse);
        reverse.reverse();
        assert_eq!(reverse, expected);
    }

    #[test]
    fn a_write_resting_on_a_failed_one_does_not_stand() {
        let dir = tempfile::TempDir::new().unwrap();
        let storage = storage::LsmStorage::open(dir.path()).unwrap();
        let mut batch = WriteBatch::new();
        batch.put("k", "v").unwrap();
        let pending = storage.submit(batch, Priority::Normal, None);
        let link = pending.link().expect("in line");
        pending.wait().unwrap();

        let pipeline = Pipeline::default();
        // Write 1 has a batch in flight; write 2 wrote nothing, after
        // reading it; write 3 started after write 1 settled.
        let ahead = pipeline.ahead();
        let mut first = pipeline.take_turn(ahead.turn);
        first.in_flight(Changes::new(), link);
        let ahead = pipeline.ahead();
        assert_eq!(ahead.layers.len(), 1);
        let mut second = pipeline.take_turn(ahead.turn);
        thread::scope(|scope| {
            let waiter = scope.spawn(move || second.settle(true));
            thread::sleep(Duration::from_millis(20));
            assert!(
                !waiter.is_finished(),
                "the second waits for the first's turn"
            );
            assert!(!first.settle(false));
            drop(first);
            assert!(!waiter.join().unwrap(), "it read from a write that failed");
        });
        let ahead = pipeline.ahead();
        assert!(ahead.layers.is_empty(), "a failed batch leaves the list");
        let mut third = pipeline.take_turn(ahead.turn);
        assert!(third.settle(true));
    }
}
