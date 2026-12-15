//! The probe as a test: writes and reads interleaved on many threads, and
//! not one read after an acknowledgement shows an older value.

use std::time::Duration;

use probe::{Config, Report, run};
use shapes::Budget;
use storage::{LsmStorage, MemoryStorage};

/// The probe measures wall-clock latency, and its writers fall behind
/// their schedule when another test loads the machine: the lag reads as
/// stale data. So the tests of this file take turns, one at a time.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn small() -> Config {
    Config {
        products: 60,
        per_category: 6,
        writes: 400,
        rate: 2_000.0,
        readers: 3,
        skew: 1.0,
        seed: 7,
        budget: Budget::default(),
        cap: Duration::from_secs(10),
        import: 0,
        import_chunk: 100,
        ..Config::default()
    }
}

/// Every write was acknowledged and seen on every surface, and no read
/// after an acknowledgement was stale.
fn assert_clean(report: &Report) {
    assert_eq!(report.violations, 0, "{report}");
    assert_eq!(report.unseen, [0; 5], "{report}");
    assert_eq!(report.ack.count(), report.config.writes as u64);
    for visible in &report.visible {
        assert_eq!(visible.count(), report.config.writes as u64, "{report}");
    }
    assert!(report.reads > 0);
    assert!(report.engine.unwrap().closures >= report.config.writes as u64);
}

#[test]
fn no_read_after_an_ack_is_stale_in_memory() {
    let _turn = turn();
    let report = run(MemoryStorage::new(), &small()).unwrap();
    assert_clean(&report);
    assert!(report.engine.unwrap().hits > 0, "{report}");
}

#[test]
fn no_read_after_an_ack_is_stale_with_a_tiny_budget() {
    let _turn = turn();
    let config = Config {
        budget: Budget {
            answers_per_tenant: 3,
            ..Budget::default()
        },
        skew: 0.0,
        ..small()
    };
    let report = run(MemoryStorage::new(), &config).unwrap();
    assert_clean(&report);
    assert!(report.engine.unwrap().evicted > 0, "{report}");
}

#[test]
fn no_read_after_an_ack_is_stale_on_disk() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        writes: 60,
        rate: 100.0,
        ..small()
    };
    let report = run(LsmStorage::open(dir.path()).unwrap(), &config).unwrap();
    assert_clean(&report);
}

#[test]
fn no_read_after_an_ack_is_stale_during_an_import() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        writes: 100,
        rate: 100.0,
        import: 2_000,
        ..small()
    };
    let report = run(LsmStorage::open(dir.path()).unwrap(), &config).unwrap();
    assert_clean(&report);
    let (products, chunks, _) = report.import.expect("an import ran");
    assert_eq!(products, 2_000);
    assert!(chunks >= 20);
    assert!(report.to_string().contains("an import of 2000 products"));
}

#[test]
fn the_report_reads_as_text_and_as_json() {
    let _turn = turn();
    let config = Config {
        writes: 20,
        readers: 1,
        ..small()
    };
    let report = run(MemoryStorage::new(), &config).unwrap();
    let text = report.to_string();
    for line in [
        "ack",
        "→ page",
        "→ listing",
        "→ related",
        "stale reads after an ack 0",
    ] {
        assert!(text.contains(line), "{text}");
    }
    let json = report.to_json();
    assert!(
        json.starts_with("{\"target\":\"this engine, in process\",\"config\":{\"products\":60,"),
        "{json}"
    );
    assert!(json.contains("\"violations\":0,"), "{json}");
    assert!(json.contains("\"page\":{\"count\":20,"), "{json}");
    assert_eq!(json.matches('{').count(), json.matches('}').count());
}

#[test]
fn a_configuration_that_cannot_run_is_refused() {
    let _turn = turn();
    for config in [
        Config {
            per_category: 101,
            ..small()
        },
        Config {
            products: 1,
            ..small()
        },
        Config {
            rate: 0.0,
            ..small()
        },
    ] {
        assert!(matches!(
            run(MemoryStorage::new(), &config),
            Err(probe::Error::Config(_))
        ));
    }
}

/// The neighbours benchmark at a tiny size: the small tenants do the same in
/// both runs, every write is seen, nothing is stale, and the big tenant
/// only runs beside.
#[test]
fn neighbours_run_alone_and_beside_with_no_stale_read() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let mut config = probe::Neighbours {
        tenants: 6,
        probed: 3,
        seconds: 0.5,
        ..probe::Neighbours::default()
    };
    config.small.products = 12;
    config.small.per_category = 4;
    config.small.rate = 100.0;
    config.big.products = 200;
    config.big.import = 300;
    config.big.readers = 2;
    let report = probe::run_neighbours(
        &dir.path().join("alone"),
        &dir.path().join("beside"),
        &config,
        None,
    )
    .unwrap();
    assert_eq!(report.violations(), 0, "{report}");
    for side in [&report.alone, &report.beside] {
        assert_eq!(side.small.unseen, [0; 5], "{report}");
        assert_eq!(side.small.ack.count(), 150, "3 tenants × 50 writes");
        assert!(side.heap_per_tenant.is_none());
    }
    assert!(report.alone.big.is_none());
    let big = report
        .beside
        .big
        .as_ref()
        .expect("the big tenant ran beside");
    assert_eq!(big.import.map(|(products, _, _)| products), Some(300));
    assert!(report.to_string().contains("p99 ×"));
    assert!(report.to_json().starts_with("{\"tenants\":6,"));

    config.probed = 7;
    assert!(
        probe::run_neighbours(&dir.path().join("a"), &dir.path().join("b"), &config, None).is_err()
    );
}

#[test]
fn no_read_after_an_ack_is_stale_on_the_network_schedule() {
    let _turn = turn();
    let config = Config {
        look: probe::Look::NETWORK,
        lookers: 3,
        ..small()
    };
    let report = run(MemoryStorage::new(), &config).unwrap();
    assert_clean(&report);
    assert!(report.late.count() > 0, "{report}");
}

#[test]
fn the_look_waits_for_the_longer_of_its_floor_and_its_share() {
    let _turn = turn();
    let look = probe::Look::NETWORK;
    assert_eq!(
        look.wait(Duration::from_millis(20)),
        Duration::from_millis(5)
    );
    assert_eq!(
        look.wait(Duration::from_secs(1)),
        Duration::from_millis(100)
    );
    assert_eq!(look.wait(Duration::from_secs(60)), Duration::from_secs(6));
}

#[test]
fn a_loaded_catalog_passes_the_check_and_a_changed_one_does_not() {
    let _turn = turn();
    let config = small();
    let engine = shapes::Engine::new(catalog::Catalog::new(MemoryStorage::new()));
    let tenant = engine.catalog().create_tenant("t").unwrap();
    let (schema, ops) = probe::catalog_ops(&config);
    for (n, ops) in std::iter::once(&schema[..])
        .chain(ops.chunks(64))
        .enumerate()
    {
        let request = catalog::Request {
            idempotency_key: format!("load-{n}"),
            ops: ops.to_vec(),
        };
        engine.apply(tenant, &request).unwrap();
    }
    let target = probe::InProcess::new(&engine, tenant, config.per_category, config.products);
    assert_eq!(probe::check_loaded(&target, &config, 10).unwrap(), 10);

    probe::Target::set_price(&target, 0, 6, 999).unwrap();
    let error = probe::check_loaded(&target, &config, 10).unwrap_err();
    assert!(error.to_string().contains("shows 999"), "{error}");
}

/// A target that caches product pages for a while, as a cache with a TTL
/// in front of a database would.
struct Cached<'a, T> {
    inner: T,
    ttl: Duration,
    pages: std::sync::Mutex<std::collections::HashMap<usize, (std::time::Instant, u64)>>,
    _engine: std::marker::PhantomData<&'a ()>,
}

impl<T: probe::Target> probe::Target for Cached<'_, T> {
    fn name(&self) -> String {
        format!("{} behind a page cache", self.inner.name())
    }
    fn set_price(&self, write: usize, p: usize, price: u64) -> probe::Result<()> {
        self.inner.set_price(write, p, price)
    }
    fn price(&self, surface: probe::Surface, p: usize) -> probe::Result<u64> {
        if surface != probe::Surface::Page {
            return self.inner.price(surface, p);
        }
        let now = std::time::Instant::now();
        if let Some(&(at, price)) = self.pages.lock().unwrap().get(&p)
            && now - at < self.ttl
        {
            return Ok(price);
        }
        let price = self.inner.price(surface, p)?;
        self.pages.lock().unwrap().insert(p, (now, price));
        Ok(price)
    }
    fn search(&self, p: usize, min: u64) -> probe::Result<Option<u64>> {
        self.inner.search(p, min)
    }
    fn facet_band(&self, p: usize, boundaries: &[u64]) -> probe::Result<probe::Band> {
        self.inner.facet_band(p, boundaries)
    }
}

#[test]
fn a_cache_with_a_ttl_shows_as_stale_reads_and_late_pages() {
    let _turn = turn();
    let config = Config {
        look: probe::Look::NETWORK,
        writes: 200,
        rate: 400.0,
        ..small()
    };
    let engine = shapes::Engine::new(catalog::Catalog::new(MemoryStorage::new()));
    let tenant = engine.catalog().create_tenant("t").unwrap();
    let (schema, ops) = probe::catalog_ops(&config);
    for (n, ops) in std::iter::once(&schema[..])
        .chain(ops.chunks(64))
        .enumerate()
    {
        let request = catalog::Request {
            idempotency_key: format!("load-{n}"),
            ops: ops.to_vec(),
        };
        engine.apply(tenant, &request).unwrap();
    }
    let target = Cached {
        inner: probe::InProcess::new(&engine, tenant, config.per_category, config.products),
        ttl: Duration::from_millis(50),
        pages: Default::default(),
        _engine: std::marker::PhantomData,
    };
    let report = probe::measure_on(&target, &config).unwrap();
    assert!(report.violations > 0, "{report}");
    let page = &report.visible[0];
    let listing = &report.visible[1];
    assert_eq!(page.count(), 200, "{report}");
    assert!(page.quantile(0.9) > Duration::from_millis(10), "{report}");
    assert!(listing.quantile(0.9) < page.quantile(0.9), "{report}");
}

/// A target whose search and facet counts show every price as it was
/// `lag` ago, as a search index fed by a pipeline does; its pages are
/// fresh.
struct Lagging {
    lag: Duration,
    /// Per product: every price it had, and since when.
    prices: std::sync::Mutex<Vec<Vec<(std::time::Instant, u64)>>>,
}

impl Lagging {
    fn new(products: usize, lag: Duration) -> Lagging {
        let start = std::time::Instant::now() - Duration::from_secs(3600);
        Lagging {
            lag,
            prices: std::sync::Mutex::new(
                (0..products).map(|p| vec![(start, p as u64 + 1)]).collect(),
            ),
        }
    }

    fn price(&self, p: usize, lag: Duration) -> u64 {
        let at = std::time::Instant::now() - lag;
        let prices = self.prices.lock().unwrap();
        prices[p]
            .iter()
            .rev()
            .find(|(since, _)| *since <= at)
            .map_or(prices[p][0].1, |(_, price)| *price)
    }
}

impl probe::Target for Lagging {
    fn name(&self) -> String {
        "an index behind by a fixed lag".into()
    }
    fn set_price(&self, _write: usize, p: usize, price: u64) -> probe::Result<()> {
        self.prices.lock().unwrap()[p].push((std::time::Instant::now(), price));
        Ok(())
    }
    fn price(&self, _surface: probe::Surface, p: usize) -> probe::Result<u64> {
        Ok(self.price(p, Duration::ZERO))
    }
    fn search(&self, p: usize, min: u64) -> probe::Result<Option<u64>> {
        let price = self.price(p, self.lag);
        Ok((price >= min).then_some(price))
    }
    fn facet_band(&self, p: usize, boundaries: &[u64]) -> probe::Result<probe::Band> {
        let price = self.price(p, self.lag);
        Ok(match boundaries.iter().rev().find(|&&b| b <= price) {
            Some(&b) => probe::Band::From(b),
            None => probe::Band::Below,
        })
    }
}

/// A product written more often than its index catches up is still seen
/// on search and facets as soon as the index holds each write, not only
/// once the writes to it stop.
#[test]
fn an_index_always_behind_a_hot_product_shows_each_write_after_its_lag() {
    let _turn = turn();
    let config = Config {
        products: 10,
        per_category: 5,
        writes: 600,
        rate: 1_000.0,
        readers: 1,
        skew: 2.0,
        look: probe::Look::NETWORK,
        lookers: 2,
        ..small()
    };
    let target = Lagging::new(config.products, Duration::from_millis(20));
    let report = probe::measure_on(&target, &config).unwrap();
    assert_eq!(report.unseen, [0; 5], "{report}");
    for surface in [3, 4] {
        let visible = &report.visible[surface];
        assert!(
            visible.quantile(0.5) >= Duration::from_millis(20),
            "{report}"
        );
        assert!(
            visible.quantile(0.99) < Duration::from_millis(200),
            "{report}"
        );
    }
    assert!(report.violations > 0, "{report}");
}

#[test]
fn no_read_after_an_ack_is_stale_with_writers_at_once() {
    let _turn = turn();
    let config = Config {
        writers: 4,
        ..small()
    };
    let report = run(MemoryStorage::new(), &config).unwrap();
    assert_clean(&report);
    assert!(report.to_string().contains("4 writers"), "{report}");
}

/// A target fresh on every surface, until a file appears: then, `down`,
/// every call fails, as a process killed would; or, not `down`, search and
/// facets keep showing prices as they were, as an index whose feed
/// stopped. The fault's commands create and remove the file.
struct Breakable {
    inner: Lagging,
    flag: std::path::PathBuf,
    down: bool,
    /// When the file was first noticed, while it stays.
    since: std::sync::Mutex<Option<std::time::Instant>>,
}

impl Breakable {
    fn new(products: usize, flag: std::path::PathBuf, down: bool) -> Breakable {
        Breakable {
            inner: Lagging::new(products, Duration::ZERO),
            flag,
            down,
            since: std::sync::Mutex::new(None),
        }
    }

    /// Fails if down; otherwise how far behind the index is.
    fn state(&self) -> probe::Result<Duration> {
        let mut since = self.since.lock().unwrap();
        if !self.flag.exists() {
            *since = None;
            return Ok(Duration::ZERO);
        }
        if self.down {
            return Err(probe::Error::Target("connection refused".into()));
        }
        let at = *since.get_or_insert_with(std::time::Instant::now);
        Ok(at.elapsed())
    }
}

impl probe::Target for Breakable {
    fn name(&self) -> String {
        "a target that breaks".into()
    }
    fn set_price(&self, write: usize, p: usize, price: u64) -> probe::Result<()> {
        self.state()?;
        self.inner.set_price(write, p, price)
    }
    fn price(&self, _surface: probe::Surface, p: usize) -> probe::Result<u64> {
        self.state()?;
        Ok(self.inner.price(p, Duration::ZERO))
    }
    fn search(&self, p: usize, min: u64) -> probe::Result<Option<u64>> {
        let lag = self.state()?;
        let price = self.inner.price(p, lag);
        Ok((price >= min).then_some(price))
    }
    fn facet_band(&self, p: usize, boundaries: &[u64]) -> probe::Result<probe::Band> {
        let lag = self.state()?;
        let price = self.inner.price(p, lag);
        Ok(match boundaries.iter().rev().find(|&&b| b <= price) {
            Some(&b) => probe::Band::From(b),
            None => probe::Band::Below,
        })
    }
}

fn breaking(flag: &std::path::Path, outage: Duration) -> Config {
    Config {
        products: 50,
        per_category: 5,
        writes: 200,
        rate: 200.0,
        readers: 1,
        look: probe::Look::NETWORK,
        lookers: 2,
        fault: Some(probe::Fault {
            at: Duration::from_millis(200),
            outage,
            kill: format!("touch {}", flag.display()),
            start: format!("rm {}", flag.display()),
        }),
        ..small()
    }
}

#[test]
fn a_target_down_for_a_while_shows_failed_calls_and_recovers() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("down");
    let config = breaking(&flag, Duration::from_millis(150));
    let target = Breakable::new(config.products, flag, true);
    let report = probe::measure_on(&target, &config).unwrap();
    let fault = report.fault.as_ref().expect("a fault report");
    // Down, never wrong: calls failed, no read was stale, nothing lost.
    assert!(fault.failed_writes > 0, "{report}");
    assert!(fault.failed_reads.iter().sum::<u64>() > 0, "{report}");
    assert_eq!(report.violations, 0, "{report}");
    assert_eq!(report.unseen, [0; 5], "{report}");
    // The writes due during the outage waited for it.
    assert!(fault.writes > 0, "{report}");
    assert!(fault.ack.max() >= Duration::from_millis(100), "{report}");
    let recovered = fault.recovered.expect("recovered");
    assert!(recovered >= Duration::from_millis(150), "{report}");
    let json = report.to_json();
    assert!(json.contains("\"fault\":{\"kill\":"), "{json}");
    assert!(report.to_string().contains("recovered"), "{report}");
}

#[test]
fn an_index_whose_feed_stops_is_stale_not_down() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("stopped");
    let config = breaking(&flag, Duration::from_millis(200));
    let target = Breakable::new(config.products, flag, false);
    let report = probe::measure_on(&target, &config).unwrap();
    let fault = report.fault.as_ref().expect("a fault report");
    // Up, but wrong: no call failed, search and facets were stale.
    assert_eq!(fault.failed_writes, 0, "{report}");
    assert_eq!(fault.failed_reads, [0; 5], "{report}");
    assert!(fault.stale > 0, "{report}");
    assert_eq!(report.unseen, [0; 5], "{report}");
    // The first write due after the stop showed on search only once the
    // feed started again, 200 ms after it stopped.
    let recovered = fault.recovered.expect("recovered");
    assert!(recovered >= Duration::from_millis(150), "{report}");
}

#[test]
fn without_a_fault_a_failed_call_ends_the_run() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("down");
    std::fs::write(&flag, "").unwrap();
    let config = Config {
        fault: None,
        ..breaking(&flag, Duration::ZERO)
    };
    let target = Breakable::new(config.products, flag, true);
    let error = probe::measure_on(&target, &config).unwrap_err();
    assert!(error.to_string().contains("connection refused"), "{error}");
}
