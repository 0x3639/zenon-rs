//! `"stats"` JSON-RPC namespace (`rpc/api/stats.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sysinfo::System;
use zenon_common::metadata;
use zenon_p2p::{discover::Node as DiscoverNode, Peer as P2pPeer, RemoteAddr, Server as P2pServer};
use zenon_protocol::SyncInfo;

use crate::rpc::server::{check_max_args, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

/// Host OS, memory, and runtime details returned by `stats.osInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OsInfoResponse {
    pub os: String,
    pub platform: String,
    #[serde(rename = "platformFamily")]
    pub platform_family: String,
    #[serde(rename = "platformVersion")]
    pub platform_version: String,
    #[serde(rename = "kernelVersion")]
    pub kernel_version: String,
    #[serde(rename = "memoryTotal")]
    pub memory_total: u64,
    #[serde(rename = "memoryFree")]
    pub memory_free: u64,
    #[serde(rename = "numCPU")]
    pub num_cpu: usize,
    #[serde(rename = "numGoroutine")]
    pub num_goroutine: usize,
}

/// Build version and git commit returned by `stats.processInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfoResponse {
    pub version: String,
    pub commit: String,
}

/// One P2P peer entry reported by `stats.networkInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    #[serde(rename = "publicKey")]
    pub public_key: String,
    pub ip: String,
    pub name: String,
}

/// P2P network status returned by `stats.networkInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInfoResponse {
    #[serde(rename = "numPeers")]
    pub num_peers: usize,
    pub peers: Vec<Peer>,
    #[serde(rename = "self")]
    pub self_node: Peer,
}

/// Extracts the host/IP portion from a peer's `RemoteAddr` (legacy `host:port` or
/// libp2p multiaddr like `/ip4/1.2.3.4/tcp/35995`).
pub fn remote_host(addr: &RemoteAddr) -> String {
    let raw = addr.to_string();
    if addr.network() == "libp2p" {
        let parts: Vec<&str> = raw.split('/').collect();
        for (i, &p) in parts.iter().enumerate() {
            if matches!(p, "ip4" | "ip6" | "dns" | "dns4" | "dns6" | "dnsaddr") {
                if let Some(&next) = parts.get(i + 1) {
                    return next.to_owned();
                }
            }
        }
        return raw;
    }
    if let Some(ip) = addr.ip() {
        return ip.to_string();
    }
    if let Ok(sock) = raw.parse::<std::net::SocketAddr>() {
        return sock.ip().to_string();
    }
    if let Some((host, _)) = raw.rsplit_once(':') {
        return host.trim_matches(['[', ']']).to_owned();
    }
    raw
}

fn p2p_peer_to_peer(peer: &Arc<dyn P2pPeer>) -> Peer {
    Peer {
        public_key: peer.id().to_string(),
        ip: remote_host(&peer.remote_addr()),
        name: peer.name().to_owned(),
    }
}

fn self_to_peer(node: &DiscoverNode) -> Peer {
    Peer {
        public_key: node.id.to_string(),
        ip: "127.0.0.1".to_owned(),
        name: "*self*".to_owned(),
    }
}

/// Wire representation of `stats.syncInfo` matching Go `protocol.SyncInfo` JSON tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncInfoWire {
    pub state: i32,
    #[serde(rename = "currentHeight")]
    pub current_height: u64,
    #[serde(rename = "targetHeight")]
    pub target_height: u64,
}

impl From<SyncInfo> for SyncInfoWire {
    fn from(info: SyncInfo) -> Self {
        Self {
            state: info.state.as_i32(),
            current_height: info.current_height,
            target_height: info.target_height,
        }
    }
}

/// Implements the `"stats"` JSON-RPC namespace.
pub struct StatsApi {
    z: Arc<dyn Zenon>,
    p2p: Option<Arc<dyn P2pServer>>,
}

impl StatsApi {
    pub fn new(z: Arc<dyn Zenon>, p2p: Option<Arc<dyn P2pServer>>) -> Self {
        Self { z, p2p }
    }

    /// `stats.osInfo`
    pub fn os_info(&self) -> OsInfoResponse {
        let mut sys = System::new();
        sys.refresh_memory();
        OsInfoResponse {
            os: std::env::consts::OS.to_owned(),
            platform: System::name().unwrap_or_default(),
            platform_family: System::distribution_id(),
            platform_version: System::os_version().unwrap_or_default(),
            kernel_version: System::kernel_version().unwrap_or_default(),
            memory_total: sys.total_memory(),
            memory_free: sys.available_memory(),
            num_cpu: std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1),
            num_goroutine: 1,
        }
    }

    /// `stats.processInfo`
    pub fn process_info(&self) -> ProcessInfoResponse {
        ProcessInfoResponse {
            version: metadata::VERSION.to_owned(),
            commit: metadata::commit_hash().to_owned(),
        }
    }

    /// `stats.networkInfo`
    pub fn network_info(&self) -> Result<NetworkInfoResponse, RpcCallError> {
        let Some(ref p2p) = self.p2p else {
            return Err(RpcCallError::default_code("p2p server is not available"));
        };
        let peers_raw = p2p.peers();
        let peers = peers_raw.iter().map(p2p_peer_to_peer).collect();
        let self_node = p2p.self_node();
        Ok(NetworkInfoResponse {
            num_peers: p2p.peer_count(),
            peers,
            self_node: self_to_peer(&self_node),
        })
    }

    /// `stats.syncInfo`
    pub fn sync_info(&self) -> SyncInfo {
        self.z.broadcaster().sync_info()
    }
}

impl RpcService for StatsApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method("osInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            Ok(serde_json::to_value(api.os_info())?)
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method("processInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            Ok(serde_json::to_value(api.process_info())?)
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method("networkInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            Ok(serde_json::to_value(api.network_info()?)?)
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method("syncInfo", move |_ctx, args| {
            check_max_args(&args, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            let wire: SyncInfoWire = api.sync_info().into();
            Ok(serde_json::to_value(wire)?)
        });
    }
}
