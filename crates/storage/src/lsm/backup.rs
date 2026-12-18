//! Backups: a copy of the storage as it was at one moment, made while the
//! storage keeps running.
//!
//! The moment is taken under three locks, always in this order:
//!
//! 1. the writer lock: no batch is appended, and no memtable is frozen, so
//!    the log's active segment stops growing and no batch is half logged;
//! 2. the flush lock: no flush runs, so no log segment is removed;
//! 3. the manifest lock: no flush or compaction commits, so the set of live
//!    tables is the one the copy names.
//!
//! Compaction removes table files only after committing their replacement,
//! and the manifest lock makes that commit wait, so every table the copy
//! names still exists while the copy links it. Nothing takes these locks in
//! another order: a flush holds the flush lock and never asks for the writer
//! lock, and a write that waits for a flush holds the writer lock only while
//! it waits for memory to free up.
//!
//! The copy is complete once its `MANIFEST` is written, the last file. A
//! directory without one is an unfinished backup. Today `open` does not
//! refuse it: it starts an empty storage and would replay the log without
//! the tables. Refusing it is part of the restore work (#168), so until then
//! nothing may open a backup directory except through that restore.

use crate::lsm::manifest::Manifest;
use crate::vfs::Dir;
use crate::{Result, SeqNo};

use super::{LsmStorage, poisoned};

impl LsmStorage {
    /// Copies the storage into `dest`, which must not exist, as it is at one
    /// moment: opening `dest` gives every write that returned before this call
    /// and none that began after it.
    ///
    /// Returns the last sequence number the copy holds. Tables are hard-linked
    /// and so cost no space; the log is copied up to the checkpoint. The copy
    /// lives on the same file system as the storage, so it does not protect
    /// against losing that disk.
    pub fn backup_to(&self, dest: &Dir) -> Result<SeqNo> {
        let shared = &self.shared;
        let writer = shared.writer.lock().map_err(poisoned)?;
        let _flushing = shared.flushing.lock().map_err(poisoned)?;
        let manifest = shared.manifest.lock().map_err(poisoned)?;
        shared.check()?;

        let seq = writer.wal.last_seq();
        dest.fs().create_dir(dest.path())?;
        for table in &manifest.tables {
            let name = Manifest::table_name(table.number);
            dest.fs()
                .hard_link(&shared.dir.join(&name), &dest.join(&name))?;
        }
        writer.wal.backup_into(&dest.child("wal"))?;
        dest.sync()?;

        // Last, and only once everything it names is written and synced: a
        // directory with a MANIFEST is a finished copy.
        manifest.commit(dest)?;
        dest.sync()?;
        Ok(seq)
    }
}
