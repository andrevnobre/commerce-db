//! `commerce-db`: serves the engine over gRPC.
//!
//! ```text
//! commerce-db [--listen ADDR] [--dir PATH] [--allow-plaintext]
//! commerce-db restore --from BACKUP_DIR --to NEW_DIR
//! ```
//!
//! Listens on 127.0.0.1:50051 by default. Without `--dir` the catalog lives
//! in memory and is lost on exit; with it, in an LSM storage in `PATH`. A
//! directory written by v0.2.0 is refused: load its data again.
//!
//! Every call needs a credential. On a server with none yet, the first —
//! admin over every tenant — is `COMMERCEDB_TOKEN` if set (at least 32
//! bytes), otherwise a new token printed once. The server speaks plaintext:
//! TLS belongs to a proxy in front of it, so it listens only on a loopback
//! address unless `--allow-plaintext` says that is meant.

use std::net::SocketAddr;
use std::process::ExitCode;

use catalog::Catalog;
use server::{Bootstrap, Service, bind};
use shapes::{Budget, Engine};
use storage::{LsmStorage, MemoryStorage, Storage};

const USAGE: &str = "usage: commerce-db [--listen ADDR] [--dir PATH] [--allow-plaintext] \
                     [--answer-memory MIB]";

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
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag:?}\n{USAGE}")),
        }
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
            let storage = LsmStorage::open(&dir).map_err(|error| format!("{dir}: {error}"))?;
            let service = start(storage, budget, token.as_deref())?;
            eprintln!("commerce-db: serving on {bound}, from {dir}");
            service.serve(listener).await
        }
    };
    served.map_err(|error| error.to_string())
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
