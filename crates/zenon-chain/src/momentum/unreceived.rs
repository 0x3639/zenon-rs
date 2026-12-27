//! Receive-block lookup for confirmed send blocks (`chain/momentum/unreceived.go`).

use zenon_common::storage::KvRead;
use zenon_common::types::Hash;
use zenon_nom::AccountBlock;

use crate::error::ChainError;

use super::ledger_store::MomentumStore;

impl<S: KvRead> MomentumStore<S> {
    /// Returns the block at the height where send block `hash` was received, or `Ok(None)` if
    /// `hash` is unknown or still unreceived.
    pub fn get_block_which_receives(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        let Some(send) = self.get_account_block_header_by_hash(hash)? else {
            return Ok(None);
        };
        let Some(receive) = self
            .account_mailbox(send.address)
            .get_block_which_receives(hash)?
        else {
            return Ok(None);
        };
        self.get_account_block_by_height(receive.address, receive.hash_height.height)
    }
}
