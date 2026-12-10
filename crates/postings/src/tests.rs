//! Every operation against a `BTreeSet`, the obviously right model.
//!
//! The generators aim at the boundaries: ids packed into one or two blocks so
//! containers cross [`ARRAY_MAX`] both ways, and the first and last ids of a
//! block.

use std::collections::BTreeSet;

use proptest::prelude::*;

use crate::{ARRAY_MAX, Container, DecodeError, Postings, join, split};

/// Ids in at most three blocks, often dense enough to need a bitmap.
fn ids() -> impl Strategy<Value = BTreeSet<u64>> {
    let id = prop_oneof![
        4 => (0u64..3, any::<u16>()).prop_map(|(block, low)| join(block, low)),
        1 => (0u64..3, prop_oneof![Just(0u16), Just(u16::MAX)])
            .prop_map(|(block, low)| join(block, low)),
        1 => Just(u64::MAX),
    ];
    prop_oneof![
        proptest::collection::btree_set(id.clone(), 0..64),
        proptest::collection::btree_set(id, 0..12_000),
        // A run that sits around the array/bitmap boundary in block 1.
        (ARRAY_MAX - 3..ARRAY_MAX + 3).prop_map(|len| (0..len as u64)
            .map(|low| join(1, (low * 7) as u16))
            .collect()),
    ]
}

fn of(set: &BTreeSet<u64>) -> Postings {
    set.iter().copied().collect()
}

fn check(postings: &Postings, model: &BTreeSet<u64>) {
    assert_eq!(postings.iter().collect::<BTreeSet<_>>(), *model);
    assert_eq!(postings.len(), model.len() as u64);
    assert_eq!(postings.is_empty(), model.is_empty());
    for (_, container) in postings.blocks() {
        assert!(!container.is_empty(), "an empty block is kept");
        // Canonical: re-encoding a decoded container gives the same bytes.
        let bytes = container.encode();
        assert_eq!(Container::decode(&bytes).as_ref(), Ok(container));
        let array = bytes[0] == 1;
        assert_eq!(array, container.len() <= ARRAY_MAX, "not canonical");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn set_operations_agree_with_the_model(a in ids(), b in ids()) {
        let (pa, pb) = (of(&a), of(&b));
        check(&pa, &a);
        check(&pa.intersection(&pb), &a.intersection(&b).copied().collect());
        check(&pa.union(&pb), &a.union(&b).copied().collect());
        check(&pa.difference(&pb), &a.difference(&b).copied().collect());
        prop_assert_eq!(pa.intersection_len(&pb), a.intersection(&b).count() as u64);
    }

    #[test]
    fn insert_and_remove_agree_with_the_model(
        start in ids(),
        ops in proptest::collection::vec((any::<bool>(), 0u64..3, any::<u16>()), 0..400),
    ) {
        let mut postings = of(&start);
        let mut model = start;
        for (insert, block, low) in ops {
            let id = join(block, low);
            if insert {
                prop_assert_eq!(postings.insert(id), model.insert(id));
            } else {
                prop_assert_eq!(postings.remove(id), model.remove(&id));
            }
            prop_assert_eq!(postings.contains(id), model.contains(&id));
        }
        check(&postings, &model);
    }

    #[test]
    fn a_union_of_many_is_the_pairwise_union(
        sets in proptest::collection::vec(
            prop_oneof![
                proptest::collection::btree_set(any::<u16>(), 0..64),
                proptest::collection::btree_set(any::<u16>(), 0..3000),
                proptest::collection::btree_set(any::<u16>(), 4000..6000),
            ],
            0..12,
        ),
    ) {
        let containers: Vec<Container> = sets
            .iter()
            .map(|set| {
                let mut container = Container::new();
                for &id in set {
                    container.insert(id);
                }
                container
            })
            .collect();
        let pairwise = containers.iter().fold(Container::new(), |all, c| all.union(c));
        let together = Container::union_all(&containers);
        prop_assert_eq!(together.encode(), pairwise.encode());
        let model: BTreeSet<u16> = sets.iter().flatten().copied().collect();
        prop_assert_eq!(together.iter().collect::<BTreeSet<u16>>(), model);
    }

    #[test]
    fn equal_sets_encode_alike(a in ids()) {
        // Built by inserts, and by a union of halves: same bytes either way.
        let halves = {
            let (left, right): (Vec<u64>, Vec<u64>) = a.iter().partition(|id| *id % 2 == 0);
            left.into_iter().collect::<Postings>().union(&right.into_iter().collect())
        };
        let direct = of(&a);
        prop_assert_eq!(&halves, &direct);
        let encode = |p: &Postings| p.blocks().map(|(b, c)| (b, c.encode())).collect::<Vec<_>>();
        prop_assert_eq!(encode(&halves), encode(&direct));
    }
}

#[test]
fn a_container_crosses_the_array_limit_both_ways() {
    let mut container = Container::new();
    for low in 0..=ARRAY_MAX as u16 {
        container.insert(low * 2);
    }
    assert_eq!(container.encode()[0], 2, "past the limit it is a bitmap");
    assert_eq!(container.encode().len(), 1 + 8192);
    container.remove(0);
    assert_eq!(container.encode()[0], 1, "back at the limit it is an array");
    assert_eq!(container.len(), ARRAY_MAX);
}

#[test]
fn split_and_join_round_trip() {
    for id in [0, 1, 65_535, 65_536, u64::MAX] {
        let (block, low) = split(id);
        assert_eq!(join(block, low), id);
    }
    assert_eq!(split(65_536 + 7), (1, 7));
}

#[test]
fn decoding_refuses_what_is_not_canonical() {
    assert_eq!(Container::decode(&[]), Err(DecodeError::Empty));
    assert_eq!(Container::decode(&[9]), Err(DecodeError::Tag(9)));
    assert_eq!(Container::decode(&[1, 0]), Err(DecodeError::Length(1)));
    assert_eq!(
        Container::decode(&[1, 2, 0, 1, 0]),
        Err(DecodeError::Unsorted)
    );
    let mut sparse = vec![2];
    sparse.extend(std::iter::repeat_n(0, 8192));
    sparse[1] = 1;
    assert_eq!(Container::decode(&sparse), Err(DecodeError::SparseBitmap));
}

proptest! {
    #[test]
    fn ids_in_any_order_and_repeated_collect_into_the_set(
        set in ids(),
        repeats in proptest::collection::vec(any::<prop::sample::Index>(), 0..64),
        seed in any::<u64>(),
    ) {
        // The ids shuffled by a seeded permutation, with some repeated.
        let mut list: Vec<u64> = set.iter().copied().collect();
        if !list.is_empty() {
            let extra: Vec<u64> = repeats.iter().map(|at| list[at.index(list.len())]).collect();
            list.extend(extra);
        }
        let mut state = seed | 1;
        for i in (1..list.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            list.swap(i, (state % (i as u64 + 1)) as usize);
        }
        let postings: Postings = list.into_iter().collect();
        check(&postings, &set);
        prop_assert_eq!(postings, of(&set));
    }
}
