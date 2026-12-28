//! The JSON-RPC client of `plasma-setvars` (`rpcClient`), over HTTP and WebSockets.
//!
//! It takes and refuses what Go's `net/http` does, and says so in the same words. Each request has
//! a connection of its own, redirects are not followed, and there is no TLS.

use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use zenon_common::crypto::fill_random_bytes;
use zenon_common::encoding::base64::encode_base64;
use zenon_common::go_fmt::{go_error_reason, go_quote, go_quote_bytes, go_trim_space};
use zenon_common::go_net::{go_join_host_port, go_split_host_port};
use zenon_common::go_unmarshal::{Decoded, Unmarshal};
use zenon_common::go_url::GoUrl;
use zenon_node::rpc::server::raw::whole_value;
use zenon_node::rpc::transport::http::canonical_header_name;
use zenon_node::rpc::transport::ws::{accept_key, encode_frame};

/// The text of `context.DeadlineExceeded`.
pub const DEADLINE_EXCEEDED: &str = "context deadline exceeded";
/// The most that is read of an answer.
const MAX_ANSWER: usize = 4 << 20;
/// The most that is read before the answer itself.
const MAX_HEAD: usize = 10 << 20;
/// Go's `bufio.Reader`: the longest line between chunks, and the longest trailer.
const MAX_CHUNK_LINE: usize = 4096;
const WS_DIAL_TIMEOUT: Duration = Duration::from_secs(10);
const UNEXPECTED_EOF: &str = "unexpected EOF";
/// Instead of what can have a piece of a password.
const HIDDEN: &str = "<redacted>";

const TEXT_FRAME: u8 = 0x1;
const CLOSE_FRAME: u8 = 0x8;
const PING_FRAME: u8 = 0x9;
const PONG_FRAME: u8 = 0xA;

/// A type that answers are decoded into.
pub trait Answer: Default {
    /// Its name in go-zenon-v1, which is in the errors: `main.name`.
    const TYPE: &'static str;
    const FIELDS: &'static [&'static str];
    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded;
}

/// `frontierMomentumResp`: what counts of the frontier momentum.
#[derive(Clone, Debug, Default)]
pub struct Momentum {
    pub version: u64,
    pub chain_identifier: u64,
    pub hash: String,
    pub height: u64,
    pub next_fusion_price: u64,
    pub next_work_price: u64,
}

impl Answer for Momentum {
    const TYPE: &'static str = "main.frontierMomentumResp";
    const FIELDS: &'static [&'static str] = &[
        "version",
        "chainIdentifier",
        "hash",
        "height",
        "nextFusionPrice",
        "nextWorkPrice",
    ];

    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded {
        let number = match field {
            "hash" => return d.string(raw, &mut self.hash),
            "version" => &mut self.version,
            "chainIdentifier" => &mut self.chain_identifier,
            "height" => &mut self.height,
            "nextFusionPrice" => &mut self.next_fusion_price,
            _ => &mut self.next_work_price,
        };
        d.integer(raw, number, "uint64")
    }
}

/// Everything of an answer besides its version, as it came.
#[derive(Default)]
struct Envelope {
    id: Vec<u8>,
    result: Vec<u8>,
    error: Option<(i64, String)>,
}

impl Envelope {
    fn parse(body: &[u8]) -> Result<Self, String> {
        const TYPE: &str = "struct { ID json.RawMessage \"json:\\\"id\\\"\"; Result json.RawMessage \"json:\\\"result\\\"\"; Error *main.rpcError \"json:\\\"error\\\"\" }";
        let value = &body[whole_value(body)?];
        let mut envelope = Self::default();
        let fields = &["id", "result", "error"];
        let decoded = Unmarshal::run(value, &mut envelope, |d, raw, e| {
            d.fields(raw, "", TYPE, fields, |d, field, raw| {
                match field {
                    "id" => e.id = raw.to_vec(),
                    "result" => e.result = raw.to_vec(),
                    _ => return d.pointer(raw, &mut e.error, decode_error),
                }
                Ok(())
            })
        });
        decoded.map_err(|err| err.to_string())?;
        Ok(envelope)
    }
}

fn decode_error(d: &mut Unmarshal, raw: &[u8], error: &mut (i64, String)) -> Decoded {
    let fields = &["code", "message"];
    d.fields(
        raw,
        "rpcError",
        "main.rpcError",
        fields,
        |d, field, raw| match field {
            "code" => d.integer(raw, &mut error.0, "int64"),
            _ => d.string(raw, &mut error.1),
        },
    )
}

/// Whether a text has an `@`, which ends a password in a URL. Who escapes too much writes `%40`.
pub fn has_an_at(text: &str) -> bool {
    text.contains('@') || text.contains("%40")
}

/// Whether nothing of a URL may be shown. The `@` after a name and a password goes away with them.
/// If there is one all the same, they do not end where they should, and pieces of the password can
/// be the scheme, the host, the port or anything after it: `ws://name:12/word@host`. go-zenon-v1
/// shows them.
#[derive(Clone, Copy)]
struct Hides(bool);

impl Hides {
    fn all_of(url: &GoUrl) -> Self {
        Self(has_an_at(&url.without_credentials()))
    }

    /// A part of the URL, or an address that comes from it, for an error.
    fn show(self, part: impl Into<String>) -> String {
        match self.0 {
            true => HIDDEN.to_owned(),
            false => part.into(),
        }
    }
}

pub struct Client {
    url: GoUrl,
    hides: Hides,
    /// The URL as it was given, with the blanks around it, which Go parses for each HTTP request.
    untrimmed: Result<GoUrl, String>,
    /// For one HTTP request.
    timeout: Duration,
    requests: u64,
}

impl Client {
    /// `newRPCClient`. No error has the password that a URL can hold.
    pub fn new(raw: &str, timeout: Duration) -> Result<Self, String> {
        let trimmed = String::from_utf8_lossy(go_trim_space(raw.as_bytes()));
        let url = GoUrl::parse(&trimmed).map_err(|reason| {
            let (url, reason) = (go_quote(HIDDEN), without_quotes(&reason));
            format!("parse --rpc URL: parse {url}: {reason}")
        })?;
        let hides = Hides::all_of(&url);
        if !matches!(url.scheme.as_str(), "http" | "https" | "ws" | "wss") {
            let scheme = go_quote(&hides.show(&url.scheme));
            return Err(format!(
                "unsupported --rpc scheme {scheme} (want http, https, ws, or wss)"
            ));
        }
        let shown = hides.show(url.without_credentials());
        if url.host.is_empty() {
            let shown = go_quote(&shown);
            return Err(format!("missing host in --rpc URL {shown}"));
        }
        if matches!(url.scheme.as_str(), "https" | "wss") {
            return Err(format!("--rpc {shown} needs TLS, which this program does not have: use an http:// or ws:// endpoint, that of a node on this machine or of a tunnel to one"));
        }
        Ok(Self {
            url,
            hides,
            untrimmed: GoUrl::parse(raw),
            timeout,
            requests: 0,
        })
    }

    /// The URL without a name and a password (`displayURL`).
    #[must_use]
    pub fn shown_url(&self) -> String {
        self.hides.show(self.url.without_credentials())
    }

    /// Calls a method. `None` is an answer that is `null` or not there.
    pub fn call<T: Answer>(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Option<T>, String> {
        let raw = self.call_raw(method, params, deadline)?;
        if raw.is_empty() || raw == b"null" {
            return Ok(None);
        }
        let mut answer = T::default();
        let name = T::TYPE.trim_start_matches("main.");
        let decoded = Unmarshal::run(&raw, &mut answer, |d, raw, answer| {
            d.fields(raw, name, T::TYPE, T::FIELDS, |d, field, raw| {
                answer.decode(d, field, raw)
            })
        });
        decoded.map_err(|err| format!("{method}: unmarshal result: {err}"))?;
        Ok(Some(answer))
    }

    /// Calls a method that has to answer something.
    pub fn get<T: Answer>(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<T, String> {
        let answer = self.call(method, params, deadline)?;
        answer.ok_or_else(|| format!("{method}: empty or null JSON-RPC result"))
    }

    /// Calls a method and gives its result as it came.
    pub fn call_raw(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Vec<u8>, String> {
        self.requests += 1;
        let id = self.requests;
        let request =
            format!(r#"{{"id":{id},"jsonrpc":"2.0","method":"{method}","params":{params}}}"#);
        let body = match self.url.scheme.as_str() {
            "http" => self.call_http(request.as_bytes(), deadline)?,
            _ => self.call_ws(request.as_bytes(), deadline)?,
        };
        let envelope = Envelope::parse(&body).map_err(|err| {
            let raw = go_quote_bytes(&shortened(&body));
            format!("{method}: decode JSON-RPC response: {err} (raw={raw})")
        })?;
        if envelope.id.is_empty() || envelope.id == b"null" {
            return Err(format!(
                "{method}: missing JSON-RPC response id (want {id})"
            ));
        }
        if envelope.id != id.to_string().as_bytes() {
            let got = String::from_utf8_lossy(&envelope.id);
            return Err(format!(
                "{method}: JSON-RPC response id mismatch: got {got}, want {id}"
            ));
        }
        if let Some((code, message)) = envelope.error {
            return Err(format!("{method}: RPC error {code}: {message}"));
        }
        Ok(envelope.result)
    }

    /// The line with the name and the password, if the URL has any.
    fn authorization(url: &GoUrl) -> String {
        let credentials = url.credentials.as_deref().map(encode_base64);
        credentials.map_or(String::new(), |c| format!("Authorization: Basic {c}\r\n"))
    }

    fn call_http(&self, body: &[u8], deadline: Instant) -> Result<Vec<u8>, String> {
        let shown = go_quote(&self.shown_url());
        let url = self.untrimmed.as_ref();
        let url = url.map_err(|reason| format!("parse {shown}: {reason}"))?;
        let own_deadline = Instant::now() + self.timeout;
        // Which of the two it was is in the text.
        let expired = |note: &str| match own_deadline < deadline {
            true => format!("{DEADLINE_EXCEEDED} ({note})"),
            false => DEADLINE_EXCEEDED.to_owned(),
        };
        let deadline = deadline.min(own_deadline);
        let no_head = |context: &str, fault: Fault| {
            let err = match fault {
                Fault::Timeout(_) => expired("Client.Timeout exceeded while awaiting headers"),
                fault => format!("{context}{fault}"),
            };
            format!("Post {shown}: {err}")
        };

        let (host, port) = url.host_and_port();
        let address = go_join_host_port(host, if port.is_empty() { "80" } else { port });
        let conn = Conn::dial(&address, deadline, self.hides);
        let mut conn = conn.map_err(|fault| no_head("", fault))?;
        let mut head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n",
            url.request_uri(),
            url.host_header(),
            body.len()
        );
        head += &Self::authorization(url);
        head += "Content-Type: application/json\r\n\r\n";
        // Whoever closes the connection early may have answered all the same.
        let sent = conn.write(&[head.as_bytes(), body].concat());
        if let Err(late @ Fault::Timeout(_)) = sent {
            return Err(no_head("", late));
        }

        conn.fill().map_err(|fault| no_head("", fault))?;
        let broken = "net/http: HTTP/1.x transport connection broken: ";
        let response = loop {
            let response = conn.read_response().map_err(|fault| match conn.is_late {
                true => no_head("", Fault::Timeout(String::new())),
                false => no_head(broken, fault),
            })?;
            // The others say that the answer is on its way.
            if !matches!(response.code, 100 | 102..=199) {
                break response;
            }
            conn.head_room = MAX_HEAD;
        };
        let body = conn
            .read_body(response.length)
            .map_err(|fault| match fault {
                Fault::Timeout(_) => {
                    expired("Client.Timeout or context cancellation while reading body")
                }
                fault => fault.to_string(),
            })?;
        if !(200..300).contains(&response.code) {
            let body = shortened(&body);
            return Err(format!(
                "HTTP {} from {}: {}",
                response.code,
                self.shown_url(),
                String::from_utf8_lossy(&body)
            ));
        }
        Ok(body)
    }

    fn call_ws(&self, body: &[u8], deadline: Instant) -> Result<Vec<u8>, String> {
        let host = &self.url.host;
        let address = match go_split_host_port(host) {
            Ok(_) => host.clone(),
            Err(_) => format!("{host}:80"),
        };
        let dial_deadline = deadline.min(Instant::now() + WS_DIAL_TIMEOUT);
        let mut conn = Conn::dial(&address, dial_deadline, self.hides)
            .map_err(|fault| format!("ws dial {}: {fault}", self.hides.show(&address)))?;
        conn.deadline = deadline;
        self.talk_ws(&mut conn, body)
            .map_err(|fault| fault.to_string())
    }

    fn talk_ws(&self, conn: &mut Conn, body: &[u8]) -> Result<Vec<u8>, Fault> {
        let key = encode_base64(&random::<16>()?);
        conn.write(
            format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\n{}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n",
                self.url.request_uri(),
                self.url.host,
                Self::authorization(&self.url)
            )
            .as_bytes(),
        )?;
        let response = conn
            .read_response()
            .map_err(|fault| Fault::Other(format!("ws handshake read response: {fault}")))?;
        response.check_upgrade(&key).map_err(Fault::Other)?;

        conn.write_frame(TEXT_FRAME, body)?;
        let message = conn.read_message()?;
        let _ = conn.write_frame(CLOSE_FRAME, &[]);
        Ok(message)
    }
}

/// Why a URL is wrong, without what is quoted of it: go-zenon-v1 hides the URL, but shows a piece of
/// the password of `http://name:pass/word@host`, which it takes for the port.
fn without_quotes(reason: &str) -> String {
    match (reason.find('"'), reason.rfind('"')) {
        (Some(start), Some(end)) if start < end => {
            [&reason[..start], &go_quote(HIDDEN), &reason[end + 1..]].concat()
        }
        _ => reason.to_owned(),
    }
}

/// `truncateStr` for what is shown of an answer.
fn shortened(body: &[u8]) -> Vec<u8> {
    match body.get(..200) {
        Some(start) if body.len() > 200 => [start, b"..."].concat(),
        _ => body.to_vec(),
    }
}

fn random<const N: usize>() -> Result<[u8; N], Fault> {
    let mut bytes = [0; N];
    fill_random_bytes(&mut bytes).map_err(|err| Fault::Other(err.to_string()))?;
    Ok(bytes)
}

/// Why a connection gives nothing more.
enum Fault {
    /// The server has closed it, with nothing left to read.
    End,
    /// The deadline is over. The text is for a WebSocket.
    Timeout(String),
    Other(String),
}

impl Fault {
    fn other(text: &str) -> Self {
        Self::Other(text.to_owned())
    }

    /// For what cannot be over yet.
    fn within(self) -> Self {
        match self {
            Self::End => Self::other(UNEXPECTED_EOF),
            fault => fault,
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::End => "EOF",
            Self::Timeout(text) | Self::Other(text) => text,
        })
    }
}

/// How long the body of an answer is.
enum Length {
    Known(u64),
    Chunked,
    /// All that comes.
    ToTheEnd,
}

struct Response {
    code: i32,
    /// With the code.
    status: Vec<u8>,
    headers: Headers,
    length: Length,
}

/// The names are in lower case.
#[derive(Default)]
struct Headers(Vec<(String, Vec<u8>)>);

impl Headers {
    fn get<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
        let named = self.0.iter().filter(move |(n, _)| n == name);
        named.map(|(_, value)| value.as_slice())
    }

    /// `headerContainsToken`.
    fn contains(&self, name: &str, token: &str) -> bool {
        self.get(name)
            .flat_map(|value| value.split(|&b| b == b','))
            .any(|part| go_trim_space(part).eq_ignore_ascii_case(token.as_bytes()))
    }

    /// `readTransfer`.
    fn length(&self, code: i32, is_old: bool) -> Result<Length, String> {
        let encodings: Vec<_> = self.get("transfer-encoding").collect();
        let chunked = match encodings[..] {
            // Only HTTP/1.1 has it.
            _ if is_old => false,
            [] => false,
            [one] if one.eq_ignore_ascii_case(b"chunked") => true,
            [one] => {
                let one = go_quote_bytes(one);
                return Err(format!("unsupported transfer encoding: {one}"));
            }
            _ => {
                let all = quoted_list(&encodings);
                return Err(format!("too many transfer encodings: {all}"));
            }
        };
        let lengths: Vec<_> = self.get("content-length").collect();
        let trimmed: Vec<_> = lengths.iter().map(|length| length.trim_ascii()).collect();
        if trimmed.windows(2).any(|two| two[0] != two[1]) {
            let all = quoted_list(&lengths);
            return Err(format!(
                "http: message cannot contain multiple Content-Length headers; got {all}"
            ));
        }
        let known = match trimmed.first().copied() {
            None => None,
            Some(b"") => return Err("invalid empty Content-Length \"\"".into()),
            Some(length) => {
                let number = str::from_utf8(length).ok();
                let digits = number.filter(|n| n.bytes().all(|b| b.is_ascii_digit()));
                let number = digits.and_then(|n| n.parse::<i64>().ok());
                let bad = || format!("bad Content-Length {}", go_quote_bytes(length));
                Some(number.ok_or_else(bad)?.unsigned_abs())
            }
        };
        Ok(match known {
            _ if matches!(code, 100..=199 | 204 | 304) => Length::Known(0),
            _ if chunked => Length::Chunked,
            Some(length) => Length::Known(length),
            None => Length::ToTheEnd,
        })
    }
}

/// Go `%q` of a `[]string`.
fn quoted_list(list: &[&[u8]]) -> String {
    let list: Vec<_> = list.iter().map(|text| go_quote_bytes(text)).collect();
    format!("[{}]", list.join(" "))
}

impl Response {
    /// The rest of `validateWSHandshakeResponse`.
    fn check_upgrade(&self, key: &str) -> Result<(), String> {
        if self.code != 101 {
            return Err(format!(
                "ws handshake failed: HTTP {} {} (want 101 Switching Protocols)",
                self.code,
                String::from_utf8_lossy(&self.status)
            ));
        }
        for (name, token, text) in [
            ("upgrade", "websocket", "Upgrade: websocket"),
            ("connection", "upgrade", "Connection: upgrade"),
        ] {
            if !self.headers.contains(name, token) {
                return Err(format!("ws handshake missing {text} header"));
            }
        }
        let got = self.headers.get("sec-websocket-accept").next();
        let got = go_trim_space(got.unwrap_or_default());
        let want = accept_key(key.as_bytes());
        if got != want.as_bytes() {
            let got = go_quote_bytes(got);
            return Err(format!(
                "ws handshake Sec-WebSocket-Accept mismatch: got {got}, want \"{want}\""
            ));
        }
        Ok(())
    }
}

/// A connection with a deadline for all that is done with it.
struct Conn {
    stream: TcpStream,
    /// Both addresses, as errors have them.
    ends: String,
    deadline: Instant,
    /// Something was to be done after the deadline.
    is_late: bool,
    /// What has come. Everything before `read` has been used.
    buffer: Vec<u8>,
    read: usize,
    /// How much of [`MAX_HEAD`] is left.
    head_room: usize,
}

impl Conn {
    /// `net.Dialer.DialContext`: the first address that answers, or what is wrong with the first.
    fn dial(address: &str, deadline: Instant, hides: Hides) -> Result<Self, Fault> {
        let timeout = |address: &str| Fault::Timeout(format!("dial tcp{address}: i/o timeout"));
        let (host, port) = go_split_host_port(address).map_err(|err| {
            let reason = err.rsplit(": ").next().unwrap_or_default();
            let address = hides.show(address);
            Fault::Other(format!("dial tcp: address {address}: {reason}"))
        })?;
        let number = match port {
            "" => Ok(0),
            port => port.parse::<u16>(),
        };
        let port = number.map_err(|_| {
            let port = hides.show(port);
            Fault::Other(format!("dial tcp: address {port}: invalid port"))
        })?;
        let addresses = look_up(host, port, deadline);
        let host = hides.show(host);
        let mut addresses = addresses
            .ok_or_else(|| timeout(&format!(": lookup {host}")))?
            .map_err(|err| {
                let text = err.to_string();
                let reason = text.rsplit(": ").next().unwrap_or_default();
                Fault::Other(format!("dial tcp: lookup {host}: {reason}"))
            })?
            .into_iter();

        let mut first = None;
        while let Some(address) = addresses.next() {
            // An address that does not answer leaves some time for the others.
            let left = deadline.saturating_duration_since(Instant::now());
            let share = left / (1 + addresses.len() as u32);
            let connected = match share.is_zero() {
                true => Err(ErrorKind::TimedOut.into()),
                false => TcpStream::connect_timeout(&address, share),
            };
            let address = hides.show(address.to_string());
            let fault = match connected {
                Ok(stream) => {
                    let own = stream.local_addr();
                    let own = own.map_or(String::new(), |own| own.to_string());
                    return Ok(Self {
                        stream,
                        ends: hides.show(format!("{own}->{address}")),
                        deadline,
                        is_late: false,
                        buffer: Vec::new(),
                        read: 0,
                        head_room: MAX_HEAD,
                    });
                }
                // That of the system has a number and is a failure like others.
                Err(err) if err.kind() == ErrorKind::TimedOut && err.raw_os_error().is_none() => {
                    timeout(&format!(" {address}"))
                }
                Err(err) => {
                    let reason = go_error_reason(&err);
                    Fault::Other(format!("dial tcp {address}: connect: {reason}"))
                }
            };
            first.get_or_insert(fault);
        }
        Err(first.unwrap_or_else(|| Fault::Other(format!("dial tcp: lookup {host}: no such host"))))
    }

    /// How much time is left for an action, which must not begin after the deadline.
    fn time_for(&mut self, action: &str) -> Result<Duration, Fault> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.is_late = true;
            let text = format!("{action} tcp {}: i/o timeout", self.ends);
            return Err(Fault::Timeout(text));
        }
        Ok(left)
    }

    /// Waits for more. At the deadline it has been waiting for long enough.
    fn fill(&mut self) -> Result<(), Fault> {
        self.buffer.drain(..self.read);
        self.read = 0;
        let mut chunk = [0; 16 * 1024];
        loop {
            let left = self.time_for("read")?;
            let read = self.stream.set_read_timeout(Some(left));
            match read.and_then(|()| self.stream.read(&mut chunk)) {
                Ok(0) => return Err(Fault::End),
                Ok(n) => {
                    self.buffer.extend_from_slice(&chunk[..n]);
                    return Ok(());
                }
                Err(err) if is_no_failure(&err) => {}
                Err(err) => {
                    let (ends, reason) = (&self.ends, go_error_reason(&err));
                    return Err(Fault::Other(format!("read tcp {ends}: read: {reason}")));
                }
            }
        }
    }

    /// Sends everything, or nothing more once the deadline is over: a block that is on its way after
    /// the program has said that it was too late would be a surprise.
    fn write(&mut self, mut bytes: &[u8]) -> Result<(), Fault> {
        while !bytes.is_empty() {
            let left = self.time_for("write")?;
            // The system may take that long for each piece of it that it finds room for.
            let part = &bytes[..bytes.len().min(16 * 1024)];
            let limit = self.stream.set_write_timeout(Some(left));
            match limit.and_then(|()| self.stream.write(part)) {
                Ok(n) => bytes = &bytes[n..],
                Err(err) if is_no_failure(&err) => {}
                Err(err) => {
                    let (ends, reason) = (&self.ends, go_error_reason(&err));
                    return Err(Fault::Other(format!("write tcp {ends}: write: {reason}")));
                }
            }
        }
        Ok(())
    }

    fn unread(&self) -> &[u8] {
        &self.buffer[self.read..]
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let taken = self.unread()[..n].to_vec();
        self.read += n;
        taken
    }

    /// `io.ReadFull`.
    fn read_full(&mut self, n: usize) -> Result<Vec<u8>, Fault> {
        while self.unread().len() < n {
            let some = !self.unread().is_empty();
            self.fill()
                .map_err(|fault| if some { fault.within() } else { fault })?;
        }
        Ok(self.take(n))
    }

    /// The next line with its end, or the first `limit` bytes of it.
    fn read_line(&mut self, limit: usize) -> Result<Vec<u8>, Fault> {
        let mut seen = 0;
        loop {
            let unread = self.unread();
            let end = unread[seen..].iter().position(|&b| b == b'\n');
            if let Some(end) = end {
                return Ok(self.take((seen + end + 1).min(limit)));
            }
            seen = unread.len();
            if seen >= limit {
                return Ok(self.take(limit));
            }
            self.fill()?;
        }
    }

    /// A line of the head without its end (`textproto.Reader.ReadLine`).
    fn read_head_line(&mut self) -> Result<Vec<u8>, Fault> {
        let mut line = match self.read_line(self.head_room + 1) {
            // The start of a line counts as one if nothing comes after it, whatever the reason.
            Err(_) if !self.unread().is_empty() => self.take(self.unread().len()),
            line => line?,
        };
        self.head_room = self.head_room.checked_sub(line.len()).ok_or_else(|| {
            Fault::Other(format!(
                "net/http: server response headers exceeded {MAX_HEAD} bytes; aborted"
            ))
        })?;
        if line.pop_if(|b| *b == b'\n').is_some() {
            line.pop_if(|b| *b == b'\r');
        }
        Ok(line)
    }

    /// `http.ReadResponse`.
    fn read_response(&mut self) -> Result<Response, Fault> {
        let bad = |what: &str, text: &[u8]| {
            Fault::Other(format!("malformed HTTP {what} {}", go_quote_bytes(text)))
        };
        let line = self.read_head_line().map_err(Fault::within)?;
        let space = |text: &[u8]| text.iter().position(|&b| b == b' ');
        let end = space(&line).ok_or_else(|| bad("response", &line))?;
        let (version, status) = line.split_at(end);
        let blanks = status.iter().take_while(|&&b| b == b' ').count();
        let status = &status[blanks..];
        let code = &status[..space(status).unwrap_or(status.len())];
        let number = str::from_utf8(code).ok().filter(|code| code.len() == 3);
        let number = number.and_then(|code| code.parse::<i32>().ok());
        let number = number.filter(|&code| code >= 0);
        let number = number.ok_or_else(|| bad("status code", code))?;
        let is_old = match version {
            [b'H', b'T', b'T', b'P', b'/', major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9'] => {
                // Go takes 0.0 for no version at all.
                (*major == b'0' && *minor > b'0') || (*major, *minor) == (b'1', b'0')
            }
            version => return Err(bad("version", version)),
        };
        let headers = self.read_headers().map_err(Fault::within)?;
        let length = headers.length(number, is_old).map_err(Fault::Other)?;
        Ok(Response {
            code: number,
            status: status.to_vec(),
            headers,
            length,
        })
    }

    /// `textproto.Reader.ReadMIMEHeader`.
    fn read_headers(&mut self) -> Result<Headers, Fault> {
        let starts_blank = |line: &[u8]| matches!(line.first(), Some(b' ' | b'\t'));
        let malformed = |what: &str, line: &[u8]| {
            let line = go_quote_bytes(line);
            Err(Fault::Other(format!("malformed MIME header{what}: {line}")))
        };
        let mut headers = Headers::default();
        let mut next = self.read_head_line();
        if let Some(line) = next.as_ref().ok().filter(|line| starts_blank(line)) {
            if line.len() > 80 {
                return Err(Fault::other("message too large"));
            }
            return malformed(" initial line", line);
        }
        loop {
            let line = next?;
            if line.is_empty() {
                return Ok(headers);
            }
            if !line.contains(&b':') {
                return malformed(": missing colon", &line);
            }
            let mut line = trim_blanks(&line).to_vec();
            // It goes on in the lines that start with a blank.
            next = loop {
                match self.read_head_line() {
                    Ok(more) if starts_blank(&more) => {
                        line.push(b' ');
                        line.extend_from_slice(trim_blanks(&more));
                    }
                    next => break next,
                }
            };
            let colon = line.iter().position(|&b| b == b':');
            let (name, value) = line.split_at(colon.unwrap_or(line.len()));
            let in_name = |b: &u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~ ".contains(b);
            let in_value = |b: &u8| *b == b'\t' || *b >= b' ' && *b != 0x7f;
            if name.is_empty() || !name.iter().all(in_name) {
                return malformed(" line", &line);
            }
            let name = String::from_utf8_lossy(name);
            if !value.iter().all(in_value) {
                let name = match name.contains(' ') {
                    true => name.into_owned(),
                    false => canonical_header_name(&name),
                };
                return malformed(" line", &[name.as_bytes(), value].concat());
            }
            let name = name.to_ascii_lowercase();
            let value = value.get(1..).unwrap_or_default();
            headers.0.push((name, trim_blanks(value).to_vec()));
        }
    }

    /// The body, up to [`MAX_ANSWER`].
    fn read_body(&mut self, length: Length) -> Result<Vec<u8>, Fault> {
        match length {
            Length::Known(length) => {
                let length = usize::try_from(length).unwrap_or(MAX_ANSWER);
                self.read_full(length.min(MAX_ANSWER))
                    .map_err(Fault::within)
            }
            Length::Chunked => self.read_chunks().map_err(Fault::within),
            Length::ToTheEnd => {
                while self.unread().len() < MAX_ANSWER {
                    match self.fill() {
                        Err(Fault::End) => break,
                        filled => filled?,
                    }
                }
                Ok(self.take(self.unread().len().min(MAX_ANSWER)))
            }
        }
    }

    /// `internal.NewChunkedReader`, with the trailer.
    fn read_chunks(&mut self) -> Result<Vec<u8>, Fault> {
        let mut body = Vec::new();
        // Chunks may be small, but there may not be much else beside them.
        let mut beside = 0;
        while body.len() < MAX_ANSWER {
            let line = self.read_line(MAX_CHUNK_LINE)?;
            let line = line.strip_suffix(b"\n");
            let line = line.ok_or_else(|| Fault::other("header line too long"))?;
            let line = match line.iter().position(|&b| b == b'\r') {
                None => return Err(Fault::other("chunked line ends with bare LF")),
                Some(end) if end + 1 != line.len() => {
                    return Err(Fault::other("invalid CR in chunked line"))
                }
                Some(end) => &line[..end],
            };
            beside += line.len() + 2;
            let end = line.iter().rposition(|b| !matches!(b, b' ' | b'\t'));
            let line = &line[..end.map_or(0, |end| end + 1)];
            let digits = line.split(|&b| b == b';').next();
            let length = parse_chunk_length(digits.unwrap_or_default()).map_err(Fault::other)?;
            let allowed = usize::try_from(length.saturating_mul(2)).unwrap_or(usize::MAX);
            beside = beside.saturating_sub(allowed.saturating_add(16));
            if beside > 16 * 1024 {
                return Err(Fault::other("chunked encoding contains too much non-data"));
            }
            if length == 0 {
                self.read_trailer()?;
                break;
            }
            let room = MAX_ANSWER - body.len();
            let length = usize::try_from(length).unwrap_or(usize::MAX);
            body.extend(self.read_full(length.min(room))?);
            // Nobody waits for what comes after the last byte that counts.
            if length < room && self.read_full(2)? != b"\r\n" {
                return Err(Fault::other("malformed chunked encoding"));
            }
        }
        Ok(body)
    }

    /// Nothing that comes after the body counts, but it has to be complete.
    fn read_trailer(&mut self) -> Result<(), Fault> {
        const CUT_OFF: &str = "http: unexpected EOF reading trailer";
        loop {
            let unread = self.unread();
            if unread.starts_with(b"\r\n") {
                return Ok(());
            }
            let start = &unread[..unread.len().min(MAX_CHUNK_LINE)];
            if start.windows(4).any(|four| four == b"\r\n\r\n") {
                break;
            }
            let long = Fault::other("http: suspiciously long trailer after chunked body");
            match unread.len() {
                MAX_CHUNK_LINE.. => return Err(long),
                len => match self.fill() {
                    Err(Fault::End) if len < 2 => return Err(Fault::other(CUT_OFF)),
                    Err(Fault::End) => return Err(long),
                    filled => filled?,
                },
            }
        }
        // Not what the headers have left.
        self.head_room = MAX_HEAD;
        self.read_headers().map(|_| ())
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), Fault> {
        let mask = Some(random()?);
        self.write(&encode_frame(opcode, payload, mask))
    }

    /// `wsReadServerMessage`.
    fn read_message(&mut self) -> Result<Vec<u8>, Fault> {
        let mut message = Vec::new();
        loop {
            let start = self.read_full(2)?;
            let length = match start[1] & 0x7f {
                126 => self.read_full(2)?,
                127 => self.read_full(8)?,
                length => vec![length],
            };
            let length = length.iter().fold(0, |n, &b| n << 8 | u64::from(b));
            let opcode = start[0] & 0xf;
            let is_control = opcode >= CLOSE_FRAME;
            if is_control && length > 125 {
                let text = format!("ws control frame too large ({length} bytes)");
                return Err(Fault::Other(text));
            }
            if !is_control && length > (MAX_ANSWER - message.len()) as u64 {
                let text = format!("ws message too large (>{MAX_ANSWER} bytes)");
                return Err(Fault::Other(text));
            }
            let mask = match start[1] & 0x80 {
                0 => vec![0; 4],
                _ => self.read_full(4)?,
            };
            let mut payload = self.read_full(length as usize)?;
            for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
                *byte ^= mask;
            }
            match opcode {
                CLOSE_FRAME => return Err(Fault::End),
                PING_FRAME => {
                    let _ = self.write_frame(PONG_FRAME, &payload);
                }
                _ if is_control => {}
                _ => {
                    message.extend(payload);
                    if start[0] & 0x80 != 0 {
                        return Ok(message);
                    }
                }
            }
        }
    }
}

/// Whether the call was only interrupted or has waited for its time.
fn is_no_failure(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut
    )
}

/// `textproto`'s `trim`.
fn trim_blanks(mut line: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] | [rest @ .., b' ' | b'\t'] = line {
        line = rest;
    }
    line
}

/// `parseHexUint`.
fn parse_chunk_length(digits: &[u8]) -> Result<u64, &'static str> {
    if digits.is_empty() {
        return Err("empty hex number for chunk length");
    }
    digits.iter().enumerate().try_fold(0, |length, (i, &b)| {
        let digit = char::from(b).to_digit(16);
        let digit = digit.ok_or("invalid byte in chunk length")?;
        match i {
            16 => Err("http chunk length too large"),
            _ => Ok(length << 4 | u64::from(digit)),
        }
    })
}

/// The addresses of a host, or `None` if the system does not say in time, which nothing can stop.
fn look_up(host: &str, port: u16, deadline: Instant) -> Option<io::Result<Vec<SocketAddr>>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(Ok(vec![(ip, port).into()]));
    }
    // Then nobody is asked.
    if deadline <= Instant::now() {
        return None;
    }
    // Go takes no host for this machine.
    let host = if host.is_empty() { "localhost" } else { host }.to_owned();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let found = (host.as_str(), port).to_socket_addrs();
        let _ = send.send(found.map(Iterator::collect));
    });
    let left = deadline.saturating_duration_since(Instant::now());
    receive.recv_timeout(left).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A connection that has this much time, and its other end.
    fn connected(time: Duration) -> (Conn, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let deadline = Instant::now() + Duration::from_secs(60);
        let conn = Conn::dial(&address, deadline, Hides(false));
        let mut conn = conn.unwrap_or_else(|fault| panic!("{fault}"));
        conn.deadline = Instant::now() + time;
        (conn, listener.accept().unwrap().0)
    }

    fn is_too_late(conn: &Conn, written: Result<(), Fault>) -> bool {
        let text = format!("write tcp {}: i/o timeout", conn.ends);
        conn.is_late && matches!(written, Err(Fault::Timeout(why)) if why == text)
    }

    /// As in Go with `SetDeadline`.
    #[test]
    fn nothing_is_sent_after_the_deadline() {
        let (mut conn, mut server) = connected(Duration::ZERO);
        let written = conn.write(b"a block");
        let is_too_late = is_too_late(&conn, written);
        drop(conn);
        let mut got = String::new();
        server.read_to_string(&mut got).unwrap();
        assert_eq!(got, "");
        assert!(is_too_late);
    }

    #[test]
    fn a_slow_server_does_not_move_the_deadline() {
        let (mut conn, mut server) = connected(Duration::from_millis(100));
        // It would take some seconds.
        let reader = thread::spawn(move || {
            let mut part = [0; 64 * 1024];
            while server.read(&mut part).is_ok_and(|n| n > 0) {
                thread::sleep(Duration::from_millis(5));
            }
        });
        let written = conn.write(&vec![0; 64 << 20]);
        assert!(is_too_late(&conn, written));
        drop(conn);
        reader.join().unwrap();
    }
}
