//! Momentum generation (`pillar/worker_momentum.go`).

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::{
    AcknowledgementRequirement, CacheStoreAt, Genesis, InsertGuard, MomentumOverlay,
};
use zenon_common::logs::targets;
use zenon_common::storage::KvRead;
use zenon_common::task::TaskResolver;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, HashHeight};
use zenon_common::zinfo;
use zenon_consensus::ProducerEvent;
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::DynamicPlasma;
use zenon_vm::verifier::{link_previous, VerifierError};
use zenon_vm::{Supervisor, VmExecError};

use crate::content_selector::{
    new_legacy_momentum_content_selector, new_momentum_content_selector_with_acknowledgement,
};
use crate::errors::PillarError;
use crate::worker::{as_sign_func, coinbase_signer, Worker};

/// A momentum gets into the chain at most this long after its slot started
/// (`pillar.BroadcastLatenessLimit`).
const MOMENTUM_TIME_LIMIT: Duration = Duration::from_secs(3);

/// Executes the blocks that are selected for a momentum on the state it is built on
/// (`validateBlock` of `ContentSelector.SelectAndBuildMomentum`).
///
/// Each of them was valid when it got into the pool. Some rules count for the momentum before the
/// one that confirms the block though, and a rollback can leave blocks behind that it could not
/// check. Other nodes execute every block and refuse a momentum with one that fails.
struct Validation<'a, S: KvRead> {
    /// Executes on `overlay`.
    supervisor: &'a Supervisor,
    /// The selected blocks. A block of an account is executed on what the ones before it left. The
    /// pool would put that state together from all of them for each one.
    overlay: &'a MomentumOverlay,
    insert: &'a InsertGuard<'a>,
    parent: &'a MomentumStore<S>,
    /// Height of the momentum that is made.
    height: u64,
    /// Last selected block of each account.
    selected: HashMap<Address, HashHeight>,
}

impl<S: KvRead> Validation<'_, S> {
    fn is_valid(&mut self, block: &AccountBlock) -> bool {
        let executed = self.execute(block);
        if let Err(ref reason) = executed {
            zinfo!(
                target: targets::PILLAR,
                submodule = "worker",
                header = ?block.header(),
                reason = %reason,
                "leaving out a pending account-block that is no longer valid"
            );
        }
        executed.is_ok()
    }

    fn execute(&mut self, block: &AccountBlock) -> Result<(), PillarError> {
        let below = match self.selected.get(&block.address) {
            Some(&selected) => selected,
            None => self.parent.account_store(block.address).identifier()?,
        };
        let previous = link_previous(block).map_err(VmExecError::from)?;
        if previous != below {
            return Err(VmExecError::from(VerifierError::AbPreviousMissing).into());
        }
        let executed = self
            .supervisor
            .apply_block_in_momentum(&mut block.clone(), self.height)?;
        self.overlay.add(self.insert, executed)?;
        self.selected.insert(block.address, block.identifier());
        Ok(())
    }
}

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
        self.broadcaster.create_momentum(&|insert| {
            let built = self
                .check_momentum_time(task, e)
                .and_then(|()| self.generate_momentum(insert, e))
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
        self.check_slot_end(task, e)?;
        if self.is_too_late(e) {
            return Err(PillarError::MomentumTooLate);
        }
        Ok(())
    }

    /// Reports whether the slot of `e` started too long ago for its momentum.
    pub(crate) fn is_too_late(&self, e: &ProducerEvent) -> bool {
        let latest = e.start_time.checked_add(MOMENTUM_TIME_LIMIT);
        latest.is_some_and(|latest| self.params.clock.now() > latest)
    }

    /// Builds, executes and signs the momentum for `e` on top of the current frontier
    /// (`worker.generateMomentum`).
    fn generate_momentum(
        &self,
        insert: &InsertGuard<'_>,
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
        let overlay = Arc::new(self.chain.momentum_overlay());
        let supervisor = self.supervisor.on_overlay(Arc::clone(&overlay));
        let mut validation = Validation {
            supervisor: &supervisor,
            overlay: &overlay,
            insert,
            parent: &store,
            height: previous_momentum.height.wrapping_add(1),
            selected: HashMap::new(),
        };
        let is_valid = |block: &AccountBlock| validation.is_valid(block);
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
                AcknowledgementRequirement::new(Some(store.clone()), Some(cache_at), &self.params)?;
            // The pool hands over owned candidates; the selector moves the chosen blocks out
            // instead of cloning them.
            blocks = new_momentum_content_selector_with_acknowledgement(plasma, acknowledgement)
                .content_owned(self.chain.get_all_uncommitted_account_blocks(), is_valid);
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
                    .content_owned(self.chain.get_all_uncommitted_account_blocks(), is_valid);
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
        // From what the selection has executed.
        let transaction =
            supervisor.generate_momentum(&mut detailed, Some(as_sign_func(&signer)))?;
        Ok((transaction, detailed))
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::params::ProtocolParams;
    use zenon_common::types::Hash;
    use zenon_vm::new_supervisor_with_params;

    use crate::tests::stubs::{momentum_store_at, TestChain};

    use super::*;

    /// A block that stands on neither the last selected block of its account nor the last
    /// confirmed one is refused, whatever the pool says about the block below it.
    #[test]
    fn a_block_stands_on_what_was_selected_or_confirmed() {
        let params = Arc::new(ProtocolParams::default());
        let empty = TestChain::new(Arc::clone(&params));
        let supervisor = new_supervisor_with_params(Some(empty.chain.clone()), None, params);
        let insert = empty.chain.acquire_insert("test");
        let below = HashHeight::new(Hash::new(b"below"), 1);
        // It acknowledges no momentum, which is what is wrong with it once it is executed.
        let block = AccountBlock {
            height: 2,
            previous_hash: below.hash,
            ..AccountBlock::default()
        };
        let verdict = |confirmed: HashHeight, selected: Option<HashHeight>| {
            let mut parent = momentum_store_at(HashHeight::new(Hash::new(b"parent"), 1));
            let mut account = parent.account_store_mut(block.address);
            account.set_frontier(confirmed, b"its block").unwrap();
            let mut validation = Validation {
                supervisor: &supervisor,
                overlay: &empty.chain.momentum_overlay(),
                insert: &insert,
                parent: &parent,
                height: 2,
                selected: selected.map(|id| (block.address, id)).into_iter().collect(),
            };
            validation.execute(&block).unwrap_err().to_string()
        };
        let missing = VmExecError::from(VerifierError::AbPreviousMissing).to_string();
        let executed = VmExecError::from(VerifierError::AbMaMustNotBeZero).to_string();
        let others = [
            HashHeight::ZERO,
            HashHeight::new(Hash::new(b"other"), 1),
            HashHeight::new(below.hash, 2),
        ];
        assert_eq!(verdict(below, None), executed);
        for other in others {
            assert_eq!(verdict(other, None), missing, "{other:?} is confirmed");
            // What was selected is on top of what is confirmed.
            assert_eq!(verdict(other, Some(below)), executed);
            assert_eq!(
                verdict(below, Some(other)),
                missing,
                "{other:?} is selected"
            );
        }
    }
}
