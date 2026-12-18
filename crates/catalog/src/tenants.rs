//! Tenants: their names, status and settings, and the node's config
//! version.
//!
//! A tenant's record lives in the system space, `(system, Tenant, id)`,
//! with its name, its status and the settings it was given. A setting not
//! given takes the node's default, which lives in the code that applies
//! it, never in the record: raising a default raises it for every tenant
//! that did not choose its own.
//!
//! Every change to a tenant record — creating it, changing its settings or
//! its status — takes the next **config version**, a counter in the system
//! space written in the same batch, and records it in the record. The node
//! reports the counter (`docs/design.md` §12, *Configuration propagation
//! must be versioned*). A change that changes nothing writes nothing and
//! takes no version, so the same desired settings can be sent again and
//! again. The decisions are in `docs/design.md` §14, *Tenant settings*.

use std::hash::Hasher;

use keys::{Space, TenantId};
use storage::Storage;

use crate::catalog::{Catalog, Tx, check_name};
use crate::record::RecordType;
use crate::{Error, History, Result, layout, stored};

/// The most answers a tenant may be given: a typo guard, well above any
/// sensible budget.
pub const MAX_ANSWERS_SETTING: u64 = 1_000_000;

/// The most bytes of answers a tenant may be given: 1 TiB, a typo guard.
pub const MAX_ANSWER_BYTES_SETTING: u64 = 1 << 40;

/// The highest write rate a tenant may be given, in operations a second.
pub const MAX_WRITE_RATE_SETTING: u64 = 1_000_000;

/// The most bytes a tenant may be given: 1 PiB, a typo guard.
pub const MAX_STORED_BYTES_SETTING: u64 = 1 << 50;

/// A tenant as the system space holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tenant {
    /// Its internal id.
    pub id: TenantId,
    /// The name requests use.
    pub name: String,
    /// Whether its calls are served.
    pub status: TenantStatus,
    /// The settings it was given; an unset one takes the node's default.
    pub settings: TenantSettings,
    /// The config version of its last change; 0 for a tenant not changed
    /// since before config versions existed.
    pub changed_at: u64,
}

/// Whether a tenant's calls are served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TenantStatus {
    /// Served.
    #[default]
    Active,
    /// Refused, with its data kept, until it is active again.
    Suspended,
}

/// A tenant's settings. `None` takes the node's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TenantSettings {
    /// Most answers it may keep, up to [`MAX_ANSWERS_SETTING`].
    pub max_answers: Option<u64>,
    /// Most bytes its kept answers may take, up to
    /// [`MAX_ANSWER_BYTES_SETTING`].
    pub max_answer_bytes: Option<u64>,
    /// Most write operations a second, from 1 to
    /// [`MAX_WRITE_RATE_SETTING`]: its write quota.
    pub max_write_rate: Option<u64>,
    /// Most bytes it may store, from 1 to [`MAX_STORED_BYTES_SETTING`]: its
    /// storage quota, as [`Catalog::stored_bytes`] counts.
    pub max_stored_bytes: Option<u64>,
}

impl<S: Storage> Catalog<S> {
    /// Creates a tenant and returns its id. Ids are never reused.
    pub fn create_tenant(&self, name: &str) -> Result<TenantId> {
        check_name("tenant name", name)?;
        self.write(Space::System, |tx| {
            if tx.view.exists(&layout::tenant_by_name(name))? {
                return Err(Error::AlreadyExists(format!("tenant {name:?}")));
            }
            let id =
                TenantId::new(tx.allocate(RecordType::Tenant)?).expect("ids are allocated from 1");
            let record = stored::TenantRecord {
                name: name.to_owned(),
                status: stored::TenantStatus::Active.into(),
                max_answers: None,
                changed_at: tx.allocate(RecordType::ConfigVersion)?,
                max_write_rate: None,
                max_stored_bytes: None,
                max_answer_bytes: None,
                index_format: stored::INDEX_FORMAT,
            };
            tx.put(layout::tenant(id), &record)?;
            tx.put(
                layout::tenant_by_name(name),
                &stored::IdRef { id: id.get() },
            )?;
            Ok(id)
        })
    }

    /// The id of the tenant named `name`.
    pub fn tenant(&self, name: &str) -> Result<Option<TenantId>> {
        let view = self.view(Space::System)?;
        let Some(found) = view.get::<stored::IdRef>(&layout::tenant_by_name(name))? else {
            return Ok(None);
        };
        TenantId::new(found.id)
            .map(Some)
            .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has id 0")))
    }

    /// Refuses a database with a tenant whose index has an older layout
    /// than this version reads (#139): its data must be loaded again.
    /// The server checks this when it opens a directory.
    pub fn check_index_format(&self) -> Result<()> {
        let view = self.view(Space::System)?;
        for (name, id) in self.tenants()? {
            let record = view
                .get::<stored::TenantRecord>(&layout::tenant(id))?
                .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has no record")))?;
            if record.index_format != stored::INDEX_FORMAT {
                return Err(Error::Invalid(format!(
                    "tenant {name:?} was written by an older version (index format {}, \
                     this one reads {}): its range bands changed in #139; \
                     load the data again into a new data directory",
                    record.index_format,
                    stored::INDEX_FORMAT
                )));
            }
        }
        Ok(())
    }

    /// The tenant named `name`: its status and settings.
    pub fn tenant_record(&self, name: &str) -> Result<Option<Tenant>> {
        let view = self.view(Space::System)?;
        let Some(found) = view.get::<stored::IdRef>(&layout::tenant_by_name(name))? else {
            return Ok(None);
        };
        let id = TenantId::new(found.id)
            .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has id 0")))?;
        let record = view
            .get::<stored::TenantRecord>(&layout::tenant(id))?
            .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has no record")))?;
        tenant(id, record).map(Some)
    }

    /// Replaces every setting of the tenant named `name` with `settings`:
    /// one left unset goes back to the node's default. Settings equal to
    /// the current ones change nothing and take no config version.
    pub fn set_tenant_settings(&self, name: &str, settings: TenantSettings) -> Result<Tenant> {
        if let Some(max) = settings.max_answers
            && max > MAX_ANSWERS_SETTING
        {
            return Err(Error::Invalid(format!(
                "max_answers must be at most {MAX_ANSWERS_SETTING}, got {max}"
            )));
        }
        if let Some(max) = settings.max_answer_bytes
            && max > MAX_ANSWER_BYTES_SETTING
        {
            return Err(Error::Invalid(format!(
                "max_answer_bytes must be at most {MAX_ANSWER_BYTES_SETTING}, got {max}"
            )));
        }
        for (setting, value, most) in [
            (
                "max_write_rate",
                settings.max_write_rate,
                MAX_WRITE_RATE_SETTING,
            ),
            (
                "max_stored_bytes",
                settings.max_stored_bytes,
                MAX_STORED_BYTES_SETTING,
            ),
        ] {
            if let Some(value) = value
                && !(1..=most).contains(&value)
            {
                return Err(Error::Invalid(format!(
                    "{setting} must be from 1 to {most}, got {value}"
                )));
            }
        }
        self.change_tenant(name, |record| {
            record.max_answers = settings.max_answers;
            record.max_answer_bytes = settings.max_answer_bytes;
            record.max_write_rate = settings.max_write_rate;
            record.max_stored_bytes = settings.max_stored_bytes;
        })
    }

    /// Sets the status of the tenant named `name`. The status it already
    /// has changes nothing and takes no config version.
    pub fn set_tenant_status(&self, name: &str, status: TenantStatus) -> Result<Tenant> {
        self.change_tenant(name, |record| {
            record.status = match status {
                TenantStatus::Active => stored::TenantStatus::Active,
                TenantStatus::Suspended => stored::TenantStatus::Suspended,
            }
            .into();
        })
    }

    /// About how many bytes `tenant`'s data takes in storage: its key
    /// range, as [`Storage::approximate_size`] counts it — older versions
    /// not yet compacted away included, and off by a block at each end of
    /// the range per table. What a storage quota counts. Reads no data.
    pub fn stored_bytes(&self, tenant: TenantId) -> Result<u64> {
        Ok(self
            .storage()
            .approximate_size(&storage::KeyRange::prefix(layout::tenant_space(tenant)))?)
    }

    /// The node's config version: how many changes to tenant records it
    /// has made. 0 before the first.
    pub fn config_version(&self) -> Result<u64> {
        let view = self.view(Space::System)?;
        let counter = view.get::<stored::Counter>(&layout::id_counter(
            Space::System,
            RecordType::ConfigVersion,
        ))?;
        Ok(counter.map_or(0, |counter| counter.next.saturating_sub(1)))
    }

    /// The history `tenant`'s versions carry: a SipHash of its id, keyed
    /// with a secret made at random once per database. It names the
    /// tenant without revealing its id — ids count up, and would tell a
    /// tenant how many were created before it — and tells a version from
    /// another tenant or another database apart from one not yet visible.
    pub fn history(&self, tenant: TenantId) -> Result<History> {
        let secret = self.secret()?;
        // SipHash-2-4, a fixed algorithm: the std type is deprecated only
        // in favour of the randomly keyed hasher, which this must not be.
        #[expect(deprecated, reason = "a stable keyed SipHash")]
        let mut hasher = std::hash::SipHasher::new_with_keys(secret.k0, secret.k1);
        hasher.write(&tenant.get().to_le_bytes());
        Ok(History(hasher.finish()))
    }

    /// The database's secret, made and stored on first use.
    fn secret(&self) -> Result<stored::DatabaseSecret> {
        if let Some(secret) = self.secret.get() {
            return Ok(secret.clone());
        }
        let secret = self.write(Space::System, |tx| {
            if let Some(secret) = tx.view.get::<stored::DatabaseSecret>(&layout::database())? {
                return Ok(secret);
            }
            let secret = stored::DatabaseSecret {
                k0: random()?,
                k1: random()?,
            };
            tx.put(layout::database(), &secret)?;
            Ok(secret)
        })?;
        Ok(self.secret.get_or_init(|| secret).clone())
    }

    /// Replaces the database's secret with a new one, so that a version
    /// from before this call is refused rather than waited for. A restored
    /// copy calls it before it serves anything: the original may have gone on
    /// past the backup, and its versions must not be taken as the copy's.
    pub fn renew_secret(&mut self) -> Result<()> {
        self.write(Space::System, |tx| {
            let secret = stored::DatabaseSecret {
                k0: random()?,
                k1: random()?,
            };
            tx.put(layout::database(), &secret)
        })?;
        self.secret.take();
        Ok(())
    }

    /// Applies `change` to the record of the tenant named `name`, under the
    /// system space's write lock, and stores it at the next config version
    /// if it changed.
    fn change_tenant(
        &self,
        name: &str,
        change: impl FnOnce(&mut stored::TenantRecord),
    ) -> Result<Tenant> {
        self.write(Space::System, |tx| {
            let (id, before) = record_of(tx, name)?;
            let mut after = before.clone();
            change(&mut after);
            if after == before {
                return tenant(id, before);
            }
            after.changed_at = tx.allocate(RecordType::ConfigVersion)?;
            tx.put(layout::tenant(id), &after)?;
            tenant(id, after)
        })
    }
}

/// The id and record of the tenant named `name`, as `tx` sees them.
fn record_of<Sn: storage::Snapshot>(
    tx: &Tx<'_, Sn>,
    name: &str,
) -> Result<(TenantId, stored::TenantRecord)> {
    let found = tx
        .view
        .get::<stored::IdRef>(&layout::tenant_by_name(name))?
        .ok_or_else(|| Error::NotFound(format!("tenant {name:?}")))?;
    let id = TenantId::new(found.id)
        .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has id 0")))?;
    let record = tx
        .view
        .get::<stored::TenantRecord>(&layout::tenant(id))?
        .ok_or_else(|| Error::Corruption(format!("tenant {name:?} has no record")))?;
    Ok((id, record))
}

fn tenant(id: TenantId, record: stored::TenantRecord) -> Result<Tenant> {
    let status = match stored::TenantStatus::try_from(record.status) {
        Ok(stored::TenantStatus::Active) => TenantStatus::Active,
        Ok(stored::TenantStatus::Suspended) => TenantStatus::Suspended,
        Err(_) => {
            return Err(Error::Corruption(format!(
                "tenant {:?} has status {}",
                record.name, record.status
            )));
        }
    };
    Ok(Tenant {
        id,
        name: record.name,
        status,
        settings: TenantSettings {
            max_answers: record.max_answers,
            max_answer_bytes: record.max_answer_bytes,
            max_write_rate: record.max_write_rate,
            max_stored_bytes: record.max_stored_bytes,
        },
        changed_at: record.changed_at,
    })
}

/// 64 random bits from the operating system.
fn random() -> Result<u64> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|error| Error::Invalid(format!("no randomness for a secret: {error}")))?;
    Ok(u64::from_le_bytes(bytes))
}
