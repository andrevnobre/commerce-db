//! `stack`: the code around the typical stack's containers.
//!
//! ```text
//! stack export [--products N] [--per-category N] [--seed N]   > catalog.jsonl
//! stack load --postgres URL [FILE]                            (FILE or stdin)
//! stack sync --postgres URL --kafka HOSTS --elasticsearch URL
//!            [--group G] [--topic-prefix P] [--index I] [--max-batch N]
//! stack wait-indexed --elasticsearch URL --count N [--index I] [--timeout SECONDS]
//! stack serve [--listen ADDR] [--policy median|tuned] [--ttl SECONDS]
//!             [--postgres URL] [--redis URL] [--elasticsearch URL]
//! ```
//!
//! `serve` answers the storefront backend's calls over HTTP
//! ([`stack::serve`]); by default it listens on 127.0.0.1:8090 and reaches
//! the stack as `stack/run.sh` starts it.

use std::io::{BufReader, stdin, stdout};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use stack::app::{self, App, Policy};
use stack::{export, file, load, serve, sync};

const USAGE: &str = "usage: stack export [--products N] [--per-category N] [--seed N]
       stack load --postgres URL [FILE]
       stack sync --postgres URL --kafka HOSTS --elasticsearch URL [--group G] \
[--topic-prefix P] [--index I] [--max-batch N]
       stack wait-indexed --elasticsearch URL --count N [--index I] [--timeout SECONDS]
       stack serve [--listen ADDR] [--policy median|tuned] [--ttl SECONDS] [--postgres URL] \
[--redis URL] [--elasticsearch URL]";

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("stack: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(main_with(std::env::args().skip(1).collect())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("stack: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Flags as `--name value` pairs, and the arguments that are not flags.
struct Args {
    flags: Vec<(String, String)>,
    rest: Vec<String>,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
        let mut flags = Vec::new();
        let mut rest = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "-h" || arg == "--help" {
                return Err(USAGE.to_owned());
            }
            if let Some(name) = arg.strip_prefix("--") {
                let value = args
                    .next()
                    .ok_or_else(|| format!("--{name} needs a value\n{USAGE}"))?;
                flags.push((name.to_owned(), value));
            } else {
                rest.push(arg);
            }
        }
        Ok(Args { flags, rest })
    }

    fn take(&mut self, name: &str) -> Option<String> {
        let at = self.flags.iter().position(|(n, _)| n == name)?;
        Some(self.flags.remove(at).1)
    }

    fn need(&mut self, name: &str) -> Result<String, String> {
        self.take(name)
            .ok_or_else(|| format!("--{name} is required\n{USAGE}"))
    }

    fn number<T: FromStr>(&mut self, name: &str, default: T) -> Result<T, String> {
        match self.take(name) {
            None => Ok(default),
            Some(value) => value
                .parse()
                .map_err(|_| format!("--{name}: not a number: {value}")),
        }
    }

    fn done(self) -> Result<(), String> {
        match self.flags.first() {
            Some((name, _)) => Err(format!("unknown argument --{name}\n{USAGE}")),
            None => Ok(()),
        }
    }
}

async fn main_with(args: Vec<String>) -> Result<(), String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(USAGE)?;
    let mut args = Args::parse(args)?;
    match command.as_str() {
        "export" => {
            let defaults = bench::Config::default();
            let config = bench::Config {
                products: args.number("products", defaults.products)?,
                per_category: args.number("per-category", defaults.per_category)?,
                seed: args.number("seed", defaults.seed)?,
                ..defaults
            };
            args.done()?;
            let lines = export::export(&config).map_err(|e| e.to_string())?;
            file::write(&lines, stdout().lock()).map_err(|e| e.to_string())
        }
        "load" => {
            let url = args.need("postgres")?;
            let path = args.rest.first().cloned();
            args.done()?;
            let lines = match path {
                Some(path) => {
                    let f = std::fs::File::open(&path).map_err(|e| format!("{path}: {e}"))?;
                    file::read(BufReader::new(f))
                }
                None => file::read(stdin().lock()),
            }
            .map_err(|e| e.to_string())?;
            let started = std::time::Instant::now();
            let loaded = load::load(&url, &lines).await.map_err(|e| e.to_string())?;
            println!(
                "loaded {} products, {} variants, {} categories in {:.1} s",
                loaded.products,
                loaded.variants,
                loaded.categories,
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
        "sync" => {
            let config = sync::Config {
                postgres: args.need("postgres")?,
                kafka: args.need("kafka")?,
                elasticsearch: args.need("elasticsearch")?,
                group: args.take("group").unwrap_or_else(|| "stack-sync".into()),
                topic_prefix: args.take("topic-prefix").unwrap_or_else(|| "stack".into()),
                index: args.take("index").unwrap_or_else(|| "products".into()),
                max_batch: args.number("max-batch", 1_000)?,
            };
            args.done()?;
            sync::run(&config).await.map_err(|e| e.to_string())
        }
        "wait-indexed" => {
            let elasticsearch = args.need("elasticsearch")?;
            let count = args.number("count", 0u64)?;
            let index = args.take("index").unwrap_or_else(|| "products".into());
            let timeout = args.number("timeout", 600u64)?;
            args.done()?;
            let took =
                sync::wait_indexed(&elasticsearch, &index, count, Duration::from_secs(timeout))
                    .await
                    .map_err(|e| e.to_string())?;
            println!(
                "{count} documents indexed after {:.1} s",
                took.as_secs_f64()
            );
            Ok(())
        }
        "serve" => {
            let policy = match args.take("policy").as_deref() {
                None | Some("tuned") => Policy::Tuned,
                Some("median") => Policy::Median,
                Some(other) => return Err(format!("--policy: median or tuned, not {other}")),
            };
            let mut config = app::Config::local(policy);
            config.ttl = Duration::from_secs(args.number("ttl", config.ttl.as_secs())?);
            if let Some(url) = args.take("postgres") {
                config.postgres = url;
            }
            if let Some(url) = args.take("redis") {
                config.redis = url;
            }
            if let Some(url) = args.take("elasticsearch") {
                config.elasticsearch = url;
            }
            let listen = args
                .take("listen")
                .unwrap_or_else(|| "127.0.0.1:8090".into());
            args.done()?;
            let app = App::connect(config).await.map_err(|e| e.to_string())?;
            serve::serve(app, &listen).await.map_err(|e| e.to_string())
        }
        _ => Err(format!("unknown command {command}\n{USAGE}")),
    }
}
