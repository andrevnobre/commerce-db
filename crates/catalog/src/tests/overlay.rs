//! A write's reads see its own pending writes: `get` and merged scans
//! against a model, a `BTreeMap` holding what the state should be.

use std::collections::BTreeMap;
use std::ops::Bound;

use keys::Space;
use proptest::prelude::*;
use storage::{Bytes, KeyRange, MemoryStorage, Storage};

use super::*;
use crate::stored;

/// Keys from a tiny alphabet, so puts, deletes and range bounds collide.
fn key() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(0..3u8, 1..4)
}

fn bound() -> impl Strategy<Value = Bound<Vec<u8>>> {
    prop_oneof![
        key().prop_map(Bound::Included),
        key().prop_map(Bound::Excluded),
        Just(Bound::Unbounded),
    ]
}

/// A range whose start is not after its end, as the storage requires.
fn range() -> impl Strategy<Value = KeyRange> {
    prop_oneof![
        key().prop_map(KeyRange::prefix),
        (bound(), bound()).prop_map(|(a, b)| {
            let inner = |bound: &Bound<Vec<u8>>| match bound {
                Bound::Included(key) | Bound::Excluded(key) => Some(key.clone()),
                Bound::Unbounded => None,
            };
            let (start, end) = match (inner(&a), inner(&b)) {
                (Some(x), Some(y)) if x > y => (b, a),
                _ => (a, b),
            };
            let bytes = |bound: Bound<Vec<u8>>| bound.map(Bytes::from);
            KeyRange::new(bytes(start), bytes(end))
        }),
    ]
}

#[derive(Debug, Clone)]
enum Write {
    Put(Vec<u8>, u64),
    Delete(Vec<u8>),
}

fn write() -> impl Strategy<Value = Write> {
    prop_oneof![
        (key(), any::<u64>()).prop_map(|(key, value)| Write::Put(key, value)),
        key().prop_map(Write::Delete),
    ]
}

fn value(n: u64) -> Bytes {
    use prost::Message;
    stored::IdRef { id: n }.encode_to_vec().into()
}

proptest! {
    #[test]
    fn reads_in_a_write_see_its_pending_writes(
        base in proptest::collection::btree_map(key(), any::<u64>(), 0..12),
        writes in proptest::collection::vec(write(), 0..12),
        ranges in proptest::collection::vec((range(), 0..6usize), 1..6),
    ) {
        let storage = MemoryStorage::new();
        for (key, n) in &base {
            storage.put(key.clone(), value(*n)).unwrap();
        }
        let mut model: BTreeMap<Vec<u8>, Bytes> =
            base.iter().map(|(key, n)| (key.clone(), value(*n))).collect();

        // Assertions inside the write panic, which proptest reports and
        // shrinks like a failed `prop_assert`. The keys are arbitrary
        // bytes, not catalog keys, so the write goes to the system space:
        // a tenant's write reads its keys as records to tell what changed.
        let catalog = Catalog::new(storage);
        catalog
            .write(Space::System, |tx| {
                for write in &writes {
                    match write {
                        Write::Put(key, n) => {
                            tx.put(key.clone(), &stored::IdRef { id: *n })?;
                            model.insert(key.clone(), value(*n));
                        }
                        Write::Delete(key) => {
                            tx.delete(key.clone())?;
                            model.remove(key);
                        }
                    }
                    // Every read, after every write, sees the model.
                    for key in model.keys().chain(base.keys()) {
                        let expected = model.get(key).map(|v| stored::decode::<stored::IdRef>(v).unwrap());
                        assert_eq!(tx.view.get::<stored::IdRef>(key).unwrap(), expected);
                    }
                }
                for (range, limit) in &ranges {
                    let expected: Vec<_> = model
                        .iter()
                        .filter(|(key, _)| range.contains(key))
                        .take(*limit)
                        .map(|(key, value)| (Bytes::from(key.clone()), value.clone()))
                        .collect();
                    assert_eq!(tx.view.scan_limit(range, *limit).unwrap(), expected);
                    assert_eq!(
                        tx.view.is_empty(range).unwrap(),
                        !model.keys().any(|key| range.contains(key))
                    );
                }
                Ok(())
            })
            .unwrap();

        // And the batch it became leaves the storage as the model.
        let stored: BTreeMap<Vec<u8>, Bytes> = catalog
            .view(Space::System)
            .unwrap()
            .scan(&KeyRange::all())
            .unwrap()
            .into_iter()
            .map(|(key, value)| (key.to_vec(), value))
            .collect();
        prop_assert_eq!(stored, model);
    }
}
