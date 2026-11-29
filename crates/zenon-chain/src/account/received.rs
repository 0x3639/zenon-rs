//! Per-account received send-block markers (`chain/account/received.go`).

use zenon_common::bytes::{join_bytes, uint64_to_bytes};
use zenon_common::db::DbError;
use zenon_common::errors::deal_with_err;
use zenon_common::types::Hash;

use crate::error::ChainError;

use super::keys::{RECEIVED, RECEIVED_BLOCK_PREFIX};
use super::store::AccountStore;

#[inline]
fn received_block_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[RECEIVED_BLOCK_PREFIX, hash.bytes()])
}

impl AccountStore {
    pub(crate) fn mark_as_received_impl(&self, hash: Hash) -> Result<(), ChainError> {
        self.db
            .put(&received_block_key(hash), &uint64_to_bytes(RECEIVED))?;
        Ok(())
    }

    pub(crate) fn is_received_impl(&self, hash: Hash) -> bool {
        match self.db.get(&received_block_key(hash)) {
            Ok(_) => true,
            Err(DbError::NotFound) => false,
            Err(e) => deal_with_err(Err::<bool, DbError>(e)),
        }
    }
}
