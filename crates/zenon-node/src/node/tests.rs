//! Comprehensive 1:1 port of Go `node/*_test.go` suites:
//! `endpoint_test`, `rpc_subscription_limits_test`, `rpcstack_test`,
//! `rpcstack_ws_shutdown_test`, `rpc_admission_test`, `rpc_ws_connection_cap_test`,
//! `rpc_test`, `rpc_defaults_test`, `rpc_hygiene_test`, `node_constructor_test`,
//! `node_stop_test`, and `node_race_test`.

use std::fs::OpenOptions;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use flate2::read::GzDecoder;
use fs2::FileExt as _;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_consensus::Consensus;
use zenon_p2p::{discover::Node as P2pNode, P2pError, Peer, Server as P2pServer};
use zenon_pillar::Manager as PillarManager;
use zenon_protocol::{Broadcaster, ProtocolManager};
use zenon_vm::verifier::Verifier;
use zenon_vm::Supervisor;

use crate::node::config::RPCConfig;
use crate::node::defaults::{
    default_node_config, DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS, DEFAULT_MAX_HTTP_CONNECTIONS,
    DEFAULT_MAX_SUBSCRIPTIONS, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, DEFAULT_MAX_WS_CONNECTIONS,
};
use crate::node::errors::NodeError;
use crate::node::node::Node;
use crate::node::rpc_exposure::{cors_pattern_wildcards_host, RpcExposureWarning};
use crate::node::rpcstack::{
    effective_max_http_connections, effective_max_ws_connections, ws_remote_ip, CorsPolicy,
    HttpConfig, HttpServer, VHostPolicy, WsConfig, WsConnLimiter,
};
use crate::rpc::api::subscribe::DEFAULT_MAX_SUBSCRIPTIONS as SUBSCRIBE_DEFAULT_MAX_SUBSCRIPTIONS;
use crate::rpc::server::{
    Api, RpcService, ServiceBuilder, DEFAULT_HTTP_TIMEOUTS,
    DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS as RPC_DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN as RPC_DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
};
use crate::zenon::{BoxFuture, Zenon, ZenonConfig, ZenonError};

const PING_REQ: &str = r#"{"jsonrpc":"2.0","id":7,"method":"probe.ping","params":[]}"#;
const MODULES_REQ: &str = r#"{"jsonrpc":"2.0","id":1,"method":"rpc.modules","params":[]}"#;

// ---------------------------------------------------------------------------
// Test services and stubs
// ---------------------------------------------------------------------------

struct ProbeService;

impl RpcService for ProbeService {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("ping", |_ctx, _args| Ok(Value::String("pong".to_owned())));
    }
}

fn probe_apis() -> Vec<Api> {
    vec![Api {
        namespace: "probe".to_owned(),
        version: "1.0".to_owned(),
        service: Arc::new(ProbeService),
        public: true,
    }]
}

struct BlockingProbe {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    completed_normally: Arc<AtomicBool>,
}

impl RpcService for BlockingProbe {
    fn register(&self, builder: &mut ServiceBuilder) {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let completed_normally = Arc::clone(&self.completed_normally);
        builder.method_async("block", move |_ctx, _args| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let completed_normally = Arc::clone(&completed_normally);
            async move {
                entered.notify_one();
                release.notified().await;
                completed_normally.store(true, Ordering::SeqCst);
                Ok(Value::String("released".to_owned()))
            }
        });
    }
}

struct StubP2pServer {
    start_err: Option<String>,
    stopped: AtomicBool,
}

impl StubP2pServer {
    fn ok() -> Arc<Self> {
        Arc::new(Self {
            start_err: None,
            stopped: AtomicBool::new(false),
        })
    }

    fn failing(msg: &str) -> Arc<Self> {
        Arc::new(Self {
            start_err: Some(msg.to_owned()),
            stopped: AtomicBool::new(false),
        })
    }
}

impl P2pServer for StubP2pServer {
    fn start(&self) -> futures::future::BoxFuture<'_, Result<(), P2pError>> {
        let err = self.start_err.clone();
        Box::pin(async move {
            match err {
                Some(msg) => Err(P2pError::other(msg)),
                None => Ok(()),
            }
        })
    }

    fn stop(&self) -> futures::future::BoxFuture<'_, ()> {
        self.stopped.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        Vec::new()
    }

    fn peer_count(&self) -> usize {
        0
    }

    fn add_peer(&self, _node: P2pNode) {}

    fn self_node(&self) -> P2pNode {
        P2pNode::new(
            zenon_p2p::discover::NodeId([0u8; 64]),
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            0,
            0,
        )
    }
}

struct StubZenon {
    start_err: Option<String>,
    stop_err: Option<String>,
    stopped: AtomicBool,
}

impl StubZenon {
    fn new(start_err: Option<&str>, stop_err: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            start_err: start_err.map(ToOwned::to_owned),
            stop_err: stop_err.map(ToOwned::to_owned),
            stopped: AtomicBool::new(false),
        })
    }
}

impl Zenon for StubZenon {
    fn init(&self) -> Result<(), ZenonError> {
        Ok(())
    }

    fn start(&self) -> Result<(), ZenonError> {
        match &self.start_err {
            Some(msg) => Err(ZenonError::Other(msg.clone())),
            None => Ok(()),
        }
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        self.stopped.store(true, Ordering::SeqCst);
        let err = self.stop_err.clone();
        Box::pin(async move {
            match err {
                Some(msg) => Err(ZenonError::Other(msg)),
                None => Ok(()),
            }
        })
    }

    fn chain(&self) -> Arc<dyn Chain> {
        unreachable!("stub zenon chain unused")
    }
    fn consensus(&self) -> Arc<dyn Consensus> {
        unreachable!("stub zenon consensus unused")
    }
    fn verifier(&self) -> Option<Arc<dyn Verifier>> {
        None
    }
    fn protocol(&self) -> Option<Arc<ProtocolManager>> {
        None
    }
    fn producer(&self) -> Option<Arc<dyn PillarManager>> {
        None
    }
    fn config(&self) -> Option<&ZenonConfig> {
        None
    }
    fn broadcaster(&self) -> Arc<dyn Broadcaster> {
        unreachable!("stub zenon broadcaster unused")
    }
    fn supervisor(&self) -> Arc<Supervisor> {
        unreachable!("stub zenon supervisor unused")
    }
    fn params(&self) -> Arc<ProtocolParams> {
        Arc::new(ProtocolParams::default())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn free_port() -> i64 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    i64::from(listener.local_addr().unwrap().port())
}

fn try_lock_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(".lock"))?;
    f.try_lock_exclusive()?;
    Ok(f)
}

fn assert_pong(raw: &[u8]) {
    let val: Value = serde_json::from_slice(raw)
        .unwrap_or_else(|e| panic!("invalid json {:?}: {e}", String::from_utf8_lossy(raw)));
    assert_eq!(val["id"], 7);
    assert!(val["error"].is_null(), "unexpected error: {val}");
    assert_eq!(val["result"], "pong");
}

async fn post_json_rpc(
    addr: &str,
    headers: &[(&str, &str)],
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let mut req = client
        .post(format!("http://{addr}/"))
        .header("content-type", "application/json")
        .body(PING_REQ);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = req.send().await.expect("http POST failed");
    let status = resp.status().as_u16();
    let hdrs = resp.headers().clone();
    let body = resp.bytes().await.unwrap().to_vec();
    (status, hdrs, body)
}

/// Raw HTTP/1.1 POST over TCP (supports custom `Host` header without reqwest rewriting it).
async fn raw_http_post(
    addr: &str,
    host: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let host_val = host.unwrap_or(addr);
    let mut raw = format!(
        "POST / HTTP/1.0\r\nHost: {host_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        PING_REQ.len()
    );
    for (k, v) in extra_headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(PING_REQ);
    stream.write_all(raw.as_bytes()).await.unwrap();

    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf))
        .await
        .expect("read response timeout")
        .unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status_code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status_code, head.to_owned(), body.to_owned())
}

async fn send_keepalive_modules(stream: &mut TcpStream) {
    let raw = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        MODULES_REQ.len(),
        MODULES_REQ
    );
    stream.write_all(raw.as_bytes()).await.unwrap();
}

async fn read_http_status(stream: &mut TcpStream, timeout: Duration) -> Result<u16, &'static str> {
    let mut buf = vec![0u8; 2048];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .map_err(|_| "timeout")?
        .map_err(|_| "io")?;
    if n == 0 {
        return Err("eof");
    }
    let s = String::from_utf8_lossy(&buf[..n]);
    s.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("parse")
}

async fn dial_ws_and_ping(addr: &str, origin: Option<&str>) -> Result<(), String> {
    let mut req = format!("ws://{addr}")
        .into_client_request()
        .map_err(|e| e.to_string())?;
    if let Some(orig) = origin {
        req.headers_mut().insert(
            "Origin",
            HeaderValue::from_str(orig).map_err(|e| e.to_string())?,
        );
    }
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .map_err(|_| "dial timeout".to_owned())?
    .map_err(|e| e.to_string())?;

    ws.send(WsMessage::Text(PING_REQ.into()))
        .await
        .map_err(|e| e.to_string())?;
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .map_err(|_| "read timeout".to_owned())?
        .ok_or_else(|| "eof".to_owned())?
        .map_err(|e| e.to_string())?;
    match reply {
        WsMessage::Text(t) => assert_pong(t.as_bytes()),
        other => return Err(format!("unexpected ws frame: {other:?}")),
    }
    let _ = ws.close(None).await;
    Ok(())
}

async fn dial_ws_keep_open(
    addr: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    Box<tokio_tungstenite::tungstenite::Error>,
> {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
        .await
        .map_err(Box::new)?;
    ws.send(WsMessage::Text(PING_REQ.into()))
        .await
        .map_err(Box::new)?;
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("ws read timeout")
        .expect("ws eof")
        .map_err(Box::new)?;
    if let WsMessage::Text(t) = reply {
        assert_pong(t.as_bytes());
    }
    Ok(ws)
}

fn new_rpc_test_node(rpc_cfg: RPCConfig) -> Arc<Node> {
    let mut cfg = default_node_config();
    cfg.rpc = rpc_cfg;
    Node::new_for_test(cfg, None, None, None, probe_apis())
}

// ---------------------------------------------------------------------------
// 1. endpoint_test.go (setListenAddr: 3 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_set_listen_addr_malformed_brackets() {
    let cases = [
        ("nested IPv6 wildcard", "[[::]]", 35997),
        ("truncated IPv4 wildcard", "[0.0.0.0", 35997),
        ("trailing bracket on IPv4 wildcard", "0.0.0.0]", 35997),
        ("double-nested brackets", "[[]]", 35997),
        ("empty brackets", "[]", 35997),
    ];
    for (name, host, port) in cases {
        let fresh = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
        let err = fresh.set_listen_addr(host, port);
        assert!(
            err.is_err(),
            "{name}: set_listen_addr({host:?}, {port}) unexpectedly succeeded with {:?}",
            fresh.listen_addr()
        );
        // A rejected host must not leave a usable address behind.
        assert!(
            fresh.listen_addr().is_empty(),
            "{name}: set_listen_addr({host:?}, {port}) left endpoint {:?}",
            fresh.listen_addr()
        );
        assert_eq!(
            fresh.configured_port(),
            0,
            "{name}: configured_port should stay 0 after rejected host"
        );
    }
}

#[test]
fn test_set_listen_addr_malformed_host_keeps_previous_endpoint() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 35997).unwrap();
    assert_eq!(h.listen_addr(), "127.0.0.1:35997");

    // Malformed bracketed host must fail without clobbering previous address (`endpoint_test.go:143`).
    assert!(h.set_listen_addr("[]", 35998).is_err());
    assert_eq!(h.listen_addr(), "127.0.0.1:35997");
    assert_eq!(h.configured_port(), 35997);
}

#[test]
fn test_set_listen_addr_join_host_port() {
    for (host, port, want) in [
        ("127.0.0.1", 35997, "127.0.0.1:35997"),
        ("::1", 35997, "[::1]:35997"),
        ("[::1]", 35997, "[::1]:35997"),
        ("::", 35998, "[::]:35998"),
        ("[::]", 35998, "[::]:35998"),
    ] {
        let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
        h.set_listen_addr(host, port).unwrap();
        assert_eq!(h.listen_addr(), want, "host={host:?} port={port}");
        assert_eq!(h.configured_port(), port);
    }
}

// ---------------------------------------------------------------------------
// 2. rpc_subscription_limits_test.go (2 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_rpc_config_default_subscription_limits() {
    let cfg = default_node_config();
    assert_eq!(cfg.rpc.max_subscriptions_per_conn, 64);
    assert_eq!(DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, 64);
    assert_eq!(RPC_DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, 64);

    assert_eq!(cfg.rpc.max_subscriptions, 4096);
    assert_eq!(DEFAULT_MAX_SUBSCRIPTIONS, 4096);
    assert_eq!(SUBSCRIBE_DEFAULT_MAX_SUBSCRIPTIONS, 4096);
}

#[test]
fn test_rpc_servers_take_configured_per_connection_limit() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.enable_rpc(
        &[],
        HttpConfig {
            max_subscriptions_per_conn: 2,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    assert_eq!(
        h.http_handler()
            .unwrap()
            .server()
            .max_subscriptions_per_conn(),
        2
    );

    h.enable_ws(
        &[],
        WsConfig {
            max_subscriptions_per_conn: 3,
            ..WsConfig::default()
        },
    )
    .unwrap();
    assert_eq!(
        h.ws_handler()
            .unwrap()
            .server()
            .max_subscriptions_per_conn(),
        3
    );

    let unset = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    unset.enable_ws(&[], WsConfig::default()).unwrap();
    assert_eq!(
        unset
            .ws_handler()
            .unwrap()
            .server()
            .max_subscriptions_per_conn(),
        RPC_DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
    );
}

// ---------------------------------------------------------------------------
// 3. rpcstack_test.go (11 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_virtual_host_handler_case_sensitivity() {
    let policy = VHostPolicy::new(&["localhost".to_owned()]);
    for (host, want_ok) in [
        ("localhost", true),
        ("LOCALHOST", true),
        ("LocalHost", true),
        ("localhost:35997", true),
        ("LocalHost:35997", true),
        ("evil.example.com", false),
        ("evil.example.com:35997", false),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let res = policy.check(&req);
        assert_eq!(res.is_ok(), want_ok, "host={host:?}");
        if let Err(resp) = res {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
    }
}

#[test]
fn test_virtual_host_handler_ip_literal() {
    let policy = VHostPolicy::new(&["localhost".to_owned()]);
    for (host, want_ok) in [
        ("127.0.0.1", true),
        ("127.0.0.1:35997", true),
        ("::1", true),
        ("[::1]:35997", true),
        ("[::1]", false),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let res = policy.check(&req);
        assert_eq!(res.is_ok(), want_ok, "host={host:?}");
        if let Err(resp) = res {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
    }
}

#[test]
fn test_virtual_host_handler_wildcard() {
    let wild = VHostPolicy::new(&["*".to_owned()]);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::HOST, "anything.example.com")
        .body(Body::empty())
        .unwrap();
    assert!(wild.check(&req).is_ok());
}

#[test]
fn test_virtual_host_handler_empty_host() {
    let policy = VHostPolicy::new(&["localhost".to_owned()]);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .body(Body::empty())
        .unwrap();
    assert!(policy.check(&req).is_ok());
}

#[test]
fn test_ws_remote_ip() {
    assert_eq!(ws_remote_ip("192.168.1.1:8080"), "192.168.1.1");
    assert_eq!(ws_remote_ip("[::1]:8080"), "::1");
    assert_eq!(ws_remote_ip("192.168.1.1"), "192.168.1.1");
    assert_eq!(ws_remote_ip(""), "");
}

#[test]
fn test_ws_conn_limiter_admit_and_release() {
    let l = WsConnLimiter::new(2);
    assert!(l.admit("10.0.0.1"));
    assert!(l.admit("10.0.0.1"));
    assert!(!l.admit("10.0.0.1"));
    assert!(l.admit("10.0.0.2"));
    l.release("10.0.0.1");
    assert!(l.admit("10.0.0.1"));
}

#[test]
fn test_ws_conn_limiter_empty_ip_always_admitted() {
    let l1 = WsConnLimiter::new(1);
    assert!(l1.admit(""));
    assert!(l1.admit(""));
}

#[test]
fn test_ws_conn_limiter_release_deletes_zero_entry() {
    let l1 = WsConnLimiter::new(1);
    assert!(l1.admit("10.0.0.1"));
    l1.release("10.0.0.1");
    assert_eq!(l1.tracked_ips(), 0);
}

#[tokio::test]
async fn test_max_ws_connections_per_ip_refuses_excess() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections_per_ip: 2,
            ..WsConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut c1 = dial_ws_keep_open(&addr).await.unwrap();
    let mut c2 = dial_ws_keep_open(&addr).await.unwrap();

    // Third concurrent WS connection from same loopback IP must be refused with HTTP 429.
    let err = tokio_tungstenite::connect_async(format!("ws://{addr}"))
        .await
        .expect_err("third handshake must be refused");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429 refusal, got {other:?}"),
    }

    let _ = c1.close(None).await;
    drop(c1);
    // Closing one frees the slot for a new connection.
    let mut c3 = dial_ws_keep_open(&addr).await.unwrap();
    let _ = c2.close(None).await;
    let _ = c3.close(None).await;
    drop(c2);
    drop(c3);
    h.stop().await;
}

#[tokio::test]
async fn test_enable_ws_applies_per_ip_limit() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections_per_ip: 1,
            ..WsConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    // First WS handshake succeeds and stays open, holding the single per-IP slot.
    let mut first = dial_ws_keep_open(&addr).await.unwrap();

    // Second handshake from the same loopback IP must be refused with HTTP 429.
    let err = tokio_tungstenite::connect_async(format!("ws://{addr}"))
        .await
        .expect_err("second handshake must be refused");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429 refusal, got {other:?}"),
    }

    let _ = first.close(None).await;
    drop(first);
    h.stop().await;
}

#[tokio::test]
async fn test_max_ws_connections_per_ip_zero_is_noop() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections_per_ip: 0,
            ..WsConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut conns = Vec::new();
    for _ in 0..3 {
        conns.push(dial_ws_keep_open(&addr).await.unwrap());
    }
    drop(conns);
    h.stop().await;
}

// ---------------------------------------------------------------------------
// 4. rpcstack_ws_shutdown_test.go (1 test)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_http_server_stop_closes_websocket_connections() {
    for with_http in [false, true] {
        let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
        h.set_listen_addr("127.0.0.1", 0).unwrap();
        if with_http {
            h.enable_rpc(
                &probe_apis(),
                HttpConfig {
                    modules: vec!["probe".to_owned()],
                    ..HttpConfig::default()
                },
            )
            .unwrap();
        }
        h.enable_ws(
            &probe_apis(),
            WsConfig {
                modules: vec!["probe".to_owned()],
                ..WsConfig::default()
            },
        )
        .unwrap();
        h.start().await.unwrap();

        let mut ws = dial_ws_keep_open(&h.listen_addr()).await.unwrap();
        h.stop().await;

        assert!(!h.ws_allowed());
        assert!(!h.rpc_allowed());

        // An established WS connection must observe close/EOF promptly, never time out.
        let next = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("WS connection stayed open after stop");
        match next {
            None | Some(Ok(WsMessage::Close(_))) | Some(Err(_)) => {}
            Some(Ok(other)) => panic!("unexpected live WS frame after stop: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// 5. rpc_admission_test.go (9 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_rpc_config_default_http_admission_limits() {
    let cfg = default_node_config();
    assert_eq!(cfg.rpc.max_concurrent_http_requests, 256);
    assert_eq!(DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS, 256);
    assert_eq!(RPC_DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS, 256);

    assert_eq!(cfg.rpc.max_http_connections, 1024);
    assert_eq!(DEFAULT_MAX_HTTP_CONNECTIONS, 1024);
}

#[test]
fn test_effective_max_http_connections() {
    assert_eq!(effective_max_http_connections(0), 1024);
    assert_eq!(effective_max_http_connections(-1), 0);
    assert_eq!(effective_max_http_connections(1), 1);
    assert_eq!(effective_max_http_connections(5000), 5000);
}

#[test]
fn test_enable_rpc_takes_configured_request_limit() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.enable_rpc(
        &[],
        HttpConfig {
            max_concurrent_requests: 7,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    assert_eq!(
        h.http_handler()
            .unwrap()
            .server()
            .max_concurrent_http_requests(),
        7
    );

    let unset = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    unset.enable_rpc(&[], HttpConfig::default()).unwrap();
    assert_eq!(
        unset
            .http_handler()
            .unwrap()
            .server()
            .max_concurrent_http_requests(),
        RPC_DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
    );
}

#[tokio::test]
async fn test_http_max_connections_caps_listener() {
    // Cap = 1: idle keep-alive holds the cap.
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &[],
        HttpConfig {
            max_connections: 1,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut first = TcpStream::connect(&addr).await.unwrap();
    send_keepalive_modules(&mut first).await;
    assert_eq!(
        read_http_status(&mut first, Duration::from_secs(3)).await,
        Ok(200)
    );

    // Second connection waits while idle keep-alive holds the sole slot.
    let mut second = TcpStream::connect(&addr).await.unwrap();
    send_keepalive_modules(&mut second).await;
    assert_eq!(
        read_http_status(&mut second, Duration::from_millis(250)).await,
        Err("timeout"),
        "connection beyond cap must not be served while idle keep-alive holds cap"
    );

    drop(first);
    assert_eq!(
        read_http_status(&mut second, Duration::from_secs(3)).await,
        Ok(200)
    );
    drop(second);
    h.stop().await;
}

#[tokio::test]
async fn test_http_max_connections_counts_slow_headers() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &[],
        HttpConfig {
            max_connections: 1,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut slow = TcpStream::connect(&addr).await.unwrap();
    slow.write_all(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();

    let mut second = TcpStream::connect(&addr).await.unwrap();
    send_keepalive_modules(&mut second).await;
    assert_eq!(
        read_http_status(&mut second, Duration::from_millis(250)).await,
        Err("timeout"),
        "slow-header connection must hold listener cap"
    );

    drop(slow);
    assert_eq!(
        read_http_status(&mut second, Duration::from_secs(3)).await,
        Ok(200)
    );
    drop(second);
    h.stop().await;
}

#[tokio::test]
async fn test_http_max_connections_negative_is_uncapped() {
    let uncapped = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    uncapped.set_listen_addr("127.0.0.1", 0).unwrap();
    uncapped
        .enable_rpc(
            &[],
            HttpConfig {
                max_connections: -1,
                ..HttpConfig::default()
            },
        )
        .unwrap();
    uncapped.start().await.unwrap();
    let addr = uncapped.listen_addr();
    let mut conns = Vec::new();
    for _ in 0..3 {
        let mut s = TcpStream::connect(&addr).await.unwrap();
        send_keepalive_modules(&mut s).await;
        assert_eq!(
            read_http_status(&mut s, Duration::from_secs(3)).await,
            Ok(200)
        );
        conns.push(s);
    }
    drop(conns);
    uncapped.stop().await;
}

#[tokio::test]
async fn test_http_max_connections_zero_selects_default() {
    let def = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    def.set_default_max_http_connections(1);
    def.set_listen_addr("127.0.0.1", 0).unwrap();
    def.enable_rpc(
        &[],
        HttpConfig {
            max_connections: 0,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    def.start().await.unwrap();
    assert_eq!(def.max_conns(), 1);
    let addr2 = def.listen_addr();

    let mut s1 = TcpStream::connect(&addr2).await.unwrap();
    s1.write_all(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    let mut s2 = TcpStream::connect(&addr2).await.unwrap();
    send_keepalive_modules(&mut s2).await;
    assert_eq!(
        read_http_status(&mut s2, Duration::from_millis(250)).await,
        Err("timeout")
    );
    drop(s1);
    assert_eq!(
        read_http_status(&mut s2, Duration::from_secs(3)).await,
        Ok(200)
    );
    drop(s2);
    def.stop().await;
}

#[tokio::test]
async fn test_http_admission_covers_gzip_close() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.enable_rpc(
        &[],
        HttpConfig {
            max_concurrent_requests: 1,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    let handler = h.http_handler().unwrap();

    let make_req = |gzip: bool| {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::HOST, "127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json");
        if gzip {
            b = b.header(header::ACCEPT_ENCODING, "gzip");
        }
        b.body(Body::from(MODULES_REQ)).unwrap()
    };

    // Start a gzipped request and read ONLY the first chunk (10-byte gzip header), pausing
    // before the compressed body + gzip footer chunk is consumed.
    let resp = handler.serve(make_req(true)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    let mut body_stream = resp.into_body().into_data_stream();
    let first_chunk = body_stream
        .next()
        .await
        .expect("gzip header chunk")
        .unwrap();
    assert_eq!(
        first_chunk.len(),
        10,
        "first chunk should be RFC 1952 gzip header"
    );

    // While the gzip tail has not finished streaming, the single admission slot MUST still be held.
    let refused = handler.serve(make_req(false)).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    let refused_bytes = axum::body::to_bytes(refused.into_body(), usize::MAX)
        .await
        .unwrap();
    let refused_text = String::from_utf8_lossy(&refused_bytes);
    assert!(
        refused_text.contains("-32005"),
        "expected -32005 overload body, got {refused_text:?}"
    );

    // Finish reading the gzip tail + EOF.
    let mut all_gzip = first_chunk.to_vec();
    while let Some(chunk) = body_stream.next().await {
        all_gzip.extend_from_slice(&chunk.unwrap());
    }
    drop(body_stream);

    // Verify the gzip output decompresses cleanly to valid JSON.
    let mut decoder = GzDecoder::new(&all_gzip[..]);
    let mut decoded = String::new();
    decoder.read_to_string(&mut decoded).unwrap();
    assert!(decoded.contains("\"rpc\""), "decoded gzip body: {decoded}");

    // Slot is now free: next request returns 200 OK.
    let ok = handler.serve(make_req(false)).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let _ = axum::body::to_bytes(ok.into_body(), usize::MAX)
        .await
        .unwrap();
    h.stop().await;
}

#[tokio::test]
async fn test_http_admission_refusal_applies_cors() {
    const ALLOWED: &str = "https://allowed.example";
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.enable_rpc(
        &[],
        HttpConfig {
            max_concurrent_requests: 1,
            cors_allowed_origins: vec![ALLOWED.to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    let handler = h.http_handler().unwrap();

    // Hold the single slot with an in-flight streaming request body.
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let stream = tokio_stream_from_mpsc(rx);
    let held_req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::HOST, "127.0.0.1")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ALLOWED)
        .body(Body::from_stream(stream))
        .unwrap();

    let h_clone = handler.clone();
    let held_task = tokio::spawn(async move { h_clone.serve(held_req).await });

    // Send first fragment; once the channel drains it, the handler is holding the slot.
    tx.send(Ok(Bytes::from_static(br#"{"jsonrpc":"2.0","#)))
        .await
        .unwrap();
    for _ in 0..50 {
        if handler.server().http_requests_in_flight() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(handler.server().http_requests_in_flight(), 1);

    let send = |method: Method, origin: &str, preflight: bool| {
        let mut b = Request::builder()
            .method(method)
            .uri("/")
            .header(header::HOST, "127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, origin);
        if preflight {
            b = b.header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST");
        }
        b.body(Body::from(MODULES_REQ)).unwrap()
    };

    // Allowed origin refusal: 503 + -32005 + ACAO + Connection: close.
    let r1 = handler.serve(send(Method::POST, ALLOWED, false)).await;
    assert_eq!(r1.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        r1.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some(ALLOWED)
    );
    assert_eq!(
        r1.headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok()),
        Some("close")
    );
    let b1 = axum::body::to_bytes(r1.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&b1).contains("-32005"));

    // Preflight OPTIONS while saturated: answered by CORS policy with 2xx + ACAO.
    let r2 = handler.serve(send(Method::OPTIONS, ALLOWED, true)).await;
    assert!(r2.status().is_success());
    assert_eq!(
        r2.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some(ALLOWED)
    );

    // Disallowed origin refusal: 503 + -32005 + NO ACAO.
    let r3 = handler
        .serve(send(Method::POST, "https://other.example", false))
        .await;
    assert_eq!(r3.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(r3
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none());
    let b3 = axum::body::to_bytes(r3.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&b3).contains("-32005"));

    // Finish held request body and verify 200 OK + ACAO.
    tx.send(Ok(Bytes::from_static(
        br#""id":1,"method":"rpc.modules","params":[]}"#,
    )))
    .await
    .unwrap();
    drop(tx);
    let held_resp = held_task.await.unwrap();
    assert_eq!(held_resp.status(), StatusCode::OK);
    assert_eq!(
        held_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some(ALLOWED)
    );
    let _ = axum::body::to_bytes(held_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    h.stop().await;
}

fn tokio_stream_from_mpsc(
    mut rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> {
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

// ---------------------------------------------------------------------------
// 6. rpc_ws_connection_cap_test.go (9 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_rpc_config_default_ws_connection_limits() {
    let cfg = default_node_config();
    assert_eq!(cfg.rpc.max_ws_connections, 1024);
    assert_eq!(DEFAULT_MAX_WS_CONNECTIONS, 1024);
    assert_eq!(cfg.rpc.max_ws_connections_per_ip, 0);
}

#[test]
fn test_effective_max_ws_connections() {
    assert_eq!(effective_max_ws_connections(0), 1024);
    assert_eq!(effective_max_ws_connections(-1), 0);
    assert_eq!(effective_max_ws_connections(1), 1);
    assert_eq!(effective_max_ws_connections(5000), 5000);
}

#[test]
fn test_rpc_config_json_max_ws_connections() {
    for (file, want, want_eff) in [
        (
            r#"{"RPC":{"WSHost":"0.0.0.0","MaxHTTPConnections":2048}}"#,
            1024,
            1024,
        ),
        (
            r#"{"RPC":{"WSHost":"0.0.0.0","MaxWSConnections":0}}"#,
            0,
            1024,
        ),
        (
            r#"{"RPC":{"WSHost":"0.0.0.0","MaxWSConnections":50}}"#,
            50,
            50,
        ),
        (
            r#"{"RPC":{"WSHost":"0.0.0.0","MaxWSConnections":-1}}"#,
            -1,
            0,
        ),
    ] {
        let mut c = default_node_config();
        c.apply_json_overlay(file.as_bytes()).unwrap();
        assert_eq!(c.rpc.max_ws_connections, want);
        assert_eq!(
            effective_max_ws_connections(c.rpc.max_ws_connections),
            want_eff
        );
        assert_eq!(c.rpc.max_ws_connections_per_ip, 0);

        let encoded = serde_json::to_vec(&c.rpc).unwrap();
        let decoded: RPCConfig = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, c.rpc);
    }
}

#[tokio::test]
async fn test_ws_max_connections_caps_dedicated_listener() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections: 1,
            ..WsConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    assert_eq!(h.max_conns(), 1);
    let addr = h.listen_addr();

    let first = dial_ws_keep_open(&addr).await.unwrap();
    let addr_bg = addr.clone();
    let mut second_task = tokio::spawn(async move { dial_ws_keep_open(&addr_bg).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut second_task)
            .await
            .is_err(),
        "second WS handshake must stay pending while cap is held"
    );
    drop(first);
    let second = tokio::time::timeout(Duration::from_secs(3), second_task)
        .await
        .expect("second WS must connect once first closes")
        .unwrap()
        .unwrap();
    drop(second);
    h.stop().await;
}

#[tokio::test]
async fn test_ws_max_connections_counts_connections_before_upgrade() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections: 1,
            ..WsConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut slow = TcpStream::connect(&addr).await.unwrap();
    slow.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    let addr_bg2 = addr.clone();
    let mut third_task = tokio::spawn(async move { dial_ws_keep_open(&addr_bg2).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut third_task)
            .await
            .is_err()
    );
    drop(slow);
    let third = tokio::time::timeout(Duration::from_secs(3), third_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(third);
    h.stop().await;
}

#[tokio::test]
async fn test_ws_max_connections_zero_selects_default() {
    let def = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    def.set_default_max_ws_connections(1);
    def.set_listen_addr("127.0.0.1", 0).unwrap();
    def.enable_ws(
        &probe_apis(),
        WsConfig {
            modules: vec!["probe".to_owned()],
            max_connections: 0,
            ..WsConfig::default()
        },
    )
    .unwrap();
    def.start().await.unwrap();
    assert_eq!(def.max_conns(), 1);
    def.stop().await;
}

#[tokio::test]
async fn test_ws_max_connections_negative_is_uncapped() {
    let uncapped = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    uncapped.set_default_max_ws_connections(1);
    uncapped.set_listen_addr("127.0.0.1", 0).unwrap();
    uncapped
        .enable_ws(
            &probe_apis(),
            WsConfig {
                modules: vec!["probe".to_owned()],
                max_connections: -1,
                ..WsConfig::default()
            },
        )
        .unwrap();
    uncapped.start().await.unwrap();
    assert_eq!(uncapped.max_conns(), 0);
    let mut open_ws = Vec::new();
    for _ in 0..3 {
        open_ws.push(dial_ws_keep_open(&uncapped.listen_addr()).await.unwrap());
    }
    drop(open_ws);
    uncapped.stop().await;
}

#[tokio::test]
async fn test_ws_max_connections_shared_port_keeps_http_cap() {
    for (http_cap, ws_cap, want) in [(2, 1, 2), (1, 5, 1), (0, 1, 1024)] {
        let shared = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
        shared.set_listen_addr("127.0.0.1", 0).unwrap();
        shared
            .enable_rpc(
                &probe_apis(),
                HttpConfig {
                    modules: vec!["probe".to_owned()],
                    max_connections: http_cap,
                    ..HttpConfig::default()
                },
            )
            .unwrap();
        shared
            .enable_ws(
                &probe_apis(),
                WsConfig {
                    modules: vec!["probe".to_owned()],
                    max_connections: ws_cap,
                    ..WsConfig::default()
                },
            )
            .unwrap();
        shared.start().await.unwrap();
        assert_eq!(shared.max_conns(), want);
        shared.stop().await;
    }
}

#[tokio::test]
async fn test_start_rpc_applies_ws_connection_cap() {
    // Explicit distinct listeners.
    let ws_port = free_port().await;
    let n = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: 0,
        ws_host: "127.0.0.1".to_owned(),
        ws_port,
        max_http_connections: 9,
        max_ws_connections: 7,
        ..default_node_config().rpc
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    assert_eq!(n.http.max_conns(), 9);
    assert_eq!(n.ws.max_conns(), 7);
    n.stop_rpc().await;

    // Shared port takes HTTP cap.
    let shared = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: 0,
        ws_host: "127.0.0.1".to_owned(),
        ws_port: 0,
        max_http_connections: 9,
        max_ws_connections: 7,
        ..default_node_config().rpc
    });
    shared.start_rpc(&probe_apis()).await.unwrap();
    assert!(shared.http.ws_allowed());
    assert_eq!(shared.http.max_conns(), 9);
    shared.stop_rpc().await;

    // WS without HTTP takes WS cap.
    let ws_only = new_rpc_test_node(RPCConfig {
        enable_http: false,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: 0,
        ws_host: "127.0.0.1".to_owned(),
        ws_port: 0,
        max_http_connections: 9,
        max_ws_connections: 7,
        ..default_node_config().rpc
    });
    ws_only.start_rpc(&probe_apis()).await.unwrap();
    assert!(ws_only.ws.ws_allowed());
    assert_eq!(ws_only.ws.max_conns(), 7);
    ws_only.stop_rpc().await;
}

// ---------------------------------------------------------------------------
// 7. rpc_test.go (10 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_start_rpc_honors_enable_flags() {
    for (enable_http, enable_ws) in [(false, false), (true, false), (false, true), (true, true)] {
        let n = new_rpc_test_node(RPCConfig {
            enable_http,
            enable_ws,
            http_host: "127.0.0.1".to_owned(),
            http_port: 0,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: 0,
            ..default_node_config().rpc
        });
        n.start_rpc(&probe_apis()).await.unwrap();

        match (enable_http, enable_ws) {
            (true, true) => {
                let addr = n.http.listen_addr();
                let (st, _, body) = post_json_rpc(&addr, &[]).await;
                assert_eq!(st, 200);
                assert_pong(&body);
                dial_ws_and_ping(&addr, None).await.unwrap();
                assert!(n.ws.listen_addr().is_empty());
            }
            (true, false) => {
                let addr = n.http.listen_addr();
                let (st, _, body) = post_json_rpc(&addr, &[]).await;
                assert_eq!(st, 200);
                assert_pong(&body);
                assert!(dial_ws_and_ping(&addr, None).await.is_err());
                assert!(n.ws.listen_addr().is_empty());
            }
            (false, true) => {
                let addr = n.ws.listen_addr();
                dial_ws_and_ping(&addr, None).await.unwrap();
                let (st, _, _) = post_json_rpc(&addr, &[]).await;
                assert_eq!(st, 404);
                assert!(n.http.listen_addr().is_empty());
            }
            (false, false) => {
                assert!(n.http.listen_addr().is_empty());
                assert!(n.ws.listen_addr().is_empty());
            }
        }
        n.stop_rpc().await;
    }
}

#[tokio::test]
async fn test_start_rpc_empty_host_is_not_reported_as_disabled() {
    let n = new_rpc_test_node(RPCConfig {
        enable_http: false,
        http_host: String::new(),
        http_port: 0,
        enable_ws: false,
        ws_host: String::new(),
        ws_port: 0,
        ..default_node_config().rpc
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    assert!(n.http.listen_addr().is_empty());
    assert!(n.ws.listen_addr().is_empty());
    assert!(n.rpc_exposure_warnings().is_empty());
    n.stop_rpc().await;
}

#[tokio::test]
async fn test_start_rpc_separate_ports() {
    let ws_port = free_port().await;
    let n = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: 0,
        ws_host: "127.0.0.1".to_owned(),
        ws_port,
        ..default_node_config().rpc
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    let http_addr = n.http.listen_addr();
    let ws_addr = n.ws.listen_addr();
    assert_ne!(http_addr, ws_addr);

    let (st, _, body) = post_json_rpc(&http_addr, &[]).await;
    assert_eq!(st, 200);
    assert_pong(&body);
    assert!(dial_ws_and_ping(&http_addr, None).await.is_err());

    dial_ws_and_ping(&ws_addr, None).await.unwrap();
    let (st2, _, _) = post_json_rpc(&ws_addr, &[]).await;
    assert_eq!(st2, 404);
    n.stop_rpc().await;
}

fn is_addr_in_use_err(err: Option<&std::io::Error>) -> bool {
    matches!(err, Some(e) if e.kind() == std::io::ErrorKind::AddrInUse)
}

#[test]
fn test_is_addr_in_use() {
    let in_use = std::io::Error::from(std::io::ErrorKind::AddrInUse);
    let perm = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let other = std::io::Error::other("HTTP server already running");
    assert!(is_addr_in_use_err(Some(&in_use)));
    assert!(!is_addr_in_use_err(Some(&perm)));
    assert!(!is_addr_in_use_err(Some(&other)));
    assert!(!is_addr_in_use_err(None));
}

#[tokio::test]
async fn test_start_rpc_test_node_retries_taken_port() {
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let held_port = i64::from(held.local_addr().unwrap().port());
    let held_addr = held.local_addr().unwrap().to_string();

    let mut attempts = 0usize;
    let node = loop {
        attempts += 1;
        let port = if attempts == 1 { held_port } else { 0 };
        let n = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: "127.0.0.1".to_owned(),
            http_port: port,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: port,
            ..default_node_config().rpc
        });
        match n.start_rpc(&probe_apis()).await {
            Ok(()) => break n,
            Err(_) if attempts == 1 => {
                n.stop_rpc().await;
                continue;
            }
            Err(err) => panic!("unexpected start_rpc failure on attempt {attempts}: {err}"),
        }
    };
    assert_eq!(attempts, 2);
    let addr = node.http.listen_addr();
    assert_ne!(addr, held_addr);
    let (st, _, body) = post_json_rpc(&addr, &[]).await;
    assert_eq!(st, 200);
    assert_pong(&body);
    dial_ws_and_ping(&addr, None).await.unwrap();
    node.stop_rpc().await;
    drop(held);
}

#[tokio::test]
async fn test_start_rpc_shared_non_zero_port() {
    let port = free_port().await;
    let n = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: port,
        ws_host: "127.0.0.1".to_owned(),
        ws_port: port,
        ..default_node_config().rpc
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    let addr = n.http.listen_addr();
    assert_eq!(addr, format!("127.0.0.1:{port}"));
    let (st, _, body) = post_json_rpc(&addr, &[]).await;
    assert_eq!(st, 200);
    assert_pong(&body);
    dial_ws_and_ping(&addr, None).await.unwrap();
    assert!(n.ws.listen_addr().is_empty());
    n.stop_rpc().await;
}

#[tokio::test]
async fn test_start_rpc_empty_host_stays_disabled() {
    for (http_host, ws_host) in [("", ""), ("127.0.0.1", ""), ("", "127.0.0.1")] {
        let n = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: http_host.to_owned(),
            http_port: 0,
            ws_host: ws_host.to_owned(),
            ws_port: 0,
            ..default_node_config().rpc
        });
        n.start_rpc(&probe_apis()).await.unwrap();
        if http_host.is_empty() {
            assert!(n.http.listen_addr().is_empty());
        } else {
            let (st, _, body) = post_json_rpc(&n.http.listen_addr(), &[]).await;
            assert_eq!(st, 200);
            assert_pong(&body);
        }
        if ws_host.is_empty() {
            assert!(n.ws.listen_addr().is_empty());
        } else {
            dial_ws_and_ping(&n.ws.listen_addr(), None).await.unwrap();
        }
        n.stop_rpc().await;
    }
}

#[tokio::test]
async fn test_disabled_protocol_leaves_port_free() {
    for (enable_http, enable_ws) in [(false, false), (true, false), (false, true)] {
        let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let held_port = i64::from(held.local_addr().unwrap().port());
        let n = new_rpc_test_node(RPCConfig {
            enable_http,
            enable_ws,
            http_host: "127.0.0.1".to_owned(),
            http_port: if enable_http { 0 } else { held_port },
            ws_host: "127.0.0.1".to_owned(),
            ws_port: if enable_ws { 0 } else { held_port },
            ..default_node_config().rpc
        });
        n.start_rpc(&probe_apis()).await.unwrap();
        if enable_http {
            let (st, _, body) = post_json_rpc(&n.http.listen_addr(), &[]).await;
            assert_eq!(st, 200);
            assert_pong(&body);
        } else {
            assert!(n.http.listen_addr().is_empty());
        }
        if enable_ws {
            dial_ws_and_ping(&n.ws.listen_addr(), None).await.unwrap();
        } else {
            assert!(n.ws.listen_addr().is_empty());
        }
        n.stop_rpc().await;
        drop(held);
    }
}

#[tokio::test]
async fn test_start_rpc_shared_port_host_mismatch() {
    // 1. both enabled, shared port, different hosts is rejected
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: "127.0.0.1".to_owned(),
            http_port: p,
            ws_host: "0.0.0.0".to_owned(),
            ws_port: p,
            ..default_node_config().rpc
        });
        let err = node.start_rpc(&probe_apis()).await.unwrap_err();
        assert!(err.to_string().contains("share port"), "err={err}");
        node.stop_rpc().await;
    }

    // 2. mismatch is rejected whichever side is wildcard
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: "0.0.0.0".to_owned(),
            http_port: p,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: p,
            ..default_node_config().rpc
        });
        let err = node.start_rpc(&probe_apis()).await.unwrap_err();
        assert!(err.to_string().contains("share port"), "err={err}");
        node.stop_rpc().await;
    }

    // 3. both enabled, shared port, same host is accepted
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: "127.0.0.1".to_owned(),
            http_port: p,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: p,
            ..default_node_config().rpc
        });
        assert!(node.start_rpc(&probe_apis()).await.is_ok());
        node.stop_rpc().await;
    }

    // 4. both enabled, separate ports, different hosts is accepted
    {
        let p1 = free_port().await;
        let p2 = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: "127.0.0.1".to_owned(),
            http_port: p1,
            ws_host: "0.0.0.0".to_owned(),
            ws_port: p2,
            ..default_node_config().rpc
        });
        assert!(node.start_rpc(&probe_apis()).await.is_ok());
        node.stop_rpc().await;
    }

    // 5. HTTP disabled by flag, conflicting host is not a conflict
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: false,
            enable_ws: true,
            http_host: "0.0.0.0".to_owned(),
            http_port: p,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: p,
            ..default_node_config().rpc
        });
        assert!(node.start_rpc(&probe_apis()).await.is_ok());
        node.stop_rpc().await;
    }

    // 6. WS-only with empty HTTP host is accepted
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: String::new(),
            http_port: 0,
            ws_host: "127.0.0.1".to_owned(),
            ws_port: p,
            ..default_node_config().rpc
        });
        assert!(node.start_rpc(&probe_apis()).await.is_ok());
        node.stop_rpc().await;
    }
}

#[test]
fn test_ws_server_for_port() {
    let node = new_rpc_test_node(default_node_config().rpc);
    node.http.set_listen_addr("127.0.0.1", 35997).unwrap();
    assert!(Arc::ptr_eq(
        &node.ws_server_for_port(true, 35997),
        &node.http
    ));
    assert!(Arc::ptr_eq(&node.ws_server_for_port(true, 35998), &node.ws));
    assert!(Arc::ptr_eq(
        &node.ws_server_for_port(false, 35997),
        &node.ws
    ));
    assert!(Arc::ptr_eq(
        &node.ws_server_for_port(false, 35998),
        &node.ws
    ));
}

// ---------------------------------------------------------------------------
// 8. rpc_defaults_test.go (4 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_default_rpc_config_is_local_only() {
    let cfg = default_node_config().rpc;
    assert!(cfg.http_host.parse::<IpAddr>().unwrap().is_loopback());
    assert!(cfg.ws_host.parse::<IpAddr>().unwrap().is_loopback());
    assert!(cfg.enable_http && cfg.enable_ws);
    assert!(cfg.http_cors.is_empty());
    assert!(cfg.ws_origins.is_empty());
    assert_eq!(cfg.http_virtual_hosts, vec!["localhost".to_owned()]);
}

#[tokio::test]
async fn test_default_rpc_serves_local_clients_only() {
    let cfg = default_node_config().rpc;
    let n = new_rpc_test_node(RPCConfig {
        http_port: 0,
        ws_port: 0,
        ..cfg
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    let addr = n.http.listen_addr();

    // Allowed hosts.
    for host in ["localhost", "localhost:35997", "127.0.0.1:35997"] {
        let (st, _, body) = raw_http_post(&addr, Some(host), &[]).await;
        assert_eq!(st, 200, "host={host}");
        assert_pong(body.as_bytes());
    }
    // Disallowed hosts -> 403.
    for host in ["node.example", "node.example:35997"] {
        let (st, _, _) = raw_http_post(&addr, Some(host), &[]).await;
        assert_eq!(st, 403, "host={host}");
    }
    // No CORS granted under defaults.
    for origin in [
        "https://site.example",
        "http://localhost:3000",
        "http://localhost",
    ] {
        let (st, hdrs, body) = post_json_rpc(&addr, &[("Origin", origin)]).await;
        assert_eq!(st, 200);
        assert!(hdrs.get("access-control-allow-origin").is_none());
        assert_pong(&body);
    }

    assert!(n.rpc_exposure_warnings().is_empty());
    n.stop_rpc().await;
}

#[tokio::test]
async fn test_default_ws_origin_policy() {
    let cfg = default_node_config().rpc;
    let n = new_rpc_test_node(RPCConfig {
        http_port: 0,
        ws_port: 0,
        ..cfg
    });
    n.start_rpc(&probe_apis()).await.unwrap();
    let addr = n.http.listen_addr();

    let cases = [
        (None, true),
        (Some(""), false),
        (Some("http://localhost"), true),
        (Some("http://localhost:3000"), true),
        (Some("HTTP://LocalHost:3000"), true),
        (Some("http://127.0.0.1"), false),
        (Some("https://localhost"), false),
        (Some("http://localhost.example"), false),
        (Some("https://site.example"), false),
        (Some("null"), false),
    ];
    for (origin, allowed) in cases {
        let res = dial_ws_and_ping(&addr, origin).await;
        assert_eq!(res.is_ok(), allowed, "origin={origin:?} res={res:?}");
    }
    n.stop_rpc().await;
}

#[tokio::test]
async fn test_rpc_exposure_warning() {
    #[derive(Default, Debug, PartialEq, Eq)]
    struct WantWarnings {
        http_bind: usize,
        http_origin: usize,
        http_open_origin: usize,
        http_vhost: usize,
        ws_bind: usize,
        ws_origin: usize,
        ws_open_origin: usize,
    }

    const HTTP_BIND_MSG: &str = "HTTP-RPC listens on a non-loopback address";
    const HTTP_ORIGIN_MSG: &str = "HTTP-RPC accepts any browser origin";
    const HTTP_OPEN_ORIGIN_MSG: &str =
        "HTTP-RPC accepts browser origins on every host a wildcard CORS pattern matches";
    const HTTP_VHOST_MSG: &str = "HTTP-RPC answers any Host header";
    const WS_BIND_MSG: &str = "WS-RPC listens on a non-loopback address";
    const WS_ORIGIN_MSG: &str = "WS-RPC accepts any browser origin";
    const WS_OPEN_ORIGIN_MSG: &str =
        "WS-RPC accepts browser origins on any host: the origin rule names no host";

    fn count(ws: &[RpcExposureWarning], substr: &str) -> usize {
        ws.iter().filter(|w| w.msg.contains(substr)).count()
    }

    fn require_warnings(name: &str, recs: &[RpcExposureWarning], want: &WantWarnings) {
        let got = WantWarnings {
            http_bind: count(recs, HTTP_BIND_MSG),
            http_origin: count(recs, HTTP_ORIGIN_MSG),
            http_open_origin: count(recs, HTTP_OPEN_ORIGIN_MSG),
            http_vhost: count(recs, HTTP_VHOST_MSG),
            ws_bind: count(recs, WS_BIND_MSG),
            ws_origin: count(recs, WS_ORIGIN_MSG),
            ws_open_origin: count(recs, WS_OPEN_ORIGIN_MSG),
        };
        assert_eq!(got, *want, "{name}: recs={recs:?}");
        let total = want.http_bind
            + want.http_origin
            + want.http_open_origin
            + want.http_vhost
            + want.ws_bind
            + want.ws_origin
            + want.ws_open_origin;
        assert_eq!(
            recs.len(),
            total,
            "{name}: unexpected extra warnings {recs:?}"
        );
    }

    async fn start_layout_node(shared: bool, mutate: impl FnOnce(&mut RPCConfig)) -> Arc<Node> {
        let mut cfg = default_node_config().rpc;
        cfg.http_port = 0;
        cfg.ws_port = if shared { 0 } else { free_port().await };
        mutate(&mut cfg);
        let n = new_rpc_test_node(cfg);
        n.start_rpc(&probe_apis()).await.unwrap();
        n
    }

    type Mutator = Box<dyn Fn(&mut RPCConfig)>;
    let cases: Vec<(&str, Mutator, WantWarnings, bool)> = vec![
        (
            "defaults are silent",
            Box::new(|_| {}),
            WantWarnings::default(),
            false,
        ),
        (
            "non-loopback binds warn per protocol",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.ws_host = "0.0.0.0".into();
            }),
            WantWarnings {
                http_bind: 1,
                ws_bind: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "wildcard origins warn per protocol on a loopback bind",
            Box::new(|c| {
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings {
                http_origin: 1,
                ws_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "non-loopback binds with wildcard origins warn for both",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.ws_host = "0.0.0.0".into();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings {
                http_bind: 1,
                http_origin: 1,
                ws_bind: 1,
                ws_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "explicit origin lists on a non-loopback bind warn for the bind only",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.ws_host = "0.0.0.0".into();
                c.http_cors = vec!["https://wallet.example".into()];
                c.ws_origins = vec!["https://wallet.example".into()];
            }),
            WantWarnings {
                http_bind: 1,
                ws_bind: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "a wildcard on one protocol warns for that protocol only",
            Box::new(|c| {
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["https://wallet.example".into()];
            }),
            WantWarnings {
                http_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "HTTP only",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.ws_host.clear();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings {
                http_bind: 1,
                http_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "WS only",
            Box::new(|c| {
                c.http_host.clear();
                c.ws_host = "0.0.0.0".into();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings {
                ws_bind: 1,
                ws_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "protocols without a listener do not warn",
            Box::new(|c| {
                c.http_host.clear();
                c.ws_host.clear();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings::default(),
            false,
        ),
        (
            "a non-loopback HTTP bind beside a loopback WS bind warns for HTTP only",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
            }),
            WantWarnings {
                http_bind: 1,
                http_origin: 1,
                ws_origin: 1,
                ..Default::default()
            },
            true,
        ),
        (
            "a non-loopback WS bind beside a loopback HTTP bind warns for WS only",
            Box::new(|c| {
                c.ws_host = "0.0.0.0".into();
            }),
            WantWarnings {
                ws_bind: 1,
                ..Default::default()
            },
            true,
        ),
        (
            "a wildcard virtual-host list warns on a loopback bind",
            Box::new(|c| {
                c.http_virtual_hosts = vec!["*".into()];
            }),
            WantWarnings {
                http_vhost: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "a wildcard virtual-host list warns once beside the other wildcards",
            Box::new(|c| {
                c.http_host = "0.0.0.0".into();
                c.ws_host = "0.0.0.0".into();
                c.http_cors = vec!["*".into()];
                c.ws_origins = vec!["*".into()];
                c.http_virtual_hosts = vec!["*".into()];
            }),
            WantWarnings {
                http_bind: 1,
                http_origin: 1,
                http_vhost: 1,
                ws_bind: 1,
                ws_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "a wildcard beside an explicit virtual host still warns once",
            Box::new(|c| {
                c.http_virtual_hosts = vec!["localhost".into(), "*".into()];
            }),
            WantWarnings {
                http_vhost: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "an explicit virtual-host list does not warn",
            Box::new(|c| {
                c.http_virtual_hosts = vec!["localhost".into(), "node.example".into()];
            }),
            WantWarnings::default(),
            false,
        ),
        (
            "a wildcard virtual-host list does not warn when HTTP is off",
            Box::new(|c| {
                c.http_host.clear();
                c.http_virtual_hosts = vec!["*".into()];
            }),
            WantWarnings::default(),
            false,
        ),
        (
            "a CORS pattern with an open host and a WS rule without a host warn per protocol",
            Box::new(|c| {
                c.http_cors = vec!["http://*".into()];
                c.ws_origins = vec!["http://".into()];
            }),
            WantWarnings {
                http_open_origin: 1,
                ws_open_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "open rules beside named ones still warn once per protocol",
            Box::new(|c| {
                c.http_cors = vec![
                    "https://wallet.example".into(),
                    "http://*".into(),
                    "https://*:8545".into(),
                ];
                c.ws_origins = vec![
                    "https://wallet.example".into(),
                    "https://".into(),
                    "http://:8546".into(),
                ];
            }),
            WantWarnings {
                http_open_origin: 1,
                ws_open_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "a bare wildcard is reported as such even beside an open pattern",
            Box::new(|c| {
                c.http_cors = vec!["http://*".into(), "*".into()];
                c.ws_origins = vec!["http://".into(), "*".into()];
            }),
            WantWarnings {
                http_origin: 1,
                ws_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "a subdomain CORS pattern warns, host-bearing WS rules do not",
            Box::new(|c| {
                c.http_cors = vec!["https://*.wallet.example".into()];
                c.ws_origins = vec![
                    "https://wallet.example".into(),
                    "wallet.example".into(),
                    "http://localhost:8546".into(),
                ];
            }),
            WantWarnings {
                http_open_origin: 1,
                ..Default::default()
            },
            false,
        ),
        (
            "CORS wildcards confined to the scheme or the port do not warn",
            Box::new(|c| {
                c.http_cors = vec![
                    "*://wallet.example".into(),
                    "http://wallet.example:*".into(),
                ];
            }),
            WantWarnings::default(),
            false,
        ),
    ];

    fn require_warning_endpoint(recs: &[RpcExposureWarning], substr: &str, addr: &str) {
        let found = recs
            .iter()
            .find(|r| r.msg.contains(substr))
            .unwrap_or_else(|| panic!("no warning containing {substr:?} in {recs:?}"));
        assert_eq!(
            found.key, "endpoint",
            "{:?} key = {:?}, want \"endpoint\"",
            found.msg, found.key
        );
        assert_eq!(
            found.val, addr,
            "{:?} names endpoint {:?}, want {:?}",
            found.msg, found.val, addr
        );
    }

    fn require_bind_endpoints(n: &Node, recs: &[RpcExposureWarning]) {
        for server in [&n.http, &n.ws] {
            let Some(addr) = server.exposure().addr else {
                continue;
            };
            if addr.ip().is_loopback() {
                continue;
            }
            let addr_str = addr.to_string();
            if server.rpc_allowed() {
                require_warning_endpoint(recs, HTTP_BIND_MSG, &addr_str);
            }
            if server.ws_allowed() {
                require_warning_endpoint(recs, WS_BIND_MSG, &addr_str);
            }
        }
    }

    for shared in [true, false] {
        let layout_name = if shared { "shared" } else { "distinct" };
        for (name, mutate, want, distinct_only) in &cases {
            if *distinct_only && shared {
                continue;
            }
            let n = start_layout_node(shared, |c| mutate(c)).await;
            let recs = n.rpc_exposure_warning_records();
            require_warnings(&format!("{layout_name}/{name}"), &recs, want);
            require_bind_endpoints(&n, &recs);
            n.stop_rpc().await;
        }
    }

    // Subtest 1: distinct listeners are each named by their own warning.
    {
        let n = start_layout_node(false, |c| {
            c.http_host = "0.0.0.0".into();
            c.ws_host = "0.0.0.0".into();
        })
        .await;
        let recs = n.rpc_exposure_warning_records();
        require_warnings(
            "distinct listeners",
            &recs,
            &WantWarnings {
                http_bind: 1,
                ws_bind: 1,
                ..Default::default()
            },
        );
        assert_ne!(n.http.listen_addr(), n.ws.listen_addr());
        assert!(recs
            .iter()
            .any(|r| r.msg.contains(HTTP_BIND_MSG) && r.val == n.http.listen_addr()));
        assert!(recs
            .iter()
            .any(|r| r.msg.contains(WS_BIND_MSG) && r.val == n.ws.listen_addr()));
        n.stop_rpc().await;
    }

    // Subtest 2: a shared listener is named by both warnings.
    {
        let n = start_layout_node(true, |c| {
            c.http_host = "0.0.0.0".into();
            c.ws_host = "0.0.0.0".into();
        })
        .await;
        let recs = n.rpc_exposure_warning_records();
        require_warnings(
            "shared listener",
            &recs,
            &WantWarnings {
                http_bind: 1,
                ws_bind: 1,
                ..Default::default()
            },
        );
        assert!(recs
            .iter()
            .any(|r| r.msg.contains(HTTP_BIND_MSG) && r.val == n.http.listen_addr()));
        assert!(recs
            .iter()
            .any(|r| r.msg.contains(WS_BIND_MSG) && r.val == n.http.listen_addr()));
        assert!(n.ws.listen_addr().is_empty());
        n.stop_rpc().await;
    }

    // Subtest 3: WS only starts one listener with no HTTP handler.
    {
        let n = start_layout_node(false, |c| {
            c.http_host.clear();
        })
        .await;
        let mut listeners = 0;
        for srv in [&n.http, &n.ws] {
            assert!(!srv.rpc_allowed());
            if srv.exposure().addr.is_some() {
                listeners += 1;
            }
        }
        assert_eq!(listeners, 1);
        dial_ws_and_ping(&n.ws.listen_addr(), None).await.unwrap();
        n.stop_rpc().await;
    }

    // Subtest 4: a public listener warns whatever the flags say (tracks bound listener).
    {
        let n = start_layout_node(true, |c| {
            c.enable_http = false;
            c.http_host = "0.0.0.0".into();
            c.enable_ws = false;
            c.ws_host = "0.0.0.0".into();
        })
        .await;
        let recs = n.rpc_exposure_warning_records();
        let http_bound = n.http.exposure().addr.is_some() && n.http.rpc_allowed();
        let ws_bound = (n.http.exposure().addr.is_some() && n.http.ws_allowed())
            || (n.ws.exposure().addr.is_some() && n.ws.ws_allowed());
        assert_eq!(http_bound, count(&recs, HTTP_BIND_MSG) == 1);
        assert_eq!(ws_bound, count(&recs, WS_BIND_MSG) == 1);
        n.stop_rpc().await;
    }

    // Subtest 5: the console lines are the logged warnings, in order.
    {
        let n = start_layout_node(false, |c| {
            c.http_host = "0.0.0.0".into();
            c.ws_host = "0.0.0.0".into();
            c.http_cors = vec!["*".into()];
            c.ws_origins = vec!["*".into()];
            c.http_virtual_hosts = vec!["*".into()];
        })
        .await;
        let recs = n.rpc_exposure_warning_records();
        let lines = n.rpc_exposure_warnings();
        assert_eq!(recs.len(), 5);
        assert_eq!(lines.len(), 5);
        for (rec, line) in recs.iter().zip(&lines) {
            assert!(line.starts_with(rec.msg));
            assert!(line.contains(&format!("{} {}", rec.key, rec.val)));
        }
        n.stop_rpc().await;

        let silent = start_layout_node(false, |_| {}).await;
        assert!(silent.rpc_exposure_warnings().is_empty());
        silent.stop_rpc().await;
    }
}

// ---------------------------------------------------------------------------
// 9. rpc_hygiene_test.go (4 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_open_origin_warning_names_the_rule() {
    let n2 = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: 0,
        ws_host: "127.0.0.1".to_owned(),
        ws_port: 0,
        http_cors: vec!["https://wallet.example".to_owned(), "http://*".to_owned()],
        ws_origins: vec!["https://wallet.example".to_owned(), "http://".to_owned()],
        ..default_node_config().rpc
    });
    n2.start_rpc(&probe_apis()).await.unwrap();
    let recs2 = n2.rpc_exposure_warning_records();
    assert_eq!(recs2.len(), 2);
    assert!(recs2.iter().any(|w| w.key == "cors"
        && w.val == "http://*"
        && w.msg.contains("wildcard CORS pattern")));
    assert!(recs2
        .iter()
        .any(|w| w.key == "origins" && w.val == "http://" && w.msg.contains("names no host")));
    n2.stop_rpc().await;
}

#[tokio::test]
async fn test_stop_rpc_clears_servers_after_failed_start() {
    let p = free_port().await;
    let n = new_rpc_test_node(RPCConfig {
        enable_http: true,
        enable_ws: true,
        http_host: "127.0.0.1".to_owned(),
        http_port: p,
        ws_host: "0.0.0.0".to_owned(),
        ws_port: p,
        ..default_node_config().rpc
    });
    assert!(n.start_rpc(&probe_apis()).await.is_err());
    n.stop_rpc().await;

    for srv in [&n.http, &n.ws] {
        assert!(!srv.rpc_allowed() && !srv.ws_allowed());
        assert!(srv.listen_addr().is_empty());
        assert!(srv.exposure().addr.is_none());
    }
}

#[test]
fn test_cors_pattern_wildcards_host_matches_policy() {
    let cases = [
        ("*", "http://attacker.invalid", true, true),
        ("http://*", "http://attacker.invalid", true, true),
        ("HTTPS://*", "https://attacker.invalid", true, true),
        ("http://*:8545", "http://attacker.invalid:8545", true, true),
        (
            "http://localhost*",
            "http://localhost.attacker.invalid",
            true,
            true,
        ),
        (
            "http://*wallet.example",
            "http://attackerwallet.example",
            true,
            true,
        ),
        ("http://*.com", "http://attacker.com", true, true),
        ("https://*.co.uk", "https://attacker.co.uk", true, true),
        ("ht*", "https://attacker.invalid", true, true),
        (
            "https://*.wallet.example",
            "https://attacker.invalid",
            false,
            true,
        ),
        (
            "https://*.wallet.example:8545",
            "https://attacker.invalid:8545",
            false,
            true,
        ),
        ("*.wallet.example", "http://attacker.invalid", false, true),
        ("http://[::*]", "http://attacker.invalid", false, true),
        (
            "*://wallet.example",
            "http://attacker.invalid",
            false,
            false,
        ),
        (
            "http://wallet.example:*",
            "http://wallet.example.attacker.invalid",
            false,
            false,
        ),
        ("http://[::1]:*", "http://attacker.invalid", false, false),
        (
            "https://wallet.example",
            "https://attacker.invalid",
            false,
            false,
        ),
    ];

    for (pattern, origin, want_granted, want_warns) in cases {
        let policy = CorsPolicy::new(&[pattern.to_owned()]);
        assert_eq!(
            policy.is_origin_allowed(origin),
            want_granted,
            "pattern={pattern:?} origin={origin:?}"
        );
        assert_eq!(
            cors_pattern_wildcards_host(pattern),
            want_warns,
            "warns pattern={pattern:?}"
        );
    }
}

#[tokio::test]
async fn test_http_server_stop_bounds_in_flight_request() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completed_normally = Arc::new(AtomicBool::new(false));
    let handler_done = Arc::new(AtomicBool::new(false));

    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_shutdown_timeout(Duration::from_millis(100));
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    let apis = vec![Api {
        namespace: "probe".to_owned(),
        version: "1.0".to_owned(),
        service: Arc::new(BlockingProbe {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            completed_normally: Arc::clone(&completed_normally),
        }),
        public: true,
    }];
    h.enable_rpc(
        &apis,
        HttpConfig {
            modules: vec!["probe".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    let done_flag = Arc::clone(&handler_done);
    let wrapped = h.http_handler().unwrap().with_on_done(move || {
        done_flag.store(true, Ordering::SeqCst);
    });
    h.replace_http_handler(wrapped);
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let client_task = tokio::spawn(async move {
        let client = reqwest::Client::new();
        client
            .post(format!("http://{addr}/"))
            .header("content-type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"probe.block","params":[]}"#)
            .send()
            .await
    });

    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("blocking call never entered handler");

    // stop() must return promptly after shutdown_timeout (~100ms), not hang on the blocked call.
    tokio::time::timeout(Duration::from_secs(3), h.stop())
        .await
        .expect("stop did not return within bound");
    assert!(h.exposure().addr.is_none());

    // Client connection must be closed with an error while the method never completed normally.
    let client_res = tokio::time::timeout(Duration::from_secs(3), client_task)
        .await
        .expect("client did not observe closed connection")
        .unwrap();
    assert!(
        client_res.is_err(),
        "client unexpectedly received response while handler blocked"
    );
    assert!(
        !completed_normally.load(Ordering::SeqCst),
        "blocked RPC method completed before release"
    );

    release.notify_waiters();
    for _ in 0..100 {
        if handler_done.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(handler_done.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// 10. node_constructor_test.go
// ---------------------------------------------------------------------------

#[test]
fn test_new_node_error_releases_data_dir_lock() {
    let dir = TempDir::new().unwrap();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.genesis_file = dir
        .path()
        .join("nonexistent-genesis.json")
        .to_string_lossy()
        .into_owned();

    assert!(Node::new(cfg).is_err());

    // Cleanup guard must have released `.lock`.
    let lock = try_lock_dir(dir.path()).expect("data-dir lock still held after failed Node::new");
    let _ = lock.unlock();
}

#[test]
fn test_new_node_fails_when_data_dir_locked() {
    let dir = TempDir::new().unwrap();
    let held = try_lock_dir(dir.path()).unwrap();

    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.genesis_file = dir
        .path()
        .join("nonexistent-genesis.json")
        .to_string_lossy()
        .into_owned();

    let err = Node::new(cfg)
        .err()
        .expect("Node::new must fail when dataDir is locked");
    assert!(matches!(err, NodeError::DataDirUsed), "got {err:?}");
    let _ = held.unlock();
}

// ---------------------------------------------------------------------------
// 11. node_stop_test.go (3 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_stop_runs_all_steps_despite_errors() {
    let dir = TempDir::new().unwrap();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();

    let n = Node::new_for_test(cfg, Some(StubP2pServer::ok()), None, None, Vec::new());
    n.open_data_dir_for_test().await.unwrap();
    n.http.set_listen_addr("127.0.0.1", 0).unwrap();
    n.http.start().await.unwrap();
    let addr = n.http.listen_addr();

    // Pre-stop: listener accepting and lock held.
    let conn = TcpStream::connect(&addr).await.unwrap();
    drop(conn);
    assert!(try_lock_dir(dir.path()).is_err());

    let err = n.stop().await.unwrap_err();
    assert!(err.is_node_stopped(), "expected NodeStopped, got {err}");

    // Listener must be closed.
    assert!(
        TcpStream::connect(&addr).await.is_err(),
        "HTTP listener still accepting after stop"
    );
    // Lock must be released.
    let lock = try_lock_dir(dir.path()).expect("lock still held after stop");
    let _ = lock.unlock();
    // wait() must return immediately.
    tokio::time::timeout(Duration::from_secs(2), n.wait())
        .await
        .expect("wait did not unblock");
    // Second stop() is idempotent.
    n.stop().await.unwrap();
}

#[tokio::test]
async fn test_stop_joins_errors_from_multiple_subsystems() {
    let dir = TempDir::new().unwrap();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();

    let z = StubZenon::new(None, Some("zenon core stop failed"));
    let n = Node::new_for_test(cfg, Some(StubP2pServer::ok()), Some(z), None, Vec::new());
    n.open_data_dir_for_test().await.unwrap();

    let err = n.stop().await.unwrap_err();
    assert!(err.is_node_stopped(), "missing NodeStopped: {err}");
    assert!(
        err.to_string().contains("zenon core stop failed"),
        "missing zenon sentinel: {err}"
    );
    let lock = try_lock_dir(dir.path()).expect("lock still held");
    let _ = lock.unlock();
    n.stop().await.unwrap();
}

#[tokio::test]
async fn test_stop_failing_core_still_cleans_up() {
    let dir = TempDir::new().unwrap();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();

    let z = StubZenon::new(None, Some("core stop boom"));
    let n = Node::new_for_test(cfg, Some(StubP2pServer::ok()), Some(z), None, Vec::new());
    n.open_data_dir_for_test().await.unwrap();
    n.http.set_listen_addr("127.0.0.1", 0).unwrap();
    n.http.start().await.unwrap();
    let addr = n.http.listen_addr();

    let err = n.stop().await.unwrap_err();
    assert!(err.to_string().contains("core stop boom"), "err={err}");
    assert!(TcpStream::connect(&addr).await.is_err());
    let lock = try_lock_dir(dir.path()).expect("lock still held");
    let _ = lock.unlock();
    tokio::time::timeout(Duration::from_secs(2), n.wait())
        .await
        .expect("wait did not unblock");
    n.stop().await.unwrap();
}

// ---------------------------------------------------------------------------
// 12. node_race_test.go (3 tests) + unwind_start deadlock safety
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_start_start_race() {
    let dir1 = TempDir::new().unwrap();
    let mut cfg1 = default_node_config();
    cfg1.data_path = dir1.path().to_string_lossy().into_owned();
    let n1 = Node::new_for_test(
        cfg1,
        Some(StubP2pServer::ok()),
        Some(StubZenon::new(Some("start failed"), None)),
        None,
        Vec::new(),
    );
    let (a, b) = tokio::join!(n1.start(), n1.start());
    assert!(a.is_err() && b.is_err());
}

#[tokio::test]
async fn test_start_stop_race() {
    let dir2 = TempDir::new().unwrap();
    let mut cfg2 = default_node_config();
    cfg2.data_path = dir2.path().to_string_lossy().into_owned();
    let n2 = Node::new_for_test(
        cfg2,
        Some(StubP2pServer::ok()),
        Some(StubZenon::new(Some("start failed"), None)),
        None,
        Vec::new(),
    );
    let _ = tokio::join!(n2.start(), n2.stop());
}

#[tokio::test]
async fn test_stop_stop_race() {
    let dir3 = TempDir::new().unwrap();
    let mut cfg3 = default_node_config();
    cfg3.data_path = dir3.path().to_string_lossy().into_owned();
    let n3 = Node::new_for_test(
        cfg3,
        Some(StubP2pServer::ok()),
        Some(StubZenon::new(None, None)),
        None,
        Vec::new(),
    );
    n3.open_data_dir_for_test().await.unwrap();
    let _ = tokio::join!(n3.stop(), n3.stop());
    let lock = try_lock_dir(dir3.path()).expect("lock still held after concurrent stop");
    let _ = lock.unlock();
}

#[tokio::test]
async fn test_unwind_start_does_not_deadlock() {
    // Unwind on P2P start failure MUST NOT deadlock on self.state lock, stops zenon,
    // releases data-dir lock, and unblocks wait().
    let dir4 = TempDir::new().unwrap();
    let mut cfg4 = default_node_config();
    cfg4.data_path = dir4.path().to_string_lossy().into_owned();
    let z4 = StubZenon::new(None, None);
    let n4 = Node::new_for_test(
        cfg4,
        Some(StubP2pServer::failing("p2p bind error")),
        Some(z4.clone()),
        None,
        Vec::new(),
    );
    n4.open_data_dir_for_test().await.unwrap();
    let start_res = tokio::time::timeout(Duration::from_secs(3), n4.start())
        .await
        .expect("unwind_start deadlocked!");
    assert!(start_res.is_err());
    assert!(z4.stopped.load(Ordering::SeqCst));
    let lock4 = try_lock_dir(dir4.path()).expect("unwind did not release lock");
    let _ = lock4.unlock();
    tokio::time::timeout(Duration::from_secs(2), n4.wait())
        .await
        .expect("wait not unblocked after unwind");
    // Second start after unwind sees stopped.
    assert!(matches!(n4.start().await, Err(NodeError::NodeStopped)));
}

#[tokio::test]
async fn test_http_read_timeout_and_idle_timeout_evict_stalled_connections() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_raw_timeouts_for_test(crate::rpc::server::HttpTimeouts {
        read_timeout: Duration::from_millis(120),
        write_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_millis(120),
    });
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            max_connections: 1,
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    // 1. Slow-header connection stalls past read_timeout -> closed automatically, freeing the sole slot.
    let mut slow = TcpStream::connect(&addr).await.unwrap();
    slow.write_all(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    let mut probe_after_slow = TcpStream::connect(&addr).await.unwrap();
    send_keepalive_modules(&mut probe_after_slow).await;
    assert_eq!(
        read_http_status(&mut probe_after_slow, Duration::from_secs(2)).await,
        Ok(200),
        "slow-header connection was not closed by read_timeout"
    );
    drop(slow);

    // 2. probe_after_slow stays open & idle past idle_timeout -> closed automatically, freeing the slot.
    let mut probe_after_idle = TcpStream::connect(&addr).await.unwrap();
    send_keepalive_modules(&mut probe_after_idle).await;
    assert_eq!(
        read_http_status(&mut probe_after_idle, Duration::from_secs(2)).await,
        Ok(200),
        "idle keep-alive connection was not closed by idle_timeout"
    );
    drop(probe_after_slow);
    drop(probe_after_idle);
    h.stop().await;
}

#[tokio::test]
async fn test_cors_preflight_with_gzip_returns_204_empty_body_over_tcp() {
    const ALLOWED: &str = "https://wallet.example";
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            cors_allowed_origins: vec![ALLOWED.to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let mut stream = TcpStream::connect(&addr).await.unwrap();
    let req = format!(
        "OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {ALLOWED}\r\n\
         Access-Control-Request-Method: POST\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf))
        .await
        .expect("preflight read timeout")
        .unwrap();
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw.split_once("\r\n\r\n").expect("valid http response");
    assert!(head.starts_with("HTTP/1.1 204 "), "head={head:?}");
    let head_lower = head.to_ascii_lowercase();
    assert!(
        head_lower.contains(&format!("access-control-allow-origin: {ALLOWED}")),
        "missing ACAO: {head}"
    );
    assert!(
        !head_lower.contains("content-encoding: gzip"),
        "204 preflight must not set Content-Encoding: gzip: {head}"
    );
    assert!(
        body.is_empty(),
        "204 preflight must have empty body, got {body:?}"
    );
    h.stop().await;
}

#[tokio::test]
async fn test_node_double_start_returns_node_running() {
    let dir = TempDir::new().unwrap();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.rpc.enable_http = false;
    cfg.rpc.enable_ws = false;

    let n = Node::new_for_test(
        cfg,
        Some(StubP2pServer::ok()),
        Some(StubZenon::new(None, None)),
        None,
        probe_apis(),
    );
    n.start().await.unwrap();
    let err = n.start().await.unwrap_err();
    assert!(matches!(err, NodeError::NodeRunning), "got {err:?}");
    let _ = n.stop().await;
}

// ---------------------------------------------------------------------------
// 13. L6: VHost & Host header hardening over TCP (4 tests)
// ---------------------------------------------------------------------------

async fn send_raw_http_bytes(addr: &str, raw: &[u8]) -> u16 {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw).await.unwrap();
    read_http_status(&mut stream, Duration::from_secs(3))
        .await
        .expect("expected HTTP status line")
}

#[tokio::test]
async fn test_l6_non_ascii_host_header_returns_400_over_tcp() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let raw_non_ascii = format!(
        "POST / HTTP/1.1\r\nHost: caf\u{00e9}.example\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        PING_REQ.len(),
        PING_REQ
    );
    assert_eq!(
        send_raw_http_bytes(&addr, raw_non_ascii.as_bytes()).await,
        400
    );

    let mut raw_high_byte = b"POST / HTTP/1.1\r\nHost: l\x80calhost\r\nContent-Type: application/json\r\nContent-Length: ".to_vec();
    raw_high_byte.extend_from_slice(PING_REQ.len().to_string().as_bytes());
    raw_high_byte.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
    raw_high_byte.extend_from_slice(PING_REQ.as_bytes());
    assert_eq!(send_raw_http_bytes(&addr, &raw_high_byte).await, 400);

    h.stop().await;
}

#[tokio::test]
async fn test_l6_duplicate_host_headers_return_400_over_tcp() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    let raw_dup = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nHost: evil.com\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        PING_REQ.len(),
        PING_REQ
    );
    assert_eq!(send_raw_http_bytes(&addr, raw_dup.as_bytes()).await, 400);

    h.stop().await;
}

#[tokio::test]
async fn test_l6_absolute_form_uri_host_mismatch_returns_403_over_tcp() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    // Go net/http uses req.URL.Host when request-target is absolute-form:
    // POST http://evil.com/ with Host: localhost -> evil.com -> 403 Forbidden.
    let raw_evil = format!(
        "POST http://evil.com/ HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        PING_REQ.len(),
        PING_REQ
    );
    assert_eq!(send_raw_http_bytes(&addr, raw_evil.as_bytes()).await, 403);

    // Conversely, POST http://localhost/ with Host: evil.com -> localhost -> 200 OK.
    let raw_local = format!(
        "POST http://localhost/ HTTP/1.1\r\nHost: evil.com\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        PING_REQ.len(),
        PING_REQ
    );
    assert_eq!(send_raw_http_bytes(&addr, raw_local.as_bytes()).await, 200);

    h.stop().await;
}

#[tokio::test]
async fn test_l6_bare_bracketed_ipv6_host_without_port_returns_403_over_tcp() {
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.enable_rpc(
        &probe_apis(),
        HttpConfig {
            modules: vec!["probe".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    // Bare "[::1]" without port fails Go net.SplitHostPort and net.ParseIP -> 403.
    let (st_bare, _, _) = raw_http_post(&addr, Some("[::1]"), &[]).await;
    assert_eq!(st_bare, 403);

    // "[::1]:35997" and "::1" are valid IP literals -> 200.
    let (st_port, _, body_port) = raw_http_post(&addr, Some("[::1]:35997"), &[]).await;
    assert_eq!(st_port, 200);
    assert_pong(body_port.as_bytes());

    let (st_unbracketed, _, body_unbracketed) = raw_http_post(&addr, Some("::1"), &[]).await;
    assert_eq!(st_unbracketed, 200);
    assert_pong(body_unbracketed.as_bytes());

    h.stop().await;
}
