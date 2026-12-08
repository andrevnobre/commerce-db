//! Loading a catalog file into the stack's Postgres, with `COPY`, in one
//! transaction. The search engine is not loaded here: the pipeline's
//! first snapshot fills it, which tests the pipeline before anything is
//! timed.

use std::pin::pin;

use tokio_postgres::binary_copy::BinaryCopyInWriter;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, NoTls};

use crate::Result;
use crate::file::{Kind, Line};

/// What a load wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Loaded {
    /// Products.
    pub products: u64,
    /// Variants.
    pub variants: u64,
    /// Categories.
    pub categories: u64,
}

/// Connects to `url` (a libpq connection string) and loads `lines` into
/// empty tables.
pub async fn load(url: &str, lines: &[Line]) -> Result<Loaded> {
    let (mut client, connection) = tokio_postgres::connect(url, NoTls).await?;
    let connection = tokio::spawn(connection);
    let loaded = load_with(&mut client, lines).await;
    drop(client);
    let _ = connection.await;
    loaded
}

async fn load_with(client: &mut Client, lines: &[Line]) -> Result<Loaded> {
    let tx = client.transaction().await?;
    let mut loaded = Loaded::default();

    let attributes = lines.iter().filter_map(|line| match line {
        Line::Attribute(a) => Some(a),
        _ => None,
    });
    let rows = attributes.map(|a| {
        let kind = match a.kind {
            Kind::Enum => "enum",
            Kind::EnumSet => "enum_set",
            Kind::Integer => "integer",
            Kind::Bool => "bool",
            Kind::Text => "text",
        };
        let scale = a.scale.map(|s| s as i32);
        (a.name.clone(), kind, scale, a.values.clone())
    });
    copy(
        &tx,
        "COPY attributes (name, type, scale, values) FROM STDIN BINARY",
        &[Type::TEXT, Type::TEXT, Type::INT4, Type::TEXT_ARRAY],
        rows.map(|(name, kind, scale, values)| {
            vec![
                Box::new(name) as Box<dyn ToSql + Sync + Send>,
                Box::new(kind),
                Box::new(scale),
                Box::new(values),
            ]
        }),
    )
    .await?;

    let rows: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Category(c) => Some(c),
            _ => None,
        })
        .map(|c| {
            vec![
                Box::new(c.id.clone()) as Box<dyn ToSql + Sync + Send>,
                Box::new(c.name.clone()),
                Box::new(c.slug.clone()),
                Box::new(c.parent.clone()),
                Box::new(c.rank as i64),
            ]
        })
        .collect();
    loaded.categories = rows.len() as u64;
    copy(
        &tx,
        "COPY categories (id, name, slug, parent_id, rank) FROM STDIN BINARY",
        &[Type::TEXT, Type::TEXT, Type::TEXT, Type::TEXT, Type::INT8],
        rows,
    )
    .await?;

    let products: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Product(p) => Some(p),
            _ => None,
        })
        .collect();
    loaded.products = products.len() as u64;
    copy(
        &tx,
        "COPY products (id, status, title, description, attributes) FROM STDIN BINARY",
        &[Type::TEXT, Type::TEXT, Type::TEXT, Type::TEXT, Type::JSONB],
        products.iter().map(|p| {
            vec![
                Box::new(p.id.clone()) as Box<dyn ToSql + Sync + Send>,
                Box::new(p.status.clone()),
                Box::new(p.title.clone()),
                Box::new(p.description.clone()),
                Box::new(serde_json::to_value(&p.attributes).unwrap_or_default()),
            ]
        }),
    )
    .await?;

    let variants: Vec<_> = products
        .iter()
        .flat_map(|p| p.variants.iter().map(move |v| (p, v)))
        .map(|(p, v)| {
            vec![
                Box::new(v.sku.clone()) as Box<dyn ToSql + Sync + Send>,
                Box::new(p.id.clone()),
                Box::new(serde_json::to_value(&v.attributes).unwrap_or_default()),
                Box::new(v.price_minor as i64),
                Box::new(v.currency.clone()),
                Box::new(v.stock),
            ]
        })
        .collect();
    loaded.variants = variants.len() as u64;
    copy(
        &tx,
        "COPY variants (sku, product_id, attributes, price_minor, currency, stock) \
         FROM STDIN BINARY",
        &[
            Type::TEXT,
            Type::TEXT,
            Type::JSONB,
            Type::INT8,
            Type::BPCHAR,
            Type::INT8,
        ],
        variants,
    )
    .await?;

    copy(
        &tx,
        "COPY product_categories (product_id, category_id, rank) FROM STDIN BINARY",
        &[Type::TEXT, Type::TEXT, Type::INT8],
        products.iter().flat_map(|p| {
            p.categories.iter().map(|c| {
                vec![
                    Box::new(p.id.clone()) as Box<dyn ToSql + Sync + Send>,
                    Box::new(c.category.clone()),
                    Box::new(c.rank as i64),
                ]
            })
        }),
    )
    .await?;

    copy(
        &tx,
        "COPY related (product_id, position, shown_id) FROM STDIN BINARY",
        &[Type::TEXT, Type::INT8, Type::TEXT],
        products.iter().flat_map(|p| {
            p.related.iter().map(|r| {
                vec![
                    Box::new(p.id.clone()) as Box<dyn ToSql + Sync + Send>,
                    Box::new(r.position as i64),
                    Box::new(r.product.clone()),
                ]
            })
        }),
    )
    .await?;

    tx.commit().await?;
    client.batch_execute("ANALYZE").await?;
    Ok(loaded)
}

type Row = Vec<Box<dyn ToSql + Sync + Send>>;

async fn copy(
    tx: &tokio_postgres::Transaction<'_>,
    statement: &str,
    types: &[Type],
    rows: impl IntoIterator<Item = Row>,
) -> Result<u64> {
    let sink = tx.copy_in(statement).await?;
    let mut writer = pin!(BinaryCopyInWriter::new(sink, types));
    for row in rows {
        let refs: Vec<&(dyn ToSql + Sync)> = row
            .iter()
            .map(|value| value.as_ref() as &(dyn ToSql + Sync))
            .collect();
        writer.as_mut().write(&refs).await?;
    }
    Ok(writer.finish().await?)
}
