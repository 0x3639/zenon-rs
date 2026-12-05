//! Read-only derived chain-cache view interface (`CacheReader`, `CacheStoreAt`).
//!
//! Retained as a thin trait so `AcknowledgementRequirement` unit tests can inject mock cache
//! views without spinning up a full `VersionedStore`.

use std::sync::Arc;

use zenon_common::math::U256;
use zenon_common::types::{Address, HashHeight, ImplementedSpork};

use crate::error::ChainError;

/// Read-only view of the derived chain cache anchored at [`CacheReader::identifier`].
pub trait CacheReader: Send + Sync {
    /// Momentum identifier at which reads through this view are anchored.
    fn identifier(&self) -> HashHeight;
    /// Fused QSR amount backing `address`'s plasma as of [`Self::identifier`].
    fn get_stake_beneficial_amount(&self, address: Address) -> Result<U256, ChainError>;
    /// Cumulative chain plasma consumed by `address` as of [`Self::identifier`].
    fn get_chain_plasma(&self, address: Address) -> Result<U256, ChainError>;
    /// Whether `implemented` is active as of [`Self::identifier`] (always `false` at height 1).
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError>;
}

/// Callback returning a read-only cache view anchored at a committed momentum, or `None` if
/// unavailable (`chain.CacheStoreAt`).
pub type CacheStoreAt = Arc<dyn Fn(HashHeight) -> Option<Arc<dyn CacheReader>> + Send + Sync>;
