//! What accepted connections may take up, so that a few hosts cannot keep every other one out:
//! handshakes under way, in all and per origin (go-zenon-v1 #108), and peers.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zenon_common::sync::Mutex;

use crate::discover::node::normalize_ip;

/// Handshakes that one origin may have under way or queued.
const MAX_PER_ORIGIN: usize = 2;
/// Peers that may have dialed us from one address, unless it is one of the local network.
pub(crate) const MAX_INBOUND_PER_IP: usize = 16;

/// What connections count together: an IPv4 address or an IPv6 /64, which a single host usually
/// has to itself. `None` for loopback, which is not bounded.
fn origin(ip: IpAddr) -> Option<IpAddr> {
    let ip = normalize_ip(ip);
    if ip.is_loopback() {
        return None;
    }
    Some(match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
    })
}

/// One origin gets no more than half the slots, except that one slot cannot be shared.
fn per_origin(max_pending: usize) -> usize {
    MAX_PER_ORIGIN.min(max_pending / 2).max(1)
}

/// How many peers may have dialed us. The other slots are for those we dial ourselves.
pub(crate) fn max_inbound(min_peers: usize, max_peers: usize) -> usize {
    let reserved = min_peers.min(max_peers / 2);
    (max_peers - reserved).max(1)
}

pub(crate) struct Admission {
    /// One for each handshake that may be under way.
    pub(super) slots: Arc<Semaphore>,
    /// One for each connection that may wait for a slot.
    pub(super) places: Arc<Semaphore>,
    max_per_origin: usize,
    pub(super) by_origin: Mutex<HashMap<IpAddr, usize>>,
}

impl Admission {
    pub(crate) fn new(max_pending: usize) -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(max_pending)),
            places: Arc::new(Semaphore::new(max_pending)),
            max_per_origin: per_origin(max_pending),
            by_origin: Mutex::new(HashMap::new()),
        })
    }

    /// Lets a connection from `ip` in, or returns `None` if it is to be closed at once: its origin
    /// has its share already, or there is no free slot and no place to wait for one.
    pub(crate) fn enter(self: &Arc<Self>, ip: IpAddr) -> Option<Pending> {
        let share = match origin(ip) {
            Some(origin) => Some(self.share(origin)?),
            None => None,
        };
        let free = |s: &Arc<Semaphore>| Arc::clone(s).try_acquire_owned().ok();
        let (permit, waiting) = match free(&self.slots) {
            Some(slot) => (slot, false),
            None => (free(&self.places)?, true),
        };
        Some(Pending {
            slots: waiting.then(|| Arc::clone(&self.slots)),
            _permit: permit,
            _share: share,
        })
    }

    fn share(self: &Arc<Self>, origin: IpAddr) -> Option<Share> {
        let mut by_origin = self.by_origin.lock();
        let held = by_origin.get(&origin).copied().unwrap_or(0);
        if held >= self.max_per_origin {
            return None;
        }
        by_origin.insert(origin, held + 1);
        Some(Share(Arc::clone(self), origin))
    }
}

/// What a connection holds until its handshakes are over.
pub(crate) struct Pending {
    /// Where to get the slot from, while there is none.
    slots: Option<Arc<Semaphore>>,
    /// The slot, or the place in the queue.
    _permit: OwnedSemaphorePermit,
    _share: Option<Share>,
}

impl Pending {
    /// Returns once the connection has a slot, in the order of arrival.
    pub(crate) async fn slot(&mut self) {
        if let Some(slots) = &self.slots {
            let slot = Arc::clone(slots).acquire_owned().await;
            self._permit = slot.expect("the slots are never closed");
            self.slots = None;
        }
    }
}

/// One of the handshakes of an origin.
struct Share(Arc<Admission>, IpAddr);

impl Drop for Share {
    fn drop(&mut self) {
        let mut by_origin = self.0.by_origin.lock();
        match by_origin.get_mut(&self.1) {
            Some(held) if *held > 1 => *held -= 1,
            _ => {
                by_origin.remove(&self.1);
            }
        }
    }
}

/// The cases of go-zenon-v1 `TestLegacyInboundPendingLimitConfigAndOriginKeys`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_origin_never_gets_every_slot() {
        for (max_pending, want) in [(50, 2), (10, 2), (4, 2), (3, 1), (2, 1), (1, 1)] {
            assert_eq!(per_origin(max_pending), want, "{max_pending} slots");
        }
    }

    /// The cases of Go `TestLegacyServerOutboundSlotReservationAndPerIPCap`.
    #[test]
    fn slots_are_reserved_for_outbound_peers() {
        for (min, max, want) in [(8, 60, 52), (8, 1, 1), (8, 2, 1), (2, 4, 2), (40, 60, 30)] {
            assert_eq!(max_inbound(min, max), want, "min {min}, max {max}");
        }
    }

    #[test]
    fn origins_are_addresses_and_ipv6_networks() {
        for (ip, want) in [
            ("203.0.113.5", Some("203.0.113.5")),
            ("::ffff:203.0.113.5", Some("203.0.113.5")),
            ("127.0.0.1", None),
            ("127.8.9.10", None),
            ("::1", None),
            ("::ffff:127.0.0.1", None),
            ("10.1.2.3", Some("10.1.2.3")),
            ("172.16.0.9", Some("172.16.0.9")),
            ("192.168.1.9", Some("192.168.1.9")),
            ("169.254.10.10", Some("169.254.10.10")),
            ("fe80::1", Some("fe80::")),
            ("fd12:3456:789a:1::5", Some("fd12:3456:789a:1::")),
            ("2001:db8:1:2::1", Some("2001:db8:1:2::")),
            ("2001:db8:1:2:ffff:ffff:ffff:9", Some("2001:db8:1:2::")),
            ("2001:db8:1:3::1", Some("2001:db8:1:3::")),
        ] {
            let want = want.map(|w| w.parse::<IpAddr>().unwrap());
            assert_eq!(origin(ip.parse().unwrap()), want, "{ip}");
        }
    }
}
