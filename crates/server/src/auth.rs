//! Who is calling, and what it may do (`docs/design.md` §14, *Credentials
//! and roles*).
//!
//! Every call goes through [`Service::blocking`](crate::Service), which
//! authenticates its token before the call's work runs: a call with no
//! credential, or an unknown one, fails with `UNAUTHENTICATED`, and never
//! reaches the engine. The call's work then gets a tenant's id only by
//! naming the role it needs — [`Inner::tenant`] and its siblings — which
//! check the role and the credential's scope. A method that skipped the
//! check would have no tenant to work on.
//!
//! A credential that does not cover a tenant gets `PERMISSION_DENIED`
//! whether the tenant exists or not, so the answer does not tell which
//! tenants exist. Messages name what the call asked for, never what the
//! credential covers.
//!
//! Credentials are kept in memory, loaded from the node's storage on the
//! first call; Admin's changes update them as they are written, so a
//! revoked token stops working at once. The map is loaded under its write
//! lock, which Admin's updates also take after writing: a load that read
//! the storage before a change finishes before the change is applied to
//! it, and one that starts after reads the change.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use catalog::{Credential, Role, Scope, TenantId, TokenHash};
use storage::Storage;
use tonic::{Request as Call, Status};

use crate::{Inner, failure};

/// The credentials by token hash, once loaded.
pub(crate) type Credentials = RwLock<Option<HashMap<TokenHash, Arc<Credential>>>>;

/// The credential of an authenticated call.
#[derive(Clone)]
pub(crate) struct Caller(Arc<Credential>);

impl Caller {
    pub(crate) fn credential(&self) -> &Credential {
        &self.0
    }
}

/// The call's bearer token, if it sent one, and its message.
pub(crate) fn split<T>(call: Call<T>) -> (Option<String>, T) {
    (token(&call), call.into_inner())
}

/// The bearer token in `authorization`, if any.
pub(crate) fn token<T>(call: &Call<T>) -> Option<String> {
    let value = call.metadata().get("authorization")?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_owned())
}

impl<S: Storage> Inner<S> {
    /// The credential `token` belongs to.
    pub(crate) fn authenticate(&self, token: Option<&str>) -> Result<Caller, Status> {
        let Some(token) = token else {
            return Err(Status::unauthenticated(
                "a call needs a credential: authorization: Bearer <token>",
            ));
        };
        let hash = TokenHash::of(token);
        if let Some(known) = read(&self.credentials).as_ref() {
            return known
                .get(&hash)
                .map(|credential| Caller(Arc::clone(credential)))
                .ok_or_else(unknown);
        }
        let mut credentials = write(&self.credentials);
        if credentials.is_none() {
            let loaded = self
                .engine
                .catalog()
                .credentials()
                .map_err(failure::from_catalog)?;
            *credentials = Some(
                loaded
                    .into_iter()
                    .map(|credential| (credential.hash, Arc::new(credential)))
                    .collect(),
            );
        }
        credentials
            .as_ref()
            .and_then(|known| known.get(&hash))
            .map(|credential| Caller(Arc::clone(credential)))
            .ok_or_else(unknown)
    }

    /// Takes a credential just made into the map, if it is loaded.
    pub(crate) fn credential_made(&self, credential: Credential) {
        if let Some(known) = write(&self.credentials).as_mut() {
            known.insert(credential.hash, Arc::new(credential));
        }
    }

    /// Drops a credential just revoked from the map, if it is loaded.
    pub(crate) fn credential_revoked(&self, credential: &Credential) {
        if let Some(known) = write(&self.credentials).as_mut() {
            known.remove(&credential.hash);
        }
    }

    /// The id of the tenant named `name`, for a call that needs `role` and
    /// serves the tenant: refused if the tenant is suspended.
    pub(crate) fn tenant(
        &self,
        caller: &Caller,
        role: Role,
        name: &str,
    ) -> Result<TenantId, Status> {
        let known = self.permitted(caller, role, name)?;
        if known.suspended {
            return Err(failure::suspended(name));
        }
        Ok(known.id)
    }

    /// The id of the tenant named `name`, for a call that needs `role` and
    /// looks at the tenant or manages it: Inspection and Admin, which work
    /// on a suspended tenant too.
    pub(crate) fn managed(
        &self,
        caller: &Caller,
        role: Role,
        name: &str,
    ) -> Result<TenantId, Status> {
        Ok(self.permitted(caller, role, name)?.id)
    }

    /// Checks that `caller` has `role` over every tenant: for calls that
    /// create tenants or credentials, or add up every tenant's work.
    pub(crate) fn over_all(&self, caller: &Caller, role: Role) -> Result<(), Status> {
        let credential = caller.credential();
        if !credential.has(role) || credential.scope != Scope::All {
            return Err(Status::permission_denied(format!(
                "credential {:?} may not call this: it needs {role} over every tenant",
                credential.name
            )));
        }
        Ok(())
    }

    /// Whether `caller` may see the tenant `id` in a listing.
    pub(crate) fn covers(caller: &Caller, id: TenantId) -> bool {
        caller.credential().scope.covers(id)
    }

    fn permitted(&self, caller: &Caller, role: Role, name: &str) -> Result<crate::Known, Status> {
        let credential = caller.credential();
        let denied = || {
            Status::permission_denied(format!(
                "credential {:?} may not {role} tenant {name:?}",
                credential.name
            ))
        };
        if !credential.has(role) {
            return Err(denied());
        }
        match &credential.scope {
            Scope::All => self.known(name),
            // Whether the tenant exists is not said to a credential that
            // does not cover every tenant.
            Scope::Tenants(tenants) => match self.known(name) {
                Ok(known) if tenants.contains(&known.id) => Ok(known),
                Ok(_) => Err(denied()),
                Err(status) if status.code() == tonic::Code::NotFound => Err(denied()),
                Err(status) => Err(status),
            },
        }
    }
}

fn unknown() -> Status {
    Status::unauthenticated("unknown credential")
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
