//! The LSM storage: writes go to the log and a memtable, full memtables are
//! flushed to table files, compaction merges the tables into levels, and
//! reads merge it all.
//!
//! ```text
//! dir/
//!   LOCK                          held while the storage is open
//!   MANIFEST                      the live tables and their levels, and
//!                                 where the log resumes
//!   00000000000000000007.sst      a table
//!   wal/                          the write-ahead log, as in LogStorage
//! ```
//!
//! # Writes
//!
//! A write appends its batch to the log and waits for the sync, holding only
//! the writer lock, then inserts it into the active memtable and publishes
//! its sequence number. When the active memtable has grown past
//! [`LsmOptions::memtable_size`], the next write first freezes it, and a
//! fresh memtable takes the writes. If [`LsmOptions::max_frozen`] memtables
//! are already waiting for a flush, the write waits.
//!
//! # Flushes
//!
//! A background thread writes each frozen memtable, oldest first, to a table
//! in level 0, keeping only the newest version of each key, and syncs it and
//! the directory. The manifest naming the table is the commit point. Only
//! then does the table replace the memtable for new readers, and the log
//! segments that hold nothing newer go. A segment is not started at a
//! freeze: on the reference machine, a sync of a freshly started file took
//! about 3 ms against 1.6 ms once it had grown (#71), so segments keep
//! growing to [`LsmOptions::segment_size`] and may straddle a flush. A crash before the commit leaves a stray
//! table, removed on open, and the log still holds every batch; after it,
//! the log replays only what follows the flushed point.
//!
//! # Compaction
//!
//! A second background thread merges tables down the levels
//! (`compaction.rs`), committing each merge through the manifest the same
//! way, then removing its inputs. Flushes never wait for it. One compaction
//! runs at a time.
//!
//! # Backpressure
//!
//! When flushes and compaction fall behind, writes slow down before reads
//! do: each level 0 table is one more place every read looks. Before it
//! takes the writer lock, a write is admitted against [`Thresholds`] for
//! its [`Priority`] — level 0 tables and the bytes compaction owes. Past
//! the slowdown thresholds it is delayed a little, more the further in;
//! past the stop thresholds it waits for background work, up to
//! [`LsmOptions::stall_timeout`], and then gives up with [`Error::Busy`],
//! having written nothing. Bulk writes have lower thresholds, so they slow
//! down first, and since they wait before taking the writer lock, typed
//! writes never queue behind a stalled import. Reads never wait.
//!
//! # Reads
//!
//! The storage's current sources — the active memtable, the frozen ones and
//! the tables, newest first — form a [`Version`], shared by pointer. A
//! snapshot holds the version it started from and its sequence number, so a
//! flush or a compaction that happens while it reads changes nothing it
//! sees, and the files it reads stay open after they are removed. A `get`
//! asks each source in turn — in level 1 and below, only the one table whose
//! key range holds the key — and stops at the first version at or before
//! the snapshot; a scan merges every source whose range overlaps its own
//! (`merge.rs`).
//!
//! The decisions are in `docs/design.md` §13, *The LSM storage* and
//! *Compaction*.

mod backup;
mod compaction;
mod manifest;
mod memtable;
mod merge;
mod restore;

use std::any::Any;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
#[cfg(test)]
use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;

pub use self::backup::{AfterTick, BackupSchedule, BackupStats};
use self::compaction::Plan;
use self::manifest::{Manifest, TableMeta};
use self::memtable::Memtable;
pub use self::merge::Scan;
use crate::fault::{self, Point};
use crate::pending::Queued;
use crate::table::{BlockCache, CacheStats, Kind, Table, TableInfo, TableOptions, TableWriter};
use crate::vfs::{Dir, File, Lock};
use crate::wal::{self, Wal};
use crate::{
    Direction, Error, KeyRange, Link, Pending, Priority, Result, SeqNo, Snapshot, Storage,
    WriteBatch,
};

/// How an [`LsmStorage`] sizes its memtables, levels, cache and files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LsmOptions {
    /// A memtable is frozen and flushed once it holds about this many bytes
    /// of keys and values.
    pub memtable_size: usize,
    /// How many frozen memtables may wait for a flush before writes wait.
    pub max_frozen: usize,
    /// Level 0 is compacted once it holds this many tables.
    pub l0_trigger: usize,
    /// Level 1 is compacted once its tables hold more than this many bytes.
    pub l1_size: u64,
    /// Each level below 1 may hold this many times more than the one above.
    pub level_ratio: u64,
    /// Levels, level 0 included. The last one is never compacted.
    pub levels: usize,
    /// A compaction starts a new output table once the current one reaches
    /// about this many bytes.
    pub table_size: u64,
    /// Bytes of data blocks kept in memory, already checked. Zero turns the
    /// cache off.
    pub block_cache: usize,
    /// How tables are laid out.
    pub table: TableOptions,
    /// Flush and compact on threads of their own. When `false`, the write
    /// that freezes a memtable flushes it and runs every compaction due
    /// before returning, which makes crash tests deterministic.
    pub background: bool,
    /// Size at which the log starts a new segment.
    pub segment_size: u64,
    /// When typed writes slow down and stop.
    pub normal: Thresholds,
    /// When bulk writes slow down and stop: lower, so they go first.
    pub bulk: Thresholds,
    /// The longest a write is delayed past a slowdown threshold, reached
    /// just before the stop threshold.
    pub max_delay: Duration,
    /// How long a write waits past a stop threshold before it gives up
    /// with [`Error::Busy`].
    pub stall_timeout: Duration,
}

/// When writes of one priority slow down and stop. A write is delayed once
/// any signal reaches its slowdown value, and waits once any reaches its
/// stop value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// Frozen memtables waiting for a flush. A write that has to freeze a
    /// memtable while [`LsmOptions::max_frozen`] are waiting waits for the
    /// flusher holding the writer lock, and every write behind it waits
    /// too; stopping bulk writes earlier, before the lock, keeps typed ones
    /// from queueing behind such a wait.
    pub frozen_stop: usize,
    /// Level 0 tables.
    pub l0_slowdown: usize,
    /// Level 0 tables.
    pub l0_stop: usize,
    /// Bytes compaction owes: what every level holds past its target, and
    /// all of level 0 once it reaches its trigger.
    pub pending_slowdown: u64,
    /// The same.
    pub pending_stop: u64,
}

/// How often writes were held back, since the storage was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StallStats {
    /// Writes delayed past a slowdown threshold.
    pub delayed: u64,
    /// Writes that waited past a stop threshold.
    pub stopped: u64,
    /// Writes that gave up with [`Error::Busy`].
    pub busy: u64,
    /// Time writes spent held back, delayed or waiting.
    pub held: Duration,
}

impl Default for LsmOptions {
    fn default() -> LsmOptions {
        LsmOptions {
            memtable_size: 4 * 1024 * 1024,
            max_frozen: 2,
            l0_trigger: 4,
            l1_size: 10 * 1024 * 1024,
            level_ratio: 10,
            levels: 7,
            table_size: 2 * 1024 * 1024,
            block_cache: 32 * 1024 * 1024,
            table: TableOptions::default(),
            background: true,
            segment_size: wal::SEGMENT_SIZE,
            normal: Thresholds {
                frozen_stop: usize::MAX,
                l0_slowdown: 8,
                l0_stop: 12,
                pending_slowdown: 256 * 1024 * 1024,
                pending_stop: 1024 * 1024 * 1024,
            },
            bulk: Thresholds {
                frozen_stop: 1,
                l0_slowdown: 5,
                l0_stop: 8,
                pending_slowdown: 64 * 1024 * 1024,
                pending_stop: 256 * 1024 * 1024,
            },
            max_delay: Duration::from_millis(20),
            stall_timeout: Duration::from_secs(10),
        }
    }
}

impl LsmOptions {
    fn thresholds(&self, priority: Priority) -> &Thresholds {
        match priority {
            Priority::Normal => &self.normal,
            Priority::Bulk => &self.bulk,
        }
    }
}

/// What an [`LsmStorage`] holds, for reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsmStats {
    /// Memtables, the active one included.
    pub memtables: usize,
    /// Bytes in them, roughly.
    pub memtable_bytes: usize,
    /// Live tables in each level, level 0 first.
    pub tables: Vec<usize>,
    /// Their total size on disk.
    pub table_bytes: u64,
    /// Bytes the open tables keep in memory: indexes and filters.
    pub table_memory: usize,
    /// The block cache.
    pub cache: CacheStats,
    /// Bytes written since the storage was opened, by kind.
    pub written: WrittenBytes,
    /// Bytes compaction owes, as backpressure counts them.
    pub pending_bytes: u64,
    /// Writes held back since the storage was opened.
    pub stalls: StallStats,
}

/// Bytes a storage wrote to disk since it was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WrittenBytes {
    /// Records appended to the log.
    pub log: u64,
    /// Tables written by flushes.
    pub flushed: u64,
    /// Tables written by compactions.
    pub compacted: u64,
}

impl WrittenBytes {
    /// Everything written.
    pub fn total(&self) -> u64 {
        self.log + self.flushed + self.compacted
    }
}

/// Counts bytes written; readable after the storage is closed, so that a
/// flush or compaction finishing as it closes is counted too.
#[derive(Debug, Clone, Default)]
pub struct WrittenCounter(Arc<[AtomicU64; 3]>);

impl WrittenCounter {
    /// The counts so far.
    pub fn get(&self) -> WrittenBytes {
        WrittenBytes {
            log: self.0[0].load(Ordering::Relaxed),
            flushed: self.0[1].load(Ordering::Relaxed),
            compacted: self.0[2].load(Ordering::Relaxed),
        }
    }
}

/// Storage as a log-structured merge tree.
#[derive(Debug)]
pub struct LsmStorage {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    dir: Dir,
    wal_dir: Dir,
    options: LsmOptions,
    _lock: Box<dyn Lock>,
    writer: Mutex<Writer>,
    state: RwLock<State>,
    /// The committed manifest, held only to change it.
    manifest: Mutex<Manifest>,
    /// The next table number to hand out.
    next_file: AtomicU64,
    /// Held for a whole flush, so one runs at a time.
    flushing: Mutex<()>,
    /// Held for a whole compaction, so one runs at a time; holds, per
    /// level, the last key a compaction took from it.
    compacting: Mutex<Vec<Option<Bytes>>>,
    cache: Arc<BlockCache>,
    written: WrittenCounter,
    /// Level 0 tables and bytes compaction owes, as of the last manifest
    /// change: what admission reads.
    l0_tables: AtomicU64,
    pending_bytes: AtomicU64,
    /// Delayed, stopped and busy writes, and nanoseconds held back.
    stalls: [AtomicU64; 4],
    /// Typed writes waiting for the writer lock: bulk writes let them go
    /// first.
    normal_waiting: AtomicU64,
    /// Held by a bulk write from admission until it has the writer lock,
    /// so that at most one bulk write competes for it at a time.
    bulk_gate: Mutex<()>,
    /// Typed writes waiting to be logged, oldest first: the one at the
    /// front logs every one queued with one sync (group commit), and the
    /// others wait on `queued` for their result or their turn to lead.
    queue: Mutex<VecDeque<Arc<Slot>>>,
    queued: Condvar,
    /// Tests pause the compaction thread to make it fall behind.
    #[cfg(test)]
    compaction_paused: std::sync::atomic::AtomicBool,
    /// Live snapshots: how many are open at each sequence number. The
    /// oldest is the horizon below which the memtable prunes.
    snapshots: Registry,
    /// Wakes the background threads when there is work, and writers
    /// waiting for room when a flush ends. Holds whether the storage is
    /// closing.
    signal: Mutex<bool>,
    wake: Condvar,
    /// What the scheduled backups have done, see [`BackupStats`].
    backups: Mutex<BackupStats>,
    /// Why the storage stopped taking writes, after a failed flush or
    /// compaction.
    failed: Mutex<Option<String>>,
}

type Registry = Arc<Mutex<BTreeMap<SeqNo, usize>>>;

/// A typed write waiting in the group commit queue: its batch until a
/// leader takes it, then its result.
#[derive(Debug)]
struct Slot {
    batch: Mutex<Option<WriteBatch>>,
    result: Mutex<Option<Result<SeqNo>>>,
    /// The earlier write this one is logged only after: see
    /// [`Storage::submit`]. Let go once the leader has looked at it, or
    /// every write would hold the whole chain before it.
    after: Mutex<Option<Arc<Slot>>>,
    /// Once the leader has logged it: `None` if it is durable, its error
    /// if it failed. Kept after the result is taken, for a write chained
    /// to it in a later group.
    failed: Mutex<Option<Option<Error>>>,
}

impl Slot {
    fn new(batch: WriteBatch, after: Option<Arc<Slot>>) -> Slot {
        Slot {
            batch: Mutex::new(Some(batch)),
            result: Mutex::new(None),
            after: Mutex::new(after),
            failed: Mutex::new(None),
        }
    }

    fn take_result(&self) -> Option<Result<SeqNo>> {
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn settle(&self, result: Result<SeqNo>) {
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(result.as_ref().err().map(Error::again));
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
    }

    /// The error of a write already logged and failed; `None` if it is
    /// durable or not yet logged.
    fn failure(&self) -> Option<Error> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|failed| failed.as_ref().map(Error::again))
    }
}

/// A write in the group commit queue, as [`Pending`] holds it.
struct InLine {
    shared: Arc<Shared>,
    slot: Arc<Slot>,
    priority: Priority,
}

impl Queued for InLine {
    fn wait(self: Box<Self>) -> Result<SeqNo> {
        self.shared.wait_in_line(&self.slot, self.priority)
    }

    fn link(&self) -> Link {
        Link(Arc::clone(&self.slot) as Arc<dyn Any + Send + Sync>)
    }
}

#[derive(Debug)]
struct Writer {
    wal: Wal,
    active: Arc<Memtable>,
    /// The log's length, in bytes written since open, when the active
    /// memtable started.
    logged_at_freeze: u64,
}

impl Writer {
    /// Whether the active memtable should be frozen before the next write:
    /// it is full, or the log behind it is. Pruning can keep a memtable
    /// small under constant churn, but its log still grows, and only a
    /// flush lets the log go.
    fn full(&self, options: &LsmOptions) -> bool {
        let logged = self.wal.bytes_written() - self.logged_at_freeze;
        self.active.size() >= options.memtable_size
            || logged >= LOG_PER_MEMTABLE * options.memtable_size as u64
    }
}

/// How many times the memtable size the log behind one memtable may grow
/// to before it is frozen anyway.
const LOG_PER_MEMTABLE: u64 = 4;

#[derive(Debug)]
struct State {
    version: Arc<Version>,
    /// The latest batch whose versions are all in `version`.
    last_seq: SeqNo,
}

/// The sources a read looks in.
#[derive(Debug)]
pub(crate) struct Version {
    /// The active memtable, then the frozen ones, newest first.
    memtables: Vec<Arc<Memtable>>,
    /// Level 0 newest first; every other level by key, its tables'
    /// ranges apart.
    levels: Vec<Vec<Arc<TableFile>>>,
}

impl Version {
    fn frozen(&self) -> &[Arc<Memtable>] {
        &self.memtables[1..]
    }

    /// Whether a source older than the active memtable may hold `key`: a
    /// frozen memtable, or a table whose range and filter allow it.
    fn below_active(&self, key: &[u8]) -> bool {
        self.frozen().iter().any(|memtable| memtable.holds(key))
            || self
                .tables()
                .any(|table| table.may_hold(key) && table.table.may_contain(key))
    }

    fn tables(&self) -> impl Iterator<Item = &Arc<TableFile>> {
        self.levels.iter().flatten()
    }

    /// The same tables, as `manifest` arranges them, with `memtables`.
    fn arrange(
        manifest: &Manifest,
        levels: usize,
        memtables: Vec<Arc<Memtable>>,
        files: &HashMap<u64, Arc<TableFile>>,
    ) -> Version {
        let levels = (0..levels)
            .map(|level| {
                compaction::level(manifest, level)
                    .iter()
                    .map(|meta| files[&meta.number].clone())
                    .collect()
            })
            .collect();
        Version { memtables, levels }
    }
}

#[derive(Debug)]
struct TableFile {
    meta: TableMeta,
    table: Table,
}

impl TableFile {
    fn may_hold(&self, key: &[u8]) -> bool {
        self.meta.first_key.as_ref() <= key && key <= self.meta.last_key.as_ref()
    }
}

fn poisoned<T>(_: PoisonError<T>) -> Error {
    Error::Failed("a thread panicked while holding a storage lock".into())
}

impl LsmStorage {
    /// Opens the storage in `dir`, creating it if needed: reads the
    /// manifest, opens its tables and replays the log after the flushed
    /// point.
    ///
    /// A directory written by [`LogStorage`](crate::LogStorage) (v0.2.0) is
    /// refused as [`Error::InvalidInput`]: its data has to be loaded again.
    /// If another process has the directory open, the error is
    /// [`Error::Io`] with kind [`io::ErrorKind::WouldBlock`].
    pub fn open(dir: impl AsRef<Path>) -> Result<LsmStorage> {
        LsmStorage::open_with(&Dir::real(dir.as_ref()), LsmOptions::default())
    }

    /// [`open`](LsmStorage::open), in a directory on any file system.
    pub fn open_in(dir: &Dir) -> Result<LsmStorage> {
        LsmStorage::open_with(dir, LsmOptions::default())
    }

    /// [`open_in`](LsmStorage::open_in), with options.
    pub fn open_with(dir: &Dir, options: LsmOptions) -> Result<LsmStorage> {
        Self::open_checked(dir, options, false)
    }

    /// Opens `dir`. A directory left by an unfinished restore is refused,
    /// unless `finishing_restore` says this is that restore finishing.
    pub(super) fn open_checked(
        dir: &Dir,
        options: LsmOptions,
        finishing_restore: bool,
    ) -> Result<LsmStorage> {
        if options.memtable_size == 0
            || options.max_frozen == 0
            || options.l0_trigger == 0
            || options.l1_size == 0
            || options.level_ratio < 2
            || options.levels < 2
            || options.levels > usize::from(u8::MAX)
        {
            return Err(Error::InvalidInput(format!("invalid options: {options:?}")));
        }
        let dir = dir.clone();
        dir.fs().create_dir_all(dir.path())?;
        let lock = lock(&dir)?;
        let names = dir.fs().list(dir.path())?;
        if !finishing_restore && names.iter().any(|name| name == restore::MARKER) {
            return Err(Error::InvalidInput(format!(
                "{} holds a restore that did not finish: delete it and restore again",
                dir.path().display()
            )));
        }
        let manifest = match Manifest::load(&dir)? {
            Some(manifest) => manifest,
            None => {
                refuse_log_storage(&dir)?;
                refuse_unfinished(&names)?;
                let manifest = Manifest::empty();
                manifest.commit(&dir)?;
                manifest
            }
        };
        if let Some(deep) = manifest
            .tables
            .iter()
            .find(|t| usize::from(t.level) >= options.levels)
        {
            return Err(Error::InvalidInput(format!(
                "table {} is in level {}, but the storage is opened with {} levels",
                deep.number, deep.level, options.levels
            )));
        }
        remove_strays(&dir, &manifest)?;

        let cache = Arc::new(BlockCache::new(options.block_cache));
        let mut files = HashMap::new();
        for meta in &manifest.tables {
            let path = dir.join(&Manifest::table_name(meta.number));
            let file = dir.fs().open(&path).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => {
                    Error::Corruption(format!("table {} in the manifest is missing", meta.number))
                }
                _ => Error::Io(error),
            })?;
            if file.len()? != meta.len {
                return Err(Error::Corruption(format!(
                    "table {} is {} bytes, the manifest says {}",
                    meta.number,
                    file.len()?,
                    meta.len
                )));
            }
            let table = Table::open_cached(file, meta.number, cache.clone())?;
            files.insert(
                meta.number,
                Arc::new(TableFile {
                    meta: meta.clone(),
                    table,
                }),
            );
        }

        let wal_dir = dir.child("wal");
        let active = Arc::new(Memtable::new());
        let wal = Wal::open_after(&wal_dir, options.segment_size, manifest.flushed, |batch| {
            // No snapshot exists yet: prune as if each batch were the latest.
            active.insert(batch.seq, &batch.ops, batch.seq, |key| {
                files
                    .values()
                    .any(|table| table.may_hold(key) && table.table.may_contain(key))
            });
            Ok(())
        })?;
        let last_seq = wal.last_seq();
        let version = Version::arrange(&manifest, options.levels, vec![active.clone()], &files);

        let l0_tables = compaction::level(&manifest, 0).len() as u64;
        let pending_bytes = compaction::pending_bytes(&manifest, &options);
        let shared = Arc::new(Shared {
            dir,
            wal_dir,
            options,
            _lock: lock,
            writer: Mutex::new(Writer {
                wal,
                active,
                logged_at_freeze: 0,
            }),
            state: RwLock::new(State {
                version: Arc::new(version),
                last_seq,
            }),
            next_file: AtomicU64::new(manifest.next_file),
            manifest: Mutex::new(manifest),
            flushing: Mutex::new(()),
            compacting: Mutex::new(vec![None; options.levels]),
            cache,
            written: WrittenCounter::default(),
            snapshots: Registry::default(),
            l0_tables: AtomicU64::new(l0_tables),
            pending_bytes: AtomicU64::new(pending_bytes),
            stalls: Default::default(),
            normal_waiting: AtomicU64::new(0),
            bulk_gate: Mutex::new(()),
            queue: Mutex::new(VecDeque::new()),
            queued: Condvar::new(),
            #[cfg(test)]
            compaction_paused: Default::default(),
            signal: Mutex::new(false),
            wake: Condvar::new(),
            failed: Mutex::new(None),
            backups: Mutex::new(BackupStats::default()),
        });
        let mut threads = Vec::new();
        if !options.background {
            // A crash may have come between a flush and the compactions it
            // made due; the compaction thread would start on them at once.
            while shared.compact_once_or_fail()? {}
        }
        if options.background {
            for (name, work) in [
                ("lsm-flush", Shared::run_flusher as fn(&Shared)),
                ("lsm-compact", Shared::run_compactor),
            ] {
                let shared = shared.clone();
                threads.push(
                    std::thread::Builder::new()
                        .name(name.into())
                        .spawn(move || work(&shared))?,
                );
            }
        }
        Ok(LsmStorage { shared, threads })
    }

    /// Freezes the active memtable, if it holds anything, and flushes every
    /// frozen memtable, returning once they are all in tables. Without
    /// [`LsmOptions::background`], it then runs the compactions they made
    /// due, as a write that freezes a memtable does.
    pub fn flush(&self) -> Result<()> {
        let shared = &self.shared;
        {
            let mut writer = shared.writer.lock().map_err(poisoned)?;
            shared.check()?;
            if !writer.active.is_empty() {
                shared.freeze(&mut writer, false)?;
            }
        }
        while shared.flush_oldest_or_fail()? {}
        if !shared.options.background {
            while shared.compact_once_or_fail()? {}
        }
        Ok(())
    }

    /// Flushes, then runs compactions until no level needs one, returning
    /// once they are done.
    pub fn compact(&self) -> Result<()> {
        self.flush()?;
        while self.shared.compact_once_or_fail()? {}
        Ok(())
    }

    /// What the storage holds now.
    pub fn stats(&self) -> Result<LsmStats> {
        let version = self.shared.read_state()?.version.clone();
        Ok(LsmStats {
            memtables: version.memtables.len(),
            memtable_bytes: version.memtables.iter().map(|m| m.size()).sum(),
            tables: version.levels.iter().map(Vec::len).collect(),
            table_bytes: version.tables().map(|t| t.meta.len).sum(),
            table_memory: version.tables().map(|t| t.table.memory()).sum(),
            cache: self.shared.cache.stats(),
            written: self.shared.written.get(),
            pending_bytes: self.shared.pending_bytes.load(Ordering::Relaxed),
            stalls: StallStats {
                delayed: self.shared.stalls[0].load(Ordering::Relaxed),
                stopped: self.shared.stalls[1].load(Ordering::Relaxed),
                busy: self.shared.stalls[2].load(Ordering::Relaxed),
                held: Duration::from_nanos(self.shared.stalls[3].load(Ordering::Relaxed)),
            },
        })
    }

    /// A counter of the bytes this storage writes, still readable after it
    /// is closed.
    pub fn written(&self) -> WrittenCounter {
        self.shared.written.clone()
    }
}

impl Drop for LsmStorage {
    fn drop(&mut self) {
        *self.shared.signal() = true;
        self.shared.wake.notify_all();
        for thread in self.threads.drain(..) {
            // A thread that panicked has nothing more to say here.
            let _ = thread.join();
        }
    }
}

/// Takes the directory's lock, so that two processes never open it.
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

/// Refuses a directory with files but no manifest. A new storage writes its
/// manifest before anything else but its lock, so such a directory is a
/// backup or a copy that did not finish: opening it would start an empty
/// storage and replay its log without its tables.
fn refuse_unfinished(names: &[String]) -> Result<()> {
    if names
        .iter()
        .any(|name| name != "LOCK" && name != manifest::TEMPORARY && name != restore::MARKER)
    {
        return Err(Error::InvalidInput(
            "the directory has files but no MANIFEST: it is an unfinished backup or copy"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Refuses a directory written by `LogStorage`: its log files sit at the
/// top, where the LSM keeps none.
fn refuse_log_storage(dir: &Dir) -> Result<()> {
    if dir
        .fs()
        .list(dir.path())?
        .iter()
        .any(|name| name.ends_with(".wal"))
    {
        return Err(Error::InvalidInput(format!(
            "{} holds a log written by LogStorage (v0.2.0 or earlier), which the LSM \
             storage does not read; load the data again into an empty directory",
            dir.path().display()
        )));
    }
    Ok(())
}

/// Removes what a crash left behind: a manifest never renamed into place,
/// tables written by a flush or compaction that never committed, and the
/// inputs of a compaction that committed.
fn remove_strays(dir: &Dir, manifest: &Manifest) -> Result<()> {
    let mut removed = false;
    for name in dir.fs().list(dir.path())? {
        let stray = name == manifest::TEMPORARY
            || Manifest::parse_table_name(&name)
                .is_some_and(|number| !manifest.tables.iter().any(|t| t.number == number));
        if stray {
            dir.fs().remove_file(&dir.join(&name))?;
            removed = true;
        }
    }
    if removed {
        dir.sync()?;
    }
    Ok(())
}

/// What a table writer produced, as the manifest records it.
fn meta(number: u64, level: usize, info: TableInfo) -> TableMeta {
    let (Some(first), Some(last), Some(seqs)) = (info.first, info.last, info.seqs) else {
        unreachable!("only tables holding a version are kept");
    };
    TableMeta {
        number,
        level: level as u8,
        len: info.len,
        entries: info.entries,
        smallest_seq: seqs.0,
        largest_seq: seqs.1,
        first_key: first.0,
        last_key: last.0,
    }
}

impl Shared {
    fn read_state(&self) -> Result<RwLockReadGuard<'_, State>> {
        self.state.read().map_err(poisoned)
    }

    fn write_state(&self) -> Result<RwLockWriteGuard<'_, State>> {
        self.state.write().map_err(poisoned)
    }

    fn signal(&self) -> MutexGuard<'_, bool> {
        self.signal.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        let _signal = self.signal();
        self.wake.notify_all();
    }

    fn is_failed(&self) -> bool {
        self.failed.lock().map_or(true, |failed| failed.is_some())
    }

    /// Fails if a flush or a compaction has failed: the storage then takes
    /// no more writes.
    fn check(&self) -> Result<()> {
        match &*self.failed.lock().map_err(poisoned)? {
            Some(reason) => Err(Error::Failed(reason.clone())),
            None => Ok(()),
        }
    }

    fn fail(&self, what: &str, error: &Error) -> Error {
        let reason = format!("{what} failed: {error}");
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason.clone());
        self.notify();
        Error::Failed(reason)
    }

    /// A new table file, under the next number.
    fn create_table(&self) -> Result<(u64, Arc<dyn File>)> {
        let number = self.next_file.fetch_add(1, Ordering::Relaxed);
        let file = self
            .dir
            .fs()
            .create_new(&self.dir.join(&Manifest::table_name(number)))?;
        Ok((number, file))
    }

    /// Commits `next` as the manifest, then shows readers what it holds:
    /// the tables in it, the newly written `opened` among them, and the
    /// memtables but `flushed`.
    fn install(
        &self,
        manifest: &mut Manifest,
        mut next: Manifest,
        opened: Vec<Arc<TableFile>>,
        flushed: Option<&Arc<Memtable>>,
    ) -> Result<()> {
        next.next_file = self.next_file.load(Ordering::Relaxed);
        next.commit(&self.dir)?;
        *manifest = next;
        self.l0_tables.store(
            compaction::level(manifest, 0).len() as u64,
            Ordering::Relaxed,
        );
        self.pending_bytes.store(
            compaction::pending_bytes(manifest, &self.options),
            Ordering::Relaxed,
        );
        let mut state = self.write_state()?;
        let mut files: HashMap<u64, Arc<TableFile>> = state
            .version
            .tables()
            .map(|t| (t.meta.number, t.clone()))
            .collect();
        files.extend(opened.into_iter().map(|t| (t.meta.number, t)));
        let memtables = state
            .version
            .memtables
            .iter()
            .filter(|m| flushed.is_none_or(|flushed| !Arc::ptr_eq(m, flushed)))
            .cloned()
            .collect();
        state.version = Arc::new(Version::arrange(
            manifest,
            self.options.levels,
            memtables,
            &files,
        ));
        Ok(())
    }

    /// Logs `batches` with one sync and publishes them, under the writer
    /// lock: a result per batch, its sequence number or why it was not
    /// written. An empty batch reports the latest sequence number.
    /// Logs `batches` with one sync and publishes them. `chain[i]`, if set,
    /// is an earlier batch of the group that batch `i` is logged only
    /// after (see [`Wal::append_chained`]).
    fn commit(
        &self,
        writer: &mut Writer,
        batches: Vec<WriteBatch>,
        chain: &[Option<usize>],
    ) -> Result<Vec<Result<SeqNo>>> {
        // Even an empty batch reports a failed storage: its caller may be
        // asking whether writes are still accepted.
        self.check()?;
        writer.wal.check()?;
        if batches.iter().all(WriteBatch::is_empty) {
            return Ok(batches.iter().map(|_| Ok(writer.wal.last_seq())).collect());
        }
        if writer.full(&self.options) {
            let background = self.options.background;
            self.freeze(writer, background)?;
            if !background {
                while self.flush_oldest_or_fail()? {}
                while self.compact_once_or_fail()? {}
            }
        }
        let logged = writer.wal.append_chained(
            &batches
                .iter()
                .zip(chain.iter().copied())
                .collect::<Vec<_>>(),
        )?;
        self.written.0[0].store(writer.wal.bytes_written(), Ordering::Relaxed);
        // Durable: from here nothing can fail. Under the state lock, no
        // snapshot can be taken between reading the horizon and publishing
        // the batches, so none can need a version an insert prunes. Readers
        // see the group once its last sequence number is published, all of
        // it at once.
        let mut state = self.write_state()?;
        let oldest = self
            .snapshots
            .lock()
            .map_err(poisoned)?
            .keys()
            .next()
            .copied();
        let version = state.version.clone();
        let mut results = Vec::with_capacity(batches.len());
        for (batch, logged) in batches.iter().zip(logged) {
            results.push(logged.map(|(seq, _)| {
                writer
                    .active
                    .insert(seq, batch.ops(), oldest.unwrap_or(seq), |key| {
                        version.below_active(key)
                    });
                state.last_seq = seq;
                seq
            }));
        }
        Ok(results)
    }

    /// Waits for a write in the queue: as a follower until a leader logs
    /// it, or as the leader of the next group once it is at the front (see
    /// [`LsmStorage::write_with`]).
    fn wait_in_line(&self, slot: &Arc<Slot>, priority: Priority) -> Result<SeqNo> {
        let mut queue = self.queue.lock().map_err(poisoned)?;
        // Wait for a leader to log it, or to be the front and lead.
        loop {
            if let Some(result) = slot.take_result() {
                return result;
            }
            if queue.front().is_some_and(|front| Arc::ptr_eq(front, slot)) {
                break;
            }
            queue = self
                .queued
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // The leader: this write and every one queued behind it. Those that
        // come while it logs wait for the next group.
        let group: Vec<Arc<Slot>> = queue.iter().cloned().collect();
        drop(queue);
        let mut batches = Vec::with_capacity(group.len());
        let mut chain = Vec::with_capacity(group.len());
        // Writes chained to one that failed in an earlier group: they fail
        // the same way, unwritten (their batch goes in empty, ignored).
        let mut failed: Vec<Option<Error>> = Vec::with_capacity(group.len());
        for member in &group {
            let batch = member
                .batch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("a queued batch is taken once");
            let after = member
                .after
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let earlier = after
                .as_ref()
                .and_then(|after| group.iter().position(|other| Arc::ptr_eq(other, after)));
            let failure = match (&after, earlier) {
                (Some(after), None) => after.failure(),
                _ => None,
            };
            batches.push(if failure.is_some() {
                WriteBatch::new()
            } else {
                batch
            });
            chain.push(earlier);
            failed.push(failure);
        }
        let results = match self.lock_writer(priority) {
            Ok(mut writer) => self.commit(&mut writer, batches, &chain),
            Err(error) => Err(error),
        };
        let mut results: Vec<Result<SeqNo>> = match results {
            Ok(results) => results,
            // The same failure for every write of the group.
            Err(error) => group.iter().map(|_| Err(error.again())).collect(),
        };
        for (i, failure) in failed.into_iter().enumerate() {
            if let Some(error) = failure {
                results[i] = Err(error);
            }
        }
        // A write chained, in the group, to one failed above.
        for i in 0..results.len() {
            if let Some(j) = chain[i]
                && let Err(error) = &results[j]
            {
                results[i] = Err(error.again());
            }
        }
        let mut queue = self.queue.lock().map_err(poisoned)?;
        for (member, result) in group.iter().zip(results) {
            member.settle(result);
        }
        queue.drain(..group.len());
        drop(queue);
        // The waiters find their results, and the new front leads.
        self.queued.notify_all();
        slot.take_result().expect("the leader is in its own group")
    }

    /// The writer lock, typed writes first: bulk writes line up behind a
    /// gate, one at a time, and the one at the front steps aside while a
    /// typed write waits. A typed write then waits for at most the bulk
    /// write already under way, not for every one queued behind it.
    fn lock_writer(&self, priority: Priority) -> Result<MutexGuard<'_, Writer>> {
        match priority {
            Priority::Normal => {
                self.normal_waiting.fetch_add(1, Ordering::SeqCst);
                let writer = self.writer.lock().map_err(poisoned);
                self.normal_waiting.fetch_sub(1, Ordering::SeqCst);
                writer
            }
            Priority::Bulk => {
                let _gate = self.bulk_gate.lock().map_err(poisoned)?;
                while self.normal_waiting.load(Ordering::SeqCst) > 0 {
                    std::thread::sleep(Duration::from_micros(50));
                }
                self.writer.lock().map_err(poisoned)
            }
        }
    }

    /// Holds a write of `priority` back while background work is behind:
    /// delays it past a slowdown threshold, waits past a stop threshold,
    /// and gives up with [`Error::Busy`] after
    /// [`stall_timeout`](LsmOptions::stall_timeout). Called before the
    /// writer lock is taken, so a held write holds up no other. The delay
    /// is scaled by `scale`: 1 for a writer alone, its share of the recent
    /// writes for one of several (#88), 0 for one already slowed down.
    fn admit_scaled(&self, priority: Priority, scale: f64) -> Result<()> {
        let limits = self.options.thresholds(priority);
        let started = Instant::now();
        let deadline = started + self.options.stall_timeout;
        let mut stopped = false;
        let mut signal = self.signal();
        let outcome = loop {
            if let Err(error) = self.check() {
                break Err(error);
            }
            let l0 = self.l0_tables.load(Ordering::Relaxed) as usize;
            let pending = self.pending_bytes.load(Ordering::Relaxed);
            let frozen = self.read_state()?.version.frozen().len();
            if l0 < limits.l0_stop && pending < limits.pending_stop && frozen < limits.frozen_stop {
                break Ok(());
            }
            stopped = true;
            let now = Instant::now();
            if now >= deadline {
                self.stalls[2].fetch_add(1, Ordering::Relaxed);
                break Err(Error::Busy(format!(
                    "background work is behind ({frozen} frozen memtables, {l0} level 0 \
                     tables, {pending} bytes of compaction owed) and a {priority:?} write \
                     waited {:?}",
                    self.options.stall_timeout
                )));
            }
            signal = self
                .wake
                .wait_timeout(signal, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        drop(signal);
        if outcome.is_ok() {
            if stopped {
                self.stalls[1].fetch_add(1, Ordering::Relaxed);
            } else {
                // Past a slowdown threshold: a delay that grows from nothing
                // at the threshold to `max_delay` at the stop.
                let l0 = self.l0_tables.load(Ordering::Relaxed) as f64;
                let pending = self.pending_bytes.load(Ordering::Relaxed) as f64;
                let depth = |value: f64, slow: f64, stop: f64| {
                    ((value - slow + 1.0) / (stop - slow + 1.0)).clamp(0.0, 1.0)
                };
                let fraction =
                    depth(l0, limits.l0_slowdown as f64, limits.l0_stop as f64).max(depth(
                        pending,
                        limits.pending_slowdown as f64,
                        limits.pending_stop as f64,
                    ));
                let fraction = fraction * scale.clamp(0.0, 1.0);
                if fraction > 0.0 {
                    self.stalls[0].fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(self.options.max_delay.mul_f64(fraction));
                }
            }
        }
        let held = started.elapsed();
        if held > Duration::from_micros(1) {
            self.stalls[3].fetch_add(held.as_nanos() as u64, Ordering::Relaxed);
        }
        outcome
    }

    /// Makes the active memtable a frozen one and starts a fresh one, after
    /// waiting for room if `wait` says so.
    fn freeze(&self, writer: &mut Writer, wait: bool) -> Result<()> {
        if wait {
            self.wait_for_room()?;
        }
        writer.wal.check()?;
        let fresh = Arc::new(Memtable::new());
        {
            let mut state = self.write_state()?;
            let mut memtables = vec![fresh.clone()];
            memtables.extend(state.version.memtables.iter().cloned());
            state.version = Arc::new(Version {
                memtables,
                levels: state.version.levels.clone(),
            });
        }
        writer.active = fresh;
        writer.logged_at_freeze = writer.wal.bytes_written();
        self.notify();
        Ok(())
    }

    /// Waits until fewer than `max_frozen` memtables wait for a flush.
    fn wait_for_room(&self) -> Result<()> {
        let mut signal = self.signal();
        loop {
            self.check()?;
            if self.read_state()?.version.frozen().len() < self.options.max_frozen {
                return Ok(());
            }
            signal = self
                .wake
                .wait(signal)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Runs `work` whenever `ready` says there is some, until the storage
    /// closes or fails.
    fn run_while(&self, ready: impl Fn(&Shared) -> bool, work: impl Fn(&Shared) -> Result<bool>) {
        loop {
            {
                let mut closing = self.signal();
                loop {
                    if *closing || self.is_failed() {
                        return;
                    }
                    if ready(self) {
                        break;
                    }
                    closing = self
                        .wake
                        .wait(closing)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
            if work(self).is_err() {
                return;
            }
        }
    }

    fn run_flusher(&self) {
        self.run_while(
            |shared| {
                shared
                    .state
                    .read()
                    .is_ok_and(|state| !state.version.frozen().is_empty())
            },
            Shared::flush_oldest_or_fail,
        );
    }

    fn run_compactor(&self) {
        self.run_while(
            |shared| {
                #[cfg(test)]
                if shared.compaction_paused.load(Ordering::Relaxed) {
                    return false;
                }
                shared.manifest.lock().is_ok_and(|manifest| {
                    compaction::scores(&manifest, &shared.options)
                        .iter()
                        .any(|score| *score >= 1.0)
                })
            },
            Shared::compact_once_or_fail,
        );
    }

    /// [`flush_oldest`](Self::flush_oldest); a failure stops the storage
    /// taking writes.
    fn flush_oldest_or_fail(&self) -> Result<bool> {
        self.flush_oldest()
            .map_err(|error| self.fail("flush", &error))
    }

    /// [`compact_once`](Self::compact_once); a failure stops the storage
    /// taking writes.
    fn compact_once_or_fail(&self) -> Result<bool> {
        self.compact_once()
            .map_err(|error| self.fail("compaction", &error))
    }

    /// Flushes the oldest frozen memtable, if there is one, and says whether
    /// there was.
    fn flush_oldest(&self) -> Result<bool> {
        let _one_at_a_time = self.flushing.lock().map_err(poisoned)?;
        let Some(memtable) = self.read_state()?.version.frozen().last().cloned() else {
            return Ok(false);
        };
        let flushed = memtable.last_seq();
        if memtable.is_empty() {
            // Pruning emptied it: every key it wrote was born and deleted in
            // it. Nothing to write but the flushed point.
            {
                let mut manifest = self.manifest.lock().map_err(poisoned)?;
                let mut next = manifest.clone();
                next.flushed = flushed;
                self.install(&mut manifest, next, Vec::new(), Some(&memtable))?;
            }
            self.notify();
            let _ = wal::remove_through(&self.wal_dir, flushed);
            return Ok(true);
        }
        let (number, file) = self.create_table()?;
        let mut writer = TableWriter::new(file.clone(), self.options.table);
        for entry in memtable.newest_versions() {
            writer.add(&entry.key, entry.seq, entry.kind, &entry.value)?;
        }
        fault::inject(Point::FlushWrite)?;
        let info = writer.finish()?;
        // The table's name must be durable before the manifest names it.
        self.dir.sync()?;
        self.written.0[1].fetch_add(info.len, Ordering::Relaxed);

        let meta = meta(number, 0, info);
        let table = Table::open_cached(file, number, self.cache.clone())?;
        {
            let mut manifest = self.manifest.lock().map_err(poisoned)?;
            let mut next = manifest.clone();
            next.flushed = flushed;
            next.tables.push(meta.clone());
            let opened = vec![Arc::new(TableFile { meta, table })];
            self.install(&mut manifest, next, opened, Some(&memtable))?;
        }
        self.notify();
        // The flush is committed whatever happens here: segments left behind
        // are removed by the next flush, or on open.
        let _ = wal::remove_through(&self.wal_dir, flushed);
        Ok(true)
    }

    /// Runs the compaction a level needs most, if any does, and says
    /// whether one ran.
    fn compact_once(&self) -> Result<bool> {
        let mut pointers = self.compacting.lock().map_err(poisoned)?;
        let plan = {
            let manifest = self.manifest.lock().map_err(poisoned)?;
            compaction::pick(&manifest, &self.options, &mut pointers)
        };
        let Some(plan) = plan else {
            return Ok(false);
        };
        if plan.is_move() {
            let mut manifest = self.manifest.lock().map_err(poisoned)?;
            let mut next = manifest.clone();
            let number = plan.inputs[0].number;
            for table in &mut next.tables {
                if table.number == number {
                    table.level = plan.output_level() as u8;
                }
            }
            self.install(&mut manifest, next, Vec::new(), None)?;
        } else {
            let outputs = self.merge(&plan)?;
            {
                let mut manifest = self.manifest.lock().map_err(poisoned)?;
                let mut next = manifest.clone();
                next.tables
                    .retain(|t| !plan.tables().any(|input| input.number == t.number));
                next.tables.extend(outputs.iter().map(|t| t.meta.clone()));
                self.install(&mut manifest, next, outputs, None)?;
            }
            // Committed: the inputs are strays now. Readers still holding
            // them keep reading, since an open file outlives its name.
            let _ = self.remove_tables(&plan);
        }
        self.notify();
        Ok(true)
    }

    /// Merges the tables `plan` names into new tables for its output level,
    /// written and synced, with their names durable.
    fn merge(&self, plan: &Plan) -> Result<Vec<Arc<TableFile>>> {
        let sources: Vec<Arc<TableFile>> = {
            let state = self.read_state()?;
            let files: HashMap<u64, &Arc<TableFile>> =
                state.version.tables().map(|t| (t.meta.number, t)).collect();
            plan.tables()
                .map(|meta| files[&meta.number].clone())
                .collect()
        };
        let mut merged =
            compaction::Merged::new(sources.iter().map(|t| t.table.cursor_uncached()).collect())?;
        let level = plan.output_level();
        let mut outputs = Vec::new();
        let mut current: Option<(u64, Arc<dyn File>, TableWriter)> = None;
        let finish = |(number, file, writer): (u64, Arc<dyn File>, TableWriter)| -> Result<_> {
            let info = writer.finish()?;
            self.written.0[2].fetch_add(info.len, Ordering::Relaxed);
            let meta = meta(number, level, info);
            let table = Table::open_cached(file, number, self.cache.clone())?;
            Ok(Arc::new(TableFile { meta, table }))
        };
        while let Some(entry) = merged.next_kept(|key| !plan.may_be_below(key))? {
            if current
                .as_ref()
                .is_some_and(|(_, _, writer)| writer.len() >= self.options.table_size)
            {
                outputs.push(finish(current.take().expect("checked"))?);
            }
            if current.is_none() {
                let (number, file) = self.create_table()?;
                current = Some((
                    number,
                    file.clone(),
                    TableWriter::new(file, self.options.table),
                ));
                fault::inject(Point::LevelWrite)?;
            }
            let (_, _, writer) = current.as_mut().expect("just made");
            writer.add(&entry.key, entry.seq, entry.kind, &entry.value)?;
        }
        if let Some(last) = current.take() {
            outputs.push(finish(last)?);
        }
        // The tables' names must be durable before the manifest names them.
        self.dir.sync()?;
        Ok(outputs)
    }

    /// Removes a committed compaction's input files.
    fn remove_tables(&self, plan: &Plan) -> Result<()> {
        for (index, meta) in plan.tables().enumerate() {
            if index > 0 {
                fault::inject(Point::LevelRemove)?;
            }
            self.dir
                .fs()
                .remove_file(&self.dir.join(&Manifest::table_name(meta.number)))?;
        }
        self.dir.sync()?;
        Ok(())
    }
}

impl Storage for LsmStorage {
    type Snapshot = LsmSnapshot;

    /// The memtables' versions in `range`, and the table blocks that may
    /// hold keys in it, from each table's index in memory: older versions
    /// and deletions not yet compacted away count, as they take room. Off
    /// by at most two blocks per table, those at the range's ends.
    fn approximate_size(&self, range: &KeyRange) -> Result<u64> {
        let version = self.shared.read_state()?.version.clone();
        let memtables: u64 = version.memtables.iter().map(|m| m.size_of(range)).sum();
        let tables: u64 = version
            .tables()
            .map(|table| table.table.approximate_size(range))
            .sum();
        Ok(memtables + tables)
    }

    fn write(&self, batch: WriteBatch) -> Result<SeqNo> {
        self.write_with(batch, Priority::Normal)
    }

    fn admit(&self, priority: Priority) -> Result<()> {
        self.admit_share(priority, 1.0)
    }

    fn admit_share(&self, priority: Priority, share: f64) -> Result<()> {
        if self.shared.options.background {
            self.shared.admit_scaled(priority, share)?;
        }
        Ok(())
    }

    fn write_admitted(&self, batch: WriteBatch, priority: Priority) -> Result<SeqNo> {
        self.write_scaled(batch, priority, 0.0)
    }

    fn submit(&self, batch: WriteBatch, priority: Priority, after: Option<&Link>) -> Pending {
        self.submit_scaled(batch, priority, 0.0, after)
    }

    /// Typed writes are committed in groups: each joins a queue, then
    /// waits for the writer lock; whoever gets it logs every batch queued
    /// with one sync, and the others find their result waiting. A typed
    /// write then waits for at most the sync under way and its own, not
    /// for one sync per write queued ahead of it. Bulk writes go alone, so
    /// a group never waits for a bulk batch's bytes.
    fn write_with(&self, batch: WriteBatch, priority: Priority) -> Result<SeqNo> {
        self.write_scaled(batch, priority, 1.0)
    }

    fn snapshot(&self) -> Result<LsmSnapshot> {
        self.snapshot_now()
    }
}

impl LsmStorage {
    /// A write, slowed down by `scale` of the delay when the storage is
    /// behind (see [`Shared::admit_scaled`]).
    fn write_scaled(&self, batch: WriteBatch, priority: Priority, scale: f64) -> Result<SeqNo> {
        self.submit_scaled(batch, priority, scale, None).wait()
    }

    /// Puts a write in line, or commits it at once when it does not go
    /// through the queue: an empty or bulk batch, or a storage without
    /// background threads.
    fn submit_scaled(
        &self,
        batch: WriteBatch,
        priority: Priority,
        scale: f64,
        after: Option<&Link>,
    ) -> Pending {
        let shared = &self.shared;
        // Without background threads, nothing else would catch up while a
        // write waited: the write itself runs every compaction due.
        if shared.options.background
            && !batch.is_empty()
            && let Err(error) = shared.admit_scaled(priority, scale)
        {
            return Pending::done(Err(error));
        }
        let after = after.map(|link| {
            Arc::clone(&link.0)
                .downcast::<Slot>()
                .expect("a link made by this storage")
        });
        if batch.is_empty() || priority == Priority::Bulk || !shared.options.background {
            // Logged at once: whatever it is chained to was logged before.
            if let Some(error) = after.as_ref().and_then(|after| after.failure()) {
                return Pending::done(Err(error));
            }
            let result = shared.lock_writer(priority).and_then(|mut writer| {
                shared
                    .commit(&mut writer, vec![batch], &[None])?
                    .pop()
                    .expect("one result per batch")
            });
            return Pending::done(result);
        }
        let slot = Arc::new(Slot::new(batch, after));
        match shared.queue.lock() {
            Ok(mut queue) => queue.push_back(Arc::clone(&slot)),
            Err(error) => return Pending::done(Err(poisoned(error))),
        }
        Pending::queued(Box::new(InLine {
            shared: Arc::clone(shared),
            slot,
            priority,
        }))
    }
    fn snapshot_now(&self) -> Result<LsmSnapshot> {
        // Registered under the state lock, so that no write prunes what it
        // will need between reading its sequence number and registering.
        let state = self.shared.read_state()?;
        let seq = state.last_seq;
        *self
            .shared
            .snapshots
            .lock()
            .map_err(poisoned)?
            .entry(seq)
            .or_default() += 1;
        Ok(LsmSnapshot {
            version: state.version.clone(),
            seq,
            registry: self.shared.snapshots.clone(),
        })
    }
}

/// A snapshot of an [`LsmStorage`]. The memtables and tables it reads stay
/// in memory and open, and the versions it can see in the active memtable
/// are kept, until it is dropped.
#[derive(Debug)]
pub struct LsmSnapshot {
    version: Arc<Version>,
    seq: SeqNo,
    registry: Registry,
}

impl Drop for LsmSnapshot {
    fn drop(&mut self) {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = registry.get_mut(&self.seq) {
            *count -= 1;
            if *count == 0 {
                registry.remove(&self.seq);
            }
        }
    }
}

impl Snapshot for LsmSnapshot {
    fn seq(&self) -> SeqNo {
        self.seq
    }

    fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        for memtable in &self.version.memtables {
            if let Some(found) = memtable.get(key, self.seq) {
                return Ok(found);
            }
        }
        let (level_0, deeper) = self
            .version
            .levels
            .split_first()
            .expect("there is a level 0");
        // Level 0 newest first; below it, at most one table per level can
        // hold the key.
        let candidates = level_0.iter().chain(deeper.iter().filter_map(|tables| {
            let at = tables.partition_point(|t| t.meta.last_key.as_ref() < key);
            tables.get(at)
        }));
        for table in candidates {
            if !table.may_hold(key) {
                continue;
            }
            if let Some(entry) = table.table.get(key, self.seq)? {
                return Ok((entry.kind == Kind::Put).then_some(entry.value));
            }
        }
        Ok(None)
    }

    fn scan(
        &self,
        range: &KeyRange,
        direction: Direction,
    ) -> impl Iterator<Item = Result<(Bytes, Bytes)>> + '_ {
        Scan::new(&self.version, self.seq, range.clone(), direction)
    }
}

#[cfg(test)]
mod backup_tests;
#[cfg(test)]
mod sim_tests;
#[cfg(test)]
mod tests;
