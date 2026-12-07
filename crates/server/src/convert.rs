//! Between the engine's types and the wire's. The two are kept apart on
//! purpose: the wire is a public contract and the engine's types are not,
//! so each changes without the other.

use std::collections::{BTreeSet, HashMap};

use catalog::{
    Ack, AttributeKind, AttributeValue, Attributes, CategoryInput, History, Link, OpResult, Price,
    ProductInput, Status, Unlink, VariantInput, Version, WriteOp,
};
use shapes::{CategoryPage, CategoryRef, ProductCard, ProductView, VariantView};
use tonic::Status as Failure;

use crate::proto;

// ---- Out: answers -----------------------------------------------------------

pub(crate) fn version(version: Version, history: History) -> Vec<u8> {
    version.to_bytes(history)
}

/// A version from a request: empty for none. One from another tenant or
/// another database, or from before versions were per tenant, is invalid:
/// waiting for it would never end.
pub(crate) fn at_least(bytes: &[u8], history: History) -> Result<Option<Version>, Failure> {
    if bytes.is_empty() {
        return Ok(None);
    }
    Version::from_bytes(bytes, history)
        .map(Some)
        .map_err(|error| Failure::invalid_argument(format!("at_least: {error}")))
}

fn price(price: &Price) -> proto::Price {
    proto::Price {
        amount_minor: price.amount_minor,
        currency: price.currency.clone(),
    }
}

fn attribute(value: &AttributeValue) -> proto::AttributeValue {
    use proto::attribute_value::Value;
    let value = match value {
        AttributeValue::Enum(value) => Value::Enum(value.clone()),
        AttributeValue::EnumSet(values) => Value::EnumSet(proto::EnumSet {
            values: values.iter().cloned().collect(),
        }),
        AttributeValue::Integer(value) => Value::Integer(*value),
        AttributeValue::Bool(value) => Value::Bool(*value),
        AttributeValue::Text(value) => Value::Text(value.clone()),
    };
    proto::AttributeValue { value: Some(value) }
}

fn attributes(attributes: &Attributes) -> HashMap<String, proto::AttributeValue> {
    attributes
        .iter()
        .map(|(name, value)| (name.clone(), attribute(value)))
        .collect()
}

fn category_ref(category: &CategoryRef) -> proto::CategoryRef {
    proto::CategoryRef {
        id: category.id.clone(),
        name: category.name.clone(),
        slug: category.slug.clone(),
    }
}

fn variant(variant: &VariantView) -> proto::VariantView {
    proto::VariantView {
        sku: variant.sku.clone(),
        attributes: attributes(&variant.attributes),
        price: variant.price.as_ref().map(price),
        stock: variant.stock,
        available: variant.available,
        purchasable: variant.purchasable,
    }
}

pub(crate) fn product_view(view: &ProductView) -> proto::ProductView {
    proto::ProductView {
        id: view.id.clone(),
        title: view.title.clone(),
        description: view.description.clone(),
        attributes: attributes(&view.attributes),
        variants: view.variants.iter().map(variant).collect(),
        breadcrumbs: view
            .breadcrumbs
            .iter()
            .map(|crumbs| proto::Breadcrumb {
                categories: crumbs.iter().map(category_ref).collect(),
            })
            .collect(),
        price_from: view.price_from.as_ref().map(price),
        purchasable: view.purchasable,
    }
}

pub(crate) fn card(card: &ProductCard) -> proto::ProductCard {
    proto::ProductCard {
        id: card.id.clone(),
        title: card.title.clone(),
        price_from: card.price_from.as_ref().map(price),
        purchasable: card.purchasable,
    }
}

pub(crate) fn category_page(page: &CategoryPage) -> proto::CategoryPage {
    proto::CategoryPage {
        breadcrumb: page.breadcrumb.iter().map(category_ref).collect(),
        products: page.products.iter().map(card).collect(),
        has_next: page.has_next,
    }
}

pub(crate) fn ack(ack: &Ack, history: History) -> proto::Ack {
    use proto::op_result::Result as Outcome;
    let results = ack
        .results
        .iter()
        .map(|result| {
            let outcome = match *result {
                OpResult::Done => Outcome::Done(proto::Done {}),
                OpResult::Created => Outcome::Created(proto::Done {}),
                OpResult::Updated => Outcome::Updated(proto::Done {}),
                OpResult::Stock(stock) => Outcome::Stock(stock),
                OpResult::Unlinked(removed) => Outcome::Unlinked(removed),
            };
            proto::OpResult {
                result: Some(outcome),
            }
        })
        .collect();
    proto::Ack {
        results,
        version: version(ack.version, history),
        replayed: ack.replayed,
    }
}

// ---- Facets and search ------------------------------------------------------

/// The filters of a request; a malformed one is reported with its index.
pub(crate) fn filters(filters: Vec<proto::Filter>) -> Result<Vec<catalog::Filter>, Failure> {
    use proto::filter::Filter as F;
    filters
        .into_iter()
        .enumerate()
        .map(|(index, filter)| match filter.filter {
            Some(F::Values(f)) => Ok(catalog::Filter::Values {
                attribute: f.attribute,
                values: f.values,
            }),
            Some(F::Integer(f)) => Ok(catalog::Filter::Integer {
                attribute: f.attribute,
                min: f.min,
                max: f.max,
            }),
            Some(F::Price(f)) => Ok(catalog::Filter::Price {
                currency: f.currency,
                min: f.min,
                max: f.max,
            }),
            None => Err(Failure::invalid_argument(format!("filter {index}: empty"))),
        })
        .collect()
}

/// The facets of a request; a malformed one is reported with its index.
pub(crate) fn facets(facets: Vec<proto::Facet>) -> Result<Vec<catalog::Facet>, Failure> {
    use proto::facet::Facet as F;
    facets
        .into_iter()
        .enumerate()
        .map(|(index, facet)| match facet.facet {
            Some(F::Values(f)) => Ok(catalog::Facet::Values {
                attribute: f.attribute,
            }),
            Some(F::Integer(f)) => Ok(catalog::Facet::Integer {
                attribute: f.attribute,
                boundaries: f.boundaries,
            }),
            Some(F::Price(f)) => Ok(catalog::Facet::Price {
                currency: f.currency,
                boundaries: f.boundaries,
            }),
            None => Err(Failure::invalid_argument(format!("facet {index}: empty"))),
        })
        .collect()
}

/// A search's order; absent is relevance.
pub(crate) fn sort(sort: Option<proto::Sort>) -> catalog::Sort {
    use proto::sort::Sort as S;
    match sort.and_then(|sort| sort.sort) {
        None | Some(S::Relevance(_)) => catalog::Sort::Relevance,
        Some(S::Newest(_)) => catalog::Sort::Newest,
        Some(S::PriceLowest(p)) => catalog::Sort::PriceLowest {
            currency: p.currency,
        },
        Some(S::PriceHighest(p)) => catalog::Sort::PriceHighest {
            currency: p.currency,
        },
        Some(S::CategoryRank(_)) => catalog::Sort::CategoryRank,
    }
}

pub(crate) fn facet_results(facets: &[Vec<catalog::FacetCount>]) -> Vec<proto::FacetResult> {
    use proto::facet_count::Value;
    facets
        .iter()
        .map(|counts| proto::FacetResult {
            counts: counts
                .iter()
                .map(|count| proto::FacetCount {
                    value: Some(match &count.value {
                        catalog::FacetValue::Value(name) => Value::Name(name.clone()),
                        catalog::FacetValue::Integer { min, max } => {
                            Value::Integer(proto::IntegerBand {
                                min: *min,
                                max: *max,
                            })
                        }
                        catalog::FacetValue::Price { min, max } => Value::Price(proto::PriceBand {
                            min: *min,
                            max: *max,
                        }),
                    }),
                    products: count.products,
                })
                .collect(),
        })
        .collect()
}

pub(crate) fn facet_counts(counts: &catalog::FacetCounts) -> proto::FacetCountsResult {
    proto::FacetCountsResult {
        total: counts.total,
        facets: facet_results(&counts.facets),
    }
}

pub(crate) fn search_page(page: &shapes::SearchPage) -> proto::SearchPage {
    proto::SearchPage {
        total: page.total,
        products: page.products.iter().map(card).collect(),
        facets: facet_results(&page.facets),
        truncated: page.truncated,
    }
}

// ---- In: writes -------------------------------------------------------------

/// The operations of a request; a malformed one is reported with its index.
pub(crate) fn ops(ops: Vec<proto::WriteOp>) -> Result<Vec<WriteOp>, Failure> {
    ops.into_iter()
        .enumerate()
        .map(|(index, op)| {
            write_op(op)
                .map_err(|why| Failure::invalid_argument(format!("operation {index}: {why}")))
        })
        .collect()
}

fn write_op(op: proto::WriteOp) -> Result<WriteOp, String> {
    use proto::write_op::Op;
    Ok(match op.op.ok_or("no operation")? {
        Op::UpsertProduct(input) => WriteOp::UpsertProduct(product_input(input)?),
        Op::DeleteProduct(op) => WriteOp::DeleteProduct {
            product: op.product,
        },
        Op::SetPrice(op) => WriteOp::SetPrice {
            sku: op.sku,
            price: price_in(op.price.ok_or("set_price has no price")?),
        },
        Op::AdjustStock(op) => WriteOp::AdjustStock {
            sku: op.sku,
            delta: op.delta,
            allow_negative: op.allow_negative,
        },
        Op::SetAvailability(op) => WriteOp::SetAvailability {
            sku: op.sku,
            available: op.available,
        },
        Op::PutCategory(input) => WriteOp::PutCategory(CategoryInput {
            external_id: input.external_id,
            name: input.name,
            slug: input.slug,
            parent: input.parent,
            rank: input.rank,
        }),
        Op::MoveCategory(op) => WriteOp::MoveCategory {
            category: op.category,
            parent: op.parent,
        },
        Op::DeleteCategory(op) => WriteOp::DeleteCategory {
            category: op.category,
        },
        Op::DefineAttribute(op) => {
            use proto::AttributeKind as Kind;
            let kind = match Kind::try_from(op.kind).map_err(|_| "unknown attribute kind")? {
                Kind::Unspecified => return Err("attribute kind unspecified".into()),
                Kind::Enum => AttributeKind::Enum,
                Kind::EnumSet => AttributeKind::EnumSet,
                Kind::Integer => AttributeKind::Integer { scale: op.scale },
                Kind::Bool => AttributeKind::Bool,
                Kind::Text => AttributeKind::Text,
            };
            WriteOp::DefineAttribute {
                name: op.name,
                kind,
            }
        }
        Op::AddEnumValue(op) => WriteOp::AddEnumValue {
            attribute: op.attribute,
            value: op.value,
        },
        Op::RenameEnumValue(op) => WriteOp::RenameEnumValue {
            attribute: op.attribute,
            from: op.from,
            to: op.to,
        },
        Op::LinkCategory(op) => WriteOp::Link(Link::InCategory {
            product: op.product,
            category: op.category,
            rank: op.rank,
        }),
        Op::UnlinkCategory(op) => WriteOp::Unlink(Unlink::InCategory {
            product: op.product,
            category: op.category,
        }),
        Op::LinkRelated(op) => WriteOp::Link(Link::RelatedTo {
            product: op.product,
            shown: op.shown,
            position: op.position,
        }),
        Op::UnlinkRelated(op) => WriteOp::Unlink(Unlink::RelatedTo {
            product: op.product,
            shown: op.shown,
        }),
    })
}

fn price_in(price: proto::Price) -> Price {
    Price {
        amount_minor: price.amount_minor,
        currency: price.currency,
    }
}

fn product_input(input: proto::ProductInput) -> Result<ProductInput, String> {
    use proto::Status as Wire;
    let status = match Wire::try_from(input.status).map_err(|_| "unknown status")? {
        Wire::Unspecified => return Err("status unspecified".into()),
        Wire::Draft => Status::Draft,
        Wire::Active => Status::Active,
        Wire::Archived => Status::Archived,
    };
    Ok(ProductInput {
        external_id: input.external_id,
        status,
        title: input.title,
        description: input.description,
        attributes: attributes_in(input.attributes)?,
        variants: input
            .variants
            .into_iter()
            .map(|variant| {
                Ok(VariantInput {
                    external_id: variant.external_id,
                    attributes: attributes_in(variant.attributes)?,
                    price: variant.price.map(price_in),
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

fn attributes_in(attributes: HashMap<String, proto::AttributeValue>) -> Result<Attributes, String> {
    use proto::attribute_value::Value;
    attributes
        .into_iter()
        .map(|(name, value)| {
            let value = match value.value {
                Some(Value::Enum(value)) => AttributeValue::Enum(value),
                Some(Value::EnumSet(set)) => {
                    AttributeValue::EnumSet(set.values.into_iter().collect::<BTreeSet<_>>())
                }
                Some(Value::Integer(value)) => AttributeValue::Integer(value),
                Some(Value::Bool(value)) => AttributeValue::Bool(value),
                Some(Value::Text(value)) => AttributeValue::Text(value),
                None => return Err(format!("attribute {name:?} has no value")),
            };
            Ok((name, value))
        })
        .collect()
}

// ---- Inspection -------------------------------------------------------------

pub(crate) fn record_kind(kind: i32) -> Result<catalog::RecordKind, Failure> {
    use proto::RecordKind as Wire;
    match Wire::try_from(kind) {
        Ok(Wire::Product) => Ok(catalog::RecordKind::Product),
        Ok(Wire::Category) => Ok(catalog::RecordKind::Category),
        Ok(Wire::Attribute) => Ok(catalog::RecordKind::Attribute),
        _ => Err(Failure::invalid_argument(
            "record kind unspecified or unknown",
        )),
    }
}

pub(crate) fn record(record: Record) -> proto::get_record_response::Record {
    use proto::get_record_response::Record as Wire;
    match record {
        Record::Product(p) => Wire::Product(proto::ProductRecord {
            id: p.external_id,
            status: match p.status {
                catalog::Status::Draft => proto::Status::Draft,
                catalog::Status::Active => proto::Status::Active,
                catalog::Status::Archived => proto::Status::Archived,
            } as i32,
            title: p.title,
            description: p.description,
            attributes: attributes(&p.attributes),
            variants: p
                .variants
                .iter()
                .map(|v| proto::VariantRecord {
                    sku: v.external_id.clone(),
                    attributes: attributes(&v.attributes),
                    price: v.price.as_ref().map(price),
                    stock: v.stock,
                    available: v.available,
                })
                .collect(),
            categories: p
                .categories
                .into_iter()
                .map(|m| proto::Membership {
                    category: m.category,
                    rank: m.rank,
                })
                .collect(),
            related: p.related,
        }),
        Record::Category(c) => Wire::Category(proto::CategoryRecord {
            id: c.external_id,
            name: c.name,
            slug: c.slug,
            parent: c.parent,
            rank: c.rank,
            depth: u32::try_from(c.depth).unwrap_or(u32::MAX),
        }),
        Record::Attribute(a) => Wire::Attribute(attribute_def(a)),
    }
}

/// An attribute's definition on the wire.
pub(crate) fn attribute_def(a: catalog::AttributeDef) -> proto::AttributeRecord {
    use proto::AttributeKind as Kind;
    let (kind, scale) = match a.kind {
        AttributeKind::Enum => (Kind::Enum, 0),
        AttributeKind::EnumSet => (Kind::EnumSet, 0),
        AttributeKind::Integer { scale } => (Kind::Integer, scale),
        AttributeKind::Bool => (Kind::Bool, 0),
        AttributeKind::Text => (Kind::Text, 0),
    };
    proto::AttributeRecord {
        name: a.name,
        kind: kind as i32,
        scale,
        values: a.values,
    }
}

/// A record as the catalog holds it.
pub(crate) enum Record {
    Product(catalog::Product),
    Category(catalog::Category),
    Attribute(catalog::AttributeDef),
}

pub(crate) fn tag(tag: &catalog::Tag) -> proto::Tag {
    use proto::tag::Kind;
    let kind = match tag {
        catalog::Tag::Product(id) => Kind::Product(id.clone()),
        catalog::Tag::ProductCard(id) => Kind::ProductCard(id.clone()),
        catalog::Tag::Related(id) => Kind::Related(id.clone()),
        catalog::Tag::Category(id) => Kind::Category(id.clone()),
        catalog::Tag::CategoryMembers(id) => Kind::CategoryMembers(id.clone()),
        catalog::Tag::Attribute(name) => Kind::Attribute(name.clone()),
        catalog::Tag::Shape(name) => Kind::Shape(name.clone()),
    };
    proto::Tag { kind: Some(kind) }
}

pub(crate) fn closure(closure: &shapes::Closure, history: History) -> proto::Closure {
    let at = closure
        .at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        });
    proto::Closure {
        version: version(closure.version, history),
        changed: closure.changed.iter().map(tag).collect(),
        dropped: closure.dropped,
        took_ns: u64::try_from(closure.took.as_nanos()).unwrap_or(u64::MAX),
        at_unix_ms: at,
    }
}

pub(crate) fn stats(
    stats: &shapes::Stats,
    tenant: Option<(shapes::TenantStats, proto::TenantUsage)>,
    config_version: u64,
) -> proto::EngineStats {
    proto::EngineStats {
        config_version,
        hits: stats.hits,
        misses: stats.misses,
        coalesced: stats.coalesced,
        stored: stats.stored,
        stale: stats.stale,
        evicted: stats.evicted,
        invalidated: stats.invalidated,
        closures: stats.closures,
        largest_closure: stats.largest_closure,
        closure_ns: u64::try_from(stats.closure_time.as_nanos()).unwrap_or(u64::MAX),
        cleared: stats.cleared,
        answer_bytes: stats.answer_bytes,
        answer_bytes_cap: 0,
        capped: stats.capped,
        computed: stats.computed,
        tenant: tenant.map(|(t, usage)| proto::TenantStats {
            usage: Some(usage),
            kept: t.kept as u64,
            kept_bytes: t.kept_bytes as u64,
            budget_bytes: t.byte_budget as u64,
            budget: t.budget as u64,
            remembered: t.remembered as u64,
            write_to_visible: t.write_to_visible.as_ref().map(latency),
        }),
    }
}

fn latency(distribution: &shapes::Coarse) -> proto::Latency {
    let nanos = |d: std::time::Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
    let at = |quantile| nanos(distribution.quantile(quantile));
    proto::Latency {
        count: distribution.count(),
        p50_ns: at(0.5),
        p90_ns: at(0.9),
        p99_ns: at(0.99),
        p999_ns: at(0.999),
        max_ns: nanos(distribution.max()),
        buckets: distribution
            .buckets()
            .map(|(le, count)| proto::LatencyBucket {
                le_ns: nanos(le),
                count,
            })
            .collect(),
    }
}

pub(crate) fn role(role: catalog::Role) -> proto::Role {
    use catalog::Role;
    match role {
        Role::Read => proto::Role::Read,
        Role::Write => proto::Role::Write,
        Role::Import => proto::Role::Import,
        Role::Inspect => proto::Role::Inspect,
        Role::Admin => proto::Role::Admin,
        Role::Validate => proto::Role::Validate,
        Role::Register => proto::Role::Register,
    }
}

/// The roles of a new credential: each one known.
pub(crate) fn roles(roles: &[i32]) -> Result<std::collections::BTreeSet<catalog::Role>, Failure> {
    roles
        .iter()
        .map(|&number| {
            catalog::Role::ALL
                .into_iter()
                .find(|&role| role_number(role) == number)
                .ok_or_else(|| Failure::invalid_argument(format!("unknown role {number}")))
        })
        .collect()
}

fn role_number(role: catalog::Role) -> i32 {
    self::role(role) as i32
}

pub(crate) fn tenant_status(status: catalog::TenantStatus) -> proto::TenantStatus {
    match status {
        catalog::TenantStatus::Active => proto::TenantStatus::Active,
        catalog::TenantStatus::Suspended => proto::TenantStatus::Suspended,
    }
}

pub(crate) fn from_tenant_status(status: i32) -> Result<catalog::TenantStatus, Failure> {
    match proto::TenantStatus::try_from(status) {
        Ok(proto::TenantStatus::Active) => Ok(catalog::TenantStatus::Active),
        Ok(proto::TenantStatus::Suspended) => Ok(catalog::TenantStatus::Suspended),
        _ => Err(Failure::invalid_argument(
            "status must be active or suspended",
        )),
    }
}

pub(crate) fn tenant_settings(settings: catalog::TenantSettings) -> proto::TenantSettings {
    proto::TenantSettings {
        max_answers: settings.max_answers,
        max_answer_bytes: settings.max_answer_bytes,
        max_write_rate: settings.max_write_rate,
        max_stored_bytes: settings.max_stored_bytes,
    }
}

pub(crate) fn from_tenant_settings(
    settings: Option<proto::TenantSettings>,
) -> catalog::TenantSettings {
    let settings = settings.unwrap_or_default();
    catalog::TenantSettings {
        max_answers: settings.max_answers,
        max_answer_bytes: settings.max_answer_bytes,
        max_write_rate: settings.max_write_rate,
        max_stored_bytes: settings.max_stored_bytes,
    }
}

/// A parameter's type on the wire.
pub(crate) fn param_type(kind: shapes::registered::ParamKind) -> proto::ParamType {
    use shapes::registered::ParamKind;
    match kind {
        ParamKind::Text => proto::ParamType::Text,
        ParamKind::Integer => proto::ParamType::Integer,
        ParamKind::Bool => proto::ParamType::Bool,
        ParamKind::TextList => proto::ParamType::TextList,
        ParamKind::Filters => proto::ParamType::Filters,
    }
}

/// A column's type on the wire, and its scale for a decimal.
pub(crate) fn column_type(field: &shapes::registered::Field) -> (proto::ColumnType, u32) {
    use catalog::AttributeKind;
    use shapes::registered::Field;
    match field {
        Field::Id | Field::Title | Field::Description => (proto::ColumnType::Text, 0),
        Field::Price => (proto::ColumnType::Money, 0),
        Field::Purchasable => (proto::ColumnType::Bool, 0),
        Field::Attribute { kind, .. } => match kind {
            AttributeKind::Enum | AttributeKind::Text => (proto::ColumnType::Text, 0),
            AttributeKind::EnumSet => (proto::ColumnType::TextList, 0),
            AttributeKind::Integer { scale } => (proto::ColumnType::Decimal, *scale),
            AttributeKind::Bool => (proto::ColumnType::Bool, 0),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upsert(status: proto::Status) -> proto::WriteOp {
        proto::WriteOp {
            op: Some(proto::write_op::Op::UpsertProduct(proto::ProductInput {
                external_id: "p1".into(),
                status: status as i32,
                ..Default::default()
            })),
        }
    }

    #[test]
    fn an_unspecified_enum_is_refused_with_the_operations_index() {
        let error = ops(vec![
            upsert(proto::Status::Active),
            upsert(proto::Status::Unspecified),
        ])
        .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        assert_eq!(error.message(), "operation 1: status unspecified");

        let define = proto::WriteOp {
            op: Some(proto::write_op::Op::DefineAttribute(
                proto::DefineAttribute {
                    name: "size".into(),
                    kind: 99,
                    scale: 0,
                },
            )),
        };
        assert!(ops(vec![define]).is_err());
    }

    #[test]
    fn an_empty_version_is_none_and_garbage_is_refused() {
        let catalog = catalog::Catalog::new(storage::MemoryStorage::new());
        let t = catalog.create_tenant("acme").unwrap();
        let history = catalog.history(t).unwrap();
        assert_eq!(at_least(&[], history).unwrap(), None);
        let garbage = at_least(&[0xFF], history).unwrap_err();
        assert_eq!(garbage.code(), tonic::Code::InvalidArgument);
    }
}
