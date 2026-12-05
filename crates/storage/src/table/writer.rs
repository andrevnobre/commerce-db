//! Writing a table.

use std::cmp::Ordering;
use std::sync::Arc;

use bytes::Bytes;

use super::block::BlockBuilder;
use super::format::{FOOTER_LEN, Footer, Handle, MAX_SEQ, put_trailer};
use super::{Kind, TableOptions, bloom, compare};
use crate::vfs::File;
use crate::{Error, MAX_KEY_LEN, MAX_VALUE_LEN, Result, SeqNo};

/// What a finished table holds: what a manifest records about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    /// The file's size in bytes.
    pub len: u64,
    /// Versions in it, deletions included.
    pub entries: u64,
    /// Deletions among them.
    pub deletions: u64,
    /// The first version: the smallest key, at its newest sequence number.
    /// `None` for an empty table.
    pub first: Option<(Bytes, SeqNo)>,
    /// The last version: the largest key, at its oldest sequence number.
    pub last: Option<(Bytes, SeqNo)>,
    /// The smallest and largest sequence numbers in it.
    pub seqs: Option<(SeqNo, SeqNo)>,
}

/// Writes a table to a file, appending block by block.
///
/// Versions must be added in table order — by key, then newest first — and
/// each (key, sequence number) once. [`finish`](TableWriter::finish) writes
/// the filter, the index and the footer, and syncs the file. Naming the
/// file and making its name durable is the caller's job.
#[derive(Debug)]
pub struct TableWriter {
    file: Arc<dyn File>,
    options: TableOptions,
    offset: u64,
    block: BlockBuilder,
    index: BlockBuilder,
    /// One hash per distinct key, for the filter.
    hashes: Vec<u64>,
    /// The last version added, and whether it closed a block not yet
    /// indexed.
    last: Option<(Vec<u8>, SeqNo)>,
    pending_index: Option<Handle>,
    buf: Vec<u8>,
    info: TableInfo,
}

impl TableWriter {
    /// A writer that appends to `file`, which should be empty.
    pub fn new(file: Arc<dyn File>, options: TableOptions) -> TableWriter {
        TableWriter {
            file,
            options,
            offset: 0,
            block: BlockBuilder::new(options.restart_interval),
            // The index is decoded whole when the table opens, so its restart
            // points only bound how far a damaged key can mislead.
            index: BlockBuilder::new(options.restart_interval),
            hashes: Vec::new(),
            last: None,
            pending_index: None,
            buf: Vec::new(),
            info: TableInfo {
                len: 0,
                entries: 0,
                deletions: 0,
                first: None,
                last: None,
                seqs: None,
            },
        }
    }

    /// Adds a version. Out of order, repeated, or over the storage's size
    /// limits, it is [`Error::InvalidInput`].
    pub fn add(&mut self, key: &[u8], seq: SeqNo, kind: Kind, value: &[u8]) -> Result<()> {
        if key.is_empty() || key.len() > MAX_KEY_LEN || value.len() > MAX_VALUE_LEN {
            return Err(Error::InvalidInput(format!(
                "a {}-byte key or {}-byte value cannot go in a table",
                key.len(),
                value.len()
            )));
        }
        if seq.get() > MAX_SEQ {
            return Err(Error::InvalidInput(format!(
                "sequence {seq} is past what a table holds"
            )));
        }
        if kind == Kind::Delete && !value.is_empty() {
            return Err(Error::InvalidInput("a deletion has no value".into()));
        }
        let new_key = match &self.last {
            Some((last_key, last_seq)) => {
                if compare(last_key, *last_seq, key, seq) != Ordering::Less {
                    return Err(Error::InvalidInput(
                        "table versions must be added in order, each once".into(),
                    ));
                }
                last_key.as_slice() != key
            }
            None => true,
        };
        // The index entry of a finished block waits for this key, so it can
        // still be told apart from the next block's first version.
        if let Some(handle) = self.pending_index.take() {
            self.add_index(handle);
        }
        if new_key {
            self.hashes.push(bloom::hash(key));
        }
        self.block.add(key, seq, kind, value);
        self.last = Some((key.to_vec(), seq));

        let info = &mut self.info;
        info.entries += 1;
        if kind == Kind::Delete {
            info.deletions += 1;
        }
        if info.first.is_none() {
            info.first = Some((Bytes::copy_from_slice(key), seq));
        }
        info.seqs = Some(match info.seqs {
            None => (seq, seq),
            Some((low, high)) => (low.min(seq), high.max(seq)),
        });

        if self.block.len() >= self.options.block_size {
            self.flush_block()?;
        }
        Ok(())
    }

    fn add_index(&mut self, handle: Handle) {
        let (key, seq) = self.last.as_ref().expect("a block holds a version");
        let mut value = Vec::new();
        handle.encode(&mut value);
        self.index.add(key, *seq, Kind::Put, &value);
    }

    /// Writes the current data block; its index entry is added once the
    /// next version arrives, or at the end.
    fn flush_block(&mut self) -> Result<()> {
        let contents = self.block.finish();
        let handle = self.write_block(&contents)?;
        self.pending_index = Some(handle);
        Ok(())
    }

    fn write_block(&mut self, contents: &[u8]) -> Result<Handle> {
        self.buf.clear();
        self.buf.extend_from_slice(contents);
        put_trailer(&mut self.buf, contents);
        self.file.append(&self.buf)?;
        let handle = Handle {
            offset: self.offset,
            len: contents.len() as u64,
        };
        self.offset += self.buf.len() as u64;
        Ok(handle)
    }

    /// Bytes written so far, with the block being built: about how large the
    /// table would be if finished now, before its filter and index.
    pub fn len(&self) -> u64 {
        self.offset + self.block.len() as u64
    }

    /// Whether no version was added yet.
    pub fn is_empty(&self) -> bool {
        self.info.entries == 0
    }

    /// Writes the rest of the table and syncs it.
    pub fn finish(mut self) -> Result<TableInfo> {
        if !self.block.is_empty() {
            self.flush_block()?;
        }
        if let Some(handle) = self.pending_index.take() {
            self.add_index(handle);
        }
        let filter = bloom::build(&self.hashes, self.options.bloom_bits_per_key);
        let filter = self.write_block(&filter)?;
        let index = self.index.finish();
        let index = self.write_block(&index)?;
        let footer = Footer {
            filter,
            index,
            entries: self.info.entries,
        };
        self.file.append(&footer.encode())?;
        self.offset += FOOTER_LEN as u64;
        self.file.sync()?;
        self.info.len = self.offset;
        self.info.last = self.last.take().map(|(key, seq)| (Bytes::from(key), seq));
        Ok(self.info)
    }
}
