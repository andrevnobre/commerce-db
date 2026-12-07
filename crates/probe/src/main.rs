//! `probe`: runs the write-to-visible probe and prints its report.
//!
//! ```text
//! probe [--products N] [--per-category N] [--writes N] [--rate N]
//!       [--readers N] [--skew X] [--seed N] [--budget N]
//!       [--import N] [--import-chunk N]
//!       [--dir PATH] [--json]
//! probe neighbours [--tenants N] [--probed N] [--seconds X]
//!       [--small-products N] [--small-rate X] [--big-products N]
//!       [--big-rate X] [--big-readers N] [--big-import N] [--dir PATH] [--json]
//! ```
//!
//! Without `--dir` the catalog is in memory; with it, in an LSM storage in `PATH`,
//! which must not hold another catalog. Build with `--release`: a debug
//! build measures the compiler's checks.
//!
//! `neighbours` runs the neighbours benchmark (#81): small tenants alone,
//! then beside a big one, on LSM storages in `PATH/alone` and
//! `PATH/beside` — or in a new directory under the system's temporary
//! directory, removed afterwards.

use std::alloc::System;
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

use probe::{Config, Neighbours, run, run_neighbours};
use stats_alloc::{INSTRUMENTED_SYSTEM, StatsAlloc};
use storage::{LsmStorage, MemoryStorage};

/// Counts every allocation, so the neighbours benchmark can say what a
/// tenant costs.
#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Bytes allocated and not yet freed. `stats_alloc` already counts what a
/// reallocation grows or shrinks in `bytes_allocated` and
/// `bytes_deallocated`; `bytes_reallocated` is the same change again, and
/// adding it counted every growth twice (found in #81).
fn heap() -> u64 {
    let stats = GLOBAL.stats();
    let live = stats.bytes_allocated as i128 - stats.bytes_deallocated as i128;
    u64::try_from(live).unwrap_or(0)
}

const NEIGHBOURS_USAGE: &str = "usage: probe neighbours [--tenants N] [--probed N] [--seconds X] \
                                [--small-products N] [--small-rate X] [--big-products N] \
                                [--big-rate X] [--big-readers N] [--big-import N] \
                                [--answer-memory MIB] [--split] [--big-dir PATH] [--dir PATH] \
                                [--json]";

const USAGE: &str = "usage: probe [--products N] [--per-category N] [--writes N] [--rate N] \
                     [--readers N] [--skew X] [--seed N] [--budget N] [--import N] \
                     [--import-chunk N] [--dir PATH] [--json]";

fn main() -> ExitCode {
    match main_with(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("probe: {message}");
            ExitCode::FAILURE
        }
    }
}

fn main_with(args: Vec<String>) -> Result<(), String> {
    if args.first().map(String::as_str) == Some("neighbours") {
        return neighbours(args.into_iter().skip(1).collect());
    }
    let mut config = Config::default();
    let mut dir = None;
    let mut json = false;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--products" => config.products = parse(&flag, &value()?)?,
            "--per-category" => config.per_category = parse(&flag, &value()?)?,
            "--writes" => config.writes = parse(&flag, &value()?)?,
            "--rate" => config.rate = parse(&flag, &value()?)?,
            "--readers" => config.readers = parse(&flag, &value()?)?,
            "--skew" => config.skew = parse(&flag, &value()?)?,
            "--seed" => config.seed = parse(&flag, &value()?)?,
            "--budget" => config.budget.answers_per_tenant = parse(&flag, &value()?)?,
            "--import" => config.import = parse(&flag, &value()?)?,
            "--import-chunk" => config.import_chunk = parse(&flag, &value()?)?,
            "--dir" => dir = Some(value()?),
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag:?}\n{USAGE}")),
        }
    }
    let report = match dir {
        None => run(MemoryStorage::new(), &config),
        Some(dir) => {
            let storage = LsmStorage::open(&dir).map_err(|error| format!("{dir}: {error}"))?;
            run(storage, &config)
        }
    }
    .map_err(|error| error.to_string())?;
    if json {
        println!("{}", report.to_json());
    } else {
        println!("{report}");
    }
    if report.violations > 0 {
        return Err(format!(
            "{} stale reads after an acknowledgement",
            report.violations
        ));
    }
    Ok(())
}

fn parse<T: FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: cannot read {value:?}"))
}

fn neighbours(args: Vec<String>) -> Result<(), String> {
    let mut config = Neighbours::default();
    let mut dir = None;
    let mut json = false;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{flag} needs a value\n{NEIGHBOURS_USAGE}"))
        };
        match flag.as_str() {
            "--tenants" => config.tenants = parse(&flag, &value()?)?,
            "--probed" => config.probed = parse(&flag, &value()?)?,
            "--seconds" => config.seconds = parse(&flag, &value()?)?,
            "--small-products" => config.small.products = parse(&flag, &value()?)?,
            "--small-rate" => config.small.rate = parse(&flag, &value()?)?,
            "--big-products" => config.big.products = parse(&flag, &value()?)?,
            "--big-rate" => config.big.rate = parse(&flag, &value()?)?,
            "--big-readers" => config.big.readers = parse(&flag, &value()?)?,
            "--big-import" => config.big.import = parse(&flag, &value()?)?,
            "--split" => config.split = true,
            "--big-dir" => {
                config.split = true;
                config.big_dir = Some(PathBuf::from(value()?));
            }
            "--answer-memory" => {
                let mib: usize = parse(&flag, &value()?)?;
                config.small.budget.answer_bytes_total = mib << 20;
            }
            "--dir" => dir = Some(PathBuf::from(value()?)),
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{NEIGHBOURS_USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag:?}\n{NEIGHBOURS_USAGE}")),
        }
    }
    let (root, temporary) = match dir {
        Some(dir) => (dir, false),
        None => (
            std::env::temp_dir().join(format!("commerce-db-neighbours-{}", std::process::id())),
            true,
        ),
    };
    let report = run_neighbours(
        &root.join("alone"),
        &root.join("beside"),
        &config,
        Some(heap),
    );
    if temporary {
        let _ = std::fs::remove_dir_all(&root);
    }
    let report = report.map_err(|error| error.to_string())?;
    if json {
        println!("{}", report.to_json());
    } else {
        println!("{report}");
    }
    match report.violations() {
        0 => Ok(()),
        stale => Err(format!("{stale} stale reads after an acknowledgement")),
    }
}
