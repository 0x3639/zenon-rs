//! Derived chain-cache store interface (`store.Cache`).
//!
//! 1:1 port of Go `chain/store/cache.go`.

use num_bigint::BigInt;
use zenon_common::db::Patch;
use zenon_common::types::{Address, HashHeight, ImplementedSpork};
use zenon_nom::DetailedMomentum;

use crate::error::ChainError;

/// Read/write view of the derived chain cache as of [`Cache::identifier`] (`store.Cache`).
pub trait Cache: Send + Sync {
    /// Momentum identifier at which reads through this view are anchored.
    fn identifier(&self) -> HashHeight;
    /// Fused QSR amount backing `address`'s plasma as of [`Self::identifier`].
    fn get_stake_beneficial_amount(&self, address: Address) -> Result<BigInt, ChainError>;
    /// Cumulative chain plasma consumed by `address` as of [`Self::identifier`].
    fn get_chain_plasma(&self, address: Address) -> Result<BigInt, ChainError>;
    /// Whether `implemented` is active as of [`Self::identifier`] (always `false` at height 1).
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError>;

    /// Folds `detailed`'s ledger state `changes` into this view's in-memory change set and prunes
    /// superseded per-account history entries.
    fn apply_momentum(
        &self,
        detailed: &DetailedMomentum,
        changes: &Patch,
    ) -> Result<(), ChainError>;
    /// Exports the accumulated cache writes as a [`Patch`].
    fn changes(&self) -> Result<Patch, ChainError>;
}
