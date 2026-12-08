//! Read-only answers for operators (`docs/design.md` §7, *Inspection
//! replaces the ad-hoc query*): which tenants and records exist, and what a
//! record looks like as stored, key by key.
//!
//! A closed set of questions, like everything else: nothing here takes a
//! key range or a predicate from the caller, so it cannot become a query
//! language through the back door.

use keys::{KeyReader, Space, TenantId};
use storage::{Bytes, KeyRange, Snapshot, Storage};

use crate::catalog::{Reader, View};
use crate::layout::{self, ProductKey};
use crate::record::{Part, RecordType};
use crate::{Catalog, Error, Result, stored};

/// Most records one page lists.
pub const MAX_RECORDS_PAGE: usize = 100;

/// Most keys one record's family shows: a category's members are listed up
/// to this many.
const MAX_FAMILY: usize = 200;

/// The kinds of record an operator can list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// Products, by external id.
    Product,
    /// Categories, by external id.
    Category,
    /// Attributes, by name.
    Attribute,
}

/// One record in a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordSummary {
    /// The external id, or the attribute's name.
    pub id: String,
    /// What people call it: a product's title, a category's name, an
    /// attribute's kind.
    pub label: String,
    /// One line more: a product's status and variants, a category's parent.
    pub detail: String,
}

/// One stored key and its value, readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    /// The key as a tuple, such as `(t7, Product, 1, Variant, 2, Price)`.
    pub key: String,
    /// The key's bytes.
    pub key_bytes: Vec<u8>,
    /// The value, decoded: the stored message, or empty for index entries
    /// that are all key.
    pub value: String,
    /// The value's size in bytes.
    pub value_size: usize,
}

impl<S: Storage> Catalog<S> {
    /// Every tenant, by name, with its id.
    pub fn tenants(&self) -> Result<Vec<(String, TenantId)>> {
        let view = self.view(Space::System)?;
        view.scan(&layout::all_of(Space::System, RecordType::TenantByName))?
            .into_iter()
            .map(|(key, value)| {
                let mut reader = KeyReader::new(&key);
                let (_, _) = (reader.space()?, reader.u64()?);
                let name = reader.str()?;
                let id: stored::IdRef = stored::decode(&value)?;
                let id = TenantId::new(id.id)
                    .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has id 0")))?;
                Ok((name, id))
            })
            .collect()
    }
}

impl<Sn: Snapshot> Reader<Sn> {
    /// Up to `limit` (at most [`MAX_RECORDS_PAGE`]) records of `kind`, by
    /// id, after `after` if given.
    pub fn records(
        &self,
        kind: RecordKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RecordSummary>> {
        let view = &self.view;
        let tenant = view.tenant();
        let index = match kind {
            RecordKind::Product => RecordType::ProductByExternalId,
            RecordKind::Category => RecordType::CategoryByExternalId,
            RecordKind::Attribute => RecordType::AttributeByName,
        };
        let range = match after {
            Some(after) => layout::after_name(tenant, index, after),
            None => layout::all_of(tenant, index),
        };
        view.scan_limit(&range, limit.clamp(1, MAX_RECORDS_PAGE))?
            .into_iter()
            .map(|(key, value)| {
                let id = layout::reader_after(tenant, index, &key)?.str()?;
                let internal: stored::IdRef = stored::decode(&value)?;
                summary(view, kind, id, internal.id)
            })
            .collect()
    }

    /// Every stored key of one record — its own keys and the index entries
    /// that point to it — in key order, or `None` if it does not exist.
    pub fn raw(&self, kind: RecordKind, id: &str) -> Result<Option<Vec<RawEntry>>> {
        let view = &self.view;
        let tenant = view.tenant();
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut ranges: Vec<KeyRange> = Vec::new();
        match kind {
            RecordKind::Product => {
                let Some(p) = view.product_id(id)? else {
                    return Ok(None);
                };
                keys.push(layout::product_by_external_id(tenant, id));
                ranges.push(layout::product_family(tenant, p));
                ranges.push(layout::related_rev_of(tenant, p));
                for (key, value) in view.scan(&layout::product_family(tenant, p))? {
                    match ProductKey::decode(tenant, p, &key)? {
                        ProductKey::Variant(_) => {
                            let variant: stored::Variant = stored::decode(&value)?;
                            keys.push(layout::variant_by_external_id(tenant, &variant.external_id));
                        }
                        ProductKey::Category(c) => {
                            let membership: stored::Membership = stored::decode(&value)?;
                            keys.push(layout::category_member(tenant, c, membership.rank, p));
                        }
                        _ => {}
                    }
                }
            }
            RecordKind::Category => {
                let Some(c) = view.category_id(id)? else {
                    return Ok(None);
                };
                let category = view.category_record(c)?;
                let parent = category
                    .path
                    .len()
                    .checked_sub(2)
                    .map_or(0, |i| category.path[i]);
                keys.push(layout::category_by_external_id(tenant, id));
                keys.push(layout::category(tenant, c));
                keys.push(layout::category_tree(tenant, &category.path));
                keys.push(layout::category_child(tenant, parent, category.rank, c));
                ranges.push(layout::category_members(tenant, c));
            }
            RecordKind::Attribute => {
                let Some(found) =
                    view.get::<stored::IdRef>(&layout::attribute_by_name(tenant, id))?
                else {
                    return Ok(None);
                };
                keys.push(layout::attribute_by_name(tenant, id));
                ranges.push(KeyRange::prefix(layout::attribute(tenant, found.id)));
                ranges.push(layout::attribute_values_by_name(tenant, found.id));
            }
        }
        let mut entries: Vec<(Vec<u8>, Bytes)> = Vec::new();
        for key in keys {
            if let Some(value) = view.raw(&key)? {
                entries.push((key, value));
            }
        }
        for range in &ranges {
            for (key, value) in view.scan_limit(range, MAX_FAMILY)? {
                entries.push((key.to_vec(), value));
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.dedup_by(|a, b| a.0 == b.0);
        Ok(Some(
            entries
                .into_iter()
                .map(|(key, value)| RawEntry {
                    key: describe_key(tenant, &key),
                    value: describe_value(tenant, &key, &value),
                    value_size: value.len(),
                    key_bytes: key,
                })
                .collect(),
        ))
    }
}

fn summary<Sn: Snapshot>(
    view: &View<Sn>,
    kind: RecordKind,
    id: String,
    internal: u64,
) -> Result<RecordSummary> {
    let tenant = view.tenant();
    Ok(match kind {
        RecordKind::Product => {
            let header = view.header(internal)?;
            let variants = view
                .scan(&layout::product_family(tenant, internal))?
                .iter()
                .filter(|(key, _)| {
                    matches!(
                        ProductKey::decode(tenant, internal, key),
                        Ok(ProductKey::Variant(_))
                    )
                })
                .count();
            let status = match header.status() {
                stored::Status::Draft => "draft",
                stored::Status::Active => "active",
                stored::Status::Archived => "archived",
                stored::Status::Unknown => "unknown",
            };
            RecordSummary {
                id,
                label: header.title,
                detail: format!(
                    "{status}, {variants} variant{}",
                    if variants == 1 { "" } else { "s" }
                ),
            }
        }
        RecordKind::Category => {
            let category = view.category_record(internal)?;
            let parent = match category.parent {
                0 => "root".to_owned(),
                parent => format!("in {}", view.category_record(parent)?.external_id),
            };
            RecordSummary {
                id,
                label: category.name,
                detail: format!("{parent}, rank {}", category.rank),
            }
        }
        RecordKind::Attribute => {
            let def: stored::Attribute = view
                .get(&layout::attribute(tenant, internal))?
                .ok_or_else(|| Error::Corruption(format!("attribute {id:?} has no record")))?;
            let kind = match def.kind() {
                stored::AttributeKind::Enum => "enum".to_owned(),
                stored::AttributeKind::EnumSet => "enum set".to_owned(),
                stored::AttributeKind::Integer => format!("integer, scale {}", def.scale),
                stored::AttributeKind::Bool => "bool".to_owned(),
                stored::AttributeKind::Text => "text".to_owned(),
                stored::AttributeKind::Unknown => "unknown".to_owned(),
            };
            RecordSummary {
                id,
                label: kind,
                detail: String::new(),
            }
        }
    })
}

/// A tenant key as a tuple of its elements, by the layout of its record
/// type; the bytes in hex if it cannot be read.
fn describe_key(tenant: TenantId, key: &[u8]) -> String {
    tuple(tenant, key).unwrap_or_else(|| format!("{key:02X?}"))
}

fn tuple(tenant: TenantId, key: &[u8]) -> Option<String> {
    let mut reader = KeyReader::new(key);
    if reader.space().ok()? != Space::Tenant(tenant) {
        return None;
    }
    let record = RecordType::try_from(reader.u64().ok()?).ok()?;
    let mut parts = vec![format!("t{}", tenant.get()), format!("{record:?}")];
    let number = |reader: &mut KeyReader<'_>| reader.u64().ok().map(|n| n.to_string());
    let name = |reader: &mut KeyReader<'_>| reader.str().ok().map(|s| format!("{s:?}"));
    match record {
        RecordType::Product => {
            let product = reader.u64().ok()?;
            parts.push(product.to_string());
            let part = |p: Part| format!("{p:?}");
            match ProductKey::decode(tenant, product, key).ok()? {
                ProductKey::Header => {}
                ProductKey::Variant(v) => parts.extend([part(Part::Variant), v.to_string()]),
                ProductKey::Price(v) => {
                    parts.extend([part(Part::Variant), v.to_string(), part(Part::Price)]);
                }
                ProductKey::Stock(v) => {
                    parts.extend([part(Part::Variant), v.to_string(), part(Part::Stock)]);
                }
                ProductKey::Availability(v) => {
                    parts.extend([part(Part::Variant), v.to_string(), part(Part::Availability)]);
                }
                ProductKey::Category(c) => parts.extend([part(Part::Category), c.to_string()]),
                ProductKey::Related(q) => parts.extend([part(Part::Related), q.to_string()]),
            }
            return Some(format!("({})", parts.join(", ")));
        }
        RecordType::Attribute => {
            parts.push(number(&mut reader)?);
            if !reader.remaining().is_empty() {
                let part = Part::try_from(reader.u64().ok()?).ok()?;
                parts.extend([format!("{part:?}"), number(&mut reader)?]);
            }
        }
        RecordType::ProductByExternalId
        | RecordType::VariantByExternalId
        | RecordType::CategoryByExternalId
        | RecordType::AttributeByName
        | RecordType::Shape
        | RecordType::Idempotency => parts.push(name(&mut reader)?),
        RecordType::AttributeValueByName | RecordType::IdempotencyByTime => {
            parts.push(number(&mut reader)?);
            parts.push(name(&mut reader)?);
        }
        RecordType::IdCounter => {
            let counted = RecordType::try_from(reader.u64().ok()?).ok()?;
            parts.push(format!("{counted:?}"));
        }
        RecordType::Postings => {
            match layout::decode_posting(tenant, key) {
                Ok((list, block)) => parts.extend([format!("{list:?}"), format!("block {block}")]),
                Err(_) => {
                    let (term, block) = layout::decode_term_posting(tenant, key).ok()?;
                    parts.extend([
                        format!("Term {:?}", term.term),
                        format!("{:?}", term.field),
                        format!("block {block}"),
                    ]);
                }
            }
            return Some(format!("({})", parts.join(", ")));
        }
        RecordType::ValueTerms => {
            let (term, attribute, value) = layout::decode_value_term(tenant, key).ok()?;
            parts.extend([
                format!("{term:?}"),
                attribute.to_string(),
                value.to_string(),
            ]);
            return Some(format!("({})", parts.join(", ")));
        }
        RecordType::Ranges => {
            let (field, value, document) = layout::decode_range_value(tenant, key).ok()?;
            parts.extend([
                format!("{field:?}"),
                value.to_string(),
                format!("document {document}"),
            ]);
            return Some(format!("({})", parts.join(", ")));
        }
        // Numbers only: ids, ranks, paths.
        _ => {
            while !reader.remaining().is_empty() {
                parts.push(number(&mut reader)?);
            }
        }
    }
    if !reader.remaining().is_empty() {
        return None;
    }
    Some(format!("({})", parts.join(", ")))
}

/// A stored value, decoded by what its key says it is.
fn describe_value(tenant: TenantId, key: &[u8], value: &[u8]) -> String {
    if value.is_empty() {
        return String::new();
    }
    let decoded = (|| -> Result<String> {
        let mut reader = KeyReader::new(key);
        let (_, record) = (reader.space()?, reader.u64()?);
        let record = RecordType::try_from(record)
            .map_err(|_| Error::Corruption("unknown record type".into()))?;
        Ok(match record {
            RecordType::Product => {
                let product = reader.u64()?;
                match ProductKey::decode(tenant, product, key)? {
                    ProductKey::Header => {
                        format!("{:?}", stored::decode::<stored::ProductHeader>(value)?)
                    }
                    ProductKey::Variant(_) => {
                        format!("{:?}", stored::decode::<stored::Variant>(value)?)
                    }
                    ProductKey::Price(_) => {
                        format!("{:?}", stored::decode::<stored::Price>(value)?)
                    }
                    ProductKey::Stock(_) => {
                        format!("{:?}", stored::decode::<stored::Stock>(value)?)
                    }
                    ProductKey::Availability(_) => {
                        format!("{:?}", stored::decode::<stored::Availability>(value)?)
                    }
                    ProductKey::Category(_) => {
                        format!("{:?}", stored::decode::<stored::Membership>(value)?)
                    }
                    ProductKey::Related(_) => {
                        format!("{:?}", stored::decode::<stored::Related>(value)?)
                    }
                }
            }
            RecordType::Category => format!("{:?}", stored::decode::<stored::Category>(value)?),
            RecordType::Attribute => {
                let _attribute = reader.u64()?;
                if reader.remaining().is_empty() {
                    format!("{:?}", stored::decode::<stored::Attribute>(value)?)
                } else {
                    format!("{:?}", stored::decode::<stored::Name>(value)?)
                }
            }
            RecordType::VariantByExternalId => {
                format!("{:?}", stored::decode::<stored::VariantRef>(value)?)
            }
            RecordType::ProductByExternalId
            | RecordType::CategoryByExternalId
            | RecordType::AttributeByName
            | RecordType::AttributeValueByName => {
                format!("{:?}", stored::decode::<stored::IdRef>(value)?)
            }
            RecordType::IdCounter => format!("{:?}", stored::decode::<stored::Counter>(value)?),
            RecordType::Postings => {
                let container = postings::Container::decode(value)
                    .map_err(|error| Error::Corruption(error.to_string()))?;
                let first: Vec<u16> = container.iter().take(16).collect();
                let more = if container.len() > first.len() {
                    ", …"
                } else {
                    ""
                };
                format!("{} documents, low bits {first:?}{more}", container.len())
            }
            RecordType::Documents => {
                format!("{:?}", stored::decode::<stored::DocumentChunk>(value)?)
            }
            RecordType::Shape => format!("{:?}", stored::decode::<stored::ShapeRecord>(value)?),
            _ => format!("{} bytes", value.len()),
        })
    })();
    decoded.unwrap_or_else(|_| format!("{value:02X?}"))
}
