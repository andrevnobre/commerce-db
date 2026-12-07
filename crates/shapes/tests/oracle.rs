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
use std::collections::BTreeSet;
use std::sync::Arc;

use catalog::Tag;
use shapes::registered::{self, Call, Cell, Definition, Input, Rows};
use shapes::{
    Budget, Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, ProductCard,
    RelatedBlock, RelatedParams, SearchProducts, Shape, answer,
};
use storage::MemoryStorage;

const PRODUCTS: [&str; 4] = ["p0", "p1", "p2", "p3"];
const CATEGORIES: [&str; 3] = ["c0", "c1", "c2"];
const SIZES: [&str; 4] = ["P", "M", "G", "X"];
const FITS: [&str; 2] = ["slim", "loose"];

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
        proptest::option::of(prop::sample::select(&FITS[..])),
    )
        .prop_map(|(id, status, title, description, sizes, price, fit)| {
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
                attributes: fit
                    .map(|fit| Attributes::from([("fit".into(), AttributeValue::Enum(fit.into()))]))
                    .unwrap_or_default(),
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
        1 => (prop::sample::select(&FITS[..]), prop::sample::select(&["slim", "loose", "tight"][..]))
            .prop_map(|(from, to)| WriteOp::RenameEnumValue {
                attribute: "fit".into(),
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
    catalog
        .define_attribute(t, "fit", AttributeKind::Enum)
        .unwrap();
    for fit in FITS {
        catalog.add_enum_value(t, "fit", fit).unwrap();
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
                    attributes: match i {
                        0 | 2 => {
                            Attributes::from([("fit".into(), AttributeValue::Enum("slim".into()))])
                        }
                        1 => {
                            Attributes::from([("fit".into(), AttributeValue::Enum("loose".into()))])
                        }
                        _ => Attributes::new(),
                    },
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
            let params = PageParams {
                category: category.into(),
                page,
                size,
            };
            same::<ListCategoryPage>(engine, t, at_least, params.clone())?;
            listing_in_the_language(engine, t, &params)?;
        }
    }
    for product in PRODUCTS {
        related_in_the_language(engine, t, product, 2)?;
    }
    Ok(())
}

/// A registered shape, checked against the tenant's schema.
fn define(engine: &Engine<MemoryStorage>, t: TenantId, text: &str) -> Arc<Definition> {
    let schema = |name: &str| engine.catalog().attribute(t, name);
    match registered::check(text, &schema) {
        Ok(definition) => Arc::new(definition),
        Err(shapes::Error::Refused(refused)) => panic!("{}", refused.render(text)),
        Err(error) => panic!("{error}"),
    }
}

fn card_row(card: &ProductCard) -> Vec<Cell> {
    vec![
        Cell::Text(card.id.clone()),
        Cell::Text(card.title.clone()),
        card.price_from.clone().map_or(Cell::Absent, Cell::Money),
        Cell::Bool(card.purchasable),
    ]
}

/// The tags a registered answer depends on, but its own shape's: a
/// built-in shape is never registered again.
fn tags(engine: &Engine<MemoryStorage>, t: TenantId, call: &Call) -> BTreeSet<Tag> {
    let mut tags: BTreeSet<Tag> = engine
        .explain_call(t, call)
        .unwrap()
        .tags
        .into_iter()
        .collect();
    assert!(tags.remove(&Tag::Shape(call.definition().name.clone())));
    tags
}

/// `list_category_page` written in the language answers the same cards,
/// and depends on the same tags but the breadcrumb's, which it doesn't
/// show (#103).
fn listing_in_the_language(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    params: &PageParams,
) -> Result<(), TestCaseError> {
    let definition = define(
        engine,
        t,
        "DEFINE SHAPE listing (category, page, size) AS
           SELECT * FROM product WHERE product IN CATEGORY $category
           PAGE $page SIZE $size",
    );
    let call = Call::new(
        definition,
        1,
        vec![
            Input::Text(params.category.clone()),
            Input::Integer(params.page.into()),
            Input::Integer(params.size.into()),
        ],
    )
    .unwrap();
    let built_in = engine.answer::<ListCategoryPage>(t, params, None).unwrap();
    let registered = engine.call(t, &call, None).unwrap();
    let expected = built_in.output.as_ref().as_ref().map(|page| Rows {
        rows: page.products.iter().map(card_row).collect(),
        has_next: page.has_next,
    });
    prop_assert_eq!(registered.output.as_ref(), &expected);

    let built_in_tags: BTreeSet<Tag> = engine
        .explain::<ListCategoryPage>(t, params)
        .unwrap()
        .tags
        .into_iter()
        .collect();
    let registered_tags = tags(engine, t, &call);
    prop_assert!(registered_tags.is_subset(&built_in_tags));
    for tag in built_in_tags.difference(&registered_tags) {
        prop_assert!(
            matches!(tag, Tag::Category(_)),
            "only the breadcrumb's: {:?}",
            tag
        );
    }
    Ok(())
}

/// `related_block` written in the language: the same cards and the same
/// tags (#103).
fn related_in_the_language(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    product: &str,
    limit: u32,
) -> Result<(), TestCaseError> {
    let definition = define(
        engine,
        t,
        "DEFINE SHAPE also (product, limit) AS TRAVERSE RELATED_TO FROM $product LIMIT $limit",
    );
    let call = Call::new(
        definition,
        1,
        vec![Input::Text(product.into()), Input::Integer(limit.into())],
    )
    .unwrap();
    let params = RelatedParams {
        product: product.into(),
        limit,
    };
    let built_in = engine.answer::<RelatedBlock>(t, &params, None).unwrap();
    let registered = engine.call(t, &call, None).unwrap();
    let expected = built_in.output.as_ref().as_ref().map(|cards| Rows {
        rows: cards.iter().map(card_row).collect(),
        has_next: false,
    });
    prop_assert_eq!(registered.output.as_ref(), &expected);
    let built_in_tags: BTreeSet<Tag> = engine
        .explain::<RelatedBlock>(t, &params)
        .unwrap()
        .tags
        .into_iter()
        .collect();
    prop_assert_eq!(tags(engine, t, &call), built_in_tags);
    Ok(())
}

// ---- generated registered shapes (#103) ----

/// One generated shape: its text, and the values to call it with.
#[derive(Debug, Clone)]
struct Generated {
    text: String,
    calls: Vec<Vec<(String, Input)>>,
}

/// Values each parameter name may take in a call.
fn inputs(name: &str) -> BoxedStrategy<Input> {
    match name {
        "c" => prop::sample::select(&CATEGORIES[..])
            .prop_map(|c| Input::Text(c.into()))
            .boxed(),
        "p" => prop::sample::select(&PRODUCTS[..])
            .prop_map(|p| Input::Text(p.into()))
            .boxed(),
        "q" => prop::sample::select(&["plain", "p", "cotton linen", ""][..])
            .prop_map(|q| Input::Text(q.into()))
            .boxed(),
        "s" => prop::sample::select(&SIZES[..])
            .prop_map(|s| Input::Text(s.into()))
            .boxed(),
        "sizes" => prop::sample::subsequence(&SIZES[..3], 1..=2)
            .prop_map(|s| Input::TextList(s.into_iter().map(String::from).collect()))
            .boxed(),
        "max" => prop::sample::select(&[1000i64, 2000, 4000][..])
            .prop_map(Input::Integer)
            .boxed(),
        "f" => prop_oneof![
            Just(Input::Filters(vec![])),
            Just(Input::Filters(vec![Filter::Values {
                attribute: "fit".into(),
                values: vec!["slim".into()],
            }])),
            Just(Input::Filters(vec![Filter::Price {
                currency: "BRL".into(),
                min: Some(2000),
                max: None,
            }])),
        ]
        .boxed(),
        "n" => (1i64..4).prop_map(Input::Integer).boxed(),
        "pg" => (0i64..2).prop_map(Input::Integer).boxed(),
        _ => unreachable!("{name}"),
    }
}

fn generated() -> impl Strategy<Value = Generated> {
    let source = prop_oneof![
        Just(("product IN CATEGORY $c", "walk")),
        Just(("product IN CATEGORY TREE $c", "tree")),
        Just(("product MATCHES TEXT $q", "text")),
        Just(("", "catalog")),
        Just(("product.id = $p", "one")),
        Just(("", "related")),
    ];
    let conditions = prop::sample::subsequence(
        &[
            "product.size IN ('P', 'M')",
            "product.size = $s",
            "product.size IN $sizes",
            "product.fit = 'slim'",
            "product.price['BRL'] BETWEEN 1000 AND $max",
            "PURCHASABLE",
            "product MATCHES $f",
        ][..],
        0..=3,
    );
    let fields = prop_oneof![
        Just(vec!["*"]),
        prop::sample::subsequence(
            &[
                "product.id",
                "product.title",
                "product.description",
                "product.price",
                "product.purchasable",
                "product.fit",
            ][..],
            1..=4,
        ),
    ];
    let order = prop::sample::select(
        &[
            "",
            "newest",
            "product.price['BRL'] DESC",
            "rank",
            "relevance",
        ][..],
    );
    let size = prop::sample::select(&["LIMIT $n", "PAGE $pg SIZE $n"][..]);
    (source, conditions, fields, order, size)
        .prop_filter_map(
            "a shape the checker accepts",
            |((source, kind), conditions, fields, order, size)| {
                // Conditions on one attribute once.
                let sizes = conditions
                    .iter()
                    .filter(|c| c.starts_with("product.size"))
                    .count();
                if sizes > 1 {
                    return None;
                }
                let mut body = match kind {
                    "related" => format!("TRAVERSE RELATED_TO FROM $p {size}"),
                    "one" => format!("SELECT {} FROM product WHERE {source}", fields.join(", ")),
                    _ => {
                        let mut wheres: Vec<&str> = Vec::new();
                        if !source.is_empty() {
                            wheres.push(source);
                        }
                        wheres.extend(&conditions);
                        let mut body = format!("SELECT {} FROM product", fields.join(", "));
                        if !wheres.is_empty() {
                            body.push_str(&format!(" WHERE {}", wheres.join(" AND ")));
                        }
                        let order_ok = match (kind, order) {
                            (_, "") => true,
                            ("walk", "rank") => true,
                            ("walk", _) => false,
                            ("tree", "relevance")
                            | ("catalog", "relevance")
                            | ("catalog", "rank") => false,
                            ("text", "rank") => false,
                            _ => true,
                        };
                        if !order_ok {
                            return None;
                        }
                        if !order.is_empty() {
                            body.push_str(&format!(" ORDER BY {order}"));
                        }
                        body.push_str(&format!(" {size}"));
                        body
                    }
                };
                let params: Vec<&str> = ["c", "p", "q", "s", "sizes", "max", "f", "n", "pg"]
                    .into_iter()
                    .filter(|p| {
                        body.contains(&format!("${p} "))
                            || body.ends_with(&format!("${p}"))
                            || body.contains(&format!("${p})"))
                    })
                    .collect();
                body = format!("DEFINE SHAPE generated ({}) AS {body}", params.join(", "));
                Some((
                    body,
                    params.into_iter().map(String::from).collect::<Vec<_>>(),
                ))
            },
        )
        .prop_flat_map(|(text, params)| {
            let call = params
                .iter()
                .map(|p| {
                    let name = p.clone();
                    inputs(p).prop_map(move |input| (name.clone(), input))
                })
                .collect::<Vec<_>>();
            (Just(text), prop::collection::vec(call, 2..=2))
        })
        .prop_map(|(text, calls)| Generated { text, calls })
}

/// Every generated shape's answers, kept or computed, against the same
/// answers from scratch; both fail alike when the values are refused.
fn check_generated(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    shapes: &[(Arc<Definition>, Vec<Vec<Input>>)],
) -> Result<(), TestCaseError> {
    for (definition, calls) in shapes {
        for args in calls {
            let call = Call::new(definition.clone(), 1, args.clone()).unwrap();
            let kept = engine.call(t, &call, None);
            let fresh = registered::call_fresh(engine.catalog(), t, &call, None);
            match (kept, fresh) {
                (Ok(kept), Ok(fresh)) => prop_assert_eq!(
                    kept.output.as_ref(),
                    &fresh.output,
                    "{}\n{:?}",
                    definition.text,
                    args
                ),
                (Err(_), Err(_)) => {}
                (kept, fresh) => prop_assert!(
                    false,
                    "{}\n{:?}: kept {:?}, fresh {:?}",
                    definition.text,
                    args,
                    kept.map(drop),
                    fresh.map(drop)
                ),
            }
        }
    }
    Ok(())
}

/// A walk over a category without subcategories and a search over the
/// same category as a tree, in rank order, answer the same: the walk's
/// filters mean what the index's do (#103).
fn walk_and_search(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
) -> (Arc<Definition>, Arc<Definition>) {
    let conditions = "AND product.size IN ('P', 'M') AND product.price['BRL'] BETWEEN 1000 AND 3000 AND PURCHASABLE AND product MATCHES $f";
    let walk = define(
        engine,
        t,
        &format!(
            "DEFINE SHAPE walk (c, f) AS SELECT * FROM product WHERE product IN CATEGORY $c {conditions} LIMIT 10"
        ),
    );
    let search = define(
        engine,
        t,
        &format!(
            "DEFINE SHAPE search (c, f) AS SELECT * FROM product WHERE product IN CATEGORY TREE $c {conditions} ORDER BY rank LIMIT 10"
        ),
    );
    (walk, search)
}

fn walk_agrees_with_search(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    (walk, search): &(Arc<Definition>, Arc<Definition>),
) -> Result<(), TestCaseError> {
    for category in CATEGORIES {
        // A deleted category has no children to list, and is answered
        // `None` by both.
        if engine
            .catalog()
            .children(t, Some(category))
            .is_ok_and(|children| !children.is_empty())
        {
            continue;
        }
        for f in [
            vec![],
            vec![Filter::Values {
                attribute: "fit".into(),
                values: vec!["slim".into()],
            }],
        ] {
            let args = vec![Input::Text(category.into()), Input::Filters(f)];
            let walked = engine.call(t, &Call::new(walk.clone(), 1, args.clone()).unwrap(), None);
            let searched = engine.call(t, &Call::new(search.clone(), 1, args).unwrap(), None);
            match (walked, searched) {
                (Ok(walked), Ok(searched)) => {
                    prop_assert_eq!(
                        walked.output.as_ref(),
                        searched.output.as_ref(),
                        "{}",
                        category
                    )
                }
                (Err(_), Err(_)) => {}
                (walked, searched) => prop_assert!(
                    false,
                    "{}: walk {:?}, search {:?}",
                    category,
                    walked.map(drop),
                    searched.map(drop)
                ),
            }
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

    /// Four generated shapes a case, 64 cases: 256 shapes, each called
    /// with two sets of values after every request (#103).
    #[test]
    fn every_registered_answer_equals_the_answer_from_scratch(
        budget in prop_oneof![Just(4usize), Just(10_000)],
        generated in prop::collection::vec(generated(), 4),
        requests in prop::collection::vec(
            (prop::collection::vec(op(), 1..3), any::<bool>()),
            1..30,
        ),
    ) {
        let (engine, t) = engine(budget);
        let shapes: Vec<(Arc<Definition>, Vec<Vec<Input>>)> = generated
            .iter()
            .map(|g| {
                let definition = define(&engine, t, &g.text);
                let calls = g
                    .calls
                    .iter()
                    .map(|call| call.iter().map(|(_, input)| input.clone()).collect())
                    .collect();
                (definition, calls)
            })
            .collect();
        let pair = walk_and_search(&engine, t);
        check_generated(&engine, t, &shapes)?;
        walk_agrees_with_search(&engine, t, &pair)?;
        for (i, (ops, direct)) in requests.into_iter().enumerate() {
            if !(direct && ops.len() == 1 && write_directly(engine.catalog(), t, &ops[0])) {
                let request = Request { idempotency_key: format!("r{i}"), ops };
                let _ = engine.apply(t, &request);
            }
            check_generated(&engine, t, &shapes)?;
            walk_agrees_with_search(&engine, t, &pair)?;
        }
    }
}
