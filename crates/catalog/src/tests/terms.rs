//! The term index: terms by field, enum value names through the
//! dictionary, prefixes, and both checked against a brute force over the
//! products as read.

use std::collections::{BTreeMap, BTreeSet};

use postings::Postings;
use proptest::prelude::*;
use storage::MemoryStorage;

use super::*;
use crate::layout::{self, ProductKey};
use crate::model::{MAX_PREFIX_TERMS, MIN_PREFIX_LEN};
use crate::record::TextField;
use crate::stored;
use crate::terms::{MatchField, Matches};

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

/// A term's matches as (field, documents).
fn matches(
    catalog: &Catalog<MemoryStorage>,
    t: TenantId,
    term: &str,
) -> Vec<(MatchField, Vec<u64>)> {
    let view = catalog.read(t).unwrap().view;
    flatten(view.term_matches(term).unwrap())
}

fn flatten(matches: Matches) -> Vec<(MatchField, Vec<u64>)> {
    matches
        .into_iter()
        .map(|(field, documents)| (field, documents.iter().collect()))
        .collect()
}

#[test]
fn terms_are_kept_by_field() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P", "M"]);
    p1.title = "Camiseta Básica".into();
    p1.description = "Combina com bermudas".into();
    p1.variants[1]
        .attributes
        .insert("care".into(), AttributeValue::Text("Lavar à mão".into()));
    catalog.put_product(t, &p1).unwrap();
    let mut p2 = tshirt("p2", &["P"]);
    p2.title = "Bermuda".into();
    p2.description = "Combina com camisetas".into();
    catalog.put_product(t, &p2).unwrap();
    let [p, m, q] = ["p1-P", "p1-M", "p2-P"].map(|sku| document(&catalog, t, sku));

    // The title's word is in p1's title and, stemmed, in p2's description.
    assert_eq!(
        matches(&catalog, t, "camiseta"),
        [
            (MatchField::Text(TextField::Title), vec![p, m]),
            (MatchField::Text(TextField::Description), vec![q]),
        ]
    );
    // A text attribute of one variant is that variant's alone.
    assert_eq!(
        matches(&catalog, t, "mao"),
        [(MatchField::Text(TextField::Text), vec![m])]
    );
    // External ids are split like any text.
    assert_eq!(
        matches(&catalog, t, "p2"),
        [(MatchField::Text(TextField::Sku), vec![q])]
    );
    assert!(matches(&catalog, t, "nada").is_empty());
    check(&catalog, t);
}

#[test]
fn enum_value_names_match_through_their_lists_and_renaming_touches_no_product() {
    let (catalog, t) = fixture();
    catalog.add_enum_value(t, "size", "Extra Grande").unwrap();
    catalog
        .put_product(t, &tshirt("p1", &["P", "Extra Grande"]))
        .unwrap();
    let big = document(&catalog, t, "p1-Extra Grande");
    // The fixture's SKUs carry the size's name too.
    let both = |big| {
        vec![
            (MatchField::Text(TextField::Sku), vec![big]),
            (MatchField::Value, vec![big]),
        ]
    };
    assert_eq!(matches(&catalog, t, "extra"), both(big));
    assert_eq!(matches(&catalog, t, "grande"), both(big));

    // A rename rewrites the value's dictionary keys, and no posting list.
    let written = catalog
        .write(t, |tx| {
            crate::attributes::rename_enum_value(tx, "size", "Extra Grande", "Gigante")?;
            crate::index::update(tx)?;
            Ok(tx
                .view
                .pending()
                .filter(|(key, _)| {
                    layout::decode_posting(t, key).is_ok()
                        || layout::decode_term_posting(t, key).is_ok()
                })
                .count())
        })
        .unwrap();
    assert_eq!(written, 0);
    assert_eq!(
        matches(&catalog, t, "extra"),
        [(MatchField::Text(TextField::Sku), vec![big])]
    );
    assert_eq!(
        matches(&catalog, t, "gigante"),
        [(MatchField::Value, vec![big])]
    );
    check(&catalog, t);
}

#[test]
fn a_price_change_writes_no_term() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P"]);
    p1.description = "Camiseta de algodão orgânico".into();
    catalog.put_product(t, &p1).unwrap();
    let written = catalog
        .write(t, |tx| {
            crate::products::set_price(tx, "p1-P", &brl(100))?;
            crate::index::update(tx)?;
            Ok(tx
                .view
                .pending()
                .filter(|(key, _)| layout::decode_term_posting(t, key).is_ok())
                .count())
        })
        .unwrap();
    assert_eq!(written, 0);
}

#[test]
fn a_prefix_expands_into_the_terms_it_starts() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P"]);
    p1.title = "Camisa camiseta caneca".into();
    catalog.put_product(t, &p1).unwrap();
    let view = catalog.read(t).unwrap().view;

    let found = view.prefix_matches("cami").unwrap();
    assert_eq!(found.terms, ["camisa", "camiseta"]);
    assert!(!found.truncated);
    assert_eq!(
        flatten(found.matches),
        [(
            MatchField::Text(TextField::Title),
            vec![document(&catalog, t, "p1-P")]
        )]
    );
    // Too short to expand.
    assert!("c".chars().count() < MIN_PREFIX_LEN);
    assert!(view.prefix_matches("c").unwrap().terms.is_empty());
}

#[test]
fn a_prefix_expands_into_at_most_the_cap() {
    for (count, truncated) in [
        (MAX_PREFIX_TERMS - 1, false),
        (MAX_PREFIX_TERMS, false),
        (MAX_PREFIX_TERMS + 1, true),
        (MAX_PREFIX_TERMS + 10, true),
    ] {
        let (catalog, t) = fixture();
        let words: Vec<String> = (0..count).map(|n| format!("zz{n:03}")).collect();
        let mut p1 = tshirt("p1", &["P"]);
        p1.description = words.join(" ");
        catalog.put_product(t, &p1).unwrap();
        let found = catalog.read(t).unwrap().view.prefix_matches("zz").unwrap();
        assert_eq!(found.truncated, truncated, "{count} terms");
        assert_eq!(
            found.terms,
            words[..count.min(MAX_PREFIX_TERMS)],
            "{count} terms"
        );
    }
}

// ---- Against a brute force --------------------------------------------------

/// Words for titles, descriptions, care texts and value names: plurals,
/// accents, shared prefixes.
const WORDS: [&str; 14] = [
    "Camiseta",
    "camisetas",
    "Camisa",
    "Calça",
    "calças",
    "Algodão",
    "algodao",
    "Orgânico",
    "Azul",
    "azuis",
    "Botões",
    "Lavar",
    "mão",
    "Caneca",
];

fn phrase() -> impl Strategy<Value = String> {
    proptest::collection::vec(prop::sample::select(WORDS.to_vec()), 0..4)
        .prop_map(|words| words.join(" "))
}

#[derive(Debug, Clone)]
struct Spec {
    title: String,
    description: String,
    /// Per variant: its care text, if any.
    care: Vec<Option<String>>,
}

fn spec() -> impl Strategy<Value = Spec> {
    (
        phrase(),
        phrase(),
        proptest::collection::vec(proptest::option::of(phrase()), 1..=3),
    )
        .prop_map(|(title, description, care)| Spec {
            title,
            description,
            care,
        })
}

/// What the brute force expects `term` (or, with `prefix`, any term it
/// starts) to match, from the products as read and the schema.
fn brute_force(
    catalog: &Catalog<MemoryStorage>,
    t: TenantId,
    documents: &BTreeMap<String, u64>,
    products: &[String],
    matches_term: &dyn Fn(&str) -> bool,
) -> Matches {
    let reader = catalog.read(t).unwrap();
    let size = reader.attribute("size").unwrap().unwrap();
    let mut expected: BTreeMap<MatchField, BTreeSet<u64>> = BTreeMap::new();
    let mut add = |field: MatchField, text: &str, document: u64| {
        if text::analyze(text).iter().any(|term| matches_term(term)) {
            expected.entry(field).or_default().insert(document);
        }
    };
    for id in products {
        let product = reader.product(id).unwrap().unwrap();
        for variant in &product.variants {
            let d = documents[&variant.external_id];
            add(MatchField::Text(TextField::Title), &product.title, d);
            add(
                MatchField::Text(TextField::Description),
                &product.description,
                d,
            );
            add(MatchField::Text(TextField::Sku), &variant.external_id, d);
            let care = variant
                .attributes
                .get("care")
                .or_else(|| product.attributes.get("care"));
            if let Some(AttributeValue::Text(care)) = care {
                add(MatchField::Text(TextField::Text), care, d);
            }
            for value in variant
                .attributes
                .values()
                .chain(product.attributes.values())
            {
                if let AttributeValue::Enum(name) = value
                    && size.values.contains(name)
                {
                    add(MatchField::Value, name, d);
                }
            }
        }
    }
    expected
        .into_iter()
        .map(|(field, documents)| (field, documents.into_iter().collect::<Postings>()))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn terms_and_prefixes_agree_with_a_brute_force(
        specs in proptest::collection::vec(spec(), 1..6),
        renamed in proptest::option::of(phrase()),
        terms in proptest::collection::vec(prop::sample::select(WORDS.to_vec()), 1..6),
        prefixes in proptest::collection::vec((prop::sample::select(WORDS.to_vec()), 1usize..6), 1..6),
    ) {
        let (catalog, t) = fixture();
        let sizes = ["P", "M", "G"];
        let mut products = Vec::new();
        for (n, spec) in specs.iter().enumerate() {
            let id = format!("p{n}");
            let mut input = tshirt(&id, &sizes[..spec.care.len()]);
            input.title = spec.title.clone();
            input.description = spec.description.clone();
            for (variant, care) in input.variants.iter_mut().zip(&spec.care) {
                if let Some(care) = care {
                    variant.attributes.insert("care".into(), AttributeValue::Text(care.clone()));
                }
            }
            catalog.put_product(t, &input).unwrap();
            products.push(id);
        }
        // Renaming a size moves its name's terms, and only the dictionary.
        if let Some(name) = renamed.filter(|name| !name.is_empty() && !sizes.contains(&name.as_str())) {
            catalog.rename_enum_value(t, "size", "M", &name).unwrap();
        }
        check(&catalog, t);

        let reader = catalog.read(t).unwrap();
        let mut documents = BTreeMap::new();
        for id in &products {
            for variant in reader.product(id).unwrap().unwrap().variants {
                let d = document(&catalog, t, &variant.external_id);
                documents.insert(variant.external_id, d);
            }
        }
        let view = reader.view;
        for word in terms {
            for term in text::analyze(word) {
                let expected = brute_force(&catalog, t, &documents, &products, &|found| found == term);
                prop_assert_eq!(view.term_matches(&term).unwrap(), expected, "term {:?}", term);
            }
        }
        for (word, cut) in prefixes {
            let typed: String = word.chars().take(cut).collect();
            let Some(prefix) = text::analyze_query(&typed).prefix else { continue };
            let found = view.prefix_matches(&prefix).unwrap();
            if prefix.chars().count() < MIN_PREFIX_LEN {
                prop_assert!(found.terms.is_empty());
                continue;
            }
            prop_assert!(!found.truncated);
            let expected = brute_force(&catalog, t, &documents, &products, &|found| found.starts_with(&prefix));
            prop_assert_eq!(found.matches, expected, "prefix {:?}", prefix);
        }
    }
}
