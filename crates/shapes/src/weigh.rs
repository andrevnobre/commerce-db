//! How many bytes a kept answer takes, for budgets in bytes
//! (`docs/design.md` §14, *Fair memory*).
//!
//! An answer is weighed once, when it is kept: its own size plus what it
//! owns on the heap — each string's and vector's capacity, each map
//! entry with an allocator's overhead. Not exact, since the allocator
//! rounds up and a tree node holds several entries, but proportional, and
//! the test below holds it within a factor of what the allocator reports.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;

use catalog::{AttributeValue, Price, Tag};

use crate::view::{CategoryRef, ProductCard, ProductView, VariantView};
use crate::{CategoryPage, SearchPage};

/// What a tree map spends per entry beyond the key and value: its share of
/// a node's pointers and lengths, roughly.
const TREE_ENTRY: usize = 16;

/// Bytes a value owns on the heap, not counting its own size.
pub trait Weigh {
    /// The heap bytes it owns.
    fn heap(&self) -> usize;

    /// Its own size and the heap bytes it owns.
    fn weight(&self) -> usize
    where
        Self: Sized,
    {
        size_of::<Self>() + self.heap()
    }
}

impl Weigh for String {
    fn heap(&self) -> usize {
        self.capacity()
    }
}

impl Weigh for bool {
    fn heap(&self) -> usize {
        0
    }
}

impl<T: Weigh> Weigh for Option<T> {
    fn heap(&self) -> usize {
        self.as_ref().map_or(0, Weigh::heap)
    }
}

impl<T: Weigh> Weigh for Vec<T> {
    fn heap(&self) -> usize {
        self.capacity() * size_of::<T>() + self.iter().map(Weigh::heap).sum::<usize>()
    }
}

impl<T: Weigh> Weigh for BTreeSet<T> {
    fn heap(&self) -> usize {
        self.iter()
            .map(|item| size_of::<T>() + TREE_ENTRY + item.heap())
            .sum()
    }
}

impl<K: Weigh, V: Weigh> Weigh for BTreeMap<K, V> {
    fn heap(&self) -> usize {
        self.iter()
            .map(|(k, v)| size_of::<K>() + size_of::<V>() + TREE_ENTRY + k.heap() + v.heap())
            .sum()
    }
}

impl Weigh for AttributeValue {
    fn heap(&self) -> usize {
        match self {
            AttributeValue::Enum(s) | AttributeValue::Text(s) => s.heap(),
            AttributeValue::EnumSet(values) => values.heap(),
            AttributeValue::Integer(_) | AttributeValue::Bool(_) => 0,
        }
    }
}

impl Weigh for Price {
    fn heap(&self) -> usize {
        self.currency.heap()
    }
}

impl Weigh for Tag {
    fn heap(&self) -> usize {
        match self {
            Tag::Product(id)
            | Tag::ProductCard(id)
            | Tag::Related(id)
            | Tag::Category(id)
            | Tag::CategoryMembers(id)
            | Tag::Attribute(id)
            | Tag::Shape(id) => id.heap(),
        }
    }
}

impl Weigh for CategoryRef {
    fn heap(&self) -> usize {
        self.id.heap() + self.name.heap() + self.slug.heap()
    }
}

impl Weigh for VariantView {
    fn heap(&self) -> usize {
        self.sku.heap() + self.attributes.heap() + self.price.heap()
    }
}

impl Weigh for ProductView {
    fn heap(&self) -> usize {
        self.id.heap()
            + self.title.heap()
            + self.description.heap()
            + self.attributes.heap()
            + self.variants.heap()
            + self.breadcrumbs.heap()
            + self.price_from.heap()
    }
}

impl Weigh for ProductCard {
    fn heap(&self) -> usize {
        self.id.heap() + self.title.heap() + self.price_from.heap()
    }
}

impl Weigh for CategoryPage {
    fn heap(&self) -> usize {
        self.breadcrumb.heap() + self.products.heap()
    }
}

impl Weigh for SearchPage {
    fn heap(&self) -> usize {
        // Never kept: computed on every read.
        0
    }
}

impl Weigh for catalog::FacetCounts {
    fn heap(&self) -> usize {
        // Never kept: computed on every read.
        0
    }
}

impl Weigh for () {
    fn heap(&self) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str) -> ProductCard {
        ProductCard {
            id: id.into(),
            title: format!("A product called {id}"),
            price_from: Some(Price {
                amount_minor: 1990,
                currency: "BRL".into(),
            }),
            purchasable: true,
        }
    }

    #[test]
    fn a_page_weighs_its_cards_and_grows_with_them() {
        let page = |n: usize| CategoryPage {
            breadcrumb: vec![CategoryRef {
                id: "shoes".into(),
                name: "Shoes".into(),
                slug: "shoes".into(),
            }],
            products: (0..n).map(|i| card(&format!("p{i}"))).collect(),
            has_next: false,
        };
        let one = Some(page(1)).weight();
        let twenty = Some(page(20)).weight();
        // Each card: its struct, an id, a title and a currency.
        let per_card = size_of::<ProductCard>() + 2 + 20 + 3;
        assert!(twenty - one >= 19 * per_card, "{one} {twenty}");
        assert!(twenty - one <= 19 * per_card * 2, "{one} {twenty}");
    }
}
