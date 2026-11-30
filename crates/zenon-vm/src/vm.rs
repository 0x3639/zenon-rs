//! Account-block and momentum VM execution engine (`vm/vm.go`).
//!
//! 1:1 port of Go `vm/vm.go` and `vm/rollback_before_save_test.go`, including all 4 VM bend-fault
//! hooks (`overspend-accepted`, `refund-missing`, `refund-doubled`, `plasma-zero-accepted`)
//! strictly gated behind `#[cfg(feature = "bend-faults")]`.

use std::sync::Arc;

use num_bigint::Sign;
use zenon_abi::constants::{VmError, MAX_PLASMA_FOR_ACCOUNT_BLOCK};
use zenon_chain::store::Momentum;
use zenon_chain::AccountPool;
use zenon_common::bytes::uint64_to_bytes;
use zenon_common::db::{patch_hash, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_nom::{
    AccountBlock, DescendantBlocks, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::dp;

use crate::bend_faults;
use crate::embedded::{self, EmbeddedMethod};
use crate::error::{
    AutoReceiveFailedGenerationMismatchError, AutoReceiveMismatchError, VmExecError, VmResult,
};
use crate::plasma::{
    available_plasma, available_plasma_v2, difficulty_to_plasma, get_base_plasma_for_account_block,
};
use crate::verifier::VerifierError;
use crate::vm_context::{AccountVmContext, MomentumVmContext};

/// Execution status codes stored (big-endian, 8 bytes) in `Data` of a generated `ContractReceive`
/// block (`vm.resultInvalid`, `resultSuccess`, `resultFail`).
pub const RESULT_INVALID: u64 = 0;
pub const RESULT_SUCCESS: u64 = 1;
pub const RESULT_FAIL: u64 = 2;

/// Maps an embedded method's execution error (`None` vs `Some`) to its 8-byte status code
/// (`vm.errToStatus`).
#[inline]
pub fn err_to_status<E>(err: Option<&E>) -> u64 {
    match err {
        None => RESULT_SUCCESS,
        Some(_) => RESULT_FAIL,
    }
}

/// Applies a single [`AccountBlock`] on top of an [`AccountVmContext`] (`vm.VM`).
pub struct Vm<'a> {
    context: &'a mut dyn AccountVmContext,
    frontier_store: Option<Arc<dyn Momentum>>,
}

impl<'a> Vm<'a> {
    /// Creates a single-use [`Vm`] executing on top of `context` (`vm.NewVM`).
    pub fn new(
        context: &'a mut dyn AccountVmContext,
        frontier_store: Option<Arc<dyn Momentum>>,
    ) -> Self {
        Self {
            context,
            frontier_store,
        }
    }

    /// Applies `block` on top of `self.context` (`vm.applyBlock`).
    pub fn apply_block(&mut self, block: &mut AccountBlock) -> VmResult<()> {
        let _ = self.apply_block_outcome(block)?;
        Ok(())
    }

    /// Applies `block` and reports whether a matching `ContractReceive` came from a local embedded
    /// execution whose contract method returned a non-nil error (`vm.applyBlockOutcome`).
    pub fn apply_block_outcome(&mut self, block: &mut AccountBlock) -> VmResult<bool> {
        enough_plasma(self.context, block)?;

        match block.block_type {
            BLOCK_TYPE_USER_SEND | BLOCK_TYPE_CONTRACT_SEND => {
                self.apply_send(block)?;
                Ok(false)
            }
            BLOCK_TYPE_USER_RECEIVE => {
                self.apply_receive(block)?;
                Ok(false)
            }
            BLOCK_TYPE_CONTRACT_RECEIVE => {
                let (generated, execution_err) =
                    self.generate_embedded_receive(block.from_block_hash)?;
                let computed = generated.compute_hash();
                if generated.changes_hash != block.changes_hash {
                    if let Some(exec_err) = execution_err {
                        return Err(AutoReceiveFailedGenerationMismatchError {
                            changes_hash_mismatch: true,
                            expected_changes_hash: generated.changes_hash,
                            expected_hash: computed,
                            got_changes_hash: block.changes_hash,
                            got_hash: block.hash,
                            execution_err: Box::new(exec_err),
                        }
                        .into());
                    }
                    return Err(AutoReceiveMismatchError {
                        cause: VmError::AutoReceiveChangesHashMismatch,
                        expected_changes_hash: generated.changes_hash,
                        expected_hash: computed,
                        got_changes_hash: block.changes_hash,
                        got_hash: block.hash,
                    }
                    .into());
                }
                if computed != block.hash {
                    if let Some(exec_err) = execution_err {
                        return Err(AutoReceiveFailedGenerationMismatchError {
                            changes_hash_mismatch: false,
                            expected_changes_hash: generated.changes_hash,
                            expected_hash: computed,
                            got_changes_hash: block.changes_hash,
                            got_hash: block.hash,
                            execution_err: Box::new(exec_err),
                        }
                        .into());
                    }
                    return Err(AutoReceiveMismatchError {
                        cause: VmError::AutoReceiveHashMismatch,
                        expected_changes_hash: generated.changes_hash,
                        expected_hash: computed,
                        got_changes_hash: block.changes_hash,
                        got_hash: block.hash,
                    }
                    .into());
                }
                Ok(execution_err.is_some())
            }
            _ => panic!("unknown block type"),
        }
    }

    /// Validates an embedded call (if `block.to_address` is a contract) and debits `block.amount`
    /// (`vm.applySend`).
    pub(crate) fn apply_send(&mut self, block: &mut AccountBlock) -> VmResult<()> {
        match embedded::get_embedded_method(self.context, block.to_address, &block.data) {
            Err(VmError::NotContractAddress) => {}
            Err(err) => return Err(VmExecError::Vm(err)),
            Ok(method) => {
                let dp_enforced = self.context.is_dynamic_plasma_spork_enforced();
                if dp_enforced {
                    embedded::check_no_trailing_bytes(self.context, block.to_address, &block.data)?;
                }

                let params = Arc::clone(self.context.params());
                method.validate_send_block(block, &params)?;

                if dp_enforced {
                    check_spork_gated_send_rules(&*method, block, &params)?;
                }
            }
        }

        self.apply_transfer(block)
    }

    /// Debits `block.amount` from the sending account (`vm.applyTransfer`).
    pub(crate) fn apply_transfer(&mut self, block: &AccountBlock) -> VmResult<()> {
        if !enough_funds(self.context, block) {
            if bend_faults::is_fault_armed(bend_faults::OVERSPEND_ACCEPTED) {
                return Ok(());
            }
            return Err(VmExecError::Vm(VmError::InsufficientBalance));
        }

        self.context
            .sub_balance(&block.token_standard, &block.amount);
        Ok(())
    }

    /// Credits a user receive block from its referenced send (`vm.applyReceive`).
    pub(crate) fn apply_receive(&mut self, block: &AccountBlock) -> VmResult<()> {
        let frontier_store = self
            .frontier_store
            .as_ref()
            .ok_or_else(|| VmExecError::Other("frontier momentum store missing".into()))?;
        let from_block = frontier_store
            .get_account_block_by_hash(block.from_block_hash)?
            .ok_or(VmExecError::Verifier(VerifierError::AbFromBlockMissing))?;

        self.context.mark_as_received(block.from_block_hash)?;
        self.context
            .add_balance(&from_block.token_standard, &from_block.amount);
        Ok(())
    }

    /// Auto-generates the embedded `ContractReceive` block for `from_block_hash`
    /// (`vm.generateEmbeddedReceive`).
    pub fn generate_embedded_receive(
        &mut self,
        from_block_hash: Hash,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        // Mark block as received (only for contracts, using sequencer).
        self.context.sequencer_pop_front();

        let momentum_store = self
            .context
            .momentum_store()
            .expect("embedded context has no momentum store");
        let Some(mut send_block) = momentum_store.get_account_block_by_hash(from_block_hash)?
        else {
            return Err(VmExecError::Verifier(VerifierError::AbFromBlockMissing));
        };

        // Post-EmbeddedRefundSpork data-less contract-to-contract refund deposit (issue #271).
        if is_embedded_deposit(&send_block) && is_embedded_refund_spork_enforced(self.context) {
            self.context
                .add_balance(&send_block.token_standard, &send_block.amount);
            return self.finalize_embedded(from_block_hash, Vec::new(), None);
        }

        let method = match embedded::get_embedded_method(
            self.context,
            send_block.to_address,
            &send_block.data,
        ) {
            Ok(m) => m,
            Err(VmError::ContractMethodNotFound) => {
                return self.rollback_embedded(
                    from_block_hash,
                    VmExecError::Vm(VmError::ContractMethodNotFound),
                );
            }
            Err(err) => return Err(VmExecError::Vm(err)),
        };

        self.context.save();
        self.context
            .add_balance(&send_block.token_standard, &send_block.amount);

        let mut descendant_blocks = match method.receive_block(self.context, &mut send_block) {
            Ok(blocks) => blocks,
            Err(err) => return self.rollback_embedded(from_block_hash, err),
        };

        for dblock in &mut descendant_blocks {
            if let Err(err) = self.apply_send(dblock) {
                return self.rollback_embedded(from_block_hash, err);
            }
        }

        // Everything went right, no rollback required.
        self.context.done();
        self.finalize_embedded(from_block_hash, descendant_blocks, None)
    }

    /// Rolls back a failing embedded method call and emits a refund descendant send if
    /// `send_block.amount > 0` (`vm.rollbackEmbedded`).
    pub(crate) fn rollback_embedded(
        &mut self,
        from_block_hash: Hash,
        method_err: VmExecError,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        let momentum_store = self
            .context
            .momentum_store()
            .expect("embedded context has no momentum store");
        let send_block = deal_with_err(momentum_store.get_account_block_by_hash(from_block_hash))
            .expect("impossible to not find send-block at rollback");

        self.context.reset();
        // Credit back the incoming tokens (rolled back by `reset()`) so they can be refunded.
        self.context
            .add_balance(&send_block.token_standard, &send_block.amount);
        let mut descendant_blocks = Vec::with_capacity(1);

        if send_block.amount.sign() == Sign::Plus
            && !bend_faults::is_fault_armed(bend_faults::REFUND_MISSING)
        {
            let refund_amount = if bend_faults::is_fault_armed(bend_faults::REFUND_DOUBLED) {
                &send_block.amount << 1
            } else {
                send_block.amount.clone()
            };

            let mut d_block = AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: send_block.to_address,
                to_address: send_block.address,
                amount: refund_amount,
                token_standard: send_block.token_standard,
                ..Default::default()
            };

            let res = if is_embedded_address(d_block.to_address)
                && is_embedded_refund_spork_enforced(self.context)
            {
                self.apply_transfer(&d_block)
            } else {
                self.apply_send(&mut d_block)
            };
            if let Err(err) = res {
                tracing::error!(
                    target: targets::VM,
                    reason = %err,
                    send_block_hash = %send_block.hash,
                    "Unable to apply descendant blocks for refund"
                );
                return Err(err);
            }
            descendant_blocks.push(d_block);
        }

        self.finalize_embedded(from_block_hash, descendant_blocks, Some(method_err))
    }

    /// Assembles the final `ContractReceive` block and its `ContractSend` descendants with exact
    /// chain heights, hashes, status data, and `ChangesHash` (`vm.finalizeEmbedded`).
    fn finalize_embedded(
        &mut self,
        from_block_hash: Hash,
        mut descendant_blocks: Vec<AccountBlock>,
        execution_error: Option<VmExecError>,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        let prev_frontier = deal_with_err(self.context.frontier());
        let (mut prev_hash, mut height) = match prev_frontier {
            Some(ref f) => (f.hash, f.height + 1),
            None => (Hash::ZERO, 1u64),
        };

        let momentum_store = self
            .context
            .momentum_store()
            .expect("embedded context has no momentum store");
        let momentum = deal_with_err(momentum_store.get_frontier_momentum())
            .expect("momentum store has no frontier momentum");
        let chain_id = momentum_store.chain_identifier();
        let contract_addr = self.context.address();

        for dblock in &mut descendant_blocks {
            dblock.version = 1;
            dblock.chain_identifier = chain_id;
            dblock.block_type = BLOCK_TYPE_CONTRACT_SEND;
            dblock.address = contract_addr;
            dblock.momentum_acknowledged = momentum.identifier();
            dblock.previous_hash = prev_hash;
            dblock.height = height;
            dblock.changes_hash = Hash::ZERO;
            dblock.hash = dblock.compute_hash();
            prev_hash = dblock.hash;
            height += 1;
        }

        let changes = deal_with_err(self.context.changes());
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: chain_id,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: contract_addr,
            from_block_hash,
            momentum_acknowledged: momentum.identifier(),
            previous_hash: prev_hash,
            height,
            data: uint64_to_bytes(err_to_status(execution_error.as_ref())).to_vec(),
            descendant_blocks: DescendantBlocks::from(descendant_blocks),
            changes_hash: patch_hash(&changes),
            ..Default::default()
        };
        block.hash = block.compute_hash();

        Ok((block, execution_error))
    }
}

/// Checks plasma availability and computes `block.total_plasma` and `block.base_plasma`
/// (`vm.enoughPlasma`).
pub fn enough_plasma(context: &dyn AccountVmContext, block: &mut AccountBlock) -> VmResult<()> {
    if is_embedded_address(block.address) {
        return Ok(());
    }

    let dp_enforced = context.is_dynamic_plasma_spork_enforced();

    if block.fused_plasma > 0 {
        let cache = context
            .cache_store()
            .expect("account vm context has no cache store");
        let available = if dp_enforced {
            available_plasma_v2(&*cache, context)?
        } else {
            available_plasma(&*cache, context)?
        };
        if available < block.fused_plasma {
            return Err(VmExecError::Vm(VmError::NotEnoughPlasma));
        }
    }

    let (pow_plasma, max_plasma_for_block) = if dp_enforced {
        (
            dp::difficulty_to_plasma(block.difficulty),
            dp::MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK,
        )
    } else {
        (
            difficulty_to_plasma(block.difficulty),
            MAX_PLASMA_FOR_ACCOUNT_BLOCK,
        )
    };

    block.total_plasma = pow_plasma.wrapping_add(block.fused_plasma);
    if block.total_plasma > max_plasma_for_block {
        return Err(VmExecError::Vm(VmError::BlockPlasmaLimitReached));
    }

    let base_plasma = get_base_plasma_for_account_block(context, block)?;
    block.base_plasma = base_plasma;

    if block.total_plasma < block.base_plasma
        && !bend_faults::is_fault_armed(bend_faults::PLASMA_ZERO_ACCEPTED)
    {
        return Err(VmExecError::Vm(VmError::NotEnoughTotalPlasma));
    }

    context.add_chain_plasma(block.fused_plasma)?;
    Ok(())
}

/// Checks whether the sending account holds at least `block.amount` of `block.token_standard`
/// (`vm.enoughFunds`).
pub fn enough_funds(context: &dyn AccountVmContext, block: &AccountBlock) -> bool {
    if block.token_standard == ZenonTokenStandard::ZERO {
        return true;
    }
    let balance = deal_with_err(context.get_balance(block.token_standard));
    balance >= block.amount
}

/// Reports whether `EmbeddedRefundSpork` is active at `context`'s acknowledged momentum
/// (`vm.isEmbeddedRefundSporkEnforced`).
#[inline]
pub fn is_embedded_refund_spork_enforced(context: &dyn AccountVmContext) -> bool {
    context.is_embedded_refund_spork_enforced()
}

/// Reports whether `send_block` is a data-less send from one embedded contract to another
/// (`vm.isEmbeddedDeposit`).
#[inline]
pub fn is_embedded_deposit(send_block: &AccountBlock) -> bool {
    is_embedded_address(send_block.address)
        && is_embedded_address(send_block.to_address)
        && send_block.data.is_empty()
}

/// Runs the per-method send rules enforced once `DynamicPlasmaSpork` is active
/// (`vm.checkSporkGatedSendRules`).
#[inline]
pub fn check_spork_gated_send_rules(
    method: &dyn EmbeddedMethod,
    block: &AccountBlock,
    params: &ProtocolParams,
) -> VmResult<()> {
    method.validate_send_block_dynamic_plasma(block, params)
}

/// Applies a single [`NomMomentum`] on top of a [`MomentumVmContext`] (`vm.MomentumVM`).
pub struct MomentumVm<'a> {
    context: &'a mut dyn MomentumVmContext,
}

impl<'a> MomentumVm<'a> {
    /// Creates a single-use [`MomentumVm`] (`vm.NewMomentumVM`).
    pub fn new(context: &'a mut dyn MomentumVmContext) -> Self {
        Self { context }
    }

    /// Folds every confirmed account block's patch from `pool` into `self.context`
    /// (`vm.MomentumVM.applyMomentum`).
    pub fn apply_momentum(
        &mut self,
        pool: &dyn AccountPool,
        momentum: &NomMomentum,
    ) -> VmResult<()> {
        self.apply_momentum_with_patches(|addr, id| pool.get_patch(addr, id), momentum)
    }

    /// Folds every confirmed account block's patch resolved via `patch_lookup` into
    /// `self.context`.
    pub fn apply_momentum_with_patches<F>(
        &mut self,
        mut patch_lookup: F,
        momentum: &NomMomentum,
    ) -> VmResult<()>
    where
        F: FnMut(Address, HashHeight) -> Option<Patch>,
    {
        for header in momentum.content.iter() {
            let patch = patch_lookup(header.address, header.identifier());
            self.context
                .add_account_block_transaction(*header, patch.as_ref())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use num_bigint::BigInt;
    use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Genesis, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::bytes::bytes_to_uint64;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
        ZenonTokenStandard, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
    };
    use zenon_nom::{DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};

    use crate::vm_context::{new_account_context, AccountVmContextImpl};

    use super::*;

    struct RollbackMomentumStore {
        frontier: NomMomentum,
        send_block: AccountBlock,
    }

    impl Genesis for RollbackMomentumStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.frontier.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.frontier.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl Momentum for RollbackMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier.identifier()
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.frontier.clone()))
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(
            &self,
            hash: Hash,
        ) -> Result<Option<AccountBlock>, ChainError> {
            if hash == self.send_block.hash {
                Ok(Some(self.send_block.clone()))
            } else {
                Ok(None)
            }
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(
            &self,
            _: SystemTime,
        ) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            unreachable!()
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
            unreachable!()
        }
        fn snapshot(&self) -> Arc<dyn Momentum> {
            unreachable!()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    fn rollback_before_save(
        amount: BigInt,
        held: i64,
    ) -> (AccountVmContextImpl, AccountBlock, AccountBlock) {
        let contract = TOKEN_CONTRACT;
        let sender = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: contract,
            amount,
            token_standard: ZNN_TOKEN_STANDARD,
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let momentum_store: Arc<dyn Momentum> = Arc::new(RollbackMomentumStore {
            frontier: NomMomentum {
                hash: Hash::from_hex(
                    "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
                )
                .unwrap(),
                height: 10,
                ..Default::default()
            },
            send_block: send_block.clone(),
        });
        let mut ctx = new_account_context(
            Some(momentum_store),
            Some(new_account_store(contract, new_mem_db())),
            None,
            None,
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(held));

        let (block, method_err) = Vm::new(&mut ctx, None)
            .rollback_embedded(
                send_block.hash,
                VmExecError::Vm(VmError::ContractMethodNotFound),
            )
            .unwrap();
        assert!(method_err
            .unwrap()
            .is_vm_error(VmError::ContractMethodNotFound));
        assert_eq!(block.block_type, BLOCK_TYPE_CONTRACT_RECEIVE);
        assert_eq!(block.address, contract);
        assert_eq!(block.from_block_hash, send_block.hash);
        assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
        (ctx, send_block, block)
    }

    /// 1:1 port of Go `vm/rollback_before_save_test.go::TestRollbackBeforeSave_RefundsTheSender`.
    #[test]
    fn rollback_before_save_refunds_the_sender() {
        let (mut ctx, send_block, block) = rollback_before_save(BigInt::from(7), 100);

        assert_eq!(block.descendant_blocks.len(), 1);
        let refund = &block.descendant_blocks[0];
        assert_eq!(refund.block_type, BLOCK_TYPE_CONTRACT_SEND);
        assert_eq!(refund.address, send_block.to_address);
        assert_eq!(refund.to_address, send_block.address);
        assert_eq!(refund.token_standard, send_block.token_standard);
        assert_eq!(refund.amount, send_block.amount);
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(100)
        );

        // Context remains usable for a normal Save/Reset cycle.
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(5));
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(105)
        );
        ctx.reset();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(100)
        );
    }

    /// 1:1 port of Go `vm/rollback_before_save_test.go::TestRollbackBeforeSave_ZeroAmountHasNoRefund`.
    #[test]
    fn rollback_before_save_zero_amount_has_no_refund() {
        let (mut ctx, _, block) = rollback_before_save(BigInt::ZERO, 100);

        assert!(block.descendant_blocks.is_empty());
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(100)
        );

        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(5));
        ctx.done();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(105)
        );
    }

    struct ZeroSporkCache;

    impl zenon_chain::store::Cache for ZeroSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    #[test]
    fn overspend_and_zero_plasma_are_rejected() {
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let recip = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let mut ctx = new_account_context(
            None,
            Some(new_account_store(user, new_mem_db())),
            Some(Arc::new(ZeroSporkCache)),
            None,
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(50));

        // Overspend fails with InsufficientBalance and leaves balance unchanged.
        let send = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: recip,
            amount: BigInt::from(51),
            token_standard: ZNN_TOKEN_STANDARD,
            ..Default::default()
        };
        let err = Vm::new(&mut ctx, None).apply_transfer(&send).unwrap_err();
        assert!(err.is_vm_error(VmError::InsufficientBalance));
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            BigInt::from(50)
        );

        // Zero-plasma user send fails with NotEnoughTotalPlasma.
        let mut zero_plasma = send;
        let err = enough_plasma(&ctx, &mut zero_plasma).unwrap_err();
        assert!(err.is_vm_error(VmError::NotEnoughTotalPlasma));
    }

    #[test]
    fn momentum_vm_apply_with_patches_folds_headers() {
        use crate::vm_context::{new_genesis_account_context, new_genesis_momentum_vm_context};
        use zenon_common::db::{Manager, MemDbManager};
        use zenon_nom::{AccountBlockTransaction, MomentumContent, BLOCK_TYPE_GENESIS_RECEIVE};

        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let genesis_actx = new_genesis_account_context(addr);
        genesis_actx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(100));
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_GENESIS_RECEIVE,
            address: addr,
            height: 1,
            ..Default::default()
        };
        let pre_changes = genesis_actx.changes().unwrap();
        block.changes_hash = patch_hash(&pre_changes);
        block.hash = block.compute_hash();
        let mut tx = AccountBlockTransaction {
            block: block.clone(),
            changes: Some(pre_changes),
        };
        let mgr = MemDbManager::new(new_mem_db());
        mgr.add(&mut tx).unwrap();
        let patch = mgr.get_patch(block.identifier()).unwrap();

        let momentum = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            content: MomentumContent(vec![block.header()]),
            ..Default::default()
        };
        let mut mctx = new_genesis_momentum_vm_context();
        let mut mvm = MomentumVm::new(&mut mctx);
        mvm.apply_momentum_with_patches(
            |a, id| {
                if a == addr && id == block.identifier() {
                    Some(patch.clone())
                } else {
                    None
                }
            },
            &momentum,
        )
        .unwrap();
        let changes = mctx.changes().unwrap();
        assert!(!changes.is_empty());
        assert_eq!(
            mctx.get_account_store(addr)
                .get_balance(ZNN_TOKEN_STANDARD)
                .unwrap(),
            BigInt::from(100)
        );
    }

    // === 1:1 port of Go `vm/auto_receive_hash_mismatch_test.go` ===

    struct AllSporksCache;

    impl zenon_chain::store::Cache for AllSporksCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(true)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    struct FailingReadDb {
        inner: Arc<dyn Db>,
    }

    impl Db for FailingReadDb {
        fn has(&self, key: &[u8]) -> Result<bool, zenon_common::db::DbError> {
            self.inner.has(key)
        }
        fn get(&self, _key: &[u8]) -> Result<Vec<u8>, zenon_common::db::DbError> {
            Err(zenon_common::db::DbError::Other(
                "leveldb: injected read failure".into(),
            ))
        }
        fn put(&self, key: &[u8], value: &[u8]) -> Result<(), zenon_common::db::DbError> {
            self.inner.put(key, value)
        }
        fn delete(&self, key: &[u8]) -> Result<(), zenon_common::db::DbError> {
            self.inner.delete(key)
        }
        fn new_iterator(&self, prefix: &[u8]) -> Box<dyn zenon_common::db::StorageIterator> {
            self.inner.new_iterator(prefix)
        }
        fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
            Arc::new(FailingReadDb {
                inner: self.inner.subset(prefix),
            })
        }
        fn changes(&self) -> Result<Patch, zenon_common::db::DbError> {
            self.inner.changes()
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            Arc::new(FailingReadDb {
                inner: self.inner.snapshot(),
            })
        }
        fn apply(&self, patch: &Patch) -> Result<(), zenon_common::db::DbError> {
            self.inner.apply(patch)
        }
    }

    struct FailingStorageAccount {
        inner: Arc<dyn Account>,
    }

    impl Account for FailingStorageAccount {
        fn identifier(&self) -> HashHeight {
            self.inner.identifier()
        }
        fn address(&self) -> Address {
            self.inner.address()
        }
        fn storage(&self) -> Arc<dyn Db> {
            Arc::new(FailingReadDb {
                inner: self.inner.storage(),
            })
        }
        fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.frontier()
        }
        fn by_hash(&self, h: Hash) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.by_hash(h)
        }
        fn by_height(&self, h: u64) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.by_height(h)
        }
        fn more_by_height(&self, h: u64, c: u64) -> Result<Vec<AccountBlock>, ChainError> {
            self.inner.more_by_height(h, c)
        }
        fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
            self.inner.get_balance(zts)
        }
        fn set_balance(&self, zts: ZenonTokenStandard, b: &BigInt) -> Result<(), ChainError> {
            self.inner.set_balance(zts, b)
        }
        fn get_balance_map(
            &self,
        ) -> Result<std::collections::HashMap<ZenonTokenStandard, BigInt>, ChainError> {
            self.inner.get_balance_map()
        }
        fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
            self.inner.get_chain_plasma()
        }
        fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
            self.inner.add_chain_plasma(add)
        }
        fn mark_as_received(&self, h: Hash) -> Result<(), ChainError> {
            self.inner.mark_as_received(h)
        }
        fn is_received(&self, h: Hash) -> bool {
            self.inner.is_received(h)
        }
        fn sequencer_front(
            &self,
            m: &dyn AccountMailbox,
        ) -> Result<Option<AccountHeader>, ChainError> {
            self.inner.sequencer_front(m)
        }
        fn sequencer_pop_front(&self) {
            self.inner.sequencer_pop_front()
        }
        fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
            self.inner.apply(patch)
        }
        fn snapshot(&self) -> Arc<dyn Account> {
            Arc::new(FailingStorageAccount {
                inner: self.inner.snapshot(),
            })
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            self.inner.changes()
        }
    }

    fn auto_receive_mismatch_setup() -> (AccountVmContextImpl, AccountBlock) {
        use zenon_abi::definition::{ABI_PILLARS, DEPOSIT_QSR_METHOD_NAME};
        use zenon_common::types::{PILLAR_CONTRACT, QSR_TOKEN_STANDARD};

        let contract = PILLAR_CONTRACT;
        let sender = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: contract,
            amount: BigInt::from(10),
            token_standard: QSR_TOKEN_STANDARD,
            data: ABI_PILLARS.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]),
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let momentum_store: Arc<dyn Momentum> = Arc::new(RollbackMomentumStore {
            frontier: NomMomentum {
                hash: Hash::from_hex(
                    "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
                )
                .unwrap(),
                height: 10,
                ..Default::default()
            },
            send_block: send_block.clone(),
        });
        let ctx = new_account_context(
            Some(momentum_store),
            Some(new_account_store(contract, new_mem_db())),
            Some(Arc::new(ZeroSporkCache)),
            None,
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, &BigInt::from(100));
        (ctx, send_block)
    }

    /// 1:1 port of Go `vm/auto_receive_hash_mismatch_test.go::TestApplyBlock_AutoReceiveHashMismatch`.
    #[test]
    fn apply_block_auto_receive_hash_mismatch() {
        let generated_for = || {
            let (mut ctx, send_block) = auto_receive_mismatch_setup();
            let (generated, exec_err) = Vm::new(&mut ctx, None)
                .generate_embedded_receive(send_block.hash)
                .unwrap();
            assert!(exec_err.is_none(), "DepositQsr must succeed: {exec_err:?}");
            generated
        };

        let mut served = generated_for();
        served.hash = Hash::new(b"tampered served hash");

        let (mut ctx, _) = auto_receive_mismatch_setup();
        let err = Vm::new(&mut ctx, None)
            .apply_block(&mut served)
            .unwrap_err();
        assert!(
            err.is_vm_error(VmError::AutoReceiveHashMismatch),
            "expected AutoReceiveHashMismatch, got {err:?}"
        );

        let (mut ctx, _) = auto_receive_mismatch_setup();
        let mut unmodified = generated_for();
        Vm::new(&mut ctx, None)
            .apply_block(&mut unmodified)
            .unwrap();
    }

    fn equal_patch_setup(fail_reads: bool) -> (AccountVmContextImpl, AccountBlock) {
        use zenon_abi::definition::{ABI_LIQUIDITY, UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME};
        use zenon_common::types::LIQUIDITY_CONTRACT;

        let contract = LIQUIDITY_CONTRACT;
        let params = Arc::new(ProtocolParams::default());
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: params.initial_bridge_administrator,
            to_address: contract,
            amount: BigInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            data: ABI_LIQUIDITY.pack_method_panic(UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME, &[]),
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let momentum_store: Arc<dyn Momentum> = Arc::new(RollbackMomentumStore {
            frontier: NomMomentum {
                hash: Hash::from_hex(
                    "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
                )
                .unwrap(),
                height: 10,
                ..Default::default()
            },
            send_block: send_block.clone(),
        });
        let base_acc = new_account_store(contract, new_mem_db());
        let acc: Arc<dyn Account> = if fail_reads {
            Arc::new(FailingStorageAccount { inner: base_acc })
        } else {
            base_acc
        };
        let ctx = crate::vm_context::new_account_context_with_params(
            Some(momentum_store),
            Some(acc),
            Some(Arc::new(AllSporksCache)),
            None,
            params,
        );
        (ctx, send_block)
    }

    /// 1:1 port of Go `vm/auto_receive_hash_mismatch_test.go::TestApplyBlock_AutoReceiveHashMismatchEqualPatch`.
    #[test]
    fn apply_block_auto_receive_hash_mismatch_equal_patch() {
        let (mut ctx, send_block) = equal_patch_setup(false);
        let (mut served, served_exec_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        assert!(served_exec_err.is_none());

        let (mut fail_ctx, _) = equal_patch_setup(true);
        let (local, local_exec_err) = Vm::new(&mut fail_ctx, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        let exec_err = local_exec_err.expect("expected injected read failure");
        assert!(exec_err.to_string().contains("injected read failure"));
        assert_eq!(local.changes_hash, served.changes_hash);
        assert_ne!(local.hash, served.hash);

        let (mut fail_ctx2, _) = equal_patch_setup(true);
        let apply_err = Vm::new(&mut fail_ctx2, None)
            .apply_block(&mut served)
            .unwrap_err();
        assert!(
            apply_err
                .to_string()
                .contains("auto-received block has different hash"),
            "unexpected error: {apply_err}"
        );
        assert!(
            !apply_err.is_vm_error(VmError::AutoReceiveHashMismatch),
            "failed local generation must NOT carry AutoReceiveHashMismatch sentinel"
        );

        let (mut ctrl_ctx, _) = equal_patch_setup(false);
        Vm::new(&mut ctrl_ctx, None)
            .apply_block(&mut served)
            .unwrap();
    }

    // === 1:1 port of Go `vm/pillar_epoch_terms_rollback_test.go` ===

    #[derive(Default)]
    struct TermsWriteFailure {
        put: Option<Vec<u8>>,
        delete: Option<Vec<u8>>,
    }

    struct TermsFailingDb {
        inner: Arc<dyn Db>,
        failure: Arc<parking_lot::Mutex<TermsWriteFailure>>,
    }

    impl Db for TermsFailingDb {
        fn has(&self, key: &[u8]) -> Result<bool, zenon_common::db::DbError> {
            self.inner.has(key)
        }
        fn get(&self, key: &[u8]) -> Result<Vec<u8>, zenon_common::db::DbError> {
            self.inner.get(key)
        }
        fn put(&self, key: &[u8], value: &[u8]) -> Result<(), zenon_common::db::DbError> {
            if self.failure.lock().put.as_deref() == Some(key) {
                return Err(zenon_common::db::DbError::Other(
                    "injected pillar storage write failure".into(),
                ));
            }
            self.inner.put(key, value)
        }
        fn delete(&self, key: &[u8]) -> Result<(), zenon_common::db::DbError> {
            if self.failure.lock().delete.as_deref() == Some(key) {
                return Err(zenon_common::db::DbError::Other(
                    "injected pillar storage write failure".into(),
                ));
            }
            self.inner.delete(key)
        }
        fn new_iterator(&self, prefix: &[u8]) -> Box<dyn zenon_common::db::StorageIterator> {
            self.inner.new_iterator(prefix)
        }
        fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
            Arc::new(TermsFailingDb {
                inner: self.inner.subset(prefix),
                failure: Arc::clone(&self.failure),
            })
        }
        fn changes(&self) -> Result<Patch, zenon_common::db::DbError> {
            self.inner.changes()
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            Arc::new(TermsFailingDb {
                inner: self.inner.snapshot(),
                failure: Arc::clone(&self.failure),
            })
        }
        fn apply(&self, patch: &Patch) -> Result<(), zenon_common::db::DbError> {
            self.inner.apply(patch)
        }
    }

    struct TermsFailingAccount {
        inner: Arc<dyn Account>,
        failure: Arc<parking_lot::Mutex<TermsWriteFailure>>,
    }

    impl Account for TermsFailingAccount {
        fn identifier(&self) -> HashHeight {
            self.inner.identifier()
        }
        fn address(&self) -> Address {
            self.inner.address()
        }
        fn storage(&self) -> Arc<dyn Db> {
            Arc::new(TermsFailingDb {
                inner: self.inner.storage(),
                failure: Arc::clone(&self.failure),
            })
        }
        fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.frontier()
        }
        fn by_hash(&self, h: Hash) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.by_hash(h)
        }
        fn by_height(&self, h: u64) -> Result<Option<AccountBlock>, ChainError> {
            self.inner.by_height(h)
        }
        fn more_by_height(&self, h: u64, c: u64) -> Result<Vec<AccountBlock>, ChainError> {
            self.inner.more_by_height(h, c)
        }
        fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
            self.inner.get_balance(zts)
        }
        fn set_balance(&self, zts: ZenonTokenStandard, b: &BigInt) -> Result<(), ChainError> {
            self.inner.set_balance(zts, b)
        }
        fn get_balance_map(
            &self,
        ) -> Result<std::collections::HashMap<ZenonTokenStandard, BigInt>, ChainError> {
            self.inner.get_balance_map()
        }
        fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
            self.inner.get_chain_plasma()
        }
        fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
            self.inner.add_chain_plasma(add)
        }
        fn mark_as_received(&self, h: Hash) -> Result<(), ChainError> {
            self.inner.mark_as_received(h)
        }
        fn is_received(&self, h: Hash) -> bool {
            self.inner.is_received(h)
        }
        fn sequencer_front(
            &self,
            m: &dyn AccountMailbox,
        ) -> Result<Option<AccountHeader>, ChainError> {
            self.inner.sequencer_front(m)
        }
        fn sequencer_pop_front(&self) {
            self.inner.sequencer_pop_front()
        }
        fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
            self.inner.apply(patch)
        }
        fn snapshot(&self) -> Arc<dyn Account> {
            Arc::new(TermsFailingAccount {
                inner: self.inner.snapshot(),
                failure: Arc::clone(&self.failure),
            })
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            self.inner.changes()
        }
    }

    struct TermsSporkCache;

    impl zenon_chain::store::Cache for TermsSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(spork.spork_id == zenon_common::types::EPOCH_REWARD_TERMS_SPORK.spork_id)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    const TERMS_VM_PILLAR: &str = "vm-terms-pillar";

    fn terms_vm_address(b: u8) -> Address {
        let mut raw = [0u8; 20];
        raw[0] = zenon_common::types::USER_ADDR_BYTE;
        raw[1] = b;
        raw[19] = b;
        Address::from_bytes(&raw).unwrap()
    }

    struct TermsPillarReader {
        backer: Address,
    }

    impl zenon_consensus::PillarReader for TermsPillarReader {
        fn get_pillar_weights(
            &self,
        ) -> Result<std::collections::HashMap<String, BigInt>, zenon_consensus::ConsensusError>
        {
            Ok(std::collections::HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn zenon_common::ticker::Ticker> {
            Arc::new(zenon_common::ticker::new_ticker(
                zenon_common::time::unix_secs_to_system_time(0),
                std::time::Duration::from_secs(1),
            ))
        }
        fn epoch_stats(
            &self,
            epoch: u64,
        ) -> Result<Option<zenon_consensus::EpochStats>, zenon_consensus::ConsensusError> {
            if epoch != 1 && epoch != 2 {
                return Err(zenon_consensus::ConsensusError::Other(
                    "unexpected epoch".into(),
                ));
            }
            let mut pillars = std::collections::HashMap::new();
            pillars.insert(
                TERMS_VM_PILLAR.to_owned(),
                zenon_consensus::EpochPillarStats {
                    epoch,
                    name: TERMS_VM_PILLAR.to_owned(),
                    block_num: 10,
                    expected_block_num: 10,
                    weight: BigInt::from(1_000),
                },
            );
            Ok(Some(zenon_consensus::EpochStats {
                epoch,
                pillars,
                total_weight: BigInt::from(1_000),
                total_blocks: 10,
            }))
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            _epoch: u64,
        ) -> Result<
            std::collections::HashMap<String, PillarDelegationDetail>,
            zenon_consensus::ConsensusError,
        > {
            let mut backers = std::collections::HashMap::new();
            backers.insert(self.backer, BigInt::from(1_000));
            let mut out = std::collections::HashMap::new();
            out.insert(
                TERMS_VM_PILLAR.to_owned(),
                PillarDelegationDetail {
                    delegation: zenon_common::types::PillarDelegation {
                        name: TERMS_VM_PILLAR.to_owned(),
                        producing: Address::ZERO,
                        weight: BigInt::from(1_000),
                    },
                    backers,
                },
            );
            Ok(out)
        }
    }

    struct DynamicRollbackMomentumStore {
        frontier: NomMomentum,
        send_block: parking_lot::Mutex<Option<AccountBlock>>,
    }

    impl Genesis for DynamicRollbackMomentumStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.frontier.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.frontier.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl Momentum for DynamicRollbackMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier.identifier()
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.frontier.clone()))
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(self.send_block.lock().clone())
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(
            &self,
            _: SystemTime,
        ) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            unreachable!()
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
            unreachable!()
        }
        fn snapshot(&self) -> Arc<dyn Momentum> {
            unreachable!()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    struct TermsVmHarness {
        ctx: AccountVmContextImpl,
        failure: Arc<parking_lot::Mutex<TermsWriteFailure>>,
        ms: Arc<DynamicRollbackMomentumStore>,
        owner: Address,
        reward: Address,
        backer: Address,
        new_producer: Address,
    }

    impl TermsVmHarness {
        fn new(
            frontier_time: i64,
            last_epoch: i64,
            records: &[zenon_abi::definition::PillarEpochTerms],
        ) -> Self {
            use zenon_abi::constants::PILLAR_STAKE_AMOUNT;
            use zenon_abi::definition::{LastEpochUpdate, ProducingPillar, NORMAL_PILLAR_TYPE};
            use zenon_abi::GoString;
            use zenon_common::types::PILLAR_CONTRACT;

            let owner = terms_vm_address(1);
            let reward = terms_vm_address(2);
            let backer = terms_vm_address(3);
            let new_producer = terms_vm_address(4);

            let failure = Arc::new(parking_lot::Mutex::new(TermsWriteFailure::default()));
            let acc: Arc<dyn Account> = Arc::new(TermsFailingAccount {
                inner: new_account_store(PILLAR_CONTRACT, new_mem_db()),
                failure: Arc::clone(&failure),
            });
            let storage = acc.storage();
            PillarInfo {
                name: GoString::from(TERMS_VM_PILLAR),
                block_producing_address: owner,
                reward_withdraw_address: reward,
                stake_address: owner,
                amount: PILLAR_STAKE_AMOUNT.clone(),
                registration_time: 0,
                revoke_time: 0,
                give_block_reward_percentage: 50,
                give_delegate_reward_percentage: 50,
                pillar_type: NORMAL_PILLAR_TYPE,
            }
            .save(&*storage)
            .unwrap();
            ProducingPillar {
                name: GoString::from(TERMS_VM_PILLAR),
                producing: owner,
            }
            .save(&*storage)
            .unwrap();
            LastEpochUpdate { last_epoch }.save(&*storage).unwrap();
            for r in records {
                r.save(&*storage).unwrap();
            }

            let params = Arc::new(ProtocolParams::default());
            let ts = zenon_common::time::unix_secs_to_system_time(frontier_time);
            let ms = Arc::new(DynamicRollbackMomentumStore {
                frontier: NomMomentum {
                    hash: Hash::from_hex(
                        "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
                    )
                    .unwrap(),
                    height: params.update_min_num_momentums + 10,
                    timestamp_unix: frontier_time as u64,
                    timestamp: Some(ts),
                    ..Default::default()
                },
                send_block: parking_lot::Mutex::new(None),
            });
            let ms_dyn: Arc<dyn Momentum> = Arc::clone(&ms) as Arc<dyn Momentum>;
            let ctx = crate::vm_context::new_account_context_with_params(
                Some(ms_dyn),
                Some(acc),
                Some(Arc::new(TermsSporkCache)),
                Some(Arc::new(TermsPillarReader { backer })),
                params,
            );
            Self {
                ctx,
                failure,
                ms,
                owner,
                reward,
                backer,
                new_producer,
            }
        }

        fn receive(&mut self, data: Vec<u8>) -> (AccountBlock, Option<VmExecError>) {
            use zenon_common::types::PILLAR_CONTRACT;

            let mut send = AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address: self.owner,
                to_address: PILLAR_CONTRACT,
                amount: BigInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data,
                ..Default::default()
            };
            send.hash = send.compute_hash();
            *self.ms.send_block.lock() = Some(send.clone());
            let ms_dyn: Arc<dyn Momentum> = Arc::clone(&self.ms) as Arc<dyn Momentum>;
            Vm::new(&mut self.ctx, Some(ms_dyn))
                .generate_embedded_receive(send.hash)
                .unwrap()
        }

        fn update_pillar(
            &mut self,
            give_block: u8,
            give_delegate: u8,
        ) -> (AccountBlock, Option<VmExecError>) {
            use zenon_abi::abi::AbiValue;
            use zenon_abi::definition::{ABI_PILLARS, UPDATE_PILLAR_METHOD_NAME};
            use zenon_abi::GoString;

            self.receive(ABI_PILLARS.pack_method_panic(
                UPDATE_PILLAR_METHOD_NAME,
                &[
                    AbiValue::from(&GoString::from(TERMS_VM_PILLAR)),
                    self.new_producer.into(),
                    self.reward.into(),
                    give_block.into(),
                    give_delegate.into(),
                ],
            ))
        }

        fn update(&mut self) -> (AccountBlock, Option<VmExecError>) {
            use zenon_abi::definition::{ABI_PILLARS, UPDATE_METHOD_NAME};

            self.receive(ABI_PILLARS.pack_method_panic(UPDATE_METHOD_NAME, &[]))
        }

        fn expect_terms(&self, want: &[[u64; 3]]) {
            let list = zenon_abi::definition::get_pillar_epoch_terms_list(
                &*self.ctx.storage(),
                TERMS_VM_PILLAR,
            )
            .unwrap();
            let got: Vec<[u64; 3]> = list
                .iter()
                .map(|r| {
                    [
                        r.effective_epoch,
                        u64::from(r.give_block_reward_percentage),
                        u64::from(r.give_delegate_reward_percentage),
                    ]
                })
                .collect();
            assert_eq!(got, want);
        }

        fn expect_pillar_unchanged(&self) {
            let p = zenon_abi::definition::get_pillar_info(&*self.ctx.storage(), TERMS_VM_PILLAR)
                .unwrap();
            assert_eq!(p.give_block_reward_percentage, 50);
            assert_eq!(p.give_delegate_reward_percentage, 50);
            assert_eq!(p.block_producing_address, self.owner);
            let err = zenon_abi::definition::get_producing_pillar_name(
                &*self.ctx.storage(),
                self.new_producer,
            )
            .unwrap_err();
            assert!(matches!(
                err,
                zenon_abi::definition::DefinitionError::Vm(VmError::DataNonExistent)
            ));
        }

        fn expect_last_epoch(&self, want: i64) {
            let last = zenon_abi::definition::get_last_epoch_update(&*self.ctx.storage()).unwrap();
            assert_eq!(last.last_epoch, want);
        }

        fn expect_history(&self, epoch: u64, give_block: u8, give_delegate: u8) {
            let hist =
                zenon_abi::definition::get_pillar_epoch_history_list(&*self.ctx.storage(), epoch)
                    .unwrap();
            assert_eq!(hist.len(), 1);
            assert_eq!(hist[0].give_block_reward_percentage, give_block);
            assert_eq!(hist[0].give_delegate_reward_percentage, give_delegate);
        }

        fn deposit_of(&self, addr: Address) -> BigInt {
            zenon_abi::definition::get_reward_deposit(&*self.ctx.storage(), &addr)
                .unwrap()
                .znn
        }

        fn epoch_credit_of(&self, epoch: u64, addr: Address) -> BigInt {
            zenon_abi::definition::get_reward_deposit_history(&*self.ctx.storage(), epoch, &addr)
                .unwrap()
                .znn
        }
    }

    /// 1:1 port of Go `vm/pillar_epoch_terms_rollback_test.go` (all 3 test functions).
    #[test]
    fn generate_embedded_receive_pillar_epoch_terms_failures_roll_back() {
        use zenon_abi::definition::{
            get_last_update, get_pillar_epoch_history_list, get_pillar_epoch_terms_key,
            get_producing_pillar_name, PillarEpochHistory, PillarEpochTerms,
        };
        use zenon_abi::GoString;

        // 1. UpdatePillar terms write failure rolls back
        {
            let mut h = TermsVmHarness::new(10, 0, &[]);
            let (block, err) = h.update_pillar(80, 10);
            assert!(err.is_none());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_SUCCESS);
            h.expect_terms(&[[0, 50, 50], [11, 80, 10]]);
            assert_eq!(
                get_producing_pillar_name(&*h.ctx.storage(), h.new_producer)
                    .unwrap()
                    .name,
                GoString::from(TERMS_VM_PILLAR)
            );

            for key in [
                get_pillar_epoch_terms_key(TERMS_VM_PILLAR, 0),
                get_pillar_epoch_terms_key(TERMS_VM_PILLAR, 11),
            ] {
                let mut h = TermsVmHarness::new(10, 0, &[]);
                h.failure.lock().put = Some(key);
                let (block, err) = h.update_pillar(80, 10);
                assert!(err
                    .unwrap()
                    .to_string()
                    .contains("injected pillar storage write failure"));
                assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
                h.expect_terms(&[]);
                h.expect_pillar_unchanged();
            }
        }

        // 2. UpdatePillar prune delete failure rolls back
        {
            let records = [
                PillarEpochTerms {
                    name: GoString::from(TERMS_VM_PILLAR),
                    effective_epoch: 0,
                    give_block_reward_percentage: 40,
                    give_delegate_reward_percentage: 40,
                },
                PillarEpochTerms {
                    name: GoString::from(TERMS_VM_PILLAR),
                    effective_epoch: 3,
                    give_block_reward_percentage: 50,
                    give_delegate_reward_percentage: 50,
                },
            ];
            let mut h = TermsVmHarness::new(10, 5, &records);
            let (block, err) = h.update_pillar(80, 10);
            assert!(err.is_none());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_SUCCESS);
            h.expect_terms(&[[3, 50, 50], [11, 80, 10]]);

            let mut h = TermsVmHarness::new(10, 5, &records);
            h.failure.lock().delete = Some(get_pillar_epoch_terms_key(TERMS_VM_PILLAR, 0));
            let (block, err) = h.update_pillar(80, 10);
            assert!(err
                .unwrap()
                .to_string()
                .contains("injected pillar storage write failure"));
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h.expect_terms(&[[0, 40, 40], [3, 50, 50]]);
            h.expect_pillar_unchanged();
        }

        // 3. Update epoch history / settlement prune failure rolls back both epochs & credits
        {
            let records = [
                PillarEpochTerms {
                    name: GoString::from(TERMS_VM_PILLAR),
                    effective_epoch: 0,
                    give_block_reward_percentage: 0,
                    give_delegate_reward_percentage: 100,
                },
                PillarEpochTerms {
                    name: GoString::from(TERMS_VM_PILLAR),
                    effective_epoch: 2,
                    give_block_reward_percentage: 50,
                    give_delegate_reward_percentage: 50,
                },
            ];
            let frontier = 2 + 1 + ProtocolParams::default().reward_time_limit;

            // Success control
            let mut h = TermsVmHarness::new(frontier, 0, &records);
            let (block, err) = h.update();
            assert!(err.is_none());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_SUCCESS);
            h.expect_last_epoch(2);
            h.expect_terms(&[[2, 50, 50]]);
            h.expect_history(1, 0, 100);
            h.expect_history(2, 50, 50);
            assert_eq!(h.epoch_credit_of(1, h.backer).to_string(), "400000000");
            assert_eq!(h.epoch_credit_of(2, h.backer).to_string(), "616666665");
            assert_eq!(h.deposit_of(h.backer).to_string(), "1016666665");
            assert_eq!(h.deposit_of(h.reward).to_string(), "1449999995");

            // Settlement prune delete fails after epoch 1 credited
            let mut h = TermsVmHarness::new(frontier, 0, &records);
            h.failure.lock().delete = Some(get_pillar_epoch_terms_key(TERMS_VM_PILLAR, 0));
            let (block, err) = h.update();
            assert!(err
                .unwrap()
                .to_string()
                .contains("injected pillar storage write failure"));
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h.expect_last_epoch(0);
            h.expect_terms(&[[0, 0, 100], [2, 50, 50]]);
            assert_eq!(h.epoch_credit_of(1, h.backer), BigInt::ZERO);
            assert_eq!(h.deposit_of(h.backer), BigInt::ZERO);
            assert_eq!(h.deposit_of(h.reward), BigInt::ZERO);

            // Epoch 2 history write fails after epoch 1 credited
            let mut h = TermsVmHarness::new(frontier, 0, &records);
            let scratch = new_mem_db();
            PillarEpochHistory {
                name: GoString::from(TERMS_VM_PILLAR),
                epoch: 2,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 0,
                produced_block_num: 0,
                expected_block_num: 0,
                weight: BigInt::ZERO,
            }
            .save(&*scratch)
            .unwrap();
            let history_key = {
                let mut it = scratch.new_iterator(&[]);
                assert!(it.next());
                it.key().expect("history key").to_vec()
            };
            h.failure.lock().put = Some(history_key);
            let (block, err) = h.update();
            assert!(err
                .unwrap()
                .to_string()
                .contains("injected pillar storage write failure"));
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h.expect_last_epoch(0);
            h.expect_terms(&[[0, 0, 100], [2, 50, 50]]);
            for epoch in [1u64, 2u64] {
                assert!(get_pillar_epoch_history_list(&*h.ctx.storage(), epoch)
                    .unwrap()
                    .is_empty());
                assert_eq!(h.epoch_credit_of(epoch, h.backer), BigInt::ZERO);
                assert_eq!(h.epoch_credit_of(epoch, h.reward), BigInt::ZERO);
            }
            assert_eq!(h.deposit_of(h.backer), BigInt::ZERO);
            assert_eq!(h.deposit_of(h.reward), BigInt::ZERO);
            assert_eq!(get_last_update(&*h.ctx.storage()).unwrap().height, 0);
        }
    }
}
