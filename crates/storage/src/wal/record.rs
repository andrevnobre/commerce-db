//! Encoding and decoding of one log record: one write batch.
//!
//! ```text
//! record:  [crc32c u32][len u32][payload: len bytes]
//! payload: [seq u64][n_ops u32] then n_ops times
//!          [tag u8 = 1][key_len u32][key][value_len u32][value]   (put)
//!          [tag u8 = 2][key_len u32][key]                         (delete)
//! ```
//!
//! Integers are little-endian and fixed-width. The checksum covers `len` and
//! the payload, so a flipped bit in the length is caught too.

use bytes::Bytes;

use super::crc32c::crc32c;
use crate::batch::BATCH_HEADER_LEN;
use crate::{MAX_BATCH_LEN, Op, SeqNo, WriteBatch, validate_key, validate_value};

/// Size of the frame around the payload: checksum and length.
pub(crate) const FRAME_LEN: usize = 8;

/// Largest possible record.
pub(crate) const MAX_RECORD_LEN: usize = FRAME_LEN + MAX_BATCH_LEN;

// Zero is deliberately not a tag, so zeroed bytes never decode as an
// operation.
const TAG_PUT: u8 = 1;
const TAG_DELETE: u8 = 2;

/// A record read back from the log.
#[derive(Debug, PartialEq)]
pub(crate) struct Record {
    pub(crate) seq: SeqNo,
    pub(crate) ops: Vec<Op>,
    /// Bytes the record occupies, frame included.
    pub(crate) len: usize,
}

/// Encodes `batch` with sequence number `seq` into `buf`, replacing its
/// contents.
pub(crate) fn encode(seq: SeqNo, batch: &WriteBatch, buf: &mut Vec<u8>) {
    let payload_len = batch.encoded_len();
    buf.clear();
    buf.reserve(FRAME_LEN + payload_len);

    buf.extend_from_slice(&[0; 4]); // checksum, filled in last
    buf.extend_from_slice(&len_u32(payload_len).to_le_bytes());
    buf.extend_from_slice(&seq.get().to_le_bytes());
    buf.extend_from_slice(&len_u32(batch.len()).to_le_bytes());
    for op in batch.ops() {
        match op {
            Op::Put { key, value } => {
                buf.push(TAG_PUT);
                put_bytes(buf, key);
                put_bytes(buf, value);
            }
            Op::Delete { key } => {
                buf.push(TAG_DELETE);
                put_bytes(buf, key);
            }
        }
    }
    debug_assert_eq!(buf.len(), FRAME_LEN + payload_len);

    let checksum = crc32c(&buf[4..]);
    buf[..4].copy_from_slice(&checksum.to_le_bytes());
}

fn put_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&len_u32(bytes.len()).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn len_u32(len: usize) -> u32 {
    u32::try_from(len).expect("the batch size limit keeps every length within u32")
}

/// Decodes the record at the start of `data`, which may continue past it.
///
/// Returns `None` if the bytes are not a whole, valid record: too short,
/// failing the checksum, or not decoding into a batch the contract allows.
/// The caller decides whether that is a torn write or corruption.
pub(crate) fn decode(data: &[u8]) -> Option<Record> {
    let mut frame = Cursor(data);
    let checksum = u32::from_le_bytes(frame.array()?);
    let payload_len = u32::from_le_bytes(frame.array()?) as usize;
    if !(BATCH_HEADER_LEN..=MAX_BATCH_LEN).contains(&payload_len) {
        return None;
    }
    let len = FRAME_LEN + payload_len;
    let covered = data.get(4..len)?;
    if crc32c(covered) != checksum {
        return None;
    }

    let mut payload = Cursor(&data[FRAME_LEN..len]);
    let seq = SeqNo::new(u64::from_le_bytes(payload.array()?));
    let n_ops = u32::from_le_bytes(payload.array()?);
    if n_ops == 0 {
        return None;
    }
    let mut ops = Vec::new();
    for _ in 0..n_ops {
        let tag = payload.array::<1>()?[0];
        let key = payload.bytes()?;
        validate_key(&key).ok()?;
        let op = match tag {
            TAG_PUT => {
                let value = payload.bytes()?;
                validate_value(&value).ok()?;
                Op::Put { key, value }
            }
            TAG_DELETE => Op::Delete { key },
            _ => return None,
        };
        ops.push(op);
    }
    if !payload.0.is_empty() {
        return None;
    }
    Some(Record { seq, ops, len })
}

/// Reads fixed-width fields off the front of a byte slice.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    /// A length-prefixed byte string, copied out so the record does not keep
    /// the whole segment it was read from alive.
    fn bytes(&mut self) -> Option<Bytes> {
        let len = u32::from_le_bytes(self.array()?) as usize;
        self.take(len).map(Bytes::copy_from_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WriteBatch {
        let mut batch = WriteBatch::new();
        batch
            .put("price/42", "1999")
            .unwrap()
            .delete("stock/42")
            .unwrap()
            .put("empty-value", "")
            .unwrap();
        batch
    }

    fn encoded(seq: u64, batch: &WriteBatch) -> Vec<u8> {
        let mut buf = Vec::new();
        encode(SeqNo::new(seq), batch, &mut buf);
        buf
    }

    #[test]
    fn round_trips() {
        let batch = sample();
        let mut buf = encoded(7, &batch);
        let len = buf.len();
        buf.extend_from_slice(b"whatever follows");
        assert_eq!(
            decode(&buf),
            Some(Record {
                seq: SeqNo::new(7),
                ops: batch.ops().to_vec(),
                len,
            })
        );
    }

    #[test]
    fn matches_the_documented_layout() {
        let mut batch = WriteBatch::new();
        batch.put("a", "1").unwrap();
        let buf = encoded(1, &batch);
        #[rustfmt::skip]
        let expected_after_checksum = [
            23, 0, 0, 0,                // len
            1, 0, 0, 0, 0, 0, 0, 0,     // seq
            1, 0, 0, 0,                 // n_ops
            1,                          // tag: put
            1, 0, 0, 0, b'a',           // key
            1, 0, 0, 0, b'1',           // value
        ];
        assert_eq!(&buf[4..], &expected_after_checksum);
        assert_eq!(buf.len(), 31);
    }

    #[test]
    fn rejects_every_truncation() {
        let buf = encoded(1, &sample());
        for cut in 0..buf.len() {
            assert_eq!(decode(&buf[..cut]), None, "cut at {cut}");
        }
    }

    #[test]
    fn rejects_every_single_bit_flip() {
        let buf = encoded(1, &sample());
        for byte in 0..buf.len() {
            for bit in 0..8 {
                let mut flipped = buf.clone();
                flipped[byte] ^= 1 << bit;
                assert_eq!(decode(&flipped), None, "byte {byte} bit {bit}");
            }
        }
    }

    #[test]
    fn zeroes_are_not_a_record() {
        assert_eq!(decode(&[0; 64]), None);
    }
}
