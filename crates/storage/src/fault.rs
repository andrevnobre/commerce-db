//! Faults that tests inject at chosen steps of the storage layer's I/O.
//!
//! Each step that can fail in a way worth testing calls [`inject`] with its
//! [`Point`]. Outside tests, [`inject`] does nothing and compiles to nothing.
//! In a test, [`arm`] makes the next call at one point fail, once, on the
//! test's own thread, so tests running in parallel do not see each other's
//! faults.
//!
//! An injected error is not a crash: what was written before it stays
//! written. Tests that need a crash cut the log's files instead.

use std::io;

/// A step at which a fault can be injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Point {
    /// Writing a record to the active segment. Half the record is written
    /// before the error.
    WalWrite,
    /// Syncing the active segment after a write.
    WalSync,
    /// Writing a new segment's header. Half of it is written before the
    /// error.
    SegmentHeader,
    /// Writing a record to a compacted file.
    CompactWrite,
    /// Syncing a compacted file before its rename.
    CompactSync,
    /// Renaming a compacted file to its real name: the commit point.
    CompactRename,
    /// Syncing the directory after that rename. The rename has happened.
    CompactDirSync,
    /// Pointing the index at a committed compacted file.
    CompactSwap,
    /// Retiring the files a committed compacted file covers.
    CompactRetire,
    /// Removing a file of the log, after the first one of a removal.
    RemoveFile,
    /// Writing a flushed memtable's table file. Half the table is written
    /// before the error.
    FlushWrite,
    /// Writing the new manifest under its temporary name. Half of it is
    /// written before the error.
    ManifestWrite,
    /// Syncing the new manifest before its rename.
    ManifestSync,
    /// Writing a compaction's output tables. What was written before it
    /// stays.
    LevelWrite,
    /// Removing a compaction's input tables, after its commit.
    LevelRemove,
}

#[cfg(test)]
thread_local! {
    static ARMED: std::cell::Cell<Option<Point>> = const { std::cell::Cell::new(None) };
}

/// Makes the next [`inject`] at `point` on this thread fail.
#[cfg(test)]
pub(crate) fn arm(point: Point) {
    ARMED.with(|armed| armed.set(Some(point)));
}

/// Whether a fault armed on this thread has not been hit yet, which clears
/// it.
#[cfg(test)]
pub(crate) fn disarm() -> bool {
    ARMED.with(|armed| armed.take()).is_some()
}

/// Fails if a test armed a fault at `point`.
#[inline]
pub(crate) fn inject(point: Point) -> io::Result<()> {
    #[cfg(test)]
    if ARMED.with(|armed| armed.get()) == Some(point) {
        ARMED.with(|armed| armed.set(None));
        return Err(io::Error::other(format!("fault injected at {point:?}")));
    }
    let _ = point;
    Ok(())
}

/// Writes `buf` to `out`, or, with a fault armed at `point`, half of it and
/// then fails: the torn write a full disk or a crash can leave.
pub(crate) fn write_all(point: Point, out: &mut impl io::Write, buf: &[u8]) -> io::Result<()> {
    match inject(point) {
        Ok(()) => out.write_all(buf),
        Err(error) => {
            out.write_all(&buf[..buf.len() / 2])?;
            Err(error)
        }
    }
}
