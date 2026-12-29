//! Replies to the requests of a session.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::logs::targets;
use zenon_common::types::Hash;
use zenon_common::zwarn;
use zenon_nom::DetailedMomentum;
use zenon_vm::verifier::{blocks_match_content, VerifierError};

use super::cache::{momentum_bytes, CachedBlock};
use super::{
    BlockRequest, Downloader, State, Window, BLOCK_SOFT_TTL, HEADER_WINDOW_PIPELINES,
    MAX_BLOCK_FETCH, MAX_HASH_FETCH, MAX_PEER_MAX_INFLIGHT, MAX_QUEUED_HASHES,
    MIN_HEADER_WINDOW_PIPELINES, PROMPT_HASH_REPLY,
};
use crate::error::ProtocolError;

/// Checks that `dm` is the momentum its hash names: the header hashes to it, and the
/// account-blocks are its content, one to one and in order. Bytes that fail this can never be
/// imported, so a peer that answers a request for the hash with them forged them.
pub(super) fn verify_delivered(dm: &DetailedMomentum) -> Result<(), ProtocolError> {
    let forged = |cause| {
        Err(ProtocolError::uncommitted_body(
            dm.momentum.identifier(),
            cause,
        ))
    };
    if dm.momentum.compute_hash() != dm.momentum.hash {
        return forged(VerifierError::MHashInvalid.into());
    }
    blocks_match_content(&dm.momentum.content, &dm.account_blocks).or_else(|err| forged(err.into()))
}

/// Matches a reply to the oldest of `requests` naming any of its momentums, and returns that
/// request with what it asked for: the first copy of each hash, in reply order. Only the hashes
/// the momentums claim are compared.
///
/// Genesis is never asked for, and is sent without its content, so it is ignored rather than
/// taken for a forgery.
pub(super) fn match_reply(
    requests: &[BlockRequest],
    blocks: &[Arc<DetailedMomentum>],
) -> Option<(u64, Vec<Arc<DetailedMomentum>>)> {
    let mut oldest: HashMap<Hash, usize> = HashMap::new();
    for (index, request) in requests.iter().enumerate() {
        for hash in &request.hashes {
            oldest.entry(*hash).or_insert(index);
        }
    }
    let offered = || blocks.iter().filter(|dm| dm.momentum.height != 1);
    let index = offered()
        .filter_map(|dm| oldest.get(&dm.momentum.hash))
        .min()?;
    let request = &requests[*index];
    let mut asked: HashSet<Hash> = request.hashes.iter().copied().collect();
    let taken = offered()
        .filter(|dm| asked.remove(&dm.momentum.hash))
        .cloned()
        .collect();
    Some((request.id, taken))
}

impl Window {
    /// The hashes of `blocks` the session has queued, cached or handed to its importer.
    fn claim(&self, blocks: &[Arc<DetailedMomentum>]) -> HashSet<Hash> {
        blocks
            .iter()
            .map(|dm| dm.momentum.hash)
            .filter(|hash| self.queued.contains_key(hash) || self.importing.contains(hash))
            .collect()
    }
}

impl State {
    fn claim(&self, blocks: &[Arc<DetailedMomentum>]) -> HashSet<Hash> {
        self.session
            .as_ref()
            .map(|session| session.window.claim(blocks))
            .unwrap_or_default()
    }

    /// Takes an empty reply. It names no hash, so it only tells which request it answers when
    /// there is just one. The others stay in flight until their own reply or time limit.
    fn deliver_nothing(&mut self, id: &str, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let window = &mut session.window;
        let from_origin = &*session.origin == id;
        let only = match window.requests.get(id).map(Vec::as_slice) {
            Some([request]) => Some(request.id),
            _ => None,
        };
        if let Some(request) = only.and_then(|request| window.take_request(id, request)) {
            for hash in &request.hashes {
                window.release_pending(hash, request.id);
                // Neither here, nor on its way from the peer that was asked after this one.
                let missing = window.queued.contains_key(hash)
                    && !window.cache.contains(hash)
                    && !window.pending.contains_key(hash);
                if !from_origin && missing {
                    window.retry_on_origin.insert(*hash);
                }
            }
            if from_origin && !session.origin_verified {
                session.origin_retry_at = Some(now + BLOCK_SOFT_TTL);
            }
        }
        if !from_origin {
            // One request at a time from now on, so its replies stay unambiguous.
            if let Some(rec) = self.peers.get_mut(id) {
                rec.max_inflight = 1;
            }
        }
    }
}

impl Downloader {
    /// Takes a hash list from `id` as the reply to its oldest unanswered window, and queues
    /// what is new. Hash lists are newest first. Returns how many hashes were queued.
    ///
    /// An origin whose reply for heights above the local head holds nothing new cannot serve
    /// the chain it advertised, and is dropped. An empty reply for a momentum it only relayed is
    /// what an honest one answers that does not hold it, and merely ends the session.
    pub fn deliver_hashes(&self, id: &str, hashes: &[Hash]) -> usize {
        let (generation, from, count, sent_at) = {
            let state = self.state.lock();
            let slot = state
                .session
                .as_ref()
                .filter(|session| &*session.origin == id)
                .and_then(|session| session.window.headers.front());
            let Some(slot) = slot else {
                return 0;
            };
            (state.generation, slot.from, slot.count, slot.sent_at)
        };

        // Of a reply that is too long the heights asked for are its end.
        let asked = &hashes[hashes.len().saturating_sub(count)..];
        let known: Vec<bool> = asked
            .iter()
            .map(|hash| (self.config.has_momentum)(*hash))
            .collect();
        // Read after the lookups: a momentum found above was at or below this height.
        let local_height = (self.config.height)();
        let now = self.now();

        let mut added = 0;
        let rejected = {
            let mut state = self.state.lock();
            if state.generation != generation {
                return 0;
            }
            let Some(session) = state.session.as_mut() else {
                return 0;
            };
            // The window this answers may be gone, and the front another one that still waits.
            let headers = &mut session.window.headers;
            let answered = headers
                .front()
                .is_some_and(|s| (s.from, s.count, s.sent_at) == (from, count, sent_at));
            if !answered {
                return 0;
            }
            headers.pop_front();
            session.header_timeouts = 0;
            session.header_pipelines =
                if now.saturating_duration_since(sent_at) <= PROMPT_HASH_REPLY {
                    HEADER_WINDOW_PIPELINES.min(session.header_pipelines + 1)
                } else {
                    MIN_HEADER_WINDOW_PIPELINES.max(session.header_pipelines / 2)
                };

            let mut duplicate = false;
            let mut skipped = false;
            for (offset, (hash, known)) in asked.iter().zip(&known).rev().enumerate() {
                let window = &mut session.window;
                if *hash == Hash::ZERO {
                    continue;
                }
                if window.order.len() >= MAX_QUEUED_HASHES {
                    break;
                }
                let height = from + offset as u64;
                if window.queued.contains_key(hash) || window.importing.contains(hash) {
                    duplicate = true;
                } else if *known || height <= 1 {
                    // Genesis is local state and never fetched.
                    skipped = true;
                } else if window.queue_hash(*hash, height) {
                    added += 1;
                } else {
                    duplicate = true;
                }
            }

            if added > 0 {
                // An origin that proved nothing yet does not keep a session alive with hashes
                // alone.
                if session.origin_verified || session.window.order.len() <= MAX_HASH_FETCH {
                    session.last_progress = now;
                }
                false
            } else if duplicate {
                false
            } else if hashes.is_empty() && from > session.origin_held {
                session.origin_not_ready = true;
                false
            } else if from > local_height {
                session.origin_rejected = true;
                true
            } else {
                if skipped && !session.overlap_counted {
                    session.overlap_counted = true;
                    session.last_progress = now;
                }
                false
            }
        };
        if rejected {
            zwarn!(
                target: targets::PROTOCOL,
                peer_id = id,
                from = from,
                received = hashes.len(),
                local_height = local_height,
                "sync origin returned no new hashes"
            );
            self.drop_peer(id);
        }
        self.wake.notify_one();
        added
    }

    /// Takes a `BlocksMsg` from `id`. Returns how many momentums were cached, and the hashes of
    /// all that belong to the running session, whether it took them from this reply or not:
    /// the session imports those itself, so they must be kept from any other importer.
    ///
    /// A reply answers one request, found by the hashes it claims before anything is hashed.
    /// Only the first copy of each momentum that request asked for is taken, so no peer can
    /// plant bytes under a hash it was not asked for. What it left out is asked for again at
    /// once. The momentums are verified without the lock, and count only if the session and the
    /// request are still there afterwards. A peer that answers with a forged momentum loses all
    /// its requests and cached momentums and is quarantined, and nobody else is affected.
    pub fn deliver_blocks(
        &self,
        id: &str,
        blocks: &[Arc<DetailedMomentum>],
    ) -> (usize, HashSet<Hash>) {
        let (generation, request, taken) = {
            let now = self.now();
            let mut state = self.state.lock();
            let requests = state
                .session
                .as_ref()
                .and_then(|session| session.window.requests.get(id));
            let Some(requests) = requests else {
                return (0, state.claim(blocks));
            };
            if blocks.is_empty() {
                state.deliver_nothing(id, now);
                drop(state);
                self.wake.notify_one();
                return (0, HashSet::new());
            }
            let Some((request, taken)) = match_reply(requests, blocks) else {
                return (0, state.claim(blocks));
            };
            (state.generation, request, taken)
        };

        let forged = taken.iter().find_map(|dm| verify_delivered(dm).err());
        let now = self.now();

        let mut state = self.state.lock();
        let claimed = state.claim(blocks);
        let current = state.generation == generation;
        let State { session, peers, .. } = &mut *state;
        let Some(session) = session.as_mut().filter(|_| current) else {
            return (0, claimed);
        };
        let window = &mut session.window;
        let Some(request) = window.take_request(id, request) else {
            return (0, claimed);
        };

        if let Some(err) = forged {
            for hash in &request.hashes {
                window.release_pending(hash, request.id);
            }
            window.reclaim_requests(id);
            window.drop_from(id);
            if &*session.origin == id {
                session.origin_rejected = true;
            }
            state.mark_unproductive(id, now);
            drop(state);
            zwarn!(
                target: targets::PROTOCOL,
                peer_id = id,
                reason = %err,
                "sync peer delivered a forged momentum"
            );
            (self.config.reject_peer)(id, &err);
            self.wake.notify_one();
            return (0, claimed);
        }

        let deliverer: Arc<str> = Arc::from(id);
        let from_origin = deliverer == session.origin;
        let answered = taken.len();
        let mut added = 0;
        for dm in taken {
            let hash = dm.momentum.hash;
            let Some(&height) = window.queued.get(&hash) else {
                continue;
            };
            if from_origin {
                session.origin_held = session.origin_held.max(height);
            }
            if !window.cache.contains(&hash) {
                let block = CachedBlock {
                    bytes: momentum_bytes(&dm),
                    dm,
                    deliverer: Arc::clone(&deliverer),
                    height,
                };
                if !window.admit(hash, block) {
                    continue;
                }
                added += 1;
            }
            window.hedge.remove(&hash);
            window.retry_on_origin.remove(&hash);
        }
        // The request is answered: what it did not bring can be asked for again.
        for hash in &request.hashes {
            window.release_pending(hash, request.id);
        }
        if added > 0 {
            session.last_progress = now;
        }

        if let Some(rec) = peers.get_mut(id) {
            let rtt = now
                .saturating_duration_since(request.sent_at)
                .max(Duration::from_millis(1));
            rec.rtt = (rec.rtt * 3 + rtt) / 4;
            rec.last_delivered = Some(now);
            if answered >= request.hashes.len() && rec.rtt <= Duration::from_millis(300) {
                rec.max_inflight = MAX_PEER_MAX_INFLIGHT.min(rec.max_inflight + 1);
                rec.batch_cap = MAX_BLOCK_FETCH.min(rec.batch_cap + 16);
            } else if answered < request.hashes.len() / 2 && answered >= 1 {
                // Its replies are full after fewer momentums. Ask for about as many.
                rec.batch_cap = 1.max((rec.batch_cap + answered) / 2);
            }
        }
        drop(state);
        self.wake.notify_one();
        (added, claimed)
    }

    /// Passes `id` over for a while and disconnects it.
    pub(super) fn drop_peer(&self, id: &str) {
        self.mark_unproductive(id);
        (self.config.drop_peer)(id);
    }
}
