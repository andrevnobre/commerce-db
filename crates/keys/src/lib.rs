//! Composite keys encoded so that byte order is logical order.
//!
//! The storage layer orders keys byte by byte and knows nothing of their
//! structure (`docs/design.md` §13). This crate turns a tuple of fields into
//! bytes so that comparing the bytes compares the tuples, field by field:
//!
//! > a < b as tuples ⇔ encode(a) < encode(b) as bytes
//!
//! With that, a range scan over bytes is a range scan over tuples, and a
//! prefix scan over the bytes of a tuple's first fields finds exactly the
//! keys that start with those fields.
//!
//! # The format
//!
//! Every key starts with its [`Space`]: a tenant, or the system's own space.
//! Then come its fields, each encoded on its own, back to back:
//!
//! | Field | Encoding | Examples |
//! |---|---|---|
//! | `u64` | a length byte (0–8), then the value big-endian in that many bytes, the fewest that hold it | `0 → 00`, `42 → 01 2A`, `300 → 02 01 2C` |
//! | `i64` | a length byte, 8 − n for a negative value of n bytes, 8 for zero, 8 + n for a positive one; then the magnitude big-endian in the fewest bytes, inverted if negative | `0 → 08`, `5 → 09 05`, `−1 → 07 FE`, `−256 → 06 FE FF` |
//! | bytes, `str` | the bytes with each `00` written as `00 FF`, then `00 01` | `"a" → 61 00 01`, `"a\0" → 61 00 FF 00 01` |
//! | [`Space`] | the tenant id as a `u64`; the system space is id 0 | system `→ 00`, tenant 7 `→ 01 07` |
//!
//! Each field encoding preserves order, and each is *self-delimiting*: where
//! a field ends is known from its own bytes, whatever follows. That is what
//! makes concatenation preserve tuple order, and what makes the encoding of
//! `(a)` a prefix of the encoding of `(a, b)` and of no tuple whose first
//! field differs. Without it, a prefix scan for tenant `acme` would also
//! return tenant `acme-shop`.
//!
//! Fields carry no type tag: a key is read with the same schema it was
//! written with, which the record type in its first fields names. A wrong
//! schema is not always detected, so keys are best built and read through
//! one type per record. Strings sort by their UTF-8 bytes, which is Unicode
//! code point order, not the alphabetical order of any language.
//!
//! The decisions behind the format, and the ones deferred, such as
//! descending fields, are in `docs/design.md` §13.

mod key;
mod reader;
mod space;

pub use key::Key;
pub use reader::KeyReader;
pub use space::{Space, TenantId};

/// Why a key could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The key ended inside a field.
    #[error("key ends inside a field")]
    Truncated,

    /// A `u64` field starts with a length byte above 8.
    #[error("integer length {0} is above 8")]
    IntegerTooLong(u8),

    /// A `u64` field has a leading zero byte. Each value has exactly one
    /// encoding, so that equal values make equal keys.
    #[error("integer is not in its shortest encoding")]
    NonMinimalInteger,

    /// An `i64` field starts with a length byte above 16.
    #[error("signed integer length byte {0} is above 16")]
    SignedLengthTooLong(u8),

    /// An `i64` field holds a magnitude outside `i64`.
    #[error("signed integer is out of range")]
    SignedOutOfRange,

    /// A bytes field holds `00` followed by something other than `FF` or
    /// `01`.
    #[error("invalid escape 00 {0:02X} in a bytes field")]
    InvalidEscape(u8),

    /// A string field is not valid UTF-8.
    #[error("string field is not valid UTF-8")]
    InvalidUtf8,

    /// Bytes remain after the last field the schema expects.
    #[error("{0} bytes remain after the last field")]
    TrailingBytes(usize),
}

/// The result of reading a key.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests;
