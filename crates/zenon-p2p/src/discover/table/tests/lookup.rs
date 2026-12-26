//! Seeds and lookups.

use zenon_common::fs_lock::ScratchDir;

use super::*;

/// What each peer knows, by address. It answers every FINDNODE with exactly that.
type World = HashMap<SocketAddr, (Peer, Vec<RpcNode>)>;

/// Adds a peer to `world`.
fn settle_in(world: &mut World, at: &str, known: Vec<RpcNode>) -> Node {
    let peer = Peer::new(at);
    let n = peer.node(30303);
    world.insert(peer.addr, (peer, known));
    n
}

impl Lab {
    async fn with_seeds(seeds: &[&Node]) -> Self {
        Self::with(|cfg| cfg.seeds = seeds.iter().map(|&n| n.clone()).collect()).await
    }

    /// Runs `lookup` against `world`, whose peers answer PINGs too, and returns its result and the
    /// peers asked, in order.
    async fn explore<T>(
        &self,
        world: &World,
        lookup: impl Future<Output = T>,
    ) -> (T, Vec<SocketAddr>) {
        for (peer, _) in world.values() {
            self.conn.answer(peer);
        }
        tokio::pin!(lookup);
        let mut asked = Vec::new();
        loop {
            let sent = tokio::select! {
                found = &mut lookup => return (found, asked),
                sent = self.conn.sent() => sent,
            };
            // A request is repeated if its answer takes long.
            let asks = |s: &Sent| matches!(s.pkt, Packet::Findnode(_));
            if !asks(&sent) || asked.last() == Some(&sent.to) {
                continue;
            }
            asked.push(sent.to);
            // Nobody else is asked before this one answered.
            let idle = tokio::time::timeout(Duration::from_millis(5), &mut lookup).await;
            assert!(idle.is_err());
            let more = self.conn.drain();
            assert!(more.iter().all(|s| !asks(s) || s.to == sent.to));
            let (peer, known) = &world[&sent.to];
            for part in known.chunks(MAX_NEIGHBORS) {
                self.neighbors_from(peer.addr, peer, part).await;
            }
            self.neighbors_from(peer.addr, peer, &[]).await;
        }
    }
}

fn by_distance(target: NodeId, nodes: impl IntoIterator<Item = Node>) -> Vec<Node> {
    let target = keccak256(&[&target.0]);
    let mut nodes: Vec<Node> = nodes.into_iter().collect();
    nodes.sort_by(|a, b| distcmp(&target, &a.sha, &b.sha));
    nodes.dedup();
    nodes
}

/// Go `Lookup`: three rounds, each asking the three closest peers not asked yet, one at a time.
#[tokio::test]
async fn lookup_asks_three_peers_in_each_of_three_rounds() {
    let lab = Lab::new().await;
    let mut world = World::new();
    let common = settle_in(&mut world, "8.3.0.1:30303", vec![]);
    let mut all = vec![common.clone()];
    let mut table = Vec::new();
    // Each peer of the table knows two more, which know nobody, and one that they all know.
    for i in 0..20 {
        let known = [1, 2].map(|j| {
            let at = format!("8.{j}.{i}.1:30303");
            settle_in(&mut world, &at, vec![])
        });
        let relayed = known.iter().chain([&common]).map(node_to_rpc).collect();
        let n = settle_in(&mut world, &format!("8.0.{i}.1:30303"), relayed);
        lab.commit(&n);
        lab.tab.append_candidate(&n, false);
        all.extend(known);
        if lab.entry(n.id).is_some() {
            table.push(n);
        }
    }
    let target = random_id();

    let mut candidates = by_distance(target, table);
    candidates.truncate(BUCKET_SIZE);
    let mut want = Vec::new();
    for _ in 0..3 {
        let new = candidates.iter().filter(|n| !want.contains(&n.udp_addr()));
        let batch: Vec<SocketAddr> = new.take(3).map(Node::udp_addr).collect();
        for at in batch {
            let ids: Vec<NodeId> = world[&at].1.iter().map(|n| n.id).collect();
            candidates.extend(all.iter().filter(|n| ids.contains(&n.id)).cloned());
            want.push(at);
        }
        candidates = by_distance(target, candidates);
        candidates.truncate(BUCKET_SIZE);
    }

    let (found, asked) = lab.explore(&world, lab.tab.lookup(target, false)).await;
    assert_eq!(asked, want);
    assert_eq!(asked.len(), 9);
    assert_eq!(found, candidates);
    lab.close().await;
}

/// Silent peers cost their timeout but stay in the result, for the caller to dial.
#[tokio::test]
async fn lookup_goes_on_after_a_silent_peer() {
    let mut world = World::new();
    let leaf = settle_in(&mut world, "8.8.3.3:30303", vec![]);
    let seed = settle_in(&mut world, "8.8.2.2:30303", vec![node_to_rpc(&leaf)]);
    let silent = Peer::new("8.8.1.1:30303").node(30303);
    let lab = Lab::with_seeds(&[&silent, &seed]).await;
    let target = random_id();
    let (found, asked) = lab.explore(&world, lab.tab.lookup(target, false)).await;
    assert_eq!(asked, [seed.udp_addr(), leaf.udp_addr()]);
    assert_eq!(found, by_distance(target, [silent, seed, leaf]));
    lab.close().await;
}

/// The seeds are where a lookup starts when the table is empty, and only then.
#[tokio::test]
async fn lookup_starts_from_the_seeds_when_the_table_is_empty() {
    let lab = Lab::new().await;
    assert!(lab.tab.lookup(random_id(), false).await.is_empty());

    let mut world = World::new();
    let seeds = [1, 2].map(|i| settle_in(&mut world, &format!("8.8.{i}.1:30303"), vec![]));
    let lab = Lab::with(|cfg| {
        // Our own record may be among the configured seeds.
        let ourselves = Peer::new(LOCAL).node(30303);
        let id = privkey_id(&cfg.priv_key);
        cfg.seeds = vec![Node::new(id, ourselves.ip, ourselves.udp, ourselves.tcp)];
        cfg.seeds.extend_from_slice(&seeds);
    })
    .await;
    assert_eq!(lab.tab.db.len(), seeds.len());
    let target = random_id();
    let (found, asked) = lab.explore(&world, lab.tab.lookup(target, false)).await;
    assert_eq!(asked, seeds.each_ref().map(Node::udp_addr));
    assert_eq!(found, by_distance(target, seeds));

    let mut world = World::new();
    let seed = settle_in(&mut world, "8.8.1.1:30303", vec![]);
    let known = settle_in(&mut world, "8.8.2.1:30303", vec![]);
    let lab = Lab::with_seeds(&[&seed]).await;
    lab.tab.append_candidate(&known, true);
    let (found, asked) = lab
        .explore(&world, lab.tab.lookup(random_id(), false))
        .await;
    assert_eq!(
        (found, asked),
        (vec![known.clone()], vec![known.udp_addr()])
    );
    let (_, asked) = lab.explore(&world, lab.tab.lookup(random_id(), true)).await;
    assert_eq!(asked, [seed.udp_addr(), known.udp_addr()]);
    lab.close().await;
}

/// At the start both the seeds and the peers of an earlier run are used.
#[tokio::test]
async fn bootstrap_uses_seeds_and_stored_peers() {
    let mut world = World::new();
    let seed = settle_in(&mut world, "8.8.1.1:30303", vec![]);
    let stored = settle_in(&mut world, "8.8.2.1:30303", vec![]);
    let lab = Lab::with_seeds(&[&seed]).await;
    let outdated = Peer::new("8.8.3.1:30303").node(30303);
    lab.commit(&outdated);
    lab.clock.advance(BOND_EXPIRATION + Duration::from_secs(1));
    lab.commit(&stored);
    let ((), asked) = lab.explore(&world, lab.tab.bootstrap()).await;
    assert_eq!(asked, [seed.udp_addr(), stored.udp_addr()]);
    lab.assert_endpoint(&seed, "seed");
    lab.assert_endpoint(&stored, "stored peer");
    assert_eq!(lab.entry(outdated.id), None);
    lab.close().await;
}

/// Port of `TestDiscV4BondSeedCannotInheritBond`.
#[tokio::test]
async fn seed_neither_replaces_nor_inherits_a_bond() {
    let peer = Peer::new("127.0.0.1:40001");
    let seed = peer.at("127.0.0.1:40002");
    let bonded = peer.node(35995);
    // An older release recorded only the IP of a bond.
    let legacy = Peer::new("127.0.0.1:40003");
    let legacy_seed = legacy.at("127.0.0.1:40004");
    // The bonds are from an earlier run.
    let scratch = ScratchDir::new("p2p_table_seeds").unwrap();
    let path = scratch.path().to_str().unwrap();
    let clock = TestClock::new();
    let now = clock.wall();
    let db = NodeDb::open(path, clock, NodeDbLimits::default(), &[]).unwrap();
    db.commit_bond(&bonded, true, None, now).unwrap();
    db.ip_bond(legacy.id(), legacy.addr.ip(), legacy.addr.port());
    db.close();

    let lab = Lab::with(|cfg| {
        cfg.node_db_path = path.to_owned();
        cfg.seeds = vec![seed.node(35995), legacy_seed.node(35995)];
    })
    .await;
    let stored = lab.tab.db.bonded_node(peer.id(), BOND_EXPIRATION);
    assert_eq!(stored.map(|s| s.0), Some(bonded));
    assert!(!lab.bonded(&seed.node(35995)));
    assert_eq!(lab.tab.db.bonded_node(legacy.id(), BOND_EXPIRATION), None);
    for seed in [seed, legacy_seed] {
        lab.conn.answer(&seed);
        assert!(lab.tab.bond(&seed.node(35995)).await.unwrap().2);
        assert_eq!(lab.conn.types_to(seed.addr), [PING_PACKET]);
        lab.assert_endpoint(&seed.node(35995), "answered at the seed's port");
    }
    lab.close().await;
}

/// Seeds outlive both the limits of the store and its hourly run.
#[tokio::test]
async fn seeds_stay_in_the_store() {
    let seed = Peer::new("8.8.1.1:30303").node(30303);
    let lab = Lab::with(|cfg| {
        cfg.node_db_limits.max_nodes = 2;
        cfg.seeds = vec![seed.clone()];
    })
    .await;
    lab.tab.db.update_last_ping(seed.id, lab.clock.wall());
    for i in 0..4 {
        lab.clock.advance(Duration::from_secs(1));
        lab.commit(&Peer::new(&format!("9.{i}.0.1:30303")).node(30303));
    }
    assert_eq!(lab.tab.db.len(), 2);
    lab.clock.advance(BOND_EXPIRATION + Duration::from_secs(1));
    assert_eq!(lab.tab.expire_nodes(), 1);
    assert_eq!(lab.tab.db.node(seed.id), Some(seed));
    lab.close().await;
}
