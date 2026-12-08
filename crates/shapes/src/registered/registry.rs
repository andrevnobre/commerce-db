//! A tenant's registered shapes: validated, registered, dropped, and
//! compiled from the node's own storage (`docs/design.md` §14,
//! *Registering shapes*).
//!
//! The catalog keeps each shape's text; the engine compiles it the first
//! time a tenant's shapes are needed after a start, and keeps the result
//! until this node registers or drops one of them. Nothing is asked of
//! another service on the way: a node answers its tenants' shapes from
//! what it stores, as it does their settings (static stability, §12).
//!
//! A shape that no longer compiles — the language refusing something it
//! once accepted, after an upgrade — stays registered and is reported
//! [`Registered::Broken`], with the problems, until it is registered
//! again or dropped. Its calls fail; the others work.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use catalog::{ShapeInput, ShapeRecord, TenantId};
use storage::Storage;

use super::{Definition, Refused, check};
use crate::{Engine, Error, Result};

/// A registered shape, as the engine has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registered {
    /// Compiled and callable.
    Ready {
        /// What it is.
        definition: Arc<Definition>,
        /// Its registration's version in the tenant.
        version: u64,
        /// When it was registered, in seconds since the Unix epoch.
        registered_at: u64,
    },
    /// Stored, but its text no longer compiles.
    Broken {
        /// Its name.
        name: String,
        /// Its text, as stored.
        text: String,
        /// Its registration's version in the tenant.
        version: u64,
        /// Why it doesn't compile.
        refused: Refused,
    },
}

impl Registered {
    /// Its name.
    pub fn name(&self) -> &str {
        match self {
            Registered::Ready { definition, .. } => &definition.name,
            Registered::Broken { name, .. } => name,
        }
    }

    /// Its registration's version.
    pub fn version(&self) -> u64 {
        match self {
            Registered::Ready { version, .. } | Registered::Broken { version, .. } => *version,
        }
    }
}

/// Every tenant's compiled shapes, as far as they were needed.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Each tenant's shapes, by name, once compiled.
    tenants: HashMap<TenantId, Arc<HashMap<String, Registered>>>,
    /// Counts each tenant's changes through this node: a compile that
    /// began before one is not kept.
    changes: HashMap<TenantId, u64>,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn forget(&self, tenant: TenantId) {
        let mut state = self.lock();
        state.tenants.remove(&tenant);
        *state.changes.entry(tenant).or_default() += 1;
    }
}

impl<S: Storage> Engine<S> {
    /// Checks `text` as a shape of `tenant`, against its schema now:
    /// what registering it would make, or why it would be refused. Writes
    /// nothing.
    pub fn validate_shape(&self, tenant: TenantId, text: &str) -> Result<Definition> {
        let catalog = self.catalog();
        check(text, &|name| catalog.attribute(tenant, name))
    }

    /// Registers `text` as a shape of `tenant`, replacing one of the same
    /// name, and returns it with its version. Its earlier version's kept
    /// answers are dropped. Refused as [`Engine::validate_shape`] would.
    pub fn register_shape(&self, tenant: TenantId, text: &str) -> Result<(Arc<Definition>, u64)> {
        let definition = self.validate_shape(tenant, text)?;
        let input = ShapeInput {
            name: definition.name.clone(),
            text: definition.text.clone(),
            attributes: definition.attributes.iter().cloned().collect(),
            values: definition.values.iter().cloned().collect(),
        };
        let version = self.catalog().put_shape(tenant, &input);
        // Even a failed write may have raced a change: compile again.
        self.registry.forget(tenant);
        Ok((Arc::new(definition), version?))
    }

    /// Drops `tenant`'s shape `name`, and its kept answers. Fails with
    /// [`catalog::Error::NotFound`] if it has none by that name.
    pub fn drop_shape(&self, tenant: TenantId, name: &str) -> Result<()> {
        let dropped = self.catalog().drop_shape(tenant, name);
        self.registry.forget(tenant);
        Ok(dropped?)
    }

    /// `tenant`'s registered shape `name`, if any.
    pub fn shape(&self, tenant: TenantId, name: &str) -> Result<Option<Registered>> {
        Ok(self.registered(tenant)?.get(name).cloned())
    }

    /// Every shape registered for `tenant`, by name.
    pub fn shapes(&self, tenant: TenantId) -> Result<Vec<Registered>> {
        let mut shapes: Vec<Registered> = self.registered(tenant)?.values().cloned().collect();
        shapes.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(shapes)
    }

    /// `tenant`'s shapes, compiled from its records if this node hasn't
    /// yet, or since its last change through it.
    fn registered(&self, tenant: TenantId) -> Result<Arc<HashMap<String, Registered>>> {
        let changes = {
            let state = self.registry.lock();
            if let Some(shapes) = state.tenants.get(&tenant) {
                return Ok(Arc::clone(shapes));
            }
            state.changes.get(&tenant).copied().unwrap_or_default()
        };
        let records = self.catalog().shapes(tenant)?;
        let mut shapes = HashMap::with_capacity(records.len());
        for record in records {
            let compiled = self.compile(tenant, record)?;
            shapes.insert(compiled.name().to_owned(), compiled);
        }
        let shapes = Arc::new(shapes);
        let mut state = self.registry.lock();
        if state.changes.get(&tenant).copied().unwrap_or_default() == changes {
            state.tenants.insert(tenant, Arc::clone(&shapes));
        }
        Ok(shapes)
    }

    fn compile(&self, tenant: TenantId, record: ShapeRecord) -> Result<Registered> {
        match self.validate_shape(tenant, &record.text) {
            Ok(definition) if definition.name == record.name => Ok(Registered::Ready {
                definition: Arc::new(definition),
                version: record.version,
                registered_at: record.registered_at,
            }),
            Ok(definition) => Err(Error::Catalog(catalog::Error::Corruption(format!(
                "shape {:?} is stored under the name {:?}",
                definition.name, record.name
            )))),
            Err(Error::Refused(refused)) => Ok(Registered::Broken {
                name: record.name,
                text: record.text,
                version: record.version,
                refused,
            }),
            Err(error) => Err(error),
        }
    }
}
