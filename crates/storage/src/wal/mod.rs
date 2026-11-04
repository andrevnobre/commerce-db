//! The write-ahead log: every batch, durable before it is acknowledged.
//!
//! The log is a directory of segment files, each holding consecutive
//! batches, one record per batch. Records are only ever appended; once a
//! segment reaches its size limit it is closed and never changes again, and
//! the next batch starts a new one.
//!
//! ```text
//! dir/
//!   LOCK                        held while the log is open
//!   00000000000000000001.wal    closed
//!   00000000000000018434.wal    active: named after its first sequence number
//! ```
//!
//! Each segment starts with a 16-byte header — the magic `CDBWAL\0\0`, a
//! little-endian `u16` format version and 6 reserved bytes — followed by
//! records, whose layout is documented in `record.rs`. Opening the log
//! replays it and repairs a write torn by a crash; `recovery.rs` explains how
//! a torn write is told apart from corruption. The reasoning behind each
//! choice is in `docs/design.md` §13.

mod crc32c;
mod record;
mod recovery;
mod segment;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::{Error, Op, Result, SeqNo, WriteBatch};

/// Size at which the active segment is closed and a new one started. A
/// segment exceeds it only when a single record is larger.
pub const SEGMENT_SIZE: u64 = 64 * 1024 * 1024;

/// Where a record starts in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    /// The segment, named by its first sequence number.
    pub segment: SeqNo,
    /// Byte offset of the record inside the segment.
    pub offset: u64,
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
    dir: PathBuf,
    segment_size: u64,
    /// Held for the lock on it, which the operating system releases when the
    /// file is closed or the process dies.
    _lock: File,
    active: File,
    active_first: SeqNo,
    active_len: u64,
    last_seq: SeqNo,
    /// Reused across appends to encode records.
    buf: Vec<u8>,
    /// Set once durability can no longer be guaranteed.
    failed: Option<String>,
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
        Wal::open_with(dir.as_ref(), SEGMENT_SIZE, apply)
    }

    pub(crate) fn open_with(
        dir: &Path,
        segment_size: u64,
        mut apply: impl FnMut(RecoveredBatch) -> Result<()>,
    ) -> Result<Wal> {
        fs::create_dir_all(dir)?;
        let lock = lock(dir)?;
        let recovered = recovery::recover(dir, &mut apply)?;
        let (active, active_first, active_len) = match recovered.active {
            Some((first, len)) => {
                let path = dir.join(segment::file_name(first));
                (OpenOptions::new().append(true).open(path)?, first, len)
            }
            None => {
                let first = recovered.last_seq.next();
                let file = segment::create(dir, first)?;
                (file, first, segment::HEADER_LEN as u64)
            }
        };
        Ok(Wal {
            dir: dir.to_path_buf(),
            segment_size,
            _lock: lock,
            active,
            active_first,
            active_len,
            last_seq: recovered.last_seq,
            buf: Vec::new(),
            failed: None,
        })
    }

    /// The sequence number of the latest batch in the log, or
    /// [`SeqNo::ZERO`] if it is empty.
    pub fn last_seq(&self) -> SeqNo {
        self.last_seq
    }

    /// Appends `batch` with the next sequence number and returns once it is
    /// durable.
    ///
    /// An empty batch is [`Error::InvalidInput`]. A failed write, such as a
    /// full disk, is undone and reported as [`Error::Io`], and can be
    /// retried. A failed sync is [`Error::Failed`], and so is every append
    /// after it: the log must be reopened.
    pub fn append(&mut self, batch: &WriteBatch) -> Result<(SeqNo, Position)> {
        if let Some(reason) = &self.failed {
            return Err(Error::Failed(reason.clone()));
        }
        if batch.is_empty() {
            return Err(Error::InvalidInput("cannot log an empty batch".into()));
        }

        let seq = self.last_seq.next();
        record::encode(seq, batch, &mut self.buf);
        let len = self.buf.len() as u64;
        let has_records = self.active_len > segment::HEADER_LEN as u64;
        if has_records && self.active_len + len > self.segment_size {
            self.roll(seq)?;
        }

        let offset = self.active_len;
        if let Err(error) = self.active.write_all(&self.buf) {
            return Err(self.undo_write(error));
        }
        if let Err(error) = self.active.sync_data() {
            return Err(self.fail(format!("sync failed: {error}")));
        }
        self.active_len += len;
        self.last_seq = seq;
        Ok((
            seq,
            Position {
                segment: self.active_first,
                offset,
            },
        ))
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
            .and_then(|()| self.active.sync_data());
        match undone {
            Ok(()) => Error::Io(error),
            Err(undo) => self.fail(format!(
                "write failed ({error}) and could not be undone: {undo}"
            )),
        }
    }

    fn fail(&mut self, reason: String) -> Error {
        self.failed = Some(reason.clone());
        Error::Failed(reason)
    }
}

/// Takes the directory's lock, so that two processes never append to the
/// same log.
fn lock(dir: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("LOCK"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Io(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("{} is already open elsewhere", dir.display()),
        ))),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
