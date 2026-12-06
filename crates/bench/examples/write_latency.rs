//! Where a write's time goes (#71): small writes into an empty storage, so
//! that no flush or compaction runs, then the same while background work
//! runs, for each storage.
//!
//! ```text
//! cargo run --release -p bench --example write_latency
//! ```

use std::time::Instant;

use measure::{Histogram, short};
use storage::{LogStorage, LsmStorage, Storage, WriteBatch};

const WRITES: usize = 2_000;

fn measure<S: Storage>(name: &str, storage: &S) {
    let mut latency = Histogram::default();
    for i in 0..WRITES {
        let mut batch = WriteBatch::new();
        batch.put(format!("price/{:05}", i % 500), "4990").unwrap();
        let start = Instant::now();
        storage.write(batch).unwrap();
        latency.record(start.elapsed());
    }
    println!(
        "{name:<34} p50 {:>8}  p90 {:>8}  p99 {:>8}",
        short(latency.quantile(0.5)),
        short(latency.quantile(0.9)),
        short(latency.quantile(0.99)),
    );
}

/// Writes `mib` MiB of 64 KiB batches first.
fn fill<S: Storage>(storage: &S, mib: usize) {
    for i in 0..mib * 16 {
        let mut batch = WriteBatch::new();
        batch
            .put(format!("filler/{i:06}"), vec![b'f'; 64 * 1024])
            .unwrap();
        storage.write(batch).unwrap();
    }
}

fn main() {
    let base = std::env::temp_dir().join(format!("commerce-db-writes-{}", std::process::id()));
    let big = |dir: &std::path::Path| {
        LsmStorage::open_with(
            &storage::Dir::real(dir),
            storage::LsmOptions {
                memtable_size: 256 << 20,
                ..storage::LsmOptions::default()
            },
        )
        .unwrap()
    };
    for round in 0..2 {
        let dir = base.join(format!("log-{round}"));
        measure("log, empty", &LogStorage::open(&dir).unwrap());
        let dir = base.join(format!("lsm-{round}"));
        measure("lsm, empty", &LsmStorage::open(&dir).unwrap());

        let dir = base.join(format!("log-filled-{round}"));
        let log = LogStorage::open(&dir).unwrap();
        fill(&log, 30);
        measure("log, after 30 MiB", &log);
        let dir = base.join(format!("lsm-filled-{round}"));
        let lsm = LsmStorage::open(&dir).unwrap();
        fill(&lsm, 30);
        lsm.flush().unwrap();
        measure("lsm, after 30 MiB", &lsm);
        let dir = base.join(format!("lsm-big-{round}"));
        let lsm = big(&dir);
        fill(&lsm, 30);
        measure("lsm 256 MiB memtable, after 30 MiB", &lsm);
    }
    let _ = std::fs::remove_dir_all(&base);
}
