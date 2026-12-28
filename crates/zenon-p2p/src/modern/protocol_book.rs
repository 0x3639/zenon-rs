//! Which protocols each peer is known to speak: the part of go-libp2p's Peerstore protocol book
//! that simultaneous dials depend on.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::noise::ModernPeerId;

/// How long a peer is remembered after its last connection ended (`PeerstoreManager.gracePeriod`).
const GRACE_PERIOD: Duration = Duration::from_secs(60);

/// What a peer told us through Identify, or proved by accepting a stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnownProtocols {
    /// It serves `/znn/eth/1`.
    pub eth: bool,
    /// It resolves simultaneous dials by node id (`TieBreakProtocolID`).
    pub tie_break: bool,
    /// It is a DHT server (`/znn/kad/1.0.0`).
    pub kad: bool,
}

struct Entry {
    known: KnownProtocols,
    /// When the last connection to the peer ended; `None` while there is one.
    left: Option<Instant>,
}

impl Entry {
    fn is_current(&self, now: Instant) -> bool {
        self.left
            .is_none_or(|left| now.saturating_duration_since(left) < GRACE_PERIOD)
    }
}

#[derive(Default)]
pub(super) struct ProtocolBook {
    peers: HashMap<ModernPeerId, Entry, RandomState>,
}

impl ProtocolBook {
    pub(super) fn get(&self, peer_id: &ModernPeerId, now: Instant) -> KnownProtocols {
        match self.peers.get(peer_id) {
            Some(entry) if entry.is_current(now) => entry.known,
            _ => KnownProtocols::default(),
        }
    }

    /// Changes what is known about a connected peer.
    pub(super) fn update(
        &mut self,
        peer_id: &ModernPeerId,
        change: impl FnOnce(&mut KnownProtocols),
    ) {
        if let Some(entry) = self.peers.get_mut(peer_id) {
            change(&mut entry.known);
        }
    }

    pub(super) fn connected(&mut self, peer_id: &ModernPeerId, now: Instant) {
        let known = self.get(peer_id, now);
        let entry = Entry { known, left: None };
        self.peers.insert(peer_id.clone(), entry);
    }

    pub(super) fn disconnected(&mut self, peer_id: &ModernPeerId, now: Instant) {
        if let Some(entry) = self.peers.get_mut(peer_id) {
            entry.left = Some(now);
        }
        self.peers.retain(|_, entry| entry.is_current(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modern::noise::ModernIdentity;

    #[test]
    fn peers_are_remembered_for_a_minute_after_they_leave() {
        let peer = ModernIdentity::generate_ed25519().unwrap().peer_id();
        let other = ModernIdentity::generate_ed25519().unwrap().peer_id();
        let t0 = Instant::now();
        let tie_break = KnownProtocols {
            eth: true,
            tie_break: true,
            kad: false,
        };
        let mut book = ProtocolBook::default();

        // Only a connected peer is recorded, so nobody can fill the book with names.
        book.update(&peer, |known| *known = tie_break);
        assert_eq!(book.get(&peer, t0), KnownProtocols::default());

        book.connected(&peer, t0);
        book.update(&peer, |known| *known = tie_break);
        assert_eq!(book.get(&peer, t0 + 10 * GRACE_PERIOD), tie_break);

        book.disconnected(&peer, t0);
        let last = t0 + GRACE_PERIOD - Duration::from_millis(1);
        assert_eq!(book.get(&peer, last), tie_break);
        assert_eq!(
            book.get(&peer, t0 + GRACE_PERIOD),
            KnownProtocols::default()
        );

        // Coming back in time keeps the knowledge, coming back late does not.
        book.connected(&peer, last);
        assert_eq!(book.get(&peer, last), tie_break);
        book.disconnected(&peer, last);
        book.connected(&peer, last + GRACE_PERIOD);
        assert_eq!(
            book.get(&peer, last + GRACE_PERIOD),
            KnownProtocols::default()
        );

        // Peers that left long ago are dropped when another one leaves.
        book.disconnected(&peer, last);
        book.connected(&other, last);
        book.disconnected(&other, last + GRACE_PERIOD);
        assert_eq!(book.peers.len(), 1);
    }
}
