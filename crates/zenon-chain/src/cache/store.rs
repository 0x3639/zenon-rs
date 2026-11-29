//! `CacheStore` implementation (`chain/cache/store.go`).

use std::sync::Arc;

use num_bigint::BigInt;
use zenon_common::bytes::bytes_to_uint64;
#[cfg(test)]
use zenon_common::db::DbError;
use zenon_common::db::{new_mem_db, Db, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::types::{Address, HashHeight, ImplementedSpork};
use zenon_nom::DetailedMomentum;

use crate::error::{clone_db_error, ChainError};
use crate::store::Cache;

use super::extractor::CacheExtractor;
use super::storage::{read_frontier_identifier, CacheManager};

/// Per-momentum derived-state cache view (`cache.cacheStore`).
pub struct CacheStore {
    pub(crate) identifier: HashHeight,
    pub(crate) changes: Arc<dyn Db>,
    pub(crate) db: Arc<dyn Db>,
}

impl CacheStore {
    /// Returns a [`CacheStore`] anchored at `identifier` over `manager`'s database, or `None`
    /// when `identifier` is above the cache frontier or `manager` is stopped
    /// (`cache.NewCacheStore`).
    pub fn open(identifier: HashHeight, manager: &dyn CacheManager) -> Option<Self> {
        let store_db = manager.db()?;
        let frontier = match read_frontier_identifier(&*store_db) {
            Ok(f) => f,
            Err(e) if e.is_stopped() => return None,
            Err(e) => deal_with_err(Err::<HashHeight, _>(e)),
        };
        if identifier.height > frontier.height {
            return None;
        }
        Some(Self {
            identifier,
            changes: new_mem_db(),
            db: store_db,
        })
    }

    pub(crate) fn find_value(&self, prefix: &[u8]) -> Result<Vec<u8>, ChainError> {
        let mut iterator = self.db.new_iterator(prefix);
        let res = if !iterator.last() {
            if let Some(err) = iterator.error() {
                Err(ChainError::Db(clone_db_error(err)))
            } else {
                Ok(Vec::new())
            }
        } else {
            loop {
                if let Some(key) = iterator.key() {
                    match get_key_height(key, prefix.len()) {
                        Ok(height) if height <= self.identifier.height => {
                            break Ok(iterator.value().unwrap_or(&[]).to_vec());
                        }
                        Ok(_) => {}
                        Err(err) => break Err(err),
                    }
                }
                if !iterator.prev() {
                    if let Some(err) = iterator.error() {
                        break Err(ChainError::Db(clone_db_error(err)));
                    }
                    break Ok(Vec::new());
                }
            }
        };
        iterator.release();
        res
    }

    pub(crate) fn find_expired_keys(
        &self,
        prefix: &[u8],
        valid_height: u64,
    ) -> Result<Vec<Vec<u8>>, ChainError> {
        let mut iterator = self.db.new_iterator(prefix);
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let res = loop {
            if !iterator.next() {
                if let Some(err) = iterator.error() {
                    break Err(ChainError::Db(clone_db_error(err)));
                }
                break Ok(());
            }
            let Some(key) = iterator.key() else {
                continue;
            };
            let height = match get_key_height(key, prefix.len()) {
                Ok(h) => h,
                Err(err) => break Err(err),
            };
            if height > valid_height {
                break Ok(());
            }
            keys.push(key.to_vec());
        };
        iterator.release();
        res?;

        // Keep the latest key <= valid_height (the active state at valid_height).
        if !keys.is_empty() {
            keys.pop();
        }
        Ok(keys)
    }
}

/// Convenience constructor returning `Option<Arc<dyn store::Cache>>` (`cache.NewCacheStore`).
pub fn new_cache_store(
    identifier: HashHeight,
    manager: &dyn CacheManager,
) -> Option<Arc<dyn Cache>> {
    CacheStore::open(identifier, manager).map(|cs| Arc::new(cs) as Arc<dyn Cache>)
}

#[inline]
fn get_key_height(key: &[u8], prefix_len: usize) -> Result<u64, ChainError> {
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

impl Cache for CacheStore {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }

    fn get_stake_beneficial_amount(&self, address: Address) -> Result<BigInt, ChainError> {
        self.get_stake_beneficial_amount_impl(address)
    }

    fn get_chain_plasma(&self, address: Address) -> Result<BigInt, ChainError> {
        self.get_chain_plasma_impl(address)
    }

    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        self.is_spork_active_impl(implemented)
    }

    fn apply_momentum(
        &self,
        detailed: &DetailedMomentum,
        changes: &Patch,
    ) -> Result<(), ChainError> {
        if detailed.account_blocks.is_empty() {
            return Ok(());
        }
        let mut extractor = CacheExtractor::new(self, detailed.momentum.height);
        changes.replay(&mut extractor);
        self.changes.apply(&extractor.patch)?;
        self.prune_account_cache(&detailed.account_blocks)
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(self.changes.changes()?)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    use zenon_common::db::{debug_db, debug_patch, StorageIterator};
    use zenon_common::errors::expect_string;
    use zenon_common::types::Hash;

    use crate::cache::storage::{CacheDbManager, CacheStorageError};

    use super::*;

    fn mock_patch() -> Patch {
        let mut patch = Patch::new();
        let fused_plasma_key = hex::decode("0301b3b6e5adcb4c1ff61be98c6318c6318c6318c60402aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        patch.put(&fused_plasma_key, &[1]);
        let spork_key = hex::decode("0301b3b6e5adcb4d00bc76318c6318c6318c6318c60401aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        patch.put(&spork_key, &[1]);
        let chain_plasma_key = hex::decode("03aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa05").unwrap();
        patch.put(&chain_plasma_key, &[1]);
        patch
    }

    fn mock_identifier(height: u64) -> HashHeight {
        HashHeight::new(Hash::new(height.to_string().as_bytes()), height)
    }

    #[test]
    fn extractor_exact_go_hex_parity_and_delete_empty_value() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();

        let mut identifier = HashHeight::ZERO;
        let cs = new_cache_store(identifier, &*m).unwrap();

        let changes = mock_patch();
        let mut extractor = CacheExtractor::new(&*cs, 1);
        changes.replay(&mut extractor);
        expect_string(
            &debug_patch(&extractor.patch),
            "
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
",
        );

        identifier = mock_identifier(1);
        m.add(identifier, extractor.patch).unwrap();
        expect_string(
            &debug_db(&*m.db().unwrap()),
            "
00 - 0a220a2067b176705b46206614219f47a05aee7ae6a3edbe850bbbe214c536b989aea4d21001
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
",
        );

        let cs = new_cache_store(identifier, &*m).unwrap();
        let changes = mock_patch();
        let mut extractor = CacheExtractor::new(&*cs, 2);
        changes.replay(&mut extractor);
        // Chain plasma did not change (still 1), so only fused & spork are emitted!
        expect_string(
            &debug_patch(&extractor.patch),
            "
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
",
        );

        identifier = mock_identifier(2);
        m.add(identifier, extractor.patch).unwrap();
        expect_string(
            &debug_db(&*m.db().unwrap()),
            "
00 - 0a220a20b1b1bd1ed240b1496c81ccf19ceccf2af6fd24fac10ae42023628abbe26873101002
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
0301aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000001 - 01
0400aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000002 - 01
",
        );

        // Verify Delete emits a present empty value (clears at height 3, preserves height 1/2).
        let cs = new_cache_store(identifier, &*m).unwrap();
        let mut del_patch = Patch::new();
        let fused_key = hex::decode("0301b3b6e5adcb4c1ff61be98c6318c6318c6318c60402aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        del_patch.delete(&fused_key);
        let mut extractor = CacheExtractor::new(&*cs, 3);
        del_patch.replay(&mut extractor);
        expect_string(
            &debug_patch(&extractor.patch),
            "0300aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000000003 - ",
        );
        let id3 = mock_identifier(3);
        m.add(id3, extractor.patch).unwrap();

        let beneficiary = Address([0xaa; 20]);
        assert_eq!(
            new_cache_store(id3, &*m)
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            BigInt::ZERO
        );
        assert_eq!(
            new_cache_store(identifier, &*m)
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            BigInt::from(1u64)
        );

        m.stop().unwrap();
    }

    struct StopsAfterAcquire {
        inner: Arc<dyn CacheManager>,
    }

    impl CacheManager for StopsAfterAcquire {
        fn db(&self) -> Option<Arc<dyn Db>> {
            let handle = self.inner.db();
            let _ = self.inner.stop();
            handle
        }
        fn add(&self, id: HashHeight, p: Patch) -> Result<(), CacheStorageError> {
            self.inner.add(id, p)
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            self.inner.pop()
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            self.inner.compact()
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            self.inner.stop()
        }
    }

    #[test]
    fn new_cache_store_stopped_after_acquisition_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let inner = CacheDbManager::open(dir.path()).unwrap();
        let mgr = StopsAfterAcquire { inner };
        assert!(new_cache_store(HashHeight::ZERO, &mgr).is_none());
    }

    struct ErrDb(String);
    impl Db for ErrDb {
        fn get(&self, _key: &[u8]) -> Result<Vec<u8>, DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn has(&self, _key: &[u8]) -> Result<bool, DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn put(&self, _key: &[u8], _value: &[u8]) -> Result<(), DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn delete(&self, _key: &[u8]) -> Result<(), DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn new_iterator(&self, _prefix: &[u8]) -> Box<dyn StorageIterator> {
            Box::new(MockIterator {
                last_result: false,
                err: Some(DbError::Other(self.0.clone())),
            })
        }
        fn subset(&self, _prefix: &[u8]) -> Arc<dyn Db> {
            Arc::new(ErrDb(self.0.clone()))
        }
        fn apply(&self, _patch: &Patch) -> Result<(), DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn changes(&self) -> Result<Patch, DbError> {
            Err(DbError::Other(self.0.clone()))
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            Arc::new(ErrDb(self.0.clone()))
        }
    }

    struct FailingReadManager(String);
    impl CacheManager for FailingReadManager {
        fn db(&self) -> Option<Arc<dyn Db>> {
            Some(Arc::new(ErrDb(self.0.clone())))
        }
        fn add(&self, _id: HashHeight, _p: Patch) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
    }

    #[test]
    fn new_cache_store_other_read_error_still_panics() {
        let mgr = FailingReadManager("disk read failed".into());
        assert!(catch_unwind(AssertUnwindSafe(|| {
            new_cache_store(HashHeight::ZERO, &mgr)
        }))
        .is_err());
    }

    struct MockIterator {
        last_result: bool,
        err: Option<DbError>,
    }

    impl StorageIterator for MockIterator {
        fn next(&mut self) -> bool {
            false
        }
        fn prev(&mut self) -> bool {
            false
        }
        fn last(&mut self) -> bool {
            self.last_result
        }
        fn key(&self) -> Option<&[u8]> {
            None
        }
        fn value(&self) -> Option<&[u8]> {
            None
        }
        fn error(&self) -> Option<&DbError> {
            self.err.as_ref()
        }
        fn release(&mut self) {}
    }

    struct MockIterDb {
        last_result: bool,
        err_msg: Option<String>,
    }

    impl Db for MockIterDb {
        fn get(&self, _: &[u8]) -> Result<Vec<u8>, DbError> {
            Err(DbError::NotFound)
        }
        fn has(&self, _: &[u8]) -> Result<bool, DbError> {
            Ok(false)
        }
        fn put(&self, _: &[u8], _: &[u8]) -> Result<(), DbError> {
            Ok(())
        }
        fn delete(&self, _: &[u8]) -> Result<(), DbError> {
            Ok(())
        }
        fn new_iterator(&self, _: &[u8]) -> Box<dyn StorageIterator> {
            Box::new(MockIterator {
                last_result: self.last_result,
                err: self.err_msg.clone().map(DbError::Other),
            })
        }
        fn subset(&self, _: &[u8]) -> Arc<dyn Db> {
            Arc::new(MockIterDb {
                last_result: self.last_result,
                err_msg: self.err_msg.clone(),
            })
        }
        fn apply(&self, _: &Patch) -> Result<(), DbError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, DbError> {
            Ok(Patch::new())
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            Arc::new(MockIterDb {
                last_result: self.last_result,
                err_msg: self.err_msg.clone(),
            })
        }
    }

    #[test]
    fn find_value_last_error_and_empty() {
        let cs_err = CacheStore {
            identifier: HashHeight::ZERO,
            changes: new_mem_db(),
            db: Arc::new(MockIterDb {
                last_result: false,
                err_msg: Some("sentinel: iterator seek error".into()),
            }),
        };
        let err = cs_err.find_value(&[0x03]).unwrap_err();
        assert!(err.to_string().contains("sentinel: iterator seek error"));

        let cs_empty = CacheStore {
            identifier: HashHeight::ZERO,
            changes: new_mem_db(),
            db: Arc::new(MockIterDb {
                last_result: false,
                err_msg: None,
            }),
        };
        let val = cs_empty.find_value(&[0x03]).unwrap();
        assert!(val.is_empty());
    }

    #[test]
    fn closed_db_iterator_preserves_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (wrapper, raw) = zenon_common::db::new_leveldb(dir.path()).unwrap();
        raw.close().unwrap();

        let cs = CacheStore {
            identifier: HashHeight::ZERO,
            changes: new_mem_db(),
            db: wrapper,
        };
        let err = cs.find_value(&[0x03]).unwrap_err();
        assert!(err.is_closed(), "expected is_closed(), got {err}");
        let err2 = cs.find_expired_keys(&[0x03], 10).unwrap_err();
        assert!(err2.is_closed(), "expected is_closed(), got {err2}");
    }

    #[test]
    fn corrupt_short_cache_key_and_short_extractor_key_do_not_panic() {
        let mem = new_mem_db();
        // Prefix is 3 bytes (`[0x03, 0x00, 0xaa]`), key is only 5 bytes (< 3 + 8).
        mem.put(&[0x03, 0x00, 0xaa, 0x01, 0x02], &[1]).unwrap();
        let cs = CacheStore {
            identifier: HashHeight::new(Hash::ZERO, 10),
            changes: new_mem_db(),
            db: mem,
        };
        let err = cs.find_value(&[0x03, 0x00, 0xaa]).unwrap_err();
        assert!(err.to_string().contains("corrupt cache key"), "got {err}");
        let err2 = cs.find_expired_keys(&[0x03, 0x00, 0xaa], 10).unwrap_err();
        assert!(err2.to_string().contains("corrupt cache key"), "got {err2}");

        // Extractor ignores corrupt `0x03`-prefixed patch keys shorter than 21 bytes.
        let mut short_patch = Patch::new();
        short_patch.put(&[0x03, 0x01, 0x02], &[9]);
        short_patch.delete(&[0x03, 0x01]);
        let mut extractor = CacheExtractor::new(&cs, 5);
        short_patch.replay(&mut extractor);
        assert!(extractor.patch.is_empty());
    }
}
