//! Network of Momentum dual-ledger chain orchestration, O(1) materialized indexes,
//! account/momentum/cache stores, account & momentum pools, momentum event hub, and
//! acknowledgement recency rules.

#![forbid(unsafe_code)]

pub mod account;
pub mod account_pool;
pub mod acknowledgement_recency;
pub mod admission_fence;
pub mod cache;
pub mod chain;
pub mod chain_cache;
pub mod error;
pub mod indexes;
pub mod interface;
pub mod momentum;
pub mod momentum_events;
pub mod momentum_overlay;
pub mod momentum_pool;
pub mod store;
#[cfg(feature = "test-hooks")]
pub mod test_hooks;

pub use account_pool::{
    new_account_pool, new_account_pool_with_params, AccountPool, AccountPoolImpl, PoolAccountStore,
    PriceGrace, Stable, UncommittedBlockMeta, UncommittedHeadPeek, UncommittedHeadRef,
    UncommittedSnapshot,
};
pub use acknowledgement_recency::AcknowledgementRequirement;
pub use admission_fence::{
    AdmissionAttempt, AdmissionTicket, AdmissionWaitPolicy, ParkSlots,
    MAX_ADMISSION_REORG_ATTEMPTS, MAX_ADMISSION_REORG_WAIT,
};
pub use chain::{
    new_chain, new_chain_with_params, Chain, ChainImpl, PLASMA_PROFILE_METADATA_KEY,
    SPORK_ADDRESS_METADATA_KEY,
};
pub use chain_cache::{new_chain_cache, ChainCache};
pub use error::{is_acknowledgement_rejection, ChainError, JoinedErrors};
pub use indexes::{DelegationIndex, SporkIndex, TimestampIndex};
pub use interface::{InsertGuard, MomentumEventListener};
pub use momentum_events::MomentumEventHub;
pub use momentum_overlay::{AccountStates, MomentumOverlay};
pub use momentum_pool::{
    got_all_active_sporks_implemented, new_momentum_pool, new_momentum_pool_with_params,
    MomentumPool, MomentumPoolImpl, MomentumStepper, RemovedMomentum,
};
pub use store::{CacheReader, CacheStoreAt, Genesis};
#[cfg(feature = "test-hooks")]
pub use test_hooks::ChainTestHooks;
