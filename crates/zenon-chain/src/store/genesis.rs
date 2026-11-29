//! Read-only genesis configuration view (`store.Genesis`).
//!
//! 1:1 port of Go `chain/store/genesis.go`.

use zenon_common::types::{Address, Hash};
use zenon_nom::{Momentum, MomentumTransaction};

/// Read-only view of the genesis configuration carried by the momentum store and `Chain`.
pub trait Genesis: Send + Sync {
    /// Network chain identifier (`ChainIdentifier`).
    fn chain_identifier(&self) -> u64;
    /// Reports whether `hash` equals the genesis momentum hash.
    fn is_genesis_momentum(&self, hash: Hash) -> bool;
    /// Returns the genesis momentum (height 1).
    fn get_genesis_momentum(&self) -> Momentum;
    /// Returns the genesis [`MomentumTransaction`] that creates the initial state.
    fn get_genesis_transaction(&self) -> MomentumTransaction;
    /// Returns the address authorized to create/activate sporks, if configured.
    fn get_spork_address(&self) -> Option<Address>;
}
