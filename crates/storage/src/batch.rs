use bytes::Bytes;

use crate::{Error, MAX_BATCH_LEN, Result, validate_key, validate_value};

/// Encoded size of a batch before its operations: sequence number (8 bytes)
/// and operation count (4 bytes).
pub(crate) const BATCH_HEADER_LEN: usize = 12;

/// One operation inside a [`WriteBatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Set `key` to `value`, replacing any previous value.
    Put {
        /// The key to write.
        key: Bytes,
        /// The value to store.
        value: Bytes,
    },
    /// Remove `key`. Deleting a missing key is not an error.
    Delete {
        /// The key to remove.
        key: Bytes,
    },
}

impl Op {
    /// The key this operation writes.
    pub fn key(&self) -> &Bytes {
        match self {
            Op::Put { key, .. } | Op::Delete { key } => key,
        }
    }

    /// Size of this operation encoded in the log: a tag byte, the key with
    /// its 4-byte length and, for a put, the value with its 4-byte length and
    /// 4-byte checksum.
    pub(crate) fn encoded_len(&self) -> usize {
        match self {
            Op::Put { key, value } => 1 + 4 + key.len() + 4 + 4 + value.len(),
            Op::Delete { key } => 1 + 4 + key.len(),
        }
    }
}

/// A group of writes applied atomically.
///
/// Operations apply in the order they were added, so when a batch writes the
/// same key twice, the later operation wins. Keys and values are checked
/// against the contract's limits as they are added, and so is the size of the
/// whole batch, so a batch that was built successfully is always valid to
/// write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteBatch {
    ops: Vec<Op>,
    /// Sum of the operations' encoded sizes.
    ops_len: usize,
}

impl WriteBatch {
    /// Creates an empty batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a write of `value` under `key`.
    pub fn put(&mut self, key: impl Into<Bytes>, value: impl Into<Bytes>) -> Result<&mut Self> {
        let key = key.into();
        let value = value.into();
        validate_key(&key)?;
        validate_value(&value)?;
        self.push(Op::Put { key, value })
    }

    /// Adds a deletion of `key`.
    pub fn delete(&mut self, key: impl Into<Bytes>) -> Result<&mut Self> {
        let key = key.into();
        validate_key(&key)?;
        self.push(Op::Delete { key })
    }

    fn push(&mut self, op: Op) -> Result<&mut Self> {
        let len = self.encoded_len() + op.encoded_len();
        if len > MAX_BATCH_LEN {
            return Err(Error::InvalidInput(format!(
                "batch would be {len} bytes encoded, limit is {MAX_BATCH_LEN}"
            )));
        }
        self.ops_len += op.encoded_len();
        self.ops.push(op);
        Ok(self)
    }

    /// The operations, in the order they will be applied.
    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    /// Number of operations in the batch.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether the batch has no operations.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Size of the batch encoded in the log, the measure [`MAX_BATCH_LEN`]
    /// limits.
    pub fn encoded_len(&self) -> usize {
        BATCH_HEADER_LEN + self.ops_len
    }
}

impl IntoIterator for WriteBatch {
    type Item = Op;
    type IntoIter = std::vec::IntoIter<Op>;

    fn into_iter(self) -> Self::IntoIter {
        self.ops.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_KEY_LEN, MAX_VALUE_LEN};

    #[test]
    fn rejects_empty_key() {
        let mut batch = WriteBatch::new();
        assert!(matches!(batch.put("", "v"), Err(Error::InvalidInput(_))));
        assert!(matches!(batch.delete(""), Err(Error::InvalidInput(_))));
        assert!(batch.is_empty());
    }

    #[test]
    fn enforces_size_limits() {
        let mut batch = WriteBatch::new();
        assert!(batch.put(vec![b'k'; MAX_KEY_LEN], "v").is_ok());
        assert!(matches!(
            batch.put(vec![b'k'; MAX_KEY_LEN + 1], "v"),
            Err(Error::InvalidInput(_))
        ));
        assert!(batch.put("k", vec![0u8; MAX_VALUE_LEN]).is_ok());
        assert!(matches!(
            batch.put("k", vec![0u8; MAX_VALUE_LEN + 1]),
            Err(Error::InvalidInput(_))
        ));
        assert_eq!(batch.len(), 2);
    }

    #[test]
    fn enforces_batch_size_limit() {
        let value = Bytes::from(vec![0u8; MAX_VALUE_LEN]);
        let mut batch = WriteBatch::new();
        for key in ["a", "b", "c"] {
            batch.put(key, value.clone()).unwrap();
        }
        // A fourth 16 MiB value would take the batch past 64 MiB.
        assert!(matches!(batch.put("d", value), Err(Error::InvalidInput(_))));
        assert_eq!(batch.len(), 3);
        assert_eq!(
            batch.encoded_len(),
            12 + 3 * (1 + 4 + 1 + 4 + 4 + MAX_VALUE_LEN)
        );
    }

    #[test]
    fn keeps_operations_in_order() {
        let mut batch = WriteBatch::new();
        batch.put("a", "1").unwrap().delete("b").unwrap();
        assert_eq!(
            batch.ops(),
            &[
                Op::Put {
                    key: Bytes::from("a"),
                    value: Bytes::from("1")
                },
                Op::Delete {
                    key: Bytes::from("b")
                },
            ]
        );
    }
}
