//! Embedded-contract FIFO sequencer cursor (`chain/account/sequencer.go`).

use zenon_common::bytes::{bytes_to_uint64, uint64_to_bytes};
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::AccountHeader;

use crate::error::ChainError;

use super::keys::SEQUENCER_LAST_RECEIVED_KEY;
use super::mailbox::Mailbox;
use super::store::AccountStore;

impl<S: KvRead> AccountStore<S> {
    /// Reads the last-received 1-based sequencer cursor (`0` when absent).
    pub fn sequencer_front_index(&self) -> Result<u64, ChainError> {
        let Some(data) = self.kv.get(SEQUENCER_LAST_RECEIVED_KEY).map_err(|e| {
            ChainError::Other(format!(
                "failed to read sequencer front index for account {}: {e}",
                self.address
            ))
        })?
        else {
            return Ok(0);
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

    /// Returns the next unconsumed send-block header from `mailbox`'s FIFO sequencer, or `None`
    /// when drained. Panics if `mailbox.address() != self.address`.
    pub fn sequencer_front<M: KvRead>(
        &self,
        mailbox: &Mailbox<M>,
    ) -> Result<Option<AccountHeader>, ChainError> {
        assert_eq!(mailbox.address(), self.address, "not my mailbox");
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
}

impl<S: KvWrite> AccountStore<S> {
    /// Advances the consumed sequencer cursor by 1.
    pub fn sequencer_pop_front(&mut self) -> Result<(), ChainError> {
        let last = self.sequencer_front_index()?;
        self.kv.put(
            SEQUENCER_LAST_RECEIVED_KEY,
            &uint64_to_bytes(last.wrapping_add(1)),
        )?;
        Ok(())
    }
}
