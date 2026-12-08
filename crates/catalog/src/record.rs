//! The numbers that name what a key holds.
//!
//! These numbers are written into every key on disk. Changing one, or
//! reusing a retired one, makes old keys read with the wrong schema, often
//! without any error, because key fields carry no type tags
//! (`docs/design.md` §13, *Key encoding*). So:
//!
//! - never change a number;
//! - never reuse one: a retired number stays listed in [`RESERVED`];
//! - add new ones at the end.
//!
//! The tests in `src/tests/layout.rs` pin every number, so a change has to be
//! made twice to pass, and shows in review.

/// The second field of every key: which record it is, and so how the rest of
/// the key and its value are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u64)]
pub(crate) enum RecordType {
    /// System space. `(system, Tenant, id)` → the tenant's name, status
    /// and settings.
    Tenant = 1,
    /// System space. `(system, TenantByName, name)` → the tenant's id.
    TenantByName = 2,
    /// `(space, IdCounter, record type)` → the next id to allocate.
    IdCounter = 3,
    /// `(t, Product, p, …)`: a product and its parts, see [`Part`].
    Product = 4,
    /// `(t, ProductByExternalId, external id)` → product id.
    ProductByExternalId = 5,
    /// `(t, VariantByExternalId, sku)` → (product id, variant id).
    VariantByExternalId = 6,
    /// `(t, Category, c)` → the category.
    Category = 7,
    /// `(t, CategoryByExternalId, external id)` → category id.
    CategoryByExternalId = 8,
    /// `(t, CategoryTree, root id, …, c)` → empty. A subtree is a prefix.
    CategoryTree = 9,
    /// `(t, CategoryChildren, parent, rank, c)` → empty. Roots have parent 0.
    CategoryChildren = 10,
    /// `(t, CategoryMembers, c, rank, p)` → empty.
    CategoryMembers = 11,
    /// `(t, RelatedToRev, q, p)` → empty: product p shows q as related.
    RelatedToRev = 12,
    /// `(t, Attribute, a, …)`: an attribute definition and its enum values.
    Attribute = 13,
    /// `(t, AttributeByName, name)` → attribute id.
    AttributeByName = 14,
    /// `(t, AttributeValueByName, a, name)` → enum value id.
    AttributeValueByName = 15,
    /// `(t, Idempotency, key)` → the outcome of the request with that key.
    Idempotency = 16,
    /// `(t, IdempotencyByTime, created at, key)` → empty. Finds expired keys.
    IdempotencyByTime = 17,
    /// `(t, Postings, family, …, block)` → one block of a posting list: the
    /// documents carrying an attribute value, or in a visibility set. See
    /// [`Family`].
    Postings = 18,
    /// `(t, Documents, chunk)` → the product of each document in the chunk
    /// of [`DOCUMENTS_PER_CHUNK`](crate::index::DOCUMENTS_PER_CHUNK). Its
    /// counter allocates document numbers.
    Documents = 19,
    /// `(t, Ranges, family, …, value, document)` → empty: a document's value
    /// in a price or integer attribute, in value order, for range filters.
    /// See [`Family`].
    Ranges = 20,
    /// `(t, ValueTerms, version, term, a, v)` → empty: enum value `v` of
    /// attribute `a` has `term` in its name, as analyzer `version` makes
    /// it. Search finds a value's products through its posting list.
    ValueTerms = 21,
    /// System space. No keys of its own: `(system, IdCounter,
    /// ConfigVersion)` counts the changes to tenant records, the node's
    /// config version.
    ConfigVersion = 22,
    /// Tenant space. No keys of its own: `(t, IdCounter, WriteVersion)`
    /// counts the tenant's writes that changed something, its version.
    WriteVersion = 23,
    /// System space. `(system, Database)` → the secret that names each
    /// tenant's history in version tokens, made once per database.
    Database = 24,
    /// System space. `(system, Credential, id)` → a service's credential:
    /// its name, roles, scope and token hash. Its counter allocates ids.
    Credential = 25,
    /// System space. `(system, CredentialByHash, hash)` → the credential's
    /// id: how a call's token is looked up.
    CredentialByHash = 26,
    /// `(t, Shape, name)` → a registered shape: its text, version, and
    /// what of the schema it relies on (#104).
    Shape = 27,
    /// Tenant space. No keys of its own: `(t, IdCounter, ShapeVersion)`
    /// numbers the tenant's shape registrations, never reused.
    ShapeVersion = 28,
}

/// The sub-record after an id, for records that group their parts under
/// one prefix: a product's variants, prices, stock and edges, and an
/// attribute's enum values. One list for every family, pinned like
/// [`RecordType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u64)]
pub(crate) enum Part {
    /// `(t, Product, p, Variant, v)` → the variant.
    Variant = 1,
    /// `(t, Product, p, Variant, v, Price)` → its price.
    Price = 2,
    /// `(t, Product, p, Variant, v, Stock)` → its stock.
    Stock = 3,
    /// `(t, Product, p, Category, c)` → the product's rank in category c.
    Category = 4,
    /// `(t, Product, p, Related, q)` → q's position in p's related block.
    Related = 5,
    /// `(t, Attribute, a, Value, v)` → the enum value's name.
    Value = 6,
    /// `(t, Product, p, Variant, v, Availability)` → whether it is for sale.
    Availability = 7,
}

/// What follows `(t, Postings)` or `(t, Ranges)`, which says how the rest of
/// the key reads. One list, pinned like [`RecordType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u64)]
pub(crate) enum Family {
    /// `(t, Postings, Active, block)`: documents whose product is active.
    Active = 1,
    /// `(t, Postings, Purchasable, block)`: documents whose variant is
    /// available, in stock and priced.
    Purchasable = 2,
    /// `(t, Postings, Value, a, v, block)`: documents whose attribute `a`
    /// has value `v` — an enum value id, or 0 and 1 for a bool.
    Value = 3,
    /// A price in one currency. `(t, Postings, Price, currency, band,
    /// block)`: the documents in a band of prices.
    /// `(t, Ranges, Price, currency, amount, document)`: a document's price.
    Price = 4,
    /// A scaled integer attribute. `(t, Postings, Integer, a, band, block)`
    /// and `(t, Ranges, Integer, a, value, document)`, as for prices; bands
    /// and values are signed.
    Integer = 5,
    /// `(t, Postings, Category, c, block)`: documents whose product is
    /// directly in category `c`.
    Category = 6,
    /// `(t, Postings, Term, version, term, field, block)`: documents whose
    /// [`TextField`] `field` has `term`, as analyzer `version` makes it.
    /// Terms sort as strings, so a term's prefix is a key prefix: the keys
    /// are the term dictionary.
    Term = 7,
}

/// Which text of a product a term comes from, after `(t, Postings, Term,
/// version, term)`. One list, pinned like [`RecordType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u64)]
pub(crate) enum TextField {
    /// The product's title.
    Title = 1,
    /// The product's description.
    Description = 2,
    /// The text attributes of the variant, its product's under its own.
    Text = 3,
    /// The variant's external id, usually its SKU.
    Sku = 4,
}

/// Numbers once used and retired. Never assign them again.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by the tests that pin the numbers")
)]
pub(crate) const RESERVED: &[u64] = &[];

impl RecordType {
    pub(crate) const ALL: [RecordType; 28] = [
        RecordType::Tenant,
        RecordType::TenantByName,
        RecordType::IdCounter,
        RecordType::Product,
        RecordType::ProductByExternalId,
        RecordType::VariantByExternalId,
        RecordType::Category,
        RecordType::CategoryByExternalId,
        RecordType::CategoryTree,
        RecordType::CategoryChildren,
        RecordType::CategoryMembers,
        RecordType::RelatedToRev,
        RecordType::Attribute,
        RecordType::AttributeByName,
        RecordType::AttributeValueByName,
        RecordType::Idempotency,
        RecordType::IdempotencyByTime,
        RecordType::Postings,
        RecordType::Documents,
        RecordType::Ranges,
        RecordType::ValueTerms,
        RecordType::ConfigVersion,
        RecordType::WriteVersion,
        RecordType::Database,
        RecordType::Credential,
        RecordType::CredentialByHash,
        RecordType::Shape,
        RecordType::ShapeVersion,
    ];

    pub(crate) const fn number(self) -> u64 {
        self as u64
    }
}

impl TryFrom<u64> for RecordType {
    type Error = u64;

    fn try_from(number: u64) -> Result<RecordType, u64> {
        RecordType::ALL
            .into_iter()
            .find(|record| record.number() == number)
            .ok_or(number)
    }
}

impl Family {
    pub(crate) const ALL: [Family; 7] = [
        Family::Active,
        Family::Purchasable,
        Family::Value,
        Family::Price,
        Family::Integer,
        Family::Category,
        Family::Term,
    ];

    pub(crate) const fn number(self) -> u64 {
        self as u64
    }
}

impl TryFrom<u64> for Family {
    type Error = u64;

    fn try_from(number: u64) -> Result<Family, u64> {
        Family::ALL
            .into_iter()
            .find(|family| family.number() == number)
            .ok_or(number)
    }
}

impl Part {
    pub(crate) const ALL: [Part; 7] = [
        Part::Variant,
        Part::Price,
        Part::Stock,
        Part::Category,
        Part::Related,
        Part::Value,
        Part::Availability,
    ];

    pub(crate) const fn number(self) -> u64 {
        self as u64
    }
}

impl TryFrom<u64> for Part {
    type Error = u64;

    fn try_from(number: u64) -> Result<Part, u64> {
        Part::ALL
            .into_iter()
            .find(|part| part.number() == number)
            .ok_or(number)
    }
}

impl TextField {
    pub(crate) const ALL: [TextField; 4] = [
        TextField::Title,
        TextField::Description,
        TextField::Text,
        TextField::Sku,
    ];

    pub(crate) const fn number(self) -> u64 {
        self as u64
    }
}

impl TryFrom<u64> for TextField {
    type Error = u64;

    fn try_from(number: u64) -> Result<TextField, u64> {
        TextField::ALL
            .into_iter()
            .find(|field| field.number() == number)
            .ok_or(number)
    }
}
