//! The neighbours benchmark (#81, `docs/design.md` §9, *Noisy neighbor is
//! a cache problem here*): how much one big tenant slows many small ones.
//!
//! Two runs on fresh LSM storages, the small tenants doing exactly the same
//! in both — same catalogs, same writes on the same schedule, same seeds:
//!
//! - **alone**: only the small tenants;
//! - **beside**: the same, next to a big tenant that is loaded first, then
//!   bulk-imports a catalog, takes price changes and is read hard by
//!   several threads for the whole run.
//!
//! Every small tenant is loaded; a few of them are probed — each runs the
//! probe of this crate on its own tenant, at a storefront's rate — and
//! their measurements are merged. The report puts the two runs side by
//! side with the ratio "beside ÷ alone", and what the shared storage did
//! in each: block cache hits, level 0 at its largest, writes held back.
//! It also reports the heap each small tenant costs once loaded, the
//! storage's own memory left out, when the binary can tell its heap.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use catalog::{Catalog, TenantId};
use measure::heap::Meter;
use shapes::Engine;
use storage::{LsmStats, LsmStorage};

use crate::{Config, Error, Report, Result, SURFACES, measure, prepare};

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Neighbours {
    /// Small tenants loaded, the probed ones included.
    pub tenants: usize,
    /// Small tenants probed, from the first.
    pub probed: usize,
    /// How long the probed tenants write.
    pub seconds: f64,
    /// Each small tenant's catalog, and a probed one's writes and readers.
    /// `writes` is set from `rate` and `seconds`; the seed is offset by the
    /// tenant's number, so tenants pick different products.
    pub small: Config,
    /// The big tenant's catalog, writes, readers and import. `writes` is
    /// set from `rate` and `seconds`.
    pub big: Config,
    /// Whether the big tenant gets a storage of its own — its own log,
    /// memtables and compaction, in a sibling directory — on the same
    /// machine and in the same process: what separating tenants into cells
    /// would buy without separating machines (`docs/design.md` §12,
    /// *Blast radius*).
    pub split: bool,
    /// Where the big tenant's own storage goes when split, such as another
    /// disk; next to the other run's by default. Must be new or empty.
    pub big_dir: Option<std::path::PathBuf>,
}

impl Default for Neighbours {
    fn default() -> Neighbours {
        Neighbours {
            tenants: 1_000,
            probed: 4,
            seconds: 30.0,
            small: Config {
                products: 50,
                per_category: 10,
                rate: 20.0,
                readers: 0,
                ..Config::default()
            },
            big: Config {
                products: 20_000,
                per_category: 24,
                rate: 50.0,
                readers: 4,
                seed: 1_000_003,
                // Long enough to run through the whole measurement (#88): at
                // about 5,000 products/s, 20,000 ended in 4 s of 30.
                import: 200_000,
                ..Config::default()
            },
            split: false,
            big_dir: None,
        }
    }
}

impl Neighbours {
    fn small_tenant(&self, i: usize) -> Config {
        Config {
            writes: writes(self.small.rate, self.seconds),
            seed: self.small.seed.wrapping_add(i as u64),
            ..self.small.clone()
        }
    }

    fn big_tenant(&self) -> Config {
        Config {
            writes: writes(self.big.rate, self.seconds),
            ..self.big.clone()
        }
    }

    fn check(&self) -> Result<()> {
        if self.probed == 0 || self.probed > self.tenants {
            return Err(Error::Config(
                "probed must be at least 1 and at most tenants".into(),
            ));
        }
        if !(self.seconds.is_finite() && self.seconds > 0.0) {
            return Err(Error::Config("seconds must be positive".into()));
        }
        Ok(())
    }
}

fn writes(rate: f64, seconds: f64) -> usize {
    ((rate * seconds).round() as usize).max(1)
}

/// What the shared storage did while the small tenants were probed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pressure {
    /// Block cache reads served from memory.
    pub cache_hits: u64,
    /// Block cache reads that went to a file.
    pub cache_misses: u64,
    /// Level 0 tables at the most, sampled every 10 ms.
    pub max_level0: usize,
    /// Memtables at the most, the active one included.
    pub max_memtables: usize,
    /// Writes delayed by backpressure, any tenant's.
    pub delayed: u64,
    /// Writes that waited at a stop threshold.
    pub stopped: u64,
    /// Writes refused as busy.
    pub busy: u64,
    /// Time writes spent held back.
    pub held: Duration,
    /// Bytes appended to the log.
    pub logged: u64,
}

impl Pressure {
    fn between(before: &LsmStats, after: &LsmStats) -> Pressure {
        Pressure {
            cache_hits: after.cache.hits - before.cache.hits,
            cache_misses: after.cache.misses - before.cache.misses,
            max_level0: 0,
            max_memtables: 0,
            delayed: after.stalls.delayed - before.stalls.delayed,
            stopped: after.stalls.stopped - before.stalls.stopped,
            busy: after.stalls.busy - before.stalls.busy,
            held: after.stalls.held.saturating_sub(before.stalls.held),
            logged: after.written.log - before.written.log,
        }
    }

    /// Block cache hits per hundred reads.
    pub fn hit_rate(&self) -> f64 {
        let reads = self.cache_hits + self.cache_misses;
        if reads == 0 {
            0.0
        } else {
            self.cache_hits as f64 / reads as f64 * 100.0
        }
    }
}

/// One of the two runs.
#[derive(Debug, Clone)]
pub struct Side {
    /// The probed small tenants, merged: every write, read and violation
    /// of all of them. Its engine statistics are the whole engine's.
    pub small: Report,
    /// The big tenant's own probe; `None` in the run alone.
    pub big: Option<Report>,
    /// The shared storage while the small tenants were probed.
    pub pressure: Pressure,
    /// Loading every tenant.
    pub load: Duration,
    /// Heap bytes per small tenant once loaded and the storage compacted,
    /// the storage's memtables, table indexes and block cache left out. `None` if the binary cannot
    /// tell its heap.
    pub heap_per_tenant: Option<f64>,
    /// The answers the probed small tenants keep at the end, and the bytes
    /// they take: what the big tenant's reads did not push out (#87).
    pub small_kept: (usize, usize),
    /// The bytes every tenant's answers take at the end, and the cap.
    pub answer_bytes: (u64, usize),
}

/// Both runs.
#[derive(Debug, Clone)]
pub struct NeighboursReport {
    /// What ran.
    pub config: Neighbours,
    /// The small tenants alone.
    pub alone: Side,
    /// The small tenants beside the big one.
    pub beside: Side,
}

impl NeighboursReport {
    /// Stale reads after an acknowledgement, in both runs and every tenant.
    /// Must be 0.
    pub fn violations(&self) -> u64 {
        [&self.alone, &self.beside]
            .iter()
            .map(|side| side.small.violations + side.big.as_ref().map_or(0, |b| b.violations))
            .sum()
    }
}

/// Runs the small tenants alone in a storage at `alone`, then beside the
/// big tenant in one at `beside`; both directories must be new or empty.
/// `heap` measures what loading the small tenants adds to the heap, if
/// the binary counts it; it is closed before anything is timed.
pub fn run_neighbours(
    alone: &Path,
    beside: &Path,
    config: &Neighbours,
    heap: Option<Meter>,
) -> Result<NeighboursReport> {
    config.check()?;
    let alone = side(alone, config, false, heap)?;
    let beside = side(beside, config, true, heap)?;
    Ok(NeighboursReport {
        config: config.clone(),
        alone,
        beside,
    })
}

fn side(dir: &Path, config: &Neighbours, with_big: bool, heap: Option<Meter>) -> Result<Side> {
    let storage = LsmStorage::open(dir).map_err(catalog::Error::from)?;
    let engine = Engine::with_budget(Catalog::new(storage), config.small.budget);
    let lsm = |engine: &Engine<LsmStorage>| {
        engine
            .catalog()
            .storage()
            .stats()
            .map_err(|error| Error::from(catalog::Error::from(error)))
    };
    let held = |stats: &LsmStats| stats.memtable_bytes + stats.table_memory + stats.cache.size;

    let started = Instant::now();
    // The heap is counted while the small tenants load and nothing else
    // runs: counting under the timed threads made them queue on the
    // counters (#88).
    let held_before = match heap {
        Some(heap) => {
            (heap.start)();
            Some(held(&lsm(&engine)?))
        }
        None => None,
    };
    let small: Vec<TenantId> = (0..config.tenants)
        .map(|i| prepare(&engine, &format!("small-{i}"), &config.small_tenant(i)))
        .collect::<Result<_>>()?;
    settle(&engine)?;
    let heap_per_tenant = match (heap, held_before) {
        (Some(heap), Some(held_before)) => {
            let grew = (heap.stop)() as f64;
            let storage = held(&lsm(&engine)?).saturating_sub(held_before) as f64;
            Some((grew - storage).max(0.0) / config.tenants as f64)
        }
        _ => None,
    };
    // The big tenant's own engine on its own storage, when split.
    let own = if with_big && config.split {
        let path = config.big_dir.clone().unwrap_or_else(|| {
            let mut path = dir.as_os_str().to_owned();
            path.push("-big");
            path.into()
        });
        let storage = LsmStorage::open(&path).map_err(catalog::Error::from)?;
        Some(Engine::with_budget(
            Catalog::new(storage),
            config.small.budget,
        ))
    } else {
        None
    };
    let big_engine = own.as_ref().unwrap_or(&engine);
    let big = if with_big {
        let big = prepare(big_engine, "big", &config.big_tenant())?;
        settle(big_engine)?;
        Some(big)
    } else {
        None
    };
    let load = started.elapsed();

    let before = lsm(&engine)?;
    let sampling = AtomicBool::new(true);
    let big_config = config.big_tenant();
    let configs: Vec<Config> = (0..config.probed).map(|i| config.small_tenant(i)).collect();
    let (small_reports, big_report, after, peaks) = thread::scope(|scope| {
        let engine = &engine;
        let sampling = &sampling;
        let sampler = scope.spawn(move || -> Result<(usize, usize)> {
            let mut peaks = (0, 0);
            while sampling.load(Ordering::SeqCst) {
                let stats = lsm(engine)?;
                peaks.0 = peaks.0.max(stats.tables.first().copied().unwrap_or(0));
                peaks.1 = peaks.1.max(stats.memtables);
                thread::sleep(Duration::from_millis(10));
            }
            Ok(peaks)
        });
        let big_config = &big_config;
        let big = big.map(|tenant| scope.spawn(move || measure(big_engine, tenant, big_config)));
        let probes: Vec<_> = small
            .iter()
            .zip(&configs)
            .map(|(&tenant, small)| scope.spawn(move || measure(engine, tenant, small)))
            .collect();
        let reports: Vec<Result<Report>> = probes
            .into_iter()
            .map(|probe| probe.join().expect("probes do not panic"))
            .collect();
        let after = lsm(engine);
        sampling.store(false, Ordering::SeqCst);
        let peaks = sampler.join().expect("the sampler does not panic");
        let big = big.map(|big| big.join().expect("probes do not panic"));
        (reports, big, after, peaks)
    });
    let small_reports = small_reports.into_iter().collect::<Result<Vec<_>>>()?;
    let big = big_report.transpose()?;
    let (max_level0, max_memtables) = peaks?;
    let mut pressure = Pressure::between(&before, &after?);
    pressure.max_level0 = max_level0;
    pressure.max_memtables = max_memtables;
    let small_kept = small[..config.probed]
        .iter()
        .map(|&tenant| engine.tenant_stats(tenant))
        .fold((0, 0), |(kept, bytes), stats| {
            (kept + stats.kept, bytes + stats.kept_bytes)
        });
    let mut small = merge(small_reports);
    small.engine = engine.stats();
    Ok(Side {
        answer_bytes: (
            small.engine.answer_bytes,
            engine.budget().answer_bytes_total,
        ),
        small,
        big,
        pressure,
        load,
        heap_per_tenant,
        small_kept,
    })
}

/// Flushes and compacts what loading wrote, so both runs start from a
/// storage at rest, and the heap measured after it holds no memtable.
fn settle(engine: &Engine<LsmStorage>) -> Result<()> {
    engine
        .catalog()
        .storage()
        .compact()
        .map_err(|error| catalog::Error::from(error).into())
}

/// One report holding every write and read of `reports`.
fn merge(reports: Vec<Report>) -> Report {
    let mut reports = reports.into_iter();
    let mut merged = reports.next().expect("at least one tenant is probed");
    for report in reports {
        merged.config.writes += report.config.writes;
        merged.elapsed = merged.elapsed.max(report.elapsed);
        merged.ack.merge(&report.ack);
        merged.read.merge(&report.read);
        for surface in 0..SURFACES {
            merged.visible[surface].merge(&report.visible[surface]);
            merged.unseen[surface] += report.unseen[surface];
        }
        merged.reads += report.reads;
        merged.violations += report.violations;
    }
    merged
}
