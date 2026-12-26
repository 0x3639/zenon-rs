//! `"stats"` JSON-RPC namespace (`rpc/api/stats.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zenon_common::metadata;
use zenon_p2p::{Peer as P2pPeer, RemoteAddr, Server as P2pServer};
use zenon_protocol::SyncInfo;

use crate::rpc::server::{decode_params, RpcService, ServiceBuilder};
use crate::rpc::transport::url::split_host_port;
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

/// The host in the address of a peer: the first of a multiaddr, or that of a `host:port`. Any
/// other text is returned as it is.
pub fn remote_host(addr: &RemoteAddr) -> String {
    if let RemoteAddr::Tcp(socket) = addr {
        return socket.ip().to_canonical().to_string();
    }
    let text = addr.to_string();
    if text.starts_with('/') {
        let mut parts = text.split('/');
        while let Some(part) = parts.next() {
            if matches!(part, "ip4" | "ip6" | "dns" | "dns4" | "dns6" | "dnsaddr") {
                if let Some(host) = parts.next() {
                    return host.to_owned();
                }
            }
        }
    }
    match split_host_port(&text) {
        Some((host, _)) => host.to_owned(),
        None => text,
    }
}

fn p2p_peer_to_peer(peer: &Arc<dyn P2pPeer>) -> Peer {
    Peer {
        public_key: peer.id().to_string(),
        ip: remote_host(&peer.remote_addr()),
        name: peer.name().to_owned(),
    }
}

fn self_to_peer(public_key: String) -> Peer {
    Peer {
        public_key,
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

    /// `stats.osInfo`: static host facts cached once per process plus a `memoryFree` sample at
    /// most `MEMORY_FREE_TTL` old; any query runs on the blocking pool, never on this task.
    pub async fn os_info() -> OsInfoResponse {
        let host = crate::os_info::host_info_async().await;
        let memory_free = crate::os_info::memory_free().await;
        OsInfoResponse {
            os: host.os.clone(),
            platform: host.platform.clone(),
            platform_family: host.platform_family.clone(),
            platform_version: host.platform_version.clone(),
            kernel_version: host.kernel_version.clone(),
            memory_total: host.memory_total,
            memory_free,
            num_cpu: host.num_cpu,
            num_goroutine: crate::os_info::num_tasks(),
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
    pub fn network_info(&self) -> NetworkInfoResponse {
        let peers: Vec<Peer> = self
            .p2p
            .iter()
            .flat_map(|p2p| p2p.peers())
            .map(|peer| p2p_peer_to_peer(&peer))
            .collect();
        let id = self.p2p.as_ref().map(|p2p| p2p.self_node().id.to_string());
        NetworkInfoResponse {
            num_peers: peers.len(),
            peers,
            self_node: self_to_peer(id.unwrap_or_default()),
        }
    }

    /// `stats.syncInfo`
    pub fn sync_info(&self) -> SyncInfo {
        self.z.broadcaster().sync_info()
    }
}

impl RpcService for StatsApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method_async("osInfo", move |_ctx, params| async move {
            decode_params(&params, 0, 0)?;
            Ok(StatsApi::os_info().await)
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method_inline("processInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            Ok(api.process_info())
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method_inline("networkInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            Ok(api.network_info())
        });

        let z = Arc::clone(&self.z);
        let p2p = self.p2p.clone();
        builder.method_inline("syncInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            let api = StatsApi::new(Arc::clone(&z), p2p.clone());
            let wire: SyncInfoWire = api.sync_info().into();
            Ok(wire)
        });
    }
}
