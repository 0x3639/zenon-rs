//! The WebSocket listener (`testdata/vectors/rpc_v1_ws.json`): the client writes the same bytes to
//! a TCP connection as it did to go-zenon-v1, and must read the same bytes back.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use zenon_common::encoding::hex::encode_hex;
use zenon_node::node::{HttpServer, WsConfig};
use zenon_node::rpc::server::{Api, HttpTimeouts, RpcService, ServiceBuilder, WsOriginValidator};
use zenon_node::rpc::transport::http::{header, HeaderMap};

use super::http::{mask_date, unix_now};
use super::{clip, clip_bytes, load, unhex, Scenario, VectorNode};

const FILE: &str = "rpc_v1_ws.json";
/// How long the server may take to send something or to close.
const PATIENCE: Duration = Duration::from_secs(20);
const MASK: [u8; 4] = [1, 2, 3, 4];

#[derive(Deserialize)]
struct WsFile {
    servers: BTreeMap<String, WsServerCases>,
    per_ip: Vec<PerIp>,
    origins: Vec<String>,
    origin_rules: Vec<OriginRules>,
}

/// What the connections of one IP get, one after the other.
#[derive(Deserialize)]
struct PerIp {
    max_connections: i64,
    max_per_ip: usize,
    dials: Vec<Dial>,
}

/// A connection whose client sends nothing and stays, after those of the connections `leave` have
/// gone.
#[derive(Deserialize)]
struct Dial {
    #[serde(default)]
    leave: Vec<usize>,
    answer: String,
    open: bool,
}

/// The numbers of the origins that a server with these `WSOrigins` admits.
#[derive(Deserialize)]
struct OriginRules {
    rules: Vec<String>,
    allowed: Vec<usize>,
}

#[derive(Deserialize)]
struct WsServerCases {
    origins: Vec<String>,
    #[serde(default)]
    max_per_conn: usize,
    #[serde(default)]
    max_global: usize,
    #[serde(default)]
    max_calls: usize,
    chain: Scenario,
    committed: usize,
    cases: Vec<WsCase>,
}

/// See `vecWSCase` in `tools/rpc-oracle-v1/rpc_vectors_ws_test.go`.
#[derive(Deserialize)]
struct WsCase {
    name: String,
    #[serde(default)]
    request: String,
    #[serde(default)]
    request_hex: String,
    #[serde(default)]
    early: Vec<Frame>,
    response: String,
    #[serde(default)]
    conns: usize,
    #[serde(default)]
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    #[serde(default)]
    conn: usize,
    #[serde(default)]
    send: Vec<Frame>,
    #[serde(default)]
    started: usize,
    #[serde(default)]
    released: usize,
    #[serde(default)]
    commit: bool,
    #[serde(default)]
    stop: bool,
    #[serde(default)]
    receive: Vec<Frame>,
    #[serde(default)]
    closed: bool,
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    op: u8,
    #[serde(default)]
    text: String,
    #[serde(default)]
    hex: String,
    #[serde(default)]
    fill: String,
    #[serde(default)]
    fill_count: usize,
    #[serde(default)]
    tail: String,
    #[serde(default)]
    more: bool,
    #[serde(default)]
    raw: String,
    #[serde(default)]
    len: usize,
    #[serde(default)]
    sha256: String,
}

/// A frame of the client.
fn client_frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = frame_head(first, 0x80, payload.len());
    out.extend(MASK);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ MASK[i & 3]));
    out
}

fn frame_head(first: u8, mask_bit: u8, len: usize) -> Vec<u8> {
    let mut head = vec![first];
    match len {
        0..=125 => head.push(mask_bit | len as u8),
        126..=0xffff => {
            head.push(mask_bit | 126);
            head.extend((len as u16).to_be_bytes());
        }
        _ => {
            head.push(mask_bit | 127);
            head.extend((len as u64).to_be_bytes());
        }
    }
    head
}

/// Subscription ids in the order they first came up. The vectors call them `<sub1>`, `<sub2>`…
#[derive(Default)]
struct SubIds(Vec<String>);

impl SubIds {
    /// Replaces the ids in a payload from the server by their names.
    fn name(&mut self, payload: Vec<u8>) -> Vec<u8> {
        let Ok(mut text) = String::from_utf8(payload.clone()) else {
            return payload;
        };
        for marker in ["\"result\":\"0x", "\"subscription\":\"0x"] {
            for (at, _) in text.match_indices(marker) {
                let digits = &text[at + marker.len()..];
                let digits = &digits[..digits.find('"').unwrap_or(0)];
                let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
                let id = format!("0x{digits}");
                if (1..=32).contains(&digits.len())
                    && digits.bytes().all(hex)
                    && !digits.starts_with('0')
                    && !self.0.contains(&id)
                {
                    self.0.push(id);
                }
            }
        }
        for (i, id) in self.0.iter().enumerate() {
            text = text.replace(&format!("\"{id}\""), &format!("\"<sub{}>\"", i + 1));
        }
        text.into_bytes()
    }

    /// Puts the ids into what the client sends.
    fn fill_in(&self, text: &str) -> String {
        let named = self.0.iter().enumerate();
        named.fold(text.to_owned(), |text, (i, id)| {
            text.replace(&format!("<sub{}>", i + 1), id)
        })
    }
}

impl Frame {
    /// The bytes that the client sends.
    fn encode(&self, ids: &SubIds) -> Vec<u8> {
        if !self.raw.is_empty() {
            return unhex(&self.raw);
        }
        let mut payload = unhex(&self.hex);
        payload.extend(ids.fill_in(&self.text).bytes());
        payload.extend(self.fill.repeat(self.fill_count).bytes());
        payload.extend(self.tail.bytes());
        let fin = if self.more { 0 } else { 0x80 };
        client_frame(fin | self.op, &payload)
    }

    /// `None` when the server sent this frame, else what differs.
    fn mismatch(&self, first: u8, payload: &[u8]) -> Option<String> {
        let same_payload = if self.sha256.is_empty() {
            let mut want = unhex(&self.hex);
            want.extend(self.text.bytes());
            want == payload
        } else {
            self.len == payload.len() && self.sha256 == encode_hex(&Sha256::digest(payload))
        };
        (first != 0x80 | self.op || !same_payload).then(|| {
            let mut want = format!("{} {}{}", self.op, self.hex, clip(&self.text));
            if !self.sha256.is_empty() {
                want = format!("{} {} bytes, SHA-256 {}", self.op, self.len, self.sha256);
            }
            format!(
                "    want {want}\n    got  {first:#04x} {} {}",
                clip_bytes(payload),
                match payload.len() {
                    0..=20 => encode_hex(payload),
                    n => format!("({n} bytes)"),
                }
            )
        })
    }
}

/// One client connection.
pub(super) struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Client {
    /// A connection that the server has upgraded.
    pub(super) async fn upgrade(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).await.expect("connect");
        let mut client = Self {
            stream,
            buf: Vec::new(),
        };
        let request = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        let written = client.stream.write_all(request.as_bytes()).await;
        written.expect("write");
        let response = client.response().await.expect("response");
        assert!(response.starts_with(b"HTTP/1.1 101 "), "{response:?}");
        client
    }

    /// Sends a text and returns the next one of the server.
    pub(super) async fn ask(&mut self, text: &str) -> String {
        let frame = client_frame(0x81, text.as_bytes());
        self.stream.write_all(&frame).await.expect("write");
        let (first, payload) = self.frame().await.expect("frame").expect("an answer");
        assert_eq!(first, 0x81, "{payload:?}");
        String::from_utf8(payload).expect("text")
    }

    /// Buffers `n` bytes; `false` if the server closes the connection before.
    async fn want(&mut self, n: usize) -> Result<bool, String> {
        while self.buf.len() < n {
            let read = tokio::time::timeout(PATIENCE, self.stream.read_buf(&mut self.buf));
            match read.await {
                Ok(Ok(0) | Err(_)) => return Ok(false),
                Ok(Ok(_)) => {}
                Err(_) => return Err("the server neither sends nor closes".to_owned()),
            }
        }
        Ok(true)
    }

    /// Reads an HTTP response up to the end of its head if the server upgrades, else to the end
    /// of the connection.
    async fn response(&mut self) -> Result<Vec<u8>, String> {
        let end = loop {
            let end = self.buf.windows(4).position(|w| w == b"\r\n\r\n");
            if let Some(end) = end.filter(|_| self.buf.starts_with(b"HTTP/1.1 101 ")) {
                break end + 4;
            }
            if !self.want(self.buf.len() + 1).await? {
                break self.buf.len();
            }
        };
        let rest = self.buf.split_off(end);
        Ok(std::mem::replace(&mut self.buf, rest))
    }

    /// The first byte and the payload of the next frame. `None` when the connection has ended.
    async fn frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, String> {
        if !self.want(2).await? {
            return match self.buf.is_empty() {
                true => Ok(None),
                false => Err(format!("half a frame head: {:x?}", self.buf)),
            };
        }
        let (first, len) = (self.buf[0], self.buf[1]);
        let extended = match len {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        let whole = "the connection ends within a frame";
        if !self.want(2 + extended).await? {
            return Err(whole.to_owned());
        }
        let len = match extended {
            0 => usize::from(len),
            _ => self.buf[2..2 + extended]
                .iter()
                .fold(0, |n, b| n << 8 | usize::from(*b)),
        };
        // An unmasked frame with its length in the fewest bytes.
        let head = frame_head(first, 0, len);
        if !self.buf.starts_with(&head) {
            return Err(format!("frame head {:x?}", &self.buf[..2 + extended]));
        }
        if !self.want(head.len() + len).await? {
            return Err(whole.to_owned());
        }
        let rest = self.buf.split_off(head.len() + len);
        let frame = std::mem::replace(&mut self.buf, rest);
        Ok(Some((first, frame[head.len()..].to_vec())))
    }
}

/// `test.block`, whose calls run until they are let go, and calls that panic.
struct BlockApi {
    started: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl BlockApi {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Arc::new(Semaphore::new(0)),
            release: Arc::new(Semaphore::new(0)),
        })
    }
}

impl RpcService for BlockApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let (started, release) = (Arc::clone(&self.started), Arc::clone(&self.release));
        builder.method_async("block", move |ctx, _params| {
            let (started, release) = (Arc::clone(&started), Arc::clone(&release));
            async move {
                started.add_permits(1);
                tokio::select! {
                    permit = release.acquire() => permit.expect("open").forget(),
                    () = ctx.cancel.cancelled() => ctx.check()?,
                }
                Ok("done")
            }
        });
        builder.method("panic", |_ctx, _params| -> Result<(), _> {
            panic!("handler")
        });
        builder.method("unsayable", |_ctx, _params| Ok(Unsayable));
    }
}

/// A result whose encoding panics, which is a panic outside of any handler.
pub(super) struct Unsayable;

impl serde::Serialize for Unsayable {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        panic!("encoding")
    }
}

struct Replay {
    node: Arc<VectorNode>,
    blocks: Arc<BlockApi>,
    server: Arc<HttpServer>,
    addr: SocketAddr,
    chain: Scenario,
    committed: usize,
    started: u64,
}

impl Replay {
    fn commit_next(&mut self) {
        self.node.commit(&self.chain.momentums[self.committed]);
        self.committed += 1;
    }

    async fn dial(&self, case: &WsCase) -> Result<Client, String> {
        let stream = TcpStream::connect(self.addr).await.expect("connect");
        let mut client = Client {
            stream,
            buf: Vec::new(),
        };
        let host = zenon_node::os_info::host_name().unwrap_or_default();
        let mut request = case.request.replace("<hostname>", &host).into_bytes();
        request.extend(unhex(&case.request_hex));
        for frame in &case.early {
            request.extend(frame.encode(&SubIds::default()));
        }
        client.stream.write_all(&request).await.expect("write");
        let response = client.response().await?;
        let response = mask_date(&response, self.started);
        if response != case.response.as_bytes() {
            return Err(format!(
                "response\n    want {:?}\n    got  {:?}",
                case.response,
                clip_bytes(&response)
            ));
        }
        Ok(client)
    }

    /// Replays the conversation. `at` counts the steps begun.
    async fn talk(&mut self, case: &WsCase, at: &mut usize) -> Result<(), String> {
        let mut clients = Vec::new();
        for _ in 0..case.conns.max(1) {
            clients.push(self.dial(case).await?);
        }
        let mut ids = SubIds::default();
        for step in &case.steps {
            let n = *at;
            *at += 1;
            let client = &mut clients[step.conn];
            let sent: Vec<u8> = step.send.iter().flat_map(|f| f.encode(&ids)).collect();
            client
                .stream
                .write_all(&sent)
                .await
                .map_err(|e| format!("step {n}: write: {e}"))?;
            let started = self.blocks.started.acquire_many(step.started as u32);
            match tokio::time::timeout(PATIENCE, started).await {
                Ok(started) => started.expect("open").forget(),
                Err(_) => return Err(format!("step {n}: a call does not start")),
            }
            self.blocks.release.add_permits(step.released);
            if step.commit {
                self.commit_next();
            }
            if step.stop {
                self.server.stop().await;
            }
            for want in &step.receive {
                let got = client.frame().await.map_err(|e| format!("step {n}: {e}"))?;
                let Some((first, payload)) = got else {
                    return Err(format!(
                        "step {n}: closed, want {} {}",
                        want.op,
                        clip(&want.text)
                    ));
                };
                if let Some(diff) = want.mismatch(first, &ids.name(payload)) {
                    return Err(format!("step {n}\n{diff}"));
                }
            }
            if step.closed {
                match client.frame().await {
                    Ok(None) => {}
                    other => return Err(format!("step {n}: want the end, got {other:x?}")),
                }
            }
        }
        Ok(())
    }
}

async fn assert_server(name: &str) {
    let mut file: WsFile = load(FILE);
    let cases = file.servers.remove(name).expect("server in the vectors");
    assert!(!cases.cases.is_empty(), "{name} has no cases");
    let node = VectorNode::replay_first(&cases.chain, cases.committed, 0);
    node.subscriptions.set_max_subscriptions(cases.max_global);
    let server = HttpServer::new(HttpTimeouts::default());
    server.set_listen_addr("127.0.0.1", 0).expect("address");
    let config = WsConfig {
        origins: cases.origins,
        max_subscriptions_per_conn: cases.max_per_conn,
        max_concurrent_requests: cases.max_calls,
        ..WsConfig::default()
    };
    let (mut apis, blocks) = (node.apis(), BlockApi::new());
    if cases.max_calls > 0 {
        let service = Arc::clone(&blocks) as Arc<dyn RpcService>;
        apis.push(Api {
            namespace: "test".to_owned(),
            version: "1.0".to_owned(),
            service,
            public: true,
        });
    }
    server.enable_ws(&apis, config).expect("enable WebSocket");
    server.start().await.expect("start");
    let mut replay = Replay {
        addr: server.listen_addr().parse().expect("listen address"),
        node,
        blocks,
        server,
        chain: cases.chain,
        committed: cases.committed,
        started: unix_now(),
    };

    let mut failures = Vec::new();
    for case in &cases.cases {
        let mut at = 0;
        if let Err(why) = replay.talk(case, &mut at).await {
            failures.push(format!("{}: {why}", case.name));
            // The next case starts from where this one should have led.
            for _ in case.steps[at..].iter().filter(|step| step.commit) {
                replay.commit_next();
            }
        }
    }
    replay.server.stop().await;
    assert_eq!(replay.committed, replay.chain.momentums.len(), "{name}");
    assert!(
        failures.is_empty(),
        "{name}: {} of {} conversations differ from go-zenon-v1:\n{}",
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
            let recorded: Vec<String> = load::<WsFile>(FILE).servers.into_keys().collect();
            let mut replayed = vec![$($server.to_owned()),+];
            replayed.sort();
            assert_eq!(recorded, replayed);
        }
    };
}

server_tests! {
    upgrades => "upgrade",
    upgrades_from_listed_origins => "listed",
    upgrades_from_every_origin => "open",
    upgrades_from_origins_that_are_not_utf8 => "replaced",
    frames_and_calls => "frames",
    subscription_limits => "limits",
    subscription_events => "events",
    one_call_too_many_on_a_server => "overload",
    one_call_too_many_on_a_connection => "busy",
    calls_that_panic => "panics",
}

/// What the server says to `stream` before it ends the connection, and whether it leaves it open.
async fn unasked(stream: &mut TcpStream) -> (String, bool) {
    let mut said = Vec::new();
    let read = stream.read_to_end(&mut said);
    let open = tokio::time::timeout(Duration::from_millis(500), read).await;
    (String::from_utf8(said).expect("text"), open.is_err())
}

#[tokio::test]
async fn connections_of_one_ip_are_limited_when_they_come() {
    for (n, case) in load::<WsFile>(FILE).per_ip.iter().enumerate() {
        let server = HttpServer::new(HttpTimeouts::default());
        server.set_listen_addr("127.0.0.1", 0).expect("address");
        let config = WsConfig {
            max_connections: case.max_connections,
            max_connections_per_ip: case.max_per_ip,
            ..WsConfig::default()
        };
        server.enable_ws(&[], config).expect("enable WebSocket");
        server.start().await.expect("start");
        let mut clients = Vec::new();
        for (i, dial) in case.dials.iter().enumerate() {
            for &gone in &dial.leave {
                clients[gone] = None;
            }
            let started = Instant::now();
            loop {
                let stream = TcpStream::connect(server.listen_addr()).await;
                let mut stream = stream.expect("connect");
                let got = unasked(&mut stream).await;
                if got == (dial.answer.clone(), dial.open) {
                    clients.push(Some(stream));
                    break;
                }
                // The server may not have seen yet that a client has gone.
                let wait = !dial.leave.is_empty() && started.elapsed() < PATIENCE;
                assert!(wait, "server {n}, connection {i}: {got:?}");
            }
        }
        drop(clients);
        server.stop().await;
    }
}

#[test]
fn origins_are_admitted_as_by_go_zenon_v1() {
    let file: WsFile = load(FILE);
    let mut failures = Vec::new();
    for OriginRules { rules, allowed } in &file.origin_rules {
        let validator = WsOriginValidator::new(rules);
        for (i, origin) in file.origins.iter().enumerate() {
            let mut headers = HeaderMap::new();
            headers.insert(header::ORIGIN, origin.as_str());
            if validator.check_headers(&headers) != allowed.contains(&i) {
                let admits = if allowed.contains(&i) { "" } else { "not " };
                failures.push(format!("{rules:?} should {admits}admit {origin:?}"));
            }
        }
        assert!(
            validator.check_headers(&HeaderMap::new()),
            "{rules:?} without an origin"
        );
    }
    let pairs = file.origins.len() * file.origin_rules.len();
    assert!(
        failures.is_empty(),
        "{} of {pairs} pairs differ from go-zenon-v1:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
