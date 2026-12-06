//! The storage benchmark (`docs/design.md` §13, *Measuring the storage*).
//!
//! A generated catalog is written once through the `catalog` crate, and
//! every batch it sends to the storage is recorded ([`Recording`]). The
//! recording is then replayed into a storage implementation, which is timed
//! and measured:
//!
//! - **load**: the import, a batch per request of 64 operations;
//! - **writes**: storefront-sized writes, one durable batch each, closed
//!   loop — the storage's own latency, not a schedule's (the probe measures
//!   that);
//! - **reopen**: opening the directory again, and the memory the open
//!   storage holds afterwards;
//! - **reads**: point reads of keys that exist and of keys that don't, and
//!   short scans in both directions, each checked against the recording;
//! - **disk**: bytes on disk against the live data and against what was
//!   asked to be written, before and after the storage's own compaction.
//!
//! Reads are warm: the files were just written, so the operating system's
//! page cache holds them. Cold reads need the cache emptied, which takes
//! privileges a benchmark should not ask for.
//!
//! Every implementation runs through the same [`Subject`] trait, on the same
//! recording, so their reports compare.

mod dataset;
mod report;

use std::collections::BTreeMap;
use std::fs;
use std::ops::Bound;
use std::path::Path;
use std::time::{Duration, Instant};

use measure::{Histogram, Rng};
use storage::{Bytes, Direction, KeyRange, LogStorage, LsmStorage, Snapshot as _, Storage};

pub use dataset::Recording;

/// What to generate and how much to measure.
#[derive(Debug, Clone)]
pub struct Config {
    /// Products in the catalog, each with one to four variants.
    pub products: usize,
    /// Products per leaf category.
    pub per_category: usize,
    /// Storefront writes after the load.
    pub updates: usize,
    /// Point reads of existing keys, and as many of missing keys.
    pub reads: usize,
    /// Scans in each direction.
    pub scans: usize,
    /// Keys each scan reads.
    pub scan_len: usize,
    /// Seeds the catalog and the keys read.
    pub seed: u64,
    /// Bytes the process holds on the heap, if the caller can tell —
    /// a counting allocator installed by the binary. Without it, memory is
    /// not reported.
    pub heap: Option<fn() -> u64>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            products: 10_000,
            per_category: 40,
            updates: 2_000,
            reads: 20_000,
            scans: 2_000,
            scan_len: 50,
            seed: 1,
            heap: None,
        }
    }
}

/// A storage implementation the benchmark can open, reopen and compact.
pub trait Subject: Storage + Sized {
    /// Its name in reports.
    const NAME: &'static str;

    /// Opens the storage in `dir`, creating it if needed.
    fn open(dir: &Path) -> storage::Result<Self>;

    /// Reclaims dead space the way this implementation does, finishing
    /// before it returns.
    fn compact(&self) -> storage::Result<()>;

    /// A way to read how many bytes this storage has written since it was
    /// opened, still readable once it is closed — background work it
    /// finishes while closing included. `None` if it does not count them.
    fn written(&self) -> Option<Box<dyn Fn() -> u64>> {
        None
    }
}

impl Subject for LsmStorage {
    const NAME: &'static str = "lsm";

    fn open(dir: &Path) -> storage::Result<LsmStorage> {
        LsmStorage::open(dir)
    }

    /// Flushes, then runs every compaction due.
    fn compact(&self) -> storage::Result<()> {
        LsmStorage::compact(self)
    }

    fn written(&self) -> Option<Box<dyn Fn() -> u64>> {
        let counter = LsmStorage::written(self);
        Some(Box::new(move || counter.get().total()))
    }
}

impl Subject for LogStorage {
    const NAME: &'static str = "log (v0)";

    fn open(dir: &Path) -> storage::Result<LogStorage> {
        LogStorage::open(dir)
    }

    fn compact(&self) -> storage::Result<()> {
        LogStorage::compact(self).map(drop)
    }
}

/// What went wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The settings make no sense.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// The storage failed.
    #[error(transparent)]
    Storage(#[from] storage::Error),
    /// The catalog failed while generating the data.
    #[error(transparent)]
    Catalog(#[from] catalog::Error),
    /// Reading the directory's files failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A read returned something other than what was written: the storage
    /// is wrong, and its numbers mean nothing.
    #[error("wrong result: {0}")]
    Wrong(String),
}

/// What the benchmark returns.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything one run measured.
#[derive(Debug, Clone)]
pub struct Report {
    /// The settings.
    pub config: Config,
    /// [`Subject::NAME`].
    pub subject: &'static str,
    /// The operating system and processor family.
    pub platform: String,
    /// Live keys at the end.
    pub keys: usize,
    /// Bytes of live keys and values.
    pub live_bytes: u64,
    /// Bytes of keys and values written, over every batch.
    pub logical_bytes: u64,
    /// Batches in the load.
    pub load_batches: usize,
    /// The whole load.
    pub load_time: Duration,
    /// Each load batch.
    pub load: Histogram,
    /// Each storefront write.
    pub write: Histogram,
    /// Opening the directory after the writes.
    pub reopen: Duration,
    /// Heap bytes the storage holds once open, if measured.
    pub open_heap: Option<u64>,
    /// Point reads of keys that exist.
    pub get: Histogram,
    /// Point reads of keys that don't.
    pub get_missing: Histogram,
    /// Scans forward.
    pub scan_forward: Histogram,
    /// Scans in reverse.
    pub scan_reverse: Histogram,
    /// Bytes in the directory after the writes, before compaction.
    pub disk_written: u64,
    /// Bytes the storage counted itself writing, background work included,
    /// over the whole run, if it counts them.
    pub written: Option<u64>,
    /// The storage's compaction.
    pub compact_time: Duration,
    /// Bytes compaction wrote: the files it left that were not there
    /// before.
    pub compact_written: u64,
    /// Bytes in the directory after compaction.
    pub disk_compacted: u64,
    /// Opening the directory after compaction.
    pub reopen_compacted: Duration,
    /// The same catalog imported through the catalog in chunks of
    /// [`IMPORT_CHUNK`] operations into a new storage: the import, an
    /// unchanged re-sync after it, and the chunks each took.
    pub import: (Duration, Duration, u64),
}

/// Operations per chunk when the benchmark measures an import: the SDKs'
/// default.
pub const IMPORT_CHUNK: usize = 100;

impl Report {
    /// Bytes written to disk per byte asked to be written, compaction
    /// included: exact when the storage counts what it writes; otherwise
    /// measured from the files, which misses files written and deleted
    /// between two measurements, so a floor.
    pub fn write_amplification(&self) -> f64 {
        let written = self
            .written
            .unwrap_or(self.disk_written + self.compact_written);
        ratio(written, self.logical_bytes)
    }

    /// Bytes on disk per live byte, before compaction.
    pub fn space_amplification(&self) -> f64 {
        ratio(self.disk_written, self.live_bytes)
    }

    /// Bytes on disk per live byte, after compaction.
    pub fn space_amplification_compacted(&self) -> f64 {
        ratio(self.disk_compacted, self.live_bytes)
    }

    /// Heap bytes the open storage holds per million live keys.
    pub fn heap_per_million_keys(&self) -> Option<u64> {
        self.open_heap
            .map(|heap| (heap as f64 * 1e6 / self.keys.max(1) as f64) as u64)
    }
}

fn ratio(a: u64, b: u64) -> f64 {
    a as f64 / b.max(1) as f64
}

fn check(config: &Config) -> Result<()> {
    let fail = |what: &str| Err(Error::Config(what.into()));
    if config.products < 2 {
        return fail("products must be at least 2");
    }
    if config.per_category == 0 {
        return fail("per-category must be at least 1");
    }
    if config.scan_len == 0 {
        return fail("scan length must be at least 1");
    }
    Ok(())
}

/// Generates the data `config` describes. Separate from [`run`] so several
/// implementations can be measured on one recording.
pub fn record(config: &Config) -> Result<Recording> {
    check(config)?;
    Recording::generate(config)
}

/// Replays `recording` into a new `S` in `dir`, which must be empty or not
/// exist, and measures it.
pub fn run<S: Subject>(recording: &Recording, dir: &Path, config: &Config) -> Result<Report> {
    check(config)?;
    if dir.exists() && fs::read_dir(dir)?.next().is_some() {
        return Err(Error::Config(format!("{} is not empty", dir.display())));
    }

    let storage = S::open(dir)?;
    let mut load = Histogram::default();
    let started = Instant::now();
    for batch in &recording.load {
        let start = Instant::now();
        storage.write(batch.clone())?;
        load.record(start.elapsed());
    }
    let load_time = started.elapsed();
    let written_first = storage.written();
    let mut write = Histogram::default();
    for batch in &recording.updates {
        let start = Instant::now();
        storage.write(batch.clone())?;
        write.record(start.elapsed());
    }
    drop(storage);
    let disk_written = files(dir)?.values().sum();
    let mut written = written_first.map(|count| count());

    let heap_before = config.heap.map(|heap| heap());
    let start = Instant::now();
    let storage = S::open(dir)?;
    let reopen = start.elapsed();
    let written_second = storage.written();
    let open_heap = config
        .heap
        .zip(heap_before)
        .map(|(heap, before)| heap().saturating_sub(before));

    let mut rng = Rng::new(config.seed ^ 0x5EED);
    let reads = Reads::measure(&storage, recording, config, &mut rng)?;

    let before = files(dir)?;
    let start = Instant::now();
    storage.compact()?;
    let compact_time = start.elapsed();
    let after = files(dir)?;
    let compact_written = after
        .iter()
        .filter(|(name, _)| !before.contains_key(*name))
        .map(|(_, len)| len)
        .sum();
    let disk_compacted = after.values().sum();
    drop(storage);
    if let (Some(first), Some(second)) = (written.as_mut(), written_second) {
        *first += second();
    }
    let start = Instant::now();
    let storage = S::open(dir)?;
    let reopen_compacted = start.elapsed();
    Reads::verify_all(&storage, recording)?;
    drop(storage);

    // An import of the same catalog, through the catalog, beside the rest.
    let import_dir = dir.join("import");
    let import = dataset::import(recording, S::open(&import_dir)?, IMPORT_CHUNK)?;
    fs::remove_dir_all(&import_dir)?;

    Ok(Report {
        config: config.clone(),
        subject: S::NAME,
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        keys: recording.live.len(),
        live_bytes: recording.live_bytes(),
        logical_bytes: recording.logical_bytes(),
        load_batches: recording.load.len(),
        load_time,
        load,
        write,
        reopen,
        open_heap,
        get: reads.get,
        get_missing: reads.get_missing,
        scan_forward: reads.scan_forward,
        scan_reverse: reads.scan_reverse,
        disk_written,
        written,
        compact_time,
        compact_written,
        disk_compacted,
        reopen_compacted,
        import,
    })
}

/// The size of each file under `dir`, by its path inside it.
fn files(dir: &Path) -> Result<BTreeMap<String, u64>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                dirs.push(entry.path());
            } else if metadata.is_file() {
                let path = entry.path();
                let name = path.strip_prefix(dir).unwrap_or(&path);
                files.insert(name.to_string_lossy().into_owned(), metadata.len());
            }
        }
    }
    Ok(files)
}

struct Reads {
    get: Histogram,
    get_missing: Histogram,
    scan_forward: Histogram,
    scan_reverse: Histogram,
}

impl Reads {
    /// Point reads and scans at keys picked uniformly from the live ones,
    /// each checked against the recording.
    fn measure<S: Storage>(
        storage: &S,
        recording: &Recording,
        config: &Config,
        rng: &mut Rng,
    ) -> Result<Reads> {
        let live = &recording.live;
        if live.is_empty() {
            return Err(Error::Wrong("the recording holds no keys".into()));
        }
        let mut reads = Reads {
            get: Histogram::default(),
            get_missing: Histogram::default(),
            scan_forward: Histogram::default(),
            scan_reverse: Histogram::default(),
        };
        for _ in 0..config.reads {
            let (key, value) = &live[rng.below(live.len())];
            let start = Instant::now();
            let found = storage.get(key)?;
            reads.get.record(start.elapsed());
            if found.as_ref() != Some(value) {
                return Err(wrong("get", key));
            }

            // No key field starts with 0xFF (strings are UTF-8, numbers
            // start with a length byte), so this key sorts right after a
            // live one and is never written.
            let missing = [key.as_ref(), &[0xFF]].concat();
            let start = Instant::now();
            let found = storage.get(&missing)?;
            reads.get_missing.record(start.elapsed());
            if found.is_some() {
                return Err(wrong("get of a missing key", &missing));
            }
        }
        for _ in 0..config.scans {
            let at = rng.below(live.len());
            let key = live[at].0.clone();
            for direction in [Direction::Forward, Direction::Reverse] {
                let (range, expected) = match direction {
                    Direction::Forward => (
                        KeyRange::new(Bound::Included(key.clone()), Bound::Unbounded),
                        &live[at..(at + config.scan_len).min(live.len())],
                    ),
                    Direction::Reverse => (
                        KeyRange::new(Bound::Unbounded, Bound::Included(key.clone())),
                        &live[(at + 1).saturating_sub(config.scan_len)..=at],
                    ),
                };
                let start = Instant::now();
                let snapshot = storage.snapshot()?;
                let found: Vec<(Bytes, Bytes)> = snapshot
                    .scan(&range, direction)
                    .take(config.scan_len)
                    .collect::<storage::Result<_>>()?;
                let elapsed = start.elapsed();
                let matches = match direction {
                    Direction::Forward => found.iter().eq(expected),
                    Direction::Reverse => found.iter().eq(expected.iter().rev()),
                };
                if !matches {
                    return Err(wrong("scan", &key));
                }
                match direction {
                    Direction::Forward => reads.scan_forward.record(elapsed),
                    Direction::Reverse => reads.scan_reverse.record(elapsed),
                }
            }
        }
        Ok(reads)
    }

    /// Checks that the storage holds exactly the recording's live data.
    fn verify_all<S: Storage>(storage: &S, recording: &Recording) -> Result<()> {
        let snapshot = storage.snapshot()?;
        let mut found = snapshot.scan(&KeyRange::all(), Direction::Forward);
        for (key, value) in &recording.live {
            match found.next().transpose()? {
                Some((k, v)) if k == key && v == value => {}
                _ => return Err(wrong("full scan", key)),
            }
        }
        if found.next().is_some() {
            return Err(Error::Wrong(
                "full scan: keys that were never written".into(),
            ));
        }
        Ok(())
    }
}

fn wrong(what: &str, key: &[u8]) -> Error {
    Error::Wrong(format!("{what} at key {key:02x?}"))
}

#[cfg(test)]
mod tests;
