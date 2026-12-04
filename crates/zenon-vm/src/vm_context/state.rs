//! Momentum-state and consensus pillar-reader accessors for [`EmbeddedVmCtx`]
//! (`vm/vm_context/state.go`).

use std::collections::HashMap;
use std::sync::Arc;

use zenon_abi::definition::PillarInfo;
use zenon_chain::store::Genesis;
use zenon_common::math::I512;
use zenon_common::ticker::Ticker;
use zenon_common::types::{Hash, PillarDelegationDetail};
use zenon_consensus::EpochStats;
use zenon_nom::{AccountBlock, Momentum};

use crate::error::{ExecError, ExecResult};

use super::account_context::EmbeddedVmCtx;

impl EmbeddedVmCtx<'_> {
    /// Returns the frontier of the context's momentum store — the acknowledged momentum, not the
    /// chain's live frontier (`GetFrontierMomentum`).
    #[inline]
    pub fn get_frontier_momentum(&self) -> ExecResult<Option<Momentum>> {
        self.momentum_store
            .get_frontier_momentum()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns the genesis momentum from the context's momentum store (`GetGenesisMomentum`).
    #[inline]
    pub fn get_genesis_momentum(&self) -> Momentum {
        self.momentum_store.get_genesis_momentum()
    }

    /// Returns all active pillars at the acknowledged momentum.
    #[inline]
    pub fn get_active_pillars(&self) -> ExecResult<Vec<PillarInfo>> {
        self.momentum_store
            .get_active_pillars()
            .map_err(ExecError::from_dwe_chain)
    }

    /// Looks up a confirmed account block by hash in the acknowledged momentum store.
    #[inline]
    pub fn get_account_block_by_hash(&self, hash: Hash) -> ExecResult<Option<AccountBlock>> {
        self.momentum_store
            .get_account_block_by_hash(hash)
            .map_err(ExecError::from_dwe_chain)
    }

    /// Returns the delegated weight of every pillar keyed by pillar name (`GetPillarWeights`).
    #[inline]
    pub fn get_pillar_weights(&self) -> ExecResult<HashMap<String, I512>> {
        self.pillar_reader
            .get_pillar_weights()
            .map_err(ExecError::from_dwe_consensus)
    }

    /// Returns the 24-hour epoch ticker anchored at genesis (`EpochTicker`).
    #[inline]
    pub fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        self.pillar_reader.epoch_ticker()
    }

    /// Returns production statistics for `epoch`, or `Ok(None)` if the epoch has not started
    /// (`EpochStats`).
    #[inline]
    pub fn epoch_stats(&self, epoch: u64) -> ExecResult<Option<EpochStats>> {
        self.pillar_reader
            .epoch_stats(epoch)
            .map_err(ExecError::from_dwe_consensus)
    }

    /// Returns each pillar's delegations averaged over `epoch` (`GetPillarDelegationsByEpoch`).
    #[inline]
    pub fn get_pillar_delegations_by_epoch(
        &self,
        epoch: u64,
    ) -> ExecResult<HashMap<String, PillarDelegationDetail>> {
        self.pillar_reader
            .get_pillar_delegations_by_epoch(epoch)
            .map_err(ExecError::from_dwe_consensus)
    }
}
