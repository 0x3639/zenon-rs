//! Peers refused for a while (go-zenon-v1 `internal/protocol/quarantine.go` `PeerQuarantine`).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6 HashDoS protection) on all
//! peer-keyed state.

use std::net::IpAddr;

use tokio::time::{Duration, Instant};
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex};

use crate::clock::NowFn;

/// How long a peer that served a rejected momentum or spent its request budget is refused
/// (`PeerQuarantineTTL`).
pub const PEER_QUARANTINE_PERIOD: Duration = Duration::from_secs(3600);

/// Bound on the quarantine; the entry added or refreshed longest ago is evicted when full
/// (`PeerQuarantineCap`).
pub const PEER_QUARANTINE_CAP: usize = 1024;

/// Bound on the peers of one subnet. Node ids cost nothing, so without it whoever has one address
/// could push everybody else out of the quarantine (`PeerQuarantineMaxPerSubnet`).
pub const PEER_QUARANTINE_MAX_PER_SUBNET: usize = 64;

/// An IPv4 /16 or an IPv6 /48.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subnet {
    V4([u8; 2]),
    V6([u8; 6]),
}

impl Subnet {
    fn of(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(ip) => {
                let [a, b, ..] = ip.octets();
                Self::V4([a, b])
            }
            IpAddr::V6(ip) => {
                let [a, b, c, d, e, f, ..] = ip.octets();
                Self::V6([a, b, c, d, e, f])
            }
        }
    }
}

struct Entry {
    until: Instant,
    subnet: Option<Subnet>,
}

/// Remembers peer ids to refuse, each until an expiry read from the
/// instance clock (`peerQuarantine`). `until` is a leaf `L6` lock.
pub struct PeerQuarantine {
    ttl: Duration,
    now: NowFn,
    /// The entry added or refreshed last is the most recently used one, so expired entries are
    /// the first to be evicted.
    until: Mutex<LruMap<String, Entry>>,
}

impl PeerQuarantine {
    /// `newPeerQuarantine`.
    pub fn new(ttl: Duration, cap: usize, now: NowFn) -> Self {
        Self {
            ttl,
            now,
            until: Mutex::with_rank(LruMap::new(cap), lock_rank::L6),
        }
    }

    /// Quarantines a peer whose address is not known (`Quarantine`).
    pub fn add(&self, id: &str) {
        self.add_from(id, None);
    }

    /// Quarantines `id` for `ttl` from now, refreshing an existing entry (`QuarantinePeer`).
    /// Without an `ip` the entry keeps the subnet it had, unless it had expired.
    pub fn add_from(&self, id: &str, ip: Option<IpAddr>) {
        let now = (self.now)();
        let mut until = self.until.lock();
        let known = until.pop(id).filter(|entry| now < entry.until);
        let known = known.and_then(|entry| entry.subnet);
        let subnet = ip.map(Subnet::of).or(known);
        if subnet.is_some() {
            // Newest first.
            let mut same = until.iter().filter(|(_, entry)| entry.subnet == subnet);
            let oldest = same.nth(PEER_QUARANTINE_MAX_PER_SUBNET - 1);
            if let Some(oldest) = oldest.map(|(id, _)| id.clone()) {
                until.pop(&oldest);
            }
        }
        let entry = Entry {
            until: now + self.ttl,
            subnet,
        };
        until.put(id.to_string(), entry);
    }

    /// Reports whether `id` is quarantined and the quarantine has not expired.
    pub fn active(&self, id: &str) -> bool {
        let now = (self.now)();
        let mut until = self.until.lock();
        match until.peek(id) {
            None => false,
            Some(entry) if now >= entry.until => {
                until.pop(id);
                false
            }
            Some(_) => true,
        }
    }

    /// Number of peers quarantined now.
    pub fn len(&self) -> usize {
        let now = (self.now)();
        let until = self.until.lock();
        until.iter().filter(|(_, entry)| now < entry.until).count()
    }

    /// Reports whether the quarantine holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SteppedClock;

    /// `TestPeerQuarantineExpiresAndCaps` (sidechain_rejection_test.go).
    #[test]
    fn peer_quarantine_expires_and_caps() {
        let clock = SteppedClock::new();
        let q = PeerQuarantine::new(Duration::from_secs(3600), 2, clock.now_fn());
        q.add("a");
        assert!(q.active("a"), "peer not quarantined after add");
        clock.advance(Duration::from_secs(3600));
        assert!(!q.active("a"), "quarantine did not expire");
        q.add("a");
        clock.advance(Duration::from_secs(60));
        q.add("b");
        q.add("c");
        assert!(
            !q.active("a") && q.active("b") && q.active("c"),
            "cap did not evict the entry expiring soonest: a={} b={} c={}",
            q.active("a"),
            q.active("b"),
            q.active("c")
        );
    }

    /// At one instant the order of arrival decides, and a refresh counts as an arrival.
    #[test]
    fn peer_quarantine_evicts_in_order_of_arrival() {
        let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, 3, SteppedClock::new().now_fn());
        for id in ["a", "b", "c", "a", "d", "e"] {
            q.add(id);
        }
        let left = ["a", "b", "c", "d", "e"].map(|id| q.active(id));
        assert_eq!(left, [true, false, false, true, true]);
    }

    #[test]
    fn peer_quarantine_counts_what_has_not_expired() {
        let clock = SteppedClock::new();
        let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, 3, clock.now_fn());
        assert!(q.is_empty());
        q.add("a");
        clock.advance(PEER_QUARANTINE_PERIOD / 2);
        q.add("b");
        assert_eq!(q.len(), 2);
        clock.advance(PEER_QUARANTINE_PERIOD / 2);
        assert_eq!(q.len(), 1);
    }

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().expect(s))
    }

    /// Port of go-zenon-v1 `TestPeerQuarantineSubnetBoundingIPv4AndIPv6`.
    #[test]
    fn peer_quarantine_bounds_subnets() {
        const MAX: usize = PEER_QUARANTINE_MAX_PER_SUBNET;
        let now = SteppedClock::new().now_fn();
        let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, PEER_QUARANTINE_CAP, now);
        q.add_from("other v4", ip("198.51.100.10"));
        q.add_from("other v6", ip("2001:db8:1111:2222::1"));
        q.add("no address");
        for i in 0..200 {
            let v4 = match i {
                199 => ip("::ffff:203.0.250.2"),
                _ => ip(&format!("203.0.{}.{}", i / 10, i % 10 + 1)),
            };
            q.add_from(&format!("v4-{i}"), v4);
            q.add_from(&format!("v6-{i}"), ip(&format!("2001:db8:9999:{i:x}::1")));
        }
        for id in ["other v4", "other v6", "no address"] {
            assert!(q.active(id), "{id}: pushed out by another subnet");
        }
        for i in 0..200 {
            for family in ["v4", "v6"] {
                let id = format!("{family}-{i}");
                assert_eq!(q.active(&id), i >= 200 - MAX, "{id}");
            }
        }
        assert_eq!(q.len(), 3 + 2 * MAX);
    }

    /// Where a subnet ends, and that peers without an address are bounded by the table only.
    #[test]
    fn peer_quarantine_subnets_are_16_and_48_bits() {
        let cases = [
            ("10.1.0.1", "10.1.255.255", true),
            ("10.1.0.1", "10.2.0.1", false),
            ("10.1.0.1", "::ffff:10.1.2.3", true),
            ("2001:db8:1::1", "2001:db8:1:ffff::1", true),
            ("2001:db8:1::1", "2001:db8:2::1", false),
            // Only the mapped form of an IPv4 address stands for it.
            ("10.1.0.1", "::10.1.0.1", false),
        ];
        for (flood, first, same) in cases {
            let now = SteppedClock::new().now_fn();
            let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, PEER_QUARANTINE_CAP, now);
            q.add_from("first", ip(first));
            for i in 0..PEER_QUARANTINE_MAX_PER_SUBNET {
                assert!(q.active("first"), "{flood} {first}: evicted at {i}");
                q.add_from(&i.to_string(), ip(flood));
            }
            assert_eq!(q.active("first"), !same, "{flood} {first}");
        }
        let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, 200, SteppedClock::new().now_fn());
        for i in 0..200 {
            q.add(&i.to_string());
        }
        assert_eq!(q.len(), 200);
    }

    /// A refresh makes the entry the newest of its subnet; without an address it stays in it, with
    /// another one it moves.
    #[test]
    fn peer_quarantine_refresh_and_subnets() {
        const MAX: usize = PEER_QUARANTINE_MAX_PER_SUBNET;
        let refreshed = [None, ip("10.1.9.9"), ip("10.2.0.1")];
        for (case, addr) in refreshed.into_iter().enumerate() {
            let now = SteppedClock::new().now_fn();
            let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, PEER_QUARANTINE_CAP, now);
            q.add_from("a", ip("10.1.0.1"));
            q.add_from("b", ip("10.1.0.1"));
            q.add_from("a", addr);
            for i in 0..MAX - 1 {
                q.add_from(&i.to_string(), ip("10.1.0.2"));
            }
            assert!(q.active("a"), "case {case}: refreshed after b");
            assert_eq!(
                q.active("b"),
                case == 2,
                "case {case}: is a still in the subnet?"
            );
            q.add_from("one more", ip("10.1.0.2"));
            assert_eq!(q.active("a"), case == 2, "case {case}");
        }
    }

    /// An entry that has expired is gone, and its subnet with it.
    #[test]
    fn peer_quarantine_expired_entry_lends_no_subnet() {
        let clock = SteppedClock::new();
        let q = PeerQuarantine::new(PEER_QUARANTINE_PERIOD, PEER_QUARANTINE_CAP, clock.now_fn());
        q.add_from("a", ip("10.1.0.1"));
        clock.advance(PEER_QUARANTINE_PERIOD);
        q.add("a");
        for i in 0..PEER_QUARANTINE_MAX_PER_SUBNET {
            q.add_from(&i.to_string(), ip("10.1.0.2"));
        }
        assert!(q.active("a"), "counted for the subnet it had before");
    }

    /// The subnet pays first: a full table evicts nobody else for a subnet that is at its limit.
    #[test]
    fn peer_quarantine_full_table_evicts_from_a_full_subnet() {
        const MAX: usize = PEER_QUARANTINE_MAX_PER_SUBNET;
        let q = PeerQuarantine::new(
            PEER_QUARANTINE_PERIOD,
            MAX + 1,
            SteppedClock::new().now_fn(),
        );
        q.add_from("other", ip("10.2.0.1"));
        for i in 0..=MAX {
            q.add_from(&i.to_string(), ip("10.1.0.1"));
        }
        assert!(q.active("other") && !q.active("0") && q.active("1"));
        q.add_from("third", ip("10.3.0.1"));
        assert!(
            !q.active("other"),
            "the oldest goes when no subnet is at its limit"
        );
        assert_eq!(q.len(), MAX + 1);
    }
}
