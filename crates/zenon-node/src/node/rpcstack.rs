//! HTTP and WebSocket JSON-RPC server stack: virtual hosts, paths, CORS and admission as
//! go-zenon-v1's `HTTPServer` has them, TCP connection caps, and per-IP WebSocket limiting.
//!
//! Runs on the crate's pure-`tokio` HTTP/1.1 + RFC 6455 transport (`crate::rpc::transport`).

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::net::{lookup_host, TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::letter_case::equal_fold;
use zenon_common::logs::targets;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::{zdebug, zinfo, zwarn};

use crate::node::config::join_host_port;
use crate::node::defaults::{DEFAULT_MAX_HTTP_CONNECTIONS, DEFAULT_MAX_WS_CONNECTIONS};
use crate::node::errors::NodeError;
use crate::node::ip_limit::{AdmittedPeer, IpLimit, Verdict};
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
use crate::rpc::transport::text::{text_of, trim_space};
use crate::rpc::transport::url::split_host_port;

/// How long the connections of a server that stops may go on with what they are doing before they
/// are closed (go-zenon-v1 `httpGracefulShutdownTimeout`).
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// JSON-RPC over HTTP server configuration (`node.httpConfig`).
#[derive(Clone, Debug, Default)]
pub struct HttpConfig {
    pub modules: Vec<String>,
    pub cors_allowed_origins: Vec<String>,
    pub vhosts: Vec<String>,
    pub max_subscriptions_per_conn: usize,
    /// Bounds concurrent JSON-RPC requests served over HTTP; `0` selects the server default.
    pub max_concurrent_requests: usize,
    /// Bounds TCP connections held open by the listener. Values `< 1` select
    /// `DEFAULT_MAX_HTTP_CONNECTIONS`.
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
    /// Bounds the TCP connections that one IP may hold. `0` disables the per-IP cap.
    pub max_connections_per_ip: usize,
    /// Bounds TCP connections held open by the listener. Values `< 1` select
    /// `DEFAULT_MAX_WS_CONNECTIONS`.
    pub max_connections: i64,
}

/// Maps a configured connection cap to the effective listener cap: values `< 1` select
/// `default_cap`.
pub fn effective_max_connections(n: i64, default_cap: usize) -> usize {
    match n {
        ..=0 => default_cap,
        _ => usize::try_from(n)
            .unwrap_or(usize::MAX)
            .min(Semaphore::MAX_PERMITS),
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
}

impl HttpRpcHandler {
    pub fn new(server: Arc<Server>, cors_allowed_origins: &[String], vhosts: &[String]) -> Self {
        Self {
            server,
            cors: CorsPolicy::new(cors_allowed_origins),
            vhost: VHostPolicy::new(vhosts),
        }
    }

    pub fn server(&self) -> &Arc<Server> {
        &self.server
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
        let headers = req.headers().clone();
        let mut resp = serve_admitted_http(&self.server, req).await;
        self.cors.apply(&headers, &mut resp);
        resp
    }
}

/// Installed WebSocket JSON-RPC handler bundle.
#[derive(Clone)]
pub struct WsRpcHandler {
    pub(crate) server: Arc<Server>,
    origins: Arc<WsOriginValidator>,
}

impl WsRpcHandler {
    pub fn new(server: Arc<Server>, origins: &[String]) -> Self {
        Self {
            server,
            origins: Arc::new(WsOriginValidator::new(origins)),
        }
    }

    pub fn server(&self) -> &Arc<Server> {
        &self.server
    }
}

/// What a listener serves.
enum Service {
    Http {
        handler: HttpRpcHandler,
        config: HttpConfig,
    },
    Ws {
        handler: WsRpcHandler,
        config: WsConfig,
    },
}

impl Service {
    fn server(&self) -> &Arc<Server> {
        match self {
            Self::Http { handler, .. } => &handler.server,
            Self::Ws { handler, .. } => &handler.server,
        }
    }

    fn already_enabled(&self) -> NodeError {
        let transport = match self {
            Self::Http { .. } => "HTTP",
            Self::Ws { .. } => "WebSocket",
        };
        NodeError::Other(format!("JSON-RPC over {transport} is already enabled"))
    }
}

struct RunningServer {
    local_addr: SocketAddr,
    graceful: CancellationToken,
    force_close: CancellationToken,
    accept_handle: JoinHandle<()>,
    conns: Arc<ConnTracker>,
    refusals: Arc<ConnTracker>,
}

struct HttpServerState {
    timeouts: HttpTimeouts,
    #[cfg(test)]
    skip_timeout_sanitization: bool,
    endpoint: String,
    host: String,
    port: i64,
    max_conns: usize,
    shutdown_timeout: Duration,
    default_max_http_connections: usize,
    default_max_ws_connections: usize,
    running: Option<RunningServer>,
}

/// Manages one JSON-RPC listener, for either HTTP or WebSocket (go-zenon-v1 `HTTPServer` and
/// `WSServer`).
pub struct HttpServer {
    lifecycle: AsyncMutex<()>,
    state: Mutex<HttpServerState>,
    service: RwLock<Option<Arc<Service>>>,
    /// The service of a server that is being stopped. It answers the requests that it let in.
    leaving: RwLock<Option<Arc<Service>>>,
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
                shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
                default_max_http_connections: DEFAULT_MAX_HTTP_CONNECTIONS as usize,
                default_max_ws_connections: DEFAULT_MAX_WS_CONNECTIONS as usize,
                running: None,
            }),
            service: RwLock::new(None),
            leaving: RwLock::new(None),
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

    /// Returns the effective connection cap of the live listener (`0` when stopped).
    pub fn max_conns(&self) -> usize {
        self.state.lock().max_conns
    }

    fn service(&self) -> Option<Arc<Service>> {
        self.service.read().clone()
    }

    /// Returns `true` when JSON-RPC over HTTP is currently enabled.
    pub fn rpc_allowed(&self) -> bool {
        self.http_handler().is_some()
    }

    /// Returns `true` when JSON-RPC over WebSocket is currently enabled.
    pub fn ws_allowed(&self) -> bool {
        self.ws_handler().is_some()
    }

    /// Returns a cloned copy of the installed HTTP RPC handler, if any.
    pub fn http_handler(&self) -> Option<HttpRpcHandler> {
        match *self.service()? {
            Service::Http { ref handler, .. } => Some(handler.clone()),
            Service::Ws { .. } => None,
        }
    }

    /// Returns a cloned copy of the installed WebSocket RPC handler, if any.
    pub fn ws_handler(&self) -> Option<WsRpcHandler> {
        match *self.service()? {
            Service::Ws { ref handler, .. } => Some(handler.clone()),
            Service::Http { .. } => None,
        }
    }

    /// Returns a snapshot of what this live listener currently exposes (`httpServer.exposure`).
    pub fn exposure(&self) -> ListenerExposure {
        let st = self.state.lock();
        let Some(ref running) = st.running else {
            return ListenerExposure::default();
        };
        let mut exp = ListenerExposure {
            addr: Some(running.local_addr),
            ..ListenerExposure::default()
        };
        match self.service().as_deref() {
            Some(Service::Http { config, .. }) => {
                exp.http_on = true;
                exp.cors.clone_from(&config.cors_allowed_origins);
                exp.vhosts.clone_from(&config.vhosts);
            }
            Some(Service::Ws { config, .. }) => {
                exp.ws_on = true;
                exp.origins.clone_from(&config.origins);
            }
            None => {}
        }
        exp
    }

    fn enable(&self, make: impl FnOnce() -> Result<Service, NodeError>) -> Result<(), NodeError> {
        let mut service = self.service.write();
        if let Some(ref service) = *service {
            return Err(service.already_enabled());
        }
        *service = Some(Arc::new(make()?));
        Ok(())
    }

    /// Enables JSON-RPC over HTTP (`httpServer.enableRPC`).
    pub fn enable_rpc(&self, apis: &[Api], config: HttpConfig) -> Result<(), NodeError> {
        self.enable(|| {
            let srv = Server::with_threads(self.threads.clone());
            srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
            srv.set_max_concurrent_http_requests(config.max_concurrent_requests);
            register_apis_from_whitelist(apis, &config.modules, &srv)?;
            let handler = HttpRpcHandler::new(srv, &config.cors_allowed_origins, &config.vhosts);
            Ok(Service::Http { handler, config })
        })
    }

    /// Enables JSON-RPC over WebSocket (`httpServer.enableWS`).
    pub fn enable_ws(&self, apis: &[Api], config: WsConfig) -> Result<(), NodeError> {
        self.enable(|| {
            let srv = Server::with_threads(self.threads.clone());
            srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
            srv.set_max_concurrent_ws_requests(config.max_concurrent_requests);
            register_apis_from_whitelist(apis, &config.modules, &srv)?;
            let handler = WsRpcHandler::new(srv, &config.origins);
            Ok(Service::Ws { handler, config })
        })
    }

    /// Lets no more requests in, and ends the calls of those that are.
    fn end_calls(&self) {
        let leaving = {
            let mut service = self.service.write();
            let Some(leaving) = service.take() else {
                return;
            };
            // Before a request finds that there is no service.
            *self.leaving.write() = Some(Arc::clone(&leaving));
            leaving
        };
        leaving.server().stop();
    }

    /// Starts listening if configured and not already running (`httpServer.start`).
    pub async fn start(self: &Arc<Self>) -> Result<(), NodeError> {
        let _life = self.lifecycle.lock().await;

        let service = self.service();
        let (endpoint, max_conns, timeouts) = {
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

            let (configured, default) = match service.as_deref() {
                Some(Service::Ws { config, .. }) => {
                    (config.max_connections, st.default_max_ws_connections)
                }
                Some(Service::Http { config, .. }) => {
                    (config.max_connections, st.default_max_http_connections)
                }
                None => (0, st.default_max_http_connections),
            };
            let max_conns = effective_max_connections(configured, default);
            (st.endpoint.clone(), max_conns, st.timeouts)
        };
        let ws_only = matches!(service.as_deref(), Some(Service::Ws { .. }));
        let per_ip = match service.as_deref() {
            Some(Service::Ws { config, .. }) => config.max_connections_per_ip,
            _ => 0,
        };

        let listener = match listen(&endpoint).await {
            Ok(l) => l,
            Err(err) => {
                *self.service.write() = None;
                return Err(NodeError::Io(err));
            }
        };
        let local_addr = listener.local_addr()?;

        let graceful = CancellationToken::new();
        let force_close = CancellationToken::new();
        let (conns, refusals) = (ConnTracker::new(), ConnTracker::new());
        let conn_cfg = ConnConfig {
            read_timeout: timeouts.read_timeout,
            write_timeout: timeouts.write_timeout,
            idle_timeout: timeouts.idle_timeout,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: MAX_REQUEST_CONTENT_LENGTH,
            keep_alive: !ws_only,
        };
        let handler: Arc<dyn Handler> = Arc::new(ServerRouter {
            server: Arc::downgrade(self),
            ws_only,
        });

        let acceptor = Acceptor {
            listener,
            slots: Arc::new(Semaphore::new(max_conns)),
            per_ip: (per_ip > 0).then(|| IpLimit::new(per_ip)),
            handler,
            cfg: conn_cfg,
            graceful: graceful.clone(),
            force_close: force_close.clone(),
            conns: Arc::clone(&conns),
            refusals: Arc::clone(&refusals),
        };
        let accept_handle = tokio::spawn(acceptor.run());

        {
            let mut st = self.state.lock();
            st.max_conns = max_conns;
            st.running = Some(RunningServer {
                local_addr,
                graceful,
                force_close,
                accept_handle,
                conns,
                refusals,
            });
        }

        match service.as_deref() {
            Some(Service::Ws { .. }) => {
                let url = format!("ws://{local_addr}");
                zinfo!(
                    target: targets::NODE,
                    url = %url,
                    maxconns = max_conns,
                    "WebSocket enabled"
                );
            }
            Some(Service::Http { handler, config }) => {
                zinfo!(
                    target: targets::NODE,
                    endpoint = %local_addr,
                    maxrequests = handler.server.max_concurrent_http_requests(),
                    maxconns = max_conns,
                    cors = %config.cors_allowed_origins.join(","),
                    vhosts = %config.vhosts.join(","),
                    "HTTP server started"
                );
            }
            None => {}
        }
        Ok(())
    }

    /// The service for a request that was let in.
    fn admitted_service(&self) -> Option<Arc<Service>> {
        self.service().or_else(|| self.leaving.read().clone())
    }

    /// Stops the server (see [`stop_servers`]).
    pub async fn stop(&self) {
        stop_servers(&[self]).await;
    }

    /// Closes the listener and the connections, once they have done what they were doing or have
    /// had `shutdown_timeout` for it, and forgets the address.
    async fn close(&self) {
        let _life = self.lifecycle.lock().await;
        let (running, shutdown_timeout) = {
            let mut st = self.state.lock();
            // Also when nothing was listening (`TestStopRPCClearsServersAfterFailedStart`).
            st.host.clear();
            st.port = 0;
            st.endpoint.clear();
            st.max_conns = 0;
            (st.running.take(), st.shutdown_timeout)
        };

        if let Some(running) = running {
            let local_addr = running.local_addr;
            running.graceful.cancel();
            // The listener goes with it.
            let _ = running.accept_handle.await;

            let drained = tokio::time::timeout(shutdown_timeout, running.conns.wait_idle()).await;
            if drained.is_err() {
                zdebug!(
                    target: targets::NODE,
                    endpoint = %local_addr,
                    timeout = ?shutdown_timeout,
                    "Closing connections that are still open"
                );
            }
            running.force_close.cancel();
            running.conns.wait_idle().await;
            running.refusals.wait_idle().await;

            zinfo!(
                target: targets::NODE,
                endpoint = %local_addr,
                "HTTP server stopped"
            );
        }
        // A WebSocket connection that was cut off leaves calls behind.
        let leaving = self.leaving.write().take();
        if let Some(leaving) = leaving {
            leaving.server().finished().await;
        }
    }
}

/// Stops `servers` (go-zenon-v1 `Server.Stop`): the calls of all of them end at once, then one
/// after the other closes its connections and waits for the calls on WebSockets. Returns when
/// nothing of their calls runs anymore, so that what they use can be closed.
///
/// None starts later either. On HTTP a call belongs to its connection, and ends with it unless it
/// runs on a thread, which [`CallThreads::idle`] waits for. On a WebSocket the loop that reads calls
/// waits for all that it has started, and [`Server::finished`] for the loop.
pub async fn stop_servers(servers: &[&HttpServer]) {
    for server in servers {
        server.end_calls();
    }
    for server in servers {
        server.close().await;
    }
    for server in servers {
        server.threads.idle().await;
    }
}

/// Connection [`Handler`] that passes requests to a running [`HttpServer`].
struct ServerRouter {
    server: Weak<HttpServer>,
    ws_only: bool,
}

impl ServerRouter {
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
        let service = self.server.upgrade().and_then(|server| server.service());
        match service.as_deref() {
            Some(Service::Http { handler, .. }) => handler
                .admit(head.method, head.uri, head.headers, head.content_length)
                .map(Some),
            Some(Service::Ws { handler, .. }) => {
                let (server, origins) = (&handler.server, &handler.origins);
                let remote = info.remote_addr.to_string();
                Err(answer_websocket_request(server, origins, head, remote))
            }
            None => Err(self.shutting_down()),
        }
    }

    fn call(&self, req: Request, _info: ConnInfo) -> BoxFuture<'static, Response> {
        let server = self.server.upgrade();
        match server
            .and_then(|server| server.admitted_service())
            .as_deref()
        {
            Some(Service::Http { handler, .. }) => {
                let handler = handler.clone();
                Box::pin(async move { handler.serve_admitted(req).await })
            }
            // Every request to a WebSocket listener is answered from its head.
            Some(Service::Ws { .. }) | None => Box::pin(std::future::ready(self.shutting_down())),
        }
    }
}

/// Go `net.Listen("tcp", endpoint)`: takes one address of the host, an IPv4 one if it has any. A
/// wildcard of either family, or no host at all, stands for both. The names that Go also takes for a
/// port cannot come up: `endpoint` is made with a number.
async fn listen(endpoint: &str) -> std::io::Result<TcpListener> {
    let invalid = |reason| std::io::Error::new(ErrorKind::InvalidInput, reason);
    let (host, port) = split_host_port(endpoint)
        .ok_or_else(|| invalid(format!("address {endpoint}: invalid address")))?;
    let Ok(number) = port.parse::<u16>() else {
        return Err(invalid(format!("address {port}: invalid port")));
    };
    let host = if host.is_empty() { "0.0.0.0" } else { host };
    let addrs: Vec<SocketAddr> = lookup_host((host, number)).await?.collect();
    let ipv4 = addrs.iter().find(|addr| addr.ip().to_canonical().is_ipv4());
    let Some(addr) = ipv4.or(addrs.first()) else {
        let reason = format!("no address for {endpoint}");
        return Err(std::io::Error::new(ErrorKind::NotFound, reason));
    };
    let ip = addr.ip().to_canonical();
    if ip.is_unspecified() {
        let both = TcpListener::bind((Ipv6Addr::UNSPECIFIED, addr.port())).await;
        let taken = [ErrorKind::AddrInUse, ErrorKind::PermissionDenied];
        let no_ipv6 = |err: &std::io::Error| ip.is_ipv4() && !taken.contains(&err.kind());
        if !both.as_ref().is_err_and(no_ipv6) {
            return both;
        }
    }
    match ip {
        IpAddr::V4(_) => TcpListener::bind((ip, addr.port())).await,
        IpAddr::V6(_) => TcpListener::bind(addr).await,
    }
}

/// Accepts the connections of a running [`HttpServer`].
struct Acceptor {
    listener: TcpListener,
    /// One for each open connection, and one for the next.
    slots: Arc<Semaphore>,
    per_ip: Option<Arc<IpLimit>>,
    handler: Arc<dyn Handler>,
    cfg: ConnConfig,
    graceful: CancellationToken,
    force_close: CancellationToken,
    conns: Arc<ConnTracker>,
    refusals: Arc<ConnTracker>,
}

impl Acceptor {
    async fn run(self) {
        let graceful = self.graceful.clone();
        tokio::select! {
            () = graceful.cancelled() => {}
            () = self.accept_all() => {}
        }
    }

    async fn accept_all(&self) {
        loop {
            // The connection cap is taken before `accept()` (Go `netutil.LimitListener`), so idle
            // keep-alive and slow-header connections hold their slot.
            let Ok(slot) = Arc::clone(&self.slots).acquire_owned().await else {
                return;
            };
            let accepted = loop {
                match self.listener.accept().await {
                    Ok((stream, addr)) => match self.admit(stream, addr) {
                        Some((stream, peer)) => break Ok((stream, addr, peer)),
                        None => continue,
                    },
                    Err(err) => break Err(err),
                }
            };
            match accepted {
                Ok((stream, addr, peer)) => self.serve(stream, addr, (slot, peer)),
                Err(err) => {
                    drop(slot);
                    zdebug!(target: targets::NODE, error = %err, "TCP accept error");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }

    /// Counts a connection for its IP, or ends it.
    fn admit(&self, io: TcpStream, addr: SocketAddr) -> Option<(TcpStream, Option<AdmittedPeer>)> {
        let Some(ref per_ip) = self.per_ip else {
            return Some((io, None));
        };
        match per_ip.judge(addr, &self.slots) {
            Verdict::Admitted(peer) => return Some((io, Some(peer))),
            Verdict::Refused(peer) => {
                // A stop does not give it time as it does the others.
                let refusal = self.refusals.track();
                let force = self.force_close.clone();
                tokio::spawn(async move {
                    let _refusal = refusal;
                    tokio::select! {
                        () = force.cancelled() => {}
                        () = peer.answer(io) => {}
                    }
                });
            }
            Verdict::Closed => {}
        }
        None
    }

    /// Serves a connection, which holds `slots` until it is closed.
    fn serve(&self, stream: TcpStream, remote_addr: SocketAddr, slots: impl Send + 'static) {
        let _ = stream.set_nodelay(true);
        let Ok(local_addr) = stream.local_addr() else {
            return;
        };
        let info = ConnInfo {
            remote_addr,
            local_addr,
        };
        let conn = self.conns.track();
        let handler = Arc::clone(&self.handler);
        let (graceful, force) = (self.graceful.clone(), self.force_close.clone());
        let served = serve_connection(stream, info, handler, self.cfg, graceful, force);
        tokio::spawn(async move {
            let _held = (slots, conn);
            served.await;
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
