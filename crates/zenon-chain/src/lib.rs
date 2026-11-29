//! Network of Momentum dual-ledger chain orchestration, account/momentum/cache stores,
//! account & momentum pools, momentum event hub, and acknowledgement recency rules.
//!
//! 1:1 port of Go `chain/` (`store`, `account`, `account/mailbox`, `momentum`, `cache`,
//! `cache/storage`, and root `chain`).

#![forbid(unsafe_code)]

pub mod account;
pub mod account_pool;
pub mod acknowledgement_recency;
pub mod cache;
pub mod chain;
pub mod chain_cache;
pub mod error;
pub mod interface;
pub mod momentum;
pub mod momentum_events;
pub mod momentum_pool;
pub mod store;

pub use account_pool::{
    higher_priced_block, new_account_pool, new_account_pool_with_params, AccountPoolImpl, Stable,
    UncommittedSnapshot, MAX_DETAILED_MOMENTUM_WIRE_SIZE, OVERSIZED_REPORT_MEMORY,
};
pub use acknowledgement_recency::{
    check_opt_requirement, filter_opt_requirement, AcknowledgementRequirement, CacheStoreAt,
};
pub use chain::{new_chain, new_chain_with_params, ChainDb, ChainImpl, SPORK_ADDRESS_METADATA_KEY};
pub use chain_cache::{new_chain_cache, ChainCacheImpl};
pub use error::{is_acknowledgement_rejection, ChainError};
pub use interface::{
    AccountPool, Chain, ChainCache, InsertGuard, MomentumEventListener, MomentumEventManager,
    MomentumPool,
};
pub use momentum_events::MomentumEventHub;
pub use momentum_pool::{
    got_all_active_sporks_implemented, new_momentum_pool, new_momentum_pool_with_params,
    MomentumPoolImpl, RemovedMomentum,
};
