//! The agreement check: before comparing how fast two systems become
//! fresh, check that they give the same answers on a fresh catalog. If
//! they don't, the comparison would be between two different shops.
//!
//! Both systems hold the same catalog file. For a sample of it, every
//! surface is read from both and compared:
//!
//! - product pages: the same variants, prices, stock and price;
//! - category listings: the same products in the same order, at the same
//!   prices, and whether more pages follow;
//! - related blocks: the same products in the same order;
//! - facet counts: the same count for every value and price band, with no
//!   filter and with filters ticked;
//! - search: the same number of matches and, when they fit in a page, the
//!   same set of products. Not the same order: ranking is where a search
//!   engine is meant to be better, and #124 measures it.

use std::collections::BTreeSet;

use server::proto;
use stack::app::{App, Card, Counted, Counts, Facet, Filter, Listing, Page, Query, Variant};
use stack::file::{Kind, Line};

use crate::Result;
use crate::engine::{Clients, Server};

/// Search results compared as sets when there are at most this many.
const SEARCH_PAGE: u32 = 100;

/// What the check found.
#[derive(Debug, Default)]
pub struct Agreement {
    /// Answers compared, per surface.
    pub compared: [(&'static str, u64); 5],
    /// The answers that differed, described; at most [`SHOWN`] kept.
    pub differences: Vec<String>,
    /// How many differed in all.
    pub differing: u64,
}

/// Differences kept for the report.
const SHOWN: usize = 20;

impl Agreement {
    fn compare<T: PartialEq + std::fmt::Debug>(
        &mut self,
        surface: usize,
        what: &str,
        engine: &T,
        stack: &T,
    ) {
        self.compared[surface].1 += 1;
        if engine != stack {
            self.differing += 1;
            if self.differences.len() < SHOWN {
                self.differences
                    .push(format!("{what}:\n  engine {engine:?}\n  stack  {stack:?}"));
            }
        }
    }
}

/// Compares the engine's tenant in `server` with the stack behind `app`,
/// both loaded from `lines`, on about `sample` products and categories.
pub async fn agree(server: &Server, app: &App, lines: &[Line], sample: usize) -> Result<Agreement> {
    let mut engine = Clients::connect(server).await?;
    let tenant = server.tenant.clone();
    let mut agreement = Agreement {
        compared: [
            ("page", 0),
            ("listing", 0),
            ("related", 0),
            ("facets", 0),
            ("search", 0),
        ],
        ..Agreement::default()
    };
    let products: Vec<&stack::file::Product> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Product(p) => Some(p),
            _ => None,
        })
        .collect();
    let categories: Vec<&stack::file::Category> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Category(c) => Some(c),
            _ => None,
        })
        .collect();
    let every = |n: usize| (n / sample.max(1)).max(1);

    for p in products.iter().step_by(every(products.len())) {
        let response = engine
            .storefront
            .get_product(proto::GetProductRequest {
                tenant: tenant.clone(),
                product: p.id.clone(),
                at_least: Vec::new(),
            })
            .await?
            .into_inner();
        let ours = response.product.map(|view| {
            let mut variants: Vec<Variant> = view
                .variants
                .iter()
                .map(|v| Variant {
                    sku: v.sku.clone(),
                    price: v.price.as_ref().map_or(0, |p| p.amount_minor),
                    stock: v.stock,
                })
                .collect();
            variants.sort_by(|a, b| a.sku.cmp(&b.sku));
            Page {
                id: view.id,
                title: view.title,
                variants,
                price_from: view.price_from.map(|p| p.amount_minor),
            }
        });
        let theirs = app.page(&p.id).await?;
        agreement.compare(0, &format!("page {}", p.id), &ours, &theirs);

        let response = engine
            .storefront
            .related_block(proto::RelatedBlockRequest {
                tenant: tenant.clone(),
                product: p.id.clone(),
                limit: 10,
                at_least: Vec::new(),
            })
            .await?
            .into_inner();
        let ours = response.related.map(|r| cards(&r.products));
        let theirs = app.related(&p.id, 10).await?;
        agreement.compare(2, &format!("related {}", p.id), &ours, &theirs);
    }

    for c in categories.iter().step_by(every(categories.len())) {
        for page in 0..2 {
            let response = engine
                .storefront
                .list_category_page(proto::ListCategoryPageRequest {
                    tenant: tenant.clone(),
                    category: c.id.clone(),
                    page,
                    size: 24,
                    at_least: Vec::new(),
                })
                .await?
                .into_inner();
            let ours = response.page.map(|page| Listing {
                cards: cards(&page.products),
                has_next: page.has_next,
            });
            let theirs = app.listing(&c.id, page, 24).await?;
            agreement.compare(1, &format!("listing {} page {page}", c.id), &ours, &theirs);
        }
    }

    let facets = facets_of(lines);
    for c in categories.iter().step_by(every(categories.len()) * 4) {
        for filters in filter_sets(lines) {
            let query = Query {
                text: String::new(),
                category: Some(c.id.clone()),
                filters,
            };
            let response = engine
                .storefront
                .facet_counts(proto::FacetCountsRequest {
                    tenant: tenant.clone(),
                    category: c.id.clone(),
                    filters: query.filters.iter().map(filter).collect(),
                    facets: facets.iter().map(facet).collect(),
                    only_purchasable: false,
                    at_least: Vec::new(),
                })
                .await?
                .into_inner();
            let ours = response.result.map(|result| counts(&result));
            let theirs = app.facets(&query, &facets).await?;
            agreement.compare(
                3,
                &format!("facets of {} with {:?}", c.id, query.filters),
                &ours,
                &theirs,
            );
        }
    }

    for text in searches(&products) {
        let query = Query {
            text: text.clone(),
            category: None,
            filters: Vec::new(),
        };
        let response = engine
            .storefront
            .search_products(proto::SearchProductsRequest {
                tenant: tenant.clone(),
                text: text.clone(),
                category: None,
                filters: Vec::new(),
                facets: Vec::new(),
                only_purchasable: false,
                sort: None,
                page: 0,
                size: SEARCH_PAGE,
                at_least: Vec::new(),
            })
            .await?
            .into_inner();
        let ours = response.page.map_or((0, BTreeSet::new()), |page| {
            (
                page.total,
                ids(page.total, page.products.iter().map(|c| &c.id)),
            )
        });
        let found = app.search(&query, 0, SEARCH_PAGE).await?;
        let theirs = (
            found.total,
            ids(found.total, found.cards.iter().map(|c| &c.id)),
        );
        agreement.compare(4, &format!("search {text:?}"), &ours, &theirs);
    }
    Ok(agreement)
}

/// The ids of a result, when the whole result fits in a page; none
/// otherwise, for only the totals compare.
fn ids<'a>(total: u64, cards: impl Iterator<Item = &'a String>) -> BTreeSet<String> {
    if total > u64::from(SEARCH_PAGE) {
        return BTreeSet::new();
    }
    cards.cloned().collect()
}

fn cards(products: &[proto::ProductCard]) -> Vec<Card> {
    products
        .iter()
        .map(|card| Card {
            id: card.id.clone(),
            title: card.title.clone(),
            price_from: card.price_from.as_ref().map(|p| p.amount_minor),
        })
        .collect()
}

fn counts(result: &proto::FacetCountsResult) -> Counts {
    let facets = result
        .facets
        .iter()
        .map(|facet| {
            let mut counts: Vec<(Counted, u64)> = facet
                .counts
                .iter()
                .filter(|count| count.products > 0)
                .filter_map(|count| {
                    let counted = match count.value.as_ref()? {
                        proto::facet_count::Value::Name(name) => Counted::Value(name.clone()),
                        proto::facet_count::Value::Price(band) => Counted::Band(band.min, band.max),
                        proto::facet_count::Value::Integer(_) => return None,
                    };
                    Some((counted, count.products))
                })
                .collect();
            counts.sort();
            counts
        })
        .collect();
    Counts {
        total: result.total,
        facets,
    }
}

fn filter(filter: &Filter) -> proto::Filter {
    use proto::filter::Filter as F;
    let filter = match filter {
        Filter::Values { attribute, values } => F::Values(proto::ValuesFilter {
            attribute: attribute.clone(),
            values: values.clone(),
        }),
        Filter::Integer {
            attribute,
            min,
            max,
        } => F::Integer(proto::IntegerRange {
            attribute: attribute.clone(),
            min: *min,
            max: *max,
        }),
        Filter::Price { min, max } => F::Price(proto::PriceRange {
            currency: "BRL".into(),
            min: *min,
            max: *max,
        }),
    };
    proto::Filter {
        filter: Some(filter),
    }
}

pub(crate) fn facet(facet: &Facet) -> proto::Facet {
    use proto::facet::Facet as F;
    let facet = match facet {
        Facet::Values(attribute) => F::Values(proto::ValuesFacet {
            attribute: attribute.clone(),
        }),
        Facet::Price(boundaries) => F::Price(proto::PriceBands {
            currency: "BRL".into(),
            boundaries: boundaries.clone(),
        }),
    };
    proto::Facet { facet: Some(facet) }
}

/// Every enum, enum set and bool attribute, and price bands.
pub(crate) fn facets_of(lines: &[Line]) -> Vec<Facet> {
    let mut facets: Vec<Facet> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Attribute(a) if matches!(a.kind, Kind::Enum | Kind::EnumSet | Kind::Bool) => {
                Some(Facet::Values(a.name.clone()))
            }
            _ => None,
        })
        .collect();
    facets.push(Facet::Price(vec![5_000, 10_000, 20_000, 40_000]));
    facets
}

/// No filter; one value of each enum attribute; a price range; and two
/// filters at once.
fn filter_sets(lines: &[Line]) -> Vec<Vec<Filter>> {
    let mut sets = vec![Vec::new()];
    let mut firsts = Vec::new();
    for line in lines {
        if let Line::Attribute(a) = line
            && matches!(a.kind, Kind::Enum | Kind::EnumSet)
            && let Some(value) = a.values.get(a.values.len() / 2)
        {
            let filter = Filter::Values {
                attribute: a.name.clone(),
                values: vec![value.clone()],
            };
            sets.push(vec![filter.clone()]);
            firsts.push(filter);
        }
    }
    let price = Filter::Price {
        min: Some(10_000),
        max: Some(30_000),
    };
    sets.push(vec![price.clone()]);
    if let Some(first) = firsts.first() {
        sets.push(vec![first.clone(), price]);
    }
    sets
}

/// Every word of the titles alone, and pairs of the most common ones.
pub(crate) fn searches(products: &[&stack::file::Product]) -> Vec<String> {
    let mut words: Vec<(usize, String)> = Vec::new();
    for p in products {
        for word in p.title.split_whitespace() {
            match words.iter_mut().find(|(_, w)| w == word) {
                Some((n, _)) => *n += 1,
                None => words.push((1, word.to_owned())),
            }
        }
    }
    words.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut searches: Vec<String> = words.iter().map(|(_, w)| format!("{w} ")).collect();
    for pair in words.iter().take(12).collect::<Vec<_>>().windows(2) {
        searches.push(format!("{} {} ", pair[0].1, pair[1].1));
    }
    searches
}
