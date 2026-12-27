//! Momentum generation (`pillar/worker_momentum.go`).

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use zenon_chain::{AcknowledgementRequirement, CacheStoreAt, Genesis};
use zenon_common::task::TaskResolver;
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
use crate::manager::slot_end;
use crate::worker::{as_sign_func, coinbase_signer, Worker};

/// A momentum gets into the chain at most this long after its slot started
/// (`pillar.BroadcastLatenessLimit`).
const MOMENTUM_TIME_LIMIT: Duration = Duration::from_secs(3);

impl Worker {
    /// Makes the momentum for `e`, puts it into the chain and sends it out
    /// (`PillarWorker.buildAndCommitUnderL1`).
    ///
    /// The time is checked before the wait for the insert lock, which would be for nothing, once
    /// the lock is held, and right before the momentum gets into the chain. After that it has to
    /// go out, or this node alone would build on it.
    pub(crate) fn produce_momentum(
        &self,
        task: &TaskResolver,
        e: &ProducerEvent,
    ) -> Result<(), PillarError> {
        self.check_momentum_time(task, e)?;
        let failure = Cell::new(None);
        self.broadcaster.create_momentum(&|| {
            let built = self
                .check_momentum_time(task, e)
                .and_then(|()| self.generate_momentum(e))
                .and_then(|built| self.check_momentum_time(task, e).map(|()| built));
            built.map_err(|err| failure.set(Some(err))).ok()
        });
        failure.take().map_or(Ok(()), Err)
    }

    /// Fails once it is too late for the momentum of `e`: 250 ms before the slot ends, or more
    /// than 3 s after it started (`PillarWorker.slotLateErr`).
    fn check_momentum_time(
        &self,
        task: &TaskResolver,
        e: &ProducerEvent,
    ) -> Result<(), PillarError> {
        let now = self.params.clock.now();
        if task.should_stop() || now >= slot_end(e) {
            return Err(PillarError::SlotEnded);
        }
        let latest = e.start_time.checked_add(MOMENTUM_TIME_LIMIT);
        if latest.is_some_and(|latest| now > latest) {
            return Err(PillarError::MomentumTooLate);
        }
        Ok(())
    }

    /// Builds, executes and signs the momentum for `e` on top of the current frontier
    /// (`worker.generateMomentum`). The caller holds the chain insert lock.
    fn generate_momentum(
        &self,
        e: &ProducerEvent,
    ) -> Result<(MomentumTransaction, DetailedMomentum), PillarError> {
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
        let mut blocks: Vec<AccountBlock>;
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
        // This goes to other nodes, which expect the blocks in the order of the content.
        blocks.sort_by_key(AccountBlock::header);
        let mut detailed = DetailedMomentum::new(m, blocks);
        let coinbase = self.coinbase()?;
        let signer = coinbase_signer(coinbase);
        let transaction = self
            .supervisor
            .generate_momentum(&mut detailed, Some(as_sign_func(&signer)))?;
        Ok((transaction, detailed))
    }
}
