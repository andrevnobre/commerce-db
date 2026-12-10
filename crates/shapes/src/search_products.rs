//! `search_products`: text, filters and facet counts in one query.

use catalog::{FacetCount, Reader, SearchQuery};
use storage::Snapshot;

use crate::view::{self, ProductCard};
use crate::{Deps, Error, Result, Shape};

/// A storefront search: the products whose text has every word typed,
/// narrowed by filters, in an order, a page at a time, with facet counts
/// over the result. See [`Reader::search`] for the rules.
///
/// Computed on every read, never kept: the space of queries is unbounded,
/// and the index it reads is kept fresh by the write path
/// (`docs/design.md` §14, *Search*). Answers `None` for a category that
/// does not exist.
pub struct SearchProducts;

/// One page of search results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    /// How many products matched.
    pub total: u64,
    /// The page's products, as listing cards, in order.
    pub products: Vec<ProductCard>,
    /// The facet counts over the result, in the query's order.
    pub facets: Vec<Vec<FacetCount>>,
    /// Whether the word being typed starts more terms than search expands
    /// it into.
    pub truncated: bool,
}

impl Shape for SearchProducts {
    const NAME: &'static str = "search_products";
    type Params = SearchQuery;
    type Output = Option<SearchPage>;
    const KEPT: bool = false;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        query: &SearchQuery,
        _deps: &mut Deps,
    ) -> Result<Self::Output> {
        let found = reader.search(query).map_err(|error| match error {
            catalog::Error::Invalid(message) => Error::Invalid(message),
            error => Error::Catalog(error),
        })?;
        let Some(found) = found else {
            return Ok(None);
        };
        let mut products = Vec::with_capacity(found.products.len());
        for id in &found.products {
            // Read from the same snapshot as the search, so it exists.
            if let Some(product) = reader.summary(id)? {
                products.push(view::card(&product));
            }
        }
        Ok(Some(SearchPage {
            total: found.total,
            products,
            facets: found.facets,
            truncated: found.truncated,
        }))
    }
}
