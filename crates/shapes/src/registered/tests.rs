use std::collections::BTreeSet;

use catalog::{AttributeDef, AttributeKind};

use super::check::scaled_for_tests as scaled;
use super::*;
use crate::Error;

/// A wine shop's schema.
fn schema(name: &str) -> catalog::Result<Option<AttributeDef>> {
    let def = |kind, values: &[&str]| AttributeDef {
        name: name.to_owned(),
        kind,
        values: values.iter().map(|v| (*v).to_owned()).collect(),
    };
    Ok(match name {
        "colour" => Some(def(AttributeKind::Enum, &["red", "white", "rosé"])),
        "country" => Some(def(AttributeKind::Enum, &["PT", "FR"])),
        "vintage" => Some(def(AttributeKind::Integer { scale: 0 }, &[])),
        "volume" => Some(def(AttributeKind::Integer { scale: 2 }, &[])),
        "organic" => Some(def(AttributeKind::Bool, &[])),
        "closures" => Some(def(AttributeKind::EnumSet, &["cork", "screw"])),
        "notes" => Some(def(AttributeKind::Text, &[])),
        _ => None,
    })
}

fn ok(text: &str) -> Definition {
    match check(text, &schema) {
        Ok(definition) => definition,
        Err(Error::Refused(refused)) => panic!("{}", refused.render(text)),
        Err(error) => panic!("{error}"),
    }
}

fn refused(text: &str) -> Vec<Problem> {
    match check(text, &schema) {
        Ok(definition) => panic!("accepted: {definition:?}"),
        Err(Error::Refused(refused)) => refused.problems,
        Err(error) => panic!("{error}"),
    }
}

/// The one problem of a body, shown.
fn problem(body: &str) -> String {
    let text = format!("DEFINE SHAPE s (p, q, n) AS {body}");
    let problems = refused(&text);
    problems
        .iter()
        .map(|p| p.render(&text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_search_shape_becomes_an_index_plan() {
    let definition = ok("
        DEFINE SHAPE sale_reds (category, country, limit)
          DESCRIPTION 'Red wines on sale, cheapest first'
        AS
          SELECT product.id, product.title, product.price, product.vintage
          FROM product
          WHERE product IN CATEGORY TREE $category
            AND product.colour = 'red'
            AND product.country = $country
            AND PURCHASABLE
          ORDER BY product.price['EUR']
          LIMIT $limit;");
    assert_eq!(definition.name, "sale_reds");
    assert_eq!(
        definition.description.as_deref(),
        Some("Red wines on sale, cheapest first")
    );
    assert_eq!(
        definition.params,
        vec![
            Param {
                name: "category".into(),
                kind: ParamKind::Text
            },
            Param {
                name: "country".into(),
                kind: ParamKind::Text
            },
            Param {
                name: "limit".into(),
                kind: ParamKind::Integer
            },
        ]
    );
    let names: Vec<_> = definition.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "title", "price", "vintage"]);
    assert_eq!(
        definition.plan,
        Plan::Index {
            text: None,
            category: Some(Arg::Param(0)),
            filters: Filters {
                fixed: vec![
                    Filter::Values {
                        attribute: "colour".into(),
                        values: Values::List(vec![Arg::Text("red".into())])
                    },
                    Filter::Values {
                        attribute: "country".into(),
                        values: Values::List(vec![Arg::Param(1)])
                    },
                ],
                param: None,
                purchasable: true,
            },
            sort: Sort::Price {
                currency: Arg::Text("EUR".into()),
                descending: false
            },
            size: Size::Limit(Arg::Param(2)),
        }
    );
    assert!(!definition.kept());
    assert_eq!(
        definition.attributes,
        BTreeSet::from([
            "colour".to_owned(),
            "country".to_owned(),
            "vintage".to_owned()
        ])
    );
    assert!(
        definition
            .text
            .starts_with("DEFINE SHAPE sale_reds (category, country, limit)\n")
    );
}

#[test]
fn a_category_listing_is_kept() {
    let definition = ok("
        DEFINE SHAPE listing (category, page, filters) AS
          SELECT * FROM product
          WHERE product IN CATEGORY $category AND product MATCHES $filters
            AND product.volume BETWEEN 0.75 AND 1.5
            AND product.closures IN ('cork')
            AND product.organic = TRUE
          ORDER BY rank
          PAGE $page SIZE 24");
    assert!(definition.kept());
    assert_eq!(definition.columns.len(), 4, "a card");
    let Plan::Category {
        category,
        filters,
        size,
    } = &definition.plan
    else {
        panic!("{:?}", definition.plan)
    };
    assert_eq!(*category, Arg::Param(0));
    assert_eq!(filters.param, Some(2));
    assert_eq!(
        filters.fixed[0],
        Filter::Integer {
            attribute: "volume".into(),
            min: Arg::Integer(75),
            max: Arg::Integer(150)
        }
    );
    assert_eq!(
        filters.fixed[2],
        Filter::Values {
            attribute: "organic".into(),
            values: Values::List(vec![Arg::Bool(true)])
        }
    );
    assert_eq!(
        *size,
        Size::Page {
            page: Arg::Param(1),
            size: Arg::Integer(24)
        }
    );
    assert_eq!(definition.params[2].kind, ParamKind::Filters);
}

#[test]
fn one_product_and_a_related_block() {
    let one = ok(
        "DEFINE SHAPE wine (id) AS SELECT product.title, product.notes FROM product WHERE product.id = $id",
    );
    assert_eq!(one.plan, Plan::Product { id: Arg::Param(0) });
    assert!(one.kept());
    assert!(!one.columns[1].field.on_card());

    let related =
        ok("DEFINE SHAPE also (product, limit) AS TRAVERSE RELATED_TO FROM $product LIMIT $limit");
    assert_eq!(
        related.plan,
        Plan::Related {
            product: Arg::Param(0),
            size: Size::Limit(Arg::Param(1))
        }
    );
    assert_eq!(related.columns.len(), 4);
}

#[test]
fn text_search_orders_by_relevance() {
    let definition = ok("
        DEFINE SHAPE find (words, colours, from) AS
          SELECT * FROM product
          WHERE product MATCHES TEXT $words AND product.colour IN $colours
          PAGE $from SIZE 10");
    let Plan::Index {
        text,
        sort,
        filters,
        ..
    } = &definition.plan
    else {
        panic!()
    };
    assert_eq!(*text, Some(Arg::Param(0)));
    assert_eq!(*sort, Sort::Relevance);
    assert_eq!(
        filters.fixed[0],
        Filter::Values {
            attribute: "colour".into(),
            values: Values::Param(1)
        }
    );
    assert_eq!(definition.params[1].kind, ParamKind::TextList);
}

#[test]
fn every_unsupported_construct_is_refused_with_why_and_instead() {
    let cases = [
        (
            "SELECT * FROM product JOIN brand ON brand.id = product.brand LIMIT 3",
            "shapes can't join entities",
        ),
        (
            "SELECT * FROM product WHERE product.colour = 'red' OR product.colour = 'white' LIMIT 3",
            "with OR",
        ),
        (
            "SELECT * FROM product WHERE NOT PURCHASABLE LIMIT 3",
            "can't negate",
        ),
        (
            "SELECT COUNT(product.id) FROM product LIMIT 3",
            "can't aggregate",
        ),
        (
            "SELECT * FROM product GROUP BY product.colour LIMIT 3",
            "can't aggregate",
        ),
        (
            "SELECT * FROM product WHERE LOWER(product.title) = 'x' LIMIT 3",
            "can't call LOWER(…)",
        ),
        (
            "SELECT * FROM product WHERE product.id IN (SELECT x FROM y) LIMIT 3",
            "can't nest a query",
        ),
        (
            "SELECT DISTINCT product.colour FROM product LIMIT 3",
            "need no DISTINCT",
        ),
        (
            "SELECT * FROM product LIMIT 3 UNION SELECT * FROM product",
            "with UNION",
        ),
        ("SELECT * FROM product LIMIT 3 OFFSET 10", "OFFSET"),
        (
            "SELECT * FROM product WHERE product.vintage > 2000 LIMIT 3",
            "compare with >",
        ),
        (
            "SELECT * FROM product WHERE product.title LIKE '%x%' LIMIT 3",
            "LIKE",
        ),
        (
            "SELECT * FROM product WHERE product.colour IS NULL LIMIT 3",
            "no NULL",
        ),
        (
            "SELECT product.vintage + 1 FROM product LIMIT 3",
            "can't compute",
        ),
        (
            "SELECT product.title AS name FROM product LIMIT 3",
            "can't rename",
        ),
    ];
    let docs = include_str!("../../../../docs/shapes.md");
    for (body, expected) in cases {
        let text = format!("DEFINE SHAPE s () AS {body}");
        let problems = refused(&text);
        let problem = problems
            .iter()
            .find(|p| p.message.contains(expected))
            .unwrap_or_else(|| panic!("{body}: {problems:?}"));
        assert!(
            problem.why.is_some() && problem.instead.is_some(),
            "{problem:?}"
        );
        assert!(
            docs.contains(&problem.message),
            "docs/shapes.md lacks {:?}",
            problem.message
        );
        // The span points at the construct.
        let shown = &text[problem.span.start..problem.span.end];
        assert!(!shown.is_empty() && body.contains(shown), "{shown:?}");
    }
}

#[test]
fn what_the_engine_cannot_do_is_refused_with_an_alternative() {
    let cases = [
        (
            "SELECT * FROM category LIMIT 3",
            "shapes read products, not category",
        ),
        (
            "SELECT * FROM product WHERE product IN CATEGORY $p ORDER BY product.price['EUR'] LIMIT 3",
            "listed in rank order",
        ),
        (
            "SELECT * FROM product ORDER BY product.vintage LIMIT 3",
            "don't order by vintage",
        ),
        (
            "SELECT * FROM product ORDER BY product.price LIMIT 3",
            "ordered in a currency",
        ),
        (
            "SELECT * FROM product ORDER BY rank LIMIT 3",
            "rank is a category's order",
        ),
        (
            "SELECT * FROM product ORDER BY relevance LIMIT 3",
            "relevance needs words",
        ),
        (
            "SELECT * FROM product ORDER BY newest, rank LIMIT 3",
            "one ORDER BY key",
        ),
        ("SELECT * FROM product", "must be bounded"),
        ("SELECT * FROM product LIMIT 500", "1 to 100 rows"),
        (
            "SELECT product.media FROM product LIMIT 3",
            "no field or attribute media",
        ),
        (
            "SELECT * FROM product WHERE product.notes = 'x' LIMIT 3",
            "is a text attribute",
        ),
        (
            "SELECT * FROM product WHERE product.colour = 'blue' LIMIT 3",
            "'blue' is not a value of colour",
        ),
        (
            "SELECT * FROM product WHERE product.vintage IN (2019, 2020) LIMIT 3",
            "give it a range",
        ),
        (
            "SELECT * FROM product WHERE product.colour BETWEEN 'a' AND 'b' LIMIT 3",
            "has values, not a range",
        ),
        (
            "SELECT * FROM product WHERE product.price BETWEEN 1 AND 2 LIMIT 3",
            "a price is in a currency",
        ),
        (
            "SELECT * FROM product WHERE product.price['EUR'] BETWEEN 1.5 AND 2 LIMIT 3",
            "whole minor units",
        ),
        (
            "SELECT * FROM product WHERE product.price['euro'] BETWEEN 1 AND 2 LIMIT 3",
            "not a currency code",
        ),
        (
            "SELECT * FROM product WHERE product.title = 'x' LIMIT 3",
            "matched as text",
        ),
        (
            "SELECT * FROM product WHERE product.volume = 0.755 LIMIT 3",
            "at most 2 decimals",
        ),
        (
            "SELECT * FROM product WHERE product.colour = 'red' AND product.colour = 'white' LIMIT 3",
            "has a condition already",
        ),
        (
            "SELECT * FROM product WHERE product IN CATEGORY $p AND product MATCHES TEXT $q LIMIT 3",
            "subcategories",
        ),
        (
            "SELECT * FROM product WHERE product.id = $p AND PURCHASABLE",
            "with no other condition",
        ),
        (
            "SELECT * FROM product WHERE product.id = $p LIMIT 3",
            "needs no LIMIT",
        ),
        (
            "TRAVERSE BOUGHT_WITH FROM $p LIMIT 3",
            "no BOUGHT_WITH edge",
        ),
        (
            "TRAVERSE RELATED_TO FROM $p ORDER BY newest LIMIT 3",
            "merchant's order",
        ),
        (
            "SELECT * FROM product WHERE product MATCHES 'x' LIMIT 3",
            "as a $parameter",
        ),
        (
            "SELECT product.title, product.title FROM product LIMIT 3",
            "selected twice",
        ),
        (
            "SELECT brand.name FROM product LIMIT 3",
            "unknown entity brand",
        ),
    ];
    for (body, expected) in cases {
        // Every declared parameter used, so only the case's problem shows.
        let text = format!("DEFINE SHAPE s () AS {body}").replace(
            "()",
            if body.contains("$p") && body.contains("$q") {
                "(p, q)"
            } else if body.contains("$p") {
                "(p)"
            } else {
                "()"
            },
        );
        let problems = refused(&text);
        assert!(
            problems
                .iter()
                .any(|p| p.message.contains(expected) && p.instead.is_some()),
            "{body}\n{}",
            problems
                .iter()
                .map(|p| p.render(&text))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[test]
fn parameters_have_one_type_and_are_used() {
    let shown = problem("SELECT * FROM product WHERE product.colour = $p LIMIT $p");
    assert!(
        shown.contains("$p is used as integer here, and as text before"),
        "{shown}"
    );
    assert!(shown.contains("parameter q is never used"), "{shown}");
    assert!(shown.contains("parameter n is never used"), "{shown}");
}

#[test]
fn every_problem_is_reported_in_text_order() {
    let text = "DEFINE SHAPE get_product () AS
      SELECT product.media FROM product
      WHERE product.colour = 'blue' OR PURCHASABLE
      ORDER BY product.vintage";
    let problems = refused(text);
    let messages: Vec<_> = problems.iter().map(|p| p.message.as_str()).collect();
    assert_eq!(problems.len(), 6, "{messages:?}");
    assert!(messages[0].contains("built-in"));
    assert!(messages[1].contains("media"));
    assert!(messages[2].contains("'blue'"));
    assert!(messages[3].contains("OR"));
    assert!(messages[4].contains("vintage"));
    assert!(messages[5].contains("bounded"));
    let starts: Vec<_> = problems.iter().map(|p| p.span.start).collect();
    assert!(starts.windows(2).all(|w| w[0] <= w[1]));
}

#[test]
fn a_parse_error_is_one_problem() {
    let problems = refused("DEFINE SHAPE s () AS SELECT FROM product");
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].message.contains("expected a field"),
        "{problems:?}"
    );
}

#[test]
fn rendering_shows_why_and_instead() {
    let text = "DEFINE SHAPE s () AS SELECT * FROM product WHERE product.title LIKE '%x%' LIMIT 3";
    let shown = refused(text)[0].render(text);
    assert!(
        shown.starts_with("error: shapes don't match patterns with LIKE"),
        "{shown}"
    );
    assert!(
        shown.contains("| product.title LIKE") || shown.contains("^^^^^^^^^^^^^^^^^^^^^^^^\n"),
        "{shown}"
    );
    assert!(
        shown.contains("\n  Instead: product MATCHES TEXT $words"),
        "{shown}"
    );
}

#[test]
fn decimals_scale_exactly() {
    assert_eq!(scaled("1.5", 2), Some(150));
    assert_eq!(scaled("0.75", 2), Some(75));
    assert_eq!(scaled("12", 0), Some(12));
    assert_eq!(scaled("-3.1", 1), Some(-31));
    assert_eq!(scaled("1.234", 2), None);
    assert_eq!(scaled("99999999999999999999", 0), None);
    assert_eq!(scaled("9223372036854775807", 1), None);
}

#[test]
fn the_schema_failing_is_not_a_refusal() {
    let failing = |_: &str| -> catalog::Result<Option<AttributeDef>> {
        Err(catalog::Error::Invalid("the schema is unreadable".into()))
    };
    let result = check(
        "DEFINE SHAPE s () AS SELECT product.x FROM product LIMIT 3",
        &failing,
    );
    assert!(matches!(result, Err(Error::Catalog(_))), "{result:?}");
}
