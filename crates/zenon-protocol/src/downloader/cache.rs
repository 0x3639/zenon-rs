//! Momentums waiting for the importer, bounded by number and by memory.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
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
#[derive(Default)]
pub(super) struct BlockCache {
    blocks: HashMap<Hash, CachedBlock>,
    /// Sum of `bytes` over `blocks`.
    bytes: u64,
    /// The size of momentums refused or evicted for lack of room, until they are cached.
    turned_away: HashMap<Hash, u64>,
}

impl BlockCache {
    pub(super) fn len(&self) -> usize {
        self.blocks.len()
    }

    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(super) fn contains(&self, hash: &Hash) -> bool {
        self.blocks.contains_key(hash)
    }

    pub(super) fn get(&self, hash: &Hash) -> Option<&CachedBlock> {
        self.blocks.get(hash)
    }

    fn fits(&self, bytes: u64) -> bool {
        self.blocks.len() < BLOCK_CACHE_LIMIT
            && bytes <= BLOCK_CACHE_MAX_BYTES.saturating_sub(self.bytes)
    }

    /// Caches `block`, evicting momentums above it when there is no room, highest first. When
    /// even that would not make room nothing is evicted, and it reports false.
    ///
    /// The next momentum the importer needs is `head_of_line` and always admitted, so one
    /// momentum larger than the budget cannot hold up the sync. The cache then holds it alone.
    pub(super) fn admit(&mut self, hash: Hash, block: CachedBlock, head_of_line: bool) -> bool {
        if !self.fits(block.bytes) && !self.make_room(block.height, block.bytes, head_of_line) {
            self.turned_away.insert(hash, block.bytes);
            return false;
        }
        self.turned_away.remove(&hash);
        self.bytes += block.bytes;
        if let Some(replaced) = self.blocks.insert(hash, block) {
            self.bytes -= replaced.bytes;
        }
        true
    }

    fn make_room(&mut self, height: u64, bytes: u64, head_of_line: bool) -> bool {
        let mut above: Vec<(u64, Hash)> = Vec::new();
        let mut kept_bytes = 0;
        for (hash, cached) in &self.blocks {
            if cached.height > height {
                above.push((cached.height, *hash));
            } else {
                kept_bytes += cached.bytes;
            }
        }
        let kept = self.blocks.len() - above.len();
        if !head_of_line
            && (kept >= BLOCK_CACHE_LIMIT
                || bytes > BLOCK_CACHE_MAX_BYTES.saturating_sub(kept_bytes))
        {
            return false;
        }
        above.sort_unstable_by_key(|&(at, _)| Reverse(at));
        for (_, hash) in above {
            if self.fits(bytes) {
                break;
            }
            if let Some(evicted) = self.remove(&hash) {
                self.turned_away.insert(hash, evicted.bytes);
            }
        }
        true
    }

    pub(super) fn remove(&mut self, hash: &Hash) -> Option<CachedBlock> {
        let removed = self.blocks.remove(hash)?;
        self.bytes -= removed.bytes;
        Some(removed)
    }

    /// Drops `hash` and its size, once it is of no more use.
    pub(super) fn forget(&mut self, hash: &Hash) {
        self.remove(hash);
        self.turned_away.remove(hash);
    }

    /// Drops everything `id` delivered. Its sizes are not kept: a peer that forged one
    /// momentum has no say in when others are fetched again.
    pub(super) fn drop_from(&mut self, id: &str) {
        let bytes = &mut self.bytes;
        self.blocks.retain(|_, cached| {
            let keep = &*cached.deliverer != id;
            if !keep {
                *bytes -= cached.bytes;
            }
            keep
        });
    }

    /// Picks the hashes of `line`, the front of the queue, that were turned away and would be
    /// again: what is cached below them leaves no room. The first is never held back.
    pub(super) fn without_room(&self, line: &[(u64, Hash)]) -> HashSet<Hash> {
        let mut waiting = HashSet::new();
        if self.turned_away.is_empty() {
            return waiting;
        }
        let mut below = 0;
        for (at, (_, hash)) in line.iter().enumerate() {
            if let Some(cached) = self.blocks.get(hash) {
                below += cached.bytes;
            } else if let Some(&bytes) = self.turned_away.get(hash) {
                if at > 0 && bytes > BLOCK_CACHE_MAX_BYTES.saturating_sub(below) {
                    waiting.insert(*hash);
                }
            }
        }
        waiting
    }

    #[cfg(test)]
    pub(super) fn blocks(&self) -> &HashMap<Hash, CachedBlock> {
        &self.blocks
    }

    #[cfg(test)]
    pub(super) fn turned_away(&self) -> &HashMap<Hash, u64> {
        &self.turned_away
    }
}

const _: () = assert!(
    size_of::<DetailedMomentum>() + size_of::<(Hash, CachedBlock)>() + size_of::<(Hash, u64)>()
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
