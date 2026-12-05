//! `facet_counts`: the facet counts of a category, under filters.

use catalog::{FacetCounts, FacetQuery, Reader};
use storage::Snapshot;

use crate::{Deps, Error, Result, Shape};

/// How many products of a category and its subcategories carry each value
/// of each facet, under the filters a shopper has ticked: the numbers
/// beside a storefront's filters. See [`Reader::facet_counts`] for the
/// rules.
///
/// Computed on every read, from the attribute index, which the write path
/// keeps fresh: an answer depends on every product in the category's
/// subtree, so keeping it would mean dropping it on almost every write to
/// those products, and computing it from the index is cheap
/// (`docs/design.md` §14, *Facet counts*). Answers `None` for a category
/// that does not exist.
pub struct FacetCountsShape;

impl Shape for FacetCountsShape {
    const NAME: &'static str = "facet_counts";
    type Params = FacetQuery;
    type Output = Option<FacetCounts>;
    const KEPT: bool = false;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        query: &FacetQuery,
        _deps: &mut Deps,
    ) -> Result<Self::Output> {
        reader.facet_counts(query).map_err(|error| match error {
            catalog::Error::Invalid(message) => Error::Invalid(message),
            error => Error::Catalog(error),
        })
    }
}
