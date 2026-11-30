//! The inspection reads: tenants, records by kind, and a record's keys.

use super::*;
use crate::{RecordKind, RecordSummary};

#[test]
fn tenants_are_listed_by_name() {
    let (catalog, t) = fixture();
    let other = catalog.create_tenant("zeta").unwrap();
    let tenants = catalog.tenants().unwrap();
    assert_eq!(
        tenants,
        vec![("acme".to_owned(), t), ("zeta".to_owned(), other)]
    );
}

#[test]
fn records_are_listed_by_id_a_page_at_a_time() {
    let (catalog, t) = fixture();
    for id in ["p3", "p1", "p2"] {
        catalog.put_product(t, &tshirt(id, &["P", "M"])).unwrap();
    }
    let reader = catalog.read(t).unwrap();
    let first = reader.records(RecordKind::Product, None, 2).unwrap();
    assert_eq!(
        first,
        vec![
            RecordSummary {
                id: "p1".into(),
                label: "T-shirt p1".into(),
                detail: "active, 2 variants".into(),
            },
            RecordSummary {
                id: "p2".into(),
                label: "T-shirt p2".into(),
                detail: "active, 2 variants".into(),
            },
        ]
    );
    let rest = reader.records(RecordKind::Product, Some("p2"), 2).unwrap();
    assert_eq!(
        rest.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["p3"]
    );

    let categories = reader.records(RecordKind::Category, None, 10).unwrap();
    let described: Vec<_> = categories
        .iter()
        .map(|c| (c.id.as_str(), c.detail.as_str()))
        .collect();
    assert_eq!(
        described,
        [
            ("camisetas", "in masculino, rank 10"),
            ("masculino", "in roupas, rank 10"),
            ("roupas", "root, rank 10"),
        ]
    );
    let attributes = reader.records(RecordKind::Attribute, None, 10).unwrap();
    assert!(
        attributes
            .iter()
            .any(|a| a.id == "weight" && a.label == "integer, scale 2")
    );
}

#[test]
fn a_products_keys_include_its_family_and_the_indexes_that_point_to_it() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    catalog.link_category(t, "p1", "camisetas", 4).unwrap();
    catalog.link_related(t, "p2", "p1", 0).unwrap();
    catalog.adjust_stock(t, "p1-P", 3, false).unwrap();

    let entries = catalog
        .read(t)
        .unwrap()
        .raw(RecordKind::Product, "p1")
        .unwrap()
        .unwrap();
    let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
    let n = t.get();
    for expected in [
        format!("(t{n}, Product, 1)"),
        format!("(t{n}, Product, 1, Variant, 1)"),
        format!("(t{n}, Product, 1, Variant, 1, Price)"),
        format!("(t{n}, Product, 1, Variant, 1, Stock)"),
        format!("(t{n}, Product, 1, Category, 3)"),
        format!("(t{n}, ProductByExternalId, \"p1\")"),
        format!("(t{n}, VariantByExternalId, \"p1-P\")"),
        format!("(t{n}, CategoryMembers, 3, 4, 1)"),
        format!("(t{n}, RelatedToRev, 1, 2)"),
    ] {
        assert!(
            keys.contains(&expected.as_str()),
            "{expected} not in {keys:#?}"
        );
    }
    let stock = entries.iter().find(|e| e.key.ends_with("Stock)")).unwrap();
    assert!(stock.value.contains("quantity: 3"), "{}", stock.value);
    let header = entries
        .iter()
        .find(|e| e.key == format!("(t{n}, Product, 1)"))
        .unwrap();
    assert!(header.value.contains("T-shirt p1"), "{}", header.value);

    assert!(
        catalog
            .read(t)
            .unwrap()
            .raw(RecordKind::Product, "nope")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_category_and_an_attribute_show_their_keys() {
    let (catalog, t) = fixture();
    let n = t.get();
    let reader = catalog.read(t).unwrap();
    let category = reader
        .raw(RecordKind::Category, "masculino")
        .unwrap()
        .unwrap();
    let keys: Vec<&str> = category.iter().map(|e| e.key.as_str()).collect();
    assert!(
        keys.contains(&format!("(t{n}, CategoryTree, 1, 2)").as_str()),
        "{keys:#?}"
    );
    assert!(
        keys.contains(&format!("(t{n}, CategoryChildren, 1, 10, 2)").as_str()),
        "{keys:#?}"
    );

    let size = reader.raw(RecordKind::Attribute, "size").unwrap().unwrap();
    let keys: Vec<&str> = size.iter().map(|e| e.key.as_str()).collect();
    assert!(
        keys.contains(&format!("(t{n}, Attribute, 1, Value, 3)").as_str()),
        "{keys:#?}"
    );
    assert!(
        keys.contains(&format!("(t{n}, AttributeValueByName, 1, \"G\")").as_str()),
        "{keys:#?}"
    );
    let g = size.iter().find(|e| e.key.ends_with("Value, 3)")).unwrap();
    assert!(g.value.contains("\"G\""), "{}", g.value);
}
