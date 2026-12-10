//! The storefront backend ([`crate::app`]) over HTTP, for the side-by-side
//! demo (#127): the demo store calls it from its server side, as it calls
//! the engine. Every route calls the same [`App`] the comparison measures;
//! this module only turns JSON into calls and answers into JSON.
//!
//! ```text
//! GET  /                              {"policy": "tuned", "ttl_seconds": 300}
//! GET  /products/{id}                 Page                  (404 if not shown)
//! GET  /categories/{id}/listing?page=&size=   Listing       (404 if none)
//! GET  /products/{id}/related?limit=  [Card]                (404 if not shown)
//! POST /search   {text, category, filters, from, size}      {total, cards}
//! POST /facets   {text, category, filters, facets}          {total, facets}
//! PUT  /skus/{sku}/price  {"price": minor units}            {}
//! ```
//!
//! A filter is `{"kind": "values", "attribute", "values"}`,
//! `{"kind": "integer", "attribute", "min", "max"}` or
//! `{"kind": "price", "min", "max"}`; a facet `{"kind": "values",
//! "attribute"}` or `{"kind": "price", "boundaries"}`. A count's value is
//! `{"value": name}` or `{"band": [min, max]}`, `null` at an open end.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query as UrlQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::{App, Counted, Facet, Filter, Query};

/// A failed call: a 404 when it named something that does not exist
/// (a SKU to price), a 500 otherwise, with the message.
struct Failed(crate::Error);

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        let status = match self.0 {
            crate::Error::App(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}

impl From<crate::Error> for Failed {
    fn from(error: crate::Error) -> Failed {
        Failed(error)
    }
}

type Answer = Result<Response, Failed>;

/// `Some` as 200 with its JSON, `None` as 404.
fn found<T: Serialize>(value: Option<T>) -> Response {
    match value {
        Some(value) => Json(value).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireFilter {
    Values {
        attribute: String,
        values: Vec<String>,
    },
    Integer {
        attribute: String,
        min: Option<i64>,
        max: Option<i64>,
    },
    Price {
        min: Option<u64>,
        max: Option<u64>,
    },
}

impl From<WireFilter> for Filter {
    fn from(filter: WireFilter) -> Filter {
        match filter {
            WireFilter::Values { attribute, values } => Filter::Values { attribute, values },
            WireFilter::Integer {
                attribute,
                min,
                max,
            } => Filter::Integer {
                attribute,
                min,
                max,
            },
            WireFilter::Price { min, max } => Filter::Price { min, max },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireFacet {
    Values { attribute: String },
    Price { boundaries: Vec<u64> },
}

/// A search's or a count's body.
#[derive(Debug, Deserialize)]
struct Asked {
    #[serde(default)]
    text: String,
    category: Option<String>,
    #[serde(default)]
    filters: Vec<WireFilter>,
    #[serde(default)]
    facets: Vec<WireFacet>,
    #[serde(default)]
    from: u32,
    size: Option<u32>,
}

impl Asked {
    fn query(self) -> (Query, Vec<WireFacet>, u32, u32) {
        let query = Query {
            text: self.text,
            category: self.category,
            filters: self.filters.into_iter().map(Filter::from).collect(),
        };
        (query, self.facets, self.from, self.size.unwrap_or(24))
    }
}

#[derive(Debug, Deserialize)]
struct Paging {
    page: Option<u32>,
    size: Option<u32>,
    limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct NewPrice {
    price: u64,
}

/// The routes, over `app`.
pub fn router(app: Arc<App>) -> axum::Router {
    axum::Router::new()
        .route("/", get(about))
        .route("/products/{id}", get(page))
        .route("/products/{id}/related", get(related))
        .route("/categories/{id}/listing", get(listing))
        .route("/search", post(search))
        .route("/facets", post(facets))
        .route("/skus/{sku}/price", put(set_price))
        .with_state(app)
}

/// Serves `app` on `listen` until the process ends.
pub async fn serve(app: App, listen: &str) -> crate::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!(
        "stack: serving the {} backend on http://{}",
        app.config().policy.name(),
        listener.local_addr()?
    );
    axum::serve(listener, router(Arc::new(app))).await?;
    Ok(())
}

async fn about(State(app): State<Arc<App>>) -> Json<Value> {
    let config = app.config();
    Json(json!({
        "policy": config.policy.name(),
        "ttl_seconds": config.ttl.as_secs(),
    }))
}

async fn page(State(app): State<Arc<App>>, Path(id): Path<String>) -> Answer {
    Ok(found(app.page(&id).await?))
}

async fn listing(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    UrlQuery(paging): UrlQuery<Paging>,
) -> Answer {
    let page = paging.page.unwrap_or(0);
    let size = paging.size.unwrap_or(24);
    Ok(found(app.listing(&id, page, size).await?))
}

async fn related(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    UrlQuery(paging): UrlQuery<Paging>,
) -> Answer {
    Ok(found(app.related(&id, paging.limit.unwrap_or(4)).await?))
}

async fn search(State(app): State<Arc<App>>, Json(asked): Json<Asked>) -> Answer {
    let (query, _, from, size) = asked.query();
    let found = app.search(&query, from, size).await?;
    Ok(Json(json!({ "total": found.total, "cards": found.cards })).into_response())
}

async fn facets(State(app): State<Arc<App>>, Json(asked): Json<Asked>) -> Answer {
    let (query, facets, _, _) = asked.query();
    let facets: Vec<Facet> = facets
        .into_iter()
        .map(|facet| match facet {
            WireFacet::Values { attribute } => Facet::Values(attribute),
            WireFacet::Price { boundaries } => Facet::Price(boundaries),
        })
        .collect();
    if facets
        .iter()
        .any(|facet| matches!(facet, Facet::Price(b) if b.is_empty()))
    {
        let body = Json(json!({ "error": "a price facet needs a boundary" }));
        return Ok((StatusCode::BAD_REQUEST, body).into_response());
    }
    let counts = app.facets(&query, &facets).await?.map(|counts| {
        let facets: Vec<Vec<Value>> = counts
            .facets
            .into_iter()
            .map(|facet| {
                facet
                    .into_iter()
                    .map(|(counted, products)| match counted {
                        Counted::Value(value) => json!({ "value": value, "products": products }),
                        Counted::Band(min, max) => {
                            json!({ "band": [min, max], "products": products })
                        }
                    })
                    .collect()
            })
            .collect();
        json!({ "total": counts.total, "facets": facets })
    });
    Ok(found(counts))
}

async fn set_price(
    State(app): State<Arc<App>>,
    Path(sku): Path<String>,
    Json(price): Json<NewPrice>,
) -> Answer {
    app.set_price(&sku, price.price).await?;
    Ok(Json(json!({})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_becomes_the_query_the_backend_takes() {
        let asked: Asked = serde_json::from_value(json!({
            "text": "camiseta",
            "category": "roupas",
            "filters": [
                { "kind": "values", "attribute": "cor", "values": ["azul"] },
                { "kind": "integer", "attribute": "n", "min": 3 },
                { "kind": "price", "max": 5000 },
            ],
            "facets": [{ "kind": "price", "boundaries": [5000] }],
            "size": 10,
        }))
        .unwrap();
        let (query, facets, from, size) = asked.query();
        assert_eq!(query.text, "camiseta");
        assert_eq!(query.category.as_deref(), Some("roupas"));
        assert_eq!(
            query.filters,
            vec![
                Filter::Values {
                    attribute: "cor".into(),
                    values: vec!["azul".into()],
                },
                Filter::Integer {
                    attribute: "n".into(),
                    min: Some(3),
                    max: None,
                },
                Filter::Price {
                    min: None,
                    max: Some(5000),
                },
            ]
        );
        assert!(matches!(&facets[..], [WireFacet::Price { boundaries }] if boundaries == &[5000]));
        assert_eq!((from, size), (0, 10));
    }

    #[test]
    fn an_empty_body_searches_everything() {
        let asked: Asked = serde_json::from_value(json!({})).unwrap();
        let (query, facets, from, size) = asked.query();
        assert_eq!(query, Query::default());
        assert!(facets.is_empty());
        assert_eq!((from, size), (0, 24));
    }
}
