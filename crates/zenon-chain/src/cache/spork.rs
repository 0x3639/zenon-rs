//! Cached spork activation reader (`chain/cache/spork.go`).

use zenon_abi::definition::parse_spork_info;
use zenon_common::bytes::join_bytes;
use zenon_common::types::ImplementedSpork;

use crate::error::ChainError;
use crate::store::Cache as _;

use super::keys::SPORK_CACHE_KEY_PREFIX;
use super::store::CacheStore;

pub const SPORK_INFO_KEY_PREFIX: &[u8] = &[0];

#[inline]
pub(crate) fn get_spork_info_key_prefix(id: &[u8]) -> Vec<u8> {
    join_bytes(&[SPORK_CACHE_KEY_PREFIX, SPORK_INFO_KEY_PREFIX, id])
}

impl CacheStore {
    pub(crate) fn is_spork_active_impl(
        &self,
        implemented: &ImplementedSpork,
    ) -> Result<bool, ChainError> {
        let identifier = self.identifier();
        // Height-1 rule (`PORTING.md` §6.2): IsSporkActive ALWAYS returns false at height 1.
        if identifier.height == 1 {
            return Ok(false);
        }

        let data = self.find_value(&get_spork_info_key_prefix(implemented.spork_id.bytes()))?;
        if data.is_empty() {
            return Ok(false);
        }

        let spork = parse_spork_info(&data);
        Ok(spork.activated
            && spork.enforcement_height <= identifier.height
            && spork.id == implemented.spork_id)
    }
}
