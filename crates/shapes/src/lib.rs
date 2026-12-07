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
//! - [`FacetCountsShape`]: the facet counts of a category, under filters;
//!   computed per read from the attribute index, never kept.
//! - [`SearchProducts`]: text, filters and facet counts in one query,
//!   ordered and paginated; computed per read, never kept.
//!
//! Answers are projections for a storefront, not records: variant
//! attributes come merged with the product's, whether a variant can be
//! bought is decided here, and only active products appear. Every answer
//! is read from one snapshot, and carries the [`Version`] it was read at.
//!
//! While it computes an answer, a shape declares what the answer depends
//! on, as [`Tag`]s ([`Deps`]); a write reports the tags it changed
//! ([`Catalog::apply_tracked`]). [`Engine`] keeps answers materialized on
//! that basis: it computes an answer on its first read, keeps it in memory,
//! and drops it when a write changes one of its tags. [`answer`] computes an
//! answer without keeping it. The decisions behind this are in
//! `docs/design.md` §14, *Materialized answers*.

mod engine;
mod facet_counts;
mod get_product;
mod list_category_page;
pub mod registered;
mod related_block;
mod search_products;
mod store;
mod view;
mod weigh;

use std::collections::BTreeSet;
use std::hash::Hash;

use catalog::{Catalog, Reader, Tag, TenantId, Version};
use storage::{Snapshot, Storage};

pub use engine::{Budget, Closure, Engine, Explanation, RECENT_CLOSURES, Stats, TenantStats};
pub use measure::Coarse;

pub use facet_counts::FacetCountsShape;
pub use get_product::GetProduct;
pub use list_category_page::{CategoryPage, ListCategoryPage, MAX_PAGE_SIZE, PageParams};
pub use related_block::{MAX_RELATED_LIMIT, RelatedBlock, RelatedParams};
pub use search_products::{SearchPage, SearchProducts};
pub use view::{CategoryRef, ProductCard, ProductView, VariantView};
pub use weigh::Weigh;

/// The names of the built-in shapes: a registered shape may not take one.
pub const BUILT_IN: [&str; 6] = [
    "get_product",
    "list_category_page",
    "related_block",
    "facet_counts",
    "search_products",
    "get_cart",
];

/// A read with a name, typed parameters and a typed answer.
pub trait Shape: 'static {
    /// The name clients call it by.
    const NAME: &'static str;
    /// What a call passes. Materialized answers are kept by it.
    type Params: Clone + Eq + Hash + Send + Sync + 'static;
    /// What it answers, weighed in bytes when kept.
    type Output: Weigh + Send + Sync + 'static;
    /// Whether the [`Engine`] keeps its answers. A shape computed from
    /// structures the write path already keeps fresh, such as the
    /// attribute index, is computed on every read instead: there is
    /// nothing to invalidate, and nothing it depends on to declare.
    const KEPT: bool = true;

    /// Computes the answer from one snapshot of the catalog, adding to
    /// `deps` every tag the answer depends on.
    ///
    /// The tags must cover everything the answer is made from, including
    /// what decided that something is *not* in it: a product skipped as
    /// hidden, a product that does not exist. A missing tag leaves a
    /// materialized answer stale until something else drops it; the
    /// engine's oracle test is what catches one.
    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        params: &Self::Params,
        deps: &mut Deps,
    ) -> Result<Self::Output>;
}

/// The tags an answer depends on, collected while it is computed.
#[derive(Debug, Default)]
pub struct Deps(BTreeSet<Tag>);

impl Deps {
    /// Records that the answer depends on `tag`.
    pub fn add(&mut self, tag: Tag) {
        self.0.insert(tag);
    }

    /// The tags recorded so far.
    pub fn tags(&self) -> &BTreeSet<Tag> {
        &self.0
    }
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
    let version = reader.version()?;
    if at_least.is_some_and(|at_least| at_least > version) {
        return Err(Error::NotYetVisible);
    }
    let (output, _) = evaluate::<Sh, _>(reader, params)?;
    Ok(Answer { output, version })
}

/// Computes shape `Sh` and the tags its answer depends on.
fn evaluate<Sh: Shape, Sn: Snapshot>(
    reader: &Reader<Sn>,
    params: &Sh::Params,
) -> Result<(Sh::Output, BTreeSet<Tag>)> {
    let mut deps = Deps::default();
    let output = Sh::evaluate(reader, params, &mut deps)?;
    Ok((output, deps.0))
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

    /// A shape's text was not accepted: every problem found.
    #[error("the shape was refused: {0}")]
    Refused(registered::Refused),
}

/// The result of answering a shape.
pub type Result<T> = std::result::Result<T, Error>;
