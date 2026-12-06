//! Requests through `Catalog::apply`: atomic, ordered, idempotent.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use keys::Key;
use storage::{KeyRange, MemoryStorage, Snapshot, Storage};

use super::*;
use crate::record::RecordType;
use crate::writes::{GC_PER_WRITE, fingerprint};
use crate::{Clock, Error};

/// A clock the test moves by hand.
#[derive(Clone, Default)]
struct ManualClock(Arc<AtomicU64>);

impl ManualClock {
    fn advance(&self, by: Duration) {
        self.0.fetch_add(by.as_secs(), Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

fn request(key: &str, ops: Vec<WriteOp>) -> Request {
    Request {
        idempotency_key: key.into(),
        ops,
    }
}

fn stock(sku: &str, delta: i64, allow_negative: bool) -> WriteOp {
    WriteOp::AdjustStock {
        sku: sku.into(),
        delta,
        allow_negative,
    }
}

fn in_category(product: &str, category: &str, rank: u64) -> WriteOp {
    WriteOp::Link(Link::InCategory {
        product: product.into(),
        category: category.into(),
        rank,
    })
}

fn stock_of(catalog: &Catalog<impl Storage>, t: TenantId, sku: &str) -> i64 {
    catalog
        .product(t, sku.rsplit_once('-').unwrap().0)
        .unwrap()
        .unwrap()
        .variants
        .into_iter()
        .find(|v| v.external_id == sku)
        .unwrap()
        .stock
}

/// The operation index and cause of a failed request.
fn failed_op(result: crate::Result<Ack>) -> (usize, Error) {
    match result {
        Err(Error::Op { index, source }) => (index, *source),
        other => panic!("expected an operation failure, got {other:?}"),
    }
}

fn idempotency_records(catalog: &Catalog<impl Storage>, t: TenantId) -> usize {
    let prefix = Key::tenant(t)
        .u64(RecordType::Idempotency.number())
        .finish();
    catalog
        .storage()
        .snapshot()
        .unwrap()
        .scan(&KeyRange::prefix(prefix), storage::Direction::Forward)
        .count()
}

/// Every key and value of the storage, to show that something changed
/// nothing.
fn everything(catalog: &Catalog<impl Storage>) -> Vec<(storage::Bytes, storage::Bytes)> {
    catalog
        .storage()
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), storage::Direction::Forward)
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_request_applies_in_order_and_sees_its_own_writes() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let ack = catalog
        .apply(
            t,
            &request(
                "k1",
                vec![
                    WriteOp::DefineAttribute {
                        name: "colour".into(),
                        kind: AttributeKind::Enum,
                    },
                    WriteOp::AddEnumValue {
                        attribute: "colour".into(),
                        value: "red".into(),
                    },
                    WriteOp::UpsertProduct({
                        let mut p = tshirt("p9", &["P"]);
                        p.attributes
                            .insert("colour".into(), AttributeValue::Enum("red".into()));
                        p
                    }),
                    WriteOp::PutCategory(CategoryInput {
                        external_id: "promo".into(),
                        name: "Promo".into(),
                        slug: "promo".into(),
                        parent: None,
                        rank: 1,
                    }),
                    in_category("p9", "promo", 1),
                    WriteOp::Link(Link::RelatedTo {
                        product: "p9".into(),
                        shown: "p1".into(),
                        position: 1,
                    }),
                    stock("p9-P", 5, false),
                ],
            ),
        )
        .unwrap();
    assert_eq!(
        ack.results,
        [
            OpResult::Done,
            OpResult::Done,
            OpResult::Created,
            OpResult::Done,
            OpResult::Done,
            OpResult::Done,
            OpResult::Stock(5),
        ]
    );
    assert!(!ack.replayed);
    let product = catalog.product(t, "p9").unwrap().unwrap();
    assert_eq!(product.categories[0].category, "promo");
    assert_eq!(product.related, ["p1"]);
    assert_eq!(product.variants[0].stock, 5);
    check(&catalog, t);
}

#[test]
fn a_failed_operation_fails_the_whole_request() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let before = everything(&catalog);

    // The link comes before the product it names: order matters.
    let (index, cause) = failed_op(catalog.apply(
        t,
        &request(
            "k1",
            vec![
                WriteOp::SetPrice {
                    sku: "p1-P".into(),
                    price: brl(1),
                },
                in_category("p2", "camisetas", 1),
                WriteOp::UpsertProduct(tshirt("p2", &["P"])),
            ],
        ),
    ));
    assert_eq!(index, 1);
    assert!(matches!(cause, Error::NotFound(_)));
    assert_eq!(
        everything(&catalog),
        before,
        "nothing applied, nothing kept"
    );

    assert!(is_invalid(catalog.apply(t, &request("k1", vec![]))));
    assert!(is_invalid(
        catalog.apply(t, &request("", vec![stock("p1-P", 1, false)]))
    ));
}

#[test]
fn a_retry_returns_the_original_outcome_and_applies_nothing() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    catalog.adjust_stock(t, "p1-P", 10, false).unwrap();

    let sale = request("order-1", vec![stock("p1-P", -1, false)]);
    let first = catalog.apply(t, &sale).unwrap();
    assert_eq!(first.results, [OpResult::Stock(9)]);
    let before = everything(&catalog);

    let retry = catalog.apply(t, &sale).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.results, first.results);
    assert!(retry.version.0 >= first.version.0);
    assert_eq!(everything(&catalog), before);
    assert_eq!(stock_of(&catalog, t, "p1-P"), 9, "sold once");

    // The same key for other operations is a client bug, and refused.
    assert!(matches!(
        catalog.apply(t, &request("order-1", vec![stock("p1-P", -2, false)])),
        Err(Error::IdempotencyConflict(_))
    ));
    assert_eq!(everything(&catalog), before);
    check(&catalog, t);
}

#[test]
fn a_failed_request_can_be_retried_once_its_cause_is_fixed() {
    let (catalog, t) = fixture();
    let link = request("k1", vec![in_category("p1", "camisetas", 1)]);
    assert!(catalog.apply(t, &link).is_err());
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let ack = catalog.apply(t, &link).unwrap();
    assert!(!ack.replayed, "failures are not kept");
    check(&catalog, t);
}

#[test]
fn keys_expire_after_the_window_and_are_collected() {
    let clock = ManualClock::default();
    clock.advance(Duration::from_secs(1_000_000));
    let catalog = Catalog::with_clock(MemoryStorage::new(), clock.clone());
    let t = catalog.create_tenant("acme").unwrap();
    schema(&catalog, t);
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();

    let restock = request("restock", vec![stock("p1-P", 1, false)]);
    catalog.apply(t, &restock).unwrap();
    clock.advance(IDEMPOTENCY_WINDOW - Duration::from_secs(1));
    assert!(
        catalog.apply(t, &restock).unwrap().replayed,
        "inside the window"
    );
    clock.advance(Duration::from_secs(1));
    assert!(
        !catalog.apply(t, &restock).unwrap().replayed,
        "after the window"
    );
    assert_eq!(stock_of(&catalog, t, "p1-P"), 2);
    check(&catalog, t);

    // 40 keys expire together; each request collects up to 16 of them.
    for i in 0..40 {
        catalog
            .apply(
                t,
                &request(&format!("old-{i}"), vec![stock("p1-P", 1, false)]),
            )
            .unwrap();
    }
    clock.advance(IDEMPOTENCY_WINDOW);
    let mut expected: usize = 41; // the 40, plus "restock" from the last window
    for i in 0..4 {
        catalog
            .apply(
                t,
                &request(&format!("new-{i}"), vec![stock("p1-P", 1, false)]),
            )
            .unwrap();
        expected = expected.saturating_sub(GC_PER_WRITE);
        assert_eq!(idempotency_records(&catalog, t), expected + i + 1);
        check(&catalog, t);
    }
}

#[test]
fn stock_decreases_may_not_go_below_zero_unless_allowed() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    catalog.adjust_stock(t, "p1-P", 2, false).unwrap();
    catalog.adjust_stock(t, "p1-M", 1, false).unwrap();
    let before = everything(&catalog);

    // A checkout of two items, one short: neither is taken.
    let (index, cause) = failed_op(catalog.apply(
        t,
        &request(
            "checkout",
            vec![stock("p1-P", -1, false), stock("p1-M", -2, false)],
        ),
    ));
    assert_eq!(index, 1);
    match cause {
        Error::InsufficientStock { sku, stock } => assert_eq!((sku.as_str(), stock), ("p1-M", 1)),
        other => panic!("{other:?}"),
    }
    assert_eq!(everything(&catalog), before);

    // A correction may go below zero, and an increase always applies.
    assert_eq!(catalog.adjust_stock(t, "p1-M", -3, true).unwrap(), -2);
    assert_eq!(catalog.adjust_stock(t, "p1-M", 1, false).unwrap(), -1);
    check(&catalog, t);
}

#[test]
fn availability_is_per_variant_and_absent_means_available() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P", "M"])).unwrap();
    let available = |sku: &str| {
        catalog
            .product(t, "p1")
            .unwrap()
            .unwrap()
            .variants
            .into_iter()
            .find(|v| v.external_id == sku)
            .unwrap()
            .available
    };
    assert!(available("p1-P"));
    catalog.set_availability(t, "p1-P", false).unwrap();
    assert!(!available("p1-P") && available("p1-M"));
    check(&catalog, t);
    catalog.set_availability(t, "p1-P", true).unwrap();
    assert!(available("p1-P"));

    // Dropping the variant drops its availability; check() proves it.
    catalog.set_availability(t, "p1-M", false).unwrap();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    check(&catalog, t);
}

#[test]
fn versions_grow_and_round_trip_as_bytes() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let a = catalog
        .apply(t, &request("a", vec![stock("p1-P", 1, false)]))
        .unwrap()
        .version;
    let b = catalog
        .apply(t, &request("b", vec![stock("p1-P", 1, false)]))
        .unwrap()
        .version;
    assert_eq!(b.0, a.0 + 1);
    let history = catalog.history(t).unwrap();
    assert_eq!(
        Version::from_bytes(&b.to_bytes(history), history).unwrap(),
        b
    );
    assert!(Version::from_bytes(&[0xFF], history).is_err());
    // A token from before #85: field 1 alone.
    assert!(matches!(
        Version::from_bytes(&[0x08, 0x05], history),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_tenants_versions_count_only_its_own_writes() {
    let (catalog, acme) = fixture();
    let globex = catalog.create_tenant("globex").unwrap();
    schema(&catalog, globex);
    catalog.put_product(acme, &tshirt("p1", &["P"])).unwrap();
    catalog.put_product(globex, &tshirt("g1", &["P"])).unwrap();
    let write = |t, key: &str| {
        catalog
            .apply(
                t,
                &request(
                    key,
                    vec![stock(
                        &format!("{}-P", if t == acme { "p1" } else { "g1" }),
                        1,
                        false,
                    )],
                ),
            )
            .unwrap()
            .version
    };
    let first = write(acme, "a1");
    assert_eq!(catalog.read(acme).unwrap().version().unwrap(), first);
    // A hundred writes elsewhere move neither acme's next version nor what
    // a read of acme reports.
    for i in 0..100 {
        write(globex, &format!("g{i}"));
    }
    assert_eq!(catalog.read(acme).unwrap().version().unwrap(), first);
    assert_eq!(write(acme, "a2").0, first.0 + 1);

    // A write that changes nothing takes no version: a replay, or the same
    // price again.
    let again = catalog
        .apply(acme, &request("a2", vec![stock("p1-P", 1, false)]))
        .unwrap();
    assert!(again.replayed);
    assert_eq!(again.version.0, first.0 + 1);
    let price = catalog.product(acme, "p1").unwrap().unwrap().variants[0]
        .price
        .clone()
        .unwrap();
    let before = catalog.read(acme).unwrap().version().unwrap();
    catalog.set_price(acme, "p1-P", &price).unwrap();
    assert_eq!(catalog.read(acme).unwrap().version().unwrap(), before);
}

#[test]
fn a_version_names_its_tenant_and_database() {
    let (catalog, acme) = fixture();
    let globex = catalog.create_tenant("globex").unwrap();
    let mine = catalog.history(acme).unwrap();
    let theirs = catalog.history(globex).unwrap();
    assert_ne!(mine, theirs);
    assert_eq!(catalog.history(acme).unwrap(), mine);
    let token = Version(3).to_bytes(mine);
    assert!(Version::from_bytes(&token, theirs).is_err());

    // Another database names the same tenant id differently.
    let (other, other_acme) = fixture();
    assert_eq!(other_acme, acme);
    assert!(Version::from_bytes(&token, other.history(other_acme).unwrap()).is_err());
}

#[test]
fn the_history_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (t, history) = {
        let catalog = Catalog::new(storage::LsmStorage::open(dir.path()).unwrap());
        let t = catalog.create_tenant("acme").unwrap();
        (t, catalog.history(t).unwrap())
    };
    let catalog = Catalog::new(storage::LsmStorage::open(dir.path()).unwrap());
    assert_eq!(catalog.history(t).unwrap(), history);
}

#[test]
fn fingerprints_tell_requests_apart() {
    let link = |product: &str, category: &str| vec![in_category(product, category, 1)];
    assert_eq!(fingerprint(&link("ab", "c")), fingerprint(&link("ab", "c")));
    // Field boundaries are part of the encoding.
    assert_ne!(fingerprint(&link("ab", "c")), fingerprint(&link("a", "bc")));
    assert_ne!(
        fingerprint(&[stock("s", 1, false)]),
        fingerprint(&[stock("s", 1, true)])
    );
    assert_ne!(
        fingerprint(&[stock("s", 1, false)]),
        fingerprint(&[stock("s", 1, false), stock("s", 1, false)])
    );
}

#[test]
fn concurrent_retries_apply_once() {
    let (catalog, t) = fixture();
    catalog.put_product(t, &tshirt("p1", &["P"])).unwrap();
    let catalog = Arc::new(catalog);
    let sale = request("order-7", vec![stock("p1-P", -1, true)]);
    let replays: usize = (0..8)
        .map(|_| {
            let (catalog, sale) = (Arc::clone(&catalog), sale.clone());
            std::thread::spawn(move || catalog.apply(t, &sale).unwrap().replayed)
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|thread| usize::from(thread.join().unwrap()))
        .sum();
    assert_eq!(replays, 7);
    assert_eq!(stock_of(&catalog, t, "p1-P"), -1);
}
