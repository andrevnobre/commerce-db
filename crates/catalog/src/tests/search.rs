//! Search, case by case and against a brute force over the products as
//! read, which matches words against analyzed text without the index.

use std::collections::BTreeSet;

use proptest::prelude::*;
use storage::MemoryStorage;

use super::*;

fn search(catalog: &Catalog<MemoryStorage>, t: TenantId, query: &SearchQuery) -> SearchResult {
    catalog.read(t).unwrap().search(query).unwrap().unwrap()
}

fn query(text: &str, sort: Sort) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        category: None,
        filters: vec![],
        facets: vec![],
        only_purchasable: false,
        sort,
        page: 0,
        size: 10,
    }
}

fn titled(id: &str, title: &str, description: &str, sizes: &[&str]) -> ProductInput {
    let mut input = tshirt(id, sizes);
    input.title = title.into();
    input.description = description.into();
    input
}

#[test]
fn every_word_must_match_and_the_title_scores_highest() {
    let (catalog, t) = fixture();
    catalog
        .put_product(t, &titled("p1", "Camiseta Azul", "", &["P"]))
        .unwrap();
    catalog
        .put_product(
            t,
            &titled("p2", "Caneca", "combina com camiseta azul", &["P"]),
        )
        .unwrap();
    catalog
        .put_product(t, &titled("p3", "Camiseta Verde", "", &["P"]))
        .unwrap();

    let found = search(&catalog, t, &query("camiseta azul ", Sort::Relevance));
    assert_eq!(found.total, 2, "p3 is not blue");
    assert_eq!(found.products, ["p1", "p2"], "title above description");

    // The word being typed matches what it starts.
    let typing = search(&catalog, t, &query("camiseta ver", Sort::Relevance));
    assert_eq!(typing.products, ["p3"]);
    assert!(!typing.truncated);
}

#[test]
fn a_score_adds_up_every_word() {
    let (catalog, t) = fixture();
    // Both have "camiseta" in the title. Only p1 also has "azul" there; p2,
    // newer, has it in the description: 4 + 4 against 4 + 1.
    catalog
        .put_product(t, &titled("p1", "Camiseta Azul", "", &["P"]))
        .unwrap();
    catalog
        .put_product(t, &titled("p2", "Camiseta", "azul", &["P"]))
        .unwrap();
    let found = search(&catalog, t, &query("camiseta azul ", Sort::Relevance));
    assert_eq!(found.products, ["p1", "p2"]);
}

#[test]
fn value_names_and_skus_are_searchable() {
    let (catalog, t) = fixture();
    let mut p1 = titled("p1", "Camiseta", "", &["P", "G"]);
    p1.variants[1].attributes.insert(
        "material".into(),
        AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
    );
    catalog.put_product(t, &p1).unwrap();
    catalog
        .put_product(t, &titled("p2", "Camiseta", "", &["P"]))
        .unwrap();

    assert_eq!(
        search(&catalog, t, &query("polyester ", Sort::Newest)).products,
        ["p1"]
    );
    // Every word on the same variant: p1's G is polyester, its P is not.
    let both = query("polyester p1 g ", Sort::Newest);
    assert_eq!(search(&catalog, t, &both).products, ["p1"]);
    let crossed = query("polyester p1 p ", Sort::Newest);
    assert!(search(&catalog, t, &crossed).products.is_empty());
}

#[test]
fn no_text_lists_the_scope_and_drafts_never_show() {
    let (catalog, t) = fixture();
    for id in ["p1", "p2", "p3"] {
        catalog
            .put_product(t, &titled(id, "Item", "", &["P"]))
            .unwrap();
    }
    let mut draft = titled("p4", "Item", "", &["P"]);
    draft.status = Status::Draft;
    catalog.put_product(t, &draft).unwrap();
    let found = search(&catalog, t, &query("", Sort::Relevance));
    assert_eq!(found.total, 3);
    assert_eq!(found.products, ["p3", "p2", "p1"], "newest first");

    // A one-letter prefix is ignored: still everything.
    assert_eq!(search(&catalog, t, &query("i", Sort::Newest)).total, 3);
}

#[test]
fn price_orders_use_the_matching_variants() {
    let (catalog, t) = fixture();
    // p1: P 30.00, G 90.00. p2: P 50.00. p3: unpriced.
    let mut p1 = titled("p1", "Camiseta", "", &["P", "G"]);
    p1.variants[0].price = Some(brl(3000));
    p1.variants[1].price = Some(brl(9000));
    catalog.put_product(t, &p1).unwrap();
    let mut p2 = titled("p2", "Camiseta", "", &["P"]);
    p2.variants[0].price = Some(brl(5000));
    catalog.put_product(t, &p2).unwrap();
    let mut p3 = titled("p3", "Camiseta", "", &["P"]);
    p3.variants[0].price = None;
    catalog.put_product(t, &p3).unwrap();

    let brl_sort = |highest| {
        let currency = "BRL".to_owned();
        if highest {
            Sort::PriceHighest { currency }
        } else {
            Sort::PriceLowest { currency }
        }
    };
    assert_eq!(
        search(&catalog, t, &query("", brl_sort(false))).products,
        ["p1", "p2", "p3"]
    );
    assert_eq!(
        search(&catalog, t, &query("", brl_sort(true))).products,
        ["p1", "p2", "p3"],
        "p1's G at 90.00 is the highest"
    );
    // Only P variants match: p1 is 30.00 now in both directions.
    let mut only_p = query("", brl_sort(true));
    only_p.filters = vec![Filter::Values {
        attribute: "size".into(),
        values: vec!["P".into()],
    }];
    assert_eq!(search(&catalog, t, &only_p).products, ["p2", "p1", "p3"]);
}

#[test]
fn pages_are_stable_and_category_rank_follows_the_merchant() {
    let (catalog, t) = fixture();
    for (n, rank) in [(1, 30), (2, 10), (3, 20)] {
        let id = format!("p{n}");
        catalog
            .put_product(t, &titled(&id, "Camiseta", "", &["P"]))
            .unwrap();
        catalog.link_category(t, &id, "camisetas", rank).unwrap();
    }
    // In a subcategory only: after the direct members.
    category(&catalog, t, "regatas", Some("camisetas"), 5);
    catalog
        .put_product(t, &titled("p4", "Camiseta", "", &["P"]))
        .unwrap();
    catalog.link_category(t, "p4", "regatas", 1).unwrap();

    let mut ranked = query("camiseta ", Sort::CategoryRank);
    ranked.category = Some("camisetas".into());
    assert_eq!(
        search(&catalog, t, &ranked).products,
        ["p2", "p3", "p1", "p4"]
    );

    // Pages of two cover the four in order, with no repeat.
    let mut pages = Vec::new();
    for page in 0..3 {
        let mut paged = ranked.clone();
        paged.page = page;
        paged.size = 2;
        pages.extend(search(&catalog, t, &paged).products);
    }
    assert_eq!(pages, ["p2", "p3", "p1", "p4"]);
}

#[test]
fn bad_searches_are_refused_and_a_missing_category_is_none() {
    let (catalog, t) = fixture();
    let reader = catalog.read(t).unwrap();
    let mut missing = query("", Sort::Newest);
    missing.category = Some("nowhere".into());
    assert_eq!(reader.search(&missing).unwrap(), None);

    let refused = |query: SearchQuery| is_invalid(reader.search(&query));
    let mut zero = query("", Sort::Newest);
    zero.size = 0;
    assert!(refused(zero));
    let mut big = query("", Sort::Newest);
    big.size = MAX_SEARCH_PAGE + 1;
    assert!(refused(big));
    assert!(
        refused(query("", Sort::CategoryRank)),
        "rank without category"
    );
    let words: Vec<String> = (0..=MAX_SEARCH_WORDS).map(|n| format!("w{n}")).collect();
    let words = words.join(" ");
    assert!(refused(query(&words, Sort::Relevance)), "too many words");
    let bad_currency = Sort::PriceLowest {
        currency: "real".into(),
    };
    assert!(refused(query("", bad_currency)));
}

// ---- Against a brute force --------------------------------------------------

const WORDS: [&str; 10] = [
    "Camiseta",
    "camisetas",
    "Camisa",
    "Calça",
    "Algodão",
    "Orgânico",
    "Azul",
    "azuis",
    "Caneca",
    "Botões",
];
const LEAVES: [&str; 3] = ["camisetas", "masculino", "femininas"];
const CATEGORIES: [&str; 4] = ["roupas", "masculino", "camisetas", "femininas"];

fn phrase() -> impl Strategy<Value = String> {
    proptest::collection::vec(prop::sample::select(WORDS.to_vec()), 0..3)
        .prop_map(|words| words.join(" "))
}

#[derive(Debug, Clone)]
struct VariantSpec {
    price: Option<u64>,
    stock: i64,
    polyester: bool,
}

#[derive(Debug, Clone)]
struct ProductSpec {
    title: String,
    description: String,
    active: bool,
    categories: Vec<(usize, u64)>,
    variants: Vec<VariantSpec>,
}

fn product_spec() -> impl Strategy<Value = ProductSpec> {
    let variant = (
        proptest::option::weighted(0.8, prop::sample::select(vec![1000u64, 3000, 5000, 9000])),
        0..3i64,
        any::<bool>(),
    )
        .prop_map(|(price, stock, polyester)| VariantSpec {
            price,
            stock,
            polyester,
        });
    (
        phrase(),
        phrase(),
        prop::bool::weighted(0.85),
        proptest::collection::vec((0..LEAVES.len(), 0..3u64), 0..3),
        proptest::collection::vec(variant, 1..=3),
    )
        .prop_map(
            |(title, description, active, categories, variants)| ProductSpec {
                title,
                description,
                active,
                categories,
                variants,
            },
        )
}

fn sort() -> impl Strategy<Value = Sort> {
    prop_oneof![
        4 => Just(Sort::Relevance),
        1 => Just(Sort::Newest),
        1 => Just(Sort::PriceLowest { currency: "BRL".into() }),
        1 => Just(Sort::PriceHighest { currency: "BRL".into() }),
        1 => Just(Sort::CategoryRank),
    ]
}

fn search_query() -> impl Strategy<Value = SearchQuery> {
    let typed = proptest::option::of((prop::sample::select(WORDS.to_vec()), 1usize..6));
    let size_filter =
        proptest::option::of(proptest::sample::subsequence(vec!["P", "M", "G"], 1..=3));
    let price_filter = proptest::option::of((
        proptest::option::of(prop::sample::select(vec![1000u64, 3000, 5000])),
        proptest::option::of(prop::sample::select(vec![3000u64, 5000, 9000])),
    ));
    (
        (phrase(), typed),
        proptest::option::of(0..CATEGORIES.len()),
        size_filter,
        price_filter,
        any::<bool>(),
        sort(),
        (0..3u32, 1..5u32),
    )
        .prop_map(
            |((words, typed), category, sizes, price, only_purchasable, sort, (page, size))| {
                let text = match typed {
                    Some((word, cut)) => {
                        format!("{words} {}", word.chars().take(cut).collect::<String>())
                    }
                    None => format!("{words} "),
                };
                let mut filters = Vec::new();
                if let Some(sizes) = sizes {
                    filters.push(Filter::Values {
                        attribute: "size".into(),
                        values: sizes.into_iter().map(String::from).collect(),
                    });
                }
                if let Some((min, max)) = price {
                    filters.push(Filter::Price {
                        currency: "BRL".into(),
                        min,
                        max,
                    });
                }
                let category = category.map(|c| CATEGORIES[c].to_owned());
                let sort = match (&sort, &category) {
                    (Sort::CategoryRank, None) => Sort::Newest,
                    _ => sort,
                };
                SearchQuery {
                    text,
                    category,
                    filters,
                    facets: vec![Facet::Values {
                        attribute: "size".into(),
                    }],
                    only_purchasable,
                    sort,
                    page,
                    size,
                }
            },
        )
}

/// A variant as the brute force sees it.
struct Seen {
    /// Analyzed terms by field: 4 title, 1 description, 2 SKU, care and
    /// value names, with their weights.
    fields: Vec<(u64, BTreeSet<String>)>,
    size: String,
    price: Option<u64>,
    purchasable: bool,
}

fn seen(product: &Product, variant: &Variant) -> Seen {
    let terms = |text: &str| text::analyze(text).into_iter().collect::<BTreeSet<_>>();
    let mut attributes = product.attributes.clone();
    attributes.extend(variant.attributes.clone());
    let mut fields = vec![
        (4, terms(&product.title)),
        (1, terms(&product.description)),
        (2, terms(&variant.external_id)),
    ];
    let mut size = String::new();
    for value in attributes.values() {
        match value {
            AttributeValue::Text(text) => fields.push((2, terms(text))),
            AttributeValue::Enum(name) => {
                size = name.clone();
                fields.push((2, terms(name)));
            }
            AttributeValue::EnumSet(names) => {
                for name in names {
                    fields.push((2, terms(name)));
                }
            }
            _ => {}
        }
    }
    let price = variant
        .price
        .as_ref()
        .filter(|price| price.currency == "BRL")
        .map(|price| price.amount_minor);
    Seen {
        fields,
        size,
        price,
        purchasable: variant.available && variant.stock > 0 && variant.price.is_some(),
    }
}

/// Whether a term matches one word of the search.
type Word = Box<dyn Fn(&str) -> bool>;

/// The score of a variant for `words`, or `None` if a word does not match.
fn variant_score(variant: &Seen, words: &[Word]) -> Option<u64> {
    words
        .iter()
        .map(|matches| {
            variant
                .fields
                .iter()
                .filter(|(_, terms)| terms.iter().any(|term| matches(term)))
                .map(|(weight, _)| *weight)
                .max()
        })
        .sum()
}

fn passes(variant: &Seen, filter: &Filter) -> bool {
    match filter {
        Filter::Values { values, .. } => values.contains(&variant.size),
        Filter::Price { min, max, .. } => variant.price.is_some_and(|price| {
            min.is_none_or(|min| min <= price) && max.is_none_or(|max| price <= max)
        }),
        Filter::Integer { .. } => unreachable!("not generated"),
    }
}

fn brute_force(
    catalog: &Catalog<MemoryStorage>,
    t: TenantId,
    order: &[String],
    query: &SearchQuery,
) -> SearchResult {
    let reader = catalog.read(t).unwrap();
    let analyzed = text::analyze_query(&query.text);
    let mut words: Vec<Word> = Vec::new();
    for term in analyzed.terms.into_iter().collect::<BTreeSet<_>>() {
        words.push(Box::new(move |found: &str| found == term));
    }
    if let Some(prefix) = analyzed
        .prefix
        .filter(|p| p.chars().count() >= MIN_PREFIX_LEN)
    {
        words.push(Box::new(move |found: &str| found.starts_with(&prefix)));
    }
    let in_scope: Option<BTreeSet<String>> = query.category.as_ref().map(|category| {
        let mut members = BTreeSet::new();
        for c in reader.subtree(category).unwrap() {
            for m in reader
                .category_members(&c.external_id, None, 1000)
                .unwrap()
                .members
            {
                members.insert(m.product);
            }
        }
        members
    });

    // Per shown product in scope, by creation order: its variants as seen.
    let mut candidates: Vec<(usize, String, Vec<Seen>)> = Vec::new();
    for (n, id) in order.iter().enumerate() {
        if in_scope.as_ref().is_some_and(|scope| !scope.contains(id)) {
            continue;
        }
        let product = reader.product(id).unwrap().unwrap();
        if product.status != Status::Active {
            continue;
        }
        let variants = product
            .variants
            .iter()
            .map(|variant| seen(&product, variant))
            .filter(|variant| !query.only_purchasable || variant.purchasable)
            .collect();
        candidates.push((n, id.clone(), variants));
    }
    let matching = |variant: &Seen, except_size: bool| -> Option<u64> {
        let filters_pass = query
            .filters
            .iter()
            .filter(|filter| !(except_size && matches!(filter, Filter::Values { .. })))
            .all(|filter| passes(variant, filter));
        if filters_pass {
            variant_score(variant, &words)
        } else {
            None
        }
    };

    // Matched products: (creation order, id, best score, lowest and highest price).
    let mut matched = Vec::new();
    for (n, id, variants) in &candidates {
        let hits: Vec<&Seen> = variants
            .iter()
            .filter(|v| matching(v, false).is_some())
            .collect();
        if hits.is_empty() {
            continue;
        }
        let score = hits
            .iter()
            .filter_map(|v| matching(v, false))
            .max()
            .unwrap();
        let low = hits.iter().filter_map(|v| v.price).min();
        let high = hits.iter().filter_map(|v| v.price).max();
        matched.push((*n, id.clone(), score, low, high));
    }
    let newest = |a: &usize, b: &usize| b.cmp(a);
    match &query.sort {
        Sort::Relevance if !words.is_empty() => {
            matched.sort_by(|a, b| b.2.cmp(&a.2).then(newest(&a.0, &b.0)));
        }
        Sort::Relevance | Sort::Newest => matched.sort_by(|a, b| newest(&a.0, &b.0)),
        Sort::PriceLowest { .. } => matched.sort_by(|a, b| match (a.3, b.3) {
            (Some(x), Some(y)) => x.cmp(&y).then(newest(&a.0, &b.0)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => newest(&a.0, &b.0),
        }),
        Sort::PriceHighest { .. } => matched.sort_by(|a, b| match (a.4, b.4) {
            (Some(x), Some(y)) => y.cmp(&x).then(newest(&a.0, &b.0)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => newest(&a.0, &b.0),
        }),
        Sort::CategoryRank => {
            let category = query.category.as_ref().unwrap();
            let members: Vec<String> = reader
                .category_members(category, None, 1000)
                .unwrap()
                .members
                .into_iter()
                .map(|m| m.product)
                .collect();
            let position = |id: &String| members.iter().position(|m| m == id);
            matched.sort_by(|a, b| match (position(&a.1), position(&b.1)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => newest(&a.0, &b.0),
            });
        }
    }
    let first = (query.page * query.size) as usize;
    let products = matched
        .iter()
        .skip(first)
        .take(query.size as usize)
        .map(|m| m.1.clone())
        .collect();

    // The size facet: every filter but size's, text always applied.
    let ticked: Vec<String> = query
        .filters
        .iter()
        .filter_map(|filter| match filter {
            Filter::Values { values, .. } => Some(values.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let mut sizes = Vec::new();
    for name in reader.attribute("size").unwrap().unwrap().values {
        let products = candidates
            .iter()
            .filter(|(_, _, variants)| {
                variants
                    .iter()
                    .any(|v| v.size == name && matching(v, true).is_some())
            })
            .count() as u64;
        if products > 0 || ticked.contains(&name) {
            sizes.push(FacetCount {
                value: FacetValue::Value(name),
                products,
            });
        }
    }
    SearchResult {
        total: matched.len() as u64,
        products,
        facets: vec![sizes],
        truncated: false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn search_agrees_with_a_brute_force(
        specs in proptest::collection::vec(product_spec(), 1..8),
        queries in proptest::collection::vec(search_query(), 1..8),
    ) {
        let (catalog, t) = fixture();
        category(&catalog, t, "femininas", Some("roupas"), 20);
        let sizes = ["P", "M", "G"];
        let mut order = Vec::new();
        for (n, spec) in specs.iter().enumerate() {
            let id = format!("p{n}");
            let mut input = titled(&id, &spec.title, &spec.description, &sizes[..spec.variants.len()]);
            if !spec.active {
                input.status = Status::Draft;
            }
            for (variant, v) in input.variants.iter_mut().zip(&spec.variants) {
                variant.price = v.price.map(brl);
                if v.polyester {
                    variant.attributes.insert(
                        "material".into(),
                        AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
                    );
                }
            }
            catalog.put_product(t, &input).unwrap();
            for (size, v) in sizes.iter().zip(&spec.variants) {
                if v.stock > 0 {
                    catalog.adjust_stock(t, &format!("{id}-{size}"), v.stock, false).unwrap();
                }
            }
            for &(leaf, rank) in &spec.categories {
                catalog.link_category(t, &id, LEAVES[leaf], rank).unwrap();
            }
            order.push(id);
        }
        check(&catalog, t);
        let reader = catalog.read(t).unwrap();
        for query in queries {
            let found = reader.search(&query).unwrap().unwrap();
            let expected = brute_force(&catalog, t, &order, &query);
            prop_assert_eq!(found, expected, "{:?}", query);
        }
    }
}
