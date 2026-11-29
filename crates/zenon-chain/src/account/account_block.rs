//! Per-account block storage queries (`chain/account/account_block.go`).

use zenon_common::db::{get_entry_by_hash, get_entry_by_height, get_frontier_identifier, DbError};
use zenon_common::types::Hash;
use zenon_nom::{deserialize_account_block, AccountBlock};

use crate::error::ChainError;

use super::store::AccountStore;

pub(crate) fn parse_account_block(
    res: Result<Vec<u8>, DbError>,
) -> Result<Option<AccountBlock>, ChainError> {
    let data = match res {
        Ok(d) => d,
        Err(DbError::NotFound) => return Ok(None),
        Err(e) => return Err(ChainError::Db(e)),
    };
    deserialize_account_block(&data)
        .map(Some)
        .map_err(|e| ChainError::Other(format!("failed to deserialize account-block; reason: {e}")))
}

impl AccountStore {
    pub(crate) fn frontier_impl(&self) -> Result<Option<AccountBlock>, ChainError> {
        let height = get_frontier_identifier(&*self.db).height;
        parse_account_block(get_entry_by_height(&*self.db, height)).map_err(|e| {
            ChainError::Other(format!(
                "account store {}: frontier entry at height {}: {e}",
                self.address, height
            ))
        })
    }

    pub(crate) fn by_hash_impl(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        parse_account_block(get_entry_by_hash(&*self.db, hash))
    }

    pub(crate) fn by_height_impl(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
        parse_account_block(get_entry_by_height(&*self.db, height))
    }

    pub(crate) fn more_by_height_impl(
        &self,
        height: u64,
        mut count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        let mut answer = Vec::new();
        let frontier = get_frontier_identifier(&*self.db).height;
        if height == 0 || height > frontier || count == 0 {
            return Ok(answer);
        }
        let available = frontier - height + 1;
        if count > available {
            count = available;
        }
        for i in 0..count {
            let block = self.by_height_impl(height + i)?;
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
