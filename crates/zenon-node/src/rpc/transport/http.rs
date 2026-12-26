//! Minimal buffered HTTP/1.1 message types (`Method`, `StatusCode`, `HeaderMap`, `Uri`,
//! `Request`, `Response`) shared by the JSON-RPC server, the node listener and the localhost
//! client. Bodies are fully buffered: JSON-RPC requests are capped at 5 MiB and responses are
//! produced in one piece, so no streaming body abstraction is needed.

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::Ipv6Addr;
use std::pin::Pin;

use crate::rpc::transport::text::{cut, text_of};
use crate::rpc::transport::Upgraded;

/// Boxed `Send` future used for handlers and upgrade callbacks.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lowercase header-name constants.
pub mod header {
    pub const ACCEPT: &str = "accept";
    pub const ACCEPT_ENCODING: &str = "accept-encoding";
    pub const ACCESS_CONTROL_ALLOW_HEADERS: &str = "access-control-allow-headers";
    pub const ACCESS_CONTROL_ALLOW_METHODS: &str = "access-control-allow-methods";
    pub const ACCESS_CONTROL_ALLOW_ORIGIN: &str = "access-control-allow-origin";
    pub const ACCESS_CONTROL_MAX_AGE: &str = "access-control-max-age";
    pub const ACCESS_CONTROL_REQUEST_HEADERS: &str = "access-control-request-headers";
    pub const ACCESS_CONTROL_REQUEST_METHOD: &str = "access-control-request-method";
    pub const AUTHORIZATION: &str = "authorization";
    pub const CONNECTION: &str = "connection";
    pub const CONTENT_ENCODING: &str = "content-encoding";
    pub const CONTENT_LENGTH: &str = "content-length";
    pub const CONTENT_TYPE: &str = "content-type";
    pub const EXPECT: &str = "expect";
    pub const HOST: &str = "host";
    pub const ORIGIN: &str = "origin";
    pub const SEC_WEBSOCKET_ACCEPT: &str = "sec-websocket-accept";
    pub const SEC_WEBSOCKET_KEY: &str = "sec-websocket-key";
    pub const SEC_WEBSOCKET_VERSION: &str = "sec-websocket-version";
    pub const TRAILER: &str = "trailer";
    pub const TRANSFER_ENCODING: &str = "transfer-encoding";
    pub const UPGRADE: &str = "upgrade";
    pub const USER_AGENT: &str = "user-agent";
    pub const VARY: &str = "vary";
    pub const X_CONTENT_TYPE_OPTIONS: &str = "x-content-type-options";
}

/// Error building or parsing an HTTP message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError(pub String);

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HttpError {}

/// Case-sensitive HTTP request method.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Method(Cow<'static, str>);

impl Method {
    pub const GET: Method = Method(Cow::Borrowed("GET"));
    pub const POST: Method = Method(Cow::Borrowed("POST"));
    pub const PUT: Method = Method(Cow::Borrowed("PUT"));
    pub const DELETE: Method = Method(Cow::Borrowed("DELETE"));
    pub const HEAD: Method = Method(Cow::Borrowed("HEAD"));
    pub const OPTIONS: Method = Method(Cow::Borrowed("OPTIONS"));
    pub const PATCH: Method = Method(Cow::Borrowed("PATCH"));
    pub const CONNECT: Method = Method(Cow::Borrowed("CONNECT"));
    pub const TRACE: Method = Method(Cow::Borrowed("TRACE"));

    /// Parses a method token (RFC 9110 `token`).
    pub fn from_bytes(raw: &[u8]) -> Result<Self, HttpError> {
        if raw.is_empty() || !raw.iter().all(|&b| is_token_byte(b)) {
            return Err(HttpError("invalid method".to_owned()));
        }
        let s = std::str::from_utf8(raw).map_err(|_| HttpError("invalid method".to_owned()))?;
        for known in [
            Self::GET,
            Self::POST,
            Self::PUT,
            Self::DELETE,
            Self::HEAD,
            Self::OPTIONS,
            Self::PATCH,
            Self::CONNECT,
            Self::TRACE,
        ] {
            if known.as_str() == s {
                return Ok(known);
            }
        }
        Ok(Self(Cow::Owned(s.to_owned())))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// HTTP status code.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StatusCode(u16);

impl StatusCode {
    pub const CONTINUE: StatusCode = StatusCode(100);
    pub const SWITCHING_PROTOCOLS: StatusCode = StatusCode(101);
    pub const OK: StatusCode = StatusCode(200);
    pub const NO_CONTENT: StatusCode = StatusCode(204);
    pub const NOT_MODIFIED: StatusCode = StatusCode(304);
    pub const BAD_REQUEST: StatusCode = StatusCode(400);
    pub const UNAUTHORIZED: StatusCode = StatusCode(401);
    pub const FORBIDDEN: StatusCode = StatusCode(403);
    pub const NOT_FOUND: StatusCode = StatusCode(404);
    pub const METHOD_NOT_ALLOWED: StatusCode = StatusCode(405);
    pub const REQUEST_TIMEOUT: StatusCode = StatusCode(408);
    pub const PAYLOAD_TOO_LARGE: StatusCode = StatusCode(413);
    pub const UNSUPPORTED_MEDIA_TYPE: StatusCode = StatusCode(415);
    pub const EXPECTATION_FAILED: StatusCode = StatusCode(417);
    pub const UPGRADE_REQUIRED: StatusCode = StatusCode(426);
    pub const TOO_MANY_REQUESTS: StatusCode = StatusCode(429);
    pub const REQUEST_HEADER_FIELDS_TOO_LARGE: StatusCode = StatusCode(431);
    pub const INTERNAL_SERVER_ERROR: StatusCode = StatusCode(500);
    pub const NOT_IMPLEMENTED: StatusCode = StatusCode(501);
    pub const BAD_GATEWAY: StatusCode = StatusCode(502);
    pub const SERVICE_UNAVAILABLE: StatusCode = StatusCode(503);
    pub const HTTP_VERSION_NOT_SUPPORTED: StatusCode = StatusCode(505);

    /// Builds a status code from a 3-digit number (`100..=999`).
    pub fn from_u16(code: u16) -> Result<Self, HttpError> {
        if (100..1000).contains(&code) {
            Ok(Self(code))
        } else {
            Err(HttpError(format!("invalid status code {code}")))
        }
    }

    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }

    #[must_use]
    pub const fn is_informational(self) -> bool {
        self.0 >= 100 && self.0 < 200
    }

    #[must_use]
    pub const fn is_success(self) -> bool {
        self.0 >= 200 && self.0 < 300
    }

    /// Standard reason phrase (Go `http.StatusText`), or `None` for unregistered codes.
    #[must_use]
    pub fn canonical_reason(self) -> Option<&'static str> {
        Some(match self.0 {
            100 => "Continue",
            101 => "Switching Protocols",
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            204 => "No Content",
            206 => "Partial Content",
            301 => "Moved Permanently",
            302 => "Found",
            304 => "Not Modified",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            406 => "Not Acceptable",
            408 => "Request Timeout",
            411 => "Length Required",
            413 => "Request Entity Too Large",
            414 => "Request URI Too Long",
            415 => "Unsupported Media Type",
            417 => "Expectation Failed",
            426 => "Upgrade Required",
            429 => "Too Many Requests",
            431 => "Request Header Fields Too Large",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            505 => "HTTP Version Not Supported",
            _ => return None,
        })
    }
}

impl fmt::Debug for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for StatusCode {
    /// Formats as Go `Response.Status` (`"200 OK"`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}",
            self.0,
            self.canonical_reason().unwrap_or("<unknown status code>")
        )
    }
}

impl PartialEq<u16> for StatusCode {
    fn eq(&self, other: &u16) -> bool {
        self.0 == *other
    }
}

/// HTTP protocol version.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Version {
    Http10,
    #[default]
    Http11,
}

impl Version {
    pub const HTTP_10: Version = Version::Http10;
    pub const HTTP_11: Version = Version::Http11;

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http10 => "HTTP/1.0",
            Self::Http11 => "HTTP/1.1",
        }
    }
}

impl fmt::Debug for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Header value bytes (any octet except `\r`, `\n` and NUL).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HeaderValue(Vec<u8>);

impl HeaderValue {
    /// Builds a value from a static string, panicking on `\r`, `\n` or NUL (programmer error).
    #[must_use]
    pub fn from_static(s: &'static str) -> Self {
        Self::try_from_bytes(s.as_bytes()).expect("static header value contains CR, LF or NUL")
    }

    /// Builds a value from a string, rejecting `\r`, `\n` and NUL.
    pub fn try_from_str(s: &str) -> Result<Self, HttpError> {
        Self::try_from_bytes(s.as_bytes())
    }

    /// Builds a value from raw bytes, rejecting `\r`, `\n` and NUL.
    pub fn try_from_bytes(b: &[u8]) -> Result<Self, HttpError> {
        if b.iter().any(|&c| c == b'\r' || c == b'\n' || c == 0) {
            return Err(HttpError("invalid header value".to_owned()));
        }
        Ok(Self(b.to_vec()))
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Returns the value as `&str` if it only holds visible ASCII, space and tab.
    pub fn to_str(&self) -> Result<&str, HttpError> {
        if self
            .0
            .iter()
            .all(|&b| b == b'\t' || (0x20..0x7f).contains(&b))
        {
            std::str::from_utf8(&self.0).map_err(|_| HttpError("non-ascii header".to_owned()))
        } else {
            Err(HttpError("header value is not visible ASCII".to_owned()))
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.0))
    }
}

impl From<&str> for HeaderValue {
    fn from(s: &str) -> Self {
        Self(
            s.bytes()
                .filter(|&b| b != b'\r' && b != b'\n' && b != 0)
                .collect(),
        )
    }
}

impl From<String> for HeaderValue {
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl From<&String> for HeaderValue {
    fn from(s: &String) -> Self {
        Self::from(s.as_str())
    }
}

/// Multi-valued, case-insensitive header map preserving insertion order.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HeaderMap {
    entries: Vec<(String, HeaderValue)>,
}

/// All values of one header name.
pub struct GetAll<'a> {
    values: Vec<&'a HeaderValue>,
}

impl<'a> GetAll<'a> {
    pub fn iter(&self) -> impl Iterator<Item = &'a HeaderValue> + '_ {
        self.values.iter().copied()
    }
}

impl HeaderMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the first value of `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&HeaderValue> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }

    /// Returns every value of `name` in insertion order.
    #[must_use]
    pub fn get_all(&self, name: &str) -> GetAll<'_> {
        GetAll {
            values: self
                .entries
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
                .collect(),
        }
    }

    /// Replaces every value of `name` with `value`, returning the previous first value.
    pub fn insert(&mut self, name: &str, value: impl Into<HeaderValue>) -> Option<HeaderValue> {
        let prev = self.remove(name);
        self.entries.push((name.to_ascii_lowercase(), value.into()));
        prev
    }

    /// Appends `value` to `name` without removing existing values.
    pub fn append(&mut self, name: &str, value: impl Into<HeaderValue>) {
        self.entries.push((name.to_ascii_lowercase(), value.into()));
    }

    /// Removes every value of `name`, returning the first one.
    pub fn remove(&mut self, name: &str) -> Option<HeaderValue> {
        let mut first = None;
        self.entries.retain(|(k, v)| {
            if k.eq_ignore_ascii_case(name) {
                if first.is_none() {
                    first = Some(v.clone());
                }
                false
            } else {
                true
            }
        });
        first
    }

    #[must_use]
    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Iterates `(lowercase name, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &HeaderValue)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `name`'s first value as a trimmed `&str` (`None` if absent or not ASCII).
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
    }

    /// Reports whether a value of the comma-separated `name` header lists `token`, whatever its
    /// ASCII case (Go `httpguts.HeaderValuesContainsToken`).
    #[must_use]
    pub fn has_token(&self, name: &str, token: &str) -> bool {
        self.get_all(name).iter().any(|value| {
            let mut parts = value.as_bytes().split(|&b| b == b',');
            parts.any(|part| trim_ows(part).eq_ignore_ascii_case(token.as_bytes()))
        })
    }

    /// Reports whether `word` stands somewhere in the first value of `name`, between commas, blanks
    /// or its ends (Go net/http `hasToken`).
    #[must_use]
    pub fn has_word(&self, name: &str, word: &str) -> bool {
        self.get(name).is_some_and(|value| {
            let mut words = value.as_bytes().split(|b| matches!(b, b' ' | b',' | b'\t'));
            words.any(|part| part.eq_ignore_ascii_case(word.as_bytes()))
        })
    }
}

/// Cuts the spaces and tabs off both ends (Go `httpguts.trimOWS`).
pub(crate) fn trim_ows(mut v: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = v {
        v = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = v {
        v = rest;
    }
    v
}

impl fmt::Debug for HeaderMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(k, v)| (k, v)))
            .finish()
    }
}

/// Canonical MIME header key (Go `textproto.CanonicalMIMEHeaderKey`): `content-type` ->
/// `Content-Type`.
#[must_use]
pub fn canonical_header_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = true;
    for c in name.chars() {
        if upper {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c.to_ascii_lowercase());
        }
        upper = c == '-';
    }
    out
}

/// Formats a Unix time as the `Date` header does (Go `http.TimeFormat`):
/// `Thu, 01 Jan 1970 00:00:00 GMT`.
#[must_use]
pub fn http_date(unix: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (days, second) = (unix / 86_400, unix % 86_400);
    // The calendar repeats every 400 years. Counting years from March puts the leap day last.
    let shifted = days + 719_468;
    let (era, day) = (shifted / 146_097, shifted % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let march_month = (5 * day + 2) / 153;
    let month = (march_month + 2) % 12;
    let year = era * 400 + year + u64::from(month < 2);
    format!(
        "{}, {:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS[(days % 7) as usize],
        day - (153 * march_month + 2) / 5 + 1,
        MONTHS[month as usize],
        second / 3_600,
        second / 60 % 60,
        second % 60,
    )
}

/// HTTP request target, taken apart as Go `url.ParseRequestURI` does.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Uri {
    raw: String,
    host: String,
    path: String,
    query: Option<String>,
}

impl Uri {
    /// Parses a raw request target: `/path?query`, `http://host/path`, `host:port` or `*`.
    /// Whatever Go refuses here is a `400 Bad Request` in its `net/http`.
    pub fn from_target(raw: impl AsRef<[u8]>) -> Result<Self, HttpError> {
        let raw = raw.as_ref();
        if raw.is_empty() || raw.iter().any(|&b| b <= 0x20 || b == 0x7f) {
            return Err(HttpError("invalid request target".to_owned()));
        }
        let mut uri = Self {
            raw: text_of(raw),
            ..Self::default()
        };
        if raw == b"*" {
            uri.path = "*".to_owned();
            return Ok(uri);
        }
        let (scheme, rest) = split_scheme(raw)?;
        let (mut path, query) = match cut(rest, b'?') {
            Some((path, query)) => (path, Some(query)),
            None => (rest, None),
        };
        uri.query = query.map(text_of);
        if !path.starts_with(b"/") {
            // After a scheme this is opaque (`localhost:80`): neither a host nor a path.
            return match scheme.is_empty() {
                true => Err(HttpError("invalid URI for request".to_owned())),
                false => Ok(uri),
            };
        }
        // Without a scheme a leading `//` belongs to the path.
        if let Some(rest) = path.strip_prefix(b"//").filter(|_| !scheme.is_empty()) {
            let (authority, tail) = split_at_byte(rest, b'/');
            path = tail;
            uri.host = parse_authority(scheme, authority)?;
        }
        uri.path = unescape(path, UrlPart::Other)?;
        Ok(uri)
    }

    /// Go `URL.Host`: the `host:port` of `http://user@host:port/path`, if any.
    #[must_use]
    pub fn authority(&self) -> Option<&str> {
        (!self.host.is_empty()).then_some(self.host.as_str())
    }

    /// Unescaped path; `/` for a target without one.
    #[must_use]
    pub fn path(&self) -> &str {
        if self.path.is_empty() {
            "/"
        } else {
            &self.path
        }
    }

    /// Raw query string after `?`, if present.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }
}

impl fmt::Debug for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl fmt::Display for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// What Go `url.Parse` makes of a URL that has a scheme and a host, such as an origin.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HostUrl {
    /// In lower case.
    pub scheme: String,
    pub has_user: bool,
    /// With the port, if any.
    pub host: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl HostUrl {
    /// `None` for a URL that Go refuses or that lacks either part.
    pub(crate) fn parse(raw: &[u8]) -> Option<Self> {
        let (raw, fragment) = cut(raw, b'#').unwrap_or((raw, b""));
        if raw.iter().any(|&b| b < 0x20 || b == 0x7f) {
            return None;
        }
        let (scheme, rest) = split_scheme(raw).ok()?;
        let (rest, query) = cut(rest, b'?').unwrap_or((rest, b""));
        let rest = rest.strip_prefix(b"//").filter(|_| !scheme.is_empty())?;
        let (authority, path) = split_at_byte(rest, b'/');
        let host = parse_authority(scheme, authority).ok()?;
        (!host.is_empty()).then_some(Self {
            has_user: authority.contains(&b'@'),
            host,
            path: unescape(path, UrlPart::Other).ok()?,
            query: text_of(query),
            fragment: unescape(fragment, UrlPart::Other).ok()?,
            scheme: text_of(scheme).to_ascii_lowercase(),
        })
    }
}

/// Go `url.getScheme`: splits `scheme:rest`. A target whose first `:` comes after a byte that no
/// scheme can hold, as in `/?u=http://a/b`, has none.
fn split_scheme(raw: &[u8]) -> Result<(&[u8], &[u8]), HttpError> {
    for (i, b) in raw.iter().enumerate() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if i > 0 => {}
            b':' if i == 0 => return Err(HttpError("missing protocol scheme".to_owned())),
            b':' => return Ok((&raw[..i], &raw[i + 1..])),
            _ => break,
        }
    }
    Ok((b"", raw))
}

/// Splits `raw` before the first `at`.
fn split_at_byte(raw: &[u8], at: u8) -> (&[u8], &[u8]) {
    raw.split_at(raw.iter().position(|&b| b == at).unwrap_or(raw.len()))
}

/// Go `url.parseAuthority`: checks `user:pass@host:port` and returns its host with the port. The
/// host starts after the LAST `@`, so `localhost:80@evil.example` names `evil.example`.
fn parse_authority(scheme: &[u8], authority: &[u8]) -> Result<String, HttpError> {
    let (userinfo, host) = match authority.iter().rposition(|&b| b == b'@') {
        Some(at) => (&authority[..at], &authority[at + 1..]),
        None => (&[][..], authority),
    };
    let host = parse_host(scheme, host)?;
    if !userinfo.iter().copied().all(is_userinfo_byte) {
        return Err(HttpError("invalid userinfo".to_owned()));
    }
    unescape(userinfo, UrlPart::Other)?;
    Ok(host)
}

/// Go `url.parseHost`.
fn parse_host(scheme: &[u8], host: &[u8]) -> Result<String, HttpError> {
    let invalid = || HttpError("invalid host".to_owned());
    let web = [&b"http"[..], b"https"]
        .iter()
        .any(|web| scheme.eq_ignore_ascii_case(web));
    let last = |wanted| host.iter().rposition(|&b| b == wanted);
    match last(b'[') {
        None => {
            let port = match web {
                true => host.iter().position(|&b| b == b':'),
                false => last(b':'),
            };
            if !valid_optional_port(&host[port.unwrap_or(host.len())..]) {
                return Err(invalid());
            }
            unescape(host, UrlPart::Host)
        }
        Some(0) => {
            let end = last(b']').ok_or_else(invalid)?;
            let (name, port) = (&host[1..end], &host[end + 1..]);
            if !valid_optional_port(port) {
                return Err(invalid());
            }
            // `%25` starts a zone, in which any byte valid in a host may be escaped.
            let zone = name.windows(3).position(|w| w == b"%25");
            let (address, zone) = name.split_at(zone.unwrap_or(name.len()));
            let address = unescape(address, UrlPart::Host)?;
            address.parse::<Ipv6Addr>().map_err(|_| invalid())?;
            if zone == b"%25" {
                return Err(invalid());
            }
            let zone = unescape(zone, UrlPart::Zone)?;
            Ok(format!("[{address}{zone}]{}", text_of(port)))
        }
        Some(_) => Err(invalid()),
    }
}

/// Go `url.validOptionalPort`: empty, or `:` and any number of digits.
fn valid_optional_port(port: &[u8]) -> bool {
    port.is_empty()
        || port
            .strip_prefix(b":")
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
}

/// The part of a URL that [`unescape`] reads, as far as the rules differ.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UrlPart {
    Host,
    Zone,
    Other,
}

/// Go `url.unescape`: decodes `%XX`. In a host only bytes that cannot stand for themselves may be
/// escaped, in the zone of an IPv6 address only those that can.
fn unescape(raw: &[u8], part: UrlPart) -> Result<String, HttpError> {
    let invalid = || HttpError(format!("invalid character in {:?}", text_of(raw)));
    let hex = |b: Option<&u8>| b.and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let mut byte = raw[i];
        let valid = if byte == b'%' {
            let high = hex(raw.get(i + 1)).ok_or_else(invalid)?;
            let low = hex(raw.get(i + 2)).ok_or_else(invalid)?;
            byte = (high << 4 | low) as u8;
            i += 2;
            match part {
                UrlPart::Host => byte >= 0x80 || byte == b'%',
                UrlPart::Zone => byte == b'%' || byte == b' ' || is_host_byte(byte),
                UrlPart::Other => true,
            }
        } else {
            part == UrlPart::Other || byte >= 0x80 || is_host_byte(byte)
        };
        if !valid {
            return Err(invalid());
        }
        out.push(byte);
        i += 1;
    }
    Ok(text_of(&out))
}

/// ASCII bytes that may stand unescaped in the host of a URL (Go `shouldEscape`, `encodeHost`).
fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-_.~!$&'()*+,;=:[]<>\"".contains(&b)
}

/// Go `url.validUserinfo` byte set (RFC 3986 userinfo plus `@`, since the host is split at the
/// LAST `@`).
fn is_userinfo_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._:~!$&'()*+,;=%@".contains(&b)
}

/// Fully buffered message body.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Body(Vec<u8>);

impl Body {
    #[must_use]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Body({} bytes)", self.0.len())
    }
}

impl From<Vec<u8>> for Body {
    fn from(v: Vec<u8>) -> Self {
        Self(v)
    }
}

impl From<&[u8]> for Body {
    fn from(v: &[u8]) -> Self {
        Self(v.to_vec())
    }
}

impl From<String> for Body {
    fn from(v: String) -> Self {
        Self(v.into_bytes())
    }
}

impl From<&str> for Body {
    fn from(v: &str) -> Self {
        Self(v.as_bytes().to_vec())
    }
}

/// Error returned by [`to_bytes`] when a body exceeds the caller's limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LengthLimitError;

impl fmt::Display for LengthLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("length limit exceeded")
    }
}

impl std::error::Error for LengthLimitError {}

/// Returns the bytes of `body`, failing if it exceeds `limit`.
pub async fn to_bytes(body: Body, limit: usize) -> Result<Vec<u8>, LengthLimitError> {
    if body.0.len() > limit {
        return Err(LengthLimitError);
    }
    Ok(body.0)
}

/// Typed per-request extension map.
#[derive(Default)]
pub struct Extensions {
    map: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl Extensions {
    pub fn insert<T: Any + Send + Sync>(&mut self, value: T) -> Option<T> {
        self.map
            .insert(TypeId::of::<T>(), Box::new(value))
            .and_then(|prev| prev.downcast::<T>().ok().map(|b| *b))
    }

    #[must_use]
    pub fn get<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.map
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }
}

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Extensions({})", self.map.len())
    }
}

/// Buffered HTTP request.
#[derive(Debug)]
pub struct Request {
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
    extensions: Extensions,
    body: Body,
}

impl Request {
    #[must_use]
    pub fn builder() -> RequestBuilder {
        RequestBuilder {
            method: Method::GET,
            uri: None,
            version: Version::HTTP_11,
            headers: HeaderMap::new(),
            err: None,
        }
    }

    #[must_use]
    pub fn new(method: Method, uri: Uri, version: Version, headers: HeaderMap, body: Body) -> Self {
        Self {
            method,
            uri,
            version,
            headers,
            extensions: Extensions::default(),
            body,
        }
    }

    #[must_use]
    pub fn method(&self) -> &Method {
        &self.method
    }

    #[must_use]
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    #[must_use]
    pub fn version(&self) -> Version {
        self.version
    }

    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.headers
    }

    #[must_use]
    pub fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    pub fn extensions_mut(&mut self) -> &mut Extensions {
        &mut self.extensions
    }

    #[must_use]
    pub fn body(&self) -> &Body {
        &self.body
    }

    #[must_use]
    pub fn into_body(self) -> Body {
        self.body
    }
}

/// Builder for [`Request`].
pub struct RequestBuilder {
    method: Method,
    uri: Option<Uri>,
    version: Version,
    headers: HeaderMap,
    err: Option<HttpError>,
}

impl RequestBuilder {
    #[must_use]
    pub fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    #[must_use]
    pub fn uri(mut self, uri: &str) -> Self {
        match Uri::from_target(uri) {
            Ok(u) => self.uri = Some(u),
            Err(e) => self.err = Some(e),
        }
        self
    }

    #[must_use]
    pub fn version(mut self, version: Version) -> Self {
        self.version = version;
        self
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<HeaderValue>) -> Self {
        self.headers.append(name, value);
        self
    }

    pub fn body(self, body: impl Into<Body>) -> Result<Request, HttpError> {
        if let Some(err) = self.err {
            return Err(err);
        }
        Ok(Request::new(
            self.method,
            self.uri.unwrap_or(Uri {
                raw: "/".to_owned(),
                ..Uri::default()
            }),
            self.version,
            self.headers,
            body.into(),
        ))
    }
}

/// Callback run on the raw connection after a `101 Switching Protocols` response is written.
pub type OnUpgrade = Box<dyn FnOnce(Upgraded) -> BoxFuture<'static, ()> + Send>;

/// Opaque value kept alive until a response has been fully written (e.g. an admission permit).
pub type ResponseGuard = Box<dyn Any + Send>;

/// Buffered HTTP response, optionally carrying a protocol-upgrade callback and guards that
/// live until the response is written (or dropped).
pub struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Body,
    on_upgrade: Option<OnUpgrade>,
    guards: Vec<ResponseGuard>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &self.body)
            .field("upgrade", &self.on_upgrade.is_some())
            .field("guards", &self.guards.len())
            .finish()
    }
}

impl Response {
    #[must_use]
    pub fn builder() -> ResponseBuilder {
        ResponseBuilder {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
        }
    }

    #[must_use]
    pub fn new(body: impl Into<Body>) -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: body.into(),
            on_upgrade: None,
            guards: Vec::new(),
        }
    }

    /// Empty-bodied response with `status`.
    #[must_use]
    pub fn with_status(status: StatusCode) -> Self {
        let mut r = Self::new(Body::empty());
        r.status = status;
        r
    }

    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn set_status(&mut self, status: StatusCode) {
        self.status = status;
    }

    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.headers
    }

    #[must_use]
    pub fn body(&self) -> &Body {
        &self.body
    }

    pub fn set_body(&mut self, body: impl Into<Body>) {
        self.body = body.into();
    }

    #[must_use]
    pub fn into_body(self) -> Body {
        self.body
    }

    /// Attaches a protocol-upgrade callback (used by the WebSocket handshake).
    pub fn set_on_upgrade(&mut self, cb: OnUpgrade) {
        self.on_upgrade = Some(cb);
    }

    pub(crate) fn take_on_upgrade(&mut self) -> Option<OnUpgrade> {
        self.on_upgrade.take()
    }

    /// Keeps `guard` alive for as long as this response (i.e. until it has been written).
    pub fn attach_guard(&mut self, guard: ResponseGuard) {
        self.guards.push(guard);
    }
}

/// Builder for [`Response`].
pub struct ResponseBuilder {
    status: StatusCode,
    headers: HeaderMap,
}

impl ResponseBuilder {
    #[must_use]
    pub fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<HeaderValue>) -> Self {
        self.headers.append(name, value);
        self
    }

    pub fn body(self, body: impl Into<Body>) -> Result<Response, HttpError> {
        Ok(Response {
            status: self.status,
            headers: self.headers,
            body: body.into(),
            on_upgrade: None,
            guards: Vec::new(),
        })
    }
}

/// Reports whether `status` may carry a body (Go `bodyAllowedForStatus`).
#[must_use]
pub fn body_allowed_for_status(status: StatusCode) -> bool {
    !(status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_forms() {
        let u = Uri::from_target("/a/b?x=1").unwrap();
        assert_eq!(u.path(), "/a/b");
        assert_eq!(u.query(), Some("x=1"));
        assert_eq!(u.authority(), None);
        assert_eq!(Uri::from_target("/%2e%2F").unwrap().path(), "/./");
        assert!(Uri::from_target("/%2").is_err());

        let abs = Uri::from_target("http://evil.example:8545/rpc?q").unwrap();
        assert_eq!(abs.authority(), Some("evil.example:8545"));
        assert_eq!(abs.path(), "/rpc");
        assert_eq!(abs.query(), Some("q"));

        let bare = Uri::from_target("http://host").unwrap();
        assert_eq!(bare.path(), "/");
        assert!(Uri::from_target("/a b").is_err());
    }

    /// An origin-form target whose query (or path) contains `://` is not absolute-form: its
    /// authority stays `None` (the `Host` header names the virtual host) and its path is the
    /// literal origin-form path.
    #[test]
    fn scheme_separator_outside_a_scheme_prefix_is_not_absolute_form() {
        for (target, path, query) in [
            ("/?x=://127.0.0.1/", "/", Some("x=://127.0.0.1/")),
            ("/?u=http://a/b", "/", Some("u=http://a/b")),
            ("/a/http://evil/b", "/a/http://evil/b", None),
        ] {
            let u = Uri::from_target(target).unwrap();
            assert_eq!(u.authority(), None, "{target}");
            assert_eq!(u.path(), path, "{target}");
            assert_eq!(u.query(), query, "{target}");
        }
        // Neither a path nor a URL.
        for target in [
            "x?y://evil/",
            "x#y://evil/",
            "1http://evil/",
            "://evil/",
            "ht_tp://evil/",
        ] {
            assert!(Uri::from_target(target).is_err(), "{target}");
        }
        for (target, authority, path) in [
            ("HTTP://Evil.Example/", "Evil.Example", "/"),
            ("svn+ssh.v-2://h:1?q://x", "h:1", "/"),
            ("http://localhost?u=http://evil/", "localhost", "/"),
        ] {
            let u = Uri::from_target(target).unwrap();
            assert_eq!(u.authority(), Some(authority), "{target}");
            assert_eq!(u.path(), path, "{target}");
        }
    }

    /// Carry-over: absolute-form userinfo is stripped (Go `Request.Host` is the part after the
    /// last `@`), invalid userinfo bytes and a `#` inside the authority are rejected (Go
    /// `url.ParseRequestURI` errors -> `400`).
    #[test]
    fn absolute_form_userinfo_and_fragment_bytes() {
        for (target, host) in [
            ("http://localhost:8545@evil.example/", "evil.example"),
            ("http://user:pa%20ss@h:1/x", "h:1"),
            ("http://a@b@c.example/", "c.example"),
            ("http://localhost:8545@evil.example?q=1", "evil.example"),
        ] {
            let u = Uri::from_target(target).unwrap();
            assert_eq!(u.authority(), Some(host), "{target}");
        }
        for target in [
            "http://localhost#@evil.example/",
            "http://localhost:8545#/",
            "http://local<host@evil.example/",
            "http://a\"b@evil.example/",
        ] {
            assert!(Uri::from_target(target).is_err(), "{target}");
        }
        // Origin-form targets keep `#` and `@` as ordinary path/query bytes.
        let u = Uri::from_target("/a@b?x=#y").unwrap();
        assert_eq!(u.authority(), None);
        assert_eq!(u.path(), "/a@b");
    }

    #[test]
    fn header_map_case_insensitive_multi_values() {
        let mut h = HeaderMap::new();
        h.append("Vary", "Origin");
        h.append("vary", "Access-Control-Request-Method");
        assert_eq!(h.get_all(header::VARY).iter().count(), 2);
        assert!(h.has_token("VARY", "origin"));
        h.insert(header::VARY, "x");
        assert_eq!(h.get_all("vary").iter().count(), 1);
        assert_eq!(h.get_str("Vary"), Some("x"));
        assert!(HeaderValue::try_from_str("a\r\nb").is_err());
        assert_eq!(canonical_header_name("content-type"), "Content-Type");
        assert_eq!(
            canonical_header_name("access-control-allow-origin"),
            "Access-Control-Allow-Origin"
        );
    }

    #[test]
    fn status_display_matches_go_response_status() {
        assert_eq!(StatusCode::OK.to_string(), "200 OK");
        assert_eq!(
            StatusCode::SERVICE_UNAVAILABLE.to_string(),
            "503 Service Unavailable"
        );
        assert_eq!(
            StatusCode::PAYLOAD_TOO_LARGE.to_string(),
            "413 Request Entity Too Large"
        );
    }
}
