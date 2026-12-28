//! Test doubles and fixtures for `pillar` unit tests.
//!
//! v2 collapses the v1 single-implementation chain/store traits into concrete types, so the
//! fixtures are real in-memory instances: an uninitialized [`Chain`] over
//! `VersionedStore::open_mem` in a [`ScratchDir`], and [`MomentumStore`]s over [`MemKv`] whose
//! frontier (and momentum-by-height entries) are written explicitly. Only the remaining
//! multi-implementation interfaces (`Broadcaster`, `Consensus`) and the worker's
//! [`UpdateChainView`] seam keep hand-written doubles.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::{CacheReader, Chain, ChainError, InsertGuard, PoolAccountStore};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::I512;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::MemKv;
use zenon_common::sync::Mutex;
use zenon_common::ticker::Ticker;
use zenon_common::types::{Address, HashHeight, PillarDelegationDetail};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::{
    Consensus, ConsensusError, ConsensusVerifier, EpochStats, EventListener, EventManager,
    PillarReader, ProducerEvent,
};
use zenon_nom::{AccountBlockTransaction, Momentum};
use zenon_protocol::{Broadcaster, BuildMomentum, InsertAccountBlock, SyncInfo, SyncState};
use zenon_store::{StoreConfig, VersionedStore};

use crate::worker_updater::UpdateChainView;

/// Minimal `Broadcaster` stub whose `ready_to_produce` is configurable and whose `sync_info`
/// deliberately reports `Syncing` (`gateBroadcaster` from `manager_gate_test.go`).
pub(crate) struct GateBroadcaster {
    pub(crate) ready: bool,
}

impl Broadcaster for GateBroadcaster {
    fn sync_info(&self) -> SyncInfo {
        // Telemetry deliberately disagrees with the gate: production follows
        // ReadyToProduce, not the reported state.
        SyncInfo {
            state: SyncState::Syncing,
            current_height: 1,
            target_height: 2,
        }
    }

    fn ready_to_produce(&self) -> bool {
        self.ready
    }

    /// The empty chain has no frontier to build on.
    fn create_momentum(&self, build: &BuildMomentum<'_>) {
        let insert = Mutex::new(());
        assert!(build(&InsertGuard::acquire(&insert, "test")).is_none());
    }

    fn create_account_block(
        &self,
        _transaction: AccountBlockTransaction,
        _insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

/// Writes `momentum` as the frontier entry of `store` (`[0x00]` identifier, `[0x01]` hash
/// index and `[0x02]` height entry).
pub(crate) fn write_frontier(store: &mut MomentumStore<MemKv>, momentum: &Momentum) {
    let bytes = momentum.serialize().expect("serialize momentum");
    store
        .set_frontier(momentum.identifier(), &bytes)
        .expect("write frontier momentum");
}

/// Returns an in-memory momentum store whose frontier momentum is `identifier`.
pub(crate) fn momentum_store_at(identifier: HashHeight) -> MomentumStore<MemKv> {
    let mut store = MomentumStore::new_genesis();
    write_frontier(
        &mut store,
        &Momentum {
            hash: identifier.hash,
            height: identifier.height,
            ..Default::default()
        },
    );
    store
}

/// An uninitialized, empty in-memory [`Chain`] and the scratch directory backing its height
/// log (dropped — and removed — together with the fixture).
pub(crate) struct TestChain {
    pub(crate) chain: Arc<Chain>,
    _dir: ScratchDir,
}

impl TestChain {
    pub(crate) fn new(params: Arc<ProtocolParams>) -> Self {
        let dir = ScratchDir::new("zenon-pillar-test-chain").expect("scratch dir");
        let store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open_mem");
        let chain = Chain::with_params(store, "mem", false, None, params);
        Self { chain, _dir: dir }
    }
}

/// [`UpdateChainView`] over a real [`Chain`] that records every historical account-store
/// lookup (`stubChain.askedAccountStores` from `worker_updater_test.go`).
pub(crate) struct RecordingChain<'a> {
    pub(crate) chain: &'a Chain,
    pub(crate) asked_account_stores: Mutex<Vec<HashHeight>>,
}

impl<'a> RecordingChain<'a> {
    pub(crate) fn new(chain: &'a Chain) -> Self {
        Self {
            chain,
            asked_account_stores: Mutex::new(Vec::new()),
        }
    }
}

impl UpdateChainView for RecordingChain<'_> {
    fn frontier_account_store(&self, address: Address) -> PoolAccountStore {
        self.chain.get_frontier_account_store(address)
    }

    fn account_store(&self, address: Address, identifier: HashHeight) -> Option<PoolAccountStore> {
        self.asked_account_stores.lock().push(identifier);
        self.chain.get_account_store(address, identifier)
    }

    fn cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheReader>> {
        self.chain.get_cache_store(identifier)
    }
}

type SlotAt = dyn Fn(SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> + Send + Sync;

/// `Consensus` stub for manager tests. It counts how often it is asked for a slot.
pub(crate) struct StubConsensus {
    slot_at: Box<SlotAt>,
    asked: AtomicUsize,
}

impl StubConsensus {
    /// Without any slots.
    pub(crate) fn new() -> Self {
        Self::with_slots(|_| Ok(None))
    }

    pub(crate) fn with_slots(
        slot_at: impl Fn(SystemTime) -> Result<Option<ProducerEvent>, ConsensusError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            slot_at: Box::new(slot_at),
            asked: AtomicUsize::new(0),
        }
    }

    pub(crate) fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl ConsensusVerifier for StubConsensus {
    fn verify_momentum_producer(&self, _momentum: &Momentum) -> Result<bool, ConsensusError> {
        Ok(true)
    }
    fn verify_momentum_producer_at(
        &self,
        _frontier: HashHeight,
        _momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        Ok(true)
    }
}

impl EventManager for StubConsensus {
    fn register(&self, _callback: Arc<dyn EventListener>) {}
    fn unregister(&self, _callback: &Arc<dyn EventListener>) {}
}

impl Consensus for StubConsensus {
    fn init(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn get_momentum_producer(&self, _timestamp: SystemTime) -> Result<Address, ConsensusError> {
        Ok(Address::ZERO)
    }
    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        (self.slot_at)(time)
    }
    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        unreachable!("StubConsensus::frontier_pillar_reader not used")
    }
    fn fixed_pillar_reader(&self, _identifier: HashHeight) -> Arc<dyn PillarReader> {
        unreachable!("StubConsensus::fixed_pillar_reader not used")
    }
    fn fixed_pillar_reader_for_store(
        &self,
        _momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(UnusedPillarReader)
    }
}

/// Whether a contract is due for an `Update` depends on no pillar.
struct UnusedPillarReader;

impl PillarReader for UnusedPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
        unreachable!("get_pillar_weights not used")
    }
    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        unreachable!("epoch_ticker not used")
    }
    fn epoch_stats(&self, _epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
        unreachable!("epoch_stats not used")
    }
    fn get_pillar_delegations_by_epoch(
        &self,
        _epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        unreachable!("get_pillar_delegations_by_epoch not used")
    }
}
