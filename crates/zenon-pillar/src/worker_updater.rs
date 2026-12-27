//! Embedded-contract `Update` block production and Dynamic Plasma pricing
//! (`pillar/worker_updater.go`).

use std::sync::Arc;

use zenon_abi::constants::VmError;
use zenon_abi::definition::{ABI_COMMON, UPDATE_METHOD_NAME};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{CacheReader, Chain, PoolAccountStore};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::types::{is_embedded_address, Address, HashHeight};
use zenon_common::{zerror, zinfo};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::Consensus;
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::PRICE_SCALE_FACTOR;
use zenon_pow::DynamicPlasma;
use zenon_store::{FlatOverlay, StateView};
use zenon_vm::embedded::implementation::common::can_perform_update;
use zenon_vm::{
    available_plasma_v2, get_base_plasma_for_account_block, EmbeddedVmCtx, KvStateSnapshot,
    PlasmaVmCtx, VmExecError, VmResult,
};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::worker::{as_sign_func, coinbase_signer, DynMomentumStore, Worker};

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

/// Checks whether `contract` may be updated at `momentum_store` (`canPerformEmbeddedUpdate`).
///
/// Runs `CanPerformUpdate` in an embedded context over `contract`'s frontier account store and
/// `momentum_store`. The context's cache store and pillar reader are anchored at
/// `momentum_store` too; `CanPerformUpdate` reads neither.
pub(crate) fn can_perform_embedded_update(
    momentum_store: &DynMomentumStore,
    chain: &Chain,
    consensus: &dyn Consensus,
    contract: Address,
    params: &Arc<ProtocolParams>,
) -> VmResult<()> {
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
    can_perform_update(&context).map_err(VmExecError::from)
}

/// Multiple of the fusion price floor paid by produced update blocks, so they stay valid
/// across a price rise (`updateFusionPriceHeadroom`).
pub(crate) const UPDATE_FUSION_PRICE_HEADROOM: u64 = 2;

/// The Dynamic Plasma prices update blocks are produced at (`updatePricing`).
pub(crate) struct UpdatePricing {
    pub(crate) plasma: DynamicPlasma,
    pub(crate) fusion_price: u64,
}

/// Returns the pricing for update blocks acknowledging `momentum_store`, or `None` while
/// Dynamic Plasma is not in force there (`newUpdatePricing`).
pub(crate) fn new_update_pricing<S: KvRead>(
    momentum_store: &MomentumStore<S>,
    params: &ProtocolParams,
) -> Result<Option<UpdatePricing>, PillarError> {
    let active = momentum_store.is_spork_active(&params.spork_ids.dynamic_plasma)?;
    if !active {
        return Ok(None);
    }
    let frontier = momentum_store
        .get_frontier_momentum()?
        .ok_or_else(|| PillarError::Other("frontier momentum is missing".into()))?;
    if frontier.version < DYNAMIC_PLASMA_MOMENTUM_VERSION {
        return Ok(None);
    }
    let config = momentum_store.get_plasma_variables()?;
    Ok(Some(UpdatePricing {
        plasma: DynamicPlasma::new(&frontier, config),
        fusion_price: frontier.next_fusion_price,
    }))
}

/// Returns the fused plasma an update block of `base_plasma` pays at `fusion_price`: twice the
/// price floor when `available_plasma` allows it, the floor itself otherwise, or
/// [`VmError::NotEnoughPlasma`] when not even the floor is available (`updateFusedPlasma`).
///
/// `floor = ceil(base_plasma * fusion_price / PRICE_SCALE_FACTOR)`. All operands are
/// non-negative and the products fit in `u128`, so `u128` arithmetic is exact (Go `big.Int`).
pub(crate) fn update_fused_plasma(
    base_plasma: u64,
    fusion_price: u64,
    available_plasma: u64,
) -> Result<u64, VmError> {
    let floor = (u128::from(base_plasma) * u128::from(fusion_price)
        + u128::from(PRICE_SCALE_FACTOR - 1))
        / u128::from(PRICE_SCALE_FACTOR);
    let available = u128::from(available_plasma);
    let with_headroom = floor * u128::from(UPDATE_FUSION_PRICE_HEADROOM);
    if with_headroom <= available {
        return Ok(with_headroom as u64);
    }
    if floor <= available {
        return Ok(floor as u64);
    }
    Err(VmError::NotEnoughPlasma)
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
        block_type: BLOCK_TYPE_USER_SEND,
        address: producer,
        to_address: contract,
        data: update_calldata()?,
        ..Default::default()
    })
}

/// Reports whether `block` calls an embedded contract's `Update` method, given the packed
/// `Update()` calldata (`isUpdateBlock`).
pub(crate) fn is_update_block(block: &AccountBlock, update_data: &[u8]) -> bool {
    is_embedded_address(block.to_address) && block.data == update_data
}

/// Fills `template`'s acknowledged momentum and fused plasma at `fusion_price`, replacing
/// `replaced` (taking its height and previous hash) when given (`worker.priceUpdate`).
pub(crate) fn price_update<C, S>(
    chain: &C,
    params: &Arc<ProtocolParams>,
    momentum_store: &MomentumStore<S>,
    fusion_price: u64,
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
        Some(replaced) => {
            let account = chain
                .account_store(producer, replaced.previous())
                .ok_or(PillarError::UpdatePredecessorMissing)?;
            template.height = replaced.height;
            template.previous_hash = replaced.previous_hash;
            account
        }
    };
    template.momentum_acknowledged = momentum_store.identifier()?;
    let cache = chain
        .cache_store(template.momentum_acknowledged)
        .ok_or(PillarError::UpdateCacheStoreMissing)?;
    let context = PlasmaVmCtx::new(Arc::clone(&cache), Arc::clone(params));
    let base_plasma = get_base_plasma_for_account_block(&context, template)?;
    let available = available_plasma_v2(&*cache, &account)?;
    template.fused_plasma = update_fused_plasma(base_plasma, fusion_price, available)?;
    Ok(())
}

impl Worker {
    /// Produces an `Update` block for every auto-updated embedded contract that may be updated
    /// at `momentum_store`, first replacing the lowest underpriced pending update once Dynamic
    /// Plasma is in force (`worker.updateContracts`).
    pub(crate) fn update_contracts(
        &self,
        momentum_store: &DynMomentumStore,
    ) -> Result<(), PillarError> {
        // Snapshot the coinbase once so a concurrent `set_coin_base` cannot tear a single
        // update block across two key pairs (template address vs pricing store vs signer).
        let coinbase_snapshot = self.coinbase_opt();
        let update_data = update_calldata()?;
        let pricing = new_update_pricing(momentum_store, &self.params)?;
        if let Some(pricing) = &pricing {
            let coinbase = coinbase_snapshot
                .as_ref()
                .ok_or(PillarError::PillarNotDefined)?;
            self.replace_underpriced_update(momentum_store, pricing, coinbase, &update_data)?;
        }
        for &address in &self.params.embedded_w_update {
            match can_perform_embedded_update(
                momentum_store,
                &self.chain,
                &*self.consensus,
                address,
                &self.params,
            ) {
                Ok(()) => {
                    let coinbase = coinbase_snapshot
                        .as_ref()
                        .ok_or(PillarError::PillarNotDefined)?;
                    if pricing.is_some()
                        && self
                            .unconfirmed_update(coinbase.address, address, &update_data)
                            .is_some()
                    {
                        continue;
                    }
                    zinfo!(
                        target: targets::PILLAR,
                        submodule = "worker",
                        contract_address = %address,
                        "producing block to update embedded-contract"
                    );
                    let mut template = new_update_template(coinbase.address, address)?;
                    if let Some(pricing) = &pricing {
                        price_update(
                            &*self.chain,
                            &self.params,
                            momentum_store,
                            pricing.fusion_price,
                            &mut template,
                            None,
                        )?;
                    }
                    self.produce_update(template, Arc::clone(coinbase))?;
                }
                Err(err)
                    if err.is_vm_error(VmError::UpdateTooRecent)
                        || err.is_vm_error(VmError::ContractMethodNotFound) => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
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
            .find(|block| block.to_address == contract && is_update_block(block, update_data))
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
            .find(|block| is_update_block(block, update_data) && !plasma.valid_price(block))
    }

    /// Generates, signs with `coinbase`, and inserts the update block for `template`
    /// (`worker.produceUpdate`). Insertion failures are logged, not returned.
    pub(crate) fn produce_update(
        &self,
        mut template: AccountBlock,
        coinbase: Arc<KeyPair>,
    ) -> Result<(), PillarError> {
        let signer = coinbase_signer(coinbase);
        let block = self
            .supervisor
            .generate_from_template(&mut template, Some(as_sign_func(&signer)))?;
        let insert = |block| {
            let insert = self.chain.acquire_insert("update embedded-contract");
            self.chain.add_account_block_transaction(&insert, block)
        };
        if let Err(err) = self.broadcaster.create_account_block(block, &insert) {
            zerror!(
                target: targets::PILLAR,
                submodule = "worker",
                contract_address = %template.to_address,
                reason = %err,
                "unable to insert update block for embedded-contract"
            );
        }
        Ok(())
    }

    /// Re-produces the lowest underpriced pending update at the current price
    /// (`worker.replaceUnderpricedUpdate`).
    pub(crate) fn replace_underpriced_update(
        &self,
        momentum_store: &DynMomentumStore,
        pricing: &UpdatePricing,
        coinbase: &Arc<KeyPair>,
        update_data: &[u8],
    ) -> Result<(), PillarError> {
        let Some(replaced) =
            self.lowest_underpriced_update(coinbase.address, &pricing.plasma, update_data)
        else {
            return Ok(());
        };
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            contract_address = %replaced.to_address,
            height = replaced.height,
            fused_plasma = replaced.fused_plasma,
            "replacing underpriced block to update embedded-contract"
        );
        let mut template = new_update_template(coinbase.address, replaced.to_address)?;
        price_update(
            &*self.chain,
            &self.params,
            momentum_store,
            pricing.fusion_price,
            &mut template,
            Some(&replaced),
        )?;
        self.produce_update(template, Arc::clone(coinbase))
    }
}
