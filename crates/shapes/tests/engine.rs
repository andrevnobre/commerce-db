//! Materialized answers: kept, dropped by the writes that change them, kept
//! through the writes that do not, bounded per tenant, and computed once
//! for concurrent reads.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use catalog::{
    AttributeKind, AttributeValue, Attributes, Catalog, CategoryInput, Facet, FacetCount,
    FacetQuery, FacetValue, Link, Price, ProductInput, Reader, Request, SearchQuery, Sort, Status,
    Tag, TenantId, VariantInput, WriteOp,
};
use shapes::{
    Budget, Deps, Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, RelatedBlock,
    RelatedParams, SearchProducts, Shape, Stats,
};
use storage::{MemoryStorage, Snapshot};

fn product(id: &str, description: &str, price: u64) -> ProductInput {
    ProductInput {
        external_id: id.into(),
        status: Status::Active,
        title: format!("T-shirt {id}"),
        description: description.into(),
        attributes: Attributes::from([("size".into(), AttributeValue::Enum("G".into()))]),
        variants: vec![VariantInput {
            external_id: format!("{id}-G"),
            attributes: Attributes::new(),
            price: Some(Price {
                amount_minor: price,
                currency: "BRL".into(),
            }),
        }],
    }
}

/// Tenants "acme" and "zeta", each with size G, category camisetas, and
/// p1 and p2 in it.
fn engine(budget: Budget) -> (Engine<MemoryStorage>, TenantId, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let mut tenants = Vec::new();
    for name in ["acme", "zeta"] {
        let t = catalog.create_tenant(name).unwrap();
        catalog
            .define_attribute(t, "size", AttributeKind::Enum)
            .unwrap();
        catalog.add_enum_value(t, "size", "G").unwrap();
        catalog
            .put_category(
                t,
                &CategoryInput {
                    external_id: "camisetas".into(),
                    name: "Camisetas".into(),
                    slug: "camisetas".into(),
                    parent: None,
                    rank: 0,
                },
            )
            .unwrap();
        for (rank, id) in ["p1", "p2"].into_iter().enumerate() {
            catalog
                .put_product(t, &product(id, "Cotton", 1990))
                .unwrap();
            catalog
                .link_category(t, id, "camisetas", rank as u64)
                .unwrap();
        }
        tenants.push(t);
    }
    (Engine::with_budget(catalog, budget), tenants[0], tenants[1])
}

fn request(key: &str, op: WriteOp) -> Request {
    Request {
        idempotency_key: key.into(),
        ops: vec![op],
    }
}

fn listing() -> PageParams {
    PageParams {
        category: "camisetas".into(),
        page: 0,
        size: 10,
    }
}

fn get(
    engine: &Engine<MemoryStorage>,
    t: TenantId,
    id: &str,
) -> Arc<<GetProduct as Shape>::Output> {
    engine
        .answer::<GetProduct>(t, &id.into(), None)
        .unwrap()
        .output
}

fn list(engine: &Engine<MemoryStorage>, t: TenantId) -> Arc<<ListCategoryPage as Shape>::Output> {
    engine
        .answer::<ListCategoryPage>(t, &listing(), None)
        .unwrap()
        .output
}

#[test]
fn a_second_read_is_answered_from_the_kept_answer() {
    let (engine, t, _) = engine(Budget::default());
    let first = get(&engine, t, "p1");
    let second = get(&engine, t, "p1");
    assert!(Arc::ptr_eq(&first, &second));
    let stats = engine.stats();
    assert_eq!((stats.misses, stats.hits, stats.stored), (1, 1, 1));
}

#[test]
fn a_write_drops_the_answers_it_changes_and_keeps_the_others() {
    let (engine, t, _) = engine(Budget::default());
    get(&engine, t, "p1");
    get(&engine, t, "p2");
    list(&engine, t);
    assert_eq!(engine.materialized(t), 3);

    // A new description: p1's page changes; the listing shows no
    // descriptions, and p2 is not touched.
    engine
        .apply(
            t,
            &request("d", WriteOp::UpsertProduct(product("p1", "Linen", 1990))),
        )
        .unwrap();
    assert_eq!(engine.materialized(t), 2);
    assert_eq!(
        get(&engine, t, "p1").as_ref().as_ref().unwrap().description,
        "Linen"
    );

    // A new price: p1's page and the listing that shows its card.
    engine
        .apply(
            t,
            &request(
                "p",
                WriteOp::SetPrice {
                    sku: "p1-G".into(),
                    price: Price {
                        amount_minor: 990,
                        currency: "BRL".into(),
                    },
                },
            ),
        )
        .unwrap();
    assert_eq!(engine.materialized(t), 1); // p2's page
    let page = list(&engine, t);
    let card = &page.as_ref().as_ref().unwrap().products[0];
    assert_eq!(card.price_from.as_ref().unwrap().amount_minor, 990);
    assert_eq!(engine.stats().invalidated, 3);
}

#[test]
fn a_retry_drops_nothing() {
    let (engine, t, _) = engine(Budget::default());
    let set = request(
        "once",
        WriteOp::AdjustStock {
            sku: "p1-G".into(),
            delta: 1,
            allow_negative: false,
        },
    );
    engine.apply(t, &set).unwrap();
    get(&engine, t, "p1");
    assert!(engine.apply(t, &set).unwrap().replayed);
    assert_eq!(engine.materialized(t), 1);
}

#[test]
fn a_write_to_one_tenant_leaves_the_other_alone() {
    let (engine, acme, zeta) = engine(Budget::default());
    get(&engine, zeta, "p1");
    engine
        .apply(
            acme,
            &request(
                "x",
                WriteOp::DeleteProduct {
                    product: "p1".into(),
                },
            ),
        )
        .unwrap();
    assert!(get(&engine, acme, "p1").is_none());
    assert!(get(&engine, zeta, "p1").is_some());
    assert_eq!(engine.stats().invalidated, 0);
}

#[test]
fn each_tenant_has_its_own_budget_and_loses_its_least_recently_read() {
    let (engine, acme, zeta) = engine(Budget {
        answers_per_tenant: 2,
    });
    get(&engine, zeta, "p1");
    get(&engine, acme, "p1");
    get(&engine, acme, "p2");
    get(&engine, acme, "p1"); // p1 is now read more recently than p2
    list(&engine, acme); // pushes out p2
    assert_eq!(engine.materialized(acme), 2);
    assert_eq!(engine.materialized(zeta), 1);
    let before = engine.stats();
    get(&engine, acme, "p1");
    get(&engine, acme, "p2");
    let after = engine.stats();
    assert_eq!(after.hits - before.hits, 1);
    assert_eq!(after.misses - before.misses, 1);
    assert!(after.evicted >= 1);
}

#[test]
fn a_tenants_budget_changes_while_it_runs() {
    let (engine, acme, zeta) = engine(Budget::default());
    get(&engine, zeta, "p1");
    get(&engine, acme, "p1");
    get(&engine, acme, "p2");
    get(&engine, acme, "p1"); // p2 is now the least recently read
    list(&engine, acme);
    assert_eq!(engine.materialized(acme), 3);

    // Down to 2: the least recently read goes, at once.
    engine.set_answer_budget(acme, 2);
    assert_eq!(engine.materialized(acme), 2);
    assert_eq!(engine.tenant_stats(acme).budget, 2);
    assert_eq!(engine.stats().evicted, 1);
    let before = engine.stats();
    get(&engine, acme, "p1");
    assert_eq!(engine.stats().hits - before.hits, 1);

    // 0 drops them all and keeps none; the other tenant keeps its own.
    engine.set_answer_budget(acme, 0);
    assert_eq!(engine.materialized(acme), 0);
    get(&engine, acme, "p1");
    assert_eq!(engine.materialized(acme), 0);
    assert_eq!(engine.materialized(zeta), 1);
    assert_eq!(
        engine.tenant_stats(zeta).budget,
        engine.budget().answers_per_tenant
    );

    // Back up: answers are kept again.
    engine.set_answer_budget(acme, 10);
    get(&engine, acme, "p1");
    assert_eq!(engine.materialized(acme), 1);
}

#[test]
fn a_read_of_ones_own_write_takes_a_kept_answer_the_write_did_not_change() {
    let (engine, t, _) = engine(Budget::default());
    let kept = engine.answer::<GetProduct>(t, &"p2".into(), None).unwrap();
    // A write that does not touch p2 moves the version on; p2's kept page is
    // still right, and is now known to be right at the write's version.
    let ack = engine
        .apply(
            t,
            &request("n", WriteOp::UpsertProduct(product("p3", "New", 100))),
        )
        .unwrap();
    assert!(kept.version < ack.version);
    let again = engine
        .answer::<GetProduct>(t, &"p2".into(), Some(ack.version))
        .unwrap();
    assert!(Arc::ptr_eq(&kept.output, &again.output));
    assert!(again.version >= ack.version);
    assert_eq!(engine.stats().misses, 1);
}

#[test]
fn a_write_through_the_catalog_directly_drops_what_it_changes() {
    let (engine, t, _) = engine(Budget::default());
    let before = list(&engine, t);
    engine
        .catalog()
        .set_price(
            t,
            "p2-G",
            &Price {
                amount_minor: 500,
                currency: "BRL".into(),
            },
        )
        .unwrap();
    let after = list(&engine, t);
    assert!(!Arc::ptr_eq(&before, &after));
    let card = &after.as_ref().as_ref().unwrap().products[1];
    assert_eq!(card.price_from.as_ref().unwrap().amount_minor, 500);
}

#[test]
fn every_write_runs_a_closure_and_reports_its_size() {
    let (engine, t, _) = engine(Budget::default());
    get(&engine, t, "p1");
    list(&engine, t);
    let before = engine.stats();
    engine.catalog().adjust_stock(t, "p1-G", 1, false).unwrap();
    engine
        .catalog()
        .define_attribute(t, "fit", AttributeKind::Text)
        .unwrap();
    let after = engine.stats();
    assert_eq!(after.closures - before.closures, 2);
    assert_eq!(after.invalidated - before.invalidated, 2);
    assert_eq!(after.largest_closure, 2);
}

/// Each writer owns a product and checks, after each of its writes, that a
/// read at the write's version shows it — while the others write and read
/// the same listing.
#[test]
fn concurrent_writers_always_read_their_own_writes() {
    let (engine, t, _) = engine(Budget::default());
    let ids = ["p1", "p2", "q1", "q2"];
    for (rank, id) in ids.iter().enumerate().skip(2) {
        engine
            .catalog()
            .put_product(t, &product(id, "Cotton", 1990))
            .unwrap();
        engine
            .catalog()
            .link_category(t, id, "camisetas", rank as u64)
            .unwrap();
    }
    thread::scope(|scope| {
        for (w, id) in ids.into_iter().enumerate() {
            let engine = &engine;
            scope.spawn(move || {
                for round in 0..50u64 {
                    let amount = 1000 + round;
                    let ack = engine
                        .apply(
                            t,
                            &request(
                                &format!("{w}-{round}"),
                                WriteOp::SetPrice {
                                    sku: format!("{id}-G"),
                                    price: Price {
                                        amount_minor: amount,
                                        currency: "BRL".into(),
                                    },
                                },
                            ),
                        )
                        .unwrap();
                    let page = engine
                        .answer::<GetProduct>(t, &id.into(), Some(ack.version))
                        .unwrap();
                    let shown = page.output.as_ref().as_ref().unwrap().price_from.clone();
                    assert_eq!(shown.unwrap().amount_minor, amount, "{id} page");
                    let listing = engine
                        .answer::<ListCategoryPage>(t, &listing(), Some(ack.version))
                        .unwrap();
                    let card = listing
                        .output
                        .as_ref()
                        .as_ref()
                        .unwrap()
                        .products
                        .iter()
                        .find(|card| card.id == id)
                        .unwrap()
                        .price_from
                        .clone();
                    assert_eq!(card.unwrap().amount_minor, amount, "{id} card");
                }
            });
        }
    });
}

#[test]
fn the_related_block_follows_the_shown_products() {
    let (engine, t, _) = engine(Budget::default());
    engine
        .apply(
            t,
            &request(
                "r",
                WriteOp::Link(Link::RelatedTo {
                    product: "p1".into(),
                    shown: "p2".into(),
                    position: 0,
                }),
            ),
        )
        .unwrap();
    let params = RelatedParams {
        product: "p1".into(),
        limit: 5,
    };
    let block = engine.answer::<RelatedBlock>(t, &params, None).unwrap();
    assert_eq!(block.output.as_ref().as_ref().unwrap().len(), 1);
    let mut hidden = product("p2", "Cotton", 1990);
    hidden.status = Status::Draft;
    engine
        .apply(t, &request("h", WriteOp::UpsertProduct(hidden)))
        .unwrap();
    let block = engine.answer::<RelatedBlock>(t, &params, None).unwrap();
    assert!(block.output.as_ref().as_ref().unwrap().is_empty());
}

/// A shape that takes a while and counts its evaluations.
struct Slow;

static SLOW_RUNS: AtomicUsize = AtomicUsize::new(0);

impl Shape for Slow {
    const NAME: &'static str = "slow";
    type Params = String;
    type Output = Option<String>;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        product: &String,
        deps: &mut Deps,
    ) -> shapes::Result<Self::Output> {
        SLOW_RUNS.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(100));
        deps.add(Tag::ProductCard(product.clone()));
        Ok(reader.product(product)?.map(|product| product.title))
    }
}

#[test]
fn concurrent_reads_of_one_answer_compute_it_once() {
    let (engine, t, _) = engine(Budget::default());
    let answers: Vec<_> = thread::scope(|scope| {
        let readers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| engine.answer::<Slow>(t, &"p1".into(), None).unwrap()))
            .collect();
        readers
            .into_iter()
            .map(|reader| reader.join().unwrap())
            .collect()
    });
    assert_eq!(SLOW_RUNS.load(Ordering::SeqCst), 1);
    assert!(
        answers
            .iter()
            .all(|a| Arc::ptr_eq(&a.output, &answers[0].output))
    );
    let Stats { misses, hits, .. } = engine.stats();
    assert_eq!(misses, 1);
    // The others read the kept answer: those that arrived while it was
    // computed waited for it first, and those that arrived late did not.
    assert_eq!(hits, 7);
}

#[test]
fn an_answer_is_explained_by_its_tags_kept_or_not() {
    let (engine, t, _) = engine(Budget::default());
    let fresh = engine.explain::<GetProduct>(t, &"p1".into()).unwrap();
    assert!(!fresh.kept);
    assert!(fresh.tags.contains(&Tag::Product("p1".into())));
    assert_eq!(engine.materialized(t), 0, "explaining keeps nothing");

    get(&engine, t, "p1");
    let kept = engine.explain::<GetProduct>(t, &"p1".into()).unwrap();
    assert!(kept.kept);
    assert_eq!(kept.tags, fresh.tags);
    assert_eq!(engine.stats().hits, 0, "explaining is not a read");
}

#[test]
fn recent_closures_say_what_each_write_changed_and_dropped() {
    let (engine, t, _) = engine(Budget::default());
    get(&engine, t, "p1");
    list(&engine, t);
    let ack = engine
        .apply(
            t,
            &request(
                "price",
                WriteOp::SetPrice {
                    sku: "p1-G".into(),
                    price: Price {
                        amount_minor: 100,
                        currency: "BRL".into(),
                    },
                },
            ),
        )
        .unwrap();
    let closures = engine.recent_closures(t, 10);
    let latest = &closures[0];
    assert_eq!(latest.version, ack.version);
    assert_eq!(latest.dropped, 2);
    assert!(latest.changed.contains(&Tag::ProductCard("p1".into())));
    assert_eq!(engine.recent_closures(t, 1).len(), 1);

    let stats = engine.tenant_stats(t);
    assert_eq!(stats.kept, 0);
    assert_eq!(stats.budget, Budget::default().answers_per_tenant);
    assert!(stats.remembered >= 2);
}

#[test]
fn only_the_latest_closures_are_kept() {
    let (engine, t, _) = engine(Budget::default());
    for i in 0..shapes::RECENT_CLOSURES + 5 {
        engine.catalog().adjust_stock(t, "p1-G", 1, false).unwrap();
        let _ = i;
    }
    let closures = engine.recent_closures(t, usize::MAX);
    assert_eq!(closures.len(), shapes::RECENT_CLOSURES);
    assert!(
        closures.windows(2).all(|w| w[0].version > w[1].version),
        "newest first"
    );
}

#[test]
fn facet_counts_are_computed_on_every_read_and_never_stale() {
    let (engine, t, _) = engine(Budget::default());
    let query = FacetQuery {
        category: "camisetas".into(),
        filters: vec![],
        facets: vec![Facet::Values {
            attribute: "size".into(),
        }],
        only_purchasable: false,
    };
    let counts = |at_least| {
        engine
            .answer::<FacetCountsShape>(t, &query, at_least)
            .unwrap()
            .output
            .as_ref()
            .clone()
            .unwrap()
    };
    assert_eq!(counts(None).total, 2);
    assert_eq!(counts(None).total, 2);
    let stats = engine.stats();
    assert_eq!((stats.computed, stats.misses, stats.stored), (2, 0, 0));
    assert_eq!(engine.materialized(t), 0);

    // Read right after the ack: the write is in the counts.
    let ack = engine
        .apply(
            t,
            &request(
                "k1",
                WriteOp::DeleteProduct {
                    product: "p1".into(),
                },
            ),
        )
        .unwrap();
    let after = counts(Some(ack.version));
    assert_eq!(after.total, 1);
    assert_eq!(
        after.facets[0],
        [FacetCount {
            value: FacetValue::Value("G".into()),
            products: 1
        }]
    );
}

#[test]
fn searches_are_computed_on_every_read_and_see_a_write_at_once() {
    let (engine, t, _) = engine(Budget::default());
    let query = SearchQuery {
        text: "t-shirt ".into(),
        category: None,
        filters: vec![],
        facets: vec![],
        only_purchasable: false,
        sort: Sort::PriceLowest {
            currency: "BRL".into(),
        },
        page: 0,
        size: 10,
    };
    let search = |at_least| {
        engine
            .answer::<SearchProducts>(t, &query, at_least)
            .unwrap()
            .output
            .as_ref()
            .clone()
            .unwrap()
    };
    let first = search(None);
    assert_eq!(first.total, 2);
    assert_eq!(engine.materialized(t), 0);

    // A new price reorders the results as soon as the write is acknowledged.
    let ack = engine
        .apply(
            t,
            &request(
                "k1",
                WriteOp::SetPrice {
                    sku: "p2-G".into(),
                    price: Price {
                        amount_minor: 990,
                        currency: "BRL".into(),
                    },
                },
            ),
        )
        .unwrap();
    let after = search(Some(ack.version));
    let ids: Vec<&str> = after.products.iter().map(|card| card.id.as_str()).collect();
    assert_eq!(ids, ["p2", "p1"]);
    assert_eq!(engine.stats().computed, 2);
}

#[test]
fn write_to_visible_is_kept_per_tenant_from_when_the_write_arrived() {
    let (engine, acme, zeta) = engine(Budget::default());
    assert_eq!(engine.tenant_stats(acme).write_to_visible, None);
    let price = |key: &str, amount| {
        request(
            key,
            WriteOp::SetPrice {
                sku: "p1-G".into(),
                price: Price {
                    amount_minor: amount,
                    currency: "BRL".into(),
                },
            },
        )
    };
    // Arrived 50 ms ago: the wait before the engine counts.
    let received = Instant::now() - Duration::from_millis(50);
    engine
        .apply_received(acme, &price("a", 100), received)
        .unwrap();
    engine.apply(acme, &price("b", 200)).unwrap();
    // A retry applies nothing, so it is not a write to be seen.
    engine.apply(acme, &price("b", 200)).unwrap();

    let seen = engine.tenant_stats(acme).write_to_visible.unwrap();
    assert_eq!(seen.count(), 2);
    assert!(seen.max() >= Duration::from_millis(50));
    assert_eq!(engine.tenant_stats(zeta).write_to_visible, None);
}
