//! Sets of ids as compressed bitmaps: the posting lists of the attribute
//! and search indexes.
//!
//! The layout is Roaring's ([Chambi et al., 2016]): the id space is cut into
//! blocks of 65,536 ids by their high bits, and each block that holds any id
//! is a [`Container`] — a sorted array of the low 16 bits while there are at
//! most [`ARRAY_MAX`] of them, a 65,536-bit bitmap past that. Sparse sets stay
//! small, dense ones stay fast, and intersections, unions and counts work
//! block by block.
//!
//! The catalog stores one container per key, the block number in the key,
//! so the first level of Roaring is the storage layer's ordered keys and
//! this crate supplies the second. Run-length containers, Roaring's third
//! form, are left out until a measurement asks for them. The decisions are
//! in `docs/design.md` §14, *The attribute index*.
//!
//! [Chambi et al., 2016]: https://arxiv.org/abs/1402.6407

mod container;

use std::collections::BTreeMap;

pub use container::{ARRAY_MAX, Container};

/// Why stored bytes are not a container.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// No bytes at all.
    #[error("empty container")]
    Empty,
    /// An unknown form.
    #[error("unknown container tag {0}")]
    Tag(u8),
    /// A body of the wrong length for its form.
    #[error("container body of {0} bytes")]
    Length(usize),
    /// An array not in strictly ascending order.
    #[error("array container not in ascending order")]
    Unsorted,
    /// A bitmap small enough to be an array: not canonical.
    #[error("bitmap container with no more than 4096 ids")]
    SparseBitmap,
}

/// The block an id falls in, and its place in the block.
pub fn split(id: u64) -> (u64, u16) {
    (id >> 16, id as u16)
}

/// The id at `low` in `block`.
pub fn join(block: u64, low: u16) -> u64 {
    block << 16 | u64::from(low)
}

/// A set of `u64` ids.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Postings {
    /// Never an empty container.
    blocks: BTreeMap<u64, Container>,
}

impl Postings {
    /// An empty set.
    pub fn new() -> Postings {
        Postings::default()
    }

    /// How many ids it holds.
    pub fn len(&self) -> u64 {
        self.blocks
            .values()
            .map(|container| container.len() as u64)
            .sum()
    }

    /// Whether it holds no id.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Whether it holds `id`.
    pub fn contains(&self, id: u64) -> bool {
        let (block, low) = split(id);
        self.blocks
            .get(&block)
            .is_some_and(|container| container.contains(low))
    }

    /// Adds `id`. Returns whether it was absent.
    pub fn insert(&mut self, id: u64) -> bool {
        let (block, low) = split(id);
        self.blocks.entry(block).or_default().insert(low)
    }

    /// Removes `id`. Returns whether it was present.
    pub fn remove(&mut self, id: u64) -> bool {
        let (block, low) = split(id);
        let Some(container) = self.blocks.get_mut(&block) else {
            return false;
        };
        let present = container.remove(low);
        if container.is_empty() {
            self.blocks.remove(&block);
        }
        present
    }

    /// Its ids in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.blocks
            .iter()
            .flat_map(|(&block, container)| container.iter().map(move |low| join(block, low)))
    }

    /// The ids in both.
    pub fn intersection(&self, other: &Postings) -> Postings {
        let (small, large) = by_size(self, other);
        Postings::from_blocks(small.blocks.iter().filter_map(|(block, container)| {
            let other = large.blocks.get(block)?;
            Some((*block, container.intersection(other)))
        }))
    }

    /// How many ids are in both, without building the intersection.
    pub fn intersection_len(&self, other: &Postings) -> u64 {
        let (small, large) = by_size(self, other);
        small
            .blocks
            .iter()
            .filter_map(|(block, container)| {
                let other = large.blocks.get(block)?;
                Some(container.intersection_len(other) as u64)
            })
            .sum()
    }

    /// The ids in either.
    pub fn union(&self, other: &Postings) -> Postings {
        let mut blocks = self.blocks.clone();
        for (&block, container) in &other.blocks {
            blocks
                .entry(block)
                .and_modify(|mine| *mine = mine.union(container))
                .or_insert_with(|| container.clone());
        }
        Postings { blocks }
    }

    /// The ids in `self` and not in `other`.
    pub fn difference(&self, other: &Postings) -> Postings {
        Postings::from_blocks(self.blocks.iter().map(|(&block, container)| {
            match other.blocks.get(&block) {
                Some(other) => (block, container.difference(other)),
                None => (block, container.clone()),
            }
        }))
    }

    /// Its non-empty blocks, in order.
    pub fn blocks(&self) -> impl Iterator<Item = (u64, &Container)> {
        self.blocks
            .iter()
            .map(|(&block, container)| (block, container))
    }

    /// A set from blocks; empty containers are dropped.
    pub fn from_blocks(blocks: impl IntoIterator<Item = (u64, Container)>) -> Postings {
        Postings {
            blocks: blocks
                .into_iter()
                .filter(|(_, container)| !container.is_empty())
                .collect(),
        }
    }
}

fn by_size<'a>(a: &'a Postings, b: &'a Postings) -> (&'a Postings, &'a Postings) {
    if a.blocks.len() <= b.blocks.len() {
        (a, b)
    } else {
        (b, a)
    }
}

impl FromIterator<u64> for Postings {
    /// Sorts the ids first and builds each block whole, so ids in any order
    /// cost a sort rather than an insertion each into a sorted array.
    fn from_iter<I: IntoIterator<Item = u64>>(ids: I) -> Postings {
        let mut ids: Vec<u64> = ids.into_iter().collect();
        ids.sort_unstable();
        ids.dedup();
        let blocks = ids
            .chunk_by(|a, b| split(*a).0 == split(*b).0)
            .map(|run| {
                let block = split(run[0]).0;
                let lows = run.iter().map(|&id| split(id).1).collect();
                (block, Container::from_sorted(lows))
            })
            .collect();
        Postings { blocks }
    }
}

impl std::fmt::Debug for Postings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests;
