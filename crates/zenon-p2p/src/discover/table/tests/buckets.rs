//! Full buckets end to end: ports of go-zenon-v1 `discv4_bucket_test.go` and
//! `discv4_bucket_stale_test.go`. The rules of one bucket are tested in [`super::super::bucket`].

use super::super::super::bucket::MAX_REPLACEMENTS;
use super::*;

const DIST: usize = HASH_BITS;

impl Lab {
    fn distance(&self, id: NodeId) -> usize {
        logdist(&self.tab.self_node.sha, &keccak256(&[&id.0]))
    }

    /// A new identity at `at` whose bucket is `dist`.
    fn peer_in(&self, dist: usize, at: &str) -> Peer {
        std::iter::repeat_with(|| Peer::new(at))
            .find(|p| self.distance(p.id()) == dist)
            .unwrap()
    }

    /// A bonded endpoint that never sees a packet.
    fn verified(&self, dist: usize, at: &str) -> Node {
        let n = self.peer_in(dist, at).node(30303);
        self.commit(&n);
        n
    }

    /// Fresh evidence that the bonded endpoint `n` is alive (Go `AddNode`).
    fn add(&self, n: &Node) {
        let (stored, generation) = self.tab.db.bonded_node(n.id, BOND_EXPIRATION).unwrap();
        assert_eq!(&stored, n);
        assert!(self.tab.refresh_bonded(&stored, generation));
    }

    /// `n` arrives as a verified endpoint, whatever the store says, which reads as empty once it
    /// is closed.
    fn arrive(&self, n: &Node) {
        assert!(self.tab.upsert(n, || true));
    }

    /// Fills up a bucket with verified endpoints; the first one is its last entry.
    fn fill(&self, dist: usize, count: usize, net: &str) -> Vec<Node> {
        (1..=count)
            .map(|i| {
                let n = self.verified(dist, &format!("{net}.{i}:30303"));
                self.add(&n);
                n
            })
            .collect()
    }

    /// Fills up a bucket with peers that answered a PING and still do; the first one is its last
    /// entry.
    async fn fill_live(&self, dist: usize) -> Vec<Peer> {
        let mut peers = Vec::new();
        for i in 1..=BUCKET_SIZE {
            let peer = self.peer_in(dist, &format!("198.51.100.{i}:30303"));
            self.bond(&peer, 30303).await;
            peers.push(peer);
        }
        assert_eq!(self.last(dist), peers[0].id());
        assert!(self.bucket(dist, Bucket::rumours).is_empty());
        peers
    }

    fn bucket<T>(&self, dist: usize, read: impl FnOnce(&Bucket) -> T) -> T {
        read(&self.tab.state.lock().buckets[dist])
    }

    fn ids(&self, dist: usize) -> Vec<NodeId> {
        self.bucket(dist, Bucket::ids)
    }

    fn waiting(&self, dist: usize) -> Vec<NodeId> {
        self.bucket(dist, Bucket::waiting)
            .iter()
            .map(|n| n.id)
            .collect()
    }

    fn last(&self, dist: usize) -> NodeId {
        *self.ids(dist).last().unwrap()
    }

    fn tail_probes(&self) -> usize {
        MAX_TAIL_PROBES - self.tab.tail_probe_slots.available_permits()
    }

    /// Waits until no last entry is being pinged.
    async fn tails_settled(&self) {
        self.wait_for("tail probes to finish", || self.tail_probes() == 0)
            .await;
    }

    /// Waits for the PING of a tail probe and returns its MAC.
    async fn probe_of(&self, tail: SocketAddr) -> [u8; 32] {
        loop {
            let sent = self.conn.sent().await;
            if sent.to == tail && matches!(sent.pkt, Packet::Ping(_)) {
                return sent.mac;
            }
        }
    }

    #[track_caller]
    fn assert_members(&self, dist: usize, want: &[NodeId]) {
        let got: HashSet<_> = self.ids(dist).into_iter().collect();
        assert_eq!(got, want.iter().copied().collect());
        assert_eq!(self.ids(dist).len(), want.len());
    }
}

fn ids(peers: &[Peer]) -> Vec<NodeId> {
    peers.iter().map(Peer::id).collect()
}

/// What became of the bonds of the peers in a bucket when newcomers arrive.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bonds {
    Current,
    Expired,
    /// The hourly run deleted them from the store.
    Deleted,
}

impl Bonds {
    const ALL: [Self; 3] = [Self::Current, Self::Expired, Self::Deleted];

    fn apply(self, lab: &Lab, peers: &[Peer]) {
        if self != Self::Current {
            lab.clock.advance(BOND_EXPIRATION + Duration::from_secs(1));
        }
        if self == Self::Deleted {
            let deleted = lab.tab.db.expire_nodes(BOND_EXPIRATION, &HashSet::new());
            assert_eq!(deleted, peers.len());
        }
        for p in peers {
            assert_eq!(lab.bonded(&p.node(30303)), self == Self::Current);
            assert_eq!(lab.tab.db.node(p.id()).is_none(), self == Self::Deleted);
        }
    }
}

/// Ports of `TestDiscoveryV4FullBucketKeepsLiveBondedTail` and
/// `TestDiscoveryV4StaleBondsDoNotEvictLivePeers`.
#[tokio::test]
async fn newcomers_do_not_displace_live_peers() {
    for bonds in Bonds::ALL {
        let lab = Lab::new().await;
        let honest = lab.fill_live(DIST).await;
        bonds.apply(&lab, &honest);
        let mut newcomers = Vec::new();
        for (i, tail) in honest.iter().enumerate() {
            // Each answer moves its peer to the front, so they are probed in turn.
            assert_eq!(lab.last(DIST), tail.id());
            let newcomer = lab.peer_in(DIST, &format!("8.8.0.{i}:30303"));
            lab.bond(&newcomer, 30303).await;
            newcomers.push(newcomer.id());
            lab.tails_settled().await;
            lab.assert_members(DIST, &ids(&honest));
            assert_eq!(lab.ids(DIST)[0], tail.id());
            assert!(lab.bonded(&tail.node(30303)), "{bonds:?}: bonded again");
            assert!(!lab.bucket(DIST, Bucket::is_probing));
        }
        for p in &honest {
            assert_eq!(lab.conn.types_to(p.addr), [PING_PACKET; 2], "{bonds:?}");
        }
        // The list keeps its older members; only its last place changes hands.
        let mut want = newcomers[..MAX_REPLACEMENTS].to_vec();
        want[MAX_REPLACEMENTS - 1] = newcomers[BUCKET_SIZE - 1];
        assert_eq!(lab.waiting(DIST), want);
        assert_eq!(lab.tab.db.len(), 2 * BUCKET_SIZE);
        lab.close().await;
    }
}

/// Ports of `TestDiscoveryV4FullBucketEvictsDeadTailAfterFailedProbe` and
/// `TestDiscoveryV4StaleBondedDeadTailIsEvictedAfterProbeTimeout`.
#[tokio::test]
async fn silent_peer_leaves_after_one_unanswered_ping() {
    for bonds in Bonds::ALL {
        let lab = Lab::new().await;
        let peers = lab.fill_live(DIST).await;
        bonds.apply(&lab, &peers);
        let dead = &peers[0];
        lab.conn.silence(dead.addr);
        lab.conn.hold(dead.addr);

        // Until the PING timed out nothing changes, and a second newcomer starts no second one.
        let newcomers = [1, 2].map(|i| lab.verified(DIST, &format!("8.8.0.{i}:30303")));
        for n in &newcomers {
            lab.add(n);
        }
        lab.probe_of(dead.addr).await;
        assert_eq!(lab.tail_probes(), 1);
        lab.assert_members(DIST, &ids(&peers));
        assert_eq!(lab.last(DIST), dead.id());
        assert_eq!(lab.waiting(DIST), newcomers.each_ref().map(|n| n.id));
        lab.conn.release(dead.addr);
        lab.tails_settled().await;

        assert_eq!(lab.conn.types_to(dead.addr), [PING_PACKET; 2], "{bonds:?}");
        let front = lab.ids(DIST)[0];
        let other = newcomers.iter().find(|n| n.id != front).unwrap();
        let mut want = ids(&peers[1..]);
        want.push(front);
        lab.assert_members(DIST, &want);
        assert_eq!(lab.waiting(DIST), [other.id]);
        lab.close().await;
    }
}

/// Port of `TestDiscoveryV4TailProbeLocalErrorKeepsIncumbent`: a PING that never left says nothing
/// about the peer.
#[tokio::test]
async fn unsent_ping_evicts_nobody() {
    let lab = Lab::new().await;
    let entries = lab.fill(DIST, BUCKET_SIZE, "198.51.100");
    lab.conn.fail_sends_to(entries[0].udp_addr());
    let before = lab.ids(DIST);
    let newcomer = lab.verified(DIST, "8.8.0.1:30303");
    lab.add(&newcomer);
    lab.probe_of(entries[0].udp_addr()).await;
    lab.tails_settled().await;
    assert_eq!(lab.ids(DIST), before);
    assert_eq!(lab.waiting(DIST), [newcomer.id]);
    lab.close().await;
}

/// Port of `TestDiscoveryV4TailProbeSuccessKeepsNewerEndpoint`. A new bond is recorded first and
/// reaches the table a moment later; the probe may start, or end, between the two.
#[tokio::test]
async fn answer_from_an_older_endpoint_does_not_undo_a_move() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Probe {
        Before,
        StartsBetween,
        EndsBetween,
    }
    for probe in [Probe::Before, Probe::StartsBetween, Probe::EndsBetween] {
        let lab = Lab::new().await;
        let peer = lab.peer_in(DIST, "8.8.8.8:30303");
        lab.bond(&peer, 40001).await;
        lab.conn.silence(peer.addr);
        lab.conn.hold(peer.addr);
        let others = lab.fill(DIST, BUCKET_SIZE - 1, "198.51.100");

        let moved = peer.at("8.8.8.8:30304").node(40002);
        let commit = || {
            lab.clock.advance(Duration::from_secs(5));
            lab.commit(&moved)
        };
        let early = (probe == Probe::StartsBetween).then(commit);
        let newcomer = lab.verified(DIST, "8.8.0.1:30303");
        lab.add(&newcomer);
        let mac = lab.probe_of(peer.addr).await;
        assert_eq!(lab.entry(moved.id), Some(peer.node(40001)));
        let generation = early.unwrap_or_else(commit);
        if probe != Probe::EndsBetween {
            lab.add(&moved);
            for n in &others {
                lab.add(n);
            }
        }
        assert_eq!(lab.last(DIST), moved.id);

        lab.clock.advance(Duration::from_secs(10));
        lab.conn.release(peer.addr);
        lab.pong_from(peer.addr, &peer, mac).await;
        lab.tails_settled().await;
        assert_eq!(lab.ids(DIST)[0], moved.id);
        let bond = lab.tab.db.bonded_node(moved.id, BOND_EXPIRATION);
        assert_eq!(bond, Some((moved.clone(), generation)), "{probe:?}");
        assert_eq!(lab.waiting(DIST), [newcomer.id]);
        lab.add(&moved);
        lab.assert_endpoint(&moved, "newer endpoint");
        lab.close().await;
    }
}

/// A PING that arrives while its sender is being probed starts no probe of its own, so the TCP
/// port it signs is applied when the PONG is.
#[tokio::test]
async fn tcp_port_signed_during_a_tail_probe_is_applied() {
    let lab = Lab::new().await;
    let peers = lab.fill_live(DIST).await;
    Bonds::Deleted.apply(&lab, &peers);
    let tail = &peers[0];
    lab.conn.silence(tail.addr);
    lab.add(&lab.verified(DIST, "8.8.0.1:30303"));
    let mac = lab.probe_of(tail.addr).await;
    let noted = || lab.tab.throttle.lock().ping_noted(tail.id());
    lab.wait_for("PING to be noted", noted).await;
    lab.ping_from(tail, 40002).await;
    assert_eq!(lab.probes(), 0);
    lab.conn.answer(tail);
    lab.pong_from(tail.addr, tail, mac).await;
    lab.tails_settled().await;
    lab.idle().await;
    lab.assert_endpoint(&tail.node(40002), "signed port");
    lab.close().await;
}

/// The table part of `TestDiscoveryV4FullBucketReplacementBurstKeepsOlderReplacements`.
#[tokio::test]
async fn newcomer_a_probe_runs_for_keeps_its_place() {
    let lab = Lab::new().await;
    let tail = lab.fill(DIST, BUCKET_SIZE, "198.51.100").swap_remove(0);
    lab.conn.hold(tail.udp_addr());
    let arrive = |net: &str, n: usize| {
        for i in 1..=n {
            lab.add(&lab.verified(DIST, &format!("{net}.{i}:30303")));
        }
    };
    // Without a free slot newcomers only queue.
    let slots = Arc::clone(&lab.tab.tail_probe_slots);
    let taken = slots
        .try_acquire_many_owned(MAX_TAIL_PROBES as u32)
        .unwrap();
    arrive("192.0.2", MAX_REPLACEMENTS - 1);
    assert!(!lab.bucket(DIST, Bucket::is_probing));
    drop(taken);
    arrive("203.0.113", 1);
    assert!(lab.bucket(DIST, Bucket::is_probing));
    let queued = lab.waiting(DIST);
    assert_eq!(queued.len(), MAX_REPLACEMENTS);
    arrive("198.18.1", MAX_REPLACEMENTS);
    assert_eq!(lab.waiting(DIST), queued);
    lab.conn.release(tail.udp_addr());
    lab.tails_settled().await;
    assert_eq!(lab.entry(tail.id), None);
    assert!(queued.contains(&lab.ids(DIST)[0]));
    assert_eq!(lab.waiting(DIST).len(), MAX_REPLACEMENTS - 1);
    lab.close().await;
}

/// Port of `TestDiscoveryV4DeadTailPromotesRefreshedReplacementByID`: what counts is the
/// replacement's record, and its bond, at the time of the promotion.
#[tokio::test]
async fn replacement_enters_as_it_is_now() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Change {
        TcpPort,
        BondedEndpoint,
        UnbondedEndpoint,
    }
    for change in [
        Change::TcpPort,
        Change::BondedEndpoint,
        Change::UnbondedEndpoint,
    ] {
        let lab = Lab::new().await;
        let entries = lab.fill(DIST, BUCKET_SIZE, "198.51.100");
        let dead = entries[0].udp_addr();
        lab.conn.hold(dead);
        let queued = lab.verified(DIST, "8.8.0.1:30303");
        lab.add(&queued);
        lab.probe_of(dead).await;

        let now = match change {
            Change::TcpPort => Node::new(queued.id, queued.ip, 30303, 40404),
            _ => Node::new(queued.id, ip("8.8.0.77"), 30304, 30303),
        };
        if change == Change::UnbondedEndpoint {
            lab.arrive(&now);
        } else {
            lab.commit(&now);
            lab.add(&now);
        }
        assert_eq!(lab.bucket(DIST, Bucket::waiting), slice::from_ref(&now));
        lab.conn.release(dead);
        lab.tails_settled().await;

        assert_eq!(lab.entry(entries[0].id), None);
        assert!(lab.waiting(DIST).is_empty());
        if change == Change::UnbondedEndpoint {
            assert_eq!(lab.entry(now.id), None);
            assert_eq!(lab.ids(DIST).len(), BUCKET_SIZE - 1);
        } else {
            assert_eq!(lab.ids(DIST)[0], now.id);
            assert_eq!(lab.entry(now.id), Some(now), "{change:?}");
            assert_eq!(lab.ids(DIST).len(), BUCKET_SIZE);
        }
        lab.close().await;
    }
}

/// Port of `TestDiscoveryV4TailRefreshedDuringProbeIsNotEvicted`.
#[tokio::test]
async fn peer_heard_from_during_its_probe_stays() {
    let lab = Lab::new().await;
    let entries = lab.fill(DIST, BUCKET_SIZE, "198.51.100");
    let tail = entries[0].udp_addr();
    lab.conn.hold(tail);
    let newcomer = lab.verified(DIST, "8.8.0.1:30303");
    lab.add(&newcomer);
    lab.probe_of(tail).await;
    for n in &entries {
        lab.add(n);
    }
    let before = lab.ids(DIST);
    assert_eq!(lab.last(DIST), entries[0].id);
    lab.conn.release(tail);
    lab.tails_settled().await;
    assert_eq!(lab.ids(DIST), before);
    assert_eq!(lab.waiting(DIST), [newcomer.id]);
    lab.close().await;
}

/// Port of `TestDiscoveryV4InboundPingAtFullBucketDoesNotBlockReadLoop`: the loop that receives a
/// newcomer's PING also has to receive the PONG of the entry pinged because of it.
#[tokio::test]
async fn read_loop_runs_while_a_tail_is_probed() {
    let lab = Lab::new().await;
    let peers = lab.fill_live(DIST).await;
    let tail = &peers[0];
    lab.conn.hold(tail.addr);
    let mut newcomers = Vec::new();
    for i in 1..=2 {
        let newcomer = lab.peer_in(DIST, &format!("8.8.0.{i}:30303"));
        lab.commit(&newcomer.node(30303));
        let ping = lab.ping(&newcomer, 30303);
        lab.conn
            .push(Ok((newcomer.addr, sign(&newcomer, PING_PACKET, &ping))));
        while lab.conn.sent().await.to != newcomer.addr {}
        assert_eq!(lab.conn.types_to(newcomer.addr), [PONG_PACKET]);
        newcomers.push(newcomer);
        assert_eq!(lab.waiting(DIST), ids(&newcomers));
        assert_eq!(lab.tail_probes(), 1);
    }
    lab.conn.release(tail.addr);
    lab.tails_settled().await;
    lab.assert_members(DIST, &ids(&peers));
    assert_eq!(lab.ids(DIST)[0], tail.id());
    assert_eq!(lab.waiting(DIST), ids(&newcomers));
    lab.close().await;
}

/// Port of `TestDiscoveryV4CachedBondDoesNotRotateDeadTail`.
#[tokio::test]
async fn only_an_answer_moves_an_entry_to_the_front() {
    let lab = Lab::new().await;
    let peer = lab.peer_in(DIST, "8.8.8.8:30303");
    lab.commit(&peer.node(30303));
    lab.add(&peer.node(30303));
    lab.fill(DIST, BUCKET_SIZE - 1, "198.51.100");
    let bond = lab.tab.bond(&peer.node(30303)).await.unwrap();
    assert!(!bond.2);
    assert_eq!(lab.last(DIST), peer.id());
    let silent = find(&lab, &peer.node(30303)).await.unwrap();
    assert_eq!(silent, Err(DiscoverError::Timeout));
    assert_eq!(lab.last(DIST), peer.id());
    assert_eq!(lab.conn.count(PING_PACKET), 0);

    let query = find(&lab, &peer.node(30303));
    lab.wait_for("FINDNODE", || lab.conn.count(FINDNODE_PACKET) == 2)
        .await;
    lab.neighbors_from(peer.addr, &peer, &[]).await;
    assert_eq!(query.await.unwrap(), Ok(vec![]));
    assert_eq!(lab.ids(DIST)[0], peer.id());
    lab.close().await;
}

/// Ports of `TestDiscoveryV4FindNodeLoopbackDevnetRelays` and of the poisoning guard in
/// `TestDiscoveryV4IPBoundBondCooldownBucketGuardAndOrphanExpiry`: relayed records enter the table
/// as rumours, never the store, and never at anyone's cost.
#[tokio::test]
async fn relayed_records_only_take_free_places() {
    let valid = [
        "127.0.0.2",
        "::1",
        "10.0.0.1",
        "100.64.0.1",
        "169.254.169.254",
        "fd00::1",
        "192.0.2.1",
        "2001:db8::1",
        "8.8.8.8",
        "2606:4700:4700::1111",
    ];
    let invalid = ["224.0.0.1", "255.255.255.255", "0.1.2.3", "ff02::1"];
    let query = Query::start("127.0.0.1").await;
    let records = |ips: &[&str]| -> Vec<RpcNode> {
        ips.iter().map(|ip| record(ip_wire(ip), 30303)).collect()
    };
    let (good, mut bad) = (records(&valid), records(&invalid));
    bad.push(record(ip_wire("8.8.4.4"), 0));
    query.reply(&[&good[..6], &bad].concat()).await;
    query.reply(&good[6..]).await;
    query.reply(&[]).await;
    let found = query.running.await.unwrap().unwrap();
    let lab = &query.lab;
    let found: Vec<NodeId> = found.iter().map(|n| n.id).collect();
    assert_eq!(found, good.iter().map(|n| n.id).collect::<Vec<_>>());
    for n in &good {
        assert!(lab.entry(n.id).is_some());
        assert_eq!(lab.tab.db.node(n.id), None);
        let dist = lab.distance(n.id);
        assert!(lab.bucket(dist, Bucket::rumours).contains(&n.id));
    }
    assert!(bad.iter().all(|n| lab.entry(n.id).is_none()));

    // They stay out of a full bucket, and do not wait for a place either.
    let relay = Peer::new("8.8.4.4:30303");
    lab.commit(&relay.node(30303));
    let missing = BUCKET_SIZE - lab.ids(DIST).len();
    lab.fill(DIST, missing, "198.51.100");
    let before = lab.ids(DIST);
    let sybils: Vec<RpcNode> = (1..=BUCKET_SIZE)
        .map(|i| node_to_rpc(&lab.peer_in(DIST, &format!("8.20.{i}.1:30303")).node(1)))
        .collect();
    let running = find(lab, &relay.node(30303));
    lab.wait_for("FINDNODE", || lab.conn.count(FINDNODE_PACKET) == 2)
        .await;
    for part in sybils.chunks(MAX_NEIGHBORS) {
        lab.neighbors_from(relay.addr, &relay, part).await;
    }
    assert_eq!(running.await.unwrap().unwrap().len(), BUCKET_SIZE);
    if lab.distance(relay.id()) != DIST {
        assert_eq!(lab.ids(DIST), before);
    }
    assert!(sybils.iter().all(|n| lab.entry(n.id).is_none()));
    assert_eq!(lab.conn.count(PING_PACKET), 0);
    query.lab.close().await;
}

/// Port of `TestDiscoveryV4TailProbeBondRefreshStaysIndexed`: a probe's PONG is recorded like any
/// other, so the store's hourly run finds it, and brings back an identity the store had dropped.
#[tokio::test]
async fn answered_probe_renews_the_bond_in_the_store() {
    let lab = Lab::new().await;
    let peers = lab.fill_live(DIST).await;
    let [first, second] = [&peers[0], &peers[1]].map(|p| p.node(30303));
    let old = lab.tab.db.bond_generation(first.id);
    Bonds::Expired.apply(&lab, &peers);
    let expire = || lab.tab.db.expire_nodes(BOND_EXPIRATION, &HashSet::new());

    lab.add(&lab.verified(DIST, "8.8.0.1:30303"));
    lab.tails_settled().await;
    assert!(lab.bonded(&first));
    assert!(lab.tab.db.bond_generation(first.id) > old);
    assert_eq!(lab.tab.db.len(), BUCKET_SIZE + 1);
    lab.clock.advance(EXPIRE_INTERVAL);
    assert_eq!(expire(), BUCKET_SIZE - 1);
    assert!(lab.bonded(&first));

    assert_eq!(lab.tab.db.node(second.id), None);
    lab.add(&lab.verified(DIST, "8.8.0.2:30303"));
    lab.tails_settled().await;
    lab.assert_endpoint(&second, "admitted again");
    assert_eq!(lab.tab.db.len(), 4);
    lab.clock.advance(BOND_EXPIRATION + Duration::from_secs(1));
    assert_eq!((expire(), lab.tab.db.len()), (4, 0));
    lab.close().await;
}

/// Port of `TestDiscoveryV4TailProbeAnsweredButUnrecordedKeepsTail`.
#[tokio::test]
async fn answer_the_store_cannot_record_still_counts() {
    let lab = Lab::new().await;
    let peers = lab.fill_live(DIST).await;
    Bonds::Deleted.apply(&lab, &peers);
    let tail = &peers[0];
    lab.conn.hold(tail.addr);
    lab.add(&lab.verified(DIST, "8.8.0.1:30303"));
    lab.probe_of(tail.addr).await;
    lab.tab.db.close();
    lab.conn.release(tail.addr);
    lab.tails_settled().await;
    lab.assert_members(DIST, &ids(&peers));
    assert_eq!(lab.ids(DIST)[0], tail.id());
    assert_eq!(lab.tab.db.bond_generation(tail.id()), 0);
    lab.close().await;
}

/// Port of `TestDiscoveryV4TailProbeBoundedConcurrencyAndCleanShutdown`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tail_probes_are_bounded_and_end_on_close() {
    for (free_slots, running) in [(MAX_TAIL_PROBES, 2), (1, 1)] {
        let lab = Lab::new().await;
        let dists = [DIST, DIST - 1];
        let entries = dists.map(|dist| {
            let entries = lab.fill(dist, BUCKET_SIZE, &format!("198.51.{}", dist - 200));
            lab.conn.hold(entries[0].udp_addr());
            lab.ids(dist)
        });
        let slots = Arc::clone(&lab.tab.tail_probe_slots);
        let taken = slots.try_acquire_many_owned((MAX_TAIL_PROBES - free_slots) as u32);
        let newcomers: Vec<Node> = (0..32)
            .map(|i| lab.verified(dists[i % 2], &format!("8.8.0.{i}:30303")))
            .collect();
        let lab = Arc::new(lab);
        let mut adding = tokio::task::JoinSet::new();
        for chunk in newcomers.chunks(4) {
            let (lab, chunk) = (Arc::clone(&lab), chunk.to_vec());
            adding.spawn(async move { chunk.iter().for_each(|n| lab.arrive(n)) });
        }
        while let Some(added) = adding.join_next().await {
            added.unwrap();
        }
        let probing = |dist: &usize| lab.bucket(*dist, Bucket::is_probing);
        assert_eq!(dists.iter().filter(|d| probing(d)).count(), running);
        assert_eq!(lab.tail_probes(), MAX_TAIL_PROBES - free_slots + running);
        for _ in 0..running {
            lab.conn.sent().await;
        }
        drop(taken);

        // Closing ends them, and is no evidence against anyone.
        let closed = tokio::time::timeout(PATIENCE, lab.tab.close()).await;
        closed.expect("close did not finish");
        lab.arrive(&newcomers[0]);
        assert_eq!(lab.tail_probes(), 0);
        assert_eq!(lab.conn.count(PING_PACKET), running);
        for (dist, entries) in dists.iter().zip(&entries) {
            assert_eq!(&lab.ids(*dist), entries);
            assert_eq!(lab.waiting(*dist).len(), MAX_REPLACEMENTS);
            assert!(!probing(dist));
        }
    }
}

/// Port of `TestDiscoveryV4TailProbeStopRacingAddNode`: once `close` returned, no probe is running
/// or reserved, whatever arrives meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_races_with_arriving_newcomers() {
    for _ in 0..12 {
        let lab = Lab::new().await;
        // A PING that cannot be sent changes nothing, so nearly every arrival starts a new probe.
        let tail = lab.fill(DIST, BUCKET_SIZE, "198.51.100").swap_remove(0);
        lab.conn.fail_sends_to(tail.udp_addr());
        let newcomers: Vec<Node> = (0..4)
            .map(|i| lab.verified(DIST, &format!("8.8.0.{i}:30303")))
            .collect();
        let lab = Arc::new(lab);
        let stop = CancellationToken::new();
        let mut adding = tokio::task::JoinSet::new();
        for n in newcomers {
            let (lab, stop) = (Arc::clone(&lab), stop.clone());
            adding.spawn(async move {
                while !stop.is_cancelled() {
                    lab.arrive(&n);
                    tokio::task::yield_now().await;
                }
            });
        }
        lab.wait_for("tail probes", || lab.conn.count(PING_PACKET) >= 32)
            .await;
        let closed = tokio::time::timeout(PATIENCE, lab.tab.close()).await;
        closed.expect("close did not finish");
        let quiet = || {
            assert_eq!(lab.tail_probes(), 0);
            assert_eq!(lab.tab.tasks.running.count.load(Ordering::Acquire), 0);
            assert!(!lab.bucket(DIST, Bucket::is_probing));
            lab.conn.count(PING_PACKET)
        };
        let sent = quiet();
        tokio::time::sleep(Duration::from_millis(5)).await;
        stop.cancel();
        while let Some(added) = adding.join_next().await {
            added.unwrap();
        }
        assert_eq!(quiet(), sent);
    }
}
