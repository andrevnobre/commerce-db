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
//! Integer and text attributes are not indexed here: ranges and terms need
//! structures of their own.
//!
//! The decisions are in `docs/design.md` §14, *The attribute index*.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use keys::TenantId;
use postings::{Container, Postings};
use storage::{Bytes, Snapshot};

use crate::catalog::{Tx, View};
use crate::layout::{self, ProductKey, TenantKey};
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
}

/// The posting lists each document of one product is in.
pub(crate) type Entries = BTreeMap<u64, BTreeSet<PostingKey>>;

/// Brings the index in step with the pending writes of `tx`. Run once per
/// write, after its operations and before its batch is built.
pub(crate) fn update<Sn: Snapshot>(tx: &mut Tx<'_, Sn>) -> Result<()> {
    let tenant = tx.view.tenant();
    let mut products = BTreeSet::new();
    for (key, _) in tx.view.pending() {
        if let TenantKey::Product(product, _) = TenantKey::decode(tenant, key)? {
            products.insert(product);
        }
    }

    // What changes, grouped by the key it is stored under.
    let mut lists: BTreeMap<(PostingKey, u64), Vec<(u16, bool)>> = BTreeMap::new();
    let mut owners: BTreeMap<u64, Vec<(u32, Option<u64>)>> = BTreeMap::new();
    for product in products {
        let range = layout::product_family(tenant, product);
        let before = entries(tenant, product, &tx.view.scan_before(&range)?)?;
        let after = entries(tenant, product, &tx.view.scan(&range)?)?;
        let empty = BTreeSet::new();
        let documents: BTreeSet<u64> = before.keys().chain(after.keys()).copied().collect();
        for document in documents {
            let (old, new) = (
                before.get(&document).unwrap_or(&empty),
                after.get(&document).unwrap_or(&empty),
            );
            let (block, low) = postings::split(document);
            for list in new.difference(old) {
                lists.entry((*list, block)).or_default().push((low, true));
            }
            for list in old.difference(new) {
                lists.entry((*list, block)).or_default().push((low, false));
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

    for ((list, block), edits) in lists {
        let key = layout::posting(tenant, &list, block);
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
    for (chunk, edits) in owners {
        let key = layout::documents(tenant, chunk);
        let mut map = tx
            .view
            .get::<stored::DocumentChunk>(&key)?
            .unwrap_or_default();
        for (offset, product) in edits {
            match product {
                Some(product) => map.products.insert(offset, product),
                None => map.products.remove(&offset),
            };
        }
        if map.products.is_empty() {
            tx.delete(key)?;
        } else {
            tx.put(key, &map)?;
        }
    }
    Ok(())
}

/// The documents of one product and the lists each is in, from the keys of
/// its family; empty for a product that does not exist.
pub(crate) fn entries(
    tenant: TenantId,
    product: u64,
    family: &[(Bytes, Bytes)],
) -> Result<Entries> {
    let mut header = None;
    let mut variants: BTreeMap<u64, stored::Variant> = BTreeMap::new();
    let mut priced = HashSet::new();
    let mut in_stock = HashSet::new();
    let mut withdrawn = HashSet::new();
    for (key, value) in family {
        match ProductKey::decode(tenant, product, key)? {
            ProductKey::Header => header = Some(stored::decode::<stored::ProductHeader>(value)?),
            ProductKey::Variant(v) => {
                variants.insert(v, stored::decode(value)?);
            }
            ProductKey::Price(v) => {
                priced.insert(v);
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
            ProductKey::Category(_) | ProductKey::Related(_) => {}
        }
    }
    let Some(header) = header else {
        return Ok(Entries::new());
    };
    let active = header.status() == stored::Status::Active;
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
        if active {
            lists.insert(PostingKey::Active);
        }
        if priced.contains(&v) && in_stock.contains(&v) && !withdrawn.contains(&v) {
            lists.insert(PostingKey::Purchasable);
        }
        let mut attributes = header.attributes.clone();
        attributes.extend(variant.attributes);
        for (attribute, value) in attributes {
            let mut add = |value| {
                lists.insert(PostingKey::Value { attribute, value });
            };
            match value.value {
                Some(stored::Value::Enum(value)) => add(value),
                Some(stored::Value::EnumSet(set)) => set.values.into_iter().for_each(add),
                Some(stored::Value::Bool(value)) => add(u64::from(value)),
                Some(stored::Value::Integer(_) | stored::Value::Text(_)) | None => {}
            }
        }
        entries.insert(variant.document, lists);
    }
    Ok(entries)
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

// Read by the tests now, and by the facet and search shapes next.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by the tests until the shapes use it")
)]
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
    pub(crate) fn products_of(&self, documents: &Postings) -> Result<Postings> {
        let mut products = Postings::new();
        let mut chunk: Option<(u64, stored::DocumentChunk)> = None;
        for document in documents.iter() {
            let (number, offset) = chunk_of(document);
            if chunk.as_ref().is_none_or(|(loaded, _)| *loaded != number) {
                let key = layout::documents(self.tenant(), number);
                chunk = Some((number, self.get(&key)?.unwrap_or_default()));
            }
            let (_, map) = chunk.as_ref().expect("loaded above");
            let product = map.products.get(&offset).ok_or_else(|| {
                Error::Corruption(format!("document {document} belongs to no product"))
            })?;
            products.insert(*product);
        }
        Ok(products)
    }
}
