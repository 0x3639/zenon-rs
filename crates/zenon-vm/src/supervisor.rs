//! VM Supervisor orchestrating verification, execution, signing, and panic recovery
//! (`vm/supervisor.go`).
//!
//! 1:1 port of Go `vm/supervisor.go`, preserving:
//! - Panic recovery converting internal VM/store panics to [`VmError::VmRunPanic`].
//! - PR #339 `preHash` re-verification when `ValidateSendBlock` canonically re-packs `block.Data`.
//! - Embedded auto-receive generation with `EmbeddedRefundSpork` recovery height.
//! - Genesis momentum generation even when `chain` and `consensus` are `None` (used by
//!   `zenon-genesis`).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::constants::VmError;
use zenon_chain::{AccountPool, Chain};
use zenon_common::db::{patch_hash, Patch};
use zenon_common::errors::log_panic_payload;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_consensus::Consensus;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum as NomMomentum,
    MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE,
};

use crate::error::{VmExecError, VmResult};
use crate::plasma::{canonical_base_plasma_with_params, get_base_plasma_for_account_block};
use crate::verifier::{
    self, canonical_cache_stores, embedded_refund_recovery_height_with_spork,
    CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use crate::vm::{MomentumVm, Vm};
use crate::vm_context::{self, AccountVmContext, AccountVmContextImpl, MomentumVmContext};

/// Callback invoked by [`Supervisor`] to sign a block or momentum hash (`vm.SignFunc`).
///
/// Returns `(signature, signer_address, public_key)`.
pub type SignFunc = dyn Fn(&[u8]) -> VmResult<(Vec<u8>, Address, Vec<u8>)>;

/// Result of [`Supervisor::generate_auto_receive`] (`vm.ContractExecution`).
#[derive(Debug)]
pub struct ContractExecution {
    pub transaction: AccountBlockTransaction,
    pub returned_error: Option<VmExecError>,
}

/// Entry point of `zenon-vm`: pairs `Chain`, `Consensus`, `Verifier`, and `ProtocolParams` to turn
/// raw account blocks and momentums into verified transactions (`vm.Supervisor`).
pub struct Supervisor {
    chain: Option<Arc<dyn Chain>>,
    consensus: Option<Arc<dyn Consensus>>,
    verifier: Option<Arc<dyn Verifier>>,
    params: Arc<ProtocolParams>,
}

/// Constructs a [`Supervisor`] with default Alphanet [`ProtocolParams`] (`vm.NewSupervisor`).
pub fn new_supervisor(
    chain: Option<Arc<dyn Chain>>,
    consensus: Option<Arc<dyn Consensus>>,
) -> Supervisor {
    new_supervisor_with_params(chain, consensus, Arc::new(ProtocolParams::default()))
}

/// Constructs a [`Supervisor`] with explicit per-instance [`ProtocolParams`].
pub fn new_supervisor_with_params(
    chain: Option<Arc<dyn Chain>>,
    consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
) -> Supervisor {
    let verifier: Option<Arc<dyn Verifier>> = chain.as_ref().map(|c| {
        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma)).map_err(
                |err| match err {
                    VmExecError::Verifier(v) => v,
                    other => VerifierError::Other(other.to_string()),
                },
            )
        });
        Arc::new(verifier::new_verifier_with_params(
            Arc::clone(c),
            consensus.clone(),
            canonical_fn,
            Arc::clone(&params),
        )) as Arc<dyn Verifier>
    });

    Supervisor {
        chain,
        consensus,
        verifier,
        params,
    }
}

impl Supervisor {
    /// Returns this supervisor's per-instance [`ProtocolParams`].
    #[inline]
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    fn chain_ref(&self) -> &Arc<dyn Chain> {
        self.chain.as_ref().expect("supervisor has no chain")
    }

    fn verifier_ref(&self) -> &Arc<dyn Verifier> {
        self.verifier.as_ref().expect("supervisor has no verifier")
    }

    fn new_block_context(&self, block: &AccountBlock) -> AccountVmContextImpl {
        if is_embedded_address(block.address) {
            self.new_embedded_block_context(block)
        } else {
            self.new_user_block_context(block)
        }
    }

    fn new_user_block_context(&self, block: &AccountBlock) -> AccountVmContextImpl {
        let chain = self.chain_ref();
        let account_store = chain
            .get_account_store(block.address, block.previous())
            .unwrap_or_else(|| {
                panic!(
                    "can't find accountStore for {} {:?}",
                    block.address,
                    block.previous()
                )
            });
        let cache_store = chain
            .get_cache_store(block.momentum_acknowledged)
            .unwrap_or_else(|| {
                panic!(
                    "can't find cacheStore for {:?}",
                    block.momentum_acknowledged
                )
            });
        vm_context::new_account_context_with_params(
            None,
            Some(account_store),
            Some(cache_store),
            None,
            Arc::clone(&self.params),
        )
    }

    fn new_embedded_block_context(&self, block: &AccountBlock) -> AccountVmContextImpl {
        let chain = self.chain_ref();
        let momentum_store = chain
            .get_momentum_store(block.momentum_acknowledged)
            .unwrap_or_else(|| {
                panic!(
                    "can't find momentumStore for {:?}",
                    block.momentum_acknowledged
                )
            });
        let account_store = chain
            .get_account_store(block.address, block.previous())
            .unwrap_or_else(|| {
                panic!(
                    "can't find accountStore for {} {:?}",
                    block.address,
                    block.previous()
                )
            });
        let cache_store = chain
            .get_cache_store(block.momentum_acknowledged)
            .unwrap_or_else(|| {
                panic!(
                    "can't find cacheStore for {:?}",
                    block.momentum_acknowledged
                )
            });
        let consensus = self
            .consensus
            .as_ref()
            .expect("supervisor has no consensus");
        let pillar_reader =
            consensus.fixed_pillar_reader_for_store(Some(momentum_store.snapshot()));

        vm_context::new_account_context_with_params(
            Some(momentum_store),
            Some(account_store),
            Some(cache_store),
            Some(pillar_reader),
            Arc::clone(&self.params),
        )
    }

    fn new_momentum_context(&self, momentum: &NomMomentum) -> vm_context::MomentumVmContextImpl {
        let store = self
            .chain_ref()
            .get_momentum_store(momentum.previous())
            .unwrap_or_else(|| panic!("can't find momentumStore for {:?}", momentum.previous()));
        vm_context::new_momentum_vm_context_with_params(store, Arc::clone(&self.params))
    }

    /// Applies an account block that is part of the momentum at `momentum_height`
    /// (`Supervisor.ApplyBlockInMomentum`).
    pub fn apply_block_in_momentum(
        &self,
        block: &mut AccountBlock,
        momentum_height: u64,
    ) -> VmResult<AccountBlockTransaction> {
        let (tx, _) = self.apply_block_in_momentum_status(block, momentum_height)?;
        Ok(tx)
    }

    /// Applies an account block in momentum context and reports whether a matching
    /// `ContractReceive` came from a contract method that returned an error
    /// (`Supervisor.ApplyBlockInMomentumStatus`).
    pub fn apply_block_in_momentum_status(
        &self,
        block: &mut AccountBlock,
        momentum_height: u64,
    ) -> VmResult<(AccountBlockTransaction, bool)> {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VmExecError::Other(
                "can't apply BlockTypeContractSend".into(),
            ));
        }
        let v = Arc::clone(self.verifier_ref());
        let v_tx = Arc::clone(&v);
        self.apply_block_with_status(
            block,
            None,
            move |b| v.account_block_in_momentum(b),
            move |tx| v_tx.account_block_transaction_in_momentum(tx, momentum_height),
        )
    }

    /// Runs momentum-context account-block and transaction verification without opening a
    /// historical momentum store or executing the VM (`Supervisor.VerifyBlockInMomentum`).
    pub fn verify_block_in_momentum(
        &self,
        block: &AccountBlock,
        momentum_height: u64,
    ) -> VmResult<()> {
        let header = block.header();
        let result = catch_unwind(AssertUnwindSafe(|| {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                return Err(VmExecError::Other(
                    "can't apply BlockTypeContractSend".into(),
                ));
            }
            let verifier = self.verifier_ref();
            verifier.account_block_in_momentum(block)?;
            let tx = AccountBlockTransaction {
                block: block.clone(),
                changes: None,
            };
            verifier.account_block_transaction_in_momentum(&tx, momentum_height)?;
            Ok(())
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    block = ?header,
                    "vm panic when verifying block"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    /// Verifies and executes an externally supplied account block (`Supervisor.ApplyBlock`).
    pub fn apply_block(&self, block: &mut AccountBlock) -> VmResult<AccountBlockTransaction> {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VmExecError::Other(
                "can't apply BlockTypeContractSend".into(),
            ));
        }
        self.apply_block_internal(block, None)
    }

    /// Verifies and executes a momentum received from the network (`Supervisor.ApplyMomentum`).
    pub fn apply_momentum(&self, detailed: &DetailedMomentum) -> VmResult<MomentumTransaction> {
        let id = detailed.momentum.identifier();
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.verifier_ref().momentum(detailed)?;
            let mut context = self.new_momentum_context(&detailed.momentum);
            let mut vm = MomentumVm::new(&mut context);
            vm.apply_momentum(&**self.chain_ref(), &detailed.momentum)?;
            let mut m_copy = detailed.momentum.clone();
            self.pack_momentum(&context, &mut m_copy, None, false)
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    identifier = ?id,
                    "vm panic when applying momentum"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    /// Completes a partially filled account-block template, executes it, sets `ChangesHash`, and
    /// signs it via `sign_func` (`Supervisor.GenerateFromTemplate`).
    pub fn generate_from_template(
        &self,
        template: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<AccountBlockTransaction> {
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.set_all(template)?;
            let context = self.new_block_context(template);
            self.set_block_plasma(&context, template)?;
            self.apply_block_internal(template, sign_func)
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    "vm panic when generating from template"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    /// Auto-generates the `ContractReceive` transaction for a confirmed send addressed to an
    /// embedded contract (`Supervisor.GenerateAutoReceive`).
    pub fn generate_auto_receive(&self, send_block: &AccountBlock) -> VmResult<ContractExecution> {
        let send_header = send_block.header();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut template = AccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                address: send_block.to_address,
                from_block_hash: send_block.hash,
                ..Default::default()
            };
            self.set_all(&mut template)?;
            self.verifier_ref().account_block(&template)?;
            let mut context = self.new_block_context(&template);
            self.set_block_plasma(&context, &mut template)?;
            let frontier_store = self.chain_ref().get_frontier_momentum_store();
            let (mut block, method_err) = Vm::new(&mut context, frontier_store)
                .generate_embedded_receive(template.from_block_hash)?;
            self.verifier_ref().account_block(&block)?;
            let transaction = self.pack_block(&context, &mut block, None)?;
            Ok(ContractExecution {
                transaction,
                returned_error: method_err,
            })
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    send_block = ?send_header,
                    "vm panic when generating autoreceive block"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    /// Executes a pillar momentum template, computes `ChangesHash` and `Hash`, signs via
    /// `sign_func`, and verifies the resulting transaction (`Supervisor.GenerateMomentum`).
    pub fn generate_momentum(
        &self,
        detailed: &mut DetailedMomentum,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<MomentumTransaction> {
        let id = detailed.momentum.identifier();
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.verifier_ref().momentum(detailed)?;
            let mut context = self.new_momentum_context(&detailed.momentum);
            let mut vm = MomentumVm::new(&mut context);
            vm.apply_momentum(&**self.chain_ref(), &detailed.momentum)?;
            self.pack_momentum(&context, &mut detailed.momentum, sign_func, false)
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    identifier = ?id,
                    "vm panic when applying momentum"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    /// Builds the height-1 genesis momentum from `template` and `pool` without invoking the
    /// momentum or transaction verifiers (`Supervisor.GenerateGenesisMomentum`).
    pub fn generate_genesis_momentum(
        &self,
        template: &mut NomMomentum,
        pool: &dyn AccountPool,
    ) -> VmResult<MomentumTransaction> {
        self.generate_genesis_momentum_with_patches(template, |addr, id| pool.get_patch(addr, id))
    }

    /// Variant of [`Self::generate_genesis_momentum`] resolving each genesis account block's state
    /// patch via `patch_lookup`.
    ///
    /// Allows `zenon-genesis` to build the genesis momentum from standalone `MemDbManager` patches
    /// without constructing a full `Chain` or acquiring an `InsertGuard`.
    pub fn generate_genesis_momentum_with_patches<F>(
        &self,
        template: &mut NomMomentum,
        patch_lookup: F,
    ) -> VmResult<MomentumTransaction>
    where
        F: FnMut(Address, HashHeight) -> Option<Patch>,
    {
        let id = template.identifier();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut context =
                vm_context::new_genesis_momentum_vm_context_with_params(Arc::clone(&self.params));
            let mut vm = MomentumVm::new(&mut context);
            vm.apply_momentum_with_patches(patch_lookup, template)?;
            self.pack_momentum(&context, template, None, true)
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(
                    target: targets::SUPERVISOR,
                    identifier = ?id,
                    "vm panic when applying momentum"
                );
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    fn apply_block_internal(
        &self,
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<AccountBlockTransaction> {
        let v = Arc::clone(self.verifier_ref());
        let v_tx = Arc::clone(&v);
        let (tx, _) = self.apply_block_with_status(
            block,
            sign_func,
            move |b| v.account_block(b),
            move |tx| v_tx.account_block_transaction(tx),
        )?;
        Ok(tx)
    }

    fn apply_block_with_status<FB, FT>(
        &self,
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
        verify_block: FB,
        verify_tx: FT,
    ) -> VmResult<(AccountBlockTransaction, bool)>
    where
        FB: Fn(&AccountBlock) -> Result<(), VerifierError>,
        FT: Fn(&AccountBlockTransaction) -> Result<(), VerifierError>,
    {
        let result = catch_unwind(AssertUnwindSafe(|| {
            verify_block(block)?;

            // PR #339: For externally supplied blocks (`sign_func.is_none()`), run transaction
            // verification upfront and record `pre_hash` before VM execution. If VM execution
            // mutates any hash-covered field (e.g. ValidateSendBlock canonically re-packing
            // non-canonical padding in `block.data`), re-run `verify_tx` in `pack_block_with`,
            // rejecting with `VerifierError::AbHashInvalid`.
            let mut run_pack_verify = true;
            let mut pre_hash = Hash::ZERO;
            if sign_func.is_none() {
                let probe = AccountBlockTransaction {
                    block: block.clone(),
                    changes: None,
                };
                verify_tx(&probe)?;
                pre_hash = block.compute_hash();
                run_pack_verify = false;
            }

            let mut context = self.new_block_context(block);
            let frontier_store = self.chain_ref().get_frontier_momentum_store();
            let method_failed = Vm::new(&mut context, frontier_store).apply_block_outcome(block)?;

            if sign_func.is_none() && block.compute_hash() != pre_hash {
                run_pack_verify = true;
            }

            let tx = self.pack_block_with(
                &context,
                block,
                sign_func,
                if run_pack_verify {
                    Some(&verify_tx)
                } else {
                    None
                },
            )?;
            Ok((tx, method_failed))
        }));
        match result {
            Ok(res) => res,
            Err(payload) => {
                log_panic_payload(&*payload);
                tracing::error!(target: targets::SUPERVISOR, "vm panic when applying block");
                Err(VmExecError::Vm(VmError::VmRunPanic))
            }
        }
    }

    fn set_all(&self, template: &mut AccountBlock) -> VmResult<()> {
        self.set_block_momentum(template)?;
        self.set_block_hh(template)?;
        self.set_block_fields(template);
        Ok(())
    }

    fn pack_block(
        &self,
        context: &dyn AccountVmContext,
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<AccountBlockTransaction> {
        let v = Arc::clone(self.verifier_ref());
        let verify = move |tx: &AccountBlockTransaction| v.account_block_transaction(tx);
        self.pack_block_with(context, block, sign_func, Some(&verify))
    }

    fn pack_block_with<FT>(
        &self,
        context: &dyn AccountVmContext,
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
        verify: Option<&FT>,
    ) -> VmResult<AccountBlockTransaction>
    where
        FT: Fn(&AccountBlockTransaction) -> Result<(), VerifierError>,
    {
        let changes = context.changes()?;

        if let Some(sign_fn) = sign_func {
            block.changes_hash = patch_hash(&changes);
            block.hash = block.compute_hash();
            let (signature, _addr, public_key) = sign_fn(block.hash.bytes())?;
            block.signature = signature;
            block.public_key = public_key;
        }

        let transaction = AccountBlockTransaction::new(block.clone(), changes);
        if let Some(verify_fn) = verify {
            verify_fn(&transaction)?;
        }
        Ok(transaction)
    }

    fn pack_momentum(
        &self,
        context: &dyn MomentumVmContext,
        momentum: &mut NomMomentum,
        sign_func: Option<&SignFunc>,
        is_genesis: bool,
    ) -> VmResult<MomentumTransaction> {
        let changes = context.changes()?;

        if sign_func.is_some() || is_genesis {
            momentum.changes_hash = patch_hash(&changes);
            momentum.hash = momentum.compute_hash();
        }
        if let Some(sign_fn) = sign_func {
            let (signature, _addr, public_key) = sign_fn(momentum.hash.bytes())?;
            momentum.signature = signature;
            momentum.public_key = public_key;
        }

        let transaction = MomentumTransaction::new(momentum.clone(), changes);
        if !is_genesis {
            self.verifier_ref().momentum_transaction(&transaction)?;
        }
        Ok(transaction)
    }

    fn set_block_plasma(
        &self,
        context: &dyn AccountVmContext,
        block: &mut AccountBlock,
    ) -> VmResult<()> {
        if block.difficulty == 0 && block.fused_plasma == 0 {
            let base = get_base_plasma_for_account_block(context, block)?;
            block.fused_plasma = base;
        }
        Ok(())
    }

    fn set_block_fields(&self, block: &mut AccountBlock) {
        block.chain_identifier = self.chain_ref().chain_identifier();
        if block.version == 0 {
            block.version = 1;
        }
        if matches!(
            block.block_type,
            BLOCK_TYPE_USER_RECEIVE | BLOCK_TYPE_CONTRACT_RECEIVE
        ) {
            block.amount = BigInt::ZERO;
            block.token_standard = ZenonTokenStandard::ZERO;
        }
    }

    fn set_block_hh(&self, block: &mut AccountBlock) -> VmResult<()> {
        if block.previous_hash.is_zero() && block.height == 0 {
            let store = self.chain_ref().get_frontier_account_store(block.address);
            let frontier = store.identifier();
            block.previous_hash = frontier.hash;
            block.height = frontier.height + 1;
        }
        Ok(())
    }

    fn set_block_momentum(&self, block: &mut AccountBlock) -> VmResult<()> {
        let store = self
            .chain_ref()
            .get_frontier_momentum_store()
            .ok_or_else(|| VmExecError::Other("frontier momentum store missing".into()))?;
        let frontier_momentum = store
            .get_frontier_momentum()?
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

        if block.momentum_acknowledged.is_zero() {
            if is_embedded_address(block.address) {
                let mut confirmation =
                    store.get_block_confirmation_height(block.from_block_hash)?;
                if confirmation == 0 {
                    return Err(VmExecError::Other(
                        "can't find block that confirms contract-receive".into(),
                    ));
                }
                let Some(send_block) = store.get_account_block_by_hash(block.from_block_hash)?
                else {
                    return Err(VmExecError::Other(
                        "can't find send-block of contract-receive".into(),
                    ));
                };
                if let Some(recovery) = embedded_refund_recovery_height_with_spork(
                    frontier_momentum.height,
                    canonical_cache_stores(Arc::clone(self.chain_ref()), Arc::clone(&store)),
                    &send_block,
                    confirmation,
                    &self.params.spork_ids.embedded_refund,
                )? {
                    confirmation = recovery;
                }
                let momentum = store.get_momentum_by_height(confirmation)?.ok_or_else(|| {
                    VmExecError::Other(format!("no momentum at height {confirmation}"))
                })?;
                block.momentum_acknowledged = momentum.identifier();
            } else {
                block.momentum_acknowledged = frontier_momentum.identifier();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::SystemTime;

    use num_bigint::BigInt;
    use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
    use zenon_chain::account::new_account_store;
    use zenon_chain::account_pool::UncommittedSnapshot;
    use zenon_chain::momentum::new_store;
    use zenon_chain::momentum_pool::RemovedMomentum;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum};
    use zenon_chain::{
        AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
        MomentumEventManager, MomentumPool,
    };
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
        ZenonTokenStandard, PILLAR_CONTRACT,
    };
    use zenon_consensus::{new_consensus, Consensus};
    use zenon_nom::{
        AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum as NomMomentum,
        MomentumTransaction, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
    };

    use super::*;

    struct StubFrontierMomentum {
        frontier: NomMomentum,
    }

    impl Genesis for StubFrontierMomentum {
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

    impl Momentum for StubFrontierMomentum {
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
            Ok(None)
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

    struct NoSporkCache;

    impl Cache for NoSporkCache {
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

    struct StubChain {
        genesis: NomMomentum,
        momentum_store: Option<Arc<dyn Momentum>>,
        account_store: Option<Arc<dyn Account>>,
        cache_store: Option<Arc<dyn Cache>>,
        get_momentum_store_calls: AtomicUsize,
    }

    impl Genesis for StubChain {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.genesis.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.genesis.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl AccountPool for StubChain {
        fn add_account_block_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: AccountBlockTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn force_add_account_block_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: AccountBlockTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_patch(&self, _: Address, _: HashHeight) -> Option<Patch> {
            None
        }
        fn get_account_store(&self, _: Address, _: HashHeight) -> Option<Arc<dyn Account>> {
            self.account_store.clone()
        }
        fn get_frontier_account_store(&self, _: Address) -> Arc<dyn Account> {
            self.account_store.clone().unwrap()
        }
        fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn get_uncommitted_account_blocks_by_address(&self, _: Address) -> Vec<AccountBlock> {
            Vec::new()
        }
        fn snapshot_uncommitted(&self, _: &InsertGuard<'_>, _: &[Address]) -> UncommittedSnapshot {
            unreachable!()
        }
        fn restore_uncommitted(
            &self,
            _: &InsertGuard<'_>,
            _: Option<UncommittedSnapshot>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    impl MomentumPool for StubChain {
        fn capture_branch_above(
            &self,
            _: &InsertGuard<'_>,
            _: HashHeight,
        ) -> Result<Vec<RemovedMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn add_momentum_transaction(
            &self,
            _: &InsertGuard<'_>,
            _: MomentumTransaction,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn rollback_to(&self, _: &InsertGuard<'_>, _: HashHeight) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn Momentum>> {
            self.momentum_store.clone()
        }
        fn get_momentum_store(&self, _: HashHeight) -> Option<Arc<dyn Momentum>> {
            self.get_momentum_store_calls.fetch_add(1, Ordering::SeqCst);
            self.momentum_store.clone()
        }
    }

    impl MomentumEventManager for StubChain {
        fn register(&self, _: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _: &Arc<dyn MomentumEventListener>) {}
    }

    impl ChainCache for StubChain {
        fn update_cache(
            &self,
            _: &InsertGuard<'_>,
            _: &DetailedMomentum,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
        fn rollback_cache_to(&self, _: &InsertGuard<'_>, _: HashHeight) -> Result<(), ChainError> {
            Ok(())
        }
        fn get_cache_store(&self, _: HashHeight) -> Option<Arc<dyn Cache>> {
            self.cache_store.clone()
        }
        fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
            self.cache_store.clone()
        }
    }

    impl Chain for StubChain {
        fn init(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn start(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), ChainError> {
            Ok(())
        }
        fn acquire_insert(&self, _: &str) -> InsertGuard<'_> {
            unreachable!()
        }
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestGenerateFromTemplate_NilAccountStoreRecover`.
    #[test]
    fn generate_from_template_nil_account_store_recovers() {
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            ..Default::default()
        };
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            genesis: frontier.clone(),
            momentum_store: Some(Arc::new(StubFrontierMomentum {
                frontier: frontier.clone(),
            })),
            account_store: None,
            cache_store: None,
            get_momentum_store_calls: AtomicUsize::new(0),
        });
        let s = new_supervisor(Some(chain), None);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap(),
            to_address: PILLAR_CONTRACT,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: Hash::from_hex(
                "02aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb901",
            )
            .unwrap(),
            height: 2,
            ..Default::default()
        };

        let err = s.generate_from_template(&mut template, None).unwrap_err();
        assert!(err.is_vm_error(VmError::VmRunPanic));
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestGenerateFromTemplate_NilCacheStoreRecover`.
    #[test]
    fn generate_from_template_nil_cache_store_recovers() {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            ..Default::default()
        };
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            genesis: frontier.clone(),
            momentum_store: Some(Arc::new(StubFrontierMomentum {
                frontier: frontier.clone(),
            })),
            account_store: Some(new_account_store(user_addr, new_mem_db())),
            cache_store: None,
            get_momentum_store_calls: AtomicUsize::new(0),
        });
        let s = new_supervisor(Some(chain), None);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PILLAR_CONTRACT,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: Hash::from_hex(
                "02aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb901",
            )
            .unwrap(),
            height: 2,
            ..Default::default()
        };

        let err = s.generate_from_template(&mut template, None).unwrap_err();
        assert!(err.is_vm_error(VmError::VmRunPanic));
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestNewEmbeddedBlockContext_ReusesMomentumStoreForPillarReader`.
    #[test]
    fn new_embedded_block_context_reuses_momentum_store_for_pillar_reader() {
        let ts_unix = 1_637_755_200u64;
        let genesis = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            timestamp_unix: ts_unix,
            timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
            ..Default::default()
        };
        let mem_store = new_store(
            Some(Arc::new(StubFrontierMomentum {
                frontier: genesis.clone(),
            })),
            new_mem_db(),
        );
        let stub = Arc::new(StubChain {
            genesis: genesis.clone(),
            momentum_store: Some(mem_store),
            account_store: Some(new_account_store(PILLAR_CONTRACT, new_mem_db())),
            cache_store: Some(Arc::new(NoSporkCache)),
            get_momentum_store_calls: AtomicUsize::new(0),
        });
        let chain: Arc<dyn Chain> = stub.clone();
        let cs: Arc<dyn Consensus> = new_consensus(new_mem_db(), Arc::clone(&chain), true);
        let s = new_supervisor(Some(chain), Some(cs));

        let block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            momentum_acknowledged: genesis.identifier(),
            height: 1,
            ..Default::default()
        };
        let _ctx = s.new_embedded_block_context(&block);
        assert_eq!(stub.get_momentum_store_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn contract_send_rejected_by_apply_and_verify() {
        let s = new_supervisor(None, None);
        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            ..Default::default()
        };
        assert!(s.apply_block(&mut block).is_err());
        assert!(s.apply_block_in_momentum(&mut block, 1).is_err());
        assert!(s.verify_block_in_momentum(&block, 1).is_err());
    }

    // === 1:1 port of Go `vm/supervisor_test.go::TestApplyBlock_VerifiesTransactionOnce`
    //     and `TestApplyBlock_RejectsRePackedEmbeddedData` ===

    struct CountingTxVerifier {
        block_calls: AtomicUsize,
        block_in_momentum_calls: AtomicUsize,
        tx_calls: AtomicUsize,
        tx_in_momentum_calls: AtomicUsize,
        last_total_plasma: parking_lot::Mutex<u64>,
        last_has_changes: parking_lot::Mutex<bool>,
    }

    impl CountingTxVerifier {
        fn new() -> Self {
            Self {
                block_calls: AtomicUsize::new(0),
                block_in_momentum_calls: AtomicUsize::new(0),
                tx_calls: AtomicUsize::new(0),
                tx_in_momentum_calls: AtomicUsize::new(0),
                last_total_plasma: parking_lot::Mutex::new(0),
                last_has_changes: parking_lot::Mutex::new(false),
            }
        }
    }

    impl crate::verifier::AccountBlockVerifier for CountingTxVerifier {
        fn account_block(&self, _: &AccountBlock) -> Result<(), VerifierError> {
            self.block_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn account_block_in_momentum(&self, _: &AccountBlock) -> Result<(), VerifierError> {
            self.block_in_momentum_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn account_block_transaction(
            &self,
            tx: &AccountBlockTransaction,
        ) -> Result<(), VerifierError> {
            self.tx_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_total_plasma.lock() = tx.block.total_plasma;
            *self.last_has_changes.lock() = tx.changes.is_some();
            Ok(())
        }
        fn account_block_transaction_in_momentum(
            &self,
            tx: &AccountBlockTransaction,
            _: u64,
        ) -> Result<(), VerifierError> {
            self.tx_in_momentum_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_total_plasma.lock() = tx.block.total_plasma;
            *self.last_has_changes.lock() = tx.changes.is_some();
            Ok(())
        }
    }

    impl crate::verifier::MomentumVerifier for CountingTxVerifier {
        fn momentum(&self, _: &DetailedMomentum) -> Result<(), VerifierError> {
            Ok(())
        }
        fn momentum_transaction(&self, _: &MomentumTransaction) -> Result<(), VerifierError> {
            Ok(())
        }
    }

    impl Verifier for CountingTxVerifier {}

    /// 1:1 port of Go `vm/supervisor_test.go::TestApplyBlock_VerifiesTransactionOnce`.
    #[test]
    fn apply_block_verifies_transaction_once() {
        use zenon_abi::constants::{
            ACCOUNT_BLOCK_BASE_PLASMA, EMBEDDED_SIMPLE_PLASMA, FUSE_MIN_AMOUNT,
            POW_DIFFICULTY_PER_PLASMA,
        };
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};
        use zenon_common::types::{PLASMA_CONTRACT, QSR_TOKEN_STANDARD};
        use zenon_nom::BLOCK_TYPE_USER_SEND;

        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            ..Default::default()
        };
        let acct = new_account_store(user_addr, new_mem_db());
        acct.set_balance(QSR_TOKEN_STANDARD, &(&*FUSE_MIN_AMOUNT * 10u64))
            .unwrap();
        let chain: Arc<dyn Chain> = Arc::new(StubChain {
            genesis: frontier.clone(),
            momentum_store: Some(Arc::new(StubFrontierMomentum {
                frontier: frontier.clone(),
            })),
            account_store: Some(acct),
            cache_store: Some(Arc::new(NoSporkCache)),
            get_momentum_store_calls: AtomicUsize::new(0),
        });
        let counting = Arc::new(CountingTxVerifier::new());
        let mut s = new_supervisor(Some(chain), None);
        s.verifier = Some(Arc::clone(&counting) as Arc<dyn Verifier>);

        let new_user_send = || AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: user_addr,
            amount: BigInt::ZERO,
            momentum_acknowledged: frontier.identifier(),
            height: 1,
            difficulty: ACCOUNT_BLOCK_BASE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };

        // ApplyBlock (sign_func == None): verifies once pre-VM
        let tx = s.apply_block(&mut new_user_send()).unwrap();
        assert_eq!(counting.block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.block_in_momentum_calls.load(Ordering::SeqCst), 0);
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*counting.last_total_plasma.lock(), 0);
        assert!(tx.block.total_plasma > 0 && tx.changes.is_some());

        // ApplyBlockInMomentum (sign_func == None): verifies once pre-VM
        let tx = s.apply_block_in_momentum(&mut new_user_send(), 10).unwrap();
        assert_eq!(counting.block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.block_in_momentum_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.tx_in_momentum_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*counting.last_total_plasma.lock(), 0);
        assert!(tx.block.total_plasma > 0 && tx.changes.is_some());

        // VerifyBlockInMomentum
        s.verify_block_in_momentum(&new_user_send(), 10).unwrap();
        assert_eq!(counting.block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.block_in_momentum_calls.load(Ordering::SeqCst), 2);
        assert_eq!(counting.tx_in_momentum_calls.load(Ordering::SeqCst), 2);

        // GenerateFromTemplate (sign_func != None): verifies once after signing
        counting.tx_calls.store(0, Ordering::SeqCst);
        let sign_fn = move |_: &[u8]| Ok((b"sig".to_vec(), user_addr, b"pub".to_vec()));
        let tx = s
            .generate_from_template(&mut new_user_send(), Some(&sign_fn))
            .unwrap();
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 1);
        assert!(*counting.last_has_changes.lock());
        assert!(!tx.block.signature.is_empty());

        // Canonical embedded Fuse: ValidateSendBlock keeps same bytes -> 1 tx verify
        counting.tx_calls.store(0, Ordering::SeqCst);
        let fuse_data = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user_addr.into()]);
        let mut canonical_fuse = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: FUSE_MIN_AMOUNT.clone(),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            height: 1,
            data: fuse_data.clone(),
            difficulty: EMBEDDED_SIMPLE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };
        s.apply_block(&mut canonical_fuse).unwrap();
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 1);

        // Trailing-byte embedded Fuse: ValidateSendBlock re-packs -> 2 tx verifications
        counting.tx_calls.store(0, Ordering::SeqCst);
        let mut trailing_data = fuse_data;
        trailing_data.push(0x00);
        let mut trailing_fuse = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: FUSE_MIN_AMOUNT.clone(),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            height: 1,
            data: trailing_data,
            difficulty: EMBEDDED_SIMPLE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };
        s.apply_block(&mut trailing_fuse).unwrap();
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 2);
    }

    struct ReverifyMomentumStore {
        frontier: NomMomentum,
    }

    impl Genesis for ReverifyMomentumStore {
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

    impl Momentum for ReverifyMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier.identifier()
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.frontier.clone()))
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, h: u64) -> Result<Option<NomMomentum>, ChainError> {
            if h == self.frontier.height {
                Ok(Some(self.frontier.clone()))
            } else {
                Ok(None)
            }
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
            Ok(None)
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

    struct ConfigurableSporkCache {
        dynamic_plasma: bool,
        accelerator: bool,
        bridge_liq: bool,
        htlc: bool,
        ptlc: bool,
        fused_qsr: BigInt,
        params: Arc<ProtocolParams>,
    }

    impl Cache for ConfigurableSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(self.fused_qsr.clone())
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            if spork.spork_id == self.params.spork_ids.dynamic_plasma.spork_id {
                Ok(self.dynamic_plasma)
            } else if spork.spork_id == self.params.spork_ids.accelerator.spork_id {
                Ok(self.accelerator)
            } else if spork.spork_id == self.params.spork_ids.bridge_and_liquidity.spork_id {
                Ok(self.bridge_liq)
            } else if spork.spork_id == self.params.spork_ids.htlc.spork_id {
                Ok(self.htlc)
            } else if spork.spork_id == self.params.spork_ids.ptlc.spork_id {
                Ok(self.ptlc)
            } else {
                Ok(false)
            }
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestApplyBlock_RejectsRePackedEmbeddedData`.
    #[test]
    fn apply_block_rejects_repacked_embedded_data() {
        use zenon_abi::constants::{AB_BYTE_DATA_PLASMA, EMBEDDED_SIMPLE_PLASMA, FUSE_MIN_AMOUNT};
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};
        use zenon_common::types::{PLASMA_CONTRACT, QSR_TOKEN_STANDARD};
        use zenon_nom::BLOCK_TYPE_USER_SEND;
        use zenon_wallet::KeyPair;

        let mut seed = [0u8; 32];
        seed[0] = 42;
        let kp = KeyPair::from_seed(seed);
        let user_addr = kp.address();
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            ..Default::default()
        };

        let make_sup = |dynamic_plasma: bool| {
            let ten_fuse = &*FUSE_MIN_AMOUNT * 10u64;
            let acct = new_account_store(user_addr, new_mem_db());
            acct.set_balance(QSR_TOKEN_STANDARD, &ten_fuse).unwrap();
            let params = Arc::new(ProtocolParams::default());
            let chain: Arc<dyn Chain> = Arc::new(StubChain {
                genesis: frontier.clone(),
                momentum_store: Some(Arc::new(ReverifyMomentumStore {
                    frontier: frontier.clone(),
                })),
                account_store: Some(acct),
                cache_store: Some(Arc::new(ConfigurableSporkCache {
                    dynamic_plasma,
                    accelerator: false,
                    bridge_liq: false,
                    htlc: false,
                    ptlc: false,
                    fused_qsr: ten_fuse,
                    params: Arc::clone(&params),
                })),
                get_momentum_store_calls: AtomicUsize::new(0),
            });
            new_supervisor_with_params(Some(chain), None, params)
        };

        let canonical_fuse = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user_addr.into()]);
        let mut trailing_fuse = canonical_fuse.clone();
        trailing_fuse.push(0x00);
        let mut non_canonical_pad_fuse = canonical_fuse.clone();
        non_canonical_pad_fuse[4] = 0x01;

        let make_signed = |data: &[u8]| {
            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: user_addr,
                to_address: PLASMA_CONTRACT,
                amount: FUSE_MIN_AMOUNT.clone(),
                token_standard: QSR_TOKEN_STANDARD,
                momentum_acknowledged: frontier.identifier(),
                height: 1,
                data: data.to_vec(),
                fused_plasma: EMBEDDED_SIMPLE_PLASMA + (data.len() as u64) * AB_BYTE_DATA_PLASMA,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b.public_key = kp.public_bytes().to_vec();
            b.signature = kp.sign(b.hash.bytes()).to_vec();
            b
        };

        // 1. pre-DP trailing bytes -> AbHashInvalid (ApplyBlock)
        let err = make_sup(false)
            .apply_block(&mut make_signed(&trailing_fuse))
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 2. pre-DP trailing bytes -> AbHashInvalid (ApplyBlockInMomentum)
        let err = make_sup(false)
            .apply_block_in_momentum(&mut make_signed(&trailing_fuse), 10)
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 3. pre-DP canonical -> accepted
        let tx = make_sup(false)
            .apply_block(&mut make_signed(&canonical_fuse))
            .unwrap();
        assert_eq!(tx.block.compute_hash(), tx.block.hash);

        // 4. post-DP trailing bytes -> AbDataTrailingBytes
        let err = make_sup(true)
            .apply_block(&mut make_signed(&trailing_fuse))
            .unwrap_err();
        assert!(err.is_vm_error(VmError::AbDataTrailingBytes));

        // 5. post-DP non-canonical padding -> AbHashInvalid
        let err = make_sup(true)
            .apply_block(&mut make_signed(&non_canonical_pad_fuse))
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 6. post-DP canonical -> accepted
        let tx = make_sup(true)
            .apply_block(&mut make_signed(&canonical_fuse))
            .unwrap();
        assert_eq!(tx.block.compute_hash(), tx.block.hash);
    }

    /// 1:1 port of Go `vm/supervisor_fuzz_test.go::FuzzApplyBlockEmbeddedRePackRejected`
    /// covering all 15 Go seed corpus inputs plus deterministic pseudo-random mutations across all
    /// 12 embedded contracts and all spork combinations.
    #[test]
    fn fuzz_apply_block_embedded_repack_rejected() {
        use rand::{Rng, SeedableRng};
        use zenon_abi::abi::AbiContract;
        use zenon_abi::constants::{
            DECIMALS, FUSE_MIN_AMOUNT, MAX_DATA_LENGTH, MAX_FUSION_PLASMA_FOR_ACCOUNT,
            MAX_PLASMA_FOR_ACCOUNT_BLOCK, STAKE_MIN_AMOUNT, STAKE_TIME_MIN_SEC,
        };
        use zenon_abi::definition::{
            ABI_ACCELERATOR, ABI_BRIDGE, ABI_HTLC, ABI_LIQUIDITY, ABI_PILLARS, ABI_PLASMA,
            ABI_PTLC, ABI_SENTINEL, ABI_SPORK, ABI_STAKE, ABI_SWAP, ABI_TOKEN,
            DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME, FUSE_METHOD_NAME, STAKE_METHOD_NAME,
        };
        use zenon_common::types::{
            ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, HTLC_CONTRACT, LIQUIDITY_CONTRACT,
            PLASMA_CONTRACT, PTLC_CONTRACT, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT,
            STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
        };
        use zenon_nom::BLOCK_TYPE_USER_SEND;
        use zenon_wallet::KeyPair;

        let specs: &[(Address, &AbiContract)] = &[
            (PLASMA_CONTRACT, &ABI_PLASMA),
            (PILLAR_CONTRACT, &ABI_PILLARS),
            (TOKEN_CONTRACT, &ABI_TOKEN),
            (SENTINEL_CONTRACT, &ABI_SENTINEL),
            (SWAP_CONTRACT, &ABI_SWAP),
            (STAKE_CONTRACT, &ABI_STAKE),
            (SPORK_CONTRACT, &ABI_SPORK),
            (LIQUIDITY_CONTRACT, &ABI_LIQUIDITY),
            (ACCELERATOR_CONTRACT, &ABI_ACCELERATOR),
            (BRIDGE_CONTRACT, &ABI_BRIDGE),
            (HTLC_CONTRACT, &ABI_HTLC),
            (PTLC_CONTRACT, &ABI_PTLC),
        ];

        let targets: Vec<(Address, Vec<Vec<u8>>)> = specs
            .iter()
            .map(|(addr, abi)| {
                let mut names: Vec<&String> = abi.methods.keys().collect();
                names.sort();
                let selectors = names
                    .into_iter()
                    .map(|n| abi.methods[n].id().to_vec())
                    .collect();
                (*addr, selectors)
            })
            .collect();

        let mut seed = [0u8; 32];
        seed[0] = 7;
        let kp = KeyPair::from_seed(seed);
        let user_addr = kp.address();
        let params = Arc::new(ProtocolParams::alphanet().with_spork_address(Some(user_addr)));
        let frontier = NomMomentum {
            hash: Hash::from_hex(
                "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
            )
            .unwrap(),
            height: 1,
            ..Default::default()
        };

        let fuse_canon = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user_addr.into()]);
        let mut fuse_trail = fuse_canon.clone();
        fuse_trail.push(0x00);
        let mut fuse_pad = fuse_canon.clone();
        fuse_pad[4] = 0x01;

        let stake_canon =
            ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[STAKE_TIME_MIN_SEC.into()]);
        let mut stake_trail = stake_canon.clone();
        stake_trail.push(0x00);

        let deposit_canon = ABI_PILLARS.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]);
        let mut deposit_trail = deposit_canon.clone();
        deposit_trail.push(0x00);

        let donate_canon = ABI_ACCELERATOR.pack_method_panic(DONATE_METHOD_NAME, &[]);
        let mut donate_trail = donate_canon.clone();
        donate_trail.push(0x00);

        let fuse_min_u64 = u64::try_from(&*FUSE_MIN_AMOUNT).unwrap();
        let stake_min_u64 = u64::try_from(&*STAKE_MIN_AMOUNT).unwrap();
        let generous_balance = BigInt::from(1_000_000u64) * BigInt::from(DECIMALS);
        let fused_qsr = BigInt::from(5_000u64) * BigInt::from(DECIMALS);
        let fused_plasma = MAX_PLASMA_FOR_ACCOUNT_BLOCK.min(MAX_FUSION_PLASMA_FOR_ACCOUNT);

        let check_one = |contract_idx: u8,
                         method_idx: u8,
                         spork_flags: u8,
                         token_choice: u8,
                         amount_units: u64,
                         raw_payload: &[u8]| {
            let (target_addr, selectors) = &targets[(contract_idx as usize) % targets.len()];
            let max_fuzz_payload = MAX_DATA_LENGTH + 32;
            let raw = &raw_payload[..raw_payload.len().min(max_fuzz_payload)];
            let data = if method_idx < 254 && !selectors.is_empty() {
                let sel = &selectors[(method_idx as usize) % selectors.len()];
                let mut d = Vec::with_capacity(sel.len() + raw.len());
                d.extend_from_slice(sel);
                d.extend_from_slice(raw);
                d
            } else {
                raw.to_vec()
            };

            let (zts, amount) = match token_choice % 3 {
                0 => (ZNN_TOKEN_STANDARD, BigInt::from(amount_units)),
                1 => (QSR_TOKEN_STANDARD, BigInt::from(amount_units)),
                _ => (ZenonTokenStandard::ZERO, BigInt::ZERO),
            };

            let acct = new_account_store(user_addr, new_mem_db());
            acct.set_balance(ZNN_TOKEN_STANDARD, &generous_balance)
                .unwrap();
            acct.set_balance(QSR_TOKEN_STANDARD, &generous_balance)
                .unwrap();

            let cache = Arc::new(ConfigurableSporkCache {
                dynamic_plasma: spork_flags & 0x01 != 0,
                accelerator: spork_flags & 0x02 != 0,
                bridge_liq: spork_flags & 0x04 != 0,
                htlc: spork_flags & 0x08 != 0,
                ptlc: spork_flags & 0x10 != 0,
                fused_qsr: fused_qsr.clone(),
                params: Arc::clone(&params),
            });
            let chain: Arc<dyn Chain> = Arc::new(StubChain {
                genesis: frontier.clone(),
                momentum_store: Some(Arc::new(ReverifyMomentumStore {
                    frontier: frontier.clone(),
                })),
                account_store: Some(acct),
                cache_store: Some(cache),
                get_momentum_store_calls: AtomicUsize::new(0),
            });
            let s = new_supervisor_with_params(Some(chain), None, Arc::clone(&params));

            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: user_addr,
                to_address: *target_addr,
                amount,
                token_standard: zts,
                momentum_acknowledged: frontier.identifier(),
                height: 1,
                data,
                fused_plasma,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b.public_key = kp.public_bytes().to_vec();
            b.signature = kp.sign(b.hash.bytes()).to_vec();

            let orig_data = b.data.clone();
            let orig_hash = b.hash;

            let res = if spork_flags & 0x20 != 0 {
                s.apply_block_in_momentum(&mut b, 10)
            } else {
                s.apply_block(&mut b)
            };

            match res {
                Err(err) => {
                    assert!(
                        !err.is_vm_error(VmError::VmRunPanic),
                        "unexpected VM panic for contract={target_addr} spork_flags={spork_flags:#04x} len={}: {err}",
                        orig_data.len()
                    );
                }
                Ok(tx) => {
                    assert_eq!(
                        tx.block.data, orig_data,
                        "ApplyBlock accepted mutated Data for {target_addr} spork_flags={spork_flags:#04x}"
                    );
                    assert_eq!(tx.block.hash, orig_hash);
                    assert_eq!(tx.block.compute_hash(), orig_hash);
                }
            }
        };

        // All 15 Go fuzz corpus seeds
        type FuzzSeed<'a> = (u8, u8, u8, u8, u64, &'a [u8]);
        let seeds: &[FuzzSeed<'_>] = &[
            (0, 255, 0x00, 1, fuse_min_u64, &fuse_canon),
            (0, 255, 0x00, 1, fuse_min_u64, &fuse_trail),
            (0, 255, 0x01, 1, fuse_min_u64, &fuse_pad),
            (0, 255, 0x1f, 1, fuse_min_u64, &fuse_trail),
            (0, 255, 0x20, 1, fuse_min_u64, &fuse_trail),
            (5, 255, 0x00, 0, stake_min_u64, &stake_canon),
            (5, 255, 0x00, 0, stake_min_u64, &stake_trail),
            (1, 255, 0x00, 1, 1, &deposit_canon),
            (1, 255, 0x00, 1, 1, &deposit_trail),
            (8, 255, 0x02, 0, 1, &donate_canon),
            (8, 255, 0x02, 0, 1, &donate_trail),
            (0, 0, 0x00, 1, fuse_min_u64, &fuse_canon[4..]),
            (9, 0, 0x1f, 0, 0, &[0x01]),
            (10, 0, 0x1f, 0, 1, &[0x00]),
            (11, 0, 0x1f, 0, 1, &[0x00]),
        ];
        for &(ci, mi, sf, tc, amt, payload) in seeds {
            check_one(ci, mi, sf, tc, amt, payload);
        }

        // Deterministic randomized exploration across all 12 contracts & 64 flag combinations
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5A45_4E4F_4E5F_564Du64);
        for _ in 0..256 {
            let ci: u8 = rng.r#gen();
            let mi: u8 = rng.r#gen();
            let sf: u8 = rng.gen_range(0..64);
            let tc: u8 = rng.r#gen();
            let amt: u64 = rng.r#gen();
            let len: usize = rng.gen_range(0..256);
            let mut payload = vec![0u8; len];
            rng.fill(payload.as_mut_slice());
            check_one(ci, mi, sf, tc, amt, &payload);
        }
    }
}
