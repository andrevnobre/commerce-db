//! The projections the shapes answer with, and the storefront rules that
//! build them.

use catalog::{
    Attributes, Category, Price, Product, ProductSummary, Reader, Status, Tag, Variant,
    VariantSummary,
};
use storage::Snapshot;

use crate::{Deps, Result};

/// A category as a link: what a breadcrumb or a heading shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryRef {
    /// The category's external id.
    pub id: String,
    /// Its display name.
    pub name: String,
    /// Its URL segment.
    pub slug: String,
}

impl From<Category> for CategoryRef {
    fn from(category: Category) -> CategoryRef {
        CategoryRef {
            id: category.external_id,
            name: category.name,
            slug: category.slug,
        }
    }
}

/// A product page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductView {
    /// The product's external id.
    pub id: String,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: String,
    /// The product-level attributes.
    pub attributes: Attributes,
    /// Its variants, in the order they were first written.
    pub variants: Vec<VariantView>,
    /// A breadcrumb, root first, for each category the product is directly
    /// in.
    pub breadcrumbs: Vec<Vec<CategoryRef>>,
    /// The lowest price it can be bought at; see [`ProductCard::price_from`].
    pub price_from: Option<Price>,
    /// Whether any variant can be bought.
    pub purchasable: bool,
}

/// A variant on a product page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantView {
    /// The variant's external id.
    pub sku: String,
    /// The product's attributes with the variant's own over them.
    pub attributes: Attributes,
    /// Its price, if one is set.
    pub price: Option<Price>,
    /// Units in stock.
    pub stock: i64,
    /// Whether the merchant offers it.
    pub available: bool,
    /// Whether it can go in a cart now: offered, in stock, and priced.
    pub purchasable: bool,
}

/// A product in a listing or a related block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCard {
    /// The product's external id.
    pub id: String,
    /// Its title.
    pub title: String,
    /// The lowest price among the variants that can be bought, or, if none
    /// can, among all priced variants: a sold-out product still shows a
    /// price. Prices in another currency than the first one considered are
    /// ignored; a product is expected to have one currency.
    pub price_from: Option<Price>,
    /// Whether any variant can be bought.
    pub purchasable: bool,
}

/// Whether a storefront shows the product at all.
pub(crate) fn visible(product: &Product) -> bool {
    product.status == Status::Active
}

/// Whether a storefront shows the product a card summarizes.
pub(crate) fn summary_visible(product: &ProductSummary) -> bool {
    product.status == Status::Active
}

pub(crate) fn purchasable(variant: &Variant) -> bool {
    buyable(variant.available, variant.stock, variant.price.as_ref())
}

fn buyable(available: bool, stock: i64, price: Option<&Price>) -> bool {
    available && stock > 0 && price.is_some()
}

fn summary_purchasable(variant: &VariantSummary) -> bool {
    buyable(variant.available, variant.stock, variant.price.as_ref())
}

fn price_from(variants: &[VariantSummary]) -> Option<Price> {
    let lowest = |only_purchasable: bool| {
        let mut prices = variants
            .iter()
            .filter(|variant| !only_purchasable || summary_purchasable(variant))
            .filter_map(|variant| variant.price.as_ref());
        let first = prices.next()?;
        let lowest = prices
            .filter(|price| price.currency == first.currency)
            .fold(first, |lowest, price| {
                if price.amount_minor < lowest.amount_minor {
                    price
                } else {
                    lowest
                }
            });
        Some(lowest.clone())
    };
    lowest(true).or_else(|| lowest(false))
}

pub(crate) fn card(product: &ProductSummary) -> ProductCard {
    ProductCard {
        id: product.external_id.clone(),
        title: product.title.clone(),
        price_from: price_from(&product.variants),
        purchasable: product.variants.iter().any(summary_purchasable),
    }
}

/// A category's breadcrumb, root first; it depends on every category in it.
pub(crate) fn breadcrumb<Sn: Snapshot>(
    reader: &Reader<Sn>,
    category: &str,
    deps: &mut Deps,
) -> Result<Vec<CategoryRef>> {
    let chain = reader.breadcrumb(category)?;
    for category in &chain {
        deps.add(Tag::Category(category.external_id.clone()));
    }
    Ok(chain.into_iter().map(CategoryRef::from).collect())
}

pub(crate) fn product_view<Sn: Snapshot>(
    reader: &Reader<Sn>,
    product: Product,
    deps: &mut Deps,
) -> Result<ProductView> {
    let breadcrumbs = product
        .categories
        .iter()
        .map(|membership| breadcrumb(reader, &membership.category, deps))
        .collect::<Result<_>>()?;
    // Attribute values are stored as ids: renaming an enum value changes
    // the names shown.
    let attributes = product
        .attributes
        .keys()
        .chain(product.variants.iter().flat_map(|v| v.attributes.keys()));
    for name in attributes {
        deps.add(Tag::Attribute(name.clone()));
    }
    let ProductCard {
        price_from,
        purchasable: any_purchasable,
        ..
    } = card(&product.summary());
    let variants = product
        .variants
        .iter()
        .map(|variant| {
            let mut attributes = product.attributes.clone();
            attributes.extend(variant.attributes.clone());
            VariantView {
                sku: variant.external_id.clone(),
                attributes,
                price: variant.price.clone(),
                stock: variant.stock,
                available: variant.available,
                purchasable: purchasable(variant),
            }
        })
        .collect();
    Ok(ProductView {
        id: product.external_id,
        title: product.title,
        description: product.description,
        attributes: product.attributes,
        variants,
        breadcrumbs,
        price_from,
        purchasable: any_purchasable,
    })
}
