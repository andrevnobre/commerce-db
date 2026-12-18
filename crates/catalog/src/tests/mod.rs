mod backup;
mod behaviour;
mod credentials;
mod facets;
mod import;
mod index;
mod inspect;
mod invariants;
mod layout;
mod overlay;
mod random;
mod ranges;
mod requests;
mod search;
mod shapes;
mod tags;
mod terms;

use std::collections::BTreeSet;

use keys::TenantId;
use storage::MemoryStorage;

use crate::model::*;
use crate::{Catalog, Error};

pub(crate) use invariants::check;

pub(crate) fn tenant(id: u64) -> TenantId {
    TenantId::new(id).unwrap()
}

/// A catalog with tenant "acme", a small attribute schema and the category
/// tree roupas > masculino > camisetas.
pub(crate) fn fixture() -> (Catalog<MemoryStorage>, TenantId) {
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("acme").unwrap();
    schema(&catalog, t);
    category(&catalog, t, "roupas", None, 10);
    category(&catalog, t, "masculino", Some("roupas"), 10);
    category(&catalog, t, "camisetas", Some("masculino"), 10);
    (catalog, t)
}

pub(crate) fn schema<S: storage::Storage>(catalog: &Catalog<S>, t: TenantId) {
    catalog
        .define_attribute(t, "size", AttributeKind::Enum)
        .unwrap();
    for size in ["P", "M", "G"] {
        catalog.add_enum_value(t, "size", size).unwrap();
    }
    catalog
        .define_attribute(t, "material", AttributeKind::EnumSet)
        .unwrap();
    for material in ["cotton", "polyester"] {
        catalog.add_enum_value(t, "material", material).unwrap();
    }
    catalog
        .define_attribute(t, "weight", AttributeKind::Integer { scale: 2 })
        .unwrap();
    catalog
        .define_attribute(t, "vegan", AttributeKind::Bool)
        .unwrap();
    catalog
        .define_attribute(t, "care", AttributeKind::Text)
        .unwrap();
}

pub(crate) fn category<S: storage::Storage>(
    catalog: &Catalog<S>,
    t: TenantId,
    id: &str,
    parent: Option<&str>,
    rank: u64,
) {
    catalog
        .put_category(
            t,
            &CategoryInput {
                external_id: id.into(),
                name: id.to_uppercase(),
                slug: id.into(),
                parent: parent.map(Into::into),
                rank,
            },
        )
        .unwrap();
}

pub(crate) fn brl(amount_minor: u64) -> Price {
    Price {
        amount_minor,
        currency: "BRL".into(),
    }
}

/// A t-shirt with one variant per size, SKUs `<id>-<size>`.
pub(crate) fn tshirt(id: &str, sizes: &[&str]) -> ProductInput {
    ProductInput {
        external_id: id.into(),
        status: Status::Active,
        title: format!("T-shirt {id}"),
        description: String::new(),
        attributes: Attributes::from([
            (
                "material".into(),
                AttributeValue::EnumSet(BTreeSet::from(["cotton".into()])),
            ),
            ("vegan".into(), AttributeValue::Bool(true)),
        ]),
        variants: sizes
            .iter()
            .map(|size| VariantInput {
                external_id: format!("{id}-{size}"),
                attributes: Attributes::from([(
                    "size".into(),
                    AttributeValue::Enum((*size).into()),
                )]),
                price: Some(brl(4990)),
            })
            .collect(),
    }
}

pub(crate) fn is_invalid<T: std::fmt::Debug>(result: crate::Result<T>) -> bool {
    matches!(result, Err(Error::Invalid(_)))
}
