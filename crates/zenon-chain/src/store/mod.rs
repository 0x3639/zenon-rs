//! Retained multi-impl storage interfaces (`Genesis`, `CacheReader`, `CacheStoreAt`) and
//! versioned KV helpers (`0x00`/`0x01`/`0x02` frontier/hash/height entries, patch apply).
//!
//! Single-impl v1 traits (`Account`, `AccountMailbox`, `Momentum`) are collapsed in v2 into
//! concrete generic types under `crate::account` and `crate::momentum`.

pub mod cache;
pub mod genesis;

pub use cache::{CacheReader, CacheStoreAt};
pub use genesis::Genesis;

use zenon_common::bytes::{bytes_to_u256, bytes_to_uint64, uint64_to_bytes};
use zenon_common::math::U256;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{deserialize_hash_height, Hash, HashHeight};
use zenon_store::{entry_by_height_key, height_by_hash_key, Patch, FRONTIER_IDENTIFIER_KEY};

use crate::error::ChainError;

/// Reads the frontier [`HashHeight`] stored at `[0x00]` (`HashHeight::ZERO` when absent).
pub fn read_frontier_identifier<S: KvRead + ?Sized>(kv: &S) -> Result<HashHeight, ChainError> {
    match kv.get(FRONTIER_IDENTIFIER_KEY)? {
        None => Ok(HashHeight::ZERO),
        Some(raw) => Ok(deserialize_hash_height(&raw)?),
    }
}

/// Reads the serialized entry stored at `[0x02] || be_u64(height)`.
pub fn read_entry_by_height<S: KvRead + ?Sized>(
    kv: &S,
    height: u64,
) -> Result<Option<Vec<u8>>, ChainError> {
    Ok(kv.get(&entry_by_height_key(height))?)
}

/// Resolves `[0x01] || hash[32] -> height` and reads `[0x02] || be_u64(height)`.
pub fn read_entry_by_hash<S: KvRead + ?Sized>(
    kv: &S,
    hash: Hash,
) -> Result<Option<Vec<u8>>, ChainError> {
    let Some(raw_h) = kv.get(&height_by_hash_key(hash))? else {
        return Ok(None);
    };
    if raw_h.len() < 8 {
        return Err(ChainError::Other(format!(
            "corrupt height-by-hash entry for {hash}: got {} bytes, want 8",
            raw_h.len()
        )));
    }
    let height = bytes_to_uint64(&raw_h);
    read_entry_by_height(kv, height)
}

/// Writes `[0x00]` frontier identifier, `[0x01]||hash` height index, and `[0x02]||height`
/// entry bytes in exact Go `set_frontier` key order.
pub fn write_frontier_entry<S: KvWrite + ?Sized>(
    kv: &mut S,
    id: HashHeight,
    entry_bytes: &[u8],
) -> Result<(), ChainError> {
    kv.put(FRONTIER_IDENTIFIER_KEY, &id.serialize())?;
    kv.put(&height_by_hash_key(id.hash), &uint64_to_bytes(id.height))?;
    kv.put(&entry_by_height_key(id.height), entry_bytes)?;
    Ok(())
}

/// Applies every `(key, opt_val)` mutation in `patch` onto `kv`.
pub fn apply_patch<S: KvWrite + ?Sized>(kv: &mut S, patch: &Patch) -> Result<(), ChainError> {
    for (k, opt_v) in patch.iter() {
        match opt_v {
            Some(v) => kv.put(k, v)?,
            None => kv.delete(k)?,
        }
    }
    Ok(())
}

/// Decodes big-endian unsigned integer bytes into [`U256`], returning a diagnostic [`ChainError`]
/// if the value exceeds 256 bits.
#[inline]
pub fn decode_u256_bytes(bytes: &[u8], context: &str) -> Result<U256, ChainError> {
    bytes_to_u256(bytes).ok_or_else(|| {
        ChainError::Other(format!(
            "{context}: unsigned integer exceeds 256 bits ({} bytes)",
            bytes.len()
        ))
    })
}
