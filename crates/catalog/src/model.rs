//! The public types: what callers write and read.
//!
//! Records are named by their external ids, the ones the provider chose.
//! Internal ids never leave the crate (`docs/design.md` §14, *The catalog
//! data model*).

use std::collections::{BTreeMap, BTreeSet};

/// Longest external id, tenant name, attribute name or enum value name, in
/// bytes.
pub const MAX_NAME_LEN: usize = 256;

/// Deepest category tree: a root is at depth 1.
pub const MAX_CATEGORY_DEPTH: usize = 16;

/// Most products one product's related block may show.
pub const MAX_RELATED: usize = 100;

/// Largest integer attribute scale: 10^18 is the largest power of ten in an
/// `i64`.
pub const MAX_SCALE: u32 = 18;

/// A product's lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Being prepared; not for sale.
    Draft,
    /// For sale.
    Active,
    /// No longer for sale.
    Archived,
}

/// A price in one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    /// In the currency's minor unit: 1990 is BRL 19.90.
    pub amount_minor: u64,
    /// ISO 4217 code, three upper-case letters.
    pub currency: String,
}

/// An attribute's type, declared per tenant before any product uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeKind {
    /// One value from a declared list, such as a size.
    Enum,
    /// Any number of values from a declared list, such as materials.
    EnumSet,
    /// A number held as an integer: the value is `stored / 10^scale`, so a
    /// weight of 1.50 with scale 2 is stored as 150. Exact, unlike floating
    /// point, so equality and range filters behave.
    Integer {
        /// Decimal places, at most [`MAX_SCALE`].
        scale: u32,
    },
    /// True or false.
    Bool,
    /// Free text. Not a facet.
    Text,
}

/// An attribute definition and, for enums, its values in the order they
/// were added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeDef {
    /// The attribute's name, which is also its external id.
    pub name: String,
    /// Its type.
    pub kind: AttributeKind,
    /// For enums and enum sets, the declared values.
    pub values: Vec<String>,
}

/// One attribute's value, matching the attribute's [`AttributeKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributeValue {
    /// For [`AttributeKind::Enum`]: a declared value's name.
    Enum(String),
    /// For [`AttributeKind::EnumSet`]: declared values' names.
    EnumSet(BTreeSet<String>),
    /// For [`AttributeKind::Integer`]: the scaled integer.
    Integer(i64),
    /// For [`AttributeKind::Bool`].
    Bool(bool),
    /// For [`AttributeKind::Text`].
    Text(String),
}

/// Attribute values by attribute name.
pub type Attributes = BTreeMap<String, AttributeValue>;

/// A product as written by [`Catalog::put_product`](crate::Catalog::put_product).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductInput {
    /// The provider's id for the product.
    pub external_id: String,
    /// Its status.
    pub status: Status,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: String,
    /// Attributes shared by every variant unless a variant overrides them.
    pub attributes: Attributes,
    /// At least one variant. A product with no options has one.
    pub variants: Vec<VariantInput>,
}

/// A variant as written with its product.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantInput {
    /// The provider's id for the variant, usually the SKU. Unique in the
    /// tenant.
    pub external_id: String,
    /// Attributes that apply to this variant, overriding the product's.
    pub attributes: Attributes,
    /// Sets the price when given; `None` keeps the current one.
    pub price: Option<Price>,
}

/// A product as read, with its variants and the forward half of its edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    /// The provider's id for the product.
    pub external_id: String,
    /// Its status.
    pub status: Status,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: String,
    /// The product-level attributes.
    pub attributes: Attributes,
    /// Its variants, in the order they were first written.
    pub variants: Vec<Variant>,
    /// The categories it is directly in, with its rank in each.
    pub categories: Vec<Membership>,
    /// The products its related block shows, in position order.
    pub related: Vec<String>,
}

/// A variant as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// The provider's id for the variant.
    pub external_id: String,
    /// The variant-level attributes, without the product's.
    pub attributes: Attributes,
    /// Its price, if one was set.
    pub price: Option<Price>,
    /// Units in stock. Negative when oversold, if the write path allows it.
    pub stock: i64,
}

/// A product's place in a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    /// The category's external id.
    pub category: String,
    /// The product's rank in it: lower comes first.
    pub rank: u64,
}

/// A category as written by [`Catalog::put_category`](crate::Catalog::put_category).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryInput {
    /// The provider's id for the category.
    pub external_id: String,
    /// Its display name.
    pub name: String,
    /// Its URL segment.
    pub slug: String,
    /// The parent's external id; `None` for a root. Fixed once created:
    /// [`Catalog::move_category`](crate::Catalog::move_category) changes it.
    pub parent: Option<String>,
    /// Order among its siblings: lower comes first.
    pub rank: u64,
}

/// A category as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    /// The provider's id for the category.
    pub external_id: String,
    /// Its display name.
    pub name: String,
    /// Its URL segment.
    pub slug: String,
    /// The parent's external id; `None` for a root.
    pub parent: Option<String>,
    /// Order among its siblings.
    pub rank: u64,
    /// 1 for a root.
    pub depth: usize,
}

/// A product listed in a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The product's external id.
    pub product: String,
    /// Its rank in the category.
    pub rank: u64,
}

/// One page of a category's products.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MembersPage {
    /// The products, by rank, then in the order they were created.
    pub members: Vec<Member>,
    /// Where the next page starts, or `None` after the last page.
    pub next: Option<MemberCursor>,
}

/// Where a page of category members ends. Opaque: pass it back to read the
/// page after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberCursor {
    pub(crate) rank: u64,
    pub(crate) product: u64,
}
