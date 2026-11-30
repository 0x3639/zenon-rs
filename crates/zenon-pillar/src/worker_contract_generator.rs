//! Embedded-contract auto-receive generation (`pillar/worker_contract_generator.go`).

use zenon_chain::store::Momentum as MomentumStore;
use zenon_common::logs::targets;
use zenon_common::types::Address;
use zenon_nom::AccountBlockTransaction;

use crate::errors::PillarError;
use crate::worker::Worker;

impl Worker {
    /// Generates the contract-receive block for the head of `embedded`'s sequencer queue while
    /// holding the chain insert lock (`worker.generateNext`).
    ///
    /// Returns [`PillarError::NothingToGenerate`] when the queue is empty.
    pub(crate) fn generate_next(
        &self,
        momentum_store: &dyn MomentumStore,
        embedded: Address,
    ) -> Result<AccountBlockTransaction, PillarError> {
        let _insert = self.chain.acquire_insert("contract-generator");

        let store = self.chain.get_frontier_account_store(embedded);
        let to_receive = store.sequencer_front(&*momentum_store.get_account_mailbox(embedded))?;

        let Some(to_receive) = to_receive else {
            return Err(PillarError::NothingToGenerate);
        };

        let send_block = momentum_store
            .get_account_block(to_receive)
            .map_err(|source| PillarError::ReadSendBlock {
                hash: to_receive.hash_height.hash,
                source: Box::new(source),
            })?;
        let Some(send_block) = send_block else {
            return Err(PillarError::SequencedBlockMissing);
        };
        let execution_result = self
            .supervisor
            .generate_auto_receive(&send_block)
            // check for internal errors
            .map_err(|err| PillarError::GenerateBlock(Box::new(err)))?;

        let block = &execution_result.transaction.block;
        tracing::info!(
            target: targets::PILLAR,
            submodule = "worker",
            send_block_header = ?send_block.header(),
            identifier = ?block.header(),
            send_block_hash = %send_block.hash,
            returned_error = ?execution_result.returned_error,
            "generated embedded-block"
        );
        Ok(execution_result.transaction)
    }
}
