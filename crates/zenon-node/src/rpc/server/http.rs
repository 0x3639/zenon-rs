//! HTTP JSON-RPC 2.0 server handler, admission middleware, request validation, and HTTP client helpers.
//!
//! 1:1 port of Go `rpc/server/http.go`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::transport::client as http_client;
use crate::rpc::transport::conn::{BodyOverflow, ConnInfo, Handler, RequestHead};
use crate::rpc::transport::http::{
    header, to_bytes, Body, BoxFuture, HeaderMap, Method, Request, Response, ResponseGuard,
    StatusCode,
};
use crate::rpc::transport::url::parse_url;

use crate::rpc::server::errors::{HttpError, RpcCallError};
use crate::rpc::server::json::{error_message, JsonRpcMessage};
use crate::rpc::server::server::Server;
use crate::rpc::server::service::RpcContext;

/// Maximum accepted HTTP JSON-RPC request body size (5 MiB).
pub const MAX_REQUEST_CONTENT_LENGTH: usize = 1024 * 1024 * 5;
/// Canonical JSON-RPC content type.
pub const CONTENT_TYPE: &str = "application/json";
/// Maximum non-2xx HTTP error response body retained in `HttpError.body` (64 KiB).
pub const MAX_HTTP_ERROR_BODY_SIZE: usize = 64 * 1024;

/// Accepted request `Content-Type` media types (matching Go `acceptedContentTypes`).
pub const ACCEPTED_CONTENT_TYPES: &[&str] = &[
    CONTENT_TYPE,
    "application/json-rpc",
    "application/jsonrequest",
];

pub const ERR_INVALID_BATCH_RESPONSE: &str = "invalid batch response";
pub const ERR_MISSING_BATCH_RESPONSE: &str =
    "response batch did not contain a response to this call";

/// Configuration timeouts for the HTTP RPC server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        DEFAULT_HTTP_TIMEOUTS
    }
}

/// Default HTTP RPC server timeouts matching Go `DefaultHTTPTimeouts`.
pub const DEFAULT_HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    read_timeout: Duration::from_secs(30),
    write_timeout: Duration::from_secs(30),
    idle_timeout: Duration::from_secs(120),
};

/// Request extension marker indicating the request already holds an HTTP admission slot
/// for the matching `Server` pointer (prevents double-acquiring when middleware wraps `serve_http`).
#[derive(Clone, Copy)]
pub struct HttpAdmittedMarker {
    server_ptr: usize,
}

impl HttpAdmittedMarker {
    pub fn for_server(server: &Server) -> Self {
        Self {
            server_ptr: server as *const Server as usize,
        }
    }

    pub fn matches(&self, server: &Server) -> bool {
        self.server_ptr == (server as *const Server as usize)
    }
}

/// Builds the HTTP 503 response with `Content-Type: application/json`, `Connection: close`,
/// and JSON-RPC error code `-32005` (`id: null`), matching Go `OverloadedHTTP`.
pub fn overloaded_http_response() -> Response {
    let err = error_message(&RpcCallError::server_overloaded());
    let mut body = serde_json::to_vec(&err).unwrap_or_default();
    body.push(b'\n');
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .header(header::CONNECTION, "close")
        .body(Body::from(body))
        .expect("valid overloaded response")
}

/// Validates an incoming HTTP JSON-RPC request method, Content-Length, and Content-Type.
///
/// Mirrors Go `validateRequest`.
pub fn validate_request(
    method: &Method,
    headers: &HeaderMap,
    content_length: Option<u64>,
) -> Result<(), (StatusCode, String)> {
    if *method == Method::PUT || *method == Method::DELETE {
        return Err((
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".to_owned(),
        ));
    }
    if let Some(len) = content_length {
        if len > MAX_REQUEST_CONTENT_LENGTH as u64 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("content length too large ({len}>{MAX_REQUEST_CONTENT_LENGTH})"),
            ));
        }
    }
    if *method == Method::OPTIONS {
        return Ok(());
    }
    if let Some(ct) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(media_type) = parse_media_type(ct) {
            if ACCEPTED_CONTENT_TYPES.iter().any(|&a| a == media_type) {
                return Ok(());
            }
        }
    }
    Err((
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        format!("invalid content type, only {CONTENT_TYPE} is supported"),
    ))
}

/// Parses an RFC 2045 Content-Type header matching Go's `mime.ParseMediaType`
/// semantics: returns the lowercased `type/subtype` only if both the media type
/// and all `; key=value` parameters are syntactically valid.
fn parse_media_type(v: &str) -> Option<String> {
    let (base, mut rest) = match v.split_once(';') {
        Some((b, r)) => (b, Some(r)),
        None => (v, None),
    };
    let base = base.trim();
    let (ty, sub) = base.split_once('/')?;
    let ty = ty.trim();
    let sub = sub.trim();
    if ty.is_empty() || sub.is_empty() || !is_mime_token(ty) || !is_mime_token(sub) {
        return None;
    }
    let media_type = format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase());

    let mut seen_keys = std::collections::HashSet::new();
    while let Some(r) = rest {
        let r = r.trim_start_matches([' ', '\t', '\r', '\n']);
        if r.is_empty() {
            break;
        }
        let (key, after_eq) = r.split_once('=')?;
        let key = key.trim();
        if key.is_empty() || !is_mime_token(key) {
            return None;
        }
        let lower_key = key.to_ascii_lowercase();
        if !seen_keys.insert(lower_key) {
            return None;
        }
        let after_eq = after_eq.trim_start_matches([' ', '\t']);
        if let Some(quoted) = after_eq.strip_prefix('"') {
            let mut chars = quoted.char_indices();
            let mut closed_at = None;
            let mut escaped = false;
            for (idx, ch) in &mut chars {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    closed_at = Some(idx);
                    break;
                }
            }
            let end_idx = closed_at?;
            let trailing = &quoted[end_idx + 1..];
            let trailing = trailing.trim_start_matches([' ', '\t']);
            if trailing.is_empty() {
                rest = None;
            } else {
                let next = trailing.strip_prefix(';')?;
                rest = Some(next);
            }
        } else {
            let (val, next_rest) = match after_eq.split_once(';') {
                Some((val, next)) => (val.trim_end(), Some(next)),
                None => (after_eq.trim_end(), None),
            };
            if val.is_empty() || !is_mime_token(val) {
                return None;
            }
            rest = next_rest;
        }
    }

    Some(media_type)
}

fn is_mime_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b > 0x20
                && b < 0x7f
                && !matches!(
                    b,
                    b'(' | b')'
                        | b'<'
                        | b'>'
                        | b'@'
                        | b','
                        | b';'
                        | b':'
                        | b'\\'
                        | b'"'
                        | b'/'
                        | b'['
                        | b']'
                        | b'?'
                        | b'='
                )
        })
}

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn plain_text_error(status: StatusCode, msg: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(format!("{msg}\n")))
        .expect("valid error response")
}

/// Serves an HTTP JSON-RPC request through `server`, acquiring an admission slot unless
/// the request already carries [`HttpAdmittedMarker`] for `server`.
pub async fn serve_http(server: &Server, req: Request) -> Response {
    let already_admitted = req
        .extensions()
        .get::<HttpAdmittedMarker>()
        .is_some_and(|m| m.matches(server));
    let _permit = if already_admitted {
        None
    } else {
        match server.try_acquire_http_slot() {
            Some(p) => Some(p),
            None => return overloaded_http_response(),
        }
    };
    serve_admitted_http(server, req).await
}

/// Serves an already-admitted HTTP JSON-RPC request.
pub async fn serve_admitted_http(server: &Server, req: Request) -> Response {
    let method = req.method().clone();
    let headers = req.headers().clone();
    let uri = req.uri().clone();
    let body_overflowed = req.extensions().get::<BodyOverflow>().is_some();
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    // Permit empty GET health-checks (e.g. AWS load balancers)
    if method == Method::GET
        && content_length.unwrap_or(0) == 0
        && uri.query().unwrap_or("").is_empty()
    {
        return Response::builder()
            .status(StatusCode::OK)
            .body(Body::empty())
            .expect("valid empty 200");
    }

    if let Err((status, msg)) = validate_request(&method, &headers, content_length) {
        return plain_text_error(status, &msg);
    }

    if method == Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .expect("valid 204");
    }

    let cancel = req
        .extensions()
        .get::<crate::rpc::transport::conn::ClientCancel>()
        .map(|c| c.0.child_token())
        .unwrap_or_default();
    let mut ctx = RpcContext::new(cancel);
    ctx.scheme = Some(format!("{:?}", req.version()));
    ctx.local = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    ctx.user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    ctx.origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let body_bytes = match to_bytes(req.into_body(), MAX_REQUEST_CONTENT_LENGTH).await {
        Ok(b) if !body_overflowed => b,
        _ => {
            return plain_text_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("content length too large (>{MAX_REQUEST_CONTENT_LENGTH})"),
            );
        }
    };

    // Cancel `ctx` immediately if the connection loop drops this request future because the
    // client disconnected.
    let _cancel_on_drop = CancelOnDrop(ctx.cancel.clone());
    let reply = server.serve_single_request_bytes(ctx, &body_bytes).await;
    let body = match reply {
        Some(bytes) => Body::from(bytes),
        None => Body::empty(),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, CONTENT_TYPE)
        .body(body)
        .expect("valid json-rpc http response")
}

/// Connection-level [`Handler`] serving every request through `server`: the admission slot is
/// taken from the request head BEFORE the body is read (a saturated server answers `503`/
/// `-32005` at once without waiting for the body) and held until the reply has been written.
#[derive(Clone)]
pub struct RpcHttpHandler(pub Arc<Server>);

impl Handler for RpcHttpHandler {
    fn admit(
        &self,
        _head: &RequestHead<'_>,
        _info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        match self.0.try_acquire_http_slot() {
            Some(permit) => Ok(Some(Box::new(permit))),
            None => Err(overloaded_http_response()),
        }
    }

    fn call(&self, mut req: Request, _info: ConnInfo) -> BoxFuture<'static, Response> {
        let server = Arc::clone(&self.0);
        Box::pin(async move {
            req.extensions_mut()
                .insert(HttpAdmittedMarker::for_server(&server));
            serve_admitted_http(&server, req).await
        })
    }
}

/// Validates an HTTP batch reply against the sent batch messages (matching Go `checkBatchResponse`).
pub fn check_batch_response(
    msgs: &[JsonRpcMessage],
    resps: &[Option<JsonRpcMessage>],
) -> Result<(), RpcCallError> {
    if resps.len() > msgs.len() {
        return Err(RpcCallError::Transport(format!(
            "{ERR_INVALID_BATCH_RESPONSE}: {} responses to {} calls",
            resps.len(),
            msgs.len()
        )));
    }
    let mut pending: std::collections::HashSet<&str> =
        msgs.iter().map(JsonRpcMessage::id_str).collect();
    for (i, resp) in resps.iter().enumerate() {
        let Some(resp) = resp else {
            return Err(RpcCallError::Transport(format!(
                "{ERR_INVALID_BATCH_RESPONSE}: element {i} is null"
            )));
        };
        let id = resp.id_str();
        if !pending.remove(id) {
            return Err(RpcCallError::Transport(format!(
                "{ERR_INVALID_BATCH_RESPONSE}: element {i} answers no outstanding call"
            )));
        }
    }
    Ok(())
}

/// HTTP transport state held by an HTTP `Client`.
pub(crate) struct HttpTransport {
    url: String,
    headers: Mutex<HashMap<String, String>>,
}

impl HttpTransport {
    pub fn new(url: String) -> Result<Arc<Self>, RpcCallError> {
        let _ = parse_url(&url).map_err(|e| RpcCallError::Transport(e.to_string()))?;
        let mut headers = HashMap::new();
        headers.insert("accept".to_owned(), CONTENT_TYPE.to_owned());
        headers.insert("content-type".to_owned(), CONTENT_TYPE.to_owned());
        Ok(Arc::new(Self {
            url,
            headers: Mutex::new(headers),
        }))
    }

    pub fn set_header(&self, key: &str, value: &str) {
        self.headers
            .lock()
            .insert(key.to_ascii_lowercase(), value.to_owned());
    }

    pub async fn do_request(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        body: &str,
    ) -> Result<Vec<u8>, RpcCallError> {
        let header_snapshot: Vec<(String, String)> = {
            let h = self.headers.lock();
            h.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let resp = tokio::select! {
            () = cancel.cancelled() => {
                return Err(RpcCallError::Transport("context canceled".to_owned()));
            }
            res = http_client::request(
                "POST",
                &self.url,
                &header_snapshot,
                body.as_bytes(),
                timeout,
                usize::MAX,
                MAX_HTTP_ERROR_BODY_SIZE,
            ) => res.map_err(|e| RpcCallError::Transport(e.to_string()))?,
        };
        if !resp.status.is_success() {
            return Err(RpcCallError::Http(HttpError {
                status_code: resp.status.as_u16(),
                status: resp.status.to_string(),
                body: resp.body,
            }));
        }
        Ok(resp.body)
    }
}
