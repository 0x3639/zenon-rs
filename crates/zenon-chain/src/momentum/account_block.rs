//! Confirmed account-block queries and hash->header index (`chain/momentum/account_block.go`).

use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{deserialize_account_header, AccountHeader, Address, Hash};
use zenon_nom::AccountBlock;

use crate::error::ChainError;

use super::keys::ACCOUNT_HEADER_BY_HASH_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_account_header_by_hash_key(hash: Hash) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[0] = ACCOUNT_HEADER_BY_HASH_PREFIX[0];
    k[1..33].copy_from_slice(hash.bytes());
    k
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the frontier confirmed account block for `address`, or `Ok(None)` if empty.
    pub fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.account_store(address).frontier()
    }

    /// Returns the confirmed account block matching `header` (verifying hash at `header.height`).
    pub fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let Some(block) = self
            .account_store(header.address)
            .by_height(header.hash_height.height)?
        else {
            return Ok(None);
        };
        if block.hash != header.hash_height.hash {
            return Err(ChainError::Other(format!(
                "account-block at height {} of {} is {}, not {}",
                header.hash_height.height, header.address, block.hash, header.hash_height.hash
            )));
        }
        Ok(Some(block))
    }

    /// Returns the confirmed account block for `address` at `height`, or `Ok(None)` if absent.
    pub fn get_account_block_by_height(
        &self,
        address: Address,
        height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.account_store(address).by_height(height)
    }

    /// Returns up to `count` confirmed account blocks for `address` starting at `height`.
    pub fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        self.account_store(address).more_by_height(height, count)
    }

    /// Returns the confirmed account block indexed under `hash`, or `Ok(None)` if absent.
    pub fn get_account_block_by_hash(
        &self,
        hash: Hash,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let Some(data) = self.kv.get(&get_account_header_by_hash_key(hash))? else {
            return Ok(None);
        };
        let header = deserialize_account_header(&data)?;
        self.account_store(header.address)
            .by_height(header.hash_height.height)
    }
}

impl<S: KvWrite> MomentumStore<S> {
    pub(crate) fn add_account_block_header(
        &mut self,
        header: AccountHeader,
    ) -> Result<(), ChainError> {
        let data = header.serialize();
        self.kv.put(
            &get_account_header_by_hash_key(header.hash_height.hash),
            &data,
        )?;
        Ok(())
    }
}
