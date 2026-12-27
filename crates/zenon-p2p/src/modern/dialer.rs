//! Dialing one peer at several addresses, in the order and at the pace of go-libp2p
//! (`p2p/net/swarm/{dial_ranker,dial_sync,dial_worker,swarm_dial}.go`): the likeliest address first,
//! the others a little later unless it has answered by then, and the first finished handshake wins.
//! There is one dial to a peer at a time, for all who want to reach it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant};

use super::conn_limiter::ConnPermit;
use super::multiaddr::{Multiaddr, Protocol};
use super::multistream::{dialer_select, MultistreamError};
use super::noise::{
    handshake_initiator, ModernPeerId, ModernPublicKey, NoiseError, NoiseStream, NOISE_PROTOCOL_ID,
};
use super::yamux::YAMUX_PROTOCOL_ID;
use super::{tcp, ModernError, ModernPeerSession, ServerShared};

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

/// How many addresses all the names of a peer may stand for (`maximumResolvedAddresses`).
const MAX_RESOLVED_ADDRS: usize = 100;

/// How many names lookups in the DHT may look up at once. Strangers choose these names, and each takes
/// a thread that the rest of the node needs too until the system gives up, which may be long after we
/// have. Go's own resolver needs no thread.
pub(super) const NAMES: usize = 32;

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

/// The attempts to reach one peer, or whoever answers.
struct Dial {
    shared: Arc<ServerShared>,
    expected_peer_id: Option<ModernPeerId>,
    start: Instant,
    /// Addresses whose turn has not come, with the time after `start` when it does.
    waiting: VecDeque<(SocketAddr, Duration)>,
    /// All that there are and have been.
    known: HashSet<SocketAddr>,
    slots: Arc<Semaphore>,
    attempts: JoinSet<(SocketAddr, Result<Upgraded, ModernError>)>,
    connected_tx: mpsc::UnboundedSender<SocketAddr>,
    connected_rx: mpsc::UnboundedReceiver<SocketAddr>,
    /// Public addresses that have connected get a moment to finish before others are tried.
    upgrading: HashMap<SocketAddr, Instant>,
    last_err: ModernError,
    collided: bool,
    timed_out: bool,
}

impl Dial {
    fn new(shared: &Arc<ServerShared>, expected_peer_id: Option<&ModernPeerId>) -> Self {
        let (connected_tx, connected_rx) = mpsc::unbounded_channel();
        Self {
            shared: Arc::clone(shared),
            expected_peer_id: expected_peer_id.cloned(),
            start: Instant::now(),
            waiting: VecDeque::new(),
            known: HashSet::new(),
            slots: Arc::new(Semaphore::new(DIALS_PER_PEER)),
            attempts: JoinSet::new(),
            connected_tx,
            connected_rx,
            upgrading: HashMap::new(),
            last_err: ModernError::NoAddress,
            collided: false,
            timed_out: false,
        }
    }

    /// Those of `addrs` that are new are dialed as well.
    fn add(&mut self, addrs: &[SocketAddr]) {
        let new = rank(addrs).into_iter();
        self.waiting
            .extend(new.filter(|(addr, _)| self.known.insert(*addr)));
        let waiting = self.waiting.make_contiguous();
        waiting.sort_by_key(|&(_, delay)| delay);
    }

    /// Whether all addresses that there have been have failed.
    fn is_over(&self) -> bool {
        self.waiting.is_empty() && self.attempts.is_empty()
    }

    /// Dials the addresses side by side, and those that `more` brings, and returns the first
    /// connection to finish its handshake. The other attempts end with the dial, before either side
    /// has a session for them. If all of them fail, a simultaneous open is the reason given, unless
    /// one ran into its time limit (`isSimultaneousOpenDialErr`). It may be given up at any time and
    /// called again.
    async fn first(
        &mut self,
        more: &mut mpsc::UnboundedReceiver<Vec<SocketAddr>>,
    ) -> Result<Upgraded, ModernError> {
        loop {
            let next = self.waiting.front().map(|&(_, delay)| {
                let held = self.upgrading.values().max().copied().unwrap_or(self.start);
                let due = held.max(self.start + delay);
                let idle = self.attempts.is_empty();
                (delay, if idle { self.start } else { due })
            });
            if self.is_over() {
                let last_err = std::mem::replace(&mut self.last_err, ModernError::NoAddress);
                return Err(match (self.collided, self.timed_out) {
                    (true, false) => ModernError::SimultaneousOpen,
                    (true, true) => ModernError::Timeout,
                    (false, _) => last_err,
                });
            }
            let (delay, due) = next.unwrap_or((Duration::ZERO, self.start));
            tokio::select! {
                Some(done) = self.attempts.join_next() => match done {
                    Ok((_, Ok(upgraded))) => return Ok(upgraded),
                    Ok((addr, Err(err))) => {
                        self.upgrading.remove(&addr);
                        self.has_failed(addr);
                        self.collided |= matches!(err, ModernError::SimultaneousOpen);
                        self.timed_out |= matches!(err, ModernError::Timeout);
                        self.last_err = err;
                    }
                    Err(err) => self.last_err = ModernError::Io(err.into()),
                },
                Some(addr) = self.connected_rx.recv() => {
                    if is_public(addr.ip()) {
                        self.upgrading.insert(addr, Instant::now() + PUBLIC_DELAY);
                    }
                }
                Some(addrs) = more.recv() => self.add(&addrs),
                () = tokio::time::sleep_until(due), if next.is_some() => {
                    while self.waiting.front().is_some_and(|w| w.1 == delay) {
                        let Some((addr, _)) = self.waiting.pop_front() else {
                            break;
                        };
                        self.attempt(addr);
                    }
                }
            }
        }
    }

    fn attempt(&mut self, addr: SocketAddr) {
        if self.is_held_back(&addr) {
            // Who wants to reach the peer all the same can bring it again.
            self.known.remove(&addr);
            self.last_err = ModernError::DialBackoff;
            return;
        }
        let shared = Arc::clone(&self.shared);
        let expected = self.expected_peer_id.clone();
        let connected = self.connected_tx.clone();
        let slots = Arc::clone(&self.slots);
        self.attempts.spawn(async move {
            let _slot = slots.acquire().await;
            let _place = shared.dial_slots.acquire().await;
            let mut attempt = shared.black_hole.attempt(&addr);
            let dial = dial_addr(&shared, addr, expected.as_ref(), &connected);
            let dialed = dial.await;
            attempt.ok = dialed.is_ok();
            (addr, dialed)
        });
    }

    fn is_held_back(&self, addr: &SocketAddr) -> bool {
        let backoff = self.shared.dial_backoff.lock();
        let peer = self.expected_peer_id.as_ref();
        peer.is_some_and(|peer| backoff.holds(peer, addr, std::time::Instant::now()))
    }

    fn has_failed(&self, addr: SocketAddr) {
        if let Some(peer) = &self.expected_peer_id {
            let mut backoff = self.shared.dial_backoff.lock();
            backoff.failed(peer, addr, std::time::Instant::now());
        }
    }
}

/// Dials `addrs` on its own and returns the first connection to finish its handshake.
pub(super) async fn dial_first(
    shared: &Arc<ServerShared>,
    addrs: &[SocketAddr],
    expected_peer_id: Option<&ModernPeerId>,
) -> Result<Upgraded, ModernError> {
    let mut dial = Dial::new(shared, expected_peer_id);
    dial.add(addrs);
    let (_, mut no_more) = mpsc::unbounded_channel();
    dial.first(&mut no_more).await
}

/// What has become of a dial.
pub(super) type Dialed = Result<Arc<ModernPeerSession>, Arc<ModernError>>;

/// A dial in progress. Whoever wants to reach the same peer in the meantime waits for it too, and
/// adds the addresses that they know (`activeDial`).
pub(super) struct SharedDial {
    more: mpsc::UnboundedSender<Vec<SocketAddr>>,
    outcome: Arc<watch::Sender<Option<Dialed>>>,
}

impl SharedDial {
    /// Waits for the dial too, and brings it `addrs`. With them it has to know that somebody waits,
    /// because it ends with the last who does (`dialSync.getActiveDial`).
    fn join(&self, addrs: Vec<SocketAddr>) -> watch::Receiver<Option<Dialed>> {
        let outcome = self.outcome.subscribe();
        // A dial takes itself out only after it has looked for this.
        let _ = self.more.send(addrs);
        outcome
    }
}

/// Dials `peer_id` at `addrs`, together with those who are at it already. The dial ends when nobody
/// waits for its outcome any more (`dialSync.Dial`).
pub(super) fn dial_together(
    shared: &Arc<ServerShared>,
    peer_id: &ModernPeerId,
    addrs: Vec<SocketAddr>,
) -> watch::Receiver<Option<Dialed>> {
    let mut dials = shared.dials.lock();
    if let Some(dial) = dials.get(peer_id) {
        return dial.join(addrs);
    }
    let (more, mut more_rx) = mpsc::unbounded_channel();
    let outcome = Arc::new(watch::Sender::new(None));
    let waiting = outcome.subscribe();
    let dial = SharedDial {
        more,
        outcome: Arc::clone(&outcome),
    };
    dials.insert(peer_id.clone(), dial);
    drop(dials);

    let (shared, peer_id) = (Arc::clone(shared), peer_id.clone());
    tokio::spawn(async move {
        let mut dial = Dial::new(&shared, Some(&peer_id));
        dial.add(&addrs);
        let dialed = loop {
            let won = tokio::select! {
                biased;
                () = shared.cancel.cancelled() => Err(ModernError::Stopped),
                () = outcome.closed() => Err(ModernError::Timeout),
                won = dial.first(&mut more_rx) => won,
            };
            // Only the handshakes are given up: a session in the peer table has to get its tasks.
            let dialed = match won {
                Ok(won) => shared.adopt_dialed(won).await,
                Err(err) => Err(err),
            };
            let mut dials = shared.dials.lock();
            let mut joined = false;
            while let Ok(addrs) = more_rx.try_recv() {
                dial.add(&addrs);
                joined = true;
            }
            // Who has come in the last moment with addresses that have failed gets the error as well.
            let goes_on = joined && !dial.is_over() && !shared.cancel.is_cancelled();
            if dialed.is_ok() || !goes_on {
                dials.remove(&peer_id);
                break dialed;
            }
        };
        // The peer may have connected to us while its addresses failed (`dialWorker.dispatchError`).
        let dialed = dialed.or_else(|err| shared.session(&peer_id).ok_or(Arc::new(err)));
        outcome.send_replace(Some(dialed));
    });
    waiting
}

/// Where a multiaddr leads to.
#[derive(Debug, PartialEq)]
pub(super) enum Target {
    At(SocketAddr),
    Named { host: Protocol, port: u16 },
}

impl Target {
    /// Where the addresses of `peer_id` among `addrs` lead to, without repetitions.
    pub(super) fn all(peer_id: &ModernPeerId, addrs: &[Vec<u8>]) -> Vec<Self> {
        let mut targets = Vec::with_capacity(addrs.len());
        for target in addrs.iter().filter_map(|raw| Self::of(peer_id, raw)) {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets
    }

    /// Reads an address of `peer_id` of the form `/ip4|ip6|dns|dns4|dns6/<host>/tcp/<port>[/p2p/<id>]`.
    /// Other transports (QUIC, WebSocket, relays) are not dialable by P2P-A, and the addresses of
    /// other peers are none of this one (`peer.SplitAddr`).
    fn of(peer_id: &ModernPeerId, raw: &[u8]) -> Option<Self> {
        let addr = Multiaddr::from_bytes(raw).ok()?;
        let (host, port) = match addr.protocols() {
            [host, Protocol::Tcp(port)] => (host, *port),
            [host, Protocol::Tcp(port), Protocol::P2p(id)] if id == peer_id => (host, *port),
            _ => return None,
        };
        match host {
            Protocol::Ip4(ip) => Some(Self::At((*ip, port).into())),
            Protocol::Ip6(ip) => Some(Self::At((*ip, port).into())),
            Protocol::Dns(_) | Protocol::Dns4(_) | Protocol::Dns6(_) => {
                let host = host.clone();
                Some(Self::Named { host, port })
            }
            _ => None,
        }
    }

    /// The address, unless it has to be looked up.
    pub(super) fn addr(&self) -> Option<SocketAddr> {
        match self {
            Self::At(addr) => Some(*addr),
            Self::Named { .. } => None,
        }
    }
}

/// The addresses that the names among `targets` stand for, but no more than
/// [`MAX_RESOLVED_ADDRS`] (`Swarm.resolveAddrs`). If there are `slots`, each name takes one.
pub(super) async fn resolve(targets: &[Target], slots: Option<&Arc<Semaphore>>) -> Vec<SocketAddr> {
    let mut resolved = Vec::new();
    for target in targets {
        let (name, port, v4, v6) = match target {
            Target::Named { host, port } => match host {
                Protocol::Dns(name) => (name, *port, true, true),
                Protocol::Dns4(name) => (name, *port, true, false),
                Protocol::Dns6(name) => (name, *port, false, true),
                _ => continue,
            },
            Target::At(_) => continue,
        };
        let found = look_up(name.clone(), port, slots).await.into_iter();
        let found = found.filter(|addr| if addr.is_ipv4() { v4 } else { v6 });
        resolved.extend(found.take(MAX_RESOLVED_ADDRS - resolved.len()));
        if resolved.len() >= MAX_RESOLVED_ADDRS {
            break;
        }
    }
    resolved
}

/// Looks one name up, if it gets a slot. That is free again when the system is done, whether somebody still waits for
/// the answer or not.
async fn look_up(name: String, port: u16, slots: Option<&Arc<Semaphore>>) -> Vec<SocketAddr> {
    let slot = match slots {
        Some(slots) => match Arc::clone(slots).acquire_owned().await {
            Ok(slot) => Some(slot),
            Err(_) => return Vec::new(),
        },
        None => None,
    };
    let look_up = tokio::spawn(async move {
        let _slot = slot;
        let found = tokio::net::lookup_host((name, port)).await;
        found.map(Vec::from_iter).unwrap_or_default()
    });
    look_up.await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    use super::super::noise::ModernIdentity;
    use super::super::{ModernConfig, ModernServer};
    use super::*;

    async fn node() -> ModernServer {
        let identity = ModernIdentity::generate_ed25519().unwrap();
        let at = "127.0.0.1:0".parse().unwrap();
        let node = ModernServer::bind(at, identity, ModernConfig::default());
        node.await.unwrap()
    }

    /// Keeps the dial to `id` from ending until the returned function is called, which brings it
    /// `addrs` and waits for it like all who come late. The timers of the runtime may stand still
    /// until then, because the dial waits on a thread of it.
    async fn hold_up(
        node: &ModernServer,
        id: &ModernPeerId,
        addrs: Vec<SocketAddr>,
    ) -> impl FnOnce() -> watch::Receiver<Option<Dialed>> {
        let (shared, id) = (Arc::clone(&node.shared), id.clone());
        let (locked, is_locked) = tokio::sync::oneshot::channel();
        let (go_on, waiting) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let dials = shared.dials.lock();
            locked.send(()).unwrap();
            waiting.recv().unwrap();
            let dial = dials.get(&id).unwrap();
            let mut waiting = addrs.into_iter().map(|addr| dial.join(vec![addr]));
            waiting.next_back().unwrap()
        });
        is_locked.await.unwrap();
        move || {
            go_on.send(()).unwrap();
            holder.join().unwrap()
        }
    }

    async fn outcome(mut dial: watch::Receiver<Option<Dialed>>) -> Dialed {
        let outcome = dial.wait_for(Option::is_some);
        let outcome = timeout(Duration::from_secs(5), outcome).await;
        outcome.unwrap().unwrap().clone().unwrap()
    }

    /// Who comes while a dial is ending and brings only addresses that have failed hears why they
    /// have. Another address starts it again, whoever has come before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dial_ends_with_the_reason_or_goes_on_with_other_addresses() {
        let (node, peer) = (node().await, node().await);
        let id = peer.local_peer_id();
        for other in [None, Some(peer.listen_addr())] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fails = listener.local_addr().unwrap();
            let first = dial_together(&node.shared, id, vec![fails]);
            let (mut tcp, _) = listener.accept().await.unwrap();
            let addrs = [Some(fails), other].into_iter().flatten().collect();
            let bring = hold_up(&node, id, addrs).await;
            tcp.write_all(b"\x06hello\n\x06hello\n").await.unwrap();
            let has_failed = || {
                let backoff = node.shared.dial_backoff.lock();
                backoff.holds(id, &fails, std::time::Instant::now())
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            while !has_failed() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            for dial in [first, bring()] {
                match outcome(dial).await {
                    Ok(session) => assert_eq!(Some(session.remote_addr), other),
                    Err(err) => {
                        assert!(matches!(*err, ModernError::Multistream(_)), "{err:?}");
                        assert_eq!(other, None);
                    }
                }
            }
        }
    }

    /// A dial that all have given up goes on if somebody comes who wants the same addresses.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dial_goes_on_for_who_comes_when_the_others_have_left() {
        let (node, peer) = (node().await, node().await);
        let id = peer.local_peer_id();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow = listener.local_addr().unwrap();
        let first = dial_together(&node.shared, id, vec![slow]);
        let (mut tcp, _) = listener.accept().await.unwrap();
        let bring = hold_up(&node, id, vec![slow]).await;
        drop(first);
        std::thread::sleep(Duration::from_millis(50));
        let late = bring();
        let mut there = TcpStream::connect(peer.listen_addr()).await.unwrap();
        tokio::spawn(async move {
            tokio::io::copy_bidirectional(&mut tcp, &mut there)
                .await
                .ok()
        });
        assert_eq!(outcome(late).await.unwrap().remote_addr, slow);
    }

    /// A dial that has addresses from somebody knows that they wait for it. If it did not, it would end
    /// when those who came earlier leave (`dialSync.getActiveDial` counts the caller first).
    #[test]
    fn who_joins_a_dial_is_counted_before_it_hears_of_them() {
        const TIMES: usize = 10_000;
        let (more, mut more_rx) = mpsc::unbounded_channel();
        let outcome = Arc::new(watch::Sender::new(None));
        let dial = SharedDial {
            more,
            outcome: Arc::clone(&outcome),
        };
        let (counted, is_counted) = std::sync::mpsc::channel();
        let joining = std::thread::spawn(move || {
            for _ in 0..TIMES {
                let _waiting = dial.join(Vec::new());
                is_counted.recv().unwrap();
            }
        });
        for n in 0..TIMES {
            while more_rx.try_recv().is_err() {
                std::thread::yield_now();
            }
            assert!(outcome.receiver_count() > 0, "after {n}");
            counted.send(()).unwrap();
        }
        joining.join().unwrap();
    }

    /// Once the names of a peer stand for as many addresses as we dial, no others are looked up
    /// (`chainResolvers`).
    #[test]
    fn names_are_looked_up_until_there_are_enough_addresses() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().max_blocking_threads(1).build();
        runtime.unwrap().block_on(async {
            // Names wait for this thread, numbers do not.
            let (_free, busy) = std::sync::mpsc::channel::<()>();
            tokio::task::spawn_blocking(move || busy.recv());
            let named = |host: &str, port| {
                let host = Protocol::Dns4(host.to_owned());
                Target::Named { host, port }
            };
            let ports = 1..=MAX_RESOLVED_ADDRS as u16;
            let mut targets: Vec<Target> = ports.map(|port| named("127.0.0.1", port)).collect();
            targets.push(named("localhost", 1));
            let resolved = timeout(Duration::from_secs(5), resolve(&targets, None)).await;
            assert_eq!(resolved.unwrap().len(), MAX_RESOLVED_ADDRS);
        });
    }

    /// A dial is told of addresses that are in the address book as well. No name is looked up twice.
    #[test]
    fn the_same_address_is_one_target() {
        let id = ModernIdentity::Ed25519([7; 32]).peer_id();
        let raw = |addr: String| addr.parse::<Multiaddr>().unwrap().to_vec();
        let name = "/dns4/example.org/tcp/7";
        let addrs = [
            name.to_owned(),
            "/ip4/192.0.2.1/tcp/7".to_owned(),
            format!("{name}/p2p/{id}"),
            "/dns4/example.org/tcp/8".to_owned(),
            "/dns6/example.org/tcp/7".to_owned(),
            "/ip4/192.0.2.1/tcp/7".to_owned(),
        ];
        let named = |host: fn(String) -> Protocol, port| {
            let host = host("example.org".to_owned());
            Target::Named { host, port }
        };
        let want = [
            named(Protocol::Dns4, 7),
            Target::At("192.0.2.1:7".parse().unwrap()),
            named(Protocol::Dns4, 8),
            named(Protocol::Dns6, 7),
        ];
        assert_eq!(Target::all(&id, &addrs.map(raw)), want);
    }

    /// The names that lookups look up come from strangers. However slow they are, they take no more
    /// threads than there are slots, also when nobody waits for the answers any more. A peer that the
    /// node wants needs no slot.
    #[test]
    fn names_of_strangers_do_not_take_every_thread() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().max_blocking_threads(1).build();
        runtime.unwrap().block_on(async {
            let node = node().await;
            // The system does not answer before we say so.
            let (free, busy) = std::sync::mpsc::channel::<()>();
            tokio::task::spawn_blocking(move || busy.recv());
            let slots = &node.shared.name_slots;
            let name: Multiaddr = "/dns4/localhost/tcp/9".parse().unwrap();
            let name = [name.to_vec()];
            let soon = || Instant::now() + Duration::from_millis(5);
            for n in 1..=NAMES + 3 {
                let id = ModernIdentity::generate_ed25519().unwrap().peer_id();
                let wanted = node.connect(&id, &name, soon()).await;
                assert!(matches!(*wanted.unwrap_err(), ModernError::Timeout));
                assert_eq!(slots.available_permits(), (NAMES + 1).saturating_sub(n));
                node.shared.heard_of(&id, &name);
                let looked_up = node.connect(&id, &[], soon()).await;
                assert!(matches!(*looked_up.unwrap_err(), ModernError::Timeout));
                assert_eq!(slots.available_permits(), NAMES.saturating_sub(n));
            }
            drop(free);
            let all = slots.acquire_many(NAMES as u32);
            let all = timeout(Duration::from_secs(5), all).await;
            drop(all.expect("they are free again").unwrap());
        });
    }

    /// Without a slot no name is looked up, whatever the reason.
    #[tokio::test]
    async fn a_name_without_a_slot_is_not_looked_up() {
        let slots = Arc::new(Semaphore::new(1));
        let found = async || look_up("127.0.0.1".to_owned(), 9, Some(&slots)).await;
        assert_eq!(found().await, ["127.0.0.1:9".parse().unwrap()]);
        slots.close();
        assert_eq!(found().await, []);
    }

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
