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

/// How many addresses of one peer are remembered, more than anybody can be reached at. Whoever has made
/// up the peer can make up ever new addresses for it as well.
const MAX_ADDRS: usize = 32;

/// How many peers go at once when there are too many, so that not each new one is looked for a place
/// among all of them.
const PEERS_DROPPED: usize = MAX_PEERS / 8;

struct Failed {
    tries: u32,
    until: Instant,
}

impl Failed {
    fn next_wait(&self) -> Duration {
        let more = Duration::from_secs(u64::from(self.tries).pow(2));
        FIRST_WAIT.saturating_add(more).min(MAX_WAIT)
    }

    /// Whether the address has not failed again for as long as it would have to wait now.
    fn is_over(&self, now: Instant) -> bool {
        now >= self.until + self.next_wait()
    }
}

type Failures = HashMap<SocketAddr, Failed>;

#[derive(Default)]
pub(super) struct DialBackoff {
    peers: HashMap<ModernPeerId, Failures, RandomState>,
    /// When all that were over were forgotten.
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
        if peer.len() >= MAX_ADDRS && !peer.contains_key(&addr) {
            peer.retain(|_, failed| !failed.is_over(now));
        }
        if peer.len() >= MAX_ADDRS && !peer.contains_key(&addr) {
            let first = peer.iter().min_by_key(|(_, failed)| failed.until);
            if let Some(first) = first.map(|(addr, _)| *addr) {
                peer.remove(&first);
            }
        }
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

    /// Forgets the peers all of whose addresses are over, every now and then (`cleanup`) and when there
    /// are too many. If that is not enough, those peers go whose waits end first.
    fn make_room(&mut self, peer_id: &ModernPeerId, now: Instant) {
        let full = self.peers.len() >= MAX_PEERS && !self.peers.contains_key(peer_id);
        let cleaned = *self.cleaned.get_or_insert(now);
        if !full && now.saturating_duration_since(cleaned) < MAX_WAIT {
            return;
        }
        self.cleaned = Some(now);
        self.peers
            .retain(|_, peer| peer.values().any(|failed| !failed.is_over(now)));
        let too_many = self.peers.len().saturating_sub(MAX_PEERS - PEERS_DROPPED);
        if full && too_many > 0 {
            let over = |peer: &Failures| peer.values().map(|failed| failed.until).max();
            let mut peers: Vec<_> = self.peers.iter().map(|(id, p)| (over(p), id)).collect();
            peers.select_nth_unstable_by_key(too_many - 1, |&(over, _)| over);
            peers.truncate(too_many);
            let first: Vec<_> = peers.into_iter().map(|(_, id)| id.clone()).collect();
            for id in &first {
                self.peers.remove(id);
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

    /// As long as one address of a peer has failed lately, the old failures of the others count too: the
    /// next wait is longer than the first. Then all of them go.
    #[test]
    fn old_failures_of_a_peer_are_forgotten_together() {
        let mut backoff = DialBackoff::default();
        let start = Instant::now();
        backoff.failed(&peer(0), addr(1), start);
        backoff.failed(&peer(0), addr(2), start + 299 * SECOND);
        let now = start + 300 * SECOND;
        backoff.failed(&peer(1), addr(1), now);
        assert_eq!(backoff.cleaned, Some(now));
        backoff.failed(&peer(0), addr(1), now);
        assert!(backoff.holds(&peer(0), &addr(1), now + 5 * SECOND));
        assert!(!backoff.holds(&peer(0), &addr(1), now + 6 * SECOND));
        backoff.failed(&peer(1), addr(1), now + 300 * SECOND);
        assert!(!backoff.peers.contains_key(&peer(0)));
    }

    /// Made-up addresses of one peer do not fill the memory either. Those go first that are no longer
    /// waited for, and then the one with the least time left.
    #[test]
    fn a_limited_number_of_addresses_is_remembered() {
        let mut backoff = DialBackoff::default();
        let start = Instant::now();
        let port = |backoff: &DialBackoff| {
            let ports = backoff.peers[&peer(0)].keys().map(SocketAddr::port);
            ports.collect::<std::collections::BTreeSet<u16>>()
        };
        for _ in 0..5 {
            backoff.failed(&peer(0), addr(1), start);
        }
        for n in 2..=MAX_ADDRS as u16 {
            let now = start + u32::from(n) * SECOND / 1000;
            backoff.failed(&peer(0), addr(n), now);
        }
        assert_eq!(port(&backoff), (1..=32).collect());
        let now = start + SECOND;
        backoff.failed(&peer(0), addr(32), now);
        assert_eq!(port(&backoff), (1..=32).collect());
        backoff.failed(&peer(0), addr(33), now);
        assert_eq!(port(&backoff), (1..=33).filter(|&n| n != 2).collect());
        assert!(backoff.holds(&peer(0), &addr(1), now));
        assert!(backoff.holds(&peer(0), &addr(33), now));
        let now = start + 15 * SECOND;
        backoff.failed(&peer(0), addr(34), now);
        assert_eq!(port(&backoff), [1, 32, 34].into());
        for n in 35..10_000 {
            backoff.failed(&peer(0), addr(n), now);
        }
        assert_eq!(port(&backoff).len(), MAX_ADDRS);
        assert!(backoff.holds(&peer(0), &addr(1), now));
    }

    /// Made-up peers do not fill the memory, and many go at once: finding a place for one looks at all
    /// of them.
    #[test]
    fn a_limited_number_of_peers_is_remembered() {
        let mut backoff = DialBackoff::default();
        let now = Instant::now();
        let kept = peer(MAX_PEERS + 10);
        backoff.failed(&kept, addr(1), now);
        backoff.failed(&kept, addr(1), now);
        let mut add = |n: usize| {
            let now = now + n as u32 * Duration::from_micros(1);
            backoff.failed(&peer(n), addr(1), now);
            backoff.peers.len()
        };
        for n in 0..MAX_PEERS - 1 {
            assert_eq!(add(n), n + 2);
        }
        assert_eq!(add(0), MAX_PEERS);
        let left = MAX_PEERS - PEERS_DROPPED;
        assert_eq!(add(MAX_PEERS - 1), left + 1);
        assert_eq!(add(MAX_PEERS), left + 2);
        assert!(backoff.holds(&kept, &addr(1), now));
        assert!(backoff.holds(&peer(MAX_PEERS), &addr(1), now));
        assert!(backoff.holds(&peer(0), &addr(1), now));
        assert!(!backoff.holds(&peer(1), &addr(1), now));
        assert!(!backoff.holds(&peer(PEERS_DROPPED), &addr(1), now));
        assert!(backoff.holds(&peer(PEERS_DROPPED + 1), &addr(1), now));
    }
}
