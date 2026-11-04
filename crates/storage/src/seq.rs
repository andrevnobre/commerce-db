use std::fmt;

/// The position of a write batch in the total order of writes.
///
/// Every non-empty batch gets the next sequence number when it is applied.
/// A snapshot at sequence `n` sees exactly the batches numbered `1..=n`.
/// Callers can hand a sequence number back later to ask for a read that is
/// at least that fresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SeqNo(u64);

impl SeqNo {
    /// The sequence number of an empty storage, before any write.
    pub const ZERO: SeqNo = SeqNo(0);

    /// Wraps a raw sequence number.
    pub const fn new(value: u64) -> Self {
        SeqNo(value)
    }

    /// The raw sequence number.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The sequence number after this one.
    pub(crate) fn next(self) -> Self {
        SeqNo(self.0.checked_add(1).expect("sequence number overflow"))
    }
}

impl fmt::Display for SeqNo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
