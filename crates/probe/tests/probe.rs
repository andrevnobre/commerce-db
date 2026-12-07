//! The probe as a test: writes and reads interleaved on many threads, and
//! not one read after an acknowledgement shows an older value.

use std::time::Duration;

use probe::{Config, Report, run};
use shapes::Budget;
use storage::{LsmStorage, MemoryStorage};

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
        settle: Duration::from_secs(10),
        import: 0,
        import_chunk: 100,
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
    assert!(report.engine.closures >= report.config.writes as u64);
}

#[test]
fn no_read_after_an_ack_is_stale_in_memory() {
    let report = run(MemoryStorage::new(), &small()).unwrap();
    assert_clean(&report);
    assert!(report.engine.hits > 0, "{report}");
}

#[test]
fn no_read_after_an_ack_is_stale_with_a_tiny_budget() {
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
    assert!(report.engine.evicted > 0, "{report}");
}

#[test]
fn no_read_after_an_ack_is_stale_on_disk() {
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
    assert!(json.starts_with("{\"config\":{\"products\":60,"), "{json}");
    assert!(json.contains("\"violations\":0,"), "{json}");
    assert!(json.contains("\"page\":{\"count\":20,"), "{json}");
    assert_eq!(json.matches('{').count(), json.matches('}').count());
}

#[test]
fn a_configuration_that_cannot_run_is_refused() {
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
