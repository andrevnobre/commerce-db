//! `compare`: the comparison benchmark's commands.
//!
//! ```text
//! compare export [--products N] [--per-category N]          > probe.jsonl
//! compare load-engine --endpoint URL --tenant T [FILE]        (FILE or stdin)
//! compare probe --target engine --endpoint URL --tenant T
//!               [--products N] [--per-category N] [--writes N] [--rate X]
//!               [--readers N] [--skew X] [--seed N] [--cap SECONDS]
//!               [--look-first MS] [--look-share X] [--lookers N] [--json]
//! ```
//!
//! `export` writes the probe's catalog as a catalog file, which loads both
//! the engine (`load-engine`) and the stack (`stack load`). The engine's
//! credential is read from `COMMERCEDB_TOKEN`. `probe` checks that the
//! target holds the catalog as loaded, then runs the probe and prints its
//! report; the catalog flags must be those the file was exported with.
//! Build with `--release`.

use std::io::{BufReader, stdin, stdout};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use compare::engine::{self, Grpc, Server};
use probe::{Config, Look};

const USAGE: &str = "usage: compare export [--products N] [--per-category N]
       compare load-engine --endpoint URL --tenant T [FILE]
       compare probe --target engine --endpoint URL --tenant T [--products N] \
[--per-category N] [--writes N] [--rate X] [--readers N] [--skew X] [--seed N] \
[--cap SECONDS] [--look-first MS] [--look-share X] [--lookers N] [--json]
The engine's credential is read from COMMERCEDB_TOKEN.";

/// Products whose five surfaces are checked before a run.
const CHECKED: usize = 200;

fn main() -> ExitCode {
    match main_with(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("compare: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The defaults across a network: a catalog the size of the storage
/// benchmark's, a minute of writes at a storefront's pace, and the
/// network schedule of looks.
fn network_defaults() -> Config {
    Config {
        products: 10_000,
        per_category: 24,
        writes: 3_000,
        rate: 50.0,
        readers: 4,
        cap: Duration::from_secs(120),
        look: Look::NETWORK,
        lookers: 4,
        ..Config::default()
    }
}

fn main_with(args: Vec<String>) -> Result<(), String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(USAGE)?;
    let mut config = network_defaults();
    let mut endpoint = "http://127.0.0.1:50051".to_owned();
    let mut tenant = None;
    let mut target = None;
    let mut json = false;
    let mut file = None;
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
            "--cap" => config.cap = Duration::from_secs_f64(parse(&flag, &value()?)?),
            "--look-first" => {
                config.look.first = Duration::from_secs_f64(parse::<f64>(&flag, &value()?)? / 1e3);
            }
            "--look-share" => config.look.share = parse(&flag, &value()?)?,
            "--lookers" => config.lookers = parse(&flag, &value()?)?,
            "--endpoint" => endpoint = value()?,
            "--tenant" => tenant = Some(value()?),
            "--target" => target = Some(value()?),
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ if !flag.starts_with("--") => file = Some(flag),
            _ => return Err(format!("unknown argument {flag}\n{USAGE}")),
        }
    }
    let server = |tenant: Option<String>| -> Result<Server, String> {
        Ok(Server {
            endpoint: endpoint.clone(),
            token: std::env::var("COMMERCEDB_TOKEN")
                .map_err(|_| "set COMMERCEDB_TOKEN to the engine's credential".to_owned())?,
            tenant: tenant.ok_or_else(|| format!("--tenant is required\n{USAGE}"))?,
        })
    };
    match command.as_str() {
        "export" => {
            let lines = compare::catalog::probe_catalog(&config).map_err(|e| e.to_string())?;
            stack::file::write(&lines, stdout().lock()).map_err(|e| e.to_string())
        }
        "load-engine" => {
            let server = server(tenant)?;
            let lines = match file {
                Some(path) => {
                    let f = std::fs::File::open(&path).map_err(|e| format!("{path}: {e}"))?;
                    stack::file::read(BufReader::new(f))
                }
                None => stack::file::read(stdin().lock()),
            }
            .map_err(|e| e.to_string())?;
            let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            let started = std::time::Instant::now();
            let loaded = runtime
                .block_on(engine::load(&server, &lines))
                .map_err(|e| e.to_string())?;
            println!(
                "loaded {} products into tenant {} in {} chunks, {:.1} s",
                loaded.products,
                server.tenant,
                loaded.chunks,
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
        "probe" => {
            let report = match target.as_deref() {
                Some("engine") => {
                    let target =
                        Grpc::connect(&server(tenant)?, &config).map_err(|e| e.to_string())?;
                    run(&target, &config)?
                }
                Some(other) => return Err(format!("unknown target {other}; known: engine")),
                None => return Err(format!("--target is required\n{USAGE}")),
            };
            if json {
                println!("{}", report.to_json());
            } else {
                println!("{report}");
            }
            Ok(())
        }
        _ => Err(format!("unknown command {command}\n{USAGE}")),
    }
}

/// Checks the target holds the catalog as loaded, then runs the probe.
fn run<T: probe::Target>(target: &T, config: &Config) -> Result<probe::Report, String> {
    let checked = probe::check_loaded(target, config, CHECKED).map_err(|e| e.to_string())?;
    eprintln!(
        "compare: {checked} products checked: all five surfaces show the loaded price; \
         running the probe"
    );
    probe::measure_on(target, config).map_err(|e| e.to_string())
}

fn parse<T: FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: cannot read {value:?}"))
}
