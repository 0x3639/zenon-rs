//! Momentum ledger store (`MomentumStore`) backed by a momentum-chain database version.
//!
//! 1:1 port of Go `chain/momentum/`.

pub mod account_block;
pub mod balance;
pub mod confirmed;
pub mod embedded;
pub mod keys;
pub mod ledger_store;
#[allow(clippy::module_inception)]
pub mod momentum;
pub mod range;
pub mod unreceived;

pub use keys::{
    ACCOUNT_HEADER_BY_HASH_PREFIX, ACCOUNT_MAILBOX_PREFIX, ACCOUNT_STORE_PREFIX,
    ACCOUNT_ZNN_BALANCE_PREFIX, BLOCK_CONFIRMATION_HEIGHT_PREFIX,
};
pub use ledger_store::{
    new_genesis_store, new_genesis_store_with_params, new_store, new_store_with_params,
    MomentumStore,
};
