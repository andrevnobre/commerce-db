//! A Bloom filter over a table's user keys.
//!
//! `m` bits and `k` probes per key. Adding a key sets its `k` bits; a key
//! whose bits are not all set was never added. The `k` positions come from
//! one 64-bit hash by double hashing — `h1 + i·h2` — which does about as
//! well as `k` independent hashes (Kirsch and Mitzenmacher, 2006).
//!
//! Encoded as the bit array followed by one byte holding `k`, so a reader
//! needs nothing else to use it.

/// The hash of a key for the filter: FNV-1a over its bytes, then the
/// MurmurHash3 finalizer so every input bit affects every output bit. FNV
/// alone mixes the last bytes poorly, and keys that share a prefix differ
/// mostly there.
pub(super) fn hash(key: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325_u64;
    for &byte in key {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ (h >> 33)
}

/// The bit positions of a key's hash in a filter of `bits` bits.
fn probes(hash: u64, k: u8, bits: u64) -> impl Iterator<Item = u64> {
    let h1 = hash;
    // Odd, so the probes do not cycle early when `bits` is a power of two.
    let h2 = hash.rotate_left(32) | 1;
    (0..u64::from(k)).map(move |i| h1.wrapping_add(i.wrapping_mul(h2)) % bits)
}

/// Builds the filter for keys with these hashes.
pub(super) fn build(hashes: &[u64], bits_per_key: usize) -> Vec<u8> {
    // k = bits per key × ln 2 minimises false positives.
    let k = ((bits_per_key as f64 * std::f64::consts::LN_2).round() as u8).clamp(1, 30);
    let bits = (hashes.len() * bits_per_key).max(64).next_multiple_of(8);
    let mut filter = vec![0u8; bits / 8 + 1];
    for &hash in hashes {
        for bit in probes(hash, k, bits as u64) {
            filter[(bit / 8) as usize] |= 1 << (bit % 8);
        }
    }
    filter[bits / 8] = k;
    filter
}

/// A filter read back from a table.
#[derive(Debug, Clone)]
pub(super) struct Bloom {
    bits: Vec<u8>,
    k: u8,
}

impl Bloom {
    /// `None` if the encoding is malformed.
    pub(super) fn decode(bytes: &[u8]) -> Option<Bloom> {
        let (&k, bits) = bytes.split_last()?;
        if bits.is_empty() || !(1..=30).contains(&k) {
            return None;
        }
        Some(Bloom {
            bits: bits.to_vec(),
            k,
        })
    }

    /// Whether a key with this hash may have been added. `false` is certain.
    pub(super) fn may_contain(&self, hash: u64) -> bool {
        let bits = self.bits.len() as u64 * 8;
        probes(hash, self.k, bits).all(|bit| self.bits[(bit / 8) as usize] & (1 << (bit % 8)) != 0)
    }

    /// Bytes the filter holds in memory.
    pub(super) fn len(&self) -> usize {
        self.bits.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN_EMPTY: u64 = 17_280_346_270_528_514_342;
    const GOLDEN_KEY: u64 = 10_762_432_559_788_166_563;
    const GOLDEN_FILTER: u32 = 360_787_669;

    fn key(i: u32) -> Vec<u8> {
        format!("t7/Product/p{i}").into_bytes()
    }

    #[test]
    fn added_keys_are_always_found() {
        let hashes: Vec<u64> = (0..5000).map(|i| hash(&key(i))).collect();
        let bloom = Bloom::decode(&build(&hashes, 10)).unwrap();
        assert!(hashes.iter().all(|&h| bloom.may_contain(h)));
    }

    #[test]
    fn ten_bits_per_key_gives_about_one_percent_false_positives() {
        let hashes: Vec<u64> = (0..10_000).map(|i| hash(&key(i))).collect();
        let bloom = Bloom::decode(&build(&hashes, 10)).unwrap();
        let false_positives = (10_000..110_000)
            .filter(|&i| bloom.may_contain(hash(&key(i))))
            .count();
        let rate = false_positives as f64 / 100_000.0;
        assert!(rate < 0.015, "false positive rate {rate}");
        assert_eq!(bloom.len(), 10_000 * 10 / 8);
    }

    /// The hash and the probes are part of the file format: a table
    /// written before a change to either would answer "surely not" for keys
    /// it holds. Changing them needs a new format version.
    #[test]
    fn the_hash_and_probes_are_fixed_by_the_format() {
        assert_eq!(hash(b""), GOLDEN_EMPTY);
        assert_eq!(hash(b"t7/Product/shirt-7"), GOLDEN_KEY);
        let filter = build(&[hash(b"a"), hash(b"b")], 10);
        let fingerprint = crate::wal::crc32c::crc32c(&filter);
        assert_eq!(fingerprint, GOLDEN_FILTER);
    }

    #[test]
    fn an_empty_filter_finds_nothing() {
        let bloom = Bloom::decode(&build(&[], 10)).unwrap();
        assert!(!bloom.may_contain(hash(b"anything")));
    }

    #[test]
    fn malformed_filters_are_refused() {
        assert!(Bloom::decode(&[]).is_none());
        assert!(Bloom::decode(&[0xFF, 0]).is_none(), "k = 0");
        assert!(Bloom::decode(&[7]).is_none(), "no bits");
    }
}
