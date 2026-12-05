//! `commerce-db`: serves the engine over gRPC.
//!
//! ```text
//! commerce-db [--listen ADDR] [--dir PATH]
//! ```
//!
//! Listens on 127.0.0.1:50051 by default. Without `--dir` the catalog lives
//! in memory and is lost on exit; with it, in an LSM storage in `PATH`. A
//! directory written by v0.2.0 is refused: load its data again.

use std::net::SocketAddr;
use std::process::ExitCode;

use server::{Service, bind};
use storage::{LsmStorage, MemoryStorage};

const USAGE: &str = "usage: commerce-db [--listen ADDR] [--dir PATH]";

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
    let mut listen: SocketAddr = "127.0.0.1:50051".parse().expect("a valid address");
    let mut dir = None;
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
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {flag:?}\n{USAGE}")),
        }
    }
    let (listener, bound) = bind(listen)
        .await
        .map_err(|error| format!("{listen}: {error}"))?;
    let served = match dir {
        None => {
            eprintln!("commerce-db: serving on {bound}, in memory: nothing survives exit");
            Service::on(MemoryStorage::new()).serve(listener).await
        }
        Some(dir) => {
            let storage = LsmStorage::open(&dir).map_err(|error| format!("{dir}: {error}"))?;
            eprintln!("commerce-db: serving on {bound}, from {dir}");
            Service::on(storage).serve(listener).await
        }
    };
    served.map_err(|error| error.to_string())
}
