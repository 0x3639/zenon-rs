//! Multi-core bounded sync pipeline (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1, Stages 1–5 + Stage 4b).
//!
//! ## Production Wiring Status (Phase 6 -> Phase 7/8)
//! - **Live in Phase 6 (`ProtocolManager::insert_from_download`, `ChainBridgeImpl`, `sync.rs`):**
//!   - Stage 2 ([`PreverifyPool`]) pre-verifies downloaded momentum batches in parallel across
//!     dedicated OS worker threads (preserving exact Go sentinel precedence).
//!   - Stage 3 ([`PrefetchPool`]) warms `HotStateCache` via lock-free MVCC `FrontierView` snapshots
//!     (`try_prefetch_fill(snap_tx_id, ...)`).
//!   - Stage 4 (`ChainBridgeImpl::insert_preverified_chain`) executes under `InsertGuard`
//!     consulting `PreverifiedMomentum` flags at the exact Go sentinel sites.
//!   - Stage 5 (`ChainManager::drain_storage`) flushes staged batches durably on sync session
//!     completion, idle `force_sync` ticks, and clean `ProtocolManager::stop()`.
//! - **Staged Components (Unit-Tested & Lean-Verified in Phase 6; Live Cutover Scheduled for
//!   Phase 7/8):**
//!   - [`fetcher_stage`] (`WindowedFetcherCoordinator`, `BodyAssemblyRing`, `DeferSyncSchedule`):
//!     `Downloader` currently drives the Go eth/61 ancestor-search and peer-fetch transport loop
//!     feeding Stages 2–5; multi-peer windowed body assembly replaces the eth/61 fetch loop in
//!     Phase 7/8.
//!   - [`commit_stage`] (`Stage4bBatchTracker`, `Stage4bVerifier`): off-thread streaming
//!     `ChangesHash` overlap and ordered `>= i` rewind/index-unwind cutover is scheduled alongside
//!     the Stage-1 windowed coordinator cutover in Phase 7/8.
//!
//! - [`fetcher_stage`]: Stage 1 async multi-peer windowed coordinator (`4 x 512` header windows,
//!   `4,096`-slot body assembly ring, `Notify` wakeups, non-blocking `DeferSync`).
//! - [`preverify_stage`]: Stage 2 dedicated OS-thread stateless parallel pre-verifier with
//!   per-thread raw-32B `VerifyingKey` LRU (`RandomState`, negative entries, PR #350 length guard)
//!   and strict error-precedence preservation.
//! - [`prefetch_stage`]: Stage 3 `8`-thread MVCC snapshot prefetcher warming `HotStateCache` via
//!   `try_prefetch_fill(snap_tx_id, ...)` (C1).
//! - [`commit_stage`]: Stage 4 single-writer `InsertGuard` executor + Stage 4b off-thread
//!   streaming `ChangesHash` verification enforcing strict `< j` ordering, wait-before-post-
//!   `changesHash` error, `>= i` rewind/index unwind, C3 split anti-poisoning disposition, and
//!   idle flush.

pub mod commit_stage;
pub mod fetcher_stage;
pub mod prefetch_stage;
pub mod preverify_stage;

#[cfg(test)]
mod tests;

use tokio::time::Instant;
use zenon_common::types::HashHeight;

use crate::error::ProtocolError;

pub use commit_stage::{
    classify_stage4b_mismatch, ChangesHashKind, ChangesHashTask, ChangesHashVerdict,
    Stage4BatchOutcome, Stage4ItemOutcome, Stage4bBatchTracker, Stage4bVerifier,
};
pub use fetcher_stage::{
    BodyAssemblyRing, DeferSyncSchedule, FetchedMomentum, HeaderWindow, PeerScore, PeerScoreTable,
    WindowedFetcherCoordinator, BODY_RING_SLOTS, HEADER_WINDOW_COUNT, HEADER_WINDOW_SIZE,
};
pub use prefetch_stage::{
    collect_prefetch_keys, prefetch_into_hot_cache, PrefetchPool, DEFAULT_PREFETCH_THREADS,
};
pub use preverify_stage::{
    preverify_account_block_cached, preverify_momentum_cached, PreverifyPool, Stage2Output,
    VerifyingKeyCache, DEFAULT_VK_CACHE_CAP,
};

/// Control messages emitted back from Stage 4 to Stage 1's async Tokio coordinator.
#[derive(Debug, Clone)]
pub enum PipelineControl {
    /// Non-blocking deferral on `ImportDeferred`: Stage 4 committed `0..i` and asks Stage 1 to
    /// park ONLY `peer` asynchronously via `tokio::time::sleep_until(resume_at)` before retrying
    /// from `from_height`.
    DeferSync {
        peer: String,
        resume_at: Instant,
        from_height: u64,
    },
    /// Peer delivered a rejected or uncommitted-body momentum; Stage 1 / handler quarantines
    /// `peer` for `1h`.
    QuarantinePeer {
        peer: String,
        momentum: HashHeight,
        poisons_candidate_hash: bool,
        reason: ProtocolError,
    },
}

/// Sizing knobs for the multi-core sync pipeline.
#[derive(Debug, Clone, Copy)]
pub struct PipelineConfig {
    /// Number of Stage-2 stateless pre-verifier OS threads (`0` = `available_parallelism()`).
    pub preverify_threads: usize,
    /// Number of Stage-3 MVCC snapshot prefetcher OS threads (default `8`).
    pub prefetch_threads: usize,
    /// Number of Stage-4b off-thread streaming `ChangesHash` OS threads (default `2`).
    pub changes_hash_threads: usize,
    /// Per-thread Stage-2 `VerifyingKey` LRU capacity (default `4,096`).
    pub vk_cache_cap: usize,
    /// Ordered reassembly buffer capacity between Stage 2 and Stage 3 (default `512`).
    pub reassembly_cap: usize,
    /// Stage-1 header window count (default `4`).
    pub header_windows: usize,
    /// Stage-1 header window size (default `512`).
    pub header_window_size: usize,
    /// Stage-1 body assembly ring capacity (default `4,096`).
    pub body_ring_slots: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            preverify_threads: 0,
            prefetch_threads: DEFAULT_PREFETCH_THREADS,
            changes_hash_threads: 2,
            vk_cache_cap: DEFAULT_VK_CACHE_CAP,
            reassembly_cap: 512,
            header_windows: HEADER_WINDOW_COUNT,
            header_window_size: HEADER_WINDOW_SIZE,
            body_ring_slots: BODY_RING_SLOTS,
        }
    }
}
