//! What a write changed, as [`Tag`]s.
//!
//! The tags come from the keys the write's batch puts and deletes, not from
//! its operations: whatever an operation touches — the categories a deleted
//! product was in, the blocks that showed it — is in the batch, so a new
//! operation needs no code here. A key says which record changed, not which
//! field, so where a record holds fields that different answers show (a
//! product's header holds both the title a card shows and the description
//! only a page shows), the value before the write is compared with the
//! value after. A key rewritten with the same value changes nothing.
//!
//! The decisions behind this are in `docs/design.md` §14, *Materialized
//! answers*.

use std::collections::{BTreeSet, HashMap};

use prost::Message;
use storage::{Bytes, Snapshot};

use crate::catalog::View;
use crate::layout::{self, ProductKey, TenantKey};
use crate::model::Tag;
use crate::{Error, Result, stored};

/// The tags of everything the pending writes of `view` change.
pub(crate) fn changed<Sn: Snapshot>(view: &View<Sn>) -> Result<BTreeSet<Tag>> {
    let tenant = view.tenant();
    let mut names = Names::default();
    let mut tags = BTreeSet::new();
    for (key, after) in view.pending() {
        let before = view.before(key)?;
        if before.as_ref() == after {
            continue;
        }
        let both = |tags: &mut BTreeSet<Tag>, id: &str| {
            tags.insert(Tag::Product(id.to_owned()));
            tags.insert(Tag::ProductCard(id.to_owned()));
        };
        match TenantKey::decode(tenant, key)? {
            TenantKey::Product(product, part) => {
                let id = names.product(view, product)?;
                match part {
                    ProductKey::Header => {
                        let (old, new) = (
                            decode::<stored::ProductHeader>(before.as_ref())?,
                            decode::<stored::ProductHeader>(after)?,
                        );
                        let (card, page) = match (&old, &new) {
                            (Some(old), Some(new)) => {
                                let card = old.status != new.status || old.title != new.title;
                                let page = card
                                    || old.description != new.description
                                    || old.attributes != new.attributes;
                                (card, page)
                            }
                            _ => (true, true),
                        };
                        if card {
                            tags.insert(Tag::ProductCard(id.clone()));
                        }
                        if page {
                            tags.insert(Tag::Product(id));
                        }
                    }
                    ProductKey::Variant(_) => {
                        let (old, new) = (
                            decode::<stored::Variant>(before.as_ref())?,
                            decode::<stored::Variant>(after)?,
                        );
                        // A card shows which variants there are, through its
                        // price and whether it can be bought; a page also
                        // shows their SKUs and attributes.
                        if old.is_none() || new.is_none() {
                            both(&mut tags, &id);
                        } else {
                            tags.insert(Tag::Product(id));
                        }
                    }
                    ProductKey::Price(_) | ProductKey::Stock(_) | ProductKey::Availability(_) => {
                        both(&mut tags, &id);
                    }
                    ProductKey::Category(_) => {
                        // A page shows a breadcrumb per category, not the
                        // product's rank in it: a new rank changes listings,
                        // through the category's members.
                        if before.is_none() || after.is_none() {
                            tags.insert(Tag::Product(id));
                        }
                    }
                    ProductKey::Related(_) => {
                        tags.insert(Tag::Related(id));
                    }
                }
            }
            TenantKey::ProductByExternalId(id) => both(&mut tags, &id),
            TenantKey::Category(category) => {
                let (old, new) = (
                    decode::<stored::Category>(before.as_ref())?,
                    decode::<stored::Category>(after)?,
                );
                let shown = match (&old, &new) {
                    (Some(old), Some(new)) => {
                        old.name != new.name || old.slug != new.slug || old.path != new.path
                    }
                    _ => true,
                };
                if shown {
                    tags.insert(Tag::Category(names.category(view, category)?));
                }
            }
            TenantKey::CategoryByExternalId(id) => {
                tags.insert(Tag::Category(id));
            }
            TenantKey::CategoryMember(category) => {
                tags.insert(Tag::CategoryMembers(names.category(view, category)?));
            }
            TenantKey::Attribute(attribute) | TenantKey::AttributeValue(attribute) => {
                tags.insert(Tag::Attribute(names.attribute(view, attribute)?));
            }
            TenantKey::Shape(name) => {
                tags.insert(Tag::Shape(name));
            }
            TenantKey::Other => {}
        }
    }
    Ok(tags)
}

fn decode<M: Message + Default>(value: Option<&Bytes>) -> Result<Option<M>> {
    value.map(|value| stored::decode(value)).transpose()
}

/// The external ids of the records a write touched, from the records as the
/// write leaves them or, for those it deletes, as they were before it.
#[derive(Default)]
struct Names {
    products: HashMap<u64, String>,
    categories: HashMap<u64, String>,
    attributes: HashMap<u64, String>,
}

impl Names {
    fn product<Sn: Snapshot>(&mut self, view: &View<Sn>, id: u64) -> Result<String> {
        cached(&mut self.products, id, || {
            let key = layout::ProductKey::Header.encode(view.tenant(), id);
            Ok(either::<stored::ProductHeader, _>(view, &key, "product")?.external_id)
        })
    }

    fn category<Sn: Snapshot>(&mut self, view: &View<Sn>, id: u64) -> Result<String> {
        cached(&mut self.categories, id, || {
            let key = layout::category(view.tenant(), id);
            Ok(either::<stored::Category, _>(view, &key, "category")?.external_id)
        })
    }

    fn attribute<Sn: Snapshot>(&mut self, view: &View<Sn>, id: u64) -> Result<String> {
        cached(&mut self.attributes, id, || {
            let key = layout::attribute(view.tenant(), id);
            Ok(either::<stored::Attribute, _>(view, &key, "attribute")?.name)
        })
    }
}

fn cached(
    names: &mut HashMap<u64, String>,
    id: u64,
    look_up: impl FnOnce() -> Result<String>,
) -> Result<String> {
    if let Some(name) = names.get(&id) {
        return Ok(name.clone());
    }
    let name = look_up()?;
    names.insert(id, name.clone());
    Ok(name)
}

/// The record at `key` after the pending writes, or before them if they
/// delete it.
fn either<M: Message + Default, Sn: Snapshot>(
    view: &View<Sn>,
    key: &[u8],
    what: &str,
) -> Result<M> {
    if let Some(record) = view.get(key)? {
        return Ok(record);
    }
    match view.before(key)? {
        Some(value) => stored::decode(&value),
        None => Err(Error::Corruption(format!(
            "a write touched {what} key {key:02X?}, which has no record"
        ))),
    }
}
