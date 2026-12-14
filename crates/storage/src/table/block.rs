//! A block: prefix-compressed entries, then the restart points.
//!
//! ```text
//! entry:  shared varint | unshared varint | value_len varint
//!         | key bytes after the shared prefix | seq and kind (8 bytes) | value
//! block:  entry… | restart offset (u32)… | restart count (u32)
//! ```
//!
//! `shared` is how many leading bytes the key has in common with the
//! previous entry's key. At a restart point it is 0, so a binary search can
//! read the key there without reading what comes before.

use std::cmp::Ordering;

use bytes::Bytes;

use super::format::{Reader, pack, put_varint, unpack};
use super::{Entry, Kind, compare};
use crate::SeqNo;

/// Builds one block.
#[derive(Debug)]
pub(super) struct BlockBuilder {
    buf: Vec<u8>,
    restarts: Vec<u32>,
    interval: usize,
    since_restart: usize,
    last_key: Vec<u8>,
}

impl BlockBuilder {
    pub(super) fn new(interval: usize) -> BlockBuilder {
        BlockBuilder {
            buf: Vec::new(),
            restarts: Vec::new(),
            interval: interval.max(1),
            since_restart: 0,
            last_key: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.restarts.is_empty()
    }

    /// The block's size if it were finished now.
    pub(super) fn len(&self) -> usize {
        self.buf.len() + 4 * self.restarts.len() + 4
    }

    /// Appends an entry; entries must come in table order.
    pub(super) fn add(&mut self, key: &[u8], seq: SeqNo, kind: Kind, value: &[u8]) {
        let shared = if self.is_empty() || self.since_restart == self.interval {
            self.restarts.push(self.buf.len() as u32);
            self.since_restart = 0;
            0
        } else {
            self.last_key
                .iter()
                .zip(key)
                .take_while(|(a, b)| a == b)
                .count()
        };
        put_varint(&mut self.buf, shared as u64);
        put_varint(&mut self.buf, (key.len() - shared) as u64);
        put_varint(&mut self.buf, value.len() as u64);
        self.buf.extend_from_slice(&key[shared..]);
        self.buf.extend_from_slice(&pack(seq, kind).to_le_bytes());
        self.buf.extend_from_slice(value);
        self.last_key.clear();
        self.last_key.extend_from_slice(key);
        self.since_restart += 1;
    }

    /// The finished block, leaving the builder empty for the next one.
    pub(super) fn finish(&mut self) -> Vec<u8> {
        let mut block = std::mem::take(&mut self.buf);
        for restart in &self.restarts {
            block.extend_from_slice(&restart.to_le_bytes());
        }
        block.extend_from_slice(&(self.restarts.len() as u32).to_le_bytes());
        self.restarts.clear();
        self.since_restart = 0;
        self.last_key.clear();
        block
    }
}

/// A block read back, whose checksum has passed. Its contents are still
/// checked as they are decoded: a checksum catches damage, not a writer's
/// bug, and nothing malformed may be served.
#[derive(Debug, Clone)]
pub(super) struct Block {
    data: Bytes,
    /// Where the restart offsets start: the end of the entries.
    entries_end: usize,
    restarts: usize,
}

impl Block {
    /// `None` if the restart section is malformed.
    pub(super) fn new(data: Bytes) -> Option<Block> {
        let len = data.len();
        let count_at = len.checked_sub(4)?;
        let restarts = u32::from_le_bytes(data[count_at..].try_into().ok()?) as usize;
        let entries_end = count_at.checked_sub(restarts.checked_mul(4)?)?;
        let block = Block {
            data,
            entries_end,
            restarts,
        };
        // Restart offsets must start at 0 and increase inside the entries.
        let mut previous = None;
        for i in 0..restarts {
            let offset = block.restart(i);
            let in_order = match previous {
                None => offset == 0,
                Some(previous) => offset > previous,
            };
            if !in_order || offset >= entries_end {
                return None;
            }
            previous = Some(offset);
        }
        if (restarts == 0) != (entries_end == 0) {
            return None;
        }
        Some(block)
    }

    fn restart(&self, i: usize) -> usize {
        let at = self.entries_end + 4 * i;
        u32::from_le_bytes(self.data[at..at + 4].try_into().expect("4 bytes")) as usize
    }

    /// Decodes the entry at `offset`, whose key shares a prefix with `key`,
    /// the previous entry's key, which it becomes. Returns the entry's
    /// sequence number, kind and value, and where the next entry starts.
    fn decode(&self, offset: usize, key: &mut Vec<u8>) -> Option<(SeqNo, Kind, Bytes, usize)> {
        let mut reader = Reader(self.data.get(offset..self.entries_end)?);
        let shared = usize::try_from(reader.varint()?).ok()?;
        let unshared = usize::try_from(reader.varint()?).ok()?;
        let value_len = usize::try_from(reader.varint()?).ok()?;
        if shared > key.len() {
            return None;
        }
        let suffix = reader.take(unshared)?;
        key.truncate(shared);
        key.extend_from_slice(suffix);
        let (seq, kind) = unpack(reader.u64()?)?;
        let value_at = self.entries_end - reader.0.len();
        reader.take(value_len)?;
        let next = self.entries_end - reader.0.len();
        Some((
            seq,
            kind,
            self.data.slice(value_at..value_at + value_len),
            next,
        ))
    }

    /// The entry at a restart point, which must store its key in full.
    fn restart_entry(&self, i: usize) -> Option<(Vec<u8>, SeqNo)> {
        let offset = self.restart(i);
        let mut key = Vec::new();
        let mut reader = Reader(self.data.get(offset..self.entries_end)?);
        if reader.varint()? != 0 {
            return None;
        }
        let (seq, _, _, _) = self.decode(offset, &mut key)?;
        Some((key, seq))
    }

    /// How many restart segments the block has (0 for an empty block).
    pub(super) fn segments(&self) -> usize {
        self.restarts
    }

    /// The restart segment that holds the first entry at or after
    /// (`key`, `seq`), or the last one before it: the caller searches inside
    /// it and moves on if the target is past its end.
    pub(super) fn segment_for(&self, key: &[u8], seq: SeqNo) -> Option<usize> {
        if self.restarts == 0 {
            return None;
        }
        let (mut low, mut high) = (0, self.restarts);
        while low < high {
            let mid = (low + high) / 2;
            let (restart_key, restart_seq) = self.restart_entry(mid)?;
            if compare(&restart_key, restart_seq, key, seq) == Ordering::Less {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        Some(low.saturating_sub(1))
    }

    /// The entries of restart segment `i` only, in order: decoded from its
    /// restart point to the next one, not the whole block. `None` if any is
    /// malformed or out of order, or the segment does not end at a boundary.
    pub(super) fn segment(&self, i: usize) -> Option<Vec<Entry>> {
        if i >= self.restarts {
            return None;
        }
        let start = self.restart(i);
        let end = if i + 1 < self.restarts {
            self.restart(i + 1)
        } else {
            self.entries_end
        };
        let mut entries: Vec<Entry> = Vec::new();
        let mut key = Vec::new();
        let mut offset = start;
        while offset < end {
            let (seq, kind, value, next) = self.decode(offset, &mut key)?;
            if let Some(previous) = entries.last()
                && previous.cmp_version(&key, seq) != Ordering::Less
            {
                return None;
            }
            entries.push(Entry {
                key: Bytes::copy_from_slice(&key),
                seq,
                kind,
                value,
            });
            offset = next;
        }
        (offset == end && !entries.is_empty()).then_some(entries)
    }

    /// Every entry, in order; `None` if any is malformed or out of order.
    pub(super) fn entries(&self) -> Option<Vec<Entry>> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut key = Vec::new();
        let mut offset = 0;
        let mut restart = 0;
        while offset < self.entries_end {
            let at_restart = restart < self.restarts && self.restart(restart) == offset;
            if at_restart {
                restart += 1;
                key.clear();
            }
            let (seq, kind, value, next) = self.decode(offset, &mut key)?;
            if let Some(previous) = entries.last()
                && previous.cmp_version(&key, seq) != Ordering::Less
            {
                return None;
            }
            entries.push(Entry {
                key: Bytes::copy_from_slice(&key),
                seq,
                kind,
                value,
            });
            offset = next;
        }
        // Every restart point must have been met at an entry boundary.
        (restart == self.restarts).then_some(entries)
    }

    /// The first entry at or after (`key`, `seq`) in table order, or `None`
    /// if the block has none; `Err(())` if the block is malformed.
    pub(super) fn seek(&self, key: &[u8], seq: SeqNo) -> Result<Option<Entry>, ()> {
        // The last restart point whose entry is before the target: the
        // target, if present, is at or after it and before the next one.
        let (mut low, mut high) = (0, self.restarts);
        while low < high {
            let mid = (low + high) / 2;
            let (restart_key, restart_seq) = self.restart_entry(mid).ok_or(())?;
            if compare(&restart_key, restart_seq, key, seq) == Ordering::Less {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let start = low.saturating_sub(1);
        let mut offset = if self.restarts == 0 {
            return Ok(None);
        } else {
            self.restart(start)
        };
        let mut current = Vec::new();
        while offset < self.entries_end {
            let (found_seq, kind, value, next) = self.decode(offset, &mut current).ok_or(())?;
            if compare(&current, found_seq, key, seq) != Ordering::Less {
                return Ok(Some(Entry {
                    key: Bytes::copy_from_slice(&current),
                    seq: found_seq,
                    kind,
                    value,
                }));
            }
            offset = next;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(entries: &[(&str, u64)], interval: usize) -> Block {
        let mut builder = BlockBuilder::new(interval);
        for (key, seq) in entries {
            builder.add(key.as_bytes(), SeqNo::new(*seq), Kind::Put, key.as_bytes());
        }
        Block::new(Bytes::from(builder.finish())).unwrap()
    }

    #[test]
    fn prefixes_are_shared_and_restored() {
        let keys = [
            ("t7/Product/shirt-7", 3),
            ("t7/Product/shirt-8", 9),
            ("t7/Product/shirt-8", 2),
            ("t7/Product/shirt-9", 1),
        ];
        let encode = |interval| {
            let mut builder = BlockBuilder::new(interval);
            for (key, seq) in keys {
                builder.add(key.as_bytes(), SeqNo::new(seq), Kind::Put, b"v");
            }
            builder.finish()
        };
        // A restart at every entry stores every key in full.
        let (bytes, unshared) = (encode(16), encode(1));
        assert!(
            bytes.len() + 40 < unshared.len(),
            "{} bytes shared, {} unshared",
            bytes.len(),
            unshared.len()
        );
        let block = Block::new(Bytes::from(bytes)).unwrap();
        let found: Vec<_> = block
            .entries()
            .unwrap()
            .into_iter()
            .map(|entry| {
                (
                    String::from_utf8(entry.key.to_vec()).unwrap(),
                    entry.seq.get(),
                )
            })
            .collect();
        let expected: Vec<_> = keys.iter().map(|(k, s)| ((*k).to_owned(), *s)).collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn seek_finds_the_first_entry_at_or_after() {
        let keys: Vec<(String, u64)> = (0..50).map(|i| (format!("k{i:03}"), 1)).collect();
        let refs: Vec<(&str, u64)> = keys.iter().map(|(k, s)| (k.as_str(), *s)).collect();
        for interval in [1, 3, 16] {
            let block = build(&refs, interval);
            for i in 0..50 {
                let key = format!("k{i:03}");
                let found = block.seek(key.as_bytes(), SeqNo::new(5)).unwrap().unwrap();
                assert_eq!(found.key, key.as_bytes(), "interval {interval}");
                // Just after: the next key.
                let after = block
                    .seek(format!("{key}x").as_bytes(), SeqNo::new(5))
                    .unwrap();
                match after {
                    Some(entry) => assert_eq!(entry.key, format!("k{:03}", i + 1).as_bytes()),
                    None => assert_eq!(i, 49),
                }
            }
            assert_eq!(block.seek(b"z", SeqNo::new(5)).unwrap(), None);
        }
    }

    #[test]
    fn a_newer_target_than_every_version_finds_the_newest() {
        let block = build(&[("a", 9), ("a", 5), ("a", 1), ("b", 4)], 2);
        let seq_of = |seq| {
            block
                .seek(b"a", SeqNo::new(seq))
                .unwrap()
                .map(|e| e.seq.get())
        };
        assert_eq!(seq_of(100), Some(9));
        assert_eq!(seq_of(7), Some(5));
        assert_eq!(seq_of(5), Some(5));
        assert_eq!(seq_of(0), Some(4), "past every version of a: b");
    }

    #[test]
    fn malformed_restarts_are_refused() {
        let mut bytes = {
            let mut builder = BlockBuilder::new(1);
            builder.add(b"a", SeqNo::new(1), Kind::Put, b"");
            builder.add(b"b", SeqNo::new(1), Kind::Put, b"");
            builder.finish()
        };
        let count_at = bytes.len() - 4;
        bytes[count_at] = 200;
        assert!(Block::new(Bytes::from(bytes)).is_none());
    }
}
