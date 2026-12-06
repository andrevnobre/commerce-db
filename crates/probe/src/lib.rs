//! The write-to-visible probe (`docs/design.md` §5.1, §17).
//!
//! A writer changes prices on a schedule while probes read every surface
//! that shows them — the product page, the category listing, the related
//! block that shows the product, facet counts and search — through the
//! engine's public API, as a storefront would. Each write sets a price no
//! other write sets, and prices only go up, so a read tells which write it
//! reflects:
//!
//! - a page or card shows the price;
//! - a search for the product's own term, filtered to prices at least that
//!   of its newest acknowledged write, must find it if the price index is
//!   fresh, and its card shows the price;
//! - a facet count filtered to the product alone, with price bands cut at
//!   the writes in question, counts it in the band of the write the index
//!   holds.
//!
//! From that the probe reports:
//!
//! - **Violations**: reads that started after a write was acknowledged and
//!   still showed an older price. The closure runs before the
//!   acknowledgement (§14, *The invalidation closure*), so this must be 0;
//!   tests run the probe and fail on anything else.
//! - **Acknowledgement latency**: from when the write was due to when it
//!   was acknowledged — the durable write and its closure.
//! - **Write to visible**, per surface: from when the write was due to the
//!   end of the first read of that surface showing it, or a later write to
//!   the same product. That includes recomputing the dropped answer.
//!
//! Writes follow a fixed schedule — open loop — and every latency is
//! measured from when the write was due, not from when it was sent: a
//! stall delays every write behind it, and each of those counts, as it
//! would for real clients. Measuring from the send instead hides the stall
//! in a single sample (coordinated omission).
//!
//! Background readers add read load on the same surfaces, picking products
//! with the same skew as the writer, and check for violations too.

mod neighbours;
mod report;

pub use neighbours::{Neighbours, NeighboursReport, Pressure, Side, run_neighbours};

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use catalog::{
    AttributeKind, AttributeValue, Catalog, CategoryInput, Facet, FacetQuery, FacetValue, Filter,
    ImportMode, Link, Price, ProductInput, Request, SearchQuery, Sort, Status, TenantId,
    VariantInput, WriteOp,
};
use shapes::{
    Budget, Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, RelatedBlock,
    RelatedParams, SearchProducts, Stats,
};
use storage::Storage;

pub use measure::Histogram;

use measure::{Rng, Zipf};

/// Prices from writes start here; the catalog's initial prices are below.
const WRITTEN: u64 = 1_000_000_000;

/// Operations per request while loading the catalog.
const LOAD_BATCH: usize = 64;

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Products in the catalog, each with one variant.
    pub products: usize,
    /// Products per category, 1 to 100: a category's listing is one page.
    pub per_category: usize,
    /// Price changes to make.
    pub writes: usize,
    /// Price changes per second.
    pub rate: f64,
    /// Background reader threads.
    pub readers: usize,
    /// How concentrated writes and reads are on a few products: 0 is
    /// uniform, 1 is typical of product traffic.
    pub skew: f64,
    /// Seeds the choice of products.
    pub seed: u64,
    /// The engine's answer budget.
    pub budget: Budget,
    /// How long to wait after the last write for the probes to see it.
    pub settle: Duration,
    /// Products to bulk-import while the probe runs, in categories and
    /// with words of their own, so they change nothing the probes read but
    /// compete with their writes for the tenant, the storage and the
    /// closure. 0 for none.
    pub import: usize,
    /// Operations per chunk of that import.
    pub import_chunk: usize,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            products: 2_000,
            per_category: 24,
            writes: 5_000,
            rate: 500.0,
            readers: 4,
            skew: 1.0,
            seed: 1,
            budget: Budget::default(),
            settle: Duration::from_secs(10),
            import: 0,
            import_chunk: 100,
        }
    }
}

/// A surface a write shows on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// `get_product` of the product.
    Page,
    /// `list_category_page` of its category.
    Listing,
    /// `related_block` of the product that shows it.
    Related,
    /// `facet_counts` of its category, filtered to the product, by price
    /// band.
    Facets,
    /// `search_products` for the product's own term, filtered by price.
    Search,
}

/// How many surfaces there are.
const SURFACES: usize = 5;

impl Surface {
    /// Every surface, in report order.
    pub const ALL: [Surface; SURFACES] = [
        Surface::Page,
        Surface::Listing,
        Surface::Related,
        Surface::Facets,
        Surface::Search,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// Its name in reports.
    pub fn name(self) -> &'static str {
        match self {
            Surface::Page => "page",
            Surface::Listing => "listing",
            Surface::Related => "related",
            Surface::Facets => "facets",
            Surface::Search => "search",
        }
    }
}

/// What a run measured.
#[derive(Debug, Clone)]
pub struct Report {
    /// What ran.
    pub config: Config,
    /// From the first write due to the last one seen everywhere.
    pub elapsed: Duration,
    /// From each write due to its acknowledgement.
    pub ack: Histogram,
    /// Per surface, in [`Surface::ALL`] order: from each write due to the
    /// first read showing it.
    pub visible: [Histogram; SURFACES],
    /// Per surface: writes no probe saw before the settle time ran out.
    pub unseen: [u64; SURFACES],
    /// Reads made by probes and readers.
    pub reads: u64,
    /// How long each of those reads took.
    pub read: Histogram,
    /// Reads that started after a write was acknowledged and showed an
    /// older value. Must be 0.
    pub violations: u64,
    /// What the engine did.
    pub engine: Stats,
    /// The import that ran beside the probe. `None` without one.
    pub import: Option<Imported>,
}

/// An import that ran beside the probe: products, chunks, and how long it
/// took.
pub type Imported = (usize, u64, Duration);

/// What can stop a run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration cannot run.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// Loading or writing the catalog failed.
    #[error(transparent)]
    Catalog(#[from] catalog::Error),
    /// Reading a shape failed.
    #[error(transparent)]
    Shape(#[from] shapes::Error),
    /// A probe read an answer that does not hold the product it watches.
    #[error("{0}")]
    Missing(String),
}

/// The result of a run.
pub type Result<T> = std::result::Result<T, Error>;

/// Loads a catalog into `storage`, runs the writes and probes, and reports.
pub fn run<S: Storage>(storage: S, config: &Config) -> Result<Report> {
    check(config)?;
    let engine = Engine::with_budget(Catalog::new(storage), config.budget);
    let tenant = prepare(&engine, "probe", config)?;
    measure(&engine, tenant, config)
}

/// Creates tenant `name` in `engine` and loads the probe's catalog into it.
pub(crate) fn prepare<S: Storage>(
    engine: &Engine<S>,
    name: &str,
    config: &Config,
) -> Result<TenantId> {
    check(config)?;
    let tenant = engine.catalog().create_tenant(name)?;
    load(engine, tenant, config)?;
    Ok(tenant)
}

/// Runs the writes and probes on a tenant [`prepare`] loaded, and reports.
/// Other tenants of the same engine may be measured at the same time.
pub(crate) fn measure<S: Storage>(
    engine: &Engine<S>,
    tenant: TenantId,
    config: &Config,
) -> Result<Report> {
    let mut rng = Rng::new(config.seed);
    let zipf = Zipf::new(config.products, config.skew, &mut rng);
    let start = Instant::now();
    let state = State::new(config, start);
    let world = World {
        engine,
        tenant,
        config,
        zipf: &zipf,
        state: &state,
    };

    let finished = thread::scope(|scope| -> Result<(Instant, Option<Imported>)> {
        let probes: Vec<_> = Surface::ALL
            .into_iter()
            .map(|surface| scope.spawn(move || world.probe(surface)))
            .collect();
        let readers: Vec<_> = (0..config.readers)
            .map(|i| {
                let seed = config.seed.wrapping_add(1 + i as u64);
                scope.spawn(move || world.read(Rng::new(seed)))
            })
            .collect();
        let importer = (config.import > 0).then(|| scope.spawn(move || world.import()));
        let written = world.write(rng);
        let finished = match &written {
            Ok(()) => world.settle(),
            Err(_) => Instant::now(),
        };
        state.stop.store(true, Ordering::SeqCst);
        state.wake();
        let mut outcome = written.map(|()| finished);
        for handle in probes.into_iter().chain(readers) {
            let joined = handle.join().expect("probe threads do not panic");
            if outcome.is_ok() {
                outcome = joined.map(|()| finished);
            }
        }
        let imported = match importer {
            Some(handle) => Some(handle.join().expect("the importer does not panic")?),
            None => None,
        };
        outcome.map(|finished| (finished, imported))
    })?;
    let (finished, imported) = finished;

    let unseen = Surface::ALL.map(|surface| {
        lock(&state.pending[surface.index()])
            .values()
            .map(|writes| writes.len() as u64)
            .sum()
    });
    Ok(Report {
        config: config.clone(),
        elapsed: finished - start,
        ack: lock(&state.ack).clone(),
        visible: Surface::ALL.map(|surface| lock(&state.visible[surface.index()]).clone()),
        unseen,
        reads: state.reads.load(Ordering::SeqCst),
        read: lock(&state.read).clone(),
        violations: state.violations.load(Ordering::SeqCst),
        engine: engine.stats(),
        import: imported,
    })
}

fn check(config: &Config) -> Result<()> {
    let fail = |what: &str| Err(Error::Config(what.into()));
    if config.products < 2 || config.products as u64 >= WRITTEN {
        return fail("products must be at least 2");
    }
    if !(1..=shapes::MAX_PAGE_SIZE as usize).contains(&config.per_category) {
        return fail("per-category must be 1 to 100");
    }
    if config.writes == 0 || config.writes as u64 >= u64::MAX - WRITTEN {
        return fail("writes must be at least 1");
    }
    if !(config.rate.is_finite() && config.rate > 0.0) {
        return fail("rate must be positive");
    }
    if !(config.skew.is_finite() && config.skew >= 0.0) {
        return fail("skew must be 0 or more");
    }
    if !(1..=catalog::MAX_CHUNK_OPS).contains(&config.import_chunk) {
        return fail("import chunks must be 1 to 1000 operations");
    }
    Ok(())
}

fn product(i: usize) -> String {
    format!("p{i}")
}

fn sku(i: usize) -> String {
    format!("p{i}-v")
}

fn category_of(i: usize, config: &Config) -> String {
    format!("c{}", i / config.per_category)
}

/// The product whose related block shows product `i`.
fn shown_by(i: usize, config: &Config) -> usize {
    (i + 1) % config.products
}

/// Every product active and in stock at a price under [`WRITTEN`], one
/// listing page per category, each product's related block showing the
/// product before it, and each carrying its own number in attribute `n`,
/// which lets a facet count be narrowed to it.
fn load<S: Storage>(engine: &Engine<S>, tenant: TenantId, config: &Config) -> Result<()> {
    let catalog = engine.catalog();
    catalog.define_attribute(tenant, "n", AttributeKind::Integer { scale: 0 })?;
    let mut ops = Vec::new();
    let categories = config.products.div_ceil(config.per_category);
    for c in 0..categories {
        ops.push(WriteOp::PutCategory(CategoryInput {
            external_id: format!("c{c}"),
            name: format!("Category {c}"),
            slug: format!("c{c}"),
            parent: None,
            rank: c as u64,
        }));
    }
    for i in 0..config.products {
        ops.push(WriteOp::UpsertProduct(ProductInput {
            external_id: product(i),
            status: Status::Active,
            title: format!("Product {i}"),
            description: String::new(),
            attributes: [("n".to_owned(), AttributeValue::Integer(i as i64))].into(),
            variants: vec![VariantInput {
                external_id: sku(i),
                attributes: Default::default(),
                price: Some(brl(i as u64 + 1)),
            }],
        }));
        ops.push(WriteOp::AdjustStock {
            sku: sku(i),
            delta: 1_000_000,
            allow_negative: false,
        });
        ops.push(WriteOp::Link(Link::InCategory {
            product: product(i),
            category: category_of(i, config),
            rank: (i % config.per_category) as u64,
        }));
    }
    for i in 0..config.products {
        ops.push(WriteOp::Link(Link::RelatedTo {
            product: product(shown_by(i, config)),
            shown: product(i),
            position: 0,
        }));
    }
    for (n, chunk) in ops.chunks(LOAD_BATCH).enumerate() {
        engine.apply(
            tenant,
            &Request {
                idempotency_key: format!("load-{n}"),
                ops: chunk.to_vec(),
            },
        )?;
    }
    Ok(())
}

fn brl(amount_minor: u64) -> Price {
    Price {
        amount_minor,
        currency: "BRL".into(),
    }
}

/// What the threads share.
struct State {
    /// When the first write is due.
    start: Instant,
    interval: Duration,
    /// Per product: 1 + the index of its latest acknowledged write, or 0.
    acked: Vec<AtomicUsize>,
    /// Per surface: the writes no read has shown yet, by product, oldest
    /// first.
    pending: [Mutex<BTreeMap<usize, VecDeque<usize>>>; SURFACES],
    visible: [Mutex<Histogram>; SURFACES],
    ack: Mutex<Histogram>,
    read: Mutex<Histogram>,
    reads: AtomicU64,
    violations: AtomicU64,
    stop: AtomicBool,
    /// Bumped when there is something new for the probes.
    news: Mutex<u64>,
    woken: Condvar,
}

impl State {
    fn new(config: &Config, start: Instant) -> State {
        State {
            start,
            interval: Duration::from_secs_f64(1.0 / config.rate),
            acked: (0..config.products).map(|_| AtomicUsize::new(0)).collect(),
            pending: Default::default(),
            visible: Default::default(),
            ack: Default::default(),
            read: Default::default(),
            reads: AtomicU64::new(0),
            violations: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            news: Mutex::new(0),
            woken: Condvar::new(),
        }
    }

    fn wake(&self) {
        *lock(&self.news) += 1;
        self.woken.notify_all();
    }

    fn due(&self, write: usize) -> Instant {
        self.start + self.interval * u32::try_from(write).unwrap_or(u32::MAX)
    }
}

/// Everything a thread of the run needs.
struct World<'a, S> {
    engine: &'a Engine<S>,
    tenant: TenantId,
    config: &'a Config,
    zipf: &'a Zipf,
    state: &'a State,
}

// Not derived: deriving would require `S: Copy`, and only references are
// copied.
impl<S> Clone for World<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for World<'_, S> {}

impl<S: Storage> World<'_, S> {
    /// Bulk-imports `config.import` products of their own, in chunks of
    /// `config.import_chunk` operations, as the probe runs; returns the
    /// products, the chunks and how long it took.
    fn import(&self) -> Result<Imported> {
        let catalog = self.engine.catalog();
        let mut ops = Vec::new();
        let categories = self.config.import.div_ceil(self.config.per_category);
        for c in 0..categories {
            ops.push(WriteOp::PutCategory(CategoryInput {
                external_id: format!("import-c{c}"),
                name: format!("Imported {c}"),
                slug: format!("import-c{c}"),
                parent: None,
                rank: c as u64,
            }));
        }
        for i in 0..self.config.import {
            ops.push(WriteOp::UpsertProduct(ProductInput {
                external_id: format!("import-{i}"),
                status: Status::Active,
                title: format!("Imported item {i}"),
                description: String::new(),
                attributes: Default::default(),
                variants: vec![VariantInput {
                    external_id: format!("import-{i}-v"),
                    attributes: Default::default(),
                    price: Some(brl(i as u64 + 1)),
                }],
            }));
            ops.push(WriteOp::Link(Link::InCategory {
                product: format!("import-{i}"),
                category: format!("import-c{}", i / self.config.per_category),
                rank: (i % self.config.per_category) as u64,
            }));
        }
        let start = Instant::now();
        let mut import = catalog.begin_import(self.tenant, "probe-import", ImportMode::Merge)?;
        for chunk in ops.chunks(self.config.import_chunk) {
            catalog.import_chunk(&mut import, chunk.to_vec())?;
        }
        let chunks = import.chunks();
        catalog.finish_import(import, None)?;
        Ok((self.config.import, chunks, start.elapsed()))
    }

    /// Makes every write on schedule.
    fn write(&self, mut rng: Rng) -> Result<()> {
        let state = self.state;
        for n in 0..self.config.writes {
            let due = state.due(n);
            wait_until(due);
            let p = self.zipf.sample(&mut rng);
            for pending in &state.pending {
                lock(pending).entry(p).or_default().push_back(n);
            }
            state.wake();
            self.engine.apply(
                self.tenant,
                &Request {
                    idempotency_key: format!("w{n}"),
                    ops: vec![WriteOp::SetPrice {
                        sku: sku(p),
                        price: brl(WRITTEN + n as u64),
                    }],
                },
            )?;
            lock(&state.ack).record(Instant::now() - due);
            state.acked[p].fetch_max(n + 1, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Waits until the probes have seen every write, or the settle time
    /// runs out; returns when.
    fn settle(&self) -> Instant {
        let deadline = Instant::now() + self.config.settle;
        let last_due = self.state.due(self.config.writes - 1);
        loop {
            let now = Instant::now();
            let all_seen = self.state.pending.iter().all(|p| lock(p).is_empty());
            if all_seen || now >= deadline {
                return now.max(last_due);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Reads `surface` for every product with a write it has not shown,
    /// until stopped.
    fn probe(&self, surface: Surface) -> Result<()> {
        let state = self.state;
        let mut seen_news = 0;
        loop {
            let watched: Vec<usize> = lock(&state.pending[surface.index()])
                .keys()
                .copied()
                .collect();
            if watched.is_empty() {
                if state.stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                let news = lock(&state.news);
                if *news == seen_news {
                    let (news, _) = state
                        .woken
                        .wait_timeout(news, Duration::from_millis(5))
                        .unwrap_or_else(PoisonError::into_inner);
                    seen_news = *news;
                } else {
                    seen_news = *news;
                }
                continue;
            }
            for p in watched {
                let (shown, ended) = self.observe(surface, p)?;
                let Some(shown) = shown else { continue };
                let mut pending = lock(&state.pending[surface.index()]);
                let Some(writes) = pending.get_mut(&p) else {
                    continue;
                };
                while writes.front().is_some_and(|&n| n <= shown) {
                    let n = writes.pop_front().expect("checked");
                    let due = state.due(n);
                    lock(&state.visible[surface.index()])
                        .record(ended.saturating_duration_since(due));
                }
                if writes.is_empty() {
                    pending.remove(&p);
                }
            }
            if state.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
        }
    }

    /// Reads random surfaces of products picked with the writer's skew,
    /// until stopped, checking each read for violations.
    fn read(&self, mut rng: Rng) -> Result<()> {
        while !self.state.stop.load(Ordering::SeqCst) {
            let p = self.zipf.sample(&mut rng);
            let surface = Surface::ALL[rng.below(Surface::ALL.len())];
            self.observe(surface, p)?;
        }
        Ok(())
    }

    /// Reads `surface` for product `p`: which write it shows, if any, and
    /// when the read ended. Counts a violation if the read started after a
    /// later write to `p` was acknowledged.
    fn observe(&self, surface: Surface, p: usize) -> Result<(Option<usize>, Instant)> {
        let state = self.state;
        let floor = state.acked[p].load(Ordering::SeqCst);
        let began = Instant::now();
        let shown = self.shown_on(surface, p, floor)?;
        let ended = Instant::now();
        state.reads.fetch_add(1, Ordering::Relaxed);
        lock(&state.read).record(ended - began);
        if floor > 0 && shown.is_none_or(|n| n + 1 < floor) {
            state.violations.fetch_add(1, Ordering::SeqCst);
        }
        Ok((shown, ended))
    }

    /// The write `surface` shows for product `p`, if any: for a facet
    /// count, the newest of the writes it asked about that the count is at
    /// or above. `floor` is 1 + the newest write to `p` acknowledged before
    /// the read started, or 0.
    fn shown_on(&self, surface: Surface, p: usize, floor: usize) -> Result<Option<usize>> {
        let written = |price: u64| {
            price
                .checked_sub(WRITTEN)
                .map(|n| usize::try_from(n).expect("a write index"))
        };
        let (engine, tenant) = (self.engine, self.tenant);
        let missing = |what: &str| {
            Error::Missing(format!(
                "{} has no {what} for {}",
                surface.name(),
                product(p)
            ))
        };
        match surface {
            Surface::Page | Surface::Listing | Surface::Related => {
                Ok(written(self.price_on(surface, p)?))
            }
            Surface::Search => {
                // At least the newest acknowledged write's price: a fresh
                // index cannot leave the product out.
                let min = WRITTEN + floor.saturating_sub(1) as u64;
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
                let answer = engine.answer::<SearchProducts>(tenant, &query, None)?;
                let page = answer
                    .output
                    .as_ref()
                    .as_ref()
                    .ok_or_else(|| missing("page"))?;
                match page.products.first() {
                    None => Ok(None),
                    Some(card) if card.id == product(p) => {
                        let price = card.price_from.as_ref().ok_or_else(|| missing("price"))?;
                        Ok(written(price.amount_minor))
                    }
                    Some(_) => Err(missing("card of its own")),
                }
            }
            Surface::Facets => {
                // The writes in question, as band boundaries: the newest
                // acknowledged one, always, so that a fresh count is never
                // below it; and the newest of those no probe has seen past
                // it, up to the cap. Older ones need no boundary: a fresh
                // count is past them.
                let acknowledged = floor.checked_sub(1);
                let mut newer: Vec<usize> = lock(&self.state.pending[surface.index()])
                    .get(&p)
                    .map(|pending| {
                        pending
                            .iter()
                            .copied()
                            .filter(|&n| acknowledged.is_none_or(|a| n > a))
                            .collect()
                    })
                    .unwrap_or_default();
                newer.sort_unstable();
                newer.dedup();
                let room = catalog::MAX_BOUNDARIES - usize::from(acknowledged.is_some());
                if newer.len() > room {
                    newer.drain(..newer.len() - room);
                }
                let writes: Vec<usize> = acknowledged.into_iter().chain(newer).collect();
                let boundaries: Vec<u64> = if writes.is_empty() {
                    vec![WRITTEN]
                } else {
                    writes.iter().map(|&n| WRITTEN + n as u64).collect()
                };
                let n = i64::try_from(p).expect("a product number");
                let query = FacetQuery {
                    category: category_of(p, self.config),
                    filters: vec![Filter::Integer {
                        attribute: "n".into(),
                        min: Some(n),
                        max: Some(n),
                    }],
                    facets: vec![Facet::Price {
                        currency: "BRL".into(),
                        boundaries,
                    }],
                    only_purchasable: false,
                };
                let answer = engine.answer::<FacetCountsShape>(tenant, &query, None)?;
                let counts = answer
                    .output
                    .as_ref()
                    .as_ref()
                    .ok_or_else(|| missing("counts"))?;
                // In no band, the index has lost the product's price: as
                // stale as showing an older one.
                let Some(band) = counts.facets[0]
                    .iter()
                    .position(|count| count.products == 1)
                else {
                    return Ok(None);
                };
                match &counts.facets[0][band].value {
                    FacetValue::Price { min: None, .. } => Ok(None),
                    FacetValue::Price { min: Some(min), .. } => Ok(written(*min)),
                    _ => Err(missing("price band")),
                }
            }
        }
    }

    /// The price `surface` shows for product `p`, on a page or a card.
    fn price_on(&self, surface: Surface, p: usize) -> Result<u64> {
        let (engine, tenant) = (self.engine, self.tenant);
        let missing = |what: &str| {
            Error::Missing(format!(
                "{} has no {what} for {}",
                surface.name(),
                product(p)
            ))
        };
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
                    category: category_of(p, self.config),
                    page: 0,
                    size: self.config.per_category as u32,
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
                    product: product(shown_by(p, self.config)),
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
            Surface::Facets | Surface::Search => unreachable!("read by shown_on"),
        };
        Ok(price.ok_or_else(|| missing("price"))?.amount_minor)
    }
}

/// Returns at `due`, or right away if it has passed. A sleep alone wakes
/// late — by a few hundred microseconds on some systems — and the lateness
/// would count against the write, so the last stretch spins.
fn wait_until(due: Instant) {
    const SPIN: Duration = Duration::from_millis(2);
    if let Some(wait) = due.checked_duration_since(Instant::now())
        && wait > SPIN
    {
        thread::sleep(wait - SPIN);
    }
    while Instant::now() < due {
        std::hint::spin_loop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
