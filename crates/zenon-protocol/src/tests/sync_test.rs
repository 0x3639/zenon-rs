//! Sync sessions through the protocol manager, over real connections: when one starts, who it is
//! with, and what happens to that peer (go-zenon-v1 `internal/protocol/{downloader,manager}.go`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};
use zenon_chain::ChainError;
use zenon_common::cancel::CancellationToken;
use zenon_common::types::Hash;
use zenon_nom::{encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum};
use zenon_p2p::{msg_pipe, DiscReason, Msg, MsgReader, MsgWriter};
use zenon_vm::verifier::VerifierError;

use crate::clock::tokio_now;
use crate::error::{Error, ProtocolError};
use crate::handler::ProtocolManager;
use crate::interfaces::{
    ChainBridge, ChainManager, GossipAdmission, InsertChainResult, SyncState, TxPool,
};
use crate::peer::Peer;
use crate::protocol::{
    decode_hash_list, encode_hash_list, GetBlockHashesFromNumberData, StatusData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, PROTOCOL_VERSIONS,
    STATUS_MSG,
};
use crate::tests::announce_test::{linked_chain, MemChain};
use crate::tests::{fatal_chain_errors, StubP2pPeer};

type Detailed = Arc<DetailedMomentum>;
/// `(from, amount)` to the hash list to answer with, newest first, or `None` for no answer.
type HashReply = Box<dyn Fn(u64, u64) -> Option<Vec<Hash>> + Send>;

/// The hashes of `chain`, as a genuine peer sends them.
fn hashes_of(chain: &[Detailed]) -> HashReply {
    let chain = chain.to_vec();
    Box::new(move |from, amount| {
        let asked = |dm: &&Detailed| (from..from + amount).contains(&dm.momentum.height);
        let known = chain.iter().rev().filter(asked);
        Some(known.map(|dm| dm.momentum.hash).collect())
    })
}

/// A peer connected through [`ProtocolManager::handle`], handshake included.
struct Remote {
    id: String,
    discs: mpsc::UnboundedReceiver<DiscReason>,
}

impl Remote {
    /// Connects a peer whose head is the last momentum of `chain` and that serves it, with hash
    /// lists from `hashes`.
    async fn connect(
        pm: &Arc<ProtocolManager>,
        id: u8,
        chain: &[Detailed],
        hashes: HashReply,
    ) -> Self {
        let (app, net) = msg_pipe();
        let (p2p, discs) = StubP2pPeer::with_disconnect(id, None);
        let version = PROTOCOL_VERSIONS[0];
        let peer = Arc::new(Peer::new(u64::from(version), 1, p2p, net));
        let connected = Self {
            id: peer.id.clone(),
            discs,
        };
        let manager = Arc::clone(pm);
        tokio::spawn(async move { manager.handle(peer).await });

        let head = &chain[chain.len() - 1].momentum;
        let status = StatusData {
            protocol_version: version,
            network_id: 1,
            td: head.height,
            current_block: head.hash,
            genesis_block: chain[0].momentum.hash,
        };
        let chain = chain.to_vec();
        tokio::spawn(async move {
            let status = Msg::from_bytes(STATUS_MSG, status.rlp_encode_to_vec());
            let _ = app.write_msg(status).await;
            while let Ok(mut msg) = app.read_msg().await {
                let raw = msg.read_all();
                let reply = match msg.code {
                    GET_BLOCK_HASHES_FROM_NUMBER_MSG => {
                        let query = GetBlockHashesFromNumberData::rlp_decode(&raw).unwrap();
                        let Some(hashes) = hashes(query.number, query.amount) else {
                            continue;
                        };
                        Msg::from_bytes(BLOCK_HASHES_MSG, encode_hash_list(&hashes))
                    }
                    GET_BLOCKS_MSG => {
                        let wanted = decode_hash_list(&raw, usize::MAX).unwrap();
                        let blocks: Vec<DetailedMomentum> = chain
                            .iter()
                            .filter(|dm| wanted.contains(&dm.momentum.hash))
                            .map(|dm| (**dm).clone())
                            .collect();
                        let raw = encode_detailed_momentums(&blocks).expect("encode");
                        Msg::from_bytes(BLOCKS_MSG, raw)
                    }
                    _ => continue,
                };
                let _ = app.write_msg(reply).await;
            }
        });
        for _ in 0..1_000 {
            // A useless one may be out again already.
            if pm.peers.peer(&connected.id).is_some() || !connected.discs.is_empty() {
                return connected;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("peer {id} was not admitted");
    }

    #[track_caller]
    fn expect_connected(&mut self, pm: &ProtocolManager, what: &str) {
        let reason = self.discs.try_recv().ok();
        assert_eq!(reason, None, "{what}: disconnected");
        assert!(pm.peers.peer(&self.id).is_some(), "{what}: not registered");
        assert!(!pm.quarantined(&self.id), "{what}: quarantined");
    }
}

fn new_manager(min_peers: usize, bridge: Arc<dyn ChainBridge>) -> Arc<ProtocolManager> {
    ProtocolManager::new_with_clock(min_peers, 1, bridge, tokio_now())
}

/// A node with fewer peers than `MinPeers` still syncs with the ones it has. The minimum only
/// matters to pillars and to the reported sync state.
#[tokio::test(start_paused = true)]
async fn sync_starts_below_min_peers() {
    let chain = linked_chain(40);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(8, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
    pm.start();
    let mut peer = Remote::connect(&pm, 1, &chain, hashes_of(&chain)).await;
    bridge
        .wait_height(40, Duration::from_secs(30), "sync with the only peer")
        .await;
    peer.expect_connected(&pm, "sync with the only peer");
    pm.stop().await;
}

/// The reported target covers the peers however few there are.
#[tokio::test(start_paused = true)]
async fn sync_info_reports_the_best_peer_below_min_peers() {
    let chain = linked_chain(40);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(8, bridge);
    let _peer = Remote::connect(&pm, 1, &chain, hashes_of(&chain)).await;
    let info = pm.sync_info();
    assert_eq!(info.state, SyncState::NotEnoughPeers);
    assert_eq!((info.current_height, info.target_height), (1, 40));
    pm.stop().await;
}

/// A peer that is slow to answer is passed over for a while, not disconnected, and synced with
/// again after that.
#[tokio::test(start_paused = true)]
async fn slow_peer_stays_connected() {
    let chain = linked_chain(40);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
    pm.start();
    let start = Instant::now();
    let genuine = hashes_of(&chain);
    let hashes: HashReply = Box::new(move |from, amount| {
        (start.elapsed() > Duration::from_secs(100)).then(|| genuine(from, amount))?
    });
    let mut slow = Remote::connect(&pm, 1, &chain, hashes).await;
    let mut other = Remote::connect(&pm, 2, &chain[..1], hashes_of(&chain[..1])).await;
    tokio::time::sleep(Duration::from_secs(90)).await;
    slow.expect_connected(&pm, "after 90 s without an answer");
    bridge
        .wait_height(40, Duration::from_secs(120), "sync once it answers")
        .await;
    slow.expect_connected(&pm, "after the sync");
    other.expect_connected(&pm, "all along");
    pm.stop().await;
}

/// An origin that has nothing for the heights it advertised is disconnected as useless, whether
/// at the start or later on.
#[tokio::test(start_paused = true)]
async fn origin_without_the_hashes_it_advertised_is_disconnected() {
    for served in [0, 512] {
        let chain = linked_chain(700);
        let bridge = MemChain::new(&chain[..1]);
        let pm = new_manager(1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
        pm.start();
        let genuine = hashes_of(&chain[..1 + served]);
        let mut peer = Remote::connect(&pm, 1, &chain, genuine).await;
        let reason = tokio::time::timeout(Duration::from_secs(30), peer.discs.recv())
            .await
            .unwrap_or_else(|_| panic!("{served} served: still connected after 30 s"));
        assert_eq!(reason, Some(DiscReason::USELESS_PEER), "{served} served");
        assert!(pm.peers.peer(&peer.id).is_none(), "{served} served");
        pm.stop().await;
    }
}

/// A [`MemChain`] that fails its first imports with `failure`.
struct FailingChain {
    inner: Arc<MemChain>,
    left: AtomicUsize,
    failure: fn() -> Error,
}

impl TxPool for FailingChain {
    fn add_account_blocks(
        &self,
        blocks: &[AccountBlock],
        cancel: &CancellationToken,
    ) -> GossipAdmission {
        self.inner.add_account_blocks(blocks, cancel)
    }
}

impl ChainManager for FailingChain {
    fn has_block(&self, hash: Hash) -> bool {
        self.inner.has_block(hash)
    }
    fn get_block_hashes_from_hash(&self, hash: Hash, amount: u64) -> Result<Vec<Hash>, Error> {
        self.inner.get_block_hashes_from_hash(hash, amount)
    }
    fn get_block(&self, hash: Hash) -> Result<Option<Detailed>, Error> {
        self.inner.get_block(hash)
    }
    fn get_block_hashes_from_number(&self, number: u64, amount: u64) -> Result<Vec<Hash>, Error> {
        self.inner.get_block_hashes_from_number(number, amount)
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        self.inner.current_block()
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        self.inner.status()
    }
    fn insert_chain(&self, chain: &[Detailed]) -> InsertChainResult {
        let (index, _, err) = self.insert_chain_moved(chain);
        (index, err)
    }
    fn insert_chain_moved(&self, chain: &[Detailed]) -> (usize, bool, Option<Error>) {
        // One import at a time.
        let left = self.left.load(Ordering::SeqCst);
        if left > 0 {
            self.left.store(left - 1, Ordering::SeqCst);
            return (0, false, Some((self.failure)()));
        }
        self.inner.insert_chain_moved(chain)
    }
}

/// A failure of this node while it imports is not held against the peer that served the
/// momentums: it stays connected, and the next session with it succeeds.
#[tokio::test(start_paused = true)]
async fn local_import_failure_keeps_the_serving_peer() {
    type Failure = fn() -> Error;
    let failures: [(&str, Failure); 3] = [
        ("store", || Error::msg("store: disk full")),
        ("verifier internal", || {
            VerifierError::Internal("rollback patch unavailable".into()).into()
        }),
        ("deferred", || {
            ProtocolError::import_deferred(Instant::now() + Duration::from_secs(5), None)
        }),
    ];
    for (what, failure) in failures {
        let chain = linked_chain(40);
        let inner = MemChain::new(&chain[..1]);
        let bridge = Arc::new(FailingChain {
            inner: Arc::clone(&inner),
            left: AtomicUsize::new(2),
            failure,
        });
        let pm = new_manager(1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
        pm.start();
        let mut peer = Remote::connect(&pm, 1, &chain, hashes_of(&chain)).await;
        inner.wait_height(40, Duration::from_secs(120), what).await;
        assert_eq!(bridge.left.load(Ordering::SeqCst), 0, "{what}");
        peer.expect_connected(&pm, what);
        pm.stop().await;
    }
}

/// Nothing can be imported after such a failure, so no other session starts until the node has stopped
/// because of it. go-zenon-v1 does start them: only the stop cancels the context of its `syncLoop`.
#[tokio::test(start_paused = true)]
async fn no_session_follows_one_that_ended_the_chain() {
    let failures: [fn() -> Error; 3] = [
        || fatal_chain_errors()[0].clone(),
        || fatal_chain_errors()[1].clone(),
        || ChainError::Halted("state uncertain".into()).into(),
    ];
    for failure in failures {
        let chain = linked_chain(40);
        let bridge = Arc::new(FailingChain {
            inner: MemChain::new(&chain[..1]),
            left: AtomicUsize::new(1_000),
            failure,
        });
        let pm = new_manager(1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
        pm.start();
        let mut peer = Remote::connect(&pm, 1, &chain, hashes_of(&chain)).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let imports = 1_000 - bridge.left.load(Ordering::SeqCst);
        assert_eq!(imports, 1, "{}", failure());
        peer.expect_connected(&pm, "a failure of this node");
        pm.stop().await;
    }
}
