//! Short-lived, bounded per-identity records of the discovery protocol: when an identity was
//! last pinged, the TCP port it last signed, and its FINDNODE budget.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::node::{Node, NodeId};
use super::udp::{EXPIRATION, RESP_TIMEOUT};

/// Most identities one kind of record is kept for.
pub(crate) const MAX_TRACKED: usize = 1024;
/// FINDNODE requests answered back to back, and the time that earns one more.
pub(crate) const FINDNODE_BURST: u32 = 8;
pub(crate) const FINDNODE_COOLDOWN: Duration = Duration::from_millis(125);

/// The latest record per identity. A new identity displaces the oldest record of a full tracker.
struct Tracker<T>(HashMap<NodeId, (Instant, T)>);

impl<T> Default for Tracker<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> Tracker<T> {
    fn put(&mut self, id: NodeId, at: Instant, record: T) {
        if self.0.len() >= MAX_TRACKED && !self.0.contains_key(&id) {
            let oldest = self.0.iter().min_by_key(|(_, (at, _))| *at);
            if let Some(oldest) = oldest.map(|(id, _)| *id) {
                self.0.remove(&oldest);
            }
        }
        self.0.insert(id, (at, record));
    }

    /// Returns the record for `id` if it is younger than `max_age`.
    fn recent(&self, id: NodeId, now: Instant, max_age: Duration) -> Option<&T> {
        let (at, record) = self.0.get(&id)?;
        (now.checked_duration_since(*at)? < max_age).then_some(record)
    }
}

/// A token bucket: `tokens` requests may be answered now, `saved` counts towards the next one.
#[derive(Clone, Copy)]
struct Budget {
    tokens: u32,
    saved: Duration,
}

impl Budget {
    const FULL: Self = Self {
        tokens: FINDNODE_BURST,
        saved: Duration::ZERO,
    };

    fn refill(self, elapsed: Duration) -> Self {
        let saved = (self.saved + elapsed).as_nanos();
        let cooldown = FINDNODE_COOLDOWN.as_nanos();
        let tokens = u128::from(self.tokens) + saved / cooldown;
        if tokens >= u128::from(FINDNODE_BURST) {
            return Self::FULL;
        }
        Self {
            tokens: tokens as u32,
            saved: Duration::from_nanos((saved % cooldown) as u64),
        }
    }
}

#[derive(Default)]
pub(crate) struct Throttle {
    pings: Tracker<()>,
    tcp_claims: Tracker<(SocketAddr, u16)>,
    findnodes: Tracker<Budget>,
}

impl Throttle {
    /// Notes a PING to `id`, which the identity store does not know.
    pub(crate) fn note_ping(&mut self, id: NodeId, now: Instant) {
        self.pings.put(id, now, ());
    }

    /// Admits a probe of `id` unless a PING to it may still be answered.
    pub(crate) fn admit_probe(&mut self, id: NodeId, now: Instant) -> bool {
        if self.pings.recent(id, now, RESP_TIMEOUT).is_some() {
            return false;
        }
        self.note_ping(id, now);
        true
    }

    /// Forgets the PING to `id` once the bond it earned is recorded.
    pub(crate) fn clear_ping(&mut self, id: NodeId) {
        self.pings.0.remove(&id);
    }

    /// Notes the TCP port `sender` signed in a PING from its UDP endpoint. Such a PING can
    /// overtake the bond our own PING to that endpoint is about to record, when the probe it
    /// would start is refused by [`admit_probe`](Self::admit_probe) for that very PING. So the
    /// claim is noted before the bond is read, and read again after a bond is recorded.
    pub(crate) fn note_tcp_claim(&mut self, sender: &Node, now: Instant) {
        self.tcp_claims
            .put(sender.id, now, (sender.udp_addr(), sender.tcp));
    }

    /// Returns the TCP port `peer`'s identity signed from `peer`'s UDP endpoint within a PING's
    /// lifetime.
    pub(crate) fn claimed_tcp(&self, peer: &Node, now: Instant) -> Option<u16> {
        let &(from, tcp) = self.tcp_claims.recent(peer.id, now, EXPIRATION)?;
        (from == peer.udp_addr()).then_some(tcp)
    }

    /// Spends one of `id`'s FINDNODE tokens; `false` if none is left.
    pub(crate) fn admit_findnode(&mut self, id: NodeId, now: Instant) -> bool {
        let (last, mut budget) = match self.findnodes.0.get(&id) {
            Some(&(last, budget)) => (
                last.max(now),
                budget.refill(now.saturating_duration_since(last)),
            ),
            None => (now, Budget::FULL),
        };
        let admitted = budget.tokens > 0;
        budget.tokens = budget.tokens.saturating_sub(1);
        self.findnodes.put(id, last, budget);
        admitted
    }

    /// Number of records of each kind: PINGs, TCP claims, FINDNODE budgets.
    #[cfg(test)]
    pub(crate) fn sizes(&self) -> [usize; 3] {
        [
            self.pings.0.len(),
            self.tcp_claims.0.len(),
            self.findnodes.0.len(),
        ]
    }

    #[cfg(test)]
    pub(crate) fn ping_noted(&self, id: NodeId) -> bool {
        self.pings.0.contains_key(&id)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn id(i: usize) -> NodeId {
        let mut id = [0; 64];
        id[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
        NodeId(id)
    }

    fn node(i: usize, udp: u16, tcp: u16) -> Node {
        Node::new(id(i), IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), udp, tcp)
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn records_are_bounded_and_the_oldest_goes_first() {
        let start = Instant::now();
        let mut t = Throttle::default();
        for i in 0..MAX_TRACKED + 5 {
            let now = start + MS * i as u32;
            assert!(t.admit_probe(id(i), now));
            t.note_tcp_claim(&node(i, 30303, 1), now);
            assert!(t.admit_findnode(id(i), now));
        }
        assert_eq!(t.sizes(), [MAX_TRACKED; 3]);
        for i in 0..5 {
            assert!(!t.ping_noted(id(i)));
            assert!(!t.tcp_claims.0.contains_key(&id(i)));
            assert!(!t.findnodes.0.contains_key(&id(i)));
        }
        assert!(t.ping_noted(id(5)));

        // A known identity is updated in place, and becomes the newest.
        let now = start + MS * 5000;
        t.note_ping(id(5), now);
        t.note_ping(id(9999), now + MS);
        assert_eq!(t.sizes()[0], MAX_TRACKED);
        assert!(t.ping_noted(id(5)) && !t.ping_noted(id(6)));
    }

    #[test]
    fn probes_wait_for_the_answer_to_the_last_ping() {
        let start = Instant::now();
        let mut t = Throttle::default();
        assert!(t.admit_probe(id(0), start));
        assert!(!t.admit_probe(id(0), start + RESP_TIMEOUT - MS));
        assert!(t.admit_probe(id(1), start));
        assert!(t.admit_probe(id(0), start + RESP_TIMEOUT));
        t.clear_ping(id(0));
        assert!(t.admit_probe(id(0), start + RESP_TIMEOUT));
    }

    #[test]
    fn tcp_claims_belong_to_one_endpoint_for_a_packet_lifetime() {
        let start = Instant::now();
        let mut t = Throttle::default();
        t.note_tcp_claim(&node(0, 30303, 40404), start);
        let at = |t: &Throttle, udp, age| t.claimed_tcp(&node(0, udp, 1), start + age);
        assert_eq!(at(&t, 30303, EXPIRATION - MS), Some(40404));
        assert_eq!(at(&t, 30303, EXPIRATION), None);
        assert_eq!(at(&t, 30304, Duration::ZERO), None);
        assert_eq!(t.claimed_tcp(&node(1, 30303, 1), start), None);
    }

    /// The refill arithmetic of Go `allowFindNodeReply`.
    #[test]
    fn findnode_budget_bursts_then_refills() {
        let mut now = Instant::now();
        let mut t = Throttle::default();
        for _ in 0..FINDNODE_BURST {
            assert!(t.admit_findnode(id(0), now));
        }
        assert!(!t.admit_findnode(id(0), now));
        assert!(t.admit_findnode(id(1), now), "budgets are per identity");

        // Refused requests do not lose the time saved towards the next token.
        now += FINDNODE_COOLDOWN / 2;
        assert!(!t.admit_findnode(id(0), now));
        now += FINDNODE_COOLDOWN / 2;
        assert!(t.admit_findnode(id(0), now));
        assert!(!t.admit_findnode(id(0), now));

        // A pause never saves more than one burst, nor a fraction beyond it.
        now += FINDNODE_COOLDOWN * 100 + FINDNODE_COOLDOWN / 2;
        for _ in 0..FINDNODE_BURST {
            assert!(t.admit_findnode(id(0), now));
        }
        now += FINDNODE_COOLDOWN / 2;
        assert!(!t.admit_findnode(id(0), now));
    }
}
