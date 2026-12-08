//! A product as the search engine holds it, read from Postgres, and the
//! index mapping it needs.
//!
//! The document carries what search and facet counts read:
//!
//! - title, description and text attributes, for text search;
//! - the product's categories and all their ancestors, so a category's
//!   facets and search cover its subtree;
//! - its variants as **nested** documents, each with every attribute that
//!   applies to it (the product's, overridden by the variant's), its price
//!   and stock. Nested, because a product counts under a filter only if
//!   *one* variant passes all of it — size M *and* under 100 — as the
//!   engine counts (`catalog::facets`). Flattened arrays would mix one
//!   variant's size with another's price.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use crate::Result;
use crate::file::Kind;

/// An attribute as the mapping needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Its name.
    pub name: String,
    /// Its type.
    pub kind: Kind,
}

/// The declared attributes.
pub async fn fields(client: &Client) -> Result<Vec<Field>> {
    let rows = client
        .query("SELECT name, type FROM attributes ORDER BY name", &[])
        .await?;
    rows.iter()
        .map(|row| {
            let kind: String = row.get(1);
            let kind: Kind = serde_json::from_value(Value::from(kind))?;
            Ok(Field {
                name: row.get(0),
                kind,
            })
        })
        .collect()
}

/// The index's settings and mapping. Every setting not written here is
/// Elasticsearch's default; `stack/SETTINGS.md` gives the source of each
/// one that is.
pub fn index_body(fields: &[Field]) -> Value {
    let mut attributes = Map::new();
    let mut texts = Map::new();
    for field in fields {
        let mapping = match field.kind {
            Kind::Enum | Kind::EnumSet => json!({ "type": "keyword" }),
            Kind::Integer => json!({ "type": "long" }),
            Kind::Bool => json!({ "type": "boolean" }),
            Kind::Text => {
                texts.insert(field.name.clone(), json!({ "type": "text" }));
                continue;
            }
        };
        attributes.insert(field.name.clone(), mapping);
    }
    json!({
        "settings": { "index": { "number_of_replicas": 0 } },
        "mappings": {
            "dynamic": "strict",
            "properties": {
                "id": { "type": "keyword" },
                "status": { "type": "keyword" },
                "title": { "type": "text" },
                "description": { "type": "text" },
                "texts": { "properties": texts },
                "categories": { "type": "keyword" },
                "category_paths": { "type": "keyword" },
                "price_from": { "type": "long" },
                "skus": { "type": "text" },
                "values": { "type": "text" },
                "variants": {
                    "type": "nested",
                    "properties": {
                        "sku": { "type": "keyword" },
                        "price": { "type": "long" },
                        "currency": { "type": "keyword" },
                        "stock": { "type": "long" },
                        "attributes": { "properties": attributes }
                    }
                }
            }
        }
    })
}

/// Each category's parent, to find a category's ancestors.
pub async fn parents(client: &Client) -> Result<HashMap<String, Option<String>>> {
    let rows = client
        .query("SELECT id, parent_id FROM categories", &[])
        .await?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

/// The products whose documents a change to `categories` affects: those in
/// them or in any category below them.
pub async fn in_subtrees(client: &Client, categories: &[String]) -> Result<Vec<String>> {
    let rows = client
        .query(
            "WITH RECURSIVE below(id) AS ( \
                 SELECT unnest($1::text[]) \
                 UNION SELECT c.id FROM categories c JOIN below b ON c.parent_id = b.id) \
             SELECT DISTINCT pc.product_id FROM product_categories pc JOIN below b \
                 ON pc.category_id = b.id",
            &[&categories],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

#[derive(Debug, Deserialize)]
struct VariantRow {
    sku: String,
    attributes: Map<String, Value>,
    price_minor: i64,
    currency: String,
    stock: i64,
}

#[derive(Debug, Deserialize)]
struct PlacementRow {
    category: String,
}

/// The current documents of `ids`, read in one query. A product that no
/// longer exists is missing from the result: its document is to be
/// deleted.
pub async fn documents(
    client: &Client,
    fields: &[Field],
    parents: &HashMap<String, Option<String>>,
    ids: &[String],
) -> Result<BTreeMap<String, Value>> {
    let rows = client
        .query(
            "SELECT p.id, p.status, p.title, p.description, p.attributes, \
               (SELECT coalesce(jsonb_agg(jsonb_build_object( \
                    'sku', v.sku, 'attributes', v.attributes, 'price_minor', v.price_minor, \
                    'currency', v.currency, 'stock', v.stock) ORDER BY v.sku), '[]') \
                  FROM variants v WHERE v.product_id = p.id), \
               (SELECT coalesce(jsonb_agg(jsonb_build_object('category', pc.category_id)), '[]') \
                  FROM product_categories pc WHERE pc.product_id = p.id) \
             FROM products p WHERE p.id = ANY($1)",
            &[&ids],
        )
        .await?;
    let kinds: HashMap<&str, Kind> = fields.iter().map(|f| (f.name.as_str(), f.kind)).collect();
    let mut documents = BTreeMap::new();
    for row in rows {
        let id: String = row.get(0);
        let attributes: Value = row.get(4);
        let variants: Vec<VariantRow> = serde_json::from_value(row.get(5))?;
        let placements: Vec<PlacementRow> = serde_json::from_value(row.get(6))?;

        let mut shared = Map::new();
        let mut texts = Map::new();
        if let Value::Object(attributes) = attributes {
            for (name, value) in attributes {
                match kinds.get(name.as_str()) {
                    Some(Kind::Text) => {
                        texts.insert(name, value);
                    }
                    Some(_) => {
                        shared.insert(name, value);
                    }
                    None => {}
                }
            }
        }
        let categories: Vec<String> = placements.into_iter().map(|p| p.category).collect();
        let mut paths = Vec::new();
        for category in &categories {
            let mut at = Some(category.clone());
            while let Some(c) = at {
                if paths.contains(&c) {
                    break;
                }
                at = parents.get(&c).cloned().flatten();
                paths.push(c);
            }
        }
        // The card's price, as the storefront shows it: the lowest among
        // variants in stock, or among all when none is.
        let price_from = variants
            .iter()
            .filter(|v| v.stock > 0)
            .map(|v| v.price_minor)
            .min()
            .or_else(|| variants.iter().map(|v| v.price_minor).min());
        let skus: Vec<&str> = variants.iter().map(|v| v.sku.as_str()).collect();
        let skus = skus.join(" ");
        let mut values: Vec<String> = Vec::new();
        let variants: Vec<Value> = variants
            .into_iter()
            .map(|v| {
                let mut attributes = shared.clone();
                for (name, value) in v.attributes {
                    if matches!(kinds.get(name.as_str()), Some(k) if *k != Kind::Text) {
                        attributes.insert(name, value);
                    }
                }
                // Enum values' names are searchable words, as in the
                // engine: "linen" finds a product made of linen.
                for (name, value) in &attributes {
                    if matches!(kinds.get(name.as_str()), Some(Kind::Enum | Kind::EnumSet)) {
                        match value {
                            Value::String(v) => values.push(v.clone()),
                            Value::Array(vs) => values
                                .extend(vs.iter().filter_map(|v| v.as_str().map(str::to_owned))),
                            _ => {}
                        }
                    }
                }
                json!({
                    "sku": v.sku,
                    "price": v.price_minor,
                    "currency": v.currency,
                    "stock": v.stock,
                    "attributes": attributes,
                })
            })
            .collect();
        let document = json!({
            "id": id,
            "status": row.get::<_, String>(1),
            "title": row.get::<_, String>(2),
            "description": row.get::<_, String>(3),
            "texts": texts,
            "categories": categories,
            "category_paths": paths,
            "price_from": price_from,
            "skus": skus,
            "values": values.join(" "),
            "variants": variants,
        });
        documents.insert(id, document);
    }
    Ok(documents)
}
