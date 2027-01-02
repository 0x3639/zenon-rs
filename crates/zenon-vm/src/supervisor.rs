//! VM Supervisor orchestrating verification, execution, signing, and panic recovery
//! (`vm/supervisor.go`, `docs/DEAL_WITH_ERR_LEDGER.md` §2.2).
//!
//! 1:1 port of Go `vm/supervisor.go`, preserving:
//! - `run_vm` around the run of the VM on an account-block (#3, #4 and #7, go-zenon-v1 `runSafe`),
//!   which turns a panic strictly into [`ExecError::VmRunPanic`]
//!   (`is_vm_error(VmError::VmRunPanic) == true`, NEVER `Revert`, NEVER `AutoReceiveHashMismatch`,
//!   `method_failed = false`). A panic anywhere else in here ends the node.
//! - PR #339 canonical-calldata rejection (`VerifierError::AbHashInvalid`) via [`CalldataCheck`]:
//!   `apply_block_with_status` only re-runs `verify_tx` on `sign_func.is_none()` when pre-DP
//!   normalization rewrote `block.data`.
//! - Embedded auto-receive generation with `EmbeddedRefundSpork` recovery height.
//! - Genesis momentum generation even when `chain` and `consensus` are `None` (used by
//!   `zenon-genesis`).

use std::any::Any;
use std::fmt::Display;
use std::sync::Arc;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_chain::{AccountPool, AccountStates, Chain, MomentumOverlay, PoolAccountStore};
use zenon_common::errors::log_panic_payload;
use zenon_common::logs::targets;
use zenon_common::math::WireInt;
use zenon_common::panics::recover;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::{is_embedded_address, Address, HashHeight, ZenonTokenStandard};
use zenon_common::zerror;
use zenon_consensus::{chain_ticker::ConsensusMomentumStore, Consensus};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum as NomMomentum,
    MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE,
};
use zenon_store::{FlatOverlay, Patch, StateView};

use crate::error::{ExecError, VmExecError, VmResult};
use crate::plasma::{canonical_base_plasma_with_params, get_base_plasma_for_account_block};
use crate::verifier::{
    self, canonical_cache_stores, embedded_refund_recovery_height_with_spork,
    CanonicalBasePlasmaFunc, PreverifiedFlags, PreverifiedMomentum, Verifier, VerifierError,
};
use crate::vm::{MomentumVm, Vm};
use crate::vm_context::{
    self, AccountExecCtx, BlockVmCtx, EmbeddedVmCtx, KvStateSnapshot, MomentumVmCtx, UserVmCtx,
};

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

/// Entry point of `zenon-vm`: pairs concrete `Chain`, `Consensus`, `Verifier`, and `ProtocolParams`
/// to turn raw account blocks and momentums into verified transactions (`vm.Supervisor`).
pub struct Supervisor {
    chain: Option<Arc<Chain>>,
    /// What account-blocks are executed on: the account pool of `chain`, unless
    /// [`Self::on_overlay`] says otherwise.
    accounts: Option<Arc<dyn AccountStates>>,
    consensus: Option<Arc<dyn Consensus>>,
    verifier: Option<Arc<dyn Verifier>>,
    params: Arc<ProtocolParams>,
}

/// Constructs a [`Supervisor`] with default Alphanet [`ProtocolParams`] (`vm.NewSupervisor`).
pub fn new_supervisor(
    chain: Option<Arc<Chain>>,
    consensus: Option<Arc<dyn Consensus>>,
) -> Supervisor {
    new_supervisor_with_params(chain, consensus, Arc::new(ProtocolParams::default()))
}

/// Constructs a [`Supervisor`] with explicit per-instance [`ProtocolParams`].
pub fn new_supervisor_with_params(
    chain: Option<Arc<Chain>>,
    consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
) -> Supervisor {
    let accounts = chain.clone().map(|chain| chain as Arc<dyn AccountStates>);
    supervisor_on(chain, accounts, consensus, params)
}

fn supervisor_on(
    chain: Option<Arc<Chain>>,
    accounts: Option<Arc<dyn AccountStates>>,
    consensus: Option<Arc<dyn Consensus>>,
    params: Arc<ProtocolParams>,
) -> Supervisor {
    let verifier = chain.as_ref().zip(accounts.as_ref()).map(|(c, accounts)| {
        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma))
                .map_err(VmExecError::into_verifier_error)
        });
        let verifier = verifier::new_verifier_with_params(
            Arc::clone(c),
            consensus.clone(),
            canonical_fn,
            Arc::clone(&params),
        );
        Arc::new(verifier.on(Arc::clone(accounts))) as Arc<dyn Verifier>
    });

    Supervisor {
        chain,
        accounts,
        consensus,
        verifier,
        params,
    }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Runs the VM on an account-block. A panic of it is `ExecError::VmRunPanic`
/// (`docs/DEAL_WITH_ERR_LEDGER.md` §2.2).
///
/// Only the VM belongs in here: go-zenon-v1 does not recover what comes before and after it.
fn run_vm<R>(doing: impl Display, vm: impl FnOnce() -> VmResult<R>) -> VmResult<R> {
    recover(vm).unwrap_or_else(|payload| {
        log_panic_payload(&*payload);
        let msg = panic_payload_message(&*payload);
        zerror!(target: targets::SUPERVISOR, &format!("vm panic when {doing}: {msg}"));
        Err(VmExecError::vm_panic(msg))
    })
}

fn frontier_store_dyn(chain: &Chain) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
    let store = chain.get_frontier_momentum_store()?;
    let genesis = store.genesis().cloned();
    let params = Arc::clone(store.params());
    let kv: Arc<dyn KvRead + Send + Sync> = store.into_inner();
    Some(MomentumStore::with_params(genesis, kv, params))
}

impl Supervisor {
    /// Returns this supervisor's per-instance [`ProtocolParams`].
    #[inline]
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// A supervisor for the momentum whose account-blocks are put on `overlay`. It knows nothing
    /// of the account pool.
    #[must_use]
    pub fn on_overlay(&self, overlay: Arc<MomentumOverlay>) -> Self {
        supervisor_on(
            self.chain.clone(),
            Some(overlay),
            self.consensus.clone(),
            Arc::clone(&self.params),
        )
    }

    fn chain_ref(&self) -> &Arc<Chain> {
        self.chain.as_ref().expect("supervisor has no chain")
    }

    fn accounts(&self) -> &dyn AccountStates {
        let accounts = self.accounts.as_ref();
        &**accounts.expect("supervisor has no chain")
    }

    fn verifier_ref(&self) -> &Arc<dyn Verifier> {
        self.verifier.as_ref().expect("supervisor has no verifier")
    }

    fn with_block_context_for<R, F>(
        &self,
        address: Address,
        previous: HashHeight,
        momentum_acknowledged: HashHeight,
        f: F,
    ) -> VmResult<R>
    where
        F: FnOnce(&mut BlockVmCtx<'_>) -> VmResult<R>,
    {
        if is_embedded_address(address) {
            self.with_embedded_block_context_for(address, previous, momentum_acknowledged, |emb| {
                let mut wrapped = BlockVmCtx::Embedded(emb);
                f(&mut wrapped)
            })
        } else {
            self.with_user_block_context_for(address, previous, momentum_acknowledged, |user| {
                let mut wrapped = BlockVmCtx::User(user);
                f(&mut wrapped)
            })
        }
    }

    /// The state a block of `address` after `previous` is executed on. The verifier has found it
    /// before. Unless the insert lock is held, the block may have been confirmed or replaced
    /// since, and then `previous` is as missing as if the verifier had not found it.
    fn account_store_for(
        &self,
        address: Address,
        previous: HashHeight,
    ) -> VmResult<PoolAccountStore> {
        let frontier = self
            .chain_ref()
            .get_frontier_momentum_store()
            .ok_or_else(|| VmExecError::internal("frontier momentum store missing"))?;
        let store = self
            .accounts()
            .get_account_store_at(&frontier, address, previous)
            .map_err(VmExecError::internal)?;
        Ok(store.ok_or(VerifierError::AbPreviousMissing)?)
    }

    fn with_user_block_context_for<R, F>(
        &self,
        address: Address,
        previous: HashHeight,
        momentum_acknowledged: HashHeight,
        f: F,
    ) -> VmResult<R>
    where
        F: FnOnce(UserVmCtx<'_>) -> VmResult<R>,
    {
        let chain = self.chain_ref();
        let account_store = self.account_store_for(address, previous)?;
        let cache_store = chain
            .get_cache_store(momentum_acknowledged)
            .ok_or_else(|| {
                VmExecError::internal(format!(
                    "can't find cacheStore for {momentum_acknowledged:?}"
                ))
            })?;
        let base_snap = KvStateSnapshot::new(account_store.into_inner());
        let overlay = FlatOverlay::for_nom(StateView::Snapshot(&base_snap));
        let ctx = UserVmCtx::new(address, overlay, cache_store, Arc::clone(&self.params));
        f(ctx)
    }

    #[cfg(test)]
    fn with_embedded_block_context<R, F>(&self, block: &AccountBlock, f: F) -> VmResult<R>
    where
        F: FnOnce(EmbeddedVmCtx<'_>) -> VmResult<R>,
    {
        self.with_embedded_block_context_for(
            block.address,
            block.previous(),
            block.momentum_acknowledged,
            f,
        )
    }

    fn with_embedded_block_context_for<R, F>(
        &self,
        address: Address,
        previous: HashHeight,
        momentum_acknowledged: HashHeight,
        f: F,
    ) -> VmResult<R>
    where
        F: FnOnce(EmbeddedVmCtx<'_>) -> VmResult<R>,
    {
        let chain = self.chain_ref();
        // Single `get_momentum_store` lookup reused for both the VM context and PillarReader
        // (Go `TestNewEmbeddedBlockContext_ReusesMomentumStoreForPillarReader`).
        let momentum_store = chain
            .get_momentum_store(momentum_acknowledged)
            .ok_or_else(|| {
                VmExecError::internal(format!(
                    "can't find momentumStore for {momentum_acknowledged:?}"
                ))
            })?;
        let account_store = self.account_store_for(address, previous)?;
        let cache_store = chain
            .get_cache_store(momentum_acknowledged)
            .ok_or_else(|| {
                VmExecError::internal(format!(
                    "can't find cacheStore for {momentum_acknowledged:?}"
                ))
            })?;
        let consensus = self
            .consensus
            .as_ref()
            .ok_or_else(|| VmExecError::internal("supervisor has no consensus"))?;
        let consensus_store: Arc<dyn ConsensusMomentumStore> = Arc::new(momentum_store.clone());
        let pillar_reader = consensus.fixed_pillar_reader_for_store(Some(consensus_store));

        let base_snap = KvStateSnapshot::new(account_store.into_inner());
        let overlay = FlatOverlay::for_nom(StateView::Snapshot(&base_snap));
        let ctx = EmbeddedVmCtx::new(
            address,
            overlay,
            momentum_store,
            cache_store,
            pillar_reader,
            Arc::clone(&self.params),
        );
        f(ctx)
    }

    fn with_momentum_context<R, F>(&self, momentum: &NomMomentum, f: F) -> VmResult<R>
    where
        F: FnOnce(&mut MomentumVmCtx<'_>) -> VmResult<R>,
    {
        self.with_momentum_context_for(momentum.previous(), f)
    }

    fn with_momentum_context_for<R, F>(&self, previous: HashHeight, f: F) -> VmResult<R>
    where
        F: FnOnce(&mut MomentumVmCtx<'_>) -> VmResult<R>,
    {
        let store = self
            .chain_ref()
            .get_momentum_store(previous)
            .ok_or_else(|| {
                VmExecError::internal(format!("can't find momentumStore for {previous:?}"))
            })?;
        let genesis = store.genesis().cloned();
        let base_snap = KvStateSnapshot::new(store.into_inner());
        let overlay = FlatOverlay::for_nom(StateView::Snapshot(&base_snap));
        let mut ctx = MomentumVmCtx::new(genesis, overlay, Arc::clone(&self.params));
        f(&mut ctx)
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
        self.apply_block_in_momentum_status_with_preverified(block, momentum_height, None)
    }

    /// Applies an account block in momentum context while consulting optional Stage-2
    /// [`PreverifiedFlags`] at the exact Go sentinel check sites.
    pub fn apply_block_in_momentum_with_preverified(
        &self,
        block: &mut AccountBlock,
        momentum_height: u64,
        preverified: Option<PreverifiedFlags>,
    ) -> VmResult<AccountBlockTransaction> {
        let (tx, _) = self.apply_block_in_momentum_status_with_preverified(
            block,
            momentum_height,
            preverified,
        )?;
        Ok(tx)
    }

    /// Variant of [`Self::apply_block_in_momentum_status`] consulting optional Stage-2
    /// [`PreverifiedFlags`] (automatically discarded if pre-DP calldata normalization rewrites
    /// `block.data`).
    pub fn apply_block_in_momentum_status_with_preverified(
        &self,
        block: &mut AccountBlock,
        momentum_height: u64,
        preverified: Option<PreverifiedFlags>,
    ) -> VmResult<(AccountBlockTransaction, bool)> {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            return Err(VmExecError::Other(
                "can't apply BlockTypeContractSend".into(),
            ));
        }
        let contract_receive_rules = self
            .params
            .are_contract_receive_rules_enforced(momentum_height);
        let v = Arc::clone(self.verifier_ref());
        let v_tx = Arc::clone(&v);
        self.apply_block_with_status(
            block,
            None,
            move |b| v.account_block_with_preverified(b, false, preverified),
            move |tx, allow_preverified| {
                v_tx.account_block_transaction_with_preverified(
                    tx,
                    contract_receive_rules,
                    false,
                    if allow_preverified { preverified } else { None },
                )
            },
        )
    }

    /// Runs momentum-context account-block and transaction verification without opening a
    /// historical momentum store or executing the VM (`Supervisor.VerifyBlockInMomentum`).
    pub fn verify_block_in_momentum(
        &self,
        block: &AccountBlock,
        momentum_height: u64,
    ) -> VmResult<()> {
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
        self.verify_momentum(detailed)?;
        self.apply_verified_momentum(detailed, None)
    }

    /// Runs the momentum checks that come before any account block is executed
    /// (go-zenon-v1 `VerifyMomentum`).
    pub fn verify_momentum(&self, detailed: &DetailedMomentum) -> VmResult<()> {
        Ok(self.verifier_ref().momentum(detailed)?)
    }

    /// Variant of [`Self::apply_momentum`] consulting Stage-2 [`PreverifiedMomentum`] static
    /// hash/signature bits at the exact Go sentinel check sites.
    pub fn apply_momentum_with_preverified(
        &self,
        preverified: &PreverifiedMomentum,
    ) -> VmResult<MomentumTransaction> {
        self.verify_momentum(&preverified.detailed)?;
        self.apply_verified_momentum(&preverified.detailed, Some(preverified))
    }

    /// Executes a momentum that passed [`Self::verify_momentum`]. Its account blocks must be on
    /// the overlay (or in the pool) already, and `detailed` must hold them as executed.
    pub fn apply_verified_momentum(
        &self,
        detailed: &DetailedMomentum,
        preverified: Option<&PreverifiedMomentum>,
    ) -> VmResult<MomentumTransaction> {
        if detailed.momentum.version >= 2 {
            verifier::executed_content_bound(&detailed.account_blocks)?;
        }
        self.with_momentum_context(&detailed.momentum, |context| {
            let mut vm = MomentumVm::new(context);
            vm.apply_momentum(self.accounts(), &detailed.momentum)?;
            let mut m_copy = detailed.momentum.clone();
            let transaction = self.pack_momentum(context, &mut m_copy, None, false, preverified)?;
            Ok(transaction.with_account_blocks(detailed.account_blocks.clone()))
        })
    }

    /// Completes a partially filled account-block template, executes it, sets `ChangesHash`, and
    /// signs it via `sign_func` (`Supervisor.GenerateFromTemplate`).
    pub fn generate_from_template(
        &self,
        template: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<AccountBlockTransaction> {
        self.set_all(template)?;
        let addr = template.address;
        let prev = template.previous();
        let ma = template.momentum_acknowledged;
        self.with_block_context_for(addr, prev, ma, |context| {
            self.set_block_plasma(context, template)
        })?;
        self.apply_block_internal(template, sign_func)
    }

    /// Auto-generates the `ContractReceive` transaction for a confirmed send addressed to an
    /// embedded contract (`Supervisor.GenerateAutoReceive`).
    ///
    /// A panic of the VM is never `AutoReceiveHashMismatch`.
    pub fn generate_auto_receive(&self, send_block: &AccountBlock) -> VmResult<ContractExecution> {
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: send_block.to_address,
            from_block_hash: send_block.hash,
            ..Default::default()
        };
        self.set_all(&mut template)?;
        self.verifier_ref().account_block(&template)?;
        let addr = template.address;
        let prev = template.previous();
        let ma = template.momentum_acknowledged;
        self.with_block_context_for(addr, prev, ma, |context| {
            self.set_block_plasma(context, &mut template)?;
            let frontier_store = frontier_store_dyn(self.chain_ref());
            let header = send_block.header();
            let doing = format_args!("generating autoreceive block {header:?}");
            let (mut block, method_err) = run_vm(doing, || {
                Vm::new(context, frontier_store).generate_embedded_receive(template.from_block_hash)
            })?;
            self.verifier_ref().account_block(&block)?;
            let transaction = self.pack_block(context, &mut block, None)?;
            Ok(ContractExecution {
                transaction,
                returned_error: method_err,
            })
        })
    }

    /// Executes a pillar momentum template, computes `ChangesHash` and `Hash`, signs via
    /// `sign_func`, and verifies the resulting transaction (`Supervisor.GenerateMomentum`).
    pub fn generate_momentum(
        &self,
        detailed: &mut DetailedMomentum,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<MomentumTransaction> {
        self.verifier_ref().momentum(detailed)?;
        if detailed.momentum.version >= 2 {
            verifier::executed_content_bound(&detailed.account_blocks)?;
        }
        let prev = detailed.momentum.previous();
        self.with_momentum_context_for(prev, |context| {
            let mut vm = MomentumVm::new(context);
            vm.apply_momentum(self.accounts(), &detailed.momentum)?;
            self.pack_momentum(context, &mut detailed.momentum, sign_func, false, None)
        })
    }

    /// Builds the height-1 genesis momentum from `template` and `pool` without invoking the
    /// momentum or transaction verifiers (`Supervisor.GenerateGenesisMomentum`).
    pub fn generate_genesis_momentum(
        &self,
        template: &mut NomMomentum,
        pool: &AccountPool,
    ) -> VmResult<MomentumTransaction> {
        self.generate_genesis_momentum_with_patches(template, |addr, id| pool.get_patch(addr, id))
    }

    /// Variant of [`Self::generate_genesis_momentum`] resolving each genesis account block's state
    /// patch via `patch_lookup`.
    pub fn generate_genesis_momentum_with_patches<F>(
        &self,
        template: &mut NomMomentum,
        patch_lookup: F,
    ) -> VmResult<MomentumTransaction>
    where
        F: FnMut(Address, HashHeight) -> Option<Patch>,
    {
        let mut context =
            vm_context::new_genesis_momentum_vm_context_with_params(Arc::clone(&self.params));
        let mut vm = MomentumVm::new(&mut context);
        vm.apply_momentum_with_patches(patch_lookup, template)?;
        self.pack_momentum(&mut context, template, None, true, None)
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
            move |tx, _| v_tx.account_block_transaction(tx),
        )?;
        Ok(tx)
    }

    /// Checks `block` and executes it. The flag tells whether a contract method returned an error,
    /// which a panic of the VM never does.
    fn apply_block_with_status<FB, FT>(
        &self,
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
        verify_block: FB,
        verify_tx: FT,
    ) -> VmResult<(AccountBlockTransaction, bool)>
    where
        FB: Fn(&AccountBlock) -> Result<(), VerifierError>,
        FT: Fn(&AccountBlockTransaction, bool) -> Result<(), VerifierError>,
    {
        verify_block(block)?;

        // PR #339: For externally supplied blocks (`sign_func.is_none()`), run transaction
        // verification upfront before VM execution. If `validate_send_block` returns
        // `CalldataCheck::Normalized`, `Vm::apply_send` updates `block.data` and sets
        // `calldata_normalized = true`, triggering a second `verify_tx` in `pack_block_with`
        // (with `allow_preverified = false` so stale pre-verified bits cannot mask the
        // hash change) which rejects with `VerifierError::AbHashInvalid` (with zero extra
        // `compute_hash` on the canonical hot path!).
        let mut run_pack_verify = true;
        if sign_func.is_none() {
            let probe = AccountBlockTransaction {
                block: block.clone(),
                changes: None,
            };
            verify_tx(&probe, true)?;
            run_pack_verify = false;
        }

        let addr = block.address;
        let prev = verifier::link_previous(block)?;
        let ma = block.momentum_acknowledged;
        self.with_block_context_for(addr, prev, ma, |context| {
            let frontier_store = frontier_store_dyn(self.chain_ref());
            let outcome = run_vm("applying block", || {
                Vm::new(context, frontier_store).apply_block_outcome_with_calldata(block)
            })?;

            if sign_func.is_none() && outcome.calldata_normalized {
                run_pack_verify = true;
            }

            let pack_verify = |tx: &AccountBlockTransaction| verify_tx(tx, false);
            let tx = self.pack_block_with(
                context,
                block,
                sign_func,
                if run_pack_verify {
                    Some(&pack_verify)
                } else {
                    None
                },
            )?;
            Ok((tx, outcome.method_failed))
        })
    }

    fn set_all(&self, template: &mut AccountBlock) -> VmResult<()> {
        self.set_block_momentum(template)?;
        self.set_block_hh(template)?;
        self.set_block_fields(template);
        Ok(())
    }

    fn pack_block(
        &self,
        context: &mut (impl AccountExecCtx + ?Sized),
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
    ) -> VmResult<AccountBlockTransaction> {
        let v = Arc::clone(self.verifier_ref());
        let verify = move |tx: &AccountBlockTransaction| v.account_block_transaction(tx);
        self.pack_block_with(context, block, sign_func, Some(&verify))
    }

    fn pack_block_with<FT>(
        &self,
        context: &mut (impl AccountExecCtx + ?Sized),
        block: &mut AccountBlock,
        sign_func: Option<&SignFunc>,
        verify: Option<&FT>,
    ) -> VmResult<AccountBlockTransaction>
    where
        FT: Fn(&AccountBlockTransaction) -> Result<(), VerifierError>,
    {
        if let Some(sign_fn) = sign_func {
            block.changes_hash = context.changes_hash();
            block.hash = block.compute_hash();
            let (signature, _addr, public_key) = sign_fn(block.hash.bytes())?;
            block.signature = signature;
            block.public_key = public_key;
        }
        let changes = context.changes();

        let transaction = AccountBlockTransaction::new(block.clone(), changes);
        if let Some(verify_fn) = verify {
            verify_fn(&transaction)?;
        }
        Ok(transaction)
    }

    fn pack_momentum(
        &self,
        context: &mut MomentumVmCtx<'_>,
        momentum: &mut NomMomentum,
        sign_func: Option<&SignFunc>,
        is_genesis: bool,
        preverified: Option<&PreverifiedMomentum>,
    ) -> VmResult<MomentumTransaction> {
        if sign_func.is_some() || is_genesis {
            momentum.changes_hash = context.changes_hash();
            momentum.hash = momentum.compute_hash();
        }
        if let Some(sign_fn) = sign_func {
            let (signature, _addr, public_key) = sign_fn(momentum.hash.bytes())?;
            momentum.signature = signature;
            momentum.public_key = public_key;
        }
        let changes = context.changes();

        let transaction = MomentumTransaction::new(momentum.clone(), changes);
        if !is_genesis {
            if let Some(pv) = preverified {
                self.verifier_ref()
                    .momentum_transaction_with_preverified(&transaction, Some(pv))?;
            } else {
                self.verifier_ref().momentum_transaction(&transaction)?;
            }
        }
        Ok(transaction)
    }

    fn set_block_plasma(
        &self,
        context: &(impl AccountExecCtx + ?Sized),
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
            block.amount = WireInt::ZERO;
            block.token_standard = ZenonTokenStandard::ZERO;
        }
    }

    fn set_block_hh(&self, block: &mut AccountBlock) -> VmResult<()> {
        if block.previous_hash.is_zero() && block.height == 0 {
            let store = self.chain_ref().get_frontier_account_store(block.address);
            let frontier = store.identifier().map_err(ExecError::from_dwe_chain)?;
            block.previous_hash = frontier.hash;
            block.height = frontier.height + 1;
        }
        Ok(())
    }

    fn set_block_momentum(&self, block: &mut AccountBlock) -> VmResult<()> {
        let store = self
            .chain_ref()
            .get_frontier_momentum_store()
            .ok_or_else(|| VmExecError::internal("frontier momentum store missing"))?;
        let frontier = store.identifier()?;
        if frontier.height == 0 {
            return Err(VmExecError::internal("frontier momentum missing"));
        }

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
                    frontier.height,
                    canonical_cache_stores(Arc::clone(self.chain_ref()), store.clone()),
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
                block.momentum_acknowledged = frontier;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    use zenon_abi::constants::{
        VmError, AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, DECIMALS, EMBEDDED_SIMPLE_PLASMA,
        FUSE_MIN_AMOUNT, MAX_DATA_LENGTH, MAX_FUSION_PLASMA_FOR_ACCOUNT,
        MAX_PLASMA_FOR_ACCOUNT_BLOCK, POW_DIFFICULTY_PER_PLASMA, STAKE_MIN_AMOUNT,
        STAKE_TIME_MIN_SEC,
    };
    use zenon_abi::definition::{FusedAmount, Spork, ABI_STAKE, UPDATE_METHOD_NAME};
    use zenon_abi::GoString;
    use zenon_chain::account::AccountStore;
    use zenon_chain::momentum::MomentumStore;
    use zenon_chain::store::Genesis;
    use zenon_chain::Chain;
    use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::math::{WireInt, I512, U256};
    use zenon_common::rand::WyRand;
    use zenon_common::ticker::Ticker;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        Address, Hash, HashHeight, PillarDelegationDetail, ZenonTokenStandard,
        ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, HTLC_CONTRACT, LIQUIDITY_CONTRACT, PILLAR_CONTRACT,
        PLASMA_CONTRACT, PTLC_CONTRACT, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT,
        STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
    };
    use zenon_consensus::{
        Consensus, ConsensusError, ConsensusImpl, ConsensusVerifier, EpochStats, PillarReader,
        ProducerEvent,
    };
    use zenon_nom::{
        AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum as NomMomentum,
        MomentumContent, MomentumTransaction, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_GENESIS_RECEIVE,
        BLOCK_TYPE_USER_SEND,
    };
    use zenon_store::{FlatOverlay, StateView, StoreConfig, VersionedStore};

    use super::*;

    struct TestGenesis {
        chain_id: u64,
        tx: MomentumTransaction,
        spork_address: Option<Address>,
        _scratch: ScratchDir,
    }

    impl Genesis for TestGenesis {
        fn chain_identifier(&self) -> u64 {
            self.chain_id
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            hash == self.tx.momentum.hash
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.tx.momentum.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            self.tx.clone()
        }
        fn get_spork_address(&self) -> Option<Address> {
            self.spork_address
        }
    }

    fn build_funded_chain(
        user_addr: Address,
        znn_balance: U256,
        qsr_balance: U256,
        fused_qsr: I512,
        active_sporks: &[Hash],
        params: Arc<ProtocolParams>,
    ) -> (Arc<Chain>, NomMomentum) {
        let ts_unix = 1_637_755_200u64;
        // Build height-1 genesis momentum funding `user_addr` and fusing `fused_qsr`.
        let mut gen_mom_overlay = FlatOverlay::for_nom(StateView::Empty);
        let mut content_headers = Vec::new();
        {
            let mut gen_ms =
                MomentumStore::with_params(None, &mut gen_mom_overlay, Arc::clone(&params));
            // 1. User balance genesis block
            let mut user_overlay = FlatOverlay::for_nom(StateView::Empty);
            let mut user_block = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_GENESIS_RECEIVE,
                address: user_addr,
                height: 1,
                ..Default::default()
            };
            {
                let mut acc = AccountStore::new(user_addr, &mut user_overlay);
                if !znn_balance.is_zero() {
                    acc.set_balance(ZNN_TOKEN_STANDARD, znn_balance).unwrap();
                }
                if !qsr_balance.is_zero() {
                    acc.set_balance(QSR_TOKEN_STANDARD, qsr_balance).unwrap();
                }
            }
            user_block.changes_hash = user_overlay.stream_changes_hash();
            user_block.hash = user_block.compute_hash();
            let raw_ub = user_block.serialize().unwrap();
            AccountStore::new(user_addr, &mut user_overlay)
                .set_frontier(user_block.identifier(), &raw_ub)
                .unwrap();
            let user_patch = user_overlay.into_sorted_patch();
            gen_ms
                .add_account_block_transaction(user_block.header(), Some(&user_patch))
                .unwrap();
            content_headers.push(user_block.header());

            // 2. Plasma contract fused-amount genesis block
            if fused_qsr.is_positive() {
                let mut plasma_overlay = FlatOverlay::for_nom(StateView::Empty);
                let mut plasma_block = AccountBlock {
                    version: 1,
                    chain_identifier: 1,
                    block_type: BLOCK_TYPE_GENESIS_RECEIVE,
                    address: PLASMA_CONTRACT,
                    height: 1,
                    ..Default::default()
                };
                {
                    let mut plasma_acc = AccountStore::new(PLASMA_CONTRACT, &mut plasma_overlay);
                    let mut storage = plasma_acc.storage_mut();
                    FusedAmount {
                        amount: fused_qsr,
                        beneficiary: user_addr,
                    }
                    .save(&mut storage)
                    .unwrap();
                }
                plasma_block.changes_hash = plasma_overlay.stream_changes_hash();
                plasma_block.hash = plasma_block.compute_hash();
                let raw_pb = plasma_block.serialize().unwrap();
                AccountStore::new(PLASMA_CONTRACT, &mut plasma_overlay)
                    .set_frontier(plasma_block.identifier(), &raw_pb)
                    .unwrap();
                let plasma_patch = plasma_overlay.into_sorted_patch();
                gen_ms
                    .add_account_block_transaction(plasma_block.header(), Some(&plasma_patch))
                    .unwrap();
                content_headers.push(plasma_block.header());
            }
        }
        let gen_changes_hash = gen_mom_overlay.stream_changes_hash();
        let gen_patch = gen_mom_overlay.into_sorted_patch();
        let mut genesis_mom = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            timestamp_unix: ts_unix,
            timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
            content: MomentumContent(content_headers),
            changes_hash: gen_changes_hash,
            ..Default::default()
        };
        genesis_mom.hash = genesis_mom.compute_hash();

        let scratch = ScratchDir::new("zenon-vm-sup").expect("scratch dir");
        let store =
            VersionedStore::open_mem(scratch.path(), StoreConfig::default()).expect("open_mem");
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis {
            chain_id: 1,
            tx: MomentumTransaction::new(genesis_mom.clone(), gen_patch),
            spork_address: params.spork_address,
            _scratch: scratch,
        });
        let chain = Chain::with_params(
            store,
            "supervisor-test",
            false,
            Some(genesis),
            Arc::clone(&params),
        );
        chain.init().unwrap();

        if active_sporks.is_empty() {
            return (chain, genesis_mom);
        }

        // Height-2 momentum activates the requested sporks in `SPORK_CONTRACT` storage with a
        // `SPORK_CONTRACT` content block so `ChainCache::extract_momentum_patch` and `SporkIndex`
        // enforce them at height 2.
        let mut m2_overlay = FlatOverlay::for_nom(StateView::Empty);
        let mut spork_blk = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_GENESIS_RECEIVE,
            address: SPORK_CONTRACT,
            height: 1,
            ..Default::default()
        };
        {
            let mut spork_overlay = FlatOverlay::for_nom(StateView::Empty);
            {
                let mut spork_acc = AccountStore::new(SPORK_CONTRACT, &mut spork_overlay);
                let mut spork_storage = spork_acc.storage_mut();
                for &id in active_sporks {
                    Spork {
                        id,
                        name: GoString::from("test-spork"),
                        description: GoString::from("test"),
                        activated: true,
                        enforcement_height: 2,
                    }
                    .save(&mut spork_storage)
                    .unwrap();
                }
            }
            spork_blk.changes_hash = spork_overlay.stream_changes_hash();
            spork_blk.hash = spork_blk.compute_hash();
            let raw_sb = spork_blk.serialize().unwrap();
            AccountStore::new(SPORK_CONTRACT, &mut spork_overlay)
                .set_frontier(spork_blk.identifier(), &raw_sb)
                .unwrap();
            let spork_patch = spork_overlay.into_sorted_patch();
            let mut m2_ms = MomentumStore::with_params(None, &mut m2_overlay, Arc::clone(&params));
            m2_ms
                .add_account_block_transaction(spork_blk.header(), Some(&spork_patch))
                .unwrap();
        }
        let m2_changes_hash = m2_overlay.stream_changes_hash();
        let m2_patch = m2_overlay.into_sorted_patch();
        let mut m2 = NomMomentum {
            version: 1,
            chain_identifier: 1,
            previous_hash: genesis_mom.hash,
            height: 2,
            timestamp_unix: ts_unix + 10,
            timestamp: Some(unix_secs_to_system_time((ts_unix + 10) as i64)),
            content: MomentumContent(vec![spork_blk.header()]),
            changes_hash: m2_changes_hash,
            ..Default::default()
        };
        m2.hash = m2.compute_hash();
        {
            let guard = chain.acquire_insert("activate-sporks");
            chain
                .add_momentum_transaction(&guard, MomentumTransaction::new(m2.clone(), m2_patch))
                .unwrap();
        }
        (chain, m2)
    }

    /// Executes `send` and confirms it in the momentum after `frontier`.
    fn confirm(
        s: &Supervisor,
        chain: &Arc<Chain>,
        frontier: &NomMomentum,
        send: &mut AccountBlock,
    ) -> HashHeight {
        let send_tx = s.apply_block(send).expect("valid send");
        {
            let guard = chain.acquire_insert("stage-send");
            chain
                .add_account_block_transaction(&guard, send_tx)
                .unwrap();
        }

        let timestamp_unix = frontier.timestamp_unix + 10;
        let mut momentum = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: frontier.height + 1,
            previous_hash: frontier.hash,
            timestamp_unix,
            timestamp: Some(unix_secs_to_system_time(timestamp_unix as i64)),
            content: MomentumContent(vec![send.header()]),
            ..Default::default()
        };
        let changes = s
            .with_momentum_context(&momentum, |ctx| {
                MomentumVm::new(ctx).apply_momentum(&**chain, &momentum)?;
                Ok((ctx.changes_hash(), ctx.changes()))
            })
            .expect("apply the momentum that confirms the send");
        momentum.changes_hash = changes.0;
        momentum.hash = momentum.compute_hash();
        let identifier = momentum.identifier();
        let guard = chain.acquire_insert("confirm-send");
        chain
            .add_momentum_transaction(&guard, MomentumTransaction::new(momentum, changes.1))
            .unwrap();
        identifier
    }

    /// A fault of this node, which is neither a verdict on the block nor a failure of the VM.
    fn assert_local_fault(err: &VmExecError) {
        assert!(!err.is_vm_run_panic(), "blamed on the VM: {err:?}");
        assert!(!err.is_revert(), "blamed on the block: {err:?}");
        assert!(
            err.to_string()
                .starts_with("internal error while verifying - "),
            "got {err}"
        );
    }

    /// Port of Go `vm/supervisor_test.go::TestGenerateFromTemplate_NilAccountStoreRecover`, with
    /// what go-zenon-v1 `Supervisor.ApplyBlock` says about a previous block that is not there.
    #[test]
    fn generate_from_template_nil_account_store_is_previous_missing() {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let s = new_supervisor_with_params(Some(chain), None, params);
        // There is no block `previous_hash` at height 2.
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PILLAR_CONTRACT,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: Hash::from_hex(
                "02aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb901",
            )
            .unwrap(),
            height: 3,
            ..Default::default()
        };

        let err = s.generate_from_template(&mut template, None).unwrap_err();
        assert!(
            matches!(err, VmExecError::Verifier(VerifierError::AbPreviousMissing)),
            "got {err:?}"
        );
    }

    /// Port of Go `vm/supervisor_test.go::TestGenerateFromTemplate_NilCacheStoreRecover`. The
    /// error is internal, as in go-zenon-v1.
    #[test]
    fn generate_from_template_nil_cache_store_is_an_internal_error() {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, _) = build_funded_chain(
            user_addr,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let s = new_supervisor_with_params(Some(chain), None, params);
        // Unknown `momentum_acknowledged` -> `get_cache_store` returns `None`.
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PILLAR_CONTRACT,
            momentum_acknowledged: HashHeight::new(Hash::new(b"missing-ma"), 999),
            ..Default::default()
        };

        let err = s.generate_from_template(&mut template, None).unwrap_err();
        assert_local_fault(&err);
    }

    /// A snapshot this node can't open is its own fault in every VM context (go-zenon-v1
    /// `ErrHistoricalMomentumStoreUnavailable`). That an account has no block `previous` says
    /// something about the block instead (`ErrABPreviousMissing`, `Supervisor.ApplyBlock`).
    #[test]
    fn missing_snapshots_are_internal_errors() {
        let user = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let frontier = frontier.identifier();
        let account = chain.get_frontier_account_store(user).identifier().unwrap();
        let s = new_supervisor_with_params(Some(chain), None, params);
        let unknown = HashHeight::new(Hash::new(b"unknown"), 7);

        let err = s
            .with_user_block_context_for(user, account, unknown, |_| Ok(()))
            .unwrap_err();
        assert_local_fault(&err);
        for err in [
            s.with_user_block_context_for(user, unknown, frontier, |_| Ok(())),
            s.with_embedded_block_context_for(PILLAR_CONTRACT, unknown, frontier, |_| Ok(())),
        ] {
            assert!(
                matches!(
                    err,
                    Err(VmExecError::Verifier(VerifierError::AbPreviousMissing))
                ),
                "got {err:?}"
            );
        }
        // The last one fails because this supervisor has no consensus.
        for (previous, acknowledged) in [(HashHeight::ZERO, unknown), (HashHeight::ZERO, frontier)]
        {
            let err =
                s.with_embedded_block_context_for(PILLAR_CONTRACT, previous, acknowledged, |_| {
                    Ok(())
                })
                .unwrap_err();
            assert_local_fault(&err);
        }
        let err = s
            .with_momentum_context_for(unknown, |_| Ok(()))
            .unwrap_err();
        assert_local_fault(&err);
    }

    /// A stopped chain has no snapshots left. It must not make a block or a momentum look
    /// invalid.
    #[test]
    fn a_stopped_chain_is_an_internal_error() {
        let user = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let previous = chain.get_frontier_account_store(user).identifier().unwrap();
        let s = new_supervisor_with_params(Some(Arc::clone(&chain)), None, params);
        chain.stop().unwrap();

        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: user,
            to_address: user,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: previous.hash,
            height: previous.height + 1,
            ..Default::default()
        };
        assert_local_fault(&s.apply_block(&mut block).unwrap_err());
        assert_local_fault(&s.account_store_for(user, previous).err().unwrap());

        let detailed = DetailedMomentum {
            momentum: NomMomentum {
                previous_hash: frontier.hash,
                height: frontier.height + 1,
                ..Default::default()
            },
            account_blocks: Vec::new(),
        };
        assert_local_fault(&s.verify_momentum(&detailed).unwrap_err());
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestNewEmbeddedBlockContext_ReusesMomentumStoreForPillarReader`.
    #[test]
    fn new_embedded_block_context_reuses_momentum_store_for_pillar_reader() {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let cs: Arc<dyn Consensus> =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params));
        let s = new_supervisor_with_params(Some(chain), Some(cs), params);

        let block = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            momentum_acknowledged: frontier.identifier(),
            height: 1,
            ..Default::default()
        };
        s.with_embedded_block_context(&block, |ctx| {
            let fm = ctx.get_frontier_momentum()?.unwrap();
            assert_eq!(fm.identifier(), frontier.identifier());
            assert_eq!(ctx.address(), PILLAR_CONTRACT);
            Ok(())
        })
        .unwrap();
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

    // === Panics at the supervisor boundaries (`docs/DEAL_WITH_ERR_LEDGER.md` §2.2) ===

    struct PanickingVerifier;

    impl crate::verifier::AccountBlockVerifier for PanickingVerifier {
        fn account_block(&self, _: &AccountBlock) -> Result<(), VerifierError> {
            panic!("injected verifier panic")
        }
        fn account_block_in_momentum(&self, _: &AccountBlock) -> Result<(), VerifierError> {
            panic!("injected verifier in-momentum panic")
        }
        fn account_block_transaction(
            &self,
            _: &AccountBlockTransaction,
        ) -> Result<(), VerifierError> {
            panic!("injected verifier tx panic")
        }
        fn account_block_transaction_in_momentum(
            &self,
            _: &AccountBlockTransaction,
            _: u64,
        ) -> Result<(), VerifierError> {
            panic!("injected verifier tx-in-momentum panic")
        }
    }

    impl crate::verifier::MomentumVerifier for PanickingVerifier {
        fn momentum(&self, _: &DetailedMomentum) -> Result<(), VerifierError> {
            panic!("injected momentum verifier panic")
        }
        fn momentum_transaction(&self, _: &MomentumTransaction) -> Result<(), VerifierError> {
            panic!("injected momentum tx verifier panic")
        }
    }

    impl Verifier for PanickingVerifier {}

    /// Panics in the middle of the VM, when a contract asks for the epoch.
    struct PanickingEpochs;

    impl PillarReader for PanickingEpochs {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            panic!("injected epoch panic")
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

    impl ConsensusVerifier for PanickingEpochs {
        fn verify_momentum_producer(&self, _: &NomMomentum) -> Result<bool, ConsensusError> {
            Ok(true)
        }
        fn verify_momentum_producer_at(
            &self,
            _: HashHeight,
            _: &NomMomentum,
        ) -> Result<bool, ConsensusError> {
            Ok(true)
        }
    }

    impl Consensus for PanickingEpochs {
        fn init(&self) -> Result<(), ConsensusError> {
            Ok(())
        }
        fn start(&self) -> Result<(), ConsensusError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), ConsensusError> {
            Ok(())
        }
        fn get_momentum_producer(&self, _: SystemTime) -> Result<Address, ConsensusError> {
            Ok(Address::ZERO)
        }
        fn slot_at(&self, _: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
            Ok(None)
        }
        fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
            Arc::new(Self)
        }
        fn fixed_pillar_reader(&self, _: HashHeight) -> Arc<dyn PillarReader> {
            Arc::new(Self)
        }
        fn fixed_pillar_reader_for_store(
            &self,
            _: Option<Arc<dyn ConsensusMomentumStore>>,
        ) -> Arc<dyn PillarReader> {
            Arc::new(Self)
        }
    }

    /// Where a panic is met, and the panic if it ends the node. Only one of the VM does not.
    const BOUNDARIES: [(&str, Option<&str>); 13] = [
        (
            "#1 verify_block_in_momentum",
            Some("injected verifier in-momentum panic"),
        ),
        (
            "#2 verify_momentum",
            Some("injected momentum verifier panic"),
        ),
        (
            "#2 apply_verified_momentum",
            Some("injected momentum tx verifier panic"),
        ),
        (
            "#3 generate_from_template, set-up",
            Some("supervisor has no chain"),
        ),
        (
            "#3 generate_from_template, check",
            Some("injected verifier panic"),
        ),
        ("#3 generate_from_template, VM", None),
        (
            "#4 generate_auto_receive, check",
            Some("injected verifier panic"),
        ),
        ("#4 generate_auto_receive, VM", None),
        (
            "#5 generate_momentum",
            Some("injected momentum verifier panic"),
        ),
        (
            "#6 generate_genesis_momentum_with_patches",
            Some("injected genesis patch lookup panic"),
        ),
        ("#7 apply_block, check", Some("injected verifier panic")),
        (
            "#7 apply_block_in_momentum, check",
            Some("injected verifier in-momentum panic"),
        ),
        ("#7 apply_block_in_momentum, VM", None),
    ];

    /// Meets a panic at one of the [`BOUNDARIES`].
    fn panic_at(boundary: &str) -> VmResult<()> {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams {
            update_min_num_momentums: 1,
            ..Default::default()
        });
        let (chain, genesis) = build_funded_chain(
            user_addr,
            U256::from_u64(1_000),
            U256::ZERO,
            I512::from_u64(5_000 * DECIMALS as u64),
            &[],
            Arc::clone(&params),
        );
        let previous = chain
            .get_frontier_account_store(user_addr)
            .identifier()
            .unwrap();
        let mut s = new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::new(PanickingEpochs)),
            params,
        );
        s.verifier = Some(Arc::new(CountingTxVerifier::new()));

        // The stake contract asks for the epoch when it receives this.
        let mut send = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: STAKE_CONTRACT,
            momentum_acknowledged: genesis.identifier(),
            previous_hash: previous.hash,
            height: 2,
            data: ABI_STAKE.pack_method_panic(UPDATE_METHOD_NAME, &[]),
            fused_plasma: MAX_PLASMA_FOR_ACCOUNT_BLOCK.min(MAX_FUSION_PLASMA_FOR_ACCOUNT),
            ..Default::default()
        };
        send.hash = send.compute_hash();
        let frontier = confirm(&s, &chain, &genesis, &mut send);
        let mut receive = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: STAKE_CONTRACT,
            from_block_hash: send.hash,
            momentum_acknowledged: frontier,
            height: 1,
            ..Default::default()
        };
        if !boundary.ends_with(", VM") {
            s.verifier = Some(Arc::new(PanickingVerifier));
        }

        let mut momentum = DetailedMomentum {
            momentum: NomMomentum {
                version: 1,
                height: frontier.height + 1,
                previous_hash: frontier.hash,
                ..Default::default()
            },
            account_blocks: Vec::new(),
        };
        match boundary {
            "#1 verify_block_in_momentum" => s.verify_block_in_momentum(&receive, 2),
            "#2 verify_momentum" => s.verify_momentum(&momentum),
            "#2 apply_verified_momentum" => s.apply_verified_momentum(&momentum, None).map(drop),
            "#3 generate_from_template, set-up" => new_supervisor(None, None)
                .generate_from_template(&mut receive, None)
                .map(drop),
            "#3 generate_from_template, check" | "#3 generate_from_template, VM" => {
                s.generate_from_template(&mut receive, None).map(drop)
            }
            "#4 generate_auto_receive, check" | "#4 generate_auto_receive, VM" => {
                s.generate_auto_receive(&send).map(drop)
            }
            "#5 generate_momentum" => s.generate_momentum(&mut momentum, None).map(drop),
            "#6 generate_genesis_momentum_with_patches" => {
                let mut genesis = NomMomentum {
                    height: 1,
                    content: MomentumContent(vec![send.header()]),
                    ..Default::default()
                };
                s.generate_genesis_momentum_with_patches(&mut genesis, |_, _| {
                    panic!("injected genesis patch lookup panic")
                })
                .map(drop)
            }
            "#7 apply_block, check" => s.apply_block(&mut receive).map(drop),
            "#7 apply_block_in_momentum, check" | "#7 apply_block_in_momentum, VM" => {
                s.apply_block_in_momentum(&mut receive, 3).map(drop)
            }
            _ => unreachable!("{boundary}"),
        }
    }

    /// The panic of the VM is always `VmRunPanic`, never a refund or a bad hash.
    #[track_caller]
    fn assert_vm_run_panic(result: VmResult<()>, boundary: &str) {
        let err = result.expect_err(boundary);
        assert!(err.is_vm_run_panic(), "{boundary}: {err:?}");
        assert!(
            err.to_string().contains("injected epoch panic"),
            "{boundary}: {err:?}"
        );
        assert!(err.is_vm_error(VmError::VmRunPanic), "{boundary}: {err:?}");
        assert!(!err.is_revert(), "{boundary}: {err:?}");
        assert!(!err.is_fatal_store(), "{boundary}: {err:?}");
        assert!(
            !err.is_vm_error(VmError::AutoReceiveHashMismatch),
            "{boundary}: {err:?}"
        );
    }

    /// The boundary to panic at, in a process in which a panic that nobody recovers is the end.
    const PANIC_AT: &str = "ZENON_TEST_PANIC_AT";

    /// go-zenon-v1 recovers a panic of the VM only (`runSafe`).
    #[test]
    fn only_a_panic_of_the_vm_is_recovered() {
        if let Ok(boundary) = std::env::var(PANIC_AT) {
            zenon_common::logs::log_panics(|_, write| {
                write(true);
                std::process::exit(42)
            });
            let recovered = panic_at(&boundary).is_err_and(|err| err.is_vm_run_panic());
            std::process::exit(i32::from(!recovered));
        }
        for (boundary, _) in BOUNDARIES.iter().filter(|(_, fatal)| fatal.is_none()) {
            assert_vm_run_panic(panic_at(boundary), boundary);
        }
        let name = "only_a_panic_of_the_vm_is_recovered";
        let children = BOUNDARIES.map(|(boundary, fatal)| {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("supervisor::tests::{name}"),
                    "--nocapture",
                ])
                .env(PANIC_AT, boundary)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            (boundary, fatal, child)
        });
        for (boundary, fatal, child) in children {
            let out = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !stderr.contains(" panicked at "),
                "{boundary}: without the hook: {stderr}"
            );
            match fatal {
                Some(panic) => {
                    assert_eq!(out.status.code(), Some(42), "{boundary}: {stderr}");
                    assert!(stderr.contains(panic), "{boundary}: {stderr}");
                }
                None => assert!(out.status.success(), "{boundary}: {stderr}"),
            }
        }
    }

    /// go-zenon-v1 bounds the blocks of a version 2 momentum again as executed, with the plasma
    /// that the bound before execution leaves out.
    #[test]
    fn apply_verified_momentum_bounds_executed_blocks() {
        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            U256::from_u64(1_000),
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let s = new_supervisor_with_params(Some(chain), None, params);
        let mut detailed = DetailedMomentum {
            momentum: NomMomentum {
                version: 2,
                height: frontier.height + 1,
                previous_hash: frontier.hash,
                ..Default::default()
            },
            account_blocks: vec![AccountBlock {
                data: vec![0; verifier::MAX_MOMENTUM_CONTENT_BYTES],
                ..Default::default()
            }],
        };
        let mut verdict = |version| {
            detailed.momentum.version = version;
            match s.apply_verified_momentum(&detailed, None) {
                Err(VmExecError::Verifier(err)) => err,
                other => panic!("version {version}: {other:?}"),
            }
        };
        assert_eq!(
            verdict(2),
            verifier::uncommitted_body_error(VerifierError::MContentTooBig)
        );
        assert_eq!(verdict(1), VerifierError::MChangesHashInvalid);
    }

    // === 1:1 port of Go `vm/supervisor_test.go::TestApplyBlock_VerifiesTransactionOnce`
    //     and `TestApplyBlock_RejectsRePackedEmbeddedData` ===

    struct CountingTxVerifier {
        block_calls: AtomicUsize,
        block_in_momentum_calls: AtomicUsize,
        tx_calls: AtomicUsize,
        tx_in_momentum_calls: AtomicUsize,
        last_total_plasma: Mutex<u64>,
        last_has_changes: Mutex<bool>,
    }

    impl CountingTxVerifier {
        fn new() -> Self {
            Self {
                block_calls: AtomicUsize::new(0),
                block_in_momentum_calls: AtomicUsize::new(0),
                tx_calls: AtomicUsize::new(0),
                tx_in_momentum_calls: AtomicUsize::new(0),
                last_total_plasma: Mutex::new(0),
                last_has_changes: Mutex::new(false),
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
            *self.last_total_plasma.lock().unwrap() = tx.block.total_plasma;
            *self.last_has_changes.lock().unwrap() = tx.changes.is_some();
            Ok(())
        }
        fn account_block_transaction_in_momentum(
            &self,
            tx: &AccountBlockTransaction,
            _: u64,
        ) -> Result<(), VerifierError> {
            self.tx_in_momentum_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_total_plasma.lock().unwrap() = tx.block.total_plasma;
            *self.last_has_changes.lock().unwrap() = tx.changes.is_some();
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
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};

        let user_addr = Address::parse("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let ten_fuse = FUSE_MIN_AMOUNT.checked_mul_u64(10).unwrap();
        let (chain, frontier) = build_funded_chain(
            user_addr,
            U256::ZERO,
            ten_fuse,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let prev_block = chain
            .get_frontier_account_store(user_addr)
            .frontier()
            .unwrap()
            .unwrap();

        let counting = Arc::new(CountingTxVerifier::new());
        let mut s = new_supervisor_with_params(Some(chain), None, params);
        s.verifier = Some(Arc::clone(&counting) as Arc<dyn Verifier>);

        let new_user_send = || AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: user_addr,
            amount: WireInt::ZERO,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: prev_block.hash,
            height: 2,
            difficulty: ACCOUNT_BLOCK_BASE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };

        // ApplyBlock (sign_func == None): verifies once pre-VM
        let tx = s.apply_block(&mut new_user_send()).unwrap();
        assert_eq!(counting.block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.block_in_momentum_calls.load(Ordering::SeqCst), 0);
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*counting.last_total_plasma.lock().unwrap(), 0);
        assert!(tx.block.total_plasma > 0 && tx.changes.is_some());

        // ApplyBlockInMomentum (sign_func == None): verifies once pre-VM
        let tx = s.apply_block_in_momentum(&mut new_user_send(), 10).unwrap();
        assert_eq!(counting.block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.block_in_momentum_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting.tx_in_momentum_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*counting.last_total_plasma.lock().unwrap(), 0);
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
        assert!(*counting.last_has_changes.lock().unwrap());
        assert!(!tx.block.signature.is_empty());

        // Canonical embedded Fuse: ValidateSendBlock returns Canonical -> 1 tx verify
        counting.tx_calls.store(0, Ordering::SeqCst);
        let fuse_data = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user_addr.into()]);
        let mut canonical_fuse = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: WireInt::from_u256(FUSE_MIN_AMOUNT),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: prev_block.hash,
            height: 2,
            data: fuse_data.clone(),
            difficulty: EMBEDDED_SIMPLE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };
        s.apply_block(&mut canonical_fuse).unwrap();
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 1);

        // Trailing-byte embedded Fuse: ValidateSendBlock returns Normalized -> 2 tx verifications
        counting.tx_calls.store(0, Ordering::SeqCst);
        let mut trailing_data = fuse_data;
        trailing_data.push(0x00);
        let mut trailing_fuse = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: WireInt::from_u256(FUSE_MIN_AMOUNT),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: prev_block.hash,
            height: 2,
            data: trailing_data,
            difficulty: EMBEDDED_SIMPLE_PLASMA * POW_DIFFICULTY_PER_PLASMA,
            ..Default::default()
        };
        s.apply_block(&mut trailing_fuse).unwrap();
        assert_eq!(counting.tx_calls.load(Ordering::SeqCst), 2);
    }

    /// 1:1 port of Go `vm/supervisor_test.go::TestApplyBlock_RejectsRePackedEmbeddedData`.
    #[test]
    fn apply_block_rejects_repacked_embedded_data() {
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};

        let mut seed = [0u8; 32];
        seed[0] = 42;
        let pub_key = ed25519_public_key(&seed);
        let user_addr = ed25519_pubkey_to_address(&pub_key);

        let make_sup = |dynamic_plasma: bool| {
            let ten_fuse = FUSE_MIN_AMOUNT.checked_mul_u64(10).unwrap();
            let params = Arc::new(ProtocolParams::default());
            let sporks: Vec<Hash> = if dynamic_plasma {
                vec![params.spork_ids.dynamic_plasma.spork_id]
            } else {
                Vec::new()
            };
            let (chain, frontier) = build_funded_chain(
                user_addr,
                U256::ZERO,
                ten_fuse,
                I512::from_uint(ten_fuse.widen::<8>()),
                &sporks,
                Arc::clone(&params),
            );
            let prev = chain
                .get_frontier_account_store(user_addr)
                .frontier()
                .unwrap()
                .unwrap();
            let sup = new_supervisor_with_params(Some(chain), None, params);
            (sup, frontier, prev)
        };

        let canonical_fuse = ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[user_addr.into()]);
        let mut trailing_fuse = canonical_fuse.clone();
        trailing_fuse.push(0x00);
        let mut non_canonical_pad_fuse = canonical_fuse.clone();
        non_canonical_pad_fuse[4] = 0x01;

        let make_signed = |frontier: &NomMomentum, prev: &AccountBlock, data: &[u8]| {
            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: user_addr,
                to_address: PLASMA_CONTRACT,
                amount: WireInt::from_u256(FUSE_MIN_AMOUNT),
                token_standard: QSR_TOKEN_STANDARD,
                momentum_acknowledged: frontier.identifier(),
                previous_hash: prev.hash,
                height: 2,
                data: data.to_vec(),
                fused_plasma: EMBEDDED_SIMPLE_PLASMA + (data.len() as u64) * AB_BYTE_DATA_PLASMA,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b.public_key = pub_key.to_vec();
            b.signature = ed25519_sign(&seed, b.hash.bytes()).to_vec();
            b
        };

        // 1. pre-DP trailing bytes -> AbHashInvalid (ApplyBlock)
        let (sup, frontier, prev) = make_sup(false);
        let err = sup
            .apply_block(&mut make_signed(&frontier, &prev, &trailing_fuse))
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 2. pre-DP trailing bytes -> AbHashInvalid (ApplyBlockInMomentum)
        let (sup, frontier, prev) = make_sup(false);
        let err = sup
            .apply_block_in_momentum(&mut make_signed(&frontier, &prev, &trailing_fuse), 10)
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 3. pre-DP canonical -> accepted
        let (sup, frontier, prev) = make_sup(false);
        let tx = sup
            .apply_block(&mut make_signed(&frontier, &prev, &canonical_fuse))
            .unwrap();
        assert_eq!(tx.block.compute_hash(), tx.block.hash);

        // 4. post-DP trailing bytes -> AbDataTrailingBytes
        let (sup, frontier, prev) = make_sup(true);
        let err = sup
            .apply_block(&mut make_signed(&frontier, &prev, &trailing_fuse))
            .unwrap_err();
        assert!(err.is_vm_error(VmError::AbDataTrailingBytes));

        // 5. post-DP non-canonical padding -> AbHashInvalid
        let (sup, frontier, prev) = make_sup(true);
        let err = sup
            .apply_block(&mut make_signed(&frontier, &prev, &non_canonical_pad_fuse))
            .unwrap_err();
        assert_eq!(err.as_verifier_error(), Some(&VerifierError::AbHashInvalid));

        // 6. post-DP canonical -> accepted
        let (sup, frontier, prev) = make_sup(true);
        let tx = sup
            .apply_block(&mut make_signed(&frontier, &prev, &canonical_fuse))
            .unwrap();
        assert_eq!(tx.block.compute_hash(), tx.block.hash);
    }

    /// 1:1 port of Go `vm/supervisor_fuzz_test.go::FuzzApplyBlockEmbeddedRePackRejected`
    /// covering all 15 Go seed corpus inputs plus deterministic `WyRand` exploration across all
    /// 12 embedded contracts and all spork combinations.
    #[test]
    fn fuzz_apply_block_embedded_repack_rejected() {
        use zenon_abi::abi::AbiContract;
        use zenon_abi::definition::{
            ABI_ACCELERATOR, ABI_BRIDGE, ABI_HTLC, ABI_LIQUIDITY, ABI_PILLARS, ABI_PLASMA,
            ABI_PTLC, ABI_SENTINEL, ABI_SPORK, ABI_STAKE, ABI_SWAP, ABI_TOKEN,
            DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME, FUSE_METHOD_NAME, STAKE_METHOD_NAME,
        };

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
        let pub_key = ed25519_public_key(&seed);
        let user_addr = ed25519_pubkey_to_address(&pub_key);
        let params = Arc::new(ProtocolParams::alphanet().with_spork_address(Some(user_addr)));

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

        let fuse_min_u64 = FUSE_MIN_AMOUNT.low_u64();
        let stake_min_u64 = STAKE_MIN_AMOUNT.low_u64();
        let generous_balance = U256::from_u128(1_000_000u128 * (DECIMALS as u128));
        let fused_qsr =
            I512::from_uint(U256::from_u128(5_000u128 * (DECIMALS as u128)).widen::<8>());
        let fused_plasma = MAX_PLASMA_FOR_ACCOUNT_BLOCK.min(MAX_FUSION_PLASMA_FOR_ACCOUNT);

        // Pre-build one chain per 5-bit spork combination (32 chains total) so 271 cases run fast.
        let chains: Vec<(Supervisor, NomMomentum, AccountBlock)> = (0u8..32)
            .map(|bits| {
                let mut sporks = Vec::new();
                if bits & 0x01 != 0 {
                    sporks.push(params.spork_ids.dynamic_plasma.spork_id);
                }
                if bits & 0x02 != 0 {
                    sporks.push(params.spork_ids.accelerator.spork_id);
                }
                if bits & 0x04 != 0 {
                    sporks.push(params.spork_ids.bridge_and_liquidity.spork_id);
                }
                if bits & 0x08 != 0 {
                    sporks.push(params.spork_ids.htlc.spork_id);
                }
                if bits & 0x10 != 0 {
                    sporks.push(params.spork_ids.ptlc.spork_id);
                }
                let (chain, frontier) = build_funded_chain(
                    user_addr,
                    generous_balance,
                    generous_balance,
                    fused_qsr,
                    &sporks,
                    Arc::clone(&params),
                );
                let prev = chain
                    .get_frontier_account_store(user_addr)
                    .frontier()
                    .unwrap()
                    .unwrap();
                let sup = new_supervisor_with_params(Some(chain), None, Arc::clone(&params));
                (sup, frontier, prev)
            })
            .collect();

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
                0 => (ZNN_TOKEN_STANDARD, WireInt::from_u64(amount_units)),
                1 => (QSR_TOKEN_STANDARD, WireInt::from_u64(amount_units)),
                _ => (ZenonTokenStandard::ZERO, WireInt::ZERO),
            };

            let (s, frontier, prev) = &chains[(spork_flags & 0x1f) as usize];

            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                address: user_addr,
                to_address: *target_addr,
                amount,
                token_standard: zts,
                momentum_acknowledged: frontier.identifier(),
                previous_hash: prev.hash,
                height: 2,
                data,
                fused_plasma,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            b.public_key = pub_key.to_vec();
            b.signature = ed25519_sign(&seed, b.hash.bytes()).to_vec();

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
        let mut rng = WyRand::from_seed(0x5A45_4E4F_4E5F_564Du64);
        for _ in 0..256 {
            let ci = (rng.next_u64() & 0xff) as u8;
            let mi = (rng.next_u64() & 0xff) as u8;
            let sf = (rng.next_u64() % 64) as u8;
            let tc = (rng.next_u64() & 0xff) as u8;
            let amt = rng.next_u64();
            let len = (rng.next_u64() % 256) as usize;
            let mut payload = vec![0u8; len];
            rng.fill_bytes(&mut payload);
            check_one(ci, mi, sf, tc, amt, &payload);
        }
    }

    #[test]
    fn preverified_normalized_calldata_discards_stale_flags_and_rejects_hash_invalid() {
        use zenon_abi::abi::AbiValue;
        use zenon_abi::constants::{
            DECIMALS, FUSE_MIN_AMOUNT, MAX_FUSION_PLASMA_FOR_ACCOUNT, MAX_PLASMA_FOR_ACCOUNT_BLOCK,
        };
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};

        let seed = [0x41u8; 32];
        let pub_key = ed25519_public_key(&seed);
        let user_addr = ed25519_pubkey_to_address(&pub_key);
        let params = Arc::new(ProtocolParams::default());
        let generous = U256::from_u128(1_000_000u128 * (DECIMALS as u128));
        let fused_qsr =
            I512::from_uint(U256::from_u128(5_000u128 * (DECIMALS as u128)).widen::<8>());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            generous,
            generous,
            fused_qsr,
            &[],
            Arc::clone(&params),
        );
        let prev = chain
            .get_frontier_account_store(user_addr)
            .frontier()
            .unwrap()
            .unwrap();
        let s = new_supervisor_with_params(Some(chain), None, params);

        let mut fuse_trail =
            ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[AbiValue::Address(user_addr)]);
        fuse_trail.push(0x00);

        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: WireInt::from_u256(FUSE_MIN_AMOUNT),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: prev.hash,
            height: 2,
            data: fuse_trail,
            fused_plasma: MAX_PLASMA_FOR_ACCOUNT_BLOCK.min(MAX_FUSION_PLASMA_FOR_ACCOUNT),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        block.public_key = pub_key.to_vec();
        block.signature = ed25519_sign(&seed, block.hash.bytes()).to_vec();

        // Pre-verify BEFORE pre-DP calldata normalization strips the trailing byte: flags record
        // `HASH_OK | ED25519_SIG_OK`, which become stale once `Vm::apply_send` normalizes `data`.
        let flags = crate::verifier::preverify_account_block(&block);
        let err = s
            .apply_block_in_momentum_with_preverified(&mut block, 10, Some(flags))
            .unwrap_err();
        assert!(
            matches!(
                err,
                VmExecError::Verifier(crate::verifier::VerifierError::AbHashInvalid)
            ),
            "expected AbHashInvalid after stale preverified flags discarded, got: {err}"
        );
    }

    #[test]
    fn preverified_contract_receive_rules_enforced_from_their_own_height() {
        use zenon_abi::abi::AbiValue;
        use zenon_abi::constants::{
            DECIMALS, FUSE_MIN_AMOUNT, MAX_FUSION_PLASMA_FOR_ACCOUNT, MAX_PLASMA_FOR_ACCOUNT_BLOCK,
        };
        use zenon_abi::definition::{ABI_PLASMA, FUSE_METHOD_NAME};

        let seed = [0x42u8; 32];
        let pub_key = ed25519_public_key(&seed);
        let user_addr = ed25519_pubkey_to_address(&pub_key);
        let params = Arc::new(ProtocolParams {
            contract_receive_rules_enforcement_height: 100,
            ..Default::default()
        });

        let generous = U256::from_u128(1_000_000u128 * (DECIMALS as u128));
        let fused_qsr =
            I512::from_uint(U256::from_u128(5_000u128 * (DECIMALS as u128)).widen::<8>());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            generous,
            generous,
            fused_qsr,
            &[],
            Arc::clone(&params),
        );
        let prev = chain
            .get_frontier_account_store(user_addr)
            .frontier()
            .unwrap()
            .unwrap();
        let cs: Arc<dyn Consensus> =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params));
        let s = new_supervisor_with_params(Some(Arc::clone(&chain)), Some(cs), Arc::clone(&params));

        // 1. Execute and confirm a valid user send to PLASMA_CONTRACT in momentum 2.
        let mut send = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: user_addr,
            to_address: PLASMA_CONTRACT,
            amount: WireInt::from_u256(FUSE_MIN_AMOUNT),
            token_standard: QSR_TOKEN_STANDARD,
            momentum_acknowledged: frontier.identifier(),
            previous_hash: prev.hash,
            height: 2,
            data: ABI_PLASMA.pack_method_panic(FUSE_METHOD_NAME, &[AbiValue::Address(user_addr)]),
            fused_plasma: MAX_PLASMA_FOR_ACCOUNT_BLOCK.min(MAX_FUSION_PLASMA_FOR_ACCOUNT),
            ..Default::default()
        };
        send.hash = send.compute_hash();
        send.public_key = pub_key.to_vec();
        send.signature = ed25519_sign(&seed, send.hash.bytes()).to_vec();
        confirm(&s, &chain, &frontier, &mut send);

        // 2. Generate canonical auto-receive, then set non-zero `base_plasma` (forbidden iff
        //    `contract_receive_rules` is active at `momentum_height >= 100`).
        let auto_tx = s
            .generate_auto_receive(&send)
            .expect("auto receive for confirmed Fuse send");
        let mut recv = auto_tx.transaction.block;
        recv.base_plasma = 1;
        recv.hash = recv.compute_hash();
        let flags = crate::verifier::preverify_account_block(&recv);

        // At the rule height (100): MUST reject with `AbPlasmaMustBeZero`.
        let err_at_100 = s
            .apply_block_in_momentum_with_preverified(&mut recv.clone(), 100, Some(flags))
            .unwrap_err();
        assert!(
            matches!(
                err_at_100,
                VmExecError::Verifier(crate::verifier::VerifierError::AbPlasmaMustBeZero)
            ),
            "expected AbPlasmaMustBeZero at height 100, got: {err_at_100}"
        );

        // Below the rule height (99): `contract_receive_rules` is false -> accepted.
        let ok_at_99 = s
            .apply_block_in_momentum_with_preverified(&mut recv, 99, Some(flags))
            .expect("non-zero base_plasma on contract receive allowed below the rule height");
        assert_eq!(ok_at_99.block.base_plasma, 1);
    }

    #[test]
    fn preverified_apply_momentum_rejects_invalid_momentum_transaction() {
        let seed = [0x43u8; 32];
        let pub_key = ed25519_public_key(&seed);
        let user_addr = ed25519_pubkey_to_address(&pub_key);
        let params = Arc::new(ProtocolParams::default());
        let (chain, frontier) = build_funded_chain(
            user_addr,
            U256::ZERO,
            U256::ZERO,
            I512::ZERO,
            &[],
            Arc::clone(&params),
        );
        let cs: Arc<dyn Consensus> =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params));
        let s = new_supervisor_with_params(Some(chain), Some(cs), params);

        let ts2 = frontier.timestamp_unix + 10;
        let mut bad_mom = NomMomentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            previous_hash: frontier.hash,
            timestamp_unix: ts2,
            timestamp: Some(unix_secs_to_system_time(ts2 as i64)),
            changes_hash: Hash::new(b"tampered-changes-hash"),
            ..Default::default()
        };
        bad_mom.hash = bad_mom.compute_hash();
        bad_mom.public_key = pub_key.to_vec();
        bad_mom.signature = ed25519_sign(&seed, bad_mom.hash.bytes()).to_vec();

        let pv = crate::verifier::PreverifiedMomentum::preverify(DetailedMomentum::new(
            bad_mom,
            Vec::new(),
        ));
        let err = s.apply_momentum_with_preverified(&pv).unwrap_err();
        assert!(
            matches!(
                err,
                VmExecError::Verifier(crate::verifier::VerifierError::MChangesHashInvalid)
            ),
            "expected MChangesHashInvalid from momentum_transaction_with_preverified, got: {err}"
        );
    }
}
