//! Per-account cumulative chain plasma storage (`chain/account/plasma.go`).

use num_bigint::BigInt;
use zenon_common::bytes::{big_int_to_bytes, bytes_to_big_int};
use zenon_common::db::DbError;

use crate::error::ChainError;

use super::keys::CHAIN_PLASMA_KEY;
use super::store::AccountStore;

impl AccountStore {
    pub(crate) fn get_chain_plasma_impl(&self) -> Result<BigInt, ChainError> {
        match self.db.get(CHAIN_PLASMA_KEY) {
            Ok(data) => Ok(bytes_to_big_int(&data)),
            Err(DbError::NotFound) => Ok(BigInt::ZERO),
            Err(e) => Err(ChainError::Db(e)),
        }
    }

    pub(crate) fn add_chain_plasma_impl(&self, add: u64) -> Result<(), ChainError> {
        let mut plasma = self.get_chain_plasma_impl()?;
        // Exact Go parity (`chain/account/plasma.go:31`): `plasma.Add(plasma, big.NewInt(int64(add)))`.
        plasma += BigInt::from(add as i64);
        self.db.put(CHAIN_PLASMA_KEY, &big_int_to_bytes(&plasma))?;
        Ok(())
    }
}
