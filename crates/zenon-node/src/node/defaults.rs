//! Default node configuration values and platform data directory resolution (`node/defaults.go`).

use std::env;

use zenon_common::go_fs::go_filepath_join;
use zenon_p2p::{
    DEFAULT_BOOTSTRAP_PEERS, DEFAULT_HTTP_PORT, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT,
    DEFAULT_MAX_PEERS, DEFAULT_MAX_PENDING_PEERS, DEFAULT_MIN_CONNECTED_PEERS, DEFAULT_MIN_PEERS,
    DEFAULT_NODE_NAME, DEFAULT_SEEDERS, DEFAULT_WS_PORT,
};

use crate::node::config::{Config, NetConfig, RPCConfig};

/// Wallet subdirectory under the data path when no wallet path is configured (`DefaultWalletDir`).
pub const DEFAULT_WALLET_DIR: &str = "wallet";

/// Default log level.
pub const DEFAULT_LOG_LEVEL: &str = "info";

/// Default HTTP RPC bind host (`127.0.0.1`).
pub const DEFAULT_HTTP_HOST: &str = "127.0.0.1";

/// Default WebSocket RPC bind host (`127.0.0.1`).
pub const DEFAULT_WS_HOST: &str = "127.0.0.1";

/// The only name in `RPC.HTTPVirtualHosts` by default.
pub const DEFAULT_HTTP_VIRTUAL_HOST: &str = "localhost";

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
        log_level: DEFAULT_LOG_LEVEL.to_string(),
        plasma_profile: String::new(),
        shared_cache_bytes: 0,
        hot_cache_bytes: 0,
        producer: None,
        rpc: RPCConfig {
            http_port: DEFAULT_HTTP_PORT as i64,
            http_host: DEFAULT_HTTP_HOST.to_string(),
            enable_http: true,
            ws_port: DEFAULT_WS_PORT as i64,
            ws_host: DEFAULT_WS_HOST.to_string(),
            enable_ws: true,
            endpoints: Vec::new(),
            http_virtual_hosts: vec![DEFAULT_HTTP_VIRTUAL_HOST.to_string()],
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

/// Returns the platform default data directory (go-zenon-v1 `node.DefaultDataPath`):
/// - macOS: `$HOME/Library/znn`
/// - Windows: `%LOCALAPPDATA%\znn`, else `%USERPROFILE%\AppData\Local\znn`
/// - Linux/other Unix: `$HOME/.znn`
///
/// Without a home directory it is the last part of these, in the working directory.
pub fn default_data_dir() -> String {
    let local_app_data = env::var("LOCALAPPDATA").unwrap_or_default();
    default_data_dir_for(env::consts::OS, &home_dir(), &local_app_data)
}

/// go-zenon-v1 `defaultDataPathForOS`. An empty string stands for what is not set.
fn default_data_dir_for(os: &str, home: &str, local_app_data: &str) -> String {
    let (below_home, without_home) = match os {
        "macos" => ("Library/znn", "Library/znn"),
        "windows" if !local_app_data.is_empty() => return go_filepath_join(local_app_data, "znn"),
        "windows" => ("AppData/Local/znn", "znn"),
        _ => (".znn", ".znn"),
    };
    let dir = if home.is_empty() {
        without_home
    } else {
        below_home
    };
    go_filepath_join(home, dir)
}

/// Go `os.UserHomeDir`; empty where Go has an error.
pub(crate) fn home_dir() -> String {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var(variable).unwrap_or_default()
}

/// Expands `~` and a leading `~/` or `~\` to the home directory (go-zenon-v1 `node.ExpandPath`).
/// `~name` is an ordinary path, and without a home directory everything is.
pub fn expand_path(path: &str) -> String {
    expand_path_in(path, &home_dir())
}

pub(crate) fn expand_path_in(path: &str, home: &str) -> String {
    let below = path.strip_prefix("~/").or(path.strip_prefix(r"~\"));
    match below {
        _ if home.is_empty() => path.into(),
        Some(below) => go_filepath_join(home, below),
        None if path == "~" => home.into(),
        None => path.into(),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    /// Every system with and without a home directory, against the real go-zenon-v1
    /// (`tools/go-v1-config/run.sh`). Go joined the parts as on Unix, also those for Windows.
    #[cfg(unix)]
    #[test]
    fn default_data_dirs_match_go_v1() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/go_v1_default_data_paths.json"
        ))
        .unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 60);
        for case in cases {
            let field = |name: &str| case[name].as_str().unwrap();
            let os = field("os").replace("darwin", "macos");
            assert_eq!(
                default_data_dir_for(&os, field("home"), field("local_app_data")),
                field("data_path"),
                "{case}"
            );
        }
    }
}
