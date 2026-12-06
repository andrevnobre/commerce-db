//! Bulk import: the same state as the same writes made one by one,
//! re-syncs that write only what changed, replace mode, and resuming.

use std::sync::atomic::{AtomicU64, Ordering};

use storage::{
    Bytes, Direction, KeyRange, MemorySnapshot, MemoryStorage, Priority, SeqNo, Snapshot, Storage,
    WriteBatch,
};

use super::invariants::check;
use super::*;
use crate::layout;
use crate::record::RecordType;
use crate::{Applied, ImportMode, MAX_CHUNK_OPS};

/// A storage that counts what reaches it.
#[derive(Default)]
struct Counting {
    inner: MemoryStorage,
    ops: AtomicU64,
    bulk_batches: AtomicU64,
}

impl Storage for Counting {
    type Snapshot = MemorySnapshot;

    fn write(&self, batch: WriteBatch) -> storage::Result<SeqNo> {
        self.write_with(batch, Priority::Normal)
    }

    fn write_with(&self, batch: WriteBatch, priority: Priority) -> storage::Result<SeqNo> {
        self.ops
            .fetch_add(batch.ops().len() as u64, Ordering::Relaxed);
        if priority == Priority::Bulk {
            self.bulk_batches.fetch_add(1, Ordering::Relaxed);
        }
        self.inner.write(batch)
    }

    fn snapshot(&self) -> storage::Result<MemorySnapshot> {
        self.inner.snapshot()
    }
}

/// Categories, then products spread over them, as an import sends them.
fn catalog_ops(products: usize) -> Vec<WriteOp> {
    let mut ops: Vec<WriteOp> = (0..4)
        .map(|c| {
            WriteOp::PutCategory(CategoryInput {
                external_id: format!("c{c}"),
                name: format!("C{c}"),
                slug: format!("c{c}"),
                parent: None,
                rank: c,
            })
        })
        .collect();
    for i in 0..products {
        let mut product = tshirt(&format!("p{i:03}"), &["P", "M", "G"]);
        product.description = ["", "Camiseta de algodão", "Lavar à mão"][i % 3].into();
        ops.push(WriteOp::UpsertProduct(product));
        ops.push(WriteOp::Link(Link::InCategory {
            product: format!("p{i:03}"),
            category: format!("c{}", i % 4),
            rank: i as u64,
        }));
    }
    ops
}

/// Every pair of the tenant but its idempotency records, whose keys name
/// the requests and so differ between an import and single writes.
/// Every key, but the records of requests and the count of writes, which
/// differ between the same data written in one request or in many.
fn keyspace<S: Storage>(catalog: &Catalog<S>, t: TenantId) -> Vec<(Bytes, Bytes)> {
    let version = layout::id_counter(t, RecordType::WriteVersion);
    let idempotency = [
        layout::all_of(t, RecordType::Idempotency),
        layout::all_of(t, RecordType::IdempotencyByTime),
    ];
    catalog
        .storage()
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .map(Result::unwrap)
        .filter(|(key, _)| !idempotency.iter().any(|range| range.contains(key)))
        .filter(|(key, _)| key[..] != version[..])
        .collect()
}

fn import<S: Storage>(
    catalog: &Catalog<S>,
    t: TenantId,
    id: &str,
    mode: ImportMode,
    ops: &[WriteOp],
    chunk: usize,
) -> Vec<Applied> {
    let mut import = catalog.begin_import(t, id, mode).unwrap();
    let applied = ops
        .chunks(chunk)
        .map(|ops| catalog.import_chunk(&mut import, ops.to_vec()).unwrap())
        .collect();
    let products = ops
        .iter()
        .filter(|op| matches!(op, WriteOp::UpsertProduct(_)))
        .count() as u64;
    catalog.finish_import(import, Some(products)).unwrap();
    applied
}

#[test]
fn an_import_leaves_what_the_same_writes_one_by_one_leave() {
    let ops = catalog_ops(150);
    let (one_by_one, t) = fixture();
    schema(&one_by_one, t);
    for (n, op) in ops.iter().enumerate() {
        let request = Request {
            idempotency_key: format!("single/{n}"),
            ops: vec![op.clone()],
        };
        one_by_one.apply(t, &request).unwrap();
    }

    let (imported, t2) = fixture();
    assert_eq!(t, t2);
    schema(&imported, t);
    import(&imported, t, "load", ImportMode::Merge, &ops, 37);

    assert_eq!(keyspace(&imported, t), keyspace(&one_by_one, t));
    check(&imported, t);
}

#[test]
fn a_chunk_is_one_bulk_batch_and_its_ack_reads_back() {
    let catalog = Catalog::new(Counting::default());
    let t = catalog.create_tenant("acme").unwrap();
    schema(&catalog, t);
    let ops = catalog_ops(40);
    let applied = import(&catalog, t, "load", ImportMode::Merge, &ops, 20);
    assert_eq!(applied.len(), ops.len().div_ceil(20));
    let bulk = catalog.storage().bulk_batches.load(Ordering::Relaxed);
    assert_eq!(bulk, applied.len() as u64);
    // Each ack's version shows its chunk.
    let last = applied.last().unwrap();
    let reader = catalog.read(t).unwrap();
    assert!(reader.sees(last.ack.version).unwrap());
    assert!(catalog.product(t, "p039").unwrap().is_some());
}

#[test]
fn a_resync_of_an_unchanged_catalog_writes_only_its_idempotency_records() {
    let catalog = Catalog::new(Counting::default());
    let t = catalog.create_tenant("acme").unwrap();
    schema(&catalog, t);
    let ops = catalog_ops(60);
    import(&catalog, t, "monday", ImportMode::Merge, &ops, 25);
    let before = keyspace(&catalog, t);

    let written = catalog.storage().ops.load(Ordering::Relaxed);
    let applied = import(&catalog, t, "tuesday", ImportMode::Merge, &ops, 25);
    let resync = catalog.storage().ops.load(Ordering::Relaxed) - written;
    // Per chunk: its outcome, its entry in the time index, and the
    // tenant's count of writes.
    assert_eq!(resync, 3 * applied.len() as u64);
    assert!(applied.iter().all(|a| a.changed.is_empty()));
    assert_eq!(keyspace(&catalog, t), before);

    // One changed price writes that price, and its closure names it.
    let mut changed = ops.clone();
    if let WriteOp::UpsertProduct(product) = &mut changed[10] {
        product.variants[0].price = Some(brl(3990));
    }
    let written = catalog.storage().ops.load(Ordering::Relaxed);
    let applied = import(&catalog, t, "wednesday", ImportMode::Merge, &changed, 25);
    let resync = catalog.storage().ops.load(Ordering::Relaxed) - written;
    assert!(resync > 2 * applied.len() as u64);
    assert!(resync < 2 * applied.len() as u64 + 20, "{resync} ops");
    let tags: Vec<_> = applied.iter().flat_map(|a| a.changed.iter()).collect();
    assert!(!tags.is_empty());
}

#[test]
fn a_replace_deletes_what_it_did_not_mention_and_a_merge_keeps_it() {
    let (catalog, t) = fixture();
    schema(&catalog, t);
    let ops = catalog_ops(30);
    import(&catalog, t, "full", ImportMode::Merge, &ops, 10);

    // Products 20 to 29 are gone from today's dump.
    let today: Vec<WriteOp> = ops
        .iter()
        .filter(|op| match op {
            WriteOp::UpsertProduct(p) => p.external_id.as_str() < "p020",
            WriteOp::Link(Link::InCategory { product, .. }) => product.as_str() < "p020",
            _ => true,
        })
        .cloned()
        .collect();
    import(&catalog, t, "merge", ImportMode::Merge, &today, 10);
    assert!(catalog.product(t, "p025").unwrap().is_some(), "merge keeps");

    let mut replace = catalog
        .begin_import(t, "replace", ImportMode::Replace)
        .unwrap();
    for chunk in today.chunks(10) {
        catalog.import_chunk(&mut replace, chunk.to_vec()).unwrap();
    }
    let summary = catalog.finish_import(replace, Some(20)).unwrap();
    assert_eq!((summary.products, summary.deleted), (20, 10));
    assert!(
        catalog.product(t, "p025").unwrap().is_none(),
        "replace deletes"
    );
    assert!(catalog.product(t, "p019").unwrap().is_some());
    check(&catalog, t);
}

#[test]
fn a_replace_cut_short_deletes_nothing() {
    let (catalog, t) = fixture();
    schema(&catalog, t);
    let ops = catalog_ops(30);
    import(&catalog, t, "full", ImportMode::Merge, &ops, 10);

    // The dump stops after a third of the products, but the client still
    // says it sent thirty.
    let mut replace = catalog.begin_import(t, "cut", ImportMode::Replace).unwrap();
    catalog
        .import_chunk(&mut replace, ops[..24].to_vec())
        .unwrap();
    assert!(is_invalid(catalog.finish_import(replace, Some(30))));
    assert!(catalog.product(t, "p029").unwrap().is_some());

    // Nor does a replace that does not say how many it sent.
    let mut replace = catalog
        .begin_import(t, "silent", ImportMode::Replace)
        .unwrap();
    catalog
        .import_chunk(&mut replace, ops[..24].to_vec())
        .unwrap();
    assert!(is_invalid(catalog.finish_import(replace, None)));
    assert!(catalog.product(t, "p029").unwrap().is_some());
}

#[test]
fn an_import_sent_again_replays_what_it_already_applied() {
    let (catalog, t) = fixture();
    schema(&catalog, t);
    let ops = catalog_ops(30);
    // The stream breaks after three chunks.
    let mut first = catalog.begin_import(t, "load", ImportMode::Merge).unwrap();
    for chunk in ops.chunks(10).take(3) {
        catalog.import_chunk(&mut first, chunk.to_vec()).unwrap();
    }
    let before = keyspace(&catalog, t);
    // Sent again from the start: the first three replay, the rest apply.
    let mut again = catalog.begin_import(t, "load", ImportMode::Merge).unwrap();
    let replayed: Vec<bool> = ops
        .chunks(10)
        .map(|chunk| {
            catalog
                .import_chunk(&mut again, chunk.to_vec())
                .unwrap()
                .ack
                .replayed
        })
        .collect();
    assert_eq!(replayed[..3], [true, true, true]);
    assert!(replayed[3..].iter().all(|r| !r));
    assert_ne!(keyspace(&catalog, t), before);
    assert!(catalog.product(t, "p029").unwrap().is_some());
}

#[test]
fn chunks_and_ids_have_limits() {
    let (catalog, t) = fixture();
    let mut import = catalog.begin_import(t, "big", ImportMode::Merge).unwrap();
    let too_many = vec![
        WriteOp::DeleteProduct {
            product: "x".into()
        };
        MAX_CHUNK_OPS + 1
    ];
    assert!(is_invalid(catalog.import_chunk(&mut import, too_many)));
    assert!(is_invalid(catalog.begin_import(t, "", ImportMode::Merge)));
    assert!(is_invalid(catalog.begin_import(
        t,
        &"x".repeat(240),
        ImportMode::Merge
    )));
}

/// The write path leaves out exactly the writes that change nothing: a put
/// of the stored bytes, a deletion of a missing key. Checked on keys of
/// every length from 1 to 64, so that no rule on the key can hide.
#[test]
fn only_writes_that_change_nothing_are_left_out() {
    use prost::Message;

    use crate::stored::Counter;
    use keys::Space;

    let catalog = Catalog::new(Counting::default());
    let write = |key: &[u8], value: Option<u64>| {
        catalog
            .write(Space::System, |tx| match value {
                Some(next) => tx.put(key.to_vec(), &Counter { next }),
                None => tx.delete(key.to_vec()),
            })
            .unwrap();
    };
    let ops = || catalog.storage().ops.load(Ordering::Relaxed);
    let stored = |key: &[u8]| catalog.storage().get(key).unwrap();
    for len in 1..=64 {
        let key: Vec<u8> = std::iter::repeat_n(0xA0 + (len % 16) as u8, len).collect();
        write(&key, Some(1));
        assert_eq!(
            stored(&key),
            Some(Counter { next: 1 }.encode_to_vec().into())
        );
        let before = ops();
        write(&key, Some(1));
        assert_eq!(
            ops(),
            before,
            "an equal put of a {len}-byte key is left out"
        );
        write(&key, Some(2));
        assert_eq!(
            ops(),
            before + 1,
            "a changing put of a {len}-byte key is written"
        );
        assert_eq!(
            stored(&key),
            Some(Counter { next: 2 }.encode_to_vec().into())
        );
        write(&key, None);
        assert_eq!(
            stored(&key),
            None,
            "a deletion of a {len}-byte key is written"
        );
        let before = ops();
        write(&key, None);
        assert_eq!(
            ops(),
            before,
            "deleting a missing {len}-byte key is left out"
        );
    }
}
