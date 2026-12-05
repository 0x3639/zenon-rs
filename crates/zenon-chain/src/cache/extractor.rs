//! Momentum state-patch -> cache-patch extractor (`chain/cache/extractor.go`).
//!
//! CRITICAL: Deletions write a **present empty value `&[]`** (encoded as 1-byte `[0x01]` in
//! `TableId::ChainCache`) so historical height lookups at `>= height` observe the key as cleared
//! while earlier heights still observe prior values (`PORTING.md` §2.2, `c9d3973d`).

use zenon_abi::definition::{FUSED_AMOUNT_KEY_PREFIX, SPORK_INFO_PREFIX};
use zenon_common::math::U256;
use zenon_common::types::{Address, ADDRESS_SIZE, PLASMA_CONTRACT, SPORK_CONTRACT};
use zenon_store::Patch;

use crate::account::{CHAIN_PLASMA_KEY, STORAGE_KEY_PREFIX};
use crate::error::ChainError;
use crate::momentum::ACCOUNT_STORE_PREFIX;
use crate::store::CacheReader;

use super::account::{decode_cache_u256, get_chain_plasma_key_prefix, get_fused_amount_key_prefix};
use super::spork::get_spork_info_key_prefix;

/// Records an emitted per-account chain-plasma change produced by [`CacheExtractor`] at one
/// momentum height (used by `ChainCache` to update its bounded `last_plasma` LRU in O(1)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtractedPlasmaChange {
    pub address: Address,
    pub new_value: U256,
}

type ExtractedKey = (Vec<u8>, Option<ExtractedPlasmaChange>);

/// Extracts derived `TableId::ChainCache` writes from a momentum's `NomState` [`Patch`].
///
/// Generic over the base chain-plasma lookup callback so both cold [`crate::cache::CacheStore`]
/// views and `ChainCache`'s `16,384`-entry `last_plasma` LRU share one exact implementation.
pub struct CacheExtractor<F> {
    lookup_chain_plasma: F,
    pub(crate) height: u64,
    pub patch: Patch,
    pub(crate) plasma_changes: Vec<ExtractedPlasmaChange>,
}

impl<'a> CacheExtractor<Box<dyn FnMut(Address) -> Result<U256, ChainError> + 'a>> {
    /// Creates an extractor consulting `cache` directly for baseline chain-plasma comparisons.
    #[must_use]
    pub fn from_reader(cache: &'a dyn CacheReader, height: u64) -> Self {
        Self::with_plasma_lookup(height, Box::new(move |addr| cache.get_chain_plasma(addr)))
    }
}

impl<F> CacheExtractor<F>
where
    F: FnMut(Address) -> Result<U256, ChainError>,
{
    /// Creates an extractor with a custom baseline chain-plasma lookup function.
    #[must_use]
    pub fn with_plasma_lookup(height: u64, lookup_chain_plasma: F) -> Self {
        Self {
            lookup_chain_plasma,
            height,
            patch: Patch::new(),
            plasma_changes: Vec::new(),
        }
    }

    /// Replays every entry in `nom_patch` in exact order, populating [`Self::patch`] and
    /// [`Self::plasma_changes`]. Propagates any baseline read or decode failure cleanly.
    pub fn extract_patch(&mut self, nom_patch: &Patch) -> Result<(), ChainError> {
        for (key, opt_val) in nom_patch.iter() {
            match opt_val {
                Some(val) => self.on_put(key, val)?,
                None => self.on_delete(key)?,
            }
        }
        Ok(())
    }

    /// Processes one `Put(key, value)` entry from a momentum `NomState` patch.
    pub fn on_put(&mut self, key: &[u8], value: &[u8]) -> Result<(), ChainError> {
        if let Some((cache_key, plasma_change)) = self.try_to_get_cache_key(key, Some(value))? {
            self.patch.put(&cache_key, value);
            if let Some(change) = plasma_change {
                self.plasma_changes.push(change);
            }
        }
        Ok(())
    }

    /// Processes one `Delete(key)` entry from a momentum `NomState` patch.
    ///
    /// Writes a present empty value `&[]` (NOT a physical delete) so historical heights `< h`
    /// retain prior values while heights `>= h` see zero/absent.
    pub fn on_delete(&mut self, key: &[u8]) -> Result<(), ChainError> {
        if let Some((cache_key, plasma_change)) = self.try_to_get_cache_key(key, None)? {
            self.patch.put(&cache_key, &[]);
            if let Some(change) = plasma_change {
                self.plasma_changes.push(change);
            }
        }
        Ok(())
    }

    /// Consumes the extractor, returning the extracted cache [`Patch`] and all emitted
    /// per-account chain-plasma changes.
    #[must_use]
    pub fn into_parts(self) -> (Patch, Vec<ExtractedPlasmaChange>) {
        (self.patch, self.plasma_changes)
    }

    fn try_to_get_cache_key(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> Result<Option<ExtractedKey>, ChainError> {
        let Some(rest) = key.strip_prefix(ACCOUNT_STORE_PREFIX) else {
            return Ok(None);
        };
        if rest.len() < ADDRESS_SIZE {
            return Ok(None);
        }
        let addr_bytes: [u8; ADDRESS_SIZE] = rest[..ADDRESS_SIZE]
            .try_into()
            .expect("length checked >= ADDRESS_SIZE");
        let address = Address(addr_bytes);
        let key_without_address = &rest[ADDRESS_SIZE..];

        // Cache fused plasma (`0x03 || PLASMA_CONTRACT || 0x04 || 0x02 || beneficiary`)
        if address == PLASMA_CONTRACT {
            let fused_sub = [STORAGE_KEY_PREFIX[0], FUSED_AMOUNT_KEY_PREFIX[0]];
            if let Some(beneficiary) = key_without_address.strip_prefix(&fused_sub) {
                let prefix = get_fused_amount_key_prefix(beneficiary);
                return Ok(Some((self.get_height_key(&prefix), None)));
            }
        }

        // Cache sporks (`0x03 || SPORK_CONTRACT || 0x04 || 0x01 || spork_id`)
        if address == SPORK_CONTRACT {
            let spork_sub = [STORAGE_KEY_PREFIX[0], SPORK_INFO_PREFIX];
            if let Some(spork_id) = key_without_address.strip_prefix(&spork_sub) {
                let prefix = get_spork_info_key_prefix(spork_id);
                return Ok(Some((self.get_height_key(&prefix), None)));
            }
        }

        // Cache chain plasma (`0x03 || address || 0x05...`)
        if key_without_address.starts_with(CHAIN_PLASMA_KEY) {
            let Some(val) = value else {
                // `c9d3973d`: ALWAYS emit cache key for chain plasma delete (present empty value).
                let prefix = get_chain_plasma_key_prefix(address.as_bytes());
                return Ok(Some((
                    self.get_height_key(&prefix),
                    Some(ExtractedPlasmaChange {
                        address,
                        new_value: U256::ZERO,
                    }),
                )));
            };
            let current = (self.lookup_chain_plasma)(address)?;
            let incoming = decode_cache_u256(val)?;
            if current == incoming {
                return Ok(None);
            }
            let prefix = get_chain_plasma_key_prefix(address.as_bytes());
            return Ok(Some((
                self.get_height_key(&prefix),
                Some(ExtractedPlasmaChange {
                    address,
                    new_value: incoming,
                }),
            )));
        }

        Ok(None)
    }

    #[inline]
    fn get_height_key(&self, prefix: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(prefix.len() + 8);
        out.extend_from_slice(prefix);
        out.extend_from_slice(&self.height.to_be_bytes());
        out
    }
}
