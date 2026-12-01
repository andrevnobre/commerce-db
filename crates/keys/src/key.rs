//! Building keys.

use crate::{Space, TenantId};

/// The byte that ends a bytes field, after [`ESCAPE`].
pub(crate) const TERMINATOR: u8 = 0x01;

/// The byte that follows a `00` that is part of a bytes field's data.
pub(crate) const ESCAPED_ZERO: u8 = 0xFF;

/// The byte that starts both an escaped zero and the terminator.
pub(crate) const ESCAPE: u8 = 0x00;

/// The length byte of a signed zero: negatives below it, positives above.
pub(crate) const SIGNED_ZERO: u8 = 0x08;

/// A key being built, one field at a time.
///
/// ```
/// use keys::{Key, TenantId};
///
/// let tenant = TenantId::new(7).unwrap();
/// let key = Key::tenant(tenant).u64(1).u64(42).finish();
/// assert_eq!(key, [0x01, 0x07, 0x01, 0x01, 0x01, 0x2A]);
///
/// // A key's first fields are a prefix of it, to scan with.
/// let products = Key::tenant(tenant).u64(1).finish();
/// assert!(key.starts_with(&products));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a key does nothing until finished"]
pub struct Key {
    buf: Vec<u8>,
}

impl Key {
    /// Starts a key in `space`.
    pub fn new(space: Space) -> Key {
        Key { buf: Vec::new() }.u64(space.id())
    }

    /// Starts a key in `tenant`'s space.
    pub fn tenant(tenant: TenantId) -> Key {
        Key::new(Space::Tenant(tenant))
    }

    /// Starts a key in the system's space.
    pub fn system() -> Key {
        Key::new(Space::System)
    }

    /// Appends an unsigned integer.
    pub fn u64(mut self, value: u64) -> Key {
        let len = value.checked_ilog2().map_or(0, |log| log / 8 + 1) as usize;
        self.buf.push(len as u8);
        self.buf.extend_from_slice(&value.to_be_bytes()[8 - len..]);
        self
    }

    /// Appends a signed integer.
    ///
    /// A length byte, then the magnitude big-endian in the fewest bytes that
    /// hold it. The length byte is 8 for zero, 8 + n for a positive value
    /// of n bytes and 8 − n for a negative one, whose bytes are inverted: so
    /// a longer negative sorts first, and among negatives of one length the
    /// larger magnitude does.
    pub fn i64(mut self, value: i64) -> Key {
        let magnitude = value.unsigned_abs();
        let len = magnitude.checked_ilog2().map_or(0, |log| log / 8 + 1) as usize;
        let digits = &magnitude.to_be_bytes()[8 - len..];
        if value < 0 {
            self.buf.push((SIGNED_ZERO as usize - len) as u8);
            self.buf.extend(digits.iter().map(|digit| !digit));
        } else {
            self.buf.push((SIGNED_ZERO as usize + len) as u8);
            self.buf.extend_from_slice(digits);
        }
        self
    }

    /// Appends a string, ordered by its UTF-8 bytes.
    pub fn str(self, value: &str) -> Key {
        self.bytes(value.as_bytes())
    }

    /// Appends a byte string.
    pub fn bytes(mut self, value: &[u8]) -> Key {
        self.buf.reserve(value.len() + 2);
        for chunk in value.split_inclusive(|&byte| byte == ESCAPE) {
            self.buf.extend_from_slice(chunk);
            if chunk.last() == Some(&ESCAPE) {
                self.buf.push(ESCAPED_ZERO);
            }
        }
        self.buf.extend_from_slice(&[ESCAPE, TERMINATOR]);
        self
    }

    /// The encoded key.
    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}
