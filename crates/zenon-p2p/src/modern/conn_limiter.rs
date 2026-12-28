//! How many connections may be opened to and from one place on the network: the limits that
//! go-libp2p's resource manager, and so go-zenon-v1, applies by default
//! (`p2p/host/resource-manager/{conn_limiter,conn_rate_limiter,limit_defaults}.go`).

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use zenon_common::sync::{lock_rank, Mutex};

use super::limits::Limit;
use super::net_limits::{NetLimit, Networks};
use super::noise::ModernPeerId;
use super::MAX_SESSIONS_PER_PEER;

const IPV4_LIMITS: &[NetLimit] = &[NetLimit {
    prefix: 32,
    open: 8,
    burst: 16.0,
    per_second: 0.2,
}];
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

/// Limits over all addresses: inbound connections in their handshake, inbound ones, outbound ones,
/// and both together (`TransientBaseLimit`, `SystemBaseLimit`). Dials count from their start.
const PENDING_INBOUND: Limit = Limit::new(32, 16);
const INBOUND: Limit = Limit::new(64, 64);
const OUTBOUND: Limit = Limit::new(128, 128);
const ALL: Limit = Limit::new(128, 128);

struct State {
    networks: Networks,
    /// Connections with each peer, also those that are not ready yet.
    peers: HashMap<ModernPeerId, usize, RandomState>,
    pending_inbound: usize,
    inbound: usize,
    outbound: usize,
}

pub(super) struct ConnLimiter {
    memory_mib: usize,
    state: Mutex<State>,
}

impl State {
    /// The handshake no longer counts as one in progress, if it did.
    fn established(&mut self, pending: &mut bool) {
        if std::mem::take(pending) {
            self.pending_inbound -= 1;
        }
    }
}

impl ConnLimiter {
    /// The limits for a machine that has `memory_mib` MiB for libp2p.
    pub(super) fn new(memory_mib: usize) -> Arc<Self> {
        let state = State {
            networks: Networks::new(IPV4_LIMITS, IPV6_LIMITS),
            peers: HashMap::with_hasher(RandomState::new()),
            pending_inbound: 0,
            inbound: 0,
            outbound: 0,
        };
        Arc::new(Self {
            memory_mib,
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
        let state = &mut *self.state.lock();
        if !state.networks.take(ip, now) || state.networks.is_full(ip) {
            return None;
        }
        let full = |used: usize, limit: Limit| used >= limit.with(self.memory_mib);
        let refused = if inbound {
            full(state.pending_inbound, PENDING_INBOUND) || full(state.inbound, INBOUND)
        } else {
            full(state.outbound, OUTBOUND)
        };
        if refused || full(state.inbound + state.outbound, ALL) {
            return None;
        }
        state.networks.opened(ip);
        if inbound {
            state.pending_inbound += 1;
            state.inbound += 1;
        } else {
            state.outbound += 1;
        }
        Some(ConnPermit {
            limiter: Arc::clone(self),
            ip,
            peer: None,
            inbound,
            pending_inbound: inbound,
        })
    }

    /// Connections open with the narrowest network `ip` belongs to.
    #[cfg(test)]
    pub(super) fn open_with(&self, ip: &str) -> usize {
        self.state.lock().networks.open_with(ip.parse().unwrap())
    }

    /// Connections that count for `peer`.
    #[cfg(test)]
    pub(super) fn open_with_peer(&self, peer: &ModernPeerId) -> usize {
        self.state.lock().peers.get(peer).copied().unwrap_or(0)
    }

    /// Inbound connections that have not proved who they are.
    #[cfg(test)]
    pub(super) fn pending_inbound(&self) -> usize {
        self.state.lock().pending_inbound
    }
}

/// The place of one connection, given back on drop.
pub(super) struct ConnPermit {
    limiter: Arc<ConnLimiter>,
    ip: IpAddr,
    peer: Option<ModernPeerId>,
    inbound: bool,
    pending_inbound: bool,
}

impl ConnPermit {
    /// The connection is with `peer`: the remote has proved it, or we are about to dial that one
    /// (`connectionScope.SetPeer`). `false` if the peer has [`MAX_SESSIONS_PER_PEER`] already; the
    /// connection has to go then.
    #[must_use]
    pub(super) fn set_peer(&mut self, peer: &ModernPeerId) -> bool {
        let state = &mut *self.limiter.state.lock();
        if let Some(known) = &self.peer {
            debug_assert_eq!(known, peer, "a connection is with one peer");
        } else {
            let open = state.peers.entry(peer.clone()).or_insert(0);
            if *open >= MAX_SESSIONS_PER_PEER {
                return false;
            }
            *open += 1;
            self.peer = Some(peer.clone());
        }
        state.established(&mut self.pending_inbound);
        true
    }
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        let state = &mut *self.limiter.state.lock();
        state.networks.closed(self.ip);
        state.established(&mut self.pending_inbound);
        if let Some(peer) = self.peer.take() {
            let open = state.peers.get_mut(&peer).expect("counted by `set_peer`");
            *open -= 1;
            if *open == 0 {
                state.peers.remove(&peer);
            }
        }
        if self.inbound {
            state.inbound -= 1;
        } else {
            state.outbound -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// go-libp2p's share of 16 GiB.
    const MIB: usize = 2048;

    fn established(permit: &mut ConnPermit) {
        let state = &mut *permit.limiter.state.lock();
        state.established(&mut permit.pending_inbound);
    }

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
                established(&mut permit);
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
            let fresh = || (ConnLimiter::new(MIB), hold.then(Vec::new));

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

            for loopback in ["127.0.0.9", "::1"] {
                let (limiter, mut held) = fresh();
                assert_eq!(count(&limiter, &mut held, now, times(loopback, 200)), 200);
            }
        }
    }

    #[test]
    fn new_connections_are_allowed_again_over_time() {
        let limiter = ConnLimiter::new(MIB);
        let t0 = Instant::now();
        let run = |n, now| count(&limiter, &mut None, now, times("203.0.113.7", n));
        assert_eq!(run(20, t0), 16);
        assert_eq!(run(1, t0 + Duration::from_millis(4900)), 0);
        assert_eq!(run(2, t0 + Duration::from_millis(5100)), 1);
        let rested = t0 + Duration::from_secs(5 + 16 * 5 + 1);
        assert_eq!(run(20, rested), 16);
    }

    /// The limits over all addresses for some sizes of memory, printed by go-libp2p's own manager:
    /// handshakes in progress, inbound connections, outbound ones, and outbound ones after 50
    /// inbound ones.
    #[test]
    fn limits_over_all_addresses_match_go_libp2p() {
        for (mib, want) in [
            (0, [32, 64, 128, 78]),
            (2048, [64, 192, 384, 334]),
            (5000, [110, 376, 753, 703]),
        ] {
            let mut addrs = (0..1u32 << 16).map(|i| IpAddr::from([10, (i >> 8) as u8, i as u8, 1]));
            let now = Instant::now();
            let mut fill = |limiter: &Arc<ConnLimiter>, n, inbound, known| -> Vec<_> {
                let permits = addrs.by_ref().take(n).filter_map(|ip| {
                    let mut permit = limiter.open(ip, inbound, now)?;
                    if known {
                        established(&mut permit);
                    }
                    Some(permit)
                });
                permits.collect()
            };
            let [a, b, c, d] = [(); 4].map(|()| ConnLimiter::new(mib));
            let held = [
                fill(&a, 1000, true, false),
                fill(&b, 1000, true, true),
                fill(&c, 1000, false, false),
            ];
            let _inbound = fill(&d, 50, true, true);
            let mixed = fill(&d, 1000, false, false);
            let got = [held[0].len(), held[1].len(), held[2].len(), mixed.len()];
            assert_eq!(got, want, "{mib} MiB");
            assert!(fill(&d, 1, true, true).is_empty(), "no room for either");
            let dials = fill(&a, 1, false, false).len();
            assert_eq!(dials, 1, "they do not wait for handshakes of others");

            // Every place comes back, once.
            drop((held, mixed));
            for limiter in [a, b, c] {
                let mut again = fill(&limiter, 1000, true, false);
                assert_eq!(again.len(), want[0], "{mib} MiB, again");
                established(&mut again[0]);
                established(&mut again[0]);
                assert_eq!(fill(&limiter, 2, true, false).len(), 1);
                drop(again.remove(0));
                let one = fill(&limiter, 2, true, false);
                assert_eq!(one.len(), 1, "it had none left to give back");
            }
        }
    }

    #[test]
    fn idle_networks_are_forgotten() {
        let limiter = ConnLimiter::new(MIB);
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
