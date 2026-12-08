use proptest::prelude::*;

use crate::{
    Body, Condition, Construct, Fields, Key, Name, Order, Path, Select, Shape, Size, Span,
    Traverse, Value, Values, parse,
};

fn select(text: &str) -> Select {
    match parse(text)
        .unwrap_or_else(|error| panic!("{}", error.render(text)))
        .body
    {
        Body::Select(select) => select,
        Body::Traverse(_) => panic!("not a SELECT"),
    }
}

fn error(text: &str) -> String {
    match parse(text) {
        Ok(shape) => panic!("parsed: {shape:?}"),
        Err(error) => error.render(text),
    }
}

fn constructs(text: &str) -> Vec<Construct> {
    let shape = parse(text).unwrap_or_else(|error| panic!("{}", error.render(text)));
    shape.unsupported().iter().map(|u| u.what.clone()).collect()
}

fn name(text: &str) -> Name {
    Name {
        text: text.to_owned(),
        span: Span::default(),
    }
}

fn path(parts: &[&str]) -> Path {
    Path {
        parts: parts.iter().map(|part| name(part)).collect(),
        key: None,
        span: Span::default(),
    }
}

fn param(text: &str) -> Value {
    Value::Param(name(text))
}

const SALE_REDS: &str = "
DEFINE SHAPE sale_reds (category, country, limit)
  DESCRIPTION 'Red wines on sale, cheapest first'
AS
  SELECT product.id, product.title, product.price
  FROM product
  WHERE product IN CATEGORY TREE $category
    AND product.colour = 'red'
    AND product.country = $country
  ORDER BY product.price['EUR']
  LIMIT $limit;
";

#[test]
fn the_example_parses_to_its_tree() {
    let shape = parse(SALE_REDS).unwrap();
    let mut price = path(&["product", "price"]);
    price.key = Some(Value::Str("EUR".into(), Span::default()));
    let expected = Shape {
        name: name("sale_reds"),
        params: vec![name("category"), name("country"), name("limit")],
        description: Some("Red wines on sale, cheapest first".into()),
        body: Body::Select(Select {
            fields: Fields::List(vec![
                path(&["product", "id"]),
                path(&["product", "title"]),
                path(&["product", "price"]),
            ]),
            from: name("product"),
            conditions: vec![
                Condition::InCategory {
                    entity: name("product"),
                    tree: true,
                    category: param("category"),
                    span: Span::default(),
                },
                Condition::Equals {
                    field: path(&["product", "colour"]),
                    value: Value::Str("red".into(), Span::default()),
                    span: Span::default(),
                },
                Condition::Equals {
                    field: path(&["product", "country"]),
                    value: param("country"),
                    span: Span::default(),
                },
            ],
            order: vec![Order {
                key: Key::Field(price),
                descending: false,
                explicit: false,
                span: Span::default(),
            }],
            size: Some(Size::Limit(param("limit"))),
            unsupported: vec![],
        }),
        span: Span::default(),
    };
    assert_eq!(shape, expected);
    assert!(shape.unsupported().is_empty());
}

#[test]
fn spans_point_at_the_text() {
    let shape = parse(SALE_REDS).unwrap();
    assert_eq!(
        &SALE_REDS[shape.name.span.start..shape.name.span.end],
        "sale_reds"
    );
    let Body::Select(select) = &shape.body else {
        panic!()
    };
    let span = select.conditions[1].span();
    assert_eq!(&SALE_REDS[span.start..span.end], "product.colour = 'red'");
    assert!(SALE_REDS[shape.span.start..shape.span.end].starts_with("DEFINE"));
    assert!(SALE_REDS[shape.span.start..shape.span.end].ends_with("$limit"));
}

#[test]
fn the_design_examples_parse() {
    // docs/design.md §7, with the edge the catalog has.
    let listing = select(
        "DEFINE SHAPE list_category_page (category_id, page, filters) AS
           SELECT product.id, product.title, product.price
           FROM product
           WHERE product IN CATEGORY $category_id
             AND product MATCHES $filters
           ORDER BY rank
           PAGE $page SIZE 24;",
    );
    assert_eq!(listing.conditions.len(), 2);
    assert!(matches!(listing.conditions[1], Condition::Matches { .. }));
    assert!(matches!(listing.size, Some(Size::Page { .. })));

    let shape = parse(
        "define shape related_block (product_id, limit) as
           traverse RELATED_TO from $product_id
           limit $limit",
    )
    .unwrap();
    let Body::Traverse(Traverse {
        edge, from, size, ..
    }) = shape.body
    else {
        panic!()
    };
    assert_eq!(edge.text, "RELATED_TO");
    assert_eq!(from, param("product_id"));
    assert_eq!(size, Some(Size::Limit(param("limit"))));
}

#[test]
fn every_condition_parses() {
    let select = select(
        "DEFINE SHAPE s (id, ids, q, low, high, list) AS
         SELECT * FROM product
         WHERE product.id = $id
           AND product.size IN ('S', 'M', 'L')
           AND product.colour IN $list
           AND product.weight BETWEEN 1.50 AND $high
           AND product.price['BRL'] BETWEEN $low AND -3
           AND product.organic = TRUE
           AND (product MATCHES TEXT $q AND PURCHASABLE)
         ORDER BY newest DESC, relevance ASC
         LIMIT 10",
    );
    assert!(matches!(select.fields, Fields::All(_)));
    assert_eq!(select.conditions.len(), 8);
    assert!(matches!(
        &select.conditions[2],
        Condition::In {
            values: Values::Param(_),
            ..
        }
    ));
    assert!(
        matches!(&select.conditions[3], Condition::Between { low: Value::Number(n, _), .. } if n == "1.50")
    );
    assert!(
        matches!(&select.conditions[4], Condition::Between { high: Value::Number(n, _), .. } if n == "-3")
    );
    assert!(matches!(
        select.conditions[5],
        Condition::Equals {
            value: Value::Bool(true, _),
            ..
        }
    ));
    assert!(matches!(
        select.conditions[6],
        Condition::MatchesText { .. }
    ));
    assert!(matches!(select.conditions[7], Condition::Purchasable(_)));
    assert_eq!(select.order.len(), 2);
    assert!(select.order[0].descending && !select.order[1].descending && select.order[1].explicit);
}

#[test]
fn lexical_rules() {
    // Keywords in any case; keywords as names after $, a dot, and in the
    // header; quotes doubled; comments.
    let select = select(
        "Define Shape s (limit, order) As -- a comment
         SeLeCt product.order, product.limit From product
         Where product.name = 'Ana''s Açaí' -- another
         Limit $limit",
    );
    let Fields::List(fields) = &select.fields else {
        panic!()
    };
    assert_eq!(fields[0], path(&["product", "order"]));
    assert!(
        matches!(&select.conditions[0], Condition::Equals { value: Value::Str(s, _), .. } if s == "Ana's Açaí")
    );
}

#[test]
fn errors_point_at_the_mistake() {
    let shown = error(
        "DEFINE SHAPE s (limit) AS
  SELECT product.id FROM product
  ORDER BY LIMIT $limit",
    );
    assert!(shown.contains("line 3, column 12"), "{shown}");
    assert!(shown.contains("expected what to order by"), "{shown}");

    let shown =
        error("DEFINE SHAPE s () AS SELECT product.id FROM product WHERE product.a = $nope");
    assert!(
        shown.contains("$nope is not a parameter of this shape"),
        "{shown}"
    );
    assert!(shown.ends_with("^^^^^"), "{shown}");

    let cases = [
        (
            "SELECT product.id FROM product",
            "a shape is declared, not run",
        ),
        (
            "DEFINE SHAPE s ($a) AS SELECT * FROM product",
            "declared without $",
        ),
        (
            "DEFINE SHAPE s (a, a) AS SELECT * FROM product",
            "declared twice",
        ),
        ("DEFINE SHAPE s () SELECT * FROM product", "expected AS"),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = \"x\"",
            "single quotes",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = 'x",
            "never closed",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = NULL",
            "no NULL",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = other",
            "compare with a value",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a",
            "expected =, IN or BETWEEN",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product LIMIT 1 LIMIT 2",
            "one LIMIT",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE PURCHASABLE WHERE PURCHASABLE",
            "WHERE appears twice",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product; DEFINE SHAPE t () AS SELECT * FROM product",
            "one shape at a time",
        ),
        (
            "DEFINE SHAPE s () AS TRAVERSE RELATED_TO FROM 'p' WHERE PURCHASABLE",
            "TRAVERSE takes no WHERE",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product LIMIT 1 garbage",
            "expected the end of the shape",
        ),
        (
            "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = 1x",
            "can't start with a digit",
        ),
        (
            "DEFINE SHAPE 'name' () AS SELECT * FROM product",
            "names need no quotes",
        ),
        (
            "DEFINE SHAPE s () AS",
            "expected SELECT or TRAVERSE, found the end of the shape",
        ),
    ];
    for (text, expected) in cases {
        let shown = error(text);
        assert!(shown.contains(expected), "{text}\n{shown}");
    }
}

#[test]
fn columns_count_characters() {
    let text =
        "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = 'açaí' AND product.b = $x";
    let error = parse(text).unwrap_err();
    let column = error.position(text).column;
    assert_eq!(column, text.chars().position(|c| c == '$').unwrap() + 1);
}

#[test]
fn unsupported_sql_is_named_not_refused() {
    let cases: &[(&str, &[Construct])] = &[
        (
            "SELECT product.id FROM product JOIN brand ON brand.id = product.brand",
            &[Construct::Join],
        ),
        (
            "SELECT product.id FROM product LEFT OUTER JOIN brand ON brand.id = product.brand WHERE PURCHASABLE",
            &[Construct::Join],
        ),
        ("SELECT product.id FROM product, brand", &[Construct::Join]),
        (
            "SELECT * FROM product WHERE product.a = 1 OR product.b = 2",
            &[Construct::Or],
        ),
        (
            "SELECT * FROM product WHERE (product.a = 1 OR product.b = 2) AND PURCHASABLE",
            &[Construct::Or],
        ),
        (
            "SELECT * FROM product WHERE NOT PURCHASABLE",
            &[Construct::Not],
        ),
        (
            "SELECT * FROM product WHERE product.a NOT IN (1, 2)",
            &[Construct::Not],
        ),
        (
            "SELECT COUNT(product.id) FROM product GROUP BY product.brand HAVING COUNT(product.id) > 3",
            &[
                Construct::Function("COUNT".into()),
                Construct::GroupBy,
                Construct::Having,
            ],
        ),
        (
            "SELECT * FROM product WHERE product.id IN (SELECT x.id FROM x)",
            &[Construct::Subquery],
        ),
        (
            "SELECT * FROM product WHERE EXISTS (SELECT 1 FROM x)",
            &[Construct::Subquery],
        ),
        (
            "SELECT DISTINCT product.brand FROM product",
            &[Construct::Distinct],
        ),
        (
            "SELECT * FROM product LIMIT 3 UNION SELECT * FROM product",
            &[Construct::SetOperation("UNION".into())],
        ),
        (
            "SELECT * FROM product LIMIT 10 OFFSET 20",
            &[Construct::Offset],
        ),
        (
            "SELECT * FROM product WHERE product.price > 100",
            &[Construct::Comparison(">".into())],
        ),
        (
            "SELECT * FROM product WHERE product.a != product.b",
            &[Construct::Comparison("<>".into())],
        ),
        (
            "SELECT * FROM product WHERE product.title LIKE '%red%'",
            &[Construct::Like],
        ),
        (
            "SELECT * FROM product WHERE product.a IS NOT NULL",
            &[Construct::IsNull],
        ),
        (
            "SELECT product.price * 2 FROM product",
            &[Construct::Arithmetic],
        ),
        (
            "SELECT product.title AS name FROM product",
            &[Construct::Alias],
        ),
        (
            "SELECT * FROM product WHERE LOWER(product.title) = 'x'",
            &[Construct::Function("LOWER".into())],
        ),
        (
            "SELECT * FROM product ORDER BY RANDOM() LIMIT 3",
            &[Construct::Function("RANDOM".into())],
        ),
    ];
    for (body, expected) in cases {
        let text = format!("DEFINE SHAPE s () AS {body}");
        assert_eq!(constructs(&text), *expected, "{text}");
    }
    // The text kept is the construct as written.
    let shape = parse("DEFINE SHAPE s () AS SELECT * FROM product JOIN brand ON brand.id = product.brand WHERE PURCHASABLE").unwrap();
    assert_eq!(
        shape.unsupported()[0].text,
        "JOIN brand ON brand.id = product.brand"
    );
}

#[test]
fn limits_bound_the_work() {
    let long = format!(
        "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.a = '{}'",
        "x".repeat(crate::MAX_LEN)
    );
    assert!(error(&long).contains("at most"));

    let deep = format!(
        "DEFINE SHAPE s () AS SELECT * FROM product WHERE {}PURCHASABLE{}",
        "(".repeat(crate::MAX_DEPTH + 1),
        ")".repeat(crate::MAX_DEPTH + 1)
    );
    assert!(error(&deep).contains("nested more than"));

    // Deep parentheses inside skipped SQL cost no stack.
    let skipped = format!(
        "DEFINE SHAPE s () AS SELECT * FROM product WHERE EXISTS {}{}",
        "(".repeat(5_000),
        ")".repeat(5_000)
    );
    assert_eq!(constructs(&skipped), vec![Construct::Subquery]);
}

#[test]
fn printing_is_canonical() {
    let printed = parse(SALE_REDS).unwrap().to_string();
    assert_eq!(
        printed,
        "DEFINE SHAPE sale_reds (category, country, limit)
  DESCRIPTION 'Red wines on sale, cheapest first'
AS
  SELECT product.id, product.title, product.price
  FROM product
  WHERE product IN CATEGORY TREE $category
    AND product.colour = 'red'
    AND product.country = $country
  ORDER BY product.price['EUR']
  LIMIT $limit;"
    );
    assert_eq!(parse(&printed).unwrap(), parse(SALE_REDS).unwrap());
}

// ---- generated trees ----

const PARAMS: [&str; 4] = ["a", "b", "limit", "category"];

fn arb_name() -> impl Strategy<Value = Name> {
    prop_oneof![
        "[a-z_][a-z0-9_]{0,8}",
        Just("limit".to_owned()),
        Just("order".to_owned()),
        Just("RELATED_TO".to_owned()),
    ]
    .prop_filter("not a word the grammar reads at that place", |text| {
        ![
            "and",
            "or",
            "not",
            "in",
            "is",
            "as",
            "asc",
            "desc",
            "true",
            "false",
            "null",
            "between",
            "like",
            "ilike",
            "matches",
            "exists",
            "purchasable",
        ]
        .contains(&text.as_str())
            && !super::parser_clause_word(text)
    })
    .prop_map(|text| name(&text))
}

fn arb_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        proptest::sample::select(&PARAMS[..]).prop_map(param),
        ".{0,12}".prop_map(|text| Value::Str(text, Span::default())),
        ("-?[0-9]{1,6}(\\.[0-9]{1,3})?").prop_map(|n| Value::Number(n, Span::default())),
        any::<bool>().prop_map(|b| Value::Bool(b, Span::default())),
    ]
}

fn arb_path() -> impl Strategy<Value = Path> {
    (
        proptest::collection::vec(arb_name(), 1..3),
        proptest::option::of(arb_value()),
    )
        .prop_map(|(rest, key)| {
            let mut parts = vec![name("product")];
            parts.extend(rest);
            Path {
                parts,
                key,
                span: Span::default(),
            }
        })
}

fn arb_condition() -> impl Strategy<Value = Condition> {
    let entity = || Just(name("product"));
    prop_oneof![
        (entity(), any::<bool>(), arb_value()).prop_map(|(entity, tree, category)| {
            Condition::InCategory {
                entity,
                tree,
                category,
                span: Span::default(),
            }
        }),
        (entity(), arb_value()).prop_map(|(entity, text)| Condition::MatchesText {
            entity,
            text,
            span: Span::default()
        }),
        (entity(), arb_value()).prop_map(|(entity, filters)| Condition::Matches {
            entity,
            filters,
            span: Span::default()
        }),
        (arb_path(), arb_value()).prop_map(|(field, value)| Condition::Equals {
            field,
            value,
            span: Span::default()
        }),
        (
            arb_path(),
            prop_oneof![
                proptest::collection::vec(arb_value(), 1..4).prop_map(Values::List),
                proptest::sample::select(&PARAMS[..]).prop_map(|p| Values::Param(name(p))),
            ]
        )
            .prop_map(|(field, values)| Condition::In {
                field,
                values,
                span: Span::default()
            }),
        (arb_path(), arb_value(), arb_value()).prop_map(|(field, low, high)| Condition::Between {
            field,
            low,
            high,
            span: Span::default()
        }),
        Just(Condition::Purchasable(Span::default())),
    ]
}

fn arb_order() -> impl Strategy<Value = Vec<Order>> {
    proptest::collection::vec(
        (
            prop_oneof![
                arb_path().prop_map(Key::Field),
                prop_oneof![Just("rank"), Just("newest"), Just("relevance")]
                    .prop_map(|w| Key::Word(name(w))),
            ],
            any::<bool>(),
            any::<bool>(),
        )
            .prop_map(|(key, descending, explicit)| Order {
                key,
                descending,
                explicit: explicit || descending,
                span: Span::default(),
            }),
        0..3,
    )
}

fn arb_size() -> impl Strategy<Value = Option<Size>> {
    proptest::option::of(prop_oneof![
        arb_value().prop_map(Size::Limit),
        (arb_value(), arb_value()).prop_map(|(page, size)| Size::Page { page, size }),
    ])
}

fn arb_shape() -> impl Strategy<Value = Shape> {
    let select = (
        prop_oneof![
            Just(Fields::All(Span::default())),
            proptest::collection::vec(arb_path(), 1..4).prop_map(Fields::List),
        ],
        arb_name(),
        proptest::collection::vec(arb_condition(), 0..5),
        arb_order(),
        arb_size(),
    )
        .prop_map(|(fields, from, conditions, order, size)| {
            Body::Select(Select {
                fields,
                from,
                conditions,
                order,
                size,
                unsupported: vec![],
            })
        });
    let traverse =
        (arb_name(), arb_value(), arb_order(), arb_size()).prop_map(|(edge, from, order, size)| {
            Body::Traverse(Traverse {
                edge,
                from,
                order,
                size,
                unsupported: vec![],
            })
        });
    (
        arb_name(),
        proptest::option::of(".{0,20}"),
        prop_oneof![select, traverse],
    )
        .prop_map(|(shape_name, description, body)| Shape {
            name: shape_name,
            params: PARAMS.iter().map(|p| name(p)).collect(),
            description,
            body,
            span: Span::default(),
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn printed_trees_parse_back(shape in arb_shape()) {
        let printed = shape.to_string();
        let parsed = parse(&printed).map_err(|error| TestCaseError::fail(error.render(&printed)))?;
        prop_assert_eq!(parsed, shape);
    }

    #[test]
    fn any_text_parses_or_fails_without_panicking(text in ".{0,200}") {
        let _ = parse(&text);
    }

    #[test]
    fn token_soup_parses_or_fails_without_panicking(
        words in proptest::collection::vec(prop_oneof![
            Just("DEFINE SHAPE s (a, b) AS"), Just("SELECT"), Just("TRAVERSE"), Just("FROM"),
            Just("product"), Just("WHERE"), Just("AND"), Just("OR"), Just("NOT"), Just("IN"),
            Just("CATEGORY"), Just("TREE"), Just("MATCHES"), Just("TEXT"), Just("BETWEEN"),
            Just("ORDER BY"), Just("LIMIT"), Just("PAGE"), Just("SIZE"), Just("JOIN"),
            Just("GROUP BY"), Just("COUNT"), Just("("), Just(")"), Just("["), Just("]"),
            Just(","), Just("."), Just("="), Just("<"), Just("*"), Just("-"), Just("$a"),
            Just("$zz"), Just("'x'"), Just("12"), Just("product.price"), Just(";"),
            Just("AS"), Just("IS"), Just("NULL"), Just("EXISTS"), Just("UNION"), Just("DESC"),
        ], 0..40)
    ) {
        let text = words.join(" ");
        let _ = parse(&text);
        // And the same with the header first, so the body is reached.
        let _ = parse(&format!("DEFINE SHAPE s (a, b) AS {text}"));
    }
}
