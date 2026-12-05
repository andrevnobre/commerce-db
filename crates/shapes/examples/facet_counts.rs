//! How long `facet_counts` takes on a large catalog, computed per read.
//!
//! ```text
//! cargo run --release -p shapes --example facet_counts [-- PRODUCTS]
//! ```
//!
//! Builds a tenant in memory: PRODUCTS products (20,000 by default) of five
//! variants each, spread over ten leaf categories under one root, with an
//! enum size, an enum colour, an enum-set material, a bool, an integer
//! weight and a price per variant. Then times a few typical queries and
//! prints the median and the 99th percentile of each.
//!
//! Every query counts six facets: size, colour, material, vegan, weight
//! bands and price bands. Price bands are cut at 50, 100 and 200 reais,
//! values of the index's 1-2-5 series, so each is whole index bands. Weight
//! bands are cut at 200 and 500, also in the series, except in the query
//! that cuts them at 250, 500 and 750, whose edges are scanned.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Facet, FacetQuery, Filter,
    Price, ProductInput, Status, VariantInput,
};
use shapes::{FacetCountsShape, answer};
use storage::MemoryStorage;

const SIZES: [&str; 5] = ["PP", "P", "M", "G", "GG"];
const COLOURS: [&str; 8] = [
    "black", "white", "red", "blue", "green", "grey", "navy", "pink",
];
const MATERIALS: [&str; 4] = ["cotton", "polyester", "linen", "elastane"];
const LEAVES: usize = 10;

/// A small deterministic generator, so every run builds the same catalog.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn category(id: &str, parent: Option<&str>) -> CategoryInput {
    CategoryInput {
        external_id: id.into(),
        name: id.into(),
        slug: id.into(),
        parent: parent.map(Into::into),
        rank: 0,
    }
}

fn main() {
    let products: usize = std::env::args()
        .nth(1)
        .map(|n| n.parse().expect("a number of products"))
        .unwrap_or(20_000);
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("big").unwrap();
    for (name, kind) in [
        ("size", AttributeKind::Enum),
        ("colour", AttributeKind::Enum),
        ("material", AttributeKind::EnumSet),
        ("vegan", AttributeKind::Bool),
        ("weight", AttributeKind::Integer { scale: 0 }),
    ] {
        catalog.define_attribute(t, name, kind).unwrap();
    }
    for (attribute, values) in [
        ("size", &SIZES[..]),
        ("colour", &COLOURS[..]),
        ("material", &MATERIALS[..]),
    ] {
        for value in values {
            catalog.add_enum_value(t, attribute, value).unwrap();
        }
    }
    catalog.put_category(t, &category("root", None)).unwrap();
    for leaf in 0..LEAVES {
        catalog
            .put_category(t, &category(&format!("leaf{leaf}"), Some("root")))
            .unwrap();
    }

    let started = Instant::now();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for n in 0..products {
        let id = format!("p{n}");
        let colour = COLOURS[rng.below(COLOURS.len() as u64) as usize];
        let materials: BTreeSet<String> = (0..1 + rng.below(2))
            .map(|_| MATERIALS[rng.below(MATERIALS.len() as u64) as usize].to_owned())
            .collect();
        let variants = SIZES
            .iter()
            .map(|size| VariantInput {
                external_id: format!("{id}-{size}"),
                attributes: Attributes::from([
                    ("size".into(), AttributeValue::Enum((*size).into())),
                    (
                        "weight".into(),
                        AttributeValue::Integer(100 + rng.below(900) as i64),
                    ),
                ]),
                price: Some(Price {
                    amount_minor: 990 + rng.below(30_000),
                    currency: "BRL".into(),
                }),
            })
            .collect();
        let input = ProductInput {
            external_id: id.clone(),
            status: if rng.below(10) == 0 {
                Status::Draft
            } else {
                Status::Active
            },
            title: id.clone(),
            description: String::new(),
            attributes: Attributes::from([
                ("colour".into(), AttributeValue::Enum(colour.into())),
                ("material".into(), AttributeValue::EnumSet(materials)),
                ("vegan".into(), AttributeValue::Bool(rng.below(3) == 0)),
            ]),
            variants,
        };
        catalog.put_product(t, &input).unwrap();
        for size in SIZES {
            let stock = rng.below(4) as i64;
            if stock > 0 {
                catalog
                    .adjust_stock(t, &format!("{id}-{size}"), stock, false)
                    .unwrap();
            }
        }
        let leaf = rng.below(LEAVES as u64);
        catalog
            .link_category(t, &id, &format!("leaf{leaf}"), n as u64)
            .unwrap();
    }
    println!(
        "{products} products, {} variants, built in {:.1?}",
        products * SIZES.len(),
        started.elapsed()
    );

    let facets = |weight: Vec<i64>| {
        vec![
            Facet::Values {
                attribute: "size".into(),
            },
            Facet::Values {
                attribute: "colour".into(),
            },
            Facet::Values {
                attribute: "material".into(),
            },
            Facet::Values {
                attribute: "vegan".into(),
            },
            Facet::Integer {
                attribute: "weight".into(),
                boundaries: weight,
            },
            Facet::Price {
                currency: "BRL".into(),
                boundaries: vec![5000, 10_000, 20_000],
            },
        ]
    };
    let filtered = vec![
        Filter::Values {
            attribute: "size".into(),
            values: vec!["M".into(), "G".into()],
        },
        Filter::Values {
            attribute: "colour".into(),
            values: vec!["black".into()],
        },
        Filter::Price {
            currency: "BRL".into(),
            min: Some(3000),
            max: Some(12_000),
        },
    ];
    let series = vec![200, 500];
    let queries = [
        ("root, no filters", "root", vec![], false, series.clone()),
        (
            "root, weight cut at 250/500/750",
            "root",
            vec![],
            false,
            vec![250, 500, 750],
        ),
        (
            "root, 3 filters",
            "root",
            filtered.clone(),
            false,
            series.clone(),
        ),
        (
            "root, 3 filters, purchasable",
            "root",
            filtered,
            true,
            series.clone(),
        ),
        ("leaf, no filters", "leaf0", vec![], false, series),
    ];
    println!(
        "{:<34} {:>10} {:>10} {:>10}",
        "query", "products", "p50", "p99"
    );
    for (name, category, filters, only_purchasable, weight) in queries {
        let query = FacetQuery {
            category: category.into(),
            filters,
            facets: facets(weight),
            only_purchasable,
        };
        let mut times: Vec<Duration> = Vec::new();
        let mut total = 0;
        for _ in 0..50 {
            let started = Instant::now();
            let counts = answer::<FacetCountsShape, _>(&catalog, t, &query, None)
                .unwrap()
                .output
                .unwrap();
            times.push(started.elapsed());
            total = counts.total;
        }
        times.sort();
        println!(
            "{name:<34} {total:>10} {:>10.2?} {:>10.2?}",
            times[times.len() / 2],
            times[times.len() * 99 / 100]
        );
    }
}
