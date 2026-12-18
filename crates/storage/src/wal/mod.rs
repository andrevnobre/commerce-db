//! The write-ahead log: every batch, durable before it is acknowledged.
//!
//! The log is a directory of segment files, each holding consecutive
//! batches, one record per batch. Records are only ever appended; once a
//! segment reaches its size limit it is closed and never changes again, and
//! the next batch starts a new one.
//!
//! A log rewrite replaces a prefix of closed segments with one compacted
//! file, which keeps only the records still live. It is written beside the
//! log and takes effect when renamed (`compaction.rs`).
//!
//! ```text
//! dir/
//!   LOCK                                  held while the log is open
//!   compacted-00000000000000018433.wal    live records of batches 1 to 18433
//!   00000000000000018434.wal              closed
//!   00000000000000036870.wal              active: named after its first sequence number
//! ```
//!
//! Each segment starts with a 16-byte header — the magic `CDBWAL\0\0`, a
//! little-endian `u16` format version and 6 reserved bytes — followed by
//! records, whose layout is documented in `record.rs`. A compacted file's
//! header has the magic `CDBCMP\0\0` and adds, as a `u64`, the last
//! sequence number it covers. Opening the log replays it and repairs a write
//! torn by a crash; `recovery.rs` explains how a torn write is told apart
//! from corruption, and what an interrupted rewrite leaves behind. The
//! reasoning behind each choice is in `docs/design.md` §13.

mod backup;
mod compaction;
pub(crate) mod crc32c;
mod record;
mod recovery;
mod segment;

pub use compaction::CompactedWriter;
#[cfg(test)]
pub(crate) use segment::HEADER_LEN as SEGMENT_HEADER_LEN;
pub use segment::SegmentId;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;

use crate::fault::{self, Point};
use crate::vfs::{Appender, Dir, File, Lock};
use crate::{Error, Op, Result, SeqNo, WriteBatch};

/// Size at which the active segment is closed and a new one started. A
/// segment exceeds it only when a single record is larger.
pub const SEGMENT_SIZE: u64 = 64 * 1024 * 1024;

/// Where a record starts in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    /// The file the record is in.
    pub segment: SegmentId,
    /// Byte offset of the record inside the file.
    pub offset: u64,
}

/// Where one value is stored in the log: its checksum, then its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueLocation {
    /// The file the value is in.
    pub segment: SegmentId,
    /// Byte offset of the value's checksum inside the file. The value
    /// follows it.
    pub offset: u64,
    /// Length of the value in bytes.
    pub len: u32,
}

/// Where each operation's value is stored, for a batch whose record starts
/// at `position`: `None` for a delete.
pub fn value_locations(position: Position, ops: &[Op]) -> Vec<Option<ValueLocation>> {
    record::value_locations(position, ops)
}

/// Reads the value of `key` stored at `location` in `segment`, checking it
/// against its checksum.
///
/// A mismatch — damaged bytes, or a location that holds another key's value
/// — is [`Error::Corruption`], and so is a location past the end of the
/// segment. Reads go through positioned I/O, so any number of threads can
/// read the same file at once.
pub fn read_value(segment: &dyn File, location: &ValueLocation, key: &[u8]) -> Result<Bytes> {
    let mut buf = vec![0; 4 + location.len as usize];
    segment
        .read_exact_at(&mut buf, location.offset)
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => corrupt_value(location, "lies past the end"),
            _ => Error::Io(error),
        })?;
    let stored = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let value = Bytes::from(buf).slice(4..);
    if record::value_checksum(key, &value) != stored {
        return Err(corrupt_value(location, "fails its checksum"));
    }
    Ok(value)
}

fn corrupt_value(location: &ValueLocation, problem: &str) -> Error {
    Error::Corruption(format!(
        "value at offset {} of {} {problem}",
        location.offset, location.segment
    ))
}

/// The path of the file `id` of the log in `dir`.
pub fn segment_path(dir: &Path, id: SegmentId) -> PathBuf {
    dir.join(segment::file_name(id))
}

/// The files of the log in `dir`, in log order.
pub fn segment_ids(dir: &Dir) -> Result<Vec<SegmentId>> {
    Ok(segment::list(dir)?.into_iter().map(|(id, _)| id).collect())
}

/// Reads back every batch in `id`, which must be a file that no longer
/// changes: a closed segment or a compacted file. Any invalid record is
/// [`Error::Corruption`].
pub fn read_segment(dir: &Dir, id: SegmentId) -> Result<Vec<RecoveredBatch>> {
    recovery::read_strict(dir, &segment_path(dir.path(), id), id)
}

/// Removes the files `ids` from the log in `dir`, durably. Only files that
/// a committed compacted file covers may be removed.
pub fn remove_segments(dir: &Dir, ids: &[SegmentId]) -> Result<()> {
    let paths: Vec<_> = ids.iter().map(|id| segment_path(dir.path(), *id)).collect();
    segment::remove_all(dir, &paths)
}

/// Removes, durably, every segment of the log in `dir` that holds only
/// batches up to `through`: those whose successor starts by `through + 1`.
/// The active segment has no successor, so it is never removed.
pub(crate) fn remove_through(dir: &Dir, through: SeqNo) -> Result<()> {
    let segments: Vec<_> = segment::list(dir)?
        .into_iter()
        .filter_map(|(id, path)| match id {
            SegmentId::Log(first) => Some((first, path)),
            SegmentId::Compacted(_) => None,
        })
        .collect();
    let next = through.next();
    let covered: Vec<_> = segments
        .windows(2)
        .filter(|pair| pair[1].0 <= next)
        .map(|pair| pair[0].1.clone())
        .collect();
    segment::remove_all(dir, &covered)
}

/// A batch read back from the log while opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredBatch {
    /// The batch's sequence number.
    pub seq: SeqNo,
    /// Its operations, in the order they apply.
    pub ops: Vec<Op>,
    /// Where its record starts.
    pub position: Position,
}

/// An open write-ahead log, appending to its active segment.
///
/// Only one `Wal` can have a directory open at a time, across processes.
#[derive(Debug)]
pub struct Wal {
    dir: Dir,
    segment_size: u64,
    /// Released when dropped, or by the operating system when the process
    /// dies.
    _lock: Box<dyn Lock>,
    active: Arc<dyn File>,
    active_first: SeqNo,
    active_len: u64,
    last_seq: SeqNo,
    /// Reused across appends to encode records.
    buf: Vec<u8>,
    /// Set once durability can no longer be guaranteed.
    failed: Option<String>,
    /// Bytes of records appended since the log was opened.
    written: u64,
}

impl Wal {
    /// Opens the log in `dir`, creating it if needed, and replays every
    /// batch in it into `apply`, oldest first.
    ///
    /// A write torn by a crash is discarded and the log repaired. Any other
    /// damage is [`Error::Corruption`], and the log does not open. If another
    /// `Wal` holds the directory, the error is [`Error::Io`] with kind
    /// [`io::ErrorKind::WouldBlock`].
    pub fn open(
        dir: impl AsRef<Path>,
        apply: impl FnMut(RecoveredBatch) -> Result<()>,
    ) -> Result<Wal> {
        Wal::open_in(&Dir::real(dir.as_ref()), apply)
    }

    /// [`open`](Wal::open), in a directory on any file system.
    pub fn open_in(dir: &Dir, apply: impl FnMut(RecoveredBatch) -> Result<()>) -> Result<Wal> {
        Wal::open_with(dir, SEGMENT_SIZE, apply)
    }

    pub(crate) fn open_with(
        dir: &Dir,
        segment_size: u64,
        apply: impl FnMut(RecoveredBatch) -> Result<()>,
    ) -> Result<Wal> {
        Wal::open_after(dir, segment_size, SeqNo::ZERO, apply)
    }

    /// Opens the log of a storage that already keeps every batch up to
    /// `after` somewhere else, as the LSM does in its tables: segments that
    /// hold only those batches are removed unread, and the rest are replayed
    /// into `apply`. With [`SeqNo::ZERO`], this is [`open_in`](Wal::open_in).
    pub(crate) fn open_after(
        dir: &Dir,
        segment_size: u64,
        after: SeqNo,
        mut apply: impl FnMut(RecoveredBatch) -> Result<()>,
    ) -> Result<Wal> {
        dir.fs().create_dir_all(dir.path())?;
        let lock = lock(dir)?;
        let recovered = recovery::recover(dir, after, &mut apply)?;
        let (active, active_first, active_len) = match recovered.active {
            Some((first, len)) => {
                let path = segment_path(dir.path(), SegmentId::Log(first));
                (dir.fs().open(&path)?, first, len)
            }
            None => {
                let first = recovered.last_seq.next();
                let file = segment::create(dir, first)?;
                (file, first, segment::HEADER_LEN as u64)
            }
        };
        Ok(Wal {
            dir: dir.clone(),
            segment_size,
            _lock: lock,
            active,
            active_first,
            active_len,
            last_seq: recovered.last_seq,
            buf: Vec::new(),
            failed: None,
            written: 0,
        })
    }

    /// The sequence number of the latest batch in the log, or
    /// [`SeqNo::ZERO`] if it is empty.
    pub fn last_seq(&self) -> SeqNo {
        self.last_seq
    }

    /// Bytes of records appended since the log was opened.
    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// The first sequence number of the active segment: every segment before
    /// it is closed and never changes again.
    ///
    /// A log that has failed is [`Error::Failed`]: a batch may then be
    /// durable without its caller knowing, so nothing may decide what in the
    /// log is live.
    pub fn active_segment(&self) -> Result<SeqNo> {
        self.check().map(|()| self.active_first)
    }

    /// Fails with [`Error::Failed`] if the log has failed, and must be
    /// reopened before it takes another write.
    pub fn check(&self) -> Result<()> {
        match &self.failed {
            Some(reason) => Err(Error::Failed(reason.clone())),
            None => Ok(()),
        }
    }

    /// Appends `batch` with the next sequence number and returns once it is
    /// durable.
    ///
    /// An empty batch is [`Error::InvalidInput`]. A failed write, such as a
    /// full disk, is undone and reported as [`Error::Io`], and can be
    /// retried. A failed sync is [`Error::Failed`], and so is every append
    /// after it: the log must be reopened.
    pub fn append(&mut self, batch: &WriteBatch) -> Result<(SeqNo, Position)> {
        self.append_group(&[batch])?
            .pop()
            .expect("one result per batch")
    }

    /// Appends each of `batches` with the next sequence numbers, in order,
    /// and syncs once for all of them: group commit. Returns once every
    /// batch written is durable, with a result per batch.
    ///
    /// A batch whose write fails — empty, or a full disk — gets its error
    /// and takes no sequence number; the others still go. A failed sync
    /// fails the whole call with [`Error::Failed`], and every append after
    /// it: none of the group may be taken as durable.
    pub fn append_group(
        &mut self,
        batches: &[&WriteBatch],
    ) -> Result<Vec<Result<(SeqNo, Position)>>> {
        let chained: Vec<_> = batches.iter().map(|&batch| (batch, None)).collect();
        self.append_chained(&chained)
    }

    /// [`append_group`](Wal::append_group), where a batch may name an
    /// earlier one of the group, by index: it is written only if that one
    /// was, and otherwise gets that one's error.
    pub fn append_chained(
        &mut self,
        batches: &[(&WriteBatch, Option<usize>)],
    ) -> Result<Vec<Result<(SeqNo, Position)>>> {
        self.check()?;
        let mut results: Vec<Result<(SeqNo, Position)>> = Vec::with_capacity(batches.len());
        // Bytes written and not yet synced.
        let mut unsynced = false;
        for &(batch, after) in batches {
            if let Some(after) = after {
                assert!(
                    after < results.len(),
                    "a batch is chained to an earlier one"
                );
                if let Err(error) = &results[after] {
                    let error = error.again();
                    results.push(Err(error));
                    continue;
                }
            }
            if batch.is_empty() {
                results.push(Err(Error::InvalidInput("cannot log an empty batch".into())));
                continue;
            }
            let seq = self.last_seq.next();
            record::encode(seq, batch.ops(), &mut self.buf);
            let len = self.buf.len() as u64;
            let has_records = self.active_len > segment::HEADER_LEN as u64;
            if has_records && self.active_len + len > self.segment_size {
                // The segment being closed must hold its records durably
                // first: recovery reads segments in order.
                if unsynced {
                    self.sync()?;
                    unsynced = false;
                }
                self.roll(seq)?;
            }
            let offset = self.active_len;
            let written = fault::write_all(
                Point::WalWrite,
                &mut Appender(self.active.clone()),
                &self.buf,
            );
            if let Err(error) = written {
                let error = self.undo_write(error);
                self.check()?;
                results.push(Err(error));
                continue;
            }
            unsynced = true;
            self.active_len += len;
            self.written += len;
            self.last_seq = seq;
            results.push(Ok((
                seq,
                Position {
                    segment: SegmentId::Log(self.active_first),
                    offset,
                },
            )));
        }
        if unsynced {
            self.sync()?;
        }
        Ok(results)
    }

    /// Syncs the active segment; a failure fails the log.
    fn sync(&mut self) -> Result<()> {
        let synced = fault::inject(Point::WalSync).and_then(|()| self.active.sync());
        if let Err(error) = synced {
            return Err(self.fail(format!("sync failed: {error}")));
        }
        Ok(())
    }

    /// Closes the active segment and starts a new one at `first`. The old
    /// segment is already durable, since every append synced it.
    fn roll(&mut self, first: SeqNo) -> Result<()> {
        match segment::create(&self.dir, first) {
            Ok(file) => {
                self.active = file;
                self.active_first = first;
                self.active_len = segment::HEADER_LEN as u64;
                Ok(())
            }
            Err(Error::Failed(reason)) => Err(self.fail(reason)),
            Err(error) => Err(error),
        }
    }

    /// Cuts off whatever part of a failed write reached the segment, so the
    /// log ends at its last whole record again.
    fn undo_write(&mut self, error: io::Error) -> Error {
        let undone = self
            .active
            .set_len(self.active_len)
            .and_then(|()| self.active.sync());
        match undone {
            Ok(()) => Error::Io(error),
            Err(undo) => self.fail(format!(
                "write failed ({error}) and could not be undone: {undo}"
            )),
        }
    }

    /// Refuses every later append, for a failure after which the log can no
    /// longer be trusted to match what callers have seen.
    pub(crate) fn fail(&mut self, reason: String) -> Error {
        self.failed = Some(reason.clone());
        Error::Failed(reason)
    }
}

/// Takes the directory's lock, so that two processes never append to the
/// same log.
fn lock(dir: &Dir) -> Result<Box<dyn Lock>> {
    dir.fs().lock(&dir.join("LOCK")).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            Error::Io(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("{} is already open elsewhere", dir.path().display()),
            ))
        } else {
            Error::Io(error)
        }
    })
}

#[cfg(test)]
mod tests;
