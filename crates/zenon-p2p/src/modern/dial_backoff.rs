//! Which addresses have failed lately (go-libp2p `swarm.DialBackoff`). A lookup in the DHT does not
//! dial them again for a while. Dials to a peer that the node wants, for which the backend has a
//! back-off of its own, are not held up by it.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::noise::ModernPeerId;

/// The first wait (`BackoffBase`), and how much longer those after it are: the square of how many there
/// were before in seconds (`BackoffCoef`), up to `BackoffMax`.
const FIRST_WAIT: Duration = Duration::from_secs(5);
const MAX_WAIT: Duration = Duration::from_secs(5 * 60);

/// How many peers are remembered. Anybody can tell us of peers that are not there. go-libp2p has no
/// limit.
const MAX_PEERS: usize = 4096;

struct Failed {
    tries: u32,
    until: Instant,
}

impl Failed {
    fn next_wait(&self) -> Duration {
        let more = Duration::from_secs(u64::from(self.tries).pow(2));
        FIRST_WAIT.saturating_add(more).min(MAX_WAIT)
    }
}

#[derive(Default)]
pub(super) struct DialBackoff {
    peers: HashMap<ModernPeerId, HashMap<SocketAddr, Failed>, RandomState>,
    /// When those that have been quiet for long were forgotten.
    cleaned: Option<Instant>,
}

impl DialBackoff {
    /// Whether it is too early to dial `peer_id` at `addr` again (`Backoff`).
    pub(super) fn holds(&self, peer_id: &ModernPeerId, addr: &SocketAddr, now: Instant) -> bool {
        let failed = self.peers.get(peer_id).and_then(|peer| peer.get(addr));
        failed.is_some_and(|failed| now < failed.until)
    }

    /// Notes that a dial has failed (`AddBackoff`).
    pub(super) fn failed(&mut self, peer_id: &ModernPeerId, addr: SocketAddr, now: Instant) {
        self.make_room(peer_id, now);
        let peer = self.peers.entry(peer_id.clone()).or_default();
        let failed = peer.entry(addr).or_insert(Failed {
            tries: 0,
            until: now,
        });
        failed.until = now + failed.next_wait();
        failed.tries = failed.tries.saturating_add(1);
    }

    /// `peer_id` is connected, or wanted (`Clear`).
    pub(super) fn clear(&mut self, peer_id: &ModernPeerId) {
        self.peers.remove(peer_id);
    }

    /// Forgets the peers that have not failed again for as long as they would have to wait now
    /// (`cleanup`), and the one whose time is over first if there are too many all the same.
    fn make_room(&mut self, peer_id: &ModernPeerId, now: Instant) {
        let full = self.peers.len() >= MAX_PEERS && !self.peers.contains_key(peer_id);
        let cleaned = *self.cleaned.get_or_insert(now);
        if full || now.saturating_duration_since(cleaned) >= MAX_WAIT {
            self.cleaned = Some(now);
            self.peers.retain(|_, peer| {
                let mut failed = peer.values();
                failed.any(|failed| now < failed.until + failed.next_wait())
            });
        }
        if self.peers.len() >= MAX_PEERS && !self.peers.contains_key(peer_id) {
            let over = |peer: &HashMap<SocketAddr, Failed>| peer.values().map(|f| f.until).max();
            let first = self.peers.iter().min_by_key(|(_, peer)| over(peer));
            if let Some(first) = first.map(|(id, _)| id.clone()) {
                self.peers.remove(&first);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::noise::ModernIdentity;
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn peer(n: usize) -> ModernPeerId {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&(n as u64 + 1).to_le_bytes());
        ModernIdentity::Ed25519(key).peer_id()
    }

    fn addr(port: u16) -> SocketAddr {
        ([127, 0, 0, 1], port).into()
    }

    /// 5 s, and then as many seconds more as the square of the failures before, for each address by
    /// itself.
    #[test]
    fn waits_grow_with_the_square_of_the_failures() {
        let mut backoff = DialBackoff::default();
        let (id, mut now) = (peer(0), Instant::now());
        assert!(!backoff.holds(&id, &addr(1), now));
        for wait in [
            5, 6, 9, 14, 21, 30, 41, 54, 69, 86, 105, 126, 149, 174, 201, 230, 261, 294, 300, 300,
        ] {
            backoff.failed(&id, addr(1), now);
            let wait = wait * SECOND;
            let until = now + wait;
            assert!(
                backoff.holds(&id, &addr(1), until - SECOND / 1000),
                "{wait:?}"
            );
            assert!(!backoff.holds(&id, &addr(1), until), "{wait:?}");
            assert!(!backoff.holds(&id, &addr(2), now));
            assert!(!backoff.holds(&peer(1), &addr(1), now));
            now = until;
        }
        backoff.failed(&id, addr(1), now);
        backoff.clear(&id);
        assert!(!backoff.holds(&id, &addr(1), now));
        backoff.failed(&id, addr(1), now);
        assert!(!backoff.holds(&id, &addr(1), now + 5 * SECOND));
    }

    /// Who has not failed again for some time starts from the beginning.
    #[test]
    fn old_failures_are_forgotten() {
        let mut backoff = DialBackoff::default();
        let start = Instant::now();
        for _ in 0..19 {
            backoff.failed(&peer(0), addr(1), start);
        }
        backoff.failed(&peer(1), addr(1), start);
        backoff.failed(&peer(2), addr(1), start + 299 * SECOND);
        assert_eq!(backoff.peers.len(), 3);
        backoff.failed(&peer(2), addr(1), start + 300 * SECOND);
        assert_eq!(backoff.peers.len(), 2);
        assert!(!backoff.peers.contains_key(&peer(1)));
        backoff.failed(&peer(2), addr(1), start + 600 * SECOND);
        assert_eq!(backoff.peers.len(), 1);
    }

    /// Made-up peers do not fill the memory.
    #[test]
    fn a_limited_number_of_peers_is_remembered() {
        let mut backoff = DialBackoff::default();
        let now = Instant::now();
        let kept = peer(MAX_PEERS + 10);
        backoff.failed(&kept, addr(1), now);
        backoff.failed(&kept, addr(1), now);
        for n in 0..MAX_PEERS + 5 {
            let now = now + n as u32 * Duration::from_micros(1);
            backoff.failed(&peer(n), addr(1), now);
        }
        assert_eq!(backoff.peers.len(), MAX_PEERS);
        assert!(backoff.holds(&kept, &addr(1), now));
        assert!(backoff.holds(&peer(MAX_PEERS + 4), &addr(1), now));
        assert!(!backoff.holds(&peer(0), &addr(1), now));
    }
}
