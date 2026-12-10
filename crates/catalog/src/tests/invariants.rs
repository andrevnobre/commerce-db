//! Checks that a tenant's keyspace is consistent.
//!
//! The primary records — product families, categories, attributes and their
//! values, counters — determine every index entry: external id indexes, the
//! category tree and children, category members, reverse related edges. The
//! check derives the whole expected keyspace from the primary records and
//! compares it with what is stored, key by key and value by value. A
//! missing index entry, a stale one, or one with the wrong value fails it.
//!
//! The attribute index is derived here too, by code written apart from the
//! write path's (`src/index.rs`), so a mistake in either shows as a
//! difference rather than being repeated in both.

use std::collections::{BTreeMap, BTreeSet};

use keys::{Key, KeyReader, TenantId};
use prost::Message;
use storage::{Direction, KeyRange, Snapshot, Storage};

use crate::index::{DOCUMENTS_PER_CHUNK, PostingKey};
use crate::layout::{self, ProductKey};
use crate::model::{MAX_CATEGORY_DEPTH, MAX_RELATED};
use crate::ranges::{Currency, Field};
use crate::record::{Part, RecordType, TextField};
use crate::terms::TermKey;
use crate::{Catalog, stored};

pub(crate) fn check<S: Storage>(catalog: &Catalog<S>, t: TenantId) {
    let snapshot = catalog.storage().snapshot().unwrap();
    let stored: BTreeMap<Vec<u8>, Vec<u8>> = snapshot
        .scan(
            &KeyRange::prefix(Key::tenant(t).finish()),
            Direction::Forward,
        )
        .map(|pair| {
            let (key, value) = pair.unwrap();
            (key.to_vec(), value.to_vec())
        })
        .collect();
    let get = |key: &[u8]| stored.get(key);

    let mut expected = BTreeMap::new();
    let mut derive = |key: Vec<u8>, value: Vec<u8>| {
        assert!(
            expected.insert(key.clone(), value).is_none(),
            "two records derive {key:02X?}"
        );
    };
    let mut max_ids: BTreeMap<RecordType, u64> = BTreeMap::new();
    let mut related_counts: BTreeMap<u64, usize> = BTreeMap::new();

    for (key, value) in &stored {
        let mut reader = KeyReader::new(key);
        reader.space().unwrap();
        let record = RecordType::try_from(reader.u64().unwrap()).unwrap();
        match record {
            RecordType::IdCounter
            | RecordType::Product
            | RecordType::Category
            | RecordType::Attribute
            | RecordType::Idempotency => {
                derive(key.clone(), value.clone());
            }
            _ => continue,
        }
        match record {
            RecordType::Product => {
                let p = reader.u64().unwrap();
                bump(&mut max_ids, RecordType::Product, p);
                let header = get(&ProductKey::Header.encode(t, p))
                    .map(|value| stored::decode::<stored::ProductHeader>(value).unwrap())
                    .unwrap_or_else(|| panic!("product {p} has parts but no header"));
                match ProductKey::decode(t, p, key).unwrap() {
                    ProductKey::Header => derive(
                        layout::product_by_external_id(t, &header.external_id),
                        stored::IdRef { id: p }.encode_to_vec(),
                    ),
                    ProductKey::Variant(v) => {
                        assert!(
                            v < header.next_variant,
                            "variant {v} of {p} above the counter"
                        );
                        let variant: stored::Variant = stored::decode(value).unwrap();
                        derive(
                            layout::variant_by_external_id(t, &variant.external_id),
                            stored::VariantRef {
                                product: p,
                                variant: v,
                            }
                            .encode_to_vec(),
                        );
                    }
                    ProductKey::Price(v) | ProductKey::Stock(v) => assert!(
                        get(&ProductKey::Variant(v).encode(t, p)).is_some(),
                        "price or stock of missing variant {v} of {p}"
                    ),
                    ProductKey::Availability(v) => {
                        assert!(
                            get(&ProductKey::Variant(v).encode(t, p)).is_some(),
                            "availability of missing variant {v} of {p}"
                        );
                        let availability: stored::Availability = stored::decode(value).unwrap();
                        assert!(!availability.available, "available is stored as no key");
                    }
                    ProductKey::Category(c) => {
                        assert!(
                            get(&layout::category(t, c)).is_some(),
                            "{p} in missing category {c}"
                        );
                        let rank = stored::decode::<stored::Membership>(value).unwrap().rank;
                        derive(layout::category_member(t, c, rank, p), Vec::new());
                    }
                    ProductKey::Related(q) => {
                        assert_ne!(p, q, "product {p} related to itself");
                        assert!(
                            get(&ProductKey::Header.encode(t, q)).is_some(),
                            "{p} shows missing product {q}"
                        );
                        *related_counts.entry(p).or_default() += 1;
                        derive(layout::related_rev(t, q, p), Vec::new());
                    }
                }
            }
            RecordType::Category => {
                let c = reader.u64().unwrap();
                bump(&mut max_ids, RecordType::Category, c);
                let category: stored::Category = stored::decode(value).unwrap();
                let (&last, ancestors) = category.path.split_last().expect("empty path");
                assert_eq!(last, c, "category {c} path ends elsewhere");
                assert!(category.path.len() <= MAX_CATEGORY_DEPTH);
                match ancestors.last() {
                    None => assert_eq!(category.parent, 0, "root {c} has a parent"),
                    Some(&parent) => {
                        assert_eq!(
                            category.parent, parent,
                            "category {c} parent is not in its path"
                        );
                        let parent: stored::Category = stored::decode(
                            get(&layout::category(t, parent)).expect("missing parent"),
                        )
                        .unwrap();
                        assert_eq!(
                            parent.path, ancestors,
                            "category {c} path disagrees with its parent's"
                        );
                    }
                }
                derive(layout::category_tree(t, &category.path), Vec::new());
                derive(
                    layout::category_child(t, category.parent, category.rank, c),
                    Vec::new(),
                );
                derive(
                    layout::category_by_external_id(t, &category.external_id),
                    stored::IdRef { id: c }.encode_to_vec(),
                );
            }
            RecordType::Attribute => {
                let a = reader.u64().unwrap();
                if reader.remaining().is_empty() {
                    bump(&mut max_ids, RecordType::Attribute, a);
                    let def: stored::Attribute = stored::decode(value).unwrap();
                    derive(
                        layout::attribute_by_name(t, &def.name),
                        stored::IdRef { id: a }.encode_to_vec(),
                    );
                } else {
                    assert_eq!(reader.u64().unwrap(), Part::Value.number());
                    let v = reader.u64().unwrap();
                    let def: stored::Attribute = stored::decode(
                        get(&layout::attribute(t, a)).expect("value of missing attribute"),
                    )
                    .unwrap();
                    assert!(
                        v < def.next_value,
                        "value {v} of attribute {a} above the counter"
                    );
                    let name: stored::Name = stored::decode(value).unwrap();
                    derive(
                        layout::attribute_value_by_name(t, a, &name.name),
                        stored::IdRef { id: v }.encode_to_vec(),
                    );
                    // The dictionary of value names: each distinct term once.
                    let terms: BTreeSet<String> = text::analyze(&name.name).into_iter().collect();
                    for term in terms {
                        derive(layout::value_term(t, &term, a, v), Vec::new());
                    }
                }
            }
            RecordType::Idempotency => {
                let id = reader.str().unwrap();
                let record: stored::IdempotencyRecord = stored::decode(value).unwrap();
                assert_eq!(record.fingerprint.len(), 32);
                assert!(!record.results.is_empty());
                derive(
                    layout::idempotency_by_time(t, record.created_at, &id),
                    Vec::new(),
                );
            }
            _ => {}
        }
    }

    for (key, value) in derive_index(t, &stored, &mut max_ids) {
        derive(key, value);
    }

    for (record, max) in max_ids {
        let counter = get(&layout::id_counter(t, record))
            .map(|value| stored::decode::<stored::Counter>(value).unwrap().next)
            .unwrap_or_else(|| panic!("{record:?} ids used without a counter"));
        assert!(
            max < counter,
            "{record:?} id {max} is not below its counter {counter}"
        );
    }
    for (product, count) in related_counts {
        assert!(
            count <= MAX_RELATED,
            "product {product} shows {count} related"
        );
    }

    if stored != expected {
        let missing: Vec<_> = expected
            .keys()
            .filter(|key| !stored.contains_key(*key))
            .collect();
        let extra: Vec<_> = stored
            .keys()
            .filter(|key| !expected.contains_key(*key))
            .collect();
        let different: Vec<_> = expected
            .iter()
            .filter(|(key, value)| stored.get(*key).is_some_and(|stored| stored != *value))
            .map(|(key, _)| key)
            .collect();
        panic!(
            "keyspace of {t} is inconsistent\nmissing: {missing:02X?}\nextra: {extra:02X?}\nwrong value: {different:02X?}"
        );
    }
}

/// The posting blocks and document chunks the product families determine.
fn derive_index(
    t: TenantId,
    stored: &BTreeMap<Vec<u8>, Vec<u8>>,
    max_ids: &mut BTreeMap<RecordType, u64>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    // Each product's records, gathered from its family.
    #[derive(Default)]
    struct Family {
        header: Option<stored::ProductHeader>,
        variants: BTreeMap<u64, stored::Variant>,
        price: BTreeMap<u64, stored::Price>,
        stock: BTreeMap<u64, i64>,
        unavailable: BTreeSet<u64>,
        categories: Vec<u64>,
    }
    let mut families: BTreeMap<u64, Family> = BTreeMap::new();
    for (key, value) in stored {
        let mut reader = KeyReader::new(key);
        reader.space().unwrap();
        if reader.u64().unwrap() != RecordType::Product.number() {
            continue;
        }
        let p = reader.u64().unwrap();
        let family = families.entry(p).or_default();
        match ProductKey::decode(t, p, key).unwrap() {
            ProductKey::Header => family.header = Some(stored::decode(value).unwrap()),
            ProductKey::Variant(v) => {
                family.variants.insert(v, stored::decode(value).unwrap());
            }
            ProductKey::Price(v) => {
                family.price.insert(v, stored::decode(value).unwrap());
            }
            ProductKey::Stock(v) => {
                let stock: stored::Stock = stored::decode(value).unwrap();
                family.stock.insert(v, stock.quantity);
            }
            ProductKey::Availability(v) => {
                family.unavailable.insert(v);
            }
            ProductKey::Category(c) => family.categories.push(c),
            ProductKey::Related(_) => {}
        }
    }

    let mut lists: BTreeMap<PostingKey, postings::Postings> = BTreeMap::new();
    let mut term_lists: BTreeMap<(String, TextField), postings::Postings> = BTreeMap::new();
    let mut ranged: Vec<(Field, i128, u64)> = Vec::new();
    let mut owners: BTreeMap<u64, stored::DocumentChunk> = BTreeMap::new();
    let mut documents = BTreeSet::new();
    for (p, family) in families {
        let header = family
            .header
            .expect("a family without a header is caught above");
        for (v, variant) in family.variants {
            let d = variant.document;
            assert_ne!(d, 0, "variant {v} of {p} has no document");
            assert!(documents.insert(d), "document {d} used twice");
            bump(max_ids, RecordType::Documents, d);
            // The packed list, built by hand: offsets, zeros between.
            let owned = &mut owners.entry(d / DOCUMENTS_PER_CHUNK).or_default().products;
            let offset = (d % DOCUMENTS_PER_CHUNK) as usize;
            if owned.len() <= offset {
                owned.resize(offset + 1, 0);
            }
            owned[offset] = p;

            let mut add = |list: PostingKey| {
                lists.entry(list).or_default().insert(d);
            };
            if header.status == stored::Status::Active as i32 {
                add(PostingKey::Active);
            }
            for &category in &family.categories {
                add(PostingKey::Category { category });
            }
            // Text: the product's title and description, the variant's
            // external id, and every text attribute, the variant's winning.
            let mut texts = vec![
                (TextField::Title, header.title.clone()),
                (TextField::Description, header.description.clone()),
                (TextField::Sku, variant.external_id.clone()),
            ];
            for (a, value) in &header.attributes {
                let value = variant.attributes.get(a).unwrap_or(value);
                if let Some(stored::Value::Text(text)) = &value.value {
                    texts.push((TextField::Text, text.clone()));
                }
            }
            for (a, value) in &variant.attributes {
                if let (false, Some(stored::Value::Text(text))) =
                    (header.attributes.contains_key(a), &value.value)
                {
                    texts.push((TextField::Text, text.clone()));
                }
            }
            for (field, text) in texts {
                for term in text::analyze(&text) {
                    term_lists.entry((term, field)).or_default().insert(d);
                }
            }

            // The numbers range filters read: its price and integers.
            let mut numbers: Vec<(Field, i128)> = Vec::new();
            if let Some(price) = family.price.get(&v) {
                let currency = Currency::new(&price.currency).expect("an ISO 4217 code");
                numbers.push((Field::Price { currency }, price.amount_minor.into()));
            }
            if family.price.contains_key(&v)
                && family.stock.get(&v).is_some_and(|&stock| stock > 0)
                && !family.unavailable.contains(&v)
            {
                add(PostingKey::Purchasable);
            }
            // The variant's value of an attribute wins over the product's.
            let attributes = header
                .attributes
                .iter()
                .filter(|(a, _)| !variant.attributes.contains_key(a))
                .chain(&variant.attributes);
            for (&attribute, value) in attributes {
                let values: Vec<u64> = match &value.value {
                    Some(stored::Value::Enum(value)) => vec![*value],
                    Some(stored::Value::EnumSet(set)) => set.values.clone(),
                    Some(stored::Value::Bool(value)) => vec![u64::from(*value)],
                    Some(stored::Value::Integer(value)) => {
                        numbers.push((Field::Integer { attribute }, (*value).into()));
                        vec![]
                    }
                    _ => vec![],
                };
                for value in values {
                    add(PostingKey::Value { attribute, value });
                }
            }
            for (field, value) in numbers {
                add(PostingKey::Band {
                    field,
                    band: band(value),
                });
                add(PostingKey::Wide {
                    field,
                    band: wide_band(value),
                });
                ranged.push((field, value, d));
            }
        }
    }

    let mut derived = Vec::new();
    for (list, documents) in lists {
        for (block, container) in documents.blocks() {
            derived.push((layout::posting(t, &list, block), container.encode()));
        }
    }
    for ((term, field), documents) in term_lists {
        let key = TermKey { field, term };
        for (block, container) in documents.blocks() {
            derived.push((layout::term_posting(t, &key, block), container.encode()));
        }
    }
    for (chunk, owners) in owners {
        derived.push((layout::documents(t, chunk), owners.encode_to_vec()));
    }
    for (field, value, document) in ranged {
        derived.push((layout::range_value(t, field, value, document), Vec::new()));
    }
    derived
}

/// The band of a value, counted the slow way: how many numbers of at most
/// two significant digits (1, …, 9, 10, 11, …, 99, 100, 110, …) are at or
/// below its magnitude, negated for a negative value.
pub(super) fn band(value: i128) -> i64 {
    let magnitude = value.unsigned_abs();
    let mut count = 0;
    let mut step: u128 = 1;
    let mut edge: u128 = 1;
    while edge <= magnitude {
        count += 1;
        if edge == 100 * step - step {
            step *= 10;
            edge = 10 * step;
        } else {
            edge += step;
        }
    }
    if value < 0 { -count } else { count }
}

/// The wide band of a value, counted the slow way: how many of 1, 2, 5,
/// 10, 20, 50, … are at or below its magnitude, negated for a negative
/// value.
pub(super) fn wide_band(value: i128) -> i64 {
    let magnitude = value.unsigned_abs();
    let mut count = 0;
    for decade in 0..=38u32 {
        for lead in [1u128, 2, 5] {
            if lead
                .checked_mul(10u128.pow(decade))
                .is_some_and(|edge| edge <= magnitude)
            {
                count += 1;
            }
        }
    }
    if value < 0 { -count } else { count }
}

fn bump(max: &mut BTreeMap<RecordType, u64>, record: RecordType, id: u64) {
    let entry = max.entry(record).or_default();
    *entry = (*entry).max(id);
}
