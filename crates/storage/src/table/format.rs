//! The bytes of a table: varints, block handles, block trailers and the
//! footer.

use bytes::Bytes;

use super::Kind;
use crate::wal::crc32c::{crc32c, crc32c_of_parts};
use crate::{Error, Result, SeqNo};

/// Identifies a table file.
pub(super) const MAGIC: [u8; 8] = *b"CDBTBL\0\0";

/// Format version, bumped whenever the layout changes.
pub(super) const VERSION: u16 = 1;

/// After each block: its compression (1 byte) and a CRC-32C of the block
/// and that byte (4 bytes).
pub(super) const BLOCK_TRAILER_LEN: usize = 5;

/// The only compression so far: none. The byte is there so compression can
/// come later without a new version.
pub(super) const NO_COMPRESSION: u8 = 0;

/// Filter handle (16), index handle (16), entries (8), version (2),
/// reserved (2), CRC-32C of all of that (4), magic (8).
pub(super) const FOOTER_LEN: usize = 56;

/// Where a block is: its offset and the length of its contents, trailer
/// not included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Handle {
    pub(super) offset: u64,
    pub(super) len: u64,
}

impl Handle {
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.offset);
        put_varint(out, self.len);
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Handle> {
        let mut reader = Reader(bytes);
        let handle = Handle {
            offset: reader.varint()?,
            len: reader.varint()?,
        };
        reader.0.is_empty().then_some(handle)
    }
}

/// A sequence number and kind in one fixed 8-byte word, as LevelDB packs
/// them: the number in the top 56 bits, the kind in the low byte.
pub(super) fn pack(seq: SeqNo, kind: Kind) -> u64 {
    let tag = match kind {
        Kind::Delete => 0,
        Kind::Put => 1,
    };
    (seq.get() << 8) | tag
}

pub(super) fn unpack(word: u64) -> Option<(SeqNo, Kind)> {
    let kind = match word & 0xFF {
        0 => Kind::Delete,
        1 => Kind::Put,
        _ => return None,
    };
    Some((SeqNo::new(word >> 8), kind))
}

/// The largest sequence number a table can hold: 56 bits.
pub(super) const MAX_SEQ: u64 = (1 << 56) - 1;

/// Appends `value` as a LEB128 varint: 7 bits per byte, low bits first,
/// the top bit set on every byte but the last. Values under 128 take one
/// byte.
pub(super) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Reads fields off the front of a byte slice; `None` when they run out or
/// are malformed.
pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for (i, &byte) in self.0.iter().enumerate().take(10) {
            let bits = u64::from(byte & 0x7F);
            if i == 9 && byte > 1 {
                return None; // more than 64 bits
            }
            value |= bits << (7 * i);
            if byte & 0x80 == 0 {
                self.0 = &self.0[i + 1..];
                return Some(value);
            }
        }
        None
    }

    pub(super) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        if self.0.len() < len {
            return None;
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(taken)
    }

    pub(super) fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("8 bytes")))
    }
}

/// Appends the trailer of a block whose contents are `block`.
pub(super) fn put_trailer(out: &mut Vec<u8>, block: &[u8]) {
    let crc = crc32c_of_parts(&[block, &[NO_COMPRESSION]]);
    out.push(NO_COMPRESSION);
    out.extend_from_slice(&crc.to_le_bytes());
}

/// Checks a block read with its trailer and returns its contents.
pub(super) fn check_block(mut raw: Bytes, what: &str, handle: Handle) -> Result<Bytes> {
    let corrupt = |problem: &str| {
        Error::Corruption(format!(
            "table {what} block at offset {}: {problem}",
            handle.offset
        ))
    };
    if raw.len() < BLOCK_TRAILER_LEN {
        return Err(corrupt("shorter than its trailer"));
    }
    let trailer = raw.split_off(raw.len() - BLOCK_TRAILER_LEN);
    let stored = u32::from_le_bytes([trailer[1], trailer[2], trailer[3], trailer[4]]);
    if crc32c_of_parts(&[&raw, &trailer[..1]]) != stored {
        return Err(corrupt("fails its checksum"));
    }
    if trailer[0] != NO_COMPRESSION {
        return Err(corrupt(&format!("unknown compression {}", trailer[0])));
    }
    Ok(raw)
}

/// The fixed-size end of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Footer {
    pub(super) filter: Handle,
    pub(super) index: Handle,
    pub(super) entries: u64,
}

impl Footer {
    pub(super) fn encode(&self) -> [u8; FOOTER_LEN] {
        let mut out = [0u8; FOOTER_LEN];
        let fields = [
            self.filter.offset,
            self.filter.len,
            self.index.offset,
            self.index.len,
            self.entries,
        ];
        for (i, field) in fields.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&field.to_le_bytes());
        }
        out[40..42].copy_from_slice(&VERSION.to_le_bytes());
        // 42..44 reserved, zero.
        let crc = crc32c(&out[..44]);
        out[44..48].copy_from_slice(&crc.to_le_bytes());
        out[48..56].copy_from_slice(&MAGIC);
        out
    }

    pub(super) fn decode(bytes: &[u8]) -> std::result::Result<Footer, String> {
        if bytes.len() != FOOTER_LEN {
            return Err(format!("footer is {} bytes", bytes.len()));
        }
        if bytes[48..56] != MAGIC {
            return Err("not a table file".into());
        }
        let stored = u32::from_le_bytes(bytes[44..48].try_into().expect("4 bytes"));
        if crc32c(&bytes[..44]) != stored {
            return Err("footer fails its checksum".into());
        }
        let version = u16::from_le_bytes([bytes[40], bytes[41]]);
        if version != VERSION {
            return Err(format!("unsupported table format version {version}"));
        }
        if bytes[42..44] != [0, 0] {
            return Err("reserved footer bytes are not zero".into());
        }
        let mut reader = Reader(bytes);
        let mut field = || reader.u64().expect("footer holds five fields");
        Ok(Footer {
            filter: Handle {
                offset: field(),
                len: field(),
            },
            index: Handle {
                offset: field(),
                len: field(),
            },
            entries: field(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip_at_every_width() {
        for value in [
            0,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut out = Vec::new();
            put_varint(&mut out, value);
            let mut reader = Reader(&out);
            assert_eq!(reader.varint(), Some(value));
            assert!(reader.0.is_empty());
        }
        let mut one = Vec::new();
        put_varint(&mut one, 100);
        assert_eq!(one.len(), 1, "small numbers take one byte");
        assert_eq!(Reader(&[0x80]).varint(), None, "cut short");
        assert_eq!(Reader(&[0xFF; 11]).varint(), None, "too long");
    }

    #[test]
    fn packing_keeps_sequence_and_kind() {
        for (seq, kind) in [(0, Kind::Delete), (7, Kind::Put), (MAX_SEQ, Kind::Put)] {
            assert_eq!(
                unpack(pack(SeqNo::new(seq), kind)),
                Some((SeqNo::new(seq), kind))
            );
        }
        assert_eq!(unpack(2), None, "unknown kind");
    }

    #[test]
    fn footers_round_trip_and_refuse_damage() {
        let footer = Footer {
            filter: Handle {
                offset: 10,
                len: 20,
            },
            index: Handle { offset: 35, len: 7 },
            entries: 99,
        };
        let bytes = footer.encode();
        assert_eq!(Footer::decode(&bytes), Ok(footer));
        for at in 0..FOOTER_LEN {
            let mut damaged = bytes;
            damaged[at] ^= 0x10;
            assert!(Footer::decode(&damaged).is_err(), "byte {at}");
        }
    }
}
