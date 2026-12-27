//! Dialing one peer at several addresses, in the order and at the pace of go-libp2p
//! (`p2p/net/swarm/{dial_ranker,dial_worker,swarm_dial}.go`): the likeliest address first, the
//! others a little later unless it has answered by then, and the first finished handshake wins.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant};

use super::conn_limiter::ConnPermit;
use super::multistream::{dialer_select, MultistreamError};
use super::noise::{
    handshake_initiator, ModernPeerId, ModernPublicKey, NoiseError, NoiseStream, NOISE_PROTOCOL_ID,
};
use super::yamux::YAMUX_PROTOCOL_ID;
use super::{tcp, ModernError, ServerShared};

/// Head start of one address over the next (`PublicTCPDelay`, `PrivateTCPDelay`).
const PUBLIC_DELAY: Duration = Duration::from_millis(250);
const PRIVATE_DELAY: Duration = Duration::from_millis(30);

/// Bound on the TCP connect alone (`tcp.defaultConnectTimeout`).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Bound on connect and handshake with a private address (`defaultDialTimeoutLocal`).
const PRIVATE_DIAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Addresses of one peer dialed at once (`DefaultPerPeerRateLimit`), and of all peers together
/// (`ConcurrentFdDials`).
const DIALS_PER_PEER: usize = 8;
pub(super) const DIALS: usize = 160;

/// A connection that has finished its handshake but is not in the peer table yet.
pub(super) struct Upgraded {
    pub(super) remote: (ModernPeerId, ModernPublicKey),
    pub(super) stream: NoiseStream<TcpStream>,
    pub(super) addr: SocketAddr,
    pub(super) local_addr: SocketAddr,
    pub(super) permit: ConnPermit,
}

/// `manet.IsPrivateAddr`, which does not look into an IPv4-mapped IPv6 address.
pub(super) fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let shared = v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64;
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || shared
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// `manet.IsPublicAddr`. An address may be neither private nor public.
pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            let unroutable = match a {
                192 => (b, c) == (0, 0) && d < 64 || (b, c) == (0, 2) || (b, c) == (88, 99),
                198 => b & 0xfe == 18 || (b, c) == (51, 100),
                203 => (b, c) == (0, 113),
                _ => a == 0 || a >= 224,
            };
            !is_private(ip) && !unroutable
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            is_nat64(v6) || s[0] >> 13 == 1 && s[..2] != [0x2001, 0xdb8]
        }
    }
}

/// An IPv4 address behind a NAT64 (`manet.IsNAT64IPv4ConvertedIPv6Addr`).
pub(super) fn is_nat64(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[..2] == [0x64, 0xff9b] && (s[2] == 1 || s[2..6] == [0; 4])
}

/// When to dial which address (`DefaultDialRanker`). Private and public addresses do not wait for
/// each other. Within a group IPv6 comes first and then the lowest port, the likeliest one to be
/// listened on.
fn rank(addrs: &[SocketAddr]) -> VecDeque<(SocketAddr, Duration)> {
    let (private, public): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| is_private(a.ip()));
    let mut out = Vec::with_capacity(addrs.len());
    for (mut group, delay) in [(private, PRIVATE_DELAY), (public, PUBLIC_DELAY)] {
        group.sort_by_key(|a| (a.is_ipv4(), a.port()));
        // With both families the first IPv4 address goes second, and the rest wait for it too.
        let first_v4 = group.iter().position(SocketAddr::is_ipv4);
        let both = first_v4.is_some_and(|i| i > 0);
        if let Some(i) = first_v4.filter(|_| both) {
            group[1..=i].rotate_right(1);
        }
        out.extend(group.into_iter().enumerate().map(|(i, addr)| {
            let steps = i.min(if both { 2 } else { 1 });
            (addr, delay * steps as u32)
        }));
    }
    out.sort_by_key(|&(_, delay)| delay);
    out.into()
}

/// Whether Noise, or agreeing on it, failed as it does on a connection that both sides opened
/// (`isSimultaneousOpenSecurityCause`): the remote sent the first message instead of the second, or
/// found the same about ours and hung up.
fn is_simultaneous_open(err: &ModernError) -> bool {
    let err = match err {
        ModernError::Noise(NoiseError::ShortMessage) => return true,
        ModernError::Noise(NoiseError::Io(err)) => err,
        ModernError::Multistream(MultistreamError::Io(err)) => err,
        _ => return false,
    };
    matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
    )
}

/// Connects to `addr` and runs Multistream -> Noise XX -> Multistream. `connected` hears of it
/// when the TCP connection is up.
async fn dial_addr(
    shared: &ServerShared,
    addr: SocketAddr,
    expected_peer_id: Option<&ModernPeerId>,
    connected: &mpsc::UnboundedSender<SocketAddr>,
) -> Result<Upgraded, ModernError> {
    let mut permit = shared
        .conn_limiter
        .open(addr.ip(), false, std::time::Instant::now())
        .ok_or(ModernError::TooManyConnections)?;
    if expected_peer_id.is_some_and(|peer| !permit.set_peer(peer)) {
        return Err(ModernError::TooManyConnections);
    }
    let mut limit = shared.config.handshake_timeout;
    if is_private(addr.ip()) {
        limit = limit.min(PRIVATE_DIAL_TIMEOUT);
    }
    let upgrade = async {
        let mut tcp = timeout(CONNECT_TIMEOUT, tcp::connect(addr, shared.listen_addr))
            .await
            .map_err(|_| ModernError::Timeout)??;
        let _ = connected.send(addr);
        tcp::configure(&tcp);
        let secure = async {
            dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await?;
            let local_addr = tcp.local_addr()?;
            let hs = handshake_initiator(tcp, &shared.identity, expected_peer_id).await?;
            Ok((hs, local_addr))
        };
        let (hs, local_addr) = secure.await.map_err(|err: ModernError| {
            if is_simultaneous_open(&err) {
                ModernError::SimultaneousOpen
            } else {
                err
            }
        })?;
        if !permit.set_peer(&hs.remote_peer_id) {
            return Err(ModernError::TooManyConnections);
        }
        let mut stream = hs.stream;
        dialer_select(&mut stream, &[YAMUX_PROTOCOL_ID]).await?;
        Ok(Upgraded {
            remote: (hs.remote_peer_id, hs.remote_public_key),
            stream,
            addr,
            local_addr,
            permit,
        })
    };
    timeout(limit, upgrade)
        .await
        .map_err(|_| ModernError::Timeout)?
}

/// Dials `addrs` side by side and returns the first connection to finish its handshake. The other
/// attempts end there, before either side has a session for them. If all of them fail, a
/// simultaneous open is the reason given, unless one ran into its time limit
/// (`isSimultaneousOpenDialErr`).
pub(super) async fn dial_first(
    shared: &Arc<ServerShared>,
    addrs: &[SocketAddr],
    expected_peer_id: Option<&ModernPeerId>,
) -> Result<Upgraded, ModernError> {
    let start = Instant::now();
    let mut waiting = rank(addrs);
    let slots = Arc::new(Semaphore::new(DIALS_PER_PEER));
    let mut dials = JoinSet::new();
    let (connected_tx, mut connected_rx) = mpsc::unbounded_channel::<SocketAddr>();
    // Public addresses that have connected get a moment to finish before others are tried.
    let mut upgrading: HashMap<SocketAddr, Instant> = HashMap::new();
    let mut last_err = ModernError::NoAddress;
    let (mut collided, mut timed_out) = (false, false);
    loop {
        let next = waiting.front().map(|&(_, delay)| {
            let held = upgrading.values().max().copied().unwrap_or(start);
            let due = held.max(start + delay);
            (delay, if dials.is_empty() { start } else { due })
        });
        if next.is_none() && dials.is_empty() {
            return Err(match (collided, timed_out) {
                (true, false) => ModernError::SimultaneousOpen,
                (true, true) => ModernError::Timeout,
                (false, _) => last_err,
            });
        }
        let (delay, due) = next.unwrap_or((Duration::ZERO, start));
        tokio::select! {
            Some(done) = dials.join_next() => match done {
                Ok((_, Ok(upgraded))) => return Ok(upgraded),
                Ok((addr, Err(err))) => {
                    upgrading.remove(&addr);
                    collided |= matches!(err, ModernError::SimultaneousOpen);
                    timed_out |= matches!(err, ModernError::Timeout);
                    last_err = err;
                }
                Err(err) => last_err = ModernError::Io(err.into()),
            },
            Some(addr) = connected_rx.recv() => {
                if is_public(addr.ip()) {
                    upgrading.insert(addr, Instant::now() + PUBLIC_DELAY);
                }
            }
            () = tokio::time::sleep_until(due), if next.is_some() => {
                while waiting.front().is_some_and(|w| w.1 == delay) {
                    let Some((addr, _)) = waiting.pop_front() else {
                        break;
                    };
                    let shared = Arc::clone(shared);
                    let expected = expected_peer_id.cloned();
                    let connected = connected_tx.clone();
                    let slots = Arc::clone(&slots);
                    dials.spawn(async move {
                        let _slot = slots.acquire().await;
                        let _place = shared.dial_slots.acquire().await;
                        let mut attempt = shared.black_hole.attempt(&addr);
                        let dial = dial_addr(&shared, addr, expected.as_ref(), &connected);
                        let dialed = dial.await;
                        attempt.ok = dialed.is_ok();
                        (addr, dialed)
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Orders and delays printed by go-libp2p's `DefaultDialRanker`; private and public groups
    /// are merged by delay here.
    #[test]
    fn addresses_are_ranked_like_go_libp2p() {
        for (addrs, want) in [
            (
                "203.0.113.7:9 203.0.113.7:4 198.51.100.1:6",
                "203.0.113.7:4@0 198.51.100.1:6@250 203.0.113.7:9@250",
            ),
            (
                "203.0.113.7:9 [2001:db8::1]:40 203.0.113.8:4 [2001:db8::2]:50",
                "[2001:db8::1]:40@0 203.0.113.8:4@250 [2001:db8::2]:50@500 203.0.113.7:9@500",
            ),
            (
                "203.0.113.7:9 192.168.1.2:8 127.0.0.1:9 10.0.0.1:2 203.0.113.7:3",
                "10.0.0.1:2@0 203.0.113.7:3@0 192.168.1.2:8@30 127.0.0.1:9@30 203.0.113.7:9@250",
            ),
            (
                "[2001:db8::1]:40 [2001:db8::2]:50 [2001:db8::3]:60",
                "[2001:db8::1]:40@0 [2001:db8::2]:50@250 [2001:db8::3]:60@250",
            ),
            (
                "[::1]:7 [fd00::1]:5 172.16.0.1:8 172.16.0.2:9",
                "[fd00::1]:5@0 172.16.0.1:8@30 [::1]:7@60 172.16.0.2:9@60",
            ),
        ] {
            let addrs: Vec<SocketAddr> = addrs.split(' ').map(|a| a.parse().unwrap()).collect();
            let got: Vec<String> = rank(&addrs)
                .iter()
                .map(|(addr, delay)| format!("{addr}@{}", delay.as_millis()))
                .collect();
            assert_eq!(got.join(" "), want);
        }
    }

    /// Checked against go-multiaddr's `manet.IsPublicAddr`.
    #[test]
    fn public_addresses_are_the_ones_go_multiaddr_lists() {
        for (ip, want) in [
            ("8.8.8.8", true),
            ("127.0.0.1", false),
            ("100.64.0.1", false),
            ("0.1.2.3", false),
            ("192.0.0.63", false),
            ("192.0.0.64", true),
            ("192.0.2.1", false),
            ("192.88.99.1", false),
            ("198.19.0.1", false),
            ("198.20.0.1", true),
            ("198.51.100.1", false),
            ("203.0.113.7", false),
            ("224.0.0.1", false),
            ("250.0.0.1", false),
            ("2606:4700::1", true),
            ("3fff::1", true),
            ("4000::1", false),
            ("2001:db8::1", false),
            ("2001:db9::1", true),
            ("ff02::1", false),
            ("fd00::1", false),
            ("fe80::1", false),
            ("::1", false),
            ("64:ff9b::a00:1", true),
            ("64:ff9b:0:0:0:1::1", false),
            ("64:ff9b:1:2::1", true),
            ("64:ff9b:2::1", false),
            ("::ffff:8.8.8.8", false),
        ] {
            assert_eq!(is_public(ip.parse().unwrap()), want, "{ip}");
        }
    }

    /// Checked against go-multiaddr's `manet.IsPrivateAddr`.
    #[test]
    fn private_addresses_are_the_ones_go_multiaddr_lists() {
        for (ip, want) in [
            ("100.64.0.1", true),
            ("169.254.1.1", true),
            ("172.15.0.1", false),
            ("172.31.0.1", true),
            ("192.0.2.1", false),
            ("224.0.0.1", false),
            ("11.0.0.1", false),
            ("::1", true),
            ("fc00::1", true),
            ("fe80::1", true),
            ("fec0::1", false),
            ("::ffff:10.0.0.1", false),
            ("64:ff9b::a00:1", false),
            ("2001:db8::1", false),
        ] {
            assert_eq!(is_private(ip.parse().unwrap()), want, "{ip}");
        }
    }
}
