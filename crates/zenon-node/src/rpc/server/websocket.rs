//! WebSocket JSON-RPC 2.0 server handler, origin validator, codec with idle pings, and WS client.
//!
//! 1:1 port of Go `rpc/server/websocket.go`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::base64::encode_base64;
use zenon_common::sync::Mutex as SyncMutex;
use zenon_common::zwarn;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::{parse_message, JsonRpcMessage, DEFAULT_WRITE_TIMEOUT};
use crate::rpc::server::server::Server;
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use crate::rpc::transport::http::{header, HeaderMap, Request, Response, StatusCode};
use crate::rpc::transport::url::parse_url;
use crate::rpc::transport::ws::{
    connect as ws_connect, CloseFrame, Message, WebSocket, WebSocketUpgrade, WsReader, WsWriter,
    CLOSE_NORMAL,
};
use crate::BoxFuture;

/// Maximum incoming WebSocket message size (15 MiB).
pub const WS_MESSAGE_SIZE_LIMIT: usize = 15 * 1024 * 1024;
/// Interval between idle WebSocket ping frames.
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(60);
/// Write timeout for a WebSocket ping frame.
pub const WS_PING_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reports whether an allowed-origin rule places no constraint on the browser origin's host:
/// `"*"`, or a rule that parses to an empty hostname (e.g. `"http://"` or `"http://:8546"`).
/// Empty rules are ignored and report `false`.
pub fn origin_rule_admits_any_host(rule: &str) -> bool {
    if rule == "*" {
        return true;
    }
    if rule.is_empty() {
        return false;
    }
    match parse_origin_url(rule) {
        Ok((_, hostname, _)) => hostname.is_empty(),
        Err(_) => false,
    }
}

/// Parses an origin or origin-rule string into `(scheme, hostname, port)` matching Go's
/// `parseOriginURL` (`net/url.Parse(strings.ToLower(origin))`).
pub fn parse_origin_url(origin: &str) -> Result<(String, String, String), String> {
    let lower = origin.to_ascii_lowercase();
    if lower.contains("://") {
        // Match Go net/url.Parse behavior for empty hosts like "http://" and "http://:8546",
        // which `url::Url::parse` rejects as EmptyHost.
        let (scheme, rest) = lower.split_once("://").unwrap();
        let mut scheme_bytes = scheme.bytes();
        let first_ok = scheme_bytes.next().is_some_and(|b| b.is_ascii_alphabetic());
        if !first_ok
            || !scheme_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(format!("invalid scheme in origin: {origin}"));
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let hostport = authority
            .rsplit_once('@')
            .map(|(_, hp)| hp)
            .unwrap_or(authority);
        let (hostname, port) = split_origin_host_port(hostport)?;
        return Ok((scheme.to_owned(), hostname, port));
    }

    // No "://": reject leading ':' (Go url.Parse returns "missing protocol scheme") and brackets.
    if lower.starts_with(':') || lower.contains('[') || lower.contains(']') {
        return Err(format!("invalid origin: {origin}"));
    }
    if let Some((host, port)) = lower.split_once(':') {
        if port.contains(':') || (!port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit())) {
            return Err(format!("invalid port in origin: {origin}"));
        }
        return Ok((String::new(), host.to_owned(), port.to_owned()));
    }
    Ok((String::new(), lower, String::new()))
}

fn split_origin_host_port(hostport: &str) -> Result<(String, String), String> {
    if hostport.is_empty() {
        return Ok((String::new(), String::new()));
    }
    if let Some(rest) = hostport.strip_prefix('[') {
        let Some((ipv6, after)) = rest.split_once(']') else {
            return Err(format!("missing ']' in host: {hostport}"));
        };
        if let Some(port) = after.strip_prefix(':') {
            if !port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid port in ipv6 hostport: {hostport}"));
            }
            return Ok((ipv6.to_owned(), port.to_owned()));
        }
        if after.is_empty() {
            return Ok((ipv6.to_owned(), String::new()));
        }
        return Err(format!("invalid ipv6 hostport: {hostport}"));
    }
    if hostport.contains('[') || hostport.contains(']') {
        return Err(format!("invalid bracket in host: {hostport}"));
    }
    if let Some((host, port)) = hostport.split_once(':') {
        if port.contains(':') || (!port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit())) {
            return Err(format!("invalid port in host: {hostport}"));
        }
        return Ok((host.to_owned(), port.to_owned()));
    }
    Ok((hostport.to_owned(), String::new()))
}

/// Checks whether a single origin rule allows `browser_origin`.
pub fn rule_allows_origin(allowed_origin: &str, browser_origin: &str) -> bool {
    let (allowed_scheme, allowed_hostname, allowed_port) = match parse_origin_url(allowed_origin) {
        Ok(parts) => parts,
        Err(err) => {
            zwarn!(target: zenon_common::logs::targets::RPC, spec = allowed_origin, error = %err, "Error parsing allowed origin specification");
            return false;
        }
    };
    let (browser_scheme, browser_hostname, browser_port) = match parse_origin_url(browser_origin) {
        Ok(parts) => parts,
        Err(err) => {
            zwarn!(target: zenon_common::logs::targets::RPC, origin = browser_origin, error = %err, "Error parsing browser Origin field");
            return false;
        }
    };
    if !allowed_scheme.is_empty() && allowed_scheme != browser_scheme {
        return false;
    }
    if !allowed_hostname.is_empty() && allowed_hostname != browser_hostname {
        return false;
    }
    if !allowed_port.is_empty() && allowed_port != browser_port {
        return false;
    }
    true
}

/// Reports whether any rule in `allowed_origins` permits `browser_origin`.
pub fn origin_is_allowed(allowed_origins: &HashSet<String>, browser_origin: &str) -> bool {
    allowed_origins
        .iter()
        .any(|rule| rule_allows_origin(rule, browser_origin))
}

/// Compiled WebSocket handshake origin validator.
#[derive(Clone, Debug)]
pub struct WsOriginValidator {
    origins: HashSet<String>,
    allow_all: bool,
}

impl WsOriginValidator {
    pub fn new(allowed_origins: &[String]) -> Self {
        let mut origins = HashSet::new();
        let mut allow_all = false;
        for origin in allowed_origins {
            if origin == "*" {
                allow_all = true;
            }
            if !origin.is_empty() {
                origins.insert(origin.clone());
            }
        }
        if origins.is_empty() {
            origins.insert("http://localhost".to_owned());
            if let Some(host) = crate::os_info::host_name() {
                if !host.is_empty() {
                    origins.insert(format!("http://{host}"));
                }
            }
        }
        Self { origins, allow_all }
    }

    /// Checks an HTTP upgrade request's `Origin` header.
    /// Requests without an `Origin` header are always allowed (non-browser clients).
    pub fn check_headers(&self, headers: &HeaderMap) -> bool {
        let Some(origin_val) = headers.get(header::ORIGIN) else {
            return true;
        };
        let origin = origin_val.to_str().unwrap_or("").to_ascii_lowercase();
        if self.allow_all || origin_is_allowed(&self.origins, &origin) {
            return true;
        }
        zwarn!(target: zenon_common::logs::targets::RPC, origin = %origin, "Rejected WebSocket connection");
        false
    }
}

/// Handles a WebSocket JSON-RPC upgrade request, checking `allowed_origins` before upgrading.
pub async fn handle_websocket_upgrade(
    server: Arc<Server>,
    validator: &WsOriginValidator,
    ws: WebSocketUpgrade,
    headers: &HeaderMap,
    remote_addr: String,
) -> Response {
    if !validator.check_headers(headers) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body("websocket: request origin not allowed\n")
            .expect("valid 403 response");
    }
    ws.max_message_size(WS_MESSAGE_SIZE_LIMIT)
        .on_upgrade(move |socket| async move {
            let codec = WebsocketCodec::new(socket, remote_addr);
            server.serve_codec(codec, CodecOption(0)).await;
        })
}

/// Prepares client WebSocket URL and headers (extracting `Origin` and URL userinfo Basic Auth).
pub fn ws_client_headers(
    endpoint: &str,
    origin: &str,
) -> Result<(String, Vec<(String, String)>), RpcCallError> {
    let parsed = parse_url(endpoint).map_err(|e| RpcCallError::Transport(e.to_string()))?;
    let mut headers = Vec::new();
    if !origin.is_empty() {
        headers.push(("origin".to_owned(), origin.to_owned()));
    }
    if parsed.has_userinfo() {
        let userinfo = match parsed.password {
            Some(ref pass) => format!("{}:{pass}", parsed.username),
            None => parsed.username.clone(),
        };
        let b64 = encode_base64(userinfo.as_bytes());
        headers.push(("authorization".to_owned(), format!("Basic {b64}")));
    }
    Ok((parsed.without_userinfo(), headers))
}

/// `ServerCodec` over an RFC 6455 WebSocket (server- or client-side) with an idle ping loop.
pub struct WebsocketCodec {
    remote: String,
    rx: AsyncMutex<WsReader>,
    tx: Arc<AsyncMutex<WsWriter>>,
    close_token: CancellationToken,
    conn_closed: AtomicBool,
    fail_err: SyncMutex<Option<RpcCallError>>,
    close_code: SyncMutex<u16>,
    ping_reset: mpsc::Sender<()>,
    ping_handle: SyncMutex<Option<JoinHandle<()>>>,
}

impl WebsocketCodec {
    /// Wraps an established WebSocket and starts its idle ping loop.
    pub fn new(ws: WebSocket, remote: String) -> Arc<Self> {
        let (sink, stream) = ws.split();
        let tx = Arc::new(AsyncMutex::new(sink));
        let close_token = CancellationToken::new();
        let (ping_reset, mut ping_rx) = mpsc::channel::<()>(1);

        let codec = Arc::new(Self {
            remote,
            rx: AsyncMutex::new(stream),
            tx: Arc::clone(&tx),
            close_token: close_token.clone(),
            conn_closed: AtomicBool::new(false),
            fail_err: SyncMutex::new(None),
            close_code: SyncMutex::new(CLOSE_NORMAL),
            ping_reset,
            ping_handle: SyncMutex::new(None),
        });

        let weak = Arc::downgrade(&codec);
        let handle = tokio::spawn(async move {
            let sleep = tokio::time::sleep(WS_PING_INTERVAL);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = close_token.cancelled() => return,
                    res = ping_rx.recv() => {
                        if res.is_none() {
                            return;
                        }
                        sleep.as_mut().reset(tokio::time::Instant::now() + WS_PING_INTERVAL);
                    }
                    () = &mut sleep => {
                        let write_res = tokio::time::timeout(WS_PING_WRITE_TIMEOUT, async {
                            let mut sink = tx.lock().await;
                            sink.send(Message::Ping(Vec::new())).await
                        }).await;
                        let failed = match write_res {
                            Ok(Ok(())) => None,
                            Ok(Err(e)) => Some(RpcCallError::Transport(e.to_string())),
                            Err(_) => Some(RpcCallError::Transport("ping write timeout".to_owned())),
                        };
                        if let Some(err) = failed {
                            if let Some(c) = weak.upgrade() {
                                c.abort(err);
                            }
                            return;
                        }
                        sleep.as_mut().reset(tokio::time::Instant::now() + WS_PING_INTERVAL);
                    }
                }
            }
        });
        *codec.ping_handle.lock() = Some(handle);
        codec
    }

    /// Dials `endpoint` (`ws://`), sending `origin` and URL userinfo as Basic auth.
    pub async fn connect(endpoint: &str, origin: &str) -> Result<Arc<Self>, RpcCallError> {
        let (clean_url, extra_headers) = ws_client_headers(endpoint, origin)?;
        let ws = ws_connect(&clean_url, &extra_headers, WS_MESSAGE_SIZE_LIMIT)
            .await
            .map_err(|e| RpcCallError::Transport(e.to_string()))?;
        Ok(Self::new(ws, clean_url))
    }

    fn failed(&self) -> Option<RpcCallError> {
        self.fail_err.lock().clone()
    }

    async fn send_with_timeout(&self, msg: Message, dur: Duration) -> Result<(), RpcCallError> {
        match tokio::time::timeout(dur, async {
            let mut sink = self.tx.lock().await;
            sink.send(msg).await
        })
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(RpcCallError::Transport(e.to_string())),
            Err(_) => Err(RpcCallError::Transport("i/o timeout".to_owned())),
        }
    }
}

impl JsonWriter for WebsocketCodec {
    fn write_json(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        encoded: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if let Some(err) = self.failed() {
                return Err(err);
            }
            let dur = timeout.unwrap_or(DEFAULT_WRITE_TIMEOUT);
            let res = tokio::select! {
                () = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
                () = self.close_token.cancelled() => Err(RpcCallError::Transport("connection closed".to_owned())),
                r = self.send_with_timeout(Message::Text(encoded), dur) => r,
            };
            match res {
                Ok(()) => {
                    let _ = self.ping_reset.try_send(());
                    Ok(())
                }
                Err(err) => {
                    self.abort(err.clone());
                    Err(err)
                }
            }
        })
    }

    fn closed(&self) -> CancellationToken {
        self.close_token.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }

    fn abort(&self, err: RpcCallError) {
        {
            let mut guard = self.fail_err.lock();
            if guard.is_some() {
                return;
            }
            *guard = Some(err);
        }
        self.close();
    }
}

impl ServerCodec for WebsocketCodec {
    fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
        Box::pin(async move {
            loop {
                let next_msg = tokio::select! {
                    () = self.close_token.cancelled() => return Err(CodecReadError::Eof),
                    msg = async {
                        let mut rx = self.rx.lock().await;
                        rx.recv().await
                    } => msg,
                };
                match next_msg {
                    None => return Err(CodecReadError::Eof),
                    Some(Err(e)) => {
                        if let Some(code) = e.close_code() {
                            *self.close_code.lock() = code;
                        }
                        return Err(CodecReadError::Io(e.to_string()));
                    }
                    Some(Ok(Message::Text(txt))) => return parse_message(txt.as_bytes()),
                    Some(Ok(Message::Binary(bin))) => return parse_message(&bin),
                    Some(Ok(Message::Ping(payload))) => {
                        let pong_res = tokio::select! {
                            () = self.close_token.cancelled() => return Err(CodecReadError::Eof),
                            r = self.send_with_timeout(Message::Pong(payload), WS_PING_WRITE_TIMEOUT) => r,
                        };
                        if let Err(err) = pong_res {
                            let msg = err.to_string();
                            self.abort(err);
                            return Err(CodecReadError::Io(msg));
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        if let Some(CloseFrame { code, .. }) = frame {
                            *self.close_code.lock() = code;
                        }
                        return Err(CodecReadError::Eof);
                    }
                }
            }
        })
    }

    fn close(&self) {
        self.close_token.cancel();
        if self.conn_closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = Arc::clone(&self.tx);
        let code = *self.close_code.lock();
        tokio::spawn(async move {
            let _ = tokio::time::timeout(WS_PING_WRITE_TIMEOUT, async {
                let mut sink = tx.lock().await;
                let _ = sink
                    .send(Message::Close(Some(CloseFrame {
                        code,
                        reason: String::new(),
                    })))
                    .await;
                sink.shutdown().await;
            })
            .await;
        });
        if let Some(handle) = self.ping_handle.lock().take() {
            handle.abort();
        }
    }
}

/// Helper to check whether an HTTP request asks for a WebSocket upgrade.
pub fn is_websocket_request(req: &Request) -> bool {
    req.headers().has_token(header::CONNECTION, "upgrade")
        && req
            .headers()
            .get_str(header::UPGRADE)
            .is_some_and(|s| s.eq_ignore_ascii_case("websocket"))
}
