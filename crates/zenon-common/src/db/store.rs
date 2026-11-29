//! Version bookkeeping helpers (`SetFrontier`, `GetFrontierIdentifier`, hash/height indexes).
//!
//! 1:1 port of Go `common/db/store.go`.

use crate::bytes::{bytes_to_uint64, join_bytes, uint64_to_bytes};
use crate::logs::targets;
use crate::types::{deserialize_hash_height, Hash, HashHeight};

use super::interfaces::{Db, DbError};
use super::keys::{ENTRY_BY_HEIGHT_PREFIX, FRONTIER_IDENTIFIER_KEY, HEIGHT_BY_HASH_PREFIX};

pub(crate) fn get_frontier_identifier_key() -> &'static [u8] {
    FRONTIER_IDENTIFIER_KEY
}

pub(crate) fn get_height_by_hash_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[HEIGHT_BY_HASH_PREFIX, hash.bytes()])
}

pub(crate) fn get_entry_by_height_key(height: u64) -> Vec<u8> {
    join_bytes(&[ENTRY_BY_HEIGHT_PREFIX, &uint64_to_bytes(height)])
}

/// Lists the 3 keys written by [`set_frontier`] for `version` (`db.FrontierWriteKeys`).
///
/// Returned vectors are fresh owned copies safe for the caller to mutate.
pub fn frontier_write_keys(version: HashHeight) -> Vec<Vec<u8>> {
    vec![
        get_frontier_identifier_key().to_vec(),
        get_height_by_hash_key(version.hash),
        get_entry_by_height_key(version.height),
    ]
}

/// Records version bookkeeping in `db`: frontier identifier, hash->height index, and
/// height->serialized commit entry (`db.SetFrontier`).
pub fn set_frontier(db: &dyn Db, version: HashHeight, data: &[u8]) -> Result<(), DbError> {
    db.put(get_frontier_identifier_key(), &version.serialize())?;
    db.put(
        &get_height_by_hash_key(version.hash),
        &uint64_to_bytes(version.height),
    )?;
    db.put(&get_entry_by_height_key(version.height), data)?;
    Ok(())
}

/// Non-panicking frontier reader returning `Ok(HashHeight::ZERO)` when the key is absent.
pub fn read_frontier_identifier(db: &dyn Db) -> Result<HashHeight, DbError> {
    let data = match db.get(get_frontier_identifier_key()) {
        Ok(d) => d,
        Err(DbError::NotFound) => return Ok(HashHeight::ZERO),
        Err(e) => {
            tracing::error!(
                target: targets::CHAIN,
                store = "common/db",
                key = ?get_frontier_identifier_key(),
                err = %e,
                "failed to read frontier identifier"
            );
            return Err(e);
        }
    };
    deserialize_hash_height(&data).map_err(|e| {
        tracing::error!(
            target: targets::CHAIN,
            store = "common/db",
            key = ?get_frontier_identifier_key(),
            err = %e,
            "failed to deserialize frontier identifier"
        );
        DbError::Other(e.to_string())
    })
}

/// Returns the latest version identifier in `db`, or [`HashHeight::ZERO`] if absent
/// (`db.GetFrontierIdentifier`).
///
/// # Panics
/// Logs and panics on any storage or deserialization error other than [`DbError::NotFound`],
/// matching Go's fail-fast behavior pinned by `TestGetFrontierIdentifierCorrupted`.
pub fn get_frontier_identifier(db: &dyn Db) -> HashHeight {
    match read_frontier_identifier(db) {
        Ok(hh) => hh,
        Err(e) => panic!("failed to read/deserialize frontier identifier: {e}"),
    }
}

/// Resolves `hash` to its full [`HashHeight`] identifier (`db.GetIdentifierByHash`).
pub fn get_identifier_by_hash(db: &dyn Db, hash: Hash) -> Result<HashHeight, DbError> {
    let height_data = db.get(&get_height_by_hash_key(hash))?;
    if height_data.len() < 8 {
        return Err(DbError::Other(format!(
            "corrupt height bytes for hash {hash}: len {}",
            height_data.len()
        )));
    }
    let height = bytes_to_uint64(&height_data);
    Ok(HashHeight::new(hash, height))
}

/// Returns the serialized commit entry whose hash is `hash` (`db.GetEntryByHash`).
pub fn get_entry_by_hash(db: &dyn Db, hash: Hash) -> Result<Vec<u8>, DbError> {
    let hh = get_identifier_by_hash(db, hash)?;
    get_entry_by_height(db, hh.height)
}

/// Returns the serialized commit entry stored at `height` (`db.GetEntryByHeight`).
pub fn get_entry_by_height(db: &dyn Db, height: u64) -> Result<Vec<u8>, DbError> {
    db.get(&get_entry_by_height_key(height))
}
