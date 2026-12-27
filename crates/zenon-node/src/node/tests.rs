//! Comprehensive 1:1 port of Go `node/*_test.go` suites:
//! `endpoint_test`, `rpc_subscription_limits_test`, `rpcstack_test`,
//! `rpcstack_ws_shutdown_test`, `rpc_admission_test`, `rpc_ws_connection_cap_test`,
//! `rpc_test`, `rpc_defaults_test`, `rpc_hygiene_test`, `node_constructor_test`,
//! `node_stop_test`, and `node_race_test`.

use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use zenon_chain::{Chain, Genesis as _};
use zenon_common::fs_lock::{DirLock, FileLockError, ScratchDir};
use zenon_common::params::ProtocolParams;
use zenon_common::types::Address;
use zenon_consensus::Consensus;
use zenon_p2p::discover::{privkey_id, Node as P2pNode};
use zenon_p2p::legacy::{LegacyServer, LegacyServerConfig};
use zenon_p2p::{generate_key, P2pBackend, P2pError, Peer, Protocol, Server as P2pServer};
use zenon_pillar::Manager as PillarManager;
use zenon_protocol::{Broadcaster, ProtocolManager};
use zenon_vm::verifier::Verifier;
use zenon_vm::Supervisor;
use zenon_wallet::KeyStore;

use crate::node::config::{Config, ProducerConfig, RPCConfig};
use crate::node::defaults::{
    default_node_config, DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS, DEFAULT_MAX_HTTP_CONNECTIONS,
    DEFAULT_MAX_SUBSCRIPTIONS, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, DEFAULT_MAX_WS_CONNECTIONS,
};
use crate::node::errors::NodeError;
use crate::node::node::Node;
use crate::node::rpc_exposure::{cors_pattern_wildcards_host, RpcExposureWarning};
use crate::node::rpcstack::{
    effective_max_connections, effective_max_http_connections, effective_max_ws_connections,
    ws_remote_ip, CorsPolicy, HttpConfig, HttpServer, VHostPolicy, WsConfig, WsConnLimiter,
};
use crate::rpc::api::subscribe::DEFAULT_MAX_SUBSCRIPTIONS as SUBSCRIBE_DEFAULT_MAX_SUBSCRIPTIONS;
use crate::rpc::server::test_util::{http_post, read_raw_response, ws_connect_with};
use crate::rpc::server::{
    AdmissionLimiter, Api, RpcService, ServiceBuilder, DEFAULT_HTTP_TIMEOUTS,
    DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS as RPC_DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS,
    DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN as RPC_DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
};
use crate::rpc::transport::gzip::gunzip;
use crate::rpc::transport::http::{header, Body, Method, Request, StatusCode};
use crate::rpc::transport::ws::{Message as WsMessage, WebSocket, WsError};
use crate::zenon::{BoxFuture, Zenon, ZenonConfig, ZenonError};

mod invalid_peers;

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
    fn start(&self) -> crate::BoxFuture<'_, Result<(), P2pError>> {
        let err = self.start_err.clone();
        Box::pin(async move {
            match err {
                Some(msg) => Err(P2pError::other(msg)),
                None => Ok(()),
            }
        })
    }

    fn stop(&self) -> crate::BoxFuture<'_, ()> {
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

    fn chain(&self) -> Arc<Chain> {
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

fn try_lock_dir(dir: &Path) -> Result<DirLock, FileLockError> {
    DirLock::acquire(dir, ".lock")
}

fn scratch_dir() -> ScratchDir {
    ScratchDir::new("zenon-node-test").unwrap()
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
) -> (u16, crate::rpc::transport::http::HeaderMap, Vec<u8>) {
    let resp = http_post(
        &format!("http://{addr}/"),
        headers,
        PING_REQ.as_bytes(),
        Some(Duration::from_secs(3)),
    )
    .await
    .expect("http POST failed");
    (resp.status.as_u16(), resp.headers, resp.body)
}

/// Raw HTTP/1.0 POST over TCP (supports a custom `Host` header).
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
    let headers: Vec<(&str, &str)> = origin.map(|o| ("Origin", o)).into_iter().collect();
    let mut ws = tokio::time::timeout(
        Duration::from_secs(3),
        ws_connect_with(&format!("ws://{addr}"), &headers),
    )
    .await
    .map_err(|_| "dial timeout".to_owned())?
    .map_err(|e| e.to_string())?;

    ws.send(WsMessage::Text(PING_REQ.to_owned()))
        .await
        .map_err(|e| e.to_string())?;
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .map_err(|_| "read timeout".to_owned())?
        .ok_or_else(|| "eof".to_owned())?
        .map_err(|e| e.to_string())?;
    match reply {
        WsMessage::Text(t) => assert_pong(t.as_bytes()),
        other => return Err(format!("unexpected ws frame: {other:?}")),
    }
    let _ = ws.send(WsMessage::Close(None)).await;
    Ok(())
}

async fn dial_ws_keep_open(addr: &str) -> Result<WebSocket, WsError> {
    let mut ws = ws_connect_with(&format!("ws://{addr}"), &[]).await?;
    ws.send(WsMessage::Text(PING_REQ.to_owned())).await?;
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.recv())
        .await
        .expect("ws read timeout")
        .expect("ws eof")?;
    if let WsMessage::Text(t) = reply {
        assert_pong(t.as_bytes());
    }
    Ok(ws)
}

/// Dials a WebSocket expecting the handshake to be refused, returning the HTTP status.
async fn dial_ws_refused_status(addr: &str) -> u16 {
    match ws_connect_with(&format!("ws://{addr}"), &[]).await {
        Ok(_) => panic!("handshake must be refused"),
        Err(WsError::Status(code)) => code,
        Err(other) => panic!("expected HTTP refusal, got {other:?}"),
    }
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
        ("IPv6 address in brackets", "[::1]", 35997),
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
    assert!(h.set_listen_addr("[[]]", 35998).is_err());
    assert_eq!(h.listen_addr(), "127.0.0.1:35997");
    assert_eq!(h.configured_port(), 35997);
}

#[test]
fn test_set_listen_addr_join_host_port() {
    for (host, port, want) in [
        ("127.0.0.1", 35997, "127.0.0.1:35997"),
        ("::1", 35997, "[::1]:35997"),
        ("[127.0.0.1]", 35997, "127.0.0.1:35997"),
        ("::", 35998, "[::]:35998"),
        ("[]", 35998, "[::]:35998"),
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
    // third handshake must be refused.
    assert_eq!(
        dial_ws_refused_status(&addr).await,
        StatusCode::TOO_MANY_REQUESTS.as_u16()
    );

    let _ = c1.send(WsMessage::Close(None)).await;
    drop(c1);
    // Closing one frees the slot for a new connection.
    let mut c3 = dial_ws_keep_open(&addr).await.unwrap();
    let _ = c2.send(WsMessage::Close(None)).await;
    let _ = c3.send(WsMessage::Close(None)).await;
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
    // second handshake must be refused.
    assert_eq!(
        dial_ws_refused_status(&addr).await,
        StatusCode::TOO_MANY_REQUESTS.as_u16()
    );

    let _ = first.send(WsMessage::Close(None)).await;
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
        let next = tokio::time::timeout(Duration::from_secs(3), ws.recv())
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

    // Serve a gzipped request but do not write (consume) its response yet: the admission slot is
    // attached to the response, so it stays held until the gzip body (header, deflate stream
    // and RFC 1952 footer) has been fully written by the connection.
    let resp = handler.serve(make_req(true)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    let all_gzip = resp.body().as_bytes().to_vec();
    assert!(
        all_gzip.len() > 18,
        "gzip body must carry the 10-byte RFC 1952 header and 8-byte footer"
    );
    assert_eq!(&all_gzip[..3], &[0x1f, 0x8b, 0x08], "RFC 1952 gzip header");

    // While the gzip response has not finished writing, the single admission slot MUST still be held.
    let refused = handler.serve(make_req(false)).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    let refused_bytes = crate::rpc::transport::http::to_bytes(refused.into_body(), usize::MAX)
        .await
        .unwrap();
    let refused_text = String::from_utf8_lossy(&refused_bytes);
    assert!(
        refused_text.contains("-32005"),
        "expected -32005 overload body, got {refused_text:?}"
    );

    // Verify the gzip output decompresses cleanly to valid JSON.
    let decoded = String::from_utf8(gunzip(&all_gzip).unwrap()).unwrap();
    assert!(decoded.contains("\"rpc\""), "decoded gzip body: {decoded}");

    // Finishing the response (written or dropped) releases the slot: next request returns 200 OK.
    drop(resp);
    let ok = handler.serve(make_req(false)).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let _ = crate::rpc::transport::http::to_bytes(ok.into_body(), usize::MAX)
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
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    h.start().await.unwrap();
    let handler = h.http_handler().unwrap();
    let addr = h.listen_addr();

    // Hold the single slot with an in-flight request whose body is still streaming in: the
    // connection admits a request from its head, before reading the body.
    const HELD_HEAD: &[u8] = br#"{"jsonrpc":"2.0","#;
    const HELD_TAIL: &[u8] = br#""id":1,"method":"rpc.modules","params":[]}"#;
    let mut held = TcpStream::connect(&addr).await.unwrap();
    held.write_all(
        format!(
            "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nOrigin: {ALLOWED}\r\nContent-Length: {}\r\n\r\n",
            HELD_HEAD.len() + HELD_TAIL.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();

    // Send first fragment; once the head is parsed, the connection holds the slot.
    held.write_all(HELD_HEAD).await.unwrap();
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
    let b1 = crate::rpc::transport::http::to_bytes(r1.into_body(), usize::MAX)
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
    let b3 = crate::rpc::transport::http::to_bytes(r3.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&b3).contains("-32005"));

    // Finish held request body and verify 200 OK + ACAO.
    held.write_all(HELD_TAIL).await.unwrap();
    let (status, head, body) = read_raw_response(&mut held, Duration::from_secs(3)).await;
    assert_eq!(status, 200);
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("access-control-allow-origin: {ALLOWED}")),
        "held response must carry ACAO: {head:?}"
    );
    assert!(String::from_utf8_lossy(&body).contains("\"rpc\""));
    drop(held);
    h.stop().await;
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

        let encoded = serde_json::to_vec(&c).unwrap();
        let mut decoded = default_node_config();
        decoded.apply_json_overlay(&encoded).unwrap();
        assert_eq!(decoded.rpc, c.rpc);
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
async fn test_start_rpc_empty_host_is_the_default_one() {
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
        assert_eq!(n.config.http_endpoint(), "127.0.0.1:0");
        assert_eq!(n.config.ws_endpoint(), "127.0.0.1:0");
        n.start_rpc(&probe_apis()).await.unwrap();
        // The same host and port, so one listener for both.
        let addr = n.http.listen_addr();
        assert!(addr.starts_with("127.0.0.1:"), "{addr}");
        let (st, _, body) = post_json_rpc(&addr, &[]).await;
        assert_eq!(st, 200);
        assert_pong(&body);
        dial_ws_and_ping(&addr, None).await.unwrap();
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

    // 6. an empty host and the default one are the same
    {
        let p = free_port().await;
        let node = new_rpc_test_node(RPCConfig {
            enable_http: true,
            enable_ws: true,
            http_host: String::new(),
            http_port: p,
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

    /// Starts HTTP and WS on one shared listener (both ports `0`) or on two distinct ones.
    ///
    /// The distinct layout needs a fixed non-zero WS port (two `0` ports mean a shared
    /// listener), which a concurrently running test can bind between `free_port()` probing it
    /// and the WS server binding it; a bind that loses that race is retried on a fresh port.
    async fn start_layout_node(shared: bool, mutate: impl Fn(&mut RPCConfig)) -> Arc<Node> {
        const MAX_PORT_RACES: usize = 16;
        let mut attempt = 0;
        loop {
            let mut cfg = default_node_config().rpc;
            cfg.http_port = 0;
            cfg.ws_port = if shared { 0 } else { free_port().await };
            mutate(&mut cfg);
            let n = new_rpc_test_node(cfg);
            match n.start_rpc(&probe_apis()).await {
                Ok(()) => return n,
                Err(NodeError::Io(err))
                    if !shared
                        && err.kind() == std::io::ErrorKind::AddrInUse
                        && attempt < MAX_PORT_RACES =>
                {
                    n.stop_rpc().await;
                    attempt += 1;
                }
                Err(err) => panic!("start_rpc (shared={shared}): {err}"),
            }
        }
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
                c.enable_ws = false;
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
                c.enable_http = false;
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
                c.enable_http = false;
                c.enable_ws = false;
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
                c.enable_http = false;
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
            c.enable_http = false;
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
        http_post(
            &format!("http://{addr}/"),
            &[],
            br#"{"jsonrpc":"2.0","id":1,"method":"probe.block","params":[]}"#,
            None,
        )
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
    let dir = scratch_dir();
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
    drop(lock);
}

/// As in go-zenon-v1 the database is bound to its network before the wallet is opened: a start
/// that fails on the producer key can be repeated without the genesis file.
#[test]
fn failed_producer_unlock_leaves_the_database_bound_to_its_genesis() {
    let dir = scratch_dir();
    let mut testnet = zenon_genesis::mock::EMBEDDED_GENESIS.clone();
    testnet.chain_identifier = 777;
    let genesis_file = dir.path().join("testnet.json");
    fs::write(&genesis_file, serde_json::to_vec(&testnet).unwrap()).unwrap();

    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.genesis_file = genesis_file.to_string_lossy().into_owned();
    cfg.plasma_profile = "flat".into();
    cfg.normalize();
    let mut with_producer = cfg.clone();
    with_producer.producer = Some(ProducerConfig {
        key_file_path: "missing-producer".into(),
        ..ProducerConfig::default()
    });
    let err = Node::new(with_producer)
        .err()
        .expect("missing keyfile")
        .to_string();
    let missing = Path::new(&cfg.wallet_path).join("missing-producer");
    let open = format!(
        "node: open producer keyfile \"missing-producer\": open {}: ",
        missing.display()
    );
    assert!(err.starts_with(&open), "{err}");
    // Windows has other words for it.
    if cfg!(unix) {
        assert_eq!(err, format!("{open}no such file or directory"));
    }

    cfg.genesis_file.clear();
    let node = Node::new(cfg).expect("restart without genesis file");
    assert_eq!(node.zenon().unwrap().chain().chain_identifier(), 777);
}

/// go-zenon-v1 `wallet.Manager.Open`: the producer keyfile may lie anywhere and may be a symlink,
/// a relative path starts at the wallet directory, and other files there are not looked at.
#[test]
fn producer_keyfile_opens_from_any_path() {
    let dir = scratch_dir();
    let elsewhere = scratch_dir();
    let ks = KeyStore::from_entropy(vec![7; 32]).unwrap();
    let mut keyfile = ks.encrypt("secret").unwrap();
    keyfile
        .write(elsewhere.path().join("key~").to_str().unwrap())
        .unwrap();
    let outside = keyfile.path.clone();

    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.normalize();
    let open = |key_file_path: &str| {
        let mut cfg = cfg.clone();
        cfg.producer = Some(ProducerConfig {
            address: ks.base_address.to_string(),
            index: 0,
            key_file_path: key_file_path.into(),
            password: "secret".into(),
        });
        let node = Node::new(cfg).map_err(|err| err.to_string())?;
        let key = node.zenon().unwrap().producer().unwrap().get_coin_base();
        Ok::<_, String>(key.unwrap())
    };
    assert_eq!(open(&outside), Ok(ks.base_address));

    let wallet = Path::new(&cfg.wallet_path);
    assert!(wallet.is_dir(), "the node creates it");
    fs::write(wallet.join("unrelated"), "not a keyfile").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, wallet.join(".link")).unwrap();
        assert_eq!(open(".link"), Ok(ks.base_address));
    }
    fs::create_dir(wallet.join("sub")).unwrap();
    fs::copy(&outside, wallet.join("sub/key")).unwrap();
    assert_eq!(open("sub//key"), Ok(ks.base_address));

    let reason = open("sub").expect_err("a directory");
    // Windows has other words for it.
    if cfg!(unix) {
        assert_eq!(
            reason,
            format!(
                "node: open producer keyfile \"sub\": read {}: is a directory",
                wallet.join("sub").display()
            )
        );
    }
    assert_eq!(
        open(""),
        Err(
            "node: invalid configuration: Producer.KeyFilePath is required when Producer is \
             configured"
                .into()
        )
    );
}

/// go-zenon-v1 `Node.initProducerKey`: `Producer.Address` counts, and `Producer.Index` only says
/// where to look first.
#[test]
fn producer_key_is_the_one_of_the_address() {
    let dir = scratch_dir();
    let ks = KeyStore::from_entropy(vec![7; 32]).unwrap();
    let mut keyfile = ks.encrypt("secret").unwrap();
    keyfile
        .write(dir.path().join("key").to_str().unwrap())
        .unwrap();

    let mut wallet = zenon_wallet::Manager::new("");
    let mut key = |address: &str, index| {
        let mut cfg = default_node_config();
        cfg.producer = Some(ProducerConfig {
            address: address.into(),
            index,
            key_file_path: keyfile.path.clone(),
            password: "secret".into(),
        });
        let key = cfg.parse_producer(&mut wallet).map_err(|e| e.to_string())?;
        Ok::<_, String>(key.expect("a producer").address)
    };
    let of = |index| ks.derive_for_index(index).unwrap().address;

    assert_eq!(key("", 2), Ok(of(2)));
    for (address, index) in [(5, 5), (5, 0), (0, 5), (127, 1 << 30), (128, 128)] {
        assert_eq!(key(&of(address).to_string(), index), Ok(of(address)));
    }
    let far = of(128);
    assert_eq!(
        key(&far.to_string(), 0),
        Err(format!(
            "node: producer address {far} not found in keyfile: \
             wallet: address not found within search index limit"
        ))
    );
    let invalid = Address::parse("bogus\n").unwrap_err();
    assert_eq!(
        key("bogus\n", 0),
        Err(format!(
            "node: invalid Producer.Address \"bogus\\n\": {invalid}"
        ))
    );
    let range = ks.derive_for_index(1 << 31).unwrap_err();
    for address in [String::new(), of(0).to_string()] {
        assert_eq!(
            key(&address, 1 << 31),
            Err(format!("node: derive producer index 2147483648: {range}"))
        );
    }
}

/// Limits as large as go-zenon-v1 takes them, where a semaphore cannot count that far.
#[tokio::test]
async fn node_starts_with_the_largest_limits() {
    let mut cfg = default_node_config();
    (cfg.net.listen_host, cfg.net.listen_port) = ("127.0.0.1".into(), 0);
    (cfg.net.seeders, cfg.net.bootstrap_peers) = (Vec::new(), Vec::new());
    cfg.net.nat_port_map = false;
    (cfg.net.max_peers, cfg.net.max_pending_peers) = (i64::MAX, i64::MAX);
    (cfg.net.min_peers, cfg.net.min_connected_peers) = (i64::MAX, i64::MAX);
    (cfg.shared_cache_bytes, cfg.hot_cache_bytes) = (i64::MAX, i64::MAX);
    (cfg.rpc.http_host, cfg.rpc.http_port) = ("127.0.0.1".into(), 0);
    (cfg.rpc.ws_host, cfg.rpc.ws_port) = ("127.0.0.1".into(), 0);
    cfg.rpc.max_http_connections = i64::MAX;
    cfg.rpc.max_ws_connections = i64::MAX;
    cfg.rpc.max_ws_connections_per_ip = i64::MAX;
    cfg.rpc.max_concurrent_http_requests = i64::MAX;
    cfg.rpc.max_subscriptions = i64::MAX;
    cfg.rpc.max_subscriptions_per_conn = i64::MAX;

    let net = cfg.make_net_config();
    for slots in [
        net.max_peers,
        net.max_pending_peers,
        net.min_peers,
        net.min_connected_peers,
        effective_max_connections(i64::MAX, 1),
        AdmissionLimiter::new(usize::MAX).limit(),
    ] {
        // Panics on more than a semaphore can count.
        let _ = tokio::sync::Semaphore::new(slots);
        assert_eq!(slots, tokio::sync::Semaphore::MAX_PERMITS);
    }

    // `validate` refuses these, but they must not turn into huge ones.
    let mut negative = default_node_config();
    (negative.net.max_peers, negative.net.max_pending_peers) = (-1, i64::MIN);
    (negative.net.min_peers, negative.net.min_connected_peers) = (-1, i64::MIN);
    let net = negative.make_net_config();
    assert_eq!((net.max_peers, net.max_pending_peers), (0, 0));
    assert_eq!((net.min_peers, net.min_connected_peers), (0, 0));

    // Both servers on one listener, and WebSocket on its own.
    for (backend, http) in [(P2pBackend::LEGACY, true), (P2pBackend::LIBP2P, false)] {
        let dir = scratch_dir();
        cfg.data_path = dir.path().to_string_lossy().into_owned();
        cfg.net.p2p_backend = backend.into();
        (cfg.rpc.enable_http, cfg.rpc.enable_ws) = (http, true);
        let node = Node::new(cfg.clone()).unwrap();
        node.start().await.unwrap();
        let server = if http { &node.http } else { &node.ws };
        assert!(tokio::net::TcpStream::connect(server.listen_addr())
            .await
            .is_ok());
        node.stop().await.unwrap();
    }
}

/// `MinPeers` of 0 is the default, and `MinConnectedPeers` of 0 is nothing to the legacy backend: a
/// node with both looks for peers. A start dials every seeder once, so this one fails that dial.
#[tokio::test]
async fn node_with_minimums_of_zero_connects_to_a_seeder() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    let (dir, key) = (scratch_dir(), generate_key());
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.rpc = RPCConfig::default();
    (cfg.net.listen_host, cfg.net.listen_port) = ("127.0.0.1".into(), 0);
    (cfg.net.min_peers, cfg.net.min_connected_peers) = (0, 0);
    cfg.net.p2p_backend = P2pBackend::LEGACY.into();
    cfg.net.seeders = vec![format!("enode://{}@{addr}", privkey_id(&key))];
    let node = Node::new(cfg).unwrap();
    node.start().await.unwrap();
    let limit = Duration::from_secs(30);
    let first = tokio::time::timeout(limit, closed.accept()).await;
    drop((first.expect("no dial").unwrap(), closed));

    let seeder = LegacyServer::new(LegacyServerConfig {
        private_key: Some(key),
        listen_addr: addr.to_string(),
        protocols: vec![Protocol {
            name: "eth".into(),
            version: 61,
            length: 9,
            // Until the node hangs up.
            run: Arc::new(|_, conn| {
                Box::pin(async move {
                    loop {
                        conn.read_msg().await?;
                    }
                })
            }),
        }],
        ..LegacyServerConfig::default()
    });
    seeder.start_server().await.unwrap();
    let connected = async {
        while seeder.peer_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let connected = tokio::time::timeout(limit, connected).await;
    connected.expect("the seeder is not dialed again");
    node.stop().await.unwrap();
    seeder.stop_server().await;
}

#[test]
fn wallet_path_must_be_a_directory() {
    let dir = scratch_dir();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.normalize();
    fs::write(&cfg.wallet_path, "").unwrap();
    assert_eq!(
        Node::new(cfg.clone())
            .err()
            .expect("not a directory")
            .to_string(),
        format!(
            "node: create wallet dir {0:?}: mkdir {0}: not a directory",
            cfg.wallet_path
        )
    );
}

/// `node.New` validates the config before it touches the data directory.
#[test]
fn unsupported_plasma_profile_is_refused_before_the_data_dir_is_created() {
    let dir = scratch_dir();
    let data_path = dir.path().join("data");
    let mut cfg = default_node_config();
    cfg.data_path = data_path.to_string_lossy().into_owned();
    cfg.plasma_profile = "turbo".into();
    let err = Node::new(cfg).err().expect("unsupported profile");
    assert_eq!(
        err.to_string(),
        "node: invalid configuration: unsupported PlasmaProfile \"turbo\" \
         (want default, flat, stress, or high)"
    );
    assert!(!data_path.exists());
}

#[test]
fn test_new_node_fails_when_data_dir_locked() {
    let dir = scratch_dir();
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
    let reason = format!(
        "node: data directory is already locked by another process: {}",
        dir.path().join(".lock").display()
    );
    assert_eq!(err.to_string(), reason);
    // The path of the lock is joined as in Go, also for a directory like `.`.
    let same_dir = dir.path().join(".").to_string_lossy().into_owned();
    let err = crate::node::node::open_data_dir_lock(&same_dir).expect_err("locked");
    assert_eq!(err.to_string(), reason);
    drop(held);
}

/// What the real go-zenon-v1 reports for such a data directory (`acquireDirLock`).
#[test]
fn unusable_data_dir_is_reported_with_its_path() {
    let empty = crate::node::node::open_data_dir_lock("").expect_err("no directory");
    assert_eq!(
        empty.to_string(),
        "node: invalid configuration: empty data path"
    );
    let dir = scratch_dir();
    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir_all(locked.join(".lock")).unwrap();
    let error = |data_path: &Path| {
        let mut cfg = default_node_config();
        cfg.data_path = data_path.to_string_lossy().into_owned();
        Node::new(cfg).err().expect("unusable").to_string()
    };
    for data_path in [file.clone(), file.join("sub")] {
        let file = file.display();
        assert_eq!(
            error(&data_path),
            format!("node: create data dir {data_path:?}: mkdir {file}: not a directory")
        );
    }
    let lock = locked.join(".lock");
    let reason = error(&locked);
    // Windows has other words for it.
    if cfg!(unix) {
        assert_eq!(
            reason,
            format!(
                "node: open lock file {lock:?}: open {}: is a directory",
                lock.display()
            )
        );
    }
}

/// go-zenon-v1 opens the stores of both backends at the start, whichever is to run, before it looks
/// at the genesis. The errors are those of the real one, but for the word "pebble".
#[test]
fn directories_of_the_peer_stores_are_there_from_the_start() {
    let dir = scratch_dir();
    let genesis_file = dir.path().join("missing").to_string_lossy().into_owned();
    let start = |data: &str, peers: Option<&Path>| {
        let mut cfg = default_node_config();
        cfg.data_path = dir.path().join(data).to_string_lossy().into_owned();
        cfg.genesis_file = genesis_file.clone();
        cfg.net.peerstore_dir = peers.map(|peers| peers.to_string_lossy().into_owned());
        Node::new(cfg).err().expect("no genesis").to_string()
    };
    let no_genesis = |error: String| assert!(error.contains(&genesis_file), "{error}");

    let own = dir.path().join("peers");
    no_genesis(start("a", Some(&own)));
    no_genesis(start("b", None));
    for store in [own, dir.path().join("b/network")] {
        assert!(store.join("libp2p-peerstore").is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&store).unwrap().permissions().mode();
            assert_eq!(mode & 0o022, 0, "others can write to {store:?}");
        }
    }
    no_genesis(start("c", Some(Path::new(""))));
    assert!(!dir.path().join("a/network").exists());
    assert!(!dir.path().join("c/network").exists());

    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    let below = dir.path().join("other/libp2p-peerstore");
    fs::create_dir(below.parent().unwrap()).unwrap();
    fs::write(&below, "").unwrap();
    for (peers, name, path) in [
        (file.clone(), "network", &file),
        (file.join("peers"), "network", &file),
        (dir.path().join("other"), "libp2p-peerstore", &below),
    ] {
        assert_eq!(
            start("d", Some(&peers)),
            format!(
                "node: open {name} DB: mkdir {}: not a directory",
                path.display()
            )
        );
    }
}

/// go-zenon-v1 `LoadOrGeneratePrivateKey`: only a missing network key is generated. One that cannot
/// be read is the identity of the node, and stays.
#[test]
fn unreadable_network_key_is_not_replaced() {
    let dir = scratch_dir();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    let key = dir.path().join("network-private-key");
    fs::write(&key, "abc").unwrap();
    let error = |cfg: &Config| Node::new(cfg.clone()).err().expect("key").to_string();
    assert_eq!(
        error(&cfg),
        "node: load/generate network key: p2p: invalid network private key: \
         expected 64 hex chars, got 3"
    );
    assert_eq!(fs::read(&key).unwrap(), b"abc");

    fs::remove_file(&key).unwrap();
    fs::create_dir(&key).unwrap();
    let reason = error(&cfg);
    // Windows has other words for it.
    if cfg!(unix) {
        assert_eq!(
            reason,
            format!(
                "node: load/generate network key: read {}: is a directory",
                key.display()
            )
        );
    }

    fs::remove_dir(&key).unwrap();
    drop(Node::new(cfg.clone()).unwrap());
    let generated = fs::read(&key).unwrap();
    assert_eq!(generated.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    drop(Node::new(cfg).unwrap());
    assert_eq!(fs::read(&key).unwrap(), generated);
}

/// go-zenon-v1 also makes a data directory private that was there before. The lock file is private
/// from the start.
#[cfg(unix)]
#[test]
fn data_dir_becomes_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch_dir();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let _lock = crate::node::node::open_data_dir_lock(dir.path().to_str().unwrap()).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir.path()), 0o700);
    assert_eq!(mode(&dir.path().join(".lock")), 0o600);
}

// ---------------------------------------------------------------------------
// 11. node_stop_test.go (3 tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_stop_runs_all_steps_despite_errors() {
    let dir = scratch_dir();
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
    drop(lock);
    // wait() must return immediately.
    tokio::time::timeout(Duration::from_secs(2), n.wait())
        .await
        .expect("wait did not unblock");
    // Second stop() is idempotent.
    n.stop().await.unwrap();
}

#[tokio::test]
async fn test_stop_joins_errors_from_multiple_subsystems() {
    let dir = scratch_dir();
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
    drop(lock);
    n.stop().await.unwrap();
}

#[tokio::test]
async fn test_stop_failing_core_still_cleans_up() {
    let dir = scratch_dir();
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
    drop(lock);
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
    let dir1 = scratch_dir();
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
    let dir2 = scratch_dir();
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
    let dir3 = scratch_dir();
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
    drop(lock);
}

#[tokio::test]
async fn test_unwind_start_does_not_deadlock() {
    // Unwind on P2P start failure MUST NOT deadlock on self.state lock, stops zenon,
    // releases data-dir lock, and unblocks wait().
    // The P2P switcher starts LAST (after the RPC endpoints, plan §7.1), so the stub node
    // serves the probe API on ephemeral ports and the unwind must also tear the RPC down.
    let dir4 = scratch_dir();
    let mut cfg4 = default_node_config();
    cfg4.data_path = dir4.path().to_string_lossy().into_owned();
    cfg4.rpc.http_port = 0;
    cfg4.rpc.ws_port = 0;
    let z4 = StubZenon::new(None, None);
    let n4 = Node::new_for_test(
        cfg4,
        Some(StubP2pServer::failing("p2p bind error")),
        Some(z4.clone()),
        None,
        probe_apis(),
    );
    n4.open_data_dir_for_test().await.unwrap();
    let start_res = tokio::time::timeout(Duration::from_secs(3), n4.start())
        .await
        .expect("unwind_start deadlocked!");
    assert!(start_res.is_err());
    assert!(z4.stopped.load(Ordering::SeqCst));
    assert!(!n4.http.rpc_allowed() && !n4.ws.ws_allowed());
    assert!(n4.http.exposure().addr.is_none() && n4.ws.exposure().addr.is_none());
    let lock4 = try_lock_dir(dir4.path()).expect("unwind did not release lock");
    drop(lock4);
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
    let dir = scratch_dir();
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

// ---------------------------------------------------------------------------
// 14. P7 Iter 1 security bindings: request-target absolute-form, HTTP/1.1 framing, body and
//     WebSocket limits, fatal watcher and shutdown order (real sockets / real `Node`).
// ---------------------------------------------------------------------------

/// Starts an `HttpServer` serving the probe API over HTTP and WS with `vhosts = ["localhost"]`.
async fn start_probe_server(ws: bool) -> (Arc<HttpServer>, String) {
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
    if ws {
        h.enable_ws(
            &probe_apis(),
            WsConfig {
                modules: vec!["probe".to_owned()],
                ..WsConfig::default()
            },
        )
        .unwrap();
    }
    h.start().await.unwrap();
    let addr = h.listen_addr();
    (h, addr)
}

/// Writes `raw` (keeping the write side open) and reads the whole response until the server
/// closes the connection, returning `(status, head, body)`.
async fn raw_exchange(addr: &str, raw: &[u8]) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut buf))
        .await
        .expect("server must answer and close, not keep reading the request")
        .unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_owned(), body.to_owned())
}

/// A `://` inside an origin-form target (query or path) is not an absolute-form authority:
/// the `Host` header still selects the virtual host.
#[tokio::test]
async fn test_p7_origin_form_query_scheme_separator_cannot_bypass_vhosts_over_tcp() {
    let (h, addr) = start_probe_server(false).await;
    let req = |target: &str, host: Option<&str>| {
        let host = host.map(|h| format!("Host: {h}\r\n")).unwrap_or_default();
        format!(
            "POST {target} HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PING_REQ}",
            PING_REQ.len()
        )
    };

    // 1. `Host: evil.example` is still the virtual host -> 403.
    let (st, _, body) = raw_exchange(
        &addr,
        req("/?x=://127.0.0.1/", Some("evil.example")).as_bytes(),
    )
    .await;
    assert_eq!(st, 403, "{body}");
    assert_eq!(body, "invalid host specified\n");

    // 2. `Host: localhost` is served at `/` (the query's `http://a/b` is not a path) -> 200.
    let (st, _, body) =
        raw_exchange(&addr, req("/?u=http://a/b", Some("localhost")).as_bytes()).await;
    assert_eq!(st, 200, "{body}");
    assert_pong(body.as_bytes());

    // 3. No `Host` header and no real absolute-form authority -> 400 (Go `readRequest`).
    let (st, _, body) = raw_exchange(&addr, req("/?x=://127.0.0.1/", None).as_bytes()).await;
    assert_eq!(st, 400, "{body}");
    assert!(body.contains("missing required Host header"), "{body}");

    // Control: a genuine absolute-form target still overrides `Host`.
    let (st, _, _) = raw_exchange(
        &addr,
        req("http://localhost/?x=1", Some("evil.example")).as_bytes(),
    )
    .await;
    assert_eq!(st, 200);
    h.stop().await;
}

/// HTTP/1.1 `Transfer-Encoding` is accepted only as ONE `chunked` field (Go `net/http`
/// `parseTransferEncoding`): a coding list or a second field is `501 Not Implemented`.
#[tokio::test]
async fn test_p7_unsupported_transfer_encodings_are_501_over_tcp() {
    let (h, addr) = start_probe_server(false).await;
    let chunked_body = format!("{:x}\r\n{PING_REQ}\r\n0\r\n\r\n", PING_REQ.len());
    for te_lines in [
        "Transfer-Encoding: gzip, chunked\r\n",
        "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n",
    ] {
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n{te_lines}\r\n{chunked_body}"
        );
        let (st, head, body) = raw_exchange(&addr, raw.as_bytes()).await;
        assert_eq!(st, 501, "{te_lines:?}: {head}");
        assert_eq!(body, "Unsupported transfer encoding", "{te_lines:?}");
    }
    // Control: one `chunked` field is served.
    let raw = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunked_body}"
    );
    let (st, _, body) = raw_exchange(&addr, raw.as_bytes()).await;
    assert_eq!(st, 200);
    assert_pong(body.as_bytes());
    h.stop().await;
}

/// Go ignores `Transfer-Encoding` on HTTP/1.0 and frames the body by `Content-Length`: the
/// request is answered at once instead of the server waiting for chunked framing.
#[tokio::test]
async fn test_p7_http10_transfer_encoding_is_ignored_for_content_length_over_tcp() {
    let (h, addr) = start_probe_server(false).await;
    let raw = format!(
        "POST / HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n{PING_REQ}",
        PING_REQ.len()
    );
    let (st, head, body) = raw_exchange(&addr, raw.as_bytes()).await;
    assert_eq!(st, 200, "{head}");
    assert!(head.starts_with("HTTP/1.0 200 OK"), "{head}");
    assert_pong(body.as_bytes());
    h.stop().await;
}

/// The chunk-size token is strictly ASCII hex (Go `parseHexUint`): `+4a` and ` 4a` are `400`.
#[tokio::test]
async fn test_p7_signed_or_space_prefixed_chunk_sizes_are_400_over_tcp() {
    let (h, addr) = start_probe_server(false).await;
    for size in ["+4a", " 4a", "-4a", "0x4a"] {
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\n"
        );
        let (st, head, _) = raw_exchange(&addr, raw.as_bytes()).await;
        assert_eq!(st, 400, "{size:?}: {head}");
    }
    h.stop().await;
}

/// Two differing `Content-Length` values are `400` (RFC 9110 §8.6, Go `fixLength`); repeated
/// identical values are accepted.
#[tokio::test]
async fn test_p7_conflicting_content_lengths_are_400_over_tcp() {
    let (h, addr) = start_probe_server(false).await;
    let len = PING_REQ.len();
    let raw = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nContent-Length: {}\r\n\r\n{PING_REQ}",
        len + 1
    );
    let (st, head, _) = raw_exchange(&addr, raw.as_bytes()).await;
    assert_eq!(st, 400, "{head}");
    let raw = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{PING_REQ}"
    );
    let (st, _, body) = raw_exchange(&addr, raw.as_bytes()).await;
    assert_eq!(st, 200);
    assert_pong(body.as_bytes());
    h.stop().await;
}

/// A chunked body over the 5 MiB request limit — one oversized chunk, or chunks that are each
/// under it but exceed it together — is answered `413`, never executed.
#[tokio::test]
async fn test_p7_chunked_body_over_5_mib_is_413_over_tcp() {
    use crate::rpc::server::MAX_REQUEST_CONTENT_LENGTH;
    let (h, addr) = start_probe_server(false).await;
    let head = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";

    let raw = format!("{head}{:x}\r\n", MAX_REQUEST_CONTENT_LENGTH + 1);
    let (st, _, body) = raw_exchange(&addr, raw.as_bytes()).await;
    assert_eq!(st, 413, "{body}");

    let first = MAX_REQUEST_CONTENT_LENGTH / 2 + 1;
    let mut raw = format!("{head}{first:x}\r\n").into_bytes();
    raw.extend(std::iter::repeat_n(b' ', first));
    raw.extend_from_slice(format!("\r\n{first:x}\r\n").as_bytes());
    let (st, _, body) = raw_exchange(&addr, &raw).await;
    assert_eq!(st, 413, "{body}");
    assert!(body.contains("content length too large"), "{body}");
    h.stop().await;
}

/// Reads frames until a close frame (skipping pings), returning its close code.
async fn ws_close_code(ws: &mut crate::rpc::transport::ws::WsReader) -> u16 {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), ws.recv())
            .await
            .expect("server must close the WebSocket, not keep reading the frame");
        match next {
            Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => continue,
            Some(Ok(WsMessage::Close(Some(frame)))) => return frame.code,
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

fn masked_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = crate::rpc::transport::ws::encode_frame(opcode, payload, Some([7, 1, 9, 3]));
    if !fin {
        frame[0] &= 0x7f;
    }
    frame
}

/// A frame header announcing `len` payload bytes (masked bit set, no mask/payload sent).
fn frame_header(fin: bool, opcode: u8, len: u64) -> Vec<u8> {
    let mut out = vec![if fin { 0x80 } else { 0 } | opcode, 0x80 | 127];
    out.extend_from_slice(&len.to_be_bytes());
    out
}

/// The node's WebSocket endpoint enforces the 15 MiB message limit: a message of exactly
/// `WS_MESSAGE_SIZE_LIMIT` bytes is served, one byte more is closed with `1009` as soon as
/// its frame header arrives.
#[tokio::test]
async fn test_p7_ws_server_enforces_15_mib_message_limit_with_1009() {
    use crate::rpc::server::WS_MESSAGE_SIZE_LIMIT;
    assert_eq!(WS_MESSAGE_SIZE_LIMIT, 15 * 1024 * 1024);
    let (h, addr) = start_probe_server(true).await;

    let mut at_limit = PING_REQ.as_bytes().to_vec();
    at_limit.resize(WS_MESSAGE_SIZE_LIMIT, b' ');
    let ws = dial_ws_keep_open(&addr).await.unwrap();
    let (mut w, mut r) = ws.split();
    w.send_raw(&masked_frame(true, 0x1, &at_limit))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(30), r.recv())
        .await
        .expect("a message at the limit must be answered");
    match reply {
        Some(Ok(WsMessage::Text(t))) => assert_pong(t.as_bytes()),
        other => panic!("expected the pong reply, got {other:?}"),
    }

    let (mut w, mut r) = dial_ws_keep_open(&addr).await.unwrap().split();
    w.send_raw(&frame_header(true, 0x1, WS_MESSAGE_SIZE_LIMIT as u64 + 1))
        .await
        .unwrap();
    assert_eq!(ws_close_code(&mut r).await, 1009);
    h.stop().await;
}

/// Fragments are charged against the 15 MiB limit cumulatively: a 10 MiB first fragment plus
/// a 6 MiB continuation (each under the limit) is closed with `1009`.
#[tokio::test]
async fn test_p7_ws_server_counts_fragments_cumulatively_with_1009() {
    let (h, addr) = start_probe_server(true).await;
    let (mut w, mut r) = dial_ws_keep_open(&addr).await.unwrap().split();
    w.send_raw(&masked_frame(false, 0x2, &vec![b' '; 10 * 1024 * 1024]))
        .await
        .unwrap();
    w.send_raw(&frame_header(true, 0x0, 6 * 1024 * 1024))
        .await
        .unwrap();
    assert_eq!(ws_close_code(&mut r).await, 1009);
    h.stop().await;
}

/// A frame with a reserved bit set, and a new data frame inside an open fragmented message,
/// are protocol errors closed with `1002` by the node's WebSocket endpoint.
#[tokio::test]
async fn test_p7_ws_server_rejects_rsv_bits_and_mid_fragment_data_frames_with_1002() {
    let (h, addr) = start_probe_server(true).await;

    let (mut w, mut r) = dial_ws_keep_open(&addr).await.unwrap().split();
    let mut rsv = masked_frame(true, 0x1, PING_REQ.as_bytes());
    rsv[0] |= 0x40;
    w.send_raw(&rsv).await.unwrap();
    assert_eq!(ws_close_code(&mut r).await, 1002);

    let (mut w, mut r) = dial_ws_keep_open(&addr).await.unwrap().split();
    w.send_raw(&masked_frame(false, 0x1, b"{\"jsonrpc\""))
        .await
        .unwrap();
    w.send_raw(&masked_frame(true, 0x1, PING_REQ.as_bytes()))
        .await
        .unwrap();
    assert_eq!(ws_close_code(&mut r).await, 1002);
    h.stop().await;
}

/// Whether the node's HTTP JSON-RPC endpoint at `addr` answers a full `probe.ping` round trip
/// (`200` + `"pong"`). A bare TCP connect is not enough: a just-stopped listener's backlog (or
/// a socket not yet released) can still accept the SYN under load, which made the stop-order
/// tests flaky; an RPC answer requires the server to actually be serving.
async fn rpc_round_trip_ok(addr: &str) -> bool {
    match http_post(
        &format!("http://{addr}/"),
        &[("Content-Type", "application/json")],
        PING_REQ.as_bytes(),
        Some(Duration::from_secs(3)),
    )
    .await
    {
        Ok(resp) => {
            resp.status.as_u16() == 200
                && serde_json::from_slice::<Value>(&resp.body)
                    .map(|v| v["result"] == "pong")
                    .unwrap_or(false)
        }
        Err(_) => false,
    }
}

/// `Zenon` stub recording the shutdown order and whether the node's HTTP RPC endpoint still
/// answered an RPC round trip at each step, with an injectable fatal-halt token.
struct LifecycleStubZenon {
    halted: zenon_common::cancel::CancellationToken,
    events: std::sync::Mutex<Vec<(&'static str, bool)>>,
    rpc_addr: std::sync::OnceLock<String>,
}

impl LifecycleStubZenon {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            halted: zenon_common::cancel::CancellationToken::new(),
            events: std::sync::Mutex::new(Vec::new()),
            rpc_addr: std::sync::OnceLock::new(),
        })
    }

    async fn record(&self, step: &'static str) {
        let rpc_up = match self.rpc_addr.get() {
            Some(addr) => rpc_round_trip_ok(addr).await,
            None => false,
        };
        self.events.lock().unwrap().push((step, rpc_up));
    }

    fn events(&self) -> Vec<(&'static str, bool)> {
        self.events.lock().unwrap().clone()
    }
}

impl Zenon for LifecycleStubZenon {
    fn init(&self) -> Result<(), ZenonError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ZenonError> {
        Ok(())
    }
    fn stop_producer(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async move {
            self.record("producer").await;
            Ok(())
        })
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async move {
            self.record("core+storage").await;
            Ok(())
        })
    }
    fn fatal_error(&self) -> Option<String> {
        self.halted
            .is_cancelled()
            .then(|| "canonical state uncertain: injected".to_owned())
    }
    fn halted(&self) -> Option<zenon_common::cancel::CancellationToken> {
        Some(self.halted.clone())
    }
    fn chain(&self) -> Arc<Chain> {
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

fn lifecycle_node(z: &Arc<LifecycleStubZenon>, dir: &ScratchDir) -> Arc<Node> {
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.rpc.enable_http = true;
    cfg.rpc.http_host = "127.0.0.1".to_owned();
    cfg.rpc.http_port = 0;
    cfg.rpc.enable_ws = false;
    Node::new_for_test(
        cfg,
        Some(StubP2pServer::ok()),
        Some(Arc::clone(z) as Arc<dyn Zenon>),
        None,
        probe_apis(),
    )
}

/// A fatal failure shows in `fatal_error()` and `Zenon::halted`. Only whoever runs the node stops it
/// then (go-zenon-v1 `FatalDone`), and so nobody else gets the error of the stop.
#[tokio::test]
async fn a_node_that_cannot_go_on_is_stopped_by_who_runs_it() {
    let dir = scratch_dir();
    let z = LifecycleStubZenon::new();
    let n = lifecycle_node(&z, &dir);
    n.start().await.unwrap();
    let addr = n.http.listen_addr();
    assert!(
        rpc_round_trip_ok(&addr).await,
        "RPC must answer while running"
    );
    assert!(n.fatal_error().is_none());

    z.halted.cancel();
    let stopped = tokio::time::timeout(Duration::from_millis(200), n.wait()).await;
    assert!(stopped.is_err(), "the node stopped by itself");
    assert_eq!(
        n.fatal_error().as_deref(),
        Some("canonical state uncertain: injected")
    );

    // The stub node has no wallet manager, so `stop` reports `NodeStopped` for that step.
    let err = n.stop().await.unwrap_err();
    assert!(matches!(err, NodeError::NodeStopped), "{err:?}");
    let steps: Vec<&str> = z.events().into_iter().map(|(s, _)| s).collect();
    assert_eq!(steps, ["producer", "core+storage"]);
    assert!(!rpc_round_trip_ok(&addr).await, "RPC still up");
    assert!(matches!(n.start().await, Err(NodeError::NodeStopped)));
}

/// `Node::stop` stops the pillar producer FIRST (RPC still serving), then the RPC endpoints,
/// and only then the core whose shutdown drains Stage 5 and closes storage (RPC already gone).
#[tokio::test]
async fn test_p7_stop_order_producer_then_rpc_then_storage() {
    let dir = scratch_dir();
    let z = LifecycleStubZenon::new();
    let n = lifecycle_node(&z, &dir);
    n.start().await.unwrap();
    z.rpc_addr.set(n.http.listen_addr()).unwrap();
    // The stub node has no wallet manager, so `stop` reports `NodeStopped` for that step only.
    let err = n.stop().await.unwrap_err();
    assert!(matches!(err, NodeError::NodeStopped), "{err:?}");
    assert_eq!(
        z.events(),
        [("producer", true), ("core+storage", false)],
        "(step, RPC endpoint still answering a round trip)"
    );
}

// ---------------------------------------------------------------------------
// Phase 8 Wave A: Go `net/http` request-target / framing parity and half-closed clients
// ---------------------------------------------------------------------------

/// Sends `raw` on a fresh connection, optionally half-closing the write side right after, and
/// reads the response until EOF. Returns `(status, full response text)`.
async fn raw_exchange_hc(addr: &str, raw: &[u8], half_close: bool) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw).await.unwrap();
    if half_close {
        stream.shutdown().await.unwrap();
    }
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut buf))
        .await
        .expect("response timeout")
        .unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, text)
}

fn post_raw(target: &str, host: Option<&str>, extra: &str, body: &str) -> Vec<u8> {
    let mut raw = format!("POST {target} HTTP/1.1\r\n");
    if let Some(h) = host {
        raw.push_str(&format!("Host: {h}\r\n"));
    }
    raw.push_str("Content-Type: application/json\r\nConnection: close\r\n");
    raw.push_str(extra);
    if !extra.contains("Content-Length") {
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    raw.into_bytes()
}

/// Carry-over (Go `net/http` parity): absolute-form request targets are vhost-checked against
/// Go's `Request.Host` (userinfo stripped), a `#` inside the authority or a missing `Host`
/// header on HTTP/1.1 is `400`, and textually different duplicate `Content-Length` fields are
/// `400`.
#[tokio::test]
async fn test_p8_request_target_and_framing_match_go_net_http() {
    let (h, addr) = start_probe_server(false).await;
    let ok_target = format!("http://localhost:{}/", addr.rsplit(':').next().unwrap());

    // Baseline: an allowed absolute-form host is served.
    let (st, text) = raw_exchange_hc(
        &addr,
        &post_raw(&ok_target, Some("localhost"), "", PING_REQ),
        false,
    )
    .await;
    assert_eq!(st, 200, "{text}");
    assert!(text.contains("\"pong\""), "{text}");

    // Userinfo naming an allowed host must not bypass the vhost check.
    let (st, text) = raw_exchange_hc(
        &addr,
        &post_raw(
            "http://localhost:8545@evil.example/",
            Some("localhost"),
            "",
            PING_REQ,
        ),
        false,
    )
    .await;
    assert_eq!(st, 403, "{text}");
    assert!(text.contains("invalid host specified"), "{text}");

    // `#` inside an absolute-form authority is an invalid host byte.
    for target in ["http://localhost#@evil.example/", "http://localhost:8545#/"] {
        let (st, text) = raw_exchange_hc(
            &addr,
            &post_raw(target, Some("localhost"), "", PING_REQ),
            false,
        )
        .await;
        assert_eq!(st, 400, "{target}: {text}");
    }

    // HTTP/1.1 absolute-form without a Host header.
    let (st, text) = raw_exchange_hc(&addr, &post_raw(&ok_target, None, "", PING_REQ), false).await;
    assert_eq!(st, 400, "{text}");
    assert!(text.contains("missing required Host header"), "{text}");

    // Duplicate Content-Length fields that differ textually (`59` vs `059`).
    let extra = format!(
        "Content-Length: {}\r\nContent-Length: 0{}\r\n",
        PING_REQ.len(),
        PING_REQ.len()
    );
    let (st, text) = raw_exchange_hc(
        &addr,
        &post_raw("/", Some("localhost"), &extra, PING_REQ),
        false,
    )
    .await;
    assert_eq!(st, 400, "{text}");
    // Identical duplicates are fine.
    let extra = format!(
        "Content-Length: {}\r\nContent-Length: {}\r\n",
        PING_REQ.len(),
        PING_REQ.len()
    );
    let (st, text) = raw_exchange_hc(
        &addr,
        &post_raw("/", Some("localhost"), &extra, PING_REQ),
        false,
    )
    .await;
    assert_eq!(st, 200, "{text}");
    h.stop().await;
}

struct SlowProbe {
    batch_started: Arc<tokio::sync::Notify>,
    batch_release: Arc<tokio::sync::Notify>,
    batch_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl RpcService for SlowProbe {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method_async("slow", |_ctx, args| {
            let echo: Value = args
                .get(0)
                .and_then(|raw| serde_json::from_str(raw.get()).ok())
                .unwrap_or(Value::Null);
            async move {
                tokio::time::sleep(Duration::from_millis(25)).await;
                Ok(serde_json::json!({ "echo": [echo] }))
            }
        });
        let started = Arc::clone(&self.batch_started);
        let release = Arc::clone(&self.batch_release);
        let calls = Arc::clone(&self.batch_calls);
        builder.method_async("gated", move |_ctx, args| {
            let echo: Value = args
                .get(0)
                .and_then(|raw| serde_json::from_str(raw.get()).ok())
                .unwrap_or(Value::Null);
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            let calls = Arc::clone(&calls);
            async move {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
                if n == 1 {
                    started.notify_one();
                    release.notified().await;
                }
                Ok(serde_json::json!({ "echo": [echo] }))
            }
        });
    }
}

/// Matches Go `net/http` on client half-close (`FIN`):
/// 1. 50 concurrent half-closed single JSON-RPC calls ALL receive their full 200 JSON reply.
/// 2. A half-closed 3-call batch cancels its request context on `FIN`: call #1 finishes and
///    is returned as a 1-answer JSON array, while calls #2 and #3 never start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_p8_half_closed_clients_get_complete_single_and_batch_responses() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let svc = Arc::new(SlowProbe {
        batch_started: Arc::new(tokio::sync::Notify::new()),
        batch_release: Arc::new(tokio::sync::Notify::new()),
        batch_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let h = HttpServer::new(DEFAULT_HTTP_TIMEOUTS);
    h.set_listen_addr("127.0.0.1", 0).unwrap();
    let apis = vec![Api {
        namespace: "probe".to_owned(),
        version: "1.0".to_owned(),
        service: Arc::clone(&svc) as Arc<dyn RpcService>,
        public: true,
    }];
    h.enable_rpc(
        &apis,
        HttpConfig {
            modules: vec!["probe".to_owned()],
            vhosts: vec!["localhost".to_owned()],
            ..HttpConfig::default()
        },
    )
    .unwrap();
    h.start().await.unwrap();
    let addr = h.listen_addr();

    // 1. 50 half-closed single requests: every one receives the complete JSON reply.
    let mut tasks = Vec::new();
    for i in 0..50u64 {
        let addr1 = addr.clone();
        tasks.push(tokio::spawn(async move {
            let body =
                serde_json::json!({"jsonrpc":"2.0","id":i,"method":"probe.slow","params":[i]})
                    .to_string();
            let (st, text) =
                raw_exchange_hc(&addr1, &post_raw("/", Some("localhost"), "", &body), true).await;
            assert_eq!(st, 200, "single {i}: {text}");
            let json_body = text.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
            let v: Value = serde_json::from_str(json_body)
                .unwrap_or_else(|e| panic!("single {i} truncated ({e}): {text}"));
            assert_eq!(v["id"], i);
            assert_eq!(v["result"]["echo"], serde_json::json!([i]));
        }));
    }
    let mut answered = 0;
    for t in tasks {
        t.await
            .expect("half-closed single request was not answered completely");
        answered += 1;
    }
    assert_eq!(answered, 50);

    // 2. Half-closed 3-call batch (Go `net/http` parity): FIN cancels the request context while
    // call #1 is running, so call #1 finishes and returns a 1-answer array and calls #2–#3 never start.
    let batch: Vec<Value> = (0..3u64)
        .map(
            |j| serde_json::json!({"jsonrpc":"2.0","id":j + 1,"method":"probe.gated","params":[j]}),
        )
        .collect();
    let body = Value::Array(batch).to_string();
    let raw = post_raw("/", Some("localhost"), "", &body);
    let mut stream = tokio::net::TcpStream::connect(&addr).await.unwrap();
    stream.write_all(&raw).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), svc.batch_started.notified())
        .await
        .expect("call #1 started");
    // Half-close write side while still reading the response.
    stream.shutdown().await.unwrap();
    // Give the server's `watch_client_gone()` a moment to observe FIN and cancel ctx, then release call #1.
    tokio::time::sleep(Duration::from_millis(30)).await;
    svc.batch_release.notify_one();

    let mut resp_bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp_bytes))
        .await
        .expect("half-closed batch must write partial reply and close")
        .unwrap();
    let text = String::from_utf8_lossy(&resp_bytes);
    assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
    let json_body = text.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
    let v: Vec<Value> = serde_json::from_str(json_body)
        .unwrap_or_else(|e| panic!("half-closed batch body invalid JSON ({e}): {text}"));
    assert_eq!(v.len(), 1, "FIN must stop batch after call #1: {text}");
    assert_eq!(v[0]["id"], 1);
    assert_eq!(v[0]["result"]["echo"], serde_json::json!([0]));
    assert_eq!(
        svc.batch_calls.load(std::sync::atomic::Ordering::Acquire),
        1,
        "calls #2 and #3 must never start after FIN"
    );

    h.stop().await;
}
