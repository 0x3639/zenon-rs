//! Origin-group helpers shared by the P2P stacks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// IPv4 address an IPv6 transition address is routed to, for the two mechanisms whose `/48`
/// would otherwise let one IPv4 host spread over many IPv6 origin groups (`tunneledIPv4`):
///
/// - 6to4 (RFC 3056, `2002::/16`): bytes 2..6 are the IPv4 the traffic is encapsulated to.
/// - Teredo (RFC 4380, `2001:0::/32`): bytes 12..16 are the client's NAT-external IPv4, inverted.
///   Bytes 4..8 name the server, which the client picks freely, so they identify nobody.
///
/// The other IPv4-embedding forms (NAT64, SIIT, IPv4-compatible, ISATAP) already fit in one
/// `/48`.
#[must_use]
pub fn tunneled_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let o = ip.octets();
    match o {
        [0x20, 0x02, a, b, c, d, ..] => Some(Ipv4Addr::new(a, b, c, d)),
        [0x20, 0x01, 0, 0, ..] => Some(Ipv4Addr::new(!o[12], !o[13], !o[14], !o[15])),
        _ => None,
    }
}

/// IPv4 address whose `/16` is the origin group of `ip`: `ip` itself when it is IPv4 or
/// IPv4-mapped, else the IPv4 it tunnels to. `None` means `ip` groups by its IPv6 `/48`.
///
/// Only for grouping. Whether an address is exempt from a limit is decided on the address as
/// observed: an embedded private or loopback IPv4 is never a valid tunnel endpoint.
#[must_use]
pub fn origin_ipv4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().or_else(|| tunneled_ipv4(v6)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modern::backend::subnet_key;

    fn key(ip: &str) -> String {
        subnet_key(Some(ip.parse::<IpAddr>().expect("test IP")))
    }

    /// `2002:V4ADDR:<subnet>::<host>` (RFC 3056).
    fn six_to_four(v4: Ipv4Addr, subnet: u16, host: u64) -> IpAddr {
        let mut o = [0u8; 16];
        o[..2].copy_from_slice(&[0x20, 0x02]);
        o[2..6].copy_from_slice(&v4.octets());
        o[6..8].copy_from_slice(&subnet.to_be_bytes());
        o[8..].copy_from_slice(&host.to_be_bytes());
        IpAddr::V6(Ipv6Addr::from(o))
    }

    /// `2001:0:<server>:<flags>:<!port>:<!client>` (RFC 4380).
    fn teredo(server: Ipv4Addr, client: Ipv4Addr, flags: u16, port: u16) -> IpAddr {
        let mut o = [0u8; 16];
        o[..2].copy_from_slice(&[0x20, 0x01]);
        o[4..8].copy_from_slice(&server.octets());
        o[8..10].copy_from_slice(&flags.to_be_bytes());
        o[10..12].copy_from_slice(&(!port).to_be_bytes());
        o[12..].copy_from_slice(&client.octets().map(|b| !b));
        IpAddr::V6(Ipv6Addr::from(o))
    }

    // Go TestAddressBuildersMatchRFCLayouts.
    #[test]
    fn address_builders_match_rfc_layouts() {
        assert_eq!(
            teredo(
                Ipv4Addr::new(65, 54, 227, 120),
                Ipv4Addr::new(192, 0, 2, 45),
                0x8000,
                40000
            ),
            "2001:0:4136:e378:8000:63bf:3fff:fdd2"
                .parse::<IpAddr>()
                .unwrap()
        );
        assert_eq!(
            six_to_four(Ipv4Addr::new(203, 0, 113, 5), 1, 1),
            "2002:cb00:7105:1::1".parse::<IpAddr>().unwrap()
        );
    }

    // Go TestOriginGroup6to4UsesEmbeddedIPv4Slash16 and
    // TestOriginGroup6to4ExemptionIgnoresEmbeddedIPv4 (group half).
    #[test]
    fn six_to_four_groups_with_embedded_ipv4_slash16() {
        let native = key("203.0.113.5");
        assert_eq!(native, "4:203.0");
        for (ip, want) in [
            ("2002:cb00:7101::1", "4:203.0"),
            ("2002:cb00:7102::1", "4:203.0"),
            ("2002:cb00:ffff:abcd:1:2:3:4", "4:203.0"),
            ("2002:cb00:0000::1", "4:203.0"),
            ("2002:cb01:7101::1", "4:203.1"),
            ("2002:c633:6407::1", "4:198.51"),
            ("2002:0a00:0001::1", "4:10.0"),
            ("2002:7f00:0001::1", "4:127.0"),
            ("2002:c0a8:0101::1", "4:192.168"),
            ("2002:ac10:0001::1", "4:172.16"),
            ("2002:a9fe:0101::1", "4:169.254"),
            ("2002:0000:0000::1", "4:0.0"),
        ] {
            assert_eq!(key(ip), want, "{ip}");
        }
    }

    // Go TestOriginGroupTeredoUsesClientIPv4Slash16.
    #[test]
    fn teredo_groups_with_client_ipv4_slash16() {
        assert_eq!(key("2001:0:4136:e378:8000:63bf:3fff:fdd2"), "4:192.0");
        for server in [[65, 54, 227, 120], [1, 1, 1, 1], [254; 4], [10, 0, 0, 1]] {
            let ip = teredo(server.into(), Ipv4Addr::new(203, 0, 113, 5), 0x8000, 40000);
            assert_eq!(subnet_key(Some(ip)), "4:203.0", "server {server:?}");
        }
        for (client, want) in [
            ([10, 0, 0, 1], "4:10.0"),
            ([127, 0, 0, 1], "4:127.0"),
            ([192, 168, 1, 1], "4:192.168"),
            ([169, 254, 1, 1], "4:169.254"),
        ] {
            let ip = teredo([65, 54, 227, 120].into(), client.into(), 0, 1);
            assert_eq!(subnet_key(Some(ip)), want, "client {client:?}");
        }
    }

    // Go TestOriginGroupTunnelPrefixBoundaries, TestOriginGroupNativeIPv6Unchanged and
    // TestOriginGroupOtherIPv4EmbeddingForms.
    #[test]
    fn only_exact_tunnel_prefixes_fold_to_ipv4() {
        for (ip, want) in [
            ("2003:cb00:7101::1", "6:2003cb007101"),
            ("2000:cb00:7101::1", "6:2000cb007101"),
            ("2102:cb00:7101::1", "6:2102cb007101"),
            ("2a02:2002:cb00::1", "6:2a022002cb00"),
            ("2001:1:4136:e378:8000:63bf:3fff:fdd2", "6:200100014136"),
            ("2001:100:4136:e378:8000:63bf:3fff:fdd2", "6:200101004136"),
            ("2001:db8:1234:5678:8000:63bf:3fff:fdd2", "6:20010db81234"),
            ("2000:0:4136:e378:8000:63bf:3fff:fdd2", "6:200000004136"),
            ("2606:4700:1234:5678:9abc:def0:1234:5678", "6:260647001234"),
            ("fd00:1234:5678::1", "6:fd0012345678"),
            ("::1", "6:000000000000"),
            ("::ffff:203.0.113.5", "4:203.0"),
            ("::ffff:10.0.0.1", "4:10.0"),
            ("64:ff9b::cb00:7105", "6:0064ff9b0000"),
            ("64:ff9b:1::cb00:7105", "6:0064ff9b0001"),
            ("::ffff:0:cb00:7105", "6:000000000000"),
            ("::cb00:7105", "6:000000000000"),
            ("2001:db8:1234:5678:0:5efe:cb00:7105", "6:20010db81234"),
        ] {
            assert_eq!(key(ip), want, "{ip}");
        }
    }

    // Go TestOriginGroupTunnelSplitResistance: one IPv4 /16 sweeping every 6to4 /48 it owns, or
    // every Teredo server value, stays in one group.
    #[test]
    fn tunnel_prefixes_cannot_split_one_ipv4_slash16() {
        for i in 0..=u16::MAX {
            let [a, b] = i.to_be_bytes();
            let mix = u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let [m0, m1, m2, m3, ..] = mix.to_be_bytes();
            let sub = u16::from_be_bytes([m0, m1]);
            let ip = six_to_four(Ipv4Addr::new(203, 0, a, b), sub, mix);
            assert_eq!(subnet_key(Some(ip)), "4:203.0", "{ip}");
            let ip = teredo(
                Ipv4Addr::new(a, b, m0, m1),
                Ipv4Addr::new(203, 0, m2, m3),
                sub,
                i,
            );
            assert_eq!(subnet_key(Some(ip)), "4:203.0", "{ip}");
        }
    }
}
