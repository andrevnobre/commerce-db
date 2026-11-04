//! CRC-32C (Castagnoli), the checksum of ext4, iSCSI, LevelDB and RocksDB.
//!
//! Table-driven, one byte at a time. Hardware instructions are an order of
//! magnitude faster, but a sync per write bounds the log far below what this
//! version computes; if that changes, only this function changes.

/// The Castagnoli polynomial `0x1EDC6F41`, bit-reversed because the
/// algorithm consumes each byte least significant bit first.
const POLYNOMIAL: u32 = 0x82F6_3B78;

/// The effect of each possible byte on the running remainder, computed at
/// compile time.
const TABLE: [u32; 256] = build_table();

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
}

/// The CRC-32C of `bytes`.
pub(crate) fn crc32c(bytes: &[u8]) -> u32 {
    crc32c_of_parts(&[bytes])
}

/// The CRC-32C of the concatenation of `parts`, without concatenating them.
pub(crate) fn crc32c_of_parts(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for &byte in parts.iter().copied().flatten() {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_published_test_vectors() {
        // The standard check value, and the vectors from RFC 3720 (iSCSI),
        // appendix B.4.
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0x00; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(&[0xFF; 32]), 0x62A8_AB43);
        let ascending: Vec<u8> = (0..32).collect();
        assert_eq!(crc32c(&ascending), 0x46DD_794E);
    }

    #[test]
    fn parts_hash_like_their_concatenation() {
        assert_eq!(crc32c_of_parts(&[b"1234", b"", b"56789"]), 0xE306_9283);
    }

    #[test]
    fn detects_any_single_bit_flip() {
        let data = b"set_price product:42 1999".to_vec();
        let expected = crc32c(&data);
        for byte in 0..data.len() {
            for bit in 0..8 {
                let mut flipped = data.clone();
                flipped[byte] ^= 1 << bit;
                assert_ne!(crc32c(&flipped), expected, "byte {byte} bit {bit}");
            }
        }
    }
}
