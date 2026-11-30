//! Embedded-contract `Update` block production and Dynamic Plasma pricing
//! (`pillar/worker_updater.go`).

use std::sync::Arc;

use zenon_abi::constants::VmError;
use zenon_abi::definition::{ABI_COMMON, UPDATE_METHOD_NAME};
use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::AccountPool;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::PRICE_SCALE_FACTOR;
use zenon_pow::DynamicPlasma;
use zenon_vm::embedded::implementation::common::can_perform_update;
use zenon_vm::vm_context::new_account_context_with_params;
use zenon_vm::{available_plasma_v2, get_base_plasma_for_account_block, VmExecError, VmResult};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::worker::{as_sign_func, coinbase_signer, Worker};

/// Checks whether `contract` may be updated at `momentum_store`
/// (`canPerformEmbeddedUpdate`).
pub(crate) fn can_perform_embedded_update<P>(
    momentum_store: &Arc<dyn MomentumStore>,
    pool: &P,
    contract: Address,
    params: &Arc<ProtocolParams>,
) -> VmResult<()>
where
    P: AccountPool + ?Sized,
{
    let store = pool.get_frontier_account_store(contract);
    let context = new_account_context_with_params(
        Some(Arc::clone(momentum_store)),
        Some(store),
        None,
        None,
        Arc::clone(params),
    );
    can_perform_update(&context)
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
pub(crate) fn new_update_pricing(
    momentum_store: &dyn MomentumStore,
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

/// Returns the unsigned `Update` call template from `producer` to `contract`
/// (`newUpdateTemplate`).
pub(crate) fn new_update_template(producer: Address, contract: Address) -> AccountBlock {
    AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: producer,
        to_address: contract,
        data: ABI_COMMON.pack_method_panic(UPDATE_METHOD_NAME, &[]),
        ..Default::default()
    }
}

/// Reports whether `block` calls an embedded contract's `Update` method (`isUpdateBlock`).
pub(crate) fn is_update_block(block: &AccountBlock) -> bool {
    is_embedded_address(block.to_address)
        && block.data == ABI_COMMON.pack_method_panic(UPDATE_METHOD_NAME, &[])
}

impl Worker {
    /// Produces an `Update` block for every auto-updated embedded contract that may be updated
    /// at `momentum_store`, first replacing the lowest underpriced pending update once Dynamic
    /// Plasma is in force (`worker.updateContracts`).
    pub(crate) fn update_contracts(
        &self,
        momentum_store: &Arc<dyn MomentumStore>,
    ) -> Result<(), PillarError> {
        // Snapshot the coinbase once so a concurrent `set_coin_base` cannot tear a single
        // update block across two key pairs (template address vs pricing store vs signer).
        let coinbase_snapshot = self.coinbase_opt();
        let pricing = new_update_pricing(&**momentum_store, &self.params)?;
        if let Some(pricing) = &pricing {
            let coinbase = coinbase_snapshot
                .as_ref()
                .ok_or(PillarError::PillarNotDefined)?;
            self.replace_underpriced_update(&**momentum_store, pricing, coinbase)?;
        }
        for &address in &self.params.embedded_w_update {
            match can_perform_embedded_update(momentum_store, &*self.chain, address, &self.params) {
                Ok(()) => {
                    let coinbase = coinbase_snapshot
                        .as_ref()
                        .ok_or(PillarError::PillarNotDefined)?;
                    if pricing.is_some()
                        && self.unconfirmed_update(coinbase.address, address).is_some()
                    {
                        continue;
                    }
                    tracing::info!(
                        target: targets::PILLAR,
                        submodule = "worker",
                        contract_address = %address,
                        "producing block to update embedded-contract"
                    );
                    let mut template = new_update_template(coinbase.address, address);
                    if let Some(pricing) = &pricing {
                        self.price_update(
                            &**momentum_store,
                            pricing.fusion_price,
                            &mut template,
                            None,
                        )?;
                    }
                    self.produce_update(template, Arc::clone(coinbase))?;
                }
                Err(VmExecError::Vm(VmError::UpdateTooRecent))
                | Err(VmExecError::Vm(VmError::ContractMethodNotFound)) => {}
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
    ) -> Option<AccountBlock> {
        self.chain
            .get_uncommitted_account_blocks_by_address(producer)
            .into_iter()
            .find(|block| block.to_address == contract && is_update_block(block))
    }

    /// Returns `producer`'s lowest pending `Update` block that `plasma` no longer prices as
    /// valid, if any (`worker.lowestUnderpricedUpdate`).
    pub(crate) fn lowest_underpriced_update(
        &self,
        producer: Address,
        plasma: &DynamicPlasma,
    ) -> Option<AccountBlock> {
        self.chain
            .get_uncommitted_account_blocks_by_address(producer)
            .into_iter()
            .find(|block| is_update_block(block) && !plasma.valid_price(block))
    }

    /// Fills `template`'s acknowledged momentum and fused plasma at `fusion_price`, replacing
    /// `replaced` (taking its height and previous hash) when given (`worker.priceUpdate`).
    pub(crate) fn price_update(
        &self,
        momentum_store: &dyn MomentumStore,
        fusion_price: u64,
        template: &mut AccountBlock,
        replaced: Option<&AccountBlock>,
    ) -> Result<(), PillarError> {
        let producer = template.address;
        let account = match replaced {
            None => self.chain.get_frontier_account_store(producer),
            Some(replaced) => {
                let account = self
                    .chain
                    .get_account_store(producer, replaced.previous())
                    .ok_or(PillarError::UpdatePredecessorMissing)?;
                template.height = replaced.height;
                template.previous_hash = replaced.previous_hash;
                account
            }
        };
        template.momentum_acknowledged = momentum_store.identifier();
        let cache = self
            .chain
            .get_cache_store(template.momentum_acknowledged)
            .ok_or(PillarError::UpdateCacheStoreMissing)?;
        let context = new_account_context_with_params(
            None,
            Some(Arc::clone(&account)),
            Some(Arc::clone(&cache)),
            None,
            Arc::clone(&self.params),
        );
        let base_plasma = get_base_plasma_for_account_block(&context, template)?;
        let available = available_plasma_v2(&*cache, &*account)?;
        template.fused_plasma = update_fused_plasma(base_plasma, fusion_price, available)?;
        Ok(())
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
        if let Err(err) = self.broadcaster.create_account_block(block) {
            tracing::error!(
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
        momentum_store: &dyn MomentumStore,
        pricing: &UpdatePricing,
        coinbase: &Arc<KeyPair>,
    ) -> Result<(), PillarError> {
        let Some(replaced) = self.lowest_underpriced_update(coinbase.address, &pricing.plasma)
        else {
            return Ok(());
        };
        tracing::info!(
            target: targets::PILLAR,
            submodule = "worker",
            contract_address = %replaced.to_address,
            height = replaced.height,
            fused_plasma = replaced.fused_plasma,
            "replacing underpriced block to update embedded-contract"
        );
        let mut template = new_update_template(coinbase.address, replaced.to_address);
        self.price_update(
            momentum_store,
            pricing.fusion_price,
            &mut template,
            Some(&replaced),
        )?;
        self.produce_update(template, Arc::clone(coinbase))
    }
}
