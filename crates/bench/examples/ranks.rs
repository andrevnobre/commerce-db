//! A best-sellers listing under continuous rank changes (#68).
//!
//! One category of products, linked at ranks 1 to N. Then rounds of rank
//! changes, as a best-sellers list moves at peak: a product, picked with a
//! strong skew towards the top, swaps places with the one above it, which
//! changes both ranks — two deletions and two puts of member keys. After
//! each round, page 1 of the category (24 products, through the catalog)
//! is read many times and its latency reported, so a line that climbs as
//! changes pile up is tombstones on the read path.
//!
//! ```text
//! cargo run --release -p bench --example ranks [-- STORAGE [PRODUCTS [ROUNDS [MEMTABLE_KIB]]]]
//! ```
//!
//! `STORAGE` is `lsm` (default) or `log`. For the LSM, the loaded catalog
//! is compacted into tables before the rank changes start, as a store
//! loaded long ago would be, so the member keys the changes delete sit in
//! tables and their deletions must be kept; `MEMTABLE_KIB` (default 4096)
//! makes memtables small enough to flush and compact during the run.

use std::time::Instant;

use catalog::{
    Catalog, CategoryInput, Link, ProductInput, Request, Status, TenantId, VariantInput, WriteOp,
};
use measure::{Histogram, Rng, short};
use storage::{Dir, LogStorage, LsmOptions, LsmStorage, Storage};

/// Swaps per request: one batch, one sync.
const SWAPS_PER_REQUEST: usize = 25;
/// Requests per round, between two measurements.
const REQUESTS_PER_ROUND: usize = 40;
/// Page 1 reads per measurement.
const READS: usize = 300;
const PAGE: usize = 24;

fn main() {
    let mut args = std::env::args().skip(1);
    let storage = args.next().unwrap_or_else(|| "lsm".into());
    let products: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(2_000);
    let rounds: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(40);
    let memtable: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(4096);
    let dir = std::env::temp_dir().join(format!("commerce-db-ranks-{}", std::process::id()));
    match storage.as_str() {
        "log" => run(
            "log (v0)",
            LogStorage::open(&dir).unwrap(),
            products,
            rounds,
            |_| (),
            |_| String::new(),
        ),
        "lsm" => run(
            &format!("lsm, {memtable} KiB memtables"),
            LsmStorage::open_with(
                &Dir::real(&dir),
                LsmOptions {
                    memtable_size: memtable * 1024,
                    ..LsmOptions::default()
                },
            )
            .unwrap(),
            products,
            rounds,
            |storage| storage.compact().unwrap(),
            |storage| {
                let stats = storage.stats().unwrap();
                format!(
                    "  memtables {} ({} KiB), tables by level {:?}",
                    stats.memtables,
                    stats.memtable_bytes / 1024,
                    &stats.tables[..3]
                )
            },
        ),
        other => panic!("unknown storage {other}; known: lsm, log"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn product(id: usize) -> ProductInput {
    ProductInput {
        external_id: format!("p{id}"),
        status: Status::Active,
        title: format!("Product {id}"),
        description: String::new(),
        attributes: Default::default(),
        variants: vec![VariantInput {
            external_id: format!("p{id}-v"),
            attributes: Default::default(),
            price: None,
        }],
    }
}

fn link(product: usize, rank: usize) -> WriteOp {
    WriteOp::Link(Link::InCategory {
        product: format!("p{product}"),
        category: "best".into(),
        rank: rank as u64,
    })
}

fn run<S: Storage>(
    name: &str,
    storage: S,
    products: usize,
    rounds: usize,
    settle: impl Fn(&S),
    stats: impl Fn(&S) -> String,
) {
    let catalog = Catalog::new(storage);
    let t = catalog.create_tenant("bench").unwrap();
    let mut requests = 0;
    let mut apply = |catalog: &Catalog<S>, t: TenantId, ops: Vec<WriteOp>| {
        requests += 1;
        let request = Request {
            idempotency_key: format!("r{requests}"),
            ops,
        };
        catalog.apply(t, &request).expect("apply");
    };
    apply(
        &catalog,
        t,
        vec![WriteOp::PutCategory(CategoryInput {
            external_id: "best".into(),
            name: "Best sellers".into(),
            slug: "best".into(),
            parent: None,
            rank: 0,
        })],
    );
    // `order[r]` is the product at rank r + 1.
    let order: Vec<usize> = (0..products).collect();
    for chunk in order.chunks(64) {
        let mut ops = Vec::new();
        for &p in chunk {
            ops.push(WriteOp::UpsertProduct(product(p)));
            ops.push(link(p, p + 1));
        }
        apply(&catalog, t, ops);
    }
    let mut order = order;
    settle(catalog.storage());

    println!(
        "{name}: {products} products in one category; {} swaps per round",
        SWAPS_PER_REQUEST * REQUESTS_PER_ROUND
    );
    println!(
        "{:>8} {:>10} {:>10} {:>10}",
        "swaps", "page1 p50", "p99", "max"
    );
    let mut rng = Rng::new(68);
    let measure = |catalog: &Catalog<S>, swaps: usize| {
        let mut page = Histogram::default();
        for _ in 0..READS {
            let start = Instant::now();
            let members = catalog.category_members(t, "best", None, PAGE).unwrap();
            page.record(start.elapsed());
            assert_eq!(members.members.len(), PAGE);
        }
        println!(
            "{swaps:>8} {:>10} {:>10} {:>10}{}",
            short(page.quantile(0.5)),
            short(page.quantile(0.99)),
            short(page.max()),
            stats(catalog.storage())
        );
    };
    measure(&catalog, 0);
    let mut swaps = 0;
    for _ in 0..rounds {
        for _ in 0..REQUESTS_PER_ROUND {
            let mut ops = Vec::new();
            for _ in 0..SWAPS_PER_REQUEST {
                // Strongly skewed to the top: most moves are among the
                // first few dozen ranks, as in a best-sellers list.
                let position = 1 + ((rng.unit().powi(4)) * (products - 1) as f64) as usize;
                order.swap(position - 1, position);
                ops.push(link(order[position - 1], position));
                ops.push(link(order[position], position + 1));
            }
            swaps += SWAPS_PER_REQUEST;
            apply(&catalog, t, ops);
        }
        measure(&catalog, swaps);
    }
}
