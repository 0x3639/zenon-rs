//! Full Zenon node shell, configuration, file locking, and HTTP/WS RPC stack (`node/`).

pub mod config;
pub(crate) mod config_json;
pub mod defaults;
pub mod errors;
#[allow(clippy::module_inception)]
pub mod node;
pub mod rpc;
pub mod rpc_exposure;
pub mod rpcstack;

#[cfg(test)]
mod tests;

pub use config::{
    join_host_port, normalize_listen_host, Config, NetConfig, NodeConfig, ProducerConfig,
    RPCConfig, Secret, REDACTED_MARKER,
};
pub use defaults::{
    default_data_dir, default_node_config, replace_home_variable, DEFAULT_HTTP_HOST,
    DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS, DEFAULT_MAX_HTTP_CONNECTIONS, DEFAULT_MAX_SUBSCRIPTIONS,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, DEFAULT_MAX_WS_CONNECTIONS, DEFAULT_WALLET_DIR,
    DEFAULT_WS_HOST,
};
pub use errors::{convert_dir_lock_error, convert_file_lock_error, NodeError};
pub use node::Node;
pub use rpc_exposure::{
    compute_rpc_exposure_warnings, cors_pattern_wildcards_host, ListenerExposure,
    RpcExposureWarning,
};
pub use rpcstack::{
    check_module_availability, check_path, check_timeouts, effective_max_connections,
    effective_max_http_connections, effective_max_ws_connections, register_apis_from_whitelist,
    validate_prefix, ws_remote_ip, CorsPolicy, HttpConfig, HttpRpcHandler, HttpServer, VHostPolicy,
    WsConfig, WsConnLimiter, WsRpcHandler, DEFAULT_SHUTDOWN_TIMEOUT,
};
