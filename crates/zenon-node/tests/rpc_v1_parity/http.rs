//! The HTTP listener (`testdata/vectors/rpc_v1_http.json`): the client writes the same bytes to a
//! TCP connection as it did to go-zenon-v1 and must read the same bytes back.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::TcpStream;
use zenon_node::node::{HttpConfig, HttpServer};
use zenon_node::rpc::server::HttpTimeouts;
use zenon_node::rpc::transport::gzip::gzip;
use zenon_node::rpc::transport::http::{http_date, Uri};

use super::{clip_bytes, load, unhex, Scenario, VectorNode};

const FILE: &str = "rpc_v1_http.json";

#[derive(Deserialize)]
struct HttpFile {
    chain: Scenario,
    servers: BTreeMap<String, HttpServerCases>,
    stopped: Vec<StoppedCase>,
    dates: BTreeMap<u64, String>,
    targets: Vec<Target>,
}

/// See `vecHTTPStopped` in `tools/rpc-oracle-v1/rpc_vectors_http_test.go`.
#[derive(Deserialize)]
struct StoppedCase {
    head: String,
    body: String,
    response: String,
}

/// What Go `url.ParseRequestURI` makes of a request target.
#[derive(Deserialize)]
struct Target {
    raw: String,
    #[serde(default)]
    refused: bool,
    #[serde(default)]
    host: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    query: String,
}

#[derive(Deserialize)]
struct HttpServerCases {
    virtual_hosts: Vec<String>,
    cors: Vec<String>,
    #[serde(default)]
    max_concurrent: usize,
    cases: Vec<HttpCase>,
}

/// See `vecHTTPCase` in `tools/rpc-oracle-v1/rpc_vectors_http_test.go`.
#[derive(Deserialize)]
struct HttpCase {
    name: String,
    #[serde(default)]
    request: String,
    #[serde(default)]
    request_hex: String,
    #[serde(default)]
    fill: String,
    #[serde(default)]
    fill_count: usize,
    #[serde(default)]
    tail: String,
    #[serde(default)]
    replies: usize,
    #[serde(default)]
    half_close: bool,
    #[serde(default)]
    busy: bool,
    #[serde(default)]
    response: String,
    #[serde(default)]
    response_hex: String,
    #[serde(default)]
    gzip_body: String,
    kept_alive: bool,
}

impl HttpCase {
    fn request_bytes(&self) -> Vec<u8> {
        let mut request = if self.request_hex.is_empty() {
            self.request.clone().into_bytes()
        } else {
            unhex(&self.request_hex)
        };
        request.extend_from_slice(self.fill.repeat(self.fill_count).as_bytes());
        request.extend_from_slice(self.tail.as_bytes());
        request
    }

    /// The recorded reply, with this node's own compression of the body where v1 sent gzip.
    fn want(&self, head_only: bool) -> Vec<u8> {
        if !self.response_hex.is_empty() {
            return unhex(&self.response_hex);
        }
        if self.gzip_body.is_empty() {
            return self.response.clone().into_bytes();
        }
        let body = gzip(self.gzip_body.as_bytes());
        let head = self.response.replace("<n>", &body.len().to_string());
        let mut reply = head.into_bytes();
        if !head_only {
            reply.extend_from_slice(&body);
        }
        reply
    }
}

/// The reading half of a client connection.
struct Replies {
    stream: OwnedReadHalf,
    buf: Vec<u8>,
}

impl Replies {
    /// Buffers more bytes; `false` once the server has closed the connection.
    async fn fill(&mut self) -> bool {
        let read =
            tokio::time::timeout(Duration::from_secs(20), self.stream.read_buf(&mut self.buf));
        matches!(read.await.expect("the server neither answers nor closes"), Ok(n) if n > 0)
    }

    /// The end of the first `pattern` at or after `from`.
    async fn find(&mut self, from: usize, pattern: &[u8]) -> Option<usize> {
        loop {
            let rest = &self.buf[from.min(self.buf.len())..];
            if let Some(at) = rest.windows(pattern.len()).position(|w| w == pattern) {
                return Some(from + at + pattern.len());
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    /// Takes one response, with the interim ones before it, exactly as it arrived. Empty when the
    /// server closes without one.
    async fn next(&mut self, head_only: bool) -> Vec<u8> {
        let mut at = 0;
        loop {
            let Some(body) = self.find(at, b"\r\n\r\n").await else {
                return std::mem::take(&mut self.buf);
            };
            let head = String::from_utf8_lossy(&self.buf[at..body]).to_ascii_lowercase();
            at = body;
            let status = head.split(' ').nth(1).unwrap_or_default().to_owned();
            if status == "100" {
                continue;
            }
            let length = head
                .split("\r\n")
                .find_map(|line| line.strip_prefix("content-length: "))
                .map(|n| n.parse::<usize>().expect("Content-Length"));
            let end = if head_only || status == "204" {
                body
            } else if head.contains("\r\ntransfer-encoding: chunked\r\n") {
                self.find(body - 2, b"\r\n0\r\n\r\n")
                    .await
                    .expect("last chunk")
            } else {
                while length.is_none_or(|n| self.buf.len() < body + n) {
                    if !self.fill().await {
                        break;
                    }
                }
                self.buf.len().min(length.map_or(usize::MAX, |n| body + n))
            };
            let rest = self.buf.split_off(end);
            return std::mem::replace(&mut self.buf, rest);
        }
    }
}

pub(super) fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.expect("clock after 1970").as_secs()
}

/// Replaces every `Date` that names the present by `<date>`.
pub(super) fn mask_date(reply: &[u8], started: u64) -> Vec<u8> {
    let mut reply = reply.to_vec();
    for second in started..=unix_now() {
        let line = format!("\r\nDate: {}\r\n", http_date(second)).into_bytes();
        while let Some(at) = reply.windows(line.len()).position(|w| w == line) {
            reply.splice(at..at + line.len(), b"\r\nDate: <date>\r\n".iter().copied());
        }
    }
    reply
}

const CALL: &[u8] = b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
Connection: close\r\nContent-Length: 46\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"rpc.modules\"}";

/// Holds the server's only request slot with a call whose body never comes.
async fn occupy(addr: SocketAddr) -> TcpStream {
    let mut holder = TcpStream::connect(addr).await.expect("connect");
    let head = CALL.split(|b| *b == b'{').next().expect("a head");
    holder.write_all(head).await.expect("write");
    loop {
        let (reply, _) = exchange(addr, CALL.to_vec(), 1, false, false).await;
        if reply.starts_with(b"HTTP/1.1 503 ") {
            return holder;
        }
    }
}

/// Waits until a released slot can be taken again.
async fn until_free(addr: SocketAddr) {
    loop {
        let (reply, _) = exchange(addr, CALL.to_vec(), 1, false, false).await;
        if reply.starts_with(b"HTTP/1.1 200 ") {
            return;
        }
    }
}

/// Writes `request` to a new connection, reads `replies` responses and reports whether the
/// connection then still serves requests.
async fn exchange(
    addr: SocketAddr,
    request: Vec<u8>,
    replies: usize,
    half_close: bool,
    head_only: bool,
) -> (Vec<u8>, bool) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let (read, mut write) = stream.into_split();
    let writer = tokio::spawn(async move {
        // The server may answer and close before it has read everything.
        let _ = write.write_all(&request).await;
        if half_close {
            let _ = write.shutdown().await;
        }
        write
    });
    let mut client = Replies {
        stream: read,
        buf: Vec::new(),
    };
    let mut seen = Vec::new();
    for _ in 0..replies {
        seen.extend(client.next(head_only).await);
    }
    let mut write = writer.await.expect("writer");
    let probe = b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let kept = !half_close
        && write.write_all(probe).await.is_ok()
        && client.next(false).await.starts_with(b"HTTP/1.1 200 ");
    (seen, kept)
}

async fn assert_server(name: &str) {
    let mut file: HttpFile = load(FILE);
    let cases = file.servers.remove(name).expect("server in the vectors");
    assert!(!cases.cases.is_empty(), "{name} has no cases");
    let node = VectorNode::replay(&file.chain);
    let server = HttpServer::new(HttpTimeouts::default());
    server.set_listen_addr("127.0.0.1", 0).expect("address");
    let config = HttpConfig {
        cors_allowed_origins: cases.cors,
        vhosts: cases.virtual_hosts,
        max_concurrent_requests: cases.max_concurrent,
        ..HttpConfig::default()
    };
    server.enable_rpc(&node.apis(), config).expect("enable RPC");
    server.start().await.expect("start");
    let addr: SocketAddr = server.listen_addr().parse().expect("listen address");

    let started = unix_now();
    let mut failures = Vec::new();
    for case in &cases.cases {
        let holder = match case.busy {
            true => Some(occupy(addr).await),
            false => None,
        };
        let request = case.request_bytes();
        let head_only = request.starts_with(b"HEAD ");
        let replies = case.replies.max(1);
        let (reply, kept) = exchange(addr, request, replies, case.half_close, head_only).await;
        if holder.is_some() {
            drop(holder);
            until_free(addr).await;
        }
        let (reply, want) = (mask_date(&reply, started), case.want(head_only));
        if reply != want {
            failures.push(format!(
                "{}\n    want {:?}\n    got  {:?}",
                case.name,
                clip_bytes(&want),
                clip_bytes(&reply)
            ));
        } else if kept != case.kept_alive {
            failures.push(format!("{}: connection kept: {kept}", case.name));
        }
    }
    server.stop().await;
    assert!(
        failures.is_empty(),
        "{name}: {} of {} connections differ from go-zenon-v1:\n{}",
        failures.len(),
        cases.cases.len(),
        failures.join("\n")
    );
}

macro_rules! server_tests {
    ($($test:ident => $server:literal),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $test() {
                assert_server($server).await;
            }
        )+

        #[test]
        fn every_recorded_server_is_replayed() {
            let recorded: Vec<String> = load::<HttpFile>(FILE).servers.into_keys().collect();
            let mut replayed = vec![$($server.to_owned()),+];
            replayed.sort();
            assert_eq!(recorded, replayed);
        }
    };
}

server_tests! {
    replies_with_the_default_configuration => "default",
    replies_with_listed_hosts_and_origins => "listed",
    replies_with_every_host_and_origin_allowed => "open",
    replies_to_hosts_and_origins_that_are_not_utf8 => "replaced",
    replies_with_no_host_allowed => "closed",
    replies_with_one_request_at_a_time => "single",
}

/// A request that was let in is answered, although its body comes after the stop.
#[tokio::test]
async fn requests_let_in_before_the_stop_are_answered() {
    let file: HttpFile = load(FILE);
    assert!(!file.stopped.is_empty());
    let node = VectorNode::replay(&file.chain);
    let started = unix_now();
    for case in file.stopped {
        let server = HttpServer::new(HttpTimeouts::default());
        server.set_listen_addr("127.0.0.1", 0).expect("address");
        let config = HttpConfig {
            cors_allowed_origins: vec!["http://a.example".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        };
        server.enable_rpc(&node.apis(), config).expect("enable RPC");
        server.start().await.expect("start");
        let mut client = TcpStream::connect(server.listen_addr())
            .await
            .expect("connect");
        client.write_all(case.head.as_bytes()).await.expect("write");
        let mut go_on = [0; "HTTP/1.1 100 Continue\r\n\r\n".len()];
        client.read_exact(&mut go_on).await.expect("100 Continue");
        assert_eq!(&go_on, b"HTTP/1.1 100 Continue\r\n\r\n");

        let stopping = Arc::clone(&server);
        let stopped = tokio::spawn(async move { stopping.stop().await });
        while server.rpc_allowed() {
            tokio::task::yield_now().await;
        }
        let rest = case.body.clone() + &case.head;
        client.write_all(rest.as_bytes()).await.expect("write");
        let mut reply = Vec::new();
        let _ = client.read_to_end(&mut reply).await;
        stopped.await.expect("stop");
        let reply = String::from_utf8(mask_date(&reply, started)).expect("UTF-8");
        assert_eq!(reply, case.response, "{}", case.body);
    }
}

#[test]
fn dates_are_formatted_as_go_does() {
    let dates = load::<HttpFile>(FILE).dates;
    assert!(!dates.is_empty());
    for (unix, text) in dates {
        assert_eq!(http_date(unix), text, "{unix}");
    }
}

#[test]
fn request_targets_are_taken_apart_as_go_does() {
    let targets = load::<HttpFile>(FILE).targets;
    assert!(!targets.is_empty());
    let mut failures = Vec::new();
    for want in targets {
        // The server serves an empty path as it serves `/`.
        let path = if want.path.is_empty() {
            "/"
        } else {
            &want.path
        };
        let want_parts = (!want.refused).then_some((want.host.as_str(), path, want.query.as_str()));
        let uri = Uri::from_target(&want.raw).ok();
        let got = uri.as_ref().map(|uri| {
            let host = uri.authority().unwrap_or_default();
            (host, uri.path(), uri.query().unwrap_or_default())
        });
        if got != want_parts {
            failures.push(format!("{:?}: want {want_parts:?}, got {got:?}", want.raw));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
