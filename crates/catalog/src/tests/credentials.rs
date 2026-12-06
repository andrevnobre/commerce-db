use std::collections::BTreeSet;

use storage::{LsmStorage, MemoryStorage, Snapshot, Storage};

use crate::{Catalog, Error, NewCredential, Role, Scope, TokenHash};

fn invalid<T>(result: crate::Result<T>) -> bool {
    matches!(result, Err(Error::Invalid(_)))
}

fn new(name: &str, roles: &[Role], scope: Scope) -> NewCredential {
    NewCredential {
        name: name.into(),
        roles: roles.iter().copied().collect(),
        scope,
    }
}

#[test]
fn a_credential_is_kept_as_a_hash_and_shown_once() {
    let catalog = Catalog::new(MemoryStorage::new());
    let acme = catalog.create_tenant("acme").unwrap();
    let (made, token) = catalog
        .create_credential(&new(
            "erp-sync",
            &[Role::Write, Role::Import],
            Scope::Tenants(BTreeSet::from([acme])),
        ))
        .unwrap();
    assert!(
        token.starts_with("cdb_") && token.len() == 4 + 43,
        "{token}"
    );
    assert_eq!(made.hash, TokenHash::of(&token));
    assert!(made.has(Role::Write) && !made.has(Role::Read));
    assert!(made.scope.covers(acme));
    assert_eq!(catalog.credentials().unwrap(), vec![made.clone()]);

    // The token is nowhere in storage.
    let snapshot = catalog.storage().snapshot().unwrap();
    let everything: Vec<_> = snapshot
        .scan(&storage::KeyRange::all(), storage::Direction::Forward)
        .map(Result::unwrap)
        .collect();
    let needle = &token.as_bytes()[4..];
    assert!(
        everything
            .iter()
            .all(|(k, v)| !k.windows(needle.len()).any(|w| w == needle)
                && !v.windows(needle.len()).any(|w| w == needle))
    );

    // Two tokens are never the same.
    let (_, other) = catalog
        .create_credential(&new("erp-sync", &[Role::Write], Scope::All))
        .unwrap();
    assert_ne!(other, token);
}

#[test]
fn a_credential_is_checked_before_it_is_made() {
    let catalog = Catalog::new(MemoryStorage::new());
    let acme = catalog.create_tenant("acme").unwrap();
    assert!(invalid(catalog.create_credential(&new(
        "x",
        &[],
        Scope::All
    ))));
    assert!(invalid(catalog.create_credential(&new(
        "",
        &[Role::Read],
        Scope::All
    ))));
    assert!(matches!(
        catalog.create_credential_with_token(&new("x", &[Role::Read], Scope::All), "too short"),
        Err(Error::Invalid(_))
    ));
    let gone = crate::TenantId::new(acme.get() + 1).unwrap();
    assert!(matches!(
        catalog.create_credential(&new(
            "x",
            &[Role::Read],
            Scope::Tenants(BTreeSet::from([gone]))
        )),
        Err(Error::NotFound(_))
    ));
    let token = "a-token-long-enough-to-be-accepted-here";
    catalog
        .create_credential_with_token(&new("x", &[Role::Read], Scope::All), token)
        .unwrap();
    assert!(matches!(
        catalog.create_credential_with_token(&new("y", &[Role::Read], Scope::All), token),
        Err(Error::AlreadyExists(_))
    ));
    assert_eq!(catalog.credentials().unwrap().len(), 1);
}

#[test]
fn the_first_admin_is_made_once() {
    let catalog = Catalog::new(MemoryStorage::new());
    let (first, token) = catalog.bootstrap(None).unwrap().unwrap();
    let token = token.unwrap();
    assert_eq!(first.hash, TokenHash::of(&token));
    assert_eq!(first.scope, Scope::All);
    assert_eq!(first.roles, Role::ALL.into_iter().collect());
    assert_eq!(catalog.bootstrap(None).unwrap(), None);
    assert_eq!(catalog.bootstrap(Some(&"x".repeat(40))).unwrap(), None);

    let given = Catalog::new(MemoryStorage::new());
    let token = "z".repeat(40);
    let (first, none) = given.bootstrap(Some(&token)).unwrap().unwrap();
    assert_eq!((first.hash, none), (TokenHash::of(&token), None));
}

#[test]
fn rotation_and_the_last_admin() {
    let catalog = Catalog::new(MemoryStorage::new());
    let (admin, _) = catalog.bootstrap(None).unwrap().unwrap();
    // The last admin over every tenant stays.
    assert!(matches!(
        catalog.revoke_credential(admin.id),
        Err(Error::Invalid(_))
    ));
    // A second one, then the first goes: both worked in between.
    let (second, _) = catalog
        .create_credential(&new("first-admin", &[Role::Admin], Scope::All))
        .unwrap();
    assert_eq!(catalog.credentials().unwrap().len(), 2);
    assert_eq!(catalog.revoke_credential(admin.id).unwrap(), admin);
    assert_eq!(catalog.credentials().unwrap(), vec![second.clone()]);
    assert!(matches!(
        catalog.revoke_credential(admin.id),
        Err(Error::NotFound(_))
    ));
    // Narrower credentials come and go freely.
    let (reader, _) = catalog
        .create_credential(&new("storefront", &[Role::Read], Scope::All))
        .unwrap();
    catalog.revoke_credential(reader.id).unwrap();
    assert!(matches!(
        catalog.revoke_credential(second.id),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn credentials_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let made = {
        let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
        catalog.bootstrap(None).unwrap();
        let t = catalog.create_tenant("acme").unwrap();
        catalog
            .create_credential(&new(
                "storefront",
                &[Role::Read],
                Scope::Tenants(BTreeSet::from([t])),
            ))
            .unwrap()
            .0
    };
    let catalog = Catalog::new(LsmStorage::open(dir.path()).unwrap());
    let all = catalog.credentials().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1], made);
    assert_eq!(catalog.bootstrap(None).unwrap(), None);
}
