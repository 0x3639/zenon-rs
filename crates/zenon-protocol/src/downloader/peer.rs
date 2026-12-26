//! Active peer-set of the downloader, maintaining both failures as well as
//! reputation metrics to prioritize the block retrievals (Go
//! `protocol/downloader/peer.go`).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6) and `WyRand`.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::types::Hash;

use super::queue::FetchRequest;
use super::MAX_BLOCK_FETCH;
use crate::error::ProtocolError;

/// Boxed future alias (zero `futures` crate dependency).
pub type FetchFuture = Pin<Box<dyn Future<Output = Result<(), ProtocolError>> + Send + 'static>>;

/// Retrieves a batch of hashes from an origin hash (`relativeHashFetcherFn`).
pub type RelativeHashFetcherFn = Arc<dyn Fn(Hash) -> FetchFuture + Send + Sync>;
/// Retrieves a batch of hashes from an absolute position (`absoluteHashFetcherFn`).
pub type AbsoluteHashFetcherFn = Arc<dyn Fn(u64, usize) -> FetchFuture + Send + Sync>;
/// Retrieves a batch of blocks (`blockFetcherFn`).
pub type BlockFetcherFn = Arc<dyn Fn(Vec<Hash>) -> FetchFuture + Send + Sync>;

/// An active peer from which hashes and blocks are retrieved (`peer`).
pub(crate) struct Peer {
    pub(crate) id: String,
    #[allow(dead_code)]
    pub(crate) head: Hash,

    /// Current activity state of the peer (idle = 0, active = 1).
    pub(crate) idle: AtomicI32,
    /// Simple peer reputation.
    pub(crate) rep: AtomicI32,
    /// Number of blocks allowed to fetch per request.
    pub(crate) capacity: AtomicI32,
    /// Time instance when the last fetch was started (Go zero time = `None`).
    pub(crate) started: Mutex<Option<Instant>>,
    /// Set of hashes not to request (didn't have previously).
    pub(crate) ignored: Mutex<HashSet<Hash, RandomState>>,

    #[allow(dead_code)]
    pub(crate) get_rel_hashes: RelativeHashFetcherFn,
    pub(crate) get_abs_hashes: AbsoluteHashFetcherFn,
    pub(crate) get_blocks: BlockFetcherFn,

    pub(crate) version: i32,
}

impl Peer {
    pub(crate) fn new(
        id: &str,
        version: i32,
        head: Hash,
        get_rel_hashes: RelativeHashFetcherFn,
        get_abs_hashes: AbsoluteHashFetcherFn,
        get_blocks: BlockFetcherFn,
    ) -> Self {
        Self {
            id: id.to_string(),
            head,
            idle: AtomicI32::new(0),
            rep: AtomicI32::new(0),
            capacity: AtomicI32::new(1),
            started: Mutex::with_rank(None, lock_rank::L6),
            ignored: Mutex::with_rank(HashSet::with_hasher(RandomState::new()), lock_rank::L6),
            get_rel_hashes,
            get_abs_hashes,
            get_blocks,
            version,
        }
    }

    pub(crate) fn reset(&self) {
        self.idle.store(0, Ordering::SeqCst);
        self.capacity.store(1, Ordering::SeqCst);
        *self.ignored.lock() = HashSet::with_hasher(RandomState::new());
    }

    pub(crate) fn fetch(
        &self,
        request: &FetchRequest,
        spawn: impl FnOnce(FetchFuture),
    ) -> Result<(), ProtocolError> {
        if self
            .idle
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ProtocolError::AlreadyFetching);
        }
        *self.started.lock() = Some(Instant::now());

        let hashes: Vec<Hash> = request.hashes.keys().copied().collect();
        spawn((self.get_blocks)(hashes));

        Ok(())
    }

    /// Whether a request to the peer was not answered yet.
    pub(crate) fn is_active(&self) -> bool {
        self.idle.load(Ordering::SeqCst) != 0
    }

    fn since_started(&self) -> Option<Duration> {
        self.started.lock().map(|s| s.elapsed())
    }

    pub(crate) fn set_idle(&self, block_soft_ttl: Duration, block_hard_ttl: Duration) {
        let mut scale = 2.0f64;
        let exceeds = |ttl: Duration| match self.since_started() {
            Some(elapsed) => elapsed > ttl,
            None => true,
        };
        if exceeds(block_soft_ttl) {
            scale = 0.5;
            if exceeds(block_hard_ttl) {
                scale = 1.0 / MAX_BLOCK_FETCH as f64;
            }
        }
        loop {
            let prev = self.capacity.load(Ordering::SeqCst);
            let next = 1f64.max((MAX_BLOCK_FETCH as f64).min(prev as f64 * scale)) as i32;
            if self
                .capacity
                .compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                if next == 1 {
                    self.demote();
                }
                break;
            }
        }
        self.idle.store(0, Ordering::SeqCst);
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity.load(Ordering::SeqCst) as usize
    }

    pub(crate) fn promote(&self) {
        self.rep.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn demote(&self) {
        loop {
            let prev = self.rep.load(Ordering::SeqCst);
            let next = prev / 2;
            if self
                .rep
                .compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Peer {} [reputation {:3}, capacity {:3}, ignored {:4}]",
            self.id,
            self.rep.load(Ordering::SeqCst),
            self.capacity.load(Ordering::SeqCst),
            self.ignored.lock().len()
        )
    }
}

impl fmt::Debug for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The collection of active peers participating in block download (`peerSet`, C6 `RandomState`).
pub(crate) struct PeerSet {
    pub(crate) peers: RwLock<HashMap<String, Arc<Peer>, RandomState>>,
}

impl Default for PeerSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerSet {
    pub(crate) fn new() -> Self {
        Self {
            peers: RwLock::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
        }
    }

    pub(crate) fn reset(&self) {
        let peers = self.peers.read();
        for peer in peers.values() {
            peer.reset();
        }
    }

    pub(crate) fn register(&self, p: Arc<Peer>) -> Result<(), ProtocolError> {
        let mut peers = self.peers.write();
        if peers.contains_key(&p.id) {
            return Err(ProtocolError::AlreadyRegistered);
        }
        peers.insert(p.id.clone(), p);
        Ok(())
    }

    pub(crate) fn unregister(&self, id: &str) -> Result<(), ProtocolError> {
        let mut peers = self.peers.write();
        if peers.remove(id).is_none() {
            return Err(ProtocolError::NotRegistered);
        }
        Ok(())
    }

    pub(crate) fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.peers.read().get(id).cloned()
    }

    pub(crate) fn len(&self) -> usize {
        self.peers.read().len()
    }

    #[allow(dead_code)]
    pub(crate) fn all_peers(&self) -> Vec<Arc<Peer>> {
        self.peers.read().values().cloned().collect()
    }

    pub(crate) fn idle_peers(&self) -> Vec<Arc<Peer>> {
        let mut list: Vec<Arc<Peer>> = {
            let peers = self.peers.read();
            peers
                .values()
                .filter(|p| p.idle.load(Ordering::SeqCst) == 0)
                .cloned()
                .collect()
        };
        let mut rng = WyRand::from_entropy();
        rng.shuffle(&mut list);
        list.sort_by(|a, b| {
            b.rep
                .load(Ordering::SeqCst)
                .cmp(&a.rep.load(Ordering::SeqCst))
        });
        list
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn idle_peers_randomizes_equal_reputation_ties_and_preserves_order() {
        let set = PeerSet::new();
        let rel: RelativeHashFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));
        let abs: AbsoluteHashFetcherFn = Arc::new(|_, _| Box::pin(async { Ok(()) }));
        let blk: BlockFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));

        for i in 0..16 {
            let p = Arc::new(Peer::new(
                &format!("peer-{i}"),
                61,
                Hash::ZERO,
                Arc::clone(&rel),
                Arc::clone(&abs),
                Arc::clone(&blk),
            ));
            p.rep.store(100, Ordering::SeqCst);
            set.register(p).unwrap();
        }
        let top = Arc::new(Peer::new("peer-top", 61, Hash::ZERO, rel, abs, blk));
        top.rep.store(200, Ordering::SeqCst);
        set.register(top).unwrap();

        let mut second_ids = HashSet::new();
        for _ in 0..100 {
            let idle = set.idle_peers();
            assert_eq!(idle.len(), 17);
            assert_eq!(idle[0].id, "peer-top");
            second_ids.insert(idle[1].id.clone());
        }
        assert!(
            second_ids.len() > 1,
            "expected randomized tie-breaking among equal-reputation peers"
        );
    }
}
