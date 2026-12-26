//! Sender-aware filtering of node records relayed in NEIGHBORS replies
//! (go-zenon-v1 `internal/p2p/legacy/discv4_relay.go`).
//!
//! Every relayed record is a third-party claim. Unfiltered, a public discovery peer can make
//! this node send signed PINGs and open TCP dials to loopback, LAN or cloud-metadata endpoints
//! of its choosing. Two classifications answer different questions and err in opposite
//! directions:
//!
//! - Sender trust ([`sender_trust`]) grants privileges, so it is narrow: only loopback, RFC
//!   1918, ULA and link-local sources count as near. NAT64, CGNAT (100.64/10) and site-local
//!   sources are public, because they do not prove a routing domain shared with this host.
//! - Destination scope ([`ip_scope`]) withholds privileges, so it is broad: CGNAT, site-local
//!   and local-use NAT64 count as LAN, and the IANA special-purpose blocks are only accepted
//!   from a loopback or LAN sender (local devnets relay documentation ranges).
//!
//! IPv4-mapped IPv6 is classified as its IPv4 address on both sides, and a NAT64 well-known
//! prefix destination by the IPv4 address it is translated to.
//!
//! Besides, nobody may name a broadcast address of a network this host is attached to. Which
//! addresses that are depends on the host, see [`super::networks`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::node::normalize_ip;

/// Reachability class of a relayed destination IP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IpScope {
    /// Never a valid probe or dial target.
    Invalid,
    /// This host.
    Loopback,
    /// A private, shared or link-local routing domain.
    Lan,
    /// IANA special-purpose, not a globally routable host.
    Special,
    /// Globally routable unicast.
    Public,
}

/// How far a relaying peer is trusted to name local endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SenderTrust {
    /// May relay public destinations only.
    Public,
    /// May also relay LAN and special destinations.
    Lan,
    /// May also relay loopback destinations.
    Loopback,
}

zenon_common::define_error! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RelayError {
        InvalidIp => "discv4: relayed IP is not a valid unicast target",
        Broadcast => "discv4: relayed IP is a broadcast address of an attached IPv4 subnet",
        ZeroPort => "discv4: relayed node has UDP port 0",
        Loopback => "discv4: loopback IP relayed by non-loopback sender",
        Lan => "discv4: LAN IP relayed by non-LAN sender",
        Special => "discv4: special-purpose IP relayed by non-LAN sender",
    }
}

/// IANA special-purpose IPv4 blocks that are not globally routable host addresses.
///
/// 192.0.0.0/24 (like 2001::/23 below) is excluded whole: the few entries inside it that IANA
/// marks globally reachable are anycast protocol services, never a host that runs a node.
const SPECIAL_V4: [(Ipv4Addr, u32); 10] = [
    (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF protocol assignments
    (Ipv4Addr::new(192, 0, 2, 0), 24),    // TEST-NET-1
    (Ipv4Addr::new(192, 31, 196, 0), 24), // AS112-v4
    (Ipv4Addr::new(192, 52, 193, 0), 24), // AMT
    (Ipv4Addr::new(192, 88, 99, 0), 24),  // deprecated 6to4 relay anycast
    (Ipv4Addr::new(192, 175, 48, 0), 24), // direct delegation AS112
    (Ipv4Addr::new(198, 18, 0, 0), 15),   // benchmarking
    (Ipv4Addr::new(198, 51, 100, 0), 24), // TEST-NET-2
    (Ipv4Addr::new(203, 0, 113, 0), 24),  // TEST-NET-3
    (Ipv4Addr::new(240, 0, 0, 0), 4),     // reserved
];

const CGNAT_V4: (Ipv4Addr, u32) = (Ipv4Addr::new(100, 64, 0, 0), 10);
const NAT64_WELL_KNOWN: (Ipv6Addr, u32) = (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96);
const GLOBAL_UNICAST_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);

/// LAN destinations beyond ULA and link-local. Neither earns its senders LAN trust.
const LAN_V6: [(Ipv6Addr, u32); 2] = [
    (Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10), // RFC 3879 deprecated site-local
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48), // RFC 8215 local-use translation
];

const SPECIAL_V6: [(Ipv6Addr, u32); 4] = [
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23), // IETF protocol assignments
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // documentation
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20), // documentation (RFC 9637)
];

/// An IPv4 network: its first address and the length of its prefix.
pub(crate) type Network = (Ipv4Addr, u32);

/// The host bits of a network with a prefix of `bits`.
pub(crate) fn host_mask(bits: u32) -> u32 {
    u32::MAX.checked_shr(bits).unwrap_or(0)
}

fn in_v4(ip: Ipv4Addr, (net, bits): Network) -> bool {
    (u32::from(ip) ^ u32::from(net)) & !host_mask(bits) == 0
}

fn in_v6(ip: Ipv6Addr, (net, bits): (Ipv6Addr, u32)) -> bool {
    (u128::from(ip) ^ u128::from(net)) >> (128 - bits) == 0
}

/// Classifies the UDP source IP of a discovery peer.
pub(crate) fn sender_trust(sender: IpAddr) -> SenderTrust {
    let (loopback, lan) = match normalize_ip(sender) {
        IpAddr::V4(ip) => (ip.is_loopback(), ip.is_private() || ip.is_link_local()),
        IpAddr::V6(ip) => (
            ip.is_loopback(),
            ip.is_unique_local() || ip.is_unicast_link_local(),
        ),
    };
    if loopback {
        SenderTrust::Loopback
    } else if lan {
        SenderTrust::Lan
    } else {
        SenderTrust::Public
    }
}

/// Classifies where a probe or dial to a relayed record would land.
pub(crate) fn ip_scope(ip: IpAddr) -> IpScope {
    match normalize_ip(ip) {
        IpAddr::V4(ip) => scope_v4(ip),
        IpAddr::V6(ip) => scope_v6(ip),
    }
}

fn scope_v4(ip: Ipv4Addr) -> IpScope {
    // 0.0.0.0/8 ("this network") covers the unspecified address.
    if ip.octets()[0] == 0 || ip.is_multicast() || ip.is_broadcast() {
        IpScope::Invalid
    } else if ip.is_loopback() {
        IpScope::Loopback
    } else if ip.is_private() || ip.is_link_local() || in_v4(ip, CGNAT_V4) {
        IpScope::Lan
    } else if SPECIAL_V4.iter().any(|&net| in_v4(ip, net)) {
        IpScope::Special
    } else {
        IpScope::Public
    }
}

fn scope_v6(ip: Ipv6Addr) -> IpScope {
    if ip.is_unspecified() || ip.is_multicast() {
        IpScope::Invalid
    } else if ip.is_loopback() {
        IpScope::Loopback
    } else if in_v6(ip, NAT64_WELL_KNOWN) {
        // RFC 6052: the translator delivers to the embedded IPv4 address.
        scope_v4(Ipv4Addr::from(u128::from(ip) as u32))
    } else if ip.is_unique_local()
        || ip.is_unicast_link_local()
        || LAN_V6.iter().any(|&net| in_v6(ip, net))
    {
        IpScope::Lan
    } else if !in_v6(ip, GLOBAL_UNICAST_V6) || SPECIAL_V6.iter().any(|&net| in_v6(ip, net)) {
        IpScope::Special
    } else {
        IpScope::Public
    }
}

/// Reports whether `ip` is the last address of one of the `attached` networks, which is its
/// broadcast address, or the first, which some systems treat as one too. A /31 has only hosts
/// (RFC 3021), and so has a /32. The same address can be a host of a network of another size.
fn is_directed_broadcast(ip: IpAddr, attached: &[Network]) -> bool {
    let IpAddr::V4(ip) = normalize_ip(ip) else {
        return false;
    };
    attached.iter().any(|&(net, bits)| {
        let mask = host_mask(bits);
        let host = u32::from(ip) & mask;
        bits < 31 && in_v4(ip, (net, bits)) && (host == 0 || host == mask)
    })
}

/// Checks whether a record for `(ip, udp)`, relayed by the discovery peer at `sender`, is an
/// acceptable probe and dial target. `attached` are the networks this host is attached to.
pub(crate) fn check_relay(
    sender: IpAddr,
    ip: IpAddr,
    udp: u16,
    attached: &[Network],
) -> Result<(), RelayError> {
    if udp == 0 {
        return Err(RelayError::ZeroPort);
    }
    match (ip_scope(ip), sender_trust(sender)) {
        (IpScope::Invalid, _) => Err(RelayError::InvalidIp),
        _ if is_directed_broadcast(ip, attached) => Err(RelayError::Broadcast),
        (IpScope::Loopback, SenderTrust::Public | SenderTrust::Lan) => Err(RelayError::Loopback),
        (IpScope::Lan, SenderTrust::Public) => Err(RelayError::Lan),
        (IpScope::Special, SenderTrust::Public) => Err(RelayError::Special),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// The IPv4-mapped IPv6 form of an IPv4 literal.
    fn mapped(s: &str) -> IpAddr {
        IpAddr::V6(s.parse::<Ipv4Addr>().unwrap().to_ipv6_mapped())
    }

    /// Go `relaySenders`, without the nil and malformed ones an `IpAddr` cannot hold.
    fn senders() -> Vec<(SenderTrust, IpAddr)> {
        use SenderTrust::{Lan, Loopback, Public};
        vec![
            (Public, ip("8.8.8.8")),
            (Public, mapped("8.8.8.8")),
            (Public, ip("2606:4700:4700::1111")),
            (Public, ip("64:ff9b::808:808")),
            (Public, ip("64:ff9b::a00:14")),
            (Public, ip("64:ff9b::7f00:1")),
            (Public, ip("64:ff9b:1::a00:14")),
            (Public, ip("64:ff9b:1:ffff::c0a8:101")),
            (Public, ip("100.64.0.20")),
            (Public, ip("100.127.255.254")),
            (Public, mapped("100.64.0.20")),
            (Public, ip("fec0::20")),
            (Public, ip("::a00:14")),
            (Public, ip("192.0.2.7")),
            (Public, ip("192.0.0.9")),
            (Public, ip("2001:db8::7")),
            (Public, ip("2002:a00:1::1")),
            (Public, ip("224.0.0.1")),
            (Public, ip("0.0.0.0")),
            (Public, ip("::")),
            (Lan, ip("10.0.0.1")),
            (Lan, mapped("10.0.0.1")),
            (Lan, ip("172.16.0.1")),
            (Lan, ip("172.31.255.254")),
            (Lan, ip("192.168.1.20")),
            (Lan, ip("169.254.10.1")),
            (Lan, mapped("169.254.10.1")),
            (Lan, ip("fc00::20")),
            (Lan, ip("fd00::20")),
            (Lan, ip("fe80::20")),
            (Loopback, ip("127.0.0.1")),
            (Loopback, ip("127.1.2.3")),
            (Loopback, mapped("127.0.0.1")),
            (Loopback, ip("::1")),
        ]
    }

    /// Go `relayIPCases`: the expected error from a sender follows from the scope alone.
    fn destinations() -> Vec<(IpAddr, IpScope)> {
        use IpScope::{Invalid, Lan, Loopback, Public, Special};
        vec![
            (ip("0.0.0.0"), Invalid),
            (ip("0.1.2.3"), Invalid),
            (ip("255.255.255.255"), Invalid),
            (ip("224.0.0.1"), Invalid),
            (ip("239.255.255.250"), Invalid),
            (mapped("0.0.0.0"), Invalid),
            (mapped("255.255.255.255"), Invalid),
            (mapped("224.0.0.251"), Invalid),
            (ip("::"), Invalid),
            (ip("ff02::1"), Invalid),
            (ip("ff05::2"), Invalid),
            (ip("ff0e::1"), Invalid),
            (ip("64:ff9b::e000:1"), Invalid),
            (ip("127.0.0.1"), Loopback),
            (ip("127.255.255.254"), Loopback),
            (mapped("127.0.0.1"), Loopback),
            (ip("::1"), Loopback),
            (ip("64:ff9b::7f00:1"), Loopback),
            (ip("10.0.0.1"), Lan),
            (ip("172.16.0.0"), Lan),
            (ip("172.31.255.255"), Lan),
            (ip("192.168.1.1"), Lan),
            (ip("100.64.0.0"), Lan),
            (ip("100.127.255.255"), Lan),
            (ip("169.254.169.254"), Lan),
            (mapped("10.0.0.1"), Lan),
            (mapped("169.254.169.254"), Lan),
            (mapped("100.100.100.100"), Lan),
            (ip("fc00::1"), Lan),
            (ip("fd12:3456:789a::1"), Lan),
            (ip("fe80::1"), Lan),
            (ip("fec0::1"), Lan),
            (ip("64:ff9b:1::a00:1"), Lan),
            (ip("64:ff9b::a00:1"), Lan),
            (ip("64:ff9b::a9fe:a9fe"), Lan),
            (ip("192.0.2.1"), Special),
            (ip("198.51.100.1"), Special),
            (ip("203.0.113.1"), Special),
            (ip("198.19.255.255"), Special),
            (ip("192.0.0.8"), Special),
            (ip("192.88.99.1"), Special),
            (ip("192.175.48.1"), Special),
            (ip("240.0.0.1"), Special),
            (ip("255.255.255.254"), Special),
            (mapped("203.0.113.5"), Special),
            (ip("2001:db8::1"), Special),
            (ip("3fff::1"), Special),
            (ip("2002:a00:1::1"), Special),
            (ip("2001::1"), Special),
            (ip("2001:20::1"), Special),
            (ip("100::1"), Special),
            (ip("::a00:1"), Special),
            (ip("::7f00:1"), Special),
            (ip("5f00::1"), Special),
            (ip("4000::1"), Special),
            (ip("64:ff9b::c000:201"), Special),
            (ip("8.8.8.8"), Public),
            (ip("100.63.255.255"), Public),
            (ip("100.128.0.0"), Public),
            (ip("172.15.255.255"), Public),
            (ip("172.32.0.0"), Public),
            (ip("192.0.1.1"), Public),
            (ip("1.0.0.1"), Public),
            (ip("223.255.255.255"), Public),
            (mapped("8.8.8.8"), Public),
            (ip("2606:4700:4700::1111"), Public),
            (ip("2a00:1450:4001::1"), Public),
            (ip("2001:200::1"), Public),
            (ip("64:ff9b::808:808"), Public),
            // Go `TestRelaySpecialUseExclusionPolicy`: 192.0.0.0/24 and 2001::/23 are excluded
            // whole, and their neighbours are not.
            (ip("192.0.0.0"), Special),
            (ip("192.0.0.1"), Special),
            (ip("192.0.0.9"), Special),
            (ip("192.0.0.10"), Special),
            (ip("192.0.0.170"), Special),
            (ip("192.0.0.255"), Special),
            (mapped("192.0.0.9"), Special),
            (ip("191.255.255.255"), Public),
            (ip("192.0.1.0"), Public),
            (ip("2001:1::1"), Special),
            (ip("2001:1::2"), Special),
            (ip("2001:2::1"), Special),
            (ip("2001:3::1"), Special),
            (ip("2001:4:112::1"), Special),
            (ip("2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff"), Special),
            (ip("2000:ffff:ffff:ffff:ffff:ffff:ffff:ffff"), Public),
        ]
    }

    /// Ports of Go `TestRelaySenderTrustClassification`,
    /// `TestRelayDestinationScopeClassification`, `TestCheckRelayIPSenderMatrix`,
    /// `TestCheckRelayIPTranslatedAndCGNATSendersArePublic` and
    /// `TestRelaySpecialUseExclusionPolicy`.
    #[test]
    fn relay_sender_and_destination_matrix() {
        for (want, sender) in senders() {
            assert_eq!(sender_trust(sender), want, "sender {sender}");
        }
        for (dest, scope) in destinations() {
            assert_eq!(ip_scope(dest), scope, "destination {dest}");
            for (trust, sender) in senders() {
                let want = match (scope, trust) {
                    (IpScope::Invalid, _) => Err(RelayError::InvalidIp),
                    (IpScope::Loopback, SenderTrust::Loopback) => Ok(()),
                    (IpScope::Loopback, _) => Err(RelayError::Loopback),
                    (IpScope::Lan, SenderTrust::Public) => Err(RelayError::Lan),
                    (IpScope::Special, SenderTrust::Public) => Err(RelayError::Special),
                    _ => Ok(()),
                };
                let got = check_relay(sender, dest, 30303, &[]);
                assert_eq!(got, want, "{sender} -> {dest}");
            }
        }
    }

    fn networks(list: &[&str]) -> Vec<Network> {
        let parse = |s: &&str| {
            let (net, bits) = s.split_once('/').unwrap();
            (net.parse().unwrap(), bits.parse().unwrap())
        };
        list.iter().map(parse).collect()
    }

    /// Port of Go `TestRelayIsDirectedBroadcast`. An `Ipv4Addr` cannot name the IPv6 network of one
    /// case.
    #[test]
    fn first_and_last_address_of_an_attached_network_are_broadcast() {
        for (dest, attached, want) in [
            ("172.18.0.255", &["172.18.0.0/24"][..], true),
            ("172.18.0.255", &["172.18.0.0/16"], false),
            ("172.18.0.255", &["172.18.0.254/31"], false),
            ("172.18.0.255", &["172.18.0.255/32"], false),
            ("172.18.0.254", &["172.18.0.254/31"], false),
            ("172.18.255.255", &["172.18.0.0/16"], true),
            ("172.18.0.0", &["172.18.0.0/24"], true),
            ("172.18.0.0", &["172.18.0.0/16"], true),
            ("172.18.1.0", &["172.18.0.0/16"], false),
            ("172.18.1.0", &["172.18.0.0/24"], false),
            ("172.18.1.255", &["172.18.0.0/24"], false),
            ("10.0.0.3", &["10.0.0.0/30"], true),
            ("10.0.0.0", &["10.0.0.0/30"], true),
            ("10.0.0.2", &["10.0.0.0/30"], false),
            ("127.255.255.255", &["127.0.0.0/8"], true),
            ("8.8.8.7", &["8.8.8.0/29"], true),
            ("8.8.8.6", &["8.8.8.0/29"], false),
            ("172.18.0.255", &["10.0.0.0/8", "172.18.0.0/24"], true),
            ("172.18.0.255", &[], false),
            ("fd00::ff", &["172.18.0.0/24"], false),
            ("172.18.0.255", &["0.0.0.0/0"], false),
        ] {
            let got = is_directed_broadcast(ip(dest), &networks(attached));
            assert_eq!(got, want, "{dest} on {attached:?}");
        }
    }

    /// Port of Go `TestCheckRelayIPDirectedBroadcastDependsOnAttachedPrefix`.
    #[test]
    fn broadcast_addresses_are_refused_from_every_sender() {
        let check = |sender, dest, attached| check_relay(sender, dest, 30303, &networks(attached));
        for (attached, want) in [
            (&["172.18.0.0/24"][..], Err(RelayError::Broadcast)),
            (&["172.18.0.0/16"], Ok(())),
            (&["172.18.0.254/31"], Ok(())),
            (&["172.18.0.255/32"], Ok(())),
            (&["10.0.0.0/8"], Ok(())),
            (&[], Ok(())),
        ] {
            for dest in [ip("172.18.0.255"), mapped("172.18.0.255")] {
                for sender in [
                    ip("172.18.0.2"),
                    mapped("172.18.0.2"),
                    ip("10.0.0.1"),
                    ip("127.0.0.1"),
                ] {
                    let got = check(sender, dest, attached);
                    assert_eq!(got, want, "{sender} -> {dest} on {attached:?}");
                }
            }
        }
        let public = &["8.8.8.0/29"];
        let sender = ip("1.1.1.1");
        let refused = Err(RelayError::Broadcast);
        assert_eq!(check(sender, ip("8.8.8.7"), public), refused);
        assert_eq!(check(sender, ip("8.8.8.6"), public), Ok(()));
        // What the address is comes before who names it.
        assert_eq!(check(sender, ip("10.0.0.255"), &["10.0.0.0/24"]), refused);
        assert_eq!(
            check(ip("127.0.0.1"), ip("255.255.255.255"), &["172.18.0.0/16"]),
            Err(RelayError::InvalidIp)
        );
    }

    /// Port of Go `TestCheckRelayNode`.
    #[test]
    fn zero_udp_port_is_checked_first() {
        let public = ip("8.8.8.8");
        let loopback = ip("127.0.0.1");
        for (sender, dest) in [(loopback, public), (public, loopback)] {
            let got = check_relay(sender, dest, 0, &[]);
            assert_eq!(got, Err(RelayError::ZeroPort));
        }
        assert_eq!(
            RelayError::Special.to_string(),
            "discv4: special-purpose IP relayed by non-LAN sender"
        );
    }
}
