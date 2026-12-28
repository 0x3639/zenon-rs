//! Calls that panic, in a process of their own that ends with the first panic that nobody recovers,
//! as go-zenon-v1 does. The answers are those of the server `panics` in `rpc_v1_ws.json`.

use std::net::SocketAddr;
use std::process::{exit, Command};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zenon_common::logs::log_panics;
use zenon_node::node::{HttpConfig, HttpServer, WsConfig};
use zenon_node::rpc::server::{Api, HttpTimeouts, RpcService, ServiceBuilder, Subscription};

use super::ws::{Client, Unsayable};

/// Set for the process whose calls panic.
const CHILD: &str = "ZENON_TEST_RPC_PANICS";
/// How it ends if one of them is not recovered.
const NOT_RECOVERED: i32 = 42;

/// A method for each way to run one, and a subscription for each way to start one.
struct Panics;

impl RpcService for Panics {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method("read", |_ctx, _params| -> Result<(), _> { panic!("read") });
        builder.method_publishing("publish", |_ctx, _params| -> Result<(), _> {
            panic!("publish")
        });
        builder.method_inline("inline", |_ctx, _params| -> Result<(), _> {
            panic!("inline")
        });
        builder.method_async("async", |_ctx, _params| async {
            tokio::task::yield_now().await;
            if true {
                panic!("async")
            }
            Ok(())
        });
        builder.method_async("early", |_ctx, _params| {
            if true {
                panic!("before there is a future")
            }
            async { Ok(()) }
        });
        builder.method("unsayable", |_ctx, _params| Ok(Unsayable));
        builder.method_inline("unsayableInline", |_ctx, _params| Ok(Unsayable));
        builder.subscription("events", 1, |_ctx, _args| -> Result<Arc<Subscription>, _> {
            panic!("events")
        });
        builder.subscription_async("later", 1, |_ctx, _args| async {
            tokio::task::yield_now().await;
            panic!("later")
        });
    }
}

const METHODS: [&str; 5] = ["read", "publish", "inline", "async", "early"];

fn crashed(id: u8) -> String {
    let error = r#"{"code":-32000,"message":"method handler crashed"}"#;
    format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#)
}

/// What the server answers to a call over HTTP before it ends the connection.
async fn post(addr: SocketAddr, body: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let written = stream.write_all(request.as_bytes()).await;
    written.expect("write");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.expect("read");
    match reply.split_once("\r\n\r\n") {
        Some((head, body)) => {
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
            body.trim_end().to_owned()
        }
        None => reply,
    }
}

async fn panic_in_each_call() {
    let apis = [Api {
        namespace: "test".to_owned(),
        version: "1.0".to_owned(),
        service: Arc::new(Panics),
        public: true,
    }];
    let servers = [(); 2].map(|()| HttpServer::new(HttpTimeouts::default()));
    let config = HttpConfig {
        vhosts: vec!["*".to_owned()],
        ..HttpConfig::default()
    };
    servers[0].enable_rpc(&apis, config).expect("enable HTTP");
    let enabled = servers[1].enable_ws(&apis, WsConfig::default());
    enabled.expect("enable WebSocket");
    for server in &servers {
        server.set_listen_addr("127.0.0.1", 0).expect("address");
        server.start().await.expect("start");
    }
    let [addr, ws] = [0, 1].map(|i| servers[i].listen_addr().parse().expect("listen address"));
    let mut client = Client::upgrade(ws).await;

    let modules = r#"{"jsonrpc":"2.0","id":9,"method":"rpc.modules"}"#;
    let alive = post(addr, modules).await;
    assert!(alive.contains(r#""test":"1.0""#), "{alive}");
    let mut batch = Vec::new();
    for (id, method) in (1..).zip(METHODS) {
        let call = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"test.{method}"}}"#);
        assert_eq!(post(addr, &call).await, crashed(id), "{method}");
        assert_eq!(client.ask(&call).await, crashed(id), "{method}");
        batch.push(call);
    }
    let batch = format!("[{}]", batch.join(","));
    let answers = (1..).zip(METHODS).map(|(id, _)| crashed(id));
    let answers = format!("[{}]", answers.collect::<Vec<_>>().join(","));
    assert_eq!(post(addr, &batch).await, answers);
    assert_eq!(client.ask(&batch).await, answers);

    for event in ["events", "later"] {
        let call = r#"{"jsonrpc":"2.0","id":1,"method":"test.subscribe","params":["#;
        let call = format!("{call}\"{event}\"]}}");
        assert_eq!(client.ask(&call).await, crashed(1), "{event}");
    }

    // Not of a handler: `net/http` recovers it and ends the connection.
    for method in ["unsayable", "unsayableInline"] {
        let call = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"test.{method}"}}"#);
        assert_eq!(post(addr, &call).await, "", "{method}");
        let internal = r#"{"code":-32603,"message":"internal error"}"#;
        let internal = format!(r#"{{"jsonrpc":"2.0","id":1,"error":{internal}}}"#);
        assert_eq!(client.ask(&call).await, internal, "{method}");
    }

    assert_eq!(post(addr, modules).await, alive);
    assert_eq!(client.ask(modules).await, alive);
    for server in servers {
        server.stop().await;
    }
}

#[test]
fn calls_that_panic_do_not_end_the_node() {
    if std::env::var_os(CHILD).is_some() {
        log_panics(|_, write| {
            write(true);
            exit(NOT_RECOVERED)
        });
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(panic_in_each_call());
        exit(0);
    }
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    child.args(["--exact", "panics::calls_that_panic_do_not_end_the_node"]);
    let out = child.env(CHILD, "1").output().expect("run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}\n{stderr}", out.status);
}
