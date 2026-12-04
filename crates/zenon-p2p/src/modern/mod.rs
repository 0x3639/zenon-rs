//! Hand-rolled wire-exact libp2p transport stack (`D2 = P2P-A`, `#![forbid(unsafe_code)]`).
//!
//! ## Cutover Schedule (`ARCHITECTURE_UPGRADE_PLAN.md` §2 & Phase 8)
//! - **Phase 6–7:** Built, hardened (bounded Yamux queues, canonical PeerId derivation, progressive
//!   `/znn/eth/1` allocation, `max_peers`/`max_inbound_per_ip`/bounded Kademlia caps), and verified
//!   in-process against `rust-libp2p` (`tests/p2p_a_interop.rs`). `SwitcherServer` continues serving
//!   `rust-libp2p` as the active post-`Libp2pSpork` backend through Phase 7 so 3-way live interop
//!   (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`) runs in-process before eviction.
//! - **Phase 8:** `SwitcherServer` cuts over atomically to `P2P-A` as the sole post-`Libp2pSpork`
//!   backend and `libp2p` + `libp2p-stream` are evicted from the workspace (`-251` lockfile crates).
//!
//! Submodules:
//! - `chacha20poly1305`: RFC 8439 ChaCha20-Poly1305 AEAD (verified against RFC 8439 + vendored 325-case Wycheproof suite)
//! - `multistream`: Multistream-select 1.0 (`/multistream/1.0.0`, `na` fallback)
//! - `noise`: `Noise_XX_25519_ChaChaPoly_SHA256` (Secp256k1 & Ed25519 canonical PeerIds)
//! - `yamux`: Yamux v0 multiplexer (`256 KiB` initial window + `WindowUpdate` flow control + `256` stream cap + bounded queues)
//! - `protocols`: `/ipfs/id/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0`, `/znn/eth/1`
//! - [`ModernServer`] & [`ModernPeerSession`]: TCP listener/dialer + inbound substream router.

#![forbid(unsafe_code)]

pub mod chacha20poly1305;
pub mod multistream;
pub mod noise;
pub mod protocols;
pub mod yamux;

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex, RwLock};

use self::multistream::{dialer_select, listener_select, MultistreamError};
use self::noise::{
    handshake_initiator, handshake_responder, ModernIdentity, ModernPeerId, ModernPublicKey,
    NoiseError, NOISE_PROTOCOL_ID,
};
use self::protocols::{
    encode_tcp_multiaddr, request_find_node, request_identify, request_ping, serve_identify,
    serve_kad, serve_ping, IdentifyInfo, KadPeer, KadRoutingTable, ModernEthStream, ProtocolError,
    ETH_PROTOCOL_ID, IDENTIFY_PROTOCOL_ID, KAD_CONN_CONNECTED, KAD_PROTOCOL_ID, PING_PROTOCOL_ID,
    ZENON_IDENTIFY_PROTOCOL_VERSION, ZENON_P2P_A_AGENT_VERSION,
};
use self::yamux::{YamuxError, YamuxRole, YamuxSession, YamuxStream, YAMUX_PROTOCOL_ID};

/// Default transport handshake timeout (Multistream + Noise XX + Yamux).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Error returned by [`ModernServer`] and [`ModernPeerSession`].
#[derive(Debug)]
pub enum ModernError {
    Io(io::Error),
    Multistream(MultistreamError),
    Noise(NoiseError),
    Yamux(YamuxError),
    Protocol(ProtocolError),
    Timeout,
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

/// Configuration for [`ModernServer`].
#[derive(Clone, Debug)]
pub struct ModernConfig {
    pub protocol_version: String,
    pub agent_version: String,
    pub enable_kad: bool,
    pub handshake_timeout: Duration,
    /// Maximum active authenticated peer sessions (prevents resource exhaustion).
    pub max_peers: usize,
    /// Maximum concurrent inbound TCP connections accepted from a single remote IP.
    pub max_inbound_per_ip: usize,
}

impl Default for ModernConfig {
    fn default() -> Self {
        Self {
            protocol_version: ZENON_IDENTIFY_PROTOCOL_VERSION.to_owned(),
            agent_version: ZENON_P2P_A_AGENT_VERSION.to_owned(),
            enable_kad: true,
            handshake_timeout: HANDSHAKE_TIMEOUT,
            max_peers: 64,
            max_inbound_per_ip: 8,
        }
    }
}

/// An incoming `/znn/eth/1` stream accepted by [`ModernServer`].
pub struct IncomingEthStream {
    pub remote_peer_id: ModernPeerId,
    pub remote_addr: SocketAddr,
    pub stream: ModernEthStream<YamuxStream>,
}

/// Active multiplexed P2P-A connection to a single authenticated peer.
pub struct ModernPeerSession {
    remote_peer_id: ModernPeerId,
    remote_public_key: ModernPublicKey,
    remote_addr: SocketAddr,
    yamux: Arc<YamuxSession>,
}

impl ModernPeerSession {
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

    /// Returns a reference to the underlying [`YamuxSession`].
    #[inline]
    #[must_use]
    pub fn yamux(&self) -> &Arc<YamuxSession> {
        &self.yamux
    }

    /// Opens a new Yamux substream and negotiates `protocol` via multistream-select 1.0.
    pub async fn open_protocol_stream(&self, protocol: &str) -> Result<YamuxStream, ModernError> {
        let mut stream = self.yamux.open_stream().await?;
        let _ = dialer_select(&mut stream, &[protocol]).await?;
        Ok(stream)
    }

    /// Requests `/ipfs/id/1.0.0` Identify metadata from the remote peer.
    pub async fn identify(&self) -> Result<IdentifyInfo, ModernError> {
        let mut stream = self.open_protocol_stream(IDENTIFY_PROTOCOL_ID).await?;
        Ok(request_identify(&mut stream).await?)
    }

    /// Runs a 32-byte `/ipfs/ping/1.0.0` round-trip and returns measured RTT.
    pub async fn ping(&self) -> Result<Duration, ModernError> {
        let mut stream = self.open_protocol_stream(PING_PROTOCOL_ID).await?;
        Ok(request_ping(&mut stream).await?)
    }

    /// Sends a `/znn/kad/1.0.0` `FIND_NODE` query for `target_key`.
    pub async fn find_node(&self, target_key: &[u8]) -> Result<Vec<KadPeer>, ModernError> {
        let mut stream = self.open_protocol_stream(KAD_PROTOCOL_ID).await?;
        Ok(request_find_node(&mut stream, target_key).await?)
    }

    /// Opens a `/znn/eth/1` Zenon message stream.
    pub async fn open_eth_stream(&self) -> Result<ModernEthStream<YamuxStream>, ModernError> {
        let stream = self.open_protocol_stream(ETH_PROTOCOL_ID).await?;
        Ok(ModernEthStream::new(stream))
    }

    /// Gracefully closes the Yamux session.
    pub async fn close(&self) {
        self.yamux.close().await;
    }
}

struct ServerShared {
    identity: ModernIdentity,
    local_peer_id: ModernPeerId,
    listen_addr: SocketAddr,
    config: ModernConfig,
    kad_table: RwLock<KadRoutingTable>,
    peers: Mutex<HashMap<ModernPeerId, Arc<ModernPeerSession>, RandomState>>,
    inbound_by_ip: Mutex<HashMap<std::net::IpAddr, usize, RandomState>>,
    eth_tx: mpsc::Sender<IncomingEthStream>,
    cancel: CancellationToken,
}

impl ServerShared {
    fn supported_protocols(&self) -> Vec<&'static str> {
        if self.config.enable_kad {
            vec![
                IDENTIFY_PROTOCOL_ID,
                PING_PROTOCOL_ID,
                KAD_PROTOCOL_ID,
                ETH_PROTOCOL_ID,
            ]
        } else {
            vec![IDENTIFY_PROTOCOL_ID, PING_PROTOCOL_ID, ETH_PROTOCOL_ID]
        }
    }

    fn local_identify_info(&self, observed_addr: SocketAddr) -> IdentifyInfo {
        IdentifyInfo {
            protocol_version: self.config.protocol_version.clone(),
            agent_version: self.config.agent_version.clone(),
            public_key_pb: self.identity.public_key().encode_protobuf(),
            listen_addrs: vec![encode_tcp_multiaddr(self.listen_addr)],
            observed_addr: encode_tcp_multiaddr(observed_addr),
            protocols: self
                .supported_protocols()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}

/// Hand-rolled P2P-A TCP server supporting Noise XX (Secp256k1 & Ed25519), Yamux v0,
/// `/ipfs/id/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0`, and `/znn/eth/1`.
pub struct ModernServer {
    shared: Arc<ServerShared>,
    eth_rx: tokio::sync::Mutex<mpsc::Receiver<IncomingEthStream>>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl ModernServer {
    /// Binds a TCP listener at `listen_addr` and starts serving incoming P2P-A connections.
    pub async fn bind(
        listen_addr: SocketAddr,
        identity: ModernIdentity,
        config: ModernConfig,
    ) -> Result<Self, ModernError> {
        let listener = TcpListener::bind(listen_addr).await?;
        let actual_addr = listener.local_addr()?;
        let local_peer_id = identity.peer_id();
        let (eth_tx, eth_rx) = mpsc::channel(256);
        let cancel = CancellationToken::new();

        let shared = Arc::new(ServerShared {
            identity,
            local_peer_id,
            listen_addr: actual_addr,
            config,
            kad_table: RwLock::with_rank(KadRoutingTable::new(), lock_rank::L5),
            peers: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
            inbound_by_ip: Mutex::with_rank(
                HashMap::with_hasher(RandomState::new()),
                lock_rank::L5,
            ),
            eth_tx,
            cancel,
        });

        let accept_shared = Arc::clone(&shared);
        let accept_task = tokio::spawn(async move {
            run_accept_loop(listener, accept_shared).await;
        });

        Ok(Self {
            shared,
            eth_rx: tokio::sync::Mutex::new(eth_rx),
            accept_task,
        })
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

    /// Adds a known peer to this server's Kademlia routing table (served to `FIND_NODE` callers).
    pub fn add_kad_peer(&self, peer_id: ModernPeerId, addrs: Vec<Vec<u8>>) {
        self.shared
            .kad_table
            .write()
            .upsert(peer_id, addrs, KAD_CONN_CONNECTED);
    }

    /// Accepts the next incoming `/znn/eth/1` stream from any connected peer.
    pub async fn accept_eth_stream(&self) -> Option<IncomingEthStream> {
        self.eth_rx.lock().await.recv().await
    }

    /// Dials a remote libp2p / P2P-A peer over TCP, completing Multistream -> Noise XX ->
    /// Multistream -> Yamux v0 and spawning the inbound substream router on the new session.
    pub async fn dial(
        &self,
        addr: SocketAddr,
        expected_peer_id: Option<&ModernPeerId>,
    ) -> Result<Arc<ModernPeerSession>, ModernError> {
        let timeout = self.shared.config.handshake_timeout;
        let fut = async {
            let mut tcp = TcpStream::connect(addr).await?;
            let _ = tcp.set_nodelay(true);
            let _ = dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await?;
            let hs = handshake_initiator(tcp, &self.shared.identity, expected_peer_id).await?;
            let mut noise_stream = hs.stream;
            let _ = dialer_select(&mut noise_stream, &[YAMUX_PROTOCOL_ID]).await?;
            let (nr, nw) = noise_stream.into_split();
            let yamux = Arc::new(YamuxSession::new(nr, nw, YamuxRole::Client));
            Ok::<_, ModernError>((hs.remote_peer_id, hs.remote_public_key, yamux))
        };

        let (remote_peer_id, remote_public_key, yamux) = tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| ModernError::Timeout)??;

        let session = Arc::new(ModernPeerSession {
            remote_peer_id: remote_peer_id.clone(),
            remote_public_key,
            remote_addr: addr,
            yamux: Arc::clone(&yamux),
        });

        self.shared
            .peers
            .lock()
            .insert(remote_peer_id.clone(), Arc::clone(&session));
        self.shared.kad_table.write().upsert(
            remote_peer_id.clone(),
            vec![encode_tcp_multiaddr(addr)],
            KAD_CONN_CONNECTED,
        );

        let router_shared = Arc::clone(&self.shared);
        let router_session = Arc::clone(&session);
        tokio::spawn(async move {
            run_inbound_stream_router(router_shared, router_session).await;
        });

        Ok(session)
    }

    /// Stops accepting new connections and closes all active peer sessions.
    pub async fn stop(&self) {
        self.shared.cancel.cancel();
        self.accept_task.abort();
        let active: Vec<Arc<ModernPeerSession>> = {
            let mut guard = self.shared.peers.lock();
            guard.drain().map(|(_, s)| s).collect()
        };
        for s in active {
            s.close().await;
        }
    }
}

impl Drop for ModernServer {
    fn drop(&mut self) {
        self.shared.cancel.cancel();
        self.accept_task.abort();
    }
}

async fn run_accept_loop(listener: TcpListener, shared: Arc<ServerShared>) {
    loop {
        let accepted = tokio::select! {
            biased;
            _ = shared.cancel.cancelled() => break,
            res = listener.accept() => res,
        };
        let (tcp, remote_addr) = match accepted {
            Ok(pair) => pair,
            Err(_) => {
                // Keep listening across transient EMFILE/ECONNABORTED accept errors.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        // Enforce global peer cap and per-IP inbound connection cap BEFORE spawning handshake.
        let ip = remote_addr.ip();
        let admitted = {
            let peers_len = shared.peers.lock().len();
            let mut by_ip = shared.inbound_by_ip.lock();
            let cur = by_ip.get(&ip).copied().unwrap_or(0);
            if peers_len >= shared.config.max_peers || cur >= shared.config.max_inbound_per_ip {
                false
            } else {
                by_ip.insert(ip, cur + 1);
                true
            }
        };
        if !admitted {
            drop(tcp);
            continue;
        }
        let _ = tcp.set_nodelay(true);
        let conn_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let _ = handle_inbound_connection(tcp, remote_addr, Arc::clone(&conn_shared)).await;
            let mut by_ip = conn_shared.inbound_by_ip.lock();
            if let Some(count) = by_ip.get_mut(&ip) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    by_ip.remove(&ip);
                }
            }
        });
    }
}

async fn handle_inbound_connection(
    mut tcp: TcpStream,
    remote_addr: SocketAddr,
    shared: Arc<ServerShared>,
) -> Result<(), ModernError> {
    let timeout = shared.config.handshake_timeout;
    let fut = async {
        let _ = listener_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await?;
        let hs = handshake_responder(tcp, &shared.identity).await?;
        let mut noise_stream = hs.stream;
        let _ = listener_select(&mut noise_stream, &[YAMUX_PROTOCOL_ID]).await?;
        let (nr, nw) = noise_stream.into_split();
        let yamux = Arc::new(YamuxSession::new(nr, nw, YamuxRole::Server));
        Ok::<_, ModernError>((hs.remote_peer_id, hs.remote_public_key, yamux))
    };

    let (remote_peer_id, remote_public_key, yamux) = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| ModernError::Timeout)??;

    let session = Arc::new(ModernPeerSession {
        remote_peer_id: remote_peer_id.clone(),
        remote_public_key,
        remote_addr,
        yamux,
    });

    let (admitted, replaced) = {
        let mut peers = shared.peers.lock();
        if !peers.contains_key(&remote_peer_id) && peers.len() >= shared.config.max_peers {
            (false, None)
        } else {
            let prev = peers.insert(remote_peer_id, Arc::clone(&session));
            (true, prev)
        }
    };
    if !admitted {
        session.close().await;
        return Ok(());
    }
    if let Some(old_session) = replaced {
        old_session.close().await;
    }
    // Note: do NOT insert the inbound ephemeral TCP port into `kad_table`; only dialled
    // listen addresses or explicitly advertised Identify/bootstrap addresses belong in Kademlia.

    run_inbound_stream_router(shared, session).await;
    Ok(())
}

async fn run_inbound_stream_router(shared: Arc<ServerShared>, session: Arc<ModernPeerSession>) {
    let supported = shared.supported_protocols();
    while let Some(mut stream) = session.yamux.accept_stream().await {
        if shared.cancel.is_cancelled() {
            break;
        }
        let s_shared = Arc::clone(&shared);
        let s_session = Arc::clone(&session);
        let s_supported = supported.clone();
        tokio::spawn(async move {
            let Ok(proto) = listener_select(&mut stream, &s_supported).await else {
                return;
            };
            match proto.as_str() {
                IDENTIFY_PROTOCOL_ID => {
                    let info = s_shared.local_identify_info(s_session.remote_addr);
                    let _ = serve_identify(&mut stream, &info).await;
                }
                PING_PROTOCOL_ID => {
                    let _ = serve_ping(&mut stream).await;
                }
                KAD_PROTOCOL_ID => {
                    let _ = serve_kad(&mut stream, |key, limit| {
                        s_shared.kad_table.read().closest_peers(key, limit)
                    })
                    .await;
                }
                ETH_PROTOCOL_ID => {
                    let _ = s_shared.eth_tx.try_send(IncomingEthStream {
                        remote_peer_id: s_session.remote_peer_id.clone(),
                        remote_addr: s_session.remote_addr,
                        stream: ModernEthStream::new(stream),
                    });
                }
                _ => {}
            }
        });
    }
    let mut peers = shared.peers.lock();
    if peers
        .get(&session.remote_peer_id)
        .is_some_and(|cur| Arc::ptr_eq(cur, &session))
    {
        peers.remove(&session.remote_peer_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn modern_server_full_loopback_secp256k1_and_ed25519() {
        let srv_id = ModernIdentity::generate_secp256k1().unwrap();
        let cli_id = ModernIdentity::generate_ed25519().unwrap();
        let kad_seed_peer = ModernIdentity::generate_secp256k1().unwrap().peer_id();
        let kad_seed_addr = encode_tcp_multiaddr("127.0.0.1:44444".parse().unwrap());

        let server = ModernServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            srv_id.clone(),
            ModernConfig::default(),
        )
        .await
        .unwrap();
        server.add_kad_peer(kad_seed_peer.clone(), vec![kad_seed_addr]);

        let client = ModernServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            cli_id.clone(),
            ModernConfig::default(),
        )
        .await
        .unwrap();

        let session = client
            .dial(server.listen_addr(), Some(server.local_peer_id()))
            .await
            .unwrap();
        assert_eq!(session.remote_peer_id(), server.local_peer_id());

        // 1. Identify
        let id_info = session.identify().await.unwrap();
        assert_eq!(id_info.protocol_version, ZENON_IDENTIFY_PROTOCOL_VERSION);
        assert_eq!(id_info.agent_version, ZENON_P2P_A_AGENT_VERSION);
        assert_eq!(
            id_info.decode_public_key().unwrap().to_peer_id(),
            *server.local_peer_id()
        );

        // 2. Ping
        let rtt = session.ping().await.unwrap();
        assert!(rtt < Duration::from_secs(5));

        // 3. Kademlia FIND_NODE
        let found = session.find_node(kad_seed_peer.as_bytes()).await.unwrap();
        assert!(found.iter().any(|p| p.peer_id == kad_seed_peer));

        // 4. `/znn/eth/1` > 256 KiB payload roundtrip (proves Yamux WindowUpdate + eth framing).
        let big_payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i * 17 + 3) as u8).collect();
        let expected_big = big_payload.clone();

        let eth_srv = tokio::spawn(async move {
            let mut inc = server.accept_eth_stream().await.expect("inbound eth");
            assert_eq!(inc.remote_peer_id, cli_id.peer_id());
            let (code, data) = inc.stream.read_msg().await.unwrap();
            assert_eq!(code, 0x07);
            assert_eq!(data, expected_big);
            inc.stream.write_msg(0x08, &data).await.unwrap();
            inc.stream.shutdown().await.unwrap();
            server
        });

        let mut eth_cli = session.open_eth_stream().await.unwrap();
        eth_cli.write_msg(0x07, &big_payload).await.unwrap();
        let (reply_code, reply_data) = eth_cli.read_msg().await.unwrap();
        assert_eq!(reply_code, 0x08);
        assert_eq!(reply_data, big_payload);
        eth_cli.shutdown().await.unwrap();

        let server = eth_srv.await.unwrap();
        session.close().await;
        client.stop().await;
        server.stop().await;
    }
}
