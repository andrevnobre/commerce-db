//! The tags a request reports as changed (`Catalog::apply_tracked`).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use storage::MemoryStorage;

use super::*;

/// Applies `ops` as one request and returns the tags it changed.
fn changed(catalog: &Catalog<MemoryStorage>, t: TenantId, ops: Vec<WriteOp>) -> BTreeSet<Tag> {
    static KEY: AtomicU64 = AtomicU64::new(0);
    let request = Request {
        idempotency_key: format!("k{}", KEY.fetch_add(1, Ordering::Relaxed)),
        ops,
    };
    catalog.apply_tracked(t, &request).unwrap().changed
}

fn tags<const N: usize>(tags: [Tag; N]) -> BTreeSet<Tag> {
    BTreeSet::from(tags)
}

fn page(id: &str) -> Tag {
    Tag::Product(id.into())
}

fn card(id: &str) -> Tag {
    Tag::ProductCard(id.into())
}

/// The fixture with p1 (sizes P and M) in camisetas.
fn with_product() -> (Catalog<MemoryStorage>, TenantId) {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.link_category(t, "p1", "camisetas", 5).unwrap();
    (catalog, t)
}

#[test]
fn a_new_product_changes_its_page_and_card() {
    let (catalog, t) = fixture();
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::UpsertProduct(tshirt("p1", &["P"]))],
    );
    assert_eq!(found, tags([page("p1"), card("p1")]));
}

#[test]
fn rewriting_the_same_product_changes_nothing() {
    let (catalog, t) = with_product();
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::UpsertProduct(tshirt("p1", &["P", "M"]))],
    );
    assert_eq!(found, BTreeSet::new());
}

#[test]
fn a_description_changes_the_page_but_not_the_card() {
    let (catalog, t) = with_product();
    let mut input = tshirt("p1", &["P", "M"]);
    input.description = "Now in organic cotton".into();
    let found = changed(&catalog, t, vec![WriteOp::UpsertProduct(input)]);
    assert_eq!(found, tags([page("p1")]));
}

#[test]
fn a_title_or_status_changes_the_card() {
    let (catalog, t) = with_product();
    let mut input = tshirt("p1", &["P", "M"]);
    input.status = Status::Archived;
    let found = changed(&catalog, t, vec![WriteOp::UpsertProduct(input)]);
    assert_eq!(found, tags([page("p1"), card("p1")]));
}

#[test]
fn price_stock_and_availability_change_the_card() {
    let (catalog, t) = with_product();
    for op in [
        WriteOp::SetPrice {
            sku: "p1-P".into(),
            price: brl(3990),
        },
        WriteOp::AdjustStock {
            sku: "p1-P".into(),
            delta: 3,
            allow_negative: false,
        },
        WriteOp::SetAvailability {
            sku: "p1-M".into(),
            available: false,
        },
    ] {
        assert_eq!(
            changed(&catalog, t, vec![op]),
            tags([page("p1"), card("p1")])
        );
    }
}

#[test]
fn a_variant_attribute_changes_the_page_and_a_new_variant_the_card() {
    let (catalog, t) = with_product();
    let mut input = tshirt("p1", &["P", "M"]);
    input.variants[0]
        .attributes
        .insert("care".into(), AttributeValue::Text("Wash cold".into()));
    assert_eq!(
        changed(&catalog, t, vec![WriteOp::UpsertProduct(input)]),
        tags([page("p1")])
    );
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::UpsertProduct(tshirt("p1", &["P", "M", "G"]))],
    );
    // Rewriting the product also drops the care text from p1-P.
    assert_eq!(found, tags([page("p1"), card("p1")]));
}

#[test]
fn linking_changes_the_members_and_the_page_and_a_new_rank_only_the_members() {
    let (catalog, t) = with_product();
    let link = |rank| {
        WriteOp::Link(Link::InCategory {
            product: "p1".into(),
            category: "masculino".into(),
            rank,
        })
    };
    assert_eq!(
        changed(&catalog, t, vec![link(1)]),
        tags([page("p1"), Tag::CategoryMembers("masculino".into())])
    );
    assert_eq!(
        changed(&catalog, t, vec![link(2)]),
        tags([Tag::CategoryMembers("masculino".into())])
    );
}

#[test]
fn deleting_a_product_changes_the_categories_and_blocks_it_was_in() {
    let (catalog, t) = with_product();
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    catalog.link_related(t, "p2", "p1", 0).unwrap();
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::DeleteProduct {
            product: "p1".into(),
        }],
    );
    assert_eq!(
        found,
        tags([
            page("p1"),
            card("p1"),
            Tag::Related("p2".into()),
            Tag::CategoryMembers("camisetas".into()),
        ])
    );
}

#[test]
fn a_category_rank_changes_nothing_shown_and_a_name_its_breadcrumbs() {
    let (catalog, t) = fixture();
    let put = |name: &str, rank| {
        WriteOp::PutCategory(CategoryInput {
            external_id: "masculino".into(),
            name: name.into(),
            slug: "masculino".into(),
            parent: Some("roupas".into()),
            rank,
        })
    };
    assert_eq!(
        changed(&catalog, t, vec![put("MASCULINO", 99)]),
        BTreeSet::new()
    );
    assert_eq!(
        changed(&catalog, t, vec![put("Masculino", 99)]),
        tags([Tag::Category("masculino".into())])
    );
}

#[test]
fn moving_a_category_changes_its_subtree() {
    let (catalog, t) = fixture();
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::MoveCategory {
            category: "masculino".into(),
            parent: None,
        }],
    );
    assert_eq!(
        found,
        tags([
            Tag::Category("masculino".into()),
            Tag::Category("camisetas".into()),
        ])
    );
}

#[test]
fn renaming_an_enum_value_changes_its_attribute() {
    let (catalog, t) = fixture();
    let found = changed(
        &catalog,
        t,
        vec![WriteOp::RenameEnumValue {
            attribute: "size".into(),
            from: "G".into(),
            to: "GG".into(),
        }],
    );
    assert_eq!(found, tags([Tag::Attribute("size".into())]));
}

#[test]
fn a_replay_changes_nothing() {
    let (catalog, t) = with_product();
    let request = Request {
        idempotency_key: "once".into(),
        ops: vec![WriteOp::SetPrice {
            sku: "p1-P".into(),
            price: brl(1000),
        }],
    };
    assert!(
        !catalog
            .apply_tracked(t, &request)
            .unwrap()
            .changed
            .is_empty()
    );
    let replay = catalog.apply_tracked(t, &request).unwrap();
    assert!(replay.ack.replayed);
    assert_eq!(replay.changed, BTreeSet::new());
}
