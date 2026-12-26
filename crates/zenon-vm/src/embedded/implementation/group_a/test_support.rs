//! Shared in-memory test harness for Group A embedded contract unit tests.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use zenon_abi::definition::{PillarInfo, TokenInfo};
use zenon_chain::momentum::{get_account_storage_prefix, MomentumStore};
use zenon_chain::store::{CacheReader, Genesis};
use zenon_chain::ChainError;
use zenon_common::math::{I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail, PILLAR_CONTRACT,
    TOKEN_CONTRACT,
};
use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
use zenon_nom::{Momentum as NomMomentum, MomentumTransaction};
use zenon_store::{FlatOverlay, Patch, StateView};

use crate::vm_context::EmbeddedVmCtx;

/// Thread-safe shared [`MemKv`] adapter implementing [`KvRead`] so [`TestMomentumStore`] can
/// mutate frontier height/timestamp, active pillars, and tokens dynamically between calls while
/// backing a real concrete [`MomentumStore<Arc<dyn KvRead + Send + Sync>>`].
struct SharedMemKv(Arc<RwLock<MemKv>>);

impl KvRead for SharedMemKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(key)
    }

    fn iter_prefix(&self, prefix: &[u8]) -> Result<KvIter<'_>, KvError> {
        let guard = self.0.read().unwrap_or_else(|e| e.into_inner());
        let items: Vec<(Vec<u8>, Vec<u8>)> =
            guard.iter_prefix(prefix)?.collect::<Result<Vec<_>, _>>()?;
        Ok(Box::new(items.into_iter().map(Ok)))
    }
}

struct TestGenesis(NomMomentum);

impl Genesis for TestGenesis {
    fn chain_identifier(&self) -> u64 {
        self.0.chain_identifier
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.0.hash
    }

    fn get_genesis_momentum(&self) -> NomMomentum {
        self.0.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.0.clone(), Patch::new())
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

/// Mutable test momentum store backing Group A unit tests via a real [`MomentumStore`].
pub(crate) struct TestMomentumStore {
    kv: Arc<RwLock<MemKv>>,
    frontier: RwLock<NomMomentum>,
    genesis: NomMomentum,
    params: Arc<ProtocolParams>,
}

impl TestMomentumStore {
    pub fn new(
        height: u64,
        frontier_unix: i64,
        genesis_unix: i64,
        params: Arc<ProtocolParams>,
    ) -> Self {
        let frontier = NomMomentum {
            version: 1,
            chain_identifier: 100,
            height,
            timestamp_unix: frontier_unix as u64,
            ..Default::default()
        };
        let genesis = NomMomentum {
            version: 1,
            chain_identifier: 100,
            height: 1,
            timestamp_unix: genesis_unix as u64,
            ..Default::default()
        };
        let mut kv = MemKv::new();
        {
            let mut ms = MomentumStore::with_params(None, &mut kv, Arc::clone(&params));
            ms.set_frontier(frontier.identifier(), &frontier.serialize().unwrap())
                .unwrap();
        }
        Self {
            kv: Arc::new(RwLock::new(kv)),
            frontier: RwLock::new(frontier),
            genesis,
            params,
        }
    }

    fn to_momentum_store(&self) -> MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        let kv: Arc<dyn KvRead + Send + Sync> = Arc::new(SharedMemKv(Arc::clone(&self.kv)));
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(self.genesis.clone()));
        MomentumStore::with_params(Some(genesis), kv, Arc::clone(&self.params))
    }

    pub fn set_height(&self, height: u64) {
        let mut frontier = self.frontier.write().unwrap_or_else(|e| e.into_inner());
        frontier.height = height;
        let bytes = frontier.serialize().unwrap();
        let id = frontier.identifier();
        let mut kv = self.kv.write().unwrap_or_else(|e| e.into_inner());
        let mut ms = MomentumStore::with_params(None, &mut *kv, Arc::clone(&self.params));
        ms.set_frontier(id, &bytes).unwrap();
    }

    pub fn set_pillars(&self, pillars: Vec<PillarInfo>) {
        let mut kv = self.kv.write().unwrap_or_else(|e| e.into_inner());
        let prefix = get_account_storage_prefix(PILLAR_CONTRACT);
        let old_keys: Vec<Vec<u8>> = kv
            .iter_prefix(&prefix)
            .unwrap()
            .map(|r| r.unwrap().0)
            .collect();
        for k in old_keys {
            kv.delete(&k).unwrap();
        }
        let mut ms = MomentumStore::with_params(None, &mut *kv, Arc::clone(&self.params));
        let mut storage = ms.account_storage_mut(PILLAR_CONTRACT);
        for pillar in &pillars {
            pillar.save(&mut storage).unwrap();
        }
    }

    #[allow(dead_code)]
    pub fn set_token(&self, token: &TokenInfo) {
        let mut kv = self.kv.write().unwrap_or_else(|e| e.into_inner());
        let mut ms = MomentumStore::with_params(None, &mut *kv, Arc::clone(&self.params));
        let mut storage = ms.account_storage_mut(TOKEN_CONTRACT);
        token.save(&mut storage).unwrap();
    }
}

/// Configurable spork [`CacheReader`] for unit tests.
pub(crate) struct TestCacheStore {
    pub dynamic_plasma: RwLock<bool>,
    pub accelerator: RwLock<bool>,
    pub bridge_and_liquidity: RwLock<bool>,
    pub htlc: RwLock<bool>,
    pub ptlc: RwLock<bool>,
    pub params: Arc<ProtocolParams>,
}

impl TestCacheStore {
    pub fn new(params: Arc<ProtocolParams>, dynamic_plasma: bool) -> Self {
        Self {
            dynamic_plasma: RwLock::new(dynamic_plasma),
            accelerator: RwLock::new(true),
            bridge_and_liquidity: RwLock::new(true),
            htlc: RwLock::new(true),
            ptlc: RwLock::new(false),
            params,
        }
    }
}

impl CacheReader for TestCacheStore {
    fn identifier(&self) -> HashHeight {
        HashHeight::ZERO
    }

    fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }

    fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }

    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        let ids = &self.params.spork_ids;
        if spork.spork_id == ids.dynamic_plasma.spork_id {
            Ok(*self
                .dynamic_plasma
                .read()
                .unwrap_or_else(|e| e.into_inner()))
        } else if spork.spork_id == ids.accelerator.spork_id {
            Ok(*self.accelerator.read().unwrap_or_else(|e| e.into_inner()))
        } else if spork.spork_id == ids.bridge_and_liquidity.spork_id {
            Ok(*self
                .bridge_and_liquidity
                .read()
                .unwrap_or_else(|e| e.into_inner()))
        } else if spork.spork_id == ids.htlc.spork_id {
            Ok(*self.htlc.read().unwrap_or_else(|e| e.into_inner()))
        } else if spork.spork_id == ids.ptlc.spork_id {
            Ok(*self.ptlc.read().unwrap_or_else(|e| e.into_inner()))
        } else {
            Ok(false)
        }
    }
}

/// Configurable consensus [`PillarReader`] for unit tests.
pub(crate) struct TestPillarReader {
    pub ticker: Arc<dyn Ticker>,
}

impl TestPillarReader {
    pub fn new(start_unix: i64, epoch_duration: Duration) -> Self {
        Self {
            ticker: Arc::new(new_ticker(
                unix_secs_to_system_time(start_unix),
                epoch_duration,
            )),
        }
    }
}

impl PillarReader for TestPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
        Ok(HashMap::new())
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        Arc::clone(&self.ticker)
    }

    fn epoch_stats(&self, _: u64) -> Result<Option<EpochStats>, ConsensusError> {
        Ok(Some(EpochStats::default()))
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        _: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        Ok(HashMap::new())
    }
}

/// Convenience builder for a standalone [`EmbeddedVmCtx<'static>`] anchored at `height` and
/// `frontier_unix`, with `genesis_unix = 0` and epoch duration from `params`.
pub(crate) fn make_test_context(
    contract: Address,
    height: u64,
    frontier_unix: i64,
    params: Arc<ProtocolParams>,
) -> EmbeddedVmCtx<'static> {
    let (ctx, _, _) = make_test_env(contract, height, frontier_unix, 0, false, params);
    ctx
}

/// Returns `(context, momentum_store, cache_store)` so tests can mutate height, timestamp,
/// active pillars, tokens, and spork flags dynamically between calls.
pub(crate) fn make_test_env(
    contract: Address,
    height: u64,
    frontier_unix: i64,
    genesis_unix: i64,
    dynamic_plasma: bool,
    params: Arc<ProtocolParams>,
) -> (
    EmbeddedVmCtx<'static>,
    Arc<TestMomentumStore>,
    Arc<TestCacheStore>,
) {
    let reader: Arc<dyn PillarReader> =
        Arc::new(TestPillarReader::new(genesis_unix, params.epoch_duration));
    make_test_env_over(
        StateView::Empty,
        reader,
        contract,
        height,
        frontier_unix,
        genesis_unix,
        dynamic_plasma,
        params,
    )
}

/// [`make_test_env`] over existing account state `base` and a caller-supplied `reader`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn make_test_env_over(
    base: StateView<'_>,
    reader: Arc<dyn PillarReader>,
    contract: Address,
    height: u64,
    frontier_unix: i64,
    genesis_unix: i64,
    dynamic_plasma: bool,
    params: Arc<ProtocolParams>,
) -> (
    EmbeddedVmCtx<'_>,
    Arc<TestMomentumStore>,
    Arc<TestCacheStore>,
) {
    let m_store = Arc::new(TestMomentumStore::new(
        height,
        frontier_unix,
        genesis_unix,
        Arc::clone(&params),
    ));
    let cache = Arc::new(TestCacheStore::new(Arc::clone(&params), dynamic_plasma));
    let ctx = EmbeddedVmCtx::new(
        contract,
        FlatOverlay::for_nom(base),
        m_store.to_momentum_store(),
        Arc::clone(&cache) as Arc<dyn CacheReader>,
        reader,
        params,
    );
    (ctx, m_store, cache)
}
