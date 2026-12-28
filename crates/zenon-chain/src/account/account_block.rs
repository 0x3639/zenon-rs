//! Per-account block storage queries (`chain/account/account_block.go`).

use zenon_common::storage::{prefix_end, KvRead};
use zenon_common::types::Hash;
use zenon_nom::{deserialize_account_block, AccountBlock};
use zenon_store::{entry_by_height_key, ENTRY_BY_HEIGHT_PREFIX};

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
    ///
    /// This is one read of the store, for `count` entries.
    pub fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let end = prefix_end(ENTRY_BY_HEIGHT_PREFIX).unwrap_or_default();
        let mut start = entry_by_height_key(height.max(1)).to_vec();
        let mut blocks = Vec::new();
        while blocks.len() < count {
            let wanted = count - blocks.len();
            let entries = self.kv.read_range(&start, &end, wanted)?;
            let next = entries
                .get(wanted - 1)
                .map(|(last, _)| [last.as_slice(), &[0]].concat());
            // Another key under this prefix is not the one of a block.
            for (_, data) in entries.into_iter().filter(|(key, _)| key.len() == 9) {
                blocks.extend(parse_account_block(Ok(Some(data)))?);
            }
            let Some(next) = next else { break };
            start = next;
        }
        Ok(blocks)
    }
}
