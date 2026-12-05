//! Sorted table files: the immutable files the LSM flushes its memtable to
//! and compaction merges (`docs/design.md` §13, *The table file*).
//!
//! A table holds versions of keys — user key, sequence number, kind (put or
//! deletion) and value — sorted by user key, then from the newest sequence
//! number to the oldest. Its layout:
//!
//! ```text
//! [data block]…[data block][filter][index][footer]
//! ```
//!
//! - **Data blocks** of about [`TableOptions::block_size`] bytes. Keys are
//!   prefix-compressed against the previous one, with a full key every
//!   [`TableOptions::restart_interval`] entries (a restart point) so a
//!   block can be binary-searched.
//! - **A Bloom filter** over the user keys, so a read of a key the file does
//!   not hold usually touches no data block.
//! - **An index**: the last version in each data block and where the block
//!   is. It is held in memory while the table is open; a read is then one
//!   binary search in memory and one block read from disk.
//! - **A footer** of fixed size at the end, pointing to the filter and the
//!   index, with a magic number and a format version.
//!
//! Every block and the footer carry a CRC-32C, checked on every read:
//! damage anywhere is reported as [`Error::Corruption`](crate::Error),
//! never served.

mod block;
mod bloom;
mod cache;
mod format;
mod reader;
mod writer;

use std::cmp::Ordering;

use bytes::Bytes;

use crate::SeqNo;

pub use cache::{BlockCache, CacheStats};
pub use reader::{Cursor, Table};
pub use writer::{TableInfo, TableWriter};

/// What a version of a key is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The key was deleted: a tombstone, hiding older versions in older
    /// files.
    Delete,
    /// The key was set to the entry's value.
    Put,
}

/// One version of a key, as a table stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The key.
    pub key: Bytes,
    /// The batch that wrote it.
    pub seq: SeqNo,
    /// Put or deletion.
    pub kind: Kind,
    /// The value; empty for a deletion.
    pub value: Bytes,
}

impl Entry {
    /// Orders by key, then newest first: the order of a table.
    pub fn cmp_version(&self, key: &[u8], seq: SeqNo) -> Ordering {
        compare(&self.key, self.seq, key, seq)
    }
}

/// The order of versions in a table: by key, then from the newest sequence
/// number to the oldest.
pub fn compare(a_key: &[u8], a_seq: SeqNo, b_key: &[u8], b_seq: SeqNo) -> Ordering {
    a_key.cmp(b_key).then(b_seq.cmp(&a_seq))
}

/// How a table is laid out. The defaults are what the storage uses; tests
/// shrink them to get many blocks from little data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableOptions {
    /// A data block is closed once it reaches this many bytes.
    pub block_size: usize,
    /// Every this many entries, a block stores a key in full.
    pub restart_interval: usize,
    /// Bits of Bloom filter per distinct key: 10 gives about 1% false
    /// positives.
    pub bloom_bits_per_key: usize,
}

impl Default for TableOptions {
    fn default() -> TableOptions {
        TableOptions {
            block_size: 4096,
            restart_interval: 16,
            bloom_bits_per_key: 10,
        }
    }
}

#[cfg(test)]
mod tests;
