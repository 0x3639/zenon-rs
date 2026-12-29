//! Where one request ends and the next begins (`testdata/vectors/rpc_v1_http_framing.json`): named
//! and random connections with pipelined, partly malformed requests, cut into pieces. The server
//! must answer the same number of requests with the same bytes and make the same decision to close
//! as go-zenon-v1's.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_node::node::{HttpConfig, HttpServer};
use zenon_node::rpc::server::HttpTimeouts;
use zenon_node::rpc::transport::conn::{
    serve_connection, BodyError, ClientCancel, ConnConfig, ConnInfo, Handler, RequestHead,
};
use zenon_node::rpc::transport::http::{
    canonical_header_name, header, BoxFuture, HeaderMap, Method, Request, Response, ResponseGuard,
    StatusCode, Uri, Version,
};

use super::http::{mask_date, unix_now};
use super::{clip_bytes, load, Scenario, VectorNode};

/// See `vecFraming` in `tools/rpc-oracle-v1/rpc_vectors_http_framing_test.go`.
#[derive(Deserialize)]
struct FramingFile {
    chain: Scenario,
    cases: Vec<Framing>,
}

#[derive(Deserialize)]
struct Framing {
    #[serde(default)]
    name: String,
    send: Vec<String>,
    node: Exchange,
    echo: Exchange,
    slow: Option<Exchange>,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Exchange {
    reply: String,
    open: bool,
    #[serde(default)]
    rest: String,
}

impl std::fmt::Debug for Exchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let end = if self.open { "waits" } else { "closes" };
        let reply = clip_bytes(&bytes_of(&self.reply));
        write!(f, "{reply:?}, then {end}")?;
        match self.rest.as_str() {
            "" => Ok(()),
            rest => write!(f, ", then {:?}", clip_bytes(&bytes_of(rest))),
        }
    }
}

/// The vectors hold one byte per character.
fn bytes_of(latin1: &str) -> Vec<u8> {
    let byte = |c| u8::try_from(u32::from(c)).expect("Latin-1");
    latin1.chars().map(byte).collect()
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// Answers with the request as the transport hands it to a handler. It leaves the body of a request
/// for `/skip` unread, and says for one to `/wait` whether it is cancelled within two seconds.
struct Echo {
    waiting: Waiting,
}

/// The clients whose request to `/wait` a handler has got.
type Waiting = Arc<watch::Sender<HashSet<SocketAddr>>>;

impl Echo {
    fn describe(method: &Method, uri: &Uri, version: Version, headers: &HeaderMap) -> Vec<u8> {
        let http11 = version == Version::HTTP_11;
        // The transport keeps a target as text, which loses bytes that are not UTF-8, and the
        // host of a CONNECT as a URL.
        let mut target = uri.as_str().replace(|c: char| !c.is_ascii(), "?");
        if *method == Method::CONNECT && target.starts_with("http://") {
            target.drain(.."http://".len());
        }
        let mut out = format!("{method} {target} 1.1={http11} host=").into_bytes();
        match uri.authority().filter(|host| !host.is_empty()) {
            Some(host) => out.extend_from_slice(host.as_bytes()),
            None => out.extend(headers.get(header::HOST).map_or(&[][..], |v| v.as_bytes())),
        }
        let mut fields: Vec<_> = headers
            .iter()
            .filter(|(name, _)| *name != header::HOST)
            .map(|(name, value)| (canonical_header_name(name), value))
            .collect();
        fields.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (name, value) in fields {
            out.extend_from_slice(format!("|{name}=").as_bytes());
            out.extend_from_slice(value.as_bytes());
        }
        out
    }

    fn reply(status: StatusCode, body: Vec<u8>) -> Response {
        let reply = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(body);
        reply.expect("valid response")
    }
}

impl Handler for Echo {
    fn admit(
        &self,
        head: &RequestHead<'_>,
        _info: &ConnInfo,
    ) -> Result<Option<ResponseGuard>, Response> {
        let mut seen = Self::describe(head.method, head.uri, head.version, head.headers);
        if *head.method == Method::CONNECT {
            return Err(Self::reply(StatusCode::METHOD_NOT_ALLOWED, seen));
        }
        if head.uri.path() != "/skip" {
            return Ok(None);
        }
        seen.extend_from_slice(format!("|length={}|", head.content_length).as_bytes());
        Err(Self::reply(StatusCode::OK, seen))
    }

    fn call(&self, req: Request, info: ConnInfo) -> BoxFuture<'static, Response> {
        let mut seen = Self::describe(req.method(), req.uri(), req.version(), req.headers());
        let status = if req.extensions().get::<BodyError>().is_some() {
            seen.extend_from_slice(b"|unreadable");
            StatusCode::BAD_REQUEST
        } else {
            seen.extend_from_slice(b"|body=");
            seen.extend_from_slice(req.body().as_bytes());
            StatusCode::OK
        };
        let cancelled = req.extensions().get::<ClientCancel>().cloned();
        let cancelled = cancelled.filter(|_| req.uri().path() == "/wait");
        if cancelled.is_some() {
            self.waiting.send_modify(|clients| {
                clients.insert(info.remote_addr);
            });
        }
        Box::pin(async move {
            if let Some(ClientCancel(cancelled)) = cancelled {
                let two_seconds = Duration::from_secs(2);
                let ended = tokio::time::timeout(two_seconds, cancelled.cancelled()).await;
                seen.extend_from_slice(match ended {
                    Ok(()) => b"|cancelled",
                    Err(_) => b"|not cancelled",
                });
            }
            // A line end at the end of a long answer would go out on its own.
            seen.push(b'|');
            Self::reply(status, seen)
        })
    }
}

/// Reads until the server closes (`true`) or stays silent for `limit`.
async fn read(
    stream: &mut (impl AsyncReadExt + Unpin),
    out: &mut Vec<u8>,
    limit: Duration,
) -> bool {
    loop {
        match tokio::time::timeout(limit, stream.read_buf(out)).await {
            Ok(Ok(n)) if n > 0 => {}
            Ok(_) => return true,
            Err(_) => return false,
        }
    }
}

/// Waits for a local port: a long recording can use all of them up.
async fn connect(addr: SocketAddr) -> TcpStream {
    for _ in 0..60 {
        match TcpStream::connect(addr).await {
            Err(e) if e.kind() == ErrorKind::AddrNotAvailable => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            stream => return stream.expect("connect"),
        }
    }
    panic!("no local port is free");
}

/// Plays `send` as `vecTalk` does.
async fn talk(
    addr: SocketAddr,
    send: &[String],
    quiet: Duration,
    started: u64,
    waiting: Option<&Waiting>,
) -> Exchange {
    let stream = connect(addr).await;
    stream.set_nodelay(true).expect("no delay");
    // The server does something else if the byte that follows such a request comes with it.
    let mut request_is_read = None;
    if let Some(waiting) = waiting.filter(|_| send[0].contains("/wait ")) {
        let client = stream.local_addr().expect("address");
        waiting.send_modify(|clients| {
            clients.remove(&client);
        });
        request_is_read = Some((waiting.subscribe(), client));
    }
    let (mut from, mut to) = stream.into_split();
    let pieces: Vec<Vec<u8>> = send.iter().map(|piece| bytes_of(piece)).collect();
    let writer = tokio::spawn(async move {
        for (i, piece) in pieces.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            if let (1, Some((waiting, client))) = (i, &mut request_is_read) {
                let read = waiting.wait_for(|clients| clients.contains(client));
                let read = tokio::time::timeout(Duration::from_secs(20), read).await;
                drop(read.expect("a handler gets the request"));
            }
            // The server may answer and close before it has read everything.
            let _ = to.write_all(piece).await;
        }
        to
    });
    let mut reply = Vec::new();
    let open = !read(&mut from, &mut reply, quiet).await;
    let mut to = writer.await.expect("writer");
    let mut rest = Vec::new();
    if open {
        let _ = to.shutdown().await;
        let ended = read(&mut from, &mut rest, Duration::from_secs(20)).await;
        assert!(ended, "the server keeps a connection that has ended");
    }
    Exchange {
        reply: latin1(&mask_date(&reply, started)),
        open,
        rest: latin1(&mask_date(&rest, started)),
    }
}

const QUIET: Duration = Duration::from_millis(300);
/// The read timeout of the server that answers `slow`.
const SLOW: Duration = Duration::from_millis(500);

/// Serves [`Echo`] on a new port.
async fn serve_echo(read_timeout: Duration, waiting: Waiting) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let local_addr = listener.local_addr().expect("address");
    let cfg = ConnConfig {
        read_timeout,
        ..ConnConfig::default()
    };
    let server = tokio::spawn(async move {
        let never = CancellationToken::new();
        loop {
            let (stream, remote_addr) = listener.accept().await.expect("accept");
            let info = ConnInfo {
                remote_addr,
                local_addr,
            };
            let (graceful, force) = (never.clone(), never.clone());
            let echo = Echo {
                waiting: Arc::clone(&waiting),
            };
            let conn = serve_connection(stream, info, Arc::new(echo), cfg, graceful, force);
            tokio::spawn(conn);
        }
    });
    (local_addr, server)
}

/// Plays every case to each server that it has an answer of and lists those that differ.
async fn differences(cases: Vec<Framing>, node: SocketAddr) -> Vec<String> {
    let waiting = Waiting::default();
    let (echo, echo_server) = serve_echo(Duration::ZERO, Arc::clone(&waiting)).await;
    let (slow, slow_server) = serve_echo(SLOW, Arc::clone(&waiting)).await;
    let started = unix_now();
    let slots = Arc::new(Semaphore::new(200));
    let mut talks = tokio::task::JoinSet::new();
    for case in cases {
        let servers = [
            ("node", node, Some(case.node), QUIET),
            ("echo", echo, Some(case.echo), QUIET),
            ("slow", slow, case.slow, 4 * SLOW),
        ];
        for (server, addr, want, quiet) in servers {
            let Some(want) = want else { continue };
            let slot = Arc::clone(&slots).acquire_owned().await.expect("open");
            let (name, send) = (case.name.clone(), case.send.clone());
            let waiting = (server != "node").then(|| Arc::clone(&waiting));
            talks.spawn(async move {
                let _slot = slot;
                let mut got = talk(addr, &send, quiet, started, waiting.as_ref()).await;
                if got != want {
                    // A pause of the machine looks like a server that waits.
                    let quiet = quiet.max(Duration::from_secs(1));
                    got = talk(addr, &send, quiet, started, waiting.as_ref()).await;
                }
                (got != want).then(|| {
                    format!("{server}: {name} {send:?}\n    want {want:?}\n    got  {got:?}")
                })
            });
        }
    }
    let answers = talks.join_all().await;
    echo_server.abort();
    slow_server.abort();
    answers.into_iter().flatten().collect()
}

/// `RPC_FRAMING_VECTORS` names another recording, such as a longer one from another seed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_end_where_go_ends_them() {
    let recording = std::env::var("RPC_FRAMING_VECTORS");
    let file: FramingFile = load(recording.as_deref().unwrap_or("rpc_v1_http_framing.json"));
    assert!(!file.cases.is_empty());
    let node = VectorNode::replay(&file.chain);
    let server = HttpServer::new(HttpTimeouts::default());
    server.set_listen_addr("127.0.0.1", 0).expect("address");
    let config = HttpConfig {
        vhosts: vec!["localhost".to_owned()],
        ..HttpConfig::default()
    };
    server.enable_rpc(&node.apis(), config).expect("enable RPC");
    server.start().await.expect("start");
    let node_addr = server.listen_addr().parse().expect("listen address");
    let connections = file.cases.len();
    let failures = differences(file.cases, node_addr).await;
    server.stop().await;
    assert!(
        failures.is_empty(),
        "{} answers on {connections} connections differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
