//! Reading keys back.

use crate::key::{ESCAPE, ESCAPED_ZERO, SIGNED_ZERO, TERMINATOR};
use crate::{Error, Result, Space};

/// Reads a key's fields in the order they were written.
///
/// The schema is the caller's: reading a field as a different type than it
/// was written with gives an error or a wrong value, not always an error.
///
/// ```
/// use keys::{Key, KeyReader, Space, TenantId};
///
/// let tenant = TenantId::new(7).unwrap();
/// let key = Key::tenant(tenant).str("sku-1").u64(42).finish();
///
/// let mut reader = KeyReader::new(&key);
/// assert_eq!(reader.space()?, Space::Tenant(tenant));
/// assert_eq!(reader.str()?, "sku-1");
/// assert_eq!(reader.u64()?, 42);
/// reader.finish()?;
/// # Ok::<(), keys::Error>(())
/// ```
#[derive(Debug, Clone)]
pub struct KeyReader<'a> {
    rest: &'a [u8],
}

impl<'a> KeyReader<'a> {
    /// Starts reading `key` from its first field, its space.
    pub fn new(key: &'a [u8]) -> KeyReader<'a> {
        KeyReader { rest: key }
    }

    /// Reads the key's space. It is the first field of every key.
    pub fn space(&mut self) -> Result<Space> {
        self.u64().map(Space::from_id)
    }

    /// Reads an unsigned integer.
    pub fn u64(&mut self) -> Result<u64> {
        let (&len, rest) = self.rest.split_first().ok_or(Error::Truncated)?;
        if len > 8 {
            return Err(Error::IntegerTooLong(len));
        }
        let (digits, rest) = rest.split_at_checked(len.into()).ok_or(Error::Truncated)?;
        if digits.first() == Some(&0) {
            return Err(Error::NonMinimalInteger);
        }
        let mut be = [0; 8];
        be[8 - digits.len()..].copy_from_slice(digits);
        self.rest = rest;
        Ok(u64::from_be_bytes(be))
    }

    /// Reads a signed integer.
    pub fn i64(&mut self) -> Result<i64> {
        let (&header, rest) = self.rest.split_first().ok_or(Error::Truncated)?;
        if header > 2 * SIGNED_ZERO {
            return Err(Error::SignedLengthTooLong(header));
        }
        let negative = header < SIGNED_ZERO;
        let len = header.abs_diff(SIGNED_ZERO);
        let (digits, rest) = rest.split_at_checked(len.into()).ok_or(Error::Truncated)?;
        let mut be = [0; 8];
        for (to, &digit) in be[8 - digits.len()..].iter_mut().zip(digits) {
            *to = if negative { !digit } else { digit };
        }
        if be[8 - digits.len()..].first() == Some(&0) {
            return Err(Error::NonMinimalInteger);
        }
        let magnitude = u64::from_be_bytes(be);
        let value = if negative {
            0i64.checked_sub_unsigned(magnitude)
        } else {
            i64::try_from(magnitude).ok()
        }
        .ok_or(Error::SignedOutOfRange)?;
        self.rest = rest;
        Ok(value)
    }

    /// Reads a string.
    pub fn str(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?).map_err(|_| Error::InvalidUtf8)
    }

    /// Reads a byte string.
    pub fn bytes(&mut self) -> Result<Vec<u8>> {
        let mut value = Vec::new();
        let mut rest = self.rest;
        loop {
            let zero = rest
                .iter()
                .position(|&byte| byte == ESCAPE)
                .ok_or(Error::Truncated)?;
            value.extend_from_slice(&rest[..zero]);
            match rest.get(zero + 1) {
                Some(&ESCAPED_ZERO) => value.push(ESCAPE),
                Some(&TERMINATOR) => {
                    self.rest = &rest[zero + 2..];
                    return Ok(value);
                }
                Some(&other) => return Err(Error::InvalidEscape(other)),
                None => return Err(Error::Truncated),
            }
            rest = &rest[zero + 2..];
        }
    }

    /// The bytes not read yet.
    pub fn remaining(&self) -> &'a [u8] {
        self.rest
    }

    /// Checks that every field has been read.
    pub fn finish(self) -> Result<()> {
        match self.rest.len() {
            0 => Ok(()),
            len => Err(Error::TrailingBytes(len)),
        }
    }
}
