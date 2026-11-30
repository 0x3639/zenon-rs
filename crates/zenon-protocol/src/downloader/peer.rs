//! Active peer-set of the downloader, maintaining both failures as well as
//! reputation metrics to prioritize the block retrievals (Go
//! `protocol/downloader/peer.go`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::{Mutex, RwLock};
use rand::seq::SliceRandom;
use tokio::time::{Duration, Instant};
use zenon_common::types::Hash;

use super::queue::FetchRequest;
use super::MAX_BLOCK_FETCH;
use crate::error::{Error, Sentinel};

/// Retrieves a batch of hashes from an origin hash (`relativeHashFetcherFn`).
pub type RelativeHashFetcherFn =
    Arc<dyn Fn(Hash) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;
/// Retrieves a batch of hashes from an absolute position (`absoluteHashFetcherFn`).
pub type AbsoluteHashFetcherFn =
    Arc<dyn Fn(u64, usize) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;
/// Retrieves a batch of blocks (`blockFetcherFn`).
pub type BlockFetcherFn =
    Arc<dyn Fn(Vec<Hash>) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;

pub static ERR_ALREADY_FETCHING: Sentinel = Sentinel::new("already fetching blocks from peer");
pub static ERR_ALREADY_REGISTERED: Sentinel = Sentinel::new("peer is already registered");
pub static ERR_NOT_REGISTERED: Sentinel = Sentinel::new("peer is not registered");

/// An active peer from which hashes and blocks are retrieved (`peer`).
pub(crate) struct Peer {
    /// Unique identifier of the peer.
    pub(crate) id: String,
    /// Hash of the peers latest known block.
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
    pub(crate) ignored: Mutex<HashSet<Hash>>,

    /// Method to retrieve a batch of hashes from an origin hash.
    #[allow(dead_code)]
    pub(crate) get_rel_hashes: RelativeHashFetcherFn,
    /// Method to retrieve a batch of hashes from an absolute position.
    pub(crate) get_abs_hashes: AbsoluteHashFetcherFn,
    /// Method to retrieve a batch of blocks.
    pub(crate) get_blocks: BlockFetcherFn,

    /// Eth protocol version number to switch strategies.
    pub(crate) version: i32,
}

impl Peer {
    /// Creates a new downloader peer, with specific hash and block retrieval
    /// mechanisms (`newPeer`).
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
            started: Mutex::new(None),
            ignored: Mutex::new(HashSet::new()),
            get_rel_hashes,
            get_abs_hashes,
            get_blocks,
            version,
        }
    }

    /// Clears the internal state of a peer entity (`Reset`).
    pub(crate) fn reset(&self) {
        self.idle.store(0, Ordering::SeqCst);
        self.capacity.store(1, Ordering::SeqCst);
        *self.ignored.lock() = HashSet::new();
    }

    /// Sends a block retrieval request to the remote peer (`Fetch`). `spawn`
    /// runs the request (Go `go p.getBlocks(hashes)`).
    pub(crate) fn fetch(
        &self,
        request: &FetchRequest,
        spawn: impl FnOnce(BoxFuture<'static, Result<(), Error>>),
    ) -> Result<(), Error> {
        // Short circuit if the peer is already fetching
        if self
            .idle
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Error::sentinel(&ERR_ALREADY_FETCHING));
        }
        *self.started.lock() = Some(Instant::now());

        // Convert the hash set to a retrievable slice
        let hashes: Vec<Hash> = request.hashes.keys().copied().collect();
        spawn((self.get_blocks)(hashes));

        Ok(())
    }

    /// Time elapsed since the last fetch started (Go `time.Since(p.started)`;
    /// the zero time is infinitely far in the past).
    fn since_started(&self) -> Option<Duration> {
        self.started.lock().map(|s| s.elapsed())
    }

    /// Sets the peer to idle, allowing it to execute new retrieval requests.
    /// Its block retrieval allowance will also be updated either up- or
    /// downwards, depending on whether the previous fetch completed in time or
    /// not (`SetIdle`).
    pub(crate) fn set_idle(&self, block_soft_ttl: Duration, block_hard_ttl: Duration) {
        // Update the peer's download allowance based on previous performance
        let mut scale = 2.0f64;
        let exceeds = |ttl: Duration| match self.since_started() {
            Some(elapsed) => elapsed > ttl,
            None => true,
        };
        if exceeds(block_soft_ttl) {
            scale = 0.5;
            if exceeds(block_hard_ttl) {
                scale = 1.0 / MAX_BLOCK_FETCH as f64; // reduces capacity to 1
            }
        }
        loop {
            // Calculate the new download bandwidth allowance
            let prev = self.capacity.load(Ordering::SeqCst);
            let next = 1f64.max((MAX_BLOCK_FETCH as f64).min(prev as f64 * scale)) as i32;

            // Try to update the old value
            if self
                .capacity
                .compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                // If we're having problems at 1 capacity, try to find better peers
                if next == 1 {
                    self.demote();
                }
                break;
            }
        }
        // Set the peer to idle to allow further block requests
        self.idle.store(0, Ordering::SeqCst);
    }

    /// Retrieves the peers block download allowance based on its previously
    /// discovered bandwidth capacity (`Capacity`).
    pub(crate) fn capacity(&self) -> usize {
        self.capacity.load(Ordering::SeqCst) as usize
    }

    /// Increases the peer's reputation (`Promote`).
    pub(crate) fn promote(&self) {
        self.rep.fetch_add(1, Ordering::SeqCst);
    }

    /// Decreases the peer's reputation or leaves it at 0 (`Demote`).
    pub(crate) fn demote(&self) {
        loop {
            // Calculate the new reputation value
            let prev = self.rep.load(Ordering::SeqCst);
            let next = prev / 2;

            // Try to update the old value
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

/// The collection of active peer participating in the block download
/// procedure (`peerSet`).
#[derive(Default)]
pub(crate) struct PeerSet {
    pub(crate) peers: RwLock<HashMap<String, Arc<Peer>>>,
}

impl PeerSet {
    /// Creates a new peer set top track the active download sources
    /// (`newPeerSet`).
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Iterates over the current peer set, and resets each of the known peers
    /// to prepare for a next batch of block retrieval (`Reset`).
    pub(crate) fn reset(&self) {
        let peers = self.peers.read();
        for peer in peers.values() {
            peer.reset();
        }
    }

    /// Injects a new peer into the working set, or returns an error if the
    /// peer is already known (`Register`).
    pub(crate) fn register(&self, p: Arc<Peer>) -> Result<(), Error> {
        let mut peers = self.peers.write();
        if peers.contains_key(&p.id) {
            return Err(Error::sentinel(&ERR_ALREADY_REGISTERED));
        }
        peers.insert(p.id.clone(), p);
        Ok(())
    }

    /// Removes a remote peer from the active set, disabling any further
    /// actions to/from that particular entity (`Unregister`).
    pub(crate) fn unregister(&self, id: &str) -> Result<(), Error> {
        let mut peers = self.peers.write();
        if peers.remove(id).is_none() {
            return Err(Error::sentinel(&ERR_NOT_REGISTERED));
        }
        Ok(())
    }

    /// Retrieves the registered peer with the given id (`Peer`).
    pub(crate) fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.peers.read().get(id).cloned()
    }

    /// Returns the current number of peers in the set (`Len`).
    pub(crate) fn len(&self) -> usize {
        self.peers.read().len()
    }

    /// Retrieves a flat list of all the peers within the set (`AllPeers`).
    #[allow(dead_code)]
    pub(crate) fn all_peers(&self) -> Vec<Arc<Peer>> {
        self.peers.read().values().cloned().collect()
    }

    /// Retrieves a flat list of all the currently idle peers within the active
    /// peer set, ordered by their reputation (`IdlePeers`). Shuffled before
    /// sorting so equal-throughput ties break randomly like Go map iteration.
    pub(crate) fn idle_peers(&self) -> Vec<Arc<Peer>> {
        let mut list: Vec<Arc<Peer>> = {
            let peers = self.peers.read();
            peers
                .values()
                .filter(|p| p.idle.load(Ordering::SeqCst) == 0)
                .cloned()
                .collect()
        };
        list.shuffle(&mut rand::thread_rng());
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
        // One strictly higher-reputation peer must always stay first.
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
