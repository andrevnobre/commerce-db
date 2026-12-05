//! The term index: for each term of a product's text, the documents that
//! carry it, by field, kept by the attribute index's before/after diff
//! (`src/index.rs`); and a dictionary of the terms in enum value names.
//!
//! - A document's terms are its product's title and description, the text
//!   attributes of the variant over its product's, and the variant's
//!   external id, each analyzed by the `text` crate and kept apart by
//!   [`TextField`], so that search can weight a title above a description.
//! - Terms are keys, `(t, Postings, Term, version, term, field, block)`, in
//!   term order: the documents of a term are one prefix scan, and so are the
//!   terms a prefix starts.
//! - Enum value names are not copied into documents. `(t, ValueTerms,
//!   version, term, a, v)` maps a term to the values whose names carry it,
//!   and search reads those values' own posting lists. Renaming a value
//!   rewrites its few dictionary keys and no product.
//!
//! Keys carry the analyzer's version (`text::VERSION`), so that a new
//! version can be built beside the old one before search switches to it.
//!
//! The decisions are in `docs/design.md` §14, *The term index*.

use std::collections::{BTreeMap, BTreeSet};

use postings::{Container, Postings};
use storage::Snapshot;

use crate::catalog::{Tx, View};
use crate::index::PostingKey;
use crate::layout::{self, TenantKey};
use crate::model::{MAX_PREFIX_TERMS, MIN_PREFIX_LEN};
use crate::record::TextField;
use crate::{Error, Result, stored};

/// One term posting list: a term in one field.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TermKey {
    /// Where the term comes from.
    pub field: TextField,
    /// The term, as `text::analyze` makes it.
    pub term: String,
}

/// The terms of a product's own text, which every one of its documents
/// carries: its title and description.
pub(crate) fn product_terms(header: &stored::ProductHeader) -> BTreeSet<TermKey> {
    let mut terms = BTreeSet::new();
    add(&mut terms, TextField::Title, &header.title);
    add(&mut terms, TextField::Description, &header.description);
    terms
}

/// The terms of one variant's own text: its text attributes, its
/// product's under its own (`attributes`, already merged), and its
/// external id.
pub(crate) fn variant_terms(
    variant: &stored::Variant,
    attributes: &BTreeMap<u64, stored::AttributeValue>,
) -> BTreeSet<TermKey> {
    let mut terms = BTreeSet::new();
    for value in attributes.values() {
        if let Some(stored::Value::Text(text)) = &value.value {
            add(&mut terms, TextField::Text, text);
        }
    }
    add(&mut terms, TextField::Sku, &variant.external_id);
    terms
}

fn add(terms: &mut BTreeSet<TermKey>, field: TextField, text: &str) {
    for term in text::analyze(text) {
        terms.insert(TermKey { field, term });
    }
}

/// Brings the dictionary of enum value names in step with the pending
/// writes of `tx`: the terms of every value the write named, renamed or
/// deleted, before and after.
pub(crate) fn update_value_terms<Sn: Snapshot>(tx: &mut Tx<'_, Sn>) -> Result<()> {
    let tenant = tx.view.tenant();
    let mut values = Vec::new();
    for (key, _) in tx.view.pending() {
        if let TenantKey::AttributeValue(attribute) = TenantKey::decode(tenant, key)? {
            let value = layout::decode_attribute_value(tenant, key)?;
            values.push((attribute, value, key.to_vec()));
        }
    }
    for (attribute, value, key) in values {
        let name_terms = |name: Option<stored::Name>| -> BTreeSet<String> {
            name.map(|name| text::analyze(&name.name).into_iter().collect())
                .unwrap_or_default()
        };
        let before = name_terms(
            tx.view
                .before(&key)?
                .map(|bytes| stored::decode(&bytes))
                .transpose()?,
        );
        let after = name_terms(tx.view.get(&key)?);
        for term in before.difference(&after) {
            tx.delete(layout::value_term(tenant, term, attribute, value))?;
        }
        for term in after.difference(&before) {
            tx.put_empty(layout::value_term(tenant, term, attribute, value))?;
        }
    }
    Ok(())
}

/// Where a match was found: a text field, or an enum value's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum MatchField {
    /// A field of the document's own text.
    Text(TextField),
    /// The name of one of the document's enum values.
    Value,
}

/// The documents a term or prefix matches, by where it matched.
pub(crate) type Matches = BTreeMap<MatchField, Postings>;

/// What a prefix expands into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrefixMatches {
    /// The terms it expanded into, in order: at most [`MAX_PREFIX_TERMS`].
    pub terms: Vec<String>,
    /// Whether more terms start with it than were taken.
    pub truncated: bool,
    /// The documents of those terms, by where they matched.
    pub matches: Matches,
}

/// Keys read per step while walking a prefix; small in tests, so that the
/// walk crosses pages.
const PAGE: usize = if cfg!(test) { 7 } else { 512 };

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by the tests until search uses it")
)]
impl<Sn: Snapshot> View<Sn> {
    /// The documents carrying `term`, as `text::analyze` makes it, by where
    /// they carry it. A field without the term is absent.
    pub(crate) fn term_matches(&self, term: &str) -> Result<Matches> {
        let tenant = self.tenant();
        let mut by_field: BTreeMap<TextField, Vec<(u64, Container)>> = BTreeMap::new();
        for (key, value) in self.scan(&layout::term_blocks(tenant, term))? {
            let (found, block) = layout::decode_term_posting(tenant, &key)?;
            by_field
                .entry(found.field)
                .or_default()
                .push((block, decode(&value, &key)?));
        }
        let mut matches: Matches = by_field
            .into_iter()
            .map(|(field, blocks)| (MatchField::Text(field), Postings::from_blocks(blocks)))
            .collect();
        let mut values = Postings::new();
        for (key, _) in self.scan(&layout::value_term_entries(tenant, term))? {
            let (_, attribute, value) = layout::decode_value_term(tenant, &key)?;
            values = values.union(&self.postings(&PostingKey::Value { attribute, value })?);
        }
        if !values.is_empty() {
            matches.insert(MatchField::Value, values);
        }
        Ok(matches)
    }

    /// The documents carrying a term that starts with `prefix`, folded as
    /// `text` folds a word being typed. A prefix shorter than
    /// [`MIN_PREFIX_LEN`] characters matches nothing; a longer one expands
    /// into the first [`MAX_PREFIX_TERMS`] terms it starts, in order.
    pub(crate) fn prefix_matches(&self, prefix: &str) -> Result<PrefixMatches> {
        let empty = PrefixMatches {
            terms: Vec::new(),
            truncated: false,
            matches: Matches::new(),
        };
        if prefix.chars().count() < MIN_PREFIX_LEN {
            return Ok(empty);
        }
        let tenant = self.tenant();
        // The first terms past the cap, from both dictionaries: one more
        // than the cap tells whether it was reached.
        let documents = self.first_terms(&layout::term_prefix(tenant, prefix), |key| {
            Ok(layout::decode_term_posting(tenant, key)?.0.term)
        })?;
        let values = self.first_terms(&layout::value_term_prefix(tenant, prefix), |key| {
            Ok(layout::decode_value_term(tenant, key)?.0)
        })?;
        let all: BTreeSet<&String> = documents.iter().chain(&values).collect();
        let truncated = all.len() > MAX_PREFIX_TERMS;
        let terms: Vec<String> = all.into_iter().take(MAX_PREFIX_TERMS).cloned().collect();

        let mut matches = Matches::new();
        for term in &terms {
            for (field, documents) in self.term_matches(term)? {
                let union = matches.entry(field).or_default();
                *union = union.union(&documents);
            }
        }
        Ok(PrefixMatches {
            terms,
            truncated,
            matches,
        })
    }

    /// The first `MAX_PREFIX_TERMS + 1` distinct terms in `range`, read a
    /// page at a time, with `term_of` reading a key's term.
    fn first_terms(
        &self,
        range: &storage::KeyRange,
        term_of: impl Fn(&[u8]) -> Result<String>,
    ) -> Result<BTreeSet<String>> {
        let mut terms = BTreeSet::new();
        let mut range = range.clone();
        loop {
            let page = self.scan_limit(&range, PAGE)?;
            let full = page.len() == PAGE;
            for (key, _) in &page {
                terms.insert(term_of(key)?);
                if terms.len() > MAX_PREFIX_TERMS {
                    return Ok(terms);
                }
            }
            match page.last() {
                Some((last, _)) if full => {
                    range = storage::KeyRange::new(
                        std::ops::Bound::Excluded(last.clone()),
                        range.end().clone(),
                    );
                }
                _ => return Ok(terms),
            }
        }
    }
}

fn decode(bytes: &[u8], key: &[u8]) -> Result<Container> {
    Container::decode(bytes)
        .map_err(|error| Error::Corruption(format!("posting block {key:02X?}: {error}")))
}
