//! Confirmed block confirmation-height index (`chain/momentum/confirmed.go`).

use zenon_common::bytes::{bytes_to_uint64, uint64_to_bytes};
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Hash;

use crate::error::ChainError;

use super::keys::BLOCK_CONFIRMATION_HEIGHT_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_block_confirmation_height_key(hash: Hash) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[0] = BLOCK_CONFIRMATION_HEIGHT_PREFIX[0];
    k[1..33].copy_from_slice(hash.bytes());
    k
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the momentum height at which account block `hash` was confirmed (`0` if unconfirmed).
    pub fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        match self.kv.get(&get_block_confirmation_height_key(hash))? {
            Some(data) => {
                if data.len() < 8 {
                    return Err(ChainError::Other(format!(
                        "corrupt confirmation height for hash {hash}: len {}",
                        data.len()
                    )));
                }
                Ok(bytes_to_uint64(&data))
            }
            None => Ok(0),
        }
    }
}

impl<S: KvWrite> MomentumStore<S> {
    /// Records `height` as the confirming momentum height for account block `hash`.
    pub(crate) fn set_block_confirmation_height(
        &mut self,
        hash: Hash,
        height: u64,
    ) -> Result<(), ChainError> {
        self.kv.put(
            &get_block_confirmation_height_key(hash),
            &uint64_to_bytes(height),
        )?;
        Ok(())
    }
}
