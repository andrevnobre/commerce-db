//! Registered shapes, as the catalog keeps them (`docs/design.md` §14,
//! *Registering shapes*).
//!
//! A tenant's shapes live in its own space, at `(t, Shape, name)`: the
//! text in canonical form, the version of the registration — from a
//! counter of the tenant's, never reused — and what of the schema it
//! relies on. The catalog doesn't read the text; the `shapes` crate
//! compiles it. What the catalog does with the rest:
//!
//! - registering checks, in the same write, that every attribute and
//!   enum value the shape names still exists, so no rename slips between
//!   the check and the write;
//! - renaming an enum value a registered shape names is refused
//!   ([`Error::InUse`]): the shape would stop compiling.
//!
//! A write to a shape record changes [`Tag::Shape`](crate::Tag::Shape),
//! so registering again or dropping drops every kept answer of the shape.

use keys::TenantId;
use storage::{Snapshot, Storage};

use crate::catalog::{Catalog, Tx, check_name};
use crate::record::RecordType;
use crate::{Error, Result, layout, stored};

/// A shape to register: its text and what it relies on, as the checker
/// found them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeInput {
    /// The shape's name.
    pub name: String,
    /// Its text, in canonical form.
    pub text: String,
    /// The attributes it reads.
    pub attributes: Vec<String>,
    /// The enum values it writes, as (attribute, value).
    pub values: Vec<(String, String)>,
}

/// A registered shape, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeRecord {
    /// Its name.
    pub name: String,
    /// Its text, in canonical form.
    pub text: String,
    /// Its registration's number in the tenant: higher is later.
    pub version: u64,
    /// The attributes it reads.
    pub attributes: Vec<String>,
    /// The enum values it writes, as (attribute, value).
    pub values: Vec<(String, String)>,
    /// When it was registered, in seconds since the Unix epoch.
    pub registered_at: u64,
}

impl<S: Storage> Catalog<S> {
    /// Registers `shape` for `tenant`, replacing one of the same name, and
    /// returns its version. Fails with [`Error::Invalid`] if an attribute
    /// or enum value it names no longer exists.
    pub fn put_shape(&self, tenant: TenantId, shape: &ShapeInput) -> Result<u64> {
        check_name("shape name", &shape.name)?;
        let registered_at = self.now();
        self.write(tenant, |tx| {
            for attribute in &shape.attributes {
                if tx.view.attribute(attribute)?.is_none() {
                    return Err(Error::Invalid(format!(
                        "attribute {attribute:?} no longer exists"
                    )));
                }
            }
            for (attribute, value) in &shape.values {
                let Some((id, _)) = tx.view.attribute(attribute)? else {
                    return Err(Error::Invalid(format!(
                        "attribute {attribute:?} no longer exists"
                    )));
                };
                let tenant = tx.view.tenant();
                if !tx
                    .view
                    .exists(&layout::attribute_value_by_name(tenant, id, value))?
                {
                    return Err(Error::Invalid(format!(
                        "{value:?} is no longer a value of attribute {attribute:?}"
                    )));
                }
            }
            let version = tx.allocate(RecordType::ShapeVersion)?;
            let record = stored::ShapeRecord {
                text: shape.text.clone(),
                version,
                attributes: shape.attributes.clone(),
                values: shape
                    .values
                    .iter()
                    .flat_map(|(attribute, value)| [attribute.clone(), value.clone()])
                    .collect(),
                registered_at,
            };
            let tenant = tx.view.tenant();
            tx.put(layout::shape(tenant, &shape.name), &record)?;
            Ok(version)
        })
    }

    /// Drops `tenant`'s shape `name`. Fails with [`Error::NotFound`] if it
    /// has none by that name.
    pub fn drop_shape(&self, tenant: TenantId, name: &str) -> Result<()> {
        self.write(tenant, |tx| {
            let key = layout::shape(tenant, name);
            if !tx.view.exists(&key)? {
                return Err(Error::NotFound(format!("shape {name:?}")));
            }
            tx.delete(key)
        })
    }

    /// `tenant`'s shape `name`, if registered.
    pub fn shape(&self, tenant: TenantId, name: &str) -> Result<Option<ShapeRecord>> {
        let view = self.read(tenant)?;
        Ok(view
            .view
            .get::<stored::ShapeRecord>(&layout::shape(tenant, name))?
            .map(|record| from_stored(name.to_owned(), record)))
    }

    /// Every shape registered for `tenant`, by name.
    pub fn shapes(&self, tenant: TenantId) -> Result<Vec<ShapeRecord>> {
        let reader = self.read(tenant)?;
        all(&reader.view)
    }
}

fn all<Sn: Snapshot>(view: &crate::catalog::View<Sn>) -> Result<Vec<ShapeRecord>> {
    let tenant = view.tenant();
    view.scan(&layout::shapes(tenant))?
        .into_iter()
        .map(|(key, value)| {
            let mut reader = layout::reader_after(tenant, RecordType::Shape, &key)?;
            let name = reader.str()?;
            Ok(from_stored(name, stored::decode(&value)?))
        })
        .collect()
}

fn from_stored(name: String, record: stored::ShapeRecord) -> ShapeRecord {
    ShapeRecord {
        name,
        text: record.text,
        version: record.version,
        attributes: record.attributes,
        values: record
            .values
            .chunks(2)
            .filter_map(|pair| match pair {
                [attribute, value] => Some((attribute.clone(), value.clone())),
                _ => None,
            })
            .collect(),
        registered_at: record.registered_at,
    }
}

/// Fails with [`Error::InUse`] if a registered shape names `value` of
/// `attribute`.
pub(crate) fn check_value_unused<Sn: Snapshot>(
    tx: &Tx<'_, Sn>,
    attribute: &str,
    value: &str,
) -> Result<()> {
    for shape in all(&tx.view)? {
        if shape
            .values
            .iter()
            .any(|(a, v)| a == attribute && v == value)
        {
            return Err(Error::InUse(format!(
                "value {value:?} of attribute {attribute:?} is named by shape {:?}: \
                 register it again without the value, or drop it, first",
                shape.name
            )));
        }
    }
    Ok(())
}
