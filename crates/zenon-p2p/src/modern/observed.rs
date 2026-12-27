//! Under which addresses others see us, as they tell us in Identify (go-libp2p's
//! `observedaddrs.Manager`). Each connection has one say, for as long as it lasts, so that nobody
//! can fill the list of the addresses we advertise.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use super::addr_book::is_loopback_addr;
use super::dialer::is_nat64;
use super::multiaddr::{Multiaddr, Protocol};

/// How many observers an address needs (`ActivationThresh`).
const OBSERVERS: usize = 4;

/// How many addresses each one we listen at has for others
/// (`maxExternalThinWaistAddrsPerLocalAddr`).
const PER_LISTEN_ADDR: usize = 3;

/// What the remote of one connection has said.
pub(super) struct Observation {
    /// Our end of the connection.
    pub(super) local: SocketAddr,
    pub(super) remote: IpAddr,
    /// From [`observed_addr`].
    pub(super) observed: Multiaddr,
}

/// The address in `raw`, if it can be `local` as others see it (`shouldRecordObservation`).
pub(super) fn observed_addr(raw: &[u8], local: SocketAddr) -> Option<Multiaddr> {
    let addr = Multiaddr::from_bytes(raw).ok()?;
    let fits = match addr.protocols() {
        [Protocol::Ip4(_), Protocol::Tcp(_), ..] => local.is_ipv4(),
        [Protocol::Ip6(ip), Protocol::Tcp(_), ..] => local.is_ipv6() && !is_nat64(*ip),
        _ => false,
    };
    if !fits || is_loopback_addr(&addr) || addr.protocols().contains(&Protocol::P2pCircuit) {
        return None;
    }
    let mut observed = Multiaddr::empty();
    addr.iter().take(2).for_each(|part| observed.push(part));
    Some(observed)
}

/// `manet.IsIPUnspecified`, for an address of [`external_addrs`].
pub(super) fn is_unspecified(addr: &Multiaddr) -> bool {
    match addr.protocols() {
        [Protocol::Ip4(ip), ..] => ip.is_unspecified(),
        [Protocol::Ip6(ip), ..] => ip.to_canonical().is_unspecified(),
        _ => false,
    }
}

/// Who `remote` is: an IPv4 address or a /56 (`getObserver`).
fn observer(remote: IpAddr) -> IpAddr {
    match remote.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() >> 72 << 72)),
        ipv4 => ipv4,
    }
}

/// The addresses that enough observers agree on, for each one we listen at those with the most of
/// them (`Manager.AddrsFor`).
pub(super) fn external_addrs(all: impl IntoIterator<Item = Observation>) -> Vec<Multiaddr> {
    let mut by_local: BTreeMap<_, BTreeMap<_, BTreeSet<_>>> = BTreeMap::new();
    for one in all {
        let observers = by_local.entry(one.local).or_default().entry(one.observed);
        observers.or_default().insert(observer(one.remote));
    }
    let mut out = Vec::new();
    for observed in by_local.into_values() {
        let observed = observed.into_iter().map(|(addr, by)| (by.len(), addr));
        let mut best: Vec<_> = observed.filter(|(by, _)| *by >= OBSERVERS).collect();
        best.sort_by_key(|(by, _)| Reverse(*by));
        out.extend(best.into_iter().take(PER_LISTEN_ADDR).map(|(_, addr)| addr));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: &str = "10.0.0.1:35995";
    const B4: &str = "10.0.0.2:35995";
    const A6: &str = "[2001:db8:a::1]:35995";

    /// The connections by name, each with its last observation.
    #[derive(Default)]
    struct Conns(BTreeMap<String, (SocketAddr, IpAddr, Multiaddr)>);

    impl Conns {
        fn see(&mut self, name: impl ToString, local: &str, remote: &str, observed: &str) {
            let local = local.parse().unwrap();
            let observed: Multiaddr = observed.parse().unwrap();
            if let Some(observed) = observed_addr(&observed.to_vec(), local) {
                let remote = remote.parse().unwrap();
                self.0.insert(name.to_string(), (local, remote, observed));
            }
        }

        fn show(&self) -> String {
            let all = self
                .0
                .values()
                .map(|(local, remote, observed)| Observation {
                    local: *local,
                    remote: *remote,
                    observed: observed.clone(),
                });
            let addrs = external_addrs(all);
            let addrs: Vec<String> = addrs.iter().map(Multiaddr::to_string).collect();
            addrs.join(" ")
        }
    }

    fn v4(host: usize) -> String {
        format!("198.51.100.{host}")
    }

    /// The `n`th of the addresses that others make up.
    fn x(n: usize) -> String {
        format!("/ip4/203.0.113.{n}/tcp/35995")
    }

    fn xs(all: &[usize]) -> String {
        let all: Vec<String> = all.iter().map(|n| x(*n)).collect();
        all.join(" ")
    }

    /// Which addresses count, printed by the `observedaddrs.Manager` of go-libp2p v0.52.0.
    #[test]
    fn addresses_count_like_in_go_libp2p() {
        let mut conns = Conns::default();
        for host in 1..=3 {
            conns.see(host, A4, &v4(host), &x(1));
        }
        assert_eq!(conns.show(), "");
        conns.see(4, A4, &v4(3), &x(1));
        assert_eq!(conns.show(), "", "one of them twice");
        conns.see(5, B4, &v4(4), &x(1));
        assert_eq!(conns.show(), "", "one at another address of ours");
        conns.see(7, A4, &v4(4), &x(1));
        assert_eq!(conns.show(), x(1));
        conns.0.remove("3").unwrap();
        assert_eq!(conns.show(), x(1), "one of the two of a host has ended");
        conns.0.remove("4").unwrap();
        assert_eq!(conns.show(), "", "both have ended");

        let mut conns = Conns::default();
        let seen = "/ip6/2001:db8::9/tcp/1";
        for net in 0x101..=0x104 {
            conns.see(net, A6, &format!("2001:db8:1:{net:x}::1"), seen);
        }
        assert_eq!(conns.show(), "", "one /56");
        for net in [0x200, 0x300, 0x400] {
            conns.see(net, A6, &format!("2001:db8:1:{net:x}::1"), seen);
        }
        assert_eq!(conns.show(), seen, "four of them");

        let mut conns = Conns::default();
        for n in 1..=9 {
            for host in 1..=4 {
                conns.see(host, A4, &v4(host), &x(n));
            }
        }
        assert_eq!(conns.show(), x(9), "only the last one of each connection");
        conns.see(1, A4, &v4(1), "/ip4/127.0.0.1/tcp/1");
        assert_eq!(conns.show(), x(9), "an address that cannot be is no answer");
        conns.see(1, A4, &v4(1), &x(1));
        assert_eq!(conns.show(), "");

        let mut conns = Conns::default();
        for n in 1..=9 {
            for host in 1..=4 {
                conns.see(format!("{n} {host}"), A4, &v4(host), &x(10 - n));
            }
        }
        assert_eq!(conns.show(), xs(&[1, 2, 3]), "the first three");
        conns.see("fifth", A4, &v4(5), &x(7));
        assert_eq!(conns.show(), xs(&[7, 1, 2]), "most observers first");
        for host in 1..=4 {
            conns.see(format!("b {host}"), B4, &v4(host), &x(8));
        }
        assert_eq!(conns.show(), xs(&[7, 1, 2, 8]), "each has its three");
    }

    /// What becomes of an address that four observers agree on, from the same program.
    #[test]
    fn an_observed_address_must_fit_the_connection() {
        for (local, seen, counts_as) in [
            (A4, "/ip4/203.0.113.9/tcp/1", "/ip4/203.0.113.9/tcp/1"),
            (A4, "/ip6/::ffff:203.0.113.9/tcp/1", ""),
            (A4, "/ip6/2001:db8::9/tcp/1", ""),
            (A4, "/ip4/203.0.113.9/udp/1", ""),
            (A4, "/ip4/203.0.113.9", ""),
            (A4, "/dns4/a.example/tcp/1", ""),
            (A4, "/ip4/203.0.113.9/tcp/1/ws", "/ip4/203.0.113.9/tcp/1"),
            (A4, "/ip4/203.0.113.9/tcp/1/p2p-circuit", ""),
            (A4, "/ip4/0.0.0.0/tcp/1", "/ip4/0.0.0.0/tcp/1"),
            (A4, "/ip4/127.0.0.1/tcp/1", ""),
            (A4, "/ip4/10.1.1.1/tcp/1", "/ip4/10.1.1.1/tcp/1"),
            (A6, "/ip4/203.0.113.9/tcp/1", ""),
            (
                A6,
                "/ip6/::ffff:203.0.113.9/tcp/1",
                "/ip6/::ffff:203.0.113.9/tcp/1",
            ),
            (A6, "/ip6/2001:db8::9/tcp/1", "/ip6/2001:db8::9/tcp/1"),
            (A6, "/ip6/::1/tcp/1", ""),
            (A6, "/ip6/::ffff:127.0.0.1/tcp/1", ""),
            (A6, "/ip6/64:ff9b::1/tcp/1", ""),
            (A6, "/ip6/64:ff9b:1:2::1/tcp/1", ""),
            (A6, "/ip6/64:ff9b:0:1::1/tcp/1", "/ip6/64:ff9b:0:1::1/tcp/1"),
            (A6, "/ip6/64:ff9b:2::1/tcp/1", "/ip6/64:ff9b:2::1/tcp/1"),
            (A6, "/ip6/::/tcp/1", "/ip6/::/tcp/1"),
            (A6, "/ip6zone/x/ip6/2001:db8::9/tcp/1", ""),
        ] {
            let mut conns = Conns::default();
            for host in 1..=4 {
                let remote = match local {
                    A6 => format!("2001:db8:1:{host}00::1"),
                    _ => v4(host),
                };
                conns.see(host, local, &remote, seen);
            }
            assert_eq!(conns.show(), counts_as, "{seen} at {local}");
        }
    }
}
