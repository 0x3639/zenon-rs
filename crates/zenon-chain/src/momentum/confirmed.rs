//! Confirmed block confirmation-height index (`chain/momentum/confirmed.go`).

use zenon_common::bytes::{bytes_to_uint64, join_bytes, uint64_to_bytes};
use zenon_common::db::DbError;
use zenon_common::types::Hash;

use crate::error::ChainError;

use super::keys::BLOCK_CONFIRMATION_HEIGHT_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_block_confirmation_height_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[BLOCK_CONFIRMATION_HEIGHT_PREFIX, hash.bytes()])
}

impl MomentumStore {
    pub(crate) fn get_block_confirmation_height_impl(&self, hash: Hash) -> Result<u64, ChainError> {
        match self.db.get(&get_block_confirmation_height_key(hash)) {
            Ok(data) => {
                if data.len() < 8 {
                    return Err(ChainError::Other(format!(
                        "corrupt confirmation height for hash {hash}: len {}",
                        data.len()
                    )));
                }
                Ok(bytes_to_uint64(&data))
            }
            Err(DbError::NotFound) => Ok(0),
            Err(e) => Err(ChainError::Db(e)),
        }
    }

    pub(crate) fn set_block_confirmation_height(
        &self,
        hash: Hash,
        height: u64,
    ) -> Result<(), ChainError> {
        self.db.put(
            &get_block_confirmation_height_key(hash),
            &uint64_to_bytes(height),
        )?;
        Ok(())
    }
}
