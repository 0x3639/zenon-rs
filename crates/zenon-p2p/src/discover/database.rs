//! Persistent and in-memory discovery node database (`p2p/discover/database.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 33):
//! - `seeder_mu` orders `query_seeds` against `close()`: `close()` holds `seeder_mu`
//!   across expiry thread join + store close so no batch iterates over a closed store.
//! - `mu` (`RwLock`) orders `expire_node` (write lock) against writers (read lock), so a
//!   concurrent bond is either observed by the sweep or persisted after the sweep finishes
//!   deleting that identity.
//! - `bonded` (`AtomicBool`) protects stored node records from expiration until the first
//!   successful bond.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zenon_common::cancel::CancellationToken;
use zenon_common::fs_lock::DirLock;
use zenon_common::logs::targets;
use zenon_common::sync::{Condvar, Mutex, RwLock};
use zenon_common::{zdebug, zerror, zwarn};
use zenon_store::{AtomicSnapFile, StoreError};

use super::node::{Node, NodeId};
use crate::message::{RlpDecode, RlpEncode};
use crate::modern::backend::peerdb::PEER_DB_SNAP_FILE;
use crate::peer_error::P2pError;

const NODEDB_SNAP_FILE: &str = "nodedb.snap";
const NODEDB_LOCK_FILE: &str = "ZENON.LOCK";
const NODEDB_SNAP_VERSION: u32 = 1;

pub const NODE_DB_NODE_EXPIRATION: Duration = Duration::from_secs(24 * 60 * 60);
pub const NODE_DB_CLEANUP_CYCLE: Duration = Duration::from_secs(60 * 60);

pub const NODE_DB_VERSION_KEY: &[u8] = b"version";
pub const NODE_DB_ITEM_PREFIX: &[u8] = b"n:";
pub const NODE_DB_DISCOVER_ROOT: &str = ":discover";
pub const NODE_DB_DISCOVER_PING: &str = ":discover:lastping";
pub const NODE_DB_DISCOVER_PONG: &str = ":discover:lastpong";
pub const NODE_DB_DISCOVER_FIND_FAILS: &str = ":discover:findfail";

/// Go `encoding/binary.PutVarint` (signed zigzag varint).
pub fn encode_signed_varint(v: i64) -> Vec<u8> {
    let mut uv = (v as u64) << 1;
    if v < 0 {
        uv = !uv;
    }
    let mut out = Vec::with_capacity(10);
    while uv >= 0x80 {
        out.push((uv as u8) | 0x80);
        uv >>= 7;
    }
    out.push(uv as u8);
    out
}

/// Go `encoding/binary.Varint` (signed zigzag varint).
pub fn decode_signed_varint(buf: &[u8]) -> Option<i64> {
    let mut ux: u64 = 0;
    let mut s: u32 = 0;
    for (i, &b) in buf.iter().enumerate() {
        if i == 10 {
            return None;
        }
        if b < 0x80 {
            if i == 9 && b > 1 {
                return None;
            }
            ux |= u64::from(b) << s;
            let mut x = (ux >> 1) as i64;
            if (ux & 1) != 0 {
                x = !x;
            }
            return Some(x);
        }
        ux |= u64::from(b & 0x7f) << s;
        s += 7;
    }
    None
}

/// Builds a `nodeDB` key matching Go `makeKey`: nil `NodeId` uses raw `field` (global namespace);
/// non-nil uses `b"n:" || id[64] || field`.
pub fn make_key(id: NodeId, field: &str) -> Vec<u8> {
    if id.is_zero() {
        return field.as_bytes().to_vec();
    }
    let mut key = Vec::with_capacity(NODE_DB_ITEM_PREFIX.len() + 64 + field.len());
    key.extend_from_slice(NODE_DB_ITEM_PREFIX);
    key.extend_from_slice(&id.0);
    key.extend_from_slice(field.as_bytes());
    key
}

/// Splits a `nodeDB` key into `(NodeId, field)` matching Go `splitKey`.
pub fn split_key(key: &[u8]) -> (NodeId, String) {
    if !key.starts_with(NODE_DB_ITEM_PREFIX) || key.len() < NODE_DB_ITEM_PREFIX.len() + 64 {
        return (NodeId::ZERO, String::from_utf8_lossy(key).into_owned());
    }
    let item = &key[NODE_DB_ITEM_PREFIX.len()..];
    let mut id = [0u8; 64];
    id.copy_from_slice(&item[..64]);
    let field = String::from_utf8_lossy(&item[64..]).into_owned();
    (NodeId(id), field)
}

fn encode_kv_map(map: &BTreeMap<Vec<u8>, Vec<u8>>) -> Result<Vec<u8>, StoreError> {
    let count = u32::try_from(map.len())
        .map_err(|_| StoreError::InvalidArgument("nodedb entry count exceeds u32::MAX".into()))?;
    let mut out = Vec::with_capacity(4 + map.len() * 64);
    out.extend_from_slice(&count.to_le_bytes());
    for (k, v) in map {
        let klen = u32::try_from(k.len())
            .map_err(|_| StoreError::InvalidArgument("nodedb key exceeds u32::MAX".into()))?;
        let vlen = u32::try_from(v.len())
            .map_err(|_| StoreError::InvalidArgument("nodedb value exceeds u32::MAX".into()))?;
        out.extend_from_slice(&klen.to_le_bytes());
        out.extend_from_slice(k);
        out.extend_from_slice(&vlen.to_le_bytes());
        out.extend_from_slice(v);
    }
    Ok(out)
}

fn decode_kv_map(bytes: &[u8]) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, StoreError> {
    if bytes.len() < 4 {
        return Err(StoreError::Corrupt(
            "nodedb snapshot truncated header".into(),
        ));
    }
    let count = u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes")) as usize;
    let mut pos = 4usize;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        if pos + 4 > bytes.len() {
            return Err(StoreError::Corrupt(
                "nodedb snapshot truncated key len".into(),
            ));
        }
        let klen = u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        pos += 4;
        if pos + klen > bytes.len() {
            return Err(StoreError::Corrupt("nodedb snapshot truncated key".into()));
        }
        let key = bytes[pos..pos + klen].to_vec();
        pos += klen;
        if pos + 4 > bytes.len() {
            return Err(StoreError::Corrupt(
                "nodedb snapshot truncated val len".into(),
            ));
        }
        let vlen = u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        pos += 4;
        if pos + vlen > bytes.len() {
            return Err(StoreError::Corrupt("nodedb snapshot truncated val".into()));
        }
        let val = bytes[pos..pos + vlen].to_vec();
        pos += vlen;
        map.insert(key, val);
    }
    if pos != bytes.len() {
        return Err(StoreError::Corrupt("nodedb snapshot trailing bytes".into()));
    }
    Ok(map)
}

/// Coalesced flush interval for persistent `NodeDb` snapshots (avoids per-ping/pong fsync).
const NODEDB_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

struct KvStoreInner {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
    snap_path: Option<PathBuf>,
    _lock: Option<DirLock>,
    dirty: bool,
    last_flush: Instant,
    closed: bool,
}

impl KvStoreInner {
    fn flush(&mut self) -> Result<(), StoreError> {
        if let Some(ref path) = self.snap_path {
            let encoded = encode_kv_map(&self.map)?;
            AtomicSnapFile::save(path, NODEDB_SNAP_VERSION, &encoded)?;
        }
        self.dirty = false;
        self.last_flush = Instant::now();
        Ok(())
    }

    fn flush_if_due(&mut self) -> Result<(), StoreError> {
        if self.dirty && self.last_flush.elapsed() >= NODEDB_FLUSH_INTERVAL {
            self.flush()?;
        }
        Ok(())
    }

    fn flush_if_dirty(&mut self) -> Result<(), StoreError> {
        if self.dirty {
            self.flush()?;
        }
        Ok(())
    }
}

struct NodeKv {
    inner: RwLock<KvStoreInner>,
    alive_iters: AtomicI32,
}

impl Drop for NodeKv {
    fn drop(&mut self) {
        let mut g = self.inner.write();
        if !g.closed {
            let _ = g.flush_if_dirty();
        }
    }
}

impl NodeKv {
    fn memory() -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(KvStoreInner {
                map: BTreeMap::new(),
                snap_path: None,
                _lock: None,
                dirty: false,
                last_flush: Instant::now(),
                closed: false,
            }),
            alive_iters: AtomicI32::new(0),
        })
    }

    fn persistent(map: BTreeMap<Vec<u8>, Vec<u8>>, snap_path: PathBuf, lock: DirLock) -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(KvStoreInner {
                map,
                snap_path: Some(snap_path),
                _lock: Some(lock),
                dirty: false,
                last_flush: Instant::now(),
                closed: false,
            }),
            alive_iters: AtomicI32::new(0),
        })
    }

    fn get(&self, key: &[u8]) -> Result<Vec<u8>, StoreError> {
        let g = self.inner.read();
        if g.closed {
            return Err(StoreError::Closed);
        }
        g.map.get(key).cloned().ok_or(StoreError::NotFound)
    }

    fn has(&self, key: &[u8]) -> Result<bool, StoreError> {
        let g = self.inner.read();
        if g.closed {
            return Err(StoreError::Closed);
        }
        Ok(g.map.contains_key(key))
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        let mut g = self.inner.write();
        if g.closed {
            return Err(StoreError::Closed);
        }
        g.map.insert(key.to_vec(), value.to_vec());
        g.dirty = true;
        g.flush_if_due()
    }

    fn delete(&self, key: &[u8]) -> Result<(), StoreError> {
        let mut g = self.inner.write();
        if g.closed {
            return Err(StoreError::Closed);
        }
        if g.map.remove(key).is_some() {
            g.dirty = true;
            g.flush_if_due()?;
        }
        Ok(())
    }

    fn close(&self) -> Result<(), StoreError> {
        let mut g = self.inner.write();
        if g.closed {
            return Err(StoreError::Closed);
        }
        let _ = g.flush_if_dirty();
        g.closed = true;
        g._lock = None;
        Ok(())
    }

    fn new_iterator(self: &Arc<Self>, prefix: &[u8]) -> TrackedIter {
        self.alive_iters.fetch_add(1, Ordering::AcqRel);
        let g = self.inner.read();
        let inner = if g.closed {
            IterInner::Err(Some(StoreError::Closed))
        } else {
            let entries: Vec<(Vec<u8>, Vec<u8>)> = g
                .map
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            IterInner::Mem {
                entries,
                idx: 0,
                current: None,
            }
        };
        TrackedIter {
            kv: Arc::clone(self),
            inner,
        }
    }

    #[cfg(test)]
    fn alive_iterators(&self) -> i32 {
        self.alive_iters.load(Ordering::Acquire)
    }
}

enum IterInner {
    Mem {
        entries: Vec<(Vec<u8>, Vec<u8>)>,
        idx: usize,
        current: Option<usize>,
    },
    Err(Option<StoreError>),
}

struct TrackedIter {
    kv: Arc<NodeKv>,
    inner: IterInner,
}

impl TrackedIter {
    fn next(&mut self) -> bool {
        match &mut self.inner {
            IterInner::Mem {
                entries,
                idx,
                current,
            } => {
                if *idx < entries.len() {
                    *current = Some(*idx);
                    *idx += 1;
                    true
                } else {
                    *current = None;
                    false
                }
            }
            IterInner::Err(_) => false,
        }
    }

    fn key(&self) -> Option<&[u8]> {
        match &self.inner {
            IterInner::Mem {
                entries, current, ..
            } => current.map(|i| entries[i].0.as_slice()),
            IterInner::Err(_) => None,
        }
    }

    fn error(&self) -> Option<StoreError> {
        match &self.inner {
            IterInner::Mem { .. } => None,
            IterInner::Err(e) => e.as_ref().map(clone_store_error),
        }
    }
}

impl Drop for TrackedIter {
    fn drop(&mut self) {
        self.kv.alive_iters.fetch_sub(1, Ordering::AcqRel);
    }
}

fn clone_store_error(e: &StoreError) -> StoreError {
    match e {
        StoreError::Closed => StoreError::Closed,
        StoreError::NotFound => StoreError::NotFound,
        other => StoreError::Corrupt(other.to_string()),
    }
}

type BeforeDeleteHook = Arc<dyn Fn(NodeId) + Send + Sync>;

/// Persistent or in-memory Kademlia discovery database (`OWNERSHIP.tsv` row 33, `discover.nodeDB`).
pub struct NodeDb {
    kv: Arc<NodeKv>,
    /// Guards seed cursor and orders `query_seeds` against `close()`.
    seeder_mu: Mutex<Option<Vec<u8>>>,
    self_id: NodeId,
    /// Orders `expire_node` (write) against writers (read).
    mu: RwLock<()>,
    bonded: AtomicBool,
    quit: CancellationToken,
    /// Shared wakeup state held by the expirer thread WITHOUT keeping a strong `Arc<NodeDb>`.
    wake: Arc<(Mutex<bool>, Condvar)>,
    expirer_handle: Mutex<Option<JoinHandle<()>>>,
    expiration: Duration,
    before_delete: RwLock<Option<BeforeDeleteHook>>,
}

impl NodeDb {
    /// Opens a node database at `path` (or in-memory if `path` is empty) with standard
    /// expiration (24h) and cleanup cycle (1h).
    pub fn open(path: &str, version: i64, self_id: NodeId) -> Result<Arc<Self>, P2pError> {
        Self::open_with_timings(
            path,
            version,
            self_id,
            NODE_DB_CLEANUP_CYCLE,
            NODE_DB_NODE_EXPIRATION,
        )
    }

    /// Opens a node database with custom cleanup cycle and expiration durations (used by tests
    /// without mutating global variables).
    pub fn open_with_timings(
        path: &str,
        version: i64,
        self_id: NodeId,
        cleanup_cycle: Duration,
        expiration: Duration,
    ) -> Result<Arc<Self>, P2pError> {
        let kv = if path.is_empty() {
            NodeKv::memory()
        } else {
            open_persistent_kv(Path::new(path), version)?
        };
        Ok(Self::start_with_kv(kv, self_id, cleanup_cycle, expiration))
    }

    fn start_with_kv(
        kv: Arc<NodeKv>,
        self_id: NodeId,
        cleanup_cycle: Duration,
        expiration: Duration,
    ) -> Arc<Self> {
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let quit = CancellationToken::new();
        let db = Arc::new(Self {
            kv,
            seeder_mu: Mutex::new(None),
            self_id,
            mu: RwLock::new(()),
            bonded: AtomicBool::new(false),
            quit: quit.clone(),
            wake: Arc::clone(&wake),
            expirer_handle: Mutex::new(None),
            expiration,
            before_delete: RwLock::new(None),
        });

        let weak = Arc::downgrade(&db);
        let handle = thread::Builder::new()
            .name("zenon-nodedb-expirer".into())
            .spawn(move || {
                loop {
                    // Wait for cleanup_cycle or quit signal WITHOUT holding a strong `Arc<NodeDb>`
                    // so dropping all external references drops `NodeDb` immediately.
                    {
                        let (ref mu, ref cv) = *wake;
                        let mut stopped = mu.lock();
                        if *stopped || quit.is_cancelled() {
                            return;
                        }
                        let _ = cv.wait_for(&mut stopped, cleanup_cycle);
                        if *stopped || quit.is_cancelled() {
                            return;
                        }
                    }
                    let Some(db_ref) = weak.upgrade() else {
                        return;
                    };
                    if let Err(err) = db_ref.expire_nodes() {
                        if !db_ref.quit.is_cancelled() {
                            zerror!(target: targets::P2P, reason = %err, "Failed to expire nodedb items");
                        }
                    }
                }
            })
            .expect("spawn nodedb expirer thread");

        *db.expirer_handle.lock() = Some(handle);
        db
    }

    fn fetch_i64(&self, key: &[u8]) -> i64 {
        let Ok(blob) = self.kv.get(key) else {
            return 0;
        };
        decode_signed_varint(&blob).unwrap_or(0)
    }

    fn store_i64(&self, key: &[u8], n: i64) -> Result<(), P2pError> {
        let blob = encode_signed_varint(n);
        let _r = self.mu.read();
        self.kv.put(key, &blob)?;
        Ok(())
    }

    /// Retrieves a node record from the database (`nodeDB.node`).
    pub fn node(&self, id: NodeId) -> Option<Node> {
        let blob = match self.kv.get(&make_key(id, NODE_DB_DISCOVER_ROOT)) {
            Ok(b) => b,
            Err(err) => {
                zdebug!(target: targets::P2P, id = %id, reason = %err, "failed to retrieve node");
                return None;
            }
        };
        match Node::rlp_decode(&mut blob.as_slice()) {
            Ok(node) => Some(node),
            Err(err) => {
                zwarn!(target: targets::P2P, reason = %err, "failed to decode node RLP");
                None
            }
        }
    }

    /// Inserts or updates a node record in the database (`nodeDB.updateNode`).
    pub fn update_node(&self, node: &Node) -> Result<(), P2pError> {
        let blob = node.rlp_to_vec();
        let _r = self.mu.read();
        self.kv
            .put(&make_key(node.id, NODE_DB_DISCOVER_ROOT), &blob)?;
        Ok(())
    }

    /// Deletes all keys associated with `id` (`nodeDB.deleteNode`).
    ///
    /// Deleting the nil [`NodeId::ZERO`] is a no-op because it names the global key namespace.
    pub fn delete_node(&self, id: NodeId) -> Result<(), P2pError> {
        if id.is_zero() {
            return Ok(());
        }
        let prefix = make_key(id, "");
        let mut keys_to_delete = Vec::new();
        {
            let mut it = self.kv.new_iterator(&prefix);
            while it.next() {
                if let Some(k) = it.key() {
                    keys_to_delete.push(k.to_vec());
                }
            }
            if let Some(err) = it.error() {
                return Err(P2pError::Store(err));
            }
        }
        for key in keys_to_delete {
            self.kv.delete(&key)?;
        }
        Ok(())
    }

    /// Marks that at least one bond has succeeded, lifting expiration protection on node records.
    pub fn mark_bonded(&self) {
        self.bonded.store(true, Ordering::Release);
    }

    /// Sweeps expired identities from the database (`nodeDB.expireNodes`).
    pub fn expire_nodes(&self) -> Result<(), P2pError> {
        let now_secs = system_time_to_unix_secs(SystemTime::now());
        let threshold_secs = now_secs - self.expiration.as_secs() as i64;

        let mut it = self.kv.new_iterator(&[]);
        let mut last_id = NodeId::ZERO;
        let mut checked = false;

        while it.next() {
            let Some(raw_key) = it.key() else {
                continue;
            };
            let (id, field) = split_key(raw_key);
            if !field.starts_with(NODE_DB_DISCOVER_ROOT) {
                continue;
            }
            if id.is_zero() {
                continue;
            }
            if checked && id == last_id {
                continue;
            }
            last_id = id;
            checked = true;

            if self.quit.is_cancelled() {
                return Ok(());
            }
            if let Err(err) = self.expire_node(id, threshold_secs) {
                return Err(match err {
                    P2pError::Store(StoreError::Closed) => {
                        P2pError::other(format!("expire node {id}: {}", StoreError::Closed))
                    }
                    other => P2pError::other(format!("expire node {id}: {other}")),
                });
            }
        }

        if let Some(err) = it.error() {
            return Err(P2pError::Store(err));
        }
        Ok(())
    }

    fn expire_node(&self, id: NodeId, threshold_secs: i64) -> Result<(), P2pError> {
        let _w = self.mu.write();

        if id != self.self_id {
            let seen_secs = self.fetch_i64(&make_key(id, NODE_DB_DISCOVER_PONG));
            if seen_secs > threshold_secs {
                return Ok(());
            }
            if !self.bonded.load(Ordering::Acquire) {
                let stored = self.kv.has(&make_key(id, NODE_DB_DISCOVER_ROOT))?;
                if stored {
                    return Ok(());
                }
            }
        }

        let hook = self.before_delete.read().clone();
        if let Some(cb) = hook {
            cb(id);
        }
        self.delete_node(id)
    }

    pub fn last_ping(&self, id: NodeId) -> SystemTime {
        unix_secs_to_system_time(self.fetch_i64(&make_key(id, NODE_DB_DISCOVER_PING)))
    }

    pub fn update_last_ping(&self, id: NodeId, instant: SystemTime) -> Result<(), P2pError> {
        self.store_i64(
            &make_key(id, NODE_DB_DISCOVER_PING),
            system_time_to_unix_secs(instant),
        )
    }

    pub fn last_pong(&self, id: NodeId) -> SystemTime {
        unix_secs_to_system_time(self.fetch_i64(&make_key(id, NODE_DB_DISCOVER_PONG)))
    }

    pub fn update_last_pong(&self, id: NodeId, instant: SystemTime) -> Result<(), P2pError> {
        self.store_i64(
            &make_key(id, NODE_DB_DISCOVER_PONG),
            system_time_to_unix_secs(instant),
        )
    }

    pub fn find_fails(&self, id: NodeId) -> usize {
        self.fetch_i64(&make_key(id, NODE_DB_DISCOVER_FIND_FAILS))
            .max(0) as usize
    }

    pub fn update_find_fails(&self, id: NodeId, fails: usize) -> Result<(), P2pError> {
        self.store_i64(&make_key(id, NODE_DB_DISCOVER_FIND_FAILS), fails as i64)
    }

    /// Retrieves a batch of up to `n` seed nodes, resuming after the previous batch's
    /// cursor and releasing its iterator before returning (`nodeDB.querySeeds`).
    pub fn query_seeds(&self, n: usize) -> Vec<Node> {
        let mut cursor = self.seeder_mu.lock();

        let start = cursor.as_ref().map(|c| {
            let mut s = Vec::with_capacity(c.len() + 1);
            s.extend_from_slice(c);
            s.push(0);
            s
        });

        let mut nodes = Vec::with_capacity(n);
        let mut self_to_delete = Vec::new();
        {
            let mut it = self.kv.new_iterator(&[]);
            while nodes.len() < n && it.next() {
                let Some(key) = it.key() else {
                    continue;
                };
                if let Some(ref start_key) = start {
                    if key < start_key.as_slice() {
                        continue;
                    }
                }
                *cursor = Some(key.to_vec());

                let (id, field) = split_key(key);
                if field != NODE_DB_DISCOVER_ROOT {
                    continue;
                }
                if id == self.self_id {
                    self_to_delete.push(id);
                    continue;
                }
                if let Some(node) = self.node(id) {
                    nodes.push(node);
                }
            }
        }

        for id in self_to_delete {
            let _ = self.delete_node(id);
        }

        if nodes.is_empty() {
            *cursor = None;
        }
        nodes
    }

    /// Stops and joins the background expirer, then closes the underlying store while
    /// holding `seeder_mu` (`OWNERSHIP.tsv` row 33, `nodeDB.close`). Idempotent.
    pub fn close(&self) {
        let _seeder = self.seeder_mu.lock();
        self.signal_quit();
        if let Some(handle) = self.expirer_handle.lock().take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
        let _ = self.kv.close();
    }

    pub(crate) fn signal_quit(&self) {
        self.quit.cancel();
        let (ref mu, ref cv) = *self.wake;
        *mu.lock() = true;
        cv.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn set_before_delete(&self, hook: Option<BeforeDeleteHook>) {
        let _w = self.mu.write();
        *self.before_delete.write() = hook;
    }

    #[cfg(test)]
    pub(crate) fn has_entries(&self, id: NodeId) -> bool {
        let mut it = self.kv.new_iterator(&[]);
        while it.next() {
            if let Some(k) = it.key() {
                let (kid, _) = split_key(k);
                if kid == id {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn has_raw_key(&self, key: &[u8]) -> Result<bool, StoreError> {
        self.kv.has(key)
    }

    #[cfg(test)]
    pub(crate) fn get_raw_key(&self, key: &[u8]) -> Result<Vec<u8>, StoreError> {
        self.kv.get(key)
    }

    #[cfg(test)]
    pub(crate) fn alive_iterators(&self) -> i32 {
        self.kv.alive_iterators()
    }

    #[cfg(test)]
    pub(crate) fn close_raw_store(&self) -> Result<(), StoreError> {
        self.kv.close()
    }
}

impl Drop for NodeDb {
    fn drop(&mut self) {
        self.signal_quit();
        if let Some(handle) = self.expirer_handle.get_mut().take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

/// Moves a corrupt database directory or stray file aside to a unique sibling
/// `<name>.corrupt-<nanos>-<seq>` path so a fresh store can be opened cleanly.
pub(crate) fn quarantine_corrupt_path(path: &Path) -> io::Result<PathBuf> {
    static QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("db");
    let backup_name = format!("{name}.corrupt-{stamp}-{seq}");
    let backup = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&backup_name),
        _ => PathBuf::from(&backup_name),
    };
    fs::rename(path, &backup)?;
    Ok(backup)
}

/// Returns `true` ONLY when `err` reflects genuine on-disk snapshot corruption (bad magic,
/// checksum mismatch, truncated/corrupt payload), and `false` for lock contention (`ZENON.LOCK`),
/// permission errors, or generic I/O errors that must NEVER quarantine a live DB directory.
pub(crate) fn is_store_corruption(err: &StoreError) -> bool {
    match err {
        StoreError::Corrupt(_) => true,
        StoreError::Io(io_err) => matches!(
            io_err.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

/// Whether `path` holds a database of another format. No such database has subdirectories: where
/// there are any, `path` is a directory in use, or the one of the peer database is below it. Before
/// that one got a directory of its own, a configured `PeerstoreDir` held its snapshot.
fn dir_has_unexpected_files(path: &Path, snap_name: &str) -> bool {
    let Ok(rd) = fs::read_dir(path) else {
        return false;
    };
    let mut unexpected = false;
    for entry in rd.flatten() {
        if entry.path().is_dir() {
            return false;
        }
        let name = entry.file_name();
        let s = name.to_string_lossy();
        let known = [snap_name, PEER_DB_SNAP_FILE]
            .iter()
            .any(|snap| s == *snap || s == format!("{snap}.tmp"));
        unexpected |= !known && s != NODEDB_LOCK_FILE;
    }
    unexpected
}

fn open_persistent_kv(path: &Path, version: i64) -> Result<Arc<NodeKv>, P2pError> {
    let current_ver = encode_signed_varint(version);
    let mut recovered = false;

    for _attempt in 0..2 {
        // If `path` is a stray regular file rather than a directory, treat as corruption.
        if path.exists() && !path.is_dir() {
            if !recovered {
                recovered = true;
                let backup = quarantine_corrupt_path(path)?;
                zwarn!(
                    target: targets::P2P,
                    path = %path.display(),
                    backup = %backup.display(),
                    "corrupt node database file detected; moved aside and recreating fresh"
                );
            } else {
                return Err(P2pError::other(format!(
                    "node database path is not a directory: {}",
                    path.display()
                )));
            }
        }

        // Acquire exclusive directory lock FIRST so lock contention NEVER quarantines a live DB.
        let lock = DirLock::acquire(path, NODEDB_LOCK_FILE)
            .map_err(|e| P2pError::other(format!("node database locked or unavailable: {e}")))?;
        let snap_path = path.join(NODEDB_SNAP_FILE);

        type LoadedMap = Option<BTreeMap<Vec<u8>, Vec<u8>>>;
        let load_res: Result<LoadedMap, StoreError> = match AtomicSnapFile::load(&snap_path) {
            Ok((ver, payload)) => {
                if ver != NODEDB_SNAP_VERSION {
                    Err(StoreError::Corrupt(format!(
                        "unsupported nodedb snapshot version {ver}"
                    )))
                } else {
                    decode_kv_map(&payload).map(Some)
                }
            }
            Err(StoreError::NotFound) => {
                if dir_has_unexpected_files(path, NODEDB_SNAP_FILE) {
                    Err(StoreError::Corrupt(
                        "legacy or corrupt non-snapshot files present in nodedb dir".into(),
                    ))
                } else {
                    Ok(None)
                }
            }
            Err(e) => Err(e),
        };

        let mut map = match load_res {
            Ok(Some(m)) => m,
            Ok(None) => BTreeMap::new(),
            Err(err) if !recovered && is_store_corruption(&err) => {
                recovered = true;
                drop(lock);
                match quarantine_corrupt_path(path) {
                    Ok(backup) => {
                        zwarn!(
                            target: targets::P2P,
                            path = %path.display(),
                            backup = %backup.display(),
                            err = %err,
                            "corrupt node database detected; moved aside and recreating fresh"
                        );
                        continue;
                    }
                    Err(qerr) => {
                        zwarn!(
                            target: targets::P2P,
                            path = %path.display(),
                            err = %err,
                            quarantine_err = %qerr,
                            "failed to quarantine corrupt node database"
                        );
                        return Err(P2pError::Store(err));
                    }
                }
            }
            Err(err) => return Err(P2pError::Store(err)),
        };

        match map.get(NODE_DB_VERSION_KEY) {
            None => {
                map.insert(NODE_DB_VERSION_KEY.to_vec(), current_ver);
                let kv = NodeKv::persistent(map, snap_path, lock);
                kv.inner.write().flush()?;
                return Ok(kv);
            }
            Some(blob) if *blob == current_ver => {
                return Ok(NodeKv::persistent(map, snap_path, lock));
            }
            Some(_) => {
                // Version mismatch: flush all old entries and persist fresh version marker.
                map.clear();
                map.insert(NODE_DB_VERSION_KEY.to_vec(), current_ver);
                let kv = NodeKv::persistent(map, snap_path, lock);
                kv.inner.write().flush()?;
                return Ok(kv);
            }
        }
    }
    Err(P2pError::other("failed to open persistent node database"))
}

fn system_time_to_unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

fn unix_secs_to_system_time(secs: i64) -> SystemTime {
    if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(secs.unsigned_abs()))
            .unwrap_or(UNIX_EPOCH)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::mpsc;

    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::node::privkey_id;
    use crate::discover::udp::VERSION;

    fn test_node_id() -> NodeId {
        privkey_id(&generate_key())
    }

    fn test_node_db() -> Arc<NodeDb> {
        let db = NodeDb::open("", VERSION as i64, test_node_id()).unwrap();
        db.mark_bonded();
        db
    }

    #[test]
    fn signed_varint_roundtrip() {
        for v in [
            0i64,
            1,
            -1,
            4,
            63,
            64,
            -64,
            127,
            128,
            1_700_000_000,
            i64::MAX,
            i64::MIN,
        ] {
            let enc = encode_signed_varint(v);
            assert_eq!(decode_signed_varint(&enc), Some(v), "v={v}");
        }
        // Go binary.PutVarint(4) == [0x08]
        assert_eq!(encode_signed_varint(4), vec![0x08]);
    }

    /// Port of Go `TestExpireNodesReclaimsEntriesWithoutNodeRecord`.
    #[test]
    fn expire_nodes_reclaims_entries_without_node_record() {
        let db = test_node_db();
        let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;
        let fresh = SystemTime::now();

        let unanswered_stale = test_node_id();
        db.update_last_ping(unanswered_stale, stale).unwrap();

        let unanswered_fresh = test_node_id();
        db.update_last_ping(unanswered_fresh, fresh).unwrap();

        let answered = test_node_id();
        db.update_last_pong(answered, fresh).unwrap();

        let bonded = test_node_id();
        let bonded_node = Node::new(bonded, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 30303, 30303);
        db.update_node(&bonded_node).unwrap();
        db.update_last_pong(bonded, fresh).unwrap();

        let gone = test_node_id();
        db.update_node(&Node::new(
            gone,
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)),
            30303,
            30303,
        ))
        .unwrap();
        db.update_last_pong(gone, stale).unwrap();

        let failed = test_node_id();
        db.update_find_fails(failed, 1).unwrap();

        db.expire_nodes().unwrap();

        assert!(!db.has_entries(failed));
        assert!(!db.has_entries(unanswered_stale));
        assert!(!db.has_entries(unanswered_fresh));
        assert!(db.has_entries(answered));
        assert!(!db.has_entries(gone));

        let got = db.node(bonded).expect("bonded node preserved");
        assert_eq!(got.ip, bonded_node.ip);
        assert_eq!(got.udp, bonded_node.udp);
        assert_eq!(got.tcp, bonded_node.tcp);
        assert_eq!(
            system_time_to_unix_secs(db.last_pong(bonded)),
            system_time_to_unix_secs(fresh)
        );
        db.close();
    }

    /// Port of Go `TestExpireNodesReleasesIterators`.
    #[test]
    fn expire_nodes_releases_iterators() {
        let db = test_node_db();
        let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;
        for _ in 0..3 {
            db.update_last_ping(test_node_id(), stale).unwrap();
        }
        db.delete_node(test_node_id()).unwrap();
        assert_eq!(db.alive_iterators(), 0);
        db.expire_nodes().unwrap();
        assert_eq!(db.alive_iterators(), 0);
        db.close();
    }

    /// Port of Go `TestExpireNodesReportsIteratorErrors`.
    #[test]
    fn expire_nodes_reports_iterator_errors() {
        let db = test_node_db();
        db.close();
        assert!(matches!(
            db.delete_node(test_node_id()),
            Err(P2pError::Store(StoreError::Closed))
        ));
        assert!(matches!(
            db.expire_nodes(),
            Err(P2pError::Store(StoreError::Closed))
        ));
    }

    /// Port of Go `TestExpireNodesReportsDeletionErrors`.
    #[test]
    fn expire_nodes_reports_deletion_errors() {
        let db = test_node_db();
        let target = test_node_id();
        db.update_last_ping(target, SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION)
            .unwrap();
        let db_clone = Arc::clone(&db);
        db.set_before_delete(Some(Arc::new(move |id| {
            if id == target {
                let _ = db_clone.close_raw_store();
            }
        })));
        let err = db.expire_nodes().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&target.to_string()), "error={msg}");
        assert!(msg.contains("closed"), "error={msg}");
        db.close();
    }

    /// Port of Go `TestExpireNodesKeepsNodeRecordsUntilFirstBond`.
    #[test]
    fn expire_nodes_keeps_node_records_until_first_bond() {
        let db = NodeDb::open("", VERSION as i64, test_node_id()).unwrap();
        let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;

        let pinged = test_node_id();
        db.update_last_ping(pinged, stale).unwrap();

        let seed = test_node_id();
        db.update_node(&Node::new(
            seed,
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 6)),
            30303,
            30303,
        ))
        .unwrap();
        db.update_last_pong(seed, stale).unwrap();

        db.expire_nodes().unwrap();
        assert!(!db.has_entries(pinged));
        let seeds = db.query_seeds(10);
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].id, seed);

        db.mark_bonded();
        db.expire_nodes().unwrap();
        assert!(!db.has_entries(seed));
        db.close();
    }

    /// Port of Go `TestExpirerRunsBeforeFirstBond`.
    #[test]
    fn expirer_runs_before_first_bond() {
        let db = NodeDb::open_with_timings(
            "",
            VERSION as i64,
            test_node_id(),
            Duration::from_millis(10),
            NODE_DB_NODE_EXPIRATION,
        )
        .unwrap();

        let pinged = test_node_id();
        db.update_last_ping(pinged, SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION)
            .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while db.has_entries(pinged) {
            assert!(
                std::time::Instant::now() < deadline,
                "unanswered ping was not reclaimed by background sweep"
            );
            thread::sleep(Duration::from_millis(10));
        }
        db.close();
    }

    /// Port of Go `TestExpireNodesLeavesGlobalKeysAlone` (including persistent FjallDb).
    #[test]
    fn expire_nodes_leaves_global_keys_alone() {
        let dir = ScratchDir::new("p2p_nodedb_global").unwrap();
        let db =
            NodeDb::open(dir.path().to_str().unwrap(), VERSION as i64, test_node_id()).unwrap();
        let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;
        let fresh = SystemTime::now();

        db.update_last_ping(NodeId::ZERO, stale).unwrap();
        db.update_node(&Node::new(
            NodeId::ZERO,
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            30303,
            30303,
        ))
        .unwrap();
        let bonded = test_node_id();
        db.update_node(&Node::new(
            bonded,
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            30303,
            30303,
        ))
        .unwrap();
        db.update_last_pong(bonded, fresh).unwrap();

        let check = || {
            assert!(db.get_raw_key(NODE_DB_VERSION_KEY).is_ok());
            assert_eq!(
                system_time_to_unix_secs(db.last_ping(NodeId::ZERO)),
                system_time_to_unix_secs(stale)
            );
            assert!(db.node(NodeId::ZERO).is_some());
            assert!(db.node(bonded).is_some());
            assert_eq!(
                system_time_to_unix_secs(db.last_pong(bonded)),
                system_time_to_unix_secs(fresh)
            );
        };

        db.delete_node(NodeId::ZERO).unwrap();
        check();
        db.expire_nodes().unwrap();
        check();
        db.close();
    }

    /// Port of Go `TestExpireNodesKeepsBondCompletedDuringSweep`.
    #[test]
    fn expire_nodes_keeps_bond_completed_during_sweep() {
        let db = test_node_db();
        let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;
        let fresh = SystemTime::now();

        let pinged = test_node_id();
        db.update_last_ping(pinged, stale).unwrap();

        let known = test_node_id();
        db.update_node(&Node::new(
            known,
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            30303,
            30303,
        ))
        .unwrap();
        db.update_last_pong(known, stale).unwrap();

        let (done_tx, done_rx) = mpsc::channel::<(NodeId, Result<(), P2pError>)>();
        let db_hook = Arc::clone(&db);
        let targets = [pinged, known];
        let blocked_properly = Arc::new(AtomicBool::new(true));
        let bp_clone = Arc::clone(&blocked_properly);

        db.set_before_delete(Some(Arc::new(move |id| {
            if !targets.contains(&id) {
                return;
            }
            let (att_tx, att_rx) = mpsc::channel();
            let (wr_tx, wr_rx) = mpsc::channel();
            let db_w = Arc::clone(&db_hook);
            let done_tx_w = done_tx.clone();
            thread::spawn(move || {
                let _ = att_tx.send(());
                let res = db_w.update_last_pong(id, fresh).and_then(|_| {
                    db_w.update_node(&Node::new(
                        id,
                        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 4)),
                        30303,
                        30303,
                    ))
                });
                let _ = wr_tx.send(());
                let _ = done_tx_w.send((id, res));
            });
            att_rx.recv().unwrap();
            // While expire_node holds the exclusive write lock, the writer must remain blocked.
            if wr_rx.recv_timeout(Duration::from_millis(120)).is_ok() {
                bp_clone.store(false, Ordering::SeqCst);
            }
        })));

        db.expire_nodes().unwrap();
        assert!(
            blocked_properly.load(Ordering::SeqCst),
            "bond writes landed while sweep held write lock"
        );

        let mut finished = HashSet::new();
        for _ in 0..2 {
            let (id, res) = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            res.unwrap();
            finished.insert(id);
        }
        assert!(finished.contains(&pinged) && finished.contains(&known));
        for id in [pinged, known] {
            assert_eq!(
                system_time_to_unix_secs(db.last_pong(id)),
                system_time_to_unix_secs(fresh)
            );
            assert!(db.node(id).is_some());
        }
        db.close();
    }

    /// Port of Go `TestCloseWaitsForRunningSweep`.
    #[test]
    fn close_waits_for_running_sweep() {
        for bonded in [true, false] {
            let db = NodeDb::open_with_timings(
                "",
                VERSION as i64,
                test_node_id(),
                Duration::from_millis(10),
                NODE_DB_NODE_EXPIRATION,
            )
            .unwrap();
            if bonded {
                db.mark_bonded();
            }

            let (in_tx, in_rx) = mpsc::channel();
            let release = Arc::new((Mutex::new(false), Condvar::new()));
            let rel_hook = Arc::clone(&release);
            let in_tx = Mutex::new(Some(in_tx));
            db.set_before_delete(Some(Arc::new(move |_| {
                if let Some(tx) = in_tx.lock().take() {
                    let _ = tx.send(());
                }
                let mut g = rel_hook.0.lock();
                while !*g {
                    rel_hook.1.wait(&mut g);
                }
            })));

            let stale = test_node_id();
            db.update_last_ping(stale, SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION)
                .unwrap();
            in_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("running sweep never reached seam");

            let (closed_tx, closed_rx) = mpsc::channel();
            let db_close = Arc::clone(&db);
            thread::spawn(move || {
                db_close.close();
                let _ = closed_tx.send(());
            });

            assert!(
                closed_rx.recv_timeout(Duration::from_millis(120)).is_err(),
                "close returned while sweep still held iterator"
            );
            assert!(
                db.has_raw_key(NODE_DB_VERSION_KEY).is_ok(),
                "store was closed under running sweep"
            );

            *release.0.lock() = true;
            release.1.notify_all();

            closed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("close did not return after sweep finished");
        }
    }

    /// Port of Go `TestExpireNodesStopsBetweenIdentitiesOnQuit`.
    #[test]
    fn expire_nodes_stops_between_identities_on_quit() {
        let db = test_node_db();
        let mut ids = Vec::new();
        for _ in 0..4 {
            let id = test_node_id();
            db.update_last_ping(id, SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION)
                .unwrap();
            ids.push(id);
        }

        let deleting = Arc::new(Mutex::new(Vec::new()));
        let del_clone = Arc::clone(&deleting);
        let db_clone = Arc::clone(&db);
        db.set_before_delete(Some(Arc::new(move |id| {
            let mut g = del_clone.lock();
            g.push(id);
            if g.len() == 1 {
                db_clone.signal_quit();
            }
        })));

        db.expire_nodes().unwrap();
        let decided = deleting.lock().clone();
        assert_eq!(decided.len(), 1);
        for id in ids {
            if id == decided[0] {
                assert!(!db.has_entries(id));
            } else {
                assert!(db.has_entries(id));
            }
        }
        db.close();
    }

    /// Port of Go `TestQuerySeedsReleasesIteratorAfterEachBatch`.
    #[test]
    fn query_seeds_releases_iterator_after_each_batch() {
        let db = NodeDb::open("", VERSION as i64, test_node_id()).unwrap();
        let mut stored = HashSet::new();
        for i in 0..8u8 {
            let id = test_node_id();
            db.update_node(&Node::new(
                id,
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, i + 1)),
                30303,
                30303,
            ))
            .unwrap();
            db.update_last_pong(id, SystemTime::now()).unwrap();
            stored.insert(id);
        }

        let mut batches = Vec::new();
        for want in [3, 3, 2, 0, 3] {
            let seeds = db.query_seeds(3);
            assert_eq!(db.alive_iterators(), 0);
            assert_eq!(seeds.len(), want);
            batches.push(seeds);
        }

        let mut seen = HashSet::new();
        for batch in &batches[..3] {
            for n in batch {
                assert!(stored.contains(&n.id));
                assert!(seen.insert(n.id));
            }
        }
        assert_eq!(seen.len(), stored.len());
        for (i, n) in batches[4].iter().enumerate() {
            assert_eq!(n.id, batches[0][i].id);
        }
        db.close();
    }

    /// Port of Go `TestQuerySeedsCloseRace` (`p2p/discover/database_seeder_race_test.go`).
    #[test]
    fn query_seeds_close_race() {
        let db = NodeDb::open("", VERSION as i64, test_node_id()).unwrap();
        for _ in 0..8 {
            db.update_last_ping(test_node_id(), SystemTime::now())
                .unwrap();
        }
        let d1 = Arc::clone(&db);
        let d2 = Arc::clone(&db);
        let d3 = Arc::clone(&db);
        let t1 = thread::spawn(move || {
            let _ = d1.query_seeds(4);
        });
        let t2 = thread::spawn(move || {
            let _ = d2.query_seeds(4);
        });
        let t3 = thread::spawn(move || {
            d3.close();
        });
        t1.join().unwrap();
        t2.join().unwrap();
        t3.join().unwrap();
    }

    #[test]
    fn persistent_version_mismatch_flushes_db() {
        let dir = ScratchDir::new("p2p_nodedb_ver").unwrap();
        let path = dir.path().to_str().unwrap();
        let id = test_node_id();
        {
            let db = NodeDb::open(path, 3, test_node_id()).unwrap();
            db.update_node(&Node::new(
                id,
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9)),
                30303,
                30303,
            ))
            .unwrap();
            db.close();
        }
        {
            let db = NodeDb::open(path, 4, test_node_id()).unwrap();
            assert!(db.node(id).is_none(), "old version data must be flushed");
            db.close();
        }
    }

    #[test]
    fn drop_without_close_exits_expirer_promptly() {
        let db = NodeDb::open("", 4, test_node_id()).unwrap();
        let weak = Arc::downgrade(&db);
        let start = std::time::Instant::now();
        drop(db);
        assert!(
            weak.upgrade().is_none(),
            "NodeDb must drop immediately without expirer holding a strong Arc"
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "Drop waited for cleanup cycle: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn persistent_corrupt_nodedb_is_quarantined_and_recreated() {
        let dir = ScratchDir::new("p2p_nodedb_corrupt").unwrap();
        let db_path = dir.path().join("nodedb");
        fs::create_dir_all(&db_path).unwrap();
        // Write invalid snapshot/legacy file to force open corruption recovery.
        fs::write(db_path.join("version"), b"corrupt-garbage-not-snap").unwrap();

        let id = test_node_id();
        let db = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id())
            .expect("corrupt nodeDB must be quarantined and recreated fresh");
        let n = Node::new(id, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42)), 30303, 30303);
        db.update_node(&n).unwrap();
        assert_eq!(db.node(id).unwrap(), n);
        db.close();

        // Confirm corrupt directory was moved aside rather than silently running in-memory.
        let quarantined: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("nodedb.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "corrupt dir should be quarantined");

        // Reopen persisted fresh DB to confirm durability on disk.
        let db2 = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();
        assert_eq!(db2.node(id).unwrap(), n);
        db2.close();
    }

    /// `PeerstoreDir` may name any directory, even the data directory. Without this it would be
    /// renamed with all that is in it.
    #[test]
    fn a_directory_that_holds_more_than_the_nodedb_is_not_moved_aside() {
        for names in [
            &["wallet/", "config.json"][..],
            &["libp2p-peerstore/"],
            &["peerdb.snap"],
        ] {
            let dir = ScratchDir::new("p2p_nodedb_shared").unwrap();
            let db_path = dir.path().join("peers");
            fs::create_dir(&db_path).unwrap();
            for name in names {
                match name.strip_suffix('/') {
                    Some(sub) => fs::create_dir(db_path.join(sub)).unwrap(),
                    None => fs::write(db_path.join(name), b"kept").unwrap(),
                }
            }
            let db = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();
            db.close();
            assert!(db_path.join(NODEDB_SNAP_FILE).is_file(), "{names:?}");
            for name in names {
                assert!(db_path.join(name).exists(), "{name} is gone");
            }
        }
    }

    #[test]
    fn locked_nodedb_returns_error_without_quarantine_and_preserves_data() {
        let dir = ScratchDir::new("p2p_nodedb_locked").unwrap();
        let db_path = dir.path().join("nodedb");
        let id = test_node_id();
        let n = Node::new(id, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 77)), 30303, 30303);

        let db1 = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();
        db1.update_node(&n).unwrap();

        // Opening a second handle while db1 holds ZENON.LOCK must return Err and MUST NOT
        // quarantine or rename the live database directory.
        assert!(
            NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).is_err(),
            "second open on locked nodeDB must fail"
        );
        let quarantined: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(
            quarantined.is_empty(),
            "locked nodeDB must NEVER be quarantined"
        );

        db1.close();
        drop(db1);

        // Reopen after unlock confirms stored records are completely intact.
        let db2 = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();
        assert_eq!(db2.node(id).unwrap(), n);
        db2.close();
    }

    #[test]
    fn persistent_rapid_writes_coalesce_and_persist_on_close() {
        let dir = ScratchDir::new("p2p_nodedb_coalesce").unwrap();
        let db_path = dir.path().join("nodedb");
        let db = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();

        let id = test_node_id();
        let node = Node::new(id, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 99)), 30303, 30303);
        db.update_node(&node).unwrap();

        // 100 rapid pong updates must coalesce in RAM rather than fsyncing AtomicSnapFile 100x.
        let start = Instant::now();
        let last_ts = UNIX_EPOCH + Duration::from_secs(1_700_000_100);
        for i in 0..100u64 {
            let ts = UNIX_EPOCH + Duration::from_secs(1_700_000_001 + i);
            db.update_last_pong(id, ts).unwrap();
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "100 rapid update_last_pong writes took {elapsed:?} (expected coalesced RAM writes, not per-write fsync)"
        );

        db.close();
        drop(db);

        let reopened = NodeDb::open(db_path.to_str().unwrap(), 4, test_node_id()).unwrap();
        assert_eq!(reopened.node(id).unwrap(), node);
        assert_eq!(reopened.last_pong(id), last_ts);
        reopened.close();
    }
}
