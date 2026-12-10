//! `related_block`: the products a product's related block shows.

use catalog::{Reader, Tag};
use storage::Snapshot;

use crate::view::{self, ProductCard};
use crate::{Deps, Error, Result, Shape};

/// Largest block served: the catalog keeps at most 100 related products.
pub const MAX_RELATED_LIMIT: u32 = 100;

/// The first `limit` products of a product's `RELATED_TO` block, in the
/// order the merchant set, skipping those a storefront does not show.
pub struct RelatedBlock;

/// The parameters of [`RelatedBlock`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RelatedParams {
    /// The product whose block to show.
    pub product: String,
    /// At most this many products, 1 to [`MAX_RELATED_LIMIT`].
    pub limit: u32,
}

impl Shape for RelatedBlock {
    const NAME: &'static str = "related_block";
    type Params = RelatedParams;
    /// `None` when the product does not exist or is not shown, as for
    /// [`GetProduct`](crate::GetProduct).
    type Output = Option<Vec<ProductCard>>;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        params: &RelatedParams,
        deps: &mut Deps,
    ) -> Result<Self::Output> {
        if params.limit == 0 || params.limit > MAX_RELATED_LIMIT {
            return Err(Error::Invalid(format!(
                "limit must be 1 to {MAX_RELATED_LIMIT}, got {}",
                params.limit
            )));
        }
        // Whether the block is shown at all is the product's status, on its
        // card; what it shows is the related list and the shown products'
        // cards.
        deps.add(Tag::ProductCard(params.product.clone()));
        deps.add(Tag::Related(params.product.clone()));
        let product = match reader.product(&params.product)? {
            Some(product) if view::visible(&product) => product,
            _ => return Ok(None),
        };
        let mut cards = Vec::new();
        for shown in &product.related {
            if cards.len() == params.limit as usize {
                break;
            }
            deps.add(Tag::ProductCard(shown.clone()));
            if let Some(shown) = reader.summary(shown)?
                && view::summary_visible(&shown)
            {
                cards.push(view::card(&shown));
            }
        }
        Ok(Some(cards))
    }
}
