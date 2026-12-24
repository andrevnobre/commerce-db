//! Integration tests against a real AWS S3 bucket.
//!
//! They run only when `COMMERCE_DB_S3_TEST_URL` is set to `s3://BUCKET`, with
//! the standard AWS environment variables for the credentials and the region.
//! Without it they are skipped, so a checkout without the bucket still passes.
//!
//! Each test writes under its own prefix, `tests/<run>/`, which the bucket's
//! lifecycle rule expires after seven days. The tests delete what they wrote
//! when they finish, but a failed run can leave objects until that rule
//! removes them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::TryStreamExt;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt};
use offsite::Remote;
use storage::{Dir, LsmOptions, LsmStorage, Storage, WriteBatch};
use tempfile::TempDir;

/// The bucket URL, or `None` when the tests are not configured.
fn bucket() -> Option<String> {
    std::env::var("COMMERCE_DB_S3_TEST_URL").ok()
}

/// A prefix no other run uses: the time and the process id.
fn run_prefix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("tests/{nanos}-{}", std::process::id())
}

/// The store of the bucket, for deleting what a test wrote.
fn store(bucket: &str) -> Box<dyn ObjectStore> {
    let name = bucket
        .trim_start_matches("s3://")
        .split('/')
        .next()
        .unwrap();
    Box::new(
        object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(name)
            .build()
            .unwrap(),
    )
}

/// Deletes every object under `prefix` in the bucket of `url`.
fn clean(url: &str, prefix: &str) {
    let store = store(url);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let path = ObjectPath::from(prefix);
        let keys: Vec<ObjectPath> = store
            .list(Some(&path))
            .map_ok(|meta| meta.location)
            .try_collect()
            .await
            .unwrap();
        for key in keys {
            store.delete(&key).await.unwrap();
        }
    });
}

fn options() -> LsmOptions {
    LsmOptions {
        memtable_size: 2048,
        l0_trigger: 2,
        background: false,
        ..LsmOptions::default()
    }
}

fn write(storage: &LsmStorage, from: usize, to: usize) {
    for i in from..to {
        let mut batch = WriteBatch::new();
        batch.put(format!("k{i:03}"), format!("value {i}")).unwrap();
        storage.write(batch).unwrap();
    }
}

/// Three local backups, each after new writes and a compaction, so the
/// tables change from one to the next.
fn backups(root: &Path) -> Vec<(String, PathBuf)> {
    let storage = LsmStorage::open_with(&Dir::real(root.join("db")), options()).unwrap();
    let mut made = Vec::new();
    for round in 0..3 {
        write(&storage, round * 20, round * 20 + 20);
        storage.compact().unwrap();
        let name = format!("backup-{:020}", round + 1);
        let dir = root.join(&name);
        storage.backup_to(&Dir::real(&dir)).unwrap();
        made.push((name, dir));
    }
    made
}

/// Every file under `root`, with its contents, by relative name.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn a_backup_sent_to_s3_downloads_as_the_same_backup() {
    let Some(url) = bucket() else {
        eprintln!("skipped: COMMERCE_DB_S3_TEST_URL is not set");
        return;
    };
    let prefix = run_prefix();
    let base = format!("{url}/{prefix}");
    let tmp = TempDir::new().unwrap();
    let made = backups(tmp.path());
    let root = tmp.path().join("backups");
    fs::create_dir(&root).unwrap();
    for (name, dir) in &made {
        fs::rename(dir, root.join(name)).unwrap();
    }

    let remote = Remote::from_url(&base).unwrap();
    let sent = remote.sync(&root, 2).unwrap();
    assert_eq!(sent.uploaded, 3, "{sent:?}");
    // The oldest is beyond the two kept.
    assert_eq!(sent.collected.backups, 1, "{sent:?}");

    let newest = &made[2].0;
    let into = tmp.path().join("downloaded");
    Remote::download_url(&format!("{base}/{newest}"), &into).unwrap();
    assert_eq!(tree(&into), tree(&root.join(newest)), "the same files");
    let copy = LsmStorage::open(&into).unwrap();
    assert_eq!(copy.get(b"k055").unwrap().unwrap().as_ref(), b"value 55");

    clean(&url, &prefix);
}

#[test]
fn a_backup_without_its_manifest_in_s3_is_refused_and_nothing_is_written() {
    let Some(url) = bucket() else {
        eprintln!("skipped: COMMERCE_DB_S3_TEST_URL is not set");
        return;
    };
    let prefix = run_prefix();
    let base = format!("{url}/{prefix}");
    let tmp = TempDir::new().unwrap();
    let made = backups(tmp.path());
    let (name, dir) = &made[0];

    let remote = Remote::from_url(&base).unwrap();
    remote.upload(name, dir).unwrap();
    // Remove the manifest directly, as an interrupted deletion would.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(store(&url).delete(&ObjectPath::from(format!(
            "{prefix}/backups/{name}/MANIFEST"
        ))))
        .unwrap();

    let into = tmp.path().join("downloaded");
    let refused = Remote::download_url(&format!("{base}/{name}"), &into);
    assert!(refused.is_err(), "an unfinished backup is refused");
    assert!(!into.exists(), "nothing is written for it");

    clean(&url, &prefix);
}
