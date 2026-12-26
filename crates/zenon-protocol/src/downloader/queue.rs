//! Block download scheduler to collect download tasks and schedule them in an
//! ordered and throttled way (Go `protocol/downloader/queue.go`).
//!
//! All hash and peer maps use `std::collections::hash_map::RandomState` (C6).

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::types::Hash;
use zenon_common::zwarn;
use zenon_nom::DetailedMomentum;

use super::peer::Peer;
use super::{Block, Session, MAX_BLOCK_FETCH};
use crate::error::ProtocolError;
use crate::prque::Prque;

/// Default maximum number of blocks to cache before throttling the download
/// (`blockCacheLimit = 32 * MaxBlockFetch`).
pub const DEFAULT_BLOCK_CACHE_LIMIT: usize = 32 * MAX_BLOCK_FETCH;

/// A currently running block retrieval operation (`fetchRequest`).
#[derive(Clone)]
pub(crate) struct FetchRequest {
    pub(crate) peer: Arc<Peer>,
    pub(crate) hashes: HashMap<Hash, i64, RandomState>,
    pub(crate) time: Instant,
}

pub(crate) struct QueueState {
    pub(crate) hash_pool: HashMap<Hash, i64, RandomState>,
    pub(crate) hash_queue: Prque<Hash>,
    pub(crate) hash_counter: i64,
    pub(crate) pend_pool: HashMap<String, FetchRequest, RandomState>,
    pub(crate) block_pool: HashMap<Hash, u64, RandomState>,
    /// Taken for import and not done with yet. Survives a reset: the import runs on.
    pub(crate) importing: HashSet<Hash, RandomState>,
    pub(crate) block_cache: Vec<Option<Block>>,
    pub(crate) block_offset: u64,
    pub(crate) session: Option<Arc<Session>>,
    pub(crate) block_cache_limit: usize,
}

/// Download queue scheduling hashes and caching downloaded blocks (`queue`).
pub(crate) struct Queue {
    pub(crate) state: RwLock<QueueState>,
}

impl Queue {
    pub(crate) fn new(block_cache_limit: usize) -> Self {
        Self {
            state: RwLock::with_rank(
                QueueState {
                    hash_pool: HashMap::with_hasher(RandomState::new()),
                    hash_queue: Prque::new(),
                    hash_counter: 0,
                    pend_pool: HashMap::with_hasher(RandomState::new()),
                    block_pool: HashMap::with_hasher(RandomState::new()),
                    importing: HashSet::with_hasher(RandomState::new()),
                    block_cache: vec![None; block_cache_limit],
                    block_offset: 0,
                    session: None,
                    block_cache_limit,
                },
                lock_rank::L5,
            ),
        }
    }

    pub(crate) fn reset(&self) {
        let mut q = self.state.write();
        q.hash_pool = HashMap::with_hasher(RandomState::new());
        q.hash_queue.reset();
        q.hash_counter = 0;

        q.pend_pool = HashMap::with_hasher(RandomState::new());

        q.block_pool = HashMap::with_hasher(RandomState::new());
        q.block_offset = 0;
        let limit = q.block_cache_limit;
        q.block_cache = vec![None; limit];

        q.session = None;
    }

    pub(crate) fn set_session(&self, s: Option<Arc<Session>>) {
        let mut q = self.state.write();
        q.session = s;
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        let q = self.state.read();
        (q.hash_pool.len(), q.block_pool.len())
    }

    pub(crate) fn pending(&self) -> usize {
        self.state.read().hash_queue.size()
    }

    pub(crate) fn block_offset(&self) -> u64 {
        self.state.read().block_offset
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.state.read().pend_pool.len()
    }

    pub(crate) fn reserve_space(&self) -> isize {
        let q = self.state.read();
        (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize
    }

    pub(crate) fn throttle(&self) -> bool {
        let q = self.state.read();
        let pending: usize = q.pend_pool.values().map(|r| r.hashes.len()).sum();
        pending as isize >= q.block_cache.len() as isize - q.block_pool.len() as isize
    }

    pub(crate) fn no_progress(
        &self,
        space_at_loop: isize,
        importing: bool,
    ) -> Option<ProtocolError> {
        let q = self.state.read();

        let pending: usize = q.pend_pool.values().map(|r| r.hashes.len()).sum();
        if pending as isize >= q.block_cache.len() as isize - q.block_pool.len() as isize {
            return None;
        }
        if !q.pend_pool.is_empty() {
            return None;
        }
        let space = (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize;
        if space_at_loop > 0 && space > 0 {
            return Some(ProtocolError::PeersUnavailable);
        }
        if space <= 0 && !q.block_cache.is_empty() && q.block_cache[0].is_none() && !importing {
            return Some(ProtocolError::StallCacheFull);
        }
        None
    }

    pub(crate) fn has(&self, hash: Hash) -> bool {
        let q = self.state.read();
        q.hash_pool.contains_key(&hash) || q.block_pool.contains_key(&hash)
    }

    /// The hashes of `blocks` that belong to the session: queued, cached or being
    /// imported, whoever sent this copy (`claimLocked`).
    pub(crate) fn claimed(&self, blocks: &[Arc<DetailedMomentum>]) -> HashSet<Hash> {
        let q = self.state.read();
        blocks
            .iter()
            .map(|dm| dm.momentum.hash)
            .filter(|h| {
                q.hash_pool.contains_key(h)
                    || q.block_pool.contains_key(h)
                    || q.importing.contains(h)
            })
            .collect()
    }

    /// Ends the import of the blocks [`Queue::take_blocks`] returned last.
    pub(crate) fn finish_import(&self) {
        self.state.write().importing.clear();
    }

    pub(crate) fn insert(&self, hashes: &[Hash], fifo: bool) -> Vec<Hash> {
        let mut q = self.state.write();

        let mut inserts = Vec::with_capacity(hashes.len());
        for &hash in hashes {
            if let Some(&old) = q.hash_pool.get(&hash) {
                zwarn!(
                    target: targets::PROTOCOL,
                    hash = %hash,
                    index = old,
                    "Hash already scheduled"
                );
                continue;
            }
            q.hash_counter += 1;
            inserts.push(hash);

            let counter = q.hash_counter;
            q.hash_pool.insert(hash, counter);
            if fifo {
                q.hash_queue.push(hash, -(counter as f32));
            } else {
                q.hash_queue.push(hash, counter as f32);
            }
        }
        inserts
    }

    pub(crate) fn get_head_block(&self) -> Option<Block> {
        let q = self.state.read();
        q.block_cache.first().and_then(|b| b.clone())
    }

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

    /// Takes the blocks at the head of the cache for import. The ones taken before
    /// are done with.
    pub(crate) fn take_blocks(&self) -> Vec<Block> {
        let mut q = self.state.write();
        q.importing.clear();

        let mut blocks = Vec::new();
        let mut taken = 0usize;
        while taken < q.block_cache.len() {
            let Some(block) = q.block_cache[taken].take() else {
                break;
            };
            let hash = block.raw_block.momentum.hash;
            q.block_pool.remove(&hash);
            q.importing.insert(hash);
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

    pub(crate) fn reserve(&self, p: &Arc<Peer>, count: usize) -> Option<FetchRequest> {
        let mut q = self.state.write();

        if q.hash_queue.empty() {
            return None;
        }
        if q.pend_pool.contains_key(&p.id) {
            return None;
        }
        let mut space = (q.block_cache.len() / 2) as isize - q.block_pool.len() as isize;
        if space == 0 {
            return None;
        }

        for request in q.pend_pool.values() {
            space -= request.hashes.len() as isize;
        }

        let mut send: HashMap<Hash, i64, RandomState> = HashMap::with_hasher(RandomState::new());
        let mut skip: HashMap<Hash, i64, RandomState> = HashMap::with_hasher(RandomState::new());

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
        for (hash, index) in skip {
            q.hash_queue.push(hash, index as f32);
        }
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

    pub(crate) fn cancel(&self, request: &FetchRequest) {
        let mut q = self.state.write();
        for (&hash, &index) in &request.hashes {
            q.hash_queue.push(hash, index as f32);
        }
        q.pend_pool.remove(&request.peer.id);
    }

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

    pub(crate) fn deliver(
        &self,
        id: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
    ) -> Result<(), ProtocolError> {
        let mut q = self.state.write();

        let Some(pending) = q.pend_pool.get(id) else {
            return Err(ProtocolError::NoFetchesPending);
        };
        // A reply naming nothing this request asked for answers another one, e.g.
        // the fetcher's: the request stays open.
        if !blocks.is_empty()
            && !blocks
                .iter()
                .any(|dm| pending.hashes.contains_key(&dm.momentum.hash))
        {
            return Err(ProtocolError::StaleDelivery);
        }
        let Some(mut request) = q.pend_pool.remove(id) else {
            return Err(ProtocolError::NoFetchesPending);
        };

        if blocks.is_empty() {
            let mut ignored = request.peer.ignored.lock();
            for &hash in request.hashes.keys() {
                ignored.insert(hash);
            }
        }

        let mut errs: Vec<String> = Vec::new();
        for detailed in blocks {
            let hash = detailed.momentum.hash;
            let height = detailed.momentum.height;
            if !request.hashes.contains_key(&hash) {
                errs.push(format!("non-requested block {}", hash));
                continue;
            }
            let Some(offset) = height.checked_sub(q.block_offset) else {
                return Err(ProtocolError::InvalidChain);
            };
            let Ok(index) = usize::try_from(offset) else {
                return Err(ProtocolError::InvalidChain);
            };
            if index >= q.block_cache.len() {
                return Err(ProtocolError::InvalidChain);
            }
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
        for (hash, index) in request.hashes {
            q.hash_queue.push(hash, index as f32);
        }
        if !errs.is_empty() {
            return Err(ProtocolError::msg(format!("multiple failures: {:?}", errs)));
        }
        Ok(())
    }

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
            assert!(matches!(err, ProtocolError::InvalidChain), "got {err}");
        }
    }
}
