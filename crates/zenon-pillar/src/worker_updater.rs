//! Embedded-contract `Update` block production and Dynamic Plasma pricing
//! (`pillar/worker_updater.go`).

use std::sync::Arc;

use zenon_abi::constants::{VmError, MAX_PLASMA_FOR_ACCOUNT_BLOCK};
use zenon_abi::definition::{ABI_COMMON, UPDATE_METHOD_NAME};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{
    AdmissionTicket, AdmissionWaitPolicy, CacheReader, Chain, ChainError, Genesis,
    PoolAccountStore, PriceGrace,
};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::task::TaskResolver;
use zenon_common::types::{Address, HashHeight, ACCELERATOR_CONTRACT};
use zenon_common::{zinfo, zlog};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::{Consensus, ProducerEvent};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND};
use zenon_pow::dp::{MAX_FUSION_PLASMA_FOR_ACCOUNT, MIN_RESOURCE_PRICE, PRICE_SCALE_FACTOR};
use zenon_pow::DynamicPlasma;
use zenon_store::{FlatOverlay, StateView};
use zenon_vm::embedded::implementation::common::can_perform_update;
use zenon_vm::embedded::implementation::group_a::is_accelerator_running;
use zenon_vm::{
    available_plasma, available_plasma_v2, get_base_plasma_for_account_block, EmbeddedVmCtx,
    KvStateSnapshot, PlasmaVmCtx, VmExecError,
};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::worker::{into_dyn_momentum_store, DynMomentumStore, Worker};

/// The chain lookups the update pricing reads: frontier and historical account stores from the
/// account pool and cache stores from the chain cache (Go's `chain.Chain` methods used by
/// `worker.priceUpdate`).
pub(crate) trait UpdateChainView {
    fn frontier_account_store(&self, address: Address) -> PoolAccountStore;
    fn account_store(&self, address: Address, identifier: HashHeight) -> Option<PoolAccountStore>;
    fn cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheReader>>;
}

impl UpdateChainView for Chain {
    fn frontier_account_store(&self, address: Address) -> PoolAccountStore {
        self.get_frontier_account_store(address)
    }

    fn account_store(&self, address: Address, identifier: HashHeight) -> Option<PoolAccountStore> {
        self.get_account_store(address, identifier)
    }

    fn cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheReader>> {
        self.get_cache_store(identifier)
    }
}

/// Reports whether `contract` is due for an `Update` at `momentum_store`: the last one is long
/// enough ago, and the accelerator has its spork and is not over
/// (`ContractUpdater.contractNeedsUpdate`).
///
/// Runs the checks of the contracts in an embedded context over `contract`'s frontier account
/// store and `momentum_store`. The context's cache store and pillar reader are anchored at
/// `momentum_store` too; the checks read neither.
pub(crate) fn contract_needs_update(
    momentum_store: &DynMomentumStore,
    chain: &Chain,
    consensus: &dyn Consensus,
    contract: Address,
    params: &Arc<ProtocolParams>,
) -> Result<bool, PillarError> {
    let accelerator = contract == ACCELERATOR_CONTRACT;
    if accelerator && !momentum_store.is_spork_active(&params.spork_ids.accelerator)? {
        return Ok(false);
    }
    let account = chain.get_frontier_account_store(contract);
    let identifier = momentum_store.identifier()?;
    let cache_store = chain.get_cache_store(identifier).ok_or_else(|| {
        VmExecError::vm_panic(format!("can't find cacheStore for {identifier:?}"))
    })?;
    let consensus_store: Arc<dyn ConsensusMomentumStore> = Arc::new(momentum_store.clone());
    let pillar_reader = consensus.fixed_pillar_reader_for_store(Some(consensus_store));

    let base_snap = KvStateSnapshot::new(account.into_inner());
    let overlay = FlatOverlay::for_nom(StateView::Snapshot(&base_snap));
    let context = EmbeddedVmCtx::new(
        contract,
        overlay,
        momentum_store.clone(),
        cache_store,
        pillar_reader,
        Arc::clone(params),
    );
    let running = if accelerator {
        is_accelerator_running(&context)
    } else {
        Ok(())
    };
    let due = running.and_then(|()| can_perform_update(&context));
    match due.map_err(VmExecError::from) {
        Ok(()) => Ok(true),
        Err(err)
            if err.is_vm_error(VmError::AcceleratorEnded)
                || err.is_vm_error(VmError::UpdateTooRecent) =>
        {
            Ok(false)
        }
        Err(err) => Err(err.into()),
    }
}

/// Multiple of the fusion price floor paid by produced update blocks, so they stay valid
/// across a price rise (`updateFusionPriceHeadroom`).
pub(crate) const UPDATE_FUSION_PRICE_HEADROOM: u64 = 2;

/// Returns the pricing for update blocks acknowledging `momentum_store`, or `None` while
/// Dynamic Plasma is not in force there. The momentum it starts with says no prices yet, the
/// lowest ones count on top of it (`pow.ActivePrices`).
fn new_update_pricing<S: KvRead>(
    momentum_store: &MomentumStore<S>,
    params: &ProtocolParams,
) -> Result<Option<DynamicPlasma>, PillarError> {
    let active = momentum_store.is_spork_active(&params.spork_ids.dynamic_plasma)?;
    if !active {
        return Ok(None);
    }
    let frontier = momentum_store
        .get_frontier_momentum()?
        .ok_or_else(|| PillarError::Other("frontier momentum is missing".into()))?;
    let config = momentum_store.get_plasma_variables()?;
    Ok(Some(DynamicPlasma::new(&frontier, config)))
}

/// Returns the least fused plasma an update block of `base_plasma` has to pay, and what it pays
/// with `available` plasma: under Dynamic Plasma, where there is a `fusion_price`, twice as much
/// if possible (`pillar.ComputeUpdatePlasma`). It can't be made if it pays less than the least.
pub(crate) fn update_plasma(
    base_plasma: u64,
    fusion_price: Option<u64>,
    available: u64,
) -> (u64, u64) {
    let Some(fusion_price) = fusion_price else {
        let most = available.min(MAX_PLASMA_FOR_ACCOUNT_BLOCK);
        return (base_plasma, base_plasma.min(most));
    };
    let price = fusion_price.max(MIN_RESOURCE_PRICE);
    let floor =
        (u128::from(base_plasma) * u128::from(price)).div_ceil(u128::from(PRICE_SCALE_FACTOR));
    let floor = u64::try_from(floor).unwrap_or(u64::MAX);
    let most = available.min(MAX_FUSION_PLASMA_FOR_ACCOUNT);
    let wanted = floor.saturating_mul(UPDATE_FUSION_PRICE_HEADROOM);
    (floor, wanted.min(most))
}

/// Returns the ABI-packed `Update()` calldata (`definition.ABICommon.PackMethodPanic(
/// definition.UpdateMethodName)`).
pub(crate) fn update_calldata() -> Result<Vec<u8>, PillarError> {
    Ok(ABI_COMMON.pack_method(UPDATE_METHOD_NAME, &[])?)
}

/// Returns the unsigned `Update` call template from `producer` to `contract`
/// (`newUpdateTemplate`).
pub(crate) fn new_update_template(
    producer: Address,
    contract: Address,
) -> Result<AccountBlock, PillarError> {
    Ok(AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        address: producer,
        to_address: contract,
        data: update_calldata()?,
        ..Default::default()
    })
}

/// Reports whether `block` calls the `Update` method of one of the `updatable` contracts, given
/// the packed `Update()` calldata (`isCoinbaseUpdateBlock`).
pub(crate) fn is_update_block(
    block: &AccountBlock,
    updatable: &[Address],
    update_data: &[u8],
) -> bool {
    block.block_type == BLOCK_TYPE_USER_SEND
        && updatable.contains(&block.to_address)
        && block.data == update_data
}

/// Fills `template`'s place in the producer's chain, which is that of `replaced` when given, its
/// acknowledged momentum, and its fused plasma at `fusion_price` (`None` before Dynamic Plasma)
/// (`worker.priceUpdate`).
pub(crate) fn price_update<C, S>(
    chain: &C,
    params: &Arc<ProtocolParams>,
    momentum_store: &MomentumStore<S>,
    fusion_price: Option<u64>,
    template: &mut AccountBlock,
    replaced: Option<&AccountBlock>,
) -> Result<(), PillarError>
where
    C: UpdateChainView + ?Sized,
    S: KvRead,
{
    let producer = template.address;
    let account = match replaced {
        None => chain.frontier_account_store(producer),
        Some(replaced) => chain
            .account_store(producer, replaced.previous())
            .ok_or(PillarError::UpdatePredecessorMissing)?,
    };
    let previous = account.identifier()?;
    template.previous_hash = previous.hash;
    template.height = previous.height + 1;
    template.momentum_acknowledged = momentum_store.identifier()?;
    let cache = chain
        .cache_store(template.momentum_acknowledged)
        .ok_or(PillarError::UpdateCacheStoreMissing)?;
    let context = PlasmaVmCtx::new(Arc::clone(&cache), Arc::clone(params));
    let base_plasma = get_base_plasma_for_account_block(&context, template)?;
    let available = match fusion_price {
        Some(_) => available_plasma_v2(&*cache, &account)?,
        None => available_plasma(&*cache, &account)?,
    };
    let (least, plasma) = update_plasma(base_plasma, fusion_price, available);
    if plasma < least {
        return Err(VmError::NotEnoughPlasma.into());
    }
    template.fused_plasma = plasma;
    Ok(())
}

/// Keeps the blocks of one run of updates to the chain that the run was planned on.
struct Run<'a> {
    momentum_store: DynMomentumStore,
    pricing: Option<DynamicPlasma>,
    coinbase: Arc<KeyPair>,
    update_data: Vec<u8>,
    ticket: AdmissionTicket,
    policy: AdmissionWaitPolicy<'a>,
}

impl Worker {
    /// Makes the `Update` call of every contract that is due for one, after replacing the lowest
    /// pending one that Dynamic Plasma has made too cheap (`ContractUpdater.Run`).
    ///
    /// One admission ticket, from before the first read, covers the whole run: a reorg refuses
    /// every further block, and ends the run also if there is nothing to do, as that was decided
    /// on a chain that may be gone. The next slot tries again. Any other failure of one contract
    /// keeps no other from its update. The end of the slot ends the run before the next block.
    pub(crate) fn update_contracts(
        &self,
        task: &TaskResolver,
        e: &ProducerEvent,
    ) -> Result<(), PillarError> {
        self.check_slot_end(task, e)?;
        // Read once, so that a concurrent `set_coin_base` can't mix two key pairs in one block.
        let coinbase = self.coinbase()?;
        let slot = task.token();
        let policy = AdmissionWaitPolicy {
            cancel: Some(&slot),
            ..AdmissionWaitPolicy::default()
        };
        let pool = self.chain.account_pool();
        let ticket = pool.await_admission_ticket(policy)?;
        let momentum_store = self
            .chain
            .get_frontier_momentum_store()
            .map(into_dyn_momentum_store)
            .ok_or(ChainError::MomentumPoolClosed)?;
        let run = Run {
            pricing: new_update_pricing(&momentum_store, &self.params)?,
            momentum_store,
            coinbase,
            update_data: update_calldata()?,
            ticket,
            policy,
        };

        if let Some(pricing) = &run.pricing {
            let producer = run.coinbase.address;
            if let Some(replaced) =
                self.lowest_underpriced_update(producer, pricing, &run.update_data)
            {
                self.check_slot_end(task, e)?;
                self.replace_underpriced_update(&run, pricing, &replaced)?;
            }
        }
        for &contract in &self.params.embedded_w_update {
            self.check_slot_end(task, e)?;
            match self.update_contract(&run, contract) {
                Ok(()) => {}
                Err(err) if err.is_admission_over() => return Err(err),
                Err(err) => {
                    zlog!(
                        err.level(),
                        target: targets::PILLAR,
                        submodule = "worker",
                        contract_address = %contract,
                        reason = %err,
                        "unable to update embedded-contract"
                    );
                }
            }
        }
        Ok(pool.validate_admission_ticket(ticket)?)
    }

    /// Makes the `Update` call of `contract`, unless one is pending or it is not due.
    fn update_contract(&self, run: &Run<'_>, contract: Address) -> Result<(), PillarError> {
        let producer = run.coinbase.address;
        if self
            .unconfirmed_update(producer, contract, &run.update_data)
            .is_some()
        {
            return Ok(());
        }
        if !contract_needs_update(
            &run.momentum_store,
            &self.chain,
            &*self.consensus,
            contract,
            &self.params,
        )? {
            return Ok(());
        }
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            contract_address = %contract,
            "producing block to update embedded-contract"
        );
        let mut template = new_update_template(producer, contract)?;
        price_update(
            &*self.chain,
            &self.params,
            &run.momentum_store,
            run.pricing.as_ref().map(DynamicPlasma::fusion_price),
            &mut template,
            None,
        )?;
        self.produce_update(run, template)
    }

    /// Returns `producer`'s pending `Update` block for `contract`, if any
    /// (`worker.unconfirmedUpdate`).
    pub(crate) fn unconfirmed_update(
        &self,
        producer: Address,
        contract: Address,
        update_data: &[u8],
    ) -> Option<AccountBlock> {
        self.chain
            .get_uncommitted_account_blocks_by_address(producer)
            .into_iter()
            .find(|block| {
                block.to_address == contract
                    && is_update_block(block, &self.params.embedded_w_update, update_data)
            })
    }

    /// Returns `producer`'s lowest pending `Update` block that `plasma` no longer prices as
    /// valid, if any (`worker.lowestUnderpricedUpdate`).
    pub(crate) fn lowest_underpriced_update(
        &self,
        producer: Address,
        plasma: &DynamicPlasma,
        update_data: &[u8],
    ) -> Option<AccountBlock> {
        self.chain
            .get_uncommitted_account_blocks_by_address(producer)
            .into_iter()
            .find(|block| {
                is_update_block(block, &self.params.embedded_w_update, update_data)
                    && !plasma.valid_price(block)
            })
    }

    /// Signs `block`, executes it and adds it to the pool
    /// (`ContractUpdater.buildAndSubmitUpdate`). It has to pay the price of the frontier.
    ///
    /// The supervisor gets it like a block from outside, so it does not set the changes hash. That
    /// is not part of the block's hash, but of what is stored and sent to others.
    fn produce_update(&self, run: &Run<'_>, mut block: AccountBlock) -> Result<(), PillarError> {
        block.chain_identifier = self.chain.chain_identifier();
        block.hash = block.compute_hash();
        block.public_key = run.coinbase.public.to_vec();
        block.signature = run.coinbase.sign(block.hash.bytes()).to_vec();
        let block = self.supervisor.apply_block(&mut block)?;
        let insert = |block| {
            self.chain.add_account_block_transaction_with_ticket(
                run.ticket,
                run.policy,
                "update embedded-contract",
                block,
                PriceGrace::Strict,
            )
        };
        Ok(self.broadcaster.create_account_block(block, &insert)?)
    }

    /// Makes the pending update `replaced` again at the current price, if there is plasma for it
    /// (`worker.replaceUnderpricedUpdate`).
    fn replace_underpriced_update(
        &self,
        run: &Run<'_>,
        pricing: &DynamicPlasma,
        replaced: &AccountBlock,
    ) -> Result<(), PillarError> {
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            contract_address = %replaced.to_address,
            height = replaced.height,
            fused_plasma = replaced.fused_plasma,
            "replacing underpriced block to update embedded-contract"
        );
        let mut template = new_update_template(run.coinbase.address, replaced.to_address)?;
        match price_update(
            &*self.chain,
            &self.params,
            &run.momentum_store,
            Some(pricing.fusion_price()),
            &mut template,
            Some(replaced),
        ) {
            Ok(()) => self.produce_update(run, template),
            Err(err) if err.vm_error() == Some(&VmError::NotEnoughPlasma) => Ok(()),
            Err(err) => Err(err),
        }
    }
}
