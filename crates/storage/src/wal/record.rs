//! Encoding and decoding of one log record: one write batch.
//!
//! ```text
//! record:  [crc32c u32][len u32][payload: len bytes]
//! payload: [seq u64][n_ops u32] then n_ops times
//!          [tag u8 = 1][key_len u32][key][value_len u32][value_crc u32][value]   (put)
//!          [tag u8 = 2][key_len u32][key]                                        (delete)
//! ```
//!
//! Integers are little-endian and fixed-width. The record checksum covers
//! `len` and the payload, so a flipped bit in the length is caught too.
//!
//! Each value carries a checksum of its own, over the key followed by the
//! value, so that a read can verify one value without reading its whole
//! batch. Covering the key too means a value read through a wrong position
//! fails the check instead of being served as another key's.

use bytes::Bytes;

use super::crc32c::{crc32c, crc32c_of_parts};
use super::{Position, ValueLocation};
#[cfg(doc)]
use crate::WriteBatch;
use crate::batch::BATCH_HEADER_LEN;
use crate::{MAX_BATCH_LEN, Op, SeqNo, validate_key, validate_value};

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

/// Encodes the batch `ops` with sequence number `seq` into `buf`, replacing
/// its contents.
///
/// `ops` is a whole [`WriteBatch`] when appending, or what is still live of
/// one when the log is rewritten, which is never larger.
pub(crate) fn encode(seq: SeqNo, ops: &[Op], buf: &mut Vec<u8>) {
    let payload_len = BATCH_HEADER_LEN + ops.iter().map(Op::encoded_len).sum::<usize>();
    debug_assert!(payload_len <= MAX_BATCH_LEN && !ops.is_empty());
    buf.clear();
    buf.reserve(FRAME_LEN + payload_len);

    buf.extend_from_slice(&[0; 4]); // checksum, filled in last
    buf.extend_from_slice(&len_u32(payload_len).to_le_bytes());
    buf.extend_from_slice(&seq.get().to_le_bytes());
    buf.extend_from_slice(&len_u32(ops.len()).to_le_bytes());
    for op in ops {
        match op {
            Op::Put { key, value } => {
                buf.push(TAG_PUT);
                put_bytes(buf, key);
                buf.extend_from_slice(&len_u32(value.len()).to_le_bytes());
                buf.extend_from_slice(&value_checksum(key, value).to_le_bytes());
                buf.extend_from_slice(value);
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

/// The checksum stored with a value: over its key, then the value.
pub(crate) fn value_checksum(key: &[u8], value: &[u8]) -> u32 {
    crc32c_of_parts(&[key, value])
}

/// Where each operation's value lands in the log, for a batch whose record
/// starts at `position`: `None` for a delete. Follows the layout `encode`
/// writes.
pub(crate) fn value_locations(position: Position, ops: &[Op]) -> Vec<Option<ValueLocation>> {
    let mut offset = position.offset + (FRAME_LEN + BATCH_HEADER_LEN) as u64;
    ops.iter()
        .map(|op| {
            let location = match op {
                Op::Put { key, value } => Some(ValueLocation {
                    segment: position.segment,
                    // Past the tag, the key and the value length: the value
                    // checksum, then the value.
                    offset: offset + (1 + 4 + key.len() + 4) as u64,
                    len: len_u32(value.len()),
                }),
                Op::Delete { .. } => None,
            };
            offset += op.encoded_len() as u64;
            location
        })
        .collect()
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
                let len = u32::from_le_bytes(payload.array()?) as usize;
                let checksum = u32::from_le_bytes(payload.array()?);
                let value = Bytes::copy_from_slice(payload.take(len)?);
                validate_value(&value).ok()?;
                if value_checksum(&key, &value) != checksum {
                    return None;
                }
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
    use crate::WriteBatch;
    use crate::wal::SegmentId;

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
        encode(SeqNo::new(seq), batch.ops(), &mut buf);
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
        let value_crc = value_checksum(b"a", b"1").to_le_bytes();
        #[rustfmt::skip]
        let expected_after_checksum = [
            27, 0, 0, 0,                // len
            1, 0, 0, 0, 0, 0, 0, 0,     // seq
            1, 0, 0, 0,                 // n_ops
            1,                          // tag: put
            1, 0, 0, 0, b'a',           // key
            1, 0, 0, 0,                 // value length
            value_crc[0], value_crc[1], value_crc[2], value_crc[3],
            b'1',                       // value
        ];
        assert_eq!(&buf[4..], &expected_after_checksum);
        assert_eq!(buf.len(), 35);
    }

    #[test]
    fn value_locations_point_at_each_value() {
        let batch = sample();
        let mut buf = vec![0xEE; 100]; // the record starts mid-segment
        let mut record = Vec::new();
        encode(SeqNo::new(1), batch.ops(), &mut record);
        buf.extend_from_slice(&record);
        let position = Position {
            segment: SegmentId::Log(SeqNo::new(1)),
            offset: 100,
        };

        let locations = value_locations(position, batch.ops());
        assert_eq!(locations.len(), batch.len());
        for (op, location) in batch.ops().iter().zip(locations) {
            match (op, location) {
                (Op::Put { key, value }, Some(location)) => {
                    let start = location.offset as usize;
                    let stored = u32::from_le_bytes(buf[start..start + 4].try_into().unwrap());
                    let bytes = &buf[start + 4..start + 4 + location.len as usize];
                    assert_eq!(bytes, value.as_ref());
                    assert_eq!(stored, value_checksum(key, value));
                }
                (Op::Delete { .. }, None) => {}
                other => panic!("mismatched location {other:?}"),
            }
        }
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
