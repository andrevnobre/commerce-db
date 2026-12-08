//! What the probe measures: a system holding the probe's catalog, read and
//! written through the same few calls whatever it is.

use std::time::{Duration, Instant};

use catalog::{
    Facet, FacetQuery, FacetValue, Filter, ImportMode, Request, SearchQuery, Sort, TenantId,
    WriteOp,
};
use shapes::{
    Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, RelatedBlock,
    RelatedParams, SearchProducts,
};
use storage::Storage;

use crate::{Config, Error, Imported, Result, Surface, brl, category_of, product, shown_by, sku};

/// Which price band of a facet count holds a product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    /// No band counts it: the index lost its price.
    None,
    /// The band below the first boundary.
    Below,
    /// The band from this boundary up to the next.
    From(u64),
}

/// A system holding the probe's catalog ([`crate::catalog_ops`]). Products
/// are numbered as the probe numbers them; ids, categories and related
/// blocks follow [`crate::product`], [`crate::category_of`] and
/// [`crate::shown_by`].
///
/// Calls block, and may come from many threads at once.
pub trait Target: Sync {
    /// What this is, for reports.
    fn name(&self) -> String;

    /// Sets product `p`'s only variant to `price`, durably, as write
    /// number `write`; returns once the system acknowledges it.
    fn set_price(&self, write: usize, p: usize, price: u64) -> Result<()>;

    /// The price product `p` shows on `surface`: its page, its card in its
    /// category's listing, or its card in the related block of the product
    /// that shows it. Only for those three surfaces.
    fn price(&self, surface: Surface, p: usize) -> Result<u64>;

    /// Searches for product `p` by its own id, filtered to prices of at
    /// least `min`: the price on its card, or `None` if it is not found.
    fn search(&self, p: usize, min: u64) -> Result<Option<u64>>;

    /// Counts the products of `p`'s category whose attribute `n` is `p`,
    /// in price bands cut at `boundaries`: the band that counts it.
    fn facet_band(&self, p: usize, boundaries: &[u64]) -> Result<Band>;

    /// Imports `config.import` products of their own while the probe runs.
    /// Only a target in this process can.
    fn import(&self, config: &Config) -> Result<Imported> {
        let _ = config;
        Err(Error::Config(format!(
            "{} cannot import beside the probe",
            self.name()
        )))
    }
}

/// The engine in this process, read through its public API as a storefront
/// would.
pub struct InProcess<'a, S> {
    engine: &'a Engine<S>,
    tenant: TenantId,
    per_category: usize,
    products: usize,
}

impl<'a, S> InProcess<'a, S> {
    /// Tenant `tenant` of `engine`, holding the probe's catalog of
    /// `products` products, `per_category` per category.
    pub fn new(
        engine: &'a Engine<S>,
        tenant: TenantId,
        per_category: usize,
        products: usize,
    ) -> Self {
        InProcess {
            engine,
            tenant,
            per_category,
            products,
        }
    }

    fn missing(&self, surface: Surface, p: usize, what: &str) -> Error {
        Error::Missing(format!(
            "{} has no {what} for {}",
            surface.name(),
            product(p)
        ))
    }
}

impl<S: Storage> Target for InProcess<'_, S> {
    fn name(&self) -> String {
        "this engine, in process".into()
    }

    fn set_price(&self, write: usize, p: usize, price: u64) -> Result<()> {
        self.engine.apply(
            self.tenant,
            &Request {
                idempotency_key: format!("w{write}"),
                ops: vec![WriteOp::SetPrice {
                    sku: sku(p),
                    price: brl(price),
                }],
            },
        )?;
        Ok(())
    }

    fn price(&self, surface: Surface, p: usize) -> Result<u64> {
        let (engine, tenant) = (self.engine, self.tenant);
        let missing = |what: &str| self.missing(surface, p, what);
        let price = match surface {
            Surface::Page => engine
                .answer::<GetProduct>(tenant, &product(p), None)?
                .output
                .as_ref()
                .as_ref()
                .ok_or_else(|| missing("page"))?
                .price_from
                .clone(),
            Surface::Listing => {
                let params = PageParams {
                    category: category_of(p, self.per_category),
                    page: 0,
                    size: self.per_category as u32,
                };
                let answer = engine.answer::<ListCategoryPage>(tenant, &params, None)?;
                let page = answer
                    .output
                    .as_ref()
                    .as_ref()
                    .ok_or_else(|| missing("listing"))?;
                let id = product(p);
                page.products
                    .iter()
                    .find(|card| card.id == id)
                    .ok_or_else(|| missing("card"))?
                    .price_from
                    .clone()
            }
            Surface::Related => {
                let params = RelatedParams {
                    product: product(shown_by(p, self.products)),
                    limit: 1,
                };
                let answer = engine.answer::<RelatedBlock>(tenant, &params, None)?;
                let cards = answer
                    .output
                    .as_ref()
                    .as_ref()
                    .ok_or_else(|| missing("block"))?;
                cards
                    .first()
                    .ok_or_else(|| missing("card"))?
                    .price_from
                    .clone()
            }
            Surface::Facets | Surface::Search => {
                return Err(Error::Config(format!(
                    "no price call for {}",
                    surface.name()
                )));
            }
        };
        Ok(price.ok_or_else(|| missing("price"))?.amount_minor)
    }

    fn search(&self, p: usize, min: u64) -> Result<Option<u64>> {
        let missing = |what: &str| self.missing(Surface::Search, p, what);
        let query = SearchQuery {
            text: format!("{} ", product(p)),
            category: None,
            filters: vec![Filter::Price {
                currency: "BRL".into(),
                min: Some(min),
                max: None,
            }],
            facets: vec![],
            only_purchasable: false,
            sort: Sort::Newest,
            page: 0,
            size: 1,
        };
        let answer = self
            .engine
            .answer::<SearchProducts>(self.tenant, &query, None)?;
        let page = answer
            .output
            .as_ref()
            .as_ref()
            .ok_or_else(|| missing("page"))?;
        match page.products.first() {
            None => Ok(None),
            Some(card) if card.id == product(p) => {
                let price = card.price_from.as_ref().ok_or_else(|| missing("price"))?;
                Ok(Some(price.amount_minor))
            }
            Some(_) => Err(missing("card of its own")),
        }
    }

    fn facet_band(&self, p: usize, boundaries: &[u64]) -> Result<Band> {
        let missing = |what: &str| self.missing(Surface::Facets, p, what);
        let n = i64::try_from(p).expect("a product number");
        let query = FacetQuery {
            category: category_of(p, self.per_category),
            filters: vec![Filter::Integer {
                attribute: "n".into(),
                min: Some(n),
                max: Some(n),
            }],
            facets: vec![Facet::Price {
                currency: "BRL".into(),
                boundaries: boundaries.to_vec(),
            }],
            only_purchasable: false,
        };
        let answer = self
            .engine
            .answer::<FacetCountsShape>(self.tenant, &query, None)?;
        let counts = answer
            .output
            .as_ref()
            .as_ref()
            .ok_or_else(|| missing("counts"))?;
        let Some(band) = counts.facets[0]
            .iter()
            .position(|count| count.products == 1)
        else {
            return Ok(Band::None);
        };
        match &counts.facets[0][band].value {
            FacetValue::Price { min: None, .. } => Ok(Band::Below),
            FacetValue::Price { min: Some(min), .. } => Ok(Band::From(*min)),
            _ => Err(missing("price band")),
        }
    }

    fn import(&self, config: &Config) -> Result<Imported> {
        let catalog = self.engine.catalog();
        let ops = crate::import_ops(config);
        let start = Instant::now();
        let mut import = catalog.begin_import(self.tenant, "probe-import", ImportMode::Merge)?;
        for chunk in ops.chunks(config.import_chunk) {
            catalog.import_chunk(&mut import, chunk.to_vec())?;
        }
        let chunks = import.chunks();
        catalog.finish_import(import, None)?;
        let took: Duration = start.elapsed();
        Ok((config.import, chunks, took))
    }
}
