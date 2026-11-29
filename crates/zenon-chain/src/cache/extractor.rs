//! Momentum state-patch -> cache-patch extractor (`chain/cache/extractor.go`).
//!
//! CRITICAL: `PatchReplayer::delete` writes a **present empty value `&[]`** (encoded as `[0x00]`
//! under `enableDeleteDB`) so historical height lookups at `>= height` observe the key as cleared
//! while earlier heights still see prior values (`PORTING.md` §2.2).

use zenon_abi::definition::{FUSED_AMOUNT_KEY_PREFIX, SPORK_INFO_PREFIX};
use zenon_common::bytes::{bytes_to_big_int, join_bytes, uint64_to_bytes};
use zenon_common::db::{Patch, PatchReplayer};
use zenon_common::errors::deal_with_err;
use zenon_common::types::{Address, ADDRESS_SIZE, PLASMA_CONTRACT, SPORK_CONTRACT};

use crate::account::{CHAIN_PLASMA_KEY, STORAGE_KEY_PREFIX};
use crate::momentum::ACCOUNT_STORE_PREFIX;
use crate::store::Cache;

use super::account::{get_chain_plasma_key_prefix, get_fused_amount_key_prefix};
use super::spork::get_spork_info_key_prefix;

pub(crate) struct CacheExtractor<'a> {
    pub(crate) cache: &'a dyn Cache,
    pub(crate) height: u64,
    pub(crate) patch: Patch,
}

impl<'a> CacheExtractor<'a> {
    pub(crate) fn new(cache: &'a dyn Cache, height: u64) -> Self {
        Self {
            cache,
            height,
            patch: Patch::new(),
        }
    }

    fn try_to_get_cache_key(&self, key: &[u8], value: Option<&[u8]>) -> Option<Vec<u8>> {
        let rest = key.strip_prefix(ACCOUNT_STORE_PREFIX)?;
        if rest.len() < ADDRESS_SIZE {
            return None;
        }
        let address = deal_with_err(Address::from_bytes(&rest[..ADDRESS_SIZE]));
        let key_without_address = &rest[ADDRESS_SIZE..];

        // Cache fused plasma
        if address == PLASMA_CONTRACT {
            let prefix = join_bytes(&[STORAGE_KEY_PREFIX, &FUSED_AMOUNT_KEY_PREFIX]);
            if let Some(beneficiary) = key_without_address.strip_prefix(prefix.as_slice()) {
                return Some(self.get_height_key(&get_fused_amount_key_prefix(beneficiary)));
            }
        }

        // Cache sporks
        if address == SPORK_CONTRACT {
            let prefix = join_bytes(&[STORAGE_KEY_PREFIX, &[SPORK_INFO_PREFIX]]);
            if let Some(spork_id) = key_without_address.strip_prefix(prefix.as_slice()) {
                return Some(self.get_height_key(&get_spork_info_key_prefix(spork_id)));
            }
        }

        // Cache chain plasma
        if key_without_address.starts_with(CHAIN_PLASMA_KEY) {
            let Some(val) = value else {
                return Some(self.get_height_key(&get_chain_plasma_key_prefix(address.bytes())));
            };
            let current = deal_with_err(self.cache.get_chain_plasma(address));
            if current == bytes_to_big_int(val) {
                return None;
            }
            return Some(self.get_height_key(&get_chain_plasma_key_prefix(address.bytes())));
        }

        None
    }

    #[inline]
    fn get_height_key(&self, prefix: &[u8]) -> Vec<u8> {
        join_bytes(&[prefix, &uint64_to_bytes(self.height)])
    }
}

impl PatchReplayer for CacheExtractor<'_> {
    fn put(&mut self, key: &[u8], value: &[u8]) {
        if let Some(cache_key) = self.try_to_get_cache_key(key, Some(value)) {
            self.patch.put(&cache_key, value);
        }
    }

    fn delete(&mut self, key: &[u8]) {
        if let Some(cache_key) = self.try_to_get_cache_key(key, None) {
            // Write present empty value [] (not Delete) so historical heights retain prior values.
            self.patch.put(&cache_key, &[]);
        }
    }
}
