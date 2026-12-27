//! How many connections may be opened to and from one place on the network: the limits that
//! go-libp2p's resource manager, and so go-zenon-v1, applies by default
//! (`p2p/host/resource-manager/{conn_limiter,conn_rate_limiter,limit_defaults}.go`).

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zenon_common::sync::{lock_rank, Mutex};

/// What all addresses that share their first `prefix` bits may use together.
struct NetLimit {
    prefix: u32,
    /// Connections open at once.
    open: usize,
    /// New connections at once, and per second after that.
    burst: f64,
    per_second: f64,
}

const IPV4_LIMITS: &[NetLimit] = &[NetLimit {
    prefix: 32,
    open: 8,
    burst: 16.0,
    per_second: 0.2,
}];
/// Most specific first, so that a refused connection leaves the wider networks' tokens alone.
const IPV6_LIMITS: &[NetLimit] = &[
    NetLimit {
        prefix: 56,
        open: 8,
        burst: 16.0,
        per_second: 0.2,
    },
    NetLimit {
        prefix: 48,
        open: 64,
        burst: 80.0,
        per_second: 0.5,
    },
];

/// Inbound connections that may be in their handshake at once, whatever their addresses. go-libp2p
/// scales this with the machine; it is 64 with 16 GiB of memory.
pub(super) const MAX_PENDING_INBOUND: usize = 64;

/// How often networks without connections are forgotten.
const SWEEP_PERIOD: Duration = Duration::from_secs(1);

/// A block of addresses: whether they are IPv4, the prefix length, and the prefix itself.
type Net = (bool, u32, u128);

/// The networks `ip` belongs to, with their limits. Loopback has none.
fn networks(ip: IpAddr) -> impl Iterator<Item = (Net, &'static NetLimit)> {
    let ip = ip.to_canonical();
    let (limits, bits, width) = match ip {
        _ if ip.is_loopback() => (&[] as &[NetLimit], 0, 0),
        IpAddr::V4(v4) => (IPV4_LIMITS, u128::from(v4.to_bits()), 32),
        IpAddr::V6(v6) => (IPV6_LIMITS, v6.to_bits(), 128),
    };
    limits.iter().map(move |limit| {
        let prefix = bits >> (width - limit.prefix);
        ((ip.is_ipv4(), limit.prefix, prefix), limit)
    })
}

struct Usage {
    limit: &'static NetLimit,
    open: usize,
    /// New connections that may be made at once, as of `at`.
    tokens: f64,
    at: Instant,
}

impl Usage {
    fn refill(&mut self, now: Instant) {
        let waited = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + waited * self.limit.per_second).min(self.limit.burst);
        self.at = self.at.max(now);
    }

    /// Whether forgetting the network would change nothing.
    fn is_idle(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.open == 0 && self.tokens >= self.limit.burst
    }
}

struct State {
    networks: HashMap<Net, Usage, RandomState>,
    pending_inbound: usize,
    next_sweep: Instant,
}

pub(super) struct ConnLimiter {
    state: Mutex<State>,
}

impl ConnLimiter {
    pub(super) fn new() -> Arc<Self> {
        let state = State {
            networks: HashMap::with_hasher(RandomState::new()),
            pending_inbound: 0,
            next_sweep: Instant::now(),
        };
        Arc::new(Self {
            state: Mutex::with_rank(state, lock_rank::L5),
        })
    }

    /// Takes a place for a new connection with `ip`, unless that is over a limit
    /// (`resourceManager.OpenConnection`).
    pub(super) fn open(
        self: &Arc<Self>,
        ip: IpAddr,
        inbound: bool,
        now: Instant,
    ) -> Option<ConnPermit> {
        let mut state = self.state.lock();
        if now >= state.next_sweep {
            state.networks.retain(|_, usage| !usage.is_idle(now));
            state.next_sweep = now + SWEEP_PERIOD;
        }
        for (net, limit) in networks(ip) {
            let usage = state.networks.entry(net).or_insert(Usage {
                limit,
                open: 0,
                tokens: limit.burst,
                at: now,
            });
            usage.refill(now);
            if usage.tokens < 1.0 {
                return None;
            }
            usage.tokens -= 1.0;
        }
        let full = |(net, limit): (Net, &NetLimit)| state.networks[&net].open >= limit.open;
        if networks(ip).any(full) || inbound && state.pending_inbound >= MAX_PENDING_INBOUND {
            return None;
        }
        for (net, _) in networks(ip) {
            state.networks.get_mut(&net).expect("added above").open += 1;
        }
        state.pending_inbound += usize::from(inbound);
        Some(ConnPermit {
            limiter: Arc::clone(self),
            ip,
            pending_inbound: inbound,
        })
    }

    /// Connections open with the narrowest network `ip` belongs to.
    #[cfg(test)]
    pub(super) fn open_with(&self, ip: &str) -> usize {
        let (net, _) = networks(ip.parse().unwrap()).next().unwrap();
        self.state.lock().networks.get(&net).map_or(0, |u| u.open)
    }
}

/// The place of one connection, given back on drop.
pub(super) struct ConnPermit {
    limiter: Arc<ConnLimiter>,
    ip: IpAddr,
    pending_inbound: bool,
}

impl ConnPermit {
    /// The connection's handshake is over.
    pub(super) fn established(&mut self) {
        if std::mem::take(&mut self.pending_inbound) {
            self.limiter.state.lock().pending_inbound -= 1;
        }
    }
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        self.established();
        let mut state = self.limiter.state.lock();
        for (net, _) in networks(self.ip) {
            if let Some(usage) = state.networks.get_mut(&net) {
                usage.open -= 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(
        limiter: &Arc<ConnLimiter>,
        hold: &mut Option<Vec<ConnPermit>>,
        now: Instant,
        ips: impl IntoIterator<Item = String>,
    ) -> usize {
        let mut allowed = 0;
        for (i, ip) in ips.into_iter().enumerate() {
            // Both directions share the limits.
            if let Some(mut permit) = limiter.open(ip.parse().unwrap(), i % 2 == 0, now) {
                allowed += 1;
                permit.established();
                if let Some(held) = hold {
                    held.push(permit);
                }
            }
        }
        allowed
    }

    fn times(ip: &str, n: usize) -> Vec<String> {
        vec![ip.to_owned(); n]
    }

    /// How many connections go-libp2p v0.52.0's resource manager allows, printed by the real one:
    /// first while they all stay open, then when each closes before the next.
    #[test]
    fn limits_match_go_libp2p() {
        let one_48 = || (0..160).map(|i| format!("2001:db8:1:{:x}{:02x}::1", i / 8, i % 8));
        let one_56 = || (0..40).map(|i| format!("2001:db8:1:200:{i:x}::1"));
        for (hold, ip4, net56, net48) in [(true, 8, 8, 64), (false, 16, 16, 80)] {
            let now = Instant::now();
            let fresh = || (ConnLimiter::new(), hold.then(Vec::new));

            let (limiter, mut held) = fresh();
            let mut run = |ips| count(&limiter, &mut held, now, ips);
            assert_eq!(run(times("203.0.113.7", 40)), ip4);
            assert_eq!(run(times("::ffff:203.0.113.7", 1)), 0, "the same address");
            assert_eq!(run(times("203.0.113.8", 1)), 1);

            let (limiter, mut held) = fresh();
            assert_eq!(count(&limiter, &mut held, now, one_56()), net56);
            let mut run = |ips| count(&limiter, &mut held, now, ips);
            assert_eq!(run(times("2001:db8:1:2ff::1", 1)), 0, "the same /56");
            assert_eq!(run(times("2001:db8:1:300::1", 1)), 1);

            let (limiter, mut held) = fresh();
            assert_eq!(count(&limiter, &mut held, now, one_48()), net48);
            let mut run = |ips| count(&limiter, &mut held, now, ips);
            assert_eq!(run(times("2001:db8:2::1", 1)), 1);

            let (limiter, mut held) = fresh();
            let mut run = |ips| count(&limiter, &mut held, now, ips);
            assert_eq!(run(times("127.0.0.9", 200)), 200);
            assert_eq!(run(times("::1", 200)), 200);
        }
    }

    #[test]
    fn new_connections_are_allowed_again_over_time() {
        let limiter = ConnLimiter::new();
        let t0 = Instant::now();
        let run = |n, now| count(&limiter, &mut None, now, times("203.0.113.7", n));
        assert_eq!(run(20, t0), 16);
        assert_eq!(run(1, t0 + Duration::from_millis(4900)), 0);
        assert_eq!(run(2, t0 + Duration::from_millis(5100)), 1);
        let rested = t0 + Duration::from_secs(5 + 16 * 5 + 1);
        assert_eq!(run(20, rested), 16);
    }

    #[test]
    fn handshakes_in_progress_share_one_limit() {
        let limiter = ConnLimiter::new();
        let now = Instant::now();
        let ip = |i: usize| format!("203.0.{i}.7").parse().unwrap();
        let mut pending: Vec<_> = (0..64)
            .map(|i| limiter.open(ip(i), true, now).unwrap())
            .collect();
        assert!(limiter.open(ip(64), true, now).is_none());
        assert!(
            limiter.open(ip(64), false, now).is_some(),
            "ours do not count"
        );

        pending[0].established();
        pending[0].established();
        let next = limiter.open(ip(65), true, now);
        assert!(next.is_some());
        assert!(limiter.open(ip(66), true, now).is_none());
        // A connection that was established does not give back a second place.
        drop(pending.remove(0));
        assert!(limiter.open(ip(66), true, now).is_none());
        drop(pending);
        assert!(limiter.open(ip(66), true, now).is_some());
    }

    #[test]
    fn idle_networks_are_forgotten() {
        let limiter = ConnLimiter::new();
        let t0 = Instant::now();
        let held = limiter.open("2001:db8:ffff::1".parse().unwrap(), true, t0);
        for i in 0..1000 {
            let ip = format!("2001:db8:{i:x}::1").parse().unwrap();
            drop(limiter.open(ip, false, t0).unwrap());
        }
        let networks = || limiter.state.lock().networks.len();
        assert_eq!(networks(), 2002);
        let _ = limiter.open(
            "203.0.113.7".parse().unwrap(),
            true,
            t0 + Duration::from_secs(6),
        );
        assert_eq!(networks(), 3);
        drop(held);
        let _ = limiter.open(
            "203.0.113.7".parse().unwrap(),
            true,
            t0 + Duration::from_secs(60),
        );
        assert_eq!(networks(), 1);
    }
}
