//! The oracle: after any sequence of writes, every answer the engine gives
//! equals the answer computed from scratch.
//!
//! This is what keeps hand-written dependencies honest. A shape that forgets
//! to declare a tag, or a write whose tags miss a change, leaves a kept
//! answer stale, and the next round of reads here finds it. Every answer is
//! read after every request, so answers are kept across many writes and
//! each write has to drop exactly the right ones. The universe is small and
//! starts full — every product active, in stock and listed, a category tree,
//! a related block — so that most requests apply and keep hitting what the
//! answers show. A tiny budget runs some cases with constant eviction.

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Facet, FacetQuery, Filter,
    Link, Price, ProductInput, Request, SearchQuery, Sort, Status, TenantId, Unlink, VariantInput,
    Version, WriteOp,
};
use proptest::prelude::*;
use shapes::{
    Budget, Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, RelatedBlock,
    RelatedParams, SearchProducts, Shape, answer,
};
use storage::MemoryStorage;

const PRODUCTS: [&str; 4] = ["p0", "p1", "p2", "p3"];
const CATEGORIES: [&str; 3] = ["c0", "c1", "c2"];
const SIZES: [&str; 4] = ["P", "M", "G", "X"];

fn product() -> impl Strategy<Value = String> {
    prop::sample::select(&PRODUCTS[..]).prop_map(String::from)
}

fn category() -> impl Strategy<Value = String> {
    prop::sample::select(&CATEGORIES[..]).prop_map(String::from)
}

fn size() -> impl Strategy<Value = &'static str> {
    prop::sample::select(&SIZES[..3])
}

fn sku() -> impl Strategy<Value = String> {
    (product(), size()).prop_map(|(product, size)| format!("{product}-{size}"))
}

fn status() -> impl Strategy<Value = Status> {
    prop_oneof![
        Just(Status::Draft),
        Just(Status::Active),
        Just(Status::Active),
        Just(Status::Archived)
    ]
}

fn price() -> impl Strategy<Value = Price> {
    (1u64..4).prop_map(|amount| Price {
        amount_minor: amount * 1000,
        currency: "BRL".into(),
    })
}

fn upsert() -> impl Strategy<Value = WriteOp> {
    (
        product(),
        status(),
        prop::sample::select(&["Plain", "Striped"][..]),
        prop::sample::select(&["Cotton", "Linen"][..]),
        prop::sample::subsequence(&SIZES[..3], 1..=3),
        proptest::option::of(price()),
    )
        .prop_map(|(id, status, title, description, sizes, price)| {
            WriteOp::UpsertProduct(ProductInput {
                variants: sizes
                    .into_iter()
                    .map(|size| VariantInput {
                        external_id: format!("{id}-{size}"),
                        attributes: Attributes::from([(
                            "size".into(),
                            AttributeValue::Enum(size.into()),
                        )]),
                        price: price.clone(),
                    })
                    .collect(),
                external_id: id,
                status,
                title: title.into(),
                description: description.into(),
                attributes: Attributes::new(),
            })
        })
}

fn op() -> impl Strategy<Value = WriteOp> {
    prop_oneof![
        3 => upsert(),
        1 => product().prop_map(|product| WriteOp::DeleteProduct { product }),
        2 => (sku(), price()).prop_map(|(sku, price)| WriteOp::SetPrice { sku, price }),
        2 => (sku(), -3i64..4, any::<bool>()).prop_map(|(sku, delta, allow_negative)| {
            WriteOp::AdjustStock { sku, delta, allow_negative }
        }),
        1 => (sku(), any::<bool>())
            .prop_map(|(sku, available)| WriteOp::SetAvailability { sku, available }),
        1 => (
            category(),
            proptest::option::of(category()),
            prop::sample::select(&["Shirts", "Tops"][..]),
            0u64..3,
        )
            .prop_map(|(id, parent, name, rank)| {
                WriteOp::PutCategory(CategoryInput {
                    slug: id.clone(),
                    external_id: id,
                    name: name.into(),
                    parent,
                    rank,
                })
            }),
        1 => (category(), proptest::option::of(category()))
            .prop_map(|(category, parent)| WriteOp::MoveCategory { category, parent }),
        1 => category().prop_map(|category| WriteOp::DeleteCategory { category }),
        3 => (product(), category(), 0u64..3).prop_map(|(product, category, rank)| {
            WriteOp::Link(Link::InCategory { product, category, rank })
        }),
        1 => (product(), category())
            .prop_map(|(product, category)| WriteOp::Unlink(Unlink::InCategory {
                product,
                category,
            })),
        2 => (product(), product(), 0u64..3).prop_map(|(product, shown, position)| {
            WriteOp::Link(Link::RelatedTo { product, shown, position })
        }),
        1 => (product(), product())
            .prop_map(|(product, shown)| WriteOp::Unlink(Unlink::RelatedTo { product, shown })),
        1 => (prop::sample::select(&SIZES[..]), prop::sample::select(&SIZES[..]))
            .prop_map(|(from, to)| WriteOp::RenameEnumValue {
                attribute: "size".into(),
                from: from.into(),
                to: to.into(),
            }),
    ]
}

/// Every product active with all sizes in stock; c0 > c1, and c2 a root;
/// p0 and p1 in c0, p2 and p3 in c1, p0 and p3 in c2; p0 shows p1 and p2.
fn engine(budget: usize) -> (Engine<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("acme").unwrap();
    catalog
        .define_attribute(t, "size", AttributeKind::Enum)
        .unwrap();
    for size in &SIZES[..3] {
        catalog.add_enum_value(t, "size", size).unwrap();
    }
    for (category, parent) in [("c0", None), ("c1", Some("c0")), ("c2", None)] {
        catalog
            .put_category(
                t,
                &CategoryInput {
                    external_id: category.into(),
                    name: "Shirts".into(),
                    slug: category.into(),
                    parent: parent.map(Into::into),
                    rank: 0,
                },
            )
            .unwrap();
    }
    for (i, id) in PRODUCTS.into_iter().enumerate() {
        catalog
            .put_product(
                t,
                &ProductInput {
                    external_id: id.into(),
                    status: Status::Active,
                    title: "Plain".into(),
                    description: "Cotton".into(),
                    attributes: Attributes::new(),
                    variants: SIZES[..3]
                        .iter()
                        .map(|size| VariantInput {
                            external_id: format!("{id}-{size}"),
                            attributes: Attributes::from([(
                                "size".into(),
                                AttributeValue::Enum((*size).into()),
                            )]),
                            price: Some(Price {
                                amount_minor: 1000 * (i as u64 + 1),
                                currency: "BRL".into(),
                            }),
                        })
                        .collect(),
                },
            )
            .unwrap();
        for size in &SIZES[..3] {
            catalog
                .adjust_stock(t, &format!("{id}-{size}"), 2, false)
                .unwrap();
        }
    }
    for (product, category, rank) in [
        ("p0", "c0", 0),
        ("p1", "c0", 1),
        ("p2", "c1", 0),
        ("p3", "c1", 1),
        ("p0", "c2", 1),
        ("p3", "c2", 0),
    ] {
        catalog.link_category(t, product, category, rank).unwrap();
    }
    for (shown, position) in [("p1", 0), ("p2", 1)] {
        catalog.link_related(t, "p0", shown, position).unwrap();
    }
    let engine = Engine::with_budget(
        catalog,
        Budget {
            answers_per_tenant: budget,
            ..Budget::default()
        },
    );
    (engine, t)
}

/// Every answer from the engine against the same answer from scratch.
/// Every answer from the engine, at `at_least` when given, against the same
/// answer from scratch.
fn check_every_answer(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    at_least: Option<Version>,
) -> Result<(), TestCaseError> {
    fn same<Sh: Shape>(
        engine: &Engine<MemoryStorage>,
        t: TenantId,
        at_least: Option<Version>,
        params: Sh::Params,
    ) -> Result<(), TestCaseError>
    where
        Sh::Output: PartialEq + std::fmt::Debug,
        Sh::Params: std::fmt::Debug,
    {
        let kept = engine.answer::<Sh>(t, &params, at_least).unwrap();
        if let Some(at_least) = at_least {
            prop_assert!(kept.version >= at_least);
        }
        let fresh = answer::<Sh, _>(engine.catalog(), t, &params, None).unwrap();
        prop_assert_eq!(
            kept.output.as_ref(),
            &fresh.output,
            "{} {:?}, kept at {:?}, fresh at {:?}",
            Sh::NAME,
            params,
            kept.version,
            fresh.version
        );
        Ok(())
    }

    for product in PRODUCTS {
        same::<GetProduct>(engine, t, at_least, product.into())?;
        same::<RelatedBlock>(
            engine,
            t,
            at_least,
            RelatedParams {
                product: product.into(),
                limit: 2,
            },
        )?;
    }
    for (text, sort) in [
        ("", Sort::Newest),
        ("p", Sort::Relevance),
        (
            "",
            Sort::PriceHighest {
                currency: "BRL".into(),
            },
        ),
    ] {
        same::<SearchProducts>(
            engine,
            t,
            at_least,
            SearchQuery {
                text: text.into(),
                category: None,
                filters: vec![],
                facets: vec![Facet::Values {
                    attribute: "size".into(),
                }],
                only_purchasable: false,
                sort,
                page: 0,
                size: 3,
            },
        )?;
    }
    for category in CATEGORIES {
        for only_purchasable in [false, true] {
            same::<FacetCountsShape>(
                engine,
                t,
                at_least,
                FacetQuery {
                    category: category.into(),
                    filters: vec![Filter::Price {
                        currency: "BRL".into(),
                        min: None,
                        max: Some(2000),
                    }],
                    facets: vec![Facet::Values {
                        attribute: "size".into(),
                    }],
                    only_purchasable,
                },
            )?;
        }
        for (page, size) in [(0, 1), (1, 1), (0, 3)] {
            same::<ListCategoryPage>(
                engine,
                t,
                at_least,
                PageParams {
                    category: category.into(),
                    page,
                    size,
                },
            )?;
        }
    }
    Ok(())
}

/// Makes `op` through the catalog's single-operation method, if it has
/// one this test uses; returns whether it did.
fn write_directly(catalog: &Catalog<MemoryStorage>, t: TenantId, op: &WriteOp) -> bool {
    let _ = match op {
        WriteOp::UpsertProduct(input) => catalog.put_product(t, input).map(drop),
        WriteOp::DeleteProduct { product } => catalog.delete_product(t, product),
        WriteOp::SetPrice { sku, price } => catalog.set_price(t, sku, price),
        WriteOp::AdjustStock {
            sku,
            delta,
            allow_negative,
        } => catalog
            .adjust_stock(t, sku, *delta, *allow_negative)
            .map(drop),
        WriteOp::Link(Link::InCategory {
            product,
            category,
            rank,
        }) => catalog.link_category(t, product, category, *rank),
        _ => return false,
    };
    true
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_answer_equals_the_answer_from_scratch(
        budget in prop_oneof![Just(4usize), Just(10_000)],
        requests in prop::collection::vec(
            (prop::collection::vec(op(), 1..3), any::<bool>()),
            1..40,
        ),
    ) {
        let (engine, t) = engine(budget);
        check_every_answer(&engine, t, None)?;
        for (i, (ops, direct)) in requests.into_iter().enumerate() {
            // A failed write changes nothing; the check proves that too.
            let at_least = match (direct, ops.as_slice()) {
                // Through the catalog's own methods, which return no
                // version: the closure must run for them all the same.
                (true, [op]) if write_directly(engine.catalog(), t, op) => None,
                _ => {
                    let request = Request { idempotency_key: format!("r{i}"), ops };
                    engine.apply(t, &request).ok().map(|ack| ack.version)
                }
            };
            check_every_answer(&engine, t, at_least)?;
        }
        if budget > 100 {
            let stats = engine.stats();
            prop_assert!(stats.hits > 0, "nothing was answered from a kept answer");
        }
    }
}
