//! HTTP/1.1 server connection loop, byte for byte as Go `net/http` serves go-zenon-v1's RPC.
//!
//! One task per accepted connection reads a request head (`<= max_header_bytes + 4096`,
//! Go `DefaultMaxHeaderBytes` semantics), buffers a `Content-Length` or chunked body up to
//! `max_body_bytes`, runs the handler while watching the socket for the client going away
//! (dropping the handler future cancels in-flight work, like Go's request context), and writes
//! a buffered response. Keep-alive, `Expect: 100-continue`, read / idle / write timeouts,
//! graceful shutdown (finish the current response, then close; idle connections close at once)
//! and forced shutdown are supported. A `101` response to a request head, carrying an upgrade
//! callback, hands the raw connection to that callback (WebSocket).
//!
//! Requests that cannot be read, response framing and header order, and when a connection is
//! kept are part of what a client sees; `testdata/vectors/rpc_v1_http.json` pins them.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;

use super::http::{
    body_allowed_for_status, canonical_header_name, header, http_date, is_token_byte, Body,
    BoxFuture, HeaderMap, HeaderValue, Method, Request, Response, ResponseGuard, StatusCode, Uri,
    Version,
};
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
/// Longest chunk-size line, and longest trailer of a chunked body (Go reads both through a
/// buffer of this size).
const MAX_CHUNK_LINE_BYTES: usize = 4096;
/// How much more than its data a chunked body may hold (Go `chunkedReader.excess`).
const MAX_CHUNK_EXCESS: u64 = 16 << 10;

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
        buf: Vec::new(),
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
    /// The HTTP/2 connection preface `PRI * HTTP/2.0`, which Go passes to the handler.
    fn is_h2_preface(&self) -> bool {
        self.proto == (2, 0) && self.method.as_str() == "PRI" && self.target.as_str() == "*"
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

    /// How much of this body is read if nobody wants it. Go gives up on a declared 256 KiB, but
    /// not on as much in chunks.
    fn max_unread(self) -> usize {
        MAX_UNREAD_BYTES - usize::from(!matches!(self, Self::Chunked))
    }
}

/// Where the reader of a chunked body stands.
#[derive(Default)]
struct Chunks {
    /// Data bytes left in the current chunk.
    left: u64,
    /// The current chunk has ended, so its CRLF comes next.
    at_end: bool,
    excess: u64,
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

struct Conn<I> {
    io: I,
    buf: Vec<u8>,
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

/// Finds the end of the head (index just past the first empty line that follows another line),
/// examining only line feeds at `from..`.
///
/// The head ends at the first `\n` that closes an empty line: one preceded by `\n` (`\n\n`)
/// or by `\n\r` (`\r\n\r\n`, `\n\r\n`). The test looks back at most two bytes, so a caller
/// that resumes at `previous_len - 3` after appending bytes examines every byte a bounded
/// number of times: slowly delivered heads are scanned in O(N), not O(N^2).
fn find_head_end(buf: &[u8], from: usize) -> Option<usize> {
    let start = from.max(1);
    if start >= buf.len() {
        return None;
    }
    buf[start..]
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .map(|(off, _)| start + off)
        .find(|&i| buf[i - 1] == b'\n' || (i >= 2 && buf[i - 1] == b'\r' && buf[i - 2] == b'\n'))
        .map(|i| i + 1)
}

/// Go `http.ParseHTTPVersion`: `HTTP/` and one digit on either side of a dot.
fn parse_version(proto: &str) -> Result<(u8, u8), ReadErr> {
    match proto.strip_prefix("HTTP/").map(str::as_bytes) {
        Some([major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9']) => Ok((major - b'0', minor - b'0')),
        _ => Err(ReadErr::Bad),
    }
}

/// Parses `METHOD target HTTP/x.y`.
fn parse_request_line(line: &[u8]) -> Result<Head, ReadErr> {
    let line = String::from_utf8_lossy(line);
    let (method, rest) = line.split_once(' ').ok_or(ReadErr::Bad)?;
    let (target, proto) = rest.split_once(' ').ok_or(ReadErr::Bad)?;
    let method = Method::from_bytes(method.as_bytes()).map_err(|_| ReadErr::Bad)?;
    let proto = parse_version(proto)?;
    let target = if method == Method::CONNECT && !target.starts_with('/') {
        // Only a host and port.
        Uri::from_target(&format!("http://{target}"))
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

/// Cuts the line end off a line.
fn trim_line(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Go `textproto.Reader.ReadMIMEHeader` over the lines between a request line, or the last chunk,
/// and the empty line. A line that starts with white space continues the one before.
fn parse_headers(raw: &[u8]) -> Result<HeaderMap, ReadErr> {
    let mut headers = HeaderMap::new();
    let mut lines = raw
        .split_inclusive(|&b| b == b'\n')
        .map(trim_line)
        .peekable();
    while let Some(line) = lines.next().filter(|line| !line.is_empty()) {
        if line[0] == b' ' || line[0] == b'\t' {
            // Only the first line gets here.
            return Err(ReadErr::Bad);
        }
        let mut line = trim_ows(line).to_vec();
        while let Some(more) = lines.next_if(|next| matches!(next.first(), Some(b' ' | b'\t'))) {
            line.push(b' ');
            line.extend_from_slice(trim_ows(more));
        }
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
        headers.append(&String::from_utf8_lossy(name), value);
    }
    Ok(headers)
}

fn parse_head(raw: &[u8]) -> Result<Head, ReadErr> {
    let line_end = raw.iter().position(|&b| b == b'\n');
    let (line, headers) = raw.split_at(line_end.map_or(raw.len(), |i| i + 1));
    let mut head = parse_request_line(trim_line(line))?;
    head.headers = parse_headers(headers)?;
    if head.headers.get_all(header::HOST).iter().count() > 1 {
        return Err(ReadErr::Bad);
    }
    Ok(head)
}

/// Byte set accepted in a `Host` header (`httpguts.ValidHostHeader`).
fn is_host_header_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!$%&'()*+,-.:;=[]_~".contains(&b)
}

/// What Go `conn.readRequest` refuses once it has parsed the head and found the body. The `Host`
/// header is required and checked even where an absolute request target replaces it.
fn check_head(head: &Head) -> Result<(), ReadErr> {
    if head.proto.0 != 1 && !head.is_h2_preface() {
        return Err(ReadErr::Version);
    }
    let needs_host = head.version == Version::HTTP_11
        && head.method != Method::CONNECT
        && !(head.is_h2_preface() && head.headers.is_empty());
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

fn trim_ows(mut v: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = v {
        v = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = v {
        v = rest;
    }
    v
}

/// Go `transferReader.parseTransferEncoding` (`net/http/transfer.go`): `Transfer-Encoding` is
/// removed from the request headers and ignored on HTTP/1.0 (Go issue 12785); on HTTP/1.1 at
/// most ONE `Transfer-Encoding` field is accepted and its value must be exactly `chunked`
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
    if head.version != Version::HTTP_11 {
        return Ok(false);
    }
    if fields != 1 || !chunked {
        return Err(ReadErr::TransferEncoding);
    }
    Ok(true)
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
    for v in head.headers.get_all(header::CONTENT_LENGTH).iter() {
        let s = v
            .to_str()
            .map_err(|_| ReadErr::Bad)?
            .trim_matches([' ', '\t']);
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
        return Ok(BodyPlan::Chunked);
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
    /// An HTTP/1.0 client that asked to keep the connection.
    keep_http10: bool,
    /// The server keeps no connection at all.
    never: bool,
}

impl Persistence {
    fn of(head: &Head) -> Self {
        let asked = |token| head.headers.has_token(header::CONNECTION, token);
        let http10 = head.version == Version::HTTP_10;
        Self {
            version: head.version,
            head_only: head.method == Method::HEAD,
            close: head.method == Method::CONNECT
                || head.is_h2_preface()
                || (!http10 && asked("close")),
            keep_http10: http10 && asked("keep-alive"),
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
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk).await?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n)
    }

    /// Reads and parses a request head. A broken request line is refused without waiting for the
    /// headers.
    async fn read_head(&mut self) -> Result<Head, ReadErr> {
        let limit = self.cfg.max_header_bytes.saturating_add(4096);
        let mut scan_from = 0;
        let mut line_checked = false;
        loop {
            if !line_checked {
                let unseen = &self.buf[scan_from.min(self.buf.len())..];
                if unseen.contains(&b'\n') {
                    let line = self.buf.split_inclusive(|&b| b == b'\n').next();
                    parse_request_line(trim_line(line.unwrap_or_default()))?;
                    line_checked = true;
                }
            }
            if let Some(end) = find_head_end(&self.buf, scan_from) {
                if end > limit {
                    return Err(ReadErr::TooLarge);
                }
                let raw: Vec<u8> = self.buf.drain(..end).collect();
                return parse_head(&raw);
            }
            if self.buf.len() >= limit {
                return Err(ReadErr::TooLarge);
            }
            scan_from = self.buf.len().saturating_sub(3);
            match self.fill().await {
                Ok(0) if self.buf.is_empty() => return Err(ReadErr::Eof),
                Ok(0) => return Err(ReadErr::Bad),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
    }

    /// Moves `n` bytes of the body to `out`, fewer if the client stops sending before.
    async fn read_body(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), ReadErr> {
        let mut left = n;
        loop {
            let taken = left.min(self.buf.len());
            out.extend(self.buf.drain(..taken));
            left -= taken;
            if left == 0 || self.fill().await.map_err(|_| ReadErr::Io)? == 0 {
                return Ok(());
            }
        }
    }

    async fn read_exact_body(&mut self, n: usize) -> Result<Vec<u8>, ReadErr> {
        let mut out = Vec::new();
        self.read_body(n, &mut out).await?;
        match out.len() == n {
            true => Ok(out),
            false => Err(ReadErr::Bad),
        }
    }

    /// Reads one chunk-size line, which (Go `readChunkLine`) must end in CRLF with no other CR.
    async fn read_chunk_line(&mut self) -> Result<Vec<u8>, ReadErr> {
        let mut scan_from = 0;
        loop {
            let unseen = &self.buf[scan_from..];
            if let Some(pos) = unseen.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=scan_from + pos).collect();
                line.pop();
                if line.pop() != Some(b'\r') || line.contains(&b'\r') {
                    return Err(ReadErr::Bad);
                }
                if line.len() + 2 > MAX_CHUNK_LINE_BYTES {
                    return Err(ReadErr::Bad);
                }
                return Ok(line);
            }
            scan_from = self.buf.len();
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

    /// Reads and drops the trailer of a chunked body. Go wants all of it within its buffer.
    async fn read_trailer(&mut self) -> Result<(), ReadErr> {
        let end = loop {
            if self.buf.starts_with(b"\r\n") {
                break 2;
            }
            let head = &self.buf[..self.buf.len().min(MAX_CHUNK_LINE_BYTES)];
            if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            if self.buf.len() >= MAX_CHUNK_LINE_BYTES {
                return Err(ReadErr::Bad);
            }
            match self.fill().await {
                Ok(0) => return Err(ReadErr::Bad),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        };
        let trailer: Vec<u8> = self.buf.drain(..end).collect();
        parse_headers(&trailer).map(|_| ())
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
            if at.at_end {
                if self.read_exact_body(2).await? != b"\r\n" {
                    return Err(ReadErr::Bad);
                }
                at.at_end = false;
            }
            if at.left == 0 {
                let line = self.read_chunk_line().await?;
                at.left = parse_chunk_size(&line)?;
                // Each chunk may cost 16 bytes and twice its data; more adds up.
                let allowance = at.left.saturating_mul(2).saturating_add(16);
                at.excess = (at.excess + line.len() as u64 + 2).saturating_sub(allowance);
                if at.excess > MAX_CHUNK_EXCESS {
                    return Err(ReadErr::Bad);
                }
                if at.left == 0 {
                    self.read_trailer().await?;
                    at.done = true;
                }
                continue;
            }
            let room = (limit - out.len()) as u64;
            let data = self.read_exact_body(at.left.min(room) as usize).await?;
            out.extend_from_slice(&data);
            at.left -= data.len() as u64;
            at.at_end = at.left == 0;
        }
        Ok(())
    }

    /// Reads the rest of a request body that nobody wants, up to `limit` bytes, and reports
    /// whether the next request can be found after it.
    async fn discard(&mut self, unread: Unread, limit: usize) -> bool {
        let mut sink = Vec::new();
        match unread {
            Unread::None => true,
            Unread::Length(n) if n > limit as u64 => false,
            Unread::Length(n) => {
                self.read_body(n as usize, &mut sink).await.is_ok() && sink.len() as u64 == n
            }
            Unread::Chunked(mut at) => {
                // Only the end of the body shows that it fits.
                let read = self.read_chunks(&mut at, limit + 1, &mut sink).await;
                read.is_ok() && at.done && sink.len() <= limit
            }
            Unread::Lost => false,
        }
    }

    /// Reads (and buffers) further client bytes while a request is being handled, reporting
    /// how the client side ended: a clean `FIN` (half-close after a complete request) or a
    /// read error (reset).
    async fn watch_client_gone(&mut self) -> ClientEnd {
        let cap = self.cfg.max_header_bytes.saturating_add(4096);
        loop {
            if self.buf.len() >= cap {
                std::future::pending::<()>().await;
            }
            match self.fill().await {
                Ok(0) => return ClientEnd::HalfClosed,
                Err(_) => return ClientEnd::Reset,
                Ok(_) => {}
            }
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

    /// Writes `resp` and reports whether the connection stays open. To keep it, up to `limit`
    /// bytes left of the request body are read first, as Go does before it writes a header.
    async fn respond(
        &mut self,
        resp: Response,
        persistence: &Persistence,
        rest: (Unread, usize),
        read_by: Option<Instant>,
        write_by: Option<Instant>,
    ) -> bool {
        let mut close = persistence.must_close(&resp);
        if !close {
            let read = until(read_by, self.discard(rest.0, rest.1)).await;
            close = !read.unwrap_or(false);
        }
        let bytes = encode_response(&resp, persistence, close);
        if !self.write_all_by(&bytes, write_by).await {
            return false;
        }
        if close {
            self.close_write_and_drain().await;
        }
        !close
    }

    /// Waits for the next request on a kept connection. Go looks for its first 4 bytes.
    async fn wait_for_next(&mut self) -> bool {
        while self.buf.len() < 4 {
            if !matches!(self.fill().await, Ok(n) if n > 0) {
                return false;
            }
        }
        true
    }

    async fn run(mut self, info: ConnInfo, handler: Arc<dyn Handler>, graceful: CancellationToken) {
        let mut previous: Option<Method> = None;
        loop {
            let mut read_by = deadline_after(self.cfg.read_timeout);
            if let Some(ref previous) = previous {
                let idle = match self.cfg.idle_timeout {
                    Duration::ZERO => self.cfg.read_timeout,
                    idle => idle,
                };
                let ready = tokio::select! {
                    () = graceful.cancelled() => return,
                    ready = until(deadline_after(idle), self.wait_for_next()) => ready,
                };
                if !ready.unwrap_or(false) {
                    return;
                }
                if *previous == Method::POST {
                    // Old clients end a body with a line end that its length does not count.
                    let blanks = self.buf[..4]
                        .iter()
                        .take_while(|b| matches!(b, b'\r' | b'\n'));
                    let blanks = blanks.count();
                    self.buf.drain(..blanks);
                }
                read_by = deadline_after(self.cfg.read_timeout);
            } else {
                let got = tokio::select! {
                    () = graceful.cancelled() => return,
                    got = until(read_by, self.fill()) => got,
                };
                if !matches!(got, Ok(Ok(n)) if n > 0) {
                    return;
                }
            }

            let request = until(read_by, self.read_head()).await.and_then(|head| {
                let mut head = head?;
                let plan = body_plan(&mut head)?;
                check_head(&head).map(|()| (head, plan))
            });
            if graceful.is_cancelled() {
                // Go does not serve what it reads after `Shutdown`.
                return;
            }
            let (head, plan) = match request {
                Ok(request) => request,
                Err(err) => return self.refuse(err).await,
            };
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
            let expect = head.headers.get_str(header::EXPECT).unwrap_or_default();
            let mut expects_continue = head.headers.has_token(header::EXPECT, "100-continue");
            if !expects_continue && !expect.is_empty() {
                let resp = Response::builder()
                    .status(StatusCode::EXPECTATION_FAILED)
                    .header(header::CONNECTION, "close")
                    .body(Body::empty())
                    .expect("valid 417 response");
                let rest = (Unread::Lost, 0);
                self.respond(resp, &persistence, rest, read_by, write_by)
                    .await;
                return;
            }
            expects_continue &= head.version == Version::HTTP_11 && !matches!(plan, BodyPlan::None);

            // Answers that need no body.
            let mut limit = plan.max_unread();
            let early = if head.method == Method::OPTIONS && head.target.as_str() == "*" {
                limit = MAX_OPTIONS_BYTES;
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
                                read_buf: self.buf,
                            };
                            take_over(upgraded).await;
                        }
                        return;
                    }
                    if expects_continue {
                        // Nobody told the client to go on, so it may never send the body.
                        unread = Unread::Lost;
                    }
                    if graceful.is_cancelled() {
                        persistence.refuse();
                    }
                    let rest = (unread, limit);
                    let kept = self.respond(resp, &persistence, rest, read_by, write_by);
                    if !kept.await {
                        return;
                    }
                    continue;
                }
            };

            let go_on = b"HTTP/1.1 100 Continue\r\n\r\n";
            if expects_continue && !self.write_all_by(go_on, write_by).await {
                return;
            }
            let max = self.cfg.max_body_bytes;
            let mut body = Vec::new();
            let mut error = None;
            match unread {
                Unread::Length(n) if n > max as u64 => error = Some(BodyError::TooLarge),
                Unread::Length(n) => {
                    let read = until(read_by, self.read_body(n as usize, &mut body)).await;
                    let left = n - body.len() as u64;
                    unread = Unread::None;
                    if left > 0 {
                        error = Some(BodyError::Unreadable);
                        // After an early end the connection ends by itself.
                        if !matches!(read, Ok(Ok(()))) || left > plan.max_unread() as u64 {
                            unread = Unread::Lost;
                        }
                    }
                }
                Unread::Chunked(ref mut at) => {
                    let read = until(read_by, self.read_chunks(at, max + 1, &mut body)).await;
                    match read {
                        Ok(Ok(())) if body.len() > max => error = Some(BodyError::TooLarge),
                        Ok(Ok(())) => unread = Unread::None,
                        _ => {
                            error = Some(BodyError::Unreadable);
                            unread = Unread::Lost;
                        }
                    }
                }
                Unread::None | Unread::Lost => {}
            }
            if error.is_some() {
                body = Vec::new();
                if expects_continue && !matches!(unread, Unread::None) {
                    unread = Unread::Lost;
                }
            }

            let mut req = Request::new(
                head.method,
                head.target,
                head.version,
                head.headers,
                Body::from(body),
            );
            if let Some(error) = error {
                req.extensions_mut().insert(error);
            }
            let client_cancel = CancellationToken::new();
            req.extensions_mut()
                .insert(ClientCancel(client_cancel.clone()));

            let fut = handler.call(req, info);
            tokio::pin!(fut);
            let resp = tokio::select! {
                resp = &mut fut => resp,
                end = self.watch_client_gone(), if matches!(unread, Unread::None) => match end {
                    // Matching Go `net/http`: a client EOF (`FIN`, whether plain close or
                    // half-close) cancels the request context so multi-item batches stop starting
                    // further calls and release admission slots promptly, while still awaiting
                    // the handler and writing whatever response it produced (complete single-call
                    // reply or partial batch array). The next read then ends the connection.
                    ClientEnd::HalfClosed => {
                        client_cancel.cancel();
                        fut.await
                    }
                    // A reset client cannot read a response: cancel context and abandon.
                    ClientEnd::Reset => {
                        client_cancel.cancel();
                        return;
                    }
                },
            };

            if graceful.is_cancelled() {
                persistence.refuse();
            }
            let rest = (unread, plan.max_unread());
            let kept = self
                .respond(resp, &persistence, rest, read_by, write_by)
                .await;
            drop(admit_guard);
            if !kept {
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

    /// Resuming the head scan at `previous_len - 3` finds exactly the terminator a full scan
    /// finds, for every split point of every terminator shape.
    #[test]
    fn resumable_head_scan_matches_full_scan_at_every_split() {
        for raw in [
            &b"GET / HTTP/1.1\r\nHost: x\r\n\r\nrest"[..],
            b"GET / HTTP/1.1\nHost: x\n\nrest",
            b"GET / HTTP/1.1\r\nHost: x\n\r\nrest",
            b"GET / HTTP/1.1\r\nHost: x\r\n\nrest",
            b"\r\n\r\nGET",
            b"\n\n",
            b"GET / HTTP/1.1\r\nHost: x\r\n",
        ] {
            let full = find_head_end(raw, 0);
            for chunk in 1..=raw.len() {
                let (mut len, mut scan_from, mut found) = (0, 0, None);
                while len < raw.len() && found.is_none() {
                    len = (len + chunk).min(raw.len());
                    found = find_head_end(&raw[..len], scan_from);
                    scan_from = len.saturating_sub(3);
                }
                assert_eq!(
                    found,
                    full,
                    "{:?} chunk={chunk}",
                    String::from_utf8_lossy(raw)
                );
            }
        }
        assert_eq!(find_head_end(b"\r\n\r\nGET", 0), Some(4));
        assert_eq!(find_head_end(b"\n\n", 0), Some(2));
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
