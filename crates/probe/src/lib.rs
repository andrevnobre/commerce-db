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
//!
//! The probe reads and writes through a [`Target`]: the engine in this
//! process ([`InProcess`]), or a system across a network (the `compare`
//! crate). How often a probe looks at a pending write is a [`Look`]
//! schedule: in process, as often as it can; over a network, every few
//! milliseconds at first and then a share of the write's age, so that
//! each result is precise to the larger of the two (`docs/design.md`
//! §17, *Probing over the network*). A write not seen within the cap is
//! counted as never seen.
//!
//! A run may kill a part of the system and start it again ([`Fault`]).
//! Calls that fail are then counted, not fatal: a looker or reader tries
//! again later, a writer sends the same write again until it is
//! acknowledged, and the report says what failed, what was stale, and how
//! long until every write made during the failure showed everywhere
//! (`docs/design.md` §17, *When things break*).

mod fault;
mod neighbours;
mod report;
mod target;

pub use fault::{DEADLINE, Fault, Faulted, Second};
pub use neighbours::{Neighbours, NeighboursReport, Pressure, Side, run_neighbours};
pub use target::{Band, InProcess, Target};

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use catalog::{
    AttributeKind, AttributeValue, Catalog, CategoryInput, Link, Price, ProductInput, Request,
    Status, TenantId, VariantInput, WriteOp,
};
use shapes::{Budget, Engine, Stats};
use storage::Storage;

pub use measure::Histogram;

use measure::{Rng, Zipf};

/// Prices from writes start here; the catalog's initial prices are below.
pub const WRITTEN: u64 = 1_000_000_000;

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
    /// The engine's answer budget, for a target in this process.
    pub budget: Budget,
    /// How long after it was due a write may take to show on a surface.
    /// Past it, the write counts as never seen there. The run ends when
    /// every write is seen or past it.
    pub cap: Duration,
    /// When probes look at a surface again for a write it has not shown.
    pub look: Look,
    /// Threads looking at each surface.
    pub lookers: usize,
    /// Threads writing, each sending its writes one at a time: one is a
    /// single client, as the probe always was; more let the target take
    /// writes at once, as a busy shop sends them. A product's writes all
    /// go through the same writer.
    pub writers: usize,
    /// How long the background readers read before the first write, so
    /// that caches hold answers of every age, as in a shop that has been
    /// open a while, rather than all filled when the run starts.
    pub warmup: Duration,
    /// Products to bulk-import while the probe runs, in categories and
    /// with words of their own, so they change nothing the probes read but
    /// compete with their writes for the tenant, the storage and the
    /// closure. 0 for none. In process only.
    pub import: usize,
    /// Operations per chunk of that import.
    pub import_chunk: usize,
    /// A part to kill during the run, and start again. `None` for none:
    /// then any failed call ends the run.
    pub fault: Option<Fault>,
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
            cap: Duration::from_secs(10),
            look: Look::EAGER,
            lookers: 1,
            writers: 1,
            warmup: Duration::ZERO,
            import: 0,
            import_chunk: 100,
            fault: None,
        }
    }
}

/// When to look again at a surface for a write it has not shown: first
/// as soon as the write is acknowledged, the moment it may first show;
/// then after `first`, or after `share` of the write's age, whichever is
/// longer. A
/// write that shows at age *t* is then measured to within the larger of
/// `first` and `share` × *t*, and a write that takes long is looked at a
/// few dozen times, not thousands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// The shortest wait between two looks.
    pub first: Duration,
    /// The wait as a share of the age of the oldest write not shown.
    pub share: f64,
}

impl Look {
    /// Look again as soon as the last look ended: for a target in this
    /// process, where a read costs microseconds.
    pub const EAGER: Look = Look {
        first: Duration::ZERO,
        share: 0.0,
    };

    /// Every 5 ms, then every tenth of the write's age: across a network,
    /// where a read costs a round trip.
    pub const NETWORK: Look = Look {
        first: Duration::from_millis(5),
        share: 0.1,
    };

    /// How long to wait before looking again at a write of age `age`.
    pub fn wait(self, age: Duration) -> Duration {
        self.first.max(age.mul_f64(self.share))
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
pub(crate) const SURFACES: usize = 5;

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
    /// What it ran against.
    pub target: String,
    /// From the first write due to the last one seen everywhere.
    pub elapsed: Duration,
    /// From each write due to its acknowledgement.
    pub ack: Histogram,
    /// Per surface, in [`Surface::ALL`] order: from each write due to the
    /// first read showing it.
    pub visible: [Histogram; SURFACES],
    /// Per surface: writes no probe saw within the cap.
    pub unseen: [u64; SURFACES],
    /// How late each look started after its schedule: small next to the
    /// look's wait, or the probe could not keep up and its results are
    /// coarser than the schedule says.
    pub late: Histogram,
    /// Reads made by probes and readers.
    pub reads: u64,
    /// How long each of those reads took.
    pub read: Histogram,
    /// Reads that started after a write was acknowledged and showed an
    /// older value. Must be 0 for this engine.
    pub violations: u64,
    /// What the engine did, for a target in this process.
    pub engine: Option<Stats>,
    /// The import that ran beside the probe. `None` without one.
    pub import: Option<Imported>,
    /// What the failure did, in a run with one.
    pub fault: Option<Faulted>,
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
    /// A target across a network failed.
    #[error("{0}")]
    Target(String),
    /// A fault's kill or start command failed.
    #[error("fault: {0}")]
    Fault(String),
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
    let target = InProcess::new(engine, tenant, config.per_category, config.products);
    let mut report = measure_on(&target, config)?;
    report.engine = Some(engine.stats());
    Ok(report)
}

/// Runs the writes and probes against `target`, which must hold the
/// probe's catalog for `config` ([`catalog_ops`]), and reports.
pub fn measure_on<T: Target>(target: &T, config: &Config) -> Result<Report> {
    check(config)?;
    let mut rng = Rng::new(config.seed);
    let zipf = Zipf::new(config.products, config.skew, &mut rng);
    // The first write is due after the warmup; readers start now.
    let origin = Instant::now();
    let start = origin + config.warmup;
    let state = State::new(config, origin, start);
    let world = World {
        target,
        config,
        zipf: &zipf,
        state: &state,
    };

    // The products to write, in order, then split among the writers:
    // each product always to the same one, so that its writes stay in
    // order, as one client per product would send them.
    let writers = config.writers.max(1);
    let mut schedules: Vec<Vec<(usize, usize)>> = vec![Vec::new(); writers];
    for n in 0..config.writes {
        let p = zipf.sample(&mut rng);
        schedules[p % writers].push((n, p));
    }
    let finished = thread::scope(|scope| -> Result<(Instant, Option<Imported>)> {
        let lookers: Vec<_> = Surface::ALL
            .into_iter()
            .flat_map(|surface| (0..config.lookers).map(move |_| surface))
            .map(|surface| scope.spawn(move || world.probe(surface)))
            .collect();
        let readers: Vec<_> = (0..config.readers)
            .map(|i| {
                let seed = config.seed.wrapping_add(1 + i as u64);
                scope.spawn(move || world.read(Rng::new(seed)))
            })
            .collect();
        let importer = (config.import > 0).then(|| scope.spawn(move || target.import(config)));
        let fault = config
            .fault
            .as_ref()
            .map(|fault| scope.spawn(move || world.inject(fault)));
        let mut handles: Vec<_> = schedules
            .iter()
            .skip(1)
            .map(|schedule| scope.spawn(move || world.write(schedule)))
            .collect();
        let mut written = world.write(&schedules[0]);
        for handle in handles.drain(..) {
            let joined = handle.join().expect("writers do not panic");
            if written.is_ok() {
                written = joined;
            }
        }
        let finished = match &written {
            Ok(()) => world.settle(),
            Err(_) => Instant::now(),
        };
        state.stop.store(true, Ordering::SeqCst);
        state.wake();
        let mut outcome = written.map(|()| finished);
        for handle in lookers.into_iter().chain(readers) {
            let joined = handle.join().expect("probe threads do not panic");
            if outcome.is_ok() {
                outcome = joined.map(|()| finished);
            }
        }
        let imported = match importer {
            Some(handle) => Some(handle.join().expect("the importer does not panic")?),
            None => None,
        };
        if let Some(handle) = fault {
            handle.join().expect("the fault does not panic")?;
        }
        outcome.map(|finished| (finished, imported))
    })?;
    let (finished, imported) = finished;

    let mut unseen =
        Surface::ALL.map(|surface| state.unseen[surface.index()].load(Ordering::SeqCst));
    for surface in Surface::ALL {
        unseen[surface.index()] += lock(&state.pending[surface.index()])
            .values()
            .map(|watch| watch.writes.len() as u64)
            .sum::<u64>();
    }
    Ok(Report {
        config: config.clone(),
        target: target.name(),
        elapsed: finished - start,
        ack: lock(&state.ack).clone(),
        visible: Surface::ALL.map(|surface| lock(&state.visible[surface.index()]).clone()),
        unseen,
        late: lock(&state.late).clone(),
        reads: state.reads.load(Ordering::SeqCst),
        read: lock(&state.read).clone(),
        violations: state.violations.load(Ordering::SeqCst),
        engine: None,
        import: imported,
        fault: config
            .fault
            .as_ref()
            .and_then(|fault| state.faulted(fault, finished)),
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
    if !(config.look.share.is_finite() && config.look.share >= 0.0) {
        return fail("the look's share must be 0 or more");
    }
    if config.lookers == 0 {
        return fail("lookers must be at least 1");
    }
    if !(1..=catalog::MAX_CHUNK_OPS).contains(&config.import_chunk) {
        return fail("import chunks must be 1 to 1000 operations");
    }
    Ok(())
}

/// Product `i`'s id.
pub fn product(i: usize) -> String {
    format!("p{i}")
}

/// Product `i`'s only variant.
pub fn sku(i: usize) -> String {
    format!("p{i}-v")
}

/// The category product `i` is in.
pub fn category_of(i: usize, per_category: usize) -> String {
    format!("c{}", i / per_category)
}

/// The product whose related block shows product `i`.
pub fn shown_by(i: usize, products: usize) -> usize {
    (i + 1) % products
}

/// The probe's catalog: the attribute declaration, then every category
/// and product. Every product is active and in stock at a price under
/// [`WRITTEN`], one listing page per category, each product's related
/// block showing the product before it, and each carrying its own number
/// in attribute `n`, which lets a facet count be narrowed to it.
pub fn catalog_ops(config: &Config) -> (Vec<WriteOp>, Vec<WriteOp>) {
    let schema = vec![WriteOp::DefineAttribute {
        name: "n".into(),
        kind: AttributeKind::Integer { scale: 0 },
    }];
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
            category: category_of(i, config.per_category),
            rank: (i % config.per_category) as u64,
        }));
    }
    for i in 0..config.products {
        ops.push(WriteOp::Link(Link::RelatedTo {
            product: product(shown_by(i, config.products)),
            shown: product(i),
            position: 0,
        }));
    }
    (schema, ops)
}

fn load<S: Storage>(engine: &Engine<S>, tenant: TenantId, config: &Config) -> Result<()> {
    let (schema, ops) = catalog_ops(config);
    for (n, chunk) in std::iter::once(&schema[..])
        .chain(ops.chunks(LOAD_BATCH))
        .enumerate()
    {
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

/// The products an import beside the probe writes: in categories and with
/// words of their own, so that no probed answer depends on them.
pub(crate) fn import_ops(config: &Config) -> Vec<WriteOp> {
    let mut ops = Vec::new();
    let categories = config.import.div_ceil(config.per_category);
    for c in 0..categories {
        ops.push(WriteOp::PutCategory(CategoryInput {
            external_id: format!("import-c{c}"),
            name: format!("Imported {c}"),
            slug: format!("import-c{c}"),
            parent: None,
            rank: c as u64,
        }));
    }
    for i in 0..config.import {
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
            category: format!("import-c{}", i / config.per_category),
            rank: (i % config.per_category) as u64,
        }));
    }
    ops
}

pub(crate) fn brl(amount_minor: u64) -> Price {
    Price {
        amount_minor,
        currency: "BRL".into(),
    }
}

/// The writes to one product that a surface has not shown yet, and when
/// to look again.
#[derive(Debug)]
struct Watch {
    /// Oldest first.
    writes: VecDeque<usize>,
    /// When the next look is due.
    next: Instant,
    /// A looker is reading it now.
    busy: bool,
}

/// What the threads share.
struct State {
    /// When the first write is due.
    start: Instant,
    interval: Duration,
    /// Per product: 1 + the index of its latest acknowledged write, or 0.
    acked: Vec<AtomicUsize>,
    /// Per surface: the products with writes no read has shown yet.
    pending: [Mutex<BTreeMap<usize, Watch>>; SURFACES],
    /// Per surface: writes dropped at the cap.
    unseen: [AtomicU64; SURFACES],
    visible: [Mutex<Histogram>; SURFACES],
    ack: Mutex<Histogram>,
    read: Mutex<Histogram>,
    late: Mutex<Histogram>,
    reads: AtomicU64,
    violations: AtomicU64,
    stop: AtomicBool,
    /// Bumped when there is something new for the probes.
    news: Mutex<u64>,
    woken: Condvar,
    /// A failed call is counted, not fatal: the run has a fault.
    tolerant: bool,
    /// When the readers started: stamps count from here.
    origin: Instant,
    /// Per write: when it was acknowledged, as a [`fault::stamp`].
    acked_at: Vec<AtomicU64>,
    /// Per write and surface: when a read first showed it.
    seen_at: Vec<[AtomicU64; SURFACES]>,
    /// Per surface: failed reads, and the first and last failure.
    failed_reads: [AtomicU64; SURFACES],
    read_failures: [Mutex<Option<(Instant, Instant)>>; SURFACES],
    failed_writes: AtomicU64,
    write_failures: Mutex<Option<(Instant, Instant)>>,
    /// Per second since `origin`, in a run with a fault.
    timeline: Vec<[AtomicU64; 5]>,
    /// When the fault's kill ran, and when its start returned.
    killed: Mutex<Option<Instant>>,
    started: Mutex<Option<Instant>>,
}

/// Columns of [`State::timeline`].
const READS: usize = 0;
const FAILED: usize = 1;
const STALE: usize = 2;
const ACKED: usize = 3;
const FAILED_WRITES: usize = 4;

impl State {
    fn new(config: &Config, origin: Instant, start: Instant) -> State {
        let tolerant = config.fault.is_some();
        // Long enough for the run: the warmup, the writes, the cap, and
        // the slack a failure adds. Later seconds go in the last.
        let seconds = if tolerant {
            (config.warmup
                + Duration::from_secs_f64(config.writes as f64 / config.rate)
                + config.cap)
                .as_secs() as usize
                + 120
        } else {
            0
        };
        let per_write = if tolerant { config.writes } else { 0 };
        State {
            tolerant,
            origin,
            acked_at: (0..per_write).map(|_| AtomicU64::new(0)).collect(),
            seen_at: (0..per_write).map(|_| Default::default()).collect(),
            failed_reads: Default::default(),
            read_failures: Default::default(),
            failed_writes: AtomicU64::new(0),
            write_failures: Mutex::new(None),
            timeline: (0..seconds).map(|_| Default::default()).collect(),
            killed: Mutex::new(None),
            started: Mutex::new(None),
            start,
            interval: Duration::from_secs_f64(1.0 / config.rate),
            acked: (0..config.products).map(|_| AtomicUsize::new(0)).collect(),
            pending: Default::default(),
            unseen: Default::default(),
            visible: Default::default(),
            ack: Default::default(),
            read: Default::default(),
            late: Default::default(),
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

    /// Waits for news, for at most `wait`.
    fn sleep(&self, seen: &mut u64, wait: Duration) {
        let news = lock(&self.news);
        if *news != *seen {
            *seen = *news;
            return;
        }
        let (news, _) = self
            .woken
            .wait_timeout(news, wait)
            .unwrap_or_else(PoisonError::into_inner);
        *seen = *news;
    }

    fn due(&self, write: usize) -> Instant {
        self.start + self.interval * u32::try_from(write).unwrap_or(u32::MAX)
    }

    /// Counts one of `column` at `at`, in a run with a fault.
    fn tick(&self, column: usize, at: Instant) {
        if let Some(last) = self.timeline.len().checked_sub(1) {
            let second = (at.saturating_duration_since(self.origin).as_secs() as usize).min(last);
            self.timeline[second][column].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Takes `error` from a call: counted and `Ok` if the run has a fault
    /// and the target failed; otherwise the error, which ends the run.
    /// `surface` is the read's; `None` for a write.
    fn tolerate(&self, error: Error, surface: Option<Surface>) -> Result<()> {
        if !self.tolerant || !matches!(error, Error::Target(_)) {
            return Err(error);
        }
        let now = Instant::now();
        let (count, span, column) = match surface {
            Some(surface) => (
                &self.failed_reads[surface.index()],
                &self.read_failures[surface.index()],
                FAILED,
            ),
            None => (&self.failed_writes, &self.write_failures, FAILED_WRITES),
        };
        count.fetch_add(1, Ordering::Relaxed);
        let mut span = lock(span);
        *span = Some(span.map_or((now, now), |(first, _)| (first, now)));
        self.tick(column, now);
        Ok(())
    }

    /// What the failure did, once the run is over.
    fn faulted(&self, fault: &Fault, finished: Instant) -> Option<Faulted> {
        let killed = (*lock(&self.killed))?;
        let started = lock(&self.started).unwrap_or(finished);
        let since = |at: Instant| at.saturating_duration_since(killed);
        let read_failures = std::array::from_fn(|i| {
            lock(&self.read_failures[i]).map(|(a, b)| (since(a), since(b)))
        });
        let write_failures = lock(&self.write_failures).map(|(a, b)| (since(a), since(b)));
        let last_failure = read_failures
            .iter()
            .chain([&write_failures])
            .filter_map(|span| span.map(|(_, last)| last))
            .max()
            .unwrap_or_default();
        let window = since(started).max(last_failure);
        let end = killed + window;

        let mut ack = Histogram::default();
        let mut visible: [Histogram; SURFACES] = Default::default();
        let mut writes = 0;
        let mut recovered = Some(Duration::ZERO);
        for n in 0..self.acked_at.len() {
            let due = self.due(n);
            if due < killed || due > end {
                continue;
            }
            writes += 1;
            if let Some(at) = fault::unstamp(self.origin, self.acked_at[n].load(Ordering::SeqCst)) {
                ack.record(at.saturating_duration_since(due));
            }
            for (i, seen) in self.seen_at[n].iter().enumerate() {
                match fault::unstamp(self.origin, seen.load(Ordering::SeqCst)) {
                    Some(at) => {
                        visible[i].record(at.saturating_duration_since(due));
                        recovered = recovered.map(|r| r.max(since(at)));
                    }
                    None => recovered = None,
                }
            }
        }
        if writes == 0 {
            recovered = Some(window);
        }
        let timeline: Vec<Second> = self
            .timeline
            .iter()
            .map(|second| Second {
                reads: second[READS].load(Ordering::SeqCst),
                failed: second[FAILED].load(Ordering::SeqCst),
                stale: second[STALE].load(Ordering::SeqCst),
                acked: second[ACKED].load(Ordering::SeqCst),
                failed_writes: second[FAILED_WRITES].load(Ordering::SeqCst),
            })
            .collect();
        // The seconds the window covers, whole.
        let first = killed.saturating_duration_since(self.origin).as_secs() as usize;
        let last = end.saturating_duration_since(self.origin).as_secs() as usize;
        let in_window = timeline.get(first..=last.min(timeline.len().saturating_sub(1)));
        let (stale, reads) = in_window.map_or((0, 0), |seconds| {
            seconds.iter().fold((0, 0), |(s, r), second| {
                (s + second.stale, r + second.reads)
            })
        });
        Some(Faulted {
            fault: fault.clone(),
            killed: killed.saturating_duration_since(self.start),
            started: since(started),
            failed_reads: std::array::from_fn(|i| self.failed_reads[i].load(Ordering::SeqCst)),
            read_failures,
            failed_writes: self.failed_writes.load(Ordering::SeqCst),
            write_failures,
            window,
            writes,
            ack,
            visible,
            stale,
            reads,
            recovered,
            timeline,
        })
    }
}

/// Everything a thread of the run needs.
struct World<'a, T> {
    target: &'a T,
    config: &'a Config,
    zipf: &'a Zipf,
    state: &'a State,
}

// Not derived: deriving would require `T: Copy`, and only references are
// copied.
impl<T> Clone for World<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for World<'_, T> {}

impl<T: Target> World<'_, T> {
    /// Makes every write of `schedule` (write number, product) on time.
    fn write(&self, schedule: &[(usize, usize)]) -> Result<()> {
        let state = self.state;
        for &(n, p) in schedule {
            let due = state.due(n);
            wait_until(due);
            for pending in &state.pending {
                // Not looked at before the acknowledgement: a look then
                // tells nothing, and on a cache it would fill the cache
                // with the old answer just before the write.
                lock(pending)
                    .entry(p)
                    .or_insert_with(|| Watch {
                        writes: VecDeque::new(),
                        next: due + self.config.cap,
                        busy: false,
                    })
                    .writes
                    .push_back(n);
            }
            state.wake();
            // Sent again until acknowledged, in a run with a fault: the
            // same write, so a target that took it already applies it once.
            while let Err(error) = self.target.set_price(n, p, WRITTEN + n as u64) {
                state.tolerate(error, None)?;
                thread::sleep(fault::RETRY);
            }
            let acked = Instant::now();
            lock(&state.ack).record(acked - due);
            if let Some(at) = state.acked_at.get(n) {
                at.store(fault::stamp(state.origin, acked), Ordering::SeqCst);
            }
            state.tick(ACKED, acked);
            state.acked[p].fetch_max(n + 1, Ordering::SeqCst);
            // Look again as soon as the write is acknowledged, whatever
            // the schedule: the moment it may first show.
            for pending in &state.pending {
                if let Some(watch) = lock(pending).get_mut(&p) {
                    watch.next = watch.next.min(acked);
                }
            }
            state.wake();
        }
        Ok(())
    }

    /// Waits until the probes have seen every write or given up on it at
    /// the cap; returns when.
    fn settle(&self) -> Instant {
        let last_due = self.state.due(self.config.writes - 1);
        // A little past the cap, for the lookers to drop the last writes.
        let deadline = last_due.max(Instant::now()) + self.config.cap + Duration::from_millis(100);
        loop {
            let now = Instant::now();
            let all_done = self.state.pending.iter().all(|p| lock(p).is_empty());
            if all_done || now >= deadline {
                return now.max(last_due);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Takes the product of `surface` whose look is most overdue, after
    /// dropping writes past the cap; or says how long until one is due.
    fn claim(&self, surface: Surface) -> std::result::Result<usize, Duration> {
        let state = self.state;
        let mut pending = lock(&state.pending[surface.index()]);
        let now = Instant::now();
        let cap = self.config.cap;
        let mut dropped = 0;
        pending.retain(|_, watch| {
            if !watch.busy {
                let before = watch.writes.len();
                watch
                    .writes
                    .retain(|&n| now.saturating_duration_since(state.due(n)) <= cap);
                dropped += (before - watch.writes.len()) as u64;
            }
            watch.busy || !watch.writes.is_empty()
        });
        if dropped > 0 {
            state.unseen[surface.index()].fetch_add(dropped, Ordering::SeqCst);
        }
        let next = pending
            .iter_mut()
            .filter(|(_, watch)| !watch.busy)
            .min_by_key(|(_, watch)| watch.next);
        match next {
            Some((&p, watch)) if watch.next <= now => {
                watch.busy = true;
                lock(&state.late).record(now - watch.next);
                Ok(p)
            }
            Some((_, watch)) => Err(watch.next - now),
            None => Err(Duration::from_millis(5)),
        }
    }

    /// Looks at `surface` for products with writes it has not shown, each
    /// on its schedule, until stopped.
    fn probe(&self, surface: Surface) -> Result<()> {
        let state = self.state;
        let mut seen_news = 0;
        loop {
            if state.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            let p = match self.claim(surface) {
                Ok(p) => p,
                Err(wait) => {
                    state.sleep(&mut seen_news, wait.min(Duration::from_millis(5)));
                    continue;
                }
            };
            let looked = self.observe(surface, p);
            let mut pending = lock(&state.pending[surface.index()]);
            let watch = pending.get_mut(&p).expect("a claimed watch stays");
            watch.busy = false;
            let (shown, ended) = match looked {
                Ok(looked) => looked,
                Err(error) => {
                    // Failed: counted, and looked at again after a pause.
                    state.tolerate(error, Some(surface))?;
                    watch.next = Instant::now() + fault::RETRY;
                    continue;
                }
            };
            if let Some(shown) = shown {
                while watch.writes.front().is_some_and(|&n| n <= shown) {
                    let n = watch.writes.pop_front().expect("checked");
                    lock(&state.visible[surface.index()])
                        .record(ended.saturating_duration_since(state.due(n)));
                    if let Some(seen) = state.seen_at.get(n) {
                        seen[surface.index()]
                            .store(fault::stamp(state.origin, ended), Ordering::SeqCst);
                    }
                }
            }
            match watch.writes.front() {
                None => {
                    pending.remove(&p);
                }
                Some(&oldest) => {
                    let age = ended.saturating_duration_since(state.due(oldest));
                    watch.next = ended + self.config.look.wait(age);
                }
            }
        }
    }

    /// The oldest write to `p` that `surface` has not shown yet.
    fn oldest_pending(&self, surface: Surface, p: usize) -> Option<usize> {
        lock(&self.state.pending[surface.index()])
            .get(&p)
            .and_then(|watch| watch.writes.iter().min().copied())
    }

    /// Reads random surfaces of products picked with the writer's skew,
    /// until stopped, checking each read for violations.
    fn read(&self, mut rng: Rng) -> Result<()> {
        while !self.state.stop.load(Ordering::SeqCst) {
            let p = self.zipf.sample(&mut rng);
            let surface = Surface::ALL[rng.below(Surface::ALL.len())];
            if let Err(error) = self.observe(surface, p) {
                self.state.tolerate(error, Some(surface))?;
                thread::sleep(fault::RETRY);
            }
        }
        Ok(())
    }

    /// Kills the fault's part at its time, and starts it again after its
    /// outage. Stops waiting if the run ends first.
    fn inject(&self, fault: &Fault) -> Result<()> {
        let state = self.state;
        let at = state.start + fault.at;
        while Instant::now() < at {
            if state.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10).min(at - Instant::now().min(at)));
        }
        *lock(&state.killed) = Some(Instant::now());
        Fault::run(&fault.kill).map_err(Error::Fault)?;
        let until = Instant::now() + fault.outage;
        while Instant::now() < until {
            thread::sleep(Duration::from_millis(10).min(until - Instant::now().min(until)));
        }
        Fault::run(&fault.start).map_err(Error::Fault)?;
        *lock(&state.started) = Some(Instant::now());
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
        state.tick(READS, ended);
        if floor > 0 && shown.is_none_or(|n| n + 1 < floor) {
            state.violations.fetch_add(1, Ordering::SeqCst);
            state.tick(STALE, ended);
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
        match surface {
            Surface::Page | Surface::Listing | Surface::Related => {
                Ok(written(self.target.price(surface, p)?))
            }
            Surface::Search => {
                // From the oldest write no look has seen yet, or the newest
                // acknowledged one if older: the card then tells which
                // write the index holds. Asking for at least the newest
                // acknowledged write instead would find nothing on an index
                // that is always a little behind a product written often,
                // and the older writes it does hold would never count as
                // seen. Holding none of them leaves the product out: stale.
                let pending = self.oldest_pending(surface, p);
                let from = match (pending, floor.checked_sub(1)) {
                    (Some(a), Some(b)) => a.min(b),
                    (a, b) => a.or(b).unwrap_or(0),
                };
                let min = WRITTEN + from as u64;
                Ok(self.target.search(p, min)?.and_then(written))
            }
            Surface::Facets => {
                // The writes in question, as band boundaries, up to the
                // cap: the oldest no look has seen, for the same reason as
                // in search; the newest acknowledged, so that a fresh count
                // is never below it; then the newest of those not yet seen.
                // The band that counts the product says the newest of these
                // the index holds; below them all, or in no band, it holds
                // none: stale.
                let acknowledged = floor.checked_sub(1);
                let mut pending: Vec<usize> = lock(&self.state.pending[surface.index()])
                    .get(&p)
                    .map(|watch| watch.writes.iter().copied().collect())
                    .unwrap_or_default();
                pending.sort_unstable();
                pending.dedup();
                let mut writes: Vec<usize> = pending.first().copied().into_iter().collect();
                writes.extend(acknowledged);
                let room = catalog::MAX_BOUNDARIES.saturating_sub(writes.len());
                let newest: Vec<usize> = pending
                    .iter()
                    .rev()
                    .copied()
                    .filter(|n| !writes.contains(n))
                    .take(room)
                    .collect();
                writes.extend(newest);
                writes.sort_unstable();
                writes.dedup();
                let boundaries: Vec<u64> = if writes.is_empty() {
                    vec![WRITTEN]
                } else {
                    writes.iter().map(|&n| WRITTEN + n as u64).collect()
                };
                // In no band, the index has lost the product's price: as
                // stale as showing an older one.
                match self.target.facet_band(p, &boundaries)? {
                    Band::None | Band::Below => Ok(None),
                    Band::From(min) => Ok(written(min)),
                }
            }
        }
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

/// Checks, before anything is timed, that `target` holds the probe's
/// catalog as loaded: for `sample` products spread over the catalog, all
/// five surfaces show the price it was loaded with. Returns how many
/// products were checked. A target that fails this would make every
/// later number meaningless.
pub fn check_loaded<T: Target>(target: &T, config: &Config, sample: usize) -> Result<usize> {
    check(config)?;
    let sample = sample.clamp(1, config.products);
    let step = config.products / sample;
    for k in 0..sample {
        let p = k * step;
        let loaded = p as u64 + 1;
        let wrong = |surface: Surface, shown: String| {
            Err(Error::Missing(format!(
                "before any write, {} of {} shows {shown}, not the loaded price {loaded}",
                surface.name(),
                product(p)
            )))
        };
        for surface in [Surface::Page, Surface::Listing, Surface::Related] {
            let price = target.price(surface, p)?;
            if price != loaded {
                return wrong(surface, price.to_string());
            }
        }
        match target.search(p, 0)? {
            Some(price) if price == loaded => {}
            other => return wrong(Surface::Search, format!("{other:?}")),
        }
        match target.facet_band(p, &[WRITTEN])? {
            Band::Below => {}
            other => return wrong(Surface::Facets, format!("{other:?}")),
        }
    }
    Ok(sample)
}
