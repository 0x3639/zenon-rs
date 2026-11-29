//! Per-account token balance storage (`chain/account/balance.go`).

use std::collections::HashMap;

use num_bigint::BigInt;
use zenon_common::bytes::{big_int_to_bytes, bytes_to_big_int, join_bytes};
use zenon_common::db::DbError;
use zenon_common::types::ZenonTokenStandard;

use crate::error::{clone_db_error, ChainError};

use super::keys::BALANCE_KEY_PREFIX;
use super::store::AccountStore;

#[inline]
fn get_balance_key(zts: ZenonTokenStandard) -> Vec<u8> {
    join_bytes(&[BALANCE_KEY_PREFIX, zts.bytes()])
}

impl AccountStore {
    pub(crate) fn get_balance_impl(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
        match self.db.get(&get_balance_key(zts)) {
            Ok(data) => Ok(bytes_to_big_int(&data)),
            Err(DbError::NotFound) => Ok(BigInt::ZERO),
            Err(e) => Err(ChainError::Db(e)),
        }
    }

    pub(crate) fn set_balance_impl(
        &self,
        zts: ZenonTokenStandard,
        balance: &BigInt,
    ) -> Result<(), ChainError> {
        self.db
            .put(&get_balance_key(zts), &big_int_to_bytes(balance))?;
        Ok(())
    }

    pub(crate) fn get_balance_map_impl(
        &self,
    ) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
        let mut iterator = self.db.new_iterator(BALANCE_KEY_PREFIX);
        let mut result = HashMap::new();

        let res = loop {
            if !iterator.next() {
                if let Some(err) = iterator.error() {
                    break Err(ChainError::Db(clone_db_error(err)));
                }
                break Ok(());
            }
            let Some(val) = iterator.value() else {
                continue;
            };
            let Some(key) = iterator.key() else {
                continue;
            };
            let zts_bytes = key.strip_prefix(BALANCE_KEY_PREFIX).unwrap_or(&[]);
            let zts = match ZenonTokenStandard::from_bytes(zts_bytes) {
                Ok(z) => z,
                Err(e) => break Err(ChainError::Type(e)),
            };
            result.insert(zts, bytes_to_big_int(val));
        };
        iterator.release();
        res?;
        Ok(result)
    }
}
