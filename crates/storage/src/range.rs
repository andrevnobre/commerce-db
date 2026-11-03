use std::ops::Bound;

use bytes::Bytes;

/// Which way a scan walks its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Ascending key order.
    Forward,
    /// Descending key order.
    Reverse,
}

/// A range of keys, with each end inclusive, exclusive or open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRange {
    start: Bound<Bytes>,
    end: Bound<Bytes>,
}

impl KeyRange {
    /// A range from `start` to `end`.
    pub fn new(start: Bound<Bytes>, end: Bound<Bytes>) -> Self {
        KeyRange { start, end }
    }

    /// Every key.
    pub fn all() -> Self {
        KeyRange::new(Bound::Unbounded, Bound::Unbounded)
    }

    /// Keys from `start` (inclusive) up to `end` (exclusive).
    pub fn between(start: impl Into<Bytes>, end: impl Into<Bytes>) -> Self {
        KeyRange::new(Bound::Included(start.into()), Bound::Excluded(end.into()))
    }

    /// Every key that begins with `prefix`.
    ///
    /// This is the range scan most structures above storage use: a tenant's
    /// keys, a product's edges, a category's listing.
    pub fn prefix(prefix: impl Into<Bytes>) -> Self {
        let prefix = prefix.into();
        if prefix.is_empty() {
            return KeyRange::all();
        }
        let end = match prefix_successor(&prefix) {
            Some(successor) => Bound::Excluded(successor),
            None => Bound::Unbounded,
        };
        KeyRange::new(Bound::Included(prefix), end)
    }

    /// The lower end.
    pub fn start(&self) -> &Bound<Bytes> {
        &self.start
    }

    /// The upper end.
    pub fn end(&self) -> &Bound<Bytes> {
        &self.end
    }

    /// Whether `key` falls inside the range.
    pub fn contains(&self, key: &[u8]) -> bool {
        let above_start = match &self.start {
            Bound::Included(s) => key >= s.as_ref(),
            Bound::Excluded(s) => key > s.as_ref(),
            Bound::Unbounded => true,
        };
        let below_end = match &self.end {
            Bound::Included(e) => key <= e.as_ref(),
            Bound::Excluded(e) => key < e.as_ref(),
            Bound::Unbounded => true,
        };
        above_start && below_end
    }

    /// Whether no key can fall inside the range, such as when its start lies
    /// after its end.
    pub fn is_empty(&self) -> bool {
        match (&self.start, &self.end) {
            (Bound::Unbounded, _) | (_, Bound::Unbounded) => false,
            (Bound::Included(s), Bound::Included(e)) => s > e,
            (Bound::Included(s), Bound::Excluded(e)) | (Bound::Excluded(s), Bound::Included(e)) => {
                s >= e
            }
            // (s, e) exclusive on both ends: empty when e is s or s + [0x00],
            // the only key immediately after s.
            (Bound::Excluded(s), Bound::Excluded(e)) => {
                s >= e || (e.len() == s.len() + 1 && e.starts_with(s) && e[s.len()] == 0)
            }
        }
    }
}

/// The smallest key greater than every key that starts with `prefix`, or
/// `None` if there is no such key because the prefix is all `0xFF` bytes.
fn prefix_successor(prefix: &[u8]) -> Option<Bytes> {
    let last = prefix.iter().rposition(|&b| b != 0xFF)?;
    let mut successor = prefix[..=last].to_vec();
    successor[last] += 1;
    Some(Bytes::from(successor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_covers_exactly_the_keys_with_that_prefix() {
        let range = KeyRange::prefix("ab");
        assert!(range.contains(b"ab"));
        assert!(range.contains(b"ab\x00"));
        assert!(range.contains(b"ab\xff\xff"));
        assert!(!range.contains(b"aa\xff"));
        assert!(!range.contains(b"ac"));
        assert!(!range.contains(b"a"));
    }

    #[test]
    fn prefix_ending_in_ff_carries_into_earlier_byte() {
        let range = KeyRange::prefix(&b"a\xff"[..]);
        assert_eq!(range.end(), &Bound::Excluded(Bytes::from("b")));
        assert!(range.contains(b"a\xff\xff"));
        assert!(!range.contains(b"b"));
    }

    #[test]
    fn prefix_of_only_ff_is_unbounded_above() {
        let range = KeyRange::prefix(&b"\xff\xff"[..]);
        assert_eq!(range.end(), &Bound::Unbounded);
        assert!(range.contains(b"\xff\xff\xff"));
        assert!(!range.contains(b"\xff\xfe"));
    }

    #[test]
    fn empty_prefix_is_everything() {
        assert_eq!(KeyRange::prefix(""), KeyRange::all());
    }

    #[test]
    fn detects_empty_ranges() {
        assert!(KeyRange::between("b", "a").is_empty());
        assert!(KeyRange::between("a", "a").is_empty());
        assert!(!KeyRange::between("a", "b").is_empty());
        assert!(!KeyRange::all().is_empty());
        let open = |s: &'static str, e: &'static [u8]| {
            KeyRange::new(Bound::Excluded(s.into()), Bound::Excluded(e.into()))
        };
        assert!(open("a", b"a\x00").is_empty());
        assert!(!open("a", b"a\x01").is_empty());
        assert!(!open("a", b"a\x00\x00").is_empty());
    }
}
