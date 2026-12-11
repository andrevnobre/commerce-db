//! Range filters: the bands at two significant digits, and queries checked against a brute
//! force over the products as written, at and around every boundary.

use std::collections::BTreeMap;

use postings::Postings;
use proptest::prelude::*;
use storage::MemoryStorage;

use super::*;
use crate::index::PostingKey;
use crate::layout::{self, ProductKey};
use crate::ranges::{Currency, Field, band, band_bounds, wide_band, wide_bounds};
use crate::stored;

fn brl_field() -> Field {
    Field::Price {
        currency: Currency::new("BRL").unwrap(),
    }
}

fn weight_field(catalog: &Catalog<MemoryStorage>, t: TenantId) -> Field {
    let view = catalog.read(t).unwrap().view;
    let attribute = view
        .get::<stored::IdRef>(&layout::attribute_by_name(t, "weight"))
        .unwrap()
        .unwrap()
        .id;
    Field::Integer { attribute }
}

/// The document of the variant with `sku`.
fn document(catalog: &Catalog<MemoryStorage>, t: TenantId, sku: &str) -> u64 {
    let view = catalog.read(t).unwrap().view;
    let at: stored::VariantRef = view
        .get(&layout::variant_by_external_id(t, sku))
        .unwrap()
        .unwrap();
    let variant: stored::Variant = view
        .get(&ProductKey::Variant(at.variant).encode(t, at.product))
        .unwrap()
        .unwrap();
    variant.document
}

fn range(
    catalog: &Catalog<MemoryStorage>,
    t: TenantId,
    field: Field,
    min: Option<i128>,
    max: Option<i128>,
) -> Vec<u64> {
    let view = catalog.read(t).unwrap().view;
    view.range(field, min, max).unwrap().iter().collect()
}

fn weighed(id: &str, weights: &[i64]) -> ProductInput {
    let sizes = ["P", "M", "G"];
    let mut input = tshirt(id, &sizes[..weights.len()]);
    for (variant, &weight) in input.variants.iter_mut().zip(weights) {
        variant
            .attributes
            .insert("weight".into(), AttributeValue::Integer(weight));
    }
    input
}

#[test]
fn bands_cut_at_two_significant_digits() {
    let cases: [(i128, i64); 17] = [
        (0, 0),
        (1, 1),
        (9, 9),
        (10, 10),
        (11, 11),
        (99, 99),
        (100, 100),
        (109, 100),
        (110, 101),
        (999, 189),
        (1000, 190),
        (4990, 229),
        (5000, 230),
        (-1, -1),
        (-9, -9),
        (-10, -10),
        (-15, -15),
    ];
    for (value, expected) in cases {
        assert_eq!(band(value), expected, "{value}");
    }
    assert_eq!(band_bounds(0), (0, 0));
    assert_eq!(band_bounds(101), (110, 119));
    assert_eq!(band_bounds(229), (4900, 4999));
    assert_eq!(band_bounds(-9), (-9, -9));
    // Round prices are edges: R$ 150, 250 and 400 start a band.
    for edge in [15_000, 25_000, 40_000] {
        assert_eq!(band_bounds(band(edge)).0, edge, "{edge}");
    }
    // Bands tile the line, in order, across both domains.
    let (first, last) = (band(i64::MIN.into()), band(u64::MAX.into()));
    for b in first..last {
        assert_eq!(band_bounds(b).1 + 1, band_bounds(b + 1).0, "band {b}");
    }
    assert!(band_bounds(first).0 <= i128::from(i64::MIN));
    assert!(band_bounds(last).1 >= i128::from(u64::MAX));
}

#[test]
fn wide_bands_are_runs_of_whole_bands() {
    assert_eq!(wide_bounds(wide_band(0)), (0, 0));
    assert_eq!(wide_bounds(wide_band(4999)), (2000, 4999));
    assert_eq!(wide_bounds(wide_band(5000)), (5000, 9999));
    assert_eq!(wide_bounds(wide_band(-3)), (-4, -2));
    let (first, last) = (wide_band(i64::MIN.into()), wide_band(u64::MAX.into()));
    for w in first..=last {
        let (low, high) = wide_bounds(w);
        // Each wide band starts a band and ends one, so a range reads it
        // in place of the bands between.
        assert_eq!(band_bounds(band(low)).0, low, "wide band {w}");
        assert_eq!(band_bounds(band(high)).1, high, "wide band {w}");
        assert_eq!(wide_band(low), w);
        assert_eq!(wide_band(high), w);
        if w < last {
            assert_eq!(high + 1, wide_bounds(w + 1).0, "wide band {w}");
        }
    }
}

#[test]
fn prices_are_compared_per_currency_and_unpriced_variants_have_none() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P", "M", "G"]);
    p1.variants[0].price = Some(brl(3990));
    p1.variants[1].price = Some(Price {
        amount_minor: 3990,
        currency: "USD".into(),
    });
    p1.variants[2].price = None;
    catalog.put_product(t, &p1).unwrap();
    let p = document(&catalog, t, "p1-P");
    assert_eq!(range(&catalog, t, brl_field(), None, None), [p]);
    let usd = Field::Price {
        currency: Currency::new("USD").unwrap(),
    };
    assert_eq!(
        range(&catalog, t, usd, Some(3990), Some(3990)),
        [document(&catalog, t, "p1-M")]
    );
    check(&catalog, t);
}

#[test]
fn a_range_combines_with_attributes_per_variant() {
    let (catalog, t) = fixture();
    // P at 40.00 and G at 60.00: no G under 50.00.
    let mut p1 = tshirt("p1", &["P", "G"]);
    p1.variants[0].price = Some(brl(4000));
    p1.variants[1].price = Some(brl(6000));
    catalog.put_product(t, &p1).unwrap();
    let view = catalog.read(t).unwrap().view;
    let size = |name: &str| {
        let attribute = view
            .get::<stored::IdRef>(&layout::attribute_by_name(t, "size"))
            .unwrap()
            .unwrap()
            .id;
        let value = view
            .get::<stored::IdRef>(&layout::attribute_value_by_name(t, attribute, name))
            .unwrap()
            .unwrap()
            .id;
        view.postings(&PostingKey::Value { attribute, value })
            .unwrap()
    };
    let under_50 = view.range(brl_field(), None, Some(5000)).unwrap();
    assert!(under_50.intersection(&size("G")).is_empty());
    assert_eq!(under_50.intersection(&size("P")).len(), 1);
}

#[test]
fn bounds_are_inclusive_and_reversed_bounds_are_empty() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let p = document(&catalog, t, "p1-P");
    let at = |min, max| range(&catalog, t, brl_field(), min, max);
    assert_eq!(at(Some(4990), Some(4990)), [p]);
    assert_eq!(at(None, Some(4990)), [p]);
    assert_eq!(at(Some(4990), None), [p]);
    assert!(at(None, Some(4989)).is_empty());
    assert!(at(Some(4991), None).is_empty());
    assert!(at(Some(5000), Some(4000)).is_empty());
    // Bounds outside the field's domain are clamped, not refused.
    assert_eq!(at(Some(-5), Some(i128::MAX)), [p]);
}

#[test]
fn integers_can_be_negative() {
    let (catalog, t) = fixture();
    catalog
        .put_product(t, &weighed("p1", &[-150, 0, 150]))
        .unwrap();
    let weight = weight_field(&catalog, t);
    let [minus, zero, plus] = ["p1-P", "p1-M", "p1-G"].map(|sku| document(&catalog, t, sku));
    let at = |min, max| range(&catalog, t, weight, min, max);
    assert_eq!(at(None, Some(-1)), [minus]);
    assert_eq!(at(Some(-150), Some(0)), [minus, zero]);
    assert_eq!(at(Some(-149), Some(150)), [zero, plus]);
    assert_eq!(at(None, None), [minus, zero, plus]);
    check(&catalog, t);
}

#[test]
fn a_price_change_moves_its_band_only_when_it_crosses_an_edge() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    // How many band blocks, wide band blocks and ordered keys a price
    // change writes.
    let written = |amount: u64| {
        catalog
            .write(t, |tx| {
                crate::products::set_price(tx, "p1-P", &brl(amount))?;
                crate::index::update(tx)?;
                let (mut bands, mut wide, mut values) = (0, 0, 0);
                for (key, _) in tx.view.pending() {
                    if layout::decode_range_value(t, key).is_ok() {
                        values += 1;
                    } else {
                        match layout::decode_posting(t, key) {
                            Ok((PostingKey::Band { .. }, _)) => bands += 1,
                            Ok((PostingKey::Wide { .. }, _)) => wide += 1,
                            _ => {}
                        }
                    }
                }
                Ok((bands, wide, values))
            })
            .unwrap()
    };
    assert_eq!(written(4950), (0, 0, 2), "49.90 to 49.50 stays in 49–49.99");
    assert_eq!(
        written(5500),
        (2, 2, 2),
        "49.50 to 55.00 crosses into 55–55.99, and from 20–49.99 into 50–99.99"
    );
    assert_eq!(
        written(6000),
        (2, 0, 2),
        "55.00 to 60.00 crosses a band, not a wide band"
    );
    assert_eq!(written(6000), (0, 0, 0), "the same price writes nothing");
    check(&catalog, t);
}

#[test]
fn deleted_products_leave_no_range_keys() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &weighed("p1", &[100, 200])).unwrap();
    catalog.delete_product(t, "p1").unwrap();
    let view = catalog.read(t).unwrap().view;
    for record in [
        crate::record::RecordType::Postings,
        crate::record::RecordType::Ranges,
    ] {
        assert!(
            view.is_empty(&layout::all_of(t, record)).unwrap(),
            "{record:?}"
        );
    }
}

// ---- Against a brute force --------------------------------------------------

/// Values near the series' edges, where off-by-one mistakes live, and
/// some anywhere.
fn near_an_edge() -> impl Strategy<Value = i128> {
    prop_oneof![
        4 => (0u32..19, 1i128..100, -1i128..=1).prop_map(|(decade, lead, delta)| {
            lead * 10i128.pow(decade) + delta
        }),
        1 => -3i128..3,
        1 => any::<u32>().prop_map(i128::from),
    ]
}

fn signed_value() -> impl Strategy<Value = i64> {
    prop_oneof![
        6 => (near_an_edge(), any::<bool>()).prop_map(|(value, negative)| {
            let value = value as i64;
            if negative { -value } else { value }
        }),
        1 => prop::sample::select(vec![i64::MIN, i64::MAX]),
    ]
}

fn price_value() -> impl Strategy<Value = u64> {
    prop_oneof![
        6 => near_an_edge().prop_map(|value| value.max(0) as u64),
        1 => Just(u64::MAX),
    ]
}

/// One variant: its price, if any, and its weight, if it overrides the
/// product's.
#[derive(Debug, Clone)]
struct Variant {
    price: Option<u64>,
    weight: Option<i64>,
}

#[derive(Debug, Clone)]
struct Product {
    weight: Option<i64>,
    variants: Vec<Variant>,
}

fn product() -> impl Strategy<Value = Product> {
    let variant = (
        proptest::option::weighted(0.8, price_value()),
        proptest::option::of(signed_value()),
    )
        .prop_map(|(price, weight)| Variant { price, weight });
    (
        proptest::option::of(signed_value()),
        proptest::collection::vec(variant, 1..4),
    )
        .prop_map(|(weight, variants)| Product { weight, variants })
}

/// A bound: open, one of the values written moved by -1, 0 or 1, or any
/// value near an edge.
#[derive(Debug, Clone)]
enum Bound {
    Open,
    Near(prop::sample::Index, i128),
    Edge(i128),
}

fn bound() -> impl Strategy<Value = Bound> {
    prop_oneof![
        1 => Just(Bound::Open),
        3 => (any::<prop::sample::Index>(), -1i128..=1).prop_map(|(at, delta)| Bound::Near(at, delta)),
        2 => (near_an_edge(), any::<bool>())
            .prop_map(|(value, negative)| Bound::Edge(if negative { -value } else { value })),
    ]
}

fn resolve(bound: &Bound, values: &[i128]) -> Option<i128> {
    match bound {
        Bound::Open => None,
        Bound::Near(_, delta) if values.is_empty() => Some(*delta),
        Bound::Near(at, delta) => Some(values[at.index(values.len())] + delta),
        Bound::Edge(value) => Some(*value),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn bands_agree_with_counting_the_series(value in prop_oneof![
        near_an_edge(),
        near_an_edge().prop_map(|value| -value),
        any::<i64>().prop_map(i128::from),
        any::<u64>().prop_map(i128::from),
    ]) {
        prop_assert_eq!(band(value), super::invariants::band(value));
        let (low, high) = band_bounds(band(value));
        prop_assert!(low <= value && value <= high);
    }

    #[test]
    fn ranges_agree_with_a_brute_force(
        products in proptest::collection::vec(product(), 1..6),
        repriced in proptest::collection::vec((any::<prop::sample::Index>(), price_value()), 0..4),
        queries in proptest::collection::vec((any::<bool>(), bound(), bound()), 1..24),
    ) {
        let (catalog, t) = fixture();
        let sizes = ["P", "M", "G"];
        // Each variant's document, price and weight, as written.
        let mut written: BTreeMap<String, (Option<u64>, Option<i64>)> = BTreeMap::new();
        for (n, product) in products.iter().enumerate() {
            let id = format!("p{n}");
            let mut input = tshirt(&id, &sizes[..product.variants.len()]);
            if let Some(weight) = product.weight {
                input.attributes.insert("weight".into(), AttributeValue::Integer(weight));
            }
            for (input, variant) in input.variants.iter_mut().zip(&product.variants) {
                input.price = variant.price.map(brl);
                if let Some(weight) = variant.weight {
                    input.attributes.insert("weight".into(), AttributeValue::Integer(weight));
                }
                written.insert(
                    input.external_id.clone(),
                    (variant.price, variant.weight.or(product.weight)),
                );
            }
            catalog.put_product(t, &input).unwrap();
        }
        // Then move some prices, so that keys and bands are rewritten.
        let skus: Vec<String> = written.keys().cloned().collect();
        for (at, amount) in repriced {
            let sku = &skus[at.index(skus.len())];
            catalog.set_price(t, sku, &brl(amount)).unwrap();
            written.get_mut(sku).unwrap().0 = Some(amount);
        }
        check(&catalog, t);

        let documents: BTreeMap<&String, u64> =
            written.keys().map(|sku| (sku, document(&catalog, t, sku))).collect();
        let weight = weight_field(&catalog, t);
        let view = catalog.read(t).unwrap().view;
        for (by_price, min, max) in queries {
            let value_of = |sku: &String| -> Option<i128> {
                let (price, weight) = written[sku];
                if by_price { price.map(i128::from) } else { weight.map(i128::from) }
            };
            let values: Vec<i128> = written.keys().filter_map(value_of).collect();
            let (min, max) = (resolve(&min, &values), resolve(&max, &values));
            let expected: Postings = written
                .keys()
                .filter(|sku| {
                    value_of(sku).is_some_and(|value| {
                        min.is_none_or(|min| min <= value) && max.is_none_or(|max| value <= max)
                    })
                })
                .map(|sku| documents[sku])
                .collect();
            let field = if by_price { brl_field() } else { weight };
            let found = view.range(field, min, max).unwrap();
            prop_assert_eq!(found, expected, "{:?} from {:?} to {:?}", field, min, max);
        }
    }
}
