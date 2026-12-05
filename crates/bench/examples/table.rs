//! Writes the benchmark catalog's live data into one table and measures
//! it: size, memory held open, point reads, missing-key reads and scans,
//! for a few block sizes.
//!
//! ```text
//! cargo run --release -p bench --example table [-- PRODUCTS]
//! ```

use std::sync::Arc;
use std::time::Instant;

use bench::{Config, record};
use measure::{Histogram, Rng, bytes, short};
use storage::SeqNo;
use storage::table::{Kind, Table, TableOptions, TableWriter};
use storage::vfs::{FileSystem, RealFs};

fn main() {
    let products = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(10_000);
    let recording = record(&Config {
        products,
        ..Config::default()
    })
    .expect("recording");
    let live = &recording.live;
    let dir = std::env::temp_dir().join(format!("commerce-db-table-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    println!(
        "{} live keys, {} of keys and values",
        live.len(),
        bytes(recording.live_bytes())
    );
    for block_size in [1024, 4096, 16_384] {
        let options = TableOptions {
            block_size,
            ..TableOptions::default()
        };
        let path = dir.join(format!("{block_size}.tbl"));
        let file = RealFs.create(&path).unwrap();
        let start = Instant::now();
        let mut writer = TableWriter::new(file, options);
        for (key, value) in live {
            writer.add(key, SeqNo::new(1), Kind::Put, value).unwrap();
        }
        let info = writer.finish().unwrap();
        let written = start.elapsed();
        let table = Table::open(Arc::clone(&RealFs.open(&path).unwrap())).unwrap();

        let mut rng = Rng::new(7);
        let (mut get, mut missing, mut scan) = (
            Histogram::default(),
            Histogram::default(),
            Histogram::default(),
        );
        for _ in 0..20_000 {
            let (key, value) = &live[rng.below(live.len())];
            let start = Instant::now();
            let found = table.get(key, SeqNo::new(1)).unwrap();
            get.record(start.elapsed());
            assert_eq!(found.map(|entry| entry.value).as_ref(), Some(value));

            let absent = [key.as_ref(), &[0xFF]].concat();
            let start = Instant::now();
            assert!(table.get(&absent, SeqNo::new(1)).unwrap().is_none());
            missing.record(start.elapsed());
        }
        for _ in 0..2_000 {
            let (key, _) = &live[rng.below(live.len())];
            let start = Instant::now();
            let mut cursor = table.cursor();
            cursor.seek(key, SeqNo::new(1)).unwrap();
            for _ in 0..50 {
                if cursor.entry().is_none() {
                    break;
                }
                cursor.move_next().unwrap();
            }
            scan.record(start.elapsed());
        }
        println!(
            "block {:>6}: file {} ({} blocks), written in {}, open holds {}; \
             get p50 {} p99 {}, missing p50 {} p99 {}, scan 50 p50 {} p99 {}",
            bytes(block_size as u64),
            bytes(info.len),
            table.blocks(),
            short(written),
            bytes(table.memory() as u64),
            short(get.quantile(0.5)),
            short(get.quantile(0.99)),
            short(missing.quantile(0.5)),
            short(missing.quantile(0.99)),
            short(scan.quantile(0.5)),
            short(scan.quantile(0.99)),
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
