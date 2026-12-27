//! Node HTTP and WebSocket RPC startup/shutdown coordination (`node/rpc.go`).

use zenon_common::logs::targets;

use crate::node::errors::NodeError;
use crate::node::node::Node;
use crate::node::rpcstack::{stop_servers, HttpConfig, WsConfig};
use crate::rpc::server::Api;
use zenon_common::zinfo;

impl Node {
    /// Configures and starts the HTTP and WebSocket JSON-RPC endpoints (`Node.startRPC`).
    pub(crate) async fn start_rpc(&self, apis: &[Api]) -> Result<(), NodeError> {
        let rpc_cfg = &self.config.rpc;
        let http_enabled = rpc_cfg.enable_http && !rpc_cfg.http_host.is_empty();
        let ws_enabled = rpc_cfg.enable_ws && !rpc_cfg.ws_host.is_empty();

        if !rpc_cfg.enable_http && !rpc_cfg.http_host.is_empty() {
            zinfo!(target: targets::NODE, ignored_host = %rpc_cfg.http_host, "HTTP-RPC server disabled by configuration");
        }
        if !rpc_cfg.enable_ws && !rpc_cfg.ws_host.is_empty() {
            zinfo!(target: targets::NODE, ignored_host = %rpc_cfg.ws_host, "WS-RPC server disabled by configuration");
        }

        // Configure HTTP.
        if http_enabled {
            let config = HttpConfig {
                cors_allowed_origins: rpc_cfg.http_cors.clone(),
                vhosts: rpc_cfg.http_virtual_hosts.clone(),
                modules: rpc_cfg.endpoints.clone(),
                max_subscriptions_per_conn: rpc_cfg.max_subscriptions_per_conn.max(0) as usize,
                max_concurrent_requests: rpc_cfg.max_concurrent_http_requests.max(0) as usize,
                max_connections: rpc_cfg.max_http_connections,
            };
            self.http
                .set_listen_addr(&rpc_cfg.http_host, rpc_cfg.http_port)?;
            self.http.enable_rpc(apis, config)?;
        }

        // Configure WebSocket.
        if ws_enabled {
            let config = WsConfig {
                modules: rpc_cfg.endpoints.clone(),
                origins: rpc_cfg.ws_origins.clone(),
                max_concurrent_requests: rpc_cfg.max_concurrent_ws_requests.max(0) as usize,
                max_subscriptions_per_conn: rpc_cfg.max_subscriptions_per_conn.max(0) as usize,
                max_connections_per_ip: rpc_cfg.max_ws_connections_per_ip.max(0) as usize,
                max_connections: rpc_cfg.max_ws_connections,
            };
            self.ws.set_listen_addr(&rpc_cfg.ws_host, rpc_cfg.ws_port)?;
            self.ws.enable_ws(apis, config)?;
        }

        self.http.start().await?;
        let started = self.ws.start().await;
        if started.is_err() {
            self.http.stop().await;
        }
        started
    }

    /// Stops both HTTP and WebSocket RPC servers (`Node.stopRPC`).
    pub(crate) async fn stop_rpc(&self) {
        stop_servers(&[&self.ws, &self.http]).await;
    }
}
