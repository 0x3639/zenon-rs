//! Consensus database (`consensus/storage/db.go`).
//!
//! Backed by `zenon_store`'s unified `TableId::Consensus` (`0x00 || be_u64(period)`,
//! `0x01 || be_u64(epoch)`, `0x0a || proof_hash[32]`) fronted by `3` independent
//! [`zenon_common::lru::LruMap`] caches (default `3 x 2,016` entries = 1 week of Alphanet ticks)
//! guarded by strict `L5` [`Mutex`]es.
//!
//! Concurrency contract (`OWNERSHIP.tsv` & `docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1):
//! Each cache lock (`L5`) is held strictly for in-memory `get`/`put`/`pop` and NEVER across
//! storage I/O or across another lock.

use std::path::Path;
use std::sync::Arc;

use zenon_chain::{Chain, ChainError};
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, HASH_SIZE};
use zenon_store::{
    MemEngine, RedbEngine, StateBackend, TableId, VersionedStore, WriteBatch,
    DEFAULT_REDB_CACHE_BYTES,
};

use crate::error::ConsensusError;

use super::election_data::ElectionData;
use super::point::Point;

/// Keys points aggregated per election tick (`storage.PrefixPeriodPoint`).
pub const PREFIX_PERIOD_POINT: u8 = 0;

/// Keys points aggregated per 24-hour epoch tick (`storage.PrefixEpochPoint`).
pub const PREFIX_EPOCH_POINT: u8 = 1;

/// Number of point key prefixes (`storage.NumPointTypes`).
pub const NUM_POINT_TYPES: usize = 2;

/// Keys election results by the hash of their proof momentum (`storage.PrefixElectionResult`).
pub const PREFIX_ELECTION_RESULT: u8 = 10;

/// Default LRU capacity per consensus cache (`7 days / 300s = 2,016` Alphanet election ticks).
pub const DEFAULT_CONSENSUS_CACHE_SIZE: usize = 2_016;

/// Returns the database key of an election result anchored at `hash`:
/// `[PREFIX_ELECTION_RESULT] || hash[32]` (`storage.CreateElectionResultKey`).
#[must_use]
pub fn create_election_result_key(hash: Hash) -> [u8; 1 + HASH_SIZE] {
    let mut key = [0u8; 1 + HASH_SIZE];
    key[0] = PREFIX_ELECTION_RESULT;
    key[1..1 + HASH_SIZE].copy_from_slice(hash.bytes());
    key
}

/// Returns the database key of a point at `height`:
/// `[prefix] || be_u64(height)` (`storage.CreatePointKey`).
#[must_use]
pub fn create_point_key(prefix: u8, height: u64) -> [u8; 1 + 8] {
    let mut key = [0u8; 1 + 8];
    key[0] = prefix;
    key[1..9].copy_from_slice(&height.to_be_bytes());
    key
}

enum ConsensusStorage {
    /// Shares a [`Chain`]'s unified 5-table `VersionedStore` (`TableId::Consensus`), with
    /// lock-free reads via `FrontierView` and C1-lockstep writes/deletes.
    Chain(Arc<Chain>),
    /// Backed by a shared `VersionedStore` (`TableId::Consensus`).
    Store(Arc<Mutex<VersionedStore>>),
    /// Standalone [`StateBackend`] (`MemEngine` or `RedbEngine`, `TableId::Consensus`).
    Backend(Arc<dyn StateBackend>),
}

#[inline]
fn map_chain_store_err(err: ChainError) -> ConsensusError {
    match err {
        ChainError::Store(s) => ConsensusError::Store(s),
        other => ConsensusError::Chain(other),
    }
}

impl ConsensusStorage {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, ConsensusError> {
        match self {
            Self::Chain(chain) => chain.get_consensus(key).map_err(map_chain_store_err),
            Self::Store(store) => Ok(store.lock().get_consensus(key)?),
            Self::Backend(backend) => Ok(backend.snapshot()?.get(TableId::Consensus, key)?),
        }
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), ConsensusError> {
        match self {
            Self::Chain(chain) => chain.put_consensus(key, value).map_err(map_chain_store_err),
            Self::Store(store) => Ok(store.lock().put_consensus(key, value)?),
            Self::Backend(backend) => {
                let mut wb = WriteBatch::new();
                wb.put(TableId::Consensus, key.to_vec(), value.to_vec());
                let _ = backend.commit_batch(wb)?;
                Ok(())
            }
        }
    }

    fn delete(&self, key: &[u8]) -> Result<(), ConsensusError> {
        match self {
            Self::Chain(chain) => chain.delete_consensus(key).map_err(map_chain_store_err),
            Self::Store(store) => Ok(store.lock().delete_consensus(key)?),
            Self::Backend(backend) => {
                let mut wb = WriteBatch::new();
                wb.delete(TableId::Consensus, key.to_vec());
                let _ = backend.commit_batch(wb)?;
                Ok(())
            }
        }
    }
}

/// Consensus key-value store backed by `zenon_store` `TableId::Consensus` with 3 independent
/// `L5`-ranked LRU caches (`storage.DB`).
pub struct ConsensusDb {
    storage: ConsensusStorage,
    election_cache: Mutex<LruMap<Hash, Arc<ElectionData>>>,
    point_cache: [Mutex<LruMap<u64, Arc<Point>>>; NUM_POINT_TYPES],
}

impl ConsensusDb {
    fn with_storage(
        storage: ConsensusStorage,
        election_cache_size: usize,
        point_cache_size: usize,
    ) -> Self {
        assert!(
            election_cache_size > 0,
            "election_cache_size must be positive"
        );
        assert!(point_cache_size > 0, "point_cache_size must be positive");

        Self {
            storage,
            election_cache: Mutex::with_rank(LruMap::new(election_cache_size), lock_rank::L5),
            point_cache: [
                Mutex::with_rank(LruMap::new(point_cache_size), lock_rank::L5),
                Mutex::with_rank(LruMap::new(point_cache_size), lock_rank::L5),
            ],
        }
    }

    /// Creates a [`ConsensusDb`] sharing `chain`'s unified `VersionedStore` (`TableId::Consensus`)
    /// with explicit LRU capacities.
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`.
    #[must_use]
    pub fn from_chain(
        chain: Arc<Chain>,
        election_cache_size: usize,
        point_cache_size: usize,
    ) -> Self {
        Self::with_storage(
            ConsensusStorage::Chain(chain),
            election_cache_size,
            point_cache_size,
        )
    }

    /// Creates a [`ConsensusDb`] sharing `chain`'s unified `VersionedStore` with default
    /// `3 x 2,016` LRU capacities.
    #[must_use]
    pub fn from_chain_default(chain: Arc<Chain>) -> Self {
        Self::from_chain(
            chain,
            DEFAULT_CONSENSUS_CACHE_SIZE,
            DEFAULT_CONSENSUS_CACHE_SIZE,
        )
    }

    /// Creates a [`ConsensusDb`] backed by a shared [`VersionedStore`] (`TableId::Consensus`).
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`.
    #[must_use]
    pub fn from_store(
        store: Arc<Mutex<VersionedStore>>,
        election_cache_size: usize,
        point_cache_size: usize,
    ) -> Self {
        Self::with_storage(
            ConsensusStorage::Store(store),
            election_cache_size,
            point_cache_size,
        )
    }

    /// Creates a [`ConsensusDb`] wrapping a standalone [`StateBackend`] (`MemEngine` /
    /// `RedbEngine`, `TableId::Consensus`).
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`.
    #[must_use]
    pub fn from_backend(
        backend: Arc<dyn StateBackend>,
        election_cache_size: usize,
        point_cache_size: usize,
    ) -> Self {
        Self::with_storage(
            ConsensusStorage::Backend(backend),
            election_cache_size,
            point_cache_size,
        )
    }

    /// Creates a standalone in-memory [`ConsensusDb`] backed by [`MemEngine`].
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`.
    #[must_use]
    pub fn in_memory(election_cache_size: usize, point_cache_size: usize) -> Self {
        Self::from_backend(
            Arc::new(MemEngine::new()),
            election_cache_size,
            point_cache_size,
        )
    }

    /// Opens a standalone persistent `redb`-backed [`ConsensusDb`] at `dir`.
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`.
    pub fn open_redb(
        dir: &Path,
        redb_cache_bytes: usize,
        election_cache_size: usize,
        point_cache_size: usize,
    ) -> Result<Self, ConsensusError> {
        let engine = RedbEngine::open(dir, redb_cache_bytes)?;
        Ok(Self::from_backend(
            Arc::new(engine),
            election_cache_size,
            point_cache_size,
        ))
    }

    /// Opens a standalone persistent `redb`-backed [`ConsensusDb`] at `dir` using default
    /// `redb` cache size and `3 x 2,016` LRU capacities.
    pub fn open_redb_default(dir: &Path) -> Result<Self, ConsensusError> {
        Self::open_redb(
            dir,
            DEFAULT_REDB_CACHE_BYTES,
            DEFAULT_CONSENSUS_CACHE_SIZE,
            DEFAULT_CONSENSUS_CACHE_SIZE,
        )
    }

    fn point_cache_for(
        &self,
        prefix: u8,
    ) -> Result<&Mutex<LruMap<u64, Arc<Point>>>, ConsensusError> {
        self.point_cache
            .get(prefix as usize)
            .ok_or(ConsensusError::InvalidPointPrefix(prefix))
    }

    /// Clears all in-memory LRU caches without modifying persisted storage.
    pub fn clear_caches(&self) {
        self.election_cache.lock().clear();
        for cache in &self.point_cache {
            cache.lock().clear();
        }
    }

    /// Returns the point stored for `height` under `prefix`, reading through the prefix's LRU cache.
    /// Returns `Ok(None)` when no point is stored (`DB.GetPointByHeight`).
    pub fn get_point_by_height(
        &self,
        prefix: u8,
        height: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError> {
        let cache = self.point_cache_for(prefix)?;
        {
            let mut guard = cache.lock();
            if let Some(cached) = guard.get(&height) {
                return Ok(Some(Arc::clone(cached)));
            }
        }

        let key = create_point_key(prefix, height);
        let Some(value) = self.storage.get(&key)? else {
            return Ok(None);
        };

        let data = Point::unmarshal(&value).map_err(|err| ConsensusError::UnmarshalPoint {
            prefix,
            height,
            source: Box::new(err),
        })?;
        let arc = Arc::new(data);
        {
            let mut guard = cache.lock();
            guard.put(height, Arc::clone(&arc));
        }
        Ok(Some(arc))
    }

    /// Reports whether a point is stored for `height` under `prefix`, without decoding it.
    pub fn has_point(&self, prefix: u8, height: u64) -> Result<bool, ConsensusError> {
        if self.point_cache_for(prefix)?.lock().get(&height).is_some() {
            return Ok(true);
        }
        Ok(self
            .storage
            .get(&create_point_key(prefix, height))?
            .is_some())
    }

    /// Removes the point of `height` from both database and cache (`DB.DeletePointByHeight`).
    pub fn delete_point_by_height(&self, prefix: u8, height: u64) -> Result<(), ConsensusError> {
        let cache = self.point_cache_for(prefix)?;
        self.storage.delete(&create_point_key(prefix, height))?;
        {
            let mut guard = cache.lock();
            guard.pop(&height);
        }
        Ok(())
    }

    /// Persists `point` at `height` under `prefix` and updates the cache after DB write succeeds
    /// (`DB.StorePointByHeight`).
    pub fn store_point_by_height(
        &self,
        prefix: u8,
        height: u64,
        point: &Point,
    ) -> Result<(), ConsensusError> {
        let cache = self.point_cache_for(prefix)?;
        let bytes = point.marshal();
        self.storage
            .put(&create_point_key(prefix, height), &bytes)?;

        // Saved to DB ok — update cache with an isolated snapshot.
        let arc = Arc::new(point.clone());
        {
            let mut guard = cache.lock();
            guard.put(height, arc);
        }
        Ok(())
    }

    /// Returns the election result stored for proof momentum `hash`, reading through the election
    /// LRU cache. Returns `Ok(None)` when absent (`DB.GetElectionResultByHash`).
    pub fn get_election_result_by_hash(
        &self,
        hash: Hash,
    ) -> Result<Option<Arc<ElectionData>>, ConsensusError> {
        {
            let mut guard = self.election_cache.lock();
            if let Some(cached) = guard.get(&hash) {
                return Ok(Some(Arc::clone(cached)));
            }
        }

        let key = create_election_result_key(hash);
        let Some(value) = self.storage.get(&key)? else {
            return Ok(None);
        };

        let data = ElectionData::unmarshal(&value).map_err(|err| {
            ConsensusError::UnmarshalElectionData {
                hash,
                source: Box::new(err),
            }
        })?;
        let arc = Arc::new(data);
        {
            let mut guard = self.election_cache.lock();
            guard.put(hash, Arc::clone(&arc));
        }
        Ok(Some(arc))
    }

    /// Persists `data` under `hash` and updates the cache after DB write succeeds
    /// (`DB.StoreElectionResultByHash`).
    pub fn store_election_result_by_hash(
        &self,
        hash: Hash,
        data: &ElectionData,
    ) -> Result<(), ConsensusError> {
        let bytes = data.marshal();
        self.storage
            .put(&create_election_result_key(hash), &bytes)?;

        let arc = Arc::new(data.clone());
        {
            let mut guard = self.election_cache.lock();
            guard.put(hash, arc);
        }
        Ok(())
    }

    /// Removes the cached election result for `hash` from both database and LRU cache.
    pub fn delete_election_result_by_hash(&self, hash: Hash) -> Result<(), ConsensusError> {
        self.storage.delete(&create_election_result_key(hash))?;
        {
            let mut guard = self.election_cache.lock();
            guard.pop(&hash);
        }
        Ok(())
    }
}

/// Convenience constructor wrapping a standalone [`StateBackend`] (`storage.NewConsensusDB`).
#[must_use]
pub fn new_consensus_db(
    backend: Arc<dyn StateBackend>,
    election_cache_size: usize,
    point_cache_size: usize,
) -> Arc<ConsensusDb> {
    Arc::new(ConsensusDb::from_backend(
        backend,
        election_cache_size,
        point_cache_size,
    ))
}

/// Convenience constructor sharing `chain`'s unified `VersionedStore` (`TableId::Consensus`).
#[must_use]
pub fn new_consensus_db_from_chain(
    chain: Arc<Chain>,
    election_cache_size: usize,
    point_cache_size: usize,
) -> Arc<ConsensusDb> {
    Arc::new(ConsensusDb::from_chain(
        chain,
        election_cache_size,
        point_cache_size,
    ))
}

/// Convenience constructor for an isolated in-memory [`ConsensusDb`] (unit/integration tests).
#[must_use]
pub fn new_in_memory_consensus_db(
    election_cache_size: usize,
    point_cache_size: usize,
) -> Arc<ConsensusDb> {
    Arc::new(ConsensusDb::in_memory(
        election_cache_size,
        point_cache_size,
    ))
}

#[cfg(test)]
mod tests {
    use zenon_common::encoding::hex::decode_hex;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::math::I512;
    use zenon_common::types::{Address, PillarDelegation};
    use zenon_store::StoreConfig;

    use super::*;
    use crate::storage::ProducerDetail;

    #[test]
    fn key_layouts_match_go_specification() {
        let h = Hash::new(b"proof-hash");
        let e_key = create_election_result_key(h);
        assert_eq!(e_key.len(), 33);
        assert_eq!(e_key[0], PREFIX_ELECTION_RESULT);
        assert_eq!(&e_key[1..], h.bytes());

        let p_key = create_point_key(PREFIX_PERIOD_POINT, 0x0102_0304_0506_0708);
        assert_eq!(p_key, [0, 1, 2, 3, 4, 5, 6, 7, 8]);

        let ep_key = create_point_key(PREFIX_EPOCH_POINT, 42);
        assert_eq!(ep_key, [1, 0, 0, 0, 0, 0, 0, 0, 42]);
    }

    #[test]
    fn point_and_election_db_roundtrip_cache_and_delete() {
        let mem: Arc<dyn StateBackend> = Arc::new(MemEngine::new());
        let db = ConsensusDb::from_backend(Arc::clone(&mem), 4, 4);

        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());

        let h0 = Hash::new(b"h0");
        let h1 = Hash::new(b"h1");
        let mut pt = Point::new_empty(h0);
        pt.end_hash = h1;
        pt.total_weight = I512::from_u64(500);
        pt.pillars.insert(
            "p1".to_string(),
            ProducerDetail::new(3, 2, I512::from_u64(500)),
        );

        db.store_point_by_height(PREFIX_PERIOD_POINT, 7, &pt)
            .unwrap();

        // Hit from cache
        let got_cached = db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .unwrap();
        assert_eq!(*got_cached, pt);

        // Fresh ConsensusDb wrapper over same underlying backend -> read from backend & decode
        let db2 = ConsensusDb::from_backend(Arc::clone(&mem), 4, 4);
        let got_disk = db2
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .unwrap();
        assert_eq!(*got_disk, pt);

        // Delete removes from both DB and cache
        db.delete_point_by_height(PREFIX_PERIOD_POINT, 7).unwrap();
        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());
        // Fresh wrapper over underlying backend confirms deletion persisted
        let db3 = ConsensusDb::from_backend(Arc::clone(&mem), 4, 4);
        assert!(db3
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());

        // Election result roundtrip + delete
        let ed = ElectionData::new(
            vec![Address::ZERO],
            vec![PillarDelegation::new(
                "p1",
                Address::ZERO,
                I512::from_u64(1000),
            )],
        );
        assert!(db.get_election_result_by_hash(h1).unwrap().is_none());
        db.store_election_result_by_hash(h1, &ed).unwrap();
        assert_eq!(*db.get_election_result_by_hash(h1).unwrap().unwrap(), ed);
        assert_eq!(*db2.get_election_result_by_hash(h1).unwrap().unwrap(), ed);
        db.delete_election_result_by_hash(h1).unwrap();
        assert!(db.get_election_result_by_hash(h1).unwrap().is_none());

        // Invalid prefix returns error instead of panicking
        assert!(matches!(
            db.get_point_by_height(99, 0),
            Err(ConsensusError::InvalidPointPrefix(99))
        ));
    }

    #[test]
    fn corrupt_db_bytes_surface_unmarshal_errors() {
        let mem: Arc<dyn StateBackend> = Arc::new(MemEngine::new());
        let db = ConsensusDb::from_backend(Arc::clone(&mem), 4, 4);

        // Write invalid 3-byte EndHash protobuf for point height 1
        let bad_point_proto = decode_hex("1203010203").unwrap();
        let mut wb = WriteBatch::new();
        wb.put(
            TableId::Consensus,
            create_point_key(PREFIX_PERIOD_POINT, 1).to_vec(),
            bad_point_proto,
        );
        mem.commit_batch(wb).unwrap();

        let err = db.get_point_by_height(PREFIX_PERIOD_POINT, 1).unwrap_err();
        assert!(err
            .to_string()
            .contains("error Unmarshal Point prefix 0 height 1"));

        // Write invalid address length in ElectionData protobuf
        let h = Hash::new(b"bad-ed");
        let bad_ed_proto = decode_hex("0a03010203").unwrap();
        let mut wb2 = WriteBatch::new();
        wb2.put(
            TableId::Consensus,
            create_election_result_key(h).to_vec(),
            bad_ed_proto,
        );
        mem.commit_batch(wb2).unwrap();

        let err = db.get_election_result_by_hash(h).unwrap_err();
        assert!(err
            .to_string()
            .contains("error Unmarshal ElectionData hash"));
    }

    #[test]
    fn redb_backed_persistence_and_lru_eviction() {
        let dir = ScratchDir::new("zenon_consensus_redb_lru").unwrap();
        {
            let cdb = ConsensusDb::open_redb(dir.path(), 4 * 1024 * 1024, 2, 2).unwrap();
            for h in 0u64..5 {
                let mut pt = Point::new_empty(Hash::new(&h.to_be_bytes()));
                pt.end_hash = Hash::new(&(h + 1).to_be_bytes());
                pt.total_weight = I512::from_u64(h * 100);
                cdb.store_point_by_height(PREFIX_PERIOD_POINT, h, &pt)
                    .unwrap();
            }

            // All 5 points (including those evicted from the 2-entry LRU) reload cleanly from redb.
            for h in 0u64..5 {
                let loaded = cdb
                    .get_point_by_height(PREFIX_PERIOD_POINT, h)
                    .unwrap()
                    .unwrap();
                assert_eq!(loaded.total_weight, I512::from_u64(h * 100));
                assert_eq!(loaded.end_hash, Hash::new(&(h + 1).to_be_bytes()));
            }
        }

        // Reopen from disk and confirm durability across close/reopen.
        let reopened = ConsensusDb::open_redb(dir.path(), 4 * 1024 * 1024, 2, 2).unwrap();
        for h in 0u64..5 {
            let loaded = reopened
                .get_point_by_height(PREFIX_PERIOD_POINT, h)
                .unwrap()
                .unwrap();
            assert_eq!(loaded.total_weight, I512::from_u64(h * 100));
            assert_eq!(loaded.end_hash, Hash::new(&(h + 1).to_be_bytes()));
        }
    }

    #[test]
    fn shared_chain_versioned_store_table_and_closed_propagation() {
        let dir = ScratchDir::new("zenon_consensus_shared_chain").unwrap();
        let chain = Chain::open_redb(dir.path(), StoreConfig::default(), None).unwrap();
        let cdb = ConsensusDb::from_chain_default(Arc::clone(&chain));

        let h0 = Hash::new(b"chain-h0");
        let h1 = Hash::new(b"chain-h1");
        let mut pt = Point::new_empty(h0);
        pt.end_hash = h1;
        pt.total_weight = I512::from_u64(1234);

        cdb.store_point_by_height(PREFIX_EPOCH_POINT, 3, &pt)
            .unwrap();

        // Visible immediately via Chain's staged PinnedStagedView TableId::Consensus!
        let sv = chain.momentum_pool().staged_view();
        let raw = sv
            .get(TableId::Consensus, &create_point_key(PREFIX_EPOCH_POINT, 3))
            .unwrap()
            .expect("consensus point visible in Chain's TableId::Consensus");
        assert_eq!(Point::unmarshal(&raw).unwrap(), pt);

        // Clear cache and verify cold reload through Chain's PinnedStagedView.
        cdb.clear_caches();
        assert_eq!(
            *cdb.get_point_by_height(PREFIX_EPOCH_POINT, 3)
                .unwrap()
                .unwrap(),
            pt
        );

        // Stopping Chain propagates StoreError::Closed cleanly to ConsensusDb.
        chain.stop().unwrap();
        cdb.clear_caches();
        let err = cdb.get_point_by_height(PREFIX_EPOCH_POINT, 3).unwrap_err();
        assert!(err.is_closed(), "expected closed error, got {err}");
    }

    #[test]
    fn shared_versioned_store_mode_roundtrips_and_persists() {
        let dir = ScratchDir::new("zenon_consensus_shared_vstore").unwrap();
        let store = Arc::new(Mutex::with_rank(
            VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap(),
            lock_rank::L5,
        ));
        let cdb = ConsensusDb::from_store(Arc::clone(&store), 4, 4);

        let h = Hash::new(b"vs-proof");
        let ed = ElectionData::new(
            vec![Address([0x11; 20])],
            vec![PillarDelegation::new(
                "p-vs",
                Address([0x11; 20]),
                I512::from_u64(777),
            )],
        );
        cdb.store_election_result_by_hash(h, &ed).unwrap();
        cdb.clear_caches();
        assert_eq!(*cdb.get_election_result_by_hash(h).unwrap().unwrap(), ed);
        store.lock().stop().unwrap();
    }

    #[test]
    #[should_panic(expected = "election_cache_size must be positive")]
    fn zero_election_cache_panics() {
        let _ = ConsensusDb::in_memory(0, 4);
    }

    #[test]
    #[should_panic(expected = "point_cache_size must be positive")]
    fn zero_point_cache_panics() {
        let _ = ConsensusDb::in_memory(4, 0);
    }
}
