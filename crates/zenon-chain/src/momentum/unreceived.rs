//! Receive-block lookup for confirmed send blocks (`chain/momentum/unreceived.go`).

use zenon_common::types::Hash;
use zenon_nom::AccountBlock;

use crate::error::ChainError;
use crate::store::Momentum as _;

use super::ledger_store::MomentumStore;

impl MomentumStore {
    pub(crate) fn get_block_which_receives_impl(
        &self,
        hash: Hash,
    ) -> Result<Option<AccountBlock>, ChainError> {
        let Some(block) = self.get_account_block_by_hash_impl(hash)? else {
            return Ok(None);
        };
        let Some(from_header) = self
            .get_account_mailbox(block.address)
            .get_block_which_receives(hash)?
        else {
            return Ok(None);
        };
        self.get_account_block_impl(from_header)
    }
}
