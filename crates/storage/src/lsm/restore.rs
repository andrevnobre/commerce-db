//! Restoring a backup into a new directory.
//!
//! The backup stays untouched: every file is copied, not linked, so the
//! restored storage can change its files (compaction removes tables, the log
//! grows) without touching the backup's.
//!
//! A restore is a directory that is written, then opened once so that its
//! owner can finish it (the catalog gives it a new version secret), and only
//! then is its marker removed. Until then the marker makes every ordinary
//! open refuse the directory, so nothing serves a restore that did not
//! finish: a crash in the middle leaves a directory to delete, not one that
//! answers with the original's versions.

use crate::lsm::LsmOptions;
use crate::lsm::manifest::Manifest;
use crate::vfs::Dir;
use crate::{Error, LsmStorage, Result};

/// The file that marks a restore in progress.
pub(super) const MARKER: &str = "RESTORING";

/// How much of a file is copied at a time.
const CHUNK: u64 = 1 << 20;

impl LsmStorage {
    /// Restores the backup in `from` into `to`, which must not exist, then
    /// hands the restored storage to `finish`, which returns once it is done
    /// with it.
    ///
    /// `finish` is where a caller finishes the restore, for example by
    /// replacing the version secret. Only when it has returned is the
    /// restored directory allowed to open normally.
    ///
    /// If this fails, `to` is left behind and must be deleted before a new
    /// restore can use its path.
    pub fn restore_into<T, E>(
        from: &Dir,
        to: &Dir,
        finish: impl FnOnce(LsmStorage) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<Error>,
    {
        if Manifest::load(from)?.is_none() {
            return Err(Error::InvalidInput(format!(
                "{} is not a finished backup: it has no MANIFEST",
                from.path().display()
            ))
            .into());
        }
        to.fs().create_dir(to.path()).map_err(Error::Io)?;
        to.fs().create_new(&to.join(MARKER)).map_err(Error::Io)?;
        to.sync().map_err(Error::Io)?;

        copy_dir(from, to)?;
        to.sync().map_err(Error::Io)?;

        let storage = LsmStorage::open_checked(to, LsmOptions::default(), true)?;
        let value = finish(storage)?;

        to.fs().remove_file(&to.join(MARKER)).map_err(Error::Io)?;
        to.sync().map_err(Error::Io)?;
        Ok(value)
    }
}

/// Copies the files of a storage directory, and of its log: a `LOCK` is the
/// copy's own, so it is not copied.
fn copy_dir(from: &Dir, to: &Dir) -> Result<()> {
    for name in from.fs().list(from.path())? {
        if name == "LOCK" || name == "wal" {
            continue;
        }
        copy_file(from, to, &name)?;
    }
    let wal = to.child("wal");
    wal.fs().create_dir(wal.path())?;
    let from_wal = from.child("wal");
    for name in from_wal.fs().list(from_wal.path())? {
        if name != "LOCK" {
            copy_file(&from_wal, &wal, &name)?;
        }
    }
    wal.sync()?;
    Ok(())
}

/// Copies one file, in chunks, and syncs the copy.
fn copy_file(from: &Dir, to: &Dir, name: &str) -> Result<()> {
    let source = from.fs().open(&from.join(name))?;
    let len = source.len()?;
    let copy = to.fs().create_new(&to.join(name))?;
    let mut buf = vec![0u8; CHUNK.min(len).max(1) as usize];
    let mut offset = 0;
    while offset < len {
        let n = CHUNK.min(len - offset) as usize;
        source.read_exact_at(&mut buf[..n], offset)?;
        copy.append(&buf[..n])?;
        offset += n as u64;
    }
    copy.sync()?;
    Ok(())
}
