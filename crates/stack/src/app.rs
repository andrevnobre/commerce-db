//! The storefront backend on top of the stack: the code a team writes so
//! that a shop can read and write its catalog.
//!
//! - **Product pages, category listings and related blocks** are read
//!   cache-aside: Redis first; on a miss, Postgres, and the answer is
//!   stored in Redis with a TTL.
//! - **Search and facet counts** are read from Elasticsearch every time:
//!   it is their cache already, fed by the pipeline.
//! - **A price change** is an `UPDATE` in Postgres. After the commit the
//!   backend deletes cached answers, and only then answers "ok". Which
//!   ones is the [`Policy`].
//!
//! Cache-aside has a known race, kept here because most backends keep it:
//! a reader that missed reads the old row, the writer commits and deletes
//! the key, then the reader stores the old answer, which stays until its
//! TTL runs out.
//!
//! When a part fails, the backend does what the libraries do: a closed
//! Postgres connection is opened again on its next use, as a pool does,
//! and Redis goes through redis-rs's connection manager, which reconnects.
//! What a request does while Redis is down is the policy's: the median
//! backend fails it, as Django's cache does; the tuned one reads Postgres
//! as if the cache had missed, as Rails' does.
//!
//! Every setting is in `stack/SETTINGS.md` with its source.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

use crate::{Error, Result};

/// Which cached answers a price change deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// What most teams ship: the product's own page; listings and related
    /// blocks expire with their TTL. A Redis error fails the request, as
    /// Django's cache does by default.
    Median,
    /// What a careful team ships: also every cached listing page of the
    /// product's categories, and every related block that shows it, found
    /// by a reverse lookup. A Redis error counts as a miss, and a delete
    /// that fails is skipped, as Rails' cache does by default.
    Tuned,
}

impl Policy {
    /// Its name in reports.
    pub fn name(self) -> &'static str {
        match self {
            Policy::Median => "median",
            Policy::Tuned => "tuned",
        }
    }
}

/// Where the parts are and how the backend uses them.
#[derive(Debug, Clone)]
pub struct Config {
    /// The Postgres connection string.
    pub postgres: String,
    /// Connections to Postgres, used in turn.
    pub postgres_connections: usize,
    /// Redis's URL.
    pub redis: String,
    /// Elasticsearch's URL.
    pub elasticsearch: String,
    /// The index the sync worker writes.
    pub index: String,
    /// The write policy.
    pub policy: Policy,
    /// How long a cached answer lives.
    pub ttl: Duration,
}

impl Config {
    /// The stack as `stack/run.sh` starts it, seen from the machine
    /// running it.
    pub fn local(policy: Policy) -> Config {
        Config {
            postgres: "host=127.0.0.1 user=stack password=stack dbname=stack".into(),
            postgres_connections: 8,
            redis: "redis://127.0.0.1:6379".into(),
            elasticsearch: "http://127.0.0.1:9200".into(),
            index: "products".into(),
            policy,
            ttl: Duration::from_secs(300),
        }
    }
}

/// A variant on a product page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    /// Its SKU.
    pub sku: String,
    /// Its price, in the minor unit.
    pub price: u64,
    /// Units in stock.
    pub stock: i64,
}

/// A product page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// The product's id.
    pub id: String,
    /// Its title.
    pub title: String,
    /// Its variants, by SKU.
    pub variants: Vec<Variant>,
    /// The lowest price among variants in stock, or among all when none
    /// is.
    pub price_from: Option<u64>,
}

/// A product in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// The product's id.
    pub id: String,
    /// Its title.
    pub title: String,
    /// As on its page.
    pub price_from: Option<u64>,
}

/// One page of a category's listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// The products, by rank.
    pub cards: Vec<Card>,
    /// More pages follow.
    pub has_next: bool,
}

/// A filter on variants.
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    /// Any of these values of an enum, enum set or bool attribute.
    Values {
        /// The attribute.
        attribute: String,
        /// Its values.
        values: Vec<String>,
    },
    /// An integer attribute in a range, bounds included.
    Integer {
        /// The attribute.
        attribute: String,
        /// The lower bound.
        min: Option<i64>,
        /// The upper bound.
        max: Option<i64>,
    },
    /// A price in a range, bounds included, in the minor unit.
    Price {
        /// The lower bound.
        min: Option<u64>,
        /// The upper bound.
        max: Option<u64>,
    },
}

impl Filter {
    /// What it narrows: an attribute's name, or `price`.
    fn dimension(&self) -> &str {
        match self {
            Filter::Values { attribute, .. } | Filter::Integer { attribute, .. } => attribute,
            Filter::Price { .. } => "price",
        }
    }

    fn query(&self) -> Value {
        match self {
            Filter::Values { attribute, values } => {
                json!({ "terms": { format!("variants.attributes.{attribute}"): values } })
            }
            Filter::Integer {
                attribute,
                min,
                max,
            } => range(&format!("variants.attributes.{attribute}"), *min, *max),
            Filter::Price { min, max } => range("variants.price", *min, *max),
        }
    }
}

/// What to count.
#[derive(Debug, Clone, PartialEq)]
pub enum Facet {
    /// Each value of an enum, enum set or bool attribute.
    Values(String),
    /// Price bands: below the first boundary, from each to just below the
    /// next, and from the last up.
    Price(Vec<u64>),
}

impl Facet {
    fn dimension(&self) -> &str {
        match self {
            Facet::Values(attribute) => attribute,
            Facet::Price(_) => "price",
        }
    }
}

/// One count of a facet.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Counted {
    /// A value's name.
    Value(String),
    /// A price band, bounds included; `None` at an open end.
    Band(Option<u64>, Option<u64>),
}

/// Facet counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counts {
    /// Products passing every filter.
    pub total: u64,
    /// Per facet, in the query's order: each value or band with products,
    /// and how many.
    pub facets: Vec<Vec<(Counted, u64)>>,
}

/// A search or a facet count's scope and filters.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Query {
    /// What the shopper typed: every word must match; a last word not
    /// followed by a space is a prefix. Empty for none.
    pub text: String,
    /// A category, with its subcategories; `None` for the whole catalog.
    pub category: Option<String>,
    /// A variant must pass every one.
    pub filters: Vec<Filter>,
}

/// A page of search results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// How many products matched.
    pub total: u64,
    /// The page, as Elasticsearch ranked it.
    pub cards: Vec<Card>,
}

/// The backend: connections to every part.
pub struct App {
    /// Connections used in turn, each opened again when it has closed.
    postgres: Vec<tokio::sync::Mutex<Arc<Client>>>,
    next: AtomicUsize,
    redis: ConnectionManager,
    http: reqwest::Client,
    config: Config,
}

const PAGE_SQL: &str = "SELECT p.id, p.title, v.sku, v.price_minor, v.stock \
     FROM products p JOIN variants v ON v.product_id = p.id \
     WHERE p.id = $1 AND p.status = 'active' ORDER BY v.sku";

/// A product's card price, in SQL: as [`Page::price_from`].
const PRICE_FROM: &str = "(SELECT coalesce(min(v.price_minor) FILTER (WHERE v.stock > 0), \
     min(v.price_minor)) FROM variants v WHERE v.product_id = p.id)";

impl App {
    /// Connects to every part.
    pub async fn connect(config: Config) -> Result<App> {
        let mut postgres = Vec::new();
        for _ in 0..config.postgres_connections.max(1) {
            postgres.push(tokio::sync::Mutex::new(Arc::new(
                Self::open(&config.postgres).await?,
            )));
        }
        let redis = redis::Client::open(config.redis.as_str())?
            .get_connection_manager()
            .await?;
        Ok(App {
            postgres,
            next: AtomicUsize::new(0),
            redis,
            http: reqwest::Client::new(),
            config,
        })
    }

    /// The backend's configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    async fn open(postgres: &str) -> Result<Client> {
        let (client, connection) = tokio_postgres::connect(postgres, NoTls).await?;
        tokio::spawn(connection);
        Ok(client)
    }

    /// The next connection in turn, opened again if it has closed, as a
    /// pool would before handing it out.
    async fn pg(&self) -> Result<Arc<Client>> {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let mut slot = self.postgres[n % self.postgres.len()].lock().await;
        if slot.is_closed() {
            *slot = Arc::new(Self::open(&self.config.postgres).await?);
        }
        Ok(slot.clone())
    }

    /// A Redis call's result under the policy: the median backend fails
    /// the request; the tuned one carries on without it.
    fn tolerated<T>(&self, result: redis::RedisResult<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(_) if self.config.policy == Policy::Tuned => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads `key` from Redis, or computes it and stores it with the TTL,
    /// remembering the key under `owner` so that a tuned write can find it.
    async fn cached<T, F>(&self, key: &str, owner: &str, compute: F) -> Result<Option<T>>
    where
        T: Serialize + for<'de> Deserialize<'de>,
        F: Future<Output = Result<Option<T>>>,
    {
        let mut redis = self.redis.clone();
        let hit: Option<Option<String>> = self.tolerated(redis.get(key).await)?;
        if let Some(Some(hit)) = hit {
            return Ok(serde_json::from_str(&hit)?);
        }
        let value = compute.await?;
        let ttl = self.config.ttl.as_secs().max(1);
        let text = serde_json::to_string(&value)?;
        let stored = redis::pipe()
            .set_ex(key, text, ttl)
            .ignore()
            .sadd(owner, key)
            .ignore()
            .expire(owner, ttl as i64)
            .ignore()
            .exec_async(&mut redis)
            .await;
        self.tolerated(stored)?;
        Ok(value)
    }

    /// A product's page.
    pub async fn page(&self, id: &str) -> Result<Option<Page>> {
        let key = format!("product:{id}");
        self.cached(&key, &format!("keys:product:{id}"), async {
            let rows = self.pg().await?.query(PAGE_SQL, &[&id]).await?;
            let Some(first) = rows.first() else {
                return Ok(None);
            };
            let variants: Vec<Variant> = rows
                .iter()
                .map(|row| Variant {
                    sku: row.get(2),
                    price: row.get::<_, i64>(3) as u64,
                    stock: row.get(4),
                })
                .collect();
            let price_from = variants
                .iter()
                .filter(|v| v.stock > 0)
                .map(|v| v.price)
                .min()
                .or_else(|| variants.iter().map(|v| v.price).min());
            Ok(Some(Page {
                id: first.get(0),
                title: first.get(1),
                variants,
                price_from,
            }))
        })
        .await
    }

    /// One page of the products directly in `category`, by rank.
    pub async fn listing(&self, category: &str, page: u32, size: u32) -> Result<Option<Listing>> {
        let key = format!("listing:{category}:{page}:{size}");
        self.cached(&key, &format!("keys:listing:{category}"), async {
            let pg = self.pg().await?;
            let exists = pg
                .query_opt("SELECT 1 FROM categories WHERE id = $1", &[&category])
                .await?;
            if exists.is_none() {
                return Ok(None);
            }
            let sql = format!(
                "SELECT p.id, p.title, {PRICE_FROM} FROM product_categories pc \
                 JOIN products p ON p.id = pc.product_id \
                 WHERE pc.category_id = $1 AND p.status = 'active' \
                 ORDER BY pc.rank, p.id LIMIT $2 OFFSET $3"
            );
            let limit = i64::from(size) + 1;
            let offset = i64::from(page) * i64::from(size);
            let rows = pg.query(&sql, &[&category, &limit, &offset]).await?;
            let mut cards: Vec<Card> = rows.iter().map(card).collect();
            let has_next = cards.len() > size as usize;
            cards.truncate(size as usize);
            Ok(Some(Listing { cards, has_next }))
        })
        .await
    }

    /// The products `product`'s related block shows, in order.
    pub async fn related(&self, product: &str, limit: u32) -> Result<Option<Vec<Card>>> {
        let key = format!("related:{product}:{limit}");
        self.cached(&key, &format!("keys:related:{product}"), async {
            let pg = self.pg().await?;
            let exists = pg
                .query_opt(
                    "SELECT 1 FROM products WHERE id = $1 AND status = 'active'",
                    &[&product],
                )
                .await?;
            if exists.is_none() {
                return Ok(None);
            }
            let sql = format!(
                "SELECT p.id, p.title, {PRICE_FROM} FROM related r \
                 JOIN products p ON p.id = r.shown_id \
                 WHERE r.product_id = $1 AND p.status = 'active' \
                 ORDER BY r.position LIMIT $2"
            );
            let rows = pg.query(&sql, &[&product, &i64::from(limit)]).await?;
            Ok(Some(rows.iter().map(card).collect()))
        })
        .await
    }

    /// Sets a variant's price, then deletes what the policy says.
    pub async fn set_price(&self, sku: &str, price: u64) -> Result<()> {
        let pg = self.pg().await?;
        let row = pg
            .query_opt(
                "UPDATE variants SET price_minor = $1, updated_at = now() WHERE sku = $2 \
                 RETURNING product_id",
                &[&(price as i64), &sku],
            )
            .await?
            .ok_or_else(|| Error::App(format!("no variant {sku}")))?;
        let product: String = row.get(0);
        let mut owners = vec![format!("keys:product:{product}")];
        if self.config.policy == Policy::Tuned {
            let rows = pg
                .query(
                    "SELECT category_id FROM product_categories WHERE product_id = $1",
                    &[&product],
                )
                .await?;
            owners.extend(
                rows.iter()
                    .map(|row| format!("keys:listing:{}", row.get::<_, String>(0))),
            );
            let rows = pg
                .query(
                    "SELECT product_id FROM related WHERE shown_id = $1",
                    &[&product],
                )
                .await?;
            owners.extend(
                rows.iter()
                    .map(|row| format!("keys:related:{}", row.get::<_, String>(0))),
            );
        }
        match self.forget(&owners).await {
            Err(Error::Redis(_)) if self.config.policy == Policy::Tuned => Ok(()),
            done => done,
        }
    }

    /// Deletes every key remembered under `owners`.
    ///
    /// The owner sets themselves are kept. A reader may fill a key and add
    /// it to its owner between this write's two steps; deleting the set
    /// then would leave that key in no set, out of reach of every later
    /// write, and stale until its TTL. A set lives as long as the keys it
    /// lists (its TTL is renewed with each), so keeping it costs nothing.
    async fn forget(&self, owners: &[String]) -> Result<()> {
        let keys = self.owned(owners).await?;
        self.delete(keys).await
    }

    /// The first step of [`App::forget`]: the keys remembered under
    /// `owners`.
    async fn owned(&self, owners: &[String]) -> Result<Vec<String>> {
        let mut redis = self.redis.clone();
        let mut keys: Vec<String> = Vec::new();
        for owner in owners {
            let members: Vec<String> = redis.smembers(owner).await?;
            keys.extend(members);
        }
        Ok(keys)
    }

    /// The second step of [`App::forget`]: delete them.
    async fn delete(&self, keys: Vec<String>) -> Result<()> {
        if !keys.is_empty() {
            let mut redis = self.redis.clone();
            let _: () = redis.del(keys).await?;
        }
        Ok(())
    }

    /// The scope of a search or a count: active products, in the
    /// category's subtree, matching the text.
    fn scope(query: &Query) -> Vec<Value> {
        let mut must = vec![json!({ "term": { "status": "active" } })];
        if let Some(category) = &query.category {
            must.push(json!({ "term": { "category_paths": category } }));
        }
        let text = query.text.trim();
        if !text.is_empty() {
            let fields = ["title", "description", "texts.*", "skus", "values"];
            // Every word must match, in any field; a last word still being
            // typed matches the terms it starts.
            let kind = if query.text.ends_with(' ') {
                "cross_fields"
            } else {
                "bool_prefix"
            };
            must.push(json!({ "multi_match": {
                "query": text, "type": kind, "operator": "and", "fields": fields
            } }));
        }
        must
    }

    /// Products passing every filter of `filters` but those on
    /// `except`'s dimension, as a filter on the nested variants.
    fn variant_filter(filters: &[Filter], except: Option<&str>) -> Value {
        let filters: Vec<Value> = filters
            .iter()
            .filter(|f| except != Some(f.dimension()))
            .map(Filter::query)
            .collect();
        json!({ "bool": { "filter": filters } })
    }

    async fn search_es(&self, body: &Value) -> Result<Value> {
        let response = self
            .http
            .post(format!(
                "{}/{}/_search",
                self.config.elasticsearch, self.config.index
            ))
            .json(body)
            .send()
            .await?;
        let status = response.status();
        let reply: Value = response.json().await?;
        if !status.is_success() {
            return Err(Error::Elasticsearch(reply.to_string()));
        }
        Ok(reply)
    }

    /// Searches: the products in scope with a variant passing every filter,
    /// as Elasticsearch ranks them.
    pub async fn search(&self, query: &Query, from: u32, size: u32) -> Result<Found> {
        let mut must = Self::scope(query);
        if !query.filters.is_empty() {
            must.push(json!({ "nested": {
                "path": "variants",
                "score_mode": "none",
                "query": Self::variant_filter(&query.filters, None),
            } }));
        }
        let body = json!({
            "query": { "bool": { "must": must } },
            "from": from,
            "size": size,
            "track_total_hits": true,
            "_source": ["id", "title", "price_from"],
        });
        let reply = self.search_es(&body).await?;
        let total = reply["hits"]["total"]["value"].as_u64().unwrap_or(0);
        let cards = reply["hits"]["hits"]
            .as_array()
            .map(|hits| {
                hits.iter()
                    .map(|hit| {
                        let source = &hit["_source"];
                        Card {
                            id: source["id"].as_str().unwrap_or_default().to_owned(),
                            title: source["title"].as_str().unwrap_or_default().to_owned(),
                            price_from: source["price_from"].as_u64(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Found { total, cards })
    }

    /// Facet counts, each counted against every filter but its own, of
    /// products: a product counts if one variant has the value and passes
    /// the other filters, as the engine counts. `None` if the category
    /// does not exist.
    pub async fn facets(&self, query: &Query, facets: &[Facet]) -> Result<Option<Counts>> {
        if let Some(category) = &query.category {
            let exists = self
                .pg()
                .await?
                .query_opt("SELECT 1 FROM categories WHERE id = $1", &[category])
                .await?;
            if exists.is_none() {
                return Ok(None);
            }
        }
        let products = json!({ "products": { "reverse_nested": {} } });
        let mut aggs = serde_json::Map::new();
        aggs.insert(
            "total".into(),
            json!({ "nested": { "path": "variants" }, "aggs": { "f": {
                "filter": Self::variant_filter(&query.filters, None),
                "aggs": products,
            } } }),
        );
        for (n, facet) in facets.iter().enumerate() {
            let count = match facet {
                Facet::Values(attribute) => json!({
                    "terms": { "field": format!("variants.attributes.{attribute}"), "size": 1000 },
                    "aggs": products,
                }),
                Facet::Price(boundaries) => {
                    let mut ranges = vec![json!({ "to": boundaries[0] })];
                    for pair in boundaries.windows(2) {
                        ranges.push(json!({ "from": pair[0], "to": pair[1] }));
                    }
                    ranges.push(json!({ "from": boundaries[boundaries.len() - 1] }));
                    json!({
                        "range": { "field": "variants.price", "ranges": ranges },
                        "aggs": products,
                    })
                }
            };
            aggs.insert(
                format!("f{n}"),
                json!({ "nested": { "path": "variants" }, "aggs": { "f": {
                    "filter": Self::variant_filter(&query.filters, Some(facet.dimension())),
                    "aggs": { "count": count },
                } } }),
            );
        }
        let body = json!({
            "query": { "bool": { "filter": Self::scope(query) } },
            "size": 0,
            "aggs": aggs,
        });
        let reply = self.search_es(&body).await?;
        let aggs = &reply["aggregations"];
        let total = aggs["total"]["f"]["products"]["doc_count"]
            .as_u64()
            .unwrap_or(0);
        let mut counts = Vec::new();
        for (n, facet) in facets.iter().enumerate() {
            let buckets = aggs[format!("f{n}")]["f"]["count"]["buckets"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut facet_counts = Vec::new();
            for bucket in buckets {
                let products = bucket["products"]["doc_count"].as_u64().unwrap_or(0);
                if products == 0 {
                    continue;
                }
                let counted = match facet {
                    Facet::Values(_) => Counted::Value(match &bucket["key_as_string"] {
                        Value::String(key) => key.clone(),
                        _ => match &bucket["key"] {
                            Value::String(key) => key.clone(),
                            other => other.to_string(),
                        },
                    }),
                    Facet::Price(_) => Counted::Band(
                        bucket["from"].as_f64().map(|f| f as u64),
                        bucket["to"].as_f64().map(|t| t as u64 - 1),
                    ),
                };
                facet_counts.push((counted, products));
            }
            facet_counts.sort();
            counts.push(facet_counts);
        }
        Ok(Some(Counts {
            total,
            facets: counts,
        }))
    }
}

/// A range query with the bounds that are given.
fn range<T: Into<Value>>(field: &str, min: Option<T>, max: Option<T>) -> Value {
    let mut bounds = serde_json::Map::new();
    if let Some(min) = min {
        bounds.insert("gte".into(), min.into());
    }
    if let Some(max) = max {
        bounds.insert("lte".into(), max.into());
    }
    json!({ "range": { field: bounds } })
}

fn card(row: &tokio_postgres::Row) -> Card {
    Card {
        id: row.get(0),
        title: row.get(1),
        price_from: row.get::<_, Option<i64>>(2).map(|p| p as u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the stack: `stack/run.sh up`, then
    /// `cargo test -p stack -- --ignored`.
    #[tokio::test]
    #[ignore = "needs the stack running"]
    async fn a_key_filled_while_a_write_forgets_stays_within_reach() {
        let app = App::connect(Config::local(Policy::Tuned)).await.unwrap();
        let owner = "keys:test:race".to_owned();
        let key = "test:race".to_owned();
        let mut redis = app.redis.clone();
        let _: () = redis.del(&[&owner, &key]).await.unwrap();

        // A write reads the owner set: nothing is cached yet.
        let keys = app.owned(std::slice::from_ref(&owner)).await.unwrap();
        // A reader misses, and fills the key, before the write deletes.
        let filled = app
            .cached(&key, &owner, async { Ok(Some(1u64)) })
            .await
            .unwrap();
        assert_eq!(filled, Some(1));
        app.delete(keys).await.unwrap();

        // The next write must still find the key.
        app.forget(std::slice::from_ref(&owner)).await.unwrap();
        let left: Option<String> = redis.get(&key).await.unwrap();
        assert_eq!(left, None, "the key was left in no owner set");
        let _: () = redis.del(&[&owner, &key]).await.unwrap();
    }
}
