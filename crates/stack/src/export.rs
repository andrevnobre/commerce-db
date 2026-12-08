//! The benchmark catalog as a [catalog file](crate::file): the operations
//! `bench` builds its catalog from, folded into one line per attribute,
//! category and product.

use std::collections::{BTreeMap, HashMap};

use catalog::{AttributeKind, AttributeValue, Link, Status, WriteOp};
use serde_json::Value;

use crate::file::{Attribute, Category, Kind, Line, Placement, Product, Related, Variant};
use crate::{Error, Result};

/// Generates the benchmark catalog `config` describes and folds it into
/// lines. The same `config` gives the same file.
pub fn export(config: &bench::Config) -> Result<Vec<Line>> {
    let config = bench::Config {
        updates: 0,
        ..config.clone()
    };
    let recording = bench::record(&config).map_err(|e| Error::Export(e.to_string()))?;
    fold(recording.schema_ops.iter().chain(&recording.catalog_ops))
}

/// Folds `ops` into lines. Only the operations a load is made of are
/// accepted: declaring attributes and values, putting categories and
/// products, adding stock, prices and links.
pub fn fold<'a>(ops: impl IntoIterator<Item = &'a WriteOp>) -> Result<Vec<Line>> {
    let mut attributes: Vec<Attribute> = Vec::new();
    let mut categories: Vec<Category> = Vec::new();
    let mut products: Vec<Product> = Vec::new();
    let mut product_at: HashMap<String, usize> = HashMap::new();
    let mut sku_at: HashMap<String, (usize, usize)> = HashMap::new();
    for op in ops {
        match op {
            WriteOp::DefineAttribute { name, kind } => {
                let (kind, scale) = match kind {
                    AttributeKind::Enum => (Kind::Enum, None),
                    AttributeKind::EnumSet => (Kind::EnumSet, None),
                    AttributeKind::Integer { scale } => (Kind::Integer, Some(*scale)),
                    AttributeKind::Bool => (Kind::Bool, None),
                    AttributeKind::Text => (Kind::Text, None),
                };
                attributes.push(Attribute {
                    name: name.clone(),
                    kind,
                    scale,
                    values: Vec::new(),
                });
            }
            WriteOp::AddEnumValue { attribute, value } => {
                let attribute = attributes
                    .iter_mut()
                    .find(|a| a.name == *attribute)
                    .ok_or_else(|| Error::Export(format!("no attribute {attribute}")))?;
                attribute.values.push(value.clone());
            }
            WriteOp::PutCategory(input) => categories.push(Category {
                id: input.external_id.clone(),
                name: input.name.clone(),
                slug: input.slug.clone(),
                parent: input.parent.clone(),
                rank: input.rank,
            }),
            WriteOp::UpsertProduct(input) => {
                if product_at.contains_key(&input.external_id) {
                    return Err(Error::Export(format!(
                        "product {} written twice",
                        input.external_id
                    )));
                }
                let at = products.len();
                let mut variants = Vec::new();
                for (v, variant) in input.variants.iter().enumerate() {
                    let price = variant.price.as_ref().ok_or_else(|| {
                        Error::Export(format!("variant {} has no price", variant.external_id))
                    })?;
                    sku_at.insert(variant.external_id.clone(), (at, v));
                    variants.push(Variant {
                        sku: variant.external_id.clone(),
                        attributes: values(&variant.attributes),
                        price_minor: price.amount_minor,
                        currency: price.currency.clone(),
                        stock: 0,
                    });
                }
                product_at.insert(input.external_id.clone(), at);
                products.push(Product {
                    id: input.external_id.clone(),
                    status: match input.status {
                        Status::Draft => "draft",
                        Status::Active => "active",
                        Status::Archived => "archived",
                    }
                    .to_owned(),
                    title: input.title.clone(),
                    description: input.description.clone(),
                    attributes: values(&input.attributes),
                    variants,
                    categories: Vec::new(),
                    related: Vec::new(),
                });
            }
            WriteOp::AdjustStock { sku, delta, .. } => {
                let &(p, v) = sku_at
                    .get(sku)
                    .ok_or_else(|| Error::Export(format!("no variant {sku}")))?;
                products[p].variants[v].stock += delta;
            }
            WriteOp::SetPrice { sku, price } => {
                let &(p, v) = sku_at
                    .get(sku)
                    .ok_or_else(|| Error::Export(format!("no variant {sku}")))?;
                let variant = &mut products[p].variants[v];
                variant.price_minor = price.amount_minor;
                variant.currency.clone_from(&price.currency);
            }
            WriteOp::Link(Link::InCategory {
                product,
                category,
                rank,
            }) => {
                let p = find(&product_at, product)?;
                let placements = &mut products[p].categories;
                placements.retain(|placement| placement.category != *category);
                placements.push(Placement {
                    category: category.clone(),
                    rank: *rank,
                });
            }
            WriteOp::Link(Link::RelatedTo {
                product,
                shown,
                position,
            }) => {
                let p = find(&product_at, product)?;
                find(&product_at, shown)?;
                let related = &mut products[p].related;
                related.retain(|r| r.position != *position);
                related.push(Related {
                    product: shown.clone(),
                    position: *position,
                });
            }
            other => {
                return Err(Error::Export(format!(
                    "a load has no operation like {other:?}"
                )));
            }
        }
    }
    Ok(attributes
        .into_iter()
        .map(Line::Attribute)
        .chain(categories.into_iter().map(Line::Category))
        .chain(products.into_iter().map(Line::Product))
        .collect())
}

fn find(at: &HashMap<String, usize>, product: &str) -> Result<usize> {
    at.get(product)
        .copied()
        .ok_or_else(|| Error::Export(format!("no product {product}")))
}

fn values(attributes: &catalog::Attributes) -> BTreeMap<String, Value> {
    attributes
        .iter()
        .map(|(name, value)| {
            let value = match value {
                AttributeValue::Enum(v) | AttributeValue::Text(v) => Value::from(v.as_str()),
                AttributeValue::EnumSet(vs) => vs.iter().map(|v| Value::from(v.as_str())).collect(),
                AttributeValue::Integer(n) => Value::from(*n),
                AttributeValue::Bool(b) => Value::from(*b),
            };
            (name.clone(), value)
        })
        .collect()
}
