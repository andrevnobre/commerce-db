//! `commerce-db`: serves the engine over gRPC.
//!
//! ```text
//! commerce-db [--listen ADDR] [--dir PATH] [--allow-plaintext]
//! commerce-db [--dir PATH] --backup-dir PATH [--backup-every SECS] [--backup-keep N]
//!             [--backup-store s3://BUCKET/PREFIX]
//! commerce-db restore --from BACKUP_DIR --to NEW_DIR
//! ```
//!
//! Listens on 127.0.0.1:50051 by default. Without `--dir` the catalog lives
//! in memory and is lost on exit; with it, in an LSM storage in `PATH`. A
//! directory written by v0.2.0 is refused: load its data again.
//!
//! With `--backup-store`, each scheduled backup is also uploaded to that S3
//! bucket and prefix, and the bucket keeps the same number of backups. The
//! credentials and the region come from the standard AWS environment
//! variables (`AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`).
//!
//! Every call needs a credential. On a server with none yet, the first —
//! admin over every tenant — is `COMMERCEDB_TOKEN` if set (at least 32
//! bytes), otherwise a new token printed once. The server speaks plaintext:
//! TLS belongs to a proxy in front of it, so it listens only on a loopback
//! address unless `--allow-plaintext` says that is meant.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use catalog::Catalog;
use server::{Bootstrap, Service, bind};
use shapes::{Budget, Engine};
use storage::{AfterTick, BackupSchedule, Dir, LsmStorage, MemoryStorage, Storage};

const USAGE: &str = "usage: commerce-db [--listen ADDR] [--dir PATH] [--allow-plaintext] \
                     [--answer-memory MIB] [--backup-dir PATH [--backup-every SECS] [--backup-keep N] \
                     [--backup-store s3://BUCKET/PREFIX]]";

/// How many scheduled backups are kept when `--backup-keep` is not given.
const DEFAULT_BACKUPS_KEPT: usize = 7;

#[tokio::main]
async fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("commerce-db: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Vec<String>) -> Result<(), String> {
    if args.first().map(String::as_str) == Some("restore") {
        return server::restore::run(&args[1..]);
    }
    let mut listen: SocketAddr = "127.0.0.1:50051".parse().expect("a valid address");
    let mut dir = None;
    let mut plaintext = false;
    let mut budget = Budget::default();
    let mut backup_dir = None;
    let mut backup_every = None;
    let mut backup_keep = None;
    let mut backup_store = None;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--listen" => {
                let addr = value()?;
                listen = addr
                    .parse()
                    .map_err(|_| format!("--listen: cannot read {addr:?}"))?;
            }
            "--dir" => dir = Some(value()?),
            "--allow-plaintext" => plaintext = true,
            // Every tenant's kept answers together, in MiB.
            "--answer-memory" => {
                let mib = value()?;
                budget.answer_bytes_total = mib
                    .parse::<usize>()
                    .ok()
                    .and_then(|mib| mib.checked_mul(1 << 20))
                    .ok_or_else(|| format!("--answer-memory: cannot read {mib:?} MiB"))?;
            }
            // Scheduled backups go into this directory, one new directory each.
            "--backup-dir" => backup_dir = Some(value()?),
            "--backup-every" => {
                let secs = value()?;
                backup_every = Some(
                    secs.parse::<u64>()
                        .ok()
                        .filter(|secs| *secs >= 1)
                        .ok_or_else(|| format!("--backup-every: cannot read {secs:?} seconds"))?,
                );
            }
            "--backup-store" => backup_store = Some(value()?),
            "--backup-keep" => {
                let count = value()?;
                backup_keep = Some(
                    count
                        .parse::<usize>()
                        .ok()
                        .filter(|count| *count >= 1)
                        .ok_or_else(|| format!("--backup-keep: cannot read {count:?} backups"))?,
                );
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag:?}\n{USAGE}")),
        }
    }
    if backup_dir.is_some() && dir.is_none() {
        return Err(format!(
            "--backup-dir backs up a --dir, and there is none\n{USAGE}"
        ));
    }
    if backup_every.is_some() && backup_dir.is_none() {
        return Err(format!("--backup-every needs --backup-dir\n{USAGE}"));
    }
    if backup_keep.is_some() && backup_dir.is_none() {
        return Err(format!("--backup-keep needs --backup-dir\n{USAGE}"));
    }
    if backup_store.is_some() && backup_dir.is_none() {
        return Err(format!("--backup-store needs --backup-dir\n{USAGE}"));
    }
    if !listen.ip().is_loopback() && !plaintext {
        return Err(format!(
            "{listen} is not a loopback address: credentials would cross the network \
             in plaintext. Put a TLS proxy in front and pass --allow-plaintext."
        ));
    }
    let (listener, bound) = bind(listen)
        .await
        .map_err(|error| format!("{listen}: {error}"))?;
    let token = std::env::var("COMMERCEDB_TOKEN").ok();
    let served = match dir {
        None => {
            let service = start(MemoryStorage::new(), budget, token.as_deref())?;
            eprintln!("commerce-db: serving on {bound}, in memory: nothing survives exit");
            service.serve(listener).await
        }
        Some(dir) => {
            let mut storage = LsmStorage::open(&dir).map_err(|error| format!("{dir}: {error}"))?;
            if let Some(root) = &backup_dir {
                let every = Duration::from_secs(backup_every.unwrap_or(3600));
                let keep = backup_keep.unwrap_or(DEFAULT_BACKUPS_KEPT);
                let after_tick = match &backup_store {
                    None => None,
                    Some(url) => Some(upload_hook(url, keep)?),
                };
                storage
                    .schedule_backups(BackupSchedule {
                        into: Dir::real(root),
                        every,
                        keep,
                        after_tick,
                    })
                    .map_err(|error| format!("{root}: {error}"))?;
                eprintln!(
                    "commerce-db: backing up into {root} every {}s",
                    every.as_secs()
                );
            }
            let service = start(storage, budget, token.as_deref())?;
            eprintln!("commerce-db: serving on {bound}, from {dir}");
            service.serve(listener).await
        }
    };
    served.map_err(|error| error.to_string())
}

/// What runs after each scheduled backup: uploads the finished local backups
/// the bucket lacks, and keeps `keep` of them there.
fn upload_hook(url: &str, keep: usize) -> Result<AfterTick, String> {
    let remote = offsite::Remote::from_url(url).map_err(|error| format!("{url}: {error}"))?;
    Ok(Arc::new(move |root: &Dir| {
        remote
            .sync(root.path(), keep)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }))
}

/// A service on `storage`, with its first credential made if it has none.
fn start<S: Storage + 'static>(
    storage: S,
    budget: Budget,
    token: Option<&str>,
) -> Result<Service<S>, String> {
    let catalog = Catalog::new(storage);
    catalog
        .check_index_format()
        .map_err(|error| format!("the data directory: {error}"))?;
    let service = Service::new(Engine::with_budget(catalog, budget));
    match service
        .bootstrap(token)
        .map_err(|error| format!("the first credential: {error}"))?
    {
        Bootstrap::Existing => {}
        Bootstrap::Given => {
            eprintln!("commerce-db: first admin credential: the token in COMMERCEDB_TOKEN");
        }
        Bootstrap::Made(token) => eprintln!(
            "commerce-db: first admin credential, shown only now — keep it, \
             make narrower ones with it, then revoke it:\n\n    {token}\n"
        ),
    }
    Ok(service)
}
