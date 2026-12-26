//! Under which addresses peers can be reached: what go-libp2p's Peerstore knows of them
//! (`pstoremem.memoryAddrBook`), for the answers to `FIND_NODE`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::dialer::{is_private, is_public};
use super::multiaddr::{Multiaddr, Protocol};
use super::noise::ModernPeerId;
use super::protocols::{MAX_KAD_ADDRS_PER_PEER, MAX_MULTIADDR_BYTES};

/// How long an address is good for that somebody else has given us (`peerstore.TempAddrTTL`).
const HEARD_OF: Duration = Duration::from_secs(2 * 60);

/// How long those are that a peer had when it left (`peerstore.RecentlyConnectedAddrTTL`).
const RECENTLY_CONNECTED: Duration = Duration::from_secs(15 * 60);

/// With this many peers in the book a new one gets in only if it is connected. go-libp2p stops at a
/// million addresses.
const MAX_PEERS: usize = 1024;

struct Known {
    addr: Vec<u8>,
    /// `None` as long as the peer is connected and says that this is its address.
    until: Option<Instant>,
}

impl Known {
    fn is_current(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

/// At most [`MAX_KAD_ADDRS_PER_PEER`] addresses of each peer.
#[derive(Default)]
pub(super) struct AddrBook {
    peers: HashMap<ModernPeerId, Vec<Known>, RandomState>,
}

impl AddrBook {
    pub(super) fn addrs(&self, peer_id: &ModernPeerId, now: Instant) -> Vec<Vec<u8>> {
        let known = self.peers.get(peer_id).map(Vec::as_slice);
        let current = known.unwrap_or_default().iter();
        let current = current.filter(|known| known.is_current(now));
        current.map(|known| known.addr.clone()).collect()
    }

    /// Adds addresses that we have been given and may dial (`AddAddrs` with `TempAddrTTL`).
    pub(super) fn heard_of(&mut self, peer_id: &ModernPeerId, addrs: &[Vec<u8>], now: Instant) {
        let addrs = addrs.iter().filter_map(|raw| of_peer(raw, peer_id));
        let addrs: Vec<Vec<u8>> = addrs.collect();
        if addrs.is_empty() || !self.has_room_for(peer_id, now) {
            return;
        }
        let list = self.peers.entry(peer_id.clone()).or_default();
        list.retain(|known| known.is_current(now));
        let until = Some(now + HEARD_OF);
        for addr in addrs {
            if let Some(known) = list.iter_mut().find(|known| known.addr == addr) {
                known.until = known.until.and(known.until.max(until));
                continue;
            }
            if list.len() >= MAX_KAD_ADDRS_PER_PEER {
                // The one that would go first anyway makes room.
                let passing = (0..list.len()).filter(|i| list[*i].until.is_some());
                let Some(first) = passing.min_by_key(|i| list[*i].until) else {
                    break;
                };
                list.remove(first);
            }
            list.push(Known { addr, until });
        }
    }

    /// Replaces what is known by what the peer says itself, for as long as it stays connected
    /// (`idService.consumeMessage`).
    pub(super) fn identified(
        &mut self,
        peer_id: &ModernPeerId,
        addrs: &[Vec<u8>],
        connected: bool,
        now: Instant,
    ) {
        self.peers.remove(peer_id);
        if connected || self.has_room_for(peer_id, now) {
            let until = (!connected).then(|| now + RECENTLY_CONNECTED);
            let mut list: Vec<Known> = Vec::new();
            for addr in addrs.iter().filter_map(|raw| of_peer(raw, peer_id)) {
                if list.iter().all(|known| known.addr != addr) {
                    list.push(Known { addr, until });
                }
            }
            list.truncate(MAX_KAD_ADDRS_PER_PEER);
            self.peers.insert(peer_id.clone(), list);
        }
    }

    /// The last connection with the peer has ended (`netNotifiee.Disconnected`).
    pub(super) fn disconnected(&mut self, peer_id: &ModernPeerId, now: Instant) {
        if let Some(mut list) = self.peers.remove(peer_id) {
            list.retain(|known| known.is_current(now));
            if !list.is_empty() && self.has_room_for(peer_id, now) {
                for known in &mut list {
                    known.until = Some(now + RECENTLY_CONNECTED);
                }
                self.peers.insert(peer_id.clone(), list);
            }
        }
    }

    fn has_room_for(&mut self, peer_id: &ModernPeerId, now: Instant) -> bool {
        if self.peers.len() >= MAX_PEERS && !self.peers.contains_key(peer_id) {
            self.peers
                .retain(|_, list| list.iter().any(|known| known.is_current(now)));
        }
        self.peers.len() < MAX_PEERS || self.peers.contains_key(peer_id)
    }
}

/// `raw` without the id of the peer at its end, unless it is no address of `peer_id`
/// (`peer.SplitAddr`).
fn of_peer(raw: &[u8], peer_id: &ModernPeerId) -> Option<Vec<u8>> {
    if raw.len() > MAX_MULTIADDR_BYTES {
        return None;
    }
    let mut addr = Multiaddr::from_bytes(raw).ok()?;
    if let Some(Protocol::P2p(id)) = addr.protocols().last() {
        if id != peer_id {
            return None;
        }
        addr.pop();
    }
    (!addr.is_empty()).then(|| addr.to_vec())
}

/// Whether an address that a peer on a connection from `remote` says it has can be of use: its
/// loopback addresses are if it runs on this machine, and its private ones unless it is on the
/// internet (`identify.filterAddrs`).
pub(super) fn is_useful(raw: &[u8], remote: IpAddr) -> bool {
    let remote = remote.to_canonical();
    match Multiaddr::from_bytes(raw) {
        Ok(_) if remote.is_loopback() => true,
        Ok(addr) if is_private(remote) => !is_loopback_addr(&addr),
        Ok(addr) if is_public(remote) => is_public_addr(&addr),
        Ok(_) => true,
        Err(_) => false,
    }
}

/// The first component that is no IPv6 zone.
fn host(addr: &Multiaddr) -> Option<&Protocol> {
    let mut parts = addr.protocols().iter();
    parts.find(|part| !matches!(part, Protocol::Ip6zone(_)))
}

/// `manet.IsIPLoopback`.
fn is_loopback_addr(addr: &Multiaddr) -> bool {
    match host(addr) {
        Some(Protocol::Ip4(ip)) => ip.is_loopback(),
        Some(Protocol::Ip6(ip)) => ip.to_canonical().is_loopback(),
        _ => false,
    }
}

/// `manet.IsPublicAddr`.
fn is_public_addr(addr: &Multiaddr) -> bool {
    /// Names that mean something else on every machine or network, or nothing at all.
    const NOT_PUBLIC: [&str; 7] = [
        "localhost",
        "in-addr.arpa",
        "ip6.arpa",
        "invalid",
        "home.arpa",
        "local",
        "test",
    ];
    match host(addr) {
        Some(Protocol::Ip4(ip)) => is_public(IpAddr::V4(*ip)),
        Some(Protocol::Ip6(ip)) => is_public(IpAddr::V6(*ip)),
        Some(
            Protocol::Dns(name)
            | Protocol::Dns4(name)
            | Protocol::Dns6(name)
            | Protocol::Dnsaddr(name),
        ) => !NOT_PUBLIC.iter().any(|domain| {
            let above = name.strip_suffix(domain);
            above.is_some_and(|above| above.is_empty() || above.ends_with('.'))
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::slice::from_ref;

    use super::*;
    use crate::modern::noise::ModernIdentity;

    fn peer() -> ModernPeerId {
        ModernIdentity::generate_ed25519().unwrap().peer_id()
    }

    fn raw(text: &str) -> Vec<u8> {
        text.parse::<Multiaddr>().unwrap().to_vec()
    }

    /// Which addresses are kept from a peer at `127.0.0.1`, `192.168.0.1`, `8.8.8.8`, `192.0.2.9`,
    /// `fd00::9` and `2600::9`, printed by `filterAddrs` of go-libp2p v0.52.0's Identify with
    /// go-multiaddr v0.16.1.
    #[test]
    fn useful_addresses_match_go_libp2p() {
        let remotes = [
            "127.0.0.1",
            "192.168.0.1",
            "8.8.8.8",
            "192.0.2.9",
            "fd00::9",
            "2600::9",
        ];
        for (addr, kept) in [
            ("/ip4/127.0.0.1/tcp/1", "+--+--"),
            ("/ip6/::1/tcp/1", "+--+--"),
            ("/ip6zone/lo/ip6/::1/tcp/1", "+--+--"),
            ("/ip6/::ffff:127.0.0.1/tcp/1", "+--+--"),
            ("/ip4/10.0.0.1/tcp/1", "++-++-"),
            ("/ip4/100.64.0.1/tcp/1", "++-++-"),
            ("/ip4/192.0.2.1/tcp/1", "++-++-"),
            ("/ip4/0.0.0.0/tcp/1", "++-++-"),
            ("/ip4/1.2.3.4/tcp/1", "++++++"),
            ("/ip6/fd00::1/tcp/1", "++-++-"),
            ("/ip6/fe80::1/tcp/1", "++-++-"),
            ("/ip6zone/en0/ip6/fe80::1/tcp/1", "++-++-"),
            ("/ip6zone/en0/ip6/2600::1/tcp/1", "++++++"),
            ("/ip6/2600::1/tcp/1", "++++++"),
            ("/ip6/2001:db8::1/tcp/1", "++-++-"),
            ("/ip6/64:ff9b::102:304/tcp/1", "++++++"),
            ("/ip6/::ffff:1.2.3.4/tcp/1", "++-++-"),
            ("/dns4/localhost/tcp/1", "++-++-"),
            ("/dns/a.localhost/tcp/1", "++-++-"),
            ("/dns/example.com/tcp/1", "++++++"),
            ("/dnsaddr/example.com/tcp/1", "++++++"),
            ("/dns6/a.local/tcp/1", "++-++-"),
            ("/dns4/local/tcp/1", "++-++-"),
            ("/dns/alocal/tcp/1", "++++++"),
            ("/dns/x.home.arpa/tcp/1", "++-++-"),
            ("/dns/x.test/tcp/1", "++-++-"),
            ("/dns/x.invalid/tcp/1", "++-++-"),
            ("/dns/1.in-addr.arpa/tcp/1", "++-++-"),
            ("/dns/1.ip6.arpa/tcp/1", "++-++-"),
            ("/dns/1.arpa/tcp/1", "++++++"),
            ("/tcp/1", "++-++-"),
            ("/tcp/1/ip4/1.2.3.4", "++-++-"),
            ("/dns/localhost/ip4/1.2.3.4/tcp/1", "++-++-"),
            ("/ip4/10.0.0.1/tcp/1/ip4/1.2.3.4", "++-++-"),
        ] {
            let kept_from = remotes.map(|remote| {
                let useful = is_useful(&raw(addr), remote.parse().unwrap());
                if useful {
                    '+'
                } else {
                    '-'
                }
            });
            assert_eq!(String::from_iter(kept_from), kept, "{addr}");
        }
        assert!(!is_useful(&[4, 1, 2], [127, 0, 0, 1].into()));
    }

    /// How long addresses are kept (`TempAddrTTL`, `ConnectedAddrTTL`, `RecentlyConnectedAddrTTL`).
    #[test]
    fn addresses_are_kept_as_long_as_in_go_libp2p() {
        let (peer, minute) = (peer(), Duration::from_secs(60));
        let [a, b, c] = [1, 2, 3].map(|port| raw(&format!("/ip4/1.2.3.4/tcp/{port}")));
        let t0 = Instant::now();
        let instant = Duration::from_millis(1);
        let mut book = AddrBook::default();
        assert!(book.addrs(&peer, t0).is_empty());

        // Heard of: two minutes, from the last time on.
        book.heard_of(&peer, &[a.clone(), b.clone()], t0);
        book.heard_of(&peer, from_ref(&b), t0 + minute);
        let known = [a.clone(), b.clone()];
        assert_eq!(book.addrs(&peer, t0 + 2 * minute - instant), known);
        assert_eq!(book.addrs(&peer, t0 + 2 * minute), from_ref(&b));
        assert!(book.addrs(&peer, t0 + 3 * minute).is_empty());

        // What the peer says itself takes the place of all that, and holds while it is connected.
        book.identified(&peer, &[c.clone(), c.clone()], true, t0);
        assert_eq!(book.addrs(&peer, t0 + 1000 * minute), from_ref(&c));
        book.heard_of(&peer, &[a.clone(), c.clone()], t0);
        assert_eq!(book.addrs(&peer, t0 + minute), [c.clone(), a.clone()]);
        assert_eq!(book.addrs(&peer, t0 + 2 * minute), from_ref(&c));

        // Once it has left, all that is known then is good for 15 minutes more.
        book.disconnected(&peer, t0 + minute);
        let known = [c.clone(), a.clone()];
        assert_eq!(book.addrs(&peer, t0 + 16 * minute - instant), known);
        assert!(book.addrs(&peer, t0 + 16 * minute).is_empty());
        book.identified(&peer, from_ref(&b), false, t0);
        assert_eq!(book.addrs(&peer, t0 + 15 * minute - instant), [b]);
        assert!(book.addrs(&peer, t0 + 15 * minute).is_empty());
    }

    /// `AddAddrs` takes the id of the peer off and leaves out addresses of others.
    #[test]
    fn only_addresses_of_the_peer_are_kept() {
        let (peer, other) = (peer(), peer());
        let now = Instant::now();
        let addrs = [
            raw(&format!("/ip4/1.2.3.4/tcp/1/p2p/{other}")),
            raw(&format!("/ip4/1.2.3.4/tcp/2/p2p/{peer}")),
            raw(&format!("/p2p/{peer}")),
            vec![4, 1, 2],
            Vec::new(),
            raw(&format!("/dns/{}/tcp/1", "x".repeat(MAX_MULTIADDR_BYTES))),
        ];
        let mut book = AddrBook::default();
        book.heard_of(&peer, &addrs, now);
        assert_eq!(book.addrs(&peer, now), [raw("/ip4/1.2.3.4/tcp/2")]);
        book.identified(&peer, &addrs, true, now);
        assert_eq!(book.addrs(&peer, now), [raw("/ip4/1.2.3.4/tcp/2")]);
    }

    /// A peer has room for a new address as long as it does not say itself that it has so many
    /// (`evictNearestExpiryUnconnectedForPeerUnlocked`).
    #[test]
    fn a_new_address_takes_the_place_of_the_oldest() {
        let (peer, t0) = (peer(), Instant::now());
        let many: Vec<Vec<u8>> = (0..=MAX_KAD_ADDRS_PER_PEER)
            .map(|port| raw(&format!("/ip4/1.2.3.4/tcp/{port}")))
            .collect();
        let (new, old) = many.split_last().unwrap();
        let later = t0 + Duration::from_secs(1);
        let mut book = AddrBook::default();
        book.heard_of(&peer, &old[1..], later);
        book.heard_of(&peer, &old[..1], t0);
        book.heard_of(&peer, from_ref(new), later);
        assert_eq!(book.addrs(&peer, later), many[1..]);

        book.identified(&peer, old, true, t0);
        book.heard_of(&peer, from_ref(new), t0);
        assert_eq!(book.addrs(&peer, t0), old);
    }

    /// Nobody can fill the memory, and connected peers always get in.
    #[test]
    fn the_book_has_a_limit() {
        let now = Instant::now();
        let mut book = AddrBook::default();
        let many: Vec<Vec<u8>> = (0..100)
            .map(|port| raw(&format!("/ip4/1.2.3.4/tcp/{port}")))
            .collect();
        for _ in 0..MAX_PEERS + 10 {
            book.heard_of(&peer(), &many, now);
        }
        assert_eq!(book.peers.len(), MAX_PEERS);
        assert!(book
            .peers
            .values()
            .all(|list| list.len() == MAX_KAD_ADDRS_PER_PEER));

        let connected = peer();
        book.identified(&connected, &many, true, now);
        assert_eq!(book.addrs(&connected, now), many[..MAX_KAD_ADDRS_PER_PEER]);
        book.disconnected(&connected, now);
        assert!(book.addrs(&connected, now).is_empty());

        // Those whose time is over make room.
        let late = peer();
        book.heard_of(&late, &many, now + HEARD_OF);
        assert_eq!(book.peers.len(), 1);
    }
}
