//! Per-account token balance storage (`chain/account/balance.go`).

use std::collections::HashMap;

use zenon_common::bytes::u256_to_bytes;
use zenon_common::math::U256;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::ZenonTokenStandard;

use crate::error::ChainError;
use crate::store::decode_u256_bytes;

use super::keys::BALANCE_KEY_PREFIX;
use super::store::AccountStore;

#[inline]
fn get_balance_key(zts: ZenonTokenStandard) -> [u8; 11] {
    let mut k = [0u8; 11];
    k[0] = BALANCE_KEY_PREFIX[0];
    k[1..11].copy_from_slice(zts.bytes());
    k
}

impl<S: KvRead> AccountStore<S> {
    /// Returns the balance for `zts` (`U256::ZERO` if never written).
    pub fn get_balance(&self, zts: ZenonTokenStandard) -> Result<U256, ChainError> {
        match self.kv.get(&get_balance_key(zts))? {
            Some(data) => decode_u256_bytes(&data, "account balance"),
            None => Ok(U256::ZERO),
        }
    }

    /// Returns all recorded `(zts -> balance)` pairs for this account.
    pub fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, U256>, ChainError> {
        let mut result = HashMap::new();
        for item in self.kv.iter_prefix(BALANCE_KEY_PREFIX)? {
            let (key, val) = item?;
            let zts_bytes = key.strip_prefix(BALANCE_KEY_PREFIX).unwrap_or(&[]);
            let zts = ZenonTokenStandard::from_bytes(zts_bytes)?;
            result.insert(zts, decode_u256_bytes(&val, "account balance")?);
        }
        Ok(result)
    }
}

impl<S: KvWrite> AccountStore<S> {
    /// Sets the balance for `zts` using exact 32-byte BE `BigIntToBytes` encoding.
    pub fn set_balance(
        &mut self,
        zts: ZenonTokenStandard,
        balance: U256,
    ) -> Result<(), ChainError> {
        self.kv
            .put(&get_balance_key(zts), &u256_to_bytes(balance))?;
        Ok(())
    }
}
