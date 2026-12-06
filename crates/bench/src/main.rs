//! `bench`: records a generated catalog's writes, replays them into a
//! storage implementation, and prints what it cost.
//!
//! ```text
//! bench [--storage log|lsm] [--products N] [--per-category N] [--updates N]
//!       [--reads N] [--scans N] [--scan-len N] [--seed N] [--dir PATH] [--json]
//! ```
//!
//! Without `--dir` the storage goes in a new directory under the system's
//! temporary directory, removed afterwards; with it, in `PATH`, which must
//! be empty and is kept. Build with `--release`: a debug build measures the
//! compiler's checks.

use std::alloc::System;
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

use bench::{Config, Subject, record, run};
use stats_alloc::{INSTRUMENTED_SYSTEM, StatsAlloc};
use storage::{LogStorage, LsmStorage};

/// Counts every allocation, so the report can say how much memory the open
/// storage holds.
#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const USAGE: &str = "usage: bench [--storage log|lsm] [--products N] [--per-category N] \
                     [--updates N] [--reads N] [--scans N] [--scan-len N] [--seed N] \
                     [--dir PATH] [--json]";

/// Bytes allocated and not yet freed. `stats_alloc` already counts what a
/// reallocation grows or shrinks in `bytes_allocated` and
/// `bytes_deallocated`; `bytes_reallocated` is the same change again, and
/// adding it counted every growth twice (found in #81).
fn heap() -> u64 {
    let stats = GLOBAL.stats();
    let live = stats.bytes_allocated as i128 - stats.bytes_deallocated as i128;
    u64::try_from(live).unwrap_or(0)
}

fn main() -> ExitCode {
    match main_with(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("bench: {message}");
            ExitCode::FAILURE
        }
    }
}

fn main_with(args: Vec<String>) -> Result<(), String> {
    let mut config = Config {
        heap: Some(heap),
        ..Config::default()
    };
    let mut dir = None;
    let mut json = false;
    let mut subject = "log".to_owned();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--storage" => subject = value()?,
            "--products" => config.products = parse(&flag, &value()?)?,
            "--per-category" => config.per_category = parse(&flag, &value()?)?,
            "--updates" => config.updates = parse(&flag, &value()?)?,
            "--reads" => config.reads = parse(&flag, &value()?)?,
            "--scans" => config.scans = parse(&flag, &value()?)?,
            "--scan-len" => config.scan_len = parse(&flag, &value()?)?,
            "--seed" => config.seed = parse(&flag, &value()?)?,
            "--dir" => dir = Some(PathBuf::from(value()?)),
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag}\n{USAGE}")),
        }
    }
    match subject.as_str() {
        "log" => measure::<LogStorage>(&config, dir, json),
        "lsm" => measure::<LsmStorage>(&config, dir, json),
        _ => Err(format!("unknown storage {subject}; known: log, lsm")),
    }
}

fn measure<S: Subject>(config: &Config, dir: Option<PathBuf>, json: bool) -> Result<(), String> {
    eprintln!("bench: generating {} products…", config.products);
    let recording = record(config).map_err(|e| e.to_string())?;
    let (dir, temporary) = match dir {
        Some(dir) => (dir, false),
        None => (
            std::env::temp_dir().join(format!("commerce-db-bench-{}", std::process::id())),
            true,
        ),
    };
    eprintln!("bench: replaying into {} at {}…", S::NAME, dir.display());
    let report = run::<S>(&recording, &dir, config);
    if temporary {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let report = report.map_err(|e| e.to_string())?;
    if json {
        println!("{}", report.to_json());
    } else {
        println!("{report}");
    }
    Ok(())
}

fn parse<T: FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: {value:?} is not a valid value"))
}
