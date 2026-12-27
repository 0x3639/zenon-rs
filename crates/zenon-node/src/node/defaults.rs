//! Default node configuration values and platform data directory resolution (`node/defaults.go`).

use std::env;
#[cfg(target_os = "windows")]
use std::fs;
use std::path::PathBuf;

use zenon_p2p::{
    DEFAULT_BOOTSTRAP_PEERS, DEFAULT_HTTP_PORT, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT,
    DEFAULT_MAX_PEERS, DEFAULT_MAX_PENDING_PEERS, DEFAULT_MIN_CONNECTED_PEERS, DEFAULT_MIN_PEERS,
    DEFAULT_NODE_NAME, DEFAULT_SEEDERS, DEFAULT_WS_PORT,
};

use crate::node::config::{Config, NetConfig, RPCConfig};

/// Wallet subdirectory under the data path when no wallet path is configured (`DefaultWalletDir`).
pub const DEFAULT_WALLET_DIR: &str = "wallet";

/// Default HTTP RPC bind host (`127.0.0.1`).
pub const DEFAULT_HTTP_HOST: &str = "127.0.0.1";

/// Default WebSocket RPC bind host (`127.0.0.1`).
pub const DEFAULT_WS_HOST: &str = "127.0.0.1";

/// Default per-connection subscription cap (`rpc.DefaultMaxSubscriptionsPerConn`).
pub const DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN: usize = 64;

/// Default node-wide live subscription cap (`subscribe.DefaultMaxSubscriptions`).
pub const DEFAULT_MAX_SUBSCRIPTIONS: usize = 4096;

/// Default concurrent HTTP JSON-RPC request limit (`rpc.DefaultMaxConcurrentHTTPRequests`).
pub const DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS: usize = 256;

/// Default limit of the calls that run at once on all WebSocket connections together
/// (`rpc.DefaultMaxConcurrentWSRequests`).
pub const DEFAULT_MAX_CONCURRENT_WS_REQUESTS: usize = 256;

/// Default HTTP-RPC TCP connection cap (`node.DefaultMaxHTTPConnections = 4 * 256`).
pub const DEFAULT_MAX_HTTP_CONNECTIONS: i64 = 4 * (DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS as i64);

/// Default WebSocket-RPC TCP connection cap (`node.DefaultMaxWSConnections = 1024`).
pub const DEFAULT_MAX_WS_CONNECTIONS: i64 = DEFAULT_MAX_HTTP_CONNECTIONS;

/// Returns a fresh copy of the baseline node configuration (`node.DefaultNodeConfig`).
pub fn default_node_config() -> Config {
    Config {
        data_path: default_data_dir(),
        wallet_path: String::new(),
        genesis_file: String::new(),
        name: DEFAULT_NODE_NAME.to_string(),
        log_level: "info".to_string(),
        producer: None,
        rpc: RPCConfig {
            http_port: DEFAULT_HTTP_PORT as i64,
            http_host: DEFAULT_HTTP_HOST.to_string(),
            enable_http: true,
            ws_port: DEFAULT_WS_PORT as i64,
            ws_host: DEFAULT_WS_HOST.to_string(),
            enable_ws: true,
            endpoints: Vec::new(),
            http_virtual_hosts: vec!["localhost".to_string()],
            http_cors: Vec::new(),
            ws_origins: Vec::new(),
            max_subscriptions_per_conn: DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN as i64,
            max_subscriptions: DEFAULT_MAX_SUBSCRIPTIONS as i64,
            max_ws_connections_per_ip: 0,
            max_concurrent_http_requests: DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS as i64,
            max_concurrent_ws_requests: DEFAULT_MAX_CONCURRENT_WS_REQUESTS as i64,
            max_http_connections: DEFAULT_MAX_HTTP_CONNECTIONS,
            max_ws_connections: DEFAULT_MAX_WS_CONNECTIONS,
        },
        net: NetConfig {
            listen_host: DEFAULT_LISTEN_HOST.to_string(),
            listen_port: DEFAULT_LISTEN_PORT as i64,
            p2p_backend: String::new(),
            min_peers: DEFAULT_MIN_PEERS as i64,
            min_connected_peers: DEFAULT_MIN_CONNECTED_PEERS as i64,
            max_peers: DEFAULT_MAX_PEERS as i64,
            max_pending_peers: DEFAULT_MAX_PENDING_PEERS as i64,
            seeders: DEFAULT_SEEDERS.iter().map(|s| (*s).to_string()).collect(),
            bootstrap_peers: DEFAULT_BOOTSTRAP_PEERS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            nat_port_map: false,
            peerstore_dir: None,
        },
    }
}

/// Returns the platform default data directory (`node.DefaultDataDir`):
/// - macOS: `$HOME/Library/znn`
/// - Windows: `%HOME%\AppData\Roaming\znn` if non-empty, else `%LOCALAPPDATA%\znn`
/// - Linux/other Unix: `$HOME/.znn`
pub fn default_data_dir() -> String {
    let home = home_dir();
    if !home.is_empty() {
        #[cfg(target_os = "macos")]
        {
            return PathBuf::from(&home)
                .join("Library")
                .join("znn")
                .to_string_lossy()
                .into_owned();
        }
        #[cfg(target_os = "windows")]
        {
            let fallback = PathBuf::from(&home)
                .join("AppData")
                .join("Roaming")
                .join("znn");
            let appdata = env::var("LOCALAPPDATA").unwrap_or_default();
            if appdata.is_empty() || is_non_empty_dir(&fallback) {
                return fallback.to_string_lossy().into_owned();
            }
            return PathBuf::from(appdata)
                .join("znn")
                .to_string_lossy()
                .into_owned();
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            return PathBuf::from(&home)
                .join(".znn")
                .to_string_lossy()
                .into_owned();
        }
    }
    String::new()
}

#[cfg(target_os = "windows")]
fn is_non_empty_dir(dir: &std::path::Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .and_then(|mut rd| rd.next())
        .is_some()
}

pub(crate) fn home_dir() -> String {
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            return home;
        }
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        if !profile.is_empty() {
            return profile;
        }
    }
    String::new()
}

/// Expands a leading `"~"` in `path` to the user's home directory, returning `path` unchanged
/// otherwise and `""` for an empty path (`node.ReplaceHomeVariable`).
pub fn replace_home_variable(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    if let Some(rest) = path.strip_prefix('~') {
        let rest = rest.trim_start_matches(['/', '\\']);
        let home = home_dir();
        if rest.is_empty() {
            return home;
        }
        return PathBuf::from(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    path.to_string()
}
