//! Credentials: which of the provider's services may call, with which
//! roles, for which tenants (`docs/design.md` §7, *Applications
//! authenticate as services*).
//!
//! A credential is a bearer token: 32 random bytes from the operating
//! system, written `cdb_` and then base64url. The token is shown once, when
//! it is made; the system space keeps only its SHA-256 hash, at
//! `(system, Credential, id)` with the name, roles and scope, and at
//! `(system, CredentialByHash, hash)` to look a call's token up. A copy of
//! the database's files gives no working token. A fast hash is enough: the
//! slow ones protect secrets people choose, which can be guessed, and a
//! 256-bit random token cannot.
//!
//! The decisions are in `docs/design.md` §14, *Credentials and roles*.

use std::collections::BTreeSet;
use std::fmt;

use keys::{Space, TenantId};
use prost::Message;
use sha2::{Digest, Sha256};
use storage::Storage;

use crate::catalog::{Catalog, check_name};
use crate::record::RecordType;
use crate::{Error, Result, layout, stored};

/// The shortest token a credential may have: one given rather than made,
/// such as the first admin's from `COMMERCEDB_TOKEN`.
pub const MIN_TOKEN_LEN: usize = 32;

/// What a credential lets a service do. Each call needs one role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// The shapes: Storefront, and the invalidation stream.
    Read,
    /// `Writes.Apply`.
    Write,
    /// `Writes.Import`.
    Import,
    /// Inspection.
    Inspect,
    /// Admin: tenants, their settings, and credentials.
    Admin,
    /// Validating a shape definition (M5).
    Validate,
    /// Registering a shape (M5).
    Register,
}

impl Role {
    /// Every role.
    pub const ALL: [Role; 7] = [
        Role::Read,
        Role::Write,
        Role::Import,
        Role::Inspect,
        Role::Admin,
        Role::Validate,
        Role::Register,
    ];

    /// The number it is stored as. Never change one.
    const fn number(self) -> u32 {
        match self {
            Role::Read => 1,
            Role::Write => 2,
            Role::Import => 3,
            Role::Inspect => 4,
            Role::Admin => 5,
            Role::Validate => 6,
            Role::Register => 7,
        }
    }

    fn from_number(number: u32) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.number() == number)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Read => "read",
            Role::Write => "write",
            Role::Import => "import",
            Role::Inspect => "inspect",
            Role::Admin => "admin",
            Role::Validate => "validate",
            Role::Register => "register",
        })
    }
}

/// The tenants a credential may act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every tenant, including ones created later.
    All,
    /// These tenants only.
    Tenants(BTreeSet<TenantId>),
}

impl Scope {
    /// Whether it covers `tenant`.
    pub fn covers(&self, tenant: TenantId) -> bool {
        match self {
            Scope::All => true,
            Scope::Tenants(tenants) => tenants.contains(&tenant),
        }
    }
}

/// A token's SHA-256 hash: how a credential is found.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    /// The hash of `token`.
    pub fn of(token: &str) -> TokenHash {
        TokenHash(Sha256::digest(token.as_bytes()).into())
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenHash(")?;
        for byte in &self.0[..4] {
            write!(f, "{byte:02x}")?;
        }
        write!(f, "…)")
    }
}

/// A service's credential, without its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// Its id, which names it to revoke it.
    pub id: u64,
    /// The service it was made for, such as "erp-sync". Several
    /// credentials may share a name: that is how a token is rotated.
    pub name: String,
    /// What it may do.
    pub roles: BTreeSet<Role>,
    /// For which tenants.
    pub scope: Scope,
    /// Its token's hash.
    pub hash: TokenHash,
    /// When it was made, in seconds since the Unix epoch.
    pub created_at: u64,
}

impl Credential {
    /// Whether it has `role`.
    pub fn has(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }
}

/// A credential to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCredential {
    /// The service it is for.
    pub name: String,
    /// At least one.
    pub roles: BTreeSet<Role>,
    /// For which tenants; a listed tenant must exist.
    pub scope: Scope,
}

impl<S: Storage> Catalog<S> {
    /// Makes a credential and returns it with its token, which is shown
    /// this once and never stored.
    pub fn create_credential(&self, new: &NewCredential) -> Result<(Credential, String)> {
        let token = new_token()?;
        let credential = self.create_credential_with_token(new, &token)?;
        Ok((credential, token))
    }

    /// Makes a credential for a token given by the caller, at least
    /// [`MIN_TOKEN_LEN`] bytes, which must not be another credential's.
    pub fn create_credential_with_token(
        &self,
        new: &NewCredential,
        token: &str,
    ) -> Result<Credential> {
        check_name("credential name", &new.name)?;
        if new.roles.is_empty() {
            return Err(Error::Invalid("a credential needs a role".into()));
        }
        if token.len() < MIN_TOKEN_LEN {
            return Err(Error::Invalid(format!(
                "a token must be at least {MIN_TOKEN_LEN} bytes"
            )));
        }
        let hash = TokenHash::of(token);
        let created_at = self.now();
        self.write(Space::System, |tx| {
            if let Scope::Tenants(tenants) = &new.scope {
                for &tenant in tenants {
                    if !tx.view.exists(&layout::tenant(tenant))? {
                        return Err(Error::NotFound(format!("{tenant}")));
                    }
                }
            }
            if tx.view.exists(&layout::credential_by_hash(&hash.0))? {
                return Err(Error::AlreadyExists("a credential with this token".into()));
            }
            let id = tx.allocate(RecordType::Credential)?;
            let record = stored::CredentialRecord {
                name: new.name.clone(),
                hash: hash.0.to_vec(),
                roles: new.roles.iter().map(|role| role.number()).collect(),
                all_tenants: new.scope == Scope::All,
                tenants: match &new.scope {
                    Scope::All => Vec::new(),
                    Scope::Tenants(tenants) => tenants.iter().map(|t| t.get()).collect(),
                },
                created_at,
            };
            tx.put(layout::credential(id), &record)?;
            tx.put(layout::credential_by_hash(&hash.0), &stored::IdRef { id })?;
            credential(id, record)
        })
    }

    /// Every credential, by id.
    pub fn credentials(&self) -> Result<Vec<Credential>> {
        let view = self.view(Space::System)?;
        view.scan(&layout::all_of(Space::System, RecordType::Credential))?
            .into_iter()
            .map(|(key, value)| {
                let mut reader = keys::KeyReader::new(&key);
                let (_, _) = (reader.space()?, reader.u64()?);
                credential(reader.u64()?, stored::decode(&value)?)
            })
            .collect()
    }

    /// Revokes the credential `id`: its token stops working. The last
    /// credential with `admin` over every tenant cannot be revoked, so
    /// that the server is never left without a way in.
    pub fn revoke_credential(&self, id: u64) -> Result<Credential> {
        self.write(Space::System, |tx| {
            let record = tx
                .view
                .get::<stored::CredentialRecord>(&layout::credential(id))?
                .ok_or_else(|| Error::NotFound(format!("credential {id}")))?;
            let revoked = credential(id, record)?;
            if full_admin(&revoked) {
                let others = tx
                    .view
                    .scan(&layout::all_of(Space::System, RecordType::Credential))?
                    .into_iter()
                    .filter_map(|(_, value)| stored::CredentialRecord::decode(&value[..]).ok())
                    .filter(|other| other.hash != revoked.hash.0)
                    .filter_map(|other| credential(0, other).ok())
                    .filter(full_admin)
                    .count();
                if others == 0 {
                    return Err(Error::Invalid(
                        "the last credential with admin over every tenant cannot be revoked".into(),
                    ));
                }
            }
            tx.delete(layout::credential(id))?;
            tx.delete(layout::credential_by_hash(&revoked.hash.0))?;
            Ok(revoked)
        })
    }

    /// Makes the first credential — every role, every tenant — if there is
    /// none: for `token` if given, otherwise for a new one, which it
    /// returns. Does nothing if any credential exists.
    pub fn bootstrap(&self, token: Option<&str>) -> Result<Option<(Credential, Option<String>)>> {
        if !self.credentials()?.is_empty() {
            return Ok(None);
        }
        let new = NewCredential {
            name: "first-admin".into(),
            roles: Role::ALL.into_iter().collect(),
            scope: Scope::All,
        };
        Ok(Some(match token {
            Some(token) => (self.create_credential_with_token(&new, token)?, None),
            None => {
                let (credential, token) = self.create_credential(&new)?;
                (credential, Some(token))
            }
        }))
    }
}

fn full_admin(credential: &Credential) -> bool {
    credential.has(Role::Admin) && credential.scope == Scope::All
}

fn credential(id: u64, record: stored::CredentialRecord) -> Result<Credential> {
    let corrupt = |what: &str| Error::Corruption(format!("credential {id}: {what}"));
    let hash: [u8; 32] = record
        .hash
        .try_into()
        .map_err(|_| corrupt("a hash that is not 32 bytes"))?;
    let roles = record
        .roles
        .iter()
        .map(|&number| Role::from_number(number).ok_or_else(|| corrupt("an unknown role")))
        .collect::<Result<_>>()?;
    let scope = if record.all_tenants {
        Scope::All
    } else {
        Scope::Tenants(
            record
                .tenants
                .iter()
                .map(|&id| TenantId::new(id).ok_or_else(|| corrupt("tenant 0")))
                .collect::<Result<_>>()?,
        )
    };
    Ok(Credential {
        id,
        name: record.name,
        roles,
        scope,
        hash: TokenHash(hash),
        created_at: record.created_at,
    })
}

/// A new token: `cdb_` and 32 random bytes in unpadded base64url.
fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| Error::Invalid(format!("no randomness for a token: {error}")))?;
    Ok(format!("cdb_{}", base64url(&bytes)))
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}
