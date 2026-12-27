//! Where the chain cache is, seen from a momentum of the chain. A node that starts brings it to its
//! frontier, `znnd rollback` to the momentum it goes back to.

use zenon_common::types::{deserialize_hash_height, HashHeight};
use zenon_store::{
    chain_cache_rb_key, decode_cache_value, height_by_hash_key, FrontierView, Patch, TableId,
    FRONTIER_IDENTIFIER_KEY,
};

use crate::error::ChainError;

/// How many of the last heights the chain cache must be able to go back when a node starts: as many
/// as the longest reorg that a node makes. go-zenon-v1 needs no such number, because its running
/// node makes a cache again that can't go back far enough.
pub const CACHE_REORG_DEPTH: u64 = 30;

/// Where the chain cache is (go-zenon-v1 `planCacheAction`, `internal/node/rollback.go`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachePosition {
    /// It is at the momentum. If there is none, at height 0, it has no row.
    Aligned,
    /// It is at an earlier momentum of the same chain and can go on from there.
    Behind,
    /// It is at a later height and can go back from there.
    Ahead,
    /// It says that it holds nothing, or nobody knows what.
    Empty,
    /// It is on another chain or on none, or too far ahead to go back.
    Unusable,
}

/// Where the chain cache of `view` is, seen from `target`, a momentum of the chain of `view`. Also
/// the momentum that the cache is at, height 0 if there is none.
pub fn chain_cache_position(
    view: &FrontierView,
    target: HashHeight,
) -> Result<(CachePosition, HashHeight), ChainError> {
    let cached = stored_frontier(view)?.unwrap_or(HashHeight::ZERO);
    let position = if cached.is_zero() {
        if target.is_zero() && !has_rows(view)? {
            CachePosition::Aligned
        } else {
            CachePosition::Empty
        }
    } else if cached == target {
        CachePosition::Aligned
    } else if cached.height < target.height && is_in_chain(view, cached)? {
        CachePosition::Behind
    } else if cached.height > target.height && goes_back(view, cached.height, target)? {
        CachePosition::Ahead
    } else {
        CachePosition::Unusable
    };
    Ok((position, cached))
}

/// The momentum that the chain cache on disk is at. `None` if it has none, or a value that is not
/// one: such a cache is lost.
fn stored_frontier(view: &FrontierView) -> Result<Option<HashHeight>, ChainError> {
    let snapshot = view.snapshot();
    let raw = snapshot.get(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY)?;
    Ok(raw.and_then(|raw| deserialize_hash_height(decode_cache_value(&raw).ok()?).ok()))
}

fn has_rows(view: &FrontierView) -> Result<bool, ChainError> {
    for table in [TableId::ChainCache, TableId::ChainCacheRb] {
        if view.snapshot().range(table, &[], &[])?.next().is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_in_chain(view: &FrontierView, id: HashHeight) -> Result<bool, ChainError> {
    let height = view.get(TableId::NomState, &height_by_hash_key(id.hash))?;
    Ok(height.as_deref() == Some(id.height.to_be_bytes().as_slice()))
}

/// Whether the cache has every inverse from height `from` down to `target`, and they lead there.
fn goes_back(view: &FrontierView, from: u64, target: HashHeight) -> Result<bool, ChainError> {
    for below in target.height..from {
        let Some(inverse) = inverse(view, below + 1)? else {
            return Ok(false);
        };
        let Some(restored) = restored_frontier(&inverse) else {
            return Ok(false);
        };
        if restored.height != below || (below == target.height && restored != target) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn restored_frontier(inverse: &[u8]) -> Option<HashHeight> {
    let inverse = Patch::from_dump(inverse).ok()?;
    let frontier = inverse
        .iter()
        .filter(|(k, _)| *k == FRONTIER_IDENTIFIER_KEY);
    deserialize_hash_height(frontier.last()?.1?).ok()
}

fn inverse(view: &FrontierView, height: u64) -> Result<Option<Vec<u8>>, ChainError> {
    Ok(view.get(TableId::ChainCacheRb, &chain_cache_rb_key(height))?)
}

/// Whether a cache that is right up to `kept` can follow a reorg as soon as it is at `frontier`.
pub(crate) fn has_inverses_for_a_reorg(
    view: &FrontierView,
    kept: u64,
    frontier: u64,
) -> Result<bool, ChainError> {
    // Nobody goes back below the genesis.
    let below = frontier.saturating_sub(CACHE_REORG_DEPTH).max(1);
    for height in below + 1..=kept {
        if inverse(view, height)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}
