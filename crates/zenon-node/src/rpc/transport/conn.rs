//! HTTP/1.1 server connection loop, byte for byte as Go `net/http` serves go-zenon-v1's RPC.
//!
//! One task per accepted connection reads a request head (`<= max_header_bytes + 4096`,
//! Go `DefaultMaxHeaderBytes` semantics), buffers a `Content-Length` or chunked body up to
//! `max_body_bytes`, runs the handler while watching the socket for the client going away
//! (which cancels the request's [`ClientCancel`], like Go's request context, and waits for the
//! handler to end), and writes a buffered response. Keep-alive, `Expect: 100-continue`,
//! read / idle / write timeouts, graceful shutdown (finish the current response, then close; idle
//! connections close at once) and forced shutdown are supported. A `101` response to a request
//! head, carrying an upgrade callback, hands the raw connection to that callback (WebSocket).
//!
//! Requests that cannot be read, response framing and header order, and when a connection is
//! kept are part of what a client sees; `testdata/vectors/rpc_v1_http.json` pins them.

use std::future::Future;
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::coop::consume_budget;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;

use super::http::{
    body_allowed_for_status, canonical_header_name, header, http_date, is_token_byte, trim_ows,
    Body, BoxFuture, HeaderMap, HeaderValue, Method, Request, Response, ResponseGuard, StatusCode,
    Uri, Version,
};
use super::read_ahead::{ReadAhead, READ_BYTES};
use super::text::{cut, text_of};
use super::{Io, Upgraded};

/// Go `http.DefaultMaxHeaderBytes`.
pub const DEFAULT_MAX_HEADER_BYTES: usize = 1 << 20;
/// Default buffered request-body cap (the JSON-RPC 5 MiB request limit).
pub const DEFAULT_MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// A longer response is sent chunked (Go `bufferBeforeChunkingSize`).
const MAX_UNCHUNKED_BYTES: usize = 2048;
/// How much of an unwanted request body is read to keep the connection (Go
/// `maxPostHandlerReadBytes`).
const MAX_UNREAD_BYTES: usize = 256 << 10;
/// The same for `OPTIONS *` (Go `globalOptionsHandler`).
const MAX_OPTIONS_BYTES: usize = 4 << 10;
/// How old a connection has to be for a server that stops to give up on its first request.
const NEW_CONN_GRACE: Duration = Duration::from_secs(5);
/// Longest chunk-size line, and longest trailer of a chunked body (the size of the buffer through
/// which Go reads).
const MAX_CHUNK_LINE_BYTES: usize = 4096;
/// How much more than its data a chunked body may hold (Go `chunkedReader.excess`).
const MAX_CHUNK_EXCESS: i64 = 16 << 10;

/// Per-connection limits and timeouts (`Duration::ZERO` disables a timeout).
#[derive(Debug, Clone, Copy)]
pub struct ConnConfig {
    /// Bound on reading one whole request (head and body).
    pub read_timeout: Duration,
    /// Bound on handling one request and writing its response, from the end of its head.
    pub write_timeout: Duration,
    /// Bound on waiting for the next request on a keep-alive connection (falls back to
    /// `read_timeout` when zero).
    pub idle_timeout: Duration,
    pub max_header_bytes: usize,
    /// Bodies larger than this are not buffered: the handler sees an empty body plus a
    /// [`BodyError::TooLarge`] extension.
    pub max_body_bytes: usize,
    /// Whether a connection may serve more than one request.
    pub keep_alive: bool,
}

impl Default for ConnConfig {
    fn default() -> Self {
        Self {
            read_timeout: Duration::ZERO,
            write_timeout: Duration::ZERO,
            idle_timeout: Duration::ZERO,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            keep_alive: true,
        }
    }
}

/// Addresses of an accepted connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnInfo {
    pub remote_addr: SocketAddr,
    pub local_addr: SocketAddr,
}

/// Request extension: why the handler sees an empty body where the client sent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    /// It exceeds [`ConnConfig::max_body_bytes`].
    TooLarge,
    /// It ended early, broke the chunked coding or did not arrive in time.
    Unreadable,
}

/// Request extension: cancelled as soon as the client's read half reaches EOF (`FIN` — either
/// plain close or half-close) or resets (`RST`), matching Go `net/http`'s request context.
#[derive(Debug, Clone)]
pub struct ClientCancel(pub CancellationToken);

/// Request extension: cancelled once the client has reset its connection and can read no response.
#[derive(Debug, Clone)]
pub struct ClientGone(pub CancellationToken);

/// Request extension: when the head of the request was read and [`Handler::admit`] called.
#[derive(Debug, Clone, Copy)]
pub struct AdmittedAt(pub Instant);

/// Parsed request head passed to [`Handler::admit`] before the body is read.
#[derive(Debug, Clone, Copy)]
pub struct RequestHead<'a> {
    pub method: &'a Method,
    pub uri: &'a Uri,
    pub version: Version,
    pub headers: &'a HeaderMap,
    /// Go `Request.ContentLength`: `-1` for a chunked body, `0` for none.
    pub content_length: i64,
}

/// Request handler.
pub trait Handler: Send + Sync + 'static {
    /// Admission hook run after the head is parsed and BEFORE the body is read. `Err(resp)`
    /// answers with `resp` and drops the body, or hands the connection over if `resp` upgrades it:
    /// what the client sent after the head then belongs to the new protocol. `Ok(guard)` proceeds,
    /// keeping `guard` alive until the response has been written.
    fn admit(
        &self,
        _head: &RequestHead<'_>,
        _info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        Ok(None)
    }

    fn call(&self, req: Request, info: ConnInfo) -> BoxFuture<'static, Response>;
}

impl<F, Fut> Handler for F
where
    F: Fn(Request, ConnInfo) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    fn call(&self, req: Request, info: ConnInfo) -> BoxFuture<'static, Response> {
        Box::pin((self)(req, info))
    }
}

type RouteFn = Arc<dyn Fn(Request, ConnInfo) -> BoxFuture<'static, Response> + Send + Sync>;

/// Exact-path request router with an optional fallback (`404` otherwise).
#[derive(Clone, Default)]
pub struct Router {
    routes: Vec<(String, RouteFn)>,
    fallback: Option<RouteFn>,
}

impl Router {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Routes requests whose path equals `path` (any method) to `f`.
    #[must_use]
    pub fn route<F, Fut>(mut self, path: &str, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        self.routes.push((
            path.to_owned(),
            Arc::new(move |req, _info| Box::pin(f(req)) as BoxFuture<'static, Response>),
        ));
        self
    }

    /// Like [`Router::route`], also passing the connection addresses.
    #[must_use]
    pub fn route_with_info<F, Fut>(mut self, path: &str, f: F) -> Self
    where
        F: Fn(Request, ConnInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        self.routes.push((
            path.to_owned(),
            Arc::new(move |req, info| Box::pin(f(req, info)) as BoxFuture<'static, Response>),
        ));
        self
    }

    /// Handles every request not matched by a route.
    #[must_use]
    pub fn fallback<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        self.fallback = Some(Arc::new(move |req, _info| {
            Box::pin(f(req)) as BoxFuture<'static, Response>
        }));
        self
    }
}

impl Handler for Router {
    fn call(&self, req: Request, info: ConnInfo) -> BoxFuture<'static, Response> {
        let path = req.uri().path();
        if let Some((_, f)) = self.routes.iter().find(|(p, _)| p == path) {
            return f(req, info);
        }
        match self.fallback {
            Some(ref f) => f(req, info),
            None => Box::pin(async { Response::with_status(StatusCode::NOT_FOUND) }),
        }
    }
}

/// Counts live connection tasks so a server can wait for them to drain.
#[derive(Debug, Default)]
pub struct ConnTracker {
    active: AtomicUsize,
    idle: Notify,
}

/// Decrements its [`ConnTracker`] on drop.
#[derive(Debug)]
pub struct ConnGuard(Arc<ConnTracker>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl ConnTracker {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Registers one live connection until the guard drops.
    #[must_use]
    pub fn track(self: &Arc<Self>) -> ConnGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        ConnGuard(Arc::clone(self))
    }

    #[must_use]
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Resolves once no tracked connection remains.
    pub async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.active() == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// Accepts connections from `listener` forever, serving each with `handler` and default
/// [`ConnConfig`] (no timeouts). Intended for tests and simple embedded endpoints.
pub async fn serve<H: Handler>(listener: TcpListener, handler: H) -> std::io::Result<()> {
    let handler: Arc<dyn Handler> = Arc::new(handler);
    let never = CancellationToken::new();
    loop {
        let (stream, remote_addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let local_addr = stream.local_addr()?;
        let info = ConnInfo {
            remote_addr,
            local_addr,
        };
        tokio::spawn(serve_connection(
            stream,
            info,
            Arc::clone(&handler),
            ConnConfig::default(),
            never.clone(),
            never.clone(),
        ));
    }
}

/// Serves HTTP/1.1 requests on one connection until it closes, `graceful` fires (the current
/// response is finished first) or `force` fires (the connection is dropped at once).
pub async fn serve_connection<I: Io + 'static>(
    io: I,
    info: ConnInfo,
    handler: Arc<dyn Handler>,
    cfg: ConnConfig,
    graceful: CancellationToken,
    force: CancellationToken,
) {
    let conn = Conn {
        io,
        ahead: ReadAhead::default(),
        cfg,
    };
    tokio::select! {
        biased;
        () = force.cancelled() => {}
        () = conn.run(info, handler, graceful) => {}
    }
}

/// Why a request could not be read. A client that is still there is told as Go does it.
enum ReadErr {
    Eof,
    Io,
    Timeout,
    TooLarge,
    /// `400 Bad Request` without a reason.
    Bad,
    /// `400 Bad Request` with the reason Go names.
    BadHead(&'static str),
    Version,
    TransferEncoding,
}

struct Head {
    method: Method,
    target: Uri,
    /// Major and minor version as sent.
    proto: (u8, u8),
    /// How the version is served: everything above 1.0 as 1.1.
    version: Version,
    headers: HeaderMap,
}

impl Head {
    /// `PRI * HTTP/2.0`, the only request above HTTP/1 that Go passes to the handler.
    fn is_pri(&self) -> bool {
        self.proto == (2, 0) && self.method.as_str() == "PRI" && self.target.as_str() == "*"
    }

    /// The HTTP/2 connection preface (Go `Request.isH2Upgrade`).
    fn is_h2_preface(&self) -> bool {
        self.is_pri() && self.headers.is_empty()
    }
}

/// The request body that follows a head.
#[derive(Clone, Copy)]
enum BodyPlan {
    None,
    Length(u64),
    Chunked,
}

impl BodyPlan {
    fn content_length(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Length(n) => i64::try_from(n).unwrap_or(i64::MAX),
            Self::Chunked => -1,
        }
    }
}

/// Where the reader of a chunked body stands.
#[derive(Default)]
struct Chunks {
    /// Data bytes left in the current chunk.
    left: u64,
    /// The current chunk has ended, so its CRLF comes next.
    at_end: bool,
    excess: i64,
    done: bool,
}

/// What is left of a request body on the connection.
enum Unread {
    None,
    Length(u64),
    Chunked(Chunks),
    /// Too broken to find its end, or not worth looking for it.
    Lost,
}

/// How far and how long to read.
#[derive(Clone, Copy)]
struct Until {
    /// End of the readable part of what is read ahead.
    limit: usize,
    deadline: Option<Instant>,
}

struct Conn<I> {
    io: I,
    ahead: ReadAhead,
    cfg: ConnConfig,
}

fn deadline_after(d: Duration) -> Option<Instant> {
    (!d.is_zero()).then(|| Instant::now() + d)
}

async fn until<F: Future>(deadline: Option<Instant>, fut: F) -> Result<F::Output, ReadErr> {
    match deadline {
        Some(at) => tokio::time::timeout_at(at, fut)
            .await
            .map_err(|_| ReadErr::Timeout),
        None => Ok(fut.await),
    }
}

/// Go `http.ParseHTTPVersion`: `HTTP/` and one digit on either side of a dot.
fn parse_version(proto: &[u8]) -> Result<(u8, u8), ReadErr> {
    match proto.strip_prefix(b"HTTP/") {
        Some([major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9']) => Ok((major - b'0', minor - b'0')),
        _ => Err(ReadErr::Bad),
    }
}

/// Parses `METHOD target HTTP/x.y`. The headers come later.
fn parse_request_line(line: &[u8]) -> Result<Head, ReadErr> {
    let (method, rest) = cut(line, b' ').ok_or(ReadErr::Bad)?;
    let (target, proto) = cut(rest, b' ').ok_or(ReadErr::Bad)?;
    let method = Method::from_bytes(method).map_err(|_| ReadErr::Bad)?;
    let proto = parse_version(proto)?;
    let target = if method == Method::CONNECT && !target.starts_with(b"/") {
        // Only a host and port.
        Uri::from_target([b"http://", target].concat())
    } else {
        Uri::from_target(target)
    };
    Ok(Head {
        method,
        target: target.map_err(|_| ReadErr::Bad)?,
        proto,
        version: if proto > (1, 0) {
            Version::HTTP_11
        } else {
            Version::HTTP_10
        },
        headers: HeaderMap::new(),
    })
}

/// Adds the header field in `line`, whose continuation lines have been joined.
fn push_field(headers: &mut HeaderMap, line: &[u8]) -> Result<(), ReadErr> {
    let colon = line.iter().position(|&b| b == b':').ok_or(ReadErr::Bad)?;
    let (name, value) = (&line[..colon], &line[colon + 1..]);
    let blanks = value.iter().take_while(|b| matches!(b, b' ' | b'\t'));
    let value = &value[blanks.count()..];
    // A space in a name is refused later, with a reason.
    if name.is_empty() || !name.iter().all(|&b| is_token_byte(b) || b == b' ') {
        return Err(ReadErr::Bad);
    }
    if value.iter().any(|&b| (b < 0x20 && b != b'\t') || b == 0x7f) {
        return Err(ReadErr::Bad);
    }
    let value = HeaderValue::try_from_bytes(value).map_err(|_| ReadErr::Bad)?;
    headers.append(&text_of(name), value);
    Ok(())
}

/// Byte set accepted in a `Host` header (`httpguts.ValidHostHeader`).
fn is_host_header_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!$%&'()*+,-.:;=[]_~".contains(&b)
}

/// What Go `conn.readRequest` refuses once it has parsed the head and found the body. The `Host`
/// header is required and checked even where an absolute request target replaces it.
fn check_head(head: &Head) -> Result<(), ReadErr> {
    if head.proto.0 != 1 && !head.is_pri() {
        return Err(ReadErr::Version);
    }
    let needs_host =
        head.version == Version::HTTP_11 && head.method != Method::CONNECT && !head.is_h2_preface();
    match head.headers.get(header::HOST) {
        None if needs_host => return Err(ReadErr::BadHead("missing required Host header")),
        Some(host) if !host.as_bytes().iter().copied().all(is_host_header_byte) => {
            return Err(ReadErr::BadHead("malformed Host header"));
        }
        _ => {}
    }
    if head.headers.iter().any(|(name, _)| name.contains(' ')) {
        return Err(ReadErr::BadHead("invalid header name"));
    }
    Ok(())
}

/// Go `transferReader.parseTransferEncoding` (`net/http/transfer.go`): `Transfer-Encoding` is
/// removed from the request headers and ignored on HTTP/1.0 (Go issue 12785); on HTTP/1.1, and on
/// HTTP/0.0, which Go reads as 1.1 here, at most ONE field is accepted and it must say `chunked`
/// (ASCII case-insensitive). Anything else — two fields (even `chunked` twice), a coding list
/// such as `gzip, chunked`, or a lone non-`chunked` coding — is Go's `unsupportedTEError`,
/// answered with `501 Not Implemented`.
fn take_transfer_encoding(head: &mut Head) -> Result<bool, ReadErr> {
    let fields = head
        .headers
        .get_all(header::TRANSFER_ENCODING)
        .iter()
        .count();
    if fields == 0 {
        return Ok(false);
    }
    let chunked = head
        .headers
        .get(header::TRANSFER_ENCODING)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"chunked"));
    head.headers.remove(header::TRANSFER_ENCODING);
    if head.version != Version::HTTP_11 && head.proto != (0, 0) {
        return Ok(false);
    }
    if fields != 1 || !chunked {
        return Err(ReadErr::TransferEncoding);
    }
    Ok(true)
}

/// Go `fixTrailer`: a chunked request must not announce these as trailers. The handler does not see
/// the announcement.
fn take_trailer_names(head: &mut Head) -> Result<(), ReadErr> {
    let mut names = Vec::new();
    for value in head.headers.get_all(header::TRAILER).iter() {
        names.extend(value.as_bytes().split(|&b| b == b',').map(trim_ows));
    }
    let framing = [
        header::TRANSFER_ENCODING,
        header::TRAILER,
        header::CONTENT_LENGTH,
    ];
    let refused = |name: &&[u8]| {
        framing
            .iter()
            .any(|f| name.eq_ignore_ascii_case(f.as_bytes()))
    };
    if names.iter().any(refused) {
        return Err(ReadErr::Bad);
    }
    head.headers.remove(header::TRAILER);
    Ok(())
}

/// Go `fixLength` for requests: every `Content-Length` field must be a plain decimal and all
/// fields must be the SAME string once trimmed (Go compares `textproto.TrimString` values, so
/// `59` and `059` conflict even though they parse equal) — `400` otherwise, even alongside
/// `Transfer-Encoding: chunked`; a chunked request then drops `Content-Length` and is read
/// chunked.
fn body_plan(head: &mut Head) -> Result<BodyPlan, ReadErr> {
    let chunked = take_transfer_encoding(head)?;
    let mut declared: Option<u64> = None;
    let mut first_raw: Option<String> = None;
    let mut fields = 0;
    for v in head.headers.get_all(header::CONTENT_LENGTH).iter() {
        let s = v
            .to_str()
            .map_err(|_| ReadErr::Bad)?
            .trim_matches([' ', '\t']);
        fields += 1;
        match &first_raw {
            Some(first) if first != s => return Err(ReadErr::Bad),
            Some(_) => {}
            None => first_raw = Some(s.to_owned()),
        }
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ReadErr::Bad);
        }
        // Go parses a 63-bit number.
        let n: i64 = s.parse().map_err(|_| ReadErr::Bad)?;
        declared = Some(n.unsigned_abs());
    }
    if chunked {
        head.headers.remove(header::CONTENT_LENGTH);
        take_trailer_names(head)?;
        return Ok(BodyPlan::Chunked);
    }
    if let Some(length) = first_raw.filter(|_| fields > 1) {
        // The handler sees one.
        head.headers.insert(header::CONTENT_LENGTH, length);
    }
    Ok(match declared {
        None | Some(0) => BodyPlan::None,
        Some(n) => BodyPlan::Length(n),
    })
}

/// Go `chunkedReader.beginChunk` chunk-size token: the CRLF-stripped line minus trailing
/// spaces/tabs, cut at the first `;` (extensions are ignored), must be 1..=16 ASCII hex digits
/// (`parseHexUint`). Signs (`+4a`, `-1`), leading whitespace (` 4a`), `0x` prefixes and
/// whitespace before `;` are rejected.
fn parse_chunk_size(line: &[u8]) -> Result<u64, ReadErr> {
    let mut line = line;
    while let [rest @ .., b' ' | b'\t'] = line {
        line = rest;
    }
    let size = line.split(|&b| b == b';').next().unwrap_or(&[]);
    if size.is_empty() || size.len() > 16 || !size.iter().all(u8::is_ascii_hexdigit) {
        return Err(ReadErr::Bad);
    }
    let size = std::str::from_utf8(size).map_err(|_| ReadErr::Bad)?;
    u64::from_str_radix(size, 16).map_err(|_| ReadErr::Bad)
}

/// What a request asks for the connection it came on.
struct Persistence {
    version: Version,
    head_only: bool,
    /// The connection ends with this request whatever happens.
    close: bool,
    /// The client asked for that (Go `Request.Close`), so that Go does not look for the end of a
    /// body with a length.
    asked_close: bool,
    /// An HTTP/1.0 client that asked to keep the connection.
    keep_http10: bool,
    /// The server keeps no connection at all.
    never: bool,
}

impl Persistence {
    fn of(head: &Head) -> Self {
        let connection = header::CONNECTION;
        let http10 = head.version == Version::HTTP_10;
        let asked_close = head.is_h2_preface()
            || head.headers.has_token(connection, "close")
            || (http10 && !head.headers.has_token(connection, "keep-alive"));
        Self {
            version: head.version,
            head_only: head.method == Method::HEAD,
            close: head.method == Method::CONNECT
                || (!http10 && (asked_close || head.headers.has_word(connection, "close"))),
            asked_close,
            keep_http10: http10 && head.headers.has_word(connection, "keep-alive"),
            never: false,
        }
    }

    /// Ends the connection because the server keeps none (Go `Server.doKeepAlives`).
    fn refuse(&mut self) {
        self.close = true;
        self.never = true;
    }

    /// Whether the connection has to end with `resp`. HTTP/1.0 knows no chunked responses, so
    /// only the end of the connection ends a long one.
    fn must_close(&self, resp: &Response) -> bool {
        let framed = self.head_only
            || resp.body().len() <= MAX_UNCHUNKED_BYTES
            || !body_allowed_for_status(resp.status());
        self.close
            || resp.headers().has_token(header::CONNECTION, "close")
            || (self.version == Version::HTTP_10 && !(self.keep_http10 && framed))
    }
}

fn push_header(out: &mut Vec<u8>, name: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b": ");
    out.extend_from_slice(value);
    out.extend_from_slice(b"\r\n");
}

fn status_line(out: &mut Vec<u8>, version: Version, status: StatusCode) {
    let code = status.as_u16();
    let reason = match status.canonical_reason() {
        Some(reason) => reason.to_owned(),
        None => format!("status code {code}"),
    };
    out.extend_from_slice(format!("{} {code} {reason}\r\n", version.as_str()).as_bytes());
}

/// Serializes a response that hands the connection over. Its handler decides on every header.
fn encode_switch(resp: &Response) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    status_line(&mut out, Version::HTTP_11, resp.status());
    for (name, value) in resp.headers().iter() {
        let name = match name {
            // go-zenon-v1 writes this one as RFC 6455 spells it.
            header::SEC_WEBSOCKET_ACCEPT => "Sec-WebSocket-Accept".to_owned(),
            name => canonical_header_name(name),
        };
        push_header(&mut out, &name, value.as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// Serializes `resp` as Go `chunkWriter` does: the handler's headers sorted by name, then `Date`,
/// `Content-Length`, `Connection` and `Transfer-Encoding`, and a long body in chunks.
fn encode_response(resp: &Response, persistence: &Persistence, close: bool) -> Vec<u8> {
    let http11 = persistence.version == Version::HTTP_11;
    let status = resp.status();
    let body = resp.body().as_bytes();
    let mut out = Vec::with_capacity(512 + body.len());
    status_line(&mut out, persistence.version, status);
    let mut headers: Vec<_> = resp
        .headers()
        .iter()
        .map(|(name, value)| (canonical_header_name(name), value))
        .collect();
    headers.sort_by(|(a, _), (b, _)| a.cmp(b));
    // A server that keeps no connection says so itself, after the other headers.
    let own_close =
        close && (persistence.never || !resp.headers().has_token(header::CONNECTION, "close"));
    headers.retain(|(name, _)| !(own_close && name == "Connection"));
    for (name, value) in headers {
        push_header(&mut out, &name, value.as_bytes());
    }

    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let date = http_date(now.map_or(0, |now| now.as_secs()));
    push_header(&mut out, "Date", date.as_bytes());
    let allowed = body_allowed_for_status(status);
    // An empty answer to HEAD does not say what GET would have sent.
    let sized = resp.headers().contains_key(header::CONTENT_LENGTH)
        || (body.len() <= MAX_UNCHUNKED_BYTES && !(persistence.head_only && body.is_empty()));
    if allowed && sized && !resp.headers().contains_key(header::CONTENT_LENGTH) {
        push_header(
            &mut out,
            "Content-Length",
            body.len().to_string().as_bytes(),
        );
    }
    if own_close && http11 {
        push_header(&mut out, "Connection", b"close");
    } else if !close && !http11 {
        push_header(&mut out, "Connection", b"keep-alive");
    }
    let with_body = allowed && !persistence.head_only;
    let chunked = with_body && !sized && http11;
    if chunked {
        push_header(&mut out, "Transfer-Encoding", b"chunked");
    }
    out.extend_from_slice(b"\r\n");
    if chunked {
        // go-zenon-v1 writes the line end of a JSON reply separately.
        let (reply, line_end) = body.split_at(body.len() - usize::from(body.ends_with(b"\n")));
        for chunk in [reply, line_end].into_iter().filter(|c| !c.is_empty()) {
            out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
    } else if with_body {
        out.extend_from_slice(body);
    }
    out
}

/// How the client side of a connection ended while a request was in flight.
enum ClientEnd {
    /// Clean `FIN`: the client finished sending but may still read the response.
    HalfClosed,
    /// Read error (`RST`): nothing can be delivered.
    Reset,
}

impl<I: Io + 'static> Conn<I> {
    async fn fill(&mut self) -> std::io::Result<usize> {
        self.ahead.fill(&mut self.io, READ_BYTES).await
    }

    async fn fill_by(&mut self, by: Option<Instant>) -> Result<usize, ReadErr> {
        until(by, self.fill()).await?.map_err(|_| ReadErr::Io)
    }

    /// Reads the line that starts at `*at` and gives its place without the line end. `\n` ends a
    /// line as well as `\r\n`. If the client stops in the middle of a line, that counts as a whole
    /// one (Go `bufio.Reader.ReadLine`).
    async fn read_line(&mut self, at: &mut usize, until: &Until) -> Result<Range<usize>, ReadErr> {
        let start = *at;
        let mut seen = start;
        loop {
            let unread = self.ahead.unread();
            if let Some(found) = unread[seen..].iter().position(|&b| b == b'\n') {
                let end = seen + found;
                if end >= until.limit {
                    return Err(ReadErr::TooLarge);
                }
                *at = end + 1;
                let cr = unread[start..end].ends_with(b"\r");
                return Ok(start..end - usize::from(cr));
            }
            seen = unread.len();
            if seen >= until.limit {
                return Err(ReadErr::TooLarge);
            }
            match self.fill_by(until.deadline).await {
                Ok(n) if n > 0 => {}
                _ if seen > start => {
                    *at = seen;
                    return Ok(start..seen);
                }
                Ok(_) => return Err(ReadErr::Eof),
                Err(err) => return Err(err),
            }
        }
    }

    /// The byte at `at`, unless the client stops before it.
    async fn peek(&mut self, at: usize, until: &Until) -> Option<u8> {
        while self.ahead.unread().len() <= at {
            if at >= until.limit || !matches!(self.fill_by(until.deadline).await, Ok(n) if n > 0) {
                return None;
            }
        }
        Some(self.ahead.unread()[at])
    }

    /// Moves `*at` past the blanks that are there, and says whether there are any.
    async fn skip_blanks(&mut self, at: &mut usize, until: &Until) -> bool {
        let start = *at;
        while let Some(b' ' | b'\t') = self.peek(*at, until).await {
            let blanks = self.ahead.unread()[*at..].iter();
            *at += blanks.take_while(|b| matches!(b, b' ' | b'\t')).count();
        }
        *at > start
    }

    /// Go `textproto.Reader.ReadMIMEHeader`: the fields from `*at` up to the first empty line. A
    /// line that starts with white space continues the one before.
    async fn read_fields(&mut self, at: &mut usize, until: &Until) -> Result<HeaderMap, ReadErr> {
        if matches!(self.peek(*at, until).await, Some(b' ' | b'\t')) {
            // Go reads the line that continues nothing, or as much as its buffer holds.
            let limit = until.limit.min(*at + MAX_CHUNK_LINE_BYTES);
            let _ = self.read_line(at, &Until { limit, ..*until }).await;
            return Err(ReadErr::Bad);
        }
        let mut headers = HeaderMap::new();
        loop {
            // Thousands of lines may have been read ahead.
            consume_budget().await;
            let line = self.read_line(at, until).await?;
            if line.is_empty() {
                return Ok(headers);
            }
            let line = &self.ahead.unread()[line];
            if !line.contains(&b':') {
                return Err(ReadErr::Bad);
            }
            let mut field = trim_ows(line).to_vec();
            while self.skip_blanks(at, until).await {
                consume_budget().await;
                let more = self.read_line(at, until).await?;
                field.push(b' ');
                field.extend_from_slice(trim_ows(&self.ahead.unread()[more]));
            }
            push_field(&mut headers, &field)?;
        }
    }

    /// Reads and parses a request head. A broken line is refused without waiting for the rest.
    async fn read_head(&mut self, deadline: Option<Instant>) -> Result<Head, ReadErr> {
        let limit = self.cfg.max_header_bytes.saturating_add(4096);
        let until = Until { limit, deadline };
        let mut at = 0;
        let line = self.read_line(&mut at, &until).await?;
        let mut head = parse_request_line(&self.ahead.unread()[line])?;
        let headers = self.read_fields(&mut at, &until).await;
        head.headers = headers.map_err(|err| match err {
            ReadErr::Eof => ReadErr::Bad,
            err => err,
        })?;
        // What follows is the body or the next request.
        self.ahead.consume(at);
        if head.headers.get_all(header::HOST).iter().count() > 1 {
            return Err(ReadErr::Bad);
        }
        Ok(head)
    }

    /// Moves `n` bytes of the body to `out`, fewer if the client stops sending before.
    async fn read_body(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), ReadErr> {
        let mut left = n;
        loop {
            let taken = left.min(self.ahead.unread().len());
            out.extend_from_slice(&self.ahead.unread()[..taken]);
            self.ahead.consume(taken);
            left -= taken;
            if left == 0 || self.fill().await.map_err(|_| ReadErr::Io)? == 0 {
                return Ok(());
            }
        }
    }

    /// Reads the line end after the data of a chunk.
    async fn read_chunk_end(&mut self) -> Result<(), ReadErr> {
        while self.ahead.unread().len() < 2 {
            if self.fill().await.map_err(|_| ReadErr::Io)? == 0 {
                return Err(ReadErr::Bad);
            }
        }
        if !self.ahead.unread().starts_with(b"\r\n") {
            return Err(ReadErr::Bad);
        }
        self.ahead.consume(2);
        Ok(())
    }

    /// Reads one chunk-size line, which (Go `readChunkLine`) must end in CRLF with no other CR.
    /// Gives the size and the length of the line.
    async fn read_chunk_line(&mut self) -> Result<(u64, usize), ReadErr> {
        let mut scan_from = 0;
        loop {
            let unread = self.ahead.unread();
            if let Some(pos) = unread[scan_from..].iter().position(|&b| b == b'\n') {
                let end = scan_from + pos + 1;
                let line = unread[..end].strip_suffix(b"\r\n").ok_or(ReadErr::Bad)?;
                if line.contains(&b'\r') || end > MAX_CHUNK_LINE_BYTES {
                    return Err(ReadErr::Bad);
                }
                let size = parse_chunk_size(line)?;
                self.ahead.consume(end);
                return Ok((size, end));
            }
            scan_from = unread.len();
            if scan_from >= MAX_CHUNK_LINE_BYTES {
                return Err(ReadErr::Bad);
            }
            match self.fill().await {
                Ok(0) => return Err(ReadErr::Bad),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
    }

    /// Reads and drops the trailer of a chunked body. Go wants to see `\r\n\r\n` within its buffer
    /// first, and then reads fields up to an empty line, which may come earlier: the rest belongs to
    /// the next request.
    async fn read_trailer(&mut self) -> Result<(), ReadErr> {
        let mut scan_from = 0;
        loop {
            let unread = self.ahead.unread();
            if unread.starts_with(b"\r\n") {
                self.ahead.consume(2);
                return Ok(());
            }
            let seen = &unread[..unread.len().min(MAX_CHUNK_LINE_BYTES)];
            if seen[scan_from..].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            if seen.len() == MAX_CHUNK_LINE_BYTES {
                return Err(ReadErr::Bad);
            }
            scan_from = seen.len().saturating_sub(3);
            if self.fill_by(None).await? == 0 {
                return Err(ReadErr::Bad);
            }
        }
        let until = Until {
            limit: usize::MAX,
            deadline: None,
        };
        let mut at = 0;
        self.read_fields(&mut at, &until).await?;
        self.ahead.consume(at);
        Ok(())
    }

    /// Moves data bytes of a chunked body to `out` until it holds `limit` of them or the body
    /// ends.
    async fn read_chunks(
        &mut self,
        at: &mut Chunks,
        limit: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), ReadErr> {
        while out.len() < limit && !at.done {
            // Thousands of chunks may have been read ahead.
            consume_budget().await;
            if at.at_end {
                self.read_chunk_end().await?;
                at.at_end = false;
            }
            if at.left == 0 {
                let (size, line) = self.read_chunk_line().await?;
                at.left = size;
                // Each chunk may cost 16 bytes and twice its data; more adds up. Go's 64-bit sum
                // wraps around for the largest sizes. The last chunk ends the body all the same.
                let allowance = at.left.cast_signed().wrapping_mul(2).wrapping_add(16);
                let excess = (at.excess + line as i64).wrapping_sub(allowance);
                at.excess = excess.max(0);
                if at.excess > MAX_CHUNK_EXCESS && at.left > 0 {
                    return Err(ReadErr::Bad);
                }
                if at.left == 0 {
                    self.read_trailer().await?;
                    at.done = true;
                }
                continue;
            }
            let n = at.left.min((limit - out.len()) as u64);
            let end = out.len() + n as usize;
            self.read_body(n as usize, out).await?;
            if out.len() < end {
                return Err(ReadErr::Bad);
            }
            at.left -= n;
            at.at_end = at.left == 0;
        }
        Ok(())
    }

    /// Reads a request body for whoever answers the request, `max` bytes and one more at most.
    async fn read_wanted(
        &mut self,
        unread: &mut Unread,
        max: usize,
        read_by: Option<Instant>,
    ) -> Result<Vec<u8>, BodyError> {
        let mut body = Vec::new();
        let read = match unread {
            Unread::None | Unread::Lost => return Ok(body),
            Unread::Length(left) => {
                let n = usize::try_from(*left).map_or(max + 1, |left| left.min(max + 1));
                let read = until(read_by, self.read_body(n, &mut body)).await;
                *left -= body.len() as u64;
                let ended_early = body.len() < n;
                // After an early end the connection ends by itself.
                if *left == 0 || (ended_early && *left < MAX_UNREAD_BYTES as u64) {
                    *unread = Unread::None;
                }
                match read {
                    Ok(Ok(())) if ended_early => return Err(BodyError::Unreadable),
                    read => read,
                }
            }
            Unread::Chunked(at) => {
                let read = until(read_by, self.read_chunks(at, max + 1, &mut body)).await;
                if at.done {
                    *unread = Unread::None;
                }
                read
            }
        };
        if !matches!(read, Ok(Ok(()))) {
            *unread = Unread::Lost;
            return Err(BodyError::Unreadable);
        }
        match body.len() > max {
            true => Err(BodyError::TooLarge),
            false => Ok(body),
        }
    }

    /// Reads what is left of a request body that nobody wants, up to [`MAX_UNREAD_BYTES`], and
    /// reports whether the next request can be found after it.
    async fn discard(&mut self, unread: Unread) -> bool {
        const LIMIT: usize = MAX_UNREAD_BYTES + 1;
        let mut sink = Vec::new();
        let ended = match unread {
            Unread::None => return true,
            Unread::Lost => return false,
            Unread::Length(left) => {
                let n = usize::try_from(left).map_or(LIMIT, |left| left.min(LIMIT));
                self.read_body(n, &mut sink).await.is_ok() && sink.len() as u64 == left
            }
            // Only the end of the body shows that it fits.
            Unread::Chunked(mut at) => {
                self.read_chunks(&mut at, LIMIT, &mut sink).await.is_ok() && at.done
            }
        };
        ended && sink.len() < LIMIT
    }

    /// Waits for the client to go while its request is being handled: a clean `FIN` (half-close after
    /// a complete request) or a read error (reset). Go reads a single byte to find out. If one comes,
    /// the client has begun with its next request, and whether it goes is not seen before that is
    /// read. So a client cannot fill our memory meanwhile either.
    async fn watch_client_gone(&mut self) -> ClientEnd {
        match self.ahead.fill(&mut self.io, 1).await {
            Ok(0) => ClientEnd::HalfClosed,
            Ok(_) => std::future::pending().await,
            Err(_) => ClientEnd::Reset,
        }
    }

    async fn write_all_by(&mut self, bytes: &[u8], deadline: Option<Instant>) -> bool {
        let io = &mut self.io;
        matches!(
            until(deadline, async {
                io.write_all(bytes).await?;
                io.flush().await
            })
            .await,
            Ok(Ok(()))
        )
    }

    /// Half-closes and briefly drains the socket so the peer receives the final response
    /// instead of a reset (Go `closeWriteAndWait`).
    async fn close_write_and_drain(&mut self) {
        let _ = self.io.shutdown().await;
        let io = &mut self.io;
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            let mut sink = [0u8; 4096];
            let mut total = 0usize;
            while total < 256 * 1024 {
                match io.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => total += n,
                }
            }
        })
        .await;
    }

    /// Tells the client why its request cannot be read (Go `conn.serve`) and ends the connection.
    async fn refuse(&mut self, err: ReadErr) {
        let (status, body) = match err {
            // Go does not answer a client that is gone or too slow.
            ReadErr::Eof | ReadErr::Io | ReadErr::Timeout => return,
            ReadErr::TooLarge => (None, "431 Request Header Fields Too Large".to_owned()),
            ReadErr::Bad => (None, "400 Bad Request".to_owned()),
            ReadErr::BadHead(why) => (None, format!("400 Bad Request: {why}")),
            ReadErr::Version => {
                let body = "505 HTTP Version Not Supported: unsupported protocol version";
                (None, body.to_owned())
            }
            ReadErr::TransferEncoding => (
                Some("501 Not Implemented"),
                "Unsupported transfer encoding".to_owned(),
            ),
        };
        let status = status.unwrap_or(&body);
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n{body}"
        );
        let deadline = deadline_after(self.cfg.write_timeout);
        if self.write_all_by(reply.as_bytes(), deadline).await {
            self.close_write_and_drain().await;
        }
    }

    /// Writes `resp` and reports whether the connection stays open. To keep it, a short rest of the
    /// request body is read first, as Go does before it writes a header. If the connection has to
    /// end, Go reads that rest after its answer. A slot (`guard`) is not held meanwhile.
    async fn respond(
        &mut self,
        resp: Response,
        persistence: &Persistence,
        unread: Unread,
        guard: Option<ResponseGuard>,
        (read_by, write_by): (Option<Instant>, Option<Instant>),
    ) -> bool {
        const MAX: u64 = MAX_UNREAD_BYTES as u64;
        let guard = guard.filter(|_| matches!(unread, Unread::None));
        let long = matches!(unread, Unread::Length(MAX..));
        let (close, left) = if long || persistence.must_close(&resp) {
            (true, Some(unread))
        } else {
            let read = until(read_by, self.discard(unread)).await;
            (!read.unwrap_or(false), None)
        };
        let bytes = encode_response(&resp, persistence, close);
        let written = self.write_all_by(&bytes, write_by).await;
        drop((resp, guard));
        if !written {
            return false;
        }
        if close {
            let left = left.filter(|left| match left {
                // go-zenon-v1's WebSocket port ends the reading before it refuses a request.
                _ if persistence.never => false,
                Unread::Length(left) => !persistence.asked_close && *left <= MAX,
                _ => true,
            });
            if let Some(left) = left {
                let _ = until(read_by, self.discard(left)).await;
            }
            self.close_write_and_drain().await;
        }
        !close
    }

    /// Waits for the next request on a kept connection. Go looks for its first 4 bytes.
    async fn wait_for_next(&mut self) -> bool {
        while self.ahead.unread().len() < 4 {
            if !matches!(self.fill().await, Ok(n) if n > 0) {
                return false;
            }
        }
        true
    }

    /// Reads the head of the next request, and by when the rest of it has to be read. `None` if
    /// none comes.
    async fn next_request(
        &mut self,
        previous: Option<&Method>,
    ) -> Option<(Result<(Head, BodyPlan), ReadErr>, Option<Instant>)> {
        let mut read_by = deadline_after(self.cfg.read_timeout);
        if let Some(previous) = previous {
            let idle = match self.cfg.idle_timeout {
                Duration::ZERO => self.cfg.read_timeout,
                idle => idle,
            };
            let ready = until(deadline_after(idle), self.wait_for_next()).await;
            if !ready.unwrap_or(false) {
                return None;
            }
            if *previous == Method::POST {
                // Old clients end a body with a line end that its length does not count.
                let first = &self.ahead.unread()[..4];
                let blanks = first.iter().take_while(|b| matches!(b, b'\r' | b'\n'));
                self.ahead.consume(blanks.count());
            }
            read_by = deadline_after(self.cfg.read_timeout);
        } else if !matches!(until(read_by, self.fill()).await, Ok(Ok(n)) if n > 0) {
            return None;
        }
        let request = self.read_head(read_by).await.and_then(|mut head| {
            let plan = body_plan(&mut head)?;
            check_head(&head).map(|()| (head, plan))
        });
        Some((request, read_by))
    }

    async fn run(mut self, info: ConnInfo, handler: Arc<dyn Handler>, graceful: CancellationToken) {
        let opened = Instant::now();
        let mut previous: Option<Method> = None;
        loop {
            // A server that stops ends the connections that wait for a request, but gives a new one
            // some time for its first (Go `Server.closeIdleConns`).
            let given_up = async {
                graceful.cancelled().await;
                if previous.is_none() {
                    tokio::time::sleep_until(opened + NEW_CONN_GRACE).await;
                }
            };
            let next = tokio::select! {
                () = given_up => None,
                next = self.next_request(previous.as_ref()) => next,
            };
            let Some((request, read_by)) = next else {
                return;
            };
            if graceful.is_cancelled() {
                // Go does not serve what it reads after `Shutdown`.
                return;
            }
            let (head, plan) = match request {
                Ok(request) => request,
                Err(err) => return self.refuse(err).await,
            };
            let admitted_at = AdmittedAt(Instant::now());
            let write_by = deadline_after(self.cfg.write_timeout);
            previous = Some(head.method.clone());
            let mut persistence = Persistence::of(&head);
            if !self.cfg.keep_alive {
                persistence.refuse();
            }
            let mut unread = match plan {
                BodyPlan::None => Unread::None,
                BodyPlan::Length(n) => Unread::Length(n),
                BodyPlan::Chunked => Unread::Chunked(Chunks::default()),
            };
            let mut expects_continue = head.headers.has_word(header::EXPECT, "100-continue");
            let expect = head.headers.get(header::EXPECT);
            if !expects_continue && expect.is_some_and(|expect| !expect.is_empty()) {
                let resp = Response::builder()
                    .status(StatusCode::EXPECTATION_FAILED)
                    .header(header::CONNECTION, "close")
                    .body(Body::empty())
                    .expect("valid 417 response");
                self.respond(resp, &persistence, unread, None, (read_by, write_by))
                    .await;
                return;
            }
            expects_continue &= head.version == Version::HTTP_11 && !matches!(plan, BodyPlan::None);

            let go_on = b"HTTP/1.1 100 Continue\r\n\r\n";

            // Answers that need no body.
            let early = if head.method == Method::OPTIONS && head.target.as_str() == "*" {
                // Go's own answer, for which it does read a short one.
                if expects_continue && !self.write_all_by(go_on, write_by).await {
                    return;
                }
                expects_continue = false;
                let read = self.read_wanted(&mut unread, MAX_OPTIONS_BYTES, read_by);
                persistence.close |= read.await == Err(BodyError::TooLarge);
                Err(Response::builder()
                    .header(header::CONTENT_LENGTH, "0")
                    .body(Body::empty())
                    .expect("valid 200 response"))
            } else {
                handler.admit(
                    &RequestHead {
                        method: &head.method,
                        uri: &head.target,
                        version: head.version,
                        headers: &head.headers,
                        content_length: plan.content_length(),
                    },
                    &info,
                )
            };
            let admit_guard = match early {
                Ok(guard) => guard,
                Err(mut resp) => {
                    if let Some(take_over) = resp.take_on_upgrade() {
                        if self.write_all_by(&encode_switch(&resp), write_by).await {
                            let upgraded = Upgraded {
                                io: Box::new(self.io),
                                read_buf: self.ahead.into_unread(),
                            };
                            take_over(upgraded).await;
                        }
                        return;
                    }
                    if expects_continue {
                        // Nobody told the client to go on, so it may never send the body.
                        persistence.close = true;
                    }
                    if graceful.is_cancelled() {
                        persistence.refuse();
                    }
                    let kept = self.respond(resp, &persistence, unread, None, (read_by, write_by));
                    if !kept.await {
                        return;
                    }
                    continue;
                }
            };

            if expects_continue && !self.write_all_by(go_on, write_by).await {
                return;
            }
            let max = self.cfg.max_body_bytes;
            let read = match unread {
                Unread::Length(n) if n > max as u64 => Err(BodyError::TooLarge),
                _ => self.read_wanted(&mut unread, max, read_by).await,
            };
            let error = read.as_ref().err().copied();
            persistence.close |= expects_continue && !matches!(unread, Unread::None);

            let mut req = Request::new(
                head.method,
                head.target,
                head.version,
                head.headers,
                Body::from(read.unwrap_or_default()),
            );
            if let Some(error) = error {
                req.extensions_mut().insert(error);
            }
            let client_cancel = CancellationToken::new();
            let client_gone = CancellationToken::new();
            req.extensions_mut()
                .insert(ClientCancel(client_cancel.clone()));
            req.extensions_mut().insert(ClientGone(client_gone.clone()));
            req.extensions_mut().insert(admitted_at);

            let fut = handler.call(req, info);
            tokio::pin!(fut);
            let resp = tokio::select! {
                resp = &mut fut => resp,
                end = self.watch_client_gone(), if matches!(unread, Unread::None) => {
                    // As in Go, the request ends with its handler and not before: that gives its
                    // slot back. It still answers a client that has only closed its side, a
                    // batch with what has been called so far. The next read then ends the
                    // connection.
                    let reset = matches!(end, ClientEnd::Reset);
                    if reset {
                        client_gone.cancel();
                    }
                    client_cancel.cancel();
                    let resp = fut.await;
                    if reset {
                        return;
                    }
                    resp
                }
            };

            if graceful.is_cancelled() {
                persistence.refuse();
            }
            let deadlines = (read_by, write_by);
            let kept = self.respond(resp, &persistence, unread, admit_guard, deadlines);
            if !kept.await {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn info() -> ConnInfo {
        ConnInfo {
            remote_addr: "127.0.0.1:1".parse().unwrap(),
            local_addr: "127.0.0.1:2".parse().unwrap(),
        }
    }

    /// Serves `raw` with a handler that refuses a body it cannot read, as the RPC handler does.
    async fn roundtrip(raw: &[u8], cfg: ConnConfig) -> String {
        let (client, server) = duplex(1 << 20);
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            let error = req.extensions().get::<BodyError>().copied();
            if error == Some(BodyError::Unreadable) {
                return Response::with_status(StatusCode::BAD_REQUEST);
            }
            let overflow = error == Some(BodyError::TooLarge);
            Response::new(format!(
                "{} {} {} overflow={overflow}",
                req.method(),
                req.uri().path(),
                String::from_utf8_lossy(req.body().as_bytes())
            ))
        });
        let never = CancellationToken::new();
        tokio::spawn(serve_connection(
            server,
            info(),
            handler,
            cfg,
            never.clone(),
            never,
        ));
        let (mut rd, mut wr) = tokio::io::split(client);
        wr.write_all(raw).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_millis(300), rd.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Go `Server.closeIdleConns`: once the server stops, a connection that has had an answer ends,
    /// and so does a new one that is 5 seconds old. Before that it may still send its request, but
    /// is not served.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_connections_without_a_request() {
        const ASK: &str = "GET / HTTP/1.1\r\nHost: x\r\n\r\n";
        let wait = |secs| tokio::time::sleep(Duration::from_secs(secs));
        for (sent, answers, late, ends) in [
            ("", 0, "", 5),
            ("GET / HTTP/1.1\r\n", 0, "", 5),
            ("", 0, ASK, 3),
            ("GET / HTTP/1.1\r\n", 0, "Host: x\r\n\r\n", 3),
            (ASK, 1, "", 2),
            (&format!("{ASK}{ASK}GET / HTTP/1.1\r\n"), 2, "", 2),
        ] {
            let (mut client, server) = duplex(1 << 20);
            let handler: Arc<dyn Handler> =
                Arc::new(|_: Request, _: ConnInfo| async { Response::new("answer") });
            let (graceful, never) = (CancellationToken::new(), CancellationToken::new());
            let cfg = ConnConfig::default();
            let start = Instant::now();
            let served = serve_connection(server, info(), handler, cfg, graceful.clone(), never);
            let served = tokio::spawn(async move {
                served.await;
                start.elapsed().as_secs()
            });
            client.write_all(sent.as_bytes()).await.unwrap();
            wait(2).await;
            assert!(!served.is_finished());
            graceful.cancel();
            wait(1).await;
            // The connection may have ended.
            let _ = client.write_all(late.as_bytes()).await;
            let ended = tokio::time::timeout(Duration::from_secs(60), served).await;
            let ended = ended.expect("the end of the connection").unwrap();
            assert_eq!(ended, ends, "{sent:?} {late:?}");
            let mut got = String::new();
            client.read_to_string(&mut got).await.unwrap();
            assert_eq!(got.matches("answer").count(), answers, "{sent:?} {late:?}");
        }
    }

    #[tokio::test]
    async fn keep_alive_content_length_and_chunked() {
        let raw = b"POST /a HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabcPOST /b HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhe\r\n3;ext=1\r\nllo\r\n0\r\n\r\n";
        let out = roundtrip(raw, ConnConfig::default()).await;
        assert!(out.contains("POST /a abc overflow=false"), "{out}");
        assert!(out.contains("POST /b hello overflow=false"), "{out}");
        assert_eq!(out.matches("HTTP/1.1 200 OK").count(), 2, "{out}");
    }

    #[tokio::test]
    async fn oversized_bodies_are_flagged_and_only_short_ones_are_read() {
        let cfg = ConnConfig {
            max_body_bytes: 4,
            ..ConnConfig::default()
        };
        let next = "GET /next HTTP/1.1\r\nHost: x\r\n\r\n";
        for (framing, body, kept) in [
            ("Content-Length: 5", "hello".to_owned(), true),
            ("Content-Length: 262143", "a".repeat(262_143), true),
            ("Content-Length: 262144", "a".repeat(262_144), false),
            (
                "Transfer-Encoding: chunked",
                "5\r\nhello\r\n0\r\n\r\n".to_owned(),
                true,
            ),
            (
                "Transfer-Encoding: chunked",
                format!("50000\r\n{}\r\n0\r\n\r\n", "a".repeat(0x50000)),
                false,
            ),
        ] {
            let raw = format!("POST / HTTP/1.1\r\nHost: x\r\n{framing}\r\n\r\n{body}{next}");
            let out = roundtrip(raw.as_bytes(), cfg).await;
            assert!(out.contains("POST /  overflow=true"), "{framing}: {out}");
            assert_eq!(out.contains("Connection: close"), !kept, "{framing}: {out}");
            assert_eq!(out.contains("GET /next"), kept, "{framing}: {out}");
        }
    }

    #[tokio::test]
    async fn malformed_requests_get_go_style_errors() {
        let out = roundtrip(b"GARBAGE\r\n\r\n", ConnConfig::default()).await;
        assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out}");
        let out = roundtrip(b"GET / HTTP/2.0\r\nHost: x\r\n\r\n", ConnConfig::default()).await;
        assert!(out.starts_with("HTTP/1.1 505"), "{out}");
        let out = roundtrip(
            b"GET / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 501"), "{out}");
        let cfg = ConnConfig {
            max_header_bytes: 16,
            ..ConnConfig::default()
        };
        let big = format!(
            "GET / HTTP/1.1\r\nHost: x\r\nX: {}\r\n\r\n",
            "a".repeat(8192)
        );
        let out = roundtrip(big.as_bytes(), cfg).await;
        assert!(out.starts_with("HTTP/1.1 431"), "{out}");
    }

    #[tokio::test]
    async fn http10_closes_and_head_omits_body() {
        let out = roundtrip(b"HEAD /h HTTP/1.0\r\n\r\n", ConnConfig::default()).await;
        assert!(out.starts_with("HTTP/1.0 200 OK"), "{out}");
        assert!(out.contains("Content-Length: "), "{out}");
        assert!(out.ends_with("\r\n\r\n"), "{out}");
    }

    /// Go `net/http` Transfer-Encoding rules (`transfer.go` `parseTransferEncoding`): a coding
    /// list, a non-`chunked` coding and a second `Transfer-Encoding` field are all `501` on
    /// HTTP/1.1, with Go's unechoed body.
    #[tokio::test]
    async fn unsupported_transfer_encodings_get_go_501() {
        for raw in [
            &b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip, chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n"[..],
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked, chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: identity\r\nContent-Length: 2\r\n\r\nhi",
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: \r\nContent-Length: 2\r\n\r\nhi",
        ] {
            let out = roundtrip(raw, ConnConfig::default()).await;
            assert!(
                out.starts_with("HTTP/1.1 501 Not Implemented\r\n"),
                "{}: {out}",
                String::from_utf8_lossy(raw)
            );
            assert!(out.ends_with("\r\n\r\nUnsupported transfer encoding"), "{out}");
            assert!(!out.contains("200 OK"), "{out}");
        }
        // A single, case-insensitive `chunked` field is accepted.
        let out = roundtrip(
            b"POST /c HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: ChUnKeD\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(out.contains("POST /c hi overflow=false"), "{out}");
    }

    /// Go ignores (and drops) `Transfer-Encoding` on HTTP/1.0 requests (issue 12785) and frames
    /// the body by `Content-Length` instead of reading it as chunked.
    #[tokio::test]
    async fn http10_ignores_transfer_encoding_and_uses_content_length() {
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            Response::new(format!(
                "te={:?} body={}",
                req.headers().get_str(header::TRANSFER_ENCODING),
                String::from_utf8_lossy(req.body().as_bytes())
            ))
        });
        let (client, server) = duplex(1 << 16);
        let never = CancellationToken::new();
        tokio::spawn(serve_connection(
            server,
            info(),
            handler,
            ConnConfig::default(),
            never.clone(),
            never,
        ));
        let (mut rd, mut wr) = tokio::io::split(client);
        // Kept open: a server reading chunked framing would wait for more bytes forever.
        wr.write_all(
            b"POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\nhello",
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), rd.read_to_end(&mut out))
            .await
            .expect("HTTP/1.0 TE+CL request must be answered, not left reading chunked")
            .unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(out.starts_with("HTTP/1.0 200 OK"), "{out}");
        assert!(out.ends_with("te=None body=hello"), "{out}");

        // HTTP/1.1 chunked + a (consistent) Content-Length: chunked wins, CL is dropped.
        let out = roundtrip(
            b"POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 99\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(out.contains("POST /x hi overflow=false"), "{out}");
        // ... but conflicting Content-Length values are rejected even alongside chunked.
        let out = roundtrip(
            b"POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out}");
    }

    /// Go `parseHexUint`: the chunk-size token is strictly ASCII hex.
    #[tokio::test]
    async fn chunk_sizes_are_strict_ascii_hex() {
        for bad in [
            &b"+4"[..],
            b" 4",
            b"\t4",
            b"-1",
            b"0x4",
            b"4 ;ext",
            b"",
            b";ext",
            b"g",
            b"11111111111111111",
        ] {
            let mut raw =
                b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
            raw.extend_from_slice(bad);
            raw.extend_from_slice(b"\r\nabcd\r\n0\r\n\r\n");
            let out = roundtrip(&raw, ConnConfig::default()).await;
            assert!(
                out.starts_with("HTTP/1.1 400 Bad Request"),
                "{:?}: {out}",
                String::from_utf8_lossy(bad)
            );
        }
        assert_eq!(parse_chunk_size(b"4a").ok(), Some(0x4a));
        assert_eq!(parse_chunk_size(b"4A;name=v").ok(), Some(0x4a));
        assert_eq!(parse_chunk_size(b"4a \t").ok(), Some(0x4a));
        assert_eq!(parse_chunk_size(b"ffffffffffffffff").ok(), Some(u64::MAX));
        // Bare-LF chunk lines and a bad chunk-data terminator are rejected too.
        for raw in [
            &b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\nhi\r\n0\r\n\r\n"[..],
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\r\nhi\r\n0\r\n\r\n",
        ] {
            let out = roundtrip(raw, ConnConfig::default()).await;
            assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out}");
        }
    }

    /// A head ends at its first empty line, whichever way the lines end and wherever the bytes are
    /// cut into reads, and nothing after it is taken.
    #[tokio::test]
    async fn heads_end_at_the_first_empty_line_at_every_split() {
        for raw in [
            &b"GET / HTTP/1.1\r\nHost: x\r\n\r\nrest"[..],
            b"GET / HTTP/1.1\nHost: x\n\nrest",
            b"GET / HTTP/1.1\r\nHost: x\n\r\nrest",
            b"GET / HTTP/1.1\r\nHost: x\r\n\nrest",
            b"GET / HTTP/1.1\r\nHost:\r\n x\r\n\t\r\n\r\n\r\nrest",
        ] {
            for split in 1..raw.len() {
                let (mut client, server) = duplex(1 << 10);
                let mut conn = Conn {
                    io: server,
                    ahead: ReadAhead::default(),
                    cfg: ConnConfig::default(),
                };
                let (first, second) = raw.split_at(split);
                let write = async {
                    client.write_all(first).await.unwrap();
                    tokio::task::yield_now().await;
                    client.write_all(second).await.unwrap();
                    client.shutdown().await.unwrap();
                };
                let (head, ()) = tokio::join!(conn.read_head(None), write);
                let Ok(head) = head else {
                    panic!("{:?} split at {split}", String::from_utf8_lossy(raw));
                };
                let host = head.headers.get_str(header::HOST);
                assert_eq!((head.method.as_str(), host), ("GET", Some("x")));
                let mut left = conn.ahead.into_unread();
                conn.io.read_to_end(&mut left).await.unwrap();
                let left = String::from_utf8_lossy(&left);
                let extra = if raw.ends_with(b"\n\r\n\r\nrest") {
                    "\r\n"
                } else {
                    ""
                };
                assert_eq!(left, format!("{extra}rest"), "split at {split}");
            }
        }
    }

    /// Reader that returns at most 16 bytes per read, like a client trickling its head.
    struct Trickle(tokio::io::DuplexStream);

    impl tokio::io::AsyncRead for Trickle {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let mut small = [0u8; 16];
            let mut limited = tokio::io::ReadBuf::new(&mut small);
            let poll = std::pin::Pin::new(&mut self.0).poll_read(cx, &mut limited);
            if poll.is_ready() {
                buf.put_slice(limited.filled());
            }
            poll
        }
    }

    impl tokio::io::AsyncWrite for Trickle {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            data: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::pin::Pin::new(&mut self.0).poll_write(cx, data)
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    /// A ~1 MiB head delivered 16 bytes per read (65k reads) is parsed in linear time: the old
    /// rescan-from-zero examined ~34 G bytes here and did not finish within the bound.
    #[tokio::test]
    async fn head_delivered_in_16_byte_reads_parses_in_linear_time() {
        let (client, server) = duplex(1 << 20);
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            Response::new(format!(
                "pad={}",
                req.headers().get_str("x-pad").map_or(0, str::len)
            ))
        });
        let never = CancellationToken::new();
        tokio::spawn(serve_connection(
            Trickle(server),
            info(),
            handler,
            ConnConfig::default(),
            never.clone(),
            never,
        ));
        let pad = "a".repeat(DEFAULT_MAX_HEADER_BYTES - 64);
        let raw = format!("GET / HTTP/1.1\r\nHost: x\r\nX-Pad: {pad}\r\nConnection: close\r\n\r\n");
        let (mut rd, mut wr) = tokio::io::split(client);
        let writer = tokio::spawn(async move { wr.write_all(raw.as_bytes()).await });
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(60), rd.read_to_end(&mut out))
            .await
            .expect("a trickled head must parse in linear time")
            .unwrap();
        writer.await.unwrap().unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.ends_with(&format!("pad={}", pad.len())), "{out}");
    }

    /// A connection that has sent all of `sent`.
    fn conn_after(sent: String) -> Conn<impl Io> {
        Conn {
            io: tokio::io::join(std::io::Cursor::new(sent), tokio::io::sink()),
            ahead: ReadAhead::default(),
            cfg: ConnConfig::default(),
        }
    }

    /// A head of 1 MiB takes its memory only as long as it is read: an idle connection costs little
    /// whatever came before.
    #[tokio::test]
    async fn a_long_head_does_not_keep_its_memory() {
        let pad = "a".repeat(DEFAULT_MAX_HEADER_BYTES - 64);
        let raw = format!("GET / HTTP/1.1\r\nHost: x\r\nX-Pad: {pad}\r\n\r\nGET");
        let mut conn = conn_after(raw);
        assert!(conn.read_head(None).await.is_ok());
        assert_eq!(conn.ahead.unread(), b"GET");
        assert!(
            conn.ahead.capacity() <= 2 * READ_BYTES,
            "{} bytes",
            conn.ahead.capacity()
        );
    }

    #[tokio::test]
    async fn one_byte_is_read_while_a_request_is_served() {
        let mut conn = conn_after("GET ".repeat(1 << 18));
        let wait = Duration::from_millis(20);
        let watch = tokio::time::timeout(wait, conn.watch_client_gone());
        assert!(watch.await.is_err(), "the client is still there");
        assert_eq!(conn.ahead.unread(), b"G");
    }

    /// How often `fut` lets others run before it is done.
    async fn pauses<F: Future>(fut: F) -> (F::Output, usize) {
        let mut fut = std::pin::pin!(fut);
        let mut pauses = 0;
        let out = std::future::poll_fn(|cx| {
            let poll = fut.as_mut().poll(cx);
            pauses += usize::from(poll.is_pending());
            poll
        });
        (out.await, pauses)
    }

    /// Reading what has already arrived never waits, so it has to make room for others by itself.
    #[tokio::test]
    async fn long_runs_of_small_parts_let_others_run() {
        const PARTS: usize = 200_000;
        let chunks = "1\r\nx\r\n".repeat(PARTS) + "0\r\n\r\nGET";
        let mut conn = conn_after(chunks);
        let mut body = Vec::new();
        let mut at = Chunks::default();
        let (read, paused) = pauses(conn.read_chunks(&mut at, usize::MAX, &mut body)).await;
        assert!(read.is_ok());
        assert_eq!((body.len(), conn.ahead.unread()), (PARTS, &b"GET"[..]));
        assert!(paused >= PARTS / 256, "{paused} pauses");

        // As many lines, or one field that goes on for as many.
        for (line, fields) in [("a:\r\n", PARTS + 1), (" b\r\n", 1)] {
            let raw = format!("GET / HTTP/1.1\r\na:\r\n{}\r\n", line.repeat(PARTS));
            let mut conn = conn_after(raw);
            let (head, paused) = pauses(conn.read_head(None)).await;
            assert_eq!(head.map(|head| head.headers.len()).ok(), Some(fields));
            assert!(paused >= PARTS / 256, "{line:?}: {paused} pauses");
        }
    }

    #[tokio::test]
    async fn expect_continue_is_acknowledged() {
        let out = roundtrip(
            b"POST / HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\nhi",
            ConnConfig::default(),
        )
        .await;
        assert!(
            out.starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK"),
            "{out}"
        );
    }

    /// Serves one connection with a handler that echoes the request body and whether a
    /// `Content-Length` header reached it; returns the raw response.
    async fn roundtrip_cl(raw: &[u8]) -> String {
        let (client, server) = duplex(1 << 20);
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            Response::new(format!(
                "cl={:?} body={}",
                req.headers().get_str(header::CONTENT_LENGTH),
                String::from_utf8_lossy(req.body().as_bytes())
            ))
        });
        let never = CancellationToken::new();
        tokio::spawn(serve_connection(
            server,
            info(),
            handler,
            ConnConfig::default(),
            never.clone(),
            never,
        ));
        let (mut rd, mut wr) = tokio::io::split(client);
        wr.write_all(raw).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_millis(300), rd.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Carry-over: the 2 bytes after chunk data must be exactly CRLF. With any other pair the
    /// request is `400` (a server skipping the check would accept `hiXX` and answer `200`).
    #[tokio::test]
    async fn chunk_data_must_be_followed_by_crlf() {
        for bad in [&b"hiXX"[..], b"hi\r\r", b"hi\n\n", b"hiX\n"] {
            let mut raw =
                b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n".to_vec();
            raw.extend_from_slice(bad);
            raw.extend_from_slice(b"0\r\n\r\n");
            let out = roundtrip(&raw, ConnConfig::default()).await;
            assert!(
                out.starts_with("HTTP/1.1 400 Bad Request"),
                "{:?}: {out}",
                String::from_utf8_lossy(bad)
            );
            assert!(!out.contains("200 OK"), "{out}");
        }
        let ok = roundtrip(
            b"POST /c HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(ok.contains("POST /c hi overflow=false"), "{ok}");
    }

    /// Carry-over: Go `parseHexUint` caps the chunk-size token at 16 hex digits even when they
    /// are leading zeros (`00000000000000004`, 17 digits, parses as 4 but is rejected).
    #[tokio::test]
    async fn zero_padded_chunk_sizes_are_capped_at_16_digits() {
        assert_eq!(parse_chunk_size(b"0000000000000004").ok(), Some(4));
        assert!(parse_chunk_size(b"00000000000000004").is_err());
        let ok = roundtrip(
            b"POST /z HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0000000000000004\r\nabcd\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(ok.contains("POST /z abcd overflow=false"), "{ok}");
        let bad = roundtrip(
            b"POST /z HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n00000000000000004\r\nabcd\r\n0\r\n\r\n",
            ConnConfig::default(),
        )
        .await;
        assert!(bad.starts_with("HTTP/1.1 400 Bad Request"), "{bad}");
    }

    /// Carry-over: a chunked HTTP/1.1 request reaches the handler WITHOUT its `Content-Length`
    /// header (Go `fixLength` deletes it), while a plain request keeps it.
    #[tokio::test]
    async fn chunked_requests_drop_content_length_before_the_handler() {
        let out = roundtrip_cl(
            b"POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
        )
        .await;
        assert!(out.ends_with("cl=None body=hi"), "{out}");
        let out = roundtrip_cl(b"POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi").await;
        assert!(out.ends_with("cl=Some(\"2\") body=hi"), "{out}");
    }

    /// Carry-over: duplicate `Content-Length` fields must be the same string (Go compares the
    /// trimmed raw values): `59` + `059` is `400` even though both parse to 59, while two equal
    /// fields are accepted.
    #[tokio::test]
    async fn duplicate_content_length_fields_must_match_textually() {
        let body = b"0123456789";
        let mut raw =
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\nContent-Length: 010\r\n\r\n"
                .to_vec();
        raw.extend_from_slice(body);
        let out = roundtrip(&raw, ConnConfig::default()).await;
        assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out}");
        let mut raw =
            b"POST /d HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\nContent-Length:  10 \r\n\r\n"
                .to_vec();
        raw.extend_from_slice(body);
        let out = roundtrip(&raw, ConnConfig::default()).await;
        assert!(out.contains("POST /d 0123456789 overflow=false"), "{out}");
    }

    /// Carry-over: `read_head` resumes its terminator scan inside bytes it already buffered, so
    /// a head whose final `\n` (or any byte) arrives in a separate read is still found.
    #[tokio::test]
    async fn read_head_finds_terminators_split_across_reads() {
        let heads: [&[u8]; 3] = [
            b"GET /a HTTP/1.1\r\nHost: x\r\n\r\n",
            b"GET /a HTTP/1.1\nHost: x\n\n",
            b"GET /a HTTP/1.1\r\nHost: x\n\r\n",
        ];
        for head in heads {
            // (a) every byte in its own read, (b) only the final byte separately.
            for split in [1usize, head.len() - 1] {
                let (client, server) = duplex(1 << 16);
                let handler: Arc<dyn Handler> =
                    Arc::new(|req: Request, _info: ConnInfo| async move {
                        Response::new(format!("path={}", req.uri().path()))
                    });
                let never = CancellationToken::new();
                tokio::spawn(serve_connection(
                    server,
                    info(),
                    handler,
                    ConnConfig::default(),
                    never.clone(),
                    never,
                ));
                let (mut rd, mut wr) = tokio::io::split(client);
                let writer = tokio::spawn(async move {
                    if split == 1 {
                        for b in head {
                            wr.write_all(std::slice::from_ref(b)).await.unwrap();
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    } else {
                        wr.write_all(&head[..split]).await.unwrap();
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        wr.write_all(&head[split..]).await.unwrap();
                    }
                    wr
                });
                let mut got = Vec::new();
                let mut buf = [0u8; 1024];
                let res = tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        let n = rd.read(&mut buf).await.unwrap();
                        assert!(n > 0, "connection closed without a response");
                        got.extend_from_slice(&buf[..n]);
                        if String::from_utf8_lossy(&got).contains("path=/a") {
                            break;
                        }
                    }
                })
                .await;
                let _wr = writer.await.unwrap();
                assert!(
                    res.is_ok(),
                    "head {:?} split at {split} was never parsed: {}",
                    String::from_utf8_lossy(head),
                    String::from_utf8_lossy(&got)
                );
            }
        }
    }

    /// Carry-over: a client that half-closes (`FIN`) right after a complete request still gets
    /// the complete response (the handler is not abandoned), and the connection then closes.
    #[tokio::test]
    async fn half_closed_client_still_receives_the_full_response() {
        let (client, server) = duplex(1 << 16);
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Response::new(format!(
                "late {}",
                String::from_utf8_lossy(req.body().as_bytes())
            ))
        });
        let never = CancellationToken::new();
        tokio::spawn(serve_connection(
            server,
            info(),
            handler,
            ConnConfig::default(),
            never.clone(),
            never,
        ));
        let (mut rd, mut wr) = tokio::io::split(client);
        wr.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabc")
            .await
            .unwrap();
        wr.shutdown().await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), rd.read_to_end(&mut out))
            .await
            .expect("half-closed client must get the response and then EOF")
            .unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.ends_with("late abc"), "{out}");
        // Go does not know yet that no further request will come.
        assert!(!out.contains("Connection: close"), "{out}");
    }
}
