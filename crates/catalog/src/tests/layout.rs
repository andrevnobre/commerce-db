//! Pins the on-disk format: record and part numbers, key bytes, value bytes.
//!
//! A failure here means a change to what is already on disk. If that is
//! what you meant, it needs a new record type or tag instead (see
//! `src/record.rs`), not an edit to these tests.

use std::collections::BTreeMap;

use prost::Message;

use crate::index::PostingKey;
use crate::layout::{self, ProductKey};
use crate::ranges::{Currency, Field};
use crate::record::{Family, Part, RESERVED, RecordType, TextField};
use crate::stored;
use crate::terms::TermKey;

use super::tenant;

#[test]
fn record_type_numbers_never_change() {
    let pinned = [
        (RecordType::Tenant, 1),
        (RecordType::TenantByName, 2),
        (RecordType::IdCounter, 3),
        (RecordType::Product, 4),
        (RecordType::ProductByExternalId, 5),
        (RecordType::VariantByExternalId, 6),
        (RecordType::Category, 7),
        (RecordType::CategoryByExternalId, 8),
        (RecordType::CategoryTree, 9),
        (RecordType::CategoryChildren, 10),
        (RecordType::CategoryMembers, 11),
        (RecordType::RelatedToRev, 12),
        (RecordType::Attribute, 13),
        (RecordType::AttributeByName, 14),
        (RecordType::AttributeValueByName, 15),
        (RecordType::Idempotency, 16),
        (RecordType::IdempotencyByTime, 17),
        (RecordType::Postings, 18),
        (RecordType::Documents, 19),
        (RecordType::Ranges, 20),
        (RecordType::ValueTerms, 21),
        (RecordType::ConfigVersion, 22),
        (RecordType::WriteVersion, 23),
        (RecordType::Database, 24),
        (RecordType::Credential, 25),
        (RecordType::CredentialByHash, 26),
        (RecordType::Shape, 27),
        (RecordType::ShapeVersion, 28),
    ];
    assert_eq!(pinned.len(), RecordType::ALL.len());
    for (record, number) in pinned {
        assert_eq!(record.number(), number, "{record:?}");
        assert_eq!(RecordType::try_from(number), Ok(record));
    }
}

#[test]
fn part_numbers_never_change() {
    let pinned = [
        (Part::Variant, 1),
        (Part::Price, 2),
        (Part::Stock, 3),
        (Part::Category, 4),
        (Part::Related, 5),
        (Part::Value, 6),
        (Part::Availability, 7),
    ];
    assert_eq!(pinned.len(), Part::ALL.len());
    for (part, number) in pinned {
        assert_eq!(part.number(), number, "{part:?}");
        assert_eq!(Part::try_from(number), Ok(part));
    }
}

#[test]
fn posting_family_numbers_never_change() {
    let pinned = [
        (Family::Active, 1),
        (Family::Purchasable, 2),
        (Family::Value, 3),
        (Family::Price, 4),
        (Family::Integer, 5),
        (Family::Category, 6),
        (Family::Term, 7),
    ];
    assert_eq!(pinned.len(), Family::ALL.len());
    for (family, number) in pinned {
        assert_eq!(family.number(), number, "{family:?}");
        assert_eq!(Family::try_from(number), Ok(family));
    }
    assert!(Family::try_from(0).is_err());
}

#[test]
fn text_field_numbers_never_change() {
    let pinned = [
        (TextField::Title, 1),
        (TextField::Description, 2),
        (TextField::Text, 3),
        (TextField::Sku, 4),
    ];
    assert_eq!(pinned.len(), TextField::ALL.len());
    for (field, number) in pinned {
        assert_eq!(field.number(), number, "{field:?}");
        assert_eq!(TextField::try_from(number), Ok(field));
    }
}

#[test]
fn index_keys_have_pinned_bytes() {
    let t = tenant(7);
    assert_eq!(
        layout::posting(t, &PostingKey::Active, 0),
        [0x01, 0x07, 0x01, 0x12, 0x01, 0x01, 0x00]
    );
    assert_eq!(
        layout::posting(t, &PostingKey::Purchasable, 1),
        [0x01, 0x07, 0x01, 0x12, 0x01, 0x02, 0x01, 0x01]
    );
    let value = PostingKey::Value {
        attribute: 3,
        value: 7,
    };
    let key = layout::posting(t, &value, 2);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x12, 0x01, 0x03, 0x01, 0x03, 0x01, 0x07, 0x01, 0x02
        ]
    );
    assert_eq!(layout::decode_posting(t, &key).unwrap(), (value, 2));
    assert_eq!(
        layout::documents(t, 5),
        [0x01, 0x07, 0x01, 0x13, 0x01, 0x05]
    );

    let category = PostingKey::Category { category: 9 };
    let key = layout::posting(t, &category, 0);
    assert_eq!(key, [0x01, 0x07, 0x01, 0x12, 0x01, 0x06, 0x01, 0x09, 0x00]);
    assert_eq!(layout::decode_posting(t, &key).unwrap(), (category, 0));

    // Terms: the analyzer's version, the term as a string, the field.
    let term = TermKey {
        field: TextField::Title,
        term: "cami".into(),
    };
    let key = layout::term_posting(t, &term, 0);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x12, 0x01, 0x07, 0x01, 0x01, 0x63, 0x61, 0x6D, 0x69, 0x00, 0x01,
            0x01, 0x01, 0x00
        ]
    );
    assert_eq!(layout::decode_term_posting(t, &key).unwrap(), (term, 0));
    let key = layout::value_term(t, "azul", 3, 2);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x15, 0x01, 0x01, 0x61, 0x7A, 0x75, 0x6C, 0x00, 0x01, 0x01, 0x03,
            0x01, 0x02
        ]
    );
    assert_eq!(
        layout::decode_value_term(t, &key).unwrap(),
        ("azul".into(), 3, 2)
    );

    // Bands and values: "BRL" as a string, integers signed.
    let brl = Field::Price {
        currency: Currency::new("BRL").unwrap(),
    };
    let weight = Field::Integer { attribute: 4 };
    let band = PostingKey::Band {
        field: brl,
        band: 11,
    };
    let key = layout::posting(t, &band, 0);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x12, 0x01, 0x04, 0x42, 0x52, 0x4C, 0x00, 0x01, 0x00, 0x09, 0x0B,
            0x00
        ]
    );
    assert_eq!(layout::decode_posting(t, &key).unwrap(), (band, 0));
    // A wide band: level 1 after the field, then the band.
    let wide = PostingKey::Wide {
        field: brl,
        band: 11,
    };
    let key = layout::posting(t, &wide, 0);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x12, 0x01, 0x04, 0x42, 0x52, 0x4C, 0x00, 0x01, 0x01, 0x01, 0x09,
            0x0B, 0x00
        ]
    );
    assert_eq!(layout::decode_posting(t, &key).unwrap(), (wide, 0));
    let band = PostingKey::Band {
        field: weight,
        band: -2,
    };
    let key = layout::posting(t, &band, 1);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x12, 0x01, 0x05, 0x01, 0x04, 0x00, 0x07, 0xFD, 0x01, 0x01
        ]
    );
    assert_eq!(layout::decode_posting(t, &key).unwrap(), (band, 1));
    let key = layout::range_value(t, brl, 4990, 3);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x14, 0x01, 0x04, 0x42, 0x52, 0x4C, 0x00, 0x01, 0x02, 0x13, 0x7E,
            0x01, 0x03
        ]
    );
    assert_eq!(layout::decode_range_value(t, &key).unwrap(), (brl, 4990, 3));
    let key = layout::range_value(t, weight, -150, 3);
    assert_eq!(
        key,
        [
            0x01, 0x07, 0x01, 0x14, 0x01, 0x05, 0x01, 0x04, 0x07, 0x69, 0x01, 0x03
        ]
    );
    assert_eq!(
        layout::decode_range_value(t, &key).unwrap(),
        (weight, -150, 3)
    );
}

#[test]
fn reserved_numbers_are_not_reused() {
    for &number in RESERVED {
        assert!(
            RecordType::try_from(number).is_err(),
            "{number} is reserved"
        );
    }
    assert!(RecordType::try_from(0).is_err());
    assert!(Part::try_from(0).is_err());
}

#[test]
fn keys_have_pinned_bytes() {
    let t = tenant(7);
    let cases: [(&str, Vec<u8>, &[u8]); 20] = [
        ("tenant", layout::tenant(t), &[0x00, 0x01, 0x01, 0x01, 0x07]),
        (
            "tenant by name",
            layout::tenant_by_name("acme"),
            &[0x00, 0x01, 0x02, 0x61, 0x63, 0x6D, 0x65, 0x00, 0x01],
        ),
        (
            "id counter",
            layout::id_counter(t, RecordType::Product),
            &[0x01, 0x07, 0x01, 0x03, 0x01, 0x04],
        ),
        (
            "product header",
            ProductKey::Header.encode(t, 42),
            &[0x01, 0x07, 0x01, 0x04, 0x01, 0x2A],
        ),
        (
            "variant",
            ProductKey::Variant(3).encode(t, 42),
            &[0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x01, 0x01, 0x03],
        ),
        (
            "price",
            ProductKey::Price(3).encode(t, 42),
            &[
                0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x01, 0x01, 0x03, 0x01, 0x02,
            ],
        ),
        (
            "stock",
            ProductKey::Stock(3).encode(t, 42),
            &[
                0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x01, 0x01, 0x03, 0x01, 0x03,
            ],
        ),
        (
            "product in category",
            ProductKey::Category(5).encode(t, 42),
            &[0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x04, 0x01, 0x05],
        ),
        (
            "related",
            ProductKey::Related(9).encode(t, 42),
            &[0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x05, 0x01, 0x09],
        ),
        (
            "product by external id",
            layout::product_by_external_id(t, "p"),
            &[0x01, 0x07, 0x01, 0x05, 0x70, 0x00, 0x01],
        ),
        (
            "variant by external id",
            layout::variant_by_external_id(t, "s"),
            &[0x01, 0x07, 0x01, 0x06, 0x73, 0x00, 0x01],
        ),
        (
            "category",
            layout::category(t, 5),
            &[0x01, 0x07, 0x01, 0x07, 0x01, 0x05],
        ),
        (
            "category by external id",
            layout::category_by_external_id(t, "c"),
            &[0x01, 0x07, 0x01, 0x08, 0x63, 0x00, 0x01],
        ),
        (
            "category tree",
            layout::category_tree(t, &[1, 7, 23]),
            &[0x01, 0x07, 0x01, 0x09, 0x01, 0x01, 0x01, 0x07, 0x01, 0x17],
        ),
        (
            "category child of a root",
            layout::category_child(t, 0, 20, 23),
            &[0x01, 0x07, 0x01, 0x0A, 0x00, 0x01, 0x14, 0x01, 0x17],
        ),
        (
            "category member",
            layout::category_member(t, 5, 10, 42),
            &[0x01, 0x07, 0x01, 0x0B, 0x01, 0x05, 0x01, 0x0A, 0x01, 0x2A],
        ),
        (
            "related, reverse",
            layout::related_rev(t, 9, 42),
            &[0x01, 0x07, 0x01, 0x0C, 0x01, 0x09, 0x01, 0x2A],
        ),
        (
            "attribute",
            layout::attribute(t, 3),
            &[0x01, 0x07, 0x01, 0x0D, 0x01, 0x03],
        ),
        (
            "attribute value",
            layout::attribute_value(t, 3, 7),
            &[0x01, 0x07, 0x01, 0x0D, 0x01, 0x03, 0x01, 0x06, 0x01, 0x07],
        ),
        (
            "attribute value by name",
            layout::attribute_value_by_name(t, 3, "M"),
            &[0x01, 0x07, 0x01, 0x0F, 0x01, 0x03, 0x4D, 0x00, 0x01],
        ),
    ];
    for (what, key, bytes) in cases {
        assert_eq!(key, bytes, "{what}");
    }
    assert_eq!(
        ProductKey::Availability(3).encode(t, 42),
        [
            0x01, 0x07, 0x01, 0x04, 0x01, 0x2A, 0x01, 0x01, 0x01, 0x03, 0x01, 0x07
        ]
    );
    assert_eq!(
        layout::idempotency(t, "k"),
        [0x01, 0x07, 0x01, 0x10, 0x6B, 0x00, 0x01]
    );
    assert_eq!(
        layout::idempotency_by_time(t, 300, "k"),
        [0x01, 0x07, 0x01, 0x11, 0x02, 0x01, 0x2C, 0x6B, 0x00, 0x01]
    );
    assert_eq!(
        layout::attribute_by_name(t, "size"),
        [0x01, 0x07, 0x01, 0x0E, 0x73, 0x69, 0x7A, 0x65, 0x00, 0x01]
    );
}

#[test]
fn product_keys_read_back() {
    let t = tenant(7);
    for key in [
        ProductKey::Header,
        ProductKey::Variant(3),
        ProductKey::Price(3),
        ProductKey::Stock(300),
        ProductKey::Availability(3),
        ProductKey::Category(5),
        ProductKey::Related(1 << 40),
    ] {
        assert_eq!(ProductKey::decode(t, 42, &key.encode(t, 42)).unwrap(), key);
    }
    // Another product's key is not this product's.
    assert!(ProductKey::decode(t, 4, &ProductKey::Header.encode(t, 42)).is_err());
}

#[test]
fn a_product_family_sorts_header_first_then_variants_with_their_parts() {
    let t = tenant(7);
    let keys = [
        ProductKey::Header,
        ProductKey::Variant(1),
        ProductKey::Price(1),
        ProductKey::Stock(1),
        ProductKey::Variant(2),
        ProductKey::Price(2),
        ProductKey::Category(1),
        ProductKey::Related(1),
    ]
    .map(|key| key.encode(t, 42));
    assert!(keys.is_sorted());
    let family = layout::product_family(t, 42);
    assert!(keys.iter().all(|key| family.contains(key)));
    assert!(!family.contains(&ProductKey::Header.encode(t, 420)));
    assert!(!family.contains(&ProductKey::Header.encode(t, 4)));
}

#[test]
fn values_have_pinned_bytes() {
    let header = stored::ProductHeader {
        external_id: "p".into(),
        status: stored::Status::Active.into(),
        title: String::new(),
        description: String::new(),
        attributes: BTreeMap::from([(
            3,
            stored::AttributeValue {
                value: Some(stored::Value::Enum(7)),
            },
        )]),
        next_variant: 2,
    };
    assert_eq!(
        header.encode_to_vec(),
        [
            0x0A, 0x01, 0x70, // external_id = "p"
            0x10, 0x02, // status = Active
            0x2A, 0x06, 0x08, 0x03, 0x12, 0x02, 0x08, 0x07, // attributes {3: Enum(7)}
            0x30, 0x02, // next_variant = 2
        ]
    );

    let category = stored::Category {
        external_id: "c".into(),
        name: String::new(),
        slug: String::new(),
        parent: 0,
        rank: 20,
        path: vec![1, 7, 23],
    };
    assert_eq!(
        category.encode_to_vec(),
        [
            0x0A, 0x01, 0x63, // external_id = "c"
            0x28, 0x14, // rank = 20
            0x32, 0x03, 0x01, 0x07, 0x17, // path = [1, 7, 23], packed
        ]
    );

    assert_eq!(stored::Stock { quantity: -1 }.encode_to_vec(), [0x08, 0x01]);
    // An index entry with no content costs nothing.
    assert!(stored::Membership { rank: 0 }.encode_to_vec().is_empty());
}
