//! Block download scheduler to collect download tasks and schedule them in an
//! ordered and throttled way (Go `protocol/downloader/queue.go`).

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::time::{Duration, Instant};
use tracing::warn;
use zenon_common::types::Hash;
use zenon_nom::DetailedMomentum;

use super::peer::Peer;
use super::{
    Block, Session, ERR_INVALID_CHAIN, ERR_PEERS_UNAVAILABLE, ERR_STALL_CACHE_FULL, MAX_BLOCK_FETCH,
};
use crate::error::{Error, Sentinel};
use crate::prque::Prque;

/// Default maximum number of blocks to cache before throttling the download
/// (`blockCacheLimit = 32 * MaxBlockFetch`).
pub const DEFAULT_BLOCK_CACHE_LIMIT: usize = 32 * MAX_BLOCK_FETCH;

pub static ERR_NO_FETCHES_PENDING: Sentinel = Sentinel::new("no fetches pending");
pub static ERR_STALE_DELIVERY: Sentinel = Sentinel::new("stale delivery");

/// A currently running block retrieval operation (`fetchRequest`).
#[derive(Clone)]
pub(crate) struct FetchRequest {
    /// Peer to which the request was sent.
    pub(crate) peer: Arc<Peer>,
    /// Requested hashes with their insertion index (priority).
    pub(crate) hashes: HashMap<Hash, i64>,
    /// Time when the request was made.
    pub(crate) time: Instant,
}

pub(crate) struct QueueState {
    /// Pending hashes, mapping to their insertion index (priority).
    pub(crate) hash_pool: HashMap<Hash, i64>,
    /// Priority queue of the block hashes to fetch.
    pub(crate) hash_queue: Prque<Hash>,
    /// Counter indexing the added hashes to ensure retrieval order.
    pub(crate) hash_counter: i64,

    /// Currently pending block retrieval operations.
    pub(crate) pend_pool: HashMap<String, FetchRequest>,

    /// Hash-set of the downloaded data blocks, mapping to cache indexes.
    pub(crate) block_pool: HashMap<Hash, u64>,
    /// Downloaded but not yet delivered blocks.
    pub(crate) block_cache: Vec<Option<Block>>,
    /// Offset of the first cached block in the block-chain.
    pub(crate) block_offset: u64,

    /// Session whose hash list is being scheduled; tags every delivered block.
    pub(crate) session: Option<Arc<Session>>,

    /// Configured block cache capacity (`blockCacheLimit`).
    pub(crate) block_cache_limit: usize,
}

/// Download queue scheduling hashes and caching downloaded blocks (`queue`).
pub(crate) struct Queue {
    pub(crate) state: RwLock<QueueState>,
}

impl Queue {
    /// Creates a new download queue for scheduling block retrieval (`newQueue`).
    pub(crate) fn new(block_cache_limit: usize) -> Self {
        Self {
            state: RwLock::new(QueueState {
                hash_pool: HashMap::new(),
                hash_queue: Prque::new(),
                hash_counter: 0,
                pend_pool: HashMap::new(),
                block_pool: HashMap::new(),
                block_cache: vec![None; block_cache_limit],
                block_offset: 0,
                session: None,
                block_cache_limit,
            }),
        }
    }

    /// Clears out the queue contents (`Reset`).
    pub(crate) fn reset(&self) {
        let mut q = self.state.write();
        q.hash_pool = HashMap::new();
        q.hash_queue.reset();
        q.hash_counter = 0;

        q.pend_pool = HashMap::new();

        q.block_pool = HashMap::new();
        q.block_offset = 0;
        let limit = q.block_cache_limit;
        q.block_cache = vec![None; limit];

        q.session = None;
    }

    /// Records the session whose hashes are scheduled from here on (`SetSession`).
    /// `deliver` tags every block with it. `reset` clears it together with the
    /// cache, under the same lock, so the blocks in the cache always carry the
    /// session that filed them.
    pub(crate) fn set_session(&self, s: Option<Arc<Session>>) {
        let mut q = self.state.write();
        q.session = s;
    }

    /// Retrieves the number of hashes in the queue, returning separately for
    /// pending and already downloaded (`Size`).
    pub(crate) fn size(&self) -> (usize, usize) {
        let q = self.state.read();
        (q.hash_pool.len(), q.block_pool.len())
    }

    /// Retrieves the number of hashes pending for retrieval (`Pending`).
    pub(crate) fn pending(&self) -> usize {
        self.state.read().hash_queue.size()
    }

    /// Retrieves the height of the first cached block: it advances only when
    /// `take_blocks` hands a contiguous run over to the import worker
    /// (`BlockOffset`).
    pub(crate) fn block_offset(&self) -> u64 {
        self.state.read().block_offset
    }

    /// Retrieves the number of fetch requests currently in flight (`InFlight`).
    pub(crate) fn in_flight(&self) -> usize {
        self.state.read().pend_pool.len()
    }

    /// Returns how many more blocks fit into the cache before `reserve` starts
    /// returning `None`: half the cache minus the blocks already downloaded
    /// (`ReserveSpace`).
    pub(crate) fn reserve_space(&self) -> isize {
        let q = self.state.read();
        (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize
    }

    /// Checks if the download should be throttled (active block fetches exceed
    /// block cache) (`Throttle`).
    pub(crate) fn throttle(&self) -> bool {
        let q = self.state.read();
        let pending: usize = q.pend_pool.values().map(|r| r.hashes.len()).sum();
        pending as isize >= q.block_cache.len() as isize - q.block_pool.len() as isize
    }

    /// Reports whether the block-fetch phase is stuck and which session-ending
    /// error applies, or `None` if the phase can still advance (`NoProgress`).
    pub(crate) fn no_progress(&self, space_at_loop: isize, importing: bool) -> Option<Error> {
        let q = self.state.read();

        // Not stuck while throttled (Throttle).
        let pending: usize = q.pend_pool.values().map(|r| r.hashes.len()).sum();
        if pending as isize >= q.block_cache.len() as isize - q.block_pool.len() as isize {
            return None;
        }
        // Not stuck while requests are in flight (InFlight).
        if !q.pend_pool.is_empty() {
            return None;
        }
        let space = (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize;
        if space_at_loop > 0 && space > 0 {
            return Some(Error::sentinel(&ERR_PEERS_UNAVAILABLE));
        }
        if space <= 0 && !q.block_cache.is_empty() && q.block_cache[0].is_none() && !importing {
            return Some(Error::sentinel(&ERR_STALL_CACHE_FULL));
        }
        None
    }

    /// Checks if a hash is within the download queue or not (`Has`).
    pub(crate) fn has(&self, hash: Hash) -> bool {
        let q = self.state.read();
        q.hash_pool.contains_key(&hash) || q.block_pool.contains_key(&hash)
    }

    /// Adds a set of hashes for the download queue for scheduling, returning
    /// the new hashes encountered (`Insert`).
    pub(crate) fn insert(&self, hashes: &[Hash], fifo: bool) -> Vec<Hash> {
        let mut q = self.state.write();

        let mut inserts = Vec::with_capacity(hashes.len());
        for &hash in hashes {
            // Skip anything we already have
            if let Some(&old) = q.hash_pool.get(&hash) {
                warn!(%hash, index = old, "Hash already scheduled");
                continue;
            }
            // Update the counters and insert the hash
            q.hash_counter += 1;
            inserts.push(hash);

            let counter = q.hash_counter;
            q.hash_pool.insert(hash, counter);
            if fifo {
                // Negated priority: prque pops the GREATEST priority, so the
                // earliest inserted hash schedules first.
                q.hash_queue.push(hash, -(counter as f32));
            } else {
                // Newest inserted schedules first.
                q.hash_queue.push(hash, counter as f32);
            }
        }
        inserts
    }

    /// Retrieves the first block from the cache, or `None` if it hasn't been
    /// downloaded yet (or simply non existent) (`GetHeadBlock`).
    pub(crate) fn get_head_block(&self) -> Option<Block> {
        let q = self.state.read();
        q.block_cache.first().and_then(|b| b.clone())
    }

    /// Retrieves a downloaded block, or `None` if non-existent (`GetBlock`).
    #[allow(dead_code)]
    pub(crate) fn get_block(&self, hash: Hash) -> Option<Block> {
        let q = self.state.read();
        let &index = q.block_pool.get(&hash)?;
        if q.block_offset <= index
            && index < q.block_offset.saturating_add(q.block_cache.len() as u64)
        {
            return q.block_cache[(index - q.block_offset) as usize].clone();
        }
        None
    }

    /// Retrieves and permanently removes a batch of blocks from the cache
    /// (`TakeBlocks`).
    pub(crate) fn take_blocks(&self) -> Vec<Block> {
        let mut q = self.state.write();

        let mut blocks = Vec::new();
        let mut taken = 0usize;
        while taken < q.block_cache.len() {
            let Some(block) = q.block_cache[taken].take() else {
                break;
            };
            q.block_pool.remove(&block.raw_block.momentum.hash);
            blocks.push(block);
            taken += 1;
        }
        if taken > 0 {
            let cache_len = q.block_cache.len();
            for i in 0..(cache_len - taken) {
                q.block_cache[i] = q.block_cache[i + taken].take();
            }
            q.block_offset += taken as u64;
        }
        blocks
    }

    /// Reserves a set of hashes for the given peer, skipping any previously
    /// failed download (`Reserve`).
    pub(crate) fn reserve(&self, p: &Arc<Peer>, count: usize) -> Option<FetchRequest> {
        let mut q = self.state.write();

        // Short circuit if the pool has been depleted, or if the peer's already
        // downloading something (sanity check not to corrupt state)
        if q.hash_queue.empty() {
            return None;
        }
        if q.pend_pool.contains_key(&p.id) {
            return None;
        }
        // Calculate an upper limit on the hashes we might fetch (i.e. throttling)
        let mut space = (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize;
        if space == 0 {
            return None;
        }

        for request in q.pend_pool.values() {
            space -= request.hashes.len() as isize;
        }

        // Retrieve a batch of hashes, skipping previously failed ones
        let mut send: HashMap<Hash, i64> = HashMap::new();
        let mut skip: HashMap<Hash, i64> = HashMap::new();

        {
            let ignored = p.ignored.lock();
            let mut proc: isize = 0;
            while proc < space && send.len() < count && !q.hash_queue.empty() {
                if let Some((hash, priority)) = q.hash_queue.pop() {
                    let prio = priority as i64;
                    if ignored.contains(&hash) {
                        skip.insert(hash, prio);
                    } else {
                        send.insert(hash, prio);
                    }
                }
                proc += 1;
            }
        }
        // Merge all the skipped hashes back
        for (hash, index) in skip {
            q.hash_queue.push(hash, index as f32);
        }
        // Assemble and return the block download request
        if send.is_empty() {
            return None;
        }
        let request = FetchRequest {
            peer: Arc::clone(p),
            hashes: send,
            time: Instant::now(),
        };
        q.pend_pool.insert(p.id.clone(), request.clone());

        Some(request)
    }

    /// Aborts a fetch request, returning all pending hashes to the queue
    /// (`Cancel`).
    pub(crate) fn cancel(&self, request: &FetchRequest) {
        let mut q = self.state.write();
        for (&hash, &index) in &request.hashes {
            q.hash_queue.push(hash, index as f32);
        }
        q.pend_pool.remove(&request.peer.id);
    }

    /// Checks for in flight requests that exceeded a timeout allowance,
    /// canceling them and returning the responsible peers for penalization
    /// (`Expire`).
    pub(crate) fn expire(&self, timeout: Duration) -> Vec<String> {
        let mut q = self.state.write();

        let mut peers = Vec::new();
        let mut to_repush: Vec<(Hash, f32)> = Vec::new();
        for (id, request) in &q.pend_pool {
            if request.time.elapsed() > timeout {
                for (&hash, &index) in &request.hashes {
                    to_repush.push((hash, index as f32));
                }
                peers.push(id.clone());
            }
        }
        for (hash, prio) in to_repush {
            q.hash_queue.push(hash, prio);
        }
        for id in &peers {
            q.pend_pool.remove(id);
        }
        peers
    }

    /// Injects a block retrieval response into the download queue (`Deliver`).
    pub(crate) fn deliver(
        &self,
        id: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
    ) -> Result<(), Error> {
        let mut q = self.state.write();

        // Short circuit if the blocks were never requested
        let Some(mut request) = q.pend_pool.remove(id) else {
            return Err(Error::sentinel(&ERR_NO_FETCHES_PENDING));
        };

        // If no blocks were retrieved, mark them as unavailable for the origin peer
        if blocks.is_empty() {
            let mut ignored = request.peer.ignored.lock();
            for &hash in request.hashes.keys() {
                ignored.insert(hash);
            }
        }

        // Iterate over the downloaded blocks and add each of them
        let total_blocks = blocks.len();
        let mut errs: Vec<String> = Vec::new();
        for detailed in blocks {
            // Skip any blocks that were not requested
            let hash = detailed.momentum.hash;
            let height = detailed.momentum.height;
            if !request.hashes.contains_key(&hash) {
                errs.push(format!("non-requested block {}", hash));
                continue;
            }
            // If a requested block falls out of the range, the hash chain is invalid
            let Some(offset) = height.checked_sub(q.block_offset) else {
                return Err(Error::sentinel(&ERR_INVALID_CHAIN));
            };
            let Ok(index) = usize::try_from(offset) else {
                return Err(Error::sentinel(&ERR_INVALID_CHAIN));
            };
            if index >= q.block_cache.len() {
                return Err(Error::sentinel(&ERR_INVALID_CHAIN));
            }
            // Otherwise merge the block and mark the hash block
            let session = q.session.clone();
            q.block_cache[index] = Some(Block {
                raw_block: detailed,
                origin_peer: id.to_string(),
                session,
            });
            request.hashes.remove(&hash);
            q.hash_pool.remove(&hash);
            q.block_pool.insert(hash, height);
        }
        // Return all failed or missing fetches to the queue
        for (hash, index) in request.hashes {
            q.hash_queue.push(hash, index as f32);
        }
        // If none of the blocks were good, it's a stale delivery
        if !errs.is_empty() {
            if errs.len() == total_blocks {
                return Err(Error::sentinel(&ERR_STALE_DELIVERY));
            }
            return Err(Error::msg(format!("multiple failures: {:?}", errs)));
        }
        Ok(())
    }

    /// Configures the block cache offset to allow accepting inbound blocks
    /// (`Prepare`).
    pub(crate) fn prepare(&self, offset: u64) {
        let mut q = self.state.write();
        if q.block_offset < offset {
            q.block_offset = offset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zenon_nom::{DetailedMomentum, Momentum};

    use crate::downloader::peer::Peer;

    /// Regression test: an untrusted peer sending a requested block whose height
    /// is `i64::MIN as u64` (or below `block_offset` / above cache range) must
    /// return `ERR_INVALID_CHAIN` cleanly without panicking on signed subtraction.
    #[test]
    fn deliver_rejects_extreme_heights_without_overflow_panic() {
        for bad_height in [0u64, i64::MIN as u64, (i64::MIN as u64) + 1, u64::MAX] {
            let q = Queue::new(16);
            q.prepare(2);
            let mut m = Momentum {
                height: bad_height,
                ..Default::default()
            };
            m.hash = m.compute_hash();
            let hash = m.hash;
            q.insert(&[hash], true);

            let peer = Arc::new(Peer::new(
                "p1",
                61,
                hash,
                Arc::new(|_| Box::pin(async { Ok(()) })),
                Arc::new(|_, _| Box::pin(async { Ok(()) })),
                Arc::new(|_| Box::pin(async { Ok(()) })),
            ));
            let req = q.reserve(&peer, 1).expect("reserve");
            assert!(req.hashes.contains_key(&hash));

            let dm = Arc::new(DetailedMomentum::new(m, Vec::new()));
            let err = q
                .deliver("p1", vec![dm])
                .expect_err("extreme height must be rejected");
            assert!(err.is(&ERR_INVALID_CHAIN), "got {err}");
        }
    }
}
