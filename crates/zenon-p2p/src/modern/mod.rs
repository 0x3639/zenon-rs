//! Hand-rolled wire-exact libp2p transport stack (`D2 = P2P-A`, `#![forbid(unsafe_code)]`).
//!
//! ## Cutover Schedule (`ARCHITECTURE_UPGRADE_PLAN.md` §2 & Phase 8)
//! - **Phase 6–7:** Built, hardened (bounded Yamux queues, canonical PeerId derivation, progressive
//!   `/znn/eth/1` allocation, `max_peers`/per-network connection limits/bounded Kademlia caps),
//!   and verified in-process against `rust-libp2p`.
//! - **Phase 8:** `SwitcherServer` cut over to P2P-A as the sole post-`Libp2pSpork` backend
//!   ([`backend::ModernBackend`], the Zenon-level `p2p/libp2p/server.go` port running on
//!   [`ModernServer`]); `libp2p` + `libp2p-stream` were evicted from the workspace after live
//!   3-way interop (`P2P-A <-> rust-libp2p <-> go-zenon`, secp256k1 and Ed25519 identities).
//!
//! Submodules:
//! - `chacha20poly1305`: RFC 8439 ChaCha20-Poly1305 AEAD (verified against RFC 8439 + vendored 325-case Wycheproof suite)
//! - `multistream`: Multistream-select 1.0 (`/multistream/1.0.0`, `na` fallback)
//! - `noise`: `Noise_XX_25519_ChaChaPoly_SHA256` (Secp256k1 & Ed25519 canonical PeerIds)
//! - `yamux`: Yamux v0 multiplexer (`256 KiB` initial window + lossless `WindowUpdate` flow control + `256` streams of our own + bounded queues)
//! - `protocols`: `/ipfs/id/1.0.0`, `/ipfs/id/push/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0`,
//!   `/znn/eth/1`
//! - `conn_limiter`, `stream_limiter`: how many connections and streams remotes may have
//! - `limits`: how those limits grow with the memory of the machine
//! - `protocol_book`: which protocols each peer is known to speak
//! - `addr_book`: which addresses each peer is known to have
//! - `observed`: which addresses we have, as others see it
//! - `multiaddr`: binary/text multiaddrs and base58btc PeerId text form
//! - `backend`: Zenon-level server (`p2p/libp2p/{server,peer,stream_rw,peerdb,bootstrap,identity}.go`)
//! - [`ModernServer`] & [`ModernPeerSession`]: TCP listener/dialer, identify-on-connect,
//!   Kademlia lookups and the inbound substream router.

#![forbid(unsafe_code)]

mod addr_book;
pub mod backend;
mod black_hole;
pub mod chacha20poly1305;
mod cid;
mod conn_limiter;
mod dial_backoff;
mod dialer;
mod limits;
pub mod multiaddr;
pub mod multistream;
mod net_limits;
pub mod noise;
mod observed;
pub mod protocol_book;
pub mod protocols;
mod stream_limiter;
mod tcp;
pub mod yamux;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Notify, Semaphore};
use zenon_common::cancel::CancellationToken;
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, Mutex, RwLock};

use self::addr_book::AddrBook;
use self::black_hole::BlackHole;
use self::conn_limiter::{ConnLimiter, ConnPermit};
use self::dial_backoff::DialBackoff;
use self::dialer::{Dialed, SharedDial, Target, Upgraded};
use self::multiaddr::Multiaddr;
use self::multistream::{dialer_select, listener_select, LazyStream, MultistreamError};
use self::net_limits::PushLimiter;
use self::noise::{
    handshake_responder, ModernIdentity, ModernPeerId, ModernPublicKey, NoiseError,
    NOISE_PROTOCOL_ID,
};
use self::observed::{external_addrs, is_unspecified, observed_addr, Observation};
use self::protocol_book::{KnownProtocols, ProtocolBook};
use self::protocols::{
    decode_tcp_multiaddr, encode_tcp_multiaddr, kad_distance, random_kad_key, read_identify,
    request_find_node, request_identify, request_ping, serve_identify, serve_kad, serve_ping,
    IdentifyInfo, KadPeer, KadRoutingTable, ModernEthStream, ProtocolError, ETH_PROTOCOL_ID,
    IDENTIFY_PROTOCOL_ID, IDENTIFY_PUSH_PROTOCOL_ID, KAD_CONN_CONNECTED, KAD_CONN_NOT_CONNECTED,
    KAD_K_VALUE, KAD_PROTOCOL_ID, PING_PROTOCOL_ID, TIE_BREAK_PROTOCOL_ID,
    ZENON_P2P_A_AGENT_VERSION,
};
use self::stream_limiter::{StreamLimiter, StreamPermit};
use self::yamux::{YamuxError, YamuxRole, YamuxSession, YamuxStream, YAMUX_PROTOCOL_ID};

use crate::discover::node::normalize_ip;

/// Default transport handshake timeout (Multistream + Noise XX + Yamux), go-libp2p's for both
/// directions (`swarm.defaultDialTimeout`, `upgrader.defaultAcceptTimeout`).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Bound on one Identify exchange, asked for or pushed (go-libp2p `identify.DefaultTimeout`).
const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// Bound on one Kademlia `FIND_NODE` request on an open connection (`dhtReadMessageTimeout`).
const KAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// After how long without an answer a DHT server is asked whether it is still one. go-libp2p-kad-dht
/// takes the time in which its refreshes should ask everybody once:
/// `log(1/16) / log(1 - 10/16)` times 10 minutes.
const KAD_SILENCE: Duration = Duration::from_secs(28 * 60 + 16);

/// With no more DHT servers than that in the routing table, connected ones that it does not have get
/// another chance, and a new one is asked for others soon (go-libp2p-kad-dht
/// `minRTRefreshThreshold`).
const KAD_FEW_PEERS: usize = 10;

/// How many peers may be asked at once whether they are DHT servers (go-libp2p-kad-dht
/// `LookupCheckConcurrency`).
const KAD_CHECKS: usize = 256;

/// How many peers a Kademlia lookup asks at once (`alpha`, go-libp2p-kad-dht `DefaultConcurrency`).
pub const KAD_ALPHA: usize = 10;

/// A Kademlia lookup is over when so many peers that are the closest to the key have answered (`beta`,
/// go-libp2p-kad-dht `DefaultResiliency`).
const KAD_BETA: usize = 3;

/// How long a Kademlia lookup may last, whoever it is waiting for (go-libp2p-kad-dht
/// `RefreshQueryTimeout`).
const KAD_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Sessions one peer may have at once, with the connections that are to become one (go-libp2p's
/// `PeerBaseLimit.Conns`). One more is refused, so that a new connection never costs the peer a
/// stream it is using.
pub const MAX_SESSIONS_PER_PEER: usize = 8;

/// Why a stream is reset, as go-libp2p tells the remote (`network.StreamErrorCode`).
const STREAM_NEGOTIATION_FAILED: u32 = 0x1001;
const STREAM_LIMIT_EXCEEDED: u32 = 0x1002;
const STREAM_RATE_LIMITED: u32 = 0x1003;

/// Maximum advertised listen addresses accepted from one Identify payload.
const MAX_IDENTIFY_LISTEN_ADDRS: usize = 16;

/// Error returned by [`ModernServer`] and [`ModernPeerSession`].
#[derive(Debug)]
pub enum ModernError {
    Io(io::Error),
    Multistream(MultistreamError),
    Noise(NoiseError),
    Yamux(YamuxError),
    Protocol(ProtocolError),
    Timeout,
    /// The local `max_peers` cap refused a new peer session.
    MaxPeers,
    /// None of the peer's addresses can be dialed.
    NoAddress,
    /// The address has failed lately, and it is too early to dial it again.
    DialBackoff,
    /// Too many names were being looked up already, so that a name of the peer had no turn.
    NotLookedUp,
    /// There is no connection with the peer.
    NotConnected,
    /// Too many connections, or too many new ones, with the peer, its address or its network.
    TooManyConnections,
    /// The remote seems to have dialed us at the same moment, from the port we dialed: TCP then
    /// makes one connection of the two, on which both sides start the handshake.
    SimultaneousOpen,
    /// The server was stopped.
    Stopped,
}

impl fmt::Display for ModernError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "modern p2p io error: {e}"),
            Self::Multistream(e) => write!(f, "modern p2p multistream error: {e}"),
            Self::Noise(e) => write!(f, "modern p2p noise error: {e}"),
            Self::Yamux(e) => write!(f, "modern p2p yamux error: {e}"),
            Self::Protocol(e) => write!(f, "modern p2p protocol error: {e}"),
            Self::Timeout => f.write_str("modern p2p handshake timeout"),
            Self::MaxPeers => f.write_str("modern p2p max peers reached"),
            Self::NoAddress => f.write_str("modern p2p no dialable address"),
            Self::DialBackoff => f.write_str("modern p2p dial backoff"),
            Self::NotLookedUp => f.write_str("modern p2p name not looked up in time"),
            Self::NotConnected => f.write_str("modern p2p not connected"),
            Self::TooManyConnections => {
                f.write_str("modern p2p too many connections with this peer or address")
            }
            Self::SimultaneousOpen => f.write_str("modern p2p handshake collided or broke off"),
            Self::Stopped => f.write_str("modern p2p server stopped"),
        }
    }
}

impl std::error::Error for ModernError {}

impl From<io::Error> for ModernError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<MultistreamError> for ModernError {
    fn from(err: MultistreamError) -> Self {
        Self::Multistream(err)
    }
}

impl From<NoiseError> for ModernError {
    fn from(err: NoiseError) -> Self {
        Self::Noise(err)
    }
}

impl From<YamuxError> for ModernError {
    fn from(err: YamuxError) -> Self {
        Self::Yamux(err)
    }
}

impl From<ProtocolError> for ModernError {
    fn from(err: ProtocolError) -> Self {
        Self::Protocol(err)
    }
}

/// How long the remote may keep us busy with a stream it has opened. `/znn/eth/1` has no limit
/// here: once it is negotiated its owner times every frame.
#[derive(Clone, Copy, Debug)]
pub struct StreamLimits {
    /// Agreeing on a protocol (go-libp2p `basichost.DefaultNegotiationTimeout`).
    pub negotiation: Duration,
    /// Reading an Identify push (go-libp2p `identify.DefaultTimeout`).
    pub push: Duration,
    /// Each ping (go-libp2p `ping.pingTimeout`).
    pub ping: Duration,
    /// All pings on one stream (go-libp2p `ping.pingDuration`).
    pub ping_total: Duration,
    /// Answering a Kademlia request and getting the next (go-libp2p-kad-dht
    /// `dhtStreamIdleTimeout`).
    pub kad_idle: Duration,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            negotiation: Duration::from_secs(10),
            push: IDENTIFY_TIMEOUT,
            ping: Duration::from_secs(10),
            ping_total: Duration::from_secs(30),
            kad_idle: Duration::from_secs(60),
        }
    }
}

/// Configuration for [`ModernServer`].
#[derive(Clone, Debug)]
pub struct ModernConfig {
    pub agent_version: String,
    pub enable_kad: bool,
    /// Tells peers through Identify that the owner of this server resolves simultaneous dials by
    /// node id. Set it only if that is true: a peer with the rule relies on it.
    pub tie_break: bool,
    pub handshake_timeout: Duration,
    pub stream_limits: StreamLimits,
    /// The memory for libp2p, in MiB, that the limits on connections and streams are sized for.
    pub limit_memory_mib: usize,
    /// Maximum distinct authenticated peers with a live session (prevents resource exhaustion).
    pub max_peers: usize,
    /// The peers in the configuration of the node, each once, and where it says that they are. What
    /// anybody else says about them does not keep us from dialing them there.
    pub configured_peers: Vec<(ModernPeerId, Vec<Vec<u8>>)>,
}

impl Default for ModernConfig {
    fn default() -> Self {
        Self {
            agent_version: ZENON_P2P_A_AGENT_VERSION.to_owned(),
            enable_kad: true,
            tie_break: false,
            handshake_timeout: HANDSHAKE_TIMEOUT,
            stream_limits: StreamLimits::default(),
            limit_memory_mib: limits::memory_mib(),
            max_peers: 64,
            configured_peers: Vec::new(),
        }
    }
}

/// Connection lifecycle notifications emitted by [`ModernServer::bind_with_events`].
#[derive(Clone, Debug)]
pub enum ModernEvent {
    /// A new authenticated session was established (`first` = the peer had no live session).
    Connected {
        peer_id: ModernPeerId,
        remote_addr: SocketAddr,
        local_addr: SocketAddr,
        inbound: bool,
        first: bool,
    },
    /// The peer's last live session ended.
    Disconnected { peer_id: ModernPeerId },
}

/// An incoming `/znn/eth/1` stream accepted by [`ModernServer`].
pub struct IncomingEthStream {
    /// The connection the stream runs on.
    pub session: Arc<ModernPeerSession>,
    pub stream: ModernEthStream<YamuxStream>,
}

/// Active multiplexed P2P-A connection to a single authenticated peer.
pub struct ModernPeerSession {
    remote_peer_id: ModernPeerId,
    remote_public_key: ModernPublicKey,
    remote_addr: SocketAddr,
    local_addr: SocketAddr,
    inbound: bool,
    yamux: Arc<YamuxSession>,
    /// Cancelled once the identify-on-connect exchange is over, whatever its outcome.
    identified: CancellationToken,
    /// Our address as the remote sees it. Locked after the peer table.
    observed: Mutex<Option<Multiaddr>>,
}

impl fmt::Debug for ModernPeerSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModernPeerSession")
            .field("remote_peer_id", &self.remote_peer_id)
            .field("remote_addr", &self.remote_addr)
            .field("inbound", &self.inbound)
            .finish_non_exhaustive()
    }
}

impl ModernPeerSession {
    fn new(
        (remote_peer_id, remote_public_key): (ModernPeerId, ModernPublicKey),
        remote_addr: SocketAddr,
        local_addr: SocketAddr,
        inbound: bool,
        yamux: Arc<YamuxSession>,
    ) -> Arc<Self> {
        Arc::new(Self {
            remote_peer_id,
            remote_public_key,
            remote_addr,
            local_addr,
            inbound,
            yamux,
            identified: CancellationToken::new(),
            observed: Mutex::with_rank(None, lock_rank::L6),
        })
    }

    /// Resolves once the identify-on-connect exchange is over (`IDService.IdentifyWait`).
    pub async fn identified(&self) {
        self.identified.cancelled().await;
    }

    /// Returns the authenticated remote peer's [`ModernPeerId`].
    #[inline]
    #[must_use]
    pub fn remote_peer_id(&self) -> &ModernPeerId {
        &self.remote_peer_id
    }

    /// Returns the authenticated remote peer's [`ModernPublicKey`].
    #[inline]
    #[must_use]
    pub fn remote_public_key(&self) -> &ModernPublicKey {
        &self.remote_public_key
    }

    /// Returns the remote TCP socket address.
    #[inline]
    #[must_use]
    pub fn remote_addr(&self) -> SocketAddr {
        self.remote_addr
    }

    /// Returns the local TCP socket address of this connection.
    #[inline]
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns `true` when the remote dialed us.
    #[inline]
    #[must_use]
    pub fn is_inbound(&self) -> bool {
        self.inbound
    }

    /// Returns a reference to the underlying [`YamuxSession`].
    #[inline]
    #[must_use]
    pub fn yamux(&self) -> &Arc<YamuxSession> {
        &self.yamux
    }

    /// Returns `true` once the underlying Yamux session closed.
    #[inline]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.yamux.is_closed()
    }

    /// Opens a new Yamux substream and negotiates `protocol` via multistream-select 1.0. The stream
    /// is reset if that fails or the caller, who has to bound it, stops waiting.
    pub async fn open_protocol_stream(&self, protocol: &str) -> Result<YamuxStream, ModernError> {
        let mut stream = self.propose(protocol, STREAM_NEGOTIATION_FAILED).await?;
        stream.unfinished = None;
        Ok(stream)
    }

    /// Opens a stream for one request. Until the caller calls it finished, dropping it resets it:
    /// with `refused` as long as there is no agreement on `protocol`, and without a code then.
    async fn propose(&self, protocol: &str, refused: u32) -> Result<YamuxStream, ModernError> {
        let mut stream = self.yamux.open_stream().await?;
        stream.unfinished = Some(refused);
        let _ = dialer_select(&mut stream, &[protocol]).await?;
        stream.unfinished = Some(0);
        Ok(stream)
    }

    /// Requests `/ipfs/id/1.0.0` Identify metadata from the remote peer.
    pub async fn identify(&self) -> Result<IdentifyInfo, ModernError> {
        // go-libp2p has no error code for this one.
        let mut stream = self.propose(IDENTIFY_PROTOCOL_ID, 0).await?;
        let info = request_identify(&mut stream).await?;
        stream.unfinished = None;
        Ok(info)
    }

    /// Runs a 32-byte `/ipfs/ping/1.0.0` round-trip and returns measured RTT.
    pub async fn ping(&self) -> Result<Duration, ModernError> {
        let mut stream = self.open_protocol_stream(PING_PROTOCOL_ID).await?;
        Ok(request_ping(&mut stream).await?)
    }

    /// Sends a `/znn/kad/1.0.0` `FIND_NODE` query for `target_key`.
    pub async fn find_node(&self, target_key: &[u8]) -> Result<Vec<KadPeer>, ModernError> {
        let refused = STREAM_NEGOTIATION_FAILED;
        let mut stream = self.propose(KAD_PROTOCOL_ID, refused).await?;
        let found = request_find_node(&mut stream, target_key).await?;
        stream.unfinished = None;
        Ok(found)
    }

    /// Opens a `/znn/eth/1` Zenon message stream.
    pub async fn open_eth_stream(&self) -> Result<ModernEthStream<YamuxStream>, ModernError> {
        let stream = self.open_protocol_stream(ETH_PROTOCOL_ID).await?;
        Ok(ModernEthStream::new(stream))
    }

    /// Gracefully closes the Yamux session (`GoAway` + flush, then teardown).
    pub async fn close(&self) {
        self.yamux.close().await;
    }
}

/// Source of inbound TCP connections for the accept loop (a real [`TcpListener`] in production;
/// tests inject transient accept errors through it).
pub trait InboundListener: Send + 'static {
    /// Accepts the next inbound connection.
    fn accept_conn(
        &mut self,
    ) -> impl Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send + '_;
}

impl InboundListener for TcpListener {
    fn accept_conn(
        &mut self,
    ) -> impl Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send + '_ {
        TcpListener::accept(self)
    }
}

struct ServerShared {
    identity: ModernIdentity,
    local_peer_id: ModernPeerId,
    listen_addr: SocketAddr,
    config: ModernConfig,
    kad_table: RwLock<KadRoutingTable>,
    /// What the checks of all peers that say they are DHT servers share.
    kad_checks: Arc<Semaphore>,
    /// Told of each new DHT server in the routing table while there are few.
    kad_newcomer: Notify,
    /// Sessions per authenticated peer (newest last, at most [`MAX_SESSIONS_PER_PEER`]). Each one
    /// stays until its own [`ServerShared::remove_session`], also while it is closing.
    peers: Mutex<HashMap<ModernPeerId, Vec<Arc<ModernPeerSession>>, RandomState>>,
    /// What connected peers speak. Locked after `peers`.
    protocols: Mutex<ProtocolBook>,
    /// Where peers can be reached. Locked after `peers`.
    addr_book: Mutex<AddrBook>,
    /// Bumped after every change to `protocols`.
    protocols_changed: watch::Sender<()>,
    conn_limiter: Arc<ConnLimiter>,
    stream_limiter: Arc<StreamLimiter>,
    /// [`ModernConfig::configured_peers`]. Each name has a slot of its own there.
    configured: HashMap<ModernPeerId, Vec<(Target, Arc<Semaphore>)>, RandomState>,
    /// What dials to all other addresses share.
    dial_slots: Semaphore,
    /// What all other names share while they are looked up.
    name_slots: Arc<Semaphore>,
    /// The dials to peers that somebody waits for.
    dials: Mutex<HashMap<ModernPeerId, SharedDial, RandomState>>,
    dial_backoff: Mutex<DialBackoff>,
    black_hole: BlackHole,
    push_limiter: PushLimiter,
    /// Local interface IPs learned from established connections (used when listening on an
    /// unspecified address so Identify advertises dialable addresses).
    interface_ips: RwLock<BTreeSet<IpAddr>>,
    /// Extra advertised addresses (NAT-mapped), set by the backend.
    extra_advertised: RwLock<Vec<Vec<u8>>>,
    eth_tx: mpsc::Sender<IncomingEthStream>,
    events_tx: Option<mpsc::UnboundedSender<ModernEvent>>,
    cancel: CancellationToken,
}

impl ServerShared {
    fn supported_protocols(&self) -> Vec<&'static str> {
        let mut protocols = vec![
            IDENTIFY_PROTOCOL_ID,
            IDENTIFY_PUSH_PROTOCOL_ID,
            PING_PROTOCOL_ID,
        ];
        if self.config.enable_kad {
            protocols.push(KAD_PROTOCOL_ID);
        }
        protocols.push(ETH_PROTOCOL_ID);
        if self.config.tie_break {
            protocols.push(TIE_BREAK_PROTOCOL_ID);
        }
        protocols
    }

    fn update_protocols(&self, peer_id: &ModernPeerId, change: impl FnOnce(&mut KnownProtocols)) {
        self.protocols.lock().update(peer_id, change);
        self.protocols_changed.send_replace(());
    }

    /// Takes in what the remote says about itself, on request or by a push
    /// (`idService.consumeMessage`).
    fn apply_identify(self: &Arc<Self>, session: &ModernPeerSession, mut info: IdentifyInfo) {
        // The advertised key must match the authenticated Noise identity.
        let Ok(pk) = info.decode_public_key() else {
            return;
        };
        if pk.to_peer_id() != session.remote_peer_id {
            return;
        }
        let speaks = |id: &str| info.protocols.iter().any(|p| p == id);
        let known = KnownProtocols {
            eth: speaks(ETH_PROTOCOL_ID),
            tie_break: speaks(TIE_BREAK_PROTOCOL_ID),
            kad: speaks(KAD_PROTOCOL_ID),
        };
        self.update_protocols(&session.remote_peer_id, |entry| *entry = known);

        let from = session.remote_addr.ip();
        info.listen_addrs
            .retain(|raw| addr_book::is_useful(raw, from));
        info.listen_addrs.truncate(MAX_IDENTIFY_LISTEN_ADDRS);
        {
            // Under the lock, so that a peer that leaves now is not taken for connected.
            let peers = self.peers.lock();
            let connected = peers.contains_key(&session.remote_peer_id);
            self.addr_book.lock().identified(
                &session.remote_peer_id,
                &info.listen_addrs,
                connected,
                Instant::now(),
            );
        }
        // Of our own connections only those from where we listen say anything about it.
        if self.listens_at(session.local_addr) {
            if let Some(addr) = observed_addr(&info.observed_addr, session.local_addr) {
                *session.observed.lock() = Some(addr);
            }
        }
        // `handlePeerChangeEvent`
        if known.kad {
            self.check_new_kad_peer(&session.remote_peer_id);
        } else {
            self.kad_table.write().remove(&session.remote_peer_id);
        }
    }

    fn emit(&self, event: ModernEvent) {
        if let Some(tx) = &self.events_tx {
            let _ = tx.send(event);
        }
    }

    /// Asks a connected peer that says it is a DHT server for itself, if the routing table has use for
    /// it. It gets in when it answers (`peerFound`).
    fn check_new_kad_peer(self: &Arc<Self>, peer_id: &ModernPeerId) {
        let now = Instant::now();
        let is_server = self.config.enable_kad && self.protocols.lock().get(peer_id, now).kad;
        if !is_server || !self.kad_table.read().has_use_for(peer_id, now) {
            return;
        }
        // go-libp2p-kad-dht too passes over the peer when there is no place for the check.
        let Ok(permit) = Arc::clone(&self.kad_checks).try_acquire_owned() else {
            return;
        };
        // Who has left by now is not dialed: where it says it is may be anywhere.
        let Some(session) = self.session(peer_id) else {
            return;
        };
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            let _permit = permit;
            let peer_id = session.remote_peer_id();
            let answer = session.find_node(peer_id.as_bytes());
            let answer = tokio::time::timeout(KAD_REQUEST_TIMEOUT, answer).await;
            if matches!(answer, Ok(Ok(found)) if shared.is_kad_answer(&found)) {
                shared.kad_peer_answered(peer_id);
            }
        });
    }

    /// Whether `found`, which a peer has answered when asked for itself, is what a DHT server answers.
    /// One that knows nobody, not even itself, will only do as long as we know few (`lookupCheck`).
    fn is_kad_answer(&self, found: &[KadPeer]) -> bool {
        !found.is_empty() || self.kad_table.read().met() < KAD_K_VALUE
    }

    /// Takes in a peer that has answered as a DHT server does (`validPeerFound`).
    fn kad_peer_answered(&self, peer_id: &ModernPeerId) {
        let mut table = self.kad_table.write();
        let new = table.answered(peer_id, Instant::now());
        if new && table.met() <= KAD_FEW_PEERS {
            self.kad_newcomer.notify_one();
        }
    }

    /// The session with `peer_id` on which most is going on.
    fn session(&self, peer_id: &ModernPeerId) -> Option<Arc<ModernPeerSession>> {
        let sessions = self.sessions(peer_id).into_iter();
        sessions.max_by_key(|s| s.yamux.active_streams())
    }

    /// Whether our listener, if it takes connections at any address, takes those to `ip`.
    fn listens_for_family_of(&self, ip: IpAddr) -> bool {
        ip.is_ipv4() == self.listen_addr.is_ipv4()
    }

    /// Whether our listener takes connections at `addr`, which is one of our addresses.
    fn listens_at(&self, addr: SocketAddr) -> bool {
        let own = self.listen_addr;
        let at_ip = if own.ip().is_unspecified() {
            self.listens_for_family_of(addr.ip())
        } else {
            addr.ip() == own.ip()
        };
        at_ip && addr.port() == own.port()
    }

    /// The addresses worth dialing, once each (`Swarm.filterKnownUndialables`): no unspecified
    /// ones, no IPv6 link-local ones, which lack their zone, and none we listen on ourselves. An
    /// IPv4-mapped one is left out too: Go dials it as `tcp6` and finds no suitable address.
    fn dialable_addrs(&self, addrs: &[SocketAddr]) -> Vec<SocketAddr> {
        let own = self.listen_addr;
        let ours = |a: &SocketAddr| {
            let ip = a.ip();
            let any = own.ip().is_unspecified()
                && self.listens_for_family_of(ip)
                && (ip.is_loopback() || self.interface_ips.read().contains(&ip));
            a.port() == own.port() && (any || ip == own.ip())
        };
        let link_local =
            |a: &SocketAddr| matches!(a.ip(), IpAddr::V6(v6) if v6.is_unicast_link_local());
        let mut out: Vec<SocketAddr> = Vec::with_capacity(addrs.len());
        for a in addrs {
            let mapped = a.ip() != normalize_ip(a.ip());
            if !a.ip().is_unspecified() && !mapped && !link_local(a) && !ours(a) && !out.contains(a)
            {
                out.push(*a);
            }
        }
        out
    }

    /// Our addresses as the remotes of our connections see them.
    fn external_addrs(&self) -> Vec<Multiaddr> {
        let peers = self.peers.lock();
        external_addrs(peers.values().flatten().filter_map(|session| {
            Some(Observation {
                local: session.local_addr,
                remote: session.remote_addr.ip(),
                observed: session.observed.lock().clone()?,
            })
        }))
    }

    /// Addresses advertised in Identify `listenAddrs` (and returned by
    /// [`ModernServer::advertised_addrs`]).
    fn advertised_addrs(&self) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = Vec::new();
        let port = self.listen_addr.port();
        if self.listen_addr.ip().is_unspecified() {
            for ip in self.interface_ips.read().iter() {
                if self.listens_for_family_of(*ip) {
                    out.push(encode_tcp_multiaddr(SocketAddr::new(*ip, port)));
                }
            }
        } else {
            out.push(encode_tcp_multiaddr(self.listen_addr));
        }
        // A router has an IPv4 address, which is of no use if we listen for IPv6 only.
        let mut extra = self.extra_advertised.read().clone();
        extra.retain(|raw| {
            let addr = decode_tcp_multiaddr(raw);
            addr.is_none_or(|addr| self.listens_for_family_of(addr.ip()))
        });
        let external = self.external_addrs().into_iter();
        extra.extend(external.filter(|a| !is_unspecified(a)).map(|a| a.to_vec()));
        for addr in extra {
            if !out.contains(&addr) {
                out.push(addr);
            }
        }
        if out.is_empty() {
            out.push(encode_tcp_multiaddr(self.listen_addr));
        }
        out
    }

    fn local_identify_info(&self, observed_addr: SocketAddr) -> IdentifyInfo {
        IdentifyInfo {
            // go-zenon-v1 leaves go-libp2p's `ProtocolVersion` option unset.
            protocol_version: String::new(),
            agent_version: self.config.agent_version.clone(),
            public_key_pb: self.identity.public_key().encode_protobuf(),
            listen_addrs: self.advertised_addrs(),
            observed_addr: encode_tcp_multiaddr(observed_addr),
            protocols: self
                .supported_protocols()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }

    fn distinct_peer_count(&self) -> usize {
        self.peers.lock().len()
    }

    /// Those of `addrs` that are worth dialing, which are remembered for the peer. There are none when
    /// the peer would find no place.
    fn addrs_to_dial(
        &self,
        addrs: &[SocketAddr],
        peer_id: Option<&ModernPeerId>,
    ) -> Result<Vec<SocketAddr>, ModernError> {
        if self.cancel.is_cancelled() {
            return Err(ModernError::Stopped);
        }
        if let Some(peer_id) = peer_id {
            let peers = self.peers.lock();
            if !peers.contains_key(peer_id) && peers.len() >= self.config.max_peers {
                return Err(ModernError::MaxPeers);
            }
        }
        let addrs = self.black_hole.filter(addrs);
        let addrs = self.dialable_addrs(&addrs);
        if let Some(peer_id) = peer_id {
            let raw: Vec<Vec<u8>> = addrs.iter().copied().map(encode_tcp_multiaddr).collect();
            self.heard_of(peer_id, &raw);
        }
        Ok(addrs)
    }

    /// Admits a connection that we have dialed under `max_peers`, closing it cleanly if that refuses
    /// it, and spawns the inbound substream router plus the identify-on-connect exchange.
    async fn adopt_dialed(
        self: &Arc<Self>,
        won: Upgraded,
    ) -> Result<Arc<ModernPeerSession>, ModernError> {
        let (nr, nw) = won.stream.into_split();
        let yamux = Arc::new(YamuxSession::new(nr, nw, YamuxRole::Client));
        let session = ModernPeerSession::new(won.remote, won.addr, won.local_addr, false, yamux);
        self.admit_session(&session).await?;
        spawn_session_tasks(self, &session, won.permit);
        Ok(session)
    }

    /// Admits `session` into the peer table, enforcing `max_peers` on distinct peers, and emits
    /// `Connected` while `peers` is held, so that event order strictly matches table-transition
    /// order. A refused session is closed.
    async fn admit_session(&self, session: &Arc<ModernPeerSession>) -> Result<(), ModernError> {
        let admitted = {
            let mut peers = self.peers.lock();
            let known = peers.contains_key(&session.remote_peer_id);
            if self.cancel.is_cancelled() {
                Err(ModernError::Stopped)
            } else if !known && peers.len() >= self.config.max_peers {
                Err(ModernError::MaxPeers)
            } else {
                let list = peers.entry(session.remote_peer_id.clone()).or_default();
                let first = list.is_empty();
                let now = Instant::now();
                self.protocols
                    .lock()
                    .connected(&session.remote_peer_id, now);
                list.push(Arc::clone(session));
                self.emit(ModernEvent::Connected {
                    peer_id: session.remote_peer_id.clone(),
                    remote_addr: session.remote_addr,
                    local_addr: session.local_addr,
                    inbound: session.inbound,
                    first,
                });
                Ok(())
            }
        };
        if admitted.is_err() {
            session.close().await;
            return admitted;
        }
        self.dial_backoff.lock().clear(&session.remote_peer_id);
        if !session.local_addr.ip().is_unspecified() {
            self.interface_ips.write().insert(session.local_addr.ip());
        }
        admitted
    }

    /// Removes `session`, which has ended, and no other one from the peer table (`Swarm.removeConn`),
    /// emitting `Disconnected` while `peers` is still held when it was the peer's last session so
    /// `Disconnected` can never overtake a concurrent `Connected` for the same peer.
    fn remove_session(&self, session: &Arc<ModernPeerSession>) {
        let mut peers = self.peers.lock();
        let last = match peers.get_mut(&session.remote_peer_id) {
            Some(list) => {
                list.retain(|s| !Arc::ptr_eq(s, session));
                list.is_empty()
            }
            None => false,
        };
        if last {
            peers.remove(&session.remote_peer_id);
            let now = Instant::now();
            self.protocols
                .lock()
                .disconnected(&session.remote_peer_id, now);
            self.addr_book
                .lock()
                .disconnected(&session.remote_peer_id, now);
            self.emit(ModernEvent::Disconnected {
                peer_id: session.remote_peer_id.clone(),
            });
        }
        drop(peers);
    }

    /// Remembers for a while where `peer_id` may be reached.
    fn heard_of(&self, peer_id: &ModernPeerId, addrs: &[Vec<u8>]) {
        let mut book = self.addr_book.lock();
        book.heard_of(peer_id, addrs, Instant::now());
    }

    /// The answer to a `FIND_NODE` of `asker`: the `limit` DHT servers we have met closest to `key`
    /// but the asker, and before them the peer whose id is `key`, whoever that is. Those we know no
    /// address of are left out then (go-libp2p-kad-dht `handleFindPeer`).
    fn find_node(&self, asker: &ModernPeerId, key: &[u8], limit: usize) -> Vec<KadPeer> {
        let closest = self.kad_table.read().closest_peers(key, limit + 1);
        let others = closest.into_iter();
        let others = others.filter(|id| id != asker && *id != self.local_peer_id);
        let mut found: Vec<ModernPeerId> = others.take(limit).collect();
        if let Ok(target) = ModernPeerId::from_bytes(key.to_vec()) {
            if found.first() != Some(&target) {
                found.insert(0, target);
            }
        }
        let mut found = self.known(found);
        if let Some(target) = found.first_mut() {
            if target.peer_id == self.local_peer_id {
                target.addrs = self.advertised_addrs();
            }
        }
        found.retain(|peer| !peer.addrs.is_empty());
        found
    }

    /// Where these peers are, as far as we know, and whether they are connected.
    fn known(&self, peer_ids: Vec<ModernPeerId>) -> Vec<KadPeer> {
        let peers = self.peers.lock();
        let book = self.addr_book.lock();
        let now = Instant::now();
        let known = peer_ids.into_iter().map(|peer_id| {
            let sessions = peers.get(&peer_id).map(Vec::as_slice).unwrap_or_default();
            KadPeer {
                addrs: book.addrs(&peer_id, now),
                connection: if sessions.iter().any(|s| !s.is_closed()) {
                    KAD_CONN_CONNECTED
                } else {
                    KAD_CONN_NOT_CONNECTED
                },
                peer_id,
            }
        });
        known.collect()
    }

    /// The open sessions with `peer_id`, newest last.
    fn sessions(&self, peer_id: &ModernPeerId) -> Vec<Arc<ModernPeerSession>> {
        let peers = self.peers.lock();
        let list = peers.get(peer_id).map(Vec::as_slice).unwrap_or_default();
        list.iter().filter(|s| !s.is_closed()).cloned().collect()
    }
}

/// Hand-rolled P2P-A TCP server supporting Noise XX (Secp256k1 & Ed25519), Yamux v0,
/// `/ipfs/id/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0`, and `/znn/eth/1`.
pub struct ModernServer {
    shared: Arc<ServerShared>,
    eth_rx: tokio::sync::Mutex<mpsc::Receiver<IncomingEthStream>>,
    /// Has the listener. `None` once it has ended.
    accept_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ModernServer {
    /// Binds a TCP listener at `listen_addr` and starts serving incoming P2P-A connections.
    pub async fn bind(
        listen_addr: SocketAddr,
        identity: ModernIdentity,
        config: ModernConfig,
    ) -> Result<Self, ModernError> {
        let listener = tcp::listen(listen_addr).await?;
        let actual_addr = listener.local_addr()?;
        Ok(Self::start(listener, actual_addr, identity, config, None))
    }

    /// Like [`ModernServer::bind`], additionally returning the [`ModernEvent`] stream (connection
    /// established / closed, identify results) consumed by the Zenon backend.
    pub async fn bind_with_events(
        listen_addr: SocketAddr,
        identity: ModernIdentity,
        config: ModernConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ModernEvent>), ModernError> {
        let listener = tcp::listen(listen_addr).await?;
        let actual_addr = listener.local_addr()?;
        let (tx, rx) = mpsc::unbounded_channel();
        Ok((
            Self::start(listener, actual_addr, identity, config, Some(tx)),
            rx,
        ))
    }

    /// Starts serving on an arbitrary [`InboundListener`] (tests inject accept errors).
    pub fn start<L: InboundListener>(
        listener: L,
        mut listen_addr: SocketAddr,
        identity: ModernIdentity,
        config: ModernConfig,
        events_tx: Option<mpsc::UnboundedSender<ModernEvent>>,
    ) -> Self {
        listen_addr.set_ip(normalize_ip(listen_addr.ip()));
        let local_peer_id = identity.peer_id();
        let (eth_tx, eth_rx) = mpsc::channel(256);
        let cancel = CancellationToken::new();
        let configured = config.configured_peers.iter().map(|(peer, addrs)| {
            let targets = addrs.iter().filter_map(|raw| Target::of(peer, raw));
            let targets = targets.map(|target| (target, Arc::new(Semaphore::new(1))));
            (peer.clone(), targets.collect())
        });

        let shared = Arc::new(ServerShared {
            configured: configured.collect(),
            identity,
            kad_table: RwLock::with_rank(
                KadRoutingTable::new(local_peer_id.clone()),
                lock_rank::L5,
            ),
            kad_checks: Arc::new(Semaphore::new(KAD_CHECKS)),
            kad_newcomer: Notify::new(),
            local_peer_id,
            listen_addr,
            conn_limiter: ConnLimiter::new(config.limit_memory_mib),
            stream_limiter: StreamLimiter::new(config.limit_memory_mib),
            config,
            peers: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
            protocols: Mutex::with_rank(ProtocolBook::default(), lock_rank::L6),
            addr_book: Mutex::with_rank(AddrBook::default(), lock_rank::L6),
            protocols_changed: watch::Sender::new(()),
            dial_slots: Semaphore::new(dialer::DIALS),
            name_slots: Arc::new(Semaphore::new(dialer::NAMES)),
            dials: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L6),
            dial_backoff: Mutex::with_rank(DialBackoff::default(), lock_rank::L6),
            black_hole: BlackHole::new(),
            push_limiter: PushLimiter::new(),
            interface_ips: RwLock::with_rank(BTreeSet::new(), lock_rank::L5),
            extra_advertised: RwLock::with_rank(Vec::new(), lock_rank::L5),
            eth_tx,
            events_tx,
            cancel,
        });

        let accept_shared = Arc::clone(&shared);
        let accept_task = tokio::spawn(async move {
            run_accept_loop(listener, accept_shared).await;
        });

        Self {
            shared,
            eth_rx: tokio::sync::Mutex::new(eth_rx),
            accept_task: tokio::sync::Mutex::new(Some(accept_task)),
        }
    }

    /// Returns the actual bound TCP socket address.
    #[inline]
    #[must_use]
    pub fn listen_addr(&self) -> SocketAddr {
        self.shared.listen_addr
    }

    /// Returns this server's canonical [`ModernPeerId`].
    #[inline]
    #[must_use]
    pub fn local_peer_id(&self) -> &ModernPeerId {
        &self.shared.local_peer_id
    }

    /// Returns the binary multiaddrs this server advertises in Identify `listenAddrs`.
    #[must_use]
    pub fn advertised_addrs(&self) -> Vec<Vec<u8>> {
        self.shared.advertised_addrs()
    }

    /// Replaces the extra advertised addresses (NAT-mapped external ones).
    pub fn set_extra_advertised_addrs(&self, addrs: Vec<Vec<u8>>) {
        *self.shared.extra_advertised.write() = addrs;
    }

    /// Remembers for a while that `peer_id` may be at `addrs`, for those who ask for it.
    pub(crate) fn heard_of(&self, peer_id: &ModernPeerId, addrs: &[Vec<u8>]) {
        self.shared.heard_of(peer_id, addrs);
    }

    /// Adds a DHT server from the configuration to the routing table (served to `FIND_NODE` callers).
    /// It does not have to answer first, but leaves when it does not answer later on.
    pub fn add_kad_peer(&self, peer_id: ModernPeerId, addrs: Vec<Vec<u8>>) {
        self.shared.heard_of(&peer_id, &addrs);
        self.shared.kad_table.write().insert(&peer_id);
    }

    /// Removes a peer from the Kademlia routing table (e.g. after every address failed).
    pub fn remove_kad_peer(&self, peer_id: &ModernPeerId) {
        self.shared.kad_table.write().remove(peer_id);
    }

    /// Returns every Kademlia routing-table entry.
    #[must_use]
    pub fn kad_peers(&self) -> Vec<KadPeer> {
        let table = self.shared.kad_table.read();
        let peers = table.closest_peers(self.shared.local_peer_id.as_bytes(), usize::MAX);
        drop(table);
        self.shared.known(peers)
    }

    /// Everybody whom we may have an address of: first the DHT servers in the routing table, from the
    /// farthest to the closest, then the others, starting anywhere among them
    /// (`RoutingTable().ListPeers()`, `Peerstore().PeersWithAddrs()`).
    #[must_use]
    pub fn known_peers(&self) -> Vec<ModernPeerId> {
        let mut peers = self.shared.kad_table.read().by_bucket();
        let met: HashSet<ModernPeerId, RandomState> = peers.iter().cloned().collect();
        let book = self.shared.addr_book.lock();
        let others = book.peers().filter(|id| !met.contains(id));
        let mut others: Vec<ModernPeerId> = others.cloned().collect();
        drop(book);
        // Those who come first are dialed most.
        let start = WyRand::from_entropy().next_u64() as usize % others.len().max(1);
        others.rotate_left(start);
        peers.append(&mut others);
        peers
    }

    /// Returns the addresses at which `peer_id` may be reached (`Peerstore().Addrs`).
    #[must_use]
    pub fn peer_addrs(&self, peer_id: &ModernPeerId) -> Vec<Vec<u8>> {
        let book = self.shared.addr_book.lock();
        book.addrs(peer_id, Instant::now())
    }

    /// Returns `true` when at least one live session to `peer_id` exists.
    #[must_use]
    pub fn is_connected(&self, peer_id: &ModernPeerId) -> bool {
        !self.shared.sessions(peer_id).is_empty()
    }

    /// Returns the session for a new stream to `peer_id`: the one with the most streams, or the
    /// newest of those with as many (`Swarm.bestConnToPeer`).
    #[must_use]
    pub fn session(&self, peer_id: &ModernPeerId) -> Option<Arc<ModernPeerSession>> {
        self.shared.session(peer_id)
    }

    /// Opens a `/znn/eth/1` stream to `peer_id`, which has to be connected (`Host.NewStream`). A
    /// peer that is known to speak the protocol is not asked first ([`LazyStream`]). The caller
    /// bounds the wait.
    pub async fn open_eth_stream(
        &self,
        peer_id: &ModernPeerId,
    ) -> Result<(Arc<ModernPeerSession>, LazyStream<YamuxStream>), ModernError> {
        let (session, mut stream) = loop {
            let session = self.session(peer_id).ok_or(ModernError::NotConnected)?;
            match session.yamux.open_stream().await {
                Ok(stream) => break (session, stream),
                Err(_) if session.is_closed() => {}
                Err(err) => return Err(err.into()),
            }
        };
        stream.unfinished = Some(STREAM_NEGOTIATION_FAILED);
        session.identified().await;
        let known = self.known_protocols(peer_id).eth;
        if !known {
            let _ = dialer_select(&mut stream, &[ETH_PROTOCOL_ID]).await?;
            self.record_eth_peer(peer_id);
        }
        stream.unfinished = None;
        let stream = if known {
            LazyStream::proposing(stream, ETH_PROTOCOL_ID)
        } else {
            LazyStream::agreed(stream)
        };
        Ok((session, stream))
    }

    /// Returns every live session to `peer_id` (`Network.ConnsToPeer`).
    #[must_use]
    pub fn sessions(&self, peer_id: &ModernPeerId) -> Vec<Arc<ModernPeerSession>> {
        self.shared.sessions(peer_id)
    }

    /// What is known about the protocols `peer_id` speaks.
    #[must_use]
    pub fn known_protocols(&self, peer_id: &ModernPeerId) -> KnownProtocols {
        self.shared.protocols.lock().get(peer_id, Instant::now())
    }

    /// Records that connected peer `peer_id` accepted a `/znn/eth/1` stream, which proves that it
    /// serves the protocol whatever its Identify said.
    fn record_eth_peer(&self, peer_id: &ModernPeerId) {
        self.shared.update_protocols(peer_id, |p| p.eth = true);
    }

    /// Waits until it is known whether `peer_id` resolves simultaneous dials by node id: for the
    /// Identify exchange on `sessions` and, when that named no Zenon protocol, for the push a peer
    /// sends that was still starting (`waitIdentifyConns`). Returns at once when no session is
    /// open, but sessions that close later do not end the wait, as in go-zenon-v1. The caller
    /// bounds it.
    pub async fn wait_tie_break_known(
        &self,
        peer_id: &ModernPeerId,
        sessions: &[Arc<ModernPeerSession>],
    ) {
        // Subscribe first, so that no push is missed between the two waits.
        let mut changes = self.shared.protocols_changed.subscribe();
        let mut any_open = false;
        for session in sessions.iter().filter(|s| !s.is_closed()) {
            any_open = true;
            if self.known_protocols(peer_id).tie_break {
                return;
            }
            session.identified().await;
        }
        let is_zenon = |known: KnownProtocols| known.eth || known.tie_break;
        while any_open && !is_zenon(self.known_protocols(peer_id)) {
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Returns the number of distinct peers with a session, even if it is closing.
    #[must_use]
    pub fn peer_count(&self) -> usize {
        self.shared.distinct_peer_count()
    }

    /// Returns the distinct peers with a session, even if it is closing.
    #[must_use]
    pub fn connected_peers(&self) -> Vec<ModernPeerId> {
        self.shared.peers.lock().keys().cloned().collect()
    }

    /// Synchronously closes every live session to `peer_id` ([`YamuxSession::begin_close`]):
    /// once this returns the peer is no longer [`connected`](Self::is_connected), its streams are
    /// reset and its `GoAway` is queued; each session's stream router finishes the teardown and
    /// emits `Disconnected`. Callers may hold their own locks across this call.
    pub fn close_peer_now(&self, peer_id: &ModernPeerId) {
        let sessions: Vec<Arc<ModernPeerSession>> = self
            .shared
            .peers
            .lock()
            .get(peer_id)
            .cloned()
            .unwrap_or_default();
        for s in &sessions {
            s.yamux.begin_close();
        }
    }

    /// Closes every live session to `peer_id`.
    pub async fn close_peer(&self, peer_id: &ModernPeerId) {
        let sessions: Vec<Arc<ModernPeerSession>> = self
            .shared
            .peers
            .lock()
            .get(peer_id)
            .cloned()
            .unwrap_or_default();
        for s in &sessions {
            s.close().await;
        }
        for s in &sessions {
            self.shared.remove_session(s);
        }
    }

    /// Accepts the next incoming `/znn/eth/1` stream from any connected peer.
    pub async fn accept_eth_stream(&self) -> Option<IncomingEthStream> {
        self.eth_rx.lock().await.recv().await
    }

    /// [`ModernServer::dial_any`] with one address and the time one address may take.
    pub async fn dial(
        &self,
        addr: SocketAddr,
        expected_peer_id: Option<&ModernPeerId>,
    ) -> Result<Arc<ModernPeerSession>, ModernError> {
        let deadline = tokio::time::Instant::now() + self.shared.config.handshake_timeout;
        self.dial_any(&[addr], expected_peer_id, deadline).await
    }

    /// Opens a connection of its own, whether there is one or not, to a remote libp2p / P2P-A peer over
    /// TCP at any of `addrs`, completing Multistream -> Noise XX -> Multistream -> Yamux v0 by
    /// `deadline`.
    pub async fn dial_any(
        &self,
        addrs: &[SocketAddr],
        expected_peer_id: Option<&ModernPeerId>,
        deadline: tokio::time::Instant,
    ) -> Result<Arc<ModernPeerSession>, ModernError> {
        if let Some(peer_id) = expected_peer_id {
            self.wanted(peer_id);
        }
        // Only the handshakes are given up at the deadline: a session in the peer table has to
        // get its tasks.
        let dial = dialer::dial_first(&self.shared, addrs, expected_peer_id);
        let won = tokio::time::timeout_at(deadline, dial).await;
        let won = won.map_err(|_| ModernError::Timeout)??;
        self.shared.adopt_dialed(won).await
    }

    /// Dials to `peer_id` that have failed do not keep us from dialing it again now.
    pub(crate) fn wanted(&self, peer_id: &ModernPeerId) {
        self.shared.dial_backoff.lock().clear(peer_id);
    }

    /// Returns a connection to `peer_id`. If there is none, dials the peer at `given` and at every other
    /// address that we know of it, except those that have failed lately (`Swarm.DialPeer`,
    /// `Swarm.addrsForDial`). All who want to reach a peer at the same time share one dial.
    pub(crate) async fn connect(
        &self,
        peer_id: &ModernPeerId,
        given: &[Vec<u8>],
        deadline: tokio::time::Instant,
    ) -> Dialed {
        if let Some(session) = self.session(peer_id) {
            return Ok(session);
        }
        let configured = self.shared.configured.get(peer_id).into_iter().flatten();
        let mut targets: Vec<Target> = configured.map(|(target, _)| target.clone()).collect();
        let heard_of = self.peer_addrs(peer_id);
        let others = given.iter().chain(&heard_of);
        targets.extend(others.filter_map(|raw| Target::of(peer_id, raw)));
        if targets.is_empty() {
            return Err(ModernError::NoAddress.into());
        }
        let mut outcome = dialer::dial_together(&self.shared, peer_id, targets);
        // The dial ends with the server by itself.
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(deadline) => {
                Err(dialer::too_late(&self.shared, peer_id).into())
            }
            dialed = outcome.wait_for(Option::is_some) => {
                let dialed = dialed.ok().and_then(|dialed| dialed.clone());
                dialed.unwrap_or_else(|| Err(ModernError::Stopped.into()))
            }
        }
    }

    /// Looks after the routing table: what we know of the peers in it stays good, and when only a few
    /// are left, connected DHT servers that it does not have get another chance (`fixLowPeers`).
    pub(crate) fn tend_kad_table(&self, now: Instant) {
        if self.shared.kad_table.read().met() <= KAD_FEW_PEERS {
            for peer in self.connected_peers() {
                self.shared.check_new_kad_peer(&peer);
            }
        }
        let table = self.shared.kad_table.read();
        self.shared.addr_book.lock().keep(table.peers(), now);
    }

    /// Waits for a new DHT server in the routing table while there are few (`fixRTIfNeeded`).
    pub(crate) async fn kad_newcomer(&self) {
        self.shared.kad_newcomer.notified().await;
    }

    /// Notes that the routing table has been refreshed, and says whether to do so again at once.
    pub(crate) fn kad_refreshed(&self, now: Instant) -> bool {
        self.shared.kad_table.write().refreshed(now)
    }

    /// Asks the DHT servers that have been silent for long, or have never answered, for themselves, all
    /// at once. Those that do not answer leave the routing table (`pingAndEvictPeers`).
    pub(crate) async fn check_kad_peers(&self, now: Instant) {
        let silent = self.shared.kad_table.read().silent(KAD_SILENCE, now);
        let checks = silent
            .iter()
            .map(|peer| Box::pin(self.check_kad_peer(peer)));
        let mut checks: Vec<_> = checks.collect();
        while next_of(&mut checks).await.is_some() {}
    }

    async fn check_kad_peer(&self, peer: &ModernPeerId) {
        // The time includes that for a new connection (`peerPingTimeout`).
        let deadline = tokio::time::Instant::now() + KAD_REQUEST_TIMEOUT;
        let answer = self.request_find_node(peer, peer.as_bytes(), &self.shared.cancel, deadline);
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(Ok(found)) if self.shared.is_kad_answer(&found) => {
                self.shared.kad_peer_answered(peer);
            }
            // The peer has not failed.
            Ok(Err(err)) if matches!(*err, ModernError::NotLookedUp) => {}
            _ => self.remove_kad_peer(peer),
        }
    }

    /// Fills the routing table: looks for the peers closest to us, and for some at each other distance
    /// from us for which there has been no lookup in a while (`RtRefreshManager.doRefresh`).
    pub(crate) async fn refresh_kad_table(&self, now: Instant) {
        self.kad_lookup(self.shared.local_peer_id.as_bytes()).await;
        let table = &self.shared.kad_table;
        let mut last = table.read().most_bits_to_look_for();
        let (mut bits, mut gap) = (0, false);
        while bits <= last {
            let due = table.read().is_lookup_due(bits, now);
            if due {
                if let Some(key) = self.random_kad_key(bits).await {
                    self.kad_lookup(&key).await;
                }
            }
            // Closer peers than the first distance at which there is nobody are few, or made up.
            if !gap && !table.read().has_peers_with(bits) {
                gap = true;
                last = last.min(2 * (bits + 1));
            }
            bits += 1;
        }
    }

    /// A random key with just so many leading `bits` in common with ours, or none if the server stops.
    /// With crafted ids strangers decide how many bits it is, and the search for many of them takes too
    /// long for a thread of the runtime.
    async fn random_kad_key(&self, bits: usize) -> Option<[u8; 34]> {
        let shared = Arc::clone(&self.shared);
        let search =
            move || random_kad_key(&shared.local_peer_id, bits, || shared.cancel.is_cancelled());
        let search = tokio::task::spawn_blocking(search);
        tokio::select! {
            biased;
            () = self.shared.cancel.cancelled() => None,
            key = search => key.ok().flatten(),
        }
    }

    /// Runs an iterative Kademlia `FIND_NODE` lookup for `target_key`, [`KAD_LOOKUP_TIMEOUT`] long at
    /// most, and returns the `k` = [`KAD_K_VALUE`] closest peers. Who cannot be reached or does not
    /// answer in it is none of them. The routing table takes in those that turn out to be DHT servers
    /// when we ask them. What we are told about others is only good for dialing them.
    pub async fn kad_lookup(&self, target_key: &[u8]) -> Vec<KadPeer> {
        if !self.shared.config.enable_kad {
            return Vec::new();
        }
        let seeds = {
            let table = self.shared.kad_table.read();
            table.closest_peers(target_key, KAD_K_VALUE)
        };
        let nobody = seeds.is_empty();
        let mut lookup = Lookup::new(target_key);
        lookup.heard_of(seeds);
        // The stop and the time limit have their turn before the next answers.
        tokio::select! {
            biased;
            () = self.shared.cancel.cancelled() => {}
            () = tokio::time::sleep(KAD_LOOKUP_TIMEOUT) => {}
            () = self.run_lookup(&mut lookup) => if !nobody {
                let mut table = self.shared.kad_table.write();
                table.looked_up(target_key, Instant::now());
            }
        }
        let closest = lookup.closest(KAD_K_VALUE).map(|(peer, _)| peer.clone());
        self.shared.known(closest.collect())
    }

    /// Starts from the peers of the local routing table and goes on with those it is told of, dialing
    /// them as needed, the closest first and [`KAD_ALPHA`] at once, until the closest [`KAD_BETA`] have
    /// answered (`runQuery`). Then it asks those of the closest [`KAD_K_VALUE`] that have not answered,
    /// all at once, whatever comes of it (`runLookupWithFollowup`).
    async fn run_lookup(&self, lookup: &mut Lookup<'_>) {
        let target = lookup.target;
        let over = CancellationToken::new();
        let mut asking = Vec::new();
        // It is over as well when nobody is left.
        while !lookup.is_over() {
            for peer in lookup.next_to_ask(KAD_ALPHA - asking.len()) {
                let over = &over;
                asking.push(Box::pin(async move {
                    let named = self.ask_in_lookup(&peer, target, over).await;
                    (peer, named)
                }));
            }
            let Some((peer, named)) = next_of(&mut asking).await else {
                break;
            };
            match named {
                Some(named) => {
                    lookup.set(peer, LookupState::Queried);
                    lookup.heard_of(named);
                }
                None => lookup.set(peer, LookupState::Unreachable),
            }
        }
        // Who has been sent the request may still answer, which is good for the routing table.
        over.cancel();
        while next_of(&mut asking).await.is_some() {}

        let closest = lookup.closest(KAD_K_VALUE);
        let left = closest.filter(|(_, state)| *state != LookupState::Queried);
        let left = left.map(|(peer, _)| Box::pin(self.ask(peer, target, &self.shared.cancel)));
        let mut left: Vec<_> = left.collect();
        while next_of(&mut left).await.is_some() {}
    }

    /// Sends one `FIND_NODE` to `peer` and returns whom it names. If it answers it is a DHT server, and
    /// if not, whatever the reason, it is none. Who has not been reached when the lookup is `over` may
    /// be one (`queryPeer`).
    async fn ask_in_lookup(
        &self,
        peer: &ModernPeerId,
        target: &[u8],
        over: &CancellationToken,
    ) -> Option<Vec<ModernPeerId>> {
        let found = match self.ask(peer, target, over).await {
            Ok(found) => found,
            // The peer has not failed.
            Err(err) if matches!(*err, ModernError::Stopped | ModernError::NotLookedUp) => {
                return None;
            }
            Err(_) => {
                self.remove_kad_peer(peer);
                return None;
            }
        };
        self.shared.kad_peer_answered(peer);
        let mut named = Vec::with_capacity(found.len());
        for kp in found {
            if kp.peer_id == self.shared.local_peer_id {
                continue;
            }
            // A connected peer has said itself what is right (`maybeAddAddrs`).
            if !self.is_connected(&kp.peer_id) {
                self.shared.heard_of(&kp.peer_id, &kp.addrs);
            }
            named.push(kp.peer_id);
        }
        Some(named)
    }

    /// [`ModernServer::request_find_node`] with the time that a dial may take.
    async fn ask(
        &self,
        peer: &ModernPeerId,
        target: &[u8],
        over: &CancellationToken,
    ) -> Result<Vec<KadPeer>, Arc<ModernError>> {
        let deadline = tokio::time::Instant::now() + self.shared.config.handshake_timeout;
        self.request_find_node(peer, target, over, deadline).await
    }

    /// Sends one `FIND_NODE` to `peer`, which is dialed until the `deadline` if need be, unless and
    /// until it is `over`.
    async fn request_find_node(
        &self,
        peer: &ModernPeerId,
        target: &[u8],
        over: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<KadPeer>, Arc<ModernError>> {
        let session = tokio::select! {
            biased;
            () = over.cancelled() => return Err(ModernError::Stopped.into()),
            session = self.connect(peer, &[], deadline) => session?,
        };
        let found = tokio::time::timeout(KAD_REQUEST_TIMEOUT, session.find_node(target));
        let found = found.await.unwrap_or(Err(ModernError::Timeout));
        found.map_err(Arc::new)
    }

    /// Closes the listener, so that its port is free again, and all active peer sessions.
    pub async fn stop(&self) {
        self.shared.cancel.cancel();
        let mut accept_task = self.accept_task.lock().await;
        if let Some(task) = accept_task.as_mut() {
            task.abort();
            let _ = task.await;
        }
        *accept_task = None;
        drop(accept_task);
        let active: Vec<Arc<ModernPeerSession>> = {
            let mut guard = self.shared.peers.lock();
            guard.drain().flat_map(|(_, s)| s).collect()
        };
        for s in active {
            s.close().await;
        }
    }
}

impl Drop for ModernServer {
    fn drop(&mut self) {
        self.shared.cancel.cancel();
        if let Some(task) = self.accept_task.get_mut() {
            task.abort();
        }
    }
}

/// How far a Kademlia lookup is with a peer (`qpeerset.PeerState`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum LookupState {
    Heard,
    Waiting,
    Queried,
    Unreachable,
}

/// Everybody that a Kademlia lookup has heard of, by their distance to its target
/// (`qpeerset.QueryPeerset`).
struct Lookup<'a> {
    target: &'a [u8],
    peers: BTreeMap<([u8; 32], ModernPeerId), LookupState>,
}

impl<'a> Lookup<'a> {
    fn new(target: &'a [u8]) -> Self {
        Self {
            target,
            peers: BTreeMap::new(),
        }
    }

    fn key(&self, peer: ModernPeerId) -> ([u8; 32], ModernPeerId) {
        (kad_distance(peer.as_bytes(), self.target), peer)
    }

    /// Takes in those of `peers` that are new.
    fn heard_of(&mut self, peers: Vec<ModernPeerId>) {
        for peer in peers {
            let key = self.key(peer);
            self.peers.entry(key).or_insert(LookupState::Heard);
        }
    }

    fn set(&mut self, peer: ModernPeerId, state: LookupState) {
        let key = self.key(peer);
        self.peers.insert(key, state);
    }

    /// The `n` closest peers that are not unreachable.
    fn closest(&self, n: usize) -> impl Iterator<Item = (&ModernPeerId, LookupState)> {
        let peers = self.peers.iter().map(|((_, peer), state)| (peer, *state));
        peers
            .filter(|(_, state)| *state != LookupState::Unreachable)
            .take(n)
    }

    /// Whether the closest of them have all answered (`isLookupTermination`).
    fn is_over(&self) -> bool {
        self.closest(KAD_BETA)
            .all(|(_, state)| state == LookupState::Queried)
    }

    /// The `n` closest peers that have not been asked, who are now.
    fn next_to_ask(&mut self, n: usize) -> Vec<ModernPeerId> {
        let peers = self.peers.iter_mut();
        let heard = peers.filter(|(_, state)| **state == LookupState::Heard);
        let next = heard.take(n).map(|((_, peer), state)| {
            *state = LookupState::Waiting;
            peer.clone()
        });
        next.collect()
    }
}

/// Waits until one of `futures` is done, and takes it out. `None` if there are none. The others keep
/// their order, so that each has its turn before those that are added later.
async fn next_of<F: Future + Unpin>(futures: &mut Vec<F>) -> Option<F::Output> {
    std::future::poll_fn(|cx| {
        for i in 0..futures.len() {
            if let Poll::Ready(output) = Pin::new(&mut futures[i]).poll(cx) {
                futures.remove(i);
                return Poll::Ready(Some(output));
            }
        }
        if futures.is_empty() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// Spawns the per-session inbound substream router and the identify-on-connect exchange. The
/// connection keeps its `permit` until it is closed.
fn spawn_session_tasks(
    shared: &Arc<ServerShared>,
    session: &Arc<ModernPeerSession>,
    permit: ConnPermit,
) {
    let router_shared = Arc::clone(shared);
    let router_session = Arc::clone(session);
    tokio::spawn(async move {
        run_inbound_stream_router(router_shared, router_session).await;
        drop(permit);
    });

    let id_shared = Arc::clone(shared);
    let id_session = Arc::clone(session);
    tokio::spawn(async move {
        let res = tokio::time::timeout(IDENTIFY_TIMEOUT, id_session.identify()).await;
        if let Ok(Ok(info)) = res {
            id_shared.apply_identify(&id_session, info);
        }
        id_session.identified.cancel();
    });
}

async fn run_accept_loop<L: InboundListener>(mut listener: L, shared: Arc<ServerShared>) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = shared.cancel.cancelled() => break,
            res = listener.accept_conn() => res,
        };
        let (tcp, remote_addr) = match accepted {
            Ok(pair) => pair,
            Err(_) => {
                // Keep listening across transient EMFILE/ECONNABORTED accept errors.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        // Go's sockets for IPv6 take no IPv4. Ours do, and tokio cannot tell them not to.
        if remote_addr.ip() != normalize_ip(remote_addr.ip()) {
            tcp::configure(&tcp);
            continue;
        }
        // Enforce the global peer cap and the connection limits BEFORE spawning the handshake.
        if shared.distinct_peer_count() >= shared.config.max_peers {
            continue;
        }
        let limiter = &shared.conn_limiter;
        let Some(permit) = limiter.open(remote_addr.ip(), true, Instant::now()) else {
            continue;
        };
        tcp::configure(&tcp);
        let conn_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let _ = handle_inbound_connection(tcp, remote_addr, conn_shared, permit).await;
        });
    }
}

async fn handle_inbound_connection(
    mut tcp: TcpStream,
    remote_addr: SocketAddr,
    shared: Arc<ServerShared>,
    mut permit: ConnPermit,
) -> Result<(), ModernError> {
    let timeout = shared.config.handshake_timeout;
    let local_addr = tcp.local_addr()?;
    let fut = async {
        let _ = listener_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await?;
        let hs = handshake_responder(tcp, &shared.identity).await?;
        if !permit.set_peer(&hs.remote_peer_id) {
            return Err(ModernError::TooManyConnections);
        }
        let mut noise_stream = hs.stream;
        let _ = listener_select(&mut noise_stream, &[YAMUX_PROTOCOL_ID]).await?;
        let (nr, nw) = noise_stream.into_split();
        let yamux = Arc::new(YamuxSession::new(nr, nw, YamuxRole::Server));
        Ok::<_, ModernError>(((hs.remote_peer_id, hs.remote_public_key), yamux))
    };

    let (remote, yamux) = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| ModernError::Timeout)??;

    let session = ModernPeerSession::new(remote, remote_addr, local_addr, true, yamux);

    // `admit_session` closes the session itself when `max_peers` refuses it.
    shared.admit_session(&session).await?;
    // Note: the inbound ephemeral TCP port never enters `kad_table`; only Identify-advertised
    // listen addresses of Kademlia-capable peers (or explicit seeds) do.
    spawn_session_tasks(&shared, &session, permit);
    Ok(())
}

async fn run_inbound_stream_router(shared: Arc<ServerShared>, session: Arc<ModernPeerSession>) {
    let supported = shared.supported_protocols();
    while let Some(mut stream) = session.yamux.accept_stream().await {
        if shared.cancel.is_cancelled() {
            break;
        }
        stream.permit = shared.stream_limiter.open(&session.remote_peer_id);
        if stream.permit.is_none() {
            stream.reset_with(STREAM_LIMIT_EXCEEDED);
            continue;
        }
        tokio::spawn(serve_inbound_stream(
            Arc::clone(&shared),
            Arc::clone(&session),
            supported.clone(),
            stream,
        ));
    }
    // `accept_stream()` returned `None` (remote half-closed or reset the transport, sent a
    // terminating `GoAway`, or the session was closed locally) or the server is stopping: close
    // the session cleanly so its writer task (possibly parked writing to a stalled peer) is torn
    // down instead of lingering, then drop it from the peer table.
    session.close().await;
    shared.remove_session(&session);
}

/// Serves one stream of the remote's within [`StreamLimits`]. As in go-libp2p a stream on which
/// something goes wrong or takes too long is reset, except that one for pings, or for the answer to
/// an Identify request, is closed in any case.
async fn serve_inbound_stream(
    shared: Arc<ServerShared>,
    session: Arc<ModernPeerSession>,
    supported: Vec<&'static str>,
    mut stream: YamuxStream,
) {
    let limits = &shared.config.stream_limits;
    let negotiation = listener_select(&mut stream, &supported);
    let proto = match tokio::time::timeout(limits.negotiation, negotiation).await {
        Ok(Ok(proto)) => proto,
        // go-multistream closes this one itself.
        Ok(Err(MultistreamError::InvalidHeader(_))) => return,
        _ => return stream.reset_with(STREAM_NEGOTIATION_FAILED),
    };
    if !stream.count(|permit| permit.set_protocol(proto)) {
        return stream.reset_with(STREAM_LIMIT_EXCEEDED);
    }
    match proto {
        IDENTIFY_PROTOCOL_ID => {
            if !stream.count(StreamPermit::set_identify) {
                return stream.reset();
            }
            // No limit, as in go-libp2p. The answer fits the window of a new stream, so it can only
            // wait for the connection, which has a limit.
            let info = shared.local_identify_info(session.remote_addr);
            let _ = serve_identify(&mut stream, &info).await;
        }
        IDENTIFY_PUSH_PROTOCOL_ID => {
            let from = session.remote_addr.ip();
            if !shared.push_limiter.allow(from, Instant::now()) {
                return stream.reset_with(STREAM_RATE_LIMITED);
            }
            if !stream.count(StreamPermit::set_identify) {
                return stream.reset();
            }
            match tokio::time::timeout(limits.push, read_identify(&mut stream)).await {
                Ok(Ok(info)) => shared.apply_identify(&session, info),
                _ => stream.reset(),
            }
        }
        // Only a marker; nothing is ever said on it.
        TIE_BREAK_PROTOCOL_ID => stream.reset(),
        PING_PROTOCOL_ID => {
            let _ = serve_ping(&mut stream, limits.ping, limits.ping_total).await;
        }
        KAD_PROTOCOL_ID => {
            let served = serve_kad(&mut stream, limits.kad_idle, |key, limit| {
                shared.find_node(&session.remote_peer_id, key, limit)
            });
            if served.await.is_err() {
                stream.reset();
            }
        }
        ETH_PROTOCOL_ID => {
            let _ = shared.eth_tx.try_send(IncomingEthStream {
                session,
                stream: ModernEthStream::new(stream),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
