//! The built-in read shapes.
//!
//! A shape is a read with a name, typed parameters and a fixed answer: a
//! storefront asks for `get_product("p1")`, never for an arbitrary query.
//! Because the set of shapes is closed, what each answer depends on is
//! known, which is what lets the engine keep answers correct as writes
//! arrive (`docs/design.md` §5.2, §7). This crate holds the three shapes
//! M1 starts with, written by hand before any DSL:
//!
//! - [`GetProduct`]: a product page.
//! - [`ListCategoryPage`]: one page of a category listing.
//! - [`RelatedBlock`]: the products a product's related block shows.
//!
//! Answers are projections for a storefront, not records: variant
//! attributes come merged with the product's, whether a variant can be
//! bought is decided here, and only active products appear. Every answer
//! is read from one snapshot, and carries the [`Version`] it was read at.
//!
//! Answers are computed on each call for now. Keeping them materialized,
//! and knowing which writes affect them, comes next (issues #11 and #12).

mod get_product;
mod list_category_page;
mod related_block;
mod view;

use catalog::{Catalog, Reader, TenantId, Version};
use storage::{Snapshot, Storage};

pub use get_product::GetProduct;
pub use list_category_page::{CategoryPage, ListCategoryPage, MAX_PAGE_SIZE, PageParams};
pub use related_block::{MAX_RELATED_LIMIT, RelatedBlock, RelatedParams};
pub use view::{CategoryRef, ProductCard, ProductView, VariantView};

/// A read with a name, typed parameters and a typed answer.
pub trait Shape {
    /// The name clients call it by.
    const NAME: &'static str;
    /// What a call passes.
    type Params;
    /// What it answers.
    type Output;

    /// Computes the answer from one snapshot of the catalog.
    fn evaluate<Sn: Snapshot>(reader: &Reader<Sn>, params: &Self::Params) -> Result<Self::Output>;
}

/// A shape's answer and the version it reflects: it sees every write
/// acknowledged with that version or before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer<T> {
    /// The answer.
    pub output: T,
    /// The version it was read at.
    pub version: Version,
}

/// Answers shape `Sh` for `tenant`, from a fresh snapshot.
///
/// `at_least`, when given, is a version from an earlier write's
/// acknowledgement: the answer must see that write (read-your-writes,
/// `docs/design.md` §10).
pub fn answer<Sh: Shape, S: Storage>(
    catalog: &Catalog<S>,
    tenant: TenantId,
    params: &Sh::Params,
    at_least: Option<Version>,
) -> Result<Answer<Sh::Output>> {
    answer_from::<Sh, _>(&catalog.read(tenant)?, params, at_least)
}

/// Answers shape `Sh` from an existing snapshot.
///
/// Fails with [`Error::NotYetVisible`] if the snapshot is older than
/// `at_least`. On a single node that cannot happen for a fresh snapshot,
/// since a write is acknowledged only once it is in the storage; it can
/// once answers come from materialized results or replicas, which may lag.
pub fn answer_from<Sh: Shape, Sn: Snapshot>(
    reader: &Reader<Sn>,
    params: &Sh::Params,
    at_least: Option<Version>,
) -> Result<Answer<Sh::Output>> {
    if let Some(version) = at_least
        && !reader.sees(version)
    {
        return Err(Error::NotYetVisible);
    }
    Ok(Answer {
        output: Sh::evaluate(reader, params)?,
        version: reader.version(),
    })
}

/// What can go wrong answering a shape.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading the catalog failed.
    #[error(transparent)]
    Catalog(#[from] catalog::Error),

    /// The parameters are out of range, such as a page size of 0.
    #[error("invalid parameters: {0}")]
    Invalid(String),

    /// The answer would not yet see the version the caller asked for.
    #[error("the requested version is not yet visible")]
    NotYetVisible,
}

/// The result of answering a shape.
pub type Result<T> = std::result::Result<T, Error>;
