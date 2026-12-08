//! What a registered shape's estimated cost says, against what keeping
//! every one of its answers measures (#106), on the benchmark catalog.
//!
//! For each shape: the estimate; then every answer it can have is
//! computed and kept, and weighed; then a price is changed for a sample
//! of products, one at a time, and the kept answers each change drops are
//! counted. An estimate is an upper bound: measured answers, the largest
//! answer and the largest fan-out should be at or under it, and near.
//!
//! ```text
//! cargo run --release -p bench --example shape_cost [-- PRODUCTS]
//! ```

use std::sync::Arc;

use bench::{Config, record};

use catalog::{Catalog, Price, Request, WriteOp};
use shapes::registered::{Bound, Call, Definition, Input};
use shapes::{Budget, Engine, Weigh};
use storage::MemoryStorage;

/// Products whose price is changed, one at a time, to count what each
/// change drops.
const CHANGED: usize = 300;

fn main() {
    let products: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(10_000);
    let config = Config {
        products,
        ..Config::default()
    };
    let recording = record(&config).unwrap();
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("bench").unwrap();
    let ops = recording.schema_ops.iter().chain(&recording.catalog_ops);
    let ops: Vec<WriteOp> = ops.cloned().collect();
    for (n, chunk) in ops.chunks(64).enumerate() {
        catalog
            .apply(
                t,
                &Request {
                    idempotency_key: format!("load-{n}"),
                    ops: chunk.to_vec(),
                },
            )
            .unwrap();
    }
    let categories: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            WriteOp::PutCategory(c) => Some(c.external_id.clone()),
            _ => None,
        })
        .collect();
    let mut skus: Vec<(String, String)> = Vec::new();
    for op in &ops {
        if let WriteOp::UpsertProduct(p) = op {
            skus.push((p.external_id.clone(), p.variants[0].external_id.clone()));
        }
    }
    let engine = Engine::with_budget(
        catalog,
        Budget {
            answers_per_tenant: 1_000_000,
            answer_bytes_per_tenant: 1 << 34,
            answer_bytes_total: 1 << 35,
        },
    );
    println!("{} products, {} categories", skus.len(), categories.len());
    println!(
        "{:<10} {:>16} {:>9} {:>16} {:>9} {:>14} {:>9}",
        "shape", "answers est.", "kept", "bytes est.", "largest", "fan-out est.", "most"
    );

    let shapes: [(&str, &str); 3] = [
        (
            "listing",
            "DEFINE SHAPE listing (category, page) AS
               SELECT product.id, product.title, product.price FROM product
               WHERE product IN CATEGORY $category PAGE $page SIZE 24",
        ),
        (
            "related",
            "DEFINE SHAPE related (product) AS TRAVERSE RELATED_TO FROM $product LIMIT 4",
        ),
        (
            "page",
            "DEFINE SHAPE page (product) AS
               SELECT product.id, product.title, product.description, product.price
               FROM product WHERE product.id = $product",
        ),
    ];
    for (round, (name, text)) in shapes.into_iter().enumerate() {
        let definition = Arc::new(engine.validate_shape(t, text).unwrap());
        let cost = engine.estimate_shape(t, &definition).unwrap();
        let calls: Vec<Vec<Input>> = match name {
            "listing" => {
                let pages = cost.census.largest_category.div_ceil(24) as i64;
                categories
                    .iter()
                    .flat_map(|c| {
                        (0..pages)
                            .map(move |page| vec![Input::Text(c.clone()), Input::Integer(page)])
                    })
                    .collect()
            }
            _ => skus
                .iter()
                .map(|(p, _)| vec![Input::Text(p.clone())])
                .collect(),
        };
        let mut largest = 0;
        for args in &calls {
            let call = Call::new(definition.clone(), 1, args.clone()).unwrap();
            let answer = engine.call(t, &call, None).unwrap();
            largest = largest.max(answer.output.as_ref().weight());
        }
        let kept = engine.materialized(t);
        // Change prices one at a time; after each, keep everything again.
        let mut most = 0;
        for (i, (_, sku)) in skus
            .iter()
            .enumerate()
            .step_by((skus.len() / CHANGED).max(1))
        {
            let before = engine.materialized(t);
            engine
                .catalog()
                .set_price(
                    t,
                    sku,
                    // A new price each round: the same one again changes
                    // nothing, and drops nothing.
                    &Price {
                        amount_minor: 100_000 * (round as u64 + 1) + i as u64,
                        currency: "BRL".into(),
                    },
                )
                .unwrap();
            most = most.max(before - engine.materialized(t));
            for args in &calls {
                let call = Call::new(definition.clone(), 1, args.clone()).unwrap();
                engine.call(t, &call, None).unwrap();
            }
        }
        let bound = |b: &Bound| match b {
            Bound::AtMost(n) => n.to_string(),
            Bound::Unbounded(_) => "no bound".into(),
        };
        println!(
            "{:<10} {:>16} {:>9} {:>16} {:>9} {:>14} {:>9}",
            name,
            bound(&cost.answers),
            kept,
            cost.bytes_per_answer,
            largest,
            bound(&cost.fan_out),
            most
        );
        drop_all(&engine, t, &definition);
    }
}

/// Drops the shape's kept answers before the next one is measured.
fn drop_all(engine: &Engine<MemoryStorage>, t: catalog::TenantId, definition: &Definition) {
    engine.register_shape(t, &definition.text).unwrap();
    engine.drop_shape(t, &definition.name).unwrap();
    assert_eq!(engine.materialized(t), 0, "every answer dropped");
}
