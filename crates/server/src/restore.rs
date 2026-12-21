//! `commerce-db restore`: starts a new database from a backup.
//!
//! ```text
//! commerce-db restore --from BACKUP_DIR --to NEW_DIR
//! commerce-db restore --from s3://BUCKET/PREFIX/BACKUP --to NEW_DIR
//! ```
//!
//! The backup is copied into `NEW_DIR`, which must not exist. From an
//! `s3://` URL it is first downloaded into `NEW_DIR.download`, which is
//! removed afterwards; the download is refused unless the bucket holds a
//! finished backup there. The credentials come from the AWS environment, as
//! for `--backup-store`. Before anything
//! can serve it, the copy gets a new version secret: the original may have
//! gone on past the backup, and clients must refuse its versions instead of
//! waiting for them. The copy is usable only once that is done.

use std::fs;
use std::path::Path;

use catalog::Catalog;
use storage::{Dir, LsmStorage};

/// The arguments of `commerce-db restore`, after the word `restore`.
pub const USAGE: &str =
    "usage: commerce-db restore --from (BACKUP_DIR | s3://BUCKET/PREFIX/BACKUP) --to NEW_DIR";

/// Runs `commerce-db restore` with `args`, the words after `restore`.
pub fn run(args: &[String]) -> Result<(), String> {
    let mut from = None;
    let mut to = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--from" => from = Some(value.clone()),
            "--to" => to = Some(value.clone()),
            _ => return Err(format!("unknown argument {flag:?}\n{USAGE}")),
        }
    }
    let (Some(from), Some(to)) = (from, to) else {
        return Err(USAGE.to_owned());
    };
    restore_from(&from, &to).map_err(|error| {
        format!("restore failed: {error}. If {to} was created, delete it before trying again.")
    })
}

/// Restores from a directory, or from an `s3://` URL through a download first.
fn restore_from(from: &str, to: &str) -> Result<(), String> {
    if !from.starts_with("s3://") {
        return restore(&Dir::real(from), &Dir::real(to));
    }
    if Path::new(to).exists() {
        return Err(format!(
            "{to} already exists: restore needs a new directory"
        ));
    }
    let staging = format!("{to}.download");
    if Path::new(&staging).exists() {
        return Err(format!(
            "{staging} is left from an earlier download: delete it before trying again"
        ));
    }
    let result = offsite::Remote::download_url(from, Path::new(&staging))
        .map_err(|error| format!("download from {from}: {error}"))
        .and_then(|()| restore(&Dir::real(&staging), &Dir::real(to)));
    // The download is a copy of what the bucket keeps: removing it loses
    // nothing, and a failure to remove it is reported by the next attempt.
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Restores the backup in `from` into `to`, with a new version secret.
pub fn restore(from: &Dir, to: &Dir) -> Result<(), String> {
    LsmStorage::restore_into(from, to, |storage| {
        let mut catalog = Catalog::new(storage);
        catalog.check_index_format()?;
        catalog.renew_secret()
    })
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use catalog::Catalog;
    use storage::{Dir, LsmStorage};
    use tempfile::TempDir;

    use super::restore;

    #[test]
    fn a_restored_database_keeps_its_tenants_and_refuses_the_originals_versions() {
        let tmp = TempDir::new().unwrap();
        let original = tmp.path().join("original");
        let backup = tmp.path().join("backup");
        let restored = tmp.path().join("restored");

        let storage = LsmStorage::open(&original).unwrap();
        let catalog = Catalog::new(storage);
        let shop = catalog.create_tenant("shop").unwrap();
        let before = catalog.history(shop).unwrap();
        catalog.storage().backup_to(&Dir::real(&backup)).unwrap();
        drop(catalog);

        restore(&Dir::real(&backup), &Dir::real(&restored)).unwrap();

        let copy = Catalog::new(LsmStorage::open(&restored).unwrap());
        let copied = copy
            .tenant("shop")
            .unwrap()
            .expect("the tenant is restored");
        assert_eq!(copied, shop);
        assert_ne!(
            copy.history(copied).unwrap(),
            before,
            "the restored copy has a new secret, so the original's versions are refused"
        );

        let original_again = Catalog::new(LsmStorage::open(&original).unwrap());
        assert_eq!(original_again.history(shop).unwrap(), before);
    }

    #[test]
    fn restore_refuses_a_directory_that_exists() {
        let tmp = TempDir::new().unwrap();
        let original = tmp.path().join("original");
        let backup = tmp.path().join("backup");
        LsmStorage::open(&original)
            .unwrap()
            .backup_to(&Dir::real(&backup))
            .unwrap();
        assert!(restore(&Dir::real(&backup), &Dir::real(&original)).is_err());
    }

    #[test]
    fn restoring_from_a_bucket_refuses_an_existing_target_before_any_request() {
        let tmp = tempfile::TempDir::new().unwrap();
        let to = tmp.path().join("new");
        std::fs::create_dir(&to).unwrap();
        let refused = super::restore_from("s3://bucket/backup-1", to.to_str().unwrap());
        assert!(refused.unwrap_err().contains("already exists"));
    }
}
