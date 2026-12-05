//! Stage 1 — Async Multi-Peer Windowed Coordinator (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1).
//!
//! - Pipelines **`4 x 512` concurrent header windows** across top RTT/throughput-scored peers.
//! - Assembles momentum bodies into a **`4,096`-slot ring** with event-driven `tokio::sync::Notify`
//!   wakeups (`0` sleep-poll loops!).
//! - Handles `PipelineControl::DeferSync` by parking ONLY the deferred peer/session asynchronously
//!   via `tokio::time::sleep_until(resume_at)`.
//! - Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6) on all peer-keyed maps/rings.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{Duration, Instant};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::DetailedMomentum;

use crate::clock::{tokio_now, NowFn};

/// Concurrent header windows pipelined across top-scored peers.
pub const HEADER_WINDOW_COUNT: usize = 4;
/// Number of hashes per header window.
pub const HEADER_WINDOW_SIZE: usize = 512;
/// Capacity of the contiguous body assembly ring (`4,096` slots).
pub const BODY_RING_SLOTS: usize = 4096;

/// One momentum delivered by Stage 1 together with its attributable `source_peer`.
#[derive(Debug, Clone)]
pub struct FetchedMomentum {
    pub source_peer: String,
    pub detailed: DetailedMomentum,
}

/// One assigned header fetch window (`start_height..start_height + count`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderWindow {
    pub peer_id: String,
    pub start_height: u64,
    pub count: usize,
    pub assigned_at: Instant,
}

/// EWMA RTT + throughput score for a connected peer.
#[derive(Debug, Clone, Copy)]
pub struct PeerScore {
    pub rtt_ms: f64,
    pub items_per_sec: f64,
    pub in_flight: usize,
}

impl Default for PeerScore {
    fn default() -> Self {
        Self {
            rtt_ms: 100.0,
            items_per_sec: 512.0,
            in_flight: 0,
        }
    }
}

impl PeerScore {
    /// Higher score = preferred peer for the next header/body window.
    #[inline]
    pub fn rank_score(&self) -> f64 {
        let rtt = self.rtt_ms.max(1.0);
        let load_penalty = 1.0 + (self.in_flight as f64) * 0.5;
        (self.items_per_sec / rtt) / load_penalty
    }
}

/// Peer scoring table keyed by peer ID using `RandomState` (C6).
pub struct PeerScoreTable {
    scores: Mutex<HashMap<String, PeerScore, RandomState>>,
}

impl Default for PeerScoreTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerScoreTable {
    pub fn new() -> Self {
        Self {
            scores: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
        }
    }

    pub fn register(&self, peer_id: impl Into<String>) {
        self.scores.lock().entry(peer_id.into()).or_default();
    }

    pub fn unregister(&self, peer_id: &str) {
        self.scores.lock().remove(peer_id);
    }

    pub fn record_sample(&self, peer_id: &str, rtt: Duration, items: usize) {
        let mut guard = self.scores.lock();
        let entry = guard.entry(peer_id.to_string()).or_default();
        let rtt_ms = (rtt.as_secs_f64() * 1000.0).max(0.5);
        entry.rtt_ms = entry.rtt_ms * 0.7 + rtt_ms * 0.3;
        let secs = rtt.as_secs_f64().max(0.001);
        let throughput = (items as f64) / secs;
        entry.items_per_sec = entry.items_per_sec * 0.7 + throughput * 0.3;
        entry.in_flight = entry.in_flight.saturating_sub(1);
    }

    pub fn mark_in_flight(&self, peer_id: &str) {
        if let Some(entry) = self.scores.lock().get_mut(peer_id) {
            entry.in_flight = entry.in_flight.saturating_add(1);
        }
    }

    /// Returns up to `limit` peer IDs ordered by descending [`PeerScore::rank_score`],
    /// excluding any peer for which `is_eligible(id)` returns `false`.
    pub fn top_peers(
        &self,
        limit: usize,
        mut is_eligible: impl FnMut(&str) -> bool,
    ) -> Vec<String> {
        let guard = self.scores.lock();
        let mut ranked: Vec<(&String, f64)> = guard
            .iter()
            .filter(|(id, _)| is_eligible(id))
            .map(|(id, s)| (id, s.rank_score()))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        ranked
            .into_iter()
            .take(limit)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

struct BodyRingInner {
    base_height: u64,
    cap: usize,
    slots: VecDeque<Option<FetchedMomentum>>,
    expected_hashes: HashMap<u64, Hash, RandomState>,
    occupied: usize,
}

/// Bounded `4,096`-slot body assembly ring with event-driven [`Notify`] wakeups (zero sleep loops).
pub struct BodyAssemblyRing {
    inner: Mutex<BodyRingInner>,
    ready_notify: Notify,
    space_notify: Notify,
}

impl BodyAssemblyRing {
    pub fn new(base_height: u64, cap: usize) -> Self {
        let cap = cap.max(1);
        let mut slots = VecDeque::with_capacity(cap);
        slots.resize_with(cap, || None);
        Self {
            inner: Mutex::with_rank(
                BodyRingInner {
                    base_height,
                    cap,
                    slots,
                    expected_hashes: HashMap::with_hasher(RandomState::new()),
                    occupied: 0,
                },
                lock_rank::L6,
            ),
            ready_notify: Notify::new(),
            space_notify: Notify::new(),
        }
    }

    /// Registers expected `(height, hash)` commitments from Stage-1 header windows.
    pub fn register_expected(&self, start_height: u64, hashes: &[Hash]) {
        let mut guard = self.inner.lock();
        for (i, &h) in hashes.iter().enumerate() {
            let height = start_height.saturating_add(i as u64);
            guard.expected_hashes.insert(height, h);
        }
    }

    /// Inserts a delivered momentum body into its height slot if within `[base_height, base_height + cap)`.
    /// Returns `true` if accepted into an empty slot.
    pub fn insert(&self, item: FetchedMomentum) -> bool {
        let height = item.detailed.momentum.height;
        let hash = item.detailed.momentum.hash;
        let wake = {
            let mut guard = self.inner.lock();
            if height < guard.base_height {
                return false;
            }
            let offset = (height - guard.base_height) as usize;
            if offset >= guard.cap {
                return false;
            }
            if let Some(&expected) = guard.expected_hashes.get(&height) {
                if expected != hash {
                    return false;
                }
            }
            if guard.slots[offset].is_some() {
                return false;
            }
            guard.slots[offset] = Some(item);
            guard.occupied += 1;
            offset == 0
        };
        if wake {
            self.ready_notify.notify_one();
        }
        true
    }

    /// Drains up to `max_items` contiguous momentums starting at `base_height`.
    pub fn drain_contiguous(&self, max_items: usize) -> Vec<FetchedMomentum> {
        let drained = {
            let mut guard = self.inner.lock();
            let mut out = Vec::new();
            while out.len() < max_items {
                let Some(Some(_)) = guard.slots.front() else {
                    break;
                };
                let item = guard.slots.pop_front().flatten().expect("checked Some");
                guard.slots.push_back(None);
                let h = guard.base_height;
                guard.expected_hashes.remove(&h);
                guard.base_height = h.saturating_add(1);
                guard.occupied = guard.occupied.saturating_sub(1);
                out.push(item);
            }
            out
        };
        if !drained.is_empty() {
            self.space_notify.notify_waiters();
        }
        drained
    }

    /// Event-driven wait until the head slot (`base_height`) becomes populated.
    pub async fn wait_ready(&self) {
        loop {
            let notified = self.ready_notify.notified();
            if self.inner.lock().slots.front().is_some_and(Option::is_some) {
                return;
            }
            notified.await;
        }
    }

    /// Event-driven wait until at least one slot is free below `cap`.
    pub async fn wait_space(&self) {
        loop {
            let notified = self.space_notify.notified();
            {
                let guard = self.inner.lock();
                if guard.occupied < guard.cap {
                    return;
                }
            }
            notified.await;
        }
    }

    pub fn base_height(&self) -> u64 {
        self.inner.lock().base_height
    }

    pub fn occupied(&self) -> usize {
        self.inner.lock().occupied
    }

    /// Resets the ring to `new_base_height` (e.g. after reorg or session reset).
    pub fn reset(&self, new_base_height: u64) {
        {
            let mut guard = self.inner.lock();
            guard.base_height = new_base_height;
            guard.expected_hashes.clear();
            guard.occupied = 0;
            for slot in &mut guard.slots {
                *slot = None;
            }
        }
        self.space_notify.notify_waiters();
    }
}

/// Tracks per-peer non-blocking `ImportDeferred` timers (`DeferSync`) using `RandomState` (C6).
pub struct DeferSyncSchedule {
    now: NowFn,
    deferred: Mutex<HashMap<String, (Instant, u64), RandomState>>,
}

impl DeferSyncSchedule {
    pub fn new(now: NowFn) -> Self {
        Self {
            now,
            deferred: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L6),
        }
    }

    /// Parks `peer` until `resume_at` starting at `from_height` without blocking any OS thread.
    pub fn defer(&self, peer: impl Into<String>, resume_at: Instant, from_height: u64) {
        self.deferred
            .lock()
            .insert(peer.into(), (resume_at, from_height));
    }

    /// Reports whether `peer` is currently deferred (auto-sweeping expired entries).
    pub fn is_deferred(&self, peer: &str) -> bool {
        let now = (self.now)();
        let mut guard = self.deferred.lock();
        match guard.get(peer) {
            None => false,
            Some(&(until, _)) if now >= until => {
                guard.remove(peer);
                false
            }
            Some(_) => true,
        }
    }

    /// Returns `(resume_at, from_height)` if `peer` is still deferred.
    pub fn get(&self, peer: &str) -> Option<(Instant, u64)> {
        let now = (self.now)();
        let mut guard = self.deferred.lock();
        match guard.get(peer).copied() {
            None => None,
            Some((until, _)) if now >= until => {
                guard.remove(peer);
                None
            }
            Some(entry) => Some(entry),
        }
    }

    /// Asynchronously awaits `peer`'s deferral timer on the Tokio runtime (non-blocking for other
    /// peers and OS worker threads!).
    pub async fn wait_peer_resume(&self, peer: &str) -> Option<u64> {
        let (until, from_height) = self.get(peer)?;
        tokio::time::sleep_until(until).await;
        self.deferred.lock().remove(peer);
        Some(from_height)
    }
}

/// Stage 1 coordinator pairing `4 x 512` concurrent header windows, peer scoring, `4,096`-slot
/// body assembly ring, and per-peer non-blocking `DeferSync` scheduling.
pub struct WindowedFetcherCoordinator {
    window_count: usize,
    window_size: usize,
    now: NowFn,
    pub scores: Arc<PeerScoreTable>,
    pub ring: Arc<BodyAssemblyRing>,
    pub deferrals: Arc<DeferSyncSchedule>,
    active_windows: Mutex<HashMap<u64, HeaderWindow, RandomState>>,
    next_window_height: Mutex<u64>,
}

impl WindowedFetcherCoordinator {
    pub fn new(start_height: u64) -> Self {
        Self::with_config(
            start_height,
            HEADER_WINDOW_COUNT,
            HEADER_WINDOW_SIZE,
            BODY_RING_SLOTS,
            tokio_now(),
        )
    }

    pub fn with_config(
        start_height: u64,
        window_count: usize,
        window_size: usize,
        body_ring_slots: usize,
        now: NowFn,
    ) -> Self {
        Self {
            window_count: window_count.max(1),
            window_size: window_size.max(1),
            now: Arc::clone(&now),
            scores: Arc::new(PeerScoreTable::new()),
            ring: Arc::new(BodyAssemblyRing::new(start_height, body_ring_slots)),
            deferrals: Arc::new(DeferSyncSchedule::new(now)),
            active_windows: Mutex::with_rank(
                HashMap::with_hasher(RandomState::new()),
                lock_rank::L3,
            ),
            next_window_height: Mutex::with_rank(start_height, lock_rank::L4),
        }
    }

    /// Schedules up to `window_count` (`4`) concurrent `window_size` (`512`) header windows across
    /// top-scored eligible (non-deferred, non-quarantined) peers up to `target_height`.
    pub fn schedule_header_windows(
        &self,
        target_height: u64,
        mut extra_eligible: impl FnMut(&str) -> bool,
    ) -> Vec<HeaderWindow> {
        let mut active = self.active_windows.lock();
        if active.len() >= self.window_count {
            return Vec::new();
        }
        let needed = self.window_count - active.len();
        let peers = self.scores.top_peers(needed, |id| {
            !self.deferrals.is_deferred(id) && extra_eligible(id)
        });
        if peers.is_empty() {
            return Vec::new();
        }

        let mut next_h = self.next_window_height.lock();
        let now = (self.now)();
        let mut assigned = Vec::with_capacity(peers.len());
        for peer_id in peers {
            if *next_h > target_height {
                break;
            }
            let remaining = (target_height - *next_h + 1) as usize;
            let count = remaining.min(self.window_size);
            let win = HeaderWindow {
                peer_id: peer_id.clone(),
                start_height: *next_h,
                count,
                assigned_at: now,
            };
            self.scores.mark_in_flight(&peer_id);
            active.insert(*next_h, win.clone());
            *next_h = next_h.saturating_add(count as u64);
            assigned.push(win);
        }
        assigned
    }

    /// Completes an assigned header window, registers its hashes in the `4,096`-slot body ring,
    /// and updates the peer's RTT/throughput score.
    pub fn complete_header_window(&self, start_height: u64, hashes: &[Hash]) -> bool {
        let removed = self.active_windows.lock().remove(&start_height);
        let Some(win) = removed else {
            return false;
        };
        let elapsed = (self.now)().saturating_duration_since(win.assigned_at);
        self.scores
            .record_sample(&win.peer_id, elapsed, hashes.len());
        self.ring.register_expected(start_height, hashes);
        true
    }

    /// Records a non-blocking `DeferSync` from Stage 4 without touching other peers.
    pub fn handle_defer_sync(&self, peer: &str, resume_at: Instant, from_height: u64) {
        self.deferrals.defer(peer, resume_at, from_height);
    }

    pub fn active_window_count(&self) -> usize {
        self.active_windows.lock().len()
    }
}
