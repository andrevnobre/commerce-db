use std::collections::BTreeSet;
use std::sync::Arc;
use std::thread;

use storage::{LogStorage, LsmStorage, MemoryStorage, Storage};

use super::*;
use crate::layout;
use crate::stored;
use crate::{Tenant, TenantSettings, TenantStatus};

fn ids(categories: &[Category]) -> Vec<&str> {
    categories.iter().map(|c| c.external_id.as_str()).collect()
}

// ---- Tenants ----------------------------------------------------------------

#[test]
fn tenants_are_named_and_isolated() {
    let catalog = Catalog::new(MemoryStorage::new());
    let acme = catalog.create_tenant("acme").unwrap();
    let globex = catalog.create_tenant("globex").unwrap();
    assert_ne!(acme, globex);
    assert_eq!(catalog.tenant("acme").unwrap(), Some(acme));
    assert_eq!(catalog.tenant("initech").unwrap(), None);
    assert!(matches!(
        catalog.create_tenant("acme"),
        Err(Error::AlreadyExists(_))
    ));

    // The same external ids in two tenants are two products.
    for t in [acme, globex] {
        schema(&catalog, t);
    }
    catalog.put_product(acme, &tshirt("p1", &["P"])).unwrap();
    let mut other = tshirt("p1", &["M"]);
    other.title = "Globex shirt".into();
    catalog.put_product(globex, &other).unwrap();
    assert_eq!(
        catalog.product(acme, "p1").unwrap().unwrap().title,
        "T-shirt p1"
    );
    assert_eq!(
        catalog.product(globex, "p1").unwrap().unwrap().title,
        "Globex shirt"
    );
    catalog.delete_product(acme, "p1").unwrap();
    assert!(catalog.product(globex, "p1").unwrap().is_some());
    check(&catalog, acme);
    check(&catalog, globex);
}

// ---- Attributes -------------------------------------------------------------

#[test]
fn tenant_settings_change_and_take_config_versions() {
    let catalog = Catalog::new(MemoryStorage::new());
    assert_eq!(catalog.config_version().unwrap(), 0);
    let acme = catalog.create_tenant("acme").unwrap();
    catalog.create_tenant("globex").unwrap();
    assert_eq!(catalog.config_version().unwrap(), 2);

    let created = catalog.tenant_record("acme").unwrap().unwrap();
    assert_eq!(
        created,
        Tenant {
            id: acme,
            name: "acme".into(),
            status: TenantStatus::Active,
            settings: TenantSettings::default(),
            changed_at: 1,
        }
    );
    assert_eq!(catalog.tenant_record("initech").unwrap(), None);

    let set = TenantSettings {
        max_answers: Some(50),
        ..TenantSettings::default()
    };
    let changed = catalog.set_tenant_settings("acme", set).unwrap();
    assert_eq!((changed.settings, changed.changed_at), (set, 3));
    // The same settings again change nothing, and take no version.
    let again = catalog.set_tenant_settings("acme", set).unwrap();
    assert_eq!(again, changed);
    assert_eq!(catalog.config_version().unwrap(), 3);

    let suspended = catalog
        .set_tenant_status("acme", TenantStatus::Suspended)
        .unwrap();
    assert_eq!(
        (suspended.status, suspended.settings, suspended.changed_at),
        (TenantStatus::Suspended, set, 4)
    );
    // Replacing the settings keeps the status: unset goes to the default.
    let reset = catalog
        .set_tenant_settings("acme", TenantSettings::default())
        .unwrap();
    assert_eq!(
        (reset.status, reset.settings, reset.changed_at),
        (TenantStatus::Suspended, TenantSettings::default(), 5)
    );
    assert_eq!(catalog.tenant_record("acme").unwrap().unwrap(), reset);
    // The other tenant is untouched.
    assert_eq!(
        catalog.tenant_record("globex").unwrap().unwrap().changed_at,
        2
    );

    assert!(matches!(
        catalog.set_tenant_settings("initech", set),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        catalog.set_tenant_status("initech", TenantStatus::Active),
        Err(Error::NotFound(_))
    ));
    let too_many = TenantSettings {
        max_answers: Some(crate::MAX_ANSWERS_SETTING + 1),
        ..TenantSettings::default()
    };
    assert!(matches!(
        catalog.set_tenant_settings("acme", too_many),
        Err(Error::Invalid(_))
    ));
    // A quota of 0 would refuse everything: suspend the tenant instead.
    for bad in [
        TenantSettings {
            max_write_rate: Some(0),
            ..TenantSettings::default()
        },
        TenantSettings {
            max_stored_bytes: Some(crate::MAX_STORED_BYTES_SETTING + 1),
            ..TenantSettings::default()
        },
    ] {
        assert!(matches!(
            catalog.set_tenant_settings("acme", bad),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(catalog.config_version().unwrap(), 5);
}

#[test]
fn a_tenant_record_from_before_settings_reads_as_active() {
    let catalog = Catalog::new(MemoryStorage::new());
    let acme = catalog.create_tenant("acme").unwrap();
    // The value as every version before #82 wrote it: a name alone.
    let mut batch = storage::WriteBatch::new();
    batch
        .put(
            layout::tenant(acme),
            prost::Message::encode_to_vec(&stored::Name {
                name: "acme".into(),
            }),
        )
        .unwrap();
    catalog.storage().write(batch).unwrap();

    let record = catalog.tenant_record("acme").unwrap().unwrap();
    assert_eq!(
        (record.status, record.settings, record.changed_at),
        (TenantStatus::Active, TenantSettings::default(), 0)
    );
    let changed = catalog
        .set_tenant_status("acme", TenantStatus::Suspended)
        .unwrap();
    assert_eq!((changed.name.as_str(), changed.changed_at), ("acme", 2));
}

#[test]
fn a_tenant_with_the_old_range_bands_is_refused_on_open() {
    let catalog = Catalog::new(MemoryStorage::new());
    catalog.create_tenant("new").unwrap();
    catalog.check_index_format().unwrap();
    // As every version before #139 wrote it (no index format), and as
    // #139 did before its wide bands (1).
    for (name, format) in [("old", 0), ("unwide", 1)] {
        let old = catalog.create_tenant(name).unwrap();
        let mut record: stored::TenantRecord = catalog
            .view(keys::Space::System)
            .unwrap()
            .get(&layout::tenant(old))
            .unwrap()
            .unwrap();
        let write = |record: &stored::TenantRecord| {
            let mut batch = storage::WriteBatch::new();
            batch
                .put(layout::tenant(old), prost::Message::encode_to_vec(record))
                .unwrap();
            catalog.storage().write(batch).unwrap();
        };
        let current = record.index_format;
        record.index_format = format;
        write(&record);
        match catalog.check_index_format() {
            Err(Error::Invalid(message)) => {
                assert!(
                    message.contains(&format!("\"{name}\""))
                        && message.contains("load the data again"),
                    "{message}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        record.index_format = current;
        write(&record);
        catalog.check_index_format().unwrap();
    }
}

#[test]
fn tenant_settings_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let set = TenantSettings {
        max_answers: Some(7),
        max_answer_bytes: Some(1 << 22),
        max_write_rate: Some(50),
        max_stored_bytes: Some(1 << 20),
    };
    let before = {
        let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
        catalog.create_tenant("acme").unwrap();
        catalog.set_tenant_settings("acme", set).unwrap();
        catalog
            .set_tenant_status("acme", TenantStatus::Suspended)
            .unwrap()
    };
    let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
    assert_eq!(catalog.tenant_record("acme").unwrap().unwrap(), before);
    assert_eq!(catalog.config_version().unwrap(), 3);
    // The counter goes on from where it was.
    catalog.create_tenant("globex").unwrap();
    assert_eq!(catalog.config_version().unwrap(), 4);
}

#[test]
fn attribute_schemas_only_grow() {
    let (catalog, t) = fixture();
    // Declaring again with the same kind is a no-op; another kind is refused.
    catalog
        .define_attribute(t, "size", AttributeKind::Enum)
        .unwrap();
    assert!(is_invalid(catalog.define_attribute(
        t,
        "size",
        AttributeKind::Text
    )));
    assert!(is_invalid(catalog.define_attribute(
        t,
        "weight",
        AttributeKind::Integer { scale: 3 }
    )));
    assert!(is_invalid(catalog.define_attribute(
        t,
        "volume",
        AttributeKind::Integer { scale: 19 }
    )));
    // Enum values: adding twice is a no-op; only enums have values.
    catalog.add_enum_value(t, "size", "M").unwrap();
    assert!(is_invalid(catalog.add_enum_value(t, "vegan", "yes")));
    assert_eq!(
        catalog.attribute(t, "size").unwrap().unwrap(),
        AttributeDef {
            name: "size".into(),
            kind: AttributeKind::Enum,
            values: vec!["P".into(), "M".into(), "G".into()],
        }
    );
    assert_eq!(catalog.attribute(t, "colour").unwrap(), None);
    check(&catalog, t);
}

#[test]
fn renaming_an_enum_value_renames_it_on_every_product() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["M"])).unwrap();
    catalog.rename_enum_value(t, "size", "M", "Médio").unwrap();
    let product = catalog.product(t, "p1").unwrap().unwrap();
    assert_eq!(
        product.variants[0].attributes["size"],
        AttributeValue::Enum("Médio".into())
    );
    assert!(matches!(
        catalog.rename_enum_value(t, "size", "P", "G"),
        Err(Error::AlreadyExists(_))
    ));
    assert!(is_invalid(catalog.rename_enum_value(t, "size", "M", "X")));
    check(&catalog, t);
}

#[test]
fn attribute_values_are_checked_against_the_schema() {
    let (catalog, t) = fixture();
    let with = |name: &str, value: AttributeValue| {
        let mut product = tshirt("p1", &["P"]);
        product.attributes.insert(name.into(), value);
        catalog.put_product(t, &product)
    };
    assert!(is_invalid(with(
        "colour",
        AttributeValue::Text("red".into())
    )));
    assert!(is_invalid(with("size", AttributeValue::Text("P".into()))));
    assert!(is_invalid(with("size", AttributeValue::Enum("XXL".into()))));
    assert!(is_invalid(with(
        "material",
        AttributeValue::EnumSet(BTreeSet::from(["silk".into()]))
    )));
    assert!(
        catalog.product(t, "p1").unwrap().is_none(),
        "nothing written"
    );

    with("weight", AttributeValue::Integer(150)).unwrap();
    with("care", AttributeValue::Text("cold wash".into())).unwrap();
    let product = catalog.product(t, "p1").unwrap().unwrap();
    assert_eq!(
        product.attributes["care"],
        AttributeValue::Text("cold wash".into())
    );
    check(&catalog, t);
}

// ---- Products ---------------------------------------------------------------

#[test]
fn a_product_reads_back_as_written() {
    let (catalog, t) = fixture();
    let input = tshirt("p1", &["P", "M"]);
    catalog.put_product(t, &input).unwrap();
    let product = catalog.product(t, "p1").unwrap().unwrap();
    assert_eq!(product.external_id, "p1");
    assert_eq!(product.status, Status::Active);
    assert_eq!(product.attributes, input.attributes);
    assert_eq!(product.variants.len(), 2);
    for (variant, input) in product.variants.iter().zip(&input.variants) {
        assert_eq!(variant.external_id, input.external_id);
        assert_eq!(variant.attributes, input.attributes);
        assert_eq!(variant.price, input.price);
        assert_eq!(variant.stock, 0);
    }
    assert!(product.categories.is_empty() && product.related.is_empty());
    assert_eq!(catalog.product(t, "p2").unwrap(), None);
    check(&catalog, t);
}

#[test]
fn rewriting_a_product_matches_variants_by_external_id() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.set_price(t, "p1-M", &brl(3990)).unwrap();
    catalog.adjust_stock(t, "p1-M", 5, true).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();

    // Drop P, keep M without a price, add G.
    let mut input = tshirt("p1", &["M", "G"]);
    input.variants[0].price = None;
    input.title = "Renamed".into();
    catalog.put_product(t, &input).unwrap();

    let product = catalog.product(t, "p1").unwrap().unwrap();
    assert_eq!(product.title, "Renamed");
    let skus: Vec<_> = product
        .variants
        .iter()
        .map(|v| v.external_id.as_str())
        .collect();
    assert_eq!(skus, ["p1-M", "p1-G"], "kept variants keep their place");
    assert_eq!(product.variants[0].price, Some(brl(3990)), "price kept");
    assert_eq!(product.variants[0].stock, 5, "stock kept");
    assert_eq!(product.categories.len(), 1, "edges kept");

    // The dropped SKU is free again.
    let mut p2 = tshirt("p2", &["X"]);
    p2.variants[0].external_id = "p1-P".into();
    p2.variants[0].attributes.clear();
    catalog.put_product(t, &p2).unwrap();
    check(&catalog, t);
}

#[test]
fn product_input_is_validated() {
    let (catalog, t) = fixture();
    assert!(is_invalid(catalog.put_product(t, &tshirt("p1", &[]))));
    assert!(is_invalid(
        catalog.put_product(t, &tshirt("p1", &["P", "P"]))
    ));
    assert!(is_invalid(
        catalog.put_product(t, &tshirt(&"x".repeat(257), &["P"]))
    ));
    assert!(is_invalid(catalog.put_product(t, &tshirt("", &["P"]))));
    let mut bad_price = tshirt("p1", &["P"]);
    bad_price.variants[0].price = Some(Price {
        amount_minor: 1,
        currency: "real".into(),
    });
    assert!(is_invalid(catalog.put_product(t, &bad_price)));

    // A SKU belongs to one product.
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let mut thief = tshirt("p2", &["P"]);
    thief.variants[0].external_id = "p1-P".into();
    assert!(matches!(
        catalog.put_product(t, &thief),
        Err(Error::AlreadyExists(_))
    ));
    check(&catalog, t);
}

#[test]
fn prices_and_stock_are_per_variant() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.set_price(t, "p1-P", &brl(1000)).unwrap();
    assert_eq!(catalog.adjust_stock(t, "p1-P", 10, true).unwrap(), 10);
    assert_eq!(catalog.adjust_stock(t, "p1-P", -3, true).unwrap(), 7);
    assert_eq!(catalog.adjust_stock(t, "p1-M", -1, true).unwrap(), -1);
    assert!(is_invalid(catalog.adjust_stock(t, "p1-M", i64::MIN, true)));
    assert!(matches!(
        catalog.adjust_stock(t, "nope", 1, true),
        Err(Error::NotFound(_))
    ));
    let product = catalog.product(t, "p1").unwrap().unwrap();
    assert_eq!(product.variants[0].price, Some(brl(1000)));
    assert_eq!(product.variants[0].stock, 7);
    assert_eq!(product.variants[1].price, Some(brl(4990)));
    assert_eq!(product.variants[1].stock, -1);
    check(&catalog, t);
}

#[test]
fn a_summary_is_the_products_card_part() {
    let (catalog, t) = fixture();
    let mut input = tshirt("p1", &["P", "M", "G"]);
    input.description = "long".into();
    input.variants[2].price = None;
    catalog.put_product(t, &input).unwrap();
    catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
    catalog.link_related(t, "p1", "p2", 0).unwrap();
    category(&catalog, t, "c", None, 0);
    catalog.link_category(t, "p1", "c", 3).unwrap();
    catalog.adjust_stock(t, "p1-P", 4, true).unwrap();
    catalog.set_availability(t, "p1-M", false).unwrap();
    let reader = catalog.read(t).unwrap();
    let product = reader.product("p1").unwrap().unwrap();
    let summary = reader.summary("p1").unwrap().unwrap();
    assert_eq!(summary, product.summary());
    assert_eq!(summary.variants[0].stock, 4);
    assert!(!summary.variants[1].available);
    assert_eq!(summary.variants[2].price, None);
    assert_eq!(reader.summary("nope").unwrap(), None);
}

#[test]
fn deleting_a_product_removes_every_edge_to_and_from_it() {
    let (catalog, t) = fixture();
    for id in ["p1", "p2", "p3"] {
        catalog.put_product(t, &tshirt(id, &["P", "M"])).unwrap();
    }
    catalog.adjust_stock(t, "p1-P", 3, true).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    catalog.link_category(t, "p1", "masculino", 1).unwrap();
    catalog.link_related(t, "p1", "p2", 1).unwrap();
    catalog.link_related(t, "p3", "p1", 1).unwrap();

    catalog.delete_product(t, "p1").unwrap();
    assert_eq!(catalog.product(t, "p1").unwrap(), None);
    assert!(
        catalog
            .product(t, "p3")
            .unwrap()
            .unwrap()
            .related
            .is_empty()
    );
    assert!(catalog.shown_by(t, "p2").unwrap().is_empty());
    let page = catalog.category_members(t, "camisetas", None, 10).unwrap();
    assert!(page.members.is_empty());
    assert!(matches!(
        catalog.delete_product(t, "p1"),
        Err(Error::NotFound(_))
    ));
    // The SKUs are free; check() also proves no key of p1 is left behind.
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    check(&catalog, t);
}

// ---- Categories -------------------------------------------------------------

#[test]
fn the_tree_answers_breadcrumbs_children_and_subtrees() {
    let (catalog, t) = fixture();
    category(&catalog, t, "feminino", Some("roupas"), 5);
    category(&catalog, t, "calcas", Some("masculino"), 20);

    let crumbs = catalog.breadcrumb(t, "camisetas").unwrap();
    assert_eq!(ids(&crumbs), ["roupas", "masculino", "camisetas"]);
    assert_eq!(crumbs[2].depth, 3);
    assert_eq!(crumbs[2].parent.as_deref(), Some("masculino"));
    assert_eq!(crumbs[0].parent, None);

    assert_eq!(ids(&catalog.children(t, None).unwrap()), ["roupas"]);
    assert_eq!(
        ids(&catalog.children(t, Some("roupas")).unwrap()),
        ["feminino", "masculino"],
        "by rank"
    );
    assert_eq!(
        ids(&catalog.subtree(t, "masculino").unwrap()),
        ["masculino", "camisetas", "calcas"]
    );
    assert_eq!(catalog.subtree(t, "roupas").unwrap().len(), 5);

    // Changing the rank reorders the siblings.
    let mut feminino = CategoryInput {
        external_id: "feminino".into(),
        name: "Feminino".into(),
        slug: "fem".into(),
        parent: Some("roupas".into()),
        rank: 50,
    };
    catalog.put_category(t, &feminino).unwrap();
    assert_eq!(
        ids(&catalog.children(t, Some("roupas")).unwrap()),
        ["masculino", "feminino"]
    );
    assert_eq!(
        catalog.category(t, "feminino").unwrap().unwrap().slug,
        "fem"
    );
    // But not the parent.
    feminino.parent = None;
    assert!(is_invalid(catalog.put_category(t, &feminino)));
    check(&catalog, t);
}

#[test]
fn moving_a_category_moves_its_subtree() {
    let (catalog, t) = fixture();
    category(&catalog, t, "moda", None, 1);
    category(&catalog, t, "regatas", Some("camisetas"), 1);

    catalog.move_category(t, "masculino", Some("moda")).unwrap();
    assert_eq!(
        ids(&catalog.breadcrumb(t, "regatas").unwrap()),
        ["moda", "masculino", "camisetas", "regatas"]
    );
    assert!(catalog.children(t, Some("roupas")).unwrap().is_empty());
    assert_eq!(ids(&catalog.subtree(t, "moda").unwrap()).len(), 4);

    // To the roots and back.
    catalog.move_category(t, "camisetas", None).unwrap();
    assert_eq!(catalog.category(t, "regatas").unwrap().unwrap().depth, 2);
    catalog
        .move_category(t, "camisetas", Some("roupas"))
        .unwrap();

    // Never under itself or its descendants.
    assert!(is_invalid(catalog.move_category(
        t,
        "camisetas",
        Some("camisetas")
    )));
    assert!(is_invalid(catalog.move_category(
        t,
        "camisetas",
        Some("regatas")
    )));
    // Moving to the same parent changes nothing.
    catalog
        .move_category(t, "camisetas", Some("roupas"))
        .unwrap();
    check(&catalog, t);
}

#[test]
fn the_tree_is_at_most_16_deep() {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("acme").unwrap();
    category(&catalog, t, "c1", None, 0);
    for depth in 2..=MAX_CATEGORY_DEPTH {
        category(
            &catalog,
            t,
            &format!("c{depth}"),
            Some(&format!("c{}", depth - 1)),
            0,
        );
    }
    let too_deep = CategoryInput {
        external_id: "c17".into(),
        name: String::new(),
        slug: String::new(),
        parent: Some("c16".into()),
        rank: 0,
    };
    assert!(is_invalid(catalog.put_category(t, &too_deep)));
    // A move that would push the subtree below 16 is refused too.
    category(&catalog, t, "other", None, 0);
    category(&catalog, t, "other2", Some("other"), 0);
    assert!(is_invalid(catalog.move_category(t, "c2", Some("other2"))));
    catalog.move_category(t, "c2", None).unwrap();
    check(&catalog, t);
}

#[test]
fn deleting_a_category_needs_it_to_be_a_leaf() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    catalog.link_category(t, "p1", "camisetas", 1).unwrap();
    assert!(is_invalid(catalog.delete_category(t, "masculino")));
    catalog.delete_category(t, "camisetas").unwrap();
    assert_eq!(catalog.category(t, "camisetas").unwrap(), None);
    assert!(
        catalog
            .product(t, "p1")
            .unwrap()
            .unwrap()
            .categories
            .is_empty()
    );
    catalog.delete_category(t, "masculino").unwrap();
    check(&catalog, t);
}

#[test]
fn category_members_page_by_rank() {
    let (catalog, t) = fixture();
    for (id, rank) in [("a", 30), ("b", 10), ("c", 20), ("d", 10), ("e", 40)] {
        catalog.put_product(t, &tshirt(id, &["P"])).unwrap();
        catalog.link_category(t, id, "camisetas", rank).unwrap();
    }
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = catalog.category_members(t, "camisetas", after, 2).unwrap();
        seen.extend(page.members.into_iter().map(|m| (m.product, m.rank)));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    let expected = [("b", 10), ("d", 10), ("c", 20), ("a", 30), ("e", 40)]
        .map(|(id, rank)| (id.to_owned(), rank));
    assert_eq!(seen, expected, "ties in creation order");

    // A new rank moves the product, and only one entry remains.
    catalog.link_category(t, "e", "camisetas", 1).unwrap();
    let page = catalog.category_members(t, "camisetas", None, 10).unwrap();
    assert_eq!(page.members[0].product, "e");
    assert_eq!(page.members.len(), 5);
    assert_eq!(page.next, None);

    assert!(catalog.unlink_category(t, "e", "camisetas").unwrap());
    assert!(!catalog.unlink_category(t, "e", "camisetas").unwrap());
    check(&catalog, t);
}

// ---- Related products -------------------------------------------------------

#[test]
fn related_blocks_keep_their_order_and_their_reverse() {
    let (catalog, t) = fixture();
    for id in ["p1", "p2", "p3", "p4"] {
        catalog.put_product(t, &tshirt(id, &["P"])).unwrap();
    }
    catalog.link_related(t, "p1", "p3", 2).unwrap();
    catalog.link_related(t, "p1", "p2", 1).unwrap();
    catalog.link_related(t, "p4", "p2", 1).unwrap();
    assert_eq!(
        catalog.product(t, "p1").unwrap().unwrap().related,
        ["p2", "p3"]
    );
    assert_eq!(catalog.shown_by(t, "p2").unwrap(), ["p1", "p4"]);

    catalog.link_related(t, "p1", "p3", 0).unwrap();
    assert_eq!(
        catalog.product(t, "p1").unwrap().unwrap().related,
        ["p3", "p2"]
    );

    assert!(is_invalid(catalog.link_related(t, "p1", "p1", 0)));
    assert!(matches!(
        catalog.link_related(t, "p1", "nope", 0),
        Err(Error::NotFound(_))
    ));
    assert!(catalog.unlink_related(t, "p4", "p2").unwrap());
    assert!(!catalog.unlink_related(t, "p4", "p2").unwrap());
    assert_eq!(catalog.shown_by(t, "p2").unwrap(), ["p1"]);
    check(&catalog, t);
}

#[test]
fn a_related_block_shows_at_most_100() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("main", &["P"])).unwrap();
    for i in 0..=MAX_RELATED {
        let id = format!("r{i}");
        catalog.put_product(t, &tshirt(&id, &["P"])).unwrap();
        let linked = catalog.link_related(t, "main", &id, i as u64);
        assert_eq!(linked.is_ok(), i < MAX_RELATED, "link {i}");
    }
    // Moving one already shown is still allowed.
    catalog.link_related(t, "main", "r0", 500).unwrap();
    check(&catalog, t);
}

// ---- Ids, durability, concurrency ------------------------------------------

#[test]
fn ids_survive_a_reopen_and_are_never_reused() {
    ids_survive_a_reopen(|dir| LogStorage::open(dir).unwrap());
    ids_survive_a_reopen(|dir| LsmStorage::open(dir).unwrap());
}

fn ids_survive_a_reopen<S: Storage>(open: impl Fn(&std::path::Path) -> S) {
    let dir = tempfile::tempdir().unwrap();
    let product_id = |catalog: &Catalog<S>, t, id: &str| {
        let key = layout::product_by_external_id(t, id);
        let value = catalog.storage().get(&key).unwrap().unwrap();
        stored::decode::<stored::IdRef>(&value).unwrap().id
    };

    let (t, first) = {
        let catalog = Catalog::new(open(dir.path()));
        let t = catalog.create_tenant("acme").unwrap();
        schema(&catalog, t);
        catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
        catalog.put_product(t, &tshirt("p2", &["P"])).unwrap();
        let second = product_id(&catalog, t, "p2");
        catalog.delete_product(t, "p2").unwrap();
        (t, second)
    };

    let catalog = Catalog::new(open(dir.path()));
    assert_eq!(catalog.tenant("acme").unwrap(), Some(t));
    assert!(catalog.product(t, "p1").unwrap().is_some());
    catalog.put_product(t, &tshirt("p3", &["P"])).unwrap();
    assert!(
        product_id(&catalog, t, "p3") > first,
        "deleted id not reused"
    );
    let globex = catalog.create_tenant("globex").unwrap();
    assert!(globex > t);
    check(&catalog, t);
}

#[test]
fn concurrent_writers_to_one_tenant_get_distinct_ids() {
    let (catalog, t) = fixture();
    let catalog = Arc::new(catalog);
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let catalog = Arc::clone(&catalog);
            thread::spawn(move || {
                for i in 0..25 {
                    let id = format!("t{thread}-{i}");
                    catalog.put_product(t, &tshirt(&id, &["P", "M"])).unwrap();
                    catalog.link_category(t, &id, "camisetas", i).unwrap();
                    catalog
                        .adjust_stock(t, &format!("{id}-P"), 1, true)
                        .unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let page = catalog
        .category_members(t, "camisetas", None, 1000)
        .unwrap();
    assert_eq!(page.members.len(), 200);
    check(&catalog, t);
}

/// Hears every write's version, to check they come in order.
#[derive(Default)]
struct Versions(std::sync::Mutex<Vec<crate::Version>>);

impl crate::Observer for Versions {
    fn written(&self, _: TenantId, _: &BTreeSet<crate::Tag>, version: crate::Version) {
        self.0.lock().unwrap().push(version);
    }
}

/// #136: a tenant's lock is released before the sync, and the next write
/// reads the earlier ones from the batches in flight. Writes that read
/// before they write — a stock change adds to the stock it reads — must
/// still all count, the observer must hear every version once and in
/// order, and all of it must be durable.
#[test]
fn concurrent_writers_to_one_tenant_read_the_writes_in_flight() {
    let dir = tempfile::TempDir::new().unwrap();
    let versions = Arc::new(Versions::default());
    let t = {
        let mut catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
        catalog.set_observer(Arc::clone(&versions) as Arc<dyn crate::Observer>);
        let t = catalog.create_tenant("acme").unwrap();
        super::schema(&catalog, t);
        super::category(&catalog, t, "camisetas", None, 10);
        catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
        let catalog = Arc::new(catalog);
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let catalog = Arc::clone(&catalog);
                thread::spawn(move || {
                    for i in 0..60 {
                        catalog.adjust_stock(t, "p1-P", 1, true).unwrap();
                        if i % 10 == 0 {
                            // Index entries too, so scans read in flight.
                            let id = format!("t{thread}-{i}");
                            catalog.put_product(t, &tshirt(&id, &["P"])).unwrap();
                            catalog.link_category(t, &id, "camisetas", i).unwrap();
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(catalog.adjust_stock(t, "p1-P", 0, true).unwrap(), 480);
        let members = catalog
            .category_members(t, "camisetas", None, 1000)
            .unwrap();
        assert_eq!(members.members.len(), 48);
        check(&catalog, t);
        t
    };
    let heard = versions.0.lock().unwrap().clone();
    assert!(
        heard.windows(2).all(|pair| pair[0] <= pair[1]),
        "the observer heard the writes out of order"
    );
    let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
    assert_eq!(catalog.adjust_stock(t, "p1-P", 0, true).unwrap(), 480);
    check(&catalog, t);
}
