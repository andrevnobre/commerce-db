//! A catalog on a real disk, backed up while it takes writes and compacts.
//!
//! One writer adds products in order, each with its own price. Backups are
//! taken in the middle of those writes, then each is restored and read back
//! product by product. A writer is one thread, so a backup holds a prefix of
//! the products. It holds every product whose write returned before the
//! backup started, and at most one more: the write in flight, if its batch
//! was logged before the backup's checkpoint.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use storage::{Dir, LsmOptions, LsmStorage};
use tempfile::TempDir;

use super::brl;
use crate::Catalog;
use crate::model::*;

const PRODUCTS: usize = 300;
const BACKUPS: usize = 5;

fn product(i: usize) -> ProductInput {
    ProductInput {
        external_id: format!("p{i:04}"),
        status: Status::Active,
        title: format!("Product {i}"),
        description: String::new(),
        attributes: Attributes::new(),
        variants: vec![VariantInput {
            external_id: format!("p{i:04}-v"),
            attributes: Attributes::new(),
            price: Some(brl(1000 + i as u64)),
        }],
    }
}

#[test]
fn backups_taken_under_writes_restore_to_a_prefix_of_them() {
    let tmp = TempDir::new().unwrap();
    // Small memtables, so flushes and compactions happen during the test.
    let options = LsmOptions {
        memtable_size: 4096,
        ..LsmOptions::default()
    };
    let storage = LsmStorage::open_with(&Dir::real(tmp.path().join("db")), options).unwrap();
    let catalog = Catalog::new(storage);
    let shop = catalog.create_tenant("shop").unwrap();

    let written = AtomicUsize::new(0);
    let taken = thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..PRODUCTS {
                catalog.put_product(shop, &product(i)).unwrap();
                written.fetch_add(1, Ordering::SeqCst);
            }
        });
        let mut taken = Vec::new();
        for n in 0..BACKUPS {
            // Each backup is taken once the writer has moved on, so the backups
            // see different moments whatever the machine's speed.
            while written.load(Ordering::SeqCst) < (n + 1) * PRODUCTS / BACKUPS {
                thread::yield_now();
            }
            let acknowledged = written.load(Ordering::SeqCst);
            let path = tmp.path().join(format!("backup-{n}"));
            catalog.storage().backup_to(&Dir::real(&path)).unwrap();
            let returned = written.load(Ordering::SeqCst);
            taken.push((n, path, acknowledged, returned));
        }
        taken
    });

    let stats = catalog.storage().stats().unwrap();
    assert!(
        stats.tables.iter().skip(1).any(|tables| *tables > 0),
        "compaction moved tables below level 0 during the test: {:?}",
        stats.tables
    );

    for (n, path, acknowledged, returned) in taken {
        let restored = tmp.path().join(format!("restored-{n}"));
        let present =
            LsmStorage::restore_into(&Dir::real(&path), &Dir::real(&restored), |storage| {
                let copy = Catalog::new(storage);
                let mut present = 0;
                for i in 0..PRODUCTS {
                    if let Some(found) = copy.product(shop, &format!("p{i:04}"))? {
                        assert_eq!(present, i, "backup {n}: the products are not a prefix");
                        assert_eq!(
                            found.variants[0].price,
                            Some(brl(1000 + i as u64)),
                            "backup {n}: the price of product {i}"
                        );
                        present += 1;
                    }
                }
                Ok::<_, crate::Error>(present)
            })
            .unwrap();
        assert!(
            acknowledged <= present && present <= returned + 1,
            "backup {n} holds {present} products; {acknowledged} had been written before it \
             started and {returned} before it returned"
        );
    }

    // The source is whole after all of it.
    for i in 0..PRODUCTS {
        assert!(
            catalog
                .product(shop, &format!("p{i:04}"))
                .unwrap()
                .is_some()
        );
    }
}
