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
//! - the stack: Redis, Postgres and Elasticsearch, as a storefront backend
//!   reads them (#120).
//!
//! Both are loaded from the same catalog file ([`catalog`]), the probe's
//! own catalog, before anything is timed.

pub mod catalog;
pub mod engine;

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
