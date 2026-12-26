//! How many peers to look for, and how long to leave a node alone after a failure (go-zenon-v1
//! `internal/p2p/legacy/server.go`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::config::{DEFAULT_MIN_CONNECTED_PEERS, DEFAULT_MIN_PEERS};
use crate::discover::NodeId;
use crate::peer_error::DiscReason;

/// How often the server looks for peers.
pub const DIAL_INTERVAL: Duration = Duration::from_secs(5);
/// Bounds how long a TCP connection may take to come up.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds the outbound connections. One counts from the dial to the end of its session.
pub const MAX_ACTIVE_DIALS: usize = 16;

const BACKOFF_BASE: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const MAX_TRACKED_FAILURES: usize = 2048;

/// The number of peers, inbound ones included, at which the server stops looking for more.
/// Unless the configuration asks for fewer than usual, that is
/// [`DEFAULT_MIN_CONNECTED_PEERS`], so that there are several peers to sync from.
pub(crate) fn wanted_peers(min_peers: usize, max_peers: usize) -> usize {
    let wanted = min_peers.min(max_peers);
    if min_peers >= DEFAULT_MIN_PEERS && max_peers >= DEFAULT_MIN_CONNECTED_PEERS {
        wanted.max(DEFAULT_MIN_CONNECTED_PEERS)
    } else {
        wanted
    }
}

/// The pause after `failures` in a row: 5, 10, 20, 40, then 60 seconds.
fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(4);
    (BACKOFF_BASE * (1 << doublings)).min(BACKOFF_MAX)
}

/// Whether a session that ended with `reason`, whichever side gave it, would end like that again.
pub(crate) fn will_recur(reason: DiscReason) -> bool {
    matches!(
        reason,
        DiscReason::PROTOCOL_ERROR
            | DiscReason::USELESS_PEER
            | DiscReason::TOO_MANY_PEERS
            | DiscReason::INCOMPATIBLE_VERSION
            | DiscReason::INVALID_IDENTITY
            | DiscReason::UNEXPECTED_IDENTITY
    )
}

struct Failures {
    count: u32,
    retry_at: Instant,
}

/// The dials under way and the nodes that failed lately.
#[derive(Default)]
pub(crate) struct Dials {
    running: HashSet<NodeId>,
    failed: HashMap<NodeId, Failures>,
}

impl Dials {
    /// The number of dials that have neither led to an admitted peer nor failed yet.
    pub(crate) fn running(&self) -> usize {
        self.running.len()
    }

    /// Claims the dial of `id`. Fails if one is under way or, unless `forced`, while `id` is to be
    /// left alone.
    pub(crate) fn start(&mut self, id: NodeId, now: Instant, forced: bool) -> bool {
        let resting = |f: &Failures| now < f.retry_at;
        if !forced && self.failed.get(&id).is_some_and(resting) {
            return false;
        }
        self.running.insert(id)
    }

    /// Gives up a claimed dial that was never made.
    pub(crate) fn abandon(&mut self, id: NodeId) {
        self.running.remove(&id);
    }

    /// `id` was admitted as a peer, whichever side dialed.
    pub(crate) fn admitted(&mut self, id: NodeId) {
        self.running.remove(&id);
        self.failed.remove(&id);
    }

    /// The dial of `id` failed, or its session ended for a reason that will not go away soon.
    pub(crate) fn failed(&mut self, id: NodeId, now: Instant) {
        self.running.remove(&id);
        if self.failed.len() >= MAX_TRACKED_FAILURES && !self.failed.contains_key(&id) {
            self.forget_one(now);
        }
        let failures = self.failed.entry(id).or_insert(Failures {
            count: 0,
            retry_at: now,
        });
        failures.count = failures.count.saturating_add(1);
        failures.retry_at = now + backoff(failures.count);
    }

    /// Drops a node that may be dialed again, or else any.
    fn forget_one(&mut self, now: Instant) {
        let over = |f: &Failures| now >= f.retry_at;
        let victim = self.failed.iter().find(|(_, f)| over(f));
        let victim = victim.or_else(|| self.failed.iter().next());
        if let Some(id) = victim.map(|(id, _)| *id) {
            self.failed.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> NodeId {
        let mut id = NodeId::ZERO;
        id.0[..8].copy_from_slice(&n.to_be_bytes());
        id
    }

    /// The rule at the top of Go `maintainPeersOnce`.
    #[test]
    fn wanted_peers_follow_the_configuration() {
        for (min, max, want) in [
            (8, 60, 16),
            (8, 16, 16),
            (8, 15, 8),
            (7, 60, 7),
            (20, 60, 20),
            (20, 17, 17),
            (8, 1, 1),
        ] {
            assert_eq!(wanted_peers(min, max), want, "min {min}, max {max}");
        }
    }

    /// The figures are those of Go `TestLegacyServerOutboundSlotReservationAndPerIPCap`.
    #[test]
    fn a_node_rests_longer_after_each_failure() {
        let start = Instant::now();
        let mut now = start;
        let mut dials = Dials::default();
        for secs in [5, 10, 20, 40, 60, 60, 60] {
            assert!(dials.start(id(1), now, false));
            assert!(!dials.start(id(1), now, true), "dialed twice");
            assert_eq!(dials.running(), 1);
            dials.failed(id(1), now);
            assert_eq!(dials.running(), 0);
            let rest = Duration::from_secs(secs);
            assert!(!dials.start(id(1), now + rest - Duration::from_nanos(1), false));
            assert!(dials.start(id(2), now, false), "another node");
            dials.abandon(id(2));
            now += rest;
        }
        assert!(dials.start(id(1), start, true), "a forced dial never waits");
        dials.admitted(id(1));
        assert_eq!(dials.running(), 0);
        dials.failed(id(1), start);
        assert!(dials.start(id(1), start + Duration::from_secs(5), false));
    }

    #[test]
    fn the_number_of_remembered_failures_is_bounded() {
        let start = Instant::now();
        let later = start + Duration::from_secs(5);
        let mut dials = Dials::default();
        let resting = |dials: &Dials, n: u64| dials.failed.contains_key(&id(n));
        dials.failed(id(0), start);
        for n in 1..MAX_TRACKED_FAILURES as u64 {
            dials.failed(id(n), later);
        }
        dials.failed(id(1), later);
        assert!(resting(&dials, 0), "a known node needs no room");
        // Only the first may be dialed again by now.
        dials.failed(id(5000), later);
        assert!(!resting(&dials, 0));
        dials.failed(id(5001), later);
        assert!(resting(&dials, 5000) || resting(&dials, 5001));
        assert_eq!(dials.failed.len(), MAX_TRACKED_FAILURES);
    }
}
