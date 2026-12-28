//! What a session asks its peers for, and what it hands to the importer.

use std::ops::Range;
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::types::Hash;

use super::cache::CachedBlock;
use super::{
    BlockRequest, Downloader, PeerRecord, State, SyncPeer, Window, BLOCK_CACHE_LIMIT,
    BLOCK_CACHE_MAX_BYTES, BLOCK_HARD_TTL, BLOCK_SOFT_TTL, BLOCK_THROTTLE_THRESHOLD,
    HEAD_OF_LINE_PRIORITY_SLOTS, MAX_BLOCK_FETCH, MAX_PEER_MAX_INFLIGHT, SECOND_REQUEST_SHARE,
    SOON_SLOTS,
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
                self.note(&hash);
                true
            }
        }
    }

    /// Notes whether `hash` can be asked for, after a change to where it is.
    pub(super) fn note(&mut self, hash: &Hash) {
        let Some(&height) = self.queued.get(hash) else {
            return;
        };
        let on_its_way = self.pending.contains_key(hash) && !self.hedge.contains_key(hash);
        if self.cache.contains(hash) || on_its_way {
            self.wanted.remove(&height);
        } else {
            self.wanted.insert(height);
        }
    }

    /// Takes `hash` out of the line.
    fn unqueue(&mut self, hash: &Hash) {
        if let Some(height) = self.queued.remove(hash) {
            self.order.remove(&height);
            self.wanted.remove(&height);
        }
        self.pending.remove(hash);
        self.hedge.remove(hash);
        self.retry_on_origin.remove(hash);
    }

    /// What can be asked for below `end`, the end of the head of the line: whatever is wanted and
    /// has room beside everything before it. The first momentum is never held back.
    pub(super) fn head_of_line(&self, end: u64) -> Vec<(u64, Hash)> {
        let mut before = 0;
        let mut found = Vec::new();
        for (position, (&height, hash)) in self.order.range(..end).enumerate() {
            let bytes = match self.cache.get(hash) {
                Some(cached) => cached.bytes,
                None => self.cache.expected_bytes(hash),
            };
            let fits = bytes <= BLOCK_CACHE_MAX_BYTES.saturating_sub(before);
            if self.wanted.contains(&height) && (position == 0 || fits) {
                found.push((height, *hash));
            }
            before += bytes;
        }
        found
    }

    /// What the next request behind the head of the line can ask for, at `heights`.
    fn behind_the_head(&self, heights: Range<u64>) -> Vec<(u64, Hash)> {
        let busy = self.cache.len() + self.pending.len();
        if self.cache.len() >= BLOCK_THROTTLE_THRESHOLD {
            return Vec::new();
        }
        let mut room = self.cache.room_beside(self.pending.len());
        let mut found = Vec::new();
        for &height in self.wanted.range(heights) {
            let hash = self.order[&height];
            let bytes = self.cache.expected_bytes(&hash);
            if found.len() == MAX_BLOCK_FETCH.min(BLOCK_CACHE_LIMIT.saturating_sub(busy))
                || bytes > room
            {
                break;
            }
            room -= bytes;
            found.push((height, hash));
        }
        found
    }

    /// Records that `id` was asked for `hashes`.
    pub(super) fn record_request(&mut self, id: &str, request: u64, hashes: &[Hash], now: Instant) {
        let mut second = false;
        for hash in hashes {
            self.pending.insert(*hash, request);
            second |= self.hedge.remove(hash).is_some();
            self.retry_on_origin.remove(hash);
            self.note(hash);
        }
        let request = BlockRequest {
            id: request,
            hashes: hashes.to_vec(),
            sent_at: now,
            hedged: false,
            second,
        };
        self.requests
            .entry(Arc::from(id))
            .or_default()
            .push(request);
    }

    /// The first and the last height `request` still has to bring, if any. Others may have brought
    /// some of it, and part of that may be imported.
    fn missing(&self, request: &BlockRequest) -> Option<(u64, u64)> {
        // A request names its hashes lowest height first.
        let on_its_way = |hash: &&Hash| self.on_its_way(hash, request.id);
        let hashes = request.hashes.iter().filter(on_its_way);
        let mut heights = hashes.filter_map(|hash| self.queued.get(hash).copied());
        let first = heights.next()?;
        Some((first, heights.next_back().unwrap_or(first)))
    }

    /// Whether `request` is what the session waits for to get `hash`.
    fn on_its_way(&self, hash: &Hash, request: u64) -> bool {
        self.pending.get(hash) == Some(&request) && !self.cache.contains(hash)
    }

    /// Offers what `request` of the slow peer `id` has not brought yet to a second peer.
    fn offer(&mut self, id: &Arc<str>, request: u64) {
        let requests = self.requests.get_mut(id).into_iter().flatten();
        let Some(request) = requests.into_iter().find(|r| r.id == request) else {
            return;
        };
        request.hedged = true;
        let (request, hashes) = (request.id, request.hashes.clone());
        for hash in hashes {
            if self.on_its_way(&hash, request) {
                self.hedge.insert(hash, Arc::clone(id));
                self.note(&hash);
            }
        }
    }

    /// Caches `block` for `hash`. Reports false when there is no room for it.
    pub(super) fn admit(&mut self, hash: Hash, block: CachedBlock) -> bool {
        let next = self.order.first_key_value().map(|(_, first)| *first);
        let admitted = self.cache.admit(hash, block, next == Some(hash));
        for changed in admitted.iter().flatten().chain([&hash]) {
            self.note(changed);
        }
        admitted.is_some()
    }

    /// Drops what `id` delivered from the cache.
    pub(super) fn drop_from(&mut self, id: &str) {
        for hash in self.cache.drop_from(id) {
            self.note(&hash);
        }
    }

    /// Forgets that `request` is fetching `hash`. A newer request for it, sent to a second
    /// peer, keeps its own entry.
    pub(super) fn release_pending(&mut self, hash: &Hash, request: u64) {
        if self.pending.get(hash) == Some(&request) {
            self.pending.remove(hash);
            self.hedge.remove(hash);
            self.note(hash);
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

    /// Takes up to `limit` consecutive cached momentums from the front of the queue and marks
    /// them as importing.
    pub(super) fn take_ready(&mut self, limit: usize) -> Vec<CachedBlock> {
        let mut ready = Vec::new();
        while ready.len() < limit {
            let Some((_, &hash)) = self.order.first_key_value() else {
                break;
            };
            let Some(cached) = self.cache.remove(&hash) else {
                break;
            };
            self.unqueue(&hash);
            self.importing.insert(hash);
            ready.push(cached);
        }
        ready
    }

    /// Puts momentums the importer gave back in line again, lowest first. They need no fetching,
    /// except for those the cache has no room for: it takes them as it takes a delivery.
    pub(super) fn put_back(&mut self, blocks: Vec<CachedBlock>) {
        for block in blocks {
            let hash = block.dm.momentum.hash;
            self.importing.remove(&hash);
            if !self.queued.contains_key(&hash) && !self.queue_hash(hash, block.height) {
                continue;
            }
            self.pending.remove(&hash);
            self.hedge.remove(&hash);
            self.retry_on_origin.remove(&hash);
            if self.cache.contains(&hash) {
                self.note(&hash);
            } else {
                self.admit(hash, block);
            }
        }
    }

    /// Takes `hash` out of the line for good.
    pub(super) fn drop_queued(&mut self, hash: &Hash) {
        self.unqueue(hash);
        self.cache.forget(hash);
    }
}

impl State {
    /// How long the fastest peer takes for a reply.
    fn fastest_reply(&self) -> Option<Duration> {
        let answered = self.peers.values().filter(|r| r.last_delivered.is_some());
        answered.map(|rec| rec.rtt).min()
    }

    /// A peer that takes longer than this for a reply is slow, compared with the fastest one.
    pub(super) fn slow_above(&self) -> Duration {
        self.fastest_reply()
            .map_or(Duration::MAX, |rtt| rtt.saturating_mul(4))
            .max(Duration::from_millis(400))
    }

    /// Age at which a block request is late: [`BLOCK_SOFT_TTL`], or more when no peer would be
    /// done with a second one much sooner.
    pub(super) fn late_after(&self) -> Duration {
        let twice = self.fastest_reply().map(|rtt| rtt.saturating_mul(2));
        twice.unwrap_or_default().max(BLOCK_SOFT_TTL)
    }
}

impl Downloader {
    /// Gives up block requests past [`BLOCK_HARD_TTL`] and offers late ones to a second peer,
    /// lowest height first.
    ///
    /// What the importer needs soon is late already when a peer that is not slow would have
    /// answered. When every peer is slow, asking twice makes it worse, so no more than one request
    /// in [`SECOND_REQUEST_SHARE`] is a second one. Nothing is offered that no other peer could
    /// take: the peer that has it would be left out for nothing. An origin that has not proved
    /// itself is the only one to be asked, and gets no request twice.
    pub(super) fn expire_block_requests(&self, state: &mut State, now: Instant) {
        let late_after = state.late_after();
        let slow = state.slow_above().min(late_after);
        let Some(session) = state.session.as_mut() else {
            return;
        };
        let verified = session.origin_verified;
        let window = &mut session.window;
        let peers = &state.peers;
        let another = |slow: &Arc<str>, height| {
            let mut others = peers.iter().filter(|(id, _)| *id != slow);
            verified && others.any(|(id, rec)| self.is_healthy(id, rec, height, now))
        };
        let soon = window
            .order
            .first_key_value()
            .map_or(0, |(first, _)| first.saturating_add(SOON_SLOTS));
        let mut late: Vec<(Arc<str>, u64)> = Vec::new();
        let mut overdue: Vec<(u64, bool, Arc<str>, u64)> = Vec::new();
        let (mut in_flight, mut second) = (0, window.hedge.len().div_ceil(MAX_BLOCK_FETCH));
        for (id, requests) in &window.requests {
            for request in requests {
                in_flight += 1;
                second += usize::from(request.second);
                let age = now.saturating_duration_since(request.sent_at);
                if age >= BLOCK_HARD_TTL {
                    late.push((Arc::clone(id), request.id));
                } else if age >= slow && !request.hedged {
                    let Some((lowest, highest)) = window.missing(request) else {
                        continue;
                    };
                    let long = age >= late_after;
                    if (long || lowest < soon) && another(id, highest) {
                        overdue.push((lowest, long, Arc::clone(id), request.id));
                    }
                }
            }
        }
        overdue.sort_unstable_by_key(|(lowest, ..)| *lowest);
        for (_, long, id, request) in overdue {
            let least = if long { MAX_PEER_MAX_INFLIGHT } else { 1 };
            if second < least.max(in_flight / SECOND_REQUEST_SHARE) {
                window.offer(&id, request);
                second += 1;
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

    /// Whether `id` can be asked for what is at `height`.
    fn is_healthy(&self, id: &str, rec: &PeerRecord, height: u64, now: Instant) -> bool {
        !self.config.quarantine.active(id) && !rec.backed_off(now) && rec.peer.height() >= height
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
        let slow_above = state.slow_above();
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
            if !self.is_healthy(id, rec, min_height, now) {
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
    /// The first [`HEAD_OF_LINE_PRIORITY_SLOTS`] positions are not throttled by what is cached
    /// behind them. Positions behind them are asked for only while the cache is below
    /// [`BLOCK_THROTTLE_THRESHOLD`]. Nothing is asked for that has no room beside what is cached
    /// and in flight, except for the next momentum to import. An origin that has not proved it can
    /// serve its own list is asked for its first momentums before anybody else is asked for
    /// anything.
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
        let Some((&first, _)) = session.window.order.first_key_value() else {
            return jobs;
        };
        if !verified && session.origin_retry_at.is_some_and(|at| now < at) {
            return jobs;
        }
        let slots = |count: usize| first.saturating_add(count as u64);
        let head_end = slots(HEAD_OF_LINE_PRIORITY_SLOTS);
        let end = slots(if verified {
            BLOCK_CACHE_LIMIT
        } else {
            MAX_BLOCK_FETCH
        });
        let head = session.window.head_of_line(end.min(head_end));

        let mut from = first;
        while from < end {
            let Some(session) = state.session.as_ref() else {
                break;
            };
            let window = &session.window;
            let mut chunk: Vec<(u64, Hash)> = if from < head_end {
                let ahead = head.iter().filter(|(height, _)| *height >= from);
                ahead.take(MAX_BLOCK_FETCH).copied().collect()
            } else {
                window.behind_the_head(from..end)
            };
            if chunk.is_empty() {
                if from >= head_end {
                    break;
                }
                // Positions behind the head of the line go through the throttle first.
                from = head_end;
                continue;
            }

            // What one slow peer has goes out alone: a peer that can take it may not have more, and
            // what only the origin has must not send it there.
            let exclude = window.hedge.get(&chunk[0].1).cloned();
            let alike = |(_, hash): &&(u64, Hash)| window.hedge.get(hash) == exclude.as_ref();
            chunk.truncate(chunk.iter().take_while(alike).count());
            let force_origin = !verified
                || chunk
                    .iter()
                    .any(|(_, hash)| window.retry_on_origin.contains(hash));
            let highest = chunk[chunk.len() - 1].0;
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
            chunk.truncate(peer_cap);
            from = chunk[chunk.len() - 1].0 + 1;

            state.next_request += 1;
            let request = state.next_request;
            let Some(session) = state.session.as_mut() else {
                break;
            };
            let hashes: Vec<Hash> = chunk.into_iter().map(|(_, hash)| hash).collect();
            session
                .window
                .record_request(peer.id(), request, &hashes, now);
            jobs.push(BlockJob {
                peer,
                request,
                hashes,
            });
            if !verified {
                break;
            }
        }
        jobs
    }
}
