//! Facet counts: how many products of a category carry each value of each
//! facet, under the filters a shopper has ticked.
//!
//! All of it is set arithmetic over the attribute index, computed per
//! request from one snapshot:
//!
//! - the documents in scope are the union of the category lists of the
//!   category's subtree, intersected with `Active` (and `Purchasable` when
//!   asked);
//! - a filter on one attribute is the union of its values' lists, or a
//!   range; filters on different attributes are intersected;
//! - a facet is counted against every filter but its own (disjunctive
//!   counting), so a ticked value's siblings show what ticking them would
//!   give;
//! - a count is of products: the documents are folded into their products
//!   after the intersection, so a product counts only if one variant has
//!   the value and passes the other filters.
//!
//! The decisions are in `docs/design.md` §14, *Facet counts*.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use postings::Postings;
use storage::Snapshot;

use crate::attributes::kind_of;
use crate::catalog::{Reader, View};
use crate::index::{Fold, PostingKey};
use crate::model::{
    AttributeKind, Facet, FacetCount, FacetCounts, FacetQuery, FacetValue, Filter, MAX_BOUNDARIES,
    MAX_FACETS,
};
use crate::ranges::{Currency, Field};
use crate::{Error, Result, layout, stored};

/// What a filter narrows, and so which facet it does not apply to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Dimension {
    Attribute(u64),
    Price,
}

impl<Sn: Snapshot> Reader<Sn> {
    /// Counts the facets of `query`. `None` when its category does not
    /// exist.
    pub fn facet_counts(&self, query: &FacetQuery) -> Result<Option<FacetCounts>> {
        let view = &self.view;
        check_facets(&query.facets)?;
        let Some(category) = view.category_id(&query.category)? else {
            return Ok(None);
        };
        let scope = visible(view, in_subtree(view, category)?, query.only_purchasable)?;
        let narrowed = Narrowed::new(view, scope, &query.filters)?;
        let mut fold = Fold::new(view);
        let total = fold.products(&narrowed.matched())?.len();
        let facets = narrowed.counts(&mut fold, &query.facets)?;
        Ok(Some(FacetCounts { total, facets }))
    }
}

/// Checks a request's facets: not too many, none twice.
pub(crate) fn check_facets(facets: &[Facet]) -> Result<()> {
    if facets.len() > MAX_FACETS {
        return Err(Error::Invalid(format!(
            "{} facets, more than {MAX_FACETS}",
            facets.len()
        )));
    }
    if facets.iter().collect::<HashSet<_>>().len() < facets.len() {
        return Err(Error::Invalid("a facet is asked for twice".into()));
    }
    Ok(())
}

/// `documents` that a storefront shows: active, and purchasable if asked.
pub(crate) fn visible<Sn: Snapshot>(
    view: &View<Sn>,
    documents: Postings,
    only_purchasable: bool,
) -> Result<Postings> {
    let mut documents = documents.intersection(&view.postings(&PostingKey::Active)?);
    if only_purchasable {
        documents = documents.intersection(&view.postings(&PostingKey::Purchasable)?);
    }
    Ok(documents)
}

/// The documents in a scope, and the filters that narrow them, kept apart
/// so that each facet can be counted against every filter but its own.
pub(crate) struct Narrowed<'v, Sn> {
    view: &'v View<Sn>,
    scope: Postings,
    filters: BTreeMap<Dimension, Postings>,
    /// The values each values filter ticks, by attribute.
    ticked: BTreeMap<u64, BTreeSet<u64>>,
}

impl<'v, Sn: Snapshot> Narrowed<'v, Sn> {
    /// Resolves `filters` over `scope`. At most one filter per attribute
    /// and one for price.
    pub(crate) fn new(view: &'v View<Sn>, scope: Postings, filters: &[Filter]) -> Result<Self> {
        let mut resolved: BTreeMap<Dimension, Postings> = BTreeMap::new();
        let mut ticked: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
        for filter in filters {
            let (dimension, documents) = resolve_filter(view, filter, &mut ticked)?;
            if resolved.insert(dimension, documents).is_some() {
                return Err(Error::Invalid(format!(
                    "two filters on the same {}",
                    match dimension {
                        Dimension::Attribute(_) => "attribute",
                        Dimension::Price => "price",
                    }
                )));
            }
        }
        Ok(Narrowed {
            view,
            scope,
            filters: resolved,
            ticked,
        })
    }

    /// The documents in scope that pass every filter.
    pub(crate) fn matched(&self) -> Postings {
        self.base(None)
    }

    /// The documents in scope that pass every filter but `except`'s.
    fn base(&self, except: Option<Dimension>) -> Postings {
        self.filters
            .iter()
            .filter(|(dimension, _)| Some(**dimension) != except)
            .fold(self.scope.clone(), |documents, (_, filter)| {
                documents.intersection(filter)
            })
    }

    /// The counts of each facet, in order, each against every filter but
    /// its own.
    pub(crate) fn counts(
        &self,
        fold: &mut Fold<'_, Sn>,
        facets: &[Facet],
    ) -> Result<Vec<Vec<FacetCount>>> {
        let view = self.view;
        let mut all = Vec::with_capacity(facets.len());
        for facet in facets {
            let counts = match facet {
                Facet::Values { attribute } => {
                    let (id, values) = facet_values(view, attribute)?;
                    let documents = self.base(Some(Dimension::Attribute(id)));
                    let ticked = self.ticked.get(&id);
                    let mut counts = Vec::new();
                    for (value, name) in values {
                        let list = view.postings(&PostingKey::Value {
                            attribute: id,
                            value,
                        })?;
                        let products = fold.products(&documents.intersection(&list))?.len();
                        if products > 0 || ticked.is_some_and(|ticked| ticked.contains(&value)) {
                            counts.push(FacetCount {
                                value: FacetValue::Value(name),
                                products,
                            });
                        }
                    }
                    counts
                }
                Facet::Integer {
                    attribute,
                    boundaries,
                } => {
                    let id = integer_attribute(view, attribute)?;
                    let boundaries: Vec<i128> = boundaries.iter().map(|&b| b.into()).collect();
                    check_boundaries(&boundaries, i64::MIN.into())?;
                    let documents = self.base(Some(Dimension::Attribute(id)));
                    let field = Field::Integer { attribute: id };
                    bands(view, fold, field, &documents, &boundaries, |min, max| {
                        FacetValue::Integer {
                            min: min.map(|min| min as i64),
                            max: max.map(|max| max as i64),
                        }
                    })?
                }
                Facet::Price {
                    currency,
                    boundaries,
                } => {
                    let currency = currency_of(currency)?;
                    let boundaries: Vec<i128> = boundaries.iter().map(|&b| b.into()).collect();
                    check_boundaries(&boundaries, 0)?;
                    let documents = self.base(Some(Dimension::Price));
                    let field = Field::Price { currency };
                    bands(view, fold, field, &documents, &boundaries, |min, max| {
                        FacetValue::Price {
                            min: min.map(|min| min as u64),
                            max: max.map(|max| max as u64),
                        }
                    })?
                }
            };
            all.push(counts);
        }
        Ok(all)
    }
}

/// The documents of the products in `category` or any category under it.
pub(crate) fn in_subtree<Sn: Snapshot>(view: &View<Sn>, category: u64) -> Result<Postings> {
    let tenant = view.tenant();
    let path = view.category_record(category)?.path;
    let mut documents = Postings::new();
    for (key, _) in view.scan(&layout::category_subtree(tenant, &path))? {
        let path = layout::decode_category_tree(tenant, &key)?;
        let category = *path.last().expect("tree paths are not empty");
        documents = documents.union(&view.postings(&PostingKey::Category { category })?);
    }
    Ok(documents)
}

/// A filter's dimension and the documents that pass it. Records the values
/// a values filter ticks in `ticked`.
fn resolve_filter<Sn: Snapshot>(
    view: &View<Sn>,
    filter: &Filter,
    ticked: &mut BTreeMap<u64, BTreeSet<u64>>,
) -> Result<(Dimension, Postings)> {
    Ok(match filter {
        Filter::Values { attribute, values } => {
            if values.is_empty() {
                return Err(Error::Invalid(format!(
                    "the filter on {attribute:?} has no values"
                )));
            }
            let (id, declared) = facet_values(view, attribute)?;
            let mut documents = Postings::new();
            for value in values {
                let (value, _) =
                    declared
                        .iter()
                        .find(|(_, name)| name == value)
                        .ok_or_else(|| {
                            Error::Invalid(format!(
                                "{value:?} is not a value of attribute {attribute:?}"
                            ))
                        })?;
                ticked.entry(id).or_default().insert(*value);
                let list = view.postings(&PostingKey::Value {
                    attribute: id,
                    value: *value,
                })?;
                documents = documents.union(&list);
            }
            (Dimension::Attribute(id), documents)
        }
        Filter::Integer {
            attribute,
            min,
            max,
        } => {
            let id = integer_attribute(view, attribute)?;
            let field = Field::Integer { attribute: id };
            let documents = view.range(field, min.map(Into::into), max.map(Into::into))?;
            (Dimension::Attribute(id), documents)
        }
        Filter::Price { currency, min, max } => {
            let field = Field::Price {
                currency: currency_of(currency)?,
            };
            let documents = view.range(field, min.map(Into::into), max.map(Into::into))?;
            (Dimension::Price, documents)
        }
    })
}

/// An enum, enum set or bool attribute's id and its values, as (value,
/// name), in the order they were declared: `false` then `true` for a bool.
fn facet_values<Sn: Snapshot>(view: &View<Sn>, name: &str) -> Result<(u64, Vec<(u64, String)>)> {
    let (id, def) = defined(view, name)?;
    let values = match kind_of(&def)? {
        AttributeKind::Bool => vec![(0, "false".to_owned()), (1, "true".to_owned())],
        AttributeKind::Enum | AttributeKind::EnumSet => {
            let tenant = view.tenant();
            view.scan(&layout::attribute_values(tenant, id))?
                .into_iter()
                .map(|(key, value)| {
                    let value_id = layout::decode_attribute_value(tenant, &key)?;
                    Ok((value_id, stored::decode::<stored::Name>(&value)?.name))
                })
                .collect::<Result<_>>()?
        }
        AttributeKind::Integer { .. } | AttributeKind::Text => {
            return Err(Error::Invalid(format!(
                "attribute {name:?} is not an enum, enum set or bool"
            )));
        }
    };
    Ok((id, values))
}

fn integer_attribute<Sn: Snapshot>(view: &View<Sn>, name: &str) -> Result<u64> {
    let (id, def) = defined(view, name)?;
    match kind_of(&def)? {
        AttributeKind::Integer { .. } => Ok(id),
        _ => Err(Error::Invalid(format!(
            "attribute {name:?} is not an integer"
        ))),
    }
}

fn defined<Sn: Snapshot>(view: &View<Sn>, name: &str) -> Result<(u64, stored::Attribute)> {
    view.attribute(name)?
        .ok_or_else(|| Error::Invalid(format!("attribute {name:?} is not defined")))
}

pub(crate) fn currency_of(code: &str) -> Result<Currency> {
    Currency::new(code)
        .ok_or_else(|| Error::Invalid(format!("currency {code:?} is not an ISO 4217 code")))
}

/// Checks that band boundaries are strictly increasing, not too many, and
/// above `lowest`, so that every band holds at least one value.
fn check_boundaries(boundaries: &[i128], lowest: i128) -> Result<()> {
    if boundaries.is_empty() || boundaries.len() > MAX_BOUNDARIES {
        return Err(Error::Invalid(format!(
            "a band facet needs 1 to {MAX_BOUNDARIES} boundaries, got {}",
            boundaries.len()
        )));
    }
    if boundaries[0] <= lowest || boundaries.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::Invalid(format!(
            "boundaries must be strictly increasing and above {lowest}"
        )));
    }
    Ok(())
}

/// The counts of the bands `boundaries` cut `field` into, among
/// `documents`.
fn bands<Sn: Snapshot>(
    view: &View<Sn>,
    fold: &mut Fold<'_, Sn>,
    field: Field,
    documents: &Postings,
    boundaries: &[i128],
    value: impl Fn(Option<i128>, Option<i128>) -> FacetValue,
) -> Result<Vec<FacetCount>> {
    let lows = std::iter::once(None).chain(boundaries.iter().copied().map(Some));
    let highs = boundaries
        .iter()
        .map(|&boundary| Some(boundary - 1))
        .chain(std::iter::once(None));
    lows.zip(highs)
        .map(|(min, max)| {
            let band = view.range(field, min, max)?;
            Ok(FacetCount {
                value: value(min, max),
                products: fold.products(&documents.intersection(&band))?.len(),
            })
        })
        .collect()
}
