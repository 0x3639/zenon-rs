//! One bucket of the routing table, and who has to leave when it is full.
//!
//! A bucket holds two kinds of entries: endpoints this node verified itself, and rumours,
//! records relayed by other peers that it never verified. A full bucket gives up rumours at
//! once. A verified entry leaves only after a PING to it went unanswered; until then newcomers
//! wait as replacements. Otherwise anyone able to create enough identities could push out peers
//! that are alive.
//!
//! An entry whose bond expired is still a verified one: age says nothing about liveness.

use std::sync::Arc;

use zenon_common::rand::WyRand;

use super::node::{Node, NodeId};

pub const BUCKET_SIZE: usize = 16;
/// Bounds the verified newcomers waiting for a place in one bucket.
pub const MAX_REPLACEMENTS: usize = 10;

struct Entry {
    /// Never changed in place, so a task that holds a pointer can tell whether the entry was
    /// refreshed meanwhile.
    node: Arc<Node>,
    rumour: bool,
}

/// A Kademlia bucket.
#[derive(Default)]
pub(super) struct Bucket {
    /// Most recently active first.
    entries: Vec<Entry>,
    /// Oldest first.
    replacements: Vec<Arc<Node>>,
    /// The newcomer for which the last entry is being pinged now.
    probing_for: Option<NodeId>,
}

impl Bucket {
    pub(super) fn nodes(&self) -> impl Iterator<Item = &Arc<Node>> {
        self.entries.iter().map(|e| &e.node)
    }

    /// Whether `node` is still an entry, neither refreshed nor removed.
    pub(super) fn holds(&self, node: &Arc<Node>) -> bool {
        self.nodes().any(|n| Arc::ptr_eq(n, node))
    }

    /// Moves the verified endpoint `n` to the front, in place of its identity's entry, a free
    /// place, or the last rumour. If there is none of these, `n` is queued as a replacement.
    /// Reports whether it is queued.
    pub(super) fn upsert(&mut self, n: Arc<Node>) -> bool {
        let known = self.nodes().position(|e| e.id == n.id);
        let full = self.entries.len() >= BUCKET_SIZE;
        let leaves = known.or_else(|| self.entries.iter().rposition(|e| full && e.rumour));
        match leaves {
            Some(i) => drop(self.entries.remove(i)),
            None if full => return self.queue(n),
            None => {}
        }
        self.replacements.retain(|r| r.id != n.id);
        self.push_front(n);
        false
    }

    fn push_front(&mut self, node: Arc<Node>) {
        let rumour = false;
        self.entries.insert(0, Entry { node, rumour });
    }

    /// A known identity keeps its place with the new endpoint. When the list is full, only its
    /// newest member makes way, so a burst of newcomers cannot flush the others; and not even
    /// that one while a probe runs on its behalf.
    fn queue(&mut self, n: Arc<Node>) -> bool {
        if let Some(known) = self.replacements.iter_mut().find(|r| r.id == n.id) {
            *known = n;
        } else if self.replacements.len() < MAX_REPLACEMENTS {
            self.replacements.push(n);
        } else {
            let newest = &mut self.replacements[MAX_REPLACEMENTS - 1];
            if self.probing_for == Some(newest.id) {
                return false;
            }
            *newest = n;
        }
        true
    }

    /// Appends `n` if there is a free place, nothing waits for it, and `n`'s identity has none.
    pub(super) fn append(&mut self, n: &Node, rumour: bool) {
        if self.entries.len() < BUCKET_SIZE
            && self.replacements.is_empty()
            && self.nodes().all(|e| e.id != n.id)
        {
            let node = Arc::new(n.clone());
            self.entries.push(Entry { node, rumour });
        }
    }

    /// The entry to ping for a queued newcomer: the last one of a full bucket, unless it is
    /// being pinged already.
    pub(super) fn probe_target(&self) -> Option<&Arc<Node>> {
        let last = self.entries.get(BUCKET_SIZE - 1)?;
        self.probing_for.is_none().then_some(&last.node)
    }

    pub(super) fn probe_started(&mut self, newcomer: NodeId) {
        self.probing_for = Some(newcomer);
    }

    pub(super) fn probe_ended(&mut self) {
        self.probing_for = None;
    }

    /// Moves the entry of a peer that answered to the front, as the entry is now.
    pub(super) fn move_to_front(&mut self, id: NodeId) {
        let at = self.nodes().position(|e| e.id == id);
        if let Some(i) = at {
            self.entries[..=i].rotate_right(1);
        }
    }

    /// Evicts `dead`, which did not answer, and moves a replacement that still holds a bond into
    /// its place. An entry refreshed meanwhile stays.
    ///
    /// The replacement is picked at random, so arriving at the right time does not win the place.
    /// Those without a bond are dropped.
    pub(super) fn replace(&mut self, dead: &Arc<Node>, bonded: impl Fn(&Node) -> bool) {
        let Some(i) = self.nodes().position(|e| Arc::ptr_eq(e, dead)) else {
            return;
        };
        self.entries.remove(i);
        let mut rng = WyRand::from_entropy();
        while !self.replacements.is_empty() {
            let pick = rng.next_usize(self.replacements.len());
            let candidate = self.replacements.remove(pick);
            if bonded(&candidate) {
                return self.push_front(candidate);
            }
        }
    }
}

#[cfg(test)]
impl Bucket {
    pub(super) fn ids(&self) -> Vec<NodeId> {
        self.nodes().map(|n| n.id).collect()
    }

    pub(super) fn rumours(&self) -> Vec<NodeId> {
        let rumours = self.entries.iter().filter(|e| e.rumour);
        rumours.map(|e| e.node.id).collect()
    }

    pub(super) fn waiting(&self) -> Vec<Node> {
        self.replacements.iter().map(|n| (**n).clone()).collect()
    }

    pub(super) fn is_probing(&self) -> bool {
        self.probing_for.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{addr, random_id};
    use super::*;

    fn node(ip: &str) -> Node {
        let at = addr(&format!("{ip}:30303"));
        Node::new(random_id(), at.ip(), at.port(), at.port())
    }

    fn nodes(net: &str, n: usize) -> Vec<Node> {
        (1..=n).map(|i| node(&format!("{net}.{i}"))).collect()
    }

    fn ids(nodes: &[Node]) -> Vec<NodeId> {
        nodes.iter().map(|n| n.id).collect()
    }

    /// A bucket full of verified entries, and those from last to first.
    fn full() -> (Bucket, Vec<Node>) {
        let entries = nodes("198.51.100", BUCKET_SIZE);
        let mut b = Bucket::default();
        for n in &entries {
            assert!(!b.upsert(Arc::new(n.clone())));
        }
        assert_eq!(b.entries[BUCKET_SIZE - 1].node.id, entries[0].id);
        (b, entries)
    }

    /// Port of `TestDiscoveryV4FullBucketReplacementBurstKeepsOlderReplacements`.
    #[test]
    fn burst_of_newcomers_keeps_older_replacements() {
        let (mut b, entries) = full();
        let honest = nodes("192.0.2", MAX_REPLACEMENTS);
        let sybils = nodes("198.18.0", MAX_REPLACEMENTS);
        for n in honest.iter().chain(&sybils) {
            assert!(b.upsert(Arc::new(n.clone())));
        }
        // One that comes back keeps its place, with its record as it is now.
        let again = Node::new(honest[3].id, honest[3].ip, 30304, 40001);
        assert!(b.upsert(Arc::new(again.clone())));

        let mut want = honest;
        want[3] = again;
        want[MAX_REPLACEMENTS - 1] = sybils[MAX_REPLACEMENTS - 1].clone();
        assert_eq!(b.waiting(), want);

        // The newcomer a probe runs for is not displaced, and one it shuts out starts none.
        b.probe_started(want[MAX_REPLACEMENTS - 1].id);
        for n in &sybils[..3] {
            assert!(!b.upsert(Arc::new(n.clone())));
        }
        assert_eq!(b.waiting(), want);
        assert_eq!(b.ids().len(), entries.len());
    }

    /// Port of `TestDiscoveryV4BucketCandidatePrecedenceAndPrivateCopies`.
    #[test]
    fn waiting_replacements_precede_candidates() {
        let mut b = Bucket::default();
        let entries = nodes("198.51.100", BUCKET_SIZE - 2);
        for n in &entries {
            b.upsert(Arc::new(n.clone()));
        }
        let before = b.ids();
        let (queued, rumour, verified) = (node("8.8.0.1"), node("8.8.0.2"), node("8.8.0.3"));
        // A free place next to a queued replacement: the bucket itself avoids this state.
        assert!(b.queue(Arc::new(queued.clone())));
        b.append(&rumour, true);
        b.append(&verified, false);
        b.append(&queued, false);
        assert_eq!(b.ids(), before);

        // One that gets a place waits no longer.
        assert!(!b.upsert(Arc::new(queued.clone())));
        assert_eq!((b.ids()[0], b.waiting()), (queued.id, vec![]));
        b.entries.remove(0);
        b.append(&rumour, true);
        b.append(&verified, false);
        let mut want = before;
        want.extend([rumour.id, verified.id]);
        assert_eq!(b.ids(), want);
        assert_eq!(b.rumours(), [rumour.id]);

        // Neither a full bucket nor a known identity takes a candidate.
        b.append(&node("8.8.0.4"), true);
        b.append(&rumour, false);
        assert_eq!((b.ids(), b.rumours()), (want, vec![rumour.id]));
    }

    /// Port of the table part of `TestDiscoveryV4RumoursAreDisplacedByVerifiedPeersWithoutProbe`.
    #[test]
    fn rumours_make_way_for_verified_peers() {
        let mut b = Bucket::default();
        let rumours = nodes("192.0.2", BUCKET_SIZE);
        for n in &rumours {
            b.append(n, true);
        }
        let verified = nodes("198.51.100", BUCKET_SIZE);
        for (i, n) in verified.iter().enumerate() {
            assert!(!b.upsert(Arc::new(n.clone())));
            // The last rumour leaves, and everyone else moves back one place.
            let mut want = ids(&verified[..=i]);
            want.reverse();
            want.extend(ids(&rumours[..BUCKET_SIZE - 1 - i]));
            assert_eq!(b.ids(), want);
            assert_eq!(b.rumours(), want[i + 1..]);
        }
        assert!(b.upsert(Arc::new(node("8.8.0.1"))));

        // A rumour that is verified stops being one, wherever it is.
        let mut b = Bucket::default();
        for n in &rumours {
            b.append(n, true);
        }
        b.upsert(Arc::new(rumours[BUCKET_SIZE - 1].clone()));
        assert_eq!(b.ids()[0], rumours[BUCKET_SIZE - 1].id);
        assert_eq!(b.rumours(), ids(&rumours[..BUCKET_SIZE - 1]));
        // Answering a PING does not verify an endpoint the entry got meanwhile.
        b.move_to_front(rumours[2].id);
        assert_eq!(b.ids()[0], rumours[2].id);
        assert_eq!(b.rumours().len(), BUCKET_SIZE - 1);
    }

    #[test]
    fn only_a_full_idle_bucket_is_probed() {
        let (mut b, entries) = full();
        assert_eq!(b.probe_target().unwrap().id, entries[0].id);
        b.probe_started(entries[3].id);
        assert!(b.probe_target().is_none());
        b.probe_ended();
        assert!(b.probe_target().is_some());
        let last = Arc::clone(b.probe_target().unwrap());
        b.replace(&last, |_| true);
        assert!(b.probe_target().is_none());
    }

    /// Port of `TestDiscoveryV4DeadTailPromotesOnlyBondedReplacement`, and of the random pick.
    #[test]
    fn dead_entry_is_replaced_by_a_random_bonded_replacement() {
        let mut promoted = std::collections::HashSet::new();
        for _ in 0..64 {
            let (mut b, entries) = full();
            let waiting = nodes("192.0.2", 6);
            for n in &waiting {
                b.upsert(Arc::new(n.clone()));
            }
            let dead = Arc::clone(b.probe_target().unwrap());
            b.replace(&dead, |n| waiting[4..].contains(n));
            let ids = b.ids();
            assert_eq!(ids.len(), BUCKET_SIZE);
            assert_eq!(ids[BUCKET_SIZE - 1], entries[1].id);
            let winner = waiting.iter().position(|n| n.id == ids[0]).unwrap();
            assert!(winner >= 4);
            promoted.insert(winner);
            // Unbonded ones are dropped as they are drawn, and nobody is in both lists.
            assert!(b.waiting().len() <= 5);
            assert!(b.waiting().iter().all(|n| !ids.contains(&n.id)));
        }
        assert_eq!(promoted.len(), 2);

        // Nobody qualifies: the dead entry leaves all the same.
        let (mut b, _) = full();
        b.upsert(Arc::new(node("8.8.0.1")));
        let dead = Arc::clone(b.probe_target().unwrap());
        b.replace(&dead, |_| false);
        assert_eq!((b.ids().len(), b.waiting()), (BUCKET_SIZE - 1, vec![]));
        assert!(!b.holds(&dead));
    }
}
