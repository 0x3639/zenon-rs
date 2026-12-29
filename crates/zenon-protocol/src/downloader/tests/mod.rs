//! Downloader suites (go-zenon-v1 `internal/protocol/{downloader_attribution,
//! downloader_attribution_internal,downloader_cache,downloader_cache_bytes,downloader_local_failure,
//! downloader_reorg_stage,fetcher_sync_starvation,gossip_relay,local_failure,phase6_regression,
//! protocol,readiness_a3,reorg_stage}_test.go`).

mod cache_test;
mod deferral_test;
mod delivery_test;
mod fork_test;
mod readiness_test;
mod relay_test;
mod session_test;
mod stage_test;
mod window_test;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use tokio::time::Duration;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, Hash};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum, MomentumContent};
use zenon_p2p::BoxFuture;

use super::cache::momentum_bytes;
use super::{Downloader, DownloaderConfig, ImportFailure, ImportOutcome, SyncPeer};
use crate::attribution::BatchAttribution;
use crate::chain_bridge::MAX_SIDE_CHAIN_ROLLBACK_DEPTH;
use crate::clock::{tokio_now, NowFn};
use crate::error::ProtocolError;
use crate::peer::RelayedMomentum;
use crate::quarantine::{PeerQuarantine, PEER_QUARANTINE_CAP, PEER_QUARANTINE_PERIOD};

type Detailed = Arc<DetailedMomentum>;

/// Holds an import until it is released or the test ends. An import that waited for a test that
/// failed would keep the runtime from shutting down.
struct Held(Arc<AtomicBool>);

impl Held {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    /// What the import calls to wait for the release.
    fn waiter(&self) -> impl Fn() + Send + Sync + 'static {
        let held = Arc::clone(&self.0);
        move || {
            while held.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    fn release(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}

/// A hash made of `prefix` and `n`.
fn fake_hash(prefix: u8, n: u64) -> Hash {
    let mut bytes = [0u8; 9];
    bytes[0] = prefix;
    bytes[1..].copy_from_slice(&n.to_be_bytes());
    Hash::new(&bytes)
}

/// `n` momentums on top of `parent`, each what its hash names and committing to the one
/// account-block it carries. `salt` tells branches apart.
fn extend(parent: &Momentum, n: usize, salt: u8) -> Vec<Detailed> {
    let mut previous = (parent.hash, parent.height);
    (0..n)
        .map(|_| {
            let height = previous.1 + 1;
            let mut raw = [0u8; 20];
            raw[0] = salt;
            raw[1..9].copy_from_slice(&height.to_be_bytes());
            let block = AccountBlock {
                address: Address::from_bytes(&raw).expect("address"),
                height: 1,
                hash: fake_hash(salt, height),
                ..Default::default()
            };
            let mut momentum = Momentum {
                version: 1,
                chain_identifier: 3,
                height,
                previous_hash: previous.0,
                timestamp_unix: 1_000 + 10 * height,
                content: MomentumContent(vec![block.header()]),
                ..Default::default()
            };
            momentum.hash = momentum.compute_hash();
            previous = (momentum.hash, height);
            Arc::new(DetailedMomentum::new(momentum, vec![block]))
        })
        .collect()
}

/// A chain of `height` momentums, genesis included.
fn chain_of(height: usize, salt: u8) -> Vec<Detailed> {
    let above_nothing = Momentum::default();
    extend(&above_nothing, height, salt)
}

/// `parent` with `n` more momentums.
fn grown(parent: &[Detailed], n: usize, salt: u8) -> Vec<Detailed> {
    let mut chain = parent.to_vec();
    chain.extend(extend(&parent[parent.len() - 1].momentum, n, salt));
    chain
}

/// Bytes that claim the hash of `dm` but are a different momentum.
fn forged_header(dm: &DetailedMomentum) -> Detailed {
    let mut momentum = dm.momentum.clone();
    momentum.previous_hash = fake_hash(0xde, 0xad);
    Arc::new(DetailedMomentum::new(momentum, dm.account_blocks.clone()))
}

/// The header of `dm` with an account-block it does not commit to.
fn forged_body(dm: &DetailedMomentum) -> Detailed {
    let other = AccountBlock {
        height: 1,
        hash: fake_hash(0x99, 1),
        ..Default::default()
    };
    Arc::new(DetailedMomentum::new(dm.momentum.clone(), vec![other]))
}

const MIB: u64 = 1024 * 1024;

/// `dm` under a signature that makes it take `bytes` of memory. No hash covers a signature, so it
/// stays what its hash names.
fn sized(dm: &DetailedMomentum, bytes: u64) -> Detailed {
    let mut dm = dm.clone();
    dm.momentum.signature = Vec::new();
    dm.momentum.signature = vec![0; (bytes - momentum_bytes(&dm)) as usize];
    assert_eq!(momentum_bytes(&dm), bytes);
    Arc::new(dm)
}

/// The local chain. It takes what the real one takes: momentums that extend it, and a fork that
/// is longer and leaves it within [`MAX_SIDE_CHAIN_ROLLBACK_DEPTH`].
struct SimChain {
    canonical: Mutex<Vec<Detailed>>,
}

impl SimChain {
    fn new(chain: &[Detailed]) -> Arc<Self> {
        Arc::new(Self {
            canonical: Mutex::with_rank(chain.to_vec(), lock_rank::L7),
        })
    }

    fn height(&self) -> u64 {
        self.canonical.lock().len() as u64
    }

    fn head(&self) -> Hash {
        self.canonical
            .lock()
            .last()
            .map_or(Hash::ZERO, |dm| dm.momentum.hash)
    }

    fn has(&self, hash: Hash) -> bool {
        self.canonical
            .lock()
            .iter()
            .any(|dm| dm.momentum.hash == hash)
    }

    /// Takes `batch`, or reports where it failed.
    fn import(&self, batch: &[Detailed]) -> (usize, bool, Option<ProtocolError>) {
        let mut chain = self.canonical.lock();
        for (i, pair) in batch.windows(2).enumerate() {
            if pair[1].momentum.previous_hash != pair[0].momentum.hash {
                let err = ProtocolError::msg("does not chain");
                return (i + 1, false, Some(ProtocolError::batch_rejected(err)));
            }
        }
        let known = |dm: &&Detailed| {
            let at = dm.momentum.height as usize;
            at >= 1
                && chain
                    .get(at - 1)
                    .is_some_and(|c| c.momentum.hash == dm.momentum.hash)
        };
        let skip = batch.iter().take_while(known).count();
        let Some(first) = batch.get(skip) else {
            return (0, false, None);
        };
        let Some(at) = chain
            .iter()
            .position(|dm| dm.momentum.hash == first.momentum.previous_hash)
        else {
            let err = ProtocolError::msg("previous momentum is unknown");
            return (skip, false, Some(ProtocolError::batch_misplaced(err)));
        };
        let depth = (chain.len() - at - 1) as u64;
        if depth > MAX_SIDE_CHAIN_ROLLBACK_DEPTH {
            let err = ProtocolError::msg("fork is too deep");
            return (skip, false, Some(ProtocolError::batch_misplaced(err)));
        }
        if depth > 0 && at + 1 + batch.len() - skip <= chain.len() {
            let err = ProtocolError::msg("fork is not longer");
            return (skip, false, Some(ProtocolError::batch_inconclusive(err)));
        }
        chain.truncate(at + 1);
        chain.extend(batch[skip..].iter().cloned());
        (0, true, None)
    }
}

/// `(from, count)` to the hashes to reply with, newest first, or `None` for no reply.
type HashReply = Box<dyn Fn(u64, usize) -> Option<Vec<Hash>> + Send + Sync>;
type BlockReply = Box<dyn Fn(&[Hash]) -> Option<Vec<Detailed>> + Send + Sync>;

/// A peer that answers from a script.
struct SimPeer {
    id: String,
    height: AtomicU64,
    relayed: Mutex<Option<RelayedMomentum>>,
    delay: Duration,
    hashes: HashReply,
    blocks: BlockReply,
    asked_hashes: Mutex<Vec<(u64, usize)>>,
    asked_blocks: Mutex<Vec<Vec<Hash>>>,
    downloader: OnceLock<Weak<Downloader>>,
}

/// Replies with the hashes of `chain`.
fn hashes_of(chain: &[Detailed]) -> HashReply {
    let hashes: Vec<Hash> = chain.iter().map(|dm| dm.momentum.hash).collect();
    Box::new(move |from, count| {
        let from = (from as usize - 1).min(hashes.len());
        let to = (from + count).min(hashes.len());
        Some(hashes[from..to].iter().rev().copied().collect())
    })
}

/// Replies with the momentums of `chain` asked for, the first `limit` of them.
fn blocks_of(chain: &[Detailed], limit: usize) -> BlockReply {
    let by_hash: HashMap<Hash, Detailed> = chain
        .iter()
        .map(|dm| (dm.momentum.hash, Arc::clone(dm)))
        .collect();
    Box::new(move |hashes| {
        let known = hashes.iter().filter_map(|hash| by_hash.get(hash));
        Some(known.take(limit).cloned().collect())
    })
}

/// Replies with nothing at all.
fn silent_hashes() -> HashReply {
    Box::new(|_, _| None)
}

fn silent_blocks() -> BlockReply {
    Box::new(|_| None)
}

impl SimPeer {
    fn new(id: &str, height: u64, hashes: HashReply, blocks: BlockReply) -> Arc<Self> {
        Self::slow(id, height, Duration::ZERO, hashes, blocks)
    }

    fn slow(
        id: &str,
        height: u64,
        delay: Duration,
        hashes: HashReply,
        blocks: BlockReply,
    ) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_string(),
            height: AtomicU64::new(height),
            relayed: Mutex::with_rank(None, lock_rank::L7),
            delay,
            hashes,
            blocks,
            asked_hashes: Mutex::with_rank(Vec::new(), lock_rank::L7),
            asked_blocks: Mutex::with_rank(Vec::new(), lock_rank::L7),
            downloader: OnceLock::new(),
        })
    }

    /// A peer that serves `chain`.
    fn serving(id: &str, chain: &[Detailed]) -> Arc<Self> {
        Self::new(
            id,
            chain.len() as u64,
            hashes_of(chain),
            blocks_of(chain, usize::MAX),
        )
    }

    /// A peer that advertises `height` and never answers.
    fn silent(id: &str, height: u64) -> Arc<Self> {
        Self::new(id, height, silent_hashes(), silent_blocks())
    }

    fn block_requests(&self) -> Vec<Vec<Hash>> {
        self.asked_blocks.lock().clone()
    }

    fn hash_requests(&self) -> Vec<(u64, usize)> {
        self.asked_hashes.lock().clone()
    }

    /// Delivers a reply after the delay of this peer.
    fn reply(&self, deliver: impl FnOnce(&Downloader, &str) + Send + 'static) {
        let Some(downloader) = self.downloader.get().and_then(Weak::upgrade) else {
            return;
        };
        if self.delay.is_zero() {
            deliver(&downloader, &self.id);
            return;
        }
        let (id, delay) = (self.id.clone(), self.delay);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            deliver(&downloader, &id);
        });
    }
}

impl SyncPeer for SimPeer {
    fn id(&self) -> &str {
        &self.id
    }

    fn height(&self) -> u64 {
        self.height.load(Ordering::SeqCst)
    }

    fn held_and_relayed(&self) -> (u64, Option<RelayedMomentum>) {
        (self.height(), *self.relayed.lock())
    }

    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(async move {
            self.asked_hashes.lock().push((from, count));
            if let Some(hashes) = (self.hashes)(from, count) {
                self.reply(move |downloader, id| {
                    downloader.deliver_hashes(id, &hashes);
                });
            }
            Ok(())
        })
    }

    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(async move {
            let blocks = (self.blocks)(&hashes);
            self.asked_blocks.lock().push(hashes);
            if let Some(blocks) = blocks {
                self.reply(move |downloader, id| {
                    downloader.deliver_blocks(id, &blocks);
                });
            }
            Ok(())
        })
    }
}

/// Stands in for the import. Takes the chain, who the batch is held against, and the batch.
type ImportHook =
    Arc<dyn Fn(&SimChain, &BatchAttribution, &[Detailed]) -> ImportOutcome + Send + Sync>;

/// Imports into the chain and names the culprit as the protocol manager does.
fn import_into(
    chain: &SimChain,
    attribution: &BatchAttribution,
    batch: &[Detailed],
) -> ImportOutcome {
    let (index, imported, err) = chain.import(batch);
    ImportOutcome {
        imported,
        failure: err.map(|err| ImportFailure {
            culprit: attribution.culprit(batch, index, &err).cloned(),
            momentum: batch[index].momentum.hash,
            err,
        }),
    }
}

/// A downloader over a [`SimChain`].
struct Sim {
    chain: Arc<SimChain>,
    downloader: Arc<Downloader>,
    quarantine: Arc<PeerQuarantine>,
    /// Peers disconnected for a failure, in order.
    dropped: Arc<Mutex<Vec<String>>>,
    /// Peers quarantined for a forged momentum, in order.
    rejected: Arc<Mutex<Vec<String>>>,
    fatal: Arc<Mutex<Vec<String>>>,
}

/// What differs from the usual [`Sim`].
struct SimOptions {
    min_peers: usize,
    spill_dir: Option<PathBuf>,
    now: NowFn,
    import: ImportHook,
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            min_peers: 0,
            spill_dir: None,
            now: tokio_now(),
            import: Arc::new(import_into),
        }
    }
}

impl Sim {
    fn new(local: &[Detailed]) -> Self {
        Self::with(local, SimOptions::default())
    }

    fn with(local: &[Detailed], options: SimOptions) -> Self {
        let SimOptions {
            min_peers,
            spill_dir,
            now,
            import,
        } = options;
        let list = || Arc::new(Mutex::with_rank(Vec::<String>::new(), lock_rank::L7));
        let (dropped, rejected, fatal) = (list(), list(), list());
        let chain = SimChain::new(local);
        let quarantine = Arc::new(PeerQuarantine::new(
            PEER_QUARANTINE_PERIOD,
            PEER_QUARANTINE_CAP,
            Arc::clone(&now),
        ));
        let config = DownloaderConfig {
            height: {
                let chain = Arc::clone(&chain);
                Arc::new(move || chain.height())
            },
            has_momentum: {
                let chain = Arc::clone(&chain);
                Arc::new(move |hash| chain.has(hash))
            },
            import: {
                let chain = Arc::clone(&chain);
                Arc::new(move |attribution, batch| import(&chain, attribution, batch))
            },
            quarantine: Arc::clone(&quarantine),
            spill_dir,
            min_peers,
            drop_peer: {
                let dropped = Arc::clone(&dropped);
                Arc::new(move |id| dropped.lock().push(id.to_string()))
            },
            reject_peer: {
                let (rejected, quarantine) = (Arc::clone(&rejected), Arc::clone(&quarantine));
                Arc::new(move |id, _| {
                    quarantine.add(id);
                    rejected.lock().push(id.to_string());
                })
            },
            fatal: {
                let fatal = Arc::clone(&fatal);
                Arc::new(move |msg, err| fatal.lock().push(format!("{msg}: {err}")))
            },
            now,
        };
        Self {
            chain,
            downloader: Downloader::new(config),
            quarantine,
            dropped,
            rejected,
            fatal,
        }
    }

    fn add(&self, peer: &Arc<SimPeer>) {
        let _ = peer.downloader.set(Arc::downgrade(&self.downloader));
        self.downloader
            .register_peer(Arc::clone(peer) as Arc<dyn SyncPeer>);
    }

    async fn sync(&self, origin: &Arc<SimPeer>) -> Result<(), ProtocolError> {
        self.downloader
            .synchronise_with(Arc::clone(origin) as Arc<dyn SyncPeer>)
            .await
    }

    #[track_caller]
    fn expect_untouched(&self, id: &str, what: &str) {
        let blamed = |list: &Mutex<Vec<String>>| list.lock().iter().any(|p| p == id);
        assert!(!blamed(&self.dropped), "{what}: {id} was dropped");
        assert!(!blamed(&self.rejected), "{what}: {id} was rejected");
        assert!(!self.quarantine.active(id), "{what}: {id} is quarantined");
        assert!(
            !self.downloader.unproductive(id),
            "{what}: {id} is passed over"
        );
    }

    #[track_caller]
    fn expect_height(&self, want: &[Detailed]) {
        assert_eq!(self.chain.height(), want.len() as u64, "local height");
        assert_eq!(
            self.chain.head(),
            want[want.len() - 1].momentum.hash,
            "local head"
        );
    }
}

/// Waits until `done`, in the time of the runtime.
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what} did not happen");
}
