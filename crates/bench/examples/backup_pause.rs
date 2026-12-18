//! How long writers wait while a backup runs (#173).
//!
//! A writer thread keeps writing small price updates, for the whole run, to
//! a storage on a real disk that holds `--mib` MiB of data. While it writes,
//! the main thread takes backups, one after another, with a pause between
//! them. Each write is timed, and classified by whether it overlapped a
//! backup. The writes that overlapped a backup are the ones that waited for
//! its locks.
//!
//! ```text
//! cargo run --release -p bench --example backup_pause -- [--mib 64] [--backups 5]
//! ```

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use measure::{Histogram, bytes, short};
use storage::{Dir, LsmStorage, Storage, WriteBatch};

/// How long writers run before the first backup, and between backups.
const PAUSE: Duration = Duration::from_millis(500);

fn arg(name: &str, default: usize) -> usize {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|arg| arg == name)
        .and_then(|at| args.get(at + 1))
        .map_or(default, |value| value.parse().expect("a number"))
}

/// Writes `mib` MiB of 64 KiB values, then flushes, so that the storage holds
/// tables and a few compactions have run.
fn fill(storage: &LsmStorage, mib: usize) {
    for i in 0..mib * 16 {
        let mut batch = WriteBatch::new();
        batch
            .put(format!("filler/{i:06}"), vec![b'f'; 64 * 1024])
            .unwrap();
        storage.write(batch).unwrap();
    }
    storage.flush().unwrap();
}

fn report(label: &str, histogram: &Histogram) {
    println!(
        "{label:<22} n {:>7}  p50 {:>9}  p99 {:>9}  max {:>9}",
        histogram.count(),
        short(histogram.quantile(0.5)),
        short(histogram.quantile(0.99)),
        short(histogram.max()),
    );
}

fn main() {
    let mib = arg("--mib", 64);
    let backups = arg("--backups", 5);
    let base =
        std::env::temp_dir().join(format!("commerce-db-backup-pause-{}", std::process::id()));
    let storage = LsmStorage::open(base.join("db")).unwrap();
    fill(&storage, mib);
    let stats = storage.stats().unwrap();
    println!(
        "data: {mib} MiB written, {} tables in {:?} levels, {} on disk",
        stats.tables.iter().sum::<usize>(),
        stats.tables,
        bytes(stats.table_bytes),
    );

    let stop = AtomicBool::new(false);
    let writes: Mutex<Vec<(Instant, Instant)>> = Mutex::new(Vec::new());
    let mut windows = Vec::new();
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut i = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let mut batch = WriteBatch::new();
                batch.put(format!("price/{:05}", i % 500), "4990").unwrap();
                let start = Instant::now();
                storage.write(batch).unwrap();
                let end = Instant::now();
                writes.lock().unwrap().push((start, end));
                i += 1;
            }
        });
        thread::sleep(PAUSE);
        for n in 0..backups {
            let start = Instant::now();
            storage
                .backup_to(&Dir::real(base.join(format!("backup-{n}"))))
                .unwrap();
            windows.push((start, Instant::now()));
            thread::sleep(PAUSE);
        }
        stop.store(true, Ordering::Relaxed);
    });

    println!("backups: {backups}");
    for (n, (start, end)) in windows.iter().enumerate() {
        println!("  backup {n}: {}", short(*end - *start));
    }
    let overlaps = |(start, end): &(Instant, Instant)| {
        windows.iter().any(|(from, to)| start < to && end > from)
    };
    let mut outside = Histogram::default();
    let mut during = Histogram::default();
    for write in writes.lock().unwrap().iter() {
        let latency = write.1 - write.0;
        if overlaps(write) {
            during.record(latency);
        } else {
            outside.record(latency);
        }
    }
    report("writes outside", &outside);
    report("writes during backup", &during);

    drop(storage);
    let _ = std::fs::remove_dir_all(&base);
}
