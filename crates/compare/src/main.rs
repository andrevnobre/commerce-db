//! `compare`: the comparison benchmark's commands.
//!
//! ```text
//! compare export [--products N] [--per-category N]          > probe.jsonl
//! compare load-engine --endpoint URL --tenant T [--max-answers N --max-answer-mib N] [FILE]
//! compare probe --target engine|stack [--endpoint URL --tenant T]
//!               [--policy median|tuned] [--ttl SECONDS]
//!               [--products N] [--per-category N] [--writes N] [--rate X]
//!               [--readers N] [--skew X] [--seed N] [--cap SECONDS]
//!               [--look-first MS] [--look-share X] [--lookers N]
//!               [--writers N] [--warmup SECONDS] [--json]
//!               [--kill CMD --start CMD [--fault-at SECONDS] [--fault-for SECONDS]]
//! compare agree --endpoint URL --tenant T [--policy P] [--sample N] FILE
//! compare speed --target engine|stack|null [--endpoint URL --tenant T] [--policy P]
//!               [--ops page,listing,related,facets,search,write] [--mode warm|cold]
//!               [--clients 1,4,16,64,256] [--seconds S] [--reset CMD] [--json] FILE
//! ```
//!
//! `export` writes the probe's catalog as a catalog file, which loads both
//! the engine (`load-engine`) and the stack (`stack/run.sh load FILE`).
//! The engine's credential is read from `COMMERCEDB_TOKEN`. `probe` checks
//! that the target holds the catalog as loaded, then runs the probe and
//! prints its report; the catalog flags must be those the file was
//! exported with, and the target freshly loaded. `agree` compares the
//! engine's tenant with the stack, both loaded from FILE, surface by
//! surface, and fails on any difference. `speed` measures read speed and
//! write cost in a closed loop ([`compare::speed`]) on FILE's catalog;
//! a cold run runs `--reset` before each level, then waits for the
//! target to answer. Build with `--release`.
//!
//! With `--kill` and `--start`, `probe` runs the kill command `--fault-at`
//! seconds after the first write (default 30), and the start command
//! `--fault-for` seconds later (default 0: a restart), counting failed
//! calls rather than stopping at the first.

use std::io::{BufReader, stdin, stdout};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use compare::engine::{self, Grpc, Server};
use compare::typical::Stack;
use probe::{Config, Look};
use stack::app::{self, Policy};

const USAGE: &str = "usage: compare export [--products N] [--per-category N]
       compare load-engine --endpoint URL --tenant T [FILE]
       compare probe --target engine|stack [--endpoint URL --tenant T] \
[--policy median|tuned] [--ttl SECONDS] [--products N] [--per-category N] [--writes N] \
[--rate X] [--readers N] [--skew X] [--seed N] [--cap SECONDS] [--look-first MS] \
[--look-share X] [--lookers N] [--writers N] [--warmup SECONDS] [--json] \
[--kill CMD --start CMD [--fault-at SECONDS] [--fault-for SECONDS]]
       compare agree --endpoint URL --tenant T [--policy median|tuned] [--sample N] FILE
       compare speed --target engine|stack|null [--endpoint URL --tenant T] [--policy P] \
[--ops page,listing,related,facets,search,write] [--mode warm|cold] [--clients 1,4,16,64,256] \
[--seconds S] [--reset CMD] [--json] FILE
       compare quality --target engine|elasticsearch [--endpoint URL --tenant T] \
[--es URL] [--index NAME] [--operator and|or] [--analyzer standard|english] [--load CATALOG] \
[--json] JUDGMENTS
       compare resources --parts NAME[:DATA_DIR],... [--label TEXT] [--run CMD | --seconds S] [--json]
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
        // Five minutes at 50 a second: one whole TTL of the stack, so the
        // writes meet cached answers of every age, not one phase of their
        // expiry.
        writes: 15_000,
        rate: 50.0,
        readers: 4,
        // Longer than the stack's TTL, so an answer left to expire is
        // measured rather than cut off.
        cap: Duration::from_secs(360),
        look: Look::NETWORK,
        lookers: 4,
        // Long enough for readers to fill the caches before the writes.
        warmup: Duration::from_secs(30),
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
    let mut policy = Policy::Median;
    let mut ttl = None;
    let mut sample = 200;
    let (mut kill, mut start) = (None, None);
    let mut fault_at = Duration::from_secs(30);
    let mut fault_for = Duration::ZERO;
    let (mut max_answers, mut max_answer_mib) = (None, None);
    let mut ops = vec!["page", "listing", "related", "facets", "search"]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    let mut mode = compare::speed::Mode::Warm;
    let mut levels: Vec<usize> = vec![1, 4, 16, 64, 256];
    let mut seconds = 10.0;
    let mut reset = None;
    let mut es_url = "http://127.0.0.1:9200".to_owned();
    let mut index = "esci".to_owned();
    let mut operator = compare::quality::Operator::Or;
    let mut analyzer = "standard".to_owned();
    let mut load = None;
    let mut parts = Vec::new();
    let mut label = String::new();
    let mut run_command = None;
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
            "--writers" => config.writers = parse(&flag, &value()?)?,
            "--warmup" => config.warmup = Duration::from_secs_f64(parse(&flag, &value()?)?),
            "--max-answers" => max_answers = Some(parse::<u64>(&flag, &value()?)?),
            "--max-answer-mib" => max_answer_mib = Some(parse::<u64>(&flag, &value()?)?),
            "--ops" => ops = value()?.split(',').map(String::from).collect(),
            "--mode" => {
                mode = match value()?.as_str() {
                    "warm" => compare::speed::Mode::Warm,
                    "cold" => compare::speed::Mode::Cold,
                    other => return Err(format!("unknown mode {other}; known: warm, cold")),
                }
            }
            "--clients" => {
                levels = value()?
                    .split(',')
                    .map(|n| parse(&flag, n))
                    .collect::<Result<_, _>>()?;
            }
            "--seconds" => seconds = parse(&flag, &value()?)?,
            "--reset" => reset = Some(value()?),
            "--es" => es_url = value()?,
            "--index" => index = value()?,
            "--operator" => {
                operator = match value()?.as_str() {
                    "and" => compare::quality::Operator::And,
                    "or" => compare::quality::Operator::Or,
                    other => return Err(format!("unknown operator {other}; known: and, or")),
                }
            }
            "--analyzer" => analyzer = value()?,
            "--load" => load = Some(value()?),
            "--parts" => {
                parts = value()?
                    .split(',')
                    .map(compare::resources::Part::parse)
                    .collect();
            }
            "--label" => label = value()?,
            "--run" => run_command = Some(value()?),
            "--kill" => kill = Some(value()?),
            "--start" => start = Some(value()?),
            "--fault-at" => fault_at = Duration::from_secs_f64(parse(&flag, &value()?)?),
            "--fault-for" => fault_for = Duration::from_secs_f64(parse(&flag, &value()?)?),
            "--endpoint" => endpoint = value()?,
            "--tenant" => tenant = Some(value()?),
            "--target" => target = Some(value()?),
            "--policy" => {
                policy = match value()?.as_str() {
                    "median" => Policy::Median,
                    "tuned" => Policy::Tuned,
                    other => return Err(format!("unknown policy {other}; known: median, tuned")),
                }
            }
            "--ttl" => ttl = Some(Duration::from_secs(parse(&flag, &value()?)?)),
            "--sample" => sample = parse(&flag, &value()?)?,
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ if !flag.starts_with("--") => file = Some(flag),
            _ => return Err(format!("unknown argument {flag}\n{USAGE}")),
        }
    }
    config.fault = match (kill, start) {
        (Some(kill), Some(start)) => Some(probe::Fault {
            at: fault_at,
            outage: fault_for,
            kill,
            start,
        }),
        (None, None) => None,
        _ => return Err(format!("--kill and --start go together\n{USAGE}")),
    };
    let backend = || {
        let mut config = app::Config::local(policy);
        if let Some(ttl) = ttl {
            config.ttl = ttl;
        }
        config
    };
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
            if max_answers.is_some() || max_answer_mib.is_some() {
                let answers = max_answers.unwrap_or(10_000);
                let bytes = max_answer_mib.unwrap_or(64) << 20;
                runtime
                    .block_on(engine::keep_answers(&server, answers, bytes))
                    .map_err(|e| e.to_string())?;
                println!(
                    "tenant {} keeps up to {answers} answers, {bytes} bytes",
                    server.tenant
                );
            }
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
                Some("stack") => {
                    let target = Stack::connect(backend(), &config).map_err(|e| e.to_string())?;
                    run(&target, &config)?
                }
                Some(other) => return Err(format!("unknown target {other}; known: engine, stack")),
                None => return Err(format!("--target is required\n{USAGE}")),
            };
            if json {
                println!("{}", report.to_json());
            } else {
                println!("{report}");
            }
            Ok(())
        }
        "speed" => {
            use compare::speed::{self, Items, Op, Target};
            use std::sync::Arc;
            let path = file.ok_or_else(|| format!("speed needs the catalog file\n{USAGE}"))?;
            let f = std::fs::File::open(&path).map_err(|e| format!("{path}: {e}"))?;
            let lines = stack::file::read(BufReader::new(f)).map_err(|e| e.to_string())?;
            let items = Arc::new(Items::of(&lines));
            let ops: Vec<Op> = ops
                .iter()
                .map(|name| Op::parse(name).ok_or_else(|| format!("unknown op {name}")))
                .collect::<Result<_, _>>()?;
            let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            let report = runtime.block_on(async {
                let target = Arc::new(match target.as_deref() {
                    Some("engine") => Target::engine(&server(tenant)?)
                        .await
                        .map_err(|e| e.to_string())?,
                    Some("stack") => Target::Stack(
                        app::App::connect(backend())
                            .await
                            .map_err(|e| e.to_string())?,
                    ),
                    Some("null") => Target::Null,
                    Some(other) => {
                        return Err(format!(
                            "unknown target {other}; known: engine, stack, null"
                        ));
                    }
                    None => return Err(format!("--target is required\n{USAGE}")),
                });
                let duration = Duration::from_secs_f64(seconds);
                let mut measured = Vec::new();
                for op in ops {
                    let mut done = Vec::new();
                    if op != Op::Write && mode == speed::Mode::Warm {
                        speed::prefill(&target, &items, op)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    for &clients in &levels {
                        if op != Op::Write && mode == speed::Mode::Cold {
                            if let Some(reset) = &reset {
                                run_shell(reset)?;
                            }
                            ready(&target).await?;
                        }
                        let level = speed::level(&target, &items, op, mode, clients, duration, 1)
                            .await
                            .map_err(|e| e.to_string())?;
                        eprintln!(
                            "compare: {} {} clients: {:.0}/s",
                            op.name(),
                            clients,
                            level.throughput()
                        );
                        done.push(level);
                    }
                    measured.push((op, done));
                }
                Ok::<_, String>(speed::Report {
                    target: target.name(),
                    mode,
                    ops: measured,
                })
            })?;
            if json {
                println!("{}", report.to_json());
            } else {
                println!("{report}");
            }
            Ok(())
        }
        "agree" => {
            let server = server(tenant)?;
            let path = file.ok_or_else(|| format!("agree needs the catalog file\n{USAGE}"))?;
            let f = std::fs::File::open(&path).map_err(|e| format!("{path}: {e}"))?;
            let lines = stack::file::read(BufReader::new(f)).map_err(|e| e.to_string())?;
            let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            let agreement = runtime
                .block_on(async {
                    let app = app::App::connect(backend()).await?;
                    compare::agree::agree(&server, &app, &lines, sample).await
                })
                .map_err(|e| e.to_string())?;
            for (surface, compared) in agreement.compared {
                println!("{surface:<8} {compared:>6} answers compared");
            }
            for difference in &agreement.differences {
                println!("{difference}");
            }
            match agreement.differing {
                0 => {
                    println!("the engine and the stack agree on every answer compared");
                    Ok(())
                }
                n => Err(format!("{n} answers differ")),
            }
        }
        "quality" => {
            use compare::quality::{self, Judged, Operator, Target};
            let path = file.ok_or_else(|| format!("quality needs the judgments\n{USAGE}"))?;
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
            let judged = Judged::read(&text).map_err(|e| e.to_string())?;
            let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            let report = runtime.block_on(async {
                let (mut target, name) = match target.as_deref() {
                    Some("engine") => {
                        let server = server(tenant)?;
                        let clients = engine::Clients::connect(&server)
                            .await
                            .map_err(|e| e.to_string())?;
                        let target = Target::Engine {
                            clients: Box::new(clients),
                            tenant: server.tenant,
                        };
                        (target, "engine".to_owned())
                    }
                    Some("elasticsearch") => {
                        if let Some(path) = &load {
                            let f =
                                std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
                            let lines =
                                stack::file::read(BufReader::new(f)).map_err(|e| e.to_string())?;
                            let started = std::time::Instant::now();
                            let n = quality::es_load(&es_url, &index, &analyzer, &lines)
                                .await
                                .map_err(|e| e.to_string())?;
                            eprintln!(
                                "indexed {n} products into {index} ({analyzer}), {:.1} s",
                                started.elapsed().as_secs_f64()
                            );
                        }
                        let how = match operator {
                            Operator::And => "and",
                            Operator::Or => "or",
                        };
                        let target = Target::Elasticsearch {
                            url: es_url.clone(),
                            index: index.clone(),
                            operator,
                            http: reqwest::Client::new(),
                        };
                        (target, format!("elasticsearch {how}, index {index}"))
                    }
                    Some(other) => {
                        return Err(format!(
                            "unknown target {other}; known: engine, elasticsearch"
                        ));
                    }
                    None => return Err(format!("--target is required\n{USAGE}")),
                };
                let scored = quality::run(&mut target, &judged)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(quality::Report::of(name, scored))
            })?;
            if json {
                println!("{}", report.to_json());
            } else {
                println!("{report}");
            }
            Ok(())
        }
        "resources" => {
            if parts.is_empty() {
                return Err(format!("--parts is required\n{USAGE}"));
            }
            let report =
                compare::resources::measure(&label, &parts, run_command.as_deref(), seconds)
                    .map_err(|e| e.to_string())?;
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

/// Runs `command` with `sh -c`; an error if it fails.
fn run_shell(command: &str) -> Result<(), String> {
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .status()
        .map_err(|e| format!("{command}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command}: {status}"))
    }
}

/// Waits until `target` answers, after a reset: a search for a word no
/// product has, so that no measured answer is kept by asking.
async fn ready(target: &compare::speed::Target) -> Result<(), String> {
    let started = std::time::Instant::now();
    loop {
        match target.ready().await {
            Ok(()) => return Ok(()),
            Err(e) if started.elapsed() > Duration::from_secs(60) => {
                return Err(format!("the target did not answer after the reset: {e}"));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

fn parse<T: FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{flag}: cannot read {value:?}"))
}
