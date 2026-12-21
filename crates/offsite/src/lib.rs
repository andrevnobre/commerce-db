//! Copies of the engine's backups in object storage, through the S3 API.
//!
//! A local backup is a directory (`storage::LsmStorage::backup_to`). Uploading
//! it copies its files to a bucket, skipping every shared object the bucket
//! already has. Tables and closed log segments never change and keep their
//! names, so every backup that holds one holds the same bytes.
//!
//! Layout under the prefix:
//!
//! ```text
//! <prefix>/objects/<file>                 shared: tables, closed log segments
//! <prefix>/backups/<name>/REFERENCES      the shared files this backup holds
//! <prefix>/backups/<name>/<file>          per backup: the active log segment
//!                                         and the manifest, which is last
//! ```
//!
//! A backup in the bucket is finished once its manifest is there, as locally.
//! [`Remote::collect`] deletes what the kept backups do not reference.

mod gc;

pub use gc::Collection;

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use futures::TryStreamExt;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};

/// What one upload sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Upload {
    /// Shared objects sent, which the bucket did not have yet.
    pub shared: usize,
    /// Shared objects the bucket already had and were not sent again.
    pub skipped: usize,
    /// Per-backup files sent: the active log segment and the manifest.
    pub per_backup: usize,
    /// Bytes sent, shared and per-backup.
    pub bytes: u64,
}

/// Why an upload failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading the local backup failed.
    #[error("reading the local backup: {0}")]
    Io(#[from] std::io::Error),
    /// The object store refused a request.
    #[error("object store: {0}")]
    Store(#[from] object_store::Error),
    /// The local directory is not a backup.
    #[error("{0} is not a finished backup: it has no MANIFEST")]
    NotFinished(String),
    /// A backup kept in the bucket has no reference list, so the objects it
    /// needs cannot be known. Nothing is deleted.
    #[error("backup {0} in the bucket has no REFERENCES; nothing was deleted")]
    MissingReferences(String),
    /// The URL is not `s3://bucket/prefix`.
    #[error("not an s3:// URL with a bucket: {0}")]
    Url(String),
}

/// What a sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sync {
    /// Local backups uploaded, newer than the newest one in the bucket.
    pub uploaded: usize,
    /// What the collection after the uploads deleted.
    pub collected: Collection,
}

/// The result of an upload.
pub type Result<T> = std::result::Result<T, Error>;

/// A bucket under a prefix, with the runtime its requests run on.
pub struct Remote {
    store: Arc<dyn ObjectStore>,
    prefix: String,
    runtime: tokio::runtime::Runtime,
}

impl Remote {
    /// A remote on `store`, under `prefix` (without a trailing slash).
    pub fn new(store: Arc<dyn ObjectStore>, prefix: &str) -> Result<Remote> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(Remote {
            store,
            prefix: prefix.trim_end_matches('/').to_owned(),
            runtime,
        })
    }

    /// Uploads the finished local backup in `backup` as `name`.
    ///
    /// The shared objects go first and the manifest last, so a backup without
    /// a manifest in the bucket is unfinished, and nothing that is there is
    /// missing a file.
    pub fn upload(&self, name: &str, backup: &Path) -> Result<Upload> {
        if !backup.join("MANIFEST").exists() {
            return Err(Error::NotFinished(backup.display().to_string()));
        }
        let (shared, per_backup) = local_files(backup)?;
        let objects = format!("{}/objects/", self.prefix);
        let under = format!("{}/backups/{name}/", self.prefix);
        let have = self.list(&objects)?;

        let mut upload = Upload::default();
        for file in &shared {
            let key = format!("{objects}{file}");
            if have.contains(&key) {
                upload.skipped += 1;
                continue;
            }
            upload.bytes += self.put(&key, &backup.join(file))?;
            upload.shared += 1;
        }
        // Written before the log segment and the manifest, so a finished
        // backup in the bucket always has its list.
        let references: String = shared.iter().map(|file| format!("{file}\n")).collect();
        upload.bytes += self.put_bytes(&format!("{under}REFERENCES"), Bytes::from(references))?;
        let mut last = None;
        for file in &per_backup {
            if file == "MANIFEST" {
                last = Some(file);
                continue;
            }
            upload.bytes += self.put(&format!("{under}{file}"), &backup.join(file))?;
            upload.per_backup += 1;
        }
        if let Some(file) = last {
            upload.bytes += self.put(&format!("{under}{file}"), &backup.join(file))?;
            upload.per_backup += 1;
        }
        Ok(upload)
    }

    /// A remote on the bucket and prefix of an `s3://bucket/prefix` URL. The
    /// credentials and the region come from the standard AWS environment
    /// variables, and never from the URL.
    pub fn from_url(url: &str) -> Result<Remote> {
        let (bucket, prefix) = split_url(url)?;
        Remote::from_bucket(bucket, prefix)
    }

    /// A remote on `bucket` under `prefix`, with the AWS environment settings.
    fn from_bucket(bucket: &str, prefix: &str) -> Result<Remote> {
        let store = object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(bucket)
            .build()?;
        Remote::new(Arc::new(store), prefix)
    }

    /// Downloads the finished backup at `url`, an `s3://bucket/prefix/NAME`
    /// URL, into `into`, which must not exist. Nothing is written if the
    /// backup has no manifest in the bucket. The download is complete only
    /// when `into` has its manifest, which is written last.
    pub fn download_url(url: &str, into: &Path) -> Result<()> {
        let (bucket, path) = split_url(url)?;
        let (prefix, name) = match path.rsplit_once('/') {
            Some((prefix, name)) => (prefix, name),
            None => ("", path),
        };
        if name.is_empty() {
            return Err(Error::Url(url.to_owned()));
        }
        Remote::from_bucket(bucket, prefix)?.download(name, into)
    }

    /// Downloads the backup `name` into `into`, which must not exist: the
    /// shared objects it references, then its own files, then the manifest.
    pub fn download(&self, name: &str, into: &Path) -> Result<()> {
        if into.exists() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} already exists", into.display()),
            )));
        }
        let under = format!("{}/backups/{name}/", self.prefix);
        let files = self.list(&under)?;
        if !files.contains(&format!("{under}MANIFEST")) {
            return Err(Error::NotFinished(name.to_owned()));
        }
        if !files.contains(&format!("{under}REFERENCES")) {
            return Err(Error::MissingReferences(name.to_owned()));
        }
        let references = self.get_bytes(&format!("{under}REFERENCES"))?;
        let references = String::from_utf8_lossy(&references).into_owned();

        fs::create_dir(into)?;
        for key in &files {
            let Some(file) = key.strip_prefix(&under) else {
                continue;
            };
            if file != "MANIFEST" && file != "REFERENCES" {
                self.get_to(key, &into.join(file))?;
            }
        }
        for file in references.lines().filter(|l| !l.is_empty()) {
            self.get_to(&format!("{}/objects/{file}", self.prefix), &into.join(file))?;
        }
        // The manifest last: the copy is finished only once it is there.
        self.get_to(&format!("{under}MANIFEST"), &into.join("MANIFEST"))?;
        Ok(())
    }

    /// Brings the bucket up to date with the finished backups in `root`, and
    /// keeps the newest `keep` of them there.
    ///
    /// Only local backups newer than the newest finished one in the bucket
    /// are sent. An older one would be deleted again by the collection, which
    /// keeps the newest `keep`, and sent again by the next sync. A backup whose
    /// send failed stays newer than the bucket's newest one until a later
    /// backup is sent, so the next sync retries it.
    pub fn sync(&self, root: &Path, keep: usize) -> Result<Sync> {
        let under = format!("{}/backups/", self.prefix);
        let newest = self
            .list(&under)?
            .iter()
            .filter_map(|key| {
                let name = key.strip_prefix(&under)?.strip_suffix("/MANIFEST")?;
                Some(name.to_owned())
            })
            .max();
        let mut local: Vec<String> = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("backup-") && entry.path().join("MANIFEST").exists() {
                local.push(name);
            }
        }
        local.sort();
        let mut uploaded = 0;
        for name in local {
            if newest.as_ref().is_some_and(|newest| name <= *newest) {
                continue;
            }
            self.upload(&name, &root.join(&name))?;
            uploaded += 1;
        }
        let collected = self.collect(keep)?;
        Ok(Sync {
            uploaded,
            collected,
        })
    }

    /// The object names under `prefix` in the bucket.
    pub(crate) fn list(&self, prefix: &str) -> Result<HashSet<String>> {
        let path = ObjectPath::from(prefix);
        let store = Arc::clone(&self.store);
        let names = self.runtime.block_on(async move {
            store
                .list(Some(&path))
                .map_ok(|meta| meta.location.to_string())
                .try_collect::<Vec<String>>()
                .await
        })?;
        Ok(names.into_iter().collect())
    }

    /// Sends the file at `local` as `key`, and returns its size.
    fn put(&self, key: &str, local: &Path) -> Result<u64> {
        self.put_bytes(key, Bytes::from(fs::read(local)?))
    }

    /// Sends `data` as `key`, and returns its size.
    fn put_bytes(&self, key: &str, data: Bytes) -> Result<u64> {
        let len = data.len() as u64;
        let location = ObjectPath::from(key);
        let store = Arc::clone(&self.store);
        self.runtime
            .block_on(async move { store.put(&location, PutPayload::from(data)).await })?;
        Ok(len)
    }
}

/// The bucket and the path of an `s3://bucket/path` URL.
fn split_url(url: &str) -> Result<(&str, &str)> {
    let rest = url
        .strip_prefix("s3://")
        .ok_or_else(|| Error::Url(url.to_owned()))?;
    let (bucket, path) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.is_empty() {
        return Err(Error::Url(url.to_owned()));
    }
    Ok((bucket, path.trim_end_matches('/')))
}

/// The files of a local backup, as names relative to it: the shared ones,
/// and the per-backup ones (the last log segment and the manifest). `LOCK`
/// is not part of a backup and is skipped.
fn local_files(backup: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let mut tables = Vec::new();
    let mut segments = Vec::new();
    for entry in fs::read_dir(backup)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            if name == "wal" {
                for segment in fs::read_dir(backup.join("wal"))? {
                    let segment = segment?.file_name().to_string_lossy().into_owned();
                    if segment.ends_with(".wal") {
                        segments.push(format!("wal/{segment}"));
                    }
                }
            }
        } else if name.ends_with(".sst") {
            tables.push(name);
        }
    }
    // Segments are named by their first sequence number, so they sort in log
    // order. In a backup the last one is the active copy; the others are
    // closed, and closed segments never change.
    segments.sort();
    let active = segments.pop();
    let mut shared = tables;
    shared.extend(segments);
    let mut per_backup: Vec<String> = active.into_iter().collect();
    per_backup.push("MANIFEST".to_owned());
    Ok((shared, per_backup))
}

#[cfg(test)]
mod tests {
    use object_store::memory::InMemory;
    use storage::{Dir, LsmOptions, LsmStorage, Storage, WriteBatch};
    use tempfile::TempDir;

    use super::*;

    fn options() -> LsmOptions {
        LsmOptions {
            memtable_size: 2048,
            // Compaction would merge the tables this test wants to share.
            l0_trigger: 1000,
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

    #[test]
    fn a_second_upload_sends_only_what_the_bucket_does_not_have() {
        let tmp = TempDir::new().unwrap();
        let storage = LsmStorage::open_with(&Dir::real(tmp.path().join("db")), options()).unwrap();
        write(&storage, 0, 40);
        storage.compact().unwrap();
        let first = tmp.path().join("first");
        storage.backup_to(&Dir::real(&first)).unwrap();
        // New tables only: the first backup's tables stay live, so the second
        // backup holds them too, and they must not be sent again.
        write(&storage, 40, 80);
        storage.flush().unwrap();
        let second = tmp.path().join("second");
        storage.backup_to(&Dir::real(&second)).unwrap();

        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let remote = Remote::new(Arc::clone(&store), "prod").unwrap();

        let a = remote.upload("first", &first).unwrap();
        assert!(a.shared > 0, "the first upload sends its tables: {a:?}");
        assert_eq!(a.skipped, 0);
        assert_eq!(a.per_backup, 2, "the active log segment and the manifest");

        let b = remote.upload("second", &second).unwrap();
        assert!(
            b.skipped > 0,
            "tables the first backup sent are not sent again: {b:?}"
        );
        assert!(b.shared > 0, "tables written since are sent: {b:?}");

        // The same backup again sends no shared object at all.
        let again = remote.upload("first", &first).unwrap();
        assert_eq!(again.shared, 0, "{again:?}");
        assert_eq!(again.skipped, a.shared);

        // What the bucket holds is the same bytes as the local copy.
        let table = fs::read_dir(&first)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find(|name| name.ends_with(".sst"))
            .unwrap();
        let local = fs::read(first.join(&table)).unwrap();
        let remote_bytes = remote.runtime.block_on(async {
            store
                .get(&ObjectPath::from(format!("prod/objects/{table}")))
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
        });
        assert_eq!(remote_bytes.as_ref(), local.as_slice());
    }

    #[test]
    fn sync_sends_what_is_newer_than_the_bucket_and_keeps_the_newest() {
        let tmp = TempDir::new().unwrap();
        let storage = LsmStorage::open_with(&Dir::real(tmp.path().join("db")), options()).unwrap();
        let root = tmp.path().join("backups");
        fs::create_dir(&root).unwrap();
        for i in 0..3 {
            write(&storage, i * 10, i * 10 + 10);
            let name = format!("backup-{:020}", i + 1);
            storage.backup_to(&Dir::real(root.join(&name))).unwrap();
        }
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let remote = Remote::new(Arc::clone(&store), "prod").unwrap();
        remote
            .upload(
                &format!("backup-{:020}", 1),
                &root.join(format!("backup-{:020}", 1)),
            )
            .unwrap();

        let first = remote.sync(&root, 2).unwrap();
        assert_eq!(
            first.uploaded, 2,
            "the backups newer than the bucket's: {first:?}"
        );
        assert_eq!(
            first.collected.backups, 1,
            "the first is beyond the newest two: {first:?}"
        );

        // Nothing is newer than the bucket now: a second sync sends nothing,
        // and deletes nothing.
        assert_eq!(remote.sync(&root, 2).unwrap(), Sync::default());
    }

    #[test]
    fn only_s3_urls_with_a_bucket_are_accepted() {
        assert!(matches!(
            Remote::from_url("file:///tmp/x"),
            Err(Error::Url(_))
        ));
        assert!(matches!(
            Remote::from_url("s3:///prefix"),
            Err(Error::Url(_))
        ));
        assert!(Remote::from_url("s3://bucket/prefix").is_ok());
    }

    /// Every file under `root`, with its contents, by relative name.
    fn tree(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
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
        let mut out = std::collections::BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    #[test]
    fn a_download_is_the_same_backup_and_opens_with_its_data() {
        let tmp = TempDir::new().unwrap();
        let storage = LsmStorage::open_with(&Dir::real(tmp.path().join("db")), options()).unwrap();
        write(&storage, 0, 40);
        storage.compact().unwrap();
        write(&storage, 40, 50);
        let local = tmp.path().join("backup");
        storage.backup_to(&Dir::real(&local)).unwrap();

        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let remote = Remote::new(Arc::clone(&store), "prod").unwrap();
        let name = "backup-00000000000000000050";
        remote.upload(name, &local).unwrap();

        let into = tmp.path().join("downloaded");
        remote.download(name, &into).unwrap();
        assert_eq!(tree(&into), tree(&local), "the same files, byte for byte");

        let copy = LsmStorage::open(&into).unwrap();
        use storage::Storage as _;
        assert_eq!(copy.get(b"k045").unwrap().unwrap().as_ref(), b"value 45");
    }

    #[test]
    fn an_unfinished_backup_in_the_bucket_is_refused_and_nothing_is_written() {
        let tmp = TempDir::new().unwrap();
        let storage = LsmStorage::open_with(&Dir::real(tmp.path().join("db")), options()).unwrap();
        write(&storage, 0, 10);
        let local = tmp.path().join("backup");
        storage.backup_to(&Dir::real(&local)).unwrap();

        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let remote = Remote::new(Arc::clone(&store), "prod").unwrap();
        let name = "backup-00000000000000000010";
        remote.upload(name, &local).unwrap();
        remote
            .runtime
            .block_on(store.delete(&ObjectPath::from(format!("prod/backups/{name}/MANIFEST"))))
            .unwrap();

        let into = tmp.path().join("downloaded");
        let refused = remote.download(name, &into);
        assert!(matches!(refused, Err(Error::NotFinished(_))), "{refused:?}");
        assert!(!into.exists(), "nothing is written for it");
    }

    #[test]
    fn s3_urls_split_into_bucket_and_path() {
        assert_eq!(
            split_url("s3://bucket/a/b/backup-1").unwrap(),
            ("bucket", "a/b/backup-1")
        );
        assert_eq!(split_url("s3://bucket").unwrap(), ("bucket", ""));
        assert!(split_url("s3:///a").is_err());
        assert!(split_url("https://bucket/a").is_err());
        // A URL without a backup name is refused before any request is made.
        assert!(matches!(
            Remote::download_url("s3://bucket/", Path::new("/unused")),
            Err(Error::Url(_))
        ));
    }

    #[test]
    fn a_directory_without_a_manifest_is_not_uploaded() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("half")).unwrap();
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let remote = Remote::new(Arc::clone(&store), "prod").unwrap();
        let refused = remote.upload("half", &tmp.path().join("half"));
        assert!(matches!(refused, Err(Error::NotFinished(_))), "{refused:?}");
        let sent = remote
            .runtime
            .block_on(async { store.list(None).try_collect::<Vec<_>>().await.unwrap() });
        assert!(sent.is_empty(), "nothing is sent for it");
    }
}
