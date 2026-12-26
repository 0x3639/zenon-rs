//! Notices that dials to public IPv6 addresses lead nowhere from here, and stops wasting time on
//! them (go-libp2p `p2p/net/swarm/black_hole_detector.go`).

use std::collections::VecDeque;
use std::net::SocketAddr;

use zenon_common::sync::{lock_rank, Mutex};

use super::dialer::is_public;

/// How many of the last dials are looked at, and in what number of requests one is let through to
/// see if things have changed.
const WINDOW: usize = 100;
/// The least number of them that has to succeed.
const MIN_SUCCESSES: usize = 5;

#[derive(Default)]
struct State {
    /// Requests to dial a peer with such an address.
    requests: usize,
    /// How the last dials went, oldest first.
    results: VecDeque<bool>,
}

impl State {
    fn is_blocked(&self) -> bool {
        self.results.len() == WINDOW
            && self.results.iter().filter(|ok| **ok).count() < MIN_SUCCESSES
    }

    /// Whether the addresses of one more peer may be dialed (`HandleRequest`).
    fn allow(&mut self) -> bool {
        self.requests += 1;
        !self.is_blocked() || self.requests.is_multiple_of(WINDOW)
    }

    /// (`RecordResult`)
    fn record(&mut self, ok: bool) {
        if ok && self.is_blocked() {
            // It works again: start over.
            *self = Self::default();
            return;
        }
        if self.results.len() == WINDOW {
            self.results.pop_front();
        }
        self.results.push_back(ok);
    }
}

pub(super) struct BlackHole {
    state: Mutex<State>,
}

/// Whether `addr` is one of those that may lead nowhere.
fn is_watched(addr: &SocketAddr) -> bool {
    addr.is_ipv6() && is_public(addr.ip())
}

impl BlackHole {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::with_rank(State::default(), lock_rank::L5),
        }
    }

    /// The addresses of one peer that are worth a try (`FilterAddrs`).
    pub(super) fn filter(&self, addrs: &[SocketAddr]) -> Vec<SocketAddr> {
        let all = !addrs.iter().any(is_watched) || self.state.lock().allow();
        let addrs = addrs.iter().filter(|addr| all || !is_watched(addr));
        addrs.copied().collect()
    }

    /// Call when the dial to `addr` starts.
    pub(super) fn attempt(&self, addr: &SocketAddr) -> Attempt<'_> {
        Attempt {
            state: is_watched(addr).then_some(&self.state),
            ok: false,
        }
    }

    #[cfg(test)]
    pub(super) fn results(&self) -> Vec<bool> {
        self.state.lock().results.iter().copied().collect()
    }
}

/// A dial whose outcome counts. One that is given up, because another was faster, has failed.
pub(super) struct Attempt<'a> {
    state: Option<&'a Mutex<State>>,
    pub(super) ok: bool,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state {
            state.lock().record(self.ok);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers are what go-libp2p's own counter prints.
    #[test]
    fn public_ipv6_is_given_up_like_in_go_libp2p() {
        let hole = BlackHole::new();
        let v6: SocketAddr = "[3fff::1]:9".parse().unwrap();
        let others = ["203.0.113.7:9", "[fd00::1]:9"].map(|a| a.parse().unwrap());
        let addrs = [others[0], v6, others[1]];
        // How many of `n` peers may be dialed at `v6`, and the first of them.
        let ask = |n: usize| {
            let allowed: Vec<bool> = (0..n)
                .map(|_| {
                    let kept = hole.filter(&addrs);
                    assert!(kept == addrs || kept == others);
                    kept == addrs
                })
                .collect();
            let first = allowed.iter().position(|ok| *ok).map(|i| i + 1);
            (allowed.iter().filter(|ok| **ok).count(), first)
        };
        let dial = |n: usize, ok: bool| {
            for _ in 0..n {
                hole.attempt(&v6).ok = ok;
                hole.attempt(&others[0]).ok = !ok;
            }
        };
        assert_eq!(ask(30), (30, Some(1)));
        dial(99, false);
        assert_eq!(ask(5), (5, Some(1)));
        dial(1, false);
        // A peer without such an address is not a request.
        assert_eq!(hole.filter(&others), others);
        assert_eq!(ask(250), (2, Some(65)));
        dial(1, true);
        assert_eq!(ask(5), (5, Some(1)));
        dial(4, true);
        dial(95, false);
        assert_eq!(ask(1), (1, Some(1)));
        dial(1, true);
        assert_eq!(ask(3), (3, Some(1)));
        dial(1, false);
        assert_eq!(ask(210), (2, Some(91)));
    }
}
