//! The memtable: the newest writes, sorted, in memory.
//!
//! It holds versions in table order — by key, then newest first — so a
//! flush writes them out as they come. A `BTreeMap` under a read-write lock
//! (`docs/design.md` §13, *The LSM storage*, decision 1): the writer holds
//! the lock only for the microseconds an insert takes, after the batch is
//! already durable. A frozen memtable is never written again, so its lock is
//! never contended.

use std::cmp::Reverse;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard};

use bytes::Bytes;

use crate::table::{Entry, Kind};
use crate::{Direction, KeyRange, Op, SeqNo};

/// What the memtable charges for a version beyond its key and value: the
/// tree's share of nodes and the entry's fields, roughly.
const OVERHEAD: usize = 48;

/// A version's place in the memtable: by user key, then newest first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct InternalKey {
    key: Bytes,
    seq: Reverse<SeqNo>,
}

impl InternalKey {
    fn new(key: Bytes, seq: SeqNo) -> InternalKey {
        InternalKey {
            key,
            seq: Reverse(seq),
        }
    }

    /// Before every version of `key`.
    fn first_of(key: &Bytes) -> InternalKey {
        InternalKey::new(key.clone(), SeqNo::new(u64::MAX))
    }

    /// After every version of `key`: sequence number 0 is never written.
    fn last_of(key: &Bytes) -> InternalKey {
        InternalKey::new(key.clone(), SeqNo::ZERO)
    }
}

/// The bounds of `range` among versions.
pub(super) fn bounds(range: &KeyRange) -> (Bound<InternalKey>, Bound<InternalKey>) {
    let start = match range.start() {
        Bound::Included(key) => Bound::Included(InternalKey::first_of(key)),
        Bound::Excluded(key) => Bound::Excluded(InternalKey::last_of(key)),
        Bound::Unbounded => Bound::Unbounded,
    };
    let end = match range.end() {
        Bound::Included(key) => Bound::Included(InternalKey::last_of(key)),
        Bound::Excluded(key) => Bound::Excluded(InternalKey::first_of(key)),
        Bound::Unbounded => Bound::Unbounded,
    };
    (start, end)
}

#[derive(Debug, Default)]
pub(super) struct Memtable {
    versions: RwLock<BTreeMap<InternalKey, Option<Bytes>>>,
    /// Bytes of keys and values, with an overhead per version.
    size: AtomicUsize,
    /// The newest batch in it.
    last_seq: AtomicU64,
    /// Keys whose pruning had to wait for the horizon to pass the sequence
    /// number given, in that order. Only the writer touches it.
    waiting: Mutex<VecDeque<(Bytes, SeqNo)>>,
}

impl Memtable {
    pub(super) fn new() -> Memtable {
        Memtable::default()
    }

    fn read(&self) -> RwLockReadGuard<'_, BTreeMap<InternalKey, Option<Bytes>>> {
        // Nothing can be left half-done by a panic under these locks: an
        // insert into a map either happened or did not.
        self.versions.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the versions batch `seq` wrote. A key written twice in one
    /// batch keeps its last value, as the batch's order says.
    ///
    /// Then prunes the keys it wrote, as `LogStorage`'s index does: of the
    /// versions at or before `horizon` — the oldest live snapshot, or `seq`
    /// when there is none — only the newest can still be read, so the
    /// others go. If what is left is a single deletion at or before
    /// `horizon`, and `below` says no older memtable or table can hold the
    /// key, the deletion hides nothing and goes too.
    ///
    /// This is what keeps a hot range of deleted keys — a best-sellers
    /// listing whose ranks keep changing — from filling with dead versions
    /// that every scan of it walks over (`docs/design.md` §13,
    /// *Tombstones on hot ranges*).
    pub(super) fn insert(
        &self,
        seq: SeqNo,
        ops: &[Op],
        horizon: SeqNo,
        below: impl Fn(&[u8]) -> bool,
    ) {
        let mut versions = self
            .versions
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let (mut added, mut removed) = (0, 0);
        for op in ops {
            let value = match op {
                Op::Put { value, .. } => Some(value.clone()),
                Op::Delete { .. } => None,
            };
            added += charge(op.key(), &value);
            // Only an earlier write to the same key in this batch has this
            // sequence number, and it was counted in `added` just before.
            if let Some(old) = versions.insert(InternalKey::new(op.key().clone(), seq), value) {
                removed += charge(op.key(), &old);
            }
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        // Keys an older snapshot held back, which the horizon has passed.
        while waiting.front().is_some_and(|(_, seq)| *seq <= horizon) {
            let (key, _) = waiting.pop_front().expect("checked");
            removed += prune(&mut versions, &key, horizon, &below);
        }
        for op in ops {
            removed += prune(&mut versions, op.key(), horizon, &below);
            if seq > horizon {
                // A snapshot older than this batch keeps the versions it
                // replaced; try again once the horizon reaches it. A caller
                // that reads from a snapshot while it writes — the catalog
                // does — always leaves the horizon one batch behind.
                waiting.push_back((op.key().clone(), seq));
            }
        }
        self.size.fetch_add(added, Ordering::Relaxed);
        self.size.fetch_sub(removed, Ordering::Relaxed);
        self.last_seq.fetch_max(seq.get(), Ordering::Release);
    }

    /// Bytes it holds, roughly.
    pub(super) fn size(&self) -> usize {
        self.size.load(Ordering::Relaxed)
    }

    /// The newest batch in it, or [`SeqNo::ZERO`] if it is empty.
    pub(super) fn last_seq(&self) -> SeqNo {
        SeqNo::new(self.last_seq.load(Ordering::Acquire))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// The newest version of `key` at or before `seq`: `Some(None)` for a
    /// deletion, `None` if it holds none.
    pub(super) fn get(&self, key: &[u8], seq: SeqNo) -> Option<Option<Bytes>> {
        let key = Bytes::copy_from_slice(key);
        let from = InternalKey::new(key.clone(), seq);
        let versions = self.read();
        let (found, value) = versions.range(from..).next()?;
        (found.key == key).then(|| value.clone())
    }

    /// Bytes of the versions in `range`, with their overhead, as
    /// [`Memtable::size`] counts them.
    pub(super) fn size_of(&self, range: &KeyRange) -> u64 {
        self.read()
            .range(bounds(range))
            .map(|(key, value)| {
                (key.key.len() + value.as_ref().map_or(0, Bytes::len) + OVERHEAD) as u64
            })
            .sum()
    }

    /// Whether it holds any version of `key`.
    pub(super) fn holds(&self, key: &[u8]) -> bool {
        self.get(key, SeqNo::new(u64::MAX)).is_some()
    }

    /// Up to `limit` versions between `bounds`, in `direction`.
    pub(super) fn chunk(
        &self,
        bounds: &(Bound<InternalKey>, Bound<InternalKey>),
        direction: Direction,
        limit: usize,
    ) -> Vec<Entry> {
        let versions = self.read();
        let range = versions.range::<InternalKey, _>((bounds.0.as_ref(), bounds.1.as_ref()));
        let take = |(key, value): (&InternalKey, &Option<Bytes>)| entry(key, value);
        match direction {
            Direction::Forward => range.take(limit).map(take).collect(),
            Direction::Reverse => range.rev().take(limit).map(take).collect(),
        }
    }

    /// What a flush writes: the newest version of each key, deletions
    /// included, in table order.
    ///
    /// Older versions can go. A snapshot taken before the memtable froze
    /// keeps reading the memtable itself, never the table made from it, and
    /// one taken later reads at a sequence number at or after every version
    /// here, so it only ever sees the newest.
    pub(super) fn newest_versions(&self) -> Vec<Entry> {
        let versions = self.read();
        let mut out: Vec<Entry> = Vec::new();
        for (key, value) in versions.iter() {
            if out.last().is_some_and(|last| last.key == key.key) {
                continue;
            }
            out.push(entry(key, value));
        }
        out
    }
}

/// What the memtable charges for a version.
fn charge(key: &Bytes, value: &Option<Bytes>) -> usize {
    key.len() + value.as_ref().map_or(0, Bytes::len) + OVERHEAD
}

/// Removes the versions of `key` no reader at `horizon` or later can see,
/// and returns what they were charged. See [`Memtable::insert`].
fn prune(
    versions: &mut BTreeMap<InternalKey, Option<Bytes>>,
    key: &Bytes,
    horizon: SeqNo,
    below: &impl Fn(&[u8]) -> bool,
) -> usize {
    // Newest first. Everything after the first version at or before the
    // horizon is hidden from every reader by it.
    let mut seen_visible = false;
    let mut dead = Vec::new();
    let mut kept = Vec::new();
    for (internal, value) in versions.range(InternalKey::first_of(key)..=InternalKey::last_of(key))
    {
        if seen_visible {
            dead.push(internal.clone());
        } else {
            kept.push((internal.seq.0, value.is_none()));
            seen_visible = internal.seq.0 <= horizon;
        }
    }
    if let [(seq, true)] = kept[..]
        && seq <= horizon
        && !below(key)
    {
        dead.push(InternalKey::new(key.clone(), seq));
    }
    dead.iter()
        .map(|internal| {
            let value = versions.remove(internal).expect("listed just above");
            charge(key, &value)
        })
        .sum()
}

fn entry(key: &InternalKey, value: &Option<Bytes>) -> Entry {
    Entry {
        key: key.key.clone(),
        seq: key.seq.0,
        kind: if value.is_some() {
            Kind::Put
        } else {
            Kind::Delete
        },
        value: value.clone().unwrap_or_default(),
    }
}

/// Where a scan resumes after `last`: just past it, in `direction`.
pub(super) fn resume_after(
    bounds: &mut (Bound<InternalKey>, Bound<InternalKey>),
    last: &Entry,
    direction: Direction,
) {
    let after = Bound::Excluded(InternalKey::new(last.key.clone(), last.seq));
    match direction {
        Direction::Forward => bounds.0 = after,
        Direction::Reverse => bounds.1 = after,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(key: &str, value: &str) -> Op {
        Op::Put {
            key: Bytes::copy_from_slice(key.as_bytes()),
            value: Bytes::copy_from_slice(value.as_bytes()),
        }
    }

    fn delete(key: &str) -> Op {
        Op::Delete {
            key: Bytes::copy_from_slice(key.as_bytes()),
        }
    }

    /// Inserts with a snapshot older than everything: nothing is pruned.
    fn keep_all(memtable: &Memtable, seq: SeqNo, ops: &[Op]) {
        memtable.insert(seq, ops, SeqNo::ZERO, |_| true);
    }

    fn versions(memtable: &Memtable, key: &str) -> Vec<(u64, bool)> {
        let range = KeyRange::new(
            Bound::Included(Bytes::copy_from_slice(key.as_bytes())),
            Bound::Included(Bytes::copy_from_slice(key.as_bytes())),
        );
        memtable
            .chunk(&bounds(&range), Direction::Forward, 100)
            .into_iter()
            .map(|e| (e.seq.get(), e.kind == Kind::Delete))
            .collect()
    }

    #[test]
    fn without_snapshots_only_the_newest_version_stays() {
        let memtable = Memtable::new();
        for seq in 1..=5 {
            memtable.insert(
                SeqNo::new(seq),
                &[put("price", &seq.to_string())],
                SeqNo::new(seq),
                |_| true,
            );
        }
        assert_eq!(versions(&memtable, "price"), [(5, false)]);
        assert_eq!(memtable.size(), 5 + 1 + OVERHEAD);
    }

    #[test]
    fn a_snapshot_keeps_what_it_can_see() {
        let memtable = Memtable::new();
        let at = |seq| SeqNo::new(seq);
        memtable.insert(at(1), &[put("k", "1")], at(1), |_| true);
        memtable.insert(at(2), &[put("k", "2")], at(2), |_| true);
        // A snapshot at 2 is open: 2 stays, everything above it too.
        memtable.insert(at(3), &[put("k", "3")], at(2), |_| true);
        memtable.insert(at(4), &[put("k", "4")], at(2), |_| true);
        assert_eq!(
            versions(&memtable, "k"),
            [(4, false), (3, false), (2, false)]
        );
        // It closes: the next write keeps only the newest.
        memtable.insert(at(5), &[delete("k")], at(5), |_| true);
        assert_eq!(versions(&memtable, "k"), [(5, true)]);
    }

    #[test]
    fn what_a_snapshot_held_back_is_pruned_once_it_moves_on() {
        let memtable = Memtable::new();
        let at = |seq| SeqNo::new(seq);
        // A writer that reads from a snapshot of the batch before: the
        // horizon trails by one.
        memtable.insert(at(1), &[put("rank/12/p7", "")], at(0), |_| false);
        memtable.insert(at(2), &[delete("rank/12/p7")], at(1), |_| false);
        assert_eq!(versions(&memtable, "rank/12/p7"), [(2, true), (1, false)]);
        // The next write, to another key, catches up on it.
        memtable.insert(at(3), &[put("other", "")], at(2), |_| false);
        assert_eq!(versions(&memtable, "rank/12/p7"), []);
    }

    #[test]
    fn a_deletion_that_hides_nothing_below_goes_too() {
        let memtable = Memtable::new();
        let at = |seq| SeqNo::new(seq);
        // A rank key born and deleted in this memtable: gone entirely.
        memtable.insert(at(1), &[put("rank/12/p7", "")], at(1), |_| false);
        memtable.insert(at(2), &[delete("rank/12/p7")], at(2), |_| false);
        assert_eq!(versions(&memtable, "rank/12/p7"), []);
        assert!(memtable.is_empty());
        assert_eq!(memtable.size(), 0);
        // One a table may still hold: the deletion stays, to hide it.
        memtable.insert(at(3), &[delete("rank/3/p9")], at(3), |_| true);
        assert_eq!(versions(&memtable, "rank/3/p9"), [(3, true)]);
        // With a snapshot older than the deletion, the put stays visible.
        memtable.insert(at(4), &[put("rank/5/p1", "")], at(4), |_| false);
        memtable.insert(at(5), &[delete("rank/5/p1")], at(4), |_| false);
        assert_eq!(versions(&memtable, "rank/5/p1"), [(5, true), (4, false)]);
    }

    #[test]
    fn reads_the_newest_version_at_a_sequence_number() {
        let memtable = Memtable::new();
        keep_all(&memtable, SeqNo::new(12), &[put("shirt-7", "59")]);
        keep_all(&memtable, SeqNo::new(500), &[put("shirt-7", "49")]);
        keep_all(&memtable, SeqNo::new(900), &[delete("shirt-7")]);
        let at = |seq| memtable.get(b"shirt-7", SeqNo::new(seq));
        assert_eq!(at(11), None);
        assert_eq!(at(12), Some(Some(Bytes::from("59"))));
        assert_eq!(at(600), Some(Some(Bytes::from("49"))));
        assert_eq!(at(900), Some(None));
        assert_eq!(memtable.get(b"shirt-8", SeqNo::new(900)), None);
        assert_eq!(memtable.get(b"shirt", SeqNo::new(900)), None);
        assert_eq!(memtable.last_seq(), SeqNo::new(900));
    }

    #[test]
    fn the_last_write_to_a_key_in_a_batch_wins() {
        let memtable = Memtable::new();
        keep_all(&memtable, SeqNo::new(1), &[put("a", "1"), put("a", "2")]);
        assert_eq!(
            memtable.get(b"a", SeqNo::new(1)),
            Some(Some(Bytes::from("2")))
        );
        assert_eq!(memtable.size(), 1 + 1 + OVERHEAD);
    }

    #[test]
    fn a_flush_keeps_the_newest_version_of_each_key() {
        let memtable = Memtable::new();
        keep_all(&memtable, SeqNo::new(1), &[put("a", "1"), put("b", "1")]);
        keep_all(&memtable, SeqNo::new(2), &[put("a", "2"), delete("b")]);
        let kept: Vec<_> = memtable
            .newest_versions()
            .into_iter()
            .map(|entry| (entry.key, entry.seq.get(), entry.kind))
            .collect();
        assert_eq!(
            kept,
            vec![
                (Bytes::from("a"), 2, Kind::Put),
                (Bytes::from("b"), 2, Kind::Delete)
            ]
        );
    }

    #[test]
    fn chunks_respect_bounds_in_both_directions() {
        let memtable = Memtable::new();
        for (seq, key) in ["a", "b", "c", "d"].iter().enumerate() {
            keep_all(&memtable, SeqNo::new(seq as u64 + 1), &[put(key, "v")]);
        }
        keep_all(&memtable, SeqNo::new(9), &[put("b", "w")]);
        let keys = |range: KeyRange, direction| {
            let mut bounds = bounds(&range);
            let mut out = Vec::new();
            loop {
                let chunk = memtable.chunk(&bounds, direction, 2);
                let Some(last) = chunk.last() else { break };
                resume_after(&mut bounds, last, direction);
                out.extend(
                    chunk
                        .iter()
                        .map(|e| format!("{}@{}", e.key.escape_ascii(), e.seq)),
                );
            }
            out
        };
        assert_eq!(
            keys(KeyRange::between("b", "d"), Direction::Forward),
            ["b@9", "b@2", "c@3"]
        );
        assert_eq!(
            keys(KeyRange::between("b", "d"), Direction::Reverse),
            ["c@3", "b@2", "b@9"]
        );
        let open = KeyRange::new(Bound::Excluded("b".into()), Bound::Included("d".into()));
        assert_eq!(keys(open.clone(), Direction::Forward), ["c@3", "d@4"]);
        assert_eq!(keys(open, Direction::Reverse), ["d@4", "c@3"]);
    }
}
