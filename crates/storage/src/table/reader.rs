//! Reading a table.

use std::cmp::Ordering;
use std::io;
use std::ops::Bound;
use std::sync::Arc;

use bytes::Bytes;

use super::block::Block;
use super::bloom::{self, Bloom};
use super::cache::BlockCache;
use super::format::{BLOCK_TRAILER_LEN, FOOTER_LEN, Footer, Handle, check_block};
use super::{Entry, compare};
use crate::vfs::File;
use crate::{Error, KeyRange, Result, SeqNo};

/// An open table: its index and filter in memory, its blocks on disk.
#[derive(Debug)]
pub struct Table {
    file: Arc<dyn File>,
    /// Per data block, in order: its last version and where it is.
    index: Vec<IndexEntry>,
    filter: Bloom,
    entries: u64,
    /// The cache its data blocks go through, and its id there.
    cache: Option<(Arc<BlockCache>, u64)>,
}

#[derive(Debug, Clone)]
struct IndexEntry {
    key: Bytes,
    seq: SeqNo,
    handle: Handle,
}

fn corrupt(problem: &str) -> Error {
    Error::Corruption(format!("table: {problem}"))
}

impl Table {
    /// Opens the table in `file`: reads the footer, the index and the
    /// filter, and checks them.
    pub fn open(file: Arc<dyn File>) -> Result<Table> {
        Table::open_inner(file, None)
    }

    /// [`open`](Table::open), reading data blocks through `cache`, where
    /// this table is `id`. Every table sharing a cache needs its own id.
    pub fn open_cached(file: Arc<dyn File>, id: u64, cache: Arc<BlockCache>) -> Result<Table> {
        Table::open_inner(file, Some((cache, id)))
    }

    fn open_inner(file: Arc<dyn File>, cache: Option<(Arc<BlockCache>, u64)>) -> Result<Table> {
        let len = file.len()?;
        let footer_at = len
            .checked_sub(FOOTER_LEN as u64)
            .ok_or_else(|| corrupt(&format!("{len} bytes is too short for a footer")))?;
        let mut bytes = vec![0; FOOTER_LEN];
        file.read_exact_at(&mut bytes, footer_at)?;
        let footer = Footer::decode(&bytes).map_err(|problem| corrupt(&problem))?;

        // The blocks lie in order: data, then filter, then index, then the
        // footer, with nothing between.
        let end_of = |handle: Handle| handle.offset + handle.len + BLOCK_TRAILER_LEN as u64;
        if end_of(footer.filter) != footer.index.offset || end_of(footer.index) != footer_at {
            return Err(corrupt("footer points outside the file's layout"));
        }

        let mut table = Table {
            file,
            index: Vec::new(),
            filter: Bloom::decode(&[0, 1]).expect("a valid empty filter"),
            entries: footer.entries,
            cache: None,
        };
        let filter = table.read_block(footer.filter, "filter")?;
        table.filter = Bloom::decode(&filter).ok_or_else(|| corrupt("malformed filter"))?;
        let index = table.read_block(footer.index, "index")?;
        let index = Block::new(index)
            .and_then(|block| block.entries())
            .ok_or_else(|| corrupt("malformed index"))?;
        let mut next = 0;
        for entry in index {
            let handle = Handle::decode(&entry.value)
                .filter(|handle| handle.offset == next)
                .ok_or_else(|| corrupt("index entry points to no block"))?;
            next = end_of(handle);
            table.index.push(IndexEntry {
                key: entry.key,
                seq: entry.seq,
                handle,
            });
        }
        if next != footer.filter.offset {
            return Err(corrupt("index does not cover the data blocks"));
        }
        table.cache = cache;
        Ok(table)
    }

    /// Versions in the table, deletions included, as the footer records.
    pub fn entries(&self) -> u64 {
        self.entries
    }

    /// Data blocks in the table.
    pub fn blocks(&self) -> usize {
        self.index.len()
    }

    /// Bytes the open table holds in memory: its index and filter.
    pub fn memory(&self) -> usize {
        self.filter.len()
            + self
                .index
                .iter()
                .map(|entry| entry.key.len() + std::mem::size_of::<IndexEntry>())
                .sum::<usize>()
    }

    /// Bytes of the data blocks that may hold keys in `range`, from the
    /// index alone: exact but for the blocks at either end, which may hold
    /// keys outside it too.
    pub fn approximate_size(&self, range: &KeyRange) -> u64 {
        // Block i holds the keys after block i-1's last and up to its own.
        let first = match range.start() {
            Bound::Included(start) => self.index.partition_point(|e| e.key < *start),
            Bound::Excluded(start) => self.index.partition_point(|e| e.key <= *start),
            Bound::Unbounded => 0,
        };
        // The first block whose predecessor ends at or past the end.
        let past = match range.end() {
            Bound::Included(end) => self.index.partition_point(|e| e.key <= *end) + 1,
            Bound::Excluded(end) => self.index.partition_point(|e| e.key < *end) + 1,
            Bound::Unbounded => self.index.len(),
        }
        .min(self.index.len());
        self.index
            .get(first..past)
            .unwrap_or_default()
            .iter()
            .map(|entry| entry.handle.len + BLOCK_TRAILER_LEN as u64)
            .sum()
    }

    /// Whether the table may hold a version of `key`. `false` is certain.
    pub fn may_contain(&self, key: &[u8]) -> bool {
        self.filter.may_contain(bloom::hash(key))
    }

    /// The newest version of `key` at or before `seq` — which may be a
    /// deletion — or `None` if the table holds none.
    pub fn get(&self, key: &[u8], seq: SeqNo) -> Result<Option<Entry>> {
        if !self.may_contain(key) {
            return Ok(None);
        }
        let Some(block) = self.block_for(key, seq) else {
            return Ok(None);
        };
        let found = self
            .read_data(block, true)?
            .seek(key, seq)
            .map_err(|()| corrupt("malformed data block"))?;
        Ok(found.filter(|entry| entry.key == key))
    }

    /// A cursor over the table, not yet positioned.
    pub fn cursor(&self) -> Cursor<'_> {
        Cursor {
            table: self,
            block: 0,
            segment: 0,
            data: None,
            entries: Vec::new(),
            pos: None,
            cached: true,
        }
    }

    /// A cursor that reads around the block cache, neither using nor
    /// filling it: for compaction, which reads every block once and would
    /// otherwise push out the blocks readers keep coming back to.
    pub fn cursor_uncached(&self) -> Cursor<'_> {
        Cursor {
            cached: false,
            ..self.cursor()
        }
    }

    /// The first block whose last version is at or after (`key`, `seq`).
    fn block_for(&self, key: &[u8], seq: SeqNo) -> Option<usize> {
        let at = self
            .index
            .partition_point(|entry| compare(&entry.key, entry.seq, key, seq) == Ordering::Less);
        (at < self.index.len()).then_some(at)
    }

    fn read_block(&self, handle: Handle, what: &str) -> Result<Bytes> {
        let len = usize::try_from(handle.len)
            .ok()
            .and_then(|len| len.checked_add(BLOCK_TRAILER_LEN))
            .ok_or_else(|| corrupt("block length overflows"))?;
        let mut raw = vec![0; len];
        self.file
            .read_exact_at(&mut raw, handle.offset)
            .map_err(|error| match error.kind() {
                io::ErrorKind::UnexpectedEof => corrupt(&format!("{what} block past the end")),
                _ => Error::Io(error),
            })?;
        check_block(Bytes::from(raw), what, handle)
    }

    fn read_data(&self, block: usize, cached: bool) -> Result<Block> {
        let handle = self.index[block].handle;
        let bytes = match self.cache.as_ref().filter(|_| cached) {
            None => self.read_block(handle, "data")?,
            Some((cache, id)) => match cache.get(*id, handle.offset) {
                Some(bytes) => bytes,
                None => {
                    let bytes = self.read_block(handle, "data")?;
                    cache.insert(*id, handle.offset, bytes.clone());
                    bytes
                }
            },
        };
        Block::new(bytes).ok_or_else(|| corrupt("malformed data block"))
    }

    /// Checks a segment read from block `block` against the index: the
    /// block's first entry comes after the previous block's last (for the
    /// first segment), and its last entry is the index's version (for the
    /// last one). Order inside a segment is checked when it is decoded.
    fn check_edges(&self, block: usize, first: bool, last: bool, entries: &[Entry]) -> Result<()> {
        let indexed = &self.index[block];
        if last
            && !entries
                .last()
                .is_some_and(|e| e.key == indexed.key && e.seq == indexed.seq)
        {
            return Err(corrupt("data block disagrees with the index"));
        }
        if first && let Some(previous) = block.checked_sub(1).map(|i| &self.index[i]) {
            let after = entries
                .first()
                .is_some_and(|e| e.cmp_version(&previous.key, previous.seq) == Ordering::Greater);
            if !after {
                return Err(corrupt("data block disagrees with the index"));
            }
        }
        Ok(())
    }
}

/// A position in a table, moving either way, one restart segment of one
/// block in memory at a time.
///
/// Positioning methods leave the cursor on a version, or past either end
/// (`entry` is then `None`). An error leaves it past the end.
#[derive(Debug)]
pub struct Cursor<'a> {
    table: &'a Table,
    block: usize,
    segment: usize,
    /// The current block, read once and kept while the cursor is in it.
    data: Option<Block>,
    entries: Vec<Entry>,
    pos: Option<usize>,
    /// Whether blocks go through the table's cache.
    cached: bool,
}

impl Cursor<'_> {
    /// The version the cursor is on.
    pub fn entry(&self) -> Option<&Entry> {
        self.pos.map(|pos| &self.entries[pos])
    }

    fn read(&self, block: usize) -> Result<Block> {
        self.table.read_data(block, self.cached)
    }

    /// Puts the cursor in segment `segment` of `block`, whose data is `data`,
    /// on its first or last version.
    fn place(&mut self, block: usize, data: Block, segment: usize, at_end: bool) -> Result<()> {
        self.pos = None;
        let entries = data
            .segment(segment)
            .ok_or_else(|| corrupt("malformed data block"))?;
        let first = segment == 0;
        let last = segment + 1 == data.segments();
        self.table.check_edges(block, first, last, &entries)?;
        self.pos = Some(if at_end { entries.len() - 1 } else { 0 });
        self.entries = entries;
        self.block = block;
        self.segment = segment;
        self.data = Some(data);
        Ok(())
    }

    /// To the first version.
    pub fn seek_to_first(&mut self) -> Result<()> {
        self.pos = None;
        if self.table.index.is_empty() {
            return Ok(());
        }
        let data = self.read(0)?;
        self.place(0, data, 0, false)
    }

    /// To the last version.
    pub fn seek_to_last(&mut self) -> Result<()> {
        self.pos = None;
        let Some(last) = self.table.index.len().checked_sub(1) else {
            return Ok(());
        };
        let data = self.read(last)?;
        let segment = data
            .segments()
            .checked_sub(1)
            .ok_or_else(|| corrupt("malformed data block"))?;
        self.place(last, data, segment, true)
    }

    /// To the first version at or after (`key`, `seq`) in table order.
    pub fn seek(&mut self, key: &[u8], seq: SeqNo) -> Result<()> {
        self.pos = None;
        let Some(block) = self.table.block_for(key, seq) else {
            return Ok(());
        };
        let data = self.read(block)?;
        let segment = data
            .segment_for(key, seq)
            .ok_or_else(|| corrupt("malformed data block"))?;
        let count = data.segments();
        self.place(block, data.clone(), segment, false)?;
        let at = self
            .entries
            .partition_point(|entry| entry.cmp_version(key, seq) == Ordering::Less);
        if at < self.entries.len() {
            self.pos = Some(at);
        } else if segment + 1 < count {
            // The target starts the next segment: its restart point is at
            // or after the target.
            self.place(block, data, segment + 1, false)?;
        } else {
            // The index says this block ends at or after the target.
            self.pos = Some(self.entries.len() - 1);
        }
        Ok(())
    }

    /// To the last version at or before (`key`, `seq`) in table order.
    pub fn seek_for_prev(&mut self, key: &[u8], seq: SeqNo) -> Result<()> {
        self.seek(key, seq)?;
        match self.entry() {
            Some(entry) if entry.cmp_version(key, seq) == Ordering::Equal => Ok(()),
            Some(_) => self.move_prev(),
            None => self.seek_to_last(),
        }
    }

    /// To the next version, or past the end.
    pub fn move_next(&mut self) -> Result<()> {
        let Some(pos) = self.pos else {
            return Ok(());
        };
        if pos + 1 < self.entries.len() {
            self.pos = Some(pos + 1);
            return Ok(());
        }
        self.pos = None;
        let Some(data) = self.data.clone() else {
            return Ok(());
        };
        if self.segment + 1 < data.segments() {
            return self.place(self.block, data, self.segment + 1, false);
        }
        if self.block + 1 < self.table.index.len() {
            let next = self.read(self.block + 1)?;
            return self.place(self.block + 1, next, 0, false);
        }
        Ok(())
    }

    /// To the previous version, or past the start.
    pub fn move_prev(&mut self) -> Result<()> {
        let Some(pos) = self.pos else {
            return Ok(());
        };
        if pos > 0 {
            self.pos = Some(pos - 1);
            return Ok(());
        }
        self.pos = None;
        let Some(data) = self.data.clone() else {
            return Ok(());
        };
        if self.segment > 0 {
            return self.place(self.block, data, self.segment - 1, true);
        }
        if self.block > 0 {
            let previous = self.read(self.block - 1)?;
            let last = previous
                .segments()
                .checked_sub(1)
                .ok_or_else(|| corrupt("malformed data block"))?;
            return self.place(self.block - 1, previous, last, true);
        }
        Ok(())
    }
}
