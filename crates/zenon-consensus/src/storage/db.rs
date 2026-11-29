//! Consensus database (`consensus/storage/db.go`).
//!
//! Flat, non-versioned KV store wrapping [`zenon_common::db::Db`] with per-namespace LRU caches
//! (one per point prefix plus one for election results). Each cache lock is held strictly for
//! in-memory get/put/pop and NEVER across DB I/O (`OWNERSHIP.tsv`).

use std::num::NonZeroUsize;
use std::sync::Arc;

use lru::LruCache;
use parking_lot::Mutex;
use zenon_common::db::{Db, DbError};
use zenon_common::types::{Hash, HASH_SIZE};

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

/// Returns the database key of an election result anchored at `hash`:
/// `[PREFIX_ELECTION_RESULT] || hash[32]` (`storage.CreateElectionResultKey`).
pub fn create_election_result_key(hash: Hash) -> [u8; 1 + HASH_SIZE] {
    let mut key = [0u8; 1 + HASH_SIZE];
    key[0] = PREFIX_ELECTION_RESULT;
    key[1..1 + HASH_SIZE].copy_from_slice(hash.bytes());
    key
}

/// Returns the database key of a point at `height`:
/// `[prefix] || be_u64(height)` (`storage.CreatePointKey`).
pub fn create_point_key(prefix: u8, height: u64) -> [u8; 1 + 8] {
    let mut key = [0u8; 1 + 8];
    key[0] = prefix;
    key[1..9].copy_from_slice(&height.to_be_bytes());
    key
}

/// Consensus key-value store with independent thread-safe LRU caches (`storage.DB`).
pub struct ConsensusDb {
    db: Arc<dyn Db>,
    election_cache: Mutex<LruCache<Hash, Arc<ElectionData>>>,
    point_cache: [Mutex<LruCache<u64, Arc<Point>>>; NUM_POINT_TYPES],
}

impl ConsensusDb {
    /// Wraps `db` with fresh LRU caches (`storage.NewConsensusDB`).
    ///
    /// # Panics
    /// Panics if `election_cache_size == 0` or `point_cache_size == 0`, matching Go's
    /// `lru.New` + `panic(err)` contract.
    pub fn new(db: Arc<dyn Db>, election_cache_size: usize, point_cache_size: usize) -> Self {
        let election_cap =
            NonZeroUsize::new(election_cache_size).expect("election_cache_size must be positive");
        let point_cap =
            NonZeroUsize::new(point_cache_size).expect("point_cache_size must be positive");

        Self {
            db,
            election_cache: Mutex::new(LruCache::new(election_cap)),
            point_cache: [
                Mutex::new(LruCache::new(point_cap)),
                Mutex::new(LruCache::new(point_cap)),
            ],
        }
    }

    fn point_cache_for(
        &self,
        prefix: u8,
    ) -> Result<&Mutex<LruCache<u64, Arc<Point>>>, ConsensusError> {
        self.point_cache
            .get(prefix as usize)
            .ok_or(ConsensusError::InvalidPointPrefix(prefix))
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
        let value = match self.db.get(&key) {
            Ok(v) => v,
            Err(DbError::NotFound) => return Ok(None),
            Err(err) => return Err(ConsensusError::Db(err)),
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

    /// Removes the point of `height` from both cache and database (`DB.DeletePointByHeight`).
    pub fn delete_point_by_height(&self, prefix: u8, height: u64) -> Result<(), ConsensusError> {
        let cache = self.point_cache_for(prefix)?;
        {
            let mut guard = cache.lock();
            guard.pop(&height);
        }
        self.db.delete(&create_point_key(prefix, height))?;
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
        self.db.put(&create_point_key(prefix, height), &bytes)?;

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
        let value = match self.db.get(&key) {
            Ok(v) => v,
            Err(DbError::NotFound) => return Ok(None),
            Err(err) => return Err(ConsensusError::Db(err)),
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
        self.db.put(&create_election_result_key(hash), &bytes)?;

        let arc = Arc::new(data.clone());
        {
            let mut guard = self.election_cache.lock();
            guard.put(hash, arc);
        }
        Ok(())
    }
}

/// Convenience constructor mirroring Go `storage.NewConsensusDB`.
pub fn new_consensus_db(
    db: Arc<dyn Db>,
    election_cache_size: usize,
    point_cache_size: usize,
) -> Arc<ConsensusDb> {
    Arc::new(ConsensusDb::new(db, election_cache_size, point_cache_size))
}

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;
    use zenon_common::db::new_mem_db;
    use zenon_common::types::{Address, PillarDelegation};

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
        let mem = new_mem_db();
        let db = ConsensusDb::new(mem.clone(), 4, 4);

        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());

        let h0 = Hash::new(b"h0");
        let h1 = Hash::new(b"h1");
        let mut pt = Point::new_empty(h0);
        pt.end_hash = h1;
        pt.total_weight = BigInt::from(500);
        pt.pillars.insert(
            "p1".to_string(),
            ProducerDetail::new(3, 2, BigInt::from(500)),
        );

        db.store_point_by_height(PREFIX_PERIOD_POINT, 7, &pt)
            .unwrap();

        // Hit from cache
        let got_cached = db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .unwrap();
        assert_eq!(*got_cached, pt);

        // Fresh ConsensusDb wrapper over same underlying DB -> read from DB & decode
        let db2 = ConsensusDb::new(mem.clone(), 4, 4);
        let got_disk = db2
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .unwrap();
        assert_eq!(*got_disk, pt);

        // Delete removes from both cache and DB
        db.delete_point_by_height(PREFIX_PERIOD_POINT, 7).unwrap();
        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());
        // Fresh wrapper over underlying DB confirms deletion persisted on disk/MemDb
        let db3 = ConsensusDb::new(mem.clone(), 4, 4);
        assert!(db3
            .get_point_by_height(PREFIX_PERIOD_POINT, 7)
            .unwrap()
            .is_none());

        // Election result roundtrip
        let ed = ElectionData::new(
            vec![Address::ZERO],
            vec![PillarDelegation::new(
                "p1",
                Address::ZERO,
                BigInt::from(1000),
            )],
        );
        assert!(db.get_election_result_by_hash(h1).unwrap().is_none());
        db.store_election_result_by_hash(h1, &ed).unwrap();
        assert_eq!(*db.get_election_result_by_hash(h1).unwrap().unwrap(), ed);
        assert_eq!(*db2.get_election_result_by_hash(h1).unwrap().unwrap(), ed);

        // Invalid prefix returns error instead of panicking
        assert!(matches!(
            db.get_point_by_height(99, 0),
            Err(ConsensusError::InvalidPointPrefix(99))
        ));
    }

    #[test]
    fn corrupt_db_bytes_surface_unmarshal_errors() {
        let mem = new_mem_db();
        let db = ConsensusDb::new(mem.clone(), 4, 4);

        // Write invalid 3-byte EndHash protobuf for point height 1
        let bad_point_proto = hex::decode("1203010203").unwrap();
        mem.put(&create_point_key(PREFIX_PERIOD_POINT, 1), &bad_point_proto)
            .unwrap();
        let err = db.get_point_by_height(PREFIX_PERIOD_POINT, 1).unwrap_err();
        assert!(err
            .to_string()
            .contains("error Unmarshal Point prefix 0 height 1"));

        // Write invalid address length in ElectionData protobuf
        let h = Hash::new(b"bad-ed");
        let bad_ed_proto = hex::decode("0a03010203").unwrap();
        mem.put(&create_election_result_key(h), &bad_ed_proto)
            .unwrap();
        let err = db.get_election_result_by_hash(h).unwrap_err();
        assert!(err
            .to_string()
            .contains("error Unmarshal ElectionData hash"));
    }

    #[test]
    fn fjall_backed_persistence_and_lru_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let (raw_db, _fjall) = zenon_common::db::new_leveldb(dir.path()).unwrap();
        let cdb = ConsensusDb::new(raw_db, 2, 2);

        for h in 0u64..5 {
            let mut pt = Point::new_empty(Hash::new(&h.to_be_bytes()));
            pt.end_hash = Hash::new(&(h + 1).to_be_bytes());
            pt.total_weight = BigInt::from(h * 100);
            cdb.store_point_by_height(PREFIX_PERIOD_POINT, h, &pt)
                .unwrap();
        }

        // All 5 points (including those evicted from the 2-entry LRU) reload cleanly from fjall.
        for h in 0u64..5 {
            let loaded = cdb
                .get_point_by_height(PREFIX_PERIOD_POINT, h)
                .unwrap()
                .unwrap();
            assert_eq!(loaded.total_weight, BigInt::from(h * 100));
            assert_eq!(loaded.end_hash, Hash::new(&(h + 1).to_be_bytes()));
        }
    }
}
