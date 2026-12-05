//! Per-account received send-block markers (`chain/account/received.go`).

use zenon_common::bytes::uint64_to_bytes;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Hash;

use crate::error::ChainError;

use super::keys::{RECEIVED, RECEIVED_BLOCK_PREFIX};
use super::store::AccountStore;

#[inline]
fn received_block_key(hash: Hash) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[0] = RECEIVED_BLOCK_PREFIX[0];
    k[1..33].copy_from_slice(hash.bytes());
    k
}

impl<S: KvRead> AccountStore<S> {
    /// Returns `Ok(true)` if `hash` has already been marked received.
    pub fn is_received(&self, hash: Hash) -> Result<bool, ChainError> {
        Ok(self.kv.has(&received_block_key(hash))?)
    }
}

impl<S: KvWrite> AccountStore<S> {
    /// Marks incoming send block `hash` as received by this account.
    pub fn mark_as_received(&mut self, hash: Hash) -> Result<(), ChainError> {
        self.kv
            .put(&received_block_key(hash), &uint64_to_bytes(RECEIVED))?;
        Ok(())
    }
}
