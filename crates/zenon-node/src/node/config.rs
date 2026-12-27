//! Node configuration, redacted [`Secret`], endpoint formatting, and subsystem config builders
//! (`node/config.go`).

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

use serde::{Serialize, Serializer};
use tokio::sync::Semaphore;
use zenon_common::go_fmt::go_quote;
use zenon_common::go_fs::{go_filepath_clean, go_filepath_join};
use zenon_common::params::PlasmaProfile;
use zenon_common::types::Address;
use zenon_p2p::{
    Net, P2pBackend, DEFAULT_NET_DIR_NAME, DEFAULT_NET_PRIVATE_KEY_FILE, DEFAULT_NODE_NAME,
    DEFAULT_PEERSTORE_DIR_NAME,
};
use zenon_wallet::{KeyPair, Manager as WalletManager};

use crate::node::defaults::{
    default_data_dir, default_node_config, expand_path_in, home_dir, DEFAULT_HTTP_HOST,
    DEFAULT_LOG_LEVEL, DEFAULT_WALLET_DIR, DEFAULT_WS_HOST,
};
use crate::node::errors::NodeError;
use crate::zenon::ZenonConfig;

/// `zenon-store` configuration scaled to the host's RAM (`StoreConfig::for_system_ram`), or the
/// default sizing when the total is unknown.
fn production_store_config() -> zenon_store::StoreConfig {
    match crate::os_info::host_info().memory_total {
        0 => zenon_store::StoreConfig::default(),
        total => zenon_store::StoreConfig::for_system_ram(total),
    }
}

/// Fixed redaction marker rendered by [`Secret`] when non-empty (`redactedMarker`).
pub const REDACTED_MARKER: &str = "[redacted]";

/// A string that redacts itself on [`fmt::Display`], [`fmt::Debug`], and JSON serialization
/// (`node.Secret`).
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    /// Creates a new [`Secret`] from a string value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the raw secret string explicitly when needed (e.g. unlocking a wallet keyfile).
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the raw secret string.
    pub fn into_inner(self) -> String {
        self.0
    }

    /// Returns `true` when the underlying secret string is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn redacted_str(&self) -> &'static str {
        if self.0.is_empty() {
            ""
        } else {
            REDACTED_MARKER
        }
    }
}

impl From<String> for Secret {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for Secret {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.redacted_str())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({:?})", self.redacted_str())
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.redacted_str())
    }
}

/// Pillar coinbase producer configuration (`node.ProducerConfig`).
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ProducerConfig {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub key_file_path: String,
    #[serde(default)]
    pub password: Secret,
}

impl fmt::Debug for ProducerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProducerConfig")
            .field("Address", &self.address)
            .field("Index", &self.index)
            .field("KeyFilePath", &self.key_file_path)
            .field("Password", &self.password)
            .finish()
    }
}

/// Public HTTP & WebSocket RPC configuration (`node.RPCConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RPCConfig {
    #[serde(rename = "EnableHTTP", default)]
    pub enable_http: bool,
    #[serde(rename = "EnableWS", default)]
    pub enable_ws: bool,

    #[serde(rename = "HTTPHost", default)]
    pub http_host: String,
    #[serde(rename = "HTTPPort", default)]
    pub http_port: i64,
    #[serde(rename = "WSHost", default)]
    pub ws_host: String,
    #[serde(rename = "WSPort", default)]
    pub ws_port: i64,

    #[serde(rename = "Endpoints", default)]
    pub endpoints: Vec<String>,

    #[serde(rename = "HTTPVirtualHosts", default)]
    pub http_virtual_hosts: Vec<String>,
    #[serde(rename = "HTTPCors", default)]
    pub http_cors: Vec<String>,
    #[serde(rename = "WSOrigins", default)]
    pub ws_origins: Vec<String>,

    #[serde(rename = "MaxSubscriptionsPerConn", default)]
    pub max_subscriptions_per_conn: i64,
    #[serde(rename = "MaxSubscriptions", default)]
    pub max_subscriptions: i64,
    #[serde(rename = "MaxWSConnectionsPerIP", default)]
    pub max_ws_connections_per_ip: i64,
    #[serde(rename = "MaxConcurrentHTTPRequests", default)]
    pub max_concurrent_http_requests: i64,
    #[serde(rename = "MaxHTTPConnections", default)]
    pub max_http_connections: i64,
    #[serde(rename = "MaxWSConnections", default)]
    pub max_ws_connections: i64,
}

impl RPCConfig {
    /// The host the HTTP server listens on. Without one it is the default host, and the server
    /// still runs (go-zenon-v1 `RPCConfig.ToServerConfig`).
    pub fn http_listen_host(&self) -> &str {
        if self.http_host.is_empty() {
            return DEFAULT_HTTP_HOST;
        }
        &self.http_host
    }

    /// [`RPCConfig::http_listen_host`] for the WebSocket server.
    pub fn ws_listen_host(&self) -> &str {
        if self.ws_host.is_empty() {
            return DEFAULT_WS_HOST;
        }
        &self.ws_host
    }
}

/// P2P networking configuration (`node.NetConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NetConfig {
    #[serde(rename = "ListenHost", default)]
    pub listen_host: String,
    #[serde(rename = "ListenPort", default)]
    pub listen_port: i64,

    #[serde(rename = "P2PBackend", default)]
    pub p2p_backend: String,

    #[serde(rename = "MinPeers", default)]
    pub min_peers: i64,
    #[serde(rename = "MinConnectedPeers", default)]
    pub min_connected_peers: i64,
    #[serde(rename = "MaxPeers", default)]
    pub max_peers: i64,
    #[serde(rename = "MaxPendingPeers", default)]
    pub max_pending_peers: i64,

    #[serde(rename = "Seeders", default)]
    pub seeders: Vec<String>,
    #[serde(rename = "BootstrapPeers", default)]
    pub bootstrap_peers: Vec<String>,
    #[serde(rename = "NATPortMap", default)]
    pub nat_port_map: bool,

    /// Directory of the peer databases: the one of the legacy backend, with the one of libp2p in
    /// `libp2p-peerstore` below it. `<DataPath>/network` when omitted; with `""` neither backend
    /// keeps its peers on disk.
    #[serde(rename = "PeerstoreDir", default)]
    pub peerstore_dir: Option<String>,
}

/// Top-level node configuration (`node.Config`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Config {
    #[serde(rename = "DataPath", default)]
    pub data_path: String,
    #[serde(rename = "WalletPath", default)]
    pub wallet_path: String,
    #[serde(rename = "GenesisFile", default)]
    pub genesis_file: String,

    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "LogLevel", default)]
    pub log_level: String,
    /// Dynamic Plasma defaults of a network other than Alphanet, as written by the operator
    /// (see [`PlasmaProfile`]).
    #[serde(
        rename = "PlasmaProfile",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub plasma_profile: String,
    /// Size of the database page cache; the default size when `0`.
    #[serde(rename = "SharedCacheBytes", default, skip_serializing_if = "is_zero")]
    pub shared_cache_bytes: i64,
    /// Size of the state cache above it, at most `SharedCacheBytes`; the default size when `0`.
    #[serde(rename = "HotCacheBytes", default, skip_serializing_if = "is_zero")]
    pub hot_cache_bytes: i64,

    #[serde(rename = "Producer", default)]
    pub producer: Option<ProducerConfig>,
    #[serde(rename = "RPC", default)]
    pub rpc: RPCConfig,
    #[serde(rename = "Net", default)]
    pub net: NetConfig,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// Alias matching Go's `node.Config` / `NodeConfig` naming.
pub type NodeConfig = Config;

impl Default for Config {
    fn default() -> Self {
        default_node_config()
    }
}

impl Config {
    /// Overlays the text of a config file, normalizes the result and checks it (go-zenon-v1
    /// `node.OverlayConfigJSON`).
    ///
    /// Keys match fields case-insensitively exactly like Go `encoding/json` (document order,
    /// last occurrence wins), nested `RPC`/`Net`/`Producer` objects are merged into the existing
    /// values, and non-pointer fields stay unchanged on JSON `null` (including
    /// `Producer.Password`). See [`crate::node::config_json`].
    pub fn apply_json_overlay(&mut self, data: &[u8]) -> Result<(), NodeError> {
        self.apply_json_overlay_in(data, &home_dir())
    }

    fn apply_json_overlay_in(&mut self, data: &[u8], home: &str) -> Result<(), NodeError> {
        let (data_path, wallet_path) = (self.data_path.clone(), self.wallet_path.clone());
        crate::node::config_json::decode_config(self, data)
            .map_err(|err| NodeError::InvalidConfigJson(err.to_string()))?;
        // A wallet directory that is still the default one moves along with the data directory.
        if self.data_path != data_path && self.wallet_path == wallet_path {
            self.wallet_path.clear();
            self.wallet_path = self.wallet_dir();
        }
        self.normalize_in(home);
        self.validate()
    }

    /// Returns the Go zero value of [`Config`] (`node.Config{}`), the target `json.Unmarshal`
    /// decodes onto when no defaults are layered underneath.
    pub fn zero() -> Self {
        Self {
            data_path: String::new(),
            wallet_path: String::new(),
            genesis_file: String::new(),
            name: String::new(),
            log_level: String::new(),
            plasma_profile: String::new(),
            shared_cache_bytes: 0,
            hot_cache_bytes: 0,
            producer: None,
            rpc: RPCConfig::default(),
            net: NetConfig::default(),
        }
    }

    /// Refuses settings no node can run with (go-zenon-v1 `Config.Validate`). An unknown `LogLevel`
    /// is none of them: it means `info`.
    pub fn validate(&self) -> Result<(), NodeError> {
        let invalid = |reason: String| Err(NodeError::InvalidConfig(reason));
        let (net, rpc) = (&self.net, &self.rpc);

        let backend = P2pBackend::from(net.p2p_backend.as_str());
        if backend.normalized().is_none() {
            let backend = go_quote(backend.as_str());
            return invalid(format!("unsupported P2PBackend {backend}"));
        }
        for (name, port) in [
            ("Net.ListenPort", net.listen_port),
            ("RPC.HTTPPort", rpc.http_port),
            ("RPC.WSPort", rpc.ws_port),
        ] {
            if u16::try_from(port).is_err() {
                return invalid(format!("invalid {name} {port}"));
            }
        }
        let peer_limits = [
            net.max_peers,
            net.max_pending_peers,
            net.min_peers,
            net.min_connected_peers,
        ];
        if peer_limits.iter().any(|&limit| limit < 0) {
            return invalid("negative peer limit".into());
        }
        if self.shared_cache_bytes < 0 || self.hot_cache_bytes < 0 {
            return invalid("negative cache size".into());
        }
        if PlasmaProfile::from_name(&self.plasma_profile).is_none() {
            let profile = go_quote(&self.plasma_profile);
            return invalid(format!(
                "unsupported PlasmaProfile {profile} (want default, flat, stress, or high)"
            ));
        }
        Ok(())
    }

    /// Expands `~` in every configured path, cleans it, and fills in the default directories, name
    /// and log level (go-zenon-v1 `Config.Normalize`). A relative path stays relative.
    ///
    /// Go does this after reading the config file, after the flags, and in `node.New`. More than
    /// once matters: `./~/a` is cleaned to `~/a`, which the next time is below the home directory.
    pub fn normalize(&mut self) {
        self.normalize_in(&home_dir());
    }

    fn normalize_in(&mut self, home: &str) {
        let normalize = |path: &mut String| {
            if !path.is_empty() {
                *path = go_filepath_clean(&expand_path_in(path, home));
            }
        };
        if self.data_path.is_empty() {
            self.data_path = default_data_dir();
        }
        normalize(&mut self.data_path);
        normalize(&mut self.wallet_path);
        self.wallet_path = self.wallet_dir();
        normalize(&mut self.genesis_file);
        if let Some(producer) = &mut self.producer {
            normalize(&mut producer.key_file_path);
        }
        if let Some(dir) = &mut self.net.peerstore_dir {
            normalize(dir);
        }
        if self.name.is_empty() {
            self.name = DEFAULT_NODE_NAME.into();
        }
        if self.log_level.is_empty() {
            self.log_level = DEFAULT_LOG_LEVEL.into();
        }
    }

    /// The configured cache sizes over the ones of this host. Like go-zenon-v1, the state cache
    /// never gets more than what is configured for the page cache.
    fn store_config(&self) -> zenon_store::StoreConfig {
        let mut store = production_store_config();
        if self.hot_cache_bytes > 0 {
            store.hot_cache_bytes = self.hot_cache_bytes as usize;
        }
        if self.shared_cache_bytes > 0 {
            store.redb_cache_bytes = self.shared_cache_bytes as usize;
            store.hot_cache_bytes = store.hot_cache_bytes.min(store.redb_cache_bytes);
        }
        store
    }

    /// Builds the [`ZenonConfig`] for the core Zenon engine (`Config.makeZenonConfig`), for a config
    /// that [`Config::validate`] accepts.
    pub fn make_zenon_config(&self) -> ZenonConfig {
        ZenonConfig {
            min_peers: slots(self.net.min_peers),
            min_connected_peers: slots(self.net.min_connected_peers),
            data_dir: PathBuf::from(&self.data_path),
            genesis_config: None,
            genesis_file: self.genesis_file.clone(),
            plasma_profile: self.plasma_profile.clone(),
            max_subscriptions: self.rpc.max_subscriptions.max(0) as usize,
            params: None,
            store_config: self.store_config(),
        }
    }

    /// Opens the producer keyfile and derives the [`KeyPair`] of `Producer.Address`, or without an
    /// address the one of `Producer.Index` (go-zenon-v1 `Node.initProducerKey`).
    pub fn parse_producer(
        &self,
        wallet_manager: &mut WalletManager,
    ) -> Result<Option<KeyPair>, NodeError> {
        let Some(ref producer) = self.producer else {
            return Ok(None);
        };

        if producer.key_file_path.is_empty() {
            return Err(NodeError::InvalidConfig(
                "Producer.KeyFilePath is required when Producer is configured".into(),
            ));
        }
        let key_store = wallet_manager
            .open(&producer.key_file_path, producer.password.expose())
            .map_err(|err| {
                NodeError::Other(format!(
                    "node: open producer keyfile {}: {err}",
                    go_quote(&producer.key_file_path)
                ))
            })?;

        let index = producer.index;
        let derive = || {
            let key_pair = key_store.derive_for_index(index);
            key_pair.map_err(|err| {
                NodeError::Other(format!("node: derive producer index {index}: {err}"))
            })
        };
        if producer.address.is_empty() {
            return derive().map(Some);
        }
        let address = Address::parse(&producer.address).map_err(|err| {
            let address = go_quote(&producer.address);
            NodeError::Other(format!("node: invalid Producer.Address {address}: {err}"))
        })?;
        let key_pair = derive()?;
        if key_pair.address == address {
            return Ok(Some(key_pair));
        }
        drop(key_pair);
        let (key_pair, _) = key_store.find_address(address).map_err(|err| {
            NodeError::Other(format!(
                "node: producer address {address} not found in keyfile: {err}"
            ))
        })?;
        Ok(Some(key_pair))
    }

    /// The wallet directory; `<DataPath>/wallet` unless configured. The default one is cleaned even
    /// where `DataPath` is not yet, because it is compared with the configured one.
    pub fn wallet_dir(&self) -> String {
        if self.wallet_path.is_empty() {
            return go_filepath_join(&self.data_path, DEFAULT_WALLET_DIR);
        }
        self.wallet_path.clone()
    }

    /// Derives the P2P networking configuration (`Config.makeNetConfig`) from a config that
    /// [`Config::validate`] accepts.
    pub fn make_net_config(&self) -> Net {
        let node_database = match &self.net.peerstore_dir {
            Some(dir) => dir.clone(),
            None => go_filepath_join(&self.data_path, DEFAULT_NET_DIR_NAME),
        };
        let peerstore_dir = if node_database.is_empty() {
            String::new()
        } else {
            go_filepath_join(&node_database, DEFAULT_PEERSTORE_DIR_NAME)
        };

        Net {
            private_key: None,
            private_key_file: go_filepath_join(&self.data_path, DEFAULT_NET_PRIVATE_KEY_FILE),
            max_peers: slots(self.net.max_peers),
            max_pending_peers: slots(self.net.max_pending_peers),
            min_peers: slots(self.net.min_peers),
            min_connected_peers: slots(self.net.min_connected_peers),
            name: self.name.clone(),
            seeders: self.net.seeders.clone(),
            bootstrap_peers: self.net.bootstrap_peers.clone(),
            nat_port_map: self.net.nat_port_map,
            peerstore_dir,
            node_database,
            p2p_backend: P2pBackend::from(self.net.p2p_backend.as_str()),
            listen_addr: self.net.listen_host.clone(),
            listen_port: self.net.listen_port as u16,
        }
    }

    /// Returns the `"host:port"` the HTTP RPC server listens on, or `""` when the host is
    /// malformed (`Config.HTTPEndpoint`).
    pub fn http_endpoint(&self) -> String {
        join_host_port(self.rpc.http_listen_host(), self.rpc.http_port).unwrap_or_default()
    }

    /// Returns the `"host:port"` the WebSocket RPC server listens on, or `""` when the host is
    /// malformed (`Config.WSEndpoint`).
    pub fn ws_endpoint(&self) -> String {
        join_host_port(self.rpc.ws_listen_host(), self.rpc.ws_port).unwrap_or_default()
    }
}

/// A configured number of peers, as far as a semaphore can count (on 32 bits less than `usize`
/// holds, which holds less than the configuration).
fn slots(limit: i64) -> usize {
    usize::try_from(limit.max(0)).map_or(Semaphore::MAX_PERMITS, |n| n.min(Semaphore::MAX_PERMITS))
}

/// Strips at most one enclosing bracket pair from a pre-bracketed IPv6 literal, rejecting
/// empty (`"[]"`), unbalanced, or nested brackets (`node.normalizeListenHost`).
pub fn normalize_listen_host(host: &str) -> Option<&str> {
    if host.is_empty() {
        return Some("");
    }
    if host.starts_with('[') {
        if !host.ends_with(']') {
            return None;
        }
        let inner = &host[1..host.len() - 1];
        if inner.is_empty() || inner.contains(['[', ']']) {
            return None;
        }
        return Some(inner);
    }
    if host.contains(['[', ']']) {
        return None;
    }
    Some(host)
}

/// Builds a `"host:port"` listen address handling IPv4, hostnames, and IPv6 literals (both raw
/// and pre-bracketed), rejecting malformed bracketed inputs (`node.joinHostPort`).
pub fn join_host_port(host: &str, port: i64) -> Result<String, NodeError> {
    let Some(normalized) = normalize_listen_host(host) else {
        return Err(NodeError::Other(format!("malformed listen host {host:?}")));
    };
    if normalized.contains(':') || normalized.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6()) {
        Ok(format!("[{normalized}]:{port}"))
    } else {
        Ok(format!("{normalized}:{port}"))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::collections::BTreeMap;
    use std::net::ToSocketAddrs;
    use std::path::Path;

    #[cfg(unix)]
    use serde_json::Value;

    use super::*;

    const SENTINEL: &str = "sentinel-producer-password-7f3a";

    fn producer_config() -> Config {
        let mut cfg = default_node_config();
        cfg.producer = Some(ProducerConfig {
            address: "z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7".into(),
            index: 3,
            key_file_path: "/keys/producer".into(),
            password: Secret::from(SENTINEL),
        });
        cfg
    }

    /// go-zenon-v1 `EffectivePeerstoreDir` and `EffectiveLibp2pPeerstoreDir`: `PeerstoreDir` holds
    /// the databases of both backends. (In go-zenon it was the one of libp2p itself.)
    #[test]
    fn test_make_net_config_peerstore_dir_resolution() {
        for (peerstore_dir, node_db, peer_db) in [
            (None, "/data/network", "/data/network/libp2p-peerstore"),
            (Some(""), "", ""),
            (Some("/peers"), "/peers", "/peers/libp2p-peerstore"),
        ] {
            let mut c = default_node_config();
            c.data_path = "/data".into();
            c.net.peerstore_dir = peerstore_dir.map(Into::into);
            let net = c.make_net_config();
            let got = (Path::new(&net.node_database), Path::new(&net.peerstore_dir));
            assert_eq!(got, (Path::new(node_db), Path::new(peer_db)));
        }
    }

    /// Other nodes see `Name` as it is configured. (go-zenon puts its version before it.)
    #[test]
    fn peers_are_told_the_configured_name() {
        let mut c = default_node_config();
        assert_eq!(c.make_net_config().name, "znn-node");
        c.name = "v1.2 pillar".into();
        assert_eq!(c.make_net_config().name, "v1.2 pillar");
    }

    /// Every path of the config, against what the real go-zenon-v1 makes of it
    /// (`tools/go-v1-config/run.sh`).
    #[cfg(unix)]
    #[test]
    fn paths_are_normalized_like_go_v1() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/go_v1_config_paths.json"))
                .unwrap();
        let normalized = |path: &str, home: &str| {
            let mut cfg = Config::zero();
            cfg.data_path = if path.is_empty() { "d/" } else { path }.into();
            cfg.wallet_path = path.into();
            cfg.genesis_file = path.into();
            cfg.net.peerstore_dir = Some(path.into());
            cfg.producer = Some(ProducerConfig {
                key_file_path: path.into(),
                ..ProducerConfig::default()
            });
            cfg.normalize_in(home);
            let net = cfg.make_net_config();
            let mut defaults = Config::zero();
            defaults.data_path = if path.is_empty() { "d/" } else { path }.into();
            defaults.normalize_in(home);
            let default_net = defaults.make_net_config();
            serde_json::json!({
                "path": path,
                "expanded": expand_path_in(path, home),
                "data_path": cfg.data_path,
                "wallet_path": cfg.wallet_path,
                "genesis_file": cfg.genesis_file,
                "key_file_path": cfg.producer.unwrap().key_file_path,
                "peerstore_dir": cfg.net.peerstore_dir,
                "node_db_dir": net.node_database,
                "peer_db_dir": net.peerstore_dir,
                "defaults": {
                    "wallet_path": defaults.wallet_path,
                    "node_db_dir": default_net.node_database,
                    "peer_db_dir": default_net.peerstore_dir,
                    "network_key": default_net.private_key_file,
                },
            })
        };
        let home = fixture["home"].as_str().unwrap();
        for (section, home) in [("paths", home), ("no_home", "")] {
            let cases = fixture[section].as_array().unwrap();
            assert_eq!(cases.len(), 25, "{section}");
            for case in cases {
                let path = case["path"].as_str().unwrap();
                assert_eq!(normalized(path, home), *case, "{section}");
            }
        }
        assert_eq!(normalized("", home), fixture["unset"]);
    }

    /// go-zenon-v1 `resolvePebbleSizing`: `0` is the default size, and the hot cache is not larger
    /// than the shared one.
    #[test]
    fn cache_sizes_reach_the_store() {
        let sizes = |shared, hot| {
            let mut cfg = default_node_config();
            cfg.shared_cache_bytes = shared;
            cfg.hot_cache_bytes = hot;
            let store = cfg.make_zenon_config().store_config;
            (store.redb_cache_bytes, store.hot_cache_bytes)
        };
        let (shared, hot) = sizes(0, 0);
        assert_eq!(
            (shared, hot),
            (
                production_store_config().redb_cache_bytes,
                production_store_config().hot_cache_bytes
            )
        );
        assert_eq!(sizes(9000, 0), (9000, 9000));
        assert_eq!(sizes(9000, 700), (9000, 700));
        assert_eq!(sizes(9000, 9001), (9000, 9000));
        assert_eq!(sizes(0, 700), (shared, 700));
    }

    /// The settings of `cfg` by the path that `go_v1_config_overlay.json` has for them.
    #[cfg(unix)]
    fn settings(cfg: &Config) -> BTreeMap<String, Value> {
        fn walk(path: &str, value: Value, out: &mut BTreeMap<String, Value>) {
            match value {
                Value::Object(section) => {
                    for (key, value) in section {
                        walk(&format!("{path}.{key}"), value, out);
                    }
                }
                value => {
                    out.insert(path.into(), value);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk("Config", serde_json::to_value(cfg).unwrap(), &mut out);
        if let Some(producer) = &cfg.producer {
            let password = producer.password.expose().into();
            out.insert("Config.Producer.Password".into(), password);
        }
        let hosts = out.remove("Config.RPC.HTTPVirtualHosts").unwrap();
        out.insert("HTTPVirtualHosts".into(), hosts);
        if cfg.net.peerstore_dir.is_none() {
            out.remove("Config.Net.PeerstoreDir");
        }
        out.insert("HTTPHost".into(), cfg.rpc.http_listen_host().into());
        out.insert("WSHost".into(), cfg.rpc.ws_listen_host().into());
        out
    }

    /// Every config file of the fixture, against what the real go-zenon-v1 makes of it
    /// (`tools/go-v1-config/run.sh`).
    #[cfg(unix)]
    #[test]
    fn config_files_are_read_like_go_v1() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/go_v1_config_overlay.json"
        ))
        .unwrap();
        let home = fixture["home"].as_str().unwrap();
        let mut base = default_node_config();
        base.data_path = "/base".into();
        base.wallet_path = "/base/wallet".into();

        let go_settings = |changed: Option<&Value>| {
            let mut settings: BTreeMap<String, Value> =
                serde_json::from_value(fixture["base"].clone()).unwrap();
            if let Some(changed) = changed {
                settings.extend(changed.as_object().unwrap().clone());
            }
            // Not a setting here.
            settings.remove("Config.RPC.MaxConcurrentWSRequests");
            // The server's list says more: it has the default one in place of null.
            settings.remove("Config.RPC.HTTPVirtualHosts");
            if settings.contains_key("Config.Producer.Address") {
                settings.remove("Config.Producer");
            }
            for (path, value) in &mut settings {
                // A list that is not set is null in Go and empty here.
                if value.is_null() && path != "Config.Producer" {
                    *value = Value::Array(Vec::new());
                }
            }
            settings
        };
        assert_eq!(settings(&base), go_settings(None));

        let files = fixture["files"].as_array().unwrap();
        assert_eq!(files.len(), 574);
        for file in files {
            let raw = match &file["hex"] {
                Value::String(hex) => zenon_common::encoding::hex::decode_hex(hex).unwrap(),
                _ => file["json"].as_str().unwrap_or_default().into(),
            };
            let mut cfg = base.clone();
            let error = cfg.apply_json_overlay_in(&raw, home).err();
            let error = error.map(|err| Value::from(err.to_string()));
            assert_eq!(error.as_ref(), file.get("error"), "{file}");
            if error.is_none() {
                assert_eq!(settings(&cfg), go_settings(file.get("is")), "{file}");
            }
        }
    }

    /// Port of Go `TestConfigClone` (`node/config_test.go:59-119`).
    #[test]
    fn test_config_clone() {
        let original = Config {
            data_path: "/data".into(),
            name: "test".into(),
            producer: Some(ProducerConfig {
                address: "z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq".into(),
                index: 0,
                key_file_path: "/key".into(),
                password: Secret::from("pw"),
            }),
            rpc: RPCConfig {
                endpoints: vec!["ledger".into(), "stats".into()],
                http_virtual_hosts: vec!["localhost".into()],
                http_cors: vec!["*".into()],
                ws_origins: vec!["http://localhost".into()],
                ..RPCConfig::default()
            },
            net: NetConfig {
                seeders: vec!["enode://a".into(), "enode://b".into()],
                bootstrap_peers: vec!["/ip4/1.2.3.4/tcp/4001".into()],
                peerstore_dir: Some("/peerstore".into()),
                ..NetConfig::default()
            },
            ..default_node_config()
        };

        let mut clone = original.clone();
        clone.rpc.endpoints[0] = "MUTATED".into();
        clone.rpc.http_virtual_hosts[0] = "MUTATED".into();
        clone.rpc.http_cors[0] = "MUTATED".into();
        clone.rpc.ws_origins[0] = "MUTATED".into();
        clone.net.seeders[0] = "MUTATED".into();
        clone.net.bootstrap_peers[0] = "MUTATED".into();
        clone.net.peerstore_dir = Some("MUTATED".into());
        clone.producer.as_mut().unwrap().address = "MUTATED".into();

        assert_eq!(original.rpc.endpoints[0], "ledger");
        assert_eq!(original.rpc.http_virtual_hosts[0], "localhost");
        assert_eq!(original.rpc.http_cors[0], "*");
        assert_eq!(original.rpc.ws_origins[0], "http://localhost");
        assert_eq!(original.net.seeders[0], "enode://a");
        assert_eq!(original.net.bootstrap_peers[0], "/ip4/1.2.3.4/tcp/4001");
        assert_eq!(original.net.peerstore_dir.as_deref(), Some("/peerstore"));
        assert_eq!(
            original.producer.as_ref().unwrap().address,
            "z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"
        );
    }

    /// Port of Go `TestConfigClone_NilSlices` (`node/config_test.go:121-138`).
    #[test]
    fn test_config_clone_nil_slices() {
        let original = Config::zero();
        let clone = original.clone();
        assert!(clone.producer.is_none());
        assert!(clone.net.peerstore_dir.is_none());
        assert!(clone.rpc.endpoints.is_empty());
        assert!(clone.rpc.http_virtual_hosts.is_empty());
        assert!(clone.rpc.http_cors.is_empty());
        assert!(clone.rpc.ws_origins.is_empty());
        assert!(clone.net.seeders.is_empty());
        assert!(clone.net.bootstrap_peers.is_empty());
    }

    /// Port of Go `TestJSONOverlayDoesNotMutateDefaults` (`node/config_test.go:145-183`).
    #[test]
    fn test_json_overlay_does_not_mutate_defaults() {
        let defaults_before = default_node_config();
        let default_vhosts = defaults_before.rpc.http_virtual_hosts.clone();
        let default_cors = defaults_before.rpc.http_cors.clone();
        let default_ws_origins = defaults_before.rpc.ws_origins.clone();
        let default_seeders = defaults_before.net.seeders.clone();

        let overlay = br#"{
            "Name": "overlay-node",
            "RPC": {
                "HTTPVirtualHosts": ["example.com"],
                "HTTPCors": ["https://wallet.example"],
                "WSOrigins": ["https://ws.example"]
            },
            "Net": {"Seeders": ["enode://1.2.3.4:35995"]}
        }"#;
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(overlay).expect("valid overlay");
        assert_eq!(cfg.name, "overlay-node");
        assert_eq!(cfg.rpc.http_virtual_hosts, vec!["example.com"]);
        assert_eq!(cfg.rpc.http_cors, vec!["https://wallet.example"]);
        assert_eq!(cfg.rpc.ws_origins, vec!["https://ws.example"]);
        assert_eq!(cfg.net.seeders, vec!["enode://1.2.3.4:35995"]);

        let defaults_after = default_node_config();
        assert_eq!(defaults_after, defaults_before);
        assert_eq!(defaults_after.rpc.http_virtual_hosts, default_vhosts);
        assert_eq!(defaults_after.rpc.http_cors, default_cors);
        assert_eq!(defaults_after.rpc.ws_origins, default_ws_origins);
        assert_eq!(defaults_after.net.seeders, default_seeders);
    }

    /// Port of Go `TestRejectedJSONOverlayLeavesDefaultsUnchanged` (`node/config_test.go:185-225`).
    #[test]
    fn test_rejected_json_overlay_leaves_defaults_unchanged() {
        let defaults_before = default_node_config();

        // Malformed JSON rejected.
        let mut cfg = default_node_config();
        assert!(cfg.apply_json_overlay(br#"{"Name":"#).is_err());
        assert_eq!(default_node_config(), defaults_before);

        // Type mismatch rejected after applying earlier fields.
        let mut cfg2 = default_node_config();
        let bad = br#"{"Net": {"Seeders": ["valid-seeder"]}, "RPC": {"HTTPPort": "not-a-number"}}"#;
        assert!(cfg2.apply_json_overlay(bad).is_err());
        assert_eq!(cfg2.net.seeders, vec!["valid-seeder"]);
        assert_eq!(default_node_config(), defaults_before);
    }

    /// Port of Go `TestConfigClone_RejectedOverlayLeavesDefaultsUnchanged`
    /// (`node/config_test.go:227-259`).
    #[test]
    fn test_config_clone_rejected_overlay_leaves_defaults_unchanged() {
        let defaults_before = default_node_config();
        let original_seeders = defaults_before.net.seeders.clone();
        let original_vhosts = defaults_before.rpc.http_virtual_hosts.clone();

        let mut cloned = defaults_before.clone();
        let bad = br#"{
            "Net": {"Seeders": ["mutated-seeder"]},
            "RPC": {"HTTPVirtualHosts": ["mutated.example"], "HTTPPort": "bad"}
        }"#;
        let err = cloned.apply_json_overlay(bad);
        assert!(err.is_err(), "type-mismatched overlay must fail");
        assert_eq!(cloned.net.seeders, vec!["mutated-seeder"]);
        assert_eq!(cloned.rpc.http_virtual_hosts, vec!["mutated.example"]);

        assert_eq!(defaults_before.net.seeders, original_seeders);
        assert_eq!(defaults_before.rpc.http_virtual_hosts, original_vhosts);
        let fresh = default_node_config();
        assert_eq!(fresh, defaults_before);
        assert_eq!(fresh.net.seeders, original_seeders);
        assert_eq!(fresh.rpc.http_virtual_hosts, original_vhosts);
    }

    /// Port of Go `TestProducerPasswordIsRedactedWhenFormatted` (`node/secret_test.go:27-76`).
    #[test]
    fn test_producer_password_is_redacted_when_formatted() {
        let cfg = producer_config();
        let prod = cfg.producer.as_ref().unwrap();
        let cases = [
            ("Display Secret", format!("{}", prod.password)),
            ("Debug Secret", format!("{:?}", prod.password)),
            ("Pretty Debug Secret", format!("{:#?}", prod.password)),
            ("Debug ProducerConfig", format!("{:?}", prod)),
            ("Pretty Debug ProducerConfig", format!("{:#?}", prod)),
            ("Debug Config", format!("{:?}", cfg)),
            ("Pretty Debug Config", format!("{:#?}", cfg)),
            (
                "Debug Option<ProducerConfig>",
                format!("{:?}", cfg.producer),
            ),
        ];
        for (label, out) in &cases {
            assert!(!out.contains(SENTINEL), "{label}: password leaked in {out}");
            assert!(
                out.contains(REDACTED_MARKER),
                "{label}: expected redaction marker in {out}"
            );
        }
        assert!(cases[3].1.contains("/keys/producer"));
        assert!(cases[3].1.contains(&prod.address));
        assert!(cases[5].1.contains("znn-node"));
        assert_eq!(format!("{}", prod.password), REDACTED_MARKER);
        assert_eq!(
            format!("{:?}", prod.password),
            format!("Secret({REDACTED_MARKER:?})")
        );
        assert_eq!(format!("{}", Secret::default()), "");
        assert_eq!(format!("{:?}", Secret::default()), "Secret(\"\")");
        assert_eq!(prod.password.expose(), SENTINEL);
    }

    /// Port of Go `TestProducerPasswordJSON` (`node/secret_test.go:78-119`).
    #[test]
    fn test_producer_password_json() {
        let cfg = producer_config();
        let compact = serde_json::to_string(&cfg).expect("marshal");
        let pretty = serde_json::to_string_pretty(&cfg).expect("marshal pretty");
        assert!(!compact.contains(SENTINEL));
        assert!(!pretty.contains(SENTINEL));
        assert!(compact.contains("\"/keys/producer\""));
        assert!(compact.contains(REDACTED_MARKER));

        let raw_in = format!(
            r#"{{"Producer":{{"Address":"a","KeyFilePath":"k","Password":"{SENTINEL}"}}}}"#
        );
        let mut parsed = default_node_config();
        parsed.apply_json_overlay(raw_in.as_bytes()).unwrap();
        assert_eq!(
            parsed.producer.as_ref().unwrap().password.expose(),
            SENTINEL
        );

        let empty = Config {
            producer: Some(ProducerConfig::default()),
            ..default_node_config()
        };
        let empty_json = serde_json::to_string(&empty).expect("marshal empty");
        assert!(empty_json.contains(r#""Password":"""#));
    }

    /// Port of Go `TestSecretDecodesLikeAPlainString` (`node/secret_test.go:121-189`).
    #[test]
    fn test_secret_decodes_like_a_plain_string() {
        // JSON null in overlay leaves configured password unchanged.
        let mut cfg_null = producer_config();
        cfg_null
            .apply_json_overlay(br#"{"Producer":{"Address":"other","Password":null}}"#)
            .expect("null overlay");
        assert_eq!(cfg_null.producer.as_ref().unwrap().address, "other");
        assert_eq!(
            cfg_null.producer.as_ref().unwrap().password.expose(),
            SENTINEL
        );

        // Duplicate keys: last wins.
        let mut cfg_dup = default_node_config();
        cfg_dup
            .apply_json_overlay(br#"{"Producer":{"Password":"first","Password":"second"}}"#)
            .expect("dup overlay");
        assert_eq!(
            cfg_dup.producer.as_ref().unwrap().password.expose(),
            "second"
        );

        // Non-string password rejected.
        let mut cfg_bad = producer_config();
        for bad in [
            br#"{"Producer":{"Password":12}}"#.as_slice(),
            br#"{"Producer":{"Password":true}}"#.as_slice(),
            br#"{"Producer":{"Password":{}}}"#.as_slice(),
            br#"{"Producer":{"Password":[]}}"#.as_slice(),
        ] {
            assert!(cfg_bad.apply_json_overlay(bad).is_err());
        }
    }

    /// Port of Go `TestSecretVerbsFmtRejectsBeforeMethods` (`node/secret_test.go:191-214`).
    #[test]
    fn test_secret_verbs_fmt_rejects_before_methods() {
        // Rust's Display/Debug impls never expose the raw secret under any formatting width/flag.
        let s = Secret::from(SENTINEL);
        let outputs = [
            ("plain", format!("{s}")),
            ("debug", format!("{s:?}")),
            ("pretty-debug", format!("{s:#?}")),
            ("right-pad", format!("{s:>20}")),
            ("left-pad", format!("{s:<20}")),
            ("center-pad", format!("{s:^20}")),
            ("truncated", format!("{s:.5}")),
        ];
        for (verb, out) in &outputs {
            assert!(!out.contains(SENTINEL), "{verb}: secret leaked in {out}");
        }
        assert_eq!(outputs[0].1, REDACTED_MARKER);
        assert_eq!(outputs[1].1, format!("Secret({REDACTED_MARKER:?})"));
        assert_eq!(outputs[3].1.trim(), REDACTED_MARKER);
        assert_eq!(outputs[4].1.trim(), REDACTED_MARKER);
        assert_eq!(outputs[5].1.trim(), REDACTED_MARKER);
        assert_eq!(outputs[6].1, REDACTED_MARKER);
    }

    /// Port of Go `TestSecretAsJSONMapKeyIsWrittenAsIs` (`node/secret_test.go:216-247`).
    #[test]
    fn test_secret_as_json_map_key_is_written_as_is() {
        // In Rust, Secret implements Serialize by emitting REDACTED_MARKER for non-empty values
        // (and empty string for empty), so even when used in a map value or key it never leaks.
        let mut map = std::collections::BTreeMap::new();
        map.insert("k", Secret::from(SENTINEL));
        let json = serde_json::to_string(&map).expect("marshal map");
        assert!(!json.contains(SENTINEL));
        assert!(json.contains(REDACTED_MARKER));
    }

    /// Port of Go `TestSecretEscapedAndNonASCII` (`node/secret_test.go:249-297`).
    #[test]
    fn test_secret_escaped_and_non_ascii() {
        for pw in [
            "pa\"ss\\word",
            "tab\there\nnewline",
            "<b>&amp;</b>",
            "wörd-passwørd-пароль-密码",
            "emoji-\u{1F511}-key",
            "line\u{2028}sep\u{2029}",
            "nul\0byte",
        ] {
            let input = serde_json::json!({"Producer": {"Password": pw}});
            let raw = serde_json::to_vec(&input).unwrap();
            let mut c = default_node_config();
            c.apply_json_overlay(&raw).unwrap();
            assert_eq!(c.producer.as_ref().unwrap().password.expose(), pw);
            let marshaled = serde_json::to_string(&c).unwrap();
            assert!(marshaled.contains(REDACTED_MARKER));
            assert!(!marshaled.contains(pw));
            let dbg = format!("{c:?}");
            assert!(!dbg.contains(pw));
        }
    }

    /// Port of Go `TestSecretEncodedFormDecodesToMarker` (`node/secret_test.go:299-320`).
    #[test]
    fn test_secret_encoded_form_decodes_to_marker() {
        let cfg = producer_config();
        let pretty = serde_json::to_string_pretty(&cfg).expect("marshal pretty");
        let mut decoded_from_redacted = default_node_config();
        decoded_from_redacted
            .apply_json_overlay(pretty.as_bytes())
            .unwrap();
        assert_eq!(
            decoded_from_redacted
                .producer
                .as_ref()
                .unwrap()
                .password
                .expose(),
            REDACTED_MARKER
        );
    }

    /// Port of Go `TestHTTPEndpoint_JoinHostPort` (`node/endpoint_test.go:10-33`).
    #[test]
    fn test_http_endpoint_join_host_port() {
        let http_cases = [
            ("127.0.0.1", 35997, "127.0.0.1:35997"),
            ("0.0.0.0", 35997, "0.0.0.0:35997"),
            ("localhost", 35997, "localhost:35997"),
            ("::1", 35997, "[::1]:35997"),
            ("::", 35997, "[::]:35997"),
            ("[::1]", 35997, "[::1]:35997"),
            ("[::]", 35997, "[::]:35997"),
        ];
        for (host, port, want) in http_cases {
            let mut c = default_node_config();
            c.rpc.http_host = host.into();
            c.rpc.http_port = port;
            assert_eq!(c.http_endpoint(), want);
            if host != "localhost" {
                assert!(want.to_socket_addrs().is_ok(), "invalid addr {want}");
            }
        }
    }

    /// Port of Go `TestWSEndpoint_JoinHostPort` (`node/endpoint_test.go:35-56`).
    #[test]
    fn test_ws_endpoint_join_host_port() {
        for (host, port, want) in [
            ("127.0.0.1", 35997, "127.0.0.1:35997"),
            ("::1", 35997, "[::1]:35997"),
            ("[::1]", 35997, "[::1]:35997"),
        ] {
            let mut c = default_node_config();
            c.rpc.ws_host = host.into();
            c.rpc.ws_port = port;
            assert_eq!(c.ws_endpoint(), want);
        }
    }

    /// Port of Go `TestJoinHostPort_MalformedBrackets` (`node/endpoint_test.go:58-73`).
    #[test]
    fn test_join_host_port_malformed_brackets() {
        let cases = [
            ("double-nested brackets", "[[]]", 35997),
            ("only open bracket", "[[", 35997),
            ("only close bracket", "]]", 35997),
            ("nested IPv6 wildcard", "[[::]]", 35997),
            ("unclosed IPv6 wildcard", "[::", 35997),
            ("truncated IPv4 wildcard", "[0.0.0.0", 35997),
            ("trailing bracket on IPv4 wildcard", "0.0.0.0]", 35997),
            ("empty brackets", "[]", 35997),
        ];
        for (name, host, port) in cases {
            assert!(
                normalize_listen_host(host).is_none(),
                "{name}: normalize_listen_host({host:?}) should reject"
            );
            let res = join_host_port(host, port);
            assert!(
                res.is_err(),
                "{name}: join_host_port({host:?}, {port}) unexpectedly returned {res:?}"
            );
            let err_msg = res.unwrap_err().to_string();
            assert!(
                !err_msg.is_empty(),
                "{name}: error message must be non-empty"
            );
        }
    }

    /// Port of Go `TestNormalizeListenHost` (`node/endpoint_test.go:108-131`).
    #[test]
    fn test_normalize_listen_host() {
        let rejected = [
            "[]", "[[]]", "[[::]]", "[", "]]", "[[", "[::", "[0.0.0.0", "0.0.0.0]",
        ];
        for host in rejected {
            let got = normalize_listen_host(host);
            assert!(
                got.is_none(),
                "normalize_listen_host({host:?}) = {got:?}, want None"
            );
        }

        let accepted = [
            ("", ""),
            ("127.0.0.1", "127.0.0.1"),
            ("localhost", "localhost"),
            ("::1", "::1"),
            ("[::1]", "::1"),
            ("::", "::"),
            ("[::]", "::"),
            ("0.0.0.0", "0.0.0.0"),
        ];
        for (host, want) in accepted {
            let got = normalize_listen_host(host);
            assert!(
                got.is_some(),
                "normalize_listen_host({host:?}) rejected, want Some({want:?})"
            );
            assert_eq!(
                got.unwrap(),
                want,
                "normalize_listen_host({host:?}) mismatch"
            );
        }
    }
}
