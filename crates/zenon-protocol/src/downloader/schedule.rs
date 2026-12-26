//! What a session asks its peers for, and what it hands to the importer.

use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::types::Hash;

use super::{
    BlockRequest, CachedBlock, Downloader, State, SyncPeer, Window, BLOCK_CACHE_LIMIT,
    BLOCK_HARD_TTL, BLOCK_SOFT_TTL, BLOCK_THROTTLE_THRESHOLD, HEAD_OF_LINE_PRIORITY_SLOTS,
    MAX_BLOCK_FETCH, MAX_PEER_MAX_INFLIGHT,
};

/// A `GetBlocksMsg` to send once the state lock is released.
pub(super) struct BlockJob {
    pub(super) peer: Arc<dyn SyncPeer>,
    pub(super) request: u64,
    pub(super) hashes: Vec<Hash>,
}

impl Window {
    /// Queues `hash` at `height` unless another hash holds that height.
    pub(super) fn queue_hash(&mut self, hash: Hash, height: u64) -> bool {
        match self.order.entry(height) {
            std::collections::btree_map::Entry::Occupied(_) => false,
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(hash);
                self.queued.insert(hash, height);
                true
            }
        }
    }

    /// Forgets that `request` is fetching `hash`. A newer request for it, sent to a second
    /// peer, keeps its own entry.
    pub(super) fn release_pending(&mut self, hash: &Hash, request: u64) {
        if self.pending.get(hash) == Some(&request) {
            self.pending.remove(hash);
            self.hedge.remove(hash);
        }
    }

    /// Forgets every request of `id`, so its hashes can be asked for again and a late reply
    /// is unsolicited.
    pub(super) fn reclaim_requests(&mut self, id: &str) {
        for request in self.requests.remove(id).unwrap_or_default() {
            for hash in &request.hashes {
                self.release_pending(hash, request.id);
            }
        }
    }

    /// Removes a request that is still in flight.
    pub(super) fn take_request(&mut self, id: &str, request: u64) -> Option<BlockRequest> {
        let requests = self.requests.get_mut(id)?;
        let at = requests.iter().position(|r| r.id == request)?;
        let taken = requests.remove(at);
        if requests.is_empty() {
            self.requests.remove(id);
        }
        Some(taken)
    }

    pub(super) fn in_flight(&self, id: &str) -> usize {
        self.requests.get(id).map_or(0, Vec::len)
    }

    /// Makes room for a momentum queued at `height` by evicting cached ones above it, highest
    /// first. When that is not enough nothing is evicted and it reports false, except for the
    /// next momentum to import, which is always admitted. Evicted hashes stay queued.
    pub(super) fn reserve_cache(&mut self, height: u64, head_of_line: bool) -> bool {
        if self.cache.len() < BLOCK_CACHE_LIMIT {
            return true;
        }
        let mut above: Vec<(u64, Hash)> = self
            .cache
            .keys()
            .filter_map(|h| self.queued.get(h).map(|&at| (at, *h)))
            .filter(|&(at, _)| at > height)
            .collect();
        if !head_of_line && self.cache.len() - above.len() >= BLOCK_CACHE_LIMIT {
            return false;
        }
        above.sort_unstable_by_key(|&(at, _)| std::cmp::Reverse(at));
        for (_, hash) in above {
            if self.cache.len() < BLOCK_CACHE_LIMIT {
                break;
            }
            self.cache.remove(&hash);
        }
        true
    }

    /// The number of consecutive cached momentums at the front of the queue, `limit` at most,
    /// and the height of the last.
    pub(super) fn ready_prefix(&self, limit: usize) -> (usize, u64) {
        self.order
            .iter()
            .take(limit)
            .take_while(|(_, hash)| self.cache.contains_key(hash))
            .fold((0, 0), |(count, _), (&height, _)| (count + 1, height))
    }

    /// Takes up to `limit` consecutive cached momentums from the front of the queue and marks
    /// them as importing.
    pub(super) fn take_ready(&mut self, limit: usize) -> Vec<CachedBlock> {
        let mut ready = Vec::new();
        while ready.len() < limit {
            let Some((_, &hash)) = self.order.first_key_value() else {
                break;
            };
            let Some(CachedBlock { dm, deliverer }) = self.cache.remove(&hash) else {
                break;
            };
            self.order.pop_first();
            self.queued.remove(&hash);
            self.pending.remove(&hash);
            self.hedge.remove(&hash);
            self.retry_on_origin.remove(&hash);
            self.importing.insert(hash);
            ready.push(CachedBlock { dm, deliverer });
        }
        ready
    }
}

impl Downloader {
    /// Gives up block requests past [`BLOCK_HARD_TTL`] and offers those past
    /// [`BLOCK_SOFT_TTL`] to a second peer.
    pub(super) fn expire_block_requests(state: &mut State, now: Instant) {
        let Some(session) = state.session.as_mut() else {
            return;
        };
        let window = &mut session.window;
        let mut late: Vec<(Arc<str>, u64)> = Vec::new();
        for (id, requests) in &mut window.requests {
            for request in requests {
                let age = now.saturating_duration_since(request.sent_at);
                if age >= BLOCK_HARD_TTL {
                    late.push((Arc::clone(id), request.id));
                } else if age >= BLOCK_SOFT_TTL && !request.hedged {
                    request.hedged = true;
                    for hash in &request.hashes {
                        if !window.cache.contains_key(hash) {
                            window.hedge.insert(*hash, Arc::clone(id));
                        }
                    }
                }
            }
        }
        let alone = state.peers.len() <= 1;
        for (id, request) in late {
            let Some(request) = window.take_request(&id, request) else {
                continue;
            };
            for hash in &request.hashes {
                window.release_pending(hash, request.id);
            }
            if let Some(rec) = state.peers.get_mut(&id) {
                rec.max_inflight = 1;
                // Not the only peer, and nothing from it lately.
                let silent = rec
                    .last_delivered
                    .is_none_or(|at| now.saturating_duration_since(at) >= BLOCK_HARD_TTL);
                if !alone && silent {
                    rec.unproductive_until = Some(now + super::UNPRODUCTIVE_PEER_BACKOFF);
                }
            }
        }
    }

    /// Picks a healthy peer with a free slot whose head is at `min_height` or above: a fast one
    /// before a slow one, then the least busy, equals taking turns. Returns it with the number
    /// of momentums to ask it for.
    fn next_healthy_peer(
        &self,
        state: &mut State,
        exclude: Option<&Arc<str>>,
        min_height: u64,
        now: Instant,
    ) -> Option<(Arc<dyn SyncPeer>, usize)> {
        let window = &state.session.as_ref()?.window;
        let fastest = state
            .peers
            .values()
            .filter(|rec| rec.last_delivered.is_some())
            .map(|rec| rec.rtt)
            .min();
        let slow_above = fastest
            .map_or(Duration::MAX, |rtt| rtt.saturating_mul(4))
            .max(Duration::from_millis(400));

        let n = state.peer_order.len();
        let mut best: Option<(usize, bool, usize)> = None;
        for offset in 0..n {
            let index = (state.turn + offset) % n;
            let id = &state.peer_order[index];
            if exclude == Some(id) {
                continue;
            }
            let Some(rec) = state.peers.get(id) else {
                continue;
            };
            if self.config.quarantine.active(id)
                || rec.backed_off(now)
                || rec.peer.height() < min_height
            {
                continue;
            }
            let in_flight = window.in_flight(id);
            if in_flight >= rec.max_inflight {
                continue;
            }
            let slow = rec.last_delivered.is_some() && rec.rtt > slow_above;
            if best.is_none_or(|(_, best_slow, best_in_flight)| {
                (slow, in_flight) < (best_slow, best_in_flight)
            }) {
                best = Some((index, slow, in_flight));
            }
        }
        let (index, ..) = best?;
        state.turn = (index + 1) % n;
        let rec = state.peers.get(&state.peer_order[index])?;
        Some((Arc::clone(&rec.peer), rec.batch_cap))
    }

    /// Plans the next block requests, lowest height first, and records them as in flight.
    ///
    /// The first [`HEAD_OF_LINE_PRIORITY_SLOTS`] positions are never throttled. Positions behind
    /// them are asked for only while the cache is below [`BLOCK_THROTTLE_THRESHOLD`] and has
    /// room for everything in flight. An origin that has not proved it can serve its own list
    /// is asked for its first momentums before anybody else is asked for anything.
    pub(super) fn schedule_block_fetches(
        &self,
        state: &mut State,
        origin: &Arc<dyn SyncPeer>,
        now: Instant,
    ) -> Vec<BlockJob> {
        let mut jobs = Vec::new();
        let Some(session) = state.session.as_ref() else {
            return jobs;
        };
        let verified = session.origin_verified;
        if session.window.order.is_empty()
            || (!verified && session.origin_retry_at.is_some_and(|at| now < at))
        {
            return jobs;
        }
        let scan_limit = session.window.order.len().min(if verified {
            BLOCK_CACHE_LIMIT
        } else {
            MAX_BLOCK_FETCH
        });
        let line: Vec<(u64, Hash)> = session
            .window
            .order
            .iter()
            .take(scan_limit)
            .map(|(&height, &hash)| (height, hash))
            .collect();

        let mut pos = 0;
        while pos < scan_limit {
            let Some(session) = state.session.as_ref() else {
                break;
            };
            let window = &session.window;
            let head_of_line = pos < HEAD_OF_LINE_PRIORITY_SLOTS;
            let busy = window.cache.len() + window.pending.len();
            let (chunk_cap, scan_end) = if head_of_line {
                (MAX_BLOCK_FETCH, scan_limit.min(HEAD_OF_LINE_PRIORITY_SLOTS))
            } else if window.cache.len() >= BLOCK_THROTTLE_THRESHOLD || busy >= BLOCK_CACHE_LIMIT {
                break;
            } else {
                (MAX_BLOCK_FETCH.min(BLOCK_CACHE_LIMIT - busy), scan_limit)
            };

            let mut chunk: Vec<Hash> = Vec::new();
            let mut resume: Vec<usize> = Vec::new();
            let mut force_origin = !verified;
            let mut exclude: Option<Arc<str>> = None;
            let mut highest = 0;
            while pos < scan_end && chunk.len() < chunk_cap {
                let (height, hash) = line[pos];
                pos += 1;
                if window.cache.contains_key(&hash) {
                    continue;
                }
                let slow = window.hedge.get(&hash);
                if window.pending.contains_key(&hash) && slow.is_none() {
                    continue;
                }
                force_origin |= window.retry_on_origin.contains(&hash);
                if exclude.is_none() {
                    exclude = slow.cloned();
                }
                highest = highest.max(height);
                chunk.push(hash);
                resume.push(pos);
            }
            if chunk.is_empty() {
                // Nothing left to ask for up to here. Positions behind the head of the line go
                // through the throttle first.
                continue;
            }

            let origin_free = window.in_flight(origin.id()) < MAX_PEER_MAX_INFLIGHT;
            let to_origin = || origin_free.then(|| (Arc::clone(origin), MAX_BLOCK_FETCH));
            let picked = if force_origin {
                to_origin()
            } else {
                let healthy = self.next_healthy_peer(state, exclude.as_ref(), highest, now);
                if healthy.is_none() && exclude.is_some() {
                    // Nobody else to ask. The slow peer has the request already.
                    break;
                }
                healthy.or_else(to_origin)
            };
            // Without a peer everybody is busy.
            let Some((peer, peer_cap)) = picked else {
                break;
            };
            if chunk.len() > peer_cap {
                chunk.truncate(peer_cap);
                pos = resume[peer_cap - 1];
            }

            state.next_request += 1;
            let request = state.next_request;
            let Some(session) = state.session.as_mut() else {
                break;
            };
            let window = &mut session.window;
            for hash in &chunk {
                window.pending.insert(*hash, request);
                window.hedge.remove(hash);
                window.retry_on_origin.remove(hash);
            }
            window
                .requests
                .entry(Arc::from(peer.id()))
                .or_default()
                .push(BlockRequest {
                    id: request,
                    hashes: chunk.clone(),
                    sent_at: now,
                    hedged: false,
                });
            jobs.push(BlockJob {
                peer,
                request,
                hashes: chunk,
            });
            if !verified {
                break;
            }
        }
        jobs
    }
}
