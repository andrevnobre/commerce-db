//! Built-in shapes against the same shapes written in the shape language
//! (#103, #108), on the benchmark catalog.
//!
//! First, every answer of `list_category_page` and `related_block` is
//! compared with its rewrite in the language: the same cards, and the same
//! tags but the breadcrumb's (which the rewrite doesn't show) and the
//! shape's own. Then kept reads — every answer warm — are timed, in
//! alternating rounds so that neither side gets the warmer cache: the
//! built-in through `Engine::answer`, the registered one as the server
//! serves it, looked up by name and called through `Engine::call`.
//!
//! ```text
//! cargo run --release -p bench --example registered [-- PRODUCTS [ROUNDS]]
//! ```

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use bench::{Config, record};
use catalog::{Catalog, Request, Tag, TenantId, WriteOp};
use measure::{Histogram, short};
use shapes::registered::{Call, Cell, Input, Registered, Rows};
use shapes::{
    Budget, Engine, ListCategoryPage, PageParams, ProductCard, RelatedBlock, RelatedParams,
};
use storage::MemoryStorage;

const LISTING: &str = "DEFINE SHAPE listing (category, page, size) AS
  SELECT * FROM product WHERE product IN CATEGORY $category
  PAGE $page SIZE $size";
const RELATED: &str =
    "DEFINE SHAPE related (product, limit) AS TRAVERSE RELATED_TO FROM $product LIMIT $limit";

fn main() {
    let mut args = std::env::args().skip(1);
    let products: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(10_000);
    let rounds: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(20);
    let recording = record(&Config {
        products,
        ..Config::default()
    })
    .unwrap();
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("bench").unwrap();
    let ops: Vec<WriteOp> = recording
        .schema_ops
        .iter()
        .chain(&recording.catalog_ops)
        .cloned()
        .collect();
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
    // Room for every answer: a read timed here is a kept answer's, never
    // one recomputed after an eviction.
    let engine = Engine::with_budget(
        catalog,
        Budget {
            answers_per_tenant: 1_000_000,
            answer_bytes_per_tenant: 1 << 34,
            answer_bytes_total: 1 << 35,
        },
    );
    engine.register_shape(t, LISTING).unwrap();
    engine.register_shape(t, RELATED).unwrap();

    let categories: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            WriteOp::PutCategory(c) => Some(c.external_id.clone()),
            _ => None,
        })
        .collect();
    let ids: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            WriteOp::UpsertProduct(p) => Some(p.external_id.clone()),
            _ => None,
        })
        .collect();
    let pages: Vec<PageParams> = categories
        .iter()
        .flat_map(|c| {
            (0..3).map(move |page| PageParams {
                category: c.clone(),
                page,
                size: 24,
            })
        })
        .collect();
    let blocks: Vec<RelatedParams> = ids
        .iter()
        .map(|p| RelatedParams {
            product: p.clone(),
            limit: 4,
        })
        .collect();

    // ---- the same answers, the same tags ----
    for params in &pages {
        let built_in = engine.answer::<ListCategoryPage>(t, params, None).unwrap();
        let registered = call_listing(&engine, t, params);
        let expected = built_in.output.as_ref().as_ref().map(|page| Rows {
            rows: page.products.iter().map(card).collect(),
            has_next: page.has_next,
        });
        assert_eq!(registered.as_ref(), &expected, "{params:?}");
        let built_in = tags(engine.explain::<ListCategoryPage>(t, params).unwrap().tags);
        let mine = registered_tags(&engine, t, "listing", listing_args(params));
        assert!(mine.is_subset(&built_in), "{params:?}");
        assert!(
            built_in
                .difference(&mine)
                .all(|tag| matches!(tag, Tag::Category(_)))
        );
    }
    for params in &blocks {
        let built_in = engine.answer::<RelatedBlock>(t, params, None).unwrap();
        let registered = call_related(&engine, t, params);
        let expected = built_in.output.as_ref().as_ref().map(|cards| Rows {
            rows: cards.iter().map(card).collect(),
            has_next: false,
        });
        assert_eq!(registered.as_ref(), &expected, "{params:?}");
        let built_in = tags(engine.explain::<RelatedBlock>(t, params).unwrap().tags);
        assert_eq!(
            registered_tags(&engine, t, "related", related_args(params)),
            built_in,
            "{params:?}"
        );
    }
    println!(
        "{} products, {} categories: {} listing pages and {} related blocks answer the same, \
         with the same tags",
        ids.len(),
        categories.len(),
        pages.len(),
        blocks.len()
    );

    // ---- kept reads, timed ----
    let misses = engine.stats().misses;
    let mut times = [
        Histogram::default(),
        Histogram::default(),
        Histogram::default(),
        Histogram::default(),
    ];
    for _ in 0..rounds {
        for params in &pages {
            let start = Instant::now();
            let page = PageParams {
                category: params.category.clone(),
                ..*params
            };
            std::hint::black_box(engine.answer::<ListCategoryPage>(t, &page, None).unwrap());
            times[0].record(start.elapsed());
            let start = Instant::now();
            std::hint::black_box(call_listing(&engine, t, params));
            times[1].record(start.elapsed());
        }
        for params in &blocks {
            let start = Instant::now();
            let block = RelatedParams {
                product: params.product.clone(),
                ..*params
            };
            std::hint::black_box(engine.answer::<RelatedBlock>(t, &block, None).unwrap());
            times[2].record(start.elapsed());
            let start = Instant::now();
            std::hint::black_box(call_related(&engine, t, params));
            times[3].record(start.elapsed());
        }
    }
    assert_eq!(
        engine.stats().misses,
        misses,
        "every timed read was a kept answer"
    );
    println!("kept reads, {rounds} rounds:");
    println!("{:<34} {:>9} {:>9} {:>9}", "", "p50", "p90", "p99");
    for (name, h) in [
        ("list_category_page", &times[0]),
        ("listing, registered", &times[1]),
        ("related_block", &times[2]),
        ("related, registered", &times[3]),
    ] {
        println!(
            "{:<34} {:>9} {:>9} {:>9}",
            name,
            short(h.quantile(0.5)),
            short(h.quantile(0.9)),
            short(h.quantile(0.99))
        );
    }
    let ratio = |a: &Histogram, b: &Histogram, q: f64| {
        b.quantile(q).as_secs_f64() / a.quantile(q).as_secs_f64()
    };
    println!(
        "registered ÷ built-in at p50: listing {:.2}, related {:.2}",
        ratio(&times[0], &times[1], 0.5),
        ratio(&times[2], &times[3], 0.5)
    );
}

fn listing_args(params: &PageParams) -> Vec<Input> {
    vec![
        Input::Text(params.category.clone()),
        Input::Integer(params.page.into()),
        Input::Integer(params.size.into()),
    ]
}

fn related_args(params: &RelatedParams) -> Vec<Input> {
    vec![
        Input::Text(params.product.clone()),
        Input::Integer(params.limit.into()),
    ]
}

/// A registered shape called as the server calls it: looked up by name,
/// its values bound, then answered.
fn call_named(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    name: &str,
    args: Vec<Input>,
) -> Arc<Option<Rows>> {
    let Some(Registered::Ready {
        definition,
        version,
        ..
    }) = engine.shape(t, name).unwrap()
    else {
        panic!("{name} is not registered")
    };
    let call = Call::new(definition, version, args).unwrap();
    engine.call(t, &call, None).unwrap().output
}

fn call_listing(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    params: &PageParams,
) -> Arc<Option<Rows>> {
    call_named(engine, t, "listing", listing_args(params))
}

fn call_related(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    params: &RelatedParams,
) -> Arc<Option<Rows>> {
    call_named(engine, t, "related", related_args(params))
}

fn registered_tags(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    name: &str,
    args: Vec<Input>,
) -> BTreeSet<Tag> {
    let Some(Registered::Ready {
        definition,
        version,
        ..
    }) = engine.shape(t, name).unwrap()
    else {
        panic!()
    };
    let call = Call::new(definition, version, args).unwrap();
    let mut tags = tags(engine.explain_call(t, &call).unwrap().tags);
    assert!(tags.remove(&Tag::Shape(name.into())));
    tags
}

fn tags(tags: Vec<Tag>) -> BTreeSet<Tag> {
    tags.into_iter().collect()
}

fn card(card: &ProductCard) -> Vec<Cell> {
    vec![
        Cell::Text(card.id.clone()),
        Cell::Text(card.title.clone()),
        card.price_from.clone().map_or(Cell::Absent, Cell::Money),
        Cell::Bool(card.purchasable),
    ]
}
