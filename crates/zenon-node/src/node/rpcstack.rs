//! HTTP and WebSocket JSON-RPC server stack: virtual hosts, paths, CORS and admission as
//! go-zenon-v1's `HTTPServer` has them, TCP connection caps, and per-IP WebSocket limiting.
//!
//! Runs on the crate's pure-`tokio` HTTP/1.1 + RFC 6455 transport (`crate::rpc::transport`).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::{zdebug, zinfo, zwarn};

use crate::node::config::join_host_port;
use crate::node::defaults::{DEFAULT_MAX_HTTP_CONNECTIONS, DEFAULT_MAX_WS_CONNECTIONS};
use crate::node::errors::NodeError;
use crate::node::rpc_exposure::ListenerExposure;
use crate::rpc::server::http::{
    admit_http, content_length, first_value, http_error, serve_admitted_http,
};
use crate::rpc::server::{
    answer_websocket_request, Api, CallThreads, HttpTimeouts, Server, WsOriginValidator,
    DEFAULT_HTTP_TIMEOUTS, MAX_REQUEST_CONTENT_LENGTH,
};
use crate::rpc::transport::conn::{
    serve_connection, ConnConfig, ConnInfo, ConnTracker, Handler, RequestHead,
    DEFAULT_MAX_HEADER_BYTES,
};
use crate::rpc::transport::http::{
    header, BoxFuture, HeaderMap, HeaderValue, Method, Request, Response, ResponseGuard,
    StatusCode, Uri,
};
use crate::rpc::transport::letter_case::equal_fold;
use crate::rpc::transport::text::{text_of, trim_space};
use crate::rpc::transport::url::split_host_port;

/// How long an HTTP server waits on `stop()` for in-flight requests to finish before
/// closing open connections (`node.defaultShutdownTimeout`).
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// JSON-RPC over HTTP server configuration (`node.httpConfig`).
#[derive(Clone, Debug, Default)]
pub struct HttpConfig {
    pub modules: Vec<String>,
    pub cors_allowed_origins: Vec<String>,
    pub vhosts: Vec<String>,
    pub max_subscriptions_per_conn: usize,
    /// Bounds concurrent JSON-RPC requests served over HTTP; `0` selects the server default.
    pub max_concurrent_requests: usize,
    /// Bounds TCP connections held open by the listener (including WS on a shared port).
    /// `0` selects `DEFAULT_MAX_HTTP_CONNECTIONS`; a negative value removes the cap.
    pub max_connections: i64,
}

/// JSON-RPC over WebSocket server configuration (`node.wsConfig`).
#[derive(Clone, Debug, Default)]
pub struct WsConfig {
    pub origins: Vec<String>,
    pub modules: Vec<String>,
    pub max_subscriptions_per_conn: usize,
    /// Bounds the calls that run at once on all connections together; `0` selects the server
    /// default.
    pub max_concurrent_requests: usize,
    /// Bounds concurrent WebSocket connections per remote IP. `0` disables the per-IP cap.
    pub max_connections_per_ip: usize,
    /// Bounds TCP connections on a WebSocket-only listener. `0` selects
    /// `DEFAULT_MAX_WS_CONNECTIONS`; negative removes the cap. Ignored on a shared HTTP port.
    pub max_connections: i64,
}

/// Maps a configured connection cap to the effective listener cap:
/// `0` selects `default_cap`, negative removes the cap (`0`), positive is used as-is.
pub fn effective_max_connections(n: i64, default_cap: usize) -> usize {
    match n.cmp(&0) {
        std::cmp::Ordering::Equal => default_cap,
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Greater => n as usize,
    }
}

/// Maps `RPCConfig::max_http_connections` to the effective HTTP listener cap.
pub fn effective_max_http_connections(n: i64) -> usize {
    effective_max_connections(n, DEFAULT_MAX_HTTP_CONNECTIONS as usize)
}

/// Maps `RPCConfig::max_ws_connections` to the effective WebSocket-only listener cap.
pub fn effective_max_ws_connections(n: i64) -> usize {
    effective_max_connections(n, DEFAULT_MAX_WS_CONNECTIONS as usize)
}

/// Which origins may read a reply (go-zenon-v1 `HTTPServer.applyCORS`).
#[derive(Clone, Debug)]
pub struct CorsPolicy {
    allowed_origins: Vec<String>,
}

impl CorsPolicy {
    pub fn new(allowed_origins: &[String]) -> Self {
        Self {
            allowed_origins: trimmed(allowed_origins),
        }
    }

    /// Adds the headers that the first configured origin matching the request asks for. `*` is
    /// answered as such, so its reply does not vary by origin.
    pub fn apply(&self, req_headers: &HeaderMap, resp: &mut Response) {
        let origin = req_headers.get(header::ORIGIN);
        let origin = trim_space(origin.map_or(&[], HeaderValue::as_bytes));
        if origin.is_empty() {
            return;
        }
        let text = text_of(origin);
        let matching = |allowed: &&String| *allowed == "*" || equal_fold(allowed, &text);
        let Some(allowed) = self.allowed_origins.iter().find(matching) else {
            return;
        };
        let headers = resp.headers_mut();
        if allowed == "*" {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
        } else {
            // The bytes that came in, text or not.
            if let Ok(origin) = HeaderValue::try_from_bytes(origin) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
            }
            // Before what the reply already varies by.
            let vary = headers.remove(header::VARY);
            headers.insert(header::VARY, "Origin");
            if let Some(vary) = vary {
                headers.append(header::VARY, vary);
            }
        }
        headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, "POST, GET, OPTIONS");
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "Content-Type, Accept, Origin",
        );
    }
}

/// Virtual-host `Host` header validator preventing DNS rebinding (go-zenon-v1
/// `HTTPServer.isAllowedVhost`).
#[derive(Clone, Debug)]
pub struct VHostPolicy {
    vhosts: Vec<String>,
}

impl VHostPolicy {
    pub fn new(vhosts: &[String]) -> Self {
        Self {
            vhosts: trimmed(vhosts),
        }
    }

    /// Whether a request for `host`, with or without a port, is served. A browser always sends
    /// a host, and cannot be made to send another site's address as a literal IP.
    pub fn allows(&self, host: &str) -> bool {
        if host.is_empty() {
            return true;
        }
        let host = split_host_port(host).map_or(host, |(host, _)| host);
        let host = host.trim_matches(['[', ']']);
        host.parse::<IpAddr>().is_ok()
            || self
                .vhosts
                .iter()
                .any(|allowed| allowed == "*" || equal_fold(allowed, host))
    }
}

fn trimmed(list: &[String]) -> Vec<String> {
    list.iter().map(|entry| entry.trim().to_owned()).collect()
}

/// Go `http.Request.Host`: the absolute-form request-URI authority when present (Go
/// `readRequest` sets `req.Host = req.URL.Host` and drops the `Host` header), else the `Host`
/// header value.
fn go_request_host(uri: &Uri, headers: &HeaderMap) -> String {
    match uri.authority() {
        Some(authority) => authority.to_owned(),
        None => first_value(headers, header::HOST),
    }
}

/// Zeroed `HttpTimeouts` value (`rpc.HTTPTimeouts{}` in Go `node/rpcstack.go:202`).
const ZERO_HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    read_timeout: Duration::ZERO,
    write_timeout: Duration::ZERO,
    idle_timeout: Duration::ZERO,
};

/// Installed HTTP JSON-RPC handler: host, path and origin rules in front of the RPC server.
#[derive(Clone)]
pub struct HttpRpcHandler {
    pub(crate) server: Arc<Server>,
    cors: CorsPolicy,
    vhost: VHostPolicy,
    #[cfg(test)]
    on_done: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl HttpRpcHandler {
    pub fn new(server: Arc<Server>, cors_allowed_origins: &[String], vhosts: &[String]) -> Self {
        Self {
            server,
            cors: CorsPolicy::new(cors_allowed_origins),
            vhost: VHostPolicy::new(vhosts),
            #[cfg(test)]
            on_done: None,
        }
    }

    pub fn server(&self) -> &Arc<Server> {
        &self.server
    }

    #[cfg(test)]
    pub(crate) fn with_on_done<F: Fn() + Send + Sync + 'static>(&self, f: F) -> Self {
        let mut cloned = self.clone();
        cloned.on_done = Some(Arc::new(f));
        cloned
    }

    /// Takes a slot for a request that needs its body read, or answers it from its head (the
    /// steps of go-zenon-v1's `HTTPServer.serveHTTP` before it reads the body, in its order).
    fn admit(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        content_length: i64,
    ) -> Result<ResponseGuard, Response> {
        if !self.vhost.allows(&go_request_host(uri, headers)) {
            return Err(http_error(StatusCode::FORBIDDEN, "invalid host specified"));
        }
        if !matches!(uri.path(), "/" | "") {
            return Err(http_error(StatusCode::NOT_FOUND, "404 page not found"));
        }
        match admit_http(&self.server, method, headers, content_length) {
            Ok(permit) => Ok(Box::new(permit)),
            Err(mut answer) => {
                self.cors.apply(headers, &mut answer);
                Err(answer)
            }
        }
    }

    /// Serves one request that did not come through the connection loop. Its slot stays taken
    /// until the response has been written or dropped.
    pub async fn serve(&self, req: Request) -> Response {
        let length = content_length(&req);
        match self.admit(req.method(), req.uri(), req.headers(), length) {
            Ok(permit) => {
                let mut resp = self.serve_admitted(req).await;
                resp.attach_guard(permit);
                resp
            }
            Err(answer) => answer,
        }
    }

    /// Serves a request whose admission slot the caller already holds.
    async fn serve_admitted(&self, req: Request) -> Response {
        #[cfg(test)]
        struct DoneGuard(Option<Arc<dyn Fn() + Send + Sync>>);
        #[cfg(test)]
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                if let Some(f) = self.0.take() {
                    f();
                }
            }
        }
        #[cfg(test)]
        let _done_guard = DoneGuard(self.on_done.clone());

        let headers = req.headers().clone();
        let mut resp = serve_admitted_http(&self.server, req).await;
        self.cors.apply(&headers, &mut resp);
        resp
    }
}

/// Per-IP concurrent WebSocket connection limiter (`node.wsConnLimiter`).
#[derive(Debug)]
pub struct WsConnLimiter {
    max_per_ip: usize,
    counts: Mutex<HashMap<String, usize>>,
}

impl WsConnLimiter {
    pub fn new(max_per_ip: usize) -> Arc<Self> {
        Arc::new(Self {
            max_per_ip,
            counts: Mutex::new(HashMap::new()),
        })
    }

    /// Admits one connection for `ip` if under `max_per_ip`. Empty IP is always admitted.
    pub fn admit(&self, ip: &str) -> bool {
        if ip.is_empty() {
            return true;
        }
        let mut counts = self.counts.lock();
        let entry = counts.entry(ip.to_owned()).or_insert(0);
        if *entry >= self.max_per_ip {
            return false;
        }
        *entry += 1;
        true
    }

    /// Releases one connection slot for `ip`, deleting zero entries to bound map growth.
    pub fn release(&self, ip: &str) {
        if ip.is_empty() {
            return;
        }
        let mut counts = self.counts.lock();
        if let Some(c) = counts.get_mut(ip) {
            if *c <= 1 {
                counts.remove(ip);
            } else {
                *c -= 1;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tracked_ips(&self) -> usize {
        self.counts.lock().len()
    }
}

struct WsIpGuard {
    limiter: Arc<WsConnLimiter>,
    ip: String,
}

impl Drop for WsIpGuard {
    fn drop(&mut self) {
        self.limiter.release(&self.ip);
    }
}

/// Extracts the IP address from `"ip:port"`, `"[ipv6]:port"`, or bare IP (`node.wsRemoteIP`).
pub fn ws_remote_ip(remote_addr: &str) -> &str {
    match split_host_port(remote_addr) {
        Some((host, _)) => host,
        None => remote_addr,
    }
}

/// Installed WebSocket JSON-RPC handler bundle.
#[derive(Clone)]
pub struct WsRpcHandler {
    pub(crate) server: Arc<Server>,
    origins: Arc<WsOriginValidator>,
    per_ip_limiter: Option<Arc<WsConnLimiter>>,
}

impl WsRpcHandler {
    pub fn new(server: Arc<Server>, origins: &[String], max_connections_per_ip: usize) -> Self {
        let per_ip_limiter = if max_connections_per_ip > 0 {
            Some(WsConnLimiter::new(max_connections_per_ip))
        } else {
            None
        };
        Self {
            server,
            origins: Arc::new(WsOriginValidator::new(origins)),
            per_ip_limiter,
        }
    }

    pub fn server(&self) -> &Arc<Server> {
        &self.server
    }

    /// Answers a request from its head. Whatever is not upgraded gives its slot back at once.
    fn answer(&self, head: &RequestHead<'_>, remote_addr: &str) -> Response {
        let mut ip_guard = None;
        if let Some(ref limiter) = self.per_ip_limiter {
            let ip = ws_remote_ip(remote_addr).to_owned();
            if !limiter.admit(&ip) {
                return http_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many websocket connections from this IP",
                );
            }
            let limiter = Arc::clone(limiter);
            ip_guard = Some(WsIpGuard { limiter, ip });
        }
        let remote = remote_addr.to_owned();
        answer_websocket_request(&self.server, &self.origins, head, remote, ip_guard)
    }
}

struct RunningServer {
    local_addr: SocketAddr,
    graceful: CancellationToken,
    force_close: CancellationToken,
    accept_handle: JoinHandle<()>,
    conns: Arc<ConnTracker>,
}

struct HttpServerState {
    timeouts: HttpTimeouts,
    #[cfg(test)]
    skip_timeout_sanitization: bool,
    endpoint: String,
    host: String,
    port: i64,
    max_conns: usize,
    http_config: HttpConfig,
    ws_config: WsConfig,
    shutdown_timeout: Duration,
    default_max_http_connections: usize,
    default_max_ws_connections: usize,
    running: Option<RunningServer>,
}

/// Manages one HTTP and/or WebSocket JSON-RPC listener (`node.httpServer`).
pub struct HttpServer {
    lifecycle: AsyncMutex<()>,
    state: Mutex<HttpServerState>,
    http_handler: RwLock<Option<HttpRpcHandler>>,
    /// The handler of a server that is being stopped. It answers the requests that it let in.
    leaving_http_handler: RwLock<Option<HttpRpcHandler>>,
    ws_handler: RwLock<Option<WsRpcHandler>>,
    /// What the calls run on.
    threads: CallThreads,
}

impl HttpServer {
    pub fn new(timeouts: HttpTimeouts) -> Arc<Self> {
        Self::with_threads(timeouts, CallThreads::default())
    }

    /// The servers of a node share its `threads`.
    pub fn with_threads(timeouts: HttpTimeouts, threads: CallThreads) -> Arc<Self> {
        Arc::new(Self {
            threads,
            lifecycle: AsyncMutex::new(()),
            state: Mutex::new(HttpServerState {
                timeouts,
                #[cfg(test)]
                skip_timeout_sanitization: false,
                endpoint: String::new(),
                host: String::new(),
                port: 0,
                max_conns: 0,
                http_config: HttpConfig::default(),
                ws_config: WsConfig::default(),
                shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
                default_max_http_connections: DEFAULT_MAX_HTTP_CONNECTIONS as usize,
                default_max_ws_connections: DEFAULT_MAX_WS_CONNECTIONS as usize,
                running: None,
            }),
            http_handler: RwLock::new(None),
            leaving_http_handler: RwLock::new(None),
            ws_handler: RwLock::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_shutdown_timeout(&self, timeout: Duration) {
        self.state.lock().shutdown_timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn set_raw_timeouts_for_test(&self, timeouts: HttpTimeouts) {
        let mut st = self.state.lock();
        st.timeouts = timeouts;
        st.skip_timeout_sanitization = true;
    }

    #[cfg(test)]
    pub(crate) fn set_default_max_http_connections(&self, cap: usize) {
        self.state.lock().default_max_http_connections = cap;
    }

    #[cfg(test)]
    pub(crate) fn set_default_max_ws_connections(&self, cap: usize) {
        self.state.lock().default_max_ws_connections = cap;
    }

    /// Configures the bind host and port while stopped (`httpServer.setListenAddr`).
    pub fn set_listen_addr(&self, host: &str, port: i64) -> Result<(), NodeError> {
        let mut st = self.state.lock();
        if st.running.is_some() && (host != st.host || port != st.port) {
            return Err(NodeError::Other(format!(
                "HTTP server already running on {}",
                st.endpoint
            )));
        }
        // Build before mutating so a malformed host keeps the previous address.
        let endpoint = join_host_port(host, port)
            .map_err(|e| NodeError::Other(format!("invalid listen address: {e}")))?;
        st.host = host.to_owned();
        st.port = port;
        st.endpoint = endpoint;
        Ok(())
    }

    /// Returns the live bound address if listening, else the configured endpoint string.
    pub fn listen_addr(&self) -> String {
        let st = self.state.lock();
        if let Some(ref running) = st.running {
            return running.local_addr.to_string();
        }
        st.endpoint.clone()
    }

    /// Returns the configured port (before or after bind).
    pub fn configured_port(&self) -> i64 {
        self.state.lock().port
    }

    /// Returns the effective connection cap of the live listener (`0` when uncapped or stopped).
    pub fn max_conns(&self) -> usize {
        self.state.lock().max_conns
    }

    /// Returns `true` when JSON-RPC over HTTP is currently enabled.
    pub fn rpc_allowed(&self) -> bool {
        self.http_handler.read().is_some()
    }

    /// Returns `true` when JSON-RPC over WebSocket is currently enabled.
    pub fn ws_allowed(&self) -> bool {
        self.ws_handler.read().is_some()
    }

    /// Returns a cloned copy of the installed HTTP RPC handler, if any.
    pub fn http_handler(&self) -> Option<HttpRpcHandler> {
        self.http_handler.read().clone()
    }

    /// Returns a cloned copy of the installed WebSocket RPC handler, if any.
    pub fn ws_handler(&self) -> Option<WsRpcHandler> {
        self.ws_handler.read().clone()
    }

    #[cfg(test)]
    pub(crate) fn replace_http_handler(&self, handler: HttpRpcHandler) {
        *self.http_handler.write() = Some(handler);
    }

    /// Returns a snapshot of what this live listener currently exposes (`httpServer.exposure`).
    pub fn exposure(&self) -> ListenerExposure {
        let st = self.state.lock();
        let Some(ref running) = st.running else {
            return ListenerExposure::default();
        };
        let http_on = self.http_handler.read().is_some();
        let ws_on = self.ws_handler.read().is_some();
        let mut exp = ListenerExposure {
            addr: Some(running.local_addr),
            http_on,
            ws_on,
            cors: Vec::new(),
            vhosts: Vec::new(),
            origins: Vec::new(),
        };
        if http_on {
            exp.cors = st.http_config.cors_allowed_origins.clone();
            exp.vhosts = st.http_config.vhosts.clone();
        }
        if ws_on {
            exp.origins = st.ws_config.origins.clone();
        }
        exp
    }

    /// Enables JSON-RPC over HTTP (`httpServer.enableRPC`).
    pub fn enable_rpc(&self, apis: &[Api], config: HttpConfig) -> Result<(), NodeError> {
        let mut st = self.state.lock();
        if self.http_handler.read().is_some() {
            return Err(NodeError::Other(
                "JSON-RPC over HTTP is already enabled".to_owned(),
            ));
        }

        let srv = Server::with_threads(self.threads.clone());
        srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
        srv.set_max_concurrent_http_requests(config.max_concurrent_requests);
        register_apis_from_whitelist(apis, &config.modules, &srv)?;

        let handler = HttpRpcHandler::new(srv, &config.cors_allowed_origins, &config.vhosts);
        st.http_config = config;
        *self.http_handler.write() = Some(handler);
        Ok(())
    }

    /// Enables JSON-RPC over WebSocket (`httpServer.enableWS`).
    pub fn enable_ws(&self, apis: &[Api], config: WsConfig) -> Result<(), NodeError> {
        let mut st = self.state.lock();
        if self.ws_handler.read().is_some() {
            return Err(NodeError::Other(
                "JSON-RPC over WebSocket is already enabled".to_owned(),
            ));
        }

        let srv = Server::with_threads(self.threads.clone());
        srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
        srv.set_max_concurrent_ws_requests(config.max_concurrent_requests);
        register_apis_from_whitelist(apis, &config.modules, &srv)?;

        let handler = WsRpcHandler::new(srv, &config.origins, config.max_connections_per_ip);
        st.ws_config = config;
        *self.ws_handler.write() = Some(handler);
        Ok(())
    }

    fn disable_rpc_inner(&self) -> bool {
        let prev = self.http_handler.write().take();
        if let Some(handler) = prev {
            handler.server.stop();
            true
        } else {
            false
        }
    }

    fn disable_ws_inner(&self) -> bool {
        let prev = self.ws_handler.write().take();
        if let Some(handler) = prev {
            handler.server.stop();
            true
        } else {
            false
        }
    }

    /// Starts listening if configured and not already running (`httpServer.start`).
    pub async fn start(self: &Arc<Self>) -> Result<(), NodeError> {
        let _life = self.lifecycle.lock().await;

        let (endpoint, max_conns, timeouts, http_allowed, ws_allowed, http_cfg, max_reqs) = {
            let mut st = self.state.lock();
            if st.endpoint.is_empty() || st.running.is_some() {
                return Ok(());
            }
            #[cfg(test)]
            let should_sanitize =
                !st.skip_timeout_sanitization && st.timeouts != ZERO_HTTP_TIMEOUTS;
            #[cfg(not(test))]
            let should_sanitize = st.timeouts != ZERO_HTTP_TIMEOUTS;
            if should_sanitize {
                check_timeouts(&mut st.timeouts);
            }

            let http_allowed = self.http_handler.read().is_some();
            let ws_allowed = self.ws_handler.read().is_some();
            let max_conns = if http_allowed {
                effective_max_connections(
                    st.http_config.max_connections,
                    st.default_max_http_connections,
                )
            } else if ws_allowed {
                effective_max_connections(
                    st.ws_config.max_connections,
                    st.default_max_ws_connections,
                )
            } else {
                0
            };
            let max_reqs = self
                .http_handler
                .read()
                .as_ref()
                .map(|h| h.server.max_concurrent_http_requests())
                .unwrap_or(0);
            (
                st.endpoint.clone(),
                max_conns,
                st.timeouts,
                http_allowed,
                ws_allowed,
                st.http_config.clone(),
                max_reqs,
            )
        };

        let listener = match TcpListener::bind(&endpoint).await {
            Ok(l) => l,
            Err(err) => {
                self.disable_rpc_inner();
                self.disable_ws_inner();
                return Err(NodeError::Io(err));
            }
        };
        let local_addr = listener.local_addr()?;

        let sem = (max_conns > 0).then(|| Arc::new(Semaphore::new(max_conns)));
        let graceful = CancellationToken::new();
        let force_close = CancellationToken::new();
        let conns = ConnTracker::new();
        let conn_cfg = ConnConfig {
            read_timeout: timeouts.read_timeout,
            write_timeout: timeouts.write_timeout,
            idle_timeout: timeouts.idle_timeout,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: MAX_REQUEST_CONTENT_LENGTH,
            keep_alive: http_allowed,
        };
        let handler: Arc<dyn Handler> = Arc::new(ServerRouter {
            server: Arc::downgrade(self),
            ws_only: !http_allowed,
        });

        let accept_handle = tokio::spawn(accept_loop(
            listener,
            sem,
            handler,
            conn_cfg,
            graceful.clone(),
            force_close.clone(),
            Arc::clone(&conns),
        ));

        {
            let mut st = self.state.lock();
            st.max_conns = max_conns;
            st.running = Some(RunningServer {
                local_addr,
                graceful,
                force_close,
                accept_handle,
                conns,
            });
        }

        if ws_allowed {
            let url = format!("ws://{local_addr}");
            zinfo!(
                target: targets::NODE,
                url = %url,
                maxconns = max_conns,
                "WebSocket enabled"
            );
        }
        if http_allowed {
            zinfo!(
                target: targets::NODE,
                endpoint = %local_addr,
                maxrequests = max_reqs,
                maxconns = max_conns,
                cors = %http_cfg.cors_allowed_origins.join(","),
                vhosts = %http_cfg.vhosts.join(","),
                "HTTP server started"
            );
        }
        Ok(())
    }

    /// Which handler a request is routed to, if any is left.
    fn route(&self, headers: &HeaderMap) -> Option<Route> {
        match (
            self.http_handler.read().clone(),
            self.ws_handler.read().clone(),
        ) {
            (Some(_), Some(ws)) if is_websocket_head(headers) => Some(Route::Ws(ws)),
            (Some(rpc), _) => Some(Route::Http(rpc)),
            (None, ws) => ws.map(Route::Ws),
        }
    }

    /// The handler for an HTTP request that was let in.
    fn admitted_http_handler(&self) -> Option<HttpRpcHandler> {
        let current = self.http_handler.read().clone();
        current.or_else(|| self.leaving_http_handler.read().clone())
    }

    /// Stops the HTTP/WebSocket server, closing active WebSocket connections immediately,
    /// draining HTTP up to `shutdown_timeout`, force-closing any lingering sockets past the
    /// bound, and clearing handlers & endpoint state (`httpServer.stop` / `doStop`).
    pub async fn stop(&self) {
        let _life = self.lifecycle.lock().await;
        self.do_stop_locked().await;
    }

    async fn do_stop_locked(&self) {
        let leaving = self.http_handler.read().clone();
        *self.leaving_http_handler.write() = leaving;
        self.disable_rpc_inner();
        self.disable_ws_inner();

        let (running, shutdown_timeout) = {
            let mut st = self.state.lock();
            let running = st.running.take();
            let timeout = st.shutdown_timeout;
            // Clear endpoint state even when nothing was listening (`TestStopRPCClearsServersAfterFailedStart`).
            st.host.clear();
            st.port = 0;
            st.endpoint.clear();
            st.max_conns = 0;
            (running, timeout)
        };

        if let Some(running) = running {
            let local_addr = running.local_addr;
            // Stop accepting (the listener is dropped by the accept loop) and close idle
            // keep-alive connections; in-flight requests finish their response first.
            running.graceful.cancel();
            let _ = running.accept_handle.await;

            let drained = tokio::time::timeout(shutdown_timeout, running.conns.wait_idle()).await;
            if drained.is_err() {
                zwarn!(
                    target: targets::NODE,
                    endpoint = %local_addr,
                    timeout = ?shutdown_timeout,
                    "HTTP server did not drain in time, closing open connections"
                );
                running.force_close.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(200), running.conns.wait_idle())
                    .await;
            }

            zinfo!(
                target: targets::NODE,
                endpoint = %local_addr,
                "HTTP server stopped"
            );
        }
        *self.leaving_http_handler.write() = None;
    }

    /// Disables WebSocket and stops the server if HTTP is not also enabled (`httpServer.stopWS`).
    pub async fn stop_ws(&self) {
        let _life = self.lifecycle.lock().await;
        if self.disable_ws_inner() && !self.rpc_allowed() {
            self.do_stop_locked().await;
        }
    }
}

enum Route {
    Http(HttpRpcHandler),
    Ws(WsRpcHandler),
}

fn is_websocket_head(headers: &HeaderMap) -> bool {
    headers.has_token(header::CONNECTION, "upgrade")
        && headers.has_token(header::UPGRADE, "websocket")
}

/// Connection [`Handler`] routing requests of a running [`HttpServer`].
struct ServerRouter {
    server: Weak<HttpServer>,
    ws_only: bool,
}

impl ServerRouter {
    fn route(&self, headers: &HeaderMap) -> Option<Route> {
        self.server.upgrade()?.route(headers)
    }

    fn shutting_down(&self) -> Response {
        let what = if self.ws_only {
            "websocket server shutting down"
        } else {
            "server shutting down"
        };
        http_error(StatusCode::SERVICE_UNAVAILABLE, what)
    }
}

impl Handler for ServerRouter {
    fn admit(
        &self,
        head: &RequestHead<'_>,
        info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        match self.route(head.headers) {
            Some(Route::Http(rpc)) => rpc
                .admit(head.method, head.uri, head.headers, head.content_length)
                .map(Some),
            Some(Route::Ws(ws)) => Err(ws.answer(head, &info.remote_addr.to_string())),
            None => Err(self.shutting_down()),
        }
    }

    fn call(&self, req: Request, _info: ConnInfo) -> BoxFuture<'static, Response> {
        // Only HTTP requests get here.
        let server = self.server.upgrade();
        match server.and_then(|server| server.admitted_http_handler()) {
            Some(rpc) => Box::pin(async move { rpc.serve_admitted(req).await }),
            None => Box::pin(std::future::ready(self.shutting_down())),
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    sem: Option<Arc<Semaphore>>,
    handler: Arc<dyn Handler>,
    cfg: ConnConfig,
    graceful: CancellationToken,
    force_close: CancellationToken,
    conns: Arc<ConnTracker>,
) {
    loop {
        // The connection cap is taken before `accept()` (Go `netutil.LimitListener`), so idle
        // keep-alive and slow-header connections hold their slot.
        let permit = match sem {
            Some(ref sem) => tokio::select! {
                () = graceful.cancelled() => return,
                p = Arc::clone(sem).acquire_owned() => match p {
                    Ok(p) => Some(p),
                    Err(_) => return,
                },
            },
            None => None,
        };
        let accepted = tokio::select! {
            () = graceful.cancelled() => return,
            r = listener.accept() => r,
        };
        let (stream, remote_addr) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                drop(permit);
                zdebug!(target: targets::NODE, error = %err, "TCP accept error");
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let local_addr = match stream.local_addr() {
            Ok(a) => a,
            Err(_) => continue,
        };
        let guard = conns.track();
        let handler = Arc::clone(&handler);
        let (graceful, force) = (graceful.clone(), force_close.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let _guard = guard;
            serve_connection(
                stream,
                ConnInfo {
                    remote_addr,
                    local_addr,
                },
                handler,
                cfg,
                graceful,
                force,
            )
            .await;
        });
    }
}

/// Registers on `srv` the APIs whose namespace is in `modules`, or all public ones if that is empty.
/// Names that are blank or that no API has enable nothing.
pub fn register_apis_from_whitelist(
    apis: &[Api],
    modules: &[String],
    srv: &Server,
) -> Result<(), NodeError> {
    let enabled: HashSet<&str> = modules.iter().map(|name| name.trim()).collect();
    for api in apis {
        if (modules.is_empty() && api.public) || enabled.contains(api.namespace.as_str()) {
            srv.register_name(&api.namespace, api.service.as_ref())
                .map_err(|e| NodeError::Other(e.to_string()))?;
        }
    }
    Ok(())
}

/// Ensures HTTP timeout values are each at least 1 second (`node.checkTimeouts`).
pub fn check_timeouts(timeouts: &mut HttpTimeouts) {
    if timeouts.read_timeout < Duration::from_secs(1) {
        zwarn!(target: targets::NODE, provided = ?timeouts.read_timeout, updated = ?DEFAULT_HTTP_TIMEOUTS.read_timeout, "Sanitizing invalid HTTP read timeout");
        timeouts.read_timeout = DEFAULT_HTTP_TIMEOUTS.read_timeout;
    }
    if timeouts.write_timeout < Duration::from_secs(1) {
        zwarn!(target: targets::NODE, provided = ?timeouts.write_timeout, updated = ?DEFAULT_HTTP_TIMEOUTS.write_timeout, "Sanitizing invalid HTTP write timeout");
        timeouts.write_timeout = DEFAULT_HTTP_TIMEOUTS.write_timeout;
    }
    if timeouts.idle_timeout < Duration::from_secs(1) {
        zwarn!(target: targets::NODE, provided = ?timeouts.idle_timeout, updated = ?DEFAULT_HTTP_TIMEOUTS.idle_timeout, "Sanitizing invalid HTTP idle timeout");
        timeouts.idle_timeout = DEFAULT_HTTP_TIMEOUTS.idle_timeout;
    }
}
