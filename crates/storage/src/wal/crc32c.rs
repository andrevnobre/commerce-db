//! CRC-32C (Castagnoli), the checksum of ext4, iSCSI, LevelDB and RocksDB.
//!
//! Table-driven, eight bytes at a time ("slicing-by-8", Intel 2006). The
//! one-byte-at-a-time version was enough for the log, where a sync per
//! write dwarfs it; table reads check a 4 KiB block each, and there it took
//! about 11 µs of a 10 µs-class read. Eight tables let each step fold eight
//! bytes into the remainder with eight independent lookups. Hardware
//! instructions would be faster still, but need `unsafe`, which the
//! workspace denies.
/// The Castagnoli polynomial `0x1EDC6F41`, bit-reversed because the
/// algorithm consumes each byte least significant bit first.
const POLYNOMIAL: u32 = 0x82F6_3B78;

/// `TABLES[0][b]` is the effect of byte `b` on the running remainder;
/// `TABLES[k][b]` the effect of byte `b` followed by `k` zero bytes. Computed
/// at compile time.
const TABLES: [[u32; 256]; 8] = build_tables();

const fn build_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    tables[0] = build_table();
    let mut k = 1;
    while k < 8 {
        let mut byte = 0;
        while byte < 256 {
            let previous = tables[k - 1][byte];
            tables[k][byte] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            byte += 1;
        }
        k += 1;
    }
    tables
}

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
    !parts.iter().fold(!0u32, |crc, part| update(crc, part))
}

/// Folds `bytes` into the running remainder `crc`.
fn update(mut crc: u32, bytes: &[u8]) -> u32 {
    let (chunks, rest) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let low = crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let t = &TABLES;
        crc = t[7][(low & 0xFF) as usize]
            ^ t[6][((low >> 8) & 0xFF) as usize]
            ^ t[5][((low >> 16) & 0xFF) as usize]
            ^ t[4][(low >> 24) as usize]
            ^ t[3][chunk[4] as usize]
            ^ t[2][chunk[5] as usize]
            ^ t[1][chunk[6] as usize]
            ^ t[0][chunk[7] as usize];
    }
    for &byte in rest {
        crc = TABLES[0][((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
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

    /// The bit-by-bit definition, to check the tables against.
    fn reference(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ POLYNOMIAL
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn eight_at_a_time_matches_the_definition_at_every_length() {
        let data: Vec<u8> = (0..300u32).map(|i| (i * 31 + 7) as u8).collect();
        for start in 0..9 {
            for end in start..data.len() {
                assert_eq!(crc32c(&data[start..end]), reference(&data[start..end]));
            }
        }
    }

    #[test]
    fn parts_hash_like_their_concatenation() {
        assert_eq!(crc32c_of_parts(&[b"1234", b"", b"56789"]), 0xE306_9283);
        let long: Vec<u8> = (0..100).collect();
        assert_eq!(
            crc32c_of_parts(&[&long[..13], &long[13..61], &long[61..]]),
            crc32c(&long)
        );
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
