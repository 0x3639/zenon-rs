//! Momentum lookups, height ranges, and `PrefetchMomentum` (`chain/momentum/momentum.go`).

use std::fmt::Display;

use zenon_common::storage::KvRead;
use zenon_common::types::{is_embedded_address, AccountHeader, Address, Hash, HashHeight};
use zenon_nom::{
    deserialize_momentum, deserialize_momentum_header, DetailedMomentum, Momentum, MomentumHeader,
};

use crate::error::ChainError;
use crate::store::{read_entry_by_hash, read_entry_by_height, read_frontier_identifier};

use super::ledger_store::MomentumStore;

pub(crate) fn parse_momentum(
    res: Result<Option<Vec<u8>>, ChainError>,
) -> Result<Option<Momentum>, ChainError> {
    let Some(data) = res? else {
        return Ok(None);
    };
    Ok(Some(deserialize_momentum(&data)?))
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the frontier momentum, or `Ok(None)` if empty.
    pub fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        let height = read_frontier_identifier(&self.kv)?.height;
        parse_momentum(read_entry_by_height(&self.kv, height)).map_err(|e| {
            ChainError::Other(format!(
                "momentum store: frontier momentum entry at height {height}: {e}"
            ))
        })
    }

    /// Returns the momentum with `hash`, or `Ok(None)` if absent.
    pub fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, ChainError> {
        parse_momentum(read_entry_by_hash(&self.kv, hash))
    }

    /// Returns up to `count` momentums starting from `block_hash` (ascending if `higher`,
    /// descending-capped range ending at `block_hash` if `!higher`).
    pub fn get_momentums_by_hash(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        let Some(momentum) = self.get_momentum_by_hash(block_hash)? else {
            return Ok(Vec::new());
        };
        self.get_momentums_by_height(momentum.height, higher, count)
    }

    /// Returns the momentum at `height`, or `Ok(None)` if absent.
    pub fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        parse_momentum(read_entry_by_height(&self.kv, height))
    }

    /// Identifier of the frontier momentum ([`HashHeight::ZERO`] if empty), without decoding
    /// that momentum.
    pub fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError> {
        read_frontier_identifier(&self.kv)
    }

    /// [`Self::get_momentum_by_height`] without the content: for callers that need the identity
    /// of many momentums, whose content may list thousands of blocks each.
    pub fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<MomentumHeader>, ChainError> {
        let Some(data) = read_entry_by_height(&self.kv, height)? else {
            return Ok(None);
        };
        Ok(Some(deserialize_momentum_header(&data)?))
    }

    /// [`Self::get_momentum_by_hash`] without the content.
    pub fn get_momentum_header_by_hash(
        &self,
        hash: Hash,
    ) -> Result<Option<MomentumHeader>, ChainError> {
        let Some(data) = read_entry_by_hash(&self.kv, hash)? else {
            return Ok(None);
        };
        Ok(Some(deserialize_momentum_header(&data)?))
    }

    /// Returns up to `count` momentums around `height` with exact Go `uint64` wraparound parity.
    pub fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        let (from, to) = if higher {
            (height, height.wrapping_add(count))
        } else {
            let to = height.wrapping_add(1);
            let from = if to <= count { 1 } else { to - count };
            (from, to)
        };
        self.get_momentums_by_range(from, to)
    }

    /// Loads all confirmed account blocks referenced in `momentum.content` into a [`DetailedMomentum`].
    pub fn prefetch_momentum(&self, momentum: &Momentum) -> Result<DetailedMomentum, ChainError> {
        self.listed_blocks(momentum, |_| false)
    }

    /// Like [`Self::prefetch_momentum`], but passes over the blocks that lost their place. These
    /// are blocks of contracts (see [`Self::get_account_block`]), and neither a rollback nor the
    /// rebuild of the chain cache needs them (`PruneTargetsAtHeight`).
    pub(crate) fn stored_blocks_of(
        &self,
        momentum: &Momentum,
    ) -> Result<DetailedMomentum, ChainError> {
        self.listed_blocks(momentum, is_embedded_address)
    }

    fn listed_blocks(
        &self,
        momentum: &Momentum,
        may_be_missing: impl Fn(Address) -> bool,
    ) -> Result<DetailedMomentum, ChainError> {
        let failed = |reason: &dyn Display| {
            ChainError::Other(format!(
                "error while prefetching account-blocks for insert-momentum event. {reason}"
            ))
        };
        let mut account_blocks = Vec::with_capacity(momentum.content.len());
        for header in &momentum.content {
            let AccountHeader {
                address,
                hash_height: HashHeight { hash, height },
            } = *header;
            let block = self.get_account_block_by_height(address, height);
            match block.map_err(|err| failed(&err))? {
                Some(block) if block.hash == hash => account_blocks.push(block),
                _ if may_be_missing(address) => {}
                Some(other) => {
                    return Err(failed(&format_args!(
                        "account-block at height {height} of {address} is {}, not {hash}",
                        other.hash
                    )))
                }
                None => {
                    let reason = format_args!("missing account block for header {header:?}");
                    return Err(failed(&reason));
                }
            }
        }
        Ok(DetailedMomentum::new(momentum.clone(), account_blocks))
    }

    fn get_momentums_by_range(&self, from: u64, mut to: u64) -> Result<Vec<Momentum>, ChainError> {
        let frontier_height = read_frontier_identifier(&self.kv)?.height;
        let max_to = frontier_height.saturating_add(1);
        if to > max_to {
            to = max_to;
        }
        if from >= to {
            return Ok(Vec::new());
        }
        let len = usize::try_from((to - from).min(1024)).unwrap_or(0);
        let mut list = Vec::with_capacity(len);
        for i in from..to {
            let momentum = self.get_momentum_by_height(i)?;
            let Some(momentum) = momentum else {
                return Err(ChainError::Other(format!(
                    "momentum at height {i} is missing below frontier {frontier_height}"
                )));
            };
            list.push(momentum);
        }
        Ok(list)
    }
}
