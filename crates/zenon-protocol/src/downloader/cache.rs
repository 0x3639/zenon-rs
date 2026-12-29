//! Momentums waiting for the importer, bounded by number and by memory.

use std::collections::{BTreeMap, HashMap};
use std::mem::size_of;
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;

use zenon_common::math::WireInt;
use zenon_common::types::{AccountHeader, Hash};
use zenon_nom::{AccountBlock, DetailedMomentum};

use super::BLOCK_CACHE_LIMIT;

/// Most memory the cached momentums may take (`BlockCacheMaxBytes`).
pub const BLOCK_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// What the momentum itself and its cache entry take, rounded up.
const MOMENTUM_BYTES: u64 = 512;
/// What an account-block takes without its payloads, and its place in a list, rounded up.
const ACCOUNT_BLOCK_BYTES: u64 = 512 + 8;
/// What a content entry takes, rounded up.
const CONTENT_ENTRY_BYTES: u64 = 64;

#[derive(Clone)]
pub(super) struct CachedBlock {
    pub(super) dm: Arc<DetailedMomentum>,
    /// Who delivered it, in reply to a request for its hash.
    pub(super) deliverer: Arc<str>,
    /// The height its hash is queued at.
    pub(super) height: u64,
    /// The memory it takes ([`momentum_bytes`]).
    pub(super) bytes: u64,
}

/// The block cache of a session.
pub(super) struct BlockCache {
    blocks: HashMap<Hash, CachedBlock>,
    /// Exactly the hashes of `blocks`, by height.
    by_height: BTreeMap<u64, Hash>,
    /// Sum of `bytes` over `blocks`.
    bytes: u64,
    /// The size of momentums refused or evicted for lack of room, until they are cached.
    turned_away: HashMap<Hash, u64>,
    /// The usual size of the momentums that arrived last.
    usual_bytes: u64,
}

impl Default for BlockCache {
    fn default() -> Self {
        Self {
            blocks: HashMap::new(),
            by_height: BTreeMap::new(),
            bytes: 0,
            turned_away: HashMap::new(),
            // Both limits are reached at once, until something else is known.
            usual_bytes: BLOCK_CACHE_MAX_BYTES / BLOCK_CACHE_LIMIT as u64,
        }
    }
}

impl BlockCache {
    pub(super) fn len(&self) -> usize {
        self.blocks.len()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(super) fn contains(&self, hash: &Hash) -> bool {
        self.blocks.contains_key(hash)
    }

    pub(super) fn get(&self, hash: &Hash) -> Option<&CachedBlock> {
        self.blocks.get(hash)
    }

    /// What `hash` will take once it is here: what it took when there was no room for it, or else
    /// as much as others.
    pub(super) fn expected_bytes(&self, hash: &Hash) -> u64 {
        let known = self.turned_away.get(hash);
        known.copied().unwrap_or(self.usual_bytes)
    }

    /// What is left for others when `fetching` more momentums have arrived.
    pub(super) fn room_beside(&self, fetching: usize) -> u64 {
        let taken = self.bytes + self.usual_bytes.saturating_mul(fetching as u64);
        BLOCK_CACHE_MAX_BYTES.saturating_sub(taken)
    }

    /// Caches `block`, evicting momentums above it when there is no room, highest first. When
    /// even that would not make room nothing is evicted, and it returns `None`. Otherwise it
    /// returns what it evicted.
    ///
    /// The next momentum the importer needs is `head_of_line` and always admitted, so one
    /// momentum larger than the budget cannot hold up the sync. The cache then holds it alone.
    pub(super) fn admit(
        &mut self,
        hash: Hash,
        block: CachedBlock,
        head_of_line: bool,
    ) -> Option<Vec<Hash>> {
        self.usual_bytes = (self.usual_bytes * 63 + block.bytes) / 64;
        let mut evicted = Vec::new();
        let mut freed = 0;
        let mut above = self.by_height.range((Excluded(block.height), Unbounded));
        let fits = loop {
            if self.blocks.len() - evicted.len() < BLOCK_CACHE_LIMIT
                && block.bytes <= BLOCK_CACHE_MAX_BYTES.saturating_sub(self.bytes - freed)
            {
                break true;
            }
            let Some((_, highest)) = above.next_back() else {
                break head_of_line;
            };
            freed += self.blocks[highest].bytes;
            evicted.push(*highest);
        };
        if !fits {
            self.turned_away.insert(hash, block.bytes);
            return None;
        }
        for hash in &evicted {
            if let Some(evicted) = self.remove(hash) {
                self.turned_away.insert(*hash, evicted.bytes);
            }
        }
        self.forget(&hash);
        self.bytes += block.bytes;
        self.by_height.insert(block.height, hash);
        self.blocks.insert(hash, block);
        Some(evicted)
    }

    pub(super) fn remove(&mut self, hash: &Hash) -> Option<CachedBlock> {
        let removed = self.blocks.remove(hash)?;
        self.by_height.remove(&removed.height);
        self.bytes -= removed.bytes;
        Some(removed)
    }

    /// Drops `hash` and its size, once it is of no more use.
    pub(super) fn forget(&mut self, hash: &Hash) {
        self.remove(hash);
        self.turned_away.remove(hash);
    }

    /// Drops everything `id` delivered, and returns its hashes. Its sizes are not kept: a peer that
    /// forged one momentum has no say in when others are fetched again.
    pub(super) fn drop_from(&mut self, id: &str) -> Vec<Hash> {
        let from_it = self.blocks.iter().filter(|(_, c)| &*c.deliverer == id);
        let dropped: Vec<Hash> = from_it.map(|(hash, _)| *hash).collect();
        for hash in &dropped {
            self.remove(hash);
        }
        dropped
    }

    #[cfg(test)]
    pub(super) fn blocks(&self) -> &HashMap<Hash, CachedBlock> {
        &self.blocks
    }

    #[cfg(test)]
    pub(super) fn by_height(&self) -> &BTreeMap<u64, Hash> {
        &self.by_height
    }

    #[cfg(test)]
    pub(super) fn turned_away(&self) -> &HashMap<Hash, u64> {
        &self.turned_away
    }
}

const _: () = assert!(
    size_of::<DetailedMomentum>() + size_of::<(Hash, CachedBlock)>() + 2 * size_of::<(Hash, u64)>()
        <= MOMENTUM_BYTES as usize
        && size_of::<AccountBlock>() <= ACCOUNT_BLOCK_BYTES as usize
        && size_of::<AccountHeader>() <= CONTENT_ENTRY_BYTES as usize
);

/// How much memory `dm` takes, rather too much than too little
/// (`estimateDetailedMomentumBytes`).
///
/// Everything of arbitrary length counts, keys and signatures too: no hash covers them, so a
/// genuine momentum can carry megabytes there. Descendants are walked without recursion.
pub(super) fn momentum_bytes(dm: &DetailedMomentum) -> u64 {
    let momentum = &dm.momentum;
    let mut bytes = MOMENTUM_BYTES
        + momentum.content.0.capacity() as u64 * CONTENT_ENTRY_BYTES
        + payload(&momentum.data)
        + payload(&momentum.public_key)
        + payload(&momentum.signature)
        + slots(&dm.account_blocks);
    let mut levels = vec![dm.account_blocks.iter()];
    while let Some(level) = levels.last_mut() {
        let Some(block) = level.next() else {
            levels.pop();
            continue;
        };
        bytes += payload(&block.data) + payload(&block.public_key) + payload(&block.signature);
        if let WireInt::Oversized { mag_be, .. } = &block.amount {
            bytes += mag_be.len() as u64;
        }
        let descendants = &block.descendant_blocks.0;
        bytes += slots(descendants);
        if !descendants.is_empty() {
            levels.push(descendants.iter());
        }
    }
    bytes
}

fn payload(bytes: &Vec<u8>) -> u64 {
    bytes.capacity() as u64
}

fn slots(blocks: &Vec<AccountBlock>) -> u64 {
    blocks.capacity() as u64 * ACCOUNT_BLOCK_BYTES
}
