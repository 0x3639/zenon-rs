//! Embedded-contract auto-receive generation (`pillar/worker_contract_generator.go`).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::{AdmissionWaitPolicy, ChainError, PriceGrace};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::storage::KvRead;
use zenon_common::task::TaskResolver;
use zenon_common::types::{Address, Hash};
use zenon_common::{zinfo, zlog};
use zenon_consensus::ProducerEvent;
use zenon_nom::AccountBlockTransaction;
use zenon_vm::{ContractExecution, ExecError, VmError, VmExecError};

use crate::errors::PillarError;
use crate::worker::Worker;

/// Typed outcome of one embedded-contract auto-receive: the confirmed send it answers, the
/// generated `ContractReceive` block, and the protocol sentinel the contract method returned.
///
/// `vm_error` carries the [`VmError`] of a deterministic contract rejection
/// ([`ExecError::Revert`]); a successful method, a non-sentinel revert message or a VM abort
/// carry `None`. `receive_hash` is `None` when no receive block was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionReceipt {
    pub send_hash: Hash,
    pub receive_hash: Option<Hash>,
    pub vm_error: Option<VmError>,
}

impl ExecutionReceipt {
    /// Builds the receipt of `execution`, the auto-receive generated for the send `send_hash`.
    #[must_use]
    pub fn from_contract_execution(send_hash: Hash, execution: &ContractExecution) -> Self {
        Self {
            send_hash,
            receive_hash: Some(execution.transaction.block.hash),
            vm_error: execution
                .returned_error
                .as_ref()
                .and_then(returned_vm_error),
        }
    }
}

/// Observer of every embedded-contract auto-receive a producer slot generates.
///
/// Called once per generated `ContractReceive`, right after the single VM execution in
/// `generate_next` and before the block is handed to the broadcaster, with the typed
/// [`ExecutionReceipt`] and the contract method's returned error (`None` on success). A block
/// that a reorg overlapped is generated, and reported, again. It runs
/// on the producer thread with no lock held, so it may take its own leaf locks but must not
/// block on chain or producer work.
pub type ReceiptListener = Arc<dyn Fn(&ExecutionReceipt, Option<&VmExecError>) + Send + Sync>;

/// Returns the protocol sentinel of a contract method error, if it is a deterministic revert.
fn returned_vm_error(err: &VmExecError) -> Option<VmError> {
    match err {
        VmExecError::Exec(ExecError::Revert(vm_err)) => Some(*vm_err),
        _ => None,
    }
}

/// How many contract receives one slot makes at most (`pillar.DefaultMaxAutoReceivesPerPass`).
const MAX_AUTO_RECEIVES_PER_SLOT: usize = 80;

impl Worker {
    /// Lets each contract receive one block in turn, until the slot has enough of them or no
    /// contract received one in a whole round (`AutoReceiver.GenerateRoundRobin`). The next slot
    /// goes on where this one ended.
    ///
    /// A contract that fails has its next turn like the others: it can't hold them up, and what
    /// it lacks may be there by then. Fails at the end of the slot, or when
    /// [`PillarError::is_admission_over`]; the blocks made until then stay.
    pub(crate) fn receive_in_turns(
        &self,
        task: &TaskResolver,
        e: &ProducerEvent,
    ) -> Result<(), PillarError> {
        let slot = task.token();
        let mut received = 0;
        let mut turns_without = 0;
        let mut reported: Vec<Address> = Vec::new();
        while received < MAX_AUTO_RECEIVES_PER_SLOT && turns_without < self.contracts.len() {
            self.check_slot_end(task, e)?;
            let turn = self.next_turn.fetch_add(1, Ordering::Relaxed);
            let contract = self.contracts[turn % self.contracts.len()];
            match self.receive_next(contract, &slot) {
                Ok(()) => {
                    received += 1;
                    turns_without = 0;
                }
                Err(err) if err.is_admission_over() => return Err(err),
                Err(err) => {
                    turns_without += 1;
                    if !matches!(err, PillarError::NothingToGenerate)
                        && !reported.contains(&contract)
                    {
                        reported.push(contract);
                        zlog!(
                            err.level(),
                            target: targets::PILLAR,
                            submodule = "worker",
                            contract_address = %contract,
                            reason = %err,
                            "unable to create receive block for contract"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// Generates the next receive of `contract` and puts it into the pool, both with no reorg in
    /// between (`AutoReceiver.generateNextForContract`).
    fn receive_next(&self, contract: Address, slot: &CancellationToken) -> Result<(), PillarError> {
        let policy = AdmissionWaitPolicy {
            cancel: Some(slot),
            ..AdmissionWaitPolicy::default()
        };
        let (header, receipt) = self.chain.admit_account_block(policy, |attempt| {
            let momentum_store = self
                .chain
                .get_frontier_momentum_store()
                .ok_or(ChainError::MomentumPoolClosed)?;
            let (transaction, receipt) = self.generate_next(&momentum_store, contract)?;
            let header = transaction.block.header();
            let insert =
                |transaction| attempt.insert("contract receive", transaction, PriceGrace::Strict);
            match self.broadcaster.create_account_block(transaction, &insert) {
                Ok(()) => Ok((header, receipt)),
                // A peer's copy came first.
                Err(ChainError::BlockAlreadyInPool) => Err(PillarError::NothingToGenerate),
                Err(err) => Err(err.into()),
            }
        })?;
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            identifier = ?header,
            receipt = ?receipt,
            "created autoreceive-block"
        );
        Ok(())
    }

    /// Generates the contract-receive block for the head of `embedded`'s sequencer queue
    /// (`worker.generateNext`), together with its [`ExecutionReceipt`], and reports both to the
    /// [`ReceiptListener`] (if any).
    ///
    /// Returns [`PillarError::NothingToGenerate`] when the queue is empty.
    pub(crate) fn generate_next<S: KvRead>(
        &self,
        momentum_store: &MomentumStore<S>,
        embedded: Address,
    ) -> Result<(AccountBlockTransaction, ExecutionReceipt), PillarError> {
        let (execution, receipt) = self.execute_next(momentum_store, embedded)?;
        if let Some(listener) = self.receipt_listener() {
            listener(&receipt, execution.returned_error.as_ref());
        }
        Ok((execution.transaction, receipt))
    }

    /// The single VM execution behind [`Self::generate_next`].
    fn execute_next<S: KvRead>(
        &self,
        momentum_store: &MomentumStore<S>,
        embedded: Address,
    ) -> Result<(ContractExecution, ExecutionReceipt), PillarError> {
        let store = self.chain.get_frontier_account_store(embedded);
        let to_receive = store.sequencer_front(&momentum_store.account_mailbox(embedded))?;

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

        let receipt = ExecutionReceipt::from_contract_execution(send_block.hash, &execution_result);
        let block = &execution_result.transaction.block;
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            send_block_header = ?send_block.header(),
            identifier = ?block.header(),
            send_block_hash = %send_block.hash,
            returned_error = ?execution_result.returned_error,
            "generated embedded-block"
        );
        Ok((execution_result, receipt))
    }
}
