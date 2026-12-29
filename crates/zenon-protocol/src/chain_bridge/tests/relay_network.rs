//! A node among peers that pass momentums on. go-zenon forwards a momentum before it imports it,
//! so whoever does is usually honest and need not hold it. Port of the network part of go-zenon-v1
//! `internal/protocol/gossip_relay_test.go`.

use super::relayed_momentum::{child, node, sign};
use super::*;
use crate::downloader::{MAX_RELAY_MISSES, RELAY_PENDING_BACKOFF};
use crate::interfaces::{SyncInfo, SyncState};
use crate::tests::announce_test::RemotePeer;

type Detailed = Arc<DetailedMomentum>;

/// The peers a node of go-zenon-v1 needs to produce (`DefaultMinPeers`).
const MIN_PEERS: usize = 8;

/// A node on a real chain and in the time of the runtime. Only the clock that timestamps are
/// compared with is the test's own.
struct Net {
    f: BridgeFixture,
    pm: Arc<ProtocolManager>,
}

/// `n` momentums on top of `parent`, `step` seconds apart.
fn extend(parent: &Momentum, n: usize, step: u64) -> Vec<Detailed> {
    let mut chain: Vec<Detailed> = Vec::with_capacity(n);
    for _ in 0..n {
        let next = child(chain.last().map_or(parent, |d| &d.momentum), step, &USER1);
        chain.push(next);
    }
    chain
}

impl Net {
    /// A running node whose chain is genesis and the first `held` of `total` momentums. Returns
    /// them all.
    fn new(min_peers: usize, held: usize, total: usize) -> (Self, Vec<Detailed>) {
        let f = node();
        let chain = extend(&f.momentum_at(1), total, 10);
        if held > 0 {
            let (_, err) = f.bridge.insert_chain(&chain[..held]);
            assert!(err.is_none(), "{err:?}");
        }
        let pm = ProtocolManager::new(min_peers, 1, Arc::new(f.bridge.clone()));
        pm.start();
        (Self { f, pm }, chain)
    }

    /// Connects a peer that holds `held` and says so.
    fn connect(&self, id: u8, held: &[Detailed]) -> RemotePeer {
        let height = held.last().map_or(1, |d| d.momentum.height);
        RemotePeer::connect(&self.pm, id, height, Some(held.to_vec()))
    }

    fn head(&self) -> HashHeight {
        self.f.bridge.current_block().unwrap().identifier()
    }

    fn at(&self, detailed: &DetailedMomentum) -> bool {
        self.head() == detailed.momentum.identifier()
    }

    #[track_caller]
    fn expect_ready(&self) {
        let info: SyncInfo = self.pm.downloader.sync_info();
        assert!(self.pm.downloader.ready_to_produce(), "{info:?}");
    }

    #[track_caller]
    fn expect_kept(&self, relays: &[&RemotePeer]) {
        for relay in relays {
            let id = &relay.peer.id;
            assert!(self.pm.peers.peer(id).is_some(), "{id} was dropped");
            assert!(!self.pm.quarantined(id), "{id} is quarantined");
        }
    }
}

/// Waits until `done`. Time does not pass while something is imported.
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..4_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what} did not happen");
}

/// The same while an import is held up, so time has to be moved.
async fn wait_passing(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..4_000 {
        if done() {
            return;
        }
        thread::sleep(StdDuration::from_millis(1));
        tokio::time::advance(Duration::from_millis(5)).await;
    }
    panic!("{what} did not happen");
}

/// Long enough for several requests to a relay, if there is a reason for them.
async fn settle() {
    tokio::time::sleep(4 * RELAY_PENDING_BACKOFF).await;
}

/// A momentum on top of a parent that must not be imported. The number tells variants apart.
type Invalid = fn(&Net, &Momentum, u64) -> DetailedMomentum;

fn altered(parent: &Momentum, step: u64, alter: impl FnOnce(&mut Momentum)) -> DetailedMomentum {
    let mut detailed = (*child(parent, step, &USER1)).clone();
    alter(&mut detailed.momentum);
    detailed
}

fn bad_signature(_: &Net, parent: &Momentum, n: u64) -> DetailedMomentum {
    altered(parent, 10 + n, |m| m.signature[0] ^= 1)
}

fn of_another_producer(_: &Net, parent: &Momentum, n: u64) -> DetailedMomentum {
    (*child(parent, 10 + n, &USER2)).clone()
}

fn early(net: &Net, parent: &Momentum, n: u64) -> DetailedMomentum {
    let ahead = net.f.clock.now_unix() as u64 + 20 + n;
    (*child(parent, ahead - parent.timestamp_unix, &USER1)).clone()
}

const INVALID: [(&str, Invalid); 7] = [
    ("signature", bad_signature),
    ("producer", of_another_producer),
    ("timestamp in the future", early),
    ("changes hash", |_, parent, n| {
        altered(parent, 10 + n, |m| {
            m.changes_hash = Hash::new(b"other");
            sign(m, &USER1);
        })
    }),
    ("hash", |_, parent, n| {
        altered(parent, 10 + n, |m| m.hash = Hash::new(&n.to_be_bytes()))
    }),
    ("body", |_, parent, n| {
        let mut detailed = (*child(parent, 10 + n, &USER1)).clone();
        let block = AccountBlock {
            version: 1,
            height: 1,
            ..AccountBlock::default()
        };
        detailed.account_blocks = vec![block];
        detailed
    }),
    ("older parent", |_, parent, n| {
        altered(parent, 10 + n, |m| {
            m.previous_hash = parent.previous_hash;
            sign(m, &USER1);
        })
    }),
];

/// `TestRelayedInvalidMomentumCostsNoRelayItsConnection`.
#[tokio::test(start_paused = true)]
async fn a_relayed_invalid_momentum_costs_no_relay_its_connection() {
    for (name, make) in INVALID {
        let (net, chain) = Net::new(MIN_PEERS, 2, 2);
        let tip = &chain[1].momentum;
        let relays: Vec<RemotePeer> = (1..=MIN_PEERS as u8 + 2)
            .map(|id| net.connect(id, &chain))
            .collect();
        net.expect_ready();

        // One after another, then all at once with another variant.
        let bad = make(&net, tip, 0);
        for relay in &relays {
            relay.gossip(&bad).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
            net.expect_ready();
        }
        let other = make(&net, tip, 1);
        for relay in &relays {
            relay.gossip(&other).await;
        }
        // Relays may be asked whether they hold a valid momentum at that height. None does, which
        // is no fault either, and until one delivers something the node stays ready. There is no
        // need to ask when the momentum is only early.
        if name != "timestamp in the future" {
            wait_for("every relay to be asked", || {
                net.expect_ready();
                relays.iter().all(|r| !r.hash_requests().is_empty())
            })
            .await;
        }
        settle().await;

        assert!(net.at(&chain[1]), "{name}: the head moved");
        net.expect_kept(&relays.iter().collect::<Vec<_>>());
        net.expect_ready();
        for relay in &relays {
            let asked = relay.hash_requests();
            assert!(
                asked.len() <= 2 * MAX_RELAY_MISSES,
                "{name}: asked for {asked:?}"
            );
        }

        // The relays stay useful: the valid child still imports from one.
        let good = child(tip, 10, &USER1);
        relays[0].gossip(&good).await;
        wait_for("the valid child to import", || net.at(&good)).await;
        net.pm.stop().await;
    }
}

/// A peer that announces a momentum and serves an invalid one on request answers for its own chain
/// (`TestInvalidMomentumServedOnRequestIsStillPenalized`).
#[tokio::test(start_paused = true)]
async fn an_invalid_momentum_served_on_request_is_penalized() {
    let (net, _) = Net::new(0, 0, 0);
    let genesis = net.f.momentum_at(1);
    let bad = bad_signature(&net, &genesis, 0);
    let server = net.connect(1, &[]);
    let hash = bad.momentum.hash;
    server.hold(&[Arc::new(bad)]);
    server.announce(&[hash]).await;
    let id = &server.peer.id;
    wait_for("the server to be dropped", || {
        net.pm.peers.peer(id).is_none()
    })
    .await;
    assert!(net.pm.quarantined(id));
    // For what the fetcher asked it for, and not only once the downloader asked it as well.
    assert!(server.hash_requests().is_empty());
    assert_eq!(net.head(), genesis.identifier());
    net.pm.stop().await;
}

/// Who made a momentum that was only passed on is looked at before what is in it.
#[tokio::test(start_paused = true)]
async fn only_a_relayed_momentum_has_its_producer_checked_first() {
    let (net, chain) = Net::new(0, 1, 1);
    let worthless = Arc::new(altered(&chain[0].momentum, 10, |m| {
        m.changes_hash = Hash::new(b"other");
        sign(m, &USER2);
    }));
    for (requested, want) in [
        (false, VerifierError::MProducerInvalid),
        (true, VerifierError::MChangesHashInvalid),
    ] {
        let err = net.pm.import_gossiped(&worthless, requested).unwrap_err();
        let got = err.verifier_error().map(ToString::to_string);
        assert_eq!(got, Some(want.to_string()), "requested: {requested}");
    }
    net.pm.stop().await;
}

/// A peer that claims a head in its status answers for it
/// (`TestEmptyAnswerBelowKnownHeadIsStillPenalized`).
#[tokio::test(start_paused = true)]
async fn a_peer_without_the_head_it_claims_is_dropped() {
    let (net, _) = Net::new(0, 0, 0);
    let liar = RemotePeer::connect(&net.pm, 1, 4, Some(Vec::new()));
    wait_for("the liar to be dropped", || {
        net.pm.peers.peer(&liar.peer.id).is_none()
    })
    .await;
    net.pm.stop().await;
}

/// A node that missed a momentum ends at the tip, not one below it, although a relay is only known
/// to hold the parent of what it passes on (`TestCatchUpReachesTheRelayedMomentum`).
#[tokio::test(start_paused = true)]
async fn catching_up_reaches_the_relayed_momentum() {
    let (net, chain) = Net::new(0, 2, 8);
    let relay = net.connect(1, &chain[..2]);
    relay.hold(&chain[2..5]);
    relay.gossip(&chain[4]).await; // the node misses the two before
    wait_for("the catch-up", || net.at(&chain[4])).await;

    // The relay holds the parents, but not the last momentum it passes on.
    relay.hold(&chain[5..7]);
    relay.gossip(&chain[7]).await;
    wait_for("the catch-up to what the relay holds", || {
        net.at(&chain[6]) && net.pm.downloader.sync_info().state == SyncState::SyncDone
    })
    .await;
    settle().await;
    net.expect_kept(&[&relay]);
    assert!(net.at(&chain[6]));
    net.pm.stop().await;
}

/// A relay may deliver a valid child of the head that the fetcher does not import. It will not send
/// it again, so the node asks for it (`TestRelayedMomentumNotImportedIsAskedFor`).
#[tokio::test(start_paused = true)]
async fn a_relayed_momentum_that_was_refused_is_asked_for() {
    let (net, chain) = Net::new(0, 2, 3);
    let relay = net.connect(1, &chain[..2]);
    let tip = &chain[1].momentum;
    let (reached, busy) = mpsc::channel();
    let (opens, open) = mpsc::channel();
    *net.f.consensus.gate.lock().unwrap() = Some(Gate { reached, open });

    relay.gossip(&of_another_producer(&net, tip, 0)).await;
    wait_passing("the first import", || busy.try_recv().is_ok()).await;
    // The fetcher is busy with that one until the end.
    relay.gossip(&of_another_producer(&net, tip, 1)).await;
    relay.hold(&chain[2..]);
    relay.gossip(&chain[2]).await; // refused: one child per peer is queued already
    wait_passing("the valid child to import", || net.at(&chain[2])).await;
    net.expect_kept(&[&relay]);
    opens.send(()).unwrap();
    net.pm.stop().await;
}

/// The same when what the relay passed on was an altered copy.
#[tokio::test(start_paused = true)]
async fn the_original_of_an_altered_copy_is_asked_for() {
    let alterations: [fn(&mut Momentum); 2] =
        [|m| m.signature[0] ^= 1, |m| m.timestamp_unix += 600];
    for alter in alterations {
        let (net, chain) = Net::new(0, 2, 3);
        let relay = net.connect(1, &chain[..2]);
        let mut copy = (*chain[2]).clone();
        alter(&mut copy.momentum);
        relay.gossip(&copy).await;
        wait_for("the relay to be asked", || {
            !relay.hash_requests().is_empty()
        })
        .await;
        assert!(net.at(&chain[1]), "imported the copy");
        relay.hold(&chain[2..]);
        wait_for("the original to import", || net.at(&chain[2])).await;
        net.expect_kept(&[&relay]);
        net.pm.stop().await;
    }
}

/// A node on a losing fork, and the chain it should be on: one momentum higher, and known to be
/// held by the peer up to the height of the node.
fn on_a_losing_fork() -> (Net, RemotePeer, Vec<Detailed>, Vec<Detailed>) {
    let (net, local) = Net::new(0, 3, 3);
    let mut winner = local[..2].to_vec();
    winner.extend(extend(&local[1].momentum, 2, 11));
    let relay = net.connect(1, &winner[..3]);
    (net, relay, local, winner)
}

/// On a losing fork, a relayed momentum one above the local head is reason to sync at once, and to
/// give up quietly when the relay does not hold it (`TestRelayedMomentumOnAnotherForkIsSynced`).
#[tokio::test(start_paused = true)]
async fn a_relayed_momentum_on_another_fork_is_synced() {
    let (net, relay, _, winner) = on_a_losing_fork();
    relay.hold(&winner[3..]);
    relay.gossip(&winner[3]).await;
    wait_for("the reorg", || net.at(&winner[3])).await;
    net.expect_kept(&[&relay]);
    net.pm.stop().await;

    // The relay comes to hold it later.
    let (net, relay, _, winner) = on_a_losing_fork();
    relay.gossip(&winner[3]).await;
    wait_for("the relay to be asked", || {
        !relay.hash_requests().is_empty()
    })
    .await;
    relay.hold(&winner[3..]);
    wait_for("the reorg", || net.at(&winner[3])).await;
    net.expect_kept(&[&relay]);
    net.pm.stop().await;

    // The relay never holds it.
    let (net, relay, local, winner) = on_a_losing_fork();
    relay.gossip(&winner[3]).await;
    wait_for("the relay to be asked", || {
        !relay.hash_requests().is_empty()
    })
    .await;
    tokio::time::sleep(RELAY_PENDING_BACKOFF * 9 / 10).await;
    assert_eq!(relay.hash_requests().len(), 1, "asked again too soon");
    // It stays available for what it is known to hold.
    assert!(!net.pm.downloader.unproductive(&relay.peer.id));
    wait_for("the relay to be asked again", || {
        relay.hash_requests().len() > 1
    })
    .await;
    settle().await;
    assert_eq!(relay.hash_requests().len(), MAX_RELAY_MISSES);
    net.expect_kept(&[&relay]);
    assert!(net.at(&local[2]), "the head moved");
    assert_eq!(net.pm.downloader.sync_info().state, SyncState::SyncDone);
    net.pm.stop().await;
}

/// An early momentum that arrives before the fetcher gets to the relayed one does not hide that the
/// relayed one was not imported.
#[tokio::test(start_paused = true)]
async fn an_early_momentum_does_not_hide_one_on_another_fork() {
    let (net, relay, local, winner) = on_a_losing_fork();
    relay.hold(&winner[3..]);
    let tip = &local[2].momentum;
    let (reached, busy) = mpsc::channel();
    let (opens, open) = mpsc::channel();
    *net.f.consensus.gate.lock().unwrap() = Some(Gate { reached, open });

    let other = net.connect(2, &local);
    other.gossip(&of_another_producer(&net, tip, 0)).await;
    wait_passing("the first import", || busy.try_recv().is_ok()).await;
    // The fetcher is busy with that one.
    relay.gossip(&winner[3]).await;
    relay.gossip(&early(&net, tip, 0)).await;
    wait_passing("both to be queued", || net.pm.fetcher.queued_len() == 2).await;
    opens.send(()).unwrap();
    wait_for("the reorg", || net.at(&winner[3])).await;
    net.expect_kept(&[&relay, &other]);
    net.pm.stop().await;
}

/// No peer pays for a momentum ahead of the local clock, whether it relayed or served it
/// (`TestFutureTimestampPenalizesNobody`).
#[tokio::test(start_paused = true)]
async fn a_momentum_ahead_of_the_clock_penalizes_nobody() {
    let (net, _) = Net::new(0, 0, 0);
    let genesis = net.f.momentum_at(1);
    let now = net.f.clock.now_unix();
    let ahead = child(&genesis, now as u64 + 60 - genesis.timestamp_unix, &USER1);

    let relay = net.connect(1, &[]);
    relay.gossip(&ahead).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(relay.hash_requests().is_empty(), "asked for an early one");

    // This one says that it holds the momentum, so it is synced with.
    let origin = net.connect(2, std::slice::from_ref(&ahead));
    wait_for("the origin to be passed over", || {
        net.pm.downloader.unproductive(&origin.peer.id)
    })
    .await;
    net.expect_kept(&[&relay, &origin]);
    let asked = origin.hash_requests().len();
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(origin.hash_requests().len(), asked, "asked again too soon");

    net.f.clock.set_unix(now + 60);
    wait_for("the momentum to import", || net.at(&ahead)).await;
    net.expect_kept(&[&relay, &origin]);
    net.pm.stop().await;
}
