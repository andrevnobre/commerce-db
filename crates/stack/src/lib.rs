//! The typical commerce stack of `docs/design.md` §3, as the comparison
//! benchmark (M6) runs it: Postgres as the system of record, Debezium and
//! Kafka carrying its changes, Elasticsearch for search and facets, Redis
//! as a cache. The containers and their settings are in `stack/` at the
//! root of the repository; this crate is the code around them:
//!
//! - [`file`]: the catalog file both systems are loaded from;
//! - [`export`]: the benchmark catalog written as that file;
//! - [`load`]: the file loaded into Postgres;
//! - [`sync`]: the worker that keeps Elasticsearch following Postgres;
//! - [`app`]: the storefront backend: cache-aside reads, searches, and
//!   price changes that delete cached answers;
//! - [`serve`]: that backend over HTTP, for the side-by-side demo.
//!
//! [`sync`] and [`app`] are the glue code a team writes, and the
//! comparison counts.

pub mod app;
pub mod doc;
pub mod export;
pub mod file;
pub mod load;
pub mod serve;
pub mod sync;

#[cfg(test)]
mod tests;

/// What can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading or writing a file.
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    /// JSON that does not parse or does not fit.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// A catalog file that breaks the format.
    #[error("catalog file: {0}")]
    File(String),
    /// A catalog that cannot be exported.
    #[error("export: {0}")]
    Export(String),
    /// Postgres.
    #[error("postgres: {0}")]
    Postgres(#[from] tokio_postgres::Error),
    /// Kafka.
    #[error("kafka: {0}")]
    Kafka(#[from] rdkafka::error::KafkaError),
    /// HTTP to Elasticsearch.
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    /// Elasticsearch refused something.
    #[error("elasticsearch: {0}")]
    Elasticsearch(String),
    /// Redis.
    #[error("redis: {0}")]
    Redis(#[from] redis::RedisError),
    /// The backend was asked for something that does not exist.
    #[error("{0}")]
    App(String),
    /// A change event the worker does not understand.
    #[error("event: {0}")]
    Event(String),
}

/// Results of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
