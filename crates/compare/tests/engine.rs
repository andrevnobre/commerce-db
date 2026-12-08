//! The probe across a network: this engine's server on a free port, loaded
//! from the probe's catalog file through Import, and probed over gRPC.

use std::time::Duration;

use compare::engine::{self, Grpc, Server};
use probe::{Config, Look};
use storage::MemoryStorage;

const ADMIN: &str = "compare-test-admin-token-0123456789";

/// A server in memory on a free port, run by a runtime of its own on a
/// thread of its own: the target blocks on its own runtime, which cannot
/// run inside another.
fn serve() -> String {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let (listener, addr) = server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
            let service = server::Service::new(shapes::Engine::new(catalog::Catalog::new(
                MemoryStorage::new(),
            )));
            service.bootstrap(Some(ADMIN)).unwrap();
            sender.send(format!("http://{addr}")).unwrap();
            service.serve(listener).await.unwrap();
        });
    });
    receiver.recv().unwrap()
}

fn small() -> Config {
    Config {
        products: 120,
        per_category: 12,
        writes: 200,
        rate: 400.0,
        readers: 2,
        cap: Duration::from_secs(10),
        look: Look::NETWORK,
        lookers: 2,
        ..Config::default()
    }
}

#[test]
fn the_engine_over_grpc_shows_every_write_and_no_stale_read() {
    let config = small();
    let server = Server {
        endpoint: serve(),
        token: ADMIN.into(),
        tenant: "probe".into(),
    };
    let lines = compare::catalog::probe_catalog(&config).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let loaded = runtime.block_on(engine::load(&server, &lines)).unwrap();
    drop(runtime);
    assert_eq!(loaded.products, 120);

    let target = Grpc::connect(&server, &config).unwrap();
    assert_eq!(probe::check_loaded(&target, &config, 30).unwrap(), 30);
    let report = probe::measure_on(&target, &config).unwrap();
    assert_eq!(report.violations, 0, "{report}");
    assert_eq!(report.unseen, [0; 5], "{report}");
    for visible in &report.visible {
        assert_eq!(visible.count(), 200, "{report}");
    }
    assert!(report.engine.is_none());
    assert!(report.to_string().contains("over gRPC"), "{report}");

    // The same tenant, now written to, no longer passes the check.
    let error = probe::check_loaded(&target, &config, 120).unwrap_err();
    assert!(
        error.to_string().contains("not the loaded price"),
        "{error}"
    );
}
