//! The built-in shapes against a small storefront.

use std::collections::BTreeSet;

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Link, Price, ProductInput,
    Request, Status, TenantId, VariantInput, WriteOp,
};
use shapes::{
    CategoryRef, Error, GetProduct, ListCategoryPage, PageParams, RelatedBlock, RelatedParams,
    answer, answer_from,
};
use storage::MemoryStorage;

fn brl(amount_minor: u64) -> Price {
    Price {
        amount_minor,
        currency: "BRL".into(),
    }
}

fn size(value: &str) -> Attributes {
    Attributes::from([("size".into(), AttributeValue::Enum(value.into()))])
}

/// A t-shirt with sizes P (19.90) and M (29.90), and stock 3 of each.
fn tshirt(catalog: &Catalog<MemoryStorage>, t: TenantId, id: &str, status: Status) {
    catalog
        .put_product(
            t,
            &ProductInput {
                external_id: id.into(),
                status,
                title: format!("T-shirt {id}"),
                description: "Cotton".into(),
                attributes: Attributes::from([
                    ("size".into(), AttributeValue::Enum("G".into())),
                    (
                        "material".into(),
                        AttributeValue::EnumSet(BTreeSet::from(["cotton".into()])),
                    ),
                ]),
                variants: [("P", 1990), ("M", 2990)]
                    .map(|(s, price)| VariantInput {
                        external_id: format!("{id}-{s}"),
                        attributes: size(s),
                        price: Some(brl(price)),
                    })
                    .into(),
            },
        )
        .unwrap();
    for s in ["P", "M"] {
        catalog
            .adjust_stock(t, &format!("{id}-{s}"), 3, false)
            .unwrap();
    }
}

fn category(catalog: &Catalog<MemoryStorage>, t: TenantId, id: &str, parent: Option<&str>) {
    catalog
        .put_category(
            t,
            &CategoryInput {
                external_id: id.into(),
                name: id.to_uppercase(),
                slug: id.into(),
                parent: parent.map(Into::into),
                rank: 0,
            },
        )
        .unwrap();
}

/// Tenant "acme": sizes, materials, roupas > camisetas, and t-shirt p1 in
/// camisetas.
fn storefront() -> (Catalog<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("acme").unwrap();
    catalog
        .define_attribute(t, "size", AttributeKind::Enum)
        .unwrap();
    for s in ["P", "M", "G"] {
        catalog.add_enum_value(t, "size", s).unwrap();
    }
    catalog
        .define_attribute(t, "material", AttributeKind::EnumSet)
        .unwrap();
    catalog.add_enum_value(t, "material", "cotton").unwrap();
    category(&catalog, t, "roupas", None);
    category(&catalog, t, "camisetas", Some("roupas"));
    tshirt(&catalog, t, "p1", Status::Active);
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    (catalog, t)
}

fn crumb(id: &str) -> CategoryRef {
    CategoryRef {
        id: id.into(),
        name: id.to_uppercase(),
        slug: id.into(),
    }
}

fn page(category: &str, page: u32, size: u32) -> PageParams {
    PageParams {
        category: category.into(),
        page,
        size,
    }
}

fn ids(cards: &[shapes::ProductCard]) -> Vec<&str> {
    cards.iter().map(|card| card.id.as_str()).collect()
}

#[test]
fn a_product_page_merges_attributes_and_decides_what_can_be_bought() {
    let (catalog, t) = storefront();
    let view = answer::<GetProduct, _>(&catalog, t, &"p1".into(), None)
        .unwrap()
        .output
        .unwrap();
    assert_eq!(view.title, "T-shirt p1");
    assert_eq!(
        view.breadcrumbs,
        [vec![crumb("roupas"), crumb("camisetas")]]
    );
    // The variant's size overrides the product's; the material is inherited.
    let p = &view.variants[0];
    assert_eq!(p.attributes["size"], AttributeValue::Enum("P".into()));
    assert!(p.attributes.contains_key("material"));
    assert!(p.purchasable && view.purchasable);
    assert_eq!(view.price_from, Some(brl(1990)));

    // Sold out, withdrawn, or without a price: not purchasable. The price
    // shown moves to what can still be bought.
    catalog.adjust_stock(t, "p1-P", -3, false).unwrap();
    let view = answer::<GetProduct, _>(&catalog, t, &"p1".into(), None)
        .unwrap()
        .output
        .unwrap();
    assert!(!view.variants[0].purchasable && view.variants[1].purchasable);
    assert_eq!(view.price_from, Some(brl(2990)));
    catalog.set_availability(t, "p1-M", false).unwrap();
    let view = answer::<GetProduct, _>(&catalog, t, &"p1".into(), None)
        .unwrap()
        .output
        .unwrap();
    assert!(!view.purchasable);
    assert_eq!(
        view.price_from,
        Some(brl(1990)),
        "a sold-out product still shows a price"
    );
}

#[test]
fn hidden_and_missing_products_have_no_page() {
    let (catalog, t) = storefront();
    tshirt(&catalog, t, "draft", Status::Draft);
    tshirt(&catalog, t, "old", Status::Archived);
    for id in ["draft", "old", "nope"] {
        let answer = answer::<GetProduct, _>(&catalog, t, &id.into(), None).unwrap();
        assert_eq!(answer.output, None, "{id}");
    }
}

#[test]
fn listing_pages_count_only_visible_products_by_rank() {
    let (catalog, t) = storefront();
    // p1 is in at rank 1; add 7 more, with drafts in between.
    for (i, rank) in [5, 3, 9, 2, 7, 4, 8].into_iter().enumerate() {
        let id = format!("q{i}");
        let status = if i % 3 == 0 {
            Status::Draft
        } else {
            Status::Active
        };
        tshirt(&catalog, t, &id, status);
        catalog.link_category(t, &id, "camisetas", rank).unwrap();
    }
    // q0, q3 and q6 are drafts. Active, by rank: p1 (1), q1 (3), q5 (4),
    // q4 (7), q2 (9).
    let pages: Vec<_> = (0..3)
        .map(|n| {
            answer::<ListCategoryPage, _>(&catalog, t, &page("camisetas", n, 2), None)
                .unwrap()
                .output
                .unwrap()
        })
        .collect();
    assert_eq!(ids(&pages[0].products), ["p1", "q1"]);
    assert_eq!(ids(&pages[1].products), ["q5", "q4"]);
    assert_eq!(ids(&pages[2].products), ["q2"]);
    assert!(pages[0].has_next && pages[1].has_next && !pages[2].has_next);
    assert_eq!(pages[0].breadcrumb, [crumb("roupas"), crumb("camisetas")]);
    assert_eq!(pages[0].products[0].price_from, Some(brl(1990)));

    let past_the_end = answer::<ListCategoryPage, _>(&catalog, t, &page("camisetas", 3, 2), None)
        .unwrap()
        .output
        .unwrap();
    assert!(past_the_end.products.is_empty() && !past_the_end.has_next);

    // Members are direct: roupas lists nothing of camisetas.
    let parent = answer::<ListCategoryPage, _>(&catalog, t, &page("roupas", 0, 10), None)
        .unwrap()
        .output
        .unwrap();
    assert!(parent.products.is_empty());
}

#[test]
fn listing_walks_past_many_batches() {
    let (catalog, t) = storefront();
    for i in 0..300 {
        let id = format!("m{i:03}");
        tshirt(&catalog, t, &id, Status::Active);
        catalog.link_category(t, &id, "camisetas", 10 + i).unwrap();
    }
    let last = answer::<ListCategoryPage, _>(&catalog, t, &page("camisetas", 3, 100), None)
        .unwrap()
        .output
        .unwrap();
    // 301 products: p1, then m000..m299; page 3 holds only m299.
    assert_eq!(ids(&last.products), ["m299"]);
    assert!(!last.has_next);
}

#[test]
fn listing_parameters_are_checked() {
    let (catalog, t) = storefront();
    for size in [0, shapes::MAX_PAGE_SIZE + 1] {
        assert!(matches!(
            answer::<ListCategoryPage, _>(&catalog, t, &page("camisetas", 0, size), None),
            Err(Error::Invalid(_))
        ));
    }
    let missing = answer::<ListCategoryPage, _>(&catalog, t, &page("nope", 0, 10), None).unwrap();
    assert_eq!(missing.output, None);
}

#[test]
fn related_blocks_follow_the_merchants_order_and_skip_hidden_products() {
    let (catalog, t) = storefront();
    for (id, status) in [
        ("r1", Status::Active),
        ("r2", Status::Draft),
        ("r3", Status::Active),
        ("r4", Status::Active),
    ] {
        tshirt(&catalog, t, id, status);
    }
    for (shown, position) in [("r4", 4), ("r1", 1), ("r3", 3), ("r2", 2)] {
        catalog.link_related(t, "p1", shown, position).unwrap();
    }
    let related = |limit| {
        answer::<RelatedBlock, _>(
            &catalog,
            t,
            &RelatedParams {
                product: "p1".into(),
                limit,
            },
            None,
        )
        .unwrap()
        .output
    };
    assert_eq!(ids(&related(10).unwrap()), ["r1", "r3", "r4"]);
    assert_eq!(ids(&related(2).unwrap()), ["r1", "r3"]);
    let of_hidden = answer::<RelatedBlock, _>(
        &catalog,
        t,
        &RelatedParams {
            product: "r2".into(),
            limit: 10,
        },
        None,
    )
    .unwrap();
    assert_eq!(of_hidden.output, None);
    assert!(matches!(
        answer::<RelatedBlock, _>(
            &catalog,
            t,
            &RelatedParams {
                product: "p1".into(),
                limit: 0
            },
            None
        ),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn an_answer_reads_one_snapshot_and_reports_its_version() {
    let (catalog, t) = storefront();
    let reader = catalog.read(t).unwrap();

    // A write lands after the snapshot was taken.
    let ack = catalog
        .apply(
            t,
            &Request {
                idempotency_key: "delete-then-link".into(),
                ops: vec![
                    WriteOp::DeleteProduct {
                        product: "p1".into(),
                    },
                    WriteOp::Link(Link::InCategory {
                        product: "p1".into(),
                        category: "camisetas".into(),
                        rank: 0,
                    }),
                ],
            },
        )
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(ack, catalog::Error::Op { index: 1, .. }),
        "nothing applied"
    );
    let ack = catalog
        .apply(
            t,
            &Request {
                idempotency_key: "delete".into(),
                ops: vec![WriteOp::DeleteProduct {
                    product: "p1".into(),
                }],
            },
        )
        .unwrap();

    // The old snapshot still answers consistently, from before the delete,
    // and says so: it cannot promise to see the delete.
    let before =
        answer_from::<ListCategoryPage, _>(&reader, &page("camisetas", 0, 10), None).unwrap();
    assert_eq!(ids(&before.output.unwrap().products), ["p1"]);
    assert!(!reader.sees(ack.version).unwrap());
    assert!(matches!(
        answer_from::<GetProduct, _>(&reader, &"p1".into(), Some(ack.version)),
        Err(Error::NotYetVisible)
    ));

    // A fresh answer sees it, and its version is at least the ack's.
    let after = answer::<GetProduct, _>(&catalog, t, &"p1".into(), Some(ack.version)).unwrap();
    assert_eq!(after.output, None);
    assert!(catalog.read(t).unwrap().sees(after.version).unwrap());
    assert_ne!(before.version, after.version);
}
