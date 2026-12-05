//! Random sequences of requests over a few products and categories, with
//! the keyspace checked after every step.
//!
//! The universe is small on purpose, so that sequences keep hitting the same
//! records: relinking, moving a category that has products, deleting a
//! product others show. A request holds one to three operations, so later
//! operations depend on earlier ones in the same batch. Failures are part of
//! the test too: a failed request must leave nothing behind, which the check
//! after it proves. And a retry of an earlier successful request must change
//! nothing at all.
//!
//! It starts from a stocked store rather than an empty one: from empty, most
//! requests fail on a missing record, and states that need a few successful
//! writes in a row are rarely reached. Planting bugs in the attribute index
//! showed it: from empty, two of seven planted bugs went unnoticed.

use proptest::prelude::*;
use std::sync::Arc;

use storage::{Dir, Direction, KeyRange, LsmOptions, LsmStorage, SimFs, Snapshot, Storage};

use super::*;

const PRODUCTS: [&str; 4] = ["p0", "p1", "p2", "p3"];
const CATEGORIES: [&str; 4] = ["c0", "c1", "c2", "c3"];
const SIZES: [&str; 3] = ["P", "M", "G"];
/// Descriptions and care texts: shared words, plurals and accents, so that
/// rewriting a product moves some terms and keeps others.
const TEXTS: [&str; 4] = [
    "",
    "Camisetas de algodão",
    "Camiseta básica, algodão orgânico",
    "Lavar à mão",
];

#[derive(Debug, Clone)]
enum Op {
    PutProduct {
        product: usize,
        sizes: Vec<usize>,
        /// Active, or a draft: what the index's `Active` list follows.
        active: bool,
        /// Whether its variants are priced; unpriced ones are never
        /// purchasable.
        priced: bool,
        /// Whether its first variant overrides the product's material.
        polyester: bool,
        /// The product's weight, if any; its last variant overrides it.
        weight: Option<i64>,
        /// Which of a few texts its description and care attribute hold.
        text: usize,
    },
    SetPrice {
        product: usize,
        size: usize,
        amount: u64,
    },
    DeleteProduct {
        product: usize,
    },
    AdjustStock {
        product: usize,
        size: usize,
        delta: i64,
        allow_negative: bool,
    },
    SetAvailability {
        product: usize,
        size: usize,
        available: bool,
    },
    PutCategory {
        category: usize,
        parent: Option<usize>,
        rank: u64,
    },
    MoveCategory {
        category: usize,
        parent: Option<usize>,
    },
    DeleteCategory {
        category: usize,
    },
    LinkCategory {
        product: usize,
        category: usize,
        rank: u64,
    },
    UnlinkCategory {
        product: usize,
        category: usize,
    },
    LinkRelated {
        product: usize,
        shown: usize,
        position: u64,
    },
    UnlinkRelated {
        product: usize,
        shown: usize,
    },
    RenameSize {
        from: usize,
        to: usize,
    },
}

#[derive(Debug, Clone)]
enum Step {
    /// A new request.
    Apply(Vec<Op>),
    /// A retry of an earlier successful request, picked by index modulo
    /// how many there are.
    Retry(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let product = 0..PRODUCTS.len();
    let size = 0..SIZES.len();
    let category = 0..CATEGORIES.len();
    let parent = proptest::option::of(0..CATEGORIES.len());
    let rank = 0..4u64;
    prop_oneof![
        3 => (
            product.clone(),
            proptest::collection::vec(size.clone(), 0..4),
            prop::bool::weighted(0.8),
            prop::bool::weighted(0.8),
            any::<bool>(),
            proptest::option::of(prop::sample::select(vec![-200i64, -1, 0, 1, 150, 199, 200])),
            0..TEXTS.len(),
        )
            .prop_map(|(product, sizes, active, priced, polyester, weight, text)| Op::PutProduct {
                product,
                sizes,
                active,
                priced,
                polyester,
                weight,
                text,
            }),
        2 => (
            product.clone(),
            size.clone(),
            prop::sample::select(vec![0u64, 1990, 1999, 2000, 4990, 5000, 12000]),
        )
            .prop_map(|(product, size, amount)| Op::SetPrice { product, size, amount }),
        1 => product.clone().prop_map(|product| Op::DeleteProduct { product }),
        2 => (product.clone(), size.clone(), -3..4i64, any::<bool>()).prop_map(
            |(product, size, delta, allow_negative)| Op::AdjustStock { product, size, delta, allow_negative }
        ),
        1 => (product.clone(), size.clone(), any::<bool>())
            .prop_map(|(product, size, available)| Op::SetAvailability { product, size, available }),
        2 => (category.clone(), parent.clone(), rank.clone())
            .prop_map(|(category, parent, rank)| Op::PutCategory { category, parent, rank }),
        2 => (category.clone(), parent)
            .prop_map(|(category, parent)| Op::MoveCategory { category, parent }),
        1 => category.clone().prop_map(|category| Op::DeleteCategory { category }),
        3 => (product.clone(), category.clone(), rank.clone())
            .prop_map(|(product, category, rank)| Op::LinkCategory { product, category, rank }),
        1 => (product.clone(), category)
            .prop_map(|(product, category)| Op::UnlinkCategory { product, category }),
        3 => (product.clone(), product.clone(), rank)
            .prop_map(|(product, shown, position)| Op::LinkRelated { product, shown, position }),
        1 => (product.clone(), product)
            .prop_map(|(product, shown)| Op::UnlinkRelated { product, shown }),
        1 => (size.clone(), size).prop_map(|(from, to)| Op::RenameSize { from, to }),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => proptest::collection::vec(op(), 1..4).prop_map(Step::Apply),
        1 => any::<usize>().prop_map(Step::Retry),
    ]
}

/// The operation `op` names, given the current size names. Returns the
/// rename it makes, if any, so the caller can track names once it applies.
fn write_op(op: &Op, sizes: &[String; 3]) -> (WriteOp, Option<(usize, String)>) {
    let sku = |product: usize, size: usize| format!("{}-{}", PRODUCTS[product], sizes[size]);
    let op = match op {
        Op::PutProduct {
            product,
            sizes: chosen,
            active,
            priced,
            polyester,
            weight,
            text,
        } => {
            let chosen: Vec<&str> = chosen.iter().map(|&s| sizes[s].as_str()).collect();
            let mut input = tshirt(PRODUCTS[*product], &chosen);
            if !active {
                input.status = Status::Draft;
            }
            for variant in &mut input.variants {
                if !priced {
                    variant.price = None;
                }
            }
            if let (true, Some(first)) = (polyester, input.variants.first_mut()) {
                first.attributes.insert(
                    "material".into(),
                    AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
                );
            }
            input.description = TEXTS[*text].into();
            if let (1, Some(first)) = (*text % 2, input.variants.first_mut()) {
                first
                    .attributes
                    .insert("care".into(), AttributeValue::Text(TEXTS[*text].into()));
            }
            if let Some(weight) = weight {
                input
                    .attributes
                    .insert("weight".into(), AttributeValue::Integer(*weight));
                if let Some(last) = input.variants.last_mut() {
                    last.attributes
                        .insert("weight".into(), AttributeValue::Integer(weight + 1));
                }
            }
            WriteOp::UpsertProduct(input)
        }
        &Op::SetPrice {
            product,
            size,
            amount,
        } => WriteOp::SetPrice {
            sku: sku(product, size),
            price: brl(amount),
        },
        Op::DeleteProduct { product } => WriteOp::DeleteProduct {
            product: PRODUCTS[*product].into(),
        },
        &Op::AdjustStock {
            product,
            size,
            delta,
            allow_negative,
        } => WriteOp::AdjustStock {
            sku: sku(product, size),
            delta,
            allow_negative,
        },
        &Op::SetAvailability {
            product,
            size,
            available,
        } => WriteOp::SetAvailability {
            sku: sku(product, size),
            available,
        },
        Op::PutCategory {
            category,
            parent,
            rank,
        } => WriteOp::PutCategory(CategoryInput {
            external_id: CATEGORIES[*category].into(),
            name: String::new(),
            slug: String::new(),
            parent: parent.map(|p| CATEGORIES[p].into()),
            rank: *rank,
        }),
        Op::MoveCategory { category, parent } => WriteOp::MoveCategory {
            category: CATEGORIES[*category].into(),
            parent: parent.map(|p| CATEGORIES[p].into()),
        },
        Op::DeleteCategory { category } => WriteOp::DeleteCategory {
            category: CATEGORIES[*category].into(),
        },
        Op::LinkCategory {
            product,
            category,
            rank,
        } => WriteOp::Link(Link::InCategory {
            product: PRODUCTS[*product].into(),
            category: CATEGORIES[*category].into(),
            rank: *rank,
        }),
        Op::UnlinkCategory { product, category } => WriteOp::Unlink(Unlink::InCategory {
            product: PRODUCTS[*product].into(),
            category: CATEGORIES[*category].into(),
        }),
        Op::LinkRelated {
            product,
            shown,
            position,
        } => WriteOp::Link(Link::RelatedTo {
            product: PRODUCTS[*product].into(),
            shown: PRODUCTS[*shown].into(),
            position: *position,
        }),
        Op::UnlinkRelated { product, shown } => WriteOp::Unlink(Unlink::RelatedTo {
            product: PRODUCTS[*product].into(),
            shown: PRODUCTS[*shown].into(),
        }),
        Op::RenameSize { from, to } => {
            let renamed = format!("{}'", sizes[*to]);
            let op = WriteOp::RenameEnumValue {
                attribute: "size".into(),
                from: sizes[*from].clone(),
                to: renamed.clone(),
            };
            return (op, Some((*from, renamed)));
        }
    };
    (op, None)
}

fn everything<S: Storage>(catalog: &Catalog<S>) -> Vec<(storage::Bytes, storage::Bytes)> {
    catalog
        .storage()
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .map(Result::unwrap)
        .collect()
}

/// Runs `steps` against `catalog`, checking the keyspace after each.
fn run<S: Storage>(catalog: Catalog<S>, steps: Vec<Step>) -> Result<(), TestCaseError> {
    let t = catalog.create_tenant("acme").unwrap();
    schema(&catalog, t);
    // Start from a stocked store, so that sequences reach states an
    // empty one rarely does: a withdrawn variant still in stock, a sale
    // that empties one.
    for product in PRODUCTS {
        let mut input = tshirt(product, &SIZES);
        // One product in stock but never priced: not purchasable.
        if product == "p3" {
            input
                .variants
                .iter_mut()
                .for_each(|variant| variant.price = None);
        }
        catalog.put_product(t, &input).unwrap();
        for size in SIZES {
            catalog
                .adjust_stock(t, &format!("{product}-{size}"), 2, false)
                .unwrap();
        }
    }
    // Size names change under RenameSize; track the current ones.
    let mut sizes = SIZES.map(String::from);
    let mut applied: Vec<(Request, Ack)> = Vec::new();
    for (n, step) in steps.into_iter().enumerate() {
        match step {
            Step::Apply(ops) => {
                let mut renames = Vec::new();
                let ops = ops
                    .iter()
                    .map(|op| {
                        let (op, rename) = write_op(op, &sizes);
                        renames.extend(rename);
                        op
                    })
                    .collect();
                let request = Request {
                    idempotency_key: format!("k{n}"),
                    ops,
                };
                // Errors are expected: missing records, cycles, depth,
                // stock. check() proves a failed request changed nothing.
                if let Ok(ack) = catalog.apply(t, &request) {
                    for (size, renamed) in renames {
                        sizes[size] = renamed;
                    }
                    prop_assert!(!ack.replayed);
                    applied.push((request, ack));
                }
            }
            Step::Retry(pick) => {
                if applied.is_empty() {
                    continue;
                }
                let (request, ack) = &applied[pick % applied.len()];
                let before = everything(&catalog);
                let retry = catalog.apply(t, request).unwrap();
                prop_assert!(retry.replayed);
                prop_assert_eq!(&retry.results, &ack.results);
                prop_assert_eq!(everything(&catalog), before);
            }
        }
        check(&catalog, t);
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_requests_keep_the_keyspace_consistent(steps in proptest::collection::vec(step(), 1..30)) {
        run(Catalog::new(MemoryStorage::new()), steps)?;
    }

    /// The same requests on the LSM storage, with memtables small enough
    /// that a few requests flush, so the keyspace is read back through
    /// tables and merged scans.
    #[test]
    fn random_requests_keep_the_keyspace_consistent_on_the_lsm(
        steps in proptest::collection::vec(step(), 1..30)
    ) {
        let dir = Dir::new(Arc::new(SimFs::new()), "/db");
        let options = LsmOptions {
            memtable_size: 4096,
            background_flush: false,
            ..LsmOptions::default()
        };
        run(Catalog::new(LsmStorage::open_with(&dir, options).unwrap()), steps)?;
    }
}
