//! `probe`: runs the write-to-visible probe and prints its report.
//!
//! ```text
//! probe [--products N] [--per-category N] [--writes N] [--rate N]
//!       [--readers N] [--skew X] [--seed N] [--budget N]
//!       [--import N] [--import-chunk N]
//!       [--dir PATH] [--json]
//! ```
//!
//! Without `--dir` the catalog is in memory; with it, in an LSM storage in `PATH`,
//! which must not hold another catalog. Build with `--release`: a debug
//! build measures the compiler's checks.

use std::process::ExitCode;
use std::str::FromStr;

use probe::{Config, run};
use storage::{LsmStorage, MemoryStorage};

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
