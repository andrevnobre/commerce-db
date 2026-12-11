//! The values as they are stored: Protocol Buffers messages, declared here
//! rather than in a `.proto` file.
//!
//! These are the on-disk format, private to the crate and separate from the
//! public types in [`crate::model`] and from any wire format. A field's tag
//! is written into every value, so the rules of [`crate::record`] apply to
//! tags too: never change or reuse one, and never change a field's type.
//! A reader skips fields it does not know and gives fields it does not find
//! their default, which is how a field is added without a migration.
//!
//! Maps are `btree_map`, so that a value encodes to the same bytes every
//! time.

use std::collections::BTreeMap;

use prost::Message;

use crate::{Error, Result};

/// The next id to allocate. Value of `IdCounter`.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Counter {
    #[prost(uint64, tag = "1")]
    pub next: u64,
}

/// An id. Value of the external id indexes and of `TenantByName`.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct IdRef {
    #[prost(uint64, tag = "1")]
    pub id: u64,
}

/// A variant's full id. Value of `VariantByExternalId`.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct VariantRef {
    #[prost(uint64, tag = "1")]
    pub product: u64,
    #[prost(uint64, tag = "2")]
    pub variant: u64,
}

/// A name. Value of an attribute's enum values.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Name {
    #[prost(string, tag = "1")]
    pub name: String,
}

/// `(system, Tenant, id)`: a tenant's name, status and settings. Until
/// #82 the value was a [`Name`], whose one field is tag 1 here too, so an
/// old value reads as an active tenant with every setting unset.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct TenantRecord {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(enumeration = "TenantStatus", tag = "2")]
    pub status: i32,
    /// Unset: the node's default.
    #[prost(uint64, optional, tag = "3")]
    pub max_answers: Option<u64>,
    /// The config version of the last change; 0 before #82.
    #[prost(uint64, tag = "4")]
    pub changed_at: u64,
    /// Operations a second; unset: the node's default (#86).
    #[prost(uint64, optional, tag = "5")]
    pub max_write_rate: Option<u64>,
    /// Bytes; unset: the node's default (#86).
    #[prost(uint64, optional, tag = "6")]
    pub max_stored_bytes: Option<u64>,
    /// Bytes; unset: the node's default (#87).
    #[prost(uint64, optional, tag = "7")]
    pub max_answer_bytes: Option<u64>,
    /// How the tenant's index is laid out: 0 before #139 (range bands at
    /// the 1-2-5 series), 1 for bands at two significant digits alone,
    /// [`INDEX_FORMAT`] since the wide bands beside them.
    #[prost(uint32, tag = "8")]
    pub index_format: u32,
}

/// The index layout tenants are created with: range bands at two
/// significant digits, and wide bands of the 1-2-5 series beside them
/// (#139). A tenant with an older one is refused on open, as its band
/// lists would answer for the wrong bounds.
pub(crate) const INDEX_FORMAT: u32 = 2;

/// A tenant's status. Active is 0, so that a record without one is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum TenantStatus {
    Active = 0,
    Suspended = 1,
}

/// `(t, Product, p)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct ProductHeader {
    #[prost(string, tag = "1")]
    pub external_id: String,
    #[prost(enumeration = "Status", tag = "2")]
    pub status: i32,
    #[prost(string, tag = "3")]
    pub title: String,
    #[prost(string, tag = "4")]
    pub description: String,
    #[prost(btree_map = "uint64, message", tag = "5")]
    pub attributes: BTreeMap<u64, AttributeValue>,
    /// The next variant id: variant ids are relative to the product.
    #[prost(uint64, tag = "6")]
    pub next_variant: u64,
}

/// A product's status. 0 is never written: it is what a reader sees for a
/// status it does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum Status {
    Unknown = 0,
    Draft = 1,
    Active = 2,
    Archived = 3,
}

/// `(t, Product, p, Variant, v)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Variant {
    #[prost(string, tag = "1")]
    pub external_id: String,
    #[prost(btree_map = "uint64, message", tag = "2")]
    pub attributes: BTreeMap<u64, AttributeValue>,
    /// The variant's document number in the attribute index: allocated per
    /// tenant when the variant is created, never reused. 0 only in data
    /// written before the index existed.
    #[prost(uint64, tag = "3")]
    pub document: u64,
}

/// `(t, Product, p, Variant, v, Price)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Price {
    /// In the currency's minor unit: cents for BRL.
    #[prost(uint64, tag = "1")]
    pub amount_minor: u64,
    /// ISO 4217 code.
    #[prost(string, tag = "2")]
    pub currency: String,
}

/// `(t, Product, p, Variant, v, Stock)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Stock {
    #[prost(sint64, tag = "1")]
    pub quantity: i64,
}

/// `(t, Product, p, Variant, v, Availability)`. A variant without this key
/// is available.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Availability {
    #[prost(bool, tag = "1")]
    pub available: bool,
}

/// `(t, Product, p, Category, c)` → the product's rank in the category.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Membership {
    #[prost(uint64, tag = "1")]
    pub rank: u64,
}

/// `(t, Product, p, Related, q)` → q's place in p's related block.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Related {
    #[prost(uint64, tag = "1")]
    pub position: u64,
}

/// `(t, Category, c)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Category {
    #[prost(string, tag = "1")]
    pub external_id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub slug: String,
    /// 0 for a root.
    #[prost(uint64, tag = "4")]
    pub parent: u64,
    /// Order among its siblings.
    #[prost(uint64, tag = "5")]
    pub rank: u64,
    /// The ids from the root down to this category, itself included.
    #[prost(uint64, repeated, tag = "6")]
    pub path: Vec<u64>,
}

/// `(t, Attribute, a)`
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Attribute {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(enumeration = "AttributeKind", tag = "2")]
    pub kind: i32,
    /// For integers: the value is `stored / 10^scale`.
    #[prost(uint32, tag = "3")]
    pub scale: u32,
    /// The next enum value id.
    #[prost(uint64, tag = "4")]
    pub next_value: u64,
}

/// An attribute's type. 0 is never written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum AttributeKind {
    Unknown = 0,
    Enum = 1,
    EnumSet = 2,
    Integer = 3,
    Bool = 4,
    Text = 5,
}

/// One attribute's value on a product or variant.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct AttributeValue {
    #[prost(oneof = "Value", tags = "1, 2, 3, 4, 5")]
    pub value: Option<Value>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub(crate) enum Value {
    /// An enum value id.
    #[prost(uint64, tag = "1")]
    Enum(u64),
    /// Enum value ids, ascending.
    #[prost(message, tag = "2")]
    EnumSet(EnumSet),
    #[prost(sint64, tag = "3")]
    Integer(i64),
    #[prost(bool, tag = "4")]
    Bool(bool),
    #[prost(string, tag = "5")]
    Text(String),
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct EnumSet {
    #[prost(uint64, repeated, tag = "1")]
    pub values: Vec<u64>,
}

/// `(t, Documents, chunk)`: the product of each document in the chunk, by
/// the document's offset in it.
///
/// A packed list rather than a map, because a facet count decodes every
/// chunk its documents are in, and a map of a thousand entries decodes
/// slowly. Tag 1, the map, is retired.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct DocumentChunk {
    /// The product of the document at each offset, 0 where there is none
    /// (product ids start at 1), without trailing zeros.
    #[prost(uint64, repeated, tag = "2")]
    pub products: Vec<u64>,
}

impl DocumentChunk {
    /// The product of the document at `offset`.
    pub(crate) fn get(&self, offset: u32) -> Option<u64> {
        self.products
            .get(offset as usize)
            .copied()
            .filter(|&product| product != 0)
    }

    /// Maps the document at `offset` to `product`, or to none.
    pub(crate) fn set(&mut self, offset: u32, product: Option<u64>) {
        let offset = offset as usize;
        if self.products.len() <= offset {
            self.products.resize(offset + 1, 0);
        }
        self.products[offset] = product.unwrap_or(0);
        while self.products.last() == Some(&0) {
            self.products.pop();
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.products.is_empty()
    }
}

/// `(t, Idempotency, key)`: what a successful request returned.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct IdempotencyRecord {
    /// SHA-256 of the request's canonical form.
    #[prost(bytes = "vec", tag = "1")]
    pub fingerprint: Vec<u8>,
    /// Seconds since the Unix epoch.
    #[prost(uint64, tag = "2")]
    pub created_at: u64,
    /// One result per operation, in request order.
    #[prost(message, repeated, tag = "3")]
    pub results: Vec<OpResult>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct OpResult {
    #[prost(oneof = "Outcome", tags = "1, 2, 3, 4, 5")]
    pub outcome: Option<Outcome>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub(crate) enum Outcome {
    #[prost(bool, tag = "1")]
    Done(bool),
    #[prost(bool, tag = "2")]
    Created(bool),
    #[prost(bool, tag = "3")]
    Updated(bool),
    #[prost(sint64, tag = "4")]
    Stock(i64),
    #[prost(bool, tag = "5")]
    Unlinked(bool),
}

/// A [`Version`](crate::Version) as the bytes a client holds.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct VersionToken {
    /// The tenant's count of writes. The SDKs read this field to keep the
    /// newest of a store's versions: it stays field 1, a varint.
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    /// Which tenant of which database: [`History`](crate::History).
    #[prost(fixed64, tag = "2")]
    pub history: u64,
}

/// `(system, Credential, id)`: a service's credential. The token itself
/// is never stored, only its hash.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct CredentialRecord {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(bytes = "vec", tag = "2")]
    pub hash: Vec<u8>,
    /// [`Role`](crate::Role) numbers.
    #[prost(uint32, repeated, tag = "3")]
    pub roles: Vec<u32>,
    #[prost(bool, tag = "4")]
    pub all_tenants: bool,
    #[prost(uint64, repeated, tag = "5")]
    pub tenants: Vec<u64>,
    /// Seconds since the Unix epoch.
    #[prost(uint64, tag = "6")]
    pub created_at: u64,
}

/// `(t, Shape, name)`: a registered shape.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct ShapeRecord {
    /// The shape's text, in canonical form.
    #[prost(string, tag = "1")]
    pub text: String,
    /// Its registration's number in the tenant.
    #[prost(uint64, tag = "2")]
    pub version: u64,
    /// The attributes it reads.
    #[prost(string, repeated, tag = "3")]
    pub attributes: Vec<String>,
    /// The enum values it writes, as `attribute`, then the value, in
    /// pairs.
    #[prost(string, repeated, tag = "4")]
    pub values: Vec<String>,
    /// Seconds since the Unix epoch.
    #[prost(uint64, tag = "5")]
    pub registered_at: u64,
}

/// `(system, Database)`: the key of the database's history hashes.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct DatabaseSecret {
    #[prost(fixed64, tag = "1")]
    pub k0: u64,
    #[prost(fixed64, tag = "2")]
    pub k1: u64,
}

/// Decodes a stored value, reporting a failure as corruption: what the
/// crate wrote, it can read.
pub(crate) fn decode<M: Message + Default>(bytes: &[u8]) -> Result<M> {
    M::decode(bytes).map_err(|error| Error::Corruption(format!("undecodable value: {error}")))
}
