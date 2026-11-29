//! Cached per-address ZNN balance index in the momentum store (`chain/momentum/balance.go`).

use num_bigint::BigInt;
use zenon_common::bytes::{big_int_to_bytes, bytes_to_big_int, join_bytes};
use zenon_common::db::DbError;
use zenon_common::types::Address;

use crate::error::ChainError;

use super::keys::ACCOUNT_ZNN_BALANCE_PREFIX;
use super::ledger_store::MomentumStore;

#[inline]
fn get_account_znn_balance_key(address: Address) -> Vec<u8> {
    join_bytes(&[ACCOUNT_ZNN_BALANCE_PREFIX, address.bytes()])
}

impl MomentumStore {
    pub(crate) fn get_znn_balance(&self, address: Address) -> Result<BigInt, ChainError> {
        match self.db.get(&get_account_znn_balance_key(address)) {
            Ok(data) => Ok(bytes_to_big_int(&data)),
            Err(DbError::NotFound) => Ok(BigInt::ZERO),
            Err(e) => Err(ChainError::Db(e)),
        }
    }

    pub(crate) fn set_znn_balance(
        &self,
        address: Address,
        balance: &BigInt,
    ) -> Result<(), ChainError> {
        self.db.put(
            &get_account_znn_balance_key(address),
            &big_int_to_bytes(balance),
        )?;
        Ok(())
    }
}
