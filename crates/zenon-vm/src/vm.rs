//! Account-block and momentum VM execution engine (`vm/vm.go`).
//!
//! 1:1 port of Go `vm/vm.go` and `vm/rollback_before_save_test.go` onto v2 typestate contexts,
//! 3-way [`ExecError`], stack `U256`/`I512`/`WireInt`, non-allocating canonical [`CalldataCheck`], and
//! `ChannelLogger`.

use std::sync::Arc;

use zenon_abi::constants::{VmError, MAX_PLASMA_FOR_ACCOUNT_BLOCK};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{AccountPool, AccountStates};
use zenon_common::bytes::uint64_to_bytes;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_common::zerror;
use zenon_nom::{
    AccountBlock, DescendantBlocks, Momentum as NomMomentum, NomError, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND, MAX_DESCENDANT_DEPTH,
};
use zenon_pow::dp;
use zenon_store::Patch;

use crate::embedded::{self, CalldataCheck, EmbeddedMethod};
use crate::error::{
    AutoReceiveFailedGenerationMismatchError, AutoReceiveMismatchError, ExecError, ExecResult,
    VmExecError, VmResult,
};
use crate::plasma::{
    available_plasma, available_plasma_v2, difficulty_to_plasma, get_base_plasma_for_account_block,
};
use crate::verifier::VerifierError;
use crate::vm_context::{AccountExecCtx, BlockVmCtx, EmbeddedVmCtx, MomentumVmCtx, SporkQuery};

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

/// Outcome of [`Vm::apply_block_outcome_with_calldata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyBlockOutcome {
    /// `true` if a matching `ContractReceive` came from a local embedded execution whose contract
    /// method returned a revert error.
    pub method_failed: bool,
    /// `true` if `validate_send_block` returned [`CalldataCheck::Normalized`] and re-packed
    /// `block.data` (PR #339).
    pub calldata_normalized: bool,
}

/// Applies a single [`AccountBlock`] on top of a typestate account context (`vm.VM`).
pub struct Vm<'a, C: AccountExecCtx + ?Sized> {
    context: &'a mut C,
    frontier_store: Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>,
}

impl<'a, C: AccountExecCtx + ?Sized> Vm<'a, C> {
    /// Creates a single-use [`Vm`] executing on top of `context` (`vm.NewVM`).
    pub fn new(
        context: &'a mut C,
        frontier_store: Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>,
    ) -> Self {
        Self {
            context,
            frontier_store,
        }
    }

    /// Validates an embedded call (if `block.to_address` is a contract), applies canonical
    /// calldata normalization ONLY when [`CalldataCheck::Normalized`] is returned, and debits
    /// `block.amount` (`vm.applySend`).
    pub(crate) fn apply_send(&mut self, block: &mut AccountBlock) -> VmResult<CalldataCheck> {
        let mut check = CalldataCheck::Canonical;
        match embedded::get_embedded_method(self.context, block.to_address, &block.data) {
            Err(ExecError::Revert(VmError::NotContractAddress)) => {}
            Err(err) => return Err(err.into()),
            Ok(method) => {
                let dp_enforced = self.context.is_dynamic_plasma_spork_enforced()?;
                if dp_enforced {
                    embedded::check_no_trailing_bytes(self.context, block.to_address, &block.data)?;
                }

                let params = Arc::clone(self.context.params());
                check = method.validate_send_block(block, &params)?;
                if let CalldataCheck::Normalized(ref canonical) = check {
                    block.data.clear();
                    block.data.extend_from_slice(canonical);
                }

                if dp_enforced {
                    check_spork_gated_send_rules(&*method, block, &params)?;
                }
            }
        }

        self.apply_transfer(block)?;
        Ok(check)
    }

    /// Debits `block.amount` from the sending account (`vm.applyTransfer`).
    pub(crate) fn apply_transfer(&mut self, block: &AccountBlock) -> VmResult<()> {
        if !enough_funds(self.context, block)? {
            return Err(VmError::InsufficientBalance.into());
        }

        let amt = block
            .amount
            .as_u256()
            .ok_or_else(|| VmExecError::vm_panic("transfer amount outside U256"))?;
        self.context.sub_balance(&block.token_standard, amt)?;
        Ok(())
    }

    /// Credits a user receive block from its referenced send (`vm.applyReceive`).
    pub(crate) fn apply_receive(&mut self, block: &AccountBlock) -> VmResult<()> {
        let frontier_store = self
            .frontier_store
            .as_ref()
            .ok_or_else(|| VmExecError::internal("frontier momentum store missing"))?;
        let from_block = frontier_store
            .get_account_block_by_hash(block.from_block_hash)
            .map_err(ExecError::from_dwe_chain)?
            .ok_or(VmExecError::Verifier(VerifierError::AbFromBlockMissing))?;

        self.context.mark_as_received(block.from_block_hash)?;
        let amt = from_block
            .amount
            .as_u256()
            .ok_or_else(|| VmExecError::vm_panic("receive amount outside U256"))?;
        self.context.add_balance(&from_block.token_standard, amt)?;
        Ok(())
    }
}

impl<'a, 'ctx> Vm<'a, EmbeddedVmCtx<'ctx>> {
    /// Applies `block` on top of an [`EmbeddedVmCtx`] (`vm.applyBlock`).
    pub fn apply_block(&mut self, block: &mut AccountBlock) -> VmResult<()> {
        let _ = self.apply_block_outcome(block)?;
        Ok(())
    }

    /// Applies `block` on top of an [`EmbeddedVmCtx`], returning whether a matching
    /// `ContractReceive` came from a failed contract execution (`vm.applyBlockOutcome`).
    pub fn apply_block_outcome(&mut self, block: &mut AccountBlock) -> VmResult<bool> {
        Ok(self.apply_block_outcome_with_calldata(block)?.method_failed)
    }

    /// Applies `block` on top of an [`EmbeddedVmCtx`], reporting both `method_failed` and whether
    /// `block.data` was canonically normalized.
    pub fn apply_block_outcome_with_calldata(
        &mut self,
        block: &mut AccountBlock,
    ) -> VmResult<ApplyBlockOutcome> {
        enough_plasma(self.context, block)?;

        match block.block_type {
            BLOCK_TYPE_USER_SEND | BLOCK_TYPE_CONTRACT_SEND => {
                let check = self.apply_send(block)?;
                Ok(ApplyBlockOutcome {
                    method_failed: false,
                    calldata_normalized: !check.is_canonical(),
                })
            }
            BLOCK_TYPE_USER_RECEIVE => {
                self.apply_receive(block)?;
                Ok(ApplyBlockOutcome {
                    method_failed: false,
                    calldata_normalized: false,
                })
            }
            BLOCK_TYPE_CONTRACT_RECEIVE => {
                let method_failed = self.apply_contract_receive(block)?;
                Ok(ApplyBlockOutcome {
                    method_failed,
                    calldata_normalized: false,
                })
            }
            other => Err(VmExecError::vm_panic(format!("unknown block type {other}"))),
        }
    }

    fn apply_contract_receive(&mut self, block: &AccountBlock) -> VmResult<bool> {
        let (generated, execution_err) = self.generate_embedded_receive(block.from_block_hash)?;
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

    /// Auto-generates the embedded `ContractReceive` block for `from_block_hash`
    /// (`vm.generateEmbeddedReceive`).
    ///
    /// **C2 dispatch invariant:**
    /// - `ExecError::Revert(_) | ExecError::RevertMsg(_)` -> rolls back `FlatOverlay` to
    ///   `saved_cp` and emits status-2 `ContractReceive` + refund.
    /// - `ExecError::VmRunPanic(_)`, `ExecError::FatalStore(_)` and `ExecError::Internal(_)` ->
    ///   abort immediately without checkpoint reset or status-2 fabrication (caller discards the
    ///   whole `FlatOverlay`).
    pub fn generate_embedded_receive(
        &mut self,
        from_block_hash: Hash,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        // Mark block as received (only for contracts, using sequencer).
        self.context.sequencer_pop_front()?;

        let Some(send_block) = self.context.get_account_block_by_hash(from_block_hash)? else {
            return Err(VmExecError::Verifier(VerifierError::AbFromBlockMissing));
        };

        // Post-EmbeddedRefundSpork data-less contract-to-contract refund deposit (issue #271).
        if is_embedded_deposit(&send_block) && is_embedded_refund_spork_enforced(self.context)? {
            let amt = send_block
                .amount
                .as_u256()
                .ok_or_else(|| VmExecError::vm_panic("embedded deposit amount outside U256"))?;
            self.context.add_balance(&send_block.token_standard, amt)?;
            return self.finalize_embedded(from_block_hash, Vec::new(), None);
        }

        let method = match embedded::get_embedded_method(
            self.context,
            send_block.to_address,
            &send_block.data,
        ) {
            Ok(m) => m,
            Err(err @ ExecError::Revert(_)) => {
                return self.rollback_embedded(from_block_hash, err.into());
            }
            Err(err) => return Err(err.into()),
        };

        self.context.save();
        let amt = send_block
            .amount
            .as_u256()
            .ok_or_else(|| VmExecError::vm_panic("embedded receive amount outside U256"))?;
        self.context.add_balance(&send_block.token_standard, amt)?;

        match method.receive_block(self.context, &send_block) {
            Ok(blocks) => self.apply_descendant_sends(from_block_hash, blocks),
            Err(err @ (ExecError::Revert(_) | ExecError::RevertMsg(_))) => {
                self.rollback_embedded(from_block_hash, VmExecError::from(err))
            }
            Err(
                err
                @ (ExecError::VmRunPanic(_) | ExecError::FatalStore(_) | ExecError::Internal(_)),
            ) => Err(err.into()),
        }
    }

    /// Applies the sends a successful embedded method returned and finalizes its receive block. A
    /// send that fails, or more than [`MAX_DESCENDANT_DEPTH`] of them, rolls the whole call back.
    fn apply_descendant_sends(
        &mut self,
        from_block_hash: Hash,
        mut descendant_blocks: Vec<AccountBlock>,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        if descendant_blocks.len() > MAX_DESCENDANT_DEPTH {
            let err = NomError::DescendantDepthExceeded {
                max: MAX_DESCENDANT_DEPTH,
            };
            return self.rollback_embedded(from_block_hash, VmExecError::from(err));
        }
        for dblock in &mut descendant_blocks {
            match self.apply_send(dblock) {
                Ok(_) => {}
                Err(err) if err.is_vm_run_panic() || err.is_local_fault() => {
                    return Err(err);
                }
                Err(err) => {
                    return self.rollback_embedded(from_block_hash, err);
                }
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
        let Some(send_block) = self.context.get_account_block_by_hash(from_block_hash)? else {
            return Err(VmExecError::vm_panic(
                "impossible to not find send-block at rollback",
            ));
        };

        self.context.reset();
        // Credit back the incoming tokens (rolled back by `reset()`) so they can be refunded.
        let amt = send_block
            .amount
            .as_u256()
            .ok_or_else(|| VmExecError::vm_panic("rollback receive amount outside U256"))?;
        self.context.add_balance(&send_block.token_standard, amt)?;
        let mut descendant_blocks = Vec::with_capacity(1);

        if send_block.amount.is_positive() {
            let mut d_block = AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: send_block.to_address,
                to_address: send_block.address,
                amount: send_block.amount.clone(),
                token_standard: send_block.token_standard,
                ..Default::default()
            };

            let res = if is_embedded_address(d_block.to_address)
                && is_embedded_refund_spork_enforced(self.context)?
            {
                self.apply_transfer(&d_block)
            } else {
                self.apply_send(&mut d_block).map(|_| ())
            };
            if let Err(err) = res {
                zerror!(target: targets::VM, &format!("Unable to apply descendant blocks for refund: reason={} send_block_hash={}", err, send_block.hash));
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
        let previous = self.context.identifier()?;
        let (mut prev_hash, mut height) = (previous.hash, previous.height + 1);

        let acknowledged = self
            .context
            .momentum_store()
            .identifier()
            .map_err(ExecError::from_dwe_chain)?;
        if acknowledged.height == 0 {
            return Err(VmExecError::internal(
                "momentum store has no frontier momentum",
            ));
        }
        let chain_id = self
            .context
            .momentum_store()
            .genesis()
            .map(|g| g.chain_identifier())
            .unwrap_or(1);
        let contract_addr = self.context.address();

        for dblock in &mut descendant_blocks {
            dblock.version = 1;
            dblock.chain_identifier = chain_id;
            dblock.block_type = BLOCK_TYPE_CONTRACT_SEND;
            dblock.address = contract_addr;
            dblock.momentum_acknowledged = acknowledged;
            dblock.previous_hash = prev_hash;
            dblock.height = height;
            dblock.changes_hash = Hash::ZERO;
            dblock.hash = dblock.compute_hash();
            prev_hash = dblock.hash;
            height += 1;
        }

        let changes_hash = self.context.changes_hash();
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: chain_id,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: contract_addr,
            from_block_hash,
            momentum_acknowledged: acknowledged,
            previous_hash: prev_hash,
            height,
            data: uint64_to_bytes(err_to_status(execution_error.as_ref())).to_vec(),
            descendant_blocks: DescendantBlocks::from(descendant_blocks),
            changes_hash,
            ..Default::default()
        };
        block.hash = block.compute_hash();

        Ok((block, execution_error))
    }
}

impl<'a, 'ctx> Vm<'a, BlockVmCtx<'ctx>> {
    /// Applies `block` on top of a [`BlockVmCtx`] (`UserVmCtx` or `EmbeddedVmCtx`).
    pub fn apply_block(&mut self, block: &mut AccountBlock) -> VmResult<()> {
        let _ = self.apply_block_outcome(block)?;
        Ok(())
    }

    /// Applies `block` on top of a [`BlockVmCtx`] and reports whether a matching `ContractReceive`
    /// came from a failed embedded execution (`vm.applyBlockOutcome`).
    pub fn apply_block_outcome(&mut self, block: &mut AccountBlock) -> VmResult<bool> {
        Ok(self.apply_block_outcome_with_calldata(block)?.method_failed)
    }

    /// Applies `block` on top of a [`BlockVmCtx`], reporting both `method_failed` and whether
    /// `block.data` was canonically normalized.
    pub fn apply_block_outcome_with_calldata(
        &mut self,
        block: &mut AccountBlock,
    ) -> VmResult<ApplyBlockOutcome> {
        match self.context {
            BlockVmCtx::User(user_ctx) => {
                enough_plasma(user_ctx, block)?;
                let mut vm = Vm::new(user_ctx, self.frontier_store.clone());
                match block.block_type {
                    BLOCK_TYPE_USER_SEND | BLOCK_TYPE_CONTRACT_SEND => {
                        let check = vm.apply_send(block)?;
                        Ok(ApplyBlockOutcome {
                            method_failed: false,
                            calldata_normalized: !check.is_canonical(),
                        })
                    }
                    BLOCK_TYPE_USER_RECEIVE => {
                        vm.apply_receive(block)?;
                        Ok(ApplyBlockOutcome {
                            method_failed: false,
                            calldata_normalized: false,
                        })
                    }
                    BLOCK_TYPE_CONTRACT_RECEIVE => Err(VmExecError::vm_panic(
                        "ContractReceive requires EmbeddedVmCtx",
                    )),
                    other => Err(VmExecError::vm_panic(format!("unknown block type {other}"))),
                }
            }
            BlockVmCtx::Embedded(emb_ctx) => Vm::new(emb_ctx, self.frontier_store.clone())
                .apply_block_outcome_with_calldata(block),
        }
    }

    /// Auto-generates the embedded `ContractReceive` block for `from_block_hash` when backed by
    /// [`BlockVmCtx::Embedded`].
    pub fn generate_embedded_receive(
        &mut self,
        from_block_hash: Hash,
    ) -> VmResult<(AccountBlock, Option<VmExecError>)> {
        let Some(emb_ctx) = self.context.as_embedded_mut() else {
            return Err(VmExecError::vm_panic(
                "generate_embedded_receive requires EmbeddedVmCtx",
            ));
        };
        Vm::new(emb_ctx, self.frontier_store.clone()).generate_embedded_receive(from_block_hash)
    }
}

/// Checks plasma availability and computes `block.total_plasma` and `block.base_plasma`
/// (`vm.enoughPlasma`).
///
/// A block of an embedded contract keeps the values it came with. Below the height of the contract
/// receive rules a momentum may hold such a block with plasma, and go-zenon-v1 stores that one, not the
/// one with zeros that it generates to compare it; so both values are part of its `ChangesHash`.
pub fn enough_plasma(
    context: &mut (impl AccountExecCtx + ?Sized),
    block: &mut AccountBlock,
) -> VmResult<()> {
    if is_embedded_address(block.address) {
        return Ok(());
    }

    let dp_enforced = context.is_dynamic_plasma_spork_enforced()?;

    if block.fused_plasma > 0 {
        let available = if dp_enforced {
            available_plasma_v2(context.cache_store(), &context.account_store())?
        } else {
            available_plasma(context.cache_store(), &context.account_store())?
        };
        if available < block.fused_plasma {
            return Err(VmError::NotEnoughPlasma.into());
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

    let total_plasma = sum_plasma(pow_plasma, block.fused_plasma, max_plasma_for_block)?;
    let base_plasma = get_base_plasma_for_account_block(context, block)?;
    if total_plasma < base_plasma {
        return Err(VmError::NotEnoughTotalPlasma.into());
    }

    block.base_plasma = base_plasma;
    block.total_plasma = total_plasma;
    context.add_chain_plasma(block.fused_plasma)?;
    Ok(())
}

/// The plasma that PoW and fused plasma give a block together, which may have at most `max`.
fn sum_plasma(pow_plasma: u64, fused_plasma: u64, max: u64) -> VmResult<u64> {
    match pow_plasma.checked_add(fused_plasma) {
        Some(total) if total <= max => Ok(total),
        _ => Err(VmError::BlockPlasmaLimitReached.into()),
    }
}

/// Checks whether the sending account holds at least `block.amount` of `block.token_standard`
/// (`vm.enoughFunds`).
pub fn enough_funds(
    context: &(impl AccountExecCtx + ?Sized),
    block: &AccountBlock,
) -> ExecResult<bool> {
    if block.token_standard == ZenonTokenStandard::ZERO {
        return Ok(true);
    }
    let balance: U256 = context.get_balance(block.token_standard)?;
    Ok(WireInt::from_u256(balance) >= block.amount)
}

/// Reports whether `EmbeddedRefundSpork` is active at `context`'s acknowledged momentum
/// (`vm.isEmbeddedRefundSporkEnforced`).
#[inline]
pub fn is_embedded_refund_spork_enforced(context: &(impl SporkQuery + ?Sized)) -> ExecResult<bool> {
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
) -> ExecResult<()> {
    method.validate_send_block_dynamic_plasma(block, params)
}

/// Applies a single [`NomMomentum`] on top of a [`MomentumVmCtx`] (`vm.MomentumVM`).
pub struct MomentumVm<'a, 'ctx> {
    context: &'a mut MomentumVmCtx<'ctx>,
}

impl<'a, 'ctx> MomentumVm<'a, 'ctx> {
    /// Creates a single-use [`MomentumVm`] (`vm.NewMomentumVM`).
    pub fn new(context: &'a mut MomentumVmCtx<'ctx>) -> Self {
        Self { context }
    }

    /// Folds the patch of every account block that `momentum` confirms from `accounts` into
    /// `self.context` (`vm.MomentumVM.applyMomentum`).
    pub fn apply_momentum(
        &mut self,
        accounts: &dyn AccountStates,
        momentum: &NomMomentum,
    ) -> VmResult<()> {
        self.apply_momentum_with_patches(|addr, id| accounts.get_patch(addr, id), momentum)
    }

    /// Folds every confirmed account block's patch from `pool` into `self.context`.
    pub fn apply_momentum_pool(
        &mut self,
        pool: &AccountPool,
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
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use zenon_chain::account::AccountStore;
    use zenon_chain::store::{CacheReader, Genesis};
    use zenon_chain::ChainError;
    use zenon_common::bytes::bytes_to_uint64;
    use zenon_common::math::I512;
    use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail, LIQUIDITY_CONTRACT,
        PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, QSR_TOKEN_STANDARD, TOKEN_CONTRACT,
        ZNN_TOKEN_STANDARD,
    };
    use zenon_consensus::{ConsensusError, EpochPillarStats, EpochStats, PillarReader};
    use zenon_nom::{Momentum as NomMomentum, MomentumTransaction};
    use zenon_store::{FlatOverlay, StateView, ENTRY_BY_HEIGHT_PREFIX};

    use crate::vm_context::{
        new_genesis_account_context, new_genesis_momentum_vm_context, EmbeddedVmCtx,
        KvStateSnapshot, UserVmCtx,
    };

    use super::*;

    struct TestGenesis(NomMomentum);

    impl Genesis for TestGenesis {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            hash == self.0.hash
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.0.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.0.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    struct ZeroSporkCache;

    impl CacheReader for ZeroSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
    }

    struct AllSporksCache;

    impl CacheReader for AllSporksCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(true)
        }
    }

    struct EmptyPillarReader;

    impl PillarReader for EmptyPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                Duration::from_secs(1),
            ))
        }
        fn epoch_stats(&self, _: u64) -> Result<Option<EpochStats>, ConsensusError> {
            Ok(None)
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            _: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            Ok(HashMap::new())
        }
    }

    fn build_momentum_store_with_send(
        frontier: NomMomentum,
        send_block: &AccountBlock,
        params: Arc<ProtocolParams>,
    ) -> MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(frontier.clone()));
        let mut store = MomentumStore::with_params(
            Some(Arc::clone(&genesis)),
            MemKv::new(),
            Arc::clone(&params),
        );
        let raw_m = frontier.serialize().unwrap();
        store.set_frontier(frontier.identifier(), &raw_m).unwrap();

        let mut acc = store.account_store_mut(send_block.address);
        let raw_b = send_block.serialize().unwrap();
        acc.set_frontier(send_block.identifier(), &raw_b).unwrap();
        let header = send_block.header();
        store
            .kv_mut()
            .put(
                &zenon_common::bytes::join_bytes(&[
                    zenon_chain::momentum::ACCOUNT_HEADER_BY_HASH_PREFIX,
                    send_block.hash.bytes(),
                ]),
                &header.serialize(),
            )
            .unwrap();

        let kv: Arc<dyn KvRead + Send + Sync> = Arc::new(store.into_inner());
        MomentumStore::with_params(Some(genesis), kv, params)
    }

    /// A contract holding `held` ZNN and the unreceived send of `amount` ZNN to it.
    fn pending_embedded_receive(
        contract: Address,
        amount: WireInt,
        held: u64,
    ) -> (EmbeddedVmCtx<'static>, AccountBlock) {
        let sender = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: contract,
            amount,
            token_standard: ZNN_TOKEN_STANDARD,
            height: 1,
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 10,
            ..Default::default()
        };
        let params = Arc::new(ProtocolParams::default());
        let momentum_store =
            build_momentum_store_with_send(frontier, &send_block, Arc::clone(&params));

        let mut ctx = EmbeddedVmCtx::new(
            contract,
            FlatOverlay::for_nom(StateView::Empty),
            momentum_store,
            Arc::new(ZeroSporkCache),
            Arc::new(EmptyPillarReader),
            params,
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(held))
            .unwrap();
        (ctx, send_block)
    }

    fn rollback_before_save(
        amount: WireInt,
        held: u64,
    ) -> (EmbeddedVmCtx<'static>, AccountBlock, AccountBlock) {
        let (mut ctx, send_block) = pending_embedded_receive(TOKEN_CONTRACT, amount, held);
        let contract = send_block.to_address;
        let (block, method_err) = Vm::new(&mut ctx, None)
            .rollback_embedded(
                send_block.hash,
                VmExecError::from(VmError::ContractMethodNotFound),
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

    /// go-zenon-v1 `generateEmbeddedReceive` step 5: a call may emit 10,000 sends, and one more
    /// rolls it back with a refund.
    #[test]
    fn embedded_call_emitting_too_many_sends_is_rolled_back() {
        for (count, status, kept, held) in [
            (10_000, RESULT_SUCCESS, 10_000, 107),
            (10_001, RESULT_FAIL, 1, 100),
        ] {
            let (mut ctx, send_block) =
                pending_embedded_receive(TOKEN_CONTRACT, WireInt::from_u64(7), 100);
            ctx.save();
            ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(7))
                .unwrap();
            let sends = vec![
                AccountBlock {
                    block_type: BLOCK_TYPE_CONTRACT_SEND,
                    address: send_block.to_address,
                    to_address: send_block.address,
                    token_standard: ZNN_TOKEN_STANDARD,
                    ..Default::default()
                };
                count
            ];
            let (block, method_err) = Vm::new(&mut ctx, None)
                .apply_descendant_sends(send_block.hash, sends)
                .unwrap();
            assert_eq!(bytes_to_uint64(&block.data), status, "{count} sends");
            assert_eq!(method_err.is_some(), status == RESULT_FAIL);
            assert_eq!(block.descendant_blocks.len(), kept);
            assert_eq!(
                ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
                U256::from_u64(held)
            );
            if status == RESULT_FAIL {
                assert_eq!(block.descendant_blocks[0].to_address, send_block.address);
                assert_eq!(block.descendant_blocks[0].amount, send_block.amount);
            }
        }
    }

    /// go-zenon-v1 `generateEmbeddedReceive` step 3: whatever `GetMethod` fails with, the sender gets
    /// the amount back. No send gets as far as to a contract that isn't active.
    #[test]
    fn a_send_to_a_contract_that_is_not_active_is_refunded() {
        let (mut ctx, send_block) =
            pending_embedded_receive(PTLC_CONTRACT, WireInt::from_u64(7), 0);
        let (block, method_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        assert!(method_err
            .unwrap()
            .is_vm_error(VmError::ContractDoesntExist));
        assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
        assert_eq!(block.descendant_blocks.len(), 1);
        assert_eq!(block.descendant_blocks[0].amount, send_block.amount);
        assert_eq!(block.descendant_blocks[0].to_address, send_block.address);
    }

    /// The state of a momentum without the momentums.
    struct NoMomentums(Arc<dyn KvRead + Send + Sync>);

    impl KvRead for NoMomentums {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            if key.starts_with(ENTRY_BY_HEIGHT_PREFIX) {
                return Err(KvError::Corrupt("a momentum is read".into()));
            }
            self.0.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.0.iter_prefix(prefix)
        }
    }

    /// The receive of a contract acknowledges a momentum and stands on a block of the contract.
    /// It takes the identifiers of both, as go-zenon-v1 does (`vm.finalizeEmbedded`).
    #[test]
    fn a_contract_receive_is_put_together_without_reading_its_momentum() {
        let (ctx, send_block) = pending_embedded_receive(TOKEN_CONTRACT, WireInt::from_u64(7), 0);
        let acknowledged = ctx.momentum_store().identifier().unwrap();
        let below = HashHeight::new(Hash::new(b"below"), 4);
        let mut overlay = FlatOverlay::for_nom(StateView::Empty);
        AccountStore::new(TOKEN_CONTRACT, &mut overlay)
            .set_frontier(below, b"not a block")
            .unwrap();
        let mut ctx = EmbeddedVmCtx::new(
            TOKEN_CONTRACT,
            overlay,
            MomentumStore::new(
                None,
                Arc::new(NoMomentums(ctx.momentum_store().kv().clone())),
            ),
            Arc::new(ZeroSporkCache),
            Arc::new(EmptyPillarReader),
            Arc::default(),
        );
        ctx.save();
        let (block, method_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        assert!(method_err.is_some());
        let refund = &block.descendant_blocks[0];
        assert_eq!(refund.previous(), below);
        assert_eq!((block.previous_hash, block.height), (refund.hash, 6));
        assert_eq!(block.momentum_acknowledged, acknowledged);
        assert_eq!(refund.momentum_acknowledged, acknowledged);
    }

    /// 1:1 port of Go `vm/rollback_before_save_test.go::TestRollbackBeforeSave_RefundsTheSender`.
    #[test]
    fn rollback_before_save_refunds_the_sender() {
        let (mut ctx, send_block, block) = rollback_before_save(WireInt::from_u64(7), 100);

        assert_eq!(block.descendant_blocks.len(), 1);
        let refund = &block.descendant_blocks[0];
        assert_eq!(refund.block_type, BLOCK_TYPE_CONTRACT_SEND);
        assert_eq!(refund.address, send_block.to_address);
        assert_eq!(refund.to_address, send_block.address);
        assert_eq!(refund.token_standard, send_block.token_standard);
        assert_eq!(refund.amount, send_block.amount);
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(100)
        );

        // Context remains usable for a normal Save/Reset cycle.
        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(5))
            .unwrap();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(105)
        );
        ctx.reset();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(100)
        );
    }

    /// 1:1 port of Go `vm/rollback_before_save_test.go::TestRollbackBeforeSave_ZeroAmountHasNoRefund`.
    #[test]
    fn rollback_before_save_zero_amount_has_no_refund() {
        let (mut ctx, _, block) = rollback_before_save(WireInt::ZERO, 100);

        assert!(block.descendant_blocks.is_empty());
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(100)
        );

        ctx.save();
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(5))
            .unwrap();
        ctx.done();
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(105)
        );
    }

    #[test]
    fn overspend_and_zero_plasma_are_rejected() {
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let recip = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let mut ctx = UserVmCtx::with_default_params(
            user,
            FlatOverlay::for_nom(StateView::Empty),
            Arc::new(ZeroSporkCache),
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(50))
            .unwrap();

        // Overspend fails with InsufficientBalance and leaves balance unchanged.
        let send = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: recip,
            amount: WireInt::from_u64(51),
            token_standard: ZNN_TOKEN_STANDARD,
            ..Default::default()
        };
        let err = Vm::new(&mut ctx, None).apply_transfer(&send).unwrap_err();
        assert!(err.is_vm_error(VmError::InsufficientBalance));
        assert_eq!(
            ctx.get_balance(ZNN_TOKEN_STANDARD).unwrap(),
            U256::from_u64(50)
        );

        // Zero-plasma user send fails with NotEnoughTotalPlasma.
        let mut zero_plasma = send;
        let err = enough_plasma(&mut ctx, &mut zero_plasma).unwrap_err();
        assert!(err.is_vm_error(VmError::NotEnoughTotalPlasma));
    }

    /// 5,000 QSR are fused for every account, which pay for 10,500,000 plasma. No spork is active.
    struct FusedCache;

    impl CacheReader for FusedCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::from_u64(500_000_000_000))
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
    }

    /// The errors, the plasma fields and the chain plasma are those that `EnoughPlasma` of go-zenon-v1
    /// leaves for the same blocks: a block that is refused keeps the fields it came with.
    #[test]
    fn enough_plasma_writes_the_fields_only_of_a_block_that_pays() {
        const KEPT: (u64, u64, u64) = (7, 9, 0);
        const PAID: (u64, u64, u64) = (21_068, 10_500_000, 10_500_000);
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let recip = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let (contract, unknown) = (PLASMA_CONTRACT, &[0xff; 4][..]);
        let too_big = &[0; 16_385][..];
        let no_fused = "not enough plasma on account";
        let limit = "plasma limit for account-block reached";
        let data_too_big = "account-block data field is too big";
        let too_few = "not enough TotalPlasma provided for account-block (PoW + Fused)";
        // Fused plasma, difficulty, receiver, data; error; base plasma, total plasma, chain plasma.
        let cases = [
            (10_500_001, 0, contract, unknown, no_fused, KEPT),
            (10_500_000, 1500, contract, unknown, limit, KEPT),
            (10_500_000, 1500, recip, too_big, limit, KEPT),
            (0, 0, contract, unknown, "method not found in the abi", KEPT),
            (0, 0, recip, too_big, data_too_big, KEPT),
            (0, 0, recip, &[], too_few, KEPT),
            (20_998, 1500, recip, &[], too_few, KEPT),
            (20_999, 1500, recip, &[], "", (21_000, 21_000, 20_999)),
            (10_500_000, 0, recip, &[1], "", PAID),
        ];
        for (fused_plasma, difficulty, to_address, data, error, plasma) in cases {
            let mut ctx = UserVmCtx::with_default_params(
                user,
                FlatOverlay::for_nom(StateView::Empty),
                Arc::new(FusedCache),
            );
            let mut block = AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address: user,
                to_address,
                data: data.to_vec(),
                fused_plasma,
                difficulty,
                base_plasma: 7,
                total_plasma: 9,
                ..Default::default()
            };
            let found = enough_plasma(&mut ctx, &mut block).err();
            assert_eq!(found.map(|e| e.to_string()).unwrap_or_default(), error);
            let chain_plasma = ctx.account_store().get_chain_plasma().unwrap();
            assert_eq!(
                (block.base_plasma, block.total_plasma, chain_plasma),
                (plasma.0, plasma.1, U256::from_u64(plasma.2)),
                "{fused_plasma} fused, difficulty {difficulty}: {error}"
            );
        }
    }

    /// PoW and fused plasma are each limited before, so no block gets here with a sum of more than 64 bits.
    #[test]
    fn plasma_of_a_block_does_not_wrap() {
        assert_eq!(sum_plasma(3, 4, 7).unwrap(), 7);
        for (pow, fused) in [(3, 5), (u64::MAX, 1), (u64::MAX, 8), (u64::MAX, u64::MAX)] {
            let err = sum_plasma(pow, fused, 7).unwrap_err();
            assert!(err.is_vm_error(VmError::BlockPlasmaLimitReached), "{err}");
        }
    }

    #[test]
    fn momentum_vm_apply_with_patches_folds_headers() {
        use zenon_nom::{MomentumContent, BLOCK_TYPE_GENESIS_RECEIVE};

        let addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let mut genesis_actx = new_genesis_account_context(addr);
        genesis_actx
            .add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(100))
            .unwrap();
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_GENESIS_RECEIVE,
            address: addr,
            height: 1,
            ..Default::default()
        };
        block.changes_hash = genesis_actx.changes_hash();
        block.hash = block.compute_hash();
        let raw_block = block.serialize().unwrap();
        genesis_actx
            .account_store_mut()
            .set_frontier(block.identifier(), &raw_block)
            .unwrap();
        let patch = genesis_actx.changes();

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
        let changes = mctx.changes();
        assert!(!changes.is_empty());
        assert_eq!(
            mctx.store()
                .account_store(addr)
                .get_balance(ZNN_TOKEN_STANDARD)
                .unwrap(),
            U256::from_u64(100)
        );
    }

    // === 1:1 port of Go `vm/auto_receive_hash_mismatch_test.go` ===

    fn auto_receive_mismatch_setup() -> (EmbeddedVmCtx<'static>, AccountBlock) {
        use zenon_abi::definition::{ABI_PILLARS, DEPOSIT_QSR_METHOD_NAME};

        let contract = PILLAR_CONTRACT;
        let sender = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: contract,
            amount: WireInt::from_u64(10),
            token_standard: QSR_TOKEN_STANDARD,
            height: 1,
            data: ABI_PILLARS.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]),
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 10,
            ..Default::default()
        };
        let params = Arc::new(ProtocolParams::default());
        let momentum_store =
            build_momentum_store_with_send(frontier, &send_block, Arc::clone(&params));
        let mut ctx = EmbeddedVmCtx::new(
            contract,
            FlatOverlay::for_nom(StateView::Empty),
            momentum_store,
            Arc::new(ZeroSporkCache),
            Arc::new(EmptyPillarReader),
            params,
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(100))
            .unwrap();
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

    /// 1:1 port of Go `vm/auto_receive_hash_mismatch_test.go::TestApplyBlock_AutoReceiveHashMismatchEqualPatch`.
    ///
    /// Verifies issue #239: when local embedded execution reverts (`execution_err = Some`) and
    /// produces the exact same `changes_hash` as `served` (only `sequencer_pop_front` mutated)
    /// while differing in `hash` (`RESULT_FAIL` vs `RESULT_SUCCESS`), `apply_block` returns
    /// `AutoReceiveFailedGenerationMismatchError` which does NOT match `AutoReceiveHashMismatch`.
    #[test]
    fn apply_block_auto_receive_hash_mismatch_equal_patch() {
        use zenon_abi::definition::{ABI_LIQUIDITY, UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME};

        let contract = LIQUIDITY_CONTRACT;
        let params_ok = Arc::new(ProtocolParams::default());
        let params_mismatch_val = ProtocolParams {
            initial_bridge_administrator: Address::parse(
                "z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p",
            )
            .unwrap(),
            ..Default::default()
        };
        let params_mismatch = Arc::new(params_mismatch_val);

        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: params_ok.initial_bridge_administrator,
            to_address: contract,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            height: 1,
            data: ABI_LIQUIDITY.pack_method_panic(UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME, &[]),
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 10,
            ..Default::default()
        };

        let make_ctx = |params: Arc<ProtocolParams>| {
            let ms =
                build_momentum_store_with_send(frontier.clone(), &send_block, Arc::clone(&params));
            EmbeddedVmCtx::new(
                contract,
                FlatOverlay::for_nom(StateView::Empty),
                ms,
                Arc::new(AllSporksCache),
                Arc::new(EmptyPillarReader),
                params,
            )
        };

        let mut ctx_ok = make_ctx(Arc::clone(&params_ok));
        let (mut served, served_exec_err) = Vm::new(&mut ctx_ok, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        assert!(served_exec_err.is_none());

        let mut ctx_fail = make_ctx(Arc::clone(&params_mismatch));
        let (local, local_exec_err) = Vm::new(&mut ctx_fail, None)
            .generate_embedded_receive(send_block.hash)
            .unwrap();
        let exec_err = local_exec_err.expect("expected local contract revert");
        assert!(exec_err.is_revert());
        assert_eq!(local.changes_hash, served.changes_hash);
        assert_ne!(local.hash, served.hash);

        let mut ctx_fail2 = make_ctx(params_mismatch);
        let apply_err = Vm::new(&mut ctx_fail2, None)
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
        assert!(apply_err
            .as_auto_receive_failed_generation_mismatch()
            .is_some());

        let mut ctrl_ctx = make_ctx(params_ok);
        Vm::new(&mut ctrl_ctx, None)
            .apply_block(&mut served)
            .unwrap();
    }

    // === C2 Mandatory 3-way ExecError separation tests ===

    struct CorruptStorageKv {
        err_kind: fn() -> KvError,
    }

    impl KvRead for CorruptStorageKv {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            // Let sequencer cursor read succeed (`[0x07]`), fail on contract storage reads (`[0x04]`).
            if key.starts_with(zenon_chain::account::STORAGE_KEY_PREFIX) {
                return Err((self.err_kind)());
            }
            Ok(None)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            if prefix.starts_with(zenon_chain::account::STORAGE_KEY_PREFIX) {
                return Err((self.err_kind)());
            }
            Ok(Box::new(std::iter::empty()))
        }
    }

    #[test]
    fn generate_embedded_receive_propagates_fatal_store_and_vm_run_panic_without_status2() {
        use zenon_abi::definition::{ABI_PILLARS, DEPOSIT_QSR_METHOD_NAME};

        let contract = PILLAR_CONTRACT;
        let sender = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let send_block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: sender,
            to_address: contract,
            amount: WireInt::from_u64(10),
            token_standard: QSR_TOKEN_STANDARD,
            height: 1,
            data: ABI_PILLARS.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]),
            hash: Hash::from_hex(
                "03aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb902",
            )
            .unwrap(),
            ..Default::default()
        };
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 10,
            ..Default::default()
        };
        let params = Arc::new(ProtocolParams::default());

        // 1. KvError::Corrupt -> ExecError::FatalStore (NEVER status-2 Revert!)
        {
            let snap = KvStateSnapshot::new(CorruptStorageKv {
                err_kind: || KvError::Corrupt("injected crc failure".into()),
            });
            let ms =
                build_momentum_store_with_send(frontier.clone(), &send_block, Arc::clone(&params));
            let mut ctx = EmbeddedVmCtx::new(
                contract,
                FlatOverlay::for_nom(StateView::Snapshot(&snap)),
                ms,
                Arc::new(ZeroSporkCache),
                Arc::new(EmptyPillarReader),
                Arc::clone(&params),
            );
            let err = Vm::new(&mut ctx, None)
                .generate_embedded_receive(send_block.hash)
                .unwrap_err();
            assert!(err.is_fatal_store(), "expected FatalStore, got {err:?}");
            assert!(!err.is_revert());
            assert!(!err.is_vm_run_panic());
        }

        // 2. KvError::Closed -> ExecError::Internal (NEVER VmRunPanic, NEVER status-2 Revert!)
        {
            let snap = KvStateSnapshot::new(CorruptStorageKv {
                err_kind: || KvError::Closed,
            });
            let ms = build_momentum_store_with_send(frontier, &send_block, Arc::clone(&params));
            let mut ctx = EmbeddedVmCtx::new(
                contract,
                FlatOverlay::for_nom(StateView::Snapshot(&snap)),
                ms,
                Arc::new(ZeroSporkCache),
                Arc::new(EmptyPillarReader),
                params,
            );
            let err = Vm::new(&mut ctx, None)
                .generate_embedded_receive(send_block.hash)
                .unwrap_err();
            assert!(
                matches!(err, VmExecError::Exec(ExecError::Internal(_))),
                "expected Internal, got {err:?}"
            );
            assert!(!err.is_vm_error(VmError::VmRunPanic));
            assert!(!err.is_fatal_store());
            assert!(!err.is_revert());
        }
    }

    // === 1:1 port of Go `vm/pillar_epoch_terms_rollback_test.go` ===

    struct TermsSporkCache;

    impl CacheReader for TermsSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(spork.spork_id == zenon_common::types::EPOCH_REWARD_TERMS_SPORK.spork_id)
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

    impl PillarReader for TermsPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                Duration::from_secs(1),
            ))
        }
        fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
            if epoch != 1 && epoch != 2 {
                return Err(ConsensusError::Other("unexpected epoch".into()));
            }
            let mut pillars = HashMap::new();
            pillars.insert(
                TERMS_VM_PILLAR.to_owned(),
                EpochPillarStats {
                    epoch,
                    name: TERMS_VM_PILLAR.to_owned(),
                    block_num: 10,
                    expected_block_num: 10,
                    weight: I512::from_u64(1_000),
                },
            );
            Ok(Some(EpochStats {
                epoch,
                pillars,
                total_weight: I512::from_u64(1_000),
                total_blocks: 10,
            }))
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            _epoch: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            let mut backers = HashMap::new();
            backers.insert(self.backer, I512::from_u64(1_000));
            let mut out = HashMap::new();
            out.insert(
                TERMS_VM_PILLAR.to_owned(),
                PillarDelegationDetail {
                    delegation: zenon_common::types::PillarDelegation {
                        name: TERMS_VM_PILLAR.to_owned(),
                        producing: Address::ZERO,
                        weight: I512::from_u64(1_000),
                    },
                    backers,
                },
            );
            Ok(out)
        }
    }

    struct DynamicSendKv {
        base: Mutex<MemKv>,
    }

    impl DynamicSendKv {
        fn new(kv: MemKv) -> Self {
            Self {
                base: Mutex::new(kv),
            }
        }

        fn insert_send_block(&self, send: &AccountBlock) {
            let mut guard = self.base.lock().unwrap();
            let mut store = MomentumStore::new(None, &mut *guard);
            let raw_b = send.serialize().unwrap();
            store
                .account_store_mut(send.address)
                .set_frontier(send.identifier(), &raw_b)
                .unwrap();
            let header = send.header();
            store
                .kv_mut()
                .put(
                    &zenon_common::bytes::join_bytes(&[
                        zenon_chain::momentum::ACCOUNT_HEADER_BY_HASH_PREFIX,
                        send.hash.bytes(),
                    ]),
                    &header.serialize(),
                )
                .unwrap();
        }
    }

    impl KvRead for DynamicSendKv {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.base.lock().unwrap().get(key)
        }
        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            let items: Vec<_> = self
                .base
                .lock()
                .unwrap()
                .iter_prefix(prefix)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Box::new(items.into_iter().map(Ok)))
        }
    }

    struct TermsVmHarness {
        ctx: EmbeddedVmCtx<'static>,
        mom_kv: Arc<DynamicSendKv>,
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
            use zenon_abi::definition::{
                LastEpochUpdate, PillarInfo, ProducingPillar, NORMAL_PILLAR_TYPE,
            };
            use zenon_abi::GoString;

            let owner = terms_vm_address(1);
            let reward = terms_vm_address(2);
            let backer = terms_vm_address(3);
            let new_producer = terms_vm_address(4);

            let params = Arc::new(ProtocolParams::default());
            let ts = unix_secs_to_system_time(frontier_time);
            let frontier = NomMomentum {
                hash: Hash::from_hex(
                    "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
                )
                .unwrap(),
                height: params.update_min_num_momentums + 10,
                timestamp_unix: frontier_time as u64,
                timestamp: Some(ts),
                ..Default::default()
            };
            let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(frontier.clone()));

            let mut base_mom = MemKv::new();
            {
                let mut ms_init = MomentumStore::with_params(
                    Some(Arc::clone(&genesis)),
                    &mut base_mom,
                    Arc::clone(&params),
                );
                let raw_m = frontier.serialize().unwrap();
                ms_init.set_frontier(frontier.identifier(), &raw_m).unwrap();
            }
            let mom_kv = Arc::new(DynamicSendKv::new(base_mom));
            let mom_store = MomentumStore::with_params(
                Some(genesis),
                Arc::clone(&mom_kv) as Arc<dyn KvRead + Send + Sync>,
                Arc::clone(&params),
            );

            let mut ctx = EmbeddedVmCtx::new(
                PILLAR_CONTRACT,
                FlatOverlay::for_nom(StateView::Empty),
                mom_store,
                Arc::new(TermsSporkCache),
                Arc::new(TermsPillarReader { backer }),
                params,
            );

            {
                let mut storage = ctx.storage_mut();
                PillarInfo {
                    name: GoString::from(TERMS_VM_PILLAR),
                    block_producing_address: owner,
                    reward_withdraw_address: reward,
                    stake_address: owner,
                    amount: I512::from_uint(PILLAR_STAKE_AMOUNT.widen::<8>()),
                    registration_time: 0,
                    revoke_time: 0,
                    give_block_reward_percentage: 50,
                    give_delegate_reward_percentage: 50,
                    pillar_type: NORMAL_PILLAR_TYPE,
                }
                .save(&mut storage)
                .unwrap();
                ProducingPillar {
                    name: GoString::from(TERMS_VM_PILLAR),
                    producing: owner,
                }
                .save(&mut storage)
                .unwrap();
                LastEpochUpdate { last_epoch }.save(&mut storage).unwrap();
                for r in records {
                    r.save(&mut storage).unwrap();
                }
            }

            Self {
                ctx,
                mom_kv,
                owner,
                reward,
                backer,
                new_producer,
            }
        }

        fn receive(&mut self, data: Vec<u8>) -> (AccountBlock, Option<VmExecError>) {
            let mut send = AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address: self.owner,
                to_address: PILLAR_CONTRACT,
                amount: WireInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                height: 1,
                data,
                ..Default::default()
            };
            send.hash = send.compute_hash();
            self.mom_kv.insert_send_block(&send);
            Vm::new(&mut self.ctx, None)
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
                &self.ctx.storage(),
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
            let p = zenon_abi::definition::get_pillar_info(&self.ctx.storage(), TERMS_VM_PILLAR)
                .unwrap();
            assert_eq!(p.give_block_reward_percentage, 50);
            assert_eq!(p.give_delegate_reward_percentage, 50);
            assert_eq!(p.block_producing_address, self.owner);
            let err = zenon_abi::definition::get_producing_pillar_name(
                &self.ctx.storage(),
                self.new_producer,
            )
            .unwrap_err();
            assert!(matches!(
                err,
                zenon_abi::definition::DefinitionError::Vm(VmError::DataNonExistent)
            ));
        }

        fn expect_last_epoch(&self, want: i64) {
            let last = zenon_abi::definition::get_last_epoch_update(&self.ctx.storage()).unwrap();
            assert_eq!(last.last_epoch, want);
        }

        fn expect_history(&self, epoch: u64, give_block: u8, give_delegate: u8) {
            let hist =
                zenon_abi::definition::get_pillar_epoch_history_list(&self.ctx.storage(), epoch)
                    .unwrap();
            assert_eq!(hist.len(), 1);
            assert_eq!(hist[0].give_block_reward_percentage, give_block);
            assert_eq!(hist[0].give_delegate_reward_percentage, give_delegate);
        }

        fn deposit_of(&self, addr: Address) -> I512 {
            zenon_abi::definition::get_reward_deposit(&self.ctx.storage(), &addr)
                .unwrap()
                .znn
        }

        fn epoch_credit_of(&self, epoch: u64, addr: Address) -> I512 {
            zenon_abi::definition::get_reward_deposit_history(&self.ctx.storage(), epoch, &addr)
                .unwrap()
                .znn
        }
    }

    /// 1:1 port of Go `vm/pillar_epoch_terms_rollback_test.go` covering `UpdatePillar` terms
    /// creation, pruning, multi-epoch settlement reward attribution, and `FlatOverlay` checkpoint
    /// rollback symmetry.
    #[test]
    fn generate_embedded_receive_pillar_epoch_terms_and_overlay_rollback() {
        use zenon_abi::definition::{
            get_last_update, get_pillar_epoch_history_list, get_producing_pillar_name,
            PillarEpochTerms,
        };
        use zenon_abi::GoString;

        // 1. UpdatePillar creates terms & overlay reset restores exact pre-call state
        {
            let mut h = TermsVmHarness::new(10, 0, &[]);
            h.ctx.save();
            let (block, err) = h.update_pillar(80, 10);
            assert!(err.is_none());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_SUCCESS);
            h.expect_terms(&[[0, 50, 50], [11, 80, 10]]);
            assert_eq!(
                get_producing_pillar_name(&h.ctx.storage(), h.new_producer)
                    .unwrap()
                    .name,
                GoString::from(TERMS_VM_PILLAR)
            );

            // Reverting on a fresh checkpoint leaves pillar + terms untouched.
            let mut h_rb = TermsVmHarness::new(10, 0, &[]);
            h_rb.ctx.save();
            // Invalid percentage > 100 triggers deterministic Revert + rollback_embedded.
            let (block, err) = h_rb.update_pillar(101, 10);
            assert!(err.unwrap().is_revert());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h_rb.expect_terms(&[]);
            h_rb.expect_pillar_unchanged();
        }

        // 2. UpdatePillar prunes superseded epoch terms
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

            let mut h_rb = TermsVmHarness::new(10, 5, &records);
            let (block, err) = h_rb.update_pillar(101, 10);
            assert!(err.unwrap().is_revert());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h_rb.expect_terms(&[[0, 40, 40], [3, 50, 50]]);
            h_rb.expect_pillar_unchanged();
        }

        // 3. Multi-epoch settlement credits exact rewards and prunes settled terms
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

            let mut h = TermsVmHarness::new(frontier, 0, &records);
            let (block, err) = h.update();
            assert!(err.is_none());
            assert_eq!(bytes_to_uint64(&block.data), RESULT_SUCCESS);
            h.expect_last_epoch(2);
            h.expect_terms(&[[2, 50, 50]]);
            h.expect_history(1, 0, 100);
            h.expect_history(2, 50, 50);
            assert_eq!(h.epoch_credit_of(1, h.backer).to_dec_string(), "400000000");
            assert_eq!(h.epoch_credit_of(2, h.backer).to_dec_string(), "616666665");
            assert_eq!(h.deposit_of(h.backer).to_dec_string(), "1016666665");
            assert_eq!(h.deposit_of(h.reward).to_dec_string(), "1449999995");

            // Too-recent Update reverts cleanly with zero credits and unchanged terms.
            let mut h_early = TermsVmHarness::new(frontier, 0, &records);
            let recent_height = h_early.ctx.get_frontier_momentum().unwrap().unwrap().height;
            zenon_abi::definition::LastUpdateVariable {
                height: recent_height,
            }
            .save(&mut h_early.ctx.storage_mut())
            .unwrap();
            let (block, err) = h_early.update();
            assert!(err.unwrap().is_vm_error(VmError::UpdateTooRecent));
            assert_eq!(bytes_to_uint64(&block.data), RESULT_FAIL);
            h_early.expect_last_epoch(0);
            h_early.expect_terms(&[[0, 0, 100], [2, 50, 50]]);
            for epoch in [1u64, 2u64] {
                assert!(get_pillar_epoch_history_list(&h_early.ctx.storage(), epoch)
                    .unwrap()
                    .is_empty());
                assert_eq!(h_early.epoch_credit_of(epoch, h_early.backer), I512::ZERO);
                assert_eq!(h_early.epoch_credit_of(epoch, h_early.reward), I512::ZERO);
            }
            assert_eq!(h_early.deposit_of(h_early.backer), I512::ZERO);
            assert_eq!(h_early.deposit_of(h_early.reward), I512::ZERO);
            assert_eq!(
                get_last_update(&h_early.ctx.storage()).unwrap().height,
                recent_height
            );
        }
    }

    struct BridgeSporkCache;
    impl CacheReader for BridgeSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_chain_plasma(&self, _addr: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn get_stake_beneficial_amount(&self, _addr: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }
        fn is_spork_active(&self, _implemented: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(true)
        }
    }

    /// B1: Real `Vm::generate_embedded_receive` test proving Go's non-sentinel revert path
    /// (`SetNetwork` class `3` -> `UpdateWrapRequest` hitting `"network type not supported"`)
    /// returns `ExecError::RevertMsg` (`is_revert() == true`, NOT `VmRunPanic`), rolls back the
    /// overlay, and emits a status-2 `ContractReceive` block.
    #[test]
    fn generate_embedded_receive_bridge_unsupported_network_class_reverts_status2() {
        use zenon_abi::abi::AbiValue;
        use zenon_abi::definition::{
            encode_network_info, get_network_info_variable, get_wrap_token_request_by_id,
            BridgeInfoVariable, OrchestratorInfo, SecurityInfoVariable, TokenPair,
            WrapTokenRequest, ABI_BRIDGE, SET_NETWORK_METHOD_NAME, UPDATE_WRAP_REQUEST_METHOD_NAME,
        };
        use zenon_abi::GoString;
        use zenon_common::types::BRIDGE_CONTRACT;

        let admin = terms_vm_address(10);
        let user = terms_vm_address(11);
        let mut params = ProtocolParams::alphanet();
        params.initial_bridge_administrator = admin;
        let params = Arc::new(params);

        let frontier = NomMomentum {
            hash: Hash::new(b"bridge-b1-frontier"),
            height: 20,
            timestamp_unix: 1_700_000_000,
            timestamp: Some(unix_secs_to_system_time(1_700_000_000)),
            ..Default::default()
        };
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(frontier.clone()));

        let mut base_mom = MemKv::new();
        {
            let mut ms_init = MomentumStore::with_params(
                Some(Arc::clone(&genesis)),
                &mut base_mom,
                Arc::clone(&params),
            );
            let raw_m = frontier.serialize().unwrap();
            ms_init.set_frontier(frontier.identifier(), &raw_m).unwrap();
        }
        let mom_kv = Arc::new(DynamicSendKv::new(base_mom));
        let mom_store = MomentumStore::with_params(
            Some(genesis),
            Arc::clone(&mom_kv) as Arc<dyn KvRead + Send + Sync>,
            Arc::clone(&params),
        );

        let mut ctx = EmbeddedVmCtx::new(
            BRIDGE_CONTRACT,
            FlatOverlay::for_nom(StateView::Empty),
            mom_store,
            Arc::new(BridgeSporkCache),
            Arc::new(TermsPillarReader { backer: user }),
            params,
        );

        // Seed initialized Bridge (admin, guardians, orchestrator, TSS key).
        let guardians: Vec<Address> = (1u8..=5).map(terms_vm_address).collect();
        {
            let mut st = ctx.storage_mut();
            SecurityInfoVariable {
                guardians: guardians.clone(),
                guardians_votes: vec![Address::ZERO; guardians.len()],
                administrator_delay: 1,
                soft_delay: 1,
            }
            .save(&mut st)
            .unwrap();
            BridgeInfoVariable {
                administrator: admin,
                compressed_tss_ecdsa_pub_key: GoString::from(
                    "AsAQx1M3LVXCuozDOqO5b9adj/PItYgwZFG/xTDBiZzT",
                ),
                decompressed_tss_ecdsa_pub_key: GoString::from(
                    "BMAQx1M3LVXCuozDOqO5b9adj/PItYgwZFG/xTDBiZzT8w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0=",
                ),
                allow_key_gen: false,
                halted: false,
                unhalted_at: 0,
                unhalt_duration_in_momentums: 0,
                tss_nonce: 0,
                metadata: GoString::from("{}"),
            }
            .save(&mut st)
            .unwrap();
            OrchestratorInfo {
                window_size: 6,
                key_gen_threshold: 3,
                confirmations_to_finality: 15,
                estimated_momentum_time: 10,
                allow_key_gen_height: 0,
            }
            .save(&mut st)
            .unwrap();
        }

        // Step 1: Execute real `SetNetwork` with unsupported network class `3` via `Vm::generate_embedded_receive`.
        const UNSUPPORTED_CLASS: u32 = 3;
        const CHAIN_ID: u32 = 999;
        let contract_addr_str = "0x323b5d4c32345ced77393b3530b1eed0f346429d";
        let token_addr_str = "0x5fbdb2315678afecb367f032d93f642f64180aa3";
        let mut set_net_send = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: admin,
            to_address: BRIDGE_CONTRACT,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            height: 1,
            data: ABI_BRIDGE.pack_method_panic(
                SET_NETWORK_METHOD_NAME,
                &[
                    UNSUPPORTED_CLASS.into(),
                    CHAIN_ID.into(),
                    AbiValue::from(&GoString::from("CustomNet")),
                    AbiValue::from(&GoString::from(contract_addr_str)),
                    AbiValue::from(&GoString::from("{}")),
                ],
            ),
            ..Default::default()
        };
        set_net_send.hash = set_net_send.compute_hash();
        mom_kv.insert_send_block(&set_net_send);

        let (set_net_recv, set_net_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(set_net_send.hash)
            .expect("SetNetwork class 3 must succeed");
        assert!(set_net_err.is_none());
        assert_eq!(bytes_to_uint64(&set_net_recv.data), RESULT_SUCCESS);

        // Attach a token pair to the class-3 network and seed a WrapTokenRequest for it.
        let req_id = Hash::new(b"class-3-wrap-req");
        {
            let mut net =
                get_network_info_variable(&ctx.storage(), UNSUPPORTED_CLASS, CHAIN_ID).unwrap();
            net.token_pairs
                .get_or_insert_with(Vec::new)
                .push(TokenPair {
                    token_standard: ZNN_TOKEN_STANDARD,
                    token_address: GoString::from(token_addr_str),
                    bridgeable: true,
                    redeemable: true,
                    owned: false,
                    min_amount: I512::from_u64(1),
                    fee_percentage: 0,
                    redeem_delay: 0,
                    metadata: GoString::from("{}"),
                });
            let mut st = ctx.storage_mut();
            encode_network_info(&net).unwrap().save(&mut st).unwrap();
            WrapTokenRequest {
                network_class: UNSUPPORTED_CLASS,
                chain_id: CHAIN_ID,
                id: req_id,
                to_address: GoString::from(contract_addr_str),
                token_standard: ZNN_TOKEN_STANDARD,
                token_address: GoString::from(token_addr_str),
                amount: I512::from_u64(100),
                fee: I512::ZERO,
                signature: GoString::from(""),
                creation_momentum_height: 10,
            }
            .save(&mut st)
            .unwrap();
        }

        // Step 2: Execute real `UpdateWrapRequest` targeting the class-3 request through
        // `Vm::generate_embedded_receive` -> must revert with status-2 (`RevertMsg`), NOT `VmRunPanic`.
        let mut update_send = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: BRIDGE_CONTRACT,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            height: 1,
            data: ABI_BRIDGE.pack_method_panic(
                UPDATE_WRAP_REQUEST_METHOD_NAME,
                &[req_id.into(), AbiValue::from(&GoString::from("AAAA"))],
            ),
            ..Default::default()
        };
        update_send.hash = update_send.compute_hash();
        mom_kv.insert_send_block(&update_send);

        let (update_recv, update_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(update_send.hash)
            .expect(
                "unsupported network class must emit status-2 revert, not abort with VmRunPanic",
            );
        let err = update_err.expect("UpdateWrapRequest on class 3 must record method error");
        assert!(err.is_revert(), "expected RevertMsg, got {err:?}");
        assert!(!err.is_vm_run_panic(), "must NOT be VmRunPanic");
        assert!(!err.is_fatal_store(), "must NOT be FatalStore");
        assert_eq!(err.to_string(), "network type not supported");
        assert_eq!(bytes_to_uint64(&update_recv.data), RESULT_FAIL);
        assert!(update_recv.descendant_blocks.is_empty());

        // Request signature remains untouched in storage.
        let stored = get_wrap_token_request_by_id(&ctx.storage(), req_id).unwrap();
        assert!(stored.signature.is_empty());
    }

    /// B2: Real `Vm::generate_embedded_receive` test proving `rollback_embedded` calls
    /// `self.context.reset()` to undo partial contract storage writes when a deterministic
    /// `Revert` occurs AFTER storage mutation (Bridge `Redeem` writes `request.redeemed = 1`,
    /// then fails with `VmError::InsufficientBalance`). Removing `self.context.reset()` MUST fail
    /// this test.
    #[test]
    fn generate_embedded_receive_post_write_revert_resets_overlay() {
        use zenon_abi::definition::{
            encode_network_info, get_unwrap_token_request_by_tx_hash_and_log, BridgeInfoVariable,
            NetworkInfo, OrchestratorInfo, SecurityInfoVariable, TokenPair, UnwrapTokenRequest,
            ABI_BRIDGE, EVM_CLASS, REDEEM_UNWRAP_METHOD_NAME,
        };
        use zenon_abi::GoString;
        use zenon_common::types::BRIDGE_CONTRACT;

        let admin = terms_vm_address(20);
        let user = terms_vm_address(21);
        let mut params = ProtocolParams::alphanet();
        params.initial_bridge_administrator = admin;
        let params = Arc::new(params);

        let frontier = NomMomentum {
            hash: Hash::new(b"bridge-b2-frontier"),
            height: 50,
            timestamp_unix: 1_700_000_000,
            timestamp: Some(unix_secs_to_system_time(1_700_000_000)),
            ..Default::default()
        };
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(frontier.clone()));

        let mut base_mom = MemKv::new();
        {
            let mut ms_init = MomentumStore::with_params(
                Some(Arc::clone(&genesis)),
                &mut base_mom,
                Arc::clone(&params),
            );
            let raw_m = frontier.serialize().unwrap();
            ms_init.set_frontier(frontier.identifier(), &raw_m).unwrap();
        }
        let mom_kv = Arc::new(DynamicSendKv::new(base_mom));
        let mom_store = MomentumStore::with_params(
            Some(genesis),
            Arc::clone(&mom_kv) as Arc<dyn KvRead + Send + Sync>,
            Arc::clone(&params),
        );

        let mut ctx = EmbeddedVmCtx::new(
            BRIDGE_CONTRACT,
            FlatOverlay::for_nom(StateView::Empty),
            mom_store,
            Arc::new(BridgeSporkCache),
            Arc::new(TermsPillarReader { backer: user }),
            params,
        );

        let tx_hash = Hash::new(b"unwrap-post-write-revert");
        let log_index: u32 = 7;
        let guardians: Vec<Address> = (1u8..=5).map(terms_vm_address).collect();
        {
            let mut st = ctx.storage_mut();
            SecurityInfoVariable {
                guardians: guardians.clone(),
                guardians_votes: vec![Address::ZERO; guardians.len()],
                administrator_delay: 1,
                soft_delay: 1,
            }
            .save(&mut st)
            .unwrap();
            BridgeInfoVariable {
                administrator: admin,
                compressed_tss_ecdsa_pub_key: GoString::from(
                    "AsAQx1M3LVXCuozDOqO5b9adj/PItYgwZFG/xTDBiZzT",
                ),
                decompressed_tss_ecdsa_pub_key: GoString::from(
                    "BMAQx1M3LVXCuozDOqO5b9adj/PItYgwZFG/xTDBiZzT8w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0M3w0=",
                ),
                allow_key_gen: false,
                halted: false,
                unhalted_at: 0,
                unhalt_duration_in_momentums: 0,
                tss_nonce: 0,
                metadata: GoString::from("{}"),
            }
            .save(&mut st)
            .unwrap();
            OrchestratorInfo {
                window_size: 6,
                key_gen_threshold: 3,
                confirmations_to_finality: 15,
                estimated_momentum_time: 10,
                allow_key_gen_height: 0,
            }
            .save(&mut st)
            .unwrap();
            let net = NetworkInfo {
                network_class: EVM_CLASS,
                id: 1,
                name: GoString::from("Ethereum"),
                contract_address: GoString::from("0x323b5d4c32345ced77393b3530b1eed0f346429d"),
                metadata: GoString::from("{}"),
                token_pairs: Some(vec![TokenPair {
                    token_standard: ZNN_TOKEN_STANDARD,
                    token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
                    bridgeable: true,
                    redeemable: true,
                    owned: false, // non-owned -> checks Bridge contract balance AFTER saving `redeemed = 1`
                    min_amount: I512::from_u64(1),
                    fee_percentage: 0,
                    redeem_delay: 0,
                    metadata: GoString::from("{}"),
                }]),
            };
            encode_network_info(&net).unwrap().save(&mut st).unwrap();
            UnwrapTokenRequest {
                registration_momentum_height: 10,
                network_class: EVM_CLASS,
                chain_id: 1,
                transaction_hash: tx_hash,
                log_index,
                to_address: user,
                token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
                token_standard: ZNN_TOKEN_STANDARD,
                amount: I512::from_u64(1_000),
                signature: GoString::from("AAAA"),
                redeemed: 0,
                revoked: 0,
            }
            .save(&mut st)
            .unwrap();
        }
        // Bridge contract has 0 ZNN balance, so `Redeem` writes `request.redeemed = 1` and then
        // deterministically reverts with `VmError::InsufficientBalance`.
        let mut redeem_send = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: BRIDGE_CONTRACT,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            height: 1,
            data: ABI_BRIDGE.pack_method_panic(
                REDEEM_UNWRAP_METHOD_NAME,
                &[tx_hash.into(), log_index.into()],
            ),
            ..Default::default()
        };
        redeem_send.hash = redeem_send.compute_hash();
        mom_kv.insert_send_block(&redeem_send);

        let (redeem_recv, redeem_err) = Vm::new(&mut ctx, None)
            .generate_embedded_receive(redeem_send.hash)
            .expect("Redeem InsufficientBalance must revert with status-2");
        let err = redeem_err.expect("Redeem must fail with InsufficientBalance");
        assert!(err.is_vm_error(VmError::InsufficientBalance));
        assert_eq!(bytes_to_uint64(&redeem_recv.data), RESULT_FAIL);
        assert!(redeem_recv.descendant_blocks.is_empty());

        // Crucially, `rollback_embedded` MUST have rolled back `request.redeemed = 1` back to `0`!
        let stored =
            get_unwrap_token_request_by_tx_hash_and_log(&ctx.storage(), tx_hash, log_index)
                .expect("UnwrapTokenRequest must still exist after rollback");
        assert_eq!(
            stored.redeemed, 0,
            "rollback_embedded must reset overlay writes made before Revert"
        );
    }
}
