//! HTTP/1.1 server connection loop.
//!
//! One task per accepted connection reads a request head (`<= max_header_bytes + 4096`,
//! Go `DefaultMaxHeaderBytes` semantics), buffers a `Content-Length` or chunked body up to
//! `max_body_bytes`, runs the handler while watching the socket for the client going away
//! (dropping the handler future cancels in-flight work, like Go's request context), and writes
//! a buffered response. Keep-alive, `Expect: 100-continue`, read / idle / write timeouts,
//! graceful shutdown (finish the current response, then close; idle connections close at once)
//! and forced shutdown are supported. A `101` response carrying an upgrade callback hands the
//! raw connection to that callback (WebSocket).

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;

use super::http::{
    body_allowed_for_status, canonical_header_name, header, is_token_byte, Body, BoxFuture,
    HeaderMap, HeaderValue, Method, Request, Response, ResponseGuard, StatusCode, Uri, Version,
};
use super::{Io, Upgraded};

/// Go `http.DefaultMaxHeaderBytes`.
pub const DEFAULT_MAX_HEADER_BYTES: usize = 1 << 20;
/// Default buffered request-body cap (the JSON-RPC 5 MiB request limit).
pub const DEFAULT_MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// Body of the `501` answer to an unsupported `Transfer-Encoding` (Go `server.go`).
const UNSUPPORTED_TE_BODY: &str = "Unsupported transfer encoding";

/// Per-connection limits and timeouts (`Duration::ZERO` disables a timeout).
#[derive(Debug, Clone, Copy)]
pub struct ConnConfig {
    /// Bound on reading one whole request (head and body).
    pub read_timeout: Duration,
    /// Bound on writing one response.
    pub write_timeout: Duration,
    /// Bound on waiting for the next request on a keep-alive connection (falls back to
    /// `read_timeout` when zero).
    pub idle_timeout: Duration,
    pub max_header_bytes: usize,
    /// Bodies larger than this are not buffered: the handler sees an empty body plus a
    /// [`BodyOverflow`] extension and the connection closes after the response.
    pub max_body_bytes: usize,
}

impl Default for ConnConfig {
    fn default() -> Self {
        Self {
            read_timeout: Duration::ZERO,
            write_timeout: Duration::ZERO,
            idle_timeout: Duration::ZERO,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

/// Addresses of an accepted connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnInfo {
    pub remote_addr: SocketAddr,
    pub local_addr: SocketAddr,
}

/// Request extension: the declared or chunked body exceeded [`ConnConfig::max_body_bytes`]
/// and was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyOverflow;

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
}

/// Request handler.
pub trait Handler: Send + Sync + 'static {
    /// Admission hook run after the head is parsed and BEFORE the body is read. `Err(resp)`
    /// answers with `resp` without reading the body and closes the connection; `Ok(guard)`
    /// proceeds, keeping `guard` alive until the response has been written.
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

enum ReadErr {
    Eof,
    Io,
    Timeout,
    TooLarge,
    Bad(&'static str),
    Version,
    NotImplemented,
}

struct Head {
    method: Method,
    target: Uri,
    version: Version,
    headers: HeaderMap,
}

enum BodyPlan {
    None,
    Length(usize),
    Chunked,
    Overflow,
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

fn parse_version(proto: &str) -> Result<Version, ReadErr> {
    match proto {
        "HTTP/1.1" => Ok(Version::HTTP_11),
        "HTTP/1.0" => Ok(Version::HTTP_10),
        _ => {
            let digits = proto
                .strip_prefix("HTTP/")
                .and_then(|v| v.split_once('.'))
                .filter(|(a, b)| {
                    a.len() == 1
                        && b.len() == 1
                        && a.bytes().all(|c| c.is_ascii_digit())
                        && b.bytes().all(|c| c.is_ascii_digit())
                });
            match digits {
                Some(_) => Err(ReadErr::Version),
                None => Err(ReadErr::Bad("malformed HTTP version")),
            }
        }
    }
}

fn parse_head(raw: &[u8]) -> Result<Head, ReadErr> {
    let mut lines = raw
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    let request_line = lines.next().ok_or(ReadErr::Bad("malformed request line"))?;
    let request_line =
        std::str::from_utf8(request_line).map_err(|_| ReadErr::Bad("malformed request line"))?;
    let (method, rest) = request_line
        .split_once(' ')
        .ok_or(ReadErr::Bad("malformed HTTP request"))?;
    let (target, proto) = rest
        .split_once(' ')
        .ok_or(ReadErr::Bad("malformed HTTP request"))?;
    let method =
        Method::from_bytes(method.as_bytes()).map_err(|_| ReadErr::Bad("invalid method"))?;
    let version = parse_version(proto)?;
    let target = Uri::from_target(target).map_err(|_| ReadErr::Bad("invalid request target"))?;

    let mut headers = HeaderMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            return Err(ReadErr::Bad("malformed MIME header line"));
        }
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or(ReadErr::Bad("malformed MIME header line"))?;
        let name = &line[..colon];
        if name.is_empty() || !name.iter().all(|&b| is_token_byte(b)) {
            return Err(ReadErr::Bad("invalid header name"));
        }
        let value = trim_ows(&line[colon + 1..]);
        if value.iter().any(|&b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(ReadErr::Bad("invalid header value"));
        }
        let name = std::str::from_utf8(name).map_err(|_| ReadErr::Bad("invalid header name"))?;
        let value =
            HeaderValue::try_from_bytes(value).map_err(|_| ReadErr::Bad("invalid header value"))?;
        headers.append(name, value);
    }
    Ok(Head {
        method,
        target,
        version,
        headers,
    })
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
        return Err(ReadErr::NotImplemented);
    }
    Ok(true)
}

/// Go `fixLength` for requests: every `Content-Length` field must be a plain decimal and all
/// fields must be the SAME string once trimmed (Go compares `textproto.TrimString` values, so
/// `59` and `059` conflict even though they parse equal) — `400` otherwise, even alongside
/// `Transfer-Encoding: chunked`; a chunked request then drops `Content-Length` and is read
/// chunked.
fn body_plan(head: &mut Head, max_body: usize) -> Result<BodyPlan, ReadErr> {
    let chunked = take_transfer_encoding(head)?;
    let mut declared: Option<u64> = None;
    let mut first_raw: Option<String> = None;
    for v in head.headers.get_all(header::CONTENT_LENGTH).iter() {
        let s = v
            .to_str()
            .map_err(|_| ReadErr::Bad("bad Content-Length"))?
            .trim_matches([' ', '\t']);
        match &first_raw {
            Some(first) if first != s => return Err(ReadErr::Bad("bad Content-Length")),
            Some(_) => {}
            None => first_raw = Some(s.to_owned()),
        }
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ReadErr::Bad("bad Content-Length"));
        }
        let n: u64 = s.parse().map_err(|_| ReadErr::Bad("bad Content-Length"))?;
        declared = Some(n);
    }
    if chunked {
        head.headers.remove(header::CONTENT_LENGTH);
        return Ok(BodyPlan::Chunked);
    }
    Ok(match declared {
        None | Some(0) => BodyPlan::None,
        Some(n) if n > max_body as u64 => BodyPlan::Overflow,
        Some(n) => BodyPlan::Length(n as usize),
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
        return Err(ReadErr::Bad("invalid chunk size"));
    }
    let size = std::str::from_utf8(size).map_err(|_| ReadErr::Bad("invalid chunk size"))?;
    u64::from_str_radix(size, 16).map_err(|_| ReadErr::Bad("invalid chunk size"))
}

fn wants_close(version: Version, headers: &HeaderMap) -> bool {
    match version {
        Version::Http10 => !headers.has_token(header::CONNECTION, "keep-alive"),
        Version::Http11 => headers.has_token(header::CONNECTION, "close"),
    }
}

/// Serializes `resp` as an HTTP/1.x response (head, plus body unless `head_only`).
pub(crate) fn encode_response(
    resp: &Response,
    version: Version,
    head_only: bool,
    close: bool,
) -> Vec<u8> {
    let status = resp.status();
    let body = resp.body().as_bytes();
    let mut out = Vec::with_capacity(128 + body.len());
    out.extend_from_slice(version.as_str().as_bytes());
    out.push(b' ');
    out.extend_from_slice(status.as_u16().to_string().as_bytes());
    out.push(b' ');
    out.extend_from_slice(
        status
            .canonical_reason()
            .unwrap_or("status code")
            .as_bytes(),
    );
    out.extend_from_slice(b"\r\n");
    for (name, value) in resp.headers().iter() {
        out.extend_from_slice(canonical_header_name(name).as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    let allowed = body_allowed_for_status(status);
    if allowed && !resp.headers().contains_key(header::CONTENT_LENGTH) {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    if close && !resp.headers().has_token(header::CONNECTION, "close") {
        out.extend_from_slice(b"Connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    if allowed && !head_only {
        out.extend_from_slice(body);
    }
    out
}

fn plain_error(status: StatusCode, msg: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n{} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or(""),
        status.as_u16(),
        msg
    )
    .into_bytes()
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

    async fn read_head(&mut self) -> Result<Head, ReadErr> {
        let limit = self.cfg.max_header_bytes.saturating_add(4096);
        let mut scan_from = 0;
        loop {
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
                Ok(0) => return Err(ReadErr::Bad("unexpected EOF")),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
    }

    async fn read_exact_body(&mut self, n: usize) -> Result<Vec<u8>, ReadErr> {
        while self.buf.len() < n {
            match self.fill().await {
                Ok(0) => return Err(ReadErr::Bad("unexpected EOF")),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
        Ok(self.buf.drain(..n).collect())
    }

    async fn read_line(&mut self, max: usize) -> Result<Vec<u8>, ReadErr> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.buf.len() > max {
                return Err(ReadErr::Bad("chunk line too long"));
            }
            match self.fill().await {
                Ok(0) => return Err(ReadErr::Bad("unexpected EOF")),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
    }

    /// Reads one chunk-size line, which (Go `readChunkLine`) must end in CRLF with no other CR.
    async fn read_chunk_line(&mut self, max: usize) -> Result<Vec<u8>, ReadErr> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                line.pop();
                if line.pop() != Some(b'\r') {
                    return Err(ReadErr::Bad("chunked line ends with bare LF"));
                }
                if line.contains(&b'\r') {
                    return Err(ReadErr::Bad("invalid CR in chunked line"));
                }
                return Ok(line);
            }
            if self.buf.len() > max {
                return Err(ReadErr::Bad("chunk line too long"));
            }
            match self.fill().await {
                Ok(0) => return Err(ReadErr::Bad("unexpected EOF")),
                Ok(_) => {}
                Err(_) => return Err(ReadErr::Io),
            }
        }
    }

    /// Decodes a chunked body; returns `Ok(None)` when it exceeds `max`.
    async fn read_chunked(&mut self, max: usize) -> Result<Option<Vec<u8>>, ReadErr> {
        let mut body = Vec::new();
        loop {
            let line = self.read_chunk_line(4096).await?;
            let size = parse_chunk_size(&line)?;
            if size == 0 {
                // Trailers until an empty line.
                loop {
                    if self.read_line(8192).await?.is_empty() {
                        return Ok(Some(body));
                    }
                }
            }
            if (body.len() as u64).saturating_add(size) > max as u64 {
                return Ok(None);
            }
            let data = self.read_exact_body(size as usize).await?;
            body.extend_from_slice(&data);
            if self.read_exact_body(2).await? != b"\r\n" {
                return Err(ReadErr::Bad("malformed chunked encoding"));
            }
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

    async fn write_all_timed(&mut self, bytes: &[u8]) -> bool {
        let deadline = deadline_after(self.cfg.write_timeout);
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

    async fn reply_error(&mut self, status: StatusCode, msg: &str) {
        let bytes = plain_error(status, msg);
        if self.write_all_timed(&bytes).await {
            self.close_write_and_drain().await;
        }
    }

    async fn run(mut self, info: ConnInfo, handler: Arc<dyn Handler>, graceful: CancellationToken) {
        let mut first = true;
        loop {
            // Wait for the start of the next request.
            let mut deadline = deadline_after(self.cfg.read_timeout);
            if self.buf.is_empty() {
                let wait = if first || self.cfg.idle_timeout.is_zero() {
                    deadline
                } else {
                    deadline_after(self.cfg.idle_timeout)
                };
                let got = tokio::select! {
                    () = graceful.cancelled() => return,
                    r = until(wait, self.fill()) => r,
                };
                match got {
                    Ok(Ok(n)) if n > 0 => {}
                    _ => return,
                }
                if !first {
                    deadline = deadline_after(self.cfg.read_timeout);
                }
            }
            first = false;

            let mut head = match until(deadline, self.read_head()).await.and_then(|r| r) {
                Ok(h) => h,
                Err(ReadErr::Eof | ReadErr::Io | ReadErr::Timeout) => return,
                Err(ReadErr::TooLarge) => {
                    return self
                        .reply_error(
                            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
                            "Request Header Fields Too Large",
                        )
                        .await;
                }
                Err(ReadErr::Version) => {
                    return self
                        .reply_error(
                            StatusCode::HTTP_VERSION_NOT_SUPPORTED,
                            "HTTP Version Not Supported",
                        )
                        .await;
                }
                Err(ReadErr::NotImplemented) => {
                    return self
                        .reply_error(StatusCode::NOT_IMPLEMENTED, "Not Implemented")
                        .await;
                }
                Err(ReadErr::Bad(msg)) => {
                    return self
                        .reply_error(StatusCode::BAD_REQUEST, &format!("Bad Request: {msg}"))
                        .await;
                }
            };

            let plan = match body_plan(&mut head, self.cfg.max_body_bytes) {
                Ok(p) => p,
                Err(ReadErr::NotImplemented) => {
                    // Go `server.go` `isUnsupportedTEError`: the coding is not echoed back.
                    let bytes = format!(
                        "HTTP/1.1 501 Not Implemented\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n{UNSUPPORTED_TE_BODY}"
                    );
                    if self.write_all_timed(bytes.as_bytes()).await {
                        self.close_write_and_drain().await;
                    }
                    return;
                }
                Err(_) => {
                    return self
                        .reply_error(StatusCode::BAD_REQUEST, "Bad Request: bad Content-Length")
                        .await;
                }
            };
            let admitted = handler.admit(
                &RequestHead {
                    method: &head.method,
                    uri: &head.target,
                    version: head.version,
                    headers: &head.headers,
                },
                &info,
            );
            let admit_guard = match admitted {
                Ok(guard) => guard,
                Err(refusal) => {
                    let bytes =
                        encode_response(&refusal, head.version, head.method == Method::HEAD, true);
                    if self.write_all_timed(&bytes).await {
                        self.close_write_and_drain().await;
                    }
                    return;
                }
            };
            let mut close = wants_close(head.version, &head.headers);
            let expects_continue = head.version == Version::HTTP_11
                && head
                    .headers
                    .get_str(header::EXPECT)
                    .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));
            if expects_continue
                && matches!(plan, BodyPlan::Length(_) | BodyPlan::Chunked)
                && !self.write_all_timed(b"HTTP/1.1 100 Continue\r\n\r\n").await
            {
                return;
            }

            let mut overflow = false;
            let body = match plan {
                BodyPlan::None => Vec::new(),
                BodyPlan::Overflow => {
                    overflow = true;
                    Vec::new()
                }
                BodyPlan::Length(n) => match until(deadline, self.read_exact_body(n)).await {
                    Ok(Ok(b)) => b,
                    _ => return,
                },
                BodyPlan::Chunked => {
                    let max = self.cfg.max_body_bytes;
                    match until(deadline, self.read_chunked(max)).await {
                        Ok(Ok(Some(b))) => b,
                        Ok(Ok(None)) => {
                            overflow = true;
                            Vec::new()
                        }
                        Ok(Err(ReadErr::Bad(msg))) => {
                            return self
                                .reply_error(
                                    StatusCode::BAD_REQUEST,
                                    &format!("Bad Request: {msg}"),
                                )
                                .await;
                        }
                        _ => return,
                    }
                }
            };
            if overflow {
                close = true;
            }

            let version = head.version;
            let head_only = head.method == Method::HEAD;
            let mut req = Request::new(
                head.method,
                head.target,
                head.version,
                head.headers,
                Body::from(body),
            );
            if overflow {
                req.extensions_mut().insert(BodyOverflow);
            }
            let client_cancel = CancellationToken::new();
            req.extensions_mut()
                .insert(ClientCancel(client_cancel.clone()));

            let fut = handler.call(req, info);
            tokio::pin!(fut);
            let mut resp = tokio::select! {
                resp = &mut fut => resp,
                end = self.watch_client_gone() => match end {
                    // Matching Go `net/http`: a client EOF (`FIN`, whether plain close or
                    // half-close) cancels the request context so multi-item batches stop starting
                    // further calls and release admission slots promptly, while still awaiting
                    // the handler and writing whatever response it produced (complete single-call
                    // reply or partial batch array) before closing the connection.
                    ClientEnd::HalfClosed => {
                        close = true;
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
            resp.set_version(version);

            let upgrade = if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
                resp.take_on_upgrade()
            } else {
                None
            };
            if upgrade.is_none()
                && (graceful.is_cancelled()
                    || resp.headers().has_token(header::CONNECTION, "close"))
            {
                close = true;
            }
            let bytes = encode_response(&resp, version, head_only, close && upgrade.is_none());
            let written = self.write_all_timed(&bytes).await;
            drop(resp);
            drop(admit_guard);
            if !written {
                return;
            }
            if let Some(cb) = upgrade {
                let upgraded = Upgraded {
                    io: Box::new(self.io),
                    read_buf: std::mem::take(&mut self.buf),
                };
                cb(upgraded).await;
                return;
            }
            if close {
                self.close_write_and_drain().await;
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

    async fn roundtrip(raw: &[u8], cfg: ConnConfig) -> String {
        let (client, server) = duplex(1 << 20);
        let handler: Arc<dyn Handler> = Arc::new(|req: Request, _info: ConnInfo| async move {
            let overflow = req.extensions().get::<BodyOverflow>().is_some();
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
    async fn oversized_bodies_are_flagged_and_close() {
        let cfg = ConnConfig {
            max_body_bytes: 4,
            ..ConnConfig::default()
        };
        let out = roundtrip(
            b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\n",
            cfg,
        )
        .await;
        assert!(out.contains("overflow=true"), "{out}");
        assert!(out.contains("Connection: close"), "{out}");

        let out = roundtrip(
            b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
            cfg,
        )
        .await;
        assert!(out.contains("overflow=true"), "{out}");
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
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(8192));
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
        assert!(out.contains("Connection: close"), "{out}");
    }
}
