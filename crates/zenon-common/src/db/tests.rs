//! Comprehensive unit test suite ported from Go `common/db/*_test.go`:
//! - `enable_delete_test.go`
//! - `memdb_test.go`
//! - `metadata_test.go`
//! - `patch_test.go` & `patch_fuzz_test.go`
//! - `store_test.go`
//! - `versioned_db_clone_test.go`
//! - `versioned_db_test.go`

use std::collections::HashSet;
use std::sync::{Arc, Barrier};
use std::thread;

use zenon_testkit::WyRand;

use crate::bytes::{join_bytes, uint64_to_bytes};
use crate::encoding::hex::{decode_hex, encode_hex};
use crate::errors::{expect_bytes, expect_string};
use crate::fs_lock::ScratchDir;
use crate::types::{Hash, HashHeight};

use super::enable_delete::enable_delete;
use super::interfaces::{Commit, Db, DbError, PatchReplayer, StorageIterator, Transaction};
use super::keys::{FRONTIER_IDENTIFIER_KEY, PATCH_BYTE, ROLLBACK_BYTE};
use super::leveldb::{
    new_leveldb, new_leveldb_wrapper, new_leveldb_wrapper_with_full_delete, FjallDb, WriteBatch,
};
use super::memdb::{new_mem_db, new_mem_db_internal};
use super::merged::MergedDb;
use super::metadata::MetadataStore;
use super::patch::{
    apply_patch, debug_db, debug_patch, dump_db, patch_hash, remove_keys, rollback_patch, Patch,
};
use super::skip_deleted::SkipDeletedDb;
use super::store::{frontier_write_keys, get_frontier_identifier, set_frontier};
use super::versioned_db::{
    new_leveldb_manager, new_mem_db_manager, Cloneable, LdbManager, Manager, L2_CACHE_MAX_BYTES,
    MAXIMUM_CACHE_HEIGHT_DIFFERENCE,
};

// ============================================================================
// Test helpers (mirroring Go `versioned_db_test.go` fixtures)
// ============================================================================

struct MockCommit {
    hash: Hash,
    prev_hash: Hash,
    height: u64,
    changes_hash: Hash,
}

impl Commit for MockCommit {
    fn identifier(&self) -> HashHeight {
        HashHeight::new(self.hash, self.height)
    }

    fn previous(&self) -> HashHeight {
        HashHeight::new(self.prev_hash, self.height - 1)
    }

    fn serialize(&self) -> Result<Vec<u8>, DbError> {
        Ok(join_bytes(&[
            self.hash.bytes(),
            self.prev_hash.bytes(),
            self.changes_hash.bytes(),
            &uint64_to_bytes(self.height),
        ]))
    }
}

struct MockTransaction {
    patch: Option<Patch>,
    commits: Vec<Arc<dyn Commit>>,
}

impl MockTransaction {
    fn head_id(&self) -> HashHeight {
        self.commits.last().unwrap().identifier()
    }
}

impl Transaction for MockTransaction {
    fn get_commits(&self) -> Vec<Arc<dyn Commit>> {
        self.commits.clone()
    }

    fn steal_changes(&mut self) -> Patch {
        self.patch.take().unwrap_or_default()
    }
}

fn new_mock_transaction(seed: u64, db: &dyn Db) -> MockTransaction {
    let frontier = get_frontier_identifier(db);
    let mut rng = WyRand::new(seed);
    for _ in 0..5 {
        let k = uint64_to_bytes(rng.next_u64());
        let v = uint64_to_bytes(rng.next_u64());
        db.put(&k, &v).unwrap();
    }
    let changes = db.changes().unwrap();
    let ch = patch_hash(&changes);
    let hash = Hash::new(ch.bytes());
    let commit = Arc::new(MockCommit {
        hash,
        prev_hash: frontier.hash,
        height: frontier.height + 1,
        changes_hash: ch,
    });
    MockTransaction {
        patch: Some(changes),
        commits: vec![commit],
    }
}

fn keyed_transaction(db: &dyn Db, key: &str, value: &str) -> MockTransaction {
    let frontier = get_frontier_identifier(db);
    db.put(key.as_bytes(), value.as_bytes()).unwrap();
    let changes = db.changes().unwrap();
    let ch = patch_hash(&changes);
    let hash = Hash::new(&join_bytes(&[
        ch.bytes(),
        &uint64_to_bytes(frontier.height + 1),
    ]));
    let commit = Arc::new(MockCommit {
        hash,
        prev_hash: frontier.hash,
        height: frontier.height + 1,
        changes_hash: ch,
    });
    MockTransaction {
        patch: Some(changes),
        commits: vec![commit],
    }
}

fn delete_transaction(db: &dyn Db, key: &str) -> MockTransaction {
    let frontier = get_frontier_identifier(db);
    db.delete(key.as_bytes()).unwrap();
    let changes = db.changes().unwrap();
    let ch = patch_hash(&changes);
    let hash = Hash::new(&join_bytes(&[
        ch.bytes(),
        &uint64_to_bytes(frontier.height + 1),
    ]));
    let commit = Arc::new(MockCommit {
        hash,
        prev_hash: frontier.hash,
        height: frontier.height + 1,
        changes_hash: ch,
    });
    MockTransaction {
        patch: Some(changes),
        commits: vec![commit],
    }
}

fn batched_transaction(db: &dyn Db, key: &str, value: &str, count: u64) -> MockTransaction {
    assert!(count >= 1);
    let frontier = get_frontier_identifier(db);
    db.put(key.as_bytes(), value.as_bytes()).unwrap();
    let changes = db.changes().unwrap();
    let ch = patch_hash(&changes);
    let mut commits: Vec<Arc<dyn Commit>> = Vec::with_capacity(count as usize);
    let mut prev = frontier;
    for i in 0..count {
        let h = prev.height + 1;
        let hash = Hash::new(&join_bytes(&[
            ch.bytes(),
            &uint64_to_bytes(h),
            &uint64_to_bytes(i),
        ]));
        commits.push(Arc::new(MockCommit {
            hash,
            prev_hash: prev.hash,
            height: h,
            changes_hash: ch,
        }));
        prev = HashHeight::new(hash, h);
    }
    MockTransaction {
        patch: Some(changes),
        commits,
    }
}

fn expect_value(db: &dyn Db, key: &str, want: &str) {
    assert!(
        db.has(key.as_bytes()).unwrap(),
        "expected key {key} present"
    );
    let got = db.get(key.as_bytes()).unwrap();
    assert_eq!(got, want.as_bytes(), "mismatch for key {key}");
}

fn expect_missing(db: &dyn Db, key: &str) {
    assert!(
        !db.has(key.as_bytes()).unwrap(),
        "expected key {key} absent"
    );
    let err = db.get(key.as_bytes()).unwrap_err();
    assert!(err.is_not_found(), "expected NotFound for {key}, got {err}");
}

// ============================================================================
// 1. Go `enable_delete_test.go`
// ============================================================================

#[test]
fn test_enable_delete_iterator_skips_tombstones() {
    let db = new_mem_db();
    let prefix = &[1u8];
    let key1 = join_bytes(&[prefix, &[0x01]]);
    let key2 = join_bytes(&[prefix, &[0x02]]);
    let key3 = join_bytes(&[prefix, &[0x03]]);

    db.put(&key1, &[0xAA]).unwrap();
    db.put(&key2, &[0xBB]).unwrap();
    db.put(&key3, &[0xCC]).unwrap();
    db.delete(&key2).unwrap();

    let mut iter = db.new_iterator(prefix);
    let mut keys = Vec::new();
    while iter.next() {
        let val = iter.value().unwrap();
        assert!(!val.is_empty(), "tombstone not skipped");
        keys.push(iter.key().unwrap().to_vec());
    }
    assert!(iter.error().is_none());
    iter.release();

    assert_eq!(keys.len(), 2);
    expect_bytes(&keys[0], "0x0101");
    expect_bytes(&keys[1], "0x0103");
}

#[test]
fn test_enable_delete_iterator_prev_skips_tombstones() {
    let db = new_mem_db();
    let prefix = &[1u8];
    let key1 = join_bytes(&[prefix, &[0x01]]);
    let key2 = join_bytes(&[prefix, &[0x02]]);
    let key3 = join_bytes(&[prefix, &[0x03]]);

    db.put(&key1, &[0xAA]).unwrap();
    db.put(&key2, &[0xBB]).unwrap();
    db.put(&key3, &[0xCC]).unwrap();
    db.delete(&key2).unwrap();

    let mut iter = db.new_iterator(prefix);
    assert!(iter.last());
    assert!(!iter.value().unwrap().is_empty());
    expect_bytes(iter.key().unwrap(), "0x0103");

    assert!(iter.prev());
    assert!(!iter.value().unwrap().is_empty());
    expect_bytes(iter.key().unwrap(), "0x0101");

    assert!(!iter.prev());
    iter.release();
}

#[test]
fn test_enable_delete_iterator_last_skips_tombstones() {
    let db = new_mem_db();
    let prefix = &[1u8];
    let key1 = join_bytes(&[prefix, &[0x01]]);
    let key2 = join_bytes(&[prefix, &[0x02]]);

    db.put(&key1, &[0xAA]).unwrap();
    db.put(&key2, &[0xBB]).unwrap();
    db.delete(&key2).unwrap();

    let mut iter = db.new_iterator(prefix);
    assert!(iter.last());
    assert!(!iter.value().unwrap().is_empty());
    expect_bytes(iter.key().unwrap(), "0x0101");
    iter.release();
}

#[test]
fn test_enable_delete_iterator_all_tombstones() {
    let db = new_mem_db();
    let prefix = &[1u8];
    let key1 = join_bytes(&[prefix, &[0x01]]);
    let key2 = join_bytes(&[prefix, &[0x02]]);

    db.put(&key1, &[0xAA]).unwrap();
    db.put(&key2, &[0xBB]).unwrap();
    db.delete(&key1).unwrap();
    db.delete(&key2).unwrap();

    let mut iter = db.new_iterator(prefix);
    let mut count = 0;
    while iter.next() {
        count += 1;
    }
    assert!(iter.error().is_none());
    assert_eq!(count, 0);
    iter.release();
}

#[test]
fn test_enable_delete_present_empty_payload_vs_tombstone() {
    // Crucial for `cacheExtractor.Delete` (PORTING.md §2.2):
    // Put(k, &[]) writes [0x00] (present with empty payload), while Delete(k) writes [] (absent).
    let db = new_mem_db();
    db.put(b"empty", &[]).unwrap();
    db.put(b"deleted", b"val").unwrap();
    db.delete(b"deleted").unwrap();

    assert!(db.has(b"empty").unwrap());
    assert_eq!(db.get(b"empty").unwrap(), Vec::<u8>::new());
    assert!(!db.has(b"deleted").unwrap());
    assert!(db.get(b"deleted").unwrap_err().is_not_found());

    let mut iter = db.new_iterator(&[]);
    assert!(iter.next());
    assert_eq!(iter.key().unwrap(), b"empty");
    assert_eq!(iter.value().unwrap(), b"");
    assert!(!iter.next());
    iter.release();
}

#[test]
fn test_leveldb_manager_pop_tombstone_iterator() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut tx1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    m.add(&mut tx1).unwrap();
    let mut tx2 = keyed_transaction(&*m.frontier().unwrap(), "k2", "v2");
    m.add(&mut tx2).unwrap();

    m.pop().unwrap();

    let frontier = m.frontier().unwrap();
    let mut iter = frontier.new_iterator(b"k");
    let mut keys = Vec::new();
    while iter.next() {
        let val = iter.value().unwrap();
        assert!(!val.is_empty(), "tombstone not skipped after Pop");
        keys.push(String::from_utf8(iter.key().unwrap().to_vec()).unwrap());
    }
    assert!(iter.error().is_none());
    iter.release();
    assert_eq!(keys, vec!["k1"]);

    m.stop().unwrap();
}

#[test]
fn test_leveldb_manager_pop_tombstone_iterator_reopen() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    {
        let m = new_leveldb_manager(dir.path()).unwrap();
        let mut tx1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
        m.add(&mut tx1).unwrap();
        let mut tx2 = keyed_transaction(&*m.frontier().unwrap(), "k2", "v2");
        m.add(&mut tx2).unwrap();
        m.pop().unwrap();
        m.stop().unwrap();
    }

    let m2 = new_leveldb_manager(dir.path()).unwrap();
    let frontier = m2.frontier().unwrap();
    let mut iter = frontier.new_iterator(b"k");
    let mut keys = Vec::new();
    while iter.next() {
        let val = iter.value().unwrap();
        assert!(!val.is_empty(), "tombstone not skipped after reopen");
        keys.push(String::from_utf8(iter.key().unwrap().to_vec()).unwrap());
    }
    assert!(iter.error().is_none());
    iter.release();
    assert_eq!(keys, vec!["k1"]);

    m2.stop().unwrap();
}

// ============================================================================
// 2. Go `memdb_test.go`
// ============================================================================

fn simple_memdb_operations(db: &dyn Db) {
    db.put(&[1, 2, 3], &[1, 2, 3, 4, 5]).unwrap();
    db.put(&[1, 2, 3, 4], &[1, 2, 3, 4, 5]).unwrap();
    db.put(&[1, 2, 3, 4], &[1, 2, 3, 4, 5, 6]).unwrap();
    let bytes = db.get(&[1, 2, 3, 4]).unwrap();
    expect_bytes(&bytes, "0x010203040506");
    db.delete(&[1, 2, 3, 4]).unwrap();
    db.delete(&[1, 2, 3, 4]).unwrap();
}

#[test]
fn test_stress_memdb() {
    let db = new_mem_db();
    simple_memdb_operations(&*db);

    let concurrent_db = new_mem_db();
    let threads = 8;
    let per_thread = 1000;
    let mut handles = Vec::new();
    for tid in 0..threads {
        let d = Arc::clone(&concurrent_db);
        handles.push(thread::spawn(move || {
            let mut rng = WyRand::new(tid + 1);
            for _ in 0..per_thread {
                let k = uint64_to_bytes(rng.next_u64());
                let v = uint64_to_bytes(rng.next_u64());
                d.put(&k, &v).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let sub_db = new_mem_db().subset(&[10, 11, 12, 13]);
    let mut sub_handles = Vec::new();
    for tid in 0..4 {
        let d = Arc::clone(&sub_db);
        sub_handles.push(thread::spawn(move || {
            let mut rng = WyRand::new(100 + tid);
            for _ in 0..500 {
                let k = uint64_to_bytes(rng.next_u64());
                let v = uint64_to_bytes(rng.next_u64());
                d.put(&k, &v).unwrap();
            }
        }));
    }
    for h in sub_handles {
        h.join().unwrap();
    }
}

#[test]
fn test_changes() {
    let db = new_mem_db();
    simple_memdb_operations(&*db);
    simple_memdb_operations(&*db.subset(&[16]));

    let changes = db.changes().unwrap();
    expect_string(
        &debug_patch(&changes),
        r#"
010203 - 0102030405
01020304 - DELETE
10010203 - 0102030405
1001020304 - DELETE
"#,
    );

    let sub_changes = db.subset(&[1, 2]).changes().unwrap();
    expect_string(
        &debug_patch(&sub_changes),
        r#"
03 - 0102030405
0304 - DELETE
"#,
    );

    let snap_changes = db.snapshot().changes().unwrap();
    expect_string(&debug_patch(&snap_changes), "");
}

#[test]
fn test_merged_iterators() {
    use super::interfaces::RawDb;

    let db1 = new_mem_db_internal();
    db1.put(&[0, 1, 1], &[0, 16, 32, 1]).unwrap();
    db1.put(&[0, 1, 2], &[0]).unwrap();
    db1.put(&[0, 2, 1], &[0, 16, 32, 3]).unwrap();
    db1.put(&[0, 2, 2], &[0]).unwrap();
    db1.put(&[0, 3, 1], &[0, 16, 32, 5]).unwrap();
    db1.put(&[0, 3, 2], &[0]).unwrap();

    let db2 = new_mem_db_internal();
    db2.put(&[0, 1, 1], &[0, 16, 32, 17]).unwrap();
    db2.put(&[0, 1, 2], &[0, 16, 32, 18]).unwrap();
    db2.put(&[0, 1, 3], &[0, 16, 32, 19]).unwrap();
    db2.put(&[0, 2, 1], &[0]).unwrap();
    db2.put(&[0, 2, 2], &[0]).unwrap();
    db2.put(&[0, 2, 3], &[0]).unwrap();

    let merged1 = enable_delete(
        MergedDb::new(vec![
            Arc::clone(&db1) as Arc<dyn RawDb>,
            Arc::clone(&db2) as Arc<dyn RawDb>,
        ]),
        false,
    );
    expect_string(
        &debug_db(&*merged1),
        r#"
000101 - 102001
000102 - 
000103 - 102013
000201 - 102003
000202 - 
000203 - 
000301 - 102005
000302 - "#,
    );

    let merged2 = enable_delete(
        MergedDb::new(vec![
            Arc::clone(&db1) as Arc<dyn RawDb>,
            SkipDeletedDb::new(Arc::clone(&db2) as Arc<dyn RawDb>),
        ]),
        false,
    );
    expect_string(
        &debug_db(&*merged2),
        r#"
000101 - 102001
000102 - 
000103 - 102013
000201 - 102003
000202 - 
000301 - 102005
000302 - "#,
    );

    let merged3 = enable_delete(
        SkipDeletedDb::new(MergedDb::new(vec![
            Arc::clone(&db1) as Arc<dyn RawDb>,
            Arc::clone(&db2) as Arc<dyn RawDb>,
        ])),
        false,
    );
    expect_string(
        &debug_db(&*merged3),
        r#"
000101 - 102001
000103 - 102013
000201 - 102003
000301 - 102005"#,
    );

    // MergedIterator MUST reject reverse iteration (`PORTING.md` §2.2).
    let mut rev_iter = merged1.new_iterator(&[]);
    assert!(!rev_iter.last());
    assert!(matches!(
        rev_iter.error(),
        Some(DbError::ReverseIterationNotSupported)
    ));
    assert!(!rev_iter.prev());
    rev_iter.release();
}

// ============================================================================
// 3. Go `patch_test.go`, `patch_fuzz_test.go`, and Golden `PatchHash` parity
// ============================================================================

#[test]
fn test_rollback_patch() {
    let db1 = new_mem_db();
    db1.put(&[1, 2, 3], &[100]).unwrap();
    db1.put(&[4, 1, 2], &[0, 7, 1]).unwrap();
    db1.put(&[7, 31], &[0, 7, 1]).unwrap();

    let db2 = db1.snapshot();
    db2.delete(&[7, 31]).unwrap();
    db2.delete(&[4, 1, 2]).unwrap();
    db2.put(&[1, 2, 3], &[200]).unwrap();
    db2.put(&[4, 1, 2], &[1, 2, 3, 4, 5, 6]).unwrap();
    db2.delete(&[4, 1, 2]).unwrap();

    let p1 = db2.changes().unwrap();
    let rp1 = rollback_patch(&*db1, &p1).unwrap();

    expect_string(
        &debug_patch(&rp1),
        r#"
010203 - 64
040102 - 000701
071f - 000701"#,
    );
    expect_string(
        &debug_patch(&p1),
        r#"
010203 - c8
040102 - DELETE
071f - DELETE"#,
    );
}

#[test]
fn test_remove_keys() {
    let skipped: &[u8] = &[9, 9];
    let kept: &[u8] = &[1, 2, 3];

    let mut p = Patch::new();
    p.put(skipped, &[1]);
    p.put(kept, &[100]);
    p.delete(skipped);
    p.delete(kept);
    p.put(kept, &[200]);
    p.put(skipped, &[2]);

    let filtered = remove_keys(&p, &[skipped]);
    expect_string(
        &debug_patch(&filtered),
        r#"
010203 - 64
010203 - DELETE
010203 - c8"#,
    );
    // Source patch untouched
    expect_string(
        &debug_patch(&p),
        r#"
0909 - 01
010203 - 64
0909 - DELETE
010203 - DELETE
010203 - c8
0909 - 02"#,
    );

    let same = remove_keys(&p, &[]);
    assert_eq!(same.dump(), p.dump());
}

#[test]
fn test_frontier_write_keys_are_copies() {
    let version = HashHeight::new(Hash::new(b"frontier"), 7);
    let mut keys = frontier_write_keys(version);
    assert_eq!(keys.len(), 3);
    keys[0][0] ^= 0xff;
    let again = frontier_write_keys(version);
    assert_ne!(again[0], keys[0]);
    assert_eq!(again[0].as_slice(), FRONTIER_IDENTIFIER_KEY);
}

struct FailingGetDb {
    inner: Arc<dyn Db>,
    fail_key: Vec<u8>,
}

impl Db for FailingGetDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        if key == self.fail_key.as_slice() {
            return Err(DbError::Other("injected read failure".into()));
        }
        self.inner.get(key)
    }
    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.inner.has(key)
    }
    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.inner.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        self.inner.delete(key)
    }
    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        self.inner.new_iterator(prefix)
    }
    fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
        self.inner.subset(prefix)
    }
    fn apply(&self, patch: &Patch) -> Result<(), DbError> {
        self.inner.apply(patch)
    }
    fn changes(&self) -> Result<Patch, DbError> {
        self.inner.changes()
    }
    fn snapshot(&self) -> Arc<dyn Db> {
        self.inner.snapshot()
    }
}

#[test]
fn test_rollback_patch_propagates_read_error() {
    let base = new_mem_db();
    base.put(&[1], &[10]).unwrap();
    base.put(&[2], &[20]).unwrap();

    let mut patch = Patch::new();
    patch.put(&[1], &[11]);
    patch.put(&[2], &[21]);
    patch.delete(&[3]);

    let failing = FailingGetDb {
        inner: Arc::clone(&base),
        fail_key: vec![2],
    };
    let err = rollback_patch(&failing, &patch).unwrap_err();
    assert!(
        err.to_string().contains("injected read failure"),
        "got: {err}"
    );

    let rb = rollback_patch(&*base, &patch).unwrap();
    expect_string(
        &debug_patch(&rb),
        r#"
01 - 0a
02 - 14
03 - DELETE"#,
    );
}

#[test]
fn test_new_patch_from_dump_malformed_and_valid() {
    // Exact Go fuzz corpus vector from `common/db/patch_fuzz_test.go`
    let malformed = [
        0x01u8, 0xd4, 0xc7, 0xd4, 0xd4, 0xd4, 0xff, 0xff, 0xfe, 0xed, 0x01,
    ];
    assert!(Patch::from_dump(&malformed).is_err());

    // Invalid record type, truncated varint, truncated key, truncated value
    assert!(Patch::from_dump(&[0x02, 0x01, 0xaa]).is_err());
    assert!(Patch::from_dump(&[0x01, 0x80]).is_err());
    assert!(Patch::from_dump(&[0x01, 0x05, 0xaa, 0xbb]).is_err());
    assert!(Patch::from_dump(&[0x01, 0x01, 0xaa, 0x05, 0xbb]).is_err());

    // Valid empty patch dump
    let empty = Patch::new();
    let roundtrip = Patch::from_dump(empty.dump()).unwrap();
    assert_eq!(roundtrip.dump(), empty.dump());
    assert_eq!(
        patch_hash(&empty).to_string(),
        "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
    );
}

/// Golden differential test verifying `Patch::dump()` + `patch_hash()` match the exact
/// `goleveldb.Batch.Dump()` hashes recorded in Go `common/db/versioned_db_test.go:182-232`.
#[test]
fn test_patch_hash_matches_go_versioned_db_golden_hashes() {
    // t1 from Go `versioned_db_test.go:182-195`
    let mut p1 = Patch::new();
    for (k, v) in [
        ("0c697f48392907a0", "a68447a4189deb99"),
        ("365a858149c6e2d1", "57e9d1860d1d68d8"),
        ("4d65822107fcfd52", "78629a0f5f3f164f"),
        ("8866cb397916001e", "9408d2ac22c4d294"),
        ("d5104dc76695721d", "b80704bb7b4d7c03"),
    ] {
        p1.put(&decode_hex(k).unwrap(), &decode_hex(v).unwrap());
    }
    let ch1 = patch_hash(&p1);
    assert_eq!(
        ch1.to_string(),
        "3fc795fb4006a3d73dd511f493010f6d85c7448155ec6c444acaa9238f30c19e"
    );
    assert_eq!(
        Hash::new(ch1.bytes()).to_string(),
        "5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88"
    );

    // t2 from Go `versioned_db_test.go:203-231`
    let mut p2 = Patch::new();
    for (k, v) in [
        ("069728dc67d9db56", "8f3aa6d8bef36a80"),
        ("1b213e776add09fe", "903e28f8376a23b8"),
        ("9569f9e2cb82822f", "21ed4caac044316f"),
        ("b6666b02a03da270", "1a634384d0ba8f10"),
        ("cea06b688be116ca", "f6bd65cefe8c20dc"),
    ] {
        p2.put(&decode_hex(k).unwrap(), &decode_hex(v).unwrap());
    }
    let ch2 = patch_hash(&p2);
    assert_eq!(
        ch2.to_string(),
        "9cb71dd39b3e4f3991f66538480b1209e2df16863c33729be03430e1b1500b05"
    );
    assert_eq!(
        Hash::new(ch2.bytes()).to_string(),
        "e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe739249"
    );

    // t3 from Go `versioned_db_test.go:215-232`
    let mut p3 = Patch::new();
    for (k, v) in [
        ("299c7bb8757d0bdc", "3bf5be2bb76058f7"),
        ("36bcb1ac1b221c52", "c0fbdb5d49c1a3a8"),
        ("789229e09e31f58d", "625250fa2140d8fd"),
        ("dc2864602be7fb85", "d38967f931a50490"),
        ("f25f4b21eef64b43", "9c0a8a2bfc0914df"),
    ] {
        p3.put(&decode_hex(k).unwrap(), &decode_hex(v).unwrap());
    }
    let ch3 = patch_hash(&p3);
    assert_eq!(
        ch3.to_string(),
        "d3fed0cc8f431f60ecd3b4617b2ad8991299350cb8361f2ccf02fd50de4c2362"
    );
    assert_eq!(
        Hash::new(ch3.bytes()).to_string(),
        "d8ba48392cd7843812028c9fc3d7c92e232b8a725db741d69c930772e8551a85"
    );

    // Roundtrip dump -> Patch::from_dump -> dump
    let decoded = Patch::from_dump(p1.dump()).unwrap();
    assert_eq!(decoded.dump(), p1.dump());
    assert_eq!(patch_hash(&decoded), ch1);
}

// ============================================================================
// 4. Go `store_test.go`
// ============================================================================

#[test]
#[should_panic(expected = "failed to read/deserialize frontier identifier")]
fn test_get_frontier_identifier_corrupted() {
    let mem = new_mem_db();
    mem.put(FRONTIER_IDENTIFIER_KEY, &[0xff, 0xfe, 0xfd])
        .unwrap();
    let _ = get_frontier_identifier(&*mem);
}

#[test]
fn test_get_frontier_identifier_not_found() {
    let mem = new_mem_db();
    assert_eq!(get_frontier_identifier(&*mem), HashHeight::ZERO);
}

// ============================================================================
// 5. Go `metadata_test.go`
// ============================================================================

#[test]
fn test_leveldb_manager_metadata() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let manager = new_leveldb_manager(dir.path()).unwrap();

    assert_eq!(manager.get_metadata(b"key").unwrap(), None);

    manager.put_metadata(b"key", b"value").unwrap();
    assert_eq!(
        manager.get_metadata(b"key").unwrap().as_deref(),
        Some(b"value".as_slice())
    );

    // Metadata stays outside versioned frontier state.
    let dump = dump_db(&*manager.frontier().unwrap());
    assert_eq!(dump.dump().len(), Patch::new().dump().len());

    // Stopped manager rejects metadata reads/writes.
    manager.stop().unwrap();
    assert!(manager.get_metadata(b"key").is_err());
    assert!(manager.put_metadata(b"key", b"value").is_err());

    // Persists across reopen.
    let manager2 = new_leveldb_manager(dir.path()).unwrap();
    assert_eq!(
        manager2.get_metadata(b"key").unwrap().as_deref(),
        Some(b"value".as_slice())
    );
    manager2.stop().unwrap();
}

#[test]
fn test_leveldb_manager_metadata_outside_versions() {
    let d1 = ScratchDir::new("zenon_db").unwrap();
    let d2 = ScratchDir::new("zenon_db").unwrap();
    let with_meta = new_leveldb_manager(d1.path()).unwrap();
    let without = new_leveldb_manager(d2.path()).unwrap();

    with_meta.put_metadata(b"key", b"value").unwrap();

    let mut ids = Vec::new();
    for seed in 1..=3 {
        let mut a = new_mock_transaction(seed, &*with_meta.frontier().unwrap());
        let mut b = new_mock_transaction(seed, &*without.frontier().unwrap());
        let id = a.head_id();
        assert_eq!(b.head_id(), id);
        with_meta.add(&mut a).unwrap();
        without.add(&mut b).unwrap();
        ids.push(id);
    }

    for &id in &ids {
        assert_eq!(
            dump_db(&*with_meta.get(id).unwrap()).dump(),
            dump_db(&*without.get(id).unwrap()).dump()
        );
        assert_eq!(
            with_meta.get_patch(id).unwrap().dump(),
            without.get_patch(id).unwrap().dump()
        );
    }

    for _ in &ids {
        with_meta.pop().unwrap();
    }
    assert_eq!(
        with_meta.get_metadata(b"key").unwrap().as_deref(),
        Some(b"value".as_slice())
    );

    with_meta.stop().unwrap();
    without.stop().unwrap();
}

#[test]
fn test_leveldb_manager_metadata_write_failure() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    m.set_write_sync_hook(Some(Arc::new(|_| {
        Err(DbError::Other("injected sync failure".into()))
    })));

    let err = m.put_metadata(b"key", b"value").unwrap_err();
    assert!(
        err.to_string().contains("injected sync failure"),
        "got: {err}"
    );
    assert_eq!(m.get_metadata(b"key").unwrap(), None);

    m.stop().unwrap();
}

// ============================================================================
// 6. Go `versioned_db_clone_test.go`
// ============================================================================

#[test]
fn test_memdb_manager_clone_diverges_independently() {
    let original = new_mem_db_manager(new_mem_db());
    let mut t1 = new_mock_transaction(1, &*original.frontier().unwrap());
    let id1 = t1.head_id();
    original.add(&mut t1).unwrap();
    let t1_patch_bytes = original.get_patch(id1).unwrap().dump().to_vec();

    let clone = original.clone_manager();
    assert_eq!(get_frontier_identifier(&*clone.frontier().unwrap()), id1);
    assert_eq!(clone.get_patch(id1).unwrap().dump(), t1_patch_bytes);

    let mut t2 = new_mock_transaction(2, &*original.frontier().unwrap());
    let id2 = t2.head_id();
    original.add(&mut t2).unwrap();
    assert_eq!(get_frontier_identifier(&*original.frontier().unwrap()), id2);
    assert_eq!(get_frontier_identifier(&*clone.frontier().unwrap()), id1);
    assert!(clone.get_patch(id2).is_none());
    assert!(clone.get(id2).is_none());

    original.pop().unwrap();
    original.pop().unwrap();
    assert_eq!(
        get_frontier_identifier(&*original.frontier().unwrap()),
        HashHeight::ZERO
    );
    assert_eq!(get_frontier_identifier(&*clone.frontier().unwrap()), id1);
    assert_eq!(clone.get_patch(id1).unwrap().dump(), t1_patch_bytes);

    let mut t3 = new_mock_transaction(3, &*clone.frontier().unwrap());
    let id3 = t3.head_id();
    clone.add(&mut t3).unwrap();
    assert_eq!(get_frontier_identifier(&*clone.frontier().unwrap()), id3);
    assert!(original.get_patch(id3).is_none());
    assert!(original.get(id1).is_none());
}

// ============================================================================
// 7. Go `versioned_db_test.go`
// ============================================================================

#[test]
fn test_leveldb_manager_add_write_failure_is_atomic() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let before = get_frontier_identifier(&*m.frontier().unwrap());
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    let id = tx.head_id();

    m.set_write_hook(Some(Arc::new(|_| {
        Err(DbError::Other("write failed".into()))
    })));
    let err = m.add(&mut tx).unwrap_err();
    assert!(err.to_string().contains("write failed"));
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), before);

    let raw = m.raw_handle().unwrap();
    assert!(!raw
        .has(&join_bytes(&[PATCH_BYTE, &uint64_to_bytes(id.height)]))
        .unwrap());
    assert!(!raw
        .has(&join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(id.height)]))
        .unwrap());

    m.stop().unwrap();
}

#[test]
fn test_leveldb_manager_pop_write_failure_is_atomic() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    m.add(&mut tx).unwrap();
    let before = get_frontier_identifier(&*m.frontier().unwrap());

    m.set_write_hook(Some(Arc::new(|_| {
        Err(DbError::Other("write failed".into()))
    })));
    let err = m.pop().unwrap_err();
    assert!(err.to_string().contains("write failed"));
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), before);

    let raw = m.raw_handle().unwrap();
    assert!(raw
        .has(&join_bytes(&[PATCH_BYTE, &uint64_to_bytes(before.height)]))
        .unwrap());
    assert!(raw
        .has(&join_bytes(&[
            ROLLBACK_BYTE,
            &uint64_to_bytes(before.height)
        ]))
        .unwrap());

    m.stop().unwrap();
}

fn golden_tx(pairs: &[(&str, &str)], db: &dyn Db) -> MockTransaction {
    let frontier = get_frontier_identifier(db);
    for (k, v) in pairs {
        db.put(&decode_hex(k).unwrap(), &decode_hex(v).unwrap())
            .unwrap();
    }
    let changes = db.changes().unwrap();
    let ch = patch_hash(&changes);
    let hash = Hash::new(ch.bytes());
    let commit = Arc::new(MockCommit {
        hash,
        prev_hash: frontier.hash,
        height: frontier.height + 1,
        changes_hash: ch,
    });
    MockTransaction {
        patch: Some(changes),
        commits: vec![commit],
    }
}

/// 1:1 port of Go `TestVersionedDBConcurrentUse` (`common/db/versioned_db_test.go:132-171`),
/// verifying exact verbatim `DebugPatch(t1)`, `DebugDB(v0)`, `frontier1`/`frontier0`, and
/// `DebugDB(v01)` golden dumps.
#[test]
fn test_versioned_db_concurrent_snapshots_and_stale_add() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let v0 = m.frontier().unwrap();
    let v01 = m.frontier().unwrap();

    let mut t1 = golden_tx(
        &[
            ("0c697f48392907a0", "a68447a4189deb99"),
            ("365a858149c6e2d1", "57e9d1860d1d68d8"),
            ("4d65822107fcfd52", "78629a0f5f3f164f"),
            ("8866cb397916001e", "9408d2ac22c4d294"),
            ("d5104dc76695721d", "b80704bb7b4d7c03"),
        ],
        &*v0,
    );
    expect_string(
        &debug_patch(t1.patch.as_ref().unwrap()),
        "
0c697f48392907a0 - a68447a4189deb99
365a858149c6e2d1 - 57e9d1860d1d68d8
4d65822107fcfd52 - 78629a0f5f3f164f
8866cb397916001e - 9408d2ac22c4d294
d5104dc76695721d - b80704bb7b4d7c03",
    );
    m.add(&mut t1).unwrap();

    expect_string(
        &debug_db(&*v0),
        "
0c697f48392907a0 - a68447a4189deb99
365a858149c6e2d1 - 57e9d1860d1d68d8
4d65822107fcfd52 - 78629a0f5f3f164f
8866cb397916001e - 9408d2ac22c4d294
d5104dc76695721d - b80704bb7b4d7c03",
    );

    let v1 = m.frontier().unwrap();
    assert_eq!(
        get_frontier_identifier(&*v1),
        HashHeight::new(
            Hash::from_hex("5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88")
                .unwrap(),
            1
        )
    );
    assert_eq!(get_frontier_identifier(&*v01), HashHeight::ZERO);

    let mut t1p = golden_tx(
        &[
            ("3d31f9c8d42f02c9", "27397d8e9ad2a99d"),
            ("566258666a0baae0", "0e99d01979f82ec3"),
            ("64743b955ef87a1f", "759b78575bef8f42"),
            ("8bb5889840140c59", "6707ee17a8517db0"),
            ("e871bc355914f2c3", "48c39064a7c7e355"),
        ],
        &*v01,
    );
    assert!(
        m.add(&mut t1p).is_err(),
        "expected Add on a stale frontier to fail"
    );
    expect_string(
        &debug_db(&*v01),
        "
3d31f9c8d42f02c9 - 27397d8e9ad2a99d
566258666a0baae0 - 0e99d01979f82ec3
64743b955ef87a1f - 759b78575bef8f42
8bb5889840140c59 - 6707ee17a8517db0
e871bc355914f2c3 - 48c39064a7c7e355",
    );

    m.stop().unwrap();
}

#[test]
fn test_versioned_db_versions_and_reopen() {
    // 1:1 port of Go `TestVersionedDBVersions` (`common/db/versioned_db_test.go:173-333`)
    // asserting every verbatim golden `DebugPatch`, `Identifier`, and `DebugDB` dump
    // (including across `stop()` + reopen).

    const GOLDEN_DB_F1: &str = "\
00 - 0a220a205c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d881001
015c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88 - 0000000000000001
020000000000000001 - 5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d8800000000000000000000000000000000000000000000000000000000000000003fc795fb4006a3d73dd511f493010f6d85c7448155ec6c444acaa9238f30c19e0000000000000001
0c697f48392907a0 - a68447a4189deb99
365a858149c6e2d1 - 57e9d1860d1d68d8
4d65822107fcfd52 - 78629a0f5f3f164f
8866cb397916001e - 9408d2ac22c4d294
d5104dc76695721d - b80704bb7b4d7c03";

    const GOLDEN_DB_F2: &str = "\
00 - 0a220a20e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe7392491002
015c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88 - 0000000000000001
01e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe739249 - 0000000000000002
020000000000000001 - 5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d8800000000000000000000000000000000000000000000000000000000000000003fc795fb4006a3d73dd511f493010f6d85c7448155ec6c444acaa9238f30c19e0000000000000001
020000000000000002 - e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe7392495c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d889cb71dd39b3e4f3991f66538480b1209e2df16863c33729be03430e1b1500b050000000000000002
069728dc67d9db56 - 8f3aa6d8bef36a80
0c697f48392907a0 - a68447a4189deb99
1b213e776add09fe - 903e28f8376a23b8
365a858149c6e2d1 - 57e9d1860d1d68d8
4d65822107fcfd52 - 78629a0f5f3f164f
8866cb397916001e - 9408d2ac22c4d294
9569f9e2cb82822f - 21ed4caac044316f
b6666b02a03da270 - 1a634384d0ba8f10
cea06b688be116ca - f6bd65cefe8c20dc
d5104dc76695721d - b80704bb7b4d7c03";

    const GOLDEN_DB_F3: &str = "\
00 - 0a220a20d8ba48392cd7843812028c9fc3d7c92e232b8a725db741d69c930772e8551a851003
015c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88 - 0000000000000001
01d8ba48392cd7843812028c9fc3d7c92e232b8a725db741d69c930772e8551a85 - 0000000000000003
01e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe739249 - 0000000000000002
020000000000000001 - 5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d8800000000000000000000000000000000000000000000000000000000000000003fc795fb4006a3d73dd511f493010f6d85c7448155ec6c444acaa9238f30c19e0000000000000001
020000000000000002 - e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe7392495c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d889cb71dd39b3e4f3991f66538480b1209e2df16863c33729be03430e1b1500b050000000000000002
020000000000000003 - d8ba48392cd7843812028c9fc3d7c92e232b8a725db741d69c930772e8551a85e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe739249d3fed0cc8f431f60ecd3b4617b2ad8991299350cb8361f2ccf02fd50de4c23620000000000000003
069728dc67d9db56 - 8f3aa6d8bef36a80
0c697f48392907a0 - a68447a4189deb99
1b213e776add09fe - 903e28f8376a23b8
299c7bb8757d0bdc - 3bf5be2bb76058f7
365a858149c6e2d1 - 57e9d1860d1d68d8
36bcb1ac1b221c52 - c0fbdb5d49c1a3a8
4d65822107fcfd52 - 78629a0f5f3f164f
789229e09e31f58d - 625250fa2140d8fd
8866cb397916001e - 9408d2ac22c4d294
9569f9e2cb82822f - 21ed4caac044316f
b6666b02a03da270 - 1a634384d0ba8f10
cea06b688be116ca - f6bd65cefe8c20dc
d5104dc76695721d - b80704bb7b4d7c03
dc2864602be7fb85 - d38967f931a50490
f25f4b21eef64b43 - 9c0a8a2bfc0914df";

    let dir = ScratchDir::new("zenon_db").unwrap();
    let (f1, f2, f3) = {
        let m = new_leveldb_manager(dir.path()).unwrap();

        let db = m.frontier().unwrap();
        let mut t1 = golden_tx(
            &[
                ("0c697f48392907a0", "a68447a4189deb99"),
                ("365a858149c6e2d1", "57e9d1860d1d68d8"),
                ("4d65822107fcfd52", "78629a0f5f3f164f"),
                ("8866cb397916001e", "9408d2ac22c4d294"),
                ("d5104dc76695721d", "b80704bb7b4d7c03"),
            ],
            &*db,
        );
        expect_string(
            &debug_patch(t1.patch.as_ref().unwrap()),
            "
0c697f48392907a0 - a68447a4189deb99
365a858149c6e2d1 - 57e9d1860d1d68d8
4d65822107fcfd52 - 78629a0f5f3f164f
8866cb397916001e - 9408d2ac22c4d294
d5104dc76695721d - b80704bb7b4d7c03",
        );
        assert_eq!(
            t1.head_id(),
            HashHeight::new(
                Hash::from_hex("5c93068287abae27e59aa5507bab95c2779e6e65c6d6210153e9614ae44f1d88")
                    .unwrap(),
                1
            )
        );
        m.add(&mut t1).unwrap();

        let db1 = m.frontier().unwrap();
        expect_string(&debug_db(&*db1), GOLDEN_DB_F1);
        let f1 = get_frontier_identifier(&*db1);

        let mut t2 = golden_tx(
            &[
                ("069728dc67d9db56", "8f3aa6d8bef36a80"),
                ("1b213e776add09fe", "903e28f8376a23b8"),
                ("9569f9e2cb82822f", "21ed4caac044316f"),
                ("b6666b02a03da270", "1a634384d0ba8f10"),
                ("cea06b688be116ca", "f6bd65cefe8c20dc"),
            ],
            &*db1,
        );
        expect_string(
            &debug_patch(t2.patch.as_ref().unwrap()),
            "
069728dc67d9db56 - 8f3aa6d8bef36a80
1b213e776add09fe - 903e28f8376a23b8
9569f9e2cb82822f - 21ed4caac044316f
b6666b02a03da270 - 1a634384d0ba8f10
cea06b688be116ca - f6bd65cefe8c20dc",
        );
        assert_eq!(
            t2.head_id(),
            HashHeight::new(
                Hash::from_hex("e5a89ef7fcf0f3c3fe81a782ac68e497bdb0155b3c41eff02113ab67fe739249")
                    .unwrap(),
                2
            )
        );
        m.add(&mut t2).unwrap();

        let db2 = m.frontier().unwrap();
        let f2 = get_frontier_identifier(&*db2);
        let mut t3 = golden_tx(
            &[
                ("299c7bb8757d0bdc", "3bf5be2bb76058f7"),
                ("36bcb1ac1b221c52", "c0fbdb5d49c1a3a8"),
                ("789229e09e31f58d", "625250fa2140d8fd"),
                ("dc2864602be7fb85", "d38967f931a50490"),
                ("f25f4b21eef64b43", "9c0a8a2bfc0914df"),
            ],
            &*db2,
        );
        expect_string(
            &debug_patch(t3.patch.as_ref().unwrap()),
            "
299c7bb8757d0bdc - 3bf5be2bb76058f7
36bcb1ac1b221c52 - c0fbdb5d49c1a3a8
789229e09e31f58d - 625250fa2140d8fd
dc2864602be7fb85 - d38967f931a50490
f25f4b21eef64b43 - 9c0a8a2bfc0914df",
        );
        assert_eq!(
            t3.head_id(),
            HashHeight::new(
                Hash::from_hex("d8ba48392cd7843812028c9fc3d7c92e232b8a725db741d69c930772e8551a85")
                    .unwrap(),
                3
            )
        );
        m.add(&mut t3).unwrap();

        let db3 = m.frontier().unwrap();
        expect_string(&debug_db(&*db3), GOLDEN_DB_F3);
        let f3 = get_frontier_identifier(&*db3);

        expect_string(&debug_patch(&db3.changes().unwrap()), "");
        expect_string(&debug_patch(&m.get(f2).unwrap().changes().unwrap()), "");

        expect_string(&debug_db(&*m.get(f1).unwrap()), GOLDEN_DB_F1);
        expect_string(&debug_db(&*m.get(f2).unwrap()), GOLDEN_DB_F2);
        expect_string(&debug_db(&*m.get(f3).unwrap()), GOLDEN_DB_F3);

        m.stop().unwrap();
        (f1, f2, f3)
    };

    let m2 = new_leveldb_manager(dir.path()).unwrap();
    expect_string(&debug_db(&*m2.frontier().unwrap()), GOLDEN_DB_F3);
    expect_string(&debug_db(&*m2.get(f1).unwrap()), GOLDEN_DB_F1);
    expect_string(&debug_db(&*m2.get(f2).unwrap()), GOLDEN_DB_F2);
    expect_string(&debug_db(&*m2.get(f3).unwrap()), GOLDEN_DB_F3);
    m2.stop().unwrap();
}

#[test]
fn test_leveldb_manager_add_rejects_non_frontier_previous() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut t1 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();

    let mut t2 = new_mock_transaction(2, &*m.frontier().unwrap());
    m.add(&mut t2).unwrap();
    let frontier_before = get_frontier_identifier(&*m.frontier().unwrap());

    let mut stale = new_mock_transaction(3, &*m.get(id1).unwrap());
    assert!(m.add(&mut stale).is_err());
    assert_eq!(
        get_frontier_identifier(&*m.frontier().unwrap()),
        frontier_before
    );

    m.stop().unwrap();
}

/// 1:1 port of Go `TestRebase_SeversOverlayChain`, `TestRebase_PreservesPendingData`,
/// `TestRebase_AddAfterRebase`, and `TestRebase_PopAfterRebase`
/// (`versioned_db_test.go:388-536`).
#[test]
fn test_rebase_severs_overlay_chain_and_preserves_pending() {
    let m = new_mem_db_manager(new_mem_db());

    let mut tx_a = keyed_transaction(&*m.frontier().unwrap(), "ka", "va");
    let id_a = tx_a.head_id();
    let block_a_data = tx_a.commits[0].serialize().unwrap();
    m.add(&mut tx_a).unwrap();
    let patch_a = m.get_patch(id_a).unwrap();

    let mut tx_b = keyed_transaction(&*m.frontier().unwrap(), "kb", "vb");
    let id_b = tx_b.head_id();
    m.add(&mut tx_b).unwrap();

    let mut tx_c = keyed_transaction(&*m.frontier().unwrap(), "kc", "vc");
    let id_c = tx_c.head_id();
    m.add(&mut tx_c).unwrap();

    // Snapshot C's full visible state before Rebase (`TestRebase_PreservesPendingData`).
    let full_c_before = debug_db(&*m.get(id_c).unwrap());

    // Build a fresh stable DB at height 1 (id_a) with real serialized block data.
    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch_a).unwrap();
    set_frontier(&*new_stable, id_a, &block_a_data).unwrap();
    assert_eq!(get_frontier_identifier(&*new_stable), id_a);

    // Before rebase: C sits on 3 layers (A -> B -> C) in `m.versions[id_c]` (+1 snapshot = 4).
    assert_eq!(m.version_overlay_depth(&id_c), Some(3));
    assert_eq!(m.get(id_c).unwrap().overlay_depth(), 4);

    m.rebase(new_stable).unwrap();

    // After rebase to A: B sits directly on new_stable, C sits on B (depth 2 in versions; 3 with snapshot).
    assert_eq!(m.version_overlay_depth(&id_c), Some(2));
    assert_eq!(m.get(id_c).unwrap().overlay_depth(), 3);
    assert!(m.get_patch(id_a).is_none());

    // Full DebugDB equality across Rebase (`TestRebase_PreservesPendingData`).
    expect_string(&debug_db(&*m.get(id_c).unwrap()), &full_c_before);

    let view_b = m.get(id_b).unwrap();
    expect_value(&*view_b, "ka", "va");
    expect_value(&*view_b, "kb", "vb");
    expect_missing(&*view_b, "kc");

    // Add directly onto the rebuilt pending head C (height 4, matching `TestRebase_AddAfterRebase`).
    let mut tx_d = keyed_transaction(&*m.frontier().unwrap(), "kd", "vd");
    let id_d = tx_d.head_id();
    assert_eq!(id_d.height, 4);
    m.add(&mut tx_d).unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id_d);
    expect_value(&*m.frontier().unwrap(), "ka", "va");
    expect_value(&*m.frontier().unwrap(), "kc", "vc");
    expect_value(&*m.frontier().unwrap(), "kd", "vd");

    // Pop D -> C -> B -> A -> error at stable floor (`TestRebase_PopAfterRebase`).
    m.pop().unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id_c);
    m.pop().unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id_b);
    m.pop().unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id_a);
    assert!(m.pop().is_err());
}

/// 1:1 port of Go `TestRebase_RollingCommitBoundedDepth` (`versioned_db_test.go:542-581`)
/// asserting exact `5 - rebaseTo` overlay depth, plus a 25-step rolling commit check.
#[test]
fn test_rebase_rolling_commit_bounded_depth() {
    // Part 1: Exact Go `TestRebase_RollingCommitBoundedDepth` (5 blocks, rebase to 1..=4, depth == 5 - rebaseTo).
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut ids = Vec::with_capacity(5);
        let mut patches = Vec::with_capacity(5);
        for i in 0..5u64 {
            let mut tx = new_mock_transaction(i + 1, &*m.frontier().unwrap());
            let id = tx.head_id();
            m.add(&mut tx).unwrap();
            patches.push(m.get_patch(id).unwrap());
            ids.push(id);
        }

        for rebase_to in 1..=4u64 {
            let new_stable = new_mem_db();
            for p in &patches[..(rebase_to as usize)] {
                apply_patch(&*new_stable, p).unwrap();
            }
            let target_id = ids[(rebase_to - 1) as usize];
            set_frontier(&*new_stable, target_id, &target_id.serialize()).unwrap();
            m.rebase(new_stable).unwrap();

            let frontier_id = get_frontier_identifier(&*m.frontier().unwrap());
            let want_depth = (5 - rebase_to) as usize;
            assert_eq!(
                m.version_overlay_depth(&frontier_id),
                Some(want_depth),
                "after rebase to h{rebase_to}: expected overlay depth {want_depth}"
            );
        }
    }

    // Part 2: 25-step rolling 1-block commit + rebase keeps depth strictly bounded.
    let stable = new_mem_db();
    let m = new_mem_db_manager(Arc::clone(&stable));

    for i in 1..=25u64 {
        let mut tx = keyed_transaction(&*m.frontier().unwrap(), &format!("k{i}"), &format!("v{i}"));
        let id = tx.head_id();
        m.add(&mut tx).unwrap();

        let next_stable = new_mem_db();
        next_stable.apply(&dump_db(&*stable)).unwrap();
        next_stable.apply(&m.get_patch(id).unwrap()).unwrap();
        stable.apply(&m.get_patch(id).unwrap()).unwrap();

        m.rebase(next_stable).unwrap();
        assert_eq!(
            m.version_overlay_depth(&id),
            Some(0),
            "overlay depth at committed stable must be 0 at step {i}"
        );
    }
}

#[test]
fn test_rebase_deletes_in_pending_patch() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();

    let mut t2 = delete_transaction(&*m.frontier().unwrap(), "k1");
    let id2 = t2.head_id();
    m.add(&mut t2).unwrap();

    // Key must already be deleted in pending view BEFORE rebase.
    expect_value(&*m.get(id1).unwrap(), "k1", "v1");
    expect_missing(&*m.get(id2).unwrap(), "k1");

    let new_stable = new_mem_db();
    new_stable.apply(&m.get_patch(id1).unwrap()).unwrap();
    m.rebase(new_stable).unwrap();

    expect_value(&*m.get(id1).unwrap(), "k1", "v1");
    expect_missing(&*m.get(id2).unwrap(), "k1");
}

/// 1:1 port of Go `TestPop_CleansBatchIntermediates` and
/// `TestRebase_LiveBatchIntermediatePreserved` (`versioned_db_test.go:1006-1040,1145-1182`).
#[test]
fn test_pop_cleans_batch_intermediates_and_rebase_preserves_live() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    let id1 = t1.head_id();
    let block1_data = t1.commits[0].serialize().unwrap();
    m.add(&mut t1).unwrap();
    let patch1 = m.get_patch(id1).unwrap();

    let mut batch1 = batched_transaction(&*m.frontier().unwrap(), "b1", "vb1", 3);
    let mid1 = batch1.commits[0].identifier();
    let mid2 = batch1.commits[1].identifier();
    let head = batch1.head_id();
    m.add(&mut batch1).unwrap();

    assert!(m.get(mid1).is_some());
    assert!(m.get(mid2).is_some());
    assert!(m.get(head).is_some());

    // Rebase to id1 preserves live intermediates sharing the rebuilt DB with full DebugDB equality.
    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch1).unwrap();
    set_frontier(&*new_stable, id1, &block1_data).unwrap();
    m.rebase(new_stable).unwrap();

    let db_mid1 = m.get(mid1).expect("live batch intermediate 1 missing");
    let db_mid2 = m.get(mid2).expect("live batch intermediate 2 missing");
    let db_head = m.get(head).expect("live batch head missing");
    let head_dump = debug_db(&*db_head);
    expect_string(&debug_db(&*db_mid1), &head_dump);
    expect_string(&debug_db(&*db_mid2), &head_dump);
    expect_value(&*db_mid1, "b1", "vb1");

    // Pop cleans up head AND both intermediates
    m.pop().unwrap();
    assert!(m.get(mid1).is_none());
    assert!(m.get(mid2).is_none());
    assert!(m.get(head).is_none());
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id1);
}

/// 1:1 port of Go `TestRebase_PoppedBatchIntermediateCleaned`
/// (`versioned_db_test.go:1045-1141`): batch Add -> Pop -> replacement single-block Add -> Rebase.
#[test]
fn test_rebase_popped_batch_intermediate_cleaned() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t0 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t0.head_id();
    let block1_data = t0.commits[0].serialize().unwrap();
    m.add(&mut t0).unwrap();
    let patch1 = m.get_patch(id1).unwrap();

    // Add a 2-commit batch (intermediate h2, head h3), then Pop it.
    let mut batch = batched_transaction(&*m.frontier().unwrap(), "batch", "vbatch", 2);
    let intermediate_id = batch.commits[0].identifier();
    m.add(&mut batch).unwrap();
    m.pop().unwrap();

    // Add a replacement single block at h2 and snapshot its serialized patch bytes.
    let mut t2 = new_mock_transaction(3, &*m.frontier().unwrap());
    let id2 = t2.head_id();
    m.add(&mut t2).unwrap();
    let patch2 = m.get_patch(id2).unwrap();
    let patch2_dump = patch2.dump().to_vec();
    assert!(!patch2_dump.is_empty());

    // Rebase to h1 (commit the base block).
    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch1).unwrap();
    set_frontier(&*new_stable, id1, &block1_data).unwrap();
    m.rebase(new_stable).unwrap();

    // Orphaned intermediate must be gone; replacement block accessible; frontier == id2.
    assert!(
        !m.has_version(&intermediate_id),
        "orphaned intermediate survived Rebase"
    );
    assert!(
        m.get(id2).is_some(),
        "replacement block missing after Rebase"
    );
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id2);

    // Version map holds at most stable + replacement (<= 2).
    assert!(
        m.version_count() <= 2,
        "version map has {} entries, want at most 2 (stable + replacement)",
        m.version_count()
    );

    // Replacement patch survives Rebase byte-for-byte identical.
    let p2_after = m
        .get_patch(id2)
        .expect("replacement patch missing after Rebase");
    assert_eq!(
        p2_after.dump(),
        patch2_dump.as_slice(),
        "replacement patch2 changed across Rebase"
    );
}

#[test]
fn test_rebase_error_cases_and_stopped() {
    let m = new_mem_db_manager(new_mem_db());
    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();

    let stable1 = new_mem_db();
    stable1.apply(&m.get_patch(id1).unwrap()).unwrap();
    m.rebase(stable1).unwrap();

    // Error 1: new stable height below current stable height
    let lower = new_mem_db();
    assert!(m.rebase(lower).is_err());

    // Add pending version at height 2
    let mut t2 = keyed_transaction(&*m.frontier().unwrap(), "k2", "v2");
    let id2 = t2.head_id();
    m.add(&mut t2).unwrap();

    // Error 2: conflicting fork at height 2
    let fork_mgr = new_mem_db_manager(new_mem_db());
    let mut fork_tx1 = keyed_transaction(&*fork_mgr.frontier().unwrap(), "fork1", "vf1");
    fork_mgr.add(&mut fork_tx1).unwrap();
    let mut fork_tx2 = keyed_transaction(&*fork_mgr.frontier().unwrap(), "fork2", "vf2");
    fork_mgr.add(&mut fork_tx2).unwrap();
    let fork2 = fork_mgr.frontier().unwrap();
    assert_eq!(get_frontier_identifier(&*fork2).height, id2.height);
    assert_ne!(get_frontier_identifier(&*fork2).hash, id2.hash);
    assert!(m.rebase(fork2).is_err());

    // Error 3: unknown height above frontier while pending exists
    let future = new_mem_db();
    let future_id = HashHeight::new(Hash::new(b"future"), 10);
    super::store::set_frontier(&*future, future_id, b"data").unwrap();
    assert!(m.rebase(future).is_err());
    // State untouched after errors
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id2);

    // Rebase when all pending are committed succeeds and advances frontier
    let all_committed = new_mem_db();
    all_committed
        .apply(&dump_db(&*m.frontier().unwrap()))
        .unwrap();
    m.rebase(all_committed).unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id2);
    assert!(m.pop().is_err());

    // Error 4: rebase on stopped manager
    m.stop().unwrap();
    let err = m.rebase(new_mem_db()).unwrap_err();
    assert!(err.to_string().contains("can't rebase stopped db"));
}

/// 1:1 port of Go `TestRebase_AllPendingCommitted` (`versioned_db_test.go:1651-1708`):
/// commits 3 pending blocks, asserts `get_patch(stable).is_none()`, `pop().is_err()`,
/// and adds `t4` on top verifying `frontier == id4`.
#[test]
fn test_rebase_all_pending_committed() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t1 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();
    let patch1 = m.get_patch(id1).unwrap();

    let mut t2 = new_mock_transaction(2, &*m.frontier().unwrap());
    let id2 = t2.head_id();
    m.add(&mut t2).unwrap();
    let patch2 = m.get_patch(id2).unwrap();

    let mut t3 = new_mock_transaction(3, &*m.frontier().unwrap());
    let id3 = t3.head_id();
    m.add(&mut t3).unwrap();
    let patch3 = m.get_patch(id3).unwrap();

    // Build a new stable DB that includes all three blocks.
    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch1).unwrap();
    apply_patch(&*new_stable, &patch2).unwrap();
    apply_patch(&*new_stable, &patch3).unwrap();
    set_frontier(&*new_stable, id3, b"block-3").unwrap();

    m.rebase(new_stable).unwrap();

    let frontier = m
        .frontier()
        .expect("Frontier() returned None after rebase with all pending committed");
    assert_eq!(get_frontier_identifier(&*frontier), id3);
    assert!(
        m.pop().is_err(),
        "Pop() should error after rebase with all pending committed"
    );
    assert!(
        m.get_patch(id3).is_none(),
        "GetPatch(stable) must be None after rebase"
    );

    // Add on top of the new stable must succeed.
    let mut t4 = new_mock_transaction(4, &*m.frontier().unwrap());
    let id4 = t4.head_id();
    m.add(&mut t4).unwrap();
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), id4);
}

#[test]
fn test_memdb_manager_add_rechecks_frontier_at_commit() {
    struct BarrierCommit {
        inner: MockCommit,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl Commit for BarrierCommit {
        fn identifier(&self) -> HashHeight {
            self.inner.identifier()
        }
        fn previous(&self) -> HashHeight {
            self.inner.previous()
        }
        fn serialize(&self) -> Result<Vec<u8>, DbError> {
            self.entered.wait();
            self.release.wait();
            self.inner.serialize()
        }
    }

    let m = new_mem_db_manager(new_mem_db());
    let mut tx_slow = keyed_transaction(&*m.frontier().unwrap(), "k", "slow");
    let mut tx_fast = keyed_transaction(&*m.frontier().unwrap(), "k", "fast");
    let fast_id = tx_fast.head_id();

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let slow_id = tx_slow.head_id();
    let slow_prev = tx_slow.commits[0].previous();
    tx_slow.commits = vec![Arc::new(BarrierCommit {
        inner: MockCommit {
            hash: slow_id.hash,
            prev_hash: slow_prev.hash,
            height: slow_id.height,
            changes_hash: Hash::ZERO,
        },
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    })];

    let m_thread = Arc::clone(&m);
    let handle = thread::spawn(move || m_thread.add(&mut tx_slow));

    entered.wait();
    // Fast Add commits while slow Add is paused after early frontier check
    m.add(&mut tx_fast).unwrap();
    release.wait();

    let slow_res = handle.join().unwrap();
    assert!(slow_res.is_err(), "stale concurrent Add must be rejected");
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), fast_id);
    expect_value(&*m.frontier().unwrap(), "k", "fast");
}

#[test]
fn test_leveldb_manager_historical_view_hides_later_keys() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    m.add(&mut t1).unwrap();
    let id1 = get_frontier_identifier(&*m.frontier().unwrap());

    let mut t2 = keyed_transaction(&*m.frontier().unwrap(), "k2", "v2");
    m.add(&mut t2).unwrap();

    let view = m.get(id1).unwrap();
    expect_value(&*view, "k1", "v1");
    expect_missing(&*view, "k2");

    let mut iter = view.new_iterator(b"k");
    let mut keys = Vec::new();
    while iter.next() {
        keys.push(String::from_utf8(iter.key().unwrap().to_vec()).unwrap());
    }
    assert!(iter.error().is_none());
    iter.release();
    assert_eq!(keys, vec!["k1"]);

    m.stop().unwrap();
}

#[test]
fn test_leveldb_manager_pop_invalidates_rollback_caches() {
    let cases = [
        ("within near cache window", 2usize, false),
        (
            "beyond near cache window",
            (MAXIMUM_CACHE_HEIGHT_DIFFERENCE + 1) as usize,
            false,
        ),
        ("read between pops and adds", 3usize, true),
    ];

    for (name, above, read_between) in cases {
        let dir = ScratchDir::new("zenon_db").unwrap();
        let m = new_leveldb_manager(dir.path()).unwrap();

        let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "shared", "at-1");
        m.add(&mut t1).unwrap();
        let identifier = get_frontier_identifier(&*m.frontier().unwrap());

        for i in 1..(above - 1) {
            let mut tk = keyed_transaction(&*m.frontier().unwrap(), &format!("kept-{i}"), "kept");
            m.add(&mut tk).unwrap();
        }
        let mut to1 = keyed_transaction(&*m.frontier().unwrap(), "shared", "old-top-1");
        m.add(&mut to1).unwrap();
        let mut to2 = keyed_transaction(&*m.frontier().unwrap(), "old-top", "old-top");
        m.add(&mut to2).unwrap();
        assert_eq!(
            get_frontier_identifier(&*m.frontier().unwrap()).height,
            identifier.height + above as u64,
            "case {name}"
        );

        // Warm overlay cache
        expect_value(&*m.get(identifier).unwrap(), "shared", "at-1");
        expect_missing(&*m.get(identifier).unwrap(), "old-top");

        m.pop().unwrap();
        m.pop().unwrap();

        if read_between {
            let view = m.get(identifier).unwrap();
            expect_missing(&*view, "old-top");
            expect_value(&*view, "shared", "at-1");
        }

        let mut tn1 = keyed_transaction(&*m.frontier().unwrap(), "new-top-1", "new-top-1");
        m.add(&mut tn1).unwrap();
        let mut tn2 = keyed_transaction(&*m.frontier().unwrap(), "shared", "new-top");
        m.add(&mut tn2).unwrap();

        let view = m.get(identifier).unwrap();
        expect_missing(&*view, "new-top-1");
        expect_missing(&*view, "old-top");
        expect_value(&*view, "shared", "at-1");
        if above > 2 {
            expect_missing(&*view, "kept-1");
        }

        m.stop().unwrap();
    }
}

#[test]
fn test_manager_stop_is_idempotent() {
    // LevelDB manager: stop releases lock so directory can be reopened, second stop is Ok(())
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    m.add(&mut tx).unwrap();
    m.stop().unwrap();

    // Reopening confirms handle & dir lock were released
    let reopened = FjallDb::open(dir.path()).unwrap();
    reopened.close().unwrap();

    // Second stop is idempotent no-op
    m.stop().unwrap();
    assert!(m.frontier().is_none());

    // MemDb manager
    let mm = new_mem_db_manager(new_mem_db());
    let mut tx2 = new_mock_transaction(1, &*mm.frontier().unwrap());
    mm.add(&mut tx2).unwrap();
    mm.stop().unwrap();
    mm.stop().unwrap();
    assert!(mm.frontier().is_none());
}

#[test]
fn test_leveldb_manager_stop_after_failed_close() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let raw = m.raw_handle().unwrap();
    raw.close().unwrap();

    let err = m.stop().unwrap_err();
    assert!(err.is_closed(), "expected Closed, got {err}");
    // Second stop is a no-op returning Ok(())
    m.stop().unwrap();
    assert!(m.frontier().is_none());
}

#[test]
fn test_memdb_manager_stop_during_add() {
    struct BarrierCommit {
        inner: MockCommit,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl Commit for BarrierCommit {
        fn identifier(&self) -> HashHeight {
            self.inner.identifier()
        }
        fn previous(&self) -> HashHeight {
            self.inner.previous()
        }
        fn serialize(&self) -> Result<Vec<u8>, DbError> {
            self.entered.wait();
            self.release.wait();
            self.inner.serialize()
        }
    }

    let m = new_mem_db_manager(new_mem_db());
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));

    let id = tx.head_id();
    let prev = tx.commits[0].previous();
    let bc = Arc::new(BarrierCommit {
        inner: MockCommit {
            hash: id.hash,
            prev_hash: prev.hash,
            height: id.height,
            changes_hash: Hash::ZERO,
        },
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    tx.commits = vec![bc];

    let m_thread = Arc::clone(&m);
    let handle = thread::spawn(move || m_thread.add(&mut tx));

    entered.wait();
    m.stop().unwrap();
    release.wait();

    let add_res = handle.join().unwrap();
    assert!(add_res.is_err());
    assert!(m.frontier().is_none());
    assert!(m.get(id).is_none());
    assert!(m.get_patch(id).is_none());
}

#[test]
fn test_leveldb_manager_add_inverse_read_failure_writes_nothing() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let before = get_frontier_identifier(&*m.frontier().unwrap());

    m.set_rollback_patch_hook(Some(Arc::new(|_, _| {
        Err(DbError::Other("inverse read failure".into()))
    })));
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    let err = m.add(&mut tx).unwrap_err();
    assert!(err.to_string().contains("inverse read failure"));
    assert_eq!(get_frontier_identifier(&*m.frontier().unwrap()), before);

    m.stop().unwrap();
}

#[test]
fn test_leveldb_manager_l2_cache_byte_budget() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut early = [HashHeight::ZERO; 4];
    for (i, slot) in early.iter_mut().enumerate() {
        let mut tx = keyed_transaction(
            &*m.frontier().unwrap(),
            &format!("early-{i}"),
            &format!("val-{i}"),
        );
        m.add(&mut tx).unwrap();
        *slot = get_frontier_identifier(&*m.frontier().unwrap());
    }

    // Warm early[0] inside near window -> l1_cache
    expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
    assert!(m.l1_contains(&early[0]));

    // Advance frontier beyond MAXIMUM_CACHE_HEIGHT_DIFFERENCE
    for i in 0..(MAXIMUM_CACHE_HEIGHT_DIFFERENCE as usize + early.len() + 2) {
        let mut tx = keyed_transaction(
            &*m.frontier().unwrap(),
            &format!("pad-{i:04}"),
            "0123456789abcdef0123456789abcdef",
        );
        m.add(&mut tx).unwrap();
    }

    // Drifted early[0] moves from l1_cache to l2_cache
    expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
    assert!(!m.l1_contains(&early[0]));
    assert!(m.l2_contains(&early[0]));
    let entry_size = m.l2_bytes();
    assert!(entry_size > 0);

    // Budget holds at most two overlays of this size
    let budget = entry_size * 2 + entry_size / 2;
    m.set_l2_max_bytes(budget);
    expect_value(&*m.get(early[1]).unwrap(), "early-1", "val-1");
    assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());

    // Repeated hits must not double-count l2_bytes or falsely evict early[1]
    for _ in 0..5 {
        expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
        assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());
        assert!(m.l2_contains(&early[1]));
    }

    // Advancing frontier grows early[0] in place; l2_bytes stays synchronized
    let mut pe1 = keyed_transaction(
        &*m.frontier().unwrap(),
        "pad-extra-1",
        "0123456789abcdef0123456789abcdef",
    );
    m.add(&mut pe1).unwrap();
    let mut pe2 = keyed_transaction(
        &*m.frontier().unwrap(),
        "pad-extra-2",
        "0123456789abcdef0123456789abcdef",
    );
    m.add(&mut pe2).unwrap();
    for _ in 0..3 {
        expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
        assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());
    }

    // Touch early[1] so early[0] is oldest; adding early[2] evicts early[0]
    expect_value(&*m.get(early[1]).unwrap(), "early-1", "val-1");
    expect_value(&*m.get(early[2]).unwrap(), "early-2", "val-2");
    assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());
    assert!(m.l2_bytes() <= budget);
    assert!(!m.l2_contains(&early[0]));

    // Overgrown entry exceeding max_bytes is evicted cleanly
    let early1_size = m.l2_entry_size(&early[1]).unwrap();
    m.set_l2_max_bytes(early1_size + 16);
    for i in 1..=2 {
        let mut g = keyed_transaction(
            &*m.frontier().unwrap(),
            &format!("grow-past-budget-{i}"),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        );
        m.add(&mut g).unwrap();
    }
    expect_value(&*m.get(early[1]).unwrap(), "early-1", "val-1");
    assert!(!m.l2_contains(&early[1]));
    assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());

    // Single overlay exceeding max_bytes is not cached, while returning exact view
    m.l2_purge();
    assert_eq!(m.l2_bytes(), 0);
    m.set_l2_max_bytes(entry_size / 2);
    expect_value(&*m.get(early[3]).unwrap(), "early-3", "val-3");
    expect_missing(&*m.get(early[3]).unwrap(), "pad-0000");
    assert_eq!(m.l2_len(), 0);
    assert_eq!(m.l2_bytes(), 0);

    // Restoring budget caches early[3], and Pop resets l2_bytes to 0
    m.set_l2_max_bytes(L2_CACHE_MAX_BYTES);
    expect_value(&*m.get(early[3]).unwrap(), "early-3", "val-3");
    assert!(m.l2_bytes() > 0);
    m.pop().unwrap();
    assert_eq!(m.l2_len(), 0);
    assert_eq!(m.l2_bytes(), 0);

    m.stop().unwrap();
}

#[test]
fn test_leveldb_manager_l2_cache_interrupted_replay_keeps_accounting_consistent() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut early = [HashHeight::ZERO; 2];
    for (i, slot) in early.iter_mut().enumerate() {
        let mut tx = keyed_transaction(
            &*m.frontier().unwrap(),
            &format!("early-{i}"),
            &format!("val-{i}"),
        );
        m.add(&mut tx).unwrap();
        *slot = get_frontier_identifier(&*m.frontier().unwrap());
    }
    for i in 0..(MAXIMUM_CACHE_HEIGHT_DIFFERENCE as usize + early.len() + 2) {
        let mut tx = keyed_transaction(
            &*m.frontier().unwrap(),
            &format!("pad-{i:04}"),
            "0123456789abcdef0123456789abcdef",
        );
        m.add(&mut tx).unwrap();
    }

    expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
    expect_value(&*m.get(early[1]).unwrap(), "early-1", "val-1");
    assert!(m.l2_contains(&early[0]));
    assert!(m.l2_contains(&early[1]));

    let mut s1 = keyed_transaction(
        &*m.frontier().unwrap(),
        "step-1",
        "0123456789abcdef0123456789abcdef",
    );
    m.add(&mut s1).unwrap();
    let mut s2 = keyed_transaction(
        &*m.frontier().unwrap(),
        "step-2",
        "0123456789abcdef0123456789abcdef",
    );
    m.add(&mut s2).unwrap();

    let frontier_height = get_frontier_identifier(&*m.frontier().unwrap()).height;
    let bad_key = join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(frontier_height)]);
    let raw = m.raw_handle().unwrap();
    let saved = raw.get(&bad_key).unwrap();
    raw.put(&bad_key, b"corrupt-rollback-payload").unwrap();

    let m_ref = Arc::clone(&m);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _ = m_ref.get(early[0]);
    }))
    .is_err();
    assert!(panicked, "expected corrupted rollback record to panic");

    raw.put(&bad_key, &saved).unwrap();
    assert!(!m.l2_contains(&early[0]));
    assert!(m.l2_contains(&early[1]));
    assert_eq!(m.l2_bytes(), m.l2_resident_actual_bytes());

    expect_value(&*m.get(early[0]).unwrap(), "early-0", "val-0");
    m.pop().unwrap();
    assert_eq!(m.l2_len(), 0);
    assert_eq!(m.l2_bytes(), 0);

    m.stop().unwrap();
}

// ============================================================================
// 8. Fjall-specific tests: multi-chunk bidirectional iteration, full_delete, &self compact()
// ============================================================================

#[test]
fn test_fjall_iterator_multichunk_bidirectional_and_full_delete() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let (wrapped, raw) = new_leveldb(dir.path()).unwrap();

    // Insert 600 keys (> 2 * ITER_CHUNK_SIZE=256) under prefix 0xAA, plus outside-prefix keys
    wrapped.put(&[0xA9, 0x00], b"before").unwrap();
    for i in 0u16..600 {
        let mut k = vec![0xAA];
        k.extend_from_slice(&i.to_be_bytes());
        wrapped.put(&k, &i.to_be_bytes()).unwrap();
    }
    wrapped.put(&[0xAB, 0x00], b"after").unwrap();

    // Forward scan verifies all 600 in order
    let mut fwd = wrapped.new_iterator(&[0xAA]);
    let mut fwd_count = 0u16;
    while fwd.next() {
        let k = fwd.key().unwrap();
        let expected_idx = u16::from_be_bytes([k[1], k[2]]);
        assert_eq!(expected_idx, fwd_count);
        fwd_count += 1;
    }
    assert!(fwd.error().is_none());
    assert_eq!(fwd_count, 600);
    fwd.release();

    // Reverse scan (last + prev) verifies all 600 in descending order
    let mut rev = wrapped.new_iterator(&[0xAA]);
    assert!(rev.last());
    let mut rev_expected = 599u16;
    loop {
        let k = rev.key().unwrap();
        let idx = u16::from_be_bytes([k[1], k[2]]);
        assert_eq!(idx, rev_expected);
        if rev_expected == 0 {
            assert!(!rev.prev());
            break;
        }
        rev_expected -= 1;
        assert!(rev.prev());
    }
    assert!(rev.error().is_none());
    rev.release();

    // Mixed direction switch: next -> next -> prev -> next
    let mut mix = wrapped.new_iterator(&[0xAA]);
    assert!(mix.next());
    assert_eq!(mix.key().unwrap(), &[0xAA, 0, 0]);
    assert!(mix.next());
    assert_eq!(mix.key().unwrap(), &[0xAA, 0, 1]);
    assert!(mix.prev());
    assert_eq!(mix.key().unwrap(), &[0xAA, 0, 0]);
    assert!(mix.next());
    assert_eq!(mix.key().unwrap(), &[0xAA, 0, 1]);
    mix.release();

    // Full delete physically removes keys vs tombstone mode writing []
    let full_del_db = new_leveldb_wrapper_with_full_delete(Arc::clone(&raw));
    full_del_db.delete(&[0xAA, 0, 0]).unwrap();
    assert!(!raw.has(&[0xAA, 0, 0]).unwrap());

    let tomb_db = new_leveldb_wrapper(Arc::clone(&raw));
    tomb_db.delete(&[0xAA, 0, 1]).unwrap();
    assert!(raw.has(&[0xAA, 0, 1]).unwrap());
    assert_eq!(raw.get(&[0xAA, 0, 1]).unwrap(), Vec::<u8>::new());
    assert!(!tomb_db.has(&[0xAA, 0, 1]).unwrap());

    // Compact via &self
    raw.compact().unwrap();
    raw.close().unwrap();
    assert!(raw.compact().unwrap_err().is_closed());
}

#[test]
fn test_ldb_manager_compact_and_disable_not_found() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m: Arc<LdbManager> = new_leveldb_manager(dir.path()).unwrap();

    for i in 0..10 {
        let mut tx = keyed_transaction(&*m.frontier().unwrap(), &format!("k{i}"), &format!("v{i}"));
        m.add(&mut tx).unwrap();
    }

    // &self compact succeeds and preserves data
    m.compact().unwrap();
    expect_value(&*m.frontier().unwrap(), "k9", "v9");

    // DisableNotFound returns empty Vec instead of NotFound
    let dnf = super::disable_notfound::disable_not_found(m.frontier().unwrap());
    assert_eq!(dnf.get(b"missing-key").unwrap(), Vec::<u8>::new());
    assert_eq!(dnf.get(b"k9").unwrap(), b"v9".to_vec());

    m.stop().unwrap();
    assert!(m.compact().unwrap_err().is_closed());
}

// ============================================================================
// 9. Reviewer-2 Regression Tests (#26 Findings 1, 2, 4, 5)
// ============================================================================

#[test]
fn test_fjall_write_batch_atomicity_and_snapshot_immutability() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::leveldb::WriteBatch;

    const NUM_KEYS: usize = 64;
    const NUM_GENERATIONS: u64 = 120;

    let dir = ScratchDir::new("zenon_db").unwrap();
    let db = FjallDb::open(dir.path()).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(5));

    let writer_db = Arc::clone(&db);
    let writer_done = Arc::clone(&done);
    let writer_start = Arc::clone(&start);
    let writer = thread::spawn(move || {
        writer_start.wait();
        for gen_id in 1..=NUM_GENERATIONS {
            let mut batch = WriteBatch::new();
            let val = gen_id.to_be_bytes().to_vec();
            for k in 0..NUM_KEYS {
                batch.put(format!("k_{k:02}").into_bytes(), val.clone());
            }
            // Alternate buffered and fsynced commits to cover both durability paths.
            writer_db.write_batch(&batch, gen_id % 10 == 0).unwrap();
        }
        writer_done.store(true, Ordering::Release);
    });

    let mut readers = Vec::new();
    for reader_id in 0..4usize {
        let rdb = Arc::clone(&db);
        let rdone = Arc::clone(&done);
        let rstart = Arc::clone(&start);
        readers.push(thread::spawn(move || {
            rstart.wait();
            let mut iterations = 0usize;
            while !rdone.load(Ordering::Acquire) || iterations < 50 {
                iterations += 1;

                // 1. Snapshot atomicity + immutability across two reads and an iterator scan
                let snap = rdb.snapshot().unwrap();
                let mut pass1: Vec<Option<u64>> = Vec::with_capacity(NUM_KEYS);
                for k in 0..NUM_KEYS {
                    let key = format!("k_{k:02}");
                    match snap.get(key.as_bytes()) {
                        Ok(bytes) => {
                            let arr: [u8; 8] = bytes.try_into().unwrap();
                            pass1.push(Some(u64::from_be_bytes(arr)));
                        }
                        Err(DbError::NotFound) => pass1.push(None),
                        Err(e) => panic!("unexpected snapshot error: {e}"),
                    }
                }
                let expected = pass1[0];
                for (k, val) in pass1.iter().enumerate() {
                    assert_eq!(
                        *val, expected,
                        "torn batch in snapshot on reader {reader_id}: k_00={expected:?}, k_{k:02}={val:?}"
                    );
                }

                // Yield to let writer advance further, then re-read the SAME snapshot
                thread::yield_now();
                for (k, prev) in pass1.iter().enumerate() {
                    let key = format!("k_{k:02}");
                    let got = match snap.get(key.as_bytes()) {
                        Ok(bytes) => Some(u64::from_be_bytes(bytes.try_into().unwrap())),
                        Err(DbError::NotFound) => None,
                        Err(e) => panic!("unexpected snapshot error on pass 2: {e}"),
                    };
                    assert_eq!(
                        got, *prev,
                        "snapshot mutated between reads on reader {reader_id} for {key}: {prev:?} -> {got:?}"
                    );
                }

                // Iterator over the same snapshot must see identical atomic generation
                let mut iter = snap.new_raw_iterator(b"k_");
                let mut seen = 0usize;
                while iter.next() {
                    let arr: [u8; 8] = iter.value().unwrap().try_into().unwrap();
                    assert_eq!(Some(u64::from_be_bytes(arr)), expected);
                    seen += 1;
                }
                assert!(iter.error().is_none());
                iter.release();
                assert_eq!(seen, if expected.is_some() { NUM_KEYS } else { 0 });

                // 2. Direct point reads (`get`/`has`) pinned to visible_seqno never fail or see partial data
                let probe_key = format!("k_{:02}", (iterations + reader_id) % NUM_KEYS);
                if rdb.has(probe_key.as_bytes()).unwrap() {
                    let bytes = rdb.get(probe_key.as_bytes()).unwrap();
                    let g = u64::from_be_bytes(bytes.try_into().unwrap());
                    assert!((1..=NUM_GENERATIONS).contains(&g));
                }
            }
        }));
    }

    writer.join().unwrap();
    for r in readers {
        r.join().unwrap();
    }

    // Final state must contain generation NUM_GENERATIONS across all keys.
    let final_snap = db.snapshot().unwrap();
    for k in 0..NUM_KEYS {
        let bytes = final_snap.get(format!("k_{k:02}").as_bytes()).unwrap();
        assert_eq!(
            u64::from_be_bytes(bytes.try_into().unwrap()),
            NUM_GENERATIONS
        );
    }
    db.close().unwrap();
}

#[test]
fn test_fjall_and_ldb_manager_exclusive_lock() {
    // 1. Raw FjallDb exclusive LOCK enforcement
    let dir1 = ScratchDir::new("zenon_db").unwrap();
    let db1 = FjallDb::open(dir1.path()).unwrap();
    let err = match FjallDb::open(dir1.path()) {
        Ok(_) => panic!("second FjallDb::open on locked dir must fail"),
        Err(e) => e,
    };
    assert!(
        err.to_string().to_lowercase().contains("locked"),
        "expected lock error, got: {err}"
    );
    db1.close().unwrap();

    // After close(), LOCK is released and reopen succeeds.
    let db1_reopened = FjallDb::open(dir1.path()).unwrap();
    db1_reopened.close().unwrap();

    // 2. LdbManager exclusive LOCK enforcement
    let dir2 = ScratchDir::new("zenon_db").unwrap();
    let mgr1 = new_leveldb_manager(dir2.path()).unwrap();
    let err = match new_leveldb_manager(dir2.path()) {
        Ok(_) => panic!("second LdbManager::open on locked dir must fail"),
        Err(e) => e,
    };
    assert!(
        err.to_string().to_lowercase().contains("locked"),
        "expected lock error, got: {err}"
    );
    mgr1.stop().unwrap();

    // After stop(), LOCK is released and reopen succeeds.
    let mgr2 = new_leveldb_manager(dir2.path()).unwrap();
    mgr2.stop().unwrap();
}

fn assert_iterator_soi_eoi_reversal(db: &dyn Db, prefix: &[u8], expected_live_keys: &[Vec<u8>]) {
    assert!(!expected_live_keys.is_empty());

    let mut it = db.new_iterator(prefix);

    // At initial SOI: prev() returns false and stays at SOI; next() recovers first key.
    assert!(it.key().is_none());
    assert!(it.value().is_none());
    assert!(!it.prev());
    assert!(it.key().is_none());
    assert!(it.value().is_none());

    // Walk forward through all keys until EOI.
    let mut fwd = Vec::new();
    while it.next() {
        fwd.push(it.key().unwrap().to_vec());
    }
    assert_eq!(fwd, expected_live_keys);
    assert!(it.key().is_none());
    assert!(it.value().is_none());
    // Repeated next() at EOI remains false.
    assert!(!it.next());
    assert!(it.key().is_none());

    // Reversal from EOI: prev() recovers last live key, then walks backward to SOI.
    let mut rev = Vec::new();
    while it.prev() {
        rev.push(it.key().unwrap().to_vec());
    }
    let mut expected_rev = expected_live_keys.to_vec();
    expected_rev.reverse();
    assert_eq!(rev, expected_rev);
    assert!(it.key().is_none());
    assert!(it.value().is_none());
    // Repeated prev() at SOI remains false.
    assert!(!it.prev());
    assert!(it.key().is_none());

    // Reversal from SOI: next() recovers first live key.
    assert!(it.next());
    assert_eq!(it.key().unwrap(), expected_live_keys[0].as_slice());

    // Jump to last(), walk past SOI, recover first key via next().
    assert!(it.last());
    assert_eq!(
        it.key().unwrap(),
        expected_live_keys.last().unwrap().as_slice()
    );
    let mut count = 1usize;
    while it.prev() {
        count += 1;
    }
    assert_eq!(count, expected_live_keys.len());
    assert!(it.key().is_none());
    assert!(it.next());
    assert_eq!(it.key().unwrap(), expected_live_keys[0].as_slice());

    assert!(it.error().is_none());
    it.release();
    assert!(!it.next());
    assert!(!it.prev());
    assert!(!it.last());
    assert!(it.key().is_none());
    assert!(it.value().is_none());
}

fn assert_empty_iterator_boundaries(db: &dyn Db, prefix: &[u8]) {
    let mut it = db.new_iterator(prefix);
    assert!(!it.prev());
    assert!(!it.next());
    assert!(!it.prev());
    assert!(!it.last());
    assert!(!it.prev());
    assert!(!it.next());
    assert!(it.key().is_none());
    assert!(it.value().is_none());
    assert!(it.error().is_none());
    it.release();
}

#[test]
fn test_iterator_soi_eoi_reversal_parity_memdb_and_fjall() {
    // 1. MemDb with tombstones at both boundaries
    let mem = new_mem_db();
    assert_empty_iterator_boundaries(&*mem, b"p");
    mem.put(b"p0", b"del-first").unwrap();
    mem.put(b"p1", b"v1").unwrap();
    mem.put(b"p2", b"v2").unwrap();
    mem.put(b"p3", b"v3").unwrap();
    mem.put(b"p4", b"del-last").unwrap();
    mem.delete(b"p0").unwrap();
    mem.delete(b"p4").unwrap();
    assert_iterator_soi_eoi_reversal(
        &*mem,
        b"p",
        &[b"p1".to_vec(), b"p2".to_vec(), b"p3".to_vec()],
    );

    // 2. FjallDb small set with tombstones at both boundaries
    let dir_small = ScratchDir::new("zenon_db").unwrap();
    let (fj_small, raw_small) = new_leveldb(dir_small.path()).unwrap();
    assert_empty_iterator_boundaries(&*fj_small, b"p");
    fj_small.put(b"p0", b"del-first").unwrap();
    fj_small.put(b"p1", b"v1").unwrap();
    fj_small.put(b"p2", b"v2").unwrap();
    fj_small.put(b"p3", b"v3").unwrap();
    fj_small.put(b"p4", b"del-last").unwrap();
    fj_small.delete(b"p0").unwrap();
    fj_small.delete(b"p4").unwrap();
    assert_iterator_soi_eoi_reversal(
        &*fj_small,
        b"p",
        &[b"p1".to_vec(), b"p2".to_vec(), b"p3".to_vec()],
    );
    raw_small.close().unwrap();

    // 3. FjallDb exact chunk boundary (256 live keys = ITER_CHUNK_SIZE)
    let dir_exact = ScratchDir::new("zenon_db").unwrap();
    let (fj_exact, raw_exact) = new_leveldb(dir_exact.path()).unwrap();
    let mut keys_256 = Vec::with_capacity(256);
    for i in 0u16..256 {
        let mut k = vec![0x55];
        k.extend_from_slice(&i.to_be_bytes());
        fj_exact.put(&k, &i.to_be_bytes()).unwrap();
        keys_256.push(k);
    }
    assert_iterator_soi_eoi_reversal(&*fj_exact, &[0x55], &keys_256);
    raw_exact.close().unwrap();

    // 4. FjallDb multi-chunk (> 256 keys) with tombstones at both ends
    let dir_multi = ScratchDir::new("zenon_db").unwrap();
    let (fj_multi, raw_multi) = new_leveldb(dir_multi.path()).unwrap();
    fj_multi.put(&[0x66, 0x00, 0x00], b"tomb-start").unwrap();
    fj_multi.delete(&[0x66, 0x00, 0x00]).unwrap();
    let mut keys_300 = Vec::with_capacity(300);
    for i in 1u16..=300 {
        let mut k = vec![0x66];
        k.extend_from_slice(&i.to_be_bytes());
        fj_multi.put(&k, &i.to_be_bytes()).unwrap();
        keys_300.push(k);
    }
    fj_multi.put(&[0x66, 0xFF, 0xFF], b"tomb-end").unwrap();
    fj_multi.delete(&[0x66, 0xFF, 0xFF]).unwrap();
    assert_iterator_soi_eoi_reversal(&*fj_multi, &[0x66], &keys_300);
    raw_multi.close().unwrap();
}

#[test]
fn test_fjall_compact_flushes_active_memtable_and_deletes() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let raw = FjallDb::open(dir.path()).unwrap();
    let db = new_leveldb_wrapper_with_full_delete(Arc::clone(&raw));

    // Small writes + physical deletes sit entirely in the active memtable.
    for i in 0u32..50 {
        db.put(&format!("k_{i:02}").into_bytes(), &i.to_be_bytes())
            .unwrap();
    }
    // Hold an MVCC snapshot from BEFORE the deletes across compaction to prove both
    // snapshot isolation AND zero tombstone resurrection on last-level major_compact().
    let pre_delete_snap = raw.snapshot().unwrap();
    for i in 0u32..25 {
        db.delete(&format!("k_{i:02}").into_bytes()).unwrap();
    }
    assert_eq!(
        raw.table_count(),
        0,
        "precondition: writes should still reside in the active memtable before compact()"
    );

    // compact() must rotate/flush active memtable before major_compact() without resurrecting
    // physically deleted keys (even with an active pre-delete MVCC snapshot).
    raw.compact().unwrap();
    assert!(
        raw.table_count() > 0,
        "compact() must flush active memtable to SST tables before major_compact()"
    );

    // Pre-delete snapshot still sees all 50 keys.
    for i in 0u32..50 {
        let mut expected = vec![0u8];
        expected.extend_from_slice(&i.to_be_bytes());
        assert_eq!(
            pre_delete_snap
                .get(&format!("k_{i:02}").into_bytes())
                .unwrap(),
            expected
        );
    }
    drop(pre_delete_snap);

    for i in 0u32..25 {
        assert!(!raw.has(&format!("k_{i:02}").into_bytes()).unwrap());
        assert!(!db.has(&format!("k_{i:02}").into_bytes()).unwrap());
    }
    for i in 25u32..50 {
        assert_eq!(
            db.get(&format!("k_{i:02}").into_bytes()).unwrap(),
            i.to_be_bytes().to_vec()
        );
    }
    raw.close().unwrap();

    // Reopen and confirm post-compaction persisted state matches.
    let raw2 = FjallDb::open(dir.path()).unwrap();
    let db2 = new_leveldb_wrapper_with_full_delete(Arc::clone(&raw2));
    for i in 0u32..25 {
        assert!(!db2.has(&format!("k_{i:02}").into_bytes()).unwrap());
    }
    for i in 25u32..50 {
        assert_eq!(
            db2.get(&format!("k_{i:02}").into_bytes()).unwrap(),
            i.to_be_bytes().to_vec()
        );
    }
    raw2.close().unwrap();
}

// ============================================================================
// 8. Remaining Go DB parity tests (M5) & Phase 1 Gate regressions (H1, M2, L7)
// ============================================================================

#[derive(Default)]
struct PatchRecorder {
    puts: Vec<(Vec<u8>, Vec<u8>)>,
}

impl PatchReplayer for PatchRecorder {
    fn put(&mut self, key: &[u8], value: &[u8]) {
        self.puts.push((key.to_vec(), value.to_vec()));
    }

    fn delete(&mut self, _key: &[u8]) {}
}

/// 1:1 port of Go `TestLevelDBManagerMetadataWriteIsSynced` (`metadata_test.go:130-148`).
#[test]
fn test_leveldb_manager_metadata_write_is_synced() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let raw = m.raw_handle().unwrap();

    let before = raw.sync_batch_count();
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());
    m.add(&mut tx).unwrap();
    assert_eq!(
        raw.sync_batch_count(),
        before,
        "control: an unsynced Add must not sync the journal"
    );

    m.put_metadata(b"key", b"value").unwrap();
    assert_eq!(
        raw.sync_batch_count(),
        before + 1,
        "PutMetadata returned without syncing the journal"
    );

    m.stop().unwrap();
}

/// Port of Go `TestPatchDumpBaselineIsIndependentOfLaterMutation`
/// (`versioned_db_clone_test.go:61-90`).
///
/// In Rust, `Patch::dump(&self) -> &[u8]` returns an immutable slice and `get_patch` returns
/// an owned clone, preventing Go's buffer-aliasing footgun at compile time; this test pins
/// both baseline immutability and tamper detection.
#[test]
fn test_patch_dump_baseline_is_independent_of_later_mutation() {
    let m = new_mem_db_manager(new_mem_db());
    let mut t1 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();

    let patch = m.get_patch(id1).unwrap();
    let copied = patch.dump().to_vec();
    let expected_hex = encode_hex(patch.dump());
    assert!(!copied.is_empty(), "patch has no bytes to compare");

    // Mutating a cloned Patch must never affect the manager's stored patch or baselines.
    let mut mutated_patch = patch.clone();
    mutated_patch.put(b"extra", b"mutation");
    assert_eq!(m.get_patch(id1).unwrap().dump(), copied.as_slice());
    assert_eq!(encode_hex(m.get_patch(id1).unwrap().dump()), expected_hex);
    assert_ne!(mutated_patch.dump(), copied.as_slice());

    // Flipping a serialized byte in an independent buffer must be detected by both baselines.
    let mut altered = copied.clone();
    altered[0] ^= 0xff;
    assert_eq!(altered[0], copied[0] ^ 0xff);
    assert_eq!(encode_hex(&copied), expected_hex);
    assert_ne!(copied, altered);
    assert_ne!(encode_hex(&altered), expected_hex);
}

/// 1:1 port of Go `TestRebase_InterleavedAddCommitBoundedDepth`
/// (`versioned_db_test.go:718-874`).
#[test]
fn test_rebase_interleaved_add_commit_bounded_depth() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t1 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();
    let patch1 = m.get_patch(id1).unwrap();

    let mut t2 = new_mock_transaction(2, &*m.frontier().unwrap());
    let id2 = t2.head_id();
    m.add(&mut t2).unwrap();
    let patch2 = m.get_patch(id2).unwrap();

    let mut committed_prefix = vec![patch1.clone()];
    let mut committed_ids = vec![id1];
    let mut pending_patch: Patch;

    // One-time Pop assertion: pending-only writes visible before Pop and absent after Pop.
    {
        let stable_db = new_mem_db();
        apply_patch(&*stable_db, &patch1).unwrap();
        set_frontier(&*stable_db, id1, &id1.serialize()).unwrap();
        m.rebase(stable_db).unwrap();

        let mut committed_pr = PatchRecorder::default();
        patch1.replay(&mut committed_pr);
        let committed_keys: HashSet<Vec<u8>> =
            committed_pr.puts.into_iter().map(|(k, _)| k).collect();

        let mut pending_pr = PatchRecorder::default();
        patch2.replay(&mut pending_pr);

        let frontier = m.frontier().unwrap();
        for (k, v) in &pending_pr.puts {
            if committed_keys.contains(k) {
                continue;
            }
            let got = frontier
                .get(k)
                .expect("pending-only key missing before Pop");
            assert_eq!(got, *v, "pending-only key value mismatch before Pop");
        }

        m.pop().unwrap();
        let popped_view = m.frontier().unwrap();
        for (k, _) in &pending_pr.puts {
            if committed_keys.contains(k) {
                continue;
            }
            assert!(
                !popped_view.has(k).unwrap(),
                "pending-only key still present after Pop"
            );
        }

        let mut tx = new_mock_transaction(50, &*m.frontier().unwrap());
        let tx_id = tx.head_id();
        m.add(&mut tx).unwrap();
        pending_patch = m.get_patch(tx_id).unwrap();
    }

    for cycle in 0..5u64 {
        let rebase_to = *committed_ids.last().unwrap();
        let stable_db = new_mem_db();
        for p in &committed_prefix {
            apply_patch(&*stable_db, p).unwrap();
        }
        set_frontier(&*stable_db, rebase_to, &rebase_to.serialize()).unwrap();

        m.rebase(stable_db).unwrap();

        let frontier_id = get_frontier_identifier(&*m.frontier().unwrap());
        let depth = m.version_overlay_depth(&frontier_id).unwrap();
        assert_eq!(
            depth, 1,
            "cycle {cycle}: overlay depth = {depth}, want 1 (unbounded growth)"
        );

        let mut pr = PatchRecorder::default();
        committed_prefix.last().unwrap().replay(&mut pr);
        let mut pending_pr = PatchRecorder::default();
        pending_patch.replay(&mut pending_pr);
        let pending_keys: HashSet<Vec<u8>> = pending_pr.puts.into_iter().map(|(k, _)| k).collect();

        let frontier = m.frontier().unwrap();
        let mut checked = 0usize;
        for (k, v) in &pr.puts {
            if pending_keys.contains(k) {
                continue;
            }
            let val = frontier
                .get(k)
                .expect("committed key missing from frontier");
            assert_eq!(val, *v, "cycle {cycle}: committed key value mismatch");
            checked += 1;
            if checked >= 2 {
                break;
            }
        }
        assert!(
            checked > 0,
            "cycle {cycle}: no non-overlapping committed keys to verify"
        );

        let pending_id = get_frontier_identifier(&*m.frontier().unwrap());
        let mut tx = new_mock_transaction(100 + cycle, &*m.frontier().unwrap());
        let new_id = tx.head_id();
        m.add(&mut tx).unwrap();
        let new_patch = m.get_patch(new_id).unwrap();

        committed_prefix.push(pending_patch);
        committed_ids.push(pending_id);
        pending_patch = new_patch;
    }
}

/// 1:1 port of Go `TestRebase_NonEmptyWritesAndDeletes` (`versioned_db_test.go:879-1001`).
#[test]
fn test_rebase_non_empty_writes_and_deletes() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
    let id_a = t_a.head_id();
    let block_a_data = t_a.commits[0].serialize().unwrap();
    m.add(&mut t_a).unwrap();
    let patch_a = m.get_patch(id_a).unwrap();

    let mut pr = PatchRecorder::default();
    patch_a.replay(&mut pr);
    assert!(pr.puts.len() >= 2, "need at least 2 puts in patch A");
    let (key_to_delete, val_to_delete) = pr.puts[0].clone();
    let (key_to_keep, val_to_keep) = pr.puts[1].clone();

    let db_b = m.frontier().unwrap();
    db_b.delete(&key_to_delete).unwrap();
    let new_key = b"new-key-from-B";
    let new_val = b"value-B";
    db_b.put(new_key, new_val).unwrap();
    let changes_b = db_b.changes().unwrap();

    let frontier = get_frontier_identifier(&*m.frontier().unwrap());
    let ch_b = patch_hash(&changes_b);
    let commit_b = Arc::new(MockCommit {
        hash: Hash::new(ch_b.bytes()),
        prev_hash: frontier.hash,
        height: frontier.height + 1,
        changes_hash: ch_b,
    });
    let id_b = commit_b.identifier();
    let mut tx_b = MockTransaction {
        patch: Some(changes_b),
        commits: vec![commit_b],
    };
    m.add(&mut tx_b).unwrap();

    // Pre-rebase check
    let db_before = m.get(id_b).unwrap();
    assert!(db_before.get(&key_to_delete).unwrap_err().is_not_found());
    assert_eq!(db_before.get(&key_to_keep).unwrap(), val_to_keep);
    assert_eq!(db_before.get(new_key).unwrap(), new_val);

    // Rebase to height 1 (commit A)
    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch_a).unwrap();
    set_frontier(&*new_stable, id_a, &block_a_data).unwrap();
    m.rebase(new_stable).unwrap();

    // 1. Pending-suffix effects survive rebase
    let db_after = m.get(id_b).unwrap();
    assert!(db_after.get(&key_to_delete).unwrap_err().is_not_found());
    assert_eq!(db_after.get(new_key).unwrap(), new_val);

    // 2. Stable-floor state preserved byte-for-byte
    assert_eq!(db_after.get(&key_to_keep).unwrap(), val_to_keep);

    // 3. Pop B restores stable-floor state completely
    m.pop().unwrap();
    let db_popped = m.frontier().unwrap();
    assert_eq!(db_popped.get(&key_to_delete).unwrap(), val_to_delete);
    assert!(db_popped.get(new_key).unwrap_err().is_not_found());

    // 4. Replacement insertion at height 2 sees stable-floor state
    let mut t_c = new_mock_transaction(3, &*m.frontier().unwrap());
    let id_c = t_c.head_id();
    m.add(&mut t_c).unwrap();
    assert_eq!(id_c.height, 2);
    assert_eq!(
        m.get(id_c).unwrap().get(&key_to_delete).unwrap(),
        val_to_delete
    );
}

/// 1:1 port of Go `TestRebase_RepeatedReplacementBatches` (`versioned_db_test.go:1187-1294`).
#[test]
fn test_rebase_repeated_replacement_batches() {
    let m = new_mem_db_manager(new_mem_db());

    let mut t0 = new_mock_transaction(1, &*m.frontier().unwrap());
    let id1 = t0.head_id();
    let block1_data = t0.commits[0].serialize().unwrap();
    m.add(&mut t0).unwrap();
    let patch1 = m.get_patch(id1).unwrap();

    let mut pr = PatchRecorder::default();
    patch1.replay(&mut pr);
    assert!(!pr.puts.is_empty(), "stable-floor patch has no puts");
    let (floor_key, floor_val) = pr.puts[0].clone();

    let mut batch1 = batched_transaction(&*m.frontier().unwrap(), "batch1", "val1", 2);
    let intermediate1_id = batch1.commits[0].identifier();
    let head1_id = batch1.commits[1].identifier();
    m.add(&mut batch1).unwrap();
    m.pop().unwrap();

    let mut batch_a = batched_transaction(&*m.frontier().unwrap(), "batchA", "valA", 2);
    let intermediate_a_id = batch_a.commits[0].identifier();
    let head_a_id = batch_a.commits[1].identifier();
    m.add(&mut batch_a).unwrap();
    m.pop().unwrap();

    let mut batch_b = batched_transaction(&*m.frontier().unwrap(), "batchB", "valB", 2);
    let intermediate_b_id = batch_b.commits[0].identifier();
    let head_b_id = batch_b.commits[1].identifier();
    m.add(&mut batch_b).unwrap();

    let new_stable = new_mem_db();
    apply_patch(&*new_stable, &patch1).unwrap();
    set_frontier(&*new_stable, id1, &block1_data).unwrap();
    m.rebase(new_stable).unwrap();

    assert!(
        !m.has_version(&intermediate1_id),
        "orphaned intermediate from batch 1 survived Rebase"
    );
    assert!(
        !m.has_version(&intermediate_a_id),
        "orphaned intermediate from batch A survived Rebase"
    );
    assert!(m.get_patch(intermediate1_id).is_none());
    assert!(m.get_patch(head1_id).is_none());
    assert!(m.get_patch(intermediate_a_id).is_none());
    assert!(m.get_patch(head_a_id).is_none());

    assert!(
        m.version_count() <= 3,
        "version map has {} entries, want at most 3 (stable + 2 live batch)",
        m.version_count()
    );

    let frontier_id = get_frontier_identifier(&*m.frontier().unwrap());
    assert_eq!(m.version_overlay_depth(&frontier_id), Some(1));

    assert!(m.get(intermediate_b_id).is_some());
    assert!(m.get(head_b_id).is_some());
    assert_eq!(m.frontier().unwrap().get(&floor_key).unwrap(), floor_val);
}

/// 1:1 port of Go `TestRebase_Table` (`versioned_db_test.go:1375-1647`).
///
/// Covers all 8 runtime-possible sub-tests (sub-test 9 "rebase nil stable DB" is prevented
/// statically by Rust's non-null `Arc<dyn Db>` parameter).
#[test]
fn test_rebase_table() {
    // 1. nothing pending, rebase to h1
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        let id_a = t_a.head_id();
        m.add(&mut t_a).unwrap();
        let patch_a = m.get_patch(id_a).unwrap();
        m.pop().unwrap();

        let new_stable = new_mem_db();
        apply_patch(&*new_stable, &patch_a).unwrap();
        set_frontier(&*new_stable, id_a, b"block-A").unwrap();
        m.rebase(new_stable).unwrap();

        let frontier = m.frontier().expect("Frontier() None after rebase");
        assert_eq!(get_frontier_identifier(&*frontier), id_a);
        assert!(m.get_patch(id_a).is_none());
        assert!(m.pop().is_err(), "Pop at stable floor must error");

        let mut t_b = new_mock_transaction(2, &*m.frontier().unwrap());
        m.add(&mut t_b).unwrap();
    }

    // 2. fork at stable height
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        m.add(&mut t_a).unwrap();
        let mut t_b = new_mock_transaction(2, &*m.frontier().unwrap());
        m.add(&mut t_b).unwrap();

        let fork_stable = new_mem_db();
        let mut fork_patch = Patch::new();
        fork_patch.put(b"fork", b"data");
        apply_patch(&*fork_stable, &fork_patch).unwrap();
        let fork_id = HashHeight::new(Hash::new(b"fork-hash-000000000000000000000"), 1);
        set_frontier(&*fork_stable, fork_id, b"fork-block").unwrap();

        let snap = m.snapshot_state_for_test();
        assert!(m.rebase(fork_stable).is_err());
        assert_eq!(m.snapshot_state_for_test(), snap);
    }

    // 3. stable on batch intermediate
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t0 = new_mock_transaction(1, &*m.frontier().unwrap());
        let id1 = t0.head_id();
        m.add(&mut t0).unwrap();
        let patch1 = m.get_patch(id1).unwrap();

        let mut batch = batched_transaction(&*m.frontier().unwrap(), "b", "vb", 2);
        let intermediate_id = batch.commits[0].identifier();
        let head_id = batch.commits[1].identifier();
        m.add(&mut batch).unwrap();

        let new_stable = new_mem_db();
        apply_patch(&*new_stable, &patch1).unwrap();
        set_frontier(&*new_stable, intermediate_id, b"intermediate").unwrap();
        m.rebase(new_stable).unwrap();

        assert_eq!(m.previous_of(&head_id), Some(intermediate_id));
        m.pop().unwrap();
        assert_eq!(
            get_frontier_identifier(&*m.frontier().unwrap()),
            intermediate_id
        );
    }

    // 4. rebase below original stable with pending head
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        let id_a = t_a.head_id();
        m.add(&mut t_a).unwrap();
        let patch_a = m.get_patch(id_a).unwrap();

        let mut t_b = new_mock_transaction(2, &*m.frontier().unwrap());
        m.add(&mut t_b).unwrap();

        let new_stable = new_mem_db();
        apply_patch(&*new_stable, &patch_a).unwrap();
        set_frontier(&*new_stable, id_a, b"block-A").unwrap();
        m.rebase(new_stable).unwrap();

        let low_stable = new_mem_db();
        set_frontier(&*low_stable, HashHeight::ZERO, b"genesis").unwrap();
        let snap = m.snapshot_state_for_test();
        let err = m.rebase(low_stable).unwrap_err();
        assert!(
            err.to_string().contains("below current stable height"),
            "unexpected error: {err}"
        );
        assert_eq!(m.snapshot_state_for_test(), snap);
    }

    // 5. single forked head at new stable height
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        m.add(&mut t_a).unwrap();

        let fork_stable = new_mem_db();
        let mut fork_patch = Patch::new();
        fork_patch.put(b"fork", b"data");
        apply_patch(&*fork_stable, &fork_patch).unwrap();
        let fork_id = HashHeight::new(Hash::new(b"forked-head-00000000000000000000"), 1);
        set_frontier(&*fork_stable, fork_id, b"forked-head").unwrap();

        let snap = m.snapshot_state_for_test();
        assert!(m.rebase(fork_stable).is_err());
        assert_eq!(m.snapshot_state_for_test(), snap);
    }

    // 6. rebase below current stable with nothing pending
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        let id_a = t_a.head_id();
        m.add(&mut t_a).unwrap();
        let patch_a = m.get_patch(id_a).unwrap();

        let new_stable = new_mem_db();
        apply_patch(&*new_stable, &patch_a).unwrap();
        set_frontier(&*new_stable, id_a, b"block-A").unwrap();
        m.rebase(new_stable).unwrap();

        let genesis_stable = new_mem_db();
        set_frontier(&*genesis_stable, HashHeight::ZERO, b"genesis").unwrap();
        let snap = m.snapshot_state_for_test();
        let err = m.rebase(genesis_stable).unwrap_err();
        assert!(
            err.to_string().contains("below current stable height"),
            "unexpected error: {err}"
        );
        assert_eq!(m.snapshot_state_for_test(), snap);
        assert!(m.frontier().is_some(), "manager must not be wedged");
    }

    // 7. pending head with unknown previous
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        let id_a = t_a.head_id();
        m.add(&mut t_a).unwrap();
        let patch_a = m.get_patch(id_a).unwrap();

        let mut t_b = new_mock_transaction(2, &*m.frontier().unwrap());
        m.add(&mut t_b).unwrap();

        let mut t_c = new_mock_transaction(3, &*m.frontier().unwrap());
        let id_c = t_c.head_id();
        m.add(&mut t_c).unwrap();

        let unknown_h2 = HashHeight::new(Hash::new(b"unknown-h2-0000000000000000000000"), 2);
        m.set_previous_for_test(id_c, unknown_h2);

        let new_stable = new_mem_db();
        apply_patch(&*new_stable, &patch_a).unwrap();
        set_frontier(&*new_stable, id_a, b"block-A").unwrap();

        let snap = m.snapshot_state_for_test();
        assert!(m.rebase(new_stable).is_err());
        assert_eq!(m.snapshot_state_for_test(), snap);
    }

    // 8. rebase to unknown height above frontier with pending block
    {
        let m = new_mem_db_manager(new_mem_db());
        let mut t_a = new_mock_transaction(1, &*m.frontier().unwrap());
        m.add(&mut t_a).unwrap();

        let high_stable = new_mem_db();
        let high_id = HashHeight::new(Hash::new(b"unknown-height-5-000000000000000"), 5);
        set_frontier(&*high_stable, high_id, b"unknown").unwrap();

        let snap = m.snapshot_state_for_test();
        assert!(m.rebase(high_stable).is_err());
        assert_eq!(m.snapshot_state_for_test(), snap);
    }
}

/// 1:1 port of Go `TestMemDBManagerStopConcurrentWithAdd` (`versioned_db_test.go:2060-2073`).
#[test]
fn test_memdb_manager_stop_concurrent_with_add() {
    let m = new_mem_db_manager(new_mem_db());
    let mut tx = new_mock_transaction(1, &*m.frontier().unwrap());

    let m_stop = Arc::clone(&m);
    let handle = thread::spawn(move || m_stop.stop());
    let _ = m.add(&mut tx);
    handle.join().unwrap().unwrap();

    let mut tx2 = new_mock_transaction(2, &*new_mem_db());
    assert!(m.add(&mut tx2).is_err(), "expected Add after Stop to fail");
    m.stop().unwrap();
}

/// 1:1 port of Go `TestLevelDBManagerPatchReadsReleaseSnapshots`
/// (`versioned_db_test.go:2111-2136`).
#[test]
fn test_leveldb_manager_patch_reads_release_snapshots() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let raw = m.raw_handle().unwrap();

    for seed in 1..=3u64 {
        let mut tx = new_mock_transaction(seed, &*m.frontier().unwrap());
        m.add(&mut tx).unwrap();
    }
    let frontier = get_frontier_identifier(&*m.frontier().unwrap());
    let before = raw.live_snapshot_count();
    assert_eq!(before, 0);

    for _ in 0..50 {
        assert!(m.get_patch(frontier).is_some(), "no patch at the frontier");
        for height in 1..=frontier.height {
            assert!(
                m.get_rollback(height).is_some(),
                "no rollback at height {height}"
            );
        }
    }
    assert_eq!(
        raw.live_snapshot_count(),
        before,
        "patch and rollback reads leaked live snapshots"
    );
    m.stop().unwrap();
}

/// 1:1 port of Go `TestLevelDBManagerGetEarlyReturnsReleaseSnapshots`
/// (`versioned_db_test.go:2432-2461`).
#[test]
fn test_leveldb_manager_get_early_returns_release_snapshots() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();
    let raw = m.raw_handle().unwrap();

    for seed in 1..=3u64 {
        let mut tx = new_mock_transaction(seed, &*m.frontier().unwrap());
        m.add(&mut tx).unwrap();
    }
    let frontier = get_frontier_identifier(&*m.frontier().unwrap());
    let before = raw.live_snapshot_count();
    assert_eq!(before, 0);

    let unknown = HashHeight::new(Hash::new(b"no-such-block"), 2);
    let wrong_height = HashHeight::new(frontier.hash, frontier.height + 1);

    for _ in 0..50 {
        assert!(
            m.get(HashHeight::ZERO).is_some(),
            "expected non-None empty DB for zero identifier"
        );
        assert!(m.get(unknown).is_none(), "expected None for unknown id");
        assert!(
            m.get(wrong_height).is_none(),
            "expected None for mismatched height"
        );
    }
    assert_eq!(
        raw.live_snapshot_count(),
        before,
        "early returns from Get leaked live snapshots"
    );
    m.stop().unwrap();
}

/// Phase 1 Gate H1 regression: `LdbManager::stop()` MUST revoke live `frontier()` /
/// `get()` views, iterators (including pre-primed `MergedIterator`s), and raw
/// `FjallSnapshot`s so they immediately fail with `DbError::Closed` AND drop `fjall`'s
/// internal `<dir>/lock` immediately so reopening the same directory succeeds while
/// stale handles remain in scope.
#[test]
fn test_ldb_manager_stop_revokes_live_views_and_allows_immediate_reopen() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let m = new_leveldb_manager(dir.path()).unwrap();

    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "alpha", "v1");
    let id1 = t1.head_id();
    m.add(&mut t1).unwrap();
    let mut t2 = keyed_transaction(&*m.frontier().unwrap(), "beta", "v2");
    m.add(&mut t2).unwrap();

    // Hold every kind of live handle across stop():
    // 1. Live frontier view
    let stale_frontier = m.frontier().unwrap();
    // 2. Live historical view (with L1 rollback overlay + FjallSnapshot base)
    let stale_hist = m.get(id1).unwrap();
    // 3. Unprimed iterator over frontier
    let mut stale_iter_fresh = stale_frontier.new_iterator(b"");
    // 4. Pre-primed iterator (already advanced 1 step) over frontier
    let mut stale_iter_primed = stale_frontier.new_iterator(b"");
    assert!(stale_iter_primed.next());
    assert!(stale_iter_primed.key().is_some());
    // 5. Raw FjallSnapshot
    let stale_raw_snap = m.raw_handle().unwrap().snapshot().unwrap();

    m.stop().unwrap();

    // Every stale handle must fail cleanly with DbError::Closed.
    assert!(stale_frontier.get(b"alpha").unwrap_err().is_closed());
    assert!(stale_frontier.has(b"alpha").unwrap_err().is_closed());
    assert!(stale_hist.get(b"alpha").unwrap_err().is_closed());
    assert!(stale_raw_snap.get(b"alpha").unwrap_err().is_closed());
    assert!(stale_raw_snap.has(b"alpha").unwrap_err().is_closed());

    assert!(!stale_iter_fresh.next());
    assert!(stale_iter_fresh.error().is_some_and(DbError::is_closed));
    assert!(stale_iter_fresh.key().is_none());

    assert!(!stale_iter_primed.next());
    assert!(stale_iter_primed.error().is_some_and(DbError::is_closed));
    assert!(stale_iter_primed.key().is_none());

    // Immediately reopen the SAME directory while all stale handles are STILL alive!
    let m2 = new_leveldb_manager(dir.path()).unwrap();
    expect_value(&*m2.frontier().unwrap(), "alpha", "v1");
    expect_value(&*m2.frontier().unwrap(), "beta", "v2");
    m2.stop().unwrap();

    // Explicit drops after m2 prove the stale handles were alive across reopen.
    stale_iter_fresh.release();
    stale_iter_primed.release();
    drop((stale_frontier, stale_hist, stale_raw_snap));
}

/// Phase 1 Gate M2 regression: `FjallDb` must reject 0-byte and `> 65535`-byte raw keys
/// with `Err(...)` BEFORE touching `fjall`, preventing panics or WAL corruption, while
/// keeping the database healthy across reopen.
#[test]
fn test_fjall_rejects_empty_and_oversized_keys_without_bricking_db() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let raw = FjallDb::open(dir.path()).unwrap();

    let empty: &[u8] = &[];
    let max_ok = vec![0x5Au8; u16::MAX as usize];
    let too_big = vec![0xABu8; (u16::MAX as usize) + 1];

    // Direct put / delete rejection
    assert!(raw.put(empty, b"v").is_err());
    assert!(raw.delete(empty).is_err());
    assert!(raw.put(&too_big, b"v").is_err());
    assert!(raw.delete(&too_big).is_err());

    // Read / has on invalid lengths return NotFound / false (never panic)
    assert!(raw.get(empty).unwrap_err().is_not_found());
    assert!(!raw.has(empty).unwrap());
    assert!(raw.get(&too_big).unwrap_err().is_not_found());
    assert!(!raw.has(&too_big).unwrap());

    // Snapshot get / has on invalid lengths return NotFound / false
    let snap = raw.snapshot().unwrap();
    assert!(snap.get(empty).unwrap_err().is_not_found());
    assert!(!snap.has(empty).unwrap());
    assert!(snap.get(&too_big).unwrap_err().is_not_found());
    assert!(!snap.has(&too_big).unwrap());
    drop(snap);

    // Atomic WriteBatch rejects invalid put/delete for both sync=false and sync=true
    // without partially committing any valid earlier op in the same batch.
    for sync in [false, true] {
        let mut bad_empty = WriteBatch::new();
        bad_empty.put(b"should_not_commit".to_vec(), b"nope".to_vec());
        bad_empty.put(Vec::new(), b"bad".to_vec());
        assert!(raw.write_batch(&bad_empty, sync).is_err());

        let mut bad_big = WriteBatch::new();
        bad_big.put(b"should_not_commit".to_vec(), b"nope".to_vec());
        bad_big.delete(too_big.clone());
        assert!(raw.write_batch(&bad_big, sync).is_err());
    }
    assert!(!raw.has(b"should_not_commit").unwrap());

    // Valid keys including the 65535-byte boundary succeed and survive close + reopen.
    raw.put(b"good", b"ok").unwrap();
    raw.put(&max_ok, b"max-boundary").unwrap();
    assert_eq!(raw.get(b"good").unwrap(), b"ok");
    assert_eq!(raw.get(&max_ok).unwrap(), b"max-boundary");
    raw.close().unwrap();

    let raw2 = FjallDb::open(dir.path()).unwrap();
    assert_eq!(raw2.get(b"good").unwrap(), b"ok");
    assert_eq!(raw2.get(&max_ok).unwrap(), b"max-boundary");
    raw2.close().unwrap();
}

/// Phase 1 Gate L7 regression: `MemDbManager::clone_concrete` matches Go
/// `common/db/versioned_db.go:152-159` by starting active (`stopped: false`) even when
/// cloned from a stopped manager.
#[test]
fn test_memdb_manager_clone_from_stopped_starts_active() {
    let m = new_mem_db_manager(new_mem_db());
    let mut t1 = keyed_transaction(&*m.frontier().unwrap(), "k1", "v1");
    m.add(&mut t1).unwrap();
    m.stop().unwrap();

    // Stopped original rejects rebase.
    assert!(m.rebase(new_mem_db()).is_err());

    // Clone starts active (`stopped == false`), so rebasing onto a fresh stable DB succeeds.
    let clone = m.clone_concrete();
    let fresh = new_mem_db();
    clone.rebase(fresh).unwrap();
    let mut t2 = keyed_transaction(&*clone.frontier().unwrap(), "k2", "v2");
    let id2 = t2.head_id();
    clone.add(&mut t2).unwrap();
    assert_eq!(get_frontier_identifier(&*clone.frontier().unwrap()), id2);
    expect_value(&*clone.frontier().unwrap(), "k2", "v2");
}

#[test]
fn test_merged_db_get_avoids_redundant_has_cascade() {
    use super::interfaces::RawDb;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingRawDb {
        inner: Arc<dyn RawDb>,
        gets: Arc<AtomicUsize>,
        hases: Arc<AtomicUsize>,
    }

    impl RawDb for CountingRawDb {
        fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.inner.get(key)
        }
        fn has(&self, key: &[u8]) -> Result<bool, DbError> {
            self.hases.fetch_add(1, Ordering::SeqCst);
            self.inner.has(key)
        }
        fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
            self.inner.put(key, value)
        }
        fn delete(&self, key: &[u8]) -> Result<(), DbError> {
            self.inner.delete(key)
        }
        fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
            self.inner.new_iterator(prefix)
        }
        fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError> {
            self.inner.changes_internal(prefix)
        }
    }

    let base_raw = new_mem_db_internal();
    base_raw.put(b"k_base", &[0x00, b'o', b'k']).unwrap();
    base_raw.put(b"k_del", &[0x00, b'o', b'l', b'd']).unwrap();

    let gets = Arc::new(AtomicUsize::new(0));
    let hases = Arc::new(AtomicUsize::new(0));
    let counting: Arc<dyn RawDb> = Arc::new(CountingRawDb {
        inner: base_raw,
        gets: Arc::clone(&gets),
        hases: Arc::clone(&hases),
    });

    // Mirror LdbManager::get()'s 3-deep nested MergedDb stack.
    let mid_overlay = new_mem_db_internal();
    mid_overlay.put(b"k_del", &[]).unwrap(); // EnableDelete tombstone shadowing base
    let nested = MergedDb::new(vec![
        new_mem_db_internal(),
        SkipDeletedDb::new(MergedDb::new(vec![
            mid_overlay,
            MergedDb::new(vec![new_mem_db_internal(), counting]),
        ])),
    ]);
    let db = enable_delete(nested, false);

    // 1. Key only in bottom layer: must probe bottom layer ONCE (0 has(), 1 get()).
    assert_eq!(db.get(b"k_base").unwrap(), b"ok");
    assert_eq!(hases.load(Ordering::SeqCst), 0);
    assert_eq!(gets.load(Ordering::SeqCst), 1);

    // 2. Absent key: still probes bottom layer ONCE (0 has(), 1 get()).
    assert!(db.get(b"k_missing").unwrap_err().is_not_found());
    assert_eq!(hases.load(Ordering::SeqCst), 0);
    assert_eq!(gets.load(Ordering::SeqCst), 2);

    // 3. Tombstoned key in middle layer shadows base without touching bottom layer at all.
    assert!(db.get(b"k_del").unwrap_err().is_not_found());
    assert_eq!(hases.load(Ordering::SeqCst), 0);
    assert_eq!(gets.load(Ordering::SeqCst), 2);
}

#[test]
fn test_fjall_iterator_adaptive_chunking_forward_reverse_and_last() {
    let dir = ScratchDir::new("zenon_db").unwrap();
    let raw = FjallDb::open(dir.path()).unwrap();
    let mut batch = WriteBatch::new();
    for i in 0..600u32 {
        batch.put(
            format!("p:{i:04}").into_bytes(),
            format!("v:{i:04}").into_bytes(),
        );
    }
    raw.write_batch(&batch, false).unwrap();

    // Forward scan crosses adaptive chunk boundaries (4 -> 16 -> 64 -> 256 -> 256).
    let mut it = raw.new_raw_iterator(b"p:");
    let mut fwd = Vec::new();
    while it.next() {
        fwd.push((it.key().unwrap().to_vec(), it.value().unwrap().to_vec()));
    }
    assert_eq!(fwd.len(), 600);
    assert_eq!(fwd[0].0, b"p:0000");
    assert_eq!(fwd[599].0, b"p:0599");

    // Reverse from AfterLast back to BeforeFirst.
    let mut rev_from_end = Vec::new();
    while it.prev() {
        rev_from_end.push(it.key().unwrap().to_vec());
    }
    assert_eq!(rev_from_end.len(), 600);
    assert_eq!(rev_from_end[0], b"p:0599");
    assert_eq!(rev_from_end[599], b"p:0000");
    it.release();

    // `last()` fetches 1 item cleanly, then `prev()` scans all remaining 599 items.
    let mut it2 = raw.new_raw_iterator(b"p:");
    assert!(it2.last());
    assert_eq!(it2.key().unwrap(), b"p:0599");
    let mut rev_after_last = vec![it2.key().unwrap().to_vec()];
    while it2.prev() {
        rev_after_last.push(it2.key().unwrap().to_vec());
    }
    assert_eq!(rev_after_last.len(), 600);
    assert_eq!(rev_after_last[599], b"p:0000");
    // Reversing direction mid-stream works seamlessly.
    assert!(it2.next());
    assert_eq!(it2.key().unwrap(), b"p:0000");
    assert!(it2.next());
    assert_eq!(it2.key().unwrap(), b"p:0001");
    assert!(it2.prev());
    assert_eq!(it2.key().unwrap(), b"p:0000");
    it2.release();
    raw.close().unwrap();
}
