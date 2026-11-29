//! Random sequences of operations over a few products and categories, with
//! the keyspace checked after every step.
//!
//! The universe is small on purpose, so that sequences keep hitting the same
//! records: relinking, moving a category that has products, deleting a
//! product others show. Operations that fail are part of the test too: a
//! failed write must leave nothing behind, which the check after it proves.

use proptest::prelude::*;

use super::*;

const PRODUCTS: [&str; 4] = ["p0", "p1", "p2", "p3"];
const CATEGORIES: [&str; 4] = ["c0", "c1", "c2", "c3"];
const SIZES: [&str; 3] = ["P", "M", "G"];

#[derive(Debug, Clone)]
enum Op {
    PutProduct {
        product: usize,
        sizes: Vec<usize>,
    },
    DeleteProduct {
        product: usize,
    },
    AdjustStock {
        product: usize,
        size: usize,
        delta: i64,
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

fn op() -> impl Strategy<Value = Op> {
    let product = 0..PRODUCTS.len();
    let category = 0..CATEGORIES.len();
    let parent = proptest::option::of(0..CATEGORIES.len());
    let rank = 0..4u64;
    prop_oneof![
        3 => (product.clone(), proptest::collection::vec(0..SIZES.len(), 0..4))
            .prop_map(|(product, sizes)| Op::PutProduct { product, sizes }),
        1 => product.clone().prop_map(|product| Op::DeleteProduct { product }),
        1 => (product.clone(), 0..SIZES.len(), -3..4i64)
            .prop_map(|(product, size, delta)| Op::AdjustStock { product, size, delta }),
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
        1 => (0..SIZES.len(), 0..SIZES.len()).prop_map(|(from, to)| Op::RenameSize { from, to }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_operations_keep_the_keyspace_consistent(ops in proptest::collection::vec(op(), 1..40)) {
        let catalog = Catalog::new(MemoryStorage::new());
        let t = catalog.create_tenant("acme").unwrap();
        schema(&catalog, t);
        // Size names change under RenameSize; track the current ones.
        let mut sizes = SIZES.map(String::from);
        for op in ops {
            // Errors are expected (missing records, cycles, depth); the
            // check below proves that a failed write changed nothing.
            let _ = match &op {
                Op::PutProduct { product, sizes: chosen } => {
                    let chosen: Vec<&str> = chosen.iter().map(|&s| sizes[s].as_str()).collect();
                    catalog.put_product(t, &tshirt(PRODUCTS[*product], &chosen)).map(drop)
                }
                Op::DeleteProduct { product } => catalog.delete_product(t, PRODUCTS[*product]),
                Op::AdjustStock { product, size, delta } => catalog
                    .adjust_stock(t, &format!("{}-{}", PRODUCTS[*product], sizes[*size]), *delta)
                    .map(drop),
                Op::PutCategory { category, parent, rank } => catalog.put_category(
                    t,
                    &CategoryInput {
                        external_id: CATEGORIES[*category].into(),
                        name: String::new(),
                        slug: String::new(),
                        parent: parent.map(|p| CATEGORIES[p].into()),
                        rank: *rank,
                    },
                ),
                Op::MoveCategory { category, parent } => {
                    catalog.move_category(t, CATEGORIES[*category], parent.map(|p| CATEGORIES[p]))
                }
                Op::DeleteCategory { category } => catalog.delete_category(t, CATEGORIES[*category]),
                Op::LinkCategory { product, category, rank } => {
                    catalog.link_category(t, PRODUCTS[*product], CATEGORIES[*category], *rank)
                }
                Op::UnlinkCategory { product, category } => catalog
                    .unlink_category(t, PRODUCTS[*product], CATEGORIES[*category])
                    .map(drop),
                Op::LinkRelated { product, shown, position } => {
                    catalog.link_related(t, PRODUCTS[*product], PRODUCTS[*shown], *position)
                }
                Op::UnlinkRelated { product, shown } => catalog
                    .unlink_related(t, PRODUCTS[*product], PRODUCTS[*shown])
                    .map(drop),
                Op::RenameSize { from, to } => {
                    let renamed = format!("{}'", sizes[*to]);
                    let result = catalog.rename_enum_value(t, "size", &sizes[*from], &renamed);
                    if result.is_ok() {
                        sizes[*from] = renamed;
                    }
                    result
                }
            };
            check(&catalog, t);
        }
    }
}
