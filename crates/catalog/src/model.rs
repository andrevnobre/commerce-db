//! The public types: what callers write and read.
//!
//! Records are named by their external ids, the ones the provider chose.
//! Internal ids never leave the crate (`docs/design.md` §14, *The catalog
//! data model*).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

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

/// Most facets one [`FacetQuery`] may count.
pub const MAX_FACETS: usize = 32;

/// Most boundaries one band facet may cut its values at.
pub const MAX_BOUNDARIES: usize = 32;

/// Shortest prefix, in characters once analyzed, that search expands into
/// the terms it starts: one letter would match most of the dictionary.
pub const MIN_PREFIX_LEN: usize = 2;

/// Most terms one prefix expands into, the first in term order.
pub const MAX_PREFIX_TERMS: usize = 64;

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

/// What a product card needs: a product read without its description,
/// attributes, categories or related products, which makes it a fraction
/// of the cost of [`Product`] (#139).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductSummary {
    /// The provider's id for the product.
    pub external_id: String,
    /// Its status.
    pub status: Status,
    /// Its title.
    pub title: String,
    /// Its variants, in the order they were first written.
    pub variants: Vec<VariantSummary>,
}

/// A variant as a card sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantSummary {
    /// Its price, if one was set.
    pub price: Option<Price>,
    /// Units in stock.
    pub stock: i64,
    /// Whether the merchant offers it for sale, whatever its stock.
    pub available: bool,
}

impl Product {
    /// The part of the product a card shows.
    pub fn summary(&self) -> ProductSummary {
        ProductSummary {
            external_id: self.external_id.clone(),
            status: self.status,
            title: self.title.clone(),
            variants: self
                .variants
                .iter()
                .map(|variant| VariantSummary {
                    price: variant.price.clone(),
                    stock: variant.stock,
                    available: variant.available,
                })
                .collect(),
        }
    }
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
    /// Whether the merchant offers it for sale, whatever its stock.
    pub available: bool,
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

/// How long a request's outcome is kept for retries: a retry with the same
/// idempotency key within this window returns the original outcome; after
/// it, the request is applied again.
pub const IDEMPOTENCY_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// A request: typed operations applied together or not at all, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Chosen by the client, unique in the tenant for each intended change,
    /// and sent again unchanged on a retry. 1 to [`MAX_NAME_LEN`] bytes.
    pub idempotency_key: String,
    /// Applied in order; each sees what the earlier ones wrote.
    pub ops: Vec<WriteOp>,
}

/// One typed change to a tenant's data.
///
/// Every change to a tenant's catalog has an operation here, so that every
/// change can go through [`Catalog::apply`](crate::Catalog::apply):
/// idempotent and atomic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOp {
    /// Creates or replaces a product, as [`Catalog::put_product`](crate::Catalog::put_product).
    UpsertProduct(ProductInput),
    /// Deletes a product with its variants and edges.
    DeleteProduct {
        /// The product's external id.
        product: String,
    },
    /// Sets a variant's price.
    SetPrice {
        /// The variant's external id.
        sku: String,
        /// The new price.
        price: Price,
    },
    /// Adds `delta` to a variant's stock.
    AdjustStock {
        /// The variant's external id.
        sku: String,
        /// Units to add; negative to remove.
        delta: i64,
        /// Whether a decrease may take the stock below zero. When `false`,
        /// such a decrease fails the whole request with
        /// [`Error::InsufficientStock`](crate::Error::InsufficientStock).
        /// Increases always apply.
        allow_negative: bool,
    },
    /// Offers a variant for sale, or withdraws it, whatever its stock.
    SetAvailability {
        /// The variant's external id.
        sku: String,
        /// Whether it is for sale.
        available: bool,
    },
    /// Creates a category or updates its name, slug and rank.
    PutCategory(CategoryInput),
    /// Moves a category with its subtree; `None` makes it a root.
    MoveCategory {
        /// The category's external id.
        category: String,
        /// The new parent's external id.
        parent: Option<String>,
    },
    /// Deletes a category that has no children.
    DeleteCategory {
        /// The category's external id.
        category: String,
    },
    /// Declares an attribute.
    DefineAttribute {
        /// The attribute's name.
        name: String,
        /// Its type.
        kind: AttributeKind,
    },
    /// Adds a value to an enum or enum set attribute.
    AddEnumValue {
        /// The attribute's name.
        attribute: String,
        /// The new value.
        value: String,
    },
    /// Renames an enum value.
    RenameEnumValue {
        /// The attribute's name.
        attribute: String,
        /// The current name.
        from: String,
        /// The new name.
        to: String,
    },
    /// Creates an edge, or moves it to a new rank or position.
    Link(Link),
    /// Removes an edge.
    Unlink(Unlink),
}

impl WriteOp {
    /// Whether it may add data: refused for a tenant at its storage quota.
    /// The others change a value in place or remove data, so a full shop
    /// can still change a price, a stock or a name, and delete.
    pub fn may_add_data(&self) -> bool {
        match self {
            WriteOp::UpsertProduct(_)
            | WriteOp::PutCategory(_)
            | WriteOp::DefineAttribute { .. }
            | WriteOp::AddEnumValue { .. }
            | WriteOp::Link(_) => true,
            WriteOp::DeleteProduct { .. }
            | WriteOp::SetPrice { .. }
            | WriteOp::AdjustStock { .. }
            | WriteOp::SetAvailability { .. }
            | WriteOp::MoveCategory { .. }
            | WriteOp::DeleteCategory { .. }
            | WriteOp::RenameEnumValue { .. }
            | WriteOp::Unlink(_) => false,
        }
    }
}

/// An edge to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// `IN_CATEGORY`: puts a product directly in a category.
    InCategory {
        /// The product's external id.
        product: String,
        /// The category's external id.
        category: String,
        /// The product's rank in the category.
        rank: u64,
    },
    /// `RELATED_TO`: shows a product in another's related block.
    RelatedTo {
        /// The product whose block shows `shown`.
        product: String,
        /// The product shown.
        shown: String,
        /// Its place in the block.
        position: u64,
    },
}

/// An edge to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlink {
    /// `IN_CATEGORY`.
    InCategory {
        /// The product's external id.
        product: String,
        /// The category's external id.
        category: String,
    },
    /// `RELATED_TO`.
    RelatedTo {
        /// The product whose block shows `shown`.
        product: String,
        /// The product shown.
        shown: String,
    },
}

/// What one operation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpResult {
    /// The operation applied and has nothing to report.
    Done,
    /// An upsert created the record.
    Created,
    /// An upsert replaced an existing record.
    Updated,
    /// The variant's stock after an adjustment.
    Stock(i64),
    /// Whether an unlink removed an edge.
    Unlinked(bool),
}

/// The acknowledgement of an applied request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    /// One result per operation, in request order.
    pub results: Vec<OpResult>,
    /// A version at which the request's writes are visible. Present it to a
    /// later read to see them. Comparable only with versions of the same
    /// tenant.
    pub version: Version,
    /// Whether this is a retry's answer: the request had already been
    /// applied, and nothing was applied this time.
    pub replayed: bool,
}

/// An opaque point in a tenant's history: how many of its writes changed
/// something. Clients keep it as bytes ([`Version::to_bytes`]) and hand it
/// back unchanged; what it holds may change without breaking them.
///
/// Versions are ordered: a later write of the same tenant has a greater
/// version, and other tenants' writes never move it, so a version says
/// nothing about them. The order means nothing across tenants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Version(pub(crate) u64);

/// Which tenant of which database a version belongs to, as a token carries
/// it: a keyed hash of the tenant's id that reveals neither the id nor
/// anything about other tenants. Made by
/// [`Catalog::history`](crate::Catalog::history).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct History(pub(crate) u64);

impl Version {
    /// The version after a tenant's `writes`-th write that changed
    /// something; 0 before the first.
    pub const fn new(writes: u64) -> Version {
        Version(writes)
    }

    /// The version as a number, for people: logs, inspection.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The version as bytes for a client to hold, naming `history`.
    pub fn to_bytes(self, history: History) -> Vec<u8> {
        use prost::Message;
        crate::stored::VersionToken {
            seq: self.0,
            history: history.0,
        }
        .encode_to_vec()
    }

    /// A version from bytes made by [`Version::to_bytes`] for `history`.
    /// Bytes that are not a version, or name another history — another
    /// tenant, another database, or a server before versions were per
    /// tenant — are invalid: no read here will ever see them.
    pub fn from_bytes(bytes: &[u8], history: History) -> crate::Result<Version> {
        let token: crate::stored::VersionToken = crate::stored::decode(bytes)
            .map_err(|_| crate::Error::Invalid("not a version".into()))?;
        if token.history != history.0 {
            return Err(crate::Error::Invalid(
                "the version is from another tenant or another database".into(),
            ));
        }
        Ok(Version(token.seq))
    }
}

/// A part of a tenant's data that an answer can depend on and a write can
/// change, named by external ids.
///
/// A shape's answer lists the tags it read; a write lists the tags it
/// changed ([`Catalog::apply_tracked`](crate::Catalog::apply_tracked)). An
/// answer is out of date exactly when a later write changed one of its
/// tags. The tags are coarser than records where nothing reads the finer
/// grain, and finer where it pays: a card does not show a description, so
/// changing one leaves listings alone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tag {
    /// Whatever a product page shows of the product: everything in its
    /// header and variants, its prices, stock and availability, the
    /// categories it is in, and whether it exists. Every change to a card
    /// is also a change to the page.
    Product(String),
    /// What a product's card shows, and whether a storefront shows it at
    /// all: whether it exists, its status and title, which variants it has,
    /// and their prices, stock and availability.
    ProductCard(String),
    /// Which products a product's related block shows, and in what order.
    Related(String),
    /// A category as a breadcrumb shows it: whether it exists, its name,
    /// slug and place in the tree. Not its rank among its siblings.
    Category(String),
    /// Which products are directly in a category, and their ranks.
    CategoryMembers(String),
    /// An attribute's definition and the names of its enum values.
    Attribute(String),
    /// A registered shape's definition: registering it again or dropping
    /// it drops every answer of it (#104).
    Shape(String),
}

/// What [`Reader::facet_counts`](crate::Reader::facet_counts) counts: the
/// products of a category and its subcategories that a storefront shows,
/// narrowed by filters, and how many of them carry each value of each facet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FacetQuery {
    /// The category's external id. Its subcategories are included.
    pub category: String,
    /// What the shopper has ticked. At most one filter per attribute and
    /// one for price; a variant must pass every filter.
    pub filters: Vec<Filter>,
    /// What to count, at most [`MAX_FACETS`], each at most once.
    pub facets: Vec<Facet>,
    /// Count only variants that can be bought: available, in stock and
    /// priced. Otherwise every variant of an active product counts.
    pub only_purchasable: bool,
}

/// One filter of a [`FacetQuery`]. Bounds are inclusive and in the unit
/// values are written in: minor units for prices, the scaled integer for
/// integer attributes. A missing bound is open.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Any of these values of an enum, enum set or bool attribute; `true`
    /// and `false` for a bool.
    Values {
        /// The attribute's name.
        attribute: String,
        /// The values, at least one.
        values: Vec<String>,
    },
    /// A range of an integer attribute.
    Integer {
        /// The attribute's name.
        attribute: String,
        /// The lowest value, inclusive.
        min: Option<i64>,
        /// The highest value, inclusive.
        max: Option<i64>,
    },
    /// A range of prices in one currency. Variants priced in another
    /// currency, or not priced, do not pass it.
    Price {
        /// The ISO 4217 code.
        currency: String,
        /// The lowest amount, inclusive.
        min: Option<u64>,
        /// The highest amount, inclusive.
        max: Option<u64>,
    },
}

/// One facet of a [`FacetQuery`]: what to count. A facet's counts ignore
/// the filter on its own attribute, or for a price facet, the price
/// filter, and apply every other one: what the shopper would get by also
/// ticking that value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Facet {
    /// Each value of an enum, enum set or bool attribute.
    Values {
        /// The attribute's name.
        attribute: String,
    },
    /// Bands of an integer attribute, cut at `boundaries`: below the first,
    /// from each to just below the next, and from the last up.
    Integer {
        /// The attribute's name.
        attribute: String,
        /// Strictly increasing, 1 to [`MAX_BOUNDARIES`], above `i64::MIN`.
        boundaries: Vec<i64>,
    },
    /// Bands of prices in one currency, cut as for integers.
    Price {
        /// The ISO 4217 code.
        currency: String,
        /// Strictly increasing, 1 to [`MAX_BOUNDARIES`], above 0.
        boundaries: Vec<u64>,
    },
}

/// The answer to a [`FacetQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetCounts {
    /// How many products pass every filter.
    pub total: u64,
    /// The counts of each facet, in the query's order.
    pub facets: Vec<Vec<FacetCount>>,
}

/// How many products would remain with one more value ticked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetCount {
    /// The value or band.
    pub value: FacetValue,
    /// How many products.
    pub products: u64,
}

/// What a [`FacetCount`] counts.
///
/// A values facet lists only the values with products, in the order they
/// were declared, plus any value its own filter ticks, so that a ticked
/// value never disappears; a band facet lists every band, empty or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FacetValue {
    /// An attribute value, `true` or `false` for a bool.
    Value(String),
    /// A band of an integer attribute, both bounds inclusive.
    Integer {
        /// The lowest value; `None` for the first band.
        min: Option<i64>,
        /// The highest value; `None` for the last band.
        max: Option<i64>,
    },
    /// A band of prices, both bounds inclusive.
    Price {
        /// The lowest amount; `None` for the first band.
        min: Option<u64>,
        /// The highest amount; `None` for the last band.
        max: Option<u64>,
    },
}

/// Largest page [`Reader::search`](crate::Reader::search) returns.
pub const MAX_SEARCH_PAGE: u32 = 100;

/// Most words, the one being typed included, a search may hold.
pub const MAX_SEARCH_WORDS: usize = 32;

/// What [`Reader::search`](crate::Reader::search) looks for: products a
/// storefront shows whose text has every word typed, narrowed by filters,
/// in one order, a page at a time, with facet counts over the result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchQuery {
    /// What the shopper typed. Every word must match, in any searchable
    /// field or an enum value's name; a last word not followed by a space
    /// is a prefix. Empty searches everything in scope.
    pub text: String,
    /// The category to search in, with its subcategories; `None` for the
    /// whole catalog.
    pub category: Option<String>,
    /// As in [`FacetQuery`].
    pub filters: Vec<Filter>,
    /// As in [`FacetQuery`]: counted over the result, text always applied.
    pub facets: Vec<Facet>,
    /// As in [`FacetQuery`].
    pub only_purchasable: bool,
    /// The order of the results.
    pub sort: Sort,
    /// The page, from 0.
    pub page: u32,
    /// Products per page, 1 to [`MAX_SEARCH_PAGE`].
    pub size: u32,
}

/// The order of search results. Every order ends with the newest product
/// first, which never ties, so pages are stable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Sort {
    /// By match score: for each word, the weight of the best field it
    /// matched in — title 4, an enum value's name 2, a text attribute or
    /// SKU 2, description 1 — summed, for the product's best variant.
    /// Without text, as [`Sort::Newest`].
    Relevance,
    /// The most recently created first.
    Newest,
    /// By the lowest price, in `currency`, among the variants that matched;
    /// products without one last.
    PriceLowest {
        /// The ISO 4217 code.
        currency: String,
    },
    /// By the highest price, in `currency`, among the variants that
    /// matched; products without one last.
    PriceHighest {
        /// The ISO 4217 code.
        currency: String,
    },
    /// The category's own order of the products directly in it, then the
    /// products of its subcategories. Needs a category.
    CategoryRank,
}

/// The answer to a [`SearchQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// How many products matched.
    pub total: u64,
    /// The page's products, by external id, in order.
    pub products: Vec<String>,
    /// The facet counts over the result, in the query's order.
    pub facets: Vec<Vec<FacetCount>>,
    /// Whether the word being typed starts more terms than search expands
    /// it into: typing more narrows it.
    pub truncated: bool,
}
