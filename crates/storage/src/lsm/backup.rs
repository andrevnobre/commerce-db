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
//! directory without one is an unfinished backup. Opening it is refused (see
//! `open_checked`), and so is restoring it.
//!
//! Scheduled backups run on a thread of their own, one at a time, so a backup
//! never overlaps the one before it. A tick that passes while a backup is
//! running is counted as skipped, not queued.

use std::fmt;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use crate::lsm::manifest::Manifest;
use crate::vfs::Dir;
use crate::{Result, SeqNo};

use super::{LsmStorage, Shared, Writer, poisoned};

/// What runs after each tick of a backup schedule, with the directory that
/// holds the backups. An error is recorded in `BackupStats::last_error`.
pub type AfterTick = Arc<dyn Fn(&Dir) -> std::result::Result<(), String> + Send + Sync>;

/// Where and how often the storage backs itself up.
#[derive(Clone)]
pub struct BackupSchedule {
    /// The directory that holds the backups. Each one is a new directory in
    /// it, named by its last sequence number. It must exist.
    pub into: Dir,
    /// Time from one tick to the next.
    pub every: Duration,
    /// How many finished backups are kept. The older ones are deleted, but
    /// only once a new backup is complete. At least one.
    pub keep: usize,
    /// Runs after every tick, once its backup (if any) and the pruning are
    /// done, including ticks that took no backup. So a failure is retried on
    /// the next tick. The storage does not interpret what it does.
    pub after_tick: Option<AfterTick>,
}

impl fmt::Debug for BackupSchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupSchedule")
            .field("into", &self.into.path())
            .field("every", &self.every)
            .field("keep", &self.keep)
            .field("after_tick", &self.after_tick.as_ref().map(|_| "fn"))
            .finish()
    }
}

/// What the scheduled backups have done so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupStats {
    /// Backups completed.
    pub taken: u64,
    /// Ticks that passed while a backup was still running. They are not
    /// taken later: the next backup happens on the next tick after it.
    pub skipped: u64,
    /// The last sequence number a completed backup holds.
    pub last_seq: Option<SeqNo>,
    /// Backups deleted to keep the newest ones.
    pub pruned: u64,
    /// The error of the most recent attempt, if it failed. Cleared by the
    /// next one that succeeds.
    pub last_error: Option<String>,
}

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
        shared.copy(&writer, &manifest, dest)
    }

    /// Starts taking backups on their own, every [`BackupSchedule::every`],
    /// until the storage is dropped. Ticks that pass while a backup runs are
    /// skipped. A tick at which nothing has been written since the last backup
    /// takes none.
    pub fn schedule_backups(&mut self, schedule: BackupSchedule) -> Result<()> {
        schedule.into.fs().create_dir_all(schedule.into.path())?;
        let shared = self.shared.clone();
        self.threads.push(
            std::thread::Builder::new()
                .name("lsm-backup".into())
                .spawn(move || shared.run_backups(&schedule))?,
        );
        Ok(())
    }

    /// What the scheduled backups have done so far.
    pub fn backups(&self) -> BackupStats {
        self.shared
            .backups
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Shared {
    /// Copies the storage into `dest` under the locks `backup_to` takes.
    fn copy(&self, writer: &Writer, manifest: &Manifest, dest: &Dir) -> Result<SeqNo> {
        let seq = writer.wal.last_seq();
        dest.fs().create_dir(dest.path())?;
        for table in &manifest.tables {
            let name = Manifest::table_name(table.number);
            dest.fs()
                .hard_link(&self.dir.join(&name), &dest.join(&name))?;
        }
        writer.wal.backup_into(&dest.child("wal"))?;
        dest.sync()?;

        // Last, and only once everything it names is written and synced: a
        // directory with a MANIFEST is a finished copy.
        manifest.commit(dest)?;
        dest.sync()?;
        Ok(seq)
    }

    /// The loop of the backup thread: waits for each tick, takes a backup
    /// unless nothing changed since the last one, and returns when the storage
    /// closes.
    fn run_backups(&self, schedule: &BackupSchedule) {
        let mut tick = Instant::now() + schedule.every;
        loop {
            {
                let mut closing = self.signal();
                loop {
                    if *closing {
                        return;
                    }
                    let now = Instant::now();
                    if now >= tick {
                        break;
                    }
                    closing = self
                        .wake
                        .wait_timeout(closing, tick - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
            let outcome = self.take_scheduled(&schedule.into);
            let taken = matches!(outcome, Ok(Some(_)));
            let mut ok = outcome.is_ok();
            self.record(outcome);
            if taken {
                // Only after the new backup is complete, and without the
                // locks: deleting files should not hold up writers.
                let pruned = prune(&schedule.into, schedule.keep.max(1));
                ok &= self.record_pruned(pruned);
            }
            if let Some(after) = &schedule.after_tick {
                let shipped = after(&schedule.into);
                self.record_after_tick(ok, shipped);
            }
            let (next, skipped) = next_tick(tick, schedule.every, Instant::now());
            self.backups
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .skipped += skipped;
            tick = next;
        }
    }

    /// Takes one backup into `parent`, named by its sequence number, unless
    /// that directory already exists (nothing has been written since).
    fn take_scheduled(&self, parent: &Dir) -> Result<Option<SeqNo>> {
        let writer = self.writer.lock().map_err(poisoned)?;
        let _flushing = self.flushing.lock().map_err(poisoned)?;
        let manifest = self.manifest.lock().map_err(poisoned)?;
        self.check()?;
        let name = format!("backup-{:020}", writer.wal.last_seq().get());
        if parent.fs().list(parent.path())?.contains(&name) {
            return Ok(None);
        }
        self.copy(&writer, &manifest, &parent.child(&name))
            .map(Some)
    }

    /// Records the prune of a tick, and says whether it succeeded.
    fn record_pruned(&self, outcome: Result<u64>) -> bool {
        let mut stats = self.backups.lock().unwrap_or_else(PoisonError::into_inner);
        match outcome {
            Ok(count) => {
                stats.pruned += count;
                true
            }
            Err(error) => {
                stats.last_error = Some(error.to_string());
                false
            }
        }
    }

    /// Records the `after_tick` of a tick. `last_error` holds the most recent
    /// failure: a failed hook sets it, and a successful one clears it only if
    /// the backup and the prune of the same tick did not fail.
    fn record_after_tick(&self, ok: bool, shipped: std::result::Result<(), String>) {
        let mut stats = self.backups.lock().unwrap_or_else(PoisonError::into_inner);
        match shipped {
            Err(error) => stats.last_error = Some(error),
            Ok(()) if ok => stats.last_error = None,
            Ok(()) => {}
        }
    }

    fn record(&self, outcome: Result<Option<SeqNo>>) {
        let mut stats = self.backups.lock().unwrap_or_else(PoisonError::into_inner);
        match outcome {
            Ok(Some(seq)) => {
                stats.taken += 1;
                stats.last_seq = Some(seq);
                stats.last_error = None;
            }
            Ok(None) => {}
            Err(error) => stats.last_error = Some(error.to_string()),
        }
    }
}

/// Deletes the backups in `root` beyond the newest `keep` finished ones, and
/// the unfinished ones older than the newest finished one. An unfinished one
/// newer than every finished one is left: it may be a copy in progress.
///
/// Returns how many backups were deleted.
pub(super) fn prune(root: &Dir, keep: usize) -> Result<u64> {
    let mut names: Vec<String> = root
        .fs()
        .list(root.path())?
        .into_iter()
        .filter(|name| name.starts_with("backup-"))
        .collect();
    // Names are zero-padded sequence numbers, so they sort oldest first.
    names.sort();

    let mut kept = 0;
    let mut seen_finished = false;
    let mut doomed = Vec::new();
    for name in names.iter().rev() {
        let dir = root.child(name);
        let finished = Manifest::load(&dir)?.is_some();
        if finished {
            seen_finished = true;
            if kept < keep {
                kept += 1;
            } else {
                doomed.push(dir);
            }
        } else if seen_finished {
            doomed.push(dir);
        }
    }
    for dir in &doomed {
        remove_backup(dir)?;
    }
    if !doomed.is_empty() {
        root.sync()?;
    }
    Ok(doomed.len() as u64)
}

/// Deletes one backup. Its manifest goes first, so that a deletion
/// interrupted part-way leaves an unfinished copy, never a finished one with
/// files missing.
fn remove_backup(dir: &Dir) -> Result<()> {
    let names = dir.fs().list(dir.path())?;
    if names.iter().any(|name| name == "MANIFEST") {
        dir.fs().remove_file(&dir.join("MANIFEST"))?;
        // Durable before anything else goes: removals are not ordered on
        // disk unless synced, so without this a crash could keep a table's
        // removal and lose the manifest's, leaving a finished-looking copy
        // with a table missing.
        dir.sync()?;
    }
    for name in names
        .iter()
        .filter(|name| *name != "MANIFEST" && *name != "wal")
    {
        dir.fs().remove_file(&dir.join(name))?;
    }
    if names.iter().any(|name| name == "wal") {
        let wal = dir.child("wal");
        for name in wal.fs().list(wal.path())? {
            wal.fs().remove_file(&wal.join(&name))?;
        }
        wal.fs().remove_dir(wal.path())?;
    }
    dir.fs().remove_dir(dir.path())?;
    Ok(())
}

/// The tick after `tick` that has not yet passed at `now`, and how many ticks
/// passed in between. `tick` is the one a backup was started for.
fn next_tick(tick: Instant, every: Duration, now: Instant) -> (Instant, u64) {
    let mut next = tick + every;
    let mut skipped = 0;
    while next <= now {
        next += every;
        skipped += 1;
    }
    (next, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_finished_backups_and_a_copy_in_progress() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("backups");
        let storage = crate::LsmStorage::open(tmp.path().join("db")).unwrap();
        use crate::Storage as _;
        let root_dir = Dir::real(&root);
        root_dir.fs().create_dir_all(root_dir.path()).unwrap();
        for i in 0..5 {
            let mut batch = crate::WriteBatch::new();
            batch.put(format!("k{i}"), "x").unwrap();
            storage.write(batch).unwrap();
            let seq = storage.backup_to(&root_dir.child(&format!("backup-{:020}", i + 1)));
            seq.unwrap();
        }
        // An unfinished copy older than every finished one, and one newer:
        // the first is a failed leftover, the second may be in progress.
        root_dir
            .child("backup-00000000000000000000")
            .fs()
            .create_dir(&root.join("backup-00000000000000000000"))
            .unwrap();
        root_dir
            .child("backup-99999999999999999999")
            .fs()
            .create_dir(&root.join("backup-99999999999999999999"))
            .unwrap();

        let removed = prune(&root_dir, 2).unwrap();
        assert_eq!(removed, 4, "three finished backups and the old leftover");
        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "backup-00000000000000000004",
                "backup-00000000000000000005",
                "backup-99999999999999999999",
            ]
        );
        for name in &names[..2] {
            crate::LsmStorage::open(root.join(name)).unwrap();
        }
    }

    #[test]
    fn ticks_that_passed_during_a_backup_are_counted_not_queued() {
        let every = Duration::from_secs(10);
        let tick = Instant::now();
        // The backup finished 25 seconds after its tick: the ticks at 10 and
        // 20 passed while it ran, and the next one is at 30.
        let (next, skipped) = next_tick(tick, every, tick + Duration::from_secs(25));
        assert_eq!(next, tick + Duration::from_secs(30));
        assert_eq!(skipped, 2);
        // A backup that finished before the next tick skips nothing.
        let (next, skipped) = next_tick(tick, every, tick + Duration::from_secs(5));
        assert_eq!(next, tick + Duration::from_secs(10));
        assert_eq!(skipped, 0);
    }
}
