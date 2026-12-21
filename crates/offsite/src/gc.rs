//! Deleting what the kept backups no longer need.
//!
//! The bucket holds the shared objects of every uploaded backup. Once the
//! backups that are kept are known, an object that none of them lists in its
//! `REFERENCES` can go. Deletion runs in this order, so a failure at any step
//! leaves the kept backups whole:
//!
//! 1. The manifest of each backup to delete goes first. Without it the copy
//!    is unfinished, as after a crash locally.
//! 2. The rest of those backups' files.
//! 3. The shared objects that no kept backup references.
//!
//! Unfinished copies older than the newest kept backup are deleted too, as
//! the local prune does. A newer unfinished copy may be an upload in progress,
//! so it is left alone. This assumes one uploader per prefix at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use futures::TryStreamExt;
use object_store::ObjectStoreExt;
use object_store::path::Path as ObjectPath;

use super::{Error, Remote, Result};

/// What a collection deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Collection {
    /// Backups deleted from the bucket: finished ones not kept, and older
    /// unfinished copies.
    pub backups: usize,
    /// Shared objects deleted because no kept backup references them.
    pub objects: usize,
}

const MANIFEST: &str = "MANIFEST";
const REFERENCES: &str = "REFERENCES";

impl Remote {
    /// Keeps the newest `keep` finished backups in the bucket, and deletes the
    /// rest with the shared objects only they referenced.
    ///
    /// Every kept backup's `REFERENCES` is read before anything is deleted.
    /// If one is missing, nothing is deleted and an error is returned.
    pub fn collect(&self, keep: usize) -> Result<Collection> {
        let under = format!("{}/backups/", self.prefix);
        let mut backups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for key in self.list(&under)? {
            let Some((name, file)) = key
                .strip_prefix(&under)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            backups
                .entry(name.to_owned())
                .or_default()
                .insert(file.to_owned());
        }

        // Names are zero-padded sequence numbers, so the order is log order.
        let finished: Vec<String> = backups
            .iter()
            .filter(|(_, files)| files.contains(MANIFEST))
            .map(|(name, _)| name.clone())
            .collect();
        let kept: BTreeSet<String> = finished.iter().rev().take(keep).cloned().collect();
        let newest = finished.last().cloned();
        let doomed: Vec<String> = backups
            .iter()
            .filter(|(name, files)| {
                !kept.contains(*name)
                    && (files.contains(MANIFEST) || newest.as_ref().is_some_and(|n| *name < n))
            })
            .map(|(name, _)| name.clone())
            .collect();

        let mut referenced = BTreeSet::new();
        for name in &kept {
            if !backups[name].contains(REFERENCES) {
                return Err(Error::MissingReferences(name.clone()));
            }
            let list = self.get_bytes(&format!("{under}{name}/{REFERENCES}"))?;
            let list = String::from_utf8_lossy(&list).into_owned();
            referenced.extend(list.lines().filter(|l| !l.is_empty()).map(str::to_owned));
        }

        for name in &doomed {
            let files = &backups[name];
            if files.contains(MANIFEST) {
                self.delete(&format!("{under}{name}/{MANIFEST}"))?;
            }
            for file in files.iter().filter(|f| *f != MANIFEST) {
                self.delete(&format!("{under}{name}/{file}"))?;
            }
        }

        let objects = format!("{}/objects/", self.prefix);
        let mut deleted = 0;
        for key in self.list(&objects)? {
            let Some(file) = key.strip_prefix(&objects) else {
                continue;
            };
            if !referenced.contains(file) {
                self.delete(&key)?;
                deleted += 1;
            }
        }
        Ok(Collection {
            backups: doomed.len(),
            objects: deleted,
        })
    }

    /// The bytes of the object at `key`.
    pub(crate) fn get_bytes(&self, key: &str) -> Result<Bytes> {
        let location = ObjectPath::from(key);
        let store = Arc::clone(&self.store);
        Ok(self
            .runtime
            .block_on(async move { store.get(&location).await?.bytes().await })?)
    }

    /// Writes the object at `key` to the file `local`, in chunks, so a large
    /// table is never held in memory whole.
    pub(crate) fn get_to(&self, key: &str, local: &Path) -> Result<()> {
        if let Some(parent) = local.parent() {
            fs::create_dir_all(parent)?;
        }
        let location = ObjectPath::from(key);
        let store = Arc::clone(&self.store);
        let mut file = fs::File::create(local)?;
        self.runtime.block_on(async move {
            let mut chunks = store.get(&location).await?.into_stream();
            while let Some(chunk) = chunks.try_next().await? {
                file.write_all(&chunk)?;
            }
            Ok::<(), Error>(())
        })
    }

    /// Deletes the object at `key`. An object already gone is not an error,
    /// so a retried collection finishes what a failed one started.
    fn delete(&self, key: &str) -> Result<()> {
        let location = ObjectPath::from(key);
        let store = Arc::clone(&self.store);
        match self
            .runtime
            .block_on(async move { store.delete(&location).await })
        {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::stream::BoxStream;
    use futures::{StreamExt, TryStreamExt, stream};
    use object_store::ObjectStore;
    use object_store::memory::InMemory;
    use object_store::{
        CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
        PutMultipartOptions, PutOptions, PutPayload, PutResult,
    };
    use storage::{Dir, LsmOptions, LsmStorage, Storage, WriteBatch};
    use tempfile::TempDir;

    use super::*;

    const NONE: usize = usize::MAX;

    /// An in-memory store whose `n`-th delete fails, as a crash would stop it.
    #[derive(Debug)]
    struct FlakyStore {
        inner: InMemory,
        deletes: AtomicUsize,
        fail_at: AtomicUsize,
    }

    impl FlakyStore {
        fn new() -> FlakyStore {
            FlakyStore {
                inner: InMemory::new(),
                deletes: AtomicUsize::new(0),
                fail_at: AtomicUsize::new(NONE),
            }
        }

        /// Counts deletes from zero, and fails the one numbered `fail_at`.
        fn arm(&self, fail_at: Option<usize>) {
            self.deletes.store(0, Ordering::SeqCst);
            self.fail_at
                .store(fail_at.unwrap_or(NONE), Ordering::SeqCst);
        }

        fn deletes(&self) -> usize {
            self.deletes.load(Ordering::SeqCst)
        }

        fn keys(&self) -> Vec<String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut keys: Vec<String> = runtime.block_on(async {
                self.inner
                    .list(None)
                    .map_ok(|meta| meta.location.to_string())
                    .try_collect()
                    .await
                    .unwrap()
            });
            keys.sort();
            keys
        }
    }

    impl std::fmt::Display for FlakyStore {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "FlakyStore")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for FlakyStore {
        async fn put_opts(
            &self,
            location: &ObjectPath,
            payload: PutPayload,
            opts: PutOptions,
        ) -> object_store::Result<PutResult> {
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &ObjectPath,
            opts: PutMultipartOptions,
        ) -> object_store::Result<Box<dyn MultipartUpload>> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(
            &self,
            location: &ObjectPath,
            options: GetOptions,
        ) -> object_store::Result<GetResult> {
            self.inner.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, object_store::Result<ObjectPath>>,
        ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
            let n = self.deletes.fetch_add(1, Ordering::SeqCst);
            if n == self.fail_at.load(Ordering::SeqCst) {
                return stream::once(async {
                    Err(object_store::Error::Generic {
                        store: "flaky",
                        source: "injected failure".into(),
                    })
                })
                .boxed();
            }
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&ObjectPath>,
        ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&ObjectPath>,
        ) -> object_store::Result<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &ObjectPath,
            to: &ObjectPath,
            options: CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    fn options() -> LsmOptions {
        LsmOptions {
            memtable_size: 2048,
            l0_trigger: 1000,
            background: false,
            ..LsmOptions::default()
        }
    }

    /// Four local backups, each after new writes and a compaction. Compaction
    /// merges the tables, so the older backups hold tables the newer ones do
    /// not.
    fn backups(root: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
        let churn = LsmOptions {
            l0_trigger: 2,
            ..options()
        };
        let storage = LsmStorage::open_with(&Dir::real(root.join("db")), churn).unwrap();
        let mut made = Vec::new();
        for round in 0..4 {
            for i in round * 30..round * 30 + 30 {
                let mut batch = WriteBatch::new();
                batch.put(format!("k{i:03}"), format!("value {i}")).unwrap();
                storage.write(batch).unwrap();
            }
            storage.compact().unwrap();
            let name = format!("backup-{:020}", round + 1);
            let dir = root.join(&name);
            storage.backup_to(&Dir::real(&dir)).unwrap();
            made.push((name, dir));
        }
        made
    }

    /// A bucket with every backup in `made` uploaded, and the delete counter
    /// reset.
    fn bucket(made: &[(String, std::path::PathBuf)]) -> (Arc<FlakyStore>, Remote) {
        let store = Arc::new(FlakyStore::new());
        let remote = Remote::new(Arc::clone(&store) as Arc<dyn ObjectStore>, "prod").unwrap();
        for (name, dir) in made {
            remote.upload(name, dir).unwrap();
        }
        store.arm(None);
        (store, remote)
    }

    /// Every kept backup has its manifest, and every object it references is
    /// in the bucket.
    fn assert_kept_are_whole(store: &FlakyStore, kept: &[&str]) {
        let keys = store.keys();
        for name in kept {
            let base = format!("prod/backups/{name}/");
            assert!(
                keys.contains(&format!("{base}MANIFEST")),
                "{name} has its manifest"
            );
            let list = fetch(store, &format!("{base}REFERENCES"));
            for file in list.lines().filter(|l| !l.is_empty()) {
                let key = format!("prod/objects/{file}");
                assert!(
                    keys.contains(&key),
                    "{name} references {key}, which is gone"
                );
            }
        }
    }

    fn fetch(store: &FlakyStore, key: &str) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let bytes = store
                .inner
                .get(&ObjectPath::from(key))
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        })
    }

    #[test]
    fn keeping_the_newest_backups_deletes_what_only_the_others_referenced() {
        let tmp = TempDir::new().unwrap();
        let made = backups(tmp.path());
        let (store, remote) = bucket(&made);
        let objects_before = count_objects(&store);

        let removed = remote.collect(2).unwrap();
        assert_eq!(removed.backups, 2, "the two oldest finished backups");
        assert!(
            removed.objects > 0,
            "tables only they referenced: {removed:?}"
        );
        assert_eq!(count_objects(&store), objects_before - removed.objects);
        let kept = ["backup-00000000000000000003", "backup-00000000000000000004"];
        assert_kept_are_whole(&store, &kept);
        for key in store
            .keys()
            .iter()
            .filter(|k| k.starts_with("prod/backups/"))
        {
            let name = key.split('/').nth(2).unwrap();
            assert!(kept.contains(&name), "{key} belongs to a deleted backup");
        }
    }

    fn count_objects(store: &FlakyStore) -> usize {
        store
            .keys()
            .iter()
            .filter(|k| k.starts_with("prod/objects/"))
            .count()
    }

    #[test]
    fn a_failed_delete_never_takes_an_object_a_kept_backup_references() {
        let tmp = TempDir::new().unwrap();
        let made = backups(tmp.path());
        let kept = ["backup-00000000000000000003", "backup-00000000000000000004"];

        // A run with no failure gives the end state, and the number of deletes.
        let (store, remote) = bucket(&made);
        remote.collect(2).unwrap();
        let end = store.keys();
        let (store, remote) = bucket(&made);
        store.arm(None);
        remote.collect(2).unwrap();
        let deletes = store.deletes();
        assert!(deletes > 2, "the sweep has deletes to fail: {deletes}");

        for fail_at in 0..deletes {
            let (store, remote) = bucket(&made);
            store.arm(Some(fail_at));
            assert!(remote.collect(2).is_err(), "delete {fail_at} fails");
            assert_kept_are_whole(&store, &kept);

            // A later collection, with no failure, finishes the job.
            store.arm(None);
            remote.collect(2).unwrap();
            assert_eq!(store.keys(), end, "after a failure at delete {fail_at}");
            assert_kept_are_whole(&store, &kept);
        }
    }

    #[test]
    fn a_kept_backup_without_references_stops_the_collection_before_any_delete() {
        let tmp = TempDir::new().unwrap();
        let made = backups(tmp.path());
        let (store, remote) = bucket(&made);
        let before = store.keys();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .block_on(store.inner.delete(&ObjectPath::from(
                "prod/backups/backup-00000000000000000004/REFERENCES",
            )))
            .unwrap();
        let mut expected = before.clone();
        expected.retain(|k| k != "prod/backups/backup-00000000000000000004/REFERENCES");

        let refused = remote.collect(2);
        assert!(
            matches!(refused, Err(Error::MissingReferences(_))),
            "{refused:?}"
        );
        assert_eq!(store.keys(), expected, "nothing was deleted");
    }
}
