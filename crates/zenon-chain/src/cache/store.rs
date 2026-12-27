//! `CacheStore` and borrowed `CacheView` over `zenon-store` `TableId::ChainCache`
//! (`chain/cache/store.go`).

use std::sync::Arc;

use zenon_common::bytes::bytes_to_uint64;
use zenon_common::logs::targets;
use zenon_common::math::U256;
use zenon_common::storage::{KvError, KvRead};
use zenon_common::types::{deserialize_hash_height, Address, HashHeight, ImplementedSpork};
use zenon_common::zerror;
use zenon_nom::DetailedMomentum;
use zenon_store::{
    decode_cache_value, FlatOverlay, FrontierView, Patch, PinnedStagedView, StateView, StoreError,
    TableId,
};

use crate::error::ChainError;
use crate::store::CacheReader;

use super::account::{
    chain_plasma_key_prefix_arr, decode_cache_u256, fused_amount_key_prefix_arr,
    prune_account_cache_with,
};
use super::extractor::CacheExtractor;
use super::keys::FRONTIER_IDENTIFIER_KEY;
use super::spork::{eval_cached_spork_active, spork_info_key_prefix_arr};

/// Reads the frontier momentum identifier stored in `TableId::ChainCache[[0x00]]`, returning
/// [`HashHeight::ZERO`] for an empty cache (`storage.ReadFrontierIdentifier`).
///
/// Maps [`StoreError::Closed`] to [`ChainError::CacheStopped`] preserving `"closed"` in the
/// message; logs and returns all other storage or decoding errors.
pub fn read_cache_frontier_identifier(view: StateView<'_>) -> Result<HashHeight, ChainError> {
    let raw = match view.get(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY) {
        Ok(None) => return Ok(HashHeight::ZERO),
        Ok(Some(bytes)) => {
            if matches!(view, StateView::Snapshot(_)) {
                decode_cache_value(&bytes)?.to_vec()
            } else {
                bytes
            }
        }
        Err(StoreError::Closed) => {
            return Err(ChainError::cache_stopped_with(StoreError::Closed));
        }
        Err(e) => {
            zerror!(
                target: targets::CHAIN,
                store = "cache",
                err = %e,
                "failed to read frontier identifier"
            );
            return Err(ChainError::Store(e));
        }
    };
    deserialize_hash_height(&raw).map_err(|e| {
        zerror!(
            target: targets::CHAIN,
            store = "cache",
            err = %e,
            "failed to deserialize frontier identifier"
        );
        ChainError::Type(e)
    })
}

/// Reads the frontier momentum identifier from any logical [`KvRead`] backing `TableId::ChainCache`.
///
/// Maps [`KvError::Closed`] to [`ChainError::CacheStopped`] preserving `"closed"` in the message.
pub fn read_cache_frontier_identifier_kv(kv: &dyn KvRead) -> Result<HashHeight, ChainError> {
    let raw = match kv.get(FRONTIER_IDENTIFIER_KEY) {
        Ok(None) => return Ok(HashHeight::ZERO),
        Ok(Some(bytes)) => bytes,
        Err(KvError::Closed) => {
            return Err(ChainError::cache_stopped_with(KvError::Closed));
        }
        Err(e) => {
            zerror!(
                target: targets::CHAIN,
                store = "cache",
                err = %e,
                "failed to read frontier identifier"
            );
            return Err(ChainError::Kv(e));
        }
    };
    deserialize_hash_height(&raw).map_err(|e| {
        zerror!(
            target: targets::CHAIN,
            store = "cache",
            err = %e,
            "failed to deserialize frontier identifier"
        );
        ChainError::Type(e)
    })
}

#[inline]
pub(crate) fn get_key_height(key: &[u8], prefix_len: usize) -> Result<u64, ChainError> {
    const UINT64_SIZE: usize = 8;
    let min_len = prefix_len.saturating_add(UINT64_SIZE);
    if key.len() < min_len {
        return Err(ChainError::Other(format!(
            "corrupt cache key: length {} is shorter than required minimum {}",
            key.len(),
            min_len
        )));
    }
    Ok(bytes_to_uint64(&key[key.len() - UINT64_SIZE..]))
}

#[inline]
fn decode_snapshot_val_if_needed(view: StateView<'_>, raw: Vec<u8>) -> Result<Vec<u8>, ChainError> {
    if matches!(view, StateView::Snapshot(_)) {
        Ok(decode_cache_value(&raw)?.to_vec())
    } else {
        Ok(raw)
    }
}

/// Finds the latest logical value under `prefix` at height `<= max_height` in `view`
/// (`TableId::ChainCache`), propagating iterator errors (`9ba5c1f7`) and rejecting short keys.
pub(crate) fn find_value_in_state_view(
    view: StateView<'_>,
    prefix: &[u8],
    max_height: u64,
) -> Result<Vec<u8>, ChainError> {
    let mut iter = view.reverse_prefix_iter(TableId::ChainCache, prefix)?;
    for item in &mut iter {
        let (key, val) = item?;
        let height = get_key_height(&key, prefix.len())?;
        if height <= max_height {
            return decode_snapshot_val_if_needed(view, val);
        }
    }
    Ok(Vec::new())
}

/// Finds all keys under `prefix` strictly older than the active baseline at `valid_height`
/// (retaining the latest key `<= valid_height`, including live empty zero-shadows).
pub(crate) fn find_expired_keys_in_state_view(
    view: StateView<'_>,
    prefix: &[u8],
    valid_height: u64,
) -> Result<Vec<Vec<u8>>, ChainError> {
    let mut iter = view.prefix_iter(TableId::ChainCache, prefix)?;
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for item in &mut iter {
        let (key, _) = item?;
        let height = get_key_height(&key, prefix.len())?;
        if height > valid_height {
            break;
        }
        keys.push(key);
    }
    // Keep the latest key <= valid_height (the active state at valid_height).
    if !keys.is_empty() {
        keys.pop();
    }
    Ok(keys)
}

/// Borrowed zero-allocation view over `TableId::ChainCache` anchored at `identifier`
/// (supports `StateView::Frontier`, `StateView::Staged`, `StateView::Historical`, `StateView::Empty`,
/// and `StateView::Snapshot`).
#[derive(Clone, Copy)]
pub struct CacheView<'a> {
    identifier: HashHeight,
    view: StateView<'a>,
}

impl<'a> CacheView<'a> {
    /// Opens a [`CacheView`] anchored at `identifier` if `identifier.height <= cache_frontier.height`.
    /// Returns `Ok(None)` if `view` is closed/stopped or `identifier.height` exceeds the frontier.
    pub fn try_open(
        identifier: HashHeight,
        view: StateView<'a>,
    ) -> Result<Option<Self>, ChainError> {
        let frontier = match read_cache_frontier_identifier(view) {
            Ok(f) => f,
            Err(e) if e.is_cache_stopped() => return Ok(None),
            Err(e) => return Err(e),
        };
        if identifier.height > frontier.height {
            return Ok(None);
        }
        Ok(Some(Self { identifier, view }))
    }

    /// Creates a [`CacheView`] without re-reading the frontier key (caller guarantees height validity).
    #[inline]
    #[must_use]
    pub const fn new_unchecked(identifier: HashHeight, view: StateView<'a>) -> Self {
        Self { identifier, view }
    }

    /// Momentum identifier at which reads through this view are anchored.
    #[inline]
    #[must_use]
    pub const fn identifier(&self) -> HashHeight {
        self.identifier
    }

    /// Fused QSR amount backing `address`'s plasma as of [`Self::identifier`].
    pub fn get_stake_beneficial_amount(&self, address: Address) -> Result<U256, ChainError> {
        let prefix = fused_amount_key_prefix_arr(address);
        let value = find_value_in_state_view(self.view, &prefix, self.identifier.height)?;
        decode_cache_u256(&value)
    }

    /// Cumulative chain plasma consumed by `address` as of [`Self::identifier`].
    pub fn get_chain_plasma(&self, address: Address) -> Result<U256, ChainError> {
        let prefix = chain_plasma_key_prefix_arr(address);
        let value = find_value_in_state_view(self.view, &prefix, self.identifier.height)?;
        decode_cache_u256(&value)
    }

    /// Whether `implemented` is active as of [`Self::identifier`] (always `false` at height 1).
    pub fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        let height = self.identifier.height;
        if height == 1 {
            return Ok(false);
        }
        let prefix = spork_info_key_prefix_arr(implemented.spork_id);
        let data = find_value_in_state_view(self.view, &prefix, height)?;
        eval_cached_spork_active(height, implemented, &data)
    }

    /// Extracts and prunes the sorted `TableId::ChainCache` [`Patch`] for `detailed` + `nom_patch`.
    pub fn extract_momentum(
        &self,
        detailed: &DetailedMomentum,
        nom_patch: &Patch,
    ) -> Result<Patch, ChainError> {
        if detailed.account_blocks.is_empty() && nom_patch.is_empty() {
            return Ok(Patch::new());
        }
        let view = self.view;
        let max_h = self.identifier.height;
        let mut extractor = CacheExtractor::with_plasma_lookup(detailed.momentum.height, |addr| {
            let prefix = chain_plasma_key_prefix_arr(addr);
            let value = find_value_in_state_view(view, &prefix, max_h)?;
            decode_cache_u256(&value)
        });
        extractor.extract_patch(nom_patch)?;
        let (extracted, _) = extractor.into_parts();

        let mut overlay = FlatOverlay::new(StateView::Empty, TableId::ChainCache);
        overlay.apply_patch(&extracted);
        prune_account_cache_with(&detailed.account_blocks, &mut overlay, |prefix, valid_h| {
            find_expired_keys_in_state_view(view, prefix, valid_h)
        })?;
        Ok(overlay.into_sorted_patch())
    }
}

#[derive(Clone)]
enum CacheSource {
    Frontier(Arc<FrontierView>),
    Pinned(Arc<PinnedStagedView>),
    Custom(Arc<dyn KvRead + Send + Sync>),
}

/// Owned, lock-free, `Send + Sync` derived chain-cache view anchored at [`Self::identifier`]
/// (`cache.cacheStore`), implementing [`CacheReader`].
#[derive(Clone)]
pub struct CacheStore {
    pub(crate) identifier: HashHeight,
    source: CacheSource,
}

impl CacheStore {
    /// Opens a [`CacheStore`] anchored at `identifier` over a committed [`FrontierView`].
    ///
    /// Returns `Ok(None)` when `view` is closed/stopped or `identifier.height > frontier.height`.
    /// Propagates all other storage/deserialization errors cleanly as `Err`.
    pub fn try_open_frontier(
        identifier: HashHeight,
        view: Arc<FrontierView>,
    ) -> Result<Option<Self>, ChainError> {
        let frontier = match read_cache_frontier_identifier(StateView::Frontier(&view)) {
            Ok(f) => f,
            Err(e) if e.is_cache_stopped() => return Ok(None),
            Err(e) => return Err(e),
        };
        if identifier.height > frontier.height {
            return Ok(None);
        }
        Ok(Some(Self {
            identifier,
            source: CacheSource::Frontier(view),
        }))
    }

    /// Opens a [`CacheStore`] anchored at `identifier` over an immutable [`PinnedStagedView`].
    ///
    /// Returns `Ok(None)` when `view` is closed/stopped or `identifier.height > frontier.height`.
    /// Propagates all other storage/deserialization errors cleanly as `Err`.
    pub fn try_open_pinned(
        identifier: HashHeight,
        view: Arc<PinnedStagedView>,
    ) -> Result<Option<Self>, ChainError> {
        let frontier = match read_cache_frontier_identifier(StateView::Pinned(&view)) {
            Ok(f) => f,
            Err(e) if e.is_cache_stopped() => return Ok(None),
            Err(e) => return Err(e),
        };
        if identifier.height > frontier.height {
            return Ok(None);
        }
        Ok(Some(Self {
            identifier,
            source: CacheSource::Pinned(view),
        }))
    }

    /// Opens a [`CacheStore`] anchored at `identifier` over a logical [`KvRead`] store (primarily
    /// for unit/fault-injection tests).
    pub fn try_open_kv(
        identifier: HashHeight,
        kv: Arc<dyn KvRead + Send + Sync>,
    ) -> Result<Option<Self>, ChainError> {
        let frontier = match read_cache_frontier_identifier_kv(&*kv) {
            Ok(f) => f,
            Err(e) if e.is_cache_stopped() => return Ok(None),
            Err(e) => return Err(e),
        };
        if identifier.height > frontier.height {
            return Ok(None);
        }
        Ok(Some(Self {
            identifier,
            source: CacheSource::Custom(kv),
        }))
    }

    /// Constructs a [`CacheStore`] over `view` without re-reading `[0x00]`.
    #[inline]
    #[must_use]
    pub fn from_frontier_unchecked(identifier: HashHeight, view: Arc<FrontierView>) -> Self {
        Self {
            identifier,
            source: CacheSource::Frontier(view),
        }
    }

    /// Constructs a [`CacheStore`] over a [`PinnedStagedView`] without re-reading `[0x00]`.
    #[inline]
    #[must_use]
    pub fn from_pinned_unchecked(identifier: HashHeight, view: Arc<PinnedStagedView>) -> Self {
        Self {
            identifier,
            source: CacheSource::Pinned(view),
        }
    }

    /// Constructs a [`CacheStore`] over a custom [`KvRead`] without re-reading `[0x00]`.
    #[inline]
    #[must_use]
    pub fn from_kv_unchecked(identifier: HashHeight, kv: Arc<dyn KvRead + Send + Sync>) -> Self {
        Self {
            identifier,
            source: CacheSource::Custom(kv),
        }
    }

    /// Extracts and prunes the sorted `TableId::ChainCache` [`Patch`] for `detailed` + `nom_patch`
    /// (1:1 replacement for v1 `apply_momentum` + `changes()`).
    pub fn extract_momentum(
        &self,
        detailed: &DetailedMomentum,
        changes: &Patch,
    ) -> Result<Patch, ChainError> {
        if detailed.account_blocks.is_empty() && changes.is_empty() {
            return Ok(Patch::new());
        }
        let mut extractor = CacheExtractor::from_reader(self, detailed.momentum.height);
        extractor.extract_patch(changes)?;
        let (extracted, _) = extractor.into_parts();

        let mut overlay = FlatOverlay::new(StateView::Empty, TableId::ChainCache);
        overlay.apply_patch(&extracted);
        prune_account_cache_with(&detailed.account_blocks, &mut overlay, |prefix, valid_h| {
            self.find_expired_keys(prefix, valid_h)
        })?;
        Ok(overlay.into_sorted_patch())
    }

    pub(crate) fn find_value(&self, prefix: &[u8]) -> Result<Vec<u8>, ChainError> {
        match &self.source {
            CacheSource::Frontier(view) => {
                find_value_in_state_view(StateView::Frontier(view), prefix, self.identifier.height)
            }
            CacheSource::Pinned(view) => {
                find_value_in_state_view(StateView::Pinned(view), prefix, self.identifier.height)
            }
            CacheSource::Custom(kv) => {
                let mut iter = kv.iter_prefix(prefix)?;
                while let Some(item) = iter.next_back() {
                    let (key, val) = item?;
                    let height = get_key_height(&key, prefix.len())?;
                    if height <= self.identifier.height {
                        return Ok(val);
                    }
                }
                Ok(Vec::new())
            }
        }
    }

    pub(crate) fn find_expired_keys(
        &self,
        prefix: &[u8],
        valid_height: u64,
    ) -> Result<Vec<Vec<u8>>, ChainError> {
        match &self.source {
            CacheSource::Frontier(view) => {
                find_expired_keys_in_state_view(StateView::Frontier(view), prefix, valid_height)
            }
            CacheSource::Pinned(view) => {
                find_expired_keys_in_state_view(StateView::Pinned(view), prefix, valid_height)
            }
            CacheSource::Custom(kv) => {
                let mut iter = kv.iter_prefix(prefix)?;
                let mut keys: Vec<Vec<u8>> = Vec::new();
                for item in &mut iter {
                    let (key, _) = item?;
                    let height = get_key_height(&key, prefix.len())?;
                    if height > valid_height {
                        break;
                    }
                    keys.push(key);
                }
                if !keys.is_empty() {
                    keys.pop();
                }
                Ok(keys)
            }
        }
    }
}

/// Convenience constructor returning `Option<Arc<dyn CacheReader>>` anchored at `identifier`
/// over `view` (`cache.NewCacheStore`).
pub fn new_cache_store(
    identifier: HashHeight,
    view: Arc<FrontierView>,
) -> Option<Arc<dyn CacheReader>> {
    match CacheStore::try_open_frontier(identifier, view) {
        Ok(Some(cs)) => Some(Arc::new(cs)),
        Ok(None) => None,
        Err(err) => {
            zerror!(
                target: targets::CHAIN,
                store = "cache",
                identifier = ?identifier,
                err = %err,
                "failed to open cache store"
            );
            None
        }
    }
}

impl CacheReader for CacheStore {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }

    fn get_stake_beneficial_amount(&self, address: Address) -> Result<U256, ChainError> {
        self.get_stake_beneficial_amount_impl(address)
    }

    fn get_chain_plasma(&self, address: Address) -> Result<U256, ChainError> {
        self.get_chain_plasma_impl(address)
    }

    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        self.is_spork_active_impl(implemented)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zenon_abi::definition::Spork;
    use zenon_common::encoding::hex::{decode_hex, encode_hex};
    use zenon_common::errors::expect_string;
    use zenon_common::storage::{KvError, KvIter as StorageKvIter, KvWrite, MemKv};
    use zenon_common::types::{Hash, SPORK_CONTRACT, TOKEN_CONTRACT};
    use zenon_nom::{
        AccountBlock, Momentum, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    };
    use zenon_store::{MomentumCommitInput, StoreConfig, VersionedStore};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "zenon_chain_cache_test_{tag}_{}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn debug_patch_str(patch: &Patch) -> String {
        let mut out = String::new();
        for (k, opt_v) in patch.iter() {
            match opt_v {
                Some(v) => {
                    let _ = writeln!(out, "{} - {}", encode_hex(k), encode_hex(v));
                }
                None => {
                    let _ = writeln!(out, "DELETE {}", encode_hex(k));
                }
            }
        }
        out
    }

    fn debug_chain_cache_table(view: &FrontierView) -> String {
        let mut out = String::new();
        let iter = view.prefix_iter(TableId::ChainCache, &[]).unwrap();
        for item in iter {
            let (k, v) = item.unwrap();
            let _ = writeln!(out, "{} - {}", encode_hex(&k), encode_hex(&v));
        }
        out
    }

    fn commit_cache_patch(store: &mut VersionedStore, id: HashHeight, cache_patch: Patch) {
        let m = Momentum {
            height: id.height,
            hash: id.hash,
            ..Default::default()
        };
        let input = MomentumCommitInput {
            identifier: id,
            momentum_proto: m.serialize().unwrap(),
            nom_patch: Patch::new(),
            chain_cache_patch: cache_patch,
            consensus_ops: Vec::new(),
            meta_ops: Vec::new(),
        };
        store.stage_momentum(input).unwrap();
        store.drain().unwrap();
    }

    fn mock_patch() -> Patch {
        let mut patch = Patch::new();
        let fused_plasma_key = decode_hex(
            "0301b3b6e5adcb4c1ff61be98c6318c6318c6318c60402aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        patch.put(&fused_plasma_key, &[1]);
        let spork_key = decode_hex(
            "0301b3b6e5adcb4d00bc76318c6318c6318c6318c60401aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        patch.put(&spork_key, &[1]);
        let chain_plasma_key = decode_hex("03aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa05").unwrap();
        patch.put(&chain_plasma_key, &[1]);
        patch
    }

    fn mock_identifier(height: u64) -> HashHeight {
        HashHeight::new(Hash::new(height.to_string().as_bytes()), height)
    }

    #[test]
    fn extractor_exact_go_hex_parity_and_delete_empty_value() {
        let dir = TestDir::new("extractor_parity");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();

        let mut identifier = HashHeight::ZERO;
        let cs = new_cache_store(identifier, store.frontier_view()).unwrap();

        let changes = mock_patch();
        let mut extractor = CacheExtractor::from_reader(&*cs, 1);
        extractor.extract_patch(&changes).unwrap();
        expect_string(
            &debug_patch_str(&extractor.patch),
            "
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
",
        );

        identifier = mock_identifier(1);
        commit_cache_patch(&mut store, identifier, extractor.patch);
        expect_string(
            &debug_chain_cache_table(&store.frontier_view()),
            "
00 - 0a220a2067b176705b46206614219f47a05aee7ae6a3edbe850bbbe214c536b989aea4d21001
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
",
        );

        let cs = new_cache_store(identifier, store.frontier_view()).unwrap();
        let changes = mock_patch();
        let mut extractor = CacheExtractor::from_reader(&*cs, 2);
        extractor.extract_patch(&changes).unwrap();
        // Chain plasma did not change (still 1), so only fused & spork are emitted!
        expect_string(
            &debug_patch_str(&extractor.patch),
            "
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
",
        );

        identifier = mock_identifier(2);
        commit_cache_patch(&mut store, identifier, extractor.patch);
        expect_string(
            &debug_chain_cache_table(&store.frontier_view()),
            "
00 - 0a220a20b1b1bd1ed240b1496c81ccf19ceccf2af6fd24fac10ae42023628abbe26873101002
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
",
        );

        // Verify Delete emits a present empty value (1-byte `[0x01]` tag in `TableId::ChainCache`:
        // clears at height 3 while preserving heights 1/2!).
        let cs = new_cache_store(identifier, store.frontier_view()).unwrap();
        let mut del_patch = Patch::new();
        let fused_key = decode_hex(
            "0301b3b6e5adcb4c1ff61be98c6318c6318c6318c60402aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        del_patch.delete(&fused_key);
        let mut extractor = CacheExtractor::from_reader(&*cs, 3);
        extractor.extract_patch(&del_patch).unwrap();
        expect_string(
            &debug_patch_str(&extractor.patch),
            "0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000003 - ",
        );
        let id3 = mock_identifier(3);
        commit_cache_patch(&mut store, id3, extractor.patch);

        let beneficiary = Address([0xaa; 20]);
        assert_eq!(
            new_cache_store(id3, store.frontier_view())
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            U256::ZERO
        );
        assert_eq!(
            new_cache_store(identifier, store.frontier_view())
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            U256::ONE
        );

        store.stop().unwrap();
    }

    #[test]
    fn new_cache_store_stopped_after_acquisition_returns_none() {
        let dir = TestDir::new("stopped_after_acq");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let view = store.frontier_view();
        store.stop().unwrap();
        assert!(
            CacheStore::try_open_frontier(HashHeight::ZERO, Arc::clone(&view))
                .unwrap()
                .is_none()
        );
        assert!(new_cache_store(HashHeight::ZERO, view).is_none());
    }

    struct ErrKv(String);

    impl KvRead for ErrKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Err(KvError::Other(self.0.clone()))
        }

        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
            Ok(Box::new(std::iter::once(Err(KvError::Other(
                self.0.clone(),
            )))))
        }
    }

    #[test]
    fn new_cache_store_other_read_error_returns_err() {
        let kv: Arc<dyn KvRead + Send + Sync> = Arc::new(ErrKv("disk read failed".into()));
        let err = match CacheStore::try_open_kv(HashHeight::ZERO, kv) {
            Ok(_) => panic!("expected read error"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("disk read failed"), "got: {err}");
        assert!(!err.is_cache_stopped());
    }

    struct MockIterKv {
        err_msg: Option<String>,
    }

    impl KvRead for MockIterKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Ok(None)
        }

        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
            match &self.err_msg {
                Some(msg) => Ok(Box::new(std::iter::once(Err(KvError::Other(msg.clone()))))),
                None => Ok(Box::new(std::iter::empty())),
            }
        }
    }

    #[test]
    fn find_value_last_error_and_empty() {
        let cs_err = CacheStore::from_kv_unchecked(
            HashHeight::ZERO,
            Arc::new(MockIterKv {
                err_msg: Some("sentinel: iterator seek error".into()),
            }),
        );
        let err = cs_err.find_value(&[0x03]).unwrap_err();
        assert!(err.to_string().contains("sentinel: iterator seek error"));

        let cs_empty =
            CacheStore::from_kv_unchecked(HashHeight::ZERO, Arc::new(MockIterKv { err_msg: None }));
        let val = cs_empty.find_value(&[0x03]).unwrap();
        assert!(val.is_empty());
    }

    #[test]
    fn closed_db_iterator_preserves_is_closed() {
        let dir = TestDir::new("closed_iter");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let view = store.frontier_view();
        store.stop().unwrap();

        let cs = CacheStore::from_frontier_unchecked(HashHeight::ZERO, view);
        let err = cs.find_value(&[0x03]).unwrap_err();
        assert!(err.is_closed(), "expected is_closed(), got {err}");
        let err2 = cs.find_expired_keys(&[0x03], 10).unwrap_err();
        assert!(err2.is_closed(), "expected is_closed(), got {err2}");
    }

    #[test]
    fn corrupt_short_cache_key_and_short_extractor_key_do_not_panic() {
        let mut mem = MemKv::new();
        // Prefix is 3 bytes (`[0x03, 0x00, 0xaa]`), key is only 5 bytes (< 3 + 8).
        mem.put(&[0x03, 0x00, 0xaa, 0x01, 0x02], &[1]).unwrap();
        let cs = CacheStore::from_kv_unchecked(HashHeight::new(Hash::ZERO, 10), Arc::new(mem));
        let err = cs.find_value(&[0x03, 0x00, 0xaa]).unwrap_err();
        assert!(err.to_string().contains("corrupt cache key"), "got {err}");
        let err2 = cs.find_expired_keys(&[0x03, 0x00, 0xaa], 10).unwrap_err();
        assert!(err2.to_string().contains("corrupt cache key"), "got {err2}");

        // Extractor ignores corrupt `0x03`-prefixed patch keys shorter than 21 bytes.
        let mut short_patch = Patch::new();
        short_patch.put(&[0x03, 0x01, 0x02], &[9]);
        short_patch.delete(&[0x03, 0x01]);
        let mut extractor = CacheExtractor::from_reader(&cs, 5);
        extractor.extract_patch(&short_patch).unwrap();
        assert!(extractor.patch.is_empty());
    }

    #[test]
    fn read_cache_frontier_identifier_closed_empty_roundtrip_corrupted_other_err() {
        // Closed FrontierView -> CacheStopped with "closed" in message.
        let dir = TestDir::new("read_frontier");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let view = store.frontier_view();
        store.stop().unwrap();
        let err = read_cache_frontier_identifier(StateView::Frontier(&view)).unwrap_err();
        assert!(err.is_cache_stopped(), "want CacheStopped, got {err:?}");
        assert!(err.to_string().contains("closed"), "got: {err}");

        // Empty -> HashHeight::ZERO.
        assert_eq!(
            read_cache_frontier_identifier_kv(&MemKv::new()).unwrap(),
            HashHeight::ZERO
        );

        // Roundtrip.
        let mut mem = MemKv::new();
        let want = mock_identifier(7);
        mem.put(FRONTIER_IDENTIFIER_KEY, &want.serialize()).unwrap();
        assert_eq!(read_cache_frontier_identifier_kv(&mem).unwrap(), want);

        // Corrupted -> error, NOT CacheStopped.
        let mut mem = MemKv::new();
        mem.put(FRONTIER_IDENTIFIER_KEY, &[0xff, 0xfe, 0xfd])
            .unwrap();
        let err = read_cache_frontier_identifier_kv(&mem).unwrap_err();
        assert!(!err.is_cache_stopped());

        // Other DB read error -> NOT CacheStopped.
        let err_kv = ErrKv("disk read failed".into());
        let err = read_cache_frontier_identifier_kv(&err_kv).unwrap_err();
        assert!(err.to_string().contains("disk read failed"));
        assert!(!err.is_cache_stopped());
    }

    #[test]
    fn is_spork_active_height_one_always_false_and_delayed_activation() {
        let dir = TestDir::new("spork_height1_delay");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();

        let spork_id = Hash::new(b"delayed-spork");
        let implemented = ImplementedSpork { spork_id };

        // Commit a spork at height 1 with enforcement_height = 0: height 1 MUST still be false!
        let early_spork = Spork {
            id: spork_id,
            name: "early".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height: 0,
        };
        let mut spork_nom_key = Vec::new();
        spork_nom_key.extend_from_slice(crate::momentum::ACCOUNT_STORE_PREFIX);
        spork_nom_key.extend_from_slice(SPORK_CONTRACT.as_bytes());
        spork_nom_key.extend_from_slice(crate::account::STORAGE_KEY_PREFIX);
        spork_nom_key.extend_from_slice(&early_spork.key());

        let mut p1 = Patch::new();
        p1.put(&spork_nom_key, &early_spork.data());
        let cs0 = new_cache_store(HashHeight::ZERO, store.frontier_view()).unwrap();
        let mut ext1 = CacheExtractor::from_reader(&*cs0, 1);
        ext1.extract_patch(&p1).unwrap();
        commit_cache_patch(&mut store, mock_identifier(1), ext1.patch);

        // Height 1 MUST return false (`bbfe5e92` / Bend B5).
        let cs1 = new_cache_store(mock_identifier(1), store.frontier_view()).unwrap();
        assert!(!cs1.is_spork_active(&implemented).unwrap());

        // Advance to height 2: now active!
        commit_cache_patch(&mut store, mock_identifier(2), Patch::new());
        let cs2 = new_cache_store(mock_identifier(2), store.frontier_view()).unwrap();
        assert!(cs2.is_spork_active(&implemented).unwrap());

        // Delayed activation (`cache_active_height`): second spork activated at height 5 with
        // enforcement_height = 3 is NOT active at height 4, IS active at height 5!
        let spork2_id = Hash::new(b"spork-2");
        let spork2_impl = ImplementedSpork {
            spork_id: spork2_id,
        };
        let delayed_spork = Spork {
            id: spork2_id,
            name: "delayed".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height: 3,
        };
        let mut spork2_key = Vec::new();
        spork2_key.extend_from_slice(crate::momentum::ACCOUNT_STORE_PREFIX);
        spork2_key.extend_from_slice(SPORK_CONTRACT.as_bytes());
        spork2_key.extend_from_slice(crate::account::STORAGE_KEY_PREFIX);
        spork2_key.extend_from_slice(&delayed_spork.key());

        commit_cache_patch(&mut store, mock_identifier(3), Patch::new());
        commit_cache_patch(&mut store, mock_identifier(4), Patch::new());
        let mut p5 = Patch::new();
        p5.put(&spork2_key, &delayed_spork.data());
        let cs4 = new_cache_store(mock_identifier(4), store.frontier_view()).unwrap();
        let mut ext5 = CacheExtractor::from_reader(&*cs4, 5);
        ext5.extract_patch(&p5).unwrap();
        commit_cache_patch(&mut store, mock_identifier(5), ext5.patch);

        assert!(!new_cache_store(mock_identifier(4), store.frontier_view())
            .unwrap()
            .is_spork_active(&spork2_impl)
            .unwrap());
        assert!(new_cache_store(mock_identifier(5), store.frontier_view())
            .unwrap()
            .is_spork_active(&spork2_impl)
            .unwrap());

        store.stop().unwrap();
    }

    #[test]
    fn prune_account_cache_preserves_baseline_including_zero_shadow() {
        let dir = TestDir::new("prune_baseline");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let alice = Address([0x11; 20]);

        let fused_nom_key = {
            let mut k = Vec::new();
            k.extend_from_slice(crate::momentum::ACCOUNT_STORE_PREFIX);
            k.extend_from_slice(zenon_common::types::PLASMA_CONTRACT.as_bytes());
            k.extend_from_slice(crate::account::STORAGE_KEY_PREFIX);
            k.push(zenon_abi::definition::FUSED_AMOUNT_KEY_PREFIX[0]);
            k.extend_from_slice(alice.as_bytes());
            k
        };

        // h=1: fused = 100
        let mut p1 = Patch::new();
        p1.put(&fused_nom_key, &U256::from_u64(100).to_be_bytes_32());
        let cs0 = CacheStore::try_open_frontier(HashHeight::ZERO, store.frontier_view())
            .unwrap()
            .unwrap();
        let mut ext1 = CacheExtractor::from_reader(&cs0, 1);
        ext1.extract_patch(&p1).unwrap();
        commit_cache_patch(&mut store, mock_identifier(1), ext1.patch);

        // h=2: fused = 200
        let mut p2 = Patch::new();
        p2.put(&fused_nom_key, &U256::from_u64(200).to_be_bytes_32());
        let cs1 = CacheStore::try_open_frontier(mock_identifier(1), store.frontier_view())
            .unwrap()
            .unwrap();
        let mut ext2 = CacheExtractor::from_reader(&cs1, 2);
        ext2.extract_patch(&p2).unwrap();
        commit_cache_patch(&mut store, mock_identifier(2), ext2.patch);

        // h=3: fused deleted -> present empty value `[0x01]` zero-shadow!
        let mut p3 = Patch::new();
        p3.delete(&fused_nom_key);
        let cs2 = CacheStore::try_open_frontier(mock_identifier(2), store.frontier_view())
            .unwrap()
            .unwrap();
        let mut ext3 = CacheExtractor::from_reader(&cs2, 3);
        ext3.extract_patch(&p3).unwrap();
        commit_cache_patch(&mut store, mock_identifier(3), ext3.patch);

        let cs3 = CacheStore::try_open_frontier(mock_identifier(3), store.frontier_view())
            .unwrap()
            .unwrap();
        // A send in a contract receive that names Alice prunes nothing (`extractAccountAcks` of
        // go-zenon-v1 gives no account for these blocks): Alice may still acknowledge h=1.
        let send = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: alice,
            momentum_acknowledged: mock_identifier(3),
            ..Default::default()
        };
        let receive = AccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: TOKEN_CONTRACT,
            momentum_acknowledged: mock_identifier(3),
            descendant_blocks: vec![send].into(),
            ..Default::default()
        };
        let at_height_4 = Momentum {
            height: 4,
            hash: mock_identifier(4).hash,
            ..Default::default()
        };
        let detailed = DetailedMomentum::new(at_height_4, vec![receive]);
        let patch = cs3.extract_momentum(&detailed, &Patch::new()).unwrap();
        assert!(patch.is_empty());

        // h=4: Alice submits block acknowledging h=3 -> prunes h=1 and h=2, MUST keep h=3 zero-shadow!
        let detailed4 = DetailedMomentum::new(
            Momentum {
                height: 4,
                hash: mock_identifier(4).hash,
                ..Default::default()
            },
            vec![AccountBlock {
                address: alice,
                momentum_acknowledged: mock_identifier(3),
                ..Default::default()
            }],
        );
        let patch4 = cs3.extract_momentum(&detailed4, &Patch::new()).unwrap();
        commit_cache_patch(&mut store, mock_identifier(4), patch4);

        // At height 4, fused MUST still read 0 (zero-shadow at h=3 preserved), and only 1 fused
        // key remains under Alice's prefix (h=1 and h=2 physically deleted!).
        let fv = store.frontier_view();
        let cs4 = CacheStore::try_open_frontier(mock_identifier(4), Arc::clone(&fv))
            .unwrap()
            .unwrap();
        assert_eq!(cs4.get_stake_beneficial_amount(alice).unwrap(), U256::ZERO);

        let prefix = fused_amount_key_prefix_arr(alice);
        let remaining: Vec<_> = fv
            .prefix_iter(TableId::ChainCache, &prefix)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(get_key_height(&remaining[0].0, prefix.len()).unwrap(), 3);
        assert!(remaining[0].1.is_empty());

        store.stop().unwrap();
    }
}
