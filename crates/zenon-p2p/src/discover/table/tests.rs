//! Discovery protocol tests on a scripted network. Test names in the comments are those of
//! go-zenon-v1 `internal/p2p/legacy`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::{Ipv6Addr, UdpSocket as StdUdpSocket};
use std::slice;

use tokio::net::UdpSocket;
use zenon_common::go_net::opens_socket;

use super::super::clock::TestClock;
use super::super::database::{MAX_FIND_FAILS, MAX_NODES_PER_IP};
use super::super::testing::{
    addr, ip, ip_wire, non_canonical_ids, off_curve_id, pong, public_records, random_id, record,
    sign, FakeConn, Peer, Sent, PATIENCE,
};
use super::super::throttle::{FINDNODE_BURST, FINDNODE_COOLDOWN};
use super::super::udp::{encode_packet, listen_on, listen_udp, UdpSockets};
use super::*;
use crate::config::generate_key;
use crate::message::{BoxFuture, RlpEncode};

mod buckets;
mod lookup;

const LOCAL: &str = "127.0.0.1:30303";

/// A table on a fake socket.
struct Lab {
    tab: Arc<Table>,
    conn: Arc<FakeConn>,
    clock: Arc<TestClock>,
}

impl Lab {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    async fn with(edit: impl FnOnce(&mut Config)) -> Self {
        let clock = TestClock::new();
        let conn = FakeConn::new(addr(LOCAL), Arc::clone(&clock));
        let socket = Arc::clone(&conn) as Arc<dyn UdpConn>;
        let mut cfg = Config::new(generate_key(), socket, None, "");
        cfg.clock = Arc::clone(&clock) as Arc<dyn Clock>;
        cfg.networks = AttachedNetworks::new(|| Ok(Vec::new()));
        edit(&mut cfg);
        let tab = Table::start(cfg).await.unwrap();
        Self { tab, conn, clock }
    }

    /// Handles a packet `peer` signed and sent from `from`, as the read loop does.
    async fn deliver_from<T: RlpEncode>(&self, from: SocketAddr, peer: &Peer, ptype: u8, req: &T) {
        self.tab.handle_packet(from, &sign(peer, ptype, req)).await;
    }

    async fn deliver<T: RlpEncode>(&self, peer: &Peer, ptype: u8, req: &T) {
        self.deliver_from(peer.addr, peer, ptype, req).await;
    }

    fn expiration(&self) -> u64 {
        expiration(self.clock.wall())
    }

    /// A PING from `peer` that signs TCP port `tcp`.
    fn ping(&self, peer: &Peer, tcp: u16) -> Ping {
        Ping {
            version: VERSION,
            from: make_endpoint(peer.addr, tcp),
            to: self.tab.endpoint.clone(),
            expiration: self.expiration(),
        }
    }

    async fn ping_from(&self, peer: &Peer, tcp: u16) {
        self.deliver(peer, PING_PACKET, &self.ping(peer, tcp)).await;
    }

    /// `peer` answers the PING with MAC `mac`, from `from`.
    async fn pong_from(&self, from: SocketAddr, peer: &Peer, mac: [u8; 32]) {
        let pong = pong(self.tab.self_node.udp_addr(), mac, &self.clock);
        self.deliver_from(from, peer, PONG_PACKET, &pong).await;
    }

    async fn findnode_from(&self, peer: &Peer) {
        let target = random_id();
        let expiration = self.expiration();
        let req = Findnode { target, expiration };
        self.deliver(peer, FINDNODE_PACKET, &req).await;
    }

    async fn neighbors_from(&self, from: SocketAddr, peer: &Peer, nodes: &[RpcNode]) {
        let nodes = nodes.to_vec();
        let expiration = self.expiration();
        let reply = Neighbors { nodes, expiration };
        self.deliver_from(from, peer, NEIGHBORS_PACKET, &reply)
            .await;
    }

    /// Records a bond with `n` as a completed PING and PONG does, without any packet.
    fn commit(&self, n: &Node) -> u64 {
        let now = self.clock.wall();
        self.tab.db.commit_bond(n, true, None, now).unwrap().1
    }

    /// Bonds with `peer`, which answers from now on, and forgets the packets that took.
    async fn bond(&self, peer: &Peer, tcp: u16) {
        self.conn.answer(peer);
        let bonded = self.tab.bond(&peer.node(tcp)).await.unwrap();
        assert_eq!((bonded.0, bonded.2), (peer.node(tcp), true));
        self.conn.drain();
    }

    /// Waits until no probe is running.
    async fn idle(&self) {
        self.wait_for("probes to finish", || {
            self.tab.inbound_slots.available_permits() == MAX_INBOUND_BONDS
        })
        .await;
    }

    fn probes(&self) -> usize {
        MAX_INBOUND_BONDS - self.tab.inbound_slots.available_permits()
    }

    async fn wait_for(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn entry(&self, id: NodeId) -> Option<Node> {
        let buckets = self.tab.buckets.lock();
        let mut nodes = buckets.iter().flat_map(Bucket::nodes);
        nodes.find(|n| n.id == id).map(|n| (**n).clone())
    }

    fn bonded(&self, n: &Node) -> bool {
        self.tab
            .db
            .has_bond_with_endpoint(n.id, n.ip, n.udp, BOND_EXPIRATION)
    }

    /// Checks that `n` is its identity's bond, stored record and table entry, without a failure
    /// charged to it (Go `assertHonestEndpoint`).
    #[track_caller]
    fn assert_endpoint(&self, n: &Node, step: &str) {
        assert_eq!(self.tab.db.node(n.id).as_ref(), Some(n), "{step}: store");
        assert_eq!(self.entry(n.id).as_ref(), Some(n), "{step}: table");
        assert_eq!(self.tab.db.find_fails(n.id), 0, "{step}: failures");
        assert!(self.bonded(n), "{step}: bond");
    }

    async fn close(self) {
        tokio::time::timeout(PATIENCE, self.tab.close())
            .await
            .expect("close did not finish");
        assert_eq!(self.probes(), 0);
    }
}

/// Port of `TestDiscV4BondPongFromOtherSourcePortRejected`.
#[tokio::test]
async fn pong_counts_only_from_the_pinged_endpoint() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    let n = peer.node(40001);
    let stranger = Peer::new("8.8.8.8:30303");
    let ping = || {
        let (tab, n) = (Arc::clone(&lab.tab), n.clone());
        tokio::spawn(async move { tab.ping(&n, false).await })
    };

    let running = ping();
    let mac = lab.conn.sent().await.mac;
    for from in ["8.8.8.8:30304", "8.8.8.8:0", "8.8.4.4:30303"] {
        lab.pong_from(addr(from), &peer, mac).await;
    }
    lab.pong_from(peer.addr, &peer, [7; 32]).await;
    lab.pong_from(peer.addr, &stranger, mac).await;
    assert_eq!(lab.tab.udp.pending(peer.id(), PONG_PACKET), 1);
    assert_eq!(running.await.unwrap(), Err(DiscoverError::PongTimeout));
    assert_eq!(lab.tab.db.node(n.id), None);
    assert_eq!(lab.entry(n.id), None);
    assert_eq!(lab.tab.udp.pending(peer.id(), PONG_PACKET), 0);

    let running = ping();
    let mac = lab.conn.sent().await.mac;
    lab.pong_from(peer.addr, &peer, mac).await;
    running.await.unwrap().unwrap();
    lab.assert_endpoint(&n, "answered from the pinged port");

    // Without an IP to compare, the bond records where the PONG came from.
    let anywhere = Peer::new("0.0.0.0:30305");
    let (tab, n) = (Arc::clone(&lab.tab), anywhere.node(1));
    let running = tokio::spawn(async move { tab.ping(&n, false).await });
    let mac = lab.conn.sent().await.mac;
    lab.pong_from(addr("8.8.4.4:30306"), &anywhere, mac).await;
    lab.pong_from(addr("8.8.4.4:30305"), &anywhere, mac).await;
    running.await.unwrap().unwrap();
    lab.assert_endpoint(&anywhere.at("8.8.4.4:30305").node(1), "source IP");
    lab.close().await;
}

/// go-zenon-v1 names both ports of the pinged node, as `pingPong` builds the packet.
#[tokio::test]
async fn ping_names_both_ports_of_its_target() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.bond(&peer, 40001).await;
    let moved = peer.at("8.8.8.8:30304");
    lab.conn.answer(&moved);
    lab.tab.bond(&moved.node(40002)).await.unwrap();
    let Packet::Ping(ping) = lab.conn.sent().await.pkt else {
        panic!("not a PING");
    };
    assert_eq!(ping.version, 4);
    assert_eq!(ping.from, make_endpoint(addr(LOCAL), 30303));
    assert_eq!(ping.to, make_endpoint(moved.addr, 40002));
    assert_eq!(ping.expiration, lab.expiration());
    lab.close().await;
}

/// Port of `TestDiscV4RelayedPortSpoofDoesNotOverwriteBondedNode`: a neighbor relays a bonded
/// node under its real identity and IP but with other ports.
#[tokio::test]
async fn relayed_ports_never_redirect_a_bonded_node() {
    let lab = Lab::new().await;
    let honest = Peer::new("8.8.8.8:30303");
    let relay = Peer::new("8.8.4.4:30303");
    let real = honest.node(40001);
    lab.bond(&honest, 40001).await;
    lab.bond(&relay, 30303).await;
    let forged = |udp, tcp| Node::new(real.id, real.ip, udp, tcp);

    // The relayed port may be the node's new home, so it is probed; silence changes nothing.
    let query = find(&lab, &relay.node(30303));
    lab.conn.sent().await;
    let relayed = [node_to_rpc(&forged(666, 9))];
    lab.neighbors_from(relay.addr, &relay, &relayed).await;
    lab.neighbors_from(relay.addr, &relay, &[]).await;
    assert_eq!(query.await.unwrap().unwrap(), vec![real.clone()]);
    let probe = lab.conn.sent().await;
    assert_eq!(probe.to, forged(666, 9).udp_addr());
    assert!(matches!(probe.pkt, Packet::Ping(p) if p.to.tcp == 9));
    lab.idle().await;
    lab.assert_endpoint(&real, "relayed ports");

    // Asking a forged UDP port needs its own PONG, so the failures never reach the real one.
    let mut runs = tokio::task::JoinSet::new();
    for i in 0..MAX_FIND_FAILS as u16 {
        let (tab, n) = (Arc::clone(&lab.tab), forged(666, 9 + i));
        runs.spawn(async move { tab.find_node(&n, n.id).await });
    }
    while let Some(run) = runs.join_next().await {
        assert_eq!(run.unwrap(), Err(DiscoverError::PongTimeout));
    }
    assert!(lab.conn.types_to(forged(666, 9).udp_addr()) == [PING_PACKET; 6]);
    lab.assert_endpoint(&real, "forged UDP port");

    // A forged TCP port alone matches the bond, which stands in for it.
    let bonded = lab.tab.bond(&forged(real.udp, 9)).await.unwrap();
    assert_eq!((bonded.0, bonded.2), (real.clone(), false));
    lab.assert_endpoint(&real, "forged TCP port");
    lab.close().await;
}

/// Asks `n` for neighbors in the background.
fn find(lab: &Lab, n: &Node) -> JoinHandle<Result<Vec<Node>, DiscoverError>> {
    let (tab, n) = (Arc::clone(&lab.tab), n.clone());
    tokio::spawn(async move { tab.find_node(&n, NodeId([9; 64])).await })
}

/// Port of `TestDiscV4BondInboundPingFromChangedPortRequiresRevalidation`: a PING may be a replay
/// with a forged source.
#[tokio::test]
async fn ping_from_another_port_is_probed_first() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    let real = peer.node(40001);
    lab.bond(&peer, 40001).await;
    let elsewhere = peer.at("8.8.8.8:666");
    for tcp in [40001, 9] {
        lab.ping_from(&elsewhere, tcp).await;
        lab.assert_endpoint(&real, "before the probe is answered");
        lab.idle().await;
        lab.assert_endpoint(&real, "after an unanswered probe");
        let probe = lab.conn.drain().into_iter().find_map(|s| match s.pkt {
            Packet::Ping(p) => Some((s.to, p.to.tcp)),
            _ => None,
        });
        assert_eq!(probe, Some((elsewhere.addr, tcp)));
        lab.clock.advance(RESP_TIMEOUT);
    }

    // The effects of a PING precede the PONG.
    lab.conn.answer(&elsewhere);
    lab.ping_from(&elsewhere, 9).await;
    lab.idle().await;
    lab.assert_endpoint(&elsewhere.node(9), "answered probe");
    lab.close().await;
}

/// Port of `TestDiscV4BondedPeerMovingPortsRevalidatesAndUpdates` and of the signed-TCP part of
/// `TestDiscV4BondNeighborsAdvertisedPortMigratesBondedPeer`.
#[tokio::test]
async fn only_the_peer_itself_moves_its_tcp_port() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.conn.answer(&peer);
    lab.ping_from(&peer, 40001).await;
    lab.idle().await;
    lab.assert_endpoint(&peer.node(40001), "signed by the peer");

    // A record moves the UDP port once that port answers, but not the TCP port.
    let moved = peer.at("8.8.8.8:30304");
    lab.conn.answer(&moved);
    let bonded = lab.tab.bond(&moved.node(9)).await.unwrap();
    assert_eq!((bonded.0, bonded.2), (moved.node(40001), true));
    lab.assert_endpoint(&moved.node(40001), "moved by a record");

    // The peer's own PING from the bonded endpoint moves the TCP port, after a probe.
    lab.clock.advance(RESP_TIMEOUT);
    lab.ping_from(&moved, 40002).await;
    lab.idle().await;
    lab.assert_endpoint(&moved.node(40002), "moved by the peer");

    // A PING that changes nothing starts no probe and refreshes the entry.
    lab.clock.advance(RESP_TIMEOUT);
    lab.conn.drain();
    lab.ping_from(&moved, 40002).await;
    let sent: Vec<Sent> = lab.conn.drain();
    assert_eq!(sent.len(), 1);
    assert!(matches!(&sent[0].pkt, Packet::Pong(p) if p.to == make_endpoint(moved.addr, 40002)));
    lab.close().await;
}

/// A PING that signs no TCP port stands for the UDP port, but its PONG echoes the 0.
#[tokio::test]
async fn unsigned_tcp_port_falls_back_to_the_udp_port() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.conn.answer(&peer);
    lab.ping_from(&peer, 0).await;
    lab.idle().await;
    lab.assert_endpoint(&peer.node(30303), "unsigned TCP port");
    let sent = lab.conn.drain();
    let pong = sent.iter().find_map(|s| match &s.pkt {
        Packet::Pong(p) => Some(p),
        _ => None,
    });
    assert_eq!(pong.unwrap().to, make_endpoint(peer.addr, 0));
    lab.close().await;
}

/// Port of `TestDiscV4BondNeighborsAdvertisedPortMigratesBondedPeer`.
#[tokio::test]
async fn advertised_port_moves_a_bonded_peer_that_answers_there() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    let relay = Peer::new("8.8.4.4:30303");
    lab.conn.answer(&peer);
    lab.ping_from(&peer, 40001).await;
    lab.idle().await;
    lab.bond(&relay, 30303).await;
    lab.clock.advance(RESP_TIMEOUT);

    let moved = peer.at("8.8.8.8:30304");
    lab.conn.answer(&moved);
    let query = find(&lab, &relay.node(30303));
    lab.conn.sent().await;
    let relayed = [node_to_rpc(&moved.node(9))];
    lab.neighbors_from(relay.addr, &relay, &relayed).await;
    lab.neighbors_from(relay.addr, &relay, &[]).await;
    assert_eq!(query.await.unwrap().unwrap(), vec![peer.node(40001)]);
    lab.idle().await;
    lab.assert_endpoint(&moved.node(40001), "answered at the advertised port");
    lab.close().await;
}

/// Port of `TestDiscV4BondStaleFindNodeTimeoutCannotEvictMigratedPeer`.
#[tokio::test]
async fn stale_findnode_timeouts_do_not_charge_a_moved_peer() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.bond(&peer, 40001).await;
    let queries: Vec<_> = (0..MAX_FIND_FAILS)
        .map(|_| find(&lab, &peer.node(40001)))
        .collect();
    for _ in &queries {
        assert!(matches!(lab.conn.sent().await.pkt, Packet::Findnode(_)));
    }
    let moved = peer.at("8.8.8.8:30304");
    lab.bond(&moved, 40001).await;
    for query in queries {
        assert_eq!(query.await.unwrap(), Err(DiscoverError::Timeout));
    }
    lab.assert_endpoint(&moved.node(40001), "after the stale timeouts");

    // At the current endpoint each timeout counts, and the fifth drops the identity.
    let queries: Vec<_> = (1..MAX_FIND_FAILS)
        .map(|_| find(&lab, &moved.node(40001)))
        .collect();
    for query in queries {
        assert_eq!(query.await.unwrap(), Err(DiscoverError::Timeout));
    }
    assert_eq!(lab.tab.db.find_fails(moved.id()), MAX_FIND_FAILS - 1);
    let last = find(&lab, &moved.node(40001)).await.unwrap();
    assert_eq!(last, Err(DiscoverError::Timeout));
    assert_eq!(lab.tab.db.node(moved.id()), None);
    lab.close().await;
}

/// Port of `TestDiscV4BondStaleCachedRefreshCannotClobberMigration`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_refresh_cannot_undo_a_move() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    let moved = peer.at("8.8.8.8:30304");
    lab.bond(&peer, 40001).await;
    let (stale, generation) = lab.tab.db.bonded_node(peer.id(), BOND_EXPIRATION).unwrap();
    lab.bond(&moved, 40001).await;
    assert!(!lab.tab.refresh_bonded(&stale, generation));
    lab.assert_endpoint(&moved.node(40001), "after a stale refresh");
    // The slower one of two moves gets to the table last.
    lab.tab.settle_bond(&stale, generation);
    lab.assert_endpoint(&moved.node(40001), "after a stale move");

    let mut runs = tokio::task::JoinSet::new();
    for i in 0..8 {
        let ends = [peer.node(40001), moved.node(40001)];
        let tab = Arc::clone(&lab.tab);
        runs.spawn(async move {
            let mut moves = 0;
            for j in 0..25 {
                match tab.bond(&ends[(i + j) % 2]).await {
                    Ok((_, _, fresh)) => moves += usize::from(fresh),
                    // On a busy machine some answers come too late, which Go's test ignores as well.
                    Err(err) => assert_eq!(err, DiscoverError::PongTimeout),
                }
            }
            moves
        });
    }
    let moves: usize = runs.join_all().await.into_iter().sum();
    assert!(moves > 1, "{moves}");
    let (current, _) = lab.tab.db.bonded_node(peer.id(), BOND_EXPIRATION).unwrap();
    lab.assert_endpoint(&current, "after concurrent moves");
    lab.close().await;
}

/// Port of `TestDiscV4BondPortRevalidationConcurrent`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_forgeries_leave_the_bond_alone() {
    let lab = Arc::new(Lab::new().await);
    let peer = Peer::new("8.8.8.8:30303");
    let real = peer.node(40001);
    lab.conn.answer(&peer);
    lab.ping_from(&peer, 40001).await;
    lab.idle().await;
    let spoofed = peer.at("8.8.8.8:666");
    let mut runs = tokio::task::JoinSet::new();
    for i in 0..30 {
        let (lab, peer, spoofed, real) = (
            Arc::clone(&lab),
            peer.clone(),
            spoofed.clone(),
            real.clone(),
        );
        runs.spawn(async move {
            match i % 5 {
                0 => assert_eq!(lab.tab.bond(&peer.node(9)).await.unwrap().0, real),
                1 => assert!(lab.tab.bond(&spoofed.node(40001)).await.is_err()),
                2 => assert!(find(&lab, &spoofed.node(9)).await.unwrap().is_err()),
                3 => lab.ping_from(&spoofed, 9).await,
                _ => assert_eq!(lab.tab.bond(&real).await.unwrap().0, real),
            }
        });
    }
    while let Some(run) = runs.join_next().await {
        run.unwrap();
    }
    lab.idle().await;
    lab.assert_endpoint(&real, "after concurrent forgeries");
    Arc::into_inner(lab).unwrap().close().await;
}

/// Port of `TestDiscV4BondProbeStopsCleanlyOnShutdown`.
#[tokio::test]
async fn close_ends_a_running_probe() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.ping_from(&peer, 40001).await;
    assert_eq!(lab.probes(), 1);
    let started = Instant::now();
    lab.tab.close().await;
    assert_eq!(lab.probes(), 0);
    assert!(started.elapsed() < RESP_TIMEOUT, "waited for the timeout");
    assert_eq!(lab.entry(peer.id()), None);

    lab.clock.advance(RESP_TIMEOUT);
    assert!(!lab.tab.probe(peer.node(40001), true));
    assert_eq!(lab.probes(), 0);
    assert_eq!(
        lab.tab.ping(&peer.node(40001), false).await.map(|b| b.0),
        Err(DiscoverError::Send(
            io::Error::from(io::ErrorKind::BrokenPipe).to_string()
        ))
    );
}

/// Port of `TestDiscV4FindNodeFromReboundPortRevalidatesAndMigratesBond` and
/// `TestDiscV4FindNodeFromLegacyIPOnlyBondRevalidates`: the sender still holds its own bond with
/// us, so it asks without pinging first.
#[tokio::test]
async fn findnode_from_a_rebound_or_portless_bond_is_revalidated() {
    for (bonded_port, portless) in [(30303, false), (30303, true), (30304, true)] {
        let lab = Lab::new().await;
        let now = Peer::new("8.8.8.8:30304");
        let before = now.at(&format!("8.8.8.8:{bonded_port}"));
        let tcp = if portless {
            // A store written before the port was recorded.
            let at = before.addr;
            lab.tab.db.ip_bond(before.id(), at.ip(), at.port());
            bonded_port
        } else {
            lab.commit(&before.node(40001));
            40001
        };
        assert!(!lab.bonded(&now.node(tcp)));
        lab.conn.answer(&now);

        lab.findnode_from(&now).await;
        lab.idle().await;
        assert_eq!(lab.conn.types_to(now.addr), [PING_PACKET]);
        // FINDNODE names no TCP port, so the stored one is kept.
        lab.assert_endpoint(&now.node(tcp), "revalidated");

        lab.findnode_from(&now).await;
        assert_eq!(lab.conn.types_to(now.addr), [PING_PACKET, NEIGHBORS_PACKET]);
        assert_eq!(lab.probes(), 0);
        lab.close().await;
    }
}

/// Port of `TestDiscV4FindNodeWithoutBondOnSenderIPGetsNoProbeOrReply`.
#[tokio::test]
async fn unbonded_findnode_gets_neither_reply_nor_probe() {
    let lab = Lab::new().await;
    let home = "8.8.4.4:30303";
    let (bonded, portless, stale) = (Peer::new(home), Peer::new(home), Peer::new(home));
    let (stored, unknown) = (Peer::new(home), Peer::new(home));
    lab.commit(&stale.node(30303));
    lab.clock.advance(BOND_EXPIRATION + Duration::from_secs(60));
    lab.commit(&bonded.node(30303));
    let db = &lab.tab.db;
    db.ip_bond(portless.id(), portless.addr.ip(), 30303);
    assert_eq!(
        db.update_node_if_unbonded(&stored.node(30303), BOND_EXPIRATION),
        Ok(true)
    );

    for (peer, from) in [
        (&unknown, home),
        (&stored, home),
        (&stale, home),
        (&stale, "8.8.4.4:30404"),
        (&bonded, "9.9.9.9:30303"),
        (&bonded, "9.9.9.9:30404"),
        (&bonded, "[::ffff:9.9.9.9]:30303"),
        (&portless, "9.9.9.9:30303"),
        (&bonded, "8.8.4.4:0"),
    ] {
        lab.findnode_from(&peer.at(from)).await;
        assert_eq!(lab.probes(), 0, "{from}");
        assert!(lab.conn.drain().is_empty(), "{from}");
    }

    // A bond on the IP earns one PING while it may still be answered, and no NEIGHBORS.
    for from in ["8.8.4.4:30404", "8.8.4.4:30404", "[::ffff:8.8.4.4]:30505"] {
        lab.findnode_from(&bonded.at(from)).await;
        assert_eq!(lab.probes(), 1);
    }
    lab.findnode_from(&portless).await;
    lab.idle().await;
    let sent: HashSet<_> = lab.conn.drain().iter().map(|s| s.to).collect();
    assert_eq!(sent, HashSet::from([addr("8.8.4.4:30404"), addr(home)]));
    assert_eq!(lab.conn.count(PING_PACKET), 2);
    assert_eq!(lab.conn.count(NEIGHBORS_PACKET), 0);
    assert!(lab.bonded(&bonded.node(30303)));
    assert!(!lab.bonded(&portless.node(30303)));

    lab.findnode_from(&bonded).await;
    assert_eq!(lab.conn.count(NEIGHBORS_PACKET), 1);
    assert_eq!(lab.probes(), 0);
    lab.close().await;
}

/// Port of `TestDiscV4FindNodeRelayFilterRunsBeforeBondedEndpointHandling`: a public peer cannot
/// use a bonded identity to aim a PING at our LAN, nor to have us confirm where it lives.
#[tokio::test]
async fn relay_filter_runs_before_bonded_endpoint_handling() {
    let lab = Lab::new().await;
    let relay = Peer::new("8.8.4.4:30303");
    lab.commit(&relay.node(30303));
    let bond_at = |at: &str| {
        let n = Peer::new(at).node(30303);
        lab.commit(&n);
        n
    };
    let lan_port = bond_at("10.0.0.7:30303");
    let lan_moved = bond_at("10.0.0.8:30303");
    let at_lan = bond_at("9.9.9.10:30303");
    let at_loopback = bond_at("9.9.9.12:30303");
    let other_port = bond_at("9.9.9.11:30303");
    let named = |n: &Node, at: &str| {
        let at = addr(at);
        node_to_rpc(&Node::new(n.id, at.ip(), at.port(), at.port()))
    };
    let unbonded = record(vec![8, 20, 1, 1], 30303);

    let query = find(&lab, &relay.node(30303));
    lab.conn.sent().await;
    let relayed = [
        named(&lan_port, "10.0.0.7:22"),
        named(&at_lan, "192.168.1.1:30303"),
        named(&at_loopback, "127.0.0.1:30303"),
        named(&lan_moved, "8.8.8.8:30303"),
        named(&other_port, "9.9.9.11:30304"),
        unbonded.clone(),
    ];
    lab.neighbors_from(relay.addr, &relay, &relayed).await;
    lab.neighbors_from(relay.addr, &relay, &[]).await;
    let unbonded = Node::new(unbonded.id, ip("8.20.1.1"), 30303, 30303);
    assert_eq!(
        query.await.unwrap().unwrap(),
        vec![lan_moved.clone(), other_port.clone(), unbonded]
    );
    // We verified this endpoint ourselves, so the relay's reach does not matter.
    assert_eq!(lab.entry(lan_moved.id), Some(lan_moved.clone()));

    lab.idle().await;
    let sent: Vec<_> = lab.conn.drain().iter().map(|s| s.to).collect();
    assert_eq!(sent, [addr("9.9.9.11:30304")]);
    for n in [lan_port, lan_moved, at_lan, at_loopback, other_port] {
        assert!(lab.bonded(&n), "{n}");
    }
    lab.close().await;
}

/// Port of `TestDiscoveryV4PingFailsWhenBondIsNotRecorded`.
#[tokio::test]
async fn ping_fails_when_its_bond_is_not_recorded() {
    let seed = Peer::new("198.51.100.9:35995").node(35995);
    let lab = Lab::with(|cfg| {
        cfg.node_db_limits.max_nodes = 1;
        cfg.seeds = vec![seed.clone()];
    })
    .await;

    let peer = Peer::new("8.8.8.8:30303");
    lab.conn.answer(&peer);
    let bond = lab.tab.ping(&peer.node(30303), false).await;
    assert_eq!(bond, Err(DiscoverError::NodeDbFull));
    assert_eq!(lab.entry(peer.id()), None);
    assert_eq!(lab.tab.db.node(peer.id()), None);
    assert!(lab.tab.throttle.lock().ping_noted(peer.id()));
    assert_eq!(lab.tab.db.node(seed.id), Some(seed));
    lab.close().await;
}

/// Port of `TestDiscoveryV4PingTableInsertDoesNotRewriteBond`.
#[tokio::test]
async fn late_table_insert_does_not_evict_a_newer_bond() {
    let lab = Lab::with(|cfg| cfg.node_db_limits.max_nodes = 1).await;
    let (a, b) = (Peer::new("127.0.0.1:40001"), Peer::new("127.0.0.1:40002"));
    lab.conn.answer(&a);
    lab.conn.answer(&b);

    let (from, sent) = lab.tab.ping_pong(&a.node(40001)).await.unwrap();
    let bond = lab.tab.commit_bond(&a.node(40001), from, false, sent);
    let (stored, generation) = bond.unwrap();
    assert!(!lab.tab.throttle.lock().ping_noted(a.id()));
    lab.bond(&b, 40002).await;
    assert_eq!(lab.tab.db.node(a.id()), None);
    lab.tab.settle_bond(&stored, generation);

    lab.assert_endpoint(&b.node(40002), "newer bond");
    assert_eq!(lab.tab.db.node(a.id()), None);
    assert_eq!(lab.tab.db.len(), 1);
    assert_eq!(lab.entry(a.id()), Some(a.node(40001)));
    lab.close().await;

    // Nor does it put back an endpoint the peer has moved from.
    let lab = Lab::new().await;
    let generation = lab.commit(&a.node(40001));
    let moved = a.at("127.0.0.1:40003");
    lab.bond(&moved, 40001).await;
    lab.tab.settle_bond(&a.node(40001), generation);
    lab.assert_endpoint(&moved.node(40001), "moved meanwhile");
    lab.close().await;
}

/// A PING from the peer that arrives while ours is unanswered cannot start a probe, but its TCP
/// port must not be lost (Go `noteTCPClaim`).
#[tokio::test]
async fn tcp_port_signed_during_our_ping_is_applied() {
    for (signed, extra_pings) in [(40001, 0), (40002, 1)] {
        let lab = Lab::new().await;
        let peer = Peer::new("8.8.8.8:30303");
        let (tab, n) = (Arc::clone(&lab.tab), peer.node(40001));
        let ping = tokio::spawn(async move { tab.ping(&n, false).await });
        let mac = lab.conn.sent().await.mac;
        lab.ping_from(&peer, signed).await;
        assert_eq!(lab.probes(), 0);
        lab.conn.answer(&peer);
        lab.pong_from(peer.addr, &peer, mac).await;
        ping.await.unwrap().unwrap();
        lab.idle().await;
        lab.assert_endpoint(&peer.node(signed), "signed port");
        assert_eq!(lab.conn.count(PING_PACKET), 1 + extra_pings);

        // The port is the peer's own word now: a record cannot replace it.
        let moved = peer.at("8.8.8.8:30304");
        lab.conn.answer(&moved);
        lab.tab.bond(&moved.node(9)).await.unwrap();
        lab.assert_endpoint(&moved.node(signed), "confirmed port");
        lab.close().await;
    }
}

/// The 40 ms resend of Go `FindNode`, and `TestDiscoveryV4FindNodeRelaySpoofedReplyDoesNotSuppressFreshBondRetry`.
#[tokio::test]
async fn findnode_is_repeated_once_after_a_fresh_bond() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Answer {
        Never,
        Spoofed,
        Prompt,
    }
    for (fresh, answer, requests) in [
        (true, Answer::Never, 2),
        (true, Answer::Spoofed, 2),
        (true, Answer::Prompt, 1),
        (false, Answer::Never, 1),
    ] {
        let lab = Lab::new().await;
        let peer = Peer::new("8.8.8.8:30303");
        lab.conn.answer(&peer);
        if !fresh {
            lab.bond(&peer, 30303).await;
        }
        let query = find(&lab, &peer.node(30303));
        lab.wait_for("FINDNODE", || lab.conn.count(FINDNODE_PACKET) == 1)
            .await;
        match answer {
            Answer::Never => {}
            Answer::Spoofed => {
                let from = addr("8.8.8.8:30304");
                lab.neighbors_from(from, &peer, &public_records(1)).await;
            }
            Answer::Prompt => {
                lab.neighbors_from(peer.addr, &peer, &public_records(1))
                    .await;
            }
        }
        let outcome = query.await.unwrap();
        assert_eq!(outcome.is_ok(), answer == Answer::Prompt, "{answer:?}");
        assert_eq!(
            lab.conn.count(FINDNODE_PACKET),
            requests,
            "fresh: {fresh}, {answer:?}"
        );
        let charged = i64::from(outcome.is_err());
        assert_eq!(lab.tab.db.find_fails(peer.id()), charged);
        lab.close().await;
    }
}

/// Port of `TestDiscV4BondedFindNodeTokenBucketBurst` and of the cooldown part of
/// `TestDiscoveryV4IPBoundBondCooldownBucketGuardAndOrphanExpiry`.
#[tokio::test]
async fn findnode_answers_are_rate_limited_per_identity() {
    let lab = Lab::new().await;
    let (peer, other) = (Peer::new("8.8.8.8:30303"), Peer::new("8.8.4.4:30303"));
    lab.commit(&peer.node(30303));
    lab.commit(&other.node(30303));
    let answers = |p: &Peer| lab.conn.types_to(p.addr).len();
    for _ in 0..FINDNODE_BURST + 3 {
        lab.findnode_from(&peer).await;
    }
    assert_eq!(answers(&peer), FINDNODE_BURST as usize);
    lab.findnode_from(&other).await;
    assert_eq!(answers(&other), 1);
    for more in 1..=3 {
        lab.clock.advance(FINDNODE_COOLDOWN);
        lab.findnode_from(&peer).await;
        lab.findnode_from(&peer).await;
        assert_eq!(answers(&peer), FINDNODE_BURST as usize + more);
    }
    assert_eq!(lab.probes(), 0);
    lab.close().await;
}

/// The bounds on probes: `DiscV4MaxInboundBonds` in all, one per identity.
#[tokio::test]
async fn probes_are_bounded_and_coalesced() {
    let lab = Lab::new().await;
    let noisy = Peer::new("10.0.0.1:39999");
    for _ in 0..32 {
        lab.ping_from(&noisy, 30303).await;
    }
    assert_eq!(lab.probes(), 1);
    let peers: Vec<Peer> = (0..MAX_INBOUND_BONDS + 20)
        .map(|i| Peer::new(&format!("10.0.0.1:{}", 40000 + i)))
        .collect();
    for (i, peer) in peers.iter().enumerate() {
        lab.ping_from(peer, 30303).await;
        assert_eq!(lab.probes(), (i + 2).min(MAX_INBOUND_BONDS));
    }
    // Everyone gets a PONG, only admitted peers a PING.
    assert_eq!(lab.conn.count(PONG_PACKET), 32 + peers.len());
    lab.idle().await;
    assert_eq!(lab.conn.count(PING_PACKET), MAX_INBOUND_BONDS);

    // A finished probe frees its place.
    lab.clock.advance(RESP_TIMEOUT);
    lab.conn.answer(&noisy);
    lab.ping_from(&noisy, 30303).await;
    lab.idle().await;
    lab.assert_endpoint(&noisy.node(30303), "after the crowd");
    lab.close().await;
}

/// `DiscV4MaxBondingPingPongs`: further bonds wait for a slot, and close() fails them. The clock only
/// goes on when nothing else is left to do, so no PING times out and frees its slot.
#[tokio::test(start_paused = true)]
async fn own_bonds_wait_for_a_slot_and_fail_on_close() {
    let lab = Lab::new().await;
    let bond = |i: usize| {
        let n = Peer::new(&format!("10.0.0.1:{}", 41000 + i)).node(30303);
        let tab = Arc::clone(&lab.tab);
        tokio::spawn(async move { tab.bond(&n).await.map(|b| b.0) })
    };
    let running: Vec<_> = (0..MAX_BONDING_PING_PONGS + 4).map(bond).collect();
    lab.wait_for("every slot in use", || {
        lab.conn.count(PING_PACKET) == MAX_BONDING_PING_PONGS
    })
    .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(lab.conn.count(PING_PACKET), MAX_BONDING_PING_PONGS);
    assert_eq!(lab.tab.bond_slots.available_permits(), 0);

    lab.tab.close().await;
    for bond in running {
        assert_eq!(bond.await.unwrap(), Err(DiscoverError::Closed));
    }
    assert_eq!(lab.conn.count(PING_PACKET), MAX_BONDING_PING_PONGS);
}

/// `TestNodeDBPerIPCapStopsSingleIPChurn` over the wire: a public host that keeps bonding fresh
/// identities only recycles its own places in the identity store.
#[tokio::test]
async fn one_public_ip_cannot_fill_the_identity_store() {
    let lab = Lab::new().await;
    let mut peers = Vec::new();
    for i in 0..20 {
        let peer = Peer::new(&format!("203.0.113.7:{}", 40000 + i));
        lab.conn.answer(&peer);
        lab.ping_from(&peer, 30303).await;
        lab.idle().await;
        assert!(lab.bonded(&peer.node(30303)));
        peers.push(peer);
    }
    let stored = peers.iter().filter(|p| lab.bonded(&p.node(30303)));
    assert_eq!(stored.count(), MAX_NODES_PER_IP);
    lab.close().await;
}

/// Port of `TestDiscoveryV4FindNodeFiltersRelayedNeighborsBySender`.
#[tokio::test]
async fn findnode_filters_relayed_neighbors_by_sender() {
    // The least trusted sender class that may relay a record.
    #[derive(Clone, Copy, PartialEq, PartialOrd)]
    enum Least {
        Public,
        Lan,
        Loopback,
        Nobody,
    }
    use Least::{Lan, Loopback, Nobody, Public};
    let groups: Vec<Vec<(Least, RpcNode)>> = vec![
        [
            (Loopback, "127.0.0.1", 30303),
            (Loopback, "127.8.9.10", 30303),
            (Lan, "10.0.0.1", 30303),
            (Lan, "172.16.5.4", 30303),
            (Lan, "192.168.1.1", 30303),
            (Lan, "100.64.1.1", 30303),
            (Lan, "169.254.169.254", 80),
            (Lan, "192.0.2.1", 30303),
            (Lan, "198.18.0.1", 30303),
            (Public, "8.8.4.4", 30303),
            (Nobody, "224.0.0.1", 30303),
            (Nobody, "255.255.255.255", 30303),
        ]
        .map(|(from, ip, udp)| (from, record(ip_wire(ip), udp)))
        .to_vec(),
        [
            (Loopback, "::ffff:127.0.0.1", 30303),
            (Lan, "::ffff:10.0.0.1", 30303),
            (Lan, "::ffff:169.254.169.254", 30303),
            (Lan, "::ffff:203.0.113.5", 30303),
            (Public, "::ffff:8.8.8.8", 30303),
            (Nobody, "::ffff:224.0.0.251", 30303),
            (Nobody, "::ffff:255.255.255.255", 30303),
            (Nobody, "0.0.0.0", 30303),
            (Nobody, "0.1.2.3", 30303),
            (Nobody, "9.9.9.9", 0),
        ]
        .map(|(from, ip, udp)| (from, record(ip_wire(ip), udp)))
        .to_vec(),
        [
            (Loopback, "::1"),
            (Lan, "fd12:3456::1"),
            (Lan, "fe80::1"),
            (Lan, "fec0::1"),
            (Lan, "64:ff9b:1::a00:1"),
            (Lan, "64:ff9b::a00:1"),
            (Lan, "2001:db8::1"),
            (Lan, "2002:a00:1::1"),
            (Public, "2606:4700:4700::1111"),
            (Public, "64:ff9b::808:808"),
            (Nobody, "ff02::1"),
            (Nobody, "::"),
        ]
        .map(|(from, ip)| (from, record(ip_wire(ip), 30303)))
        .to_vec(),
    ];
    let senders = [
        (Public, "8.8.8.8"),
        (Public, "::ffff:8.8.8.8"),
        (Public, "2606:4700:4700::1111"),
        (Public, "100.64.0.20"),
        (Public, "64:ff9b:1::a00:14"),
        (Public, "64:ff9b::a00:14"),
        (Lan, "192.168.1.20"),
        (Lan, "::ffff:10.0.0.20"),
        (Lan, "fd00::20"),
        (Lan, "169.254.10.1"),
        (Loopback, "127.0.0.1"),
        (Loopback, "::ffff:127.0.0.1"),
        (Loopback, "::1"),
    ];
    let mut runs = tokio::task::JoinSet::new();
    for (class, sender) in senders {
        for group in groups.clone() {
            runs.spawn(async move {
                let query = Query::start(sender).await;
                let all: Vec<RpcNode> = group.iter().map(|(_, n)| n.clone()).collect();
                query.reply(&all).await;
                assert_eq!(query.pending(), 1, "{sender}: a short reply is not the end");
                let want: Vec<RpcNode> = group
                    .iter()
                    .filter(|(from, _)| *from <= class)
                    .map(|(_, n)| n.clone())
                    .collect();
                query.expect(&want, sender).await;
            });
        }
    }
    while let Some(run) = runs.join_next().await {
        run.unwrap();
    }
}

/// One FINDNODE to a bonded peer at any address (Go `findNodeHarness`).
struct Query {
    lab: Lab,
    peer: Peer,
    running: JoinHandle<Result<Vec<Node>, DiscoverError>>,
}

impl Query {
    async fn start(peer_ip: &str) -> Self {
        let lab = Lab::new().await;
        let peer = Peer {
            key: generate_key(),
            addr: Node::new(NodeId::ZERO, ip(peer_ip), 30303, 0).udp_addr(),
        };
        lab.commit(&peer.node(30303));
        let running = find(&lab, &peer.node(30303));
        let sent = lab.conn.sent().await;
        assert_eq!(sent.to, peer.addr);
        assert!(matches!(sent.pkt, Packet::Findnode(_)));
        Self { lab, peer, running }
    }

    async fn reply(&self, nodes: &[RpcNode]) {
        self.lab
            .neighbors_from(self.peer.addr, &self.peer, nodes)
            .await;
    }

    /// Number of registered NEIGHBORS matchers; 0 once a datagram completed the request.
    fn pending(&self) -> usize {
        self.lab.tab.udp.pending(self.peer.id(), NEIGHBORS_PACKET)
    }

    async fn expect(self, want: &[RpcNode], what: &str) {
        let got = self.running.await.unwrap().expect("a reply is a success");
        let got: Vec<NodeId> = got.iter().map(|n| n.id).collect();
        let want: Vec<NodeId> = want.iter().map(|n| n.id).collect();
        assert_eq!(got, want, "{what}");
        assert_eq!(self.lab.tab.db.find_fails(self.peer.id()), 0, "{what}");
        self.lab.close().await;
    }
}

/// `n` records a public sender may not relay.
fn filtered_records(n: usize) -> Vec<RpcNode> {
    const FROM_PUBLIC: [&str; 12] = [
        "127.0.0.1",
        "10.0.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "192.0.2.1",
        "fd00::1",
        "fe80::1",
        "::1",
        "224.0.0.1",
        "64:ff9b:1::a00:1",
        "172.16.0.1",
    ];
    (0..n)
        .map(|i| record(ip_wire(FROM_PUBLIC[i % FROM_PUBLIC.len()]), 30303))
        .collect()
}

/// Port of `TestDiscoveryV4FindNodeRelayIgnoresRepliesFromUnqueriedIP` and of the NEIGHBORS part
/// of `TestDiscV4BondFindNodeAndNeighborsBoundToVerifiedEndpoint`.
#[tokio::test]
async fn findnode_ignores_replies_from_unqueried_endpoints() {
    let cases = [
        ("8.8.8.8", "9.9.9.9:30303"),
        ("::ffff:8.8.8.8", "8.8.4.4:30303"),
        ("192.168.1.20", "192.168.1.21:30303"),
        ("127.0.0.1", "10.0.0.1:30303"),
        ("8.8.8.8", "127.0.0.1:30303"),
        ("2606:4700:4700::1111", "[2606:4700:4700::1001]:30303"),
        ("8.8.8.8", "8.8.8.8:30304"),
    ];
    for (queried, spoofed_from) in cases {
        let query = Query::start(queried).await;
        // A full bucket plus an empty terminator: any of them would complete the request.
        let spoofed = public_records(BUCKET_SIZE);
        for part in [&spoofed[..MAX_NEIGHBORS], &spoofed[MAX_NEIGHBORS..], &[]] {
            query
                .lab
                .neighbors_from(addr(spoofed_from), &query.peer, part)
                .await;
        }
        assert_eq!(query.pending(), 1, "{queried}: completed by {spoofed_from}");

        let genuine = public_records(BUCKET_SIZE);
        query.reply(&genuine[..MAX_NEIGHBORS]).await;
        assert_eq!(query.pending(), 1);
        query.reply(&genuine[MAX_NEIGHBORS..]).await;
        assert_eq!(query.pending(), 0);
        query.expect(&genuine, queried).await;
    }

    // Spoofed replies alone leave the request unanswered.
    let query = Query::start("8.8.8.8").await;
    let lab = &query.lab;
    lab.neighbors_from(addr("9.9.9.9:30303"), &query.peer, &[])
        .await;
    assert_eq!(query.running.await.unwrap(), Err(DiscoverError::Timeout));
    assert_eq!(query.lab.tab.db.find_fails(query.peer.id()), 1);
    query.lab.close().await;
}

/// Port of `TestDiscoveryV4FindNodeRelayMultiPacketCompletion`: received records count towards a
/// full bucket whether or not they are accepted, an empty datagram ends the reply, and a short
/// reply is returned at the timeout without an error.
#[tokio::test]
async fn findnode_multi_packet_completion() {
    // (valid, filtered) records per datagram, and the matchers pending after each.
    type Case = (&'static [(usize, usize)], &'static [usize]);
    let cases: [Case; 10] = [
        (&[(12, 0), (0, 4)], &[1, 0]),
        (&[(0, 4), (12, 0)], &[1, 0]),
        (&[(12, 0), (3, 1)], &[1, 0]),
        (&[(3, 1), (12, 0)], &[1, 0]),
        (&[(0, 12), (0, 4)], &[1, 0]),
        (&[(0, 4)], &[1]),
        (&[(5, 0)], &[1]),
        (&[(12, 0)], &[1]),
        (&[(0, 0)], &[0]),
        (&[(5, 0), (0, 0)], &[1, 0]),
    ];
    let mut runs = tokio::task::JoinSet::new();
    for (datagrams, pending) in cases {
        runs.spawn(async move {
            let query = Query::start("8.8.8.8").await;
            let mut want = Vec::new();
            for (&(valid, filtered), &left) in datagrams.iter().zip(pending) {
                let mut nodes = public_records(valid);
                want.extend(nodes.clone());
                nodes.extend(filtered_records(filtered));
                query.reply(&nodes).await;
                assert_eq!(query.pending(), left, "{datagrams:?}");
            }
            query.expect(&want, &format!("{datagrams:?}")).await;
        });
    }
    while let Some(run) = runs.join_next().await {
        run.unwrap();
    }
}

/// Port of `TestFindnodeRejectsInvalidNeighborIDsBeforeBonding`: identities that are no key are
/// neither returned nor pinged, and do not count as received.
#[tokio::test]
async fn findnode_drops_invalid_identities() {
    let query = Query::start("127.0.0.1").await;
    let [x_over, y_over] = non_canonical_ids();
    let invalid = [NodeId::ZERO, off_curve_id(), x_over, y_over];
    let valid = record(vec![10, 0, 0, 2], 30301);
    let mut nodes = vec![valid.clone()];
    for i in 0..MAX_NEIGHBORS - 1 {
        nodes.push(RpcNode {
            id: invalid[i % invalid.len()],
            ..record(vec![10, 0, 1, i as u8], 30301)
        });
    }
    query.reply(&nodes).await;
    query.reply(&nodes[..5]).await;
    assert_eq!(query.pending(), 1);
    // Nothing usable is left of this one, so it reads as "that is all".
    query.reply(&nodes[1..]).await;
    assert_eq!(query.pending(), 0);
    query.lab.idle().await;
    assert_eq!(query.lab.conn.count(PING_PACKET), 0);
    query.expect(&[valid], "invalid identities").await;
}

/// Port of `TestDiscV4FindNodeEmptyAndSelfOnlyNeighborsReply`: on a small network a peer that
/// knows only us, or nobody, has still answered.
#[tokio::test]
async fn findnode_empty_and_self_only_replies_succeed() {
    for ourselves in [true, false] {
        let query = Query::start("127.0.0.1").await;
        let reply = ourselves.then(|| node_to_rpc(query.lab.tab.self_node()));
        query.reply(reply.as_slice()).await;
        assert_eq!(query.pending(), usize::from(ourselves));
        query.expect(&[], "small network").await;
    }

    // Our own empty table is answered with one empty NEIGHBORS, not with silence.
    let lab = Lab::new().await;
    let peer = Peer::new("127.0.0.1:40000");
    lab.commit(&peer.node(30303));
    lab.findnode_from(&peer).await;
    let sent = lab.conn.drain();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, peer.addr);
    assert!(matches!(&sent[0].pkt, Packet::Neighbors(n) if n.nodes.is_empty()));
    lab.close().await;
}

/// A FINDNODE is answered with the closest nodes in chunks one datagram can carry.
#[tokio::test]
async fn findnode_answer_is_split_into_datagrams() {
    let lab = Lab::new().await;
    let peer = Peer::new("127.0.0.1:40000");
    lab.commit(&peer.node(30303));
    let mut known = HashMap::new();
    for i in 0..60 {
        let n = Peer::new(&format!("127.0.0.1:{}", 41000 + i)).node(1);
        lab.commit(&n);
        lab.tab.append_candidate(&n, false);
        if lab.entry(n.id).is_some() {
            known.insert(n.id, n);
        }
    }
    let target = random_id();
    let expiration = lab.expiration();
    lab.deliver(&peer, FINDNODE_PACKET, &Findnode { target, expiration })
        .await;
    let chunks: Vec<Vec<RpcNode>> = lab
        .conn
        .drain()
        .into_iter()
        .map(|s| match s.pkt {
            Packet::Neighbors(n) => n.nodes,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(chunks.iter().map(Vec::len).collect::<Vec<_>>(), [12, 4]);
    let hash = keccak256(&[&target.0]);
    let mut want: Vec<&Node> = known.values().collect();
    want.sort_by(|a, b| distcmp(&hash, &a.sha, &b.sha));
    let want: Vec<RpcNode> = want[..BUCKET_SIZE].iter().map(|n| node_to_rpc(n)).collect();
    assert_eq!(chunks.concat(), want);
    lab.close().await;
}

/// A receive error (an ICMP port-unreachable surfacing on the socket, for example) must not end
/// discovery: Go `readLoop` reads on until discovery is stopped.
#[tokio::test]
async fn read_loop_survives_receive_errors() {
    let lab = Lab::new().await;
    let peer = Peer::new("10.0.0.1:40000");
    for kind in [
        io::ErrorKind::ConnectionRefused,
        io::ErrorKind::ConnectionReset,
    ] {
        lab.conn.push(Err(kind.into()));
    }
    let ping = Ping {
        version: VERSION,
        from: make_endpoint(peer.addr, 30303),
        to: make_endpoint(addr(LOCAL), 30303),
        expiration: lab.expiration(),
    };
    let ping = sign(&peer, PING_PACKET, &ping);
    lab.conn.push(Ok((peer.addr, ping)));
    lab.wait_for("PONG", || lab.conn.count(PONG_PACKET) == 1)
        .await;
    lab.close().await;
}

/// A newer protocol version is still answered. An older one, an expired packet and our own
/// identity are not.
#[tokio::test]
async fn unusable_packets_are_ignored() {
    let lab = Lab::new().await;
    let peer = Peer::new("10.0.0.1:40000");
    let now = lab.expiration() - 20;
    let ping = |version, expiration| Ping {
        version,
        from: make_endpoint(peer.addr, 30303),
        to: make_endpoint(addr(LOCAL), 30303),
        expiration,
    };
    for (version, expiration, answered) in [
        (3, now + 20, false),
        (4, now - 1, false),
        (4, now, true),
        (5, now + 20, true),
    ] {
        lab.deliver(&peer, PING_PACKET, &ping(version, expiration))
            .await;
        let pongs = lab.conn.drain();
        let pongs = pongs.iter().filter(|s| matches!(s.pkt, Packet::Pong(_)));
        assert_eq!(pongs.count(), usize::from(answered), "{version}");
    }
    let ours = lab.tab.udp.seal(PING_PACKET, &ping(4, now + 20)).unwrap().0;
    lab.tab.handle_packet(peer.addr, &ours).await;
    lab.tab.handle_packet(peer.addr, &[0; 98]).await;
    let sent = lab.conn.drain();
    assert!(sent.iter().all(|s| matches!(s.pkt, Packet::Ping(_))));

    let bonded = Peer::new("10.0.0.2:40000");
    lab.commit(&bonded.node(1));
    let (target, expiration) = (random_id(), now - 1);
    lab.deliver(&bonded, FINDNODE_PACKET, &Findnode { target, expiration })
        .await;
    assert!(lab.conn.types_to(bonded.addr).is_empty());
    lab.close().await;
}

struct GatedNat {
    added: Notify,
    deleting: Notify,
    release: CancellationToken,
}

impl fmt::Display for GatedNat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("gated")
    }
}

impl Nat for GatedNat {
    fn add_mapping(
        &self,
        _protocol: &str,
        _extport: u16,
        _intport: u16,
        _name: &str,
        _lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        self.added.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn delete_mapping(
        &self,
        _protocol: &str,
        _extport: u16,
        _intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            self.deleting.notify_one();
            self.release.cancelled().await;
            Ok(())
        })
    }

    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
        Box::pin(async { Ok(ip("203.0.113.7")) })
    }
}

#[tokio::test]
async fn table_close_waits_for_nat_unmapping() {
    let natm = Arc::new(GatedNat {
        added: Notify::new(),
        deleting: Notify::new(),
        release: CancellationToken::new(),
    });
    let conn = FakeConn::new(addr("10.0.0.1:30303"), TestClock::new());
    let nat = Arc::clone(&natm) as Arc<dyn Nat>;
    let tab = Table::start(Config::new(generate_key(), conn, Some(nat), ""));
    let tab = tab.await.unwrap();
    assert_eq!(tab.self_node().udp_addr(), addr("203.0.113.7:30303"));
    let within = |fut| tokio::time::timeout(PATIENCE, fut);
    within(natm.added.notified()).await.expect("no mapping");

    let closing = tokio::spawn({
        let tab = Arc::clone(&tab);
        async move { tab.close().await }
    });
    within(natm.deleting.notified())
        .await
        .expect("mapping not removed on close");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !closing.is_finished(),
        "close returned while the NAT mapping was still being removed"
    );
    natm.release.cancel();
    tokio::time::timeout(PATIENCE, closing)
        .await
        .unwrap()
        .unwrap();
}

/// Waits until `tab` holds a bond with `peer`, which bonded with it first.
async fn bonded_in_return(tab: &Table, peer: &Table) {
    let deadline = Instant::now() + PATIENCE;
    let n = peer.self_node();
    while !tab
        .db
        .has_bond_with_endpoint(n.id, n.ip, n.udp, BOND_EXPIRATION)
    {
        assert!(Instant::now() < deadline, "no bond in return");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Bonds both ways over real loopback sockets, on the system clock.
#[tokio::test]
async fn live_loopback_tables_bond_both_ways() {
    let a = listen_udp(generate_key(), "127.0.0.1:0", 0, None, "", &[])
        .await
        .unwrap();
    let b = listen_udp(generate_key(), "127.0.0.1:0", 0, None, "", &[])
        .await
        .unwrap();
    let bonded = a.bond(b.self_node()).await.unwrap();
    assert_eq!(&bonded.0, b.self_node());
    bonded_in_return(&b, &a).await;
    a.close().await;
    b.close().await;
}

/// Regression test (#113.1): fewer than 16 neighbors, received before the timeout, are a result.
#[tokio::test]
async fn live_loopback_lookup_returns_partial_neighbors() {
    let start = || listen_udp(generate_key(), "127.0.0.1:0", 0, None, "", &[]);
    let (a, b, c) = (
        start().await.unwrap(),
        start().await.unwrap(),
        start().await.unwrap(),
    );
    b.bond(c.self_node()).await.unwrap();
    a.bond(b.self_node()).await.unwrap();
    bonded_in_return(&b, &a).await;
    let found = a.lookup(c.self_node().id);
    let found = tokio::time::timeout(Duration::from_secs(10), found)
        .await
        .expect("lookup timed out");
    assert!(found.contains(c.self_node()), "partial neighbor dropped");
    for tab in [a, b, c] {
        tab.close().await;
    }
}

#[tokio::test]
async fn wildcard_udp_listener_dual_stack_ipv4_and_ipv6() {
    let tab = listen_udp(generate_key(), "0.0.0.0:0", 0, None, "", &[])
        .await
        .unwrap();
    let us = tab.self_node().clone();
    assert_ne!(us.udp, 0);
    assert_eq!(us.ip, ip("127.0.0.1"));
    let mut clients = vec![("127.0.0.1:0", us.ip)];
    // Not every machine has this one, though it may have `[::]`.
    if std::net::UdpSocket::bind("[::1]:0").is_ok() {
        clients.push(("[::1]:0", ip("::1")));
    }
    for (listen, target) in clients {
        let client = listen_udp(generate_key(), listen, 0, None, "", &[])
            .await
            .unwrap();
        let target = Node::new(us.id, target, us.udp, us.tcp);
        client.ping(&target, false).await.expect(listen);
        client.close().await;
    }

    // ":0" empty-host wildcard also binds cleanly.
    let colon = listen_udp(generate_key(), ":0", 0, None, "", &[])
        .await
        .unwrap();
    assert_ne!(colon.self_node().udp, 0);
    colon.close().await;
    tab.close().await;
}

/// Where the system does not let one socket have both (Linux with `net.ipv6.bindv6only=1`, on which
/// CI runs the test above), IPv4 has its own, and peers see no difference.
#[tokio::test]
async fn ipv4_and_ipv6_may_need_a_socket_each() {
    let Ok(ipv6) = UdpSocket::bind("[::1]:0").await else {
        return; // This machine has no IPv6.
    };
    if UdpSocket::bind("127.0.0.1:0").await.is_err() {
        return; // This machine has no IPv4.
    }
    let both = UdpSockets::with_ipv4(ipv6, true, UdpSocket::bind, opens_socket).await;
    let both = both.unwrap();
    let tab = listen_on(both, generate_key(), 0, None, "", &[]).await;
    let tab = tab.unwrap();
    for host in ["127.0.0.1", "[::1]"] {
        let client = listen_udp(generate_key(), &format!("{host}:0"), 0, None, "", &[])
            .await
            .unwrap();
        let us = tab.self_node();
        let us = Node::new(us.id, client.self_node().ip, us.udp, us.tcp);
        client.ping(&us, false).await.expect(host);
        tab.ping(client.self_node(), false).await.expect(host);
        client.close().await;
    }
    tab.close().await;
}

/// The port that the system gives for IPv6 may be taken for IPv4, or belong to a range that Windows
/// keeps for itself. A machine without IPv4 needs no second socket, and one that forbids IPv4 may say
/// the same as Windows does. If something has run out, the machine may have IPv4.
#[tokio::test]
async fn the_port_of_ipv6_is_that_of_ipv4() {
    use io::ErrorKind::{AddrInUse, AddrNotAvailable, OutOfMemory, PermissionDenied};
    const IPV4: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    const IPV6: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
    for (answers, opens, any_port, tries, want) in [
        (
            &[AddrInUse, PermissionDenied][..],
            &[IPV4, IPV6][..],
            true,
            3,
            Ok(true),
        ),
        (&[AddrInUse], &[IPV4, IPV6], false, 1, Err(AddrInUse)),
        // Something has run out since, but the port was one of IPv4.
        (&[AddrInUse], &[IPV6], true, 2, Ok(true)),
        (&[AddrInUse], &[IPV6], false, 1, Err(AddrInUse)),
        (
            &[PermissionDenied],
            &[IPV4, IPV6],
            false,
            1,
            Err(PermissionDenied),
        ),
        (&[AddrInUse; 99], &[IPV4, IPV6], true, 17, Err(AddrInUse)),
        (&[AddrNotAvailable], &[IPV4, IPV6], true, 1, Ok(false)),
        (&[PermissionDenied; 99], &[IPV6], true, 1, Ok(false)),
        (&[PermissionDenied], &[IPV6], false, 1, Ok(false)),
        (&[OutOfMemory], &[IPV4, IPV6], true, 1, Err(OutOfMemory)),
        (&[OutOfMemory], &[], true, 1, Err(OutOfMemory)),
    ] {
        let Ok(ipv6) = UdpSocket::bind("[::1]:0").await else {
            return; // This machine has no IPv6.
        };
        let case = format!("{answers:?} {opens:?} {any_port}");
        let tried = RefCell::new(Vec::new());
        let bind = async |addr: SocketAddr| {
            assert_eq!(addr.ip(), IPV4);
            tried.borrow_mut().push(addr.port());
            // A port that is given back may be the next one again.
            for port in tried.borrow().iter() {
                assert!(StdUdpSocket::bind(("::1", *port)).is_err(), "{case}");
            }
            let answer = answers.get(tried.borrow().len() - 1).copied();
            match answer {
                Some(answer) => Err(answer.into()),
                None => UdpSocket::bind("127.0.0.1:0").await,
            }
        };
        let both = UdpSockets::with_ipv4(ipv6, any_port, bind, |ip| opens.contains(&ip)).await;
        let both = both.map(|both| both.ipv4.is_some());
        assert_eq!(both.map_err(|err| err.kind()), want, "{case}");
        assert_eq!(tried.into_inner().len(), tries, "{case}");
    }
}

/// To see to it that a listener for `[::]` takes IPv4, one needs a second descriptor for a moment.
/// Without one it may be a listener for IPv6 alone, so it is none.
#[cfg(unix)]
#[tokio::test]
async fn a_listener_that_may_lack_ipv4_is_an_error() {
    use std::fs::File;
    use std::process::Command;
    use std::{env, iter};

    use super::super::udp::bind_udp_socket;
    use zenon_common::go_net::{bind_tcp, go_listen};

    const CHILD: &str = "ZENON_TEST_FEW_DESCRIPTORS";
    if env::var_os(CHILD).is_none() {
        // Other tests need their descriptors.
        let out = Command::new("sh")
            .args(["-c", "ulimit -n 64 && exec \"$0\" \"$@\""])
            .arg(env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "--test-threads=1"])
            .arg("discover::table::tests::a_listener_that_may_lack_ipv4_is_an_error")
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
        return;
    }
    if UdpSocket::bind("[::]:0").await.is_err() {
        return; // This machine has no IPv6.
    }
    let mut files: Vec<_> = iter::from_fn(|| File::open("/dev/null").ok()).collect();
    let all = files.len();
    // Discovery needs two, and more if the port of its first try is taken for IPv4.
    for (free, want) in [(0, Some(24)), (1, Some(24)), (8, None)] {
        files.truncate(all - free);
        let tcp = go_listen("tcp", "0.0.0.0:0", bind_tcp).await;
        let code = tcp.err().map(|err| err.raw_os_error().unwrap());
        assert_eq!(code, want, "TCP with {free} descriptors");
        let udp = bind_udp_socket("0.0.0.0:0").await;
        let code = udp.err().map(|err| err.raw_os_error().unwrap());
        assert_eq!(code, want, "UDP with {free} descriptors");
    }
}

/// Port of `TestDiscoveryV4FindNodeRelayDirectedBroadcastByAttachedPrefix`: the same records from
/// the same peer are judged by the network this host is attached to.
#[tokio::test]
async fn relayed_broadcast_addresses_are_dropped() {
    let relay = Peer::new("172.18.0.2:30303");
    for (network, dropped) in [
        (("172.18.0.0", 24), &["172.18.0.255", "172.18.0.0"][..]),
        (("172.18.0.0", 16), &["172.18.0.0"]),
        (("172.18.0.254", 31), &[]),
    ] {
        let network = (network.0.parse().unwrap(), network.1);
        let networks = move || Ok(vec![network]);
        let lab = Lab::with(|cfg| cfg.networks = AttachedNetworks::new(networks)).await;
        lab.bond(&relay, 30303).await;
        let query = find(&lab, &relay.node(30303));
        lab.conn.sent().await;
        let records = ["172.18.0.255", "172.18.0.0", "172.18.1.0", "172.18.0.7"]
            .map(|at| (at, Node::new(random_id(), ip(at), 30303, 30303)));
        let relayed = records.each_ref().map(|(_, n)| node_to_rpc(n));
        lab.neighbors_from(relay.addr, &relay, &relayed).await;
        lab.neighbors_from(relay.addr, &relay, &[]).await;
        let found = query.await.unwrap().unwrap();
        for (at, n) in records {
            let kept = !dropped.contains(&at);
            assert_eq!(found.contains(&n), kept, "{at} on {network:?}");
            assert_eq!(lab.entry(n.id).is_some(), kept, "{at} on {network:?}");
        }
        lab.close().await;
    }
}

/// Port of `TestRelayDefaultInterfacePrefixesRejectAttachedBroadcast`: a table looks at the
/// networks of this host. Every Linux host has the loopback one; elsewhere none is known.
#[tokio::test]
async fn networks_are_those_of_this_host() {
    let conn = FakeConn::new(addr(LOCAL), TestClock::new());
    let cfg = Config::new(generate_key(), conn, None, "");
    let networks = cfg.networks.get(std::time::Instant::now());
    let loopback = (Ipv4Addr::new(127, 0, 0, 0), 8);
    assert_eq!(networks.contains(&loopback), cfg!(target_os = "linux"));
}

/// Go `appendCandidate`: whatever the source of a record, one that cannot be sent to stays out.
#[tokio::test]
async fn unusable_records_never_enter_the_table() {
    let lab = Lab::new().await;
    let node = |id, at: &str| Node::new(id, addr(at).ip(), addr(at).port(), 30303);
    for rumour in [true, false] {
        for n in [
            node(random_id(), "0.0.0.0:30303"),
            node(random_id(), "[::]:30303"),
            node(random_id(), "8.8.8.8:0"),
            node(NodeId::ZERO, "8.8.8.8:30303"),
            node(lab.tab.self_node.id, "8.8.8.8:30303"),
        ] {
            lab.tab.append_candidate(&n, rumour);
            assert_eq!(lab.entry(n.id), None, "{n}");
        }
        let usable = node(random_id(), "8.8.8.8:1");
        lab.tab.append_candidate(&usable, rumour);
        assert_eq!(lab.entry(usable.id), Some(usable));
    }
    lab.close().await;
}

/// Raw packets of other kinds do not disturb the table.
#[tokio::test]
async fn unsolicited_replies_are_ignored() {
    let lab = Lab::new().await;
    let peer = Peer::new("8.8.8.8:30303");
    lab.pong_from(peer.addr, &peer, [1; 32]).await;
    lab.neighbors_from(peer.addr, &peer, &public_records(3))
        .await;
    let junk = encode_packet(&peer.key, 9, &0u16).unwrap();
    lab.tab.handle_packet(peer.addr, &junk).await;
    assert!(lab.conn.drain().is_empty());
    assert_eq!(lab.tab.db.len(), 0);
    lab.close().await;
}
