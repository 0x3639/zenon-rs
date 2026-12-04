//! Cached per-address ZNN balance index in the momentum store (`chain/momentum/balance.go`).

use zenon_common::bytes::u256_to_bytes;
use zenon_common::math::U256;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Address;

use crate::error::ChainError;
use crate::store::decode_u256_bytes;

use super::keys::ACCOUNT_ZNN_BALANCE_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_account_znn_balance_key(address: Address) -> [u8; 21] {
    let mut k = [0u8; 21];
    k[0] = ACCOUNT_ZNN_BALANCE_PREFIX[0];
    k[1..21].copy_from_slice(address.bytes());
    k
}

impl<S: KvRead> MomentumStore<S> {
    /// Returns the cached ZNN balance for `address` (`U256::ZERO` if never recorded).
    pub fn get_znn_balance(&self, address: Address) -> Result<U256, ChainError> {
        match self.kv.get(&get_account_znn_balance_key(address))? {
            Some(data) => decode_u256_bytes(&data, "momentum cached ZNN balance"),
            None => Ok(U256::ZERO),
        }
    }
}

impl<S: KvWrite> MomentumStore<S> {
    /// Updates the cached ZNN balance for `address` using exact 32-byte BE encoding.
    pub fn set_znn_balance(&mut self, address: Address, balance: U256) -> Result<(), ChainError> {
        self.kv.put(
            &get_account_znn_balance_key(address),
            &u256_to_bytes(balance),
        )?;
        Ok(())
    }
}
