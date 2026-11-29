//! The commerce data model on the storage layer.
//!
//! Products with variants and typed attributes, categories in a tree with a
//! materialized path, and the edges between them, laid out as keys in the
//! ordered key-value store of the `storage` crate, encoded by the `keys`
//! crate. This crate is the only one that knows the layout: callers see
//! records named by external ids, and the storage layer sees bytes.
//!
//! Each read is one consistent snapshot. Each write is one atomic batch,
//! made under the tenant's write lock, because some writes read before they
//! write — to allocate an id, or to find the index entry a change replaces —
//! and the storage layer has no transactions to protect that.
//!
//! Typed write operations with idempotency and the invalidation closure are
//! built on top of this crate (issues #15 and #12); faceting indexes too.
//! The layout and the decisions behind it are in `docs/design.md` §14, *The
//! catalog data model*.

mod attributes;
mod catalog;
mod categories;
mod layout;
mod model;
mod products;
mod record;
mod stored;

pub use catalog::Catalog;
pub use keys::TenantId;
pub use model::*;

/// What can go wrong reading or writing the catalog.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The storage layer failed.
    #[error(transparent)]
    Storage(#[from] storage::Error),

    /// Stored data could not be read as what its key says it is.
    #[error("corruption: {0}")]
    Corruption(String),

    /// A record the request names does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// A record the request would create already exists, or an id is
    /// already taken by another record.
    #[error("already exists: {0}")]
    AlreadyExists(String),

    /// The request breaks a rule of the model, such as a product without
    /// variants or a category moved under its own descendant. Retrying it
    /// fails the same way.
    #[error("invalid: {0}")]
    Invalid(String),
}

impl From<keys::Error> for Error {
    fn from(error: keys::Error) -> Error {
        Error::Corruption(format!("unreadable key: {error}"))
    }
}

/// The result of a catalog operation.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests;
