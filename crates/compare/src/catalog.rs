//! The probe's catalog as a catalog file (`stack::file`), and a catalog
//! file as the engine's write operations.
//!
//! The same file loads both systems: `stack load` puts it in Postgres, and
//! [`crate::engine::load`] sends it through the engine's `Import`.

use server::proto;
use stack::file::{Kind, Line};

use crate::{Error, Result};

/// The probe's catalog for `config`, as catalog file lines.
pub fn probe_catalog(config: &probe::Config) -> Result<Vec<Line>> {
    let (schema, ops) = probe::catalog_ops(config);
    Ok(stack::export::fold(schema.iter().chain(&ops))?)
}

/// What the engine is sent: the schema, applied first, then the catalog,
/// imported in chunks.
#[derive(Debug, Default)]
pub struct Ops {
    /// Attribute declarations and enum values.
    pub schema: Vec<proto::WriteOp>,
    /// Categories and products, then the related blocks, which need every
    /// product to exist.
    pub catalog: Vec<proto::WriteOp>,
    /// Products, for the import's count.
    pub products: u64,
}

/// `lines` as the engine's write operations.
pub fn ops(lines: &[Line]) -> Result<Ops> {
    use proto::write_op::Op;
    let mut ops = Ops::default();
    let mut related = Vec::new();
    let op = |op: Op| proto::WriteOp { op: Some(op) };
    for line in lines {
        match line {
            Line::Attribute(a) => {
                let kind = match a.kind {
                    Kind::Enum => proto::AttributeKind::Enum,
                    Kind::EnumSet => proto::AttributeKind::EnumSet,
                    Kind::Integer => proto::AttributeKind::Integer,
                    Kind::Bool => proto::AttributeKind::Bool,
                    Kind::Text => proto::AttributeKind::Text,
                };
                ops.schema
                    .push(op(Op::DefineAttribute(proto::DefineAttribute {
                        name: a.name.clone(),
                        kind: kind.into(),
                        scale: a.scale.unwrap_or(0),
                    })));
                for value in &a.values {
                    ops.schema.push(op(Op::AddEnumValue(proto::AddEnumValue {
                        attribute: a.name.clone(),
                        value: value.clone(),
                    })));
                }
            }
            Line::Category(c) => ops.catalog.push(op(Op::PutCategory(proto::CategoryInput {
                external_id: c.id.clone(),
                name: c.name.clone(),
                slug: c.slug.clone(),
                parent: c.parent.clone(),
                rank: c.rank,
            }))),
            Line::Product(p) => {
                let kinds = &lines;
                let status = match p.status.as_str() {
                    "draft" => proto::Status::Draft,
                    "active" => proto::Status::Active,
                    "archived" => proto::Status::Archived,
                    other => return Err(Error::Other(format!("{}: status {other}", p.id))),
                };
                let variants = p
                    .variants
                    .iter()
                    .map(|v| {
                        Ok(proto::VariantInput {
                            external_id: v.sku.clone(),
                            attributes: attributes(kinds, &v.attributes)?,
                            price: Some(proto::Price {
                                amount_minor: v.price_minor,
                                currency: v.currency.clone(),
                            }),
                        })
                    })
                    .collect::<Result<_>>()?;
                ops.catalog.push(op(Op::UpsertProduct(proto::ProductInput {
                    external_id: p.id.clone(),
                    status: status.into(),
                    title: p.title.clone(),
                    description: p.description.clone(),
                    attributes: attributes(kinds, &p.attributes)?,
                    variants,
                })));
                ops.products += 1;
                for v in &p.variants {
                    if v.stock != 0 {
                        ops.catalog.push(op(Op::AdjustStock(proto::AdjustStock {
                            sku: v.sku.clone(),
                            delta: v.stock,
                            allow_negative: v.stock < 0,
                        })));
                    }
                }
                for c in &p.categories {
                    ops.catalog.push(op(Op::LinkCategory(proto::LinkCategory {
                        product: p.id.clone(),
                        category: c.category.clone(),
                        rank: c.rank,
                    })));
                }
                for r in &p.related {
                    related.push(op(Op::LinkRelated(proto::LinkRelated {
                        product: p.id.clone(),
                        shown: r.product.clone(),
                        position: r.position,
                    })));
                }
            }
        }
    }
    ops.catalog.extend(related);
    Ok(ops)
}

/// Attribute values in the engine's types, read with their declarations.
fn attributes(
    lines: &[Line],
    values: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<std::collections::HashMap<String, proto::AttributeValue>> {
    use proto::attribute_value::Value as V;
    values
        .iter()
        .map(|(name, value)| {
            let kind = lines
                .iter()
                .find_map(|line| match line {
                    Line::Attribute(a) if a.name == *name => Some(a.kind),
                    _ => None,
                })
                .ok_or_else(|| Error::Other(format!("attribute {name} is not declared")))?;
            let bad = || Error::Other(format!("attribute {name}: {value} is not a {kind:?}"));
            let value = match kind {
                Kind::Enum => V::Enum(value.as_str().ok_or_else(bad)?.to_owned()),
                Kind::Text => V::Text(value.as_str().ok_or_else(bad)?.to_owned()),
                Kind::Integer => V::Integer(value.as_i64().ok_or_else(bad)?),
                Kind::Bool => V::Bool(value.as_bool().ok_or_else(bad)?),
                Kind::EnumSet => V::EnumSet(proto::EnumSet {
                    values: value
                        .as_array()
                        .ok_or_else(bad)?
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned).ok_or_else(bad))
                        .collect::<Result<_>>()?,
                }),
            };
            Ok((name.clone(), proto::AttributeValue { value: Some(value) }))
        })
        .collect()
}
