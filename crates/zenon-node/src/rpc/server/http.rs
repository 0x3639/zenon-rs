//! HTTP JSON-RPC 2.0 server handler, admission, request validation, and HTTP client helpers.
//!
//! The server half answers as go-zenon-v1's `HTTPServer.serveHTTP` (`internal/rpc/server.go`)
//! does. Its host, path and CORS rules are in `node::rpcstack`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::transport::client as http_client;
use crate::rpc::transport::conn::{
    AdmittedAt, BodyError, ClientCancel, ClientGone, ConnInfo, Handler, RequestHead,
};
use crate::rpc::transport::gzip::gzip;
use crate::rpc::transport::http::{
    header, Body, BoxFuture, HeaderMap, HeaderValue, Method, Request, Response, ResponseGuard,
    StatusCode,
};
use crate::rpc::transport::letter_case::to_lower;
use crate::rpc::transport::text::{text_of, trim_space, trim_space_start};
use crate::rpc::transport::url::parse_url;

use crate::rpc::server::admission::AdmissionPermit;
use crate::rpc::server::envelope::is_blank;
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

/// Go `http.Error`: a plain-text refusal.
pub(crate) fn http_error(status: StatusCode, msg: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(format!("{msg}\n")))
        .expect("valid error response")
}

/// Go `writeJSONResponse`: a reply that ends in a newline, compressed if the client takes gzip.
fn json_response(status: StatusCode, reply: Vec<u8>, headers: &HeaderMap) -> Response {
    let resp = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, CONTENT_TYPE);
    let resp = if accepts_gzip(&first_value(headers, header::ACCEPT_ENCODING)) {
        resp.header(header::CONTENT_ENCODING, "gzip")
            .header(header::VARY, "Accept-Encoding")
            .body(gzip(&reply))
    } else {
        resp.body(reply)
    };
    resp.expect("valid JSON response")
}

/// Go `Header.Get`: the first value of `name`, empty if there is none.
fn first_raw_value<'a>(headers: &'a HeaderMap, name: &str) -> &'a [u8] {
    headers.get(name).map_or(&[], HeaderValue::as_bytes)
}

/// [`first_raw_value`] as text.
pub(crate) fn first_value(headers: &HeaderMap, name: &str) -> String {
    text_of(first_raw_value(headers, name))
}

/// Go `acceptsGzip`: any quality counts, even `q=0`.
fn accepts_gzip(accept_encoding: &str) -> bool {
    accept_encoding.split(',').any(|part| {
        let coding = part.split(';').next().unwrap_or_default();
        coding.trim().eq_ignore_ascii_case("gzip")
    })
}

/// The `503` reply to a request that finds every slot taken.
fn overloaded_response(headers: &HeaderMap) -> Response {
    let err = error_message(&RpcCallError::server_overloaded());
    let mut body = serde_json::to_vec(&err).unwrap_or_default();
    body.push(b'\n');
    json_response(StatusCode::SERVICE_UNAVAILABLE, body, headers)
}

/// Go `isJSONContentType`.
fn is_json_content_type(content_type: &[u8]) -> bool {
    parse_media_type(content_type)
        .is_some_and(|media_type| ACCEPTED_CONTENT_TYPES.contains(&media_type.as_str()))
}

/// Go `mime.ParseMediaType`: the lower-case media type, or `None` for an error, which includes one
/// in the parameters.
fn parse_media_type(v: &[u8]) -> Option<String> {
    let (base, mut rest) = v.split_at(v.iter().position(|&b| b == b';').unwrap_or(v.len()));
    let media_type = to_lower(&text_of(base)).trim().to_owned();
    let (_, tail) = consume_token(media_type.as_bytes())?;
    if !tail.is_empty() {
        let (_, tail) = consume_token(tail.strip_prefix(b"/")?)?;
        if !tail.is_empty() {
            return None;
        }
    }
    let mut params: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    loop {
        rest = trim_space_start(rest);
        if rest.is_empty() {
            return Some(media_type);
        }
        let Some((name, value, tail)) = consume_media_param(rest) else {
            return (trim_space(rest) == b";").then_some(media_type);
        };
        // Repeating a parameter is fine as long as its value stays the same.
        if params.get(&name).is_some_and(|before| *before != value) {
            return None;
        }
        params.insert(name, value);
        rest = tail;
    }
}

/// Go `mime.consumeMediaParam`: takes `; name=value` and returns the rest.
fn consume_media_param(v: &[u8]) -> Option<(Vec<u8>, Vec<u8>, &[u8])> {
    let (name, rest) = consume_token(trim_space_start(v.strip_prefix(b";")?))?;
    let rest = trim_space_start(trim_space_start(rest).strip_prefix(b"=")?);
    let (value, rest) = match rest.strip_prefix(b"\"") {
        Some(quoted) => consume_quoted(quoted)?,
        None => {
            let (value, rest) = consume_token(rest)?;
            (value.to_vec(), rest)
        }
    };
    Some((name.to_ascii_lowercase(), value, rest))
}

/// Takes a non-empty token off the front of `v`.
fn consume_token(v: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = v.iter().take_while(|&&b| is_mime_token_byte(b)).count();
    (end > 0).then(|| v.split_at(end))
}

/// The rest of a quoted string after its first quote. A backslash only escapes what cannot be in
/// a token; before anything else it stands for itself.
fn consume_quoted(v: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut value = Vec::new();
    let mut bytes = v.iter().copied().enumerate().peekable();
    while let Some((at, b)) = bytes.next() {
        match b {
            b'"' => return Some((value, &v[at + 1..])),
            b'\r' | b'\n' => return None,
            b'\\' => match bytes.next_if(|(_, next)| is_mime_special(*next)) {
                Some((_, escaped)) => value.push(escaped),
                None => value.push(b),
            },
            _ => value.push(b),
        }
    }
    None
}

/// `tspecials` of RFC 2045.
fn is_mime_special(b: u8) -> bool {
    b"()<>@,;:\\\"/[]?=".contains(&b)
}

fn is_mime_token_byte(b: u8) -> bool {
    b.is_ascii_graphic() && !is_mime_special(b)
}

struct CancelOnDrop(RpcContext);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0
            .reader_gone
            .iter()
            .for_each(CancellationToken::cancel);
        self.0.cancel.cancel();
    }
}

/// Decides on a request from its head alone. `Err` is the answer to one that needs no body; the
/// slot in `Ok` is taken before anything about the body is looked at.
pub(crate) fn admit_http(
    server: &Server,
    method: &Method,
    headers: &HeaderMap,
    content_length: i64,
) -> Result<AdmissionPermit, Response> {
    if *method == Method::OPTIONS {
        return Err(Response::with_status(StatusCode::NO_CONTENT));
    }
    if *method == Method::GET && content_length == 0 {
        return Err(Response::with_status(StatusCode::OK));
    }
    if ![Method::POST, Method::GET, Method::PATCH, Method::HEAD].contains(method) {
        return Err(http_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
        ));
    }
    let permit = server
        .try_acquire_http_slot()
        .ok_or_else(|| overloaded_response(headers))?;
    if !is_json_content_type(first_raw_value(headers, header::CONTENT_TYPE)) {
        return Err(http_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported media type: application/json required",
        ));
    }
    if content_length > MAX_REQUEST_CONTENT_LENGTH as i64 {
        return Err(body_too_large());
    }
    Ok(permit)
}

fn body_too_large() -> Response {
    http_error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large")
}

/// Go `Request.ContentLength` of a request that did not come through the connection loop.
pub(crate) fn content_length(req: &Request) -> i64 {
    let declared = first_value(req.headers(), header::CONTENT_LENGTH);
    declared.parse().unwrap_or(req.body().len() as i64)
}

/// Serves an HTTP JSON-RPC request that did not come through the connection loop. Host, path and
/// origin are not checked.
pub async fn serve_http(server: &Server, req: Request) -> Response {
    let admitted = admit_http(server, req.method(), req.headers(), content_length(&req));
    match admitted {
        Ok(_permit) => serve_admitted_http(server, req).await,
        Err(answer) => answer,
    }
}

/// Answers the body of a request that [`admit_http`] let through.
pub(crate) async fn serve_admitted_http(server: &Server, req: Request) -> Response {
    let body = req.body().as_bytes();
    let error = req.extensions().get::<BodyError>().copied();
    if error == Some(BodyError::Unreadable) {
        return http_error(StatusCode::BAD_REQUEST, "failed to read request body");
    }
    if error == Some(BodyError::TooLarge) || body.len() > MAX_REQUEST_CONTENT_LENGTH {
        return body_too_large();
    }
    if is_blank(body) {
        return Response::with_status(StatusCode::OK);
    }

    let cancel = req.extensions().get::<ClientCancel>();
    let cancel = cancel.map(|c| c.0.child_token()).unwrap_or_default();
    let gone = req.extensions().get::<ClientGone>();
    let gone = gone.map(|c| c.0.child_token()).unwrap_or_default();
    let headers = req.headers();
    let value_of = |name| {
        let value = headers.get(name).and_then(|v| v.to_str().ok());
        value.map(ToOwned::to_owned)
    };
    let mut ctx = RpcContext::new(cancel).with_reader(gone);
    ctx.scheme = Some(format!("{:?}", req.version()));
    ctx.local = value_of(header::HOST);
    ctx.user_agent = value_of(header::USER_AGENT);
    ctx.origin = value_of(header::ORIGIN);
    // The time that the body took to arrive counts, as it does for the write timeout.
    let admitted = req.extensions().get::<AdmittedAt>();
    ctx.deadline = admitted.map(|admitted| admitted.0 + server.request_timeout());

    // A server that is forced to stop drops this future, and nobody gets the reply.
    let _cancel_on_drop = CancelOnDrop(ctx.clone());
    match server.serve_single_request_bytes(ctx, body).await {
        Some(reply) => json_response(StatusCode::OK, reply, headers),
        None => Response::with_status(StatusCode::OK),
    }
}

/// Connection-level [`Handler`] serving every request through `server`: the admission slot is
/// taken from the request head BEFORE the body is read and held until the reply has been written.
#[derive(Clone)]
pub struct RpcHttpHandler(pub Arc<Server>);

impl Handler for RpcHttpHandler {
    fn admit(
        &self,
        head: &RequestHead<'_>,
        _info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        let permit = admit_http(&self.0, head.method, head.headers, head.content_length)?;
        Ok(Some(Box::new(permit)))
    }

    fn call(&self, req: Request, _info: ConnInfo) -> BoxFuture<'static, Response> {
        let server = Arc::clone(&self.0);
        Box::pin(async move { serve_admitted_http(&server, req).await })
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
