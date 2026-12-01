use proptest::prelude::*;

use super::*;

fn tenant(id: u64) -> TenantId {
    TenantId::new(id).unwrap()
}

#[test]
fn integers_take_the_fewest_bytes() {
    let cases: [(u64, &[u8]); 7] = [
        (0, &[0x00]),
        (1, &[0x01, 0x01]),
        (42, &[0x01, 0x2A]),
        (255, &[0x01, 0xFF]),
        (256, &[0x02, 0x01, 0x00]),
        (300, &[0x02, 0x01, 0x2C]),
        (
            u64::MAX,
            &[0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ),
    ];
    for (value, field) in cases {
        let key = Key::system().u64(value).finish();
        assert_eq!(&key[1..], field, "{value}");
    }
}

#[test]
fn signed_integers_take_the_fewest_bytes() {
    let cases: [(i64, &[u8]); 9] = [
        (0, &[0x08]),
        (1, &[0x09, 0x01]),
        (255, &[0x09, 0xFF]),
        (256, &[0x0A, 0x01, 0x00]),
        (-1, &[0x07, 0xFE]),
        (-255, &[0x07, 0x00]),
        (-256, &[0x06, 0xFE, 0xFF]),
        (
            i64::MAX,
            &[0x10, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ),
        (
            i64::MIN,
            &[0x00, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ),
    ];
    for (value, field) in cases {
        let key = Key::system().i64(value).finish();
        assert_eq!(&key[1..], field, "{value}");
    }
}

#[test]
fn zeros_in_bytes_are_escaped() {
    let cases: [(&[u8], &[u8]); 5] = [
        (b"", &[0x00, 0x01]),
        (b"a", &[0x61, 0x00, 0x01]),
        (b"a\0", &[0x61, 0x00, 0xFF, 0x00, 0x01]),
        (b"a\0b", &[0x61, 0x00, 0xFF, 0x62, 0x00, 0x01]),
        (b"\0\0", &[0x00, 0xFF, 0x00, 0xFF, 0x00, 0x01]),
    ];
    for (value, field) in cases {
        let key = Key::system().bytes(value).finish();
        assert_eq!(&key[1..], field, "{value:02X?}");
    }
}

#[test]
fn the_system_space_is_id_zero() {
    assert_eq!(TenantId::new(0), None);
    assert_eq!(Key::system().finish(), [0x00]);
    assert_eq!(Key::tenant(tenant(7)).finish(), [0x01, 0x07]);
    assert_eq!(KeyReader::new(&[0x00]).space(), Ok(Space::System));
    assert!(Space::System < Space::Tenant(tenant(1)));
}

#[test]
fn malformed_keys_are_rejected() {
    let cases: [(&[u8], Error); 6] = [
        (&[], Error::Truncated),
        (&[0x02, 0x01], Error::Truncated),
        (&[0x09, 0, 0, 0, 0, 0, 0, 0, 0, 1], Error::IntegerTooLong(9)),
        (&[0x01, 0x00], Error::NonMinimalInteger),
        (&[0x02, 0x00, 0x2A], Error::NonMinimalInteger),
        (&[0xFF], Error::IntegerTooLong(0xFF)),
    ];
    for (key, error) in cases {
        assert_eq!(KeyReader::new(key).u64(), Err(error), "{key:02X?}");
    }

    let cases: [(&[u8], Error); 7] = [
        (&[], Error::Truncated),
        (&[0x0A, 0x01], Error::Truncated),
        (&[0x11], Error::SignedLengthTooLong(0x11)),
        (&[0x09, 0x00], Error::NonMinimalInteger),
        (&[0x07, 0xFF], Error::NonMinimalInteger),
        (&[0x10, 0x80, 0, 0, 0, 0, 0, 0, 0], Error::SignedOutOfRange),
        (
            &[0x00, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE],
            Error::SignedOutOfRange,
        ),
    ];
    for (key, error) in cases {
        assert_eq!(KeyReader::new(key).i64(), Err(error), "{key:02X?}");
    }

    let cases: [(&[u8], Error); 4] = [
        (&[0x61], Error::Truncated),
        (&[0x61, 0x00], Error::Truncated),
        (&[0x61, 0x00, 0x02], Error::InvalidEscape(0x02)),
        (&[0x00, 0x00, 0x01], Error::InvalidEscape(0x00)),
    ];
    for (key, error) in cases {
        assert_eq!(KeyReader::new(key).bytes(), Err(error), "{key:02X?}");
    }

    assert_eq!(
        KeyReader::new(&[0xFF, 0x00, 0x01]).str(),
        Err(Error::InvalidUtf8)
    );
    let key = Key::system().u64(1).finish();
    let mut reader = KeyReader::new(&key);
    reader.space().unwrap();
    assert_eq!(reader.remaining(), [0x01, 0x01]);
    assert_eq!(reader.finish(), Err(Error::TrailingBytes(2)));
}

#[test]
fn a_tenant_prefix_does_not_reach_another_tenant() {
    // With names, "acme" would be a prefix of "acme-shop". Ids are
    // self-delimiting, so no tenant's prefix starts another's keys.
    for (a, b) in [(1, 257), (1, 1 << 8), (2, 2 << 8), (255, 255 << 8)] {
        let prefix = Key::tenant(tenant(a)).finish();
        let other = Key::tenant(tenant(b)).u64(1).finish();
        assert!(!other.starts_with(&prefix), "{a} {b}");
    }
}

/// A field of the model the encoding is checked against. Its derived order
/// is the tuple order the bytes must reproduce.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    U64(u64),
    I64(i64),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    U64,
    I64,
    Bytes,
}

/// A key as the model sees it: a space and a tuple of fields.
type Tuple = (Space, Vec<Field>);

fn encode((space, fields): &Tuple) -> Vec<u8> {
    fields
        .iter()
        .fold(Key::new(*space), |key, field| match field {
            Field::U64(value) => key.u64(*value),
            Field::I64(value) => key.i64(*value),
            Field::Bytes(value) => key.bytes(value),
        })
        .finish()
}

fn decode(key: &[u8], schema: &[Kind]) -> Result<Tuple> {
    let mut reader = KeyReader::new(key);
    let space = reader.space()?;
    let fields = schema
        .iter()
        .map(|kind| match kind {
            Kind::U64 => reader.u64().map(Field::U64),
            Kind::I64 => reader.i64().map(Field::I64),
            Kind::Bytes => reader.bytes().map(Field::Bytes),
        })
        .collect::<Result<_>>()?;
    reader.finish()?;
    Ok((space, fields))
}

/// Integers, mostly few and near the lengths' boundaries, so that generated
/// keys often share fields and differ in the last bytes.
fn integer() -> impl Strategy<Value = u64> {
    prop_oneof![
        3 => 0..4u64,
        2 => (0..64u32).prop_flat_map(|shift| {
            let power = 1u64 << shift;
            prop_oneof![Just(power - 1), Just(power), Just(power + 1)]
        }),
        1 => any::<u64>(),
    ]
}

/// Signed integers: the unsigned ones above, either sign, and the ends.
fn signed() -> impl Strategy<Value = i64> {
    prop_oneof![
        8 => (integer(), any::<bool>()).prop_map(|(magnitude, negative)| {
            let value = magnitude as i64;
            if negative { value.wrapping_neg() } else { value }
        }),
        1 => prop::sample::select(vec![i64::MIN, i64::MIN + 1, i64::MAX, i64::MAX - 1]),
    ]
}

/// Byte strings, mostly short and over the bytes the escaping treats
/// specially.
fn bytes() -> impl Strategy<Value = Vec<u8>> {
    let byte = prop_oneof![
        3 => prop::sample::select(vec![0x00, 0x01, 0x61, 0xFF]),
        1 => any::<u8>(),
    ];
    prop::collection::vec(byte, 0..6)
}

fn space() -> impl Strategy<Value = Space> {
    integer().prop_map(Space::from_id)
}

fn field(kind: Kind) -> BoxedStrategy<Field> {
    match kind {
        Kind::U64 => integer().prop_map(Field::U64).boxed(),
        Kind::I64 => signed().prop_map(Field::I64).boxed(),
        Kind::Bytes => bytes().prop_map(Field::Bytes).boxed(),
    }
}

fn schema() -> impl Strategy<Value = Vec<Kind>> {
    prop::collection::vec(
        prop_oneof![Just(Kind::U64), Just(Kind::I64), Just(Kind::Bytes)],
        0..5,
    )
}

/// A key with `schema`, or with a prefix of it.
fn tuple(schema: &[Kind]) -> impl Strategy<Value = Tuple> + use<> {
    let fields: Vec<_> = schema.iter().copied().map(field).collect();
    (space(), fields, 0..=schema.len()).prop_map(|(space, mut fields, len)| {
        fields.truncate(len);
        (space, fields)
    })
}

/// A schema, and two keys with it or with prefixes of it.
fn pair() -> impl Strategy<Value = (Vec<Kind>, Tuple, Tuple)> {
    schema().prop_flat_map(|schema| {
        let (a, b) = (tuple(&schema), tuple(&schema));
        (Just(schema), a, b)
    })
}

/// An integer of at most 7 bytes, and a number of zero bytes that still fit
/// in front of it.
fn padded_integer() -> impl Strategy<Value = (u64, usize)> {
    integer()
        .prop_map(|value| value >> 8)
        .prop_flat_map(|value| {
            let len = Key::system().u64(value).finish().len() - 2;
            (Just(value), 1..=8 - len)
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn byte_order_is_tuple_order((_, a, b) in pair()) {
        prop_assert_eq!(encode(&a).cmp(&encode(&b)), a.cmp(&b));
    }

    #[test]
    fn keys_read_back((schema, a, _) in pair()) {
        let key = encode(&a);
        prop_assert_eq!(decode(&key, &schema[..a.1.len()]), Ok(a));
    }

    #[test]
    fn a_key_starts_with_exactly_its_prefixes((_, a, b) in pair()) {
        let is_prefix = a.0 == b.0 && b.1.starts_with(&a.1);
        prop_assert_eq!(encode(&b).starts_with(&encode(&a)), is_prefix);
    }

    #[test]
    fn only_the_shortest_integer_reads_back((value, zeros) in padded_integer()) {
        // The shortest encoding, with `zeros` leading zero bytes added.
        let shortest = Key::system().u64(value).finish();
        let digits = &shortest[2..];
        let mut key = vec![(digits.len() + zeros) as u8];
        key.extend(std::iter::repeat_n(0, zeros));
        key.extend_from_slice(digits);
        prop_assert_eq!(KeyReader::new(&key).u64(), Err(Error::NonMinimalInteger));
    }
}
