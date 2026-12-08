//! What the language refuses of SQL, and why: one message per construct
//! the parser recognizes but the engine cannot keep fresh
//! (`docs/design.md` §7, *Managing the SQL-familiarity risk*). Each names
//! the construct, says why its dependency set is unbounded or untraceable,
//! and points at what to write instead. `docs/shapes.md` lists them.

use define::{Construct, Unsupported};

use super::Problem;

/// The refusal of one unsupported construct.
pub(super) fn refuse(unsupported: &Unsupported) -> Problem {
    let span = unsupported.span;
    match &unsupported.what {
        Construct::Join => Problem::new("shapes can't join entities", span)
            .why(
                "A join's answer depends on rows of both sides: a write to either could \
                 change any answer, so no write can be traced to the answers it changes.",
            )
            .instead(
                "keep what you need from the other entity as an attribute of the product, \
                 and filter on it: product.brand = $brand.",
            ),
        Construct::Or => Problem::new("shapes can't combine conditions with OR", span)
            .why(
                "Each condition narrows by one index; OR merges what different indexes \
                 find, and the answer comes to depend on every branch.",
            )
            .instead(
                "for several values of one attribute, use IN: product.colour IN ('red', \
                 'rosé'). For different conditions, register a shape for each.",
            ),
        Construct::Not => Problem::new("shapes can't negate a condition", span)
            .why(
                "NOT matches everything except a set, so the answer depends on every \
                 product in scope.",
            )
            .instead("name the values you want: product.colour IN ('red', 'white')."),
        Construct::GroupBy | Construct::Having => aggregate(span),
        Construct::Function(name) if is_aggregate(name) => aggregate(span),
        Construct::Function(name) => Problem::new(format!("shapes can't call {name}(…)"), span)
            .why(
                "A function's result is in no index, so every product in scope would be \
                 read to compute it, on every write.",
            )
            .instead(
                "store the value already computed as an attribute, and use it. Text \
                 matching ignores case and accents already: product MATCHES TEXT $words.",
            ),
        Construct::Subquery => Problem::new("shapes can't nest a query in another", span)
            .why(
                "The outer answer would depend on whatever the inner query reads, which \
                 has no bound.",
            )
            .instead(
                "register the inner query as a shape of its own, and pass what it answers \
                 as a parameter of this one.",
            ),
        Construct::Distinct => Problem::new("shapes need no DISTINCT", span)
            .why("Each row of an answer is already one product, never twice.")
            .instead("leave DISTINCT out."),
        Construct::SetOperation(word) => {
            Problem::new(format!("shapes can't combine queries with {word}"), span)
                .why("Each query's answer is kept and dropped on its own terms.")
                .instead("register each part as a shape, and call both.")
        }
        Construct::Offset => Problem::new("shapes don't skip rows with OFFSET", span)
            .why(
                "Any offset can be asked for, so the answers to keep would have no bound; \
                 pages of a fixed size have one.",
            )
            .instead("PAGE $page SIZE 24."),
        Construct::Comparison(op) => Problem::new(format!("shapes don't compare with {op}"), span)
            .why("Ranges are read from the index with both ends known.")
            .instead("BETWEEN with both ends: product.weight BETWEEN $min AND $max."),
        Construct::Like => Problem::new("shapes don't match patterns with LIKE", span)
            .why("A pattern is in no index, so every product would be read to test it.")
            .instead(
                "product MATCHES TEXT $words: whole words and the start of the last one, \
                 in the product's title, description and text attributes.",
            ),
        Construct::IsNull => Problem::new("shapes have no NULL", span)
            .why("A product without an attribute simply doesn't pass a condition on it.")
            .instead("leave the condition out."),
        Construct::Arithmetic => Problem::new("shapes can't compute values", span)
            .why("A computed value is in no index, so every product would be read for it.")
            .instead("store the computed value as an attribute, and use it."),
        Construct::Alias => Problem::new("shapes can't rename fields", span)
            .why("Each column is named after its field, for typed clients to rely on.")
            .instead("leave AS out, and name it as you like in your client."),
    }
}

fn is_aggregate(name: &str) -> bool {
    ["COUNT", "SUM", "AVG", "MIN", "MAX"].contains(&name)
}

fn aggregate(span: define::Span) -> Problem {
    Problem::new("shapes can't aggregate", span)
        .why(
            "A count or a total depends on every product it covers, and on every write \
             to any of them.",
        )
        .instead(
            "for counts of each value in a category, call the built-in facet_counts. \
             Keep a total you need, such as sales, as an attribute your system updates.",
        )
}
