//! A write burst bigger than compaction can absorb (#69).
//!
//! The storage starts with a compacted set of "hot" keys, which a reader
//! reads the whole time: point reads and short scans, as a storefront
//! would. Meanwhile writers send large batches of random keys as fast as
//! the storage takes them, as a bulk re-sync would. Every second the
//! example prints what was written, how many level 0 tables and frozen
//! memtables there are, and the reader's latency that second.
//!
//! The burst rewrites the hot keys themselves, as a re-sync of the same
//! catalog does: every level 0 table then overlaps what the reader reads.
//!
//! ```text
//! cargo run --release -p bench --example burst [-- SECONDS [WRITERS [HOT_KEYS [BULK]]]]
//! ```
//!
//! Beside the burst, a storefront writer sends a one-key typed write every
//! 20 ms, at normal priority, and its latency is reported too.
//!
//! `HOT_KEYS` defaults to 400,000, about 100 MiB: enough that merging
//! level 0 into level 1 takes longer than the burst takes to refill it.
//! `BULK` is `bulk` to send the burst at bulk priority, `normal` (the
//! default) otherwise.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use measure::{Histogram, Rng, short};
use storage::{
    Bytes, Direction, KeyRange, LsmStorage, Priority, Snapshot as _, Storage, WriteBatch,
};

/// A burst batch: this many keys of `VALUE` bytes, about 512 KiB.
const BATCH_KEYS: usize = 2_048;
const VALUE: usize = 240;

fn hot(i: usize) -> Bytes {
    Bytes::from(format!("hot/{i:06}"))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().and_then(|a| a.parse().ok()).unwrap_or(20);
    let writers: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(4);
    let hot_keys: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(400_000);
    let priority = match args.next().as_deref() {
        Some("bulk") => Priority::Bulk,
        _ => Priority::Normal,
    };
    let dir = std::env::temp_dir().join(format!("commerce-db-burst-{}", std::process::id()));
    let storage = Arc::new(LsmStorage::open(&dir).expect("open"));

    for chunk in (0..hot_keys).collect::<Vec<_>>().chunks(5_000) {
        let mut batch = WriteBatch::new();
        for &i in chunk {
            batch.put(hot(i), "x".repeat(100)).unwrap();
        }
        storage.write(batch).unwrap();
    }
    storage.compact().unwrap();

    println!(
        "lsm burst: {writers} writers of {} KiB batches at {priority:?} priority, {seconds}s; \
         a reader of {hot_keys} hot keys",
        BATCH_KEYS * (VALUE + 20) / 1024
    );
    println!(
        "{:>4} {:>9} {:>5} {:>6} {:>10} {:>10} {:>10} {:>8} {:>11}",
        "s", "MiB/s", "L0", "frozen", "read p50", "p99", "max", "held", "typed p99"
    );

    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU64::new(0));
    let reads = Arc::new(Mutex::new(Histogram::default()));
    let typed = Arc::new(Mutex::new(Histogram::default()));
    let mut threads = Vec::new();
    for w in 0..writers {
        let (storage, stop, written) = (storage.clone(), stop.clone(), written.clone());
        threads.push(std::thread::spawn(move || {
            let mut rng = Rng::new(69 + w as u64);
            let hot_keys = hot_keys;
            let value = Bytes::from(vec![b'v'; VALUE]);
            while !stop.load(Ordering::Relaxed) {
                let mut batch = WriteBatch::new();
                for _ in 0..BATCH_KEYS {
                    batch.put(hot(rng.below(hot_keys)), value.clone()).unwrap();
                }
                storage.write_with(batch, priority).unwrap();
                written.fetch_add((BATCH_KEYS * (VALUE + 10)) as u64, Ordering::Relaxed);
            }
        }));
    }
    {
        let (storage, stop, typed) = (storage.clone(), stop.clone(), typed.clone());
        threads.push(std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                let start = Instant::now();
                storage
                    .put(format!("price/{}", n % 1000), n.to_string())
                    .unwrap();
                typed.lock().unwrap().record(start.elapsed());
                std::thread::sleep(Duration::from_millis(20));
            }
        }));
    }
    {
        let (storage, stop, reads) = (storage.clone(), stop.clone(), reads.clone());
        threads.push(std::thread::spawn(move || {
            let mut rng = Rng::new(7);
            let hot_keys = hot_keys;
            while !stop.load(Ordering::Relaxed) {
                let i = rng.below(hot_keys);
                let start = Instant::now();
                let snapshot = storage.snapshot().unwrap();
                if rng.below(4) == 0 {
                    let range = KeyRange::between(hot(i), hot(i + 20));
                    let found = snapshot.scan(&range, Direction::Forward).count();
                    assert!(found > 0);
                } else {
                    assert!(snapshot.get(&hot(i)).unwrap().is_some());
                }
                reads.lock().unwrap().record(start.elapsed());
            }
        }));
    }

    let started = Instant::now();
    let mut last = 0;
    let mut held = Duration::ZERO;
    for second in 1..=seconds {
        std::thread::sleep(Duration::from_secs(second).saturating_sub(started.elapsed()));
        let now = written.load(Ordering::Relaxed);
        let window = std::mem::take(&mut *reads.lock().unwrap());
        let typed_window = std::mem::take(&mut *typed.lock().unwrap());
        let stats = storage.stats().unwrap();
        println!(
            "{second:>4} {:>9.1} {:>5} {:>6} {:>10} {:>10} {:>10} {:>8} {:>11}",
            (now - last) as f64 / (1024.0 * 1024.0),
            stats.tables[0],
            stats.memtables - 1,
            short(window.quantile(0.5)),
            short(window.quantile(0.99)),
            short(window.max()),
            short(stats.stalls.held.saturating_sub(held)),
            short(typed_window.quantile(0.99)),
        );
        held = stats.stalls.held;
        last = now;
    }
    stop.store(true, Ordering::Relaxed);
    for thread in threads {
        thread.join().unwrap();
    }
    drop(storage);
    let _ = std::fs::remove_dir_all(&dir);
}
