//! Per-account chain and mailbox interfaces (`store.Account`, `store.AccountMailbox`).
//!
//! 1:1 port of Go `chain/store/account.go`.

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_common::db::{Db, Patch};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_nom::AccountBlock;

use crate::error::ChainError;

/// View over one account chain at a specific version (`store.Account`).
pub trait Account: Send + Sync {
    /// Hash-height of the frontier account block (`HashHeight::ZERO` if empty).
    fn identifier(&self) -> HashHeight;
    /// Owning account address.
    fn address(&self) -> Address;

    /// Embedded-contract key-value storage (`DisableNotFound` view over prefix `0x04`).
    fn storage(&self) -> Arc<dyn Db>;

    /// Returns the frontier account block, or `Ok(None)` if empty.
    fn frontier(&self) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns the account block with `hash`, or `Ok(None)` if absent.
    fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns the account block at `height`, or `Ok(None)` if absent.
    fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError>;
    /// Returns up to `count` blocks starting from `height` ascending, capped at the frontier.
    fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError>;

    /// Returns the balance for `zts` (`0` if never written).
    fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError>;
    /// Sets the balance for `zts` using 32-byte BE `BigIntToBytes` encoding.
    fn set_balance(&self, zts: ZenonTokenStandard, balance: &BigInt) -> Result<(), ChainError>;
    /// Returns all recorded `(zts -> balance)` pairs for this account.
    fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError>;

    /// Returns cumulative `FusedPlasma` consumed by this account chain.
    fn get_chain_plasma(&self) -> Result<BigInt, ChainError>;
    /// Adds `add` to this account's cumulative chain plasma counter.
    fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError>;

    /// Marks incoming send block `hash` as received by this account.
    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError>;
    /// Returns `true` if `hash` has already been marked received.
    fn is_received(&self, hash: Hash) -> bool;

    /// Returns the next unconsumed send-block header from `mailbox`'s FIFO sequencer, or `None`
    /// when drained. Panics if `mailbox.address() != self.address()`.
    fn sequencer_front(
        &self,
        mailbox: &dyn AccountMailbox,
    ) -> Result<Option<AccountHeader>, ChainError>;
    /// Advances the consumed sequencer cursor by 1.
    fn sequencer_pop_front(&self);

    /// Applies `patch` onto the underlying account database.
    fn apply(&self, patch: &Patch) -> Result<(), ChainError>;
    /// Returns a copy-on-write snapshot of this account store.
    fn snapshot(&self) -> Arc<dyn Account>;
    /// Exports accumulated overlay writes as a [`Patch`].
    fn changes(&self) -> Result<Patch, ChainError>;
}

/// Per-address incoming send-block tracker stored under the momentum ledger
/// (`store.AccountMailbox`).
pub trait AccountMailbox: Send + Sync {
    /// Owning account address.
    fn address(&self) -> Address;
    /// Returns a copy-on-write snapshot of this mailbox.
    fn snapshot(&self) -> Arc<dyn AccountMailbox>;

    /// Records incoming send `hash` in both the permanent (`0x04`) and pending (`0x05`) indexes.
    fn mark_as_unreceived(&self, hash: Hash) -> Result<(), ChainError>;
    /// Removes `hash` from the pending index (`0x05`) only.
    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError>;
    /// Maps send-block `hash` to the header of the receive block that consumed it (`0x06`).
    fn mark_block_that_receives(
        &self,
        hash: Hash,
        receive_header: AccountHeader,
    ) -> Result<(), ChainError>;

    /// Returns the header of the receive block that consumed `from_hash`, or `Ok(None)` if none.
    fn get_block_which_receives(
        &self,
        from_hash: Hash,
    ) -> Result<Option<AccountHeader>, ChainError>;
    /// Returns up to `at_most` pending unreceived send-block hashes in ascending byte order.
    fn get_unreceived_account_block_hashes(&self, at_most: u64) -> Result<Vec<Hash>, ChainError>;
    /// Visits pending unreceived send-block hashes in ascending byte order, stopping when `fn_cb`
    /// returns `Ok(false)` or `Err(_)`.
    fn for_each_unreceived_account_block_hash(
        &self,
        fn_cb: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError>;

    /// Appends `header` to the embedded contract's 1-based FIFO sequencer queue.
    fn sequencer_push_back(&self, header: AccountHeader);
    /// Returns the total number of headers pushed to this mailbox's sequencer.
    fn sequencer_size(&self) -> Result<u64, ChainError>;
    /// Reads the sequencer header at 1-based `height`, or `Ok(None)` if absent.
    fn sequencer_by_height(&self, height: u64) -> Result<Option<AccountHeader>, ChainError>;
}
