//! Concrete [`AccountVmContext`] implementation (`vm/vm_context/account_context.go`).

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_chain::account::new_account_store;
use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
use zenon_chain::ChainError;
use zenon_common::db::{new_mem_db, Db, Patch};
use zenon_common::params::ProtocolParams;
use zenon_common::ticker::Ticker;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, PillarDelegationDetail, ZenonTokenStandard,
};
use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
use zenon_nom::{AccountBlock, Momentum as NomMomentum};

use super::interfaces::AccountVmContext;

/// Concrete implementation of [`AccountVmContext`] (`vm_context.accountVmContext`).
pub struct AccountVmContextImpl {
    pub(super) account_store_snapshot: Option<Arc<dyn Account>>,
    pub(super) account: Option<Arc<dyn Account>>,
    pub(super) momentum_store: Option<Arc<dyn Momentum>>,
    pub(super) cache_store: Option<Arc<dyn Cache>>,
    pub(super) pillar_reader: Option<Arc<dyn PillarReader>>,
    pub(super) params: Arc<ProtocolParams>,
}

impl AccountVmContextImpl {
    #[inline]
    pub(super) fn account_ref(&self) -> &dyn Account {
        self.account
            .as_deref()
            .expect("account vm context has no account store")
    }

    #[inline]
    pub(super) fn pillar_reader_ref(&self) -> &dyn PillarReader {
        self.pillar_reader
            .as_deref()
            .expect("account vm context has no pillar reader")
    }

    #[inline]
    pub(super) fn momentum_store_ref(&self) -> &dyn Momentum {
        self.momentum_store
            .as_deref()
            .expect("account vm context has no momentum store")
    }

    #[inline]
    pub(super) fn cache_store_ref(&self) -> &dyn Cache {
        self.cache_store
            .as_deref()
            .expect("account vm context has no cache store")
    }
}

/// Assembles an [`AccountVmContextImpl`] using default Alphanet [`ProtocolParams`]
/// (`vm_context.NewAccountContext`).
pub fn new_account_context(
    momentum_store: Option<Arc<dyn Momentum>>,
    account: Option<Arc<dyn Account>>,
    cache_store: Option<Arc<dyn Cache>>,
    pillar_reader: Option<Arc<dyn PillarReader>>,
) -> AccountVmContextImpl {
    new_account_context_with_params(
        momentum_store,
        account,
        cache_store,
        pillar_reader,
        Arc::new(ProtocolParams::default()),
    )
}

/// Assembles an [`AccountVmContextImpl`] with explicit per-instance [`ProtocolParams`].
pub fn new_account_context_with_params(
    momentum_store: Option<Arc<dyn Momentum>>,
    account: Option<Arc<dyn Account>>,
    cache_store: Option<Arc<dyn Cache>>,
    pillar_reader: Option<Arc<dyn PillarReader>>,
    params: Arc<ProtocolParams>,
) -> AccountVmContextImpl {
    AccountVmContextImpl {
        account_store_snapshot: None,
        account,
        momentum_store,
        cache_store,
        pillar_reader,
        params,
    }
}

/// Returns a context over an empty in-memory account store for `address`, with no momentum store,
/// no cache store, and no pillar reader (`vm_context.NewGenesisAccountContext`).
pub fn new_genesis_account_context(address: Address) -> AccountVmContextImpl {
    new_genesis_account_context_with_params(address, Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`new_genesis_account_context`].
pub fn new_genesis_account_context_with_params(
    address: Address,
    params: Arc<ProtocolParams>,
) -> AccountVmContextImpl {
    new_account_context_with_params(
        None,
        Some(new_account_store(address, new_mem_db())),
        None,
        None,
        params,
    )
}

impl PillarReader for AccountVmContextImpl {
    fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
        self.pillar_reader_ref().get_pillar_weights()
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        self.pillar_reader_ref().epoch_ticker()
    }

    fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
        self.pillar_reader_ref().epoch_stats(epoch)
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        self.pillar_reader_ref()
            .get_pillar_delegations_by_epoch(epoch)
    }
}

impl Account for AccountVmContextImpl {
    fn identifier(&self) -> HashHeight {
        self.account_ref().identifier()
    }

    fn address(&self) -> Address {
        self.account_ref().address()
    }

    fn storage(&self) -> Arc<dyn Db> {
        self.account_ref().storage()
    }

    fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
        self.account_ref().frontier()
    }

    fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.account_ref().by_hash(hash)
    }

    fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
        self.account_ref().by_height(height)
    }

    fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
        self.account_ref().more_by_height(height, count)
    }

    fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
        self.account_ref().get_balance(zts)
    }

    fn set_balance(&self, zts: ZenonTokenStandard, balance: &BigInt) -> Result<(), ChainError> {
        self.account_ref().set_balance(zts, balance)
    }

    fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
        self.account_ref().get_balance_map()
    }

    fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
        self.account_ref().get_chain_plasma()
    }

    fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
        self.account_ref().add_chain_plasma(add)
    }

    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
        self.account_ref().mark_as_received(hash)
    }

    fn is_received(&self, hash: Hash) -> bool {
        self.account_ref().is_received(hash)
    }

    fn sequencer_front(
        &self,
        mailbox: &dyn AccountMailbox,
    ) -> Result<Option<AccountHeader>, ChainError> {
        self.account_ref().sequencer_front(mailbox)
    }

    fn sequencer_pop_front(&self) {
        self.account_ref().sequencer_pop_front()
    }

    fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
        self.account_ref().apply(patch)
    }

    fn snapshot(&self) -> Arc<dyn Account> {
        self.account_ref().snapshot()
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        self.account_ref().changes()
    }
}

impl AccountVmContext for AccountVmContextImpl {
    fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    fn cache_store(&self) -> Option<Arc<dyn Cache>> {
        self.cache_store.clone()
    }

    fn momentum_store(&self) -> Option<Arc<dyn Momentum>> {
        self.momentum_store.clone()
    }

    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        self.state_get_frontier_momentum()
    }

    fn get_genesis_momentum(&self) -> NomMomentum {
        self.state_get_genesis_momentum()
    }

    fn save(&mut self) {
        self.lifecycle_save();
    }

    fn reset(&mut self) {
        self.lifecycle_reset();
    }

    fn done(&mut self) {
        self.lifecycle_done();
    }

    fn add_balance(&self, ts: &ZenonTokenStandard, amount: &BigInt) {
        self.balance_add(ts, amount);
    }

    fn sub_balance(&self, ts: &ZenonTokenStandard, amount: &BigInt) {
        self.balance_sub(ts, amount);
    }

    fn is_accelerator_spork_enforced(&self) -> bool {
        self.spork_is_accelerator_enforced()
    }

    fn is_htlc_spork_enforced(&self) -> bool {
        self.spork_is_htlc_enforced()
    }

    fn is_bridge_and_liquidity_spork_enforced(&self) -> bool {
        self.spork_is_bridge_and_liquidity_enforced()
    }

    fn is_dynamic_plasma_spork_enforced(&self) -> bool {
        self.spork_is_dynamic_plasma_enforced()
    }

    fn is_ptlc_spork_enforced(&self) -> bool {
        self.spork_is_ptlc_enforced()
    }
}
