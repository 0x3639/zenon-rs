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

    /// Returns the confirmed account block that `header` names, or `Ok(None)` if it is not at its
    /// height. A block of a contract can lose its place: below the height of the contract-receive
    /// rules, a send in a contract receive is stored at whatever height it names.
    pub fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let block = self.get_account_block_by_height(header.address, header.hash_height.height)?;
        Ok(block.filter(|block| block.hash == header.hash_height.hash))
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
        let Some(header) = self.get_account_block_header_by_hash(hash)? else {
            return Ok(None);
        };
        self.account_store(header.address)
            .by_height(header.hash_height.height)
    }

    /// Returns the header under which the account block `hash` was confirmed, or `Ok(None)` if
    /// absent. Another block or none can be where it points to, as a send in a contract receive
    /// may name any address below the height of the contract-receive rules.
    pub(crate) fn get_account_block_header_by_hash(
        &self,
        hash: Hash,
    ) -> Result<Option<AccountHeader>, ChainError> {
        let data = self.kv.get(&get_account_header_by_hash_key(hash))?;
        data.map(|data| deserialize_account_header(&data).map_err(ChainError::from))
            .transpose()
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
