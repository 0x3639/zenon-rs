//! Cached spork activation reader (`chain/cache/spork.go`).

use zenon_abi::definition::parse_spork_info;
use zenon_common::types::{Hash, ImplementedSpork, HASH_SIZE};

use crate::error::ChainError;
use crate::store::CacheReader as _;

use super::keys::SPORK_CACHE_KEY_PREFIX;
use super::store::CacheStore;

/// Sub-prefix under [`SPORK_CACHE_KEY_PREFIX`] for spork activation records (`[0x04, 0x00]`).
pub const SPORK_INFO_KEY_PREFIX: &[u8] = &[0];

/// Builds a stack-allocated 34-byte spork cache prefix (`[0x04, 0x00] || spork_id[32]`).
#[inline]
#[must_use]
pub(crate) fn spork_info_key_prefix_arr(spork_id: Hash) -> [u8; 2 + HASH_SIZE] {
    let mut out = [0u8; 2 + HASH_SIZE];
    out[0] = SPORK_CACHE_KEY_PREFIX[0];
    out[1] = SPORK_INFO_KEY_PREFIX[0];
    out[2..].copy_from_slice(spork_id.as_bytes());
    out
}

/// Builds `[0x04, 0x00] || id` for arbitrary spork ID slices extracted from patches.
#[inline]
#[must_use]
pub(crate) fn get_spork_info_key_prefix(id: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + id.len());
    out.push(SPORK_CACHE_KEY_PREFIX[0]);
    out.push(SPORK_INFO_KEY_PREFIX[0]);
    out.extend_from_slice(id);
    out
}

/// Evaluates whether `implemented` is active at `identifier_height` given the latest cached
/// spork record `data` at or below `identifier_height` (preserving the Height-1 guard `bbfe5e92`
/// and delayed `cache_active_height` semantics).
#[inline]
pub(crate) fn eval_cached_spork_active(
    identifier_height: u64,
    implemented: &ImplementedSpork,
    data: &[u8],
) -> Result<bool, ChainError> {
    // Height-1 rule (`PORTING.md` §6.2 / `bbfe5e92`): IsSporkActive ALWAYS returns false at height 1.
    if identifier_height == 1 || data.is_empty() {
        return Ok(false);
    }
    let spork = parse_spork_info(data)?;
    Ok(spork.activated
        && spork.enforcement_height <= identifier_height
        && spork.id == implemented.spork_id)
}

impl CacheStore {
    pub(crate) fn is_spork_active_impl(
        &self,
        implemented: &ImplementedSpork,
    ) -> Result<bool, ChainError> {
        let height = self.identifier().height;
        // Height-1 rule (`PORTING.md` §6.2 / `bbfe5e92`): IsSporkActive ALWAYS returns false at height 1.
        if height == 1 {
            return Ok(false);
        }

        let prefix = spork_info_key_prefix_arr(implemented.spork_id);
        let data = self.find_value(&prefix)?;
        eval_cached_spork_active(height, implemented, &data)
    }
}
