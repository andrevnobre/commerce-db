//! Read speed and write cost (#123): how fast each system answers, in a
//! closed loop. N clients each send a request, wait for its answer, and
//! send the next at once; adding clients until throughput stops growing
//! shows what a system can serve, and the latency it serves it at.
//!
//! Both systems are asked the same questions, the ones the agreement check
//! compares ([`crate::agree`]), on the benchmark catalog:
//!
//! - a product page, for every product;
//! - the first listing page (24 cards) of every category;
//! - the related block (10 cards) of every product;
//! - facet counts of every category: every enum and bool attribute and
//!   price bands, no filter;
//! - a search for every word of the titles, and pairs of the commonest,
//!   first page of 24;
//! - a price change of a variant.
//!
//! A read is **warm** when every answer is kept from an earlier read (the
//! engine's kept answers, the stack's Redis): items are picked with Zipf's
//! law, skew 1, after one read of each. It is **cold** when nothing is
//! kept: each item is read once, after the target was reset (the engine
//! restarted, Redis flushed). Search and facets on the stack go to
//! Elasticsearch either way. A write is acknowledged when durable, after
//! its closure on the engine and its invalidation on the stack; the
//! stack's pipeline still has work to do after that, which this does not
//! count.
//!
//! The stack's backend runs in this process, so the stack never pays a
//! hop between a storefront and its backend; the engine always pays one.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use measure::{Histogram, Rng, Zipf};
use server::proto;
use server::proto::storefront_client::StorefrontClient;
use server::proto::writes_client::WritesClient;
use stack::app::{App, Facet, Query};
use stack::file::Line;

use crate::engine::{Authed, Clients, Server};
use crate::{Error, Result};

/// Cards on a listing or search page.
const PAGE: u32 = 24;
/// Cards in a related block.
const RELATED: u32 = 10;
/// Clients that read every item once before a warm run.
const PREFILL: usize = 64;

/// What is asked of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// A product page.
    Page,
    /// A category's first listing page.
    Listing,
    /// A product's related block.
    Related,
    /// A category's facet counts.
    Facets,
    /// A search, first page.
    Search,
    /// A variant's price change.
    Write,
}

impl Op {
    /// Every operation, in report order.
    pub const ALL: [Op; 6] = [
        Op::Page,
        Op::Listing,
        Op::Related,
        Op::Facets,
        Op::Search,
        Op::Write,
    ];

    /// Its name in reports and flags.
    pub fn name(self) -> &'static str {
        match self {
            Op::Page => "page",
            Op::Listing => "listing",
            Op::Related => "related",
            Op::Facets => "facets",
            Op::Search => "search",
            Op::Write => "write",
        }
    }

    /// The operation named `name`.
    pub fn parse(name: &str) -> Option<Op> {
        Op::ALL.into_iter().find(|op| op.name() == name)
    }
}

/// How the items of a run are picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// After one read of each, picked with Zipf's law until the time is up.
    Warm,
    /// Each once, after the target was reset, until all are read.
    Cold,
}

impl Mode {
    /// Its name in reports.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Warm => "warm",
            Mode::Cold => "cold",
        }
    }
}

/// The items each operation is asked about, from the catalog file.
pub struct Items {
    products: Vec<String>,
    categories: Vec<String>,
    searches: Vec<String>,
    skus: Vec<String>,
    facets: Vec<Facet>,
}

impl Items {
    /// The items of the catalog in `lines`.
    pub fn of(lines: &[Line]) -> Items {
        let products: Vec<&stack::file::Product> = lines
            .iter()
            .filter_map(|line| match line {
                Line::Product(p) => Some(p),
                _ => None,
            })
            .collect();
        Items {
            categories: lines
                .iter()
                .filter_map(|line| match line {
                    Line::Category(c) => Some(c.id.clone()),
                    _ => None,
                })
                .collect(),
            skus: products
                .iter()
                .flat_map(|p| p.variants.iter().map(|v| v.sku.clone()))
                .collect(),
            searches: crate::agree::searches(&products),
            products: products.iter().map(|p| p.id.clone()).collect(),
            facets: crate::agree::facets_of(lines),
        }
    }

    /// How many items `op` has.
    pub fn count(&self, op: Op) -> usize {
        match op {
            Op::Page | Op::Related => self.products.len(),
            Op::Listing | Op::Facets => self.categories.len(),
            Op::Search => self.searches.len(),
            Op::Write => self.skus.len(),
        }
    }
}

/// This engine's clients, for a [`Target`].
pub struct Engine {
    /// Its storefront calls.
    storefront: StorefrontClient<Authed>,
    /// Its write calls.
    writes: WritesClient<Authed>,
    /// The tenant holding the catalog.
    tenant: String,
    /// Makes idempotency keys unique to this run.
    run: u128,
    /// Numbers writes across every level of the run.
    written: AtomicU64,
}

/// A system the clients call.
pub enum Target {
    /// This engine, over gRPC.
    Engine(Box<Engine>),
    /// The typical stack, through its backend in this process.
    Stack(App),
    /// Answers at once: the most the clients can do.
    Null,
}

impl Target {
    /// This engine through `server`.
    pub async fn engine(server: &Server) -> Result<Target> {
        let clients = Clients::connect(server).await?;
        Ok(Target::Engine(Box::new(Engine {
            storefront: clients.storefront,
            writes: clients.writes,
            tenant: server.tenant.clone(),
            run: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
            written: AtomicU64::new(0),
        })))
    }

    /// Its name in reports.
    pub fn name(&self) -> String {
        match self {
            Target::Engine(_) => "this engine, over gRPC".into(),
            Target::Stack(app) => format!(
                "the typical stack, {} policy, backend in process",
                app.config().policy.name()
            ),
            Target::Null => "nothing (the clients' ceiling)".into(),
        }
    }

    /// Answers a question no measured run asks: a search for a word no
    /// product has. Used to wait for a target after a reset without
    /// keeping an answer a cold run will measure.
    pub async fn ready(&self) -> Result<()> {
        let nothing = Items {
            products: Vec::new(),
            categories: Vec::new(),
            searches: vec!["zzzready ".into()],
            skus: Vec::new(),
            facets: Vec::new(),
        };
        self.call(&nothing, Op::Search, 0, 0).await
    }

    /// Asks `op` about item `i`; `n` numbers the call, for writes.
    pub async fn call(&self, items: &Items, op: Op, i: usize, n: u64) -> Result<()> {
        match self {
            Target::Null => {
                tokio::task::yield_now().await;
                Ok(())
            }
            Target::Stack(app) => stack_call(app, items, op, i, n).await,
            Target::Engine(engine) => {
                let Engine {
                    storefront,
                    writes,
                    tenant,
                    run,
                    written,
                } = &**engine;
                let mut storefront = storefront.clone();
                let tenant = tenant.clone();
                match op {
                    Op::Page => {
                        storefront
                            .get_product(proto::GetProductRequest {
                                tenant,
                                product: items.products[i].clone(),
                                at_least: Vec::new(),
                            })
                            .await?;
                    }
                    Op::Listing => {
                        storefront
                            .list_category_page(proto::ListCategoryPageRequest {
                                tenant,
                                category: items.categories[i].clone(),
                                page: 0,
                                size: PAGE,
                                at_least: Vec::new(),
                            })
                            .await?;
                    }
                    Op::Related => {
                        storefront
                            .related_block(proto::RelatedBlockRequest {
                                tenant,
                                product: items.products[i].clone(),
                                limit: RELATED,
                                at_least: Vec::new(),
                            })
                            .await?;
                    }
                    Op::Facets => {
                        storefront
                            .facet_counts(proto::FacetCountsRequest {
                                tenant,
                                category: items.categories[i].clone(),
                                filters: Vec::new(),
                                facets: items.facets.iter().map(crate::agree::facet).collect(),
                                only_purchasable: false,
                                at_least: Vec::new(),
                            })
                            .await?;
                    }
                    Op::Search => {
                        storefront
                            .search_products(proto::SearchProductsRequest {
                                tenant,
                                text: items.searches[i].clone(),
                                category: None,
                                filters: Vec::new(),
                                facets: Vec::new(),
                                only_purchasable: false,
                                sort: None,
                                page: 0,
                                size: PAGE,
                                at_least: Vec::new(),
                            })
                            .await?;
                    }
                    Op::Write => {
                        use proto::write_op::Op as W;
                        writes
                            .clone()
                            .apply(proto::ApplyRequest {
                                tenant,
                                idempotency_key: format!(
                                    "s{run}-{}",
                                    written.fetch_add(1, Ordering::Relaxed)
                                ),
                                ops: vec![proto::WriteOp {
                                    op: Some(W::SetPrice(proto::SetPrice {
                                        sku: items.skus[i].clone(),
                                        price: Some(proto::Price {
                                            amount_minor: price(n),
                                            currency: "BRL".into(),
                                        }),
                                    })),
                                }],
                            })
                            .await?;
                    }
                }
                Ok(())
            }
        }
    }
}

/// A write's price: any valid one, different from call to call.
fn price(n: u64) -> u64 {
    1_000 + n % 99_000
}

async fn stack_call(app: &App, items: &Items, op: Op, i: usize, n: u64) -> Result<()> {
    match op {
        Op::Page => {
            app.page(&items.products[i]).await?;
        }
        Op::Listing => {
            app.listing(&items.categories[i], 0, PAGE).await?;
        }
        Op::Related => {
            app.related(&items.products[i], RELATED).await?;
        }
        Op::Facets => {
            let query = Query {
                text: String::new(),
                category: Some(items.categories[i].clone()),
                filters: Vec::new(),
            };
            app.facets(&query, &items.facets).await?;
        }
        Op::Search => {
            let query = Query {
                text: items.searches[i].clone(),
                category: None,
                filters: Vec::new(),
            };
            app.search(&query, 0, PAGE).await?;
        }
        Op::Write => {
            app.set_price(&items.skus[i], price(n)).await?;
        }
    }
    Ok(())
}

/// One level of a run: how many clients, and what they got.
#[derive(Debug, Clone)]
pub struct Level {
    /// Clients at once.
    pub clients: usize,
    /// Requests answered.
    pub requests: u64,
    /// How long the clients ran.
    pub elapsed: Duration,
    /// Each request's latency.
    pub latency: Histogram,
    /// The CPU this process used, in cores, while they ran.
    pub client_cores: f64,
}

impl Level {
    /// Requests a second.
    pub fn throughput(&self) -> f64 {
        self.requests as f64 / self.elapsed.as_secs_f64().max(1e-9)
    }
}

/// `clients` closed-loop clients asking `op` for `duration` (warm or
/// write), or until every item was read once (cold).
pub async fn level(
    target: &Arc<Target>,
    items: &Arc<Items>,
    op: Op,
    mode: Mode,
    clients: usize,
    duration: Duration,
    seed: u64,
) -> Result<Level> {
    let count = items.count(op);
    if count == 0 {
        return Err(Error::Other(format!(
            "the catalog has no item for {}",
            op.name()
        )));
    }
    let mut rng = Rng::new(seed);
    let zipf = Arc::new(Zipf::new(count, 1.0, &mut rng));
    let next = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicU64::new(0));
    let cpu = measure::cpu::process_time();
    let started = Instant::now();
    let deadline = started + duration;
    let mut tasks = Vec::new();
    for c in 0..clients {
        let (target, items, zipf, next, calls) = (
            target.clone(),
            items.clone(),
            zipf.clone(),
            next.clone(),
            calls.clone(),
        );
        let seed = seed.wrapping_add(1 + c as u64);
        tasks.push(tokio::spawn(async move {
            let mut rng = Rng::new(seed);
            let mut latency = Histogram::default();
            // Writes: client c changes the variants c, c + clients, ...,
            // so that no two clients write one variant at once.
            let mut own = c;
            loop {
                let i = match (op, mode) {
                    (Op::Write, _) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        let i = own % count;
                        own += clients;
                        i
                    }
                    (_, Mode::Warm) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        zipf.sample(&mut rng)
                    }
                    (_, Mode::Cold) => {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= count || Instant::now() >= deadline {
                            break;
                        }
                        i
                    }
                };
                let n = calls.fetch_add(1, Ordering::Relaxed);
                let began = Instant::now();
                target.call(&items, op, i, n).await?;
                latency.record(began.elapsed());
            }
            Ok::<_, Error>(latency)
        }));
    }
    let mut latency = Histogram::default();
    for task in tasks {
        let done = task
            .await
            .map_err(|e| Error::Other(format!("a client failed: {e}")))??;
        latency.merge(&done);
    }
    let elapsed = started.elapsed();
    let client_cores =
        (measure::cpu::process_time() - cpu).as_secs_f64() / elapsed.as_secs_f64().max(1e-9);
    Ok(Level {
        clients,
        requests: latency.count(),
        elapsed,
        latency,
        client_cores,
    })
}

/// Reads every item of `op` once, untimed: what a warm run starts from.
pub async fn prefill(target: &Arc<Target>, items: &Arc<Items>, op: Op) -> Result<()> {
    level(
        target,
        items,
        op,
        Mode::Cold,
        PREFILL,
        Duration::from_secs(3600),
        0,
    )
    .await?;
    Ok(())
}

/// What a run measured: per operation, its levels.
pub struct Report {
    /// What ran.
    pub target: String,
    /// Warm or cold, for reads.
    pub mode: Mode,
    /// Per operation, each level in turn.
    pub ops: Vec<(Op, Vec<Level>)>,
}

impl Report {
    /// The report as one JSON object, durations in nanoseconds.
    pub fn to_json(&self) -> String {
        let ops: Vec<serde_json::Value> = self
            .ops
            .iter()
            .map(|(op, levels)| {
                let levels: Vec<serde_json::Value> = levels
                    .iter()
                    .map(|level| {
                        let mut latency = serde_json::Map::new();
                        latency.insert("count".into(), level.latency.count().into());
                        latency.insert(
                            "mean_ns".into(),
                            (level.latency.mean().as_nanos() as u64).into(),
                        );
                        latency.insert(
                            "max_ns".into(),
                            (level.latency.max().as_nanos() as u64).into(),
                        );
                        for (label, quantile) in measure::QUANTILES {
                            latency.insert(
                                format!("{}_ns", label.replace('.', "_")),
                                (level.latency.quantile(quantile).as_nanos() as u64).into(),
                            );
                        }
                        serde_json::json!({
                            "clients": level.clients,
                            "requests": level.requests,
                            "elapsed_ns": level.elapsed.as_nanos() as u64,
                            "throughput": level.throughput(),
                            "client_cores": level.client_cores,
                            "latency": latency,
                        })
                    })
                    .collect();
                serde_json::json!({ "op": op.name(), "levels": levels })
            })
            .collect();
        serde_json::json!({
            "target": self.target,
            "mode": self.mode.name(),
            "ops": ops,
        })
        .to_string()
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use measure::short;
        writeln!(
            f,
            "{}, {} reads, closed loop:",
            self.target,
            self.mode.name()
        )?;
        writeln!(
            f,
            "{:<8}{:>8}{:>10}{:>12}{:>10}{:>10}{:>10}{:>10}{:>8}",
            "", "clients", "requests", "per second", "p50", "p90", "p99", "max", "cores"
        )?;
        for (op, levels) in &self.ops {
            for level in levels {
                writeln!(
                    f,
                    "{:<8}{:>8}{:>10}{:>12.0}{:>10}{:>10}{:>10}{:>10}{:>8.1}",
                    op.name(),
                    level.clients,
                    level.requests,
                    level.throughput(),
                    short(level.latency.quantile(0.5)),
                    short(level.latency.quantile(0.9)),
                    short(level.latency.quantile(0.99)),
                    short(level.latency.max()),
                    level.client_cores
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Arc<Items> {
        Arc::new(Items {
            products: (0..n).map(|i| format!("p{i}")).collect(),
            categories: vec!["c0".into()],
            searches: vec!["word ".into()],
            skus: (0..n).map(|i| format!("p{i}-M")).collect(),
            facets: Vec::new(),
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cold_level_reads_every_item_once() {
        let target = Arc::new(Target::Null);
        let level = level(
            &target,
            &items(1_000),
            Op::Page,
            Mode::Cold,
            16,
            Duration::from_secs(60),
            1,
        )
        .await
        .unwrap();
        assert_eq!(level.requests, 1_000);
        assert!(level.elapsed < Duration::from_secs(60));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_warm_level_runs_for_its_time_and_reports() {
        let target = Arc::new(Target::Null);
        let items = items(100);
        let warm = level(
            &target,
            &items,
            Op::Page,
            Mode::Warm,
            4,
            Duration::from_millis(100),
            1,
        )
        .await
        .unwrap();
        assert!(warm.requests > 100);
        assert!(warm.elapsed >= Duration::from_millis(100));
        let report = Report {
            target: target.name(),
            mode: Mode::Warm,
            ops: vec![(Op::Page, vec![warm])],
        };
        let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
        assert_eq!(json["ops"][0]["op"], "page");
        assert_eq!(json["ops"][0]["levels"][0]["clients"], 4);
        assert!(report.to_string().contains("per second"));
    }
}
