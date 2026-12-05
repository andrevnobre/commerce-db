//! The LSM storage: writes go to the log and a memtable, full memtables are
//! flushed to table files, and reads merge both.
//!
//! ```text
//! dir/
//!   LOCK                          held while the storage is open
//!   MANIFEST                      the live tables, and where the log resumes
//!   00000000000000000007.sst      a table: one flushed memtable
//!   wal/                          the write-ahead log, as in LogStorage
//! ```
//!
//! # Writes
//!
//! A write appends its batch to the log and waits for the sync, holding only
//! the writer lock, then inserts it into the active memtable and publishes
//! its sequence number. When the active memtable has grown past
//! [`LsmOptions::memtable_size`], the next write first freezes it: the log
//! starts a new segment, so each memtable owns whole segments, and a fresh
//! memtable takes the writes. If [`LsmOptions::max_frozen`] memtables are
//! already waiting for a flush, the write waits.
//!
//! # Flushes
//!
//! A background thread writes each frozen memtable, oldest first, to a table
//! file, keeping only the newest version of each key, and syncs it and the
//! directory. The manifest naming the table is the commit point. Only then
//! does the table replace the memtable for new readers, and the memtable's
//! log segments go. A crash before the commit leaves a stray table, removed
//! on open, and the log still holds every batch; after it, the log replays
//! only what follows the flushed point.
//!
//! # Reads
//!
//! The storage's current sources — the active memtable, the frozen ones and
//! the tables, newest first — form a [`Version`], shared by pointer. A
//! snapshot holds the version it started from and its sequence number, so a
//! flush that happens while it reads changes nothing it sees. A `get` asks
//! each source in turn and stops at the first version at or before the
//! snapshot; a scan merges them all (`merge.rs`).
//!
//! The decisions are in `docs/design.md` §13, *The LSM storage*.

mod manifest;
mod memtable;
mod merge;

use std::io;
#[cfg(test)]
use std::ops::Bound;
use std::path::Path;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::thread::JoinHandle;

use bytes::Bytes;

use self::manifest::{Manifest, TableMeta};
use self::memtable::Memtable;
pub use self::merge::Scan;
use crate::fault::{self, Point};
use crate::table::{BlockCache, CacheStats, Kind, Table, TableOptions, TableWriter};
use crate::vfs::{Dir, Lock};
use crate::wal::{self, Wal};
use crate::{Direction, Error, KeyRange, Result, SeqNo, Snapshot, Storage, WriteBatch};

/// How an [`LsmStorage`] sizes its memtables, cache and files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LsmOptions {
    /// A memtable is frozen and flushed once it holds about this many bytes
    /// of keys and values.
    pub memtable_size: usize,
    /// How many frozen memtables may wait for a flush before writes wait.
    pub max_frozen: usize,
    /// Bytes of data blocks kept in memory, already checked. Zero turns the
    /// cache off.
    pub block_cache: usize,
    /// How tables are laid out.
    pub table: TableOptions,
    /// Flush on a thread of its own. When `false`, the write that freezes a
    /// memtable flushes it before returning, which makes crash tests
    /// deterministic.
    pub background_flush: bool,
    /// Size at which the log starts a new segment, besides at every freeze.
    pub segment_size: u64,
}

impl Default for LsmOptions {
    fn default() -> LsmOptions {
        LsmOptions {
            memtable_size: 4 * 1024 * 1024,
            max_frozen: 2,
            block_cache: 32 * 1024 * 1024,
            table: TableOptions::default(),
            background_flush: true,
            segment_size: wal::SEGMENT_SIZE,
        }
    }
}

/// What an [`LsmStorage`] holds, for reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LsmStats {
    /// Memtables, the active one included.
    pub memtables: usize,
    /// Bytes in them, roughly.
    pub memtable_bytes: usize,
    /// Live table files.
    pub tables: usize,
    /// Their total size on disk.
    pub table_bytes: u64,
    /// Bytes the open tables keep in memory: indexes and filters.
    pub table_memory: usize,
    /// The block cache.
    pub cache: CacheStats,
}

/// Storage as a log-structured merge tree.
#[derive(Debug)]
pub struct LsmStorage {
    shared: Arc<Shared>,
    flusher: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    dir: Dir,
    wal_dir: Dir,
    options: LsmOptions,
    _lock: Box<dyn Lock>,
    writer: Mutex<Writer>,
    state: RwLock<State>,
    /// The committed manifest. Held for the whole of a flush, so one runs at
    /// a time.
    manifest: Mutex<Manifest>,
    cache: Arc<BlockCache>,
    /// Wakes the flusher when a memtable freezes, and writers waiting for
    /// room when a flush ends. Holds whether the storage is closing.
    signal: Mutex<bool>,
    wake: Condvar,
    /// Why the storage stopped taking writes, after a failed flush.
    failed: Mutex<Option<String>>,
}

#[derive(Debug)]
struct Writer {
    wal: Wal,
    active: Arc<Memtable>,
}

#[derive(Debug)]
struct State {
    version: Arc<Version>,
    /// The latest batch whose versions are all in `version`.
    last_seq: SeqNo,
}

/// The sources a read looks in, newest first.
#[derive(Debug)]
pub(crate) struct Version {
    /// The active memtable, then the frozen ones.
    memtables: Vec<Arc<Memtable>>,
    tables: Vec<Arc<TableFile>>,
}

impl Version {
    fn frozen(&self) -> &[Arc<Memtable>] {
        &self.memtables[1..]
    }
}

#[derive(Debug)]
struct TableFile {
    meta: TableMeta,
    table: Table,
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
        if options.memtable_size == 0 || options.max_frozen == 0 {
            return Err(Error::InvalidInput(
                "memtable size and frozen memtables must be at least 1".into(),
            ));
        }
        let dir = dir.clone();
        dir.fs().create_dir_all(dir.path())?;
        let lock = lock(&dir)?;
        let manifest = match Manifest::load(&dir)? {
            Some(manifest) => manifest,
            None => {
                refuse_log_storage(&dir)?;
                let manifest = Manifest::empty();
                manifest.commit(&dir)?;
                manifest
            }
        };
        remove_strays(&dir, &manifest)?;

        let cache = Arc::new(BlockCache::new(options.block_cache));
        let mut tables = Vec::new();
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
            tables.push(Arc::new(TableFile {
                meta: meta.clone(),
                table,
            }));
        }

        let wal_dir = dir.child("wal");
        let active = Arc::new(Memtable::new());
        let wal = Wal::open_after(&wal_dir, options.segment_size, manifest.flushed, |batch| {
            active.insert(batch.seq, &batch.ops);
            Ok(())
        })?;
        let last_seq = wal.last_seq();

        let shared = Arc::new(Shared {
            dir,
            wal_dir,
            options,
            _lock: lock,
            writer: Mutex::new(Writer {
                wal,
                active: active.clone(),
            }),
            state: RwLock::new(State {
                version: Arc::new(Version {
                    memtables: vec![active],
                    tables,
                }),
                last_seq,
            }),
            manifest: Mutex::new(manifest),
            cache,
            signal: Mutex::new(false),
            wake: Condvar::new(),
            failed: Mutex::new(None),
        });
        let flusher = if options.background_flush {
            let shared = shared.clone();
            Some(
                std::thread::Builder::new()
                    .name("lsm-flush".into())
                    .spawn(move || shared.run_flusher())?,
            )
        } else {
            None
        };
        Ok(LsmStorage { shared, flusher })
    }

    /// Freezes the active memtable, if it holds anything, and flushes every
    /// frozen memtable, returning once they are all in tables.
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
        Ok(())
    }

    /// What the storage holds now.
    pub fn stats(&self) -> Result<LsmStats> {
        let version = self.shared.read_state()?.version.clone();
        Ok(LsmStats {
            memtables: version.memtables.len(),
            memtable_bytes: version.memtables.iter().map(|m| m.size()).sum(),
            tables: version.tables.len(),
            table_bytes: version.tables.iter().map(|t| t.meta.len).sum(),
            table_memory: version.tables.iter().map(|t| t.table.memory()).sum(),
            cache: self.shared.cache.stats(),
        })
    }
}

impl Drop for LsmStorage {
    fn drop(&mut self) {
        if let Some(flusher) = self.flusher.take() {
            *self
                .shared
                .signal
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = true;
            self.shared.wake.notify_all();
            // A flusher that panicked has nothing more to say here.
            let _ = flusher.join();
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
/// and tables written by a flush that never committed.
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

    /// Fails if a flush has failed: the storage then takes no more writes.
    fn check(&self) -> Result<()> {
        match &*self.failed.lock().map_err(poisoned)? {
            Some(reason) => Err(Error::Failed(reason.clone())),
            None => Ok(()),
        }
    }

    fn fail(&self, error: &Error) -> Error {
        let reason = format!("flush failed: {error}");
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason.clone());
        let _signal = self.signal();
        self.wake.notify_all();
        Error::Failed(reason)
    }

    /// Makes the active memtable a frozen one and starts a fresh one, after
    /// waiting for room if `wait` says so. The log starts a new segment
    /// first, so if that fails, nothing has changed.
    fn freeze(&self, writer: &mut Writer, wait: bool) -> Result<()> {
        if wait {
            self.wait_for_room()?;
        }
        writer.wal.roll_now()?;
        let fresh = Arc::new(Memtable::new());
        {
            let mut state = self.write_state()?;
            let mut memtables = vec![fresh.clone()];
            memtables.extend(state.version.memtables.iter().cloned());
            state.version = Arc::new(Version {
                memtables,
                tables: state.version.tables.clone(),
            });
        }
        writer.active = fresh;
        let _signal = self.signal();
        self.wake.notify_all();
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

    fn run_flusher(&self) {
        loop {
            {
                let mut closing = self.signal();
                loop {
                    if *closing || self.failed.lock().map_or(true, |failed| failed.is_some()) {
                        return;
                    }
                    let waiting = self
                        .state
                        .read()
                        .is_ok_and(|state| !state.version.frozen().is_empty());
                    if waiting {
                        break;
                    }
                    closing = self
                        .wake
                        .wait(closing)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
            if self.flush_oldest_or_fail().is_err() {
                return;
            }
        }
    }

    /// [`flush_oldest`](Self::flush_oldest); a failure stops the storage
    /// taking writes.
    fn flush_oldest_or_fail(&self) -> Result<bool> {
        self.flush_oldest().map_err(|error| self.fail(&error))
    }

    /// Flushes the oldest frozen memtable, if there is one, and says whether
    /// there was.
    fn flush_oldest(&self) -> Result<bool> {
        let mut manifest = self.manifest.lock().map_err(poisoned)?;
        let Some(memtable) = self.read_state()?.version.frozen().last().cloned() else {
            return Ok(false);
        };
        let number = manifest.next_file;
        let path = self.dir.join(&Manifest::table_name(number));
        let file = self.dir.fs().create_new(&path)?;
        let mut writer = TableWriter::new(file.clone(), self.options.table);
        for entry in memtable.newest_versions() {
            writer.add(&entry.key, entry.seq, entry.kind, &entry.value)?;
        }
        fault::inject(Point::FlushWrite)?;
        let info = writer.finish()?;
        // The table's name must be durable before the manifest names it.
        self.dir.sync()?;

        let (first, last, seqs) = match (info.first, info.last, info.seqs) {
            (Some(first), Some(last), Some(seqs)) => (first, last, seqs),
            _ => unreachable!("a frozen memtable holds a version"),
        };
        let meta = TableMeta {
            number,
            len: info.len,
            entries: info.entries,
            smallest_seq: seqs.0,
            largest_seq: seqs.1,
            first_key: first.0,
            last_key: last.0,
        };
        let flushed = memtable.last_seq();
        let mut next = manifest.clone();
        next.next_file += 1;
        next.flushed = flushed;
        next.tables.insert(0, meta.clone());
        next.commit(&self.dir)?;
        *manifest = next;

        let table = Table::open_cached(file, number, self.cache.clone())?;
        {
            let mut state = self.write_state()?;
            let mut tables = vec![Arc::new(TableFile { meta, table })];
            tables.extend(state.version.tables.iter().cloned());
            let memtables = state
                .version
                .memtables
                .iter()
                .filter(|m| !Arc::ptr_eq(m, &memtable))
                .cloned()
                .collect();
            state.version = Arc::new(Version { memtables, tables });
        }
        {
            let _signal = self.signal();
            self.wake.notify_all();
        }
        // The flush is committed whatever happens here: segments left behind
        // are removed by the next flush, or on open.
        let _ = wal::remove_through(&self.wal_dir, flushed);
        Ok(true)
    }
}

impl Storage for LsmStorage {
    type Snapshot = LsmSnapshot;

    fn write(&self, batch: WriteBatch) -> Result<SeqNo> {
        let shared = &self.shared;
        let mut writer = shared.writer.lock().map_err(poisoned)?;
        // Even an empty batch reports a failed storage: its caller may be
        // asking whether writes are still accepted.
        shared.check()?;
        writer.wal.check()?;
        if batch.is_empty() {
            return Ok(writer.wal.last_seq());
        }
        if writer.active.size() >= shared.options.memtable_size {
            let background = shared.options.background_flush;
            shared.freeze(&mut writer, background)?;
            if !background {
                while shared.flush_oldest_or_fail()? {}
            }
        }
        let (seq, _) = writer.wal.append(&batch)?;
        // Durable: from here nothing can fail. Readers see the batch once
        // its sequence number is published, all of it at once.
        writer.active.insert(seq, batch.ops());
        let mut state = shared.write_state()?;
        state.last_seq = seq;
        Ok(seq)
    }

    fn snapshot(&self) -> Result<LsmSnapshot> {
        let state = self.shared.read_state()?;
        Ok(LsmSnapshot {
            version: state.version.clone(),
            seq: state.last_seq,
        })
    }
}

/// A snapshot of an [`LsmStorage`]. The memtables and tables it reads stay
/// in memory and open until it is dropped.
#[derive(Debug)]
pub struct LsmSnapshot {
    version: Arc<Version>,
    seq: SeqNo,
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
        for table in &self.version.tables {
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
mod sim_tests;
#[cfg(test)]
mod tests;
