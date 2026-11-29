//! Writing a compacted file: the live records of a prefix of the log.
//!
//! The file is written under a temporary name, synced, and then renamed to
//! its real name. The rename is the commit point: before it, recovery
//! deletes the temporary file and the log is as it was; after it, recovery
//! uses the compacted file and deletes the segments it covers. Deciding what
//! is live, and swapping the index over, is the caller's job
//! (`docs/design.md` §13).

use std::fs::{self, File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use super::Position;
use super::record;
use super::segment::{self, SegmentId};
use crate::fault::{self, Point};
use crate::{Op, Result, SeqNo};

/// A compacted file being written. Dropping it before
/// [`commit`](CompactedWriter::commit) removes what was written.
#[derive(Debug)]
pub struct CompactedWriter {
    dir: PathBuf,
    id: SegmentId,
    temporary: PathBuf,
    file: Option<BufWriter<File>>,
    len: u64,
    buf: Vec<u8>,
}

impl CompactedWriter {
    /// Starts the compacted file that will cover the log up to and including
    /// `through`.
    pub fn create(dir: &Path, through: SeqNo) -> Result<CompactedWriter> {
        let id = SegmentId::Compacted(through);
        let temporary = dir.join(segment::temporary_name(id));
        // A temporary file left by an earlier attempt that failed is
        // replaced.
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        let mut writer = CompactedWriter {
            dir: dir.to_path_buf(),
            id,
            temporary,
            file: Some(BufWriter::new(file)),
            len: 0,
            buf: Vec::new(),
        };
        let header = segment::header(id);
        writer.write(&header)?;
        Ok(writer)
    }

    /// The file this writer produces.
    pub fn id(&self) -> SegmentId {
        self.id
    }

    /// Appends a record for batch `seq` holding `ops`, which must not be
    /// empty, and returns where it starts. Batches must be appended in
    /// increasing sequence order, all at or before what the file covers.
    pub fn append(&mut self, seq: SeqNo, ops: &[Op]) -> Result<Position> {
        debug_assert!(matches!(self.id, SegmentId::Compacted(through) if seq <= through));
        let mut buf = std::mem::take(&mut self.buf);
        record::encode(seq, ops, &mut buf);
        let position = Position {
            segment: self.id,
            offset: self.len,
        };
        let written = self.write(&buf);
        self.buf = buf;
        written.map(|()| position)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let file = self.file.as_mut().expect("written only before commit");
        fault::write_all(Point::CompactWrite, file, bytes)?;
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Makes the file part of the log: syncs it, renames it to its real
    /// name and syncs the directory. Returns a handle to read it through.
    ///
    /// On error the file may or may not have taken effect, but the log is
    /// whole either way: the segments it would replace are still there, and
    /// recovery knows which to use.
    pub fn commit(mut self) -> Result<File> {
        let file = self.file.take().expect("committed once");
        let file = file.into_inner().map_err(|error| error.into_error())?;
        fault::inject(Point::CompactSync)?;
        file.sync_data()?;
        drop(file);
        let path = self.dir.join(segment::file_name(self.id));
        fault::inject(Point::CompactRename)?;
        fs::rename(&self.temporary, &path)?;
        fault::inject(Point::CompactDirSync)?;
        segment::sync_dir(&self.dir)?;
        Ok(File::open(path)?)
    }
}

impl Drop for CompactedWriter {
    fn drop(&mut self) {
        if self.file.is_some() {
            // Never committed. Recovery would remove it too, so a failure
            // here costs only disk space until the next open.
            self.file = None;
            let _ = fs::remove_file(&self.temporary);
        }
    }
}
