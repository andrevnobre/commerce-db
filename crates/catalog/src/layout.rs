//! Where each record lives: the one place that turns records into keys and
//! keys back into records.
//!
//! Nothing outside this module builds or reads a key, so a key cannot be
//! written with one schema and read with another. The layout is described
//! in `docs/design.md` §14, *The catalog data model*.

use keys::{Key, KeyReader, Space, TenantId};
use std::ops::Bound;

use storage::KeyRange;

use crate::index::PostingKey;
use crate::ranges::{Currency, Field};
use crate::record::{Family, Part, RecordType, TextField};
use crate::terms::TermKey;
use crate::{Error, Result};

fn key(space: impl Into<Space>, record: RecordType) -> Key {
    Key::new(space.into()).u64(record.number())
}

/// The prefix every key of `tenant` starts with.
pub(crate) fn tenant_space(tenant: TenantId) -> Vec<u8> {
    Key::new(Space::Tenant(tenant)).finish()
}

// ---- System space -----------------------------------------------------------

pub(crate) fn tenant(id: TenantId) -> Vec<u8> {
    key(Space::System, RecordType::Tenant)
        .u64(id.get())
        .finish()
}

pub(crate) fn tenant_by_name(name: &str) -> Vec<u8> {
    key(Space::System, RecordType::TenantByName)
        .str(name)
        .finish()
}

pub(crate) fn credential(id: u64) -> Vec<u8> {
    key(Space::System, RecordType::Credential).u64(id).finish()
}

pub(crate) fn credential_by_hash(hash: &[u8; 32]) -> Vec<u8> {
    key(Space::System, RecordType::CredentialByHash)
        .bytes(hash)
        .finish()
}

pub(crate) fn shape(tenant: TenantId, name: &str) -> Vec<u8> {
    key(tenant, RecordType::Shape).str(name).finish()
}

pub(crate) fn shapes(tenant: TenantId) -> KeyRange {
    KeyRange::prefix(key(tenant, RecordType::Shape).finish())
}

pub(crate) fn database() -> Vec<u8> {
    key(Space::System, RecordType::Database).finish()
}

/// The counter that allocates ids of `record` in `space`.
pub(crate) fn id_counter(space: impl Into<Space>, record: RecordType) -> Vec<u8> {
    key(space, RecordType::IdCounter)
        .u64(record.number())
        .finish()
}

// ---- Products ---------------------------------------------------------------

/// One key in a product's family, everything under `(t, Product, p)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProductKey {
    /// `(t, Product, p)`: the header.
    Header,
    /// `(t, Product, p, Variant, v)`
    Variant(u64),
    /// `(t, Product, p, Variant, v, Price)`
    Price(u64),
    /// `(t, Product, p, Variant, v, Stock)`
    Stock(u64),
    /// `(t, Product, p, Variant, v, Availability)`
    Availability(u64),
    /// `(t, Product, p, Category, c)`
    Category(u64),
    /// `(t, Product, p, Related, q)`
    Related(u64),
}

impl ProductKey {
    pub(crate) fn encode(self, tenant: TenantId, product: u64) -> Vec<u8> {
        let key = product_key(tenant, product);
        match self {
            ProductKey::Header => key,
            ProductKey::Variant(v) => key.u64(Part::Variant.number()).u64(v),
            ProductKey::Price(v) => key
                .u64(Part::Variant.number())
                .u64(v)
                .u64(Part::Price.number()),
            ProductKey::Stock(v) => key
                .u64(Part::Variant.number())
                .u64(v)
                .u64(Part::Stock.number()),
            ProductKey::Availability(v) => key
                .u64(Part::Variant.number())
                .u64(v)
                .u64(Part::Availability.number()),
            ProductKey::Category(c) => key.u64(Part::Category.number()).u64(c),
            ProductKey::Related(q) => key.u64(Part::Related.number()).u64(q),
        }
        .finish()
    }

    /// Reads a key from a scan of [`product_family`], which must be of
    /// `product`.
    pub(crate) fn decode(tenant: TenantId, product: u64, key: &[u8]) -> Result<ProductKey> {
        let prefix = product_key(tenant, product).finish();
        let rest = key
            .strip_prefix(prefix.as_slice())
            .ok_or_else(|| corrupt_key("outside its product", key))?;
        let mut reader = KeyReader::new(rest);
        if reader.remaining().is_empty() {
            return Ok(ProductKey::Header);
        }
        let decoded = match part(&mut reader, key)? {
            Part::Variant => {
                let v = reader.u64()?;
                if reader.remaining().is_empty() {
                    ProductKey::Variant(v)
                } else {
                    match part(&mut reader, key)? {
                        Part::Price => ProductKey::Price(v),
                        Part::Stock => ProductKey::Stock(v),
                        Part::Availability => ProductKey::Availability(v),
                        _ => return Err(corrupt_key("unexpected variant part", key)),
                    }
                }
            }
            Part::Category => ProductKey::Category(reader.u64()?),
            Part::Related => ProductKey::Related(reader.u64()?),
            _ => return Err(corrupt_key("unexpected product part", key)),
        };
        reader.finish()?;
        Ok(decoded)
    }
}

fn product_key(tenant: TenantId, product: u64) -> Key {
    key(tenant, RecordType::Product).u64(product)
}

/// Every key of one product: its header, variants, prices, stock and the
/// forward half of its edges, in that order.
pub(crate) fn product_family(tenant: TenantId, product: u64) -> KeyRange {
    KeyRange::prefix(product_key(tenant, product).finish())
}

pub(crate) fn product_by_external_id(tenant: TenantId, external_id: &str) -> Vec<u8> {
    key(tenant, RecordType::ProductByExternalId)
        .str(external_id)
        .finish()
}

pub(crate) fn variant_by_external_id(tenant: TenantId, sku: &str) -> Vec<u8> {
    key(tenant, RecordType::VariantByExternalId)
        .str(sku)
        .finish()
}

// ---- Categories -------------------------------------------------------------

pub(crate) fn category(tenant: TenantId, id: u64) -> Vec<u8> {
    key(tenant, RecordType::Category).u64(id).finish()
}

pub(crate) fn category_by_external_id(tenant: TenantId, external_id: &str) -> Vec<u8> {
    key(tenant, RecordType::CategoryByExternalId)
        .str(external_id)
        .finish()
}

fn tree_key(tenant: TenantId, path: &[u64]) -> Key {
    path.iter()
        .fold(key(tenant, RecordType::CategoryTree), |key, &id| {
            key.u64(id)
        })
}

/// `(t, CategoryTree, path…)`, the tree entry of the category at the end of
/// `path`.
pub(crate) fn category_tree(tenant: TenantId, path: &[u64]) -> Vec<u8> {
    tree_key(tenant, path).finish()
}

/// The tree entries of the category at the end of `path` and all of its
/// descendants, parents before children.
pub(crate) fn category_subtree(tenant: TenantId, path: &[u64]) -> KeyRange {
    KeyRange::prefix(tree_key(tenant, path).finish())
}

/// The path in a key from [`category_subtree`].
pub(crate) fn decode_category_tree(tenant: TenantId, key: &[u8]) -> Result<Vec<u64>> {
    let mut reader = reader_after(tenant, RecordType::CategoryTree, key)?;
    let mut path = Vec::new();
    while !reader.remaining().is_empty() {
        path.push(reader.u64()?);
    }
    Ok(path)
}

pub(crate) fn category_child(tenant: TenantId, parent: u64, rank: u64, child: u64) -> Vec<u8> {
    key(tenant, RecordType::CategoryChildren)
        .u64(parent)
        .u64(rank)
        .u64(child)
        .finish()
}

/// The children of `parent` (0 for the roots), in rank order.
pub(crate) fn category_children(tenant: TenantId, parent: u64) -> KeyRange {
    KeyRange::prefix(
        key(tenant, RecordType::CategoryChildren)
            .u64(parent)
            .finish(),
    )
}

/// The child id in a key from [`category_children`].
pub(crate) fn decode_category_child(tenant: TenantId, key: &[u8]) -> Result<u64> {
    let mut reader = reader_after(tenant, RecordType::CategoryChildren, key)?;
    let (_parent, _rank, child) = (reader.u64()?, reader.u64()?, reader.u64()?);
    reader.finish()?;
    Ok(child)
}

pub(crate) fn category_member(tenant: TenantId, category: u64, rank: u64, product: u64) -> Vec<u8> {
    key(tenant, RecordType::CategoryMembers)
        .u64(category)
        .u64(rank)
        .u64(product)
        .finish()
}

/// The products in `category`, by rank, then by product id.
pub(crate) fn category_members(tenant: TenantId, category: u64) -> KeyRange {
    KeyRange::prefix(
        key(tenant, RecordType::CategoryMembers)
            .u64(category)
            .finish(),
    )
}

/// The (rank, product id) in a key from [`category_members`].
pub(crate) fn decode_category_member(tenant: TenantId, key: &[u8]) -> Result<(u64, u64)> {
    let mut reader = reader_after(tenant, RecordType::CategoryMembers, key)?;
    let (_category, rank, product) = (reader.u64()?, reader.u64()?, reader.u64()?);
    reader.finish()?;
    Ok((rank, product))
}

// ---- Related products -------------------------------------------------------

/// `(t, RelatedToRev, shown, shown_by)`
pub(crate) fn related_rev(tenant: TenantId, shown: u64, shown_by: u64) -> Vec<u8> {
    key(tenant, RecordType::RelatedToRev)
        .u64(shown)
        .u64(shown_by)
        .finish()
}

/// The products whose related block shows `shown`.
pub(crate) fn related_rev_of(tenant: TenantId, shown: u64) -> KeyRange {
    KeyRange::prefix(key(tenant, RecordType::RelatedToRev).u64(shown).finish())
}

/// The product that shows the other, in a key from [`related_rev_of`].
pub(crate) fn decode_related_rev(tenant: TenantId, key: &[u8]) -> Result<u64> {
    let mut reader = reader_after(tenant, RecordType::RelatedToRev, key)?;
    let (_shown, shown_by) = (reader.u64()?, reader.u64()?);
    reader.finish()?;
    Ok(shown_by)
}

// ---- Attributes -------------------------------------------------------------

pub(crate) fn attribute(tenant: TenantId, id: u64) -> Vec<u8> {
    key(tenant, RecordType::Attribute).u64(id).finish()
}

pub(crate) fn attribute_value(tenant: TenantId, attribute: u64, value: u64) -> Vec<u8> {
    key(tenant, RecordType::Attribute)
        .u64(attribute)
        .u64(Part::Value.number())
        .u64(value)
        .finish()
}

/// An attribute's enum values, in id order.
pub(crate) fn attribute_values(tenant: TenantId, attribute: u64) -> KeyRange {
    KeyRange::prefix(
        key(tenant, RecordType::Attribute)
            .u64(attribute)
            .u64(Part::Value.number())
            .finish(),
    )
}

/// The value id in a key from [`attribute_values`].
pub(crate) fn decode_attribute_value(tenant: TenantId, key: &[u8]) -> Result<u64> {
    let mut reader = reader_after(tenant, RecordType::Attribute, key)?;
    let _attribute = reader.u64()?;
    if part(&mut reader, key)? != Part::Value {
        return Err(corrupt_key("not an attribute value", key));
    }
    let value = reader.u64()?;
    reader.finish()?;
    Ok(value)
}

/// The index entries of an attribute's enum values, by name.
pub(crate) fn attribute_values_by_name(tenant: TenantId, attribute: u64) -> KeyRange {
    KeyRange::prefix(
        key(tenant, RecordType::AttributeValueByName)
            .u64(attribute)
            .finish(),
    )
}

pub(crate) fn attribute_by_name(tenant: TenantId, name: &str) -> Vec<u8> {
    key(tenant, RecordType::AttributeByName).str(name).finish()
}

pub(crate) fn attribute_value_by_name(tenant: TenantId, attribute: u64, name: &str) -> Vec<u8> {
    key(tenant, RecordType::AttributeValueByName)
        .u64(attribute)
        .str(name)
        .finish()
}

// ---- The attribute index ---------------------------------------------------

/// The prefix of every block of one posting list.
fn posting_list(tenant: TenantId, list: &PostingKey) -> Key {
    let key = key(tenant, RecordType::Postings);
    match *list {
        PostingKey::Active => key.u64(Family::Active.number()),
        PostingKey::Purchasable => key.u64(Family::Purchasable.number()),
        PostingKey::Value { attribute, value } => {
            key.u64(Family::Value.number()).u64(attribute).u64(value)
        }
        PostingKey::Band { field, band } => field_key(key, field).u64(FINE).i64(band),
        PostingKey::Wide { field, band } => field_key(key, field).u64(WIDE).i64(band),
        PostingKey::Category { category } => key.u64(Family::Category.number()).u64(category),
    }
}

/// A range field's family and its currency or attribute.
fn field_key(key: Key, field: Field) -> Key {
    match field {
        Field::Price { currency } => key.u64(Family::Price.number()).str(currency.as_str()),
        Field::Integer { attribute } => key.u64(Family::Integer.number()).u64(attribute),
    }
}

/// A value of a range field, which must be in the field's domain.
fn field_value(key: Key, field: Field, value: i128) -> Key {
    match field {
        Field::Price { .. } => key.u64(u64::try_from(value).expect("a price is a u64")),
        Field::Integer { .. } => key.i64(i64::try_from(value).expect("an integer is an i64")),
    }
}

/// Reads the field after a family number that names one.
fn read_field(family: Family, reader: &mut KeyReader<'_>, key: &[u8]) -> Result<Field> {
    match family {
        Family::Price => {
            let code = reader.str()?;
            let currency =
                Currency::new(&code).ok_or_else(|| corrupt_key("invalid currency", key))?;
            Ok(Field::Price { currency })
        }
        Family::Integer => Ok(Field::Integer {
            attribute: reader.u64()?,
        }),
        Family::Active | Family::Purchasable | Family::Value | Family::Category | Family::Term => {
            Err(corrupt_key("not a range family", key))
        }
    }
}

fn read_value(field: Field, reader: &mut KeyReader<'_>) -> Result<i128> {
    Ok(match field {
        Field::Price { .. } => reader.u64()?.into(),
        Field::Integer { .. } => reader.i64()?.into(),
    })
}

/// One block of a posting list.
pub(crate) fn posting(tenant: TenantId, list: &PostingKey, block: u64) -> Vec<u8> {
    posting_list(tenant, list).u64(block).finish()
}

/// Every block of a posting list, in block order.
pub(crate) fn posting_blocks(tenant: TenantId, list: &PostingKey) -> KeyRange {
    KeyRange::prefix(posting_list(tenant, list).finish())
}

/// The list and block of a key from [`posting_blocks`] or the whole
/// `Postings` record type.
pub(crate) fn decode_posting(tenant: TenantId, key: &[u8]) -> Result<(PostingKey, u64)> {
    let mut reader = reader_after(tenant, RecordType::Postings, key)?;
    let list = match Family::try_from(reader.u64()?) {
        Ok(Family::Active) => PostingKey::Active,
        Ok(Family::Purchasable) => PostingKey::Purchasable,
        Ok(Family::Value) => PostingKey::Value {
            attribute: reader.u64()?,
            value: reader.u64()?,
        },
        Ok(Family::Category) => PostingKey::Category {
            category: reader.u64()?,
        },
        Ok(family @ (Family::Price | Family::Integer)) => {
            let field = read_field(family, &mut reader, key)?;
            match reader.u64()? {
                FINE => PostingKey::Band {
                    field,
                    band: reader.i64()?,
                },
                WIDE => PostingKey::Wide {
                    field,
                    band: reader.i64()?,
                },
                _ => return Err(corrupt_key("unknown band level", key)),
            }
        }
        Ok(Family::Term) => return Err(corrupt_key("a term posting", key)),
        Err(_) => return Err(corrupt_key("unknown posting family", key)),
    };
    let block = reader.u64()?;
    reader.finish()?;
    Ok((list, block))
}

/// A range field's band lists, then its wide band lists.
const FINE: u64 = 0;
const WIDE: u64 = 1;

/// The band lists of `field` from band `first` to `last`, inclusive, in
/// band order and then block order; the wide band lists if `wide`.
pub(crate) fn posting_bands(
    tenant: TenantId,
    field: Field,
    wide: bool,
    first: i64,
    last: i64,
) -> KeyRange {
    let level = if wide { WIDE } else { FINE };
    let prefix = || field_key(key(tenant, RecordType::Postings), field).u64(level);
    let end = KeyRange::prefix(prefix().i64(last).finish()).end().clone();
    KeyRange::new(Bound::Included(prefix().i64(first).finish().into()), end)
}

/// `(t, Ranges, field, value, document)`
pub(crate) fn range_value(tenant: TenantId, field: Field, value: i128, document: u64) -> Vec<u8> {
    field_value(
        field_key(key(tenant, RecordType::Ranges), field),
        field,
        value,
    )
    .u64(document)
    .finish()
}

/// The ordered keys of `field` with a value from `low` to `high`,
/// inclusive, both in the field's domain.
pub(crate) fn range_values(tenant: TenantId, field: Field, low: i128, high: i128) -> KeyRange {
    let prefix = || field_key(key(tenant, RecordType::Ranges), field);
    let end = KeyRange::prefix(field_value(prefix(), field, high).finish())
        .end()
        .clone();
    KeyRange::new(
        Bound::Included(field_value(prefix(), field, low).finish().into()),
        end,
    )
}

/// Reads the documents of keys from [`range_values`] of one field, checking
/// only the field's prefix once and the fields after it: the hot loop of a
/// range scan.
pub(crate) struct RangeDocuments {
    prefix: Vec<u8>,
    field: Field,
}

impl RangeDocuments {
    pub(crate) fn new(tenant: TenantId, field: Field) -> RangeDocuments {
        RangeDocuments {
            prefix: field_key(key(tenant, RecordType::Ranges), field).finish(),
            field,
        }
    }

    /// The document of `key`.
    pub(crate) fn document(&self, key: &[u8]) -> Result<u64> {
        Ok(self.entry(key)?.1)
    }

    /// The value and document of `key`.
    pub(crate) fn entry(&self, key: &[u8]) -> Result<(i128, u64)> {
        let rest = key
            .strip_prefix(self.prefix.as_slice())
            .ok_or_else(|| corrupt_key("outside its range field", key))?;
        let mut reader = KeyReader::new(rest);
        let value = read_value(self.field, &mut reader)?;
        let document = reader.u64()?;
        reader.finish()?;
        Ok((value, document))
    }
}

/// The field, value and document of a key from [`range_values`] or the
/// whole `Ranges` record type.
pub(crate) fn decode_range_value(tenant: TenantId, key: &[u8]) -> Result<(Field, i128, u64)> {
    let mut reader = reader_after(tenant, RecordType::Ranges, key)?;
    let family =
        Family::try_from(reader.u64()?).map_err(|_| corrupt_key("unknown range family", key))?;
    let field = read_field(family, &mut reader, key)?;
    let value = read_value(field, &mut reader)?;
    let document = reader.u64()?;
    reader.finish()?;
    Ok((field, value, document))
}

// ---- The term index ---------------------------------------------------------

/// `(t, Postings, Term, version)`: every term posting of the current
/// analyzer.
fn terms(tenant: TenantId) -> Key {
    key(tenant, RecordType::Postings)
        .u64(Family::Term.number())
        .u64(text::VERSION.into())
}

/// One block of a term's posting list in one field.
pub(crate) fn term_posting(tenant: TenantId, term: &TermKey, block: u64) -> Vec<u8> {
    terms(tenant)
        .str(&term.term)
        .u64(term.field.number())
        .u64(block)
        .finish()
}

/// Every block of `term`, in every field: field order, then block order.
pub(crate) fn term_blocks(tenant: TenantId, term: &str) -> KeyRange {
    KeyRange::prefix(terms(tenant).str(term).finish())
}

/// Every block of every term that starts with `prefix`, in term order.
///
/// Strings are encoded byte for byte, with only `00` escaped, so the bytes
/// of a prefix start the bytes of every term it is a prefix of. Terms are
/// alphanumeric and never hold a `00`.
pub(crate) fn term_prefix(tenant: TenantId, prefix: &str) -> KeyRange {
    let mut start = terms(tenant).finish();
    start.extend_from_slice(prefix.as_bytes());
    KeyRange::prefix(start)
}

/// The term, field and block of a key from [`term_blocks`] or
/// [`term_prefix`].
pub(crate) fn decode_term_posting(tenant: TenantId, key: &[u8]) -> Result<(TermKey, u64)> {
    let mut reader = reader_after(tenant, RecordType::Postings, key)?;
    if reader.u64()? != Family::Term.number() || reader.u64()? != u64::from(text::VERSION) {
        return Err(corrupt_key("not a term posting of this analyzer", key));
    }
    let term = reader.str()?;
    let field =
        TextField::try_from(reader.u64()?).map_err(|_| corrupt_key("unknown text field", key))?;
    let block = reader.u64()?;
    reader.finish()?;
    Ok((TermKey { field, term }, block))
}

fn value_terms(tenant: TenantId) -> Key {
    key(tenant, RecordType::ValueTerms).u64(text::VERSION.into())
}

/// `(t, ValueTerms, version, term, a, v)`
pub(crate) fn value_term(tenant: TenantId, term: &str, attribute: u64, value: u64) -> Vec<u8> {
    value_terms(tenant)
        .str(term)
        .u64(attribute)
        .u64(value)
        .finish()
}

/// The enum values with `term` in their names.
pub(crate) fn value_term_entries(tenant: TenantId, term: &str) -> KeyRange {
    KeyRange::prefix(value_terms(tenant).str(term).finish())
}

/// The enum values with a term starting with `prefix` in their names, as
/// [`term_prefix`].
pub(crate) fn value_term_prefix(tenant: TenantId, prefix: &str) -> KeyRange {
    let mut start = value_terms(tenant).finish();
    start.extend_from_slice(prefix.as_bytes());
    KeyRange::prefix(start)
}

/// The term, attribute and value of a key from [`value_term_entries`] or
/// [`value_term_prefix`].
pub(crate) fn decode_value_term(tenant: TenantId, key: &[u8]) -> Result<(String, u64, u64)> {
    let mut reader = reader_after(tenant, RecordType::ValueTerms, key)?;
    if reader.u64()? != u64::from(text::VERSION) {
        return Err(corrupt_key("a value term of another analyzer", key));
    }
    let term = reader.str()?;
    let (attribute, value) = (reader.u64()?, reader.u64()?);
    reader.finish()?;
    Ok((term, attribute, value))
}

/// The chunk of the document → product map.
pub(crate) fn documents(tenant: TenantId, chunk: u64) -> Vec<u8> {
    key(tenant, RecordType::Documents).u64(chunk).finish()
}

// ---- Idempotency ------------------------------------------------------------

pub(crate) fn idempotency(tenant: TenantId, key: &str) -> Vec<u8> {
    self::key(tenant, RecordType::Idempotency).str(key).finish()
}

pub(crate) fn idempotency_by_time(tenant: TenantId, created_at: u64, key: &str) -> Vec<u8> {
    self::key(tenant, RecordType::IdempotencyByTime)
        .u64(created_at)
        .str(key)
        .finish()
}

/// The time index entries of keys created before `cutoff`, oldest first.
pub(crate) fn idempotency_created_before(tenant: TenantId, cutoff: u64) -> KeyRange {
    let all = KeyRange::prefix(key(tenant, RecordType::IdempotencyByTime).finish());
    KeyRange::new(
        all.start().clone(),
        Bound::Excluded(
            key(tenant, RecordType::IdempotencyByTime)
                .u64(cutoff)
                .finish()
                .into(),
        ),
    )
}

/// The (created at, key) in a key from [`idempotency_created_before`].
pub(crate) fn decode_idempotency_by_time(tenant: TenantId, key: &[u8]) -> Result<(u64, String)> {
    let mut reader = reader_after(tenant, RecordType::IdempotencyByTime, key)?;
    let (created_at, idempotency_key) = (reader.u64()?, reader.str()?);
    reader.finish()?;
    Ok((created_at, idempotency_key))
}

// ---- Whole record types -----------------------------------------------------

/// Every key of `record` in `space`.
pub(crate) fn all_of(space: impl Into<Space>, record: RecordType) -> KeyRange {
    KeyRange::prefix(key(space, record).finish())
}

/// The keys of `record` in `space` that sort after `(space, record,
/// after)`: the next page of an index by external id or name, whose keys
/// are that triple.
pub(crate) fn after_name(space: impl Into<Space>, record: RecordType, after: &str) -> KeyRange {
    let space = space.into();
    let all = all_of(space, record);
    let from = key(space, record).str(after).finish();
    KeyRange::new(Bound::Excluded(from.into()), all.end().clone())
}

// ---- Any key ----------------------------------------------------------------

/// A key of a tenant's space, as far as telling what a write changed needs:
/// records nothing reads for an answer are [`TenantKey::Other`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TenantKey {
    /// A key in product `p`'s family.
    Product(u64, ProductKey),
    /// `(t, ProductByExternalId, id)`
    ProductByExternalId(String),
    /// `(t, Category, c)`
    Category(u64),
    /// `(t, CategoryByExternalId, id)`
    CategoryByExternalId(String),
    /// `(t, CategoryMembers, c, rank, p)`
    CategoryMember(u64),
    /// `(t, Attribute, a)`
    Attribute(u64),
    /// `(t, Attribute, a, Value, v)`
    AttributeValue(u64),
    /// `(t, Shape, name)`
    Shape(String),
    /// Anything else: indexes the records above already cover, the
    /// category tree, counters and idempotency records.
    Other,
}

impl TenantKey {
    /// Reads any key of `tenant`'s space.
    pub(crate) fn decode(tenant: TenantId, key: &[u8]) -> Result<TenantKey> {
        let mut reader = KeyReader::new(key);
        if reader.space()? != Space::Tenant(tenant) {
            return Err(corrupt_key("outside its tenant", key));
        }
        let record = RecordType::try_from(reader.u64()?)
            .map_err(|_| corrupt_key("unknown record type", key))?;
        let decoded = match record {
            RecordType::Product => {
                let product = reader.u64()?;
                return Ok(TenantKey::Product(
                    product,
                    ProductKey::decode(tenant, product, key)?,
                ));
            }
            RecordType::ProductByExternalId => TenantKey::ProductByExternalId(reader.str()?),
            RecordType::Category => TenantKey::Category(reader.u64()?),
            RecordType::CategoryByExternalId => TenantKey::CategoryByExternalId(reader.str()?),
            RecordType::CategoryMembers => {
                let (category, _rank, _product) = (reader.u64()?, reader.u64()?, reader.u64()?);
                TenantKey::CategoryMember(category)
            }
            RecordType::Attribute => {
                let attribute = reader.u64()?;
                if reader.remaining().is_empty() {
                    TenantKey::Attribute(attribute)
                } else {
                    match part(&mut reader, key)? {
                        Part::Value => {
                            reader.u64()?;
                            TenantKey::AttributeValue(attribute)
                        }
                        _ => return Err(corrupt_key("unexpected attribute part", key)),
                    }
                }
            }
            RecordType::Shape => TenantKey::Shape(reader.str()?),
            _ => return Ok(TenantKey::Other),
        };
        reader.finish()?;
        Ok(decoded)
    }
}

// ---- Reading ----------------------------------------------------------------

/// A reader positioned after the space and record type of `key`, which must
/// be `record` in `tenant`.
pub(crate) fn reader_after(
    tenant: TenantId,
    record: RecordType,
    key: &[u8],
) -> Result<KeyReader<'_>> {
    let mut reader = KeyReader::new(key);
    if reader.space()? != Space::Tenant(tenant) || reader.u64()? != record.number() {
        return Err(corrupt_key("unexpected space or record type", key));
    }
    Ok(reader)
}

fn part(reader: &mut KeyReader<'_>, key: &[u8]) -> Result<Part> {
    Part::try_from(reader.u64()?).map_err(|_| corrupt_key("unknown part", key))
}

fn corrupt_key(what: &str, key: &[u8]) -> Error {
    Error::Corruption(format!("key {key:02X?}: {what}"))
}
