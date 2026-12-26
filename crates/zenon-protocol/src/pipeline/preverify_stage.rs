//! Stage 2 — Dedicated `NumCPU` OS-Thread Stateless Parallel Pre-Verifier
//! (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1).
//!
//! - Runs on dedicated OS worker threads (`std::thread::available_parallelism()`).
//! - Uses a per-thread raw-32B `VerifyingKey` LRU cache (`LruMap<[u8; 32], Option<VerifyingKey>>`
//!   backed by `RandomState`, C6) caching BOTH valid decoded keys AND negative entries, using
//!   cofactorless RFC 8032 `VerifyingKey::verify` (NEVER `verify_strict`!) and enforcing PR #350
//!   (`pub_key.len() != 32 || sig.len() != 64` -> `false`, never panic).
//! - **MANDATORY Error-Precedence Contract:** Stage 2 NEVER drops or rejects a momentum early!
//!   It always forwards every item in exact input order through the bounded reassembly buffer so
//!   Stage 4 produces the exact same sentinel error as serial execution (`parallel_preverify_matches_serial`).

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use ed25519_dalek::{Signature as Ed25519Signature, Verifier as _, VerifyingKey};
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::is_embedded_address;
use zenon_nom::{AccountBlock, DetailedMomentum};
use zenon_pow::pow;
use zenon_vm::verifier::{PreverifiedFlags, PreverifiedMomentum};

use crate::chain_bridge::validate_prefetched_blocks;

/// Default per-thread raw-32B `VerifyingKey` LRU capacity.
pub const DEFAULT_VK_CACHE_CAP: usize = 4096;

/// Per-thread raw-32B Ed25519 `VerifyingKey` LRU cache (`RandomState`, C6) with negative entries.
///
/// Retains exact cofactorless RFC 8032 `VerifyingKey::verify` (ZIP-215 point decompression,
/// NEVER `verify_strict`) and PR #350 length guard (`pk.len() != 32 || sig.len() != 64` -> `false`).
pub struct VerifyingKeyCache {
    lru: LruMap<[u8; 32], Option<VerifyingKey>>,
    hits: u64,
    misses: u64,
    negative_hits: u64,
}

impl VerifyingKeyCache {
    pub fn new(cap: usize) -> Self {
        Self {
            lru: LruMap::new(cap.max(1)),
            hits: 0,
            misses: 0,
            negative_hits: 0,
        }
    }

    /// Verifies an Ed25519 signature using the cached decompressed `VerifyingKey` (or caching
    /// `None` on invalid point encodings). Enforces PR #350 length checks without panicking.
    #[inline]
    pub fn verify(&mut self, pub_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
        let Ok(pk_bytes): Result<[u8; 32], _> = pub_key.try_into() else {
            return false;
        };
        let Ok(sig_bytes): Result<[u8; 64], _> = signature.try_into() else {
            return false;
        };

        let cached_vk = if let Some(entry) = self.lru.get(&pk_bytes) {
            self.hits += 1;
            if entry.is_none() {
                self.negative_hits += 1;
            }
            *entry
        } else {
            self.misses += 1;
            let parsed = VerifyingKey::from_bytes(&pk_bytes).ok();
            self.lru.put(pk_bytes, parsed);
            parsed
        };

        let Some(vk) = cached_vk else {
            return false;
        };
        let sig = Ed25519Signature::from_bytes(&sig_bytes);
        // Cofactorless RFC 8032 verification (NEVER `verify_strict`!).
        vk.verify(message, &sig).is_ok()
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn negative_hits(&self) -> u64 {
        self.negative_hits
    }
}

/// Stateless account-block pre-verification backed by `vk_cache` (NEVER rejects early!).
#[must_use]
pub fn preverify_account_block_cached(
    block: &AccountBlock,
    vk_cache: &mut VerifyingKeyCache,
) -> PreverifiedFlags {
    let mut flags = PreverifiedFlags::empty();
    if !block.hash.is_zero() {
        flags = flags.with_hash(block.compute_hash() == block.hash);
    }
    if !is_embedded_address(block.address)
        && !block.signature.is_empty()
        && !block.public_key.is_empty()
    {
        flags = flags.with_ed25519_sig(vk_cache.verify(
            &block.public_key,
            block.hash.bytes(),
            &block.signature,
        ));
    }
    if block.difficulty != 0
        && !is_embedded_address(block.address)
        && block.difficulty < (1u64 << 63)
    {
        flags = flags.with_pow_unsigned(pow::check_pow_nonce(block));
    }
    flags
}

/// Stage-2 check results for one momentum (everything in [`PreverifiedMomentum`] except the
/// momentum itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreverifyChecks {
    pub mom_hash_valid: bool,
    pub mom_sig_checked: bool,
    pub mom_sig_valid: bool,
    pub block_flags: Vec<PreverifiedFlags>,
}

/// Computes the stateless Stage-2 checks for `detailed` (hash, Ed25519 seal, per-block flags).
///
/// The blocks of a momentum that is refused whatever they are do not get checked: its hash or
/// seal is invalid, or they are not the ones it lists.
#[must_use]
pub fn preverify_checks_cached(
    detailed: &DetailedMomentum,
    vk_cache: &mut VerifyingKeyCache,
) -> PreverifyChecks {
    let mom = &detailed.momentum;
    let mom_hash_valid = mom.compute_hash() == mom.hash;
    let (mom_sig_checked, mom_sig_valid) =
        if !mom.signature.is_empty() && !mom.public_key.is_empty() {
            (
                true,
                vk_cache.verify(&mom.public_key, mom.hash.bytes(), &mom.signature),
            )
        } else {
            (false, false)
        };
    let block_flags =
        if mom_hash_valid && mom_sig_valid && validate_prefetched_blocks(detailed).is_ok() {
            detailed
                .account_blocks
                .iter()
                .map(|b| preverify_account_block_cached(b, vk_cache))
                .collect()
        } else {
            vec![PreverifiedFlags::empty(); detailed.account_blocks.len()]
        };
    PreverifyChecks {
        mom_hash_valid,
        mom_sig_checked,
        mom_sig_valid,
        block_flags,
    }
}

/// Stateless momentum + account-blocks pre-verification backed by `vk_cache` (NEVER rejects early!).
#[must_use]
pub fn preverify_momentum_cached(
    detailed: DetailedMomentum,
    vk_cache: &mut VerifyingKeyCache,
) -> PreverifiedMomentum {
    let checks = preverify_checks_cached(&detailed, vk_cache);
    with_checks(detailed, checks)
}

fn with_checks(detailed: DetailedMomentum, checks: PreverifyChecks) -> PreverifiedMomentum {
    PreverifiedMomentum {
        detailed,
        mom_hash_checked: true,
        mom_hash_valid: checks.mom_hash_valid,
        mom_sig_checked: checks.mom_sig_checked,
        mom_sig_valid: checks.mom_sig_valid,
        block_flags: checks.block_flags,
    }
}

/// Output for a momentum whose Stage-2 checks panicked: nothing is marked pre-verified, so
/// Stage 4 recomputes every hash, signature and PoW check itself (Stage 2 never rejects).
fn unchecked(detailed: DetailedMomentum) -> PreverifiedMomentum {
    let n = detailed.account_blocks.len();
    PreverifiedMomentum {
        detailed,
        mom_hash_checked: false,
        mom_hash_valid: false,
        mom_sig_checked: false,
        mom_sig_valid: false,
        block_flags: vec![PreverifiedFlags::empty(); n],
    }
}

/// Stage-2 check function run by each worker (injectable in tests).
pub type PreverifyCheckFn =
    Arc<dyn Fn(&DetailedMomentum, &mut VerifyingKeyCache) -> PreverifyChecks + Send + Sync>;

/// Output emitted in strict submission order from Stage 2 to Stage 3 / Stage 4.
#[derive(Debug, Clone)]
pub struct Stage2Output {
    pub seq: u64,
    pub source_peer: String,
    pub preverified: PreverifiedMomentum,
}

struct WorkItem {
    seq: u64,
    source_peer: String,
    detailed: DetailedMomentum,
}

/// Dedicated OS-thread stateless pre-verifier pool with ordered reassembly.
pub struct PreverifyPool {
    work_tx: Option<SyncSender<WorkItem>>,
    out_rx: Receiver<Stage2Output>,
    next_seq: u64,
    next_emit: u64,
    reorder_buf: BTreeMap<u64, Stage2Output>,
    workers: Vec<JoinHandle<()>>,
}

impl PreverifyPool {
    /// Spawns `num_threads` dedicated OS threads (`0` = `std::thread::available_parallelism()`).
    pub fn spawn(num_threads: usize, vk_cache_cap: usize, queue_cap: usize) -> Self {
        Self::spawn_with_checks(
            num_threads,
            vk_cache_cap,
            queue_cap,
            Arc::new(preverify_checks_cached),
        )
    }

    /// Like [`PreverifyPool::spawn`] with an explicit Stage-2 check function.
    ///
    /// A panic inside `checks` is contained to its momentum: that item is emitted as
    /// [`PreverifiedMomentum`] with nothing checked (Stage 4 fully re-verifies it), the worker keeps
    /// running, and ordered reassembly never waits on a sequence number that will not arrive.
    pub fn spawn_with_checks(
        num_threads: usize,
        vk_cache_cap: usize,
        queue_cap: usize,
        checks: PreverifyCheckFn,
    ) -> Self {
        let threads = if num_threads == 0 {
            thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 32)
        } else {
            num_threads
        };
        let cap = queue_cap.max(threads * 2);
        let (work_tx, work_rx) = mpsc::sync_channel::<WorkItem>(cap);
        let (out_tx, out_rx) = mpsc::sync_channel::<Stage2Output>(cap);
        let shared_rx = Arc::new(Mutex::with_rank(work_rx, lock_rank::L6));

        let mut workers = Vec::with_capacity(threads);
        for idx in 0..threads {
            let rx = Arc::clone(&shared_rx);
            let tx = out_tx.clone();
            let checks = Arc::clone(&checks);
            let handle = thread::Builder::new()
                .name(format!("zenon-stage2-preverify-{idx}"))
                .spawn(move || {
                    let mut vk_cache = VerifyingKeyCache::new(vk_cache_cap);
                    loop {
                        let item = {
                            let guard = rx.lock();
                            guard.recv()
                        };
                        let Ok(work) = item else {
                            break;
                        };
                        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            checks(&work.detailed, &mut vk_cache)
                        }));
                        let preverified = match outcome {
                            Ok(c) => with_checks(work.detailed, c),
                            Err(_) => {
                                // The cache may hold a half-updated entry: start a fresh one.
                                vk_cache = VerifyingKeyCache::new(vk_cache_cap);
                                zenon_common::zwarn!(
                                    target: zenon_common::logs::targets::PROTOCOL,
                                    seq = work.seq,
                                    "Stage-2 pre-verification panicked; Stage 4 re-verifies the momentum"
                                );
                                unchecked(work.detailed)
                            }
                        };
                        if tx
                            .send(Stage2Output {
                                seq: work.seq,
                                source_peer: work.source_peer,
                                preverified,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .expect("spawn Stage-2 preverify worker thread");
            workers.push(handle);
        }

        Self {
            work_tx: Some(work_tx),
            out_rx,
            next_seq: 0,
            next_emit: 0,
            reorder_buf: BTreeMap::new(),
            workers,
        }
    }

    /// Submits one momentum to the Stage-2 worker pool, returning its monotonic sequence number.
    pub fn submit(
        &mut self,
        source_peer: String,
        detailed: DetailedMomentum,
    ) -> Result<u64, crate::error::ProtocolError> {
        let seq = self.next_seq;
        let tx = self
            .work_tx
            .as_ref()
            .ok_or(crate::error::ProtocolError::Terminated)?;
        tx.send(WorkItem {
            seq,
            source_peer,
            detailed,
        })
        .map_err(|_| crate::error::ProtocolError::Terminated)?;
        self.next_seq += 1;
        Ok(seq)
    }

    /// Receives the next in-order [`Stage2Output`] from the reassembly buffer.
    pub fn recv_ordered(&mut self) -> Option<Stage2Output> {
        loop {
            if let Some(ready) = self.reorder_buf.remove(&self.next_emit) {
                self.next_emit += 1;
                return Some(ready);
            }
            let item = self.out_rx.recv().ok()?;
            self.reorder_buf.insert(item.seq, item);
        }
    }

    /// Convenience helper: pre-verifies an entire batch in parallel across the OS thread pool
    /// and returns results in exact input order, chunking submissions to stay strictly below the
    /// bounded channel capacity so arbitrarily large batches never deadlock.
    pub fn preverify_batch(&mut self, items: Vec<(String, DetailedMomentum)>) -> Vec<Stage2Output> {
        let total = items.len();
        let mut out = Vec::with_capacity(total);
        let chunk_size = self.workers.len().max(1) * 2;
        let mut iter = items.into_iter();
        loop {
            let mut submitted = 0usize;
            for (peer, dm) in iter.by_ref().take(chunk_size) {
                if self.submit(peer, dm).is_ok() {
                    submitted += 1;
                }
            }
            if submitted == 0 {
                break;
            }
            for _ in 0..submitted {
                if let Some(item) = self.recv_ordered() {
                    out.push(item);
                }
            }
        }
        out
    }

    /// Cleanly shuts down and joins all Stage-2 OS worker threads.
    pub fn shutdown(mut self) {
        self.work_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for PreverifyPool {
    fn drop(&mut self) {
        self.work_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}
