use std::sync::atomic::{AtomicU64, Ordering};

use storage::{MemoryStorage, Op};

use super::*;

fn small() -> Config {
    Config {
        products: 30,
        per_category: 7,
        updates: 40,
        reads: 200,
        scans: 50,
        scan_len: 10,
        seed: 3,
        heap: None,
    }
}

#[test]
fn the_recording_holds_the_catalogs_real_keys() {
    let recording = record(&small()).unwrap();
    assert!(!recording.load.is_empty());
    assert_eq!(
        recording.updates.len(),
        40,
        "one batch per storefront write"
    );
    // A rank change deletes one listing key and puts another.
    assert!(
        recording
            .updates
            .iter()
            .any(|batch| batch.ops().iter().any(|op| matches!(op, Op::Delete { .. })))
    );
    // Live data is what replaying every batch leaves.
    let model = MemoryStorage::new();
    for batch in recording.load.iter().chain(&recording.updates) {
        model.write(batch.clone()).unwrap();
    }
    let replayed: Vec<_> = model
        .snapshot()
        .unwrap()
        .scan(&KeyRange::all(), Direction::Forward)
        .collect::<storage::Result<_>>()
        .unwrap();
    assert_eq!(replayed, recording.live);
    assert!(recording.logical_bytes() > recording.live_bytes());
}

#[test]
fn the_same_seed_records_the_same_batches() {
    // The catalog collects a write's operations in a hash map, so their
    // order inside a batch varies from run to run; each batch is the same
    // set of operations on distinct keys, which is what the storage sees.
    let sets = |recording: &Recording| -> Vec<Vec<Op>> {
        let mut batches: Vec<Vec<Op>> = Vec::new();
        for batch in recording.load.iter().chain(&recording.updates) {
            let mut ops = batch.ops().to_vec();
            ops.sort_by(|a, b| a.key().cmp(b.key()));
            batches.push(ops);
        }
        batches
    };
    let (a, b) = (record(&small()).unwrap(), record(&small()).unwrap());
    assert_eq!(sets(&a), sets(&b));
    assert_eq!(a.live, b.live);
}

#[test]
fn a_run_measures_every_part() {
    static HEAP: AtomicU64 = AtomicU64::new(0);
    let config = Config {
        heap: Some(|| HEAP.fetch_add(1000, Ordering::SeqCst)),
        ..small()
    };
    let recording = record(&config).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let report = run::<LogStorage>(&recording, dir.path(), &config).unwrap();

    assert_eq!(report.load.count(), recording.load.len() as u64);
    assert_eq!(report.write.count(), 40);
    assert_eq!(report.get.count(), 200);
    assert_eq!(report.get_missing.count(), 200);
    assert_eq!(report.scan_forward.count(), 50);
    assert_eq!(report.scan_reverse.count(), 50);
    assert_eq!(report.open_heap, Some(1000));
    assert!(report.disk_written >= report.live_bytes);
    assert!(report.write_amplification() >= 1.0);
    let text = report.to_string();
    assert!(text.contains("log (v0)") && text.contains("p99"), "{text}");
    let json = report.to_json();
    assert!(json.starts_with('{') && json.ends_with('}') && json.contains("\"write\":{"));
}

#[test]
fn a_directory_in_use_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("something"), b"x").unwrap();
    let recording = record(&small()).unwrap();
    assert!(matches!(
        run::<LogStorage>(&recording, dir.path(), &small()),
        Err(Error::Config(_))
    ));
}

/// A storage that drops every other write: the benchmark must refuse to
/// report numbers for it.
#[derive(Default)]
struct Lossy {
    inner: MemoryStorage,
    writes: AtomicU64,
}

impl Storage for Lossy {
    type Snapshot = storage::MemorySnapshot;

    fn write(&self, batch: storage::WriteBatch) -> storage::Result<storage::SeqNo> {
        if self.writes.fetch_add(1, Ordering::SeqCst) % 2 == 1 {
            return self.inner.snapshot().map(|s| s.seq());
        }
        self.inner.write(batch)
    }

    fn snapshot(&self) -> storage::Result<Self::Snapshot> {
        self.inner.snapshot()
    }
}

impl Subject for Lossy {
    const NAME: &'static str = "lossy";

    fn open(_: &Path) -> storage::Result<Lossy> {
        Ok(Lossy::default())
    }

    fn compact(&self) -> storage::Result<()> {
        Ok(())
    }
}

#[test]
fn a_wrong_storage_gets_no_report() {
    let recording = record(&small()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        run::<Lossy>(&recording, dir.path(), &small()),
        Err(Error::Wrong(_))
    ));
}

#[test]
fn the_lsm_runs_through_the_same_harness() {
    let config = small();
    let recording = record(&config).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let report = run::<LsmStorage>(&recording, dir.path(), &config).unwrap();
    assert_eq!(report.get.count(), 200);
    assert_eq!(report.scan_reverse.count(), 50);
    assert!(report.disk_written >= report.live_bytes);
    let (import, resync, chunks) = report.import;
    assert!(chunks > 0 && import > std::time::Duration::ZERO && resync > std::time::Duration::ZERO);
    assert!(report.to_string().contains("an unchanged re-sync"));
}

#[test]
fn the_lsm_counts_what_it_writes() {
    let config = small();
    let recording = record(&config).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let report = run::<LsmStorage>(&recording, dir.path(), &config).unwrap();
    let written = report.written.expect("the LSM counts its bytes");
    // At least the log: every batch, framed.
    assert!(written >= report.logical_bytes);
    assert!(report.to_string().contains("counted by the storage"));
}
