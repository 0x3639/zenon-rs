//! The peers of the last minutes (go-zenon-v1 `recentPeers`, `internal/p2p/legacy/server.go`).
//!
//! When the network switches to libp2p, those who switch first hang up. Their peers have to know
//! them a little longer to find them again.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::discover::{Node, NodeId};

const MAX_RECENT_PEERS: usize = 64;

/// Peers by ID, each with its address and when it was last known to be connected.
#[derive(Default)]
pub(crate) struct RecentPeers(HashMap<NodeId, (Node, Instant)>);

impl RecentPeers {
    /// Adds or renews a peer. The oldest one makes room for it.
    pub(crate) fn record(&mut self, peer: Node, now: Instant) {
        if self.0.len() >= MAX_RECENT_PEERS && !self.0.contains_key(&peer.id) {
            let oldest = self.0.iter().min_by_key(|(_, (_, seen))| *seen);
            if let Some(id) = oldest.map(|(id, _)| *id) {
                self.0.remove(&id);
            }
        }
        self.0.insert(peer.id, (peer, now));
    }

    pub(crate) fn forget(&mut self, id: NodeId) {
        self.0.remove(&id);
    }

    /// The peers that were connected no longer than `max_age` ago.
    pub(crate) fn within(&self, max_age: Duration, now: Instant) -> impl Iterator<Item = &Node> {
        let recent = move |seen: Instant| now.saturating_duration_since(seen) <= max_age;
        let peers = self.0.values().filter(move |(_, seen)| recent(*seen));
        peers.map(|(peer, _)| peer)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn peer(n: u8, port: u16) -> Node {
        Node::new(NodeId([n; 64]), Ipv4Addr::LOCALHOST.into(), port, port)
    }

    #[test]
    fn peers_are_known_for_a_while() {
        let (mut peers, start) = (RecentPeers::default(), Instant::now());
        let age = Duration::from_secs(120);
        let later = |seconds| start + Duration::from_secs(seconds);
        let known = |peers: &RecentPeers, now| {
            let mut ports: Vec<u16> = peers.within(age, now).map(|p| p.tcp).collect();
            ports.sort_unstable();
            ports
        };
        peers.record(peer(1, 1), start);
        peers.record(peer(2, 2), later(60));
        assert_eq!(known(&peers, later(120)), [1, 2]);
        let just_over = later(120) + Duration::from_nanos(1);
        assert_eq!(known(&peers, just_over), [2]);

        // A new session replaces the entry.
        peers.record(peer(1, 11), later(61));
        assert_eq!(known(&peers, just_over), [2, 11]);
        peers.forget(NodeId([1; 64]));
        assert_eq!(known(&peers, just_over), [2]);
    }

    #[test]
    fn the_oldest_peer_makes_room() {
        let (mut peers, start) = (RecentPeers::default(), Instant::now());
        for n in 0..MAX_RECENT_PEERS as u8 {
            // The later the number, the older the entry.
            let seen = start + Duration::from_secs(200 - u64::from(n));
            peers.record(peer(n, 1), seen);
        }
        let now = start + Duration::from_secs(200);
        let has = |peers: &RecentPeers, n| {
            let mut known = peers.within(Duration::from_secs(200), now);
            known.any(|p| p.id == NodeId([n; 64]))
        };
        let oldest = MAX_RECENT_PEERS as u8 - 1;
        // Renewing an entry needs no room.
        peers.record(peer(7, 2), now);
        assert!(has(&peers, oldest));
        peers.record(peer(200, 1), now);
        assert_eq!(peers.0.len(), MAX_RECENT_PEERS);
        assert!(!has(&peers, oldest) && has(&peers, oldest - 1) && has(&peers, 200));
    }
}
