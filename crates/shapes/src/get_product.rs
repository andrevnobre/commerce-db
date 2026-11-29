//! `get_product`: a product page.

use catalog::{Reader, Tag};
use storage::Snapshot;

use crate::view::{self, ProductView};
use crate::{Deps, Result, Shape};

/// A product page: the product, its variants with merged attributes and
/// what can be bought, and a breadcrumb per category.
///
/// Answers `None` for a product that does not exist or that a storefront
/// does not show (draft or archived): to a storefront they are the same.
pub struct GetProduct;

impl Shape for GetProduct {
    const NAME: &'static str = "get_product";
    /// The product's external id.
    type Params = String;
    type Output = Option<ProductView>;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        product: &String,
        deps: &mut Deps,
    ) -> Result<Self::Output> {
        deps.add(Tag::Product(product.clone()));
        match reader.product(product)? {
            Some(product) if view::visible(&product) => {
                Ok(Some(view::product_view(reader, product, deps)?))
            }
            _ => Ok(None),
        }
    }
}
