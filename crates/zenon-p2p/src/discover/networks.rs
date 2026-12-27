//! The IPv4 networks this host is attached to, which [`super::relay`] needs to recognize
//! broadcast addresses (go-zenon-v1 `ifacePrefixCache`, `internal/p2p/legacy/discv4_relay.go`).
//!
//! Go asks the kernel for the addresses of the interfaces. The standard library has no such call,
//! so they are read from the routing tables in `/proc/net/fib_trie`, which only Linux has. **On
//! other platforms no network is known**, and a relayed broadcast address passes for a host.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zenon_common::sync::Mutex;

use super::relay::{host_mask, Network};

/// How stale the networks may be. They rarely change, while every FINDNODE needs them.
const TTL: Duration = Duration::from_secs(30);
const FIB_TRIE: &str = "/proc/net/fib_trie";

type Load = Box<dyn Fn() -> io::Result<Vec<Network>> + Send + Sync>;

/// The attached networks, read again once [`TTL`] has passed.
pub(crate) struct AttachedNetworks {
    load: Load,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    /// `None` until the first use.
    expires: Option<Instant>,
    networks: Arc<[Network]>,
}

impl AttachedNetworks {
    pub(crate) fn of_host() -> Self {
        Self::new(|| {
            if !cfg!(target_os = "linux") {
                return Ok(Vec::new());
            }
            parse_fib_trie(BufReader::new(File::open(FIB_TRIE)?))
        })
    }

    pub(crate) fn new(load: impl Fn() -> io::Result<Vec<Network>> + Send + Sync + 'static) -> Self {
        Self {
            load: Box::new(load),
            cache: Mutex::default(),
        }
    }

    /// Returns the networks. If they cannot be read, the previous ones stay for another [`TTL`].
    pub(crate) fn get(&self, now: Instant) -> Arc<[Network]> {
        let mut cache = self.cache.lock();
        if cache.expires.is_none_or(|expires| now >= expires) {
            if let Ok(networks) = (self.load)() {
                cache.networks = networks.into();
            }
            cache.expires = Some(now + TTL);
        }
        Arc::clone(&cache.networks)
    }
}

/// Reads the networks that have a broadcast address from the kernel's routing tables, where each
/// address is followed by its routes:
///
/// ```text
/// |-- 172.18.0.0
///    /16 link UNICAST
/// |-- 172.18.0.2
///    /32 host LOCAL
/// |-- 172.18.255.255
///    /32 link BROADCAST
/// ```
///
/// These three are what the kernel enters for an interface address `172.18.0.2/16`; the network of
/// a loopback interface is `host LOCAL`. A network without the other two is only a route. One that
/// ends at the same address as an interface's network cannot be told from it, so its first address
/// counts as a broadcast address too.
///
/// The table of a router has many routes, so it is not read into memory as a whole.
fn parse_fib_trie(table: impl BufRead) -> io::Result<Vec<Network>> {
    let (mut networks, mut locals, mut broadcasts) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    // The address that the next routes belong to.
    let mut leaf: Option<Ipv4Addr> = None;
    for line in table.lines() {
        let line = line?;
        let line = line.trim();
        let Some(route) = line.strip_prefix('/') else {
            leaf = line.strip_prefix("|-- ").and_then(|l| l.parse().ok());
            continue;
        };
        let route = route.split_once(' ');
        let route = route.and_then(|(bits, kind)| Some((leaf?, bits.parse::<u32>().ok()?, kind)));
        let Some((addr, bits, kind)) = route else {
            continue;
        };
        match (bits, kind) {
            (32, "host LOCAL") => drop(locals.insert(addr)),
            (32, "link BROADCAST") => drop(broadcasts.insert(addr)),
            (_, "link UNICAST" | "host LOCAL") => drop(networks.insert((addr, bits))),
            _ => {}
        }
    }
    networks.retain(|&(net, bits)| {
        let last = Ipv4Addr::from(u32::from(net) | host_mask(bits));
        broadcasts.contains(&last) && locals.range(net..=last).next().is_some()
    });
    Ok(networks.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// `/proc/net/fib_trie` of a Linux 6.8 host with these addresses and routes:
    ///
    /// - 172.18.0.2/16, 10.0.0.129/24, 10.0.0.130/24, 198.51.100.5/30, 10.1.1.1/31, 10.2.2.2/32
    /// - 10.0.0.0/8, 10.0.0.192/26 and 192.0.2.0/24 on an interface, and a default route by a
    ///   gateway
    const FIB: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     +-- 0.0.0.0/4 2 0 2
        |-- 0.0.0.0
           /0 universe UNICAST
        +-- 10.0.0.0/14 2 0 2
           +-- 10.0.0.0/24 3 0 6
              |-- 10.0.0.0
                 /24 link UNICAST
                 /8 link UNICAST
              |-- 10.0.0.192
                 /26 link UNICAST
           |-- 10.1.1.0
              /31 link UNICAST
     |-- 172.18.0.0
        /16 link UNICAST
     +-- 192.0.0.0/5 2 0 2
        |-- 192.0.2.0
           /24 link UNICAST
        |-- 198.51.100.4
           /30 link UNICAST
Local:
  +-- 0.0.0.0/0 3 0 4
     +-- 10.0.0.0/14 3 0 5
        +-- 10.0.0.128/25 2 0 2
           +-- 10.0.0.128/30 2 0 2
              |-- 10.0.0.129
                 /32 host LOCAL
              |-- 10.0.0.130
                 /32 host LOCAL
           |-- 10.0.0.255
              /32 link BROADCAST
        |-- 10.1.1.1
           /32 host LOCAL
        |-- 10.2.2.2
           /32 host LOCAL
     +-- 127.0.0.0/8 2 0 2
        +-- 127.0.0.0/31 1 0 0
           |-- 127.0.0.0
              /8 host LOCAL
           |-- 127.0.0.1
              /32 host LOCAL
        |-- 127.255.255.255
           /32 link BROADCAST
     +-- 172.18.0.0/16 2 0 2
        |-- 172.18.0.2
           /32 host LOCAL
        |-- 172.18.255.255
           /32 link BROADCAST
     +-- 198.51.100.4/30 2 0 2
        |-- 198.51.100.5
           /32 host LOCAL
        |-- 198.51.100.7
           /32 link BROADCAST
";

    /// go-zenon-v1 `ifacePrefixCache` reports these networks on that host, 10.1.1.0/31 and
    /// 10.2.2.2/32.
    #[test]
    fn interface_networks_are_told_from_other_routes() {
        let want = [
            ([10, 0, 0, 0], 24),
            ([127, 0, 0, 0], 8),
            ([172, 18, 0, 0], 16),
            ([198, 51, 100, 4], 30),
        ]
        .map(|(net, bits)| (Ipv4Addr::from(net), bits));
        assert_eq!(parse_fib_trie(FIB.as_bytes()).unwrap(), want);

        for unusable in [
            "",
            "/24 link UNICAST",
            "|-- x\n/8 host LOCAL\n/x link BROADCAST",
        ] {
            assert_eq!(parse_fib_trie(unusable.as_bytes()).unwrap(), []);
        }
    }

    /// A route belongs to the address right before it, or to none.
    #[test]
    fn routes_without_an_address_are_ignored() {
        let table = |network: &str| {
            let host = "|-- 0.0.0.1\n/32 host LOCAL\n|-- 0.0.0.255\n/32 link BROADCAST\n";
            let table = format!("{host}{network}\n/24 link UNICAST\n");
            parse_fib_trie(table.as_bytes()).unwrap()
        };
        assert_eq!(table("|-- 0.0.0.0"), [(Ipv4Addr::UNSPECIFIED, 24)]);
        assert_eq!(table("|-- 0.0.0.0\n/8 link UNICAST").len(), 1);
        for elsewhere in ["|-- x", "|--", "+-- 0.0.0.0/24 2 0 2", "Local:", "", "?"] {
            assert_eq!(table(elsewhere), [], "{elsewhere:?}");
            let after = format!("|-- 0.0.0.0\n{elsewhere}");
            assert_eq!(table(&after), [], "{after:?}");
        }
    }

    /// Port of Go `TestRelayIfacePrefixCacheTTL`.
    #[test]
    fn networks_are_read_again_after_a_while() {
        let loads = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&loads);
        let network = |bits| (Ipv4Addr::new(172, 18, 0, 0), bits);
        let networks = AttachedNetworks::new(move || match count.fetch_add(1, Ordering::Relaxed) {
            0 => Ok(vec![network(24)]),
            1 => Ok(vec![network(16)]),
            _ => Err(io::ErrorKind::NotFound.into()),
        });
        let start = Instant::now();
        let nanosecond = Duration::from_nanos(1);
        for (at, bits, want) in [
            (Duration::ZERO, 24, 1),
            (TTL - nanosecond, 24, 1),
            (TTL, 16, 2),
            // A failure keeps the previous networks and is not repeated at once.
            (2 * TTL, 16, 3),
            (3 * TTL - nanosecond, 16, 3),
            (3 * TTL, 16, 4),
        ] {
            assert_eq!(*networks.get(start + at), [network(bits)], "{at:?}");
            assert_eq!(loads.load(Ordering::Relaxed), want, "{at:?}");
        }
    }
}
