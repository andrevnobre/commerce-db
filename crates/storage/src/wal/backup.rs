//! Copying the log for a backup.
//!
//! A closed segment never changes, so it is hard-linked: the copy costs no
//! bytes and no time, whatever its size. The active segment is still
//! growing, so only the prefix that existed at the checkpoint is copied. A
//! later append to the original cannot reach the copy, and the copy replays
//! exactly the batches written before the checkpoint.
//!
//! The caller must hold the writer lock. No append can then run, so the
//! active segment's length and the segment list stay as they were at the
//! checkpoint.

use std::path::Path;

use crate::Result;
use crate::vfs::Dir;
use crate::wal::{SegmentId, Wal, segment};

impl Wal {
    /// Copies the log into `dest`, which must not exist yet, so that opening
    /// it replays every batch written before this call and no later one.
    ///
    /// `dest` is created, and is synced with its files before this returns.
    pub(crate) fn backup_into(&self, dest: &Dir) -> Result<()> {
        self.check()?;
        dest.fs().create_dir(dest.path())?;
        for (id, path) in segment::list(&self.dir)? {
            let name = path.file_name().expect("a listed segment has a file name");
            let copy = dest.join(&name.to_string_lossy());
            match id {
                SegmentId::Log(first) if first == self.active_first => {
                    self.copy_active_prefix(dest, &copy)?;
                }
                _ => dest.fs().hard_link(&path, &copy)?,
            }
        }
        dest.sync()?;
        Ok(())
    }

    /// Copies the first `active_len` bytes of the active segment into `copy`,
    /// which is created new.
    fn copy_active_prefix(&self, dest: &Dir, copy: &Path) -> Result<()> {
        let mut bytes =
            vec![0; usize::try_from(self.active_len).expect("a segment fits in memory")];
        self.active.read_exact_at(&mut bytes, 0)?;
        let file = dest.fs().create_new(copy)?;
        file.append(&bytes)?;
        file.sync()?;
        Ok(())
    }
}
