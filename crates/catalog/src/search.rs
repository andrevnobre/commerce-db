//! Search: text, filters and facet counts in one query, in an order, a page
//! at a time, computed per request from the index.
//!
//! 1. The text is analyzed (`text::analyze_query`). Every word must match
//!    — in any searchable field or an enum value's name — and the word
//!    being typed matches the terms it starts.
//! 2. The documents that match the text, in scope (a category's subtree,
//!    or the whole catalog) and shown by a storefront, are narrowed by the
//!    filters, as for facet counts; the text is part of the scope, so no
//!    facet ignores it.
//! 3. The matching documents are folded into products and ordered:
//!    relevance, newest, price either way, or the category's own order.
//!    Every order ends with the newest product first, so pages are stable.
//!
//! The decisions are in `docs/design.md` §14, *Search*.

use std::collections::{BTreeMap, BTreeSet};

use postings::Postings;
use storage::Snapshot;

use crate::catalog::Reader;
use crate::facets::{Narrowed, check_facets, currency_of, in_subtree, visible};
use crate::index::{Fold, PostingKey};
use crate::layout;
use crate::model::{
    MAX_SEARCH_PAGE, MAX_SEARCH_WORDS, MIN_PREFIX_LEN, SearchQuery, SearchResult, Sort,
};
use crate::ranges::Field;
use crate::record::TextField;
use crate::terms::{MatchField, Matches};
use crate::{Error, Result};

/// How much a word matched in a field adds to a product's score.
pub(crate) fn weight(field: MatchField) -> u64 {
    match field {
        MatchField::Text(TextField::Title) => 4,
        MatchField::Value | MatchField::Text(TextField::Text | TextField::Sku) => 2,
        MatchField::Text(TextField::Description) => 1,
    }
}

impl<Sn: Snapshot> Reader<Sn> {
    /// Searches. `None` when the query names a category that does not
    /// exist.
    pub fn search(&self, query: &SearchQuery) -> Result<Option<SearchResult>> {
        let view = &self.view;
        if query.size == 0 || query.size > MAX_SEARCH_PAGE {
            return Err(Error::Invalid(format!(
                "page size must be 1 to {MAX_SEARCH_PAGE}, got {}",
                query.size
            )));
        }
        if query.sort == Sort::CategoryRank && query.category.is_none() {
            return Err(Error::Invalid(
                "sorting by category rank needs a category".into(),
            ));
        }
        check_facets(&query.facets)?;
        let price = match &query.sort {
            Sort::PriceLowest { currency } | Sort::PriceHighest { currency } => {
                Some(Field::Price {
                    currency: currency_of(currency)?,
                })
            }
            _ => None,
        };

        // The text: each word's matches, by field.
        let analyzed = text::analyze_query(&query.text);
        let terms: Vec<String> = analyzed
            .terms
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let prefix = analyzed
            .prefix
            .filter(|prefix| prefix.chars().count() >= MIN_PREFIX_LEN);
        if terms.len() + usize::from(prefix.is_some()) > MAX_SEARCH_WORDS {
            return Err(Error::Invalid(format!(
                "more than {MAX_SEARCH_WORDS} words"
            )));
        }
        let mut words: Vec<Matches> = Vec::new();
        for term in &terms {
            words.push(view.term_matches(term)?);
        }
        let mut truncated = false;
        if let Some(prefix) = &prefix {
            let expanded = view.prefix_matches(prefix)?;
            truncated = expanded.truncated;
            words.push(expanded.matches);
        }

        // The scope: the category's subtree or everything, shown, and
        // matching every word.
        let category = match &query.category {
            Some(external_id) => match view.category_id(external_id)? {
                Some(id) => Some(id),
                None => return Ok(None),
            },
            None => None,
        };
        let mut scope = match category {
            Some(id) => in_subtree(view, id)?,
            None => view.postings(&PostingKey::Active)?,
        };
        for word in &words {
            let any_field = word
                .values()
                .fold(Postings::new(), |union, documents| union.union(documents));
            scope = scope.intersection(&any_field);
        }
        let scope = visible(view, scope, query.only_purchasable)?;
        let narrowed = Narrowed::new(view, scope, &query.filters)?;
        let matched = narrowed.matched();

        let mut fold = Fold::new(view);
        let mut products: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        fold.each(&matched, |document, product| {
            products.entry(product).or_default().push(document);
        })?;
        let total = products.len() as u64;
        let first = query.page as usize * query.size as usize;
        let wanted = first + query.size as usize;

        let ordered: Vec<u64> = match &query.sort {
            Sort::Relevance if !words.is_empty() => {
                let mut scored: Vec<(u64, u64)> = products
                    .iter()
                    .map(|(&product, documents)| {
                        let best = documents
                            .iter()
                            .map(|&document| score(&words, document))
                            .max()
                            .unwrap_or(0);
                        (best, product)
                    })
                    .collect();
                scored.sort_unstable_by(|a, b| b.cmp(a));
                scored.into_iter().map(|(_, product)| product).collect()
            }
            Sort::Relevance | Sort::Newest => newest(products.keys().copied()),
            Sort::PriceLowest { .. } | Sort::PriceHighest { .. } => {
                let field = price.expect("resolved above");
                let descending = matches!(query.sort, Sort::PriceHighest { .. });
                let mut seen = BTreeSet::new();
                let mut order = Vec::new();
                // The products first seen at one price, newest first once
                // the walk moves past it: ties break as in every order.
                let mut tied: Option<(i128, BTreeSet<u64>)> = None;
                let settle = |tied: &mut Option<(i128, BTreeSet<u64>)>, order: &mut Vec<u64>| {
                    if let Some((_, products)) = tied.take() {
                        order.extend(products.into_iter().rev());
                    }
                };
                view.walk_values(field, &matched, descending, |value, document| {
                    if tied.as_ref().is_some_and(|(at, _)| *at != value) {
                        settle(&mut tied, &mut order);
                        if order.len() >= wanted {
                            return Ok(false);
                        }
                    }
                    let product = fold.product(document)?;
                    if seen.insert(product) {
                        tied.get_or_insert_with(|| (value, BTreeSet::new()))
                            .1
                            .insert(product);
                    }
                    Ok(true)
                })?;
                settle(&mut tied, &mut order);
                if order.len() < wanted {
                    // Every priced product was seen: the rest have no price.
                    let unpriced = products.keys().copied().filter(|p| !seen.contains(p));
                    order.extend(newest(unpriced));
                }
                order
            }
            Sort::CategoryRank => {
                let category = category.expect("checked above");
                let tenant = view.tenant();
                let mut seen = BTreeSet::new();
                let mut order = Vec::new();
                for (key, _) in view.scan(&layout::category_members(tenant, category))? {
                    let (_, product) = layout::decode_category_member(tenant, &key)?;
                    if products.contains_key(&product) && seen.insert(product) {
                        order.push(product);
                    }
                }
                let rest = products.keys().copied().filter(|p| !seen.contains(p));
                order.extend(newest(rest));
                order
            }
        };

        let page: Vec<String> = ordered
            .iter()
            .skip(first)
            .take(query.size as usize)
            .map(|&product| Ok(view.header(product)?.external_id))
            .collect::<Result<_>>()?;
        let facets = narrowed.counts(&mut fold, &query.facets)?;
        Ok(Some(SearchResult {
            total,
            products: page,
            facets,
            truncated,
        }))
    }
}

/// A document's score: for each word, the weight of the best field it
/// matched in.
fn score(words: &[Matches], document: u64) -> u64 {
    words
        .iter()
        .map(|word| {
            word.iter()
                .filter(|(_, documents)| documents.contains(document))
                .map(|(field, _)| weight(*field))
                .max()
                .unwrap_or(0)
        })
        .sum()
}

/// Product ids, newest first.
fn newest(ids: impl Iterator<Item = u64>) -> Vec<u64> {
    let mut ids: Vec<u64> = ids.collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}
