//! What the addresses of one network may use together, so that a remote gains nothing from having
//! many of them (go-libp2p `x/rate/limiter.go`, `p2p/host/resource-manager/conn_limiter.go`).

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use zenon_common::sync::{lock_rank, Mutex};

/// What all addresses that share their first `prefix` bits may use together.
pub(super) struct NetLimit {
    pub(super) prefix: u32,
    /// Connections open at once.
    pub(super) open: usize,
    /// New ones at once, and per second after that.
    pub(super) burst: f64,
    pub(super) per_second: f64,
}

/// How often networks nobody uses are forgotten.
const SWEEP_PERIOD: Duration = Duration::from_secs(1);

/// A block of addresses: whether they are IPv4, the prefix length, and the prefix itself.
type Net = (bool, u32, u128);

struct Bucket {
    /// What may be taken at once, as of `at`.
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn refill(&mut self, burst: f64, per_second: f64, now: Instant) {
        let waited = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + waited * per_second).min(burst);
        self.at = self.at.max(now);
    }

    fn take(&mut self) -> bool {
        let any = self.tokens >= 1.0;
        self.tokens -= f64::from(u8::from(any));
        any
    }
}

struct Usage {
    limit: &'static NetLimit,
    open: usize,
    new: Bucket,
}

impl Usage {
    fn refill(&mut self, now: Instant) {
        self.new
            .refill(self.limit.burst, self.limit.per_second, now);
    }

    /// Whether forgetting the network would change nothing.
    fn is_idle(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.open == 0 && self.new.tokens >= self.limit.burst
    }
}

/// The networks in use. Each address belongs to one per limit for its family.
pub(super) struct Networks {
    ipv4: &'static [NetLimit],
    ipv6: &'static [NetLimit],
    usage: HashMap<Net, Usage, RandomState>,
    next_sweep: Instant,
}

impl Networks {
    /// The limits have to be in order, the most specific first, so that what one refuses takes
    /// nothing from the wider networks.
    pub(super) fn new(ipv4: &'static [NetLimit], ipv6: &'static [NetLimit]) -> Self {
        Self {
            ipv4,
            ipv6,
            usage: HashMap::with_hasher(RandomState::new()),
            next_sweep: Instant::now(),
        }
    }

    /// The networks `ip` belongs to, with their limits. Loopback has none.
    fn of(&self, ip: IpAddr) -> impl Iterator<Item = (Net, &'static NetLimit)> {
        let ip = ip.to_canonical();
        let (limits, bits, width) = match ip {
            _ if ip.is_loopback() => (&[] as &[NetLimit], 0, 0),
            IpAddr::V4(v4) => (self.ipv4, u128::from(v4.to_bits()), 32),
            IpAddr::V6(v6) => (self.ipv6, v6.to_bits(), 128),
        };
        limits.iter().map(move |limit| {
            let prefix = bits >> (width - limit.prefix);
            ((ip.is_ipv4(), limit.prefix, prefix), limit)
        })
    }

    /// Whether `ip` may have a new one now; counts it if so.
    pub(super) fn take(&mut self, ip: IpAddr, now: Instant) -> bool {
        if now >= self.next_sweep {
            self.usage.retain(|_, usage| !usage.is_idle(now));
            self.next_sweep = now + SWEEP_PERIOD;
        }
        self.of(ip).all(|(net, limit)| {
            let usage = self.usage.entry(net).or_insert(Usage {
                limit,
                open: 0,
                new: Bucket {
                    tokens: limit.burst,
                    at: now,
                },
            });
            usage.refill(now);
            usage.new.take()
        })
    }

    /// Whether as many connections with `ip` are open as may be.
    pub(super) fn is_full(&self, ip: IpAddr) -> bool {
        let open = |net| self.usage.get(&net).map_or(0, |usage| usage.open);
        self.of(ip).any(|(net, limit)| open(net) >= limit.open)
    }

    /// Counts a connection for which [`Networks::take`] has found a place.
    pub(super) fn opened(&mut self, ip: IpAddr) {
        for (net, _) in self.of(ip) {
            self.usage.get_mut(&net).expect("taken before").open += 1;
        }
    }

    pub(super) fn closed(&mut self, ip: IpAddr) {
        for (net, _) in self.of(ip) {
            if let Some(usage) = self.usage.get_mut(&net) {
                usage.open -= 1;
            }
        }
    }

    /// Connections open with the narrowest network `ip` belongs to.
    #[cfg(test)]
    pub(super) fn open_with(&self, ip: IpAddr) -> usize {
        let (net, _) = self.of(ip).next().unwrap();
        self.usage.get(&net).map_or(0, |usage| usage.open)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.usage.len()
    }
}

/// How often Identify may be pushed to us (`p2p/protocol/identify/id.go`).
const IPV4_PUSHES: &[NetLimit] = &[NetLimit {
    prefix: 24,
    open: usize::MAX,
    burst: 10.0,
    per_second: 0.2,
}];
const IPV6_PUSHES: &[NetLimit] = &[
    NetLimit {
        prefix: 56,
        open: usize::MAX,
        burst: 10.0,
        per_second: 0.2,
    },
    NetLimit {
        prefix: 48,
        open: usize::MAX,
        burst: 20.0,
        per_second: 0.5,
    },
];
const ALL_PUSHES: (f64, f64) = (3000.0, 2000.0);

/// Bounds the Identify pushes of all peers.
pub(super) struct PushLimiter {
    state: Mutex<(Networks, Bucket)>,
}

impl PushLimiter {
    pub(super) fn new() -> Self {
        let all = Bucket {
            tokens: ALL_PUSHES.0,
            at: Instant::now(),
        };
        let state = (Networks::new(IPV4_PUSHES, IPV6_PUSHES), all);
        Self {
            state: Mutex::with_rank(state, lock_rank::L5),
        }
    }

    /// Whether a push from `ip` may be read now; counts it if so.
    pub(super) fn allow(&self, ip: IpAddr, now: Instant) -> bool {
        if ip.to_canonical().is_loopback() {
            return true;
        }
        let (networks, all) = &mut *self.state.lock();
        all.refill(ALL_PUSHES.0, ALL_PUSHES.1, now);
        networks.take(ip, now) && all.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many pushes go-libp2p v0.52.0 allows, printed by its real limiter.
    #[test]
    fn push_limits_match_go_libp2p() {
        let pushes = PushLimiter::new();
        let now = Instant::now();
        let count = |n: u32, ip: &dyn Fn(u32) -> String, now| {
            let ips = (0..n).map(|i| ip(i).parse().unwrap());
            ips.filter(|ip| pushes.allow(*ip, now)).count()
        };
        assert_eq!(count(40, &|i| format!("203.0.113.{i}"), now), 10);
        let mapped = |i| format!("::ffff:203.0.113.{i}");
        assert_eq!(count(5, &mapped, now), 0, "the same network");
        assert_eq!(count(5, &|i| format!("203.0.112.{i}"), now), 5);
        assert_eq!(count(40, &|i| format!("2001:db8:1:2{i:02x}::1"), now), 10);
        assert_eq!(count(40, &|i| format!("2001:db8:1:300::{i}"), now), 10);
        // The /48 is used up. What the /56 refused has not counted there.
        assert_eq!(count(40, &|i| format!("2001:db8:1:400::{i}"), now), 0);
        assert_eq!(count(4, &|i| format!("2001:db8:2:400::{i}"), now), 4);
        assert_eq!(count(200, &|i| format!("127.0.0.{i}"), now), 200);

        // One more every 5 s, up to ten.
        let at = |secs: f64| now + Duration::from_secs_f64(secs);
        let one = |_| "203.0.113.7".to_owned();
        for (secs, allowed) in [(4.9, 0), (5.1, 1), (15.1, 2), (500.0, 10)] {
            assert_eq!(count(40, &one, at(secs)), allowed, "after {secs} s");
        }

        // All networks together.
        let pushes = PushLimiter::new();
        let now = Instant::now();
        let count = |now| {
            let ips = (0..6000u32).map(|i| IpAddr::from([10, (i >> 8) as u8, i as u8, 1]));
            ips.filter(|ip| pushes.allow(*ip, now)).count()
        };
        assert_eq!(count(now), 3000);
        assert_eq!(count(now + Duration::from_millis(500)), 1000);
    }
}
