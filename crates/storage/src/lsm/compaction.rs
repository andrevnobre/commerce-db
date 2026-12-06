//! Compaction: which tables to merge next, and the merge itself.
//!
//! Leveled, with level 0 merged as a group (`docs/design.md` §13,
//! *Compaction*). Level 0 holds flushed memtables, whose key ranges
//! overlap; every other level is one sorted run, its tables covering
//! separate key ranges, each level `level_ratio` times larger than the one
//! above it.
//!
//! - When level 0 holds `l0_trigger` tables, all of them are merged with
//!   the level 1 tables they overlap, into level 1.
//! - When a deeper level outgrows its target size, one of its tables —
//!   taken in turn by key range — is merged with the tables it overlaps in
//!   the level below.
//! - A table that overlaps nothing in the level below is moved there, not
//!   rewritten.
//!
//! The merge keeps only the newest version of each key: a snapshot taken
//! before the compaction keeps reading its own tables, and one taken after
//! reads at a sequence number past every version here. A deletion is kept
//! as long as a level below the output may hold an older version of its
//! key, which it must keep hiding.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use bytes::Bytes;

use super::LsmOptions;
use super::manifest::{Manifest, TableMeta};
use crate::Result;
use crate::table::{Cursor, Entry, Kind, compare};

/// What a compaction merges and where the result goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Plan {
    /// The level the compaction empties from.
    pub(super) level: usize,
    /// The tables taken from `level`.
    pub(super) inputs: Vec<TableMeta>,
    /// The tables of `level + 1` they overlap, merged with them.
    pub(super) overlapping: Vec<TableMeta>,
    /// Key ranges of every table below `level + 1`, by level, sorted: where
    /// an older version of a key may still be.
    pub(super) below: Vec<Vec<(Bytes, Bytes)>>,
}

impl Plan {
    pub(super) fn output_level(&self) -> usize {
        self.level + 1
    }

    /// Whether the compaction can move its one input down without
    /// rewriting it.
    pub(super) fn is_move(&self) -> bool {
        self.inputs.len() == 1 && self.overlapping.is_empty()
    }

    /// Every table the compaction reads.
    pub(super) fn tables(&self) -> impl Iterator<Item = &TableMeta> {
        self.inputs.iter().chain(&self.overlapping)
    }

    /// Whether a level below the output may hold a version of `key`.
    pub(super) fn may_be_below(&self, key: &[u8]) -> bool {
        self.below.iter().any(|ranges| {
            let at = ranges.partition_point(|(_, last)| last.as_ref() < key);
            ranges
                .get(at)
                .is_some_and(|(first, _)| first.as_ref() <= key)
        })
    }
}

/// The size `level` (1 or more) may grow to before it is compacted.
pub(super) fn target_size(options: &LsmOptions, level: usize) -> u64 {
    let mut size = options.l1_size;
    for _ in 1..level {
        size = size.saturating_mul(options.level_ratio);
    }
    size
}

/// The tables of `manifest` in `level`, level 0 newest first and the others
/// by key.
pub(super) fn level(manifest: &Manifest, level: usize) -> Vec<TableMeta> {
    let mut tables: Vec<TableMeta> = manifest
        .tables
        .iter()
        .filter(|t| usize::from(t.level) == level)
        .cloned()
        .collect();
    if level == 0 {
        tables.sort_by_key(|t| std::cmp::Reverse(t.number));
    } else {
        tables.sort_by(|a, b| a.first_key.cmp(&b.first_key));
    }
    tables
}

/// How urgently each level needs compacting: above 1, it does. The last
/// level has nowhere to go and never scores.
pub(super) fn scores(manifest: &Manifest, options: &LsmOptions) -> Vec<f64> {
    let mut scores = vec![0.0; options.levels];
    for (level, score) in scores.iter_mut().enumerate().take(options.levels - 1) {
        let tables = self::level(manifest, level);
        *score = if level == 0 {
            tables.len() as f64 / options.l0_trigger as f64
        } else {
            let bytes: u64 = tables.iter().map(|t| t.len).sum();
            bytes as f64 / target_size(options, level) as f64
        };
    }
    scores
}

/// How much merging the tree owes: for each level past its target, the
/// bytes over it, and all of level 0 once it reaches its trigger.
pub(super) fn pending_bytes(manifest: &Manifest, options: &LsmOptions) -> u64 {
    let mut pending = 0;
    for level in 0..options.levels - 1 {
        let tables = self::level(manifest, level);
        let bytes: u64 = tables.iter().map(|t| t.len).sum();
        pending += if level == 0 {
            if tables.len() >= options.l0_trigger {
                bytes
            } else {
                0
            }
        } else {
            bytes.saturating_sub(target_size(options, level))
        };
    }
    pending
}

fn overlaps(table: &TableMeta, first: &[u8], last: &[u8]) -> bool {
    table.first_key.as_ref() <= last && first <= table.last_key.as_ref()
}

/// The next compaction, if a level needs one. `pointers` holds, per level,
/// the last key a compaction took from it, so that each level's tables
/// are taken in turn.
pub(super) fn pick(
    manifest: &Manifest,
    options: &LsmOptions,
    pointers: &mut [Option<Bytes>],
) -> Option<Plan> {
    let scores = scores(manifest, options);
    let (level, score) = scores
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(&a.0)))?;
    if *score < 1.0 {
        return None;
    }
    let tables = self::level(manifest, level);
    let inputs = if level == 0 {
        // They overlap each other, and the newest of them must stay above
        // the older ones: all of them go together.
        tables
    } else {
        let after = pointers[level].as_ref();
        let next = tables
            .iter()
            .find(|t| after.is_none_or(|after| t.first_key > after))
            .unwrap_or(&tables[0]);
        pointers[level] = Some(next.last_key.clone());
        vec![next.clone()]
    };
    let first = inputs.iter().map(|t| &t.first_key).min()?.clone();
    let last = inputs.iter().map(|t| &t.last_key).max()?.clone();
    let overlapping = self::level(manifest, level + 1)
        .into_iter()
        .filter(|t| overlaps(t, &first, &last))
        .collect();
    let below = (level + 2..options.levels)
        .map(|deeper| {
            self::level(manifest, deeper)
                .into_iter()
                .map(|t| (t.first_key, t.last_key))
                .collect()
        })
        .collect();
    Some(Plan {
        level,
        inputs,
        overlapping,
        below,
    })
}

/// A cursor's next version, ordered so the heap pops the smallest.
struct Next {
    key: Bytes,
    seq: crate::SeqNo,
    source: usize,
}

impl Ord for Next {
    fn cmp(&self, other: &Next) -> Ordering {
        compare(&self.key, self.seq, &other.key, other.seq).reverse()
    }
}

impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Next) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Next {
    fn eq(&self, other: &Next) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Next {}

/// Every version in a set of tables, in table order.
pub(super) struct Merged<'a> {
    cursors: Vec<Cursor<'a>>,
    heap: BinaryHeap<Next>,
}

impl<'a> Merged<'a> {
    pub(super) fn new(mut cursors: Vec<Cursor<'a>>) -> Result<Merged<'a>> {
        let mut heap = BinaryHeap::new();
        for (source, cursor) in cursors.iter_mut().enumerate() {
            cursor.seek_to_first()?;
            if let Some(entry) = cursor.entry() {
                heap.push(Next {
                    key: entry.key.clone(),
                    seq: entry.seq,
                    source,
                });
            }
        }
        Ok(Merged { cursors, heap })
    }

    fn next_version(&mut self) -> Result<Option<Entry>> {
        let Some(next) = self.heap.pop() else {
            return Ok(None);
        };
        let cursor = &mut self.cursors[next.source];
        let entry = cursor
            .entry()
            .expect("a cursor in the heap has a version")
            .clone();
        cursor.move_next()?;
        if let Some(following) = cursor.entry() {
            self.heap.push(Next {
                key: following.key.clone(),
                seq: following.seq,
                source: next.source,
            });
        }
        Ok(Some(entry))
    }

    /// The newest version of the next key, skipping the older ones and,
    /// when `drop` says so, deletions.
    pub(super) fn next_kept(&mut self, drop: impl Fn(&[u8]) -> bool) -> Result<Option<Entry>> {
        loop {
            let Some(entry) = self.next_version()? else {
                return Ok(None);
            };
            // Skip the older versions of the same key.
            while self.heap.peek().is_some_and(|next| next.key == entry.key) {
                self.next_version()?;
            }
            if entry.kind == Kind::Delete && drop(&entry.key) {
                continue;
            }
            return Ok(Some(entry));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SeqNo;

    fn meta(number: u64, level: u8, first: &str, last: &str, len: u64) -> TableMeta {
        TableMeta {
            number,
            level,
            len,
            entries: 1,
            smallest_seq: SeqNo::new(1),
            largest_seq: SeqNo::new(1),
            first_key: Bytes::copy_from_slice(first.as_bytes()),
            last_key: Bytes::copy_from_slice(last.as_bytes()),
        }
    }

    fn options() -> LsmOptions {
        LsmOptions {
            l0_trigger: 2,
            l1_size: 100,
            level_ratio: 10,
            levels: 4,
            ..LsmOptions::default()
        }
    }

    fn manifest(tables: Vec<TableMeta>) -> Manifest {
        Manifest {
            next_file: 100,
            flushed: SeqNo::new(1),
            tables,
        }
    }

    #[test]
    fn nothing_to_do_below_every_target() {
        let m = manifest(vec![meta(1, 0, "a", "z", 10), meta(2, 1, "a", "m", 90)]);
        assert_eq!(pick(&m, &options(), &mut [None, None, None, None]), None);
    }

    #[test]
    fn level_0_goes_down_whole_with_what_it_overlaps() {
        let m = manifest(vec![
            meta(5, 0, "c", "f", 10),
            meta(6, 0, "d", "h", 10),
            meta(1, 1, "a", "b", 10),
            meta(2, 1, "e", "g", 10),
            meta(3, 1, "x", "z", 10),
            meta(4, 2, "a", "z", 10),
        ]);
        let plan = pick(&m, &options(), &mut [None, None, None, None]).unwrap();
        assert_eq!(plan.level, 0);
        let numbers = |tables: &[TableMeta]| tables.iter().map(|t| t.number).collect::<Vec<_>>();
        assert_eq!(numbers(&plan.inputs), [6, 5]);
        assert_eq!(numbers(&plan.overlapping), [2]);
        assert!(plan.may_be_below(b"q"));
        assert!(!plan.is_move());
    }

    #[test]
    fn deeper_levels_take_their_tables_in_turn() {
        let m = manifest(vec![
            meta(1, 1, "a", "c", 60),
            meta(2, 1, "d", "f", 60),
            meta(3, 2, "e", "e", 10),
        ]);
        let mut pointers = [None, None, None, None];
        let first = pick(&m, &options(), &mut pointers).unwrap();
        assert_eq!((first.level, first.inputs[0].number), (1, 1));
        assert!(first.is_move(), "nothing in level 2 overlaps a–c");
        let second = pick(&m, &options(), &mut pointers).unwrap();
        assert_eq!(second.inputs[0].number, 2);
        assert_eq!(second.overlapping[0].number, 3);
        let third = pick(&m, &options(), &mut pointers).unwrap();
        assert_eq!(third.inputs[0].number, 1, "wraps around");
    }

    #[test]
    fn the_last_level_is_never_compacted() {
        let m = manifest(vec![meta(1, 3, "a", "z", 1 << 40)]);
        assert_eq!(pick(&m, &options(), &mut [None, None, None, None]), None);
    }

    #[test]
    fn targets_grow_by_the_ratio() {
        assert_eq!(target_size(&options(), 1), 100);
        assert_eq!(target_size(&options(), 3), 10_000);
    }
}
