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
//! Writes arrive as requests of typed operations ([`WriteOp`]), applied by
//! [`Catalog::apply`] atomically and at most once per idempotency key. The
//! single-operation methods, such as [`Catalog::set_price`], are shortcuts
//! for tests and for the engine's own use: atomic but not idempotent. Every
//! write, by either path, is reported to the catalog's [`Observer`] with the
//! [`Tag`]s it changed, which is how materialized answers stay correct.
//! Every write also keeps the attribute index in step ([`index`]): for
//! each enum and bool attribute value, the variants that carry it, as
//! posting lists in the same batch; and for prices and integer attributes,
//! the bands and ordered keys that range filters read ([`ranges`]).
//! The layout and the decisions behind it are in `docs/design.md` §14, *The
//! catalog data model*.

mod attributes;
mod catalog;
mod categories;
mod census;
mod credentials;
mod facets;
mod import;
mod in_flight;
mod index;
mod inspect;
mod layout;
mod model;
mod products;
mod ranges;
mod record;
mod search;
mod shapes;
mod shares;
mod stored;
mod tags;
mod tenants;
mod terms;
mod writes;

pub use catalog::{Catalog, Clock, Observer, Reader, SystemClock};
pub use census::Census;
pub use credentials::{Credential, MIN_TOKEN_LEN, NewCredential, Role, Scope, TokenHash};
pub use import::{Import, ImportMode, ImportSummary, MAX_CHUNK_OPS};
pub use inspect::{MAX_RECORDS_PAGE, RawEntry, RecordKind, RecordSummary};
pub use keys::TenantId;
pub use model::*;
pub use shapes::{ShapeInput, ShapeRecord};
pub use tenants::{
    MAX_ANSWER_BYTES_SETTING, MAX_ANSWERS_SETTING, MAX_STORED_BYTES_SETTING,
    MAX_WRITE_RATE_SETTING, Tenant, TenantSettings, TenantStatus,
};
pub use writes::Applied;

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

    /// The idempotency key was already used, within the window, for a
    /// request with different operations. Nothing was applied.
    #[error("idempotency key {0:?} was used for a different request")]
    IdempotencyConflict(String),

    /// The record is used by another one, which must change first: an
    /// enum value a registered shape names. Retrying fails the same way
    /// until that changes.
    #[error("in use: {0}")]
    InUse(String),

    /// A stock decrease that may not go below zero would have.
    #[error("insufficient stock for {sku:?}: {stock} in stock")]
    InsufficientStock {
        /// The variant's external id.
        sku: String,
        /// Its stock before the decrease.
        stock: i64,
    },

    /// An operation of a request failed, so the request applied nothing.
    #[error("operation {index}: {source}")]
    Op {
        /// The operation's position in the request, from 0.
        index: usize,
        /// Why it failed.
        source: Box<Error>,
    },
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
