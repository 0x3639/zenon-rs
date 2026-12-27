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
use tokio::sync::{mpsc, watch, Semaphore, SetOnce};
use tokio::task::{JoinError, JoinSet};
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

/// How many of the first are only for the addresses that the configuration has for a peer, if it has
/// any. The limit on connections with one peer does not allow for more dials than that in all.
const CONFIGURED_DIALS: usize = 4;

/// How many addresses all the names of a peer may stand for (`maximumResolvedAddresses`), those in the
/// configuration and the others each.
const MAX_RESOLVED_ADDRS: usize = 100;

/// How many names that do not stand in the configuration may be looked up at once. Strangers choose
/// them, and each takes a thread that the rest of the node needs too until the system gives up, which
/// may be long after we have. Go's own resolver needs no thread.
pub(super) const NAMES: usize = 32;

/// How many of them one dial has looked up or waiting for a place at a time, so that who names many for
/// one peer leaves places for others.
const NAMES_PER_DIAL: usize = 4;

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
/// listened on, but those that are `configured` before all others.
fn rank(addrs: &[SocketAddr], configured: &[SocketAddr]) -> Vec<(SocketAddr, Duration)> {
    let (private, public): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| is_private(a.ip()));
    let mut out = Vec::with_capacity(addrs.len());
    for (mut group, delay) in [(private, PRIVATE_DELAY), (public, PUBLIC_DELAY)] {
        group.sort_by_key(|a| (!configured.contains(a), a.is_ipv4(), a.port()));
        // With both families the first IPv4 address goes second, and the rest wait for it too. If it is
        // not configured, it goes behind all that are, and they do not wait for it.
        let ours = group.iter().filter(|a| configured.contains(a)).count();
        let first_v4 = group.iter().position(SocketAddr::is_ipv4);
        let first_v4 = first_v4.filter(|&i| i > 0);
        if let Some(i) = first_v4 {
            let second = if ours > i { 1 } else { ours.max(1) };
            group[second..=i].rotate_right(1);
        }
        out.extend(group.into_iter().enumerate().map(|(n, addr)| {
            let both = first_v4.is_some_and(|i| i < ours || n >= ours);
            let steps = n.min(if both { 2 } else { 1 });
            (addr, delay * steps as u32)
        }));
    }
    out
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
///
/// Go looks names up before it dials at all. Anybody can tell us of a peer, and may give a name that
/// takes long, so here the other addresses do not wait for them. Nor does what stands in the
/// configuration for the peer wait for anything that others say about it. The limits on connections
/// ([`super::conn_limiter`]) and on IPv6 dials that lead nowhere ([`super::black_hole`]) hold for it too,
/// as in Go, and others can use them up.
struct Dial {
    shared: Arc<ServerShared>,
    expected_peer_id: Option<ModernPeerId>,
    start: Instant,
    /// Addresses whose turn has not come, with the time after `start` when it does. Those of the
    /// configuration go first.
    waiting: VecDeque<(SocketAddr, Duration)>,
    /// All that there are and have been. Each is told if the configuration leads to it.
    known: HashMap<SocketAddr, Arc<SetOnce<()>>>,
    /// Names that are being looked up.
    names: HashSet<Name>,
    configured_names: Lookups,
    other_names: Lookups,
    configured_slots: Arc<Semaphore>,
    other_slots: Arc<Semaphore>,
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
        let configured = expected_peer_id.is_some_and(|peer| shared.configured.contains_key(peer));
        let configured = if configured { CONFIGURED_DIALS } else { 0 };
        Self {
            shared: Arc::clone(shared),
            expected_peer_id: expected_peer_id.cloned(),
            start: Instant::now(),
            waiting: VecDeque::new(),
            known: HashMap::new(),
            names: HashSet::new(),
            configured_names: Lookups::new(Semaphore::MAX_PERMITS),
            other_names: Lookups::new(NAMES_PER_DIAL),
            configured_slots: Arc::new(Semaphore::new(configured)),
            other_slots: Arc::new(Semaphore::new(DIALS_PER_PEER - configured)),
            attempts: JoinSet::new(),
            connected_tx,
            connected_rx,
            upgrading: HashMap::new(),
            last_err: ModernError::NoAddress,
            collided: false,
            timed_out: false,
        }
    }

    /// Those of `targets` that are new are dialed as well, names as soon as they have been looked up.
    /// Where a target comes from does not matter, but whether it stands in the configuration for this
    /// peer.
    fn add(&mut self, targets: Vec<Target>) {
        let (mut addrs, mut configured) = (Vec::new(), Vec::new());
        for target in targets {
            let own_slot = self.configured_slot(&target);
            match target {
                Target::At(addr) => {
                    addrs.push(addr);
                    configured.extend(own_slot.map(|_| addr));
                }
                Target::Named(name) => self.look_up(name, own_slot),
            }
        }
        self.add_addrs(&addrs, &configured);
    }

    fn configured_slot(&self, target: &Target) -> Option<Arc<Semaphore>> {
        let peer = self.expected_peer_id.as_ref()?;
        let mut targets = self.shared.configured.get(peer)?.iter();
        let (_, slot) = targets.find(|(configured, _)| configured == target)?;
        Some(Arc::clone(slot))
    }

    fn look_up(&mut self, name: Name, own_slot: Option<Arc<Semaphore>>) {
        let (lookups, slots) = match own_slot {
            Some(slot) => (&mut self.configured_names, slot),
            None => (&mut self.other_names, Arc::clone(&self.shared.name_slots)),
        };
        if lookups.left > 0 && self.names.insert(name.clone()) {
            let turns = Arc::clone(&lookups.turns);
            lookups.tasks.spawn(async move {
                let _turn = turns.acquire().await;
                look_up(name, slots).await
            });
        }
    }

    fn looked_up(&mut self, done: Result<(Name, Vec<SocketAddr>), JoinError>, is_configured: bool) {
        let Ok((name, mut addrs)) = done else {
            return;
        };
        // Who wants to reach an address that has been left out can bring the name again.
        self.names.remove(&name);
        let lookups = if is_configured {
            &mut self.configured_names
        } else {
            &mut self.other_names
        };
        addrs.truncate(lookups.left);
        lookups.left -= addrs.len();
        if lookups.left == 0 {
            lookups.tasks = JoinSet::new();
        }
        self.add_addrs(&addrs, if is_configured { &addrs } else { &[] });
    }

    fn add_addrs(&mut self, addrs: &[SocketAddr], configured: &[SocketAddr]) {
        let peer = self.expected_peer_id.as_ref();
        let addrs = match self.shared.addrs_to_dial(addrs, peer) {
            Ok(addrs) => addrs,
            Err(err) => {
                self.last_err = err;
                return;
            }
        };
        for (addr, delay) in rank(&addrs, configured) {
            let known = self.known.entry(addr).or_insert_with(|| {
                self.waiting.push_back((addr, delay));
                Arc::default()
            });
            if configured.contains(&addr) {
                let _ = known.set(());
                // Among addresses of others it may have had a later turn.
                for (_, turn) in self.waiting.iter_mut().filter(|(a, _)| *a == addr) {
                    *turn = delay.min(*turn);
                }
            }
        }
        let known = &self.known;
        let waiting = self.waiting.make_contiguous();
        waiting.sort_by_key(|(addr, delay)| (!known[addr].initialized(), *delay));
    }

    /// Whether everything that there has been has failed. If the peer has connected to us, there is no
    /// need for more names.
    fn is_over(&self) -> bool {
        let names = [&self.configured_names, &self.other_names];
        let peer = self.expected_peer_id.as_ref();
        self.waiting.is_empty()
            && self.attempts.is_empty()
            && (names.iter().all(|names| names.tasks.is_empty())
                || peer.is_some_and(|peer| self.shared.session(peer).is_some()))
    }

    /// Why no address could be reached: a simultaneous open, unless an attempt ran into its time limit
    /// (`isSimultaneousOpenDialErr`), or else the last thing that went wrong.
    fn reason(self) -> ModernError {
        match (self.collided, self.timed_out) {
            (true, false) => ModernError::SimultaneousOpen,
            (true, true) => ModernError::Timeout,
            (false, _) => self.last_err,
        }
    }

    /// Dials the addresses side by side, and those that `more` brings, and returns the first
    /// connection to finish its handshake, or none if all of them fail. The other attempts end with the
    /// dial, before either side has a session for them. It may be given up at any time and called
    /// again.
    async fn first(&mut self, more: &mut mpsc::UnboundedReceiver<Vec<Target>>) -> Option<Upgraded> {
        loop {
            while let Ok(targets) = more.try_recv() {
                self.add(targets);
            }
            if self.is_over() {
                return None;
            }
            let next = self.waiting.front().map(|first| self.turn(first));
            let due = next.filter(|_| !self.attempts.is_empty());
            let due = due.map_or(self.start, |(is_configured, delay)| {
                let held = self.upgrading.values().max().filter(|_| !is_configured);
                (self.start + delay).max(held.copied().unwrap_or(self.start))
            });
            tokio::select! {
                Some(done) = self.attempts.join_next() => match done {
                    Ok((_, Ok(upgraded))) => return Some(upgraded),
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
                Some(done) = self.configured_names.tasks.join_next() => self.looked_up(done, true),
                Some(done) = self.other_names.tasks.join_next() => self.looked_up(done, false),
                Some(targets) = more.recv() => self.add(targets),
                () = tokio::time::sleep_until(due), if next.is_some() => {
                    while self.waiting.front().map(|first| self.turn(first)) == next {
                        let Some((addr, _)) = self.waiting.pop_front() else {
                            break;
                        };
                        self.attempt(addr);
                    }
                }
            }
        }
    }

    /// Whether an address that waits is one of the configuration, and when it has its turn.
    fn turn(&self, (addr, delay): &(SocketAddr, Duration)) -> (bool, Duration) {
        (self.known[addr].initialized(), *delay)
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
        let is_configured = Arc::clone(&self.known[&addr]);
        let configured_slots = Arc::clone(&self.configured_slots);
        let slots = Arc::clone(&self.other_slots);
        self.attempts.spawn(async move {
            let _slots = tokio::select! {
                biased;
                slot = async {
                    is_configured.wait().await;
                    configured_slots.acquire().await
                } => (slot, None),
                slots = async {
                    let slot = slots.acquire().await;
                    (slot, Some(shared.dial_slots.acquire().await))
                } => slots,
            };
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

/// Dials those of `addrs` that are worth it on its own and returns the first connection to finish its
/// handshake.
pub(super) async fn dial_first(
    shared: &Arc<ServerShared>,
    addrs: &[SocketAddr],
    expected_peer_id: Option<&ModernPeerId>,
) -> Result<Upgraded, ModernError> {
    let mut dial = Dial::new(shared, expected_peer_id);
    dial.add(addrs.iter().copied().map(Target::At).collect());
    let (_, mut no_more) = mpsc::unbounded_channel();
    let won = dial.first(&mut no_more).await;
    won.ok_or_else(|| dial.reason())
}

/// What has become of a dial.
pub(super) type Dialed = Result<Arc<ModernPeerSession>, Arc<ModernError>>;

/// A dial in progress. Whoever wants to reach the same peer in the meantime waits for it too, and
/// adds the addresses that they know (`activeDial`).
pub(super) struct SharedDial {
    more: mpsc::UnboundedSender<Vec<Target>>,
    outcome: Arc<watch::Sender<Option<Dialed>>>,
}

impl SharedDial {
    /// Waits for the dial, and brings it `targets`. With them it has to know that somebody waits,
    /// because it ends with the last who does (`dialSync.getActiveDial`).
    fn join(&self, targets: Vec<Target>) -> watch::Receiver<Option<Dialed>> {
        let outcome = self.outcome.subscribe();
        // A dial takes itself out only after it has looked for this.
        let _ = self.more.send(targets);
        outcome
    }
}

/// Dials `peer_id` at those of `targets` that are worth it, together with those who are at it already.
/// The dial ends when nobody waits for its outcome any more (`dialSync.Dial`).
pub(super) fn dial_together(
    shared: &Arc<ServerShared>,
    peer_id: &ModernPeerId,
    targets: Vec<Target>,
) -> watch::Receiver<Option<Dialed>> {
    let mut dials = shared.dials.lock();
    if let Some(dial) = dials.get(peer_id) {
        return dial.join(targets);
    }
    let mut dial = Dial::new(shared, Some(peer_id));
    let (more, mut more_rx) = mpsc::unbounded_channel();
    let outcome = Arc::new(watch::Sender::new(None));
    let shared_dial = SharedDial {
        more,
        outcome: Arc::clone(&outcome),
    };
    let waiting = shared_dial.join(targets);
    dials.insert(peer_id.clone(), shared_dial);
    drop(dials);

    let (shared, peer_id) = (Arc::clone(shared), peer_id.clone());
    tokio::spawn(async move {
        let session = loop {
            let won = tokio::select! {
                biased;
                () = shared.cancel.cancelled() => None,
                () = outcome.closed() => None,
                won = dial.first(&mut more_rx) => won,
            };
            // Only the handshakes are given up: a session in the peer table has to get its tasks.
            let mut session = None;
            if let Some(won) = won {
                match shared.adopt_dialed(won).await {
                    Ok(adopted) => session = Some(adopted),
                    Err(err) => dial.last_err = err,
                }
            }
            let mut dials = shared.dials.lock();
            // Who has come in the last moment may have brought something new.
            let goes_on = !more_rx.is_empty() && outcome.receiver_count() > 0;
            if session.is_some() || !goes_on || shared.cancel.is_cancelled() {
                dials.remove(&peer_id);
                break session;
            }
        };
        // The peer may have connected to us while its addresses failed (`dialWorker.dispatchError`).
        let session = session.or_else(|| shared.session(&peer_id));
        let dialed = session.ok_or_else(|| {
            Arc::new(if shared.cancel.is_cancelled() {
                ModernError::Stopped
            } else {
                dial.reason()
            })
        });
        outcome.send_replace(Some(dialed));
    });
    waiting
}

/// Where a multiaddr leads to.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    At(SocketAddr),
    Named(Name),
}

/// A name, and whether it stands for IPv4 addresses, for IPv6 ones or for both.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Name {
    host: String,
    port: u16,
    v4: bool,
    v6: bool,
}

impl Target {
    /// Reads an address of `peer_id` of the form `/ip4|ip6|dns|dns4|dns6/<host>/tcp/<port>[/p2p/<id>]`.
    /// Other transports (QUIC, WebSocket, relays) are not dialable by P2P-A, and the addresses of
    /// other peers are none of this one (`peer.SplitAddr`).
    pub(super) fn of(peer_id: &ModernPeerId, raw: &[u8]) -> Option<Self> {
        let addr = Multiaddr::from_bytes(raw).ok()?;
        let (host, port) = match addr.protocols() {
            [host, Protocol::Tcp(port)] => (host, *port),
            [host, Protocol::Tcp(port), Protocol::P2p(id)] if id == peer_id => (host, *port),
            _ => return None,
        };
        let (host, v4, v6) = match host {
            Protocol::Ip4(ip) => return Some(Self::At((*ip, port).into())),
            Protocol::Ip6(ip) => return Some(Self::At((*ip, port).into())),
            Protocol::Dns(name) => (name.clone(), true, true),
            Protocol::Dns4(name) => (name.clone(), true, false),
            Protocol::Dns6(name) => (name.clone(), false, true),
            _ => return None,
        };
        Some(Self::Named(Name { host, port, v4, v6 }))
    }
}

/// Names of one peer that are being looked up.
struct Lookups {
    tasks: JoinSet<(Name, Vec<SocketAddr>)>,
    /// How many of them go on at a time.
    turns: Arc<Semaphore>,
    /// How many more addresses they may stand for.
    left: usize,
}

impl Lookups {
    fn new(at_a_time: usize) -> Self {
        Self {
            tasks: JoinSet::new(),
            turns: Arc::new(Semaphore::new(at_a_time)),
            left: MAX_RESOLVED_ADDRS,
        }
    }
}

/// Looks a name up, if it gets one of `slots`, which is free again when the system is done, whether
/// somebody still waits for the answer or not.
async fn look_up(name: Name, slots: Arc<Semaphore>) -> (Name, Vec<SocketAddr>) {
    let Ok(slot) = slots.acquire_owned().await else {
        return (name, Vec::new());
    };
    let host = (name.host.clone(), name.port);
    let found = tokio::spawn(async move {
        let _slot = slot;
        let found = tokio::net::lookup_host(host).await;
        found.map(Vec::from_iter).unwrap_or_default()
    });
    let mut found = found.await.unwrap_or_default();
    found.retain(|addr| if addr.is_ipv4() { name.v4 } else { name.v6 });
    (name, found)
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    use super::super::noise::ModernIdentity;
    use super::super::protocols::encode_tcp_multiaddr;
    use super::super::{ModernConfig, ModernServer};
    use super::*;

    async fn node() -> ModernServer {
        node_with(Vec::new()).await
    }

    async fn node_with(configured_peers: Vec<(ModernPeerId, Vec<Vec<u8>>)>) -> ModernServer {
        let config = ModernConfig {
            configured_peers,
            ..ModernConfig::default()
        };
        let at = "127.0.0.1:0".parse().unwrap();
        let node = ModernServer::bind(at, ModernIdentity::generate_ed25519().unwrap(), config);
        node.await.unwrap()
    }

    fn some_id() -> ModernPeerId {
        ModernIdentity::generate_ed25519().unwrap().peer_id()
    }

    fn raw(addr: &str) -> Vec<u8> {
        addr.parse::<Multiaddr>().unwrap().to_vec()
    }

    /// An IPv4 address or name to look up. Addresses do not need the thread that names wait for.
    fn named(host: &str, port: u16) -> Target {
        Target::of(&some_id(), &raw(&format!("/dns4/{host}/tcp/{port}"))).unwrap()
    }

    /// Does not need the clock of the runtime.
    async fn until(what: &str, is_so: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !is_so() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            tokio::task::yield_now().await;
        }
    }

    /// Names are not looked up before the returned sender is gone.
    fn slow_system() -> (tokio::runtime::Runtime, std::sync::mpsc::Sender<()>) {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().max_blocking_threads(1).build();
        let runtime = runtime.unwrap();
        let (answers, busy) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || busy.recv());
        (runtime, answers)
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
            let targets = addrs.into_iter().map(Target::At);
            let mut waiting = targets.map(|target| dial.join(vec![target]));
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
            let first = dial_together(&node.shared, id, vec![Target::At(fails)]);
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
        let first = dial_together(&node.shared, id, vec![Target::At(slow)]);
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
        /// Notes how many wait when the dial is woken, which a caller does while it sends.
        struct Woken {
            outcome: Arc<watch::Sender<Option<Dialed>>>,
            waiting: OnceLock<usize>,
        }
        impl std::task::Wake for Woken {
            fn wake(self: Arc<Self>) {
                let _ = self.waiting.set(self.outcome.receiver_count());
            }
        }

        let (more, mut more_rx) = mpsc::unbounded_channel();
        let outcome = Arc::new(watch::Sender::new(None));
        let dial = SharedDial {
            more,
            outcome: Arc::clone(&outcome),
        };
        let woken = Arc::new(Woken {
            outcome,
            waiting: OnceLock::new(),
        });
        let waker = std::task::Waker::from(Arc::clone(&woken));
        let mut context = std::task::Context::from_waker(&waker);
        assert!(more_rx.poll_recv(&mut context).is_pending());
        let _waiting = dial.join(Vec::new());
        assert_eq!(woken.waiting.get(), Some(&1));
    }

    /// Once the names of a peer stand for as many addresses as we dial, no others are looked up
    /// (`chainResolvers`). That is no concern of a name that stands in the configuration.
    #[test]
    fn names_are_looked_up_until_there_are_enough_addresses() {
        let (runtime, _answers) = slow_system();
        runtime.block_on(async {
            let peer = node().await;
            let port = peer.listen_addr().port();
            let at = raw(&format!("/dns4/127.0.0.1/tcp/{port}"));
            let id = peer.local_peer_id();
            let node = node_with(vec![(id.clone(), vec![at])]).await;
            let slot = &node.shared.configured[id][0].1;
            let slot = slot.acquire().await.unwrap();

            let mut dial = Dial::new(&node.shared, Some(id));
            // Hardly anybody listens at these ports.
            let ports = 900..900 + MAX_RESOLVED_ADDRS as u16;
            let mut targets: Vec<Target> = ports.map(|port| named("127.0.0.1", port)).collect();
            targets.extend([named("127.0.0.1", port), named("localhost", 1)]);
            dial.add(targets);
            let (_, mut no_more) = mpsc::unbounded_channel();
            let start = Instant::now();
            while dial.known.len() < MAX_RESOLVED_ADDRS || !dial.attempts.is_empty() {
                assert!(start.elapsed() < Duration::from_secs(20));
                let some_time = timeout(Duration::from_millis(5), dial.first(&mut no_more));
                assert!(some_time.await.is_err(), "a name is left");
            }
            assert!(dial.other_names.tasks.is_empty());
            assert_eq!(dial.known.len(), MAX_RESOLVED_ADDRS);
            drop(slot);
            let won = timeout(Duration::from_secs(20), dial.first(&mut no_more)).await;
            assert_eq!(won.unwrap().unwrap().addr, peer.listen_addr());
        });
    }

    /// A dial is told of addresses that are in the address book as well. No name is looked up twice at
    /// the same time.
    #[tokio::test]
    async fn the_same_address_is_one_target() {
        let (node, id) = (node().await, some_id());
        let slots = node.shared.name_slots.acquire_many(NAMES as u32).await;
        let name = "/dns4/example.org/tcp/7";
        let addrs = [
            name,
            "/ip4/192.0.2.1/tcp/7",
            &format!("{name}/p2p/{id}"),
            "/dns4/example.org/tcp/8",
            "/dns6/example.org/tcp/7",
            "/dns/example.org/tcp/7",
            "/ip4/192.0.2.1/tcp/7",
        ];
        let targets = addrs.map(|addr| Target::of(&id, &raw(addr)).unwrap());
        let mut dial = Dial::new(&node.shared, Some(&id));
        dial.add(targets.to_vec());
        dial.add(targets.to_vec());
        assert_eq!((dial.waiting.len(), dial.known.len()), (1, 1));
        assert_eq!(dial.other_names.tasks.len(), 4);
        drop((dial, slots));
    }

    /// An address that a dial has left out because it has failed lately can be dialed with it when it is
    /// wanted, also if it is known only by name.
    #[tokio::test]
    async fn a_name_is_looked_up_again_for_who_brings_it_again() {
        let (node, peer) = (node().await, node().await);
        let (id, at) = (peer.local_peer_id(), peer.listen_addr());
        let mut backoff = node.shared.dial_backoff.lock();
        backoff.failed(id, at, std::time::Instant::now());
        drop(backoff);
        let mut dial = Dial::new(&node.shared, Some(id));
        let (_, mut no_more) = mpsc::unbounded_channel();
        dial.add(vec![named("127.0.0.1", at.port())]);
        assert!(dial.first(&mut no_more).await.is_none());
        node.wanted(id);
        dial.add(vec![named("127.0.0.1", at.port())]);
        assert_eq!(dial.first(&mut no_more).await.unwrap().addr, at);
    }

    /// Where the configuration says that a peer is has its turn first, and does not wait until
    /// connections with other addresses have finished their handshake, as those do.
    #[tokio::test]
    async fn configured_addresses_go_first() {
        let listeners = [(); 3].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let at = listeners.each_ref().map(|l| l.local_addr().unwrap());
        let [hangs, early, waits] = at.map(Target::At);
        let peer = node().await;
        let (id, own) = (peer.local_peer_id(), peer.listen_addr());
        let node = node_with(vec![(id.clone(), vec![encode_tcp_multiaddr(own)])]).await;
        let mut dial = Dial::new(&node.shared, Some(id));
        let (_, mut no_more) = mpsc::unbounded_channel();
        let mut some_time = async |dial: &mut Dial| {
            timeout(Duration::from_millis(50), dial.first(&mut no_more)).await
        };
        dial.add(vec![hangs]);
        assert!(some_time(&mut dial).await.is_err());
        assert_eq!((dial.waiting.len(), dial.attempts.len()), (0, 1));
        let connected = Instant::now() + Duration::from_secs(3600);
        dial.upgrading
            .insert("8.8.8.8:1".parse().unwrap(), connected);
        dial.add(vec![early]);
        assert!(some_time(&mut dial).await.is_err());
        assert_eq!(dial.waiting.len(), 1);
        dial.add(vec![waits, Target::At(own)]);
        let (_, mut no_more) = mpsc::unbounded_channel();
        let won = timeout(Duration::from_secs(20), dial.first(&mut no_more)).await;
        assert_eq!(won.unwrap().unwrap().addr, own);
        // The others wait, and the first one still hangs.
        assert_eq!((dial.waiting.len(), dial.attempts.len()), (2, 1));

        let public = [1, 2, 3].map(|port| SocketAddr::from(([8, 8, 8, 8], port)));
        let ranked = rank(&public, &public[1..2]);
        assert_eq!(ranked[0], (public[1], Duration::ZERO));
        assert_eq!(
            ranked[1..],
            [public[0], public[2]].map(|a| (a, PUBLIC_DELAY))
        );
    }

    /// What others say about a configured peer does not put its addresses off: neither one that they
    /// have named before its name was looked up, nor the second of two, behind an IPv4 address of theirs.
    #[tokio::test]
    async fn a_configured_address_has_its_turn_as_if_it_were_alone() {
        let id = some_id();
        let own = raw("/dns4/example.org/tcp/9");
        let node = node_with(vec![(id.clone(), vec![own.clone()])]).await;
        let at = [1, 2, 9].map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
        let mut dial = Dial::new(&node.shared, Some(&id));
        dial.add(at.map(Target::At).to_vec());
        let turns = [Duration::ZERO, PRIVATE_DELAY, PRIVATE_DELAY];
        assert_eq!(dial.waiting, Vec::from_iter(at.into_iter().zip(turns)));
        let Some(Target::Named(name)) = Target::of(&id, &own) else {
            panic!();
        };
        dial.looked_up(Ok((name, vec![at[2]])), true);
        let turns = [Duration::ZERO, Duration::ZERO, PRIVATE_DELAY];
        let order = [at[2], at[0], at[1]];
        assert_eq!(dial.waiting, Vec::from_iter(order.into_iter().zip(turns)));

        let ours = ["[2001:db8::1]:1", "[2001:db8::2]:2"].map(|addr| addr.parse().unwrap());
        let theirs = ["[2001:db8::3]:1", "203.0.113.7:9"].map(|addr| addr.parse().unwrap());
        let ranked = rank(&[theirs, ours].concat(), &ours);
        let turns = [0, 1, 2, 2].map(|steps| PUBLIC_DELAY * steps);
        let order = [ours[0], ours[1], theirs[1], theirs[0]];
        assert_eq!(ranked, Vec::from_iter(order.into_iter().zip(turns)));
        // Among themselves they have the usual order.
        let ours = [ours[0], ours[1], theirs[1]];
        assert_eq!(rank(&ours, &ours), rank(&ours, &[]));
    }

    /// Neither do any numbers of addresses that others name for it.
    #[test]
    fn configured_addresses_do_not_wait_for_those_of_others() {
        let some = |v6: u16, v4: u16, from: u16| {
            let v6 = (from..from + v6).map(|n| ([0x2001, 0xdb8, 0, 0, 0, 0, 0, n], n).into());
            let v4 = (from..from + v4).map(|n| ([203, 0, 113, n as u8], n).into());
            v6.chain(v4).collect::<Vec<SocketAddr>>()
        };
        for sizes in 0..6 * 6 * 6 * 6 {
            let [v6, v4, others_v6, others_v4] = [1, 6, 36, 216].map(|n| sizes / n % 6);
            let ours = some(v6, v4, 11);
            let mut ranked = rank(
                &[some(others_v6, others_v4, 1), ours.clone()].concat(),
                &ours,
            );
            assert_eq!(ranked.len(), usize::from(v6 + v4 + others_v6 + others_v4));
            ranked.retain(|(addr, _)| ours.contains(addr));
            assert_eq!(ranked, rank(&ours, &[]), "{others_v6} and {others_v4} more");
        }
    }

    /// Only for addresses that we can dial.
    #[tokio::test]
    async fn no_dials_are_reserved_for_a_peer_without_addresses() {
        let id = some_id();
        let of_another = raw(&format!("/ip4/192.0.2.1/tcp/7/p2p/{}", some_id()));
        let node = node_with(vec![(id.clone(), vec![of_another])]).await;
        let dial = Dial::new(&node.shared, Some(&id));
        assert_eq!(dial.other_slots.available_permits(), DIALS_PER_PEER);
    }

    /// Who comes while a dial is ending and leaves again does not keep it going.
    #[test]
    fn a_dial_does_not_go_on_for_who_has_left() {
        let (over, is_over) = std::sync::mpsc::channel();
        // A dial that goes round and round would never let go of its thread.
        std::thread::spawn(move || {
            let mut runtime = tokio::runtime::Builder::new_current_thread();
            runtime.enable_all().build().unwrap().block_on(async {
                let (node, id) = (node().await, some_id());
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let hangs = vec![Target::At(listener.local_addr().unwrap())];
                let first = dial_together(&node.shared, &id, hangs.clone());
                let _hanging = listener.accept().await.unwrap();
                drop((first, dial_together(&node.shared, &id, hangs)));
                until("the dial is over", || node.shared.dials.lock().is_empty()).await;
            });
            over.send(()).unwrap();
        });
        let is_over = is_over.recv_timeout(Duration::from_secs(20));
        is_over.expect("the dial is over");
    }

    /// Whoever hears late that their time is over, and that there is a connection, gets the connection.
    #[tokio::test]
    async fn a_connection_goes_before_the_deadline() {
        let (node, peer) = (node().await, node().await);
        let (id, at) = (peer.local_peer_id(), peer.listen_addr());
        let deadline = Instant::now() + Duration::from_secs(20);
        let addrs = [encode_tcp_multiaddr(at)];
        let connect = node.connect(id, &addrs, deadline);
        tokio::pin!(connect);
        tokio::select! {
            biased;
            _ = &mut connect => panic!("the dial has not begun"),
            () = std::future::ready(()) => {}
        }
        until("the dial is over", || node.shared.dials.lock().is_empty()).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(21)).await;
        assert_eq!(connect.await.unwrap().remote_addr, at);
    }

    /// Whoever has connected to us while we dialed them needs no names any more.
    #[tokio::test]
    async fn names_do_not_keep_a_dial_going_to_who_is_here() {
        let (node, peer) = (node().await, node().await);
        let id = peer.local_peer_id();
        let _slots = node.shared.name_slots.acquire_many(NAMES as u32).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fails = Target::At(listener.local_addr().unwrap());
        let dial = dial_together(&node.shared, id, vec![fails, named("localhost", 9)]);
        let (tcp, _) = listener.accept().await.unwrap();
        let us = Some(node.local_peer_id());
        peer.dial(node.listen_addr(), us).await.unwrap();
        until("the peer is here", || node.is_connected(id)).await;
        drop(tcp);
        assert!(outcome(dial).await.unwrap().is_inbound());
    }

    /// Names come from strangers, whoever wants to reach the peer, unless they stand in the
    /// configuration for just this peer. However slow they are, they take no more threads than there
    /// are slots, also when nobody waits for the answers any more, and none twice for one peer.
    #[test]
    fn names_of_strangers_do_not_take_every_thread() {
        let (runtime, answers) = slow_system();
        runtime.block_on(async {
            let (own, other) = (raw("/dns4/localhost/tcp/9"), raw("/dns4/localhost/tcp/8"));
            let configured = some_id();
            let node = node_with(vec![(configured.clone(), vec![own.clone()])]).await;
            tokio::time::pause();
            let slots = &node.shared.name_slots;
            let own_slot = &node.shared.configured[&configured][0].1;
            // Two want the same peer. Their time is over when there are so many slots left, and
            // every name has had time to take one.
            let dial = async |id: &ModernPeerId, name: &[Vec<u8>], left: usize| {
                let late = Instant::now() + Duration::from_secs(1);
                node.shared.heard_of(id, name);
                let looks_names_up = || {
                    let dials = node.shared.dials.lock();
                    let Some(dial) = dials.get(id) else {
                        return false;
                    };
                    dial.outcome.receiver_count() == 2 && slots.available_permits() == left
                };
                let time_is_over = async {
                    until("two wait for the names", looks_names_up).await;
                    for _ in 0..20 {
                        tokio::task::yield_now().await;
                    }
                    tokio::time::advance(Duration::from_secs(2)).await;
                };
                let both = tokio::join!(
                    node.connect(id, name, late),
                    node.connect(id, &[], late),
                    time_is_over
                );
                for dialed in [both.0, both.1] {
                    let err = dialed.unwrap_err();
                    assert!(matches!(*err, ModernError::Timeout), "{err}");
                }
                let is_over = || !node.shared.dials.lock().contains_key(id);
                until("the dial is over", is_over).await;
                assert_eq!(slots.available_permits(), left);
            };
            dial(&configured, &[], NAMES).await;
            assert_eq!(own_slot.available_permits(), 0);
            // Its own name has to wait for the first lookup of it.
            dial(&configured, &[], NAMES).await;
            for left in (1..NAMES).rev() {
                dial(&some_id(), std::slice::from_ref(&own), left).await;
            }
            dial(&configured, std::slice::from_ref(&other), 0).await;
            dial(&some_id(), std::slice::from_ref(&own), 0).await;
            dial(&configured, &[own.clone(), other], 0).await;

            tokio::time::resume();
            drop(answers);
            let all = async {
                drop(slots.acquire_many(NAMES as u32).await.unwrap());
                drop(own_slot.acquire().await.unwrap());
            };
            let all = timeout(Duration::from_secs(20), all).await;
            all.expect("they are free again");
        });
    }

    /// However many names a stranger has for a peer, they leave places for those of others, and each
    /// has its turn. What the configuration has for the peer does not wait for them.
    #[test]
    fn a_dial_has_few_names_looked_up_at_a_time() {
        let (runtime, answers) = slow_system();
        runtime.block_on(async {
            let peer = node().await;
            let (id, port) = (peer.local_peer_id(), peer.listen_addr().port());
            let own = raw("/dns4/localhost/tcp/899");
            let node = node_with(vec![(id.clone(), vec![own.clone()])]).await;
            let own_slot = &node.shared.configured[id][0].1;
            // Hardly anybody listens at the other ports.
            let mut targets: Vec<Target> = (900..909).map(|n| named("localhost", n)).collect();
            targets.extend([named("localhost", port), Target::of(id, &own).unwrap()]);
            let dial = dial_together(&node.shared, id, targets);
            until("its own is looked up", || own_slot.available_permits() == 0).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            let slots = &node.shared.name_slots;
            assert_eq!(slots.available_permits(), NAMES - NAMES_PER_DIAL);
            drop(answers);
            assert_eq!(outcome(dial).await.unwrap().remote_addr.port(), port);
        });
    }

    /// Without a slot no name is looked up, whatever the reason.
    #[tokio::test]
    async fn a_name_without_a_slot_is_not_looked_up() {
        let slots = Arc::new(Semaphore::new(1));
        let found = async || {
            let Target::Named(name) = named("127.0.0.1", 9) else {
                panic!();
            };
            look_up(name, Arc::clone(&slots)).await.1
        };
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
            let mut got = rank(&addrs, &[]);
            got.sort_by_key(|&(_, delay)| delay);
            let got: Vec<String> = got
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
