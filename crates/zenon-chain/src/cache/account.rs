//! Cached fused QSR & chain plasma readers and expired-key pruning (`chain/cache/account.go`).

use zenon_common::bytes::bytes_to_u256;
use zenon_common::math::U256;
use zenon_common::types::{is_embedded_address, Address, ADDRESS_SIZE};
use zenon_nom::AccountBlock;
use zenon_store::{FlatOverlay, StoreError};

use crate::error::ChainError;

use super::keys::ACCOUNT_CACHE_KEY_PREFIX;
use super::store::CacheStore;

/// Sub-prefix under [`ACCOUNT_CACHE_KEY_PREFIX`] for beneficiary fused QSR (`[0x03, 0x00]`).
pub const FUSED_AMOUNT_KEY_PREFIX: &[u8] = &[0];
/// Sub-prefix under [`ACCOUNT_CACHE_KEY_PREFIX`] for per-account chain plasma (`[0x03, 0x01]`).
pub const CHAIN_PLASMA_KEY_PREFIX: &[u8] = &[1];

/// Builds a stack-allocated 22-byte fused-amount cache prefix (`[0x03, 0x00] || addr[20]`).
#[inline]
#[must_use]
pub(crate) fn fused_amount_key_prefix_arr(address: Address) -> [u8; 2 + ADDRESS_SIZE] {
    let mut out = [0u8; 2 + ADDRESS_SIZE];
    out[0] = ACCOUNT_CACHE_KEY_PREFIX[0];
    out[1] = FUSED_AMOUNT_KEY_PREFIX[0];
    out[2..].copy_from_slice(address.as_bytes());
    out
}

/// Builds a stack-allocated 22-byte chain-plasma cache prefix (`[0x03, 0x01] || addr[20]`).
#[inline]
#[must_use]
pub(crate) fn chain_plasma_key_prefix_arr(address: Address) -> [u8; 2 + ADDRESS_SIZE] {
    let mut out = [0u8; 2 + ADDRESS_SIZE];
    out[0] = ACCOUNT_CACHE_KEY_PREFIX[0];
    out[1] = CHAIN_PLASMA_KEY_PREFIX[0];
    out[2..].copy_from_slice(address.as_bytes());
    out
}

/// Builds `[0x03, 0x00] || address` for arbitrary beneficiary key slices extracted from patches.
#[inline]
#[must_use]
pub(crate) fn get_fused_amount_key_prefix(address: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + address.len());
    out.push(ACCOUNT_CACHE_KEY_PREFIX[0]);
    out.push(FUSED_AMOUNT_KEY_PREFIX[0]);
    out.extend_from_slice(address);
    out
}

/// Builds `[0x03, 0x01] || address` for arbitrary account slices extracted from patches.
#[inline]
#[must_use]
pub(crate) fn get_chain_plasma_key_prefix(address: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + address.len());
    out.push(ACCOUNT_CACHE_KEY_PREFIX[0]);
    out.push(CHAIN_PLASMA_KEY_PREFIX[0]);
    out.extend_from_slice(address);
    out
}

/// Decodes a cached unsigned big-endian byte slice into [`U256`], treating empty `&[]` as `0`
/// (matching Go `common.BytesToBigInt`) and rejecting values exceeding 256 bits as corruption.
#[inline]
pub(crate) fn decode_cache_u256(bytes: &[u8]) -> Result<U256, ChainError> {
    bytes_to_u256(bytes).ok_or_else(|| {
        ChainError::Store(StoreError::Corrupt(format!(
            "cached U256 value overflows 256 bits (len {})",
            bytes.len()
        )))
    })
}

/// Records physical deletions in `overlay` for all superseded per-account cache entries strictly
/// older than the active baseline at each block's `momentum_acknowledged.height`.
///
/// Only blocks of users count (`extractAccountAcks`). A send in a contract receive can name any
/// address while the rules for contract receives don't hold, and its receive acknowledges a newer
/// momentum than the next block of that user may.
pub(crate) fn prune_account_cache_with<F>(
    blocks: &[AccountBlock],
    overlay: &mut FlatOverlay<'_>,
    mut find_expired: F,
) -> Result<(), ChainError>
where
    F: FnMut(&[u8], u64) -> Result<Vec<Vec<u8>>, ChainError>,
{
    for b in blocks.iter().filter(|b| !is_embedded_address(b.address)) {
        let fused_prefix = fused_amount_key_prefix_arr(b.address);
        let fused_keys = find_expired(&fused_prefix, b.momentum_acknowledged.height)?;

        let plasma_prefix = chain_plasma_key_prefix_arr(b.address);
        let plasma_keys = find_expired(&plasma_prefix, b.momentum_acknowledged.height)?;

        for key in fused_keys.into_iter().chain(plasma_keys) {
            overlay.delete(&key);
        }
    }
    Ok(())
}

impl CacheStore {
    pub(crate) fn get_stake_beneficial_amount_impl(
        &self,
        address: Address,
    ) -> Result<U256, ChainError> {
        let prefix = fused_amount_key_prefix_arr(address);
        let value = self.find_value(&prefix)?;
        decode_cache_u256(&value)
    }

    pub(crate) fn get_chain_plasma_impl(&self, address: Address) -> Result<U256, ChainError> {
        let prefix = chain_plasma_key_prefix_arr(address);
        let value = self.find_value(&prefix)?;
        decode_cache_u256(&value)
    }
}
