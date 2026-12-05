//! A cache of data blocks, shared by every table of a storage.
//!
//! Reading a data block costs a positioned read, a CRC-32C over it — most
//! of a `get`, as #65 measured — and parsing. The cache keeps blocks that
//! already passed their checksum, so a hot read skips all three. It holds
//! data blocks only: each open table keeps its index and filter in memory
//! anyway.
//!
//! It is split into shards, each with its own lock and its own share of the
//! capacity, so readers on different threads rarely wait for each other.
//! Inside a shard, the block read least recently is evicted first (LRU).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use bytes::Bytes;

/// Shards: a power of two, so a block's shard is a few bits of its hash.
const SHARDS: usize = 16;

/// What the cache charges for a block beyond its bytes: the map entries
/// that track it.
const OVERHEAD: usize = 64;

/// A block: the table it belongs to and its offset in that table's file.
type BlockId = (u64, u64);

/// Checked data blocks, up to a fixed number of bytes.
#[derive(Debug)]
pub struct BlockCache {
    shards: Vec<Mutex<Shard>>,
    shard_capacity: usize,
}

#[derive(Debug, Default)]
struct Shard {
    blocks: HashMap<BlockId, (Bytes, u64)>,
    /// The blocks by when they were last read: the first is evicted first.
    by_use: BTreeMap<u64, BlockId>,
    clock: u64,
    size: usize,
    hits: u64,
    misses: u64,
}

/// How a cache is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Bytes held, counting a small overhead per block.
    pub size: usize,
    /// Blocks held.
    pub blocks: usize,
    /// Reads served from the cache.
    pub hits: u64,
    /// Reads that had to go to the file.
    pub misses: u64,
}

impl BlockCache {
    /// A cache that holds up to `capacity` bytes. Zero turns it off.
    pub fn new(capacity: usize) -> BlockCache {
        BlockCache {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            shard_capacity: capacity / SHARDS,
        }
    }

    fn shard(&self, id: BlockId) -> std::sync::MutexGuard<'_, Shard> {
        // Blocks of one table sit at increasing offsets; mixing both halves
        // spreads neighbours over the shards.
        let hash = (id.0 ^ (id.1 >> 12)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.shards[(hash >> 60) as usize % SHARDS]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The block at `offset` of table `table`, if held.
    pub fn get(&self, table: u64, offset: u64) -> Option<Bytes> {
        let id = (table, offset);
        let mut shard = self.shard(id);
        let shard = &mut *shard;
        shard.clock += 1;
        let clock = shard.clock;
        match shard.blocks.get_mut(&id) {
            Some((block, used)) => {
                shard.by_use.remove(used);
                *used = clock;
                shard.by_use.insert(clock, id);
                shard.hits += 1;
                Some(block.clone())
            }
            None => {
                shard.misses += 1;
                None
            }
        }
    }

    /// Keeps `block`, evicting the least recently read blocks to make room.
    /// A block larger than a shard's share is not kept.
    pub fn insert(&self, table: u64, offset: u64, block: Bytes) {
        let cost = block.len() + OVERHEAD;
        if cost > self.shard_capacity {
            return;
        }
        let id = (table, offset);
        let mut shard = self.shard(id);
        let shard = &mut *shard;
        shard.clock += 1;
        let clock = shard.clock;
        if let Some((old, used)) = shard.blocks.insert(id, (block, clock)) {
            shard.by_use.remove(&used);
            shard.size -= old.len() + OVERHEAD;
        }
        shard.by_use.insert(clock, id);
        shard.size += cost;
        while shard.size > self.shard_capacity {
            let (_, oldest) = shard.by_use.pop_first().expect("a full shard holds blocks");
            let (evicted, _) = shard
                .blocks
                .remove(&oldest)
                .expect("tracked blocks are held");
            shard.size -= evicted.len() + OVERHEAD;
        }
    }

    /// Size and hit counts, summed over the shards.
    pub fn stats(&self) -> CacheStats {
        let mut stats = CacheStats::default();
        for shard in &self.shards {
            let shard = shard.lock().unwrap_or_else(PoisonError::into_inner);
            stats.size += shard.size;
            stats.blocks += shard.blocks.len();
            stats.hits += shard.hits;
            stats.misses += shard.misses;
        }
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_fits_and_evicts_the_least_recently_read() {
        // One block id per shard would spread; use a tiny cache and count.
        let cache = BlockCache::new(SHARDS * (100 + OVERHEAD) * 2);
        let block = Bytes::from(vec![7; 100]);
        // Fill one table's blocks well past the capacity.
        for offset in 0..1000 {
            cache.insert(1, offset * 4096, block.clone());
        }
        let stats = cache.stats();
        assert!(stats.size <= SHARDS * (100 + OVERHEAD) * 2);
        assert!(stats.blocks <= SHARDS * 2);
        // The last block inserted is held; reading it keeps it.
        assert_eq!(cache.get(1, 999 * 4096), Some(block.clone()));
        assert_eq!(cache.get(1, 0), None);
        let stats = cache.stats();
        assert_eq!((stats.hits, stats.misses), (1, 1));
    }

    #[test]
    fn a_read_protects_a_block_from_eviction() {
        // Everything in one shard: a capacity of two blocks per shard.
        let cache = BlockCache::new(SHARDS * (100 + OVERHEAD) * 2);
        let block = Bytes::from(vec![1; 100]);
        // Find three ids that land in the same shard.
        let index = |id: BlockId| {
            let hash = (id.0 ^ (id.1 >> 12)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            (hash >> 60) as usize % SHARDS
        };
        let same: Vec<u64> = (0..)
            .map(|n| n * 4096)
            .filter(|offset| index((1, *offset)) == index((1, 0)))
            .take(3)
            .collect();
        cache.insert(1, same[0], block.clone());
        cache.insert(1, same[1], block.clone());
        assert!(cache.get(1, same[0]).is_some());
        cache.insert(1, same[2], block.clone());
        assert!(cache.get(1, same[0]).is_some(), "recently read: kept");
        assert!(
            cache.get(1, same[1]).is_none(),
            "least recently read: evicted"
        );
        assert!(cache.get(1, same[2]).is_some());
    }

    #[test]
    fn zero_capacity_holds_nothing() {
        let cache = BlockCache::new(0);
        cache.insert(1, 0, Bytes::from_static(b"block"));
        assert_eq!(cache.get(1, 0), None);
    }
}
