//! Per-account cumulative chain plasma storage (`chain/account/plasma.go`).

use zenon_common::math::{I512, U256};
use zenon_common::storage::{KvRead, KvWrite};

use crate::error::ChainError;
use crate::store::decode_u256_bytes;

use super::keys::CHAIN_PLASMA_KEY;
use super::store::AccountStore;

impl<S: KvRead> AccountStore<S> {
    /// Returns cumulative `FusedPlasma` consumed by this account chain (`U256::ZERO` if absent).
    pub fn get_chain_plasma(&self) -> Result<U256, ChainError> {
        match self.kv.get(CHAIN_PLASMA_KEY)? {
            Some(data) => decode_u256_bytes(&data, "account chain plasma"),
            None => Ok(U256::ZERO),
        }
    }
}

impl<S: KvWrite> AccountStore<S> {
    /// Adds `add` to this account's cumulative chain plasma counter (`NUMERIC_BOUNDS.md` Site #63).
    ///
    /// Preserves exact Go parity (`chain/account/plasma.go:31`):
    /// `plasma.Add(plasma, big.NewInt(int64(add)))` serialized via `common.BigIntToBytes`
    /// (unsigned magnitude padded to 32 bytes BE, ignoring sign).
    pub fn add_chain_plasma(&mut self, add: u64) -> Result<(), ChainError> {
        let stored = self.get_chain_plasma()?;
        let sum = I512::from_uint(stored.widen::<8>())
            .checked_add(I512::from_i64(add as i64))
            .ok_or_else(|| ChainError::Other("account chain plasma overflow".into()))?;
        let mag = sum.abs();
        let mut scratch = [0u8; 64];
        let minimal = mag.to_minimal_be(&mut scratch);
        if minimal.len() <= 32 {
            let mut buf = [0u8; 32];
            buf[32 - minimal.len()..].copy_from_slice(minimal);
            self.kv.put(CHAIN_PLASMA_KEY, &buf)?;
        } else {
            self.kv.put(CHAIN_PLASMA_KEY, minimal)?;
        }
        Ok(())
    }
}
