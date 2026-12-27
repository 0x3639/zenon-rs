//! HTTP and WebSocket JSON-RPC server stack, outermost admission control, gzip compression,
//! CORS/VHost policies, TCP connection caps, and per-IP WebSocket limiting (`node/rpcstack.go`).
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
use zenon_common::{zdebug, zerror, zinfo, zwarn};

use crate::node::config::join_host_port;
use crate::node::defaults::{DEFAULT_MAX_HTTP_CONNECTIONS, DEFAULT_MAX_WS_CONNECTIONS};
use crate::node::errors::NodeError;
use crate::node::rpc_exposure::ListenerExposure;
use crate::rpc::server::{
    is_websocket_request, overloaded_http_response, serve_admitted_http, Api, CodecOption,
    HttpAdmittedMarker, HttpTimeouts, Server, WebsocketCodec, WsOriginValidator,
    DEFAULT_HTTP_TIMEOUTS, MAX_REQUEST_CONTENT_LENGTH, METADATA_API, WS_MESSAGE_SIZE_LIMIT,
};
use crate::rpc::transport::conn::{
    serve_connection, ConnConfig, ConnInfo, ConnTracker, Handler, RequestHead,
    DEFAULT_MAX_HEADER_BYTES,
};
use crate::rpc::transport::gzip::gzip;
use crate::rpc::transport::http::{
    body_allowed_for_status, header, BoxFuture, HeaderMap, HeaderValue, Method, Request, Response,
    ResponseGuard, StatusCode, Uri, Version,
};
use crate::rpc::transport::ws::WebSocketUpgrade;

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
    pub prefix: String,
}

/// JSON-RPC over WebSocket server configuration (`node.wsConfig`).
#[derive(Clone, Debug, Default)]
pub struct WsConfig {
    pub origins: Vec<String>,
    pub modules: Vec<String>,
    pub max_subscriptions_per_conn: usize,
    /// Bounds concurrent WebSocket connections per remote IP. `0` disables the per-IP cap.
    pub max_connections_per_ip: usize,
    /// Bounds TCP connections on a WebSocket-only listener. `0` selects
    /// `DEFAULT_MAX_WS_CONNECTIONS`; negative removes the cap. Ignored on a shared HTTP port.
    pub max_connections: i64,
    pub prefix: String,
}

/// Maps a configured connection cap to the effective listener cap:
/// `0` selects `default_cap`, negative removes the cap (`0`), positive is used as-is.
pub fn effective_max_connections(n: i64, default_cap: usize) -> usize {
    match n.cmp(&0) {
        std::cmp::Ordering::Equal => default_cap,
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Greater => (n as usize).min(Semaphore::MAX_PERMITS),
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

/// Exact `rs/cors` v1.8.2 origin matching policy (`newCorsHandler` in `node/rpcstack.go`).
#[derive(Clone, Debug)]
pub struct CorsPolicy {
    enabled: bool,
    allow_all: bool,
    exact_origins: HashSet<String>,
    wildcard_origins: Vec<(String, String)>,
}

impl CorsPolicy {
    pub fn new(allowed_origins: &[String]) -> Self {
        if allowed_origins.is_empty() {
            return Self {
                enabled: false,
                allow_all: false,
                exact_origins: HashSet::new(),
                wildcard_origins: Vec::new(),
            };
        }
        let mut allow_all = false;
        let mut exact_origins = HashSet::new();
        let mut wildcard_origins = Vec::new();
        for origin in allowed_origins {
            let lower = origin.to_ascii_lowercase();
            if lower == "*" {
                allow_all = true;
                exact_origins.clear();
                wildcard_origins.clear();
                break;
            } else if let Some(idx) = lower.find('*') {
                wildcard_origins.push((lower[..idx].to_owned(), lower[idx + 1..].to_owned()));
            } else {
                exact_origins.insert(lower);
            }
        }
        Self {
            enabled: true,
            allow_all,
            exact_origins,
            wildcard_origins,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_origin_allowed(&self, origin: &str) -> bool {
        if !self.enabled {
            return false;
        }
        if self.allow_all {
            return true;
        }
        let lower = origin.to_ascii_lowercase();
        if self.exact_origins.contains(&lower) {
            return true;
        }
        self.wildcard_origins.iter().any(|(prefix, suffix)| {
            lower.len() >= prefix.len() + suffix.len()
                && lower.starts_with(prefix.as_str())
                && lower.ends_with(suffix.as_str())
        })
    }

    fn is_method_allowed(method: &str) -> bool {
        method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
    }

    /// Handles a CORS preflight request (`OPTIONS` with `Access-Control-Request-Method`)
    /// when CORS is enabled, returning `Some(Response)` if handled.
    pub fn handle_preflight(&self, req: &Request) -> Option<Response> {
        self.handle_preflight_parts(req.method(), req.headers())
    }

    /// [`CorsPolicy::handle_preflight`] over a request method and headers.
    pub fn handle_preflight_parts(&self, method: &Method, headers: &HeaderMap) -> Option<Response> {
        if !self.enabled {
            return None;
        }
        if *method != Method::OPTIONS {
            return None;
        }
        let req_method = headers
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())?;

        let mut resp = Response::with_status(StatusCode::NO_CONTENT);
        let h = resp.headers_mut();
        h.append(header::VARY, "Origin");
        h.append(header::VARY, "Access-Control-Request-Method");
        h.append(header::VARY, "Access-Control-Request-Headers");

        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if !origin.is_empty()
                && self.is_origin_allowed(origin)
                && Self::is_method_allowed(req_method)
            {
                let allow_origin = if self.allow_all { "*" } else { origin };
                if let Ok(val) = HeaderValue::try_from_str(allow_origin) {
                    h.append(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
                }
                if let Ok(val) = HeaderValue::try_from_str(&req_method.to_ascii_uppercase()) {
                    h.append(header::ACCESS_CONTROL_ALLOW_METHODS, val);
                }
                if let Some(req_hdrs) = headers
                    .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
                    .and_then(|v| v.to_str().ok())
                {
                    if !req_hdrs.is_empty() {
                        if let Ok(val) = HeaderValue::try_from_str(req_hdrs) {
                            h.append(header::ACCESS_CONTROL_ALLOW_HEADERS, val);
                        }
                    }
                }
                h.append(header::ACCESS_CONTROL_MAX_AGE, "600");
            }
        }
        Some(resp)
    }

    /// Applies actual-request CORS response headers to `resp`.
    pub fn apply_actual_headers(&self, req_headers: &HeaderMap, resp: &mut Response) {
        if !self.enabled {
            return;
        }
        resp.headers_mut()
            .append(header::VARY, HeaderValue::from_static("Origin"));
        let Some(origin) = req_headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        else {
            return;
        };
        if origin.is_empty() || !self.is_origin_allowed(origin) {
            return;
        }
        let allow_origin = if self.allow_all { "*" } else { origin };
        if let Ok(val) = HeaderValue::try_from_str(allow_origin) {
            resp.headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
        }
    }

    /// Serves an admission-refused request through the same CORS policy (`node/rpcstack.go:392`).
    pub fn serve_overloaded(&self, req: &Request) -> Response {
        self.serve_overloaded_parts(req.method(), req.headers())
    }

    /// [`CorsPolicy::serve_overloaded`] over a request method and headers.
    pub fn serve_overloaded_parts(&self, method: &Method, headers: &HeaderMap) -> Response {
        if let Some(preflight) = self.handle_preflight_parts(method, headers) {
            return preflight;
        }
        let mut resp = overloaded_http_response();
        self.apply_actual_headers(headers, &mut resp);
        resp
    }
}

/// Virtual-host `Host` header validator preventing DNS rebinding (`virtualHostHandler`).
#[derive(Clone, Debug)]
pub struct VHostPolicy {
    vhosts: HashSet<String>,
}

impl VHostPolicy {
    pub fn new(vhosts: &[String]) -> Self {
        let set = vhosts.iter().map(|h| h.to_ascii_lowercase()).collect();
        Self { vhosts: set }
    }

    /// Validates the request host (`r.Host`: the absolute-form request-URI authority when
    /// present, else the `Host` header), returning `Err(403)` if disallowed
    /// (`virtualHostHandler.ServeHTTP`).
    pub fn check(&self, req: &Request) -> Result<(), Box<Response>> {
        let request_host = go_request_host(req.uri(), req.headers());
        if request_host.is_empty() {
            // A browser always sets the Host header, so an empty one is served.
            return Ok(());
        }
        // `net.SplitHostPort` failing (no port, too many colons, bare `[::1]`) keeps the raw
        // value, which is then neither an IP literal nor a listed virtual host.
        let host = match go_split_host_port(&request_host) {
            Some((host, _)) => host,
            None => request_host.as_str(),
        };
        if host.parse::<IpAddr>().is_ok() {
            return Ok(());
        }
        if self.vhosts.contains("*") || self.vhosts.contains(&host.to_ascii_lowercase()) {
            return Ok(());
        }
        Err(Box::new(
            Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body("invalid host specified\n")
                .expect("valid 403 response"),
        ))
    }
}

/// Go `http.Request.Host`: the absolute-form request-URI authority when present (Go
/// `readRequest` sets `req.Host = req.URL.Host` and drops the `Host` header), else the `Host`
/// header value.
fn go_request_host(uri: &Uri, headers: &HeaderMap) -> String {
    if let Some(authority) = uri.authority() {
        return authority.to_owned();
    }
    headers
        .get(header::HOST)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default()
}

/// Byte set accepted in a `Host` header (`httpguts.ValidHostHeader` / `validHostByte`).
fn valid_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'$'
                | b'%'
                | b'&'
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'-'
                | b'.'
                | b':'
                | b';'
                | b'='
                | b'['
                | b'\''
                | b']'
                | b'_'
                | b'~'
        )
}

/// Go `net/http` server request-level `Host` validation performed before any handler runs
/// (`server.go` `readRequest`): an HTTP/1.1 request needs exactly one `Host` header whose value
/// passes `httpguts.ValidHostHeader` — also when its target is absolute-form (Go checks the
/// header, not `URL.Host`). Violations are answered with `400 Bad Request` and the
/// connection is closed, exactly like Go's `badRequestError`.
pub(crate) fn go_server_host_precheck(
    method: &Method,
    version: Version,
    headers: &HeaderMap,
) -> Result<(), Box<Response>> {
    let hosts: Vec<&HeaderValue> = headers.get_all(header::HOST).iter().collect();
    let msg = if hosts.len() > 1 {
        Some("too many Host headers")
    } else if hosts.len() == 1 && !hosts[0].as_bytes().iter().copied().all(valid_host_byte) {
        Some("malformed Host header")
    } else if hosts.is_empty() && version == Version::HTTP_11 && *method != Method::CONNECT {
        // Go requires the `Host` header on every HTTP/1.1 request, absolute-form included.
        Some("missing required Host header")
    } else {
        None
    };
    match msg {
        None => Ok(()),
        Some(msg) => Err(Box::new(
            Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(header::CONNECTION, "close")
                .body(format!("400 Bad Request: {msg}"))
                .expect("valid 400 response"),
        )),
    }
}

/// Exact port of Go `net.SplitHostPort`: returns `None` on every error Go reports (missing
/// port, too many colons, missing `]`, misplaced brackets).
pub(crate) fn go_split_host_port(hostport: &str) -> Option<(&str, &str)> {
    let bytes = hostport.as_bytes();
    let i = hostport.rfind(':')?;
    let (host, j, k);
    if bytes.first() == Some(&b'[') {
        let end = hostport.find(']')?;
        if end + 1 == hostport.len() {
            return None; // missing port
        }
        if end + 1 == i {
            // `[host]:port`
        } else if bytes[end + 1] == b':' {
            return None; // too many colons
        } else {
            return None; // missing port
        }
        host = &hostport[1..end];
        j = 1;
        k = end + 1;
    } else {
        host = &hostport[..i];
        if host.contains(':') {
            return None; // too many colons
        }
        // Go leaves j, k = 0, 0 here: no bracket may appear anywhere.
        j = 0;
        k = 0;
    }
    if hostport[j..].contains('[') || hostport[k..].contains(']') {
        return None;
    }
    Some((host, &hostport[i + 1..]))
}

/// Zeroed `HttpTimeouts` value (`rpc.HTTPTimeouts{}` in Go `node/rpcstack.go:202`).
const ZERO_HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    read_timeout: Duration::ZERO,
    write_timeout: Duration::ZERO,
    idle_timeout: Duration::ZERO,
};

/// Installed HTTP JSON-RPC handler bundle (outermost admission + gzip + vhost + cors + rpc).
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

    /// The CORS policy applied to this handler's responses.
    pub fn cors(&self) -> &CorsPolicy {
        &self.cors
    }

    #[cfg(test)]
    pub(crate) fn with_on_done<F: Fn() + Send + Sync + 'static>(&self, f: F) -> Self {
        let mut cloned = self.clone();
        cloned.on_done = Some(Arc::new(f));
        cloned
    }

    /// Takes an admission slot or answers with the CORS-aware `503`/`-32005` refusal
    /// (admission is outermost, `node/rpcstack.go:384-395`).
    pub(crate) fn admit_parts(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<ResponseGuard, Response> {
        match self.server.try_acquire_http_slot() {
            Some(permit) => Ok(Box::new(permit)),
            None => Err(self.cors.serve_overloaded_parts(method, headers)),
        }
    }

    /// Serves one HTTP JSON-RPC request through the full stack:
    /// `Admission (outermost) -> Gzip -> VHost -> CORS -> RPC`. The admission slot is attached
    /// to the returned response, so it stays held until the (possibly gzipped) response has
    /// been written by the connection or the response is dropped.
    pub async fn serve(&self, req: Request) -> Response {
        let permit = match self.admit_parts(req.method(), req.headers()) {
            Ok(permit) => permit,
            Err(refusal) => return refusal,
        };
        let mut resp = self.serve_admitted(req).await;
        resp.attach_guard(permit);
        resp
    }

    /// Serves a request whose admission slot the caller already holds.
    pub(crate) async fn serve_admitted(&self, mut req: Request) -> Response {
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

        let method_is_head = *req.method() == Method::HEAD;
        let wants_gzip = req
            .headers()
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("gzip"));
        let req_headers = req.headers().clone();

        let mut resp = match self.vhost.check(&req) {
            Err(forbidden) => *forbidden,
            Ok(()) => {
                if let Some(preflight) = self.cors.handle_preflight(&req) {
                    preflight
                } else {
                    req.extensions_mut()
                        .insert(HttpAdmittedMarker::for_server(&self.server));
                    let mut inner = serve_admitted_http(&self.server, req).await;
                    self.cors.apply_actual_headers(&req_headers, &mut inner);
                    inner
                }
            }
        };

        // RFC 9110 §15.3.5 / Go `net/http` `bodyAllowedForStatus`: never attach a gzipped body
        // (nor `Content-Encoding: gzip`) to 1xx / 204 / 304 or HEAD responses.
        if method_is_head || !body_allowed_for_status(resp.status()) {
            resp.headers_mut().remove(header::CONTENT_ENCODING);
            if !body_allowed_for_status(resp.status()) {
                resp.set_body(Vec::new());
            }
            return resp;
        }

        if wants_gzip {
            let compressed = gzip(resp.body().as_bytes());
            resp.headers_mut().remove(header::CONTENT_LENGTH);
            resp.headers_mut()
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            resp.set_body(compressed);
        }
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
    match go_split_host_port(remote_addr) {
        Some((host, _)) => host,
        None => remote_addr,
    }
}

/// Installed WebSocket JSON-RPC handler bundle.
#[derive(Clone)]
pub struct WsRpcHandler {
    pub(crate) server: Arc<Server>,
    validator: WsOriginValidator,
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
            validator: WsOriginValidator::new(origins),
            per_ip_limiter,
        }
    }

    pub fn server(&self) -> &Arc<Server> {
        &self.server
    }

    pub async fn serve(&self, req: Request, remote_addr: String) -> Response {
        let ip_guard = if let Some(ref limiter) = self.per_ip_limiter {
            let ip = ws_remote_ip(&remote_addr).to_owned();
            if !limiter.admit(&ip) {
                return Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                    .body("too many WebSocket connections from this address\n")
                    .expect("valid 429 response");
            }
            Some(WsIpGuard {
                limiter: Arc::clone(limiter),
                ip,
            })
        } else {
            None
        };

        if !self.validator.check_headers(req.headers()) {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body("websocket: request origin not allowed\n")
                .expect("valid 403 response");
        }

        let ws = match WebSocketUpgrade::from_request(&req) {
            Ok(ws) => ws,
            Err(rejection) => return rejection,
        };

        // Once upgraded, WebSocket connections are exempt from HTTP read/write/idle timeouts
        // (Go `node/rpcstack.go:221`; liveness uses ping/pong instead): the connection loop
        // hands the socket over and applies no further HTTP deadlines.
        let server = Arc::clone(&self.server);
        ws.max_message_size(WS_MESSAGE_SIZE_LIMIT)
            .on_upgrade(move |socket| async move {
                let _ip_guard = ip_guard;
                let codec = WebsocketCodec::new(socket, remote_addr);
                server.serve_codec(codec, CodecOption(0)).await;
            })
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
    ws_handler: RwLock<Option<WsRpcHandler>>,
}

impl HttpServer {
    pub fn new(timeouts: HttpTimeouts) -> Arc<Self> {
        Arc::new(Self {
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

        let srv = Server::new();
        srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
        srv.set_max_concurrent_http_requests(config.max_concurrent_requests);
        register_apis_from_whitelist(apis, &config.modules, &srv, false)?;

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

        let srv = Server::new();
        srv.set_max_subscriptions_per_conn(config.max_subscriptions_per_conn);
        register_apis_from_whitelist(apis, &config.modules, &srv, false)?;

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

        let (endpoint, max_conns, timeouts, http_allowed, ws_allowed, http_cfg, ws_cfg, max_reqs) = {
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
                st.ws_config.clone(),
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
        };
        let handler: Arc<dyn Handler> = Arc::new(ServerRouter {
            server: Arc::downgrade(self),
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
            let url = format!("ws://{}{}", local_addr, ws_cfg.prefix);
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
                prefix = %http_cfg.prefix,
                maxrequests = max_reqs,
                maxconns = max_conns,
                cors = %http_cfg.cors_allowed_origins.join(","),
                vhosts = %http_cfg.vhosts.join(","),
                "HTTP server started"
            );
        }
        Ok(())
    }

    /// Which handler a request is routed to.
    fn route_kind(&self, method_headers: (&Method, &HeaderMap), path: &str) -> Route {
        let (method, headers) = method_headers;
        if let Some(ws) = self.ws_handler.read().clone() {
            if is_websocket_head(method, headers) {
                let ws_prefix = self.state.lock().ws_config.prefix.clone();
                if check_path(path, &ws_prefix) {
                    return Route::Ws(ws);
                }
                return Route::EmptyOk;
            }
        }
        if let Some(rpc) = self.http_handler.read().clone() {
            let http_prefix = self.state.lock().http_config.prefix.clone();
            if check_path(path, &http_prefix) {
                return Route::Http(rpc);
            }
        }
        Route::NotFound
    }

    /// Stops the HTTP/WebSocket server, closing active WebSocket connections immediately,
    /// draining HTTP up to `shutdown_timeout`, force-closing any lingering sockets past the
    /// bound, and clearing handlers & endpoint state (`httpServer.stop` / `doStop`).
    pub async fn stop(&self) {
        let _life = self.lifecycle.lock().await;
        self.do_stop_locked().await;
    }

    async fn do_stop_locked(&self) {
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
    EmptyOk,
    NotFound,
}

fn is_websocket_head(method: &Method, headers: &HeaderMap) -> bool {
    let _ = method;
    headers.has_token(header::CONNECTION, "upgrade")
        && headers
            .get_str(header::UPGRADE)
            .is_some_and(|s| s.eq_ignore_ascii_case("websocket"))
}

/// Connection [`Handler`] routing requests of a running [`HttpServer`].
struct ServerRouter {
    server: Weak<HttpServer>,
}

impl Handler for ServerRouter {
    fn admit(
        &self,
        head: &RequestHead<'_>,
        _info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        // Go `net/http` rejects malformed/duplicate/missing Host headers before any handler.
        go_server_host_precheck(head.method, head.version, head.headers).map_err(|bad| *bad)?;
        let Some(server) = self.server.upgrade() else {
            return Ok(None);
        };
        match server.route_kind((head.method, head.headers), head.uri.path()) {
            Route::Http(rpc) => rpc.admit_parts(head.method, head.headers).map(Some),
            _ => Ok(None),
        }
    }

    fn call(&self, req: Request, info: ConnInfo) -> BoxFuture<'static, Response> {
        let server = self.server.upgrade();
        Box::pin(async move {
            let Some(server) = server else {
                return Response::with_status(StatusCode::SERVICE_UNAVAILABLE);
            };
            let route = server.route_kind((req.method(), req.headers()), req.uri().path());
            match route {
                Route::Http(rpc) => rpc.serve_admitted(req).await,
                Route::Ws(ws) if is_websocket_request(&req) => {
                    ws.serve(req, info.remote_addr.to_string()).await
                }
                Route::Ws(_) | Route::EmptyOk => Response::with_status(StatusCode::OK),
                Route::NotFound => Response::with_status(StatusCode::NOT_FOUND),
            }
        })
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

/// Checks whether a request URL path matches the configured RPC path prefix (`node.checkPath`).
pub fn check_path(req_path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return req_path == "/";
    }
    req_path.starts_with(prefix)
}

/// Validates an RPC path prefix option (`node.validatePrefix`).
pub fn validate_prefix(what: &str, path: &str) -> Result<(), NodeError> {
    if path.is_empty() {
        return Ok(());
    }
    if !path.starts_with('/') {
        return Err(NodeError::Other(format!(
            "{what} RPC path prefix {path:?} does not contain leading \"/\""
        )));
    }
    if path.contains(['?', '#']) {
        return Err(NodeError::Other(format!(
            "{what} RPC path prefix {path:?} contains URL meta-characters"
        )));
    }
    Ok(())
}

/// Checks module availability and registers whitelisted APIs on `srv` (`RegisterApisFromWhitelist`).
pub fn register_apis_from_whitelist(
    apis: &[Api],
    modules: &[String],
    srv: &Server,
    expose_all: bool,
) -> Result<(), NodeError> {
    let (bad, available) = check_module_availability(modules, apis);
    if !bad.is_empty() {
        zerror!(target: targets::NODE, unavailable = ?bad, available = ?available, "Unavailable modules in HTTP API list");
    }
    let whitelist: HashSet<&str> = modules.iter().map(String::as_str).collect();
    for api in apis {
        if expose_all
            || whitelist.contains(api.namespace.as_str())
            || (whitelist.is_empty() && api.public)
        {
            srv.register_name(&api.namespace, api.service.as_ref())
                .map_err(|e| NodeError::Other(e.to_string()))?;
        }
    }
    Ok(())
}

/// Reports unavailable modules and available namespaces (`node.checkModuleAvailability`).
pub fn check_module_availability(modules: &[String], apis: &[Api]) -> (Vec<String>, Vec<String>) {
    let mut available_set = HashSet::new();
    let mut available = Vec::new();
    for api in apis {
        if available_set.insert(api.namespace.as_str()) {
            available.push(api.namespace.clone());
        }
    }
    let mut bad = Vec::new();
    for name in modules {
        if !available_set.contains(name.as_str()) && name != METADATA_API {
            bad.push(name.clone());
        }
    }
    (bad, available)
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
