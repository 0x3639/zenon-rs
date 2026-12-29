//! Announcements, fetches and sync replies through the protocol manager
//! (go-zenon-v1 `internal/protocol/fetcher_{notify,retry,sync_starvation}_test.go`).

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::time::{timeout, Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{
    decode_detailed_momentums, encode_detailed_momentum, encode_detailed_momentums, AccountBlock,
    DetailedMomentum, Momentum,
};
use zenon_p2p::{msg_pipe, Msg, MsgPipeRw, MsgReader, MsgWriter};

use crate::clock::SteppedClock;
use crate::error::Error;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, GossipAdmission, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::protocol::{
    decode_hash_list, encode_hash_list, GetBlockHashesFromNumberData, BLOCKS_MSG, BLOCK_HASHES_MSG,
    GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG,
    PROTOCOL_VERSIONS,
};
use crate::tests::StubP2pPeer;

struct MemChainState {
    chain: Vec<Arc<DetailedMomentum>>,
    heights: HashMap<Hash, usize>,
    lookups: usize,
}

/// A chain kept in memory that takes any momentum extending its head.
pub(crate) struct MemChain {
    state: Mutex<MemChainState>,
}

impl MemChain {
    pub(crate) fn new(chain: &[Arc<DetailedMomentum>]) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::with_rank(
                MemChainState {
                    chain: chain.to_vec(),
                    heights: chain
                        .iter()
                        .enumerate()
                        .map(|(i, dm)| (dm.momentum.hash, i))
                        .collect(),
                    lookups: 0,
                },
                lock_rank::L7,
            ),
        })
    }

    pub(crate) fn height(&self) -> u64 {
        self.state.lock().chain.len() as u64
    }

    fn lookups(&self) -> usize {
        self.state.lock().lookups
    }

    pub(crate) async fn wait_height(&self, want: u64, within: Duration, what: &str) {
        let deadline = Instant::now() + within;
        while self.height() < want {
            assert!(
                Instant::now() < deadline,
                "{what}: height {} of {want} after {within:?}",
                self.height()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl TxPool for MemChain {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        GossipAdmission::default()
    }
}

impl ChainManager for MemChain {
    fn has_block(&self, hash: Hash) -> bool {
        let mut s = self.state.lock();
        s.lookups += 1;
        s.heights.contains_key(&hash)
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        let s = self.state.lock();
        Ok(s.heights.get(&hash).map(|&i| Arc::clone(&s.chain[i])))
    }
    fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        let s = self.state.lock();
        Ok(s.chain.last().expect("genesis").momentum.clone())
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        let s = self.state.lock();
        let head = &s.chain.last().expect("genesis").momentum;
        Ok((head.height, head.hash, s.chain[0].momentum.hash))
    }
    fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        let (index, _, err) = self.insert_chain_moved(chain);
        (index, err)
    }
    fn insert_chain_moved(&self, chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        let mut s = self.state.lock();
        let mut moved = false;
        for (i, dm) in chain.iter().enumerate() {
            if s.heights.contains_key(&dm.momentum.hash) {
                continue;
            }
            if s.chain.last().expect("genesis").momentum.hash != dm.momentum.previous_hash {
                return (
                    i,
                    moved,
                    Some(Error::batch_inconclusive(Error::msg("does not extend"))),
                );
            }
            let at = s.chain.len();
            s.heights.insert(dm.momentum.hash, at);
            s.chain.push(Arc::clone(dm));
            moved = true;
        }
        (0, moved, None)
    }
}

/// `n` empty momentums from height 1, each the child of the one before.
pub(crate) fn linked_chain(n: u64) -> Vec<Arc<DetailedMomentum>> {
    let mut chain: Vec<Arc<DetailedMomentum>> = Vec::with_capacity(n as usize);
    for height in 1..=n {
        let mut m = Momentum {
            height,
            previous_hash: chain.last().map_or(Hash::ZERO, |p| p.momentum.hash),
            timestamp_unix: 1_700_000_000 + height,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        chain.push(Arc::new(DetailedMomentum::new(m, Vec::new())));
    }
    chain
}

fn hashes_of(chain: &[Arc<DetailedMomentum>]) -> Vec<Hash> {
    chain.iter().map(|dm| dm.momentum.hash).collect()
}

fn new_manager(bridge: &Arc<MemChain>, clock: &Arc<SteppedClock>) -> Arc<ProtocolManager> {
    ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    )
}

/// The remote end of a connection to the manager under test.
pub(crate) struct RemotePeer {
    pub(crate) peer: Arc<Peer>,
    app: Arc<MsgPipeRw>,
    asked: mpsc::UnboundedReceiver<Vec<Hash>>,
    remote: Arc<Mutex<Remote>>,
}

/// What a [`RemotePeer`] knows.
struct Remote {
    /// The chain it answers from, if it answers.
    serves: Option<Vec<Arc<DetailedMomentum>>>,
    /// The first height of every hash request.
    hash_requests: Vec<u64>,
}

impl RemotePeer {
    /// Admits a peer and runs its read loop. With `serves`, it answers hash and
    /// block requests from that chain; without, it stays silent. Either way every
    /// block request is reported through [`RemotePeer::expect_asked`].
    pub(crate) fn connect(
        pm: &Arc<ProtocolManager>,
        id: u8,
        td: u64,
        serves: Option<Vec<Arc<DetailedMomentum>>>,
    ) -> Self {
        let (app, net) = msg_pipe();
        let peer = Arc::new(Peer::new(
            u64::from(PROTOCOL_VERSIONS[0]),
            1,
            StubP2pPeer::new(id),
            net,
        ));
        peer.set_td(td);
        pm.admit(&peer).expect("admit");
        let (pm_r, peer_r) = (Arc::clone(pm), Arc::clone(&peer));
        tokio::spawn(async move { while pm_r.handle_msg(&peer_r).await.is_ok() {} });

        let (asked_tx, asked) = mpsc::unbounded_channel();
        let app_r = Arc::clone(&app);
        let remote = Remote {
            serves,
            hash_requests: Vec::new(),
        };
        let remote = Arc::new(Mutex::with_rank(remote, lock_rank::L7));
        let remote_r = Arc::clone(&remote);
        tokio::spawn(async move {
            while let Ok(mut msg) = app_r.read_msg().await {
                let raw = msg.read_all();
                let chain = remote_r.lock().serves.clone();
                match msg.code {
                    GET_BLOCK_HASHES_FROM_NUMBER_MSG => {
                        let q = GetBlockHashesFromNumberData::rlp_decode(&raw).unwrap();
                        remote_r.lock().hash_requests.push(q.number);
                        let Some(chain) = chain else { continue };
                        let mut hashes: Vec<Hash> = chain
                            .iter()
                            .filter(|dm| {
                                (q.number..q.number + q.amount).contains(&dm.momentum.height)
                            })
                            .map(|dm| dm.momentum.hash)
                            .collect();
                        hashes.reverse(); // newest first, as on the wire
                        let reply = Msg::from_bytes(BLOCK_HASHES_MSG, encode_hash_list(&hashes));
                        let _ = app_r.write_msg(reply).await;
                    }
                    GET_BLOCKS_MSG => {
                        let wanted = decode_hash_list(&raw, usize::MAX).unwrap();
                        let _ = asked_tx.send(wanted.clone());
                        let Some(chain) = chain else { continue };
                        let blocks: Vec<Arc<DetailedMomentum>> = chain
                            .iter()
                            .filter(|dm| wanted.contains(&dm.momentum.hash))
                            .cloned()
                            .collect();
                        send_blocks(&app_r, &blocks).await;
                    }
                    _ => {}
                }
            }
        });
        Self {
            peer,
            app,
            asked,
            remote,
        }
    }

    /// From now on it holds `more` as well.
    pub(crate) fn hold(&self, more: &[Arc<DetailedMomentum>]) {
        let mut remote = self.remote.lock();
        remote
            .serves
            .get_or_insert_default()
            .extend_from_slice(more);
    }

    pub(crate) fn hash_requests(&self) -> Vec<u64> {
        self.remote.lock().hash_requests.clone()
    }

    pub(crate) async fn announce(&self, hashes: &[Hash]) {
        let msg = Msg::from_bytes(NEW_BLOCK_HASHES_MSG, encode_hash_list(hashes));
        self.app.write_msg(msg).await.expect("announce");
    }

    pub(crate) async fn gossip(&self, dm: &DetailedMomentum) {
        let raw = encode_detailed_momentum(dm).expect("encode");
        self.app
            .write_msg(Msg::from_bytes(NEW_BLOCK_MSG, raw))
            .await
            .expect("gossip");
    }

    /// Waits until the manager asked this peer for all of `want`, in however many
    /// requests.
    async fn expect_asked(&mut self, want: &[Hash], within: Duration, what: &str) {
        let mut missing: Vec<Hash> = want.to_vec();
        let deadline = Instant::now() + within;
        while !missing.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = timeout(left, self.asked.recv())
                .await
                .unwrap_or_else(|_| panic!("{what}: {} hashes never requested", missing.len()))
                .expect("connection closed");
            missing.retain(|h| !got.contains(h));
        }
    }
}

async fn send_blocks(app: &Arc<MsgPipeRw>, blocks: &[Arc<DetailedMomentum>]) {
    let blocks: Vec<DetailedMomentum> = blocks.iter().map(|dm| (**dm).clone()).collect();
    let raw = encode_detailed_momentums(&blocks).expect("encode");
    assert_eq!(
        decode_detailed_momentums(&raw).expect("decode").len(),
        blocks.len()
    );
    let _ = app.write_msg(Msg::from_bytes(BLOCKS_MSG, raw)).await;
}

/// go-zenon-v1 #118: an announcement costs at most one store lookup per free
/// unit of the peer's allowance, however many hashes it carries.
#[tokio::test]
async fn announcement_store_lookups_are_bounded() {
    let bridge = MemChain::new(&linked_chain(1));
    let pm = new_manager(&bridge, &SteppedClock::new());
    pm.fetcher.start();
    let mut peer = RemotePeer::connect(&pm, 1, 0, None);

    let hashes: Vec<Hash> = (0..2000u32).map(|i| Hash::new(&i.to_be_bytes())).collect();
    peer.announce(&hashes).await;
    peer.expect_asked(&hashes[..256], Duration::from_secs(5), "announced hashes")
        .await;
    let lookups = bridge.lookups();
    assert!(
        lookups <= 256,
        "one announcement of {} hashes cost {lookups} store lookups",
        hashes.len()
    );
    pm.stop().await;
}

/// `TestProtocolManagerRetriesAnnouncedHashFromAlternatePeer`: the first
/// announcer never answers, so the hash is asked from the second one.
#[tokio::test]
async fn silent_announcer_is_replaced_by_the_next_one() {
    let chain = linked_chain(2);
    let bridge = MemChain::new(&chain[..1]);
    let clock = SteppedClock::new();
    let pm = new_manager(&bridge, &clock);
    pm.fetcher.start();
    let mut silent = RemotePeer::connect(&pm, 1, 0, None);
    let mut honest = RemotePeer::connect(&pm, 2, 0, Some(chain.clone()));
    let tip = [chain[1].momentum.hash];

    silent.announce(&tip).await;
    silent
        .expect_asked(&tip, Duration::from_secs(5), "first announcer")
        .await;
    honest.announce(&tip).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        honest.asked.try_recv().is_err(),
        "second announcer asked while the first may still answer"
    );

    clock.advance(Duration::from_secs(5));
    honest
        .expect_asked(&tip, Duration::from_secs(8), "second announcer")
        .await;
    bridge
        .wait_height(
            2,
            Duration::from_secs(5),
            "momentum of the second announcer",
        )
        .await;
    pm.stop().await;
}

/// The first announcer disconnects: the next one is asked at once.
#[tokio::test]
async fn disconnected_announcer_is_replaced_at_once() {
    let chain = linked_chain(2);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(&bridge, &SteppedClock::new());
    pm.fetcher.start();
    let mut first = RemotePeer::connect(&pm, 1, 0, None);
    let second = RemotePeer::connect(&pm, 2, 0, Some(chain.clone()));
    let tip = [chain[1].momentum.hash];

    first.announce(&tip).await;
    first
        .expect_asked(&tip, Duration::from_secs(5), "first announcer")
        .await;
    second.announce(&tip).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    pm.remove_peer(&first.peer.id);
    bridge
        .wait_height(
            2,
            Duration::from_secs(3),
            "momentum of the second announcer",
        )
        .await;
    pm.stop().await;
}

/// `TestProtocolManagerRetriesMultiBlockReplyFromAlternate`: a reply carrying
/// several consecutive announced momentums is imported whole while the node
/// syncs.
#[tokio::test]
async fn reply_with_consecutive_momentums_is_imported_whole() {
    let chain = linked_chain(6);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(&bridge, &SteppedClock::new());
    // A peer far ahead keeps the node in the syncing state.
    let _ahead = RemotePeer::connect(&pm, 9, 1_000, None);
    pm.fetcher.start();
    let mut peer = RemotePeer::connect(&pm, 1, 0, Some(chain.clone()));
    let mut wanted = hashes_of(&chain[1..]);
    wanted.reverse();

    peer.announce(&wanted).await;
    peer.expect_asked(&wanted, Duration::from_secs(5), "announced run")
        .await;
    bridge
        .wait_height(6, Duration::from_secs(5), "announced run")
        .await;
    pm.stop().await;
}

/// `TestProtocolManagerAnnouncedHashesDoNotStarveSync`: a peer that announces the
/// momentums the node is about to sync, and never serves them, does not take the
/// sync origin's replies away from the session.
///
/// The fetcher waits out the attacker (5 s) for what the session does not take, hence the
/// paused clock.
#[tokio::test(start_paused = true)]
async fn announced_hashes_do_not_starve_sync() {
    let chain = linked_chain(120);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(&bridge, &SteppedClock::new());
    pm.fetcher.start();
    let mut attacker = RemotePeer::connect(&pm, 1, 0, None);
    let upcoming = hashes_of(&chain[1..]);
    attacker.announce(&upcoming).await;
    attacker
        .expect_asked(&upcoming, Duration::from_secs(5), "announced hashes")
        .await;

    pm.start();
    let origin = RemotePeer::connect(&pm, 2, 120, Some(chain.clone()));
    bridge
        .wait_height(120, Duration::from_secs(12), "sync from the honest origin")
        .await;
    assert!(
        pm.peers.peer(&origin.peer.id).is_some(),
        "the honest origin was dropped"
    );
    pm.stop().await;
}

/// `TestProtocolManagerSyncsFromOriginThatAlsoAnnounces`: the fetcher and the session ask one peer
/// for the same momentums. Whichever request a reply answers, the sync ends and the peer stays.
#[tokio::test(start_paused = true)]
async fn syncs_from_an_origin_that_also_announces() {
    const N: usize = 300;
    let chain = linked_chain(N as u64);
    for announced in [1..200, 150..N, N - 1..N] {
        let bridge = MemChain::new(&chain[..1]);
        let pm = ProtocolManager::new(1, 1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
        pm.start();
        let origin = RemotePeer::connect(&pm, 1, N as u64, Some(chain.clone()));
        origin.announce(&hashes_of(&chain[announced.clone()])).await;
        let what = format!("sync while {announced:?} is announced");
        bridge
            .wait_height(N as u64, Duration::from_secs(12), &what)
            .await;
        // Every request of the fetcher has timed out by then.
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(pm.peers.peer(&origin.peer.id).is_some(), "{what}: dropped");
        assert!(!pm.quarantined(&origin.peer.id), "{what}: quarantined");
        pm.stop().await;
    }
}

/// An announcement does not move the head of the announcer: a hash alone says nothing about its
/// height. A gossiped momentum moves it to the parent, which is all the peer has to hold.
#[tokio::test]
async fn announcement_does_not_move_the_advertised_head() {
    let chain = linked_chain(3);
    let bridge = MemChain::new(&chain[..1]);
    let pm = new_manager(&bridge, &SteppedClock::new());
    pm.fetcher.start();
    let mut peer = RemotePeer::connect(&pm, 1, 0, None);

    peer.gossip(&chain[2]).await;
    peer.announce(&[chain[1].momentum.hash]).await;
    peer.expect_asked(
        &[chain[1].momentum.hash],
        Duration::from_secs(5),
        "announced hash",
    )
    .await;
    assert_eq!(
        (peer.peer.head(), peer.peer.td()),
        (chain[1].momentum.hash, 2)
    );

    // Nor does a gossiped momentum below it.
    peer.gossip(&chain[1]).await;
    bridge
        .wait_height(2, Duration::from_secs(5), "gossiped child")
        .await;
    assert_eq!(
        (peer.peer.head(), peer.peer.td()),
        (chain[1].momentum.hash, 2)
    );
    pm.stop().await;
}
