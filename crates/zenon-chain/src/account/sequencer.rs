//! Embedded-contract FIFO sequencer cursor (`chain/account/sequencer.go`).

use zenon_common::bytes::{bytes_to_uint64, uint64_to_bytes};
use zenon_common::db::DbError;
use zenon_common::errors::deal_with_err;
use zenon_common::types::AccountHeader;

use crate::error::ChainError;
use crate::store::AccountMailbox;

use super::keys::SEQUENCER_LAST_RECEIVED_KEY;
use super::store::AccountStore;

impl AccountStore {
    pub(crate) fn sequencer_front_index(&self) -> Result<u64, ChainError> {
        let data = match self.db.get(SEQUENCER_LAST_RECEIVED_KEY) {
            Ok(d) => d,
            Err(DbError::NotFound) => return Ok(0),
            Err(e) => {
                return Err(ChainError::Other(format!(
                    "failed to read sequencer front index for account {}: {e}",
                    self.address
                )));
            }
        };
        if data.len() < 8 {
            return Err(ChainError::Other(format!(
                "sequencer front index for account {} is too short: got {} bytes, want 8",
                self.address,
                data.len()
            )));
        }
        Ok(bytes_to_uint64(&data))
    }

    pub(crate) fn sequencer_front_impl(
        &self,
        mailbox: &dyn AccountMailbox,
    ) -> Result<Option<AccountHeader>, ChainError> {
        if mailbox.address() != self.address {
            panic!("not my mailbox");
        }
        let last = self.sequencer_front_index()?;
        let total = mailbox.sequencer_size()?;
        if last >= total {
            return Ok(None);
        }
        let Some(next) = last.checked_add(1) else {
            return Ok(None);
        };
        mailbox.sequencer_by_height(next)
    }

    pub(crate) fn sequencer_pop_front_impl(&self) {
        let last = deal_with_err(self.sequencer_front_index());
        deal_with_err(self.db.put(
            SEQUENCER_LAST_RECEIVED_KEY,
            &uint64_to_bytes(last.wrapping_add(1)),
        ));
    }
}
