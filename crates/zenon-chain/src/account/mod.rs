//! Per-account chain state (`AccountStore`) and incoming send mailbox (`mailbox`).
//!
//! 1:1 port of Go `chain/account/` and `chain/account/mailbox/`.

pub mod account_block;
pub mod balance;
pub mod keys;
pub mod mailbox;
pub mod plasma;
pub mod received;
pub mod sequencer;
pub mod store;

pub use keys::{
    BALANCE_KEY_PREFIX, CHAIN_PLASMA_KEY, RECEIVED, RECEIVED_BLOCK_PREFIX, RECEIVE_STATUS_UNKNOWN,
    SEQUENCER_LAST_RECEIVED_KEY, STORAGE_KEY_PREFIX,
};
pub use store::{new_account_store, AccountStore};
