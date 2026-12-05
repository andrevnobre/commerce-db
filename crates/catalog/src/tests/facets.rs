//! Facet counts, case by case and against a brute force over the products
//! as read, which knows nothing of the index.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::*;

fn values(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn size_facet() -> Facet {
    Facet::Values {
        attribute: "size".into(),
    }
}

fn query(category: &str, filters: Vec<Filter>, facets: Vec<Facet>) -> FacetQuery {
    FacetQuery {
        category: category.into(),
        filters,
        facets,
        only_purchasable: false,
    }
}

fn counts(
    catalog: &Catalog<storage::MemoryStorage>,
    t: TenantId,
    query: &FacetQuery,
) -> FacetCounts {
    catalog
        .read(t)
        .unwrap()
        .facet_counts(query)
        .unwrap()
        .unwrap()
}

/// A values facet's counts as (name, products).
fn named(counts: &[FacetCount]) -> Vec<(String, u64)> {
    counts
        .iter()
        .map(|count| match &count.value {
            FacetValue::Value(name) => (name.clone(), count.products),
            other => panic!("not a value: {other:?}"),
        })
        .collect()
}

#[test]
fn counts_are_disjunctive_and_of_products() {
    let (catalog, t) = fixture();
    // p1: P and M; p2: M only; p3: G, a draft.
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.put_product(t, &tshirt("p2", &["M"])).unwrap();
    let mut p3 = tshirt("p3", &["G"]);
    p3.status = Status::Draft;
    catalog.put_product(t, &p3).unwrap();
    for product in ["p1", "p2", "p3"] {
        catalog.link_category(t, product, "camisetas", 1).unwrap();
    }

    let all = counts(&catalog, t, &query("camisetas", vec![], vec![size_facet()]));
    assert_eq!(all.total, 2, "the draft is not shown");
    // M is carried by two products, not counted per variant.
    assert_eq!(named(&all.facets[0]), [("P".into(), 1), ("M".into(), 2)]);

    // Ticking M leaves P's count alone: its own filter is ignored.
    let m = Filter::Values {
        attribute: "size".into(),
        values: values(&["M"]),
    };
    let ticked = counts(
        &catalog,
        t,
        &query("camisetas", vec![m], vec![size_facet()]),
    );
    assert_eq!(ticked.total, 2);
    assert_eq!(named(&ticked.facets[0]), [("P".into(), 1), ("M".into(), 2)]);
}

#[test]
fn a_ticked_value_stays_listed_at_zero() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P"]);
    p1.attributes
        .insert("vegan".into(), AttributeValue::Bool(false));
    catalog.put_product(t, &p1).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    let filters = vec![
        Filter::Values {
            attribute: "size".into(),
            values: values(&["G"]),
        },
        Filter::Values {
            attribute: "vegan".into(),
            values: values(&["false"]),
        },
    ];
    let vegan = Facet::Values {
        attribute: "vegan".into(),
    };
    let answer = counts(
        &catalog,
        t,
        &query("camisetas", filters, vec![size_facet(), vegan]),
    );
    assert_eq!(answer.total, 0);
    // P has a product; G has none, but is ticked; M has none and is not.
    assert_eq!(named(&answer.facets[0]), [("P".into(), 1), ("G".into(), 0)]);
    // Under "size G", nothing is left to be vegan or not, but false is ticked.
    assert_eq!(named(&answer.facets[1]), [("false".into(), 0)]);
}

#[test]
fn a_filter_must_hold_on_one_variant() {
    let (catalog, t) = fixture();
    // A polyester P and a cotton M: no polyester M.
    let mut p1 = tshirt("p1", &["P", "M"]);
    p1.variants[0].attributes.insert(
        "material".into(),
        AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
    );
    catalog.put_product(t, &p1).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    let polyester = Filter::Values {
        attribute: "material".into(),
        values: values(&["polyester"]),
    };
    let answer = counts(
        &catalog,
        t,
        &query("camisetas", vec![polyester], vec![size_facet()]),
    );
    assert_eq!(named(&answer.facets[0]), [("P".into(), 1)]);
}

#[test]
fn subcategories_count_and_moving_them_changes_the_counts() {
    let (catalog, t) = fixture();
    category(&catalog, t, "femininas", Some("roupas"), 20);
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    catalog.link_category(t, "p2", "femininas", 1).unwrap();
    let total = |category: &str| counts(&catalog, t, &query(category, vec![], vec![])).total;
    assert_eq!(total("roupas"), 2);
    assert_eq!(total("masculino"), 1);
    assert_eq!(total("femininas"), 1);

    catalog
        .move_category(t, "femininas", Some("masculino"))
        .unwrap();
    assert_eq!(total("masculino"), 2);
    assert_eq!(total("roupas"), 2);
    check(&catalog, t);
}

#[test]
fn bands_cover_every_value_and_ignore_their_own_filter() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P", "M", "G"]);
    for (variant, amount) in p1.variants.iter_mut().zip([1999, 2000, 5000]) {
        variant.price = Some(brl(amount));
    }
    catalog.put_product(t, &p1).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    let price = Facet::Price {
        currency: "BRL".into(),
        boundaries: vec![2000, 5000],
    };
    let under_20 = Filter::Price {
        currency: "BRL".into(),
        min: None,
        max: Some(1999),
    };
    let answer = counts(
        &catalog,
        t,
        &query("camisetas", vec![under_20], vec![price, size_facet()]),
    );
    assert_eq!(answer.total, 1);
    let bands: Vec<_> = answer.facets[0]
        .iter()
        .map(|count| (count.value.clone(), count.products))
        .collect();
    assert_eq!(
        bands,
        [
            (
                FacetValue::Price {
                    min: None,
                    max: Some(1999)
                },
                1
            ),
            (
                FacetValue::Price {
                    min: Some(2000),
                    max: Some(4999)
                },
                1
            ),
            (
                FacetValue::Price {
                    min: Some(5000),
                    max: None
                },
                1
            ),
        ]
    );
    // The size facet does apply the price filter: only P is under 20.
    assert_eq!(named(&answer.facets[1]), [("P".into(), 1)]);
}

#[test]
fn bad_queries_are_refused_and_a_missing_category_is_none() {
    let (catalog, t) = fixture();
    let reader = catalog.read(t).unwrap();
    assert_eq!(
        reader
            .facet_counts(&query("nowhere", vec![], vec![]))
            .unwrap(),
        None
    );
    let refused = |filters: Vec<Filter>, facets: Vec<Facet>| {
        is_invalid(reader.facet_counts(&query("camisetas", filters, facets)))
    };
    let size = |names: &[&str]| Filter::Values {
        attribute: "size".into(),
        values: values(names),
    };
    assert!(refused(vec![size(&[])], vec![]), "no values");
    assert!(refused(vec![size(&["XG"])], vec![]), "undeclared value");
    assert!(
        refused(vec![size(&["P"]), size(&["M"])], vec![]),
        "two filters"
    );
    assert!(refused(vec![], vec![size_facet(), size_facet()]), "twice");
    let care = Facet::Values {
        attribute: "care".into(),
    };
    assert!(refused(vec![], vec![care]), "text is not a facet");
    let weight = |boundaries: Vec<i64>| Facet::Integer {
        attribute: "weight".into(),
        boundaries,
    };
    assert!(refused(vec![], vec![weight(vec![])]), "no boundaries");
    assert!(refused(vec![], vec![weight(vec![5, 5])]), "not increasing");
    assert!(refused(vec![], vec![weight(vec![i64::MIN])]), "empty band");
    let price = Facet::Price {
        currency: "real".into(),
        boundaries: vec![100],
    };
    assert!(refused(vec![], vec![price]), "bad currency");
}

// ---- Against a brute force --------------------------------------------------

const SIZES: [&str; 3] = ["P", "M", "G"];
const MATERIALS: [&str; 2] = ["cotton", "polyester"];
const LEAVES: [&str; 3] = ["camisetas", "masculino", "femininas"];
const ALL_CATEGORIES: [&str; 4] = ["roupas", "masculino", "camisetas", "femininas"];

#[derive(Debug, Clone)]
struct VariantSpec {
    price: Option<(bool, u64)>, // (in BRL, amount)
    stock: i64,
    available: bool,
    polyester: bool,
    weight: Option<i64>,
}

#[derive(Debug, Clone)]
struct ProductSpec {
    active: bool,
    vegan: Option<bool>,
    categories: Vec<usize>,
    variants: Vec<VariantSpec>,
}

fn amount() -> impl Strategy<Value = u64> + Clone {
    prop::sample::select(vec![0, 1999, 2000, 3500, 4999, 5000, 12000])
}

fn weight() -> impl Strategy<Value = i64> + Clone {
    prop::sample::select(vec![-10, 0, 99, 100, 150, 151])
}

fn product_spec() -> impl Strategy<Value = ProductSpec> {
    let variant = (
        proptest::option::weighted(0.8, (prop::bool::weighted(0.8), amount())),
        0..3i64,
        prop::bool::weighted(0.8),
        any::<bool>(),
        proptest::option::of(weight()),
    )
        .prop_map(|(price, stock, available, polyester, weight)| VariantSpec {
            price,
            stock,
            available,
            polyester,
            weight,
        });
    (
        prop::bool::weighted(0.8),
        proptest::option::of(any::<bool>()),
        proptest::collection::vec(0..LEAVES.len(), 0..3),
        proptest::collection::vec(variant, 1..=3),
    )
        .prop_map(|(active, vegan, categories, variants)| ProductSpec {
            active,
            vegan,
            categories,
            variants,
        })
}

fn subset(names: &'static [&'static str]) -> impl Strategy<Value = Vec<String>> {
    proptest::sample::subsequence(names.to_vec(), 1..=names.len())
        .prop_map(|names| names.into_iter().map(String::from).collect())
}

fn bound<T: std::fmt::Debug + Clone + 'static>(
    values: impl Strategy<Value = T> + Clone,
) -> impl Strategy<Value = (Option<T>, Option<T>)> {
    (
        proptest::option::of(values.clone()),
        proptest::option::of(values),
    )
}

fn facet_query() -> impl Strategy<Value = FacetQuery> {
    let filters = (
        proptest::option::of(subset(&SIZES)),
        proptest::option::of(subset(&MATERIALS)),
        proptest::option::of(subset(&["false", "true"])),
        proptest::option::of(bound(weight())),
        proptest::option::of(bound(amount())),
    )
        .prop_map(|(size, material, vegan, weight, price)| {
            let mut filters = Vec::new();
            for (attribute, values) in [("size", size), ("material", material), ("vegan", vegan)] {
                if let Some(values) = values {
                    filters.push(Filter::Values {
                        attribute: attribute.into(),
                        values,
                    });
                }
            }
            if let Some((min, max)) = weight {
                filters.push(Filter::Integer {
                    attribute: "weight".into(),
                    min,
                    max,
                });
            }
            if let Some((min, max)) = price {
                filters.push(Filter::Price {
                    currency: "BRL".into(),
                    min,
                    max,
                });
            }
            filters
        });
    (0..ALL_CATEGORIES.len(), filters, any::<bool>()).prop_map(
        |(category, filters, only_purchasable)| FacetQuery {
            category: ALL_CATEGORIES[category].into(),
            filters,
            facets: vec![
                size_facet(),
                Facet::Values {
                    attribute: "material".into(),
                },
                Facet::Values {
                    attribute: "vegan".into(),
                },
                Facet::Integer {
                    attribute: "weight".into(),
                    boundaries: vec![0, 100, 151],
                },
                Facet::Price {
                    currency: "BRL".into(),
                    boundaries: vec![2000, 5000],
                },
            ],
            only_purchasable,
        },
    )
}

/// Which facet a filter is ignored by: its attribute, or "price".
fn dimension(filter: &Filter) -> &str {
    match filter {
        Filter::Values { attribute, .. } | Filter::Integer { attribute, .. } => attribute,
        Filter::Price { .. } => "price",
    }
}

fn facet_dimension(facet: &Facet) -> &str {
    match facet {
        Facet::Values { attribute } | Facet::Integer { attribute, .. } => attribute,
        Facet::Price { .. } => "price",
    }
}

/// A variant as the brute force sees it: its attributes merged with its
/// product's, and the fields filters read.
struct Seen {
    attributes: Attributes,
    price: Option<Price>,
    purchasable: bool,
}

fn passes(variant: &Seen, filter: &Filter) -> bool {
    match filter {
        Filter::Values { attribute, values } => match variant.attributes.get(attribute) {
            Some(AttributeValue::Enum(value)) => values.contains(value),
            Some(AttributeValue::EnumSet(set)) => values.iter().any(|value| set.contains(value)),
            Some(AttributeValue::Bool(value)) => values.contains(&value.to_string()),
            _ => false,
        },
        Filter::Integer {
            attribute,
            min,
            max,
        } => match variant.attributes.get(attribute) {
            Some(AttributeValue::Integer(value)) => within(*value, *min, *max),
            _ => false,
        },
        Filter::Price { currency, min, max } => variant.price.as_ref().is_some_and(|price| {
            price.currency == *currency && within(price.amount_minor, *min, *max)
        }),
    }
}

fn within<T: PartialOrd>(value: T, min: Option<T>, max: Option<T>) -> bool {
    min.is_none_or(|min| min <= value) && max.is_none_or(|max| value <= max)
}

/// The facet counts of `query`, from the products as read.
fn brute_force(
    catalog: &Catalog<storage::MemoryStorage>,
    t: TenantId,
    query: &FacetQuery,
) -> FacetCounts {
    let reader = catalog.read(t).unwrap();
    let mut products = BTreeSet::new();
    for category in reader.subtree(&query.category).unwrap() {
        let page = reader
            .category_members(&category.external_id, None, 1000)
            .unwrap();
        products.extend(page.members.into_iter().map(|member| member.product));
    }
    // Each shown product's variants, as seen.
    let shown: Vec<Vec<Seen>> = products
        .iter()
        .map(|id| reader.product(id).unwrap().unwrap())
        .filter(|product| product.status == Status::Active)
        .map(|product| {
            product
                .variants
                .iter()
                .map(|variant| {
                    let mut attributes = product.attributes.clone();
                    attributes.extend(variant.attributes.clone());
                    Seen {
                        attributes,
                        price: variant.price.clone(),
                        purchasable: variant.available
                            && variant.stock > 0
                            && variant.price.is_some(),
                    }
                })
                .filter(|variant| !query.only_purchasable || variant.purchasable)
                .collect()
        })
        .collect();
    // How many products have a variant passing every filter not on
    // `except`, and `extra`.
    let count = |except: &str, extra: &dyn Fn(&Seen) -> bool| {
        shown
            .iter()
            .filter(|variants| {
                variants.iter().any(|variant| {
                    extra(variant)
                        && query
                            .filters
                            .iter()
                            .filter(|filter| dimension(filter) != except)
                            .all(|filter| passes(variant, filter))
                })
            })
            .count() as u64
    };
    let total = count("", &|_| true);
    let facets = query
        .facets
        .iter()
        .map(|facet| {
            let except = facet_dimension(facet);
            match facet {
                Facet::Values { attribute } => {
                    let def = reader.attribute(attribute).unwrap().unwrap();
                    let names = match def.kind {
                        AttributeKind::Bool => values(&["false", "true"]),
                        _ => def.values,
                    };
                    let ticked: Vec<String> = query
                        .filters
                        .iter()
                        .filter_map(|filter| match filter {
                            Filter::Values {
                                attribute: a,
                                values,
                            } if a == attribute => Some(values.clone()),
                            _ => None,
                        })
                        .flatten()
                        .collect();
                    names
                        .into_iter()
                        .filter_map(|name| {
                            let one = Filter::Values {
                                attribute: attribute.clone(),
                                values: vec![name.clone()],
                            };
                            let products = count(except, &|variant| passes(variant, &one));
                            (products > 0 || ticked.contains(&name)).then_some(FacetCount {
                                value: FacetValue::Value(name),
                                products,
                            })
                        })
                        .collect()
                }
                Facet::Integer {
                    attribute,
                    boundaries,
                } => {
                    let mut lows = vec![None];
                    lows.extend(boundaries.iter().copied().map(Some));
                    let mut highs: Vec<Option<i64>> =
                        boundaries.iter().map(|b| Some(b - 1)).collect();
                    highs.push(None);
                    lows.into_iter()
                        .zip(highs)
                        .map(|(min, max)| {
                            let band = Filter::Integer {
                                attribute: attribute.clone(),
                                min,
                                max,
                            };
                            FacetCount {
                                value: FacetValue::Integer { min, max },
                                products: count(except, &|variant| passes(variant, &band)),
                            }
                        })
                        .collect()
                }
                Facet::Price {
                    currency,
                    boundaries,
                } => {
                    let mut lows = vec![None];
                    lows.extend(boundaries.iter().copied().map(Some));
                    let mut highs: Vec<Option<u64>> =
                        boundaries.iter().map(|b| Some(b - 1)).collect();
                    highs.push(None);
                    lows.into_iter()
                        .zip(highs)
                        .map(|(min, max)| {
                            let band = Filter::Price {
                                currency: currency.clone(),
                                min,
                                max,
                            };
                            FacetCount {
                                value: FacetValue::Price { min, max },
                                products: count(except, &|variant| passes(variant, &band)),
                            }
                        })
                        .collect()
                }
            }
        })
        .collect();
    FacetCounts { total, facets }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn counts_agree_with_a_brute_force(
        products in proptest::collection::vec(product_spec(), 1..8),
        queries in proptest::collection::vec(facet_query(), 1..8),
    ) {
        let (catalog, t) = fixture();
        category(&catalog, t, "femininas", Some("roupas"), 20);
        for (n, spec) in products.iter().enumerate() {
            let id = format!("p{n}");
            let mut input = tshirt(&id, &SIZES[..spec.variants.len()]);
            if !spec.active {
                input.status = Status::Draft;
            }
            match spec.vegan {
                Some(vegan) => input.attributes.insert("vegan".into(), AttributeValue::Bool(vegan)),
                None => input.attributes.remove("vegan"),
            };
            for (variant, v) in input.variants.iter_mut().zip(&spec.variants) {
                variant.price = v.price.map(|(in_brl, amount)| Price {
                    amount_minor: amount,
                    currency: if in_brl { "BRL" } else { "USD" }.into(),
                });
                if v.polyester {
                    variant.attributes.insert(
                        "material".into(),
                        AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
                    );
                }
                if let Some(weight) = v.weight {
                    variant.attributes.insert("weight".into(), AttributeValue::Integer(weight));
                }
            }
            catalog.put_product(t, &input).unwrap();
            for (size, v) in SIZES.iter().zip(&spec.variants) {
                let sku = format!("{id}-{size}");
                if v.stock > 0 {
                    catalog.adjust_stock(t, &sku, v.stock, false).unwrap();
                }
                if !v.available {
                    catalog.set_availability(t, &sku, false).unwrap();
                }
            }
            for &leaf in &spec.categories {
                catalog.link_category(t, &id, LEAVES[leaf], 1).unwrap();
            }
        }
        check(&catalog, t);
        let reader = catalog.read(t).unwrap();
        for query in queries {
            let found = reader.facet_counts(&query).unwrap().unwrap();
            let expected = brute_force(&catalog, t, &query);
            prop_assert_eq!(found, expected, "{:?}", query);
        }
    }
}
