//! Per-tenant attribute schemas, and converting attribute values between
//! names and stored ids.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use keys::TenantId;
use storage::{Snapshot, Storage};

use crate::catalog::{Reader, Tx, View, check_name};
use crate::model::{AttributeDef, AttributeKind, AttributeValue, Attributes, MAX_SCALE};
use crate::record::RecordType;
use crate::{Catalog, Error, Result, layout, stored};

impl<S: Storage> Catalog<S> {
    /// Declares an attribute. Declaring it again with the same kind does
    /// nothing; with another kind it fails, because a type change would
    /// strand the values already written.
    pub fn define_attribute(
        &self,
        tenant: TenantId,
        name: &str,
        kind: AttributeKind,
    ) -> Result<()> {
        self.write(tenant, |tx| define_attribute(tx, name, kind))
    }

    /// Adds a value to an enum or enum set attribute. Adding one that exists
    /// does nothing.
    pub fn add_enum_value(&self, tenant: TenantId, attribute: &str, value: &str) -> Result<()> {
        self.write(tenant, |tx| add_enum_value(tx, attribute, value))
    }

    /// Renames an enum value. Products keep it: they store its id.
    pub fn rename_enum_value(
        &self,
        tenant: TenantId,
        attribute: &str,
        from: &str,
        to: &str,
    ) -> Result<()> {
        self.write(tenant, |tx| rename_enum_value(tx, attribute, from, to))
    }

    /// The attribute named `name`, with its enum values.
    pub fn attribute(&self, tenant: TenantId, name: &str) -> Result<Option<AttributeDef>> {
        self.read(tenant)?.attribute(name)
    }
}

impl<Sn: Snapshot> Reader<Sn> {
    /// Every attribute of the tenant, by name, with its enum values: its
    /// schema.
    pub fn attributes(&self) -> Result<Vec<AttributeDef>> {
        let tenant = self.view.tenant();
        let names: Vec<String> = self
            .view
            .scan(&layout::all_of(tenant, RecordType::AttributeByName))?
            .into_iter()
            .map(|(key, _)| {
                Ok(layout::reader_after(tenant, RecordType::AttributeByName, &key)?.str()?)
            })
            .collect::<Result<_>>()?;
        let mut defs = Vec::with_capacity(names.len());
        for name in names {
            if let Some(def) = self.attribute(&name)? {
                defs.push(def);
            }
        }
        Ok(defs)
    }

    /// The attribute named `name`, with its enum values.
    pub fn attribute(&self, name: &str) -> Result<Option<AttributeDef>> {
        let view = &self.view;
        let tenant = view.tenant();
        let Some((id, def)) = view.attribute(name)? else {
            return Ok(None);
        };
        let values = view
            .scan(&layout::attribute_values(tenant, id))?
            .into_iter()
            .map(|(_, value)| Ok(stored::decode::<stored::Name>(&value)?.name))
            .collect::<Result<_>>()?;
        Ok(Some(AttributeDef {
            name: def.name.clone(),
            kind: kind_of(&def)?,
            values,
        }))
    }
}

pub(crate) fn define_attribute<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    name: &str,
    kind: AttributeKind,
) -> Result<()> {
    let tenant = tx.view.tenant();
    check_name("attribute name", name)?;
    if let AttributeKind::Integer { scale } = kind
        && scale > MAX_SCALE
    {
        return Err(Error::Invalid(format!(
            "scale {scale} is above {MAX_SCALE}"
        )));
    }
    if let Some((_, existing)) = tx.view.attribute(name)? {
        return if kind_of(&existing)? == kind {
            Ok(())
        } else {
            Err(Error::Invalid(format!(
                "attribute {name:?} is already {:?}; attribute types cannot change",
                kind_of(&existing)?
            )))
        };
    }
    let id = tx.allocate(RecordType::Attribute)?;
    let (stored_kind, scale) = match kind {
        AttributeKind::Enum => (stored::AttributeKind::Enum, 0),
        AttributeKind::EnumSet => (stored::AttributeKind::EnumSet, 0),
        AttributeKind::Integer { scale } => (stored::AttributeKind::Integer, scale),
        AttributeKind::Bool => (stored::AttributeKind::Bool, 0),
        AttributeKind::Text => (stored::AttributeKind::Text, 0),
    };
    tx.put(
        layout::attribute(tenant, id),
        &stored::Attribute {
            name: name.to_owned(),
            kind: stored_kind.into(),
            scale,
            next_value: 1,
        },
    )?;
    tx.put(
        layout::attribute_by_name(tenant, name),
        &stored::IdRef { id },
    )
}

pub(crate) fn add_enum_value<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    attribute: &str,
    value: &str,
) -> Result<()> {
    let tenant = tx.view.tenant();
    check_name("enum value", value)?;
    let (id, mut def) = tx.view.enum_attribute(attribute)?;
    if tx
        .view
        .exists(&layout::attribute_value_by_name(tenant, id, value))?
    {
        return Ok(());
    }
    let value_id = def.next_value;
    def.next_value += 1;
    tx.put(layout::attribute(tenant, id), &def)?;
    tx.put(
        layout::attribute_value(tenant, id, value_id),
        &stored::Name {
            name: value.to_owned(),
        },
    )?;
    tx.put(
        layout::attribute_value_by_name(tenant, id, value),
        &stored::IdRef { id: value_id },
    )
}

pub(crate) fn rename_enum_value<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    attribute: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    let tenant = tx.view.tenant();
    check_name("enum value", to)?;
    let (id, _) = tx.view.enum_attribute(attribute)?;
    let value_id = tx.view.enum_value(id, attribute, from)?;
    crate::shapes::check_value_unused(tx, attribute, from)?;
    if tx
        .view
        .exists(&layout::attribute_value_by_name(tenant, id, to))?
    {
        return Err(Error::AlreadyExists(format!(
            "value {to:?} of attribute {attribute:?}"
        )));
    }
    tx.delete(layout::attribute_value_by_name(tenant, id, from))?;
    tx.put(
        layout::attribute_value_by_name(tenant, id, to),
        &stored::IdRef { id: value_id },
    )?;
    tx.put(
        layout::attribute_value(tenant, id, value_id),
        &stored::Name {
            name: to.to_owned(),
        },
    )
}

pub(crate) fn kind_of(def: &stored::Attribute) -> Result<AttributeKind> {
    Ok(match def.kind() {
        stored::AttributeKind::Enum => AttributeKind::Enum,
        stored::AttributeKind::EnumSet => AttributeKind::EnumSet,
        stored::AttributeKind::Integer => AttributeKind::Integer { scale: def.scale },
        stored::AttributeKind::Bool => AttributeKind::Bool,
        stored::AttributeKind::Text => AttributeKind::Text,
        stored::AttributeKind::Unknown => {
            return Err(Error::Corruption(format!(
                "attribute {:?} has unknown kind {}",
                def.name, def.kind
            )));
        }
    })
}

impl<Sn: Snapshot> View<Sn> {
    pub(crate) fn attribute(&self, name: &str) -> Result<Option<(u64, stored::Attribute)>> {
        let tenant = self.tenant();
        let Some(found) = self.get::<stored::IdRef>(&layout::attribute_by_name(tenant, name))?
        else {
            return Ok(None);
        };
        let def = self
            .get(&layout::attribute(tenant, found.id))?
            .ok_or_else(|| dangling("attribute", name))?;
        Ok(Some((found.id, def)))
    }

    fn enum_attribute(&self, name: &str) -> Result<(u64, stored::Attribute)> {
        let (id, def) = self
            .attribute(name)?
            .ok_or_else(|| Error::NotFound(format!("attribute {name:?}")))?;
        match def.kind() {
            stored::AttributeKind::Enum | stored::AttributeKind::EnumSet => Ok((id, def)),
            _ => Err(Error::Invalid(format!("attribute {name:?} is not an enum"))),
        }
    }

    fn enum_value(&self, attribute_id: u64, attribute: &str, value: &str) -> Result<u64> {
        let key = layout::attribute_value_by_name(self.tenant(), attribute_id, value);
        self.get::<stored::IdRef>(&key)?
            .map(|found| found.id)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "{value:?} is not a declared value of attribute {attribute:?}"
                ))
            })
    }

    /// Checks `attributes` against the tenant's schema and converts names to
    /// ids.
    pub(crate) fn resolve_attributes(
        &self,
        attributes: &Attributes,
    ) -> Result<BTreeMap<u64, stored::AttributeValue>> {
        let mut resolved = BTreeMap::new();
        for (name, value) in attributes {
            let (id, def) = self
                .attribute(name)?
                .ok_or_else(|| Error::Invalid(format!("attribute {name:?} is not defined")))?;
            let kind = kind_of(&def)?;
            let stored = match (kind, value) {
                (AttributeKind::Enum, AttributeValue::Enum(value)) => {
                    stored::Value::Enum(self.enum_value(id, name, value)?)
                }
                (AttributeKind::EnumSet, AttributeValue::EnumSet(values)) => {
                    let ids: BTreeSet<u64> = values
                        .iter()
                        .map(|value| self.enum_value(id, name, value))
                        .collect::<Result<_>>()?;
                    stored::Value::EnumSet(stored::EnumSet {
                        values: ids.into_iter().collect(),
                    })
                }
                (AttributeKind::Integer { .. }, &AttributeValue::Integer(value)) => {
                    stored::Value::Integer(value)
                }
                (AttributeKind::Bool, &AttributeValue::Bool(value)) => stored::Value::Bool(value),
                (AttributeKind::Text, AttributeValue::Text(value)) => {
                    stored::Value::Text(value.clone())
                }
                (kind, _) => {
                    return Err(Error::Invalid(format!(
                        "attribute {name:?} is {kind:?}; got {value:?}"
                    )));
                }
            };
            resolved.insert(
                id,
                stored::AttributeValue {
                    value: Some(stored),
                },
            );
        }
        Ok(resolved)
    }
}

/// Converts stored attribute values back to names, remembering the names it
/// looked up so that a product with many variants reads each once.
#[derive(Default)]
pub(crate) struct AttributeNames {
    attributes: HashMap<u64, String>,
    values: HashMap<(u64, u64), String>,
}

impl AttributeNames {
    pub(crate) fn names<Sn: Snapshot>(
        &mut self,
        view: &View<Sn>,
        stored: &BTreeMap<u64, stored::AttributeValue>,
    ) -> Result<Attributes> {
        let mut attributes = Attributes::new();
        for (&id, value) in stored {
            let name = self.attribute(view, id)?;
            let value = match &value.value {
                Some(stored::Value::Enum(value)) => {
                    AttributeValue::Enum(self.value(view, id, *value)?)
                }
                Some(stored::Value::EnumSet(set)) => AttributeValue::EnumSet(
                    set.values
                        .iter()
                        .map(|&value| self.value(view, id, value))
                        .collect::<Result<_>>()?,
                ),
                Some(stored::Value::Integer(value)) => AttributeValue::Integer(*value),
                Some(stored::Value::Bool(value)) => AttributeValue::Bool(*value),
                Some(stored::Value::Text(value)) => AttributeValue::Text(value.clone()),
                None => {
                    return Err(Error::Corruption(format!(
                        "attribute {name:?} has no value"
                    )));
                }
            };
            attributes.insert(name, value);
        }
        Ok(attributes)
    }

    fn attribute<Sn: Snapshot>(&mut self, view: &View<Sn>, id: u64) -> Result<String> {
        if let Some(name) = self.attributes.get(&id) {
            return Ok(name.clone());
        }
        let def: stored::Attribute = view
            .get(&layout::attribute(view.tenant(), id))?
            .ok_or_else(|| dangling("attribute id", &id.to_string()))?;
        self.attributes.insert(id, def.name.clone());
        Ok(def.name)
    }

    fn value<Sn: Snapshot>(
        &mut self,
        view: &View<Sn>,
        attribute: u64,
        value: u64,
    ) -> Result<String> {
        if let Some(name) = self.values.get(&(attribute, value)) {
            return Ok(name.clone());
        }
        let name = view
            .get::<stored::Name>(&layout::attribute_value(view.tenant(), attribute, value))?
            .ok_or_else(|| dangling("enum value id", &value.to_string()))?
            .name;
        self.values.insert((attribute, value), name.clone());
        Ok(name)
    }
}

/// An index entry or reference that points to a record that is not there.
pub(crate) fn dangling(what: &str, name: &str) -> Error {
    Error::Corruption(format!("{what} {name:?} points to a missing record"))
}
