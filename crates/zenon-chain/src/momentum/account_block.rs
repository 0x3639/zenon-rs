//! Confirmed account-block queries and hash->header index (`chain/momentum/account_block.go`).

use zenon_common::bytes::join_bytes;
use zenon_common::db::DbError;
use zenon_common::types::{deserialize_account_header, AccountHeader, Address, Hash};
use zenon_nom::AccountBlock;

use crate::error::ChainError;
use crate::store::Momentum as _;

use super::keys::ACCOUNT_HEADER_BY_HASH_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_account_header_by_hash_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[ACCOUNT_HEADER_BY_HASH_PREFIX, hash.bytes()])
}

impl MomentumStore {
    pub(crate) fn get_frontier_account_block_impl(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.get_account_store(address).frontier()
    }

    pub(crate) fn get_account_block_impl(
        &self,
        header: AccountHeader,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let Some(block) = self
            .get_account_store(header.address)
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

    pub(crate) fn get_account_block_by_height_impl(
        &self,
        address: Address,
        height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.get_account_store(address).by_height(height)
    }

    pub(crate) fn get_account_blocks_by_height_impl(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        self.get_account_store(address)
            .more_by_height(height, count)
    }

    pub(crate) fn add_account_block_header(&self, header: AccountHeader) -> Result<(), ChainError> {
        let data = header.serialize();
        self.db.put(
            &get_account_header_by_hash_key(header.hash_height.hash),
            &data,
        )?;
        Ok(())
    }

    pub(crate) fn get_account_block_by_hash_impl(
        &self,
        hash: Hash,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let data = match self.db.get(&get_account_header_by_hash_key(hash)) {
            Ok(d) => d,
            Err(DbError::NotFound) => return Ok(None),
            Err(e) => return Err(ChainError::Db(e)),
        };
        let header = deserialize_account_header(&data)?;
        self.get_account_store(header.address)
            .by_height(header.hash_height.height)
    }
}
