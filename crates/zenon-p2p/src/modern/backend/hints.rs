//! Peers to dial for a while without trusting them (go-zenon-v1 #120, `libp2p/server.go`).
//!
//! The switcher learns them from the legacy network, where anybody can become known. So a hint only
//! ever gives us an address to try. It is never exempt from the limit on inbound peers per origin,
//! as configured peers are, and never seeds the Kademlia table.

use std::time::{Duration, Instant};

use super::bootstrap::AddrInfo;
use crate::modern::multiaddr::Multiaddr;
use crate::modern::noise::ModernPeerId;

/// How long hints are tried unless the configuration says otherwise (`DefaultDialHintTTL`).
pub const DIAL_HINT_TTL: Duration = Duration::from_secs(10 * 60);

/// The hints that have neither expired nor led to a peer, one for each peer.
#[derive(Clone, Default)]
pub(super) struct DialHints {
    hints: Vec<AddrInfo>,
    expire_at: Option<Instant>,
}

impl DialHints {
    /// Without `expire_at` they never expire.
    pub(super) fn new(hints: Vec<AddrInfo>, expire_at: Option<Instant>) -> Self {
        Self { hints, expire_at }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self.expire_at.is_some_and(|at| now >= at) {
            self.hints.clear();
        }
    }

    pub(super) fn forget(&mut self, peer: &ModernPeerId) {
        self.hints.retain(|h| h.id != *peer);
    }

    /// Whom to dial, one entry for each peer: the `configured` ones, and those only hinted at
    /// (`bootstrapDialTargets`).
    ///
    /// The addresses of a configured peer are in Go's order: the hinted one, which was in use before
    /// the switch, the configured ones, and those on record. They are not dialed in this order: the
    /// dialer begins with the configured ones (`dialer::rank`).
    pub(super) fn targets(
        &self,
        configured: &[AddrInfo],
        on_record: impl Fn(&ModernPeerId) -> Vec<Multiaddr>,
    ) -> (Vec<AddrInfo>, Vec<AddrInfo>) {
        let mut others = self.hints.clone();
        let with_hint = |peer: &AddrInfo| {
            let hinted = others.iter().position(|h| h.id == peer.id);
            let mut target = match hinted {
                Some(i) => others.remove(i),
                None => AddrInfo {
                    id: peer.id.clone(),
                    addrs: Vec::new(),
                },
            };
            add_addrs(&mut target, &peer.addrs);
            add_addrs(&mut target, &on_record(&peer.id));
            target
        };
        let targets = configured.iter().map(with_hint).collect();
        (targets, others)
    }

    #[cfg(test)]
    pub(super) fn peers(&self) -> Vec<ModernPeerId> {
        self.hints.iter().map(|h| h.id.clone()).collect()
    }
}

/// Adds the addresses that `peer` does not have yet (`appendUniqueAddrs`).
pub(super) fn add_addrs(peer: &mut AddrInfo, addrs: &[Multiaddr]) {
    for addr in addrs {
        if !peer.addrs.contains(addr) {
            peer.addrs.push(addr.clone());
        }
    }
}

/// One entry for each peer with all its addresses, in the order in which they first appear
/// (`mergeAddrInfosByID`).
pub(super) fn merge_by_peer(peers: &[AddrInfo]) -> Vec<AddrInfo> {
    let mut merged: Vec<AddrInfo> = Vec::new();
    for peer in peers {
        let known = merged.iter().position(|m| m.id == peer.id);
        let i = known.unwrap_or_else(|| {
            let (id, addrs) = (peer.id.clone(), Vec::new());
            merged.push(AddrInfo { id, addrs });
            merged.len() - 1
        });
        add_addrs(&mut merged[i], &peer.addrs);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modern::noise::ModernIdentity;

    fn peer(addrs: &[&str]) -> AddrInfo {
        AddrInfo {
            id: ModernIdentity::generate_ed25519().unwrap().peer_id(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }

    fn at(peer: &AddrInfo, addrs: &[&str]) -> AddrInfo {
        AddrInfo {
            id: peer.id.clone(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }

    const STALE: &str = "/ip4/192.0.2.1/tcp/35995";
    const STALE_TOO: &str = "/ip4/192.0.2.2/tcp/35995";
    const LIVE: &str = "/ip4/198.51.100.7/tcp/40000";
    const KNOWN: &str = "/ip4/203.0.113.9/tcp/35995";
    const OTHER: &str = "/ip4/198.51.100.8/tcp/35995";

    /// Port of `TestBootstrapDialTargetsMergeAddrsPerPeerID`.
    #[test]
    fn a_peer_is_dialed_once_at_all_its_addresses() {
        let (a, b, c) = (peer(&[STALE]), peer(&[OTHER]), peer(&[]));
        let configured =
            merge_by_peer(&[a.clone(), c.clone(), at(&a, &[STALE_TOO, STALE, STALE_TOO])]);
        assert_eq!(configured, [at(&a, &[STALE, STALE_TOO]), c.clone()]);

        let on_record = |id: &ModernPeerId| {
            let known = *id == a.id;
            let addrs: &[&str] = if known { &[KNOWN, STALE] } else { &[] };
            addrs.iter().map(|a| a.parse().unwrap()).collect()
        };
        let hints = DialHints::new(vec![b.clone(), at(&a, &[LIVE])], None);
        let (targets, others) = hints.targets(&configured, on_record);
        let merged = at(&a, &[LIVE, STALE, STALE_TOO, KNOWN]);
        assert_eq!((targets, others), (vec![merged, c], vec![b]));
    }

    #[test]
    fn hints_expire_together() {
        let (a, b, start) = (peer(&[LIVE]), peer(&[OTHER]), Instant::now());
        let mut hints = DialHints::new(vec![a.clone(), b.clone()], Some(start + DIAL_HINT_TTL));
        hints.expire(start + DIAL_HINT_TTL - Duration::from_nanos(1));
        assert_eq!(hints.peers(), [a.id.clone(), b.id.clone()]);
        hints.forget(&a.id);
        assert_eq!(hints.peers(), [b.id]);
        hints.expire(start + DIAL_HINT_TTL);
        assert_eq!(hints.peers(), []);
    }
}
