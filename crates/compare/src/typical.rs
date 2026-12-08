//! The typical stack as a [`probe::Target`]: the storefront backend of
//! `stack::app` reading Redis, Postgres and Elasticsearch, as a shop's
//! backend would.

use probe::{Band, Surface};
use stack::app::{App, Config, Counted, Facet, Filter, Query};
use tokio::runtime::Runtime;

use crate::{Error, Result};

/// The stack, read and written through its backend.
pub struct Stack {
    runtime: Runtime,
    app: App,
    per_category: usize,
    products: usize,
}

impl Stack {
    /// Connects to the stack's parts. Postgres must hold the probe's
    /// catalog for `config`, and Elasticsearch must have indexed it.
    pub fn connect(app: Config, config: &probe::Config) -> Result<Stack> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Other(e.to_string()))?;
        let app = runtime.block_on(App::connect(app))?;
        Ok(Stack {
            runtime,
            app,
            per_category: config.per_category,
            products: config.products,
        })
    }

    fn missing(surface: Surface, p: usize, what: &str) -> probe::Error {
        probe::Error::Missing(format!(
            "{} has no {what} for {}",
            surface.name(),
            probe::product(p)
        ))
    }

    fn card_price(surface: Surface, p: usize, cards: &[stack::app::Card]) -> probe::Result<u64> {
        let id = probe::product(p);
        cards
            .iter()
            .find(|card| card.id == id)
            .ok_or_else(|| Self::missing(surface, p, "card"))?
            .price_from
            .ok_or_else(|| Self::missing(surface, p, "price"))
    }
}

fn failed(error: stack::Error) -> probe::Error {
    Error::from(error).into()
}

impl probe::Target for Stack {
    fn name(&self) -> String {
        let config = self.app.config();
        format!(
            "the typical stack, {} policy, TTL {} s",
            config.policy.name(),
            config.ttl.as_secs()
        )
    }

    fn set_price(&self, _write: usize, p: usize, price: u64) -> probe::Result<()> {
        self.runtime
            .block_on(self.app.set_price(&probe::sku(p), price))
            .map_err(failed)
    }

    fn price(&self, surface: Surface, p: usize) -> probe::Result<u64> {
        match surface {
            Surface::Page => self
                .runtime
                .block_on(self.app.page(&probe::product(p)))
                .map_err(failed)?
                .and_then(|page| page.price_from)
                .ok_or_else(|| Self::missing(surface, p, "price")),
            Surface::Listing => {
                let category = probe::category_of(p, self.per_category);
                let listing = self
                    .runtime
                    .block_on(self.app.listing(&category, 0, self.per_category as u32))
                    .map_err(failed)?
                    .ok_or_else(|| Self::missing(surface, p, "listing"))?;
                Self::card_price(surface, p, &listing.cards)
            }
            Surface::Related => {
                let shown_by = probe::product(probe::shown_by(p, self.products));
                let cards = self
                    .runtime
                    .block_on(self.app.related(&shown_by, 1))
                    .map_err(failed)?
                    .ok_or_else(|| Self::missing(surface, p, "block"))?;
                Self::card_price(surface, p, &cards)
            }
            Surface::Facets | Surface::Search => Err(probe::Error::Config(format!(
                "no price call for {}",
                surface.name()
            ))),
        }
    }

    fn search(&self, p: usize, min: u64) -> probe::Result<Option<u64>> {
        let query = Query {
            text: format!("{} ", probe::product(p)),
            category: None,
            filters: vec![Filter::Price {
                min: Some(min),
                max: None,
            }],
        };
        let found = self
            .runtime
            .block_on(self.app.search(&query, 0, 1))
            .map_err(failed)?;
        match found.cards.first() {
            None => Ok(None),
            Some(_) => Self::card_price(Surface::Search, p, &found.cards).map(Some),
        }
    }

    fn facet_band(&self, p: usize, boundaries: &[u64]) -> probe::Result<Band> {
        let n = i64::try_from(p).expect("a product number");
        let query = Query {
            text: String::new(),
            category: Some(probe::category_of(p, self.per_category)),
            filters: vec![Filter::Integer {
                attribute: "n".into(),
                min: Some(n),
                max: Some(n),
            }],
        };
        let counts = self
            .runtime
            .block_on(
                self.app
                    .facets(&query, &[Facet::Price(boundaries.to_vec())]),
            )
            .map_err(failed)?
            .ok_or_else(|| Self::missing(Surface::Facets, p, "counts"))?;
        let band = counts.facets[0]
            .iter()
            .find(|(_, products)| *products == 1)
            .map(|(band, _)| band.clone());
        Ok(match band {
            None => Band::None,
            Some(Counted::Band(None, _)) => Band::Below,
            Some(Counted::Band(Some(min), _)) => Band::From(min),
            Some(Counted::Value(_)) => {
                return Err(Self::missing(Surface::Facets, p, "price band"));
            }
        })
    }
}
