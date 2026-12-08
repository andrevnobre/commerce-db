//! Registered shapes as the catalog keeps them (#104).

use super::*;
use crate::{ShapeInput, ShapeRecord};

fn input(name: &str, values: &[(&str, &str)]) -> ShapeInput {
    ShapeInput {
        name: name.into(),
        text: format!("DEFINE SHAPE {name} () AS …"),
        attributes: values.iter().map(|(a, _)| (*a).to_owned()).collect(),
        values: values
            .iter()
            .map(|(a, v)| ((*a).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

#[test]
fn shapes_are_kept_listed_and_dropped() {
    let (catalog, t) = fixture();
    assert_eq!(catalog.shapes(t).unwrap(), vec![]);
    let first = catalog
        .put_shape(t, &input("small", &[("size", "P")]))
        .unwrap();
    let other = catalog
        .put_shape(t, &input("cotton", &[("material", "cotton")]))
        .unwrap();
    assert!(other > first);

    let small = catalog.shape(t, "small").unwrap().unwrap();
    assert_eq!(
        small,
        ShapeRecord {
            name: "small".into(),
            text: "DEFINE SHAPE small () AS …".into(),
            version: first,
            attributes: vec!["size".into()],
            values: vec![("size".into(), "P".into())],
            registered_at: small.registered_at,
        }
    );
    let names: Vec<_> = catalog
        .shapes(t)
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["cotton", "small"]);

    // Registering again replaces it, with a later version; versions are
    // never reused, even after a drop.
    let again = catalog.put_shape(t, &input("small", &[])).unwrap();
    assert!(again > other);
    catalog.drop_shape(t, "small").unwrap();
    assert_eq!(catalog.shape(t, "small").unwrap(), None);
    assert!(matches!(
        catalog.drop_shape(t, "small"),
        Err(Error::NotFound(_))
    ));
    let after_drop = catalog.put_shape(t, &input("small", &[])).unwrap();
    assert!(after_drop > again);

    // Another tenant's shapes are its own.
    let other_tenant = catalog.create_tenant("other").unwrap();
    assert_eq!(catalog.shapes(other_tenant).unwrap(), vec![]);
}

#[test]
fn what_a_shape_names_must_exist_when_it_is_stored() {
    let (catalog, t) = fixture();
    let missing = catalog.put_shape(t, &input("s", &[("size", "XXL")]));
    assert!(matches!(missing, Err(Error::Invalid(m)) if m.contains("no longer a value")));
    let missing = catalog.put_shape(t, &input("s", &[("colour", "red")]));
    assert!(matches!(missing, Err(Error::Invalid(m)) if m.contains("no longer exists")));
    assert_eq!(catalog.shapes(t).unwrap(), vec![]);
}

#[test]
fn a_value_a_shape_names_cannot_be_renamed() {
    let (catalog, t) = fixture();
    catalog
        .put_shape(t, &input("small", &[("size", "P")]))
        .unwrap();
    let refused = catalog.rename_enum_value(t, "size", "P", "PP");
    assert!(
        matches!(&refused, Err(Error::InUse(m)) if m.contains("shape \"small\"")),
        "{refused:?}"
    );
    // Other values rename as before; after a drop, this one does too.
    catalog.rename_enum_value(t, "size", "M", "MM").unwrap();
    catalog.drop_shape(t, "small").unwrap();
    catalog.rename_enum_value(t, "size", "P", "PP").unwrap();
}
