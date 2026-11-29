//! Cached fused QSR & chain plasma readers and expired-key pruning (`chain/cache/account.go`).

use num_bigint::BigInt;
use zenon_common::bytes::{bytes_to_big_int, join_bytes};
use zenon_common::types::Address;
use zenon_nom::AccountBlock;

use crate::error::ChainError;

use super::keys::ACCOUNT_CACHE_KEY_PREFIX;
use super::store::CacheStore;

pub const FUSED_AMOUNT_KEY_PREFIX: &[u8] = &[0];
pub const CHAIN_PLASMA_KEY_PREFIX: &[u8] = &[1];

#[inline]
pub(crate) fn get_fused_amount_key_prefix(address: &[u8]) -> Vec<u8> {
    join_bytes(&[ACCOUNT_CACHE_KEY_PREFIX, FUSED_AMOUNT_KEY_PREFIX, address])
}

#[inline]
pub(crate) fn get_chain_plasma_key_prefix(address: &[u8]) -> Vec<u8> {
    join_bytes(&[ACCOUNT_CACHE_KEY_PREFIX, CHAIN_PLASMA_KEY_PREFIX, address])
}

impl CacheStore {
    pub(crate) fn get_stake_beneficial_amount_impl(
        &self,
        address: Address,
    ) -> Result<BigInt, ChainError> {
        let value = self.find_value(&get_fused_amount_key_prefix(address.bytes()))?;
        Ok(bytes_to_big_int(&value))
    }

    pub(crate) fn get_chain_plasma_impl(&self, address: Address) -> Result<BigInt, ChainError> {
        let value = self.find_value(&get_chain_plasma_key_prefix(address.bytes()))?;
        Ok(bytes_to_big_int(&value))
    }

    pub(crate) fn prune_account_cache(&self, blocks: &[AccountBlock]) -> Result<(), ChainError> {
        for block in blocks {
            for b in std::iter::once(block).chain(block.descendant_blocks.iter()) {
                let fused_prefix = get_fused_amount_key_prefix(b.address.bytes());
                let fused_keys =
                    self.find_expired_keys(&fused_prefix, b.momentum_acknowledged.height)?;

                let plasma_prefix = get_chain_plasma_key_prefix(b.address.bytes());
                let plasma_keys =
                    self.find_expired_keys(&plasma_prefix, b.momentum_acknowledged.height)?;

                for key in fused_keys.into_iter().chain(plasma_keys) {
                    self.changes.delete(&key)?;
                }
            }
        }
        Ok(())
    }
}
