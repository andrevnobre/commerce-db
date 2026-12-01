//! The attribute index, case by case. `check` derives the whole index from
//! the catalog after each test; these say what it should hold.

use std::collections::BTreeSet;

use postings::Postings;
use storage::{MemoryStorage, Storage, WriteBatch};

use super::*;
use crate::index::PostingKey;
use crate::layout::{self, ProductKey};
use crate::stored;

/// The posting list of `attribute` = `value`.
fn value(
    catalog: &Catalog<MemoryStorage>,
    t: TenantId,
    attribute: &str,
    value: &str,
) -> PostingKey {
    let view = catalog.read(t).unwrap().view;
    let attribute = view
        .get::<stored::IdRef>(&layout::attribute_by_name(t, attribute))
        .unwrap()
        .unwrap()
        .id;
    let value = match value {
        "true" => 1,
        "false" => 0,
        name => {
            view.get::<stored::IdRef>(&layout::attribute_value_by_name(t, attribute, name))
                .unwrap()
                .unwrap()
                .id
        }
    };
    PostingKey::Value { attribute, value }
}

/// The external ids of the products with a document in every list.
fn matching(catalog: &Catalog<MemoryStorage>, t: TenantId, lists: &[PostingKey]) -> Vec<String> {
    let view = catalog.read(t).unwrap().view;
    let mut documents: Option<Postings> = None;
    for list in lists {
        let list = view.postings(list).unwrap();
        documents = Some(match documents {
            Some(documents) => documents.intersection(&list),
            None => list,
        });
    }
    let products = view.products_of(&documents.unwrap_or_default()).unwrap();
    let mut ids: Vec<String> = products
        .iter()
        .map(|product| view.header(product).unwrap().external_id)
        .collect();
    ids.sort();
    ids
}

fn stock(catalog: &Catalog<MemoryStorage>, t: TenantId, sku: &str, quantity: i64) {
    catalog.adjust_stock(t, sku, quantity, true).unwrap();
}

#[test]
fn filters_match_variants_not_products() {
    let (catalog, t) = fixture();
    // p1 comes as a polyester P and a cotton M: no polyester M exists.
    let mut p1 = tshirt("p1", &["P", "M"]);
    p1.variants[0].attributes.insert(
        "material".into(),
        AttributeValue::EnumSet(BTreeSet::from(["polyester".into()])),
    );
    catalog.put_product(t, &p1).unwrap();
    catalog.put_product(t, &tshirt("p2", &["M"])).unwrap();

    let polyester = value(&catalog, t, "material", "polyester");
    let cotton = value(&catalog, t, "material", "cotton");
    let (p, m) = (
        value(&catalog, t, "size", "P"),
        value(&catalog, t, "size", "M"),
    );
    assert_eq!(matching(&catalog, t, &[polyester, p]), ["p1"]);
    assert!(matching(&catalog, t, &[polyester, m]).is_empty());
    assert_eq!(matching(&catalog, t, &[cotton, m]), ["p1", "p2"]);
    // Product attributes reach every variant.
    assert_eq!(
        matching(&catalog, t, &[value(&catalog, t, "vegan", "true")]),
        ["p1", "p2"]
    );
    assert!(matching(&catalog, t, &[value(&catalog, t, "vegan", "false")]).is_empty());
    check(&catalog, t);
}

#[test]
fn renaming_a_value_leaves_the_index_alone() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["G"])).unwrap();
    let before = value(&catalog, t, "size", "G");
    catalog.rename_enum_value(t, "size", "G", "GG").unwrap();
    // Values are indexed by id: the list is the same one, under its new name.
    assert_eq!(value(&catalog, t, "size", "GG"), before);
    assert_eq!(matching(&catalog, t, &[before]), ["p1"]);
    check(&catalog, t);
}

#[test]
fn active_follows_the_product_status() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P", "M"]);
    p1.status = Status::Draft;
    catalog.put_product(t, &p1).unwrap();
    assert!(matching(&catalog, t, &[PostingKey::Active]).is_empty());

    p1.status = Status::Active;
    catalog.put_product(t, &p1).unwrap();
    assert_eq!(matching(&catalog, t, &[PostingKey::Active]), ["p1"]);
    assert_eq!(
        catalog
            .read(t)
            .unwrap()
            .view
            .postings(&PostingKey::Active)
            .unwrap()
            .len(),
        2
    );

    p1.status = Status::Archived;
    catalog.put_product(t, &p1).unwrap();
    assert!(matching(&catalog, t, &[PostingKey::Active]).is_empty());
    check(&catalog, t);
}

#[test]
fn purchasable_needs_stock_availability_and_a_price() {
    let (catalog, t) = fixture();
    let mut p1 = tshirt("p1", &["P", "M"]);
    p1.variants[1].price = None;
    catalog.put_product(t, &p1).unwrap();
    let purchasable = || {
        catalog
            .read(t)
            .unwrap()
            .view
            .postings(&PostingKey::Purchasable)
            .unwrap()
            .len()
    };
    assert_eq!(purchasable(), 0, "nothing in stock");

    stock(&catalog, t, "p1-P", 2);
    stock(&catalog, t, "p1-M", 2);
    assert_eq!(purchasable(), 1, "M has no price");

    catalog.set_price(t, "p1-M", &brl(3990)).unwrap();
    assert_eq!(purchasable(), 2);

    catalog.set_availability(t, "p1-M", false).unwrap();
    assert_eq!(purchasable(), 1, "M is withdrawn");
    catalog.set_availability(t, "p1-M", true).unwrap();

    stock(&catalog, t, "p1-P", -1);
    assert_eq!(purchasable(), 2, "one P left");
    stock(&catalog, t, "p1-P", -1);
    assert_eq!(purchasable(), 1, "P sold out");
    stock(&catalog, t, "p1-P", -1);
    assert_eq!(purchasable(), 1, "oversold is still sold out");
    check(&catalog, t);
}

#[test]
fn a_stock_change_that_stays_positive_writes_no_index_key() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    stock(&catalog, t, "p1-P", 5);
    let index_keys = |delta: i64| {
        catalog
            .write(t, |tx| {
                crate::products::adjust_stock(tx, "p1-P", delta, true)?;
                crate::index::update(tx)?;
                let keys = tx
                    .view
                    .pending()
                    .filter(|(key, _)| {
                        matches!(
                            layout::TenantKey::decode(t, key),
                            Ok(layout::TenantKey::Other)
                        ) && layout::decode_posting(t, key).is_ok()
                    })
                    .count();
                Ok(keys)
            })
            .unwrap()
    };
    assert_eq!(index_keys(-1), 0, "5 to 4 stays purchasable");
    assert_eq!(index_keys(-4), 1, "4 to 0 leaves the purchasable list");
    assert_eq!(index_keys(3), 1, "0 to 3 joins it again");
    check(&catalog, t);
}

#[test]
fn deleted_variants_and_products_leave_the_index_and_their_numbers_are_not_reused() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    let active = || {
        catalog
            .read(t)
            .unwrap()
            .view
            .postings(&PostingKey::Active)
            .unwrap()
    };
    let first: Vec<u64> = active().iter().collect();
    assert_eq!(first, [1, 2, 3]);

    // Dropping a variant drops its document.
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    assert_eq!(active().iter().collect::<Vec<_>>(), [1, 3]);

    // A deleted and recreated product gets new numbers.
    catalog.delete_product(t, "p2").unwrap();
    assert_eq!(active().iter().collect::<Vec<_>>(), [1]);
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    assert_eq!(active().iter().collect::<Vec<_>>(), [1, 4]);
    check(&catalog, t);

    catalog.delete_product(t, "p1").unwrap();
    catalog.delete_product(t, "p2").unwrap();
    assert!(active().is_empty());
    // Nothing of the index is left behind.
    let view = catalog.read(t).unwrap().view;
    for record in [
        crate::record::RecordType::Postings,
        crate::record::RecordType::Documents,
    ] {
        assert!(
            view.is_empty(&layout::all_of(t, record)).unwrap(),
            "{record:?}"
        );
    }
    check(&catalog, t);
}

#[test]
fn a_dense_list_becomes_a_bitmap_and_back() {
    let (catalog, t) = fixture();
    let count = postings::ARRAY_MAX as u64 + 10;
    for n in 0..count {
        catalog
            .put_product(t, &tshirt(&format!("p{n}"), &["M"]))
            .unwrap();
    }
    let block = |catalog: &Catalog<MemoryStorage>| {
        let key = layout::posting(t, &PostingKey::Active, 0);
        catalog.read(t).unwrap().view.raw(&key).unwrap().unwrap()
    };
    assert_eq!(block(&catalog)[0], 2, "a bitmap past the array limit");
    assert_eq!(
        matching(&catalog, t, &[PostingKey::Active]).len() as u64,
        count
    );
    check(&catalog, t);

    for n in 0..20 {
        catalog.delete_product(t, &format!("p{n}")).unwrap();
    }
    assert_eq!(block(&catalog)[0], 1, "an array again below it");
    check(&catalog, t);
}

#[test]
fn a_variant_written_before_the_index_is_refused() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    // Rewrite the variant as M1 wrote it: no document number.
    let product = catalog
        .read(t)
        .unwrap()
        .view
        .product_id("p1")
        .unwrap()
        .unwrap();
    let key = ProductKey::Variant(1).encode(t, product);
    let mut variant: stored::Variant =
        stored::decode(&catalog.read(t).unwrap().view.raw(&key).unwrap().unwrap()).unwrap();
    variant.document = 0;
    let mut batch = WriteBatch::new();
    batch
        .put(key, prost::Message::encode_to_vec(&variant))
        .unwrap();
    catalog.storage().write(batch).unwrap();

    let error = catalog.set_price(t, "p1-P", &brl(100)).unwrap_err();
    assert!(
        matches!(&error, Error::Corruption(message) if message.contains("loaded again")),
        "{error}"
    );
}
