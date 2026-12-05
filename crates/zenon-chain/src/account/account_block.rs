//! Per-account block storage queries (`chain/account/account_block.go`).

use zenon_common::storage::KvRead;
use zenon_common::types::Hash;
use zenon_nom::{deserialize_account_block, AccountBlock};

use crate::error::ChainError;
use crate::store::{read_entry_by_hash, read_entry_by_height, read_frontier_identifier};

use super::store::AccountStore;

pub(crate) fn parse_account_block(
    res: Result<Option<Vec<u8>>, ChainError>,
) -> Result<Option<AccountBlock>, ChainError> {
    let Some(data) = res? else {
        return Ok(None);
    };
    deserialize_account_block(&data)
        .map(Some)
        .map_err(|e| ChainError::Other(format!("failed to deserialize account-block; reason: {e}")))
}

impl<S: KvRead> AccountStore<S> {
    /// Returns the frontier account block, or `Ok(None)` if empty.
    pub fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
        let height = read_frontier_identifier(&self.kv)?.height;
        parse_account_block(read_entry_by_height(&self.kv, height)).map_err(|e| {
            ChainError::Other(format!(
                "account store {}: frontier entry at height {}: {e}",
                self.address, height
            ))
        })
    }

    /// Returns the account block with `hash`, or `Ok(None)` if absent.
    pub fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        parse_account_block(read_entry_by_hash(&self.kv, hash))
    }

    /// Returns the account block at `height`, or `Ok(None)` if absent.
    pub fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
        parse_account_block(read_entry_by_height(&self.kv, height))
    }

    /// Returns up to `count` blocks starting from `height` ascending, capped at the frontier.
    pub fn more_by_height(
        &self,
        height: u64,
        mut count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        let mut answer = Vec::new();
        let frontier = read_frontier_identifier(&self.kv)?.height;
        if height == 0 || height > frontier || count == 0 {
            return Ok(answer);
        }
        let available = frontier - height + 1;
        if count > available {
            count = available;
        }
        for i in 0..count {
            let block = self.by_height(height + i)?;
            let Some(block) = block else {
                return Err(ChainError::Other(format!(
                    "account-block at height {} is missing below the frontier {}",
                    height + i,
                    frontier
                )));
            };
            answer.push(block);
        }
        Ok(answer)
    }
}
