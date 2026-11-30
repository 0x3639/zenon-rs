//! Concrete [`MomentumVmContext`] implementation (`vm/vm_context/momentum_context.go`).

use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_chain::momentum::new_genesis_store_with_params;
use zenon_chain::store::{Account, AccountMailbox, Genesis, Momentum};
use zenon_chain::ChainError;
use zenon_common::db::{Db, Patch};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};

use super::interfaces::MomentumVmContext;

/// Concrete implementation of [`MomentumVmContext`] (`vm_context.momentumVMContext`).
pub struct MomentumVmContextImpl {
    momentum: Arc<dyn Momentum>,
    params: Arc<ProtocolParams>,
}

/// Wraps a momentum store (at the momentum's predecessor) as a [`MomentumVmContextImpl`] using
/// default Alphanet [`ProtocolParams`] (`vm_context.NewMomentumVMContext`).
pub fn new_momentum_vm_context(store: Arc<dyn Momentum>) -> MomentumVmContextImpl {
    new_momentum_vm_context_with_params(store, Arc::new(ProtocolParams::default()))
}

/// Wraps a momentum store as a [`MomentumVmContextImpl`] with explicit [`ProtocolParams`].
pub fn new_momentum_vm_context_with_params(
    store: Arc<dyn Momentum>,
    params: Arc<ProtocolParams>,
) -> MomentumVmContextImpl {
    MomentumVmContextImpl {
        momentum: store,
        params,
    }
}

/// Returns a context over an empty in-memory momentum store for building the genesis momentum
/// (`vm_context.NewGenesisMomentumVMContext`).
pub fn new_genesis_momentum_vm_context() -> MomentumVmContextImpl {
    new_genesis_momentum_vm_context_with_params(Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`new_genesis_momentum_vm_context`].
pub fn new_genesis_momentum_vm_context_with_params(
    params: Arc<ProtocolParams>,
) -> MomentumVmContextImpl {
    let store = new_genesis_store_with_params(Arc::clone(&params));
    MomentumVmContextImpl {
        momentum: store,
        params,
    }
}

impl Genesis for MomentumVmContextImpl {
    fn chain_identifier(&self) -> u64 {
        self.momentum.chain_identifier()
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.momentum.is_genesis_momentum(hash)
    }

    fn get_genesis_momentum(&self) -> NomMomentum {
        self.momentum.get_genesis_momentum()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.momentum.get_genesis_transaction()
    }

    fn get_spork_address(&self) -> Option<Address> {
        self.momentum.get_spork_address()
    }
}

impl Momentum for MomentumVmContextImpl {
    fn identifier(&self) -> HashHeight {
        self.momentum.identifier()
    }

    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        self.momentum.get_frontier_momentum()
    }

    fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<NomMomentum>, ChainError> {
        self.momentum.get_momentum_by_hash(hash)
    }

    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        self.momentum.get_momentum_by_height(height)
    }

    fn get_account_block(&self, header: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
        self.momentum.get_account_block(header)
    }

    fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.momentum.get_frontier_account_block(address)
    }

    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.momentum.get_account_block_by_hash(hash)
    }

    fn get_account_block_by_height(
        &self,
        address: Address,
        height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.momentum.get_account_block_by_height(address, height)
    }

    fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        self.momentum
            .get_account_blocks_by_height(address, height, count)
    }

    fn get_momentums_by_hash(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        self.momentum
            .get_momentums_by_hash(block_hash, higher, count)
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        self.momentum.get_momentums_by_height(height, higher, count)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<NomMomentum>, ChainError> {
        self.momentum.get_momentum_before_time(timestamp)
    }

    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
        self.momentum.prefetch_momentum(momentum)
    }

    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.momentum.get_block_which_receives(hash)
    }

    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        self.momentum.get_block_confirmation_height(hash)
    }

    fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        self.momentum.get_all_defined_sporks()
    }

    fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
        self.momentum.get_active_pillars()
    }

    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        self.momentum.is_spork_active(implemented)
    }

    fn get_stake_beneficial_amount(&self, addr: Address) -> Result<BigInt, ChainError> {
        self.momentum.get_stake_beneficial_amount(addr)
    }

    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        self.momentum.get_plasma_variables()
    }

    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        self.momentum.get_token_info_by_ts(ts)
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        self.momentum.compute_pillar_delegations()
    }

    fn get_account_store(&self, address: Address) -> Arc<dyn Account> {
        self.momentum.get_account_store(address)
    }

    fn get_account_db(&self, address: Address) -> Arc<dyn Db> {
        self.momentum.get_account_db(address)
    }

    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        self.momentum.get_account_mailbox(address)
    }

    fn snapshot(&self) -> Arc<dyn Momentum> {
        self.momentum.snapshot()
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        self.momentum.changes()
    }

    fn add_account_block_transaction(
        &self,
        header: AccountHeader,
        patch: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.momentum.add_account_block_transaction(header, patch)
    }
}

impl MomentumVmContext for MomentumVmContextImpl {
    fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }
}
