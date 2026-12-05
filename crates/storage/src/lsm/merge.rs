//! Scans: every source of a snapshot merged into one ordered stream.
//!
//! Each memtable and each table is a source of versions in table order. A
//! heap always hands back the source whose next version comes first — the
//! smallest going forward, the largest going in reverse — and the scan
//! keeps, of each key, the newest version its snapshot can see, skipping
//! keys whose visible version is a deletion.
//!
//! A scan never changes direction, which keeps this simple. Going forward,
//! a key's versions arrive newest first, so the first visible one is the
//! answer. In reverse they arrive oldest first, so the scan reads all of a
//! key's versions before it knows which one is visible.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::Bound;

use bytes::Bytes;

use super::Version;
use super::memtable::{self, InternalKey, Memtable};
use crate::table::{Cursor, Entry, Kind, compare};
use crate::{Direction, KeyRange, Result, SeqNo};

/// How many versions a scan copies out of a memtable each time it takes
/// its lock: the same chunk the log storage's scans use.
const CHUNK: usize = 256;

enum Source<'a> {
    Memtable {
        memtable: &'a Memtable,
        bounds: (Bound<InternalKey>, Bound<InternalKey>),
        buffered: VecDeque<Entry>,
        exhausted: bool,
    },
    Table(Cursor<'a>),
}

impl Source<'_> {
    fn current(&self) -> Option<&Entry> {
        match self {
            Source::Memtable { buffered, .. } => buffered.front(),
            Source::Table(cursor) => cursor.entry(),
        }
    }

    fn advance(&mut self, direction: Direction) -> Result<()> {
        match self {
            Source::Memtable {
                memtable,
                bounds,
                buffered,
                exhausted,
            } => {
                if let Some(last) = buffered.pop_front()
                    && buffered.is_empty()
                    && !*exhausted
                {
                    memtable::resume_after(bounds, &last, direction);
                    fill(memtable, bounds, buffered, exhausted, direction);
                }
                Ok(())
            }
            Source::Table(cursor) => match direction {
                Direction::Forward => cursor.move_next(),
                Direction::Reverse => cursor.move_prev(),
            },
        }
    }
}

fn fill(
    memtable: &Memtable,
    bounds: &(Bound<InternalKey>, Bound<InternalKey>),
    buffered: &mut VecDeque<Entry>,
    exhausted: &mut bool,
    direction: Direction,
) {
    let chunk = memtable.chunk(bounds, direction, CHUNK);
    *exhausted = chunk.len() < CHUNK;
    buffered.extend(chunk);
}

/// A source's next version, ordered so the heap's top is the one to take.
struct Next {
    key: Bytes,
    seq: SeqNo,
    source: usize,
    reverse: bool,
}

impl Ord for Next {
    fn cmp(&self, other: &Next) -> Ordering {
        let order = compare(&self.key, self.seq, &other.key, other.seq);
        // The heap pops its greatest: going forward, that must be the
        // smallest version.
        if self.reverse { order } else { order.reverse() }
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

/// A scan over one snapshot.
pub struct Scan<'a> {
    sources: Vec<Source<'a>>,
    heap: BinaryHeap<Next>,
    range: KeyRange,
    direction: Direction,
    seq: SeqNo,
    /// Going forward: the last key decided, whose older versions are
    /// skipped.
    decided: Option<Bytes>,
    /// In reverse: the key being read, and its newest visible version so
    /// far.
    reading: Option<(Bytes, Option<Entry>)>,
    /// Set once it has returned its last item or an error.
    done: bool,
    /// An error from positioning the sources, returned first.
    error: Option<crate::Error>,
}

impl<'a> Scan<'a> {
    pub(super) fn new(
        version: &'a Version,
        seq: SeqNo,
        range: KeyRange,
        direction: Direction,
    ) -> Scan<'a> {
        let done = range.is_empty();
        let mut scan = Scan {
            sources: Vec::new(),
            heap: BinaryHeap::new(),
            range,
            direction,
            seq,
            decided: None,
            reading: None,
            done,
            error: None,
        };
        if scan.done {
            return scan;
        }
        for memtable in &version.memtables {
            let bounds = memtable::bounds(&scan.range);
            let mut buffered = VecDeque::new();
            let mut exhausted = false;
            fill(memtable, &bounds, &mut buffered, &mut exhausted, direction);
            scan.sources.push(Source::Memtable {
                memtable,
                bounds,
                buffered,
                exhausted,
            });
        }
        for table in version.tables() {
            if !overlaps(&scan.range, &table.meta.first_key, &table.meta.last_key) {
                continue;
            }
            let mut cursor = table.table.cursor();
            if let Err(error) = position(&mut cursor, &scan.range, direction) {
                scan.error = Some(error);
                return scan;
            }
            scan.sources.push(Source::Table(cursor));
        }
        for source in 0..scan.sources.len() {
            scan.push(source);
        }
        scan
    }

    fn push(&mut self, source: usize) {
        if let Some(entry) = self.sources[source].current() {
            self.heap.push(Next {
                key: entry.key.clone(),
                seq: entry.seq,
                source,
                reverse: self.direction == Direction::Reverse,
            });
        }
    }

    /// The next version in scan order, from whichever source holds it.
    fn next_version(&mut self) -> Option<Result<Entry>> {
        let next = self.heap.pop()?;
        let source = &mut self.sources[next.source];
        let entry = source
            .current()
            .expect("a source in the heap has a version")
            .clone();
        if let Err(error) = source.advance(self.direction) {
            return Some(Err(error));
        }
        self.push(next.source);
        Some(Ok(entry))
    }

    /// Whether `key` lies past the far end of the range, so that every
    /// later version does too.
    fn past_the_end(&self, key: &[u8]) -> bool {
        match self.direction {
            Direction::Forward => match self.range.end() {
                Bound::Included(end) => key > end.as_ref(),
                Bound::Excluded(end) => key >= end.as_ref(),
                Bound::Unbounded => false,
            },
            Direction::Reverse => match self.range.start() {
                Bound::Included(start) => key < start.as_ref(),
                Bound::Excluded(start) => key <= start.as_ref(),
                Bound::Unbounded => false,
            },
        }
    }

    fn next_forward(&mut self) -> Option<Result<(Bytes, Bytes)>> {
        loop {
            let entry = match self.next_version()? {
                Ok(entry) => entry,
                Err(error) => return Some(Err(error)),
            };
            if self.past_the_end(&entry.key) {
                return None;
            }
            if self.decided.as_ref() == Some(&entry.key) || entry.seq > self.seq {
                continue;
            }
            self.decided = Some(entry.key.clone());
            if entry.kind == Kind::Put {
                return Some(Ok((entry.key, entry.value)));
            }
        }
    }

    fn next_reverse(&mut self) -> Option<Result<(Bytes, Bytes)>> {
        loop {
            let entry = match self.next_version() {
                Some(Ok(entry)) if !self.past_the_end(&entry.key) => entry,
                Some(Err(error)) => return Some(Err(error)),
                // The end: the key being read is complete.
                _ => {
                    self.done = true;
                    return self.reading.take().and_then(visible);
                }
            };
            let finished = match &self.reading {
                Some((key, _)) if *key != entry.key => self.reading.take(),
                _ => None,
            };
            let reading = self
                .reading
                .get_or_insert_with(|| (entry.key.clone(), None));
            // Oldest first: each visible version replaces the one before.
            if entry.seq <= self.seq {
                reading.1 = Some(entry);
            }
            if let Some(answer) = finished.and_then(visible) {
                return Some(answer);
            }
        }
    }
}

/// The answer a key's visible version gives: its value, or nothing for a
/// deletion or a key the snapshot cannot see.
fn visible((_, version): (Bytes, Option<Entry>)) -> Option<Result<(Bytes, Bytes)>> {
    version
        .filter(|entry| entry.kind == Kind::Put)
        .map(|entry| Ok((entry.key, entry.value)))
}

/// Whether a table holding keys from `first` to `last` may hold one in
/// `range`.
fn overlaps(range: &KeyRange, first: &[u8], last: &[u8]) -> bool {
    let after_start = match range.start() {
        Bound::Included(start) => last >= start.as_ref(),
        Bound::Excluded(start) => last > start.as_ref(),
        Bound::Unbounded => true,
    };
    let before_end = match range.end() {
        Bound::Included(end) => first <= end.as_ref(),
        Bound::Excluded(end) => first < end.as_ref(),
        Bound::Unbounded => true,
    };
    after_start && before_end
}

/// Places a table cursor on the first version a scan of `range` in
/// `direction` can need.
fn position(cursor: &mut Cursor<'_>, range: &KeyRange, direction: Direction) -> Result<()> {
    // Sequence number 0 is never written: (key, 0) sorts after every version
    // of key, and (key, MAX) before them.
    let (newest, oldest) = (SeqNo::new(u64::MAX), SeqNo::ZERO);
    match direction {
        Direction::Forward => match range.start() {
            Bound::Included(key) => cursor.seek(key, newest),
            Bound::Excluded(key) => cursor.seek(key, oldest),
            Bound::Unbounded => cursor.seek_to_first(),
        },
        Direction::Reverse => match range.end() {
            Bound::Included(key) => cursor.seek_for_prev(key, oldest),
            Bound::Excluded(key) => cursor.seek_for_prev(key, newest),
            Bound::Unbounded => cursor.seek_to_last(),
        },
    }
}

impl Iterator for Scan<'_> {
    type Item = Result<(Bytes, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.error.take() {
            self.done = true;
            return Some(Err(error));
        }
        if self.done {
            return None;
        }
        let item = match self.direction {
            Direction::Forward => self.next_forward(),
            Direction::Reverse => self.next_reverse(),
        };
        if !matches!(item, Some(Ok(_))) {
            self.done = true;
        }
        item
    }
}
