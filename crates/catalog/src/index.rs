//! The attribute index: for each attribute value, and for the two
//! visibility sets, the documents in it, kept in the same batch as every
//! write that changes them.
//!
//! A document is a variant, numbered per tenant ([`stored::Variant`]'s
//! `document`), so a filter on two attributes matches only variants that
//! carry both: a product with a red M and a blue L does not match "red and
//! L". A variant's attributes are its product's with its own over them, as
//! the shapes show them. The documents a query finds are folded into their
//! products through the `Documents` map.
//!
//! The index is derived from the product families a write touches: the
//! entries of each such product before the write are compared with its
//! entries after it, and only the difference is written. No operation needs
//! code here, and a change that leaves the entries alone — most stock
//! changes, which only matter when they cross zero — writes nothing.
//!
//! Prices and integer attributes are indexed for range filters, as a band
//! list and an ordered key per document (`src/ranges.rs`), and a document's
//! text as one posting list per term and field (`src/terms.rs`).
//!
//! The decisions are in `docs/design.md` §14, *The attribute index*.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use keys::TenantId;
use postings::{Container, Postings};
use storage::{Bytes, Snapshot};

use crate::catalog::{Tx, View};
use crate::layout::{self, ProductKey, TenantKey};
use crate::ranges::{self, Currency, Field};
use crate::terms::{self, TermKey};
use crate::{Error, Result, stored};

/// How many documents one `Documents` key maps to their products: a chunk
/// holds at most this many entries of a few bytes each.
pub(crate) const DOCUMENTS_PER_CHUNK: u64 = 1024;

/// One posting list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PostingKey {
    /// Documents whose product is active: the only ones a storefront shows.
    Active,
    /// Documents whose variant is available, in stock and priced: the rule
    /// the shapes call purchasable, whatever the product's status.
    Purchasable,
    /// Documents whose attribute `attribute` has `value`: an enum value id,
    /// one of an enum set's, or 0 and 1 for false and true.
    Value {
        /// The attribute's id.
        attribute: u64,
        /// The value, as above.
        value: u64,
    },
    /// Documents whose product is directly in category `category`. A
    /// subtree is the union of its categories' lists.
    Category {
        /// The category's id.
        category: u64,
    },
    /// Documents whose `field` is in a band of the two-significant-digit
    /// series, see [`ranges::band`].
    Band {
        /// The price or integer attribute.
        field: Field,
        /// The band.
        band: i64,
    },
    /// Documents whose `field` is in a wide band, of the 1-2-5 series, see
    /// [`ranges::wide_band`]: the union of the bands it spans, so that a
    /// wide range reads one list where it would read dozens.
    Wide {
        /// The price or integer attribute.
        field: Field,
        /// The wide band.
        band: i64,
    },
}

/// One thing the index holds for a document.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Entry {
    /// The document is in a posting list.
    List(PostingKey),
    /// The document has a term in one of its text fields.
    Term(TermKey),
    /// The document has `value` in a range field: an ordered key.
    Value(Field, i128),
}

/// What the index holds for each document of one product.
pub(crate) type Entries = BTreeMap<u64, BTreeSet<Entry>>;

/// Brings the index in step with the pending writes of `tx`. Run once per
/// write, after its operations and before its batch is built.
pub(crate) fn update<Sn: Snapshot>(tx: &mut Tx<'_, Sn>) -> Result<()> {
    let tenant = tx.view.tenant();
    // Each touched product, and whether the write touched its text: its
    // header or a variant. Only then can its terms change, so a price or
    // stock change, the most common write, analyzes no text.
    let mut products: BTreeMap<u64, bool> = BTreeMap::new();
    for (key, _) in tx.view.pending() {
        if let TenantKey::Product(product, part) = TenantKey::decode(tenant, key)? {
            let text = matches!(part, ProductKey::Header | ProductKey::Variant(_));
            *products.entry(product).or_default() |= text;
        }
    }

    // What changes, grouped by the key it is stored under.
    // Edits to posting blocks, by the block's key.
    let mut lists: BTreeMap<Vec<u8>, Vec<(u16, bool)>> = BTreeMap::new();
    let mut values: Vec<(Vec<u8>, bool)> = Vec::new();
    let mut owners: BTreeMap<u64, Vec<(u32, Option<u64>)>> = BTreeMap::new();
    for (product, text) in products {
        let range = layout::product_family(tenant, product);
        let before = entries(tenant, product, &tx.view.scan_before(&range)?, text)?;
        let after = entries(tenant, product, &tx.view.scan(&range)?, text)?;
        let empty = BTreeSet::new();
        let documents: BTreeSet<u64> = before.keys().chain(after.keys()).copied().collect();
        for document in documents {
            let (old, new) = (
                before.get(&document).unwrap_or(&empty),
                after.get(&document).unwrap_or(&empty),
            );
            let (block, low) = postings::split(document);
            let changes = new
                .difference(old)
                .map(|entry| (entry, true))
                .chain(old.difference(new).map(|entry| (entry, false)));
            for (entry, present) in changes {
                match entry {
                    Entry::List(list) => lists
                        .entry(layout::posting(tenant, list, block))
                        .or_default()
                        .push((low, present)),
                    Entry::Term(term) => lists
                        .entry(layout::term_posting(tenant, term, block))
                        .or_default()
                        .push((low, present)),
                    Entry::Value(field, value) => values.push((
                        layout::range_value(tenant, *field, *value, document),
                        present,
                    )),
                }
            }
            let (chunk, offset) = chunk_of(document);
            match (
                before.contains_key(&document),
                after.contains_key(&document),
            ) {
                (false, true) => owners
                    .entry(chunk)
                    .or_default()
                    .push((offset, Some(product))),
                (true, false) => owners.entry(chunk).or_default().push((offset, None)),
                _ => {}
            }
        }
    }

    for (key, edits) in lists {
        let mut container = match tx.view.raw(&key)? {
            Some(bytes) => decode_container(&bytes, &key)?,
            None => Container::new(),
        };
        for (low, present) in edits {
            if present {
                container.insert(low);
            } else {
                container.remove(low);
            }
        }
        if container.is_empty() {
            tx.delete(key)?;
        } else {
            tx.put_bytes(key, container.encode().into());
        }
    }
    for (key, present) in values {
        if present {
            tx.put_empty(key)?;
        } else {
            tx.delete(key)?;
        }
    }
    for (chunk, edits) in owners {
        let key = layout::documents(tenant, chunk);
        let mut map = tx
            .view
            .get::<stored::DocumentChunk>(&key)?
            .unwrap_or_default();
        for (offset, product) in edits {
            map.set(offset, product);
        }
        if map.is_empty() {
            tx.delete(key)?;
        } else {
            tx.put(key, &map)?;
        }
    }
    terms::update_value_terms(tx)
}

/// The documents of one product and the lists each is in, from the keys of
/// its family; empty for a product that does not exist. Without `text`,
/// the term entries are left out: callers that compare two states whose
/// text is the same can skip analyzing it.
pub(crate) fn entries(
    tenant: TenantId,
    product: u64,
    family: &[(Bytes, Bytes)],
    text: bool,
) -> Result<Entries> {
    let mut header = None;
    let mut variants: BTreeMap<u64, stored::Variant> = BTreeMap::new();
    let mut prices: HashMap<u64, stored::Price> = HashMap::new();
    let mut in_stock = HashSet::new();
    let mut withdrawn = HashSet::new();
    let mut categories = Vec::new();
    for (key, value) in family {
        match ProductKey::decode(tenant, product, key)? {
            ProductKey::Header => header = Some(stored::decode::<stored::ProductHeader>(value)?),
            ProductKey::Variant(v) => {
                variants.insert(v, stored::decode(value)?);
            }
            ProductKey::Price(v) => {
                prices.insert(v, stored::decode(value)?);
            }
            ProductKey::Stock(v) => {
                if stored::decode::<stored::Stock>(value)?.quantity > 0 {
                    in_stock.insert(v);
                }
            }
            ProductKey::Availability(v) => {
                if !stored::decode::<stored::Availability>(value)?.available {
                    withdrawn.insert(v);
                }
            }
            ProductKey::Category(c) => categories.push(c),
            ProductKey::Related(_) => {}
        }
    }
    let Some(header) = header else {
        return Ok(Entries::new());
    };
    let active = header.status() == stored::Status::Active;
    // The product's own text, analyzed once for all its variants.
    let product_terms = if text {
        terms::product_terms(&header)
    } else {
        BTreeSet::new()
    };
    let mut entries = Entries::new();
    for (v, variant) in variants {
        if variant.document == 0 {
            return Err(Error::Corruption(format!(
                "variant {:?} has no document number: it was written before the \
                 attribute index existed, so the data must be loaded again",
                variant.external_id
            )));
        }
        let mut lists = BTreeSet::new();
        if let Some(price) = prices.get(&v) {
            let currency = Currency::new(&price.currency).ok_or_else(|| {
                Error::Corruption(format!(
                    "variant {:?} is priced in {:?}, not an ISO 4217 code",
                    variant.external_id, price.currency
                ))
            })?;
            ranged(
                &mut lists,
                Field::Price { currency },
                price.amount_minor.into(),
            );
        }
        let mut attributes = header.attributes.clone();
        attributes.extend(variant.attributes.clone());
        if text {
            let terms = terms::variant_terms(&variant, &attributes);
            for term in product_terms.iter().cloned().chain(terms) {
                lists.insert(Entry::Term(term));
            }
        }
        for (attribute, value) in attributes {
            match value.value {
                Some(stored::Value::Enum(value)) => {
                    lists.insert(Entry::List(PostingKey::Value { attribute, value }));
                }
                Some(stored::Value::EnumSet(set)) => {
                    for value in set.values {
                        lists.insert(Entry::List(PostingKey::Value { attribute, value }));
                    }
                }
                Some(stored::Value::Bool(value)) => {
                    let value = u64::from(value);
                    lists.insert(Entry::List(PostingKey::Value { attribute, value }));
                }
                Some(stored::Value::Integer(value)) => {
                    ranged(&mut lists, Field::Integer { attribute }, value.into());
                }
                Some(stored::Value::Text(_)) | None => {}
            }
        }
        if active {
            lists.insert(Entry::List(PostingKey::Active));
        }
        for &category in &categories {
            lists.insert(Entry::List(PostingKey::Category { category }));
        }
        if prices.contains_key(&v) && in_stock.contains(&v) && !withdrawn.contains(&v) {
            lists.insert(Entry::List(PostingKey::Purchasable));
        }
        entries.insert(variant.document, lists);
    }
    Ok(entries)
}

/// A document's entries for `value` in a range field: its ordered key and
/// its band.
fn ranged(entries: &mut BTreeSet<Entry>, field: Field, value: i128) {
    entries.insert(Entry::Value(field, value));
    for list in ranges::band_lists(field, value) {
        entries.insert(Entry::List(list));
    }
}

/// The `Documents` chunk a document is mapped in, and its offset there.
pub(crate) fn chunk_of(document: u64) -> (u64, u32) {
    (
        document / DOCUMENTS_PER_CHUNK,
        (document % DOCUMENTS_PER_CHUNK) as u32,
    )
}

fn decode_container(bytes: &[u8], key: &[u8]) -> Result<Container> {
    Container::decode(bytes)
        .map_err(|error| Error::Corruption(format!("posting block {key:02X?}: {error}")))
}

impl<Sn: Snapshot> View<Sn> {
    /// The documents in one posting list.
    pub(crate) fn postings(&self, list: &PostingKey) -> Result<Postings> {
        let tenant = self.tenant();
        let mut blocks = Vec::new();
        for (key, value) in self.scan(&layout::posting_blocks(tenant, list))? {
            let (_, block) = layout::decode_posting(tenant, &key)?;
            blocks.push((block, decode_container(&value, &key)?));
        }
        Ok(Postings::from_blocks(blocks))
    }

    /// The products the documents belong to.
    #[cfg(test)]
    pub(crate) fn products_of(&self, documents: &Postings) -> Result<Postings> {
        Fold::new(self).products(documents)
    }
}

/// Folds sets of documents into their products, keeping the `Documents`
/// chunks it reads, so that the folds of one request read each chunk once.
pub(crate) struct Fold<'v, Sn> {
    view: &'v View<Sn>,
    chunks: HashMap<u64, stored::DocumentChunk>,
}

impl<'v, Sn: Snapshot> Fold<'v, Sn> {
    pub(crate) fn new(view: &'v View<Sn>) -> Fold<'v, Sn> {
        Fold {
            view,
            chunks: HashMap::new(),
        }
    }

    /// The products the documents belong to.
    ///
    /// Documents come in order, so consecutive ones share a chunk: the
    /// chunk in hand serves until a document leaves it, which keeps the
    /// cost per document at one vector index rather than a map lookup.
    pub(crate) fn products(&mut self, documents: &Postings) -> Result<Postings> {
        let mut products = Vec::with_capacity(documents.len() as usize);
        self.each(documents, |_, product| products.push(product))?;
        Ok(products.into_iter().collect())
    }

    /// Calls `visit` with each document and its product, in document order.
    pub(crate) fn each(
        &mut self,
        documents: &Postings,
        mut visit: impl FnMut(u64, u64),
    ) -> Result<()> {
        let mut current: Option<(u64, &stored::DocumentChunk)> = None;
        for document in documents.iter() {
            let (number, offset) = chunk_of(document);
            let map = match current {
                Some((loaded, map)) if loaded == number => map,
                _ => {
                    if !self.chunks.contains_key(&number) {
                        let chunk = self.read(number)?;
                        self.chunks.insert(number, chunk);
                    }
                    let map = &self.chunks[&number];
                    current = Some((number, map));
                    map
                }
            };
            visit(document, map.get(offset).ok_or_else(|| orphan(document))?);
        }
        Ok(())
    }

    /// The product a document belongs to.
    pub(crate) fn product(&mut self, document: u64) -> Result<u64> {
        let (number, offset) = chunk_of(document);
        if !self.chunks.contains_key(&number) {
            let chunk = self.read(number)?;
            self.chunks.insert(number, chunk);
        }
        self.chunks[&number]
            .get(offset)
            .ok_or_else(|| orphan(document))
    }

    fn read(&self, number: u64) -> Result<stored::DocumentChunk> {
        let key = layout::documents(self.view.tenant(), number);
        Ok(self.view.get(&key)?.unwrap_or_default())
    }
}

fn orphan(document: u64) -> Error {
    Error::Corruption(format!("document {document} belongs to no product"))
}
