//! Per-account block storage queries (`chain/account/account_block.go`).

use zenon_common::storage::KvRead;
use zenon_common::types::Hash;
use zenon_nom::{deserialize_account_block, AccountBlock};
use zenon_store::entry_by_height_key;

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

    /// Returns the first `count` blocks from `height` on, whatever heights are between them
    /// (`AccountStore.MoreByHeight`). The chain of a contract can have gaps and blocks above its
    /// newest one: below the height of the contract-receive rules, a send in a contract receive is
    /// stored at whatever height it names.
    pub fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
        let mut blocks = Vec::new();
        if count == 0 {
            return Ok(blocks);
        }
        let frontier = read_frontier_identifier(&self.kv)?.height;
        for height in height.max(1)..=frontier {
            if blocks.len() as u64 >= count {
                return Ok(blocks);
            }
            blocks.extend(self.by_height(height)?);
        }
        // An entry above `below` has a greater byte where the two keys start to differ.
        let below = entry_by_height_key(frontier.max(height.saturating_sub(1)));
        for shared in (1..below.len()).rev() {
            for byte in (below[shared]..=u8::MAX).skip(1) {
                let prefix = [&below[..shared], &[byte]].concat();
                for entry in self.kv.iter_prefix(&prefix)? {
                    if blocks.len() as u64 >= count {
                        return Ok(blocks);
                    }
                    let data = entry.map(|(_, data)| Some(data));
                    blocks.extend(parse_account_block(data.map_err(ChainError::from))?);
                }
            }
        }
        Ok(blocks)
    }
}
