//! Registered shapes, called: values checked, rows built, sizes kept.

use std::sync::Arc;

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Price, ProductInput, Status,
    TenantId, VariantInput,
};
use shapes::registered::{self, Call, Cell, Definition, Input, Rows};
use shapes::{Engine, Error};
use storage::MemoryStorage;

/// A wine shop: three reds and a white in `reds`, by rank; `w1` shows the
/// others in its related block.
fn shop() -> (Engine<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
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
    (Engine::new(catalog), t)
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
