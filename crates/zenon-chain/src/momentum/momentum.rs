//! Momentum lookups, height ranges, and `PrefetchMomentum` (`chain/momentum/momentum.go`).

use zenon_common::db::{get_entry_by_hash, get_entry_by_height, get_frontier_identifier, DbError};
use zenon_common::types::Hash;
use zenon_nom::{deserialize_momentum, DetailedMomentum, Momentum};

use crate::error::ChainError;

use super::ledger_store::MomentumStore;

pub(crate) fn parse_momentum(
    res: Result<Vec<u8>, DbError>,
) -> Result<Option<Momentum>, ChainError> {
    let data = match res {
        Ok(d) => d,
        Err(DbError::NotFound) => return Ok(None),
        Err(e) => return Err(ChainError::Db(e)),
    };
    Ok(Some(deserialize_momentum(&data)?))
}

impl MomentumStore {
    pub(crate) fn get_frontier_momentum_impl(&self) -> Result<Option<Momentum>, ChainError> {
        let height = get_frontier_identifier(&*self.db).height;
        parse_momentum(get_entry_by_height(&*self.db, height)).map_err(|e| {
            ChainError::Other(format!(
                "momentum store: frontier momentum entry at height {height}: {e}"
            ))
        })
    }

    pub(crate) fn get_momentum_by_hash_impl(
        &self,
        hash: Hash,
    ) -> Result<Option<Momentum>, ChainError> {
        parse_momentum(get_entry_by_hash(&*self.db, hash))
    }

    pub(crate) fn get_momentums_by_hash_impl(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        let Some(momentum) = self.get_momentum_by_hash_impl(block_hash)? else {
            return Ok(Vec::new());
        };
        self.get_momentums_by_height_impl(momentum.height, higher, count)
    }

    pub(crate) fn get_momentum_by_height_impl(
        &self,
        height: u64,
    ) -> Result<Option<Momentum>, ChainError> {
        parse_momentum(get_entry_by_height(&*self.db, height))
    }

    pub(crate) fn get_momentums_by_height_impl(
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

    pub(crate) fn prefetch_momentum_impl(
        &self,
        momentum: &Momentum,
    ) -> Result<DetailedMomentum, ChainError> {
        let mut account_blocks = Vec::with_capacity(momentum.content.len());
        for header in &momentum.content {
            let block = self.get_account_block_impl(*header).map_err(|err| {
                ChainError::Other(format!(
                    "error while prefetching account-blocks for insert-momentum event. {err}"
                ))
            })?;
            let Some(block) = block else {
                return Err(ChainError::Other(format!(
                    "error while prefetching account-blocks for insert-momentum event. missing account block for header {header:?}"
                )));
            };
            account_blocks.push(block);
        }

        Ok(DetailedMomentum::new(momentum.clone(), account_blocks))
    }

    fn get_momentums_by_range(&self, from: u64, mut to: u64) -> Result<Vec<Momentum>, ChainError> {
        let frontier_height = get_frontier_identifier(&*self.db).height;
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
            let momentum = self.get_momentum_by_height_impl(i)?;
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
