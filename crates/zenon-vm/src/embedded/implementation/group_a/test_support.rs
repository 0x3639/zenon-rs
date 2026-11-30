//! Shared in-memory test harness for Group A embedded contract unit tests.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use parking_lot::RwLock;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_chain::account::new_account_store;
use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum};
use zenon_chain::ChainError;
use zenon_common::db::{new_mem_db, Db, Patch};
use zenon_common::params::ProtocolParams;
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};

use crate::vm_context::{new_account_context_with_params, AccountVmContextImpl};

/// Mutable test momentum store backing Group A unit tests.
pub(crate) struct TestMomentumStore {
    pub frontier: RwLock<NomMomentum>,
    pub genesis: NomMomentum,
    pub pillars: RwLock<Vec<PillarInfo>>,
    pub tokens: RwLock<HashMap<ZenonTokenStandard, TokenInfo>>,
    pub account_dbs: RwLock<HashMap<Address, Arc<dyn Db>>>,
}

impl TestMomentumStore {
    pub fn new(height: u64, frontier_unix: i64, genesis_unix: i64) -> Self {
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
        Self {
            frontier: RwLock::new(frontier),
            genesis,
            pillars: RwLock::new(Vec::new()),
            tokens: RwLock::new(HashMap::new()),
            account_dbs: RwLock::new(HashMap::new()),
        }
    }

    pub fn set_height(&self, height: u64) {
        self.frontier.write().height = height;
    }

    pub fn set_pillars(&self, pillars: Vec<PillarInfo>) {
        *self.pillars.write() = pillars;
    }
}

impl Genesis for TestMomentumStore {
    fn chain_identifier(&self) -> u64 {
        100
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.genesis.hash
    }
    fn get_genesis_momentum(&self) -> NomMomentum {
        self.genesis.clone()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.genesis.clone(), Patch::new())
    }
    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

impl Momentum for TestMomentumStore {
    fn identifier(&self) -> HashHeight {
        self.frontier.read().identifier()
    }
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        Ok(Some(self.frontier.read().clone()))
    }
    fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
        Ok(None)
    }
    fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_frontier_account_block(&self, _: Address) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_account_block_by_height(
        &self,
        _: Address,
        _: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_account_blocks_by_height(
        &self,
        _: Address,
        _: u64,
        _: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        Ok(Vec::new())
    }
    fn get_momentums_by_hash(
        &self,
        _: Hash,
        _: bool,
        _: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        Ok(Vec::new())
    }
    fn get_momentums_by_height(
        &self,
        _: u64,
        _: bool,
        _: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        Ok(Vec::new())
    }
    fn get_momentum_before_time(&self, _: SystemTime) -> Result<Option<NomMomentum>, ChainError> {
        Ok(None)
    }
    fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
        unreachable!()
    }
    fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
        Ok(0)
    }
    fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        Ok(Vec::new())
    }
    fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
        Ok(self.pillars.read().clone())
    }
    fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(false)
    }
    fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        Ok(PlasmaVariables::default())
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        self.tokens
            .read()
            .get(&ts)
            .cloned()
            .ok_or_else(|| ChainError::Other("data non existent".into()))
    }
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(Vec::new())
    }
    fn get_account_store(&self, addr: Address) -> Arc<dyn Account> {
        let db = self.get_account_db(addr);
        new_account_store(addr, db)
    }
    fn get_account_db(&self, addr: Address) -> Arc<dyn Db> {
        self.account_dbs
            .read()
            .get(&addr)
            .cloned()
            .unwrap_or_else(new_mem_db)
    }
    fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
        unreachable!()
    }
    fn snapshot(&self) -> Arc<dyn Momentum> {
        unreachable!()
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
    fn add_account_block_transaction(
        &self,
        _: AccountHeader,
        _: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

/// Configurable spork cache store for unit tests.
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

impl Cache for TestCacheStore {
    fn identifier(&self) -> HashHeight {
        HashHeight::ZERO
    }
    fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        let ids = &self.params.spork_ids;
        if spork.spork_id == ids.dynamic_plasma.spork_id {
            Ok(*self.dynamic_plasma.read())
        } else if spork.spork_id == ids.accelerator.spork_id {
            Ok(*self.accelerator.read())
        } else if spork.spork_id == ids.bridge_and_liquidity.spork_id {
            Ok(*self.bridge_and_liquidity.read())
        } else if spork.spork_id == ids.htlc.spork_id {
            Ok(*self.htlc.read())
        } else if spork.spork_id == ids.ptlc.spork_id {
            Ok(*self.ptlc.read())
        } else {
            Ok(false)
        }
    }
    fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
}

/// Configurable consensus `PillarReader` for unit tests.
pub(crate) struct TestPillarReader {
    pub ticker: Arc<dyn Ticker>,
}

impl TestPillarReader {
    pub fn new(start_unix: i64, epoch_duration: std::time::Duration) -> Self {
        Self {
            ticker: Arc::new(new_ticker(
                unix_secs_to_system_time(start_unix),
                epoch_duration,
            )),
        }
    }
}

impl PillarReader for TestPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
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

/// Convenience builder for a standalone [`AccountVmContextImpl`] anchored at `height` and
/// `frontier_unix`, with `genesis_unix = 0` and epoch duration from `params`.
pub(crate) fn make_test_context(
    contract: Address,
    height: u64,
    frontier_unix: i64,
    params: Arc<ProtocolParams>,
) -> AccountVmContextImpl {
    let m_store = Arc::new(TestMomentumStore::new(height, frontier_unix, 0));
    let cache = Arc::new(TestCacheStore::new(Arc::clone(&params), false));
    let reader = Arc::new(TestPillarReader::new(0, params.epoch_duration));
    new_account_context_with_params(
        Some(m_store),
        Some(new_account_store(contract, new_mem_db())),
        Some(cache),
        Some(reader),
        params,
    )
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
    AccountVmContextImpl,
    Arc<TestMomentumStore>,
    Arc<TestCacheStore>,
) {
    let m_store = Arc::new(TestMomentumStore::new(height, frontier_unix, genesis_unix));
    let cache = Arc::new(TestCacheStore::new(Arc::clone(&params), dynamic_plasma));
    let reader = Arc::new(TestPillarReader::new(genesis_unix, params.epoch_duration));
    let ctx = new_account_context_with_params(
        Some(Arc::clone(&m_store) as Arc<dyn Momentum>),
        Some(new_account_store(contract, new_mem_db())),
        Some(Arc::clone(&cache) as Arc<dyn Cache>),
        Some(reader),
        params,
    );
    (ctx, m_store, cache)
}
