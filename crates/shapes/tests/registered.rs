//! Registered shapes, called: values checked, rows built, sizes kept.

use std::sync::Arc;

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Price, ProductInput, Status,
    TenantId, VariantInput,
};
use catalog::{Request, ShapeInput, WriteOp};
use shapes::registered::Registered;
use shapes::registered::{self, Call, Cell, Definition, Input, Rows};
use shapes::{Engine, Error, Weigh};
use storage::{Direction, KeyRange, LsmStorage, MemoryStorage, Snapshot, Storage};

/// A wine shop: three reds and a white in `reds`, by rank; `w1` shows the
/// others in its related block.
fn shop() -> (Engine<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = stock(&catalog);
    (Engine::new(catalog), t)
}

fn stock<S: Storage>(catalog: &Catalog<S>) -> TenantId {
    let t = catalog.create_tenant("wine").unwrap();
    catalog
        .define_attribute(t, "colour", AttributeKind::Enum)
        .unwrap();
    for colour in ["red", "white"] {
        catalog.add_enum_value(t, "colour", colour).unwrap();
    }
    catalog
        .define_attribute(t, "volume", AttributeKind::Integer { scale: 2 })
        .unwrap();
    catalog
        .put_category(
            t,
            &CategoryInput {
                external_id: "reds".into(),
                name: "Reds".into(),
                slug: "reds".into(),
                parent: None,
                rank: 0,
            },
        )
        .unwrap();
    for (i, (id, colour)) in [("w1", "red"), ("w2", "red"), ("w3", "white"), ("w4", "red")]
        .into_iter()
        .enumerate()
    {
        let mut attributes =
            Attributes::from([("colour".into(), AttributeValue::Enum(colour.into()))]);
        if id != "w4" {
            attributes.insert("volume".into(), AttributeValue::Integer(75));
        }
        catalog
            .put_product(
                t,
                &ProductInput {
                    external_id: id.into(),
                    status: Status::Active,
                    title: format!("Wine {id}"),
                    description: String::new(),
                    attributes,
                    variants: vec![VariantInput {
                        external_id: format!("{id}-75"),
                        attributes: Attributes::new(),
                        price: (id != "w4").then(|| Price {
                            amount_minor: 1000 * (i as u64 + 1),
                            currency: "EUR".into(),
                        }),
                    }],
                },
            )
            .unwrap();
        catalog
            .adjust_stock(t, &format!("{id}-75"), 5, false)
            .unwrap();
        catalog.link_category(t, id, "reds", i as u64).unwrap();
    }
    for (position, shown) in ["w2", "w3", "w4"].into_iter().enumerate() {
        catalog
            .link_related(t, "w1", shown, position as u64)
            .unwrap();
    }
    t
}

fn define(engine: &Engine<MemoryStorage>, t: TenantId, text: &str) -> Arc<Definition> {
    let schema = |name: &str| engine.catalog().attribute(t, name);
    Arc::new(registered::check(text, &schema).unwrap_or_else(|e| panic!("{e}")))
}

fn rows(engine: &Engine<MemoryStorage>, t: TenantId, call: &Call) -> Option<Rows> {
    engine.call(t, call, None).unwrap().output.as_ref().clone()
}

fn ids(rows: &Option<Rows>) -> Vec<String> {
    rows.as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|row| match &row[0] {
            Cell::Text(id) => id.clone(),
            cell => panic!("{cell:?}"),
        })
        .collect()
}

#[test]
fn values_are_checked_by_name_and_type() {
    let (engine, t) = shop();
    let definition = define(
        &engine,
        t,
        "DEFINE SHAPE reds (category, limit) AS SELECT * FROM product WHERE product IN CATEGORY $category LIMIT $limit",
    );
    let error = Call::new(definition.clone(), 1, vec![Input::Text("reds".into())]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("takes 2 parameters (category, limit), got 1"),
        "{error}"
    );
    let error = Call::new(
        definition.clone(),
        1,
        vec![Input::Text("reds".into()), Input::Text("3".into())],
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("parameter limit: expected integer, got text"),
        "{error}"
    );

    let call = Call::new(
        definition,
        1,
        vec![Input::Text("reds".into()), Input::Integer(0)],
    )
    .unwrap();
    let error = engine.call(t, &call, None).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("the limit must be 1 to 100")),
        "{error}"
    );
}

#[test]
fn a_walk_filters_pages_and_says_if_more_follow() {
    let (engine, t) = shop();
    let paged = define(
        &engine,
        t,
        "DEFINE SHAPE reds (page) AS
           SELECT product.id, product.price, product.volume, product.colour FROM product
           WHERE product IN CATEGORY 'reds' AND product.colour = 'red'
           PAGE $page SIZE 2",
    );
    let first = rows(
        &engine,
        t,
        &Call::new(paged.clone(), 1, vec![Input::Integer(0)]).unwrap(),
    );
    assert_eq!(ids(&first), ["w1", "w2"]);
    assert!(first.as_ref().unwrap().has_next);
    let row = &first.as_ref().unwrap().rows[0];
    assert_eq!(
        row[1],
        Cell::Money(Price {
            amount_minor: 1000,
            currency: "EUR".into()
        })
    );
    assert_eq!(
        row[2],
        Cell::Decimal {
            units: 75,
            scale: 2
        }
    );
    assert_eq!(row[3], Cell::Text("red".into()));

    let second = rows(
        &engine,
        t,
        &Call::new(paged, 1, vec![Input::Integer(1)]).unwrap(),
    );
    assert_eq!(ids(&second), ["w4"]);
    let second = second.unwrap();
    assert!(!second.has_next);
    assert_eq!(second.rows[0][1], Cell::Absent, "no price");
    assert_eq!(second.rows[0][2], Cell::Absent, "no volume");

    // LIMIT is the first n, and says nothing of more.
    let limited = define(
        &engine,
        t,
        "DEFINE SHAPE first (n) AS SELECT * FROM product WHERE product IN CATEGORY 'reds' LIMIT $n",
    );
    let first = rows(
        &engine,
        t,
        &Call::new(limited, 1, vec![Input::Integer(2)]).unwrap(),
    );
    assert_eq!(ids(&first), ["w1", "w2"]);
    assert!(!first.unwrap().has_next);
}

#[test]
fn a_search_answers_from_the_indexes() {
    let (engine, t) = shop();
    let cheapest = define(
        &engine,
        t,
        "DEFINE SHAPE cheapest (colours, page) AS
           SELECT product.id FROM product
           WHERE product IN CATEGORY TREE 'reds' AND product.colour IN $colours
             AND product.price['EUR'] BETWEEN 0 AND 5000
           ORDER BY product.price['EUR'] DESC
           PAGE $page SIZE 1",
    );
    assert!(!cheapest.kept());
    let call = Call::new(
        cheapest,
        1,
        vec![Input::TextList(vec!["red".into()]), Input::Integer(0)],
    )
    .unwrap();
    let found = rows(&engine, t, &call);
    assert_eq!(ids(&found), ["w2"]);
    assert!(found.unwrap().has_next);
    assert!(
        !engine.explain_call(t, &call).unwrap().kept,
        "computed, never kept"
    );
}

#[test]
fn what_it_starts_from_may_not_exist() {
    let (engine, t) = shop();
    let one = define(
        &engine,
        t,
        "DEFINE SHAPE one (id) AS SELECT * FROM product WHERE product.id = $id",
    );
    let call = Call::new(one, 1, vec![Input::Text("nope".into())]).unwrap();
    assert_eq!(rows(&engine, t, &call), None);
    let listing = define(
        &engine,
        t,
        "DEFINE SHAPE l (c) AS SELECT * FROM product WHERE product IN CATEGORY $c LIMIT 3",
    );
    let call = Call::new(listing, 1, vec![Input::Text("nope".into())]).unwrap();
    assert_eq!(rows(&engine, t, &call), None);
}

#[test]
fn a_write_drops_a_kept_walk() {
    let (engine, t) = shop();
    let also = define(
        &engine,
        t,
        "DEFINE SHAPE also (p) AS TRAVERSE RELATED_TO FROM $p LIMIT 2",
    );
    let call = Call::new(also, 1, vec![Input::Text("w1".into())]).unwrap();
    assert_eq!(ids(&rows(&engine, t, &call)), ["w2", "w3"]);
    assert!(engine.explain_call(t, &call).unwrap().kept);
    engine.catalog().delete_product(t, "w2").unwrap();
    assert!(
        !engine.explain_call(t, &call).unwrap().kept,
        "dropped by the closure"
    );
    assert_eq!(ids(&rows(&engine, t, &call)), ["w3", "w4"]);
}

// ---- registering (#104) ----

const REDS: &str = "DEFINE SHAPE reds (n) DESCRIPTION 'Red wines' AS
  SELECT product.id FROM product
  WHERE product IN CATEGORY 'reds' AND product.colour = 'red'
  LIMIT $n";

fn ready(registered: Option<Registered>) -> (Arc<Definition>, u64) {
    match registered {
        Some(Registered::Ready {
            definition,
            version,
            ..
        }) => (definition, version),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_registered_shape_is_called_and_replaced() {
    let (engine, t) = shop();
    assert_eq!(engine.shapes(t).unwrap(), vec![]);
    let (definition, first) = engine.register_shape(t, REDS).unwrap();
    assert_eq!(definition.description.as_deref(), Some("Red wines"));
    let (stored, version) = ready(engine.shape(t, "reds").unwrap());
    assert_eq!((stored.as_ref(), version), (definition.as_ref(), first));

    let call = Call::new(stored, version, vec![Input::Integer(5)]).unwrap();
    assert_eq!(ids(&rows(&engine, t, &call)), ["w1", "w2", "w4"]);
    assert!(engine.explain_call(t, &call).unwrap().kept);

    // Registered again: a later version, and the old one's answers go.
    let (_, second) = engine
        .register_shape(t, &REDS.replace("'red'", "'white'"))
        .unwrap();
    assert!(second > first);
    assert!(
        !engine.explain_call(t, &call).unwrap().kept,
        "dropped with its version"
    );
    let (stored, version) = ready(engine.shape(t, "reds").unwrap());
    assert_eq!(version, second);
    let call = Call::new(stored, version, vec![Input::Integer(5)]).unwrap();
    assert_eq!(ids(&rows(&engine, t, &call)), ["w3"]);

    engine.drop_shape(t, "reds").unwrap();
    assert!(
        !engine.explain_call(t, &call).unwrap().kept,
        "dropped with the shape"
    );
    assert_eq!(engine.shape(t, "reds").unwrap(), None);
    assert!(matches!(
        engine.drop_shape(t, "reds"),
        Err(Error::Catalog(catalog::Error::NotFound(_)))
    ));
}

/// Every key and value in the storage.
fn everything<S: Storage>(storage: &S) -> Vec<(Vec<u8>, Vec<u8>)> {
    storage
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .map(|pair| {
            let (key, value) = pair.unwrap();
            (key.to_vec(), value.to_vec())
        })
        .collect()
}

#[test]
fn validating_writes_nothing() {
    let (engine, t) = shop();
    let before = everything(engine.catalog().storage());
    let definition = engine.validate_shape(t, REDS).unwrap();
    assert_eq!(definition.name, "reds");
    let refused = engine.validate_shape(t, "DEFINE SHAPE x () AS SELECT * FROM product");
    assert!(matches!(refused, Err(Error::Refused(_))));
    assert_eq!(everything(engine.catalog().storage()), before);
    assert_eq!(engine.shapes(t).unwrap(), vec![]);
}

#[test]
fn shapes_are_compiled_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (t, version) = {
        let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
        let t = stock(&catalog);
        let engine = Engine::new(catalog);
        let (_, version) = engine.register_shape(t, REDS).unwrap();
        (t, version)
    };
    let engine = Engine::new(Catalog::new(LsmStorage::open(dir.path()).unwrap()));
    let (definition, again) = ready(engine.shape(t, "reds").unwrap());
    assert_eq!(again, version);
    let call = Call::new(definition, again, vec![Input::Integer(1)]).unwrap();
    let answer = engine.call(t, &call, None).unwrap();
    assert_eq!(ids(answer.output.as_ref()), ["w1"]);
}

#[test]
fn a_shape_that_no_longer_compiles_is_reported_not_lost() {
    let (engine, t) = shop();
    engine.register_shape(t, REDS).unwrap();
    // As if an upgrade refused what an older version accepted.
    engine
        .catalog()
        .put_shape(
            t,
            &ShapeInput {
                name: "old".into(),
                text: "DEFINE SHAPE old () AS SELECT * FROM product".into(),
                attributes: vec![],
                values: vec![],
            },
        )
        .unwrap();
    let shapes = engine.shapes(t).unwrap();
    assert_eq!(shapes.len(), 2);
    match &shapes[0] {
        Registered::Broken { name, refused, .. } => {
            assert_eq!(name, "old");
            assert!(refused.problems[0].message.contains("bounded"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(shapes[1], Registered::Ready { .. }));
}

#[test]
fn a_value_a_registered_shape_names_is_not_renamed() {
    let (engine, t) = shop();
    engine.register_shape(t, REDS).unwrap();
    let rename = |from: &str, to: &str| {
        engine.apply(
            t,
            &Request {
                idempotency_key: format!("rename-{from}"),
                ops: vec![WriteOp::RenameEnumValue {
                    attribute: "colour".into(),
                    from: from.into(),
                    to: to.into(),
                }],
            },
        )
    };
    let refused = rename("red", "rouge").unwrap_err();
    assert!(
        refused.to_string().contains("named by shape \"reds\""),
        "{refused}"
    );
    rename("white", "blanc").unwrap();
}

// ---- estimated cost (#106) ----

/// 6 categories of 40 products, by rank; every 10th product also in the
/// next category; each product shows the next 3 in its related block.
fn bigger() -> (Engine<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("big").unwrap();
    for c in 0..6 {
        catalog
            .put_category(
                t,
                &CategoryInput {
                    external_id: format!("c{c}"),
                    name: format!("Category {c}"),
                    slug: format!("c{c}"),
                    parent: None,
                    rank: c,
                },
            )
            .unwrap();
    }
    for i in 0..240u64 {
        let id = format!("p{i:03}");
        catalog
            .put_product(
                t,
                &ProductInput {
                    external_id: id.clone(),
                    status: Status::Active,
                    title: format!("A product called number {i}"),
                    description: String::new(),
                    attributes: Attributes::new(),
                    variants: vec![VariantInput {
                        external_id: format!("{id}-1"),
                        attributes: Attributes::new(),
                        price: Some(Price {
                            amount_minor: 1000 + i,
                            currency: "EUR".into(),
                        }),
                    }],
                },
            )
            .unwrap();
        let c = i / 40;
        catalog
            .link_category(t, &id, &format!("c{c}"), i % 40)
            .unwrap();
        if i % 10 == 0 {
            catalog
                .link_category(t, &id, &format!("c{}", (c + 1) % 6), 100 + i)
                .unwrap();
        }
    }
    for i in 0..240u64 {
        for k in 1..=3 {
            let shown = format!("p{:03}", (i + k) % 240);
            catalog
                .link_related(t, &format!("p{i:03}"), &shown, k)
                .unwrap();
        }
    }
    (Engine::new(catalog), t)
}

#[test]
fn the_census_counts_the_catalog() {
    let (engine, t) = bigger();
    let census = engine.catalog().read(t).unwrap().census().unwrap();
    assert_eq!(
        census,
        catalog::Census {
            products: 240,
            categories: 6,
            largest_category: 44,
            most_categories_per_product: 2,
            longest_related_block: 3,
            most_blocks_showing_a_product: 3,
        }
    );
}

#[test]
fn a_listings_cost_bounds_what_is_measured() {
    let (engine, t) = bigger();
    let text = "DEFINE SHAPE listing (category, page) AS
      SELECT product.id, product.title, product.price FROM product
      WHERE product IN CATEGORY $category PAGE $page SIZE 10";
    let definition = Arc::new(engine.validate_shape(t, text).unwrap());
    let cost = engine.estimate_shape(t, &definition).unwrap();
    assert!(cost.kept);
    // 6 categories × 5 pages (44 members at most, 10 a page).
    assert_eq!(cost.answers, registered::Bound::AtMost(30));
    // A product in 2 categories, on every page of each that walks past it.
    assert_eq!(cost.fan_out, registered::Bound::AtMost(10));
    assert_eq!(cost.products_read, 44);
    assert!(
        cost.depends_on
            .iter()
            .any(|d| d.contains("every member walked past"))
    );
    assert!(cost.warnings.is_empty(), "{:?}", cost.warnings);

    // Keep every answer, and weigh them.
    let mut kept = 0;
    let mut largest = 0;
    for c in 0..6 {
        for page in 0..5 {
            let call = Call::new(
                definition.clone(),
                1,
                vec![Input::Text(format!("c{c}")), Input::Integer(page)],
            )
            .unwrap();
            let answer = engine.call(t, &call, None).unwrap();
            largest = largest.max(answer.output.as_ref().as_ref().unwrap().weight());
            kept += 1;
        }
    }
    assert_eq!(engine.materialized(t), kept);
    assert!(kept as u64 <= 30);
    // The estimate is a full page of the sampled rows: within a factor of
    // two of the largest answer measured.
    let estimate = cost.bytes_per_answer as f64;
    assert!(
        (0.5..=2.0).contains(&(estimate / largest as f64)),
        "estimated {estimate}, largest measured {largest}"
    );

    // One price change to p000 — in c0 at rank 0 and in c1 — drops what
    // the fan-out bounds.
    let before = engine.materialized(t);
    engine
        .catalog()
        .set_price(
            t,
            "p000-1",
            &Price {
                amount_minor: 1,
                currency: "EUR".into(),
            },
        )
        .unwrap();
    let dropped = (before - engine.materialized(t)) as u64;
    assert!(dropped > 0 && dropped <= 10, "dropped {dropped}");
}

#[test]
fn a_related_blocks_and_a_searchs_cost() {
    let (engine, t) = bigger();
    let related = engine
        .validate_shape(
            t,
            "DEFINE SHAPE also (p, n) AS TRAVERSE RELATED_TO FROM $p LIMIT $n",
        )
        .unwrap();
    let cost = engine.estimate_shape(t, &related).unwrap();
    // 240 products × 100 limits.
    assert_eq!(cost.answers, registered::Bound::AtMost(24_000));
    // Its own block and the 3 that show it, for each of 100 limits.
    assert_eq!(cost.fan_out, registered::Bound::AtMost(400));

    let search = engine
        .validate_shape(
            t,
            "DEFINE SHAPE find (q, f) AS SELECT * FROM product
               WHERE product MATCHES TEXT $q AND product MATCHES $f LIMIT 24",
        )
        .unwrap();
    let cost = engine.estimate_shape(t, &search).unwrap();
    assert!(!cost.kept);
    assert_eq!(cost.answers, registered::Bound::AtMost(0));
    assert_eq!(cost.fan_out, registered::Bound::AtMost(0));
    assert_eq!(cost.products_read, 24);
    assert!(cost.reads.iter().any(|r| r.contains("term index")));

    // Filters from the shopper on a kept walk: no bound but the budget.
    let open = engine
        .validate_shape(
            t,
            "DEFINE SHAPE open (c, f, page, size) AS SELECT * FROM product
               WHERE product IN CATEGORY $c AND product MATCHES $f PAGE $page SIZE $size",
        )
        .unwrap();
    let cost = engine.estimate_shape(t, &open).unwrap();
    assert!(matches!(cost.answers, registered::Bound::Unbounded(_)));
    assert!(cost.warnings.iter().any(|w| w.contains("no bound")));
}
