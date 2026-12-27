//! RPC under a flood of slow calls leaves the threads of the node's other work alone.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use zenon_common::sync::{Condvar, Mutex};

use crate::node::defaults::default_node_config;
use crate::node::node::Node;
use crate::node::rpcstack::{HttpConfig, HttpServer, WsConfig};
use crate::rpc::server::test_util::{http_post, ws_connect, ws_recv_text};
use crate::rpc::server::{
    Api, RpcService, ServiceBuilder, MAX_CALL_THREADS, MAX_CONCURRENT_CALLS_PER_CONN,
    MAX_PUBLISH_THREADS,
};
use crate::rpc::transport::ws::{Message, WebSocket};

const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Lane {
    running: usize,
    most: usize,
    open: bool,
}

/// Calls that take their time: `flood.read` and `flood.publish` go on until their lane is opened,
/// whether or not somebody waits for them.
#[derive(Default)]
struct Flood {
    read: (Mutex<Lane>, Condvar),
    publish: (Mutex<Lane>, Condvar),
}

fn occupy((lane, changed): &(Mutex<Lane>, Condvar)) {
    let mut lane = lane.lock();
    lane.running += 1;
    lane.most = lane.most.max(lane.running);
    while !lane.open {
        changed.wait(&mut lane);
    }
    lane.running -= 1;
}

fn open((lane, changed): &(Mutex<Lane>, Condvar)) {
    lane.lock().open = true;
    changed.notify_all();
}

/// Lets all calls go, so that a test that fails does so without waiting for them.
struct OpenOnDrop(Arc<Flood>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        open(&self.0.read);
        open(&self.0.publish);
    }
}

struct FloodApi(Arc<Flood>);

impl RpcService for FloodApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let flood = Arc::clone(&self.0);
        builder.method("read", move |_ctx, _params| {
            occupy(&flood.read);
            Ok("read")
        });
        let flood = Arc::clone(&self.0);
        builder.method_publishing("publish", move |_ctx, _params| {
            occupy(&flood.publish);
            Ok("published")
        });
    }
}

async fn wait_until(what: &str, done: impl Fn() -> bool) {
    let waited = tokio::time::timeout(PATIENCE, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    assert!(waited.await.is_ok(), "timed out: {what}");
}

/// Something that the node itself does on the blocking pool.
async fn other_work_starts_at_once() {
    let other = tokio::task::spawn_blocking(|| ());
    tokio::time::timeout(PATIENCE, other)
        .await
        .expect("RPC has taken every thread")
        .unwrap();
}

async fn listen(server: &Arc<HttpServer>) -> String {
    server.set_listen_addr("127.0.0.1", 0).unwrap();
    server.start().await.unwrap();
    server.listen_addr()
}

async fn flood_over_ws(addr: &str, method: &str) -> WebSocket {
    let mut ws = ws_connect(&format!("ws://{addr}")).await;
    for id in 0..MAX_CONCURRENT_CALLS_PER_CONN {
        let call = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"flood.{method}"}}"#);
        ws.send(Message::Text(call.into_bytes())).await.unwrap();
    }
    ws
}

async fn send_over_http(addr: &str, method: &str) -> TcpStream {
    let call = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"flood.{method}"}}"#);
    let mut client = TcpStream::connect(addr).await.unwrap();
    let head = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n";
    let request = format!("{head}Content-Length: {}\r\n\r\n{call}", call.len());
    client.write_all(request.as_bytes()).await.unwrap();
    client
}

fn reset(clients: Vec<TcpStream>) {
    for client in clients {
        client.set_zero_linger().unwrap();
    }
}

/// The pool has one thread more than RPC may use, so the node's other work waits as soon as RPC
/// uses too many.
#[test]
fn a_flood_of_calls_leaves_threads_for_the_rest_of_the_node() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(MAX_CALL_THREADS + MAX_PUBLISH_THREADS + 1)
        .enable_all()
        .build()
        .unwrap();
    let flood = Arc::new(Flood::default());
    let reading = || flood.read.0.lock().running;
    let publishing = || flood.publish.0.lock().running;
    runtime.block_on(async {
        let _open = OpenOnDrop(Arc::clone(&flood));
        let node = Node::new_for_test(default_node_config(), None, None, None, Vec::new());
        let apis = [Api {
            namespace: "flood".to_owned(),
            version: "1.0".to_owned(),
            service: Arc::new(FloodApi(Arc::clone(&flood))),
            public: true,
        }];
        node.http
            .enable_rpc(
                &apis,
                HttpConfig {
                    vhosts: vec!["*".to_owned()],
                    ..HttpConfig::default()
                },
            )
            .unwrap();
        node.ws.enable_ws(&apis, WsConfig::default()).unwrap();
        let (http, ws) = (listen(&node.http).await, listen(&node.ws).await);
        let handler = node.http.http_handler().unwrap();
        let http_calls = || handler.server().http_requests_in_flight();

        // As many reads as WebSocket connections may have, twice as many as there are threads.
        let mut sockets = Vec::new();
        for _ in 0..4 {
            sockets.push(flood_over_ws(&ws, "read").await);
        }
        wait_until("the reads run", || reading() == MAX_CALL_THREADS).await;
        other_work_starts_at_once().await;

        // Reads over HTTP get no threads of their own. Their clients leave before it is their turn.
        let mut clients = Vec::new();
        for _ in 0..20 {
            clients.push(send_over_http(&http, "read").await);
        }
        wait_until("more reads arrive", || http_calls() == 20).await;
        other_work_starts_at_once().await;
        reset(clients);
        wait_until("those reads are given up", || http_calls() == 0).await;

        // Publishes over HTTP whose clients reset the connection, over and over.
        for round in 0..3 {
            let mut clients = Vec::new();
            let more = MAX_PUBLISH_THREADS + 30 - http_calls();
            for _ in 0..more {
                clients.push(send_over_http(&http, "publish").await);
            }
            wait_until("the publishes arrive", || {
                http_calls() == MAX_PUBLISH_THREADS + 30
            })
            .await;
            wait_until("the publishes run", || publishing() == MAX_PUBLISH_THREADS).await;
            reset(clients);
            // Those that run go on, and the others never begin.
            wait_until("the resets arrive", || http_calls() == MAX_PUBLISH_THREADS).await;
            assert_eq!(publishing(), MAX_PUBLISH_THREADS, "round {round}");
            other_work_starts_at_once().await;
        }

        // The publishes that still wait do not keep the reads from ending.
        open(&flood.read);
        for ws in &mut sockets {
            for _ in 0..MAX_CONCURRENT_CALLS_PER_CONN {
                let reply = tokio::time::timeout(PATIENCE, ws_recv_text(ws))
                    .await
                    .unwrap();
                assert!(reply.ends_with(r#""result":"read"}"#), "{reply}");
            }
        }
        let read = br#"{"jsonrpc":"2.0","id":1,"method":"flood.read"}"#;
        let answer = http_post(&format!("http://{http}"), &[], read, Some(PATIENCE)).await;
        assert!(answer.unwrap().body.ends_with(b"\"result\":\"read\"}\n"));

        assert_eq!(publishing(), MAX_PUBLISH_THREADS);
        open(&flood.publish);
        wait_until("all slots are given back", || http_calls() == 0).await;
        node.http.stop().await;
        node.ws.stop().await;
    });
    assert_eq!(flood.read.0.lock().most, MAX_CALL_THREADS);
    assert_eq!(flood.publish.0.lock().most, MAX_PUBLISH_THREADS);
}
