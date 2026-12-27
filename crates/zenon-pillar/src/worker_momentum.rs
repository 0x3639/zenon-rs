//! Momentum generation (`pillar/worker_momentum.go`).

use std::sync::Arc;

use zenon_chain::{AcknowledgementRequirement, CacheStoreAt, Genesis};
use zenon_common::time::system_time_to_unix_secs;
use zenon_consensus::ProducerEvent;
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::DynamicPlasma;

use crate::content_selector::{
    new_legacy_momentum_content_selector, new_momentum_content_selector_with_acknowledgement,
};
use crate::errors::PillarError;
use crate::worker::{as_sign_func, coinbase_signer, Worker};

impl Worker {
    /// Builds, executes and signs the momentum for `e` on top of the current frontier while
    /// holding the chain insert lock (`worker.generateMomentum`).
    pub(crate) fn generate_momentum(
        &self,
        e: &ProducerEvent,
    ) -> Result<(MomentumTransaction, DetailedMomentum), PillarError> {
        let insert = self.chain.acquire_insert("momentum-generator");

        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| PillarError::Other("frontier momentum store is unavailable".into()))?;
        let previous_momentum = store
            .get_frontier_momentum()?
            .ok_or_else(|| PillarError::Other("frontier momentum is missing".into()))?;

        let is_dynamic_plasma_active =
            store.is_spork_active(&self.params.spork_ids.dynamic_plasma)?;

        let timestamp_unix = system_time_to_unix_secs(e.start_time) as u64;
        let blocks: Vec<AccountBlock>;
        let mut m: Momentum;

        if is_dynamic_plasma_active {
            let config = store.get_plasma_variables()?;
            let plasma = DynamicPlasma::new(&previous_momentum, config);
            // The acknowledgement recency rule at this parent, read once for the whole
            // selection. It is gated on DynamicPlasmaSpork, so the selection below never has one
            // to apply.
            let chain_for_cache = Arc::clone(&self.chain);
            let cache_at: CacheStoreAt =
                Arc::new(move |identifier| chain_for_cache.get_cache_store(identifier));
            let acknowledgement =
                AcknowledgementRequirement::new(Some(store), Some(cache_at), &self.params)?;
            // The pool hands over owned candidates; the selector moves the chosen blocks out
            // instead of cloning them.
            blocks = new_momentum_content_selector_with_acknowledgement(plasma, acknowledgement)
                .content_owned(self.chain.get_all_uncommitted_account_blocks());
            let base_plasma = plasma.compute_total_base_plasma(blocks.iter());
            m = Momentum {
                chain_identifier: self.chain.chain_identifier(),
                previous_hash: previous_momentum.hash,
                height: previous_momentum.height.wrapping_add(1),
                timestamp_unix,
                content: MomentumContent::new(&blocks),
                version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
                next_fusion_price: plasma.next_fusion_price(base_plasma.fusion),
                next_work_price: plasma.next_work_price(base_plasma.pow),
                ..Default::default()
            };
        } else {
            blocks =
                new_legacy_momentum_content_selector(self.params.max_account_blocks_in_momentum)
                    .content_owned(self.chain.get_all_uncommitted_account_blocks());
            m = Momentum {
                chain_identifier: self.chain.chain_identifier(),
                previous_hash: previous_momentum.hash,
                height: previous_momentum.height.wrapping_add(1),
                timestamp_unix,
                content: MomentumContent::new(&blocks),
                version: 1,
                ..Default::default()
            };
        }
        m.ensure_cache();
        let mut detailed = DetailedMomentum::new(m, blocks);
        let coinbase = self.coinbase()?;
        let signer = coinbase_signer(coinbase);
        let transaction = self
            .supervisor
            .generate_momentum(&mut detailed, Some(as_sign_func(&signer)))?;
        drop(insert);
        Ok((transaction, detailed))
    }
}
