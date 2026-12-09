//! The comparison benchmark (M6): the write-to-visible probe run against
//! this engine and the typical stack across a network, the same way
//! (`docs/design.md` §17).
//!
//! The probe ([`probe`]) holds the rules: the write schedule, which write
//! a read shows, the looks, the cap, stale reads. This crate holds the
//! systems it runs against, each a [`probe::Target`]:
//!
//! - [`engine::Grpc`]: this engine through its gRPC server, as a
//!   storefront reads it;
//! - [`typical::Stack`]: the typical stack, read and written through the
//!   storefront backend of `stack::app`.
//!
//! [`agree`] checks the two give the same answers on a fresh catalog.
//!
//! Both are loaded from the same catalog file ([`catalog`]), the probe's
//! own catalog, before anything is timed. [`speed`] measures how fast
//! each answers, [`quality`] how good their searches are, on judged
//! queries, and [`resources`] what each part takes from the machine.

pub mod agree;
pub mod catalog;
pub mod engine;
pub mod quality;
pub mod resources;
pub mod speed;
pub mod typical;

/// What can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The engine's server refused a call.
    #[error("engine: {0}")]
    Status(#[from] tonic::Status),
    /// The engine's server could not be reached.
    #[error("engine: {0}")]
    Transport(#[from] tonic::transport::Error),
    /// The catalog file.
    #[error(transparent)]
    Stack(#[from] stack::Error),
    /// The probe.
    #[error(transparent)]
    Probe(#[from] probe::Error),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

/// Results of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl From<Error> for probe::Error {
    fn from(error: Error) -> probe::Error {
        match error {
            Error::Probe(error) => error,
            other => probe::Error::Target(other.to_string()),
        }
    }
}

/// Runs `future` on `runtime` for a probe's call, mapping its error with
/// `error`. With a `deadline`, a call not answered by then fails: in a run
/// with a fault, a call stuck on a dead connection must count as failed,
/// not hold its thread.
pub(crate) fn call<T, E>(
    runtime: &tokio::runtime::Runtime,
    deadline: Option<std::time::Duration>,
    future: impl std::future::Future<Output = std::result::Result<T, E>>,
    error: impl Fn(E) -> probe::Error,
) -> probe::Result<T> {
    runtime.block_on(async {
        match deadline {
            None => future.await.map_err(&error),
            Some(deadline) => match tokio::time::timeout(deadline, future).await {
                Ok(result) => result.map_err(&error),
                Err(_) => Err(probe::Error::Target(format!(
                    "no answer within {} ms",
                    deadline.as_millis()
                ))),
            },
        }
    })
}
