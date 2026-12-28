//! Under which addresses peers can be reached: what go-libp2p's Peerstore knows of them
//! (`pstoremem.memoryAddrBook`), for dials and the answers to `FIND_NODE`.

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

/// How many peers there may be that we have only heard of, and as many again that were connected.
/// Connected ones do not count. go-libp2p stops at a million addresses of peers that are not
/// connected, and then forgets those of a peer that leaves; we have less room, so in ours the one
/// whose time is over first makes way.
const MAX_PEERS: usize = 4096;

/// How long an address is good for. What goes first is less.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Good {
    /// Somebody else has given it to us ([`HEARD_OF`]).
    Heard(Instant),
    /// The peer had it when it left ([`RECENTLY_CONNECTED`]).
    Left(Instant),
    /// The peer is connected and says that it is its address.
    WhileConnected,
}

impl Good {
    fn is_current(self, now: Instant) -> bool {
        match self {
            Self::Heard(until) | Self::Left(until) => now < until,
            Self::WhileConnected => true,
        }
    }

    /// At least until `until`.
    fn extended(self, until: Instant) -> Self {
        match self {
            Self::Heard(old) => Self::Heard(old.max(until)),
            Self::Left(old) => Self::Left(old.max(until)),
            Self::WhileConnected => Self::WhileConnected,
        }
    }
}

struct Known {
    addr: Vec<u8>,
    good: Good,
}

/// At most [`MAX_KAD_ADDRS_PER_PEER`] addresses of each peer, and at least one.
#[derive(Default)]
pub(super) struct AddrBook {
    peers: HashMap<ModernPeerId, Vec<Known>, RandomState>,
}

impl AddrBook {
    pub(super) fn addrs(&self, peer_id: &ModernPeerId, now: Instant) -> Vec<Vec<u8>> {
        let known = self.peers.get(peer_id).map(Vec::as_slice);
        let current = known.unwrap_or_default().iter();
        let current = current.filter(|known| known.good.is_current(now));
        current.map(|known| known.addr.clone()).collect()
    }

    /// Who is in the book, even if no address is good any more.
    pub(super) fn peers(&self) -> impl Iterator<Item = &ModernPeerId> {
        self.peers.keys()
    }

    /// Adds addresses that we have been given and may dial (`AddAddrs` with `TempAddrTTL`).
    pub(super) fn heard_of(&mut self, peer_id: &ModernPeerId, addrs: &[Vec<u8>], now: Instant) {
        let addrs = addrs.iter().filter_map(|raw| of_peer(raw, peer_id));
        let addrs: Vec<Vec<u8>> = addrs.collect();
        if addrs.is_empty() {
            return;
        }
        let list = self.peers.entry(peer_id.clone()).or_default();
        list.retain(|known| known.good.is_current(now));
        let until = now + HEARD_OF;
        for addr in addrs {
            if let Some(known) = list.iter_mut().find(|known| known.addr == addr) {
                known.good = known.good.extended(until);
                continue;
            }
            if list.len() >= MAX_KAD_ADDRS_PER_PEER {
                // The one that would go first anyway makes room, unless it is the peer's own.
                let heard = (0..list.len()).filter(|i| matches!(list[*i].good, Good::Heard(_)));
                let Some(first) = heard.min_by_key(|i| list[*i].good) else {
                    continue;
                };
                list.remove(first);
            }
            let good = Good::Heard(until);
            list.push(Known { addr, good });
        }
        self.make_room();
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
        let good = if connected {
            Good::WhileConnected
        } else {
            Good::Left(now + RECENTLY_CONNECTED)
        };
        let mut list: Vec<Known> = Vec::new();
        for addr in addrs.iter().filter_map(|raw| of_peer(raw, peer_id)) {
            if list.iter().all(|known| known.addr != addr) {
                list.push(Known { addr, good });
            }
        }
        list.truncate(MAX_KAD_ADDRS_PER_PEER);
        self.insert(peer_id, list);
    }

    /// The last connection with the peer has ended (`netNotifiee.Disconnected`).
    pub(super) fn disconnected(&mut self, peer_id: &ModernPeerId, now: Instant) {
        if let Some(mut list) = self.peers.remove(peer_id) {
            list.retain(|known| known.good.is_current(now));
            for known in &mut list {
                known.good = Good::Left(now + RECENTLY_CONNECTED);
            }
            self.insert(peer_id, list);
        }
    }

    /// What we know of peers in the routing table that have left stays good as long as they are in
    /// it (`persistRTPeersInPeerStore`).
    pub(super) fn keep<'a>(
        &mut self,
        peer_ids: impl Iterator<Item = &'a ModernPeerId>,
        now: Instant,
    ) {
        for peer_id in peer_ids {
            for known in self.peers.get_mut(peer_id).into_iter().flatten() {
                if matches!(known.good, Good::Left(until) if now < until) {
                    known.good = Good::Left(now + RECENTLY_CONNECTED);
                }
            }
        }
    }

    fn insert(&mut self, peer_id: &ModernPeerId, list: Vec<Known>) {
        if !list.is_empty() {
            self.peers.insert(peer_id.clone(), list);
            self.make_room();
        }
    }

    /// Brings the book back within [`MAX_PEERS`] after it has got one more peer. Peers that were
    /// connected and those we have only heard of never take each other's place: with the ones a
    /// stranger could keep us from remembering an honest peer that leaves, with the others from
    /// hearing of new ones.
    fn make_room(&mut self) {
        if self.peers.len() <= MAX_PEERS {
            return;
        }
        // Of each of the two kinds, how many there are and who goes first. Those whose time is over
        // are among them.
        let mut kinds: [(usize, Option<(Good, &ModernPeerId)>); 2] = [(0, None); 2];
        for (peer_id, list) in &self.peers {
            let Some(last) = list.iter().map(|known| known.good).max() else {
                continue;
            };
            let (count, first) = match last {
                Good::Heard(_) => &mut kinds[0],
                Good::Left(_) => &mut kinds[1],
                Good::WhileConnected => continue,
            };
            *count += 1;
            if first.is_none_or(|(good, _)| last < good) {
                *first = Some((last, peer_id));
            }
        }
        let over = kinds.into_iter().filter(|(count, _)| *count > MAX_PEERS);
        let over = over.filter_map(|(_, first)| first);
        let over: Vec<ModernPeerId> = over.map(|(_, peer_id)| peer_id.clone()).collect();
        for peer_id in over {
            self.peers.remove(&peer_id);
        }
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

/// `manet.IsIPLoopback`: behind a zone, one zone, only an IPv6 address counts.
pub(super) fn is_loopback_addr(addr: &Multiaddr) -> bool {
    match addr.protocols() {
        [Protocol::Ip4(ip), ..] => ip.is_loopback(),
        [Protocol::Ip6(ip), ..] | [Protocol::Ip6zone(_), Protocol::Ip6(ip), ..] => {
            ip.to_canonical().is_loopback()
        }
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

    /// One of many peers that nobody is.
    fn stranger(number: usize) -> ModernPeerId {
        let mut id = vec![0x12, 0x20];
        id.resize(34 - 8, 0);
        id.extend_from_slice(&(number as u64).to_be_bytes());
        ModernPeerId::from_bytes(&id).unwrap()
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
            ("/ip6zone/x/ip4/127.0.0.1/tcp/1", "++-++-"),
            ("/ip6zone/x/ip4/1.2.3.4/tcp/1", "++++++"),
            ("/ip6zone/x/ip6zone/y/ip6/::1/tcp/1", "++-++-"),
            ("/ip6zone/x/ip6zone/y/ip6/2600::1/tcp/1", "++++++"),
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

    /// Nobody can fill the memory, and connected peers do not count.
    #[test]
    fn the_book_has_a_limit() {
        let now = Instant::now();
        let mut book = AddrBook::default();
        let many: Vec<Vec<u8>> = (0..100)
            .map(|port| raw(&format!("/ip4/1.2.3.4/tcp/{port}")))
            .collect();
        let connected: Vec<ModernPeerId> = (0..20).map(|_| peer()).collect();
        for peer in &connected {
            book.identified(peer, &many, true, now);
        }
        for i in 0..MAX_PEERS + 10 {
            book.heard_of(&stranger(i), &many, now);
        }
        assert_eq!(book.peers.len(), MAX_PEERS + connected.len());
        let within = |list: &Vec<Known>| list.len() == MAX_KAD_ADDRS_PER_PEER;
        assert!(book.peers.values().all(within));
        for peer in &connected {
            assert_eq!(book.addrs(peer, now), many[..MAX_KAD_ADDRS_PER_PEER]);
        }

        // A peer that says it has no address takes up no memory.
        let silent = peer();
        book.identified(&silent, &[], true, now);
        assert!(!book.peers.contains_key(&silent));

        // Those whose time is over make room.
        let late = peer();
        book.heard_of(&late, &many, now + HEARD_OF);
        assert_eq!(book.addrs(&late, now + HEARD_OF).len(), 16);
        assert_eq!(book.peers.len(), MAX_PEERS + connected.len());
    }

    /// However many peers others tell us of, or come and go, what we know of an honest one that has
    /// just left stays, and there is always room to hear of a new one.
    #[test]
    fn nobody_can_push_an_honest_peer_out() {
        let addr = raw("/ip4/1.2.3.4/tcp/1");
        let t0 = Instant::now();
        let at = |ms: usize| t0 + Duration::from_millis(ms as u64);
        let known = |book: &AddrBook, peer| !book.addrs(peer, at(MAX_PEERS + 9)).is_empty();
        let mut book = AddrBook::default();
        let (early, honest, told) = (peer(), peer(), peer());
        for connected in [&early, &honest, &peer()] {
            book.identified(connected, from_ref(&addr), true, t0);
        }
        book.disconnected(&early, t0);

        // Hearsay.
        for i in 0..MAX_PEERS + 5 {
            book.heard_of(&stranger(i), from_ref(&addr), at(i));
        }
        book.disconnected(&honest, at(4));
        assert!(known(&book, &early) && known(&book, &honest));
        book.heard_of(&told, from_ref(&addr), at(MAX_PEERS + 5));
        assert!(known(&book, &told));

        // Peers that connect and leave. The one that left first has to go first.
        for i in 0..MAX_PEERS - 1 {
            let stranger = stranger(MAX_PEERS + 5 + i);
            book.identified(&stranger, from_ref(&addr), true, at(5 + i));
            book.disconnected(&stranger, at(5 + i));
        }
        assert!(!known(&book, &early));
        assert!(known(&book, &honest) && known(&book, &told));
        let new = peer();
        book.heard_of(&new, from_ref(&addr), at(MAX_PEERS + 6));
        assert!(known(&book, &new));
    }

    /// What others say does not take the place of an address the peer had when it left.
    #[test]
    fn hearsay_does_not_take_the_place_of_proven_addresses() {
        let (peer, t0) = (peer(), Instant::now());
        let many: Vec<Vec<u8>> = (0..3 * MAX_KAD_ADDRS_PER_PEER)
            .map(|port| raw(&format!("/ip4/1.2.3.4/tcp/{port}")))
            .collect();
        let (proven, told) = many.split_at(MAX_KAD_ADDRS_PER_PEER - 1);
        let mut book = AddrBook::default();
        book.identified(&peer, proven, true, t0);
        book.disconnected(&peer, t0);
        // By now hearsay is good for longer.
        let later = t0 + RECENTLY_CONNECTED - HEARD_OF / 2;
        book.heard_of(&peer, told, later);
        let known = book.addrs(&peer, later);
        assert_eq!(known[..proven.len()], *proven);
        assert_eq!(known.len(), MAX_KAD_ADDRS_PER_PEER);

        // With as many as we keep there is no room for a new one, but those we have been told of again
        // are good for longer, wherever they stand.
        let (proven, told) = many.split_at(MAX_KAD_ADDRS_PER_PEER);
        book.identified(&peer, proven, false, t0);
        book.heard_of(&peer, &[told[0].clone(), proven[3].clone()], later);
        assert_eq!(book.addrs(&peer, later), proven);
        let known = book.addrs(&peer, t0 + RECENTLY_CONNECTED);
        assert_eq!(known, from_ref(&proven[3]));
    }
}
