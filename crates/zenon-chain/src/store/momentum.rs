//! Momentum ledger store interface (`store.Momentum`).
//!
//! 1:1 port of Go `chain/store/momentum.go`.

use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_common::db::{Db, Patch};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum as NomMomentum};

use crate::error::ChainError;

use super::account::{Account, AccountMailbox};
use super::genesis::Genesis;

/// View over the momentum ledger at a specific version (`store.Momentum`).
pub trait Momentum: Genesis + Send + Sync {
    /// Frontier momentum's `(Hash, Height)` identifier (`HashHeight::ZERO` if empty).
    fn identifier(&self) -> HashHeight;
    /// Returns the frontier momentum, or `Ok(None)` if empty.
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError>;
    /// Returns the momentum with `hash`, or `Ok(None)` if unknown.
    fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<NomMomentum>, ChainError>;
    /// Returns the momentum at `height`, or `Ok(None)` if absent.
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError>;

    /// Returns the confirmed account block matching `header` (verifying hash match), or `Ok(None)`
    /// if the account has no block at `header.hash_height.height`.
    fn get_account_block(&self, header: AccountHeader) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns the confirmed frontier account block for `address`.
    fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns the confirmed account block with `hash`, or `Ok(None)` if unknown/unconfirmed.
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns the confirmed account block of `address` at `height`.
    fn get_account_block_by_height(
        &self,
        address: Address,
        height: u64,
    ) -> Result<Option<AccountBlock>, ChainError>;

    // Range queries

    /// Returns up to `count` confirmed account blocks of `address` ascending from `height`.
    fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError>;
    /// Returns up to `count` momentums starting from the momentum with `block_hash` (empty if unknown).
    fn get_momentums_by_hash(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError>;
    /// Returns up to `count` momentums ascending (`higher = true`) or descending (`higher = false`)
    /// relative to `height`.
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError>;
    /// Returns the most recent momentum whose timestamp is strictly before `timestamp`.
    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<NomMomentum>, ChainError>;
    /// Expands `momentum`'s content headers into a [`DetailedMomentum`].
    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<DetailedMomentum, ChainError>;

    // Unreceived

    /// Returns the confirmed receive block that consumed send-block `hash`, or `Ok(None)`.
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError>;

    // Confirmed

    /// Returns the confirmation momentum height for `hash`, or `0` if unconfirmed.
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError>;

    // Embedded contract read helpers

    /// Returns all sporks defined in the spork embedded contract.
    fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError>;
    /// Returns all currently active pillars.
    fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError>;
    /// Returns whether `implemented` is active at this store's frontier height (always `false` at height 1).
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError>;
    /// Returns the fused QSR amount credited to beneficiary `addr`.
    fn get_stake_beneficial_amount(&self, addr: Address) -> Result<BigInt, ChainError>;
    /// Returns the on-chain Dynamic Plasma variables (falling back to defaults if unset).
    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError>;
    /// Returns token info for `ts` from the token embedded contract.
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError>;
    /// Computes active pillar delegation totals and backer maps sorted descending by weight.
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError>;

    /// Returns a copy-on-write snapshot account store for `address`.
    fn get_account_store(&self, address: Address) -> Arc<dyn Account>;
    /// Returns a copy-on-write snapshot DB of `address`'s account subset.
    fn get_account_db(&self, address: Address) -> Arc<dyn Db>;
    /// Returns a copy-on-write snapshot mailbox for `address`.
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox>;

    /// Returns a copy-on-write snapshot of this momentum store.
    fn snapshot(&self) -> Arc<dyn Momentum>;
    /// Exports accumulated overlay writes as a [`Patch`].
    fn changes(&self) -> Result<Patch, ChainError>;

    /// Applies a confirmed account block's state patch and updates derived indexes.
    fn add_account_block_transaction(
        &self,
        header: AccountHeader,
        patch: Option<&Patch>,
    ) -> Result<(), ChainError>;
}
