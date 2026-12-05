//! Peer quarantine after a served side-chain is rejected on a consensus check
//! (`protocol/quarantine.go`).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6 HashDoS protection) on all
//! peer-keyed state.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;

use tokio::time::{Duration, Instant};
use zenon_common::sync::{lock_rank, Mutex};

use crate::clock::NowFn;

/// How long a peer that served a side-chain rejected on a consensus check is
/// refused after the rejection (`peerQuarantinePeriod`).
pub const PEER_QUARANTINE_PERIOD: Duration = Duration::from_secs(3600);

/// Bound on the quarantine; the entry expiring soonest is evicted when full
/// (`peerQuarantineCap`).
pub const PEER_QUARANTINE_CAP: usize = 1024;

/// Remembers peer ids to refuse, each until an expiry read from the
/// instance clock (`peerQuarantine`). `until` is a leaf `L6` lock.
pub struct PeerQuarantine {
    ttl: Duration,
    cap: usize,
    now: NowFn,
    until: Mutex<HashMap<String, Instant, RandomState>>,
}

impl PeerQuarantine {
    /// `newPeerQuarantine`.
    pub fn new(ttl: Duration, cap: usize, now: NowFn) -> Self {
        Self {
            ttl,
            cap,
            now,
            until: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L6),
        }
    }

    /// Quarantines `id` for `ttl` from now, refreshing an existing entry.
    pub fn add(&self, id: &str) {
        let now = (self.now)();
        let mut until = self.until.lock();
        until.retain(|_, u| now < *u);
        if !until.contains_key(id) && until.len() >= self.cap {
            let mut soonest: Option<(String, Instant)> = None;
            for (peer, u) in until.iter() {
                // Go: `soonestUntil.IsZero() || until.Before(soonestUntil)`.
                if soonest.as_ref().is_none_or(|(_, s)| *u < *s) {
                    soonest = Some((peer.clone(), *u));
                }
            }
            if let Some((peer, _)) = soonest {
                until.remove(&peer);
            }
        }
        until.insert(id.to_string(), now + self.ttl);
    }

    /// Reports whether `id` is quarantined and the quarantine has not expired.
    pub fn active(&self, id: &str) -> bool {
        let now = (self.now)();
        let mut until = self.until.lock();
        match until.get(id) {
            None => false,
            Some(u) if now >= *u => {
                until.remove(id);
                false
            }
            Some(_) => true,
        }
    }

    /// Number of entries (expired ones included until swept).
    pub fn len(&self) -> usize {
        self.until.lock().len()
    }

    /// Reports whether the quarantine holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SteppedClock;

    /// `TestPeerQuarantineExpiresAndCaps` (sidechain_rejection_test.go).
    #[test]
    fn peer_quarantine_expires_and_caps() {
        let clock = SteppedClock::new();
        let q = PeerQuarantine::new(Duration::from_secs(3600), 2, clock.now_fn());
        q.add("a");
        assert!(q.active("a"), "peer not quarantined after add");
        clock.advance(Duration::from_secs(3600));
        assert!(!q.active("a"), "quarantine did not expire");
        q.add("a");
        clock.advance(Duration::from_secs(60));
        q.add("b");
        q.add("c");
        assert!(
            !q.active("a") && q.active("b") && q.active("c"),
            "cap did not evict the entry expiring soonest: a={} b={} c={}",
            q.active("a"),
            q.active("b"),
            q.active("c")
        );
    }
}
